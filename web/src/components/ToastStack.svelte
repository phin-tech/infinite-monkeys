<script lang="ts">
  import { dismissToast, getToasts } from "../lib/toasts.svelte";

  const toasts = $derived(getToasts());
</script>

{#if toasts.length > 0}
  <div class="toast-stack" role="region" aria-label="Notifications" aria-live="polite">
    {#each toasts as item (item.id)}
      <div
        class={["toast-item", `toast-${item.tone}`]}
        role={item.tone === "error" ? "alert" : "status"}
      >
        <span class="toast-dot" aria-hidden="true"></span>
        <span class="toast-msg">{item.message}</span>
        <button
          type="button"
          class="toast-close"
          aria-label="Dismiss notification"
          onclick={() => dismissToast(item.id)}
        >
          ×
        </button>
      </div>
    {/each}
  </div>
{/if}

<style>
  .toast-stack {
    position: fixed;
    right: 18px;
    bottom: 18px;
    z-index: 1000;
    display: flex;
    flex-direction: column;
    gap: 8px;
    max-width: min(400px, calc(100vw - 36px));
    pointer-events: none;
  }

  .toast-item {
    pointer-events: auto;
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 10px 12px;
    border-radius: 8px;
    background: var(--surface);
    color: var(--fg);
    border: 1px solid var(--border-strong);
    box-shadow: 0 10px 28px rgba(0, 0, 0, 0.28);
    font-size: 13px;
    line-height: 1.35;
    animation: toast-in 140ms ease-out;
  }

  .toast-dot {
    width: 8px;
    height: 8px;
    border-radius: 999px;
    flex-shrink: 0;
    background: var(--ok-text, #22c55e);
  }

  .toast-ok {
    border-color: var(--ok-border, var(--border-strong));
  }

  .toast-info .toast-dot {
    background: var(--brand, #3b82f6);
  }

  .toast-error {
    border-color: var(--err-border, #ef4444);
  }

  .toast-error .toast-dot {
    background: var(--err-text, #ef4444);
  }

  .toast-msg {
    flex: 1;
    min-width: 0;
    word-break: break-word;
  }

  .toast-close {
    background: transparent;
    border: 0;
    color: var(--text-muted);
    font-size: 16px;
    line-height: 1;
    padding: 2px 4px;
    cursor: pointer;
    border-radius: 4px;
  }

  .toast-close:hover {
    color: var(--fg);
    background: var(--surface-hover);
  }

  @keyframes toast-in {
    from {
      opacity: 0;
      transform: translateY(8px);
    }
    to {
      opacity: 1;
      transform: translateY(0);
    }
  }
</style>
