//! Plan authoring, collaborative spec review rounds, Markdown export, and unified Plan-level `start_build`.
//!
//! Plans (`projects` + `project_spec_revisions` + `spec_comments`) execute workflows directly without mandatory
//! Issue or Milestone wrappers.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::automation::{self, EnqueueRun, Run, WorkflowRun};
use crate::db::{Db, DbRow};
use crate::state::{ApprovalStatus, ProjectStatus};
use crate::store::{Project, ProjectPatch, Store, WorkError, new_id};

// -----------------------------------------------------------------------------
// Plan Creation & Export
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CreatePlanInput {
    pub name: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub spec: String,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub default_branch: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub workflow_id: Option<String>,
    #[serde(default)]
    pub merge_method: Option<String>,
    #[serde(default)]
    pub review_agent: Option<String>,
    #[serde(default)]
    pub build_agent: Option<String>,
}

/// Creates a new Plan (`Project`) with its initial spec revision and optional execution settings.
pub fn create_plan(
    store: &Store,
    input: &CreatePlanInput,
    created_by: &str,
    now: i64,
) -> Result<Project, WorkError> {
    if let Some(wf_id) = input
        .workflow_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        automation::get_workflow(store, wf_id)?;
    }

    let project = store.create_project_with_repo(
        &input.name,
        &input.summary,
        &input.spec,
        input.repo.as_deref(),
        input.default_branch.as_deref(),
        created_by,
        now,
    )?;

    let has_extra = input.branch.is_some()
        || input.workflow_id.is_some()
        || input.merge_method.is_some()
        || input.review_agent.is_some()
        || input.build_agent.is_some();

    let project = if has_extra {
        store.update_project_by(
            &project.id,
            &ProjectPatch {
                branch: input.branch.as_ref().map(|s| Some(s.clone())),
                workflow_id: input.workflow_id.as_ref().map(|s| Some(s.clone())),
                merge_method: input.merge_method.clone(),
                review_agent: input.review_agent.as_ref().map(|s| Some(s.clone())),
                build_agent: input.build_agent.as_ref().map(|s| Some(s.clone())),
                ..ProjectPatch::default()
            },
            created_by,
            now,
        )?
    } else {
        project
    };

    store.record_event(
        Some(&project.id),
        None,
        None,
        created_by,
        "plan_created",
        &json!({
            "name": project.name,
            "spec_version": project.spec_version,
            "repo": project.repo,
        }),
        now,
    )?;

    Ok(project)
}

/// Renders a Plan as Markdown including metadata, active workflow status, specification, and comments.
pub fn render_markdown(store: &Store, project_id: &str, _now: i64) -> Result<String, WorkError> {
    let project = store.project(project_id)?;
    let active_wf = automation::active_workflow_run_for_project(store, project_id)?;
    let comments = store.comments(project_id)?;

    let mut out = String::new();
    let _ = writeln!(out, "# {} (`{}`)\n", project.name, project.id);
    let _ = writeln!(
        out,
        "- **Status:** `{}` · **Approval:** `{}` · **Spec v{}**",
        project.status, project.approval_status, project.spec_version
    );
    if let Some(ref repo) = project.repo {
        let _ = writeln!(
            out,
            "- **Repo:** `{repo}` (base `{}`)",
            project.default_branch
        );
    }
    if let Some(ref branch) = project.branch {
        let _ = writeln!(out, "- **Branch:** `{branch}`");
    }
    if let Some(ref pr_url) = project.pr_url {
        let _ = writeln!(out, "- **PR:** {pr_url}");
    }
    if let Some(wf) = active_wf {
        let _ = writeln!(
            out,
            "- **Active Workflow Run:** `{}` (`{}` · step `{}` · loops `{}` · ${:.4})",
            wf.id,
            wf.status,
            wf.current_step.as_deref().unwrap_or("none"),
            wf.loop_count,
            wf.total_cost_usd
        );
    }
    if !project.summary.trim().is_empty() {
        let _ = writeln!(out, "\n## Summary\n\n{}", project.summary.trim());
    }
    if !project.spec.trim().is_empty() {
        let _ = writeln!(out, "\n## Specification\n\n{}", project.spec.trim());
    }
    if !comments.is_empty() {
        let _ = writeln!(out, "\n## Activity Comments\n");
        for c in comments {
            let _ = writeln!(out, "- **{}**: {}", c.agent, c.body.trim());
        }
    }
    Ok(out)
}

