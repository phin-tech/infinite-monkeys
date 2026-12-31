//! Plan authoring, DAG cycle validation, readiness/bottleneck analysis, and step execution for `infinite-monkeys`.
//!
//! All multi-row writes run inside a transaction (`with_transaction`) so a validation or storage error leaves the store
//! untouched.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::automation::{self, EnqueueRun, Run};
use crate::checklist::{self, Checkbox};
use crate::db::{Db, DbRow};
use crate::state::{ApprovalStatus, IssueState, LinkKind, ProjectStatus};
use crate::store::{
    Attachment, Comment, Issue, IssueDraft, IssuePatch, Link, Milestone, Project, ProjectPatch,
    Store, WorkError, new_id, parse_col,
};

// -----------------------------------------------------------------------------
// Batch plan authoring types
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct PlanMilestoneInput {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub target_date: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlanIssueInput {
    #[serde(rename = "ref")]
    pub ref_key: Option<String>,
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub milestone: Option<String>,
    #[serde(default)]
    pub priority: i64,
    #[serde(default)]
    pub labels: Vec<String>,
    pub parent: Option<String>,
    #[serde(default)]
    pub blocked_by: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreatePlanInput {
    pub name: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub spec: String,
    pub status: Option<ProjectStatus>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub default_branch: Option<String>,
    #[serde(default)]
    pub milestones: Vec<PlanMilestoneInput>,
    #[serde(default)]
    pub issues: Vec<PlanIssueInput>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AddStepsInput {
    #[serde(default)]
    pub milestones: Vec<PlanMilestoneInput>,
    #[serde(default)]
    pub issues: Vec<PlanIssueInput>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanCreated {
    pub project: Project,
    pub milestones: Vec<Milestone>,
    pub refs: BTreeMap<String, String>,
    pub issues: Vec<Issue>,
    pub ready: Vec<Issue>,
}

// -----------------------------------------------------------------------------
// Plan status & bottleneck types
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct PlanCounts {
    pub total: usize,
    pub done: usize,
    pub in_progress: usize,
    pub in_review: usize,
    pub ready: usize,
    pub blocked: usize,
    pub canceled: usize,
    pub criteria_done: usize,
    pub criteria_total: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct MilestoneRollup {
    pub milestone: Option<Milestone>,
    pub total: usize,
    pub done: usize,
    pub ready: usize,
    pub blocked: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockedIssue {
    pub issue: Issue,
    pub blocked_by: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Bottleneck {
    pub issue: Issue,
    pub unblocks_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanStatus {
    pub project: Project,
    pub counts: PlanCounts,
    pub milestones: Vec<MilestoneRollup>,
    pub ready: Vec<Issue>,
    pub in_progress: Vec<Issue>,
    pub blocked: Vec<BlockedIssue>,
    pub bottlenecks: Vec<Bottleneck>,
}

// -----------------------------------------------------------------------------
// Step execution types
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct NextStepContext {
    pub issue: Issue,
    pub criteria: Vec<Checkbox>,
    pub links: Vec<Link>,
    pub attachments: Vec<Attachment>,
    pub comments: Vec<Comment>,
    pub project_summary: String,
    pub project_spec: String,
    pub project_repo: Option<String>,
    pub project_default_branch: Option<String>,
    pub blocker_comments: Vec<Comment>,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CompleteStepInput {
    #[serde(default)]
    pub check_items: Vec<String>,
    #[serde(default)]
    pub check_all: bool,
    #[serde(default)]
    pub verification: String,
    #[serde(default)]
    pub attachments: Vec<String>,
    #[serde(default)]
    pub state: Option<IssueState>,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct StepCompleted {
    pub issue: Issue,
    pub newly_ready: Vec<Issue>,
    pub comment: Option<Comment>,
}

// -----------------------------------------------------------------------------
// Internal validation representation
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum NodeRef {
    Existing(String),
    Batch(usize),
}

impl NodeRef {
    fn label(&self, batch_labels: &[String]) -> String {
        match self {
            NodeRef::Existing(id) => id.clone(),
            NodeRef::Batch(index) => batch_labels[*index].clone(),
        }
    }
}

struct ValidatedBatch {
    batch_refs: HashMap<String, usize>,
    resolved_parents: Vec<Option<NodeRef>>,
    resolved_blockers: Vec<Vec<NodeRef>>,
}

// -----------------------------------------------------------------------------
// Public API: batch authoring
// -----------------------------------------------------------------------------

/// Creates a new Project together with its Milestones, Issues, and dependency links atomically.
pub fn create_plan(
    store: &Store,
    input: &CreatePlanInput,
    actor: &str,
    now: i64,
) -> Result<PlanCreated, WorkError> {
    if input.name.trim().is_empty() {
        return Err(WorkError::Invalid(
            "project name must not be empty".to_string(),
        ));
    }

    let empty_existing_milestones = HashMap::new();
    let validated = validate_batch(
        store,
        &empty_existing_milestones,
        &input.milestones,
        &input.issues,
        false,
    )?;

    store.db().with_transaction(|_| {
        let mut project = store.create_project_with_repo(
            &input.name,
            &input.summary,
            &input.spec,
            input.repo.as_deref(),
            input.default_branch.as_deref(),
            actor,
            now,
        )?;
        if let Some(status) = input.status
            && status != project.status
        {
            project = store.update_project(
                &project.id,
                &ProjectPatch {
                    status: Some(status),
                    ..ProjectPatch::default()
                },
                now,
            )?;
        }

        let (created_milestones, milestone_ids) =
            insert_milestones(store, &project.id, &input.milestones, 0.0, now)?;
        let (created_issues, refs) = insert_issues_and_links(
            store,
            &project.id,
            &input.issues,
            &milestone_ids,
            &validated,
            0.0,
            now,
        )?;

        store.record_event(
            Some(&project.id),
            None,
            actor,
            "created",
            &json!({
                "name": project.name,
                "milestones": created_milestones.len(),
                "issues": created_issues.len(),
            }),
            now,
        )?;

        let ready = plan_status(store, &project.id, now)?.ready;
        Ok(PlanCreated {
            project,
            milestones: created_milestones,
            refs,
            issues: created_issues,
            ready,
        })
    })
}

/// Appends Milestones, Issues, and dependency links to an existing Project atomically.
pub fn add_steps(
    store: &Store,
    project_id: &str,
    input: &AddStepsInput,
    actor: &str,
    now: i64,
) -> Result<PlanCreated, WorkError> {
    let project = store.project(project_id)?;
    let existing_milestones = store.milestones(project_id)?;
    let existing_issues = store.project_issues(project_id)?;

    let mut existing_milestone_map = HashMap::new();
    let mut next_milestone_pos = 0.0_f64;
    for milestone in &existing_milestones {
        existing_milestone_map.insert(milestone.name.clone(), milestone.id.clone());
        if milestone.position > next_milestone_pos {
            next_milestone_pos = milestone.position;
        }
    }
    let next_issue_pos = existing_issues
        .iter()
        .map(|issue| issue.position)
        .fold(0.0_f64, f64::max);

    let validated = validate_batch(
        store,
        &existing_milestone_map,
        &input.milestones,
        &input.issues,
        true,
    )?;

    store.db().with_transaction(|_| {
        let (created_milestones, mut new_milestone_ids) = insert_milestones(
            store,
            &project.id,
            &input.milestones,
            next_milestone_pos,
            now,
        )?;
        for (name, id) in existing_milestone_map {
            new_milestone_ids.entry(name).or_insert(id);
        }

        let (created_issues, refs) = insert_issues_and_links(
            store,
            &project.id,
            &input.issues,
            &new_milestone_ids,
            &validated,
            next_issue_pos,
            now,
        )?;

        store.record_event(
            Some(&project.id),
            None,
            actor,
            "created",
            &json!({
                "added_milestones": created_milestones.len(),
                "added_issues": created_issues.len(),
            }),
            now,
        )?;

        let ready = plan_status(store, &project.id, now)?.ready;
        Ok(PlanCreated {
            project,
            milestones: created_milestones,
            refs,
            issues: created_issues,
            ready,
        })
    })
}

// -----------------------------------------------------------------------------
// Public API: status & bottlenecks
// -----------------------------------------------------------------------------

/// Computes counts, milestone rollups, the ordered ready queue, blocked issues, and bottlenecks.
pub fn plan_status(store: &Store, project_id: &str, now: i64) -> Result<PlanStatus, WorkError> {
    let project = store.project(project_id)?;
    let milestones = store.milestones(project_id)?;
    let issues = store.project_issues(project_id)?;
    let links = store.links_for_project(project_id)?;

    let milestone_order: HashMap<&str, usize> = milestones
        .iter()
        .enumerate()
        .map(|(index, milestone)| (milestone.id.as_str(), index))
        .collect();

    let project_issue_states: HashMap<&str, IssueState> = issues
        .iter()
        .map(|issue| (issue.id.as_str(), issue.state))
        .collect();

    // Load states for any external blockers outside this project so cross-project links are evaluated accurately.
    let mut external_blocker_ids = HashSet::new();
    for link in &links {
        if link.kind == LinkKind::Blocks
            && project_issue_states.contains_key(link.other.as_str())
            && !project_issue_states.contains_key(link.issue.as_str())
        {
            external_blocker_ids.insert(link.issue.clone());
        }
    }
    let external_states = fetch_issue_states(store.db(), &external_blocker_ids)?;

    let mut open_blockers_by_issue: HashMap<&str, BTreeSet<String>> = HashMap::new();
    let mut outgoing_blocks: HashMap<&str, Vec<&str>> = HashMap::new();

    for link in &links {
        if link.kind != LinkKind::Blocks {
            continue;
        }
        let blocker_state = project_issue_states
            .get(link.issue.as_str())
            .copied()
            .or_else(|| external_states.get(&link.issue).copied());

        if let Some(state) = blocker_state
            && state.is_open()
            && project_issue_states.contains_key(link.other.as_str())
        {
            open_blockers_by_issue
                .entry(link.other.as_str())
                .or_default()
                .insert(link.issue.clone());
        }
        if project_issue_states.contains_key(link.issue.as_str())
            && project_issue_states.contains_key(link.other.as_str())
        {
            outgoing_blocks
                .entry(link.issue.as_str())
                .or_default()
                .push(link.other.as_str());
        }
    }

    let mut counts = PlanCounts {
        total: issues.len(),
        done: 0,
        in_progress: 0,
        in_review: 0,
        ready: 0,
        blocked: 0,
        canceled: 0,
        criteria_done: 0,
        criteria_total: 0,
    };

    let mut ready_ids = HashSet::new();
    let mut blocked_ids = HashSet::new();
    let mut ready = Vec::new();
    let mut in_progress = Vec::new();
    let mut blocked = Vec::new();

    for issue in &issues {
        let (done_boxes, total_boxes) = checklist::counts(&issue.body);
        counts.criteria_done += done_boxes;
        counts.criteria_total += total_boxes;

        let open_blockers = open_blockers_by_issue
            .get(issue.id.as_str())
            .map(|set| set.iter().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        let has_active_lease = issue.lease_until.is_some_and(|until| until > now);

        match issue.state {
            IssueState::Done => counts.done += 1,
            IssueState::Canceled => counts.canceled += 1,
            IssueState::InProgress => {
                counts.in_progress += 1;
                in_progress.push(issue.clone());
            }
            IssueState::InReview => counts.in_review += 1,
            IssueState::Backlog | IssueState::Todo => {}
        }

        if issue.state.is_open() && !open_blockers.is_empty() {
            counts.blocked += 1;
            blocked_ids.insert(issue.id.as_str());
            blocked.push(BlockedIssue {
                issue: issue.clone(),
                blocked_by: open_blockers,
            });
        } else if issue.state == IssueState::Todo && !has_active_lease {
            counts.ready += 1;
            ready_ids.insert(issue.id.as_str());
            ready.push(issue.clone());
        }
    }

    ready.sort_by(|a, b| compare_issue_order(a, b, &milestone_order));
    in_progress.sort_by(|a, b| compare_issue_order(a, b, &milestone_order));
    blocked.sort_by(|a, b| compare_issue_order(&a.issue, &b.issue, &milestone_order));

    // Rollups per Milestone, followed by unmilestoned Issues if any exist.
    let mut milestone_rollups = Vec::with_capacity(milestones.len() + 1);
    for milestone in &milestones {
        let mut rollup = MilestoneRollup {
            milestone: Some(milestone.clone()),
            total: 0,
            done: 0,
            ready: 0,
            blocked: 0,
        };
        for issue in &issues {
            if issue.milestone.as_deref() == Some(milestone.id.as_str()) {
                tally_rollup(&mut rollup, issue, &ready_ids, &blocked_ids);
            }
        }
        milestone_rollups.push(rollup);
    }

    let mut unmilestoned = MilestoneRollup {
        milestone: None,
        total: 0,
        done: 0,
        ready: 0,
        blocked: 0,
    };
    for issue in &issues {
        if issue.milestone.is_none() {
            tally_rollup(&mut unmilestoned, issue, &ready_ids, &blocked_ids);
        }
    }
    if unmilestoned.total > 0 {
        milestone_rollups.push(unmilestoned);
    }

    // Bottlenecks: open issues ranked by distinct open downstream issues reachable through open `blocks` edges.
    let mut bottlenecks = Vec::new();
    for issue in &issues {
        if !issue.state.is_open() {
            continue;
        }
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        queue.push_back(issue.id.as_str());
        while let Some(current) = queue.pop_front() {
            if let Some(next_list) = outgoing_blocks.get(current) {
                for &next in next_list {
                    if next == issue.id.as_str() {
                        continue;
                    }
                    let Some(&state) = project_issue_states.get(next) else {
                        continue;
                    };
                    if state.is_open() && visited.insert(next) {
                        queue.push_back(next);
                    }
                }
            }
        }
        if !visited.is_empty() {
            bottlenecks.push(Bottleneck {
                issue: issue.clone(),
                unblocks_count: visited.len(),
            });
        }
    }
    bottlenecks.sort_by(|a, b| {
        b.unblocks_count
            .cmp(&a.unblocks_count)
            .then_with(|| compare_issue_order(&a.issue, &b.issue, &milestone_order))
    });

    Ok(PlanStatus {
        project,
        counts,
        milestones: milestone_rollups,
        ready,
        in_progress,
        blocked,
        bottlenecks,
    })
}

// -----------------------------------------------------------------------------
// Public API: step execution & Markdown export
// -----------------------------------------------------------------------------

/// Claims the top ready Issue in `project_id`, moves it to `in_progress`, and returns full execution context.
pub fn next_step(
    store: &Store,
    project_id: &str,
    agent: &str,
    lease_secs: i64,
    force: bool,
    now: i64,
) -> Result<Option<NextStepContext>, WorkError> {
    let project = store.project(project_id)?;
    let warning = if project.approval_status != ApprovalStatus::Approved {
        if !force {
            return Err(WorkError::Conflict(
                "project is not approved yet; approve it or pass force=true".to_string(),
            ));
        }
        Some(format!(
            "project approval status is '{}' (not approved); proceeding with force",
            project.approval_status
        ))
    } else {
        None
    };

    let status = plan_status(store, project_id, now)?;
    let Some(candidate) = status.ready.into_iter().next() else {
        return Ok(None);
    };

    let issue = store.db().with_transaction(|_| {
        let claimed = store.claim(&candidate.id, agent, now, lease_secs)?;
        let (moved, _) = store.update_issue(
            &claimed.id,
            &IssuePatch {
                state: Some(IssueState::InProgress),
                ..IssuePatch::default()
            },
            now,
        )?;
        store.record_event(
            Some(&project.id),
            Some(&moved.id),
            agent,
            "claimed",
            &json!({
                "lease_until": moved.lease_until,
                "forced": warning.is_some(),
            }),
            now,
        )?;
        Ok::<_, WorkError>(moved)
    })?;

    let criteria = checklist::checkboxes(&issue.body);
    let links = store.links_for_issue(&issue.id)?;
    let attachments = store.attachments(&issue.id)?;
    let comments = store.comments(&issue.id)?;

    // Gather handoff comments from direct blockers that have completed.
    let mut blocker_comments = Vec::new();
    let mut seen_blockers = HashSet::new();
    for link in &links {
        if link.kind == LinkKind::Blocks
            && link.other == issue.id
            && seen_blockers.insert(&link.issue)
        {
            let blocker = store.issue(&link.issue)?;
            if blocker.state.is_done() {
                blocker_comments.extend(store.comments(&blocker.id)?);
            }
        }
    }

    Ok(Some(NextStepContext {
        issue,
        criteria,
        links,
        attachments,
        comments,
        project_summary: project.summary,
        project_spec: project.spec,
        project_repo: project.repo,
        project_default_branch: Some(project.default_branch),
        blocker_comments,
        warning,
    }))
}

/// Checks acceptance criteria, records verification/attachments, closes the Issue, and returns newly ready Issues.
pub fn complete_step(
    store: &Store,
    issue_id: &str,
    agent: &str,
    input: &CompleteStepInput,
    now: i64,
) -> Result<StepCompleted, WorkError> {
    let current = store.issue(issue_id)?;
    if let (Some(by), Some(until)) = (&current.claimed_by, current.lease_until)
        && by != agent
        && until > now
        && !input.force
    {
        return Err(WorkError::Held {
            id: issue_id.to_string(),
            by: by.clone(),
            until,
        });
    }

    let target_state = input.state.unwrap_or(IssueState::Done);
    let mut body = current.body.clone();
    if input.check_all {
        let boxes = checklist::checkboxes(&body);
        for box_item in boxes {
            if !box_item.ticked {
                body = checklist::set_checkbox(&body, &box_item.index.to_string(), true)
                    .map_err(|error| WorkError::Invalid(error.to_string()))?;
            }
        }
    } else {
        for item in &input.check_items {
            body = checklist::set_checkbox(&body, item, true)
                .map_err(|error| WorkError::Invalid(error.to_string()))?;
        }
    }

    if target_state == IssueState::Done && !input.force {
        let unticked: Vec<Checkbox> = checklist::checkboxes(&body)
            .into_iter()
            .filter(|box_item| !box_item.ticked)
            .collect();
        if !unticked.is_empty() {
            let listing = unticked
                .iter()
                .map(|box_item| format!("{}. {}", box_item.index, box_item.text))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(WorkError::Conflict(format!(
                "cannot complete {issue_id}: unticked acceptance criteria: {listing}"
            )));
        }
    }

    // Track which same-project issues are currently blocked by this open issue before we close it.
    let previously_blocked_ids: HashSet<String> = match (&current.project, current.state.is_open())
    {
        (Some(project_id), true) => {
            let links = store.links_for_issue(issue_id)?;
            let mut ids = HashSet::new();
            for link in links {
                if link.kind == LinkKind::Blocks && link.issue == issue_id {
                    let other = store.issue(&link.other)?;
                    if other.project.as_deref() == Some(project_id.as_str())
                        && other.state == IssueState::Todo
                    {
                        ids.insert(other.id);
                    }
                }
            }
            ids
        }
        _ => HashSet::new(),
    };

    store.db().with_transaction(|_| {
        let verification = if input.verification.is_empty() {
            None
        } else {
            Some(input.verification.clone())
        };
        store.update_issue(
            issue_id,
            &IssuePatch {
                body: Some(body),
                state: Some(target_state),
                verification,
                ..IssuePatch::default()
            },
            now,
        )?;

        // Clear lease unconditionally (including forced completions or unleased issues).
        store.db().execute(
            "UPDATE issues SET claimed_by = NULL, lease_until = NULL, updated_at = ?2 WHERE id = ?1",
            &[issue_id.into(), now.into()],
        )?;
        let updated = store.issue(issue_id)?;

        for url in &input.attachments {
            match store.attach_url(issue_id, url, "", agent, now) {
                Ok(_) => {}
                Err(WorkError::Conflict(_)) => {}
                Err(error) => return Err(error),
            }
        }

        let comment = if !input.verification.trim().is_empty() {
            Some(store.comment(issue_id, agent, &input.verification, now)?)
        } else {
            None
        };

        store.record_event(
            updated.project.as_deref(),
            Some(&updated.id),
            agent,
            "completed",
            &json!({
                "state": target_state,
                "forced": input.force,
                "verification": input.verification,
            }),
            now,
        )?;

        let newly_ready = if !target_state.is_open()
            && !previously_blocked_ids.is_empty()
            && let Some(project_id) = updated.project.as_deref()
        {
            plan_status(store, project_id, now)?
                .ready
                .into_iter()
                .filter(|issue| previously_blocked_ids.contains(&issue.id))
                .collect()
        } else {
            Vec::new()
        };

        Ok(StepCompleted {
            issue: updated,
            newly_ready,
            comment,
        })
    })
}

/// Toggles one checkbox on an Issue body, records an event, and returns the updated Issue and checklist.
pub fn check_issue_item(
    store: &Store,
    issue_id: &str,
    item: &str,
    done: bool,
    actor: &str,
    now: i64,
) -> Result<(Issue, Vec<Checkbox>), WorkError> {
    let current = store.issue(issue_id)?;
    let updated_body = checklist::set_checkbox(&current.body, item, done)
        .map_err(|error| WorkError::Invalid(error.to_string()))?;

    store.db().with_transaction(|_| {
        let (updated, _) = store.update_issue(
            issue_id,
            &IssuePatch {
                body: Some(updated_body),
                ..IssuePatch::default()
            },
            now,
        )?;
        store.record_event(
            updated.project.as_deref(),
            Some(&updated.id),
            actor,
            "checkbox_updated",
            &json!({ "item": item, "done": done }),
            now,
        )?;
        let criteria = checklist::checkboxes(&updated.body);
        Ok((updated, criteria))
    })
}

/// Exports a Project plan, progress summary, Milestones, and Issues as clean Markdown.
pub fn render_markdown(store: &Store, project_id: &str, now: i64) -> Result<String, WorkError> {
    let status = plan_status(store, project_id, now)?;
    let milestones = store.milestones(project_id)?;
    let issues = store.project_issues(project_id)?;
    let links = store.links_for_project(project_id)?;

    let mut links_by_issue: HashMap<&str, Vec<String>> = HashMap::new();
    for link in &links {
        match link.kind {
            LinkKind::Blocks => {
                links_by_issue
                    .entry(link.issue.as_str())
                    .or_default()
                    .push(format!("blocks {}", link.other));
                links_by_issue
                    .entry(link.other.as_str())
                    .or_default()
                    .push(format!("blocked by {}", link.issue));
            }
            LinkKind::Related => {
                links_by_issue
                    .entry(link.issue.as_str())
                    .or_default()
                    .push(format!("related to {}", link.other));
                links_by_issue
                    .entry(link.other.as_str())
                    .or_default()
                    .push(format!("related to {}", link.issue));
            }
            LinkKind::Duplicate => {
                links_by_issue
                    .entry(link.issue.as_str())
                    .or_default()
                    .push(format!("duplicate of {}", link.other));
            }
        }
    }

    let project = &status.project;
    let mut out = String::new();
    let _ = writeln!(out, "# {} ({})", project.name, project.id);
    let _ = writeln!(out);
    let _ = writeln!(out, "- **Status:** {}", project.status);
    if let Some(ref repo) = project.repo {
        let _ = writeln!(out, "- **Repo:** {repo}");
        let _ = writeln!(out, "- **Default branch:** {}", project.default_branch);
    }
    match (&project.approved_by, &project.approval_note) {
        (Some(by), Some(note)) if !note.is_empty() => {
            let _ = writeln!(
                out,
                "- **Approval:** {} (by {by}: {note})",
                project.approval_status
            );
        }
        (Some(by), _) => {
            let _ = writeln!(out, "- **Approval:** {} (by {by})", project.approval_status);
        }
        _ => {
            let _ = writeln!(out, "- **Approval:** {}", project.approval_status);
        }
    }

    if !project.summary.trim().is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "{}", project.summary.trim());
    }

    if !project.spec.trim().is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Spec");
        let _ = writeln!(out);
        let _ = writeln!(out, "{}", project.spec.trim());
    }

    let counts = &status.counts;
    let _ = writeln!(out);
    let _ = writeln!(out, "## Progress");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- **Issues:** {}/{} done ({} ready, {} in progress, {} in review, {} blocked, {} canceled)",
        counts.done,
        counts.total,
        counts.ready,
        counts.in_progress,
        counts.in_review,
        counts.blocked,
        counts.canceled
    );
    if counts.criteria_total > 0 {
        let _ = writeln!(
            out,
            "- **Criteria:** {}/{} complete",
            counts.criteria_done, counts.criteria_total
        );
    }

    for milestone in &milestones {
        let _ = writeln!(out);
        match &milestone.target_date {
            Some(date) => {
                let _ = writeln!(out, "## {} (target: {date})", milestone.name);
            }
            None => {
                let _ = writeln!(out, "## {}", milestone.name);
            }
        }
        if !milestone.description.trim().is_empty() {
            let _ = writeln!(out);
            let _ = writeln!(out, "{}", milestone.description.trim());
        }
        let section_issues: Vec<&Issue> = issues
            .iter()
            .filter(|issue| issue.milestone.as_deref() == Some(milestone.id.as_str()))
            .collect();
        write_markdown_issues(&mut out, &section_issues, &links_by_issue, now);
    }

    let unmilestoned: Vec<&Issue> = issues
        .iter()
        .filter(|issue| issue.milestone.is_none())
        .collect();
    if !unmilestoned.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Unmilestoned");
        write_markdown_issues(&mut out, &unmilestoned, &links_by_issue, now);
    }

    Ok(out)
}

fn write_markdown_issues(
    out: &mut String,
    issues: &[&Issue],
    links_by_issue: &HashMap<&str, Vec<String>>,
    now: i64,
) {
    if issues.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "_No issues._");
        return;
    }
    let _ = writeln!(out);
    for issue in issues {
        let marker = match issue.state {
            IssueState::Done => "x",
            IssueState::Canceled => "-",
            IssueState::InProgress | IssueState::InReview => "~",
            IssueState::Backlog | IssueState::Todo => " ",
        };
        let mut meta = vec![issue.state.to_string()];
        if issue.priority > 0 {
            meta.push(format!("p{}", issue.priority));
        }
        if !issue.labels.is_empty() {
            meta.push(format!("labels: {}", issue.labels.join(", ")));
        }
        if let Some(by) = &issue.claimed_by {
            if issue.lease_until.is_some_and(|until| until > now) {
                meta.push(format!("claimed by {by}"));
            } else {
                meta.push(format!("lease expired: {by}"));
            }
        }
        let _ = writeln!(
            out,
            "- [{marker}] **{}** {} ({})",
            issue.id,
            issue.title,
            meta.join(", ")
        );
        for box_item in checklist::checkboxes(&issue.body) {
            let mark = if box_item.ticked { "x" } else { " " };
            let _ = writeln!(out, "  - [{mark}] {}", box_item.text);
        }
        if let Some(issue_links) = links_by_issue.get(issue.id.as_str()) {
            let _ = writeln!(out, "  - Links: {}", issue_links.join("; "));
        }
    }
}

// -----------------------------------------------------------------------------
// Validation, DAG cycle detection, and transaction helpers
// -----------------------------------------------------------------------------

fn validate_batch(
    store: &Store,
    existing_milestones: &HashMap<String, String>,
    milestones: &[PlanMilestoneInput],
    issues: &[PlanIssueInput],
    include_existing_edges: bool,
) -> Result<ValidatedBatch, WorkError> {
    let mut known_milestones: HashSet<&str> =
        existing_milestones.keys().map(String::as_str).collect();
    let mut batch_milestone_names = HashSet::new();
    for milestone in milestones {
        if milestone.name.trim().is_empty() {
            return Err(WorkError::Invalid(
                "milestone name must not be empty".to_string(),
            ));
        }
        if !batch_milestone_names.insert(milestone.name.as_str()) {
            return Err(WorkError::Invalid(format!(
                "duplicate milestone name '{}'",
                milestone.name
            )));
        }
        known_milestones.insert(milestone.name.as_str());
    }

    let mut batch_refs = HashMap::new();
    let mut batch_labels = Vec::with_capacity(issues.len());
    for (index, issue) in issues.iter().enumerate() {
        if issue.title.trim().is_empty() {
            return Err(WorkError::Invalid(
                "issue title must not be empty".to_string(),
            ));
        }
        if let Some(ref_key) = &issue.ref_key {
            if ref_key.trim().is_empty() {
                return Err(WorkError::Invalid(
                    "issue ref must not be empty".to_string(),
                ));
            }
            if batch_refs.insert(ref_key.clone(), index).is_some() {
                return Err(WorkError::Invalid(format!(
                    "duplicate issue ref '{ref_key}'"
                )));
            }
            batch_labels.push(ref_key.clone());
        } else {
            batch_labels.push(format!("step#{}", index + 1));
        }
        if let Some(milestone_name) = &issue.milestone
            && !known_milestones.contains(milestone_name.as_str())
        {
            return Err(WorkError::Invalid(format!(
                "unknown milestone '{milestone_name}' on issue '{}'",
                issue.title
            )));
        }
    }

    let mut resolved_parents = Vec::with_capacity(issues.len());
    let mut resolved_blockers = Vec::with_capacity(issues.len());
    for issue in issues {
        let parent = match &issue.parent {
            Some(reference) => Some(resolve_issue_ref(store, &batch_refs, reference)?),
            None => None,
        };
        resolved_parents.push(parent);

        let mut blockers = Vec::with_capacity(issue.blocked_by.len());
        let mut seen = HashSet::new();
        for reference in &issue.blocked_by {
            let node = resolve_issue_ref(store, &batch_refs, reference)?;
            if seen.insert(node.clone()) {
                blockers.push(node);
            }
        }
        resolved_blockers.push(blockers);
    }

    // Build unified directed graph across `parent -> child` and `blocker -> blocked` edges.
    let mut edges: BTreeMap<NodeRef, BTreeSet<NodeRef>> = BTreeMap::new();
    if include_existing_edges {
        load_existing_edges(store.db(), &mut edges)?;
    }
    for (index, parent) in resolved_parents.iter().enumerate() {
        if let Some(parent_node) = parent {
            edges
                .entry(parent_node.clone())
                .or_default()
                .insert(NodeRef::Batch(index));
        }
    }
    for (index, blockers) in resolved_blockers.iter().enumerate() {
        for blocker in blockers {
            edges
                .entry(blocker.clone())
                .or_default()
                .insert(NodeRef::Batch(index));
        }
    }

    detect_cycle(&edges, &batch_labels)?;

    Ok(ValidatedBatch {
        batch_refs,
        resolved_parents,
        resolved_blockers,
    })
}

fn resolve_issue_ref(
    store: &Store,
    batch_refs: &HashMap<String, usize>,
    reference: &str,
) -> Result<NodeRef, WorkError> {
    if let Some(&index) = batch_refs.get(reference) {
        return Ok(NodeRef::Batch(index));
    }
    match store.issue(reference) {
        Ok(issue) => Ok(NodeRef::Existing(issue.id)),
        Err(WorkError::NotFound(_)) => Err(WorkError::Invalid(format!(
            "reference '{reference}' does not match any ref in this batch or existing issue"
        ))),
        Err(error) => Err(error),
    }
}

fn load_existing_edges(
    db: &Db,
    edges: &mut BTreeMap<NodeRef, BTreeSet<NodeRef>>,
) -> Result<(), WorkError> {
    let parent_rows = db.query_all(
        "SELECT id, parent FROM issues WHERE parent IS NOT NULL",
        &[],
        |row| Ok((row.get_string(0)?, row.get_string(1)?)),
    )?;
    for (child, parent) in parent_rows {
        edges
            .entry(NodeRef::Existing(parent))
            .or_default()
            .insert(NodeRef::Existing(child));
    }

    let link_rows = db.query_all(
        "SELECT issue, other FROM links WHERE kind = 'blocks'",
        &[],
        |row| Ok((row.get_string(0)?, row.get_string(1)?)),
    )?;
    for (blocker, blocked) in link_rows {
        edges
            .entry(NodeRef::Existing(blocker))
            .or_default()
            .insert(NodeRef::Existing(blocked));
    }
    Ok(())
}

/// Three-color DFS detecting cycles across the combined parent and blocking graph.
fn detect_cycle(
    edges: &BTreeMap<NodeRef, BTreeSet<NodeRef>>,
    batch_labels: &[String],
) -> Result<(), WorkError> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Color {
        Visiting,
        Visited,
    }

    fn dfs(
        node: &NodeRef,
        edges: &BTreeMap<NodeRef, BTreeSet<NodeRef>>,
        colors: &mut HashMap<NodeRef, Color>,
        stack: &mut Vec<NodeRef>,
        batch_labels: &[String],
    ) -> Result<(), WorkError> {
        colors.insert(node.clone(), Color::Visiting);
        stack.push(node.clone());
        if let Some(neighbors) = edges.get(node) {
            for next in neighbors {
                match colors.get(next).copied() {
                    Some(Color::Visiting) => {
                        let start = stack.iter().position(|item| item == next).unwrap_or(0);
                        let mut cycle: Vec<String> = stack[start..]
                            .iter()
                            .map(|item| item.label(batch_labels))
                            .collect();
                        cycle.push(next.label(batch_labels));
                        return Err(WorkError::Invalid(format!(
                            "cycle detected in plan graph: {}",
                            cycle.join(" -> ")
                        )));
                    }
                    Some(Color::Visited) => {}
                    None => dfs(next, edges, colors, stack, batch_labels)?,
                }
            }
        }
        stack.pop();
        colors.insert(node.clone(), Color::Visited);
        Ok(())
    }

    let mut colors = HashMap::new();
    let mut stack = Vec::new();
    for node in edges.keys() {
        if !colors.contains_key(node) {
            dfs(node, edges, &mut colors, &mut stack, batch_labels)?;
        }
    }
    Ok(())
}

fn insert_milestones(
    store: &Store,
    project_id: &str,
    milestones: &[PlanMilestoneInput],
    base_position: f64,
    now: i64,
) -> Result<(Vec<Milestone>, HashMap<String, String>), WorkError> {
    let mut created = Vec::with_capacity(milestones.len());
    let mut name_to_id = HashMap::with_capacity(milestones.len());
    for (index, input) in milestones.iter().enumerate() {
        let position = base_position + (index as f64) + 1.0;
        let milestone = store.add_milestone(
            project_id,
            &input.name,
            &input.description,
            position,
            input.target_date.as_deref(),
            now,
        )?;
        name_to_id.insert(milestone.name.clone(), milestone.id.clone());
        created.push(milestone);
    }
    Ok((created, name_to_id))
}

fn insert_issues_and_links(
    store: &Store,
    project_id: &str,
    issues: &[PlanIssueInput],
    milestone_ids: &HashMap<String, String>,
    validated: &ValidatedBatch,
    base_position: f64,
    now: i64,
) -> Result<(Vec<Issue>, BTreeMap<String, String>), WorkError> {
    let mut batch_ids = Vec::with_capacity(issues.len());
    for (index, input) in issues.iter().enumerate() {
        let milestone = input
            .milestone
            .as_deref()
            .and_then(|name| milestone_ids.get(name))
            .map(String::as_str);
        let position = base_position + (index as f64) + 1.0;
        let issue = store.create_issue_in(
            &IssueDraft {
                title: &input.title,
                body: &input.body,
                project: Some(project_id),
                milestone,
                priority: input.priority,
                position,
                labels: &input.labels,
                ..IssueDraft::default()
            },
            now,
        )?;
        batch_ids.push(issue.id);
    }

    let resolve_id = |node: &NodeRef| -> String {
        match node {
            NodeRef::Existing(id) => id.clone(),
            NodeRef::Batch(index) => batch_ids[*index].clone(),
        }
    };

    for (index, parent) in validated.resolved_parents.iter().enumerate() {
        if let Some(parent_node) = parent {
            let parent_id = resolve_id(parent_node);
            store.update_issue(
                &batch_ids[index],
                &IssuePatch {
                    parent: Some(Some(parent_id)),
                    ..IssuePatch::default()
                },
                now,
            )?;
        }
    }

    for (index, blockers) in validated.resolved_blockers.iter().enumerate() {
        let blocked_id = &batch_ids[index];
        for blocker_node in blockers {
            let blocker_id = resolve_id(blocker_node);
            store.add_link(&blocker_id, blocked_id, LinkKind::Blocks)?;
        }
    }

    let mut refs = BTreeMap::new();
    for (key, &index) in &validated.batch_refs {
        refs.insert(key.clone(), batch_ids[index].clone());
    }

    let mut created = Vec::with_capacity(batch_ids.len());
    for id in &batch_ids {
        created.push(store.issue(id)?);
    }
    Ok((created, refs))
}

fn fetch_issue_states(
    db: &Db,
    ids: &HashSet<String>,
) -> Result<HashMap<String, IssueState>, WorkError> {
    let mut states = HashMap::with_capacity(ids.len());
    for id in ids {
        if let Some(state) = db.query_opt(
            "SELECT state FROM issues WHERE id = ?1",
            &[id.as_str().into()],
            |row| parse_col(IssueState::parse(&row.get_string(0)?)),
        )? {
            states.insert(id.clone(), state);
        }
    }
    Ok(states)
}

fn priority_rank(priority: i64) -> i64 {
    match priority {
        1..=4 => priority,
        p if p > 4 => p,
        _ => i64::MAX,
    }
}

fn compare_issue_order(
    a: &Issue,
    b: &Issue,
    milestone_order: &HashMap<&str, usize>,
) -> std::cmp::Ordering {
    let a_milestone = a
        .milestone
        .as_deref()
        .and_then(|id| milestone_order.get(id).copied())
        .unwrap_or(usize::MAX);
    let b_milestone = b
        .milestone
        .as_deref()
        .and_then(|id| milestone_order.get(id).copied())
        .unwrap_or(usize::MAX);

    a_milestone
        .cmp(&b_milestone)
        .then_with(|| a.position.total_cmp(&b.position))
        .then_with(|| priority_rank(a.priority).cmp(&priority_rank(b.priority)))
        .then_with(|| a.created_at.cmp(&b.created_at))
        .then_with(|| a.id.cmp(&b.id))
}

fn tally_rollup(
    rollup: &mut MilestoneRollup,
    issue: &Issue,
    ready_ids: &HashSet<&str>,
    blocked_ids: &HashSet<&str>,
) {
    rollup.total += 1;
    if issue.state.is_done() {
        rollup.done += 1;
    }
    if ready_ids.contains(issue.id.as_str()) {
        rollup.ready += 1;
    }
    if blocked_ids.contains(issue.id.as_str()) {
        rollup.blocked += 1;
    }
}

// -----------------------------------------------------------------------------
// Spec review rounds, revisions, and inline comments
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
/// Returns an empty string when the two texts are identical.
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

/// Atomically applies a spec review round: optional spec edit (with optimistic concurrency check), new inline
/// comments anchored to the post-edit `spec_version`, comment resolutions, approval status update, event record,
type TriggeredRuns = Vec<(Run, Option<String>)>;

/// lifecycle triggers, and optional `review_agent` run enqueue on `changes_requested`.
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
                    "Review feedback requested changes on project `{project_id}` (spec v{}).{note_part}\n\n\
                     ## Instructions\n\
                     1. Call `get_plan_review(project=\"{project_id}\")` to inspect the current spec, revision history, approval note, and open inline `spec_comments`.\n\
                     2. Address every open comment and revise the spec (update tasks with `add_plan_steps` / `update_issue` if needed).\n\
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
                            issue_id: None,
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

/// Request payload to explicitly start a build Run for an approved project.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StartBuildRequest {
    #[serde(default)]
    pub agent_name: Option<String>,
    #[serde(default)]
    pub issue_id: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    /// Explicitly run a single-shot `plan_build` for the entire spec even when issues exist.
    /// When open sub-issues exist, the prompt instructs the agent to check them off as it goes.
    #[serde(default)]
    pub whole_spec: bool,
}

/// Result returned when starting (or deduplicating) a project build Run.
#[derive(Debug, Clone, Serialize)]
pub struct StartBuildResult {
    pub run: Run,
    pub already_queued: bool,
    pub issue: Option<Issue>,
    pub workflow_run: Option<automation::WorkflowRun>,
}

fn ensure_default_milestone_workflow(
    store: &Store,
    project_id: &str,
    build_agent: &str,
    actor: &str,
    now: i64,
) -> Result<String, WorkError> {
    let workflows = automation::list_workflows(store)?;
    if let Some(wf) = workflows
        .iter()
        .find(|w| w.workflow.enabled && w.workflow.project_id.as_deref() == Some(project_id))
    {
        return Ok(wf.workflow.id.clone());
    }
    let review_agent = store
        .default_agent_profile_for_role("code_review")
        .ok()
        .flatten()
        .or_else(|| {
            store
                .default_agent_profile_for_role("plan_review")
                .ok()
                .flatten()
        })
        .map(|p| p.id)
        .unwrap_or_else(|| build_agent.to_string());
    let created = automation::create_workflow(
        store,
        &automation::WorkflowInput {
            name: "Default Milestone Workflow".to_string(),
            description: "Implement -> Review (loop on changes_requested) -> Milestone Complete -> Wait PR Approval".to_string(),
            enabled: true,
            project_id: Some(project_id.to_string()),
            trigger_state: None,
            max_loops: 3,
            budget_usd: None,
            steps: vec![
                automation::WorkflowStepInput {
                    step_key: "implement".to_string(),
                    name: "Implement".to_string(),
                    step_kind: crate::state::StepKind::Agent,
                    check_kind: None,
                    sub_workflow_id: None,
                    agent_name: build_agent.to_string(),
                    prompt_template: "\
Implement {{issue.id}} ({{issue.title}}) in {{project.repo}} (base branch: {{project.default_branch}}).

## Issue Description
{{issue.body}}

## Requirements
1. Call `show_issue(id=\"{{issue.id}}\")` and `show_project(project=\"{{issue.project}}\")` to read the full spec, acceptance criteria, and any prior review feedback.
2. On rework attempts, inspect prior branches/commits (`git status`, `git log -n 5`, `git branch -a --list 'task/{{issue.id}}-*'`) and address every piece of feedback without duplicating commits.
3. Implement cleanly, run the repository's relevant tests, typechecks, and linters, and fix any failures.
4. Tick each verified acceptance criterion with `check_item(id=\"{{issue.id}}\", item=..., done=true)`. Do NOT mark the issue `done` or call `complete_step` — the workflow advances to review.
5. Commit your changes on your current task branch (and push if working against a remote).

## Completion Contract
- On success: call `finish_run(run_id=\"$MONKEYS_RUN_ID\", outcome=\"done\", comment=\"...\")` including your branch name, HEAD commit SHA, summary of changes, and exact verification commands + pass/fail output.
- If blocked or permission-denied: call `flag_error(run_id=\"$MONKEYS_RUN_ID\", issue=\"{{issue.id}}\", project=\"{{issue.project}}\", severity=\"error\", message=\"...\", fail_run=true)`."
                        .to_string(),
                    enter_state: Some(IssueState::InProgress),
                    is_entry: true,
                    pos_x: 40.0,
                    pos_y: 90.0,
                },
                automation::WorkflowStepInput {
                    step_key: "review".to_string(),
                    name: "Review".to_string(),
                    step_kind: crate::state::StepKind::Agent,
                    check_kind: None,
                    sub_workflow_id: None,
                    agent_name: review_agent,
                    prompt_template: "\
Review {{issue.id}} ({{issue.title}}) in {{project.repo}} (base branch: {{project.default_branch}}).

## Issue Description
{{issue.body}}

## Review Steps
1. Call `show_issue(id=\"{{issue.id}}\")` and `show_project(project=\"{{issue.project}}\")` to inspect acceptance criteria, spec requirements, and the implementer's branch/commit SHA and verification notes.
2. Locate and inspect the actual git diff (`git branch -a --list 'task/{{issue.id}}-*'`, `git log {{project.default_branch}}..<branch>`, `git diff {{project.default_branch}}...<branch>`). Check out the branch if needed to run tests yourself.
3. Verify every acceptance criterion, check for bugs/regressions/missing edge cases, and run the relevant test/lint commands to confirm they pass.

## Completion Contract (REQUIRED)
You MUST call `finish_run` before exiting (do NOT exit without calling it, and do NOT use `outcome=\"done\"`):
- Approved: `finish_run(run_id=\"$MONKEYS_RUN_ID\", outcome=\"approved\", comment=\"<diff inspected, tests verified, LGTM summary>\")`
- Needs rework: `finish_run(run_id=\"$MONKEYS_RUN_ID\", outcome=\"changes_requested\", comment=\"<numbered file-and-line actionable rework checklist>\")`
- Blocked / denied: `flag_error(run_id=\"$MONKEYS_RUN_ID\", issue=\"{{issue.id}}\", project=\"{{issue.project}}\", severity=\"error\", message=\"...\", fail_run=true)`"
                        .to_string(),
                    enter_state: Some(IssueState::InReview),
                    is_entry: false,
                    pos_x: 280.0,
                    pos_y: 90.0,
                },
                automation::WorkflowStepInput {
                    step_key: "milestone-check".to_string(),
                    name: "Milestone Complete".to_string(),
                    step_kind: crate::state::StepKind::Check,
                    check_kind: Some(crate::state::BuiltinCheck::MilestoneComplete),
                    sub_workflow_id: None,
                    agent_name: String::new(),
                    prompt_template: String::new(),
                    enter_state: None,
                    is_entry: false,
                    pos_x: 520.0,
                    pos_y: 90.0,
                },
                automation::WorkflowStepInput {
                    step_key: "open-pr".to_string(),
                    name: "Draft PR & Publish".to_string(),
                    step_kind: crate::state::StepKind::Agent,
                    check_kind: None,
                    sub_workflow_id: None,
                    agent_name: build_agent.to_string(),
                    prompt_template: "\
Draft a concise pull request title and Markdown description for {{issue.id}} ({{issue.title}}) in {{project.repo}} (base branch: {{project.default_branch}}).

## Important
- Do NOT push to GitHub, do NOT run `gh`, and do NOT edit repository files. The worker handles `git push`, `gh pr create`, and attaching the PR URL automatically after you finish.

## Steps
1. Call `show_issue(id=\"{{issue.id}}\")` and `show_project(project=\"{{issue.project}}\")` to gather the milestone context and verification notes.
2. Inspect the git diff (`git branch -a --list 'task/{{issue.id}}-*'`, `git log {{project.default_branch}}..<branch> --oneline`, `git diff {{project.default_branch}}...<branch> --stat`).
3. Call `finish_run(run_id=\"$MONKEYS_RUN_ID\", outcome=\"done\", comment=\"# <PR title>\\n\\n<Markdown body with Summary, Changes, and Verification>\")`."
                        .to_string(),
                    enter_state: Some(IssueState::InReview),
                    is_entry: false,
                    pos_x: 740.0,
                    pos_y: 90.0,
                },
                automation::WorkflowStepInput {
                    step_key: "wait-pr".to_string(),
                    name: "Wait PR Approval".to_string(),
                    step_kind: crate::state::StepKind::Wait,
                    check_kind: None,
                    sub_workflow_id: None,
                    agent_name: String::new(),
                    prompt_template: String::new(),
                    enter_state: Some(IssueState::InReview),
                    is_entry: false,
                    pos_x: 960.0,
                    pos_y: 90.0,
                },
            ],
            edges: vec![
                automation::WorkflowEdgeInput {
                    from_step: "implement".to_string(),
                    to_step: Some("review".to_string()),
                    on_outcome: crate::state::RunOutcome::Done,
                    set_state: None,
                    label: "ready for review".to_string(),
                    max_traversals: None,
                },
                automation::WorkflowEdgeInput {
                    from_step: "review".to_string(),
                    to_step: Some("implement".to_string()),
                    on_outcome: crate::state::RunOutcome::ChangesRequested,
                    set_state: None,
                    label: "rework".to_string(),
                    max_traversals: Some(2),
                },
                automation::WorkflowEdgeInput {
                    from_step: "review".to_string(),
                    to_step: Some("milestone-check".to_string()),
                    on_outcome: crate::state::RunOutcome::Approved,
                    set_state: None,
                    label: "approved".to_string(),
                    max_traversals: None,
                },
                automation::WorkflowEdgeInput {
                    from_step: "milestone-check".to_string(),
                    to_step: Some("open-pr".to_string()),
                    on_outcome: crate::state::RunOutcome::Done,
                    set_state: None,
                    label: "all tasks done".to_string(),
                    max_traversals: None,
                },
                automation::WorkflowEdgeInput {
                    from_step: "open-pr".to_string(),
                    to_step: Some("wait-pr".to_string()),
                    on_outcome: crate::state::RunOutcome::Done,
                    set_state: None,
                    label: "PR ready".to_string(),
                    max_traversals: None,
                },
                automation::WorkflowEdgeInput {
                    from_step: "milestone-check".to_string(),
                    to_step: None,
                    on_outcome: crate::state::RunOutcome::ChangesRequested,
                    set_state: Some(IssueState::Done),
                    label: "task done (milestone continues)".to_string(),
                    max_traversals: None,
                },
                automation::WorkflowEdgeInput {
                    from_step: "wait-pr".to_string(),
                    to_step: None,
                    on_outcome: crate::state::RunOutcome::Approved,
                    set_state: Some(IssueState::Done),
                    label: "ship it".to_string(),
                    max_traversals: None,
                },
            ],
        },
        actor,
        now,
    )?;
    Ok(created.workflow.id)
}

/// Auto-advances a plan by starting the next ready issue when `project.auto_advance` is enabled
/// and the project is approved.
///
/// Prefers an enabled workflow (project-scoped first, then global where `project_id IS NULL`),
/// calling `automation::start_workflow` if the ready issue does not already have an active
/// workflow run. Falls back to `start_build` when no enabled workflow exists.
///
/// Swallows `WorkError::Invalid` (e.g. no build agent configured) and `WorkError::Conflict` so
/// completing an issue never fails due to auto-advance misconfiguration or races.
pub fn maybe_auto_advance(
    store: &Store,
    project_id: &str,
    actor: &str,
    now: i64,
) -> Result<Option<StartBuildResult>, WorkError> {
    let project = store.project(project_id)?;
    if !project.auto_advance || project.approval_status != ApprovalStatus::Approved {
        return Ok(None);
    }
    let Some(ready_issue) = plan_status(store, project_id, now)?.ready.into_iter().next() else {
        let existing_id = store.db().query_opt(
            "SELECT runs.id FROM runs
             JOIN issues ON issues.id = runs.issue_id
             WHERE runs.trigger_kind IN ('workflow', 'plan_build')
               AND runs.project_id = ?1
               AND runs.status IN ('queued', 'running')
               AND issues.state NOT IN ('done', 'canceled')
             ORDER BY runs.created_at DESC
             LIMIT 1",
            &[project_id.into()],
            |row| row.get_string(0),
        )?;
        return match existing_id {
            Some(run_id) => Ok(Some(StartBuildResult {
                run: automation::get_run(store, &run_id)?,
                already_queued: true,
                issue: None,
                workflow_run: None,
            })),
            None => Ok(None),
        };
    };

    let workflows = crate::automation::list_workflows(store)?;
    let chosen_workflow = workflows
        .iter()
        .find(|detail| {
            detail.workflow.enabled
                && detail.workflow.project_id.as_deref() == Some(project_id)
                && detail.workflow.name != "Default Milestone Workflow"
                && !detail.steps.is_empty()
        })
        .or_else(|| {
            workflows.iter().find(|detail| {
                detail.workflow.enabled
                    && detail.workflow.project_id.as_deref() == Some(project_id)
                    && !detail.steps.is_empty()
            })
        })
        .or_else(|| {
            workflows.iter().find(|detail| {
                detail.workflow.enabled
                    && detail.workflow.project_id.is_none()
                    && !detail.steps.is_empty()
            })
        });

    if let Some(detail) = chosen_workflow {
        let active_id = store.db().query_opt(
            "SELECT id FROM workflow_runs
             WHERE issue_id = ?1
               AND status IN ('running', 'waiting', 'paused_max_loops', 'paused_budget')
             LIMIT 1",
            &[ready_issue.id.as_str().into()],
            |row| row.get_string(0),
        )?;
        if active_id.is_some() {
            return Ok(None);
        }
        return match crate::automation::start_workflow(
            store,
            &detail.workflow.id,
            &ready_issue.id,
            actor,
            now,
        ) {
            Ok((wf_run, run)) => Ok(Some(StartBuildResult {
                run,
                already_queued: false,
                issue: Some(ready_issue),
                workflow_run: Some(wf_run),
            })),
            Err(WorkError::Invalid(_) | WorkError::Conflict(_)) => Ok(None),
            Err(err) => Err(err),
        };
    }

    match start_build(store, project_id, &StartBuildRequest::default(), actor, now) {
        Ok(res) => Ok(Some(res)),
        Err(WorkError::Invalid(_) | WorkError::Conflict(_)) => Ok(None),
        Err(err) => Err(err),
    }
}

/// Explicitly starts a build for an approved project.
///
/// Refuses unapproved plans with `WorkError::Conflict` (HTTP 409). Resolves the target agent from
/// `req.agent_name`, then `project.build_agent`, then the default `"build"` agent profile; returns
/// `WorkError::Invalid` (HTTP 400) if none is configured.
///
/// When `req.whole_spec` is false (default), runs `req.issue_id` or the next ready task through
/// the plan's workflow (`WFR-...`). Single-shot `plan_build` is only used when the plan has 0
/// issues or when `req.whole_spec` is explicitly true (in which case the prompt instructs the
/// agent to check off and complete open sub-issues as it goes).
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
            "project {project_id} must be approved before starting a build (current status: {})",
            project.approval_status.as_str()
        )));
    }
    if project
        .repo
        .as_deref()
        .is_none_or(|r| r.trim().is_empty())
    {
        return Err(WorkError::Invalid(format!(
            "project {project_id} must have a repo set before starting a build"
        )));
    }

    let explicit_issue_id = req
        .issue_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if req.whole_spec && explicit_issue_id.is_some() {
        return Err(WorkError::Invalid(
            "cannot combine whole_spec=true with issue_id".to_string(),
        ));
    }

    let agent_name = req
        .agent_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            project
                .build_agent
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            store
                .default_agent_profile_for_role("build")
                .ok()
                .flatten()
                .map(|p| p.id)
        })
        .ok_or_else(|| {
            WorkError::Invalid(format!(
                "no build agent configured for project {project_id}: pass agent_name, set project.build_agent, or configure a default 'build' agent profile"
            ))
        })?;

    let project_issues = store.project_issues(project_id)?;
    let open_issues: Vec<&Issue> = project_issues
        .iter()
        .filter(|i| !matches!(i.state, IssueState::Done | IssueState::Canceled))
        .collect();

    let issue = if req.whole_spec {
        None
    } else {
        match explicit_issue_id {
            Some(issue_id) => {
                let issue = store.issue(issue_id)?;
                if issue.project.as_deref() != Some(project_id) {
                    return Err(WorkError::Invalid(format!(
                        "issue {issue_id} does not belong to project {project_id}"
                    )));
                }
                Some(issue)
            }
            None => plan_status(store, project_id, now)?.ready.into_iter().next(),
        }
    };

    let existing_id = match issue.as_ref() {
        Some(issue) => store.db().query_opt(
            "SELECT id FROM runs
             WHERE trigger_kind IN ('workflow', 'plan_build')
               AND project_id = ?1
               AND issue_id = ?2
               AND status IN ('queued', 'running')
             LIMIT 1",
            &[project_id.into(), issue.id.as_str().into()],
            |row| row.get_string(0),
        )?,
        None => store.db().query_opt(
            "SELECT id FROM runs
             WHERE trigger_kind IN ('workflow', 'plan_build')
               AND project_id = ?1
               AND status IN ('queued', 'running')
             ORDER BY created_at DESC
             LIMIT 1",
            &[project_id.into()],
            |row| row.get_string(0),
        )?,
    };
    if let Some(run_id) = existing_id {
        let run = automation::get_run(store, &run_id)?;
        return Ok(StartBuildResult {
            run,
            already_queued: true,
            issue,
            workflow_run: None,
        });
    }

    if !req.whole_spec && issue.is_none() && !project_issues.is_empty() {
        if !open_issues.is_empty() {
            return Err(WorkError::Conflict(format!(
                "no ready tasks for project {project_id} ({} open/in-progress/blocked); finish or unblock a task, pass issue_id, or pass whole_spec=true to build the entire spec directly",
                open_issues.len()
            )));
        }
        return Err(WorkError::Conflict(format!(
            "all {} tasks for project {project_id} are already done or canceled; pass whole_spec=true to run a direct spec build",
            project_issues.len()
        )));
    }

    if let Some(target_issue) = issue {
        let wf_id = ensure_default_milestone_workflow(store, project_id, &agent_name, actor, now)?;
        let (wf_run, entry_run) =
            automation::start_workflow(store, &wf_id, &target_issue.id, actor, now)?;
        store.record_event(
            Some(project_id),
            Some(&target_issue.id),
            actor,
            "build_started",
            &json!({
                "run_id": entry_run.id,
                "workflow_run_id": wf_run.id,
                "agent_name": entry_run.agent_name,
                "issue_id": entry_run.issue_id,
                "spec_version": project.spec_version,
            }),
            now,
        )?;
        return Ok(StartBuildResult {
            run: entry_run,
            already_queued: false,
            issue: Some(target_issue),
            workflow_run: Some(wf_run),
        });
    }

    let checklist_suffix = if req.whole_spec && !open_issues.is_empty() {
        let mut lines = String::new();
        for item in &open_issues {
            lines.push_str(&format!(
                "\n- {} ({}): {}",
                item.id,
                item.state.as_str(),
                item.title
            ));
        }
        format!(
            "\n\nThis plan has {} open sub-issues. As you finish each piece, check off its acceptance criteria and mark the sub-issue done using the Infinite Monkeys MCP tools (`check_item` / `update_issue`):{lines}",
            open_issues.len()
        )
    } else {
        String::new()
    };

    let prompt = match req
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(custom) => format!("{custom}{checklist_suffix}"),
        None => {
            if req.whole_spec {
                format!(
                    "Build the entire approved spec for project {} ({}, spec v{}) directly.{checklist_suffix}",
                    project.name, project.id, project.spec_version
                )
            } else {
                format!(
                    "Build approved project {} ({}, spec v{}).",
                    project.name, project.id, project.spec_version
                )
            }
        }
    };

    let run = automation::enqueue_run(
        store,
        &EnqueueRun {
            trigger_kind: "plan_build",
            trigger_id: Some(project_id),
            project_id: Some(project_id),
            issue_id: None,
            agent_name: &agent_name,
            prompt: &prompt,
            ..EnqueueRun::default()
        },
        now,
    )?;

    store.record_event(
        Some(project_id),
        None,
        actor,
        "build_started",
        &json!({
            "run_id": run.id,
            "agent_name": run.agent_name,
            "issue_id": run.issue_id,
            "spec_version": project.spec_version,
            "whole_spec": req.whole_spec,
        }),
        now,
    )?;

    Ok(StartBuildResult {
        run,
        already_queued: false,
        issue: None,
        workflow_run: None,
    })
}

