<script lang="ts">
  import { api, formatTime } from "../lib/api";
  import type {
    AgentProfile,
    AgentProfilePatch,
    EffortLevel,
    NewAgentProfile,
    PermissionMode,
    PluginInfo,
    SandboxMode,
  } from "../lib/types";

  let profiles = $state<AgentProfile[]>([]);
  let plugins = $state<PluginInfo[]>([]);
  let loading = $state(false);
  let saving = $state(false);
  let deletingId = $state<string | null>(null);
  let error = $state("");
  let notice = $state("");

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

  async function loadAll() {
    loading = true;
    error = "";
    try {
      const [profilesRes, pluginsRes] = await Promise.allSettled([
        api<AgentProfile[]>("GET", "/agent-profiles"),
        api<PluginInfo[]>("GET", "/plugins"),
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
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    } finally {
      loading = false;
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

<div class="view settings-layout">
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
            <option value="claude">Claude Code</option>
            <option value="codex">Codex</option>
            <option value="gemini">Gemini CLI</option>
            <option value="opencode">OpenCode</option>
            <option value="agy">Antigravity (agy)</option>
            <option value="pi">Pi</option>
            <option value="omp">Oh My Pi (omp)</option>
            <option value="cursor-agent">Cursor Agent</option>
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
  @media (max-width: 900px) {
    .settings-layout {
      grid-template-columns: 1fr;
    }
  }
</style>
