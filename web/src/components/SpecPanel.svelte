<script lang="ts">
  import { ApiError, api, formatTime } from "../lib/api";
  import { parseMarkdown, type BlockNode, type InlineNode } from "../lib/markdown";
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

  let {
    project,
    onProjectUpdated,
    onOpenCommentCountChange,
  }: {
    project: Project;
    onProjectUpdated: () => Promise<void>;
    onOpenCommentCountChange?: (count: number) => void;
  } = $props();

  type SpecMode = "read" | "edit" | "diff";
  type CommentFilter = "open" | "resolved" | "all";

  let mode = $state<SpecMode>("read");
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

  // Review agent selector / input
  let plugins = $state<PluginInfo[]>([]);
  let agentProfiles = $state<AgentProfile[]>([]);
  let reviewAgentInput = $state(project.review_agent ?? "");
  let savingReviewAgent = $state(false);

  // Review submission bar
  let reviewNote = $state("");
  let submitting = $state(false);
  let conflictMessage = $state("");
  let error = $state("");
  let notice = $state("");
  let resolvingCommentId = $state<string | null>(null);

  let reviewLoadSeq = 0;
  let noticeTimer: ReturnType<typeof setTimeout> | null = null;

  function showNotice(msg: string) {
    notice = msg;
    if (noticeTimer) clearTimeout(noticeTimer);
    noticeTimer = setTimeout(() => {
      notice = "";
    }, 3500);
  }

  $effect(() => {
    return () => {
      if (noticeTimer) clearTimeout(noticeTimer);
    };
  });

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

  let openCommentCount = $derived(
    comments.filter((c) => c.status === "open").length,
  );

  $effect(() => {
    onOpenCommentCountChange?.(openCommentCount);
  });

  let filteredComments = $derived.by(() => {
    if (commentFilter === "all") return comments;
    return comments.filter((c) => c.status === commentFilter);
  });

  let parsedBlocks = $derived(parseMarkdown(isDirty ? draftSpec : serverSpec));

  let diffLines = $derived(specDiff ? specDiff.split(/\r?\n/) : []);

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
      if (c.heading && block.type === "heading" && c.heading === block.heading && c.line_start == null) {
        return true;
      }
      return false;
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

      if (!isDirty) {
        draftSpec = res.spec;
        baseSpecVersion = res.spec_version;
      }
    } catch (err) {
      if (seq !== reviewLoadSeq) return;
      error = err instanceof Error ? err.message : String(err);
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
      error = "";
      specDiff = "";
      diffAfterVersion = null;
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
    if (!savingReviewAgent && reviewAgentInput !== remoteAgent && !document.activeElement?.classList.contains("review-agent-input")) {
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

  async function enterDiffMode() {
    mode = "diff";
    if (diffAfterVersion == null && availableAfterVersions.length > 0) {
      await loadReviews(project.id, availableAfterVersions[0].version);
    } else if (diffAfterVersion != null) {
      await loadReviews(project.id, diffAfterVersion);
    } else {
      await loadReviews(project.id);
    }
  }

  async function reloadLatest() {
    conflictMessage = "";
    error = "";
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
      await onProjectUpdated();
      showNotice(
        prevDirty
          ? `Reloaded latest spec (v${res.spec_version}). Local edits were discarded.`
          : `Reloaded spec v${res.spec_version}.`,
      );
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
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
    error = "";
    try {
      await api("PATCH", `/projects/${encodeURIComponent(project.id)}`, {
        review_agent: nextAgent.trim() || null,
      });
      reviewAgentInput = nextAgent.trim();
      await onProjectUpdated();
      showNotice(
        reviewAgentInput
          ? `Review agent set to ${reviewAgentInput}.`
          : "Cleared review agent.",
      );
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    } finally {
      savingReviewAgent = false;
    }
  }

  async function toggleCommentStatus(comment: SpecComment) {
    resolvingCommentId = comment.id;
    error = "";
    const nextStatus = comment.status === "open" ? "resolved" : "open";
    try {
      await api(
        "PATCH",
        `/projects/${encodeURIComponent(project.id)}/comments/${encodeURIComponent(comment.id)}`,
        { status: nextStatus },
      );
      await loadReviews(project.id, mode === "diff" ? diffAfterVersion : undefined);
      showNotice(nextStatus === "resolved" ? "Comment resolved." : "Comment reopened.");
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    } finally {
      resolvingCommentId = null;
    }
  }

  async function submitReview(status: ApprovalStatus) {
    submitting = true;
    error = "";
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
      pendingComments = [];
      reviewNote = "";
      activeCommentBlock = null;
      await onProjectUpdated();

      if (status === "approved") {
        showNotice(`Approved plan (v${res.spec_version}).`);
      } else if (status === "changes_requested") {
        showNotice(`Requested changes (v${res.spec_version}).`);
      } else {
        showNotice(`Saved draft review (v${res.spec_version}).`);
      }
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        conflictMessage =
          "The spec changed remotely since you started editing (409 Conflict). Reload the latest version before submitting.";
      } else {
        error = err instanceof Error ? err.message : String(err);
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

<div class="spec-panel panel">
  <!-- Spec Toolbar -->
  <div class="spec-toolbar between">
    <div class="row" style="gap: 8px; flex-wrap: wrap;">
      <div class="tabs" role="tablist" aria-label="Spec view mode">
        <button
          type="button"
          class="tab"
          role="tab"
          aria-selected={mode === "read"}
          class:active={mode === "read"}
          onclick={() => (mode = "read")}
        >
          Read / Comment
        </button>
        <button
          type="button"
          class="tab"
          role="tab"
          aria-selected={mode === "edit"}
          class:active={mode === "edit"}
          onclick={() => (mode = "edit")}
        >
          Edit{#if isDirty} *{/if}
        </button>
        <button
          type="button"
          class="tab"
          role="tab"
          aria-selected={mode === "diff"}
          class:active={mode === "diff"}
          onclick={() => void enterDiffMode()}
        >
          Diff
        </button>
      </div>

      <span class="pill mono">v{serverVersion}</span>
      <span class="pill {project.approval_status}">
        {approvalLabel(project.approval_status)}
      </span>
      {#if isDirty}
        <span class="pill warn">Unsaved edits (base v{baseSpecVersion})</span>
      {/if}
    </div>

    <div class="row" style="gap: 6px; flex-wrap: wrap;">
      <label class="row meta" style="gap: 5px; font-size: 12px;">
        Review agent
        <input
          type="text"
          class="review-agent-input"
          list="imk-plugin-agents"
          placeholder="none"
          bind:value={reviewAgentInput}
          disabled={savingReviewAgent}
          onchange={() => void saveReviewAgent(reviewAgentInput)}
          style="width: 140px; padding: 4px 7px; font-size: 12px;"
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
        class="small ghost"
        onclick={() => void loadReviews(project.id, mode === "diff" ? diffAfterVersion : undefined)}
        disabled={loadingReviews || loadingDiff}
      >
        Refresh
      </button>
    </div>
  </div>

  {#if conflictMessage}
    <div class="error between" role="alert" style="margin-top: 10px; gap: 10px;">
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

  {#if error}
    <div class="error" role="alert" style="margin-top: 10px;">{error}</div>
  {/if}
  {#if notice}
    <div class="notice" role="status" style="margin-top: 10px;">{notice}</div>
  {/if}

  <!-- Main Spec Content -->
  <div class="spec-body-area">
    {#if mode === "read"}
      {#if loadingReviews && !serverSpec}
        <p class="meta">Loading specification…</p>
      {:else if parsedBlocks.length === 0}
        <div class="spec-empty">
          <p class="meta" style="margin: 0 0 8px;">No specification written yet.</p>
          <button type="button" class="small primary" onclick={() => (mode = "edit")}>
            Write spec
          </button>
        </div>
      {:else}
        <p class="meta" style="margin: 0 0 8px; font-size: 12px;">
          Click any block to anchor a review comment.
        </p>
        <div class="md-doc">
          {#each parsedBlocks as block (block.id)}
            {@const blockComments = commentsForBlock(block)}
            <div
              class="md-block"
              class:commenting={activeCommentBlock?.id === block.id}
              class:has-comments={blockComments.length > 0}
            >
              <button
                type="button"
                class="md-block-hit"
                onclick={() => openBlockComment(block)}
                title="Comment on line {block.lineStart}"
              >
                <div class="md-block-inner">
                  {@render blockContent(block)}
                </div>
                <span class="md-comment-hint meta mono">
                  L{block.lineStart}{#if blockComments.length > 0} · {blockComments.length}{/if} +
                </span>
              </button>

              {#if activeCommentBlock?.id === block.id}
                <form class="md-comment-popover stack" onsubmit={addDraftComment}>
                  <div class="between">
                    <span class="meta mono" style="font-size: 11px;">
                      Anchor: L{block.lineStart}{#if block.heading} · {block.heading}{/if}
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
                    placeholder="Add review comment to draft tray…"
                    bind:value={draftCommentBody}
                    style="min-height: 58px;"
                  ></textarea>
                  <div class="row">
                    <button type="submit" class="primary small" disabled={!draftCommentBody.trim()}>
                      Add to draft tray
                    </button>
                  </div>
                </form>
              {/if}
            </div>
          {/each}
        </div>
      {/if}
    {:else if mode === "edit"}
      <div class="stack" style="gap: 8px;">
        <div class="between">
          <span class="meta mono" style="font-size: 12px;">
            Editing Markdown (base v{baseSpecVersion})
          </span>
          {#if isDirty}
            <button type="button" class="small ghost" onclick={revertDraft}>
              Revert changes
            </button>
          {/if}
        </div>
        <textarea
          class="spec-editor mono"
          placeholder="# Plan specification…"
          bind:value={draftSpec}
          aria-label="Specification Markdown editor"
        ></textarea>
      </div>
    {:else if mode === "diff"}
      <div class="stack" style="gap: 8px;">
        <div class="between">
          <label class="row meta" style="gap: 6px; font-size: 12px;">
            Compare against
            <select
              aria-label="Compare against revision"
              value={diffAfterVersion ?? ""}
              onchange={(e) => {
                const raw = (e.currentTarget as HTMLSelectElement).value;
                const ver = raw ? Number.parseInt(raw, 10) : null;
                void loadReviews(project.id, Number.isFinite(ver) ? ver : null);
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
          <span class="meta mono" style="font-size: 12px;">
            {revisions.length} revision{revisions.length === 1 ? "" : "s"}
          </span>
        </div>

        {#if loadingDiff}
          <p class="meta">Loading diff…</p>
        {:else if !specDiff || diffLines.length === 0}
          <p class="meta" style="margin: 0;">No diff available for this revision.</p>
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

  <!-- Pending Draft Comments Tray -->
  {#if pendingComments.length > 0}
    <div class="spec-tray section-divider">
      <div class="between" style="margin-bottom: 6px;">
        <h2 style="margin: 0;">Pending draft comments ({pendingComments.length})</h2>
        <button
          type="button"
          class="ghost small"
          onclick={() => (pendingComments = [])}
        >
          Clear tray
        </button>
      </div>
      <div class="stack" style="gap: 6px;">
        {#each pendingComments as pc, idx (idx)}
          <div class="comment spec-draft-comment">
            <div class="between" style="gap: 8px;">
              <span class="meta mono" style="font-size: 11px;">
                {#if pc.line_start}L{pc.line_start}{/if}{#if pc.heading} · {pc.heading}{/if}
              </span>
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
            <div class="comment-body">{pc.body}</div>
          </div>
        {/each}
      </div>
    </div>
  {/if}

  <!-- Existing Spec Comments -->
  <div class="section-divider">
    <div class="between" style="margin-bottom: 8px;">
      <h2 style="margin: 0;">
        Spec comments ({openCommentCount} open / {comments.length} total)
      </h2>
      <div class="filter-pills" role="group" aria-label="Filter spec comments">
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
      <p class="meta">Loading comments…</p>
    {:else if filteredComments.length === 0}
      <p class="meta" style="margin: 0;">No {commentFilter === "all" ? "" : commentFilter + " "}spec comments.</p>
    {:else}
      <div class="stack" style="gap: 6px;">
        {#each filteredComments as comment (comment.id)}
          <div class="comment" class:resolved-comment={comment.status === "resolved"}>
            <div class="between" style="gap: 8px;">
              <div class="row" style="gap: 6px; flex-wrap: wrap;">
                <strong style="font-size: 12.5px;">{comment.author}</strong>
                <span class="pill mono">v{comment.spec_version}</span>
                {#if comment.line_start != null}
                  <span class="meta mono">L{comment.line_start}</span>
                {/if}
                {#if comment.heading}
                  <span class="meta">{comment.heading}</span>
                {/if}
                <span class="meta">{formatTime(comment.created_at)}</span>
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
            {#if comment.quote}
              <div class="spec-quote-preview meta">{comment.quote}</div>
            {/if}
            <div class="comment-body">{comment.body}</div>
            {#if comment.resolution_note}
              <div class="meta" style="margin-top: 4px; font-size: 12px;">
                Resolution: {comment.resolution_note}
              </div>
            {/if}
          </div>
        {/each}
      </div>
    {/if}
  </div>

  <!-- Atomic Submit Review Bar -->
  <div class="spec-submit-bar section-divider stack" style="gap: 8px;">
    <textarea
      placeholder="Review summary note (optional)…"
      bind:value={reviewNote}
      style="min-height: 54px;"
    ></textarea>
    <div class="between" style="gap: 8px; flex-wrap: wrap;">
      <span class="meta" style="font-size: 12px;">
        {#if isDirty}Spec modified · {/if}
        {#if pendingComments.length > 0}{pendingComments.length} draft comment{pendingComments.length === 1 ? "" : "s"} queued · {/if}
        base v{baseSpecVersion}
      </span>
      <div class="row" style="gap: 6px;">
        <button
          type="button"
          class="small"
          disabled={submitting}
          onclick={() => void submitReview("draft")}
        >
          Save draft
        </button>
        <button
          type="button"
          class="warn small"
          disabled={submitting}
          onclick={() => void submitReview("changes_requested")}
        >
          Request changes
        </button>
        <button
          type="button"
          class="ok small"
          disabled={submitting}
          onclick={() => void submitReview("approved")}
        >
          Approve
        </button>
      </div>
    </div>
  </div>
</div>

<style>
  .spec-panel {
    margin-top: 12px;
  }
  .spec-toolbar {
    gap: 10px;
    flex-wrap: wrap;
    padding-bottom: 10px;
    border-bottom: 1px solid var(--border);
  }
  .spec-remote-banner {
    margin-top: 10px;
    padding: 8px 12px;
    border-radius: 8px;
    background: var(--warn-bg);
    color: var(--warn-text);
    border: 1px solid var(--warn-border);
    font-size: 12.5px;
    gap: 10px;
  }
  .spec-body-area {
    margin-top: 12px;
  }
  .spec-empty {
    padding: 20px;
    text-align: center;
    border: 1px dashed var(--border-strong);
    border-radius: 8px;
  }
  .spec-editor {
    min-height: 360px;
    font-family: var(--font-mono);
    font-size: 12.5px;
    line-height: 1.5;
  }
  .spec-diff {
    border: 1px solid var(--border-strong);
    border-radius: 8px;
    background: var(--surface-muted);
    overflow-x: auto;
    padding: 8px 0;
    font-size: 12px;
    line-height: 1.45;
  }
  .diff-line {
    padding: 1px 12px;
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
    gap: 4px;
  }
  .md-block {
    border-radius: 7px;
    border: 1px solid transparent;
    transition: border-color 120ms ease, background-color 120ms ease;
  }
  .md-block.has-comments {
    border-left: 3px solid var(--info-border);
  }
  .md-block.commenting {
    border-color: var(--running-border);
    background: var(--surface-muted);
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
    gap: 8px;
    cursor: pointer;
    font-weight: 400;
  }
  .md-block-hit:hover {
    background: var(--surface-muted);
  }
  .md-block-inner {
    flex: 1;
    min-width: 0;
  }
  .md-comment-hint {
    opacity: 0.4;
    font-size: 11px;
    white-space: nowrap;
    flex: none;
    padding-top: 2px;
  }
  .md-block-hit:hover .md-comment-hint,
  .md-block.has-comments .md-comment-hint {
    opacity: 1;
  }
  .md-comment-popover {
    padding: 8px 10px 10px;
    border-top: 1px solid var(--border);
    gap: 6px;
  }
  .md-h1 { font-size: 19px; font-weight: 700; margin: 4px 0; }
  .md-h2 { font-size: 16.5px; font-weight: 700; margin: 4px 0; }
  .md-h3 { font-size: 14.5px; font-weight: 600; margin: 3px 0; }
  .md-h4, .md-h5, .md-h6 { font-size: 13.5px; font-weight: 600; margin: 2px 0; }
  .md-p { margin: 0; line-height: 1.5; }
  .md-list { margin: 2px 0; padding-left: 20px; }
  .md-li { margin: 2px 0; line-height: 1.45; }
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
    padding: 1px 4px;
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
    line-height: 1.45;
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
  .spec-draft-comment {
    border-left: 3px solid var(--warn-border);
  }
  .spec-quote-preview {
    font-size: 11.5px;
    padding: 3px 7px;
    margin: 4px 0;
    border-left: 2px solid var(--border-strong);
    background: var(--surface-muted);
    border-radius: 0 4px 4px 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .resolved-comment {
    opacity: 0.7;
  }
</style>
