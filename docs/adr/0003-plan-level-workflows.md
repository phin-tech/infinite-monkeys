---
status: proposed
---

# Plans execute multi-agent workflows directly, retiring Milestones and mandatory Issue DAGs

Infinite Monkeys currently interposes five overlapping state machines between an approved specification and a merged
pull request: **Plan (`Project`: `ProjectStatus` × `ApprovalStatus`) → Milestone (`IntegrationStatus`) → Issue DAG
(`IssueState` + `links` + per-issue leases) → `WorkflowRun` (`WorkflowRunStatus`) → `Run` (`RunStatus` +
`RunOutcome`)**. Because `workflow_runs.issue_id` is `NOT NULL` (`src/store.rs`, `src/db.rs`), a Plan cannot run a
multi-step workflow on its own.

In practice, that 5-layer hierarchy makes execution drawn out, split-brained, and brittle. This ADR collapses the
core execution model to three layers — **Plan (`Project` + `spec`) → `WorkflowRun` → `Run`** — with breaking schema,
API, MCP, worker, and UI simplifications (backwards compatibility is explicitly non-required). Every approved Plan
executes a single cohesive workflow from implementation through agent code review, PR creation, CI/conflict/review
remediation, and merge, reserving decomposition into parallel slices strictly for explicit **Swarming**.

## 1. Context: Why the 5-Layer Model Muddles Execution

Inspecting `src/state.rs`, `src/plan.rs`, `src/automation.rs`, `src/checks.rs`, `src/worker.rs`, and `web/src/`
exposes four concrete pathologies caused by mandatory Issue and Milestone layers:

1. **Split-brain `start_build` (`src/plan.rs`):**
   - When a Plan has issues, `plan::start_build` auto-provisions `"Default Milestone Workflow"` and starts a
     `WorkflowRun` on *one ready `Issue` at a time*, relying on `plan::maybe_auto_advance` when an issue reaches
     `IssueState::Done` to advance through the DAG.
   - When a Plan has zero issues (or `whole_spec: true`), `plan::start_build` cannot start a `WorkflowRun` because
     `workflow_runs.issue_id` is `NOT NULL`. Instead, it falls back to a raw single-shot `Run`
     (`trigger_kind: "plan_build"`) with **no code review loop, no PR creation, no CI/conflict gate, and no merge**.
   - Worse, in `automation::finish_run` (`src/automation.rs`), `input.comment` is only persisted when
     `run.issue_id` is `Some(...)`, silently dropping step handoff feedback whenever `issue_id` is `None`.
2. **Fragmented per-task branches and integration ceremony (`src/worker.rs`, `src/http.rs`):**
   - `worker::ensure_workspace` creates a fresh worktree and `task/<issue_id>-<run_id>` branch per Run. Downstream
     `review` and `open-pr` prompts have to hunt with `git branch -a --list 'task/{{issue.id}}-*'`, while multi-issue
     plans need `BuiltinCheck::MilestoneComplete` and `POST /milestones/:id/tasks/:issue_id/merge-result` to stitch
     task branches together before a PR can open.
   - Branch and PR state is duplicated across `milestones.branch` / `milestones.pr_url` /
     `milestones.integration_status` and per-issue `attachments` URLs scanned by `checks::find_attached_pr` and
     `webhooks::find_issue_by_pr_urls`.
3. **Server orchestration leaked into `src/worker.rs`:**
   - When `StepKind::Check` returns `CheckResult::Pending`, `execute_check_step` parks the `WorkflowRun` in
     `WorkflowRunStatus::Waiting`, but `monkeys serve` has no background loop to re-evaluate pending checks without
     inbound webhooks.
   - To compensate, `src/worker.rs` grew `poll_open_prs`, `try_auto_rebase_or_queue_agent`,
     `publish_pr_from_worker`, `push_rebased_branch_from_worker`, and hardcoded
     `job.step_key == Some("review" | "open-pr" | "resolve-conflicts")` branches — even calling `POST /workflows`
     from inside the worker to create one-off `"Resolve PR #N Conflicts"` workflows. This violates the `AGENTS.md`
     rule that the server is authoritative and workers/clients stay thin.
