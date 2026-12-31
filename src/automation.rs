//! Durable Run queue, cron and state-transition Schedules, and multi-agent Workflows with loop-backs and cost rollups.
//!
//! Every rule that claims a Run, deduplicates a trigger, enforces `max_loops` or `budget_usd`, or advances a Workflow
//! lives here rather than in the HTTP layer, so it can be tested without a socket.

use std::collections::HashSet;

use serde::{Deserialize, Deserializer, Serialize};

use crate::checks::{self, CheckResult};
use crate::cost::{self, Usage};
use crate::cron::CronExpr;
use crate::db::{Db, DbError, DbRow, DbVal};
use crate::state::{
    BuiltinCheck, IssueState, RunOutcome, RunStatus, ScheduleKind, StepKind, TriggerEventKind,
    WorkflowRunStatus,
};
use crate::store::{
    Comment, Issue, IssuePatch, Project, Store, WorkError, parse_col, parse_opt_col,
};

const RUN_COLUMNS: &str = "id, trigger_kind, trigger_id, workflow_run_id, step_key, attempt, via_edge_id, \
    project_id, issue_id, agent_name, prompt, status, outcome, claimed_by, lease_until, model, \
    input_tokens, output_tokens, cache_read_tokens, cost_usd, comment_id, error, \
    created_at, started_at, finished_at, milestone_id";

const SCHEDULE_COLUMNS: &str = "id, name, enabled, kind, cron_expr, from_state, to_state, \
    label_filter, project_id, agent_name, prompt_template, webhook_url, \
    workflow_id, event_kind, mention_filter, \
    last_run_at, next_run_at, created_by, created_at, updated_at";

const WORKFLOW_COLUMNS: &str = "id, name, description, enabled, project_id, trigger_state, \
    max_loops, budget_usd, created_by, created_at, updated_at, version";

const WORKFLOW_STEP_COLUMNS: &str = "id, workflow_id, step_key, name, step_kind, check_kind, sub_workflow_id, agent_name, \
    prompt_template, enter_state, is_entry, pos_x, pos_y";

const WORKFLOW_EDGE_COLUMNS: &str =
    "id, workflow_id, from_step, to_step, on_outcome, set_state, label, max_traversals";

const WORKFLOW_RUN_COLUMNS: &str = "id, workflow_id, issue_id, parent_workflow_run_id, status, current_step, loop_count, \
    total_input_tokens, total_output_tokens, total_cache_read_tokens, total_cost_usd, \
    started_by, started_at, finished_at, milestone_id, workflow_version";

const MAX_SUB_WORKFLOW_DEPTH: usize = 5;

fn default_true() -> bool {
    true
}

fn default_max_loops() -> i64 {
    3
}

// -----------------------------------------------------------------------------
// Durable Run Queue
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Run {
    pub id: String,
    pub trigger_kind: String,
    pub trigger_id: Option<String>,
    pub workflow_run_id: Option<String>,
    pub step_key: Option<String>,
    pub attempt: i64,
    pub via_edge_id: Option<String>,
    pub project_id: Option<String>,
    pub milestone_id: Option<String>,
    pub issue_id: Option<String>,
    pub agent_name: String,
    pub prompt: String,
    pub status: RunStatus,
    pub outcome: Option<RunOutcome>,
    pub claimed_by: Option<String>,
    pub lease_until: Option<i64>,
    pub model: Option<String>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cost_usd: f64,
    pub comment_id: Option<i64>,
    pub error: Option<String>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct EnqueueRun<'a> {
    pub trigger_kind: &'a str,
    pub trigger_id: Option<&'a str>,
    pub workflow_run_id: Option<&'a str>,
    pub step_key: Option<&'a str>,
    pub attempt: i64,
    pub via_edge_id: Option<&'a str>,
    pub project_id: Option<&'a str>,
    pub issue_id: Option<&'a str>,
    pub agent_name: &'a str,
    pub prompt: &'a str,
}

impl Default for EnqueueRun<'_> {
    fn default() -> Self {
        Self {
            trigger_kind: "",
            trigger_id: None,
            workflow_run_id: None,
            step_key: None,
            attempt: 1,
            via_edge_id: None,
            project_id: None,
            issue_id: None,
            agent_name: "",
            prompt: "",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct FinishRunInput {
    pub outcome: RunOutcome,
    pub comment: Option<String>,
    pub error: Option<String>,
    #[serde(default)]
    pub usage: Usage,
}

#[derive(Debug, Clone, Serialize)]
pub struct FinishedRun {
    pub run: Run,
    pub comment: Option<Comment>,
    pub workflow_run: Option<WorkflowRun>,
    pub next_run: Option<Run>,
}

/// Adds a queued Run to the durable queue.
pub fn enqueue_run(store: &Store, input: &EnqueueRun<'_>, now: i64) -> Result<Run, WorkError> {
    if input.trigger_kind.trim().is_empty() {
        return Err(WorkError::Invalid(
            "run trigger_kind must not be empty".to_string(),
        ));
    }
    if input.agent_name.trim().is_empty() {
        return Err(WorkError::Invalid(
            "run agent_name must not be empty".to_string(),
        ));
    }
    let attempt = input.attempt.max(1);
    let id = new_id("RUN");
    let step_order = match input.workflow_run_id {
        Some(wf_run_id) => store.db().query_row(
            "SELECT COALESCE(MAX(step_order), 0) + 1 FROM runs WHERE workflow_run_id = ?1",
            &[wf_run_id.into()],
            |row| row.get_i64(0),
        )?,
        None => 0,
    };
    let milestone_id = match input.issue_id {
        Some(iss_id) => store
            .issue(iss_id)
            .ok()
            .and_then(|issue| issue.milestone),
        None => None,
    };
    store.db().execute(
        "INSERT INTO runs (
             id, trigger_kind, trigger_id, workflow_run_id, step_key, attempt, step_order,
             via_edge_id, project_id, milestone_id, issue_id, agent_name, prompt, status, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'queued', ?14)",
        &[
            id.as_str().into(),
            input.trigger_kind.into(),
            input.trigger_id.into(),
            input.workflow_run_id.into(),
            input.step_key.into(),
            attempt.into(),
            step_order.into(),
            input.via_edge_id.into(),
            input.project_id.into(),
            milestone_id.as_deref().into(),
            input.issue_id.into(),
            input.agent_name.into(),
            input.prompt.into(),
            now.into(),
        ],
    )?;
    get_run(store, &id)
}

/// Lists Runs newest first, optionally filtered by `agent` and/or `status`.
pub fn list_runs(
    store: &Store,
    agent: Option<&str>,
    status: Option<RunStatus>,
    limit: usize,
) -> Result<Vec<Run>, WorkError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut clauses = Vec::new();
    let mut values: Vec<DbVal> = Vec::new();
    if let Some(agent_name) = agent {
        values.push(agent_name.into());
        clauses.push(format!("agent_name = ?{}", values.len()));
    }
    if let Some(run_status) = status {
        values.push(run_status.into());
        clauses.push(format!("status = ?{}", values.len()));
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    values.push((limit.min(i64::MAX as usize) as i64).into());
    let limit_idx = values.len();
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM runs {where_sql} ORDER BY created_at DESC, step_order DESC, id DESC LIMIT ?{limit_idx}"
    );
    Ok(store.db().query_all(&sql, &values, run_from_row)?)
}

/// Returns a single Run by id.
pub fn get_run(store: &Store, id: &str) -> Result<Run, WorkError> {
    let sql = format!("SELECT {RUN_COLUMNS} FROM runs WHERE id = ?1");
    store
        .db()
        .query_opt(&sql, &[id.into()], run_from_row)?
        .ok_or_else(|| WorkError::NotFound(id.to_string()))
}

/// Claims the oldest queued Run (or running Run whose lease has expired) for `agent`.
pub fn claim_next_run(
    store: &Store,
    agent: &str,
    lease_secs: i64,
    now: i64,
) -> Result<Option<Run>, WorkError> {
    if lease_secs <= 0 {
        return Err(WorkError::Invalid(
            "lease_secs must be positive".to_string(),
        ));
    }
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM runs
         WHERE agent_name = ?1
           AND (status = 'queued' OR (status = 'running' AND (lease_until IS NULL OR lease_until <= ?2)))
         ORDER BY created_at ASC, step_order ASC, id ASC
         LIMIT 1"
    );
    let candidate = store
        .db()
        .query_opt(&sql, &[agent.into(), now.into()], run_from_row)?;
    let Some(run) = candidate else {
        return Ok(None);
    };

    let next_status = run.status.transition(RunStatus::Running)?;
    let changed = store.db().execute(
        "UPDATE runs
         SET status = ?5,
             claimed_by = ?2,
             lease_until = ?3,
             started_at = COALESCE(started_at, ?4)
         WHERE id = ?1
           AND (status = 'queued' OR (status = 'running' AND (lease_until IS NULL OR lease_until <= ?4)))",
        &[
            run.id.as_str().into(),
            agent.into(),
            (now + lease_secs).into(),
            now.into(),
            next_status.into(),
        ],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    Ok(Some(get_run(store, &run.id)?))
}

/// Atomically claims a specific queued Run (or a running Run whose lease has expired) for `agent`.
///
/// Returns `WorkError::NotFound` if the Run does not exist, or `WorkError::Conflict` if the Run is
/// already held by an active, non-expired lease or is in a terminal state.
pub fn claim_run_by_id(
    store: &Store,
    run_id: &str,
    agent: &str,
    lease_secs: i64,
    now: i64,
) -> Result<Run, WorkError> {
    if lease_secs <= 0 {
        return Err(WorkError::Invalid(
            "lease_secs must be positive".to_string(),
        ));
    }
    let run = get_run(store, run_id)?;
    let reclaim = match run.status {
        RunStatus::Queued => false,
        RunStatus::Running => {
            if run.lease_until.is_some_and(|until| until > now) {
                return Err(WorkError::Conflict(format!(
                    "run {run_id} is already running (claimed by {} until {})",
                    run.claimed_by.as_deref().unwrap_or("unknown"),
                    run.lease_until.unwrap_or_default(),
                )));
            }
            true
        }
        other => {
            return Err(WorkError::Conflict(format!(
                "run {run_id} is {other} and cannot be claimed"
            )));
        }
    };
    let next_status = run.status.transition(RunStatus::Running)?;
    let changed = store.db().execute(
        "UPDATE runs
         SET status = ?5,
             claimed_by = ?2,
             lease_until = ?3,
             started_at = COALESCE(started_at, ?4)
         WHERE id = ?1
           AND (status = 'queued' OR (status = 'running' AND (lease_until IS NULL OR lease_until <= ?4)))",
        &[
            run_id.into(),
            agent.into(),
            (now + lease_secs).into(),
            now.into(),
            next_status.into(),
        ],
    )?;
    if changed == 0 {
        return Err(WorkError::Conflict(format!(
            "run {run_id} was claimed concurrently"
        )));
    }
    if reclaim {
        let prev_worker = run.claimed_by.as_deref().unwrap_or("unknown");
        let expired_at = run
            .lease_until
            .map(|t| t.to_string())
            .unwrap_or_else(|| "none".to_string());
        let note = format!(
            "Re-claimed run {run_id} by {agent} after lease expired (previous holder: {prev_worker}, lease_until: {expired_at})."
        );
        if let Some(issue_id) = run.issue_id.as_deref() {
            let _ = store.comment(issue_id, agent, &note, now)?;
        }
        store.record_event(
            run.project_id.as_deref(),
            run.issue_id.as_deref(),
            agent,
            "run_reclaimed",
            &serde_json::json!({
                "run_id": run_id,
                "previous_claimed_by": run.claimed_by,
                "previous_lease_until": run.lease_until,
                "new_claimed_by": agent,
            }),
            now,
        )?;
    }
    get_run(store, run_id)
}

/// Extends an active Run's lease for the agent holding it.
pub fn renew_run(
    store: &Store,
    run_id: &str,
    agent: &str,
    lease_secs: i64,
    now: i64,
) -> Result<Run, WorkError> {
    if lease_secs <= 0 {
        return Err(WorkError::Invalid(
            "lease_secs must be positive".to_string(),
        ));
    }
    let run = get_run(store, run_id)?;
    if run.status != RunStatus::Running {
        return Err(WorkError::Conflict(format!(
            "run {run_id} is {} and cannot be renewed",
            run.status
        )));
    }
    let _ = run.status.transition(RunStatus::Running)?;
    if run.claimed_by.as_deref() != Some(agent) {
        return Err(WorkError::NotHolder {
            id: run_id.to_string(),
            agent: agent.to_string(),
        });
    }
    if run.lease_until.is_none_or(|until| until <= now) {
        return Err(WorkError::Lapsed {
            id: run_id.to_string(),
            agent: agent.to_string(),
        });
    }
    store.db().execute(
        "UPDATE runs SET lease_until = ?2 WHERE id = ?1",
        &[run_id.into(), (now + lease_secs).into()],
    )?;
    get_run(store, run_id)
}

/// Releases a running Run held by `agent` back to `queued` so another worker can claim it immediately.
pub fn release_run(
    store: &Store,
    run_id: &str,
    agent: &str,
    now: i64,
) -> Result<Run, WorkError> {
    let run = get_run(store, run_id)?;
    if run.status != RunStatus::Running {
        return Err(WorkError::Conflict(format!(
            "run {run_id} is {} and cannot be released",
            run.status
        )));
    }
    if run.claimed_by.as_deref() != Some(agent) {
        return Err(WorkError::NotHolder {
            id: run_id.to_string(),
            agent: agent.to_string(),
        });
    }
    let next_status = run.status.transition(RunStatus::Queued)?;
    let changed = store.db().execute(
        "UPDATE runs
         SET status = ?3, claimed_by = NULL, lease_until = NULL
         WHERE id = ?1 AND status = 'running' AND claimed_by = ?2",
        &[run_id.into(), agent.into(), next_status.into()],
    )?;
    if changed == 0 {
        return Err(WorkError::Conflict(format!(
            "run {run_id} could not be released"
        )));
    }
    let updated = get_run(store, run_id)?;
    store.record_event(
        updated.project_id.as_deref(),
        updated.issue_id.as_deref(),
        agent,
        "run_released",
        &serde_json::json!({
            "run_id": updated.id,
            "agent_name": updated.agent_name,
        }),
        now,
    )?;
    Ok(updated)
}

/// Closes any open (`queued` or `running`) `plan_review` Runs for `project_id`.
///
/// Queued runs are always transitioned to `canceled` (since `queued -> completed` is illegal).
/// Running runs are transitioned to `completed` with outcome `done` when `complete_running` is true,
/// or `canceled` otherwise. Records a `"run_completed"` or `"run_canceled"` event for each closed run.
pub fn close_open_plan_review_runs(
    store: &Store,
    project_id: &str,
    actor: &str,
    complete_running: bool,
    reason: &str,
    now: i64,
) -> Result<Vec<Run>, WorkError> {
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM runs
         WHERE trigger_kind = 'plan_review'
           AND project_id = ?1
           AND status IN ('queued', 'running')
         ORDER BY created_at ASC, step_order ASC, id ASC"
    );
    let open = store.db().query_all(&sql, &[project_id.into()], run_from_row)?;
    let mut closed = Vec::with_capacity(open.len());
    for run in open {
        let should_complete = complete_running && run.status == RunStatus::Running;
        let target_status = if should_complete {
            RunStatus::Completed
        } else {
            RunStatus::Canceled
        };
        let next_status = run.status.transition(target_status)?;
        let (outcome, event_kind) = if should_complete {
            (Some(RunOutcome::Done), "run_completed")
        } else {
            (None, "run_canceled")
        };
        store.db().execute(
            "UPDATE runs
             SET status = ?2, outcome = ?3, claimed_by = NULL, lease_until = NULL, finished_at = ?4
             WHERE id = ?1",
            &[
                run.id.as_str().into(),
                next_status.into(),
                outcome.into(),
                now.into(),
            ],
        )?;
        let updated = get_run(store, &run.id)?;
        store.record_event(
            updated.project_id.as_deref(),
            updated.issue_id.as_deref(),
            actor,
            event_kind,
            &serde_json::json!({
                "run_id": updated.id,
                "agent_name": updated.agent_name,
                "reason": reason,
            }),
            now,
        )?;
        closed.push(updated);
    }
    Ok(closed)
}

/// Cancels a queued or running Run.
pub fn cancel_run(store: &Store, run_id: &str, actor: &str, now: i64) -> Result<Run, WorkError> {
    let run = get_run(store, run_id)?;
    let next_status = run.status.transition(RunStatus::Canceled)?;
    store.db().execute(
        "UPDATE runs
         SET status = ?3, outcome = NULL, claimed_by = NULL, lease_until = NULL, finished_at = ?2
         WHERE id = ?1",
        &[run_id.into(), now.into(), next_status.into()],
    )?;
    let updated = get_run(store, run_id)?;
    store.record_event(
        updated.project_id.as_deref(),
        updated.issue_id.as_deref(),
        actor,
        "run_canceled",
        &serde_json::json!({
            "run_id": updated.id,
            "agent_name": updated.agent_name,
        }),
        now,
    )?;
    Ok(updated)
}

/// Completes or fails a Run held by `agent`, records usage/cost, posts any Comment, and advances its Workflow if part of one.
pub fn finish_run(
    store: &Store,
    run_id: &str,
    agent: &str,
    input: &FinishRunInput,
    now: i64,
) -> Result<FinishedRun, WorkError> {
    let run = get_run(store, run_id)?;
    let target_status = if input.outcome == RunOutcome::Failed {
        RunStatus::Failed
    } else {
        RunStatus::Completed
    };
    if run.status != RunStatus::Running {
        run.status.transition(target_status)?;
        return Err(WorkError::NotHolder {
            id: run_id.to_string(),
            agent: agent.to_string(),
        });
    }
    if run.claimed_by.as_deref() != Some(agent) {
        return Err(WorkError::NotHolder {
            id: run_id.to_string(),
            agent: agent.to_string(),
        });
    }
    if run.lease_until.is_none_or(|until| until <= now) {
        return Err(WorkError::Lapsed {
            id: run_id.to_string(),
            agent: agent.to_string(),
        });
    }

    let cost_usd = cost::resolve_cost(&input.usage);
    let input_tokens = input.usage.input_tokens.max(0);
    let output_tokens = input.usage.output_tokens.max(0);
    let cache_read_tokens = input.usage.cache_read_tokens.max(0);
    let new_status = run.status.transition(target_status)?;

    let posted_comment = match (run.issue_id.as_deref(), input.comment.as_deref()) {
        (Some(issue_id), Some(body)) if !body.trim().is_empty() => {
            Some(store.comment(issue_id, agent, body, now)?)
        }
        _ => None,
    };
    let comment_id = posted_comment.as_ref().map(|c| c.id);

    store.db().execute(
        "UPDATE runs
         SET status = ?2,
             outcome = ?3,
             lease_until = NULL,
             model = ?4,
             input_tokens = ?5,
             output_tokens = ?6,
             cache_read_tokens = ?7,
             cost_usd = ?8,
             comment_id = ?9,
             error = ?10,
             finished_at = ?11
         WHERE id = ?1",
        &[
            run_id.into(),
            new_status.into(),
            input.outcome.into(),
            input.usage.model.as_deref().into(),
            input_tokens.into(),
            output_tokens.into(),
            cache_read_tokens.into(),
            cost_usd.into(),
            comment_id.into(),
            input.error.as_deref().into(),
            now.into(),
        ],
    )?;

    let updated = get_run(store, run_id)?;
    store.record_event(
        updated.project_id.as_deref(),
        updated.issue_id.as_deref(),
        agent,
        "run_finished",
        &serde_json::json!({
            "run_id": updated.id,
            "status": updated.status,
            "outcome": updated.outcome,
            "workflow_run_id": updated.workflow_run_id,
            "step_key": updated.step_key,
            "model": updated.model,
            "input_tokens": updated.input_tokens,
            "output_tokens": updated.output_tokens,
            "cache_read_tokens": updated.cache_read_tokens,
            "cost_usd": updated.cost_usd,
        }),
        now,
    )?;

    let (workflow_run, next_run) = if let Some(ref wf_run_id) = updated.workflow_run_id {
        let feedback = posted_comment.as_ref().map(|c| c.body.as_str());
        let (wf_run, next) =
            advance_workflow(store, wf_run_id, &updated, input.outcome, feedback, now)?;
        (Some(wf_run), next)
    } else {
        (None, None)
    };

    Ok(FinishedRun {
        run: updated,
        comment: posted_comment,
        workflow_run,
        next_run,
    })
}

// -----------------------------------------------------------------------------
// Schedules (Cron & State-Transition Triggers)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Schedule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub kind: ScheduleKind,
    pub cron_expr: Option<String>,
    pub from_state: Option<IssueState>,
    pub to_state: Option<IssueState>,
    pub label_filter: Option<String>,
    pub project_id: Option<String>,
    pub agent_name: String,
    pub prompt_template: String,
    pub webhook_url: Option<String>,
    pub workflow_id: Option<String>,
    pub event_kind: Option<TriggerEventKind>,
    pub mention_filter: Option<String>,
    pub last_run_at: Option<i64>,
    pub next_run_at: Option<i64>,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ScheduleInput {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub kind: ScheduleKind,
    pub cron_expr: Option<String>,
    pub from_state: Option<IssueState>,
    pub to_state: Option<IssueState>,
    pub label_filter: Option<String>,
    pub project_id: Option<String>,
    #[serde(default)]
    pub agent_name: String,
    #[serde(default)]
    pub prompt_template: String,
    pub webhook_url: Option<String>,
    #[serde(default)]
    pub workflow_id: Option<String>,
    #[serde(default)]
    pub event_kind: Option<TriggerEventKind>,
    #[serde(default)]
    pub mention_filter: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SchedulePatch {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    #[serde(default, deserialize_with = "double_option")]
    pub cron_expr: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub from_state: Option<Option<IssueState>>,
    #[serde(default, deserialize_with = "double_option")]
    pub to_state: Option<Option<IssueState>>,
    #[serde(default, deserialize_with = "double_option")]
    pub label_filter: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub project_id: Option<Option<String>>,
    pub agent_name: Option<String>,
    pub prompt_template: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    pub webhook_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub workflow_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub event_kind: Option<Option<TriggerEventKind>>,
    #[serde(default, deserialize_with = "double_option")]
    pub mention_filter: Option<Option<String>>,
}

/// Creates a cron, state-transition, or lifecycle-event Schedule.
pub fn create_schedule(
    store: &Store,
    input: &ScheduleInput,
    actor: &str,
    now: i64,
) -> Result<Schedule, WorkError> {
    let workflow_id = input
        .workflow_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let mention_filter = input
        .mention_filter
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let next_run_at = validate_schedule_fields(
        store,
        &input.name,
        input.enabled,
        input.kind,
        input.cron_expr.as_deref(),
        input.to_state,
        input.project_id.as_deref(),
        &input.agent_name,
        workflow_id,
        input.event_kind,
        now,
    )?;

    let id = new_id("SCH");
    store.db().execute(
        "INSERT INTO schedules (
             id, name, enabled, kind, cron_expr, from_state, to_state, label_filter,
             project_id, agent_name, prompt_template, webhook_url,
             workflow_id, event_kind, mention_filter, next_run_at,
             created_by, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?18)",
        &[
            id.as_str().into(),
            input.name.as_str().into(),
            input.enabled.into(),
            input.kind.into(),
            input.cron_expr.as_deref().into(),
            input.from_state.into(),
            input.to_state.into(),
            input.label_filter.as_deref().into(),
            input.project_id.as_deref().into(),
            input.agent_name.as_str().into(),
            input.prompt_template.as_str().into(),
            input.webhook_url.as_deref().into(),
            workflow_id.into(),
            input.event_kind.into(),
            mention_filter.into(),
            next_run_at.into(),
            actor.into(),
            now.into(),
        ],
    )?;
    get_schedule(store, &id)
}

