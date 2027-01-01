// Exact TypeScript types mirroring the Infinite Monkeys Rust JSON API (3-layer Plan -> WorkflowRun -> Run).

export type ProjectStatusValue =
  | "planned"
  | "started"
  | "paused"
  | "completed"
  | "canceled";

export type ApprovalStatus = "draft" | "approved" | "changes_requested";

export type ScheduleKind = "cron" | "event";

export type TriggerEventKind =
  | "plan_approved"
  | "plan_changes_requested"
  | "plan_completed"
  | "comment_created";

export type WebhookSource = "generic" | "github" | "linear";

export type RunOutcome = "done" | "approved" | "changes_requested" | "failed";

export type RunStatus =
  | "queued"
  | "running"
  | "completed"
  | "failed"
  | "canceled";

export type StepKind = "agent" | "wait" | "check" | "sub_workflow" | "swarm";

export type BuiltinCheck =
  | "has_pr"
  | "create_pr"
  | "pr_checks_green"
  | "pr_gate"
  | "merge_pr";

export type WorkflowRunStatus =
  | "running"
  | "waiting"
  | "completed"
  | "failed"
  | "paused"
  | "paused_max_loops"
  | "paused_budget"
  | "canceled";

export interface Identity {
  agent: string;
  via: string;
}

export interface Project {
  id: string;
  name: string;
  summary: string;
  spec: string;
  status: ProjectStatusValue;
  approval_status: ApprovalStatus;
  approved_by: string | null;
  approved_at: number | null;
  approval_note: string | null;
  created_by: string;
  created_at: number;
  updated_at: number;
  archived_at: number | null;
  repo: string | null;
  default_branch: string;
  branch: string | null;
  pr_url: string | null;
  workflow_id: string | null;
  merge_method: string;
  spec_version: number;
  review_agent: string | null;
  build_agent: string | null;
}

export interface ProjectSummary extends Project {
  active_workflow_run: WorkflowRun | null;
}

export interface Comment {
  id: number;
  project_id: string;
  workflow_run_id: string | null;
  run_id: string | null;
  agent: string;
  body: string;
  created_at: number;
}

export interface ProjectEvent {
  id: number;
  project: string | null;
  workflow_run_id: string | null;
  run_id: string | null;
  actor: string;
  kind: string;
  detail: Record<string, unknown>;
  created_at: number;
}

export interface ProjectDetail {
  project: Project;
  active_workflow_run: WorkflowRun | null;
  workflow_runs: WorkflowRun[];
  comments: Comment[];
}

export interface Schedule {
  id: string;
  name: string;
  enabled: boolean;
  kind: ScheduleKind;
  cron_expr: string | null;
  project_id: string | null;
  agent_name: string;
  prompt_template: string;
  webhook_url: string | null;
  workflow_id: string | null;
  event_kind: TriggerEventKind | null;
  mention_filter: string | null;
  last_run_at: number | null;
  next_run_at: number | null;
  created_by: string;
  created_at: number;
  updated_at: number;
}

export interface Webhook {
  id: string;
  name: string;
  enabled: boolean;
  source: WebhookSource;
  project_id: string | null;
  label_filter: string | null;
  workflow_id: string | null;
  agent_name: string | null;
  prompt_template: string;
  created_by: string;
  created_at: number;
  updated_at: number;
}

export interface WebhookCreated {
  webhook: Webhook;
  signing_secret: string;
}

export interface Run {
  id: string;
  trigger_kind: string;
  trigger_id: string | null;
  workflow_run_id: string | null;
  step_key: string | null;
  attempt: number;
  via_edge_id: string | null;
  project_id: string | null;
  branch: string | null;
  agent_name: string;
  prompt: string;
  status: RunStatus;
  outcome: RunOutcome | null;
  claimed_by: string | null;
  lease_until: number | null;
  model: string | null;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cost_usd: number;
  comment_id: number | null;
  output_comment: string | null;
  error: string | null;
  created_at: number;
  started_at: number | null;
  finished_at: number | null;
}

export interface Workflow {
  id: string;
  name: string;
  description: string;
  enabled: boolean;
  project_id: string | null;
  is_default: boolean;
  max_loops: number;
  budget_usd: number | null;
  version: number;
  created_by: string;
  created_at: number;
  updated_at: number;
}

export interface WorkflowStep {
  id: string;
  workflow_id: string;
  step_key: string;
  name: string;
  step_kind: StepKind;
  check_kind?: BuiltinCheck | null;
  sub_workflow_id?: string | null;
  agent_name: string;
  prompt_template: string;
  is_entry: boolean;
  pos_x: number;
  pos_y: number;
}

export interface WorkflowEdge {
  id: string;
  workflow_id: string;
  from_step: string;
  to_step: string | null;
  on_outcome: RunOutcome;
  set_project_status: ProjectStatusValue | null;
  label: string;
  max_traversals: number | null;
}

export interface WorkflowDetail {
  workflow: Workflow;
  steps: WorkflowStep[];
  edges: WorkflowEdge[];
}

export interface WorkflowRun {
  id: string;
  workflow_id: string;
  workflow_version: number;
  project_id: string;
  parent_workflow_run_id?: string | null;
  slice_key?: string | null;
  slice_title?: string | null;
  slice_prompt?: string | null;
  branch?: string | null;
  status: WorkflowRunStatus;
  current_step: string | null;
  loop_count: number;
  total_input_tokens: number;
  total_output_tokens: number;
  total_cache_read_tokens: number;
  total_cost_usd: number;
  started_by: string;
  started_at: number;
  finished_at: number | null;
}