4. **UI ceremony burying the Spec (`web/src/components/PlansView.svelte`):**
   - Selecting a Plan opens `projectTab = "issues"` by default, rendering Milestone blocks, blocker badges, a sticky
     3-pane Task Detail inspector, and competing `"Start next task"` vs `"Build entire spec"` buttons, when the real
     unit of intent is the collaborative Spec (`SpecPanel.svelte` + `AcpChatDrawer.svelte`).

## 2. Decision: The 3-Layer Execution Model & Default Plan Workflow

### 2.1 Collapsed 3-Layer State Machine

We retire `Milestone`, `IntegrationStatus`, `Issue`, `IssueState`, `Link`, and `LinkKind` from the architecture.
Execution is governed by three orthogonal server-authoritative state machines:

| Layer | Record | State Enum(s) (`src/state.rs`) | Responsibility |
| --- | --- | --- | --- |
| **1. Plan** | `projects` + `project_spec_revisions` + `spec_comments` | `ApprovalStatus` (`draft` \| `changes_requested` \| `approved`)<br>`ProjectStatus` (`planned` \| `started` \| `paused` \| `completed` \| `canceled`) | Collaborative ACP spec authoring, optimistic-concurrency review rounds (`spec_version`), target `repo` / `default_branch`, and canonical `branch` / `pr_url`. |
| **2. WorkflowRun** | `workflow_runs` (keyed on `project_id`) | `WorkflowRunStatus` (`running` \| `waiting` \| `paused_max_loops` \| `paused_budget` \| `completed` \| `failed` \| `canceled`) | Multi-step graph execution over a Plan (`implement`, `code_review`, `create_pr`, `ci_and_pr_gate`, `fix_pr`, `merge`), enforcing `max_loops`, edge `max_traversals`, `budget_usd`, and token/cost rollups. |
| **3. Run** | `runs` | `RunStatus` (`queued` \| `running` \| `completed` \| `failed` \| `canceled`)<br>`RunOutcome` (`done` \| `approved` \| `changes_requested` \| `failed`) | Atomic leased unit of execution claimed by pull-based external workers (`StepKind::Agent`) or evaluated deterministically at `$0` by the server (`StepKind::Check`). |

### 2.2 End-to-End Plan Lifecycle & Default Workflow Graph

1. **Plan / Spec (`draft` ↔ `changes_requested` → `approved`):** The user collaborates with a local ACP coding agent
   (`AcpChatDrawer.svelte` via `monkeys acp-bridge` or Tauri ACP) and inline review rounds (`plan::submit_review`) to
   author `projects.spec`.
2. **Build Start (`POST /projects/:id/build`):** Requires `approval_status == approved` and `projects.repo` set.
   Assigns `projects.branch` (default `plan/<project_id_lower>`), transitions `projects.status` to `started`, and
   launches a `WorkflowRun` on the Plan's workflow (seeding the server's **Default Plan Workflow** if none is
   configured).
3. **Default Plan Workflow Graph:**

```mermaid
flowchart LR
    Impl["implement (Agent: build)"]
    Rev["code_review (Agent: code_review)"]
    PR["create_pr (Check: create_pr)"]
    Gate["ci_and_pr_gate (Check: pr_gate)"]
    Fix["fix_pr (Agent: build)"]
    Merge["merge (Check: merge_pr)"]
    Done(["Plan status = completed"])

    Impl -- "done" --> Rev
    Rev -- "changes_requested (max 3)" --> Impl
    Rev -- "approved" --> PR
    PR -- "done" --> Gate
    Gate -- "pending (CI running)" --> Gate
    Gate -- "changes_requested (max 5): CI / conflict / review" --> Fix
    Fix -- "done" --> Gate
    Gate -- "approved (clean)" --> Merge
    Merge -- "changes_requested (SHA race)" --> Gate
    Merge -- "done (set_project_status: completed)" --> Done
```