/// Lists all Schedules in creation order.
pub fn list_schedules(store: &Store) -> Result<Vec<Schedule>, WorkError> {
    let sql = format!("SELECT {SCHEDULE_COLUMNS} FROM schedules ORDER BY created_at, id");
    Ok(store.db().query_all(&sql, &[], schedule_from_row)?)
}

/// Returns a single Schedule by id.
pub fn get_schedule(store: &Store, id: &str) -> Result<Schedule, WorkError> {
    let sql = format!("SELECT {SCHEDULE_COLUMNS} FROM schedules WHERE id = ?1");
    store
        .db()
        .query_opt(&sql, &[id.into()], schedule_from_row)?
        .ok_or_else(|| WorkError::NotFound(id.to_string()))
}

/// Applies a partial update to an existing Schedule, recomputing `next_run_at` when cron timing or enabled changes.
pub fn update_schedule(
    store: &Store,
    id: &str,
    patch: &SchedulePatch,
    now: i64,
) -> Result<Schedule, WorkError> {
    let current = get_schedule(store, id)?;
    let name = patch.name.as_deref().unwrap_or(&current.name);
    let enabled = patch.enabled.unwrap_or(current.enabled);
    let cron_expr = match &patch.cron_expr {
        Some(value) => value.as_deref(),
        None => current.cron_expr.as_deref(),
    };
    let from_state = match &patch.from_state {
        Some(value) => *value,
        None => current.from_state,
    };
    let to_state = match &patch.to_state {
        Some(value) => *value,
        None => current.to_state,
    };
    let label_filter = match &patch.label_filter {
        Some(value) => value.as_deref(),
        None => current.label_filter.as_deref(),
    };
    let project_id = match &patch.project_id {
        Some(value) => value.as_deref(),
        None => current.project_id.as_deref(),
    };
    let agent_name = patch.agent_name.as_deref().unwrap_or(&current.agent_name);
    let prompt_template = patch
        .prompt_template
        .as_deref()
        .unwrap_or(&current.prompt_template);
    let webhook_url = match &patch.webhook_url {
        Some(value) => value.as_deref(),
        None => current.webhook_url.as_deref(),
    };
    let workflow_id = match &patch.workflow_id {
        Some(value) => value
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty()),
        None => current.workflow_id.as_deref(),
    };
    let event_kind = match &patch.event_kind {
        Some(value) => *value,
        None => current.event_kind,
    };
    let mention_filter = match &patch.mention_filter {
        Some(value) => value
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty()),
        None => current.mention_filter.as_deref(),
    };

    let computed_next = validate_schedule_fields(
        store,
        name,
        enabled,
        current.kind,
        cron_expr,
        to_state,
        project_id,
        agent_name,
        workflow_id,
        event_kind,
        now,
    )?;

    let cron_changed = patch.cron_expr.is_some() && cron_expr != current.cron_expr.as_deref();
    let reenabled = !current.enabled && enabled;
    let next_run_at = if current.kind != ScheduleKind::Cron || !enabled {
        None
    } else if cron_changed || reenabled || current.next_run_at.is_none() {
        computed_next
    } else {
        current.next_run_at
    };

    store.db().execute(
        "UPDATE schedules SET
             name = ?2, enabled = ?3, cron_expr = ?4, from_state = ?5, to_state = ?6,
             label_filter = ?7, project_id = ?8, agent_name = ?9, prompt_template = ?10,
             webhook_url = ?11, workflow_id = ?12, event_kind = ?13, mention_filter = ?14,
             next_run_at = ?15, updated_at = ?16
         WHERE id = ?1",
        &[
            id.into(),
            name.into(),
            enabled.into(),
            cron_expr.into(),
            from_state.into(),
            to_state.into(),
            label_filter.into(),
            project_id.into(),
            agent_name.into(),
            prompt_template.into(),
            webhook_url.into(),
            workflow_id.into(),
            event_kind.into(),
            mention_filter.into(),
            next_run_at.into(),
            now.into(),
        ],
    )?;
    get_schedule(store, id)
}

/// Deletes a Schedule. Past Runs remain for audit history.
pub fn delete_schedule(store: &Store, id: &str) -> Result<(), WorkError> {
    let changed = store
        .db()
        .execute("DELETE FROM schedules WHERE id = ?1", &[id.into()])?;
    if changed == 0 {
        return Err(WorkError::NotFound(id.to_string()));
    }
    Ok(())
}

/// Triggers a Schedule manually: starts its Workflow on the top ready Issue in its Project when configured,
/// or falls back to enqueuing a single Run. Returns `(run, schedule.webhook_url)`.
pub fn trigger_schedule(
    store: &Store,
    id: &str,
    actor: &str,
    now: i64,
) -> Result<(Run, Option<String>), WorkError> {
    let schedule = get_schedule(store, id)?;
    if let Some(wf_id) = schedule
        .workflow_id
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        if let Some(pid) = schedule.project_id.as_deref() {
            let status = crate::plan::plan_status(store, pid, now)?;
            if let Some(issue) = status.ready.first() {
                let (wf_run, run) = start_workflow(store, wf_id, &issue.id, actor, now)?;
                store.db().execute(
                    "UPDATE schedules SET last_run_at = ?2, updated_at = ?2 WHERE id = ?1",
                    &[schedule.id.as_str().into(), now.into()],
                )?;
                store.record_event(
                    Some(pid),
                    Some(&issue.id),
                    actor,
                    "schedule_triggered",
                    &serde_json::json!({
                        "schedule_id": schedule.id,
                        "workflow_id": wf_id,
                        "workflow_run_id": wf_run.id,
                        "run_id": run.id,
                        "trigger": "manual",
                    }),
                    now,
                )?;
                return Ok((run, schedule.webhook_url));
            }
        }
        if schedule.agent_name.trim().is_empty() {
            return Err(WorkError::Conflict(format!(
                "schedule {id} targets workflow {wf_id}, but no ready issue or fallback agent_name is available"
            )));
        }
    }

    let run = enqueue_run(
        store,
        &EnqueueRun {
            trigger_kind: "manual",
            trigger_id: Some(&schedule.id),
            project_id: schedule.project_id.as_deref(),
            agent_name: &schedule.agent_name,
            prompt: &schedule.prompt_template,
            ..EnqueueRun::default()
        },
        now,
    )?;
    store.db().execute(
        "UPDATE schedules SET last_run_at = ?2, updated_at = ?2 WHERE id = ?1",
        &[schedule.id.as_str().into(), now.into()],
    )?;
    store.record_event(
        schedule.project_id.as_deref(),
        None,
        actor,
        "schedule_triggered",
        &serde_json::json!({
            "schedule_id": schedule.id,
            "run_id": run.id,
            "trigger": "manual",
        }),
        now,
    )?;
    Ok((run, schedule.webhook_url))
}

/// Lists all Runs triggered by `schedule_id`, newest first.
pub fn runs_for_schedule(store: &Store, schedule_id: &str) -> Result<Vec<Run>, WorkError> {
    get_schedule(store, schedule_id)?;
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM runs
         WHERE trigger_id = ?1 AND trigger_kind IN ('cron', 'state_transition', 'event', 'manual')
         ORDER BY created_at DESC, id DESC"
    );
    Ok(store
        .db()
        .query_all(&sql, &[schedule_id.into()], run_from_row)?)
}

/// Fires every enabled cron Schedule due at or before `now` and advances its `next_run_at`.
pub fn tick_cron_schedules(
    store: &Store,
    now: i64,
) -> Result<Vec<(Run, Option<String>)>, WorkError> {
    let sql = format!(
        "SELECT {SCHEDULE_COLUMNS} FROM schedules
         WHERE enabled = 1 AND kind = 'cron' AND next_run_at IS NOT NULL AND next_run_at <= ?1
         ORDER BY next_run_at ASC, id ASC"
    );
    let due = store
        .db()
        .query_all(&sql, &[now.into()], schedule_from_row)?;

    let mut triggered = Vec::with_capacity(due.len());
    for schedule in due {
        let raw_expr = schedule.cron_expr.as_deref().ok_or_else(|| {
            WorkError::Invalid(format!("cron schedule {} has no cron_expr", schedule.id))
        })?;
        let expr = CronExpr::parse(raw_expr).map_err(|error| {
            WorkError::Invalid(format!(
                "schedule {} has invalid cron_expr: {error}",
                schedule.id
            ))
        })?;
        let next_run_at = expr.next_after(now);
        // Advance next_run_at even when no ready issue exists so a workflow schedule cannot spin every tick.
        store.db().execute(
            "UPDATE schedules SET last_run_at = ?2, next_run_at = ?3, updated_at = ?2 WHERE id = ?1",
            &[schedule.id.as_str().into(), now.into(), next_run_at.into()],
        )?;

        if let Some(wf_id) = schedule
            .workflow_id
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            let mut started_wf = None;
            if let Some(pid) = schedule.project_id.as_deref() {
                let status = crate::plan::plan_status(store, pid, now)?;
                for issue in &status.ready {
                    if !has_active_workflow_run(store, wf_id, &issue.id)? {
                        let (wf_run, run) =
                            start_workflow(store, wf_id, &issue.id, "scheduler", now)?;
                        started_wf = Some((wf_run, run, issue.id.clone()));
                        break;
                    }
                }
            }
            if let Some((wf_run, run, issue_id)) = started_wf {
                store.record_event(
                    schedule.project_id.as_deref(),
                    Some(&issue_id),
                    "scheduler",
                    "schedule_triggered",
                    &serde_json::json!({
                        "schedule_id": schedule.id,
                        "workflow_id": wf_id,
                        "workflow_run_id": wf_run.id,
                        "run_id": run.id,
                        "trigger": "cron",
                    }),
                    now,
                )?;
                triggered.push((run, schedule.webhook_url));
                continue;
            }
            if schedule.agent_name.trim().is_empty() {
                continue;
            }
        }

        let run = enqueue_run(
            store,
            &EnqueueRun {
                trigger_kind: "cron",
                trigger_id: Some(&schedule.id),
                project_id: schedule.project_id.as_deref(),
                agent_name: &schedule.agent_name,
                prompt: &schedule.prompt_template,
                ..EnqueueRun::default()
            },
            now,
        )?;
        store.record_event(
            schedule.project_id.as_deref(),
            None,
            "scheduler",
            "schedule_triggered",
            &serde_json::json!({
                "schedule_id": schedule.id,
                "run_id": run.id,
                "trigger": "cron",
            }),
            now,
        )?;
        triggered.push((run, schedule.webhook_url));
    }
    Ok(triggered)
}

/// Evaluates state-transition Schedules and auto-trigger Workflows after an Issue changes state.
pub fn on_issue_state_changed(
    store: &Store,
    issue: &Issue,
    from_state: IssueState,
    to_state: IssueState,
    actor: &str,
    now: i64,
) -> Result<Vec<(Run, Option<String>)>, WorkError> {
    let mut enqueued = Vec::new();

    let sched_sql = format!(
        "SELECT {SCHEDULE_COLUMNS} FROM schedules
         WHERE enabled = 1 AND kind = 'state_transition' AND to_state = ?1
         ORDER BY created_at ASC, id ASC"
    );
    let schedules = store
        .db()
        .query_all(&sched_sql, &[to_state.into()], schedule_from_row)?;

    for schedule in schedules {
        if let Some(required_from) = schedule.from_state
            && required_from != from_state
        {
            continue;
        }
        if let Some(ref required_project) = schedule.project_id
            && issue.project.as_deref() != Some(required_project.as_str())
        {
            continue;
        }
        if let Some(ref required_label) = schedule.label_filter
            && !required_label.is_empty()
            && !issue.labels.iter().any(|label| label == required_label)
        {
            continue;
        }

        if let Some(wf_id) = schedule
            .workflow_id
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            if has_active_workflow_run(store, wf_id, &issue.id)? {
                continue;
            }
            let (wf_run, run) = start_workflow(store, wf_id, &issue.id, actor, now)?;
            store.db().execute(
                "UPDATE schedules SET last_run_at = ?2, updated_at = ?2 WHERE id = ?1",
                &[schedule.id.as_str().into(), now.into()],
            )?;
            store.record_event(
                issue.project.as_deref(),
                Some(&issue.id),
                actor,
                "schedule_triggered",
                &serde_json::json!({
                    "schedule_id": schedule.id,
                    "workflow_id": wf_id,
                    "workflow_run_id": wf_run.id,
                    "run_id": run.id,
                    "trigger": "state_transition",
                    "from_state": from_state,
                    "to_state": to_state,
                }),
                now,
            )?;
            enqueued.push((run, schedule.webhook_url));
            continue;
        }

        // Deduplicate while an earlier run from this schedule for the same Issue is still active.
        let active = store.db().query_row(
            "SELECT COUNT(*) FROM runs
             WHERE trigger_kind = 'state_transition'
               AND trigger_id = ?1
               AND issue_id = ?2
               AND status IN ('queued', 'running')",
            &[schedule.id.as_str().into(), issue.id.as_str().into()],
            |row| row.get_i64(0),
        )?;
        if active > 0 {
            continue;
        }

        let project = issue_project(store, issue);
        let prompt = render_prompt(
            &schedule.prompt_template,
            issue,
            Some(to_state),
            project.as_ref(),
        );
        let run = enqueue_run(
            store,
            &EnqueueRun {
                trigger_kind: "state_transition",
                trigger_id: Some(&schedule.id),
                project_id: issue.project.as_deref(),
                issue_id: Some(&issue.id),
                agent_name: &schedule.agent_name,
                prompt: &prompt,
                ..EnqueueRun::default()
            },
            now,
        )?;
        store.db().execute(
            "UPDATE schedules SET last_run_at = ?2, updated_at = ?2 WHERE id = ?1",
            &[schedule.id.as_str().into(), now.into()],
        )?;
        store.record_event(
            issue.project.as_deref(),
            Some(&issue.id),
            actor,
            "schedule_triggered",
            &serde_json::json!({
                "schedule_id": schedule.id,
                "run_id": run.id,
                "trigger": "state_transition",
                "from_state": from_state,
                "to_state": to_state,
            }),
            now,
        )?;
        enqueued.push((run, schedule.webhook_url));
    }

    let wf_sql = format!(
        "SELECT {WORKFLOW_COLUMNS} FROM workflows
         WHERE enabled = 1 AND trigger_state = ?1
         ORDER BY created_at ASC, id ASC"
    );
    let workflows = store
        .db()
        .query_all(&wf_sql, &[to_state.into()], workflow_from_row)?;

    for workflow in workflows {
        if let Some(ref required_project) = workflow.project_id
            && issue.project.as_deref() != Some(required_project.as_str())
        {
            continue;
        }
        if has_active_workflow_run(store, &workflow.id, &issue.id)? {
            continue;
        }
        let (_wf_run, run) = start_workflow(store, &workflow.id, &issue.id, actor, now)?;
        enqueued.push((run, None));
    }

    Ok(enqueued)
}

/// Evaluates enabled `event` Schedules for `issue_created`, launching a Workflow or enqueuing a Run.
pub fn on_issue_created(
    store: &Store,
    issue: &Issue,
    actor: &str,
    now: i64,
) -> Result<Vec<(Run, Option<String>)>, WorkError> {
    let sql = format!(
        "SELECT {SCHEDULE_COLUMNS} FROM schedules
         WHERE enabled = 1 AND kind = 'event' AND event_kind = 'issue_created'
         ORDER BY created_at ASC, id ASC"
    );
    let schedules = store.db().query_all(&sql, &[], schedule_from_row)?;
    let mut enqueued = Vec::new();

    for schedule in schedules {
        if !matches_project(&schedule, issue.project.as_deref()) {
            continue;
        }
        if !matches_label_filter(&schedule, &issue.labels) {
            continue;
        }
        if let Some(wf_id) = schedule
            .workflow_id
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            if has_active_workflow_run(store, wf_id, &issue.id)? {
                continue;
            }
            let (wf_run, run) = start_workflow(store, wf_id, &issue.id, actor, now)?;
            store.db().execute(
                "UPDATE schedules SET last_run_at = ?2, updated_at = ?2 WHERE id = ?1",
                &[schedule.id.as_str().into(), now.into()],
            )?;
            store.record_event(
                issue.project.as_deref(),
                Some(&issue.id),
                actor,
                "schedule_triggered",
                &serde_json::json!({
                    "schedule_id": schedule.id,
                    "workflow_id": wf_id,
                    "workflow_run_id": wf_run.id,
                    "run_id": run.id,
                    "trigger": "event",
                    "event_kind": TriggerEventKind::IssueCreated,
                }),
                now,
            )?;
            enqueued.push((run, schedule.webhook_url));
            continue;
        }
        if schedule.agent_name.trim().is_empty() {
            continue;
        }
        let project = issue_project(store, issue);
        let prompt = render_prompt(&schedule.prompt_template, issue, None, project.as_ref());
        let run = enqueue_run(
            store,
            &EnqueueRun {
                trigger_kind: "event",
                trigger_id: Some(&schedule.id),
                project_id: issue.project.as_deref(),
                issue_id: Some(&issue.id),
                agent_name: &schedule.agent_name,
                prompt: &prompt,
                ..EnqueueRun::default()
            },
            now,
        )?;
        store.db().execute(
            "UPDATE schedules SET last_run_at = ?2, updated_at = ?2 WHERE id = ?1",
            &[schedule.id.as_str().into(), now.into()],
        )?;
        store.record_event(
            issue.project.as_deref(),
            Some(&issue.id),
            actor,
            "schedule_triggered",
            &serde_json::json!({
                "schedule_id": schedule.id,
                "run_id": run.id,
                "trigger": "event",
                "event_kind": TriggerEventKind::IssueCreated,
            }),
            now,
        )?;
        enqueued.push((run, schedule.webhook_url));
    }

    Ok(enqueued)
}

/// Evaluates enabled `event` Schedules for `plan_approved`, starting Workflows on every ready Issue or enqueuing a project-level Run.
pub fn on_plan_approved(
    store: &Store,
    project_id: &str,
    actor: &str,
    now: i64,
) -> Result<Vec<(Run, Option<String>)>, WorkError> {
    let sql = format!(
        "SELECT {SCHEDULE_COLUMNS} FROM schedules
         WHERE enabled = 1 AND kind = 'event' AND event_kind = 'plan_approved'
         ORDER BY created_at ASC, id ASC"
    );
    let schedules = store.db().query_all(&sql, &[], schedule_from_row)?;
    let mut enqueued = Vec::new();

    for schedule in schedules {
        if !matches_project(&schedule, Some(project_id)) {
            continue;
        }
        if let Some(wf_id) = schedule
            .workflow_id
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            let status = crate::plan::plan_status(store, project_id, now)?;
            let mut started_any = false;
            for issue in &status.ready {
                if has_active_workflow_run(store, wf_id, &issue.id)? {
                    continue;
                }
                let (wf_run, run) = start_workflow(store, wf_id, &issue.id, actor, now)?;
                store.record_event(
                    Some(project_id),
                    Some(&issue.id),
                    actor,
                    "schedule_triggered",
                    &serde_json::json!({
                        "schedule_id": schedule.id,
                        "workflow_id": wf_id,
                        "workflow_run_id": wf_run.id,
                        "run_id": run.id,
                        "trigger": "event",
                        "event_kind": TriggerEventKind::PlanApproved,
                    }),
                    now,
                )?;
                enqueued.push((run, schedule.webhook_url.clone()));
                started_any = true;
            }
            if started_any {
                store.db().execute(
                    "UPDATE schedules SET last_run_at = ?2, updated_at = ?2 WHERE id = ?1",
                    &[schedule.id.as_str().into(), now.into()],
                )?;
            }
            continue;
        }
        if schedule.agent_name.trim().is_empty() {
            continue;
        }
        let run = enqueue_run(
            store,
            &EnqueueRun {
                trigger_kind: "event",
                trigger_id: Some(&schedule.id),
                project_id: Some(project_id),
                agent_name: &schedule.agent_name,
                prompt: &schedule.prompt_template,
                ..EnqueueRun::default()
            },
            now,
        )?;
        store.db().execute(
            "UPDATE schedules SET last_run_at = ?2, updated_at = ?2 WHERE id = ?1",
            &[schedule.id.as_str().into(), now.into()],
        )?;
        store.record_event(
            Some(project_id),
            None,
            actor,
            "schedule_triggered",
            &serde_json::json!({
                "schedule_id": schedule.id,
                "run_id": run.id,
                "trigger": "event",
                "event_kind": TriggerEventKind::PlanApproved,
            }),
            now,
        )?;
        enqueued.push((run, schedule.webhook_url));
    }

    Ok(enqueued)
}

/// Evaluates enabled `event` Schedules for `plan_changes_requested`, starting Workflows on ready Issues or enqueuing a project-level Run.
pub fn on_plan_changes_requested(
    store: &Store,
    project_id: &str,
    actor: &str,
    now: i64,
) -> Result<Vec<(Run, Option<String>)>, WorkError> {
    let sql = format!(
        "SELECT {SCHEDULE_COLUMNS} FROM schedules
         WHERE enabled = 1 AND kind = 'event' AND event_kind = 'plan_changes_requested'
         ORDER BY created_at ASC, id ASC"
    );
    let schedules = store.db().query_all(&sql, &[], schedule_from_row)?;
    let mut enqueued = Vec::new();

    for schedule in schedules {
        if !matches_project(&schedule, Some(project_id)) {
            continue;
        }
        if let Some(wf_id) = schedule
            .workflow_id
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            let status = crate::plan::plan_status(store, project_id, now)?;
            let mut started_any = false;
            for issue in &status.ready {
                if has_active_workflow_run(store, wf_id, &issue.id)? {
                    continue;
                }
                let (wf_run, run) = start_workflow(store, wf_id, &issue.id, actor, now)?;
                store.record_event(
                    Some(project_id),
                    Some(&issue.id),
                    actor,
                    "schedule_triggered",
                    &serde_json::json!({
                        "schedule_id": schedule.id,
                        "workflow_id": wf_id,
                        "workflow_run_id": wf_run.id,
                        "run_id": run.id,
                        "trigger": "event",
                        "event_kind": TriggerEventKind::PlanChangesRequested,
                    }),
                    now,
                )?;
                enqueued.push((run, schedule.webhook_url.clone()));
                started_any = true;
            }
            if started_any {
                store.db().execute(
                    "UPDATE schedules SET last_run_at = ?2, updated_at = ?2 WHERE id = ?1",
                    &[schedule.id.as_str().into(), now.into()],
                )?;
            }
            continue;
        }
        if schedule.agent_name.trim().is_empty() {
            continue;
        }
        let run = enqueue_run(
            store,
            &EnqueueRun {
                trigger_kind: "event",
                trigger_id: Some(&schedule.id),
                project_id: Some(project_id),
                agent_name: &schedule.agent_name,
                prompt: &schedule.prompt_template,
                ..EnqueueRun::default()
            },
            now,
        )?;
        store.db().execute(
            "UPDATE schedules SET last_run_at = ?2, updated_at = ?2 WHERE id = ?1",
            &[schedule.id.as_str().into(), now.into()],
        )?;
        store.record_event(
            Some(project_id),
            None,
            actor,
            "schedule_triggered",
            &serde_json::json!({
                "schedule_id": schedule.id,
                "run_id": run.id,
                "trigger": "event",
                "event_kind": TriggerEventKind::PlanChangesRequested,
            }),
            now,
        )?;
        enqueued.push((run, schedule.webhook_url));
    }

    Ok(enqueued)
}

