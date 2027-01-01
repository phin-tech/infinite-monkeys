<script lang="ts">
  import { api, getLocalServerUrl, getServerUrl } from "../lib/api";
  import { toast, toastError } from "../lib/toasts.svelte";
  import type { Run, Worker, WorkflowRunDetail } from "../lib/types";

  interface DetectedAgent {
    id: string;
    label: string;
    bin: string;
    available: boolean;
    path: string | null;
    version: string | null;
    install_hint: string;
  }

  interface OnboardingPreset {
    key: string;
    label: string;
    agent: string;
    role_summary: string;
    description: string;
    permission_mode: string;
    sandbox: string;
    effort: string | null;
    is_default_build: boolean;
    is_default_review: boolean;
    default_roles: string[];
    already_installed: boolean;
  }

  interface LocalWorkerStatus {
    running: boolean;
    pid: number | null;
    max_workers: number | null;
    lines: string[];
  }

  interface DesktopPrefs {
    auto_start_worker: boolean;
    max_workers: number;
  }

  interface DemoStartResponse {
    project_id: string;
    workflow_id: string;
    workflow_run_id: string;
    first_run_id: string;
  }

  interface TauriInternals {
    invoke: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
  }

  function getTauriInvoke(): TauriInternals["invoke"] | null {
    if (typeof window === "undefined") return null;
    const win = window as unknown as { __TAURI_INTERNALS__?: TauriInternals };
    return win.__TAURI_INTERNALS__?.invoke
      ? win.__TAURI_INTERNALS__.invoke.bind(win.__TAURI_INTERNALS__)
      : null;
  }

  let {
    open = false,
    onClose,
    onOpenWorkflowRun,
    onCompleted,
  }: {
    open: boolean;
    onClose: () => void;
    onOpenWorkflowRun: (workflowRunId: string) => void;
    onCompleted: () => void;
  } = $props();

  const tauriInvoke = getTauriInvoke();
  const isDesktop = tauriInvoke !== null;

  const STEPS = [
    {
      id: "agents",
      title: "Available Agents",
      tab: "settings",
      callout: "Agent CLIs are managed in Settings",
    },
    {
      id: "presets",
      title: "Install Presets",
      tab: "settings",
      callout: "Reusable Agent Profiles live in Settings",
    },
    {
      id: "worker",
      title: "Launch Worker",
      tab: "worker",
      callout: "Monitor & control workers in the Worker tab",
    },
    {
      id: "demo",
      title: "Demo Run",
      tab: "workflows",
      callout: "Multi-step runs appear live in Workflows",
    },
  ] as const;

  let stepIndex = $state(0);
  let loading = $state(false);
  let agents = $state<DetectedAgent[]>([]);
  let presets = $state<OnboardingPreset[]>([]);
  let selectedPresets = $state<Record<string, boolean>>({});
  let presetStyle = $state<"balanced" | "builders" | "reviewers">("balanced");
  let installingPresets = $state(false);
  let installedSummary = $state<string | null>(null);

  const availableAgentIds = $derived(
    new Set(agents.filter((a) => a.available).map((a) => a.id)),
  );

  const sortedPresets = $derived.by(() => {
    return [...presets].sort((a, b) => {
      const aAvail = availableAgentIds.has(a.agent) ? 0 : 1;
      const bAvail = availableAgentIds.has(b.agent) ? 0 : 1;
      return aAvail - bAvail;
    });
  });

  function applyPresetStyle(style: "balanced" | "builders" | "reviewers") {
    presetStyle = style;
    const next: Record<string, boolean> = {};
    const avail = availableAgentIds;
    if (style === "balanced") {
      // Pick the first available builder + first available reviewer (preferring a second agent for review).
      const builder = presets.find(
        (p) => !p.already_installed && avail.has(p.agent) && p.is_default_build,
      );
      if (builder) next[builder.key] = true;
      const reviewer =
        presets.find(
          (p) =>
            !p.already_installed &&
            avail.has(p.agent) &&
            p.is_default_review &&
            p.agent !== builder?.agent,
        ) ??
        presets.find(
          (p) =>
            !p.already_installed && avail.has(p.agent) && p.is_default_review,
        );
      if (reviewer) next[reviewer.key] = true;
    } else if (style === "builders") {
      for (const p of presets) {
        if (!p.already_installed && avail.has(p.agent) && p.is_default_build) {
          next[p.key] = true;
        }
      }
    } else {
      for (const p of presets) {
        if (!p.already_installed && avail.has(p.agent) && p.is_default_review) {
          next[p.key] = true;
        }
      }
    }
    selectedPresets = next;
  }

  // Worker step state
  let localWorkerRunning = $state(false);
  let localWorkerPid = $state<number | null>(null);
  let autoStartWorker = $state(true);
  let workerBusy = $state(false);
  let remoteWorkers = $state<Worker[]>([]);

  // Demo step state
  let demoBusy = $state(false);
  let demoInfo = $state<DemoStartResponse | null>(null);
  let demoDetail = $state<WorkflowRunDetail | null>(null);
  let demoCleaning = $state(false);

  // Spotlight highlight rect around the relevant TopBar tab
  let spotlightRect = $state<{
    top: number;
    left: number;
    width: number;
    height: number;
  } | null>(null);

  const currentStep = $derived(STEPS[stepIndex]);
  const onlineWorkers = $derived(remoteWorkers.filter((w) => w.online));
  const hasAnyWorker = $derived(localWorkerRunning || onlineWorkers.length > 0);

  const defaultServerUrl = $derived.by(() => {
    const configured = getServerUrl();
    if (configured) return configured;
    if (isDesktop) return getLocalServerUrl();
    if (
      typeof window !== "undefined" &&
      (window.location.origin.startsWith("http://") ||
        window.location.origin.startsWith("https://"))
    ) {
      return window.location.origin;
    }
    return getLocalServerUrl();
  });

  const workerCliCmd = $derived(
    `monkeys worker --url ${defaultServerUrl} --max-workers 2`,
  );

  function updateSpotlight() {
    if (!open || typeof document === "undefined") {
      spotlightRect = null;
      return;
    }
    const target = document.querySelector<HTMLElement>(
      `[data-onboarding-tab="${currentStep.tab}"]`,
    );
    if (!target) {
      spotlightRect = null;
      return;
    }
    const rect = target.getBoundingClientRect();
    spotlightRect = {
      top: rect.top - 4,
      left: rect.left - 6,
      width: rect.width + 12,
      height: rect.height + 8,
    };
  }

  $effect(() => {
    if (!open) return;
    void stepIndex;
    updateSpotlight();
    const onResize = () => updateSpotlight();
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  });

  async function loadInitialData() {
    loading = true;
    try {
      const [detected, catalog, workers] = await Promise.all([
        api<DetectedAgent[]>("GET", "/onboarding/detect-agents"),
        api<OnboardingPreset[]>("GET", "/onboarding/presets"),
        api<Worker[]>("GET", "/workers").catch(() => [] as Worker[]),
      ]);
      agents = detected;
      presets = catalog;
      remoteWorkers = workers;

      applyPresetStyle("balanced");

      if (tauriInvoke) {
        try {
          const [status, prefs] = await Promise.all([
            tauriInvoke<LocalWorkerStatus>("local_worker_status"),
            tauriInvoke<DesktopPrefs>("get_desktop_prefs"),
          ]);
          localWorkerRunning = status.running;
          localWorkerPid = status.pid;
          autoStartWorker = prefs.auto_start_worker;
        } catch {
          // Ignore Tauri status errors.
        }
      }
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (open) {
      stepIndex = 0;
      installedSummary = null;
      void loadInitialData();
    }
  });

  // Poll worker status while on Step 3
  $effect(() => {
    if (!open || stepIndex !== 2) return;
    const poll = async () => {
      try {
        remoteWorkers = await api<Worker[]>("GET", "/workers");
      } catch {
        // ignore
      }
      if (tauriInvoke) {
        try {
          const status = await tauriInvoke<LocalWorkerStatus>(
            "local_worker_status",
          );
          localWorkerRunning = status.running;
          localWorkerPid = status.pid;
        } catch {
          // ignore
        }
      }
    };
    const timer = setInterval(() => void poll(), 2000);
    return () => clearInterval(timer);
  });

  // Poll demo workflow run while on Step 4
  $effect(() => {
    if (!open || !demoInfo) return;
    const runId = demoInfo.workflow_run_id;
    const poll = async () => {
      try {
        demoDetail = await api<WorkflowRunDetail>(
          "GET",
          `/workflow-runs/${encodeURIComponent(runId)}`,
        );
      } catch {
        // ignore
      }
    };
    void poll();
    const timer = setInterval(() => void poll(), 1200);
    return () => clearInterval(timer);
  });

  async function handleInstallPresets() {
    const keys = Object.entries(selectedPresets)
      .filter(([, v]) => v)
      .map(([k]) => k);
    if (keys.length === 0) {
      stepIndex = 2;
      return;
    }
    installingPresets = true;
    try {
      const res = await api<{ installed: string[]; skipped: string[] }>(
        "POST",
        "/onboarding/install-presets",
        { preset_keys: keys },
      );
      if (res.installed.length > 0) {
        installedSummary = `Installed ${res.installed.join(", ")}.`;
        toast(installedSummary);
      }
      presets = await api<OnboardingPreset[]>("GET", "/onboarding/presets");
      onCompleted();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      installingPresets = false;
    }
  }

  async function handleToggleAutoStart(next: boolean) {
    autoStartWorker = next;
    if (!tauriInvoke) return;
    try {
      await tauriInvoke("set_desktop_prefs", {
        autoStartWorker: next,
        maxWorkers: 2,
      });
      toast(
        next
          ? "Local worker will launch automatically on startup."
          : "Auto-start worker disabled.",
      );
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleStartLocalWorker() {
    if (!tauriInvoke) return;
    workerBusy = true;
    try {
      const status = await tauriInvoke<LocalWorkerStatus>(
        "start_local_worker",
        {
          serverUrl: defaultServerUrl,
          maxWorkers: 2,
        },
      );
      localWorkerRunning = status.running;
      localWorkerPid = status.pid;
      toast("Started local worker.");
      if (autoStartWorker) {
        await tauriInvoke("set_desktop_prefs", {
          autoStartWorker: true,
          maxWorkers: 2,
        });
      }
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      workerBusy = false;
    }
  }

  async function handleCopyWorkerCmd() {
    try {
      await navigator.clipboard.writeText(workerCliCmd);
      toast("Copied worker command.");
    } catch {
      toastError("Could not copy to clipboard.");
    }
  }

  async function handleStartDemo() {
    demoBusy = true;
    try {
      // If desktop & worker isn't running yet, start it automatically for the demo.
      if (tauriInvoke && !localWorkerRunning) {
        const status = await tauriInvoke<LocalWorkerStatus>(
          "start_local_worker",
          {
            serverUrl: defaultServerUrl,
            maxWorkers: 2,
          },
        );
        localWorkerRunning = status.running;
        localWorkerPid = status.pid;
      }
      demoInfo = await api<DemoStartResponse>("POST", "/onboarding/demo/start");
      onCompleted();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      demoBusy = false;
    }
  }

  async function handleCleanupDemo() {
    demoCleaning = true;
    try {
      await api("POST", "/onboarding/demo/cleanup");
      demoInfo = null;
      demoDetail = null;
      toast("Cleaned up demo workflow and project.");
      onCompleted();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      demoCleaning = false;
    }
  }

  function stepRunFor(key: string): Run | undefined {
    return demoDetail?.steps_runs?.find((r) => r.step_key === key);
  }

  function handleDismiss() {
    try {
      localStorage.setItem("monkeys.onboarding.dismissed", "1");
    } catch {
      // ignore
    }
    onClose();
  }
</script>

{#if open}
  <div class="onboarding-backdrop" role="presentation">
    {#if spotlightRect}
      <div
        class="spotlight-ring"
        style:top={`${spotlightRect.top}px`}
        style:left={`${spotlightRect.left}px`}
        style:width={`${spotlightRect.width}px`}
        style:height={`${spotlightRect.height}px`}
        aria-hidden="true"
      >
        <div class="spotlight-callout">{currentStep.callout}</div>
      </div>
    {/if}

    <div
      class="onboarding-modal"
      role="dialog"
      aria-modal="true"
      aria-labelledby="onboarding-title"
    >
      <header class="wizard-header">
        <div>
          <span class="wizard-kicker">Welcome to Infinite Monkeys</span>
          <h2 id="onboarding-title">{currentStep.title}</h2>
        </div>
        <button
          type="button"
          class="ghost-btn"
          onclick={handleDismiss}
          aria-label="Close onboarding"
        >
          Skip
        </button>
      </header>

      <nav class="stepper" aria-label="Onboarding steps">
        {#each STEPS as s, idx (s.id)}
          <button
            type="button"
            class="step-pill"
            class:active={idx === stepIndex}
            class:done={idx < stepIndex}
            onclick={() => (stepIndex = idx)}
          >
            <span class="step-num">{idx + 1}</span>
            <span>{s.title}</span>
          </button>
        {/each}
      </nav>

      <div class="wizard-body">
        {#if loading}
          <p class="muted">Scanning your environment...</p>
        {:else if stepIndex === 0}
          <p class="lead">
            Infinite Monkeys orchestrates your local coding agent CLIs. Here is
            what we detected on your machine:
          </p>
          <div class="card-list">
            {#each agents as agent (agent.id)}
              <div class="item-card" class:ok={agent.available}>
                <div class="item-top">
                  <strong>{agent.label}</strong>
                  <span
                    class="badge"
                    class:badge-ok={agent.available}
                    class:badge-miss={!agent.available}
                  >
                    {agent.available ? "Installed" : "Not found"}
                  </span>
                </div>
                {#if agent.available}
                  <div class="meta">
                    <code>{agent.path ?? agent.bin}</code>
                    {#if agent.version}
                      <span>· {agent.version}</span>
                    {/if}
                  </div>
                {:else}
                  <div class="meta">
                    Install hint: <code>{agent.install_hint}</code>
                  </div>
                {/if}
              </div>
            {/each}
          </div>
          <p class="hint">
            No real agents installed yet? No problem — Step 4 includes a
            deterministic fake agent so you can try the full pipeline right now.
          </p>
        {:else if stepIndex === 1}
          <div class="explainer-box">
            <strong>What are Presets (Agent Profiles)?</strong>
            <p>
              <strong>Agent Types</strong> define how to invoke a CLI binary
              (flags &amp; syntax). <strong>Presets</strong> bind an agent type
              to a role (like <em>Build</em> or <em>Code Review</em>) with
              permission and effort settings so workflows can reference them by
              name.
            </p>
          </div>

          <div class="style-prompt">
            <span class="style-label">How do you want to run your agents?</span>
            <div class="style-chips">
              <button
                type="button"
                class="step-pill"
                class:active={presetStyle === "balanced"}
                onclick={() => applyPresetStyle("balanced")}
              >
                Balanced Team (Builder + Reviewer)
              </button>
              <button
                type="button"
                class="step-pill"
                class:active={presetStyle === "builders"}
                onclick={() => applyPresetStyle("builders")}
              >
                All Detected Builders
              </button>
              <button
                type="button"
                class="step-pill"
                class:active={presetStyle === "reviewers"}
                onclick={() => applyPresetStyle("reviewers")}
              >
                Review-Only (Read-Only)
              </button>
            </div>
          </div>

          <div class="card-list">
            {#each sortedPresets as preset (preset.key)}
              <label
                class="item-card selectable"
                class:ok={preset.already_installed}
              >
                <div class="item-top">
                  <div class="checkbox-row">
                    <input
                      type="checkbox"
                      disabled={preset.already_installed}
                      checked={preset.already_installed ||
                        !!selectedPresets[preset.key]}
                      onchange={(e) => {
                        selectedPresets = {
                          ...selectedPresets,
                          [preset.key]: (e.currentTarget as HTMLInputElement)
                            .checked,
                        };
                      }}
                    />
                    <strong>{preset.label}</strong>
                    <span class="role-tag">{preset.role_summary}</span>
                  </div>
                  {#if preset.already_installed}
                    <span class="badge badge-ok">Installed</span>
                  {:else if availableAgentIds.has(preset.agent)}
                    <span class="badge badge-ok">CLI ready · {preset.permission_mode}</span>
                  {:else}
                    <span class="badge">{preset.permission_mode}</span>
                  {/if}
                </div>
                <p class="preset-desc">{preset.description}</p>
              </label>
            {/each}
          </div>

          {#if installedSummary}
            <p class="success-note">{installedSummary}</p>
          {/if}

          <div class="inline-actions">
            <button
              type="button"
              class="primary-btn"
              disabled={installingPresets}
              onclick={handleInstallPresets}
            >
              {installingPresets
                ? "Installing..."
                : "Install Selected Presets"}
            </button>
          </div>
        {:else if stepIndex === 2}
          <p class="lead">
            The server stores plans and queues runs; a <strong>Worker</strong>
            claims queued runs and executes agents in your real shell.
          </p>

          {#if isDesktop}
            <div class="item-card" class:ok={localWorkerRunning}>
              <div class="item-top">
                <strong>Built-in Local Worker</strong>
                <span
                  class="badge"
                  class:badge-ok={localWorkerRunning}
                  class:badge-miss={!localWorkerRunning}
                >
                  {localWorkerRunning
                    ? `Running (PID ${localWorkerPid})`
                    : "Stopped"}
                </span>
              </div>
              <p class="preset-desc">
                Runs <code>monkeys worker</code> alongside the desktop app so
                queued runs start immediately.
              </p>

              <label class="toggle-row">
                <input
                  type="checkbox"
                  checked={autoStartWorker}
                  onchange={(e) =>
                    handleToggleAutoStart(
                      (e.currentTarget as HTMLInputElement).checked,
                    )}
                />
                <span>Launch local worker automatically on app startup</span>
              </label>

              {#if !localWorkerRunning}
                <div class="inline-actions">
                  <button
                    type="button"
                    class="primary-btn"
                    disabled={workerBusy}
                    onclick={handleStartLocalWorker}
                  >
                    {workerBusy ? "Starting..." : "Start Local Worker Now"}
                  </button>
                </div>
              {/if}
            </div>
          {:else}
            <div class="item-card" class:ok={onlineWorkers.length > 0}>
              <div class="item-top">
                <strong>Connect a Worker</strong>
                <span
                  class="badge"
                  class:badge-ok={onlineWorkers.length > 0}
                  class:badge-miss={onlineWorkers.length === 0}
                >
                  {onlineWorkers.length > 0
                    ? `${onlineWorkers.length} online`
                    : "Waiting for worker..."}
                </span>
              </div>
              <p class="preset-desc">
                Run this command in your terminal to connect a local worker:
              </p>
              <div class="code-row">
                <code>{workerCliCmd}</code>
                <button
                  type="button"
                  class="ghost-btn"
                  onclick={handleCopyWorkerCmd}
                >
                  Copy
                </button>
              </div>
            </div>
          {/if}
        {:else if stepIndex === 3}
          <p class="lead">
            Watch a real 3-step workflow (<strong>Draft Plan</strong> →
            <strong>Implement Changes</strong> → <strong>Code Review</strong>)
            execute end-to-end using our deterministic fake agent — zero API
            tokens required.
          </p>

          {#if !demoInfo}
            <div class="demo-cta">
              {#if !hasAnyWorker && !isDesktop}
                <p class="hint">
                  Tip: Start a worker in Step 3 so the demo runs are claimed
                  immediately.
                </p>
              {/if}
              <button
                type="button"
                class="primary-btn"
                disabled={demoBusy}
                onclick={handleStartDemo}
              >
                {demoBusy ? "Starting Demo..." : "Run Multi-Step Demo"}
              </button>
            </div>
          {:else}
            <div class="demo-pipeline">
              {#each [
                { key: "plan", label: "1. Draft Plan" },
                { key: "build", label: "2. Implement Changes" },
                { key: "review", label: "3. Code Review" },
              ] as stage (stage.key)}
                {@const run = stepRunFor(stage.key)}
                <div
                  class="stage-card"
                  class:stage-running={run?.status === "running"}
                  class:stage-done={run?.status === "completed"}
                >
                  <div class="item-top">
                    <strong>{stage.label}</strong>
                    <span class="badge">
                      {run ? run.status : "waiting"}
                    </span>
                  </div>
                  {#if run?.outcome}
                    <div class="meta">Outcome: <code>{run.outcome}</code></div>
                  {/if}
                </div>
              {/each}
            </div>

            <div class="inline-actions">
              <button
                type="button"
                class="primary-btn"
                onclick={() => {
                  if (demoInfo) {
                    const id = demoInfo.workflow_run_id;
                    handleDismiss();
                    onOpenWorkflowRun(id);
                  }
                }}
              >
                Open Live Run in Workflows
              </button>
              <button
                type="button"
                class="ghost-btn"
                disabled={demoCleaning}
                onclick={handleCleanupDemo}
              >
                {demoCleaning ? "Cleaning up..." : "Clean up demo data"}
              </button>
            </div>
          {/if}
        {/if}
      </div>

      <footer class="wizard-footer">
        <button
          type="button"
          class="ghost-btn"
          disabled={stepIndex === 0}
          onclick={() => (stepIndex = Math.max(0, stepIndex - 1))}
        >
          Back
        </button>
        <div class="footer-right">
          {#if stepIndex < STEPS.length - 1}
            <button
              type="button"
              class="primary-btn"
              onclick={() => (stepIndex += 1)}
            >
              Next
            </button>
          {:else}
            <button
              type="button"
              class="primary-btn"
              onclick={handleDismiss}
            >
              Finish
            </button>
          {/if}
        </div>
      </footer>
    </div>
  </div>
{/if}

<style>
  .onboarding-backdrop {
    position: fixed;
    inset: 0;
    z-index: 900;
    background: rgba(10, 12, 16, 0.58);
    backdrop-filter: blur(3px);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 24px;
  }

  .spotlight-ring {
    position: fixed;
    z-index: 905;
    border-radius: 10px;
    border: 2px solid var(--accent, #6366f1);
    box-shadow: 0 0 0 4px rgba(99, 102, 241, 0.25);
    pointer-events: none;
    transition: all 220ms ease;
  }

  .spotlight-callout {
    position: absolute;
    top: calc(100% + 8px);
    left: 50%;
    transform: translateX(-50%);
    white-space: nowrap;
    background: var(--surface-2, #1c1f26);
    color: var(--text, #f3f4f6);
    border: 1px solid var(--accent, #6366f1);
    border-radius: 6px;
    padding: 4px 10px;
    font-size: 12px;
    font-weight: 500;
    box-shadow: 0 8px 20px rgba(0, 0, 0, 0.3);
  }

  .onboarding-modal {
    position: relative;
    z-index: 910;
    width: min(680px, 100%);
    max-height: min(84vh, 760px);
    display: flex;
    flex-direction: column;
    background: var(--surface, #16181d);
    color: var(--text, #e5e7eb);
    border: 1px solid var(--border, rgba(255, 255, 255, 0.12));
    border-radius: 14px;
    box-shadow: 0 24px 64px rgba(0, 0, 0, 0.45);
    overflow: hidden;
  }

  .wizard-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    padding: 20px 24px 12px;
    border-bottom: 1px solid var(--border, rgba(255, 255, 255, 0.08));
  }

  .wizard-kicker {
    display: block;
    font-size: 12px;
    color: var(--accent, #818cf8);
    font-weight: 600;
    margin-bottom: 4px;
  }

  .wizard-header h2 {
    margin: 0;
    font-size: 20px;
  }

  .stepper {
    display: flex;
    gap: 8px;
    padding: 12px 24px;
    border-bottom: 1px solid var(--border, rgba(255, 255, 255, 0.08));
    overflow-x: auto;
  }

  .step-pill {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 6px 10px;
    border-radius: 999px;
    border: 1px solid var(--border, rgba(255, 255, 255, 0.12));
    background: transparent;
    color: var(--muted, #9ca3af);
    font-size: 12px;
    cursor: pointer;
    white-space: nowrap;
  }

  .step-pill.active {
    border-color: var(--accent, #6366f1);
    color: var(--text, #fff);
    background: rgba(99, 102, 241, 0.15);
  }

  .step-pill.done {
    color: var(--text, #d1d5db);
  }

  .step-num {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 18px;
    height: 18px;
    border-radius: 999px;
    background: rgba(255, 255, 255, 0.1);
    font-size: 11px;
    font-weight: 600;
  }

  .wizard-body {
    padding: 20px 24px;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .lead {
    margin: 0;
    font-size: 14px;
    line-height: 1.5;
  }

  .explainer-box {
    padding: 12px 14px;
    border-radius: 10px;
    background: rgba(99, 102, 241, 0.1);
    border: 1px solid rgba(99, 102, 241, 0.3);
    font-size: 13px;
    line-height: 1.5;
  }

  .explainer-box p {
    margin: 6px 0 0;
  }

  .style-prompt {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .style-label {
    font-size: 12px;
    font-weight: 600;
    color: var(--muted, #9ca3af);
  }

  .style-chips {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
  }

  .card-list,
  .demo-pipeline {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .item-card,
  .stage-card {
    padding: 12px 14px;
    border-radius: 10px;
    border: 1px solid var(--border, rgba(255, 255, 255, 0.1));
    background: var(--surface-2, rgba(255, 255, 255, 0.03));
  }

  .item-card.selectable {
    cursor: pointer;
  }

  .item-card.ok,
  .stage-card.stage-done {
    border-color: rgba(34, 197, 94, 0.45);
  }

  .stage-card.stage-running {
    border-color: var(--accent, #6366f1);
  }

  .item-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }

  .checkbox-row,
  .toggle-row {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 13px;
  }

  .toggle-row {
    margin-top: 10px;
    cursor: pointer;
  }

  .role-tag {
    font-size: 11px;
    color: var(--muted, #9ca3af);
  }

  .preset-desc {
    margin: 6px 0 0;
    font-size: 13px;
    color: var(--muted, #9ca3af);
    line-height: 1.45;
  }

  .meta {
    margin-top: 6px;
    font-size: 12px;
    color: var(--muted, #9ca3af);
    word-break: break-all;
  }

  .badge {
    font-size: 11px;
    padding: 2px 8px;
    border-radius: 999px;
    background: rgba(255, 255, 255, 0.08);
    color: var(--text, #e5e7eb);
  }

  .badge-ok {
    background: rgba(34, 197, 94, 0.18);
    color: #4ade80;
  }

  .badge-miss {
    background: rgba(245, 158, 11, 0.15);
    color: #fbbf24;
  }

  .code-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    margin-top: 10px;
    padding: 8px 10px;
    border-radius: 8px;
    background: rgba(0, 0, 0, 0.25);
    font-size: 12px;
  }

  .inline-actions,
  .demo-cta {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
    margin-top: 6px;
  }

  .hint,
  .muted {
    margin: 0;
    font-size: 12px;
    color: var(--muted, #9ca3af);
  }

  .success-note {
    margin: 0;
    font-size: 13px;
    color: #4ade80;
  }

  .wizard-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 14px 24px;
    border-top: 1px solid var(--border, rgba(255, 255, 255, 0.08));
  }

  .primary-btn {
    padding: 8px 14px;
    border-radius: 8px;
    border: none;
    background: var(--accent, #6366f1);
    color: var(--accent-fg, #ffffff);
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
  }

  .primary-btn:hover:not(:disabled) {
    opacity: 0.9;
  }

  .primary-btn:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  .ghost-btn {
    padding: 7px 12px;
    border-radius: 8px;
    border: 1px solid var(--border, rgba(255, 255, 255, 0.14));
    background: transparent;
    color: var(--text, #e5e7eb);
    font-size: 13px;
    cursor: pointer;
  }

  .ghost-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
</style>