Step semantics in the Default Plan Workflow:

- **`implement` (`StepKind::Agent`, role `"build"`, `is_entry: true`):** Implements `{{project.spec}}` (and any prior
  review feedback) on `{{project.branch}}`, runs repository tests/linters, commits, and calls
  `finish_run(outcome="done", comment="...")`. The worker pushes `{{project.branch}}` to `origin`.
- **`code_review` (`StepKind::Agent`, role `"code_review"`):** Inspects
  `git diff origin/{{project.default_branch}}...origin/{{project.branch}}` against `{{project.spec}}` and runs
  verification commands. Must report `outcome="approved"` or `outcome="changes_requested"` (looping back to
  `implement` up to `max_traversals: Some(3)`).
- **`create_pr` (`StepKind::Check`, `BuiltinCheck::CreatePr`):** Server idempotently adopts an existing open PR for
  `head = <owner>:<project.branch>` or opens a new PR against `project.default_branch`, persists `projects.pr_url`,
  and emits `RunOutcome::Done`.
- **`ci_and_pr_gate` (`StepKind::Check`, `BuiltinCheck::PrGate`):** Server evaluates CI check-runs, GitHub mergeability
  (conflicts against `default_branch`), and GitHub PR review feedback:
  - Any failing check-run, merge conflict (`mergeable == Some(false)` / `mergeable_state == "dirty"`), or active
    `CHANGES_REQUESTED` review / unaddressed review thread since the current `head.sha` emits
    `RunOutcome::ChangesRequested` with a structured diagnostic report, routing to `fix_pr`.
  - In-progress checks or `mergeable == None` (with zero failures so far) returns `CheckResult::Pending`, parking the
    `WorkflowRun` in `WorkflowRunStatus::Waiting` until woken by a GitHub webhook or the server's background check
    ticker.
  - All checks green, conflict-free, and review-clean emits `RunOutcome::Approved`, routing to `merge`.
- **`fix_pr` (`StepKind::Agent`, role `"build"`):** Receives the consolidated failure/conflict/review report from
  `ci_and_pr_gate`, fetches `origin/{{project.default_branch}}`, rebases if conflicted, fixes CI failures or review
  comments, verifies tests, commits (worker pushes `--force-with-lease`), and returns `RunOutcome::Done` back into
  `ci_and_pr_gate` (capped at `max_traversals: Some(5)`).
- **`merge` (`StepKind::Check`, `BuiltinCheck::MergePr`):** Server merges the PR via GitHub's REST API
  (`PUT /repos/{owner}/{repo}/pulls/{number}/merge` guarded by `sha = head.sha`). If the base branch moved or head
  raced (`405`/`409`), emits `RunOutcome::ChangesRequested` back to `ci_and_pr_gate`; on merge (`200`), follows the
  terminal edge (`to_step: None`, `set_project_status: Some(ProjectStatus::Completed)`), marking the Plan `completed`.

### 2.3 Explicit Swarming (Opt-In Parallel Fan-Out)

Splitting work into parallel units is **never** required to run a Plan. When a large spec has genuinely independent
tracks, swarming reuses `workflow_runs.parent_workflow_run_id` rather than resurrecting mandatory Issues and
Milestones:

- A `StepKind::Swarm` step (populated either via `POST /projects/:id/swarm` / MCP `swarm_plan` or by a preceding
  `decompose` agent step passing JSON slice definitions) parks the parent `WorkflowRun` in
  `WorkflowRunStatus::Waiting` and spawns $N$ concurrent child `WorkflowRun`s (`parent_workflow_run_id = parent.id`).
- Each child `WorkflowRun` carries `slice_key`, `slice_title`, `slice_prompt`, and an isolated slice branch
  `plan/<project_id>/<slice_key>`, allowing up to `max_workers` external workers to execute slices in parallel
  worktrees without colliding.
