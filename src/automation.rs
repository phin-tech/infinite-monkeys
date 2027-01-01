//! Durable Run queue, cron and Plan-event Schedules, and multi-agent Plan Workflows with loop-backs,
//! Swarm fan-out/join, and cost rollups.
//!
//! Every rule that claims a Run, deduplicates a trigger, enforces `max_loops` or `budget_usd`, or advances a Workflow
//! lives here rather than in the HTTP layer, so it can be tested without a socket.

use std::collections::HashSet;

use serde::{Deserialize, Deserializer, Serialize};

use crate::checks::{self, CheckContext, CheckResult};
use crate::cost::{self, Usage};
use crate::cron::CronExpr;
use crate::db::{Db, DbError, DbRow, DbVal};
use crate::state::{
    BuiltinCheck, ProjectStatus, RunOutcome, RunStatus, ScheduleKind, StepKind, TriggerEventKind,
    WorkflowRunStatus,
};
use crate::store::{Comment, Project, ProjectPatch, Store, WorkError, parse_col, parse_opt_col};

const RUN_COLUMNS: &str = "id, trigger_kind, trigger_id, workflow_run_id, step_key, attempt, via_edge_id, \
    project_id, branch, agent_name, prompt, status, outcome, claimed_by, lease_until, model, \
    input_tokens, output_tokens, cache_read_tokens, cost_usd, comment_id, output_comment, error, \
    created_at, started_at, finished_at";

const SCHEDULE_COLUMNS: &str = "id, name, enabled, kind, cron_expr, project_id, agent_name, \
    prompt_template, webhook_url, workflow_id, event_kind, mention_filter, \
    last_run_at, next_run_at, created_by, created_at, updated_at";

const WORKFLOW_COLUMNS: &str = "id, name, description, enabled, project_id, is_default, \
    max_loops, budget_usd, created_by, created_at, updated_at, version";

const WORKFLOW_STEP_COLUMNS: &str = "id, workflow_id, step_key, name, step_kind, check_kind, sub_workflow_id, \
    agent_name, prompt_template, is_entry, pos_x, pos_y";

const WORKFLOW_EDGE_COLUMNS: &str =
    "id, workflow_id, from_step, to_step, on_outcome, set_project_status, label, max_traversals";

const WORKFLOW_RUN_COLUMNS: &str = "id, workflow_id, workflow_version, project_id, parent_workflow_run_id, \
    slice_key, slice_title, slice_prompt, branch, status, current_step, loop_count, \
    total_input_tokens, total_output_tokens, total_cache_read_tokens, total_cost_usd, \
    started_by, started_at, finished_at";

const MAX_SUB_WORKFLOW_DEPTH: usize = 5;
pub const DEFAULT_PLAN_WORKFLOW_NAME: &str = "Default Plan Workflow";

fn default_true() -> bool {
    true
}

