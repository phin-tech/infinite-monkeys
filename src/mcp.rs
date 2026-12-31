//! Streamable HTTP MCP (JSON-RPC 2.0) server handler for `infinite-monkeys`.
//!
//! Exposes plans, Issues, leases, Schedules, Workflows, and durable Runs over `POST /mcp` without extra
//! dependencies. All business rules delegate to `store`, `plan`, and `automation`.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use serde_json::{Map, Value, json};

use crate::automation::{self, FinishRunInput, ScheduleInput};
use crate::checklist;
use crate::plan::{
    self, AddStepsInput, CompleteStepInput, CreatePlanInput, ResolveSpecCommentInput,
    ReviewRequest, StartBuildRequest,
};
use crate::state::{ApprovalStatus, IssueState, LinkKind, RunOutcome, RunStatus};
use crate::store::{Issue, IssueDraft, IssuePatch, ProjectPatch, Store, WorkError};
use crate::webhooks::{self, WebhookInput};

const PROTOCOL_VERSION: &str = "2025-06-18";
const DEFAULT_LEASE_SECS: i64 = 900;
const MAX_LEASE_SECS: i64 = 86_400;
const DEFAULT_RUN_LIMIT: usize = 50;
const MAX_RUN_LIMIT: usize = 500;

const SERVER_INSTRUCTIONS: &str = "\
Infinite Monkeys coordinates multi-agent software plans, Issues, leases, Schedules, Workflows, and Runs.\n\
- Plans: Author a project DAG atomically with `create_plan` (or extend with `add_plan_steps`), inspect readiness and bottlenecks with `plan_status` / `export_plan`, and have a reviewer approve it with `approve_plan`.\n\
- Rich Specs: Project `spec` Markdown renders with CommonMark + GFM (tables, task lists, nested/wrapped lists, multi-backtick fences), inline `mermaid` diagrams (```` ```mermaid ````), and safe images (`![alt](https://...)` or base64 PNG/JPEG/GIF/WEBP).\n\
- Leases: Claim work with `next_step` (respecting plan approval unless `force=true`) or `claim_issue`. Extend active leases with `renew_claim`, hand back with `release_issue`, and close steps with `complete_step` (verifying acceptance criteria).\n\
- Schedules & Workflows: Create cron or state-transition triggers with `create_schedule` and trigger manually with `trigger_schedule`. `update_issue` automatically fires matching state-transition schedules and workflows. Start workflows explicitly with `start_workflow`.\n\
- Runs & Usage: Pull queued automation work with `next_run` and complete it with `finish_run`. Always include `usage` (`model`, `input_tokens`, `output_tokens`, `cache_read_tokens`, optional `cost_usd`) in `finish_run` so workflow cost rollups and budget guards stay accurate.";

/// Maximum long-poll wait seconds for `wait_for_plan_review`.
pub(crate) const MAX_PLAN_WAIT_SECONDS: u64 = 20;

/// Handles one JSON-RPC 2.0 MCP request over HTTP (`POST /mcp`).
/// Returns `(http_status, json_body)`. Notifications (no `id`) return `(202, serde_json::json!({}))`.
#[cfg(test)]
pub fn handle(store: &Store, agent: &str, body: &str, now: i64) -> (u16, Value) {
    let (status, value, _webhooks, _mutated) = handle_with_webhooks(store, agent, body, now);
    (status, value)
}

/// Handles one JSON-RPC 2.0 MCP request over HTTP (`POST /mcp`), returning `(http_status, json_body, webhooks, mutated)`.
pub fn handle_with_webhooks(
    store: &Store,
    agent: &str,
    body: &str,
    now: i64,
) -> (u16, Value, Vec<(String, Value)>, bool) {
    let request: Value = match serde_json::from_str(body) {
        Ok(value) => value,
        Err(error) => {
            return (
                400,
                jsonrpc_error(Value::Null, -32700, format!("parse error: {error}")),
                Vec::new(),
                false,
            );
        }
    };

    let Some(object) = request.as_object() else {
        return (
            400,
            jsonrpc_error(Value::Null, -32600, "invalid request: expected JSON object"),
            Vec::new(),
            false,
        );
    };

    let method = match object.get("method").and_then(Value::as_str) {
        Some(method) => method,
        None => {
            let id = object.get("id").cloned().unwrap_or(Value::Null);
            return (
                400,
                jsonrpc_error(id, -32600, "invalid request: missing string 'method'"),
                Vec::new(),
                false,
            );
        }
    };

    // Notifications carry no `id` (and `notifications/initialized` is always a notification).
    let Some(id) = object.get("id").cloned() else {
        return (202, json!({}), Vec::new(), false);
    };
    if method == "notifications/initialized" {
        return (202, json!({}), Vec::new(), false);
    }

    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return (
            400,
            jsonrpc_error(id, -32600, "invalid request: jsonrpc must be \"2.0\""),
            Vec::new(),
            false,
        );
    }

    let params = object
        .get("params")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));

    let mut webhooks = Vec::new();
    let mut mutated = false;
    let outcome = match method {
        "initialize" => Ok(handle_initialize()),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(handle_tools_list()),
        "tools/call" => handle_tools_call(store, agent, &params, now, &mut webhooks, &mut mutated),
        "resources/list" => Ok(handle_resources_list()),
        "resources/templates/list" => Ok(handle_resource_templates_list()),
        "resources/read" => handle_resources_read(store, &params, now),
        "prompts/list" => Ok(handle_prompts_list()),
        "prompts/get" => handle_prompts_get(store, &params, now),
        _ => Err((-32601, format!("method not found: {method}"))),
    };

    match outcome {
        Ok(result) => (200, jsonrpc_ok(id, result), webhooks, mutated),
        Err((code, message)) => (200, jsonrpc_error(id, code, message), webhooks, false),
    }
}

/// Parses a `tools/call` request for `wait_for_plan_review` so `src/lib.rs` can wait outside the global `Store` lock.
pub(crate) fn parse_wait_for_plan_review(body: &str) -> Option<(Value, String, Option<i64>, u64)> {
    let request: Value = serde_json::from_str(body).ok()?;
    let method = request.get("method").and_then(Value::as_str)?;
    if method != "tools/call" {
        return None;
    }
    let id = request.get("id")?.clone();
    let params = request.get("params")?;
    if params.get("name").and_then(Value::as_str)? != "wait_for_plan_review" {
        return None;
    }
    let args = params.get("arguments")?;
    let project = args.get("project").and_then(Value::as_str)?.to_string();
    let after_version = args.get("after_version").and_then(Value::as_i64);
    let wait_seconds = args
        .get("wait_seconds")
        .and_then(Value::as_u64)
        .unwrap_or(MAX_PLAN_WAIT_SECONDS)
        .min(MAX_PLAN_WAIT_SECONDS);
    Some((id, project, after_version, wait_seconds))
}

/// Builds a JSON-RPC 2.0 `tools/call` response for `wait_for_plan_review`.
pub(crate) fn format_wait_for_plan_review_reply(id: Value, value: &Value) -> Value {
    jsonrpc_ok(id, tool_ok(value))
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        },
    })
}

// -----------------------------------------------------------------------------
// initialize
// -----------------------------------------------------------------------------

fn handle_initialize() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {
            "tools": {},
            "resources": {},
            "prompts": {},
        },
        "serverInfo": {
            "name": "infinite-monkeys",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": SERVER_INSTRUCTIONS,
    })
}

// -----------------------------------------------------------------------------
// tools/list & tools/call
// -----------------------------------------------------------------------------

fn tool_def(name: &str, description: &str, read_only: bool, input_schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema,
        "annotations": {
            "readOnlyHint": read_only,
        },
    })
}

