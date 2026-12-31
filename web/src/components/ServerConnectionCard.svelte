<script lang="ts">
  import {
    api,
    getLocalServerUrl,
    getServerUrl,
    getToken,
    isTauri,
    setServerUrl,
    setToken,
  } from "../lib/api";
  import type { Identity } from "../lib/types";
  import { toast, toastError } from "../lib/toasts.svelte";

  interface TauriInternals {
    invoke: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
  }

  let {
    onConnected,
  }: {
    onConnected?: () => void | Promise<void>;
  } = $props();

  const desktop = isTauri();
  const initialUrl = getServerUrl();
  const localUrl = getLocalServerUrl();
  const isInitialRemote =
    !desktop ||
    (initialUrl !== "" &&
      initialUrl !== localUrl &&
      initialUrl !== "http://127.0.0.1:8088" &&
      initialUrl !== "http://localhost:8088");

  let mode = $state<"local" | "remote">(isInitialRemote ? "remote" : "local");
  let remoteUrl = $state(isInitialRemote ? initialUrl : "");
  let tokenInput = $state(getToken());
  let busy = $state(false);
  let error = $state("");

  function normalizeHttpUrl(raw: string): string | null {
    const trimmed = raw.trim().replace(/\/+$/, "");
    if (!trimmed) return null;
    try {
      const parsed = new URL(trimmed);
      if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return null;
      return trimmed;
    } catch {
      return null;
    }
  }

  function getInvoke(): TauriInternals["invoke"] | null {
    if (typeof window === "undefined") return null;
    const win = window as unknown as { __TAURI_INTERNALS__?: TauriInternals };
    return win.__TAURI_INTERNALS__?.invoke?.bind(win.__TAURI_INTERNALS__) ?? null;
  }

  async function useLocal() {
    error = "";
    busy = true;
    const prevUrl = getServerUrl();
    const prevToken = getToken();
    try {
      setServerUrl("");
      setToken("");
      await api<Identity>("GET", "/me");
      mode = "local";
      await onConnected?.();
      toast(`Connected to local embedded server (${getLocalServerUrl()}).`);
    } catch (err) {
      setServerUrl(prevUrl);
      setToken(prevToken);
      error = err instanceof Error ? err.message : String(err);
      toastError(error);
    } finally {
      busy = false;
    }
  }

  async function connectWithToken() {
    error = "";
    const url = normalizeHttpUrl(remoteUrl);
    if (!url) {
      error = "Enter a valid server URL (e.g. https://monkeys.phin.tech).";
      return;
    }
    busy = true;
    const prevUrl = getServerUrl();
    const prevToken = getToken();
    try {
      setServerUrl(url);
      setToken(tokenInput.trim());
      const identity = await api<Identity>("GET", "/me");
      await onConnected?.();
      toast(`Connected to ${url} as ${identity.agent}.`);
    } catch (err) {
      setServerUrl(prevUrl);
      setToken(prevToken);
      error = err instanceof Error ? err.message : String(err);
      toastError(error);
    } finally {
      busy = false;
    }
  }

  async function signInOAuth() {
    error = "";
    const url = normalizeHttpUrl(remoteUrl);
    if (!url) {
      error = "Enter your remote server URL first (e.g. https://monkeys.phin.tech).";
      return;
    }
    const invoke = getInvoke();
    if (!invoke) {
      window.location.href = `${url}/login`;
      return;
    }
    busy = true;
    try {
      const res = await invoke<{ token: string; user: string | null }>("desktop_oauth_login", {
        serverUrl: url,
      });
      setServerUrl(url);
      setToken(res.token);
      tokenInput = res.token;
      await onConnected?.();
      toast(res.user ? `Signed in as ${res.user}.` : "Signed in.");
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
      toastError(error);
    } finally {
      busy = false;
    }
  }
</script>

<div class="conn-card panel stack">
  <div class="between">
    <h3 class="conn-title">Server Connection</h3>
    {#if desktop}
      <div class="conn-seg" role="tablist" aria-label="Server mode">
        <button
          type="button"
          class="conn-seg-btn"
          role="tab"
          aria-selected={mode === "local"}
          class:active={mode === "local"}
          onclick={() => (mode = "local")}
        >
          Local
        </button>
        <button
          type="button"
          class="conn-seg-btn"
          role="tab"
          aria-selected={mode === "remote"}
          class:active={mode === "remote"}
          onclick={() => (mode = "remote")}
        >
          Remote
        </button>
      </div>
    {/if}
  </div>

  {#if error}
    <div class="error" role="alert" style="margin: 0; font-size: 12px;">{error}</div>
  {/if}

  {#if mode === "local"}
    <p class="meta" style="margin: 0; font-size: 12.5px;">
      Use the embedded server at <span class="mono">{getLocalServerUrl()}</span> with no sign-in required.
    </p>
    <div class="row">
      <button type="button" class="primary small" disabled={busy} onclick={() => void useLocal()}>
        {busy ? "Connecting…" : "Use local server"}
      </button>
    </div>
  {:else}
    <label class="conn-field">
      <span class="conn-label">Server URL</span>
      <input
        type="url"
        placeholder="https://monkeys.phin.tech"
        bind:value={remoteUrl}
        disabled={busy}
      />
    </label>

    <div class="conn-actions">
      <button type="button" class="primary small" disabled={busy} onclick={() => void signInOAuth()}>
        {busy ? "Waiting for browser…" : desktop ? "Sign in with OAuth" : "Sign in"}
      </button>
      <span class="meta" style="font-size: 11.5px;">or use a token below</span>
    </div>

    <label class="conn-field">
      <span class="conn-label">Bearer token (optional)</span>
      <div class="row" style="gap: 8px;">
        <input
          type="password"
          placeholder="imk_..."
          bind:value={tokenInput}
          disabled={busy}
          style="flex: 1;"
        />
        <button type="button" class="small" disabled={busy} onclick={() => void connectWithToken()}>
          Connect
        </button>
      </div>
    </label>
  {/if}
</div>

<style>
  .conn-card {
    gap: 10px;
    text-align: left;
  }
  .conn-title {
    font-size: 14px;
    margin: 0;
  }
  .conn-seg {
    display: inline-flex;
    gap: 2px;
    padding: 2px;
    border-radius: 7px;
    background: var(--surface-muted, #f1efe9);
  }
  .conn-seg-btn {
    border: 0;
    box-shadow: none;
    background: transparent;
    padding: 3px 10px;
    border-radius: 5px;
    font-size: 12px;
    font-weight: 500;
    color: var(--text-muted, #565862);
    cursor: pointer;
  }
  .conn-seg-btn.active {
    background: var(--surface, #fff);
    color: var(--text, #17171a);
    font-weight: 600;
    box-shadow: 0 1px 2px rgba(17, 19, 24, 0.06);
  }
  .conn-field {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .conn-label {
    font-size: 11.5px;
    color: var(--text-secondary, #484951);
  }
  .conn-actions {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
  }
</style>
