<script lang="ts">
  import LedgerPanel from "./LedgerPanel.svelte";
  import SpecPanel from "./SpecPanel.svelte";
  import { formatRunLogLine } from "../lib/logFormat";
  import type {
    AgentProfile,
    ApprovalStatus,
    Comment,
    ProjectDetail,
    ProjectSummary,
    Run,
    RunOutcome,
    StartBuildResponse,
    SwarmPlanResponse,
    SwarmSliceInput,
    WorkflowDetail,
    WorkflowRun,
    WorkflowRunDetail,
    WorkflowStep,
  } from "../lib/types";
  import { api, formatCost, formatTime, formatTokens } from "../lib/api";
  import { openContextMenu } from "../lib/contextMenu.svelte";
  import { routeUrl } from "../lib/router";
  import { toast, toastError } from "../lib/toasts.svelte";

  type PlanTab = "spec" | "execution" | "ledger";

  let {
    projects,
    workflows,
    showArchived,
    selectedProjectId,
    onToggleShowArchived,
    onSelectProject,
    onOpenWorkflowRun,
    onOpenRun,
    onRefresh,
  }: {
    projects: ProjectSummary[];
    workflows: WorkflowDetail[];
    showArchived: boolean;
    selectedProjectId: string | null;
    onToggleShowArchived: (v: boolean) => void;
    onSelectProject: (id: string | null) => void;
    onOpenWorkflowRun: (workflowRunId: string) => void;
    onOpenRun: (runId: string | null) => void;
    onRefresh: () => Promise<void>;
  } = $props();

  function approvalLabel(status: ApprovalStatus): string {
    switch (status) {
      case "draft":
        return "Needs review";
      case "approved":
        return "Approved";
      case "changes_requested":
        return "Changes requested";
    }
  }

  function safeUrl(raw: string | null | undefined): string | null {
    if (!raw) return null;
    try {
      const parsed = new URL(raw);
      if (parsed.protocol === "http:" || parsed.protocol === "https:") {
        return parsed.href;
      }
      return null;
    } catch {
      return null;
    }
  }

  function repoBasename(raw: string): string {
    const trimmed = raw.trim().replace(/\/+$/, "");
    if (!trimmed) return raw;
    return trimmed.split("/").pop() || trimmed;
  }

  function shortId(id: string): string {
    return id.length > 14 ? id.slice(0, 12) + "…" : id;
  }

  function isActiveWfStatus(status: WorkflowRun["status"]): boolean {
    return (
      status === "running" ||
      status === "waiting" ||
      status === "paused_max_loops" ||
      status === "paused_budget"
    );
  }

  function workflowName(id: string | null | undefined): string {
    if (!id) return "Default Plan Workflow";
    return workflows.find((w) => w.workflow.id === id)?.workflow.name ?? id;
  }

  // Core loaded state
  let projectDetail = $state<ProjectDetail | null>(null);
  let activeWfRunDetail = $state<WorkflowRunDetail | null>(null);
  let allRuns = $state<Run[]>([]);
  let agentProfiles = $state<AgentProfile[]>([]);
  let loadingProject = $state(false);
  let projectTab = $state<PlanTab>("spec");
  let specMode = $state<"read" | "edit" | "diff">("read");
  let openSpecCommentCount = $state(0);
  let loadedSpecVersion = $state<number | null>(null);
  let loadedRevisionCount = $state(0);
  let ledgerEntryCount = $state(0);

  // Rail filter
  let planFilter = $state("");
  const filteredProjects = $derived.by(() => {
    const q = planFilter.trim().toLowerCase();
    if (!q) return projects;
    return projects.filter(
      (p) =>
        p.name.toLowerCase().includes(q) ||
        p.id.toLowerCase().includes(q) ||
        (p.repo ?? "").toLowerCase().includes(q) ||
        (p.branch ?? "").toLowerCase().includes(q),
    );
  });

  // New Plan modal / drawer
  let showNewPlan = $state(false);
  let newPlanName = $state("");
  let newPlanSummary = $state("");
  let newPlanSpec = $state("");
  let newPlanRepo = $state("");
  let newPlanDefaultBranch = $state("main");
  let newPlanWorkflowId = $state("");
  let newPlanMergeMethod = $state("squash");
  let creatingPlan = $state(false);

  // Edit Repo / Config inline form
  let showEditRepo = $state(false);
  let editRepo = $state("");
  let editDefaultBranch = $state("main");
  let editBranch = $state("");
  let editWorkflowId = $state("");
  let editMergeMethod = $state("squash");
  let editBuildAgent = $state("");
  let savingRepo = $state(false);

  // Approval / Build state
  let showChangesBox = $state(false);
  let changesNote = $state("");
  let submittingApproval = $state(false);
  let startingBuild = $state(false);
  let actionBusy = $state(false);
  let signalComment = $state("");

  // Swarm fan-out composer
  let showSwarmForm = $state(false);
  let swarmSlices = $state<SwarmSliceInput[]>([
    { key: "slice-1", title: "", prompt: "" },
    { key: "slice-2", title: "", prompt: "" },
  ]);
  let swarmWorkflowId = $state("");
  let startingSwarm = $state(false);

  // Plan comments (in Ledger tab)
  let newPlanComment = $state("");
  let postingComment = $state(false);

  // Live step log viewer
  let openLogRunId = $state<string | null>(null);
  let runLogLines = $state<string[]>([]);
  let runLogSeq = $state(0);

  const canPickLocalFolder =
    typeof window !== "undefined" &&
    Boolean(
      (window as unknown as { __TAURI_INTERNALS__?: { invoke?: unknown } })
        .__TAURI_INTERNALS__?.invoke,
    );

  async function pickLocalRepoFolder(target: "edit" | "new" = "edit") {
    const win = window as unknown as {
      __TAURI_INTERNALS__?: { invoke: <T>(cmd: string) => Promise<T> };
    };
    if (!win.__TAURI_INTERNALS__?.invoke) return;
    try {
      const selected = await win.__TAURI_INTERNALS__.invoke<string | null>(
        "pick_local_folder",
      );
      if (!selected) return;
      if (target === "new") {
        newPlanRepo = selected;
        if (!newPlanName.trim()) {
          const parts = selected.split("/").filter(Boolean);
          newPlanName = parts[parts.length - 1] ?? "";
        }
        if (!newPlanDefaultBranch.trim()) {
          newPlanDefaultBranch = "main";
        }
      } else {
        editRepo = selected;
      }
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  const selectedProjectSummary = $derived(
    selectedProjectId
      ? (projects.find((p) => p.id === selectedProjectId) ?? null)
      : null,
  );

  const currentProject = $derived(
    projectDetail && projectDetail.project.id === selectedProjectId
      ? projectDetail.project
      : selectedProjectSummary,
  );

  const projectWorkflowRuns = $derived(
    projectDetail && projectDetail.project.id === selectedProjectId
      ? projectDetail.workflow_runs
      : [],
  );

  const topLevelWorkflowRuns = $derived(
    projectWorkflowRuns.filter((wr) => !wr.parent_workflow_run_id),
  );

  const activeWorkflowRun = $derived(
    (projectDetail && projectDetail.project.id === selectedProjectId
      ? projectDetail.active_workflow_run
      : selectedProjectSummary?.active_workflow_run) ??
      topLevelWorkflowRuns.find((wr) => isActiveWfStatus(wr.status)) ??
      null,
  );

  const displayedWorkflowRun = $derived(
    activeWorkflowRun ?? topLevelWorkflowRuns[0] ?? null,
  );

  const swarmChildRuns = $derived.by(() => {
    if (!displayedWorkflowRun) return [];
    return projectWorkflowRuns.filter(
      (wr) => wr.parent_workflow_run_id === displayedWorkflowRun.id,
    );
  });

  const projectComments = $derived(
    projectDetail && projectDetail.project.id === selectedProjectId
      ? projectDetail.comments
      : [],
  );

  const displayedWorkflow = $derived.by((): WorkflowDetail | null => {
    const targetId =
      displayedWorkflowRun?.workflow_id ?? currentProject?.workflow_id ?? null;
    if (targetId) {
      const exact = workflows.find((w) => w.workflow.id === targetId);
      if (exact) return exact;
    }
    return workflows.find((w) => w.workflow.is_default) ?? workflows[0] ?? null;
  });

  const pipelineSteps = $derived.by((): WorkflowStep[] => {
    if (!displayedWorkflow) return [];
    return [...displayedWorkflow.steps].sort(
      (a, b) => a.pos_x - b.pos_x || a.pos_y - b.pos_y,
    );
  });

  const projectRuns = $derived.by(() => {
    if (!selectedProjectId) return [];
    return allRuns
      .filter((r) => r.project_id === selectedProjectId)
      .sort((a, b) => (b.created_at ?? 0) - (a.created_at ?? 0));
  });

  const totalCostUsd = $derived.by(() => {
    if (topLevelWorkflowRuns.length > 0) {
      return topLevelWorkflowRuns.reduce(
        (sum, wr) => sum + (wr.total_cost_usd || 0),
        0,
      );
    }
    return projectRuns.reduce((sum, r) => sum + (r.cost_usd || 0), 0);
  });

  const totalTokens = $derived.by(() => {
    if (topLevelWorkflowRuns.length > 0) {
      return topLevelWorkflowRuns.reduce(
        (sum, wr) =>
          sum + (wr.total_input_tokens || 0) + (wr.total_output_tokens || 0),
        0,
      );
    }
    return projectRuns.reduce(
      (sum, r) => sum + (r.input_tokens || 0) + (r.output_tokens || 0),
      0,
    );
  });

  const defaultBuildProfile = $derived(
    agentProfiles.find(
      (p) =>
        p.is_default_build ||
        (Array.isArray(p.default_roles) && p.default_roles.includes("build")),
    ) ?? null,
  );

  function resolveBuilderLabel(buildAgent: string | null | undefined): string {
    const raw = (buildAgent ?? "").trim();
    if (raw) {
      const match = agentProfiles.find((p) => p.id === raw || p.label === raw);
      return match ? match.label : raw;
    }
    if (defaultBuildProfile) return defaultBuildProfile.label;
    return "unconfigured";
  }

  function stepStatusForPipeline(
    step: WorkflowStep,
  ): "pending" | "active" | "waiting" | "paused" | "completed" | "failed" {
    const wfRun = displayedWorkflowRun;
    if (!wfRun) return "pending";
    const runsForStep = (activeWfRunDetail?.steps_runs ?? []).filter(
      (r) => r.step_key === step.step_key,
    );
    const latest = runsForStep[runsForStep.length - 1];
    if (wfRun.current_step === step.step_key) {
      if (wfRun.status === "waiting") return "waiting";
      if (wfRun.status === "paused_max_loops" || wfRun.status === "paused_budget") {
        return "paused";
      }
      if (wfRun.status === "running") return "active";
      if (wfRun.status === "failed") return "failed";
      if (wfRun.status === "completed") return "completed";
    }
    if (wfRun.status === "completed") return "completed";
    if (latest) {
      if (latest.status === "failed") return "failed";
      if (latest.status === "completed") return "completed";
      if (latest.status === "running" || latest.status === "queued") {
        return "active";
      }
    }
    return "pending";
  }

  function openPlanSpec(targetMode: "read" | "edit" | "diff" = "read") {
    specMode = targetMode;
    projectTab = "spec";
  }

  async function loadAgentProfiles() {
    try {
      const list = await api<AgentProfile[]>("GET", "/agent-profiles");
      agentProfiles = Array.isArray(list) ? list : [];
    } catch {
      // Non-fatal.
    }
  }

  async function loadRuns() {
    try {
      const list = await api<Run[]>("GET", "/runs?limit=200");
      allRuns = Array.isArray(list) ? list : [];
    } catch {
      // Non-fatal.
    }
  }

  async function loadProjectDetail(projectId: string, silent = false) {
    if (!silent) loadingProject = true;
    try {
      const detail = await api<ProjectDetail>(
        "GET",
        `/projects/${encodeURIComponent(projectId)}`,
      );
      if (selectedProjectId !== projectId) return;
      projectDetail = detail;
      const targetWfRun =
        detail.active_workflow_run ??
        detail.workflow_runs.find((wr) => !wr.parent_workflow_run_id) ??
        null;
      if (targetWfRun) {
        try {
          activeWfRunDetail = await api<WorkflowRunDetail>(
            "GET",
            `/workflow-runs/${encodeURIComponent(targetWfRun.id)}`,
          );
        } catch {
          activeWfRunDetail = null;
        }
      } else {
        activeWfRunDetail = null;
      }
    } catch (err) {
      if (!silent) {
        toastError(err instanceof Error ? err.message : String(err));
      }
    } finally {
      if (!silent) loadingProject = false;
    }
  }

  async function refreshAll() {
    await Promise.all([
      onRefresh(),
      loadRuns(),
      loadAgentProfiles(),
      selectedProjectId
        ? loadProjectDetail(selectedProjectId, true)
        : Promise.resolve(),
    ]);
  }

  let lastSelectedPid = "";
  $effect(() => {
    const pid = selectedProjectId ?? "";
    if (!pid) {
      lastSelectedPid = "";
      projectDetail = null;
      activeWfRunDetail = null;
      showEditRepo = false;
      showChangesBox = false;
      showSwarmForm = false;
      return;
    }
    if (pid !== lastSelectedPid) {
      lastSelectedPid = pid;
      projectTab = "spec";
      specMode = "read";
      showEditRepo = false;
      showChangesBox = false;
      showSwarmForm = false;
      openLogRunId = null;
      runLogLines = [];
      runLogSeq = 0;
      void loadProjectDetail(pid, false);
    }
  });

  $effect(() => {
    void loadAgentProfiles();
    void loadRuns();
    const timer = setInterval(() => {
      void loadRuns();
      if (selectedProjectId) {
        void loadProjectDetail(selectedProjectId, true);
      }
    }, 6_000);
    return () => clearInterval(timer);
  });

  async function pollRunLogs(runId: string) {
    try {
      const res = await api<{
        lines: { seq: number; text: string }[];
        next_seq: number;
      }>("GET", `/runs/${encodeURIComponent(runId)}/logs?after=${runLogSeq}`);
      if (openLogRunId !== runId) return;
      if (res.lines.length > 0) {
        runLogLines = [...runLogLines, ...res.lines.map((l) => formatRunLogLine(l.text))].slice(
          -500,
        );
        runLogSeq = res.next_seq;
      }
    } catch {
      // Best-effort log tailing.
    }
  }

  function toggleRunLogs(runId: string) {
    if (openLogRunId === runId) {
      openLogRunId = null;
      runLogLines = [];
      runLogSeq = 0;
      return;
    }
    openLogRunId = runId;
    runLogLines = [];
    runLogSeq = 0;
    void pollRunLogs(runId);
  }

  $effect(() => {
    const rid = openLogRunId;
    if (!rid) return;
    const timer = setInterval(() => void pollRunLogs(rid), 1_500);
    return () => clearInterval(timer);
  });

  // ---------------------------------------------------------------------------
  // Plan CRUD & Actions
  // ---------------------------------------------------------------------------
  async function createPlan(event: SubmitEvent) {
    event.preventDefault();
    const name = newPlanName.trim();
    if (!name) {
      toastError("Plan name is required.");
      return;
    }
    creatingPlan = true;
    try {
      const created = await api<{ id: string }>("POST", "/projects", {
        name,
        summary: newPlanSummary.trim(),
        spec: newPlanSpec,
        repo: newPlanRepo.trim() || null,
        default_branch: newPlanDefaultBranch.trim() || "main",
        workflow_id: newPlanWorkflowId || null,
        merge_method: newPlanMergeMethod || "squash",
      });
      newPlanName = "";
      newPlanSummary = "";
      newPlanSpec = "";
      newPlanRepo = "";
      newPlanDefaultBranch = "main";
      newPlanWorkflowId = "";
      newPlanMergeMethod = "squash";
      showNewPlan = false;
      toast(`Created plan ${created.id}.`);
      await onRefresh();
      onSelectProject(created.id);
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      creatingPlan = false;
    }
  }

  function openEditConfig() {
    if (!currentProject) return;
    editRepo = currentProject.repo ?? "";
    editDefaultBranch = currentProject.default_branch ?? "main";
    editBranch = currentProject.branch ?? "";
    editWorkflowId = currentProject.workflow_id ?? "";
    editMergeMethod = currentProject.merge_method ?? "squash";
    editBuildAgent = currentProject.build_agent ?? "";
    showEditRepo = !showEditRepo;
  }

  async function savePlanConfig(event: SubmitEvent) {
    event.preventDefault();
    if (!currentProject) return;
    savingRepo = true;
    try {
      await api("PATCH", `/projects/${encodeURIComponent(currentProject.id)}`, {
        repo: editRepo.trim() || undefined,
        default_branch: editDefaultBranch.trim() || "main",
        branch: editBranch.trim() || null,
        workflow_id: editWorkflowId || null,
        merge_method: editMergeMethod || "squash",
        build_agent: editBuildAgent.trim() || null,
      });
      showEditRepo = false;
      toast("Updated plan settings.");
      await refreshAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      savingRepo = false;
    }
  }

  async function approvePlan() {
    if (!currentProject) return;
    submittingApproval = true;
    try {
      await api(
        "POST",
        `/projects/${encodeURIComponent(currentProject.id)}/approve`,
        { status: "approved", note: null },
      );
      showChangesBox = false;
      changesNote = "";
      toast(`Approved plan ${currentProject.id}.`);
      await refreshAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      submittingApproval = false;
    }
  }

  async function requestPlanChanges(event: SubmitEvent) {
    event.preventDefault();
    if (!currentProject) return;
    submittingApproval = true;
    try {
      await api(
        "POST",
        `/projects/${encodeURIComponent(currentProject.id)}/approve`,
        {
          status: "changes_requested",
          note: changesNote.trim() || null,
        },
      );
      showChangesBox = false;
      changesNote = "";
      toast(`Requested changes on ${currentProject.id}.`);
      await refreshAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      submittingApproval = false;
    }
  }

  async function startBuild() {
    if (!currentProject) return;
    startingBuild = true;
    try {
      const res = await api<StartBuildResponse>(
        "POST",
        `/projects/${encodeURIComponent(currentProject.id)}/build`,
        {
          workflow_id: currentProject.workflow_id || null,
          agent_name: currentProject.build_agent || null,
        },
      );
      if (res.already_active) {
        toast(`Build already active (${res.workflow_run.id}).`);
      } else {
        toast(`Started workflow run ${res.workflow_run.id}.`);
      }
      projectTab = "execution";
      await refreshAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      startingBuild = false;
    }
  }

  async function toggleArchivePlan(project: ProjectSummary) {
    try {
      const action = project.archived_at ? "unarchive" : "archive";
      await api(
        "POST",
        `/projects/${encodeURIComponent(project.id)}/${action}`,
      );
      toast(
        `${project.archived_at ? "Restored" : "Archived"} ${project.name}.`,
      );
      await refreshAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  async function copyPlanLink(projectId: string) {
    const url = routeUrl({
      tab: "plans",
      projectId,
      workflowId: null,
      workflowRunId: null,
    });
    try {
      await navigator.clipboard.writeText(url);
      toast(`Copied link: ${url}`);
    } catch {
      toastError("Could not copy link to clipboard.");
    }
  }

  function openPlanMenu(event: MouseEvent, project: ProjectSummary) {
    openContextMenu(event, project.name, [
      {
        label: "Open Spec",
        action: () => {
          onSelectProject(project.id);
          openPlanSpec("read");
        },
      },
      {
        label: "Open Execution",
        action: () => {
          onSelectProject(project.id);
          projectTab = "execution";
        },
      },
      {
        label: "Copy Link",
        action: () => copyPlanLink(project.id),
      },
      { sep: true },
      {
        label: project.archived_at ? "Unarchive Plan" : "Archive Plan",
        danger: !project.archived_at,
        action: () => toggleArchivePlan(project),
      },
    ]);
  }

  // WorkflowRun controls in Execution tab
  async function signalWorkflowRun(wfRunId: string, outcome: RunOutcome) {
    actionBusy = true;
    try {
      await api(
        "POST",
        `/workflow-runs/${encodeURIComponent(wfRunId)}/signal`,
        {
          outcome,
          comment: signalComment.trim() || null,
        },
      );
      signalComment = "";
      toast(`Signaled ${wfRunId} with "${outcome}".`);
      await refreshAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      actionBusy = false;
    }
  }

  async function pauseWorkflowRun(wfRunId: string) {
    actionBusy = true;
    try {
      await api(
        "POST",
        `/workflow-runs/${encodeURIComponent(wfRunId)}/pause`,
      );
      toast(`Paused ${wfRunId}.`);
      await refreshAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      actionBusy = false;
    }
  }

  async function resumeWorkflowRun(wfRunId: string) {
    actionBusy = true;
    try {
      await api(
        "POST",
        `/workflow-runs/${encodeURIComponent(wfRunId)}/resume`,
      );
      toast(`Resumed ${wfRunId}.`);
      await refreshAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      actionBusy = false;
    }
  }

  async function cancelWorkflowRun(wfRunId: string) {
    if (!window.confirm(`Cancel workflow run ${wfRunId}?`)) return;
    actionBusy = true;
    try {
      await api(
        "POST",
        `/workflow-runs/${encodeURIComponent(wfRunId)}/cancel`,
      );
      toast(`Canceled ${wfRunId}.`);
      await refreshAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      actionBusy = false;
    }
  }

  async function cancelRun(runId: string) {
    try {
      await api("POST", `/runs/${encodeURIComponent(runId)}/cancel`);
      toast(`Canceled run ${runId}.`);
      await refreshAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  // Swarm fan-out
  function loadProposedSwarmSlices(slices: SwarmSliceInput[]) {
    swarmSlices = slices.map((s) => ({
      key: s.key,
      title: s.title,
      prompt: s.prompt,
      agent: s.agent ?? "",
    }));
    showSwarmForm = true;
    projectTab = "execution";
    toast(`Loaded ${slices.length} swarm slice${slices.length === 1 ? "" : "s"} into Execution.`);
  }

  function addSwarmSliceRow() {
    const idx = swarmSlices.length + 1;
    swarmSlices = [
      ...swarmSlices,
      { key: `slice-${idx}`, title: "", prompt: "", agent: "" },
    ];
  }

  function removeSwarmSliceRow(index: number) {
    if (swarmSlices.length <= 1) return;
    swarmSlices = swarmSlices.filter((_, i) => i !== index);
  }

  async function submitSwarm(event: SubmitEvent) {
    event.preventDefault();
    if (!currentProject) return;
    const valid = swarmSlices
      .map((s) => ({
        key: s.key.trim(),
        title: s.title.trim(),
        prompt: s.prompt.trim(),
        agent: s.agent?.trim() || null,
      }))
      .filter((s) => s.key && s.title && s.prompt);
    if (valid.length === 0) {
      toastError("Add at least one complete slice (key, title, prompt).");
      return;
    }
    startingSwarm = true;
    try {
      const res = await api<SwarmPlanResponse>(
        "POST",
        `/projects/${encodeURIComponent(currentProject.id)}/swarm`,
        {
          slices: valid,
          slice_workflow_id: swarmWorkflowId || null,
        },
      );
      showSwarmForm = false;
      toast(
        `Swarmed ${res.children.length} slice${res.children.length === 1 ? "" : "s"} under ${res.workflow_run.id}.`,
      );
      await refreshAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      startingSwarm = false;
    }
  }

  // Plan comments
  async function postPlanComment(event: SubmitEvent) {
    event.preventDefault();
    if (!currentProject || !newPlanComment.trim()) return;
    postingComment = true;
    try {
      await api<Comment>(
        "POST",
        `/projects/${encodeURIComponent(currentProject.id)}/comments`,
        {
          body: newPlanComment.trim(),
          workflow_run_id: displayedWorkflowRun?.id ?? null,
        },
      );
      newPlanComment = "";
      toast("Posted comment.");
      await refreshAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      postingComment = false;
    }
  }
</script>

<div class="plans-layout spec-focus">
  <!-- Left Rail: Plans list -->
  <aside class="plans-rail">
    <div class="between" style="margin-bottom: 10px;">
      <h2 style="margin: 0;">Plans ({projects.length})</h2>
      <button
        type="button"
        class="primary small"
        onclick={() => (showNewPlan = !showNewPlan)}
      >
        {showNewPlan ? "Close" : "+ New Plan"}
      </button>
    </div>

    <div class="stack" style="gap: 8px; margin-bottom: 10px;">
      <input
        type="search"
        placeholder="Filter plans…"
        aria-label="Filter plans"
        bind:value={planFilter}
      />
      <label class="switch" style="font-size: 12px; color: var(--text-secondary);">
        <input
          type="checkbox"
          checked={showArchived}
          onchange={(e) => onToggleShowArchived(e.currentTarget.checked)}
        />
        <span class="switch-track"></span>
        <span>Show archived</span>
      </label>
    </div>

    {#if filteredProjects.length === 0}
      <div class="stack" style="gap: 8px; margin: 8px 2px;">
        <p class="meta" style="margin: 0;">
          {projects.length === 0
            ? "No plans yet. Create a plan to author a spec and launch its workflow."
            : `No plans match “${planFilter}”.`}
        </p>
        {#if projects.length === 0 && !showNewPlan}
          <div>
            <button
              type="button"
              class="primary small"
              onclick={() => (showNewPlan = true)}
            >
              Start new plan
            </button>
          </div>
        {/if}
      </div>
    {:else}
      <div class="stack" style="gap: 6px;">
        {#each filteredProjects as proj (proj.id)}
          {@const activeWf = proj.active_workflow_run}
          <button
            type="button"
            class={[
              "card",
              {
                selected: selectedProjectId === proj.id,
                archived: Boolean(proj.archived_at),
              },
            ]}
            onclick={() => onSelectProject(proj.id)}
            oncontextmenu={(e) => openPlanMenu(e, proj)}
          >
            <div class="between" style="gap: 6px;">
              <span class="title" style="margin: 0;">{proj.name}</span>
              {#if proj.archived_at}
                <span class="pill archived">archived</span>
              {/if}
            </div>
            <div class="row" style="gap: 5px; margin-top: 5px; flex-wrap: wrap;">
              <span class="pill {proj.approval_status}">
                {approvalLabel(proj.approval_status)}
              </span>
              {#if activeWf}
                <span class="pill {activeWf.status}">
                  {activeWf.current_step ?? activeWf.status}
                </span>
              {:else}
                <span class="pill">{proj.status}</span>
              {/if}
            </div>
            <div class="between meta mono" style="margin-top: 5px; font-size: 11px;">
              <span>{proj.repo ? repoBasename(proj.repo) : "no repo"}</span>
              {#if activeWf && activeWf.total_cost_usd > 0}
                <span>{formatCost(activeWf.total_cost_usd)}</span>
              {:else if proj.branch}
                <span style="overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 115px;">
                  {proj.branch}
                </span>
              {/if}
            </div>
          </button>
        {/each}
      </div>
    {/if}
  </aside>

  <!-- Main Plan Workspace -->
  <main class="plans-main-col">
    {#if showNewPlan}
      <form
        class="panel stack"
        style="gap: 12px; max-width: 640px; width: 100%; margin: 24px auto; padding: 20px 22px; border-color: var(--brand-border);"
        onsubmit={createPlan}
      >
        <div class="between">
          <h3 style="margin: 0;">New Plan</h3>
          <button
            type="button"
            class="ghost small"
            onclick={() => (showNewPlan = false)}
          >
            Cancel
          </button>
        </div>
        <label class="field">
          <span>Name</span>
          <input
            type="text"
            bind:value={newPlanName}
            placeholder="Add SSO login"
            required
          />
        </label>
        <label class="field">
          <span>Summary</span>
          <input
            type="text"
            bind:value={newPlanSummary}
            placeholder="Optional one-line summary"
          />
        </label>
        <label class="field">
          <span>Repo (owner/repo or path)</span>
          <div class="row" style="gap: 6px; flex-wrap: nowrap;">
            <input
              type="text"
              class="mono"
              style="flex: 1; min-width: 0;"
              bind:value={newPlanRepo}
              placeholder="org/repo"
            />
            {#if canPickLocalFolder}
              <button
                type="button"
                class="small"
                onclick={() => void pickLocalRepoFolder("new")}
              >
                Browse
              </button>
            {/if}
          </div>
        </label>
        <div class="grid-2" style="gap: 10px;">
          <label class="field">
            <span>Default branch</span>
            <input
              type="text"
              class="mono"
              bind:value={newPlanDefaultBranch}
              placeholder="main"
            />
          </label>
          <label class="field">
            <span>Merge method</span>
            <select bind:value={newPlanMergeMethod}>
              <option value="squash">squash</option>
              <option value="merge">merge</option>
              <option value="rebase">rebase</option>
            </select>
          </label>
        </div>
        <label class="field">
          <span>Workflow</span>
          <select bind:value={newPlanWorkflowId}>
            <option value="">Default Plan Workflow</option>
            {#each workflows as wf (wf.workflow.id)}
              <option value={wf.workflow.id}>{wf.workflow.name}</option>
            {/each}
          </select>
        </label>
        <label class="field">
          <span>Initial Spec (optional)</span>
          <textarea
            rows="6"
            bind:value={newPlanSpec}
            placeholder="Write or collaborate on the spec via ACP…"
          ></textarea>
        </label>
        <div class="row" style="gap: 8px; justify-content: flex-end;">
          <button
            type="button"
            class="ghost small"
            onclick={() => (showNewPlan = false)}
          >
            Cancel
          </button>
          <button type="submit" class="primary small" disabled={creatingPlan}>
            {creatingPlan ? "Creating…" : "Create Plan"}
          </button>
        </div>
      </form>
    {:else if !selectedProjectId || !currentProject}
      <div class="panel" style="padding: 36px 24px; text-align: center;">
        <h3 style="margin: 0 0 6px;">
          {projects.length === 0 ? "No plans yet" : "No plan selected"}
        </h3>
        <p class="meta" style="margin: 0 0 14px;">
          Plans pair a collaborative Spec with a direct multi-agent WorkflowRun (implement, review, PR, CI/conflict gate, fix, and merge).
        </p>
        <button
          type="button"
          class="primary small"
          onclick={() => (showNewPlan = true)}
        >
          Start new plan
        </button>
      </div>
    {:else}
      {@const proj = currentProject}
      {@const prHref = safeUrl(proj.pr_url)}
      {@const hasActiveWf = activeWorkflowRun !== null}

      <!-- Plan Header & 3-Tab Subnav -->
      <div class="plan-header-shell">
        <div class="plan-header-body">
          <div class="plan-title-row">
            <div class="plan-title-group">
              <h3 class="plan-title">{proj.name}</h3>
              <span class="pill mono">{proj.id}</span>
              <span class="pill {proj.approval_status}">
                {approvalLabel(proj.approval_status)}
              </span>
              <span class="pill">{proj.status}</span>
              <span class="pill mono">v{loadedSpecVersion ?? proj.spec_version}</span>
              {#if prHref}
                <a
                  class="pill ok mono"
                  href={prHref}
                  target="_blank"
                  rel="noopener noreferrer"
                >
                  PR ↗
                </a>
              {/if}
            </div>

            <div class="plan-util-actions">
              <!-- Single state-driven primary action -->
              {#if proj.approval_status !== "approved"}
                <button
                  type="button"
                  class="primary small"
                  disabled={submittingApproval}
                  onclick={() => void approvePlan()}
                >
                  {submittingApproval ? "Approving…" : "Approve Plan"}
                </button>
                <button
                  type="button"
                  class="small"
                  onclick={() => (showChangesBox = !showChangesBox)}
                >
                  Request changes
                </button>
              {:else if hasActiveWf && activeWorkflowRun}
                <button
                  type="button"
                  class="small running"
                  onclick={() => (projectTab = "execution")}
                >
                  {activeWorkflowRun.status}{activeWorkflowRun.current_step
                    ? ` · ${activeWorkflowRun.current_step}`
                    : ""}
                </button>
                <button
                  type="button"
                  class="small"
                  onclick={() => onOpenWorkflowRun(activeWorkflowRun.id)}
                >
                  View DAG →
                </button>
              {:else}
                <button
                  type="button"
                  class="primary small"
                  disabled={startingBuild || !proj.repo}
                  title={!proj.repo
                    ? "Configure a repository before starting a build"
                    : "Start the Plan workflow"}
                  onclick={() => void startBuild()}
                >
                  {startingBuild ? "Starting…" : "Start Build"}
                </button>
              {/if}

              <button
                type="button"
                class="ghost small"
                onclick={openEditConfig}
              >
                {showEditRepo ? "Close settings" : "Settings"}
              </button>
              <button
                type="button"
                class="ghost small"
                onclick={() => void copyPlanLink(proj.id)}
              >
                Link
              </button>
            </div>
          </div>

          <div class="plan-meta-row">
            {#if proj.summary}
              <p class="plan-summary">{proj.summary}</p>
            {/if}
            <div class="row meta mono" style="gap: 10px; font-size: 11.5px;">
              <span>
                repo: {proj.repo ? proj.repo : "unset"} ({proj.default_branch})
              </span>
              {#if proj.branch}
                <span>branch: {proj.branch}</span>
              {/if}
              <span>merge: {proj.merge_method}</span>
              <span>workflow: {workflowName(proj.workflow_id)}</span>
              <span>builder: {resolveBuilderLabel(proj.build_agent)}</span>
              {#if totalCostUsd > 0 || totalTokens > 0}
                <span>{formatTokens(totalTokens)} tok · {formatCost(totalCostUsd)}</span>
              {/if}
            </div>
          </div>

          {#if showChangesBox}
            <form
              class="panel stack"
              style="gap: 8px; margin-top: 10px; border-color: var(--warn-border);"
              onsubmit={requestPlanChanges}
            >
              <label class="field">
                <span>Review feedback note</span>
                <textarea
                  rows="2"
                  bind:value={changesNote}
                  placeholder="Describe the revisions needed before approving…"
                ></textarea>
              </label>
              <div class="row" style="gap: 6px;">
                <button
                  type="submit"
                  class="small warn"
                  disabled={submittingApproval}
                >
                  {submittingApproval ? "Sending…" : "Submit changes requested"}
                </button>
                <button
                  type="button"
                  class="ghost small"
                  onclick={() => (showChangesBox = false)}
                >
                  Cancel
                </button>
              </div>
            </form>
          {/if}

          {#if showEditRepo}
            <form
              class="panel stack"
              style="gap: 8px; margin-top: 10px;"
              onsubmit={savePlanConfig}
            >
              <div class="grid-3" style="gap: 8px;">
                <label class="field">
                  <span>Repository</span>
                  <div class="row" style="gap: 6px; flex-wrap: nowrap;">
                    <input
                      type="text"
                      class="mono"
                      style="flex: 1; min-width: 0;"
                      bind:value={editRepo}
                      placeholder="owner/repo or /path/to/repo"
                    />
                    {#if canPickLocalFolder}
                      <button
                        type="button"
                        class="small"
                        onclick={() => void pickLocalRepoFolder("edit")}
                      >
                        Browse
                      </button>
                    {/if}
                  </div>
                </label>
                <label class="field">
                  <span>Default branch</span>
                  <input
                    type="text"
                    class="mono"
                    bind:value={editDefaultBranch}
                    placeholder="main"
                  />
                </label>
                <label class="field">
                  <span>Plan branch</span>
                  <input
                    type="text"
                    class="mono"
                    bind:value={editBranch}
                    placeholder="plan/{proj.id.toLowerCase()}"
                  />
                </label>
              </div>
              <div class="grid-3" style="gap: 8px;">
                <label class="field">
                  <span>Workflow</span>
                  <select bind:value={editWorkflowId}>
                    <option value="">Default Plan Workflow</option>
                    {#each workflows as wf (wf.workflow.id)}
                      <option value={wf.workflow.id}>{wf.workflow.name}</option>
                    {/each}
                  </select>
                </label>
                <label class="field">
                  <span>Merge method</span>
                  <select bind:value={editMergeMethod}>
                    <option value="squash">squash</option>
                    <option value="merge">merge</option>
                    <option value="rebase">rebase</option>
                  </select>
                </label>
                <label class="field">
                  <span>Build agent override</span>
                  <input
                    type="text"
                    class="mono"
                    bind:value={editBuildAgent}
                    list="plan-build-profiles"
                    placeholder={defaultBuildProfile?.label ?? "default build profile"}
                  />
                  <datalist id="plan-build-profiles">
                    {#each agentProfiles as p (p.id)}
                      <option value={p.id}>{p.label}</option>
                    {/each}
                  </datalist>
                </label>
              </div>
              <div class="row" style="gap: 6px;">
                <button type="submit" class="primary small" disabled={savingRepo}>
                  {savingRepo ? "Saving…" : "Save Settings"}
                </button>
                <button
                  type="button"
                  class="ghost small"
                  onclick={() => (showEditRepo = false)}
                >
                  Cancel
                </button>
              </div>
            </form>
          {/if}
        </div>

        <div class="plan-subnav">
          <div class="plan-tabs" role="tablist" aria-label="Plan sections">
            <button
              type="button"
              class={["plan-tab", { active: projectTab === "spec" }]}
              role="tab"
              aria-selected={projectTab === "spec"}
              onclick={() => (projectTab = "spec")}
            >
              <span>Spec</span>
              {#if openSpecCommentCount > 0}
                <span class="tab-badge warn">{openSpecCommentCount}</span>
              {:else if loadedRevisionCount > 0}
                <span class="tab-badge mono">v{loadedSpecVersion ?? proj.spec_version}</span>
              {/if}
            </button>

            <button
              type="button"
              class={["plan-tab", { active: projectTab === "execution" }]}
              role="tab"
              aria-selected={projectTab === "execution"}
              onclick={() => (projectTab = "execution")}
            >
              <span>Execution</span>
              {#if activeWorkflowRun}
                <span class="tab-badge running">live</span>
              {:else if topLevelWorkflowRuns.length > 0}
                <span class="tab-badge mono">{topLevelWorkflowRuns.length}</span>
              {/if}
            </button>

            <button
              type="button"
              class={["plan-tab", { active: projectTab === "ledger" }]}
              role="tab"
              aria-selected={projectTab === "ledger"}
              onclick={() => (projectTab = "ledger")}
            >
              <span>Ledger</span>
              {#if ledgerEntryCount + projectComments.length > 0}
                <span class="tab-badge mono">
                  {ledgerEntryCount + projectComments.length}
                </span>
              {/if}
            </button>
          </div>
        </div>
      </div>

      <!-- Tab Body -->
      {#if loadingProject && !projectDetail}
        <div class="panel">
          <p class="meta" style="margin: 0;">Loading plan…</p>
        </div>
      {:else if projectTab === "spec"}
        <SpecPanel
          project={proj}
          bind:mode={specMode}
          onProjectUpdated={refreshAll}
          onLoadSwarmSlices={loadProposedSwarmSlices}
          onOpenCommentCountChange={(count) => (openSpecCommentCount = count)}
          onSpecMetaChange={(meta) => {
            openSpecCommentCount = meta.openCommentCount;
            loadedSpecVersion = meta.specVersion;
            loadedRevisionCount = meta.revisionCount;
          }}
        />
      {:else if projectTab === "execution"}
        <div class="stack" style="gap: 12px;">
          <!-- Pipeline Overview -->
          <section class="panel stack" style="gap: 12px;">
            <div class="between" style="flex-wrap: wrap; gap: 8px;">
              <div>
                <h3 style="margin: 0; font-size: 14.5px;">
                  {displayedWorkflow?.workflow.name ?? "Default Plan Workflow"}
                </h3>
                <p class="meta" style="margin: 2px 0 0; font-size: 12px;">
                  {#if displayedWorkflowRun}
                    Run <span class="mono">{displayedWorkflowRun.id}</span> ·
                    Loop {displayedWorkflowRun.loop_count} ·
                    {formatTokens(
                      displayedWorkflowRun.total_input_tokens +
                        displayedWorkflowRun.total_output_tokens,
                    )} tok · {formatCost(displayedWorkflowRun.total_cost_usd)}
                  {:else}
                    Ready to execute directly against branch
                    <span class="mono">{proj.branch ?? `plan/${proj.id.toLowerCase()}`}</span>.
                  {/if}
                </p>
              </div>
              <div class="row" style="gap: 6px; flex-wrap: wrap;">
                {#if prHref}
                  <a
                    class="button small ok"
                    href={prHref}
                    target="_blank"
                    rel="noopener noreferrer"
                  >
                    Open PR ↗
                  </a>
                {/if}
                {#if displayedWorkflowRun}
                  <button
                    type="button"
                    class="small"
                    onclick={() => onOpenWorkflowRun(displayedWorkflowRun.id)}
                  >
                    View DAG →
                  </button>
                {/if}
                {#if proj.approval_status === "approved" && proj.repo}
                  <button
                    type="button"
                    class="small"
                    onclick={() => (showSwarmForm = !showSwarmForm)}
                  >
                    {showSwarmForm ? "Close Swarm" : "Swarm Slices"}
                  </button>
                {/if}
                {#if proj.approval_status === "approved" && !activeWorkflowRun}
                  <button
                    type="button"
                    class="primary small"
                    disabled={startingBuild || !proj.repo}
                    onclick={() => void startBuild()}
                  >
                    {startingBuild ? "Starting…" : "Start Build"}
                  </button>
                {/if}
              </div>
            </div>

            {#if pipelineSteps.length > 0}
              <div class="exec-pipeline" role="list" aria-label="Workflow steps">
                {#each pipelineSteps as step, idx (step.id)}
                  {@const status = stepStatusForPipeline(step)}
                  <div class="exec-step-wrap" role="listitem">
                    <div class={["exec-step", `st-${status}`]}>
                      <div class="exec-step-top">
                        <span class="mono exec-step-key">{step.step_key}</span>
                        <span class="pill exec-step-kind">
                          {step.step_kind === "check"
                            ? "$0"
                            : step.step_kind === "wait"
                              ? "gate"
                              : step.step_kind === "swarm"
                                ? "swarm"
                                : step.agent_name || "agent"}
                        </span>
                      </div>
                      <div class="exec-step-name">{step.name}</div>
                    </div>
                    {#if idx < pipelineSteps.length - 1}
                      <span class="exec-step-arrow" aria-hidden="true">→</span>
                    {/if}
                  </div>
                {/each}
              </div>
            {/if}

            <!-- Gate / Pause controls for active WorkflowRun -->
            {#if activeWorkflowRun}
              <div class="exec-controls panel">
                <div class="between" style="gap: 8px; flex-wrap: wrap;">
                  <div class="row" style="gap: 6px; flex-wrap: wrap;">
                    <span class="pill {activeWorkflowRun.status}">
                      {activeWorkflowRun.status}
                    </span>
                    {#if activeWorkflowRun.current_step}
                      <span class="mono meta">
                        current: {activeWorkflowRun.current_step}
                      </span>
                    {/if}
                    {#if activeWorkflowRun.branch}
                      <span class="pill mono">{activeWorkflowRun.branch}</span>
                    {/if}
                  </div>

                  <div class="row" style="gap: 6px; flex-wrap: wrap;">
                    {#if activeWorkflowRun.status === "running" || activeWorkflowRun.status === "waiting"}
                      <button
                        type="button"
                        class="small"
                        disabled={actionBusy}
                        onclick={() => void pauseWorkflowRun(activeWorkflowRun.id)}
                      >
                        Pause
                      </button>
                    {/if}
                    {#if activeWorkflowRun.status === "paused" || activeWorkflowRun.status === "paused_max_loops" || activeWorkflowRun.status === "paused_budget" || activeWorkflowRun.status === "failed"}
                      <button
                        type="button"
                        class="small primary"
                        disabled={actionBusy}
                        onclick={() => void resumeWorkflowRun(activeWorkflowRun.id)}
                      >
                        Resume
                      </button>
                    {/if}
                    <button
                      type="button"
                      class="small danger"
                      disabled={actionBusy}
                      onclick={() => void cancelWorkflowRun(activeWorkflowRun.id)}
                    >
                      Cancel Workflow
                    </button>
                  </div>
                </div>

                {#if activeWorkflowRun.status === "waiting"}
                  <div class="row" style="gap: 8px; margin-top: 8px; flex-wrap: wrap;">
                    <input
                      type="text"
                      style="flex: 1; min-width: 180px;"
                      bind:value={signalComment}
                      placeholder="Optional feedback when signaling waiting step…"
                    />
                    <button
                      type="button"
                      class="small ok"
                      disabled={actionBusy}
                      onclick={() =>
                        void signalWorkflowRun(activeWorkflowRun.id, "approved")}
                    >
                      Approve
                    </button>
                    <button
                      type="button"
                      class="small warn"
                      disabled={actionBusy}
                      onclick={() =>
                        void signalWorkflowRun(
                          activeWorkflowRun.id,
                          "changes_requested",
                        )}
                    >
                      Request changes
                    </button>
                    <button
                      type="button"
                      class="small danger"
                      disabled={actionBusy}
                      onclick={() =>
                        void signalWorkflowRun(activeWorkflowRun.id, "failed")}
                    >
                      Fail
                    </button>
                  </div>
                {/if}
              </div>
            {/if}
          </section>

          <!-- Optional Swarm Fan-Out Composer -->
          {#if showSwarmForm}
            <form class="panel stack" style="gap: 10px;" onsubmit={submitSwarm}>
              <div class="between">
                <div>
                  <h4 style="margin: 0; font-size: 13.5px;">Swarm Parallel Slices</h4>
                  <p class="meta" style="margin: 2px 0 0; font-size: 12px;">
                    Opt-in parallel execution: each slice runs in its own branch and rolls cost up to the parent workflow.
                  </p>
                </div>
                <button
                  type="button"
                  class="small"
                  onclick={addSwarmSliceRow}
                >
                  + Add Slice
                </button>
              </div>
              <label class="field" style="max-width: 300px;">
                <span>Slice workflow (optional)</span>
                <select bind:value={swarmWorkflowId}>
                  <option value="">Default Plan Workflow</option>
                  {#each workflows as wf (wf.workflow.id)}
                    <option value={wf.workflow.id}>{wf.workflow.name}</option>
                  {/each}
                </select>
              </label>
              <div class="stack" style="gap: 8px;">
                {#each swarmSlices as slice, idx (idx)}
                  <div class="panel stack" style="gap: 6px; padding: 10px;">
                    <div class="grid-2" style="gap: 8px;">
                      <input
                        type="text"
                        class="mono"
                        bind:value={slice.key}
                        placeholder="slice-key"
                        required
                      />
                      <div class="row" style="gap: 6px; flex-wrap: nowrap;">
                        <input
                          type="text"
                          style="flex: 1;"
                          bind:value={slice.title}
                          placeholder="Slice title"
                          required
                        />
                        {#if agentProfiles.length > 0}
                          <select
                            aria-label={`Agent profile for ${slice.key || `slice ${idx + 1}`}`}
                            style="max-width: 170px;"
                            bind:value={slice.agent}
                          >
                            <option value="">Workflow default</option>
                            {#each agentProfiles as p (p.id)}
                              <option value={p.id}>{p.label}</option>
                            {/each}
                          </select>
                        {/if}
                        {#if swarmSlices.length > 1}
                          <button
                            type="button"
                            class="ghost small"
                            onclick={() => removeSwarmSliceRow(idx)}
                          >
                            ×
                          </button>
                        {/if}
                      </div>
                    </div>
                    <textarea
                      rows="2"
                      bind:value={slice.prompt}
                      placeholder="Scoped instructions for this slice…"
                      required
                    ></textarea>
                  </div>
                {/each}
              </div>
              <div class="row" style="gap: 6px;">
                <button
                  type="submit"
                  class="primary small"
                  disabled={startingSwarm}
                >
                  {startingSwarm ? "Swarming…" : "Launch Swarm"}
                </button>
                <button
                  type="button"
                  class="ghost small"
                  onclick={() => (showSwarmForm = false)}
                >
                  Cancel
                </button>
              </div>
            </form>
          {/if}

          <!-- Swarm child slices -->
          {#if swarmChildRuns.length > 0}
            <section class="panel stack" style="gap: 8px;">
              <h4 style="margin: 0; font-size: 13.5px;">
                Swarm Slices ({swarmChildRuns.length})
              </h4>
              <div class="exec-swarm-grid">
                {#each swarmChildRuns as child (child.id)}
                  <button
                    type="button"
                    class="card"
                    style="text-align: left;"
                    onclick={() => onOpenWorkflowRun(child.id)}
                  >
                    <div class="between" style="gap: 6px;">
                      <span class="mono" style="font-weight: 600; font-size: 12px;">
                        {child.slice_key ?? shortId(child.id)}
                      </span>
                      <span class="pill {child.status}">{child.status}</span>
                    </div>
                    {#if child.slice_title}
                      <div style="font-size: 12.5px; margin-top: 3px;">
                        {child.slice_title}
                      </div>
                    {/if}
                    <div class="meta mono" style="margin-top: 5px; font-size: 11px;">
                      {child.branch ?? "—"} · {formatCost(child.total_cost_usd)}
                    </div>
                  </button>
                {/each}
              </div>
            </section>
          {/if}

          <!-- Workflow run history -->
          <section class="panel stack" style="gap: 8px;">
            <h4 style="margin: 0; font-size: 13.5px;">
              Workflow Runs ({topLevelWorkflowRuns.length})
            </h4>
            {#if topLevelWorkflowRuns.length === 0}
              <p class="meta" style="margin: 0;">
                No workflow runs started for this plan yet.
              </p>
            {:else}
              <div class="stack" style="gap: 6px;">
                {#each topLevelWorkflowRuns as wr (wr.id)}
                  <div class="exec-run-row">
                    <div class="stack" style="gap: 3px; min-width: 0;">
                      <div class="row" style="gap: 6px; flex-wrap: wrap;">
                        <button
                          type="button"
                          class="ghost small mono"
                          style="padding: 0; font-weight: 600;"
                          onclick={() => onOpenWorkflowRun(wr.id)}
                        >
                          {wr.id}
                        </button>
                        <span class="pill {wr.status}">{wr.status}</span>
                        {#if wr.current_step}
                          <span class="pill mono">{wr.current_step}</span>
                        {/if}
                        <span class="meta mono">v{wr.workflow_version}</span>
                      </div>
                      <div class="meta mono" style="font-size: 11.5px;">
                        {workflowName(wr.workflow_id)}
                        {#if wr.branch} · {wr.branch}{/if}
                        · loop {wr.loop_count}
                        · {formatTokens(wr.total_input_tokens + wr.total_output_tokens)} tok
                        · {formatCost(wr.total_cost_usd)}
                        · {formatTime(wr.started_at)}
                      </div>
                    </div>
                    <div class="row" style="gap: 6px;">
                      <button
                        type="button"
                        class="small"
                        onclick={() => onOpenWorkflowRun(wr.id)}
                      >
                        DAG →
                      </button>
                    </div>
                  </div>
                {/each}
              </div>
            {/if}
          </section>

          <!-- Step & Plan Runs with live log toggle -->
          <section class="panel stack" style="gap: 8px;">
            <div class="between">
              <h4 style="margin: 0; font-size: 13.5px;">
                Runs ({projectRuns.length})
              </h4>
              <button
                type="button"
                class="ghost small"
                onclick={() => void loadRuns()}
              >
                Refresh
              </button>
            </div>
            {#if projectRuns.length === 0}
              <p class="meta" style="margin: 0;">No runs enqueued yet.</p>
            {:else}
              <div class="stack" style="gap: 8px;">
                {#each projectRuns as run (run.id)}
                  <div class="exec-run-item">
                    <div class="between" style="gap: 8px; flex-wrap: wrap;">
                      <div class="row" style="gap: 6px; flex-wrap: wrap;">
                        <button
                          type="button"
                          class="ghost small mono"
                          style="padding: 0; font-weight: 600;"
                          onclick={() => onOpenRun(run.id)}
                        >
                          {run.id}
                        </button>
                        <span class="pill {run.status}">{run.status}</span>
                        {#if run.outcome}
                          <span class="pill {run.outcome}">{run.outcome}</span>
                        {/if}
                        {#if run.step_key}
                          <span class="pill mono">{run.step_key} #{run.attempt}</span>
                        {/if}
                        <span class="meta mono">{run.agent_name}</span>
                      </div>
                      <div class="row" style="gap: 6px;">
                        <button
                          type="button"
                          class="small"
                          onclick={() => toggleRunLogs(run.id)}
                        >
                          {openLogRunId === run.id ? "Hide logs" : "Logs"}
                        </button>
                        {#if run.status === "queued" || run.status === "running"}
                          <button
                            type="button"
                            class="small danger"
                            onclick={() => void cancelRun(run.id)}
                          >
                            Cancel
                          </button>
                        {/if}
                      </div>
                    </div>

                    <div class="meta mono" style="font-size: 11px; margin-top: 4px;">
                      {#if run.branch}branch: {run.branch} · {/if}
                      {formatTokens(run.input_tokens + run.output_tokens)} tok ·
                      {formatCost(run.cost_usd)} ·
                      {formatTime(run.created_at)}
                    </div>

                    {#if run.output_comment}
                      <div class="exec-run-comment">{run.output_comment}</div>
                    {/if}
                    {#if run.error}
                      <div class="exec-run-err mono">{run.error}</div>
                    {/if}
                    {#if openLogRunId === run.id}
                      <pre class="plan-run-log mono">{runLogLines.length > 0
                          ? runLogLines.join("\n")
                          : "No log output yet."}</pre>
                    {/if}
                  </div>
                {/each}
              </div>
            {/if}
          </section>
        </div>
      {:else}
        <div class="stack" style="gap: 12px;">
          <LedgerPanel
            project={proj}
            onViewDiff={() => openPlanSpec("diff")}
            onOpenSpec={() => openPlanSpec("read")}
            onOpenRun={onOpenRun}
            onLedgerMetaChange={(meta) => {
              ledgerEntryCount = meta.totalEntries;
              openSpecCommentCount = meta.openCommentCount;
              loadedSpecVersion = meta.specVersion;
              loadedRevisionCount = meta.revisionCount;
            }}
          />

          <section class="panel stack" style="gap: 10px;">
            <h4 style="margin: 0; font-size: 13.5px;">
              Plan Comments ({projectComments.length})
            </h4>
            {#if projectComments.length > 0}
              <div class="stack" style="gap: 8px;">
                {#each projectComments as c (c.id)}
                  <div class="exec-comment-card">
                    <div class="between meta" style="font-size: 11.5px; margin-bottom: 4px;">
                      <span class="mono" style="font-weight: 600; color: var(--text);">
                        {c.agent}
                      </span>
                      <span class="mono">
                        {#if c.workflow_run_id}{shortId(c.workflow_run_id)} · {/if}
                        {formatTime(c.created_at)}
                      </span>
                    </div>
                    <div style="white-space: pre-wrap; font-size: 12.5px;">
                      {c.body}
                    </div>
                  </div>
                {/each}
              </div>
            {/if}

            <form class="stack" style="gap: 8px;" onsubmit={postPlanComment}>
              <textarea
                rows="2"
                bind:value={newPlanComment}
                placeholder="Add a comment or handoff note to this plan…"
              ></textarea>
              <div class="row">
                <button
                  type="submit"
                  class="primary small"
                  disabled={postingComment || !newPlanComment.trim()}
                >
                  {postingComment ? "Posting…" : "Post Comment"}
                </button>
              </div>
            </form>
          </section>
        </div>
      {/if}
    {/if}
  </main>
</div>

<style>
  .exec-pipeline {
    display: flex;
    align-items: center;
    gap: 6px;
    overflow-x: auto;
    padding: 4px 0;
  }
  .exec-step-wrap {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }
  .exec-step {
    min-width: 128px;
    padding: 8px 10px;
    border-radius: 8px;
    border: 1px solid var(--border);
    background: var(--surface-muted);
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .exec-step.st-active {
    border-color: var(--running-border);
    background: var(--info-bg);
  }
  .exec-step.st-waiting,
  .exec-step.st-paused {
    border-color: var(--warn-border);
    background: var(--warn-bg);
  }
  .exec-step.st-completed {
    border-color: var(--ok-border);
    background: var(--ok-bg);
  }
  .exec-step.st-failed {
    border-color: var(--danger-border);
    background: var(--danger-bg);
  }
  .exec-step-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
  }
  .exec-step-key {
    font-size: 10.5px;
    color: var(--text-muted);
  }
  .exec-step-kind {
    font-size: 9.5px;
    padding: 1px 5px;
  }
  .exec-step-name {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text);
  }
  .exec-step-arrow {
    color: var(--text-muted);
    font-size: 13px;
  }
  .exec-controls {
    padding: 10px 12px;
    background: var(--surface-muted);
  }
  .exec-swarm-grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
    gap: 8px;
  }
  .exec-run-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 9px 12px;
    border-radius: 8px;
    border: 1px solid var(--border);
    background: var(--surface-muted);
  }
  .exec-run-item {
    padding: 9px 12px;
    border-radius: 8px;
    border: 1px solid var(--border);
    background: var(--surface-muted);
  }
  .exec-run-comment {
    margin-top: 6px;
    padding-top: 6px;
    border-top: 1px dashed var(--border);
    font-size: 12px;
    color: var(--text-secondary);
    white-space: pre-wrap;
  }
  .exec-run-err {
    margin-top: 4px;
    font-size: 11.5px;
    color: var(--danger-text);
    word-break: break-word;
  }
  .plan-run-log {
    margin: 8px 0 0;
    padding: 8px 10px;
    max-height: 220px;
    overflow: auto;
    border-radius: 6px;
    border: 1px solid var(--border);
    background: var(--surface);
    color: var(--text-secondary);
    font-size: 11px;
    line-height: 1.45;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .exec-comment-card {
    padding: 9px 12px;
    border-radius: 8px;
    border: 1px solid var(--border);
    background: var(--surface-muted);
  }
</style>