fn handle_tools_list() -> Value {
    let tools = vec![
        // Read-only tools
        tool_def(
            "list_projects",
            "List all projects in creation order.",
            true,
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            }),
        ),
        tool_def(
            "show_project",
            "Return a project together with its milestones and issues.",
            true,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project id (e.g. PRJ-...)." },
                },
                "required": ["project"],
            }),
        ),
        tool_def(
            "plan_status",
            "Compute progress counts, milestone rollups, ordered ready queue, blocked issues, and bottlenecks for a project.",
            true,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project id (e.g. PRJ-...)." },
                },
                "required": ["project"],
            }),
        ),
        tool_def(
            "export_plan",
            "Export a project plan, progress summary, milestones, and issues as Markdown.",
            true,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project id (e.g. PRJ-...)." },
                },
                "required": ["project"],
            }),
        ),
        tool_def(
            "list_issues",
            "List issues with optional filters for project, state, label, and readiness.",
            true,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Filter by project id." },
                    "state": {
                        "type": "string",
                        "enum": ["backlog", "todo", "in_progress", "in_review", "done", "canceled"],
                        "description": "Filter by issue state.",
                    },
                    "label": { "type": "string", "description": "Filter by label." },
                    "ready_only": {
                        "type": "boolean",
                        "description": "When true, only return unclaimed todo issues with no open blockers.",
                    },
                },
            }),
        ),
        tool_def(
            "show_issue",
            "Return a full issue with parsed checklist criteria, links, attachments, and comments.",
            true,
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Issue id (e.g. WORK-...)." },
                },
                "required": ["id"],
            }),
        ),
        tool_def(
            "list_schedules",
            "List all cron, state-transition, and event schedules.",
            true,
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            }),
        ),
        tool_def(
            "list_webhooks",
            "List all inbound webhooks (signing secrets are never returned).",
            true,
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            }),
        ),
        tool_def(
            "list_workflows",
            "List all multi-agent workflows with their steps and transition edges.",
            true,
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            }),
        ),
        tool_def(
            "list_workflow_runs",
            "List workflow runs newest first, optionally filtered by workflow_id or issue_id.",
            true,
            json!({
                "type": "object",
                "properties": {
                    "workflow_id": { "type": "string", "description": "Filter by workflow id." },
                    "issue_id": { "type": "string", "description": "Filter by issue id." },
                },
            }),
        ),
        tool_def(
            "list_runs",
            "List durable automation runs newest first, optionally filtered by agent, status, and limit.",
            true,
            json!({
                "type": "object",
                "properties": {
                    "agent": { "type": "string", "description": "Filter by assigned agent name." },
                    "status": {
                        "type": "string",
                        "enum": ["queued", "running", "completed", "failed", "canceled"],
                        "description": "Filter by run status.",
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_RUN_LIMIT,
                        "description": "Maximum number of runs to return (default 50).",
                    },
                },
            }),
        ),
        tool_def(
            "list_agent_profiles",
            "List all configured agent profiles.",
            true,
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            }),
        ),
        tool_def(
            "list_agent_types",
            "List all configured agent types.",
            true,
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            }),
        ),
        // Mutating tools
        tool_def(
            "create_plan",
            "Atomically create a project together with its milestones, issues, parent links, and blocking dependencies (rejects cycles).",
            false,
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Project name." },
                    "summary": { "type": "string", "description": "Short project summary." },
                    "spec": { "type": "string", "description": "Detailed project specification in GFM Markdown (supports tables, task lists, ```mermaid diagrams, and safe images)." },
                    "repo": { "type": "string", "description": "Optional repository (e.g. 'owner/repo' or 'https://github.com/owner/repo')." },
                    "default_branch": { "type": "string", "description": "Default branch for the repository (defaults to 'main')." },
                    "status": {
                        "type": "string",
                        "enum": ["planned", "started", "paused", "completed", "canceled"],
                    },
                    "milestones": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string" },
                                "description": { "type": "string" },
                                "target_date": { "type": "string" },
                            },
                            "required": ["name"],
                        },
                    },
                    "issues": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "ref": { "type": "string", "description": "Local reference key within this batch." },
                                "title": { "type": "string" },
                                "body": { "type": "string" },
                                "milestone": { "type": "string" },
                                "priority": { "type": "integer" },
                                "labels": { "type": "array", "items": { "type": "string" } },
                                "parent": { "type": "string" },
                                "blocked_by": { "type": "array", "items": { "type": "string" } },
                            },
                            "required": ["title"],
                        },
                    },
                },
                "required": ["name"],
            }),
        ),
        tool_def(
            "add_plan_steps",
            "Atomically append milestones, issues, and dependencies to an existing project (rejects cycles).",
            false,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Existing project id." },
                    "milestones": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string" },
                                "description": { "type": "string" },
                                "target_date": { "type": "string" },
                            },
                            "required": ["name"],
                        },
                    },
                    "issues": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "ref": { "type": "string" },
                                "title": { "type": "string" },
                                "body": { "type": "string" },
                                "milestone": { "type": "string" },
                                "priority": { "type": "integer" },
                                "labels": { "type": "array", "items": { "type": "string" } },
                                "parent": { "type": "string" },
                                "blocked_by": { "type": "array", "items": { "type": "string" } },
                            },
                            "required": ["title"],
                        },
                    },
                },
                "required": ["project"],
            }),
        ),
        tool_def(
            "approve_plan",
            "Set a project's approval status (defaults to 'approved') with an optional note.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project id." },
                    "approval_status": {
                        "type": "string",
                        "enum": ["draft", "approved", "changes_requested"],
                        "description": "Approval decision (default 'approved').",
                    },
                    "note": { "type": "string", "description": "Optional review note." },
                },
                "required": ["project"],
            }),
        ),
        tool_def(
            "update_plan",
            "Patch a project's metadata fields (name, summary, repo, default_branch, review_agent, build_agent, auto_advance).",
            false,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project id (e.g. PRJ-...)." },
                    "name": { "type": "string", "description": "Updated project name." },
                    "summary": { "type": "string", "description": "Updated project summary." },
                    "repo": { "type": "string", "description": "Repository (e.g. 'owner/repo' or URL)." },
                    "default_branch": { "type": "string", "description": "Default branch for the repository." },
                    "review_agent": { "type": ["string", "null"], "description": "Agent profile id for plan review (null to clear)." },
                    "build_agent": { "type": ["string", "null"], "description": "Agent profile id for builds (null to clear)." },
                    "auto_advance": { "type": "boolean", "description": "Automatically queue the next ready issue's plan_build run when an issue completes." },
                },
                "required": ["project"],
            }),
        ),
        tool_def(
            "start_build",
            "Start a build for an approved project. Runs the specified issue_id or next ready task through the project's workflow; only enqueues a single-shot plan_build when the project has 0 issues or when whole_spec=true (which instructs the agent to check off open sub-issues as it goes).",
            false,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project id (e.g. PRJ-...)." },
                    "agent_name": { "type": "string", "description": "Optional agent profile override." },
                    "issue_id": { "type": "string", "description": "Optional issue id to run through the workflow." },
                    "prompt": { "type": "string", "description": "Optional custom build prompt." },
                    "whole_spec": { "type": "boolean", "description": "Explicitly run a direct single-shot plan_build for the entire spec even when issues exist (instructs the agent to check off open sub-issues as it goes). Cannot be combined with issue_id." },
                },
                "required": ["project"],
            }),
        ),
        tool_def(
            "get_plan_review",
            "Read a project's spec review state, revision history, inline comments, and optional unified diff from after_version.",
            true,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project id." },
                    "after_version": { "type": "integer", "description": "Compute unified diff against this spec version." },
                },
                "required": ["project"],
            }),
        ),
        tool_def(
            "submit_plan_spec",
            "Update a project's spec (with optional optimistic concurrency check) and optionally resolve inline spec comments. Supports GFM Markdown, tables, ```mermaid diagrams, and safe images.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project id." },
                    "spec": { "type": "string", "description": "New Markdown spec content." },
                    "base_spec_version": { "type": "integer", "description": "Expected current spec_version for conflict detection." },
                    "note": { "type": "string", "description": "Optional review note." },
                    "resolve_comments": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "resolution_note": { "type": "string" },
                            },
                            "required": ["id"],
                        },
                    },
                },
                "required": ["project", "spec"],
            }),
        ),
        tool_def(
            "resolve_spec_comment",
            "Resolve or reopen an inline spec comment on a project.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project id." },
                    "comment_id": { "type": "string", "description": "Spec comment id (SCM-...)." },
                    "status": {
                        "type": "string",
                        "enum": ["open", "resolved"],
                        "description": "Target comment status (default 'resolved').",
                    },
                    "resolution_note": { "type": "string", "description": "Optional resolution note." },
                },
                "required": ["project", "comment_id"],
            }),
        ),
        tool_def(
            "wait_for_plan_review",
            "Long-poll for a plan spec update or review change (wait_seconds capped at 20).",
            true,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project id." },
                    "after_version": { "type": "integer", "description": "Return immediately when spec_version > after_version." },
                    "wait_seconds": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 20,
                        "description": "Maximum seconds to wait (default and cap: 20).",
                    },
                },
                "required": ["project"],
            }),
        ),
        tool_def(
            "next_step",
            "Claim the highest-priority ready issue in a project, move it to in_progress, and return full execution context.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project id." },
                    "lease_seconds": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_LEASE_SECS,
                        "description": "Lease duration in seconds (default 900).",
                    },
                    "force": {
                        "type": "boolean",
                        "description": "Proceed even if the project is not yet approved.",
                    },
                },
                "required": ["project"],
            }),
        ),
        tool_def(
            "complete_step",
            "Tick acceptance criteria, attach URLs, record verification notes, close an issue, and return newly unblocked issues.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "issue": { "type": "string", "description": "Issue id to complete." },
                    "check_items": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "1-based checkbox indices or case-insensitive substrings to tick.",
                    },
                    "check_all": { "type": "boolean", "description": "Tick every checkbox in the issue body." },
                    "verification": { "type": "string", "description": "Verification notes recorded on the issue and as a comment." },
                    "attachments": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "URLs to attach (e.g. PRs, builds, docs).",
                    },
                    "state": {
                        "type": "string",
                        "enum": ["backlog", "todo", "in_progress", "in_review", "done", "canceled"],
                        "description": "Target state (default 'done').",
                    },
                    "force": {
                        "type": "boolean",
                        "description": "Allow completing even with unticked criteria or another agent's lease.",
                    },
                },
                "required": ["issue"],
            }),
        ),
        tool_def(
            "create_issue",
            "Create a single issue, optionally linked to a project, milestone, or parent issue.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "project": { "type": "string" },
                    "milestone": { "type": "string" },
                    "parent": { "type": "string" },
                    "state": {
                        "type": "string",
                        "enum": ["backlog", "todo", "in_progress", "in_review", "done", "canceled"],
                    },
                    "priority": { "type": "integer" },
                    "position": { "type": "number" },
                    "labels": { "type": "array", "items": { "type": "string" } },
                    "verification": { "type": "string" },
                },
                "required": ["title"],
            }),
        ),
        tool_def(
            "update_issue",
            "Patch an issue's fields. Changing state triggers matching state-transition schedules and workflows.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Issue id to update." },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "project": { "type": ["string", "null"] },
                    "milestone": { "type": ["string", "null"] },
                    "parent": { "type": ["string", "null"] },
                    "state": {
                        "type": "string",
                        "enum": ["backlog", "todo", "in_progress", "in_review", "done", "canceled"],
                    },
                    "priority": { "type": "integer" },
                    "position": { "type": "number" },
                    "labels": { "type": "array", "items": { "type": "string" } },
                    "verification": { "type": "string" },
                },
                "required": ["id"],
            }),
        ),
        tool_def(
            "check_item",
            "Tick or untick a Markdown checkbox item in an issue body by 1-based index or substring.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Issue id." },
                    "item": { "type": "string", "description": "1-based index (e.g. '1') or unique substring." },
                    "done": { "type": "boolean", "description": "Target checked state (default true)." },
                },
                "required": ["id", "item"],
            }),
        ),
        tool_def(
            "claim_issue",
            "Claim an issue for the calling agent for lease_seconds.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Issue id." },
                    "lease_seconds": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_LEASE_SECS,
                        "description": "Lease duration in seconds (default 900).",
                    },
                },
                "required": ["id"],
            }),
        ),
        tool_def(
            "renew_claim",
            "Extend an active lease held by the calling agent on an issue.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Issue id." },
                    "lease_seconds": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_LEASE_SECS,
                        "description": "Lease duration in seconds (default 900).",
                    },
                },
                "required": ["id"],
            }),
        ),
        tool_def(
            "release_issue",
            "Release an issue currently claimed by the calling agent.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Issue id." },
                },
                "required": ["id"],
            }),
        ),
        tool_def(
            "comment_issue",
            "Post a comment on an issue as the calling agent.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Issue id." },
                    "body": { "type": "string", "description": "Comment text (Markdown supported)." },
                },
                "required": ["id", "body"],
            }),
        ),
        tool_def(
            "link_issues",
            "Create a link between two issues (`issue` blocks/related/duplicate `other`).",
            false,
            json!({
                "type": "object",
                "properties": {
                    "issue": { "type": "string", "description": "Source issue id (e.g. blocker)." },
                    "other": { "type": "string", "description": "Target issue id (e.g. blocked)." },
                    "kind": {
                        "type": "string",
                        "enum": ["blocks", "related", "duplicate"],
                    },
                },
                "required": ["issue", "other", "kind"],
            }),
        ),
        tool_def(
            "unlink_issues",
            "Remove a link between two issues (`id` blocks/related/duplicate `other`).",
            false,
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Source issue id (e.g. blocker)." },
                    "other": { "type": "string", "description": "Target issue id (e.g. blocked)." },
                    "kind": {
                        "type": "string",
                        "enum": ["blocks", "related", "duplicate"],
                    },
                },
                "required": ["id", "other", "kind"],
            }),
        ),
        tool_def(
            "attach_url",
            "Attach a URL (e.g. PR, commit, artifact) to an issue.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "issue": { "type": "string", "description": "Issue id." },
                    "url": { "type": "string", "description": "URL to attach." },
                    "label": { "type": "string", "description": "Optional display label." },
                },
                "required": ["issue", "url"],
            }),
        ),
        tool_def(
            "create_schedule",
            "Create a cron or state-transition schedule that enqueues runs for an agent.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "enabled": { "type": "boolean" },
                    "kind": { "type": "string", "enum": ["cron", "state_transition"] },
                    "cron_expr": { "type": "string" },
                    "from_state": {
                        "type": "string",
                        "enum": ["backlog", "todo", "in_progress", "in_review", "done", "canceled"],
                    },
                    "to_state": {
                        "type": "string",
                        "enum": ["backlog", "todo", "in_progress", "in_review", "done", "canceled"],
                    },
                    "label_filter": { "type": "string" },
                    "project_id": { "type": "string" },
                    "agent_name": { "type": "string" },
                    "prompt_template": { "type": "string" },
                    "webhook_url": { "type": "string" },
                },
                "required": ["name", "kind", "agent_name"],
            }),
        ),
        tool_def(
            "trigger_schedule",
            "Manually enqueue a run for an existing schedule.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Schedule id (e.g. SCH-...)." },
                },
                "required": ["id"],
            }),
        ),
        tool_def(
            "create_webhook",
            "Create an inbound webhook (returns signing_secret once) that verifies signatures and triggers a workflow or agent run.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Display name for the webhook." },
                    "enabled": { "type": "boolean" },
                    "source": { "type": "string", "enum": ["generic", "github", "linear"] },
                    "project_id": { "type": "string" },
                    "label_filter": { "type": "string", "description": "Only trigger when payload carries this label." },
                    "workflow_id": { "type": "string", "description": "Workflow id to start (preferred over agent_name)." },
                    "agent_name": { "type": "string", "description": "Agent name to enqueue a direct run for." },
                    "prompt_template": { "type": "string" },
                },
                "required": ["name"],
            }),
        ),
        tool_def(
            "start_workflow",
            "Start a multi-agent workflow run on an issue.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "workflow_id": { "type": "string", "description": "Workflow id (e.g. WFL-...)." },
                    "issue_id": { "type": "string", "description": "Issue id (e.g. WORK-...)." },
                },
                "required": ["workflow_id", "issue_id"],
            }),
        ),
        tool_def(
            "signal_workflow_run",
            "Signal a waiting workflow run gate with an outcome and optional comment to resume or complete it.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "workflow_run_id": { "type": "string", "description": "Workflow run id (e.g. WFR-...)." },
                    "outcome": {
                        "type": "string",
                        "enum": ["done", "approved", "changes_requested", "failed"],
                        "description": "Outcome used to match the outgoing edge from the wait step.",
                    },
                    "comment": { "type": "string", "description": "Optional comment posted onto the issue and passed to the next step." },
                },
                "required": ["workflow_run_id", "outcome"],
            }),
        ),
        tool_def(
            "next_run",
            "Claim the oldest queued automation run (or expired running run) assigned to the calling agent.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "lease_seconds": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_LEASE_SECS,
                        "description": "Lease duration in seconds (default 900).",
                    },
                },
            }),
        ),
        tool_def(
            "archive_project",
            "Archive or unarchive a project.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project id (e.g. PRJ-...)." },
                    "archived": { "type": "boolean", "description": "True to archive (default), false to unarchive." },
                },
                "required": ["project"],
            }),
        ),
        tool_def(
            "archive_issue",
            "Archive or unarchive an issue.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "issue": { "type": "string", "description": "Issue id (e.g. WORK-...)." },
                    "archived": { "type": "boolean", "description": "True to archive (default), false to unarchive." },
                },
                "required": ["issue"],
            }),
        ),
        tool_def(
            "archive_done",
            "Archive all non-archived done and canceled issues, optionally scoped to one project.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Optional project id to scope archiving to." },
                },
            }),
        ),
        tool_def(
            "claim_run",
            "Claim a specific queued run (or expired running run) by ID for a lease so you can finish it with `finish_run`.",
            false,
            json!({
                "type": "object",
                "required": ["run_id"],
                "properties": {
                    "run_id": { "type": "string", "description": "Run ID to claim (e.g. RUN-...)." },
                    "lease_seconds": { "type": "integer", "description": "Lease duration in seconds (default 300)." }
                }
            }),
        ),
        tool_def(
            "finish_run",
            "Finish an active run held by the calling agent, reporting outcome, optional comment/error, and token usage/cost.",
            false,
            json!({
                "type": "object",
                "properties": {
                    "run_id": { "type": "string", "description": "Run id (e.g. RUN-...)." },
                    "outcome": {
                        "type": "string",
                        "enum": ["done", "approved", "changes_requested", "failed"],
                    },
                    "comment": { "type": "string" },
                    "error": { "type": "string" },
                    "usage": {
                        "type": "object",
                        "properties": {
                            "model": { "type": "string" },
                            "input_tokens": { "type": "integer" },
                            "output_tokens": { "type": "integer" },
                            "cache_read_tokens": { "type": "integer" },
                            "cost_usd": { "type": "number" },
                        },
                    },
                },
                "required": ["run_id", "outcome"],
            }),
        ),
        tool_def(
            "flag_error",
            "Flag a structured error or warning (e.g. missing tool/CLI, failed MCP server, or blocker) on a project, issue, or active run so it surfaces immediately in the UI. Optionally fails the active run when `fail_run=true`.",
            false,
            json!({
                "type": "object",
                "required": ["message"],
                "properties": {
                    "message": { "type": "string", "description": "Concise description of the error or warning." },
                    "severity": {
                        "type": "string",
                        "enum": ["warning", "error"],
                        "description": "Defaults to \"error\"."
                    },
                    "project": { "type": "string", "description": "Optional project id (e.g. PRJ-...)." },
                    "issue": { "type": "string", "description": "Optional issue id (e.g. WORK-...). Posts a comment on the issue." },
                    "run_id": { "type": "string", "description": "Optional active run id (e.g. RUN-...)." },
                    "fail_run": { "type": "boolean", "description": "If true and run_id is set, finish the run with outcome=failed." }
                }
            }),
        ),
    ];

    json!({ "tools": tools })
}

