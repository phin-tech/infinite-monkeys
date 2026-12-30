<script lang="ts">
  import { api, getServerUrl, getToken } from "../lib/api";
  import { toastError } from "../lib/toasts.svelte";
  import type { AgentProfile, AgentType, Project } from "../lib/types";
  import MarkdownBody from "./MarkdownBody.svelte";

  export interface QueuedCommentRef {
    id?: string;
    line_start?: number | null;
    heading?: string | null;
    quote?: string | null;
    body: string;
  }

  interface TauriInternals {
    invoke: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
  }

  interface AcpEventItem {
    seq: number;
    kind: string;
    payload: Record<string, unknown>;
  }

  interface AcpStatusSnapshot {
    running: boolean;
    connected: boolean;
    pid: number | null;
    session_id: string | null;
    profile_id: string | null;
    agent_bin: string | null;
    cwd: string | null;
    last_error: string | null;
    next_seq: number;
  }

  interface PermissionOption {
    optionId: string;
    name: string;
    kind?: string;
  }

  interface ChatEntry {
    id: string;
    role: "user" | "agent" | "tool" | "error" | "permission";
    text: string;
    toolName?: string;
    toolStatus?: string;
    images?: { name: string; previewUrl: string }[];
    requestId?: unknown;
    options?: PermissionOption[];
    resolved?: boolean;
  }

  interface PendingImage {
    name: string;
    mimeType: string;
    dataBase64: string;
    previewUrl: string;
  }

  let {
    project,
    queuedComments = [],
    onRemoveQueuedComment,
    onClearQueuedComments,
    onSpecMaybeChanged,
    onClose,
  }: {
    project: Project;
    queuedComments?: QueuedCommentRef[];
    onRemoveQueuedComment?: (index: number) => void;
    onClearQueuedComments?: () => void;
    onSpecMaybeChanged: () => void | Promise<void>;
    onClose: () => void;
  } = $props();

  function getInvoke(): TauriInternals["invoke"] | null {
    if (typeof window === "undefined") return null;
    const win = window as unknown as { __TAURI_INTERNALS__?: TauriInternals };
    return win.__TAURI_INTERNALS__?.invoke?.bind(win.__TAURI_INTERNALS__) ?? null;
  }

  const invoke = getInvoke();
  const isDesktop = invoke !== null;

  let profiles = $state<AgentProfile[]>([]);
  let agentTypes = $state<AgentType[]>([]);
  let selectedProfileId = $state("");
  let configError = $state("");

  let status = $state<AcpStatusSnapshot>({
    running: false,
    connected: false,
    pid: null,
    session_id: null,
    profile_id: null,
    agent_bin: null,
    cwd: null,
    last_error: null,
    next_seq: 1,
  });

  let entries = $state<ChatEntry[]>([]);
  let promptDraft = $state("");
  let pendingImages = $state<PendingImage[]>([]);
  let sending = $state(false);
  let connecting = $state(false);
  let lastSeq = $state(0);
  let streamingEntryId = $state<string | null>(null);
  let threadEl = $state<HTMLElement | null>(null);
  let fileInputEl = $state<HTMLInputElement | null>(null);
  let entrySeq = 0;

  function nextEntryId(prefix: string): string {
    return `${prefix}-${++entrySeq}`;
  }

  function scrollBottom() {
    queueMicrotask(() => {
      if (threadEl) threadEl.scrollTop = threadEl.scrollHeight;
    });
  }

  let selectedProfile = $derived(
    profiles.find((p) => p.id === selectedProfileId) ?? null,
  );

  let selectedAgentType = $derived.by(() => {
    const p = selectedProfile;
    if (!p) return null;
    return agentTypes.find((t) => t.id === p.agent || t.bin === p.agent) ?? null;
  });

  function buildLaunchArgs(profile: AgentProfile, agentType: AgentType): string[] {
    const args: string[] = [...(agentType.subcommand ?? [])];
    if (profile.model && agentType.model_flag) {
      args.push(agentType.model_flag, profile.model);
    }
    if (profile.permission_mode === "ask") {
      args.push(...(agentType.ask_args ?? []));
    } else if (profile.permission_mode === "auto_edit") {
      args.push(...(agentType.auto_edit_args ?? []));
    } else if (profile.permission_mode === "yolo") {
      args.push(...(agentType.yolo_args ?? []));
    }
    if (profile.sandbox === "off") {
      args.push(...(agentType.sandbox_off_args ?? []));
    }
    if (profile.effort && agentType.effort_flag) {
      args.push(agentType.effort_flag, profile.effort);
    }
    args.push(...(agentType.extra_args ?? []));
    return args;
  }

  async function loadConfig() {
    configError = "";
    try {
      const [pRes, tRes] = await Promise.all([
        api<AgentProfile[]>("GET", "/agent-profiles"),
        api<AgentType[]>("GET", "/agent-types"),
      ]);
      profiles = Array.isArray(pRes) ? pRes : [];
      agentTypes = Array.isArray(tRes) ? tRes : [];
      if (!selectedProfileId) {
        const preferred =
          profiles.find((p) => p.id === project.review_agent) ??
          profiles.find((p) => p.is_default_review || p.default_roles?.includes("plan_review")) ??
          profiles[0];
        if (preferred) {
          selectedProfileId = preferred.id;
        }
      }
      if (profiles.length === 0) {
        configError =
          "No agent profiles configured. Add an agent type and profile in Settings first.";
      }
    } catch (err) {
      configError = `Could not load agent config: ${err instanceof Error ? err.message : String(err)}`;
    }
  }

  function applyEvent(ev: AcpEventItem) {
    const p = ev.payload ?? {};
    if (ev.kind === "session_ready") {
      status = {
        ...status,
        connected: true,
        session_id: typeof p.session_id === "string" ? p.session_id : status.session_id,
      };
      connecting = false;
      return;
    }
    if (ev.kind === "update") {
      const sessionUpdate = typeof p.sessionUpdate === "string" ? p.sessionUpdate : "";
      if (sessionUpdate === "agent_message_chunk") {
        const content = p.content as { type?: string; text?: string } | undefined;
        const delta = typeof content?.text === "string" ? content.text : "";
        if (!delta) return;
        if (streamingEntryId) {
          entries = entries.map((e) =>
            e.id === streamingEntryId ? { ...e, text: e.text + delta } : e,
          );
        } else {
          const id = nextEntryId("agent");
          streamingEntryId = id;
          entries = [...entries, { id, role: "agent", text: delta }];
        }
        scrollBottom();
        return;
      }
      if (sessionUpdate === "tool_call" || sessionUpdate === "tool_call_update") {
        const rawTitle =
          typeof p.title === "string"
            ? p.title
            : typeof p.toolCallId === "string"
              ? p.toolCallId
              : "tool_call";
        const toolStatus = typeof p.status === "string" ? p.status : "running";
        const callId = typeof p.toolCallId === "string" ? p.toolCallId : nextEntryId("tool");
        const existing = entries.find((e) => e.id === `tool-${callId}`);
        if (existing) {
          entries = entries.map((e) =>
            e.id === `tool-${callId}`
              ? { ...e, toolName: rawTitle || e.toolName, toolStatus }
              : e,
          );
        } else {
          streamingEntryId = null;
          entries = [
            ...entries,
            {
              id: `tool-${callId}`,
              role: "tool",
              text: "",
              toolName: rawTitle,
              toolStatus,
            },
          ];
        }
        if (
          toolStatus === "completed" &&
          /submit_plan_spec|resolve_spec_comment|add_plan_steps/.test(rawTitle)
        ) {
          void onSpecMaybeChanged();
        }
        scrollBottom();
      }
      return;
    }
    if (ev.kind === "permission_request") {
      const params = (p.params ?? {}) as {
        toolCall?: { title?: string };
        options?: PermissionOption[];
      };
      const label = params.toolCall?.title || "Allow tool call?";
      const opts = Array.isArray(params.options) ? params.options : [];
      streamingEntryId = null;
      entries = [
        ...entries,
        {
          id: nextEntryId("perm"),
          role: "permission",
          text: label,
          requestId: p.request_id,
          options: opts,
          resolved: false,
        },
      ];
      scrollBottom();
      return;
    }
    if (ev.kind === "turn_end") {
      streamingEntryId = null;
      sending = false;
      void onSpecMaybeChanged();
      scrollBottom();
      return;
    }
    if (ev.kind === "error") {
      streamingEntryId = null;
      sending = false;
      connecting = false;
      const msg = typeof p.message === "string" ? p.message : "ACP error";
      entries = [...entries, { id: nextEntryId("err"), role: "error", text: msg }];
      scrollBottom();
      return;
    }
    if (ev.kind === "exited") {
      streamingEntryId = null;
      sending = false;
      connecting = false;
      status = { ...status, running: false, connected: false, session_id: null };
    }
  }

  async function pollAcp() {
    if (!invoke) return;
    try {
      const snap = await invoke<AcpStatusSnapshot>("acp_session_status");
      status = snap;
      const newEvents = await invoke<AcpEventItem[]>("acp_read_events", {
        afterSeq: lastSeq,
      });
      if (newEvents.length > 0) {
        for (const ev of newEvents) {
          lastSeq = Math.max(lastSeq, ev.seq);
          applyEvent(ev);
        }
      }
    } catch {
      // Ignore transient poll errors.
    }
  }

  async function connectSession() {
    if (!invoke) {
      configError = "ACP chat is available in the Infinite Monkeys desktop app (Tauri).";
      return;
    }
    configError = "";
    const profile = selectedProfile;
    if (!profile) {
      configError = "Select an agent profile configured in Settings.";
      return;
    }
    const agentType = selectedAgentType;
    if (!agentType) {
      configError = `Agent type "${profile.agent}" was not found. Configure it in Settings.`;
      return;
    }
    if (!project.repo || !project.repo.trim()) {
      configError = "Set a repository path on this plan before starting an ACP session.";
      return;
    }

    connecting = true;
    entries = [];
    streamingEntryId = null;
    lastSeq = 0;

    try {
      const base = getServerUrl() || "http://127.0.0.1:8088";
      const mcpUrl = `${base.replace(/\/+$/, "")}/mcp`;
      const mcpToken = getToken() || null;
      const snap = await invoke<AcpStatusSnapshot>("acp_start_session", {
        req: {
          bin: agentType.bin,
          args: buildLaunchArgs(profile, agentType),
          cwd: project.repo.trim(),
          mcp_url: mcpUrl,
          mcp_token: mcpToken,
          profile_id: profile.id,
        },
      });
      status = snap;
    } catch (err) {
      connecting = false;
      configError = err instanceof Error ? err.message : String(err);
    }
  }

  async function stopSession() {
    if (!invoke) return;
    try {
      status = await invoke<AcpStatusSnapshot>("acp_stop_session");
      sending = false;
      connecting = false;
      streamingEntryId = null;
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handlePermission(entry: ChatEntry, optionId: string | null, cancelled: boolean) {
    if (!invoke) return;
    try {
      await invoke("acp_respond_permission", {
        req: {
          request_id: entry.requestId,
          option_id: optionId,
          cancelled,
        },
      });
      entries = entries.map((e) =>
        e.id === entry.id
          ? {
              ...e,
              resolved: true,
              toolStatus: cancelled ? "skipped" : "allowed",
            }
          : e,
      );
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  async function addImageFiles(files: FileList | File[]) {
    for (const file of Array.from(files)) {
      if (!file.type.startsWith("image/")) continue;
      const dataUrl = await new Promise<string>((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result ?? ""));
        reader.onerror = () => reject(reader.error ?? new Error("Failed to read image"));
        reader.readAsDataURL(file);
      });
      const comma = dataUrl.indexOf(",");
      if (comma === -1) continue;
      pendingImages = [
        ...pendingImages,
        {
          name: file.name || "pasted-image.png",
          mimeType: file.type,
          dataBase64: dataUrl.slice(comma + 1),
          previewUrl: dataUrl,
        },
      ];
    }
  }

  function handlePaste(e: ClipboardEvent) {
    const items = e.clipboardData?.items;
    if (!items) return;
    const files: File[] = [];
    for (const item of Array.from(items)) {
      if (item.type.startsWith("image/")) {
        const f = item.getAsFile();
        if (f) files.push(f);
      }
    }
    if (files.length > 0) {
      void addImageFiles(files);
    }
  }

  function buildPromptText(): string {
    const parts: string[] = [
      `Project: ${project.id} (${project.name}), spec_version: ${project.spec_version ?? 1}.`,
      "Use the attached infinite-monkeys MCP tools (`show_project`, `get_plan_review`, `submit_plan_spec`, `resolve_spec_comment`, `add_plan_steps`) to inspect and update this plan directly.",
    ];
    if (queuedComments.length > 0) {
      parts.push("Review comments to address:");
      for (const c of queuedComments) {
        const loc = [
          c.line_start != null ? `L${c.line_start}` : null,
          c.heading ? `"${c.heading}"` : null,
          c.id ? c.id : null,
        ]
          .filter(Boolean)
          .join(" · ");
        parts.push(`- ${loc ? `[${loc}] ` : ""}${c.body}${c.quote ? ` (quote: "${c.quote}")` : ""}`);
      }
    }
    if (promptDraft.trim()) {
      parts.push(promptDraft.trim());
    } else if (queuedComments.length > 0) {
      parts.push("Please revise the spec to address these comments and summarize what changed.");
    }
    return parts.join("\n\n");
  }

  async function sendPrompt() {
    if (!invoke || !status.connected) return;
    if (!promptDraft.trim() && queuedComments.length === 0 && pendingImages.length === 0) {
      return;
    }
    const displayText =
      promptDraft.trim() ||
      (queuedComments.length > 0
        ? `Address ${queuedComments.length} spec comment${queuedComments.length === 1 ? "" : "s"}.`
        : "(image attached)");
    const attachedPreview = pendingImages.map((img) => ({
      name: img.name,
      previewUrl: img.previewUrl,
    }));
    const payloadImages = pendingImages.map((img) => ({
      mime_type: img.mimeType,
      data_base64: img.dataBase64,
    }));
    const fullText = buildPromptText();

    entries = [
      ...entries,
      {
        id: nextEntryId("user"),
        role: "user",
        text: displayText,
        images: attachedPreview,
      },
    ];
    promptDraft = "";
    pendingImages = [];
    onClearQueuedComments?.();
    sending = true;
    streamingEntryId = null;
    scrollBottom();

    try {
      await invoke("acp_send_prompt", {
        req: {
          text: fullText,
          images: payloadImages,
        },
      });
    } catch (err) {
      sending = false;
      entries = [
        ...entries,
        {
          id: nextEntryId("err"),
          role: "error",
          text: err instanceof Error ? err.message : String(err),
        },
      ];
    }
  }

  function handleComposerKeydown(e: KeyboardEvent) {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      void sendPrompt();
    }
  }

  $effect(() => {
    void loadConfig();
    if (!invoke) return;
    void pollAcp();
    const timer = setInterval(() => void pollAcp(), 250);
    return () => clearInterval(timer);
  });
</script>

<aside class="acp-drawer" aria-label="ACP Spec Agent Chat">
  <header class="acp-header">
    <div class="acp-header-left">
      <span class="status-dot" class:connected={status.connected} class:busy={connecting || sending}></span>
      <select
        class="acp-profile-select"
        aria-label="Agent profile"
        bind:value={selectedProfileId}
        disabled={connecting || status.connected}
      >
        {#if profiles.length === 0}
          <option value="">No profiles</option>
        {:else}
          {#each profiles as p (p.id)}
            <option value={p.id}>{p.label} · {p.agent}</option>
          {/each}
        {/if}
      </select>
    </div>

    <div class="acp-header-actions">
      {#if isDesktop}
        {#if status.running}
          <button type="button" class="ghost small" onclick={() => void stopSession()}>
            Stop
          </button>
        {:else}
          <button
            type="button"
            class="primary small"
            disabled={connecting || !selectedProfile}
            onclick={() => void connectSession()}
          >
            {connecting ? "Starting…" : "Connect"}
          </button>
        {/if}
      {/if}
      <button type="button" class="ghost small" aria-label="Close chat" onclick={onClose}>
        ×
      </button>
    </div>
  </header>

  {#if !isDesktop}
    <div class="acp-notice">
      ACP stdio chat runs inside the Infinite Monkeys desktop app (Tauri). In the browser, connect any MCP agent to <code>/mcp</code>.
    </div>
  {/if}

  {#if configError}
    <div class="acp-error" role="alert">{configError}</div>
  {/if}

  <div class="acp-thread" bind:this={threadEl}>
    {#if entries.length === 0}
      <div class="acp-empty">
        <p class="acp-empty-title">Iterate on {project.id} with an agent</p>
        <p class="meta">
          Connect a configured profile from <strong>Settings</strong> to inspect <code>{project.repo || "repo"}</code>, revise the spec over MCP, and address margin comments together.
        </p>
      </div>
    {:else}
      {#each entries as entry (entry.id)}
        {#if entry.role === "user"}
          <div class="acp-msg user">
            <span class="acp-msg-author">You</span>
            <p class="acp-msg-text">{entry.text}</p>
            {#if entry.images && entry.images.length > 0}
              <div class="acp-msg-images">
                {#each entry.images as img, idx (idx)}
                  <span class="acp-img-chip mono">{img.name}</span>
                {/each}
              </div>
            {/if}
          </div>
        {:else if entry.role === "agent"}
          <div class="acp-msg agent">
            <span class="acp-msg-author">{selectedProfile?.agent || "agent"}</span>
            <MarkdownBody source={entry.text} />
          </div>
        {:else if entry.role === "tool"}
          <div class="acp-tool-row mono">
            <span class="acp-tool-name">{entry.toolName}</span>
            <span class="acp-tool-status" class:done={entry.toolStatus === "completed"}>
              {entry.toolStatus || "running"}
            </span>
          </div>
        {:else if entry.role === "permission"}
          <div class="acp-perm-card">
            <div class="acp-perm-head">
              <strong>Allow tool call?</strong>
              <span class="mono acp-perm-tag">{entry.resolved ? entry.toolStatus : "pending"}</span>
            </div>
            <div class="acp-perm-body mono">{entry.text}</div>
            {#if !entry.resolved}
              <div class="acp-perm-actions">
                {#if entry.options && entry.options.length > 0}
                  {#each entry.options as opt (opt.optionId)}
                    <button
                      type="button"
                      class={opt.kind?.includes("reject") ? "small" : "primary small"}
                      onclick={() => void handlePermission(entry, opt.optionId, false)}
                    >
                      {opt.name}
                    </button>
                  {/each}
                {:else}
                  <button
                    type="button"
                    class="small"
                    onclick={() => void handlePermission(entry, null, true)}
                  >
                    Skip
                  </button>
                {/if}
              </div>
            {/if}
          </div>
        {:else if entry.role === "error"}
          <div class="acp-error">{entry.text}</div>
        {/if}
      {/each}
    {/if}
  </div>

  <footer class="acp-composer">
    {#if queuedComments.length > 0}
      <div class="acp-context-bar">
        <span class="mono">
          {queuedComments.length} comment{queuedComments.length === 1 ? "" : "s"} attached
        </span>
        <button
          type="button"
          class="ghost small"
          onclick={() => onClearQueuedComments?.()}
        >
          Clear
        </button>
      </div>
      <div class="acp-context-list">
        {#each queuedComments as qc, idx (idx)}
          <div class="acp-context-item">
            <span class="mono acp-context-loc">
              {#if qc.line_start != null}L{qc.line_start}{:else}note{/if}
            </span>
            <span class="acp-context-body">{qc.body}</span>
            <button
              type="button"
              class="ghost small"
              aria-label="Detach comment"
              onclick={() => onRemoveQueuedComment?.(idx)}
            >
              ×
            </button>
          </div>
        {/each}
      </div>
    {/if}

    {#if pendingImages.length > 0}
      <div class="acp-msg-images">
        {#each pendingImages as img, idx (idx)}
          <span class="acp-img-chip mono">
            {img.name}
            <button
              type="button"
              class="chip-remove"
              aria-label="Remove image"
              onclick={() => (pendingImages = pendingImages.filter((_, i) => i !== idx))}
            >
              ×
            </button>
          </span>
        {/each}
      </div>
    {/if}

    <textarea
      class="acp-input"
      aria-label="Message ACP agent"
      placeholder={status.connected
        ? "Message agent, paste an image, or send margin comments…"
        : "Connect an agent above to start chatting…"}
      bind:value={promptDraft}
      onpaste={handlePaste}
      onkeydown={handleComposerKeydown}
      disabled={!status.connected}
    ></textarea>

    <div class="acp-composer-controls">
      <div class="row" style="gap: 6px;">
        <input
          bind:this={fileInputEl}
          type="file"
          accept="image/png,image/jpeg,image/gif,image/webp"
          multiple
          hidden
          onchange={(e) => {
            const input = e.currentTarget as HTMLInputElement;
            if (input.files) void addImageFiles(input.files);
            input.value = "";
          }}
        />
        <button
          type="button"
          class="small"
          disabled={!status.connected}
          onclick={() => fileInputEl?.click()}
        >
          Attach
        </button>
        {#if sending}
          <button type="button" class="small" onclick={() => invoke?.("acp_cancel")}>
            Cancel
          </button>
        {/if}
      </div>
      <button
        type="button"
        class="primary small send-btn"
        disabled={!status.connected || sending}
        onclick={() => void sendPrompt()}
      >
        Send
      </button>
    </div>
  </footer>
</aside>

<style>
  .acp-drawer {
    display: flex;
    flex-direction: column;
    min-height: 520px;
    max-height: calc(100vh - 180px);
    background: var(--subnav-bg, #faf9f5);
    border: 1px solid var(--border-strong, rgba(23, 23, 26, 0.14));
    border-radius: 10px;
    overflow: hidden;
  }

  .acp-header {
    height: 44px;
    padding: 0 10px 0 12px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    background: var(--surface, #fff);
    border-bottom: 1px solid var(--border, rgba(23, 23, 26, 0.09));
    flex-shrink: 0;
  }

  .acp-header-left {
    display: flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
    flex: 1;
  }

  .acp-header-actions {
    display: flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }

  .status-dot {
    width: 7px;
    height: 7px;
    border-radius: 999px;
    background: var(--text-muted, #565862);
    opacity: 0.45;
    flex-shrink: 0;
  }
  .status-dot.connected {
    background: var(--ok-text, #157539);
    opacity: 1;
  }
  .status-dot.busy {
    background: var(--warn-text, #c46a0c);
    opacity: 1;
  }

  .acp-profile-select {
    min-width: 0;
    flex: 1;
    font-size: 12px;
    font-weight: 600;
    padding: 3px 6px;
    border: 1px solid transparent;
    border-radius: 6px;
    background: transparent;
    color: var(--text, #17171a);
  }
  .acp-profile-select:hover:not(:disabled) {
    background: var(--surface-muted, #f1efe9);
  }

  .acp-notice,
  .acp-error {
    margin: 8px 12px 0;
    padding: 8px 10px;
    border-radius: 7px;
    font-size: 11.5px;
    line-height: 1.4;
  }
  .acp-notice {
    background: var(--surface-muted, #f1efe9);
    color: var(--text-secondary, #484951);
  }
  .acp-error {
    background: var(--danger-bg, #fdf1f0);
    color: var(--danger-text, #b8221e);
    border: 1px solid var(--danger-border, rgba(184, 34, 30, 0.25));
  }

  .acp-thread {
    flex: 1;
    overflow-y: auto;
    padding: 12px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .acp-empty {
    padding: 20px 8px;
    text-align: center;
  }
  .acp-empty-title {
    margin: 0 0 6px;
    font-size: 13px;
    font-weight: 600;
    color: var(--text, #17171a);
  }

  .acp-msg {
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 12.5px;
    line-height: 1.45;
  }
  .acp-msg.user {
    background: var(--surface, #fff);
    border: 1px solid var(--border, rgba(23, 23, 26, 0.1));
    border-radius: 9px;
    padding: 9px 11px;
  }
  .acp-msg.agent {
    padding: 0 2px;
  }
  .acp-msg-author {
    font-size: 10.5px;
    font-weight: 600;
    color: var(--text-muted, #565862);
  }
  .acp-msg-text {
    margin: 0;
    white-space: pre-wrap;
    color: var(--text, #17171a);
  }

  .acp-tool-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 6px 9px;
    border-radius: 7px;
    background: var(--surface-muted, #f1efe9);
    font-size: 10.5px;
    color: var(--text-secondary, #484951);
  }
  .acp-tool-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .acp-tool-status {
    flex-shrink: 0;
    color: var(--warn-text, #944808);
  }
  .acp-tool-status.done {
    color: var(--ok-text, #157539);
  }

  .acp-perm-card {
    background: var(--surface, #fff);
    border: 1px solid var(--warn-border, rgba(180, 83, 9, 0.35));
    border-radius: 9px;
    padding: 10px 11px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .acp-perm-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    font-size: 12px;
  }
  .acp-perm-tag {
    font-size: 10px;
    color: var(--warn-text, #944808);
  }
  .acp-perm-body {
    padding: 6px 8px;
    border-radius: 6px;
    background: var(--bg, #f6f5f0);
    font-size: 11px;
    word-break: break-word;
  }
  .acp-perm-actions {
    display: flex;
    gap: 6px;
    flex-wrap: wrap;
  }

  .acp-composer {
    padding: 10px 12px 12px;
    background: var(--surface, #fff);
    border-top: 1px solid var(--border, rgba(23, 23, 26, 0.09));
    display: flex;
    flex-direction: column;
    gap: 8px;
    flex-shrink: 0;
  }

  .acp-context-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 4px 8px;
    border-radius: 6px;
    background: var(--surface-muted, #f1efe9);
    font-size: 10.5px;
    color: var(--text-secondary, #484951);
  }

  .acp-context-list {
    display: flex;
    flex-direction: column;
    gap: 4px;
    max-height: 90px;
    overflow-y: auto;
  }

  .acp-context-item {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 4px 6px;
    border-radius: 5px;
    background: var(--bg, #f6f5f0);
    font-size: 11px;
  }
  .acp-context-loc {
    font-size: 10px;
    color: var(--info-text, #1c50b8);
    flex-shrink: 0;
  }
  .acp-context-body {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .acp-msg-images {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .acp-img-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 3px 7px;
    border-radius: 5px;
    background: var(--surface-muted, #f1efe9);
    font-size: 10px;
    color: var(--text-secondary, #484951);
  }
  .chip-remove {
    border: 0;
    background: transparent;
    padding: 0 2px;
    cursor: pointer;
    color: inherit;
    font-size: 12px;
    line-height: 1;
  }

  .acp-input {
    width: 100%;
    min-height: 60px;
    resize: vertical;
    font-size: 12.5px;
    padding: 8px 10px;
    border-radius: 7px;
    border: 1px solid var(--border-strong, rgba(23, 23, 26, 0.16));
    background: var(--subnav-bg, #faf9f5);
    color: var(--text, #17171a);
  }

  .acp-composer-controls {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .send-btn {
    background: var(--brand, #c53328);
    border-color: var(--brand, #c53328);
    color: #fff;
  }
</style>
