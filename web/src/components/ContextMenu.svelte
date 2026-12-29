<script lang="ts">
  import { tick } from "svelte";
  import { closeContextMenu, ctxMenu } from "../lib/contextMenu.svelte";

  const MARGIN = 8;

  let menuEl = $state<HTMLDivElement | null>(null);
  let left = $state(0);
  let top = $state(0);

  $effect(() => {
    if (!ctxMenu.open) return;

    const rawX = ctxMenu.x;
    const rawY = ctxMenu.y;
    left = Math.max(MARGIN, rawX);
    top = Math.max(MARGIN, rawY);

    let cancelled = false;
    void tick().then(() => {
      if (cancelled || !menuEl || !ctxMenu.open) return;
      const rect = menuEl.getBoundingClientRect();
      const maxX = Math.max(MARGIN, window.innerWidth - rect.width - MARGIN);
      const maxY = Math.max(MARGIN, window.innerHeight - rect.height - MARGIN);
      left = Math.min(Math.max(MARGIN, rawX), maxX);
      top = Math.min(Math.max(MARGIN, rawY), maxY);
    });

    const onPointerDown = (event: MouseEvent) => {
      if (menuEl && menuEl.contains(event.target as Node)) return;
      closeContextMenu();
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        closeContextMenu();
      }
    };
    const onViewportChange = () => {
      closeContextMenu();
    };

    window.addEventListener("mousedown", onPointerDown, true);
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("scroll", onViewportChange, true);
    window.addEventListener("resize", onViewportChange);

    return () => {
      cancelled = true;
      window.removeEventListener("mousedown", onPointerDown, true);
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("scroll", onViewportChange, true);
      window.removeEventListener("resize", onViewportChange);
    };
  });

  function handleItemClick(action: () => void | Promise<void>) {
    closeContextMenu();
    void action();
  }
</script>

{#if ctxMenu.open}
  <div
    bind:this={menuEl}
    class="ctx-menu"
    role="menu"
    tabindex="-1"
    style:left="{left}px"
    style:top="{top}px"
    oncontextmenu={(e) => e.preventDefault()}
  >
    {#if ctxMenu.header}
      <div class="ctx-header">{ctxMenu.header}</div>
    {/if}
    {#each ctxMenu.items as item, i (i)}
      {#if item.sep}
        <div class="ctx-sep" role="separator"></div>
      {:else}
        <button
          type="button"
          class="ctx-item"
          class:danger={item.danger}
          role="menuitem"
          disabled={item.disabled}
          onclick={() => handleItemClick(item.action)}
        >
          <span>{item.label}</span>
          {#if item.hint}
            <span class="ctx-hint">{item.hint}</span>
          {/if}
        </button>
      {/if}
    {/each}
  </div>
{/if}