/// Returns the current spec review state, revision history, inline comments, and optional unified diff from `after_version`.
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

// -----------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn basic_plan() -> CreatePlanInput {
        serde_json::from_value(json!({
            "name": "Ship v2",
            "summary": "Deliver the v2 work planner.",
            "spec": "Keep everything atomic and deterministic.",
            "milestones": [
                { "name": "Foundation", "description": "Core schema", "target_date": "2027-01-10" },
                { "name": "Polish", "description": "Export and UX" }
            ],
            "issues": [
                {
                    "ref": "schema",
                    "title": "Add schema",
                    "body": "- [ ] Write migration\n- [ ] Run tests\n",
                    "milestone": "Foundation",
                    "priority": 1
                },
                {
                    "ref": "api",
                    "title": "Add API",
                    "body": "- [ ] Implement handlers\n",
                    "milestone": "Foundation",
                    "priority": 2,
                    "blocked_by": ["schema"]
                },
                {
                    "ref": "docs",
                    "title": "Write docs",
                    "body": "Document endpoints.",
                    "milestone": "Polish",
                    "priority": 3,
                    "parent": "api",
                    "blocked_by": ["api"]
                }
            ]
        }))
        .unwrap()
    }

    #[test]
    fn create_plan_writes_project_milestones_issues_and_links_atomically() {
        let store = Store::in_memory().unwrap();
        let created = create_plan(&store, &basic_plan(), "sam", 1_000).unwrap();

        assert_eq!(created.project.name, "Ship v2");
        assert_eq!(created.project.status, ProjectStatus::Planned);
        assert_eq!(created.milestones.len(), 2);
        assert_eq!(created.issues.len(), 3);
        assert_eq!(created.refs.len(), 3);
        assert_eq!(created.ready.len(), 1);
        assert_eq!(created.ready[0].id, created.refs["schema"]);

        let api_issue = store.issue(&created.refs["api"]).unwrap();
        let docs_issue = store.issue(&created.refs["docs"]).unwrap();
        assert_eq!(docs_issue.parent.as_deref(), Some(api_issue.id.as_str()));

        let links = store.links_for_project(&created.project.id).unwrap();
        assert_eq!(links.len(), 2);

        let events = store.events_for_project(&created.project.id).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "created");
        assert_eq!(events[0].actor, "sam");
    }

    #[test]
    fn create_plan_rolls_back_and_leaves_store_empty_when_a_cycle_exists() {
        let store = Store::in_memory().unwrap();
        let cyclic: CreatePlanInput = serde_json::from_value(json!({
            "name": "Cyclic",
            "issues": [
                { "ref": "a", "title": "A", "blocked_by": ["b"] },
                { "ref": "b", "title": "B", "parent": "a" }
            ]
        }))
        .unwrap();

        let err = create_plan(&store, &cyclic, "sam", 1_000).unwrap_err();
        assert!(matches!(err, WorkError::Invalid(ref msg) if msg.contains("cycle")));
        assert!(store.projects().unwrap().is_empty());
        assert!(store.issues().unwrap().is_empty());
    }

    #[test]
    fn create_plan_rejects_bad_refs_duplicates_and_unknown_milestones() {
        let store = Store::in_memory().unwrap();

        let empty_name: CreatePlanInput = serde_json::from_value(json!({ "name": "  " })).unwrap();
        assert!(matches!(
            create_plan(&store, &empty_name, "sam", 1_000),
            Err(WorkError::Invalid(_))
        ));

        let dup_ref: CreatePlanInput = serde_json::from_value(json!({
            "name": "Dup",
            "issues": [
                { "ref": "x", "title": "First" },
                { "ref": "x", "title": "Second" }
            ]
        }))
        .unwrap();
        assert!(matches!(
            create_plan(&store, &dup_ref, "sam", 1_000),
            Err(WorkError::Invalid(_))
        ));

        let bad_milestone: CreatePlanInput = serde_json::from_value(json!({
            "name": "BadMilestone",
            "issues": [
                { "title": "Step", "milestone": "Missing" }
            ]
        }))
        .unwrap();
        assert!(matches!(
            create_plan(&store, &bad_milestone, "sam", 1_000),
            Err(WorkError::Invalid(_))
        ));

        let bad_ref: CreatePlanInput = serde_json::from_value(json!({
            "name": "BadRef",
            "issues": [
                { "title": "Step", "blocked_by": ["WORK-missing"] }
            ]
        }))
        .unwrap();
        assert!(matches!(
            create_plan(&store, &bad_ref, "sam", 1_000),
            Err(WorkError::Invalid(_))
        ));
    }

    #[test]
    fn add_steps_detects_a_cycle_against_existing_links_without_mutating_the_store() {
        let store = Store::in_memory().unwrap();
        let created = create_plan(&store, &basic_plan(), "sam", 1_000).unwrap();
        let schema_id = created.refs["schema"].clone();
        let docs_id = created.refs["docs"].clone();

        // `docs` is already downstream of `schema` (schema -> api -> docs); adding a node between docs -> schema cycles.
        let bad_steps: AddStepsInput = serde_json::from_value(json!({
            "issues": [
                {
                    "ref": "loop",
                    "title": "Introduce cycle",
                    "blocked_by": [docs_id],
                    "parent": null
                }
            ]
        }))
        .unwrap();
        // Valid non-cyclic step should succeed first.
        let added = add_steps(&store, &created.project.id, &bad_steps, "sam", 1_100).unwrap();
        let loop_id = added.refs["loop"].clone();
        store
            .add_link(&loop_id, &schema_id, LinkKind::Blocks)
            .unwrap();

        // Now adding another step that references the existing cycle is rejected.
        let next_steps: AddStepsInput = serde_json::from_value(json!({
            "issues": [
                { "ref": "extra", "title": "Should not land" }
            ]
        }))
        .unwrap();
        let err = add_steps(&store, &created.project.id, &next_steps, "sam", 1_200).unwrap_err();
        assert!(matches!(err, WorkError::Invalid(ref msg) if msg.contains("cycle")));
        assert_eq!(store.project_issues(&created.project.id).unwrap().len(), 4);
    }

    #[test]
    fn plan_status_orders_ready_issues_lists_blocked_and_ranks_bottlenecks() {
        let store = Store::in_memory().unwrap();
        let project = store
            .create_project("Ordering", "Check ordering", "", "sam", 1_000)
            .unwrap();
        let m1 = store
            .add_milestone(&project.id, "First", "", 1.0, None, 1_000)
            .unwrap();
        let m2 = store
            .add_milestone(&project.id, "Second", "", 2.0, None, 1_000)
            .unwrap();

        // Same position in m1: priority 1 beats priority 3 beats priority 0.
        let low = store
            .create_issue_in(
                &IssueDraft {
                    title: "Low",
                    project: Some(&project.id),
                    milestone: Some(&m1.id),
                    priority: 3,
                    position: 1.0,
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();
        let none_prio = store
            .create_issue_in(
                &IssueDraft {
                    title: "None",
                    project: Some(&project.id),
                    milestone: Some(&m1.id),
                    priority: 0,
                    position: 1.0,
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();
        let urgent = store
            .create_issue_in(
                &IssueDraft {
                    title: "Urgent",
                    project: Some(&project.id),
                    milestone: Some(&m1.id),
                    priority: 1,
                    position: 1.0,
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();
        let later_m2 = store
            .create_issue_in(
                &IssueDraft {
                    title: "M2",
                    project: Some(&project.id),
                    milestone: Some(&m2.id),
                    priority: 1,
                    position: 0.0,
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();
        let unmilestoned = store
            .create_issue_in(
                &IssueDraft {
                    title: "Unmilestoned",
                    project: Some(&project.id),
                    priority: 1,
                    position: 0.0,
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();

        // Chain: urgent -> mid -> leaf1, leaf2 (urgent unblocks 3; mid unblocks 2).
        let mid = store
            .create_issue_in(
                &IssueDraft {
                    title: "Mid",
                    project: Some(&project.id),
                    milestone: Some(&m1.id),
                    position: 2.0,
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();
        let leaf1 = store
            .create_issue_in(
                &IssueDraft {
                    title: "Leaf 1",
                    project: Some(&project.id),
                    milestone: Some(&m1.id),
                    position: 3.0,
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();
        let leaf2 = store
            .create_issue_in(
                &IssueDraft {
                    title: "Leaf 2",
                    project: Some(&project.id),
                    milestone: Some(&m1.id),
                    position: 4.0,
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();
        store
            .add_link(&urgent.id, &mid.id, LinkKind::Blocks)
            .unwrap();
        store
            .add_link(&mid.id, &leaf1.id, LinkKind::Blocks)
            .unwrap();
        store
            .add_link(&mid.id, &leaf2.id, LinkKind::Blocks)
            .unwrap();

        let status = plan_status(&store, &project.id, 1_000).unwrap();
        let ready_ids: Vec<&str> = status.ready.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(
            ready_ids,
            [
                urgent.id.as_str(),
                low.id.as_str(),
                none_prio.id.as_str(),
                later_m2.id.as_str(),
                unmilestoned.id.as_str()
            ]
        );
        assert_eq!(status.blocked.len(), 3);
        assert_eq!(status.counts.blocked, 3);
        assert_eq!(status.counts.ready, 5);
        assert_eq!(status.counts.total, 8);

        assert_eq!(status.bottlenecks.len(), 2);
        assert_eq!(status.bottlenecks[0].issue.id, urgent.id);
        assert_eq!(status.bottlenecks[0].unblocks_count, 3);
        assert_eq!(status.bottlenecks[1].issue.id, mid.id);
        assert_eq!(status.bottlenecks[1].unblocks_count, 2);

        // Unmilestoned rollup is included at the end.
        assert_eq!(status.milestones.len(), 3);
        assert!(status.milestones[2].milestone.is_none());
        assert_eq!(status.milestones[2].total, 1);
    }

    #[test]
    fn next_step_refuses_unapproved_draft_unless_forced_and_returns_blocker_comments() {
        let store = Store::in_memory().unwrap();
        let created = create_plan(&store, &basic_plan(), "sam", 1_000).unwrap();
        let schema_id = created.refs["schema"].clone();
        let api_id = created.refs["api"].clone();

        // Draft project refuses next_step without force.
        let err = next_step(&store, &created.project.id, "builder", 600, false, 1_050).unwrap_err();
        assert!(matches!(err, WorkError::Conflict(_)));

        // Forced call succeeds with warning, claims the top ready issue, and moves it to in_progress.
        let first = next_step(&store, &created.project.id, "builder", 600, true, 1_050)
            .unwrap()
            .expect("ready issue");
        assert_eq!(first.issue.id, schema_id);
        assert_eq!(first.issue.state, IssueState::InProgress);
        assert_eq!(first.issue.claimed_by.as_deref(), Some("builder"));
        assert!(first.warning.is_some());
        assert_eq!(first.criteria.len(), 2);

        // Complete the blocker with verification comment and approve the project.
        complete_step(
            &store,
            &schema_id,
            "builder",
            &CompleteStepInput {
                check_all: true,
                verification: "Migration applied cleanly.".to_string(),
                ..CompleteStepInput::default()
            },
            1_100,
        )
        .unwrap();
        store
            .set_project_approval(
                &created.project.id,
                ApprovalStatus::Approved,
                "sam",
                None,
                1_150,
            )
            .unwrap();

        let second = next_step(&store, &created.project.id, "builder", 600, false, 1_200)
            .unwrap()
            .expect("api is now ready");
        assert_eq!(second.issue.id, api_id);
        assert!(second.warning.is_none());
        assert_eq!(second.blocker_comments.len(), 1);
        assert_eq!(
            second.blocker_comments[0].body,
            "Migration applied cleanly."
        );
    }

    #[test]
    fn complete_step_enforces_criteria_ticks_items_attaches_urls_and_reports_newly_ready() {
        let store = Store::in_memory().unwrap();
        let created = create_plan(&store, &basic_plan(), "sam", 1_000).unwrap();
        let schema_id = created.refs["schema"].clone();
        let api_id = created.refs["api"].clone();

        store.claim(&schema_id, "builder", 1_000, 600).unwrap();

        // Another agent cannot complete while lease holds.
        let held = complete_step(
            &store,
            &schema_id,
            "other",
            &CompleteStepInput {
                check_all: true,
                ..CompleteStepInput::default()
            },
            1_050,
        )
        .unwrap_err();
        assert!(matches!(held, WorkError::Held { .. }));

        // Cannot close as done with unticked criteria unless forced.
        let unticked = complete_step(
            &store,
            &schema_id,
            "builder",
            &CompleteStepInput {
                check_items: vec!["migration".to_string()],
                ..CompleteStepInput::default()
            },
            1_060,
        )
        .unwrap_err();
        assert!(matches!(unticked, WorkError::Conflict(ref msg) if msg.contains("Run tests")));

        // Complete with all criteria ticked and duplicate attachment URLs ignored.
        let completed = complete_step(
            &store,
            &schema_id,
            "builder",
            &CompleteStepInput {
                check_all: true,
                verification: "All tests pass.".to_string(),
                attachments: vec![
                    "https://example.test/pr/1".to_string(),
                    "https://example.test/pr/1".to_string(),
                ],
                ..CompleteStepInput::default()
            },
            1_100,
        )
        .unwrap();

        assert_eq!(completed.issue.state, IssueState::Done);
        assert_eq!(completed.issue.claimed_by, None);
        assert_eq!(completed.issue.lease_until, None);
        assert_eq!(completed.issue.verification, "All tests pass.");
        assert!(completed.comment.is_some());
        assert_eq!(store.attachments(&schema_id).unwrap().len(), 1);
        assert_eq!(completed.newly_ready.len(), 1);
        assert_eq!(completed.newly_ready[0].id, api_id);

        let (checked_api, boxes) =
            check_issue_item(&store, &api_id, "1", true, "builder", 1_150).unwrap();
        assert_eq!(boxes.len(), 1);
        assert!(boxes[0].ticked);
        assert!(checked_api.body.contains("- [x] Implement handlers"));
    }

    #[test]
    fn render_markdown_exports_project_progress_milestones_and_issues() {
        let store = Store::in_memory().unwrap();
        let created = create_plan(&store, &basic_plan(), "sam", 1_000).unwrap();
        store
            .set_project_approval(
                &created.project.id,
                ApprovalStatus::Approved,
                "sam",
                Some("Ship it"),
                1_050,
            )
            .unwrap();

        let md = render_markdown(&store, &created.project.id, 1_100).unwrap();
        assert!(md.contains(&format!("# Ship v2 ({})", created.project.id)));
        assert!(md.contains("- **Status:** planned"));
        assert!(md.contains("- **Approval:** approved (by sam: Ship it)"));
        assert!(md.contains("Deliver the v2 work planner."));
        assert!(md.contains("## Spec"));
        assert!(
            md.contains("0/3 done (1 ready, 0 in progress, 0 in review, 2 blocked, 0 canceled)")
        );
        assert!(md.contains("## Foundation (target: 2027-01-10)"));
        assert!(md.contains("## Polish"));
        assert!(md.contains("Add schema"));
        assert!(md.contains("Write migration"));
        assert!(md.contains("blocks"));
        assert!(md.contains("blocked by"));
        assert!(!md.contains("- **Repo:**"));
    }

    #[test]
    fn create_plan_persists_repo_context_in_next_step_and_markdown() {
        let store = Store::in_memory().unwrap();
        let input: CreatePlanInput = serde_json::from_value(json!({
            "name": "Repo Plan",
            "summary": "Track repo metadata.",
            "repo": "  phin-tech/infinite-monkeys  ",
            "default_branch": "develop",
            "issues": [
                { "ref": "step1", "title": "First step", "body": "- [ ] Do it\n" }
            ]
        }))
        .unwrap();
        let created = create_plan(&store, &input, "sam", 1_000).unwrap();
        assert_eq!(
            created.project.repo.as_deref(),
            Some("phin-tech/infinite-monkeys")
        );
        assert_eq!(created.project.default_branch, "develop");

        let md = render_markdown(&store, &created.project.id, 1_010).unwrap();
        assert!(md.contains("- **Repo:** phin-tech/infinite-monkeys"));
        assert!(md.contains("- **Default branch:** develop"));

        store
            .set_project_approval(
                &created.project.id,
                ApprovalStatus::Approved,
                "sam",
                None,
                1_020,
            )
            .unwrap();
        let next = next_step(&store, &created.project.id, "builder", 600, false, 1_030)
            .unwrap()
            .unwrap();
        assert_eq!(
            next.project_repo.as_deref(),
            Some("phin-tech/infinite-monkeys")
        );
        assert_eq!(next.project_default_branch.as_deref(), Some("develop"));
    }

    #[test]
    fn spec_review_rounds_track_revisions_comments_conflicts_and_triggers() {
        let store = Store::in_memory().unwrap();
        let created = create_plan(&store, &basic_plan(), "planner", 1_000).unwrap();
        let project_id = &created.project.id;
        assert_eq!(created.project.spec_version, 1);

        // Configure a review agent so changes_requested enqueues a plan_review Run.
        store
            .update_project_by(
                project_id,
                &ProjectPatch {
                    review_agent: Some(Some("claude-reviewer".to_string())),
                    ..ProjectPatch::default()
                },
                "sam",
                1_005,
            )
            .unwrap();

        // Atomic review round: edit spec + add comment anchored to post-edit version (2) + request changes.
        let req = ReviewRequest {
            status: Some(ApprovalStatus::ChangesRequested),
            note: Some("Clarify rollback".to_string()),
            spec: Some("# Plan\n\nLine 1\nLine 2\n".to_string()),
            base_spec_version: Some(1),
            comments: vec![NewSpecComment {
                heading: Some("Plan".to_string()),
                quote: Some("Line 2".to_string()),
                line_start: Some(4),
                body: "Add metrics".to_string(),
            }],
            resolve_comments: Vec::new(),
        };
        let (result, triggered) = submit_review(&store, project_id, &req, "sam", 1_010).unwrap();
        assert_eq!(result.project.spec_version, 2);
        assert_eq!(
            result.project.approval_status,
            ApprovalStatus::ChangesRequested
        );
        assert_eq!(result.comments_added.len(), 1);
        assert_eq!(result.comments_added[0].spec_version, 2);
        assert!(result.comments_added[0].id.starts_with("SCM-"));

        assert_eq!(triggered.len(), 1);
        assert_eq!(triggered[0].0.trigger_kind, "plan_review");
        assert_eq!(triggered[0].0.issue_id, None);
        assert_eq!(triggered[0].0.agent_name, "claude-reviewer");

        // Stale base_spec_version must return Conflict.
        let stale = submit_review(
            &store,
            project_id,
            &ReviewRequest {
                spec: Some("stale overwrite".to_string()),
                base_spec_version: Some(1),
                ..ReviewRequest::default()
            },
            "other",
            1_020,
        );
        assert!(matches!(stale, Err(WorkError::Conflict(_))));

        // Diff from v1 to v2 is computed on read.
        let view = get_plan_review(&store, project_id, Some(1)).unwrap();
        assert_eq!(view.spec_version, 2);
        assert_eq!(view.revisions.len(), 2);
        assert_eq!(view.comments.len(), 1);
        let diff = view.spec_diff.unwrap();
        assert!(diff.contains("--- a/spec"));
        assert!(diff.contains("+Line 2"));

        // Resolve and reopen comment.
        let cid = &result.comments_added[0].id;
        let resolved = update_spec_comment(
            &store,
            project_id,
            cid,
            "resolved",
            Some("Done"),
            "planner",
            1_030,
        )
        .unwrap();
        assert_eq!(resolved.status, "resolved");
        assert_eq!(resolved.resolved_by.as_deref(), Some("planner"));
        let reopened =
            update_spec_comment(&store, project_id, cid, "open", None, "sam", 1_040).unwrap();
        assert_eq!(reopened.status, "open");
        assert!(reopened.resolved_at.is_none());

        // plan_reviewed event is recorded.
        let events = store.events_for_project(project_id).unwrap();
        assert!(events.iter().any(|e| e.kind == "plan_reviewed"));
    }

    #[test]
    fn compute_line_diff_handles_identical_and_changed_inputs() {
        assert_eq!(compute_line_diff("a\nb\n", "a\nb\n"), "");
        let diff = compute_line_diff("a\nb\nc\n", "a\nB\nc\n");
        assert!(diff.contains("-b"));
        assert!(diff.contains("+B"));
    }

    #[test]
    fn close_open_plan_review_runs_on_approve_and_spec_revision() {
        let store = Store::in_memory().unwrap();
        let project = store
            .create_project("ReviewClose", "", "v1", "sam", 1_000)
            .unwrap();
        store
            .update_project_by(
                &project.id,
                &ProjectPatch {
                    review_agent: Some(Some("reviewer".to_string())),
                    ..ProjectPatch::default()
                },
                "sam",
                1_001,
            )
            .unwrap();

        // Request changes -> enqueues queued plan_review run.
        let (_, triggered) = submit_review(
            &store,
            &project.id,
            &ReviewRequest {
                status: Some(ApprovalStatus::ChangesRequested),
                note: Some("Fix scope".to_string()),
                ..ReviewRequest::default()
            },
            "sam",
            1_010,
        )
        .unwrap();
        assert_eq!(triggered.len(), 1);
        let run1 = &triggered[0].0;

        // Another changes_requested does NOT close the open run.
        submit_review(
            &store,
            &project.id,
            &ReviewRequest {
                status: Some(ApprovalStatus::ChangesRequested),
                note: Some("Still needs work".to_string()),
                ..ReviewRequest::default()
            },
            "sam",
            1_020,
        )
        .unwrap();
        assert_eq!(
            automation::get_run(&store, &run1.id).unwrap().status,
            crate::state::RunStatus::Queued
        );

        // Claim run1 so it is running, then enqueue a second queued plan_review run.
        let claimed = automation::claim_next_run(&store, "reviewer", 60, 1_025)
            .unwrap()
            .unwrap();
        assert_eq!(claimed.id, run1.id);
        let queued2 = automation::enqueue_run(
            &store,
            &EnqueueRun {
                trigger_kind: "plan_review",
                trigger_id: Some(&project.id),
                project_id: Some(&project.id),
                agent_name: "reviewer-2",
                prompt: "Also review",
                ..EnqueueRun::default()
            },
            1_026,
        )
        .unwrap();

        // Revising spec without approval completes running run1 and cancels queued2.
        submit_review(
            &store,
            &project.id,
            &ReviewRequest {
                spec: Some("v2".to_string()),
                ..ReviewRequest::default()
            },
            "planner",
            1_030,
        )
        .unwrap();
        let r1_after = automation::get_run(&store, &run1.id).unwrap();
        assert_eq!(r1_after.status, crate::state::RunStatus::Completed);
        assert_eq!(r1_after.outcome, Some(crate::state::RunOutcome::Done));
        let r2_after = automation::get_run(&store, &queued2.id).unwrap();
        assert_eq!(r2_after.status, crate::state::RunStatus::Canceled);

        // Approving cancels any remaining queued/running plan_review runs.
        let queued3 = automation::enqueue_run(
            &store,
            &EnqueueRun {
                trigger_kind: "plan_review",
                trigger_id: Some(&project.id),
                project_id: Some(&project.id),
                agent_name: "reviewer-3",
                prompt: "Pending",
                ..EnqueueRun::default()
            },
            1_035,
        )
        .unwrap();
        submit_review(
            &store,
            &project.id,
            &ReviewRequest {
                status: Some(ApprovalStatus::Approved),
                ..ReviewRequest::default()
            },
            "sam",
            1_040,
        )
        .unwrap();
        assert_eq!(
            automation::get_run(&store, &queued3.id).unwrap().status,
            crate::state::RunStatus::Canceled
        );
    }

    #[test]
    fn start_build_enforces_approval_agent_precedence_and_idempotency() {
        let store = Store::in_memory().unwrap();
        let project = store
            .create_project("BuildProj", "", "spec", "sam", 1_000)
            .unwrap();
        let other = store
            .create_project("OtherProj", "", "spec", "sam", 1_000)
            .unwrap();
        let other_issue = store
            .create_issue_in(
                &IssueDraft {
                    title: "Other",
                    project: Some(&other.id),
                    ..IssueDraft::default()
                },
                1_001,
            )
            .unwrap();

        // Unapproved -> Conflict (409).
        assert!(matches!(
            start_build(&store, &project.id, &StartBuildRequest::default(), "sam", 1_010),
            Err(WorkError::Conflict(_))
        ));

        // Approve project; still no build agent -> Invalid (400).
        store
            .set_project_approval(&project.id, ApprovalStatus::Approved, "sam", None, 1_020)
            .unwrap();
        assert!(matches!(
            start_build(&store, &project.id, &StartBuildRequest::default(), "sam", 1_021),
            Err(WorkError::Invalid(_))
        ));

        // Wrong-project issue -> Invalid (400).
        assert!(matches!(
            start_build(
                &store,
                &project.id,
                &StartBuildRequest {
                    agent_name: Some("custom-builder".to_string()),
                    issue_id: Some(other_issue.id.clone()),
                    ..StartBuildRequest::default()
                },
                "sam",
                1_022,
            ),
            Err(WorkError::Invalid(_))
        ));

        // Default build profile used as fallback.
        let build_profile = store
            .create_agent_profile(
                &crate::store::NewAgentProfile {
                    label: "Default Builder".to_string(),
                    agent: "codex".to_string(),
                    is_default_build: true,
                    ..crate::store::NewAgentProfile::default()
                },
                1_025,
            )
            .unwrap();
        let ready_issue = store
            .create_issue_in(
                &IssueDraft {
                    title: "First Task",
                    project: Some(&project.id),
                    ..IssueDraft::default()
                },
                1_026,
            )
            .unwrap();

        // Missing repo is rejected before starting a build.
        assert!(matches!(
            start_build(&store, &project.id, &StartBuildRequest::default(), "sam", 1_028),
            Err(WorkError::Invalid(_))
        ));
        store
            .update_project_by(
                &project.id,
                &ProjectPatch {
                    repo: Some("phin-tech/infinite-monkeys".to_string()),
                    ..ProjectPatch::default()
                },
                "sam",
                1_029,
            )
            .unwrap();

        let first = start_build(&store, &project.id, &StartBuildRequest::default(), "sam", 1_030)
            .unwrap();
        assert!(!first.already_queued);
        assert_eq!(first.run.agent_name, build_profile.id);
        assert_eq!(first.run.trigger_kind, "workflow");
        assert!(first.workflow_run.is_some());
        assert_eq!(
            first.issue.as_ref().map(|i| i.id.as_str()),
            Some(ready_issue.id.as_str())
        );

        // Second call is idempotent.
        let second = start_build(&store, &project.id, &StartBuildRequest::default(), "sam", 1_031)
            .unwrap();
        assert!(second.already_queued);
        assert_eq!(second.run.id, first.run.id);

        // build_started event recorded.
        let events = store.events_for_project(&project.id).unwrap();
        assert!(events.iter().any(|e| e.kind == "build_started"));
    }

    #[test]
    fn start_build_whole_spec_and_no_ready_issues_behavior() {
        let store = Store::in_memory().unwrap();
        let build_profile = store
            .create_agent_profile(
                &crate::store::NewAgentProfile {
                    label: "Builder".to_string(),
                    agent: "codex".to_string(),
                    is_default_build: true,
                    ..crate::store::NewAgentProfile::default()
                },
                1_000,
            )
            .unwrap();

        // 1. Project with 0 issues allows single-shot plan_build by default.
        let empty = store
            .create_project("EmptyProj", "", "spec", "sam", 1_000)
            .unwrap();
        store
            .update_project_by(
                &empty.id,
                &ProjectPatch {
                    repo: Some("phin-tech/infinite-monkeys".to_string()),
                    ..ProjectPatch::default()
                },
                "sam",
                1_001,
            )
            .unwrap();
        store
            .set_project_approval(&empty.id, ApprovalStatus::Approved, "sam", None, 1_002)
            .unwrap();
        let empty_res =
            start_build(&store, &empty.id, &StartBuildRequest::default(), "sam", 1_003).unwrap();
        assert_eq!(empty_res.run.trigger_kind, "plan_build");
        assert!(empty_res.workflow_run.is_none());
        assert_eq!(empty_res.run.agent_name, build_profile.id);

        // 2. Project with open (non-ready) issue rejects default start_build with Conflict.
        let with_tasks = store
            .create_project("TasksProj", "", "spec", "sam", 1_010)
            .unwrap();
        store
            .update_project_by(
                &with_tasks.id,
                &ProjectPatch {
                    repo: Some("phin-tech/infinite-monkeys".to_string()),
                    ..ProjectPatch::default()
                },
                "sam",
                1_011,
            )
            .unwrap();
        store
            .set_project_approval(&with_tasks.id, ApprovalStatus::Approved, "sam", None, 1_012)
            .unwrap();
        let task = store
            .create_issue_in(
                &IssueDraft {
                    title: "Implement grid parser",
                    project: Some(&with_tasks.id),
                    ..IssueDraft::default()
                },
                1_013,
            )
            .unwrap();
        store
            .update_issue(
                &task.id,
                &crate::store::IssuePatch {
                    state: Some(IssueState::InProgress),
                    ..crate::store::IssuePatch::default()
                },
                1_014,
            )
            .unwrap();

        assert!(matches!(
            start_build(
                &store,
                &with_tasks.id,
                &StartBuildRequest::default(),
                "sam",
                1_015
            ),
            Err(WorkError::Conflict(_))
        ));

        // 3. Cannot combine whole_spec=true with issue_id.
        assert!(matches!(
            start_build(
                &store,
                &with_tasks.id,
                &StartBuildRequest {
                    whole_spec: true,
                    issue_id: Some(task.id.clone()),
                    ..StartBuildRequest::default()
                },
                "sam",
                1_016
            ),
            Err(WorkError::Invalid(_))
        ));

        // 4. Explicit whole_spec=true enqueues plan_build with sub-issue checklist instructions.
        let whole_res = start_build(
            &store,
            &with_tasks.id,
            &StartBuildRequest {
                whole_spec: true,
                ..StartBuildRequest::default()
            },
            "sam",
            1_017,
        )
        .unwrap();
        assert_eq!(whole_res.run.trigger_kind, "plan_build");
        assert!(whole_res.issue.is_none());
        assert!(whole_res.run.prompt.contains(&task.id));
        assert!(whole_res.run.prompt.contains("Implement grid parser"));
        assert!(whole_res.run.prompt.contains("check_item"));
        assert!(whole_res.run.prompt.contains("update_issue"));
    }

    #[test]
    fn maybe_auto_advance_queues_next_ready_issue_when_enabled() {
        let store = Store::in_memory().unwrap();
        let project = store
            .create_project("AutoProj", "", "spec", "sam", 1_000)
            .unwrap();
        let build_profile = store
            .create_agent_profile(
                &crate::store::NewAgentProfile {
                    label: "Auto Builder".to_string(),
                    agent: "codex".to_string(),
                    is_default_build: true,
                    ..crate::store::NewAgentProfile::default()
                },
                1_001,
            )
            .unwrap();
        let issue = store
            .create_issue_in(
                &IssueDraft {
                    title: "Next Ready",
                    project: Some(&project.id),
                    ..IssueDraft::default()
                },
                1_002,
            )
            .unwrap();

        // auto_advance off -> None.
        assert!(
            maybe_auto_advance(&store, &project.id, "sam", 1_010)
                .unwrap()
                .is_none()
        );

        // auto_advance on, but unapproved -> None.
        store
            .update_project_by(
                &project.id,
                &ProjectPatch {
                    auto_advance: Some(true),
                    repo: Some("phin-tech/infinite-monkeys".to_string()),
                    ..ProjectPatch::default()
                },
                "sam",
                1_011,
            )
            .unwrap();
        assert!(
            maybe_auto_advance(&store, &project.id, "sam", 1_012)
                .unwrap()
                .is_none()
        );

        // Approve project -> queues next ready issue.
        store
            .set_project_approval(&project.id, ApprovalStatus::Approved, "sam", None, 1_020)
            .unwrap();
        let first = maybe_auto_advance(&store, &project.id, "sam", 1_021)
            .unwrap()
            .expect("should queue next ready issue");
        assert!(!first.already_queued);
        assert_eq!(first.run.agent_name, build_profile.id);
        assert_eq!(
            first.issue.as_ref().map(|i| i.id.as_str()),
            Some(issue.id.as_str())
        );

        // Idempotent while run is already queued.
        let second = maybe_auto_advance(&store, &project.id, "sam", 1_022)
            .unwrap()
            .expect("should return already-queued run");
        assert!(second.already_queued);
        assert_eq!(second.run.id, first.run.id);

        // No ready issues left -> None.
        store
            .update_issue(
                &issue.id,
                &IssuePatch {
                    state: Some(IssueState::Done),
                    ..IssuePatch::default()
                },
                1_030,
            )
            .unwrap();
        assert!(
            maybe_auto_advance(&store, &project.id, "sam", 1_031)
                .unwrap()
                .is_none()
        );

        // When an enabled workflow exists, prefers start_workflow over start_build
        // and skips if the ready issue already has an active workflow run.
        let wf = crate::automation::create_workflow(
            &store,
            &crate::automation::WorkflowInput {
                name: "Build-Review-Fix".to_string(),
                description: String::new(),
                enabled: true,
                project_id: Some(project.id.clone()),
                trigger_state: None,
                max_loops: 3,
                budget_usd: None,
                steps: vec![crate::automation::WorkflowStepInput {
                    step_key: "build".to_string(),
                    name: "Build".to_string(),
                    step_kind: crate::state::StepKind::Agent,
                    check_kind: None,
                    sub_workflow_id: None,
                    agent_name: build_profile.id.clone(),
                    prompt_template: "Build it".to_string(),
                    enter_state: None,
                    is_entry: true,
                    pos_x: 0.0,
                    pos_y: 0.0,
                }],
                edges: vec![],
            },
            "sam",
            1_035,
        )
        .unwrap();
        let next_issue = store
            .create_issue_in(
                &IssueDraft {
                    title: "Workflow Task",
                    project: Some(&project.id),
                    ..IssueDraft::default()
                },
                1_036,
            )
            .unwrap();
        let wf_started = maybe_auto_advance(&store, &project.id, "sam", 1_040)
            .unwrap()
            .expect("should start workflow for next ready issue");
        assert!(!wf_started.already_queued);
        assert_eq!(wf_started.run.trigger_kind, "workflow");
        assert_eq!(wf_started.run.trigger_id.as_deref(), Some(wf.workflow.id.as_str()));
        assert_eq!(
            wf_started.issue.as_ref().map(|i| i.id.as_str()),
            Some(next_issue.id.as_str())
        );

        // Active workflow run on the ready issue -> skips (None).
        assert!(
            maybe_auto_advance(&store, &project.id, "sam", 1_041)
                .unwrap()
                .is_none()
        );
    }
}