export interface WorkflowRunDetail {
  workflow_run: WorkflowRun;
  steps_runs: Run[];
}

export interface SwarmSliceInput {
  key: string;
  title: string;
  prompt: string;
  agent?: string | null;
}

export interface SwarmPlanResponse {
  workflow_run: WorkflowRun;
  children: WorkflowRun[];
}

export type SpecCommentStatus = "open" | "resolved";

export interface SpecRevision {
  project_id: string;
  version: number;
  spec: string;
  actor: string;
  created_at: number;
}

export interface SpecComment {
  id: string;
  project_id: string;
  spec_version: number;
  heading: string | null;
  quote: string | null;
  line_start: number | null;
  body: string;
  author: string;
  status: SpecCommentStatus;
  resolution_note: string | null;
  created_at: number;
  resolved_at: number | null;
  resolved_by: string | null;
}

export interface PlanReviewResponse {
  project_id: string;
  spec_version: number;
  approval_status: ApprovalStatus;
  approval_note: string | null;
  spec: string;
  after_version: number | null;
  spec_diff: string;
  revisions: SpecRevision[];
  comments: SpecComment[];
}

export interface SubmitReviewCommentInput {
  heading?: string | null;
  quote?: string | null;
  line_start?: number | null;
  body: string;
}

export interface ResolveCommentInput {
  id: string;
  resolution_note?: string | null;
}

export interface SubmitReviewRequest {
  status?: ApprovalStatus;
  note?: string;
  spec?: string;
  base_spec_version?: number;
  comments?: SubmitReviewCommentInput[];
  resolve_comments?: ResolveCommentInput[];
}

export interface PluginInfo {
  id: string;
  name: string;
  description?: string | null;
  hooks: string[];
}

export interface Worker {
  id: string;
  owner: string;
  name: string;
  kind: string;
  repos: string[];
  status: string;
  online: boolean;
  last_seen_at: number;
  created_at: number;
}

export type PermissionMode = "ask" | "auto_edit" | "yolo";

export type SandboxMode = "default" | "off";

export type EffortLevel = "low" | "medium" | "high";

export interface AgentProfile {
  id: string;
  label: string;
  plugin_id: string | null;
  agent: string;
  model: string | null;
  permission_mode: PermissionMode;
  sandbox: SandboxMode;
  effort: EffortLevel | null;
  is_default_review: boolean;
  is_default_build: boolean;
  default_roles: string[];
  created_at: number;
  updated_at: number;
}

export interface NewAgentProfile {
  label: string;
  plugin_id?: string | null;
  agent: string;
  model?: string | null;
  permission_mode?: PermissionMode;
  sandbox?: SandboxMode;
  effort?: EffortLevel | null;
  is_default_review?: boolean;
  is_default_build?: boolean;
  default_roles?: string[];
}

export interface AgentProfilePatch {
  label?: string;
  plugin_id?: string | null;
  agent?: string;
  model?: string | null;
  permission_mode?: PermissionMode;
  sandbox?: SandboxMode;
  effort?: EffortLevel | null;
  is_default_review?: boolean;
  is_default_build?: boolean;
  default_roles?: string[];
}

export interface StartBuildRequest {
  workflow_id?: string | null;
  agent_name?: string | null;
}

export interface StartBuildResponse {
  workflow_run: WorkflowRun;
  run: Run | null;
  already_active: boolean;
}

export interface AgentType {
  id: string;
  label: string;
  bin: string;
  subcommand: string[];
  model_flag: string | null;
  prompt_flag: string | null;
  print_prompt_flag: string | null;
  ask_args: string[];
  auto_edit_args: string[];
  yolo_args: string[];
  sandbox_off_args: string[];
  effort_flag: string | null;
  mcp_approve_args: string[];
  acp_args?: string[];
  extra_args: string[];
  created_at: number;
  updated_at: number;
}

export interface NewAgentType {
  id: string;
  label: string;
  bin: string;
  subcommand?: string[];
  model_flag?: string | null;
  prompt_flag?: string | null;
  print_prompt_flag?: string | null;
  ask_args?: string[];
  auto_edit_args?: string[];
  yolo_args?: string[];
  sandbox_off_args?: string[];
  effort_flag?: string | null;
  mcp_approve_args?: string[];
  acp_args?: string[];
  extra_args?: string[];
}

export interface AgentTypePatch {
  label?: string;
  bin?: string;
  subcommand?: string[];
  model_flag?: string | null;
  prompt_flag?: string | null;
  print_prompt_flag?: string | null;
  ask_args?: string[];
  auto_edit_args?: string[];
  yolo_args?: string[];
  sandbox_off_args?: string[];
  effort_flag?: string | null;
  mcp_approve_args?: string[];
  acp_args?: string[];
  extra_args?: string[];
}

export type ContextMenuItem =
  | {
      sep: true;
      label?: never;
      hint?: never;
      danger?: never;
      disabled?: never;
      action?: never;
    }
  | {
      sep?: false;
      label: string;
      hint?: string;
      danger?: boolean;
      disabled?: boolean;
      action: () => void | Promise<void>;
    };
