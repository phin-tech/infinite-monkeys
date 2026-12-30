<script lang="ts">
  import { api, formatTime } from "../lib/api";
  import type {
    AgentProfile,
    AgentProfilePatch,
    AgentType,
    AgentTypePatch,
    EffortLevel,
    NewAgentProfile,
    NewAgentType,
    PermissionMode,
    PluginInfo,
    SandboxMode,
  } from "../lib/types";

  const DEFAULT_AGENT_TYPES: AgentType[] = [
    {
      id: "claude",
      label: "Claude Code",
      bin: "claude",
      subcommand: [],
      model_flag: null,
      prompt_flag: null,
      ask_args: [],
      auto_edit_args: [],
      yolo_args: [],
      sandbox_off_args: [],
      effort_flag: null,
      mcp_approve_args: [],
      extra_args: [],
      created_at: 0,
      updated_at: 0,
    },
    {
      id: "codex",
      label: "Codex",
      bin: "codex",
      subcommand: [],
      model_flag: null,
      prompt_flag: null,
      ask_args: [],
      auto_edit_args: [],
      yolo_args: [],
      sandbox_off_args: [],
      effort_flag: null,
      mcp_approve_args: [],
      extra_args: [],
      created_at: 0,
      updated_at: 0,
    },
    {
      id: "gemini",
      label: "Gemini CLI",
      bin: "gemini",
      subcommand: [],
      model_flag: null,
      prompt_flag: null,
      ask_args: [],
      auto_edit_args: [],
      yolo_args: [],
      sandbox_off_args: [],
      effort_flag: null,
      mcp_approve_args: [],
      extra_args: [],
      created_at: 0,
      updated_at: 0,
    },
    {
      id: "opencode",
      label: "OpenCode",
      bin: "opencode",
      subcommand: [],
      model_flag: null,
      prompt_flag: null,
      ask_args: [],
      auto_edit_args: [],
      yolo_args: [],
      sandbox_off_args: [],
      effort_flag: null,
      mcp_approve_args: [],
      extra_args: [],
      created_at: 0,
      updated_at: 0,
    },
    {
      id: "agy",
      label: "Antigravity (agy)",
      bin: "agy",
      subcommand: [],
      model_flag: null,
      prompt_flag: null,
      ask_args: [],
      auto_edit_args: [],
      yolo_args: [],
      sandbox_off_args: [],
      effort_flag: null,
      mcp_approve_args: [],
      extra_args: [],
      created_at: 0,
      updated_at: 0,
    },
    {
      id: "pi",
      label: "Pi",
      bin: "pi",
      subcommand: [],
      model_flag: null,
      prompt_flag: null,
      ask_args: [],
      auto_edit_args: [],
      yolo_args: [],
      sandbox_off_args: [],
      effort_flag: null,
      mcp_approve_args: [],
      extra_args: [],
      created_at: 0,
      updated_at: 0,
    },
    {
      id: "omp",
      label: "Oh My Pi (omp)",
      bin: "omp",
      subcommand: [],
      model_flag: null,
      prompt_flag: null,
      ask_args: [],
      auto_edit_args: [],
      yolo_args: [],
      sandbox_off_args: [],
      effort_flag: null,
      mcp_approve_args: [],
      extra_args: [],
      created_at: 0,
      updated_at: 0,
    },
    {
      id: "cursor-agent",
      label: "Cursor Agent",
      bin: "cursor-agent",
      subcommand: [],
      model_flag: null,
      prompt_flag: null,
      ask_args: [],
      auto_edit_args: [],
      yolo_args: [],
      sandbox_off_args: [],
      effort_flag: null,
      mcp_approve_args: [],
      extra_args: [],
      created_at: 0,
      updated_at: 0,
    },
  ];

  let profiles = $state<AgentProfile[]>([]);
  let agentTypes = $state<AgentType[]>(DEFAULT_AGENT_TYPES);
  let usingFallbackAgentTypes = $state(false);
  let plugins = $state<PluginInfo[]>([]);
  let loading = $state(false);
  let saving = $state(false);
  let deletingId = $state<string | null>(null);
  let error = $state("");
  let notice = $state("");

  // Agent Type form state
  let showAgentTypeForm = $state(false);
  let editingAgentTypeId = $state<string | null>(null);
  let savingAgentType = $state(false);
  let deletingAgentTypeId = $state<string | null>(null);
  let agentTypeError = $state("");
  let atId = $state("");
  let atLabel = $state("");
  let atBin = $state("");
  let atSubcommand = $state("");
  let atModelFlag = $state("");
  let atPromptFlag = $state("");
  let atEffortFlag = $state("");
  let atMcpApproveArgs = $state("");
  let atAskArgs = $state("");
  let atAutoEditArgs = $state("");
  let atYoloArgs = $state("");
  let atSandboxOffArgs = $state("");
  let atExtraArgs = $state("");

  // Create / Edit form state
  let editingId = $state<string | null>(null);
  let label = $state("");
  let pluginId = $state("");
  let agent = $state("claude");
  let model = $state("");
  let permissionMode = $state<PermissionMode>("ask");
  let sandbox = $state<SandboxMode>("default");
  let effort = $state<"" | EffortLevel>("");
  let isDefaultReview = $state(false);

  let noticeTimer: ReturnType<typeof setTimeout> | null = null;

  let isRisky = $derived(permissionMode === "yolo" || sandbox === "off");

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

  function permissionLabel(mode: PermissionMode): string {
    switch (mode) {
      case "ask":
        return "Ask before edits";
      case "auto_edit":
        return "Auto-approve edits";
      case "yolo":
        return "Live dangerously";
    }
  }

  function pluginLabel(id: string | null): string {
    if (!id) return "MCP / Queue";
    const found = plugins.find((p) => p.id === id);
    return found ? `${found.name} (${found.id})` : id;
  }

  function resetForm() {
    editingId = null;
    label = "";
    pluginId = "";
    agent = "claude";
    model = "";
    permissionMode = "ask";
    sandbox = "default";
    effort = "";
    isDefaultReview = false;
  }

  function startEdit(profile: AgentProfile) {
    editingId = profile.id;
    label = profile.label;
    pluginId = profile.plugin_id ?? "";
    agent = profile.agent;
    model = profile.model ?? "";
    permissionMode = profile.permission_mode;
    sandbox = profile.sandbox;
    effort = profile.effort ?? "";
    isDefaultReview = profile.is_default_review;
    error = "";
  }

  function parseArgs(raw: string): string[] {
    return raw
      .split(/[\s,]+/)
      .map((s) => s.trim())
      .filter((s) => s.length > 0);
  }

  function formatArgs(args: string[]): string {
    return args.join(" ");
  }

  function resetAgentTypeForm(close = false) {
    editingAgentTypeId = null;
    atId = "";
    atLabel = "";
    atBin = "";
    atSubcommand = "";
    atModelFlag = "";
    atPromptFlag = "";
    atEffortFlag = "";
    atMcpApproveArgs = "";
    atAskArgs = "";
    atAutoEditArgs = "";
    atYoloArgs = "";
    atSandboxOffArgs = "";
    atExtraArgs = "";
    agentTypeError = "";
    if (close) showAgentTypeForm = false;
  }

  function startEditAgentType(at: AgentType) {
    editingAgentTypeId = at.id;
    atId = at.id;
    atLabel = at.label;
    atBin = at.bin;
    atSubcommand = formatArgs(at.subcommand);
    atModelFlag = at.model_flag ?? "";
    atPromptFlag = at.prompt_flag ?? "";
    atEffortFlag = at.effort_flag ?? "";
    atMcpApproveArgs = formatArgs(at.mcp_approve_args);
    atAskArgs = formatArgs(at.ask_args);
    atAutoEditArgs = formatArgs(at.auto_edit_args);
    atYoloArgs = formatArgs(at.yolo_args);
    atSandboxOffArgs = formatArgs(at.sandbox_off_args);
    atExtraArgs = formatArgs(at.extra_args);
    agentTypeError = "";
    showAgentTypeForm = true;
  }

  async function loadAll() {
    loading = true;
    error = "";
    try {
      const [profilesRes, pluginsRes, agentTypesRes] = await Promise.allSettled([
        api<AgentProfile[]>("GET", "/agent-profiles"),
        api<PluginInfo[]>("GET", "/plugins"),
        api<AgentType[]>("GET", "/agent-types"),
      ]);
      if (profilesRes.status === "fulfilled") {
        profiles = Array.isArray(profilesRes.value) ? profilesRes.value : [];
      } else {
        throw profilesRes.reason;
      }
      plugins =
        pluginsRes.status === "fulfilled" && Array.isArray(pluginsRes.value)
          ? pluginsRes.value
          : [];
      if (
        agentTypesRes.status === "fulfilled" &&
        Array.isArray(agentTypesRes.value) &&
        agentTypesRes.value.length > 0
      ) {
        agentTypes = agentTypesRes.value;
        usingFallbackAgentTypes = false;
      } else {
        agentTypes = DEFAULT_AGENT_TYPES;
        usingFallbackAgentTypes = true;
      }
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    } finally {
      loading = false;
    }
  }

  async function handleAgentTypeSubmit(event: SubmitEvent) {
    event.preventDefault();
    const trimmedId = atId.trim();
    const trimmedLabel = atLabel.trim();
    const trimmedBin = atBin.trim();
    if (!trimmedId || !trimmedLabel || !trimmedBin) {
      agentTypeError = "ID, label, and binary are required.";
      return;
    }

    savingAgentType = true;
    agentTypeError = "";
    try {
      const common = {
        label: trimmedLabel,
        bin: trimmedBin,
        subcommand: parseArgs(atSubcommand),
        model_flag: atModelFlag.trim() || null,
        prompt_flag: atPromptFlag.trim() || null,
        effort_flag: atEffortFlag.trim() || null,
        mcp_approve_args: parseArgs(atMcpApproveArgs),
        ask_args: parseArgs(atAskArgs),
        auto_edit_args: parseArgs(atAutoEditArgs),
        yolo_args: parseArgs(atYoloArgs),
        sandbox_off_args: parseArgs(atSandboxOffArgs),
        extra_args: parseArgs(atExtraArgs),
      };

      if (editingAgentTypeId) {
        const patch: AgentTypePatch = common;
        await api<AgentType>(
          "PATCH",
          `/agent-types/${encodeURIComponent(editingAgentTypeId)}`,
          patch,
        );
        showNotice(`Updated agent type "${trimmedId}".`);
      } else {
        const payload: NewAgentType = { id: trimmedId, ...common };
        await api<AgentType>("POST", "/agent-types", payload);
        showNotice(`Created agent type "${trimmedId}".`);
      }
      resetAgentTypeForm(true);
      await loadAll();
    } catch (err) {
      agentTypeError = err instanceof Error ? err.message : String(err);
    } finally {
      savingAgentType = false;
    }
  }

  async function handleDeleteAgentType(at: AgentType) {
    const confirmed = window.confirm(
      `Delete agent type "${at.label}" (${at.id})? Profiles using this agent name will lose its CLI definition.`,
    );
    if (!confirmed) return;

    deletingAgentTypeId = at.id;
    agentTypeError = "";
    try {
      await api("DELETE", `/agent-types/${encodeURIComponent(at.id)}`);
      if (editingAgentTypeId === at.id) {
        resetAgentTypeForm(true);
      }
      showNotice(`Deleted agent type "${at.id}".`);
      await loadAll();
    } catch (err) {
      agentTypeError = err instanceof Error ? err.message : String(err);
    } finally {
      deletingAgentTypeId = null;
    }
  }

  $effect(() => {
    void loadAll();
  });

  async function handleSubmit(event: SubmitEvent) {
    event.preventDefault();
    const trimmedLabel = label.trim();
    const trimmedAgent = agent.trim();
    if (!trimmedLabel || !trimmedAgent) {
      error = "Label and agent are required.";
      return;
    }

    saving = true;
    error = "";
    try {
      const normalizedPlugin = pluginId.trim() || null;
      const normalizedModel = model.trim() || null;
      const normalizedEffort: EffortLevel | null = effort === "" ? null : effort;

      if (editingId) {
        const patch: AgentProfilePatch = {
          label: trimmedLabel,
          plugin_id: normalizedPlugin,
          agent: trimmedAgent,
          model: normalizedModel,
          permission_mode: permissionMode,
          sandbox,
          effort: normalizedEffort,
          is_default_review: isDefaultReview,
        };
        await api<AgentProfile>(
          "PATCH",
          `/agent-profiles/${encodeURIComponent(editingId)}`,
          patch,
        );
        showNotice(`Updated profile "${trimmedLabel}".`);
      } else {
        const payload: NewAgentProfile = {
          label: trimmedLabel,
          plugin_id: normalizedPlugin,
          agent: trimmedAgent,
          model: normalizedModel,
          permission_mode: permissionMode,
          sandbox,
          effort: normalizedEffort,
          is_default_review: isDefaultReview,
        };
        await api<AgentProfile>("POST", "/agent-profiles", payload);
        showNotice(`Created profile "${trimmedLabel}".`);
      }
      resetForm();
      await loadAll();
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    } finally {
      saving = false;
    }
  }

  async function handleDelete(profile: AgentProfile) {
    const confirmed = window.confirm(
      `Delete agent profile "${profile.label}"? Plans referencing it will no longer match this profile.`,
    );
    if (!confirmed) return;

    deletingId = profile.id;
    error = "";
    try {
      await api("DELETE", `/agent-profiles/${encodeURIComponent(profile.id)}`);
      if (editingId === profile.id) {
        resetForm();
      }
      showNotice(`Deleted profile "${profile.label}".`);
      await loadAll();
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    } finally {
      deletingId = null;
    }
  }
