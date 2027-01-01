<script lang="ts">
  import { ApiError, api, formatTime, isTauri } from "../lib/api";
  import { parseMarkdown, type BlockNode, type InlineNode } from "../lib/markdown";
  import { toast, toastError } from "../lib/toasts.svelte";
  import AcpChatDrawer, { type QueuedCommentRef } from "./AcpChatDrawer.svelte";
  import MermaidBlock from "./MermaidBlock.svelte";
  import type {
    AgentProfile,
    ApprovalStatus,
    PlanReviewResponse,
    PluginInfo,
    Project,
    SpecComment,
    SpecRevision,
    SubmitReviewCommentInput,
    SwarmSliceInput,
  } from "../lib/types";

  type SpecMode = "read" | "edit" | "diff";
  type CommentFilter = "open" | "resolved" | "all";

  let {
    project,
    mode = $bindable("read"),
    onProjectUpdated,
    onLoadSwarmSlices,
    onOpenCommentCountChange,
    onSpecMetaChange,
  }: {
    project: Project;
    mode?: SpecMode;
    onProjectUpdated: () => Promise<void>;
    onLoadSwarmSlices?: (slices: SwarmSliceInput[]) => void;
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
  let draftCommentQuote = $state<string | null>(null);
  let mdDocEl = $state<HTMLElement | null>(null);
  let selectionPill = $state<{
    block: BlockNode;
    quote: string;
    top: number;
    left: number;
  } | null>(null);
  let pendingComments = $state<SubmitReviewCommentInput[]>([]);
  let highlightedBlockLine = $state<number | null>(null);

  // Review agent selector / input
  let plugins = $state<PluginInfo[]>([]);
  let agentProfiles = $state<AgentProfile[]>([]);
  let reviewAgentInput = $state(project.review_agent ?? "");
  let savingReviewAgent = $state(false);

  // Review submission bar
  let reviewNote = $state("");
  let showApprovedReviewForm = $state(false);
  let hasReviewChanges = $derived(
    isDirty || pendingComments.length > 0 || Boolean(reviewNote.trim()),
  );
  let submitting = $state(false);
  let conflictMessage = $state("");
  let resolvingCommentId = $state<string | null>(null);
  let rightTab = $state<"chat" | "review">(isTauri() ? "chat" : "review");
  let chatConnected = $state(false);
  let specImageInputEl = $state<HTMLInputElement | null>(null);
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
    rightTab = "chat";
  }

  async function insertSpecImage(files: FileList | null) {
    if (!files || files.length === 0) return;
    const file = files[0];
    if (!file.type.startsWith("image/")) {
      toastError("Choose a PNG, JPEG, GIF, or WEBP image.");
      return;
    }
    try {
      const dataUrl = await new Promise<string>((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result ?? ""));
        reader.onerror = () => reject(reader.error ?? new Error("Failed to read image"));
        reader.readAsDataURL(file);
      });
      const label = (file.name || "image").replace(/[[\]]/g, "");
      const snippet = `\n\n![${label}](${dataUrl})\n`;
      draftSpec = draftSpec ? `${draftSpec.trimEnd()}${snippet}` : snippet.trimStart();
      if (mode !== "edit") mode = "edit";
      toast(`Inserted ${file.name} — save draft or review to persist.`);
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  let reviewLoadSeq = 0;
  let highlightTimer: ReturnType<typeof setTimeout> | null = null;

  $effect(() => {
    return () => {
      if (highlightTimer) clearTimeout(highlightTimer);
    };
  });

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
      if (
        c.line_start != null &&
        c.line_start >= block.lineStart &&
        c.line_start <= block.lineEnd
      ) {
        return true;
      }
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

  function openBlockComment(block: BlockNode, customQuote?: string | null) {
    if (mode !== "read") return;
    if (!customQuote && activeCommentBlock?.id === block.id) {
      activeCommentBlock = null;
      draftCommentBody = "";
      draftCommentQuote = null;
      return;
    }
    activeCommentBlock = block;
    draftCommentBody = "";
    draftCommentQuote = customQuote ?? null;
    selectionPill = null;
  }

  function handleDocMouseUp() {
    if (mode !== "read" || !mdDocEl) {
      selectionPill = null;
      return;
    }
    const sel = window.getSelection();
    const quote = sel?.toString().replace(/\s+/g, " ").trim() ?? "";
    if (!sel || sel.isCollapsed || quote.length < 2 || sel.rangeCount === 0) {
      selectionPill = null;
      return;
    }
    const range = sel.getRangeAt(0);
    const startEl =
      range.startContainer.nodeType === Node.ELEMENT_NODE
        ? (range.startContainer as HTMLElement)
        : range.startContainer.parentElement;
    const blockEl = startEl?.closest("[data-block-id]") as HTMLElement | null;
    if (!blockEl || !mdDocEl.contains(blockEl)) {
      selectionPill = null;
      return;
    }
    const blockId = blockEl.dataset.blockId;
    const block = parsedBlocks.find((b) => b.id === blockId);
    if (!block) {
      selectionPill = null;
      return;
    }
    const rect = range.getBoundingClientRect();
    const docRect = mdDocEl.getBoundingClientRect();
    const aboveTop = rect.top - docRect.top - 36;
    selectionPill = {
      block,
      quote: quote.length > 240 ? quote.slice(0, 239).trimEnd() + "…" : quote,
      top: aboveTop >= 8 ? aboveTop : rect.bottom - docRect.top + 8,
      left: Math.max(8, Math.min(docRect.width - 140, rect.left - docRect.left + rect.width / 2 - 56)),
    };
  }

  $effect(() => {
    if (!selectionPill) return;
    const dismiss = (ev: Event) => {
      if (ev.type === "keydown" && (ev as KeyboardEvent).key !== "Escape") return;
      if (ev.type === "mousedown") {
        const target = ev.target as HTMLElement | null;
        if (target?.closest(".selection-comment-pill")) return;
      }
      selectionPill = null;
    };
    window.addEventListener("keydown", dismiss);
    window.addEventListener("mousedown", dismiss);
    window.addEventListener("scroll", dismiss, true);
    return () => {
      window.removeEventListener("keydown", dismiss);
      window.removeEventListener("mousedown", dismiss);
      window.removeEventListener("scroll", dismiss, true);
    };
  });

  function addDraftComment(event: SubmitEvent) {
    event.preventDefault();
    if (!activeCommentBlock) return;
    const body = draftCommentBody.trim();
    if (!body) return;
    pendingComments = [
      ...pendingComments,
      {
        heading: activeCommentBlock.heading,
        quote: draftCommentQuote ?? (activeCommentBlock.rawText || null),
        line_start: activeCommentBlock.lineStart,
        body,
      },
    ];
    activeCommentBlock = null;
    draftCommentBody = "";
    draftCommentQuote = null;
    window.getSelection()?.removeAllRanges();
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
    if (
      status === "draft" &&
      project.approval_status === "approved" &&
      !window.confirm(
        "Saving a draft will reset this plan's approval status from Approved back to Needs review. Continue?",
      )
    ) {
      return;
    }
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
    {:else if node.type === "strike"}
      <del>{@render renderInlines(node.children)}</del>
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
    {#if block.lang.toLowerCase() === "mermaid"}
      <MermaidBlock code={block.code} />
    {:else}
      <pre class="md-pre"><code>{#if block.lang}<span class="md-code-lang">{block.lang}</span>{/if}{block.code}</code></pre>
    {/if}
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
  {:else if block.type === "table"}
    <div class="md-table-wrap">
      <table class="md-table">
        <thead>
          <tr>
            {#each block.headers as cell, cIdx (cIdx)}
              <th>{@render renderInlines(cell)}</th>
            {/each}
          </tr>
        </thead>
        <tbody>
          {#each block.rows as row, rIdx (rIdx)}
            <tr>
              {#each row as cell, cIdx (cIdx)}
                <td>{@render renderInlines(cell)}</td>
              {/each}
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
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
  <!-- Single Slim 44px Spec Toolbar (matching Designer layout) -->
  <div class="spec-toolbar">
    <div class="spec-toolbar-left">
      <div class="spec-seg" role="tablist" aria-label="Specification view mode">
        <button
          type="button"
          class="spec-seg-btn"
          role="tab"
          aria-selected={mode === "read"}
          class:active={mode === "read"}
          onclick={() => (mode = "read")}
        >
          Read
        </button>
        <button
          type="button"
          class="spec-seg-btn"
          role="tab"
          aria-selected={mode === "edit"}
          class:active={mode === "edit"}
          onclick={() => (mode = "edit")}
        >
          Edit{#if isDirty}<span class="dirty-dot" title="Unsaved edits"></span>{/if}
        </button>
        <button
          type="button"
          class="spec-seg-btn"
          role="tab"
          aria-selected={mode === "diff"}
          class:active={mode === "diff"}
          onclick={() => void enterDiffMode()}
        >
          Diff
        </button>
      </div>

      <span class="spec-toolbar-meta mono">
        v{serverVersion} · {openCommentCount} open comment{openCommentCount === 1 ? "" : "s"}
      </span>

      {#if isDirty}
        <span class="pill info">Unsaved</span>
      {/if}
    </div>

    <div class="spec-toolbar-right">
      {#if mode === "edit"}
        <input
          bind:this={specImageInputEl}
          type="file"
          accept="image/png,image/jpeg,image/gif,image/webp"
          hidden
          onchange={(e) => {
            const input = e.currentTarget as HTMLInputElement;
            void insertSpecImage(input.files);
            input.value = "";
          }}
        />
        <button
          type="button"
          class="small spec-tool-btn"
          onclick={() => specImageInputEl?.click()}
        >
          + Image
        </button>
      {/if}
      <button
        type="button"
        class="small spec-tool-btn"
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
          <!-- svelte-ignore a11y_no_static_element_interactions -->
          <div class="md-doc" bind:this={mdDocEl} onmouseup={handleDocMouseUp}>
            {#if selectionPill}
              <button
                type="button"
                class="selection-comment-pill"
                style="top: {selectionPill.top}px; left: {selectionPill.left}px;"
                onmousedown={(e) => e.preventDefault()}
                onclick={() => {
                  const p = selectionPill;
                  if (p) openBlockComment(p.block, p.quote);
                }}
              >
                + Comment
              </button>
            {/if}
            {#each parsedBlocks as block (block.id)}
              {@const blockComments = commentsForBlock(block)}
              <div class="md-row" class:has-bubbles={blockComments.length > 0}>
                <div
                  id="spec-block-L{block.lineStart}"
                  data-block-id={block.id}
                  class="md-block"
                  class:commenting={activeCommentBlock?.id === block.id}
                  class:has-comments={blockComments.length > 0}
                  class:highlighted={highlightedBlockLine === block.lineStart}
                >
                  <div class="md-block-hit">
                    <div class="md-block-inner">
                      {@render blockContent(block)}
                    </div>
                    <button
                      type="button"
                      class="md-comment-hint mono"
                      onclick={() => openBlockComment(block)}
                      title="Anchor review comment at line {block.lineStart}"
                    >
                      {#if blockComments.length > 0}
                        <span class="pill warn num" style="padding: 0 6px; font-size: 10.5px;">
                          {blockComments.length}
                        </span>
                      {/if}
                      <span>L{block.lineStart} +</span>
                    </button>
                  </div>

                  {#if activeCommentBlock?.id === block.id}
                    <form class="md-comment-popover stack" onsubmit={addDraftComment}>
                      <div class="between">
                        <span class="meta mono" style="font-size: 11px;">
                          Comment at L{block.lineStart}{#if block.heading} · {block.heading}{/if}
                        </span>
                        <button
                          type="button"
                          class="ghost small"
                          onclick={() => {
                            activeCommentBlock = null;
                            draftCommentBody = "";
                            draftCommentQuote = null;
                          }}
                        >
                          Cancel
                        </button>
                      </div>
                      {#if draftCommentQuote}
                        <div class="spec-quote-preview active-quote">
                          “{draftCommentQuote}”
                        </div>
                      {/if}
                      <textarea
                        aria-label="Inline review comment"
                        placeholder="Write feedback on this highlight (queued in Review tab)…"
                        bind:value={draftCommentBody}
                        style="min-height: 60px;"
                      ></textarea>
                      <div class="row" style="gap: 6px;">
                        <button
                          type="submit"
                          class="primary small"
                          disabled={!draftCommentBody.trim()}
                        >
                          Queue comment
                        </button>
                        <button
                          type="button"
                          class="small"
                          disabled={!draftCommentBody.trim()}
                          onclick={() => {
                            const body = draftCommentBody.trim();
                            if (!body || !activeCommentBlock) return;
                            sendCommentToChat({
                              line_start: activeCommentBlock.lineStart,
                              heading: activeCommentBlock.heading,
                              quote: draftCommentQuote ?? (activeCommentBlock.rawText || null),
                              body,
                            });
                            activeCommentBlock = null;
                            draftCommentBody = "";
                            draftCommentQuote = null;
                            window.getSelection()?.removeAllRanges();
                          }}
                        >
                          Send to chat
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
                        {#if bc.quote}
                          <blockquote class="md-bubble-quote">{bc.quote}</blockquote>
                        {/if}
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

    <!-- Right Sticky Sidebar: Tabbed Chat | Review (zero vertical stacking) -->
    <aside class="spec-review-rail">
      <div class="rail-tabs" role="tablist" aria-label="Sidebar panel">
        <button
          type="button"
          class="rail-tab"
          role="tab"
          aria-selected={rightTab === "chat"}
          class:active={rightTab === "chat"}
          title={chatConnected ? "Chat (agent connected)" : "Chat (agent disconnected)"}
          onclick={() => (rightTab = "chat")}
        >
          <span class="chat-live-dot" class:connected={chatConnected} aria-hidden="true"></span>
          Chat
          {#if queuedChatComments.length > 0}
            <span class="rail-tab-badge mono">{queuedChatComments.length}</span>
          {/if}
        </button>
        <button
          type="button"
          class="rail-tab"
          role="tab"
          aria-selected={rightTab === "review"}
          class:active={rightTab === "review"}
          onclick={() => (rightTab = "review")}
        >
          Review
          {#if openCommentCount + pendingComments.length > 0}
            <span class="rail-tab-badge mono">{openCommentCount + pendingComments.length}</span>
          {/if}
        </button>
      </div>

      <div style={rightTab === "chat" ? "display: flex; flex: 1; min-height: 0; flex-direction: column;" : "display: none;"}>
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
          {onLoadSwarmSlices}
          onConnectionChange={(connected) => (chatConnected = connected)}
        />
      </div>
      {#if rightTab !== "chat"}
      <!-- Review agent assignment (inline flat row) -->
      <label class="review-agent-row">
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

      <!-- Atomic Submit Review Card -->
      {#if project.approval_status === "approved" && !hasReviewChanges && !showApprovedReviewForm}
        <div class="spec-submit-card spec-approved-row panel">
          <span class="spec-approved-label">
            <span class="pill approved">Approved</span>
            <span class="mono meta" style="font-size: 11.5px;">· v{baseSpecVersion}</span>
          </span>
          <button
            type="button"
            class="small"
            onclick={() => (showApprovedReviewForm = true)}
          >
            Reopen review
          </button>
        </div>
      {:else}
      <div class="spec-submit-card panel stack">
        <div class="between">
          <h3 class="rail-card-title">Submit Review</h3>
          <div class="row" style="gap: 6px; align-items: center;">
            <span class="pill mono">base v{baseSpecVersion}</span>
            {#if project.approval_status === "approved" && !hasReviewChanges}
              <button
                type="button"
                class="ghost small"
                style="padding: 1px 6px; font-size: 11px;"
                onclick={() => (showApprovedReviewForm = false)}
              >
                Collapse
              </button>
            {/if}
          </div>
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
            disabled={submitting || (project.approval_status === "approved" && !isDirty && pendingComments.length === 0)}
            title={project.approval_status === "approved" && !isDirty && pendingComments.length === 0
              ? `Version v${project.spec_version} is already approved. Edit the spec or add comments to re-approve.`
              : "Approve this spec version"}
            onclick={() => void submitReview("approved")}
          >
            {project.approval_status === "approved" && !isDirty && pendingComments.length === 0
              ? "Approved"
              : "Approve"}
          </button>
          <button
            type="button"
            class="warn small submit-btn"
            disabled={submitting ||
              (project.approval_status === "changes_requested" && !hasReviewChanges)}
            title={project.approval_status === "changes_requested" && !hasReviewChanges
              ? "Changes are already requested on this spec. Edit the spec, add comments, or write a note to submit another request."
              : "Request changes on this spec"}
            onclick={() => void submitReview("changes_requested")}
          >
            Request changes
          </button>
          <button
            type="button"
            class="small submit-btn"
            disabled={submitting || !hasReviewChanges}
            title={!hasReviewChanges
              ? "Edit the spec, add comments, or write a note before saving a draft."
              : project.approval_status === "approved"
                ? "Save edits or comments as a draft (resets approval status back to Needs review)"
                : "Save edits, comments, or note as a draft"}
            onclick={() => void submitReview("draft")}
          >
            Save draft
          </button>
        </div>
      </div>
      {/if}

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
          {#if comments.length > 0}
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
          {/if}
        </div>

        {#if loadingReviews && comments.length === 0}
          <p class="meta" style="margin: 0;">Loading comments…</p>
        {:else if comments.length === 0}
          <p class="meta" style="margin: 0;">
            No comments yet — highlight text to comment.
          </p>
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
      {/if}
    </aside>
  </div>
</div>

<style>
  .spec-shell {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .spec-toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    min-height: 44px;
    padding: 0 14px;
    background: var(--surface, #fff);
    border: 1px solid var(--border, rgba(23, 23, 26, 0.09));
    border-radius: 10px;
  }
  .spec-toolbar-left,
  .spec-toolbar-right {
    display: flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
  }
  .spec-toolbar-meta {
    font-size: 11.5px;
    color: var(--text-muted, #565862);
    white-space: nowrap;
  }
  .spec-seg {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    padding: 2px;
    border-radius: 7px;
    background: var(--surface-muted, #f1efe9);
  }
  .spec-seg-btn {
    border: 0;
    box-shadow: none;
    background: transparent;
    padding: 4px 11px;
    border-radius: 5px;
    font-size: 12px;
    font-weight: 500;
    color: var(--text-muted, #565862);
    display: inline-flex;
    align-items: center;
    gap: 5px;
    cursor: pointer;
  }
  .spec-seg-btn.active {
    background: var(--surface, #fff);
    color: var(--text, #17171a);
    font-weight: 600;
    box-shadow: 0 1px 2px rgba(17, 19, 24, 0.06);
  }
  .spec-tool-btn {
    font-size: 11.5px;
    padding: 4px 10px;
  }
  .chat-live-dot {
    width: 6px;
    height: 6px;
    border-radius: 999px;
    background: var(--text-muted, #565862);
    opacity: 0.45;
    display: inline-block;
  }
  .chat-live-dot.connected {
    background: var(--ok-text, #157539);
    opacity: 1;
  }

  .rail-tabs {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 4px;
    padding: 3px;
    border-radius: 8px;
    background: var(--surface-pill, #e6e3db);
  }
  .rail-tab {
    border: 0;
    box-shadow: none;
    background: transparent;
    padding: 5px 10px;
    border-radius: 6px;
    font-size: 12px;
    font-weight: 500;
    color: var(--text-secondary, #484951);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 6px;
    cursor: pointer;
  }
  .rail-tab.active {
    background: var(--surface, #fff);
    color: var(--text, #17171a);
    font-weight: 600;
    box-shadow: 0 1px 2px rgba(17, 19, 24, 0.06);
  }
  .rail-tab-badge {
    font-size: 10px;
    padding: 0 5px;
    border-radius: 999px;
    background: var(--tab-badge-active-bg, rgba(197, 51, 40, 0.12));
    color: var(--tab-badge-active-fg, #a9261c);
    font-weight: 600;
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
  .review-agent-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 0 2px;
  }
  .review-agent-label {
    font-size: 11.5px;
    font-weight: 500;
    color: var(--text-secondary);
    white-space: nowrap;
  }
  .review-agent-input {
    flex: 1 1 auto;
    max-width: 220px;
    min-width: 110px;
    padding: 4px 8px;
    font-size: 12px;
    border-radius: 6px;
    border: 1px solid var(--border);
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

  .md-table-wrap {
    margin: 4px 0;
    overflow-x: auto;
    border: 1px solid var(--border-strong, rgba(23, 23, 26, 0.16));
    border-radius: 8px;
  }
  .md-table {
    width: 100%;
    border-collapse: collapse;
    font-size: 12.5px;
    line-height: 1.45;
  }
  .md-table th,
  .md-table td {
    padding: 7px 11px;
    text-align: left;
    vertical-align: top;
    border-bottom: 1px solid var(--border, rgba(23, 23, 26, 0.09));
  }
  .md-table th {
    font-weight: 600;
    background: var(--surface-muted, #f1efe9);
    color: var(--text, #17171a);
    white-space: nowrap;
  }
  .md-table tbody tr:last-child td {
    border-bottom: 0;
  }
  .md-table tbody tr:hover td {
    background: var(--subnav-bg, #faf9f5);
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
  .spec-approved-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 8px 12px;
  }
  .spec-approved-label {
    display: inline-flex;
    align-items: center;
    gap: 6px;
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
  .md-doc {
    position: relative;
  }
  .selection-comment-pill {
    position: absolute;
    z-index: 20;
    padding: 5px 11px;
    border-radius: 999px;
    border: 1px solid var(--brand-border, rgba(197, 51, 40, 0.35));
    background: var(--accent, #17171a);
    color: var(--accent-fg, #fff);
    font-size: 11.5px;
    font-weight: 600;
    box-shadow: var(--shadow-md);
    cursor: pointer;
    white-space: nowrap;
  }
  .selection-comment-pill:hover {
    background: var(--brand, #c53328);
  }
  .spec-quote-preview.active-quote {
    padding: 5px 9px;
    border-radius: 5px;
    border-left: 3px solid #c46a0c;
    background: var(--warn-bg, #fef7ea);
    color: var(--text, #17171a);
    font-size: 12px;
    line-height: 1.4;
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
    font-weight: 400;
    border-radius: 6px;
    user-select: text;
    -webkit-user-select: text;
  }
  .md-block-hit:hover {
    background: var(--surface-muted);
  }
  .md-block-inner {
    flex: 1;
    min-width: 0;
  }
  .md-bubble-quote {
    margin: 0 0 6px;
    padding: 3px 7px;
    border-left: 2px solid var(--warn-border, #c46a0c);
    background: var(--warn-bg, rgba(196, 106, 12, 0.08));
    border-radius: 3px;
    font-size: 11px;
    color: var(--text-secondary);
    line-height: 1.35;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }
  .md-comment-hint {
    opacity: 0;
    font-size: 11px;
    color: var(--text-secondary);
    white-space: nowrap;
    flex: none;
    padding: 4px 8px;
    min-height: 24px;
    border: 1px solid transparent;
    background: transparent;
    box-shadow: none;
    border-radius: 5px;
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    gap: 5px;
    transition: opacity 120ms var(--ease-out), color 120ms var(--ease-out), background-color 120ms var(--ease-out), border-color 120ms var(--ease-out);
  }
  .md-comment-hint:hover {
    background: var(--surface-hover, #e9e6de);
    border-color: var(--border-strong);
  }
  .md-block-hit:hover .md-comment-hint,
  .md-block-hit:focus-within .md-comment-hint,
  .md-block.has-comments .md-comment-hint,
  .md-block.commenting .md-comment-hint {
    opacity: 0.9;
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