fn is_read_only_tool(name: &str) -> bool {
    matches!(
        name,
        "list_projects"
            | "show_project"
            | "list_issues"
            | "show_issue"
            | "plan_status"
            | "export_plan"
            | "list_schedules"
            | "list_runs"
            | "list_workflows"
            | "list_workflow_runs"
            | "list_webhooks"
            | "list_agent_profiles"
            | "list_agent_types"
            | "get_plan_review"
            | "wait_for_plan_review"
    )
}

fn handle_tools_call(
    store: &Store,
    agent: &str,
    params: &Value,
    now: i64,
    webhooks: &mut Vec<(String, Value)>,
    mutated: &mut bool,
) -> Result<Value, (i64, String)> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| (-32602, "tools/call requires string 'name'".to_string()))?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    if !args.is_object() {
        return Ok(tool_error("tool arguments must be a JSON object"));
    }

    match dispatch_tool(store, agent, name, &args, now, webhooks) {
        Ok(value) => {
            *mutated = if name == "start_build" {
                value.get("already_queued").and_then(Value::as_bool) != Some(true)
            } else {
                !is_read_only_tool(name)
            };
            Ok(tool_ok(&value))
        }
        Err(message) => Ok(tool_error(message)),
    }
}

fn tool_ok(value: &Value) -> Value {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": value,
        "isError": false,
    })
}

fn tool_error(message: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": message.into() }],
        "isError": true,
    })
}