- `propagate_to_parent_workflow` (`src/automation.rs`) rolls up child token/cost usage onto the parent and wakes the
  parent only when **all** sibling child `WorkflowRun`s reach a terminal state:
  - All `completed` → parent receives `RunOutcome::Done` and routes to an `integrate_swarm` agent/merge step that
    merges `plan/<project_id>/*` onto `projects.branch`, then continues through `code_review` → `create_pr` →
    `ci_and_pr_gate` → `merge` as a single PR.
  - Any `failed` / `canceled` → parent cancels remaining queued siblings and routes `RunOutcome::Failed` (or pauses
    for human inspection).

## 3. Schema & State Changes

All schema changes apply identically to SQLite (`V2_TABLES` + `migrate_v22` in `src/store.rs`, bumping
`PRAGMA user_version` to `22`) and Postgres (`POSTGRES_V2_SCHEMA` + `schema_migrations` version `22` in `src/db.rs`),
using **only** `TEXT`, `BIGINT`/`INTEGER`, and `REAL`/`DOUBLE PRECISION` columns in compliance with
`DbRow::from_postgres`.

### 3.1 Table Changes (`migrate_v22`)

- **`projects` (updated):**
  - Add `branch TEXT` (nullable; populated when build starts, e.g. `plan/prj-1a2b3c4d`).
  - Add `pr_url TEXT` (nullable; canonical GitHub PR URL for the Plan).
  - Add `workflow_id TEXT REFERENCES workflows(id) ON DELETE SET NULL` (optional explicit workflow override).
  - Add `merge_method TEXT NOT NULL DEFAULT 'squash'` (`squash` | `merge` | `rebase`).
  - Drop `auto_advance`.
- **`workflow_runs` (re-keyed on `project_id`):**
  - Replace `issue_id TEXT NOT NULL` and `milestone_id TEXT` with
    `project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE`.
  - Retain `parent_workflow_run_id TEXT REFERENCES workflow_runs(id) ON DELETE SET NULL`.
  - Add optional swarm-slice fields: `slice_key TEXT`, `slice_title TEXT`, `slice_prompt TEXT`, `branch TEXT`.
  - Indexes: `idx_workflow_runs_project(project_id)`, `idx_workflow_runs_parent(parent_workflow_run_id)`,
    `idx_workflow_runs_waiting(status)`.
- **`runs` (cleaned up):**
  - Keep `project_id TEXT REFERENCES projects(id) ON DELETE CASCADE` and
    `workflow_run_id TEXT REFERENCES workflow_runs(id) ON DELETE SET NULL`.
  - Add `branch TEXT` (resolved branch for the worker worktree: slice branch if swarming, else `projects.branch`).
  - Add `output_comment TEXT` (stores the agent/check `finish_run` handoff comment directly on the `runs` row in
    addition to `comments`, guaranteeing `advance_workflow` always has feedback text).
  - Drop `issue_id` and `milestone_id`.
- **`comments` (re-keyed on `project_id`):**
  - Recreate as `(id INTEGER PRIMARY KEY AUTOINCREMENT / BIGSERIAL, project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE, workflow_run_id TEXT REFERENCES workflow_runs(id) ON DELETE SET NULL, run_id TEXT REFERENCES runs(id) ON DELETE SET NULL, agent TEXT NOT NULL, body TEXT NOT NULL, created_at BIGINT NOT NULL)`.
  - Index: `idx_comments_project(project_id, id)`.
- **`workflows`, `workflow_steps`, `workflow_edges` (decoupled from `IssueState`):**
  - `workflows`: drop `trigger_state`; add `is_default BIGINT NOT NULL DEFAULT 0`.
  - `workflow_steps`: drop `enter_state`.
  - `workflow_edges`: replace `set_state` with `set_project_status TEXT` (`Option<ProjectStatus>`).
- **`schedules` & `events`:**
  - `schedules`: drop `from_state`, `to_state`, `label_filter`.
  - `events`: drop `issue`; add `workflow_run_id TEXT` and `run_id TEXT`.
- **Dropped tables:**
  - `milestones`
  - `issues`
  - `links`
  - `attachments`

