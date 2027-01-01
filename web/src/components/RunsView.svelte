<script lang="ts">
  import { api, formatCost, formatTime, formatTokens } from "../lib/api";
  import { formatRunLogLine } from "../lib/logFormat";
  import { routeUrl } from "../lib/router";
  import { toast, toastError } from "../lib/toasts.svelte";
  import type {
    Identity,
    ProjectSummary,
    Run,
    RunStatus,
    WorkflowDetail,
    WorkflowRun,
  } from "../lib/types";

  type StatusFilter = "all" | "running" | "queued" | "failed";

  interface Props {
    projects: ProjectSummary[];
    workflows: WorkflowDetail[];
    me: Identity | null;
    selectedRunId?: string | null;
    onSelectRun?: (runId: string | null, replace?: boolean) => void;
    onOpenWorkflowRun: (workflowRunId: string) => void;
    onOpenPlan: (projectId: string) => void;
    onRunsChanged?: (runs: Run[]) => void;
  }

  let {
    projects,
    workflows,
    me,
    selectedRunId = null,
    onSelectRun,
    onOpenWorkflowRun,
    onOpenPlan,
    onRunsChanged,
  }: Props = $props();

  let runs = $state<Run[]>([]);
  let workflowRuns = $state<WorkflowRun[]>([]);
  let loading = $state(false);
  let statusFilter = $state<StatusFilter>("all");
  let activeRunId = $state<string | null>(null);
  let inspectedRun = $state<Run | null>(null);
  let releasingId = $state<string | null>(null);
  let cancelingId = $state<string | null>(null);

  let logLines = $state<string[]>([]);
  let logSeq = $state(0);
  let logLoading = $state(false);
  let logContainer = $state<HTMLElement | null>(null);
  let nowSec = $state(Math.floor(Date.now() / 1000));

  const projectById = $derived.by(() => {
    const map = new Map<string, ProjectSummary>();
    for (const p of projects) map.set(p.id, p);
    return map;
  });

  const workflowById = $derived.by(() => {
    const map = new Map<string, WorkflowDetail>();
    for (const w of workflows) map.set(w.workflow.id, w);
    return map;
  });

  const workflowRunById = $derived.by(() => {
    const map = new Map<string, WorkflowRun>();
    for (const wr of workflowRuns) map.set(wr.id, wr);
    return map;
  });

  const counts = $derived.by(() => {
    let running = 0;
    let queued = 0;
    let failed = 0;
    for (const r of runs) {
      if (r.status === "running") running += 1;
      else if (r.status === "queued") queued += 1;
      else if (r.status === "failed") failed += 1;
    }
    return { running, queued, failed };
  });

  const filteredRuns = $derived.by(() => {
    if (statusFilter === "all") return runs;
    return runs.filter((r) => r.status === statusFilter);
  });

  const selectedRun = $derived.by((): Run | null => {
    if (!activeRunId) return null;
    const fromList = runs.find((r) => r.id === activeRunId);
    if (fromList) return fromList;
    return inspectedRun?.id === activeRunId ? inspectedRun : null;
  });

  const selectedWorkflowRun = $derived(
    selectedRun?.workflow_run_id
      ? (workflowRunById.get(selectedRun.workflow_run_id) ?? null)
      : null,
  );

  const selectedWorkflow = $derived(
    selectedWorkflowRun
      ? (workflowById.get(selectedWorkflowRun.workflow_id) ?? null)
      : null,
  );

  const selectedProject = $derived(
    selectedRun?.project_id
      ? (projectById.get(selectedRun.project_id) ?? null)
      : selectedWorkflowRun?.project_id
        ? (projectById.get(selectedWorkflowRun.project_id) ?? null)
        : null,
  );

  function shortId(id: string): string {
    return id.length > 12 ? id.slice(0, 12) : id;
  }

  function formatDuration(seconds: number): string {
    const s = Math.max(0, Math.floor(seconds));
    if (s < 60) return `${s}s`;
    const m = Math.floor(s / 60);
    const rem = s % 60;
    if (m < 60) return `${m}m ${String(rem).padStart(2, "0")}s`;
    const h = Math.floor(m / 60);
    return `${h}h ${String(m % 60).padStart(2, "0")}m`;
  }

  function leaseRemainingSecs(run: Run): number | null {
    if (!run.lease_until) return null;
    return run.lease_until - nowSec;
  }

  function isLeaseLapsed(run: Run): boolean {
    if (run.status === "failed" && run.error && /lease/i.test(run.error)) {
      return true;
    }
    if (run.status === "running" && run.lease_until && run.lease_until <= nowSec) {
      return true;
    }
    return false;
  }

  function elapsedLabel(run: Run): string {
    if (run.status === "running" && run.started_at) {
      return formatDuration(nowSec - run.started_at);
    }
    if (run.status === "queued") {
      return `${formatDuration(nowSec - run.created_at)} wait`;
    }
    if (run.started_at && run.finished_at) {
      return formatDuration(run.finished_at - run.started_at);
    }
    if (run.finished_at) {
      return formatDuration(run.finished_at - run.created_at);
    }
    return "—";
  }

  function triggerSummary(run: Run): string {
    const parts: string[] = [];
    if (run.workflow_run_id) parts.push(run.workflow_run_id);
    if (run.project_id) parts.push(run.project_id);
    if (run.branch) parts.push(run.branch);
    const proj = run.project_id ? projectById.get(run.project_id) : undefined;
    if (proj?.repo) {
      const repoName = proj.repo.split("/").pop() || proj.repo;
      parts.push(repoName);
    } else if (proj?.name) {
      parts.push(proj.name);
    }
    if (run.status === "completed" && run.outcome) {
      parts.push(`outcome: ${run.outcome}`);
    } else if (run.status === "failed" && run.error) {
      const firstLine = run.error.split(/\r?\n/)[0].trim();
      parts.push(firstLine.length > 56 ? `${firstLine.slice(0, 56)}…` : firstLine);
    } else if (!run.workflow_run_id && run.trigger_kind) {
      parts.push(
        run.trigger_id ? `${run.trigger_kind} · ${run.trigger_id}` : run.trigger_kind,
      );
    }
    return parts.join(" · ") || run.agent_name;
  }

  function runHeadline(run: Run): string {
    const tail = run.step_key || run.agent_name || run.trigger_kind;
    return tail ? `${run.id} · ${tail}` : run.id;
  }

  function canReleaseLease(run: Run): boolean {
    if (run.status !== "running") return false;
    if (me && run.claimed_by && run.claimed_by !== me.agent) return false;
    return true;
  }

  function releaseDisabledReason(run: Run): string {
    if (run.status !== "running") {
      return `Run is ${run.status} and has no active lease to release`;
    }
    if (me && run.claimed_by && run.claimed_by !== me.agent) {
      return `Only lease holder "${run.claimed_by}" can release this lease`;
    }
    return "Return this run to the queued state";
  }

  function canCancel(run: Run): boolean {
    return run.status === "queued" || run.status === "running";
  }

  function statusPillClass(status: RunStatus): string {
    return `pill ${status}`;
  }

  function scrollLogsToBottom() {
    if (!logContainer) return;
    const dist =
      logContainer.scrollHeight -
      logContainer.scrollTop -
      logContainer.clientHeight;
    if (dist < 80) {
      logContainer.scrollTop = logContainer.scrollHeight;
    }
  }

  async function loadRuns(silent = false): Promise<void> {
    if (!silent) loading = true;
    try {
      const [runList, wfRunList] = await Promise.all([
        api<Run[]>("GET", "/runs?limit=200"),
        api<WorkflowRun[]>("GET", "/workflow-runs"),
      ]);
      runs = Array.isArray(runList) ? runList : [];
      workflowRuns = Array.isArray(wfRunList) ? wfRunList : [];
      onRunsChanged?.(runs);

      if (activeRunId) {
        const stillInList = runs.find((r) => r.id === activeRunId);
        if (stillInList) {
          inspectedRun = stillInList;
        }
      } else if (!selectedRunId && runs.length > 0) {
        const initial =
          runs.find((r) => r.status === "running") ??
          runs.find((r) => r.status === "queued") ??
          runs[0];
        activeRunId = initial.id;
        inspectedRun = initial;
        onSelectRun?.(initial.id, true);
      }
    } catch (err) {
      if (!silent) {
        toastError(err instanceof Error ? err.message : String(err));
      }
    } finally {
      if (!silent) loading = false;
    }
  }

  async function loadRunDetail(runId: string): Promise<void> {
    try {
      const detail = await api<Run>("GET", `/runs/${encodeURIComponent(runId)}`);
      if (activeRunId !== runId) return;
      inspectedRun = detail;
      runs = runs.some((r) => r.id === detail.id)
        ? runs.map((r) => (r.id === detail.id ? detail : r))
        : [detail, ...runs];
      onRunsChanged?.(runs);
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  async function pollLogs(runId: string, reset = false): Promise<void> {
    if (reset) logLoading = true;
    try {
      const after = reset ? 0 : logSeq;
      const res = await api<{
        lines: { seq: number; text: string }[];
        next_seq: number;
      }>("GET", `/runs/${encodeURIComponent(runId)}/logs?after=${after}`);
      if (activeRunId !== runId) return;
      if (reset) {
        logLines = res.lines.map((l) => formatRunLogLine(l.text)).slice(-500);
        logSeq = res.next_seq;
      } else if (res.lines.length > 0) {
        logLines = [...logLines, ...res.lines.map((l) => formatRunLogLine(l.text))].slice(-500);
        logSeq = res.next_seq;
      }
      queueMicrotask(scrollLogsToBottom);
    } catch {
      // Log polling is best-effort; keep run details usable.
    } finally {
      if (reset && activeRunId === runId) {
        logLoading = false;
      }
    }
  }

  function selectRun(runId: string): void {
    if (activeRunId === runId) return;
    activeRunId = runId;
    const match = runs.find((r) => r.id === runId) ?? null;
    inspectedRun = match;
    logLines = [];
    logSeq = 0;
    onSelectRun?.(runId);
    if (!match) {
      void loadRunDetail(runId);
    }
    void pollLogs(runId, true);
  }

  function toggleFilter(next: StatusFilter): void {
    statusFilter = statusFilter === next && next !== "all" ? "all" : next;
  }

  async function handleReleaseLease(run: Run): Promise<void> {
    releasingId = run.id;
    try {
      const updated = await api<Run>(
        "POST",
        `/runs/${encodeURIComponent(run.id)}/release`,
      );
      runs = runs.map((r) => (r.id === updated.id ? updated : r));
      if (inspectedRun?.id === updated.id) inspectedRun = updated;
      onRunsChanged?.(runs);
      toast(`Released lease on ${updated.id}.`);
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      releasingId = null;
    }
  }

  async function handleCancelRun(run: Run): Promise<void> {
    cancelingId = run.id;
    try {
      const updated = await api<Run>(
        "POST",
        `/runs/${encodeURIComponent(run.id)}/cancel`,
      );
      runs = runs.map((r) => (r.id === updated.id ? updated : r));
      if (inspectedRun?.id === updated.id) inspectedRun = updated;
      onRunsChanged?.(runs);
      toast(`Canceled ${updated.id}.`);
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      cancelingId = null;
    }
  }

  async function copyRunLink(runId: string): Promise<void> {
    const url = routeUrl({
      tab: "runs",
      projectId: null,
      workflowId: null,
      workflowRunId: null,
      runId,
    });
    try {
      await navigator.clipboard.writeText(url);
      toast(`Copied link: ${url}`);
    } catch {
      toastError("Could not copy link to clipboard.");
    }
  }

  // Sync external route changes into local activeRunId
  $effect(() => {
    const incoming = selectedRunId ?? null;
    if (incoming && incoming !== activeRunId) {
      activeRunId = incoming;
      const match = runs.find((r) => r.id === incoming) ?? null;
      inspectedRun = match;
      logLines = [];
      logSeq = 0;
      if (!match) {
        void loadRunDetail(incoming);
      }
      void pollLogs(incoming, true);
    }
  });

  // Initial load + 4s queue polling + 1s clock tick
  $effect(() => {
    void loadRuns(false);
    const pollTimer = setInterval(() => void loadRuns(true), 4_000);
    const clockTimer = setInterval(() => {
      nowSec = Math.floor(Date.now() / 1000);
    }, 1_000);
    return () => {
      clearInterval(pollTimer);
      clearInterval(clockTimer);
    };
  });

  // Fetch and tail logs for the selected run
  let lastLoggedRunId = "";
  $effect(() => {
    const runId = activeRunId;
    const status = selectedRun?.status ?? null;
    if (!runId) {
      lastLoggedRunId = "";
      logLines = [];
      logSeq = 0;
      return;
    }
    if (runId !== lastLoggedRunId) {
      lastLoggedRunId = runId;
      void pollLogs(runId, true);
    }
    if (status === "running") {
      const logTimer = setInterval(() => void pollLogs(runId, false), 1_500);
      return () => clearInterval(logTimer);
    }
  });
</script>

<div class="runs-workspace">
  <!-- Header bar: title, status counts, filter controls -->
  <div class="runs-header">
    <div class="runs-header-left">
      <h2 class="runs-title">Durable Run Queue</h2>
      <div class="runs-counts">
        <button
          type="button"
          class="pill ok runs-count-btn"
          class:active={statusFilter === "running"}
          onclick={() => toggleFilter("running")}
          title="Filter running runs"
        >
          {counts.running} running
        </button>
        <button
          type="button"
          class="pill warn runs-count-btn"
          class:active={statusFilter === "queued"}
          onclick={() => toggleFilter("queued")}
          title="Filter queued runs"
        >
          {counts.queued} queued
        </button>
        <button
          type="button"
          class="pill bad runs-count-btn"
          class:active={statusFilter === "failed"}
          onclick={() => toggleFilter("failed")}
          title="Filter failed runs"
        >
          {counts.failed} failed
        </button>
      </div>
    </div>

    <div class="runs-header-right">
      <div class="runs-segmented" role="group" aria-label="Filter runs by status">
        <button
          type="button"
          class="runs-seg-btn"
          class:active={statusFilter === "all"}
          onclick={() => {
            statusFilter = "all";
          }}
        >
          All
        </button>
        <button
          type="button"
          class="runs-seg-btn"
          class:active={statusFilter === "running"}
          onclick={() => {
            statusFilter = "running";
          }}
        >
          Running
        </button>
        <button
          type="button"
          class="runs-seg-btn"
          class:active={statusFilter === "queued"}
          onclick={() => {
            statusFilter = "queued";
          }}
        >
          Queued
        </button>
        <button
          type="button"
          class="runs-seg-btn"
          class:active={statusFilter === "failed"}
          onclick={() => {
            statusFilter = "failed";
          }}
        >
          Failed
        </button>
      </div>

      <button
        type="button"
        class="small"
        onclick={() => void loadRuns(false)}
        disabled={loading}
        title="Refresh run queue"
      >
        {loading ? "Refreshing…" : "↻ Refresh"}
      </button>
    </div>
  </div>

  <!-- Main split layout: Queue Table + Right-hand Run Inspector -->
  <div class="runs-body">
    <div class="runs-table-pane">
      <div class="runs-table-card">
        {#if filteredRuns.length === 0}
          <div class="runs-empty">
            {#if loading}
              <p class="meta">Loading durable runs queue…</p>
            {:else if statusFilter !== "all"}
              <p class="meta" style="margin: 0 0 8px;">
                No {statusFilter} runs right now.
              </p>
              <button
                type="button"
                class="small"
                onclick={() => {
                  statusFilter = "all";
                }}
              >
                Show all runs
              </button>
            {:else}
              <p class="meta" style="margin: 0;">
                No runs have been enqueued yet. Start a workflow, trigger a schedule, or start a build on a plan.
              </p>
            {/if}
          </div>
        {:else}
          <table class="runs-table">
            <thead>
              <tr>
                <th>Run / Trigger</th>
                <th>Status</th>
                <th>Worker &amp; Lease</th>
                <th>Usage</th>
                <th>Elapsed</th>
              </tr>
            </thead>
            <tbody>
              {#each filteredRuns as run (run.id)}
                {@const isSelected = activeRunId === run.id}
                {@const totalTokens =
                  (run.input_tokens || 0) + (run.output_tokens || 0)}
                {@const leaseLeft = leaseRemainingSecs(run)}
                {@const lapsed = isLeaseLapsed(run)}
                <tr
                  class="runs-row"
                  class:selected={isSelected}
                  tabindex="0"
                  aria-selected={isSelected}
                  onclick={() => selectRun(run.id)}
                  onkeydown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      selectRun(run.id);
                    }
                  }}
                >
                  <td class="runs-cell-trigger">
                    <div class="runs-primary mono">{runHeadline(run)}</div>
                    <div
                      class="runs-secondary"
                      class:error-text={run.status === "failed" && Boolean(run.error)}
                    >
                      {triggerSummary(run)}
                    </div>
                  </td>

                  <td>
                    <span class={statusPillClass(run.status)}>{run.status}</span>
                  </td>

                  <td>
                    {#if run.claimed_by}
                      <div class="runs-worker" class:error-text={lapsed}>
                        {run.claimed_by}{lapsed ? " (lapsed)" : ""}
                      </div>
                      {#if run.status === "running" && leaseLeft !== null}
                        <div
                          class="runs-lease-sub"
                          class:ok-text={leaseLeft > 0}
                          class:error-text={leaseLeft <= 0}
                        >
                          {leaseLeft > 0
                            ? `lease ${formatDuration(leaseLeft)} left`
                            : "lease expired"}
                        </div>
                      {/if}
                    {:else if lapsed}
                      <div class="runs-worker error-text">lease lapsed</div>
                    {:else}
                      <span class="meta">unclaimed</span>
                    {/if}
                  </td>

                  <td class="mono runs-cell-usage">
                    {#if totalTokens > 0 || (run.cost_usd || 0) > 0}
                      {formatTokens(totalTokens)} tok · {formatCost(run.cost_usd)}
                    {:else}
                      <span class="meta">—</span>
                    {/if}
                  </td>

                  <td class="mono runs-cell-elapsed">
                    {elapsedLabel(run)}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        {/if}
      </div>
    </div>

    <!-- Right-hand Run Inspector -->
    <aside class="runs-inspector" aria-label="Run inspector">
      {#if !selectedRun}
        <div class="runs-inspector-empty">
          <p class="meta">Select a run from the queue to inspect its lease, lineage, and output.</p>
        </div>
      {:else}
        {@const leaseLeft = leaseRemainingSecs(selectedRun)}
        {@const lapsed = isLeaseLapsed(selectedRun)}
        {@const totalTokens =
          (selectedRun.input_tokens || 0) + (selectedRun.output_tokens || 0)}
        <div class="runs-insp-scroll">
          <div class="runs-insp-head">
            <div class="runs-insp-id-row">
              <h3 class="runs-insp-id mono">{selectedRun.id}</h3>
              <button
                type="button"
                class="small ghost runs-copy-btn"
                title="Copy direct link to this run"
                onclick={() => void copyRunLink(selectedRun.id)}
              >
                Copy link
              </button>
            </div>
            <span class={statusPillClass(selectedRun.status)}>
              {selectedRun.status}
            </span>
          </div>

          <!-- Lease & Worker Card -->
          <section class="runs-lease-card">
            <div class="runs-section-label">Lease &amp; Worker</div>
            {#if selectedRun.claimed_by}
              <div class="runs-lease-holder">
                Holder: <span class="mono">{selectedRun.claimed_by}</span>
              </div>
              {#if selectedRun.status === "running" && leaseLeft !== null}
                <div
                  class="runs-lease-meta"
                  class:ok-text={leaseLeft > 0}
                  class:error-text={leaseLeft <= 0}
                >
                  {#if leaseLeft > 0}
                    Expires in {formatDuration(leaseLeft)}
                  {:else}
                    Lease expired ({formatTime(selectedRun.lease_until)})
                  {/if}
                </div>
              {:else if selectedRun.finished_at}
                <div class="runs-lease-meta meta">
                  Finished {formatTime(selectedRun.finished_at)}
                </div>
              {/if}
            {:else if selectedRun.status === "queued"}
              <div class="runs-lease-holder">Unclaimed</div>
              <div class="runs-lease-meta meta">
                Waiting in queue since {formatTime(selectedRun.created_at)}
              </div>
            {:else if lapsed}
              <div class="runs-lease-holder error-text">Lease lapsed before finish</div>
              <div class="runs-lease-meta meta">
                Ended {formatTime(selectedRun.finished_at ?? selectedRun.created_at)}
              </div>
            {:else}
              <div class="runs-lease-holder">No active holder</div>
              <div class="runs-lease-meta meta">
                {selectedRun.finished_at
                  ? `Finished ${formatTime(selectedRun.finished_at)}`
                  : `Created ${formatTime(selectedRun.created_at)}`}
              </div>
            {/if}
          </section>

          <!-- Lineage -->
          <section class="runs-lineage">
            <div class="runs-section-label">Lineage</div>
            <div class="runs-lineage-list">
              {#if selectedRun.workflow_run_id}
                <button
                  type="button"
                  class="runs-lineage-link"
                  onclick={() =>
                    selectedRun.workflow_run_id &&
                    onOpenWorkflowRun(selectedRun.workflow_run_id)}
                >
                  Workflow:
                  {selectedWorkflow
                    ? selectedWorkflow.workflow.name
                    : "Workflow run"}
                  ({shortId(selectedRun.workflow_run_id)}) →
                </button>
              {/if}

              <div class="runs-lineage-item">
                {#if selectedRun.step_key}
                  Step: <span class="mono">{selectedRun.step_key}</span>
                  <span class="meta">(#{selectedRun.attempt})</span> ·
                {/if}
                Agent: <span class="mono">{selectedRun.agent_name}</span>
                {#if selectedRun.model}
                  <span class="meta mono"> ({selectedRun.model})</span>
                {/if}
              </div>

              {#if selectedRun.project_id}
                <button
                  type="button"
                  class="runs-lineage-sublink"
                  onclick={() =>
                    selectedRun.project_id && onOpenPlan(selectedRun.project_id)}
                >
                  Plan: <span class="mono">{selectedRun.project_id}</span>
                  {#if selectedProject?.name}
                    <span> · {selectedProject.name}</span>
                  {/if}
                  →
                </button>
              {/if}

              {#if selectedRun.branch}
                <div class="runs-lineage-item meta">
                  Branch: <span class="mono">{selectedRun.branch}</span>
                </div>
              {/if}

              {#if selectedProject?.pr_url}
                <div class="runs-lineage-item meta">
                  PR: <a
                    href={selectedProject.pr_url}
                    target="_blank"
                    rel="noopener noreferrer"
                    class="mono">{selectedProject.pr_url}</a
                  >
                </div>
              {/if}

              {#if selectedProject?.repo}
                <div class="runs-lineage-item meta">
                  Repo: <span class="mono">
                    {selectedProject.repo}{selectedProject.default_branch
                      ? ` · ${selectedProject.default_branch}`
                      : ""}
                  </span>
                </div>
              {/if}

              {#if !selectedRun.workflow_run_id && selectedRun.trigger_kind}
                <div class="runs-lineage-item meta">
                  Trigger: <span class="mono">{selectedRun.trigger_kind}</span>
                  {#if selectedRun.trigger_id}
                    <span class="mono"> · {selectedRun.trigger_id}</span>
                  {/if}
                </div>
              {/if}

              {#if totalTokens > 0 || (selectedRun.cost_usd || 0) > 0}
                <div class="runs-lineage-item meta mono">
                  Usage: {formatTokens(selectedRun.input_tokens)} in / {formatTokens(selectedRun.output_tokens)} out
                  {#if (selectedRun.cache_read_tokens || 0) > 0}
                    / {formatTokens(selectedRun.cache_read_tokens)} cache
                  {/if}
                  · {formatCost(selectedRun.cost_usd)}
                </div>
              {/if}

              {#if selectedRun.outcome}
                <div class="runs-lineage-item">
                  Outcome: <span class="pill {selectedRun.outcome}">{selectedRun.outcome}</span>
                </div>
              {/if}
            </div>

            {#if selectedRun.output_comment}
              <div class="runs-output-box" style="margin-top: 8px; padding: 8px 10px; border-radius: 6px; border: 1px solid var(--border); background: var(--surface-muted); font-size: 12px; white-space: pre-wrap;">
                <div class="runs-section-label" style="margin-bottom: 4px;">Output Comment</div>
                {selectedRun.output_comment}
              </div>
            {/if}

            {#if selectedRun.error}
              <div class="runs-error-box mono">{selectedRun.error}</div>
            {/if}
          </section>

          {#if selectedRun.prompt}
            <details class="runs-prompt-details">
              <summary class="runs-section-label" style="cursor: pointer;">
                Prompt
              </summary>
              <pre class="runs-prompt-body mono">{selectedRun.prompt}</pre>
            </details>
          {/if}

          <!-- Live Output / Logs -->
          <section class="runs-log-card">
            <div class="runs-log-head">
              <div class="row" style="gap: 6px;">
                <span class="runs-log-label">Live Output</span>
                {#if selectedRun.status === "running"}
                  <span class="runs-live-dot" title="Polling every 1.5s"></span>
                {/if}
              </div>
              <button
                type="button"
                class="runs-log-refresh"
                onclick={() => void pollLogs(selectedRun.id, true)}
                disabled={logLoading}
              >
                ↻
              </button>
            </div>
            <pre class="runs-log-body mono" bind:this={logContainer}>{#if logLoading && logLines.length === 0}Loading output…{:else if logLines.length === 0}{selectedRun.status === "queued"
                  ? "Queued — waiting for a worker to claim this run."
                  : selectedRun.status === "running"
                    ? "Waiting for worker output…"
                    : "No live output captured for this run."}{:else}{logLines.join("\n")}{/if}</pre>
          </section>
        </div>

        <!-- Pinned footer actions -->
        <div class="runs-insp-actions">
          <button
            type="button"
            class="runs-action-btn"
            disabled={!canReleaseLease(selectedRun) || releasingId === selectedRun.id}
            title={releaseDisabledReason(selectedRun)}
            onclick={() => void handleReleaseLease(selectedRun)}
          >
            {releasingId === selectedRun.id ? "Releasing…" : "Release Lease"}
          </button>
          <button
            type="button"
            class="runs-action-btn runs-cancel-btn"
            disabled={!canCancel(selectedRun) || cancelingId === selectedRun.id}
            title={canCancel(selectedRun)
              ? "Cancel this run"
              : `Run is already ${selectedRun.status}`}
            onclick={() => void handleCancelRun(selectedRun)}
          >
            {cancelingId === selectedRun.id ? "Canceling…" : "Cancel Run"}
          </button>
        </div>
      {/if}
    </aside>
  </div>
</div>

<style>
  .runs-workspace {
    display: flex;
    flex-direction: column;
    height: calc(100vh - 49px);
    height: calc(100dvh - 49px);
    min-height: 540px;
    overflow: hidden;
    background: var(--bg);
  }

  .runs-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px 16px;
    flex-wrap: wrap;
    padding: 10px 20px;
    background: var(--surface);
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }

  .runs-header-left {
    display: flex;
    align-items: center;
    gap: 12px;
    flex-wrap: wrap;
  }

  .runs-title {
    margin: 0;
    font-size: 15.5px;
    font-weight: 650;
    letter-spacing: -0.015em;
    color: var(--text);
  }

  .runs-counts {
    display: flex;
    align-items: center;
    gap: 7px;
    flex-wrap: wrap;
  }

  .runs-count-btn {
    cursor: pointer;
    font-weight: 600;
    font-size: 11.5px;
    padding: 3px 10px;
    box-shadow: none;
    transition:
      transform 120ms var(--ease-out),
      box-shadow 140ms var(--ease-out);
  }

  .runs-count-btn:hover {
    transform: translateY(-0.5px);
  }

  .runs-count-btn.active {
    box-shadow: 0 0 0 2px var(--border-strong);
  }

  .runs-header-right {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
  }

  .runs-segmented {
    display: inline-flex;
    align-items: center;
    background: var(--surface-pill);
    border: 1px solid var(--border-strong);
    border-radius: 8px;
    padding: 2px;
    gap: 1px;
  }

  .runs-seg-btn {
    border: 0;
    background: transparent;
    box-shadow: none;
    padding: 4px 11px;
    font-size: 12px;
    font-weight: 500;
    border-radius: 6px;
    color: var(--text-secondary);
  }

  .runs-seg-btn:hover:not(:disabled) {
    background: transparent;
    color: var(--text);
  }

  .runs-seg-btn.active {
    background: var(--surface-pill-active);
    color: var(--text);
    font-weight: 600;
    box-shadow: var(--shadow-xs);
  }

  .runs-body {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: minmax(0, 1fr) 372px;
    overflow: hidden;
  }

  .runs-table-pane {
    padding: 16px 18px 24px 20px;
    overflow-y: auto;
    min-width: 0;
  }

  .runs-table-card {
    background: var(--surface);
    border: 1px solid var(--border-strong);
    border-radius: 10px;
    box-shadow: var(--shadow-xs);
    overflow-x: auto;
  }

  .runs-table {
    width: 100%;
    border-collapse: collapse;
    font-size: 13px;
  }

  .runs-table thead th {
    text-align: left;
    padding: 10px 14px;
    font-size: 10.5px;
    font-weight: 600;
    letter-spacing: 0.055em;
    text-transform: uppercase;
    color: var(--text-muted);
    background: var(--subnav-bg);
    border-bottom: 1px solid var(--border);
    white-space: nowrap;
  }

  .runs-row {
    cursor: pointer;
    border-bottom: 1px solid var(--border);
    transition: background-color 120ms var(--ease-out);
  }

  .runs-row:last-child {
    border-bottom: 0;
  }

  .runs-row:hover {
    background: var(--surface-muted);
  }

  .runs-row.selected {
    background: var(--brand-soft);
    box-shadow: inset 3px 0 0 var(--brand);
  }

  .runs-row:focus-visible {
    outline: 2px solid var(--running-border);
    outline-offset: -2px;
  }

  .runs-table td {
    padding: 12px 14px;
    vertical-align: top;
  }

  .runs-cell-trigger {
    min-width: 220px;
  }

  .runs-primary {
    font-size: 12.5px;
    font-weight: 650;
    color: var(--text);
    margin-bottom: 2px;
  }

  .runs-secondary {
    font-size: 11.5px;
    color: var(--text-muted);
    line-height: 1.35;
  }

  .runs-worker {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text);
  }

  .runs-lease-sub {
    font-size: 11.5px;
    margin-top: 2px;
    font-variant-numeric: tabular-nums;
  }

  .runs-cell-usage,
  .runs-cell-elapsed {
    font-size: 12px;
    color: var(--text-secondary);
    white-space: nowrap;
    font-variant-numeric: tabular-nums;
  }

  .ok-text {
    color: var(--ok-text);
  }

  .error-text {
    color: var(--danger-text);
  }

  .runs-empty {
    padding: 36px 20px;
    text-align: center;
  }

  /* Right-hand Inspector */
  .runs-inspector {
    background: var(--surface);
    border-left: 1px solid var(--border-strong);
    display: flex;
    flex-direction: column;
    min-height: 0;
    min-width: 0;
  }

  .runs-inspector-empty {
    padding: 28px 20px;
    text-align: center;
  }

  .runs-insp-scroll {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 16px 18px 18px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .runs-insp-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .runs-insp-id-row {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  .runs-insp-id {
    margin: 0;
    font-size: 15px;
    font-weight: 700;
    color: var(--text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .runs-copy-btn {
    padding: 2px 7px;
    font-size: 11px;
    flex-shrink: 0;
  }

  .runs-section-label {
    font-size: 10px;
    font-weight: 650;
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: var(--text-muted);
    margin-bottom: 6px;
  }

  .runs-lease-card {
    background: var(--subnav-bg);
    border: 1px solid var(--border-strong);
    border-radius: 9px;
    padding: 11px 13px;
  }

  .runs-lease-holder {
    font-size: 13px;
    font-weight: 650;
    color: var(--text);
    margin-bottom: 3px;
  }

  .runs-lease-meta {
    font-size: 12px;
    font-weight: 500;
    font-variant-numeric: tabular-nums;
  }

  .runs-lineage-list {
    display: flex;
    flex-direction: column;
    gap: 5px;
    font-size: 12.5px;
    line-height: 1.4;
  }

  .runs-lineage-link {
    display: inline-flex;
    align-items: center;
    justify-content: flex-start;
    text-align: left;
    padding: 0;
    border: 0;
    background: transparent;
    box-shadow: none;
    color: var(--brand);
    font-size: 12.5px;
    font-weight: 600;
    cursor: pointer;
  }

  .runs-lineage-link:hover:not(:disabled) {
    background: transparent;
    text-decoration: underline;
  }

  .runs-lineage-sublink {
    display: inline-flex;
    align-items: center;
    justify-content: flex-start;
    text-align: left;
    padding: 0;
    border: 0;
    background: transparent;
    box-shadow: none;
    color: var(--info-text);
    font-size: 12px;
    font-weight: 500;
    cursor: pointer;
  }

  .runs-lineage-sublink:hover:not(:disabled) {
    background: transparent;
    text-decoration: underline;
  }

  .runs-lineage-item {
    color: var(--text-secondary);
  }

  .runs-error-box {
    margin-top: 8px;
    padding: 8px 10px;
    border-radius: 7px;
    background: var(--danger-bg);
    border: 1px solid var(--danger-border);
    color: var(--danger-text);
    font-size: 11.5px;
    line-height: 1.45;
    white-space: pre-wrap;
    word-break: break-word;
  }

  .runs-prompt-details {
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 8px 10px;
    background: var(--subnav-bg);
  }

  .runs-prompt-details .runs-section-label {
    margin-bottom: 0;
    list-style: none;
  }

  .runs-prompt-body {
    margin: 8px 0 0;
    max-height: 140px;
    overflow-y: auto;
    font-size: 11px;
    line-height: 1.45;
    white-space: pre-wrap;
    word-break: break-word;
    color: var(--text-secondary);
  }

  /* Live Output Terminal */
  .runs-log-card {
    background: #141518;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 10px;
    display: flex;
    flex-direction: column;
    min-height: 220px;
    flex: 1;
    overflow: hidden;
  }

  .runs-log-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 8px 12px;
    border-bottom: 1px solid rgba(255, 255, 255, 0.08);
    flex-shrink: 0;
  }

  .runs-log-label {
    font-size: 10px;
    font-weight: 650;
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: #9ca3af;
  }

  .runs-live-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: #4ade80;
    box-shadow: 0 0 0 3px rgba(74, 222, 128, 0.22);
  }

  .runs-log-refresh {
    padding: 1px 6px;
    font-size: 12px;
    border-color: rgba(255, 255, 255, 0.14);
    background: rgba(255, 255, 255, 0.06);
    color: #d1d5db;
    box-shadow: none;
  }

  .runs-log-refresh:hover:not(:disabled) {
    background: rgba(255, 255, 255, 0.12);
    color: #ffffff;
  }

  .runs-log-body {
    margin: 0;
    padding: 10px 12px;
    flex: 1;
    min-height: 180px;
    max-height: 360px;
    overflow-y: auto;
    font-size: 11.5px;
    line-height: 1.5;
    color: #e5e7eb;
    white-space: pre-wrap;
    word-break: break-word;
  }

  /* Inspector Footer Actions */
  .runs-insp-actions {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 8px;
    padding: 12px 18px;
    border-top: 1px solid var(--border);
    background: var(--surface);
    flex-shrink: 0;
  }

  .runs-action-btn {
    padding: 8px 12px;
    font-size: 12.5px;
    font-weight: 600;
  }

  .runs-cancel-btn {
    background: var(--brand);
    color: #ffffff;
    border-color: transparent;
  }

  .runs-cancel-btn:hover:not(:disabled) {
    background: var(--brand);
    filter: brightness(1.06);
    border-color: transparent;
  }

  .runs-cancel-btn:disabled {
    opacity: 0.45;
  }

  @media (max-width: 1020px) {
    .runs-workspace {
      height: auto;
      min-height: calc(100vh - 49px);
      overflow: visible;
    }

    .runs-body {
      grid-template-columns: 1fr;
      overflow: visible;
    }

    .runs-inspector {
      border-left: 0;
      border-top: 1px solid var(--border-strong);
    }

    .runs-log-body {
      max-height: 280px;
    }
  }
</style>
