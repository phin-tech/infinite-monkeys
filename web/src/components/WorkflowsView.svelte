<script lang="ts">
  import "@xyflow/svelte/dist/style.css";
  import {
    Background,
    BackgroundVariant,
    Controls,
    MarkerType,
    SvelteFlow,
    type Connection,
    type Edge,
    type EdgeTypes,
    type Node,
    type NodeChangeset,
    type NodeTypes,
  } from "@xyflow/svelte";
  import { tick, untrack } from "svelte";
  import { api, formatCost, formatTime, formatTokens } from "../lib/api";
  import { openContextMenu } from "../lib/contextMenu.svelte";
  import { routeUrl } from "../lib/router";
  import { toast, toastError } from "../lib/toasts.svelte";
  import type {
    BuiltinCheck,
    Comment,
    ProjectStatusValue,
    ProjectSummary,
    Run,
    RunOutcome,
    StepKind,
    WorkflowDetail,
    WorkflowRun,
    WorkflowRunDetail,
  } from "../lib/types";
  import WorkflowEdge from "./workflow/WorkflowEdge.svelte";
  import WorkflowFinishNode from "./workflow/WorkflowFinishNode.svelte";
  import WorkflowStepNode from "./workflow/WorkflowStepNode.svelte";
  import type {
    EdgeColorClass,
    EdgeLimitClass,
    WorkflowEdgeData,
    WorkflowFinishNodeData,
    WorkflowStepNodeData,
  } from "./workflow/types";

  interface Props {
    projects: ProjectSummary[];
    selectedWorkflowId?: string | null;
    selectedWorkflowRunId?: string | null;
    onSelectWorkflow?: (workflowId: string | null, replace?: boolean) => void;
    onSelectWorkflowRun?: (workflowRunId: string | null, replace?: boolean) => void;
    onOpenRuns?: (runId?: string | null) => void;
    onOpenPlan: (projectId: string) => void;
    onWorkflowsChanged: () => void;
  }

  let {
    projects,
    selectedWorkflowId = null,
    selectedWorkflowRunId = null,
    onSelectWorkflow,
    onSelectWorkflowRun,
    onOpenRuns,
    onOpenPlan,
    onWorkflowsChanged,
  }: Props = $props();

  const PROJECT_STATUSES: ProjectStatusValue[] = [
    "planned",
    "started",
    "paused",
    "completed",
    "canceled",
  ];

  const OUTCOMES: RunOutcome[] = [
    "done",
    "approved",
    "changes_requested",
    "failed",
  ];

  const CHECK_PRESETS: { value: BuiltinCheck; label: string }[] = [
    { value: "has_pr", label: "Check PR URL set on Plan" },
    { value: "create_pr", label: "Open GitHub PR from Plan branch" },
    { value: "pr_checks_green", label: "Check GitHub PR CI green" },
    { value: "pr_gate", label: "Composite PR gate (CI, conflicts, reviews)" },
    { value: "merge_pr", label: "Merge GitHub PR (SHA-guarded)" },
  ];

  function checkPresetLabel(kind: BuiltinCheck | null | undefined): string {
    if (!kind) return CHECK_PRESETS[0].label;
    return CHECK_PRESETS.find((p) => p.value === kind)?.label ?? kind;
  }

  const NODE_WIDTH = 212;
  const NODE_HEIGHT = 108;
  const FINISH_NODE_ID = "__workflow_finish__";

  const nodeTypes: NodeTypes = {
    workflowStep: WorkflowStepNode as unknown as NodeTypes[string],
    workflowFinish: WorkflowFinishNode as unknown as NodeTypes[string],
  };

  const edgeTypes: EdgeTypes = {
    workflowEdge: WorkflowEdge as unknown as EdgeTypes[string],
  };

  let stepUidCounter = 0;
  function nextStepUid(): string {
    stepUidCounter += 1;
    return `wf_step_uid_${stepUidCounter}`;
  }

  type InspectorTab = "step" | "edges" | "settings" | "runs";

  interface DraftStep {
    _uid: string;
    id?: string;
    step_key: string;
    name: string;
    step_kind: StepKind;
    check_kind: BuiltinCheck | null;
    sub_workflow_id: string;
    agent_name: string;
    prompt_template: string;
    is_entry: boolean;
    pos_x: number;
    pos_y: number;
  }

  interface DraftEdge {
    id?: string;
    from_step: string;
    to_step: string; // "" means Finish
    on_outcome: RunOutcome;
    set_project_status: ProjectStatusValue | "";
    label: string;
    max_traversals: string; // "" means unlimited
  }

  interface DraftWorkflow {
    id: string | null;
    name: string;
    description: string;
    enabled: boolean;
    project_id: string;
    is_default: boolean;
    max_loops: number;
    budget_usd: string;
    steps: DraftStep[];
    edges: DraftEdge[];
  }

  interface WorkflowRunRollup {
    total: number;
    active: number;
    waiting: number;
    latestStartedAt: number;
    latestStatus: WorkflowRun["status"] | null;
  }

  function editAsNewVersion() {
    const baseName = draft.name.replace(/\s+v\d+$/i, "").trim() || "Workflow";
    const versionMatch = draft.name.match(/\s+v(\d+)$/i);
    const nextVersion = versionMatch ? Number(versionMatch[1]) + 1 : 2;
    draft = {
      ...draft,
      id: null,
      name: `${baseName} v${nextVersion}`,
      steps: draft.steps.map((s) => ({ ...s, _uid: nextStepUid() })),
      edges: draft.edges.map((e) => ({ ...e })),
    };
    editMode = true;
    selectedStepKey = "";
    selectedEdgeIndex = null;
    confirmDelete = false;
    toast(`Drafting "${draft.name}" — active runs stay on the previous version.`);
  }

  function makeNewWorkflow(): DraftWorkflow {
    return {
      id: null,
      name: "Plan Workflow",
      description:
        "Implement, code review, open PR, CI/conflict/review gate, fix PR, and merge.",
      enabled: true,
      project_id: "",
      is_default: false,
      max_loops: 10,
      budget_usd: "",
      steps: [
        {
          _uid: nextStepUid(),
          step_key: "implement",
          name: "Implement",
          step_kind: "agent",
          check_kind: null,
          sub_workflow_id: "",
          agent_name: "build",
          prompt_template:
            "Implement Plan {{project.name}} ({{project.id}}) on branch {{project.branch}} (base {{project.default_branch}}).\n\n{{slice.prompt}}\n\n### Specification (v{{project.spec_version}})\n{{project.spec}}",
          is_entry: true,
          pos_x: 40,
          pos_y: 120,
        },
        {
          _uid: nextStepUid(),
          step_key: "code_review",
          name: "Code Review",
          step_kind: "agent",
          check_kind: null,
          sub_workflow_id: "",
          agent_name: "code_review",
          prompt_template:
            "Review branch {{project.branch}} against origin/{{project.default_branch}} for Plan {{project.name}} ({{project.id}}).\n\n{{project.spec}}\n\nReport approved or changes_requested.",
          is_entry: false,
          pos_x: 310,
          pos_y: 120,
        },
        {
          _uid: nextStepUid(),
          step_key: "create_pr",
          name: "Create PR",
          step_kind: "check",
          check_kind: "create_pr",
          sub_workflow_id: "",
          agent_name: "",
          prompt_template: "",
          is_entry: false,
          pos_x: 580,
          pos_y: 120,
        },
        {
          _uid: nextStepUid(),
          step_key: "ci_and_pr_gate",
          name: "CI & PR Gate",
          step_kind: "check",
          check_kind: "pr_gate",
          sub_workflow_id: "",
          agent_name: "",
          prompt_template: "",
          is_entry: false,
          pos_x: 850,
          pos_y: 120,
        },
        {
          _uid: nextStepUid(),
          step_key: "fix_pr",
          name: "Fix PR",
          step_kind: "agent",
          check_kind: null,
          sub_workflow_id: "",
          agent_name: "build",
          prompt_template:
            "Remediate PR {{project.pr_url}} on branch {{project.branch}} (base {{project.default_branch}}). Rebase if conflicted, fix CI failures or review comments, and run tests.",
          is_entry: false,
          pos_x: 850,
          pos_y: 300,
        },
        {
          _uid: nextStepUid(),
          step_key: "merge",
          name: "Merge PR",
          step_kind: "check",
          check_kind: "merge_pr",
          sub_workflow_id: "",
          agent_name: "",
          prompt_template: "",
          is_entry: false,
          pos_x: 1120,
          pos_y: 120,
        },
      ],
      edges: [
        {
          from_step: "implement",
          to_step: "code_review",
          on_outcome: "done",
          set_project_status: "",
          label: "done",
          max_traversals: "",
        },
        {
          from_step: "code_review",
          to_step: "implement",
          on_outcome: "changes_requested",
          set_project_status: "",
          label: "changes_requested",
          max_traversals: "3",
        },
        {
          from_step: "code_review",
          to_step: "create_pr",
          on_outcome: "approved",
          set_project_status: "",
          label: "approved",
          max_traversals: "",
        },
        {
          from_step: "create_pr",
          to_step: "ci_and_pr_gate",
          on_outcome: "done",
          set_project_status: "",
          label: "done",
          max_traversals: "",
        },
        {
          from_step: "ci_and_pr_gate",
          to_step: "fix_pr",
          on_outcome: "changes_requested",
          set_project_status: "",
          label: "changes_requested",
          max_traversals: "5",
        },
        {
          from_step: "fix_pr",
          to_step: "ci_and_pr_gate",
          on_outcome: "done",
          set_project_status: "",
          label: "done",
          max_traversals: "",
        },
        {
          from_step: "ci_and_pr_gate",
          to_step: "merge",
          on_outcome: "approved",
          set_project_status: "",
          label: "approved",
          max_traversals: "",
        },
        {
          from_step: "merge",
          to_step: "ci_and_pr_gate",
          on_outcome: "changes_requested",
          set_project_status: "",
          label: "retry",
          max_traversals: "3",
        },
        {
          from_step: "merge",
          to_step: "",
          on_outcome: "done",
          set_project_status: "completed",
          label: "merged",
          max_traversals: "",
        },
      ],
    };
  }

  function detailToDraft(
    detail: WorkflowDetail,
    previousSteps?: DraftStep[],
  ): DraftWorkflow {
    const prevUidByKey = new Map<string, string>();
    if (previousSteps) {
      for (const ps of previousSteps) {
        if (ps.step_key && !prevUidByKey.has(ps.step_key)) {
          prevUidByKey.set(ps.step_key, ps._uid);
        }
      }
    }
    return {
      id: detail.workflow.id,
      name: detail.workflow.name,
      description: detail.workflow.description,
      enabled: detail.workflow.enabled,
      project_id: detail.workflow.project_id ?? "",
      is_default: Boolean(detail.workflow.is_default),
      max_loops: detail.workflow.max_loops,
      budget_usd:
        detail.workflow.budget_usd !== null &&
        detail.workflow.budget_usd !== undefined
          ? String(detail.workflow.budget_usd)
          : "",
      steps: detail.steps.map((s) => ({
        _uid: prevUidByKey.get(s.step_key) ?? s.id ?? nextStepUid(),
        id: s.id,
        step_key: s.step_key,
        name: s.name,
        step_kind: s.step_kind,
        check_kind: s.check_kind ?? null,
        sub_workflow_id: s.sub_workflow_id ?? "",
        agent_name: s.agent_name,
        prompt_template: s.prompt_template,
        is_entry: s.is_entry,
        pos_x: Math.round(s.pos_x),
        pos_y: Math.round(s.pos_y),
      })),
      edges: detail.edges.map((e) => ({
        id: e.id,
        from_step: e.from_step,
        to_step: e.to_step ?? "",
        on_outcome: e.on_outcome,
        set_project_status: e.set_project_status ?? "",
        label: e.label,
        max_traversals:
          e.max_traversals !== null && e.max_traversals !== undefined
            ? String(e.max_traversals)
            : "",
      })),
    };
  }

  function parseMaxTraversals(raw: string): number | null {
    const trimmed = raw.trim();
    if (!trimmed) return null;
    const n = Number(trimmed);
    if (!Number.isFinite(n) || n < 1) return null;
    return Math.floor(n);
  }

  function draftSnapshot(d: DraftWorkflow): string {
    return JSON.stringify({
      id: d.id,
      name: d.name,
      description: d.description,
      enabled: d.enabled,
      project_id: d.project_id,
      is_default: d.is_default,
      max_loops: Number(d.max_loops) || 0,
      budget_usd: d.budget_usd.trim(),
      steps: d.steps.map((s) => ({
        step_key: s.step_key,
        name: s.name,
        step_kind: s.step_kind,
        check_kind: s.step_kind === "check" ? (s.check_kind ?? "has_pr") : null,
        sub_workflow_id: s.step_kind === "sub_workflow" ? s.sub_workflow_id : "",
        agent_name: s.agent_name,
        prompt_template: s.prompt_template,
        is_entry: s.is_entry,
        pos_x: Math.round(s.pos_x),
        pos_y: Math.round(s.pos_y),
      })),
      edges: d.edges.map((e) => ({
        from_step: e.from_step,
        to_step: e.to_step,
        on_outcome: e.on_outcome,
        set_project_status: e.set_project_status,
        label: e.label,
        max_traversals: e.max_traversals.trim(),
      })),
    });
  }

  // Server state
  let workflows = $state<WorkflowDetail[]>([]);
  let workflowRuns = $state<WorkflowRun[]>([]);
  let editMode = $state(false);
  let wfRunDetail = $state<WorkflowRunDetail | null>(null);
  let fetchedRunWorkflow = $state<WorkflowDetail | null>(null);
  let planComments = $state<Record<number, Comment>>({});

  // Editor & layout state
  const initialDraft = makeNewWorkflow();
  let draft = $state<DraftWorkflow>(initialDraft);
  let lastSavedSnapshot = $state<string>(draftSnapshot(initialDraft));
  let selectedStepKey = $state<string>("implement");
  let workflowSearch = $state("");
  let inspectorTab = $state<InspectorTab>("step");
  let inspectorOpen = $state(true);
  let startProjectId = $state("");
  let signalComment = $state("");
  let confirmDelete = $state(false);
  let confirmSwitchWorkflow = $state(false);

  // Add Edge form state
  let newEdgeFrom = $state("implement");
  let newEdgeTo = $state("");
  let newEdgeOutcome = $state<RunOutcome>("done");
  let newEdgeSetProjectStatus = $state<ProjectStatusValue | "">("");
  let newEdgeLabel = $state("");
  let newEdgeMax = $state("");

  // UI feedback
  let loading = $state(false);
  let saving = $state(false);
  let signaling = $state(false);

  // Flow canvas state & theme sync
  function detectColorMode(): "light" | "dark" {
    if (typeof document !== "undefined") {
      const attr = document.documentElement.dataset.theme;
      if (attr === "dark" || attr === "light") return attr;
    }
    if (
      typeof window !== "undefined" &&
      window.matchMedia?.("(prefers-color-scheme: dark)").matches
    ) {
      return "dark";
    }
    return "light";
  }

  let colorMode = $state<"light" | "dark">(detectColorMode());
  let selectedEdgeIndex = $state<number | null>(null);
  let finishPosOverride = $state<{ x: number; y: number } | null>(null);
  let canvasSessionKey = $state(0);
  let flowNodes = $state.raw<Node[]>([]);
  let flowEdges = $state.raw<Edge[]>([]);

  $effect(() => {
    if (typeof document === "undefined") return;
    const syncTheme = () => {
      colorMode = detectColorMode();
    };
    syncTheme();
    const observer = new MutationObserver(syncTheme);
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme"],
    });
    const mql = window.matchMedia?.("(prefers-color-scheme: dark)");
    mql?.addEventListener?.("change", syncTheme);
    return () => {
      observer.disconnect();
      mql?.removeEventListener?.("change", syncTheme);
    };
  });

  function resolveCssColor(varName: string, fallback: string): string {
    if (typeof document === "undefined") return fallback;
    const value = getComputedStyle(document.documentElement)
      .getPropertyValue(varName)
      .trim();
    return value || fallback;
  }

  const markerColors = $derived.by(() => {
    const isDark = colorMode === "dark";
    return {
      default: resolveCssColor("--edge-default", isDark ? "#8a92a4" : "#979ba6"),
      active: resolveCssColor("--edge-active", isDark ? "#3b82f6" : "#1c50b8"),
      handoff: resolveCssColor("--edge-handoff", isDark ? "#eab308" : "#c46a0c"),
      failed: resolveCssColor("--danger-text", isDark ? "#f4716c" : "#b8221e"),
    };
  });

  // Imperative refs for context menu & edge pill focus
  let stepNameInput = $state<HTMLInputElement | undefined>(undefined);
  let newEdgeToSelect = $state<HTMLSelectElement | undefined>(undefined);
  let edgeMaxInputs: Record<number, HTMLInputElement | undefined> = {};

  const activeProjects = $derived(projects.filter((p) => !p.archived_at));

  function isActiveWorkflowRunStatus(status: WorkflowRun["status"]): boolean {
    return (
      status === "running" ||
      status === "waiting" ||
      status === "paused_max_loops" ||
      status === "paused_budget"
    );
  }

  const activeRunProjectIds = $derived.by(() => {
    const ids = new Set<string>();
    for (const r of workflowRuns) {
      if (isActiveWorkflowRunStatus(r.status) && !r.parent_workflow_run_id) {
        ids.add(r.project_id);
      }
    }
    return ids;
  });

  function projectStartBlockReason(project: ProjectSummary): string | null {
    if (project.status === "completed" || project.status === "canceled") {
      return project.status;
    }
    if (activeRunProjectIds.has(project.id)) {
      return "active run";
    }
    return null;
  }

  const startableProjects = $derived(
    activeProjects.filter((p) => projectStartBlockReason(p) === null),
  );

  const selectedStartProject = $derived(
    activeProjects.find((p) => p.id === startProjectId) ?? null,
  );

  const selectedStartBlockReason = $derived(
    selectedStartProject ? projectStartBlockReason(selectedStartProject) : null,
  );

  const selectedStepIndex = $derived(
    draft.steps.findIndex((s) => s.step_key === selectedStepKey),
  );

  const selectedStep = $derived(
    selectedStepIndex >= 0 ? draft.steps[selectedStepIndex] : draft.steps[0] ?? null,
  );

  function projectName(id: string | null | undefined): string {
    if (!id) return "Any project";
    return projects.find((p) => p.id === id)?.name ?? id;
  }

  const filteredWorkflows = $derived.by(() => {
    const q = workflowSearch.trim().toLowerCase();
    if (!q) return workflows;
    return workflows.filter((wf) => {
      const proj = wf.workflow.project_id
        ? projectName(wf.workflow.project_id).toLowerCase()
        : "";
      return (
        wf.workflow.name.toLowerCase().includes(q) ||
        wf.workflow.description.toLowerCase().includes(q) ||
        (wf.workflow.is_default ? "default" : "").includes(q) ||
        proj.includes(q)
      );
    });
  });

  const workflowRunStats = $derived.by(() => {
    const map = new Map<string, WorkflowRunRollup>();
    for (const r of workflowRuns) {
      let entry = map.get(r.workflow_id);
      if (!entry) {
        entry = {
          total: 0,
          active: 0,
          waiting: 0,
          latestStartedAt: -1,
          latestStatus: null,
        };
        map.set(r.workflow_id, entry);
      }
      entry.total += 1;
      if (r.status === "waiting") {
        entry.waiting += 1;
        entry.active += 1;
      } else if (
        r.status === "running" ||
        r.status === "paused_max_loops" ||
        r.status === "paused_budget"
      ) {
        entry.active += 1;
      }
      if (r.started_at >= entry.latestStartedAt) {
        entry.latestStartedAt = r.started_at;
        entry.latestStatus = r.status;
      }
    }
    return map;
  });

  const activeWorkflowRunsForDraft = $derived(
    draft.id
      ? workflowRuns.filter(
          (r) =>
            r.workflow_id === draft.id && isActiveWorkflowRunStatus(r.status),
        )
      : [],
  );

  const totalActiveWorkflowRuns = $derived(
    workflowRuns.filter((r) => isActiveWorkflowRunStatus(r.status)).length,
  );

  const selectedStepOutgoingEdges = $derived.by(() => {
    if (!selectedStep) return [];
    return draft.edges
      .map((edge, index) => ({ edge, index }))
      .filter((entry) => entry.edge.from_step === selectedStep.step_key);
  });

  function planLabel(projectId: string): string {
    return projects.find((p) => p.id === projectId)?.name ?? "";
  }

  const dirty = $derived(draftSnapshot(draft) !== lastSavedSnapshot);

  const inspectedWorkflowDetail = $derived.by((): WorkflowDetail | null => {
    if (!wfRunDetail) return null;
    const targetId = wfRunDetail.workflow_run.workflow_id;
    return (
      workflows.find((w) => w.workflow.id === targetId) ??
      (fetchedRunWorkflow?.workflow.id === targetId ? fetchedRunWorkflow : null)
    );
  });

  // When the user has unsaved edits to another workflow, keep their draft intact
  // and render the inspected run's workflow as a read-only preview on the canvas.
  const showingReadOnlyRunPreview = $derived(
    Boolean(
      dirty &&
        wfRunDetail &&
        wfRunDetail.workflow_run.workflow_id !== draft.id &&
        inspectedWorkflowDetail,
    ),
  );

  const activeRunsForDraft = $derived(
    draft.id
      ? workflowRuns.filter(
          (r) =>
            r.workflow_id === draft.id &&
            (r.status === "running" ||
              r.status === "waiting" ||
              r.status.startsWith("paused")),
        ).length
      : 0,
  );

  const isReadOnlyCanvas = $derived(
    showingReadOnlyRunPreview || (draft.id !== null && !editMode),
  );

  const previewDraft = $derived.by((): DraftWorkflow | null => {
    if (!showingReadOnlyRunPreview || !inspectedWorkflowDetail) return null;
    return detailToDraft(inspectedWorkflowDetail);
  });

  const canvasDraft = $derived(previewDraft ?? draft);

  const activeRunForCanvas = $derived(
    wfRunDetail &&
      (showingReadOnlyRunPreview ||
        (draft.id && wfRunDetail.workflow_run.workflow_id === draft.id))
      ? wfRunDetail
      : null,
  );

  const hasAnyTraversedEdge = $derived(
    activeRunForCanvas !== null &&
      activeRunForCanvas.steps_runs.some((r) => r.via_edge_id !== null),
  );

  const canvasViewKey = $derived(
    showingReadOnlyRunPreview
      ? `preview:${canvasDraft.id ?? "run"}`
      : `edit:${canvasSessionKey}`,
  );

  function stepByKey(key: string): DraftStep | undefined {
    return draft.steps.find((s) => s.step_key === key);
  }

  function stepByUid(uid: string): DraftStep | undefined {
    return draft.steps.find((s) => s._uid === uid);
  }

  function stepRunsFor(stepKey: string): Run[] {
    if (!activeRunForCanvas) return [];
    return activeRunForCanvas.steps_runs.filter((r) => r.step_key === stepKey);
  }

  function stepVisualState(stepKey: string): {
    className: string;
    badge: string;
    badgeClass: string;
  } | null {
    if (!activeRunForCanvas) return null;
    const wfRun = activeRunForCanvas.workflow_run;
    const runs = stepRunsFor(stepKey);
    const latest = runs.length > 0 ? runs[runs.length - 1] : null;
    const isCurrent = wfRun.current_step === stepKey;

    if (isCurrent && wfRun.status === "waiting") {
      return {
        className: "waiting-run-step",
        badge: "WAITING",
        badgeClass: "waiting",
      };
    }
    if (
      isCurrent &&
      (wfRun.status === "paused_max_loops" || wfRun.status === "paused_budget")
    ) {
      return {
        className: "revising-run-step",
        badge: "REVISING",
        badgeClass: "warn",
      };
    }
    if (isCurrent && wfRun.status === "running") {
      if (latest && latest.attempt > 1) {
        return {
          className: "revising-run-step",
          badge: "REVISING",
          badgeClass: "warn",
        };
      }
      return {
        className: "active-run-step",
        badge: "ACTIVE",
        badgeClass: "running",
      };
    }
    if (latest) {
      if (latest.outcome === "changes_requested") {
        return {
          className: "revising-run-step",
          badge: "REVISING",
          badgeClass: "warn",
        };
      }
      if (latest.status === "completed") {
        return {
          className: "completed-run-step done-run-step",
          badge: "DONE",
          badgeClass: "done",
        };
      }
    }
    return null;
  }

  function stepMetrics(stepKey: string): {
    tokens: number;
    cost: number;
    attempts: number;
  } {
    const runs = stepRunsFor(stepKey);
    let tokens = 0;
    let cost = 0;
    for (const r of runs) {
      tokens += (r.input_tokens || 0) + (r.output_tokens || 0);
      cost += r.cost_usd || 0;
    }
    return { tokens, cost, attempts: runs.length };
  }

  function edgeUsedCount(edge: DraftEdge): number {
    if (!edge.id || !activeRunForCanvas) return 0;
    let count = 0;
    for (const r of activeRunForCanvas.steps_runs) {
      if (r.via_edge_id === edge.id) count += 1;
    }
    return count;
  }

  function handleStepDoubleClick(stepKey: string): void {
    if (!isReadOnlyCanvas) {
      void focusStepNameInput(stepKey);
    }
  }

  function handleEdgePillClick(edgeIndex: number): void {
    selectedEdgeIndex = edgeIndex;
    if (!isReadOnlyCanvas) {
      void focusEdgeMaxInput(edgeIndex);
    } else {
      openInspector("edges");
    }
  }

  let lastFlowViewKey = "";

  $effect.pre(() => {
    const viewKey = canvasViewKey;
    const readOnly = isReadOnlyCanvas;
    const activeRun = activeRunForCanvas;
    const anyTraversed = hasAnyTraversedEdge;
    const colors = markerColors;
    const selStepKey = selectedStepKey;
    const selEdgeIdx = selectedEdgeIndex;
    const finishOverride = readOnly ? null : finishPosOverride;

    const prevNodes =
      viewKey === lastFlowViewKey ? untrack(() => flowNodes) : [];
    lastFlowViewKey = viewKey;
    const prevById = new Map<string, Node>();
    for (const pn of prevNodes) {
      prevById.set(pn.id, pn);
    }

    const firstStepByKey = new Map<string, DraftStep>();
    for (const step of canvasDraft.steps) {
      if (step.step_key && !firstStepByKey.has(step.step_key)) {
        firstStepByKey.set(step.step_key, step);
      }
    }

    const terminalSources: DraftStep[] = [];
    let anyFinishTraversed = false;
    for (const edge of canvasDraft.edges) {
      if (!edge.to_step) {
        const src = firstStepByKey.get(edge.from_step);
        if (src) {
          terminalSources.push(src);
          if (activeRun && edgeUsedCount(edge) > 0) {
            anyFinishTraversed = true;
          }
        }
      }
    }

    const showFinishNode =
      terminalSources.length > 0 || (!readOnly && canvasDraft.steps.length > 0);

    let finishPos = { x: 640, y: 157 };
    if (finishOverride) {
      finishPos = finishOverride;
    } else if (canvasDraft.steps.length > 0) {
      const maxStepX = canvasDraft.steps.reduce(
        (acc, s) => Math.max(acc, s.pos_x),
        60,
      );
      const refSteps =
        terminalSources.length > 0 ? terminalSources : canvasDraft.steps;
      const avgY =
        refSteps.reduce((acc, s) => acc + s.pos_y, 0) / refSteps.length;
      finishPos = {
        x: Math.round(maxStepX + NODE_WIDTH + 116),
        y: Math.round(avgY + (NODE_HEIGHT - 34) / 2),
      };
    }

    const nextNodes: Node[] = canvasDraft.steps.map((step) => {
      const prev = prevById.get(step._uid);
      const isSelected = !readOnly && selStepKey === step.step_key;
      const runState = stepVisualState(step.step_key);
      const metrics = stepMetrics(step.step_key);
      const data: WorkflowStepNodeData = {
        stepKey: step.step_key,
        name: step.name,
        stepKind: step.step_kind,
        checkLabel: checkPresetLabel(step.check_kind),
        subWorkflowLabel: step.sub_workflow_id
          ? workflowName(step.sub_workflow_id)
          : "Select target workflow",
        agentName: step.agent_name,
        isEntry: step.is_entry,
        isSelected,
        readOnly,
        runState,
        metrics,
        onDoubleClick: handleStepDoubleClick,
      };

      return {
        id: step._uid,
        type: "workflowStep",
        position: prev?.dragging
          ? prev.position
          : { x: step.pos_x, y: step.pos_y },
        data,
        selected: isSelected,
        draggable: !readOnly,
        connectable: !readOnly,
        selectable: true,
        deletable: false,
        initialWidth: NODE_WIDTH,
        initialHeight: NODE_HEIGHT,
        measured: prev?.measured,
        dragging: prev?.dragging,
        ariaLabel: step.name || step.step_key || "Workflow step",
      };
    });

    if (showFinishNode) {
      const prevFinish = prevById.get(FINISH_NODE_ID);
      const finishCompleted =
        activeRun?.workflow_run.status === "completed" || anyFinishTraversed;
      const finishData: WorkflowFinishNodeData = {
        completed: finishCompleted,
        dimmed: anyTraversed && !finishCompleted,
        readOnly,
      };
      nextNodes.push({
        id: FINISH_NODE_ID,
        type: "workflowFinish",
        position: prevFinish?.dragging ? prevFinish.position : finishPos,
        data: finishData,
        selected: false,
        draggable: !readOnly,
        connectable: !readOnly,
        selectable: false,
        deletable: false,
        initialWidth: 94,
        initialHeight: 34,
        measured: prevFinish?.measured,
        dragging: prevFinish?.dragging,
        ariaLabel: "Finish",
      });
    }

    interface ResolvedEdgeEntry {
      index: number;
      edge: DraftEdge;
      from: DraftStep;
      to: DraftStep | null;
      targetId: string;
      isLoopBack: boolean;
      span: number;
    }

    const resolvedEntries: ResolvedEdgeEntry[] = [];
    const forwardPairCounts = new Map<string, number>();

    for (let index = 0; index < canvasDraft.edges.length; index++) {
      const edge = canvasDraft.edges[index];
      const from = firstStepByKey.get(edge.from_step);
      if (!from) continue;

      let to: DraftStep | null = null;
      let targetId = FINISH_NODE_ID;
      if (edge.to_step) {
        to = firstStepByKey.get(edge.to_step) ?? null;
        if (!to) continue;
        targetId = to._uid;
      } else if (!showFinishNode) {
        continue;
      }

      const isLoopBack =
        to !== null &&
        (from._uid === to._uid ||
          to.pos_x <= from.pos_x ||
          edge.on_outcome === "changes_requested");

      if (!isLoopBack) {
        const pairKey = `${from._uid}->${targetId}`;
        forwardPairCounts.set(pairKey, (forwardPairCounts.get(pairKey) ?? 0) + 1);
      }

      resolvedEntries.push({
        index,
        edge,
        from,
        to,
        targetId,
        isLoopBack,
        span: to ? Math.abs(from.pos_x - to.pos_x) : 0,
      });
    }

    // Sort loop-back edges by horizontal span so shorter inner loops sit above wider outer loops
    const loopLaneByIndex = new Map<number, number>();
    const loopEntries = resolvedEntries
      .filter((entry) => entry.isLoopBack)
      .sort((a, b) => a.span - b.span || a.index - b.index);
    loopEntries.forEach((entry, lane) => {
      loopLaneByIndex.set(entry.index, lane);
    });

    const forwardPairSeen = new Map<string, number>();
    const nextEdges: Edge[] = [];

    for (const entry of resolvedEntries) {
      const { index, edge, from, targetId, isLoopBack } = entry;
      const usedCount = edgeUsedCount(edge);
      const maxCount = parseMaxTraversals(edge.max_traversals);
      const traversed = activeRun !== null && usedCount > 0;
      const exhausted =
        maxCount !== null && activeRun !== null && usedCount >= maxCount;
      const limitLabel =
        maxCount !== null
          ? activeRun
            ? `${usedCount}/${maxCount}`
            : `max ${maxCount}`
          : traversed
            ? `×${usedCount}`
            : null;

      let colorClass: EdgeColorClass = "default";
      let markerColor = colors.default;
      if (isLoopBack) {
        if (edge.on_outcome === "failed") {
          colorClass = "failed";
          markerColor = colors.failed;
        } else {
          colorClass = "changes_requested";
          markerColor = colors.handoff;
        }
      } else if (edge.on_outcome === "changes_requested") {
        colorClass = "changes_requested";
        markerColor = colors.handoff;
      } else if (edge.on_outcome === "failed") {
        colorClass = "failed";
        markerColor = colors.failed;
      } else if (edge.on_outcome === "approved" || edge.on_outcome === "done") {
        colorClass = edge.on_outcome;
        markerColor = colors.active;
      } else if (traversed) {
        colorClass = "active";
        markerColor = colors.active;
      }

      const isHandoffStyle =
        isLoopBack || edge.on_outcome === "changes_requested";
      let limitClass: EdgeLimitClass = "";
      if (exhausted) {
        limitClass = "exhausted";
      } else if (traversed) {
        limitClass = isHandoffStyle ? "handoff" : "active";
      } else if (activeRun && maxCount !== null) {
        limitClass = "idle";
      }

      let parallelOffset = 0;
      if (!isLoopBack) {
        const pairKey = `${from._uid}->${targetId}`;
        const total = forwardPairCounts.get(pairKey) ?? 1;
        const seen = forwardPairSeen.get(pairKey) ?? 0;
        forwardPairSeen.set(pairKey, seen + 1);
        if (total > 1) {
          parallelOffset = (seen - (total - 1) / 2) * 32;
        }
      }

      const isSelected = !readOnly && selEdgeIdx === index;
      const edgeData: WorkflowEdgeData = {
        edgeIndex: index,
        primaryText: edge.label || edge.on_outcome,
        onOutcome: edge.on_outcome,
        setProjectStatus: edge.set_project_status,
        colorClass,
        isLoopBack,
        loopLane: loopLaneByIndex.get(index) ?? 0,
        parallelOffset,
        limitLabel,
        limitClass,
        traversed,
        dimmed: anyTraversed && !traversed,
        readOnly,
        isSelected,
        onEditEdge: handleEdgePillClick,
      };

      nextEdges.push({
        id: edge.id ? `wf_edge_${index}_${edge.id}` : `wf_edge_${index}`,
        type: "workflowEdge",
        source: from._uid,
        target: targetId,
        sourceHandle: isLoopBack ? "bottom-source" : "right-source",
        targetHandle: isLoopBack ? "bottom-target" : "left-target",
        data: edgeData,
        selected: isSelected,
        selectable: !readOnly,
        deletable: false,
        zIndex: isSelected ? 20 : traversed ? 12 : isLoopBack ? 6 : 2,
        markerEnd: {
          type: MarkerType.ArrowClosed,
          width: 16,
          height: 16,
          color: markerColor,
        },
        ariaLabel: `Edge ${from.step_key} to ${edge.to_step || "Finish"} on ${edge.on_outcome}`,
      });
    }

    flowNodes = nextNodes;
    flowEdges = nextEdges;
  });

  function findWorkflowDetail(id: string): WorkflowDetail | undefined {
    return (
      workflows.find((w) => w.workflow.id === id) ??
      (fetchedRunWorkflow?.workflow.id === id ? fetchedRunWorkflow : undefined)
    );
  }

  function workflowName(id: string): string {
    return findWorkflowDetail(id)?.workflow.name ?? id;
  }

  function workflowMaxLoops(id: string): number {
    return findWorkflowDetail(id)?.workflow.max_loops ?? 3;
  }

  function shortRunId(id: string): string {
    return id.length > 10 ? id.slice(0, 10) : id;
  }

  const subWorkflowChoices = $derived(
    workflows.filter((w) => w.workflow.id !== draft.id),
  );

  function edgeLabelForId(edgeId: string | null): string {
    if (!edgeId) return "";
    const found =
      canvasDraft.edges.find((e) => e.id === edgeId) ??
      draft.edges.find((e) => e.id === edgeId);
    if (!found) return edgeId;
    return `${found.from_step}→${found.to_step || "Finish"} (${found.on_outcome})`;
  }

  function openInspector(tab: InspectorTab): void {
    inspectorTab = tab;
    inspectorOpen = true;
  }

  function applyDraft(
    next: DraftWorkflow,
    options?: { preserveViewport?: boolean },
  ): void {
    draft = next;
    lastSavedSnapshot = draftSnapshot(next);
    confirmSwitchWorkflow = false;
    selectedEdgeIndex = null;
    if (!options?.preserveViewport) {
      finishPosOverride = null;
      canvasSessionKey += 1;
    }
    selectedStepKey = next.steps.some((s) => s.step_key === selectedStepKey)
      ? selectedStepKey
      : (next.steps[0]?.step_key ?? "");
    syncEdgeDefaults();
  }

  function syncEdgeDefaults(): void {
    const keys = new Set(draft.steps.map((s) => s.step_key));
    if (!keys.has(newEdgeFrom) && draft.steps.length > 0) {
      newEdgeFrom = draft.steps[0].step_key;
    }
    if (newEdgeTo && !keys.has(newEdgeTo)) {
      newEdgeTo = "";
    }
    if (!keys.has(selectedStepKey) && draft.steps.length > 0) {
      selectedStepKey = draft.steps[0].step_key;
    }
  }

  function selectWorkflow(id: string): void {
    confirmDelete = false;
    if (id === "__new__") {
      applyDraft(makeNewWorkflow());
      lastSyncedWfId = null;
      onSelectWorkflow?.(null);
      return;
    }
    const found = findWorkflowDetail(id);
    if (found) {
      editMode = false;
      applyDraft(detailToDraft(found));
      lastSyncedWfId = found.workflow.id;
      onSelectWorkflow?.(found.workflow.id);
    }
  }

  function startNewWorkflow(): void {
    confirmDelete = false;
    applyDraft(makeNewWorkflow());
    selectedStepKey = "implement";
    newEdgeFrom = "implement";
    newEdgeTo = "";
    if (inspectorTab === "runs") {
      inspectorTab = "step";
    }
    lastSyncedWfId = null;
    onSelectWorkflow?.(null);
  }

  function revertDraft(): void {
    confirmDelete = false;
    if (draft.id) {
      const saved = findWorkflowDetail(draft.id);
      if (saved) {
        applyDraft(detailToDraft(saved));
        return;
      }
    }
    applyDraft(makeNewWorkflow());
  }

  function resetInspectedRunState(): void {
    wfRunDetail = null;
    fetchedRunWorkflow = null;
    planComments = {};
    signalComment = "";
    confirmSwitchWorkflow = false;
    if (inspectorTab === "runs") {
      inspectorTab = "step";
    }
  }

  function clearInspectedRun(): void {
    resetInspectedRunState();
    lastSyncedRunId = null;
    onSelectWorkflowRun?.(null);
  }

  async function copyRunLink(runId: string): Promise<void> {
    const url = routeUrl({
      tab: "workflows",
      projectId: null,
      workflowId: null,
      workflowRunId: runId,
    });
    try {
      await navigator.clipboard.writeText(url);
      toast(`Copied link: ${url}`);
    } catch {
      toastError("Could not copy link to clipboard.");
    }
  }

  function switchEditorToRunWorkflow(): void {
    if (!inspectedWorkflowDetail) return;
    if (!workflows.some((w) => w.workflow.id === inspectedWorkflowDetail.workflow.id)) {
      workflows = [...workflows, inspectedWorkflowDetail];
    }
    editMode = false;
    applyDraft(detailToDraft(inspectedWorkflowDetail));
    lastSyncedWfId = inspectedWorkflowDetail.workflow.id;
    confirmDelete = false;
    confirmSwitchWorkflow = false;
    toast(`Loaded workflow "${inspectedWorkflowDetail.workflow.name}".`);
  }

  async function ensureWorkflowDetail(workflowId: string): Promise<WorkflowDetail | null> {
    const existing = findWorkflowDetail(workflowId);
    if (existing) return existing;
    try {
      const fetched = await api<WorkflowDetail>("GET", `/workflows/${workflowId}`);
      fetchedRunWorkflow = fetched;
      if (!workflows.some((w) => w.workflow.id === fetched.workflow.id)) {
        workflows = [...workflows, fetched];
      }
      return fetched;
    } catch {
      return null;
    }
  }

  async function loadAll(preferredWfId?: string | null): Promise<void> {
    loading = true;
    try {
      const [wfList, runList] = await Promise.all([
        api<WorkflowDetail[]>("GET", "/workflows"),
        api<WorkflowRun[]>("GET", "/workflow-runs"),
      ]);
      workflows = wfList;
      workflowRuns = runList;

      const targetId =
        preferredWfId !== undefined ? preferredWfId : draft.id;
      if (targetId) {
        const match = wfList.find((w) => w.workflow.id === targetId);
        if (match) {
          applyDraft(detailToDraft(match));
        }
      } else if (wfList.length > 0 && draft.id === null && preferredWfId === undefined) {
        applyDraft(detailToDraft(wfList[0]));
        lastSyncedWfId = wfList[0].workflow.id;
        onSelectWorkflow?.(wfList[0].workflow.id, true);
      }
      if (!startProjectId && startableProjects.length > 0) {
        startProjectId = startableProjects[0].id;
      }
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      loading = false;
    }
  }

  async function loadWorkflowRuns(): Promise<void> {
    try {
      workflowRuns = await api<WorkflowRun[]>("GET", "/workflow-runs");
      if (wfRunDetail) {
        const stillExists = workflowRuns.some(
          (r) => r.id === wfRunDetail?.workflow_run.id,
        );
        if (stillExists) {
          await loadWorkflowRun(wfRunDetail.workflow_run.id);
        }
      }
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  async function loadWorkflowRun(runId: string): Promise<void> {
    confirmSwitchWorkflow = false;
    try {
      const detail = await api<WorkflowRunDetail>(
        "GET",
        `/workflow-runs/${runId}`,
      );
      wfRunDetail = detail;

      const wfDetail = await ensureWorkflowDetail(detail.workflow_run.workflow_id);
      if (wfDetail) {
        fetchedRunWorkflow = wfDetail;
        if (!dirty && draft.id !== wfDetail.workflow.id) {
          applyDraft(detailToDraft(wfDetail));
        }
      }

      const commentMap: Record<number, Comment> = {};
      try {
        const comments = await api<Comment[]>(
          "GET",
          `/projects/${detail.workflow_run.project_id}/comments`,
        );
        for (const c of comments) {
          commentMap[c.id] = c;
        }
      } catch {
        // Comments are supplemental; keep run detail visible if unavailable.
      }
      planComments = commentMap;
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  async function selectWorkflowRun(runId: string): Promise<void> {
    lastSyncedRunId = runId;
    onSelectWorkflowRun?.(runId);
    await loadWorkflowRun(runId);
    if (wfRunDetail) {
      inspectorTab = "runs";
    }
  }

  let initialized = false;
  let lastSyncedWfId: string | null = null;
  let lastSyncedRunId: string | null = null;

  $effect(() => {
    const targetWfId = selectedWorkflowId ?? null;
    const targetRunId = selectedWorkflowRunId ?? null;
    if (!initialized) {
      initialized = true;
      lastSyncedWfId = targetWfId;
      lastSyncedRunId = targetRunId;
      void (async () => {
        // When deep-linking to a run, avoid auto-selecting workflows[0] before the run loads.
        await loadAll(targetRunId ? null : targetWfId !== null ? targetWfId : undefined);
        if (targetRunId) {
          await loadWorkflowRun(targetRunId);
          if (wfRunDetail) {
            inspectorTab = "runs";
          } else if (draft.id === null && workflows.length > 0) {
            applyDraft(detailToDraft(workflows[0]));
          }
        } else if (targetWfId && draft.id !== targetWfId) {
          const fetched = await ensureWorkflowDetail(targetWfId);
          if (fetched && lastSyncedWfId === targetWfId) {
            applyDraft(detailToDraft(fetched));
          }
        }
      })();
      return;
    }

    if (targetRunId !== lastSyncedRunId) {
      lastSyncedRunId = targetRunId;
      if (targetRunId) {
        if (wfRunDetail?.workflow_run.id !== targetRunId) {
          void loadWorkflowRun(targetRunId);
        }
      } else if (wfRunDetail !== null) {
        resetInspectedRunState();
      }
    }

    if (targetWfId !== lastSyncedWfId) {
      lastSyncedWfId = targetWfId;
      if (!targetRunId) {
        if (targetWfId === null) {
          if (draft.id !== null) {
            applyDraft(makeNewWorkflow());
          }
        } else if (draft.id !== targetWfId) {
          const match = findWorkflowDetail(targetWfId);
          if (match) {
            applyDraft(detailToDraft(match));
          } else {
            void ensureWorkflowDetail(targetWfId).then((fetched) => {
              if (fetched && lastSyncedWfId === targetWfId && draft.id !== targetWfId) {
                applyDraft(detailToDraft(fetched));
              }
            });
          }
        }
      }
    }
  });

  // ---------------------------------------------------------------------------
  // Workflow CRUD & run actions
  // ---------------------------------------------------------------------------
  async function saveWorkflow(): Promise<void> {
    const name = draft.name.trim();
    if (!name) {
      toastError("Workflow name is required.");
      return;
    }
    if (draft.steps.length === 0) {
      toastError("Add at least one step before saving.");
      return;
    }

    const keys = new Set<string>();
    for (const s of draft.steps) {
      const k = s.step_key.trim();
      if (!k) {
        toastError("Every step must have a step_key.");
        return;
      }
      if (keys.has(k)) {
        toastError(`Duplicate step_key "${k}".`);
        return;
      }
      keys.add(k);
      if (s.step_kind === "agent" && !s.agent_name.trim()) {
        toastError(`Agent step "${k}" requires an agent name (or switch it to Built-in Check / Wait Gate / Sub-Workflow).`);
        return;
      }
      if (s.step_kind === "sub_workflow" && !s.sub_workflow_id) {
        toastError(`Sub-workflow step "${k}" requires a target workflow.`);
        return;
      }
    }

    const budgetRaw = draft.budget_usd.trim();
    const budgetUsd =
      budgetRaw === "" ? null : Number(budgetRaw);
    if (budgetUsd !== null && (!Number.isFinite(budgetUsd) || budgetUsd < 0)) {
      toastError("Budget USD must be a non-negative number.");
      return;
    }

    const payload = {
      name,
      description: draft.description.trim(),
      enabled: draft.enabled,
      project_id: draft.project_id || null,
      is_default: draft.is_default,
      max_loops: Math.max(1, Math.floor(Number(draft.max_loops) || 1)),
      budget_usd: budgetUsd,
      steps: draft.steps.map((s) => ({
        step_key: s.step_key.trim(),
        name: s.name.trim() || s.step_key.trim(),
        step_kind: s.step_kind,
        check_kind:
          s.step_kind === "check" ? (s.check_kind ?? "has_pr") : null,
        sub_workflow_id:
          s.step_kind === "sub_workflow" ? (s.sub_workflow_id || null) : null,
        agent_name: s.agent_name.trim(),
        prompt_template: s.prompt_template,
        is_entry: s.is_entry,
        pos_x: Math.round(s.pos_x),
        pos_y: Math.round(s.pos_y),
      })),
      edges: draft.edges.map((e) => ({
        from_step: e.from_step,
        to_step: e.to_step || null,
        on_outcome: e.on_outcome,
        set_project_status: e.set_project_status || null,
        label: e.label.trim(),
        max_traversals: parseMaxTraversals(e.max_traversals),
      })),
    };

    saving = true;
    const wasNew = draft.id === null;
    try {
      const saved = draft.id
        ? await api<WorkflowDetail>("PUT", `/workflows/${draft.id}`, payload)
        : await api<WorkflowDetail>("POST", "/workflows", payload);
      applyDraft(detailToDraft(saved, draft.steps), { preserveViewport: true });
      workflows = workflows.some((w) => w.workflow.id === saved.workflow.id)
        ? workflows.map((w) => (w.workflow.id === saved.workflow.id ? saved : w))
        : [...workflows, saved];
      if (wasNew && !wfRunDetail) {
        lastSyncedWfId = saved.workflow.id;
        onSelectWorkflow?.(saved.workflow.id);
      }
      toast(`Saved workflow "${saved.workflow.name}".`);
      onWorkflowsChanged();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      saving = false;
    }
  }

  async function deleteWorkflow(): Promise<void> {
    if (!draft.id) return;
    try {
      const removedId = draft.id;
      const removedName = draft.name;
      await api("DELETE", `/workflows/${removedId}`);
      workflows = workflows.filter((w) => w.workflow.id !== removedId);
      confirmDelete = false;
      if (workflows.length > 0) {
        applyDraft(detailToDraft(workflows[0]));
        lastSyncedWfId = workflows[0].workflow.id;
        onSelectWorkflow?.(workflows[0].workflow.id);
      } else {
        applyDraft(makeNewWorkflow());
        selectedStepKey = "implement";
        lastSyncedWfId = null;
        onSelectWorkflow?.(null);
      }
      if (wfRunDetail?.workflow_run.workflow_id === removedId) {
        resetInspectedRunState();
        lastSyncedRunId = null;
      }
      toast(`Deleted workflow "${removedName}".`);
      onWorkflowsChanged();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  async function startOnProject(): Promise<void> {
    if (!draft.id) {
      toastError("Save this workflow before starting it on a plan.");
      return;
    }
    if (dirty) {
      toastError("Save or revert unsaved changes before starting this workflow.");
      return;
    }
    if (!startProjectId) {
      toastError("Choose a plan to start this workflow on.");
      return;
    }
    if (selectedStartBlockReason) {
      toastError(
        selectedStartBlockReason === "active run"
          ? "Selected plan already has an active workflow run."
          : `Cannot start workflow on a ${selectedStartBlockReason} plan.`,
      );
      return;
    }
    try {
      const result = await api<{ workflow_run: WorkflowRun; run: Run | null }>(
        "POST",
        `/workflows/${draft.id}/start`,
        { project_id: startProjectId },
      );
      workflowRuns = [
        result.workflow_run,
        ...workflowRuns.filter((r) => r.id !== result.workflow_run.id),
      ];
      await selectWorkflowRun(result.workflow_run.id);
      toast(`Started "${draft.name}" on ${startProjectId}.`);
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  async function signalGate(outcome: RunOutcome): Promise<void> {
    if (!wfRunDetail) return;
    signaling = true;
    try {
      const res = await api<{
        workflow_run: WorkflowRun;
        run: Run | null;
        comment: Comment | null;
      }>("POST", `/workflow-runs/${wfRunDetail.workflow_run.id}/signal`, {
        outcome,
        comment: signalComment.trim() || null,
      });
      signalComment = "";
      workflowRuns = workflowRuns.map((r) =>
        r.id === res.workflow_run.id ? res.workflow_run : r,
      );
      await loadWorkflowRun(res.workflow_run.id);
      toast(`Signaled gate with "${outcome}".`);
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      signaling = false;
    }
  }

  async function resumeWorkflowRun(runId: string): Promise<void> {
    try {
      const res = await api<{ workflow_run: WorkflowRun; run: Run | null }>(
        "POST",
        `/workflow-runs/${runId}/resume`,
      );
      workflowRuns = workflowRuns.map((r) =>
        r.id === res.workflow_run.id ? res.workflow_run : r,
      );
      await loadWorkflowRun(res.workflow_run.id);
      toast("Resumed workflow run.");
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  async function cancelWorkflowRun(runId: string): Promise<void> {
    try {
      const updated = await api<WorkflowRun>(
        "POST",
        `/workflow-runs/${runId}/cancel`,
      );
      workflowRuns = workflowRuns.map((r) => (r.id === updated.id ? updated : r));
      await loadWorkflowRun(updated.id);
      toast("Canceled workflow run.");
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  // ---------------------------------------------------------------------------
  // Step & edge editing helpers
  // ---------------------------------------------------------------------------
  function addStep(): void {
    if (isReadOnlyCanvas) return;
    let n = draft.steps.length + 1;
    let key = `step_${n}`;
    const existing = new Set(draft.steps.map((s) => s.step_key));
    while (existing.has(key)) {
      n += 1;
      key = `step_${n}`;
    }
    const maxX = draft.steps.reduce((acc, s) => Math.max(acc, s.pos_x), 40);
    const nextX = maxX + 272;
    draft.steps.push({
      _uid: nextStepUid(),
      step_key: key,
      name: `Step ${n}`,
      step_kind: "agent",
      check_kind: null,
      sub_workflow_id: "",
      agent_name: "builder",
      prompt_template: "Process Plan {{project.id}}: {{project.name}}\n\n{{project.spec}}",
      is_entry: draft.steps.length === 0,
      pos_x: nextX,
      pos_y: 120,
    });
    if (finishPosOverride && finishPosOverride.x < nextX + NODE_WIDTH + 60) {
      finishPosOverride = {
        x: nextX + NODE_WIDTH + 116,
        y: finishPosOverride.y,
      };
    }
    selectedStepKey = key;
    selectedEdgeIndex = null;
    openInspector("step");
  }

  function addCheckStep(): void {
    if (isReadOnlyCanvas) return;
    let n = draft.steps.length + 1;
    let key = `check_${n}`;
    const existing = new Set(draft.steps.map((s) => s.step_key));
    while (existing.has(key)) {
      n += 1;
      key = `check_${n}`;
    }
    const maxX = draft.steps.reduce((acc, s) => Math.max(acc, s.pos_x), 40);
    const nextX = maxX + 272;
    draft.steps.push({
      _uid: nextStepUid(),
      step_key: key,
      name: "Check PR",
      step_kind: "check",
      check_kind: "has_pr",
      sub_workflow_id: "",
      agent_name: "",
      prompt_template: "",
      is_entry: draft.steps.length === 0,
      pos_x: nextX,
      pos_y: 120,
    });
    if (finishPosOverride && finishPosOverride.x < nextX + NODE_WIDTH + 60) {
      finishPosOverride = {
        x: nextX + NODE_WIDTH + 116,
        y: finishPosOverride.y,
      };
    }
    selectedStepKey = key;
    selectedEdgeIndex = null;
    openInspector("step");
  }

  function removeStep(stepKey: string): void {
    if (isReadOnlyCanvas) return;
    if (draft.steps.length <= 1) return;
    const removedWasEntry = stepByKey(stepKey)?.is_entry ?? false;
    draft.steps = draft.steps.filter((s) => s.step_key !== stepKey);
    draft.edges = draft.edges.filter(
      (e) => e.from_step !== stepKey && e.to_step !== stepKey,
    );
    if (removedWasEntry && draft.steps.length > 0) {
      draft.steps[0].is_entry = true;
    }
    syncEdgeDefaults();
  }

  function setEntryStep(stepKey: string): void {
    if (isReadOnlyCanvas) return;
    for (const s of draft.steps) {
      s.is_entry = s.step_key === stepKey;
    }
  }

  function setStepKind(stepKey: string, kind: StepKind): void {
    if (isReadOnlyCanvas) return;
    const step = stepByKey(stepKey);
    if (!step) return;
    step.step_kind = kind;
    if (kind === "check" && !step.check_kind) {
      step.check_kind = "has_pr";
    }
    if (kind === "sub_workflow" && !step.sub_workflow_id) {
      step.sub_workflow_id = subWorkflowChoices[0]?.workflow.id ?? "";
    }
  }

  function renameStepKey(index: number, nextRaw: string): void {
    if (isReadOnlyCanvas) return;
    const step = draft.steps[index];
    if (!step) return;
    const oldKey = step.step_key;
    if (nextRaw === oldKey) return;
    step.step_key = nextRaw;
    for (const edge of draft.edges) {
      if (edge.from_step === oldKey) edge.from_step = nextRaw;
      if (edge.to_step === oldKey) edge.to_step = nextRaw;
    }
    if (selectedStepKey === oldKey) selectedStepKey = nextRaw;
    if (newEdgeFrom === oldKey) newEdgeFrom = nextRaw;
    if (newEdgeTo === oldKey) newEdgeTo = nextRaw;
  }

  function addEdge(event: SubmitEvent): void {
    event.preventDefault();
    if (isReadOnlyCanvas || !newEdgeFrom) return;
    draft.edges.push({
      from_step: newEdgeFrom,
      to_step: newEdgeTo,
      on_outcome: newEdgeOutcome,
      set_project_status: newEdgeSetProjectStatus,
      label: newEdgeLabel.trim(),
      max_traversals: newEdgeMax.trim(),
    });
    newEdgeLabel = "";
    newEdgeMax = "";
  }

  function removeEdge(index: number): void {
    if (isReadOnlyCanvas) return;
    draft.edges = draft.edges.filter((_, idx) => idx !== index);
    if (selectedEdgeIndex === index) {
      selectedEdgeIndex = null;
    } else if (selectedEdgeIndex !== null && selectedEdgeIndex > index) {
      selectedEdgeIndex -= 1;
    }
  }

  function updateEdgeMax(index: number, raw: string): void {
    if (isReadOnlyCanvas) return;
    const edge = draft.edges[index];
    if (!edge) return;
    edge.max_traversals = raw;
  }

  async function focusStepNameInput(stepKey: string): Promise<void> {
    selectedStepKey = stepKey;
    openInspector("step");
    await tick();
    stepNameInput?.scrollIntoView({ behavior: "smooth", block: "nearest" });
    stepNameInput?.focus();
  }

  async function focusEdgeMaxInput(index: number): Promise<void> {
    openInspector("edges");
    await tick();
    const input = edgeMaxInputs[index];
    if (input) {
      input.scrollIntoView({ behavior: "smooth", block: "nearest" });
      input.focus();
      input.select();
    }
  }

  async function focusNewEdgeFromStep(stepKey: string): Promise<void> {
    newEdgeFrom = stepKey;
    openInspector("edges");
    await tick();
    newEdgeToSelect?.scrollIntoView({
      behavior: "smooth",
      block: "nearest",
    });
    newEdgeToSelect?.focus();
  }

  function openNodeMenu(event: MouseEvent, step: DraftStep): void {
    if (isReadOnlyCanvas) return;
    selectedStepKey = step.step_key;
    openContextMenu(event, step.name || step.step_key, [
      {
        label: "Edit Step",
        action: () => {
          void focusStepNameInput(step.step_key);
        },
      },
      {
        label: "Switch to Agent step",
        disabled: step.step_kind === "agent",
        action: () => setStepKind(step.step_key, "agent"),
      },
      {
        label: "Switch to Built-in Check ($0)",
        disabled: step.step_kind === "check",
        action: () => setStepKind(step.step_key, "check"),
      },
      {
        label: "Switch to Wait / Gate ($0)",
        disabled: step.step_kind === "wait",
        action: () => setStepKind(step.step_key, "wait"),
      },
      {
        label: "Switch to Sub-Workflow",
        disabled: step.step_kind === "sub_workflow",
        action: () => setStepKind(step.step_key, "sub_workflow"),
      },
      {
        label: "Switch to Swarm fan-out",
        disabled: step.step_kind === "swarm",
        action: () => setStepKind(step.step_key, "swarm"),
      },
      {
        label: "Set as Entry Step",
        disabled: step.is_entry,
        action: () => setEntryStep(step.step_key),
      },
      {
        label: "Add Outgoing Edge from Here",
        action: () => {
          void focusNewEdgeFromStep(step.step_key);
        },
      },
      { sep: true },
      {
        label: "Remove Step",
        danger: true,
        disabled: draft.steps.length <= 1,
        action: () => removeStep(step.step_key),
      },
    ]);
  }

  // ---------------------------------------------------------------------------
  // SvelteFlow interaction handlers
  // ---------------------------------------------------------------------------
  function commitNodePosition(nodeId: string, x: number, y: number): void {
    if (isReadOnlyCanvas) return;
    const rx = Math.round(x);
    const ry = Math.round(y);
    if (nodeId === FINISH_NODE_ID) {
      finishPosOverride = { x: rx, y: ry };
      return;
    }
    const step = stepByUid(nodeId);
    if (step) {
      step.pos_x = rx;
      step.pos_y = ry;
    }
  }

  function handleFlowNodesChange(changes: NodeChangeset<Node>): void {
    if (isReadOnlyCanvas) return;
    for (const change of changes.getByType("position")) {
      if (change.position && !change.dragging) {
        commitNodePosition(change.id, change.position.x, change.position.y);
      }
    }
  }

  function handleFlowNodeClick({ node }: { node: Node }): void {
    if (node.id === FINISH_NODE_ID) return;
    selectedEdgeIndex = null;
    const step = canvasDraft.steps.find((s) => s._uid === node.id);
    if (!step) return;
    if (!showingReadOnlyRunPreview) {
      selectedStepKey = step.step_key;
      openInspector("step");
    }
  }

  function handleFlowNodeDragStart({
    targetNode,
  }: {
    targetNode: Node | null;
  }): void {
    if (isReadOnlyCanvas || !targetNode) return;
    if (targetNode.id === FINISH_NODE_ID) return;
    const step = stepByUid(targetNode.id);
    if (step) {
      selectedStepKey = step.step_key;
      selectedEdgeIndex = null;
    }
  }

  function handleFlowNodeDragStop({ nodes }: { nodes: Node[] }): void {
    if (isReadOnlyCanvas) return;
    for (const n of nodes) {
      commitNodePosition(n.id, n.position.x, n.position.y);
    }
  }

  function handleFlowNodeContextMenu({
    node,
    event,
  }: {
    node: Node;
    event: MouseEvent;
  }): void {
    if (isReadOnlyCanvas || node.id === FINISH_NODE_ID) return;
    const step = stepByUid(node.id);
    if (step) {
      openNodeMenu(event, step);
    }
  }

  function handleFlowEdgeClick({ edge }: { edge: Edge }): void {
    const data = edge.data as WorkflowEdgeData | undefined;
    if (!data) return;
    selectedEdgeIndex = data.edgeIndex;
    if (!isReadOnlyCanvas) {
      void focusEdgeMaxInput(data.edgeIndex);
    } else {
      openInspector("edges");
    }
  }

  function handleFlowEdgeContextMenu({
    edge,
    event,
  }: {
    edge: Edge;
    event: MouseEvent;
  }): void {
    if (isReadOnlyCanvas) return;
    const data = edge.data as WorkflowEdgeData | undefined;
    if (!data) return;
    const idx = data.edgeIndex;
    const draftEdge = draft.edges[idx];
    if (!draftEdge) return;
    selectedEdgeIndex = idx;
    const header = `${draftEdge.from_step} → ${draftEdge.to_step || "Finish"}`;
    openContextMenu(event, header, [
      {
        label: "Edit Max Traversals",
        action: () => {
          void focusEdgeMaxInput(idx);
        },
      },
      { sep: true },
      {
        label: "Remove Edge",
        danger: true,
        action: () => removeEdge(idx),
      },
    ]);
  }

  function handleFlowPaneClick(): void {
    selectedEdgeIndex = null;
  }

  function handleBeforeConnect(connection: Connection): false {
    if (isReadOnlyCanvas) return false;
    const fromStep = stepByUid(connection.source);
    if (!fromStep) return false;

    const toStep =
      connection.target === FINISH_NODE_ID
        ? null
        : (stepByUid(connection.target) ?? null);
    if (connection.target !== FINISH_NODE_ID && !toStep) return false;

    const isBottomLoop =
      connection.sourceHandle === "bottom-source" ||
      connection.targetHandle === "bottom-target" ||
      (toStep !== null &&
        (toStep._uid === fromStep._uid || toStep.pos_x <= fromStep.pos_x));

    let outcome: RunOutcome = "done";
    if (isBottomLoop && toStep !== null) {
      outcome = "changes_requested";
    } else if (toStep === null) {
      outcome =
        fromStep.step_kind === "wait" ||
        fromStep.step_key.toLowerCase().includes("review")
          ? "approved"
          : "done";
    }

    draft.edges.push({
      from_step: fromStep.step_key,
      to_step: toStep ? toStep.step_key : "",
      on_outcome: outcome,
      set_project_status: "",
      label: "",
      max_traversals: isBottomLoop ? "3" : "",
    });
    selectedEdgeIndex = draft.edges.length - 1;
    openInspector("edges");
    return false;
  }
</script>

<div class="wf-workspace">
  <!-- Top Header: Workflow Name, Status/Settings Trigger, Active Runs link, Start on Task, Save/Delete -->
  <div class="wf-editor-header">
    <div class="wf-title-cluster">
      <input
        type="text"
        class="wf-title-input"
        aria-label="Workflow name"
        bind:value={draft.name}
        disabled={isReadOnlyCanvas}
        placeholder="Workflow name…"
      />

      <label
        class="switch"
        title={isReadOnlyCanvas
          ? "Switch to edit mode to change workflow status"
          : "Enable or disable automatic triggers"}
      >
        <input
          type="checkbox"
          bind:checked={draft.enabled}
          disabled={isReadOnlyCanvas}
        />
        <span class="switch-track"></span>
        <span>{draft.enabled ? "Enabled" : "Disabled"}</span>
      </label>

      <button
        type="button"
        class="wf-meta-trigger"
        class:active={inspectorOpen && inspectorTab === "settings"}
        title="Edit workflow trigger, project scope, loop cap, and budget"
        onclick={() => openInspector("settings")}
      >
        <span>{draft.is_default ? "default" : "plan workflow"}</span>
        <span class="wf-dot-sep">·</span>
        <span>{projectName(draft.project_id)}</span>
        <span class="wf-dot-sep">·</span>
        <span class="mono">max {draft.max_loops}</span>
        {#if draft.budget_usd.trim()}
          <span class="wf-dot-sep">·</span>
          <span class="mono">${draft.budget_usd.trim()}</span>
        {/if}
      </button>

      {#if draft.id === null}
        <span class="pill draft">Unsaved new</span>
      {:else if dirty}
        <span class="pill warn">Unsaved</span>
      {/if}
    </div>

    <div class="wf-actions-cluster">
      <div class="wf-launch-group">
        <select
          aria-label="Plan to start workflow on"
          class="wf-issue-select"
          bind:value={startProjectId}
        >
          {#if activeProjects.length === 0}
            <option value="">No active plans</option>
          {:else}
            {#if startableProjects.length === 0}
              <option value="" disabled>No eligible plans</option>
            {/if}
            {#each activeProjects as project (project.id)}
              {@const blockReason = projectStartBlockReason(project)}
              <option value={project.id} disabled={blockReason !== null}>
                {project.id} · {project.name}{blockReason ? ` (${blockReason})` : ""}
              </option>
            {/each}
          {/if}
        </select>
        <button
          type="button"
          class="small ok"
          onclick={startOnProject}
          disabled={!draft.id ||
            dirty ||
            !startProjectId ||
            selectedStartBlockReason !== null}
          title={!draft.id
            ? "Save this workflow before starting it on a plan"
            : dirty
              ? "Save or revert unsaved changes before starting this workflow"
              : !startProjectId
                ? "Select a plan to start this workflow on"
                : selectedStartBlockReason === "active run"
                  ? "Selected plan already has an active workflow run"
                  : selectedStartBlockReason
                    ? `Selected plan is ${selectedStartBlockReason}`
                    : `Start "${draft.name}" on ${startProjectId}`}
        >
          Start on Plan
        </button>
      </div>

      {#if onOpenRuns && (activeRunsForDraft > 0 || totalActiveWorkflowRuns > 0)}
        <button
          type="button"
          class="small wf-view-runs-btn"
          onclick={() => onOpenRuns?.()}
        >
          View {activeRunsForDraft > 0 ? activeRunsForDraft : totalActiveWorkflowRuns} active { (activeRunsForDraft > 0 ? activeRunsForDraft : totalActiveWorkflowRuns) === 1 ? "run" : "runs" } →
        </button>
      {/if}

      <span class="subnav-sep" aria-hidden="true"></span>

      {#if draft.id}
        {#if editMode}
          <button
            type="button"
            class="small ghost"
            onclick={() => {
              if (dirty) revertDraft();
              editMode = false;
            }}
          >
            Done Editing
          </button>
        {:else}
          <button
            type="button"
            class="small"
            title={activeRunsForDraft > 0
              ? `Active run(s) stay untouched on this version — creates an editable new version`
              : "Create an editable new version of this workflow"}
            onclick={editAsNewVersion}
          >
            Edit as New Version
          </button>
          {#if activeRunsForDraft === 0}
            <button
              type="button"
              class="small ghost"
              title="Edit this workflow in place"
              onclick={() => {
                editMode = true;
              }}
            >
              Edit In Place
            </button>
          {/if}
        {/if}
      {/if}

      {#if !isReadOnlyCanvas}
        {#if dirty}
          <button type="button" class="small ghost" onclick={revertDraft}>
            Revert
          </button>
        {/if}

        <button
          type="button"
          class="small primary"
          onclick={saveWorkflow}
          disabled={saving}
        >
          {saving ? "Saving…" : "Save Workflow"}
        </button>

        {#if draft.id}
          {#if confirmDelete}
            <span class="meta" style="color: var(--danger-text);">Delete?</span>
            <button type="button" class="small danger" onclick={deleteWorkflow}>
              Confirm
            </button>
            <button
              type="button"
              class="small"
              onclick={() => {
                confirmDelete = false;
              }}
            >
              Cancel
            </button>
          {:else}
            <button
              type="button"
              class="small danger"
              onclick={() => {
                confirmDelete = true;
              }}
            >
              Delete
            </button>
          {/if}
        {/if}
      {:else}
        <button
          type="button"
          class="small primary"
          onclick={startNewWorkflow}
        >
          + New Workflow
        </button>
      {/if}
    </div>
  </div>

  <div class="wf-body-columns" class:inspector-collapsed={!inspectorOpen}>
  <!-- Left Sidebar: Workflow Definitions -->
  <aside class="wf-rail" aria-label="Workflow definitions sidebar">
    <div class="wf-rail-head">
      <div class="row" style="gap: 6px;">
        <h2 class="wf-rail-title">Definitions</h2>
        <span class="tab-badge">{workflows.length}</span>
      </div>
      <button
        type="button"
        class="small ghost wf-refresh-btn"
        aria-label="Refresh workflows"
        title="Refresh workflows"
        onclick={() => void loadAll()}
        disabled={loading}
      >
        ↻
      </button>
    </div>

    {#if workflows.length > 0 || workflowSearch.length > 0}
      <div class="wf-search-wrap">
        <input
          type="search"
          class="wf-search-input"
          aria-label="Filter workflows"
          placeholder="Filter definitions…"
          bind:value={workflowSearch}
        />
        {#if workflowSearch}
          <button
            type="button"
            class="ghost small wf-search-clear"
            aria-label="Clear workflow filter"
            onclick={() => {
              workflowSearch = "";
            }}
          >
            ×
          </button>
        {/if}
      </div>
    {/if}

    <div class="wf-cards-list">
      {#if draft.id === null}
        <button
          type="button"
          class="card wf-card selected"
          onclick={() => selectWorkflow("__new__")}
        >
          <div class="wf-card-top">
            <span
              class="wf-status-dot"
              class:enabled={draft.enabled}
              aria-hidden="true"
            ></span>
            <span class="wf-card-name">
              {draft.name.trim() || "Untitled workflow"}
            </span>
            <span class="pill draft wf-mini-pill">New</span>
          </div>
          <div class="wf-card-meta">
            <span class={draft.enabled ? "wf-state-on" : "wf-state-off"}>
              {draft.enabled ? "Enabled" : "Disabled"}
            </span>
            <span>·</span>
            <span class="mono">
              {draft.steps.length} {draft.steps.length === 1 ? "step" : "steps"}
            </span>
            {#if draft.is_default}
              <span>·</span>
              <span class="mono">default</span>
            {/if}
          </div>
        </button>
      {/if}

      {#if workflows.length === 0 && !loading}
        <p class="meta wf-empty-note">
          No saved workflows yet. Configure your steps on the canvas and save.
        </p>
      {:else if filteredWorkflows.length === 0}
        <div class="wf-empty-note">
          <p class="meta" style="margin: 0 0 6px;">
            No workflows match “{workflowSearch}”.
          </p>
          <button
            type="button"
            class="small"
            onclick={() => {
              workflowSearch = "";
            }}
          >
            Clear filter
          </button>
        </div>
      {:else}
        {#each filteredWorkflows as wf (wf.workflow.id)}
          {@const isSelected = draft.id === wf.workflow.id}
          {@const isPreviewed =
            showingReadOnlyRunPreview &&
            wfRunDetail?.workflow_run.workflow_id === wf.workflow.id}
          {@const displayName = isSelected
            ? draft.name.trim() || wf.workflow.name
            : wf.workflow.name}
          {@const isEnabled = isSelected ? draft.enabled : wf.workflow.enabled}
          {@const stepCount = isSelected ? draft.steps.length : wf.steps.length}
          {@const triggerState = isSelected
            ? draft.is_default ? "default" : ""
            : wf.workflow.is_default ? "default" : ""}
          {@const runStats = workflowRunStats.get(wf.workflow.id)}
          <button
            type="button"
            class="card wf-card"
            class:selected={isSelected}
            class:previewing={isPreviewed}
            onclick={() => selectWorkflow(wf.workflow.id)}
          >
            <div class="wf-card-top">
              <span
                class="wf-status-dot"
                class:enabled={isEnabled}
                class:running={Boolean(runStats && runStats.active > 0)}
                aria-hidden="true"
              ></span>
              <span class="wf-card-name">{displayName}</span>
              {#if isSelected && dirty}
                <span class="wf-dirty-pill" title="Unsaved changes">Edited</span>
              {/if}
            </div>

            <div class="wf-card-meta">
              <span class="mono">
                {stepCount} {stepCount === 1 ? "step" : "steps"}
              </span>
              <span>·</span>
              {#if runStats && runStats.active > 0}
                <span class="wf-active-text">
                  {runStats.active} active {runStats.active === 1 ? "run" : "runs"}
                </span>
              {:else if triggerState}
                <span class="mono" title="Trigger state">→ {triggerState}</span>
              {:else if !isEnabled}
                <span class="wf-state-off">disabled</span>
              {:else}
                <span>idle</span>
              {/if}
            </div>
          </button>
        {/each}
      {/if}
    </div>
  </aside>

  <!-- Center Column: Workflow Graph + Compact Active Workflow Runs summary -->
  <main class="wf-main">
    <!-- Live Run Banner (when inspecting a workflow run) -->
    {#if wfRunDetail}
      {@const wr = wfRunDetail.workflow_run}
      {@const isPaused =
        wr.status === "paused_max_loops" || wr.status === "paused_budget"}
      {@const isCancelable =
        wr.status === "running" || wr.status === "waiting" || isPaused}
      <div
        class="wf-run-banner wf-run-strip status-{wr.status}"
        role="region"
        aria-label="Inspecting workflow run {wr.id}"
      >
        <div class="between" style="gap: 10px;">
          <div class="row" style="gap: 7px;">
            <span class="wf-run-banner-eyebrow">Inspecting Run</span>
            <span class="mono" style="font-weight: 650;">{wr.id}</span>
            <span class="pill {wr.status}">{wr.status}</span>
            <span class="meta">{workflowName(wr.workflow_id)}</span>
            {#if showingReadOnlyRunPreview}
              <span
                class="pill warn"
                title="Your unsaved draft edits are preserved in the editor"
              >
                Read-only preview
              </span>
            {/if}
          </div>
          <div class="row" style="gap: 6px;">
            {#if showingReadOnlyRunPreview}
              {#if confirmSwitchWorkflow}
                <span class="meta" style="color: var(--danger-text);">
                  Discard draft?
                </span>
                <button
                  type="button"
                  class="small danger"
                  onclick={switchEditorToRunWorkflow}
                >
                  Discard &amp; switch
                </button>
                <button
                  type="button"
                  class="small"
                  onclick={() => {
                    confirmSwitchWorkflow = false;
                  }}
                >
                  Cancel
                </button>
              {:else}
                <button
                  type="button"
                  class="small"
                  onclick={() => {
                    confirmSwitchWorkflow = true;
                  }}
                >
                  Edit workflow
                </button>
              {/if}
            {/if}
            <button
              type="button"
              class="small"
              onclick={() => openInspector("runs")}
            >
              Attempts ({wfRunDetail.steps_runs.length})
            </button>
            {#if isPaused}
              <button
                type="button"
                class="small ok"
                onclick={() => resumeWorkflowRun(wr.id)}
              >
                Resume
              </button>
            {/if}
            {#if isCancelable}
              <button
                type="button"
                class="small danger"
                onclick={() => cancelWorkflowRun(wr.id)}
              >
                Cancel
              </button>
            {/if}
            <button
              type="button"
              class="small"
              onclick={() => copyRunLink(wr.id)}
            >
              Copy Link
            </button>
            <button type="button" class="small ghost" onclick={clearInspectedRun}>
              Clear run
            </button>
          </div>
        </div>

        <div class="row meta mono" style="gap: 10px;">
          <button
            type="button"
            class="small ghost mono"
            style="padding: 1px 6px; color: var(--info-text);"
            onclick={() => onOpenPlan(wr.project_id)}
          >
            {wr.project_id}
          </button>
          <span>Loop {wr.loop_count} / {workflowMaxLoops(wr.workflow_id)}</span>
          <span>
            {formatTokens(wr.total_input_tokens + wr.total_output_tokens)} tok
          </span>
          <span>{formatCost(wr.total_cost_usd)}</span>
          {#if wr.current_step}
            <span class="pill mono">step: {wr.current_step}</span>
          {/if}
        </div>

        {#if wr.status === "waiting"}
          <div class="wf-run-banner-gate">
            <span
              style="font-size: 12px; font-weight: 600; color: var(--warn-text);"
            >
              Signal Gate · {wr.current_step ?? "wait"}
            </span>
            <input
              type="text"
              aria-label="Signal gate feedback comment"
              bind:value={signalComment}
              placeholder="Optional feedback comment…"
            />
            <div class="row" style="gap: 6px; flex-wrap: nowrap;">
              <button
                type="button"
                class="small ok"
                disabled={signaling}
                onclick={() => signalGate("approved")}
              >
                Approve
              </button>
              <button
                type="button"
                class="small warn"
                disabled={signaling}
                onclick={() => signalGate("changes_requested")}
              >
                Request changes
              </button>
              <button
                type="button"
                class="small danger"
                disabled={signaling}
                onclick={() => signalGate("failed")}
              >
                Fail
              </button>
            </div>
          </div>
        {/if}
      </div>
    {/if}

    <!-- Full-Width & Full-Height DAG Canvas Stage -->
    <div class="wf-canvas-card">
      <div class="wf-canvas-card-head">
        <span class="wf-rail-title">Workflow Graph</span>
        <span class="meta" style="font-size: 11.5px;">
          {isReadOnlyCanvas
            ? "Click a step to inspect profile, prompt, or outcome edges"
            : "Drag nodes · Connect handles · Right-click for actions"}
        </span>
      </div>

      <div class="wf-canvas-stage">
        {#if !isReadOnlyCanvas}
          <div class="wf-canvas-floating-bar">
            <button type="button" class="small" onclick={addStep}>
              + Step
            </button>
            <button type="button" class="small ok" onclick={addCheckStep}>
              + Check ($0)
            </button>
          </div>
        {/if}

        <section
          class={[
            "wf-flow-shell",
            "wf-canvas-fill",
            { "wf-canvas-readonly": isReadOnlyCanvas },
          ]}
          aria-label={isReadOnlyCanvas
            ? "Read-only workflow graph view"
            : "Workflow graph canvas"}
        >
          {#key canvasViewKey}
            <SvelteFlow
              class="wf-svelte-flow"
              bind:nodes={flowNodes}
              bind:edges={flowEdges}
              {nodeTypes}
              {edgeTypes}
              forceColorMode={colorMode}
              fitView
              fitViewOptions={{ padding: 0.26, maxZoom: 1 }}
              minZoom={0.35}
              maxZoom={1.75}
              nodesDraggable={!isReadOnlyCanvas}
              nodesConnectable={!isReadOnlyCanvas}
              elementsSelectable={true}
              clickConnect={false}
              zoomOnDoubleClick={false}
              deleteKey={null}
              onnodeschange={handleFlowNodesChange}
              onnodeclick={handleFlowNodeClick}
              onnodedragstart={handleFlowNodeDragStart}
              onnodedragstop={handleFlowNodeDragStop}
              onnodecontextmenu={handleFlowNodeContextMenu}
              onedgeclick={handleFlowEdgeClick}
              onedgecontextmenu={handleFlowEdgeContextMenu}
              onpaneclick={handleFlowPaneClick}
              onbeforeconnect={handleBeforeConnect}
            >
              <Background
                variant={BackgroundVariant.Dots}
                gap={18}
                size={1.35}
                bgColor="var(--bg-dag)"
                patternColor="var(--paper-dot)"
              />
              <Controls
                position="bottom-left"
                showLock={false}
                fitViewOptions={{ padding: 0.26, maxZoom: 1 }}
              />
            </SvelteFlow>
          {/key}
        </section>
      </div>
    </div>

    <!-- Compact Active Workflow Runs Summary (links to dedicated Runs tab) -->
    <section class="wf-active-runs-panel" aria-label="Active workflow runs">
      <div class="between" style="gap: 8px; margin-bottom: 8px;">
        <div class="row" style="gap: 6px;">
          <h3 class="wf-rail-title">
            Active Workflow Runs ({activeWorkflowRunsForDraft.length})
          </h3>
          <button
            type="button"
            class="small ghost wf-refresh-btn"
            aria-label="Refresh workflow runs"
            title="Refresh workflow runs"
            onclick={() => void loadWorkflowRuns()}
            disabled={loading}
          >
            ↻
          </button>
        </div>
        {#if onOpenRuns}
          <button
            type="button"
            class="wf-runs-jump-link"
            onclick={() => onOpenRuns?.()}
          >
            Inspect leases &amp; logs in Runs →
          </button>
        {/if}
      </div>

      {#if activeWorkflowRunsForDraft.length === 0}
        <p class="meta" style="margin: 0; font-size: 12px;">
          No active runs for this workflow.{#if totalActiveWorkflowRuns > 0}
            {" "}{totalActiveWorkflowRuns} active across other workflows.
          {/if}
        </p>
      {:else}
        <div class="wf-active-runs-list">
          {#each activeWorkflowRunsForDraft as run (run.id)}
            {@const budget = draft.budget_usd.trim()}
            <button
              type="button"
              class="wf-active-run-row"
              class:selected={wfRunDetail?.workflow_run.id === run.id}
              onclick={() => void selectWorkflowRun(run.id)}
            >
              <div class="row" style="gap: 6px; min-width: 0; flex: 1;">
                <span class="mono" style="font-weight: 600; font-size: 12px;">
                  {shortRunId(run.id)}
                </span>
                <span class="meta">·</span>
                <span class="mono" style="font-size: 12px;">{run.project_id}</span>
                {#if planLabel(run.project_id)}
                  <span class="wf-truncate" style="font-size: 12px;">
                    {planLabel(run.project_id)}
                  </span>
                {/if}
              </div>
              <div
                class="wf-active-run-status mono"
                class:is-waiting={run.status === "waiting" ||
                  run.status.startsWith("paused")}
                class:is-running={run.status === "running"}
              >
                {run.status}{run.current_step ? ` @ ${run.current_step}` : ""} ·
                {formatCost(run.total_cost_usd)}{budget ? ` / $${budget}` : ""}
              </div>
            </button>
          {/each}
        </div>
      {/if}
    </section>
  </main>

  <!-- Right-hand Step / Edge / Settings / Attempts Inspector -->
  <aside class="wf-inspector" class:collapsed={!inspectorOpen} aria-label="Step inspector">
    <div class="wf-inspector-head">
      <h2 class="wf-rail-title">Step Inspector</h2>
      <button
        type="button"
        class="small ghost wf-refresh-btn"
        aria-expanded={inspectorOpen}
        title={inspectorOpen ? "Collapse inspector" : "Expand inspector"}
        onclick={() => {
          inspectorOpen = !inspectorOpen;
        }}
      >
        {inspectorOpen ? "»" : "«"}
      </button>
    </div>

    {#if inspectorOpen}
      <div class="wf-inspector-tabs" role="tablist" aria-label="Inspector sections">
        <button
          type="button"
          role="tab"
          aria-selected={inspectorTab === "step"}
          class="wf-insp-tab"
          class:active={inspectorTab === "step"}
          onclick={() => openInspector("step")}
        >
          Step
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={inspectorTab === "edges"}
          class="wf-insp-tab"
          class:active={inspectorTab === "edges"}
          onclick={() => openInspector("edges")}
        >
          Edges ({draft.edges.length})
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={inspectorTab === "settings"}
          class="wf-insp-tab"
          class:active={inspectorTab === "settings"}
          onclick={() => openInspector("settings")}
        >
          Settings
        </button>
        {#if wfRunDetail}
          <button
            type="button"
            role="tab"
            aria-selected={inspectorTab === "runs"}
            class="wf-insp-tab"
            class:active={inspectorTab === "runs"}
            onclick={() => openInspector("runs")}
          >
            Runs ({wfRunDetail.steps_runs.length})
          </button>
        {/if}
      </div>

      <div class="wf-inspector-body">
        {#if inspectorTab === "step"}
          {#if selectedStep}
            <div class="stack" style="gap: 10px;">
              <div class="between" style="gap: 6px;">
                <span class="mono" style="font-size: 14px; font-weight: 700;">
                  {selectedStep.step_key}
                </span>
                {#if !isReadOnlyCanvas}
                  <button
                    type="button"
                    class="small danger"
                    disabled={draft.steps.length <= 1}
                    onclick={() => removeStep(selectedStep.step_key)}
                  >
                    Remove
                  </button>
                {/if}
              </div>

              <label class="field">
                <span>Step key</span>
                <input
                  type="text"
                  class="mono"
                  disabled={isReadOnlyCanvas}
                  value={selectedStep.step_key}
                  oninput={(e) =>
                    renameStepKey(
                      selectedStepIndex >= 0 ? selectedStepIndex : 0,
                      e.currentTarget.value,
                    )}
                />
              </label>

              <label class="field">
                <span>Name</span>
                <input
                  type="text"
                  disabled={isReadOnlyCanvas}
                  bind:value={selectedStep.name}
                  bind:this={stepNameInput}
                />
              </label>

              <label class="field">
                <span>Step kind</span>
                <select
                  disabled={isReadOnlyCanvas}
                  value={selectedStep.step_kind}
                  onchange={(e) =>
                    setStepKind(
                      selectedStep.step_key,
                      e.currentTarget.value as StepKind,
                    )}
                >
                  <option value="agent">agent (enqueues durable Run)</option>
                  <option value="check">check (built-in server, $0)</option>
                  <option value="wait">wait (human/signal gate, $0)</option>
                  <option value="sub_workflow">sub_workflow</option>
                  <option value="swarm">swarm (parallel fan-out)</option>
                </select>
              </label>

              {#if selectedStep.step_kind === "check"}
                <label class="field">
                  <span>Check preset</span>
                  <select
                    disabled={isReadOnlyCanvas}
                    value={selectedStep.check_kind ?? "has_pr"}
                    onchange={(e) => {
                      selectedStep.check_kind = e.currentTarget
                        .value as BuiltinCheck;
                    }}
                  >
                    {#each CHECK_PRESETS as preset (preset.value)}
                      <option value={preset.value}>{preset.label}</option>
                    {/each}
                  </select>
                </label>
              {:else if selectedStep.step_kind === "sub_workflow"}
                <label class="field">
                  <span>Target Workflow</span>
                  <select
                    disabled={isReadOnlyCanvas}
                    bind:value={selectedStep.sub_workflow_id}
                  >
                    <option value="">Choose a workflow…</option>
                    {#each subWorkflowChoices as wf (wf.workflow.id)}
                      <option value={wf.workflow.id}>
                        {wf.workflow.name}
                      </option>
                    {/each}
                  </select>
                </label>
              {/if}

              <label class="field">
                <span>
                  {selectedStep.step_kind === "wait" ||
                  selectedStep.step_kind === "check" ||
                  selectedStep.step_kind === "sub_workflow" ||
                  selectedStep.step_kind === "swarm"
                    ? "Agent profile (optional)"
                    : "Agent profile"}
                </span>
                <input
                  type="text"
                  class="mono"
                  disabled={isReadOnlyCanvas}
                  bind:value={selectedStep.agent_name}
                  placeholder={selectedStep.step_kind === "check"
                    ? "Built-in ($0)"
                    : selectedStep.step_kind === "wait"
                      ? "optional (wait gate)"
                      : selectedStep.step_kind === "sub_workflow"
                        ? "optional (sub-workflow)"
                        : selectedStep.step_kind === "swarm"
                          ? "optional (swarm fan-out)"
                          : "build"}
                />
              </label>

              <label class="switch" style="padding: 2px 0;">
                <input
                  type="checkbox"
                  disabled={isReadOnlyCanvas}
                  checked={selectedStep.is_entry}
                  onchange={() => setEntryStep(selectedStep.step_key)}
                />
                <span class="switch-track"></span>
                <span>Entry step</span>
              </label>

              {#if selectedStep.step_kind === "agent"}
                <label class="field">
                  <span>Prompt template</span>
                  <textarea
                    rows="5"
                    disabled={isReadOnlyCanvas}
                    bind:value={selectedStep.prompt_template}
                    placeholder={"Instructions for {{project.id}}: {{project.name}}\n\n{{project.spec}}"}
                  ></textarea>
                </label>
              {:else if selectedStep.step_kind === "check"}
                <div class="meta wf-info-box">
                  Runs deterministically inside the server at <strong>$0 token cost</strong> — no agent or prompt is used.
                </div>
              {:else if selectedStep.step_kind === "wait"}
                <div class="meta wf-info-box">
                  Parks the workflow until a human or external signal calls <strong>Approve</strong>, <strong>Request changes</strong>, or <strong>Fail</strong>.
                </div>
              {:else if selectedStep.step_kind === "swarm"}
                <div class="meta wf-info-box">
                  Fans out into parallel child workflow runs (one branch per slice) and joins when all slices finish.
                </div>
              {/if}

              <!-- Outgoing Edges Summary -->
              <div class="wf-outgoing-section">
                <div class="between" style="margin-bottom: 6px;">
                  <span class="wf-rail-title">Outgoing Edges</span>
                  {#if !isReadOnlyCanvas}
                    <button
                      type="button"
                      class="small ghost"
                      style="padding: 1px 6px; font-size: 11px;"
                      onclick={() => void focusNewEdgeFromStep(selectedStep.step_key)}
                    >
                      + Add
                    </button>
                  {/if}
                </div>
                {#if selectedStepOutgoingEdges.length === 0}
                  <p class="meta" style="margin: 0; font-size: 12px;">
                    No outgoing edges yet.
                  </p>
                {:else}
                  <div class="stack" style="gap: 6px;">
                    {#each selectedStepOutgoingEdges as item (item.index)}
                      <button
                        type="button"
                        class="wf-outgoing-card"
                        onclick={() => {
                          selectedEdgeIndex = item.index;
                          openInspector("edges");
                        }}
                      >
                        <div
                          class="wf-outgoing-title mono"
                          class:is-ok={item.edge.on_outcome === "approved" ||
                            item.edge.on_outcome === "done"}
                          class:is-warn={item.edge.on_outcome ===
                            "changes_requested"}
                          class:is-bad={item.edge.on_outcome === "failed"}
                        >
                          on: {item.edge.on_outcome} → {item.edge.to_step || "End"}
                        </div>
                        <div class="wf-outgoing-sub meta">
                          {#if item.edge.set_project_status}
                            set_project_status: {item.edge.set_project_status}
                          {:else if item.edge.max_traversals.trim()}
                            max_traversals: {item.edge.max_traversals.trim()} (pauses on limit)
                          {:else}
                            {item.edge.label || "always transition"}
                          {/if}
                        </div>
                      </button>
                    {/each}
                  </div>
                {/if}
              </div>
            </div>
          {:else}
            <p class="meta">Select a step node on the graph to inspect it.</p>
          {/if}
        {:else if inspectorTab === "edges"}
          <div class="stack" style="gap: 12px;">
            <div>
              <div class="meta" style="font-weight: 600; margin-bottom: 6px;">
                Configured Edges ({draft.edges.length})
              </div>
              {#if draft.edges.length === 0}
                <p class="meta" style="margin: 0;">No edges configured yet.</p>
              {:else}
                <div class="stack" style="gap: 6px;">
                  {#each draft.edges as edge, idx (idx)}
                    {@const maxVal = parseMaxTraversals(edge.max_traversals)}
                    {@const showEdgeStats =
                      activeRunForCanvas !== null &&
                      !showingReadOnlyRunPreview}
                    {@const usedVal = showEdgeStats ? edgeUsedCount(edge) : 0}
                    {@const exhausted =
                      maxVal !== null && showEdgeStats && usedVal >= maxVal}
                    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
                    <div
                      class={[
                        "edge-row",
                        { "wf-edge-row-selected": selectedEdgeIndex === idx },
                      ]}
                      style="flex-direction: column; align-items: stretch; gap: 6px;"
                      onclick={() => {
                        selectedEdgeIndex = idx;
                      }}
                    >
                      <div class="row" style="gap: 5px; flex-wrap: wrap;">
                        <span class="mono" style="font-weight: 600; font-size: 12px;">
                          {edge.from_step}
                        </span>
                        <span class="meta">→</span>
                        <span class="mono" style="font-weight: 600; font-size: 12px;">
                          {edge.to_step || "Finish"}
                        </span>
                        <span class="pill {edge.on_outcome}">
                          {edge.on_outcome}
                        </span>
                        {#if edge.set_project_status}
                          <span class="pill">status: {edge.set_project_status}</span>
                        {/if}
                      </div>
                      <div class="between" style="gap: 6px;">
                        <label class="edge-row-max">
                          <span>Max</span>
                          <input
                            type="number"
                            min="1"
                            step="1"
                            placeholder="∞"
                            disabled={isReadOnlyCanvas}
                            class:exhausted={exhausted}
                            value={edge.max_traversals}
                            oninput={(e) =>
                              updateEdgeMax(idx, e.currentTarget.value)}
                            bind:this={edgeMaxInputs[idx]}
                          />
                        </label>
                        {#if showEdgeStats && maxVal !== null}
                          <span
                            class="pill mono"
                            class:bad={exhausted}
                            class:warn={!exhausted &&
                              edge.on_outcome === "changes_requested"}
                            class:info={!exhausted &&
                              edge.on_outcome !== "changes_requested" &&
                              usedVal > 0}
                          >
                            {usedVal}/{maxVal}
                          </span>
                        {/if}
                        <button
                          type="button"
                          class="small ghost"
                          aria-label="Remove edge"
                          disabled={isReadOnlyCanvas}
                          onclick={() => removeEdge(idx)}
                        >
                          ×
                        </button>
                      </div>
                    </div>
                  {/each}
                </div>
              {/if}
            </div>

            <form class="wf-add-edge-form stack" onsubmit={addEdge}>
              <div class="meta" style="font-weight: 600;">Add Edge</div>
              <label class="field">
                <span>From step</span>
                <select disabled={isReadOnlyCanvas} bind:value={newEdgeFrom}>
                  {#each draft.steps as s, idx (idx)}
                    <option value={s.step_key}>{s.step_key}</option>
                  {/each}
                </select>
              </label>
              <label class="field">
                <span>To step</span>
                <select
                  disabled={isReadOnlyCanvas}
                  bind:value={newEdgeTo}
                  bind:this={newEdgeToSelect}
                >
                  <option value="">Finish (complete)</option>
                  {#each draft.steps as s, idx (idx)}
                    <option value={s.step_key}>{s.step_key}</option>
                  {/each}
                </select>
              </label>
              <label class="field">
                <span>On outcome</span>
                <select disabled={isReadOnlyCanvas} bind:value={newEdgeOutcome}>
                  {#each OUTCOMES as oc (oc)}
                    <option value={oc}>{oc}</option>
                  {/each}
                </select>
              </label>
              <div class="grid-2" style="gap: 8px;">
                <label class="field">
                  <span>Set plan status</span>
                  <select disabled={isReadOnlyCanvas} bind:value={newEdgeSetProjectStatus}>
                    <option value="">Keep status</option>
                    {#each PROJECT_STATUSES as st (st)}
                      <option value={st}>{st}</option>
                    {/each}
                  </select>
                </label>
                <label class="field">
                  <span>Max</span>
                  <input
                    type="number"
                    min="1"
                    step="1"
                    disabled={isReadOnlyCanvas}
                    bind:value={newEdgeMax}
                    placeholder="∞"
                  />
                </label>
              </div>
              <label class="field">
                <span>Label (optional)</span>
                <input
                  type="text"
                  disabled={isReadOnlyCanvas}
                  bind:value={newEdgeLabel}
                  placeholder="retry"
                />
              </label>
              <button
                type="submit"
                class="small"
                disabled={isReadOnlyCanvas}
              >
                Add Edge
              </button>
            </form>
          </div>
        {:else if inspectorTab === "settings"}
          <div class="stack" style="gap: 10px;">
            <label class="field">
              <span>Description</span>
              <textarea
                rows="3"
                disabled={isReadOnlyCanvas}
                bind:value={draft.description}
                placeholder="Optional summary of what this workflow automates"
              ></textarea>
            </label>
            <label class="switch" style="padding: 2px 0;">
              <input
                type="checkbox"
                disabled={isReadOnlyCanvas}
                bind:checked={draft.is_default}
              />
              <span class="switch-track"></span>
              <span>Default Plan Workflow</span>
            </label>
            <label class="field">
              <span>Project scope</span>
              <select
                disabled={isReadOnlyCanvas}
                bind:value={draft.project_id}
              >
                <option value="">Any project</option>
                {#each projects as proj (proj.id)}
                  <option value={proj.id}>{proj.name}</option>
                {/each}
              </select>
            </label>
            <div class="grid-2" style="gap: 8px;">
              <label class="field">
                <span>Max loops</span>
                <input
                  type="number"
                  min="1"
                  step="1"
                  disabled={isReadOnlyCanvas}
                  bind:value={draft.max_loops}
                />
              </label>
              <label class="field">
                <span>Budget USD</span>
                <input
                  type="number"
                  min="0"
                  step="0.01"
                  disabled={isReadOnlyCanvas}
                  bind:value={draft.budget_usd}
                  placeholder="unlimited"
                />
              </label>
            </div>
          </div>
        {:else if inspectorTab === "runs" && wfRunDetail}
          <div class="stack" style="gap: 8px;">
            <h3 style="font-size: 13px; margin: 0;">Step Attempts</h3>
            {#if wfRunDetail.steps_runs.length === 0}
              <p class="meta" style="margin: 0;">
                No step attempts recorded yet.
              </p>
            {:else}
              {#each wfRunDetail.steps_runs as sr (sr.id)}
                {@const linkedComment =
                  sr.comment_id !== null
                    ? planComments[sr.comment_id]
                    : undefined}
                <div class="run-item" style="margin-bottom: 0;">
                  <div class="between" style="margin-bottom: 4px; gap: 4px;">
                    <div class="row" style="gap: 4px; flex-wrap: wrap;">
                      <span class="mono" style="font-weight: 600; font-size: 12px;">
                        {sr.step_key ?? "step"}
                      </span>
                      <span class="meta mono">#{sr.attempt}</span>
                      <span class="pill {sr.status}">{sr.status}</span>
                      {#if sr.outcome}
                        <span class="pill {sr.outcome}">{sr.outcome}</span>
                      {/if}
                    </div>
                  </div>

                  <div class="row meta mono" style="gap: 6px; font-size: 11px;">
                    <span>{sr.agent_name}</span>
                    <span>
                      {formatTokens(sr.input_tokens + sr.output_tokens)} tok
                    </span>
                    <span>{formatCost(sr.cost_usd)}</span>
                  </div>

                  {#if onOpenRuns}
                    <div style="margin-top: 5px;">
                      <button
                        type="button"
                        class="wf-runs-jump-link"
                        style="font-size: 11.5px;"
                        onclick={() => onOpenRuns?.(sr.id)}
                      >
                        Open {shortRunId(sr.id)} in Runs →
                      </button>
                    </div>
                  {/if}

                  {#if sr.output_comment || linkedComment}
                    <div
                      class="comment-body meta"
                      style="margin-top: 6px; padding-top: 6px; border-top: 1px dashed var(--border); white-space: pre-wrap;"
                    >
                      {sr.output_comment || linkedComment?.body}
                    </div>
                  {/if}

                  {#if sr.error}
                    <div
                      class="meta"
                      style="color: var(--danger-text); margin-top: 4px; word-break: break-word;"
                    >
                      {sr.error}
                    </div>
                  {/if}
                </div>
              {/each}
            {/if}
          </div>
        {/if}
      </div>
    {/if}
  </aside>
  </div>
</div>

<style>
  .wf-workspace {
    display: flex;
    flex-direction: column;
    height: calc(100vh - 49px);
    height: calc(100dvh - 49px);
    min-height: 540px;
    overflow: hidden;
    background: var(--bg);
  }

  .wf-body-columns {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: 248px minmax(0, 1fr) 316px;
    overflow: hidden;
  }

  .wf-body-columns.inspector-collapsed {
    grid-template-columns: 248px minmax(0, 1fr) 40px;
  }

  /* Left Sidebar */
  .wf-rail {
    background: var(--bg-rail);
    border-right: 1px solid var(--border);
    padding: 12px 12px 18px;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 10px;
    min-width: 0;
  }

  .wf-rail-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .wf-rail-title {
    margin: 0;
    font-size: 10.5px;
    font-weight: 650;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--text-muted);
  }

  .wf-search-wrap {
    position: relative;
    display: flex;
    align-items: center;
  }

  .wf-search-input {
    width: 100%;
    padding: 5px 26px 5px 9px;
    font-size: 12.5px;
    border-radius: 7px;
    background: var(--surface);
    border: 1px solid var(--border-strong);
  }

  .wf-search-clear {
    position: absolute;
    right: 3px;
    padding: 1px 6px;
    font-size: 13px;
    line-height: 1;
  }

  .wf-cards-list {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .wf-rail .wf-card {
    margin-bottom: 0;
    padding: 9px 11px;
    background: var(--surface);
    border-color: var(--border);
    border-radius: 9px;
  }

  .wf-rail .wf-card:hover {
    background: var(--surface);
    border-color: var(--border-strong);
    box-shadow: var(--shadow-sm);
  }

  .wf-rail .wf-card.selected {
    background: var(--surface);
    border-color: var(--brand-border);
    box-shadow: inset 3px 0 0 var(--brand), var(--shadow-xs);
  }

  .wf-rail .wf-card.previewing {
    border-color: var(--info-border);
    box-shadow: inset 3px 0 0 var(--running-border), var(--shadow-xs);
  }

  .wf-card-top {
    display: flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
    margin-bottom: 4px;
  }

  .wf-status-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    flex-shrink: 0;
    background: var(--border-strong);
  }

  .wf-status-dot.enabled {
    background: var(--ok-text);
  }

  .wf-status-dot.running {
    background: var(--running-border);
    box-shadow: 0 0 0 2.5px var(--running-glow);
  }

  .wf-card-name {
    font-size: 13px;
    font-weight: 600;
    color: var(--text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    flex: 1;
    min-width: 0;
  }

  .wf-dirty-pill {
    font-size: 10px;
    font-weight: 600;
    padding: 1px 6px;
    border-radius: 999px;
    color: var(--warn-text);
    background: var(--warn-bg);
    border: 1px solid var(--warn-border);
    flex-shrink: 0;
  }

  .wf-card-meta {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 4px;
    font-size: 11.5px;
    color: var(--text-muted);
  }

  .wf-state-on {
    color: var(--ok-text);
    font-weight: 500;
  }

  .wf-state-off {
    color: var(--text-muted);
  }

  .wf-active-text {
    color: var(--ok-text);
    font-weight: 600;
  }

  .wf-mini-pill {
    padding: 1px 6px;
    font-size: 10.5px;
    line-height: 1.3;
  }

  .wf-empty-note {
    margin: 2px 0;
    font-size: 12px;
    line-height: 1.4;
  }

  .wf-refresh-btn {
    padding: 2px 6px;
    font-size: 13px;
    line-height: 1;
  }

  .wf-truncate {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }

  /* Top Editor Header */
  .wf-editor-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px 14px;
    flex-wrap: wrap;
    padding: 8px 18px;
    background: var(--surface);
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }

  .wf-title-cluster {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
    min-width: 0;
    flex: 1 1 300px;
  }

  .wf-title-input {
    font-size: 15px;
    font-weight: 650;
    letter-spacing: -0.015em;
    padding: 4px 8px;
    border-radius: 7px;
    border: 1px solid transparent;
    background: transparent;
    color: var(--text);
    min-width: 170px;
    max-width: 280px;
  }

  .wf-title-input:hover {
    border-color: var(--border-strong);
    background: var(--surface-muted);
  }

  .wf-title-input:focus {
    border-color: var(--running-border);
    background: var(--surface);
  }

  .wf-meta-trigger {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 3px 9px;
    border-radius: 999px;
    font-size: 11.5px;
    font-weight: 500;
    color: var(--text-secondary);
    background: var(--surface-muted);
    border: 1px solid var(--border);
    box-shadow: none;
  }

  .wf-meta-trigger:hover:not(:disabled),
  .wf-meta-trigger.active {
    color: var(--text);
    background: var(--surface-hover);
    border-color: var(--border-strong);
  }

  .wf-dot-sep {
    opacity: 0.55;
  }

  .wf-actions-cluster {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }

  .wf-launch-group {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }

  .wf-issue-select {
    max-width: 210px;
    padding: 4px 8px;
    font-size: 12px;
  }

  .wf-view-runs-btn {
    font-weight: 600;
  }

  /* Center Column: Graph Card + Active Workflow Runs */
  .wf-main {
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 14px 16px;
    overflow-y: auto;
    background: var(--bg);
  }

  .wf-run-strip {
    border-radius: 10px;
    border: 1px solid var(--border-strong);
    flex-shrink: 0;
  }

  .wf-canvas-card {
    flex: 1;
    min-height: 320px;
    background: var(--surface);
    border: 1px solid var(--border-strong);
    border-radius: 10px;
    box-shadow: var(--shadow-xs);
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .wf-canvas-card-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 9px 14px;
    background: var(--subnav-bg);
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }

  .wf-canvas-stage {
    position: relative;
    flex: 1;
    min-height: 260px;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .wf-canvas-floating-bar {
    position: absolute;
    top: 10px;
    right: 12px;
    z-index: 15;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 4px 6px;
    background: var(--surface);
    border: 1px solid var(--border-strong);
    border-radius: 9px;
    box-shadow: var(--shadow-sm);
  }

  .wf-flow-shell.wf-canvas-fill {
    position: relative;
    flex: 1;
    width: 100%;
    height: 100%;
    min-height: 260px;
    background: var(--bg-dag);
    box-shadow: inset 0 1px 3px rgba(17, 19, 24, 0.05);
  }

  .wf-flow-shell :global(.wf-svelte-flow.svelte-flow) {
    --xy-background-color: var(--bg-dag);
    --xy-background-pattern-color: var(--paper-dot);
    --xy-edge-stroke: var(--edge-default);
    --xy-edge-stroke-width: 2;
    --xy-edge-stroke-selected: var(--edge-active);
    --xy-connectionline-stroke: var(--running-border);
    --xy-connectionline-stroke-width: 2;
    --xy-node-color: var(--text);
    --xy-node-background-color: var(--surface);
    --xy-node-border: 1.5px solid var(--border-strong);
    --xy-node-border-radius: 10px;
    --xy-handle-background-color: var(--surface);
    --xy-handle-border-color: var(--edge-default);
    --xy-selection-background-color: var(--running-glow);
    --xy-selection-border: 1px dashed var(--running-border);
    --xy-controls-button-background-color: var(--surface);
    --xy-controls-button-background-color-hover: var(--surface-hover);
    --xy-controls-button-color: var(--text-secondary);
    --xy-controls-button-color-hover: var(--text);
    --xy-controls-button-border-color: var(--border);
    --xy-controls-box-shadow: var(--shadow-sm);
    --xy-edge-label-background-color: transparent;
    --xy-edge-label-color: var(--text-secondary);
    --xy-attribution-background-color: transparent;
    background-color: var(--bg-dag);
  }

  .wf-flow-shell :global(.svelte-flow__node:focus),
  .wf-flow-shell :global(.svelte-flow__node:focus-visible),
  .wf-flow-shell :global(.svelte-flow__edge:focus),
  .wf-flow-shell :global(.svelte-flow__edge:focus-visible) {
    outline: none;
  }

  .wf-flow-shell :global(.svelte-flow__controls) {
    margin: 12px 14px;
    border-radius: 9px;
    overflow: hidden;
    border: 1px solid var(--border-strong);
    background: var(--surface);
    box-shadow: var(--shadow-sm);
  }

  .wf-flow-shell :global(.svelte-flow__controls-button) {
    width: 28px;
    height: 28px;
    padding: 0;
    border: 0;
    border-bottom: 1px solid var(--border);
    border-radius: 0;
    background: var(--surface);
    color: var(--text-secondary);
    box-shadow: none;
    transform: none;
  }

  .wf-flow-shell :global(.svelte-flow__controls-button:last-child) {
    border-bottom: 0;
  }

  .wf-flow-shell :global(.svelte-flow__controls-button:hover:not(:disabled)) {
    background: var(--surface-hover);
    color: var(--text);
    border-color: var(--border);
  }

  .wf-flow-shell :global(.svelte-flow__controls-button svg) {
    max-width: 12px;
    max-height: 12px;
    fill: currentColor;
  }

  .wf-flow-shell :global(.svelte-flow__attribution) {
    padding: 2px 6px;
    font-size: 9.5px;
    opacity: 0.6;
  }

  .wf-flow-shell :global(.svelte-flow__attribution a) {
    color: var(--text-muted);
  }

  /* Compact Active Workflow Runs Panel */
  .wf-active-runs-panel {
    flex-shrink: 0;
    background: var(--surface);
    border: 1px solid var(--border-strong);
    border-radius: 10px;
    padding: 10px 14px;
    box-shadow: var(--shadow-xs);
  }

  .wf-runs-jump-link {
    padding: 0;
    border: 0;
    background: transparent;
    box-shadow: none;
    font-size: 12px;
    font-weight: 600;
    color: var(--brand);
    cursor: pointer;
  }

  .wf-runs-jump-link:hover:not(:disabled) {
    background: transparent;
    text-decoration: underline;
  }

  .wf-active-runs-list {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .wf-active-run-row {
    width: 100%;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 7px 10px;
    border-radius: 7px;
    background: var(--subnav-bg);
    border: 1px solid var(--border);
    box-shadow: none;
    text-align: left;
    cursor: pointer;
    transition:
      background-color 120ms var(--ease-out),
      border-color 120ms var(--ease-out);
  }

  .wf-active-run-row:hover {
    background: var(--surface-hover);
    border-color: var(--border-strong);
  }

  .wf-active-run-row.selected {
    background: var(--info-bg);
    border-color: var(--running-border);
  }

  .wf-active-run-status {
    font-size: 11.5px;
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
    color: var(--text-secondary);
  }

  .wf-active-run-status.is-running {
    color: var(--ok-text);
  }

  .wf-active-run-status.is-waiting {
    color: var(--warn-text);
  }

  /* Right-hand Step Inspector */
  .wf-inspector {
    background: var(--surface);
    border-left: 1px solid var(--border-strong);
    display: flex;
    flex-direction: column;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }

  .wf-inspector-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    padding: 10px 14px;
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }

  .wf-inspector.collapsed .wf-inspector-head {
    flex-direction: column;
    padding: 10px 4px;
  }

  .wf-inspector.collapsed .wf-rail-title {
    writing-mode: vertical-rl;
    transform: rotate(180deg);
  }

  .wf-inspector-tabs {
    display: flex;
    align-items: stretch;
    border-bottom: 1px solid var(--border);
    background: var(--subnav-bg);
    padding: 0 8px;
    gap: 2px;
    flex-shrink: 0;
  }

  .wf-insp-tab {
    flex: 1;
    padding: 8px 6px;
    border: 0;
    border-bottom: 2px solid transparent;
    border-radius: 0;
    background: transparent;
    box-shadow: none;
    font-size: 11.5px;
    font-weight: 500;
    color: var(--text-secondary);
    white-space: nowrap;
  }

  .wf-insp-tab:hover:not(:disabled) {
    background: transparent;
    color: var(--text);
  }

  .wf-insp-tab.active {
    color: var(--text);
    font-weight: 650;
    border-bottom-color: var(--brand);
  }

  .wf-inspector-body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 12px 14px 18px;
  }

  .wf-info-box {
    padding: 8px 10px;
    border: 1px solid var(--border);
    border-radius: 7px;
    background: var(--subnav-bg);
    font-size: 12px;
    line-height: 1.4;
  }

  .wf-outgoing-section {
    margin-top: 4px;
    padding-top: 10px;
    border-top: 1px solid var(--border);
  }

  .wf-outgoing-card {
    width: 100%;
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 2px;
    padding: 8px 10px;
    border-radius: 8px;
    background: var(--subnav-bg);
    border: 1px solid var(--border);
    box-shadow: none;
    text-align: left;
    cursor: pointer;
  }

  .wf-outgoing-card:hover {
    background: var(--surface-hover);
    border-color: var(--border-strong);
  }

  .wf-outgoing-title {
    font-size: 12px;
    font-weight: 650;
    color: var(--text);
  }

  .wf-outgoing-title.is-ok {
    color: var(--ok-text);
  }

  .wf-outgoing-title.is-warn {
    color: var(--warn-text);
  }

  .wf-outgoing-title.is-bad {
    color: var(--danger-text);
  }

  .wf-outgoing-sub {
    font-size: 11px;
  }

  .edge-row.wf-edge-row-selected {
    border-color: var(--running-border);
    background: var(--info-bg);
    box-shadow: 0 0 0 1px var(--running-border);
  }

  .wf-add-edge-form {
    padding: 10px 12px;
    border-radius: 8px;
    background: var(--surface-muted);
    border: 1px solid var(--border);
  }

  @media (max-width: 1080px) {
    .wf-workspace {
      height: auto;
      min-height: calc(100vh - 49px);
      overflow: visible;
    }

    .wf-body-columns,
    .wf-body-columns.inspector-collapsed {
      grid-template-columns: 1fr;
      overflow: visible;
    }

    .wf-rail {
      max-height: 280px;
      border-right: 0;
      border-bottom: 1px solid var(--border);
    }

    .wf-canvas-stage,
    .wf-flow-shell.wf-canvas-fill {
      min-height: 360px;
      height: 360px;
    }

    .wf-inspector {
      border-left: 0;
      border-top: 1px solid var(--border-strong);
    }

    .wf-inspector.collapsed .wf-inspector-head {
      flex-direction: row;
      padding: 10px 14px;
    }

    .wf-inspector.collapsed .wf-rail-title {
      writing-mode: horizontal-tb;
      transform: none;
    }
  }
</style>