### 3.2 `src/state.rs` & `src/checks.rs` Changes

- **Removed enums:** `IntegrationStatus`, `IssueState`, `LinkKind`.
- **Updated `StepKind`:** `Agent`, `Wait`, `Check`, `SubWorkflow`, `Swarm` (`"swarm"`).
- **Updated `ScheduleKind`:** `Cron`, `Event` (remove `StateTransition`).
- **Updated `TriggerEventKind`:** `PlanApproved`, `PlanChangesRequested`, `PlanCompleted`, `CommentCreated` (remove
  `IssueCreated`).
- **Updated `BuiltinCheck` (`src/state.rs`, `src/checks.rs`):**
  - `run_builtin_check(store, check, project, wf_run, actor, now)` now takes `&Project` and `&WorkflowRun` instead of
    `&Issue`:
    - `HasPr` (`"has_pr"`): checks `project.pr_url` is set and parses as a valid GitHub PR URL.
    - `CreatePr` (`"create_pr"`): idempotently checks `GET /repos/{owner}/{repo}/pulls?head={owner}:{branch}&state=open`
      before `POST /repos/{owner}/{repo}/pulls`, writes `projects.pr_url`, and returns `RunOutcome::Done`.
    - `PrChecksGreen` (`"pr_checks_green"`): checks GitHub check-runs on `project.pr_url`'s `head.sha`.
    - `PrGate` (`"pr_gate"`): composite check over `pulls/{n}`, `commits/{sha}/check-runs`, `pulls/{n}/reviews`, and
      `pulls/{n}/comments` (handling CI status, merge conflicts via `mergeable` / `mergeable_state`, and
      `CHANGES_REQUESTED` / review feedback).
    - `MergePr` (`"merge_pr"`): executes `PUT /repos/{owner}/{repo}/pulls/{n}/merge` with `sha = head.sha` and
      `merge_method = project.merge_method`.
  - Remove `CriteriaComplete`, `HasVerification`, `NoOpenBlockers`, and `MilestoneComplete`.
- **Lock-free check polling in `spawn_scheduler` (`src/lib.rs`):**
  - Extend `spawn_scheduler` (and inbound GitHub webhook handling in `src/webhooks.rs`) to re-evaluate
    `workflow_runs` in `WorkflowRunStatus::Waiting` whose `current_step` is a `StepKind::Check`.
  - **Concurrency invariant:** Never perform `ureq` calls to `api.github.com` while holding `Mutex<Store>`. Snapshot
    due waiting `(wf_run_id, workflow_id, step_key, project)` tuples under the lock, drop `MutexGuard<Store>` to run
    the GitHub HTTP queries, then re-acquire the lock and advance the `WorkflowRun` only if its `(status, current_step)`
    is unchanged.
- **Prompt template variables (`automation::render_prompt`):**
  - Replace `{{issue.*}}` placeholders with `{{project.id}}`, `{{project.name}}`, `{{project.summary}}`,
    `{{project.spec}}`, `{{project.spec_version}}`, `{{project.repo}}`, `{{project.default_branch}}`,
    `{{project.branch}}`, `{{project.pr_url}}`, `{{workflow_run.id}}`, and optional `{{slice.key}}`,
    `{{slice.title}}`, `{{slice.prompt}}`.

## 4. API, MCP & Worker Impact

### 4.1 HTTP API (`src/http.rs`)

- **Removed routes:**
  - `/milestones/*` (`GET`, `PATCH`, `POST /milestones/:id/tasks/:issue_id/merge-result`)
  - `/issues/*` (all CRUD, lease, checklist, complete, comment, link, attachment, and archive routes)
  - `POST /projects/:id/steps`, `POST /projects/:id/next`, `GET /projects/:id/status`