</script>

<div class="view stack" style="gap: 28px;">
  <div class="settings-layout">
  <section class="stack" style="gap: 12px; min-width: 0;">
    <div class="between">
      <div>
        <h3 style="font-size: 16px;">Agent Profiles</h3>
        <p class="meta" style="margin: 2px 0 0;">
          Normalized runner, model, permission, sandbox, and effort presets for plan reviews and runs.
        </p>
      </div>
      <button type="button" class="small ghost" onclick={() => void loadAll()} disabled={loading}>
        {loading ? "Loading…" : "Refresh"}
      </button>
    </div>

    {#if error}
      <div class="error" role="alert" style="margin: 0;">{error}</div>
    {/if}
    {#if notice}
      <div class="notice" role="status" style="margin: 0;">{notice}</div>
    {/if}

    {#if loading && profiles.length === 0}
      <div class="panel">
        <p class="meta" style="margin: 0;">Loading agent profiles…</p>
      </div>
    {:else if profiles.length === 0}
      <div class="panel empty-profiles">
        <p class="meta" style="margin: 0;">
          No agent profiles saved yet. Create one using the form to configure reusable review and runner presets.
        </p>
      </div>
    {:else}
      <div class="stack" style="gap: 8px;">
        {#each profiles as profile (profile.id)}
          <div class="panel profile-card" class:editing={editingId === profile.id}>
            <div class="between" style="align-items: flex-start; gap: 10px;">
              <div style="min-width: 0;">
                <div class="row" style="gap: 6px;">
                  <strong class="profile-label">{profile.label}</strong>
                  {#if profile.is_default_review}
                    <span class="pill ok">Default review</span>
                  {/if}
                </div>
                <div class="meta mono" style="margin-top: 2px;">
                  {profile.id} · updated {formatTime(profile.updated_at)}
                </div>
              </div>
              <div class="row" style="gap: 6px; flex: none;">
                <button
                  type="button"
                  class="small"
                  onclick={() => startEdit(profile)}
                >
                  Edit
                </button>
                <button
                  type="button"
                  class="small danger"
                  disabled={deletingId === profile.id}
                  onclick={() => void handleDelete(profile)}
                >
                  {deletingId === profile.id ? "Deleting…" : "Delete"}
                </button>
              </div>
            </div>

            <div class="row profile-badges">
              <span class="pill mono">{profile.agent}</span>
              {#if profile.model}
                <span class="pill info mono">{profile.model}</span>
              {/if}
              <span class="pill">{pluginLabel(profile.plugin_id)}</span>
              <span
                class="pill"
                class:warn={profile.permission_mode === "yolo"}
                class:accent={profile.permission_mode === "auto_edit"}
              >
                {permissionLabel(profile.permission_mode)}
              </span>
              {#if profile.sandbox === "off"}
                <span class="pill warn">Sandbox off</span>
              {:else}
                <span class="pill">Sandbox default</span>
              {/if}
              {#if profile.effort}
                <span class="pill mono">effort: {profile.effort}</span>
              {/if}
            </div>
          </div>
        {/each}
      </div>
    {/if}
  </section>

  <aside class="panel detail-sticky">
    <div class="between" style="margin-bottom: 12px;">
      <h2>{editingId ? "Edit Profile" : "New Profile"}</h2>
      {#if editingId}
        <button type="button" class="small ghost" onclick={resetForm}>
          Cancel edit
        </button>
      {/if}
    </div>

    <form class="stack" style="gap: 10px;" onsubmit={handleSubmit}>
      <label class="field">
        Label
        <input
          type="text"
          required
          placeholder="Claude Opus (Herdr)"
          bind:value={label}
        />
      </label>

      <label class="field">
        Runner / Plugin
        <select bind:value={pluginId}>
          <option value="">MCP / Run Queue (none)</option>
          {#each plugins as p (p.id)}
            <option value={p.id}>{p.name} ({p.id})</option>
          {/each}
        </select>
      </label>

      <div class="grid-2">
        <label class="field">
          Agent
          <input
            type="text"
            required
            list="imk-agent-names"
            placeholder="claude"
            bind:value={agent}
          />
          <datalist id="imk-agent-names">
            {#each agentTypes as at (at.id)}
              <option value={at.id}>{at.label}</option>
            {/each}
          </datalist>
        </label>

        <label class="field">
          Model (optional)
          <input
            type="text"
            placeholder="claude-opus-4-6"
            bind:value={model}
          />
        </label>
      </div>

      <label class="field">
        Permissions
        <select bind:value={permissionMode}>
          <option value="ask">Ask before edits</option>
          <option value="auto_edit">Auto-approve edits</option>
          <option value="yolo">Live dangerously — skip approvals</option>
        </select>
      </label>

      <div class="grid-2">
        <label class="field">
          Sandbox
          <select bind:value={sandbox}>
            <option value="default">Default sandbox</option>
            <option value="off">Sandbox off</option>
          </select>
        </label>

        <label class="field">
          Effort
          <select bind:value={effort}>
            <option value="">CLI default</option>
            <option value="low">Low</option>
            <option value="medium">Medium</option>
            <option value="high">High</option>
          </select>
        </label>
      </div>

      {#if isRisky}
        <div class="risk-warning" role="note">
          <strong>Heads up:</strong>
          {#if permissionMode === "yolo" && sandbox === "off"}
            This profile skips approval prompts and disables the sandbox. Use only in trusted environments.
          {:else if permissionMode === "yolo"}
            "Live dangerously" skips interactive approval prompts before running commands or editing files.
          {:else}
            Sandbox is disabled for this profile, allowing unrestricted filesystem and network access where supported.
          {/if}
        </div>
      {/if}

      <label class="row" style="gap: 7px; font-size: 13px; cursor: pointer;">
        <input type="checkbox" bind:checked={isDefaultReview} />
        <span>Default profile for plan reviews</span>
      </label>

      <div class="row" style="margin-top: 4px;">
        <button type="submit" class="primary" disabled={saving}>
          {#if saving}
            Saving…
          {:else if editingId}
            Save changes
          {:else}
            Create profile
          {/if}
        </button>
        {#if editingId}
          <button type="button" onclick={resetForm} disabled={saving}>
            Cancel
          </button>
        {/if}
      </div>
    </form>
  </aside>
  </div>

  <section class="stack agent-types-section" style="gap: 12px; min-width: 0;">
    <div class="between">
      <div>
        <h3 style="font-size: 16px;">Agent Types (CLI definitions)</h3>
        <p class="meta" style="margin: 2px 0 0;">
          Server-backed CLI binaries and flag templates used by runner plugins and profile suggestions.
          {#if usingFallbackAgentTypes}
            <span>Showing built-in defaults (no server definitions returned).</span>
          {/if}
        </p>
      </div>
      <div class="row" style="gap: 6px;">
        <button
          type="button"
          class="small"
          onclick={() => {
            if (showAgentTypeForm && !editingAgentTypeId) {
              resetAgentTypeForm(true);
            } else {
              resetAgentTypeForm(false);
              showAgentTypeForm = true;
            }
          }}
        >
          {showAgentTypeForm && !editingAgentTypeId ? "Close form" : "+ New agent type"}
        </button>
      </div>
    </div>

    {#if agentTypeError}
      <div class="error" role="alert" style="margin: 0;">{agentTypeError}</div>
    {/if}

    {#if showAgentTypeForm}
      <form class="panel stack" style="gap: 10px;" onsubmit={handleAgentTypeSubmit}>
        <div class="between">
          <strong style="font-size: 14px;">
            {editingAgentTypeId ? `Edit Agent Type: ${editingAgentTypeId}` : "New Agent Type"}
          </strong>
          <button
            type="button"
            class="small ghost"
            onclick={() => resetAgentTypeForm(true)}
          >
            Cancel
          </button>
        </div>

        <div class="grid-3">
          <label class="field">
            ID
            <input
              type="text"
              required
              disabled={editingAgentTypeId !== null}
              placeholder="claude"
              bind:value={atId}
            />
          </label>
          <label class="field">
            Label
            <input
              type="text"
              required
              placeholder="Claude Code"
              bind:value={atLabel}
            />
          </label>
          <label class="field">
            Binary
            <input
              type="text"
              required
              placeholder="claude"
              bind:value={atBin}
            />
          </label>
        </div>

        <div class="grid-3">
          <label class="field">
            Subcommand
            <input
              type="text"
              placeholder="exec (space or comma separated)"
              bind:value={atSubcommand}
            />
          </label>
          <label class="field">
            Model flag
            <input
              type="text"
              placeholder="--model"
              bind:value={atModelFlag}
            />
          </label>
          <label class="field">
            Prompt flag
            <input
              type="text"
              placeholder="-p"
              bind:value={atPromptFlag}
            />
          </label>
        </div>

        <div class="grid-3">
          <label class="field">
            Effort flag
            <input
              type="text"
              placeholder="--effort"
              bind:value={atEffortFlag}
            />
          </label>
          <label class="field">
            MCP approve args
            <input
              type="text"
              placeholder="--allowedTools mcp__imk"
              bind:value={atMcpApproveArgs}
            />
          </label>
          <label class="field">
            Extra args
            <input
              type="text"
              placeholder="--verbose"
              bind:value={atExtraArgs}
            />
          </label>
        </div>

        <div class="grid-2">
          <label class="field">
            Ask mode args
            <input
              type="text"
              placeholder="space or comma separated"
              bind:value={atAskArgs}
            />
          </label>
          <label class="field">
            Auto-edit mode args
            <input
              type="text"
              placeholder="--permission-mode acceptEdits"
              bind:value={atAutoEditArgs}
            />
          </label>
          <label class="field">
            Yolo mode args
            <input
              type="text"
              placeholder="--dangerously-skip-permissions"
              bind:value={atYoloArgs}
            />
          </label>
          <label class="field">
            Sandbox off args
            <input
              type="text"
              placeholder="--no-sandbox"
              bind:value={atSandboxOffArgs}
            />
          </label>
        </div>

        <div class="row" style="gap: 8px; margin-top: 2px;">
          <button type="submit" class="primary small" disabled={savingAgentType}>
            {#if savingAgentType}
              Saving…
            {:else if editingAgentTypeId}
              Save agent type
            {:else}
              Create agent type
            {/if}
          </button>
          <button
            type="button"
            class="small"
            disabled={savingAgentType}
            onclick={() => resetAgentTypeForm(true)}
          >
            Cancel
          </button>
        </div>
      </form>
    {/if}

    <div class="agent-types-grid">
      {#each agentTypes as at (at.id)}
        <div class="panel profile-card" class:editing={editingAgentTypeId === at.id}>
          <div class="between" style="align-items: flex-start; gap: 10px;">
            <div style="min-width: 0;">
              <div class="row" style="gap: 6px;">
                <strong class="profile-label">{at.label}</strong>
                <span class="pill mono">{at.id}</span>
              </div>
              <div class="meta mono" style="margin-top: 2px;">
                bin: {at.bin}{#if at.subcommand.length > 0} {at.subcommand.join(" ")}{/if}{#if at.updated_at > 0} · updated {formatTime(at.updated_at)}{/if}
              </div>
            </div>
            <div class="row" style="gap: 6px; flex: none;">
              <button
                type="button"
                class="small"
                onclick={() => startEditAgentType(at)}
              >
                Edit
              </button>
              <button
                type="button"
                class="small danger"
                disabled={deletingAgentTypeId === at.id}
                onclick={() => void handleDeleteAgentType(at)}
              >
                {deletingAgentTypeId === at.id ? "Deleting…" : "Delete"}
              </button>
            </div>
          </div>

          <div class="row profile-badges">
            {#if at.model_flag}
              <span class="pill mono">model: {at.model_flag}</span>
            {/if}
            {#if at.prompt_flag}
              <span class="pill mono">prompt: {at.prompt_flag}</span>
            {/if}
            {#if at.effort_flag}
              <span class="pill mono">effort: {at.effort_flag}</span>
            {/if}
            {#if at.mcp_approve_args.length > 0}
              <span class="pill info mono">mcp: {at.mcp_approve_args.join(" ")}</span>
            {/if}
            {#if at.ask_args.length > 0}
              <span class="pill mono">ask: {at.ask_args.join(" ")}</span>
            {/if}
            {#if at.auto_edit_args.length > 0}
              <span class="pill accent mono">auto_edit: {at.auto_edit_args.join(" ")}</span>
            {/if}
            {#if at.yolo_args.length > 0}
              <span class="pill warn mono">yolo: {at.yolo_args.join(" ")}</span>
            {/if}
            {#if at.sandbox_off_args.length > 0}
              <span class="pill warn mono">sandbox_off: {at.sandbox_off_args.join(" ")}</span>
            {/if}
            {#if at.extra_args.length > 0}
              <span class="pill mono">extra: {at.extra_args.join(" ")}</span>
            {/if}
            {#if !at.model_flag && !at.prompt_flag && !at.effort_flag && at.mcp_approve_args.length === 0 && at.ask_args.length === 0 && at.auto_edit_args.length === 0 && at.yolo_args.length === 0 && at.sandbox_off_args.length === 0 && at.extra_args.length === 0}
              <span class="meta" style="font-size: 12px;">No custom CLI flags configured.</span>
            {/if}
          </div>
        </div>
      {/each}
    </div>
  </section>
</div>

<style>
  .settings-layout {
    display: grid;
    grid-template-columns: minmax(320px, 1.35fr) minmax(300px, 1fr);
    gap: 18px;
    align-items: start;
  }
  .empty-profiles {
    border-style: dashed;
    border-color: var(--border-strong);
    padding: 20px;
    text-align: center;
  }
  .profile-card {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .profile-card.editing {
    border-color: var(--running-border);
    box-shadow: 0 0 0 1px var(--running-border), var(--shadow-xs);
  }
  .profile-label {
    font-size: 14px;
    color: var(--text);
  }
  .profile-badges {
    gap: 6px;
  }
  .risk-warning {
    padding: 8px 10px;
    border-radius: 7px;
    background: var(--warn-bg);
    color: var(--warn-text);
    border: 1px solid var(--warn-border);
    font-size: 12.5px;
    line-height: 1.4;
  }
  .agent-types-section {
    border-top: 1px solid var(--border);
    padding-top: 20px;
  }
  .agent-types-grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(320px, 1fr));
    gap: 10px;
  }
  .grid-3 {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 10px;
  }
  @media (max-width: 900px) {
    .settings-layout {
      grid-template-columns: 1fr;
    }
    .grid-3 {
      grid-template-columns: 1fr;
    }
  }
</style>
