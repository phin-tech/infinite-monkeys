<script lang="ts">
  import type { ProposedSwarmSlice } from "../lib/swarmSlices";
  import type { AgentProfile, SwarmSliceInput } from "../lib/types";

  let {
    slices,
    profiles = [],
    onLoad,
  }: {
    slices: ProposedSwarmSlice[];
    profiles?: AgentProfile[];
    onLoad: (selected: SwarmSliceInput[]) => void;
  } = $props();

  let enabledByKey = $state<Record<string, boolean>>({});
  let agentByKey = $state<Record<string, string>>({});

  $effect(() => {
    const nextEnabled: Record<string, boolean> = {};
    const nextAgent: Record<string, string> = {};
    for (const s of slices) {
      nextEnabled[s.key] = enabledByKey[s.key] ?? true;
      nextAgent[s.key] = agentByKey[s.key] ?? (s.agent ?? "");
    }
    enabledByKey = nextEnabled;
    agentByKey = nextAgent;
  });

  let selectedCount = $derived(
    slices.filter((s) => enabledByKey[s.key] !== false).length,
  );

  function toggleSlice(key: string) {
    enabledByKey = { ...enabledByKey, [key]: !(enabledByKey[key] ?? true) };
  }

  function setSliceAgent(key: string, value: string) {
    agentByKey = { ...agentByKey, [key]: value };
  }

  function handleLoad() {
    const selected: SwarmSliceInput[] = slices
      .filter((s) => enabledByKey[s.key] !== false)
      .map((s) => ({
        key: s.key,
        title: s.title,
        prompt: s.prompt,
        agent: agentByKey[s.key]?.trim() || null,
      }));
    if (selected.length === 0) return;
    onLoad(selected);
  }
</script>

<div class="ss-card">
  <header class="ss-header">
    <div class="ss-header-left">
      <span class="ss-badge mono">{slices.length} slices</span>
      <span class="ss-title">Proposed Swarm Split</span>
    </div>
    <button
      type="button"
      class="primary small"
      disabled={selectedCount === 0}
      onclick={handleLoad}
    >
      Load {selectedCount} into Swarm →
    </button>
  </header>

  <div class="ss-list">
    {#each slices as slice (slice.key)}
      {@const checked = enabledByKey[slice.key] !== false}
      <div class="ss-row" class:unchecked={!checked}>
        <div class="ss-row-top">
          <label class="ss-check-label">
            <input
              type="checkbox"
              checked={checked}
              onchange={() => toggleSlice(slice.key)}
            />
            <span class="ss-key mono">{slice.key}</span>
            <span class="ss-slice-title">{slice.title}</span>
          </label>
          {#if profiles.length > 0}
            <select
              class="ss-profile-select"
              aria-label={`Agent profile for ${slice.key}`}
              disabled={!checked}
              value={agentByKey[slice.key] ?? ""}
              onchange={(e) =>
                setSliceAgent(slice.key, (e.currentTarget as HTMLSelectElement).value)}
            >
              <option value="">Workflow default</option>
              {#each profiles as p (p.id)}
                <option value={p.id}>{p.label}</option>
              {/each}
            </select>
          {/if}
        </div>
        {#if slice.rationale}
          <p class="ss-rationale">{slice.rationale}</p>
        {/if}
        <details class="ss-prompt-details">
          <summary>Prompt</summary>
          <pre class="ss-prompt mono">{slice.prompt}</pre>
        </details>
      </div>
    {/each}
  </div>
</div>

<style>
  .ss-card {
    margin: 8px 0 4px;
    border: 1px solid var(--border-strong);
    border-radius: 10px;
    background: var(--surface);
    overflow: hidden;
  }

  .ss-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 8px 11px;
    background: var(--surface-muted);
    border-bottom: 1px solid var(--border);
  }

  .ss-header-left {
    display: flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
  }

  .ss-badge {
    font-size: 11px;
    font-weight: 600;
    color: var(--info-text);
    background: var(--info-bg);
    border: 1px solid var(--info-border);
    border-radius: 5px;
    padding: 1px 6px;
  }

  .ss-title {
    font-size: 12px;
    font-weight: 600;
    color: var(--text);
  }

  .ss-list {
    display: flex;
    flex-direction: column;
  }

  .ss-row {
    padding: 9px 11px;
    border-bottom: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    gap: 5px;
  }

  .ss-row:last-child {
    border-bottom: none;
  }

  .ss-row.unchecked {
    opacity: 0.52;
  }

  .ss-row-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
  }

  .ss-check-label {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    cursor: pointer;
    min-width: 0;
    flex: 1;
  }

  .ss-key {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-muted);
    background: var(--surface-muted);
    border: 1px solid var(--border);
    border-radius: 4px;
    padding: 1px 5px;
    flex: none;
  }

  .ss-slice-title {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text);
    min-width: 0;
  }

  .ss-profile-select {
    font-size: 11.5px;
    padding: 3px 6px;
    border-radius: 6px;
    border: 1px solid var(--border-strong);
    background: var(--surface-muted);
    color: var(--text);
    max-width: 170px;
  }

  .ss-rationale {
    margin: 0;
    font-size: 12px;
    line-height: 1.4;
    color: var(--text-secondary);
  }

  .ss-prompt-details summary {
    cursor: pointer;
    font-size: 11px;
    color: var(--text-muted);
  }

  .ss-prompt {
    margin: 5px 0 0;
    padding: 6px 8px;
    border-radius: 6px;
    background: var(--surface-muted);
    color: var(--text);
    font-size: 11px;
    white-space: pre-wrap;
    word-break: break-word;
  }
</style>