- **Updated / new Plan & Workflow routes:**
  - `POST /projects` — `{ name, summary?, spec?, repo?, default_branch?, branch?, workflow_id?, merge_method?, review_agent?, build_agent? }`.
  - `GET /projects` — returns `ProjectSummary[]` embedding `active_workflow_run: Option<WorkflowRun>` (current step,
    status, loop count, cost) rather than `PlanCounts`.
  - `GET /projects/:id` — returns `{ project, active_workflow_run, workflow_runs, comments }`.
  - `PATCH /projects/:id` — updates Plan metadata, `branch`, `pr_url`, `workflow_id`, `merge_method`, `review_agent`,
    `build_agent`, or `spec` (with `base_spec_version` optimistic concurrency).
  - `POST /projects/:id/build` — `{ workflow_id?, agent_name? }`. Validates `approval_status == approved` and `repo`
    present; returns existing active `WorkflowRun` (`200`, `already_active: true`) or starts a new Plan `WorkflowRun`
    (`201`, `{ workflow_run, run, already_active: false }`).
  - `POST /projects/:id/swarm` — `{ slices: [{ key, title, prompt }], slice_workflow_id? }` for explicit parallel
    fan-out.
  - `GET /projects/:id/comments` & `POST /projects/:id/comments` — Plan-level execution and discussion comments.
  - `POST /workflows/:id/start` — `{ project_id }` (replaces `{ issue_id }`).
  - `GET /workflow-runs` — query params `?project_id=...&workflow_id=...&status=...`.
  - `POST /webhooks/:id/receive` — GitHub PR/check events match `projects.pr_url` directly via
    `store.find_project_by_pr_url` and trigger immediate re-evaluation of any waiting `PrGate` / `Wait` step on that
    Plan's active `WorkflowRun`.

### 4.2 MCP Server (`src/mcp.rs`)

- **Retire 18 Issue/DAG tools:** `list_issues`, `show_issue`, `create_issue`, `update_issue`, `check_item`,
  `claim_issue`, `renew_claim`, `release_issue`, `comment_issue`, `link_issues`, `unlink_issues`, `attach_url`,
  `archive_issue`, `archive_done`, `add_plan_steps`, `plan_status`, `next_step`, `complete_step`.
- **Focused Plan + Workflow toolset:**
  - Spec & Plan authoring: `list_projects`, `show_project`, `create_plan`, `update_plan`, `export_plan`,
    `archive_project`, `get_plan_review`, `submit_plan_spec`, `resolve_spec_comment`, `approve_plan`,
    `wait_for_plan_review`.
  - Execution & Runs: `start_build` (`{ project, workflow_id?, agent_name? }`), `swarm_plan`,
    `comment_plan` (`{ project, body }`), `list_workflows`, `start_workflow` (`{ workflow_id, project_id }`),
    `list_workflow_runs` (`{ project_id?, workflow_id? }`), `signal_workflow_run`, `list_runs`, `next_run`,
    `claim_run`, `finish_run`, `flag_error`.
  - Config & Automation: `list_agent_profiles`, `list_agent_types`, `list_schedules`, `create_schedule`,
    `trigger_schedule`, `list_webhooks`, `create_webhook`.

### 4.3 Pull-Based Workers (`src/worker.rs` & `workers/herdr/infinite-monkeys/`)

- **Shared Plan branch per `WorkflowRun` (`src/worker.rs`):**
  - `ensure_workspace` keys the worktree directory on `workflow_run_id` (falling back to `run_id` for standalone
    runs) and checks out `run.branch` (e.g. `plan/<project_id>` from `origin/<branch>` if it exists on the remote, else
    from `origin/<default_branch>`).
  - Rework passes (`implement` attempt 2+, `fix_pr`) automatically land on the exact branch created by attempt 1
    without branch-hunting shell globs.
- **Delete leaked workflow logic from `src/worker.rs`:**
  - Remove `poll_open_prs`, `try_auto_rebase_or_queue_agent`, `publish_pr_from_worker`,
    `push_rebased_branch_from_worker`, and all hardcoded `job.step_key` checks.
  - When an `Agent` run finishes cleanly in a git repository and `HEAD` differs from `origin/<branch>`, the worker
    pushes `HEAD:refs/heads/<branch>` with `--force-with-lease` before reporting completion so server-side
    `CreatePr` / `PrGate` / `MergePr` checks always inspect the latest pushed commits.
