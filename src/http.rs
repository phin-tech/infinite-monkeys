//! The work server's HTTP API, as a function from a request to a status and JSON, so the routes are tested without a
//! socket. Every route except `GET /healthz` needs an agent's bearer token or a person's session cookie.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::automation::{self, FinishRunInput, Run, ScheduleInput, SchedulePatch, WorkflowInput};
use crate::plan::{self, AddStepsInput, CompleteStepInput, CreatePlanInput, PlanCounts};
use crate::state::{ApprovalStatus, IssueState, LinkKind, RunOutcome, RunStatus};
use crate::store::{
    AgentProfilePatch, AgentTypePatch, IssueDraft, IssuePatch, MilestonePatch, NewAgentProfile,
    NewAgentType, Project, ProjectPatch, Store, WorkError, WorkerHeartbeatInput,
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

/// The HTTP reply together with any outbound webhooks queued by this request, to be dispatched off the request path.
#[derive(Debug, PartialEq)]
pub struct HttpOutcome {
    pub reply: Reply,
    pub webhooks: Vec<(String, Value)>,
    pub mutated: bool,
}

#[derive(Serialize)]
struct ProjectSummary {
    #[serde(flatten)]
    project: Project,
    counts: PlanCounts,
}

#[derive(Deserialize)]
struct NewIssue {
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    milestone: Option<String>,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    state: Option<IssueState>,
    #[serde(default)]
    priority: i64,
    #[serde(default)]
    position: f64,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    verification: String,
}

#[derive(Deserialize, Default)]
struct Lease {
    lease_seconds: Option<i64>,
}

#[derive(Deserialize, Default)]
struct NextStepRequest {
    lease_seconds: Option<i64>,
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize)]
struct NewComment {
    body: String,
}

#[derive(Deserialize)]
struct ApprovalRequest {
    status: ApprovalStatus,
    #[serde(default)]
    note: Option<String>,
}

#[derive(Deserialize)]
struct MergeResultRequest {
    status: String,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct UpdateSpecCommentRequest {
    status: String,
    #[serde(default)]
    resolution_note: Option<String>,
}

#[derive(Deserialize, Default)]
struct ArchiveDoneRequest {
    #[serde(default)]
    project: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
struct CheckItemRequest {
    item: String,
    #[serde(default = "default_true")]
    done: bool,
}

#[derive(Deserialize)]
struct LinkRequest {
    other: String,
    kind: LinkKind,
}

#[derive(Deserialize)]
struct NewAttachment {
    url: String,
    #[serde(default)]
    label: String,
}

#[derive(Deserialize)]
struct DetachAttachmentRequest {
    id: i64,
}

#[derive(Deserialize)]
struct StartWorkflowRequest {
    issue_id: String,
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

/// Answers one request without allowing anonymous access. `path` is the URL's path and `query` is the portion after `?`
/// (without the leading `?`).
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
        };
    }

