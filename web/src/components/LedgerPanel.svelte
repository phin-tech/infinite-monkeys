<script lang="ts">
  import { api, formatTime } from "../lib/api";
  import {
    parseMarkdown,
    type BlockNode,
    type InlineNode,
  } from "../lib/markdown";
  import type {
    ApprovalStatus,
    Comment,
    PlanReviewResponse,
    Project,
    ProjectEvent,
    Run,
    SpecComment,
    SpecRevision,
  } from "../lib/types";

  type LedgerFilter =
    | "all"
    | "outputs"
    | "reviews"
    | "revisions"
    | "comments"
    | "activity";

  interface RunOutputEntry {
    kind: "run_output";
    key: string;
    run: Run;
    stepLabel: string;
    isReview: boolean;
    body: string;
    createdAt: number;
  }

  interface AgentCommentEntry {
    kind: "agent_comment";
    key: string;
    comment: Comment;
    createdAt: number;
  }

  interface ReviewEntry {
    kind: "review";
    key: string;
    eventId: number;
    actor: string;
    createdAt: number;
    status: ApprovalStatus;
    note: string;
    specVersion: number | null;
    specChanged: boolean;
    commentsAdded: number;
    commentsResolved: number;
  }

  interface RevisionEntry {
    kind: "revision";
    key: string;
    version: number;
    actor: string;
    createdAt: number;
    lines: number;
    chars: number;
    lineDelta: number | null;
    charDelta: number | null;
    prevVersion: number | null;
    isLatest: boolean;
  }

  interface CommentEntry {
    kind: "comment";
    key: string;
    comment: SpecComment;
    createdAt: number;
  }

  interface ActivityEntry {
    kind: "activity";
    key: string;
    eventId: number;
    eventKind: string;
    actor: string;
    workflowRunId: string | null;
    runId: string | null;
    summary: string;
    createdAt: number;
    tone: "ok" | "info" | "warn" | "muted";
  }

  type LedgerItem =
    | ReviewEntry
    | RunOutputEntry
    | AgentCommentEntry
    | RevisionEntry
    | CommentEntry
    | ActivityEntry;

  let {
    project,
    onViewDiff,
    onOpenSpec,
    onOpenRun,
    onLedgerMetaChange,
  }: {
    project: Project;
    onViewDiff: () => void;
    onOpenSpec?: () => void;
    onOpenRun?: (runId: string) => void;
    onLedgerMetaChange?: (meta: {
      totalEntries: number;
      reviewCount: number;
      revisionCount: number;
      commentCount: number;
      openCommentCount: number;
      specVersion: number;
    }) => void;
  } = $props();

  let filter = $state<LedgerFilter>("all");
  let events = $state<ProjectEvent[]>([]);
  let reviewData = $state<PlanReviewResponse | null>(null);
  let projectRuns = $state<Run[]>([]);
  let projectComments = $state<Comment[]>([]);
  let expandedOutputs = $state<Record<string, boolean>>({});
  let copiedKey = $state<string | null>(null);
  let loading = $state(false);
  let error = $state("");

  function formatStepLabel(stepKey: string | null): string {
    if (!stepKey) return "Run";
    return stepKey
      .split(/[_\-]+/)
      .filter(Boolean)
      .map((w) => w.charAt(0).toUpperCase() + w.slice(1))
      .join(" ");
  }

  function isReviewStep(stepKey: string | null): boolean {
    if (!stepKey) return false;
    return /review|audit|qa|verify/i.test(stepKey);
  }

  function runOutcomeTone(run: Run): "ok" | "warn" | "bad" | "info" | "muted" {
    if (run.outcome === "done" || run.outcome === "approved") return "ok";
    if (run.outcome === "changes_requested") return "warn";
    if (run.outcome === "failed" || run.status === "failed") return "bad";
    if (run.status === "running") return "info";
    return "muted";
  }

  function runOutcomeLabel(run: Run): string {
    if (run.outcome) return run.outcome.replaceAll("_", " ");
    return run.status;
  }

  async function copyOutput(key: string, text: string) {
    try {
      await navigator.clipboard.writeText(text);
      copiedKey = key;
      setTimeout(() => {
        if (copiedKey === key) copiedKey = null;
      }, 1600);
    } catch {
      // Ignore clipboard errors.
    }
  }

  let loadSeq = 0;
  let trackedProjectId = "";
  let trackedSignature = "";

  function reviewBadgeLabel(status: ApprovalStatus): string {
    switch (status) {
      case "approved":
        return "Approved";
      case "changes_requested":
        return "Changes requested";
      case "draft":
        return "Needs review";
    }
  }

  function normalizeApprovalStatus(raw: unknown): ApprovalStatus {
    if (raw === "approved" || raw === "changes_requested" || raw === "draft") {
      return raw;
    }
    return "draft";
  }

  function countLines(text: string): number {
    if (!text) return 0;
    return text.split(/\r?\n/).length;
  }

  function formatSigned(n: number, singular: string, plural: string): string {
    const abs = Math.abs(n);
    const unit = abs === 1 ? singular : plural;
    const prefix = n > 0 ? "+" : "−";
    return `${prefix}${abs.toLocaleString()} ${unit}`;
  }

  function fallbackReviewSummary(entry: ReviewEntry): string {
    const parts: string[] = [];
    if (entry.specChanged && entry.specVersion != null) {
      parts.push(`updated spec to v${entry.specVersion}`);
    } else if (entry.specChanged) {
      parts.push("updated specification");
    }
    if (entry.commentsAdded > 0) {
      parts.push(
        `added ${entry.commentsAdded} inline comment${entry.commentsAdded === 1 ? "" : "s"}`,
      );
    }
    if (entry.commentsResolved > 0) {
      parts.push(
        `resolved ${entry.commentsResolved} comment${entry.commentsResolved === 1 ? "" : "s"}`,
      );
    }
    if (parts.length > 0) {
      const joined = parts.join(" · ");
      return joined.charAt(0).toUpperCase() + joined.slice(1) + ".";
    }
    switch (entry.status) {
      case "approved":
        return "Approved plan without an additional note.";
      case "changes_requested":
        return "Requested changes on plan.";
      case "draft":
        return "Saved draft review state.";
    }
  }

  async function loadLedger(projectId: string) {
    const seq = ++loadSeq;
    loading = true;
    error = "";
    try {
      const encoded = encodeURIComponent(projectId);
      const [loadedEvents, loadedReviews, loadedRuns, loadedComments] =
        await Promise.all([
          api<ProjectEvent[]>("GET", `/projects/${encoded}/events`),
          api<PlanReviewResponse>("GET", `/projects/${encoded}/reviews`),
          api<Run[]>("GET", `/runs?project_id=${encoded}&limit=100`).catch(
            () => [] as Run[],
          ),
          api<Comment[]>("GET", `/projects/${encoded}/comments`).catch(
            () => [] as Comment[],
          ),
        ]);
      if (seq !== loadSeq) return;
      events = Array.isArray(loadedEvents) ? loadedEvents : [];
      reviewData = loadedReviews;
      projectRuns = Array.isArray(loadedRuns) ? loadedRuns : [];
      projectComments = Array.isArray(loadedComments) ? loadedComments : [];
    } catch (err) {
      if (seq !== loadSeq) return;
      error = err instanceof Error ? err.message : String(err);
    } finally {
      if (seq === loadSeq) {
        loading = false;
      }
    }
  }

  $effect(() => {
    const pid = project.id;
    const sig = `${pid}:${project.updated_at}:${project.spec_version ?? 1}:${project.approval_status}:${project.approval_note ?? ""}`;
    if (pid !== trackedProjectId) {
      trackedProjectId = pid;
      trackedSignature = sig;
      events = [];
      reviewData = null;
      projectRuns = [];
      projectComments = [];
      error = "";
      void loadLedger(pid);
      return;
    }
    if (sig !== trackedSignature) {
      trackedSignature = sig;
      void loadLedger(pid);
    }
  });

  let currentSpecVersion = $derived(
    reviewData?.spec_version ?? project.spec_version ?? 1,
  );

  let reviewItems = $derived.by((): ReviewEntry[] => {
    const out: ReviewEntry[] = [];
    for (const ev of events) {
      if (ev.kind !== "plan_reviewed" && ev.kind !== "approval_changed") {
        continue;
      }
      const d =
        ev.detail && typeof ev.detail === "object"
          ? ev.detail
          : ({} as Record<string, unknown>);
      const status = normalizeApprovalStatus(d.approval_status ?? d.status);
      const rawNote =
        typeof d.note === "string"
          ? d.note
          : typeof d.approval_note === "string"
            ? d.approval_note
            : "";
      const specVersion =
        typeof d.spec_version === "number" ? d.spec_version : null;
      const specChanged = d.spec_changed === true;
      const commentsAdded =
        typeof d.comments_added === "number" ? d.comments_added : 0;
      const commentsResolved =
        typeof d.comments_resolved === "number" ? d.comments_resolved : 0;

      out.push({
        kind: "review",
        key: `review-${ev.id}`,
        eventId: ev.id,
        actor: ev.actor,
        createdAt: ev.created_at,
        status,
        note: rawNote.trim(),
        specVersion,
        specChanged,
        commentsAdded,
        commentsResolved,
      });
    }

    if (
      out.length === 0 &&
      (project.approval_status !== "draft" ||
        Boolean(project.approval_note && project.approval_note.trim()))
    ) {
      out.push({
        kind: "review",
        key: `review-fallback-${project.id}`,
        eventId: 0,
        actor: project.approved_by ?? project.created_by,
        createdAt: project.approved_at ?? project.updated_at,
        status: project.approval_status,
        note: project.approval_note?.trim() ?? "",
        specVersion: currentSpecVersion,
        specChanged: false,
        commentsAdded: 0,
        commentsResolved: 0,
      });
    }

    return out;
  });

  let revisionItems = $derived.by((): RevisionEntry[] => {
    const rawRevs: SpecRevision[] =
      reviewData && reviewData.revisions.length > 0
        ? reviewData.revisions
        : reviewData?.spec || project.spec
          ? [
              {
                project_id: project.id,
                version: currentSpecVersion,
                spec: reviewData?.spec ?? project.spec,
                actor: project.created_by,
                created_at: project.created_at,
              },
            ]
          : [];

    if (rawRevs.length === 0) return [];

    const sorted = [...rawRevs].sort((a, b) => a.version - b.version);
    const maxVersion = Math.max(
      currentSpecVersion,
      sorted[sorted.length - 1]?.version ?? 1,
    );

    return sorted.map((rev, idx) => {
      const prev = idx > 0 ? sorted[idx - 1] : null;
      const lines = countLines(rev.spec);
      const chars = rev.spec.length;
      const prevLines = prev ? countLines(prev.spec) : null;
      const prevChars = prev ? prev.spec.length : null;
      return {
        kind: "revision",
        key: `rev-v${rev.version}`,
        version: rev.version,
        actor: rev.actor,
        createdAt: rev.created_at,
        lines,
        chars,
        lineDelta: prevLines !== null ? lines - prevLines : null,
        charDelta: prevChars !== null ? chars - prevChars : null,
        prevVersion: prev ? prev.version : null,
        isLatest: rev.version === maxVersion,
      };
    });
  });

  let commentItems = $derived.by((): CommentEntry[] => {
    const list = reviewData?.comments ?? [];
    return list.map((c) => ({
      kind: "comment",
      key: `comment-${c.id}`,
      comment: c,
      createdAt: c.created_at,
    }));
  });

  let openCommentCount = $derived(
    commentItems.filter((c) => c.comment.status === "open").length,
  );

  let runOutputItems = $derived.by((): RunOutputEntry[] => {
    const out: RunOutputEntry[] = [];
    for (const run of projectRuns) {
      const body = (run.output_comment ?? "").trim();
      const err = (run.error ?? "").trim();
      if (!body && !err) continue;
      out.push({
        kind: "run_output",
        key: `run-output-${run.id}`,
        run,
        stepLabel: formatStepLabel(run.step_key),
        isReview: isReviewStep(run.step_key),
        body,
        createdAt: run.finished_at ?? run.started_at ?? run.created_at,
      });
    }
    return out;
  });

  let runOutputIds = $derived(
    new Set(runOutputItems.map((item) => item.run.id)),
  );

  let runCommentIds = $derived(
    new Set(
      projectRuns
        .map((r) => r.comment_id)
        .filter((id): id is number => id != null),
    ),
  );

  let agentCommentItems = $derived.by((): AgentCommentEntry[] => {
    return projectComments
      .filter((c) => !runCommentIds.has(c.id) && c.body.trim().length > 0)
      .map((c) => ({
        kind: "agent_comment",
        key: `agent-comment-${c.id}`,
        comment: c,
        createdAt: c.created_at,
      }));
  });

  let activityItems = $derived.by((): ActivityEntry[] => {
    const out: ActivityEntry[] = [];
    for (const ev of events) {
      if (
        ev.kind === "plan_reviewed" ||
        ev.kind === "approval_changed"
      ) {
        continue;
      }
      const d =
        ev.detail && typeof ev.detail === "object"
          ? (ev.detail as Record<string, unknown>)
          : {};
      const runId =
        ev.run_id ?? (typeof d.run_id === "string" ? d.run_id : null);
      if (
        (ev.kind === "run_finished" || ev.kind === "run_completed") &&
        runId &&
        runOutputIds.has(runId)
      ) {
        continue;
      }
      const workflowRunId =
        ev.workflow_run_id ??
        (typeof d.workflow_run_id === "string" ? d.workflow_run_id : null);
      const agentName = typeof d.agent_name === "string" ? d.agent_name : null;
      const stepKey = typeof d.step_key === "string" ? d.step_key : null;
      const reason = typeof d.reason === "string" ? d.reason : null;
      const outcome = typeof d.outcome === "string" ? d.outcome : null;
      let summary = ev.kind.replaceAll("_", " ");
      let tone: ActivityEntry["tone"] = "muted";
      if (ev.kind === "plan_created") {
        summary = "Created plan";
        tone = "info";
      } else if (ev.kind === "build_started") {
        const parts = ["Started build"];
        if (workflowRunId) parts.push(workflowRunId);
        if (agentName) parts.push(`→ ${agentName}`);
        summary = parts.join(" ");
        tone = "info";
      } else if (ev.kind === "workflow_started" || ev.kind === "swarm_started") {
        summary = workflowRunId ? `Started ${workflowRunId}` : ev.kind.replaceAll("_", " ");
        tone = "info";
      } else if (ev.kind === "run_finished") {
        const parts = [runId ? `Finished ${runId}` : "Run finished"];
        if (stepKey) parts.push(`(${stepKey})`);
        if (outcome) parts.push(`→ ${outcome}`);
        summary = parts.join(" ");
        tone = outcome === "failed" ? "warn" : "ok";
      } else if (ev.kind === "run_completed") {
        summary = [runId ? `Run ${runId} completed` : "Run completed", reason]
          .filter(Boolean)
          .join(" · ");
        tone = "ok";
      } else if (ev.kind === "run_canceled") {
        summary = [runId ? `Run ${runId} canceled` : "Run canceled", reason]
          .filter(Boolean)
          .join(" · ");
        tone = "warn";
      } else if (ev.kind === "run_reclaimed" || ev.kind === "run_released") {
        summary = runId
          ? `${ev.kind.replaceAll("_", " ")} ${runId}`
          : ev.kind.replaceAll("_", " ");
        tone = "warn";
      } else if (ev.kind === "schedule_triggered" || ev.kind === "webhook_triggered") {
        summary = [ev.kind.replaceAll("_", " "), workflowRunId ?? runId]
          .filter(Boolean)
          .join(" · ");
        tone = "info";
      }
      out.push({
        kind: "activity",
        key: `activity-${ev.id}`,
        eventId: ev.id,
        eventKind: ev.kind,
        actor: ev.actor,
        workflowRunId,
        runId,
        summary,
        createdAt: ev.created_at,
        tone,
      });
    }
    return out;
  });

  function kindRank(kind: LedgerItem["kind"]): number {
    switch (kind) {
      case "review":
        return 5;
      case "run_output":
        return 4;
      case "agent_comment":
        return 3;
      case "activity":
        return 2;
      case "comment":
        return 2;
      case "revision":
        return 1;
    }
  }

  let allItems = $derived.by((): LedgerItem[] => {
    const merged: LedgerItem[] = [
      ...reviewItems,
      ...runOutputItems,
      ...agentCommentItems,
      ...activityItems,
      ...revisionItems,
      ...commentItems,
    ];
    merged.sort((a, b) => {
      if (b.createdAt !== a.createdAt) {
        return b.createdAt - a.createdAt;
      }
      const rankDiff = kindRank(b.kind) - kindRank(a.kind);
      if (rankDiff !== 0) return rankDiff;
      if (a.kind === "review" && b.kind === "review") {
        return b.eventId - a.eventId;
      }
      if (a.kind === "revision" && b.kind === "revision") {
        return b.version - a.version;
      }
      if (a.kind === "comment" && b.kind === "comment") {
        const la = a.comment.line_start ?? Number.MAX_SAFE_INTEGER;
        const lb = b.comment.line_start ?? Number.MAX_SAFE_INTEGER;
        if (la !== lb) return la - lb;
        return a.comment.id.localeCompare(b.comment.id);
      }
      return 0;
    });
    return merged;
  });

  let visibleItems = $derived.by((): LedgerItem[] => {
    switch (filter) {
      case "all":
        return allItems;
      case "outputs":
        return allItems.filter(
          (i) => i.kind === "run_output" || i.kind === "agent_comment",
        );
      case "reviews":
        return allItems.filter(
          (i) =>
            i.kind === "review" ||
            (i.kind === "run_output" && i.isReview),
        );
      case "revisions":
        return allItems.filter((i) => i.kind === "revision");
      case "comments":
        return allItems.filter(
          (i) => i.kind === "comment" || i.kind === "agent_comment",
        );
      case "activity":
        return allItems.filter((i) => i.kind === "activity");
    }
  });

  $effect(() => {
    onLedgerMetaChange?.({
      totalEntries: allItems.length,
      reviewCount: reviewItems.length,
      revisionCount: revisionItems.length,
      commentCount: commentItems.length,
      openCommentCount,
      specVersion: currentSpecVersion,
    });
  });
