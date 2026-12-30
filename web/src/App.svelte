<script lang="ts">
  import type { Identity, Issue, ProjectSummary, WorkflowDetail } from "./lib/types";
  import { api, getToken, setToken } from "./lib/api";
  import TopBar from "./components/TopBar.svelte";
  import ContextMenu from "./components/ContextMenu.svelte";
  import PlansView from "./components/PlansView.svelte";
  import SchedulesView from "./components/SchedulesView.svelte";
  import WorkflowsView from "./components/WorkflowsView.svelte";

  type TabId = "plans" | "schedules" | "workflows";

  let authChecked = $state(false);
  let me = $state<Identity | null>(null);
  let activeTab = $state<TabId>("plans");
  let showArchived = $state(false);
  let selectedIssueId = $state<string | null>(null);
  let selectedWorkflowRunId = $state<string | null>(null);

  let projects = $state<ProjectSummary[]>([]);
  let issues = $state<Issue[]>([]);
  let workflows = $state<WorkflowDetail[]>([]);
  let bannerError = $state("");

  async function loadProjects() {
    projects = await api<ProjectSummary[]>(
      "GET",
      `/projects?include_archived=${showArchived ? "true" : "false"}`,
    );
  }

  async function loadIssues() {
    issues = await api<Issue[]>(
      "GET",
      `/issues?include_archived=${showArchived ? "true" : "false"}`,
    );
  }

  async function loadWorkflows() {
    workflows = await api<WorkflowDetail[]>("GET", "/workflows");
  }

  async function refreshAll() {
    if (!me) return;
    bannerError = "";
    try {
      await Promise.all([loadProjects(), loadIssues(), loadWorkflows()]);
    } catch (err) {
      bannerError = err instanceof Error ? err.message : String(err);
    }
  }

  async function checkMe() {
    try {
      me = await api<Identity>("GET", "/me");
    } catch {
      me = null;
    } finally {
      authChecked = true;
    }
  }

  $effect(() => {
    void checkMe();
  });

  // Load data and refresh every 10s while signed in.
  $effect(() => {
    if (!me) {
      projects = [];
      issues = [];
      workflows = [];
      return;
    }
    void refreshAll();
    const timer = setInterval(() => {
      void refreshAll();
    }, 10_000);
    return () => clearInterval(timer);
  });

  async function handleConnectToken(token: string): Promise<string | null> {
    const previous = getToken();
    setToken(token);
    try {
      const identity = await api<Identity>("GET", "/me");
      me = identity;
      bannerError = "";
      return null;
    } catch (err) {
      if (token) {
        setToken(previous);
        return err instanceof Error ? err.message : String(err);
      }
      me = null;
      return null;
    }
  }

  async function handleLogout() {
    try {
      await fetch("/logout", { method: "POST", credentials: "same-origin" });
    } catch {
      // Clear local state regardless of network hiccup.
    }
    setToken("");
    me = null;
    selectedIssueId = null;
    selectedWorkflowRunId = null;
    bannerError = "";
  }

  function handleToggleShowArchived(v: boolean) {
    showArchived = v;
    if (me) {
      void Promise.all([loadProjects(), loadIssues()]).catch((err) => {
        bannerError = err instanceof Error ? err.message : String(err);
      });
    }
  }

  function openIssueFromElsewhere(issueId: string) {
    selectedIssueId = issueId;
    activeTab = "plans";
  }

  function openWorkflowRunFromElsewhere(workflowRunId: string) {
    selectedWorkflowRunId = workflowRunId;
    activeTab = "workflows";
  }
</script>

<TopBar
  {activeTab}
  onTab={(t) => {
    if (t !== "workflows") selectedWorkflowRunId = null;
    activeTab = t;
  }}
  {me}
  onConnectToken={handleConnectToken}
  onLogout={handleLogout}
/>

{#if bannerError}
  <div id="banner">
    <div class="error" role="alert">{bannerError}</div>
  </div>
{/if}

{#if !authChecked}
  <div class="view">
    <p class="meta">Checking session…</p>
  </div>
{:else if !me}
  <div class="view">
    <div class="panel signed-out-card">
      <h3 style="font-size: 16px; margin-bottom: 8px;">Infinite Monkeys Control Room</h3>
      <p class="meta" style="margin: 0 0 18px;">
        Sign in with Authelia or connect with an agent token (<span class="mono">imk_...</span>).
      </p>
      <div class="row" style="justify-content: center;">
        <a class="button primary" href="/login">Sign in</a>
      </div>
    </div>
  </div>
{:else if activeTab === "plans"}
  <PlansView
    {projects}
    {issues}
    {workflows}
    {showArchived}
    {selectedIssueId}
    onToggleShowArchived={handleToggleShowArchived}
    onSelectIssue={(id) => (selectedIssueId = id)}
    onOpenWorkflowRun={openWorkflowRunFromElsewhere}
    onRefresh={refreshAll}
  />
{:else if activeTab === "schedules"}
  <SchedulesView
    {projects}
    {workflows}
    onOpenIssue={openIssueFromElsewhere}
    onOpenWorkflowRun={openWorkflowRunFromElsewhere}
  />
{:else}
  <WorkflowsView
    {projects}
    {issues}
    initialWorkflowRunId={selectedWorkflowRunId}
    onWorkflowRunHandled={() => {
      selectedWorkflowRunId = null;
    }}
    onOpenIssue={openIssueFromElsewhere}
    onWorkflowsChanged={loadWorkflows}
  />
{/if}

<ContextMenu />