/// Evaluates enabled `event` Schedules for `comment_created`, guarding against self-loops and matching `mention_filter`.
pub fn on_comment_created(
    store: &Store,
    issue: &Issue,
    comment: &Comment,
    actor: &str,
    now: i64,
) -> Result<Vec<(Run, Option<String>)>, WorkError> {
    let sql = format!(
        "SELECT {SCHEDULE_COLUMNS} FROM schedules
         WHERE enabled = 1 AND kind = 'event' AND event_kind = 'comment_created'
         ORDER BY created_at ASC, id ASC"
    );
    let schedules = store.db().query_all(&sql, &[], schedule_from_row)?;
    let comment_lower = comment.body.to_lowercase();
    let mut enqueued = Vec::new();

    for schedule in schedules {
        if !matches_project(&schedule, issue.project.as_deref()) {
            continue;
        }
        if !matches_label_filter(&schedule, &issue.labels) {
            continue;
        }
        // Skip comments authored by the target agent to prevent self-triggering reply loops.
        if !schedule.agent_name.trim().is_empty() && comment.agent == schedule.agent_name {
            continue;
        }
        if let Some(needle) = schedule
            .mention_filter
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            && !comment_lower.contains(&needle.to_lowercase())
        {
            continue;
        }

        let comment_block = format!("Comment by {}:\n{}", comment.agent, comment.body);

        if let Some(wf_id) = schedule
            .workflow_id
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            if has_active_workflow_run(store, wf_id, &issue.id)? {
                continue;
            }
            let (wf_run, mut run) = start_workflow(store, wf_id, &issue.id, actor, now)?;
            let prompt = if run.prompt.trim().is_empty() {
                comment_block
            } else {
                format!("{}\n\n{comment_block}", run.prompt)
            };
            store.db().execute(
                "UPDATE runs SET prompt = ?2 WHERE id = ?1",
                &[run.id.as_str().into(), prompt.as_str().into()],
            )?;
            run.prompt = prompt;
            store.db().execute(
                "UPDATE schedules SET last_run_at = ?2, updated_at = ?2 WHERE id = ?1",
                &[schedule.id.as_str().into(), now.into()],
            )?;
            store.record_event(
                issue.project.as_deref(),
                Some(&issue.id),
                actor,
                "schedule_triggered",
                &serde_json::json!({
                    "schedule_id": schedule.id,
                    "workflow_id": wf_id,
                    "workflow_run_id": wf_run.id,
                    "run_id": run.id,
                    "comment_id": comment.id,
                    "trigger": "event",
                    "event_kind": TriggerEventKind::CommentCreated,
                }),
                now,
            )?;
            enqueued.push((run, schedule.webhook_url));
            continue;
        }
        if schedule.agent_name.trim().is_empty() {
            continue;
        }
        let project = issue_project(store, issue);
        let base_prompt = render_prompt(&schedule.prompt_template, issue, None, project.as_ref());
        let prompt = if base_prompt.trim().is_empty() {
            comment_block
        } else {
            format!("{base_prompt}\n\n{comment_block}")
        };
        let run = enqueue_run(
            store,
            &EnqueueRun {
                trigger_kind: "event",
                trigger_id: Some(&schedule.id),
                project_id: issue.project.as_deref(),
                issue_id: Some(&issue.id),
                agent_name: &schedule.agent_name,
                prompt: &prompt,
                ..EnqueueRun::default()
            },
            now,
        )?;
        store.db().execute(
            "UPDATE schedules SET last_run_at = ?2, updated_at = ?2 WHERE id = ?1",
            &[schedule.id.as_str().into(), now.into()],
        )?;
        store.record_event(
            issue.project.as_deref(),
            Some(&issue.id),
            actor,
            "schedule_triggered",
            &serde_json::json!({
                "schedule_id": schedule.id,
                "run_id": run.id,
                "comment_id": comment.id,
                "trigger": "event",
                "event_kind": TriggerEventKind::CommentCreated,
            }),
            now,
        )?;
        enqueued.push((run, schedule.webhook_url));
    }

    Ok(enqueued)
}