- **Herdr desktop mod (`workers/herdr/infinite-monkeys/model.js`):**
  - Remove `issue_id` handling from `buildAgentPrompt`, `buildHcLaunchArgs`, and `describeRun`; display Plan name,
    `step_key`, and `branch` uniformly from server `Run` payloads while keeping `model.js` 100% pure (`node --test`).

## 5. Web UI Impact (`web/src/`)

- **`PlansView.svelte` & `web/src/lib/router.ts`:**
  - Remove the `Tasks` (`issues`) tab, Milestone grouping blocks, `orderIssues.ts`, the `"All tasks"` view, the sticky
    right-hand Task Detail pane, and the dual `"Start next task"` / `"Build entire spec"` buttons.
  - Simplify routes in `router.ts` to `/app/plans` and `/app/plans/:projectId` (removing `/app/issues/:id` and
    `/app/plans/:projectId/:issueId`).
  - Default every Plan to **Spec** (`SpecPanel.svelte` + `AcpChatDrawer.svelte`), backed by three clean tabs:
    1. **Spec:** Collaborative GFM + Mermaid spec editor, revision diff viewer, inline `spec_comments`, and ACP chat
       drawer.
    2. **Execution:** Live step-by-step progress bar and mini-DAG for the Plan's active `WorkflowRun`
       (`implement` → `code_review` → `create_pr` → `ci_and_pr_gate` / `fix_pr` → `merge`), branch & `PR ↗` pills,
       Pause/Resume/Signal/Cancel actions, optional Swarm child-slice cards, token/cost rollup, and live streaming step
       logs.
    3. **Ledger (`LedgerPanel.svelte`):** Chronological audit log of spec revisions, approvals, workflow runs, PR
       checks, and Plan comments.
  - Single state-driven primary action in the Plan header: **Approve** (when `draft` / `changes_requested`) →
    **Build Plan** (when `approved` and idle) → live workflow status pill + **View DAG →** / **PR ↗** (when `started`
    or `completed`).
- **`WorkflowsView.svelte`:**
  - Remove `IssueState` fields (`trigger_state`, `enter_state`, `set_state`) and `startIssueId`; bind manual
    **"Run Workflow"** to a `Project` picker (`startProjectId`) and expose `set_project_status` (`completed`) on
    terminal edges.
  - Update `CHECK_PRESETS` to `create_pr`, `has_pr`, `pr_checks_green`, `pr_gate`, and `merge_pr`.
  - Update `makeNewWorkflow()` to scaffold the 6-step Plan workflow template with `{{project.*}}` placeholders.
- **`RunsView.svelte`, `SchedulesView.svelte`, & `docs/fsm.html`:**
  - `RunsView.svelte`: Link every Run directly to its Plan (`/app/plans/:projectId`) and `WorkflowRun`
    (`/app/runs/:workflowRunId`), displaying `run.branch` and `project.pr_url`.
  - `SchedulesView.svelte`: Remove `state_transition` (`IssueState`) inputs; retain `cron` and Plan lifecycle `event`
    triggers.
  - Update `docs/fsm.html` from the 5-tab Issue/Milestone architecture to the 3-layer `Plan` → `WorkflowRun` → `Run`
    architecture.

## 6. Implementation Plan

Each phase leaves the workspace compiling and passing verification checks:

1. **Phase 1 — Schema, State Enums & Store (`src/state.rs`, `src/db.rs`, `src/store.rs`):**
   - Remove `IntegrationStatus`, `IssueState`, `LinkKind`, `Milestone`, `Issue`, `Link`, and `Attachment`.
   - Author `migrate_v22` in both SQLite and Postgres (`V2_TABLES` + `POSTGRES_V2_SCHEMA`), adding `branch`, `pr_url`,
     `workflow_id`, and `merge_method` to `projects`, re-keying `workflow_runs` and `comments` on `project_id`, and
     adding `branch` + `output_comment` to `runs`.