fn dispatch_tool(
    store: &Store,
    agent: &str,
    name: &str,
    args: &Value,
    now: i64,
    webhooks: &mut Vec<(String, Value)>,
) -> Result<Value, String> {
    match name {
        // Read-only tools
        "list_projects" => {
            let projects = store.projects().map_err(err_text)?;
            Ok(json!({ "projects": projects }))
        }
        "show_project" => {
            let project_id = req_str(args, "project")?;
            let project = store.project(project_id).map_err(err_text)?;
            let milestones = store.milestones(project_id).map_err(err_text)?;
            let issues = store.project_issues(project_id).map_err(err_text)?;
            Ok(json!({
                "project": project,
                "milestones": milestones,
                "issues": issues,
            }))
        }
        "plan_status" => {
            let project_id = req_str(args, "project")?;
            let status = plan::plan_status(store, project_id, now).map_err(err_text)?;
            serde_json::to_value(status).map_err(err_text)
        }
        "export_plan" => {
            let project_id = req_str(args, "project")?;
            let markdown = plan::render_markdown(store, project_id, now).map_err(err_text)?;
            Ok(json!({
                "project": project_id,
                "markdown": markdown,
            }))
        }
        "list_issues" => {
            let project = opt_str(args, "project")?;
            let state = opt_str(args, "state")?
                .map(IssueState::parse)
                .transpose()
                .map_err(err_text)?;
            let label = opt_str(args, "label")?;
            let ready_only = opt_bool(args, "ready_only")?.unwrap_or(false);

            let mut issues = match project {
                Some(project_id) => store.project_issues(project_id).map_err(err_text)?,
                None => store.issues().map_err(err_text)?,
            };
            if let Some(target_state) = state {
                issues.retain(|issue| issue.state == target_state);
            }
            if let Some(target_label) = label {
                issues.retain(|issue| issue.labels.iter().any(|l| l == target_label));
            }
            if ready_only {
                let blocked_ids = open_blocked_issue_ids(store, &issues).map_err(err_text)?;
                issues.retain(|issue| {
                    issue.state == IssueState::Todo
                        && issue.lease_until.is_none_or(|until| until <= now)
                        && !blocked_ids.contains(issue.id.as_str())
                });
            }
            Ok(json!({ "issues": issues }))
        }
        "show_issue" => {
            let id = req_str(args, "id")?;
            let issue = store.issue(id).map_err(err_text)?;
            let criteria = checklist::checkboxes(&issue.body);
            let links = store.links_for_issue(id).map_err(err_text)?;
            let attachments = store.attachments(id).map_err(err_text)?;
            let comments = store.comments(id).map_err(err_text)?;
            let mut value = json!({
                "issue": issue,
                "criteria": criteria,
                "links": links,
                "attachments": attachments,
                "comments": comments,
            });
            if let Some(project) = issue
                .project
                .as_deref()
                .and_then(|project_id| store.project(project_id).ok())
                && let Some(ref repo) = project.repo
                && let Some(map) = value.as_object_mut()
            {
                map.insert("project_repo".to_string(), json!(repo));
                map.insert(
                    "project_default_branch".to_string(),
                    json!(project.default_branch),
                );
            }
            Ok(value)
        }
        "list_schedules" => {
            let schedules = automation::list_schedules(store).map_err(err_text)?;
            Ok(json!({ "schedules": schedules }))
        }
        "list_webhooks" => {
            let hooks = webhooks::list_webhooks(store).map_err(err_text)?;
            Ok(json!({ "webhooks": hooks }))
        }
        "list_workflows" => {
            let workflows = automation::list_workflows(store).map_err(err_text)?;
            Ok(json!({ "workflows": workflows }))
        }
        "list_workflow_runs" => {
            let workflow_id = opt_str(args, "workflow_id")?;
            let issue_id = opt_str(args, "issue_id")?;
            let runs =
                automation::list_workflow_runs(store, workflow_id, issue_id).map_err(err_text)?;
            Ok(json!({ "workflow_runs": runs }))
        }
        "list_runs" => {
            let run_agent = opt_str(args, "agent")?;
            let status = opt_str(args, "status")?
                .map(RunStatus::parse)
                .transpose()
                .map_err(err_text)?;
            let limit = match opt_i64(args, "limit")? {
                Some(n) if n < 1 => {
                    return Err("limit must be at least 1".to_string());
                }
                Some(n) => (n as usize).min(MAX_RUN_LIMIT),
                None => DEFAULT_RUN_LIMIT,
            };
            let runs = automation::list_runs(store, run_agent, status, limit).map_err(err_text)?;
            Ok(json!({ "runs": runs }))
        }
        "list_agent_profiles" => {
            let profiles = store.list_agent_profiles().map_err(err_text)?;
            Ok(json!({ "agent_profiles": profiles }))
        }
        "list_agent_types" => {
            let types = store.list_agent_types().map_err(err_text)?;
            Ok(json!({ "agent_types": types }))
        }
        // Mutating tools
        "create_plan" => {
            let input: CreatePlanInput =
                serde_json::from_value(args.clone()).map_err(|e| format!("bad arguments: {e}"))?;
            let created = plan::create_plan(store, &input, agent, now).map_err(err_text)?;
            serde_json::to_value(created).map_err(err_text)
        }
        "add_plan_steps" => {
            let project_id = req_str(args, "project")?;
            let input: AddStepsInput =
                serde_json::from_value(args.clone()).map_err(|e| format!("bad arguments: {e}"))?;
            let created =
                plan::add_steps(store, project_id, &input, agent, now).map_err(err_text)?;
            serde_json::to_value(created).map_err(err_text)
        }
        "approve_plan" => {
            let project_id = req_str(args, "project")?;
            let approval_status = opt_str(args, "approval_status")?
                .map(ApprovalStatus::parse)
                .transpose()
                .map_err(err_text)?
                .unwrap_or(ApprovalStatus::Approved);
            let note = opt_str(args, "note")?.map(str::to_string);
            let req = ReviewRequest {
                status: Some(approval_status),
                note,
                ..ReviewRequest::default()
            };
            let (result, triggered) =
                plan::submit_review(store, project_id, &req, agent, now).map_err(err_text)?;
            for (run, url) in &triggered {
                if let Some(url) = url.as_deref().filter(|u| !u.trim().is_empty()) {
                    webhooks.push((url.to_string(), crate::http::run_webhook_payload(run)));
                }
            }
            let mut value = serde_json::to_value(result.project).map_err(err_text)?;
            attach_triggered_runs(&mut value, triggered)?;
            Ok(value)
        }
        "update_plan" => {
            let project_id = req_str(args, "project")?;
            let patch: ProjectPatch =
                serde_json::from_value(args.clone()).map_err(|e| format!("bad arguments: {e}"))?;
            let project = store
                .update_project_by(project_id, &patch, agent, now)
                .map_err(err_text)?;
            serde_json::to_value(project).map_err(err_text)
        }
        "start_build" => {
            let project_id = req_str(args, "project")?;
            let req: StartBuildRequest =
                serde_json::from_value(args.clone()).map_err(|e| format!("bad arguments: {e}"))?;
            let result =
                plan::start_build(store, project_id, &req, agent, now).map_err(err_text)?;
            serde_json::to_value(result).map_err(err_text)
        }
        "get_plan_review" => {
            let project_id = req_str(args, "project")?;
            let after_version = args.get("after_version").and_then(Value::as_i64);
            let review =
                plan::get_plan_review(store, project_id, after_version).map_err(err_text)?;
            serde_json::to_value(review).map_err(err_text)
        }
        "submit_plan_spec" => {
            let project_id = req_str(args, "project")?;
            let spec = req_str(args, "spec")?.to_string();
            let base_spec_version = args.get("base_spec_version").and_then(Value::as_i64);
            let note = opt_str(args, "note")?.map(str::to_string);
            let resolve_comments: Vec<ResolveSpecCommentInput> = match args.get("resolve_comments")
            {
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|e| format!("bad resolve_comments: {e}"))?,
                None => Vec::new(),
            };
            let req = ReviewRequest {
                spec: Some(spec),
                base_spec_version,
                note,
                resolve_comments,
                ..ReviewRequest::default()
            };
            let (result, triggered) =
                plan::submit_review(store, project_id, &req, agent, now).map_err(err_text)?;
            for (run, url) in &triggered {
                if let Some(url) = url.as_deref().filter(|u| !u.trim().is_empty()) {
                    webhooks.push((url.to_string(), crate::http::run_webhook_payload(run)));
                }
            }
            let mut value = serde_json::to_value(result).map_err(err_text)?;
            attach_triggered_runs(&mut value, triggered)?;
            Ok(value)
        }
        "resolve_spec_comment" => {
            let project_id = req_str(args, "project")?;
            let comment_id = req_str(args, "comment_id")?;
            let status = opt_str(args, "status")?.unwrap_or("resolved");
            let resolution_note = opt_str(args, "resolution_note")?;
            let comment = plan::update_spec_comment(
                store,
                project_id,
                comment_id,
                status,
                resolution_note,
                agent,
                now,
            )
            .map_err(err_text)?;
            serde_json::to_value(comment).map_err(err_text)
        }
        "wait_for_plan_review" => {
            let project_id = req_str(args, "project")?;
            let after_version = args.get("after_version").and_then(Value::as_i64);
            let review =
                plan::get_plan_review(store, project_id, after_version).map_err(err_text)?;
            let changed = after_version.is_none_or(|v| review.spec_version > v);
            if changed {
                let mut value = serde_json::to_value(review).map_err(err_text)?;
                if let Some(map) = value.as_object_mut() {
                    map.insert("timed_out".to_string(), json!(false));
                }
                Ok(value)
            } else {
                Ok(json!({
                    "timed_out": true,
                    "project_id": review.project_id,
                    "spec_version": review.spec_version,
                    "approval_status": review.approval_status,
                }))
            }
        }
        "next_step" => {
            let project_id = req_str(args, "project")?;
            let lease_secs = lease_secs_arg(args)?;
            let force = opt_bool(args, "force")?.unwrap_or(false);
            let next = plan::next_step(store, project_id, agent, lease_secs, force, now)
                .map_err(err_text)?;
            match next {
                Some(context) => serde_json::to_value(context).map_err(err_text),
                None => Ok(json!({ "step": null })),
            }
        }
        "complete_step" => {
            let issue_id = req_str(args, "issue")?;
            let input: CompleteStepInput =
                serde_json::from_value(args.clone()).map_err(|e| format!("bad arguments: {e}"))?;
            let completed =
                plan::complete_step(store, issue_id, agent, &input, now).map_err(err_text)?;
            serde_json::to_value(completed).map_err(err_text)
        }
        "create_issue" => {
            let title = req_str(args, "title")?;
            let body = opt_str(args, "body")?.unwrap_or("");
            let project = opt_str(args, "project")?;
            let milestone = opt_str(args, "milestone")?;
            let parent = opt_str(args, "parent")?;
            let state = opt_str(args, "state")?
                .map(IssueState::parse)
                .transpose()
                .map_err(err_text)?;
            let priority = opt_i64(args, "priority")?.unwrap_or(0);
            let position = opt_f64(args, "position")?.unwrap_or(0.0);
            let labels = opt_string_vec(args, "labels")?.unwrap_or_default();
            let verification = opt_str(args, "verification")?.unwrap_or("");

            let issue = store
                .create_issue_in(
                    &IssueDraft {
                        title,
                        body,
                        project,
                        milestone,
                        parent,
                        state,
                        priority,
                        position,
                        labels: &labels,
                        verification,
                    },
                    now,
                )
                .map_err(err_text)?;
            let mut value = serde_json::to_value(&issue).map_err(err_text)?;
            let triggered =
                automation::on_issue_created(store, &issue, agent, now).map_err(err_text)?;
            attach_triggered_runs(&mut value, triggered)?;
            Ok(value)
        }
        "update_issue" => {
            let id = req_str(args, "id")?;
            let patch: IssuePatch =
                serde_json::from_value(args.clone()).map_err(|e| format!("bad arguments: {e}"))?;
            let (issue, previous_state) = store.update_issue(id, &patch, now).map_err(err_text)?;
            let mut value = serde_json::to_value(&issue).map_err(err_text)?;
            if let Some(prev) = previous_state {
                let triggered = automation::on_issue_state_changed(
                    store,
                    &issue,
                    prev,
                    issue.state,
                    agent,
                    now,
                )
                .map_err(err_text)?;
                attach_triggered_runs(&mut value, triggered)?;
                if issue.state == IssueState::Done
                    && prev != IssueState::Done
                    && let Some(project_id) = issue.project.as_deref()
                {
                    let _ = plan::maybe_auto_advance(store, project_id, agent, now);
                }
            }
            Ok(value)
        }
        "check_item" => {
            let id = req_str(args, "id")?;
            let item = req_str(args, "item")?;
            let done = opt_bool(args, "done")?.unwrap_or(true);
            let (issue, criteria) =
                plan::check_issue_item(store, id, item, done, agent, now).map_err(err_text)?;
            Ok(json!({
                "issue": issue,
                "criteria": criteria,
            }))
        }
        "claim_issue" => {
            let id = req_str(args, "id")?;
            let lease_secs = lease_secs_arg(args)?;
            let issue = store.claim(id, agent, now, lease_secs).map_err(err_text)?;
            serde_json::to_value(issue).map_err(err_text)
        }
        "renew_claim" => {
            let id = req_str(args, "id")?;
            let lease_secs = lease_secs_arg(args)?;
            let issue = store.renew(id, agent, now, lease_secs).map_err(err_text)?;
            serde_json::to_value(issue).map_err(err_text)
        }
        "release_issue" => {
            let id = req_str(args, "id")?;
            let issue = store.release(id, agent, now).map_err(err_text)?;
            serde_json::to_value(issue).map_err(err_text)
        }
        "comment_issue" => {
            let id = req_str(args, "id")?;
            let body = req_str(args, "body")?;
            let comment = store.comment(id, agent, body, now).map_err(err_text)?;
            let issue = store.issue(id).map_err(err_text)?;
            let mut value = serde_json::to_value(&comment).map_err(err_text)?;
            let triggered = automation::on_comment_created(store, &issue, &comment, agent, now)
                .map_err(err_text)?;
            attach_triggered_runs(&mut value, triggered)?;
            Ok(value)
        }
        "link_issues" => {
            let issue = req_str(args, "issue")?;
            let other = req_str(args, "other")?;
            let kind = LinkKind::parse(req_str(args, "kind")?).map_err(err_text)?;
            let link = store.add_link(issue, other, kind).map_err(err_text)?;
            serde_json::to_value(link).map_err(err_text)
        }
        "unlink_issues" => {
            let id = req_str(args, "id")?;
            let other = req_str(args, "other")?;
            let kind = LinkKind::parse(req_str(args, "kind")?).map_err(err_text)?;
            store.remove_link(id, other, kind).map_err(err_text)?;
            Ok(json!({ "ok": true }))
        }
        "attach_url" => {
            let issue = req_str(args, "issue")?;
            let url = req_str(args, "url")?;
            let label = opt_str(args, "label")?.unwrap_or("");
            let attachment = store
                .attach_url(issue, url, label, agent, now)
                .map_err(err_text)?;
            serde_json::to_value(attachment).map_err(err_text)
        }
        "create_schedule" => {
            let input: ScheduleInput =
                serde_json::from_value(args.clone()).map_err(|e| format!("bad arguments: {e}"))?;
            let schedule =
                automation::create_schedule(store, &input, agent, now).map_err(err_text)?;
            serde_json::to_value(schedule).map_err(err_text)
        }
        "trigger_schedule" => {
            let id = req_str(args, "id")?;
            let (run, webhook_url) =
                automation::trigger_schedule(store, id, agent, now).map_err(err_text)?;
            Ok(json!({
                "run": run,
                "webhook_url": webhook_url,
            }))
        }
        "create_webhook" => {
            let input: WebhookInput =
                serde_json::from_value(args.clone()).map_err(|e| format!("bad arguments: {e}"))?;
            let created = webhooks::create_webhook(store, &input, agent, now).map_err(err_text)?;
            serde_json::to_value(created).map_err(err_text)
        }
        "start_workflow" => {
            let workflow_id = req_str(args, "workflow_id")?;
            let issue_id = req_str(args, "issue_id")?;
            let (workflow_run, run) =
                automation::start_workflow(store, workflow_id, issue_id, agent, now)
                    .map_err(err_text)?;
            Ok(json!({
                "workflow_run": workflow_run,
                "run": run,
            }))
        }
        "signal_workflow_run" => {
            let workflow_run_id = req_str(args, "workflow_run_id")?;
            let outcome = RunOutcome::parse(req_str(args, "outcome")?).map_err(err_text)?;
            let comment = opt_str(args, "comment")?;
            let (workflow_run, run, posted_comment) = automation::signal_workflow_run(
                store,
                workflow_run_id,
                outcome,
                comment,
                agent,
                now,
            )
            .map_err(err_text)?;
            Ok(json!({
                "workflow_run": workflow_run,
                "run": run,
                "comment": posted_comment,
            }))
        }
        "next_run" => {
            let lease_secs = lease_secs_arg(args)?;
            let claimed =
                automation::claim_next_run(store, agent, lease_secs, now).map_err(err_text)?;
            match claimed {
                Some(run) => serde_json::to_value(run).map_err(err_text),
                None => Ok(json!({ "run": null })),
            }
        }
        "archive_project" => {
            let project_id = req_str(args, "project")?;
            let archived = opt_bool(args, "archived")?.unwrap_or(true);
            let project = store
                .set_project_archived(project_id, archived, agent, now)
                .map_err(err_text)?;
            serde_json::to_value(project).map_err(err_text)
        }
        "archive_issue" => {
            let issue_id = req_str(args, "issue")?;
            let archived = opt_bool(args, "archived")?.unwrap_or(true);
            let issue = store
                .set_issue_archived(issue_id, archived, agent, now)
                .map_err(err_text)?;
            serde_json::to_value(issue).map_err(err_text)
        }
        "archive_done" => {
            let project_id = opt_str(args, "project")?;
            let issues = store
                .archive_done_issues(project_id, agent, now)
                .map_err(err_text)?;
            Ok(json!({
                "archived": issues.len(),
                "issues": issues,
            }))
        }
        "claim_run" => {
            let run_id = req_str(args, "run_id")?;
            let lease_secs = opt_i64(args, "lease_seconds")?
                .unwrap_or(crate::http::DEFAULT_LEASE_SECS)
                .clamp(1, crate::http::MAX_LEASE_SECS);
            let run = automation::claim_run_by_id(store, run_id, agent, lease_secs, now)
                .map_err(err_text)?;
            serde_json::to_value(run).map_err(err_text)
        }
        "finish_run" => {
            let run_id = req_str(args, "run_id")?;
            let input: FinishRunInput =
                serde_json::from_value(args.clone()).map_err(|e| format!("bad arguments: {e}"))?;
            let finished =
                automation::finish_run(store, run_id, agent, &input, now).map_err(err_text)?;
            serde_json::to_value(finished).map_err(err_text)
        }
        "flag_error" => {
            let message = req_str(args, "message")?.trim().to_string();
            if message.is_empty() {
                return Err("message must not be empty".to_string());
            }
            let severity = match opt_str(args, "severity")? {
                Some("warning") => "warning",
                Some("error") | None => "error",
                Some(other) => {
                    return Err(format!("invalid severity: {other} (use warning or error)"));
                }
            };
            let project = opt_str(args, "project")?;
            let issue = opt_str(args, "issue")?;
            let run_id = opt_str(args, "run_id")?;
            let fail_run = opt_bool(args, "fail_run")?.unwrap_or(false);

            let label = if severity == "warning" { "FLAGGED WARNING" } else { "FLAGGED ERROR" };
            let formatted = format!("[{label}] {message}");

            let mut comment_id: Option<i64> = None;
            if let Some(iss) = issue {
                let c = store.comment(iss, agent, &formatted, now).map_err(err_text)?;
                comment_id = Some(c.id);
            }

            let detail = json!({
                "severity": severity,
                "message": message,
                "run_id": run_id,
                "fail_run": fail_run,
            });
            store
                .record_event(project, issue, agent, "agent_error_flagged", &detail, now)
                .map_err(err_text)?;

            let mut finished_run: Option<Value> = None;
            if fail_run && let Some(rid) = run_id {
                let finish = FinishRunInput {
                    outcome: crate::state::RunOutcome::Failed,
                    comment: if comment_id.is_some() {
                        None
                    } else {
                        Some(formatted.clone())
                    },
                    error: Some(message.clone()),
                    usage: Default::default(),
                };
                let run =
                    automation::finish_run(store, rid, agent, &finish, now).map_err(err_text)?;
                finished_run = Some(serde_json::to_value(run).map_err(err_text)?);
            }

            Ok(json!({
                "flagged": true,
                "severity": severity,
                "message": message,
                "comment_id": comment_id,
                "finished_run": finished_run,
            }))
        }
        _ => Err(format!("unknown tool: {name}")),
    }
}