// -----------------------------------------------------------------------------
// Multi-Agent Workflows
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Workflow {
    pub id: String,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub project_id: Option<String>,
    pub trigger_state: Option<IssueState>,
    pub max_loops: i64,
    pub budget_usd: Option<f64>,
    pub version: i64,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkflowStep {
    pub id: String,
    pub workflow_id: String,
    pub step_key: String,
    pub name: String,
    pub step_kind: StepKind,
    #[serde(default)]
    pub check_kind: Option<BuiltinCheck>,
    #[serde(default)]
    pub sub_workflow_id: Option<String>,
    pub agent_name: String,
    pub prompt_template: String,
    pub enter_state: Option<IssueState>,
    pub is_entry: bool,
    pub pos_x: f64,
    pub pos_y: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkflowEdge {
    pub id: String,
    pub workflow_id: String,
    pub from_step: String,
    pub to_step: Option<String>,
    pub on_outcome: RunOutcome,
    pub set_state: Option<IssueState>,
    pub label: String,
    #[serde(default)]
    pub max_traversals: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkflowDetail {
    pub workflow: Workflow,
    pub steps: Vec<WorkflowStep>,
    pub edges: Vec<WorkflowEdge>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkflowRun {
    pub id: String,
    pub workflow_id: String,
    pub workflow_version: i64,
    pub issue_id: String,
    pub milestone_id: Option<String>,
    pub parent_workflow_run_id: Option<String>,
    pub status: WorkflowRunStatus,
    pub current_step: Option<String>,
    pub loop_count: i64,
    pub total_input_tokens: i64,
    pub total_output_tokens: i64,
    pub total_cache_read_tokens: i64,
    pub total_cost_usd: f64,
    pub started_by: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkflowRunDetail {
    pub workflow_run: WorkflowRun,
    pub steps_runs: Vec<Run>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WorkflowStepInput {
    pub step_key: String,
    pub name: String,
    #[serde(default)]
    pub step_kind: StepKind,
    #[serde(default)]
    pub check_kind: Option<BuiltinCheck>,
    #[serde(default)]
    pub sub_workflow_id: Option<String>,
    #[serde(default)]
    pub agent_name: String,
    #[serde(default)]
    pub prompt_template: String,
    pub enter_state: Option<IssueState>,
    #[serde(default)]
    pub is_entry: bool,
    #[serde(default)]
    pub pos_x: f64,
    #[serde(default)]
    pub pos_y: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WorkflowEdgeInput {
    pub from_step: String,
    pub to_step: Option<String>,
    pub on_outcome: RunOutcome,
    pub set_state: Option<IssueState>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub max_traversals: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WorkflowInput {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub project_id: Option<String>,
    pub trigger_state: Option<IssueState>,
    #[serde(default = "default_max_loops")]
    pub max_loops: i64,
    pub budget_usd: Option<f64>,
    pub steps: Vec<WorkflowStepInput>,
    #[serde(default)]
    pub edges: Vec<WorkflowEdgeInput>,
}

/// Validates and creates a Workflow with its steps and transition edges.
pub fn create_workflow(
    store: &Store,
    input: &WorkflowInput,
    actor: &str,
    now: i64,
) -> Result<WorkflowDetail, WorkError> {
    let entry_index = validate_workflow_input(store, input, None)?;
    let id = new_id("WFL");
    store.db().with_transaction(|tx| {
        tx.execute(
            "INSERT INTO workflows (
                 id, name, description, enabled, project_id, trigger_state,
                 max_loops, budget_usd, created_by, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
            &[
                id.as_str().into(),
                input.name.as_str().into(),
                input.description.as_str().into(),
                input.enabled.into(),
                input.project_id.as_deref().into(),
                input.trigger_state.into(),
                input.max_loops.into(),
                input.budget_usd.into(),
                actor.into(),
                now.into(),
            ],
        )?;
        insert_workflow_graph(tx, &id, input, entry_index)
    })?;
    let detail = get_workflow(store, &id)?;
    record_workflow_revision(store, &detail, &detail.workflow.created_by, now)?;
    Ok(detail)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkflowRevision {
    pub id: String,
    pub workflow_id: String,
    pub version: i64,
    pub snapshot: serde_json::Value,
    pub created_by: String,
    pub created_at: i64,
}

fn record_workflow_revision(
    store: &Store,
    detail: &WorkflowDetail,
    actor: &str,
    now: i64,
) -> Result<(), WorkError> {
    let rev_id = new_id("WVR");
    let snapshot_json = serde_json::to_string(detail)
        .map_err(|err| WorkError::Invalid(format!("failed to serialize workflow revision: {err}")))?;
    store.db().execute(
        "INSERT INTO workflow_revisions (id, workflow_id, version, snapshot_json, created_by, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        &[
            rev_id.as_str().into(),
            detail.workflow.id.as_str().into(),
            detail.workflow.version.into(),
            snapshot_json.as_str().into(),
            actor.into(),
            now.into(),
        ],
    )?;
    Ok(())
}

/// Lists immutable revision snapshots for a workflow, newest version first.
pub fn list_workflow_revisions(
    store: &Store,
    workflow_id: &str,
) -> Result<Vec<WorkflowRevision>, WorkError> {
    let _ = get_workflow(store, workflow_id)?;
    Ok(store.db().query_all(
        "SELECT id, workflow_id, version, snapshot_json, created_by, created_at
         FROM workflow_revisions
         WHERE workflow_id = ?1
         ORDER BY version DESC",
        &[workflow_id.into()],
        |row| {
            let raw = row.get_string(3)?;
            let snapshot = serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
            Ok(WorkflowRevision {
                id: row.get_string(0)?,
                workflow_id: row.get_string(1)?,
                version: row.get_i64(2)?,
                snapshot,
                created_by: row.get_string(4)?,
                created_at: row.get_i64(5)?,
            })
        },
    )?)
}

/// Lists all Workflows with their steps and edges.
pub fn list_workflows(store: &Store) -> Result<Vec<WorkflowDetail>, WorkError> {
    let sql = format!("SELECT {WORKFLOW_COLUMNS} FROM workflows ORDER BY created_at, id");
    let workflows = store.db().query_all(&sql, &[], workflow_from_row)?;
    let mut details = Vec::with_capacity(workflows.len());
    for workflow in workflows {
        let steps = load_workflow_steps(store, &workflow.id)?;
        let edges = load_workflow_edges(store, &workflow.id)?;
        details.push(WorkflowDetail {
            workflow,
            steps,
            edges,
        });
    }
    Ok(details)
}

/// Returns a single Workflow with its steps and edges.
pub fn get_workflow(store: &Store, id: &str) -> Result<WorkflowDetail, WorkError> {
    let sql = format!("SELECT {WORKFLOW_COLUMNS} FROM workflows WHERE id = ?1");
    let workflow = store
        .db()
        .query_opt(&sql, &[id.into()], workflow_from_row)?
        .ok_or_else(|| WorkError::NotFound(id.to_string()))?;
    let steps = load_workflow_steps(store, &workflow.id)?;
    let edges = load_workflow_edges(store, &workflow.id)?;
    Ok(WorkflowDetail {
        workflow,
        steps,
        edges,
    })
}

/// Replaces a Workflow's definition, steps, and edges atomically.
pub fn replace_workflow(
    store: &Store,
    id: &str,
    input: &WorkflowInput,
    now: i64,
) -> Result<WorkflowDetail, WorkError> {
    get_workflow(store, id)?;
    let entry_index = validate_workflow_input(store, input, Some(id))?;
    store.db().with_transaction(|tx| {
        tx.execute(
            "UPDATE workflows SET
                 name = ?2, description = ?3, enabled = ?4, project_id = ?5,
                 trigger_state = ?6, max_loops = ?7, budget_usd = ?8, updated_at = ?9,
                 version = version + 1
             WHERE id = ?1",
            &[
                id.into(),
                input.name.as_str().into(),
                input.description.as_str().into(),
                input.enabled.into(),
                input.project_id.as_deref().into(),
                input.trigger_state.into(),
                input.max_loops.into(),
                input.budget_usd.into(),
                now.into(),
            ],
        )?;
        tx.execute(
            "DELETE FROM workflow_steps WHERE workflow_id = ?1",
            &[id.into()],
        )?;
        tx.execute(
            "DELETE FROM workflow_edges WHERE workflow_id = ?1",
            &[id.into()],
        )?;
        insert_workflow_graph(tx, id, input, entry_index)
    })?;
    let updated = get_workflow(store, id)?;
    record_workflow_revision(store, &updated, &updated.workflow.created_by, now)?;
    Ok(updated)
}

/// Deletes a Workflow and cascades to its steps, edges, and workflow runs.
pub fn delete_workflow(store: &Store, id: &str) -> Result<(), WorkError> {
    let changed = store
        .db()
        .execute("DELETE FROM workflows WHERE id = ?1", &[id.into()])?;
    if changed == 0 {
        return Err(WorkError::NotFound(id.to_string()));
    }
    Ok(())
}

/// Starts a Workflow execution on an Issue, moving the Issue to the entry step's `enter_state` and enqueuing its first Run.
pub fn start_workflow(
    store: &Store,
    workflow_id: &str,
    issue_id: &str,
    actor: &str,
    now: i64,
) -> Result<(WorkflowRun, Run), WorkError> {
    start_workflow_with_parent(store, workflow_id, issue_id, None, actor, now)
}

fn start_workflow_with_parent(
    store: &Store,
    workflow_id: &str,
    issue_id: &str,
    parent_workflow_run_id: Option<&str>,
    actor: &str,
    now: i64,
) -> Result<(WorkflowRun, Run), WorkError> {
    let detail = get_workflow(store, workflow_id)?;
    let mut issue = store.issue(issue_id)?;
    let entry = detail
        .steps
        .iter()
        .find(|step| step.is_entry)
        .or_else(|| detail.steps.first())
        .ok_or_else(|| WorkError::Invalid(format!("workflow {workflow_id} has no steps")))?;
    if entry.step_kind == StepKind::Wait {
        return Err(WorkError::Invalid(format!(
            "workflow {workflow_id} entry step “{}” cannot be a wait step",
            entry.step_key
        )));
    }
    if let Some(parent_id) = parent_workflow_run_id {
        let parent_depth = workflow_run_depth(store, parent_id)?;
        if parent_depth + 1 > MAX_SUB_WORKFLOW_DEPTH {
            return Err(WorkError::Conflict(format!(
                "cannot start sub-workflow {workflow_id}: nesting depth would exceed {MAX_SUB_WORKFLOW_DEPTH}"
            )));
        }
    }

    let wf_run_id = new_id("WFR");
    store.db().execute(
        "INSERT INTO workflow_runs (
             id, workflow_id, workflow_version, issue_id, milestone_id, parent_workflow_run_id, status, current_step, loop_count,
             started_by, started_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'running', ?7, 0, ?8, ?9)",
        &[
            wf_run_id.as_str().into(),
            workflow_id.into(),
            detail.workflow.version.into(),
            issue_id.into(),
            issue.milestone.as_deref().into(),
            parent_workflow_run_id.into(),
            entry.step_key.as_str().into(),
            actor.into(),
            now.into(),
        ],
    )?;

    if let Some(enter_state) = entry.enter_state
        && issue.state != enter_state
    {
        let (updated, _) = store.update_issue(
            issue_id,
            &IssuePatch {
                state: Some(enter_state),
                ..IssuePatch::default()
            },
            now,
        )?;
        issue = updated;
    }

    if entry.step_kind == StepKind::Check {
        store.record_event(
            issue.project.as_deref(),
            Some(issue_id),
            actor,
            "workflow_started",
            &serde_json::json!({
                "workflow_id": workflow_id,
                "workflow_run_id": wf_run_id,
                "parent_workflow_run_id": parent_workflow_run_id,
                "step_key": entry.step_key,
            }),
            now,
        )?;
        let (wf_run, next_run, check_run) =
            execute_check_step(store, &wf_run_id, entry, None, 0, now)?;
        return Ok((wf_run, next_run.unwrap_or(check_run)));
    }

    if entry.step_kind == StepKind::SubWorkflow {
        store.record_event(
            issue.project.as_deref(),
            Some(issue_id),
            actor,
            "workflow_started",
            &serde_json::json!({
                "workflow_id": workflow_id,
                "workflow_run_id": wf_run_id,
                "parent_workflow_run_id": parent_workflow_run_id,
                "step_key": entry.step_key,
            }),
            now,
        )?;
        let (wf_run, next_run, child_run) =
            execute_sub_workflow_step(store, &wf_run_id, entry, None, 0, actor, now)?;
        return Ok((wf_run, next_run.unwrap_or(child_run)));
    }

    let project = issue_project(store, &issue);
    let prompt = render_prompt(&entry.prompt_template, &issue, None, project.as_ref());
    let run = enqueue_run(
        store,
        &EnqueueRun {
            trigger_kind: "workflow",
            trigger_id: Some(workflow_id),
            workflow_run_id: Some(&wf_run_id),
            step_key: Some(&entry.step_key),
            attempt: 1,
            via_edge_id: None,
            project_id: issue.project.as_deref(),
            issue_id: Some(issue_id),
            agent_name: &entry.agent_name,
            prompt: &prompt,
        },
        now,
    )?;

    store.record_event(
        issue.project.as_deref(),
        Some(issue_id),
        actor,
        "workflow_started",
        &serde_json::json!({
            "workflow_id": workflow_id,
            "workflow_run_id": wf_run_id,
            "step_key": entry.step_key,
            "run_id": run.id,
        }),
        now,
    )?;

    Ok((get_workflow_run_row(store, &wf_run_id)?, run))
}

/// Lists Workflow runs newest first, optionally filtered by `milestone_id`.
pub fn list_workflow_runs_by_milestone(
    store: &Store,
    milestone_id: &str,
) -> Result<Vec<WorkflowRun>, WorkError> {
    let sql = format!(
        "SELECT {WORKFLOW_RUN_COLUMNS} FROM workflow_runs WHERE milestone_id = ?1 ORDER BY started_at DESC, id DESC"
    );
    Ok(store
        .db()
        .query_all(&sql, &[milestone_id.into()], workflow_run_from_row)?)
}

/// Lists Workflow runs newest first, optionally filtered by `workflow_id` and/or `issue_id`.
pub fn list_workflow_runs(
    store: &Store,
    workflow_id: Option<&str>,
    issue_id: Option<&str>,
) -> Result<Vec<WorkflowRun>, WorkError> {
    let mut clauses = Vec::new();
    let mut values: Vec<DbVal> = Vec::new();
    if let Some(wf_id) = workflow_id {
        values.push(wf_id.into());
        clauses.push(format!("workflow_id = ?{}", values.len()));
    }
    if let Some(iss_id) = issue_id {
        values.push(iss_id.into());
        clauses.push(format!("issue_id = ?{}", values.len()));
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT {WORKFLOW_RUN_COLUMNS} FROM workflow_runs {where_sql} ORDER BY started_at DESC, id DESC"
    );
    Ok(store.db().query_all(&sql, &values, workflow_run_from_row)?)
}

/// Returns a Workflow run together with every step Run belonging to it, in execution order.
pub fn get_workflow_run(store: &Store, id: &str) -> Result<WorkflowRunDetail, WorkError> {
    let workflow_run = get_workflow_run_row(store, id)?;
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM runs
         WHERE workflow_run_id = ?1
         ORDER BY step_order ASC, created_at ASC, id ASC"
    );
    let steps_runs = store.db().query_all(&sql, &[id.into()], run_from_row)?;
    Ok(WorkflowRunDetail {
        workflow_run,
        steps_runs,
    })
}

/// Resumes a `paused_max_loops` or `paused_budget` Workflow run by re-enqueuing its `current_step`.
pub fn resume_workflow_run(
    store: &Store,
    id: &str,
    actor: &str,
    now: i64,
) -> Result<(WorkflowRun, Run), WorkError> {
    let wf_run = get_workflow_run_row(store, id)?;
    if !matches!(
        wf_run.status,
        WorkflowRunStatus::PausedMaxLoops | WorkflowRunStatus::PausedBudget
    ) {
        return Err(WorkError::Conflict(format!(
            "workflow run {id} is {} and cannot be resumed",
            wf_run.status
        )));
    }
    let next_status = wf_run.status.transition(WorkflowRunStatus::Running)?;
    let detail = get_workflow(store, &wf_run.workflow_id)?;
    let step = wf_run
        .current_step
        .as_deref()
        .and_then(|key| detail.steps.iter().find(|s| s.step_key == key))
        .or_else(|| detail.steps.iter().find(|s| s.is_entry))
        .or_else(|| detail.steps.first())
        .ok_or_else(|| WorkError::Invalid(format!("workflow run {id} has no step to resume")))?;

    let mut issue = store.issue(&wf_run.issue_id)?;
    if let Some(enter_state) = step.enter_state
        && issue.state != enter_state
    {
        let (updated, _) = store.update_issue(
            &issue.id,
            &IssuePatch {
                state: Some(enter_state),
                ..IssuePatch::default()
            },
            now,
        )?;
        issue = updated;
    }

    if step.step_kind == StepKind::Check {
        store.record_event(
            issue.project.as_deref(),
            Some(&issue.id),
            actor,
            "workflow_resumed",
            &serde_json::json!({
                "workflow_id": wf_run.workflow_id,
                "workflow_run_id": id,
                "step_key": step.step_key,
            }),
            now,
        )?;
        let (updated_wf_run, next_run, check_run) =
            execute_check_step(store, id, step, None, wf_run.loop_count, now)?;
        return Ok((updated_wf_run, next_run.unwrap_or(check_run)));
    }

    if step.step_kind == StepKind::SubWorkflow {
        store.record_event(
            issue.project.as_deref(),
            Some(&issue.id),
            actor,
            "workflow_resumed",
            &serde_json::json!({
                "workflow_id": wf_run.workflow_id,
                "workflow_run_id": id,
                "step_key": step.step_key,
            }),
            now,
        )?;
        let (updated_wf_run, next_run, child_run) =
            execute_sub_workflow_step(store, id, step, None, wf_run.loop_count, actor, now)?;
        return Ok((updated_wf_run, next_run.unwrap_or(child_run)));
    }

    let attempt = max_attempt_for_step(store, id, &step.step_key)? + 1;
    let project = issue_project(store, &issue);
    let prompt = render_prompt(&step.prompt_template, &issue, None, project.as_ref());

    store.db().execute(
        "UPDATE workflow_runs
         SET status = ?3, current_step = ?2, finished_at = NULL
         WHERE id = ?1",
        &[id.into(), step.step_key.as_str().into(), next_status.into()],
    )?;

    let run = enqueue_run(
        store,
        &EnqueueRun {
            trigger_kind: "workflow",
            trigger_id: Some(&wf_run.workflow_id),
            workflow_run_id: Some(id),
            step_key: Some(&step.step_key),
            attempt,
            via_edge_id: None,
            project_id: issue.project.as_deref(),
            issue_id: Some(&issue.id),
            agent_name: &step.agent_name,
            prompt: &prompt,
        },
        now,
    )?;

    store.record_event(
        issue.project.as_deref(),
        Some(&issue.id),
        actor,
        "workflow_resumed",
        &serde_json::json!({
            "workflow_id": wf_run.workflow_id,
            "workflow_run_id": id,
            "step_key": step.step_key,
            "run_id": run.id,
        }),
        now,
    )?;

    Ok((get_workflow_run_row(store, id)?, run))
}

/// Cancels an active or paused Workflow run and any queued or running step Runs belonging to it.
pub fn cancel_workflow_run(
    store: &Store,
    id: &str,
    actor: &str,
    now: i64,
) -> Result<WorkflowRun, WorkError> {
    let wf_run = get_workflow_run_row(store, id)?;
    let next_wf_status = wf_run.status.transition(WorkflowRunStatus::Canceled)?;
    store.db().execute(
        "UPDATE workflow_runs SET status = ?3, finished_at = ?2 WHERE id = ?1",
        &[id.into(), now.into(), next_wf_status.into()],
    )?;
    let active_runs = store.db().query_all(
        "SELECT id, status FROM runs
         WHERE workflow_run_id = ?1 AND status IN ('queued', 'running')",
        &[id.into()],
        |row| {
            Ok((
                row.get_string(0)?,
                parse_col(RunStatus::parse(&row.get_string(1)?))?,
            ))
        },
    )?;
    for (run_id, status) in active_runs {
        let canceled = status.transition(RunStatus::Canceled)?;
        store.db().execute(
            "UPDATE runs
             SET status = ?3, claimed_by = NULL, lease_until = NULL, finished_at = ?2
             WHERE id = ?1",
            &[run_id.as_str().into(), now.into(), canceled.into()],
        )?;
    }
    let issue_project = store.issue(&wf_run.issue_id).ok().and_then(|i| i.project);
    store.record_event(
        issue_project.as_deref(),
        Some(&wf_run.issue_id),
        actor,
        "workflow_canceled",
        &serde_json::json!({
            "workflow_id": wf_run.workflow_id,
            "workflow_run_id": id,
        }),
        now,
    )?;
    let canceled_run = get_workflow_run_row(store, id)?;
    propagate_to_parent_workflow(
        store,
        &canceled_run,
        WorkflowRunStatus::Canceled,
        actor,
        now,
    )?;
    Ok(canceled_run)
}

/// Signals a `waiting` Workflow run with an external outcome and optional comment,
/// posting the comment onto the Issue and advancing along the matching edge.
pub fn signal_workflow_run(
    store: &Store,
    id: &str,
    outcome: RunOutcome,
    comment: Option<&str>,
    actor: &str,
    now: i64,
) -> Result<(WorkflowRun, Option<Run>, Option<Comment>), WorkError> {
    let wf_run = get_workflow_run_row(store, id)?;
    if wf_run.status != WorkflowRunStatus::Waiting {
        return Err(WorkError::Conflict(format!(
            "workflow run {id} is {} and cannot be signaled (expected waiting)",
            wf_run.status
        )));
    }
    let current_key = wf_run.current_step.as_deref().ok_or_else(|| {
        WorkError::Conflict(format!("workflow run {id} has no current step to signal"))
    })?;

    let posted_comment = match comment {
        Some(body) if !body.trim().is_empty() => {
            Some(store.comment(&wf_run.issue_id, actor, body, now)?)
        }
        _ => None,
    };

    let project_id = store.issue(&wf_run.issue_id).ok().and_then(|i| i.project);
    store.record_event(
        project_id.as_deref(),
        Some(&wf_run.issue_id),
        actor,
        "workflow_signaled",
        &serde_json::json!({
            "workflow_id": wf_run.workflow_id,
            "workflow_run_id": id,
            "step_key": current_key,
            "outcome": outcome,
            "comment_id": posted_comment.as_ref().map(|c| c.id),
        }),
        now,
    )?;

    let (updated_wf_run, next_run) = route_workflow_edge(
        store,
        id,
        current_key,
        outcome,
        actor,
        posted_comment.as_ref().map(|c| c.body.as_str()),
        now,
    )?;

    Ok((updated_wf_run, next_run, posted_comment))
}

/// Rolls up token/cost totals onto `workflow_runs`, enforces budget cap, and delegates edge routing.
fn advance_workflow(
    store: &Store,
    wf_run_id: &str,
    finished_run: &Run,
    outcome: RunOutcome,
    feedback_comment: Option<&str>,
    now: i64,
) -> Result<(WorkflowRun, Option<Run>), WorkError> {
    store.db().execute(
        "UPDATE workflow_runs
         SET total_input_tokens = total_input_tokens + ?2,
             total_output_tokens = total_output_tokens + ?3,
             total_cache_read_tokens = total_cache_read_tokens + ?4,
             total_cost_usd = total_cost_usd + ?5
         WHERE id = ?1",
        &[
            wf_run_id.into(),
            finished_run.input_tokens.into(),
            finished_run.output_tokens.into(),
            finished_run.cache_read_tokens.into(),
            finished_run.cost_usd.into(),
        ],
    )?;

    let wf_run = get_workflow_run_row(store, wf_run_id)?;
    let detail = get_workflow(store, &wf_run.workflow_id)?;
    let current_key = finished_run
        .step_key
        .as_deref()
        .or(wf_run.current_step.as_deref())
        .unwrap_or("");

    // Budget guard runs right after rolling up usage so a step that pushes cost past the cap pauses the workflow.
    if let Some(cap) = detail.workflow.budget_usd
        && wf_run.total_cost_usd > cap
    {
        let matching_edge = detail
            .edges
            .iter()
            .find(|edge| edge.from_step == current_key && edge.on_outcome == outcome);
        let resume_step =
            matching_edge
                .and_then(|edge| edge.to_step.as_deref())
                .or(if current_key.is_empty() {
                    None
                } else {
                    Some(current_key)
                });
        let paused_status = wf_run.status.transition(WorkflowRunStatus::PausedBudget)?;
        store.db().execute(
            "UPDATE workflow_runs
             SET status = ?3, current_step = ?2
             WHERE id = ?1",
            &[wf_run_id.into(), resume_step.into(), paused_status.into()],
        )?;
        let message = format!(
            "Workflow “{}” paused because total cost (${:.4}) exceeded the budget cap (${:.4}). \
             Review and resume to continue.",
            detail.workflow.name, wf_run.total_cost_usd, cap
        );
        let _ = store.comment(&wf_run.issue_id, "workflow", &message, now);
        store.record_event(
            finished_run.project_id.as_deref(),
            Some(&wf_run.issue_id),
            "workflow",
            "workflow_paused",
            &serde_json::json!({
                "workflow_id": wf_run.workflow_id,
                "workflow_run_id": wf_run_id,
                "reason": "budget",
                "total_cost_usd": wf_run.total_cost_usd,
                "budget_usd": cap,
            }),
            now,
        )?;
        return Ok((get_workflow_run_row(store, wf_run_id)?, None));
    }

    route_workflow_edge(
        store,
        wf_run_id,
        current_key,
        outcome,
        &finished_run.agent_name,
        feedback_comment,
        now,
    )
}

/// Routes a workflow run along the edge matching `(current_key, outcome)`, enforcing `max_traversals` and `max_loops`.
fn route_workflow_edge(
    store: &Store,
    wf_run_id: &str,
    current_key: &str,
    outcome: RunOutcome,
    feedback_author: &str,
    feedback_comment: Option<&str>,
    now: i64,
) -> Result<(WorkflowRun, Option<Run>), WorkError> {
    let wf_run = get_workflow_run_row(store, wf_run_id)?;
    let detail = get_workflow(store, &wf_run.workflow_id)?;
    let matching_edge = detail
        .edges
        .iter()
        .find(|edge| edge.from_step == current_key && edge.on_outcome == outcome);

    let Some(edge) = matching_edge else {
        let project_id = store.issue(&wf_run.issue_id).ok().and_then(|i| i.project);
        let has_outgoing_edges = detail
            .edges
            .iter()
            .any(|edge| edge.from_step == current_key);
        let target_status = if outcome == RunOutcome::Failed || has_outgoing_edges {
            WorkflowRunStatus::Failed
        } else {
            WorkflowRunStatus::Completed
        };
        let terminal_status = wf_run.status.transition(target_status)?;
        store.db().execute(
            "UPDATE workflow_runs SET status = ?2, finished_at = ?3 WHERE id = ?1",
            &[wf_run_id.into(), terminal_status.into(), now.into()],
        )?;
        store.record_event(
            project_id.as_deref(),
            Some(&wf_run.issue_id),
            "workflow",
            if terminal_status == WorkflowRunStatus::Failed {
                "workflow_failed"
            } else {
                "workflow_completed"
            },
            &serde_json::json!({
                "workflow_id": wf_run.workflow_id,
                "workflow_run_id": wf_run_id,
                "outcome": outcome,
                "unmatched_edge": has_outgoing_edges,
            }),
            now,
        )?;
        let finished_wf_run = get_workflow_run_row(store, wf_run_id)?;
        propagate_to_parent_workflow(store, &finished_wf_run, terminal_status, "workflow", now)?;
        return Ok((finished_wf_run, None));
    };

    let mut issue = store.issue(&wf_run.issue_id)?;

    if let Some(limit) = edge.max_traversals {
        let used = store.db().query_row(
            "SELECT COUNT(*) FROM runs WHERE workflow_run_id = ?1 AND via_edge_id = ?2",
            &[wf_run_id.into(), edge.id.as_str().into()],
            |row| row.get_i64(0),
        )?;
        if used >= limit {
            let target = edge.to_step.as_deref().unwrap_or(current_key);
            let resume_step = edge.to_step.clone().or(Some(current_key.to_string()));
            let paused_status = wf_run
                .status
                .transition(WorkflowRunStatus::PausedMaxLoops)?;
            store.db().execute(
                "UPDATE workflow_runs
                 SET status = ?3, current_step = ?2
                 WHERE id = ?1",
                &[
                    wf_run_id.into(),
                    resume_step.as_deref().into(),
                    paused_status.into(),
                ],
            )?;
            let message = format!(
                "Workflow “{}” paused because edge {} --({})--> {} reached its traversal limit ({}/{}). \
                 Please review and resume when ready.",
                detail.workflow.name, current_key, outcome, target, used, limit
            );
            let _ = store.comment(&wf_run.issue_id, "workflow", &message, now);
            store.record_event(
                issue.project.as_deref(),
                Some(&issue.id),
                "workflow",
                "workflow_paused",
                &serde_json::json!({
                    "workflow_id": wf_run.workflow_id,
                    "workflow_run_id": wf_run_id,
                    "reason": "edge_limit",
                    "edge_id": edge.id,
                    "from_step": current_key,
                    "to_step": edge.to_step,
                    "on_outcome": outcome,
                    "traversals": used,
                    "max_traversals": limit,
                }),
                now,
            )?;
            return Ok((get_workflow_run_row(store, wf_run_id)?, None));
        }
    }

    let Some(ref next_key) = edge.to_step else {
        if let Some(target_state) = edge.set_state
            && issue.state != target_state
        {
            store.update_issue(
                &issue.id,
                &IssuePatch {
                    state: Some(target_state),
                    ..IssuePatch::default()
                },
                now,
            )?;
        }
        let completed_status = wf_run.status.transition(WorkflowRunStatus::Completed)?;
        store.db().execute(
            "UPDATE workflow_runs SET status = ?3, current_step = NULL, finished_at = ?2 WHERE id = ?1",
            &[wf_run_id.into(), now.into(), completed_status.into()],
        )?;
        store.record_event(
            issue.project.as_deref(),
            Some(&issue.id),
            "workflow",
            "workflow_completed",
            &serde_json::json!({
                "workflow_id": wf_run.workflow_id,
                "workflow_run_id": wf_run_id,
                "outcome": outcome,
            }),
            now,
        )?;
        let finished_wf_run = get_workflow_run_row(store, wf_run_id)?;
        propagate_to_parent_workflow(store, &finished_wf_run, completed_status, "workflow", now)?;
        return Ok((finished_wf_run, None));
    };

    let next_step = detail
        .steps
        .iter()
        .find(|step| step.step_key == *next_key)
        .ok_or_else(|| {
            WorkError::Invalid(format!(
                "workflow {} edge references missing step {next_key}",
                wf_run.workflow_id
            ))
        })?;

    // Count a loop-back only when returning to an already-visited step at or before the current step in first-run
    // order, so advancing forward on a subsequent pass (e.g. implement -> review) does not double-count the loop.
    let mut new_loop_count = wf_run.loop_count;
    if is_loop_back(store, wf_run_id, current_key, next_key)? {
        new_loop_count += 1;
        if new_loop_count > detail.workflow.max_loops {
            let paused_status = wf_run
                .status
                .transition(WorkflowRunStatus::PausedMaxLoops)?;
            store.db().execute(
                "UPDATE workflow_runs
                 SET status = ?4, current_step = ?2, loop_count = ?3
                 WHERE id = ?1",
                &[
                    wf_run_id.into(),
                    next_key.as_str().into(),
                    new_loop_count.into(),
                    paused_status.into(),
                ],
            )?;
            let message = format!(
                "Workflow “{}” paused before repeating step “{}” because max_loops ({}) was exceeded. \
                 Please review and resume when ready.",
                detail.workflow.name, next_key, detail.workflow.max_loops
            );
            let _ = store.comment(&wf_run.issue_id, "workflow", &message, now);
            store.record_event(
                issue.project.as_deref(),
                Some(&issue.id),
                "workflow",
                "workflow_paused",
                &serde_json::json!({
                    "workflow_id": wf_run.workflow_id,
                    "workflow_run_id": wf_run_id,
                    "reason": "max_loops",
                    "loop_count": new_loop_count,
                    "max_loops": detail.workflow.max_loops,
                    "next_step": next_key,
                }),
                now,
            )?;
            return Ok((get_workflow_run_row(store, wf_run_id)?, None));
        }
    }

    let target_state = next_step.enter_state.or(edge.set_state);
    if let Some(state) = target_state
        && issue.state != state
    {
        let (updated, _) = store.update_issue(
            &issue.id,
            &IssuePatch {
                state: Some(state),
                ..IssuePatch::default()
            },
            now,
        )?;
        issue = updated;
    }

    // Wait steps park the workflow at zero cost without enqueueing a Run until signaled externally.
    if next_step.step_kind == StepKind::Wait {
        let waiting_status = wf_run.status.transition(WorkflowRunStatus::Waiting)?;
        store.db().execute(
            "UPDATE workflow_runs SET status = ?2, current_step = ?3, loop_count = ?4, finished_at = NULL WHERE id = ?1",
            &[
                wf_run_id.into(),
                waiting_status.into(),
                next_key.as_str().into(),
                new_loop_count.into(),
            ],
        )?;
        store.record_event(
            issue.project.as_deref(),
            Some(&issue.id),
            "workflow",
            "workflow_waiting",
            &serde_json::json!({
                "workflow_id": wf_run.workflow_id,
                "workflow_run_id": wf_run_id,
                "step_key": next_key,
                "from_step": current_key,
                "via_edge_id": edge.id,
                "outcome": outcome,
            }),
            now,
        )?;
        return Ok((get_workflow_run_row(store, wf_run_id)?, None));
    }

    // Check steps run deterministically at zero cost and immediately route or park at Waiting.
    if next_step.step_kind == StepKind::Check {
        let (final_wf_run, next_run, _check_run) = execute_check_step(
            store,
            wf_run_id,
            next_step,
            Some(&edge.id),
            new_loop_count,
            now,
        )?;
        return Ok((final_wf_run, next_run));
    }

    // Sub-workflow steps park the parent at Waiting, launch the child workflow on the same Issue,
    // and propagate completion (or failure) back automatically when the child finishes.
    if next_step.step_kind == StepKind::SubWorkflow {
        let (final_wf_run, next_run, _child_run) = execute_sub_workflow_step(
            store,
            wf_run_id,
            next_step,
            Some(&edge.id),
            new_loop_count,
            feedback_author,
            now,
        )?;
        return Ok((final_wf_run, next_run));
    }

    let running_status = wf_run.status.transition(WorkflowRunStatus::Running)?;
    store.db().execute(
        "UPDATE workflow_runs SET status = ?4, current_step = ?2, loop_count = ?3, finished_at = NULL WHERE id = ?1",
        &[
            wf_run_id.into(),
            next_key.as_str().into(),
            new_loop_count.into(),
            running_status.into(),
        ],
    )?;

    let project = issue_project(store, &issue);
    let mut prompt = render_prompt(&next_step.prompt_template, &issue, None, project.as_ref());
    if let Some(feedback) = feedback_comment.filter(|text| !text.trim().is_empty()) {
        prompt.push_str(&format!(
            "\n\nFeedback from previous step ({feedback_author}):\n{feedback}"
        ));
    }

    let next_attempt = max_attempt_for_step(store, wf_run_id, next_key)? + 1;
    let next_run = enqueue_run(
        store,
        &EnqueueRun {
            trigger_kind: "workflow",
            trigger_id: Some(&wf_run.workflow_id),
            workflow_run_id: Some(wf_run_id),
            step_key: Some(next_key),
            attempt: next_attempt,
            via_edge_id: Some(&edge.id),
            project_id: issue.project.as_deref(),
            issue_id: Some(&issue.id),
            agent_name: &next_step.agent_name,
            prompt: &prompt,
        },
        now,
    )?;

    Ok((get_workflow_run_row(store, wf_run_id)?, Some(next_run)))
}

// -----------------------------------------------------------------------------
// Validation & Row Helpers
// -----------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn validate_schedule_fields(
    store: &Store,
    name: &str,
    enabled: bool,
    kind: ScheduleKind,
    cron_expr: Option<&str>,
    to_state: Option<IssueState>,
    project_id: Option<&str>,
    agent_name: &str,
    workflow_id: Option<&str>,
    event_kind: Option<TriggerEventKind>,
    now: i64,
) -> Result<Option<i64>, WorkError> {
    if name.trim().is_empty() {
        return Err(WorkError::Invalid(
            "schedule name must not be empty".to_string(),
        ));
    }
    let has_workflow = workflow_id.is_some_and(|value| !value.trim().is_empty());
    if let Some(wf_id) = workflow_id.filter(|value| !value.trim().is_empty()) {
        get_workflow(store, wf_id)?;
    }
    if !has_workflow && agent_name.trim().is_empty() {
        return Err(WorkError::Invalid(
            "schedule requires either workflow_id or agent_name".to_string(),
        ));
    }
    if let Some(pid) = project_id {
        store.project(pid)?;
    }

    match kind {
        ScheduleKind::Cron => {
            let raw = cron_expr
                .filter(|expr| !expr.trim().is_empty())
                .ok_or_else(|| {
                    WorkError::Invalid("cron schedule requires cron_expr".to_string())
                })?;
            let parsed = CronExpr::parse(raw)
                .map_err(|error| WorkError::Invalid(format!("invalid cron_expr: {error}")))?;
            if enabled {
                let next = parsed.next_after(now).ok_or_else(|| {
                    WorkError::Invalid(format!(
                        "cron expression “{raw}” has no upcoming occurrence within 4 years"
                    ))
                })?;
                Ok(Some(next))
            } else {
                Ok(None)
            }
        }
        ScheduleKind::StateTransition => {
            if to_state.is_none() {
                return Err(WorkError::Invalid(
                    "state_transition schedule requires to_state".to_string(),
                ));
            }
            Ok(None)
        }
        ScheduleKind::Event => {
            if event_kind.is_none() {
                return Err(WorkError::Invalid(
                    "event schedule requires event_kind".to_string(),
                ));
            }
            Ok(None)
        }
    }
}

pub(crate) fn has_active_workflow_run(
    store: &Store,
    workflow_id: &str,
    issue_id: &str,
) -> Result<bool, WorkError> {
    let active = store.db().query_row(
        "SELECT COUNT(*) FROM workflow_runs
         WHERE workflow_id = ?1
           AND issue_id = ?2
           AND status IN ('running', 'waiting', 'paused_max_loops', 'paused_budget')",
        &[workflow_id.into(), issue_id.into()],
        |row| row.get_i64(0),
    )?;
    Ok(active > 0)
}

fn matches_project(schedule: &Schedule, project_id: Option<&str>) -> bool {
    match schedule.project_id.as_deref() {
        Some(required) => project_id == Some(required),
        None => true,
    }
}

fn matches_label_filter(schedule: &Schedule, labels: &[String]) -> bool {
    match schedule
        .label_filter
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(required) => labels
            .iter()
            .any(|label| label.eq_ignore_ascii_case(required)),
        None => true,
    }
}

fn validate_workflow_input(
    store: &Store,
    input: &WorkflowInput,
    self_workflow_id: Option<&str>,
) -> Result<usize, WorkError> {
    if input.name.trim().is_empty() {
        return Err(WorkError::Invalid(
            "workflow name must not be empty".to_string(),
        ));
    }
    if input.max_loops < 0 {
        return Err(WorkError::Invalid(
            "workflow max_loops must be non-negative".to_string(),
        ));
    }
    if let Some(cap) = input.budget_usd
        && (!cap.is_finite() || cap < 0.0)
    {
        return Err(WorkError::Invalid(
            "workflow budget_usd must be a finite non-negative number".to_string(),
        ));
    }
    if let Some(ref pid) = input.project_id {
        store.project(pid)?;
    }
    if input.steps.is_empty() {
        return Err(WorkError::Invalid(
            "workflow must contain at least one step".to_string(),
        ));
    }

    let mut keys = HashSet::with_capacity(input.steps.len());
    let mut entry_indices = Vec::new();
    for (idx, step) in input.steps.iter().enumerate() {
        if step.step_key.trim().is_empty() {
            return Err(WorkError::Invalid(
                "workflow step_key must not be empty".to_string(),
            ));
        }
        if !keys.insert(step.step_key.as_str()) {
            return Err(WorkError::Invalid(format!(
                "duplicate workflow step_key “{}”",
                step.step_key
            )));
        }
        if step.name.trim().is_empty() {
            return Err(WorkError::Invalid(format!(
                "workflow step “{}” name must not be empty",
                step.step_key
            )));
        }
        if step.step_kind == StepKind::Agent && step.agent_name.trim().is_empty() {
            return Err(WorkError::Invalid(format!(
                "workflow step “{}” agent_name must not be empty",
                step.step_key
            )));
        }
        if step.step_kind == StepKind::Check && step.check_kind.is_none() {
            return Err(WorkError::Invalid(format!(
                "workflow step “{}” check_kind is required for check steps",
                step.step_key
            )));
        }
        if step.step_kind == StepKind::SubWorkflow {
            let target_id = step
                .sub_workflow_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    WorkError::Invalid(format!(
                        "workflow step “{}” sub_workflow_id is required for sub_workflow steps",
                        step.step_key
                    ))
                })?;
            if self_workflow_id == Some(target_id) {
                return Err(WorkError::Invalid(format!(
                    "workflow step “{}” cannot invoke itself as a sub-workflow",
                    step.step_key
                )));
            }
            get_workflow(store, target_id)?;
        }
        if step.is_entry {
            entry_indices.push(idx);
        }
    }

    if entry_indices.len() > 1 {
        return Err(WorkError::Invalid(
            "workflow must have at most one entry step".to_string(),
        ));
    }
    let entry_index = entry_indices.first().copied().unwrap_or(0);

    for edge in &input.edges {
        if !keys.contains(edge.from_step.as_str()) {
            return Err(WorkError::Invalid(format!(
                "workflow edge from_step “{}” does not exist",
                edge.from_step
            )));
        }
        if let Some(ref to_step) = edge.to_step
            && !keys.contains(to_step.as_str())
        {
            return Err(WorkError::Invalid(format!(
                "workflow edge to_step “{}” does not exist",
                to_step
            )));
        }
        if let Some(limit) = edge.max_traversals
            && limit < 1
        {
            return Err(WorkError::Invalid(
                "edge max_traversals must be at least 1".into(),
            ));
        }
    }

    Ok(entry_index)
}

fn insert_workflow_graph(
    tx: &Db,
    workflow_id: &str,
    input: &WorkflowInput,
    entry_index: usize,
) -> Result<(), WorkError> {
    for (idx, step) in input.steps.iter().enumerate() {
        let step_id = new_id("WFS");
        let sub_wf_id = if step.step_kind == StepKind::SubWorkflow {
            step.sub_workflow_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        } else {
            None
        };
        tx.execute(
            "INSERT INTO workflow_steps (
                 id, workflow_id, step_key, name, step_kind, check_kind, sub_workflow_id, agent_name,
                 prompt_template, enter_state, is_entry, pos_x, pos_y
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            &[
                step_id.as_str().into(),
                workflow_id.into(),
                step.step_key.as_str().into(),
                step.name.as_str().into(),
                step.step_kind.into(),
                step.check_kind.into(),
                sub_wf_id.into(),
                step.agent_name.as_str().into(),
                step.prompt_template.as_str().into(),
                step.enter_state.into(),
                (idx == entry_index).into(),
                step.pos_x.into(),
                step.pos_y.into(),
            ],
        )?;
    }
    for edge in &input.edges {
        let edge_id = new_id("WFE");
        tx.execute(
            "INSERT INTO workflow_edges (
                 id, workflow_id, from_step, to_step, on_outcome, set_state, label, max_traversals
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            &[
                edge_id.as_str().into(),
                workflow_id.into(),
                edge.from_step.as_str().into(),
                edge.to_step.as_deref().into(),
                edge.on_outcome.into(),
                edge.set_state.into(),
                edge.label.as_str().into(),
                edge.max_traversals.into(),
            ],
        )?;
    }
    Ok(())
}

fn load_workflow_steps(store: &Store, workflow_id: &str) -> Result<Vec<WorkflowStep>, WorkError> {
    let sql = format!(
        "SELECT {WORKFLOW_STEP_COLUMNS} FROM workflow_steps
         WHERE workflow_id = ?1
         ORDER BY pos_x ASC, pos_y ASC, step_key ASC"
    );
    Ok(store
        .db()
        .query_all(&sql, &[workflow_id.into()], workflow_step_from_row)?)
}

fn load_workflow_edges(store: &Store, workflow_id: &str) -> Result<Vec<WorkflowEdge>, WorkError> {
    let sql = format!(
        "SELECT {WORKFLOW_EDGE_COLUMNS} FROM workflow_edges
         WHERE workflow_id = ?1
         ORDER BY from_step ASC, on_outcome ASC, id ASC"
    );
    Ok(store
        .db()
        .query_all(&sql, &[workflow_id.into()], workflow_edge_from_row)?)
}

fn get_workflow_run_row(store: &Store, id: &str) -> Result<WorkflowRun, WorkError> {
    let sql = format!("SELECT {WORKFLOW_RUN_COLUMNS} FROM workflow_runs WHERE id = ?1");
    store
        .db()
        .query_opt(&sql, &[id.into()], workflow_run_from_row)?
        .ok_or_else(|| WorkError::NotFound(id.to_string()))
}

fn max_attempt_for_step(
    store: &Store,
    workflow_run_id: &str,
    step_key: &str,
) -> Result<i64, WorkError> {
    let max = store.db().query_row(
        "SELECT MAX(attempt) FROM runs WHERE workflow_run_id = ?1 AND step_key = ?2",
        &[workflow_run_id.into(), step_key.into()],
        |row| row.get_opt_i64(0),
    )?;
    Ok(max.unwrap_or(0))
}

fn first_seq_for_step(
    store: &Store,
    workflow_run_id: &str,
    step_key: &str,
) -> Result<Option<i64>, WorkError> {
    Ok(store.db().query_row(
        "SELECT MIN(step_order) FROM runs WHERE workflow_run_id = ?1 AND step_key = ?2",
        &[workflow_run_id.into(), step_key.into()],
        |row| row.get_opt_i64(0),
    )?)
}

fn is_loop_back(
    store: &Store,
    workflow_run_id: &str,
    from_key: &str,
    to_key: &str,
) -> Result<bool, WorkError> {
    let Some(to_first) = first_seq_for_step(store, workflow_run_id, to_key)? else {
        return Ok(false);
    };
    let Some(from_first) = first_seq_for_step(store, workflow_run_id, from_key)? else {
        // Leaving a wait step (which enqueues no Run) back to a step that already ran is a loop-back.
        return Ok(true);
    };
    Ok(to_first <= from_first)
}

fn issue_project(store: &Store, issue: &Issue) -> Option<Project> {
    issue
        .project
        .as_deref()
        .and_then(|id| store.project(id).ok())
}

pub(crate) fn render_prompt(
    template: &str,
    issue: &Issue,
    state_override: Option<IssueState>,
    project: Option<&Project>,
) -> String {
    let state = state_override.unwrap_or(issue.state);
    let project_repo = project.and_then(|p| p.repo.as_deref()).unwrap_or("");
    let project_default_branch = project.map(|p| p.default_branch.as_str()).unwrap_or("");
    let project_name = project.map(|p| p.name.as_str()).unwrap_or("");
    template
        .replace("{{issue.id}}", &issue.id)
        .replace("{{issue.title}}", &issue.title)
        .replace("{{issue.state}}", state.as_str())
        .replace("{{issue.body}}", &issue.body)
        .replace("{{issue.project}}", issue.project.as_deref().unwrap_or(""))
        .replace("{{project.repo}}", project_repo)
        .replace("{{project.default_branch}}", project_default_branch)
        .replace("{{project.name}}", project_name)
}

fn new_id(prefix: &str) -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}-{}", &raw[..8])
}

