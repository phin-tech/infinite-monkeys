<script lang="ts">
  import type { Identity, Issue, ProjectSummary, WorkflowDetail } from "./lib/types";
  import { api, getToken, setToken } from "./lib/api";
  import { navigate, parseRoute, type RouteState, type TabId } from "./lib/router";
  import TopBar from "./components/TopBar.svelte";
  import ContextMenu from "./components/ContextMenu.svelte";
  import ToastStack from "./components/ToastStack.svelte";
  import PlansView from "./components/PlansView.svelte";
  import SchedulesView from "./components/SchedulesView.svelte";
  import WorkflowsView from "./components/WorkflowsView.svelte";
  import WorkerView from "./components/WorkerView.svelte";
  import SettingsView from "./components/SettingsView.svelte";

  const initialRoute = parseRoute(
    typeof window !== "undefined" ? window.location.pathname : "/",
  );

  let authChecked = $state(false);
  let me = $state<Identity | null>(null);
  let activeTab = $state<TabId>(initialRoute.tab);
  let showArchived = $state(false);
  let selectedProjectId = $state<string | null>(initialRoute.projectId);
  let selectedIssueId = $state<string | null>(initialRoute.issueId);
  let selectedWorkflowId = $state<string | null>(initialRoute.workflowId);
  let selectedWorkflowRunId = $state<string | null>(initialRoute.workflowRunId);

  let projects = $state<ProjectSummary[]>([]);
  let issues = $state<Issue[]>([]);
  let workflows = $state<WorkflowDetail[]>([]);
  let bannerError = $state("");
  let autoSelectedInitialPlan = false;

  async function loadProjects() {
    projects = await api<ProjectSummary[]>(
      "GET",
      `/projects?include_archived=${showArchived ? "true" : "false"}`,
    );
  }

  $effect(() => {
    if (
      !autoSelectedInitialPlan &&
      activeTab === "plans" &&
      !selectedProjectId &&
      !selectedIssueId &&
      projects.length > 0
    ) {
      autoSelectedInitialPlan = true;
      selectedProjectId = projects[0].id;
      navigate(currentRoute(), true);
    }
  });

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

  function currentRoute(): RouteState {
    return {
      tab: activeTab,
      projectId: selectedProjectId,
      issueId: selectedIssueId,
      workflowId: selectedWorkflowId,
      workflowRunId: selectedWorkflowRunId,
    };
  }

  function applyRoute(route: RouteState) {
    activeTab = route.tab;
    selectedProjectId = route.projectId;
    selectedIssueId = route.issueId;
    selectedWorkflowId = route.workflowId;
    selectedWorkflowRunId = route.workflowRunId;
  }

  $effect(() => {
    void checkMe();
  });

  // Canonicalize `/` or `/app` on load and sync browser Back / Forward.
  $effect(() => {
    if (window.location.pathname === "/" || window.location.pathname === "/app") {
      navigate(currentRoute(), true);
    }
    const handlePopState = () => {
      applyRoute(parseRoute(window.location.pathname));
    };
    window.addEventListener("popstate", handlePopState);
    return () => window.removeEventListener("popstate", handlePopState);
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
    activeTab = "plans";
    selectedProjectId = null;
    selectedIssueId = null;
    selectedWorkflowId = null;
    selectedWorkflowRunId = null;
    navigate(currentRoute(), true);
    bannerError = "";
  }

  function handleTab(t: TabId) {
    if (t !== "workflows") selectedWorkflowRunId = null;
    activeTab = t;
    navigate(currentRoute());
  }

  function handleSelectProject(id: string | null) {
    selectedProjectId = id;
    navigate(currentRoute());
  }

  function handleSelectIssue(id: string | null) {
    selectedIssueId = id;
    navigate(currentRoute());
  }

  function handleSelectWorkflow(id: string | null, replace = false) {
    selectedWorkflowId = id;
    if (!replace) {
      selectedWorkflowRunId = null;
    }
    navigate(currentRoute(), replace);
  }

  function handleSelectWorkflowRun(id: string | null, replace = false) {
    selectedWorkflowRunId = id;
    navigate(currentRoute(), replace);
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
    const match = issues.find((i) => i.id === issueId);
    selectedProjectId = match?.project ?? null;
    selectedIssueId = issueId;
    selectedWorkflowRunId = null;
    activeTab = "plans";
    navigate(currentRoute());
  }

  function openWorkflowRunFromElsewhere(workflowRunId: string) {
    selectedWorkflowRunId = workflowRunId;
    activeTab = "workflows";
    navigate(currentRoute());
  }
</script>

<TopBar
  {activeTab}
  onTab={handleTab}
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
    {selectedProjectId}
    {selectedIssueId}
    onToggleShowArchived={handleToggleShowArchived}
    onSelectProject={handleSelectProject}
    onSelectIssue={handleSelectIssue}
    onOpenWorkflowRun={openWorkflowRunFromElsewhere}
    onRefresh={refreshAll}
  />
{:else if activeTab === "schedules"}
  <SchedulesView
    {projects}
    {workflows}
    isLocal={me?.via === "local"}
    onOpenIssue={openIssueFromElsewhere}
    onOpenWorkflowRun={openWorkflowRunFromElsewhere}
  />
{:else if activeTab === "workflows"}
  <WorkflowsView
    {projects}
    {issues}
    {selectedWorkflowId}
    {selectedWorkflowRunId}
    onSelectWorkflow={handleSelectWorkflow}
    onSelectWorkflowRun={handleSelectWorkflowRun}
    onOpenIssue={openIssueFromElsewhere}
    onWorkflowsChanged={loadWorkflows}
  />
{:else if activeTab === "worker"}
  <WorkerView />
{:else}
  <SettingsView />
{/if}

<ContextMenu />
<ToastStack />
