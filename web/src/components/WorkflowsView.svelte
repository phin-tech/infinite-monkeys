<script lang="ts">
  import { api, formatCost, formatTime, formatTokens } from "../lib/api";
  import { openContextMenu } from "../lib/contextMenu.svelte";
  import { routeUrl } from "../lib/router";
  import type {
    BuiltinCheck,
    Comment,
    Issue,
    IssueState,
    ProjectSummary,
    Run,
    RunOutcome,
    StepKind,
    WorkflowDetail,
    WorkflowRun,
    WorkflowRunDetail,
  } from "../lib/types";

  interface Props {
    projects: ProjectSummary[];
    issues: Issue[];
    selectedWorkflowId?: string | null;
    selectedWorkflowRunId?: string | null;
    onSelectWorkflow?: (workflowId: string | null, replace?: boolean) => void;
    onSelectWorkflowRun?: (workflowRunId: string | null, replace?: boolean) => void;
    onOpenIssue: (issueId: string) => void;
    onWorkflowsChanged: () => void;
  }

  let {
    projects,
    issues,
    selectedWorkflowId = null,
    selectedWorkflowRunId = null,
    onSelectWorkflow,
    onSelectWorkflowRun,
    onOpenIssue,
    onWorkflowsChanged,
  }: Props = $props();

  const ISSUE_STATES: IssueState[] = [
    "backlog",
    "todo",
    "in_progress",
    "in_review",
    "done",
    "canceled",
  ];

  const OUTCOMES: RunOutcome[] = [
    "done",
    "approved",
    "changes_requested",
    "failed",
  ];

  const CHECK_PRESETS: { value: BuiltinCheck; label: string }[] = [
    { value: "has_pr", label: "Check PR attached by agent" },
    { value: "criteria_complete", label: "Check acceptance criteria ticked" },
    { value: "has_verification", label: "Check verification notes present" },
    { value: "no_open_blockers", label: "Check no open blockers" },
    { value: "pr_checks_green", label: "Check GitHub PR CI green" },
    { value: "create_pr", label: "Open GitHub PR from branch" },
  ];

  function checkPresetLabel(kind: BuiltinCheck | null | undefined): string {
    if (!kind) return CHECK_PRESETS[0].label;
    return CHECK_PRESETS.find((p) => p.value === kind)?.label ?? kind;
  }

  const NODE_WIDTH = 204;
  const NODE_HEIGHT = 104;

  interface DraftStep {
    id?: string;
    step_key: string;
    name: string;
    step_kind: StepKind;
    check_kind: BuiltinCheck | null;
    sub_workflow_id: string;
    agent_name: string;
    prompt_template: string;
    enter_state: IssueState | "";
    is_entry: boolean;
    pos_x: number;
    pos_y: number;
  }

  interface DraftEdge {
    id?: string;
    from_step: string;
    to_step: string; // "" means Finish
    on_outcome: RunOutcome;
    set_state: IssueState | "";
    label: string;
    max_traversals: string; // "" means unlimited
  }

  interface DraftWorkflow {
    id: string | null;
    name: string;
    description: string;
    enabled: boolean;
    project_id: string;
    trigger_state: IssueState | "";
    max_loops: number;
    budget_usd: string;
    steps: DraftStep[];
    edges: DraftEdge[];
  }

  interface ComputedEdge {
    index: number;
    edge: DraftEdge;
    path: string;
    labelX: number;
    labelY: number;
    isLoopBack: boolean;
    markerId: string;
    colorClass: string;
    terminalX: number | null;
    terminalY: number | null;
    usedCount: number;
    maxCount: number | null;
    limitLabel: string | null;
    limitClass: string;
    traversed: boolean;
    exhausted: boolean;
  }

  function makeNewWorkflow(): DraftWorkflow {
    return {
      id: null,
      name: "Implement & Review",
      description: "",
      enabled: true,
      project_id: "",
      trigger_state: "",
      max_loops: 3,
      budget_usd: "",
      steps: [
        {
          step_key: "implement",
          name: "Implement",
          step_kind: "agent",
          check_kind: null,
          sub_workflow_id: "",
          agent_name: "builder",
          prompt_template:
            "Implement issue {{issue.id}}: {{issue.title}}\n\n{{issue.body}}",
          enter_state: "in_progress",
          is_entry: true,
          pos_x: 60,
          pos_y: 120,
        },
        {
          step_key: "review",
          name: "Review",
          step_kind: "agent",
          check_kind: null,
          sub_workflow_id: "",
          agent_name: "reviewer",
          prompt_template:
            "Review issue {{issue.id}}: {{issue.title}}. Report approved or changes_requested.",
          enter_state: "in_review",
          is_entry: false,
          pos_x: 360,
          pos_y: 120,
        },
      ],
      edges: [
        {
          from_step: "implement",
          to_step: "review",
          on_outcome: "done",
          set_state: "in_review",
          label: "",
          max_traversals: "",
        },
        {
          from_step: "review",
          to_step: "implement",
          on_outcome: "changes_requested",
          set_state: "in_progress",
          label: "",
          max_traversals: "3",
        },
        {
          from_step: "review",
          to_step: "",
          on_outcome: "approved",
          set_state: "done",
          label: "",
          max_traversals: "",
        },
      ],
    };
  }

  function detailToDraft(detail: WorkflowDetail): DraftWorkflow {
    return {
      id: detail.workflow.id,
      name: detail.workflow.name,
      description: detail.workflow.description,
      enabled: detail.workflow.enabled,
      project_id: detail.workflow.project_id ?? "",
      trigger_state: detail.workflow.trigger_state ?? "",
      max_loops: detail.workflow.max_loops,
      budget_usd:
        detail.workflow.budget_usd !== null &&
        detail.workflow.budget_usd !== undefined
          ? String(detail.workflow.budget_usd)
          : "",
      steps: detail.steps.map((s) => ({
        id: s.id,
        step_key: s.step_key,
        name: s.name,
        step_kind: s.step_kind,
        check_kind: s.check_kind ?? null,
        sub_workflow_id: s.sub_workflow_id ?? "",
        agent_name: s.agent_name,
        prompt_template: s.prompt_template,
        enter_state: s.enter_state ?? "",
        is_entry: s.is_entry,
        pos_x: Math.round(s.pos_x),
        pos_y: Math.round(s.pos_y),
      })),
      edges: detail.edges.map((e) => ({
        id: e.id,
        from_step: e.from_step,
        to_step: e.to_step ?? "",
        on_outcome: e.on_outcome,
        set_state: e.set_state ?? "",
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
      trigger_state: d.trigger_state,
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
        enter_state: s.enter_state,
        is_entry: s.is_entry,
        pos_x: Math.round(s.pos_x),
        pos_y: Math.round(s.pos_y),
      })),
      edges: d.edges.map((e) => ({
        from_step: e.from_step,
        to_step: e.to_step,
        on_outcome: e.on_outcome,
        set_state: e.set_state,
        label: e.label,
        max_traversals: e.max_traversals.trim(),
      })),
    });
  }

  // Server state
  let workflows = $state<WorkflowDetail[]>([]);
  let workflowRuns = $state<WorkflowRun[]>([]);
  let wfRunDetail = $state<WorkflowRunDetail | null>(null);
  let fetchedRunWorkflow = $state<WorkflowDetail | null>(null);
  let issueComments = $state<Record<number, Comment>>({});

  // Editor state
  const initialDraft = makeNewWorkflow();
  let draft = $state<DraftWorkflow>(initialDraft);
  let lastSavedSnapshot = $state<string>(draftSnapshot(initialDraft));
  let selectedStepKey = $state<string>("implement");
  let startIssueId = $state("");
  let runScope = $state<"workflow" | "all">("all");
  let signalComment = $state("");
  let confirmDelete = $state(false);
  let confirmSwitchWorkflow = $state(false);

  // Add Edge form state
  let newEdgeFrom = $state("implement");
  let newEdgeTo = $state("");
  let newEdgeOutcome = $state<RunOutcome>("done");
  let newEdgeSetState = $state<IssueState | "">("");
  let newEdgeLabel = $state("");
  let newEdgeMax = $state("");

  // UI feedback
  let loading = $state(false);
  let saving = $state(false);
  let signaling = $state(false);
  let error = $state("");
  let notice = $state("");

  // Dragging state
  let draggingKey = $state<string | null>(null);
  let dragOriginX = 0;
  let dragOriginY = 0;
  let dragStartClientX = 0;
  let dragStartClientY = 0;

  // Imperative refs for context menu & edge pill focus (non-$state to avoid mutation warnings)
  let stepNameInput: HTMLInputElement | undefined = undefined;
  let newEdgeToSelect: HTMLSelectElement | undefined = undefined;
  let edgeMaxInputs: Record<number, HTMLInputElement | undefined> = {};

  const activeIssues = $derived(issues.filter((i) => !i.archived_at));

  const selectedStepIndex = $derived(
    draft.steps.findIndex((s) => s.step_key === selectedStepKey),
  );

  const selectedStep = $derived(
    selectedStepIndex >= 0 ? draft.steps[selectedStepIndex] : draft.steps[0] ?? null,
  );

  const visibleRuns = $derived(
    runScope === "workflow" && draft.id
      ? workflowRuns.filter((r) => r.workflow_id === draft.id)
      : workflowRuns,
  );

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

  const canvasBounds = $derived.by(() => {
    let maxX = 820;
    let maxY = 390;
    for (const step of canvasDraft.steps) {
      if (step.pos_x + NODE_WIDTH + 140 > maxX) {
        maxX = step.pos_x + NODE_WIDTH + 140;
      }
      if (step.pos_y + NODE_HEIGHT + 120 > maxY) {
        maxY = step.pos_y + NODE_HEIGHT + 120;
      }
    }
    return { width: maxX, height: maxY };
  });

  function stepByKey(key: string): DraftStep | undefined {
    return draft.steps.find((s) => s.step_key === key);
  }

  function canvasStepByKey(key: string): DraftStep | undefined {
    return canvasDraft.steps.find((s) => s.step_key === key);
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

  const computedEdges = $derived.by((): ComputedEdge[] => {
    const pairCounts = new Map<string, number>();
    const pairSeen = new Map<string, number>();
    const terminalCounts = new Map<string, number>();
    const terminalSeen = new Map<string, number>();

    for (const edge of canvasDraft.edges) {
      if (!edge.to_step) {
        terminalCounts.set(
          edge.from_step,
          (terminalCounts.get(edge.from_step) ?? 0) + 1,
        );
      } else {
        const key = `${edge.from_step}->${edge.to_step}`;
        pairCounts.set(key, (pairCounts.get(key) ?? 0) + 1);
      }
    }

    const result: ComputedEdge[] = [];
    for (let index = 0; index < canvasDraft.edges.length; index++) {
      const edge = canvasDraft.edges[index];
      const from = canvasStepByKey(edge.from_step);
      if (!from) continue;

      const usedCount = edgeUsedCount(edge);
      const maxCount = parseMaxTraversals(edge.max_traversals);
      const traversed = activeRunForCanvas !== null && usedCount > 0;
      const exhausted =
        maxCount !== null && activeRunForCanvas !== null && usedCount >= maxCount;
      const limitLabel =
        maxCount !== null
          ? activeRunForCanvas
            ? `${usedCount}/${maxCount}`
            : `max ${maxCount}`
          : traversed
            ? `×${usedCount}`
            : null;

      let colorClass = "default";
      let markerId = "wf-arrow-default";
      if (edge.on_outcome === "changes_requested") {
        colorClass = "changes_requested";
        markerId = "wf-arrow-handoff";
      } else if (edge.on_outcome === "failed") {
        colorClass = "failed";
        markerId = "wf-arrow-failed";
      } else if (edge.on_outcome === "approved" || edge.on_outcome === "done") {
        colorClass = edge.on_outcome;
        markerId = "wf-arrow-active";
      }

      if (!edge.to_step) {
        const tTotal = terminalCounts.get(edge.from_step) ?? 1;
        const tIdx = terminalSeen.get(edge.from_step) ?? 0;
        terminalSeen.set(edge.from_step, tIdx + 1);

        const isHandoffStyle = edge.on_outcome === "changes_requested";
        const limitClass = exhausted
          ? "exhausted"
          : traversed
            ? isHandoffStyle
              ? "handoff"
              : "active"
            : activeRunForCanvas && maxCount !== null
              ? "idle"
              : "";

        const x1 = from.pos_x + NODE_WIDTH;
        const y1 = from.pos_y + NODE_HEIGHT / 2 + (tIdx - (tTotal - 1) / 2) * 18;
        const tx = x1 + 88;
        const ty = from.pos_y + NODE_HEIGHT / 2 + (tIdx - (tTotal - 1) / 2) * 44;
        const c1x = x1 + 36;
        const c2x = tx - 36;
        const path = `M ${x1} ${y1} C ${c1x} ${y1}, ${c2x} ${ty}, ${tx} ${ty}`;
        result.push({
          index,
          edge,
          path,
          labelX: (x1 + tx) / 2,
          labelY: (y1 + ty) / 2 - 14,
          isLoopBack: false,
          markerId,
          colorClass,
          terminalX: tx + 6,
          terminalY: ty - 12,
          usedCount,
          maxCount,
          limitLabel,
          limitClass,
          traversed,
          exhausted,
        });
        continue;
      }

      const to = canvasStepByKey(edge.to_step);
      if (!to) continue;

      const pairKey = `${edge.from_step}->${edge.to_step}`;
      const total = pairCounts.get(pairKey) ?? 1;
      const seen = pairSeen.get(pairKey) ?? 0;
      pairSeen.set(pairKey, seen + 1);
      const offset = (seen - (total - 1) / 2) * 24;

      if (edge.from_step === edge.to_step) {
        // Self-loop over the top of the node
        const x1 = from.pos_x + NODE_WIDTH * 0.72;
        const x2 = from.pos_x + NODE_WIDTH * 0.28;
        const y = from.pos_y;
        const arch = 54 + seen * 22;
        const path = `M ${x1} ${y} C ${x1} ${y - arch}, ${x2} ${y - arch}, ${x2} ${y - 2}`;
        const limitClass = exhausted
          ? "exhausted"
          : traversed
            ? "handoff"
            : activeRunForCanvas && maxCount !== null
              ? "idle"
              : "";
        result.push({
          index,
          edge,
          path,
          labelX: from.pos_x + NODE_WIDTH / 2,
          labelY: y - arch * 0.78,
          isLoopBack: true,
          markerId:
            edge.on_outcome === "failed" ? "wf-arrow-failed" : "wf-arrow-handoff",
          colorClass:
            edge.on_outcome === "failed" ? "failed" : "changes_requested",
          terminalX: null,
          terminalY: null,
          usedCount,
          maxCount,
          limitLabel,
          limitClass,
          traversed,
          exhausted,
        });
        continue;
      }

      const isLoopBack =
        to.pos_x <= from.pos_x || edge.on_outcome === "changes_requested";

      if (isLoopBack) {
        const x1 = from.pos_x + NODE_WIDTH / 2 + offset * 0.6;
        const y1 = from.pos_y + NODE_HEIGHT;
        const x2 = to.pos_x + NODE_WIDTH / 2 + offset * 0.6;
        const y2 = to.pos_y + NODE_HEIGHT + 2;
        const drop = 56 + seen * 26 + Math.min(40, Math.abs(from.pos_x - to.pos_x) * 0.08);
        const lowY = Math.max(y1, y2) + drop;
        const path = `M ${x1} ${y1} C ${x1} ${lowY}, ${x2} ${lowY}, ${x2} ${y2}`;
        const limitClass = exhausted
          ? "exhausted"
          : traversed
            ? "handoff"
            : activeRunForCanvas && maxCount !== null
              ? "idle"
              : "";
        result.push({
          index,
          edge,
          path,
          labelX: (x1 + x2) / 2,
          labelY: lowY - 22,
          isLoopBack: true,
          markerId:
            edge.on_outcome === "failed" ? "wf-arrow-failed" : "wf-arrow-handoff",
          colorClass:
            edge.on_outcome === "failed" ? "failed" : "changes_requested",
          terminalX: null,
          terminalY: null,
          usedCount,
          maxCount,
          limitLabel,
          limitClass,
          traversed,
          exhausted,
        });
      } else {
        const x1 = from.pos_x + NODE_WIDTH;
        const y1 = from.pos_y + NODE_HEIGHT / 2 + offset;
        const x2 = to.pos_x - 2;
        const y2 = to.pos_y + NODE_HEIGHT / 2 + offset;
        const dx = Math.max(48, Math.abs(x2 - x1) * 0.45);
        const path = `M ${x1} ${y1} C ${x1 + dx} ${y1}, ${x2 - dx} ${y2}, ${x2} ${y2}`;
        const limitClass = exhausted
          ? "exhausted"
          : traversed
            ? "active"
            : activeRunForCanvas && maxCount !== null
              ? "idle"
              : "";
        result.push({
          index,
          edge,
          path,
          labelX: (x1 + x2) / 2,
          labelY: (y1 + y2) / 2 - 14,
          isLoopBack: false,
          markerId: traversed && edge.on_outcome !== "failed" ? "wf-arrow-active" : markerId,
          colorClass: traversed && colorClass === "default" ? "active" : colorClass,
          terminalX: null,
          terminalY: null,
          usedCount,
          maxCount,
          limitLabel,
          limitClass,
          traversed,
          exhausted,
        });
      }
    }
    return result;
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

  function applyDraft(next: DraftWorkflow): void {
    draft = next;
    lastSavedSnapshot = draftSnapshot(next);
    confirmSwitchWorkflow = false;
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
    error = "";
    notice = "";
    if (id === "__new__") {
      applyDraft(makeNewWorkflow());
      lastSyncedWfId = null;
      onSelectWorkflow?.(null);
      return;
    }
    const found = findWorkflowDetail(id);
    if (found) {
      applyDraft(detailToDraft(found));
      lastSyncedWfId = found.workflow.id;
      onSelectWorkflow?.(found.workflow.id);
    }
  }

  function startNewWorkflow(): void {
    confirmDelete = false;
    error = "";
    notice = "";
    applyDraft(makeNewWorkflow());
    selectedStepKey = "implement";
    newEdgeFrom = "implement";
    newEdgeTo = "";
    lastSyncedWfId = null;
    onSelectWorkflow?.(null);
  }

  function resetInspectedRunState(): void {
    wfRunDetail = null;
    fetchedRunWorkflow = null;
    issueComments = {};
    signalComment = "";
    confirmSwitchWorkflow = false;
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
      issueId: null,
      workflowId: null,
      workflowRunId: runId,
    });
    try {
      await navigator.clipboard.writeText(url);
      notice = `Copied link: ${url}`;
    } catch {
      error = "Could not copy link to clipboard.";
    }
  }

  function switchEditorToRunWorkflow(): void {
    if (!inspectedWorkflowDetail) return;
    if (!workflows.some((w) => w.workflow.id === inspectedWorkflowDetail.workflow.id)) {
      workflows = [...workflows, inspectedWorkflowDetail];
    }
    applyDraft(detailToDraft(inspectedWorkflowDetail));
    lastSyncedWfId = inspectedWorkflowDetail.workflow.id;
    confirmDelete = false;
    confirmSwitchWorkflow = false;
    notice = `Loaded workflow "${inspectedWorkflowDetail.workflow.name}".`;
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
    error = "";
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
      if (!startIssueId && activeIssues.length > 0) {
        startIssueId = activeIssues[0].id;
      }
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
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
      error = err instanceof Error ? err.message : String(err);
    }
  }

  async function loadWorkflowRun(runId: string): Promise<void> {
    error = "";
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
          `/issues/${detail.workflow_run.issue_id}/comments`,
        );
        for (const c of comments) {
          commentMap[c.id] = c;
        }
      } catch {
        // Comments are supplemental; keep run detail visible if unavailable.
      }
      issueComments = commentMap;
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    }
  }

  async function selectWorkflowRun(runId: string): Promise<void> {
    lastSyncedRunId = runId;
    onSelectWorkflowRun?.(runId);
    await loadWorkflowRun(runId);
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
          if (!wfRunDetail && draft.id === null && workflows.length > 0) {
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
      error = "Workflow name is required.";
      return;
    }
    if (draft.steps.length === 0) {
      error = "Add at least one step before saving.";
      return;
    }

    const keys = new Set<string>();
    for (const s of draft.steps) {
      const k = s.step_key.trim();
      if (!k) {
        error = "Every step must have a step_key.";
        return;
      }
      if (keys.has(k)) {
        error = `Duplicate step_key "${k}".`;
        return;
      }
      keys.add(k);
      if (s.step_kind === "agent" && !s.agent_name.trim()) {
        error = `Agent step "${k}" requires an agent name (or switch it to Built-in Check / Wait Gate / Sub-Workflow).`;
        return;
      }
      if (s.step_kind === "sub_workflow" && !s.sub_workflow_id) {
        error = `Sub-workflow step "${k}" requires a target workflow.`;
        return;
      }
    }

    const budgetRaw = draft.budget_usd.trim();
    const budgetUsd =
      budgetRaw === "" ? null : Number(budgetRaw);
    if (budgetUsd !== null && (!Number.isFinite(budgetUsd) || budgetUsd < 0)) {
      error = "Budget USD must be a non-negative number.";
      return;
    }

    const payload = {
      name,
      description: draft.description.trim(),
      enabled: draft.enabled,
      project_id: draft.project_id || null,
      trigger_state: draft.trigger_state || null,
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
        enter_state: s.enter_state || null,
        is_entry: s.is_entry,
        pos_x: Math.round(s.pos_x),
        pos_y: Math.round(s.pos_y),
      })),
      edges: draft.edges.map((e) => ({
        from_step: e.from_step,
        to_step: e.to_step || null,
        on_outcome: e.on_outcome,
        set_state: e.set_state || null,
        label: e.label.trim(),
        max_traversals: parseMaxTraversals(e.max_traversals),
      })),
    };

    saving = true;
    error = "";
    notice = "";
    const wasNew = draft.id === null;
    try {
      const saved = draft.id
        ? await api<WorkflowDetail>("PUT", `/workflows/${draft.id}`, payload)
        : await api<WorkflowDetail>("POST", "/workflows", payload);
      applyDraft(detailToDraft(saved));
      workflows = workflows.some((w) => w.workflow.id === saved.workflow.id)
        ? workflows.map((w) => (w.workflow.id === saved.workflow.id ? saved : w))
        : [...workflows, saved];
      if (wasNew && !wfRunDetail) {
        lastSyncedWfId = saved.workflow.id;
        onSelectWorkflow?.(saved.workflow.id);
      }
      notice = `Saved workflow "${saved.workflow.name}".`;
      onWorkflowsChanged();
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    } finally {
      saving = false;
    }
  }

  async function deleteWorkflow(): Promise<void> {
    if (!draft.id) return;
    error = "";
    notice = "";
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
      notice = `Deleted workflow "${removedName}".`;
      onWorkflowsChanged();
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    }
  }

  async function startOnIssue(): Promise<void> {
    if (!draft.id) {
      error = "Save this workflow before starting it on an issue.";
      return;
    }
    if (!startIssueId) {
      error = "Choose an issue to start this workflow on.";
      return;
    }
    error = "";
    notice = "";
    try {
      const result = await api<{ workflow_run: WorkflowRun; run: Run | null }>(
        "POST",
        `/workflows/${draft.id}/start`,
        { issue_id: startIssueId },
      );
      workflowRuns = [
        result.workflow_run,
        ...workflowRuns.filter((r) => r.id !== result.workflow_run.id),
      ];
      await selectWorkflowRun(result.workflow_run.id);
      notice = `Started "${draft.name}" on ${startIssueId}.`;
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    }
  }

  async function signalGate(outcome: RunOutcome): Promise<void> {
    if (!wfRunDetail) return;
    signaling = true;
    error = "";
    notice = "";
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
      notice = `Signaled gate with "${outcome}".`;
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    } finally {
      signaling = false;
    }
  }

  async function resumeWorkflowRun(runId: string): Promise<void> {
    error = "";
    notice = "";
    try {
      const res = await api<{ workflow_run: WorkflowRun; run: Run | null }>(
        "POST",
        `/workflow-runs/${runId}/resume`,
      );
      workflowRuns = workflowRuns.map((r) =>
        r.id === res.workflow_run.id ? res.workflow_run : r,
      );
      await loadWorkflowRun(res.workflow_run.id);
      notice = "Resumed workflow run.";
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    }
  }

  async function cancelWorkflowRun(runId: string): Promise<void> {
    error = "";
    notice = "";
    try {
      const updated = await api<WorkflowRun>(
        "POST",
        `/workflow-runs/${runId}/cancel`,
      );
      workflowRuns = workflowRuns.map((r) => (r.id === updated.id ? updated : r));
      await loadWorkflowRun(updated.id);
      notice = "Canceled workflow run.";
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    }
  }

  // ---------------------------------------------------------------------------
  // Step & edge editing helpers
  // ---------------------------------------------------------------------------
  function addStep(): void {
    let n = draft.steps.length + 1;
    let key = `step_${n}`;
    const existing = new Set(draft.steps.map((s) => s.step_key));
    while (existing.has(key)) {
      n += 1;
      key = `step_${n}`;
    }
    const maxX = draft.steps.reduce((acc, s) => Math.max(acc, s.pos_x), 40);
    draft.steps.push({
      step_key: key,
      name: `Step ${n}`,
      step_kind: "agent",
      check_kind: null,
      sub_workflow_id: "",
      agent_name: "builder",
      prompt_template: "Process {{issue.id}}: {{issue.title}}",
      enter_state: "",
      is_entry: draft.steps.length === 0,
      pos_x: maxX + 260,
      pos_y: 120,
    });
    selectedStepKey = key;
  }

  function addCheckStep(): void {
    let n = draft.steps.length + 1;
    let key = `check_${n}`;
    const existing = new Set(draft.steps.map((s) => s.step_key));
    while (existing.has(key)) {
      n += 1;
      key = `check_${n}`;
    }
    const maxX = draft.steps.reduce((acc, s) => Math.max(acc, s.pos_x), 40);
    draft.steps.push({
      step_key: key,
      name: "Check PR",
      step_kind: "check",
      check_kind: "has_pr",
      sub_workflow_id: "",
      agent_name: "",
      prompt_template: "",
      enter_state: "",
      is_entry: draft.steps.length === 0,
      pos_x: maxX + 260,
      pos_y: 120,
    });
    selectedStepKey = key;
  }

  function removeStep(stepKey: string): void {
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
    for (const s of draft.steps) {
      s.is_entry = s.step_key === stepKey;
    }
  }

  function setStepKind(stepKey: string, kind: StepKind): void {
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
    if (!newEdgeFrom) return;
    draft.edges.push({
      from_step: newEdgeFrom,
      to_step: newEdgeTo,
      on_outcome: newEdgeOutcome,
      set_state: newEdgeSetState,
      label: newEdgeLabel.trim(),
      max_traversals: newEdgeMax.trim(),
    });
    newEdgeLabel = "";
    newEdgeMax = "";
  }

  function removeEdge(index: number): void {
    draft.edges = draft.edges.filter((_, idx) => idx !== index);
  }

  function updateEdgeMax(index: number, raw: string): void {
    const edge = draft.edges[index];
    if (!edge) return;
    edge.max_traversals = raw;
  }

  function focusEdgeMaxInput(index: number): void {
    const input = edgeMaxInputs[index];
    if (input) {
      input.scrollIntoView({ behavior: "smooth", block: "center" });
      input.focus();
      input.select();
    }
  }

  function openNodeMenu(event: MouseEvent, step: DraftStep): void {
    if (showingReadOnlyRunPreview) return;
    selectedStepKey = step.step_key;
    openContextMenu(event, step.name || step.step_key, [
      {
        label: "Edit Step",
        action: () => {
          selectedStepKey = step.step_key;
          stepNameInput?.scrollIntoView({ behavior: "smooth", block: "center" });
          stepNameInput?.focus();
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
        label: "Set as Entry Step",
        disabled: step.is_entry,
        action: () => setEntryStep(step.step_key),
      },
      {
        label: "Add Outgoing Edge from Here",
        action: () => {
          newEdgeFrom = step.step_key;
          newEdgeToSelect?.scrollIntoView({
            behavior: "smooth",
            block: "center",
          });
          newEdgeToSelect?.focus();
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
  // Pointer dragging for canvas nodes
  // ---------------------------------------------------------------------------
  function onNodePointerDown(event: PointerEvent, step: DraftStep): void {
    if (showingReadOnlyRunPreview) return;
    if (event.button !== 0) return;
    const target = event.target as HTMLElement | null;
    if (target?.closest("button, input, select, textarea")) return;

    selectedStepKey = step.step_key;
    draggingKey = step.step_key;
    dragOriginX = step.pos_x;
    dragOriginY = step.pos_y;
    dragStartClientX = event.clientX;
    dragStartClientY = event.clientY;
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
  }

  function onNodePointerMove(event: PointerEvent, step: DraftStep): void {
    if (draggingKey !== step.step_key) return;
    const dx = event.clientX - dragStartClientX;
    const dy = event.clientY - dragStartClientY;
    step.pos_x = Math.max(12, Math.round(dragOriginX + dx));
    step.pos_y = Math.max(12, Math.round(dragOriginY + dy));
  }

  function onNodePointerUp(event: PointerEvent, step: DraftStep): void {
    if (draggingKey !== step.step_key) return;
    draggingKey = null;
    const el = event.currentTarget as HTMLElement;
    if (el.hasPointerCapture(event.pointerId)) {
      el.releasePointerCapture(event.pointerId);
    }
  }
</script>

<div class="view">
  {#if error}
    <div class="error" role="alert">{error}</div>
  {/if}
  {#if notice}
    <div class="notice">{notice}</div>
  {/if}

  <!-- Toolbar -->
  <div class="panel wf-toolbar">
    <div class="between" style="gap: 10px;">
      <div class="row" style="gap: 8px;">
        <select
          aria-label="Select workflow"
          value={draft.id ?? "__new__"}
          onchange={(e) => selectWorkflow(e.currentTarget.value)}
        >
          {#if draft.id === null}
            <option value="__new__">{draft.name || "New workflow"} (unsaved)</option>
          {/if}
          {#each workflows as wf (wf.workflow.id)}
            <option value={wf.workflow.id}>{wf.workflow.name}</option>
          {/each}
        </select>
        <button onclick={startNewWorkflow}>+ New Workflow</button>
        <button class="primary" onclick={saveWorkflow} disabled={saving}>
          {saving ? "Saving…" : "Save Workflow"}
        </button>
        {#if draft.id}
          {#if confirmDelete}
            <span class="meta" style="color: var(--danger-text);">Delete?</span>
            <button class="small danger" onclick={deleteWorkflow}>Confirm</button>
            <button
              class="small"
              onclick={() => {
                confirmDelete = false;
              }}
            >
              Cancel
            </button>
          {:else}
            <button
              class="danger"
              onclick={() => {
                confirmDelete = true;
              }}
            >
              Delete
            </button>
          {/if}
        {/if}
      </div>

      <div class="row" style="gap: 8px;">
        <select
          aria-label="Issue to start workflow on"
          bind:value={startIssueId}
          style="max-width: 260px;"
        >
          {#if activeIssues.length === 0}
            <option value="">No active issues</option>
          {:else}
            {#each activeIssues as issue (issue.id)}
              <option value={issue.id}>{issue.id} · {issue.title}</option>
            {/each}
          {/if}
        </select>
        <button
          class="ok"
          onclick={startOnIssue}
          disabled={!draft.id || !startIssueId}
        >
          Start on Issue
        </button>
      </div>
    </div>
  </div>

  <div class="workflows-layout">
    <!-- Left column: Settings + Canvas + Step & Edge Editors -->
    <div class="stack" style="gap: 14px; min-width: 0;">
      <!-- Settings bar -->
      <details class="panel fold" open={draft.id === null}>
        <summary>Workflow settings · {draft.enabled ? "Enabled" : "Disabled"} · {draft.trigger_state || "Manual / trigger only"}</summary>
        <div class="row" style="margin-top: 10px; gap: 10px; align-items: flex-end;">
          <label class="field" style="flex: 2; min-width: 160px;">
            <span>Name</span>
            <input type="text" bind:value={draft.name} placeholder="Workflow name" />
          </label>
          <label class="field" style="min-width: 130px;">
            <span>Trigger state</span>
            <select bind:value={draft.trigger_state}>
              <option value="">Manual / trigger only</option>
              {#each ISSUE_STATES as st (st)}
                <option value={st}>{st}</option>
              {/each}
            </select>
          </label>
          <label class="field" style="min-width: 130px;">
            <span>Project scope</span>
            <select bind:value={draft.project_id}>
              <option value="">Any project</option>
              {#each projects as proj (proj.id)}
                <option value={proj.id}>{proj.name}</option>
              {/each}
            </select>
          </label>
          <label class="field" style="width: 86px;">
            <span>Max loops</span>
            <input type="number" min="1" step="1" bind:value={draft.max_loops} />
          </label>
          <label class="field" style="width: 112px;">
            <span>Budget USD</span>
            <input
              type="number"
              min="0"
              step="0.01"
              bind:value={draft.budget_usd}
              placeholder="unlimited"
            />
          </label>
          <label class="switch" style="padding-bottom: 7px;">
            <input type="checkbox" bind:checked={draft.enabled} />
            <span class="switch-track"></span>
            <span>{draft.enabled ? "Enabled" : "Disabled"}</span>
          </label>
        </div>
      </details>

      <!-- Visual SVG + HTML Node-Graph Canvas -->
      <div class="wf-canvas-panel">
        {#if wfRunDetail}
          {@const wr = wfRunDetail.workflow_run}
          {@const isPaused =
            wr.status === "paused_max_loops" || wr.status === "paused_budget"}
          {@const isCancelable =
            wr.status === "running" || wr.status === "waiting" || isPaused}
          <div
            class="wf-run-banner status-{wr.status}"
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
                    title="Your unsaved draft edits are kept in the editor below"
                  >
                    Read-only preview
                  </span>
                {/if}
              </div>
              <div class="row" style="gap: 6px;">
                {#if showingReadOnlyRunPreview}
                  {#if confirmSwitchWorkflow}
                    <span class="meta" style="color: var(--danger-text);">Discard draft?</span>
                    <button
                      class="small danger"
                      onclick={switchEditorToRunWorkflow}
                    >
                      Discard &amp; switch
                    </button>
                    <button
                      class="small"
                      onclick={() => {
                        confirmSwitchWorkflow = false;
                      }}
                    >
                      Cancel
                    </button>
                  {:else}
                    <button
                      class="small"
                      onclick={() => {
                        confirmSwitchWorkflow = true;
                      }}
                    >
                      Edit workflow
                    </button>
                  {/if}
                {/if}
                {#if isPaused}
                  <button
                    class="small ok"
                    onclick={() => resumeWorkflowRun(wr.id)}
                  >
                    Resume
                  </button>
                {/if}
                {#if isCancelable}
                  <button
                    class="small danger"
                    onclick={() => cancelWorkflowRun(wr.id)}
                  >
                    Cancel
                  </button>
                {/if}
                <button
                  class="small"
                  onclick={() => copyRunLink(wr.id)}
                >
                  Copy Link
                </button>
                <button class="small ghost" onclick={clearInspectedRun}>
                  Clear run
                </button>
              </div>
            </div>

            <div class="row meta mono" style="gap: 10px;">
              <button
                class="small ghost mono"
                style="padding: 1px 6px; color: var(--info-text);"
                onclick={() => onOpenIssue(wr.issue_id)}
              >
                {wr.issue_id}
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
                  bind:value={signalComment}
                  placeholder="Optional feedback comment…"
                />
                <div class="row" style="gap: 6px; flex-wrap: nowrap;">
                  <button
                    class="small ok"
                    disabled={signaling}
                    onclick={() => signalGate("approved")}
                  >
                    Approve
                  </button>
                  <button
                    class="small warn"
                    disabled={signaling}
                    onclick={() => signalGate("changes_requested")}
                  >
                    Request changes
                  </button>
                  <button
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

        <section
          class="canvas-shell wf-canvas"
          class:has-banner={Boolean(wfRunDetail)}
          class:wf-canvas-readonly={showingReadOnlyRunPreview}
          aria-label={showingReadOnlyRunPreview
            ? "Read-only workflow run graph preview"
            : "Workflow graph canvas"}
        >
          <div
            class="canvas-inner"
            style="width: {canvasBounds.width}px; height: {canvasBounds.height}px;"
          >
            <svg
              class="canvas-edges"
              width={canvasBounds.width}
              height={canvasBounds.height}
              viewBox="0 0 {canvasBounds.width} {canvasBounds.height}"
            >
              <defs>
                <marker
                  id="wf-arrow-default"
                  viewBox="0 0 10 10"
                  refX="8"
                  refY="5"
                  markerWidth="6"
                  markerHeight="6"
                  orient="auto-start-reverse"
                >
                  <path d="M 0 1.5 L 8.5 5 L 0 8.5 z" fill="var(--edge-default)" />
                </marker>
                <marker
                  id="wf-arrow-active"
                  viewBox="0 0 10 10"
                  refX="8"
                  refY="5"
                  markerWidth="6"
                  markerHeight="6"
                  orient="auto-start-reverse"
                >
                  <path d="M 0 1.5 L 8.5 5 L 0 8.5 z" fill="var(--edge-active)" />
                </marker>
                <marker
                  id="wf-arrow-handoff"
                  viewBox="0 0 10 10"
                  refX="8"
                  refY="5"
                  markerWidth="6"
                  markerHeight="6"
                  orient="auto-start-reverse"
                >
                  <path d="M 0 1.5 L 8.5 5 L 0 8.5 z" fill="var(--edge-handoff)" />
                </marker>
                <marker
                  id="wf-arrow-failed"
                  viewBox="0 0 10 10"
                  refX="8"
                  refY="5"
                  markerWidth="6"
                  markerHeight="6"
                  orient="auto-start-reverse"
                >
                  <path d="M 0 1.5 L 8.5 5 L 0 8.5 z" fill="var(--danger-text)" />
                </marker>
              </defs>

              {#each computedEdges as ce (ce.index)}
                <path
                  class="edge-path {ce.colorClass}"
                  class:traversed={ce.traversed}
                  class:dimmed={hasAnyTraversedEdge && !ce.traversed}
                  d={ce.path}
                  marker-end="url(#{ce.markerId})"
                />
                {@const primaryText = ce.edge.label || ce.edge.on_outcome}
                {@const primaryW = Math.max(48, primaryText.length * 6.5 + 14)}
                {@const limitW = ce.limitLabel
                  ? Math.max(38, ce.limitLabel.length * 6.5 + 12)
                  : 0}
                {@const totalW = ce.limitLabel ? primaryW + limitW + 4 : primaryW}
                {@const startX = ce.labelX - totalW / 2}
                {#if showingReadOnlyRunPreview}
                  <g
                    class="edge-pill-group readonly"
                    class:dimmed={hasAnyTraversedEdge && !ce.traversed}
                  >
                    <rect
                      class="edge-label-bg"
                      x={startX}
                      y={ce.labelY - 10}
                      width={primaryW}
                      height={20}
                      rx="10"
                    />
                    <text
                      class="edge-label-text"
                      x={startX + primaryW / 2}
                      y={ce.labelY}
                    >
                      {primaryText}
                    </text>
                    {#if ce.limitLabel}
                      <rect
                        class="edge-limit-bg {ce.limitClass}"
                        x={startX + primaryW + 4}
                        y={ce.labelY - 10}
                        width={limitW}
                        height={20}
                        rx="10"
                      />
                      <text
                        class="edge-limit-text {ce.limitClass}"
                        x={startX + primaryW + 4 + limitW / 2}
                        y={ce.labelY}
                      >
                        {ce.limitLabel}
                      </text>
                    {/if}
                  </g>
                {:else}
                  <g
                    class="edge-pill-group"
                    class:dimmed={hasAnyTraversedEdge && !ce.traversed}
                    role="button"
                    tabindex="0"
                    aria-label="Edit edge {primaryText} max traversals"
                    onclick={() => focusEdgeMaxInput(ce.index)}
                    onkeydown={(e) => {
                      if (e.key === "Enter" || e.key === " ") {
                        e.preventDefault();
                        focusEdgeMaxInput(ce.index);
                      }
                    }}
                  >
                    <title>Click to edit max traversals</title>
                    <rect
                      class="edge-label-bg"
                      x={startX}
                      y={ce.labelY - 10}
                      width={primaryW}
                      height={20}
                      rx="10"
                    />
                    <text
                      class="edge-label-text"
                      x={startX + primaryW / 2}
                      y={ce.labelY}
                    >
                      {primaryText}
                    </text>
                    {#if ce.limitLabel}
                      <rect
                        class="edge-limit-bg {ce.limitClass}"
                        x={startX + primaryW + 4}
                        y={ce.labelY - 10}
                        width={limitW}
                        height={20}
                        rx="10"
                      />
                      <text
                        class="edge-limit-text {ce.limitClass}"
                        x={startX + primaryW + 4 + limitW / 2}
                        y={ce.labelY}
                      >
                        {ce.limitLabel}
                      </text>
                    {/if}
                  </g>
                {/if}
              {/each}
            </svg>

            <!-- Terminal Finish badges -->
            {#each computedEdges as ce (ce.index)}
              {#if ce.terminalX !== null && ce.terminalY !== null}
                <div
                  class="wf-terminal"
                  style="left: {ce.terminalX}px; top: {ce.terminalY}px;"
                >
                  Finish
                </div>
              {/if}
            {/each}

            <!-- Step nodes -->
            {#each canvasDraft.steps as step, idx (idx)}
              {@const runState = stepVisualState(step.step_key)}
              {@const metrics = stepMetrics(step.step_key)}
              <div
                class="wf-node {runState ? runState.className : ''}"
                class:selected={!showingReadOnlyRunPreview &&
                  selectedStepKey === step.step_key}
                class:dragging={draggingKey === step.step_key}
                class:gate-step={step.step_kind === "wait"}
                class:check-step={step.step_kind === "check"}
                class:subworkflow-step={step.step_kind === "sub_workflow"}
                role="group"
                aria-label={step.name || step.step_key}
                style="left: {step.pos_x}px; top: {step.pos_y}px;"
                onpointerdown={(e) => onNodePointerDown(e, step)}
                onpointermove={(e) => onNodePointerMove(e, step)}
                onpointerup={(e) => onNodePointerUp(e, step)}
                onpointercancel={(e) => onNodePointerUp(e, step)}
                oncontextmenu={(e) => openNodeMenu(e, step)}
              >
                <div class="wf-node-head">
                  <span class="meta mono">{step.step_key}</span>
                  <div class="row" style="gap: 4px; flex-wrap: nowrap;">
                    {#if step.is_entry}
                      <span class="pill info">entry</span>
                    {/if}
                    {#if step.step_kind === "wait"}
                      <span class="pill warn">GATE</span>
                    {:else if step.step_kind === "check"}
                      <span class="pill ok">CHECK · $0</span>
                    {:else if step.step_kind === "sub_workflow"}
                      <span class="pill accent">SUB-WF</span>
                    {/if}
                    {#if runState}
                      <span class="pill {runState.badgeClass}">{runState.badge}</span>
                    {/if}
                  </div>
                </div>

                <div class="wf-node-title">{step.name || step.step_key}</div>
                {#if step.step_kind === "check"}
                  <div class="meta" style="color: var(--ok-text); font-weight: 500;">
                    {checkPresetLabel(step.check_kind)}
                  </div>
                  {#if step.enter_state}
                    <div class="meta mono">→ {step.enter_state}</div>
                  {/if}
                {:else if step.step_kind === "sub_workflow"}
                  <div class="meta" style="color: var(--purple-text); font-weight: 500;">
                    {step.sub_workflow_id
                      ? workflowName(step.sub_workflow_id)
                      : "Select target workflow"}
                  </div>
                  {#if step.enter_state}
                    <div class="meta mono">→ {step.enter_state}</div>
                  {/if}
                {:else}
                  <div class="meta mono">
                    {#if step.step_kind === "wait"}
                      Wait / Gate · $0
                    {:else}
                      {step.agent_name || "unassigned"}
                    {/if}
                    {#if step.enter_state}
                      · → {step.enter_state}
                    {/if}
                  </div>
                {/if}

                {#if metrics.attempts > 0}
                  <div class="wf-node-metrics">
                    <span class="pill mono">{formatTokens(metrics.tokens)} tok</span>
                    <span class="pill mono">{formatCost(metrics.cost)}</span>
                    {#if metrics.attempts > 1}
                      <span class="meta mono">×{metrics.attempts}</span>
                    {/if}
                  </div>
                {/if}
              </div>
            {/each}
          </div>
        </section>
      </div>

      <!-- Step Editor -->
      <section class="panel">
        <div class="between" style="margin-bottom: 10px;">
          <h2 style="margin-bottom: 0;">Step Editor</h2>
          <div class="row" style="gap: 6px;">
            <button class="small" onclick={addStep}>+ Add Step</button>
            <button class="small ok" onclick={addCheckStep}>+ Add Check</button>
            {#if selectedStep}
              <button
                class="small danger"
                disabled={draft.steps.length <= 1}
                onclick={() => removeStep(selectedStep.step_key)}
              >
                Remove Step
              </button>
            {/if}
          </div>
        </div>

        <div class="filter-pills" style="margin-bottom: 10px;">
          {#each draft.steps as step, idx (idx)}
            <button
              class="filter-pill"
              class:active={selectedStepKey === step.step_key}
              onclick={() => {
                selectedStepKey = step.step_key;
              }}
            >
              {step.step_key}
              {#if step.step_kind === "wait"}
                (gate)
              {:else if step.step_kind === "check"}
                (check)
              {:else if step.step_kind === "sub_workflow"}
                (sub-wf)
              {/if}
            </button>
          {/each}
        </div>

        {#if selectedStep}
          <div class="stack">
            <div class="grid-3">
              <label class="field">
                <span>Step key</span>
                <input
                  type="text"
                  class="mono"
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
                  bind:value={selectedStep.name}
                  bind:this={stepNameInput}
                />
              </label>
              <label class="field">
                <span>Step kind</span>
                <select
                  value={selectedStep.step_kind}
                  onchange={(e) =>
                    setStepKind(
                      selectedStep.step_key,
                      e.currentTarget.value as StepKind,
                    )}
                >
                  <option value="agent">Agent step</option>
                  <option value="check">Built-in Check ($0)</option>
                  <option value="wait">Wait / Gate ($0)</option>
                  <option value="sub_workflow">Sub-Workflow</option>
                </select>
              </label>
            </div>

            {#if selectedStep.step_kind === "check"}
              <label class="field">
                <span>Check preset</span>
                <select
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
                <select bind:value={selectedStep.sub_workflow_id}>
                  <option value="">Choose a workflow…</option>
                  {#each subWorkflowChoices as wf (wf.workflow.id)}
                    <option value={wf.workflow.id}>{wf.workflow.name}</option>
                  {/each}
                </select>
              </label>
            {/if}

            <div class="grid-3">
              <label class="field">
                <span>
                  {selectedStep.step_kind === "wait" ||
                  selectedStep.step_kind === "check" ||
                  selectedStep.step_kind === "sub_workflow"
                    ? "Agent name (optional)"
                    : "Agent name"}
                </span>
                <input
                  type="text"
                  class="mono"
                  bind:value={selectedStep.agent_name}
                  placeholder={selectedStep.step_kind === "check"
                    ? "Built-in ($0)"
                    : selectedStep.step_kind === "wait"
                      ? "optional (wait gate)"
                      : selectedStep.step_kind === "sub_workflow"
                        ? "optional (sub-workflow)"
                        : "builder"}
                />
              </label>
              <label class="field">
                <span>Enter state</span>
                <select bind:value={selectedStep.enter_state}>
                  <option value="">Keep state</option>
                  {#each ISSUE_STATES as st (st)}
                    <option value={st}>{st}</option>
                  {/each}
                </select>
              </label>
              <div class="field" style="justify-content: flex-end;">
                <label class="switch" style="padding: 6px 0;">
                  <input
                    type="checkbox"
                    checked={selectedStep.is_entry}
                    onchange={() => setEntryStep(selectedStep.step_key)}
                  />
                  <span class="switch-track"></span>
                  <span>Entry step</span>
                </label>
              </div>
            </div>

            <label class="field">
              <span>Prompt template</span>
              <textarea
                rows="3"
                bind:value={selectedStep.prompt_template}
                placeholder={"Instructions for {{issue.id}}: {{issue.title}}"}
              ></textarea>
            </label>
          </div>
        {/if}
      </section>

      <!-- Edges Editor -->
      <section class="panel">
        <h2 style="margin-bottom: 10px;">Edges Editor</h2>

        {#if draft.edges.length === 0}
          <p class="meta" style="margin: 0 0 10px;">No edges configured yet.</p>
        {:else}
          <div class="stack" style="gap: 6px; margin-bottom: 12px;">
            {#each draft.edges as edge, idx (idx)}
              {@const maxVal = parseMaxTraversals(edge.max_traversals)}
              {@const showEdgeStats =
                activeRunForCanvas !== null && !showingReadOnlyRunPreview}
              {@const usedVal = showEdgeStats ? edgeUsedCount(edge) : 0}
              {@const exhausted =
                maxVal !== null && showEdgeStats && usedVal >= maxVal}
              <div class="edge-row">
                <div class="row" style="gap: 6px; min-width: 0;">
                  <span class="mono" style="font-weight: 600;">{edge.from_step}</span>
                  <span class="meta">→</span>
                  <span class="mono" style="font-weight: 600;">
                    {edge.to_step || "Finish"}
                  </span>
                  <span class="pill {edge.on_outcome}">{edge.on_outcome}</span>
                  {#if edge.set_state}
                    <span class="pill">set: {edge.set_state}</span>
                  {/if}
                  {#if edge.label}
                    <span class="meta">"{edge.label}"</span>
                  {/if}
                  {#if showEdgeStats && maxVal !== null}
                    <span
                      class="pill mono"
                      class:bad={exhausted}
                      class:warn={!exhausted && edge.on_outcome === "changes_requested"}
                      class:info={!exhausted && edge.on_outcome !== "changes_requested" && usedVal > 0}
                    >
                      {usedVal}/{maxVal}
                    </span>
                  {:else if showEdgeStats && usedVal > 0}
                    <span
                      class="pill mono"
                      class:warn={edge.on_outcome === "changes_requested"}
                      class:info={edge.on_outcome !== "changes_requested"}
                    >
                      ×{usedVal}
                    </span>
                  {/if}
                </div>
                <div class="row" style="gap: 6px; flex-wrap: nowrap;">
                  <label class="edge-row-max">
                    <span>Max</span>
                    <input
                      type="number"
                      min="1"
                      step="1"
                      placeholder="∞"
                      class:exhausted={exhausted}
                      value={edge.max_traversals}
                      oninput={(e) => updateEdgeMax(idx, e.currentTarget.value)}
                      bind:this={edgeMaxInputs[idx]}
                    />
                  </label>
                  <button
                    class="small ghost"
                    aria-label="Remove edge"
                    onclick={() => removeEdge(idx)}
                  >
                    ×
                  </button>
                </div>
              </div>
            {/each}
          </div>
        {/if}

        <form class="stack section-divider" onsubmit={addEdge}>
          <div class="meta" style="font-weight: 600;">Add Edge</div>
          <div class="grid-3">
            <label class="field">
              <span>From step</span>
              <select bind:value={newEdgeFrom}>
                {#each draft.steps as s, idx (idx)}
                  <option value={s.step_key}>{s.step_key}</option>
                {/each}
              </select>
            </label>
            <label class="field">
              <span>To step</span>
              <select bind:value={newEdgeTo} bind:this={newEdgeToSelect}>
                <option value="">Finish (complete)</option>
                {#each draft.steps as s, idx (idx)}
                  <option value={s.step_key}>{s.step_key}</option>
                {/each}
              </select>
            </label>
            <label class="field">
              <span>On outcome</span>
              <select bind:value={newEdgeOutcome}>
                {#each OUTCOMES as oc (oc)}
                  <option value={oc}>{oc}</option>
                {/each}
              </select>
            </label>
          </div>
          <div class="grid-3">
            <label class="field">
              <span>Set state</span>
              <select bind:value={newEdgeSetState}>
                <option value="">Keep state</option>
                {#each ISSUE_STATES as st (st)}
                  <option value={st}>{st}</option>
                {/each}
              </select>
            </label>
            <label class="field">
              <span>Max traversals</span>
              <input
                type="number"
                min="1"
                step="1"
                bind:value={newEdgeMax}
                placeholder="∞"
              />
            </label>
            <label class="field">
              <span>Label (optional)</span>
              <input type="text" bind:value={newEdgeLabel} placeholder="retry" />
            </label>
          </div>
          <div class="row">
            <button type="submit" class="small">Add Edge</button>
          </div>
        </form>
      </section>
    </div>

    <!-- Right column: Live Workflow Runs Inspector -->
    <aside class="panel detail-sticky">
      <div class="between" style="margin-bottom: 10px;">
        <h2 style="margin-bottom: 0;">Workflow Runs ({visibleRuns.length})</h2>
        <div class="row" style="gap: 6px;">
          <button
            class="small"
            class:primary={runScope === "all"}
            onclick={() => {
              runScope = "all";
            }}
          >
            All
          </button>
          <button
            class="small"
            class:primary={runScope === "workflow"}
            disabled={!draft.id}
            onclick={() => {
              runScope = "workflow";
            }}
          >
            This workflow
          </button>
          <button class="small" onclick={loadWorkflowRuns} disabled={loading}>
            Refresh
          </button>
        </div>
      </div>

      {#if visibleRuns.length === 0}
        <p class="meta" style="margin: 6px 0 12px;">No workflow runs yet.</p>
      {:else}
        <div style="margin-bottom: 12px;">
          {#each visibleRuns as run (run.id)}
            {@const totalTok =
              (run.total_input_tokens || 0) + (run.total_output_tokens || 0)}
            <div
              class="run-item clickable"
              class:selected={wfRunDetail?.workflow_run.id === run.id}
              role="button"
              tabindex="0"
              onclick={() => selectWorkflowRun(run.id)}
              onkeydown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  void selectWorkflowRun(run.id);
                }
              }}
            >
              <div class="between" style="margin-bottom: 4px;">
                <div class="row" style="gap: 5px;">
                  <span class="pill {run.status}">{run.status}</span>
                  <span class="meta mono">
                    Loop {run.loop_count} / {workflowMaxLoops(run.workflow_id)}
                  </span>
                </div>
                <span class="meta">{formatTime(run.started_at)}</span>
              </div>

              <div class="row" style="gap: 6px; margin-bottom: 4px;">
                <button
                  class="small ghost mono"
                  style="padding: 1px 6px; color: var(--info-text);"
                  onclick={(e) => {
                    e.stopPropagation();
                    onOpenIssue(run.issue_id);
                  }}
                >
                  {run.issue_id}
                </button>
                <span class="meta">{workflowName(run.workflow_id)}</span>
                {#if run.current_step}
                  <span class="pill mono">{run.current_step}</span>
                {/if}
              </div>

              <div class="meta mono row" style="gap: 6px;">
                <span>{formatTokens(totalTok)} tok · {formatCost(run.total_cost_usd)}</span>
                {#if run.parent_workflow_run_id}
                  <button
                    class="pill accent dag-jump-pill"
                    title="Jump to parent run {run.parent_workflow_run_id}"
                    onclick={(e) => {
                      e.stopPropagation();
                      run.parent_workflow_run_id &&
                        void selectWorkflowRun(run.parent_workflow_run_id);
                    }}
                  >
                    ↳ child of {shortRunId(run.parent_workflow_run_id)}
                  </button>
                {/if}
              </div>
            </div>
          {/each}
        </div>
      {/if}

      {#if wfRunDetail}
        {@const wr = wfRunDetail.workflow_run}
        <div class="section-divider">
          <div class="between" style="margin-bottom: 6px;">
            <div class="row" style="gap: 6px;">
              <h3 style="font-size: 13px;">Run {wr.id}</h3>
              <span class="pill {wr.status}">{wr.status}</span>
            </div>
            <button class="small ghost" onclick={clearInspectedRun}>
              Clear
            </button>
          </div>

          <div class="row meta mono" style="gap: 8px; margin-bottom: 8px;">
            <button
              class="small ghost mono"
              style="padding: 1px 6px; color: var(--info-text);"
              onclick={() => onOpenIssue(wr.issue_id)}
            >
              {wr.issue_id}
            </button>
            <span>Loop {wr.loop_count} / {workflowMaxLoops(wr.workflow_id)}</span>
            <span>
              {formatTokens(wr.total_input_tokens + wr.total_output_tokens)} tok
            </span>
            <span>{formatCost(wr.total_cost_usd)}</span>
          </div>

          <div class="section-divider">
            <h2 style="margin-bottom: 8px;">
              Step Attempts ({wfRunDetail.steps_runs.length})
            </h2>
            {#if wfRunDetail.steps_runs.length === 0}
              <p class="meta" style="margin: 0;">No step attempts recorded yet.</p>
            {:else}
              <div class="stack" style="gap: 6px;">
                {#each wfRunDetail.steps_runs as sr (sr.id)}
                  {@const linkedComment =
                    sr.comment_id !== null
                      ? issueComments[sr.comment_id]
                      : undefined}
                  <div class="run-item" style="margin-bottom: 0;">
                    <div class="between" style="margin-bottom: 4px;">
                      <div class="row" style="gap: 5px;">
                        <span class="mono" style="font-weight: 600;">
                          {sr.step_key ?? "step"}
                        </span>
                        <span class="meta mono">#{sr.attempt}</span>
                        <span class="pill {sr.status}">{sr.status}</span>
                        {#if sr.outcome}
                          <span class="pill {sr.outcome}">{sr.outcome}</span>
                        {/if}
                      </div>
                      <span class="meta">{formatTime(sr.created_at)}</span>
                    </div>

                    <div class="row meta mono" style="gap: 8px;">
                      <span>{sr.agent_name}</span>
                      <span>
                        {formatTokens(sr.input_tokens + sr.output_tokens)} tok
                      </span>
                      <span>{formatCost(sr.cost_usd)}</span>
                      {#if sr.via_edge_id}
                        <span>via {edgeLabelForId(sr.via_edge_id)}</span>
                      {/if}
                    </div>

                    {#if linkedComment}
                      <div class="comment-body meta" style="margin-top: 6px; padding-top: 6px; border-top: 1px dashed var(--border);">
                        {linkedComment.body}
                      </div>
                    {/if}

                    {#if sr.error}
                      <div class="meta" style="color: var(--danger-text); margin-top: 4px; word-break: break-word;">
                        {sr.error}
                      </div>
                    {/if}
                  </div>
                {/each}
              </div>
            {/if}
          </div>
        </div>
      {/if}
    </aside>
  </div>
</div>