    let (agent, via) = match identify_with_mode(store, authorization, cookie, now, no_auth) {
        Ok(who) => who,
        Err(reply) => {
            return HttpOutcome {
                reply,
                webhooks: Vec::new(),
                mutated: false,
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
                        let counts = plan::plan_status(store, &project.id, now)?.counts;
                        summaries.push(ProjectSummary { project, counts });
                    }
                    Ok((200, json!(summaries)))
                })
                .map_err(Failure::Work)
        }
        ("POST", ["projects"]) => parse::<CreatePlanInput>(body).and_then(|input| {
            plan::create_plan(store, &input, &agent, now)
                .map(|created| (201, json!(created)))
                .map_err(Failure::Work)
        }),
        ("GET", ["projects", id]) => (|| {
            let include_archived = query_bool(query, "include_archived");
            let project = store.project(id)?;
            let milestones = store.milestones(id)?;
            let issues = store.project_issues_filtered(id, include_archived)?;
            let links = store.links_for_project(id)?;
            Ok((
                200,
                json!({
                    "project": project,
                    "milestones": milestones,
                    "issues": issues,
                    "links": links,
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
        ("POST", ["projects", id, "steps"]) => parse::<AddStepsInput>(body).and_then(|input| {
            plan::add_steps(store, id, &input, &agent, now)
                .map(|added| (201, json!(added)))
                .map_err(Failure::Work)
        }),
        ("GET", ["projects", id, "status"]) => plan::plan_status(store, id, now)
            .map(|status| (200, json!(status)))
            .map_err(Failure::Work),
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
                let status = if result.already_queued { 200 } else { 201 };
                Ok((status, json!(result)))
            })
        }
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
        ("POST", ["projects", id, "next"]) => {
            let req = if body.trim().is_empty() {
                Ok(NextStepRequest::default())
            } else {
                parse::<NextStepRequest>(body)
            };
            req.and_then(|req| {
                let seconds = req
                    .lease_seconds
                    .unwrap_or(DEFAULT_LEASE_SECS)
                    .clamp(1, MAX_LEASE_SECS);
                let next = plan::next_step(store, id, &agent, seconds, req.force, now)
                    .map_err(Failure::Work)?;
                if let Some(ref ctx) = next {
                    let triggered = automation::on_issue_state_changed(
                        store,
                        &ctx.issue,
                        IssueState::Todo,
                        IssueState::InProgress,
                        &agent,
                        now,
                    )
                    .map_err(Failure::Work)?;
                    collect_webhooks(&mut webhooks, triggered);
                }
                Ok((200, json!(next)))
            })
        }
        ("GET", ["projects", id, "events"]) => store
            .events_for_project(id)
            .map(|events| (200, json!(events)))
            .map_err(Failure::Work),

        // ---------------------------------------------------------------------
        // Milestones
        // ---------------------------------------------------------------------
        ("GET", ["milestones", id]) => store
            .milestone(id)
            .map(|milestone| (200, json!(milestone)))
            .map_err(Failure::Work),
        ("PATCH", ["milestones", id]) => parse::<MilestonePatch>(body).and_then(|patch| {
            store
                .update_milestone(id, &patch, now)
                .map(|milestone| (200, json!(milestone)))
                .map_err(Failure::Work)
        }),
        ("POST", ["milestones", id, "tasks", issue_id, "merge-result"]) => {
            parse::<MergeResultRequest>(body).and_then(|req| {
                let milestone = store.milestone(id).map_err(Failure::Work)?;
                let issue = store.issue(issue_id).map_err(Failure::Work)?;
                let branch = milestone
                    .branch
                    .clone()
                    .unwrap_or_else(|| format!("milestone/{}", milestone.id));
                match req.status.trim().to_ascii_lowercase().as_str() {
                    "clean" => {
                        let note = format!(
                            "Clean fast-path merge of `{}` into `{branch}` ($0.00).",
                            issue.id
                        );
                        let _ = store.comment(issue_id, &agent, &note, now);
                        Ok((
                            200,
                            json!({ "status": "clean", "branch": branch, "run": Value::Null }),
                        ))
                    }
                    "conflict" | "test_failed" => {
                        let profile = store
                            .default_agent_profile_for_role("merge")
                            .map_err(Failure::Work)?
                            .ok_or_else(|| {
                                Failure::Work(WorkError::Invalid(
                                    "No default 'merge' agent profile configured. Set one in Settings before running conflict resolution."
                                        .to_string(),
                                ))
                            })?;
                        let detail = req
                            .error
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .map(|s| format!("\n\nDetails:\n{s}"))
                            .unwrap_or_default();
                        let prompt = format!(
                            "Resolve {status} while merging task {issue_id} ({title}) into milestone branch `{branch}`.{detail}",
                            status = req.status.trim(),
                            title = issue.title
                        );
                        let run = automation::enqueue_run(
                            store,
                            &automation::EnqueueRun {
                                trigger_kind: "merge",
                                trigger_id: Some(id),
                                workflow_run_id: None,
                                step_key: Some("merge"),
                                attempt: 1,
                                via_edge_id: None,
                                project_id: Some(&milestone.project),
                                issue_id: Some(issue_id),
                                agent_name: &profile.id,
                                prompt: &prompt,
                            },
                            now,
                        )
                        .map_err(Failure::Work)?;
                        Ok((
                            201,
                            json!({ "status": req.status.trim(), "branch": branch, "run": run }),
                        ))
                    }
                    other => Err(Failure::Work(WorkError::Invalid(format!(
                        "invalid merge status '{other}': expected 'clean', 'conflict', or 'test_failed'"
                    )))),
                }
            })
        }

        // ---------------------------------------------------------------------
        // Issues
        // ---------------------------------------------------------------------
        ("GET", ["issues"]) => {
            let include_archived = query_bool(query, "include_archived");
            store
                .issues_filtered(include_archived)
                .map(|issues| (200, json!(issues)))
                .map_err(Failure::Work)
        }
        ("POST", ["issues", "archive-done"]) => {
            let req = if body.trim().is_empty() {
                Ok(ArchiveDoneRequest::default())
            } else {
                parse::<ArchiveDoneRequest>(body)
            };
            req.and_then(|req| {
                store
                    .archive_done_issues(req.project.as_deref(), &agent, now)
                    .map(|issues| (200, json!({ "archived": issues.len(), "issues": issues })))
                    .map_err(Failure::Work)
            })
        }
        ("POST", ["issues"]) => parse::<NewIssue>(body).and_then(|new| {
            let issue = store
                .create_issue_in(
                    &IssueDraft {
                        title: &new.title,
                        body: &new.body,
                        project: new.project.as_deref(),
                        milestone: new.milestone.as_deref(),
                        parent: new.parent.as_deref(),
                        state: new.state,
                        priority: new.priority,
                        position: new.position,
                        labels: &new.labels,
                        verification: &new.verification,
                    },
                    now,
                )
                .map_err(Failure::Work)?;
            let triggered =
                automation::on_issue_created(store, &issue, &agent, now).map_err(Failure::Work)?;
            collect_webhooks(&mut webhooks, triggered);
            Ok((201, json!(issue)))
        }),
        ("GET", ["issues", id]) => store
            .issue(id)
            .map(|issue| (200, json!(issue)))
            .map_err(Failure::Work),
        ("PATCH", ["issues", id]) => parse::<IssuePatch>(body).and_then(|patch| {
            let (issue, previous_state) =
                store.update_issue(id, &patch, now).map_err(Failure::Work)?;
            if let Some(prev) = previous_state {
                let triggered = automation::on_issue_state_changed(
                    store,
                    &issue,
                    prev,
                    issue.state,
                    &agent,
                    now,
                )
                .map_err(Failure::Work)?;
                collect_webhooks(&mut webhooks, triggered);
                if issue.state == IssueState::Done
                    && prev != IssueState::Done
                    && let Some(project_id) = issue.project.as_deref()
                {
                    let _ = plan::maybe_auto_advance(store, project_id, &agent, now)
                        .map_err(Failure::Work)?;
                }
            }
            Ok((200, json!(issue)))
        }),
        ("POST", ["issues", id, "claim"]) => lease(body).and_then(|seconds| {
            store
                .claim(id, &agent, now, seconds)
                .map(|issue| (200, json!(issue)))
                .map_err(Failure::Work)
        }),
        ("POST", ["issues", id, "renew"]) => lease(body).and_then(|seconds| {
            store
                .renew(id, &agent, now, seconds)
                .map(|issue| (200, json!(issue)))
                .map_err(Failure::Work)
        }),
        ("POST", ["issues", id, "release"]) => store
            .release(id, &agent, now)
            .map(|issue| (200, json!(issue)))
            .map_err(Failure::Work),
        ("POST", ["issues", id, "archive"]) => store
            .set_issue_archived(id, true, &agent, now)
            .map(|issue| (200, json!(issue)))
            .map_err(Failure::Work),
        ("POST", ["issues", id, "unarchive"]) => store
            .set_issue_archived(id, false, &agent, now)
            .map(|issue| (200, json!(issue)))
            .map_err(Failure::Work),
        ("POST", ["issues", id, "check"]) => parse::<CheckItemRequest>(body).and_then(|req| {
            plan::check_issue_item(store, id, &req.item, req.done, &agent, now)
                .map(|(issue, criteria)| (200, json!({ "issue": issue, "criteria": criteria })))
                .map_err(Failure::Work)
        }),
        ("POST", ["issues", id, "complete"]) => {
            let input = if body.trim().is_empty() {
                Ok(CompleteStepInput::default())
            } else {
                parse::<CompleteStepInput>(body)
            };
            input.and_then(|req| {
                let prev_state = store.issue(id).map_err(Failure::Work)?.state;
                let completed =
                    plan::complete_step(store, id, &agent, &req, now).map_err(Failure::Work)?;
                if completed.issue.state != prev_state {
                    let triggered = automation::on_issue_state_changed(
                        store,
                        &completed.issue,
                        prev_state,
                        completed.issue.state,
                        &agent,
                        now,
                    )
                    .map_err(Failure::Work)?;
                    collect_webhooks(&mut webhooks, triggered);
                    if completed.issue.state == IssueState::Done
                        && prev_state != IssueState::Done
                        && let Some(project_id) = completed.issue.project.as_deref()
                    {
                        let _ = plan::maybe_auto_advance(store, project_id, &agent, now)
                        .map_err(Failure::Work)?;
                    }
                }
                Ok((200, json!(completed)))
            })
        }
        ("GET", ["issues", id, "comments"]) => store
            .comments(id)
            .map(|comments| (200, json!(comments)))
            .map_err(Failure::Work),
        ("POST", ["issues", id, "comments"]) => parse::<NewComment>(body).and_then(|new| {
            let comment = store
                .comment(id, &agent, &new.body, now)
                .map_err(Failure::Work)?;
            let issue = store.issue(id).map_err(Failure::Work)?;
            let triggered = automation::on_comment_created(store, &issue, &comment, &agent, now)
                .map_err(Failure::Work)?;
            collect_webhooks(&mut webhooks, triggered);
            Ok((201, json!(comment)))
        }),
        ("GET", ["issues", id, "links"]) => store
            .links_for_issue(id)
            .map(|links| (200, json!(links)))
            .map_err(Failure::Work),
        ("POST", ["issues", id, "links"]) => parse::<LinkRequest>(body).and_then(|req| {
            store
                .add_link(id, &req.other, req.kind)
                .map(|link| (201, json!(link)))
                .map_err(Failure::Work)
        }),
        ("DELETE", ["issues", id, "links"]) => {
            let req = if !body.trim().is_empty() {
                parse::<LinkRequest>(body)
            } else {
                match (query_param(query, "other"), query_param(query, "kind")) {
                    (Some(other), Some(kind)) => LinkKind::parse(&kind)
                        .map(|kind| LinkRequest { other, kind })
                        .map_err(Failure::Work),
                    _ => Err(Failure::Malformed(
                        "Provide `other` and `kind` in the JSON body or query string.".to_string(),
                    )),
                }
            };
            req.and_then(|req| {
                store
                    .remove_link(id, &req.other, req.kind)
                    .map(|()| (200, json!({ "ok": true })))
                    .map_err(Failure::Work)
            })
        }
        ("GET", ["issues", id, "attachments"]) => store
            .attachments(id)
            .map(|attachments| (200, json!(attachments)))
            .map_err(Failure::Work),
        ("POST", ["issues", id, "attachments"]) => parse::<NewAttachment>(body).and_then(|req| {
            store
                .attach_url(id, &req.url, &req.label, &agent, now)
                .map(|attachment| (201, json!(attachment)))
                .map_err(Failure::Work)
        }),
        ("DELETE", ["issues", id, "attachments"]) => {
            let attachment_id = if !body.trim().is_empty() {
                parse::<DetachAttachmentRequest>(body).map(|req| req.id)
            } else {
                query_param(query, "id")
                    .and_then(|raw| raw.parse::<i64>().ok())
                    .ok_or_else(|| {
                        Failure::Malformed(
                            "Provide numeric `id` in the JSON body or query string.".to_string(),
                        )
                    })
            };
            attachment_id.and_then(|attachment_id| {
                store
                    .detach_url(id, attachment_id)
                    .map(|()| (200, json!({ "ok": true })))
                    .map_err(Failure::Work)
            })
        }
        ("GET", ["issues", id, "events"]) => store
            .events_for_issue(id)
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
            automation::trigger_schedule(store, id, &agent, now)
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
                automation::start_workflow(store, id, &req.issue_id, &agent, now)
                    .map(|(workflow_run, run)| {
                        (201, json!({ "workflow_run": workflow_run, "run": run }))
                    })
                    .map_err(Failure::Work)
            })
        }
        ("GET", ["workflow-runs"]) => {
            let workflow_id = query_param(query, "workflow_id");
            let issue_id = query_param(query, "issue_id");
            let milestone_id = query_param(query, "milestone_id");
            let result = match milestone_id.as_deref() {
                Some(ms_id) => automation::list_workflow_runs_by_milestone(store, ms_id),
                None => automation::list_workflow_runs(
                    store,
                    workflow_id.as_deref(),
                    issue_id.as_deref(),
                ),
            };
            result
                .map(|runs| (200, json!(runs)))
                .map_err(Failure::Work)
        }
        ("GET", ["workflow-runs", id]) => automation::get_workflow_run(store, id)
            .map(|detail| (200, json!(detail)))
            .map_err(Failure::Work),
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
    }
}

