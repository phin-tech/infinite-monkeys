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

  type TriggerSection = "all" | "schedules" | "webhooks";
  type SelectedTrigger = { kind: "schedule" | "webhook"; id: string };

  const ISSUE_STATES: IssueState[] = [
    "backlog",
    "todo",
    "in_progress",
    "in_review",
    "done",
    "canceled",
  ];

  const RUN_STATUSES: { value: RunStatus; label: string }[] = [
    { value: "queued", label: "Queued" },
    { value: "running", label: "Running" },
    { value: "completed", label: "Completed" },
    { value: "failed", label: "Failed" },
    { value: "canceled", label: "Canceled" },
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

  // Navigation & selection state
  let activeSection = $state<TriggerSection>("all");
  let selectedTrigger = $state<SelectedTrigger | null>(null);
  let showNewSchedule = $state(false);
  let showNewWebhook = $state(false);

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
  let noticeTimer: ReturnType<typeof setTimeout> | null = null;

  let enabledSchedulesCount = $derived(
    schedules.filter((s) => s.enabled).length,
  );
  let enabledWebhooksCount = $derived(webhooks.filter((w) => w.enabled).length);
  let totalTriggersCount = $derived(schedules.length + webhooks.length);
  let enabledTriggersCount = $derived(
    enabledSchedulesCount + enabledWebhooksCount,
  );

  let activeRunsCount = $derived(
    runs.filter((r) => r.status === "queued" || r.status === "running").length,
  );
  let completedRunsCount = $derived(
    runs.filter((r) => r.status === "completed").length,
  );
  let failedRunsCount = $derived(
    runs.filter((r) => r.status === "failed").length,
  );

  let triggerRunCounts = $derived.by(() => {
    const counts = new Map<string, number>();
    for (const r of runs) {
      if (r.trigger_id) {
        counts.set(r.trigger_id, (counts.get(r.trigger_id) ?? 0) + 1);
      }
    }
    return counts;
  });

  let triggerNamesById = $derived.by(() => {
    const names = new Map<string, string>();
    for (const s of schedules) names.set(s.id, s.name);
    for (const w of webhooks) names.set(w.id, w.name);
    return names;
  });

  let selectedTriggerName = $derived(
    selectedTrigger
      ? (triggerNamesById.get(selectedTrigger.id) ?? selectedTrigger.id)
      : "",
  );

  let scopedRuns = $derived(
    selectedTrigger
      ? runs.filter((r) => r.trigger_id === selectedTrigger!.id)
      : runs,
  );

  const filteredRuns = $derived(
    runStatusFilter
      ? scopedRuns.filter((r) => r.status === runStatusFilter)
      : scopedRuns,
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
    if (noticeTimer) clearTimeout(noticeTimer);
    noticeTimer = setTimeout(() => {
      notice = "";
    }, 3500);
  }

  function selectTrigger(kind: "schedule" | "webhook", id: string): void {
    if (selectedTrigger?.kind === kind && selectedTrigger.id === id) {
      selectedTrigger = null;
      return;
    }
    selectedTrigger = { kind, id };
    if (kind === "schedule" && activeSection === "webhooks") {
      activeSection = "all";
    } else if (kind === "webhook" && activeSection === "schedules") {
      activeSection = "all";
    }
  }

  function openComposer(kind: "schedule" | "webhook"): void {
    if (kind === "schedule") {
      if (activeSection === "webhooks") activeSection = "schedules";
      showNewSchedule = true;
    } else {
      if (activeSection === "schedules") activeSection = "webhooks";
      showNewWebhook = true;
    }
  }

  function toggleComposer(kind: "schedule" | "webhook"): void {
    if (kind === "schedule") {
      if (!showNewSchedule && activeSection === "webhooks") {
        activeSection = "schedules";
      }
      showNewSchedule = !showNewSchedule;
    } else {
      if (!showNewWebhook && activeSection === "schedules") {
        activeSection = "webhooks";
      }
      showNewWebhook = !showNewWebhook;
    }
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
      if (noticeTimer) clearTimeout(noticeTimer);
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
      showNewSchedule = false;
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
      if (
        selectedTrigger?.kind === "schedule" &&
        selectedTrigger.id === schedule.id
      ) {
        selectedTrigger = null;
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
      showNewWebhook = false;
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
      if (
        selectedTrigger?.kind === "webhook" &&
        selectedTrigger.id === hook.id
      ) {
        selectedTrigger = null;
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

<div class="plans-layout spec-focus">
  <!-- Left Rail -->
  <aside class="plans-rail">
    <div class="between" style="margin-bottom: 10px;">
      <h2 style="margin: 0;">Triggers</h2>
      <span class="meta mono">{enabledTriggersCount}/{totalTriggersCount} active</span>
    </div>

    <button
      type="button"
      class={["card", { selected: selectedTrigger === null }]}
      onclick={() => {
        selectedTrigger = null;
        activeSection = "all";
      }}
    >
      <div class="between">
        <span class="title" style="margin: 0;">All Triggers</span>
        <span class="pill num">{totalTriggersCount}</span>
      </div>
      <div class="meta" style="margin-top: 2px;">
        {schedules.length} schedule{schedules.length === 1 ? "" : "s"} · {webhooks.length} webhook{webhooks.length === 1 ? "" : "s"}
      </div>
    </button>

    <div class="section-divider">
      <div class="between" style="margin-bottom: 8px;">
        <h2 style="margin: 0;">Schedules ({schedules.length})</h2>
        <button
          type="button"
          class="ghost small"
          style="padding: 2px 7px; font-size: 11.5px;"
          onclick={() => openComposer("schedule")}
        >
          + New
        </button>
      </div>

      {#if schedules.length === 0}
        <p class="meta" style="margin: 4px 2px 6px; font-size: 11.5px;">
          No schedules configured
        </p>
      {:else}
        {#each schedules as sch (sch.id)}
          <button
            type="button"
            class={[
              "card",
              {
                selected:
                  selectedTrigger?.kind === "schedule" &&
                  selectedTrigger.id === sch.id,
                archived: !sch.enabled,
              },
            ]}
            onclick={() => selectTrigger("schedule", sch.id)}
            oncontextmenu={(e) => openScheduleMenu(e, sch)}
          >
            <div class="between" style="gap: 6px;">
              <span class="title" style="margin: 0;">{sch.name}</span>
              {#if !sch.enabled}
                <span class="pill archived">off</span>
              {/if}
            </div>
            <div class="row" style="gap: 5px; margin-top: 4px;">
              <span
                class={[
                  "pill",
                  {
                    cron: sch.kind === "cron",
                    accent: sch.kind === "event",
                  },
                ]}
              >
                {sch.kind === "state_transition" ? "state" : sch.kind}
              </span>
              <span class="spacer"></span>
              <span
                class="meta mono"
                style="overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 128px;"
              >
                {#if sch.kind === "cron" && sch.cron_expr}
                  {sch.cron_expr}
                {:else if sch.kind === "state_transition" && sch.to_state}
                  → {sch.to_state}
                {:else if sch.event_kind}
                  {sch.event_kind}
                {/if}
              </span>
            </div>
          </button>
        {/each}
      {/if}
    </div>

    <div class="section-divider">
      <div class="between" style="margin-bottom: 8px;">
        <h2 style="margin: 0;">Webhooks ({webhooks.length})</h2>
        <button
          type="button"
          class="ghost small"
          style="padding: 2px 7px; font-size: 11.5px;"
          onclick={() => openComposer("webhook")}
        >
          + New
        </button>
      </div>

      {#if webhooks.length === 0}
        <p class="meta" style="margin: 4px 2px 6px; font-size: 11.5px;">
          No webhooks configured
        </p>
      {:else}
        {#each webhooks as hook (hook.id)}
          <button
            type="button"
            class={[
              "card",
              {
                selected:
                  selectedTrigger?.kind === "webhook" &&
                  selectedTrigger.id === hook.id,
                archived: !hook.enabled,
              },
            ]}
            onclick={() => selectTrigger("webhook", hook.id)}
            oncontextmenu={(e) => openWebhookMenu(e, hook)}
          >
            <div class="between" style="gap: 6px;">
              <span class="title" style="margin: 0;">{hook.name}</span>
              {#if !hook.enabled}
                <span class="pill archived">off</span>
              {/if}
            </div>
            <div class="row" style="gap: 5px; margin-top: 4px;">
              <span class="pill info">{hook.source}</span>
              <span class="spacer"></span>
              <span
                class="meta mono"
                style="overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 128px;"
              >
                {hook.workflow_id
                  ? workflowName(hook.workflow_id)
                  : (hook.agent_name ?? "")}
              </span>
            </div>
          </button>
        {/each}
      {/if}
    </div>

    <div class="section-divider stack" style="gap: 6px;">
      <button
        type="button"
        class="small"
        style="width: 100%;"
        onclick={() => toggleComposer("schedule")}
      >
        {showNewSchedule ? "Close New Schedule" : "+ New Schedule"}
      </button>
      <button
        type="button"
        class="small"
        style="width: 100%;"
        onclick={() => toggleComposer("webhook")}
      >
        {showNewWebhook ? "Close New Webhook" : "+ New Webhook"}
      </button>
    </div>
  </aside>

  <!-- Main Workspace Column -->
  <main class="plans-main-col">
    {#if error}
      <div class="error" role="alert">{error}</div>
    {/if}
    {#if notice}
      <div class="notice" role="status">{notice}</div>
    {/if}

    <!-- Top Header & Section Sub-Nav -->
    <div class="plan-header-shell">
      <div class="plan-header-body">
        <div class="plan-title-row">
          <div class="plan-title-group">
            <h3 class="plan-title">Schedules &amp; Webhooks</h3>
            <span class={["pill", { ok: enabledTriggersCount > 0 }]}>
              {enabledTriggersCount} active
            </span>
            {#if activeRunsCount > 0}
              <span class="pill running num">
                {activeRunsCount} running/queued
              </span>
            {/if}
            {#if failedRunsCount > 0}
              <span class="pill failed num">{failedRunsCount} failed</span>
            {/if}
          </div>

          <div class="plan-util-actions">
            <button
              type="button"
              class="ghost small"
              onclick={loadAll}
              disabled={loading}
            >
              {loading ? "Loading…" : "Refresh"}
            </button>
          </div>
        </div>

        <div class="plan-meta-row">
          <p class="plan-summary">
            Cron schedules, state transitions, lifecycle events, and signed inbound webhooks that enqueue runs or start workflows.
          </p>
          <div class="stat-strip compact" aria-label="Trigger and run counts">
            <span class="stat-chip">
              schedules <strong>{enabledSchedulesCount}/{schedules.length}</strong>
            </span>
            <span class="stat-chip">
              webhooks <strong>{enabledWebhooksCount}/{webhooks.length}</strong>
            </span>
            <span class="stat-chip">
              runs <strong>{runs.length}</strong>
            </span>
            <span class="stat-chip">
              completed <strong>{completedRunsCount}</strong>
            </span>
          </div>
        </div>
      </div>

      <div class="plan-subnav">
        <div class="plan-tabs" role="tablist" aria-label="Trigger sections">
          <button
            type="button"
            class={["plan-tab", { active: activeSection === "all" }]}
            role="tab"
            aria-selected={activeSection === "all"}
            onclick={() => (activeSection = "all")}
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
              <rect x="3" y="4" width="18" height="6" rx="1.5" />
              <rect x="3" y="14" width="18" height="6" rx="1.5" />
            </svg>
            <span>All Triggers</span>
            <span class="tab-badge mono">{totalTriggersCount}</span>
          </button>

          <button
            type="button"
            class={["plan-tab", { active: activeSection === "schedules" }]}
            role="tab"
            aria-selected={activeSection === "schedules"}
            onclick={() => (activeSection = "schedules")}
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
              <circle cx="12" cy="12" r="9" />
              <polyline points="12 7 12 12 15.5 14" />
            </svg>
            <span>Schedules</span>
            <span class="tab-badge mono">{schedules.length}</span>
          </button>

          <button
            type="button"
            class={["plan-tab", { active: activeSection === "webhooks" }]}
            role="tab"
            aria-selected={activeSection === "webhooks"}
            onclick={() => (activeSection = "webhooks")}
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
              <path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71" />
              <path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71" />
            </svg>
            <span>Inbound Webhooks</span>
            <span class="tab-badge mono">{webhooks.length}</span>
          </button>
        </div>

        <div class="plan-subnav-actions">
          {#if selectedTrigger}
            <span class="pill info">Scoped: {selectedTriggerName}</span>
            <button
              type="button"
              class="ghost small"
              onclick={() => (selectedTrigger = null)}
            >
              Clear ×
            </button>
            <span class="subnav-sep" aria-hidden="true"></span>
          {/if}

          {#if activeSection !== "webhooks"}
            <button
              type="button"
              class={[
                "small",
                { primary: activeSection === "schedules" && !showNewSchedule },
              ]}
              onclick={() => toggleComposer("schedule")}
            >
              {showNewSchedule ? "Close Schedule" : "+ New Schedule"}
            </button>
          {/if}

          {#if activeSection !== "schedules"}
            <button
              type="button"
              class={[
                "small",
                { primary: activeSection === "webhooks" && !showNewWebhook },
              ]}
              onclick={() => toggleComposer("webhook")}
            >
              {showNewWebhook ? "Close Webhook" : "+ New Webhook"}
            </button>
          {/if}
        </div>
      </div>
    </div>

    <!-- Two-Column Workspace: Triggers List + Sticky Recent Runs Rail -->
    <div class="schedules-layout">
      <div class="stack" style="gap: 18px; min-width: 0;">
        {#if activeSection === "all" || activeSection === "schedules"}
          <section class="stack" style="gap: 10px;">
            <div class="milestone-head" style="margin-bottom: 0;">
              <div class="row" style="gap: 8px;">
                <h3>Schedules</h3>
                <span class="pill num">
                  {enabledSchedulesCount}/{schedules.length} enabled
                </span>
              </div>
              <button
                type="button"
                class="ghost small"
                onclick={() => toggleComposer("schedule")}
              >
                {showNewSchedule ? "Close" : "+ New Schedule"}
              </button>
            </div>

            <details
              class="fold panel"
              bind:open={showNewSchedule}
              style={showNewSchedule
                ? "border-color: var(--border-strong); border-top: 3px solid var(--brand);"
                : "padding: 10px 14px; border-color: var(--border-strong);"}
            >
              <summary>New Schedule</summary>
              <form
                class="stack"
                onsubmit={createSchedule}
                style="margin-top: 10px; gap: 10px;"
              >
                <div class="grid-3">
                  <label class="field">
                    <span>Name</span>
                    <input
                      type="text"
                      bind:value={schName}
                      placeholder="Nightly triage"
                      required
                    />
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
                      <input
                        type="text"
                        bind:value={schLabelFilter}
                        placeholder="needs-review"
                      />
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
                        <input
                          type="text"
                          bind:value={schMentionFilter}
                          placeholder="@reviewer"
                        />
                      </label>
                    {:else}
                      <label class="field">
                        <span>Label filter (optional)</span>
                        <input
                          type="text"
                          bind:value={schLabelFilter}
                          placeholder="auto"
                        />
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
                      <input
                        type="text"
                        bind:value={schLabelFilter}
                        placeholder="auto"
                      />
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
                    <span>
                      {schWorkflowId ? "Fallback Agent (optional)" : "Agent name"}
                    </span>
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
                  <button
                    type="submit"
                    class="primary small"
                    disabled={schSubmitting}
                  >
                    {schSubmitting ? "Creating…" : "Create Schedule"}
                  </button>
                  <button
                    type="button"
                    class="ghost small"
                    onclick={() => (showNewSchedule = false)}
                  >
                    Cancel
                  </button>
                </div>
              </form>
            </details>

            {#if schedules.length === 0}
              <div
                style="padding: 24px 18px; text-align: center; border: 1px dashed var(--border-strong); border-radius: 8px; background: var(--surface-muted);"
              >
                <p style="margin: 0 0 4px; font-size: 13.5px; font-weight: 600; color: var(--text);">
                  No schedules configured yet
                </p>
                <p class="meta" style="margin: 0 0 12px;">
                  Create a cron timer, issue state transition, or lifecycle event trigger.
                </p>
                <button
                  type="button"
                  class="primary small"
                  onclick={() => (showNewSchedule = true)}
                >
                  + New Schedule
                </button>
              </div>
            {:else}
              <div class="stack" style="gap: 8px;">
                {#each schedules as sch (sch.id)}
                  <div
                    class={["card", { archived: !sch.enabled }]}
                    role="group"
                    aria-label={sch.name}
                    style={selectedTrigger?.kind === "schedule" &&
                    selectedTrigger.id === sch.id
                      ? "cursor: default; margin-bottom: 0; border-color: var(--brand-border); box-shadow: inset 3px 0 0 var(--brand), var(--shadow-xs);"
                      : "cursor: default; margin-bottom: 0;"}
                    oncontextmenu={(e) => openScheduleMenu(e, sch)}
                  >
                    <div class="between" style="margin-bottom: 6px;">
                      <div class="row" style="gap: 6px;">
                        <button
                          type="button"
                          style="padding: 0; border: 0; background: transparent; box-shadow: none; font-size: 14px; font-weight: 600; color: var(--text); text-align: left;"
                          onclick={() => selectTrigger("schedule", sch.id)}
                          title="Filter recent runs to this schedule"
                        >
                          {sch.name}
                        </button>
                        <span
                          class={[
                            "pill",
                            {
                              cron: sch.kind === "cron",
                              accent: sch.kind === "event",
                            },
                          ]}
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

                      <label
                        class="switch"
                        title={sch.enabled ? "Disable schedule" : "Enable schedule"}
                      >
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
                        <span class="pill ok">
                          workflow: {workflowName(sch.workflow_id)}
                        </span>
                      {/if}
                      {#if sch.agent_name}
                        <span class="pill mono">agent: {sch.agent_name}</span>
                      {/if}
                      {#if sch.project_id}
                        <span class="pill">{projectName(sch.project_id)}</span>
                      {/if}
                      {#if (triggerRunCounts.get(sch.id) ?? 0) > 0}
                        <span class="pill num">
                          {triggerRunCounts.get(sch.id)} run{triggerRunCounts.get(sch.id) === 1 ? "" : "s"}
                        </span>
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
                      <div
                        class="mono"
                        style="margin-bottom: 8px; padding: 7px 10px; border-radius: 7px; background: var(--surface-muted); border: 1px solid var(--border); color: var(--text-secondary); white-space: pre-wrap; word-break: break-word;"
                      >
                        {sch.prompt_template}
                      </div>
                    {/if}
                    {#if sch.webhook_url}
                      <div
                        class="meta mono"
                        style="margin-bottom: 8px; word-break: break-all;"
                      >
                        webhook: {sch.webhook_url}
                      </div>
                    {/if}

                    <div class="row" style="gap: 6px;">
                      <button
                        type="button"
                        class="small"
                        onclick={() => triggerScheduleNow(sch)}
                      >
                        Run now
                      </button>
                      <div class="spacer"></div>
                      {#if confirmDeleteScheduleId === sch.id}
                        <span class="meta" style="color: var(--danger-text);">
                          Delete?
                        </span>
                        <button
                          type="button"
                          class="small danger"
                          onclick={() => deleteSchedule(sch)}
                        >
                          Confirm
                        </button>
                        <button
                          type="button"
                          class="small"
                          onclick={() => {
                            confirmDeleteScheduleId = null;
                          }}
                        >
                          Cancel
                        </button>
                      {:else}
                        <button
                          type="button"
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
              </div>
            {/if}
          </section>
        {/if}

        {#if activeSection === "all" || activeSection === "webhooks"}
          <section class="stack" style="gap: 10px;">
            <div class="milestone-head" style="margin-bottom: 0;">
              <div class="row" style="gap: 8px;">
                <h3>Inbound Webhooks</h3>
                <span class="pill num">
                  {enabledWebhooksCount}/{webhooks.length} enabled
                </span>
              </div>
              <button
                type="button"
                class="ghost small"
                onclick={() => toggleComposer("webhook")}
              >
                {showNewWebhook ? "Close" : "+ New Webhook"}
              </button>
            </div>

            {#if createdWebhook}
              <div class="signal-gate-bar" style="margin: 0;">
                <div class="signal-gate-head" style="margin-bottom: 6px;">
                  <span>
                    Webhook created — save signing secret now (shown once)
                  </span>
                  <button
                    type="button"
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
                      type="button"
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
                      type="button"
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

            <details
              class="fold panel"
              bind:open={showNewWebhook}
              style={showNewWebhook
                ? "border-color: var(--border-strong); border-top: 3px solid var(--brand);"
                : "padding: 10px 14px; border-color: var(--border-strong);"}
            >
              <summary>New Webhook</summary>
              <form
                class="stack"
                onsubmit={createWebhook}
                style="margin-top: 10px; gap: 10px;"
              >
                <div class="grid-3">
                  <label class="field">
                    <span>Name</span>
                    <input
                      type="text"
                      bind:value={whName}
                      placeholder="GitHub PRs"
                      required
                    />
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
                    <input
                      type="text"
                      bind:value={whLabelFilter}
                      placeholder="agent"
                    />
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
                    <span>
                      {whWorkflowId ? "Fallback Agent (optional)" : "Agent name"}
                    </span>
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
                  <button
                    type="submit"
                    class="primary small"
                    disabled={whSubmitting}
                  >
                    {whSubmitting ? "Creating…" : "Create Webhook"}
                  </button>
                  <button
                    type="button"
                    class="ghost small"
                    onclick={() => (showNewWebhook = false)}
                  >
                    Cancel
                  </button>
                </div>
              </form>
            </details>

            {#if webhooks.length === 0}
              <div
                style="padding: 24px 18px; text-align: center; border: 1px dashed var(--border-strong); border-radius: 8px; background: var(--surface-muted);"
              >
                <p style="margin: 0 0 4px; font-size: 13.5px; font-weight: 600; color: var(--text);">
                  No inbound webhooks configured yet
                </p>
                <p class="meta" style="margin: 0 0 12px;">
                  Accept signed events from GitHub, Linear, or generic JSON endpoints.
                </p>
                <button
                  type="button"
                  class="primary small"
                  onclick={() => (showNewWebhook = true)}
                >
                  + New Webhook
                </button>
              </div>
            {:else}
              <div class="stack" style="gap: 8px;">
                {#each webhooks as hook (hook.id)}
                  <div
                    class={["card", { archived: !hook.enabled }]}
                    role="group"
                    aria-label={hook.name}
                    style={selectedTrigger?.kind === "webhook" &&
                    selectedTrigger.id === hook.id
                      ? "cursor: default; margin-bottom: 0; border-color: var(--brand-border); box-shadow: inset 3px 0 0 var(--brand), var(--shadow-xs);"
                      : "cursor: default; margin-bottom: 0;"}
                    oncontextmenu={(e) => openWebhookMenu(e, hook)}
                  >
                    <div class="between" style="margin-bottom: 6px;">
                      <div class="row" style="gap: 6px;">
                        <button
                          type="button"
                          style="padding: 0; border: 0; background: transparent; box-shadow: none; font-size: 14px; font-weight: 600; color: var(--text); text-align: left;"
                          onclick={() => selectTrigger("webhook", hook.id)}
                          title="Filter recent runs to this webhook"
                        >
                          {hook.name}
                        </button>
                        <span class="pill info">{hook.source}</span>
                        {#if hook.label_filter}
                          <span class="pill">label: {hook.label_filter}</span>
                        {/if}
                        {#if hook.workflow_id}
                          <span class="pill ok">
                            workflow: {workflowName(hook.workflow_id)}
                          </span>
                        {/if}
                        {#if hook.agent_name}
                          <span class="pill mono">agent: {hook.agent_name}</span>
                        {/if}
                        {#if hook.project_id}
                          <span class="pill">{projectName(hook.project_id)}</span>
                        {/if}
                        {#if (triggerRunCounts.get(hook.id) ?? 0) > 0}
                          <span class="pill num">
                            {triggerRunCounts.get(hook.id)} run{triggerRunCounts.get(hook.id) === 1 ? "" : "s"}
                          </span>
                        {/if}
                      </div>

                      <label
                        class="switch"
                        title={hook.enabled ? "Disable webhook" : "Enable webhook"}
                      >
                        <input
                          type="checkbox"
                          checked={hook.enabled}
                          onchange={() => toggleWebhook(hook)}
                        />
                        <span class="switch-track"></span>
                      </label>
                    </div>

                    <div
                      style="display: flex; align-items: center; gap: 8px; margin-bottom: 8px; padding: 6px 8px 6px 10px; border-radius: 7px; background: var(--surface-muted); border: 1px solid var(--border);"
                    >
                      <code
                        class="mono"
                        style="flex: 1; min-width: 0; word-break: break-all; color: var(--text-secondary);"
                      >
                        POST {webhookReceiveUrl(hook.id)}
                      </code>
                      <button
                        type="button"
                        class="small"
                        onclick={() =>
                          copyText(webhookReceiveUrl(hook.id), `url-${hook.id}`)}
                      >
                        {copiedKey === `url-${hook.id}` ? "Copied" : "Copy URL"}
                      </button>
                    </div>

                    {#if hook.prompt_template}
                      <div
                        class="mono"
                        style="margin-bottom: 8px; padding: 7px 10px; border-radius: 7px; background: var(--surface-muted); border: 1px solid var(--border); color: var(--text-secondary); white-space: pre-wrap; word-break: break-word;"
                      >
                        {hook.prompt_template}
                      </div>
                    {/if}

                    <div class="row" style="gap: 6px;">
                      <span class="meta">Updated {formatTime(hook.updated_at)}</span>
                      <div class="spacer"></div>
                      {#if confirmDeleteWebhookId === hook.id}
                        <span class="meta" style="color: var(--danger-text);">
                          Delete?
                        </span>
                        <button
                          type="button"
                          class="small danger"
                          onclick={() => deleteWebhook(hook)}
                        >
                          Confirm
                        </button>
                        <button
                          type="button"
                          class="small"
                          onclick={() => {
                            confirmDeleteWebhookId = null;
                          }}
                        >
                          Cancel
                        </button>
                      {:else}
                        <button
                          type="button"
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
              </div>
            {/if}
          </section>
        {/if}
      </div>

      <!-- Sticky Right Rail: Recent Runs -->
      <aside class="detail-sticky">
        <div
          class="panel stack"
          style="border-color: var(--border-strong); border-top: 3px solid var(--brand); gap: 10px;"
        >
          <div class="between">
            <div class="row" style="gap: 7px;">
              <h3 style="font-size: 13.5px; font-weight: 650;">Recent Runs</h3>
              <span class="pill num">{filteredRuns.length}</span>
            </div>
            <button type="button" class="small ghost" onclick={loadRuns}>
              Refresh
            </button>
          </div>

          {#if selectedTrigger}
            <div
              class="between"
              style="padding: 5px 9px; border-radius: 7px; background: var(--info-bg); border: 1px solid var(--info-border);"
            >
              <span class="meta">
                Scoped to <strong style="color: var(--text);">{selectedTriggerName}</strong>
              </span>
              <button
                type="button"
                class="ghost small"
                onclick={() => (selectedTrigger = null)}
              >
                Show all ({runs.length})
              </button>
            </div>
          {/if}

          <div
            class="filter-pills"
            role="group"
            aria-label="Filter runs by status"
            style="margin-bottom: 2px;"
          >
            <button
              type="button"
              class={["filter-pill", { active: runStatusFilter === "" }]}
              onclick={() => (runStatusFilter = "")}
            >
              All
            </button>
            {#each RUN_STATUSES as st (st.value)}
              <button
                type="button"
                class={["filter-pill", { active: runStatusFilter === st.value }]}
                onclick={() => (runStatusFilter = st.value)}
              >
                {st.label}
              </button>
            {/each}
          </div>

          {#if filteredRuns.length === 0}
            <div
              style="padding: 18px 14px; text-align: center; border: 1px dashed var(--border-strong); border-radius: 8px; background: var(--surface-muted);"
            >
              <p class="meta" style="margin: 0;">
                {#if selectedTrigger}
                  No {runStatusFilter ? `${runStatusFilter} ` : ""}runs recorded for “{selectedTriggerName}”.
                {:else}
                  No runs match the current filter.
                {/if}
              </p>
              {#if selectedTrigger || runStatusFilter}
                <button
                  type="button"
                  class="small"
                  style="margin-top: 8px;"
                  onclick={() => {
                    selectedTrigger = null;
                    runStatusFilter = "";
                  }}
                >
                  Clear filters
                </button>
              {/if}
            </div>
          {:else}
            <div class="stack" style="gap: 8px;">
              {#each filteredRuns as run (run.id)}
                <div class="run-item" style="margin-bottom: 0;">
                  <div class="between" style="margin-bottom: 5px;">
                    <div class="row" style="gap: 5px;">
                      <span class="pill {run.status}">{run.status}</span>
                      <span class="pill">{run.trigger_kind}</span>
                      {#if run.trigger_id && triggerNamesById.has(run.trigger_id)}
                        <span
                          class="pill mono"
                          title="Triggered by {triggerNamesById.get(run.trigger_id)}"
                        >
                          {triggerNamesById.get(run.trigger_id)}
                        </span>
                      {/if}
                      {#if run.outcome}
                        <span class="pill {run.outcome}">{run.outcome}</span>
                      {/if}
                    </div>
                    <span class="meta">{formatTime(run.created_at)}</span>
                  </div>

                  <div class="row" style="gap: 8px; margin-bottom: 5px;">
                    <span class="mono" style="font-weight: 600;">
                      {run.agent_name}
                    </span>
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
                            run.workflow_run_id &&
                            onOpenWorkflowRun(run.workflow_run_id)}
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
                        type="button"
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
                    <div
                      class="meta"
                      style="color: var(--danger-text); margin-top: 4px; word-break: break-word;"
                    >
                      {run.error}
                    </div>
                  {/if}
                </div>
              {/each}
            </div>
          {/if}
        </div>
      </aside>
    </div>
  </main>
</div>
