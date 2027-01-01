//! The work server's HTTP API, as a function from a request to a status and JSON, so the routes are tested without a
//! socket. Every route except `GET /healthz` and `POST /webhooks/:id/receive` needs an agent's bearer token or a
//! person's session cookie.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::automation::{
    self, FinishRunInput, Run, ScheduleInput, SchedulePatch, SwarmSliceInput, WorkflowInput,
    WorkflowRun,
};
use crate::onboarding;
use crate::plan::{self, CreatePlanInput};
use crate::state::{ApprovalStatus, RunOutcome, RunStatus, WorkflowRunStatus};
use crate::store::{
    AgentProfilePatch, AgentTypePatch, NewAgentProfile, NewAgentType, Project, ProjectPatch, Store,
    WorkError, WorkerHeartbeatInput,
};
use crate::webhooks::{self, WebhookHeaders, WebhookInput, WebhookPatch};

/// The Svelte 5 Control Room single-file build at `/`, embedded at compile time.
pub const PAGE: &str = include_str!("../web/dist/index.html");

/// A lease when an agent doesn't say how long it wants one: fifteen minutes.
pub(crate) const DEFAULT_LEASE_SECS: i64 = 900;
/// The longest lease the server grants at once, so a crashed agent holds nothing for more than a day.
pub(crate) const MAX_LEASE_SECS: i64 = 86_400;
/// Default number of Runs returned by `GET /runs` when no `limit` query param is given.
pub(crate) const DEFAULT_RUNS_LIMIT: usize = 100;
/// Upper bound for `GET /runs?limit=...`.
pub(crate) const MAX_RUNS_LIMIT: usize = 1_000;
/// Upper bound for long-poll waits on run-claiming endpoints.
pub(crate) const MAX_WAIT_SECONDS: u64 = 30;

#[derive(Debug, PartialEq)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
}

/// The HTTP reply together with any outbound webhooks queued by this request and optional background check wake.
#[derive(Debug, PartialEq)]
pub struct HttpOutcome {
    pub reply: Reply,
    pub webhooks: Vec<(String, Value)>,
    pub mutated: bool,
    pub wake_check_workflow_run_id: Option<String>,
}

#[derive(Serialize)]
struct ProjectSummary {
    #[serde(flatten)]
    project: Project,
    active_workflow_run: Option<WorkflowRun>,
}

#[derive(Deserialize, Default)]
struct Lease {
    lease_seconds: Option<i64>,
}

#[derive(Deserialize)]
struct NewComment {
    body: String,
    #[serde(default)]
    workflow_run_id: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
}

#[derive(Deserialize)]
struct ApprovalRequest {
    status: ApprovalStatus,
    #[serde(default)]
    note: Option<String>,
}

#[derive(Deserialize)]
struct UpdateSpecCommentRequest {
    status: String,
    #[serde(default)]
    resolution_note: Option<String>,
}

#[derive(Deserialize)]
struct SwarmPlanRequest {
    slices: Vec<SwarmSliceInput>,
    #[serde(default)]
    slice_workflow_id: Option<String>,
}

#[derive(Deserialize)]
struct StartWorkflowRequest {
    project_id: String,
}

#[derive(Deserialize)]
struct SignalWorkflowRequest {
    outcome: RunOutcome,
    #[serde(default)]
    comment: Option<String>,
}

/// Answers one request without a query string, discarding queued webhooks.
#[cfg(test)]
pub fn handle(
    store: &Store,
    method: &str,
    path: &str,
    authorization: Option<&str>,
    cookie: Option<&str>,
    body: &str,
    now: i64,
) -> Reply {
    handle_with_query(store, method, path, "", authorization, cookie, body, now).reply
}

/// Answers one request without allowing anonymous access.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn handle_with_query(
    store: &Store,
    method: &str,
    path: &str,
    query: &str,
    authorization: Option<&str>,
    cookie: Option<&str>,
    body: &str,
    now: i64,
) -> HttpOutcome {
    handle_with_query_with_auth(
        store,
        method,
        path,
        query,
        authorization,
        cookie,
        body,
        now,
        false,
    )
}

