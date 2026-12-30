<script lang="ts">
  import { api, formatCost, formatTime, formatTokens } from "../lib/api";
  import { openContextMenu } from "../lib/contextMenu.svelte";
  import type {
    IssueState,
    ProjectSummary,
    Run,
    RunStatus,
    Schedule,
    ScheduleKind,
    TriggerEventKind,
    Webhook,
    WebhookCreated,
    WebhookSource,
    WorkflowDetail,
  } from "../lib/types";

  interface Props {
    projects: ProjectSummary[];
    workflows: WorkflowDetail[];
    onOpenIssue: (issueId: string) => void;
    onOpenWorkflowRun?: (workflowRunId: string) => void;
  }

  let { projects, workflows, onOpenIssue, onOpenWorkflowRun }: Props = $props();

  const ISSUE_STATES: IssueState[] = [
    "backlog",
    "todo",
    "in_progress",
    "in_review",
    "done",
    "canceled",
  ];

  const RUN_STATUSES: RunStatus[] = [
    "queued",
    "running",
    "completed",
    "failed",
    "canceled",
  ];

  const EVENT_KINDS: { value: TriggerEventKind; label: string }[] = [
    { value: "plan_approved", label: "Plan approved" },
    { value: "issue_created", label: "Issue created" },
    { value: "comment_created", label: "Comment created" },
  ];

  const WEBHOOK_SOURCES: { value: WebhookSource; label: string }[] = [
    { value: "generic", label: "Generic JSON" },
    { value: "github", label: "GitHub" },
    { value: "linear", label: "Linear" },
  ];

  // Loaded data
  let schedules = $state<Schedule[]>([]);
  let webhooks = $state<Webhook[]>([]);
  let runs = $state<Run[]>([]);
  let loading = $state(false);
  let error = $state("");
  let notice = $state("");

  // Confirmable delete tracking
  let confirmDeleteScheduleId = $state<string | null>(null);
  let confirmDeleteWebhookId = $state<string | null>(null);

  // Recent runs filter
  let runStatusFilter = $state<RunStatus | "">("");

  // Schedule create form
  let schName = $state("");
  let schKind = $state<ScheduleKind>("cron");
  let schCronExpr = $state("*/30 * * * *");
  let schFromState = $state<IssueState | "">("");
  let schToState = $state<IssueState>("in_review");
  let schLabelFilter = $state("");
  let schEventKind = $state<TriggerEventKind>("plan_approved");
  let schMentionFilter = $state("");
  let schProjectId = $state("");
  let schWorkflowId = $state("");
  let schAgentName = $state("");
  let schWebhookUrl = $state("");
  let schPromptTemplate = $state("");
  let schSubmitting = $state(false);

  // Webhook create form
  let whName = $state("");
  let whSource = $state<WebhookSource>("generic");
  let whLabelFilter = $state("");
  let whProjectId = $state("");
  let whWorkflowId = $state("");
  let whAgentName = $state("");
  let whPromptTemplate = $state("");
  let whSubmitting = $state(false);

  // One-time secret banner shown immediately after creating a webhook
  let createdWebhook = $state<WebhookCreated | null>(null);
  let copiedKey = $state("");
  let copyTimer: ReturnType<typeof setTimeout> | null = null;

  const filteredRuns = $derived(
    runStatusFilter ? runs.filter((r) => r.status === runStatusFilter) : runs,
  );

  function originUrl(): string {
    return typeof window !== "undefined" ? window.location.origin : "";
  }

  function webhookReceiveUrl(webhookId: string): string {
    return `${originUrl()}/webhooks/${webhookId}/receive`;
  }

  function projectName(id: string | null): string {
    if (!id) return "";
    return projects.find((p) => p.id === id)?.name ?? id;
  }

  function workflowName(id: string | null): string {
    if (!id) return "";
    return workflows.find((w) => w.workflow.id === id)?.workflow.name ?? id;
  }

  function shortWorkflowRunId(id: string): string {
    return id.length <= 14 ? id : `${id.slice(0, 12)}…`;
  }

  function flashNotice(message: string): void {
    notice = message;
    error = "";
  }

  async function copyText(text: string, key: string): Promise<void> {
    try {
      await navigator.clipboard.writeText(text);
      copiedKey = key;
      if (copyTimer) clearTimeout(copyTimer);
      copyTimer = setTimeout(() => {
        copiedKey = "";
      }, 1800);
    } catch {
      error = "Could not copy to clipboard.";
    }
  }

  async function loadAll(): Promise<void> {
    loading = true;
    error = "";
    try {
      const [schList, whList, runList] = await Promise.all([
        api<Schedule[]>("GET", "/schedules"),
        api<Webhook[]>("GET", "/webhooks"),
        api<Run[]>("GET", "/runs"),
      ]);
      schedules = schList;
      webhooks = whList;
      runs = runList;
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    } finally {
      loading = false;
    }
  }

  async function loadRuns(): Promise<void> {
    try {
      runs = await api<Run[]>("GET", "/runs");
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    }
  }

  $effect(() => {
    void loadAll();
    return () => {
      if (copyTimer) clearTimeout(copyTimer);
    };
  });

  // ---------------------------------------------------------------------------
  // Schedules actions
  // ---------------------------------------------------------------------------
  async function createSchedule(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const name = schName.trim();
    if (!name) {
      error = "Schedule name is required.";
      return;
    }
    const wfId = schWorkflowId.trim() || null;
    const agent = schAgentName.trim();
    if (!wfId && !agent) {
      error = "Choose a target workflow or enter an agent name.";
      return;
    }
    if (schKind === "cron" && !schCronExpr.trim()) {
      error = "Cron expression is required.";
      return;
    }

    schSubmitting = true;
    error = "";
    notice = "";
    try {
      const payload = {
        name,
        enabled: true,
        kind: schKind,
        cron_expr: schKind === "cron" ? schCronExpr.trim() : null,
        from_state:
          schKind === "state_transition" && schFromState ? schFromState : null,
        to_state: schKind === "state_transition" ? schToState : null,
        label_filter:
          schKind !== "cron" && schLabelFilter.trim()
            ? schLabelFilter.trim()
            : null,
        project_id: schProjectId.trim() || null,
        agent_name: agent,
        prompt_template: schPromptTemplate.trim(),
        webhook_url: schWebhookUrl.trim() || null,
        workflow_id: wfId,
        event_kind: schKind === "event" ? schEventKind : null,
        mention_filter:
          schKind === "event" &&
          schEventKind === "comment_created" &&
          schMentionFilter.trim()
            ? schMentionFilter.trim()
            : null,
      };
      const created = await api<Schedule>("POST", "/schedules", payload);
      schedules = [...schedules, created];
      schName = "";
      schLabelFilter = "";
      schMentionFilter = "";
      schWebhookUrl = "";
      schPromptTemplate = "";
      flashNotice(`Created schedule "${created.name}".`);
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    } finally {
      schSubmitting = false;
    }
  }

  async function toggleSchedule(schedule: Schedule): Promise<void> {
    error = "";
    try {
      const updated = await api<Schedule>("PATCH", `/schedules/${schedule.id}`, {
        enabled: !schedule.enabled,
      });
      schedules = schedules.map((s) => (s.id === updated.id ? updated : s));
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    }
  }

  async function triggerScheduleNow(schedule: Schedule): Promise<void> {
    error = "";
    notice = "";
    try {
      const run = await api<Run>("POST", `/schedules/${schedule.id}/trigger`);
      runs = [run, ...runs.filter((r) => r.id !== run.id)];
      schedules = schedules.map((s) =>
        s.id === schedule.id
          ? { ...s, last_run_at: Math.floor(Date.now() / 1000) }
          : s,
      );
      flashNotice(`Triggered "${schedule.name}" → run ${run.id}.`);
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    }
  }

  async function deleteSchedule(schedule: Schedule): Promise<void> {
    error = "";
    notice = "";
    try {
      await api("DELETE", `/schedules/${schedule.id}`);
      schedules = schedules.filter((s) => s.id !== schedule.id);
      if (confirmDeleteScheduleId === schedule.id) {
        confirmDeleteScheduleId = null;
      }
      flashNotice(`Deleted schedule "${schedule.name}".`);
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    }
  }

  function openScheduleMenu(event: MouseEvent, schedule: Schedule): void {
    openContextMenu(event, schedule.name, [
      {
        label: "Run Now",
        action: () => triggerScheduleNow(schedule),
      },
      {
        label: schedule.enabled ? "Disable" : "Enable",
        action: () => toggleSchedule(schedule),
      },
      { sep: true },
      {
        label: "Delete",
        danger: true,
        action: () => {
          confirmDeleteScheduleId = schedule.id;
        },
      },
    ]);
  }

  // ---------------------------------------------------------------------------
  // Inbound Webhooks actions
  // ---------------------------------------------------------------------------
  async function createWebhook(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const name = whName.trim();
    if (!name) {
      error = "Webhook name is required.";
      return;
    }
    const wfId = whWorkflowId.trim() || null;
    const agent = whAgentName.trim() || null;
    if (!wfId && !agent) {
      error = "Choose a target workflow or enter an agent name.";
      return;
    }

    whSubmitting = true;
    error = "";
    notice = "";
    try {
      const payload = {
        name,
        enabled: true,
        source: whSource,
        project_id: whProjectId.trim() || null,
        label_filter: whLabelFilter.trim() || null,
        workflow_id: wfId,
        agent_name: agent,
        prompt_template: whPromptTemplate.trim(),
      };
      const created = await api<WebhookCreated>("POST", "/webhooks", payload);
      webhooks = [...webhooks, created.webhook];
      createdWebhook = created;
      whName = "";
      whLabelFilter = "";
      whPromptTemplate = "";
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    } finally {
      whSubmitting = false;
    }
  }

  async function toggleWebhook(hook: Webhook): Promise<void> {
    error = "";
    try {
      const updated = await api<Webhook>("PATCH", `/webhooks/${hook.id}`, {
        enabled: !hook.enabled,
      });
      webhooks = webhooks.map((w) => (w.id === updated.id ? updated : w));
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    }
  }

  async function deleteWebhook(hook: Webhook): Promise<void> {
    error = "";
    notice = "";
    try {
      await api("DELETE", `/webhooks/${hook.id}`);
      webhooks = webhooks.filter((w) => w.id !== hook.id);
      if (confirmDeleteWebhookId === hook.id) {
        confirmDeleteWebhookId = null;
      }
      if (createdWebhook?.webhook.id === hook.id) {
        createdWebhook = null;
      }
      flashNotice(`Deleted webhook "${hook.name}".`);
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    }
  }

  function openWebhookMenu(event: MouseEvent, hook: Webhook): void {
    openContextMenu(event, hook.name, [
      {
        label: "Copy Receive URL",
        action: () => copyText(webhookReceiveUrl(hook.id), `url-${hook.id}`),
      },
      {
        label: hook.enabled ? "Disable" : "Enable",
        action: () => toggleWebhook(hook),
      },
      { sep: true },
      {
        label: "Delete",
        danger: true,
        action: () => {
          confirmDeleteWebhookId = hook.id;
        },
      },
    ]);
  }
