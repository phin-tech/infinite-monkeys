<script lang="ts">
  import { api, formatTime, getLocalServerUrl, getServerUrl } from "../lib/api";
  import { toast, toastError } from "../lib/toasts.svelte";
  import type { Run, Worker } from "../lib/types";

  interface LocalWorkerStatus {
    running: boolean;
    pid: number | null;
    max_workers: number | null;
    lines: string[];
  }

  interface TauriInternals {
    invoke: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
  }

  interface TauriEvent {
    listen: <T>(
      event: string,
      handler: (payload: { payload: T }) => void,
    ) => Promise<() => void>;
  }

  function getTauri(): { invoke: TauriInternals["invoke"]; listen: TauriEvent["listen"] | null } | null {
    if (typeof window === "undefined") return null;
    const win = window as unknown as {
      __TAURI_INTERNALS__?: TauriInternals;
      __TAURI__?: { event?: TauriEvent };
    };
    if (!win.__TAURI_INTERNALS__?.invoke) return null;
    return {
      invoke: win.__TAURI_INTERNALS__.invoke.bind(win.__TAURI_INTERNALS__),
      listen: win.__TAURI__?.event?.listen?.bind(win.__TAURI__.event) ?? null,
    };
  }

  const tauri = getTauri();
  const isDesktop = tauri !== null;

  let running = $state(false);
  let pid = $state<number | null>(null);
  let maxWorkers = $state(2);
  let lines = $state<string[]>([]);
  let busy = $state(false);
  let logEl = $state<HTMLElement | null>(null);

  let workers = $state<Worker[]>([]);
  let activeRuns = $state<Run[]>([]);
  let queuedRuns = $state<Run[]>([]);
  let cancelingRunId = $state<string | null>(null);
  let nowSec = $state(Math.floor(Date.now() / 1000));

  function formatElapsed(startedAt: number | null): string {
    if (!startedAt) return "";
    const secs = Math.max(0, nowSec - startedAt);
    if (secs < 60) return `${secs}s`;
    const mins = Math.floor(secs / 60);
    const rem = secs % 60;
    return `${mins}m ${rem}s`;
  }

  function lastLineForRun(runId: string): string | null {
    const prefix1 = `[${runId}]`;
    const prefix2 = `[${runId}:err]`;
    for (let i = lines.length - 1; i >= 0; i--) {
      const l = lines[i];
      if (l.startsWith(prefix1) || l.startsWith(prefix2)) {
        return l.slice(l.indexOf("]") + 1).trim();
      }
    }
    return null;
  }

  function looksLikeIssue(text: string | null): boolean {
    if (!text) return false;
    if (/\b0\s+errors?\b|\bno\s+errors?\b/i.test(text)) return false;
    return /\b(warning|error|failed|not found|denied|timeout|timed out|stalled)\b/i.test(text);
  }

  function isLikelyStalled(run: Run): boolean {
    if (!isDesktop || !running || !run.started_at || lines.length >= 500) return false;
    const secs = nowSec - run.started_at;
    return secs > 60 && !lastLineForRun(run.id);
  }

  async function handleCancelRun(runId: string) {
    if (!window.confirm(`Cancel run ${runId}?`)) return;
    cancelingRunId = runId;
    try {
      await api("POST", `/runs/${encodeURIComponent(runId)}/cancel`);
      toast(`Canceled ${runId}.`);
      await refreshRemote();
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      cancelingRunId = null;
    }
  }

  let defaultServerUrl = $derived.by(() => {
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

  let cliCommand = $derived(
    `monkeys worker --url ${defaultServerUrl} --max-workers ${maxWorkers}`,
  );

  function scrollToBottom(force = false) {
    if (!logEl) return;
    const dist = logEl.scrollHeight - logEl.scrollTop - logEl.clientHeight;
    if (force || dist < 80) {
      logEl.scrollTop = logEl.scrollHeight;
    }
  }

  async function refreshRemote() {
    try {
      const [w, runningRes, queuedRes] = await Promise.all([
        api<Worker[]>("GET", "/workers"),
        api<Run[]>("GET", "/runs?status=running&limit=30"),
        api<Run[]>("GET", "/runs?status=queued&limit=30"),
      ]);
      workers = Array.isArray(w) ? w : [];
      activeRuns = Array.isArray(runningRes) ? runningRes : [];
      queuedRuns = Array.isArray(queuedRes) ? queuedRes : [];
    } catch {
      // Transient refresh errors are harmless while polling.
    }
  }

  async function refreshLocalStatus() {
    if (!tauri) return;
    try {
      const status = await tauri.invoke<LocalWorkerStatus>("local_worker_status");
      running = status.running;
      pid = status.pid;
      lines = status.lines;
      queueMicrotask(scrollToBottom);
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    }
  }

  async function handleStart() {
    if (!tauri) return;
    busy = true;
    try {
      const status = await tauri.invoke<LocalWorkerStatus>("start_local_worker", {
        serverUrl: defaultServerUrl,
        maxWorkers,
      });
      running = status.running;
      pid = status.pid;
      lines = status.lines;
      toast("Started local worker.");
      queueMicrotask(scrollToBottom);
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      busy = false;
    }
  }

  async function handleStop() {
    if (!tauri) return;
    busy = true;
    try {
      const status = await tauri.invoke<LocalWorkerStatus>("stop_local_worker");
      running = status.running;
      pid = status.pid;
      lines = status.lines;
      toast("Stopped local worker.");
    } catch (err) {
      toastError(err instanceof Error ? err.message : String(err));
    } finally {
      busy = false;
    }
  }

  async function handleClear() {
    lines = [];
    if (tauri) {
      try {
        await tauri.invoke("clear_local_worker_logs");
      } catch {
        // Ignore clear errors.
      }
    }
  }

  async function handleCopy() {
    try {
      await navigator.clipboard.writeText(cliCommand);
      toast("Copied worker command.");
    } catch {
      toastError("Could not copy command.");
    }
  }

  $effect(() => {
    void refreshRemote();
    void refreshLocalStatus();
    const tickTimer = setInterval(() => {
      nowSec = Math.floor(Date.now() / 1000);
    }, 1000);
    const timer = setInterval(() => {
      void refreshRemote();
      if (isDesktop && !tauri?.listen) {
        void refreshLocalStatus();
      }
    }, 2000);

    let unlistenLog: (() => void) | null = null;
    let unlistenStatus: (() => void) | null = null;
    if (tauri?.listen) {
      void tauri.listen<string>("worker-log", (e) => {
        lines = [...lines.slice(-499), e.payload];
        queueMicrotask(() => scrollToBottom(false));
      }).then((fn) => {
        unlistenLog = fn;
      });
      void tauri.listen<LocalWorkerStatus>("worker-status", (e) => {
        running = e.payload.running;
        pid = e.payload.pid;
      }).then((fn) => {
        unlistenStatus = fn;
      });
    }

    return () => {
      clearInterval(tickTimer);
      clearInterval(timer);
      unlistenLog?.();
      unlistenStatus?.();
    };
  });
</script>

<div class="view worker-view">
  <div class="panel worker-header between">
    <div>
      <div class="row" style="gap: 8px; align-items: center;">
        <h2 style="margin: 0; font-size: 16px;">Local Worker</h2>
        {#if isDesktop}
          <span class={["pill", { ok: running }]}>
            {running ? `running · pid ${pid}` : "stopped"}
          </span>
        {:else}
          <span class="pill info">browser mode</span>
        {/if}
      </div>
      <p class="meta" style="margin: 4px 0 0;">
        {#if isDesktop}
          Spawns <span class="mono">monkeys worker</span> in the desktop app shell and streams stdout/stderr live.
        {:else}
          Browser tabs cannot spawn local processes — run <span class="mono">monkeys worker</span> in a terminal or open the Mac app to stream it here.
        {/if}
      </p>
    </div>

    <div class="row" style="gap: 8px; align-items: center;">
      <label class="row meta" style="gap: 6px; font-size: 12px;">
        <span>Max workers</span>
        <input
          type="number"
          min="1"
          max="16"
          bind:value={maxWorkers}
          disabled={running || busy}
          style="width: 60px;"
        />
      </label>
      {#if isDesktop}
        {#if running}
          <button type="button" class="danger small" disabled={busy} onclick={() => void handleStop()}>
            Stop Worker
          </button>
        {:else}
          <button type="button" class="ok small" disabled={busy} onclick={() => void handleStart()}>
            Start Worker
          </button>
        {/if}
        <button type="button" class="small ghost" onclick={() => void handleClear()}>
          Clear
        </button>
      {:else}
        <button type="button" class="primary small" onclick={() => void handleCopy()}>
          Copy Command
        </button>
      {/if}
    </div>
  </div>

  {#if !isDesktop}
    <div class="panel cmd-bar mono">{cliCommand}</div>
  {/if}

  {#if activeRuns.length > 0 || queuedRuns.length > 0}
    <div class="panel active-runs-panel">
      <div class="between" style="margin-bottom: 6px;">
        <span class="meta mono" style="font-size: 11px;">
          active &amp; queued runs ({activeRuns.length} running · {queuedRuns.length} queued)
        </span>
      </div>
      <div class="active-runs-list">
        {#each [...activeRuns, ...queuedRuns] as run (run.id)}
          {@const lastLine = run.status === "running" ? lastLineForRun(run.id) : null}
          {@const hasIssue = looksLikeIssue(lastLine)}
          {@const stalled = run.status === "running" && isLikelyStalled(run)}
          <div class="active-run-row" class:warn-row={hasIssue || stalled}>
            <div class="active-run-meta">
              <div class="row" style="gap: 8px; align-items: center; flex-wrap: wrap;">
                <span class="pill {run.status}">{run.status}</span>
                <strong class="mono" style="font-size: 12px;">{run.id}</strong>
                <span class="pill mono">{run.agent_name}</span>
                {#if run.project_id}
                  <span class="meta mono" style="font-size: 11px;">{run.project_id}</span>
                {/if}
                {#if run.started_at}
                  <span class="meta mono" style="font-size: 11px;">{formatElapsed(run.started_at)}</span>
                {:else}
                  <span class="meta mono" style="font-size: 11px;">queued {formatTime(run.created_at)}</span>
                {/if}
                {#if stalled}
                  <span class="pill warn" style="font-size: 10px;">no output yet</span>
                {/if}
              </div>
              {#if lastLine}
                <div class="active-run-line mono" class:issue={hasIssue}>
                  {lastLine}
                </div>
              {/if}
            </div>
            <button
              type="button"
              class="danger small"
              disabled={cancelingRunId === run.id}
              onclick={() => void handleCancelRun(run.id)}
            >
              {cancelingRunId === run.id ? "Canceling…" : "Cancel"}
            </button>
          </div>
        {/each}
      </div>
    </div>
  {/if}

  <div class={["panel", "terminal-panel", { "terminal-compact": !isDesktop }]}>
    <div class="between terminal-head">
      <span class="meta mono" style="font-size: 11px;">
        {#if isDesktop}
          terminal stream ({lines.length} lines)
        {:else}
          worker logs
        {/if}
      </span>
      <span class="meta mono" style="font-size: 11px;">
        {workers.filter((w) => w.online).length}/{workers.length} worker(s) online
      </span>
    </div>
    <pre class="terminal-body mono" bind:this={logEl}>{#if isDesktop}{#if lines.length === 0}Press "Start Worker" to launch `monkeys worker` and stream logs here.{:else}{lines.join("\n")}{/if}{:else if activeRuns.length === 0 && queuedRuns.length === 0}All quiet — no running or queued runs.
Run `{cliCommand}` in a terminal to connect a worker.{:else}Live run status is shown above. Open the Mac app to stream stdout/stderr logs here.{/if}</pre>
  </div>
</div>

<style>
  .worker-view {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 16px;
    height: calc(100vh - 56px);
    box-sizing: border-box;
  }

  .worker-header {
    padding: 14px 16px;
    flex-wrap: wrap;
    gap: 12px;
  }

  .active-runs-panel {
    padding: 10px 14px;
  }
  .active-runs-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .active-run-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 8px 10px;
    border-radius: 7px;
    background: var(--surface-muted, #f1efe9);
    border: 1px solid var(--border, rgba(23, 23, 26, 0.09));
  }
  .active-run-row.warn-row {
    border-color: var(--warn-border, rgba(180, 83, 9, 0.35));
    background: var(--warn-bg, #fef7ea);
  }
  .active-run-meta {
    min-width: 0;
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .active-run-line {
    font-size: 11px;
    color: var(--text-secondary, #484951);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .active-run-line.issue {
    color: var(--danger-text, #b8221e);
    font-weight: 500;
  }

  .cmd-bar {
    padding: 10px 14px;
    font-size: 12.5px;
    overflow-x: auto;
    white-space: nowrap;
  }

  .terminal-panel {
    flex: 1;
    min-height: 240px;
    display: flex;
    flex-direction: column;
    overflow: hidden;
    padding: 0;
  }

  .terminal-panel.terminal-compact {
    flex: 0 0 auto;
    min-height: 0;
  }

  .terminal-head {
    padding: 8px 12px;
    border-bottom: 1px solid var(--border, rgba(127, 127, 127, 0.2));
  }

  .terminal-body {
    flex: 1;
    margin: 0;
    padding: 12px 14px;
    background: #0d1117;
    color: #e6edf3;
    font-size: 12px;
    line-height: 1.5;
    overflow: auto;
    white-space: pre-wrap;
    word-break: break-word;
  }
</style>