2. **Phase 2 — Built-in GitHub PR Gate & Merge Checks (`src/checks.rs`, `src/github.rs`, `src/lib.rs`):**
   - Port `HasPr`, `CreatePr`, and `PrChecksGreen` from `&Issue` to `&Project`.
   - Implement `BuiltinCheck::PrGate` (check-runs + mergeability/conflicts + PR review state/comments) and
     `BuiltinCheck::MergePr` (`PUT .../merge` with SHA guard).
   - Add lock-free periodic re-evaluation of `Waiting` check steps in `spawn_scheduler` (`src/lib.rs`) and PR URL
     matching in `src/webhooks.rs`.
3. **Phase 3 — Plan-Level Workflow Engine & Default Workflow (`src/automation.rs`, `src/plan.rs`):**
   - Re-key `start_workflow`, `advance_workflow`, `route_workflow_edge`, `execute_check_step`, `signal_workflow_run`,
     and `render_prompt` onto `project_id` + `{{project.*}}`.
   - Implement `StepKind::Swarm` multi-child fan-out/join on `parent_workflow_run_id`.
   - Replace `ensure_default_milestone_workflow`, `maybe_auto_advance`, `next_step`, and `complete_step` in
     `src/plan.rs` with the unified Plan-level `start_build` and **Default Plan Workflow** seeder.
4. **Phase 4 — HTTP, MCP, CLI & Thin Workers (`src/http.rs`, `src/mcp.rs`, `src/cli.rs`, `src/worker.rs`, `workers/herdr/`):**
   - Update HTTP routes, MCP tool definitions, and CLI subcommands to the Plan-centric contract.
   - Simplify `src/worker.rs` to use `workflow_run_id` worktrees on `run.branch` with automatic branch push on clean
     exit, deleting `poll_open_prs` and hardcoded `step_key` branches.
   - Update `workers/herdr/infinite-monkeys/model.js` and `model.test.mjs`, then sync to
     `~/.config/herdr-app/mods/infinite-monkeys/`.
   - Verify: `cargo test --lib && cargo clippy --all-targets -- -D warnings` and `node --test workers/herdr/infinite-monkeys/model.test.mjs`.
5. **Phase 5 — Web UI & Architecture Docs (`web/src/`, `docs/fsm.html`):**
   - Update `web/src/lib/types.ts` and `router.ts`; refactor `PlansView.svelte` around **Spec / Execution / Ledger**,
     and update `WorkflowsView.svelte`, `RunsView.svelte`, and `SchedulesView.svelte`.
   - Refresh `docs/fsm.html` to reflect the 3-layer FSM.
   - Verify: `npm --prefix web run check && npm --prefix web run build`.

## Considered Options

- **Keep `issues` as a hidden 1:1 synthetic wrapper per Plan so `workflow_runs.issue_id` stays unchanged.** Rejected:
  backwards compatibility is not required, and keeping a phantom `Issue` per `Project` preserves duplicate statuses,
  dead MCP tools, extra joins, and confusing UI/API concepts without solving any real problem.
- **Keep `poll_open_prs` and `gh pr create` / `gh pr merge` inside `src/worker.rs`.** Rejected: couples PR creation,
  conflict policy, and merge transitions to one specific worker binary (`monkeys worker`), breaks other runners (such
  as the Herdr desktop mod), and prevents the Workflow DAG from representing `ci_and_pr_gate ↔ fix_pr → merge` with
  explicit `max_traversals` and `budget_usd` guardrails. Workers remain responsible only for git worktree execution
  and pushing `run.branch`; the server drives the GitHub PR state machine via `src/checks.rs` and `src/webhooks.rs`.
- **Separate `swarm_tasks` table for parallel swarming.** Rejected: `workflow_runs` already supports hierarchical
  execution via `parent_workflow_run_id` and token/cost rollups. Adding nullable `slice_key`, `slice_title`,
  `slice_prompt`, and `branch` columns to `workflow_runs` supports parallel fan-out/join without introducing a fourth
  persistence layer.