</script>

<div class="view">
  {#if error}
    <div class="error" role="alert">{error}</div>
  {/if}
  {#if notice}
    <div class="notice">{notice}</div>
  {/if}

  <div class="schedules-layout">
    <!-- Left column: Schedules + Inbound Webhooks -->
    <div class="stack" style="gap: 18px;">
      <!-- Schedules panel -->
      <section class="panel">
        <div class="between" style="margin-bottom: 10px;">
          <div>
            <h2 style="margin-bottom: 2px;">Schedules</h2>
            <p class="meta" style="margin: 0;">
              Cron, state-transition, and lifecycle-event triggers that enqueue runs or start workflows.
            </p>
          </div>
          <button class="small" onclick={loadAll} disabled={loading}>
            {loading ? "Loading…" : "Refresh"}
          </button>
        </div>

        <details class="fold" style="margin-bottom: 14px;">
          <summary>New Schedule</summary>
          <form class="stack" onsubmit={createSchedule} style="margin-top: 10px;">
            <div class="grid-3">
              <label class="field">
                <span>Name</span>
                <input type="text" bind:value={schName} placeholder="Nightly triage" required />
              </label>
              <label class="field">
                <span>Trigger kind</span>
                <select bind:value={schKind}>
                  <option value="cron">Cron</option>
                  <option value="state_transition">State transition</option>
                  <option value="event">Event</option>
                </select>
              </label>
              <label class="field">
                <span>Project (optional)</span>
                <select bind:value={schProjectId}>
                  <option value="">Any project</option>
                  {#each projects as proj (proj.id)}
                    <option value={proj.id}>{proj.name}</option>
                  {/each}
                </select>
              </label>
            </div>

            {#if schKind === "cron"}
              <div class="grid-2">
                <label class="field">
                  <span>Cron expression</span>
                  <input
                    type="text"
                    class="mono"
                    bind:value={schCronExpr}
                    placeholder="*/30 * * * *"
                    required
                  />
                </label>
                <label class="field">
                  <span>Outbound webhook URL (optional)</span>
                  <input
                    type="url"
                    bind:value={schWebhookUrl}
                    placeholder="https://example.test/hook"
                  />
                </label>
              </div>
            {:else if schKind === "state_transition"}
              <div class="grid-3">
                <label class="field">
                  <span>From state</span>
                  <select bind:value={schFromState}>
                    <option value="">Any state</option>
                    {#each ISSUE_STATES as st (st)}
                      <option value={st}>{st}</option>
                    {/each}
                  </select>
                </label>
                <label class="field">
                  <span>To state</span>
                  <select bind:value={schToState}>
                    {#each ISSUE_STATES as st (st)}
                      <option value={st}>{st}</option>
                    {/each}
                  </select>
                </label>
                <label class="field">
                  <span>Label filter (optional)</span>
                  <input type="text" bind:value={schLabelFilter} placeholder="needs-review" />
                </label>
              </div>
              <label class="field">
                <span>Outbound webhook URL (optional)</span>
                <input
                  type="url"
                  bind:value={schWebhookUrl}
                  placeholder="https://example.test/hook"
                />
              </label>
            {:else}
              <div class="grid-3">
                <label class="field">
                  <span>Event kind</span>
                  <select bind:value={schEventKind}>
                    {#each EVENT_KINDS as ek (ek.value)}
                      <option value={ek.value}>{ek.label}</option>
                    {/each}
                  </select>
                </label>
                {#if schEventKind === "comment_created"}
                  <label class="field">
                    <span>Mention filter (optional)</span>
                    <input type="text" bind:value={schMentionFilter} placeholder="@reviewer" />
                  </label>
                {:else}
                  <label class="field">
                    <span>Label filter (optional)</span>
                    <input type="text" bind:value={schLabelFilter} placeholder="auto" />
                  </label>
                {/if}
                <label class="field">
                  <span>Outbound webhook URL (optional)</span>
                  <input
                    type="url"
                    bind:value={schWebhookUrl}
                    placeholder="https://example.test/hook"
                  />
                </label>
              </div>
              {#if schEventKind === "comment_created"}
                <label class="field">
                  <span>Label filter (optional)</span>
                  <input type="text" bind:value={schLabelFilter} placeholder="auto" />
                </label>
              {/if}
            {/if}

            <div class="grid-2">
              <label class="field">
                <span>Target Workflow (optional)</span>
                <select bind:value={schWorkflowId}>
                  <option value="">None — enqueue agent run</option>
                  {#each workflows as wf (wf.workflow.id)}
                    <option value={wf.workflow.id}>{wf.workflow.name}</option>
                  {/each}
                </select>
              </label>
              <label class="field">
                <span>{schWorkflowId ? "Fallback Agent (optional)" : "Agent name"}</span>
                <input
                  type="text"
                  bind:value={schAgentName}
                  placeholder={schWorkflowId ? "optional fallback" : "builder"}
                  required={!schWorkflowId}
                />
              </label>
            </div>

            <label class="field">
              <span>Prompt template</span>
              <textarea
                rows="2"
                style="min-height: 54px;"
                bind:value={schPromptTemplate}
                placeholder={"Handle issue {{issue.id}}: {{issue.title}}"}
              ></textarea>
            </label>

            <div class="row">
              <button type="submit" class="primary" disabled={schSubmitting}>
                {schSubmitting ? "Creating…" : "Create Schedule"}
              </button>
            </div>
          </form>
        </details>

        <div class="section-divider">
          {#if schedules.length === 0}
            <p class="meta" style="margin: 4px 0;">No schedules configured yet.</p>
          {:else}
            {#each schedules as sch (sch.id)}
              <div
                class="card"
                role="group"
                aria-label={sch.name}
                style="cursor: default;"
                oncontextmenu={(e) => openScheduleMenu(e, sch)}
              >
                <div class="between" style="margin-bottom: 6px;">
                  <div class="row" style="gap: 6px;">
                    <span class="title" style="margin-bottom: 0;">{sch.name}</span>
                    <span
                      class="pill"
                      class:cron={sch.kind === "cron"}
                      class:accent={sch.kind === "event"}
                    >
                      {sch.kind === "state_transition" ? "state" : sch.kind}
                    </span>
                    {#if sch.event_kind}
                      <span class="pill in_review">{sch.event_kind}</span>
                    {/if}
                    {#if sch.mention_filter}
                      <span class="pill warn mono">{sch.mention_filter}</span>
                    {/if}
                    {#if sch.kind === "state_transition" && sch.to_state}
                      <span class="pill mono">
                        {sch.from_state ?? "*"} → {sch.to_state}
                      </span>
                    {/if}
                    {#if sch.label_filter}
                      <span class="pill">label: {sch.label_filter}</span>
                    {/if}
                  </div>
                  <label class="switch" title={sch.enabled ? "Disable schedule" : "Enable schedule"}>
                    <input
                      type="checkbox"
                      checked={sch.enabled}
                      onchange={() => toggleSchedule(sch)}
                    />
                    <span class="switch-track"></span>
                  </label>
                </div>

                <div class="row" style="gap: 6px; margin-bottom: 6px;">
                  {#if sch.workflow_id}
                    <span class="pill ok">workflow: {workflowName(sch.workflow_id)}</span>
                  {/if}
                  {#if sch.agent_name}
                    <span class="pill mono">agent: {sch.agent_name}</span>
                  {/if}
                  {#if sch.project_id}
                    <span class="pill">{projectName(sch.project_id)}</span>
                  {/if}
                </div>

                <div class="row meta" style="gap: 12px; margin-bottom: 8px;">
                  {#if sch.cron_expr}
                    <span class="mono">cron: {sch.cron_expr}</span>
                  {/if}
                  <span>next: {formatTime(sch.next_run_at)}</span>
                  <span>last: {formatTime(sch.last_run_at)}</span>
                </div>

                {#if sch.prompt_template}
                  <div class="meta mono" style="margin-bottom: 8px; white-space: pre-wrap; word-break: break-word;">
                    {sch.prompt_template}
                  </div>
                {/if}
                {#if sch.webhook_url}
                  <div class="meta mono" style="margin-bottom: 8px; word-break: break-all;">
                    webhook: {sch.webhook_url}
                  </div>
                {/if}

                <div class="row" style="gap: 6px;">
                  <button class="small" onclick={() => triggerScheduleNow(sch)}>
                    Run now
                  </button>
                  <div class="spacer"></div>
                  {#if confirmDeleteScheduleId === sch.id}
                    <span class="meta" style="color: var(--danger-text);">Delete?</span>
                    <button class="small danger" onclick={() => deleteSchedule(sch)}>
                      Confirm
                    </button>
                    <button
                      class="small"
                      onclick={() => {
                        confirmDeleteScheduleId = null;
                      }}
                    >
                      Cancel
                    </button>
                  {:else}
                    <button
                      class="small danger"
                      onclick={() => {
                        confirmDeleteScheduleId = sch.id;
                      }}
                    >
                      Delete
                    </button>
                  {/if}
                </div>
              </div>
            {/each}
          {/if}
        </div>
      </section>

      <!-- Inbound Webhooks panel -->
      <section class="panel">
        <div class="between" style="margin-bottom: 10px;">
          <div>
            <h2 style="margin-bottom: 2px;">Inbound Webhooks</h2>
            <p class="meta" style="margin: 0;">
              Receive signed events from GitHub, Linear, or generic JSON callers.
            </p>
          </div>
        </div>

        {#if createdWebhook}
          <div class="signal-gate-bar" style="margin-top: 0; margin-bottom: 14px;">
            <div class="signal-gate-head" style="margin-bottom: 6px;">
              <span>Webhook created — save signing secret now (shown once)</span>
              <button
                class="small ghost"
                onclick={() => {
                  createdWebhook = null;
                }}
              >
                Dismiss
              </button>
            </div>
            <div class="stack" style="gap: 6px;">
              <div class="row" style="gap: 6px;">
                <span class="meta" style="min-width: 72px;">Secret:</span>
                <code class="mono" style="word-break: break-all; flex: 1;">
                  {createdWebhook.signing_secret}
                </code>
                <button
                  class="small"
                  onclick={() =>
                    createdWebhook &&
                    copyText(createdWebhook.signing_secret, "new-secret")}
                >
                  {copiedKey === "new-secret" ? "Copied" : "Copy"}
                </button>
              </div>
              <div class="row" style="gap: 6px;">
                <span class="meta" style="min-width: 72px;">Endpoint:</span>
                <code class="mono" style="word-break: break-all; flex: 1;">
                  POST {webhookReceiveUrl(createdWebhook.webhook.id)}
                </code>
                <button
                  class="small"
                  onclick={() =>
                    createdWebhook &&
                    copyText(
                      webhookReceiveUrl(createdWebhook.webhook.id),
                      "new-url",
                    )}
                >
                  {copiedKey === "new-url" ? "Copied" : "Copy URL"}
                </button>
              </div>
            </div>
          </div>
        {/if}

        <details class="fold" style="margin-bottom: 14px;">
          <summary>New Webhook</summary>
          <form class="stack" onsubmit={createWebhook} style="margin-top: 10px;">
            <div class="grid-3">
              <label class="field">
                <span>Name</span>
                <input type="text" bind:value={whName} placeholder="GitHub PRs" required />
              </label>
              <label class="field">
                <span>Source</span>
                <select bind:value={whSource}>
                  {#each WEBHOOK_SOURCES as src (src.value)}
                    <option value={src.value}>{src.label}</option>
                  {/each}
                </select>
              </label>
              <label class="field">
                <span>Label filter (optional)</span>
                <input type="text" bind:value={whLabelFilter} placeholder="agent" />
              </label>
            </div>

            <div class="grid-3">
              <label class="field">
                <span>Project (optional)</span>
                <select bind:value={whProjectId}>
                  <option value="">Any project</option>
                  {#each projects as proj (proj.id)}
                    <option value={proj.id}>{proj.name}</option>
                  {/each}
                </select>
              </label>
              <label class="field">
                <span>Target Workflow (optional)</span>
                <select bind:value={whWorkflowId}>
                  <option value="">None — enqueue agent run</option>
                  {#each workflows as wf (wf.workflow.id)}
                    <option value={wf.workflow.id}>{wf.workflow.name}</option>
                  {/each}
                </select>
              </label>
              <label class="field">
                <span>{whWorkflowId ? "Fallback Agent (optional)" : "Agent name"}</span>
                <input
                  type="text"
                  bind:value={whAgentName}
                  placeholder={whWorkflowId ? "optional" : "builder"}
                  required={!whWorkflowId}
                />
              </label>
            </div>

            <label class="field">
              <span>Prompt template (optional)</span>
              <textarea
                rows="2"
                style="min-height: 52px;"
                bind:value={whPromptTemplate}
                placeholder={"Process incoming payload for {{issue.title}}"}
              ></textarea>
            </label>

            <div class="row">
              <button type="submit" class="primary" disabled={whSubmitting}>
                {whSubmitting ? "Creating…" : "Create Webhook"}
              </button>
            </div>
          </form>
        </details>

        <div class="section-divider">
          {#if webhooks.length === 0}
            <p class="meta" style="margin: 4px 0;">No inbound webhooks configured yet.</p>
          {:else}
            {#each webhooks as hook (hook.id)}
              <div
                class="card"
                role="group"
                aria-label={hook.name}
                style="cursor: default;"
                oncontextmenu={(e) => openWebhookMenu(e, hook)}
              >
                <div class="between" style="margin-bottom: 6px;">
                  <div class="row" style="gap: 6px;">
                    <span class="title" style="margin-bottom: 0;">{hook.name}</span>
                    <span class="pill info">{hook.source}</span>
                    {#if hook.label_filter}
                      <span class="pill">label: {hook.label_filter}</span>
                    {/if}
                    {#if hook.workflow_id}
                      <span class="pill ok">workflow: {workflowName(hook.workflow_id)}</span>
                    {/if}
                    {#if hook.agent_name}
                      <span class="pill mono">agent: {hook.agent_name}</span>
                    {/if}
                    {#if hook.project_id}
                      <span class="pill">{projectName(hook.project_id)}</span>
                    {/if}
                  </div>
                  <label class="switch" title={hook.enabled ? "Disable webhook" : "Enable webhook"}>
                    <input
                      type="checkbox"
                      checked={hook.enabled}
                      onchange={() => toggleWebhook(hook)}
                    />
                    <span class="switch-track"></span>
                  </label>
                </div>

                <div class="row" style="gap: 6px; margin-bottom: 8px;">
                  <code class="meta mono" style="word-break: break-all; flex: 1;">
                    POST {webhookReceiveUrl(hook.id)}
                  </code>
                  <button
                    class="small"
                    onclick={() =>
                      copyText(webhookReceiveUrl(hook.id), `url-${hook.id}`)}
                  >
                    {copiedKey === `url-${hook.id}` ? "Copied" : "Copy URL"}
                  </button>
                </div>

                <div class="row" style="gap: 6px;">
                  <span class="meta">Updated {formatTime(hook.updated_at)}</span>
                  <div class="spacer"></div>
                  {#if confirmDeleteWebhookId === hook.id}
                    <span class="meta" style="color: var(--danger-text);">Delete?</span>
                    <button class="small danger" onclick={() => deleteWebhook(hook)}>
                      Confirm
                    </button>
                    <button
                      class="small"
                      onclick={() => {
                        confirmDeleteWebhookId = null;
                      }}
                    >
                      Cancel
                    </button>
                  {:else}
                    <button
                      class="small danger"
                      onclick={() => {
                        confirmDeleteWebhookId = hook.id;
                      }}
                    >
                      Delete
                    </button>
                  {/if}
                </div>
              </div>
            {/each}
          {/if}
        </div>
      </section>
    </div>

    <!-- Right column: Recent Runs -->
    <aside class="panel">
      <div class="between" style="margin-bottom: 10px;">
        <h2 style="margin-bottom: 0;">Recent Runs ({filteredRuns.length})</h2>
        <div class="row" style="gap: 6px;">
          <select aria-label="Filter runs by status" bind:value={runStatusFilter}>
            <option value="">All statuses</option>
            {#each RUN_STATUSES as st (st)}
              <option value={st}>{st}</option>
            {/each}
          </select>
          <button class="small" onclick={loadRuns}>Refresh</button>
        </div>
      </div>

      {#if filteredRuns.length === 0}
        <p class="meta" style="margin: 8px 0;">No runs match the current filter.</p>
      {:else}
        {#each filteredRuns as run (run.id)}
          <div class="run-item">
            <div class="between" style="margin-bottom: 5px;">
              <div class="row" style="gap: 5px;">
                <span class="pill {run.status}">{run.status}</span>
                <span class="pill">{run.trigger_kind}</span>
                {#if run.outcome}
                  <span class="pill {run.outcome}">{run.outcome}</span>
                {/if}
              </div>
              <span class="meta">{formatTime(run.created_at)}</span>
            </div>

            <div class="row" style="gap: 8px; margin-bottom: 5px;">
              <span class="mono" style="font-weight: 600;">{run.agent_name}</span>
              {#if run.step_key}
                <span class="meta mono">{run.step_key} #{run.attempt}</span>
              {/if}
              {#if run.workflow_run_id}
                {#if onOpenWorkflowRun}
                  <button
                    type="button"
                    class="pill info mono dag-jump-pill"
                    title="Open workflow run {run.workflow_run_id} in DAG view"
                    onclick={() =>
                      run.workflow_run_id && onOpenWorkflowRun(run.workflow_run_id)}
                  >
                    DAG · {shortWorkflowRunId(run.workflow_run_id)}
                  </button>
                {:else}
                  <span
                    class="pill info mono"
                    title="Workflow run {run.workflow_run_id}"
                  >
                    DAG · {shortWorkflowRunId(run.workflow_run_id)}
                  </span>
                {/if}
              {/if}
              {#if run.issue_id}
                <button
                  class="small ghost mono"
                  style="padding: 1px 6px; color: var(--info-text);"
                  onclick={() => run.issue_id && onOpenIssue(run.issue_id)}
                >
                  {run.issue_id}
                </button>
              {/if}
            </div>

            <div class="row meta mono" style="gap: 10px;">
              <span>
                {formatTokens(run.input_tokens + run.output_tokens)} tok
                ({formatTokens(run.input_tokens)} in / {formatTokens(run.output_tokens)} out)
              </span>
              {#if run.cache_read_tokens > 0}
                <span>{formatTokens(run.cache_read_tokens)} cache</span>
              {/if}
              <span>{formatCost(run.cost_usd)}</span>
            </div>

            {#if run.error}
              <div class="meta" style="color: var(--danger-text); margin-top: 4px; word-break: break-word;">
                {run.error}
              </div>
            {/if}
          </div>
        {/each}
      {/if}
    </aside>
  </div>
</div>