// -----------------------------------------------------------------------------
// resources/list, resources/templates/list & resources/read
// -----------------------------------------------------------------------------

fn handle_resources_list() -> Value {
    json!({
        "resources": [
            {
                "uri": "monkeys://plans",
                "name": "plans",
                "description": "All projects with plan status counts.",
                "mimeType": "application/json",
            },
            {
                "uri": "monkeys://ready",
                "name": "ready",
                "description": "All ready unclaimed issues across projects.",
                "mimeType": "text/markdown",
            },
        ],
    })
}

fn handle_resource_templates_list() -> Value {
    json!({
        "resourceTemplates": [
            {
                "uriTemplate": "monkeys://plan/{project}",
                "name": "plan",
                "description": "Full Markdown export of a project plan.",
                "mimeType": "text/markdown",
            },
            {
                "uriTemplate": "monkeys://issue/{id}",
                "name": "issue",
                "description": "Full issue brief with criteria, links, attachments, comments, and claim status.",
                "mimeType": "text/markdown",
            },
        ],
    })
}

fn handle_resources_read(store: &Store, params: &Value, now: i64) -> Result<Value, (i64, String)> {
    let uri = params
        .get("uri")
        .and_then(Value::as_str)
        .ok_or_else(|| (-32602, "resources/read requires string 'uri'".to_string()))?;

    if uri == "monkeys://plans" {
        let projects = store.projects().map_err(work_rpc_error)?;
        let mut summaries = Vec::with_capacity(projects.len());
        for project in projects {
            let status = plan::plan_status(store, &project.id, now).map_err(work_rpc_error)?;
            summaries.push(json!({
                "id": project.id,
                "name": project.name,
                "status": project.status,
                "approval_status": project.approval_status,
                "counts": status.counts,
            }));
        }
        let text = serde_json::to_string_pretty(&summaries)
            .map_err(|e| (-32603, format!("failed to serialize plans: {e}")))?;
        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": text,
            }],
        }));
    }

    if uri == "monkeys://ready" {
        let text = render_ready_markdown(store, now).map_err(work_rpc_error)?;
        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "text/markdown",
                "text": text,
            }],
        }));
    }

    if let Some(project_id) = uri.strip_prefix("monkeys://plan/") {
        if project_id.is_empty() || project_id.contains('/') {
            return Err((-32002, format!("resource not found: {uri}")));
        }
        let text = plan::render_markdown(store, project_id, now).map_err(work_rpc_error)?;
        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "text/markdown",
                "text": text,
            }],
        }));
    }

    if let Some(issue_id) = uri.strip_prefix("monkeys://issue/") {
        if issue_id.is_empty() || issue_id.contains('/') {
            return Err((-32002, format!("resource not found: {uri}")));
        }
        let text = render_issue_markdown(store, issue_id, now).map_err(work_rpc_error)?;
        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "text/markdown",
                "text": text,
            }],
        }));
    }

    Err((-32002, format!("resource not found: {uri}")))
}

fn render_ready_markdown(store: &Store, now: i64) -> Result<String, WorkError> {
    let projects = store.projects()?;
    let mut out = String::new();
    let _ = writeln!(out, "# Ready Issues");
    let mut any = false;

    for project in &projects {
        let status = plan::plan_status(store, &project.id, now)?;
        if status.ready.is_empty() {
            continue;
        }
        any = true;
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "## {} ({}, {})",
            project.name, project.id, project.approval_status
        );
        let _ = writeln!(out);
        for issue in &status.ready {
            write_ready_line(&mut out, issue);
        }
    }

    // Include unprojected ready issues as well so nothing unclaimed is hidden.
    let all_issues = store.issues()?;
    let unprojected: Vec<Issue> = all_issues
        .into_iter()
        .filter(|issue| {
            issue.project.is_none()
                && issue.state == IssueState::Todo
                && issue.lease_until.is_none_or(|until| until <= now)
        })
        .collect();
    if !unprojected.is_empty() {
        let blocked = open_blocked_issue_ids(store, &unprojected)?;
        let ready_unprojected: Vec<&Issue> = unprojected
            .iter()
            .filter(|issue| !blocked.contains(issue.id.as_str()))
            .collect();
        if !ready_unprojected.is_empty() {
            any = true;
            let _ = writeln!(out);
            let _ = writeln!(out, "## Unprojected");
            let _ = writeln!(out);
            for issue in ready_unprojected {
                write_ready_line(&mut out, issue);
            }
        }
    }

    if !any {
        let _ = writeln!(out);
        let _ = writeln!(out, "_No ready unclaimed issues._");
    }

    Ok(out)
}

fn write_ready_line(out: &mut String, issue: &Issue) {
    let mut meta = Vec::new();
    if issue.priority > 0 {
        meta.push(format!("p{}", issue.priority));
    }
    if !issue.labels.is_empty() {
        meta.push(format!("labels: {}", issue.labels.join(", ")));
    }
    if meta.is_empty() {
        let _ = writeln!(out, "- **{}** {}", issue.id, issue.title);
    } else {
        let _ = writeln!(
            out,
            "- **{}** {} ({})",
            issue.id,
            issue.title,
            meta.join(", ")
        );
    }
}

fn render_issue_markdown(store: &Store, issue_id: &str, now: i64) -> Result<String, WorkError> {
    let issue = store.issue(issue_id)?;
    let criteria = checklist::checkboxes(&issue.body);
    let links = store.links_for_issue(issue_id)?;
    let attachments = store.attachments(issue_id)?;
    let comments = store.comments(issue_id)?;

    let mut out = String::new();
    let _ = writeln!(out, "# {} ({})", issue.title, issue.id);
    let _ = writeln!(out);
    let _ = writeln!(out, "- **State:** {}", issue.state);
    if let Some(ref project_id) = issue.project {
        let _ = writeln!(out, "- **Project:** {project_id}");
        if let Ok(project) = store.project(project_id)
            && let Some(ref repo) = project.repo
        {
            let _ = writeln!(out, "- **Repo:** {repo}");
            let _ = writeln!(out, "- **Default branch:** {}", project.default_branch);
        }
    }
    if let Some(ref milestone) = issue.milestone {
        let _ = writeln!(out, "- **Milestone:** {milestone}");
    }
    if let Some(ref parent) = issue.parent {
        let _ = writeln!(out, "- **Parent:** {parent}");
    }
    if issue.priority > 0 {
        let _ = writeln!(out, "- **Priority:** p{}", issue.priority);
    }
    if !issue.labels.is_empty() {
        let _ = writeln!(out, "- **Labels:** {}", issue.labels.join(", "));
    }
    match (&issue.claimed_by, issue.lease_until) {
        (Some(by), Some(until)) if until > now => {
            let _ = writeln!(out, "- **Claim:** claimed by {by} until {until}");
        }
        (Some(by), Some(until)) => {
            let _ = writeln!(out, "- **Claim:** lease expired ({by}, expired at {until})");
        }
        (Some(by), None) => {
            let _ = writeln!(out, "- **Claim:** claimed by {by}");
        }
        _ => {
            let _ = writeln!(out, "- **Claim:** unclaimed");
        }
    }

    if !issue.body.trim().is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Description");
        let _ = writeln!(out);
        let _ = writeln!(out, "{}", issue.body.trim());
    }

    if !criteria.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Criteria");
        let _ = writeln!(out);
        for item in &criteria {
            let mark = if item.ticked { "x" } else { " " };
            let _ = writeln!(out, "- [{mark}] {}. {}", item.index, item.text);
        }
    }

    if !issue.verification.trim().is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Verification");
        let _ = writeln!(out);
        let _ = writeln!(out, "{}", issue.verification.trim());
    }

    if !links.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Links");
        let _ = writeln!(out);
        for link in &links {
            match link.kind {
                LinkKind::Blocks if link.issue == issue.id => {
                    let _ = writeln!(out, "- blocks {}", link.other);
                }
                LinkKind::Blocks => {
                    let _ = writeln!(out, "- blocked by {}", link.issue);
                }
                LinkKind::Related => {
                    let other = if link.issue == issue.id {
                        &link.other
                    } else {
                        &link.issue
                    };
                    let _ = writeln!(out, "- related to {other}");
                }
                LinkKind::Duplicate if link.issue == issue.id => {
                    let _ = writeln!(out, "- duplicate of {}", link.other);
                }
                LinkKind::Duplicate => {
                    let _ = writeln!(out, "- duplicated by {}", link.issue);
                }
            }
        }
    }

    if !attachments.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Attachments");
        let _ = writeln!(out);
        for att in &attachments {
            if att.label.trim().is_empty() {
                let _ = writeln!(out, "- {} (added by {})", att.url, att.added_by);
            } else {
                let _ = writeln!(
                    out,
                    "- [{}]({}) (added by {})",
                    att.label, att.url, att.added_by
                );
            }
        }
    }

    if !comments.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Comments");
        for comment in &comments {
            let _ = writeln!(out);
            let _ = writeln!(out, "### {} ({})", comment.agent, comment.created_at);
            let _ = writeln!(out);
            let _ = writeln!(out, "{}", comment.body.trim());
        }
    }

    Ok(out)
}