/// Answers one request. When `no_auth` is `true`, unauthenticated requests (and expired session cookies) proceed as
/// the synthetic `local` agent; explicit bearer tokens are still validated.
#[allow(clippy::too_many_arguments)]
pub fn handle_with_query_with_auth(
    store: &Store,
    method: &str,
    path: &str,
    query: &str,
    authorization: Option<&str>,
    cookie: Option<&str>,
    body: &str,
    now: i64,
    no_auth: bool,
) -> HttpOutcome {
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();

    if method == "GET" && segments.as_slice() == ["healthz"] {
        let reply = match store.health_check() {
            Ok(()) => Reply {
                status: 200,
                body: json!({ "ok": true }),
            },
            Err(_) => Reply {
                status: 503,
                body: json!({ "ok": false }),
            },
        };
        return HttpOutcome {
            reply,
            webhooks: Vec::new(),
            mutated: false,
            wake_check_workflow_run_id: None,
        };
    }

    let (agent, via) = match identify_with_mode(store, authorization, cookie, now, no_auth) {
        Ok(who) => who,
        Err(reply) => {
            return HttpOutcome {
                reply,
                webhooks: Vec::new(),
                mutated: false,
                wake_check_workflow_run_id: None,
            };
        }
    };

    if method == "POST" && segments.as_slice() == ["mcp"] {
        let (status, response_body, webhooks, mutated) =
            crate::mcp::handle_with_webhooks(store, &agent, body, now);
        return HttpOutcome {
            reply: Reply {
                status,
                body: response_body,
            },
            webhooks,
            mutated,
            wake_check_workflow_run_id: None,
        };
    }

    let mut webhooks = Vec::new();

    let result = match (method, segments.as_slice()) {
        ("GET", ["me"]) => Ok((200, json!({ "agent": agent, "via": via }))),

        // ---------------------------------------------------------------------
        // Projects / Plans
        // ---------------------------------------------------------------------
        ("GET", ["projects"]) => {
            let include_archived = query_bool(query, "include_archived");
            store
                .projects_filtered(include_archived)
                .and_then(|projects| {
                    let mut summaries = Vec::with_capacity(projects.len());
                    for project in projects {
                        let active_workflow_run =
                            automation::active_workflow_run_for_project(store, &project.id)?;
                        summaries.push(ProjectSummary {
                            project,
                            active_workflow_run,
                        });
                    }
                    Ok((200, json!(summaries)))
                })
                .map_err(Failure::Work)
        }
        ("POST", ["projects"]) => parse::<CreatePlanInput>(body).and_then(|input| {
            plan::create_plan(store, &input, &agent, now)
                .map(|project| (201, json!(project)))
                .map_err(Failure::Work)
        }),
        ("GET", ["projects", id]) => (|| {
            let project = store.project(id)?;
            let active_workflow_run = automation::active_workflow_run_for_project(store, id)?;
            let workflow_runs = automation::list_workflow_runs(store, Some(id), None, None)?;
            let comments = store.comments(id)?;
            Ok((
                200,
                json!({
                    "project": project,
                    "active_workflow_run": active_workflow_run,
                    "workflow_runs": workflow_runs,
                    "comments": comments,
                }),
            ))
        })()
        .map_err(Failure::Work),
        ("POST", ["projects", id, "archive"]) => store
            .set_project_archived(id, true, &agent, now)
            .map(|project| (200, json!(project)))
            .map_err(Failure::Work),
        ("POST", ["projects", id, "unarchive"]) => store
            .set_project_archived(id, false, &agent, now)
            .map(|project| (200, json!(project)))
            .map_err(Failure::Work),
        ("PATCH", ["projects", id]) => parse::<ProjectPatch>(body).and_then(|patch| {
            store
                .update_project_by(id, &patch, &agent, now)
                .map(|project| (200, json!(project)))
                .map_err(Failure::Work)
        }),
        ("GET", ["projects", id, "export"]) => plan::render_markdown(store, id, now)
            .map(|markdown| (200, json!({ "markdown": markdown })))
            .map_err(Failure::Work),
        ("POST", ["projects", id, "approve"]) => parse::<ApprovalRequest>(body).and_then(|req| {
            let review_req = plan::ReviewRequest {
                status: Some(req.status),
                note: req.note,
                ..plan::ReviewRequest::default()
            };
            let (result, triggered) =
                plan::submit_review(store, id, &review_req, &agent, now).map_err(Failure::Work)?;
            collect_webhooks(&mut webhooks, triggered);
            Ok((200, json!(result.project)))
        }),
        ("POST", ["projects", id, "build"]) => {
            let req = if body.trim().is_empty() {
                Ok(plan::StartBuildRequest::default())
            } else {
                parse::<plan::StartBuildRequest>(body)
            };
            req.and_then(|req| {
                let result =
                    plan::start_build(store, id, &req, &agent, now).map_err(Failure::Work)?;
                let status = if result.already_active { 200 } else { 201 };
                Ok((status, json!(result)))
            })
        }
        ("POST", ["projects", id, "swarm"]) => parse::<SwarmPlanRequest>(body).and_then(|req| {
            automation::swarm_plan(
                store,
                id,
                &req.slices,
                req.slice_workflow_id.as_deref(),
                &agent,
                now,
            )
            .map(|(workflow_run, children)| {
                (
                    201,
                    json!({
                        "workflow_run": workflow_run,
                        "children": children,
                    }),
                )
            })
            .map_err(Failure::Work)
        }),
        ("GET", ["projects", id, "comments"]) => store
            .comments(id)
            .map(|comments| (200, json!(comments)))
            .map_err(Failure::Work),
        ("POST", ["projects", id, "comments"]) => parse::<NewComment>(body).and_then(|new| {
            let comment = store
                .comment(
                    id,
                    new.workflow_run_id.as_deref(),
                    new.run_id.as_deref(),
                    &agent,
                    &new.body,
                    now,
                )
                .map_err(Failure::Work)?;
            let project = store.project(id).map_err(Failure::Work)?;
            let triggered = automation::on_comment_created(store, &project, &comment, &agent, now)
                .map_err(Failure::Work)?;
            collect_webhooks(&mut webhooks, triggered);
            Ok((201, json!(comment)))
        }),
        ("POST", ["projects", id, "reviews"]) => {
            parse::<plan::ReviewRequest>(body).and_then(|req| {
                let (result, triggered) =
                    plan::submit_review(store, id, &req, &agent, now).map_err(Failure::Work)?;
                collect_webhooks(&mut webhooks, triggered);
                Ok((200, json!(result)))
            })
        }
        ("GET", ["projects", id, "reviews"]) => {
            let after_version = query_param(query, "after_version").and_then(|v| v.parse().ok());
            plan::get_plan_review(store, id, after_version)
                .map(|review| (200, json!(review)))
                .map_err(Failure::Work)
        }
        ("PATCH", ["projects", id, "comments", cid]) => parse::<UpdateSpecCommentRequest>(body)
            .and_then(|req| {
                plan::update_spec_comment(
                    store,
                    id,
                    cid,
                    &req.status,
                    req.resolution_note.as_deref(),
                    &agent,
                    now,
                )
                .map(|comment| (200, json!(comment)))
                .map_err(Failure::Work)
            }),
        ("GET", ["projects", id, "events"]) => store
            .events_for_project(id)
            .map(|events| (200, json!(events)))
            .map_err(Failure::Work),

        // ---------------------------------------------------------------------
        // Runs
        // ---------------------------------------------------------------------
        ("GET", ["runs"]) => {
            let agent_filter = query_param(query, "agent");
            let status_filter = query_param(query, "status")
                .map(|raw| RunStatus::parse(&raw))
                .transpose()
                .map_err(Failure::Work);
            let limit = match query_param(query, "limit") {
                Some(raw) => raw
                    .parse::<usize>()
                    .map(|n| n.min(MAX_RUNS_LIMIT))
                    .map_err(|_| Failure::Malformed("`limit` must be a whole number.".to_string())),
                None => Ok(DEFAULT_RUNS_LIMIT),
            };
            status_filter.and_then(|status_filter| {
                limit.and_then(|limit| {
                    automation::list_runs(store, agent_filter.as_deref(), status_filter, limit)
                        .map(|runs| (200, json!(runs)))
                        .map_err(Failure::Work)
                })
            })
        }
        ("POST", ["runs", "next"]) => lease(body).and_then(|seconds| {
            automation::claim_next_run(store, &agent, seconds, now)
                .map(|run| (200, json!(run)))
                .map_err(Failure::Work)
        }),
        ("GET", ["runs", id]) => automation::get_run(store, id)
            .map(|run| (200, json!(run)))
            .map_err(Failure::Work),
        ("POST", ["runs", id, "claim"]) => lease(body).and_then(|seconds| {
            automation::claim_run_by_id(store, id, &agent, seconds, now)
                .map(|run| (200, json!(run)))
                .map_err(Failure::Work)
        }),
        ("POST", ["runs", id, "renew"]) => lease(body).and_then(|seconds| {
            automation::renew_run(store, id, &agent, seconds, now)
                .map(|run| (200, json!(run)))
                .map_err(Failure::Work)
        }),
        ("POST", ["runs", id, "release"]) => automation::release_run(store, id, &agent, now)
            .map(|run| (200, json!(run)))
            .map_err(Failure::Work),
        ("POST", ["runs", id, "finish"]) => parse::<FinishRunInput>(body).and_then(|input| {
            automation::finish_run(store, id, &agent, &input, now)
                .map(|finished| (200, json!(finished)))
                .map_err(Failure::Work)
        }),
        ("POST", ["runs", id, "cancel"]) => automation::cancel_run(store, id, &agent, now)
            .map(|run| (200, json!(run)))
            .map_err(Failure::Work),

        // ---------------------------------------------------------------------
        // Schedules
        // ---------------------------------------------------------------------
        ("GET", ["schedules"]) => automation::list_schedules(store)
            .map(|schedules| (200, json!(schedules)))
            .map_err(Failure::Work),
        ("POST", ["schedules"]) => parse::<ScheduleInput>(body).and_then(|input| {
            automation::create_schedule(store, &input, &agent, now)
                .map(|schedule| (201, json!(schedule)))
                .map_err(Failure::Work)
        }),
        ("GET", ["schedules", id]) => automation::get_schedule(store, id)
            .map(|schedule| (200, json!(schedule)))
            .map_err(Failure::Work),
        ("PATCH", ["schedules", id]) => parse::<SchedulePatch>(body).and_then(|patch| {
            automation::update_schedule(store, id, &patch, now)
                .map(|schedule| (200, json!(schedule)))
                .map_err(Failure::Work)
        }),
        ("DELETE", ["schedules", id]) => automation::delete_schedule(store, id)
            .map(|()| (200, json!({ "ok": true })))
            .map_err(Failure::Work),
        ("POST", ["schedules", id, "trigger"]) => {
            let project_override = if body.trim().is_empty() {
                None
            } else {
                serde_json::from_str::<Value>(body).ok().and_then(|v| {
                    v.get("project_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
            };
            automation::trigger_schedule(store, id, project_override.as_deref(), &agent, now)
                .map(|(run, webhook_url)| {
                    if let Some(url) = webhook_url
                        && !url.trim().is_empty()
                    {
                        webhooks.push((url, run_webhook_payload(&run)));
                    }
                    (201, json!(run))
                })
                .map_err(Failure::Work)
        }
        ("GET", ["schedules", id, "runs"]) => automation::runs_for_schedule(store, id)
            .map(|runs| (200, json!(runs)))
            .map_err(Failure::Work),

        // ---------------------------------------------------------------------
        // Workflows
        // ---------------------------------------------------------------------
        ("GET", ["workflows"]) => automation::list_workflows(store)
            .map(|workflows| (200, json!(workflows)))
            .map_err(Failure::Work),
        ("POST", ["workflows"]) => parse::<WorkflowInput>(body).and_then(|input| {
            automation::create_workflow(store, &input, &agent, now)
                .map(|workflow| (201, json!(workflow)))
                .map_err(Failure::Work)
        }),
        ("GET", ["workflows", id]) => automation::get_workflow(store, id)
            .map(|workflow| (200, json!(workflow)))
            .map_err(Failure::Work),
        ("GET", ["workflows", id, "revisions"]) => automation::list_workflow_revisions(store, id)
            .map(|revisions| (200, json!(revisions)))
            .map_err(Failure::Work),
        ("PUT", ["workflows", id]) => parse::<WorkflowInput>(body).and_then(|input| {
            automation::replace_workflow(store, id, &input, now)
                .map(|workflow| (200, json!(workflow)))
                .map_err(Failure::Work)
        }),
        ("DELETE", ["workflows", id]) => automation::delete_workflow(store, id)
            .map(|()| (200, json!({ "ok": true })))
            .map_err(Failure::Work),
        ("POST", ["workflows", id, "start"]) => {
            parse::<StartWorkflowRequest>(body).and_then(|req| {
                automation::start_workflow(store, id, &req.project_id, &agent, now)
                    .map(|(workflow_run, run)| {
                        (201, json!({ "workflow_run": workflow_run, "run": run }))
                    })
                    .map_err(Failure::Work)
            })
        }
        ("GET", ["workflow-runs"]) => {
            let project_id = query_param(query, "project_id");
            let workflow_id = query_param(query, "workflow_id");
            let status_filter = query_param(query, "status")
                .map(|raw| WorkflowRunStatus::parse(&raw))
                .transpose()
                .map_err(Failure::Work);
            status_filter.and_then(|status| {
                automation::list_workflow_runs(
                    store,
                    project_id.as_deref(),
                    workflow_id.as_deref(),
                    status,
                )
                .map(|runs| (200, json!(runs)))
                .map_err(Failure::Work)
            })
        }
        ("GET", ["workflow-runs", id]) => automation::get_workflow_run(store, id)
            .map(|detail| (200, json!(detail)))
            .map_err(Failure::Work),
        ("POST", ["workflow-runs", id, "pause"]) => {
            automation::pause_workflow_run(store, id, &agent, now)
                .map(|workflow_run| (200, json!({ "workflow_run": workflow_run })))
                .map_err(Failure::Work)
        }
        ("POST", ["workflow-runs", id, "resume"]) => {
            automation::resume_workflow_run(store, id, &agent, now)
                .map(|(workflow_run, run)| {
                    (200, json!({ "workflow_run": workflow_run, "run": run }))
                })
                .map_err(Failure::Work)
        }
        ("POST", ["workflow-runs", id, "signal"]) => {
            parse::<SignalWorkflowRequest>(body).and_then(|req| {
                automation::signal_workflow_run(
                    store,
                    id,
                    req.outcome,
                    req.comment.as_deref(),
                    &agent,
                    now,
                )
                .map(|(workflow_run, run, comment)| {
                    (
                        200,
                        json!({
                            "workflow_run": workflow_run,
                            "run": run,
                            "comment": comment,
                        }),
                    )
                })
                .map_err(Failure::Work)
            })
        }
        ("POST", ["workflow-runs", id, "cancel"]) => {
            automation::cancel_workflow_run(store, id, &agent, now)
                .map(|workflow_run| (200, json!(workflow_run)))
                .map_err(Failure::Work)
        }

        // ---------------------------------------------------------------------
        // Inbound Webhooks
        // ---------------------------------------------------------------------
        ("GET", ["webhooks"]) => webhooks::list_webhooks(store)
            .map(|hooks| (200, json!(hooks)))
            .map_err(Failure::Work),
        ("POST", ["webhooks"]) => parse::<WebhookInput>(body).and_then(|input| {
            webhooks::create_webhook(store, &input, &agent, now)
                .map(|created| (201, json!(created)))
                .map_err(Failure::Work)
        }),
        ("GET", ["webhooks", id]) => webhooks::get_webhook(store, id)
            .map(|hook| (200, json!(hook)))
            .map_err(Failure::Work),
        ("PATCH", ["webhooks", id]) => parse::<WebhookPatch>(body).and_then(|patch| {
            webhooks::update_webhook(store, id, &patch, now)
                .map(|hook| (200, json!(hook)))
                .map_err(Failure::Work)
        }),
        ("DELETE", ["webhooks", id]) => webhooks::delete_webhook(store, id)
            .map(|()| (200, json!({ "deleted": true })))
            .map_err(Failure::Work),

        // ---------------------------------------------------------------------
        // Onboarding
        // ---------------------------------------------------------------------
        ("GET", ["onboarding", "detect-agents"]) => onboarding::detect_agents(store)
            .map(|agents| (200, json!(agents)))
            .map_err(Failure::Work),
        ("GET", ["onboarding", "presets"]) => onboarding::list_presets(store)
            .map(|presets| (200, json!(presets)))
            .map_err(Failure::Work),
        ("POST", ["onboarding", "install-presets"]) => {
            parse::<onboarding::InstallPresetsRequest>(body).and_then(|req| {
                onboarding::install_presets(store, &req.preset_keys, now)
                    .map(|res| (200, json!(res)))
                    .map_err(Failure::Work)
            })
        }
        ("POST", ["onboarding", "demo", "start"]) => {
            onboarding::start_demo_workflow(store, &agent, now)
                .map(|res| (201, json!(res)))
                .map_err(Failure::Work)
        }
        ("POST", ["onboarding", "demo", "cleanup"]) => onboarding::cleanup_demo(store, &agent, now)
            .map(|res| (200, json!(res)))
            .map_err(Failure::Work),

        // ---------------------------------------------------------------------
        // Agent Profiles
        // ---------------------------------------------------------------------
        ("GET", ["agent-profiles"]) => store
            .list_agent_profiles()
            .map(|profiles| (200, json!(profiles)))
            .map_err(Failure::Work),
        ("POST", ["agent-profiles"]) => parse::<NewAgentProfile>(body).and_then(|input| {
            store
                .create_agent_profile(&input, now)
                .map(|profile| (201, json!(profile)))
                .map_err(Failure::Work)
        }),
        ("GET", ["agent-profiles", id]) => store
            .agent_profile(id)
            .map(|profile| (200, json!(profile)))
            .map_err(Failure::Work),
        ("PATCH", ["agent-profiles", id]) => parse::<AgentProfilePatch>(body).and_then(|patch| {
            store
                .update_agent_profile(id, &patch, now)
                .map(|profile| (200, json!(profile)))
                .map_err(Failure::Work)
        }),
        ("DELETE", ["agent-profiles", id]) => store
            .delete_agent_profile(id)
            .map(|()| (204, json!(null)))
            .map_err(Failure::Work),

        // ---------------------------------------------------------------------
        // Agent Types
        // ---------------------------------------------------------------------
        ("GET", ["agent-types"]) => store
            .list_agent_types()
            .map(|types| (200, json!(types)))
            .map_err(Failure::Work),
        ("POST", ["agent-types"]) => parse::<NewAgentType>(body).and_then(|input| {
            store
                .create_agent_type(&input, now)
                .map(|agent_type| (201, json!(agent_type)))
                .map_err(Failure::Work)
        }),
        ("GET", ["agent-types", id]) => store
            .agent_type(id)
            .map(|agent_type| (200, json!(agent_type)))
            .map_err(Failure::Work),
        ("PATCH", ["agent-types", id]) => parse::<AgentTypePatch>(body).and_then(|patch| {
            store
                .update_agent_type(id, &patch, now)
                .map(|agent_type| (200, json!(agent_type)))
                .map_err(Failure::Work)
        }),
        ("DELETE", ["agent-types", id]) => store
            .delete_agent_type(id)
            .map(|()| (204, json!(null)))
            .map_err(Failure::Work),

        // ---------------------------------------------------------------------
        // Workers
        // ---------------------------------------------------------------------
        ("POST", ["workers", "heartbeat"]) => {
            parse::<WorkerHeartbeatInput>(body).and_then(|input| {
                store
                    .upsert_worker_heartbeat(&agent, &input, now)
                    .map(|worker| (200, json!(worker)))
                    .map_err(Failure::Work)
            })
        }
        ("GET", ["workers"]) => {
            let scope_all = query_param(query, "scope").as_deref() == Some("all");
            let owner = if scope_all {
                None
            } else {
                Some(agent.as_str())
            };
            store
                .list_workers(owner, now)
                .map(|workers| (200, json!(workers)))
                .map_err(Failure::Work)
        }
        ("DELETE", ["workers", id]) => store
            .delete_worker(id, &agent)
            .map(|()| (204, json!(null)))
            .map_err(Failure::Work),

        _ => Err(Failure::Route),
    };

    let reply = match result {
        Ok((status, body)) => Reply { status, body },
        Err(failure) => failure.reply(),
    };
    let mutated = !matches!(method, "GET" | "HEAD" | "OPTIONS")
        && reply.status < 400
        && !is_claim_route(method, path);
    HttpOutcome {
        reply,
        webhooks,
        mutated,
        wake_check_workflow_run_id: None,
    }
}

/// Handles an unauthenticated inbound webhook delivery (`POST /webhooks/:id/receive`).
pub fn handle_webhook_receive(
    store: &Store,
    id: &str,
    headers: &WebhookHeaders<'_>,
    body: &str,
    now: i64,
) -> HttpOutcome {
    let mut wake_check_workflow_run_id = None;
    let reply = match webhooks::receive(store, id, headers, body, now) {
        Ok(outcome) => {
            wake_check_workflow_run_id = outcome.wake_check_workflow_run_id.clone();
            Reply {
                status: 200,
                body: json!(outcome),
            }
        }
        Err(WorkError::Invalid(message)) if message == "invalid webhook signature" => {
            failure(401, &message)
        }
        Err(error) => Failure::Work(error).reply(),
    };
    HttpOutcome {
        mutated: reply.status < 400,
        reply,
        webhooks: Vec::new(),
        wake_check_workflow_run_id,
    }
}

/// Builds the JSON payload delivered to a schedule's outbound webhook URL.
pub(crate) fn run_webhook_payload(run: &Run) -> Value {
    json!({
        "event": "run_enqueued",
        "trigger_kind": run.trigger_kind,
        "trigger_id": run.trigger_id,
        "run": run,
    })
}

fn collect_webhooks(webhooks: &mut Vec<(String, Value)>, triggered: Vec<(Run, Option<String>)>) {
    for (run, webhook_url) in triggered {
        if let Some(url) = webhook_url
            && !url.trim().is_empty()
        {
            webhooks.push((url, run_webhook_payload(&run)));
        }
    }
}

/// The cookie that holds a person's session after they sign in.
pub const SESSION_COOKIE: &str = "imk_session";

/// Who is asking, and how: an agent's token (`Authorization: Bearer`), or a person's session cookie.
pub fn identify_with_mode(
    store: &Store,
    authorization: Option<&str>,
    cookie: Option<&str>,
    now: i64,
    no_auth: bool,
) -> Result<(String, &'static str), Reply> {
    let store_failed = || failure(500, "The store could not check who is asking.");
    if let Some(token) = authorization.and_then(|value| value.strip_prefix("Bearer ")) {
        return match store.agent_for_token(token) {
            Ok(Some(agent)) => Ok((agent, "token")),
            Ok(None) => Err(failure(401, "That token is not one the server accepts.")),
            Err(_) => Err(store_failed()),
        };
    }
    let session = cookie.and_then(|cookies| {
        cookies
            .split(';')
            .filter_map(|pair| pair.trim().split_once('='))
            .find(|(name, _)| *name == SESSION_COOKIE)
            .map(|(_, id)| id.to_string())
    });
    if let Some(id) = session {
        return match store.session_user(&id, now) {
            Ok(Some(user)) => Ok((user, "session")),
            Ok(None) if no_auth => Ok(("local".to_string(), "local")),
            Ok(None) => Err(failure(401, "Sign in again: the session has run out.")),
            Err(_) => Err(store_failed()),
        };
    }
    if no_auth {
        return Ok(("local".to_string(), "local"));
    }
    Err(failure(
        401,
        "Send the agent's token as `Authorization: Bearer <token>`, or sign in.",
    ))
}

pub(crate) fn query_param(query: &str, name: &str) -> Option<String> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| percent_decode(value))
}

pub(crate) fn query_bool(query: &str, name: &str) -> bool {
    query_param(query, name)
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
}

pub(crate) fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escape = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escape {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn is_claim_route(method: &str, path: &str) -> bool {
    if method != "POST" {
        return false;
    }
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    matches!(segments.as_slice(), ["runs", "next"])
}

pub(crate) fn long_poll_wait_seconds(method: &str, path: &str, query: &str, body: &str) -> u64 {
    if !is_claim_route(method, path) {
        return 0;
    }
    let from_query = query_param(query, "wait_seconds").and_then(|v| v.parse::<u64>().ok());
    let from_body = (!body.trim().is_empty())
        .then(|| serde_json::from_str::<Value>(body).ok())
        .flatten()
        .and_then(|v| v.get("wait_seconds").and_then(Value::as_u64));
    from_query.or(from_body).unwrap_or(0).min(MAX_WAIT_SECONDS)
}

pub(crate) fn is_empty_claim_reply(reply: &Reply) -> bool {
    reply.status == 200 && reply.body.is_null()
}

pub(crate) enum Failure {
    Route,
    Malformed(String),
    Work(WorkError),
}

impl Failure {
    pub(crate) fn reply(self) -> Reply {
        match self {
            Failure::Route => failure(404, "No route for that method and path."),
            Failure::Malformed(message) => failure(400, &message),
            Failure::Work(error) => {
                let status = match error {
                    WorkError::NotFound(_) => 404,
                    WorkError::Invalid(_) => 400,
                    WorkError::Conflict(_) | WorkError::Lapsed { .. } => 409,
                    WorkError::NotHolder { .. } => 403,
                    WorkError::Database(_) => {
                        return failure(500, "The store failed; the change was not made.");
                    }
                };
                failure(status, &error.to_string())
            }
        }
    }
}

fn failure(status: u16, message: &str) -> Reply {
    Reply {
        status,
        body: json!({ "error": message }),
    }
}

pub(crate) fn parse<T: for<'de> Deserialize<'de>>(body: &str) -> Result<T, Failure> {
    serde_json::from_str(body).map_err(|error| {
        Failure::Malformed(format!("The body is not what this route takes: {error}."))
    })
}

fn lease(body: &str) -> Result<i64, Failure> {
    let asked = if body.trim().is_empty() {
        Lease::default()
    } else {
        parse::<Lease>(body)?
    };
    Ok(asked
        .lease_seconds
        .unwrap_or(DEFAULT_LEASE_SECS)
        .clamp(1, MAX_LEASE_SECS))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000;

    fn setup() -> (Store, String) {
        let store = Store::in_memory().unwrap();
        let builder = store.add_agent("builder").unwrap();
        (store, format!("Bearer {builder}"))
    }

    #[test]
    fn plan_build_comments_and_removed_routes_behave_as_specified() {
        let (store, auth) = setup();

        // Removed routes return 404.
        assert_eq!(
            handle(&store, "GET", "/issues", Some(&auth), None, "", NOW).status,
            404
        );
        assert_eq!(
            handle(
                &store,
                "GET",
                "/milestones/MLS-1",
                Some(&auth),
                None,
                "",
                NOW
            )
            .status,
            404
        );

        let created = handle(
            &store,
            "POST",
            "/projects",
            Some(&auth),
            None,
            r#"{"name":"Plan 1","repo":"org/repo","spec":"Do it"}"#,
            NOW,
        );
        assert_eq!(created.status, 201);
        let pid = created.body["id"].as_str().unwrap().to_string();

        // Approve & build.
        let app = handle(
            &store,
            "POST",
            &format!("/projects/{pid}/approve"),
            Some(&auth),
            None,
            r#"{"status":"approved"}"#,
            NOW + 1,
        );
        assert_eq!(app.status, 200);

        let built = handle(
            &store,
            "POST",
            &format!("/projects/{pid}/build"),
            Some(&auth),
            None,
            "{}",
            NOW + 2,
        );
        assert_eq!(built.status, 201);
        assert_eq!(built.body["already_active"], false);

        // Idempotent second call returns 200.
        let built2 = handle(
            &store,
            "POST",
            &format!("/projects/{pid}/build"),
            Some(&auth),
            None,
            "{}",
            NOW + 3,
        );
        assert_eq!(built2.status, 200);
        assert_eq!(built2.body["already_active"], true);

        // Plan comments round-trip.
        let c = handle(
            &store,
            "POST",
            &format!("/projects/{pid}/comments"),
            Some(&auth),
            None,
            r#"{"body":"LGTM"}"#,
            NOW + 4,
        );
        assert_eq!(c.status, 201);
        let list = handle(
            &store,
            "GET",
            &format!("/projects/{pid}/comments"),
            Some(&auth),
            None,
            "",
            NOW + 5,
        );
        assert_eq!(list.status, 200);
        assert_eq!(list.body.as_array().unwrap().len(), 1);
    }
}
