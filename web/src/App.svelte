<script lang="ts">
  import type {
    Identity,
    ProjectSummary,
    Run,
    WorkflowDetail,
  } from "./lib/types";
  import { api, getToken, initLocalServerUrl, setToken } from "./lib/api";
  import { navigate, parseRoute, type RouteState, type TabId } from "./lib/router";
  import TopBar from "./components/TopBar.svelte";
  import ContextMenu from "./components/ContextMenu.svelte";
  import ToastStack from "./components/ToastStack.svelte";
  import PlansView from "./components/PlansView.svelte";
  import SchedulesView from "./components/SchedulesView.svelte";
  import WorkflowsView from "./components/WorkflowsView.svelte";
  import RunsView from "./components/RunsView.svelte";
  import WorkerView from "./components/WorkerView.svelte";
  import SettingsView from "./components/SettingsView.svelte";
  import ServerConnectionCard from "./components/ServerConnectionCard.svelte";
  import OnboardingWizard from "./components/OnboardingWizard.svelte";

  const initialRoute = parseRoute(
    typeof window !== "undefined" ? window.location.pathname : "/",
  );

  let authChecked = $state(false);
  let me = $state<Identity | null>(null);
  let activeTab = $state<TabId>(initialRoute.tab);
  let showArchived = $state(false);
  let selectedProjectId = $state<string | null>(initialRoute.projectId);
  let selectedWorkflowId = $state<string | null>(initialRoute.workflowId);
  let selectedWorkflowRunId = $state<string | null>(initialRoute.workflowRunId);
  let selectedRunId = $state<string | null>(initialRoute.runId ?? null);

  let projects = $state<ProjectSummary[]>([]);
  let workflows = $state<WorkflowDetail[]>([]);
  let runs = $state<Run[]>([]);
  let bannerError = $state("");
  let autoSelectedInitialPlan = false;
  let onboardingOpen = $state(false);
  let checkedInitialOnboarding = false;

  const activeRunCount = $derived(
    runs.filter((r) => r.status === "running").length,
  );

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
      projects.length > 0
    ) {
      autoSelectedInitialPlan = true;
      selectedProjectId = projects[0].id;
      navigate(currentRoute(), true);
    }
  });

  async function loadWorkflows() {
    workflows = await api<WorkflowDetail[]>("GET", "/workflows");
  }

  async function loadRuns() {
    runs = await api<Run[]>("GET", "/runs?limit=200");
  }

  async function refreshAll() {
    if (!me) return;
    bannerError = "";
    try {
      await Promise.all([loadProjects(), loadWorkflows(), loadRuns()]);
    } catch (err) {
      bannerError = err instanceof Error ? err.message : String(err);
    }
  }

  async function handleConnected() {
    await checkMe();
    if (me) {
      await refreshAll();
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
      workflowId: selectedWorkflowId,
      workflowRunId: selectedWorkflowRunId,
      runId: selectedRunId,
    };
  }

  function applyRoute(route: RouteState) {
    activeTab = route.tab;
    selectedProjectId = route.projectId;
    selectedWorkflowId = route.workflowId;
    selectedWorkflowRunId = route.workflowRunId;
    selectedRunId = route.runId ?? null;
  }

  $effect(() => {
    void (async () => {
      await initLocalServerUrl();
      await checkMe();
    })();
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
      workflows = [];
      runs = [];
      return;
    }
    void refreshAll();
    if (!checkedInitialOnboarding) {
      checkedInitialOnboarding = true;
      const dismissed =
        typeof localStorage !== "undefined" &&
        localStorage.getItem("monkeys.onboarding.dismissed") === "1";
      if (!dismissed) {
        void api<unknown[]>("GET", "/agent-profiles")
          .then((profiles) => {
            if (Array.isArray(profiles) && profiles.length === 0) {
              onboardingOpen = true;
            }
          })
          .catch(() => {});
      }
    }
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
    selectedWorkflowId = null;
    selectedWorkflowRunId = null;
    selectedRunId = null;
    navigate(currentRoute(), true);
    bannerError = "";
  }

  function handleTab(t: TabId) {
    if (t !== "workflows") selectedWorkflowRunId = null;
    if (t !== "runs") selectedRunId = null;
    activeTab = t;
    navigate(currentRoute());
  }

  function handleSelectProject(id: string | null) {
    selectedProjectId = id;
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

  function handleSelectRun(id: string | null, replace = false) {
    selectedRunId = id;
    navigate(currentRoute(), replace);
  }

  function handleRunsChanged(nextRuns: Run[]) {
    runs = nextRuns;
  }

  function handleToggleShowArchived(v: boolean) {
    showArchived = v;
    if (me) {
      void loadProjects().catch((err) => {
        bannerError = err instanceof Error ? err.message : String(err);
      });
    }
  }

  function openPlanFromElsewhere(projectId: string) {
    selectedProjectId = projectId;
    selectedWorkflowRunId = null;
    selectedRunId = null;
    activeTab = "plans";
    navigate(currentRoute());
  }

  function openWorkflowRunFromElsewhere(workflowRunId: string) {
    selectedWorkflowRunId = workflowRunId;
    selectedRunId = null;
    activeTab = "workflows";
    navigate(currentRoute());
  }

  function openRunsFromElsewhere(runId: string | null = null) {
    selectedRunId = runId;
    selectedWorkflowRunId = null;
    activeTab = "runs";
    navigate(currentRoute());
  }
</script>

<TopBar
  {activeTab}
  onTab={handleTab}
  {activeRunCount}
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
    <div class="signed-out-card" style="max-width: 440px; width: 100%;">
      <ServerConnectionCard onConnected={handleConnected} />
    </div>
  </div>
{:else if activeTab === "plans"}
  <PlansView
    {projects}
    {workflows}
    {showArchived}
    {selectedProjectId}
    onToggleShowArchived={handleToggleShowArchived}
    onSelectProject={handleSelectProject}
    onOpenWorkflowRun={openWorkflowRunFromElsewhere}
    onOpenRun={openRunsFromElsewhere}
    onRefresh={refreshAll}
  />
{:else if activeTab === "schedules"}
  <SchedulesView
    {projects}
    {workflows}
    isLocal={me?.via === "local"}
    onOpenPlan={openPlanFromElsewhere}
    onOpenWorkflowRun={openWorkflowRunFromElsewhere}
  />
{:else if activeTab === "workflows"}
  <WorkflowsView
    {projects}
    {selectedWorkflowId}
    {selectedWorkflowRunId}
    onSelectWorkflow={handleSelectWorkflow}
    onSelectWorkflowRun={handleSelectWorkflowRun}
    onOpenRuns={openRunsFromElsewhere}
    onOpenPlan={openPlanFromElsewhere}
    onWorkflowsChanged={loadWorkflows}
  />
{:else if activeTab === "runs"}
  <RunsView
    {projects}
    {workflows}
    {me}
    {selectedRunId}
    onSelectRun={handleSelectRun}
    onOpenWorkflowRun={openWorkflowRunFromElsewhere}
    onOpenPlan={openPlanFromElsewhere}
    onRunsChanged={handleRunsChanged}
  />
{:else if activeTab === "worker"}
  <WorkerView />
{:else}
  <SettingsView onOpenOnboarding={() => (onboardingOpen = true)} />
{/if}

<OnboardingWizard
  open={onboardingOpen}
  onClose={() => (onboardingOpen = false)}
  onOpenWorkflowRun={openWorkflowRunFromElsewhere}
  onCompleted={() => void refreshAll()}
/>

<ContextMenu />
<ToastStack />