// -----------------------------------------------------------------------------
// prompts/list & prompts/get
// -----------------------------------------------------------------------------

fn handle_prompts_list() -> Value {
    json!({
        "prompts": [
            {
                "name": "draft-plan",
                "description": "Draft a structured project plan with milestones, issues, acceptance criteria, and dependencies.",
                "arguments": [
                    {
                        "name": "goal",
                        "description": "The outcome or feature the plan should achieve.",
                        "required": true,
                    },
                    {
                        "name": "project",
                        "description": "Optional existing project id to extend instead of creating a new one.",
                        "required": false,
                    },
                ],
            },
            {
                "name": "review-plan",
                "description": "Review a project plan for missing steps, vague criteria, dependency gaps, and readiness.",
                "arguments": [
                    {
                        "name": "project",
                        "description": "Project id to review.",
                        "required": true,
                    },
                ],
            },
            {
                "name": "execute-next",
                "description": "Claim and execute the next ready step in an approved project plan.",
                "arguments": [
                    {
                        "name": "project",
                        "description": "Project id to work on.",
                        "required": true,
                    },
                ],
            },
            {
                "name": "handoff",
                "description": "Write a concise handoff note summarizing progress, blockers, verification, and next steps.",
                "arguments": [
                    {
                        "name": "project",
                        "description": "Project id.",
                        "required": true,
                    },
                    {
                        "name": "issue",
                        "description": "Optional specific issue id being handed off.",
                        "required": false,
                    },
                ],
            },
            {
                "name": "plan-standup",
                "description": "Produce a short standup report covering completed work, in-progress work, ready queue, and bottlenecks.",
                "arguments": [
                    {
                        "name": "project",
                        "description": "Project id to report on.",
                        "required": true,
                    },
                ],
            },
        ],
    })
}

fn handle_prompts_get(store: &Store, params: &Value, now: i64) -> Result<Value, (i64, String)> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| (-32602, "prompts/get requires string 'name'".to_string()))?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    if !args.is_object() {
        return Err((
            -32602,
            "prompts/get 'arguments' must be an object".to_string(),
        ));
    }

    let (description, text) = match name {
        "draft-plan" => {
            let goal = req_str(&args, "goal").map_err(|m| (-32602, m))?;
            let project = opt_str(&args, "project").map_err(|m| (-32602, m))?;
            let mut text = format!(
                "Draft a concrete, acyclic execution plan to achieve the following goal:\n\n{goal}\n\n"
            );
            if let Some(project_id) = project {
                let _ = writeln!(
                    text,
                    "Extend existing project `{project_id}` using `add_plan_steps`. First inspect `monkeys://plan/{project_id}` or `export_plan` to avoid duplicating existing steps."
                );
                if let Ok(md) = plan::render_markdown(store, project_id, now) {
                    let _ = write!(text, "\nCurrent plan:\n\n{md}");
                }
            } else {
                text.push_str(
                    "Use `create_plan` to save milestones, issues (with `ref` keys and `blocked_by` edges), and Markdown checkbox acceptance criteria (`- [ ] ...`).",
                );
            }
            ("Draft a structured project plan.", text)
        }
        "review-plan" => {
            let project_id = req_str(&args, "project").map_err(|m| (-32602, m))?;
            let md = plan::render_markdown(store, project_id, now).map_err(work_rpc_error)?;
            let text = format!(
                "Review project `{project_id}` for completeness, clear acceptance criteria, missing dependencies, and execution risk.\n\
                 If the plan is ready, call `approve_plan` with `approval_status: \"approved\"`. Otherwise call `approve_plan` with `approval_status: \"changes_requested\"` and a specific note.\n\n\
                 Current plan:\n\n{md}"
            );
            ("Review a project plan before execution.", text)
        }
        "execute-next" => {
            let project_id = req_str(&args, "project").map_err(|m| (-32602, m))?;
            let status = plan::plan_status(store, project_id, now).map_err(work_rpc_error)?;
            let text = format!(
                "Call `next_step` for project `{project_id}` ({name}, approval: {approval}, {ready} ready, {blocked} blocked, {done}/{total} done).\n\
                 Read the returned issue body, criteria, project spec, and blocker handoff comments carefully.\n\
                 Implement the change, verify every acceptance criterion, attach any PR or artifact URLs, and finish with `complete_step` (including a clear `verification` summary).\n\
                 If this work takes longer than your lease, renew it with `renew_claim`. If blocked, comment and release with `release_issue`.",
                name = status.project.name,
                approval = status.project.approval_status,
                ready = status.counts.ready,
                blocked = status.counts.blocked,
                done = status.counts.done,
                total = status.counts.total,
            );
            ("Claim and execute the next ready step.", text)
        }
        "handoff" => {
            let project_id = req_str(&args, "project").map_err(|m| (-32602, m))?;
            let issue_id = opt_str(&args, "issue").map_err(|m| (-32602, m))?;
            let mut text = format!(
                "Prepare a concise handoff note for project `{project_id}` covering completed work, remaining acceptance criteria, blockers, verification performed, and recommended next actions.\n"
            );
            if let Some(id) = issue_id {
                let brief = render_issue_markdown(store, id, now).map_err(work_rpc_error)?;
                let _ = write!(
                    text,
                    "\nPost the handoff on `{id}` using `comment_issue` and release it with `release_issue` if leaving it unclaimed.\n\nIssue brief:\n\n{brief}"
                );
            } else {
                let status = plan::plan_status(store, project_id, now).map_err(work_rpc_error)?;
                let _ = write!(
                    text,
                    "\nProject status: {}/{} done, {} in progress, {} ready, {} blocked.",
                    status.counts.done,
                    status.counts.total,
                    status.counts.in_progress,
                    status.counts.ready,
                    status.counts.blocked
                );
            }
            ("Write a handoff note for a project or issue.", text)
        }
        "plan-standup" => {
            let project_id = req_str(&args, "project").map_err(|m| (-32602, m))?;
            let status = plan::plan_status(store, project_id, now).map_err(work_rpc_error)?;
            let bottlenecks = if status.bottlenecks.is_empty() {
                "none".to_string()
            } else {
                status
                    .bottlenecks
                    .iter()
                    .take(5)
                    .map(|b| format!("{} ({} unblocked)", b.issue.id, b.unblocks_count))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let text = format!(
                "Summarize a standup update for project `{project_id}` ({name}):\n\
                 - Progress: {done}/{total} issues done, {criteria_done}/{criteria_total} criteria checked\n\
                 - In progress: {in_progress}\n\
                 - In review: {in_review}\n\
                 - Ready queue: {ready}\n\
                 - Blocked: {blocked}\n\
                 - Top bottlenecks: {bottlenecks}\n\n\
                 Highlight risks, suggest who should claim the next ready items, and call out any blocked issues needing review.",
                name = status.project.name,
                done = status.counts.done,
                total = status.counts.total,
                criteria_done = status.counts.criteria_done,
                criteria_total = status.counts.criteria_total,
                in_progress = status.counts.in_progress,
                in_review = status.counts.in_review,
                ready = status.counts.ready,
                blocked = status.counts.blocked,
            );
            ("Generate a concise standup summary for a project.", text)
        }
        _ => return Err((-32602, format!("unknown prompt: {name}"))),
    };

    Ok(json!({
        "description": description,
        "messages": [
            {
                "role": "user",
                "content": {
                    "type": "text",
                    "text": text,
                },
            },
        ],
    }))
}

// -----------------------------------------------------------------------------
// Argument & helper utilities
// -----------------------------------------------------------------------------

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing required string argument '{key}'"))
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("argument '{key}' must be a string")),
    }
}

fn opt_bool(args: &Value, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("argument '{key}' must be a boolean")),
    }
}

fn opt_i64(args: &Value, key: &str) -> Result<Option<i64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .map(Some)
            .ok_or_else(|| format!("argument '{key}' must be an integer")),
        Some(_) => Err(format!("argument '{key}' must be an integer")),
    }
}

fn opt_f64(args: &Value, key: &str) -> Result<Option<f64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_f64()
            .map(Some)
            .ok_or_else(|| format!("argument '{key}' must be a number")),
        Some(_) => Err(format!("argument '{key}' must be a number")),
    }
}

fn opt_string_vec(args: &Value, key: &str) -> Result<Option<Vec<String>>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let s = item
                    .as_str()
                    .ok_or_else(|| format!("argument '{key}' must be an array of strings"))?;
                out.push(s.to_string());
            }
            Ok(Some(out))
        }
        Some(_) => Err(format!("argument '{key}' must be an array of strings")),
    }
}

fn lease_secs_arg(args: &Value) -> Result<i64, String> {
    Ok(opt_i64(args, "lease_seconds")?
        .unwrap_or(DEFAULT_LEASE_SECS)
        .clamp(1, MAX_LEASE_SECS))
}

fn open_blocked_issue_ids(store: &Store, issues: &[Issue]) -> Result<HashSet<String>, WorkError> {
    let mut state_cache: HashMap<String, IssueState> = issues
        .iter()
        .map(|issue| (issue.id.clone(), issue.state))
        .collect();
    let mut blocked = HashSet::new();

    for issue in issues {
        if !issue.state.is_open() {
            continue;
        }
        let links = store.links_for_issue(&issue.id)?;
        for link in links {
            if link.kind != LinkKind::Blocks || link.other != issue.id {
                continue;
            }
            let blocker_state = if let Some(&cached) = state_cache.get(&link.issue) {
                cached
            } else {
                let state = store.issue(&link.issue)?.state;
                state_cache.insert(link.issue.clone(), state);
                state
            };
            if blocker_state.is_open() {
                blocked.insert(issue.id.clone());
                break;
            }
        }
    }
    Ok(blocked)
}

fn attach_triggered_runs(
    value: &mut Value,
    triggered: Vec<(automation::Run, Option<String>)>,
) -> Result<(), String> {
    if !triggered.is_empty()
        && let Some(map) = value.as_object_mut()
    {
        let runs: Vec<_> = triggered.into_iter().map(|(run, _)| run).collect();
        map.insert(
            "triggered_runs".to_string(),
            serde_json::to_value(runs).map_err(err_text)?,
        );
    }
    Ok(())
}