/// Distinguishes a missing JSON field (`None`) from an explicit `null` (`Some(None)`) and a value (`Some(Some(v))`).
fn double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn run_from_row(row: &DbRow) -> Result<Run, DbError> {
    Ok(Run {
        id: row.get_string(0)?,
        trigger_kind: row.get_string(1)?,
        trigger_id: row.get_opt_string(2)?,
        workflow_run_id: row.get_opt_string(3)?,
        step_key: row.get_opt_string(4)?,
        attempt: row.get_i64(5)?,
        via_edge_id: row.get_opt_string(6)?,
        project_id: row.get_opt_string(7)?,
        issue_id: row.get_opt_string(8)?,
        agent_name: row.get_string(9)?,
        prompt: row.get_string(10)?,
        status: parse_col(RunStatus::parse(&row.get_string(11)?))?,
        outcome: parse_opt_col(row.get_opt_string(12)?, RunOutcome::parse)?,
        claimed_by: row.get_opt_string(13)?,
        lease_until: row.get_opt_i64(14)?,
        model: row.get_opt_string(15)?,
        input_tokens: row.get_i64(16)?,
        output_tokens: row.get_i64(17)?,
        cache_read_tokens: row.get_i64(18)?,
        cost_usd: row.get_f64(19)?,
        comment_id: row.get_opt_i64(20)?,
        error: row.get_opt_string(21)?,
        created_at: row.get_i64(22)?,
        started_at: row.get_opt_i64(23)?,
        finished_at: row.get_opt_i64(24)?,
        milestone_id: row.get_opt_string(25)?,
    })
}

fn schedule_from_row(row: &DbRow) -> Result<Schedule, DbError> {
    Ok(Schedule {
        id: row.get_string(0)?,
        name: row.get_string(1)?,
        enabled: row.get_bool(2)?,
        kind: parse_col(ScheduleKind::parse(&row.get_string(3)?))?,
        cron_expr: row.get_opt_string(4)?,
        from_state: parse_opt_col(row.get_opt_string(5)?, IssueState::parse)?,
        to_state: parse_opt_col(row.get_opt_string(6)?, IssueState::parse)?,
        label_filter: row.get_opt_string(7)?,
        project_id: row.get_opt_string(8)?,
        agent_name: row.get_string(9)?,
        prompt_template: row.get_string(10)?,
        webhook_url: row.get_opt_string(11)?,
        workflow_id: row.get_opt_string(12)?,
        event_kind: parse_opt_col(row.get_opt_string(13)?, TriggerEventKind::parse)?,
        mention_filter: row.get_opt_string(14)?,
        last_run_at: row.get_opt_i64(15)?,
        next_run_at: row.get_opt_i64(16)?,
        created_by: row.get_string(17)?,
        created_at: row.get_i64(18)?,
        updated_at: row.get_i64(19)?,
    })
}

fn workflow_from_row(row: &DbRow) -> Result<Workflow, DbError> {
    Ok(Workflow {
        id: row.get_string(0)?,
        name: row.get_string(1)?,
        description: row.get_string(2)?,
        enabled: row.get_bool(3)?,
        project_id: row.get_opt_string(4)?,
        trigger_state: parse_opt_col(row.get_opt_string(5)?, IssueState::parse)?,
        max_loops: row.get_i64(6)?,
        budget_usd: row.get_opt_f64(7)?,
        created_by: row.get_string(8)?,
        created_at: row.get_i64(9)?,
        updated_at: row.get_i64(10)?,
        version: row.get_i64(11)?,
    })
}

fn execute_check_step(
    store: &Store,
    wf_run_id: &str,
    step: &WorkflowStep,
    via_edge_id: Option<&str>,
    new_loop_count: i64,
    now: i64,
) -> Result<(WorkflowRun, Option<Run>, Run), WorkError> {
    let wf_run = get_workflow_run_row(store, wf_run_id)?;
    let issue = store.issue(&wf_run.issue_id)?;
    let check_kind = step.check_kind.ok_or_else(|| {
        WorkError::Invalid(format!(
            "workflow step “{}” is a check step without check_kind",
            step.step_key
        ))
    })?;
    let actor = "builtin-check";
    let result = checks::run_builtin_check(store, check_kind, &issue, actor, now)?;
    let (outcome, comment_body, is_pending) = match result {
        CheckResult::Outcome { outcome, comment } => (Some(outcome), comment, false),
        CheckResult::Pending { comment } => (None, comment, true),
    };

    let posted_comment = if !comment_body.trim().is_empty() {
        Some(store.comment(&issue.id, actor, &comment_body, now)?)
    } else {
        None
    };
    let comment_id = posted_comment.as_ref().map(|c| c.id);

    let attempt = max_attempt_for_step(store, wf_run_id, &step.step_key)? + 1;
    let step_order = store.db().query_row(
        "SELECT COALESCE(MAX(step_order), 0) + 1 FROM runs WHERE workflow_run_id = ?1",
        &[wf_run_id.into()],
        |row| row.get_i64(0),
    )?;
    let run_id = new_id("RUN");
    store.db().execute(
        "INSERT INTO runs (
             id, trigger_kind, trigger_id, workflow_run_id, step_key, attempt, step_order,
             via_edge_id, project_id, issue_id, agent_name, prompt, status, outcome,
             cost_usd, comment_id, created_at, started_at, finished_at
         ) VALUES (?1, 'builtin_check', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0.0, ?14, ?15, ?15, ?15)",
        &[
            run_id.as_str().into(),
            wf_run.workflow_id.as_str().into(),
            wf_run_id.into(),
            step.step_key.as_str().into(),
            attempt.into(),
            step_order.into(),
            via_edge_id.into(),
            issue.project.as_deref().into(),
            issue.id.as_str().into(),
            actor.into(),
            check_kind.as_str().into(),
            RunStatus::Completed.into(),
            outcome.into(),
            comment_id.into(),
            now.into(),
        ],
    )?;
    let check_run = get_run(store, &run_id)?;

    store.record_event(
        issue.project.as_deref(),
        Some(&issue.id),
        actor,
        "run_finished",
        &serde_json::json!({
            "run_id": check_run.id,
            "trigger_kind": "builtin_check",
            "check_kind": check_kind,
            "status": check_run.status,
            "outcome": check_run.outcome,
            "workflow_run_id": check_run.workflow_run_id,
            "step_key": check_run.step_key,
            "cost_usd": 0.0,
        }),
        now,
    )?;

    if is_pending {
        let waiting_status = wf_run.status.transition(WorkflowRunStatus::Waiting)?;
        store.db().execute(
            "UPDATE workflow_runs SET status = ?2, current_step = ?3, loop_count = ?4, finished_at = NULL WHERE id = ?1",
            &[
                wf_run_id.into(),
                waiting_status.into(),
                step.step_key.as_str().into(),
                new_loop_count.into(),
            ],
        )?;
        store.record_event(
            issue.project.as_deref(),
            Some(&issue.id),
            "workflow",
            "workflow_waiting",
            &serde_json::json!({
                "workflow_id": wf_run.workflow_id,
                "workflow_run_id": wf_run_id,
                "step_key": step.step_key,
                "via_edge_id": via_edge_id,
                "check_kind": check_kind,
            }),
            now,
        )?;
        return Ok((get_workflow_run_row(store, wf_run_id)?, None, check_run));
    }

    let running_status = wf_run.status.transition(WorkflowRunStatus::Running)?;
    store.db().execute(
        "UPDATE workflow_runs SET status = ?2, current_step = ?3, loop_count = ?4, finished_at = NULL WHERE id = ?1",
        &[
            wf_run_id.into(),
            running_status.into(),
            step.step_key.as_str().into(),
            new_loop_count.into(),
        ],
    )?;

    let (final_wf_run, next_run) = route_workflow_edge(
        store,
        wf_run_id,
        &step.step_key,
        outcome.expect("non-pending check has outcome"),
        actor,
        Some(&comment_body),
        now,
    )?;
    Ok((final_wf_run, next_run, check_run))
}

fn workflow_run_depth(store: &Store, wf_run_id: &str) -> Result<usize, WorkError> {
    let mut depth = 0usize;
    let mut current = Some(wf_run_id.to_string());
    let mut seen = HashSet::new();
    while let Some(id) = current {
        if !seen.insert(id.clone()) {
            return Err(WorkError::Conflict(format!(
                "sub-workflow cycle detected at workflow run {id}"
            )));
        }
        let parent: Option<String> = store
            .db()
            .query_opt(
                "SELECT parent_workflow_run_id FROM workflow_runs WHERE id = ?1",
                &[id.as_str().into()],
                |row| row.get_opt_string(0),
            )?
            .flatten();
        if parent.is_some() {
            depth += 1;
            if depth > MAX_SUB_WORKFLOW_DEPTH {
                return Err(WorkError::Conflict(format!(
                    "sub-workflow nesting depth exceeds maximum of {MAX_SUB_WORKFLOW_DEPTH}"
                )));
            }
        }
        current = parent;
    }
    Ok(depth)
}

fn execute_sub_workflow_step(
    store: &Store,
    wf_run_id: &str,
    step: &WorkflowStep,
    via_edge_id: Option<&str>,
    new_loop_count: i64,
    actor: &str,
    now: i64,
) -> Result<(WorkflowRun, Option<Run>, Run), WorkError> {
    let wf_run = get_workflow_run_row(store, wf_run_id)?;
    let issue = store.issue(&wf_run.issue_id)?;
    let sub_wf_id = step
        .sub_workflow_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            WorkError::Invalid(format!(
                "workflow step “{}” is a sub_workflow step without sub_workflow_id",
                step.step_key
            ))
        })?;

    // Check target existence and nesting depth before parking the parent run at Waiting.
    get_workflow(store, sub_wf_id)?;
    let parent_depth = workflow_run_depth(store, wf_run_id)?;
    if parent_depth + 1 > MAX_SUB_WORKFLOW_DEPTH {
        return Err(WorkError::Conflict(format!(
            "cannot start sub-workflow {sub_wf_id}: nesting depth would exceed {MAX_SUB_WORKFLOW_DEPTH}"
        )));
    }

    let waiting_status = wf_run.status.transition(WorkflowRunStatus::Waiting)?;
    store.db().execute(
        "UPDATE workflow_runs SET status = ?2, current_step = ?3, loop_count = ?4, finished_at = NULL WHERE id = ?1",
        &[
            wf_run_id.into(),
            waiting_status.into(),
            step.step_key.as_str().into(),
            new_loop_count.into(),
        ],
    )?;
    store.record_event(
        issue.project.as_deref(),
        Some(&issue.id),
        "workflow",
        "workflow_waiting",
        &serde_json::json!({
            "workflow_id": wf_run.workflow_id,
            "workflow_run_id": wf_run_id,
            "step_key": step.step_key,
            "via_edge_id": via_edge_id,
            "sub_workflow_id": sub_wf_id,
        }),
        now,
    )?;

    let (child_wf_run, child_run) =
        start_workflow_with_parent(store, sub_wf_id, &issue.id, Some(wf_run_id), actor, now)?;

    store.record_event(
        issue.project.as_deref(),
        Some(&issue.id),
        actor,
        "sub_workflow_started",
        &serde_json::json!({
            "parent_workflow_run_id": wf_run_id,
            "child_workflow_run_id": child_wf_run.id,
            "child_workflow_id": sub_wf_id,
            "step_key": step.step_key,
        }),
        now,
    )?;

    let parent_after = get_workflow_run_row(store, wf_run_id)?;
    let next_parent_run = if parent_after.status == WorkflowRunStatus::Running {
        store.db().query_opt(
            &format!(
                "SELECT {RUN_COLUMNS} FROM runs
                 WHERE workflow_run_id = ?1 AND status = 'queued'
                 ORDER BY step_order DESC, created_at DESC, id DESC
                 LIMIT 1"
            ),
            &[wf_run_id.into()],
            run_from_row,
        )?
    } else {
        None
    };

    Ok((parent_after, next_parent_run, child_run))
}

fn propagate_to_parent_workflow(
    store: &Store,
    child_wf_run: &WorkflowRun,
    terminal_status: WorkflowRunStatus,
    actor: &str,
    now: i64,
) -> Result<(), WorkError> {
    let Some(ref parent_id) = child_wf_run.parent_workflow_run_id else {
        return Ok(());
    };
    let status_word = match terminal_status {
        WorkflowRunStatus::Completed => "completed",
        WorkflowRunStatus::Failed => "failed",
        WorkflowRunStatus::Canceled => "canceled",
        _ => return Ok(()),
    };
    let parent_exists = store.db().query_opt(
        "SELECT id FROM workflow_runs WHERE id = ?1",
        &[parent_id.as_str().into()],
        |row| row.get_string(0),
    )?;
    if parent_exists.is_none() {
        return Ok(());
    }

    // Roll up child usage/cost onto the parent workflow run regardless of whether it is still waiting.
    store.db().execute(
        "UPDATE workflow_runs
         SET total_input_tokens = total_input_tokens + ?2,
             total_output_tokens = total_output_tokens + ?3,
             total_cache_read_tokens = total_cache_read_tokens + ?4,
             total_cost_usd = total_cost_usd + ?5
         WHERE id = ?1",
        &[
            parent_id.as_str().into(),
            child_wf_run.total_input_tokens.into(),
            child_wf_run.total_output_tokens.into(),
            child_wf_run.total_cache_read_tokens.into(),
            child_wf_run.total_cost_usd.into(),
        ],
    )?;

    let parent_after = get_workflow_run_row(store, parent_id)?;
    if parent_after.status != WorkflowRunStatus::Waiting {
        return Ok(());
    }

    let child_wf_name = store
        .db()
        .query_opt(
            "SELECT name FROM workflows WHERE id = ?1",
            &[child_wf_run.workflow_id.as_str().into()],
            |row| row.get_string(0),
        )?
        .unwrap_or_else(|| child_wf_run.workflow_id.clone());

    let outcome = if terminal_status == WorkflowRunStatus::Completed {
        RunOutcome::Done
    } else {
        RunOutcome::Failed
    };
    let summary = format!(
        "Sub-workflow {child_wf_name} ({}) {status_word}.",
        child_wf_run.id
    );
    let _ = signal_workflow_run(store, parent_id, outcome, Some(&summary), actor, now)?;
    Ok(())
}

fn workflow_step_from_row(row: &DbRow) -> Result<WorkflowStep, DbError> {
    Ok(WorkflowStep {
        id: row.get_string(0)?,
        workflow_id: row.get_string(1)?,
        step_key: row.get_string(2)?,
        name: row.get_string(3)?,
        step_kind: parse_col(StepKind::parse(&row.get_string(4)?))?,
        check_kind: parse_opt_col(row.get_opt_string(5)?, BuiltinCheck::parse)?,
        sub_workflow_id: row.get_opt_string(6)?,
        agent_name: row.get_string(7)?,
        prompt_template: row.get_string(8)?,
        enter_state: parse_opt_col(row.get_opt_string(9)?, IssueState::parse)?,
        is_entry: row.get_bool(10)?,
        pos_x: row.get_f64(11)?,
        pos_y: row.get_f64(12)?,
    })
}

fn workflow_edge_from_row(row: &DbRow) -> Result<WorkflowEdge, DbError> {
    Ok(WorkflowEdge {
        id: row.get_string(0)?,
        workflow_id: row.get_string(1)?,
        from_step: row.get_string(2)?,
        to_step: row.get_opt_string(3)?,
        on_outcome: parse_col(RunOutcome::parse(&row.get_string(4)?))?,
        set_state: parse_opt_col(row.get_opt_string(5)?, IssueState::parse)?,
        label: row.get_string(6)?,
        max_traversals: row.get_opt_i64(7)?,
    })
}

