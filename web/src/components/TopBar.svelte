<script lang="ts">
  import type { Identity } from "../lib/types";
  import type { TabId } from "../lib/router";
  import {
    getServerUrl,
    getToken,
    isTauri,
    setServerUrl,
    setToken,
  } from "../lib/api";

  type Theme = "light" | "dark";

  let {
    activeTab,
    onTab,
    me,
    onConnectToken,
    onLogout,
  }: {
    activeTab: TabId;
    onTab: (t: TabId) => void;
    me: Identity | null;
    onConnectToken: (token: string) => Promise<string | null>;
    onLogout: () => Promise<void>;
  } = $props();

  const THEME_KEY = "imk-theme";

  function initialTheme(): Theme {
    try {
      const saved = localStorage.getItem(THEME_KEY);
      if (saved === "light" || saved === "dark") return saved;
    } catch {
      // Ignore storage errors.
    }
    if (
      typeof window !== "undefined" &&
      window.matchMedia?.("(prefers-color-scheme: dark)").matches
    ) {
      return "dark";
    }
    return "light";
  }

  let theme = $state<Theme>(initialTheme());
  let tokenDetails = $state<HTMLDetailsElement | null>(null);
  let serverUrlInput = $state(getServerUrl());
  let tokenInput = $state(getToken());
  let tokenError = $state("");
  let connecting = $state(false);
  let loggingOut = $state(false);
  const inTauri = isTauri();

  $effect(() => {
    document.documentElement.dataset.theme = theme;
    try {
      localStorage.setItem(THEME_KEY, theme);
    } catch {
      // Ignore storage errors.
    }
  });

  function toggleTheme() {
    theme = theme === "dark" ? "light" : "dark";
  }

  function handleTokenToggle() {
    if (tokenDetails?.open) {
      serverUrlInput = getServerUrl();
      tokenInput = getToken();
      tokenError = "";
    }
  }

  async function submitToken(event: SubmitEvent) {
    event.preventDefault();
    tokenError = "";
    connecting = true;
    const prevUrl = getServerUrl();
    try {
      if (inTauri) {
        setServerUrl(serverUrlInput);
        serverUrlInput = getServerUrl();
      }
      const err = await onConnectToken(tokenInput.trim());
      if (err) {
        if (inTauri) {
          setServerUrl(prevUrl);
        }
        tokenError = err;
      } else if (tokenDetails) {
        tokenDetails.open = false;
      }
    } catch (e) {
      if (inTauri) {
        setServerUrl(prevUrl);
      }
      tokenError = e instanceof Error ? e.message : String(e);
    } finally {
      connecting = false;
    }
  }

  async function clearToken() {
    tokenError = "";
    tokenInput = "";
    setToken("");
    connecting = true;
    try {
      await onConnectToken("");
    } finally {
      connecting = false;
    }
  }

  async function handleLogout() {
    loggingOut = true;
    try {
      await onLogout();
    } finally {
      loggingOut = false;
    }
  }
</script>

<header>
  <div class="brand">
    <span class="brand-mark" aria-hidden="true">
      <svg viewBox="0 0 24 24" width="16" height="16" fill="none">
        <rect x="4" y="6" width="16" height="3" rx="1.2" fill="currentColor" />
        <rect x="4" y="11" width="10" height="3" rx="1.2" fill="currentColor" opacity="0.9" />
        <rect x="4" y="16" width="13" height="3" rx="1.2" fill="currentColor" opacity="0.72" />
        <circle cx="18" cy="12.5" r="2.2" fill="currentColor" />
      </svg>
    </span>
    <div class="brand-copy">
      <h1>Infinite Monkeys</h1>
      <span class="brand-sub">Control Room</span>
    </div>
  </div>

  <nav class="tabs" aria-label="Workspace views">
    <button
      type="button"
      class="tab"
      class:active={activeTab === "plans"}
      aria-current={activeTab === "plans" ? "page" : undefined}
      onclick={() => onTab("plans")}
    >
      Plans
    </button>
    <button
      type="button"
      class="tab"
      class:active={activeTab === "schedules"}
      aria-current={activeTab === "schedules" ? "page" : undefined}
      onclick={() => onTab("schedules")}
    >
      Triggers
    </button>
    <button
      type="button"
      class="tab"
      class:active={activeTab === "workflows"}
      aria-current={activeTab === "workflows" ? "page" : undefined}
      onclick={() => onTab("workflows")}
    >
      Workflows
    </button>
    <button
      type="button"
      class="tab"
      class:active={activeTab === "worker"}
      aria-current={activeTab === "worker" ? "page" : undefined}
      onclick={() => onTab("worker")}
    >
      Worker
    </button>
    <button
      type="button"
      class="tab"
      class:active={activeTab === "settings"}
      aria-current={activeTab === "settings" ? "page" : undefined}
      onclick={() => onTab("settings")}
    >
      Settings
    </button>
  </nav>

  <div class="header-right">
    <button
      type="button"
      class="theme-toggle"
      aria-label={theme === "dark" ? "Switch to light theme" : "Switch to dark theme"}
      title={theme === "dark" ? "Switch to light theme" : "Switch to dark theme"}
      onclick={toggleTheme}
    >
      {#if theme === "dark"}
        <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <circle cx="12" cy="12" r="4" />
          <path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41" />
        </svg>
      {:else}
        <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z" />
        </svg>
      {/if}
    </button>

    <span id="who" class="meta">
      {#if me}
        {#if me.agent === "local" && me.via === "local"}
          local
        {:else}
          {me.agent} <span class="mono">({me.via})</span>
        {/if}
      {:else}
        Signed out
      {/if}
    </span>

    {#if me && !(me.agent === "local" && me.via === "local")}
      <button
        type="button"
        class="small"
        disabled={loggingOut}
        onclick={handleLogout}
      >
        Sign out
      </button>
    {:else if !me && !inTauri}
      <a class="button primary small" href="/login">Sign in</a>
    {/if}

    <details id="tokenbox" bind:this={tokenDetails} ontoggle={handleTokenToggle}>
      <summary>Token</summary>
      <div class="token-popover">
        <form class="stack" onsubmit={submitToken}>
          {#if inTauri}
            <label class="field">
              Server URL
              <input
                type="url"
                autocomplete="off"
                placeholder="http://127.0.0.1:8088"
                bind:value={serverUrlInput}
                style="width: 240px;"
              />
            </label>
          {/if}
          <label class="field">
            Agent token
            <input
              type="password"
              autocomplete="off"
              placeholder="imk_..."
              bind:value={tokenInput}
              style="width: 240px;"
            />
          </label>
          {#if tokenError}
            <div class="error" style="margin: 0; white-space: normal; max-width: 240px;">
              {tokenError}
            </div>
          {/if}
          <div class="row">
            <button type="submit" class="primary small" disabled={connecting}>
              {connecting ? "Connecting…" : "Connect"}
            </button>
            {#if tokenInput || me?.via === "token"}
              <button type="button" class="ghost small" disabled={connecting} onclick={clearToken}>
                Clear
              </button>
            {/if}
          </div>
        </form>
      </div>
    </details>
  </div>
</header>
