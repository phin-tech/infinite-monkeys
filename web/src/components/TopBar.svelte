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
    activeRunCount = 0,
    me,
    onConnectToken,
    onLogout,
  }: {
    activeTab: TabId;
    onTab: (t: TabId) => void;
    activeRunCount?: number;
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

  const TABS: { id: TabId; label: string }[] = [
    { id: "plans", label: "Plans" },
    { id: "schedules", label: "Triggers" },
    { id: "workflows", label: "Workflows" },
    { id: "runs", label: "Runs" },
    { id: "worker", label: "Worker" },
    { id: "settings", label: "Settings" },
  ];

  let theme = $state<Theme>(initialTheme());
  let tokenDetails = $state<HTMLDetailsElement | null>(null);
  let serverUrlInput = $state(getServerUrl());
  let tokenInput = $state(getToken());
  let tokenError = $state("");
  let connecting = $state(false);
  let loggingOut = $state(false);
  const inTauri = isTauri();

  let tabsNav = $state<HTMLElement | null>(null);
  let tabButtons: Partial<Record<TabId, HTMLButtonElement>> = {};
  let indicatorClip = $state<string | null>(null);
  let indicatorAnimate = $state(false);

  function updateIndicator() {
    if (!tabsNav) return;
    const btn = tabButtons[activeTab];
    if (!btn) return;
    const navW = tabsNav.clientWidth;
    const navH = tabsNav.clientHeight;
    if (navW === 0 || navH === 0) return;
    const top = btn.offsetTop;
    const left = btn.offsetLeft;
    const right = Math.max(0, navW - (left + btn.offsetWidth));
    const bottom = Math.max(0, navH - (top + btn.offsetHeight));
    const firstMeasurement = indicatorClip === null;
    indicatorClip = `inset(${top}px ${right}px ${bottom}px ${left}px round 6px)`;
    if (firstMeasurement) {
      requestAnimationFrame(() => {
        indicatorAnimate = true;
      });
    }
  }

  $effect(() => {
    void activeTab;
    void activeRunCount;
    updateIndicator();
  });

  $effect(() => {
    if (!tabsNav || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => updateIndicator());
    observer.observe(tabsNav);
    return () => observer.disconnect();
  });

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

  <nav
    class="tabs"
    class:has-indicator={indicatorClip !== null}
    aria-label="Workspace views"
    bind:this={tabsNav}
  >
    {#each TABS as tab (tab.id)}
      <button
        type="button"
        class="tab"
        class:active={activeTab === tab.id}
        data-onboarding-tab={tab.id}
        aria-current={activeTab === tab.id ? "page" : undefined}
        bind:this={tabButtons[tab.id]}
        onclick={() => onTab(tab.id)}
      >
        {tab.label}
        {#if tab.id === "runs" && activeRunCount > 0}
          <span class="tab-run-badge">{activeRunCount}</span>
        {/if}
      </button>
    {/each}

    {#if indicatorClip !== null}
      <div
        class="tabs-active-overlay"
        class:animate={indicatorAnimate}
        aria-hidden="true"
        style:clip-path={indicatorClip}
      >
        {#each TABS as tab (tab.id)}
          <span class="tab tabs-active-item">
            {tab.label}
            {#if tab.id === "runs" && activeRunCount > 0}
              <span class="tab-run-badge">{activeRunCount}</span>
            {/if}
          </span>
        {/each}
      </div>
    {/if}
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

<style>
  .tabs-active-overlay {
    position: absolute;
    inset: 0;
    padding: 3px;
    display: inline-flex;
    align-items: center;
    gap: 2px;
    pointer-events: none;
    user-select: none;
    background: var(--surface-pill-active);
    border-radius: 8px;
  }

  .tabs-active-overlay.animate {
    transition: clip-path 220ms var(--ease-in-out);
  }

  .tabs-active-item {
    color: var(--text);
    cursor: default;
  }

  @media (prefers-reduced-motion: reduce) {
    .tabs-active-overlay.animate {
      transition: none;
    }
  }

  .tab-run-badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: 18px;
    height: 17px;
    padding: 0 5px;
    margin-left: 2px;
    border-radius: 999px;
    font-size: 10.5px;
    font-weight: 650;
    line-height: 1;
    font-variant-numeric: tabular-nums;
    background: var(--ok-bg);
    color: var(--ok-text);
    border: 1px solid var(--ok-border);
  }
</style>
