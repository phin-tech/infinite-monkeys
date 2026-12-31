<script lang="ts">
  import { api, formatTime } from "../lib/api";
  import { toast, toastError } from "../lib/toasts.svelte";
  import ServerConnectionCard from "./ServerConnectionCard.svelte";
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
    Run,
    SandboxMode,
    Worker,
  } from "../lib/types";

  type SettingsSection = "profiles" | "agent_types" | "plugins";

  const DEFAULT_AGENT_TYPES: AgentType[] = [
    {
      id: "claude",
      label: "Claude Code",
      bin: "claude",
      subcommand: [],
      model_flag: null,
      prompt_flag: null,
      print_prompt_flag: null,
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
      print_prompt_flag: null,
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
      print_prompt_flag: null,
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
      print_prompt_flag: null,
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
      print_prompt_flag: null,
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
      print_prompt_flag: null,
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
      print_prompt_flag: null,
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
      print_prompt_flag: null,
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

  let activeSection = $state<SettingsSection>("profiles");

  let profiles = $state<AgentProfile[]>([]);
  let agentTypes = $state<AgentType[]>(DEFAULT_AGENT_TYPES);
  let usingFallbackAgentTypes = $state(false);
  let plugins = $state<PluginInfo[]>([]);
  let workers = $state<Worker[]>([]);
  let activeRuns = $state<Run[]>([]);
  let queuedRuns = $state<Run[]>([]);
  let loading = $state(false);
  let saving = $state(false);
  let deletingId = $state<string | null>(null);
  let deletingWorkerId = $state<string | null>(null);

  // Agent Type form state
  let editingAgentTypeId = $state<string | null>(null);
  let savingAgentType = $state(false);
  let deletingAgentTypeId = $state<string | null>(null);
  let atId = $state("");
  let atLabel = $state("");
  let atBin = $state("");
  let atSubcommand = $state("");
  let atModelFlag = $state("");
  let atPromptFlag = $state("");
  let atPrintPromptFlag = $state("");
  let atEffortFlag = $state("");
  let atMcpApproveArgs = $state("");
  let atAskArgs = $state("");
  let atAutoEditArgs = $state("");
  let atYoloArgs = $state("");
  let atSandboxOffArgs = $state("");
  let atExtraArgs = $state("");

  // Create / Edit Profile form state
  const KNOWN_DEFAULT_ROLES = new Set(["plan_review", "build", "code_review"]);
  let editingId = $state<string | null>(null);
  let label = $state("");
  let pluginId = $state("");
  let agent = $state("claude");
  let model = $state("");
  let permissionMode = $state<PermissionMode>("ask");
  let sandbox = $state<SandboxMode>("default");
  let effort = $state<"" | EffortLevel>("");
  let isDefaultReview = $state(false);
  let isDefaultBuild = $state(false);
  let isDefaultCodeReview = $state(false);
  let otherDefaultRoles = $state<string[]>([]);

  function profileRoles(p: AgentProfile): string[] {
    return Array.isArray(p.default_roles) ? p.default_roles : [];
  }

  function hasDefaultRole(p: AgentProfile, role: string): boolean {
    return profileRoles(p).includes(role);
  }

  function isReviewDefault(p: AgentProfile): boolean {
    return p.is_default_review || hasDefaultRole(p, "plan_review");
  }

  function isBuildDefault(p: AgentProfile): boolean {
    return p.is_default_build || hasDefaultRole(p, "build");
  }

  function isCodeReviewDefault(p: AgentProfile): boolean {
    return hasDefaultRole(p, "code_review");
  }

  function computeDefaultRoles(): string[] {
    const roles: string[] = [...otherDefaultRoles];
    if (isDefaultReview && !roles.includes("plan_review")) {
      roles.push("plan_review");
    }
    if (isDefaultBuild && !roles.includes("build")) {
      roles.push("build");
    }
    if (isDefaultCodeReview && !roles.includes("code_review")) {
      roles.push("code_review");
    }
    return roles;
  }

  let isRisky = $derived(permissionMode === "yolo" || sandbox === "off");
  let defaultReviewProfile = $derived(
    profiles.find((p) => isReviewDefault(p)) ?? null,
  );
  let defaultBuildProfile = $derived(
    profiles.find((p) => isBuildDefault(p)) ?? null,
  );
  let defaultCodeReviewProfile = $derived(
    profiles.find((p) => isCodeReviewDefault(p)) ?? null,
  );
  let unrestrictedProfilesCount = $derived(
    profiles.filter(
      (p) => p.permission_mode === "yolo" || p.sandbox === "off",
    ).length,
  );

  let profileCountsByAgentType = $derived.by(() => {
    const counts = new Map<string, number>();
    for (const p of profiles) {
      counts.set(p.agent, (counts.get(p.agent) ?? 0) + 1);
    }
    return counts;
  });

  let profileCountsByPlugin = $derived.by(() => {
    const counts = new Map<string, number>();
    for (const p of profiles) {
      const key = p.plugin_id ?? "__queue__";
      counts.set(key, (counts.get(key) ?? 0) + 1);
    }
    return counts;
  });

  let queueProfileCount = $derived(profileCountsByPlugin.get("__queue__") ?? 0);
  let onlineWorkerCount = $derived(workers.filter((w) => w.online).length);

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
    isDefaultBuild = false;
    isDefaultCodeReview = false;
    otherDefaultRoles = [];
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
    isDefaultReview = isReviewDefault(profile);
    isDefaultBuild = isBuildDefault(profile);
    isDefaultCodeReview = isCodeReviewDefault(profile);
    otherDefaultRoles = profileRoles(profile).filter(
      (r) => !KNOWN_DEFAULT_ROLES.has(r),
    );
    activeSection = "profiles";
  }

  function useAgentTypeInProfile(agentTypeId: string) {
    resetForm();
    agent = agentTypeId;
    activeSection = "profiles";
  }

  function usePluginInProfile(targetPluginId: string) {
    resetForm();
    pluginId = targetPluginId;
    activeSection = "profiles";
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

  function resetAgentTypeForm() {
    editingAgentTypeId = null;
    atId = "";
    atLabel = "";
    atBin = "";
    atSubcommand = "";
    atModelFlag = "";
    atPromptFlag = "";
    atPrintPromptFlag = "";
    atEffortFlag = "";
    atMcpApproveArgs = "";
    atAskArgs = "";
    atAutoEditArgs = "";
    atYoloArgs = "";
    atSandboxOffArgs = "";
    atExtraArgs = "";
  }

  function startEditAgentType(at: AgentType) {
    editingAgentTypeId = at.id;
    atId = at.id;
    atLabel = at.label;
    atBin = at.bin;
    atSubcommand = formatArgs(at.subcommand);
    atModelFlag = at.model_flag ?? "";
    atPromptFlag = at.prompt_flag ?? "";
    atPrintPromptFlag = at.print_prompt_flag ?? "";
    atEffortFlag = at.effort_flag ?? "";
    atMcpApproveArgs = formatArgs(at.mcp_approve_args);
    atAskArgs = formatArgs(at.ask_args);
    atAutoEditArgs = formatArgs(at.auto_edit_args);
    atYoloArgs = formatArgs(at.yolo_args);
    atSandboxOffArgs = formatArgs(at.sandbox_off_args);
    atExtraArgs = formatArgs(at.extra_args);
    activeSection = "agent_types";
  }

  async function loadAll() {
    loading = true;
    try {
      const [profilesRes, pluginsRes, agentTypesRes, workersRes, runningRes, queuedRes] =
        await Promise.allSettled([
          api<AgentProfile[]>("GET", "/agent-profiles"),
          api<PluginInfo[]>("GET", "/plugins"),
          api<AgentType[]>("GET", "/agent-types"),
          api<Worker[]>("GET", "/workers"),
          api<Run[]>("GET", "/runs?status=running&limit=20"),
          api<Run[]>("GET", "/runs?status=queued&limit=20"),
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
      workers =
        workersRes.status === "fulfilled" && Array.isArray(workersRes.value)
          ? workersRes.value
          : [];
      activeRuns =
        runningRes.status === "fulfilled" && Array.isArray(runningRes.value)
          ? runningRes.value
          : [];
      queuedRuns =
        queuedRes.status === "fulfilled" && Array.isArray(queuedRes.value)
          ? queuedRes.value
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
      toastError(err instanceof Error ? err.message : String(err));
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
      toastError("ID, label, and binary are required.");
      return;
    }

    savingAgentType = true;
    try {
      const common = {
        label: trimmedLabel,
        bin: trimmedBin,
        subcommand: parseArgs(atSubcommand),
        model_flag: atModelFlag.trim() || null,
        prompt_flag: atPromptFlag.trim() || null,
        print_prompt_flag: atPrintPromptFlag.trim() || null,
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
        toast(`Updated agent type "${trimmedId}".`);
      } else {
        const payload: NewAgentType = { id: trimmedId, ...common };
        await api<AgentType>("POST", "/agent-types", payload);
        toast(`Created agent type "${trimmedId}".`);
      }
      resetAgentTypeForm();
      await loadAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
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
    try {
      await api("DELETE", `/agent-types/${encodeURIComponent(at.id)}`);
      if (editingAgentTypeId === at.id) {
        resetAgentTypeForm();
      }
      toast(`Deleted agent type "${at.id}".`);
      await loadAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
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
      toastError("Label and agent are required.");
      return;
    }

    saving = true;
    try {
      const normalizedPlugin = pluginId.trim() || null;
      const normalizedModel = model.trim() || null;
      const normalizedEffort: EffortLevel | null = effort === "" ? null : effort;

      const defaultRoles = computeDefaultRoles();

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
          is_default_build: isDefaultBuild,
          default_roles: defaultRoles,
        };
        await api<AgentProfile>(
          "PATCH",
          `/agent-profiles/${encodeURIComponent(editingId)}`,
          patch,
        );
        toast(`Updated profile "${trimmedLabel}".`);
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
          is_default_build: isDefaultBuild,
          default_roles: defaultRoles,
        };
        await api<AgentProfile>("POST", "/agent-profiles", payload);
        toast(`Created profile "${trimmedLabel}".`);
      }
      resetForm();
      await loadAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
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
    try {
      await api("DELETE", `/agent-profiles/${encodeURIComponent(profile.id)}`);
      if (editingId === profile.id) {
        resetForm();
      }
      toast(`Deleted profile "${profile.label}".`);
      await loadAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      deletingId = null;
    }
  }

  async function handleDeleteWorker(worker: Worker) {
    const confirmed = window.confirm(
      `Remove worker "${worker.name}" (${worker.id})? It will need to re-register before claiming runs again.`,
    );
    if (!confirmed) return;

    deletingWorkerId = worker.id;
    try {
      await api("DELETE", `/workers/${encodeURIComponent(worker.id)}`);
      toast(`Removed worker "${worker.name}".`);
      await loadAll();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      deletingWorkerId = null;
    }
  }
</script>

<div class="settings-shell">
  <div style="padding: 14px 20px 0;">
    <ServerConnectionCard onConnected={() => window.location.reload()} />
  </div>
  <!-- Top Header & Section Sub-Nav -->
  <div class="plan-header-shell">
    <div class="plan-header-body">
      <div class="plan-title-row">
        <div class="plan-title-group">
          <h3 class="plan-title">Settings</h3>
          {#if defaultReviewProfile}
            <span class="pill ok">
              Default review: {defaultReviewProfile.label}
            </span>
          {/if}
          {#if defaultBuildProfile}
            <span class="pill info">
              Default build: {defaultBuildProfile.label}
            </span>
          {/if}
          {#if defaultCodeReviewProfile}
            <span class="pill accent">
              Default code review: {defaultCodeReviewProfile.label}
            </span>
          {/if}
          {#if usingFallbackAgentTypes}
            <span class="pill warn">Built-in CLI defaults</span>
          {/if}
        </div>

        <div class="plan-util-actions">
          <button
            type="button"
            class="ghost small"
            onclick={() => void loadAll()}
            disabled={loading}
          >
            {loading ? "Loading…" : "Refresh"}
          </button>
        </div>
      </div>

      <div class="plan-meta-row">
        <p class="plan-summary">
          Normalized runner profiles, CLI binary flag templates, and discovered runner plugins for plan reviews and workflow runs.
        </p>
        <div class="stat-strip compact" aria-label="Settings overview">
          <span class="stat-chip">
            profiles <strong>{profiles.length}</strong>
          </span>
          <span class="stat-chip">
            agent types <strong>{agentTypes.length}</strong>
          </span>
          <span class="stat-chip">
            plugins <strong>{plugins.length}</strong>
          </span>
          <span class="stat-chip">
            workers <strong>{workers.length}</strong>
          </span>
        </div>
      </div>
    </div>

    <div class="plan-subnav">
      <div class="plan-tabs" role="tablist" aria-label="Settings sections">
        <button
          type="button"
          class={["plan-tab", { active: activeSection === "profiles" }]}
          role="tab"
          aria-selected={activeSection === "profiles"}
          onclick={() => (activeSection = "profiles")}
        >
          <svg
            class="plan-tab-icon"
            viewBox="0 0 24 24"
            width="15"
            height="15"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <path d="M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2" />
            <circle cx="9" cy="7" r="4" />
            <path d="M22 21v-2a4 4 0 0 0-3-3.87" />
            <path d="M16 3.13a4 4 0 0 1 0 7.75" />
          </svg>
          <span>Agent Profiles</span>
          <span class="tab-badge mono">{profiles.length}</span>
        </button>

        <button
          type="button"
          class={["plan-tab", { active: activeSection === "agent_types" }]}
          role="tab"
          aria-selected={activeSection === "agent_types"}
          onclick={() => (activeSection = "agent_types")}
        >
          <svg
            class="plan-tab-icon"
            viewBox="0 0 24 24"
            width="15"
            height="15"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <polyline points="4 17 10 11 4 5" />
            <line x1="12" y1="19" x2="20" y2="19" />
          </svg>
          <span>Agent Types</span>
          <span class="tab-badge mono">{agentTypes.length}</span>
        </button>

        <button
          type="button"
          class={["plan-tab", { active: activeSection === "plugins" }]}
          role="tab"
          aria-selected={activeSection === "plugins"}
          onclick={() => (activeSection = "plugins")}
        >
          <svg
            class="plan-tab-icon"
            viewBox="0 0 24 24"
            width="15"
            height="15"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <path d="M12 2v4" />
            <path d="m6.8 15-3.5 2" />
            <path d="m20.7 17-3.5-2" />
            <path d="M6.8 9 3.3 7" />
            <path d="m20.7 7-3.5 2" />
            <circle cx="12" cy="12" r="4" />
          </svg>
          <span>Runners / Plugins</span>
          <span class="tab-badge mono">{plugins.length + workers.length}</span>
        </button>
      </div>

      <div class="plan-subnav-actions">
        {#if activeSection === "profiles"}
          {#if editingId}
            <span class="pill info">Editing profile</span>
            <span class="subnav-sep" aria-hidden="true"></span>
            <button type="button" class="small" onclick={resetForm}>
              + New Profile
            </button>
          {:else}
            <span class={["pill", { ok: profiles.length > 0 }]}>
              {profiles.length} saved
            </span>
          {/if}
        {:else if activeSection === "agent_types"}
          {#if editingAgentTypeId}
            <span class="pill info mono">Editing {editingAgentTypeId}</span>
            <span class="subnav-sep" aria-hidden="true"></span>
            <button type="button" class="small" onclick={resetAgentTypeForm}>
              + New Agent Type
            </button>
          {:else if usingFallbackAgentTypes}
            <span class="pill warn">Built-in defaults</span>
          {:else}
            <span class="pill ok">Server definitions</span>
          {/if}
        {:else}
          <span class={["pill", { ok: onlineWorkerCount > 0 || plugins.length > 0 }]}>
            {workers.length > 0
              ? `${onlineWorkerCount} online · ${plugins.length} loaded`
              : plugins.length > 0
                ? `${plugins.length} loaded`
                : "MCP / Queue mode"}
          </span>
          <span class="subnav-sep" aria-hidden="true"></span>
          <button
            type="button"
            class="primary small"
            onclick={() => usePluginInProfile("")}
          >
            + New Profile
          </button>
        {/if}
      </div>
    </div>
  </div>

  {#if activeSection === "profiles"}
    <!-- Agent Profiles Section -->
    <div class="settings-workspace">
      <section class="stack" style="gap: 10px; min-width: 0;">
        <div class="milestone-head" style="margin-bottom: 0;">
          <div class="row" style="gap: 8px;">
            <h3>Agent Profiles</h3>
            <span class="pill num">{profiles.length}</span>
            {#if unrestrictedProfilesCount > 0}
              <span class="pill warn num">
                {unrestrictedProfilesCount} unrestricted
              </span>
            {/if}
          </div>
          <span class="meta">
            Runner, model, permission, sandbox, and effort presets
          </span>
        </div>

        {#if loading && profiles.length === 0}
          <div class="panel">
            <p class="meta" style="margin: 0;">Loading agent profiles…</p>
          </div>
        {:else if profiles.length === 0}
          <div class="empty-box">
            <p class="empty-box-title">No agent profiles saved yet</p>
            <p class="meta" style="margin: 0;">
              Create a profile in the panel on the right to configure reusable plan review and workflow runner presets.
            </p>
          </div>
        {:else}
          <div class="stack" style="gap: 8px;">
            {#each profiles as profile (profile.id)}
              <div
                class={[
                  "panel profile-card",
                  { editing: editingId === profile.id },
                ]}
              >
                <div class="between" style="align-items: flex-start; gap: 10px;">
                  <div style="min-width: 0;">
                    <div class="row" style="gap: 6px;">
                      <strong class="profile-label">{profile.label}</strong>
                      {#if isReviewDefault(profile)}
                        <span class="pill ok">Default review</span>
                      {/if}
                      {#if isBuildDefault(profile)}
                        <span class="pill info">Default build</span>
                      {/if}
                      {#if isCodeReviewDefault(profile)}
                        <span class="pill accent">Default code review</span>
                      {/if}
                      {#if editingId === profile.id}
                        <span class="pill info">Editing</span>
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
                    class={[
                      "pill",
                      {
                        warn: profile.permission_mode === "yolo",
                        accent: profile.permission_mode === "auto_edit",
                      },
                    ]}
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
                  {#each profileRoles(profile) as role (role)}
                    <span class="pill mono">role: {role}</span>
                  {/each}
                </div>
              </div>
            {/each}
          </div>
        {/if}
      </section>

      <aside class="settings-rail">
        <div class="panel settings-form-card stack">
          <div class="between">
            <h3 class="rail-card-title">
              {editingId ? "Edit Profile" : "New Profile"}
            </h3>
            {#if editingId}
              <button type="button" class="small ghost" onclick={resetForm}>
                Cancel edit
              </button>
            {/if}
          </div>

          <p class="meta" style="margin: 0;">
            Bind a runner plugin, agent CLI, model, and execution permissions into a named preset.
          </p>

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

            <fieldset class="roles-fieldset">
              <legend class="roles-legend">Default roles</legend>
              <div class="stack" style="gap: 6px;">
                <label
                  class="row"
                  style="gap: 7px; font-size: 13px; cursor: pointer;"
                >
                  <input type="checkbox" bind:checked={isDefaultReview} />
                  <span>Plan reviews</span>
                </label>
                <label
                  class="row"
                  style="gap: 7px; font-size: 13px; cursor: pointer;"
                >
                  <input type="checkbox" bind:checked={isDefaultBuild} />
                  <span>Builds</span>
                </label>
                <label
                  class="row"
                  style="gap: 7px; font-size: 13px; cursor: pointer;"
                >
                  <input type="checkbox" bind:checked={isDefaultCodeReview} />
                  <span>Code reviews</span>
                </label>
              </div>
              {#if otherDefaultRoles.length > 0}
                <div class="row" style="gap: 4px; margin-top: 6px;">
                  <span class="meta" style="font-size: 11.5px;">Preserved:</span>
                  {#each otherDefaultRoles as role (role)}
                    <span class="pill mono" style="font-size: 11px;">{role}</span>
                  {/each}
                </div>
              {/if}
            </fieldset>

            <div class="row" style="margin-top: 2px;">
              <button type="submit" class="primary small" disabled={saving}>
                {#if saving}
                  Saving…
                {:else if editingId}
                  Save changes
                {:else}
                  Create profile
                {/if}
              </button>
              {#if editingId}
                <button
                  type="button"
                  class="small"
                  onclick={resetForm}
                  disabled={saving}
                >
                  Cancel
                </button>
              {/if}
            </div>
          </form>
        </div>
      </aside>
    </div>
  {:else if activeSection === "agent_types"}
    <!-- Agent Types Section -->
    <div class="settings-workspace">
      <section class="stack" style="gap: 10px; min-width: 0;">
        <div class="milestone-head" style="margin-bottom: 0;">
          <div class="row" style="gap: 8px;">
            <h3>Agent Types (CLI Definitions)</h3>
            <span class="pill num">{agentTypes.length}</span>
          </div>
          <span class="meta">
            Binaries and flag templates for runner plugins
          </span>
        </div>

        {#if usingFallbackAgentTypes}
          <div class="fallback-banner" role="status">
            Showing built-in CLI defaults (no server definitions returned). Save or edit an agent type on the right to persist custom flags.
          </div>
        {/if}

        <div class="stack" style="gap: 8px;">
          {#each agentTypes as at (at.id)}
            <div
              class={[
                "panel profile-card",
                { editing: editingAgentTypeId === at.id },
              ]}
            >
              <div class="between" style="align-items: flex-start; gap: 10px;">
                <div style="min-width: 0;">
                  <div class="row" style="gap: 6px;">
                    <strong class="profile-label">{at.label}</strong>
                    <span class="pill mono">{at.id}</span>
                    {#if (profileCountsByAgentType.get(at.id) ?? 0) > 0}
                      <span class="pill num">
                        {profileCountsByAgentType.get(at.id)} profile{profileCountsByAgentType.get(at.id) === 1 ? "" : "s"}
                      </span>
                    {/if}
                    {#if editingAgentTypeId === at.id}
                      <span class="pill info">Editing</span>
                    {/if}
                  </div>
                  <div class="meta mono" style="margin-top: 2px;">
                    bin: {at.bin}{#if at.subcommand.length > 0} {at.subcommand.join(" ")}{/if}{#if at.updated_at > 0} · updated {formatTime(at.updated_at)}{/if}
                  </div>
                </div>
                <div class="row" style="gap: 6px; flex: none;">
                  <button
                    type="button"
                    class="ghost small"
                    onclick={() => useAgentTypeInProfile(at.id)}
                  >
                    + Profile
                  </button>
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
                {#if at.print_prompt_flag}
                  <span class="pill mono">print: {at.print_prompt_flag}</span>
                {/if}
                {#if at.effort_flag}
                  <span class="pill mono">effort: {at.effort_flag}</span>
                {/if}
                {#if at.mcp_approve_args.length > 0}
                  <span class="pill info mono">
                    mcp: {at.mcp_approve_args.join(" ")}
                  </span>
                {/if}
                {#if at.ask_args.length > 0}
                  <span class="pill mono">ask: {at.ask_args.join(" ")}</span>
                {/if}
                {#if at.auto_edit_args.length > 0}
                  <span class="pill accent mono">
                    auto_edit: {at.auto_edit_args.join(" ")}
                  </span>
                {/if}
                {#if at.yolo_args.length > 0}
                  <span class="pill warn mono">
                    yolo: {at.yolo_args.join(" ")}
                  </span>
                {/if}
                {#if at.sandbox_off_args.length > 0}
                  <span class="pill warn mono">
                    sandbox_off: {at.sandbox_off_args.join(" ")}
                  </span>
                {/if}
                {#if at.extra_args.length > 0}
                  <span class="pill mono">extra: {at.extra_args.join(" ")}</span>
                {/if}
                {#if !at.model_flag && !at.prompt_flag && !at.print_prompt_flag && !at.effort_flag && at.mcp_approve_args.length === 0 && at.ask_args.length === 0 && at.auto_edit_args.length === 0 && at.yolo_args.length === 0 && at.sandbox_off_args.length === 0 && at.extra_args.length === 0}
                  <span class="meta" style="font-size: 12px;">
                    No custom CLI flags configured.
                  </span>
                {/if}
              </div>
            </div>
          {/each}
        </div>
      </section>

      <aside class="settings-rail">
        <div class="panel settings-form-card stack">
          <div class="between">
            <h3 class="rail-card-title">
              {editingAgentTypeId
                ? `Edit Agent Type: ${editingAgentTypeId}`
                : "New Agent Type"}
            </h3>
            {#if editingAgentTypeId}
              <button
                type="button"
                class="small ghost"
                onclick={resetAgentTypeForm}
              >
                Cancel edit
              </button>
            {/if}
          </div>

          <p class="meta" style="margin: 0;">
            Configure the CLI binary, subcommands, and flag templates mapped from profile permissions and sandbox settings.
          </p>

          <form
            class="stack"
            style="gap: 10px;"
            onsubmit={handleAgentTypeSubmit}
          >
            <div class="grid-2">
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
                Binary
                <input
                  type="text"
                  required
                  placeholder="claude"
                  bind:value={atBin}
                />
              </label>
            </div>

            <label class="field">
              Label
              <input
                type="text"
                required
                placeholder="Claude Code"
                bind:value={atLabel}
              />
            </label>

            <div class="grid-2">
              <label class="field">
                Subcommand
                <input
                  type="text"
                  placeholder="exec (space/comma)"
                  bind:value={atSubcommand}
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

            <label class="field">
              Print prompt flag (build)
              <input
                type="text"
                placeholder="-p"
                bind:value={atPrintPromptFlag}
              />
            </label>

            <div class="grid-2">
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
            </div>

            <div class="grid-2">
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

            <div class="row" style="margin-top: 2px;">
              <button
                type="submit"
                class="primary small"
                disabled={savingAgentType}
              >
                {#if savingAgentType}
                  Saving…
                {:else if editingAgentTypeId}
                  Save agent type
                {:else}
                  Create agent type
                {/if}
              </button>
              {#if editingAgentTypeId || atId || atLabel || atBin}
                <button
                  type="button"
                  class="small"
                  disabled={savingAgentType}
                  onclick={resetAgentTypeForm}
                >
                  {editingAgentTypeId ? "Cancel" : "Reset"}
                </button>
              {/if}
            </div>
          </form>
        </div>
      </aside>
    </div>
  {:else}
    <!-- Runners / Plugins Section -->
    <div class="settings-workspace">
      <section class="stack" style="gap: 10px; min-width: 0;">
        <div class="milestone-head" style="margin-bottom: 0;">
          <div class="row" style="gap: 8px;">
            <h3>Active Work</h3>
            <span class={["pill num", { ok: activeRuns.length > 0 }]}>
              {activeRuns.length} running
            </span>
            <span class="pill num">{queuedRuns.length} queued</span>
          </div>
          <span class="meta">
            Runs currently claimed by workers or waiting in queue
          </span>
        </div>

        {#if activeRuns.length === 0 && queuedRuns.length === 0}
          <div class="empty-box">
            <p class="empty-box-title">All quiet</p>
            <p class="meta" style="margin: 0;">
              No running or queued runs right now.
            </p>
          </div>
        {:else}
          <div class="stack" style="gap: 8px;">
            {#each [...activeRuns, ...queuedRuns] as run (run.id)}
              <div class="panel profile-card">
                <div class="between" style="align-items: flex-start; gap: 10px;">
                  <div style="min-width: 0;">
                    <div class="row" style="gap: 6px; flex-wrap: wrap;">
                      <span class={["pill", { ok: run.status === "running", info: run.status === "queued" }]}>
                        {run.status}
                      </span>
                      <strong class="profile-label mono">{run.id}</strong>
                      <span class="pill mono">{run.agent_name}</span>
                      {#if run.issue_id}
                        <span class="pill info mono">{run.issue_id}</span>
                      {/if}
                      {#if run.project_id}
                        <span class="pill mono">{run.project_id}</span>
                      {/if}
                    </div>
                    <div class="meta mono" style="margin-top: 3px;">
                      {#if run.status === "running"}
                        claimed by {run.claimed_by || "unknown"} · started {formatTime(run.started_at || run.created_at)}
                      {:else}
                        queued {formatTime(run.created_at)}
                      {/if}
                    </div>
                  </div>
                </div>
                {#if run.prompt}
                  <div class="meta" style="margin-top: 6px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis;">
                    {run.prompt}
                  </div>
                {/if}
              </div>
            {/each}
          </div>
        {/if}

        <div class="milestone-head" style="margin-bottom: 0; margin-top: 6px;">
          <div class="row" style="gap: 8px;">
            <h3>Registered Workers</h3>
            <span class="pill num">{workers.length}</span>
            {#if onlineWorkerCount > 0}
              <span class="pill ok num">{onlineWorkerCount} online</span>
            {/if}
          </div>
          <span class="meta">
            External pull-based workers registered with this server
          </span>
        </div>

        {#if workers.length === 0}
          <div class="empty-box">
            <p class="empty-box-title">No workers registered yet</p>
            <p class="meta" style="margin: 0;">
              External runners (such as the Herdr mod or <span class="mono">monkeys plugin-worker</span>) appear here once they check in with <span class="mono">POST /workers/heartbeat</span>.
            </p>
          </div>
        {:else}
          <div class="stack" style="gap: 8px;">
            {#each workers as worker (worker.id)}
              <div class="panel profile-card">
                <div class="between" style="align-items: flex-start; gap: 10px;">
                  <div style="min-width: 0;">
                    <div class="row" style="gap: 6px; flex-wrap: wrap;">
                      <span
                        class={["worker-dot", { online: worker.online }]}
                        title={worker.online ? "Online" : "Offline"}
                        aria-label={worker.online ? "Online" : "Offline"}
                      ></span>
                      <strong class="profile-label">{worker.name}</strong>
                      <span class="pill mono">{worker.kind}</span>
                      <span class="pill">{worker.owner}</span>
                      <span class={["pill", { ok: worker.online }]}>
                        {worker.online ? "Online" : "Offline"}
                      </span>
                    </div>
                    <div class="meta mono" style="margin-top: 3px;">
                      last seen {formatTime(worker.last_seen_at)}
                    </div>
                  </div>
                  <button
                    type="button"
                    class="small danger"
                    style="flex: none;"
                    disabled={deletingWorkerId === worker.id}
                    onclick={() => void handleDeleteWorker(worker)}
                  >
                    {deletingWorkerId === worker.id ? "Removing…" : "Remove"}
                  </button>
                </div>

                <div class="row profile-badges">
                  {#if worker.repos.length > 0}
                    {#each worker.repos as repo (repo)}
                      <span class="pill info mono">{repo}</span>
                    {/each}
                  {:else}
                    <span class="meta" style="font-size: 12px;">
                      No repos advertised.
                    </span>
                  {/if}
                </div>
              </div>
            {/each}
          </div>
        {/if}

        <div class="milestone-head" style="margin-bottom: 0; margin-top: 6px;">
          <div class="row" style="gap: 8px;">
            <h3>Runners &amp; Plugins</h3>
            <span class="pill num">{plugins.length} loaded</span>
          </div>
          <span class="meta">
            Built-in run queue and discovered plugin runners
          </span>
        </div>

        <!-- Built-in MCP / Run Queue Card -->
        <div class="panel profile-card">
          <div class="between" style="align-items: flex-start; gap: 10px;">
            <div style="min-width: 0;">
              <div class="row" style="gap: 6px;">
                <strong class="profile-label">MCP / Run Queue</strong>
                <span class="pill ok">Built-in</span>
                <span class="pill num">
                  {queueProfileCount} profile{queueProfileCount === 1 ? "" : "s"}
                </span>
              </div>
              <div class="meta" style="margin-top: 3px;">
                Pull-based execution queue consumed by connected MCP agents (<span class="mono">next_run</span> / <span class="mono">finish_run</span>) or external <span class="mono">monkeys plugin-worker</span> processes.
              </div>
            </div>
            <button
              type="button"
              class="small"
              onclick={() => usePluginInProfile("")}
            >
              Use in profile →
            </button>
          </div>

          <div class="row profile-badges">
            <span class="pill mono">next_run</span>
            <span class="pill mono">finish_run</span>
            <span class="pill info">pull queue</span>
          </div>
        </div>

        <!-- Discovered Server Plugins -->
        {#if plugins.length === 0}
          <div class="empty-box">
            <p class="empty-box-title">No server plugins discovered</p>
            <p class="meta" style="margin: 0;">
              Start the server with <span class="mono">--plugins-dir &lt;dir&gt;</span> or set <span class="mono">MONKEYS_PLUGINS_DIR</span> to load local <span class="mono">plugin.json</span> runner manifests.
            </p>
          </div>
        {:else}
          <div class="stack" style="gap: 8px;">
            {#each plugins as plugin (plugin.id)}
              <div class="panel profile-card">
                <div class="between" style="align-items: flex-start; gap: 10px;">
                  <div style="min-width: 0;">
                    <div class="row" style="gap: 6px;">
                      <strong class="profile-label">{plugin.name}</strong>
                      <span class="pill mono">{plugin.id}</span>
                      <span class="pill ok">Loaded</span>
                      {#if (profileCountsByPlugin.get(plugin.id) ?? 0) > 0}
                        <span class="pill num">
                          {profileCountsByPlugin.get(plugin.id)} profile{profileCountsByPlugin.get(plugin.id) === 1 ? "" : "s"}
                        </span>
                      {/if}
                    </div>
                    {#if plugin.description}
                      <div class="meta" style="margin-top: 3px;">
                        {plugin.description}
                      </div>
                    {/if}
                  </div>
                  <button
                    type="button"
                    class="small"
                    onclick={() => usePluginInProfile(plugin.id)}
                  >
                    Use in profile →
                  </button>
                </div>

                <div class="row profile-badges">
                  {#if plugin.hooks.length > 0}
                    {#each plugin.hooks as hook (hook)}
                      <span class="pill info mono">hook: {hook}</span>
                    {/each}
                  {:else}
                    <span class="meta" style="font-size: 12px;">
                      No hooks advertised in manifest.
                    </span>
                  {/if}
                </div>
              </div>
            {/each}
          </div>
        {/if}
      </section>

      <aside class="settings-rail">
        <div class="panel settings-form-card stack">
          <div class="between">
            <h3 class="rail-card-title">Runner Discovery</h3>
            <span class={["pill", { ok: plugins.length > 0 }]}>
              {plugins.length} active
            </span>
          </div>

          <p class="meta" style="margin: 0;">
            Runner plugins execute queued workflow steps and automated specification reviews.
          </p>

          <div class="stack" style="gap: 8px;">
            <div class="guide-card">
              <div class="guide-title">1. Embedded server plugins</div>
              <p class="meta" style="margin: 3px 0 6px;">
                Place each plugin in its own subdirectory with a <span class="mono">plugin.json</span> manifest:
              </p>
              <code class="guide-cmd mono">monkeys serve --plugins-dir ./plugins</code>
            </div>

            <div class="guide-card">
              <div class="guide-title">2. Remote or local worker</div>
              <p class="meta" style="margin: 3px 0 6px;">
                Poll and execute queued runs from any machine without exposing local credentials to the server:
              </p>
              <code class="guide-cmd mono">monkeys plugin-worker --plugins-dir ./plugins</code>
            </div>

            <div class="guide-card">
              <div class="guide-title">3. Bind to an Agent Profile</div>
              <p class="meta" style="margin: 3px 0 0;">
                Pair any loaded plugin with an Agent Type, model, and permission policy in <strong>Agent Profiles</strong>.
              </p>
            </div>
          </div>

          <div class="row" style="margin-top: 2px;">
            <button
              type="button"
              class="primary small"
              onclick={() => usePluginInProfile(plugins[0]?.id ?? "")}
            >
              Create Profile →
            </button>
            <button
              type="button"
              class="small"
              disabled={loading}
              onclick={() => void loadAll()}
            >
              {loading ? "Refreshing…" : "Refresh"}
            </button>
          </div>
        </div>
      </aside>
    </div>
  {/if}
</div>

<style>
  .settings-shell {
    padding: 14px 20px 32px;
  }
  .settings-workspace {
    display: grid;
    grid-template-columns: minmax(0, 1.32fr) minmax(336px, 0.92fr);
    gap: 16px;
    align-items: start;
  }
  .settings-rail {
    position: sticky;
    top: 62px;
    max-height: calc(100vh - 78px);
    overflow-y: auto;
    min-width: 0;
  }
  .settings-form-card {
    border-color: var(--border-strong);
    border-top: 3px solid var(--brand);
    gap: 10px;
  }
  .rail-card-title {
    font-size: 13.5px;
    font-weight: 650;
  }

  .profile-card {
    display: flex;
    flex-direction: column;
    gap: 10px;
    transition: border-color 140ms var(--ease-out), box-shadow 140ms var(--ease-out);
  }
  .profile-card.editing {
    border-color: var(--brand-border);
    box-shadow: inset 3px 0 0 var(--brand), var(--shadow-xs);
  }
  .profile-label {
    font-size: 14px;
    color: var(--text);
  }
  .profile-badges {
    gap: 6px;
  }

  .worker-dot {
    width: 8px;
    height: 8px;
    border-radius: 999px;
    background: var(--text-muted);
    opacity: 0.45;
    flex: none;
  }
  .worker-dot.online {
    background: var(--ok);
    opacity: 1;
    box-shadow: 0 0 0 3px var(--ok-bg);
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
  .roles-fieldset {
    margin: 0;
    padding: 8px 10px 9px;
    border: 1px solid var(--border);
    border-radius: 7px;
    background: var(--surface-muted);
  }
  .roles-legend {
    padding: 0 4px;
    font-size: 12px;
    font-weight: 600;
    color: var(--text-muted);
  }
  .fallback-banner {
    padding: 8px 12px;
    border-radius: 8px;
    background: var(--warn-bg);
    color: var(--warn-text);
    border: 1px solid var(--warn-border);
    font-size: 12.5px;
  }

  .empty-box {
    padding: 26px 20px;
    text-align: center;
    border: 1px dashed var(--border-strong);
    border-radius: 8px;
    background: var(--surface-muted);
  }
  .empty-box-title {
    margin: 0 0 5px;
    font-size: 14px;
    font-weight: 600;
    color: var(--text);
  }

  .guide-card {
    padding: 9px 11px;
    border-radius: 7px;
    background: var(--surface-muted);
    border: 1px solid var(--border);
  }
  .guide-title {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text);
  }
  .guide-cmd {
    display: block;
    padding: 5px 8px;
    border-radius: 5px;
    background: var(--surface);
    border: 1px solid var(--border);
    color: var(--text);
    word-break: break-all;
  }

  @media (max-width: 1020px) {
    .settings-workspace {
      grid-template-columns: 1fr;
    }
    .settings-rail {
      position: static;
      max-height: none;
    }
  }

  @media (max-width: 760px) {
    .settings-shell {
      padding: 12px;
    }
  }
</style>
