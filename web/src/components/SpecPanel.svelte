<script lang="ts">
  import { ApiError, api, formatTime, isTauri } from "../lib/api";
  import { parseMarkdown, type BlockNode, type InlineNode } from "../lib/markdown";
  import { toast, toastError } from "../lib/toasts.svelte";
  import AcpChatDrawer, { type QueuedCommentRef } from "./AcpChatDrawer.svelte";
  import type {
    AgentProfile,
    ApprovalStatus,
    PlanReviewResponse,
    PluginInfo,
    Project,
    SpecComment,
    SpecRevision,
    SubmitReviewCommentInput,
  } from "../lib/types";

  type SpecMode = "read" | "edit" | "diff";
  type CommentFilter = "open" | "resolved" | "all";

  let {
    project,
    mode = $bindable("read"),
    onProjectUpdated,
    onOpenCommentCountChange,
    onSpecMetaChange,
  }: {
    project: Project;
    mode?: SpecMode;
    onProjectUpdated: () => Promise<void>;
    onOpenCommentCountChange?: (count: number) => void;
    onSpecMetaChange?: (meta: {
      specVersion: number;
      revisionCount: number;
      openCommentCount: number;
    }) => void;
  } = $props();

  let commentFilter = $state<CommentFilter>("open");

  // Remote review state fetched from GET /projects/:id/reviews
  let serverSpec = $state(project.spec);
  let serverVersion = $state(project.spec_version ?? 1);
  let revisions = $state<SpecRevision[]>([]);
  let comments = $state<SpecComment[]>([]);
  let diffAfterVersion = $state<number | null>(null);
  let specDiff = $state("");
  let loadingReviews = $state(false);
  let loadingDiff = $state(false);
  let diffFetchedKey = $state<string | null>(null);

  // Dirty-aware editor state — poll updates MUST NEVER overwrite unsaved typing.
  let trackedProjectId = $state(project.id);
  let baseSpecVersion = $state(project.spec_version ?? 1);
  let draftSpec = $state(project.spec);
  let isDirty = $derived(draftSpec !== serverSpec);
  let remoteChanged = $derived(
    (project.spec_version ?? serverVersion) !== baseSpecVersion ||
      serverVersion !== baseSpecVersion,
  );

  // Click-to-comment inline popover + pending draft tray
  let activeCommentBlock = $state<BlockNode | null>(null);
  let draftCommentBody = $state("");
  let pendingComments = $state<SubmitReviewCommentInput[]>([]);
  let highlightedBlockLine = $state<number | null>(null);

  // Review agent selector / input
  let plugins = $state<PluginInfo[]>([]);
  let agentProfiles = $state<AgentProfile[]>([]);
  let reviewAgentInput = $state(project.review_agent ?? "");
  let savingReviewAgent = $state(false);

  // Review submission bar
  let reviewNote = $state("");
  let submitting = $state(false);
  let conflictMessage = $state("");
  let resolvingCommentId = $state<string | null>(null);
  let chatOpen = $state(isTauri());
  let queuedChatComments = $state<QueuedCommentRef[]>([]);

  function sendCommentToChat(comment: QueuedCommentRef) {
    const key = comment.id ?? `${comment.line_start ?? ""}:${comment.body}`;
    if (
      !queuedChatComments.some(
        (existing) =>
          (existing.id ?? `${existing.line_start ?? ""}:${existing.body}`) === key,
      )
    ) {
      queuedChatComments = [...queuedChatComments, comment];
    }
    chatOpen = true;
  }

  let reviewLoadSeq = 0;
  let highlightTimer: ReturnType<typeof setTimeout> | null = null;

  $effect(() => {
    return () => {
      if (highlightTimer) clearTimeout(highlightTimer);
    };
  });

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

  let openCommentCount = $derived(
    comments.filter((c) => c.status === "open").length,
  );

  $effect(() => {
    onOpenCommentCountChange?.(openCommentCount);
    onSpecMetaChange?.({
      specVersion: serverVersion,
      revisionCount: revisions.length,
      openCommentCount,
    });
  });

  let filteredComments = $derived.by(() => {
    if (commentFilter === "all") return comments;
    return comments.filter((c) => c.status === commentFilter);
  });

  let parsedBlocks = $derived(parseMarkdown(isDirty ? draftSpec : serverSpec));

  let lineCount = $derived.by(() => {
    const src = isDirty ? draftSpec : serverSpec;
    return src ? src.split(/\r?\n/).length : 0;
  });

  let diffLines = $derived(specDiff ? specDiff.split(/\r?\n/) : []);

  let diffStats = $derived.by(() => {
    let added = 0;
    let removed = 0;
    for (const line of diffLines) {
      if (line.startsWith("+") && !line.startsWith("+++")) added++;
      else if (line.startsWith("-") && !line.startsWith("---")) removed++;
    }
    return { added, removed };
  });

  let availableAfterVersions = $derived.by(() => {
    return [...revisions]
      .filter((r) => r.version < serverVersion)
      .sort((a, b) => b.version - a.version);
  });

  function commentsForBlock(block: BlockNode): SpecComment[] {
    return comments.filter((c) => {
      if (c.status !== "open" && commentFilter === "open") return false;
      if (c.status !== "resolved" && commentFilter === "resolved") return false;
      if (c.line_start != null && c.line_start === block.lineStart) return true;
      if (
        c.heading &&
        block.type === "heading" &&
        c.heading === block.heading &&
        c.line_start == null
      ) {
        return true;
      }
      return false;
    });
  }

  function findNearestBlockLine(targetLine: number): number {
    let best = parsedBlocks[0]?.lineStart ?? targetLine;
    for (const b of parsedBlocks) {
      if (b.lineStart <= targetLine) {
        best = b.lineStart;
      } else {
        break;
      }
    }
    return best;
  }

  function jumpToLine(line: number) {
    if (mode !== "read") {
      mode = "read";
    }
    const anchorLine = findNearestBlockLine(line);
    highlightedBlockLine = anchorLine;
    if (highlightTimer) clearTimeout(highlightTimer);
    highlightTimer = setTimeout(() => {
      highlightedBlockLine = null;
    }, 2200);
    requestAnimationFrame(() => {
      document
        .getElementById(`spec-block-L${anchorLine}`)
        ?.scrollIntoView({ behavior: "smooth", block: "center" });
    });
  }

  function profileOptionSummary(profile: AgentProfile): string {
    const parts = [profile.label, profile.agent];
    if (profile.model) parts.push(profile.model);
    if (profile.permission_mode === "yolo") {
      parts.push("live dangerously");
    } else if (profile.permission_mode === "auto_edit") {
      parts.push("auto-edit");
    } else {
      parts.push("ask");
    }
    if (profile.sandbox === "off") parts.push("sandbox off");
    return parts.join(" · ");
  }

  async function loadPlugins() {
    const [pluginsRes, profilesRes] = await Promise.allSettled([
      api<PluginInfo[]>("GET", "/plugins"),
      api<AgentProfile[]>("GET", "/agent-profiles"),
    ]);
    plugins =
      pluginsRes.status === "fulfilled" && Array.isArray(pluginsRes.value)
        ? pluginsRes.value
        : [];
    agentProfiles =
      profilesRes.status === "fulfilled" && Array.isArray(profilesRes.value)
        ? profilesRes.value
        : [];
  }

  async function loadReviews(projectId: string, afterVersion?: number | null) {
    const seq = ++reviewLoadSeq;
    const isDiffOnly = afterVersion !== undefined && afterVersion !== null;
    if (isDiffOnly) {
      loadingDiff = true;
    } else {
      loadingReviews = true;
    }
    try {
      const query =
        afterVersion !== undefined && afterVersion !== null
          ? `?after_version=${encodeURIComponent(String(afterVersion))}`
          : "";
      const res = await api<PlanReviewResponse>(
        "GET",
        `/projects/${encodeURIComponent(projectId)}/reviews${query}`,
      );
      if (seq !== reviewLoadSeq) return;
      serverSpec = res.spec;
      serverVersion = res.spec_version;
      revisions = res.revisions ?? [];
      comments = res.comments ?? [];
      specDiff = res.spec_diff ?? "";
      diffAfterVersion = res.after_version;
      diffFetchedKey = `${projectId}:${res.spec_version}:${res.after_version ?? "base"}`;

      if (!isDirty) {
        draftSpec = res.spec;
        baseSpecVersion = res.spec_version;
      }
    } catch (err) {
      if (seq !== reviewLoadSeq) return;
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      if (seq === reviewLoadSeq) {
        loadingReviews = false;
        loadingDiff = false;
      }
    }
  }

  // Sync when switching projects or when remote updates arrive without local dirty edits.
  $effect(() => {
    const pid = project.id;
    const remoteSpec = project.spec;
    const remoteVer = project.spec_version ?? 1;
    const remoteAgent = project.review_agent ?? "";

    if (pid !== trackedProjectId) {
      trackedProjectId = pid;
      serverSpec = remoteSpec;
      serverVersion = remoteVer;
      baseSpecVersion = remoteVer;
      draftSpec = remoteSpec;
      reviewAgentInput = remoteAgent;
      pendingComments = [];
      activeCommentBlock = null;
      draftCommentBody = "";
      reviewNote = "";
      conflictMessage = "";
      specDiff = "";
      diffAfterVersion = null;
      diffFetchedKey = null;
      highlightedBlockLine = null;
      void loadReviews(pid);
      void loadPlugins();
      return;
    }

    // Same project: only absorb polled spec updates when the user has NO unsaved edits.
    if (!isDirty && remoteVer !== serverVersion) {
      serverSpec = remoteSpec;
      serverVersion = remoteVer;
      baseSpecVersion = remoteVer;
      draftSpec = remoteSpec;
    }
    if (
      !savingReviewAgent &&
      reviewAgentInput !== remoteAgent &&
      !document.activeElement?.classList.contains("review-agent-input")
    ) {
      reviewAgentInput = remoteAgent;
    }
  });

  // Load initial reviews & plugins on first mount.
  let initialized = false;
  $effect(() => {
    if (!initialized) {
      initialized = true;
      void loadReviews(project.id);
      void loadPlugins();
    }
  });

  // Ensure diff is loaded automatically whenever mode switches to "diff" (including from parent toolbar).
  $effect(() => {
    if (mode !== "diff" || loadingReviews || loadingDiff) return;
    const fallbackAfter =
      diffAfterVersion ??
      (availableAfterVersions.length > 0
        ? availableAfterVersions[0].version
        : null);
    if (fallbackAfter === null) return;
    const desiredKey = `${project.id}:${serverVersion}:${fallbackAfter}`;
    if (diffFetchedKey !== desiredKey) {
      diffFetchedKey = desiredKey;
      void loadReviews(project.id, fallbackAfter);
    }
  });

  async function enterDiffMode() {
    mode = "diff";
    if (diffAfterVersion == null && availableAfterVersions.length > 0) {
      await loadReviews(project.id, availableAfterVersions[0].version);
    } else if (diffAfterVersion != null) {
      await loadReviews(project.id, diffAfterVersion);
    }
  }

  async function reloadLatest() {
    conflictMessage = "";
    const prevDirty = isDirty;
    try {
      const res = await api<PlanReviewResponse>(
        "GET",
        `/projects/${encodeURIComponent(project.id)}/reviews`,
      );
      serverSpec = res.spec;
      serverVersion = res.spec_version;
      baseSpecVersion = res.spec_version;
      draftSpec = res.spec;
      revisions = res.revisions ?? [];
      comments = res.comments ?? [];
      specDiff = res.spec_diff ?? "";
      diffAfterVersion = res.after_version;
      diffFetchedKey = `${project.id}:${res.spec_version}:${res.after_version ?? "base"}`;
      await onProjectUpdated();
      toast(
        prevDirty
          ? `Reloaded latest spec (v${res.spec_version}). Local edits were discarded.`
          : `Reloaded spec v${res.spec_version}.`,
      );
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  function revertDraft() {
    draftSpec = serverSpec;
    baseSpecVersion = serverVersion;
    conflictMessage = "";
  }

  function openBlockComment(block: BlockNode) {
    if (mode !== "read") return;
    if (activeCommentBlock?.id === block.id) {
      activeCommentBlock = null;
      draftCommentBody = "";
      return;
    }
    activeCommentBlock = block;
    draftCommentBody = "";
  }

  function addDraftComment(event: SubmitEvent) {
    event.preventDefault();
    if (!activeCommentBlock) return;
    const body = draftCommentBody.trim();
    if (!body) return;
    pendingComments = [
      ...pendingComments,
      {
        heading: activeCommentBlock.heading,
        quote: activeCommentBlock.rawText || null,
        line_start: activeCommentBlock.lineStart,
        body,
      },
    ];
    activeCommentBlock = null;
    draftCommentBody = "";
  }

  function removePendingComment(index: number) {
    pendingComments = pendingComments.filter((_, i) => i !== index);
  }

  async function saveReviewAgent(nextAgent: string) {
    savingReviewAgent = true;
    try {
      await api("PATCH", `/projects/${encodeURIComponent(project.id)}`, {
        review_agent: nextAgent.trim() || null,
      });
      reviewAgentInput = nextAgent.trim();
      await onProjectUpdated();
      toast(
        reviewAgentInput
          ? `Review agent set to ${reviewAgentInput}.`
          : "Cleared review agent.",
      );
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      savingReviewAgent = false;
    }
  }

  async function toggleCommentStatus(comment: SpecComment) {
    resolvingCommentId = comment.id;
    const nextStatus = comment.status === "open" ? "resolved" : "open";
    try {
      await api(
        "PATCH",
        `/projects/${encodeURIComponent(project.id)}/comments/${encodeURIComponent(comment.id)}`,
        { status: nextStatus },
      );
      await loadReviews(
        project.id,
        mode === "diff" ? diffAfterVersion : undefined,
      );
      toast(
        nextStatus === "resolved" ? "Comment resolved." : "Comment reopened.",
      );
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      resolvingCommentId = null;
    }
  }

  async function submitReview(status: ApprovalStatus) {
    submitting = true;
    conflictMessage = "";
    try {
      const payload: {
        status: ApprovalStatus;
        note?: string;
        spec?: string;
        base_spec_version: number;
        comments?: SubmitReviewCommentInput[];
      } = {
        status,
        base_spec_version: baseSpecVersion,
      };
      if (reviewNote.trim()) {
        payload.note = reviewNote.trim();
      }
      if (isDirty) {
        payload.spec = draftSpec;
      }
      if (pendingComments.length > 0) {
        payload.comments = pendingComments;
      }

      const res = await api<PlanReviewResponse>(
        "POST",
        `/projects/${encodeURIComponent(project.id)}/reviews`,
        payload,
      );

      // Update local state from authoritative response.
      serverSpec = res.spec;
      serverVersion = res.spec_version;
      baseSpecVersion = res.spec_version;
      draftSpec = res.spec;
      revisions = res.revisions ?? revisions;
      comments = res.comments ?? comments;
      specDiff = res.spec_diff ?? "";
      diffAfterVersion = res.after_version;
      diffFetchedKey = `${project.id}:${res.spec_version}:${res.after_version ?? "base"}`;
      pendingComments = [];
      reviewNote = "";
      activeCommentBlock = null;
      await onProjectUpdated();

      if (status === "approved") {
        toast(`Approved plan (v${res.spec_version}).`);
      } else if (status === "changes_requested") {
        toast(`Requested changes (v${res.spec_version}).`);
      } else {
        toast(`Saved draft review (v${res.spec_version}).`);
      }
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        conflictMessage =
          "The spec changed remotely since you started editing (409 Conflict). Reload the latest version before submitting.";
      } else {
        toastError(err instanceof Error ? err.message : String(err));
      }
    } finally {
      submitting = false;
    }
  }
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

{#snippet blockContent(block: BlockNode)}
  {#if block.type === "heading"}
    {#if block.level === 1}
      <h1 class="md-h1">{@render renderInlines(block.children)}</h1>
    {:else if block.level === 2}
      <h2 class="md-h2">{@render renderInlines(block.children)}</h2>
    {:else if block.level === 3}
      <h3 class="md-h3">{@render renderInlines(block.children)}</h3>
    {:else if block.level === 4}
      <h4 class="md-h4">{@render renderInlines(block.children)}</h4>
    {:else if block.level === 5}
      <h5 class="md-h5">{@render renderInlines(block.children)}</h5>
    {:else}
      <h6 class="md-h6">{@render renderInlines(block.children)}</h6>
    {/if}
  {:else if block.type === "paragraph"}
    <p class="md-p">{@render renderInlines(block.children)}</p>
  {:else if block.type === "code"}
    <pre class="md-pre"><code>{#if block.lang}<span class="md-code-lang">{block.lang}</span>{/if}{block.code}</code></pre>
  {:else if block.type === "blockquote"}
    <blockquote class="md-quote">{@render renderInlines(block.children)}</blockquote>
  {:else if block.type === "hr"}
    <hr class="md-hr" />
  {:else if block.type === "image"}
    <figure class="md-figure">
      <img class="md-image" src={block.src} alt={block.alt || "Embedded image"} loading="lazy" />
      {#if block.alt}
        <figcaption class="md-caption">{block.alt}</figcaption>
      {/if}
    </figure>
  {:else if block.type === "list"}
    {#if block.ordered}
      <ol class="md-list">
        {#each block.items as item, idx (idx)}
          <li class="md-li">
            {#if item.checked !== null}
              <input type="checkbox" checked={item.checked} disabled aria-label="Task item" />
            {/if}
            <span>{@render renderInlines(item.children)}</span>
          </li>
        {/each}
      </ol>
    {:else}
      <ul class="md-list">
        {#each block.items as item, idx (idx)}
          <li class="md-li" class:md-task-item={item.checked !== null}>
            {#if item.checked !== null}
              <input type="checkbox" checked={item.checked} disabled aria-label="Task item" />
            {/if}
            <span>{@render renderInlines(item.children)}</span>
          </li>
        {/each}
      </ul>
    {/if}
  {/if}
{/snippet}

<div class="spec-shell">
  <!-- Spec Mode Switcher & Review Status Banner -->
  <div class="spec-header-card panel">
    <div class="spec-mode-bar between">
      <div class="tabs spec-mode-tabs" role="tablist" aria-label="Specification view mode">
        <button
          type="button"
          class="tab spec-mode-tab"
          role="tab"
          aria-selected={mode === "read"}
          class:active={mode === "read"}
          onclick={() => (mode = "read")}
        >
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" />
            <polyline points="14 2 14 8 20 8" />
            <line x1="8" y1="13" x2="16" y2="13" />
            <line x1="8" y1="17" x2="13" y2="17" />
          </svg>
          Read &amp; Comment
        </button>
        <button
          type="button"
          class="tab spec-mode-tab"
          role="tab"
          aria-selected={mode === "edit"}
          class:active={mode === "edit"}
          onclick={() => (mode = "edit")}
        >
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M12 20h9" />
            <path d="M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4Z" />
          </svg>
          Edit
          {#if isDirty}
            <span class="dirty-dot" title="Unsaved edits"></span>
          {/if}
        </button>
        <button
          type="button"
          class="tab spec-mode-tab"
          role="tab"
          aria-selected={mode === "diff"}
          class:active={mode === "diff"}
          onclick={() => void enterDiffMode()}
        >
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <line x1="12" y1="3" x2="12" y2="21" />
            <polyline points="8 8 4 12 8 16" />
            <polyline points="16 16 20 12 16 8" />
          </svg>
          Diff
          {#if revisions.length > 1}
            <span class="mode-badge mono">{revisions.length}</span>
          {/if}
        </button>
      </div>

      <div class="row" style="gap: 8px;">
        <label class="review-agent-field">
          <span class="review-agent-label">Review agent</span>
          <input
            type="text"
            class="review-agent-input"
            list="imk-plugin-agents"
            placeholder="Unassigned"
            bind:value={reviewAgentInput}
            disabled={savingReviewAgent}
            onchange={() => void saveReviewAgent(reviewAgentInput)}
          />
          <datalist id="imk-plugin-agents">
            {#each agentProfiles as profile (profile.id)}
              <option value={profile.id}>{profileOptionSummary(profile)}</option>
            {/each}
            {#each plugins as p (p.id)}
              <option value={p.id}>{p.name}</option>
            {/each}
          </datalist>
        </label>
        <button
          type="button"
          class="small chat-toggle-btn"
          class:active={chatOpen}
          onclick={() => (chatOpen = !chatOpen)}
        >
          Chat
        </button>
        <button
          type="button"
          class="small"
          onclick={() =>
            void loadReviews(
              project.id,
              mode === "diff" ? diffAfterVersion : undefined,
            )}
          disabled={loadingReviews || loadingDiff}
        >
          Refresh
        </button>
      </div>
    </div>

    <!-- Review Metadata Banner -->
    <div class="spec-review-banner status-{project.approval_status}">
      <div class="row" style="gap: 7px; flex: 1; min-width: 0;">
        <span class="pill {project.approval_status}">
          {approvalLabel(project.approval_status)}
        </span>
        <span class="pill mono">Spec v{serverVersion}</span>
        <span class="banner-stat mono">
          {revisions.length || 1} revision{(revisions.length || 1) === 1 ? "" : "s"}
        </span>
        <span class="banner-dot" aria-hidden="true">·</span>
        <span class="banner-stat">
          Reviewer:
          <strong class="mono">{project.review_agent || "unassigned"}</strong>
        </span>
        {#if project.approved_by && project.approval_status === "approved"}
          <span class="banner-dot" aria-hidden="true">·</span>
          <span class="banner-stat">
            Approved by <strong>{project.approved_by}</strong>
          </span>
        {/if}
      </div>

      <div class="row" style="gap: 6px;">
        {#if openCommentCount > 0}
          <span class="pill warn num">
            {openCommentCount} open comment{openCommentCount === 1 ? "" : "s"}
          </span>
        {/if}
        {#if isDirty}
          <span class="pill info">
            Unsaved edits (base v{baseSpecVersion})
          </span>
        {/if}
        {#if revisions.length > 1 && mode !== "diff"}
          <button
            type="button"
            class="ghost small"
            onclick={() => void enterDiffMode()}
          >
            Compare revisions →
          </button>
        {/if}
      </div>
    </div>
  </div>

  {#if conflictMessage}
    <div class="error between" role="alert" style="margin: 0; gap: 10px;">
      <span>{conflictMessage}</span>
      <button type="button" class="small" onclick={() => void reloadLatest()}>
        Reload latest
      </button>
    </div>
  {:else if remoteChanged && isDirty}
    <div class="spec-remote-banner between" role="status">
      <span>
        A newer spec (v{project.spec_version ?? serverVersion}) is available remotely. Your unsaved edits (base v{baseSpecVersion}) are preserved.
      </span>
      <button type="button" class="small" onclick={() => void reloadLatest()}>
        Reload latest
      </button>
    </div>
  {/if}

  <!-- Two-Column Workspace: Spec Document/Editor/Diff + Sticky Review Rail -->
  <div class="spec-workspace">
    <!-- Left Pane: Active Mode Content -->
    <div class="spec-doc-card panel">
      {#if mode === "read"}
        {#if loadingReviews && !serverSpec}
          <p class="meta" style="margin: 0;">Loading specification…</p>
        {:else if parsedBlocks.length === 0}
          <div class="spec-empty">
            <p class="spec-empty-title">No specification written yet</p>
            <p class="meta" style="margin: 0 0 12px;">
              Draft the plan goals, architecture, and rollout criteria in Markdown.
            </p>
            <button type="button" class="primary small" onclick={() => (mode = "edit")}>
              Write Spec
            </button>
          </div>
        {:else}
          <div class="spec-doc-head between">
            <span class="meta">
              Click any paragraph, heading, or code block to anchor an inline review comment.
            </span>
            <div class="row" style="gap: 6px;">
              <span class="meta mono">{lineCount} lines</span>
              <button type="button" class="ghost small" onclick={() => (mode = "edit")}>
                Edit Markdown
              </button>
            </div>
          </div>

          <div class="md-doc">
            {#each parsedBlocks as block (block.id)}
              {@const blockComments = commentsForBlock(block)}
              <div class="md-row" class:has-bubbles={blockComments.length > 0}>
                <div
                  id="spec-block-L{block.lineStart}"
                  class="md-block"
                  class:commenting={activeCommentBlock?.id === block.id}
                  class:has-comments={blockComments.length > 0}
                  class:highlighted={highlightedBlockLine === block.lineStart}
                >
                  <button
                    type="button"
                    class="md-block-hit"
                    onclick={() => openBlockComment(block)}
                    title="Anchor review comment at line {block.lineStart}"
                  >
                    <div class="md-block-inner">
                      {@render blockContent(block)}
                    </div>
                    <span class="md-comment-hint mono">
                      {#if blockComments.length > 0}
                        <span class="pill warn num" style="padding: 0 6px; font-size: 10.5px;">
                          {blockComments.length}
                        </span>
                      {/if}
                      <span>L{block.lineStart} +</span>
                    </span>
                  </button>

                  {#if activeCommentBlock?.id === block.id}
                    <form class="md-comment-popover stack" onsubmit={addDraftComment}>
                      <div class="between">
                        <span class="meta mono" style="font-size: 11px;">
                          Inline comment at L{block.lineStart}{#if block.heading} · {block.heading}{/if}
                        </span>
                        <button
                          type="button"
                          class="ghost small"
                          onclick={() => {
                            activeCommentBlock = null;
                            draftCommentBody = "";
                          }}
                        >
                          Cancel
                        </button>
                      </div>
                      <textarea
                        aria-label="Inline review comment"
                        placeholder="Write feedback on this section (queued until you submit your review)…"
                        bind:value={draftCommentBody}
                        style="min-height: 60px;"
                      ></textarea>
                      <div class="row">
                        <button
                          type="submit"
                          class="primary small"
                          disabled={!draftCommentBody.trim()}
                        >
                          Queue comment
                        </button>
                      </div>
                    </form>
                  {/if}
                </div>

                {#if blockComments.length > 0}
                  <div class="md-bubbles-rail" aria-label="Inline comments">
                    {#each blockComments as bc (bc.id)}
                      <div class="md-bubble" class:resolved={bc.status === "resolved"}>
                        <div class="md-bubble-head">
                          <span class="md-bubble-author">
                            <span class="md-bubble-dot" class:resolved={bc.status === "resolved"}></span>
                            {bc.author}
                          </span>
                          <span class="mono md-bubble-meta">L{bc.line_start ?? block.lineStart}</span>
                        </div>
                        <p class="md-bubble-body">{bc.body}</p>
                        <div class="md-bubble-actions">
                          <button
                            type="button"
                            class="md-bubble-link accent"
                            onclick={() =>
                              sendCommentToChat({
                                id: bc.id,
                                line_start: bc.line_start,
                                heading: bc.heading,
                                quote: bc.quote,
                                body: bc.body,
                              })}
                          >
                            Send to chat
                          </button>
                          <button
                            type="button"
                            class="md-bubble-link"
                            disabled={resolvingCommentId === bc.id}
                            onclick={() => void toggleCommentStatus(bc)}
                          >
                            {bc.status === "open" ? "Resolve" : "Reopen"}
                          </button>
                        </div>
                      </div>
                    {/each}
                  </div>
                {/if}
              </div>
            {/each}
          </div>
        {/if}
      {:else if mode === "edit"}
        <div class="stack" style="gap: 10px;">
          <div class="spec-doc-head between" style="margin-bottom: 0;">
            <div class="row" style="gap: 8px;">
              <span class="meta mono">
                Editing Markdown · base v{baseSpecVersion}
              </span>
              <span class="meta mono">
                {draftSpec ? draftSpec.split(/\r?\n/).length : 0} lines
              </span>
            </div>
            <div class="row" style="gap: 6px;">
              <button type="button" class="small" onclick={() => (mode = "read")}>
                Preview
              </button>
              {#if isDirty}
                <button type="button" class="ghost small" onclick={revertDraft}>
                  Revert edits
                </button>
              {/if}
            </div>
          </div>
          <textarea
            class="spec-editor mono"
            placeholder="# Plan Specification&#10;&#10;Describe goals, architecture, edge cases, and verification…"
            bind:value={draftSpec}
            aria-label="Specification Markdown editor"
          ></textarea>
        </div>
      {:else if mode === "diff"}
        <div class="stack" style="gap: 10px;">
          <div class="spec-doc-head between" style="margin-bottom: 0;">
            <label class="row meta" style="gap: 7px; font-size: 12px;">
              <span>Compare v{serverVersion} against</span>
              <select
                aria-label="Compare against revision"
                value={diffAfterVersion ?? ""}
                onchange={(e) => {
                  const raw = (e.currentTarget as HTMLSelectElement).value;
                  const ver = raw ? Number.parseInt(raw, 10) : null;
                  void loadReviews(
                    project.id,
                    Number.isFinite(ver) ? ver : null,
                  );
                }}
              >
                <option value="">Previous / base</option>
                {#each availableAfterVersions as rev (rev.version)}
                  <option value={rev.version}>
                    v{rev.version} · {rev.actor} · {formatTime(rev.created_at)}
                  </option>
                {/each}
              </select>
            </label>

            <div class="row" style="gap: 6px;">
              {#if specDiff && diffLines.length > 0}
                <span class="pill ok mono">+{diffStats.added}</span>
                <span class="pill bad mono">-{diffStats.removed}</span>
              {/if}
              <span class="meta mono">
                {revisions.length || 1} revision{(revisions.length || 1) === 1 ? "" : "s"}
              </span>
            </div>
          </div>

          {#if loadingDiff}
            <p class="meta" style="margin: 4px 0;">Loading revision diff…</p>
          {:else if !specDiff || diffLines.length === 0}
            <div class="spec-empty">
              <p class="spec-empty-title">
                {serverVersion <= 1
                  ? "Only one revision (v1) exists so far"
                  : "No textual differences in this revision range"}
              </p>
              <p class="meta" style="margin: 0 0 12px;">
                {serverVersion <= 1
                  ? "Edit and save a new spec revision to compare versions side-by-side in unified diff format."
                  : "Choose an earlier base revision above or edit the specification."}
              </p>
              <button type="button" class="small" onclick={() => (mode = "edit")}>
                Edit Spec
              </button>
            </div>
          {:else}
            <div class="spec-diff mono" role="region" aria-label="Specification diff">
              {#each diffLines as line, idx (idx)}
                <div
                  class="diff-line"
                  class:diff-add={line.startsWith("+") && !line.startsWith("+++")}
                  class:diff-del={line.startsWith("-") && !line.startsWith("---")}
                  class:diff-hunk={line.startsWith("@@")}
                >
                  {line || " "}
                </div>
              {/each}
            </div>
          {/if}
        </div>
      {/if}
    </div>

    <!-- Right Sticky Review Rail: ACP Chat + Atomic Submit Review + Draft Tray + Comments -->
    <aside class="spec-review-rail">
      {#if chatOpen}
        <AcpChatDrawer
          {project}
          queuedComments={queuedChatComments}
          onRemoveQueuedComment={(idx) => {
            queuedChatComments = queuedChatComments.filter((_, i) => i !== idx);
          }}
          onClearQueuedComments={() => {
            queuedChatComments = [];
          }}
          onSpecMaybeChanged={async () => {
            await loadReviews(
              project.id,
              mode === "diff" ? diffAfterVersion : undefined,
            );
            await onProjectUpdated();
          }}
          onClose={() => (chatOpen = false)}
        />
      {/if}

      <!-- Atomic Submit Review Card -->
      <div class="spec-submit-card panel stack">
        <div class="between">
          <h3 class="rail-card-title">Submit Review</h3>
          <span class="pill mono">base v{baseSpecVersion}</span>
        </div>

        {#if isDirty || pendingComments.length > 0}
          <div class="staged-summary">
            {#if isDirty}
              <span class="pill info">+ Spec edits</span>
            {/if}
            {#if pendingComments.length > 0}
              <span class="pill warn num">
                + {pendingComments.length} queued comment{pendingComments.length === 1 ? "" : "s"}
              </span>
            {/if}
          </div>
        {:else}
          <p class="meta" style="margin: 0; font-size: 12px;">
            Approve, request changes, or save spec edits and queued inline comments atomically.
          </p>
        {/if}

        <textarea
          aria-label="Review summary note"
          placeholder="Review summary note (optional)…"
          bind:value={reviewNote}
          style="min-height: 62px;"
        ></textarea>

        <div class="submit-actions">
          <button
            type="button"
            class="ok small submit-btn"
            disabled={submitting}
            onclick={() => void submitReview("approved")}
          >
            Approve
          </button>
          <button
            type="button"
            class="warn small submit-btn"
            disabled={submitting}
            onclick={() => void submitReview("changes_requested")}
          >
            Request changes
          </button>
          <button
            type="button"
            class="small submit-btn"
            disabled={submitting}
            onclick={() => void submitReview("draft")}
          >
            Save draft
          </button>
        </div>
      </div>

      <!-- Pending Draft Comments Tray -->
      {#if pendingComments.length > 0}
        <div class="spec-tray-card panel stack">
          <div class="between">
            <h2 style="margin: 0;">
              Draft Tray ({pendingComments.length})
            </h2>
            <button
              type="button"
              class="ghost small"
              onclick={() => (pendingComments = [])}
            >
              Clear all
            </button>
          </div>
          <div class="stack" style="gap: 6px;">
            {#each pendingComments as pc, idx (idx)}
              <div class="spec-comment-item draft">
                <div class="between" style="gap: 6px;">
                  <div class="row" style="gap: 5px;">
                    {#if pc.line_start != null}
                      <button
                        type="button"
                        class="line-jump-btn mono"
                        onclick={() => jumpToLine(pc.line_start!)}
                      >
                        L{pc.line_start}
                      </button>
                    {/if}
                    {#if pc.heading}
                      <span class="meta" style="font-size: 11.5px;">{pc.heading}</span>
                    {/if}
                  </div>
                  <button
                    type="button"
                    class="ghost small"
                    aria-label="Remove draft comment"
                    onclick={() => removePendingComment(idx)}
                  >
                    ×
                  </button>
                </div>
                {#if pc.quote}
                  <div class="spec-quote-preview meta">{pc.quote}</div>
                {/if}
                <div class="comment-body" style="font-size: 12.5px;">{pc.body}</div>
              </div>
            {/each}
          </div>
        </div>
      {/if}

      <!-- Existing Spec Comments -->
      <div class="spec-comments-card panel stack">
        <div class="between" style="gap: 6px;">
          <h2 style="margin: 0;">
            Comments ({openCommentCount} open / {comments.length})
          </h2>
          <div class="filter-pills" role="group" aria-label="Filter spec comments" style="margin-bottom: 0;">
            <button
              type="button"
              class="filter-pill"
              class:active={commentFilter === "open"}
              onclick={() => (commentFilter = "open")}
            >
              Open
            </button>
            <button
              type="button"
              class="filter-pill"
              class:active={commentFilter === "resolved"}
              onclick={() => (commentFilter = "resolved")}
            >
              Resolved
            </button>
            <button
              type="button"
              class="filter-pill"
              class:active={commentFilter === "all"}
              onclick={() => (commentFilter = "all")}
            >
              All
            </button>
          </div>
        </div>

        {#if loadingReviews && comments.length === 0}
          <p class="meta" style="margin: 0;">Loading comments…</p>
        {:else if filteredComments.length === 0}
          <p class="meta" style="margin: 0;">
            No {commentFilter === "all" ? "" : `${commentFilter} `}comments on this spec.
          </p>
        {:else}
          <div class="comments-scroll stack" style="gap: 8px;">
            {#each filteredComments as comment (comment.id)}
              <div
                class="spec-comment-item"
                class:resolved-comment={comment.status === "resolved"}
              >
                <div class="between" style="gap: 6px;">
                  <div class="row" style="gap: 5px;">
                    <strong style="font-size: 12.5px;">{comment.author}</strong>
                    <span class="pill mono">v{comment.spec_version}</span>
                    {#if comment.line_start != null}
                      <button
                        type="button"
                        class="line-jump-btn mono"
                        title="Jump to line {comment.line_start} in spec"
                        onclick={() => jumpToLine(comment.line_start!)}
                      >
                        L{comment.line_start}
                      </button>
                    {/if}
                  </div>
                  <button
                    type="button"
                    class="small"
                    disabled={resolvingCommentId === comment.id}
                    onclick={() => void toggleCommentStatus(comment)}
                  >
                    {comment.status === "open" ? "Resolve" : "Reopen"}
                  </button>
                </div>
                <div class="row meta" style="gap: 6px; font-size: 11px; margin-top: 2px;">
                  {#if comment.heading}
                    <span>§ {comment.heading}</span>
                    <span>·</span>
                  {/if}
                  <span>{formatTime(comment.created_at)}</span>
                </div>
                {#if comment.quote}
                  <div class="spec-quote-preview meta">{comment.quote}</div>
                {/if}
                <div class="comment-body" style="font-size: 12.5px;">{comment.body}</div>
                {#if comment.resolution_note}
                  <div class="meta" style="margin-top: 4px; font-size: 11.5px;">
                    Resolution: {comment.resolution_note}
                  </div>
                {/if}
              </div>
            {/each}
          </div>
        {/if}
      </div>
    </aside>
  </div>
</div>

<style>
  .spec-shell {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .spec-header-card {
    padding: 0;
    overflow: hidden;
  }
  .spec-mode-bar {
    padding: 10px 14px;
    gap: 10px;
  }
  .spec-mode-tabs {
    padding: 3px;
  }
  .spec-mode-tab {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 5.5px 13px;
    font-size: 12.5px;
  }
  .dirty-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--warn-text);
    display: inline-block;
    flex: none;
  }
  .mode-badge {
    padding: 0.5px 5.5px;
    border-radius: 999px;
    font-size: 10.5px;
    font-weight: 600;
    background: var(--tab-badge-bg);
    color: var(--text-secondary);
  }
  .review-agent-field {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    background: var(--surface-muted);
    border: 1px solid var(--border-strong);
    border-radius: 7px;
    padding: 2px 3px 2px 9px;
  }
  .review-agent-label {
    font-size: 11.5px;
    font-weight: 500;
    color: var(--text-secondary);
    white-space: nowrap;
  }
  .review-agent-input {
    width: 136px;
    padding: 3.5px 7px;
    font-size: 12px;
    border-radius: 5px;
    border-color: var(--border);
    background: var(--surface);
  }

  .spec-review-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: 8px 12px;
    padding: 8px 14px;
    border-top: 1px solid var(--border);
    background: var(--subnav-bg);
    border-left: 3.5px solid var(--purple-border);
  }
  .spec-review-banner.status-approved {
    border-left-color: var(--ok-text);
  }
  .spec-review-banner.status-changes_requested {
    border-left-color: var(--warn-text);
  }
  .spec-review-banner.status-draft {
    border-left-color: var(--purple-text);
  }
  .banner-stat {
    font-size: 12px;
    color: var(--text-secondary);
  }
  .banner-stat strong {
    color: var(--text);
    font-weight: 600;
  }
  .banner-dot {
    color: var(--text-muted);
    font-size: 12px;
  }

  .spec-remote-banner {
    padding: 8px 12px;
    border-radius: 8px;
    background: var(--warn-bg);
    color: var(--warn-text);
    border: 1px solid var(--warn-border);
    font-size: 12.5px;
    gap: 10px;
  }

  .spec-workspace {
    display: grid;
    grid-template-columns: minmax(0, 1fr) 368px;
    gap: 14px;
    align-items: start;
  }

  .chat-toggle-btn.active {
    background: var(--brand-soft, rgba(197, 51, 40, 0.1));
    border-color: var(--brand-border, rgba(197, 51, 40, 0.28));
    color: var(--tab-badge-active-fg, #a9261c);
  }

  .md-row {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 12px;
    align-items: start;
  }
  .md-row.has-bubbles {
    grid-template-columns: minmax(0, 1fr) 232px;
  }

  .md-bubbles-rail {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .md-bubble {
    background: var(--surface, #fff);
    border: 1px solid var(--warn-border, rgba(180, 83, 9, 0.35));
    border-radius: 10px;
    padding: 9px 11px;
    box-shadow: var(--shadow-sm);
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .md-bubble.resolved {
    border-color: var(--border, rgba(23, 23, 26, 0.12));
    opacity: 0.78;
  }
  .md-bubble-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    font-size: 11px;
  }
  .md-bubble-author {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-weight: 600;
    color: var(--text, #17171a);
  }
  .md-bubble-dot {
    width: 6px;
    height: 6px;
    border-radius: 999px;
    background: #c46a0c;
  }
  .md-bubble-dot.resolved {
    background: var(--ok-text, #157539);
  }
  .md-bubble-meta {
    font-size: 10px;
    color: var(--text-muted, #565862);
  }
  .md-bubble-body {
    margin: 0;
    font-size: 12px;
    line-height: 1.42;
    color: var(--text-secondary, #2d2e34);
  }
  .md-bubble-actions {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .md-bubble-link {
    background: transparent;
    border: 0;
    padding: 0;
    font-size: 11px;
    font-weight: 500;
    color: var(--text-muted, #565862);
    cursor: pointer;
    box-shadow: none;
  }
  .md-bubble-link.accent {
    color: var(--tab-badge-active-fg, #a9261c);
    font-weight: 600;
  }
  .md-bubble-link:hover:not(:disabled) {
    text-decoration: underline;
  }

  .md-figure {
    margin: 4px 0;
    border: 1px solid var(--border, rgba(23, 23, 26, 0.12));
    border-radius: 8px;
    overflow: hidden;
    background: var(--surface-muted, #f1efe9);
  }
  .md-image {
    display: block;
    max-width: 100%;
    height: auto;
  }
  .md-caption {
    padding: 6px 10px;
    font-size: 11.5px;
    color: var(--text-muted, #565862);
    background: var(--subnav-bg, #faf9f5);
    border-top: 1px solid var(--border, rgba(23, 23, 26, 0.09));
  }

  @media (max-width: 1100px) {
    .md-row.has-bubbles {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  .spec-doc-card {
    min-width: 0;
  }
  .spec-doc-head {
    padding-bottom: 10px;
    margin-bottom: 10px;
    border-bottom: 1px solid var(--border);
    gap: 8px;
  }
  .spec-review-rail {
    position: sticky;
    top: 62px;
    display: flex;
    flex-direction: column;
    gap: 12px;
    min-width: 0;
  }
  .rail-card-title {
    font-size: 13.5px;
    font-weight: 650;
  }
  .spec-submit-card {
    border-color: var(--border-strong);
    border-top: 3px solid var(--brand);
    gap: 9px;
  }
  .staged-summary {
    display: flex;
    flex-wrap: wrap;
    gap: 5px;
  }
  .submit-actions {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .submit-btn {
    flex: 1 1 auto;
  }

  .spec-tray-card {
    border-color: var(--warn-border);
    gap: 8px;
  }
  .spec-comments-card {
    gap: 10px;
  }
  .comments-scroll {
    max-height: 440px;
    overflow-y: auto;
    padding-right: 2px;
  }
  .spec-comment-item {
    padding: 9px 10px;
    border-radius: 7px;
    background: var(--surface-muted);
    border: 1px solid var(--border);
  }
  .spec-comment-item.draft {
    border-left: 3px solid var(--warn-border);
  }
  .line-jump-btn {
    padding: 1px 6px;
    font-size: 11px;
    border-radius: 5px;
    background: var(--info-bg);
    color: var(--info-text);
    border: 1px solid var(--info-border);
    box-shadow: none;
  }
  .line-jump-btn:hover:not(:disabled) {
    background: var(--info-bg);
    border-color: var(--info-text);
  }

  .spec-empty {
    padding: 28px 20px;
    text-align: center;
    border: 1px dashed var(--border-strong);
    border-radius: 8px;
    background: var(--surface-muted);
  }
  .spec-empty-title {
    margin: 0 0 5px;
    font-size: 14px;
    font-weight: 600;
    color: var(--text);
  }
  .spec-editor {
    min-height: 420px;
    font-family: var(--font-mono);
    font-size: 12.5px;
    line-height: 1.55;
  }
  .spec-diff {
    border: 1px solid var(--border-strong);
    border-radius: 8px;
    background: var(--surface-muted);
    overflow-x: auto;
    padding: 8px 0;
    font-size: 12px;
    line-height: 1.48;
  }
  .diff-line {
    padding: 1.5px 12px;
    white-space: pre-wrap;
    word-break: break-word;
  }
  .diff-add {
    background: var(--ok-bg);
    color: var(--ok-text);
  }
  .diff-del {
    background: var(--danger-bg);
    color: var(--danger-text);
  }
  .diff-hunk {
    background: var(--info-bg);
    color: var(--info-text);
    font-weight: 600;
  }

  .md-doc {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .md-block {
    border-radius: 7px;
    border: 1px solid transparent;
    transition: border-color 140ms var(--ease-out), background-color 140ms var(--ease-out), box-shadow 140ms var(--ease-out);
  }
  .md-block.has-comments {
    border-left: 3px solid var(--warn-border);
    background: var(--surface-muted);
  }
  .md-block.commenting {
    border-color: var(--running-border);
    background: var(--surface-muted);
  }
  .md-block.highlighted {
    border-color: var(--running-border);
    box-shadow: 0 0 0 3px var(--running-glow);
  }
  .md-block-hit {
    width: 100%;
    text-align: left;
    background: transparent;
    border: none;
    box-shadow: none;
    padding: 5px 8px;
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 10px;
    cursor: pointer;
    font-weight: 400;
    border-radius: 6px;
  }
  .md-block-hit:hover:not(:disabled) {
    background: var(--surface-muted);
  }
  .md-block-hit:active:not(:disabled) {
    transform: none;
  }
  .md-block-inner {
    flex: 1;
    min-width: 0;
  }
  .md-comment-hint {
    opacity: 0.36;
    font-size: 11px;
    color: var(--text-muted);
    white-space: nowrap;
    flex: none;
    padding-top: 2px;
    display: inline-flex;
    align-items: center;
    gap: 5px;
    transition: opacity 120ms var(--ease-out), color 120ms var(--ease-out);
  }
  .md-block-hit:hover .md-comment-hint,
  .md-block.has-comments .md-comment-hint,
  .md-block.commenting .md-comment-hint {
    opacity: 1;
    color: var(--text-secondary);
  }
  .md-comment-popover {
    padding: 8px 10px 10px;
    border-top: 1px solid var(--border);
    gap: 6px;
  }
  .md-h1 { font-size: 19px; font-weight: 700; margin: 4px 0; text-wrap: balance; }
  .md-h2 { font-size: 16.5px; font-weight: 700; margin: 4px 0; text-transform: none; letter-spacing: -0.01em; color: var(--text); text-wrap: balance; }
  .md-h3 { font-size: 14.5px; font-weight: 600; margin: 3px 0; text-wrap: balance; }
  .md-h4, .md-h5, .md-h6 { font-size: 13.5px; font-weight: 600; margin: 2px 0; }
  .md-p { margin: 0; line-height: 1.55; text-wrap: pretty; }
  .md-list { margin: 2px 0; padding-left: 20px; }
  .md-li { margin: 2px 0; line-height: 1.48; }
  .md-task-item {
    list-style: none;
    margin-left: -18px;
    display: flex;
    align-items: center;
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
    padding: 10px 12px;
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
    padding: 4px 12px;
    border-left: 3px solid var(--border-strong);
    color: var(--text-secondary);
  }
  .md-hr {
    border: none;
    border-top: 1px solid var(--border-strong);
    margin: 6px 0;
  }
  .md-link {
    color: var(--info-text);
    text-decoration: underline;
  }
  .spec-quote-preview {
    font-size: 11.5px;
    padding: 3px 7px;
    margin: 5px 0 4px;
    border-left: 2px solid var(--border-strong);
    background: var(--surface);
    border-radius: 0 4px 4px 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .resolved-comment {
    opacity: 0.68;
  }

  @media (max-width: 1120px) {
    .spec-workspace {
      grid-template-columns: 1fr;
    }
    .spec-review-rail {
      position: static;
    }
  }
</style>