fn err_text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn work_rpc_error(error: WorkError) -> (i64, String) {
    let code = match error {
        WorkError::NotFound(_) => -32002,
        WorkError::Invalid(_) => -32602,
        WorkError::Held { .. } | WorkError::NotHolder { .. } | WorkError::Lapsed { .. } => -32001,
        WorkError::Conflict(_) => -32000,
        WorkError::Database(_) => -32603,
    };
    (code, error.to_string())
}

// -----------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000;

    fn call(store: &Store, agent: &str, request: Value) -> (u16, Value) {
        handle(store, agent, &request.to_string(), NOW)
    }

    fn call_tool(store: &Store, agent: &str, name: &str, arguments: Value) -> (bool, Value) {
        let (status, body) = call(
            store,
            agent,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": name,
                    "arguments": arguments,
                },
            }),
        );
        assert_eq!(status, 200);
        assert!(body.get("error").is_none(), "unexpected RPC error: {body}");
        let result = &body["result"];
        let is_error = result["isError"].as_bool().unwrap_or(false);
        let payload = if is_error {
            result["content"][0]["text"].clone()
        } else {
            result["structuredContent"].clone()
        };
        (is_error, payload)
    }

    #[test]
    fn initialize_advertises_tools_resources_and_prompts_capabilities() {
        let store = Store::in_memory().unwrap();
        let (status, body) = call(
            &store,
            "builder",
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": "test", "version": "1.0" },
                },
            }),
        );
        assert_eq!(status, 200);
        assert_eq!(body["result"]["protocolVersion"], "2025-06-18");
        assert!(body["result"]["capabilities"]["tools"].is_object());
        assert!(body["result"]["capabilities"]["resources"].is_object());
        assert!(body["result"]["capabilities"]["prompts"].is_object());
        assert_eq!(body["result"]["serverInfo"]["name"], "infinite-monkeys");
        assert!(
            body["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("finish_run")
        );

        let (notif_status, notif_body) = call(
            &store,
            "builder",
            json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized",
            }),
        );
        assert_eq!(notif_status, 202);
        assert_eq!(notif_body, json!({}));

        let (ping_status, ping_body) = call(
            &store,
            "builder",
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "ping",
            }),
        );
        assert_eq!(ping_status, 200);
        assert_eq!(ping_body["result"], json!({}));
    }

    #[test]
    fn tools_list_and_plan_lifecycle_execute_end_to_end() {
        let store = Store::in_memory().unwrap();

        let (status, list_body) = call(
            &store,
            "planner",
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/list",
            }),
        );
        assert_eq!(status, 200);
        let tools = list_body["result"]["tools"].as_array().unwrap();
        let names: HashSet<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        for expected in [
            "list_projects",
            "show_project",
            "plan_status",
            "export_plan",
            "list_issues",
            "show_issue",
            "list_schedules",
            "list_webhooks",
            "list_workflows",
            "list_workflow_runs",
            "list_runs",
            "create_plan",
            "add_plan_steps",
            "approve_plan",
            "next_step",
            "complete_step",
            "create_issue",
            "update_issue",
            "check_item",
            "claim_issue",
            "renew_claim",
            "release_issue",
            "comment_issue",
            "link_issues",
            "unlink_issues",
            "attach_url",
            "create_schedule",
            "trigger_schedule",
            "create_webhook",
            "start_workflow",
            "signal_workflow_run",
            "next_run",
            "claim_run",
            "finish_run",
            "archive_project",
            "archive_issue",
            "archive_done",
            "get_plan_review",
            "submit_plan_spec",
            "resolve_spec_comment",
            "wait_for_plan_review",
            "update_plan",
            "start_build",
            "list_agent_profiles",
            "list_agent_types",
            "flag_error",
        ] {
            assert!(names.contains(expected), "missing tool {expected}");
        }
        assert_eq!(tools.len(), 46);

        // create_plan
        let (is_err, created) = call_tool(
            &store,
            "planner",
            "create_plan",
            json!({
                "name": "MCP Plan",
                "summary": "Verify MCP lifecycle.",
                "spec": "All steps run cleanly.",
                "milestones": [{ "name": "Phase 1" }],
                "issues": [
                    {
                        "ref": "step1",
                        "title": "Build core",
                        "body": "- [ ] Implement module\n- [ ] Add tests\n",
                        "milestone": "Phase 1",
                        "priority": 1,
                    },
                    {
                        "ref": "step2",
                        "title": "Ship release",
                        "body": "- [ ] Tag release\n",
                        "milestone": "Phase 1",
                        "priority": 2,
                        "blocked_by": ["step1"],
                    },
                ],
            }),
        );
        assert!(!is_err, "create_plan failed: {created}");
        let project_id = created["project"]["id"].as_str().unwrap().to_string();
        let step1_id = created["refs"]["step1"].as_str().unwrap().to_string();
        let step2_id = created["refs"]["step2"].as_str().unwrap().to_string();

        // next_step before approval fails
        let (is_err, err_msg) = call_tool(
            &store,
            "builder",
            "next_step",
            json!({ "project": project_id }),
        );
        assert!(is_err);
        assert!(err_msg.as_str().unwrap().contains("not approved"));

        // approve_plan
        let (is_err, approved) = call_tool(
            &store,
            "reviewer",
            "approve_plan",
            json!({ "project": project_id, "note": "Looks solid." }),
        );
        assert!(!is_err, "approve_plan failed: {approved}");
        assert_eq!(approved["approval_status"], "approved");

        // next_step claims step1
        let (is_err, next) = call_tool(
            &store,
            "builder",
            "next_step",
            json!({ "project": project_id }),
        );
        assert!(!is_err, "next_step failed: {next}");
        assert_eq!(next["issue"]["id"], step1_id);
        assert_eq!(next["issue"]["state"], "in_progress");
        assert_eq!(next["criteria"].as_array().unwrap().len(), 2);

        // complete_step closes step1 and unblocks step2
        let (is_err, done) = call_tool(
            &store,
            "builder",
            "complete_step",
            json!({
                "issue": step1_id,
                "check_all": true,
                "verification": "cargo test passed",
                "attachments": ["https://example.test/pr/1"],
            }),
        );
        assert!(!is_err, "complete_step failed: {done}");
        assert_eq!(done["issue"]["state"], "done");
        assert_eq!(done["newly_ready"][0]["id"], step2_id);
    }

    #[test]
    fn resources_list_templates_and_read_cover_plans_and_issues() {
        let store = Store::in_memory().unwrap();
        let created = plan::create_plan(
            &store,
            &serde_json::from_value(json!({
                "name": "Docs Plan",
                "summary": "Check MCP resources.",
                "issues": [
                    {
                        "ref": "doc",
                        "title": "Write MCP docs",
                        "body": "- [ ] Explain tools\n",
                    },
                ],
            }))
            .unwrap(),
            "sam",
            NOW,
        )
        .unwrap();
        let project_id = created.project.id;
        let issue_id = created.refs["doc"].clone();
        store
            .comment(&issue_id, "sam", "Draft started.", NOW + 10)
            .unwrap();
        store
            .attach_url(
                &issue_id,
                "https://example.test/doc",
                "Spec",
                "sam",
                NOW + 11,
            )
            .unwrap();

        let (status, list_body) = call(
            &store,
            "reader",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "resources/list" }),
        );
        assert_eq!(status, 200);
        let resources = list_body["result"]["resources"].as_array().unwrap();
        assert_eq!(resources.len(), 2);
        assert_eq!(resources[0]["uri"], "monkeys://plans");
        assert_eq!(resources[1]["uri"], "monkeys://ready");

        let (status, tpl_body) = call(
            &store,
            "reader",
            json!({ "jsonrpc": "2.0", "id": 2, "method": "resources/templates/list" }),
        );
        assert_eq!(status, 200);
        let templates = tpl_body["result"]["resourceTemplates"].as_array().unwrap();
        assert_eq!(templates.len(), 2);
        assert_eq!(templates[0]["uriTemplate"], "monkeys://plan/{project}");
        assert_eq!(templates[1]["uriTemplate"], "monkeys://issue/{id}");

        let (status, plans_body) = call(
            &store,
            "reader",
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "resources/read",
                "params": { "uri": "monkeys://plans" },
            }),
        );
        assert_eq!(status, 200);
        assert_eq!(
            plans_body["result"]["contents"][0]["mimeType"],
            "application/json"
        );
        let plans_json: Value = serde_json::from_str(
            plans_body["result"]["contents"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(plans_json[0]["id"], project_id);
        assert_eq!(plans_json[0]["counts"]["ready"], 1);

        let (status, plan_md) = call(
            &store,
            "reader",
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "resources/read",
                "params": { "uri": format!("monkeys://plan/{project_id}") },
            }),
        );
        assert_eq!(status, 200);
        let plan_text = plan_md["result"]["contents"][0]["text"].as_str().unwrap();
        assert!(plan_text.contains("Docs Plan"));
        assert!(plan_text.contains("Write MCP docs"));

        let (status, issue_md) = call(
            &store,
            "reader",
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "resources/read",
                "params": { "uri": format!("monkeys://issue/{issue_id}") },
            }),
        );
        assert_eq!(status, 200);
        let issue_text = issue_md["result"]["contents"][0]["text"].as_str().unwrap();
        assert!(issue_text.contains("Write MCP docs"));
        assert!(issue_text.contains("## Criteria"));
        assert!(issue_text.contains("Explain tools"));
        assert!(issue_text.contains("## Attachments"));
        assert!(issue_text.contains("https://example.test/doc"));
        assert!(issue_text.contains("## Comments"));
        assert!(issue_text.contains("Draft started."));
    }

    #[test]
    fn prompts_list_and_get_render_draft_plan_and_execute_next() {
        let store = Store::in_memory().unwrap();
        let created = plan::create_plan(
            &store,
            &serde_json::from_value(json!({
                "name": "Prompt Plan",
                "issues": [{ "ref": "a", "title": "First task" }],
            }))
            .unwrap(),
            "sam",
            NOW,
        )
        .unwrap();
        let project_id = created.project.id;

        let (status, list_body) = call(
            &store,
            "builder",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "prompts/list" }),
        );
        assert_eq!(status, 200);
        let prompts = list_body["result"]["prompts"].as_array().unwrap();
        let names: HashSet<&str> = prompts
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            HashSet::from([
                "draft-plan",
                "review-plan",
                "execute-next",
                "handoff",
                "plan-standup",
            ])
        );

        let (status, draft_body) = call(
            &store,
            "builder",
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "prompts/get",
                "params": {
                    "name": "draft-plan",
                    "arguments": { "goal": "Add webhook retries" },
                },
            }),
        );
        assert_eq!(status, 200);
        let draft_text = draft_body["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap();
        assert!(draft_text.contains("Add webhook retries"));
        assert!(draft_text.contains("create_plan"));

        let (status, exec_body) = call(
            &store,
            "builder",
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "prompts/get",
                "params": {
                    "name": "execute-next",
                    "arguments": { "project": project_id },
                },
            }),
        );
        assert_eq!(status, 200);
        let exec_text = exec_body["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap();
        assert!(exec_text.contains(&project_id));
        assert!(exec_text.contains("next_step"));
        assert!(exec_text.contains("complete_step"));
    }

    #[test]
    fn update_issue_state_change_triggers_schedules() {
        let store = Store::in_memory().unwrap();
        let issue = store
            .create_issue("Needs review", "Check it.", NOW)
            .unwrap();
        automation::create_schedule(
            &store,
            &serde_json::from_value(json!({
                "name": "Auto review",
                "kind": "state_transition",
                "to_state": "in_review",
                "agent_name": "reviewer",
                "prompt_template": "Review {{issue.id}}: {{issue.title}}",
            }))
            .unwrap(),
            "sam",
            NOW,
        )
        .unwrap();

        let (is_err, updated) = call_tool(
            &store,
            "builder",
            "update_issue",
            json!({
                "id": issue.id,
                "state": "in_review",
            }),
        );
        assert!(!is_err, "update_issue failed: {updated}");
        assert_eq!(updated["state"], "in_review");
        assert_eq!(updated["triggered_runs"].as_array().unwrap().len(), 1);
        assert_eq!(updated["triggered_runs"][0]["agent_name"], "reviewer");
    }

    #[test]
    fn webhooks_tools_and_lifecycle_event_hooks_work_via_mcp() {
        let store = Store::in_memory().unwrap();

        let (is_err, created_hook) = call_tool(
            &store,
            "admin",
            "create_webhook",
            json!({
                "name": "GH Hook",
                "source": "github",
                "label_filter": "auto-fix",
                "agent_name": "builder",
            }),
        );
        assert!(!is_err, "create_webhook failed: {created_hook}");
        assert!(
            created_hook["signing_secret"]
                .as_str()
                .unwrap()
                .starts_with("whsec_")
        );

        let (is_err, listed_hooks) = call_tool(&store, "admin", "list_webhooks", json!({}));
        assert!(!is_err, "list_webhooks failed: {listed_hooks}");
        assert_eq!(listed_hooks["webhooks"].as_array().unwrap().len(), 1);
        assert!(listed_hooks["webhooks"][0].get("signing_secret").is_none());

        // Event schedules for plan_approved, issue_created, and comment_created.
        for (name, event_kind, extra) in [
            ("On approve", "plan_approved", json!({})),
            ("On issue", "issue_created", json!({})),
            (
                "On mention",
                "comment_created",
                json!({ "mention_filter": "@reviewer" }),
            ),
        ] {
            let mut args = json!({
                "name": name,
                "kind": "event",
                "event_kind": event_kind,
                "agent_name": "reviewer",
                "prompt_template": "Handle event",
            });
            for (k, v) in extra.as_object().unwrap() {
                args[k] = v.clone();
            }
            automation::create_schedule(
                &store,
                &serde_json::from_value(args).unwrap(),
                "admin",
                NOW,
            )
            .unwrap();
        }

        let plan = plan::create_plan(
            &store,
            &serde_json::from_value(json!({ "name": "Event Plan", "issues": [] })).unwrap(),
            "admin",
            NOW,
        )
        .unwrap();
        let (is_err, approved) = call_tool(
            &store,
            "admin",
            "approve_plan",
            json!({ "project": plan.project.id }),
        );
        assert!(!is_err, "approve_plan failed: {approved}");
        assert_eq!(approved["triggered_runs"].as_array().unwrap().len(), 1);

        let (is_err, created_issue) = call_tool(
            &store,
            "admin",
            "create_issue",
            json!({ "title": "New bug", "project": plan.project.id }),
        );
        assert!(!is_err, "create_issue failed: {created_issue}");
        assert_eq!(created_issue["triggered_runs"].as_array().unwrap().len(), 1);

        let issue_id = created_issue["id"].as_str().unwrap();
        let (is_err, comment) = call_tool(
            &store,
            "builder",
            "comment_issue",
            json!({ "id": issue_id, "body": "Hey @reviewer please check" }),
        );
        assert!(!is_err, "comment_issue failed: {comment}");
        assert_eq!(comment["triggered_runs"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn archive_tools_work_via_mcp() {
        let store = Store::in_memory().unwrap();
        let plan = plan::create_plan(
            &store,
            &serde_json::from_value(json!({ "name": "MCP Archive", "issues": [] })).unwrap(),
            "admin",
            NOW,
        )
        .unwrap();
        let project_id = plan.project.id;

        let (_, i_open) = call_tool(
            &store,
            "admin",
            "create_issue",
            json!({ "title": "Open", "project": project_id }),
        );
        let (_, i_done) = call_tool(
            &store,
            "admin",
            "create_issue",
            json!({ "title": "Done", "project": project_id, "state": "done" }),
        );
        let open_id = i_open["id"].as_str().unwrap().to_string();
        let done_id = i_done["id"].as_str().unwrap().to_string();

        let (is_err, done_res) = call_tool(
            &store,
            "admin",
            "archive_done",
            json!({ "project": project_id }),
        );
        assert!(!is_err, "archive_done failed: {done_res}");
        assert_eq!(done_res["archived"], 1);
        assert_eq!(done_res["issues"][0]["id"], done_id);

        let (is_err, arch_i) = call_tool(
            &store,
            "admin",
            "archive_issue",
            json!({ "issue": open_id }),
        );
        assert!(!is_err, "archive_issue failed: {arch_i}");
        assert_eq!(arch_i["archived_at"], NOW);

        let (is_err, unarch_i) = call_tool(
            &store,
            "admin",
            "archive_issue",
            json!({ "issue": open_id, "archived": false }),
        );
        assert!(!is_err, "archive_issue unarchive failed: {unarch_i}");
        assert!(unarch_i["archived_at"].is_null());

        let (is_err, arch_p) = call_tool(
            &store,
            "admin",
            "archive_project",
            json!({ "project": project_id }),
        );
        assert!(!is_err, "archive_project failed: {arch_p}");
        assert_eq!(arch_p["archived_at"], NOW);

        let (is_err, unarch_p) = call_tool(
            &store,
            "admin",
            "archive_project",
            json!({ "project": project_id, "archived": false }),
        );
        assert!(!is_err, "archive_project unarchive failed: {unarch_p}");
        assert!(unarch_p["archived_at"].is_null());
    }

    #[test]
    fn mcp_create_plan_show_issue_and_issue_resource_expose_project_repo_context() {
        let store = Store::in_memory().unwrap();

        let (status, list_body) = call(
            &store,
            "planner",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        );
        assert_eq!(status, 200);
        let create_plan_tool = list_body["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "create_plan")
            .unwrap();
        assert!(
            create_plan_tool["inputSchema"]["properties"]
                .get("repo")
                .is_some()
        );
        assert!(
            create_plan_tool["inputSchema"]["properties"]
                .get("default_branch")
                .is_some()
        );

        let (is_err, created) = call_tool(
            &store,
            "planner",
            "create_plan",
            json!({
                "name": "Repo MCP Plan",
                "repo": "phin-tech/infinite-monkeys",
                "default_branch": "develop",
                "issues": [{ "ref": "i1", "title": "Wire repo" }],
            }),
        );
        assert!(!is_err, "create_plan failed: {created}");
        assert_eq!(created["project"]["repo"], "phin-tech/infinite-monkeys");
        assert_eq!(created["project"]["default_branch"], "develop");
        let issue_id = created["refs"]["i1"].as_str().unwrap();

        let (is_err, shown) = call_tool(&store, "reader", "show_issue", json!({ "id": issue_id }));
        assert!(!is_err, "show_issue failed: {shown}");
        assert_eq!(shown["project_repo"], "phin-tech/infinite-monkeys");
        assert_eq!(shown["project_default_branch"], "develop");

        let (status, issue_md) = call(
            &store,
            "reader",
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "resources/read",
                "params": { "uri": format!("monkeys://issue/{issue_id}") },
            }),
        );
        assert_eq!(status, 200);
        let text = issue_md["result"]["contents"][0]["text"].as_str().unwrap();
        assert!(text.contains("- **Repo:** phin-tech/infinite-monkeys"));
        assert!(text.contains("- **Default branch:** develop"));
    }

    #[test]
    fn mcp_update_plan_profiles_types_and_start_build() {
        let store = Store::in_memory().unwrap();

        let (is_err, profiles) = call_tool(&store, "reader", "list_agent_profiles", json!({}));
        assert!(!is_err, "list_agent_profiles failed: {profiles}");
        assert!(profiles["agent_profiles"].is_array());

        let (is_err, types) = call_tool(&store, "reader", "list_agent_types", json!({}));
        assert!(!is_err, "list_agent_types failed: {types}");
        assert!(types["agent_types"].is_array());

        let (is_err, created) = call_tool(
            &store,
            "planner",
            "create_plan",
            json!({
                "name": "Build MCP Plan",
                "issues": [{ "ref": "i1", "title": "Build step" }],
            }),
        );
        assert!(!is_err, "create_plan failed: {created}");
        let project_id = created["project"]["id"].as_str().unwrap();

        let (is_err, updated) = call_tool(
            &store,
            "planner",
            "update_plan",
            json!({
                "project": project_id,
                "repo": "phin-tech/infinite-monkeys",
                "default_branch": "release",
                "build_agent": "builder-profile",
            }),
        );
        assert!(!is_err, "update_plan failed: {updated}");
        assert_eq!(updated["repo"], "phin-tech/infinite-monkeys");
        assert_eq!(updated["default_branch"], "release");
        assert_eq!(updated["build_agent"], "builder-profile");

        let (is_err, approved) = call_tool(
            &store,
            "reviewer",
            "approve_plan",
            json!({ "project": project_id }),
        );
        assert!(!is_err, "approve_plan failed: {approved}");

        let start_req = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "start_build",
                "arguments": {
                    "project": project_id,
                    "prompt": "Ship it",
                },
            },
        })
        .to_string();
        let (status, first_body, _, first_mutated) =
            handle_with_webhooks(&store, "builder", &start_req, NOW);
        assert_eq!(status, 200);
        assert!(first_mutated, "first start_build should mark mutated=true");
        let first_res = &first_body["result"]["structuredContent"];
        assert_eq!(first_res["already_queued"], false);
        assert_eq!(first_res["run"]["agent_name"], "builder-profile");

        let (status, second_body, _, second_mutated) =
            handle_with_webhooks(&store, "builder", &start_req, NOW + 1);
        assert_eq!(status, 200);
        assert!(
            !second_mutated,
            "idempotent start_build should mark mutated=false"
        );
        let second_res = &second_body["result"]["structuredContent"];
        assert_eq!(second_res["already_queued"], true);
        assert_eq!(second_res["run"]["id"], first_res["run"]["id"]);
    }

    #[test]
    fn link_and_unlink_issues_round_trip() {
        let store = Store::in_memory().unwrap();

        let (is_err, a) = call_tool(
            &store,
            "planner",
            "create_issue",
            json!({ "title": "Issue A" }),
        );
        assert!(!is_err, "create_issue A failed: {a}");
        let a_id = a["id"].as_str().unwrap().to_string();

        let (is_err, b) = call_tool(
            &store,
            "planner",
            "create_issue",
            json!({ "title": "Issue B" }),
        );
        assert!(!is_err, "create_issue B failed: {b}");
        let b_id = b["id"].as_str().unwrap().to_string();

        let (is_err, linked) = call_tool(
            &store,
            "planner",
            "link_issues",
            json!({ "issue": a_id, "other": b_id, "kind": "blocks" }),
        );
        assert!(!is_err, "link_issues failed: {linked}");
        assert_eq!(linked["issue"], a_id);
        assert_eq!(linked["other"], b_id);
        assert_eq!(linked["kind"], "blocks");

        let links = store.links_for_issue(&a_id).unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].other, b_id);
        assert_eq!(links[0].kind, LinkKind::Blocks);

        let unlink_req = json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": {
                "name": "unlink_issues",
                "arguments": { "id": a_id, "other": b_id, "kind": "blocks" },
            },
        })
        .to_string();
        let (status, body, _, mutated) = handle_with_webhooks(&store, "planner", &unlink_req, NOW);
        assert_eq!(status, 200);
        assert!(mutated, "unlink_issues should mark mutated=true");
        assert_ne!(body["result"]["isError"], json!(true));
        assert_eq!(body["result"]["structuredContent"]["ok"], true);
        assert!(store.links_for_issue(&a_id).unwrap().is_empty());
    }
}
