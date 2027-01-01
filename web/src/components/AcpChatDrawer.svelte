<script lang="ts">
  import SvelteVirtualChat from "@humanspeak/svelte-virtual-chat";
  import { api, getServerUrl, getToken } from "../lib/api";
  import { toastError } from "../lib/toasts.svelte";
  import type { AgentProfile, AgentType, Project, SwarmSliceInput } from "../lib/types";
  import { splitAgentQuestions } from "../lib/questions";
  import { splitAgentSwarmSlices } from "../lib/swarmSlices";
  import {
    clearAcpChatState,
    getLastSeqForProject,
    loadAcpChatState,
    saveAcpChatState,
    setLastSeqForProject,
  } from "../lib/acpChatStore";
  import MarkdownBody from "./MarkdownBody.svelte";
  import QuestionCarousel from "./QuestionCarousel.svelte";
  import SwarmSlicesCard from "./SwarmSlicesCard.svelte";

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
    onLoadSwarmSlices,
    onConnectionChange,
    onClose,
  }: {
    project: Project;
    queuedComments?: QueuedCommentRef[];
    onRemoveQueuedComment?: (index: number) => void;
    onClearQueuedComments?: () => void;
    onSpecMaybeChanged: () => void | Promise<void>;
    onLoadSwarmSlices?: (slices: SwarmSliceInput[]) => void;
    onConnectionChange?: (connected: boolean) => void;
    onClose?: () => void;
  } = $props();

  function getInvoke(): TauriInternals["invoke"] | null {
    if (typeof window === "undefined") return null;
    const win = window as unknown as { __TAURI_INTERNALS__?: TauriInternals };
    return win.__TAURI_INTERNALS__?.invoke?.bind(win.__TAURI_INTERNALS__) ?? null;
  }

  const invoke = getInvoke();
  const isDesktop = invoke !== null;

  async function bridgeFetch<T>(
    method: "GET" | "POST",
    path: string,
    body?: unknown,
  ): Promise<T> {
    const res = await fetch(path, {
      method,
      headers: body !== undefined ? { "Content-Type": "application/json" } : undefined,
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
    const text = await res.text();
    const data = text ? JSON.parse(text) : {};
    if (!res.ok) {
      const msg =
        typeof data?.error === "string" ? data.error : `ACP bridge error (${res.status})`;
      throw new Error(msg);
    }
    return data as T;
  }

  const acpTransport = {
    status: () =>
      invoke
        ? invoke<AcpStatusSnapshot>("acp_session_status")
        : bridgeFetch<AcpStatusSnapshot>("GET", "/acp/status"),
    events: (afterSeq: number) =>
      invoke
        ? invoke<AcpEventItem[]>("acp_read_events", { afterSeq })
        : bridgeFetch<AcpEventItem[]>("GET", `/acp/events?after_seq=${afterSeq}`),
    start: (req: Record<string, unknown>) =>
      invoke
        ? invoke<AcpStatusSnapshot>("acp_start_session", { req })
        : bridgeFetch<AcpStatusSnapshot>("POST", "/acp/start", req),
    prompt: (req: Record<string, unknown>) =>
      invoke
        ? invoke<void>("acp_send_prompt", { req })
        : bridgeFetch<void>("POST", "/acp/prompt", req),
    permission: (req: Record<string, unknown>) =>
      invoke
        ? invoke<void>("acp_respond_permission", { req })
        : bridgeFetch<void>("POST", "/acp/permission", req),
    cancel: () =>
      invoke
        ? invoke<void>("acp_cancel")
        : bridgeFetch<void>("POST", "/acp/cancel"),
    stop: () =>
      invoke
        ? invoke<AcpStatusSnapshot>("acp_stop_session")
        : bridgeFetch<AcpStatusSnapshot>("POST", "/acp/stop"),
  };

  let bridgeAvailable = $state(isDesktop);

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
  let workingLabel = $state("Working…");
  let workingSeconds = $state(0);
  let connecting = $state(false);

  $effect(() => {
    if (!sending) {
      workingSeconds = 0;
      return;
    }
    const started = Date.now();
    workingSeconds = 0;
    const timer = window.setInterval(() => {
      workingSeconds = Math.floor((Date.now() - started) / 1000);
    }, 1000);
    return () => window.clearInterval(timer);
  });
  let lastSeq = $state(0);
  let streamingEntryId = $state<string | null>(null);
  let threadEl = $state<HTMLElement | null>(null);
  let virtualChat = $state<{ scrollToBottom: (opts?: { smooth?: boolean }) => void } | null>(null);
  let fileInputEl = $state<HTMLInputElement | null>(null);
  let entrySeq = 0;

  function nextEntryId(prefix: string): string {
    return `${prefix}-${++entrySeq}`;
  }

  let lastProjectId: string | null = null;

  function scrollBottom(force = false) {
    queueMicrotask(() => {
      if (force) {
        virtualChat?.scrollToBottom({ smooth: false });
      }
      if (threadEl) {
        const dist = threadEl.scrollHeight - threadEl.scrollTop - threadEl.clientHeight;
        if (force || dist < 80) {
          threadEl.scrollTop = threadEl.scrollHeight;
        }
      }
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
    const acpArgs = agentType.acp_args ?? [];
    const args: string[] = [...(agentType.subcommand ?? []), ...acpArgs];
    // Subcommand-based ACP servers (e.g. `agy acp`) do not accept batch CLI flags
    // like `--model`, `--effort`, or `--mode accept-edits`; model selection happens
    // over ACP (`session/set_model`) instead.
    const isSubcommandAcp = acpArgs.length > 0 && !acpArgs[0].startsWith("-");
    if (!isSubcommandAcp && profile.model && agentType.model_flag) {
      args.push(agentType.model_flag, profile.model);
    }
    if (profile.permission_mode === "ask") {
      args.push(...(agentType.ask_args ?? []));
    } else if (profile.permission_mode === "auto_edit" && !isSubcommandAcp) {
      args.push(...(agentType.auto_edit_args ?? []));
    } else if (profile.permission_mode === "yolo") {
      args.push(...(agentType.yolo_args ?? []));
    }
    if (!isSubcommandAcp && profile.sandbox === "off") {
      args.push(...(agentType.sandbox_off_args ?? []));
    }
    if (!isSubcommandAcp && profile.effort && agentType.effort_flag) {
      args.push(agentType.effort_flag, profile.effort);
    }
    if (!isSubcommandAcp) {
      args.push(...(agentType.extra_args ?? []));
    }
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

  type DisplayGroup =
    | { kind: "entry"; entry: ChatEntry }
    | { kind: "tool_group"; id: string; tools: ChatEntry[]; done: boolean }
    | { kind: "working"; id: string };

  function buildDisplayGroups(items: ChatEntry[], showWorking: boolean): DisplayGroup[] {
    const out: DisplayGroup[] = [];
    for (const item of items) {
      if (item.role === "tool" && item.toolStatus !== "stderr") {
        const last = out[out.length - 1];
        if (last && last.kind === "tool_group") {
          last.tools.push(item);
          last.done = last.tools.every(
            (t) => t.toolStatus === "completed" || t.toolStatus === "failed",
          );
        } else {
          out.push({
            kind: "tool_group",
            id: `group-${item.id}`,
            tools: [item],
            done: item.toolStatus === "completed" || item.toolStatus === "failed",
          });
        }
      } else {
        out.push({ kind: "entry", entry: item });
      }
    }
    if (showWorking) {
      out.push({ kind: "working", id: "acp-working-indicator" });
    }
    return out;
  }

  let displayGroups = $derived(buildDisplayGroups(entries, sending && streamingEntryId === null));
  let expandedGroups = $state<Record<string, boolean>>({});
  let submittedQuestionIds = $state<Record<string, boolean>>({});

  function toggleGroup(id: string) {
    expandedGroups = { ...expandedGroups, [id]: !expandedGroups[id] };
  }

  function formatToolLabel(name: string | undefined): string {
    if (!name) return "tool";
    if (/^(call|toolu|fc)_[0-9a-z_-]{8,}$/i.test(name)) {
      return `tool ${name.slice(-6)}`;
    }
    return name;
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
      if (sessionUpdate === "agent_thought_chunk") {
        workingLabel = "Thinking…";
        return;
      }
      if (sessionUpdate === "agent_message_chunk") {
        workingLabel = "Responding…";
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
        const callId = typeof p.toolCallId === "string" ? p.toolCallId : nextEntryId("tool");
        const toolKind = typeof p.kind === "string" ? p.kind : "";
        const rawTitle =
          typeof p.title === "string" && p.title.trim()
            ? p.title.trim()
            : toolKind || "";
        const toolStatus = typeof p.status === "string" ? p.status : "running";
        const existing = entries.find((e) => e.id === `tool-${callId}`);
        if (existing) {
          entries = entries.map((e) =>
            e.id === `tool-${callId}`
              ? {
                  ...e,
                  toolName: rawTitle || e.toolName || callId,
                  toolStatus,
                }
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
              toolName: rawTitle || callId,
              toolStatus,
            },
          ];
        }
        if (toolStatus !== "completed" && rawTitle) {
          workingLabel = `Running ${formatToolLabel(rawTitle)}…`;
        } else if (toolStatus === "completed") {
          workingLabel = "Working…";
        }
        if (
          toolStatus === "completed" &&
          /submit_plan_spec|update_plan|resolve_spec_comment|add_plan_steps/.test(
            `${rawTitle} ${existing?.toolName ?? ""}`,
          )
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
    if (ev.kind === "stderr") {
      const msg = typeof p.text === "string" ? p.text.trim() : "";
      if (msg) {
        entries = [
          ...entries,
          { id: nextEntryId("tool"), role: "tool", text: "", toolName: msg, toolStatus: "stderr" },
        ];
        scrollBottom();
      }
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
    try {
      const snap = await acpTransport.status();
      bridgeAvailable = true;
      status = snap;
      const newEvents = await acpTransport.events(lastSeq);
      if (newEvents.length > 0) {
        for (const ev of newEvents) {
          lastSeq = Math.max(lastSeq, ev.seq);
          applyEvent(ev);
        }
        setLastSeqForProject(project.id, lastSeq);
      }
    } catch {
      if (!isDesktop) {
        bridgeAvailable = false;
      }
    }
  }

  async function connectSession() {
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
    streamingEntryId = null;
    lastSeq = 0;
    setLastSeqForProject(project.id, 0);

    try {
      const base = getServerUrl() || "http://127.0.0.1:8088";
      const mcpUrl = `${base.replace(/\/+$/, "")}/mcp`;
      const mcpToken = getToken() || null;
      const snap = await acpTransport.start({
        bin: agentType.bin,
        args: buildLaunchArgs(profile, agentType),
        cwd: project.repo.trim(),
        mcp_url: mcpUrl,
        mcp_token: mcpToken,
        profile_id: profile.id,
        model: profile.model ?? null,
      });
      bridgeAvailable = true;
      status = snap;
    } catch (err) {
      connecting = false;
      configError = err instanceof Error ? err.message : String(err);
    }
  }

  async function stopSession() {
    try {
      status = await acpTransport.stop();
      sending = false;
      connecting = false;
      streamingEntryId = null;
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handlePermission(entry: ChatEntry, optionId: string | null, cancelled: boolean) {
    try {
      await acpTransport.permission({
        request_id: entry.requestId,
        option_id: optionId,
        cancelled,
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
      'When you have open design or clarification questions for the user, emit a fenced ```questions JSON block so the UI renders an interactive decision carousel. Always include concrete tradeoffs for every option:\n```questions\n{"questions":[{"id":"q1","title":"Short topic","question":"...","context":"Optional framing","multiSelect":false,"options":[{"label":"Option A","recommended":true,"summary":"What it does","tradeoffs":"Concrete pros and cons"}]}]}\n```',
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

  async function requestSwarmSlices() {
    if (!status.connected || sending) return;
    const profileList =
      profiles.length > 0
        ? `Available agent profiles (optional \`agent\` field using profile id): ${profiles.map((p) => `${p.id} (${p.label})`).join(", ")}.`
        : "";
    const prompt = [
      `Project: ${project.id} (${project.name}), spec_version: ${project.spec_version ?? 1}.`,
      "Inspect the current plan spec (`show_project` / `get_plan_review`) and partition it into independent, parallelizable swarm slices with disjoint file/module ownership to minimize merge conflicts.",
      profileList,
      'Respond with a fenced ```swarm-slices JSON block (and brief explanation of tradeoffs/boundaries):\n```swarm-slices\n{"slices":[{"key":"short-slug","title":"Slice title","rationale":"Files owned and why this boundary is clean","agent":"optional-profile-id","prompt":"Self-contained instructions: scope, owned files, acceptance criteria, and verification commands."}]}\n```',
    ]
      .filter(Boolean)
      .join("\n\n");

    entries = [
      ...entries,
      {
        id: nextEntryId("user"),
        role: "user",
        text: "Suggest parallel swarm slices for this plan.",
      },
    ];
    sending = true;
    workingLabel = "Thinking…";
    streamingEntryId = null;
    scrollBottom(true);

    try {
      await acpTransport.prompt({ text: prompt, images: [] });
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

  async function sendQuestionAnswers(replyText: string, questionKey: string) {
    if (!status.connected || sending) return;
    submittedQuestionIds = { ...submittedQuestionIds, [questionKey]: true };
    entries = [
      ...entries,
      {
        id: nextEntryId("user"),
        role: "user",
        text: replyText,
      },
    ];
    sending = true;
    workingLabel = "Thinking…";
    streamingEntryId = null;
    scrollBottom(true);

    try {
      await acpTransport.prompt({
        text: replyText,
        images: [],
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

  async function sendPrompt() {
    if (!status.connected || sending) return;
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
    workingLabel = "Thinking…";
    streamingEntryId = null;
    scrollBottom();

    try {
      await acpTransport.prompt({
        text: fullText,
        images: payloadImages,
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

  function clearHistory() {
    entries = [];
    promptDraft = "";
    pendingImages = [];
    submittedQuestionIds = {};
    expandedGroups = {};
    streamingEntryId = null;
    clearAcpChatState(project.id);
  }

  $effect(() => {
    const nextProjectId = project.id;
    if (lastProjectId !== nextProjectId) {
      if (lastProjectId !== null && status.running) {
        void acpTransport.stop().catch(() => {});
      }
      const saved = loadAcpChatState(nextProjectId);
      entries = saved ? (saved.entries as ChatEntry[]) : [];
      promptDraft = saved?.promptDraft ?? "";
      submittedQuestionIds = saved?.submittedQuestionIds ?? {};
      if (saved?.selectedProfileId) {
        selectedProfileId = saved.selectedProfileId;
      }
      pendingImages = [];
      sending = false;
      streamingEntryId = null;
      lastSeq = getLastSeqForProject(nextProjectId);
      expandedGroups = {};
      lastProjectId = nextProjectId;
    }
  });

  $effect(() => {
    const pid = project.id;
    if (!pid || lastProjectId !== pid) return;
    saveAcpChatState(pid, {
      selectedProfileId,
      promptDraft,
      entries,
      submittedQuestionIds,
    });
  });

  $effect(() => {
    onConnectionChange?.(status.connected);
  });

  $effect(() => {
    void loadConfig();
    void pollAcp();
    const timer = setInterval(() => void pollAcp(), 350);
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
        disabled={connecting || status.running}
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
      {#if entries.length > 0 && !sending}
        <button
          type="button"
          class="ghost small"
          title="Clear saved chat history for this plan"
          onclick={clearHistory}
        >
          Clear
        </button>
      {/if}
      {#if isDesktop || bridgeAvailable}
        {#if status.running}
          <button type="button" class="ghost small" onclick={() => void stopSession()}>
            Stop
          </button>
        {:else}
          <button
            type="button"
            class="primary small"
            disabled={connecting ||
              !selectedProfile ||
              !selectedAgentType ||
              !project.repo?.trim()}
            title={connecting
              ? "Starting agent session…"
              : !selectedProfile
                ? "Select an agent profile configured in Settings"
                : !selectedAgentType
                  ? `Agent type "${selectedProfile.agent}" is not configured in Settings`
                  : !project.repo?.trim()
                    ? "Set a repository path on this plan before connecting"
                    : "Start an ACP session with the selected profile"}
            onclick={() => void connectSession()}
          >
            {connecting ? "Starting…" : "Connect"}
          </button>
        {/if}
      {/if}
      {#if onClose}
        <button type="button" class="ghost small" aria-label="Close chat" onclick={onClose}>
          ×
        </button>
      {/if}
    </div>
  </header>

  {#if !isDesktop && !bridgeAvailable}
    <div class="acp-notice">
      Start the loopback ACP bridge to chat from the browser: <code>monkeys acp-bridge</code> (or use the desktop app).
    </div>
  {/if}

  {#if configError}
    <div class="acp-error" role="alert">{configError}</div>
  {/if}

  <div class="acp-thread-host" bind:this={threadEl}>
    {#if entries.length === 0}
      <div class="acp-empty">
        <p class="acp-empty-title">Iterate on {project.id} with an agent</p>
        <p class="meta">
          Connect a configured profile from <strong>Settings</strong> to inspect <code>{project.repo || "repo"}</code>, revise the spec over MCP, and address margin comments together.
        </p>
      </div>
    {:else}
      <SvelteVirtualChat
        bind:this={virtualChat}
        messages={displayGroups}
        getMessageId={(g) => (g.kind === "entry" ? g.entry.id : g.id)}
        estimatedMessageHeight={64}
        containerClass="acp-vchat-container"
        viewportClass="acp-vchat-viewport"
        viewportLabel="ACP agent chat"
      >
        {#snippet renderMessage(group)}
          <div class="acp-vchat-item">
        {#if group.kind === "working"}
          <div class="acp-msg agent acp-working-msg" role="status" aria-live="polite">
            <span class="acp-msg-author">{selectedProfile?.agent || "agent"}</span>
            <div class="acp-working-inline">
              <span class="status-dot busy" aria-hidden="true"></span>
              <span>{workingLabel}</span>
              {#if workingSeconds > 0}
                <span class="acp-working-time mono">{workingSeconds}s</span>
              {/if}
            </div>
          </div>
        {:else if group.kind === "tool_group"}
          {@const isExpanded = Boolean(expandedGroups[group.id])}
          {@const stderrCount = group.tools.filter((t) => t.toolStatus === "stderr").length}
          <div class="acp-tool-group">
            <button
              type="button"
              class="acp-tool-group-toggle mono"
              aria-expanded={isExpanded}
              onclick={() => toggleGroup(group.id)}
            >
              <span class="acp-tool-summary">
                {isExpanded ? "▾" : "▸"}
                {#if group.tools.length === 1}
                  {formatToolLabel(group.tools[0].toolName)}
                {:else if stderrCount === group.tools.length}
                  {group.tools.length} agent logs
                {:else}
                  {group.tools.length} tool calls
                {/if}
              </span>
              <span class="acp-tool-status" class:done={group.done}>
                {#if stderrCount === group.tools.length}
                  log
                {:else}
                  {group.done ? "done" : "running…"}
                {/if}
              </span>
            </button>
            {#if isExpanded}
              <div class="acp-tool-group-list">
                {#each group.tools as tool (tool.id)}
                  <div class="acp-tool-row mono">
                    <span class="acp-tool-name">{formatToolLabel(tool.toolName)}</span>
                    <span class="acp-tool-status" class:done={tool.toolStatus === "completed"}>
                      {tool.toolStatus || "running"}
                    </span>
                  </div>
                {/each}
              </div>
            {/if}
          </div>
        {:else if group.entry.role === "user"}
          {@const entry = group.entry}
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
        {:else if group.entry.role === "agent"}
          {@const entry = group.entry}
          {@const segments = splitAgentQuestions(entry.text)}
          <div class="acp-msg agent">
            <span class="acp-msg-author">{selectedProfile?.agent || "agent"}</span>
            {#each segments as seg, segIdx (segIdx)}
              {#if seg.kind === "markdown"}
                {#each splitAgentSwarmSlices(seg.text) as sub, subIdx (subIdx)}
                  {#if sub.kind === "markdown"}
                    <MarkdownBody source={sub.text} />
                  {:else if sub.kind === "swarm_slices_error"}
                    <div class="acp-q-error" role="alert">
                      <div class="acp-q-error-head">
                        <strong>Invalid swarm-slices JSON</strong>
                        <button
                          type="button"
                          class="small"
                          disabled={sending || !status.connected}
                          onclick={() =>
                            void sendQuestionAnswers(
                              `Your \`\`\`swarm-slices JSON block failed to parse (${sub.error}). Please re-emit it as valid JSON matching {"slices":[{"key":"...","title":"...","rationale":"...","prompt":"..."}]}.`,
                              `${entry.id}-sserr-${segIdx}-${subIdx}`,
                            )}
                        >
                          Ask agent to fix
                        </button>
                      </div>
                      <p class="acp-q-error-msg mono">{sub.error}</p>
                      <details class="acp-q-error-raw">
                        <summary>Raw block</summary>
                        <pre class="mono">{sub.raw}</pre>
                      </details>
                    </div>
                  {:else}
                    <SwarmSlicesCard
                      slices={sub.slices}
                      {profiles}
                      onLoad={(selected) => onLoadSwarmSlices?.(selected)}
                    />
                  {/if}
                {/each}
              {:else if seg.kind === "questions_error"}
                <div class="acp-q-error" role="alert">
                  <div class="acp-q-error-head">
                    <strong>Invalid questions JSON</strong>
                    <button
                      type="button"
                      class="small"
                      disabled={sending || !status.connected}
                      onclick={() =>
                        void sendQuestionAnswers(
                          `Your \`\`\`questions JSON block failed to parse (${seg.error}). Please re-emit it as valid JSON matching {"questions":[{"id":"q1","title":"...","question":"...","options":[{"label":"...","summary":"...","tradeoffs":"..."}]}]}.`,
                          `${entry.id}-qerr-${segIdx}`,
                        )}
                    >
                      Ask agent to fix
                    </button>
                  </div>
                  <p class="acp-q-error-msg mono">{seg.error}</p>
                  <details class="acp-q-error-raw">
                    <summary>Raw block</summary>
                    <pre class="mono">{seg.raw}</pre>
                  </details>
                </div>
              {:else}
                {@const qKey = `${entry.id}-q-${segIdx}`}
                <QuestionCarousel
                  questions={seg.questions}
                  submitted={Boolean(submittedQuestionIds[qKey])}
                  disabled={sending || !status.connected}
                  onSubmit={(reply) => void sendQuestionAnswers(reply, qKey)}
                />
              {/if}
            {/each}
          </div>
        {:else if group.entry.role === "permission"}
          {@const entry = group.entry}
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
        {:else if group.entry.role === "tool"}
          <div class="acp-stderr-row mono">{group.entry.toolName || group.entry.text}</div>
        {:else if group.entry.role === "error"}
          <div class="acp-error">{group.entry.text}</div>
        {/if}
          </div>
        {/snippet}
      </SvelteVirtualChat>
    {/if}
  </div>

  {#if sending}
    <div class="acp-working-bar" role="status" aria-live="polite">
      <span class="status-dot busy" aria-hidden="true"></span>
      <span class="acp-working-label">{workingLabel}</span>
      {#if workingSeconds > 0}
        <span class="acp-working-time mono">{workingSeconds}s</span>
      {/if}
    </div>
  {/if}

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
            {#if img.previewUrl}
              <img class="acp-img-thumb" src={img.previewUrl} alt={img.name} />
            {/if}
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
          title={!status.connected
            ? "Connect an agent above before attaching images"
            : "Attach image files"}
          onclick={() => fileInputEl?.click()}
        >
          Attach
        </button>
        {#if onLoadSwarmSlices}
          <button
            type="button"
            class="small"
            disabled={!status.connected || sending}
            title={!status.connected
              ? "Connect an agent above first"
              : "Ask the agent to partition this plan into parallel swarm slices"}
            onclick={() => void requestSwarmSlices()}
          >
            Suggest slices
          </button>
        {/if}
        {#if sending}
          <button
            type="button"
            class="small"
            onclick={() => {
              void acpTransport.cancel().catch((err) => {
                sending = false;
                entries = [
                  ...entries,
                  {
                    id: nextEntryId("err"),
                    role: "error",
                    text: err instanceof Error ? err.message : String(err),
                  },
                ];
              });
            }}
          >
            Cancel
          </button>
        {/if}
      </div>
      <button
        type="button"
        class="primary small send-btn"
        disabled={!status.connected ||
          sending ||
          (!promptDraft.trim() && pendingImages.length === 0 && queuedComments.length === 0)}
        title={!status.connected
          ? "Connect an agent above before sending a message"
          : sending
            ? "Wait for the current turn to finish or click Cancel"
            : !promptDraft.trim() && pendingImages.length === 0 && queuedComments.length === 0
              ? "Type a message, attach an image, or queue a comment to send"
              : "Send message (Enter)"}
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
    flex: 1;
    width: 100%;
    max-width: 100%;
    height: 100%;
    min-height: 0;
    box-sizing: border-box;
    background: var(--subnav-bg, #faf9f5);
    border: 1px solid var(--border, rgba(23, 23, 26, 0.12));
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

  .acp-thread-host {
    flex: 1;
    min-height: 0;
    min-width: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  :global(.acp-vchat-container) {
    flex: 1;
    min-height: 0;
    width: 100%;
  }

  :global(.acp-vchat-viewport) {
    padding: 8px 12px;
    box-sizing: border-box;
    overflow-x: hidden;
  }

  .acp-vchat-item {
    padding: 5px 0;
    min-width: 0;
    max-width: 100%;
    overflow: hidden;
    box-sizing: border-box;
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
    min-width: 0;
    max-width: 100%;
    overflow-wrap: anywhere;
  }
  .acp-msg.user {
    background: var(--surface, #fff);
    border: 1px solid var(--border, rgba(23, 23, 26, 0.1));
    border-radius: 9px;
    padding: 9px 11px;
  }
  .acp-msg.agent {
    padding: 0 2px;
    overflow: hidden;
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

  .acp-tool-group {
    border-radius: 7px;
    background: var(--surface-muted, #f1efe9);
    overflow: hidden;
    min-width: 0;
  }
  .acp-tool-group-toggle {
    width: 100%;
    max-width: 100%;
    min-width: 0;
    overflow: hidden;
    border: 0;
    box-shadow: none;
    background: transparent;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 6px 10px;
    font-size: 11px;
    color: var(--text-secondary, #484951);
    cursor: pointer;
    box-sizing: border-box;
    text-align: left;
  }
  .acp-tool-summary {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .acp-tool-group-list {
    border-top: 1px solid var(--border, rgba(23, 23, 26, 0.08));
    display: flex;
    flex-direction: column;
  }
  .acp-stderr-row {
    padding: 6px 10px;
    border-radius: 7px;
    border: 1px solid var(--warn-border, rgba(196, 106, 12, 0.35));
    background: var(--warn-bg, rgba(196, 106, 12, 0.08));
    color: var(--text-secondary, #484951);
    font-size: 11px;
    line-height: 1.4;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .acp-img-thumb {
    width: 24px;
    height: 24px;
    object-fit: cover;
    border-radius: 4px;
    border: 1px solid var(--border);
  }
  .acp-tool-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 5px 10px;
    font-size: 10.5px;
    color: var(--text-secondary, #484951);
    min-width: 0;
    box-sizing: border-box;
  }
  .acp-tool-name {
    min-width: 0;
    flex: 1;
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

  .acp-q-error {
    margin: 8px 0 4px;
    padding: 9px 11px;
    border-radius: 8px;
    border: 1px solid var(--warn-border);
    background: var(--warn-bg);
    color: var(--warn-text);
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 12px;
  }

  .acp-q-error-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .acp-q-error-msg {
    margin: 0;
    font-size: 11.5px;
    word-break: break-word;
  }

  .acp-q-error-raw summary {
    cursor: pointer;
    font-size: 11px;
    color: var(--text-secondary);
  }

  .acp-q-error-raw pre {
    margin: 6px 0 0;
    padding: 6px 8px;
    border-radius: 6px;
    background: var(--surface);
    color: var(--text);
    font-size: 11px;
    overflow-x: auto;
    white-space: pre-wrap;
  }

  .acp-working-inline {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 12.5px;
    color: var(--text-secondary);
  }

  .acp-working-bar {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 6px 12px;
    border-top: 1px solid var(--border);
    background: var(--surface-muted);
    font-size: 12px;
    color: var(--text-secondary);
    flex: none;
  }

  .acp-working-label {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .acp-working-time {
    margin-left: auto;
    font-size: 11px;
    color: var(--text-muted);
    font-variant-numeric: tabular-nums;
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