fn default_max_loops() -> i64 {
    10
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
    pub branch: Option<String>,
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
    pub output_comment: Option<String>,
    pub error: Option<String>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct EnqueueRun<'a> {
    pub trigger_kind: &'a str,
    pub trigger_id: Option<&'a str>,
    pub workflow_run_id: Option<&'a str>,
    pub step_key: Option<&'a str>,
    pub attempt: i64,
    pub via_edge_id: Option<&'a str>,
    pub project_id: Option<&'a str>,
    pub branch: Option<&'a str>,
    pub agent_name: &'a str,
    pub prompt: &'a str,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FinishRunInput {
    pub outcome: RunOutcome,
    pub comment: Option<String>,
    pub error: Option<String>,
    #[serde(default)]
    pub usage: Usage,
    /// When true (used by MCP `finish_run`), record outcome and move to `completing`
    /// without advancing the workflow until the worker reaps the child process.
    #[serde(default)]
    pub defer_advance: bool,
    /// When true (used by `monkeys worker` on child process exit), finalize a
    /// `completing` run (preserving the agent's recorded outcome) and advance the workflow.
    #[serde(default)]
    pub worker_reaped: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FinishedRun {
    pub run: Run,
    pub comment: Option<Comment>,
    pub workflow_run: Option<WorkflowRun>,
    pub next_run: Option<Run>,
}

/// Snapshot of a `Waiting` workflow run sitting on a `StepKind::Check` step, safe to evaluate without holding `Mutex<Store>`.
#[derive(Debug, Clone)]
pub struct WaitingCheckSnapshot {
    pub workflow_run_id: String,
    pub step_key: String,
    pub check_kind: BuiltinCheck,
    pub ctx: CheckContext,
}

/// Slice specification for explicit opt-in parallel Swarming.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SwarmSliceInput {
    pub key: String,
    pub title: String,
    pub prompt: String,
    #[serde(default)]
    pub agent: Option<String>,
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
    let branch = input
        .branch
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_string)
        .or_else(|| {
            input
                .project_id
                .and_then(|pid| store.project(pid).ok())
                .and_then(|p| p.branch)
        });
    store.db().execute(
        "INSERT INTO runs (
             id, trigger_kind, trigger_id, workflow_run_id, step_key, attempt, step_order,
             via_edge_id, project_id, branch, agent_name, prompt, status, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'queued', ?13)",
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
            branch.as_deref().into(),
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
        if let Some(project_id) = run.project_id.as_deref() {
            let _ = store.comment(
                project_id,
                run.workflow_run_id.as_deref(),
                Some(run_id),
                agent,
                &note,
                now,
            )?;
        }
        store.record_event(
            run.project_id.as_deref(),
            run.workflow_run_id.as_deref(),
            Some(run_id),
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
pub fn release_run(store: &Store, run_id: &str, agent: &str, now: i64) -> Result<Run, WorkError> {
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
        updated.workflow_run_id.as_deref(),
        Some(&updated.id),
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
    let open = store
        .db()
        .query_all(&sql, &[project_id.into()], run_from_row)?;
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
            updated.workflow_run_id.as_deref(),
            Some(&updated.id),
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
        updated.workflow_run_id.as_deref(),
        Some(&updated.id),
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

/// Completes or fails a Run held by `agent`, records usage/cost and `output_comment`, posts a Plan Comment,
/// and advances its Workflow if part of one.
pub fn finish_run(
    store: &Store,
    run_id: &str,
    agent: &str,
    input: &FinishRunInput,
    now: i64,
) -> Result<FinishedRun, WorkError> {
    let run = get_run(store, run_id)?;

    // Worker reaping a run that the agent already marked `completing` via MCP:
    // preserve the agent's recorded outcome/comment/usage, transition to terminal,
    // and now advance the workflow safely after process exit.
    if run.status == RunStatus::Completing && input.worker_reaped {
        let effective_outcome = run.outcome.unwrap_or(input.outcome);
        let target_status = if effective_outcome == RunOutcome::Failed {
            RunStatus::Failed
        } else {
            RunStatus::Completed
        };
        let new_status = run.status.transition(target_status)?;
        store.db().execute(
            "UPDATE runs
             SET status = ?2,
                 lease_until = NULL,
                 finished_at = ?3
             WHERE id = ?1",
            &[run_id.into(), new_status.into(), now.into()],
        )?;
        let updated = get_run(store, run_id)?;
        store.record_event(
            updated.project_id.as_deref(),
            updated.workflow_run_id.as_deref(),
            Some(&updated.id),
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
            let feedback = updated.output_comment.as_deref();
            let (wf_run, next) =
                advance_workflow(store, wf_run_id, &updated, effective_outcome, feedback, now)?;
            (Some(wf_run), next)
        } else {
            (None, None)
        };
        return Ok(FinishedRun {
            run: updated,
            comment: None,
            workflow_run,
            next_run,
        });
    }

    let target_status = if input.defer_advance {
        RunStatus::Completing
    } else if input.outcome == RunOutcome::Failed {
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

    let output_comment = input
        .comment
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let posted_comment = match (run.project_id.as_deref(), output_comment.as_deref()) {
        (Some(project_id), Some(body)) => Some(store.comment(
            project_id,
            run.workflow_run_id.as_deref(),
            Some(run_id),
            agent,
            body,
            now,
        )?),
        _ => None,
    };
    let comment_id = posted_comment.as_ref().map(|c| c.id);

    if input.defer_advance {
        store.db().execute(
            "UPDATE runs
             SET status = ?2,
                 outcome = ?3,
                 model = ?4,
                 input_tokens = ?5,
                 output_tokens = ?6,
                 cache_read_tokens = ?7,
                 cost_usd = ?8,
                 comment_id = ?9,
                 output_comment = ?10,
                 error = ?11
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
                output_comment.as_deref().into(),
                input.error.as_deref().into(),
            ],
        )?;
        let updated = get_run(store, run_id)?;
        return Ok(FinishedRun {
            run: updated,
            comment: posted_comment,
            workflow_run: None,
            next_run: None,
        });
    }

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
             output_comment = ?10,
             error = ?11,
             finished_at = ?12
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
            output_comment.as_deref().into(),
            input.error.as_deref().into(),
            now.into(),
        ],
    )?;

    let updated = get_run(store, run_id)?;
    store.record_event(
        updated.project_id.as_deref(),
        updated.workflow_run_id.as_deref(),
        Some(&updated.id),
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
        let feedback = updated
            .output_comment
            .as_deref()
            .or_else(|| posted_comment.as_ref().map(|c| c.body.as_str()));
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
// Schedules (Cron & Plan Lifecycle Events)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Schedule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub kind: ScheduleKind,
    pub cron_expr: Option<String>,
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

/// Creates a cron or Plan lifecycle-event Schedule.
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
        input.project_id.as_deref(),
        &input.agent_name,
        workflow_id,
        input.event_kind,
        now,
    )?;

    let id = new_id("SCH");
    store.db().execute(
        "INSERT INTO schedules (
             id, name, enabled, kind, cron_expr, project_id, agent_name, prompt_template,
             webhook_url, workflow_id, event_kind, mention_filter, next_run_at,
             created_by, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15)",
        &[
            id.as_str().into(),
            input.name.as_str().into(),
            input.enabled.into(),
            input.kind.into(),
            input.cron_expr.as_deref().into(),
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
    let sql = format!("SELECT {SCHEDULE_COLUMNS} FROM schedules ORDER BY created_at ASC, id ASC");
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

/// Updates a Schedule's fields and recomputes `next_run_at` for cron schedules.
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
        Some(value) => value.as_deref().map(str::trim).filter(|v| !v.is_empty()),
        None => current.workflow_id.as_deref(),
    };
    let event_kind = match &patch.event_kind {
        Some(value) => *value,
        None => current.event_kind,
    };
    let mention_filter = match &patch.mention_filter {
        Some(value) => value.as_deref().map(str::trim).filter(|v| !v.is_empty()),
        None => current.mention_filter.as_deref(),
    };

    let next_run_at = validate_schedule_fields(
        store,
        name,
        enabled,
        current.kind,
        cron_expr,
        project_id,
        agent_name,
        workflow_id,
        event_kind,
        now,
    )?;

    store.db().execute(
        "UPDATE schedules SET
             name = ?2, enabled = ?3, cron_expr = ?4, project_id = ?5, agent_name = ?6,
             prompt_template = ?7, webhook_url = ?8, workflow_id = ?9, event_kind = ?10,
             mention_filter = ?11, next_run_at = ?12, updated_at = ?13
         WHERE id = ?1",
        &[
            id.into(),
            name.into(),
            enabled.into(),
            cron_expr.into(),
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

/// Deletes a Schedule by id.
pub fn delete_schedule(store: &Store, id: &str) -> Result<(), WorkError> {
    let changed = store
        .db()
        .execute("DELETE FROM schedules WHERE id = ?1", &[id.into()])?;
    if changed == 0 {
        return Err(WorkError::NotFound(id.to_string()));
    }
    Ok(())
}

/// Manually fires a Schedule immediately, starting its Workflow on `project_id` or enqueuing a Run.
pub fn trigger_schedule(
    store: &Store,
    id: &str,
    project_id_override: Option<&str>,
    actor: &str,
    now: i64,
) -> Result<(Run, Option<String>), WorkError> {
    let schedule = get_schedule(store, id)?;
    let target_project = project_id_override.or(schedule.project_id.as_deref());
    let run = if let Some(wf_id) = schedule
        .workflow_id
        .as_deref()
        .filter(|v| !v.trim().is_empty())
    {
        let pid = target_project.ok_or_else(|| {
            WorkError::Invalid(format!(
                "schedule {id} targets workflow {wf_id} and requires a project_id"
            ))
        })?;
        let (_wf_run, run) = start_workflow(store, wf_id, pid, actor, now)?;
        run
    } else {
        let project = target_project.and_then(|pid| store.project(pid).ok());
        let prompt = match project.as_ref() {
            Some(p) => render_prompt(&schedule.prompt_template, p, None),
            None => schedule.prompt_template.clone(),
        };
        enqueue_run(
            store,
            &EnqueueRun {
                trigger_kind: "manual",
                trigger_id: Some(&schedule.id),
                project_id: target_project,
                agent_name: &schedule.agent_name,
                prompt: &prompt,
                ..EnqueueRun::default()
            },
            now,
        )?
    };
    store.db().execute(
        "UPDATE schedules SET last_run_at = ?2, updated_at = ?2 WHERE id = ?1",
        &[schedule.id.as_str().into(), now.into()],
    )?;
    store.record_event(
        target_project,
        run.workflow_run_id.as_deref(),
        Some(&run.id),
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

/// Lists Runs triggered by a Schedule, newest first.
pub fn runs_for_schedule(store: &Store, schedule_id: &str) -> Result<Vec<Run>, WorkError> {
    get_schedule(store, schedule_id)?;
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM runs
         WHERE trigger_id = ?1 AND trigger_kind IN ('cron', 'event', 'manual')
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
        store.db().execute(
            "UPDATE schedules SET last_run_at = ?2, next_run_at = ?3, updated_at = ?2 WHERE id = ?1",
            &[schedule.id.as_str().into(), now.into(), next_run_at.into()],
        )?;

        if let Some(wf_id) = schedule
            .workflow_id
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            if let Some(pid) = schedule.project_id.as_deref()
                && !has_active_workflow_run(store, wf_id, pid)?
            {
                let (wf_run, run) = start_workflow(store, wf_id, pid, "scheduler", now)?;
                store.record_event(
                    Some(pid),
                    Some(&wf_run.id),
                    Some(&run.id),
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

        let project = schedule
            .project_id
            .as_deref()
            .and_then(|pid| store.project(pid).ok());
        let prompt = match project.as_ref() {
            Some(p) => render_prompt(&schedule.prompt_template, p, None),
            None => schedule.prompt_template.clone(),
        };
        let run = enqueue_run(
            store,
            &EnqueueRun {
                trigger_kind: "cron",
                trigger_id: Some(&schedule.id),
                project_id: schedule.project_id.as_deref(),
                agent_name: &schedule.agent_name,
                prompt: &prompt,
                ..EnqueueRun::default()
            },
            now,
        )?;
        store.record_event(
            schedule.project_id.as_deref(),
            None,
            Some(&run.id),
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

/// Evaluates enabled `event` Schedules for a Plan lifecycle event.
fn fire_plan_event_schedules(
    store: &Store,
    event_kind: TriggerEventKind,
    project_id: &str,
    actor: &str,
    now: i64,
) -> Result<Vec<(Run, Option<String>)>, WorkError> {
    let sql = format!(
        "SELECT {SCHEDULE_COLUMNS} FROM schedules
         WHERE enabled = 1 AND kind = 'event' AND event_kind = ?1
         ORDER BY created_at ASC, id ASC"
    );
    let schedules = store
        .db()
        .query_all(&sql, &[event_kind.into()], schedule_from_row)?;
    let project = store.project(project_id)?;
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
            if has_active_workflow_run(store, wf_id, project_id)? {
                continue;
            }
            let (wf_run, run) = start_workflow(store, wf_id, project_id, actor, now)?;
            store.db().execute(
                "UPDATE schedules SET last_run_at = ?2, updated_at = ?2 WHERE id = ?1",
                &[schedule.id.as_str().into(), now.into()],
            )?;
            store.record_event(
                Some(project_id),
                Some(&wf_run.id),
                Some(&run.id),
                actor,
                "schedule_triggered",
                &serde_json::json!({
                    "schedule_id": schedule.id,
                    "workflow_id": wf_id,
                    "workflow_run_id": wf_run.id,
                    "run_id": run.id,
                    "trigger": "event",
                    "event_kind": event_kind,
                }),
                now,
            )?;
            enqueued.push((run, schedule.webhook_url));
            continue;
        }
        if schedule.agent_name.trim().is_empty() {
            continue;
        }
        let prompt = render_prompt(&schedule.prompt_template, &project, None);
        let run = enqueue_run(
            store,
            &EnqueueRun {
                trigger_kind: "event",
                trigger_id: Some(&schedule.id),
                project_id: Some(project_id),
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
            Some(project_id),
            None,
            Some(&run.id),
            actor,
            "schedule_triggered",
            &serde_json::json!({
                "schedule_id": schedule.id,
                "run_id": run.id,
                "trigger": "event",
                "event_kind": event_kind,
            }),
            now,
        )?;
        enqueued.push((run, schedule.webhook_url));
    }
    Ok(enqueued)
}

pub fn on_plan_approved(
    store: &Store,
    project_id: &str,
    actor: &str,
    now: i64,
) -> Result<Vec<(Run, Option<String>)>, WorkError> {
    store.record_event(
        Some(project_id),
        None,
        None,
        actor,
        "plan_approved",
        &serde_json::json!({ "project_id": project_id }),
        now,
    )?;
    fire_plan_event_schedules(
        store,
        TriggerEventKind::PlanApproved,
        project_id,
        actor,
        now,
    )
}

pub fn on_plan_changes_requested(
    store: &Store,
    project_id: &str,
    actor: &str,
    now: i64,
) -> Result<Vec<(Run, Option<String>)>, WorkError> {
    store.record_event(
        Some(project_id),
        None,
        None,
        actor,
        "plan_changes_requested",
        &serde_json::json!({ "project_id": project_id }),
        now,
    )?;
    fire_plan_event_schedules(
        store,
        TriggerEventKind::PlanChangesRequested,
        project_id,
        actor,
        now,
    )
}

pub fn on_plan_completed(
    store: &Store,
    project_id: &str,
    actor: &str,
    now: i64,
) -> Result<Vec<(Run, Option<String>)>, WorkError> {
    store.record_event(
        Some(project_id),
        None,
        None,
        actor,
        "plan_completed",
        &serde_json::json!({ "project_id": project_id }),
        now,
    )?;
    fire_plan_event_schedules(
        store,
        TriggerEventKind::PlanCompleted,
        project_id,
        actor,
        now,
    )
}

/// Evaluates enabled `event` Schedules for `comment_created`, guarding against self-loops and matching `mention_filter`.
pub fn on_comment_created(
    store: &Store,
    project: &Project,
    comment: &Comment,
    actor: &str,
    now: i64,
) -> Result<Vec<(Run, Option<String>)>, WorkError> {
    store.record_event(
        Some(&project.id),
        comment.workflow_run_id.as_deref(),
        comment.run_id.as_deref(),
        actor,
        "comment_created",
        &serde_json::json!({
            "project_id": project.id,
            "comment_id": comment.id,
            "agent": comment.agent,
        }),
        now,
    )?;
    let sql = format!(
        "SELECT {SCHEDULE_COLUMNS} FROM schedules
         WHERE enabled = 1 AND kind = 'event' AND event_kind = 'comment_created'
         ORDER BY created_at ASC, id ASC"
    );
    let schedules = store.db().query_all(&sql, &[], schedule_from_row)?;
    let comment_lower = comment.body.to_lowercase();
    let mut enqueued = Vec::new();

    for schedule in schedules {
        if !matches_project(&schedule, Some(&project.id)) {
            continue;
        }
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
            if has_active_workflow_run(store, wf_id, &project.id)? {
                continue;
            }
            let (wf_run, mut run) = start_workflow(store, wf_id, &project.id, actor, now)?;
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
                Some(&project.id),
                Some(&wf_run.id),
                Some(&run.id),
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
        let base_prompt = render_prompt(&schedule.prompt_template, project, None);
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
                project_id: Some(&project.id),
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
            Some(&project.id),
            None,
            Some(&run.id),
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
// Multi-Agent Plan Workflows
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Workflow {
    pub id: String,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub project_id: Option<String>,
    pub is_default: bool,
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
    pub set_project_status: Option<ProjectStatus>,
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
    pub project_id: String,
    pub parent_workflow_run_id: Option<String>,
    pub slice_key: Option<String>,
    pub slice_title: Option<String>,
    pub slice_prompt: Option<String>,
    pub branch: Option<String>,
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
    #[serde(default)]
    pub set_project_status: Option<ProjectStatus>,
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
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default = "default_max_loops")]
    pub max_loops: i64,
    #[serde(default)]
    pub budget_usd: Option<f64>,
    pub steps: Vec<WorkflowStepInput>,
    #[serde(default)]
    pub edges: Vec<WorkflowEdgeInput>,
}

/// Ensures the server's 6-step **Default Plan Workflow** exists and returns it.
///
/// Graph: `implement` ↔ `code_review` → `create_pr` → `ci_and_pr_gate` ↔ `fix_pr` → `merge` (Plan status = `completed`).
pub fn ensure_default_plan_workflow(store: &Store, now: i64) -> Result<WorkflowDetail, WorkError> {
    if let Some(existing) = store.db().query_opt(
        &format!(
            "SELECT {WORKFLOW_COLUMNS} FROM workflows
             WHERE is_default = 1 OR name = ?1
             ORDER BY is_default DESC, created_at ASC
             LIMIT 1"
        ),
        &[DEFAULT_PLAN_WORKFLOW_NAME.into()],
        workflow_from_row,
    )? {
        let steps = load_workflow_steps(store, &existing.id)?;
        let edges = load_workflow_edges(store, &existing.id)?;
        return Ok(WorkflowDetail {
            workflow: existing,
            steps,
            edges,
        });
    }

    let input = WorkflowInput {
        name: DEFAULT_PLAN_WORKFLOW_NAME.to_string(),
        description: "Default end-to-end Plan workflow: implement, code review, open PR, CI/conflict/review gate, fix PR, and merge.".to_string(),
        enabled: true,
        project_id: None,
        is_default: true,
        max_loops: 10,
        budget_usd: None,
        steps: vec![
            WorkflowStepInput {
                step_key: "implement".to_string(),
                name: "Implement".to_string(),
                step_kind: StepKind::Agent,
                check_kind: None,
                sub_workflow_id: None,
                agent_name: "build".to_string(),
                prompt_template: "Implement the approved Plan specification for **{{project.name}}** (`{{project.id}}`) on branch `{{project.branch}}` (base `{{project.default_branch}}`).\n\n{{slice.prompt}}\n\n### Specification (v{{project.spec_version}})\n{{project.spec}}\n\nRun tests and linters, commit your changes, and call `finish_run` with `outcome=\"done\"` and a concise summary.".to_string(),
                is_entry: true,
                pos_x: 0.0,
                pos_y: 0.0,
            },
            WorkflowStepInput {
                step_key: "code_review".to_string(),
                name: "Code Review".to_string(),
                step_kind: StepKind::Agent,
                check_kind: None,
                sub_workflow_id: None,
                agent_name: "code_review".to_string(),
                prompt_template: "Review branch `{{project.branch}}` against `origin/{{project.default_branch}}` for Plan **{{project.name}}** (`{{project.id}}`).\n\nRun `git diff origin/{{project.default_branch}}...HEAD` and verify against the spec:\n\n{{project.spec}}\n\nCall `finish_run` with `outcome=\"approved\"` if ready, or `outcome=\"changes_requested\"` with specific actionable feedback.".to_string(),
                is_entry: false,
                pos_x: 240.0,
                pos_y: 0.0,
            },
            WorkflowStepInput {
                step_key: "create_pr".to_string(),
                name: "Create PR".to_string(),
                step_kind: StepKind::Check,
                check_kind: Some(BuiltinCheck::CreatePr),
                sub_workflow_id: None,
                agent_name: String::new(),
                prompt_template: String::new(),
                is_entry: false,
                pos_x: 480.0,
                pos_y: 0.0,
            },
            WorkflowStepInput {
                step_key: "ci_and_pr_gate".to_string(),
                name: "CI & PR Gate".to_string(),
                step_kind: StepKind::Check,
                check_kind: Some(BuiltinCheck::PrGate),
                sub_workflow_id: None,
                agent_name: String::new(),
                prompt_template: String::new(),
                is_entry: false,
                pos_x: 720.0,
                pos_y: 0.0,
            },
            WorkflowStepInput {
                step_key: "fix_pr".to_string(),
                name: "Fix PR".to_string(),
                step_kind: StepKind::Agent,
                check_kind: None,
                sub_workflow_id: None,
                agent_name: "build".to_string(),
                prompt_template: "Remediate PR {{project.pr_url}} on branch `{{project.branch}}` (base `{{project.default_branch}}`).\n\nFetch `origin/{{project.default_branch}}`, rebase if conflicted, fix CI failures or review comments reported below, verify tests, commit, and call `finish_run` with `outcome=\"done\"`.".to_string(),
                is_entry: false,
                pos_x: 720.0,
                pos_y: 180.0,
            },
            WorkflowStepInput {
                step_key: "merge".to_string(),
                name: "Merge PR".to_string(),
                step_kind: StepKind::Check,
                check_kind: Some(BuiltinCheck::MergePr),
                sub_workflow_id: None,
                agent_name: String::new(),
                prompt_template: String::new(),
                is_entry: false,
                pos_x: 960.0,
                pos_y: 0.0,
            },
        ],
        edges: vec![
            WorkflowEdgeInput {
                from_step: "implement".to_string(),
                to_step: Some("code_review".to_string()),
                on_outcome: RunOutcome::Done,
                set_project_status: None,
                label: "done".to_string(),
                max_traversals: None,
            },
            WorkflowEdgeInput {
                from_step: "code_review".to_string(),
                to_step: Some("implement".to_string()),
                on_outcome: RunOutcome::ChangesRequested,
                set_project_status: None,
                label: "changes requested".to_string(),
                max_traversals: Some(3),
            },
            WorkflowEdgeInput {
                from_step: "code_review".to_string(),
                to_step: Some("create_pr".to_string()),
                on_outcome: RunOutcome::Approved,
                set_project_status: None,
                label: "approved".to_string(),
                max_traversals: None,
            },
            WorkflowEdgeInput {
                from_step: "create_pr".to_string(),
                to_step: Some("ci_and_pr_gate".to_string()),
                on_outcome: RunOutcome::Done,
                set_project_status: None,
                label: "done".to_string(),
                max_traversals: None,
            },
            WorkflowEdgeInput {
                from_step: "ci_and_pr_gate".to_string(),
                to_step: Some("fix_pr".to_string()),
                on_outcome: RunOutcome::ChangesRequested,
                set_project_status: None,
                label: "fix".to_string(),
                max_traversals: Some(5),
            },
            WorkflowEdgeInput {
                from_step: "fix_pr".to_string(),
                to_step: Some("ci_and_pr_gate".to_string()),
                on_outcome: RunOutcome::Done,
                set_project_status: None,
                label: "recheck".to_string(),
                max_traversals: None,
            },
            WorkflowEdgeInput {
                from_step: "ci_and_pr_gate".to_string(),
                to_step: Some("merge".to_string()),
                on_outcome: RunOutcome::Approved,
                set_project_status: None,
                label: "clean".to_string(),
                max_traversals: None,
            },
            WorkflowEdgeInput {
                from_step: "merge".to_string(),
                to_step: Some("ci_and_pr_gate".to_string()),
                on_outcome: RunOutcome::ChangesRequested,
                set_project_status: None,
                label: "sha race".to_string(),
                max_traversals: Some(3),
            },
            WorkflowEdgeInput {
                from_step: "merge".to_string(),
                to_step: None,
                on_outcome: RunOutcome::Done,
                set_project_status: Some(ProjectStatus::Completed),
                label: "merged".to_string(),
                max_traversals: None,
            },
        ],
    };

    create_workflow(store, &input, "system", now)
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
        if input.is_default {
            tx.execute(
                "UPDATE workflows SET is_default = 0 WHERE is_default = 1",
                &[],
            )?;
        }
        tx.execute(
            "INSERT INTO workflows (
                 id, name, description, enabled, project_id, is_default,
                 max_loops, budget_usd, created_by, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
            &[
                id.as_str().into(),
                input.name.as_str().into(),
                input.description.as_str().into(),
                input.enabled.into(),
                input.project_id.as_deref().into(),
                input.is_default.into(),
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
    let snapshot_json = serde_json::to_string(detail).map_err(|err| {
        WorkError::Invalid(format!("failed to serialize workflow revision: {err}"))
    })?;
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
    let sql = format!(
        "SELECT {WORKFLOW_COLUMNS} FROM workflows ORDER BY is_default DESC, created_at, id"
    );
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
        if input.is_default {
            tx.execute(
                "UPDATE workflows SET is_default = 0 WHERE is_default = 1 AND id != ?1",
                &[id.into()],
            )?;
        }
        tx.execute(
            "UPDATE workflows SET
                 name = ?2, description = ?3, enabled = ?4, project_id = ?5,
                 is_default = ?6, max_loops = ?7, budget_usd = ?8, updated_at = ?9,
                 version = version + 1
             WHERE id = ?1",
            &[
                id.into(),
                input.name.as_str().into(),
                input.description.as_str().into(),
                input.enabled.into(),
                input.project_id.as_deref().into(),
                input.is_default.into(),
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

/// Ensures `project` has a canonical branch assigned (`plan/<project_id_lower>` by default).
pub fn ensure_project_branch(
    store: &Store,
    project: &Project,
    now: i64,
) -> Result<Project, WorkError> {
    if project
        .branch
        .as_deref()
        .is_some_and(|b| !b.trim().is_empty())
    {
        return Ok(project.clone());
    }
    let default_branch_name = format!("plan/{}", project.id.to_ascii_lowercase());
    store.update_project(
        &project.id,
        &ProjectPatch {
            branch: Some(Some(default_branch_name)),
            ..ProjectPatch::default()
        },
        now,
    )
}

/// Starts a Workflow execution directly on a Plan (`project_id`).
pub fn start_workflow(
    store: &Store,
    workflow_id: &str,
    project_id: &str,
    actor: &str,
    now: i64,
) -> Result<(WorkflowRun, Run), WorkError> {
    let project = store.project(project_id)?;
    let project = ensure_project_branch(store, &project, now)?;
    start_workflow_internal(
        store,
        workflow_id,
        &project,
        None,
        None,
        project.branch.as_deref(),
        None,
        actor,
        now,
    )
}

/// Spawns parallel child `WorkflowRun`s for explicit opt-in Swarming under a parent `WorkflowRun`.
pub fn swarm_plan(
    store: &Store,
    project_id: &str,
    slices: &[SwarmSliceInput],
    slice_workflow_id: Option<&str>,
    actor: &str,
    now: i64,
) -> Result<(WorkflowRun, Vec<WorkflowRun>), WorkError> {
    if slices.is_empty() {
        return Err(WorkError::Invalid(
            "swarm requires at least one slice".to_string(),
        ));
    }
    let mut seen_keys = HashSet::with_capacity(slices.len());
    for slice in slices {
        let key = slice.key.trim();
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(WorkError::Invalid(format!(
                "invalid swarm slice key '{}': must match [a-zA-Z0-9_-]+",
                slice.key
            )));
        }
        if !seen_keys.insert(key.to_ascii_lowercase()) {
            return Err(WorkError::Invalid(format!(
                "duplicate swarm slice key '{}'",
                slice.key
            )));
        }
    }

    let project = store.project(project_id)?;
    let project = ensure_project_branch(store, &project, now)?;
    let wf_id = match slice_workflow_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(project.workflow_id.as_deref())
    {
        Some(id) => {
            get_workflow(store, id)?;
            id.to_string()
        }
        None => ensure_default_plan_workflow(store, now)?.workflow.id,
    };

    let parent_wf_id = new_id("WFR");
    store.db().execute(
        "INSERT INTO workflow_runs (
             id, workflow_id, workflow_version, project_id, branch, status, current_step, loop_count,
             started_by, started_at
         ) VALUES (?1, ?2, (SELECT version FROM workflows WHERE id = ?2), ?3, ?4, 'waiting', 'swarm', 0, ?5, ?6)",
        &[
            parent_wf_id.as_str().into(),
            wf_id.as_str().into(),
            project.id.as_str().into(),
            project.branch.as_deref().into(),
            actor.into(),
            now.into(),
        ],
    )?;

    let children =
        spawn_swarm_children(store, &parent_wf_id, &project, &wf_id, slices, actor, now)?;
    store.record_event(
        Some(&project.id),
        Some(&parent_wf_id),
        None,
        actor,
        "swarm_started",
        &serde_json::json!({
            "parent_workflow_run_id": parent_wf_id,
            "slice_count": children.len(),
            "slice_workflow_id": wf_id,
        }),
        now,
    )?;
    Ok((get_workflow_run_row(store, &parent_wf_id)?, children))
}

fn spawn_swarm_children(
    store: &Store,
    parent_wf_run_id: &str,
    project: &Project,
    slice_workflow_id: &str,
    slices: &[SwarmSliceInput],
    actor: &str,
    now: i64,
) -> Result<Vec<WorkflowRun>, WorkError> {
    let mut children = Vec::with_capacity(slices.len());
    for slice in slices {
        let slice_branch = format!(
            "plan/{}/{}",
            project.id.to_ascii_lowercase(),
            slice.key.trim().to_ascii_lowercase()
        );
        let agent_override = slice
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let (child_wf_run, _first_run) = start_workflow_internal(
            store,
            slice_workflow_id,
            project,
            Some(parent_wf_run_id),
            Some(slice),
            Some(&slice_branch),
            agent_override,
            actor,
            now,
        )?;
        children.push(child_wf_run);
    }
    Ok(children)
}

#[allow(clippy::too_many_arguments)]
fn start_workflow_internal(
    store: &Store,
    workflow_id: &str,
    project: &Project,
    parent_workflow_run_id: Option<&str>,
    slice: Option<&SwarmSliceInput>,
    branch_override: Option<&str>,
    agent_override: Option<&str>,
    actor: &str,
    now: i64,
) -> Result<(WorkflowRun, Run), WorkError> {
    let detail = get_workflow(store, workflow_id)?;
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

    let branch = branch_override
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_string)
        .or_else(|| project.branch.clone());

    let wf_run_id = new_id("WFR");
    store.db().execute(
        "INSERT INTO workflow_runs (
             id, workflow_id, workflow_version, project_id, parent_workflow_run_id,
             slice_key, slice_title, slice_prompt, branch,
             status, current_step, loop_count, started_by, started_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'running', ?10, 0, ?11, ?12)",
        &[
            wf_run_id.as_str().into(),
            workflow_id.into(),
            detail.workflow.version.into(),
            project.id.as_str().into(),
            parent_workflow_run_id.into(),
            slice.map(|s| s.key.as_str()).into(),
            slice.map(|s| s.title.as_str()).into(),
            slice.map(|s| s.prompt.as_str()).into(),
            branch.as_deref().into(),
            entry.step_key.as_str().into(),
            actor.into(),
            now.into(),
        ],
    )?;

    store.record_event(
        Some(&project.id),
        Some(&wf_run_id),
        None,
        actor,
        "workflow_started",
        &serde_json::json!({
            "workflow_id": workflow_id,
            "workflow_run_id": wf_run_id,
            "parent_workflow_run_id": parent_workflow_run_id,
            "step_key": entry.step_key,
            "branch": branch,
            "slice_key": slice.map(|s| s.key.as_str()),
        }),
        now,
    )?;

    if entry.step_kind == StepKind::Check {
        let (wf_run, next_run, check_run) =
            execute_check_step(store, &wf_run_id, entry, None, 0, now)?;
        return Ok((wf_run, next_run.unwrap_or(check_run)));
    }

    if entry.step_kind == StepKind::SubWorkflow {
        let (wf_run, next_run, child_run) =
            execute_sub_workflow_step(store, &wf_run_id, entry, None, 0, actor, now)?;
        return Ok((wf_run, next_run.unwrap_or(child_run)));
    }

    if entry.step_kind == StepKind::Swarm {
        let wf_run = park_at_waiting(store, &wf_run_id, &entry.step_key, 0, now)?;
        let marker_run = record_marker_run(
            store,
            &wf_run,
            &entry.step_key,
            None,
            "swarm",
            "Waiting for swarm slice definitions",
            now,
        )?;
        return Ok((wf_run, marker_run));
    }

    let wf_run = get_workflow_run_row(store, &wf_run_id)?;
    let prompt = render_prompt(&entry.prompt_template, project, Some(&wf_run));
    let resolved_agent = resolve_step_agent(store, entry, project, agent_override);
    let run = enqueue_run(
        store,
        &EnqueueRun {
            trigger_kind: "workflow",
            trigger_id: Some(workflow_id),
            workflow_run_id: Some(&wf_run_id),
            step_key: Some(&entry.step_key),
            attempt: 1,
            via_edge_id: None,
            project_id: Some(&project.id),
            branch: branch.as_deref(),
            agent_name: &resolved_agent,
            prompt: &prompt,
        },
        now,
    )?;

    Ok((wf_run, run))
}

/// Lists Workflow runs newest first, optionally filtered by `project_id`, `workflow_id`, and/or `status`.
pub fn list_workflow_runs(
    store: &Store,
    project_id: Option<&str>,
    workflow_id: Option<&str>,
    status: Option<WorkflowRunStatus>,
) -> Result<Vec<WorkflowRun>, WorkError> {
    let mut clauses = Vec::new();
    let mut values: Vec<DbVal> = Vec::new();
    if let Some(pid) = project_id {
        values.push(pid.into());
        clauses.push(format!("project_id = ?{}", values.len()));
    }
    if let Some(wf_id) = workflow_id {
        values.push(wf_id.into());
        clauses.push(format!("workflow_id = ?{}", values.len()));
    }
    if let Some(st) = status {
        values.push(st.into());
        clauses.push(format!("status = ?{}", values.len()));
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

/// Returns the most recent active (`running`, `waiting`, `paused_*`) WorkflowRun for a Plan, if any.
pub fn active_workflow_run_for_project(
    store: &Store,
    project_id: &str,
) -> Result<Option<WorkflowRun>, WorkError> {
    let sql = format!(
        "SELECT {WORKFLOW_RUN_COLUMNS} FROM workflow_runs
         WHERE project_id = ?1
           AND parent_workflow_run_id IS NULL
           AND status IN ('running', 'waiting', 'paused_max_loops', 'paused_budget')
         ORDER BY started_at DESC, id DESC
         LIMIT 1"
    );
    Ok(store
        .db()
        .query_opt(&sql, &[project_id.into()], workflow_run_from_row)?)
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

/// Returns child `WorkflowRun`s belonging to a parent (Swarm or SubWorkflow).
pub fn child_workflow_runs(
    store: &Store,
    parent_workflow_run_id: &str,
) -> Result<Vec<WorkflowRun>, WorkError> {
    let sql = format!(
        "SELECT {WORKFLOW_RUN_COLUMNS} FROM workflow_runs
         WHERE parent_workflow_run_id = ?1
         ORDER BY started_at ASC, id ASC"
    );
    Ok(store.db().query_all(
        &sql,
        &[parent_workflow_run_id.into()],
        workflow_run_from_row,
    )?)
}

/// Snapshots all `Waiting` workflow runs whose `current_step` is a `StepKind::Check` step.
pub fn list_waiting_check_runs(store: &Store) -> Result<Vec<WaitingCheckSnapshot>, WorkError> {
    let rows = store.db().query_all(
        "SELECT wr.id, wr.project_id, wr.branch, ws.step_key, ws.check_kind
         FROM workflow_runs wr
         JOIN workflow_steps ws
           ON ws.workflow_id = wr.workflow_id
          AND ws.step_key = wr.current_step
         WHERE wr.status = 'waiting'
           AND ws.step_kind = 'check'
           AND ws.check_kind IS NOT NULL",
        &[],
        |row| {
            Ok((
                row.get_string(0)?,
                row.get_string(1)?,
                row.get_opt_string(2)?,
                row.get_string(3)?,
                parse_col(BuiltinCheck::parse(&row.get_string(4)?))?,
            ))
        },
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for (workflow_run_id, project_id, branch, step_key, check_kind) in rows {
        if let Ok(project) = store.project(&project_id) {
            out.push(WaitingCheckSnapshot {
                workflow_run_id,
                step_key,
                check_kind,
                ctx: CheckContext::from_project(&project, branch.as_deref()),
            });
        }
    }
    Ok(out)
}

/// Applies the result of a lock-free check poll only if the workflow run is still `Waiting` at the same step.
pub fn apply_check_poll_result(
    store: &Store,
    snap: &WaitingCheckSnapshot,
    result: CheckResult,
    now: i64,
) -> Result<bool, WorkError> {
    let CheckResult::Outcome {
        outcome,
        comment,
        pr_url,
    } = result
    else {
        return Ok(false);
    };

    let wf_run = match get_workflow_run_row(store, &snap.workflow_run_id) {
        Ok(wf) => wf,
        Err(WorkError::NotFound(_)) => return Ok(false),
        Err(err) => return Err(err),
    };
    if wf_run.status != WorkflowRunStatus::Waiting
        || wf_run.current_step.as_deref() != Some(snap.step_key.as_str())
    {
        return Ok(false);
    }

    let actor = "builtin-check";
    if let Some(url) = pr_url {
        store.update_project_by(
            &wf_run.project_id,
            &ProjectPatch {
                pr_url: Some(Some(url)),
                ..ProjectPatch::default()
            },
            actor,
            now,
        )?;
    }

    let posted_comment = if !comment.trim().is_empty() {
        Some(store.comment(
            &wf_run.project_id,
            Some(&wf_run.id),
            None,
            actor,
            &comment,
            now,
        )?)
    } else {
        None
    };

    let attempt = max_attempt_for_step(store, &wf_run.id, &snap.step_key)? + 1;
    let step_order = next_step_order(store, &wf_run.id)?;
    let run_id = new_id("RUN");
    store.db().execute(
        "INSERT INTO runs (
             id, trigger_kind, trigger_id, workflow_run_id, step_key, attempt, step_order,
             project_id, branch, agent_name, prompt, status, outcome,
             cost_usd, comment_id, output_comment, created_at, started_at, finished_at
         ) VALUES (?1, 'builtin_check', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'completed', ?11, 0.0, ?12, ?13, ?14, ?14, ?14)",
        &[
            run_id.as_str().into(),
            wf_run.workflow_id.as_str().into(),
            wf_run.id.as_str().into(),
            snap.step_key.as_str().into(),
            attempt.into(),
            step_order.into(),
            wf_run.project_id.as_str().into(),
            wf_run.branch.as_deref().into(),
            actor.into(),
            snap.check_kind.as_str().into(),
            outcome.into(),
            posted_comment.as_ref().map(|c| c.id).into(),
            (!comment.trim().is_empty()).then_some(comment.as_str()).into(),
            now.into(),
        ],
    )?;

    let running_status = wf_run.status.transition(WorkflowRunStatus::Running)?;
    store.db().execute(
        "UPDATE workflow_runs SET status = ?2, finished_at = NULL WHERE id = ?1",
        &[wf_run.id.as_str().into(), running_status.into()],
    )?;

    route_workflow_edge(
        store,
        &wf_run.id,
        &snap.step_key,
        outcome,
        actor,
        Some(&comment),
        now,
    )?;
    Ok(true)
}

/// Returns the latest top-level `WorkflowRun` for `project_id` if it is in a resumable state
/// (`paused`, `paused_max_loops`, `paused_budget`, or `failed`).
pub fn resumable_workflow_run_for_project(
    store: &Store,
    project_id: &str,
) -> Result<Option<WorkflowRun>, WorkError> {
    let latest = store.db().query_opt(
        &format!(
            "SELECT {WORKFLOW_RUN_COLUMNS} FROM workflow_runs
             WHERE project_id = ?1 AND parent_workflow_run_id IS NULL
             ORDER BY started_at DESC, id DESC
             LIMIT 1"
        ),
        &[project_id.into()],
        workflow_run_from_row,
    )?;
    Ok(latest.filter(|wf| {
        matches!(
            wf.status,
            WorkflowRunStatus::Paused
                | WorkflowRunStatus::PausedMaxLoops
                | WorkflowRunStatus::PausedBudget
                | WorkflowRunStatus::Failed
        )
    }))
}

/// Pauses an active (`running` or `waiting`) Workflow run at its `current_step`,
/// canceling any in-flight step runs so it can be durably resumed later.
pub fn pause_workflow_run(
    store: &Store,
    id: &str,
    actor: &str,
    now: i64,
) -> Result<WorkflowRun, WorkError> {
    let wf_run = get_workflow_run_row(store, id)?;
    let next_status = wf_run.status.transition(WorkflowRunStatus::Paused)?;
    store.db().execute(
        "UPDATE workflow_runs SET status = ?2 WHERE id = ?1",
        &[id.into(), next_status.into()],
    )?;
    store.db().execute(
        "UPDATE runs
         SET status = 'canceled', lease_until = NULL, finished_at = ?2
         WHERE workflow_run_id = ?1 AND status IN ('queued', 'running', 'completing')",
        &[id.into(), now.into()],
    )?;
    store.record_event(
        Some(&wf_run.project_id),
        Some(id),
        None,
        actor,
        "workflow_paused",
        &serde_json::json!({
            "workflow_id": wf_run.workflow_id,
            "workflow_run_id": id,
            "step_key": wf_run.current_step,
        }),
        now,
    )?;
    get_workflow_run_row(store, id)
}

/// Resumes a `paused`, `paused_max_loops`, `paused_budget`, or `failed` Workflow run
/// by re-executing its `current_step`.
pub fn resume_workflow_run(
    store: &Store,
    id: &str,
    actor: &str,
    now: i64,
) -> Result<(WorkflowRun, Run), WorkError> {
    let wf_run = get_workflow_run_row(store, id)?;
    if !matches!(
        wf_run.status,
        WorkflowRunStatus::Paused
            | WorkflowRunStatus::PausedMaxLoops
            | WorkflowRunStatus::PausedBudget
            | WorkflowRunStatus::Failed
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

    let project = store.project(&wf_run.project_id)?;

    // Move to Running before executing Check/SubWorkflow/Agent so transitions succeed.
    store.db().execute(
        "UPDATE workflow_runs
         SET status = ?3, current_step = ?2, finished_at = NULL
         WHERE id = ?1",
        &[id.into(), step.step_key.as_str().into(), next_status.into()],
    )?;

    store.record_event(
        Some(&project.id),
        Some(id),
        None,
        actor,
        "workflow_resumed",
        &serde_json::json!({
            "workflow_id": wf_run.workflow_id,
            "workflow_run_id": id,
            "step_key": step.step_key,
        }),
        now,
    )?;

    if step.step_kind == StepKind::Check {
        let (updated_wf_run, next_run, check_run) =
            execute_check_step(store, id, step, None, wf_run.loop_count, now)?;
        return Ok((updated_wf_run, next_run.unwrap_or(check_run)));
    }

    if step.step_kind == StepKind::SubWorkflow {
        let (updated_wf_run, next_run, child_run) =
            execute_sub_workflow_step(store, id, step, None, wf_run.loop_count, actor, now)?;
        return Ok((updated_wf_run, next_run.unwrap_or(child_run)));
    }

    let attempt = max_attempt_for_step(store, id, &step.step_key)? + 1;
    let prompt = render_prompt(&step.prompt_template, &project, Some(&wf_run));
    let resolved_agent = resolve_step_agent(store, step, &project, None);

    let run = enqueue_run(
        store,
        &EnqueueRun {
            trigger_kind: "workflow",
            trigger_id: Some(&wf_run.workflow_id),
            workflow_run_id: Some(id),
            step_key: Some(&step.step_key),
            attempt,
            via_edge_id: None,
            project_id: Some(&project.id),
            branch: wf_run.branch.as_deref(),
            agent_name: &resolved_agent,
            prompt: &prompt,
        },
        now,
    )?;

    Ok((get_workflow_run_row(store, id)?, run))
}

/// Cancels an active or paused Workflow run, its queued/running step Runs, and any active child WorkflowRuns.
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
    // Cancel active child workflow runs (e.g., swarm slices).
    for child in child_workflow_runs(store, id)? {
        if matches!(
            child.status,
            WorkflowRunStatus::Running
                | WorkflowRunStatus::Waiting
                | WorkflowRunStatus::PausedMaxLoops
                | WorkflowRunStatus::PausedBudget
        ) {
            let _ = cancel_workflow_run(store, &child.id, actor, now);
        }
    }
    store.record_event(
        Some(&wf_run.project_id),
        Some(id),
        None,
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
/// posting the comment onto the Plan and advancing along the matching edge.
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
            Some(store.comment(&wf_run.project_id, Some(id), None, actor, body, now)?)
        }
        _ => None,
    };

    store.record_event(
        Some(&wf_run.project_id),
        Some(id),
        None,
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
        let _ = store.comment(
            &wf_run.project_id,
            Some(wf_run_id),
            Some(&finished_run.id),
            "workflow",
            &message,
            now,
        );
        store.record_event(
            Some(&wf_run.project_id),
            Some(wf_run_id),
            Some(&finished_run.id),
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
            Some(&wf_run.project_id),
            Some(wf_run_id),
            None,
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

    let project = store.project(&wf_run.project_id)?;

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
            let _ = store.comment(
                &wf_run.project_id,
                Some(wf_run_id),
                None,
                "workflow",
                &message,
                now,
            );
            store.record_event(
                Some(&project.id),
                Some(wf_run_id),
                None,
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

    // Apply edge.set_project_status if set (only on top-level Plan runs, not swarm child slices).
    if wf_run.parent_workflow_run_id.is_none()
        && let Some(target_status) = edge.set_project_status
        && project.status != target_status
    {
        store.update_project_by(
            &project.id,
            &ProjectPatch {
                status: Some(target_status),
                ..ProjectPatch::default()
            },
            "workflow",
            now,
        )?;
        if target_status == ProjectStatus::Completed {
            let _ = on_plan_completed(store, &project.id, "workflow", now);
        }
    }

    let Some(ref next_key) = edge.to_step else {
        let completed_status = wf_run.status.transition(WorkflowRunStatus::Completed)?;
        store.db().execute(
            "UPDATE workflow_runs SET status = ?3, current_step = NULL, finished_at = ?2 WHERE id = ?1",
            &[wf_run_id.into(), now.into(), completed_status.into()],
        )?;
        store.record_event(
            Some(&project.id),
            Some(wf_run_id),
            None,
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
            let _ = store.comment(
                &wf_run.project_id,
                Some(wf_run_id),
                None,
                "workflow",
                &message,
                now,
            );
            store.record_event(
                Some(&project.id),
                Some(wf_run_id),
                None,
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

    if next_step.step_kind == StepKind::Wait {
        let _ = park_at_waiting(store, wf_run_id, next_key, new_loop_count, now)?;
        store.record_event(
            Some(&project.id),
            Some(wf_run_id),
            None,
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

    if next_step.step_kind == StepKind::Swarm {
        let parked = park_at_waiting(store, wf_run_id, next_key, new_loop_count, now)?;
        if let Some(raw_json) = feedback_comment
            && let Ok(slices) = serde_json::from_str::<Vec<SwarmSliceInput>>(raw_json.trim())
            && !slices.is_empty()
        {
            let slice_wf = next_step
                .sub_workflow_id
                .as_deref()
                .unwrap_or(&wf_run.workflow_id);
            let _ = spawn_swarm_children(
                store,
                wf_run_id,
                &project,
                slice_wf,
                &slices,
                feedback_author,
                now,
            )?;
        }
        return Ok((parked, None));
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

    let wf_run_fresh = get_workflow_run_row(store, wf_run_id)?;
    let mut prompt = render_prompt(&next_step.prompt_template, &project, Some(&wf_run_fresh));
    if let Some(feedback) = feedback_comment.filter(|text| !text.trim().is_empty()) {
        prompt.push_str(&format!(
            "\n\nFeedback from previous step ({feedback_author}):\n{feedback}"
        ));
    }

    let next_attempt = max_attempt_for_step(store, wf_run_id, next_key)? + 1;
    let resolved_agent = resolve_step_agent(store, next_step, &project, None);
    let next_run = enqueue_run(
        store,
        &EnqueueRun {
            trigger_kind: "workflow",
            trigger_id: Some(&wf_run.workflow_id),
            workflow_run_id: Some(wf_run_id),
            step_key: Some(next_key),
            attempt: next_attempt,
            via_edge_id: Some(&edge.id),
            project_id: Some(&project.id),
            branch: wf_run_fresh.branch.as_deref(),
            agent_name: &resolved_agent,
            prompt: &prompt,
        },
        now,
    )?;

    Ok((wf_run_fresh, Some(next_run)))
}

// -----------------------------------------------------------------------------
// Validation, Check, Sub-Workflow & Swarm Helpers
// -----------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn validate_schedule_fields(
    store: &Store,
    name: &str,
    enabled: bool,
    kind: ScheduleKind,
    cron_expr: Option<&str>,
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
    project_id: &str,
) -> Result<bool, WorkError> {
    let active = store.db().query_row(
        "SELECT COUNT(*) FROM workflow_runs
         WHERE workflow_id = ?1
           AND project_id = ?2
           AND parent_workflow_run_id IS NULL
           AND status IN ('running', 'waiting', 'paused_max_loops', 'paused_budget')",
        &[workflow_id.into(), project_id.into()],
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
        let sub_wf_id = if matches!(step.step_kind, StepKind::SubWorkflow | StepKind::Swarm) {
            step.sub_workflow_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        } else {
            None
        };
        tx.execute(
            "INSERT INTO workflow_steps (
                 id, workflow_id, step_key, name, step_kind, check_kind, sub_workflow_id,
                 agent_name, prompt_template, is_entry, pos_x, pos_y
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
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
                 id, workflow_id, from_step, to_step, on_outcome, set_project_status, label, max_traversals
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            &[
                edge_id.as_str().into(),
                workflow_id.into(),
                edge.from_step.as_str().into(),
                edge.to_step.as_deref().into(),
                edge.on_outcome.into(),
                edge.set_project_status.into(),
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

fn next_step_order(store: &Store, workflow_run_id: &str) -> Result<i64, WorkError> {
    Ok(store.db().query_row(
        "SELECT COALESCE(MAX(step_order), 0) + 1 FROM runs WHERE workflow_run_id = ?1",
        &[workflow_run_id.into()],
        |row| row.get_i64(0),
    )?)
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
        return Ok(true);
    };
    Ok(to_first <= from_first)
}

fn park_at_waiting(
    store: &Store,
    wf_run_id: &str,
    step_key: &str,
    loop_count: i64,
    _now: i64,
) -> Result<WorkflowRun, WorkError> {
    let wf_run = get_workflow_run_row(store, wf_run_id)?;
    let waiting_status = wf_run.status.transition(WorkflowRunStatus::Waiting)?;
    store.db().execute(
        "UPDATE workflow_runs
         SET status = ?2, current_step = ?3, loop_count = ?4, finished_at = NULL
         WHERE id = ?1",
        &[
            wf_run_id.into(),
            waiting_status.into(),
            step_key.into(),
            loop_count.into(),
        ],
    )?;
    get_workflow_run_row(store, wf_run_id)
}

fn record_marker_run(
    store: &Store,
    wf_run: &WorkflowRun,
    step_key: &str,
    via_edge_id: Option<&str>,
    actor: &str,
    note: &str,
    now: i64,
) -> Result<Run, WorkError> {
    let attempt = max_attempt_for_step(store, &wf_run.id, step_key)? + 1;
    let step_order = next_step_order(store, &wf_run.id)?;
    let run_id = new_id("RUN");
    store.db().execute(
        "INSERT INTO runs (
             id, trigger_kind, trigger_id, workflow_run_id, step_key, attempt, step_order,
             via_edge_id, project_id, branch, agent_name, prompt, status, outcome,
             cost_usd, output_comment, created_at, started_at, finished_at
         ) VALUES (?1, 'system', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'completed', NULL, 0.0, ?11, ?12, ?12, ?12)",
        &[
            run_id.as_str().into(),
            wf_run.workflow_id.as_str().into(),
            wf_run.id.as_str().into(),
            step_key.into(),
            attempt.into(),
            step_order.into(),
            via_edge_id.into(),
            wf_run.project_id.as_str().into(),
            wf_run.branch.as_deref().into(),
            actor.into(),
            note.into(),
            now.into(),
        ],
    )?;
    get_run(store, &run_id)
}

/// Resolves the agent name for a workflow step, honoring per-Plan `build_agent` / `review_agent` overrides
/// and `agent_profiles` role defaults when the step uses generic role names (`"build"` / `"code_review"`).
fn resolve_step_agent(
    store: &Store,
    step: &WorkflowStep,
    project: &Project,
    explicit_override: Option<&str>,
) -> String {
    if let Some(name) = explicit_override.map(str::trim).filter(|s| !s.is_empty()) {
        return name.to_string();
    }
    let raw = step.agent_name.trim();
    match raw {
        "build" => {
            if let Some(ref b) = project.build_agent
                && !b.trim().is_empty()
            {
                return b.clone();
            }
            if let Ok(Some(profile)) = store.default_agent_profile_for_role("build") {
                return profile.label;
            }
            "build".to_string()
        }
        "code_review" => {
            if let Some(ref r) = project.review_agent
                && !r.trim().is_empty()
            {
                return r.clone();
            }
            if let Ok(Some(profile)) = store.default_agent_profile_for_role("code_review") {
                return profile.label;
            }
            "code_review".to_string()
        }
        _ => raw.to_string(),
    }
}

pub(crate) fn render_prompt(
    template: &str,
    project: &Project,
    wf_run: Option<&WorkflowRun>,
) -> String {
    let branch = wf_run
        .and_then(|r| r.branch.as_deref())
        .or(project.branch.as_deref())
        .unwrap_or("");
    template
        .replace("{{project.id}}", &project.id)
        .replace("{{project.name}}", &project.name)
        .replace("{{project.summary}}", &project.summary)
        .replace("{{project.spec}}", &project.spec)
        .replace(
            "{{project.spec_version}}",
            &project.spec_version.to_string(),
        )
        .replace("{{project.repo}}", project.repo.as_deref().unwrap_or(""))
        .replace("{{project.default_branch}}", &project.default_branch)
        .replace("{{project.branch}}", branch)
        .replace(
            "{{project.pr_url}}",
            project.pr_url.as_deref().unwrap_or(""),
        )
        .replace(
            "{{workflow_run.id}}",
            wf_run.map(|r| r.id.as_str()).unwrap_or(""),
        )
        .replace(
            "{{slice.key}}",
            wf_run.and_then(|r| r.slice_key.as_deref()).unwrap_or(""),
        )
        .replace(
            "{{slice.title}}",
            wf_run.and_then(|r| r.slice_title.as_deref()).unwrap_or(""),
        )
        .replace(
            "{{slice.prompt}}",
            wf_run.and_then(|r| r.slice_prompt.as_deref()).unwrap_or(""),
        )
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
    let project = store.project(&wf_run.project_id)?;
    let check_kind = step.check_kind.ok_or_else(|| {
        WorkError::Invalid(format!(
            "workflow step “{}” is a check step without check_kind",
            step.step_key
        ))
    })?;
    let actor = "builtin-check";
    let result = checks::run_builtin_check(
        store,
        check_kind,
        &project,
        wf_run.branch.as_deref(),
        actor,
        now,
    )?;
    let (outcome, comment_body, is_pending) = match result {
        CheckResult::Outcome {
            outcome, comment, ..
        } => (Some(outcome), comment, false),
        CheckResult::Pending { comment } => (None, comment, true),
    };

    let posted_comment = if !comment_body.trim().is_empty() {
        Some(store.comment(
            &project.id,
            Some(wf_run_id),
            None,
            actor,
            &comment_body,
            now,
        )?)
    } else {
        None
    };
    let comment_id = posted_comment.as_ref().map(|c| c.id);

    let attempt = max_attempt_for_step(store, wf_run_id, &step.step_key)? + 1;
    let step_order = next_step_order(store, wf_run_id)?;
    let run_id = new_id("RUN");
    store.db().execute(
        "INSERT INTO runs (
             id, trigger_kind, trigger_id, workflow_run_id, step_key, attempt, step_order,
             via_edge_id, project_id, branch, agent_name, prompt, status, outcome,
             cost_usd, comment_id, output_comment, created_at, started_at, finished_at
         ) VALUES (?1, 'builtin_check', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0.0, ?14, ?15, ?16, ?16, ?16)",
        &[
            run_id.as_str().into(),
            wf_run.workflow_id.as_str().into(),
            wf_run_id.into(),
            step.step_key.as_str().into(),
            attempt.into(),
            step_order.into(),
            via_edge_id.into(),
            project.id.as_str().into(),
            wf_run.branch.as_deref().into(),
            actor.into(),
            check_kind.as_str().into(),
            RunStatus::Completed.into(),
            outcome.into(),
            comment_id.into(),
            (!comment_body.trim().is_empty())
                .then_some(comment_body.as_str())
                .into(),
            now.into(),
        ],
    )?;
    let check_run = get_run(store, &run_id)?;

    store.record_event(
        Some(&project.id),
        Some(wf_run_id),
        Some(&check_run.id),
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
        let waiting_wf = park_at_waiting(store, wf_run_id, &step.step_key, new_loop_count, now)?;
        store.record_event(
            Some(&project.id),
            Some(wf_run_id),
            Some(&check_run.id),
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
        return Ok((waiting_wf, None, check_run));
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
    let project = store.project(&wf_run.project_id)?;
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

    get_workflow(store, sub_wf_id)?;
    let parent_depth = workflow_run_depth(store, wf_run_id)?;
    if parent_depth + 1 > MAX_SUB_WORKFLOW_DEPTH {
        return Err(WorkError::Conflict(format!(
            "cannot start sub-workflow {sub_wf_id}: nesting depth would exceed {MAX_SUB_WORKFLOW_DEPTH}"
        )));
    }

    let _ = park_at_waiting(store, wf_run_id, &step.step_key, new_loop_count, now)?;
    store.record_event(
        Some(&project.id),
        Some(wf_run_id),
        None,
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

    let (child_wf_run, child_run) = start_workflow_internal(
        store,
        sub_wf_id,
        &project,
        Some(wf_run_id),
        None,
        wf_run.branch.as_deref(),
        None,
        actor,
        now,
    )?;

    store.record_event(
        Some(&project.id),
        Some(wf_run_id),
        Some(&child_run.id),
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

    // Roll up child usage/cost onto the parent workflow run regardless of join readiness.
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

    let siblings = child_workflow_runs(store, parent_id)?;
    if siblings.len() > 1 || child_wf_run.slice_key.is_some() {
        // Swarm join semantics:
        // - If ANY slice fails or is canceled, cancel remaining active siblings and fail the parent.
        // - Otherwise, wait until ALL sibling slices finish completed.
        if matches!(
            terminal_status,
            WorkflowRunStatus::Failed | WorkflowRunStatus::Canceled
        ) {
            for sibling in &siblings {
                if sibling.id != child_wf_run.id
                    && matches!(
                        sibling.status,
                        WorkflowRunStatus::Running
                            | WorkflowRunStatus::Waiting
                            | WorkflowRunStatus::PausedMaxLoops
                            | WorkflowRunStatus::PausedBudget
                    )
                {
                    let _ = cancel_workflow_run(store, &sibling.id, actor, now);
                }
            }
            let summary = format!(
                "Swarm slice {} ({}) {status_word}; canceled remaining active slices.",
                child_wf_run
                    .slice_key
                    .as_deref()
                    .unwrap_or(&child_wf_run.id),
                child_wf_run.id
            );
            let _ = signal_workflow_run(
                store,
                parent_id,
                RunOutcome::Failed,
                Some(&summary),
                actor,
                now,
            )?;
            return Ok(());
        }

        let all_completed = siblings
            .iter()
            .all(|s| s.status == WorkflowRunStatus::Completed);
        if !all_completed {
            return Ok(());
        }

        let branches: Vec<String> = siblings.iter().filter_map(|s| s.branch.clone()).collect();
        let summary = format!(
            "All {} swarm slice(s) completed. Branches: {}",
            siblings.len(),
            branches.join(", ")
        );
        let _ = signal_workflow_run(
            store,
            parent_id,
            RunOutcome::Done,
            Some(&summary),
            actor,
            now,
        )?;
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

fn new_id(prefix: &str) -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}-{}", &raw[..8])
}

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
        branch: row.get_opt_string(8)?,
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
        output_comment: row.get_opt_string(21)?,
        error: row.get_opt_string(22)?,
        created_at: row.get_i64(23)?,
        started_at: row.get_opt_i64(24)?,
        finished_at: row.get_opt_i64(25)?,
    })
}

fn schedule_from_row(row: &DbRow) -> Result<Schedule, DbError> {
    Ok(Schedule {
        id: row.get_string(0)?,
        name: row.get_string(1)?,
        enabled: row.get_bool(2)?,
        kind: parse_col(ScheduleKind::parse(&row.get_string(3)?))?,
        cron_expr: row.get_opt_string(4)?,
        project_id: row.get_opt_string(5)?,
        agent_name: row.get_string(6)?,
        prompt_template: row.get_string(7)?,
        webhook_url: row.get_opt_string(8)?,
        workflow_id: row.get_opt_string(9)?,
        event_kind: parse_opt_col(row.get_opt_string(10)?, TriggerEventKind::parse)?,
        mention_filter: row.get_opt_string(11)?,
        last_run_at: row.get_opt_i64(12)?,
        next_run_at: row.get_opt_i64(13)?,
        created_by: row.get_string(14)?,
        created_at: row.get_i64(15)?,
        updated_at: row.get_i64(16)?,
    })
}

fn workflow_from_row(row: &DbRow) -> Result<Workflow, DbError> {
    Ok(Workflow {
        id: row.get_string(0)?,
        name: row.get_string(1)?,
        description: row.get_string(2)?,
        enabled: row.get_bool(3)?,
        project_id: row.get_opt_string(4)?,
        is_default: row.get_bool(5)?,
        max_loops: row.get_i64(6)?,
        budget_usd: row.get_opt_f64(7)?,
        created_by: row.get_string(8)?,
        created_at: row.get_i64(9)?,
        updated_at: row.get_i64(10)?,
        version: row.get_i64(11)?,
    })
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
        is_entry: row.get_bool(9)?,
        pos_x: row.get_f64(10)?,
        pos_y: row.get_f64(11)?,
    })
}

fn workflow_edge_from_row(row: &DbRow) -> Result<WorkflowEdge, DbError> {
    Ok(WorkflowEdge {
        id: row.get_string(0)?,
        workflow_id: row.get_string(1)?,
        from_step: row.get_string(2)?,
        to_step: row.get_opt_string(3)?,
        on_outcome: parse_col(RunOutcome::parse(&row.get_string(4)?))?,
        set_project_status: parse_opt_col(row.get_opt_string(5)?, ProjectStatus::parse)?,
        label: row.get_string(6)?,
        max_traversals: row.get_opt_i64(7)?,
    })
}

fn workflow_run_from_row(row: &DbRow) -> Result<WorkflowRun, DbError> {
    Ok(WorkflowRun {
        id: row.get_string(0)?,
        workflow_id: row.get_string(1)?,
        workflow_version: row.get_i64(2)?,
        project_id: row.get_string(3)?,
        parent_workflow_run_id: row.get_opt_string(4)?,
        slice_key: row.get_opt_string(5)?,
        slice_title: row.get_opt_string(6)?,
        slice_prompt: row.get_opt_string(7)?,
        branch: row.get_opt_string(8)?,
        status: parse_col(WorkflowRunStatus::parse(&row.get_string(9)?))?,
        current_step: row.get_opt_string(10)?,
        loop_count: row.get_i64(11)?,
        total_input_tokens: row.get_i64(12)?,
        total_output_tokens: row.get_i64(13)?,
        total_cache_read_tokens: row.get_i64(14)?,
        total_cost_usd: row.get_f64(15)?,
        started_by: row.get_string(16)?,
        started_at: row.get_i64(17)?,
        finished_at: row.get_opt_i64(18)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_plan_workflow_seeds_once_and_runs_review_loop_with_feedback() {
        let store = Store::in_memory().unwrap();
        let wf1 = ensure_default_plan_workflow(&store, 1_000).unwrap();
        let wf2 = ensure_default_plan_workflow(&store, 1_010).unwrap();
        assert_eq!(wf1.workflow.id, wf2.workflow.id);
        assert!(wf1.workflow.is_default);
        assert_eq!(wf1.steps.len(), 6);

        let project = store
            .create_project_with_repo(
                "Ship it",
                "Summary",
                "# Spec",
                Some("org/repo"),
                Some("main"),
                "alice",
                1_020,
            )
            .unwrap();
        let (wf_run, impl_run) =
            start_workflow(&store, &wf1.workflow.id, &project.id, "alice", 1_030).unwrap();
        assert_eq!(wf_run.project_id, project.id);
        assert_eq!(impl_run.step_key.as_deref(), Some("implement"));
        assert!(impl_run.branch.as_deref().unwrap().starts_with("plan/prj-"));
        assert!(impl_run.prompt.contains("# Spec"));

        let claimed = claim_next_run(&store, "build", 60, 1_040).unwrap().unwrap();
        let finished = finish_run(
            &store,
            &claimed.id,
            "build",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: Some("Implemented feature".to_string()),
                error: None,
                usage: Usage::default(),
                defer_advance: false,
                worker_reaped: false,
            },
            1_050,
        )
        .unwrap();
        assert_eq!(
            finished.run.output_comment.as_deref(),
            Some("Implemented feature")
        );
        assert_eq!(store.comments(&project.id).unwrap().len(), 1);
        let review_run = finished.next_run.unwrap();
        assert_eq!(review_run.step_key.as_deref(), Some("code_review"));
        assert!(review_run.prompt.contains("Implemented feature"));

        // Request changes -> loops back to implement with feedback.
        let claimed_rev = claim_next_run(&store, "code_review", 60, 1_060)
            .unwrap()
            .unwrap();
        let rev_done = finish_run(
            &store,
            &claimed_rev.id,
            "code_review",
            &FinishRunInput {
                outcome: RunOutcome::ChangesRequested,
                comment: Some("Add edge-case test".to_string()),
                error: None,
                usage: Usage::default(),
                defer_advance: false,
                worker_reaped: false,
            },
            1_070,
        )
        .unwrap();
        let impl_retry = rev_done.next_run.unwrap();
        assert_eq!(impl_retry.step_key.as_deref(), Some("implement"));
        assert_eq!(impl_retry.attempt, 2);
        assert!(impl_retry.prompt.contains("Add edge-case test"));
    }

    #[test]
    fn swarm_fan_out_joins_on_all_completed_and_rolls_up_cost() {
        let store = Store::in_memory().unwrap();
        let wf = create_workflow(
            &store,
            &WorkflowInput {
                name: "Slice".to_string(),
                description: String::new(),
                enabled: true,
                project_id: None,
                is_default: false,
                max_loops: 3,
                budget_usd: None,
                steps: vec![WorkflowStepInput {
                    step_key: "work".to_string(),
                    name: "Work".to_string(),
                    step_kind: StepKind::Agent,
                    check_kind: None,
                    sub_workflow_id: None,
                    agent_name: "builder".to_string(),
                    prompt_template: "Slice {{slice.key}}: {{slice.prompt}}".to_string(),
                    is_entry: true,
                    pos_x: 0.0,
                    pos_y: 0.0,
                }],
                edges: vec![WorkflowEdgeInput {
                    from_step: "work".to_string(),
                    to_step: None,
                    on_outcome: RunOutcome::Done,
                    set_project_status: None,
                    label: "done".to_string(),
                    max_traversals: None,
                }],
            },
            "alice",
            1_000,
        )
        .unwrap();

        let project = store
            .create_project("Big Plan", "", "", "alice", 1_010)
            .unwrap();
        let (parent, children) = swarm_plan(
            &store,
            &project.id,
            &[
                SwarmSliceInput {
                    key: "api".to_string(),
                    title: "API".to_string(),
                    prompt: "Build API".to_string(),
                    agent: None,
                },
                SwarmSliceInput {
                    key: "ui".to_string(),
                    title: "UI".to_string(),
                    prompt: "Build UI".to_string(),
                    agent: Some("ui-specialist".to_string()),
                },
            ],
            Some(&wf.workflow.id),
            "alice",
            1_020,
        )
        .unwrap();
        assert_eq!(parent.status, WorkflowRunStatus::Waiting);
        assert_eq!(children.len(), 2);

        // Complete first slice (default step agent "builder") -> parent still waiting.
        let r1 = claim_next_run(&store, "builder", 60, 1_030)
            .unwrap()
            .unwrap();
        // Second slice used per-slice agent override "ui-specialist".
        let r2_override = claim_next_run(&store, "ui-specialist", 60, 1_035)
            .unwrap()
            .unwrap();
        assert_eq!(r2_override.agent_name, "ui-specialist");
        // Release r2_override back to queued so the rest of the test completes normally,
        // or complete it directly below after finishing r1.
        finish_run(
            &store,
            &r1.id,
            "builder",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: Some("Slice 1 done".to_string()),
                error: None,
                usage: Usage {
                    cost_usd: Some(0.25),
                    ..Usage::default()
                },
                defer_advance: false,
                worker_reaped: false,
            },
            1_040,
        )
        .unwrap();
        assert_eq!(
            get_workflow_run_row(&store, &parent.id).unwrap().status,
            WorkflowRunStatus::Waiting
        );

        // Complete second slice -> parent completes and rolls up cost.
        finish_run(
            &store,
            &r2_override.id,
            "ui-specialist",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: Some("Slice 2 done".to_string()),
                error: None,
                usage: Usage {
                    cost_usd: Some(0.5),
                    ..Usage::default()
                },
                defer_advance: false,
                worker_reaped: false,
            },
            1_060,
        )
        .unwrap();
        let parent_after = get_workflow_run_row(&store, &parent.id).unwrap();
        assert_eq!(parent_after.status, WorkflowRunStatus::Completed);
        assert!((parent_after.total_cost_usd - 0.75).abs() < 1e-6);
    }

    #[test]
    fn finish_run_defer_advance_waits_for_worker_reaped_before_advancing_workflow() {
        let store = Store::in_memory().unwrap();
        let wf = ensure_default_plan_workflow(&store, 1_000).unwrap();
        let project = store
            .create_project("Deferred Plan", "", "Spec body", "alice", 1_010)
            .unwrap();
        let (wf_run, first_run) =
            start_workflow(&store, &wf.workflow.id, &project.id, "alice", 1_020).unwrap();
        let claimed = claim_run_by_id(&store, &first_run.id, "worker-1", 300, 1_030).unwrap();

        // 1. Agent calls MCP finish_run (defer_advance = true): run moves to `completing`
        //    and MUST NOT enqueue `code_review` yet.
        let deferred = finish_run(
            &store,
            &claimed.id,
            "worker-1",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: Some("Implemented feature".to_string()),
                error: None,
                usage: Usage {
                    cost_usd: Some(0.12),
                    ..Usage::default()
                },
                defer_advance: true,
                worker_reaped: false,
            },
            1_040,
        )
        .unwrap();
        assert_eq!(deferred.run.status, RunStatus::Completing);
        assert_eq!(deferred.run.outcome, Some(RunOutcome::Done));
        assert!(deferred.next_run.is_none());
        let runs_before_reap = list_runs(&store, None, None, 10).unwrap();
        assert_eq!(runs_before_reap.len(), 1);

        // 2. Worker reaps child process (worker_reaped = true): run moves to `completed`,
        //    preserves agent's comment/cost, and NOW enqueues `code_review`.
        let finalized = finish_run(
            &store,
            &claimed.id,
            "worker-1",
            &FinishRunInput {
                outcome: RunOutcome::Done,
                comment: Some("Exited 0".to_string()),
                error: None,
                usage: Usage::default(),
                defer_advance: false,
                worker_reaped: true,
            },
            1_050,
        )
        .unwrap();
        assert_eq!(finalized.run.status, RunStatus::Completed);
        assert_eq!(
            finalized.run.output_comment.as_deref(),
            Some("Implemented feature")
        );
        assert!((finalized.run.cost_usd - 0.12).abs() < 1e-6);
        let next = finalized
            .next_run
            .expect("code_review should be queued now");
        assert_eq!(next.step_key.as_deref(), Some("code_review"));
        assert_eq!(next.workflow_run_id.as_deref(), Some(wf_run.id.as_str()));
    }
}