fn workflow_run_from_row(row: &DbRow) -> Result<WorkflowRun, DbError> {
    Ok(WorkflowRun {
        id: row.get_string(0)?,
        workflow_id: row.get_string(1)?,
        issue_id: row.get_string(2)?,
        parent_workflow_run_id: row.get_opt_string(3)?,
        status: parse_col(WorkflowRunStatus::parse(&row.get_string(4)?))?,
        current_step: row.get_opt_string(5)?,
        loop_count: row.get_i64(6)?,
        total_input_tokens: row.get_i64(7)?,
        total_output_tokens: row.get_i64(8)?,
        total_cache_read_tokens: row.get_i64(9)?,
        total_cost_usd: row.get_f64(10)?,
        started_by: row.get_string(11)?,
        started_at: row.get_i64(12)?,
        finished_at: row.get_opt_i64(13)?,
        milestone_id: row.get_opt_string(14)?,
        workflow_version: row.get_i64(15)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::IssueDraft;

    const LEASE: i64 = 600;

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    fn impl_review_workflow(max_loops: i64, budget_usd: Option<f64>) -> WorkflowInput {
        WorkflowInput {
            name: "Implement & Review".to_string(),
            description: "Two-agent build and review loop.".to_string(),
            enabled: true,
            project_id: None,
            trigger_state: Some(IssueState::Todo),
            max_loops,
            budget_usd,
            steps: vec![
                WorkflowStepInput {
                    step_key: "implement".to_string(),
                    name: "Implement".to_string(),
                    step_kind: StepKind::Agent,
                    check_kind: None,
                    sub_workflow_id: None,
                    agent_name: "builder".to_string(),
                    prompt_template: "Implement {{issue.id}}: {{issue.title}} ({{issue.state}})"
                        .to_string(),
                    enter_state: Some(IssueState::InProgress),
                    is_entry: true,
                    pos_x: 0.0,
                    pos_y: 0.0,
                },
                WorkflowStepInput {
                    step_key: "review".to_string(),
                    name: "Review".to_string(),
                    step_kind: StepKind::Agent,
                    check_kind: None,
                    sub_workflow_id: None,
                    agent_name: "reviewer".to_string(),
                    prompt_template: "Review {{issue.id}}: {{issue.title}}".to_string(),
                    enter_state: Some(IssueState::InReview),
                    is_entry: false,
                    pos_x: 200.0,
                    pos_y: 0.0,
                },
            ],
            edges: vec![
                WorkflowEdgeInput {
                    from_step: "implement".to_string(),
                    to_step: Some("review".to_string()),
                    on_outcome: RunOutcome::Done,
                    set_state: None,
                    label: "ready for review".to_string(),
                    max_traversals: None,
                },
                WorkflowEdgeInput {
                    from_step: "review".to_string(),
                    to_step: Some("implement".to_string()),
                    on_outcome: RunOutcome::ChangesRequested,
                    set_state: None,
                    label: "rework".to_string(),
                    max_traversals: None,
                },
                WorkflowEdgeInput {
                    from_step: "review".to_string(),
                    to_step: None,
                    on_outcome: RunOutcome::Approved,
                    set_state: Some(IssueState::Done),
                    label: "ship".to_string(),
                    max_traversals: None,
                },
            ],
        }
    }

    #[test]
    fn cron_schedule_fires_once_when_due_and_advances_next_run_at() {
        let store = Store::in_memory().unwrap();
        let t0 = 1_700_000_000;
        let expected_first = CronExpr::parse("*/15 * * * *")
            .unwrap()
            .next_after(t0)
            .unwrap();
        let expected_second = CronExpr::parse("*/15 * * * *")
            .unwrap()
            .next_after(expected_first)
            .unwrap();

        let schedule = create_schedule(
            &store,
            &ScheduleInput {
                name: "Sweep".to_string(),
                enabled: true,
                kind: ScheduleKind::Cron,
                cron_expr: Some("*/15 * * * *".to_string()),
                from_state: None,
                to_state: None,
                label_filter: None,
                project_id: None,
                agent_name: "sweeper".to_string(),
                prompt_template: "Run sweep".to_string(),
                webhook_url: Some("https://hook.example.test/sweep".to_string()),
                workflow_id: None,
                event_kind: None,
                mention_filter: None,
            },
            "sam",
            t0,
        )
        .unwrap();
        assert_eq!(schedule.next_run_at, Some(expected_first));

        // Before the due time nothing fires.
        assert!(
            tick_cron_schedules(&store, expected_first - 1)
                .unwrap()
                .is_empty()
        );

        // At the due time it fires once and advances.
        let fired = tick_cron_schedules(&store, expected_first).unwrap();
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].0.trigger_kind, "cron");
        assert_eq!(fired[0].0.agent_name, "sweeper");
        assert_eq!(
            fired[0].1.as_deref(),
            Some("https://hook.example.test/sweep")
        );

        // Calling tick again at the same timestamp does not re-fire.
        assert!(
            tick_cron_schedules(&store, expected_first)
                .unwrap()
                .is_empty()
        );

        let updated = get_schedule(&store, &schedule.id).unwrap();
        assert_eq!(updated.last_run_at, Some(expected_first));
        assert_eq!(updated.next_run_at, Some(expected_second));
        assert_eq!(runs_for_schedule(&store, &schedule.id).unwrap().len(), 1);

        // Manual trigger adds another run without disturbing next_run_at.
        let (manual, hook) =
            trigger_schedule(&store, &schedule.id, "sam", expected_first + 10).unwrap();
        assert_eq!(manual.trigger_kind, "manual");
        assert_eq!(hook.as_deref(), Some("https://hook.example.test/sweep"));
        assert_eq!(
            get_schedule(&store, &schedule.id).unwrap().next_run_at,
            Some(expected_second)
        );
        assert_eq!(runs_for_schedule(&store, &schedule.id).unwrap().len(), 2);

        // Disabling clears next_run_at; deleting removes the schedule.
        let disabled = update_schedule(
            &store,
            &schedule.id,
            &SchedulePatch {
                enabled: Some(false),
                ..SchedulePatch::default()
            },
            expected_first + 20,
        )
        .unwrap();
        assert!(!disabled.enabled);
        assert_eq!(disabled.next_run_at, None);
        delete_schedule(&store, &schedule.id).unwrap();
        assert!(matches!(
            get_schedule(&store, &schedule.id),
            Err(WorkError::NotFound(_))
        ));
    }

    #[test]
    fn state_transition_schedule_fires_on_todo_to_in_review_and_deduplicates() {
        let store = Store::in_memory().unwrap();
        let project = store.create_project("Core", "", "", "sam", 1_000).unwrap();
        let labels = vec!["rust".to_string()];
        let issue = store
            .create_issue_in(
                &IssueDraft {
                    title: "Add parser",
                    project: Some(&project.id),
                    state: Some(IssueState::InReview),
                    labels: &labels,
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();

        let schedule = create_schedule(
            &store,
            &ScheduleInput {
                name: "Auto review".to_string(),
                enabled: true,
                kind: ScheduleKind::StateTransition,
                cron_expr: None,
                from_state: Some(IssueState::Todo),
                to_state: Some(IssueState::InReview),
                label_filter: Some("rust".to_string()),
                project_id: Some(project.id),
                agent_name: "reviewer".to_string(),
                prompt_template: "Review {{issue.id}} {{issue.title}} [{{issue.state}}]"
                    .to_string(),
                webhook_url: Some("https://hook.example.test/review".to_string()),
                workflow_id: None,
                event_kind: None,
                mention_filter: None,
            },
            "sam",
            1_000,
        )
        .unwrap();

        // Wrong from_state does not match.
        assert!(
            on_issue_state_changed(
                &store,
                &issue,
                IssueState::InProgress,
                IssueState::InReview,
                "sam",
                1_010
            )
            .unwrap()
            .is_empty()
        );

        // Matching transition enqueues a run with rendered prompt.
        let fired = on_issue_state_changed(
            &store,
            &issue,
            IssueState::Todo,
            IssueState::InReview,
            "sam",
            1_020,
        )
        .unwrap();
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].0.trigger_id.as_deref(), Some(schedule.id.as_str()));
        assert_eq!(
            fired[0].0.prompt,
            format!("Review {} Add parser [in_review]", issue.id)
        );
        assert_eq!(
            fired[0].1.as_deref(),
            Some("https://hook.example.test/review")
        );

        // Duplicate transition while queued is deduplicated.
        assert!(
            on_issue_state_changed(
                &store,
                &issue,
                IssueState::Todo,
                IssueState::InReview,
                "sam",
                1_030
            )
            .unwrap()
            .is_empty()
        );

        // Still deduplicated while running.
        let claimed = claim_next_run(&store, "reviewer", LEASE, 1_040)
            .unwrap()
            .unwrap();
        assert_eq!(claimed.id, fired[0].0.id);
        assert!(
            on_issue_state_changed(
                &store,
                &issue,
                IssueState::Todo,
                IssueState::InReview,
                "sam",
                1_050
            )
            .unwrap()
            .is_empty()
        );

        // Once finished, a later transition may fire again.
        finish_run(
            &store,
            &claimed.id,
            "reviewer",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: None,
                error: None,
                usage: Usage::default(),
            },
            1_060,
        )
        .unwrap();
        let refired = on_issue_state_changed(
            &store,
            &issue,
            IssueState::Todo,
            IssueState::InReview,
            "sam",
            1_070,
        )
        .unwrap();
        assert_eq!(refired.len(), 1);
    }

    #[test]
    fn workflow_loops_back_with_feedback_rolls_up_cost_and_completes_issue() {
        let store = Store::in_memory().unwrap();
        let wf = create_workflow(&store, &impl_review_workflow(3, None), "sam", 1_000).unwrap();
        let issue = store
            .create_issue("Fix queue", "Make it durable", 1_000)
            .unwrap();

        let (wf_run, first_run) =
            start_workflow(&store, &wf.workflow.id, &issue.id, "sam", 1_010).unwrap();
        assert_eq!(wf_run.status, WorkflowRunStatus::Running);
        assert_eq!(wf_run.current_step.as_deref(), Some("implement"));
        assert_eq!(
            store.issue(&issue.id).unwrap().state,
            IssueState::InProgress
        );
        assert_eq!(first_run.agent_name, "builder");
        assert_eq!(first_run.attempt, 1);

        // Step 1: implement finishes done with 10k input / 2k output tokens.
        let claimed1 = claim_next_run(&store, "builder", LEASE, 1_020)
            .unwrap()
            .unwrap();
        let finished1 = finish_run(
            &store,
            &claimed1.id,
            "builder",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: Some("Initial patch".to_string()),
                error: None,
                usage: Usage {
                    model: Some("claude-sonnet-4".to_string()),
                    input_tokens: 10_000,
                    output_tokens: 2_000,
                    cache_read_tokens: 0,
                    cost_usd: None,
                },
            },
            1_030,
        )
        .unwrap();
        let review_run1 = finished1.next_run.unwrap();
        assert_eq!(review_run1.step_key.as_deref(), Some("review"));
        assert_eq!(review_run1.agent_name, "reviewer");
        assert_eq!(review_run1.attempt, 1);
        assert_eq!(store.issue(&issue.id).unwrap().state, IssueState::InReview);
        assert_eq!(finished1.workflow_run.as_ref().unwrap().loop_count, 0);

        // Step 2: review requests changes with feedback comment.
        let claimed2 = claim_next_run(&store, "reviewer", LEASE, 1_040)
            .unwrap()
            .unwrap();
        let finished2 = finish_run(
            &store,
            &claimed2.id,
            "reviewer",
            &FinishRunInput {
                outcome: RunOutcome::ChangesRequested,
                comment: Some("fix edge case".to_string()),
                error: None,
                usage: Usage {
                    model: Some("claude-sonnet-4".to_string()),
                    input_tokens: 5_000,
                    output_tokens: 1_000,
                    cache_read_tokens: 0,
                    cost_usd: None,
                },
            },
            1_050,
        )
        .unwrap();
        let impl_run2 = finished2.next_run.unwrap();
        assert_eq!(impl_run2.step_key.as_deref(), Some("implement"));
        assert_eq!(impl_run2.attempt, 2);
        assert!(
            impl_run2
                .prompt
                .contains("Feedback from previous step (reviewer):\nfix edge case"),
            "unexpected prompt: {}",
            impl_run2.prompt
        );
        assert_eq!(finished2.workflow_run.as_ref().unwrap().loop_count, 1);
        assert_eq!(
            store.issue(&issue.id).unwrap().state,
            IssueState::InProgress
        );

        // Step 3: implement fixes edge case and completes.
        let claimed3 = claim_next_run(&store, "builder", LEASE, 1_060)
            .unwrap()
            .unwrap();
        let finished3 = finish_run(
            &store,
            &claimed3.id,
            "builder",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: None,
                error: None,
                usage: Usage {
                    model: Some("claude-sonnet-4".to_string()),
                    input_tokens: 4_000,
                    output_tokens: 500,
                    cache_read_tokens: 0,
                    cost_usd: None,
                },
            },
            1_070,
        )
        .unwrap();
        assert_eq!(finished3.workflow_run.as_ref().unwrap().loop_count, 1);
        let review_run2 = finished3.next_run.unwrap();
        assert_eq!(review_run2.step_key.as_deref(), Some("review"));
        assert_eq!(review_run2.attempt, 2);

        // Step 4: review approves -> workflow completed, issue state done.
        let claimed4 = claim_next_run(&store, "reviewer", LEASE, 1_080)
            .unwrap()
            .unwrap();
        let finished4 = finish_run(
            &store,
            &claimed4.id,
            "reviewer",
            &FinishRunInput {
                outcome: RunOutcome::Approved,
                comment: Some("LGTM".to_string()),
                error: None,
                usage: Usage {
                    model: Some("claude-sonnet-4".to_string()),
                    input_tokens: 1_000,
                    output_tokens: 500,
                    cache_read_tokens: 0,
                    cost_usd: None,
                },
            },
            1_090,
        )
        .unwrap();
        assert!(finished4.next_run.is_none());
        let done_wf = finished4.workflow_run.unwrap();
        assert_eq!(done_wf.status, WorkflowRunStatus::Completed);
        assert_eq!(done_wf.finished_at, Some(1_090));
        assert_eq!(done_wf.loop_count, 1);
        assert_eq!(done_wf.total_input_tokens, 20_000);
        assert_eq!(done_wf.total_output_tokens, 4_000);
        // claude-sonnet-4: $3/M input, $15/M output -> 0.06 + 0.06 = 0.12
        assert_close(done_wf.total_cost_usd, 0.12);
        assert_eq!(store.issue(&issue.id).unwrap().state, IssueState::Done);

        let detail = get_workflow_run(&store, &wf_run.id).unwrap();
        assert_eq!(detail.steps_runs.len(), 4);
    }

    #[test]
    fn max_loops_pauses_a_runaway_loop_and_resume_continues_it() {
        let store = Store::in_memory().unwrap();
        let wf = create_workflow(&store, &impl_review_workflow(1, None), "sam", 1_000).unwrap();
        let issue = store.create_issue("Loop test", "", 1_000).unwrap();
        let (wf_run, _) = start_workflow(&store, &wf.workflow.id, &issue.id, "sam", 1_010).unwrap();

        // Loop 1 allowed: implement -> review (changes_requested) -> implement (loop_count = 1).
        let r1 = claim_next_run(&store, "builder", LEASE, 1_020)
            .unwrap()
            .unwrap();
        finish_run(
            &store,
            &r1.id,
            "builder",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: None,
                error: None,
                usage: Usage::default(),
            },
            1_030,
        )
        .unwrap();

        let r2 = claim_next_run(&store, "reviewer", LEASE, 1_040)
            .unwrap()
            .unwrap();
        let f2 = finish_run(
            &store,
            &r2.id,
            "reviewer",
            &FinishRunInput {
                outcome: RunOutcome::ChangesRequested,
                comment: Some("Try again".to_string()),
                error: None,
                usage: Usage::default(),
            },
            1_050,
        )
        .unwrap();
        assert!(f2.next_run.is_some());
        assert_eq!(f2.workflow_run.unwrap().loop_count, 1);

        // Second loop exceeds max_loops = 1: pauses before repeating implement.
        let r3 = claim_next_run(&store, "builder", LEASE, 1_060)
            .unwrap()
            .unwrap();
        finish_run(
            &store,
            &r3.id,
            "builder",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: None,
                error: None,
                usage: Usage::default(),
            },
            1_070,
        )
        .unwrap();

        let r4 = claim_next_run(&store, "reviewer", LEASE, 1_080)
            .unwrap()
            .unwrap();
        let paused = finish_run(
            &store,
            &r4.id,
            "reviewer",
            &FinishRunInput {
                outcome: RunOutcome::ChangesRequested,
                comment: Some("Still needs work".to_string()),
                error: None,
                usage: Usage::default(),
            },
            1_090,
        )
        .unwrap();
        assert!(paused.next_run.is_none());
        let paused_wf = paused.workflow_run.unwrap();
        assert_eq!(paused_wf.status, WorkflowRunStatus::PausedMaxLoops);
        assert_eq!(paused_wf.current_step.as_deref(), Some("implement"));
        assert_eq!(paused_wf.loop_count, 2);
        assert!(
            store
                .comments(&issue.id)
                .unwrap()
                .iter()
                .any(|c| c.body.contains("max_loops"))
        );

        // Human resumes the workflow, which re-enqueues implement as attempt 3 and completes cleanly.
        let (resumed_wf, resumed_run) =
            resume_workflow_run(&store, &wf_run.id, "sam", 1_100).unwrap();
        assert_eq!(resumed_wf.status, WorkflowRunStatus::Running);
        assert_eq!(resumed_run.step_key.as_deref(), Some("implement"));
        assert_eq!(resumed_run.attempt, 3);

        let r5 = claim_next_run(&store, "builder", LEASE, 1_110)
            .unwrap()
            .unwrap();
        let f5 = finish_run(
            &store,
            &r5.id,
            "builder",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: None,
                error: None,
                usage: Usage::default(),
            },
            1_120,
        )
        .unwrap();
        assert!(f5.next_run.is_some());

        let r6 = claim_next_run(&store, "reviewer", LEASE, 1_130)
            .unwrap()
            .unwrap();
        let f6 = finish_run(
            &store,
            &r6.id,
            "reviewer",
            &FinishRunInput {
                outcome: RunOutcome::Approved,
                comment: None,
                error: None,
                usage: Usage::default(),
            },
            1_140,
        )
        .unwrap();
        assert_eq!(
            f6.workflow_run.unwrap().status,
            WorkflowRunStatus::Completed
        );
        assert_eq!(store.issue(&issue.id).unwrap().state, IssueState::Done);
    }

    #[test]
    fn budget_cap_pauses_workflow_and_posts_comment() {
        let store = Store::in_memory().unwrap();
        let wf =
            create_workflow(&store, &impl_review_workflow(3, Some(0.05)), "sam", 1_000).unwrap();
        let issue = store.create_issue("Expensive task", "", 1_000).unwrap();
        let (wf_run, _) = start_workflow(&store, &wf.workflow.id, &issue.id, "sam", 1_010).unwrap();

        let r1 = claim_next_run(&store, "builder", LEASE, 1_020)
            .unwrap()
            .unwrap();
        let finished = finish_run(
            &store,
            &r1.id,
            "builder",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: Some("Done".to_string()),
                error: None,
                usage: Usage {
                    model: Some("claude-opus-4".to_string()),
                    input_tokens: 10_000,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cost_usd: None,
                },
            },
            1_030,
        )
        .unwrap();
        assert!(finished.next_run.is_none());
        let paused = finished.workflow_run.unwrap();
        assert_eq!(paused.status, WorkflowRunStatus::PausedBudget);
        assert_eq!(paused.current_step.as_deref(), Some("review"));
        assert_close(paused.total_cost_usd, 0.15);
        assert!(
            store
                .comments(&issue.id)
                .unwrap()
                .iter()
                .any(|c| c.body.contains("budget cap"))
        );

        let canceled = cancel_workflow_run(&store, &wf_run.id, "sam", 1_040).unwrap();
        assert_eq!(canceled.status, WorkflowRunStatus::Canceled);
    }

    #[test]
    fn expired_run_lease_can_be_reclaimed_and_stale_holder_is_rejected() {
        let store = Store::in_memory().unwrap();
        let enqueued = enqueue_run(
            &store,
            &EnqueueRun {
                trigger_kind: "manual",
                agent_name: "builder",
                prompt: "Do work",
                ..EnqueueRun::default()
            },
            1_000,
        )
        .unwrap();
        assert_eq!(enqueued.status, RunStatus::Queued);
        assert_eq!(
            list_runs(&store, Some("builder"), Some(RunStatus::Queued), 10)
                .unwrap()
                .len(),
            1
        );

        let first_claim = claim_next_run(&store, "builder", 60, 1_000)
            .unwrap()
            .unwrap();
        assert_eq!(first_claim.status, RunStatus::Running);
        assert_eq!(first_claim.lease_until, Some(1_060));

        // Renewal works before expiry and lapses at expiry.
        let renewed = renew_run(&store, &first_claim.id, "builder", 60, 1_030).unwrap();
        assert_eq!(renewed.lease_until, Some(1_090));
        assert!(matches!(
            renew_run(&store, &first_claim.id, "builder", 60, 1_090),
            Err(WorkError::Lapsed { .. })
        ));
        assert!(matches!(
            finish_run(
                &store,
                &first_claim.id,
                "builder",
                &FinishRunInput {
                    outcome: RunOutcome::Done,
                    comment: None,
                    error: None,
                    usage: Usage::default(),
                },
                1_090
            ),
            Err(WorkError::Lapsed { .. })
        ));

        // Expired running run can be reclaimed, preserving original started_at.
        let reclaimed = claim_next_run(&store, "builder", 120, 1_100)
            .unwrap()
            .unwrap();
        assert_eq!(reclaimed.id, first_claim.id);
        assert_eq!(reclaimed.started_at, Some(1_000));
        assert_eq!(reclaimed.lease_until, Some(1_220));

        let canceled = cancel_run(&store, &reclaimed.id, "sam", 1_110).unwrap();
        assert_eq!(canceled.status, RunStatus::Canceled);
    }

    #[test]
    fn workflow_validation_and_auto_trigger_work() {
        let store = Store::in_memory().unwrap();
        let bad = WorkflowInput {
            name: "Bad".to_string(),
            description: String::new(),
            enabled: true,
            project_id: None,
            trigger_state: None,
            max_loops: 1,
            budget_usd: None,
            steps: vec![WorkflowStepInput {
                step_key: "only".to_string(),
                name: "Only".to_string(),
                step_kind: StepKind::Agent,
                check_kind: None,
                sub_workflow_id: None,
                agent_name: "builder".to_string(),
                prompt_template: String::new(),
                enter_state: None,
                is_entry: false,
                pos_x: 0.0,
                pos_y: 0.0,
            }],
            edges: vec![WorkflowEdgeInput {
                from_step: "only".to_string(),
                to_step: Some("missing".to_string()),
                on_outcome: RunOutcome::Done,
                set_state: None,
                label: String::new(),
                max_traversals: None,
            }],
        };
        assert!(matches!(
            create_workflow(&store, &bad, "sam", 1_000),
            Err(WorkError::Invalid(_))
        ));

        let wf = create_workflow(&store, &impl_review_workflow(2, None), "sam", 1_000).unwrap();
        let issue = store.create_issue("Auto wf", "", 1_000).unwrap();

        let spawned = on_issue_state_changed(
            &store,
            &issue,
            IssueState::Backlog,
            IssueState::Todo,
            "sam",
            1_010,
        )
        .unwrap();
        assert_eq!(spawned.len(), 1);
        assert_eq!(spawned[0].0.trigger_kind, "workflow");

        // Active workflow_run deduplicates a second transition into todo.
        assert!(
            on_issue_state_changed(
                &store,
                &issue,
                IssueState::Backlog,
                IssueState::Todo,
                "sam",
                1_020
            )
            .unwrap()
            .is_empty()
        );
        assert_eq!(
            list_workflow_runs(&store, Some(&wf.workflow.id), Some(&issue.id))
                .unwrap()
                .len(),
            1
        );

        // Replace and delete work cleanly.
        let replaced = replace_workflow(
            &store,
            &wf.workflow.id,
            &impl_review_workflow(5, None),
            1_030,
        )
        .unwrap();
        assert_eq!(replaced.workflow.max_loops, 5);
        assert_eq!(list_workflows(&store).unwrap().len(), 1);
        delete_workflow(&store, &wf.workflow.id).unwrap();
        assert!(list_workflows(&store).unwrap().is_empty());
    }

    #[test]
    fn edge_max_traversals_pauses_when_limit_reached_and_allows_resume() {
        let store = Store::in_memory().unwrap();
        let mut input = impl_review_workflow(10, None);
        input.edges[1].max_traversals = Some(2);
        let wf = create_workflow(&store, &input, "sam", 1_000).unwrap();
        let rework_edge = wf
            .edges
            .iter()
            .find(|e| e.from_step == "review" && e.on_outcome == RunOutcome::ChangesRequested)
            .unwrap();
        assert_eq!(rework_edge.max_traversals, Some(2));

        let issue = store.create_issue("Edge limit test", "", 1_000).unwrap();
        let (wf_run, _) = start_workflow(&store, &wf.workflow.id, &issue.id, "sam", 1_010).unwrap();

        // Bounce-back 1 and 2 are allowed.
        for cycle in 1..=2 {
            let base = 1_020 + cycle * 40;
            let impl_run = claim_next_run(&store, "builder", LEASE, base)
                .unwrap()
                .unwrap();
            finish_run(
                &store,
                &impl_run.id,
                "builder",
                &FinishRunInput {
                    outcome: RunOutcome::Done,
                    comment: None,
                    error: None,
                    usage: Usage::default(),
                },
                base + 10,
            )
            .unwrap();

            let rev_run = claim_next_run(&store, "reviewer", LEASE, base + 20)
                .unwrap()
                .unwrap();
            let finished = finish_run(
                &store,
                &rev_run.id,
                "reviewer",
                &FinishRunInput {
                    outcome: RunOutcome::ChangesRequested,
                    comment: Some(format!("Needs rework #{cycle}")),
                    error: None,
                    usage: Usage::default(),
                },
                base + 30,
            )
            .unwrap();
            assert!(
                finished.next_run.is_some(),
                "bounce-back {cycle} should proceed"
            );
            assert_eq!(
                finished.workflow_run.unwrap().status,
                WorkflowRunStatus::Running
            );
        }

        // Third changes_requested hits the edge limit (2/2) and pauses.
        let impl_run3 = claim_next_run(&store, "builder", LEASE, 1_200)
            .unwrap()
            .unwrap();
        finish_run(
            &store,
            &impl_run3.id,
            "builder",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: None,
                error: None,
                usage: Usage::default(),
            },
            1_210,
        )
        .unwrap();

        let rev_run3 = claim_next_run(&store, "reviewer", LEASE, 1_220)
            .unwrap()
            .unwrap();
        let paused = finish_run(
            &store,
            &rev_run3.id,
            "reviewer",
            &FinishRunInput {
                outcome: RunOutcome::ChangesRequested,
                comment: Some("Still needs rework".to_string()),
                error: None,
                usage: Usage::default(),
            },
            1_230,
        )
        .unwrap();
        assert!(paused.next_run.is_none());
        let paused_wf = paused.workflow_run.unwrap();
        assert_eq!(paused_wf.status, WorkflowRunStatus::PausedMaxLoops);
        assert_eq!(paused_wf.current_step.as_deref(), Some("implement"));
        let run_detail = get_workflow_run(&store, &wf_run.id).unwrap();
        assert_eq!(run_detail.steps_runs[0].via_edge_id, None);
        let rework_traversals = run_detail
            .steps_runs
            .iter()
            .filter(|r| r.via_edge_id.as_deref() == Some(rework_edge.id.as_str()))
            .count();
        assert_eq!(rework_traversals, 2);
        assert!(store.comments(&issue.id).unwrap().iter().any(|c| {
            c.body.contains("review --(changes_requested)--> implement") && c.body.contains("2/2")
        }));
        assert!(store.events_for_issue(&issue.id).unwrap().iter().any(|e| {
            e.kind == "workflow_paused"
                && e.detail.get("reason").and_then(|v| v.as_str()) == Some("edge_limit")
        }));

        // Resuming continues cleanly and completes on approval.
        let (resumed_wf, resumed_run) =
            resume_workflow_run(&store, &wf_run.id, "sam", 1_240).unwrap();
        assert_eq!(resumed_wf.status, WorkflowRunStatus::Running);
        assert_eq!(resumed_run.step_key.as_deref(), Some("implement"));
        assert_eq!(resumed_run.attempt, 4);

        let impl_run4 = claim_next_run(&store, "builder", LEASE, 1_250)
            .unwrap()
            .unwrap();
        finish_run(
            &store,
            &impl_run4.id,
            "builder",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: None,
                error: None,
                usage: Usage::default(),
            },
            1_260,
        )
        .unwrap();

        let rev_run4 = claim_next_run(&store, "reviewer", LEASE, 1_270)
            .unwrap()
            .unwrap();
        let done = finish_run(
            &store,
            &rev_run4.id,
            "reviewer",
            &FinishRunInput {
                outcome: RunOutcome::Approved,
                comment: Some("Looks good now".to_string()),
                error: None,
                usage: Usage::default(),
            },
            1_280,
        )
        .unwrap();
        assert_eq!(
            done.workflow_run.unwrap().status,
            WorkflowRunStatus::Completed
        );
        assert_eq!(store.issue(&issue.id).unwrap().state, IssueState::Done);
    }

    #[test]
    fn edge_max_traversals_rejects_zero_or_negative() {
        let store = Store::in_memory().unwrap();
        for bad_limit in [0, -1, -5] {
            let mut input = impl_review_workflow(5, None);
            input.edges[1].max_traversals = Some(bad_limit);
            let err = create_workflow(&store, &input, "sam", 1_000).unwrap_err();
            assert!(
                matches!(err, WorkError::Invalid(ref msg) if msg == "edge max_traversals must be at least 1"),
                "expected invalid error for {bad_limit}, got {err:?}"
            );
        }
    }

    #[test]
    fn cron_and_state_transition_schedules_launch_workflows_and_deduplicate() {
        let store = Store::in_memory().unwrap();
        let project = store
            .create_project("Auto WF", "", "", "sam", 1_000)
            .unwrap();
        let issue = store
            .create_issue_in(
                &IssueDraft {
                    title: "Ship feature",
                    project: Some(&project.id),
                    state: Some(IssueState::Todo),
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();
        let mut wf_input = impl_review_workflow(2, None);
        wf_input.trigger_state = None;
        let wf = create_workflow(&store, &wf_input, "sam", 1_000).unwrap();

        // Cron schedule targeting a workflow with no agent_name starts on the top ready issue.
        let cron_due = CronExpr::parse("*/5 * * * *")
            .unwrap()
            .next_after(1_000)
            .unwrap();
        let cron_sched = create_schedule(
            &store,
            &ScheduleInput {
                name: "Pick ready".to_string(),
                enabled: true,
                kind: ScheduleKind::Cron,
                cron_expr: Some("*/5 * * * *".to_string()),
                from_state: None,
                to_state: None,
                label_filter: None,
                project_id: Some(project.id.clone()),
                agent_name: String::new(),
                prompt_template: String::new(),
                webhook_url: None,
                workflow_id: Some(wf.workflow.id.clone()),
                event_kind: None,
                mention_filter: None,
            },
            "sam",
            1_000,
        )
        .unwrap();
        let fired = tick_cron_schedules(&store, cron_due).unwrap();
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].0.trigger_kind, "workflow");
        assert_eq!(fired[0].0.issue_id.as_deref(), Some(issue.id.as_str()));
        assert_eq!(
            list_workflow_runs(&store, Some(&wf.workflow.id), Some(&issue.id))
                .unwrap()
                .len(),
            1
        );

        // Re-running cron when no ready issues remain advances next_run_at cleanly without panicking.
        let next_due = get_schedule(&store, &cron_sched.id)
            .unwrap()
            .next_run_at
            .unwrap();
        assert!(tick_cron_schedules(&store, next_due).unwrap().is_empty());

        // State-transition schedule targeting a workflow is deduplicated while workflow run is active.
        let st_sched = create_schedule(
            &store,
            &ScheduleInput {
                name: "Transition WF".to_string(),
                enabled: true,
                kind: ScheduleKind::StateTransition,
                cron_expr: None,
                from_state: Some(IssueState::Todo),
                to_state: Some(IssueState::InReview),
                label_filter: None,
                project_id: Some(project.id.clone()),
                agent_name: String::new(),
                prompt_template: String::new(),
                webhook_url: None,
                workflow_id: Some(wf.workflow.id.clone()),
                event_kind: None,
                mention_filter: None,
            },
            "sam",
            1_000,
        )
        .unwrap();
        assert!(
            on_issue_state_changed(
                &store,
                &issue,
                IssueState::Todo,
                IssueState::InReview,
                "sam",
                1_050
            )
            .unwrap()
            .is_empty()
        );
        delete_schedule(&store, &st_sched.id).unwrap();

        // Validation requires event_kind for event schedules and either workflow_id or agent_name.
        assert!(matches!(
            create_schedule(
                &store,
                &ScheduleInput {
                    name: "Missing event kind".to_string(),
                    enabled: true,
                    kind: ScheduleKind::Event,
                    cron_expr: None,
                    from_state: None,
                    to_state: None,
                    label_filter: None,
                    project_id: None,
                    agent_name: "builder".to_string(),
                    prompt_template: String::new(),
                    webhook_url: None,
                    workflow_id: None,
                    event_kind: None,
                    mention_filter: None,
                },
                "sam",
                1_000
            ),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            create_schedule(
                &store,
                &ScheduleInput {
                    name: "No target".to_string(),
                    enabled: true,
                    kind: ScheduleKind::Event,
                    cron_expr: None,
                    from_state: None,
                    to_state: None,
                    label_filter: None,
                    project_id: None,
                    agent_name: "   ".to_string(),
                    prompt_template: String::new(),
                    webhook_url: None,
                    workflow_id: None,
                    event_kind: Some(TriggerEventKind::IssueCreated),
                    mention_filter: None,
                },
                "sam",
                1_000
            ),
            Err(WorkError::Invalid(_))
        ));
    }

    #[test]
    fn plan_approved_event_trigger_auto_starts_workflow_on_ready_issues() {
        let store = Store::in_memory().unwrap();
        let project = store
            .create_project("Launch", "Go live", "Spec", "sam", 1_000)
            .unwrap();
        let first = store
            .create_issue_in(
                &IssueDraft {
                    title: "Ready task",
                    project: Some(&project.id),
                    state: Some(IssueState::Todo),
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();
        let blocked = store
            .create_issue_in(
                &IssueDraft {
                    title: "Blocked task",
                    project: Some(&project.id),
                    state: Some(IssueState::Todo),
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();
        store
            .add_link(&first.id, &blocked.id, crate::state::LinkKind::Blocks)
            .unwrap();

        let mut wf_input = impl_review_workflow(2, None);
        wf_input.trigger_state = None;
        let wf = create_workflow(&store, &wf_input, "sam", 1_000).unwrap();

        let sched = create_schedule(
            &store,
            &ScheduleInput {
                name: "Auto-start on approval".to_string(),
                enabled: true,
                kind: ScheduleKind::Event,
                cron_expr: None,
                from_state: None,
                to_state: None,
                label_filter: None,
                project_id: Some(project.id.clone()),
                agent_name: String::new(),
                prompt_template: String::new(),
                webhook_url: Some("https://hook.example.test/approved".to_string()),
                workflow_id: Some(wf.workflow.id.clone()),
                event_kind: Some(TriggerEventKind::PlanApproved),
                mention_filter: None,
            },
            "sam",
            1_000,
        )
        .unwrap();

        let started = on_plan_approved(&store, &project.id, "sam", 1_100).unwrap();
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].0.issue_id.as_deref(), Some(first.id.as_str()));
        assert_eq!(started[0].0.trigger_kind, "workflow");
        assert_eq!(
            started[0].1.as_deref(),
            Some("https://hook.example.test/approved")
        );
        assert_eq!(
            get_schedule(&store, &sched.id).unwrap().last_run_at,
            Some(1_100)
        );

        // Second approval call does not duplicate the active workflow run on `first` (and `blocked` is still blocked).
        assert!(
            on_plan_approved(&store, &project.id, "sam", 1_200)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn issue_created_and_comment_created_event_triggers_respect_filters_and_self_loop_guard() {
        let store = Store::in_memory().unwrap();
        let project = store
            .create_project("Support", "", "", "sam", 1_000)
            .unwrap();
        let labels = vec!["Bug".to_string()];
        let issue = store
            .create_issue_in(
                &IssueDraft {
                    title: "Crash on save",
                    project: Some(&project.id),
                    labels: &labels,
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();

        // issue_created matches case-insensitively on label_filter.
        let ic_sched = create_schedule(
            &store,
            &ScheduleInput {
                name: "Triage bugs".to_string(),
                enabled: true,
                kind: ScheduleKind::Event,
                cron_expr: None,
                from_state: None,
                to_state: None,
                label_filter: Some("bug".to_string()),
                project_id: Some(project.id.clone()),
                agent_name: "triager".to_string(),
                prompt_template: "Triage {{issue.title}}".to_string(),
                webhook_url: None,
                workflow_id: None,
                event_kind: Some(TriggerEventKind::IssueCreated),
                mention_filter: None,
            },
            "sam",
            1_000,
        )
        .unwrap();
        let ic_runs = on_issue_created(&store, &issue, "sam", 1_010).unwrap();
        assert_eq!(ic_runs.len(), 1);
        assert_eq!(ic_runs[0].0.prompt, "Triage Crash on save");
        assert_eq!(ic_runs[0].0.trigger_kind, "event");
        assert_eq!(runs_for_schedule(&store, &ic_sched.id).unwrap().len(), 1);

        // Non-matching label does not trigger.
        let chore = store
            .create_issue_in(
                &IssueDraft {
                    title: "Bump docs",
                    project: Some(&project.id),
                    labels: &["docs".to_string()],
                    ..IssueDraft::default()
                },
                1_020,
            )
            .unwrap();
        assert!(
            on_issue_created(&store, &chore, "sam", 1_020)
                .unwrap()
                .is_empty()
        );

        // comment_created filters by case-insensitive mention_filter and guards against self-loops.
        let cc_sched = create_schedule(
            &store,
            &ScheduleInput {
                name: "Mention helper".to_string(),
                enabled: true,
                kind: ScheduleKind::Event,
                cron_expr: None,
                from_state: None,
                to_state: None,
                label_filter: None,
                project_id: Some(project.id.clone()),
                agent_name: "helper".to_string(),
                prompt_template: "Respond to {{issue.id}}".to_string(),
                webhook_url: None,
                workflow_id: None,
                event_kind: Some(TriggerEventKind::CommentCreated),
                mention_filter: Some("@helper".to_string()),
            },
            "sam",
            1_030,
        )
        .unwrap();

        let no_mention = store
            .comment(&issue.id, "sam", "Just a status note", 1_040)
            .unwrap();
        assert!(
            on_comment_created(&store, &issue, &no_mention, "sam", 1_040)
                .unwrap()
                .is_empty()
        );

        let self_comment = store
            .comment(&issue.id, "helper", "@helper talking to myself", 1_050)
            .unwrap();
        assert!(
            on_comment_created(&store, &issue, &self_comment, "helper", 1_050)
                .unwrap()
                .is_empty()
        );

        let mention = store
            .comment(&issue.id, "sam", "Hey @HELPER please investigate", 1_060)
            .unwrap();
        let cc_runs = on_comment_created(&store, &issue, &mention, "sam", 1_060).unwrap();
        assert_eq!(cc_runs.len(), 1);
        assert_eq!(cc_runs[0].0.agent_name, "helper");
        assert!(
            cc_runs[0]
                .0
                .prompt
                .contains("Hey @HELPER please investigate")
        );
        assert!(
            cc_runs[0]
                .0
                .prompt
                .contains(&format!("Respond to {}", issue.id))
        );
        assert_eq!(runs_for_schedule(&store, &cc_sched.id).unwrap().len(), 1);
    }

    #[test]
    fn workflow_entering_wait_step_parks_without_enqueueing_run() {
        let store = Store::in_memory().unwrap();
        let issue = store
            .create_issue("Wait gate issue", "Implement PR gate", 1_000)
            .unwrap();

        let wf = create_workflow(
            &store,
            &WorkflowInput {
                name: "PR Gate".to_string(),
                description: "Implement then wait for PR".to_string(),
                enabled: true,
                project_id: None,
                trigger_state: None,
                max_loops: 3,
                budget_usd: None,
                steps: vec![
                    WorkflowStepInput {
                        step_key: "implement".to_string(),
                        name: "Implement".to_string(),
                        step_kind: StepKind::Agent,
                        check_kind: None,
                        sub_workflow_id: None,
                        agent_name: "builder".to_string(),
                        prompt_template: "Open a PR".to_string(),
                        enter_state: Some(IssueState::InProgress),
                        is_entry: true,
                        pos_x: 0.0,
                        pos_y: 0.0,
                    },
                    WorkflowStepInput {
                        step_key: "wait-pr".to_string(),
                        name: "Wait for PR".to_string(),
                        step_kind: StepKind::Wait,
                        check_kind: None,
                        sub_workflow_id: None,
                        agent_name: String::new(),
                        prompt_template: String::new(),
                        enter_state: Some(IssueState::InReview),
                        is_entry: false,
                        pos_x: 200.0,
                        pos_y: 0.0,
                    },
                ],
                edges: vec![WorkflowEdgeInput {
                    from_step: "implement".to_string(),
                    to_step: Some("wait-pr".to_string()),
                    on_outcome: RunOutcome::Done,
                    set_state: None,
                    label: "pr opened".to_string(),
                    max_traversals: None,
                }],
            },
            "sam",
            1_000,
        )
        .unwrap();

        assert_eq!(wf.steps[0].step_kind, StepKind::Agent);
        assert_eq!(wf.steps[1].step_kind, StepKind::Wait);
        assert_eq!(wf.steps[1].agent_name, "");

        let (wf_run, first_run) =
            start_workflow(&store, &wf.workflow.id, &issue.id, "sam", 1_010).unwrap();
        assert_eq!(wf_run.status, WorkflowRunStatus::Running);
        assert_eq!(first_run.step_key.as_deref(), Some("implement"));

        let claimed = claim_next_run(&store, "builder", LEASE, 1_020)
            .unwrap()
            .unwrap();
        let finished = finish_run(
            &store,
            &claimed.id,
            "builder",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: Some("Opened PR".to_string()),
                error: None,
                usage: Usage::default(),
            },
            1_030,
        )
        .unwrap();

        assert!(finished.next_run.is_none());
        let waiting = finished.workflow_run.unwrap();
        assert_eq!(waiting.status, WorkflowRunStatus::Waiting);
        assert_eq!(waiting.current_step.as_deref(), Some("wait-pr"));
        assert!(waiting.finished_at.is_none());
        assert_eq!(store.issue(&issue.id).unwrap().state, IssueState::InReview);
        assert!(has_active_workflow_run(&store, &wf.workflow.id, &issue.id).unwrap());
        assert!(
            list_runs(&store, None, Some(RunStatus::Queued), 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn workflow_wait_gate_loops_back_on_changes_requested_and_completes_on_approved() {
        let store = Store::in_memory().unwrap();
        let issue = store
            .create_issue("PR feedback loop", "Ship feature with PR", 1_000)
            .unwrap();

        let wf = create_workflow(
            &store,
            &WorkflowInput {
                name: "PR Loop".to_string(),
                description: "Implement -> wait-pr -> loop or done".to_string(),
                enabled: true,
                project_id: None,
                trigger_state: None,
                max_loops: 2,
                budget_usd: None,
                steps: vec![
                    WorkflowStepInput {
                        step_key: "implement".to_string(),
                        name: "Implement".to_string(),
                        step_kind: StepKind::Agent,
                        check_kind: None,
                        sub_workflow_id: None,
                        agent_name: "builder".to_string(),
                        prompt_template: "Implement {{issue.id}}".to_string(),
                        enter_state: Some(IssueState::InProgress),
                        is_entry: true,
                        pos_x: 0.0,
                        pos_y: 0.0,
                    },
                    WorkflowStepInput {
                        step_key: "wait-pr".to_string(),
                        name: "Wait for PR".to_string(),
                        step_kind: StepKind::Wait,
                        check_kind: None,
                        sub_workflow_id: None,
                        agent_name: String::new(),
                        prompt_template: String::new(),
                        enter_state: Some(IssueState::InReview),
                        is_entry: false,
                        pos_x: 200.0,
                        pos_y: 0.0,
                    },
                ],
                edges: vec![
                    WorkflowEdgeInput {
                        from_step: "implement".to_string(),
                        to_step: Some("wait-pr".to_string()),
                        on_outcome: RunOutcome::Done,
                        set_state: None,
                        label: "pr opened".to_string(),
                        max_traversals: None,
                    },
                    WorkflowEdgeInput {
                        from_step: "wait-pr".to_string(),
                        to_step: Some("implement".to_string()),
                        on_outcome: RunOutcome::ChangesRequested,
                        set_state: None,
                        label: "changes requested".to_string(),
                        max_traversals: Some(2),
                    },
                    WorkflowEdgeInput {
                        from_step: "wait-pr".to_string(),
                        to_step: None,
                        on_outcome: RunOutcome::Approved,
                        set_state: Some(IssueState::Done),
                        label: "approved".to_string(),
                        max_traversals: None,
                    },
                ],
            },
            "sam",
            1_000,
        )
        .unwrap();

        let (wf_run, _) = start_workflow(&store, &wf.workflow.id, &issue.id, "sam", 1_010).unwrap();

        // Signaling a running (non-waiting) workflow is rejected with Conflict.
        let err = signal_workflow_run(
            &store,
            &wf_run.id,
            RunOutcome::Approved,
            None,
            "reviewer",
            1_015,
        )
        .unwrap_err();
        assert!(matches!(err, WorkError::Conflict(_)));

        // First implement pass finishes and parks at wait-pr.
        let run1 = claim_next_run(&store, "builder", LEASE, 1_020)
            .unwrap()
            .unwrap();
        let fin1 = finish_run(
            &store,
            &run1.id,
            "builder",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: Some("PR #1 opened".to_string()),
                error: None,
                usage: Usage::default(),
            },
            1_030,
        )
        .unwrap();
        assert_eq!(
            fin1.workflow_run.unwrap().status,
            WorkflowRunStatus::Waiting
        );
        assert!(fin1.next_run.is_none());

        // Signal changes_requested -> posts comment, records event, loops back to implement with feedback.
        let (wf_after_reject, next_run, comment) = signal_workflow_run(
            &store,
            &wf_run.id,
            RunOutcome::ChangesRequested,
            Some("fix tests"),
            "reviewer",
            1_040,
        )
        .unwrap();
        assert_eq!(wf_after_reject.status, WorkflowRunStatus::Running);
        assert_eq!(wf_after_reject.current_step.as_deref(), Some("implement"));
        assert_eq!(wf_after_reject.loop_count, 1);
        assert_eq!(comment.unwrap().body, "fix tests");
        let run2_queued = next_run.unwrap();
        assert_eq!(run2_queued.step_key.as_deref(), Some("implement"));
        assert_eq!(run2_queued.attempt, 2);
        assert!(run2_queued.prompt.contains("fix tests"));
        assert_eq!(
            store.issue(&issue.id).unwrap().state,
            IssueState::InProgress
        );

        // Second implement pass finishes and parks at wait-pr again.
        let run2 = claim_next_run(&store, "builder", LEASE, 1_050)
            .unwrap()
            .unwrap();
        let fin2 = finish_run(
            &store,
            &run2.id,
            "builder",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: Some("Fixed tests".to_string()),
                error: None,
                usage: Usage::default(),
            },
            1_060,
        )
        .unwrap();
        assert_eq!(
            fin2.workflow_run.unwrap().status,
            WorkflowRunStatus::Waiting
        );

        // Signal approved -> completes workflow and moves Issue to done.
        let (wf_done, no_next, approve_comment) = signal_workflow_run(
            &store,
            &wf_run.id,
            RunOutcome::Approved,
            Some("LGTM"),
            "reviewer",
            1_070,
        )
        .unwrap();
        assert_eq!(wf_done.status, WorkflowRunStatus::Completed);
        assert!(wf_done.current_step.is_none());
        assert_eq!(wf_done.finished_at, Some(1_070));
        assert!(no_next.is_none());
        assert_eq!(approve_comment.unwrap().body, "LGTM");
        assert_eq!(store.issue(&issue.id).unwrap().state, IssueState::Done);

        let events = store.events_for_issue(&issue.id).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.kind == "workflow_signaled")
                .count(),
            2
        );
    }

    #[test]
    fn workflow_builtin_checks_loop_back_with_feedback_then_complete_at_zero_cost() {
        let store = Store::in_memory().unwrap();
        let issue = store
            .create_issue("Ship checks", "- [x] Write code\n- [x] Run tests\n", 1_000)
            .unwrap();

        // Check steps require check_kind.
        let invalid = create_workflow(
            &store,
            &WorkflowInput {
                name: "Missing check kind".to_string(),
                description: String::new(),
                enabled: true,
                project_id: None,
                trigger_state: None,
                max_loops: 2,
                budget_usd: None,
                steps: vec![WorkflowStepInput {
                    step_key: "check-pr".to_string(),
                    name: "Has PR".to_string(),
                    step_kind: StepKind::Check,
                    check_kind: None,
                    sub_workflow_id: None,
                    agent_name: String::new(),
                    prompt_template: String::new(),
                    enter_state: None,
                    is_entry: true,
                    pos_x: 0.0,
                    pos_y: 0.0,
                }],
                edges: vec![],
            },
            "sam",
            1_000,
        );
        assert!(matches!(invalid, Err(WorkError::Invalid(_))));

        let wf = create_workflow(
            &store,
            &WorkflowInput {
                name: "Implement & Check".to_string(),
                description: "implement -> has_pr -> criteria_complete -> done".to_string(),
                enabled: true,
                project_id: None,
                trigger_state: None,
                max_loops: 3,
                budget_usd: None,
                steps: vec![
                    WorkflowStepInput {
                        step_key: "implement".to_string(),
                        name: "Implement".to_string(),
                        step_kind: StepKind::Agent,
                        check_kind: None,
                        sub_workflow_id: None,
                        agent_name: "builder".to_string(),
                        prompt_template: "Implement {{issue.id}}".to_string(),
                        enter_state: Some(IssueState::InProgress),
                        is_entry: true,
                        pos_x: 0.0,
                        pos_y: 0.0,
                    },
                    WorkflowStepInput {
                        step_key: "has-pr".to_string(),
                        name: "Has PR".to_string(),
                        step_kind: StepKind::Check,
                        check_kind: Some(BuiltinCheck::HasPr),
                        sub_workflow_id: None,
                        agent_name: String::new(),
                        prompt_template: String::new(),
                        enter_state: Some(IssueState::InReview),
                        is_entry: false,
                        pos_x: 200.0,
                        pos_y: 0.0,
                    },
                    WorkflowStepInput {
                        step_key: "criteria".to_string(),
                        name: "Criteria complete".to_string(),
                        step_kind: StepKind::Check,
                        check_kind: Some(BuiltinCheck::CriteriaComplete),
                        sub_workflow_id: None,
                        agent_name: String::new(),
                        prompt_template: String::new(),
                        enter_state: None,
                        is_entry: false,
                        pos_x: 400.0,
                        pos_y: 0.0,
                    },
                ],
                edges: vec![
                    WorkflowEdgeInput {
                        from_step: "implement".to_string(),
                        to_step: Some("has-pr".to_string()),
                        on_outcome: RunOutcome::Done,
                        set_state: None,
                        label: "check pr".to_string(),
                        max_traversals: None,
                    },
                    WorkflowEdgeInput {
                        from_step: "has-pr".to_string(),
                        to_step: Some("implement".to_string()),
                        on_outcome: RunOutcome::ChangesRequested,
                        set_state: None,
                        label: "missing pr".to_string(),
                        max_traversals: None,
                    },
                    WorkflowEdgeInput {
                        from_step: "has-pr".to_string(),
                        to_step: Some("criteria".to_string()),
                        on_outcome: RunOutcome::Done,
                        set_state: None,
                        label: "pr attached".to_string(),
                        max_traversals: None,
                    },
                    WorkflowEdgeInput {
                        from_step: "criteria".to_string(),
                        to_step: None,
                        on_outcome: RunOutcome::Done,
                        set_state: Some(IssueState::Done),
                        label: "done".to_string(),
                        max_traversals: None,
                    },
                ],
            },
            "sam",
            1_000,
        )
        .unwrap();

        let (wf_run, _) = start_workflow(&store, &wf.workflow.id, &issue.id, "sam", 1_010).unwrap();

        // First implement pass finishes without attaching a PR -> check fails at $0.00 and loops back.
        let run1 = claim_next_run(&store, "builder", LEASE, 1_020)
            .unwrap()
            .unwrap();
        let fin1 = finish_run(
            &store,
            &run1.id,
            "builder",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: Some("First try".to_string()),
                error: None,
                usage: Usage::default(),
            },
            1_030,
        )
        .unwrap();

        let wf_looped = fin1.workflow_run.unwrap();
        assert_eq!(wf_looped.status, WorkflowRunStatus::Running);
        assert_eq!(wf_looped.current_step.as_deref(), Some("implement"));
        assert_eq!(wf_looped.loop_count, 1);
        let retry_run = fin1.next_run.unwrap();
        assert_eq!(retry_run.step_key.as_deref(), Some("implement"));
        assert_eq!(retry_run.attempt, 2);
        assert!(retry_run.prompt.contains("No GitHub PR URL"));

        // Second implement pass attaches the PR URL and finishes.
        store
            .attach_url(
                &issue.id,
                "https://github.com/phin-tech/infinite-monkeys/pull/99",
                "PR #99",
                "builder",
                1_040,
            )
            .unwrap();
        let run2 = claim_next_run(&store, "builder", LEASE, 1_050)
            .unwrap()
            .unwrap();
        assert_eq!(run2.id, retry_run.id);
        let fin2 = finish_run(
            &store,
            &run2.id,
            "builder",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: Some("Attached PR #99".to_string()),
                error: None,
                usage: Usage::default(),
            },
            1_060,
        )
        .unwrap();

        let wf_done = fin2.workflow_run.unwrap();
        assert_eq!(wf_done.status, WorkflowRunStatus::Completed);
        assert!(fin2.next_run.is_none());
        assert_eq!(store.issue(&issue.id).unwrap().state, IssueState::Done);

        let detail = get_workflow_run(&store, &wf_run.id).unwrap();
        let check_runs: Vec<_> = detail
            .steps_runs
            .iter()
            .filter(|r| r.trigger_kind == "builtin_check")
            .collect();
        assert_eq!(check_runs.len(), 3);
        assert!(check_runs.iter().all(|r| r.status == RunStatus::Completed));
        assert!(check_runs.iter().all(|r| r.cost_usd == 0.0));
        assert!(check_runs.iter().all(|r| r.comment_id.is_some()));
        assert_eq!(check_runs[0].step_key.as_deref(), Some("has-pr"));
        assert_eq!(check_runs[0].outcome, Some(RunOutcome::ChangesRequested));
        assert_eq!(check_runs[1].step_key.as_deref(), Some("has-pr"));
        assert_eq!(check_runs[1].outcome, Some(RunOutcome::Done));
        assert_eq!(check_runs[2].step_key.as_deref(), Some("criteria"));
        assert_eq!(check_runs[2].outcome, Some(RunOutcome::Done));
    }

    #[test]
    fn render_prompt_substitutes_project_repo_branch_and_name() {
        let store = Store::in_memory().unwrap();
        let project = store
            .create_project_with_repo(
                "Monkeys",
                "",
                "",
                Some("phin-tech/infinite-monkeys"),
                Some("develop"),
                "sam",
                1_000,
            )
            .unwrap();
        let issue = store
            .create_issue_in(
                &IssueDraft {
                    title: "Add repo context",
                    project: Some(&project.id),
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();

        let rendered = render_prompt(
            "Project {{project.name}} ({{issue.project}}) repo={{project.repo}} base={{project.default_branch}} issue={{issue.id}}",
            &issue,
            Some(IssueState::InReview),
            Some(&project),
        );
        assert_eq!(
            rendered,
            format!(
                "Project Monkeys ({}) repo=phin-tech/infinite-monkeys base=develop issue={}",
                project.id, issue.id
            )
        );

        let standalone = render_prompt(
            "repo={{project.repo}} base={{project.default_branch}} name={{project.name}}",
            &issue,
            None,
            None,
        );
        assert_eq!(standalone, "repo= base= name=");
    }

    #[test]
    fn sub_workflow_parks_parent_rolls_up_usage_and_advances_parent_on_completion() {
        let store = Store::in_memory().unwrap();
        let issue = store
            .create_issue("Feature with CI sub-workflow", "Build it", 1_000)
            .unwrap();

        // Missing sub_workflow_id is rejected.
        let missing_target = create_workflow(
            &store,
            &WorkflowInput {
                name: "Bad Sub".to_string(),
                description: String::new(),
                enabled: true,
                project_id: None,
                trigger_state: None,
                max_loops: 2,
                budget_usd: None,
                steps: vec![WorkflowStepInput {
                    step_key: "sub".to_string(),
                    name: "Sub".to_string(),
                    step_kind: StepKind::SubWorkflow,
                    check_kind: None,
                    sub_workflow_id: None,
                    agent_name: String::new(),
                    prompt_template: String::new(),
                    enter_state: None,
                    is_entry: true,
                    pos_x: 0.0,
                    pos_y: 0.0,
                }],
                edges: vec![],
            },
            "sam",
            1_000,
        );
        assert!(matches!(missing_target, Err(WorkError::Invalid(_))));

        // Child workflow: check(has_pr) --changes_requested--> fix-ci -> check(has_pr) --done--> Finish.
        let child_wf = create_workflow(
            &store,
            &WorkflowInput {
                name: "CI Resolution".to_string(),
                description: "Ensure PR exists and CI is green.".to_string(),
                enabled: true,
                project_id: None,
                trigger_state: None,
                max_loops: 3,
                budget_usd: None,
                steps: vec![
                    WorkflowStepInput {
                        step_key: "check-pr".to_string(),
                        name: "Check PR".to_string(),
                        step_kind: StepKind::Check,
                        check_kind: Some(BuiltinCheck::HasPr),
                        sub_workflow_id: None,
                        agent_name: String::new(),
                        prompt_template: String::new(),
                        enter_state: None,
                        is_entry: true,
                        pos_x: 0.0,
                        pos_y: 0.0,
                    },
                    WorkflowStepInput {
                        step_key: "fix-ci".to_string(),
                        name: "Fix CI".to_string(),
                        step_kind: StepKind::Agent,
                        check_kind: None,
                        sub_workflow_id: None,
                        agent_name: "ci-fixer".to_string(),
                        prompt_template: "Fix CI for {{issue.id}}".to_string(),
                        enter_state: None,
                        is_entry: false,
                        pos_x: 200.0,
                        pos_y: 0.0,
                    },
                ],
                edges: vec![
                    WorkflowEdgeInput {
                        from_step: "check-pr".to_string(),
                        to_step: Some("fix-ci".to_string()),
                        on_outcome: RunOutcome::ChangesRequested,
                        set_state: None,
                        label: "missing pr".to_string(),
                        max_traversals: None,
                    },
                    WorkflowEdgeInput {
                        from_step: "fix-ci".to_string(),
                        to_step: Some("check-pr".to_string()),
                        on_outcome: RunOutcome::Done,
                        set_state: None,
                        label: "recheck".to_string(),
                        max_traversals: None,
                    },
                    WorkflowEdgeInput {
                        from_step: "check-pr".to_string(),
                        to_step: None,
                        on_outcome: RunOutcome::Done,
                        set_state: None,
                        label: "ok".to_string(),
                        max_traversals: None,
                    },
                ],
            },
            "sam",
            1_000,
        )
        .unwrap();

        // Direct self-recursion is rejected on replace_workflow.
        let self_ref = replace_workflow(
            &store,
            &child_wf.workflow.id,
            &WorkflowInput {
                name: "CI Resolution".to_string(),
                description: String::new(),
                enabled: true,
                project_id: None,
                trigger_state: None,
                max_loops: 3,
                budget_usd: None,
                steps: vec![WorkflowStepInput {
                    step_key: "loop".to_string(),
                    name: "Self".to_string(),
                    step_kind: StepKind::SubWorkflow,
                    check_kind: None,
                    sub_workflow_id: Some(child_wf.workflow.id.clone()),
                    agent_name: String::new(),
                    prompt_template: String::new(),
                    enter_state: None,
                    is_entry: true,
                    pos_x: 0.0,
                    pos_y: 0.0,
                }],
                edges: vec![],
            },
            1_005,
        );
        assert!(matches!(self_ref, Err(WorkError::Invalid(_))));

        // Parent workflow: implement -> ci-pipeline (sub_workflow) -> Finish (set_state: done).
        let parent_wf = create_workflow(
            &store,
            &WorkflowInput {
                name: "Feature Pipeline".to_string(),
                description: "Implement then run CI Resolution sub-workflow.".to_string(),
                enabled: true,
                project_id: None,
                trigger_state: None,
                max_loops: 3,
                budget_usd: None,
                steps: vec![
                    WorkflowStepInput {
                        step_key: "implement".to_string(),
                        name: "Implement".to_string(),
                        step_kind: StepKind::Agent,
                        check_kind: None,
                        sub_workflow_id: None,
                        agent_name: "builder".to_string(),
                        prompt_template: "Implement {{issue.id}}".to_string(),
                        enter_state: Some(IssueState::InProgress),
                        is_entry: true,
                        pos_x: 0.0,
                        pos_y: 0.0,
                    },
                    WorkflowStepInput {
                        step_key: "ci-pipeline".to_string(),
                        name: "CI Pipeline".to_string(),
                        step_kind: StepKind::SubWorkflow,
                        check_kind: None,
                        sub_workflow_id: Some(child_wf.workflow.id.clone()),
                        agent_name: String::new(),
                        prompt_template: String::new(),
                        enter_state: Some(IssueState::InReview),
                        is_entry: false,
                        pos_x: 240.0,
                        pos_y: 0.0,
                    },
                ],
                edges: vec![
                    WorkflowEdgeInput {
                        from_step: "implement".to_string(),
                        to_step: Some("ci-pipeline".to_string()),
                        on_outcome: RunOutcome::Done,
                        set_state: None,
                        label: "run ci".to_string(),
                        max_traversals: None,
                    },
                    WorkflowEdgeInput {
                        from_step: "ci-pipeline".to_string(),
                        to_step: None,
                        on_outcome: RunOutcome::Done,
                        set_state: Some(IssueState::Done),
                        label: "ship".to_string(),
                        max_traversals: None,
                    },
                ],
            },
            "sam",
            1_010,
        )
        .unwrap();

        let (parent_run, _) =
            start_workflow(&store, &parent_wf.workflow.id, &issue.id, "sam", 1_020).unwrap();

        // Finish implement step with token usage & cost.
        let impl_run = claim_next_run(&store, "builder", LEASE, 1_030)
            .unwrap()
            .unwrap();
        let impl_fin = finish_run(
            &store,
            &impl_run.id,
            "builder",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: Some("Implemented feature".to_string()),
                error: None,
                usage: Usage {
                    model: Some("test-model".to_string()),
                    input_tokens: 1_000,
                    output_tokens: 200,
                    cache_read_tokens: 50,
                    cost_usd: Some(0.10),
                },
            },
            1_040,
        )
        .unwrap();

        // Parent parks at waiting on ci-pipeline.
        let parked_parent = impl_fin.workflow_run.unwrap();
        assert_eq!(parked_parent.id, parent_run.id);
        assert_eq!(parked_parent.status, WorkflowRunStatus::Waiting);
        assert_eq!(parked_parent.current_step.as_deref(), Some("ci-pipeline"));
        assert_eq!(store.issue(&issue.id).unwrap().state, IssueState::InReview);

        // Child workflow run was spawned with parent_workflow_run_id pointing to parent_run.
        let child_runs =
            list_workflow_runs(&store, Some(&child_wf.workflow.id), Some(&issue.id)).unwrap();
        assert_eq!(child_runs.len(), 1);
        let child_run = &child_runs[0];
        assert_eq!(
            child_run.parent_workflow_run_id.as_deref(),
            Some(parent_run.id.as_str())
        );
        assert_eq!(child_run.status, WorkflowRunStatus::Running);
        assert_eq!(child_run.current_step.as_deref(), Some("fix-ci"));

        // fix-ci attaches a PR, reports token usage & cost, and finishes -> check-pr passes -> child completes
        // -> parent rolls up usage & cost, auto-advances to completed, and sets Issue state to done.
        store
            .attach_url(
                &issue.id,
                "https://github.com/phin-tech/infinite-monkeys/pull/123",
                "PR #123",
                "ci-fixer",
                1_050,
            )
            .unwrap();
        let fix_run = claim_next_run(&store, "ci-fixer", LEASE, 1_060)
            .unwrap()
            .unwrap();
        let fix_fin = finish_run(
            &store,
            &fix_run.id,
            "ci-fixer",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: Some("Attached PR #123 and fixed CI".to_string()),
                error: None,
                usage: Usage {
                    model: Some("test-model".to_string()),
                    input_tokens: 500,
                    output_tokens: 300,
                    cache_read_tokens: 25,
                    cost_usd: Some(0.25),
                },
            },
            1_070,
        )
        .unwrap();

        let completed_child = fix_fin.workflow_run.unwrap();
        assert_eq!(completed_child.id, child_run.id);
        assert_eq!(completed_child.status, WorkflowRunStatus::Completed);
        assert_eq!(completed_child.total_input_tokens, 500);
        assert_eq!(completed_child.total_output_tokens, 300);
        assert_eq!(completed_child.total_cache_read_tokens, 25);
        assert_close(completed_child.total_cost_usd, 0.25);

        let completed_parent = get_workflow_run(&store, &parent_run.id)
            .unwrap()
            .workflow_run;
        assert_eq!(completed_parent.status, WorkflowRunStatus::Completed);
        assert_eq!(completed_parent.current_step, None);
        assert_eq!(completed_parent.total_input_tokens, 1_500);
        assert_eq!(completed_parent.total_output_tokens, 500);
        assert_eq!(completed_parent.total_cache_read_tokens, 75);
        assert_close(completed_parent.total_cost_usd, 0.35);
        assert_eq!(store.issue(&issue.id).unwrap().state, IssueState::Done);

        let comments = store.comments(&issue.id).unwrap();
        assert!(comments.iter().any(|c| c.body.contains(&format!(
            "Sub-workflow CI Resolution ({}) completed.",
            child_run.id
        ))));
    }

    #[test]
    fn claim_run_by_id_rejects_double_claim_and_reclaims_expired() {
        let store = Store::in_memory().unwrap();
        let issue = store.create_issue("Test issue", "", 1_000).unwrap();
        let run = enqueue_run(
            &store,
            &EnqueueRun {
                trigger_kind: "manual",
                issue_id: Some(&issue.id),
                agent_name: "builder",
                prompt: "do work",
                ..Default::default()
            },
            1_000,
        )
        .unwrap();

        // Invalid lease duration.
        assert!(matches!(
            claim_run_by_id(&store, &run.id, "worker-a", 0, 1_000),
            Err(WorkError::Invalid(_))
        ));
        // Missing run.
        assert!(matches!(
            claim_run_by_id(&store, "RUN-missing", "worker-a", 60, 1_000),
            Err(WorkError::NotFound(_))
        ));

        // First claim succeeds.
        let claimed = claim_run_by_id(&store, &run.id, "worker-a", 60, 1_000).unwrap();
        assert_eq!(claimed.status, RunStatus::Running);
        assert_eq!(claimed.claimed_by.as_deref(), Some("worker-a"));
        assert_eq!(claimed.lease_until, Some(1_060));
        assert_eq!(claimed.started_at, Some(1_000));

        // Second claim while active lease holds fails with Conflict.
        let err = claim_run_by_id(&store, &run.id, "worker-b", 60, 1_030).unwrap_err();
        assert!(matches!(err, WorkError::Conflict(_)));

        // Re-claim after lease expires succeeds and records comment + event.
        let reclaimed = claim_run_by_id(&store, &run.id, "worker-b", 120, 1_060).unwrap();
        assert_eq!(reclaimed.status, RunStatus::Running);
        assert_eq!(reclaimed.claimed_by.as_deref(), Some("worker-b"));
        assert_eq!(reclaimed.lease_until, Some(1_180));
        assert_eq!(reclaimed.started_at, Some(1_000));

        let comments = store.comments(&issue.id).unwrap();
        assert!(comments.iter().any(|c| {
            c.body.contains("Re-claimed run")
                && c.body.contains("worker-a")
                && c.body.contains("1060")
        }));

        // Terminal run cannot be claimed.
        cancel_run(&store, &run.id, "worker-b", 1_070).unwrap();
        let canceled_err = claim_run_by_id(&store, &run.id, "worker-c", 60, 1_080).unwrap_err();
        assert!(matches!(canceled_err, WorkError::Conflict(_)));
    }
}
