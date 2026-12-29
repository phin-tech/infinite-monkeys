//! Plan authoring, DAG cycle validation, readiness/bottleneck analysis, and step execution for `infinite-monkeys`.
//!
//! All multi-row writes run inside a transaction (`with_transaction`) so a validation or storage error leaves the store
//! untouched.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::checklist::{self, Checkbox};
use crate::db::Db;
use crate::state::{ApprovalStatus, IssueState, LinkKind, ProjectStatus};
use crate::store::{
    Attachment, Comment, Issue, IssueDraft, IssuePatch, Link, Milestone, Project, ProjectPatch,
    Store, WorkError, parse_col,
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
}