// -----------------------------------------------------------------------------
// Collaborative Spec Review
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SpecRevision {
    pub project_id: String,
    pub version: i64,
    pub spec: String,
    pub actor: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SpecComment {
    pub id: String,
    pub project_id: String,
    pub spec_version: i64,
    pub heading: Option<String>,
    pub quote: Option<String>,
    pub line_start: Option<i64>,
    pub body: String,
    pub author: String,
    pub status: String,
    pub resolution_note: Option<String>,
    pub created_at: i64,
    pub resolved_at: Option<i64>,
    pub resolved_by: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewSpecComment {
    #[serde(default)]
    pub heading: Option<String>,
    #[serde(default)]
    pub quote: Option<String>,
    #[serde(default)]
    pub line_start: Option<i64>,
    pub body: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResolveSpecCommentInput {
    pub id: String,
    #[serde(default)]
    pub resolution_note: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ReviewRequest {
    #[serde(default)]
    pub status: Option<ApprovalStatus>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub spec: Option<String>,
    #[serde(default)]
    pub base_spec_version: Option<i64>,
    #[serde(default)]
    pub comments: Vec<NewSpecComment>,
    #[serde(default)]
    pub resolve_comments: Vec<ResolveSpecCommentInput>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReviewResult {
    pub project: Project,
    pub comments_added: Vec<SpecComment>,
    pub comments_resolved: Vec<SpecComment>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanReviewView {
    pub project_id: String,
    pub spec_version: i64,
    pub approval_status: ApprovalStatus,
    pub approval_note: Option<String>,
    pub spec: String,
    pub after_version: Option<i64>,
    pub spec_diff: Option<String>,
    pub revisions: Vec<SpecRevision>,
    pub comments: Vec<SpecComment>,
}

fn spec_revision_from_row(row: &DbRow) -> Result<SpecRevision, crate::db::DbError> {
    Ok(SpecRevision {
        project_id: row.get_string(0)?,
        version: row.get_i64(1)?,
        spec: row.get_string(2)?,
        actor: row.get_string(3)?,
        created_at: row.get_i64(4)?,
    })
}

fn spec_comment_from_row(row: &DbRow) -> Result<SpecComment, crate::db::DbError> {
    Ok(SpecComment {
        id: row.get_string(0)?,
        project_id: row.get_string(1)?,
        spec_version: row.get_i64(2)?,
        heading: row.get_opt_string(3)?,
        quote: row.get_opt_string(4)?,
        line_start: row.get_opt_i64(5)?,
        body: row.get_string(6)?,
        author: row.get_string(7)?,
        status: row.get_string(8)?,
        resolution_note: row.get_opt_string(9)?,
        created_at: row.get_i64(10)?,
        resolved_at: row.get_opt_i64(11)?,
        resolved_by: row.get_opt_string(12)?,
    })
}

/// Computes a lightweight unified line diff between `old` and `new` in safe Rust.
pub fn compute_line_diff(old: &str, new: &str) -> String {
    if old == new {
        return String::new();
    }
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let (n, m) = (a.len(), b.len());
    let mut ops: Vec<(char, usize, usize)> = Vec::new();
    if n.saturating_mul(m) > 250_000 {
        for i in 0..n {
            ops.push(('-', i, 0));
        }
        for j in 0..m {
            ops.push(('+', n, j));
        }
    } else {
        let cols = m + 1;
        let mut dp = vec![0u32; (n + 1) * cols];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                dp[i * cols + j] = if a[i] == b[j] {
                    dp[(i + 1) * cols + j + 1] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n && j < m {
            if a[i] == b[j] {
                ops.push((' ', i, j));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + j + 1] {
                ops.push(('-', i, j));
                i += 1;
            } else {
                ops.push(('+', i, j));
                j += 1;
            }
        }
        while i < n {
            ops.push(('-', i, j));
            i += 1;
        }
        while j < m {
            ops.push(('+', i, j));
            j += 1;
        }
    }

    let mut out = String::from("--- a/spec\n+++ b/spec\n");
    let ctx = 3usize;
    let mut idx = 0;
    while idx < ops.len() {
        if ops[idx].0 == ' ' {
            idx += 1;
            continue;
        }
        let start = idx.saturating_sub(ctx);
        let mut end = idx;
        while end < ops.len() {
            if ops[end].0 != ' ' {
                end += 1;
                continue;
            }
            let next_change = ops[end..].iter().position(|op| op.0 != ' ');
            match next_change {
                Some(gap) if gap <= ctx * 2 => end += gap + 1,
                _ => break,
            }
        }
        let end = (end + ctx).min(ops.len());
        let a_start = ops[start].1 + 1;
        let b_start = ops[start].2 + 1;
        let a_count = ops[start..end].iter().filter(|op| op.0 != '+').count();
        let b_count = ops[start..end].iter().filter(|op| op.0 != '-').count();
        let _ = writeln!(out, "@@ -{a_start},{a_count} +{b_start},{b_count} @@");
        for &(tag, ai, bi) in &ops[start..end] {
            let line = if tag == '+' { b[bi] } else { a[ai] };
            let _ = writeln!(out, "{tag}{line}");
        }
        idx = end;
    }
    out
}

type TriggeredRuns = Vec<(Run, Option<String>)>;

/// Atomically applies a spec review round and triggers lifecycle hooks.
pub fn submit_review(
    store: &Store,
    project_id: &str,
    req: &ReviewRequest,
    actor: &str,
    now: i64,
) -> Result<(ReviewResult, TriggeredRuns), WorkError> {
    let (project, comments_added, comments_resolved, spec_changed) =
        store.db().with_transaction(|db| {
            let current = store.project(project_id)?;
            let spec_changed = req.spec.as_deref().is_some_and(|s| s != current.spec);
            let next_version = if spec_changed {
                if let Some(base) = req.base_spec_version
                    && base != current.spec_version
                {
                    return Err(WorkError::Conflict(format!(
                        "spec version conflict for {project_id}: expected {base}, current is {}",
                        current.spec_version
                    )));
                }
                let next_v = current.spec_version + 1;
                let new_spec = req.spec.as_deref().unwrap_or(&current.spec);
                db.execute(
                    "UPDATE projects SET spec = ?2, spec_version = ?3, updated_at = ?4 WHERE id = ?1",
                    &[project_id.into(), new_spec.into(), next_v.into(), now.into()],
                )?;
                db.execute(
                    "INSERT INTO project_spec_revisions (project_id, version, spec, actor, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    &[
                        project_id.into(),
                        next_v.into(),
                        new_spec.into(),
                        actor.into(),
                        now.into(),
                    ],
                )?;
                next_v
            } else {
                current.spec_version
            };

            let mut comments_added = Vec::with_capacity(req.comments.len());
            for c in &req.comments {
                if c.body.trim().is_empty() {
                    return Err(WorkError::Invalid(
                        "spec comment body must not be empty".to_string(),
                    ));
                }
                let cid = new_id("SCM");
                db.execute(
                    "INSERT INTO spec_comments
                     (id, project_id, spec_version, heading, quote, line_start, body, author, status, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open', ?9)",
                    &[
                        cid.as_str().into(),
                        project_id.into(),
                        next_version.into(),
                        c.heading.as_deref().into(),
                        c.quote.as_deref().into(),
                        c.line_start.into(),
                        c.body.as_str().into(),
                        actor.into(),
                        now.into(),
                    ],
                )?;
                comments_added.push(SpecComment {
                    id: cid,
                    project_id: project_id.to_string(),
                    spec_version: next_version,
                    heading: c.heading.clone(),
                    quote: c.quote.clone(),
                    line_start: c.line_start,
                    body: c.body.clone(),
                    author: actor.to_string(),
                    status: "open".to_string(),
                    resolution_note: None,
                    created_at: now,
                    resolved_at: None,
                    resolved_by: None,
                });
            }

            let mut comments_resolved = Vec::with_capacity(req.resolve_comments.len());
            for r in &req.resolve_comments {
                let updated = update_spec_comment_in_db(
                    db,
                    project_id,
                    &r.id,
                    "resolved",
                    r.resolution_note.as_deref(),
                    actor,
                    now,
                )?;
                comments_resolved.push(updated);
            }

            if let Some(status) = req.status {
                let (approved_by, approved_at) = if status == ApprovalStatus::Draft {
                    (None, None)
                } else {
                    (Some(actor), Some(now))
                };
                db.execute(
                    "UPDATE projects
                     SET approval_status = ?2, approved_by = ?3, approved_at = ?4, approval_note = ?5, updated_at = ?6
                     WHERE id = ?1",
                    &[
                        project_id.into(),
                        status.into(),
                        approved_by.into(),
                        approved_at.into(),
                        req.note.as_deref().into(),
                        now.into(),
                    ],
                )?;
            } else if req.note.is_some() {
                db.execute(
                    "UPDATE projects SET approval_note = ?2, updated_at = ?3 WHERE id = ?1",
                    &[project_id.into(), req.note.as_deref().into(), now.into()],
                )?;
            }

            let project = store.project(project_id)?;
            store.record_event(
                Some(project_id),
                None,
                None,
                actor,
                "plan_reviewed",
                &json!({
                    "spec_version": project.spec_version,
                    "approval_status": project.approval_status,
                    "note": req.note,
                    "spec_changed": spec_changed,
                    "comments_added": comments_added.len(),
                    "comments_resolved": comments_resolved.len(),
                }),
                now,
            )?;

            Ok::<_, WorkError>((project, comments_added, comments_resolved, spec_changed))
        })?;

    let mut triggered = Vec::new();
    match req.status {
        Some(ApprovalStatus::Approved) => {
            automation::close_open_plan_review_runs(
                store,
                project_id,
                actor,
                false,
                "plan_approved",
                now,
            )?;
            triggered = automation::on_plan_approved(store, project_id, actor, now)?;
        }
        Some(ApprovalStatus::ChangesRequested) => {
            triggered = automation::on_plan_changes_requested(store, project_id, actor, now)?;
            if let Some(agent_name) = project
                .review_agent
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                let note_part = req
                    .note
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|n| format!("\n\nReview note:\n{n}"))
                    .unwrap_or_default();
                let prompt = format!(
                    "Review feedback requested changes on Plan `{project_id}` (spec v{}).{note_part}\n\n\
                     ## Instructions\n\
                     1. Call `get_plan_review(project=\"{project_id}\")` to inspect the current spec, revision history, approval note, and open inline `spec_comments`.\n\
                     2. Address every open comment and revise the spec.\n\
                     3. Submit via `submit_plan_spec(project=\"{project_id}\", spec=\"...\", base_spec_version={}, resolve_comments=[...], note=\"...\")` — submitting a changed spec auto-completes this `plan_review` run.\n\
                     4. If no spec edit was needed (only `resolve_spec_comment`), call `finish_run(run_id=\"$MONKEYS_RUN_ID\", outcome=\"done\", comment=\"...\")`.\n\
                     5. If blocked on missing info/access, call `flag_error(run_id=\"$MONKEYS_RUN_ID\", project=\"{project_id}\", severity=\"error\", message=\"...\", fail_run=true)`.",
                    project.spec_version, project.spec_version
                );
                let existing = store.db().query_opt(
                    "SELECT id FROM runs
                     WHERE trigger_kind = 'plan_review'
                       AND project_id = ?1
                       AND agent_name = ?2
                       AND status IN ('queued', 'running')
                     LIMIT 1",
                    &[project_id.into(), agent_name.into()],
                    |row| row.get_string(0),
                )?;
                if existing.is_none() {
                    let run = automation::enqueue_run(
                        store,
                        &EnqueueRun {
                            trigger_kind: "plan_review",
                            trigger_id: Some(project_id),
                            project_id: Some(project_id),
                            agent_name,
                            prompt: &prompt,
                            ..EnqueueRun::default()
                        },
                        now,
                    )?;
                    triggered.push((run, None));
                }
            }
        }
        _ => {
            if spec_changed {
                automation::close_open_plan_review_runs(
                    store,
                    project_id,
                    actor,
                    true,
                    "spec_revised",
                    now,
                )?;
            }
        }
    }

    Ok((
        ReviewResult {
            project,
            comments_added,
            comments_resolved,
        },
        triggered,
    ))
}

// -----------------------------------------------------------------------------
// Unified Plan-Level Build Start
// -----------------------------------------------------------------------------

/// Request payload to start a Plan-level WorkflowRun.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StartBuildRequest {
    #[serde(default)]
    pub workflow_id: Option<String>,
    #[serde(default)]
    pub agent_name: Option<String>,
    /// When true, start a fresh WorkflowRun from step 1 instead of resuming a paused/failed one.
    #[serde(default)]
    pub restart: bool,
}

/// Result returned when starting (or deduplicating) a Plan's WorkflowRun.
#[derive(Debug, Clone, Serialize)]
pub struct StartBuildResult {
    pub workflow_run: WorkflowRun,
    pub run: Option<Run>,
    pub already_active: bool,
}

/// Starts a multi-step Plan `WorkflowRun` using `req.workflow_id`, `project.workflow_id`, or the server's
/// **Default Plan Workflow** (`implement` ↔ `code_review` → `create_pr` → `ci_and_pr_gate` ↔ `fix_pr` → `merge`).
pub fn start_build(
    store: &Store,
    project_id: &str,
    req: &StartBuildRequest,
    actor: &str,
    now: i64,
) -> Result<StartBuildResult, WorkError> {
    let project = store.project(project_id)?;
    if project.approval_status != ApprovalStatus::Approved {
        return Err(WorkError::Conflict(format!(
            "plan {project_id} must be approved before starting a build (current status: {})",
            project.approval_status.as_str()
        )));
    }
    if project.repo.as_deref().is_none_or(|r| r.trim().is_empty()) {
        return Err(WorkError::Invalid(format!(
            "plan {project_id} must have a repo set before starting a build"
        )));
    }

    // Deduplicate if an active top-level WorkflowRun already exists for this Plan.
    if let Some(active) = automation::active_workflow_run_for_project(store, project_id)? {
        let active_run = store.db().query_opt(
            "SELECT id FROM runs
             WHERE workflow_run_id = ?1 AND status IN ('queued', 'running', 'completing')
             ORDER BY step_order DESC, created_at DESC
             LIMIT 1",
            &[active.id.as_str().into()],
            |row| row.get_string(0),
        )?;
        let run = active_run.and_then(|id| automation::get_run(store, &id).ok());
        return Ok(StartBuildResult {
            workflow_run: active,
            run,
            already_active: true,
        });
    }

    // Durable execution: unless `restart: true` was explicitly requested, resume the latest
    // paused or failed WorkflowRun from its checkpointed `current_step`.
    if !req.restart
        && let Some(resumable) = automation::resumable_workflow_run_for_project(store, project_id)?
    {
        let (workflow_run, run) =
            automation::resume_workflow_run(store, &resumable.id, actor, now)?;
        return Ok(StartBuildResult {
            workflow_run,
            run: Some(run),
            already_active: false,
        });
    }

    let project = automation::ensure_project_branch(store, &project, now)?;
    let wf_id = match req
        .workflow_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(project.workflow_id.as_deref())
    {
        Some(id) => {
            automation::get_workflow(store, id)?;
            id.to_string()
        }
        None => {
            automation::ensure_default_plan_workflow(store, now)?
                .workflow
                .id
        }
    };

    // If caller supplied an explicit agent_name override and project has no build_agent, persist it on the Plan.
    if let Some(agent) = req
        .agent_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        store.update_project_by(
            project_id,
            &ProjectPatch {
                build_agent: Some(Some(agent.to_string())),
                status: Some(ProjectStatus::Started),
                ..ProjectPatch::default()
            },
            actor,
            now,
        )?;
    } else if project.status != ProjectStatus::Started {
        store.update_project_by(
            project_id,
            &ProjectPatch {
                status: Some(ProjectStatus::Started),
                ..ProjectPatch::default()
            },
            actor,
            now,
        )?;
    }

    let (wf_run, entry_run) = automation::start_workflow(store, &wf_id, project_id, actor, now)?;
    store.record_event(
        Some(project_id),
        Some(&wf_run.id),
        Some(&entry_run.id),
        actor,
        "build_started",
        &json!({
            "workflow_id": wf_id,
            "workflow_run_id": wf_run.id,
            "run_id": entry_run.id,
            "agent_name": entry_run.agent_name,
            "branch": wf_run.branch,
            "spec_version": project.spec_version,
        }),
        now,
    )?;

    Ok(StartBuildResult {
        workflow_run: wf_run,
        run: Some(entry_run),
        already_active: false,
    })
}

/// Returns the current spec review state, revision history, inline comments, and optional unified diff.
pub fn get_plan_review(
    store: &Store,
    project_id: &str,
    after_version: Option<i64>,
) -> Result<PlanReviewView, WorkError> {
    let project = store.project(project_id)?;
    let revisions = store.db().query_all(
        "SELECT project_id, version, spec, actor, created_at
         FROM project_spec_revisions
         WHERE project_id = ?1
         ORDER BY version ASC",
        &[project_id.into()],
        spec_revision_from_row,
    )?;
    let comments = store.db().query_all(
        "SELECT id, project_id, spec_version, heading, quote, line_start, body, author,
                status, resolution_note, created_at, resolved_at, resolved_by
         FROM spec_comments
         WHERE project_id = ?1
         ORDER BY created_at ASC, id ASC",
        &[project_id.into()],
        spec_comment_from_row,
    )?;
    let spec_diff = after_version.map(|v| {
        if v >= project.spec_version {
            String::new()
        } else {
            let old_spec = revisions
                .iter()
                .find(|r| r.version == v)
                .map(|r| r.spec.as_str())
                .unwrap_or("");
            compute_line_diff(old_spec, &project.spec)
        }
    });
    Ok(PlanReviewView {
        project_id: project.id,
        spec_version: project.spec_version,
        approval_status: project.approval_status,
        approval_note: project.approval_note,
        spec: project.spec,
        after_version,
        spec_diff,
        revisions,
        comments,
    })
}

/// Resolves or reopens a spec comment belonging to `project_id`.
pub fn update_spec_comment(
    store: &Store,
    project_id: &str,
    comment_id: &str,
    status: &str,
    resolution_note: Option<&str>,
    actor: &str,
    now: i64,
) -> Result<SpecComment, WorkError> {
    update_spec_comment_in_db(
        store.db(),
        project_id,
        comment_id,
        status,
        resolution_note,
        actor,
        now,
    )
}

fn update_spec_comment_in_db(
    db: &Db,
    project_id: &str,
    comment_id: &str,
    status: &str,
    resolution_note: Option<&str>,
    actor: &str,
    now: i64,
) -> Result<SpecComment, WorkError> {
    if !matches!(status, "open" | "resolved") {
        return Err(WorkError::Invalid(format!(
            "spec comment status must be 'open' or 'resolved', got '{status}'"
        )));
    }
    let existing = db
        .query_opt(
            "SELECT id, project_id, spec_version, heading, quote, line_start, body, author,
                    status, resolution_note, created_at, resolved_at, resolved_by
             FROM spec_comments
             WHERE id = ?1 AND project_id = ?2",
            &[comment_id.into(), project_id.into()],
            spec_comment_from_row,
        )?
        .ok_or_else(|| WorkError::NotFound(comment_id.to_string()))?;
    let (resolved_at, resolved_by, note) = if status == "resolved" {
        (
            Some(now),
            Some(actor),
            resolution_note.or(existing.resolution_note.as_deref()),
        )
    } else {
        (None, None, resolution_note)
    };
    db.execute(
        "UPDATE spec_comments
         SET status = ?2, resolution_note = ?3, resolved_at = ?4, resolved_by = ?5
         WHERE id = ?1 AND project_id = ?6",
        &[
            comment_id.into(),
            status.into(),
            note.into(),
            resolved_at.into(),
            resolved_by.into(),
            project_id.into(),
        ],
    )?;
    db.query_opt(
        "SELECT id, project_id, spec_version, heading, quote, line_start, body, author,
                status, resolution_note, created_at, resolved_at, resolved_by
         FROM spec_comments
         WHERE id = ?1 AND project_id = ?2",
        &[comment_id.into(), project_id.into()],
        spec_comment_from_row,
    )?
    .ok_or_else(|| WorkError::NotFound(comment_id.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_build_requires_approval_and_repo_then_launches_default_workflow_idempotently() {
        let store = Store::in_memory().unwrap();
        let project = create_plan(
            &store,
            &CreatePlanInput {
                name: "Auth Refactor".to_string(),
                summary: "Unify auth".to_string(),
                spec: "# Auth\nMove to JWT.".to_string(),
                repo: Some("org/repo".to_string()),
                ..CreatePlanInput::default()
            },
            "alice",
            1_000,
        )
        .unwrap();

        // Draft plan cannot build yet.
        assert!(matches!(
            start_build(
                &store,
                &project.id,
                &StartBuildRequest::default(),
                "alice",
                1_010
            ),
            Err(WorkError::Conflict(_))
        ));

        // Approve plan.
        let (review, _) = submit_review(
            &store,
            &project.id,
            &ReviewRequest {
                status: Some(ApprovalStatus::Approved),
                note: Some("Looks great".to_string()),
                ..ReviewRequest::default()
            },
            "alice",
            1_020,
        )
        .unwrap();
        assert_eq!(review.project.approval_status, ApprovalStatus::Approved);

        // Start build launches Default Plan Workflow and sets branch + status=started.
        let started = start_build(
            &store,
            &project.id,
            &StartBuildRequest::default(),
            "alice",
            1_030,
        )
        .unwrap();
        assert!(!started.already_active);
        assert_eq!(started.workflow_run.project_id, project.id);
        let entry_run = started.run.unwrap();
        assert_eq!(entry_run.step_key.as_deref(), Some("implement"));
        let refreshed = store.project(&project.id).unwrap();
        assert_eq!(refreshed.status, ProjectStatus::Started);
        assert!(
            refreshed
                .branch
                .as_deref()
                .unwrap()
                .starts_with("plan/prj-")
        );

        // Second start_build returns existing active run without creating a duplicate.
        let again = start_build(
            &store,
            &project.id,
            &StartBuildRequest::default(),
            "alice",
            1_040,
        )
        .unwrap();
        assert!(again.already_active);
        assert_eq!(again.workflow_run.id, started.workflow_run.id);
    }

    #[test]
    fn submit_review_tracks_revisions_inline_comments_and_conflicts() {
        let store = Store::in_memory().unwrap();
        let project = create_plan(
            &store,
            &CreatePlanInput {
                name: "Spec Test".to_string(),
                spec: "line 1\nline 2".to_string(),
                ..CreatePlanInput::default()
            },
            "alice",
            1_000,
        )
        .unwrap();

        let (res, _) = submit_review(
            &store,
            &project.id,
            &ReviewRequest {
                spec: Some("line 1\nline 2 updated\nline 3".to_string()),
                base_spec_version: Some(1),
                comments: vec![NewSpecComment {
                    heading: Some("Intro".to_string()),
                    quote: Some("line 2".to_string()),
                    line_start: Some(2),
                    body: "Clarify behavior".to_string(),
                }],
                ..ReviewRequest::default()
            },
            "bob",
            1_010,
        )
        .unwrap();
        assert_eq!(res.project.spec_version, 2);
        assert_eq!(res.comments_added.len(), 1);

        let view = get_plan_review(&store, &project.id, Some(1)).unwrap();
        assert!(view.spec_diff.unwrap().contains("+line 2 updated"));

        // Stale base_spec_version conflicts.
        let conflict = submit_review(
            &store,
            &project.id,
            &ReviewRequest {
                spec: Some("stale write".to_string()),
                base_spec_version: Some(1),
                ..ReviewRequest::default()
            },
            "carol",
            1_020,
        );
        assert!(matches!(conflict, Err(WorkError::Conflict(_))));
    }

    #[test]
    fn start_build_resumes_paused_workflow_from_current_step_and_supports_restart() {
        let store = Store::in_memory().unwrap();
        let project = create_plan(
            &store,
            &CreatePlanInput {
                name: "Durable Build".to_string(),
                repo: Some("phin-tech/demo".to_string()),
                spec: "Build it".to_string(),
                ..CreatePlanInput::default()
            },
            "alice",
            1_000,
        )
        .unwrap();
        submit_review(
            &store,
            &project.id,
            &ReviewRequest {
                status: Some(ApprovalStatus::Approved),
                note: Some("ship".to_string()),
                ..ReviewRequest::default()
            },
            "alice",
            1_005,
        )
        .unwrap();

        // 1. Start build -> enters `implement`.
        let first = start_build(
            &store,
            &project.id,
            &StartBuildRequest::default(),
            "alice",
            1_010,
        )
        .unwrap();
        let wf_id = first.workflow_run.id.clone();
        let impl_run = first.run.unwrap();
        assert_eq!(impl_run.step_key.as_deref(), Some("implement"));

        // 2. Finish `implement` -> advances to `code_review`.
        let claimed =
            automation::claim_run_by_id(&store, &impl_run.id, "worker-1", 300, 1_020).unwrap();
        let after_impl = automation::finish_run(
            &store,
            &claimed.id,
            "worker-1",
            &automation::FinishRunInput {
                outcome: crate::state::RunOutcome::Done,
                comment: Some("Done".to_string()),
                error: None,
                usage: Default::default(),
                defer_advance: false,
                worker_reaped: false,
            },
            1_030,
        )
        .unwrap();
        assert_eq!(
            after_impl
                .next_run
                .as_ref()
                .and_then(|r| r.step_key.as_deref()),
            Some("code_review")
        );

        // 3. Pause workflow at `code_review`.
        let paused = automation::pause_workflow_run(&store, &wf_id, "alice", 1_040).unwrap();
        assert_eq!(paused.status, crate::state::WorkflowRunStatus::Paused);
        assert_eq!(paused.current_step.as_deref(), Some("code_review"));

        // 4. Calling `start_build` again resumes the SAME WorkflowRun at `code_review`
        //    (does NOT restart `implement`).
        let resumed = start_build(
            &store,
            &project.id,
            &StartBuildRequest::default(),
            "alice",
            1_050,
        )
        .unwrap();
        assert_eq!(resumed.workflow_run.id, wf_id);
        assert_eq!(
            resumed.run.as_ref().and_then(|r| r.step_key.as_deref()),
            Some("code_review")
        );
        assert_eq!(resumed.run.as_ref().map(|r| r.attempt), Some(2));

        // 5. Pause again and call `start_build` with `restart: true` -> starts fresh from `implement`.
        automation::pause_workflow_run(&store, &wf_id, "alice", 1_060).unwrap();
        let fresh = start_build(
            &store,
            &project.id,
            &StartBuildRequest {
                restart: true,
                ..StartBuildRequest::default()
            },
            "alice",
            1_070,
        )
        .unwrap();
        assert_ne!(fresh.workflow_run.id, wf_id);
        assert_eq!(
            fresh.run.as_ref().and_then(|r| r.step_key.as_deref()),
            Some("implement")
        );
    }
}
