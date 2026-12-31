<script lang="ts">
  import { orderIssues } from "../lib/orderIssues";
  import LedgerPanel from "./LedgerPanel.svelte";
  import MarkdownBody from "./MarkdownBody.svelte";
  import SpecPanel from "./SpecPanel.svelte";
  import type {
    AgentProfile,
    ApprovalStatus,
    Attachment,
    Comment,
    Issue,
    IssueState,
    Link,
    Milestone,
    PlanReviewResponse,
    PlanStatus,
    ProjectDetail,
    ProjectEvent,
    ProjectSummary,
    Run,
    StartBuildResponse,
    WorkflowDetail,
    WorkflowRun,
  } from "../lib/types";
  import {
    api,
    formatCost,
    formatTime,
    formatTokens,
    leaseText,
    parseCheckboxes,
  } from "../lib/api";
  import { openContextMenu } from "../lib/contextMenu.svelte";
  import { routeUrl } from "../lib/router";
  import { toast, toastError } from "../lib/toasts.svelte";

  let {
    projects,
    issues,
    workflows,
    showArchived,
    selectedProjectId,
    selectedIssueId,
    onToggleShowArchived,
    onSelectProject,
    onSelectIssue,
    onOpenWorkflowRun,
    onRefresh,
  }: {
    projects: ProjectSummary[];
    issues: Issue[];
    workflows: WorkflowDetail[];
    showArchived: boolean;
    selectedProjectId: string | null;
    selectedIssueId: string | null;
    onToggleShowArchived: (v: boolean) => void;
    onSelectProject: (id: string | null) => void;
    onSelectIssue: (id: string | null) => void;
    onOpenWorkflowRun: (workflowRunId: string) => void;
    onRefresh: () => Promise<void>;
  } = $props();

  const ALL_STATES: IssueState[] = [
    "backlog",
    "todo",
    "in_progress",
    "in_review",
    "done",
    "canceled",
  ];

  const QUICK_MOVE_STATES: { state: IssueState; label: string }[] = [
    { state: "todo", label: "Todo" },
    { state: "in_progress", label: "In Progress" },
    { state: "in_review", label: "In Review" },
    { state: "done", label: "Done" },
    { state: "canceled", label: "Canceled" },
  ];

  function stateLabel(state: IssueState): string {
    switch (state) {
      case "backlog":
        return "Backlog";
      case "todo":
        return "Todo";
      case "in_progress":
        return "In Progress";
      case "in_review":
        return "In Review";
      case "done":
        return "Done";
      case "canceled":
        return "Canceled";
    }
  }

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

  function safeUrl(raw: string): string | null {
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

  let projectDetail = $state<ProjectDetail | null>(null);
  let projectStatus = $state<PlanStatus | null>(null);
  let loadingProject = $state(false);
  let projectTab = $state<"issues" | "spec" | "ledger" | "runs">("issues");
  let cancelingRunId = $state<string | null>(null);

  let projectRuns = $derived.by(() => {
    if (!selectedProjectId) return [];
    const issueIds = new Set(
      (projectDetail?.issues ?? []).map((i) => i.id),
    );
    return queueRuns
      .filter(
        (r) =>
          r.project_id === selectedProjectId ||
          (r.issue_id != null && issueIds.has(r.issue_id)),
      )
      .sort((a, b) => (b.created_at ?? 0) - (a.created_at ?? 0));
  });

  async function cancelPlanRun(runId: string) {
    if (!window.confirm(`Cancel run ${runId}?`)) return;
    cancelingRunId = runId;
    try {
      await api("POST", `/runs/${encodeURIComponent(runId)}/cancel`);
      toast(`Canceled ${runId}.`);
      await loadQueueRuns();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      cancelingRunId = null;
    }
  }
  let openLogRunId = $state<string | null>(null);
  let runLogLines = $state<string[]>([]);
  let runLogSeq = $state(0);

  async function pollRunLogs(runId: string) {
    try {
      const res = await api<{ lines: { seq: number; text: string }[]; next_seq: number }>(
        "GET",
        `/runs/${encodeURIComponent(runId)}/logs?after=${runLogSeq}`,
      );
      if (openLogRunId !== runId) return;
      if (res.lines.length > 0) {
        runLogLines = [...runLogLines, ...res.lines.map((l) => l.text)].slice(-500);
        runLogSeq = res.next_seq;
      }
    } catch {
      // Best-effort live log polling.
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
    const timer = setInterval(() => void pollRunLogs(rid), 1000);
    return () => clearInterval(timer);
  });

  let specMode = $state<"read" | "edit" | "diff">("read");
  let openSpecCommentCount = $state(0);
  let loadedSpecVersion = $state<number | null>(null);
  let loadedRevisionCount = $state(0);
  let ledgerEntryCount = $state(0);

  function openPlanSpec(targetMode: "read" | "edit" | "diff" = "read") {
    specMode = targetMode;
    projectTab = "spec";
  }

  function compactNotePreview(raw: string): string {
    return raw
      .split(/\r?\n/)
      .map((line) => line.replace(/^\s*#{1,6}\s+/, "").trim())
      .filter(Boolean)
      .join(" · ");
  }

  let nowSec = $state(Math.floor(Date.now() / 1000));

  // Plans rail filter & inline Add Task toggle
  let planFilter = $state("");
  let showAddTask = $state(false);
  let filteredProjects = $derived.by(() => {
    const q = planFilter.trim().toLowerCase();
    if (!q) return projects;
    return projects.filter(
      (p) =>
        p.name.toLowerCase().includes(q) ||
        (p.repo ?? "").toLowerCase().includes(q),
    );
  });

  // All Issues filter
  let stateFilter = $state<"all" | IssueState>("all");

  // New Plan form
  let showNewPlan = $state(false);
  let newPlanName = $state("");
  let newPlanSummary = $state("");
  let newPlanSpec = $state("");
  let newPlanRepo = $state("");
  let newPlanDefaultBranch = $state("");
  let creatingPlan = $state(false);

  // Edit Repo inline form
  let showEditRepo = $state(false);
  let editRepo = $state("");
  let editDefaultBranch = $state("");
  let savingRepo = $state(false);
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
      if (selected) {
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
      }
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  // Agent profiles & Edit Builder inline form
  let agentProfiles = $state<AgentProfile[]>([]);
  let queueRuns = $state<Run[]>([]);
  let showEditBuilder = $state(false);
  let editBuildAgent = $state("");
  let savingBuilder = $state(false);
  let startingBuild = $state(false);

  // Approval / Request Changes
  let showChangesBox = $state(false);
  let changesNote = $state("");
  let submittingApproval = $state(false);

  let defaultBuildProfile = $derived(
    agentProfiles.find(
      (p) =>
        p.is_default_build ||
        (Array.isArray(p.default_roles) && p.default_roles.includes("build")),
    ) ?? null,
  );

  function resolveBuilderInfo(buildAgent: string | null | undefined): {
    label: string | null;
    isExplicit: boolean;
    isConfigured: boolean;
  } {
    const raw = (buildAgent ?? "").trim();
    if (raw) {
      const match = agentProfiles.find((p) => p.id === raw || p.label === raw);
      return {
        label: match ? match.label : raw,
        isExplicit: true,
        isConfigured: true,
      };
    }
    if (defaultBuildProfile) {
      return {
        label: defaultBuildProfile.label,
        isExplicit: false,
        isConfigured: true,
      };
    }
    return {
      label: null,
      isExplicit: false,
      isConfigured: false,
    };
  }

  async function loadAgentProfiles() {
    try {
      const list = await api<AgentProfile[]>("GET", "/agent-profiles");
      agentProfiles = Array.isArray(list) ? list : [];
    } catch {
      // Non-fatal: keep existing list if profiles endpoint is unavailable.
    }
  }

  async function loadQueueRuns() {
    try {
      const list = await api<Run[]>("GET", "/runs?limit=100");
      queueRuns = Array.isArray(list) ? list : [];
    } catch {
      // Non-fatal: keep existing list if runs endpoint is unavailable.
    }
  }

  let activeBuildRun = $derived(
    selectedProjectId
      ? (queueRuns.find(
          (r) =>
            r.project_id === selectedProjectId &&
            (r.trigger_kind === "plan_build" || r.trigger_kind === "workflow") &&
            (r.status === "queued" || r.status === "running"),
        ) ?? null)
      : null,
  );

  let selectedProjectIssues = $derived(
    selectedProjectId
      ? projectDetail && projectDetail.project.id === selectedProjectId
        ? projectDetail.issues
        : issues.filter((i) => i.project === selectedProjectId)
      : [],
  );

  let selectedProjectReadyCount = $derived.by(() => {
    const list = selectedProjectIssues;
    const links =
      projectDetail && projectDetail.project.id === selectedProjectId
        ? projectDetail.links
        : [];
    const unfinishedIds = new Set(
      list
        .filter((i) => i.state !== "done" && i.state !== "canceled")
        .map((i) => i.id),
    );
    const blockedIds = new Set(
      links
        .filter((l) => l.kind === "blocks" && unfinishedIds.has(l.issue))
        .map((l) => l.other),
    );
    return list.filter((i) => i.state === "todo" && !blockedIds.has(i.id)).length;
  });

  function issueTitleById(id: string | null | undefined): string {
    if (!id) return "";
    return (
      selectedProjectIssues.find((i) => i.id === id)?.title ??
      issues.find((i) => i.id === id)?.title ??
      ""
    );
  }

  function formatTriggerLabel(kind: string): string {
    switch (kind) {
      case "plan_build":
        return "Whole-spec build";
      case "workflow":
      case "workflow_step":
        return "Workflow";
      case "plan_review":
        return "Plan review";
      case "schedule":
        return "Schedule";
      case "webhook":
        return "Webhook";
      default:
        return kind.replace(/_/g, " ");
    }
  }

  // Quick Add Issue form
  let newIssueTitle = $state("");
  let newIssueBody = $state("");
  let newIssueMilestone = $state("");
  let newIssuePriority = $state("0");
  let addingIssue = $state(false);

  // Issue detail state
  let comments = $state<Comment[]>([]);
  let attachments = $state<Attachment[]>([]);
  let issueLinks = $state<Link[]>([]);
  let selectedBlockerId = $state("");
  let busyLink = $state(false);
  let allWorkflowRuns = $state<WorkflowRun[]>([]);
  let issueWorkflowRuns = $state<WorkflowRun[]>([]);
  let issueStandaloneRuns = $state<Run[]>([]);
  let hasActiveIssueRun = $derived(
    issueWorkflowRuns.some(
      (r) =>
        r.status === "running" ||
        r.status === "waiting" ||
        r.status.startsWith("paused"),
    ) ||
      issueStandaloneRuns.some(
        (r) => r.status === "queued" || r.status === "running",
      ),
  );
  let selectedWorkflowId = $state("");
  let startingWorkflow = $state(false);
  let lastStartedRun = $state<WorkflowRun | null>(null);
  let loadingDetail = $state(false);
  let newComment = $state("");
  let postingComment = $state(false);
  let newAttachUrl = $state("");
  let newAttachLabel = $state("");
  let addingAttachment = $state(false);
  let busyAction = $state(false);
  let busyCheckIndex = $state<number | null>(null);
  let detailTab = $state<"overview" | "comments" | "runs" | "links">("overview");
  let showFullDescription = $state(false);
  let expandedCommentIds = $state<Record<number, boolean>>({});

  interface ParsedCriterion {
    index: number;
    ticked: boolean;
    markdown: string;
    depth: number;
  }

  function displayIssueId(id: string): string {
    return id.length <= 16 ? id : id.slice(0, 13);
  }

  function matchCheckboxLine(line: string): {
    indent: number;
    ticked: boolean;
    text: string;
  } | null {
    let indent = 0;
    for (let i = 0; i < line.length; i++) {
      if (line[i] === " ") indent += 1;
      else if (line[i] === "\t") indent += 2;
      else break;
    }
    const trimmed = line.replace(/^[ \t]+/, "");
    const rest = trimmed.startsWith("- ")
      ? trimmed.slice(2)
      : trimmed.startsWith("* ")
        ? trimmed.slice(2)
        : null;
    if (!rest || rest[0] !== "[") return null;
    const mark = rest[1];
    if (rest[2] !== "]") return null;
    if (mark !== " " && mark !== "x" && mark !== "X") return null;
    const after = rest.slice(3);
    if (after.length > 0 && after[0] !== " " && after[0] !== "\t") return null;
    return {
      indent,
      ticked: mark === "x" || mark === "X",
      text: after.trim(),
    };
  }

  function isChecklistOnlyHeading(line: string): boolean {
    const t = line.trim();
    if (/^#{1,6}\s+\S/.test(t)) return true;
    return /^(?:\*\*|__)?(?:acceptance\s+criteria|criteria|checklist|definition\s+of\s+done)(?:\*\*|__)?:?$/i.test(
      t,
    );
  }

  function splitIssueBody(body: string | null | undefined): {
    prose: string;
    criteria: ParsedCriterion[];
  } {
    if (!body) return { prose: "", criteria: [] };
    const lines = body.replace(/\r\n/g, "\n").split("\n");
    const criteria: ParsedCriterion[] = [];
    const kept: (string | null)[] = new Array(lines.length).fill(null);
    const extractedAt: boolean[] = new Array(lines.length).fill(false);

    let checkboxSeq = 0;
    let fenceMarker: string | null = null;
    let i = 0;

    while (i < lines.length) {
      const line = lines[i];
      const trimmedStart = line.replace(/^[ \t]+/, "");
      const fenceMatch = trimmedStart.match(/^(`{3,}|~{3,})/);
      if (fenceMatch) {
        const markerChar = fenceMatch[1][0];
        const markerLen = fenceMatch[1].length;
        if (!fenceMarker) {
          fenceMarker = markerChar.repeat(markerLen);
        } else if (
          trimmedStart.startsWith(fenceMarker[0].repeat(fenceMarker.length)) &&
          trimmedStart.slice(fenceMarker.length).trim() === ""
        ) {
          fenceMarker = null;
        }
        kept[i] = line;
        i += 1;
        continue;
      }

      const cb = matchCheckboxLine(line);
      if (cb) {
        checkboxSeq += 1;
        const idx = checkboxSeq;
        if (fenceMarker) {
          kept[i] = line;
          criteria.push({
            index: idx,
            ticked: cb.ticked,
            markdown: cb.text || "(empty criterion)",
            depth: 0,
          });
          i += 1;
          continue;
        }

        extractedAt[i] = true;
        const subLines: string[] = [];
        let j = i + 1;
        while (j < lines.length) {
          const next = lines[j];
          if (next.trim() === "") {
            let k = j + 1;
            while (k < lines.length && lines[k].trim() === "") k += 1;
            if (k < lines.length) {
              const look = lines[k];
              if (!matchCheckboxLine(look)) {
                let lookIndent = 0;
                for (let c = 0; c < look.length; c++) {
                  if (look[c] === " ") lookIndent += 1;
                  else if (look[c] === "\t") lookIndent += 2;
                  else break;
                }
                if (lookIndent > cb.indent && !/^[ \t]*(`{3,}|~{3,})/.test(look)) {
                  subLines.push("");
                  j += 1;
                  continue;
                }
              }
            }
            break;
          }
          if (matchCheckboxLine(next)) break;
          if (/^[ \t]*(`{3,}|~{3,})/.test(next)) break;
          let nextIndent = 0;
          for (let c = 0; c < next.length; c++) {
            if (next[c] === " ") nextIndent += 1;
            else if (next[c] === "\t") nextIndent += 2;
            else break;
          }
          if (nextIndent > cb.indent) {
            const stripCols = Math.min(cb.indent + 2, nextIndent);
            let cols = 0;
            let cut = 0;
            while (cut < next.length && cols < stripCols) {
              cols += next[cut] === "\t" ? 2 : 1;
              cut += 1;
            }
            subLines.push(next.slice(cut));
            extractedAt[j] = true;
            j += 1;
          } else {
            break;
          }
        }

        const md =
          subLines.length > 0
            ? `${cb.text}\n${subLines.join("\n")}`
            : cb.text || "(empty criterion)";
        criteria.push({
          index: idx,
          ticked: cb.ticked,
          markdown: md,
          depth: cb.indent >= 2 ? 1 : 0,
        });
        i = j;
        continue;
      }

      kept[i] = line;
      i += 1;
    }

    if (criteria.length === 0) {
      return { prose: body.trim(), criteria: [] };
    }

    for (let h = 0; h < lines.length; h++) {
      const hLine = kept[h];
      if (hLine === null || !isChecklistOnlyHeading(hLine)) continue;
      let hadExtracted = false;
      let hasRemainingContent = false;
      for (let m = h + 1; m < lines.length; m++) {
        const mOrig = lines[m];
        if (kept[m] !== null && /^#{1,6}\s+\S/.test(mOrig.trim())) {
          break;
        }
        if (extractedAt[m]) hadExtracted = true;
        if (kept[m] !== null && kept[m]!.trim() !== "") {
          hasRemainingContent = true;
          break;
        }
      }
      if (hadExtracted && !hasRemainingContent) {
        kept[h] = null;
      }
    }

    const prose = kept
      .filter((l): l is string => l !== null)
      .join("\n")
      .replace(/\n{3,}/g, "\n\n")
      .trim();

    return { prose, criteria };
  }

  function workflowName(workflowId: string): string {
    return (
      workflows.find((w) => w.workflow.id === workflowId)?.workflow.name ??
      workflowId
    );
  }

  function latestRunForIssue(issueId: string): WorkflowRun | null {
    const fromIssue = selectedIssueId === issueId ? issueWorkflowRuns : [];
    const fromAll = allWorkflowRuns.filter((r) => r.issue_id === issueId);
    const candidates = [...fromIssue, ...fromAll];
    if (candidates.length === 0) return null;
    candidates.sort((a, b) => b.started_at - a.started_at);
    return candidates[0];
  }

  let projectLoadSeq = 0;
  let detailLoadSeq = 0;

  // Live 1-second tick for lease countdowns.
  $effect(() => {
    const interval = setInterval(() => {
      nowSec = Math.floor(Date.now() / 1000);
    }, 1000);
    return () => clearInterval(interval);
  });

  // Keep queue runs fresh.
  $effect(() => {
    void loadAgentProfiles();
    void loadQueueRuns();
    const runsTimer = setInterval(() => {
      void loadQueueRuns();
    }, 10_000);
    return () => {
      clearInterval(runsTimer);
    };
  });

  async function copyText(text: string, label: string) {
    try {
      await navigator.clipboard.writeText(text);
      toast(`Copied ${label}: ${text}`);
    } catch {
      toastError(`Could not copy ${label} to clipboard.`);
    }
  }

  // Keep selectedWorkflowId defaulted to an available workflow.
  $effect(() => {
    if (workflows.length === 0) {
      selectedWorkflowId = "";
      return;
    }
    if (
      !selectedWorkflowId ||
      !workflows.some((w) => w.workflow.id === selectedWorkflowId)
    ) {
      selectedWorkflowId = workflows[0].workflow.id;
    }
  });

  // Clear archived selection only when the user turns off "Show archived",
  // never during initial load before `projects` arrives (so deep links survive cold reload).
  let lastShowArchived: boolean | undefined = undefined;
  $effect(() => {
    const arch = showArchived;
    if (lastShowArchived === true && !arch && selectedProjectId) {
      const proj =
        projects.find((p) => p.id === selectedProjectId) ?? projectDetail?.project;
      if (proj?.archived_at) {
        onSelectProject(null);
      }
    }
    lastShowArchived = arch;
  });

  async function loadProject(projectId: string, includeArchived: boolean) {
    const seq = ++projectLoadSeq;
    loadingProject = true;
    try {
      const encoded = encodeURIComponent(projectId);
      const [detail, status, wfRuns, reviewSummary, projectEvents] =
        await Promise.all([
          api<ProjectDetail>(
            "GET",
            `/projects/${encoded}?include_archived=${includeArchived ? "true" : "false"}`,
          ),
          api<PlanStatus>("GET", `/projects/${encoded}/status`),
          api<WorkflowRun[]>("GET", "/workflow-runs"),
          api<PlanReviewResponse>("GET", `/projects/${encoded}/reviews`).catch(
            () => null,
          ),
          api<ProjectEvent[]>("GET", `/projects/${encoded}/events`).catch(
            () => null,
          ),
        ]);
      if (seq !== projectLoadSeq) return;
      projectDetail = detail;
      projectStatus = status;
      allWorkflowRuns = wfRuns;
      if (reviewSummary) {
        openSpecCommentCount = reviewSummary.comments.filter(
          (c) => c.status === "open",
        ).length;
        loadedSpecVersion = reviewSummary.spec_version;
        loadedRevisionCount = reviewSummary.revisions?.length ?? 0;
      }
      const proj = detail.project;
      const revCount =
        reviewSummary && (reviewSummary.revisions?.length ?? 0) > 0
          ? reviewSummary.revisions.length
          : reviewSummary?.spec || proj.spec
            ? 1
            : 0;
      const commentCount = reviewSummary?.comments?.length ?? 0;
      const recordedReviews = Array.isArray(projectEvents)
        ? projectEvents.filter(
            (ev) =>
              ev.kind === "plan_reviewed" || ev.kind === "approval_changed",
          ).length
        : 0;
      const recordedActivity = Array.isArray(projectEvents)
        ? projectEvents.filter(
            (ev) =>
              ev.kind === "claimed" ||
              ev.kind === "build_started" ||
              ev.kind === "run_completed" ||
              ev.kind === "run_canceled" ||
              ev.kind === "completed" ||
              ev.kind === "step_completed",
          ).length
        : 0;
      const fallbackReview =
        recordedReviews === 0 &&
        (proj.approval_status !== "draft" ||
          Boolean(proj.approval_note && proj.approval_note.trim()))
          ? 1
          : 0;
      ledgerEntryCount =
        recordedReviews +
        recordedActivity +
        fallbackReview +
        revCount +
        commentCount;
    } catch (err) {
      if (seq !== projectLoadSeq) return;
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      if (seq === projectLoadSeq) loadingProject = false;
    }
  }

  let lastLoadedProjectId: string | null = null;
  $effect(() => {
    const pid = selectedProjectId;
    const arch = showArchived;
    if (pid !== lastLoadedProjectId) {
      const wasInitial = lastLoadedProjectId === null;
      lastLoadedProjectId = pid;
      showChangesBox = false;
      changesNote = "";
      showEditRepo = false;
      editRepo = "";
      editDefaultBranch = "";
      showEditBuilder = false;
      editBuildAgent = "";
      newIssueMilestone = "";
      specMode = "read";
      openSpecCommentCount = 0;
      loadedSpecVersion = null;
      loadedRevisionCount = 0;
      ledgerEntryCount = 0;
      if (wasInitial || selectedIssueId || !pid) {
        projectTab = "issues";
      }
    }
    if (!pid) {
      projectDetail = null;
      projectStatus = null;
      allWorkflowRuns = [];
      return;
    }
    void loadProject(pid, arch);
  });

  let lastTrackedIssueId: string | null = selectedIssueId;
  $effect(() => {
    const id = selectedIssueId;
    if (id !== lastTrackedIssueId) {
      lastTrackedIssueId = id;
      if (id && (projectTab === "spec" || projectTab === "ledger" || projectTab === "runs")) {
        projectTab = "issues";
      }
    }
  });

  async function loadIssueDetail(issueId: string) {
    const seq = ++detailLoadSeq;
    loadingDetail = true;
    try {
      const encoded = encodeURIComponent(issueId);
      const [loadedComments, loadedAttachments, loadedLinks, loadedRuns, loadedAllRuns] =
        await Promise.all([
          api<Comment[]>("GET", `/issues/${encoded}/comments`),
          api<Attachment[]>("GET", `/issues/${encoded}/attachments`),
          api<Link[]>("GET", `/issues/${encoded}/links`),
          api<WorkflowRun[]>("GET", `/workflow-runs?issue_id=${encoded}`),
          api<Run[]>("GET", `/runs?limit=200`),
        ]);
      if (seq !== detailLoadSeq) return;
      comments = loadedComments;
      attachments = loadedAttachments;
      issueLinks = Array.isArray(loadedLinks) ? loadedLinks : [];
      issueWorkflowRuns = loadedRuns;
      issueStandaloneRuns = Array.isArray(loadedAllRuns)
        ? loadedAllRuns.filter((r) => r.issue_id === issueId && !r.workflow_run_id)
        : [];
    } catch (err) {
      if (seq !== detailLoadSeq) return;
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      if (seq === detailLoadSeq) loadingDetail = false;
    }
  }

  $effect(() => {
    const id = selectedIssueId;
    lastStartedRun = null;
    selectedBlockerId = "";
    detailTab = "overview";
    showFullDescription = false;
    expandedCommentIds = {};
    if (!id) {
      comments = [];
      attachments = [];
      issueLinks = [];
      issueWorkflowRuns = [];
      issueStandaloneRuns = [];
      return;
    }
    void loadIssueDetail(id);
  });

  async function refreshAll() {
    await Promise.all([onRefresh(), loadAgentProfiles(), loadQueueRuns()]);
    if (selectedProjectId) {
      await loadProject(selectedProjectId, showArchived);
    }
    if (selectedIssueId) {
      await loadIssueDetail(selectedIssueId);
    }
  }

  let selectedProjectSummary = $derived(
    selectedProjectId
      ? (projects.find((p) => p.id === selectedProjectId) ?? null)
      : null,
  );

  let selectedIssue = $derived.by(() => {
    if (!selectedIssueId) return null;
    const fromProject = projectDetail?.issues.find((i) => i.id === selectedIssueId);
    if (fromProject) return fromProject;
    return issues.find((i) => i.id === selectedIssueId) ?? null;
  });

  let blockedByMap = $derived.by(() => {
    const map = new Map<string, string[]>();
    if (projectStatus) {
      for (const entry of projectStatus.blocked) {
        map.set(entry.issue.id, entry.blocked_by);
      }
    }
    return map;
  });

  let filteredAllIssues = $derived.by(() => {
    if (stateFilter === "all") return orderIssues(issues);
    return issues.filter((i) => i.state === stateFilter);
  });

  let doneCountInScope = $derived.by(() => {
    const list = selectedProjectId ? (projectDetail?.issues ?? []) : issues;
    return list.filter((i) => i.state === "done" && !i.archived_at).length;
  });

  interface MilestoneGroup {
    milestone: Milestone | null;
    items: Issue[];
  }

  let milestoneGroups = $derived.by((): MilestoneGroup[] => {
    if (!projectDetail) return [];
    const sortedMilestones = [...projectDetail.milestones].sort(
      (a, b) => a.position - b.position,
    );
    const ordered = orderIssues(projectDetail.issues);
    const knownIds = new Set(sortedMilestones.map((m) => m.id));
    const groups: MilestoneGroup[] = sortedMilestones.map((milestone) => ({
      milestone,
      items: ordered.filter((i) => i.milestone === milestone.id),
    }));
    const unassigned = ordered.filter(
      (i) => !i.milestone || !knownIds.has(i.milestone),
    );
    if (unassigned.length > 0 || groups.length === 0) {
      groups.push({ milestone: null, items: unassigned });
    }
    return groups;
  });

  let projectWorkflowRuns = $derived.by(() => {
    if (
      !selectedProjectId ||
      !projectDetail ||
      projectDetail.project.id !== selectedProjectId
    ) {
      return [];
    }
    const issueIds = new Set(projectDetail.issues.map((i) => i.id));
    return allWorkflowRuns.filter((r) => issueIds.has(r.issue_id));
  });

  type TaskUsage = { tokens: number; cost: number; runs: number };

  let taskUsageMap = $derived.by(() => {
    const map = new Map<string, TaskUsage>();
    const add = (issueId: string, tokens: number, cost: number) => {
      const prev = map.get(issueId) ?? { tokens: 0, cost: 0, runs: 0 };
      prev.tokens += Math.max(0, tokens);
      prev.cost += Math.max(0, cost);
      prev.runs += 1;
      map.set(issueId, prev);
    };
    for (const wfr of allWorkflowRuns) {
      const tok =
        (wfr.total_input_tokens ?? 0) +
        (wfr.total_output_tokens ?? 0) +
        (wfr.total_cache_read_tokens ?? 0);
      add(wfr.issue_id, tok, wfr.total_cost_usd ?? 0);
    }
    for (const r of queueRuns) {
      if (r.issue_id && !r.workflow_run_id) {
        const tok =
          (r.input_tokens ?? 0) +
          (r.output_tokens ?? 0) +
          (r.cache_read_tokens ?? 0);
        add(r.issue_id, tok, r.cost_usd ?? 0);
      }
    }
    return map;
  });

  let planCostRollup = $derived.by(() => {
    if (!selectedProjectId) return null;
    const planIssues =
      projectDetail && projectDetail.project.id === selectedProjectId
        ? projectDetail.issues
        : issues.filter((i) => i.project === selectedProjectId);
    let totalTokens = 0;
    let totalCost = 0;
    let doneCost = 0;
    let activeCost = 0;
    let billedTasks = 0;
    const segments: {
      issueId: string;
      title: string;
      tokens: number;
      cost: number;
      variant: "done" | "done-alt-1" | "done-alt-2" | "active" | "other";
    }[] = [];
    let doneIdx = 0;

    for (const issue of planIssues) {
      const u = taskUsageMap.get(issue.id);
      if (!u || (u.tokens === 0 && u.cost === 0)) continue;
      totalTokens += u.tokens;
      totalCost += u.cost;
      billedTasks += 1;
      let variant: "done" | "done-alt-1" | "done-alt-2" | "active" | "other" = "other";
      if (issue.state === "done") {
        doneCost += u.cost;
        variant =
          doneIdx % 3 === 0 ? "done" : doneIdx % 3 === 1 ? "done-alt-1" : "done-alt-2";
        doneIdx += 1;
      } else if (issue.state === "in_progress" || issue.state === "in_review") {
        activeCost += u.cost;
        variant = "active";
      }
      segments.push({
        issueId: issue.id,
        title: issue.title,
        tokens: u.tokens,
        cost: u.cost,
        variant,
      });
    }

    const totalWeight = totalCost > 0 ? totalCost : totalTokens;
    return {
      totalTokens,
      totalCost,
      doneCost,
      activeCost,
      billedTasks,
      totalTasks: planIssues.length,
      segments: segments.map((s) => ({
        ...s,
        pct: totalWeight > 0 ? ((totalCost > 0 ? s.cost : s.tokens) / totalWeight) * 100 : 0,
      })),
    };
  });

  let selectedIssueBodySplit = $derived(
    selectedIssue ? splitIssueBody(selectedIssue.body) : { prose: "", criteria: [] },
  );

  let selectedIssueMilestones = $derived.by(() => {
    if (!selectedIssue || !projectDetail) return [];
    if (selectedIssue.project !== projectDetail.project.id) return [];
    return [...projectDetail.milestones].sort((a, b) => a.position - b.position);
  });

  function lookupIssue(id: string): Issue | null {
    return (
      projectDetail?.issues.find((i) => i.id === id) ??
      issues.find((i) => i.id === id) ??
      null
    );
  }

  let blockedByLinks = $derived.by(() => {
    if (!selectedIssue) return [];
    return issueLinks.filter(
      (l) => l.kind === "blocks" && l.other === selectedIssue.id,
    );
  });

  let blocksLinks = $derived.by(() => {
    if (!selectedIssue) return [];
    return issueLinks.filter(
      (l) => l.kind === "blocks" && l.issue === selectedIssue.id,
    );
  });

  let activeBlockerLinks = $derived.by(() =>
    blockedByLinks.filter((l) => {
      const dep = lookupIssue(l.issue);
      return !dep || (dep.state !== "done" && dep.state !== "canceled");
    }),
  );

  let selectedIssueUsage = $derived(
    selectedIssue ? taskUsageMap.get(selectedIssue.id) : undefined,
  );
  let selectedIssueProseLines = $derived(
    selectedIssueBodySplit.prose ? selectedIssueBodySplit.prose.split("\n").length : 0,
  );
  let selectedIssueIsLongProse = $derived(
    selectedIssueProseLines > 22 || selectedIssueBodySplit.prose.length > 1500,
  );
  let selectedIssueTickedCount = $derived(
    selectedIssueBodySplit.criteria.filter((c) => c.ticked).length,
  );
  let totalIssueRunsCount = $derived(
    issueWorkflowRuns.length + issueStandaloneRuns.length,
  );
  let totalIssueLinksCount = $derived(
    blockedByLinks.length + blocksLinks.length + attachments.length,
  );
  let latestIssueWfRun = $derived(issueWorkflowRuns[0] ?? null);
  let latestIssueComment = $derived(
    comments.length > 0 ? comments[comments.length - 1] : null,
  );

  function isBlockerUnfinished(issueId: string): boolean {
    const dep = lookupIssue(issueId);
    return !dep || (dep.state !== "done" && dep.state !== "canceled");
  }

  function linkedIssueLabel(issueId: string): string {
    return lookupIssue(issueId)?.title ?? displayIssueId(issueId);
  }

  function linkedIssueTooltip(issueId: string, prefix = ""): string {
    const dep = lookupIssue(issueId);
    const base = dep ? `${dep.title} (${dep.id})` : issueId;
    return prefix ? `${prefix}: ${base}` : base;
  }

  function isVerboseOlderComment(comment: Comment, idx: number, total: number): boolean {
    if (total <= 1 || idx === total - 1) return false;
    return comment.body.length > 560 || comment.body.split("\n").length > 11;
  }

  let eligibleBlockers = $derived.by(() => {
    if (!selectedIssue) return [];
    const excluded = new Set<string>([
      selectedIssue.id,
      ...blockedByLinks.map((l) => l.issue),
    ]);
    const seen = new Set<string>();
    const sameProject: Issue[] = [];
    const otherProjects: Issue[] = [];
    const candidates = [
      ...(projectDetail?.issues ?? []),
      ...issues,
    ];
    for (const candidate of candidates) {
      if (candidate.archived_at) continue;
      if (excluded.has(candidate.id) || seen.has(candidate.id)) continue;
      seen.add(candidate.id);
      if (selectedIssue.project && candidate.project === selectedIssue.project) {
        sameProject.push(candidate);
      } else {
        otherProjects.push(candidate);
      }
    }
    return [...sameProject, ...otherProjects];
  });

  async function addBlocker(event: SubmitEvent) {
    event.preventDefault();
    if (!selectedIssue || !selectedBlockerId) return;
    const blockerId = selectedBlockerId;
    const targetId = selectedIssue.id;
    busyLink = true;
    await runAction(async () => {
      await api("POST", `/issues/${encodeURIComponent(blockerId)}/links`, {
        kind: "blocks",
        other: targetId,
      });
      selectedBlockerId = "";
      toast(`Added blocker ${blockerId.slice(0, 8)}.`);
      await refreshAll();
    }, true);
    busyLink = false;
  }

  async function removeBlocksLink(fromId: string, toId: string) {
    busyLink = true;
    await runAction(async () => {
      await api(
        "DELETE",
        `/issues/${encodeURIComponent(fromId)}/links?kind=blocks&other=${encodeURIComponent(toId)}`,
      );
      toast("Removed dependency.");
      await refreshAll();
    }, true);
    busyLink = false;
  }

  function selectProject(id: string | null) {
    onSelectProject(id);
    showChangesBox = false;
    changesNote = "";
    showEditRepo = false;
    editRepo = "";
    editDefaultBranch = "";
    showEditBuilder = false;
    editBuildAgent = "";
    newIssueMilestone = "";
  }

  async function runAction(fn: () => Promise<void>, _isDetail = false) {
    try {
      await fn();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  // Project actions
  async function createPlan(event: SubmitEvent) {
    event.preventDefault();
    const name = newPlanName.trim();
    if (!name) return;
    creatingPlan = true;
    await runAction(async () => {
      const created = await api<{ project: { id: string } }>("POST", "/projects", {
        name,
        summary: newPlanSummary.trim(),
        spec: newPlanSpec.trim(),
        repo: newPlanRepo.trim() || undefined,
        default_branch: newPlanDefaultBranch.trim() || undefined,
      });
      newPlanName = "";
      newPlanSummary = "";
      newPlanSpec = "";
      newPlanRepo = "";
      newPlanDefaultBranch = "";
      showNewPlan = false;
      await onRefresh();
      onSelectProject(created.project.id);
      toast(`Created plan “${name}”.`);
    });
    creatingPlan = false;
  }

  function openEditRepo(repo: string | null, defaultBranch: string) {
    if (showEditRepo) {
      showEditRepo = false;
      return;
    }
    editRepo = repo ?? "";
    editDefaultBranch = defaultBranch || "main";
    showEditRepo = true;
    showEditBuilder = false;
    showChangesBox = false;
  }

  function openEditBuilder(buildAgent: string | null | undefined) {
    if (showEditBuilder) {
      showEditBuilder = false;
      return;
    }
    editBuildAgent = buildAgent ?? "";
    showEditBuilder = true;
    showEditRepo = false;
    showChangesBox = false;
  }

  async function saveProjectBuilder(event: SubmitEvent, projectId: string) {
    event.preventDefault();
    savingBuilder = true;
    await runAction(async () => {
      const value = editBuildAgent.trim() || null;
      await api("PATCH", `/projects/${encodeURIComponent(projectId)}`, {
        build_agent: value,
      });
      showEditBuilder = false;
      toast(
        value ? "Updated builder profile." : "Builder set to workspace default.",
      );
      await refreshAll();
    });
    savingBuilder = false;
  }

  async function startBuild(projectId: string, wholeSpec = false) {
    startingBuild = true;
    await runAction(async () => {
      const res = await api<StartBuildResponse>(
        "POST",
        `/projects/${encodeURIComponent(projectId)}/build`,
        wholeSpec ? { whole_spec: true } : {},
      );
      const issuePart = res.issue ? ` for ${res.issue.id}` : "";
      const wfPart = res.workflow_run ? ` (${res.workflow_run.id} · ${res.run.id}${issuePart})` : ` (${res.run.id}${issuePart})`;
      if (res.already_queued) {
        toast(`Build already queued${wfPart}.`);
      } else if (wholeSpec) {
        toast(`Started whole-spec build${wfPart}.`);
      } else {
        toast(`Started build${wfPart}.`);
      }
      await refreshAll();
    });
    startingBuild = false;
  }

  async function saveProjectRepo(event: SubmitEvent, projectId: string) {
    event.preventDefault();
    savingRepo = true;
    await runAction(async () => {
      await api("PATCH", `/projects/${encodeURIComponent(projectId)}`, {
        repo: editRepo.trim(),
        default_branch: editDefaultBranch.trim(),
      });
      showEditRepo = false;
      toast(editRepo.trim() ? "Updated repository settings." : "Cleared repository.");
      await refreshAll();
    });
    savingRepo = false;
  }

  async function setProjectApproval(
    projectId: string,
    status: "approved" | "changes_requested",
    note?: string,
  ) {
    submittingApproval = true;
    await runAction(async () => {
      await api("POST", `/projects/${encodeURIComponent(projectId)}/approve`, {
        status,
        note: note?.trim() ? note.trim() : undefined,
      });
      showChangesBox = false;
      changesNote = "";
      toast(
        status === "approved" ? "Plan approved." : "Requested changes on plan.",
      );
      await refreshAll();
    });
    submittingApproval = false;
  }

  async function toggleProjectArchived(project: ProjectSummary | { id: string; archived_at: number | null }) {
    const action = project.archived_at ? "unarchive" : "archive";
    await runAction(async () => {
      await api("POST", `/projects/${encodeURIComponent(project.id)}/${action}`);
      toast(project.archived_at ? "Plan unarchived." : "Plan archived.");
      await refreshAll();
    });
  }

  async function claimNextReadyStep(projectId: string) {
    await runAction(async () => {
      const next = await api<{ issue: Issue } | null>(
        "POST",
        `/projects/${encodeURIComponent(projectId)}/next`,
        {},
      );
      if (!next) {
        toast("No ready step available to claim.", "info");
      } else {
        onSelectIssue(next.issue.id);
        toast(`Claimed “${next.issue.title}”.`);
      }
      await refreshAll();
    });
  }

  async function archiveDoneIssues(projectId: string | null) {
    await runAction(async () => {
      const res = await api<{ archived: number }>(
        "POST",
        "/issues/archive-done",
        projectId ? { project: projectId } : {},
      );
      toast(
        res.archived === 1
          ? "Archived 1 done task."
          : `Archived ${res.archived} done tasks.`,
      );
      await refreshAll();
    });
  }

  // Issue actions
  async function addIssue(event: SubmitEvent) {
    event.preventDefault();
    const title = newIssueTitle.trim();
    if (!title) return;
    addingIssue = true;
    await runAction(async () => {
      const priority = Number.parseInt(newIssuePriority, 10);
      const created = await api<Issue>("POST", "/issues", {
        title,
        body: newIssueBody.trim(),
        project: selectedProjectId,
        milestone: selectedProjectId && newIssueMilestone ? newIssueMilestone : null,
        priority: Number.isFinite(priority) ? priority : 0,
      });
      newIssueTitle = "";
      newIssueBody = "";
      newIssuePriority = "0";
      onSelectIssue(created.id);
      toast(`Created task “${created.title}”.`);
      await refreshAll();
    });
    addingIssue = false;
  }

  async function patchIssue(
    issueId: string,
    patch: { state?: IssueState; priority?: number; milestone?: string | null },
  ) {
    busyAction = true;
    await runAction(async () => {
      await api("PATCH", `/issues/${encodeURIComponent(issueId)}`, patch);
      await refreshAll();
    }, selectedIssueId === issueId);
    busyAction = false;
  }

  async function setIssueState(issueId: string, state: IssueState) {
    await patchIssue(issueId, { state });
  }

  async function toggleIssueArchived(issue: Issue) {
    busyAction = true;
    const action = issue.archived_at ? "unarchive" : "archive";
    await runAction(async () => {
      await api("POST", `/issues/${encodeURIComponent(issue.id)}/${action}`);
      toast(issue.archived_at ? "Task unarchived." : "Task archived.");
      await refreshAll();
    }, selectedIssueId === issue.id);
    busyAction = false;
  }

  async function leaseAction(issueId: string, kind: "claim" | "renew" | "release") {
    busyAction = true;
    await runAction(async () => {
      await api(
        "POST",
        `/issues/${encodeURIComponent(issueId)}/${kind}`,
        kind === "release" ? undefined : {},
      );
      await refreshAll();
    }, selectedIssueId === issueId);
    busyAction = false;
  }

  async function completeStep(issueId: string) {
    busyAction = true;
    await runAction(async () => {
      await api("POST", `/issues/${encodeURIComponent(issueId)}/complete`, {
        check_all: true,
      });
      toast("Marked step complete.");
      await refreshAll();
    }, selectedIssueId === issueId);
    busyAction = false;
  }

  async function toggleCheckbox(issue: Issue, index: number, currentTicked: boolean) {
    busyCheckIndex = index;
    await runAction(async () => {
      await api("POST", `/issues/${encodeURIComponent(issue.id)}/check`, {
        item: String(index),
        done: !currentTicked,
      });
      await refreshAll();
    }, true);
    busyCheckIndex = null;
  }

  async function postComment(event: SubmitEvent) {
    event.preventDefault();
    if (!selectedIssue) return;
    const body = newComment.trim();
    if (!body) return;
    postingComment = true;
    await runAction(async () => {
      await api(
        "POST",
        `/issues/${encodeURIComponent(selectedIssue.id)}/comments`,
        { body },
      );
      newComment = "";
      await loadIssueDetail(selectedIssue.id);
    }, true);
    postingComment = false;
  }

  async function addAttachment(event: SubmitEvent) {
    event.preventDefault();
    if (!selectedIssue) return;
    const url = newAttachUrl.trim();
    if (!url) return;
    addingAttachment = true;
    await runAction(async () => {
      await api(
        "POST",
        `/issues/${encodeURIComponent(selectedIssue.id)}/attachments`,
        { url, label: newAttachLabel.trim() },
      );
      newAttachUrl = "";
      newAttachLabel = "";
      await loadIssueDetail(selectedIssue.id);
    }, true);
    addingAttachment = false;
  }

  async function startWorkflowOnIssue(issueId: string) {
    if (!selectedWorkflowId) return;
    const wfId = selectedWorkflowId;
    const wfName = workflowName(wfId);
    startingWorkflow = true;
    lastStartedRun = null;
    await runAction(async () => {
      const result = await api<{ workflow_run: WorkflowRun; run: Run | null }>(
        "POST",
        `/workflows/${encodeURIComponent(wfId)}/start`,
        { issue_id: issueId },
      );
      const started = result.workflow_run;
      lastStartedRun = started;
      issueWorkflowRuns = [
        started,
        ...issueWorkflowRuns.filter((r) => r.id !== started.id),
      ];
      allWorkflowRuns = [
        started,
        ...allWorkflowRuns.filter((r) => r.id !== started.id),
      ];
      toast(`Started “${wfName}” on ${issueId}.`);
      await refreshAll();
    }, true);
    startingWorkflow = false;
  }

  // Context menus
  function openProjectMenu(event: MouseEvent, project: ProjectSummary) {
    const menuSpecVer =
      project.id === selectedProjectId
        ? (loadedSpecVersion ?? project.spec_version ?? 1)
        : (project.spec_version ?? 1);
    const hasDiff =
      menuSpecVer > 1 ||
      (project.id === selectedProjectId && loadedRevisionCount > 1);
    openContextMenu(event, project.name, [
      {
        label: "Review Spec",
        hint: `v${menuSpecVer}`,
        action: () => {
          selectProject(project.id);
          openPlanSpec("read");
        },
      },
      {
        label: "View Spec Diff",
        hint: hasDiff ? undefined : "v1 only",
        disabled: !hasDiff,
        action: () => {
          selectProject(project.id);
          openPlanSpec("diff");
        },
      },
      {
        label: "View Review Ledger",
        action: () => {
          selectProject(project.id);
          projectTab = "ledger";
        },
      },
      { sep: true },
      {
        label: "Approve plan",
        disabled: project.approval_status === "approved",
        action: () => setProjectApproval(project.id, "approved"),
      },
      {
        label: "Request changes…",
        action: () => {
          selectProject(project.id);
          showChangesBox = true;
        },
      },
      { sep: true },
      {
        label: "Claim next ready step",
        hint:
          project.approval_status !== "approved"
            ? "needs approval"
            : project.counts.ready === 0
              ? "none ready"
              : String(project.counts.ready),
        disabled:
          project.approval_status !== "approved" || project.counts.ready === 0,
        action: () => claimNextReadyStep(project.id),
      },
      {
        label: "Archive done tasks",
        hint: project.counts.done > 0 ? String(project.counts.done) : undefined,
        disabled: project.counts.done === 0,
        action: () => archiveDoneIssues(project.id),
      },
      { sep: true },
      {
        label: project.archived_at ? "Unarchive plan" : "Archive plan",
        danger: !project.archived_at,
        action: () => toggleProjectArchived(project),
      },
      {
        label: "Copy Link",
        action: () =>
          copyText(
            routeUrl({
              tab: "plans",
              projectId: project.id,
              issueId: null,
              workflowId: null,
              workflowRunId: null,
            }),
            "link",
          ),
      },
      {
        label: "Copy Plan ID",
        hint: project.id.slice(0, 8),
        action: () => copyText(project.id, "Plan ID"),
      },
    ]);
  }

  function openIssueMenu(event: MouseEvent, issue: Issue) {
    const latestRun = latestRunForIssue(issue.id);
    openContextMenu(event, issue.title, [
      ...(latestRun
        ? [
            {
              label: "View Latest Run DAG",
              hint: latestRun.status,
              action: () => onOpenWorkflowRun(latestRun.id),
            },
            { sep: true as const },
          ]
        : []),
      ...QUICK_MOVE_STATES.map((entry) => ({
        label: `Move to ${entry.label}`,
        hint: issue.state === entry.state ? "current" : undefined,
        disabled: issue.state === entry.state,
        action: () => setIssueState(issue.id, entry.state),
      })),
      { sep: true },
      issue.claimed_by
        ? {
            label: "Release lease",
            hint: issue.claimed_by,
            action: () => leaseAction(issue.id, "release"),
          }
        : {
            label: "Claim lease",
            action: () => leaseAction(issue.id, "claim"),
          },
      {
        label: "Complete step",
        hint: issue.state === "done" ? "done" : "check all",
        disabled: issue.state === "done",
        action: () => completeStep(issue.id),
      },
      { sep: true },
      {
        label: issue.archived_at ? "Unarchive task" : "Archive task",
        danger: !issue.archived_at,
        action: () => toggleIssueArchived(issue),
      },
      {
        label: "Copy Link",
        action: () =>
          copyText(
            routeUrl({
              tab: "plans",
              projectId: issue.project ?? null,
              issueId: issue.id,
              workflowId: null,
              workflowRunId: null,
            }),
            "link",
          ),
      },
      {
        label: "Copy Task ID",
        hint: issue.id.slice(0, 8),
        action: () => copyText(issue.id, "Task ID"),
      },
    ]);
  }
</script>

{#snippet issueCard(issue: Issue)}
  {@const boxes = parseCheckboxes(issue.body)}
  {@const tickedCount = boxes.filter((b) => b.ticked).length}
  {@const blockers = blockedByMap.get(issue.id) ?? []}
  {@const usage = taskUsageMap.get(issue.id)}
  <button
    type="button"
    class="issue-row state-{issue.state}"
    class:selected={selectedIssueId === issue.id}
    class:archived={Boolean(issue.archived_at)}
    onclick={() => onSelectIssue(issue.id)}
    oncontextmenu={(e) => openIssueMenu(e, issue)}
  >
    <span class="issue-row-left">
      <span class="issue-dot {issue.state}" title={stateLabel(issue.state)} aria-hidden="true"></span>
      <span class="issue-row-id">{issue.id.slice(0, 8)}</span>
      <span class="issue-row-title">{issue.title}</span>
      {#if issue.archived_at}
        <span class="pill archived">archived</span>
      {/if}
    </span>
    <span class="issue-row-right">
      {#if blockers.length > 0}
        <span class="issue-row-blocked" title="Blocked by {blockers.join(', ')}">
          blocked by {blockers[0].slice(0, 6)}
        </span>
      {:else if issue.state === "in_progress" || issue.state === "in_review"}
        <span class="pill {issue.state}">{stateLabel(issue.state)}</span>
      {/if}
      {#if usage && (usage.tokens > 0 || usage.cost > 0)}
        <span class="task-cost-inline" title="{usage.runs} run{usage.runs === 1 ? '' : 's'}">
          {formatTokens(usage.tokens)} · {formatCost(usage.cost)}
        </span>
      {/if}
      {#if boxes.length > 0}
        <span
          class="issue-row-ratio"
          class:complete={tickedCount === boxes.length}
          title="{tickedCount} of {boxes.length} criteria checked"
        >
          {tickedCount}/{boxes.length}
        </span>
      {/if}
    </span>
  </button>
{/snippet}

<div
  class={[
    "plans-layout",
    Boolean(selectedIssue) && "has-detail",
    Boolean(selectedProjectId) &&
      (projectTab === "spec" || projectTab === "ledger" || projectTab === "runs") &&
      "spec-focus",
  ]}
>
  <!-- Left Rail -->
  <aside class="plans-rail">
    <div class="between" style="margin-bottom: 10px;">
      <h2 style="margin: 0;">Plans</h2>
      <button
        type="button"
        class="small"
        onclick={() => (showNewPlan = !showNewPlan)}
      >
        {showNewPlan ? "Close" : "+ New"}
      </button>
    </div>

    <div class="rail-search">
      <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true">
        <circle cx="11" cy="11" r="7" />
        <path d="m20 20-3.5-3.5" />
      </svg>
      <input
        type="search"
        placeholder="Filter plans…"
        aria-label="Filter plans"
        bind:value={planFilter}
      />
    </div>

    {#if showNewPlan}
      <form class="panel stack" style="margin-bottom: 10px; padding: 12px;" onsubmit={createPlan}>
        <label class="field">
          Plan name
          <input
            type="text"
            required
            placeholder="Ship feature X"
            bind:value={newPlanName}
          />
        </label>
        <label class="field">
          Summary
          <input
            type="text"
            placeholder="One-line goal"
            bind:value={newPlanSummary}
          />
        </label>
        <label class="field">
          Spec
          <textarea
            placeholder="Optional detailed spec…"
            bind:value={newPlanSpec}
          ></textarea>
        </label>
        <div class="grid-2">
          <label class="field">
            Repo
            <div class="row" style="gap: 6px; width: 100%;">
              <input
                type="text"
                style="flex: 1; min-width: 0;"
                placeholder="owner/repo, https://github.com/..., or /local/path"
                bind:value={newPlanRepo}
              />
              {#if canPickLocalFolder}
                <button
                  type="button"
                  class="small"
                  style="flex: none;"
                  disabled={creatingPlan}
                  onclick={() => void pickLocalRepoFolder("new")}
                >
                  Pick Folder…
                </button>
              {/if}
            </div>
          </label>
          <label class="field">
            Branch
            <input
              type="text"
              placeholder="main"
              bind:value={newPlanDefaultBranch}
            />
          </label>
        </div>
        <div class="row">
          <button type="submit" class="primary small" disabled={creatingPlan}>
            {creatingPlan ? "Creating…" : "Create Plan"}
          </button>
          <button type="button" class="ghost small" onclick={() => (showNewPlan = false)}>
            Cancel
          </button>
        </div>
      </form>
    {/if}

    {#each filteredProjects as project (project.id)}
      {@const pct = project.counts.total > 0 ? Math.round((project.counts.done / project.counts.total) * 100) : 0}
      <button
        type="button"
        class="card"
        class:selected={selectedProjectId === project.id}
        class:archived={Boolean(project.archived_at)}
        onclick={() => selectProject(project.id)}
        oncontextmenu={(e) => openProjectMenu(e, project)}
      >
        <div class="between" style="align-items: flex-start; gap: 6px; margin-bottom: 4px;">
          <span class="title" style="margin: 0; font-size: 13px; flex: 1; min-width: 0;">{project.name}</span>
          {#if project.status === "completed"}
            <span class="pill ok">Finished</span>
          {:else}
            <span class="pill {project.approval_status}">
              {approvalLabel(project.approval_status)}
            </span>
          {/if}
        </div>
        {#if project.repo}
          <div class="meta mono" style="margin-bottom: 6px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;">
            {project.repo}
          </div>
        {/if}
        <div class="progress" aria-label="{pct}% complete">
          <div class="progress-fill" style:width="{pct}%"></div>
        </div>
        <div class="between" style="margin-top: 5px;">
          <span class="meta">
            {project.counts.done} of {project.counts.total} done
            {#if project.archived_at}
              · archived
            {/if}
          </span>
          <span class="meta mono" style="font-weight: 600; color: var(--ok-text);">{pct}%</span>
        </div>
      </button>
    {/each}

    <div class="rail-footer">
      <button
        type="button"
        class="ghost small"
        style="width: 100%; justify-content: space-between; margin-bottom: 6px; padding: 4px 2px;"
        class:active={selectedProjectId === null}
        onclick={() => selectProject(null)}
      >
        <span>All tasks</span>
        <span class="mono">{issues.length}</span>
      </button>
      <label class="row meta" style="gap: 7px; cursor: pointer;">
        <input
          type="checkbox"
          checked={showArchived}
          onchange={(e) => onToggleShowArchived((e.currentTarget as HTMLInputElement).checked)}
        />
        Show archived plans &amp; tasks
      </label>
    </div>
  </aside>

  <!-- Full-width header slot: stays anchored across Issues ↔ Spec switches -->
  <div class="plans-header-slot">
    {#if selectedProjectId && (projectDetail || selectedProjectSummary)}
      {@const proj = projectDetail?.project ?? selectedProjectSummary!}
      {@const counts = projectStatus?.counts ?? selectedProjectSummary?.counts}
      {@const specVer = loadedSpecVersion ?? proj.spec_version ?? 1}
      {@const builderInfo = resolveBuilderInfo(proj.build_agent)}
      {@const totalIssues =
        counts?.total ??
        projectDetail?.issues.filter((i) => !i.archived_at).length ??
        0}
      {@const openIssues = counts
        ? Math.max(0, counts.total - counts.done - counts.canceled)
        : (projectDetail?.issues.filter(
            (i) =>
              !i.archived_at && i.state !== "done" && i.state !== "canceled",
          ).length ?? 0)}
      <div class="plan-header-shell">
        <div class="plan-header-body">
          <div class="plan-title-row">
            <div class="plan-title-group">
              <h3 class="plan-title">{proj.name}</h3>
              {#if proj.status === "completed"}
                <span class="pill ok">Finished</span>
              {:else}
                <span class="pill {proj.approval_status}">
                  {approvalLabel(proj.approval_status)}
                </span>
              {/if}
              {#if proj.repo}
                {@const label = `${repoBasename(proj.repo)} · ${proj.default_branch || "main"}`}
                <button
                  type="button"
                  class="pill repo-badge repo-pill-btn mono"
                  aria-expanded={showEditRepo}
                  title={`${proj.repo} · ${proj.default_branch || "main"} (click to edit repository)`}
                  onclick={() => openEditRepo(proj.repo, proj.default_branch)}
                >
                  {label}
                </button>
              {/if}
              {#if proj.archived_at}
                <span class="pill archived">archived</span>
              {/if}
            </div>

            <div class="plan-util-actions">
              {#if proj.approval_status !== "approved"}
                {#if projectTab !== "spec" && (specVer > 1 || loadedRevisionCount > 1)}
                  <button
                    type="button"
                    class="small"
                    onclick={() => openPlanSpec("diff")}
                  >
                    View Diff
                  </button>
                {/if}
                <button
                  type="button"
                  class="ok small"
                  disabled={submittingApproval}
                  onclick={() => setProjectApproval(proj.id, "approved")}
                >
                  Approve
                </button>
                <button
                  type="button"
                  class="primary small"
                  onclick={() => openPlanSpec("read")}
                >
                  Review Spec
                </button>
              {:else}
                {#if projectTab !== "spec"}
                  <button
                    type="button"
                    class="small"
                    onclick={() =>
                      openPlanSpec(
                        specVer > 1 || loadedRevisionCount > 1 ? "diff" : "read",
                      )}
                  >
                    {specVer > 1 || loadedRevisionCount > 1 ? "View Diff" : "View Spec"}
                  </button>
                {/if}
                <button
                  type="button"
                  class="primary small"
                  disabled={startingBuild ||
                    Boolean(activeBuildRun) ||
                    !proj.repo?.trim() ||
                    !builderInfo.isConfigured ||
                    (selectedProjectIssues.length > 0 && selectedProjectReadyCount === 0)}
                  title={activeBuildRun
                    ? `Build run ${activeBuildRun.id} is already ${activeBuildRun.status}`
                    : !proj.repo?.trim()
                      ? "Set a repository (+ Repo) on this plan before starting a build."
                      : !builderInfo.isConfigured
                        ? "Assign a builder profile on this plan or mark a default build profile in Settings."
                        : selectedProjectIssues.length > 0 && selectedProjectReadyCount === 0
                          ? "No ready tasks left (tasks are in progress, blocked, or done). Use 'Build entire spec' to run a direct spec build."
                          : builderInfo.label
                            ? selectedProjectIssues.length > 0
                              ? `Start next ready task with ${builderInfo.label}`
                              : `Start build with ${builderInfo.label}`
                            : "Start build"}
                  onclick={() => void startBuild(proj.id, false)}
                >
                  {startingBuild
                    ? "Starting…"
                    : activeBuildRun
                      ? activeBuildRun.status === "running"
                        ? "Building…"
                        : "Build queued"
                      : selectedProjectIssues.length > 0
                        ? "Start next task"
                        : "Start build"}
                </button>
                {#if selectedProjectIssues.length > 0 && !activeBuildRun}
                  <button
                    type="button"
                    class="small"
                    disabled={startingBuild ||
                      !proj.repo?.trim() ||
                      !builderInfo.isConfigured}
                    title={!proj.repo?.trim()
                      ? "Set a repository (+ Repo) on this plan before building."
                      : !builderInfo.isConfigured
                        ? "Assign a builder profile on this plan or mark a default build profile in Settings."
                        : "Run a single-shot build for the entire spec directly (instructs the agent to check off open sub-issues as it goes)."}
                    onclick={() => {
                      const openCount = selectedProjectIssues.filter(
                        (i) => i.state !== "done" && i.state !== "canceled",
                      ).length;
                      const msg =
                        openCount > 0
                          ? `Build the entire spec for "${proj.name}" directly?\n\nThis skips per-task workflow gates and runs a single-shot build that instructs the agent to check off ${openCount} open sub-issue${openCount === 1 ? "" : "s"} as it goes.`
                          : `Run a direct whole-spec build for "${proj.name}"?`;
                      if (window.confirm(msg)) {
                        void startBuild(proj.id, true);
                      }
                    }}
                  >
                    Build entire spec
                  </button>
                {/if}
              {/if}
            </div>
          </div>

          {#if proj.summary && projectTab === "issues"}
            <p class="plan-summary" style="margin-top: 6px;">{proj.summary}</p>
          {/if}

          {#if planCostRollup && (planCostRollup.totalTokens > 0 || planCostRollup.totalCost > 0)}
            <div class="plan-cost-rollup" aria-label="Plan token and cost rollup">
              <div class="cost-rollup-totals">
                <span class="cost-rollup-label">Tokens</span>
                <span class="cost-rollup-value">{formatTokens(planCostRollup.totalTokens)} tok</span>
                <span class="cost-rollup-sep" aria-hidden="true"></span>
                <span class="cost-rollup-label">Spend</span>
                <span class="cost-rollup-value strong">{formatCost(planCostRollup.totalCost)}</span>
                <span class="cost-rollup-sep" aria-hidden="true"></span>
                <span class="cost-rollup-breakdown">
                  {#if planCostRollup.billedTasks > 0}
                    Done {formatCost(planCostRollup.doneCost)} · Active {formatCost(planCostRollup.activeCost)}
                  {:else}
                    {counts ? `${counts.done}/${counts.total} tasks done · ${counts.criteria_done}/${counts.criteria_total} criteria` : `${planCostRollup.totalTasks} tasks`}
                  {/if}
                </span>
              </div>
              <div class="cost-rollup-by-task">
                <span class="cost-rollup-label">
                  {planCostRollup.billedTasks > 0 ? "By task" : "Progress"}
                </span>
                <div class="cost-rollup-bar" role="img" aria-label={planCostRollup.billedTasks > 0 ? "Relative token spend by task" : "Plan completion progress"}>
                  {#if planCostRollup.billedTasks > 0}
                    {#each planCostRollup.segments as seg (seg.issueId)}
                      <span
                        class="cost-rollup-segment {seg.variant}"
                        style="width: {seg.pct.toFixed(2)}%;"
                        title="{seg.issueId} · {seg.title}: {formatTokens(seg.tokens)} tok · {formatCost(seg.cost)}"
                      ></span>
                    {/each}
                  {:else if counts && counts.total > 0}
                    <span
                      class="cost-rollup-segment"
                      style="width: {((counts.done / counts.total) * 100).toFixed(2)}%;"
                    ></span>
                  {/if}
                </div>
              </div>
            </div>
          {/if}

          {#if proj.approval_note}
            <div
              class={[
                "plan-note-strip",
                "plan-note-compact",
                proj.approval_status === "changes_requested" && "changes",
                proj.approval_status === "approved" && "approved",
              ]}
            >
              <span class="plan-note-label">
                {proj.approval_status === "changes_requested"
                  ? "Changes requested:"
                  : proj.approval_status === "approved"
                    ? "Approval note:"
                    : "Review note:"}
              </span>
              <span class="plan-note-preview" title={proj.approval_note}>
                {compactNotePreview(proj.approval_note)}
              </span>
              <button
                type="button"
                class="plan-note-link"
                onclick={() => (projectTab = "ledger")}
              >
                View ledger →
              </button>
            </div>
          {/if}

          {#if showEditRepo}
            <form
              class="plan-drawer stack"
              onsubmit={(e) => void saveProjectRepo(e, proj.id)}
            >
              <div class="grid-2">
                <label class="field">
                  Repository
                  <input
                    type="text"
                    placeholder="owner/repo, https://github.com/..., or /local/path"
                    bind:value={editRepo}
                  />
                </label>
                <label class="field">
                  Default branch
                  <input
                    type="text"
                    placeholder="main"
                    bind:value={editDefaultBranch}
                  />
                </label>
              </div>
              <div class="row">
                <button type="submit" class="primary small" disabled={savingRepo}>
                  {savingRepo ? "Saving…" : "Save Repo"}
                </button>
                {#if canPickLocalFolder}
                  <button
                    type="button"
                    class="small"
                    disabled={savingRepo}
                    onclick={() => void pickLocalRepoFolder()}
                  >
                    Pick Folder…
                  </button>
                {/if}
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

          {#if showEditBuilder}
            <form
              class="plan-drawer stack"
              onsubmit={(e) => void saveProjectBuilder(e, proj.id)}
            >
              <label class="field">
                Builder profile
                <select bind:value={editBuildAgent}>
                  <option value="">
                    Use default{defaultBuildProfile ? ` (${defaultBuildProfile.label})` : " (none configured)"}
                  </option>
                  {#if proj.build_agent && !agentProfiles.some((p) => p.id === proj.build_agent || p.label === proj.build_agent)}
                    <option value={proj.build_agent}>{proj.build_agent} (custom)</option>
                  {/if}
                  {#each agentProfiles as p (p.id)}
                    <option value={p.id}>
                      {p.label}{p.model ? ` (${p.model})` : ""}
                    </option>
                  {/each}
                </select>
              </label>
              <div class="row">
                <button type="submit" class="primary small" disabled={savingBuilder}>
                  {savingBuilder ? "Saving…" : "Save Builder"}
                </button>
                <button
                  type="button"
                  class="ghost small"
                  onclick={() => (showEditBuilder = false)}
                >
                  Cancel
                </button>
              </div>
            </form>
          {/if}

          {#if showChangesBox}
            <form
              class="plan-drawer stack"
              onsubmit={(e) => {
                e.preventDefault();
                void setProjectApproval(proj.id, "changes_requested", changesNote);
              }}
            >
              <label class="field">
                Changes requested note
                <textarea
                  placeholder="Describe what needs to change before approval…"
                  bind:value={changesNote}
                ></textarea>
              </label>
              <div class="row">
                <button type="submit" class="warn small" disabled={submittingApproval}>
                  {submittingApproval ? "Sending…" : "Send request"}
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
        </div>

        <!-- Unmistakable Plan-level Navigation Bar -->
        <div class="plan-subnav">
          <div class="plan-tabs" role="tablist" aria-label="Plan section">
            <button
              type="button"
              class="plan-tab"
              role="tab"
              aria-selected={projectTab === "issues"}
              class:active={projectTab === "issues"}
              onclick={() => (projectTab = "issues")}
            >
              <svg class="plan-tab-icon" viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <line x1="9" y1="6" x2="20" y2="6" />
                <line x1="9" y1="12" x2="20" y2="12" />
                <line x1="9" y1="18" x2="20" y2="18" />
                <polyline points="4 6 5 7 7 5" />
                <polyline points="4 12 5 13 7 11" />
                <circle cx="5.5" cy="18" r="1" fill="currentColor" stroke="none" />
              </svg>
              <span>Tasks</span>
              <span
                class="tab-badge mono"
                title="{openIssues} open of {totalIssues} total tasks"
              >
                {openIssues}/{totalIssues}
              </span>
            </button>

            <button
              type="button"
              class="plan-tab"
              role="tab"
              aria-selected={projectTab === "spec"}
              class:active={projectTab === "spec"}
              onclick={() => (projectTab = "spec")}
            >
              <svg class="plan-tab-icon" viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" />
                <polyline points="14 2 14 8 20 8" />
                <line x1="8" y1="13" x2="16" y2="13" />
                <line x1="8" y1="17" x2="13" y2="17" />
              </svg>
              <span>Spec</span>
              <span class="tab-badge mono" title="Specification version {specVer}">
                v{specVer}
              </span>
              {#if openSpecCommentCount > 0}
                <span
                  class="pill warn num"
                  style="padding: 1px 6.5px; font-size: 11px;"
                  title="{openSpecCommentCount} open review comment{openSpecCommentCount === 1 ? '' : 's'}"
                >
                  {openSpecCommentCount} open
                </span>
              {/if}
            </button>

            <button
              type="button"
              class={["plan-tab", projectTab === "ledger" && "active"]}
              role="tab"
              aria-selected={projectTab === "ledger"}
              onclick={() => (projectTab = "ledger")}
            >
              <svg class="plan-tab-icon" viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <circle cx="12" cy="12" r="9" />
                <polyline points="12 7 12 12 15.5 14" />
              </svg>
              <span>Ledger</span>
              {#if ledgerEntryCount > 0}
                <span
                  class="tab-badge mono"
                  title="{ledgerEntryCount} review & activity ledger entr{ledgerEntryCount === 1 ? 'y' : 'ies'}"
                >
                  {ledgerEntryCount}
                </span>
              {/if}
            </button>

            <button
              type="button"
              class={["plan-tab", projectTab === "runs" && "active"]}
              role="tab"
              aria-selected={projectTab === "runs"}
              onclick={() => {
                projectTab = "runs";
                void loadQueueRuns();
              }}
            >
              <svg class="plan-tab-icon" viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <polygon points="5 3 19 12 5 21 5 3" />
              </svg>
              <span>Runs</span>
              {#if projectRuns.length > 0}
                <span class="tab-badge mono" title="{projectRuns.length} plan & task runs">
                  {projectRuns.length}
                </span>
              {/if}
            </button>
          </div>

          <div class="plan-subnav-actions">
            <button
              type="button"
              class="ghost small"
              aria-expanded={showEditBuilder}
              onclick={() => openEditBuilder(proj.build_agent)}
            >
              {builderInfo.label ? `Builder: ${builderInfo.label}` : "+ Builder"}
            </button>
            {#if !proj.repo}
              <button
                type="button"
                class="ghost small"
                aria-expanded={showEditRepo}
                onclick={() => openEditRepo(proj.repo, proj.default_branch)}
              >
                + Repo
              </button>
            {/if}
            <button
              type="button"
              class="ghost small"
              onclick={() => toggleProjectArchived(proj)}
            >
              {proj.archived_at ? "Unarchive" : "Archive"}
            </button>
          </div>
        </div>
      </div>
    {/if}
  </div>

  <!-- Main Column -->
  <main class="plans-main-col">
    {#if selectedProjectId && (projectDetail || selectedProjectSummary)}
      {@const proj = projectDetail?.project ?? selectedProjectSummary!}
      {#if projectTab === "spec"}
        <SpecPanel
          project={proj}
          bind:mode={specMode}
          onProjectUpdated={refreshAll}
          onOpenCommentCountChange={(count) => (openSpecCommentCount = count)}
          onSpecMetaChange={(meta) => {
            openSpecCommentCount = meta.openCommentCount;
            loadedSpecVersion = meta.specVersion;
            loadedRevisionCount = meta.revisionCount;
          }}
        />
      {:else if projectTab === "ledger"}
        <LedgerPanel
          project={proj}
          onViewDiff={() => openPlanSpec("diff")}
          onOpenSpec={() => openPlanSpec("read")}
          onLedgerMetaChange={(meta) => {
            ledgerEntryCount = meta.totalEntries;
            openSpecCommentCount = meta.openCommentCount;
            loadedSpecVersion = meta.specVersion;
            loadedRevisionCount = meta.revisionCount;
          }}
        />
      {:else if projectTab === "runs"}
        <div class="panel stack" style="gap: 10px;">
          <div class="between">
            <div>
              <h3 style="margin: 0; font-size: 14.5px;">Plan &amp; Task Runs</h3>
              <p class="meta" style="margin: 2px 0 0; font-size: 12px;">
                All queued, running, and completed runs for {proj.id} — both plan-level and task-level.
              </p>
            </div>
            <button type="button" class="small" onclick={() => void loadQueueRuns()}>
              Refresh
            </button>
          </div>

          {#if projectRuns.length === 0}
            <p class="meta" style="margin: 6px 0;">No runs recorded for this plan yet.</p>
          {:else}
            <div class="plan-runs-list">
              {#each projectRuns as run (run.id)}
                <div class="plan-run-row">
                  <div class="plan-run-main">
                    <div class="row" style="gap: 8px; flex-wrap: wrap; align-items: center;">
                      <strong class="mono" style="font-size: 12px;">{run.id}</strong>
                      <span class={["pill", run.status === "completed" ? "ok" : run.status === "failed" ? "bad" : run.status === "running" ? "info" : run.status === "canceled" ? "canceled" : ""]}>
                        {run.status}
                      </span>
                      {#if run.outcome && run.outcome !== run.status}
                        <span class="pill">{run.outcome}</span>
                      {/if}
                      {#if run.issue_id}
                        <button
                          type="button"
                          class="ghost small"
                          style="padding: 1px 6px; font-size: 11px;"
                          title={`Open ${run.issue_id}`}
                          onclick={() => {
                            projectTab = "issues";
                            onSelectIssue(run.issue_id!);
                          }}
                        >
                          <span class="mono">{run.issue_id}</span>{issueTitleById(run.issue_id) ? ` · ${issueTitleById(run.issue_id)}` : ""}
                        </button>
                      {:else}
                        <span class="pill" style="font-size: 10.5px;">Plan · {formatTriggerLabel(run.trigger_kind)}</span>
                      {/if}
                      {#if run.workflow_run_id}
                        <button
                          type="button"
                          class="ghost small mono"
                          style="padding: 1px 6px; font-size: 11px;"
                          onclick={() => onOpenWorkflowRun(run.workflow_run_id!)}
                        >
                          View DAG →
                        </button>
                      {/if}
                      <span class="meta mono" style="font-size: 11px;">{run.agent_name}</span>
                      <span class="meta" style="font-size: 11px;">{formatTime(run.started_at ?? run.created_at)}</span>
                    </div>
                    {#if run.error}
                      <div class="plan-run-err mono">{run.error}</div>
                    {:else if run.prompt}
                      <div class="plan-run-prompt">{run.prompt.split("\n")[0]}</div>
                    {/if}
                  </div>
                  <div class="row" style="gap: 6px; flex: none;">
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
                        class="danger small"
                        disabled={cancelingRunId === run.id}
                        onclick={() => void cancelPlanRun(run.id)}
                      >
                        {cancelingRunId === run.id ? "Canceling…" : "Cancel"}
                      </button>
                    {/if}
                  </div>
                </div>
                {#if openLogRunId === run.id}
                  <pre class="plan-run-log mono">{runLogLines.length > 0 ? runLogLines.join("\n") : "No in-memory log lines captured yet (logs live only in server RAM while running/recent)."}</pre>
                {/if}
              {/each}
            </div>
          {/if}
        </div>
      {:else}
      <!-- Quick Add Issue in Project -->
      <div class="between" style="margin: 0 0 12px;">
        <span class="meta">
          {projectDetail ? `${projectDetail.issues.length} tasks` : ""}
        </span>
        <button
          type="button"
          class="small"
          onclick={() => (showAddTask = !showAddTask)}
        >
          {showAddTask ? "Close" : "+ Add step"}
        </button>
      </div>
      {#if showAddTask}
        <form class="panel stack" style="margin: 0 0 12px; padding: 12px;" onsubmit={addIssue}>
          <div class="row">
            <input
              type="text"
              required
              placeholder="Task title"
              bind:value={newIssueTitle}
              style="flex: 1; min-width: 180px;"
            />
            {#if projectDetail && projectDetail.milestones.length > 0}
              <select bind:value={newIssueMilestone} aria-label="Milestone">
                <option value="">No milestone</option>
                {#each projectDetail.milestones as ms (ms.id)}
                  <option value={ms.id}>{ms.name}</option>
                {/each}
              </select>
            {/if}
            <select bind:value={newIssuePriority} aria-label="Priority">
              <option value="0">P0</option>
              <option value="1">P1</option>
              <option value="2">P2</option>
              <option value="3">P3</option>
            </select>
            <button type="submit" class="primary small" disabled={addingIssue}>
              {addingIssue ? "Adding…" : "Add"}
            </button>
          </div>
          <textarea
            placeholder="Optional description or Markdown checklist (- [ ] …)"
            bind:value={newIssueBody}
            style="min-height: 52px;"
          ></textarea>
        </form>
      {/if}

      {#if loadingProject && !projectDetail}
        <p class="meta" style="margin-top: 16px;">Loading plan…</p>
      {:else}
        {#each milestoneGroups as group (group.milestone?.id ?? "__none__")}
          <section class="milestone-block">
            <div class="milestone-head">
              <div class="row" style="gap: 6px; flex-wrap: wrap;">
                <h3>{group.milestone ? group.milestone.name : "No milestone"}</h3>
                {#if group.milestone?.branch}
                  <span class="pill mono">{group.milestone.branch}</span>
                {/if}
                {#if group.milestone?.integration_status && group.milestone.integration_status !== "open"}
                  <span class={["pill", { ok: group.milestone.integration_status === "merged", info: group.milestone.integration_status === "pr_open" }]}>
                    {group.milestone.integration_status}
                  </span>
                {/if}
                {#if group.milestone?.pr_url}
                  <a
                    class="pill info mono"
                    href={group.milestone.pr_url}
                    target="_blank"
                    rel="noopener noreferrer"
                  >
                    PR ↗
                  </a>
                {/if}
              </div>
              <span class="meta mono">
                {group.items.filter((i) => i.state === "done").length}/{group.items.length} done
                {#if group.milestone?.target_date}
                  · due {group.milestone.target_date}
                {/if}
              </span>
            </div>
            {#if group.milestone?.description}
              <p class="meta" style="margin: 0 0 8px;">{group.milestone.description}</p>
            {/if}
            {#if group.items.length === 0}
              <p class="meta">No tasks in this milestone.</p>
            {:else}
              <div class="issue-list-group">
                {#each group.items as issue (issue.id)}
                  {@render issueCard(issue)}
                {/each}
              </div>
            {/if}
          </section>
        {/each}
      {/if}

      <!-- Workflow Executions for Project -->
      {#if projectWorkflowRuns.length > 0}
        <div class="panel" style="margin-top: 12px; padding: 11px 14px;">
          <h2 style="margin: 0 0 8px;">Workflow Executions ({projectWorkflowRuns.length})</h2>
          <div class="stack" style="gap: 6px;">
            {#each projectWorkflowRuns as run (run.id)}
              <div
                class="run-item between"
                style="margin-bottom: 0; padding: 7px 10px; gap: 8px;"
              >
                <div class="row" style="gap: 6px; min-width: 0; flex: 1;">
                  <span class="pill {run.status}">{run.status}</span>
                  <span style="font-weight: 600; font-size: 12.5px;">
                    {workflowName(run.workflow_id)}
                  </span>
                  <span class="meta mono">{run.issue_id}</span>
                  <span class="meta mono">Loop {run.loop_count}</span>
                  <span class="meta mono">{formatCost(run.total_cost_usd)}</span>
                </div>
                <button
                  type="button"
                  class="pill info dag-jump-pill"
                  onclick={() => onOpenWorkflowRun(run.id)}
                >
                  View DAG →
                </button>
              </div>
            {/each}
          </div>
        </div>
      {/if}
      {/if}

    {:else}
      <!-- All Issues View -->
      <div class="between" style="margin-bottom: 12px;">
        <div>
          <h3 style="font-size: 16px;">All Tasks</h3>
          <div class="meta">{filteredAllIssues.length} shown · {issues.length} total</div>
        </div>
        <button
          type="button"
          class="small"
          disabled={doneCountInScope === 0}
          title={doneCountInScope === 0
            ? "No done tasks to archive"
            : `Archive ${doneCountInScope} done task${doneCountInScope === 1 ? "" : "s"}`}
          onclick={() => archiveDoneIssues(null)}
        >
          Archive done ({doneCountInScope})
        </button>
      </div>

      <div class="between" style="gap: 10px; margin-bottom: 12px;">
        <div class="filter-pills" role="group" aria-label="Filter tasks by state">
          <button
            type="button"
            class="filter-pill"
            class:active={stateFilter === "all"}
            onclick={() => (stateFilter = "all")}
          >
            All
          </button>
          {#each ALL_STATES as st (st)}
            <button
              type="button"
              class="filter-pill"
              class:active={stateFilter === st}
              onclick={() => (stateFilter = st)}
            >
              {stateLabel(st)}
            </button>
          {/each}
        </div>
        <button
          type="button"
          class="small"
          onclick={() => (showAddTask = !showAddTask)}
        >
          {showAddTask ? "Close" : "+ Add task"}
        </button>
      </div>

      {#if showAddTask}
        <form class="panel stack" style="margin: 0 0 12px; padding: 12px;" onsubmit={addIssue}>
          <div class="row">
            <input
              type="text"
              required
              placeholder="Task title"
              bind:value={newIssueTitle}
              style="flex: 1; min-width: 180px;"
            />
            <select bind:value={newIssuePriority} aria-label="Priority">
              <option value="0">P0</option>
              <option value="1">P1</option>
              <option value="2">P2</option>
              <option value="3">P3</option>
            </select>
            <button type="submit" class="primary small" disabled={addingIssue}>
              {addingIssue ? "Adding…" : "Add"}
            </button>
          </div>
          <textarea
            placeholder="Optional description or Markdown checklist (- [ ] …)"
            bind:value={newIssueBody}
            style="min-height: 52px;"
          ></textarea>
        </form>
      {/if}

      {#if filteredAllIssues.length === 0}
        <div class="panel">
          <p class="meta" style="margin: 0;">No tasks match this filter.</p>
        </div>
      {:else}
        <div class="issue-list-group">
          {#each filteredAllIssues as issue (issue.id)}
            {@render issueCard(issue)}
          {/each}
        </div>
      {/if}
    {/if}
  </main>

  <!-- Sticky Detail Column (Issues mode only) -->
  {#if !(selectedProjectId && (projectTab === "spec" || projectTab === "ledger" || projectTab === "runs"))}
  <aside class="plans-detail-col">
    <div class="detail-sticky">
      {#if selectedIssue}
        <div class="panel task-detail-card">
          <!-- Tight Header -->
          <div class="task-detail-header">
            <div class="task-detail-eyebrow">
              <div class="task-eyebrow-left">
                <button
                  type="button"
                  class="task-id-btn mono"
                  title="Click to copy Task ID ({selectedIssue.id})"
                  onclick={() => void copyText(selectedIssue!.id, "Task ID")}
                >
                  {displayIssueId(selectedIssue.id)}
                </button>
                {#if activeBlockerLinks.length > 0}
                  <button
                    type="button"
                    class="pill blocked task-pill-btn"
                    title="View blocking dependencies"
                    onclick={() => (detailTab = "links")}
                  >
                    Blocked ({activeBlockerLinks.length})
                  </button>
                {/if}
                {#if hasActiveIssueRun}
                  <button
                    type="button"
                    class="pill running task-pill-btn"
                    title="View active run"
                    onclick={() => (detailTab = "runs")}
                  >
                    Running
                  </button>
                {/if}
                {#if selectedIssue.archived_at}
                  <span class="pill archived">archived</span>
                {/if}
              </div>

              <div class="task-eyebrow-right">
                {#if selectedIssueUsage && (selectedIssueUsage.tokens > 0 || selectedIssueUsage.cost > 0)}
                  <span
                    class="meta mono"
                    title="{selectedIssueUsage.runs} run{selectedIssueUsage.runs === 1 ? '' : 's'}"
                  >
                    {formatTokens(selectedIssueUsage.tokens)} tok · {formatCost(selectedIssueUsage.cost)}
                  </span>
                {/if}
                <button
                  type="button"
                  class="ghost small task-icon-btn"
                  title="Copy task link"
                  aria-label="Copy task link"
                  onclick={() =>
                    void copyText(
                      routeUrl({
                        tab: "plans",
                        projectId: selectedIssue!.project ?? null,
                        issueId: selectedIssue!.id,
                        workflowId: null,
                        workflowRunId: null,
                      }),
                      "link",
                    )}
                >
                  <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                    <path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71" />
                    <path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71" />
                  </svg>
                </button>
                <button
                  type="button"
                  class="ghost small task-icon-btn"
                  aria-label="Close task detail"
                  title="Close"
                  onclick={() => onSelectIssue(null)}
                >
                  ×
                </button>
              </div>
            </div>

            <h3 class="detail-title">{selectedIssue.title}</h3>

            <div class="task-controls-row">
              <div class="task-select-wrap" title="Task status">
                <span class="issue-dot {selectedIssue.state}" aria-hidden="true"></span>
                <select
                  class="task-compact-select state"
                  aria-label="Task status"
                  value={selectedIssue.state}
                  disabled={busyAction}
                  onchange={(e) =>
                    void setIssueState(
                      selectedIssue!.id,
                      (e.currentTarget as HTMLSelectElement).value as IssueState,
                    )}
                >
                  {#each ALL_STATES as st (st)}
                    <option value={st}>{stateLabel(st)}</option>
                  {/each}
                </select>
              </div>

              <select
                class="task-compact-select mono"
                aria-label="Task priority"
                title="Priority"
                value={String(selectedIssue.priority)}
                disabled={busyAction}
                onchange={(e) => {
                  const next = Number.parseInt(
                    (e.currentTarget as HTMLSelectElement).value,
                    10,
                  );
                  if (Number.isFinite(next)) {
                    void patchIssue(selectedIssue!.id, { priority: next });
                  }
                }}
              >
                {#if ![0, 1, 2, 3].includes(selectedIssue.priority)}
                  <option value={String(selectedIssue.priority)}>P{selectedIssue.priority}</option>
                {/if}
                <option value="0">P0</option>
                <option value="1">P1</option>
                <option value="2">P2</option>
                <option value="3">P3</option>
              </select>

              {#if selectedIssueMilestones.length > 0}
                <select
                  class="task-compact-select milestone"
                  aria-label="Task milestone"
                  title="Milestone"
                  value={selectedIssue.milestone ?? ""}
                  disabled={busyAction}
                  onchange={(e) => {
                    const raw = (e.currentTarget as HTMLSelectElement).value;
                    void patchIssue(selectedIssue!.id, {
                      milestone: raw || null,
                    });
                  }}
                >
                  <option value="">No milestone</option>
                  {#each selectedIssueMilestones as ms (ms.id)}
                    <option value={ms.id}>{ms.name}</option>
                  {/each}
                </select>
              {/if}

              <span class="spacer"></span>

              {#if selectedIssue.state !== "done"}
                <button
                  type="button"
                  class="ok small task-primary-btn"
                  disabled={busyAction}
                  title="Check all criteria and mark step complete"
                  onclick={() => void completeStep(selectedIssue!.id)}
                >
                  ✓ Mark done
                </button>
              {:else}
                <button
                  type="button"
                  class="small"
                  disabled={busyAction}
                  onclick={() => void setIssueState(selectedIssue!.id, "todo")}
                >
                  Reopen
                </button>
              {/if}
            </div>
          </div>

          <!-- Compact Section Tabs -->
          <div class="task-subnav" role="tablist" aria-label="Task sections">
            <button
              type="button"
              role="tab"
              class={["task-tab", detailTab === "overview" && "active"]}
              aria-selected={detailTab === "overview"}
              onclick={() => (detailTab = "overview")}
            >
              <span>Overview</span>
              {#if selectedIssueBodySplit.criteria.length > 0}
                <span
                  class={[
                    "tab-badge",
                    "mono",
                    selectedIssueTickedCount === selectedIssueBodySplit.criteria.length && "ok",
                  ]}
                >
                  {selectedIssueTickedCount}/{selectedIssueBodySplit.criteria.length}
                </span>
              {/if}
            </button>

            <button
              type="button"
              role="tab"
              class={["task-tab", detailTab === "comments" && "active"]}
              aria-selected={detailTab === "comments"}
              onclick={() => (detailTab = "comments")}
            >
              <span>Activity</span>
              {#if comments.length > 0}
                <span class="tab-badge mono">{comments.length}</span>
              {/if}
            </button>

            <button
              type="button"
              role="tab"
              class={["task-tab", detailTab === "runs" && "active"]}
              aria-selected={detailTab === "runs"}
              onclick={() => (detailTab = "runs")}
            >
              <span>Runs</span>
              {#if hasActiveIssueRun}
                <span class="task-live-dot" aria-hidden="true"></span>
              {/if}
              {#if totalIssueRunsCount > 0}
                <span class="tab-badge mono">{totalIssueRunsCount}</span>
              {/if}
            </button>

            <button
              type="button"
              role="tab"
              class={["task-tab", detailTab === "links" && "active"]}
              aria-selected={detailTab === "links"}
              onclick={() => (detailTab = "links")}
            >
              <span>Links</span>
              {#if totalIssueLinksCount > 0}
                <span
                  class={[
                    "tab-badge",
                    "mono",
                    activeBlockerLinks.length > 0 && "warn",
                  ]}
                >
                  {totalIssueLinksCount}
                </span>
              {/if}
            </button>
          </div>

          <!-- Tab Content -->
          <div class="task-tab-panel">
            {#if detailTab === "overview"}
              <div class="task-overview-grid">
                <!-- Primary Content: Description & Acceptance Criteria -->
                <div class="task-overview-main">
                  {#if selectedIssueBodySplit.prose}
                    <div
                      class={[
                        "task-prose-wrap",
                        selectedIssueIsLongProse && !showFullDescription && "clamped",
                      ]}
                    >
                      <div class="detail-body">
                        <MarkdownBody source={selectedIssueBodySplit.prose} />
                      </div>
                    </div>
                    {#if selectedIssueIsLongProse}
                      <button
                        type="button"
                        class="ghost small task-expand-btn"
                        onclick={() => (showFullDescription = !showFullDescription)}
                      >
                        {showFullDescription
                          ? "Collapse description"
                          : `Show full description (${selectedIssueProseLines} lines)`}
                      </button>
                    {/if}
                  {:else if selectedIssueBodySplit.criteria.length === 0}
                    <p class="meta" style="margin: 0;">
                      No description or acceptance criteria yet.
                    </p>
                  {/if}

                  {#if selectedIssueBodySplit.criteria.length > 0}
                    <section
                      class={[
                        "task-criteria-section",
                        Boolean(selectedIssueBodySplit.prose) && "with-top-gap",
                      ]}
                    >
                      <div class="task-criteria-head">
                        <h2>Acceptance Criteria</h2>
                        <div class="task-criteria-progress">
                          <div class="task-criteria-bar" aria-hidden="true">
                            <div
                              class="task-criteria-fill"
                              style:width="{Math.round((selectedIssueTickedCount / selectedIssueBodySplit.criteria.length) * 100)}%"
                            ></div>
                          </div>
                          <span
                            class={[
                              "mono",
                              "task-criteria-count",
                              selectedIssueTickedCount === selectedIssueBodySplit.criteria.length &&
                                "complete",
                            ]}
                          >
                            {selectedIssueTickedCount}/{selectedIssueBodySplit.criteria.length}
                          </span>
                        </div>
                      </div>
                      <div class="criteria-group">
                        {#each selectedIssueBodySplit.criteria as item (item.index)}
                          <div
                            class={[
                              "criteria-row",
                              item.ticked && "ticked",
                              item.depth > 0 && "nested",
                              busyCheckIndex === item.index && "busy",
                            ]}
                          >
                            <input
                              type="checkbox"
                              checked={item.ticked}
                              disabled={busyCheckIndex === item.index}
                              aria-label="Criterion {item.index}"
                              onchange={() =>
                                void toggleCheckbox(
                                  selectedIssue!,
                                  item.index,
                                  item.ticked,
                                )}
                            />
                            <!-- svelte-ignore a11y_click_events_have_key_events -->
                            <!-- svelte-ignore a11y_no_static_element_interactions -->
                            <div
                              class="criteria-body"
                              onclick={(e) => {
                                if (busyCheckIndex === item.index) return;
                                if ((e.target as HTMLElement).closest("a")) return;
                                void toggleCheckbox(
                                  selectedIssue!,
                                  item.index,
                                  item.ticked,
                                );
                              }}
                            >
                              <MarkdownBody source={item.markdown} />
                            </div>
                          </div>
                        {/each}
                      </div>
                    </section>
                  {/if}

                  {#if selectedIssue.verification}
                    <div class="task-verification-strip">
                      <span class="task-prop-label">Verification</span>
                      <span class="mono">{selectedIssue.verification}</span>
                    </div>
                  {/if}

                  {#if latestIssueComment}
                    <button
                      type="button"
                      class="task-latest-comment"
                      onclick={() => (detailTab = "comments")}
                    >
                      <span class="task-latest-who">{latestIssueComment.agent}:</span>
                      <span class="task-latest-preview">
                        {compactNotePreview(latestIssueComment.body)}
                      </span>
                      <span class="task-latest-more">
                        {comments.length > 1 ? `All ${comments.length} →` : "View →"}
                      </span>
                    </button>
                  {/if}
                </div>

                <!-- Compact Properties & Actions Sidebar -->
                <aside class="task-overview-rail" aria-label="Task properties">
                  <!-- Lease -->
                  <div class="task-prop-block">
                    <div class="between" style="gap: 4px;">
                      <span class="task-prop-label">Lease</span>
                      <div class="row" style="gap: 4px;">
                        {#if !selectedIssue.claimed_by}
                          <button
                            type="button"
                            class="task-micro-btn"
                            disabled={busyAction || Boolean(selectedIssue.claimed_by)}
                            title={busyAction
                              ? "Action in progress…"
                              : "Claim lease on this task"}
                            onclick={() => void leaseAction(selectedIssue!.id, "claim")}
                          >
                            Claim
                          </button>
                        {:else}
                          <button
                            type="button"
                            class="task-micro-btn"
                            disabled={busyAction}
                            title={busyAction
                              ? "Action in progress…"
                              : "Renew lease on this task"}
                            onclick={() => void leaseAction(selectedIssue!.id, "renew")}
                          >
                            Renew
                          </button>
                          <button
                            type="button"
                            class="task-micro-btn danger"
                            disabled={busyAction}
                            title={busyAction
                              ? "Action in progress…"
                              : "Release lease on this task"}
                            onclick={() => void leaseAction(selectedIssue!.id, "release")}
                          >
                            Release
                          </button>
                        {/if}
                      </div>
                    </div>
                    <div class="meta mono task-prop-val">
                      {leaseText(selectedIssue, nowSec)}
                    </div>
                  </div>

                  <!-- Workflow / Run quick launcher -->
                  {#if workflows.length > 0 || latestIssueWfRun}
                    <div class="task-prop-block">
                      <div class="between" style="gap: 4px;">
                        <span class="task-prop-label">Workflow</span>
                        {#if totalIssueRunsCount > 0}
                          <button
                            type="button"
                            class="task-link-btn"
                            onclick={() => (detailTab = "runs")}
                          >
                            {totalIssueRunsCount} run{totalIssueRunsCount === 1 ? "" : "s"} →
                          </button>
                        {/if}
                      </div>
                      {#if latestIssueWfRun}
                        <div class="between" style="gap: 6px;">
                          <span class="pill {latestIssueWfRun.status}">{latestIssueWfRun.status}</span>
                          <button
                            type="button"
                            class="pill info dag-jump-pill"
                            onclick={() => onOpenWorkflowRun(latestIssueWfRun!.id)}
                          >
                            DAG →
                          </button>
                        </div>
                      {/if}
                      {#if workflows.length > 0 && !hasActiveIssueRun}
                        <form
                          class="task-mini-wf-form"
                          onsubmit={(e) => {
                            e.preventDefault();
                            void startWorkflowOnIssue(selectedIssue!.id);
                          }}
                        >
                          <select
                            aria-label="Run workflow"
                            class="task-compact-select"
                            bind:value={selectedWorkflowId}
                            disabled={startingWorkflow}
                          >
                            {#each workflows as wf (wf.workflow.id)}
                              <option value={wf.workflow.id}>{wf.workflow.name}</option>
                            {/each}
                          </select>
                          <button
                            type="submit"
                            class="small"
                            disabled={startingWorkflow || !selectedWorkflowId}
                          >
                            {startingWorkflow ? "…" : "Run"}
                          </button>
                        </form>
                      {/if}
                    </div>
                  {/if}

                  <!-- Dependencies glance -->
                  <div class="task-prop-block">
                    <div class="between" style="gap: 4px;">
                      <span class="task-prop-label">Dependencies</span>
                      <button
                        type="button"
                        class="task-link-btn"
                        onclick={() => (detailTab = "links")}
                      >
                        {blockedByLinks.length + blocksLinks.length > 0 ? "Edit" : "+ Add"}
                      </button>
                    </div>
                    {#if blockedByLinks.length === 0 && blocksLinks.length === 0}
                      <span class="meta">None</span>
                    {:else}
                      <div class="dep-chips">
                        {#each blockedByLinks as link (`${link.issue}:${link.other}`)}
                          <span
                            class={[
                              "dep-chip",
                              isBlockerUnfinished(link.issue) && "blocked",
                            ]}
                          >
                            <button
                              type="button"
                              class="dep-chip-link"
                              title={linkedIssueTooltip(link.issue, "Blocked by")}
                              onclick={() => onSelectIssue(link.issue)}
                            >
                              ← {linkedIssueLabel(link.issue)}
                            </button>
                          </span>
                        {/each}
                        {#each blocksLinks as link (`${link.issue}:${link.other}`)}
                          <span class="dep-chip">
                            <button
                              type="button"
                              class="dep-chip-link"
                              title={linkedIssueTooltip(link.other, "Blocks")}
                              onclick={() => onSelectIssue(link.other)}
                            >
                              → {linkedIssueLabel(link.other)}
                            </button>
                          </span>
                        {/each}
                      </div>
                    {/if}
                  </div>

                  {#if selectedIssue.labels.length > 0}
                    <div class="task-prop-block">
                      <span class="task-prop-label">Labels</span>
                      <div class="row" style="gap: 4px;">
                        {#each selectedIssue.labels as lbl (lbl)}
                          <span class="pill">{lbl}</span>
                        {/each}
                      </div>
                    </div>
                  {/if}

                  {#if attachments.length > 0}
                    <div class="task-prop-block">
                      <div class="between">
                        <span class="task-prop-label">Attachments</span>
                        <button
                          type="button"
                          class="task-link-btn"
                          onclick={() => (detailTab = "links")}
                        >
                          {attachments.length} linked →
                        </button>
                      </div>
                    </div>
                  {/if}

                  <div class="task-prop-footer">
                    <span class="meta" title="Last updated">
                      {formatTime(selectedIssue.updated_at)}
                    </span>
                    <button
                      type="button"
                      class="task-micro-btn"
                      disabled={busyAction}
                      onclick={() => void toggleIssueArchived(selectedIssue!)}
                    >
                      {selectedIssue.archived_at ? "Unarchive" : "Archive"}
                    </button>
                  </div>
                </aside>
              </div>

            {:else if detailTab === "comments"}
              <!-- Activity / Comments Tab -->
              <div class="stack" style="gap: 10px;">
                {#if loadingDetail && comments.length === 0}
                  <p class="meta" style="margin: 0;">Loading comments…</p>
                {:else if comments.length === 0}
                  <p class="meta" style="margin: 0;">No comments on this task yet.</p>
                {:else}
                  <div class="task-comment-list">
                    {#each comments as comment, idx (comment.id)}
                      <div class="task-comment-item">
                        <div class="task-comment-head">
                          <strong class="task-comment-author">{comment.agent}</strong>
                          <span class="meta">{formatTime(comment.created_at)}</span>
                        </div>
                        <div
                          class={[
                            "task-comment-body",
                            isVerboseOlderComment(comment, idx, comments.length) &&
                              !expandedCommentIds[comment.id] &&
                              "clamped",
                          ]}
                        >
                          <MarkdownBody source={comment.body} />
                        </div>
                        {#if isVerboseOlderComment(comment, idx, comments.length)}
                          <button
                            type="button"
                            class="ghost small task-expand-btn"
                            onclick={() =>
                              (expandedCommentIds = {
                                ...expandedCommentIds,
                                [comment.id]: !expandedCommentIds[comment.id],
                              })}
                          >
                            {expandedCommentIds[comment.id] ? "Show less" : "Show full comment"}
                          </button>
                        {/if}
                      </div>
                    {/each}
                  </div>
                {/if}

                <form class="task-comment-form" onsubmit={postComment}>
                  <textarea
                    placeholder="Leave a comment or handoff note…"
                    bind:value={newComment}
                    rows="2"
                  ></textarea>
                  <div class="between">
                    <span class="meta">Markdown supported</span>
                    <button
                      type="submit"
                      class="primary small"
                      disabled={postingComment || !newComment.trim()}
                      title={postingComment
                        ? "Posting comment…"
                        : !newComment.trim()
                          ? "Write a comment first"
                          : "Post comment"}
                    >
                      {postingComment ? "Posting…" : "Post comment"}
                    </button>
                  </div>
                </form>
              </div>

            {:else if detailTab === "runs"}
              <!-- Runs & Workflows Tab -->
              <div class="stack" style="gap: 10px;">
                {#if workflows.length > 0 && !hasActiveIssueRun}
                  <form
                    class="row"
                    style="gap: 6px;"
                    onsubmit={(e) => {
                      e.preventDefault();
                      void startWorkflowOnIssue(selectedIssue!.id);
                    }}
                  >
                    <select
                      aria-label="Run workflow"
                      bind:value={selectedWorkflowId}
                      disabled={startingWorkflow}
                      style="flex: 1; min-width: 140px;"
                    >
                      {#each workflows as wf (wf.workflow.id)}
                        <option value={wf.workflow.id}>{wf.workflow.name}</option>
                      {/each}
                    </select>
                    <button
                      type="submit"
                      class="ok small"
                      disabled={startingWorkflow || !selectedWorkflowId}
                    >
                      {startingWorkflow ? "Starting…" : "Start workflow"}
                    </button>
                  </form>
                {/if}

                {#if lastStartedRun && lastStartedRun.issue_id === selectedIssue.id}
                  <div class="row meta" style="gap: 6px;">
                    <span>
                      Started
                      <strong style="color: var(--text);">
                        {workflowName(lastStartedRun.workflow_id)}
                      </strong>
                    </span>
                    <button
                      type="button"
                      class="pill info dag-jump-pill"
                      onclick={() => onOpenWorkflowRun(lastStartedRun!.id)}
                    >
                      View DAG →
                    </button>
                  </div>
                {/if}

                {#if loadingDetail && totalIssueRunsCount === 0}
                  <p class="meta" style="margin: 0;">Loading runs…</p>
                {:else if totalIssueRunsCount === 0}
                  <p class="meta" style="margin: 0;">No runs recorded on this task yet.</p>
                {:else}
                  <div class="task-runs-group">
                    {#each issueWorkflowRuns as run (run.id)}
                      <div class="task-run-row">
                        <div class="row" style="gap: 6px; min-width: 0; flex: 1;">
                          <span class="pill {run.status}">{run.status}</span>
                          <span style="font-weight: 600; font-size: 12.5px;">
                            {workflowName(run.workflow_id)}
                          </span>
                          <span class="meta mono">Loop {run.loop_count}</span>
                          <span class="meta mono">{formatCost(run.total_cost_usd)}</span>
                          <span class="meta">{formatTime(run.started_at)}</span>
                        </div>
                        <button
                          type="button"
                          class="pill info dag-jump-pill"
                          onclick={() => onOpenWorkflowRun(run.id)}
                        >
                          View DAG →
                        </button>
                      </div>
                    {/each}
                    {#each issueStandaloneRuns as run (run.id)}
                      <div class="task-run-row">
                        <div class="row" style="gap: 6px; min-width: 0; flex: 1;">
                          <span class="pill {run.status}">{run.status}</span>
                          {#if run.outcome && run.outcome !== run.status}
                            <span class="pill">{run.outcome}</span>
                          {/if}
                          <span class="mono" style="font-weight: 600; font-size: 12px;">
                            {run.id}
                          </span>
                          <span class="meta">{formatTriggerLabel(run.trigger_kind)}</span>
                          <span class="meta mono">{run.agent_name}</span>
                          {#if (run.cost_usd ?? 0) > 0}
                            <span class="meta mono">{formatCost(run.cost_usd)}</span>
                          {/if}
                        </div>
                        <div class="row" style="gap: 6px;">
                          <span class="meta mono">
                            {formatTime(run.finished_at || run.started_at || run.created_at)}
                          </span>
                          {#if run.status === "queued" || run.status === "running"}
                            <button
                              type="button"
                              class="danger small"
                              disabled={cancelingRunId === run.id}
                              onclick={() => void cancelPlanRun(run.id)}
                            >
                              {cancelingRunId === run.id ? "…" : "Cancel"}
                            </button>
                          {/if}
                        </div>
                      </div>
                    {/each}
                  </div>
                {/if}
              </div>

            {:else if detailTab === "links"}
              <!-- Dependencies & Attachments Tab -->
              <div class="stack" style="gap: 14px;">
                <section class="stack" style="gap: 8px;">
                  <h2 style="margin: 0;">
                    Dependencies ({blockedByLinks.length + blocksLinks.length})
                  </h2>
                  {#if loadingDetail && issueLinks.length === 0}
                    <p class="meta" style="margin: 0;">Loading…</p>
                  {:else}
                    <div class="grid-2" style="align-items: start;">
                      <div class="dep-group">
                        <div class="dep-label">Blocked by</div>
                        {#if blockedByLinks.length === 0}
                          <span class="meta">None</span>
                        {:else}
                          <div class="dep-chips">
                            {#each blockedByLinks as link (`${link.issue}:${link.other}`)}
                              <span
                                class={[
                                  "dep-chip",
                                  isBlockerUnfinished(link.issue) && "blocked",
                                ]}
                              >
                                <button
                                  type="button"
                                  class="dep-chip-link"
                                  title={linkedIssueTooltip(link.issue)}
                                  onclick={() => onSelectIssue(link.issue)}
                                >
                                  {linkedIssueLabel(link.issue)}
                                </button>
                                <button
                                  type="button"
                                  class="dep-chip-remove"
                                  aria-label="Remove blocker {linkedIssueLabel(link.issue)}"
                                  disabled={busyLink}
                                  onclick={() =>
                                    void removeBlocksLink(link.issue, selectedIssue!.id)}
                                >
                                  ×
                                </button>
                              </span>
                            {/each}
                          </div>
                        {/if}
                      </div>

                      <div class="dep-group">
                        <div class="dep-label">Blocks</div>
                        {#if blocksLinks.length === 0}
                          <span class="meta">None</span>
                        {:else}
                          <div class="dep-chips">
                            {#each blocksLinks as link (`${link.issue}:${link.other}`)}
                              <span class="dep-chip">
                                <button
                                  type="button"
                                  class="dep-chip-link"
                                  title={linkedIssueTooltip(link.other)}
                                  onclick={() => onSelectIssue(link.other)}
                                >
                                  {linkedIssueLabel(link.other)}
                                </button>
                                <button
                                  type="button"
                                  class="dep-chip-remove"
                                  aria-label="Remove dependent {linkedIssueLabel(link.other)}"
                                  disabled={busyLink}
                                  onclick={() =>
                                    void removeBlocksLink(selectedIssue!.id, link.other)}
                                >
                                  ×
                                </button>
                              </span>
                            {/each}
                          </div>
                        {/if}
                      </div>
                    </div>
                  {/if}

                  <form class="row" style="gap: 6px;" onsubmit={addBlocker}>
                    <select
                      aria-label="Add blocker task"
                      bind:value={selectedBlockerId}
                      disabled={busyLink || eligibleBlockers.length === 0}
                      title={busyLink
                        ? "Updating dependencies…"
                        : eligibleBlockers.length === 0
                          ? "No eligible tasks to add as blocker"
                          : "Choose a blocking task"}
                      style="flex: 1; min-width: 140px;"
                    >
                      <option value="">+ Add blocker…</option>
                      {#each eligibleBlockers as candidate (candidate.id)}
                        <option value={candidate.id}>
                          {candidate.title} ({displayIssueId(candidate.id)})
                        </option>
                      {/each}
                    </select>
                    <button
                      type="submit"
                      class="small"
                      disabled={busyLink || !selectedBlockerId}
                      title={busyLink
                        ? "Updating dependencies…"
                        : !selectedBlockerId
                          ? "Select a blocking task first"
                          : "Add selected task as a blocker"}
                    >
                      Add
                    </button>
                  </form>
                </section>

                <section class="task-links-divider stack" style="gap: 8px;">
                  <h2 style="margin: 0;">Attachments ({attachments.length})</h2>
                  {#if loadingDetail && attachments.length === 0}
                    <p class="meta" style="margin: 0;">Loading…</p>
                  {:else if attachments.length > 0}
                    <div class="stack" style="gap: 5px;">
                      {#each attachments as att (att.id)}
                        <div class="attachment-item">
                          {#if safeUrl(att.url)}
                            <a href={safeUrl(att.url)} target="_blank" rel="noopener noreferrer">
                              {att.label || att.url}
                            </a>
                          {:else}
                            <span class="meta" title="Unsafe URL scheme blocked">
                              {att.label || att.url}
                            </span>
                          {/if}
                          <span class="meta">{att.added_by}</span>
                        </div>
                      {/each}
                    </div>
                  {/if}
                  <form class="row" style="gap: 6px;" onsubmit={addAttachment}>
                    <input
                      type="url"
                      required
                      placeholder="https://..."
                      bind:value={newAttachUrl}
                      style="flex: 1.4; min-width: 130px;"
                    />
                    <input
                      type="text"
                      placeholder="Label"
                      bind:value={newAttachLabel}
                      style="flex: 1; min-width: 80px;"
                    />
                    <button type="submit" class="small" disabled={addingAttachment}>
                      Attach
                    </button>
                  </form>
                </section>
              </div>
            {/if}
          </div>
        </div>
      {:else}
        <div class="panel">
          <p class="meta" style="margin: 0;">
            Select a task to view its description, acceptance criteria, runs, links, and activity.
          </p>
        </div>
      {/if}
    </div>
  </aside>
  {/if}
</div>

<style>
  button.repo-pill-btn {
    cursor: pointer;
    box-shadow: none;
    font-weight: 500;
  }
  button.repo-pill-btn:hover:not(:disabled) {
    border-color: var(--border-strong);
    background: var(--surface-hover);
  }
  .plan-note-compact {
    display: flex;
    align-items: center;
    gap: 7px;
    padding: 4.5px 10px;
    min-width: 0;
  }
  .plan-note-compact.approved {
    background: var(--ok-bg);
    border-color: var(--ok-border);
    color: var(--ok-text);
  }
  .plan-note-label {
    font-weight: 650;
    white-space: nowrap;
    flex: none;
  }
  .plan-note-preview {
    flex: 1 1 auto;
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .plan-note-link {
    flex: none;
    white-space: nowrap;
    border: 0;
    background: transparent;
    box-shadow: none;
    padding: 1px 5px;
    border-radius: 5px;
    font-size: 12px;
    font-weight: 650;
    color: var(--info-text);
    text-decoration: underline;
    text-underline-offset: 2px;
    cursor: pointer;
  }
  .plan-note-link:hover:not(:disabled) {
    background: var(--surface-hover);
    border-color: transparent;
  }
  .plan-note-compact.changes .plan-note-link {
    color: var(--warn-text);
  }
  .plan-note-compact.changes .plan-note-link:hover:not(:disabled) {
    background: rgba(180, 83, 9, 0.12);
  }
  .plan-note-compact.approved .plan-note-link {
    color: var(--ok-text);
  }
  .plan-note-compact.approved .plan-note-link:hover:not(:disabled) {
    background: rgba(21, 117, 57, 0.11);
  }
  .dep-group {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .dep-label {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-muted);
    text-transform: uppercase;
    letter-spacing: 0.03em;
  }
  .dep-chips {
    display: flex;
    flex-wrap: wrap;
    gap: 5px;
  }
  .dep-chip {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    max-width: 100%;
    padding: 1px 4px 1px 7px;
    border-radius: 6px;
    border: 1px solid var(--border);
    background: var(--surface);
    color: var(--text);
    font-size: 12px;
    line-height: 1.4;
  }
  .dep-chip.blocked {
    background: var(--danger-bg);
    border-color: var(--danger-border);
    color: var(--danger-text);
  }
  .dep-chip-link {
    border: 0;
    background: transparent;
    box-shadow: none;
    padding: 0;
    color: inherit;
    font: inherit;
    cursor: pointer;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 190px;
  }
  .dep-chip-link:hover:not(:disabled) {
    text-decoration: underline;
    background: transparent;
    border-color: transparent;
  }
  .dep-chip-remove {
    border: 0;
    background: transparent;
    box-shadow: none;
    padding: 0 3px;
    color: inherit;
    opacity: 0.65;
    font-size: 13px;
    line-height: 1;
    cursor: pointer;
    border-radius: 4px;
  }
  .dep-chip-remove:hover:not(:disabled) {
    opacity: 1;
    background: var(--surface-hover);
    border-color: transparent;
  }
  .plan-runs-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .plan-run-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 9px 12px;
    border-radius: 8px;
    background: var(--surface-muted, #f1efe9);
    border: 1px solid var(--border, rgba(23, 23, 26, 0.09));
  }
  .plan-run-main {
    min-width: 0;
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .plan-run-prompt {
    font-size: 12px;
    color: var(--text-secondary, #484951);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .plan-run-err {
    font-size: 11.5px;
    color: var(--danger-text, #b8221e);
    word-break: break-word;
  }
  .plan-run-log {
    margin: 0;
    padding: 8px 10px;
    max-height: 220px;
    overflow: auto;
    border-radius: 6px;
    border: 1px solid var(--border);
    background: var(--surface-muted);
    color: var(--text-secondary);
    font-size: 11px;
    line-height: 1.45;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }

  /* Compact Task Detail Layout */
  @media (min-width: 1240px) {
    .plans-layout.has-detail:not(.spec-focus) {
      grid-template-columns: 256px minmax(290px, 0.88fr) minmax(420px, 1.28fr);
    }
  }

  .task-detail-card {
    padding: 0;
    overflow: hidden;
    border-color: var(--border-strong);
    container-type: inline-size;
  }
  .task-detail-header {
    padding: 11px 14px 10px;
  }
  .task-detail-eyebrow {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
    margin-bottom: 5px;
  }
  .task-eyebrow-left,
  .task-eyebrow-right {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  button.task-id-btn {
    padding: 1px 6px;
    border-radius: 5px;
    border: 1px solid var(--border);
    background: var(--surface-muted);
    color: var(--text-secondary);
    font-size: 11px;
    font-weight: 600;
    box-shadow: none;
  }
  button.task-id-btn:hover:not(:disabled) {
    color: var(--text);
    background: var(--surface-hover);
    border-color: var(--border-strong);
  }
  button.task-pill-btn {
    cursor: pointer;
    box-shadow: none;
  }
  button.task-icon-btn {
    width: 24px;
    height: 24px;
    padding: 0;
    font-size: 15px;
    line-height: 1;
    border-radius: 6px;
  }
  .task-detail-header .detail-title {
    font-size: 15.5px;
    line-height: 1.28;
    margin: 0 0 9px;
  }
  .task-controls-row {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .task-select-wrap {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding-left: 8px;
    background: var(--surface-muted);
    border: 1px solid var(--border-strong);
    border-radius: 6px;
    transition: border-color 140ms var(--ease-out), background-color 140ms var(--ease-out);
  }
  .task-select-wrap:focus-within {
    border-color: var(--running-border);
    box-shadow: 0 0 0 2px var(--running-glow);
  }
  select.task-compact-select {
    height: 26px;
    padding: 2px 7px;
    border-radius: 6px;
    font-size: 12px;
    font-weight: 500;
    background: var(--surface-muted);
    border: 1px solid var(--border-strong);
    color: var(--text);
  }
  select.task-compact-select.state {
    border: 0;
    background: transparent;
    padding-left: 0;
    font-weight: 600;
  }
  select.task-compact-select.state:focus {
    box-shadow: none;
  }
  select.task-compact-select.milestone {
    max-width: 170px;
    text-overflow: ellipsis;
  }
  button.task-primary-btn {
    height: 26px;
    padding: 2px 10px;
    font-weight: 600;
  }

  /* Task Subnav Tabs */
  .task-subnav {
    display: flex;
    align-items: stretch;
    gap: 2px;
    padding: 0 10px;
    background: var(--subnav-bg);
    border-top: 1px solid var(--border);
    border-bottom: 1px solid var(--border);
    overflow-x: auto;
  }
  button.task-tab {
    position: relative;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 7px 11px;
    border: 0;
    border-radius: 0;
    background: transparent;
    box-shadow: none;
    color: var(--text-secondary);
    font-size: 12.5px;
    font-weight: 600;
    cursor: pointer;
    white-space: nowrap;
  }
  button.task-tab:hover:not(:disabled) {
    color: var(--text);
    background: var(--surface-hover);
  }
  button.task-tab:active:not(:disabled) {
    transform: none;
  }
  button.task-tab::after {
    content: "";
    position: absolute;
    left: 0;
    right: 0;
    bottom: 0;
    height: 2.5px;
    background: transparent;
    transition: background-color 140ms var(--ease-out);
  }
  button.task-tab.active {
    color: var(--text);
    background: var(--surface);
  }
  button.task-tab.active::after {
    background: var(--brand);
  }
  button.task-tab.active .tab-badge {
    background: var(--tab-badge-active-bg);
    color: var(--tab-badge-active-fg);
  }
  .tab-badge.ok,
  button.task-tab.active .tab-badge.ok {
    background: var(--ok-bg);
    color: var(--ok-text);
  }
  .tab-badge.warn,
  button.task-tab.active .tab-badge.warn {
    background: var(--warn-bg);
    color: var(--warn-text);
  }
  .task-live-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--info-text);
    box-shadow: 0 0 0 2px var(--info-bg);
    flex: none;
  }

  .task-tab-panel {
    padding: 13px 14px 14px;
  }

  /* Responsive Overview Two-Column Grid */
  .task-overview-grid {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 12px;
    align-items: start;
  }
  @container (min-width: 600px) {
    .task-overview-grid {
      grid-template-columns: minmax(0, 1fr) 196px;
      gap: 16px;
    }
  }

  .task-overview-main {
    min-width: 0;
    display: flex;
    flex-direction: column;
  }
  .task-overview-main .detail-body {
    margin: 0;
  }
  .task-overview-main .detail-body :global(.md-pre) {
    max-height: 220px;
    overflow: auto;
  }
  .task-prose-wrap.clamped {
    position: relative;
    max-height: 250px;
    overflow: hidden;
  }
  .task-prose-wrap.clamped::after {
    content: "";
    position: absolute;
    left: 0;
    right: 0;
    bottom: 0;
    height: 44px;
    background: linear-gradient(to bottom, transparent, var(--surface));
    pointer-events: none;
  }
  button.task-expand-btn {
    align-self: flex-start;
    margin-top: 4px;
    padding: 2px 7px;
    font-size: 11.5px;
    font-weight: 600;
    color: var(--info-text);
  }

  /* Compact Acceptance Criteria Group */
  .task-criteria-section.with-top-gap {
    margin-top: 12px;
    padding-top: 11px;
    border-top: 1px solid var(--border);
  }
  .task-criteria-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    margin-bottom: 7px;
  }
  .task-criteria-head h2 {
    margin: 0;
  }
  .task-criteria-progress {
    display: inline-flex;
    align-items: center;
    gap: 7px;
  }
  .task-criteria-bar {
    width: 64px;
    height: 5px;
    border-radius: 999px;
    background: var(--surface-pill);
    overflow: hidden;
  }
  .task-criteria-fill {
    height: 100%;
    background: var(--ok-text);
    border-radius: 999px;
    transition: width 180ms var(--ease-out);
  }
  .task-criteria-count {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-muted);
  }
  .task-criteria-count.complete {
    color: var(--ok-text);
  }
  .criteria-group {
    border: 1px solid var(--border-strong);
    border-radius: 8px;
    background: var(--surface);
    overflow: hidden;
  }
  .criteria-row {
    display: flex;
    align-items: flex-start;
    gap: 8px;
    padding: 6px 10px;
    border-bottom: 1px solid var(--border);
    transition: background-color 120ms var(--ease-out);
  }
  .criteria-row:last-child {
    border-bottom: 0;
  }
  .criteria-row:hover {
    background: var(--surface-muted);
  }
  .criteria-row.nested {
    padding-left: 24px;
  }
  .criteria-row.busy {
    opacity: 0.6;
  }
  .criteria-row > input[type="checkbox"] {
    margin-top: 2.5px;
    flex: none;
  }
  .criteria-body {
    flex: 1;
    min-width: 0;
    cursor: pointer;
  }
  .criteria-body :global(.md-flow) {
    gap: 3px;
    font-size: 12.5px;
    line-height: 1.42;
  }
  .criteria-row.ticked .criteria-body :global(.md-flow) {
    color: var(--text-muted);
    text-decoration: line-through;
  }

  .task-verification-strip {
    margin-top: 10px;
    padding: 6px 9px;
    border-radius: 7px;
    background: var(--surface-muted);
    border: 1px solid var(--border);
    display: flex;
    align-items: baseline;
    gap: 8px;
    flex-wrap: wrap;
    font-size: 12px;
  }

  button.task-latest-comment {
    margin-top: 10px;
    width: 100%;
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 5px 9px;
    border-radius: 7px;
    border: 1px solid var(--border);
    background: var(--subnav-bg);
    box-shadow: none;
    font-size: 12px;
    text-align: left;
    min-width: 0;
  }
  button.task-latest-comment:hover:not(:disabled) {
    background: var(--surface-hover);
    border-color: var(--border-strong);
  }
  .task-latest-who {
    font-weight: 600;
    color: var(--text);
    flex: none;
  }
  .task-latest-preview {
    flex: 1;
    min-width: 0;
    color: var(--text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .task-latest-more {
    flex: none;
    font-size: 11.5px;
    font-weight: 600;
    color: var(--info-text);
  }

  /* Overview Properties Sidebar */
  .task-overview-rail {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(160px, 1fr));
    gap: 8px;
    padding: 9px 10px;
    border-radius: 8px;
    background: var(--subnav-bg);
    border: 1px solid var(--border);
  }
  @container (min-width: 600px) {
    .task-overview-rail {
      display: flex;
      flex-direction: column;
      gap: 9px;
    }
  }
  .task-prop-block {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  @container (min-width: 600px) {
    .task-prop-block + .task-prop-block {
      padding-top: 8px;
      border-top: 1px solid var(--border);
    }
  }
  .task-prop-label {
    font-size: 10.5px;
    font-weight: 650;
    text-transform: uppercase;
    letter-spacing: 0.05em;
    color: var(--text-muted);
  }
  .task-prop-val {
    font-size: 11.5px;
    line-height: 1.35;
    word-break: break-word;
  }
  button.task-micro-btn {
    padding: 1.5px 6px;
    font-size: 11px;
    border-radius: 5px;
    box-shadow: none;
    background: var(--surface);
  }
  button.task-micro-btn.danger {
    color: var(--danger-text);
    border-color: var(--danger-border);
  }
  button.task-link-btn {
    padding: 0 3px;
    border: 0;
    background: transparent;
    box-shadow: none;
    font-size: 11px;
    font-weight: 600;
    color: var(--info-text);
  }
  button.task-link-btn:hover:not(:disabled) {
    text-decoration: underline;
    background: transparent;
  }
  .task-mini-wf-form {
    display: flex;
    gap: 4px;
    align-items: center;
    margin-top: 2px;
  }
  .task-mini-wf-form select {
    flex: 1;
    min-width: 0;
    background: var(--surface);
  }
  .task-prop-footer {
    grid-column: 1 / -1;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    padding-top: 7px;
    border-top: 1px solid var(--border);
  }

  /* Activity / Comments Tab */
  .task-comment-list {
    display: flex;
    flex-direction: column;
    border: 1px solid var(--border);
    border-radius: 8px;
    background: var(--surface);
    overflow: hidden;
  }
  .task-comment-item {
    padding: 9px 11px;
    border-bottom: 1px solid var(--border);
  }
  .task-comment-item:last-child {
    border-bottom: 0;
  }
  .task-comment-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    margin-bottom: 4px;
  }
  .task-comment-author {
    font-size: 12px;
    font-weight: 650;
    color: var(--text);
  }
  .task-comment-body :global(.md-flow) {
    gap: 6px;
    font-size: 12.5px;
    line-height: 1.48;
  }
  .task-comment-body :global(.md-pre) {
    max-height: 200px;
    overflow: auto;
  }
  .task-comment-body.clamped {
    position: relative;
    max-height: 128px;
    overflow: hidden;
  }
  .task-comment-body.clamped::after {
    content: "";
    position: absolute;
    left: 0;
    right: 0;
    bottom: 0;
    height: 36px;
    background: linear-gradient(to bottom, transparent, var(--surface));
    pointer-events: none;
  }
  .task-comment-form {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .task-comment-form textarea {
    min-height: 52px;
    font-size: 12.5px;
  }

  /* Runs Tab & Links Tab */
  .task-runs-group {
    border: 1px solid var(--border);
    border-radius: 8px;
    background: var(--surface);
    overflow: hidden;
  }
  .task-run-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 7px 10px;
    border-bottom: 1px solid var(--border);
    flex-wrap: wrap;
  }
  .task-run-row:last-child {
    border-bottom: 0;
  }
  .task-links-divider {
    padding-top: 12px;
    border-top: 1px solid var(--border);
  }
</style>