/// Handles an unauthenticated inbound webhook delivery (`POST /webhooks/:id/receive`).
/// Authenticity is verified via HMAC signatures (or `X-Webhook-Secret` for generic hooks).
pub fn handle_webhook_receive(
    store: &Store,
    id: &str,
    headers: &WebhookHeaders<'_>,
    body: &str,
    now: i64,
) -> HttpOutcome {
    let reply = match webhooks::receive(store, id, headers, body, now) {
        Ok(outcome) => Reply {
            status: 200,
            body: json!(outcome),
        },
        Err(WorkError::Invalid(message)) if message == "invalid webhook signature" => {
            failure(401, &message)
        }
        Err(error) => Failure::Work(error).reply(),
    };
    HttpOutcome {
        mutated: reply.status < 400,
        reply,
        webhooks: Vec::new(),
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

/// Who is asking, and how: an agent's token (`Authorization: Bearer`), or a person's session cookie. When `no_auth`
/// is `true`, missing credentials or expired session cookies fall back to `("local", "local")`. Explicit invalid
/// bearer tokens are still rejected.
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

/// One query parameter's value, with its percent-escapes decoded.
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

/// Returns `true` when the request targets a run-claiming endpoint that supports long-polling.
pub(crate) fn is_claim_route(method: &str, path: &str) -> bool {
    if method != "POST" {
        return false;
    }
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    matches!(segments.as_slice(), ["runs", "next"])
}

/// Extracts an optional `wait_seconds` long-poll timeout (capped at `MAX_WAIT_SECONDS`) for run-claiming routes.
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

/// Returns `true` when `POST /runs/next` returned an empty `200` reply (`null`).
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
                    WorkError::Conflict(_) | WorkError::Held { .. } | WorkError::Lapsed { .. } => {
                        409
                    }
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

/// The lease an agent asked for, bounded, or the default when it asked for none. An empty body is no request.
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

    /// A store with two agents and a token each, for the routes to act on.
    fn setup() -> (Store, String, String) {
        let store = Store::in_memory().unwrap();
        let builder = store.add_agent("builder").unwrap();
        let reviewer = store.add_agent("reviewer").unwrap();
        (
            store,
            format!("Bearer {builder}"),
            format!("Bearer {reviewer}"),
        )
    }

    fn call(store: &Store, method: &str, path: &str, auth: &str, body: &str) -> Reply {
        handle(store, method, path, Some(auth), None, body, NOW)
    }

    fn make_issue(store: &Store, auth: &str) -> String {
        let reply = call(
            store,
            "POST",
            "/issues",
            auth,
            r#"{"title":"Fix the cork"}"#,
        );
        assert_eq!(reply.status, 201);
        reply.body["id"].as_str().unwrap().to_string()
    }

    #[test]
    fn a_request_without_a_valid_token_is_refused() {
        let store = Store::in_memory().unwrap();
        assert_eq!(
            handle(&store, "GET", "/issues", None, None, "", NOW).status,
            401
        );
        assert_eq!(
            handle(
                &store,
                "GET",
                "/issues",
                Some("Bearer imk_guess"),
                None,
                "",
                NOW
            )
            .status,
            401
        );
    }

    #[test]
    fn healthz_answers_without_authentication() {
        let store = Store::in_memory().unwrap();
        let reply = handle(&store, "GET", "/healthz", None, None, "", NOW);
        assert_eq!(reply.status, 200);
        assert_eq!(reply.body, json!({ "ok": true }));
    }

    #[test]
    fn a_person_signed_in_by_session_is_named_and_can_work() {
        let store = Store::in_memory().unwrap();
        let session = store.start_session("sam", NOW).unwrap();
        let cookie = format!("theme=dark; {SESSION_COOKIE}={session}");
        let me = handle(&store, "GET", "/me", None, Some(&cookie), "", NOW);
        assert_eq!(me.body["agent"], "sam");
        assert_eq!(me.body["via"], "session");
        let made = handle(
            &store,
            "POST",
            "/issues",
            None,
            Some(&cookie),
            r#"{"title":"By sam"}"#,
            NOW,
        );
        assert_eq!(made.status, 201);
    }

    #[test]
    fn a_session_that_has_run_out_is_refused() {
        let store = Store::in_memory().unwrap();
        let session = store.start_session("sam", NOW).unwrap();
        let cookie = format!("{SESSION_COOKIE}={session}");
        let a_week_and_a_day_later = NOW + 8 * 24 * 3600;
        assert_eq!(
            handle(
                &store,
                "GET",
                "/me",
                None,
                Some(&cookie),
                "",
                a_week_and_a_day_later
            )
            .status,
            401
        );
    }

    #[test]
    fn an_agent_makes_an_issue_and_reads_it_back() {
        let (store, builder, _) = setup();
        let id = make_issue(&store, &builder);
        let reply = call(&store, "GET", &format!("/issues/{id}"), &builder, "");
        assert_eq!(reply.status, 200);
        assert_eq!(reply.body["title"], "Fix the cork");
    }

    #[test]
    fn a_claim_held_by_one_agent_answers_409_to_another() {
        let (store, builder, reviewer) = setup();
        let id = make_issue(&store, &builder);
        assert_eq!(
            call(&store, "POST", &format!("/issues/{id}/claim"), &builder, "").status,
            200
        );
        let reply = call(
            &store,
            "POST",
            &format!("/issues/{id}/claim"),
            &reviewer,
            "",
        );
        assert_eq!(reply.status, 409);
        assert!(reply.body["error"].as_str().unwrap().contains("builder"));
    }

    #[test]
    fn a_lease_asked_for_is_granted_but_capped() {
        let (store, builder, _) = setup();
        let id = make_issue(&store, &builder);
        let reply = call(
            &store,
            "POST",
            &format!("/issues/{id}/claim"),
            &builder,
            r#"{"lease_seconds":1000000}"#,
        );
        assert_eq!(reply.body["lease_until"], NOW + MAX_LEASE_SECS);
    }

    #[test]
    fn an_agent_comments_on_an_issue_and_the_comments_are_listed() {
        let (store, builder, reviewer) = setup();
        let id = make_issue(&store, &builder);
        assert_eq!(
            call(
                &store,
                "POST",
                &format!("/issues/{id}/comments"),
                &reviewer,
                r#"{"body":"Looks right."}"#
            )
            .status,
            201
        );
        let reply = call(
            &store,
            "GET",
            &format!("/issues/{id}/comments"),
            &builder,
            "",
        );
        assert_eq!(reply.body[0]["agent"], "reviewer");
    }

    #[test]
    fn a_body_that_is_not_what_the_route_takes_is_a_400() {
        let (store, builder, _) = setup();
        assert_eq!(
            call(
                &store,
                "POST",
                "/issues",
                &builder,
                r#"{"body":"no title"}"#
            )
            .status,
            400
        );
    }

    #[test]
    fn an_unknown_route_is_a_404() {
        let (store, builder, _) = setup();
        assert_eq!(call(&store, "DELETE", "/issues", &builder, "").status, 404);
    }

    #[test]
    fn a_milestone_is_read_and_patched_over_http() {
        let (store, builder, _) = setup();
        let created = call(
            &store,
            "POST",
            "/projects",
            &builder,
            &json!({
                "name": "Ship v2",
                "milestones": [{ "name": "Core" }]
            })
            .to_string(),
        );
        assert_eq!(created.status, 201);
        let milestone_id = created.body["milestones"][0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(created.body["milestones"][0]["integration_status"], "open");

        let fetched = call(
            &store,
            "GET",
            &format!("/milestones/{milestone_id}"),
            &builder,
            "",
        );
        assert_eq!(fetched.status, 200);
        assert_eq!(fetched.body["name"], "Core");

        let patched = call(
            &store,
            "PATCH",
            &format!("/milestones/{milestone_id}"),
            &builder,
            r#"{"branch":"feat/cork","pr_url":"https://example.test/pr/1","integration_status":"pr_open"}"#,
        );
        assert_eq!(patched.status, 200);
        assert_eq!(patched.body["branch"], "feat/cork");
        assert_eq!(patched.body["pr_url"], "https://example.test/pr/1");
        assert_eq!(patched.body["integration_status"], "pr_open");

        // An invalid integration status is refused before it reaches the store.
        let refused = call(
            &store,
            "PATCH",
            &format!("/milestones/{milestone_id}"),
            &builder,
            r#"{"integration_status":"shipped"}"#,
        );
        assert_eq!(refused.status, 400);
    }

    #[test]
    fn a_plan_is_created_approved_stepped_through_and_completed() {
        let (store, builder, _) = setup();
        let created = call(
            &store,
            "POST",
            "/projects",
            &builder,
            &json!({
                "name": "Ship v2",
                "summary": "Batch plan over HTTP.",
                "spec": "Keep it atomic.",
                "milestones": [{ "name": "Core" }],
                "issues": [
                    {
                        "ref": "a",
                        "title": "First step",
                        "body": "- [ ] Write code\n",
                        "milestone": "Core"
                    },
                    {
                        "ref": "b",
                        "title": "Second step",
                        "milestone": "Core",
                        "blocked_by": ["a"]
                    }
                ]
            })
            .to_string(),
        );
        assert_eq!(created.status, 201);
        let project_id = created.body["project"]["id"].as_str().unwrap();
        let first_id = created.body["refs"]["a"].as_str().unwrap();
        let second_id = created.body["refs"]["b"].as_str().unwrap();

        // Draft plans refuse `/next` without force.
        let unapproved = call(
            &store,
            "POST",
            &format!("/projects/{project_id}/next"),
            &builder,
            "",
        );
        assert_eq!(unapproved.status, 409);

        let approved = call(
            &store,
            "POST",
            &format!("/projects/{project_id}/approve"),
            &builder,
            r#"{"status":"approved","note":"Ship it"}"#,
        );
        assert_eq!(approved.status, 200);
        assert_eq!(approved.body["approval_status"], "approved");

        let listed = call(&store, "GET", "/projects", &builder, "");
        assert_eq!(listed.status, 200);
        assert_eq!(listed.body[0]["counts"]["total"], 2);
        assert_eq!(listed.body[0]["counts"]["ready"], 1);

        let next = call(
            &store,
            "POST",
            &format!("/projects/{project_id}/next"),
            &builder,
            "",
        );
        assert_eq!(next.status, 200);
        assert_eq!(next.body["issue"]["id"], first_id);
        assert_eq!(next.body["issue"]["state"], "in_progress");

        let completed = call(
            &store,
            "POST",
            &format!("/issues/{first_id}/complete"),
            &builder,
            r#"{"check_all":true,"verification":"Tests pass"}"#,
        );
        assert_eq!(completed.status, 200);
        assert_eq!(completed.body["issue"]["state"], "done");
        assert_eq!(completed.body["newly_ready"][0]["id"], second_id);

        let exported = call(
            &store,
            "GET",
            &format!("/projects/{project_id}/export"),
            &builder,
            "",
        );
        assert_eq!(exported.status, 200);
        assert!(
            exported.body["markdown"]
                .as_str()
                .unwrap()
                .contains("# Ship v2")
        );
    }

    #[test]
    fn schedules_support_crud_and_manual_trigger_with_webhook() {
        let (store, builder, _) = setup();
        let created = call(
            &store,
            "POST",
            "/schedules",
            &builder,
            &json!({
                "name": "Nightly audit",
                "kind": "cron",
                "cron_expr": "0 * * * *",
                "agent_name": "builder",
                "prompt_template": "Check status",
                "webhook_url": "https://hooks.example.test/run"
            })
            .to_string(),
        );
        assert_eq!(created.status, 201);
        let schedule_id = created.body["id"].as_str().unwrap();

        assert_eq!(call(&store, "GET", "/schedules", &builder, "").status, 200);
        let patched = call(
            &store,
            "PATCH",
            &format!("/schedules/{schedule_id}"),
            &builder,
            r#"{"name":"Hourly audit"}"#,
        );
        assert_eq!(patched.status, 200);
        assert_eq!(patched.body["name"], "Hourly audit");

        let outcome = handle_with_query(
            &store,
            "POST",
            &format!("/schedules/{schedule_id}/trigger"),
            "",
            Some(&builder),
            None,
            "",
            NOW,
        );
        assert_eq!(outcome.reply.status, 201);
        assert_eq!(outcome.webhooks.len(), 1);
        assert_eq!(outcome.webhooks[0].0, "https://hooks.example.test/run");

        let runs = call(
            &store,
            "GET",
            &format!("/schedules/{schedule_id}/runs"),
            &builder,
            "",
        );
        assert_eq!(runs.status, 200);
        assert_eq!(runs.body.as_array().unwrap().len(), 1);

        let deleted = call(
            &store,
            "DELETE",
            &format!("/schedules/{schedule_id}"),
            &builder,
            "",
        );
        assert_eq!(deleted.status, 200);
        assert_eq!(
            call(
                &store,
                "GET",
                &format!("/schedules/{schedule_id}"),
                &builder,
                ""
            )
            .status,
            404
        );
    }

    #[test]
    fn workflows_support_crud_start_and_run_finish_loop_back() {
        let (store, builder, reviewer) = setup();
        let issue_id = make_issue(&store, &builder);

        let wf = call(
            &store,
            "POST",
            "/workflows",
            &builder,
            &json!({
                "name": "Build and review",
                "max_loops": 2,
                "steps": [
                    {
                        "step_key": "build",
                        "name": "Build",
                        "agent_name": "builder",
                        "enter_state": "in_progress",
                        "is_entry": true
                    },
                    {
                        "step_key": "review",
                        "name": "Review",
                        "agent_name": "reviewer",
                        "enter_state": "in_review"
                    }
                ],
                "edges": [
                    { "from_step": "build", "to_step": "review", "on_outcome": "done" },
                    { "from_step": "review", "to_step": "build", "on_outcome": "changes_requested" },
                    { "from_step": "review", "to_step": null, "on_outcome": "approved", "set_state": "done" }
                ]
            })
            .to_string(),
        );
        assert_eq!(wf.status, 201);
        let wf_id = wf.body["workflow"]["id"].as_str().unwrap();

        let started = call(
            &store,
            "POST",
            &format!("/workflows/{wf_id}/start"),
            &builder,
            &json!({ "issue_id": issue_id }).to_string(),
        );
        assert_eq!(started.status, 201);
        let wf_run_id = started.body["workflow_run"]["id"].as_str().unwrap();

        // Builder claims and finishes `build` -> queues `review`.
        let claimed_build = call(&store, "POST", "/runs/next", &builder, "");
        assert_eq!(claimed_build.status, 200);
        let build_run_id = claimed_build.body["id"].as_str().unwrap();
        let finished_build = call(
            &store,
            "POST",
            &format!("/runs/{build_run_id}/finish"),
            &builder,
            r#"{"outcome":"done","comment":"Implemented"}"#,
        );
        assert_eq!(finished_build.status, 200);
        assert_eq!(finished_build.body["next_run"]["step_key"], "review");

        // Reviewer requests changes -> loops back to `build`.
        let claimed_review = call(&store, "POST", "/runs/next", &reviewer, "");
        assert_eq!(claimed_review.status, 200);
        let review_run_id = claimed_review.body["id"].as_str().unwrap();
        let looped = call(
            &store,
            "POST",
            &format!("/runs/{review_run_id}/finish"),
            &reviewer,
            r#"{"outcome":"changes_requested","comment":"Fix edge case"}"#,
        );
        assert_eq!(looped.status, 200);
        assert_eq!(looped.body["next_run"]["step_key"], "build");
        assert_eq!(looped.body["workflow_run"]["loop_count"], 1);

        let wf_run_detail = call(
            &store,
            "GET",
            &format!("/workflow-runs/{wf_run_id}"),
            &builder,
            "",
        );
        assert_eq!(wf_run_detail.status, 200);
        assert_eq!(
            wf_run_detail.body["steps_runs"].as_array().unwrap().len(),
            3
        );

        // Delete workflow cleanly.
        assert_eq!(
            call(
                &store,
                "DELETE",
                &format!("/workflows/{wf_id}"),
                &builder,
                ""
            )
            .status,
            200
        );
    }

    #[test]
    fn mcp_initialize_route_authenticates_and_responds() {
        let (store, builder, _) = setup();
        assert_eq!(
            handle(
                &store,
                "POST",
                "/mcp",
                None,
                None,
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
                NOW
            )
            .status,
            401
        );

        let reply = call(
            &store,
            "POST",
            "/mcp",
            &builder,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"0.1"}}}"#,
        );
        assert_eq!(reply.status, 200);
        assert_eq!(reply.body["jsonrpc"], "2.0");
        assert_eq!(reply.body["id"], 1);
        assert!(reply.body["result"].is_object());
    }

    #[test]
    fn webhooks_crud_and_receive_verify_signatures_and_map_statuses() {
        let (store, builder, _) = setup();
        let created = call(
            &store,
            "POST",
            "/webhooks",
            &builder,
            &json!({
                "name": "GH Hook",
                "source": "github",
                "label_filter": "auto-fix",
                "agent_name": "builder"
            })
            .to_string(),
        );
        assert_eq!(created.status, 201);
        let id = created.body["webhook"]["id"].as_str().unwrap().to_string();
        let secret = created.body["signing_secret"].as_str().unwrap().to_string();

        let listed = call(&store, "GET", "/webhooks", &builder, "");
        assert_eq!(listed.status, 200);
        assert_eq!(listed.body.as_array().unwrap().len(), 1);
        assert!(listed.body[0].get("signing_secret").is_none());

        let fetched = call(&store, "GET", &format!("/webhooks/{id}"), &builder, "");
        assert_eq!(fetched.status, 200);
        assert!(fetched.body.get("signing_secret").is_none());

        // Missing webhook -> 404.
        let missing =
            handle_webhook_receive(&store, "WHK-missing", &WebhookHeaders::default(), "{}", NOW);
        assert_eq!(missing.reply.status, 404);

        // Bad signature -> 401.
        let bad_sig = handle_webhook_receive(
            &store,
            &id,
            &WebhookHeaders {
                github_sig: Some("sha256=deadbeef"),
                github_event: Some("issues"),
                ..WebhookHeaders::default()
            },
            "{}",
            NOW,
        );
        assert_eq!(bad_sig.reply.status, 401);

        // Valid signature, malformed JSON -> 400.
        let bad_json = "{not-json";
        let bad_json_sig = format!(
            "sha256={}",
            webhooks::hmac_sha256(secret.as_bytes(), bad_json.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        let bad_json_reply = handle_webhook_receive(
            &store,
            &id,
            &WebhookHeaders {
                github_sig: Some(&bad_json_sig),
                github_event: Some("issues"),
                ..WebhookHeaders::default()
            },
            bad_json,
            NOW,
        );
        assert_eq!(bad_json_reply.reply.status, 400);

        // Valid signature + matching label -> 200.
        let body = json!({
            "action": "opened",
            "issue": {
                "title": "Hook issue",
                "body": "Body",
                "labels": [{ "name": "auto-fix" }]
            }
        })
        .to_string();
        let sig = format!(
            "sha256={}",
            webhooks::hmac_sha256(secret.as_bytes(), body.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        let ok = handle_webhook_receive(
            &store,
            &id,
            &WebhookHeaders {
                github_sig: Some(&sig),
                github_event: Some("issues"),
                ..WebhookHeaders::default()
            },
            &body,
            NOW,
        );
        assert_eq!(ok.reply.status, 200);
        assert_eq!(ok.reply.body["accepted"], true);
        assert_eq!(ok.reply.body["ignored"], false);

        // Disabled webhook -> 409.
        let disabled = call(
            &store,
            "PATCH",
            &format!("/webhooks/{id}"),
            &builder,
            r#"{"enabled":false}"#,
        );
        assert_eq!(disabled.status, 200);
        let refused = handle_webhook_receive(
            &store,
            &id,
            &WebhookHeaders {
                github_sig: Some(&sig),
                github_event: Some("issues"),
                ..WebhookHeaders::default()
            },
            &body,
            NOW,
        );
        assert_eq!(refused.reply.status, 409);

        let deleted = call(&store, "DELETE", &format!("/webhooks/{id}"), &builder, "");
        assert_eq!(deleted.status, 200);
        assert_eq!(deleted.body, json!({ "deleted": true }));
    }

    #[test]
    fn lifecycle_event_schedules_fire_on_approve_issue_create_and_comment() {
        let (store, builder, reviewer) = setup();
        for (name, event_kind, extra) in [
            ("On approve", "plan_approved", json!({})),
            ("On issue", "issue_created", json!({})),
            (
                "On mention",
                "comment_created",
                json!({ "mention_filter": "@reviewer" }),
            ),
        ] {
            let mut payload = json!({
                "name": name,
                "kind": "event",
                "event_kind": event_kind,
                "agent_name": "reviewer",
                "prompt_template": "Event fired",
                "webhook_url": "https://hooks.example.test/event",
            });
            for (k, v) in extra.as_object().unwrap() {
                payload[k] = v.clone();
            }
            let r = call(&store, "POST", "/schedules", &builder, &payload.to_string());
            assert_eq!(r.status, 201, "{name}: {:?}", r.body);
        }

        let created_plan = call(
            &store,
            "POST",
            "/projects",
            &builder,
            &json!({ "name": "Event Plan", "issues": [] }).to_string(),
        );
        assert_eq!(created_plan.status, 201);
        let project_id = created_plan.body["project"]["id"].as_str().unwrap();

        let approved = handle_with_query(
            &store,
            "POST",
            &format!("/projects/{project_id}/approve"),
            "",
            Some(&reviewer),
            None,
            r#"{"status":"approved"}"#,
            NOW,
        );
        assert_eq!(approved.reply.status, 200);
        assert_eq!(approved.webhooks.len(), 1);

        let created_issue = handle_with_query(
            &store,
            "POST",
            "/issues",
            "",
            Some(&builder),
            None,
            &json!({ "title": "Crash", "project": project_id }).to_string(),
            NOW,
        );
        assert_eq!(created_issue.reply.status, 201);
        assert_eq!(created_issue.webhooks.len(), 1);
        let issue_id = created_issue.reply.body["id"].as_str().unwrap();

        let commented = handle_with_query(
            &store,
            "POST",
            &format!("/issues/{issue_id}/comments"),
            "",
            Some(&builder),
            None,
            r#"{"body":"cc @reviewer take a look"}"#,
            NOW,
        );
        assert_eq!(commented.reply.status, 201);
        assert_eq!(commented.webhooks.len(), 1);

        let runs = handle_with_query(
            &store,
            "GET",
            "/runs",
            "agent=reviewer",
            Some(&reviewer),
            None,
            "",
            NOW,
        )
        .reply;
        assert_eq!(runs.status, 200);
        assert_eq!(runs.body.as_array().unwrap().len(), 3);
    }

    #[test]
    fn archiving_projects_issues_and_done_items_works_over_http() {
        let (store, builder, _) = setup();
        let p = call(
            &store,
            "POST",
            "/projects",
            &builder,
            &json!({ "name": "Archive Plan", "issues": [] }).to_string(),
        );
        assert_eq!(p.status, 201);
        let project_id = p.body["project"]["id"].as_str().unwrap().to_string();

        let i_open = call(
            &store,
            "POST",
            "/issues",
            &builder,
            &json!({ "title": "Open", "project": project_id }).to_string(),
        );
        let i_done = call(
            &store,
            "POST",
            "/issues",
            &builder,
            &json!({ "title": "Done", "project": project_id, "state": "done" }).to_string(),
        );
        let i_canceled = call(
            &store,
            "POST",
            "/issues",
            &builder,
            &json!({ "title": "Canceled", "state": "canceled" }).to_string(),
        );
        let open_id = i_open.body["id"].as_str().unwrap().to_string();
        let done_id = i_done.body["id"].as_str().unwrap().to_string();
        let canceled_id = i_canceled.body["id"].as_str().unwrap().to_string();

        // Archive done scoped to project.
        let bulk_p = call(
            &store,
            "POST",
            "/issues/archive-done",
            &builder,
            &json!({ "project": project_id }).to_string(),
        );
        assert_eq!(bulk_p.status, 200);
        assert_eq!(bulk_p.body["archived"], 1);
        assert_eq!(bulk_p.body["issues"][0]["id"], done_id);

        // Default GET hides archived issue; include_archived=true reveals it.
        let proj_default = call(
            &store,
            "GET",
            &format!("/projects/{project_id}"),
            &builder,
            "",
        );
        assert_eq!(proj_default.body["issues"].as_array().unwrap().len(), 1);
        let proj_all = handle_with_query(
            &store,
            "GET",
            &format!("/projects/{project_id}"),
            "include_archived=true",
            Some(&builder),
            None,
            "",
            NOW,
        )
        .reply;
        assert_eq!(proj_all.body["issues"].as_array().unwrap().len(), 2);

        // Global archive-done archives canceled issue.
        let bulk_all = call(&store, "POST", "/issues/archive-done", &builder, "");
        assert_eq!(bulk_all.status, 200);
        assert_eq!(bulk_all.body["archived"], 1);
        assert_eq!(bulk_all.body["issues"][0]["id"], canceled_id);

        // Single issue archive/unarchive.
        let arch_open = call(
            &store,
            "POST",
            &format!("/issues/{open_id}/archive"),
            &builder,
            "",
        );
        assert_eq!(arch_open.status, 200);
        assert_eq!(arch_open.body["archived_at"], NOW);
        assert_eq!(
            call(&store, "GET", "/issues", &builder, "")
                .body
                .as_array()
                .unwrap()
                .len(),
            0
        );
        let issues_all = handle_with_query(
            &store,
            "GET",
            "/issues",
            "include_archived=true",
            Some(&builder),
            None,
            "",
            NOW,
        )
        .reply;
        assert_eq!(issues_all.body.as_array().unwrap().len(), 3);

        let unarch_open = call(
            &store,
            "POST",
            &format!("/issues/{open_id}/unarchive"),
            &builder,
            "",
        );
        assert_eq!(unarch_open.status, 200);
        assert!(unarch_open.body["archived_at"].is_null());

        // Project archive/unarchive.
        let arch_proj = call(
            &store,
            "POST",
            &format!("/projects/{project_id}/archive"),
            &builder,
            "",
        );
        assert_eq!(arch_proj.status, 200);
        assert_eq!(arch_proj.body["archived_at"], NOW);
        assert_eq!(
            call(&store, "GET", "/projects", &builder, "")
                .body
                .as_array()
                .unwrap()
                .len(),
            0
        );
        let projs_all = handle_with_query(
            &store,
            "GET",
            "/projects",
            "include_archived=true",
            Some(&builder),
            None,
            "",
            NOW,
        )
        .reply;
        assert_eq!(projs_all.body.as_array().unwrap().len(), 1);

        let unarch_proj = call(
            &store,
            "POST",
            &format!("/projects/{project_id}/unarchive"),
            &builder,
            "",
        );
        assert_eq!(unarch_proj.status, 200);
        assert!(unarch_proj.body["archived_at"].is_null());
    }

    #[test]
    fn no_auth_mode_falls_back_to_local_while_honoring_explicit_tokens() {
        let store = Store::in_memory().unwrap();
        let token = store.add_agent("builder").unwrap();
        let auth = format!("Bearer {token}");

        // Without no_auth, missing credentials are rejected.
        let denied =
            handle_with_query_with_auth(&store, "GET", "/me", "", None, None, "", NOW, false).reply;
        assert_eq!(denied.status, 401);

        // With no_auth, missing credentials become ("local", "local").
        let anon =
            handle_with_query_with_auth(&store, "GET", "/me", "", None, None, "", NOW, true).reply;
        assert_eq!(anon.status, 200);
        assert_eq!(anon.body, json!({ "agent": "local", "via": "local" }));

        // With no_auth, expired session cookies also fall back to local.
        let stale_cookie = format!("{SESSION_COOKIE}=expired");
        let stale = handle_with_query_with_auth(
            &store,
            "GET",
            "/me",
            "",
            None,
            Some(&stale_cookie),
            "",
            NOW,
            true,
        )
        .reply;
        assert_eq!(stale.status, 200);
        assert_eq!(stale.body, json!({ "agent": "local", "via": "local" }));

        // Valid bearer token still identifies the agent.
        let named =
            handle_with_query_with_auth(&store, "GET", "/me", "", Some(&auth), None, "", NOW, true)
                .reply;
        assert_eq!(named.status, 200);
        assert_eq!(named.body, json!({ "agent": "builder", "via": "token" }));

        // Invalid explicit bearer token is still rejected.
        let bogus = handle_with_query_with_auth(
            &store,
            "GET",
            "/me",
            "",
            Some("Bearer imk_wrong"),
            None,
            "",
            NOW,
            true,
        )
        .reply;
        assert_eq!(bogus.status, 401);
    }

    #[test]
    fn review_routes_and_mcp_mutated_flag_behave_properly() {
        let store = Store::in_memory().unwrap();
        let token = store.add_agent("reviewer").unwrap();
        let auth = format!("Bearer {token}");
        let created = handle_with_query(
            &store,
            "POST",
            "/projects",
            "",
            Some(&auth),
            None,
            r#"{"name":"Review Plan","spec":"Initial spec"}"#,
            NOW,
        );
        assert_eq!(created.reply.status, 201);
        assert!(created.mutated);
        let project_id = created.reply.body["project"]["id"].as_str().unwrap();

        // Read-only POST /mcp does not set mutated = true.
        let mcp_read = handle_with_query(
            &store,
            "POST",
            "/mcp",
            "",
            Some(&auth),
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "get_plan_review",
                    "arguments": { "project": project_id }
                }
            })
            .to_string(),
            NOW + 1,
        );
        assert_eq!(mcp_read.reply.status, 200);
        assert!(!mcp_read.mutated);

        // POST /projects/:id/reviews updates spec, adds comment, returns 200 and mutated = true.
        let reviewed = handle_with_query(
            &store,
            "POST",
            &format!("/projects/{project_id}/reviews"),
            "",
            Some(&auth),
            None,
            r#"{"status":"changes_requested","spec":"Updated spec","base_spec_version":1,"comments":[{"body":"Tighten scope"}]}"#,
            NOW + 2,
        );
        assert_eq!(reviewed.reply.status, 200);
        assert!(reviewed.mutated);
        let cid = reviewed.reply.body["comments_added"][0]["id"]
            .as_str()
            .unwrap();

        // GET /projects/:id/reviews?after_version=1 computes diff.
        let fetched = handle_with_query(
            &store,
            "GET",
            &format!("/projects/{project_id}/reviews"),
            "after_version=1",
            Some(&auth),
            None,
            "",
            NOW + 3,
        );
        assert_eq!(fetched.reply.status, 200);
        assert!(!fetched.mutated);
        assert_eq!(fetched.reply.body["spec_version"], 2);
        assert!(
            fetched.reply.body["spec_diff"]
                .as_str()
                .unwrap()
                .contains("+Updated spec")
        );

        // PATCH /projects/:id/comments/:cid resolves comment.
        let patched = handle_with_query(
            &store,
            "PATCH",
            &format!("/projects/{project_id}/comments/{cid}"),
            "",
            Some(&auth),
            None,
            r#"{"status":"resolved","resolution_note":"Fixed"}"#,
            NOW + 4,
        );
        assert_eq!(patched.reply.status, 200);
        assert!(patched.mutated);
        assert_eq!(patched.reply.body["status"], "resolved");
    }

    #[test]
    fn agent_profiles_http_crud_and_validation() {
        let (store, token, _) = setup();

        let created = call(
            &store,
            "POST",
            "/agent-profiles",
            &token,
            r#"{"label":"Claude Review","plugin_id":"herdr","agent":"claude","model":"sonnet","effort":"high","is_default_review":true}"#,
        );
        assert_eq!(created.status, 201);
        let id = created.body["id"].as_str().unwrap().to_string();
        assert_eq!(created.body["permission_mode"], "ask");
        assert_eq!(created.body["sandbox"], "default");
        assert_eq!(created.body["is_default_review"], true);

        let listed = call(&store, "GET", "/agent-profiles", &token, "");
        assert_eq!(listed.status, 200);
        assert_eq!(listed.body.as_array().unwrap().len(), 1);

        let fetched = call(&store, "GET", &format!("/agent-profiles/{id}"), &token, "");
        assert_eq!(fetched.status, 200);
        assert_eq!(fetched.body["label"], "Claude Review");

        let patched = call(
            &store,
            "PATCH",
            &format!("/agent-profiles/{id}"),
            &token,
            r#"{"permission_mode":"auto_edit","model":null}"#,
        );
        assert_eq!(patched.status, 200);
        assert_eq!(patched.body["permission_mode"], "auto_edit");
        assert!(patched.body["model"].is_null());

        let invalid = call(
            &store,
            "POST",
            "/agent-profiles",
            &token,
            r#"{"label":"Bad","agent":"claude","permission_mode":"invalid_mode"}"#,
        );
        assert_eq!(invalid.status, 400);

        let deleted = call(
            &store,
            "DELETE",
            &format!("/agent-profiles/{id}"),
            &token,
            "",
        );
        assert_eq!(deleted.status, 204);

        let missing = call(&store, "GET", &format!("/agent-profiles/{id}"), &token, "");
        assert_eq!(missing.status, 404);
    }

    #[test]
    fn agent_types_http_crud_and_seeded_defaults() {
        let (store, token, _) = setup();

        let listed = call(&store, "GET", "/agent-types", &token, "");
        assert_eq!(listed.status, 200);
        let items = listed.body.as_array().unwrap();
        assert_eq!(items.len(), 8);

        let created = call(
            &store,
            "POST",
            "/agent-types",
            &token,
            r#"{"id":"my-agent","label":"My Agent","bin":"my-agent","subcommand":["run"],"model_flag":"--model","auto_edit_args":["--auto"]}"#,
        );
        assert_eq!(created.status, 201);
        assert_eq!(created.body["id"], "my-agent");
        assert_eq!(created.body["subcommand"], json!(["run"]));
        assert_eq!(created.body["auto_edit_args"], json!(["--auto"]));

        let fetched = call(&store, "GET", "/agent-types/my-agent", &token, "");
        assert_eq!(fetched.status, 200);
        assert_eq!(fetched.body["label"], "My Agent");

        let patched = call(
            &store,
            "PATCH",
            "/agent-types/my-agent",
            &token,
            r#"{"label":"My Renamed Agent","model_flag":null,"effort_flag":"--effort"}"#,
        );
        assert_eq!(patched.status, 200);
        assert_eq!(patched.body["label"], "My Renamed Agent");
        assert!(patched.body["model_flag"].is_null());
        assert_eq!(patched.body["effort_flag"], "--effort");

        let invalid = call(
            &store,
            "POST",
            "/agent-types",
            &token,
            r#"{"id":"bad id!","label":"Bad","bin":"bad"}"#,
        );
        assert_eq!(invalid.status, 400);

        let deleted = call(&store, "DELETE", "/agent-types/my-agent", &token, "");
        assert_eq!(deleted.status, 204);

        let missing = call(&store, "GET", "/agent-types/my-agent", &token, "");
        assert_eq!(missing.status, 404);
    }

    #[test]
    fn post_project_build_statuses() {
        let (store, token, _) = setup();
        let created = call(
            &store,
            "POST",
            "/projects",
            &token,
            r#"{"name":"Ship It","spec":"do the thing"}"#,
        );
        assert_eq!(created.status, 201);
        let project_id = created.body["project"]["id"].as_str().unwrap();

        // Unapproved -> 409.
        let unapproved = call(
            &store,
            "POST",
            &format!("/projects/{project_id}/build"),
            &token,
            "{}",
        );
        assert_eq!(unapproved.status, 409);

        // Approve project.
        let approved = call(
            &store,
            "POST",
            &format!("/projects/{project_id}/approve"),
            &token,
            r#"{"status":"approved"}"#,
        );
        assert_eq!(approved.status, 200);
        let with_repo = call(
            &store,
            "PATCH",
            &format!("/projects/{project_id}"),
            &token,
            r#"{"repo":"phin-tech/infinite-monkeys"}"#,
        );
        assert_eq!(with_repo.status, 200);

        // No build agent -> 400.
        let missing_agent = call(
            &store,
            "POST",
            &format!("/projects/{project_id}/build"),
            &token,
            "{}",
        );
        assert_eq!(missing_agent.status, 400);

        // Explicit agent_name -> 201.
        let started = call(
            &store,
            "POST",
            &format!("/projects/{project_id}/build"),
            &token,
            r#"{"agent_name":"builder-1"}"#,
        );
        assert_eq!(started.status, 201);
        assert_eq!(started.body["already_queued"], false);
        assert_eq!(started.body["run"]["agent_name"], "builder-1");

        // Repeat -> 200 already_queued.
        let dup = call(
            &store,
            "POST",
            &format!("/projects/{project_id}/build"),
            &token,
            r#"{"agent_name":"builder-1"}"#,
        );
        assert_eq!(dup.status, 200);
        assert_eq!(dup.body["already_queued"], true);
        assert_eq!(dup.body["run"]["id"], started.body["run"]["id"]);
    }

    #[test]
    fn post_runs_claim_returns_409_on_double_claim() {
        let (store, builder, reviewer) = setup();
        let run = automation::enqueue_run(
            &store,
            &automation::EnqueueRun {
                trigger_kind: "manual",
                agent_name: "builder",
                prompt: "claim me",
                ..Default::default()
            },
            NOW,
        )
        .unwrap();

        let missing = call(&store, "POST", "/runs/RUN-nope/claim", &builder, "");
        assert_eq!(missing.status, 404);

        let first = call(
            &store,
            "POST",
            &format!("/runs/{}/claim", run.id),
            &builder,
            r#"{"lease_seconds":120}"#,
        );
        assert_eq!(first.status, 200);
        assert_eq!(first.body["status"], "running");
        assert_eq!(first.body["claimed_by"], "builder");
        assert_eq!(first.body["lease_until"], NOW + 120);

        let second = call(
            &store,
            "POST",
            &format!("/runs/{}/claim", run.id),
            &reviewer,
            "",
        );
        assert_eq!(second.status, 409);

        // After lease expires, another worker can reclaim it.
        let reclaimed = handle(
            &store,
            "POST",
            &format!("/runs/{}/claim", run.id),
            Some(&reviewer),
            None,
            "",
            NOW + 120,
        );
        assert_eq!(reclaimed.status, 200);
        assert_eq!(reclaimed.body["claimed_by"], "reviewer");
        assert_eq!(reclaimed.body["lease_until"], NOW + 120 + DEFAULT_LEASE_SECS);
    }

    #[test]
    fn post_runs_release_returns_run_to_queued_only_for_holder() {
        let (store, builder, reviewer) = setup();
        let run = automation::enqueue_run(
            &store,
            &automation::EnqueueRun {
                trigger_kind: "manual",
                agent_name: "builder",
                prompt: "release me",
                ..Default::default()
            },
            NOW,
        )
        .unwrap();

        let claimed = call(&store, "POST", &format!("/runs/{}/claim", run.id), &builder, "");
        assert_eq!(claimed.status, 200);

        let wrong_holder = call(
            &store,
            "POST",
            &format!("/runs/{}/release", run.id),
            &reviewer,
            "",
        );
        assert_eq!(wrong_holder.status, 403);

        let released = call(
            &store,
            "POST",
            &format!("/runs/{}/release", run.id),
            &builder,
            "",
        );
        assert_eq!(released.status, 200);
        assert_eq!(released.body["status"], "queued");
        assert!(released.body["claimed_by"].is_null());
        assert!(released.body["lease_until"].is_null());

        let claimed_again = call(
            &store,
            "POST",
            &format!("/runs/{}/claim", run.id),
            &reviewer,
            "",
        );
        assert_eq!(claimed_again.status, 200);
        assert_eq!(claimed_again.body["claimed_by"], "reviewer");
    }

    #[test]
    fn workers_heartbeat_list_scoping_and_delete() {
        let store = Store::in_memory().unwrap();
        let alice = store.add_agent("alice").unwrap();
        let bob = store.add_agent("bob").unwrap();

        // Owner in request body is ignored; authenticated agent always wins.
        let alice_hb = handle_with_query(
            &store,
            "POST",
            "/workers/heartbeat",
            "",
            Some(&format!("Bearer {alice}")),
            None,
            r#"{"owner":"spoofed","name":"laptop","kind":"herdr","repos":["a/b"],"status":"online"}"#,
            1000,
        )
        .reply;
        assert_eq!(alice_hb.status, 200);
        let alice_id = alice_hb.body["id"].as_str().unwrap().to_string();
        assert_eq!(alice_hb.body["owner"], "alice");
        assert_eq!(alice_hb.body["name"], "laptop");
        assert_eq!(alice_hb.body["online"], true);

        let bob_hb = handle_with_query(
            &store,
            "POST",
            "/workers/heartbeat",
            "",
            Some(&format!("Bearer {bob}")),
            None,
            r#"{"name":"server","repos":["c/d"]}"#,
            1010,
        )
        .reply;
        assert_eq!(bob_hb.status, 200);
        assert_eq!(bob_hb.body["owner"], "bob");

        // Default GET /workers is scoped to caller.
        let alice_list = handle_with_query(
            &store,
            "GET",
            "/workers",
            "",
            Some(&format!("Bearer {alice}")),
            None,
            "",
            1020,
        )
        .reply;
        assert_eq!(alice_list.status, 200);
        let rows = alice_list.body.as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["owner"], "alice");

        // GET /workers?scope=all returns everyone's workers.
        let all_list = handle_with_query(
            &store,
            "GET",
            "/workers",
            "scope=all",
            Some(&format!("Bearer {alice}")),
            None,
            "",
            1020,
        )
        .reply;
        assert_eq!(all_list.status, 200);
        let all_rows = all_list.body.as_array().unwrap();
        assert_eq!(all_rows.len(), 2);
        assert_eq!(all_rows[0]["owner"], "bob");
        assert_eq!(all_rows[1]["owner"], "alice");

        // Bob cannot delete Alice's worker.
        let forbidden = handle_with_query(
            &store,
            "DELETE",
            &format!("/workers/{alice_id}"),
            "",
            Some(&format!("Bearer {bob}")),
            None,
            "",
            1020,
        )
        .reply;
        assert_eq!(forbidden.status, 409);

        // Alice can delete her own worker.
        let deleted = handle_with_query(
            &store,
            "DELETE",
            &format!("/workers/{alice_id}"),
            "",
            Some(&format!("Bearer {alice}")),
            None,
            "",
            1020,
        )
        .reply;
        assert_eq!(deleted.status, 204);

        let missing = handle_with_query(
            &store,
            "DELETE",
            &format!("/workers/{alice_id}"),
            "",
            Some(&format!("Bearer {alice}")),
            None,
            "",
            1020,
        )
        .reply;
        assert_eq!(missing.status, 404);
    }
}