</script>

{#snippet renderInlines(nodes: InlineNode[])}
  {#each nodes as node, idx (idx)}
    {#if node.type === "text"}
      {node.text}
    {:else if node.type === "code"}
      <code class="md-inline-code">{node.text}</code>
    {:else if node.type === "bold"}
      <strong>{@render renderInlines(node.children)}</strong>
    {:else if node.type === "italic"}
      <em>{@render renderInlines(node.children)}</em>
    {:else if node.type === "link"}
      <a
        class="md-link"
        href={node.href}
        target={node.href.startsWith("#") ? undefined : "_blank"}
        rel={node.href.startsWith("#") ? undefined : "noopener noreferrer"}
      >
        {@render renderInlines(node.text)}
      </a>
    {/if}
  {/each}
{/snippet}

{#snippet renderMarkdownBody(source: string)}
  <div class="md-flow">
    {#each parseMarkdown(source) as block (block.id)}
      {@render renderBlock(block)}
    {/each}
  </div>
{/snippet}

{#snippet renderBlock(block: BlockNode)}
  {#if block.type === "heading"}
    {#if block.level === 1}
      <h1 class="md-h1">{@render renderInlines(block.children)}</h1>
    {:else if block.level === 2}
      <h2 class="md-h2">{@render renderInlines(block.children)}</h2>
    {:else if block.level === 3}
      <h3 class="md-h3">{@render renderInlines(block.children)}</h3>
    {:else}
      <h4 class="md-h4">{@render renderInlines(block.children)}</h4>
    {/if}
  {:else if block.type === "paragraph"}
    <p class="md-p">{@render renderInlines(block.children)}</p>
  {:else if block.type === "code"}
    <pre class="md-pre"><code>{#if block.lang}<span class="md-code-lang">{block.lang}</span>{/if}{block.code}</code></pre>
  {:else if block.type === "blockquote"}
    <blockquote class="md-quote">{@render renderInlines(block.children)}</blockquote>
  {:else if block.type === "hr"}
    <hr class="md-hr" />
  {:else if block.type === "list"}
    {#if block.ordered}
      <ol class="md-list">
        {#each block.items as item, idx (idx)}
          <li class="md-li">
            {#if item.checked !== null}
              <input
                type="checkbox"
                checked={item.checked}
                disabled
                aria-label="Checklist item"
              />
            {/if}
            <span>{@render renderInlines(item.children)}</span>
          </li>
        {/each}
      </ol>
    {:else}
      <ul class="md-list">
        {#each block.items as item, idx (idx)}
          <li class={["md-li", item.checked !== null && "md-task-item"]}>
            {#if item.checked !== null}
              <input
                type="checkbox"
                checked={item.checked}
                disabled
                aria-label="Checklist item"
              />
            {/if}
            <span>{@render renderInlines(item.children)}</span>
          </li>
        {/each}
      </ul>
    {/if}
  {/if}
{/snippet}

<div class="ledger-shell">
  <div class="ledger-toolbar panel between">
    <div class="ledger-pills" role="group" aria-label="Filter ledger entries">
      <button
        type="button"
        class={["ledger-pill", filter === "all" && "active"]}
        onclick={() => (filter = "all")}
      >
        <span>All</span>
        <span class="ledger-pill-count mono">{allItems.length}</span>
      </button>
      <button
        type="button"
        class={["ledger-pill", filter === "outputs" && "active"]}
        onclick={() => (filter = "outputs")}
      >
        <span>Outputs</span>
        <span class="ledger-pill-count mono">
          {runOutputItems.length + agentCommentItems.length}
        </span>
      </button>
      <button
        type="button"
        class={["ledger-pill", filter === "reviews" && "active"]}
        onclick={() => (filter = "reviews")}
      >
        <span>Reviews</span>
        <span class="ledger-pill-count mono">
          {reviewItems.length + runOutputItems.filter((r) => r.isReview).length}
        </span>
      </button>
      <button
        type="button"
        class={["ledger-pill", filter === "revisions" && "active"]}
        onclick={() => (filter = "revisions")}
      >
        <span>Revisions</span>
        <span class="ledger-pill-count mono">{revisionItems.length}</span>
      </button>
      <button
        type="button"
        class={["ledger-pill", filter === "comments" && "active"]}
        onclick={() => (filter = "comments")}
      >
        <span>Comments</span>
        <span class="ledger-pill-count mono">{commentItems.length}</span>
      </button>
      <button
        type="button"
        class={["ledger-pill", filter === "activity" && "active"]}
        onclick={() => (filter = "activity")}
      >
        <span>Runs &amp; Events</span>
        <span class="ledger-pill-count mono">{activityItems.length}</span>
      </button>
    </div>

    <div class="ledger-toolbar-meta row">
      {#if openCommentCount > 0}
        <span class="pill warn num">
          {openCommentCount} open comment{openCommentCount === 1 ? "" : "s"}
        </span>
      {/if}
      <button
        type="button"
        class="ghost small"
        disabled={loading}
        onclick={() => void loadLedger(project.id)}
      >
        {loading ? "Refreshing…" : "Refresh"}
      </button>
    </div>
  </div>

  {#if error}
    <div class="error" role="alert" style="margin: 0;">{error}</div>
  {/if}

  {#if loading && allItems.length === 0}
    <div class="panel">
      <p class="meta" style="margin: 0;">Loading review &amp; activity ledger…</p>
    </div>
  {:else if visibleItems.length === 0}
    <div class="ledger-empty panel">
      <p class="ledger-empty-title">
        {#if filter === "all"}
          No review decisions, revisions, or inline comments yet
        {:else if filter === "reviews"}
          No review decisions recorded yet
        {:else if filter === "revisions"}
          No spec revisions recorded yet
        {:else if filter === "activity"}
          No claims or run activity recorded yet.
        {:else}
          No inline spec comments yet
        {/if}
      </p>
      <p class="meta" style="margin: 0 0 12px;">
        {#if filter !== "all" && allItems.length > 0}
          Switch back to All to inspect the {allItems.length} recorded ledger entr{allItems.length === 1 ? "y" : "ies"}.
        {:else}
          Submit a review, edit the specification, or leave inline comments on the Spec tab to populate this ledger.
        {/if}
      </p>
      <div class="row" style="justify-content: center; gap: 8px;">
        {#if filter !== "all" && allItems.length > 0}
          <button type="button" class="small" onclick={() => (filter = "all")}>
            Show all ({allItems.length})
          </button>
        {:else if onOpenSpec}
          <button type="button" class="primary small" onclick={onOpenSpec}>
            Open Spec
          </button>
        {/if}
      </div>
    </div>
  {:else}
    <div class="ledger-timeline" role="feed" aria-label="Review and activity ledger">
      {#each visibleItems as item (item.key)}
        {#if item.kind === "run_output"}
          {@const isLong = item.body.length > 900 || countLines(item.body) > 18}
          {@const isExpanded =
            !isLong || (expandedOutputs[item.key] ?? item.isReview)}
          <article class="ledger-row">
            <div
              class={["ledger-marker", `output-${runOutcomeTone(item.run)}`]}
              aria-hidden="true"
            >
              <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
                <polyline points="4 17 10 11 4 5" />
                <line x1="12" y1="19" x2="20" y2="19" />
              </svg>
            </div>

            <div class={["ledger-card", "panel", "card-run-output", item.isReview && "card-code-review"]}>
              <div class="ledger-head">
                <div class="ledger-head-left">
                  <span class="pill {runOutcomeTone(item.run)}">
                    {item.stepLabel} · {runOutcomeLabel(item.run)}
                  </span>
                  <span class="ledger-actor">{item.run.agent_name}</span>
                  {#if item.run.model}
                    <span class="pill mono">{item.run.model}</span>
                  {/if}
                  <span class="pill mono">{item.run.id}</span>
                  {#if item.run.cost_usd > 0}
                    <span class="meta mono num">
                      ${item.run.cost_usd.toFixed(3)}
                    </span>
                  {/if}
                </div>
                <div class="ledger-head-right">
                  {#if item.body}
                    <button
                      type="button"
                      class="ghost small"
                      onclick={() => void copyOutput(item.key, item.body)}
                    >
                      {copiedKey === item.key ? "Copied" : "Copy"}
                    </button>
                  {/if}
                  {#if onOpenRun}
                    <button
                      type="button"
                      class="ghost small"
                      onclick={() => onOpenRun(item.run.id)}
                    >
                      Open run
                    </button>
                  {/if}
                  <time class="ledger-time mono">{formatTime(item.createdAt)}</time>
                </div>
              </div>

              {#if item.run.error}
                <div class="error" role="alert" style="margin: 8px 0 0;">
                  {item.run.error}
                </div>
              {/if}

              {#if item.body}
                <div class={["ledger-note-body", "ledger-output-body", !isExpanded && "collapsed"]}>
                  {@render renderMarkdownBody(item.body)}
                </div>
                {#if isLong}
                  <div class="ledger-output-toggle">
                    <button
                      type="button"
                      class="ghost small"
                      onclick={() => {
                        expandedOutputs = {
                          ...expandedOutputs,
                          [item.key]: !isExpanded,
                        };
                      }}
                    >
                      {isExpanded
                        ? "Collapse output"
                        : `Read full output (${countLines(item.body)} lines)`}
                    </button>
                  </div>
                {/if}
              {/if}
            </div>
          </article>
        {:else if item.kind === "agent_comment"}
          <article class="ledger-row">
            <div class="ledger-marker comment-open" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
                <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
              </svg>
            </div>

            <div class="ledger-card panel card-run-output">
              <div class="ledger-head">
                <div class="ledger-head-left">
                  <span class="pill info">Agent note</span>
                  <span class="ledger-actor">{item.comment.agent}</span>
                  {#if item.comment.run_id}
                    <span class="pill mono">{item.comment.run_id}</span>
                  {/if}
                </div>
                <div class="ledger-head-right">
                  {#if onOpenRun && item.comment.run_id}
                    <button
                      type="button"
                      class="ghost small"
                      onclick={() => onOpenRun(item.comment.run_id!)}
                    >
                      Open run
                    </button>
                  {/if}
                  <time class="ledger-time mono">{formatTime(item.createdAt)}</time>
                </div>
              </div>
              <div class="ledger-note-body">
                {@render renderMarkdownBody(item.comment.body)}
              </div>
            </div>
          </article>
        {:else if item.kind === "activity"}
          <article class="ledger-row ledger-row-flat">
            <div class="ledger-marker" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
                <circle cx="12" cy="12" r="4" />
              </svg>
            </div>
            <div class="ledger-flat-body">
              <div class="ledger-head">
                <div class="ledger-head-left">
                  <span class="pill {item.tone}">{item.eventKind.replaceAll("_", " ")}</span>
                  <span class="ledger-actor">{item.actor}</span>
                  {#if item.workflowRunId}
                    <span class="pill mono">{item.workflowRunId}</span>
                  {:else if item.runId}
                    <span class="pill mono">{item.runId}</span>
                  {/if}
                  <span class="ledger-flat-summary">{item.summary}</span>
                </div>
                <time class="ledger-time mono">{formatTime(item.createdAt)}</time>
              </div>
            </div>
          </article>
        {:else if item.kind === "review"}
          <article class="ledger-row">
            <div
              class={["ledger-marker", `review-${item.status}`]}
              aria-hidden="true"
            >
              {#if item.status === "approved"}
                <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round">
                  <polyline points="20 6 9 17 4 12" />
                </svg>
              {:else if item.status === "changes_requested"}
                <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
                  <circle cx="12" cy="12" r="9" />
                  <line x1="12" y1="8" x2="12" y2="12.5" />
                  <line x1="12" y1="16" x2="12.01" y2="16" />
                </svg>
              {:else}
                <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M12 20h9" />
                  <path d="M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4Z" />
                </svg>
              {/if}
            </div>

            <div
              class={["ledger-card", "panel", `card-review-${item.status}`]}
            >
              <div class="ledger-head">
                <div class="ledger-head-left">
                  <span class="pill {item.status}">
                    {reviewBadgeLabel(item.status)}
                  </span>
                  <span class="ledger-actor">{item.actor}</span>
                  {#if item.specVersion != null}
                    <span class="pill mono">v{item.specVersion}</span>
                  {/if}
                  {#if item.specChanged}
                    <span class="pill info">spec updated</span>
                  {/if}
                  {#if item.commentsAdded > 0}
                    <span class="pill num">
                      +{item.commentsAdded} comment{item.commentsAdded === 1 ? "" : "s"}
                    </span>
                  {/if}
                  {#if item.commentsResolved > 0}
                    <span class="pill ok num">
                      {item.commentsResolved} resolved
                    </span>
                  {/if}
                </div>
                <div class="ledger-head-right">
                  <time class="ledger-time mono">{formatTime(item.createdAt)}</time>
                </div>
              </div>

              {#if item.note}
                <div class="ledger-note-body">
                  {@render renderMarkdownBody(item.note)}
                </div>
              {:else}
                <p class="ledger-muted-summary">{fallbackReviewSummary(item)}</p>
              {/if}
            </div>
          </article>
        {:else if item.kind === "revision"}
          <article class="ledger-row ledger-row-flat">
            <div class="ledger-marker revision" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
                <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" />
                <polyline points="14 2 14 8 20 8" />
              </svg>
            </div>

            <div class="ledger-flat-body">
              <div class="ledger-revision-body">
                <div class="ledger-head-left">
                  <span class="pill info mono">v{item.version}</span>
                  <span class="ledger-actor">{item.actor}</span>
                  <span class="meta">saved spec revision</span>
                  {#if item.isLatest}
                    <span class="pill">latest</span>
                  {/if}
                </div>

                <div class="ledger-revision-stats">
                  <span class="meta mono num">
                    {item.lines.toLocaleString()} {item.lines === 1 ? "line" : "lines"} · {item.chars.toLocaleString()} {item.chars === 1 ? "char" : "chars"}
                  </span>
                  {#if item.prevVersion !== null && (item.lineDelta || item.charDelta)}
                    <span
                      class={[
                        "pill",
                        "mono",
                        "num",
                        (item.charDelta ?? 0) > 0 && "ok",
                        (item.charDelta ?? 0) < 0 && "bad",
                      ]}
                      title="Delta vs v{item.prevVersion}"
                    >
                      {#if item.lineDelta && item.lineDelta !== 0}
                        {formatSigned(item.lineDelta, "line", "lines")}
                      {:else if item.charDelta}
                        {formatSigned(item.charDelta, "char", "chars")}
                      {/if}
                    </span>
                  {/if}
                  <time class="ledger-time mono">{formatTime(item.createdAt)}</time>
                  <button
                    type="button"
                    class="ghost small"
                    onclick={onViewDiff}
                  >
                    View diff
                  </button>
                </div>
              </div>
            </div>
          </article>
        {:else}
          <article class="ledger-row">
            <div
              class={[
                "ledger-marker",
                item.comment.status === "open"
                  ? "comment-open"
                  : "comment-resolved",
              ]}
              aria-hidden="true"
            >
              <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
                <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
              </svg>
            </div>

            <div
              class={[
                "ledger-card",
                "panel",
                "card-comment",
                item.comment.status === "resolved" && "card-comment-resolved",
              ]}
            >
              <div class="ledger-head">
                <div class="ledger-head-left">
                  <span class="pill {item.comment.status === 'open' ? 'warn' : 'ok'}">
                    {item.comment.status === "open" ? "Open" : "Resolved"}
                  </span>
                  <span class="ledger-actor">{item.comment.author}</span>
                  <span class="pill mono">v{item.comment.spec_version}</span>
                  {#if item.comment.line_start != null}
                    <span class="pill info mono">L{item.comment.line_start}</span>
                  {/if}
                  {#if item.comment.heading}
                    <span class="meta">§ {item.comment.heading}</span>
                  {/if}
                </div>
                <div class="ledger-head-right">
                  <time class="ledger-time mono">{formatTime(item.comment.created_at)}</time>
                </div>
              </div>

              {#if item.comment.quote}
                <blockquote class="ledger-quote">
                  {item.comment.quote}
                </blockquote>
              {/if}

              <div class="ledger-note-body">
                {@render renderMarkdownBody(item.comment.body)}
              </div>

              {#if item.comment.resolution_note || item.comment.status === "resolved"}
                <div class="ledger-resolution">
                  <div class="ledger-resolution-head">
                    <strong>
                      Resolved{#if item.comment.resolved_by} by {item.comment.resolved_by}{/if}
                    </strong>
                    {#if item.comment.resolved_at}
                      <span class="meta mono">{formatTime(item.comment.resolved_at)}</span>
                    {/if}
                  </div>
                  {#if item.comment.resolution_note}
                    <div class="ledger-note-body">
                      {@render renderMarkdownBody(item.comment.resolution_note)}
                    </div>
                  {/if}
                </div>
              {/if}
            </div>
          </article>
        {/if}
      {/each}
    </div>
  {/if}
</div>

<style>
  .ledger-shell {
    display: flex;
    flex-direction: column;
    gap: 14px;
    max-width: 980px;
  }

  .ledger-toolbar {
    padding: 10px 14px;
    gap: 10px;
  }

  .ledger-pills {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }

  .ledger-pill {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    border: 1px solid var(--border);
    background: var(--surface);
    color: var(--text-secondary);
    border-radius: 999px;
    padding: 4px 11px;
    font-size: 12.5px;
    font-weight: 500;
    cursor: pointer;
    box-shadow: var(--shadow-xs);
  }
  .ledger-pill:hover:not(:disabled) {
    color: var(--text);
    border-color: var(--border-strong);
    background: var(--surface-hover);
  }
  .ledger-pill.active {
    background: var(--accent);
    color: var(--accent-fg);
    border-color: transparent;
    font-weight: 600;
  }

  .ledger-pill-count {
    font-size: 11px;
    padding: 0.5px 6px;
    border-radius: 999px;
    background: var(--tab-badge-bg);
    color: inherit;
    opacity: 0.88;
  }
  .ledger-pill.active .ledger-pill-count {
    background: rgba(127, 127, 127, 0.26);
    opacity: 1;
  }

  .ledger-toolbar-meta {
    gap: 8px;
  }

  .ledger-empty {
    padding: 32px 20px;
    text-align: center;
    border: 1px dashed var(--border-strong);
    background: var(--surface-muted);
  }
  .ledger-empty-title {
    margin: 0 0 6px;
    font-size: 14px;
    font-weight: 600;
    color: var(--text);
  }

  .ledger-timeline {
    position: relative;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .ledger-timeline::before {
    content: "";
    position: absolute;
    top: 14px;
    bottom: 14px;
    left: 14px;
    width: 1.5px;
    background: var(--border-strong);
    pointer-events: none;
  }

  .ledger-row {
    position: relative;
    display: grid;
    grid-template-columns: 30px minmax(0, 1fr);
    gap: 12px;
    align-items: start;
  }

  .ledger-marker {
    position: relative;
    z-index: 1;
    width: 30px;
    height: 30px;
    margin-top: 4px;
    border-radius: 999px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    background: var(--surface);
    border: 1.5px solid var(--border-strong);
    color: var(--text-secondary);
    box-shadow: var(--shadow-xs);
  }
  .ledger-marker.review-approved,
  .ledger-marker.comment-resolved {
    background: var(--ok-bg);
    border-color: var(--ok-border);
    color: var(--ok-text);
  }
  .ledger-marker.review-changes_requested,
  .ledger-marker.comment-open {
    background: var(--warn-bg);
    border-color: var(--warn-border);
    color: var(--warn-text);
  }
  .ledger-marker.review-draft {
    background: var(--purple-bg);
    border-color: var(--purple-border);
    color: var(--purple-text);
  }
  .ledger-marker.revision {
    background: var(--info-bg);
    border-color: var(--info-border);
    color: var(--info-text);
  }

  .ledger-row-flat .ledger-marker {
    margin-top: 2px;
  }
  .ledger-flat-body {
    min-width: 0;
    padding: 5px 2px 11px;
    border-bottom: 1px solid var(--border);
  }
  .ledger-row-flat:last-child .ledger-flat-body {
    border-bottom: 0;
    padding-bottom: 4px;
  }
  .ledger-flat-summary {
    font-size: 12.5px;
    color: var(--text-secondary);
  }

  .ledger-card {
    padding: 13px 16px;
    min-width: 0;
  }
  .ledger-card.card-review-approved {
    border-left: 3.5px solid var(--ok-text);
  }
  .ledger-card.card-review-changes_requested {
    border-left: 3.5px solid var(--warn-text);
  }
  .ledger-card.card-review-draft {
    border-left: 3.5px solid var(--purple-text);
  }
  .ledger-card.card-comment {
    border-left: 3px solid var(--warn-border);
  }
  .ledger-card.card-comment.card-comment-resolved {
    border-left-color: var(--ok-border);
  }

  .ledger-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px 12px;
    flex-wrap: wrap;
  }
  .ledger-head-left {
    display: flex;
    align-items: center;
    gap: 7px;
    flex-wrap: wrap;
    min-width: 0;
  }
  .ledger-head-right {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
  }

  .ledger-actor {
    font-size: 13px;
    font-weight: 650;
    color: var(--text);
  }
  .ledger-time {
    font-size: 11.5px;
    color: var(--text-muted);
  }

  .ledger-note-body {
    margin-top: 9px;
    color: var(--text);
    font-size: 13.5px;
    line-height: 1.56;
    word-break: break-word;
  }

  .ledger-muted-summary {
    margin: 7px 0 0;
    font-size: 12.5px;
    color: var(--text-muted);
  }

  .ledger-revision-body {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px 14px;
    flex-wrap: wrap;
  }
  .ledger-revision-stats {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }

  .ledger-quote {
    margin: 9px 0 0;
    padding: 6px 10px;
    border-left: 2.5px solid var(--border-strong);
    background: var(--surface-muted);
    border-radius: 0 6px 6px 0;
    font-size: 12px;
    line-height: 1.45;
    color: var(--text-secondary);
    word-break: break-word;
  }

  .ledger-resolution {
    margin-top: 10px;
    padding: 9px 12px;
    border-radius: 7px;
    background: var(--ok-bg);
    border: 1px solid var(--ok-border);
  }
  .ledger-resolution-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
    font-size: 12px;
    color: var(--ok-text);
  }
  .ledger-resolution .ledger-note-body {
    margin-top: 5px;
    font-size: 12.5px;
  }

  .md-flow {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .md-h1 {
    font-size: 16.5px;
    font-weight: 700;
    margin: 2px 0 0;
    color: var(--text);
  }
  .md-h2 {
    font-size: 15px;
    font-weight: 700;
    margin: 2px 0 0;
    text-transform: none;
    letter-spacing: -0.01em;
    color: var(--text);
  }
  .md-h3 {
    font-size: 14px;
    font-weight: 650;
    margin: 2px 0 0;
    color: var(--text);
  }
  .md-h4 {
    font-size: 13.5px;
    font-weight: 600;
    margin: 2px 0 0;
    color: var(--text);
  }
  .md-p {
    margin: 0;
    line-height: 1.56;
    text-wrap: pretty;
  }
  .md-list {
    margin: 2px 0;
    padding-left: 20px;
  }
  .md-li {
    margin: 2px 0;
    line-height: 1.5;
  }
  .md-task-item {
    list-style: none;
    margin-left: -18px;
    display: flex;
    align-items: flex-start;
    gap: 6px;
  }
  .md-inline-code {
    font-family: var(--font-mono);
    font-size: 0.9em;
    background: var(--surface-muted);
    padding: 1px 4.5px;
    border-radius: 4px;
    border: 1px solid var(--border);
  }
  .md-pre {
    margin: 2px 0;
    padding: 9px 11px;
    border-radius: 7px;
    background: var(--surface-muted);
    border: 1px solid var(--border);
    overflow-x: auto;
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.48;
    position: relative;
  }
  .md-code-lang {
    position: absolute;
    top: 4px;
    right: 8px;
    font-size: 10px;
    color: var(--text-muted);
    text-transform: uppercase;
  }
  .md-quote {
    margin: 2px 0;
    padding: 4px 11px;
    border-left: 2.5px solid var(--border-strong);
    color: var(--text-secondary);
  }
  .md-hr {
    border: none;
    border-top: 1px solid var(--border-strong);
    margin: 4px 0;
  }
  .md-link {
    color: var(--info-text);
    text-decoration: underline;
  }

  .card-run-output {
    border-left: 3px solid var(--border-strong);
  }
  .card-code-review {
    border-left: 3px solid var(--accent);
  }
  .ledger-marker.output-ok {
    color: var(--ok-text);
    border-color: var(--ok-border);
    background: var(--ok-bg);
  }
  .ledger-marker.output-warn {
    color: var(--warn-text);
    border-color: var(--warn-border);
    background: var(--warn-bg);
  }
  .ledger-marker.output-bad {
    color: var(--bad-text);
    border-color: var(--bad-border);
    background: var(--bad-bg);
  }
  .ledger-marker.output-info {
    color: var(--info-text);
    border-color: var(--info-border);
    background: var(--info-bg);
  }
  .ledger-output-body {
    max-width: 74ch;
    line-height: 1.6;
  }
  .ledger-output-body.collapsed {
    max-height: 220px;
    overflow: hidden;
    position: relative;
    mask-image: linear-gradient(to bottom, #000 65%, transparent 100%);
    -webkit-mask-image: linear-gradient(to bottom, #000 65%, transparent 100%);
  }
  .ledger-output-toggle {
    margin-top: 8px;
    display: flex;
    justify-content: flex-start;
  }

  @media (max-width: 640px) {
    .ledger-timeline::before {
      display: none;
    }
    .ledger-row {
      grid-template-columns: 1fr;
    }
    .ledger-marker {
      display: none;
    }
  }
</style>
