<script lang="ts">
  import { orderIssues } from "../lib/orderIssues";
  import SpecPanel from "./SpecPanel.svelte";
  import type {
    ApprovalStatus,
    Attachment,
    Comment,
    Issue,
    IssueState,
    Milestone,
    PlanReviewResponse,
    PlanStatus,
    ProjectDetail,
    ProjectSummary,
    Run,
    WorkflowDetail,
    WorkflowRun,
  } from "../lib/types";
  import {
    api,
    formatCost,
    formatTime,
    leaseText,
    parseCheckboxes,
  } from "../lib/api";
  import { openContextMenu } from "../lib/contextMenu.svelte";
  import { routeUrl } from "../lib/router";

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
        return "Draft";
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

  function repoHref(raw: string): string | null {
    const trimmed = raw.trim();
    if (!trimmed) return null;
    if (/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(trimmed)) {
      const clean = trimmed.endsWith(".git") ? trimmed.slice(0, -4) : trimmed;
      return `https://github.com/${clean}`;
    }
    try {
      const parsed = new URL(trimmed);
      if (parsed.protocol === "https:") {
        return parsed.href;
      }
      return null;
    } catch {
      return null;
    }
  }

  let projectDetail = $state<ProjectDetail | null>(null);
  let projectStatus = $state<PlanStatus | null>(null);
  let loadingProject = $state(false);
  let projectTab = $state<"issues" | "spec">("issues");
  let openSpecCommentCount = $state(0);

  let error = $state("");
  let notice = $state("");
  let noticeTimer: ReturnType<typeof setTimeout> | null = null;

  let nowSec = $state(Math.floor(Date.now() / 1000));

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

  // Approval / Request Changes
  let showChangesBox = $state(false);
  let changesNote = $state("");
  let submittingApproval = $state(false);

  // Quick Add Issue form
  let newIssueTitle = $state("");
  let newIssueBody = $state("");
  let newIssueMilestone = $state("");
  let newIssuePriority = $state("0");
  let addingIssue = $state(false);

  // Issue detail state
  let comments = $state<Comment[]>([]);
  let attachments = $state<Attachment[]>([]);
  let allWorkflowRuns = $state<WorkflowRun[]>([]);
  let issueWorkflowRuns = $state<WorkflowRun[]>([]);
  let selectedWorkflowId = $state("");
  let startingWorkflow = $state(false);
  let lastStartedRun = $state<WorkflowRun | null>(null);
  let loadingDetail = $state(false);
  let detailError = $state("");
  let newComment = $state("");
  let postingComment = $state(false);
  let newAttachUrl = $state("");
  let newAttachLabel = $state("");
  let addingAttachment = $state(false);
  let busyAction = $state(false);
  let busyCheckIndex = $state<number | null>(null);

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

  // Clear pending notice timeout on teardown.
  $effect(() => {
    return () => {
      if (noticeTimer) clearTimeout(noticeTimer);
    };
  });

  function showNotice(message: string) {
    notice = message;
    if (noticeTimer) clearTimeout(noticeTimer);
    noticeTimer = setTimeout(() => {
      notice = "";
    }, 3500);
  }

  async function copyText(text: string, label: string) {
    try {
      await navigator.clipboard.writeText(text);
      showNotice(`Copied ${label}: ${text}`);
    } catch {
      error = `Could not copy ${label} to clipboard.`;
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
      const [detail, status, wfRuns, reviewSummary] = await Promise.all([
        api<ProjectDetail>(
          "GET",
          `/projects/${encoded}?include_archived=${includeArchived ? "true" : "false"}`,
        ),
        api<PlanStatus>("GET", `/projects/${encoded}/status`),
        api<WorkflowRun[]>("GET", "/workflow-runs"),
        api<PlanReviewResponse>("GET", `/projects/${encoded}/reviews`).catch(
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
      }
    } catch (err) {
      if (seq !== projectLoadSeq) return;
      error = err instanceof Error ? err.message : String(err);
    } finally {
      if (seq === projectLoadSeq) loadingProject = false;
    }
  }

  let lastLoadedProjectId: string | null = null;
  $effect(() => {
    const pid = selectedProjectId;
    const arch = showArchived;
    if (pid !== lastLoadedProjectId) {
      lastLoadedProjectId = pid;
      showChangesBox = false;
      changesNote = "";
      showEditRepo = false;
      editRepo = "";
      editDefaultBranch = "";
      newIssueMilestone = "";
      projectTab = "issues";
      openSpecCommentCount = 0;
      error = "";
    }
    if (!pid) {
      projectDetail = null;
      projectStatus = null;
      allWorkflowRuns = [];
      return;
    }
    void loadProject(pid, arch);
  });

  async function loadIssueDetail(issueId: string) {
    const seq = ++detailLoadSeq;
    loadingDetail = true;
    detailError = "";
    try {
      const encoded = encodeURIComponent(issueId);
      const [loadedComments, loadedAttachments, loadedRuns] = await Promise.all([
        api<Comment[]>("GET", `/issues/${encoded}/comments`),
        api<Attachment[]>("GET", `/issues/${encoded}/attachments`),
        api<WorkflowRun[]>("GET", `/workflow-runs?issue_id=${encoded}`),
      ]);
      if (seq !== detailLoadSeq) return;
      comments = loadedComments;
      attachments = loadedAttachments;
      issueWorkflowRuns = loadedRuns;
    } catch (err) {
      if (seq !== detailLoadSeq) return;
      detailError = err instanceof Error ? err.message : String(err);
    } finally {
      if (seq === detailLoadSeq) loadingDetail = false;
    }
  }

  $effect(() => {
    const id = selectedIssueId;
    lastStartedRun = null;
    if (!id) {
      comments = [];
      attachments = [];
      issueWorkflowRuns = [];
      detailError = "";
      return;
    }
    void loadIssueDetail(id);
  });

  async function refreshAll() {
    await onRefresh();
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

  let selectedIssueCheckboxes = $derived(
    selectedIssue ? parseCheckboxes(selectedIssue.body) : [],
  );

  function selectProject(id: string | null) {
    onSelectProject(id);
    showChangesBox = false;
    changesNote = "";
    showEditRepo = false;
    editRepo = "";
    editDefaultBranch = "";
    newIssueMilestone = "";
    error = "";
  }

  async function runAction(fn: () => Promise<void>, isDetail = false) {
    if (isDetail) {
      detailError = "";
    } else {
      error = "";
    }
    try {
      await fn();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      if (isDetail) {
        detailError = msg;
      } else {
        error = msg;
      }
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
      showNotice(`Created plan “${name}”.`);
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
    showChangesBox = false;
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
      showNotice(editRepo.trim() ? "Updated repository settings." : "Cleared repository.");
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
      showNotice(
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
      showNotice(project.archived_at ? "Plan unarchived." : "Plan archived.");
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
        showNotice("No ready step available to claim.");
      } else {
        onSelectIssue(next.issue.id);
        showNotice(`Claimed “${next.issue.title}”.`);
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
      showNotice(
        res.archived === 1
          ? "Archived 1 done issue."
          : `Archived ${res.archived} done issues.`,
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
      showNotice(`Created issue “${created.title}”.`);
      await refreshAll();
    });
    addingIssue = false;
  }

  async function setIssueState(issueId: string, state: IssueState) {
    busyAction = true;
    await runAction(async () => {
      await api("PATCH", `/issues/${encodeURIComponent(issueId)}`, { state });
      await refreshAll();
    }, selectedIssueId === issueId);
    busyAction = false;
  }

  async function toggleIssueArchived(issue: Issue) {
    busyAction = true;
    const action = issue.archived_at ? "unarchive" : "archive";
    await runAction(async () => {
      await api("POST", `/issues/${encodeURIComponent(issue.id)}/${action}`);
      showNotice(issue.archived_at ? "Issue unarchived." : "Issue archived.");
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
      showNotice("Marked step complete.");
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
      showNotice(`Started “${wfName}” on ${issueId}.`);
      await refreshAll();
    }, true);
    startingWorkflow = false;
  }

  // Context menus
  function openProjectMenu(event: MouseEvent, project: ProjectSummary) {
    openContextMenu(event, project.name, [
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
        action: () => claimNextReadyStep(project.id),
      },
      {
        label: "Archive done issues",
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
        hint: "check all",
        action: () => completeStep(issue.id),
      },
      { sep: true },
      {
        label: issue.archived_at ? "Unarchive issue" : "Archive issue",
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
        label: "Copy Issue ID",
        hint: issue.id.slice(0, 8),
        action: () => copyText(issue.id, "Issue ID"),
      },
    ]);
  }
</script>

{#snippet issueCard(issue: Issue)}
  {@const boxes = parseCheckboxes(issue.body)}
  {@const tickedCount = boxes.filter((b) => b.ticked).length}
  {@const blockers = blockedByMap.get(issue.id) ?? []}
  <button
    type="button"
    class="card"
    class:selected={selectedIssueId === issue.id}
    class:archived={Boolean(issue.archived_at)}
    onclick={() => onSelectIssue(issue.id)}
    oncontextmenu={(e) => openIssueMenu(e, issue)}
  >
    <div class="title">{issue.title}</div>
    <div class="row" style="gap: 6px; margin-top: 4px;">
      <span class="pill {issue.state}">{stateLabel(issue.state)}</span>
      {#if issue.archived_at}
        <span class="pill archived">archived</span>
      {/if}
      {#if boxes.length > 0}
        <span class="pill num">{tickedCount}/{boxes.length} criteria</span>
      {/if}
      {#each blockers as blockerId (blockerId)}
        <span class="pill blocked mono" title="Blocked by {blockerId}">
          blocked: {blockerId.slice(0, 8)}
        </span>
      {/each}
    </div>
    {#if issue.claimed_by}
      <div class="meta mono" style="margin-top: 5px;">
        {leaseText(issue, nowSec)}
      </div>
    {/if}
  </button>
{/snippet}

<div class="plans-layout">
  <!-- Left Rail -->
  <aside class="plans-rail">
    <div class="between" style="margin-bottom: 10px;">
      <h2 style="margin: 0;">Plans</h2>
      <label class="row meta" style="gap: 5px; cursor: pointer;">
        <input
          type="checkbox"
          checked={showArchived}
          onchange={(e) => onToggleShowArchived((e.currentTarget as HTMLInputElement).checked)}
        />
        Show archived
      </label>
    </div>

    <button
      type="button"
      class="card"
      class:selected={selectedProjectId === null}
      onclick={() => selectProject(null)}
    >
      <div class="between">
        <span class="title" style="margin: 0;">All Issues</span>
        <span class="pill num">{issues.length}</span>
      </div>
      <div class="meta" style="margin-top: 2px;">Across every plan &amp; standalone</div>
    </button>

    {#each projects as project (project.id)}
      {@const pct = project.counts.total > 0 ? Math.round((project.counts.done / project.counts.total) * 100) : 0}
      <button
        type="button"
        class="card"
        class:selected={selectedProjectId === project.id}
        class:archived={Boolean(project.archived_at)}
        onclick={() => selectProject(project.id)}
        oncontextmenu={(e) => openProjectMenu(e, project)}
      >
        <div class="title">{project.name}</div>
        <div class="row" style="gap: 5px; margin: 4px 0 6px;">
          <span class="pill {project.approval_status}">
            {approvalLabel(project.approval_status)}
          </span>
          {#if project.archived_at}
            <span class="pill archived">archived</span>
          {/if}
          <span class="spacer"></span>
          <span class="meta mono">{project.counts.done}/{project.counts.total}</span>
        </div>
        <div class="progress" aria-label="{pct}% complete">
          <div class="progress-fill" style:width="{pct}%"></div>
        </div>
      </button>
    {/each}

    <div class="section-divider">
      <button
        type="button"
        class="small"
        style="width: 100%;"
        onclick={() => (showNewPlan = !showNewPlan)}
      >
        {showNewPlan ? "Close New Plan" : "+ New Plan"}
      </button>

      {#if showNewPlan}
        <form class="panel stack" style="margin-top: 10px; padding: 12px;" onsubmit={createPlan}>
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
              <input
                type="text"
                placeholder="phin-tech/infinite-monkeys or https://github.com/..."
                bind:value={newPlanRepo}
              />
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
    </div>
  </aside>

  <!-- Main Column -->
  <main class="plans-main-col">
    {#if error}
      <div class="error" role="alert">{error}</div>
    {/if}
    {#if notice}
      <div class="notice" role="status">{notice}</div>
    {/if}

    {#if selectedProjectId && (projectDetail || selectedProjectSummary)}
      {@const proj = projectDetail?.project ?? selectedProjectSummary!}
      {@const counts = projectStatus?.counts ?? selectedProjectSummary?.counts}
      <div class="panel">
        <div class="between" style="align-items: flex-start;">
          <div style="min-width: 0; flex: 1;">
            <div class="row" style="gap: 8px; margin-bottom: 4px;">
              <h3 style="font-size: 16px;">{proj.name}</h3>
              <span class="pill {proj.approval_status}">
                {approvalLabel(proj.approval_status)}
              </span>
              {#if proj.repo}
                {@const href = repoHref(proj.repo)}
                {@const label = `${proj.repo}@${proj.default_branch || "main"}`}
                {#if href}
                  <a
                    class="pill repo-badge mono"
                    {href}
                    target="_blank"
                    rel="noopener noreferrer"
                    title="Open repository"
                  >
                    {label}
                  </a>
                {:else}
                  <span class="pill repo-badge mono">{label}</span>
                {/if}
              {/if}
              {#if proj.archived_at}
                <span class="pill archived">archived</span>
              {/if}
            </div>
            {#if proj.summary}
              <div class="meta">{proj.summary}</div>
            {/if}
            {#if proj.approval_note}
              <div class="meta" style="margin-top: 6px;">
                <strong>Note:</strong> {proj.approval_note}
              </div>
            {/if}
          </div>

          <div class="row" style="gap: 6px;">
            <button
              type="button"
              class="ok small"
              disabled={submittingApproval || proj.approval_status === "approved"}
              onclick={() => setProjectApproval(proj.id, "approved")}
            >
              Approve
            </button>
            <button
              type="button"
              class="warn small"
              disabled={submittingApproval}
              onclick={() => (showChangesBox = !showChangesBox)}
            >
              Request changes
            </button>
            <button
              type="button"
              class="small"
              onclick={() => openEditRepo(proj.repo, proj.default_branch)}
            >
              {proj.repo ? "Edit Repo" : "Add Repo"}
            </button>
            <button
              type="button"
              class="small"
              onclick={() => toggleProjectArchived(proj)}
            >
              {proj.archived_at ? "Unarchive" : "Archive"}
            </button>
            <button
              type="button"
              class="small"
              disabled={doneCountInScope === 0}
              onclick={() => archiveDoneIssues(proj.id)}
            >
              Archive done ({doneCountInScope})
            </button>
          </div>
        </div>

        {#if showEditRepo}
          <form
            class="stack section-divider"
            onsubmit={(e) => void saveProjectRepo(e, proj.id)}
          >
            <div class="grid-2">
              <label class="field">
                Repository
                <input
                  type="text"
                  placeholder="phin-tech/infinite-monkeys or https://github.com/..."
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
              <button type="button" class="ghost small" onclick={() => (showEditRepo = false)}>
                Cancel
              </button>
            </div>
          </form>
        {/if}

        {#if showChangesBox}
          <form
            class="stack section-divider"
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
              <button type="button" class="ghost small" onclick={() => (showChangesBox = false)}>
                Cancel
              </button>
            </div>
          </form>
        {/if}

        {#if counts}
          <div class="stat-strip">
            <span class="stat-chip">ready <strong>{counts.ready}</strong></span>
            <span class="stat-chip">in progress <strong>{counts.in_progress}</strong></span>
            <span class="stat-chip">blocked <strong>{counts.blocked}</strong></span>
            <span class="stat-chip">done <strong>{counts.done}</strong></span>
            <span class="stat-chip">
              criteria <strong>{counts.criteria_done}/{counts.criteria_total}</strong>
            </span>
          </div>
        {/if}

        <div class="tabs" role="tablist" aria-label="Plan section" style="margin-top: 12px;">
          <button
            type="button"
            class="tab"
            role="tab"
            aria-selected={projectTab === "issues"}
            class:active={projectTab === "issues"}
            onclick={() => (projectTab = "issues")}
          >
            Issues
          </button>
          <button
            type="button"
            class="tab"
            role="tab"
            aria-selected={projectTab === "spec"}
            class:active={projectTab === "spec"}
            onclick={() => (projectTab = "spec")}
          >
            Spec
            {#if openSpecCommentCount > 0}
              <span class="pill warn num" style="margin-left: 4px; padding: 0 6px; font-size: 11px;">
                {openSpecCommentCount}
              </span>
            {/if}
          </button>
        </div>
      </div>

      {#if projectTab === "spec"}
        <SpecPanel
          project={proj}
          onProjectUpdated={refreshAll}
          onOpenCommentCountChange={(count) => (openSpecCommentCount = count)}
        />
      {:else}
      <!-- Quick Add Issue in Project -->
      <details class="fold panel" style="margin: 12px 0;">
        <summary>Add Issue</summary>
        <form class="stack" style="margin-top: 10px;" onsubmit={addIssue}>
          <div class="row">
            <input
              type="text"
              required
              placeholder="Issue title"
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
      </details>

      {#if loadingProject && !projectDetail}
        <p class="meta" style="margin-top: 16px;">Loading plan…</p>
      {:else}
        {#each milestoneGroups as group (group.milestone?.id ?? "__none__")}
          <section class="milestone-block">
            <div class="milestone-head">
              <h3>{group.milestone ? group.milestone.name : "No milestone"}</h3>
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
              <p class="meta">No issues in this milestone.</p>
            {:else}
              {#each group.items as issue (issue.id)}
                {@render issueCard(issue)}
              {/each}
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
          <h3 style="font-size: 16px;">All Issues</h3>
          <div class="meta">{filteredAllIssues.length} shown · {issues.length} total</div>
        </div>
        <button
          type="button"
          class="small"
          disabled={doneCountInScope === 0}
          onclick={() => archiveDoneIssues(null)}
        >
          Archive done ({doneCountInScope})
        </button>
      </div>

      <div class="filter-pills" role="group" aria-label="Filter issues by state">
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

      <details class="fold panel" style="margin: 12px 0;">
        <summary>Add Issue</summary>
        <form class="stack" style="margin-top: 10px;" onsubmit={addIssue}>
          <div class="row">
            <input
              type="text"
              required
              placeholder="Issue title"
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
      </details>

      {#if filteredAllIssues.length === 0}
        <div class="panel">
          <p class="meta" style="margin: 0;">No issues match this filter.</p>
        </div>
      {:else}
        {#each filteredAllIssues as issue (issue.id)}
          {@render issueCard(issue)}
        {/each}
      {/if}
    {/if}
  </main>

  <!-- Sticky Detail Column -->
  <aside class="plans-detail-col">
    <div class="detail-sticky">
      {#if selectedIssue}
        <div class="panel">
          <div class="between" style="align-items: flex-start;">
            <div style="min-width: 0; flex: 1;">
              <h3 style="font-size: 15px; word-break: break-word;">{selectedIssue.title}</h3>
              <div class="row" style="gap: 6px; margin-top: 4px;">
                <span class="meta mono">{selectedIssue.id}</span>
                <span class="pill {selectedIssue.state}">{stateLabel(selectedIssue.state)}</span>
                {#if selectedIssue.archived_at}
                  <span class="pill archived">archived</span>
                {/if}
              </div>
            </div>
            <button
              type="button"
              class="ghost small"
              aria-label="Close issue detail"
              onclick={() => onSelectIssue(null)}
            >
              ×
            </button>
          </div>

          {#if detailError}
            <div class="error" role="alert">{detailError}</div>
          {/if}

          <!-- State & Archive controls -->
          <div class="row section-divider" style="gap: 8px;">
            <select
              aria-label="Issue state"
              value={selectedIssue.state}
              disabled={busyAction}
              onchange={(e) =>
                setIssueState(
                  selectedIssue!.id,
                  (e.currentTarget as HTMLSelectElement).value as IssueState,
                )}
            >
              {#each ALL_STATES as st (st)}
                <option value={st}>{stateLabel(st)}</option>
              {/each}
            </select>
            <button
              type="button"
              class="small"
              disabled={busyAction}
              onclick={() => toggleIssueArchived(selectedIssue!)}
            >
              {selectedIssue.archived_at ? "Unarchive" : "Archive"}
            </button>
            <button
              type="button"
              class="ok small"
              disabled={busyAction}
              onclick={() => completeStep(selectedIssue!.id)}
            >
              Complete step
            </button>
          </div>

          <!-- Lease controls -->
          <div class="between section-divider" style="gap: 8px;">
            <span class="meta mono">{leaseText(selectedIssue, nowSec)}</span>
            <div class="row" style="gap: 5px;">
              <button
                type="button"
                class="small"
                disabled={busyAction}
                onclick={() => leaseAction(selectedIssue!.id, "claim")}
              >
                Claim
              </button>
              <button
                type="button"
                class="small"
                disabled={busyAction || !selectedIssue.claimed_by}
                onclick={() => leaseAction(selectedIssue!.id, "renew")}
              >
                Renew
              </button>
              <button
                type="button"
                class="small danger"
                disabled={busyAction || !selectedIssue.claimed_by}
                onclick={() => leaseAction(selectedIssue!.id, "release")}
              >
                Release
              </button>
            </div>
          </div>

          {#if selectedIssue.body}
            <div class="body section-divider">{selectedIssue.body}</div>
          {/if}

          <!-- Workflow Runs & Start Workflow -->
          <div class="section-divider">
            <h2>Workflow Runs ({issueWorkflowRuns.length})</h2>
            {#if loadingDetail && issueWorkflowRuns.length === 0}
              <p class="meta">Loading…</p>
            {:else if issueWorkflowRuns.length === 0}
              <p class="meta" style="margin: 0 0 8px;">No workflow runs on this issue yet.</p>
            {:else}
              <div class="stack" style="gap: 6px; margin-bottom: 8px;">
                {#each issueWorkflowRuns as run (run.id)}
                  <div
                    class="run-item between"
                    style="margin-bottom: 0; padding: 7px 10px; gap: 8px;"
                  >
                    <div class="row" style="gap: 6px; min-width: 0; flex: 1;">
                      <span class="pill {run.status}">{run.status}</span>
                      <span style="font-weight: 600; font-size: 12.5px;">
                        {workflowName(run.workflow_id)}
                      </span>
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
            {/if}

            {#if workflows.length > 0}
              <form
                class="row"
                style="gap: 6px; margin-top: 6px;"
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
                  {startingWorkflow ? "Starting…" : "Start"}
                </button>
              </form>
            {/if}

            {#if lastStartedRun && lastStartedRun.issue_id === selectedIssue.id}
              <div class="row meta" style="gap: 6px; margin-top: 6px;">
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
          </div>

          <!-- Acceptance Criteria -->
          {#if selectedIssueCheckboxes.length > 0}
            <div class="section-divider">
              <h2>
                Acceptance Criteria ({selectedIssueCheckboxes.filter((b) => b.ticked).length}/{selectedIssueCheckboxes.length})
              </h2>
              <div class="checklist">
                {#each selectedIssueCheckboxes as box (box.index)}
                  <label class="check-item" class:ticked={box.ticked}>
                    <input
                      type="checkbox"
                      checked={box.ticked}
                      disabled={busyCheckIndex === box.index}
                      onchange={() =>
                        toggleCheckbox(selectedIssue!, box.index, box.ticked)}
                    />
                    <span>{box.text}</span>
                  </label>
                {/each}
              </div>
            </div>
          {/if}

          <!-- Attachments -->
          <div class="section-divider">
            <h2>Attachments ({attachments.length})</h2>
            {#if loadingDetail && attachments.length === 0}
              <p class="meta">Loading…</p>
            {:else if attachments.length > 0}
              <div class="stack" style="gap: 5px; margin-bottom: 8px;">
                {#each attachments as att (att.id)}
                  {@const href = safeUrl(att.url)}
                  <div class="attachment-item">
                    {#if href}
                      <a {href} target="_blank" rel="noopener noreferrer">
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
            <form class="stack" style="gap: 6px;" onsubmit={addAttachment}>
              <div class="row" style="gap: 6px;">
                <input
                  type="url"
                  required
                  placeholder="https://..."
                  bind:value={newAttachUrl}
                  style="flex: 1.4; min-width: 140px;"
                />
                <input
                  type="text"
                  placeholder="Label"
                  bind:value={newAttachLabel}
                  style="flex: 1; min-width: 90px;"
                />
                <button type="submit" class="small" disabled={addingAttachment}>
                  Attach
                </button>
              </div>
            </form>
          </div>

          <!-- Comments -->
          <div class="section-divider">
            <h2>Comments ({comments.length})</h2>
            {#if loadingDetail && comments.length === 0}
              <p class="meta">Loading…</p>
            {:else if comments.length === 0}
              <p class="meta">No comments yet.</p>
            {:else}
              {#each comments as comment (comment.id)}
                <div class="comment">
                  <div class="between">
                    <strong style="font-size: 12.5px;">{comment.agent}</strong>
                    <span class="meta">{formatTime(comment.created_at)}</span>
                  </div>
                  <div class="comment-body">{comment.body}</div>
                </div>
              {/each}
            {/if}
            <form class="stack" style="margin-top: 8px; gap: 6px;" onsubmit={postComment}>
              <textarea
                placeholder="Leave a comment…"
                bind:value={newComment}
                style="min-height: 60px;"
              ></textarea>
              <div class="row">
                <button type="submit" class="primary small" disabled={postingComment}>
                  {postingComment ? "Posting…" : "Post comment"}
                </button>
              </div>
            </form>
          </div>
        </div>
      {:else}
        <div class="panel">
          <p class="meta" style="margin: 0;">
            Select an issue to view details, acceptance criteria, leases, attachments, and comments.
          </p>
        </div>
      {/if}
    </div>
  </aside>
</div>
