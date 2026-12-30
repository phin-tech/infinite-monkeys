<script lang="ts">
  import {
    BaseEdge,
    EdgeLabel,
    Position,
    getBezierPath,
    getSmoothStepPath,
    useSvelteFlowStore,
    type Edge,
    type EdgeProps,
  } from "@xyflow/svelte";
  import type { WorkflowEdgeData } from "./types";

  type FlowWorkflowEdge = Edge<WorkflowEdgeData, "workflowEdge">;

  let {
    id,
    sourceX,
    sourceY,
    targetX,
    targetY,
    sourcePosition,
    targetPosition,
    markerEnd,
    selected = false,
    data,
  }: EdgeProps<FlowWorkflowEdge> = $props();

  const store = useSvelteFlowStore();

  const liveClearanceBottomY = $derived.by(() => {
    if (!data?.isLoopBack) return Math.max(sourceY, targetY);
    const minX = Math.min(sourceX, targetX) - 24;
    const maxX = Math.max(sourceX, targetX) + 24;
    let maxBottom = Math.max(sourceY, targetY);
    for (const internalNode of store.nodeLookup.values()) {
      const nx = internalNode.internals.positionAbsolute.x;
      const ny = internalNode.internals.positionAbsolute.y;
      const nw = internalNode.measured.width ?? 212;
      const nh = internalNode.measured.height ?? 112;
      if (nx + nw >= minX && nx <= maxX) {
        if (ny + nh > maxBottom) {
          maxBottom = ny + nh;
        }
      }
    }
    return maxBottom;
  });

  const forwardSkipArchTopY = $derived.by((): number | null => {
    if (data?.isLoopBack || (data?.parallelOffset ?? 0) !== 0) return null;
    if (targetX - sourceX < 240) return null;
    const minX = sourceX + 18;
    const maxX = targetX - 18;
    const lineMinY = Math.min(sourceY, targetY) - 18;
    const lineMaxY = Math.max(sourceY, targetY) + 18;
    let blockingTop: number | null = null;
    for (const internalNode of store.nodeLookup.values()) {
      const nx = internalNode.internals.positionAbsolute.x;
      const ny = internalNode.internals.positionAbsolute.y;
      const nw = internalNode.measured.width ?? 212;
      const nh = internalNode.measured.height ?? 112;
      if (nx >= minX && nx + nw <= maxX) {
        if (ny <= lineMaxY && ny + nh >= lineMinY) {
          blockingTop = blockingTop === null ? ny : Math.min(blockingTop, ny);
        }
      }
    }
    return blockingTop;
  });

  const geometry = $derived.by(() => {
    const isLoopBack = data?.isLoopBack ?? false;
    const loopLane = data?.loopLane ?? 0;
    const parallelOffset = data?.parallelOffset ?? 0;

    if (isLoopBack) {
      const lowY = liveClearanceBottomY + 44 + loopLane * 36;
      const dx = targetX - sourceX;
      if (Math.abs(dx) >= 24) {
        const xDir = dx >= 0 ? 1 : -1;
        const r = Math.max(
          4,
          Math.min(
            18,
            Math.abs(dx) / 2 - 1,
            (lowY - sourceY) / 2,
            (lowY - targetY) / 2,
          ),
        );
        const path = [
          `M ${sourceX},${sourceY}`,
          `L ${sourceX},${lowY - r}`,
          `Q ${sourceX},${lowY} ${sourceX + xDir * r},${lowY}`,
          `L ${targetX - xDir * r},${lowY}`,
          `Q ${targetX},${lowY} ${targetX},${lowY - r}`,
          `L ${targetX},${targetY}`,
        ].join(" ");
        return {
          path,
          labelX: (sourceX + targetX) / 2,
          labelY: lowY,
        };
      }

      const [path, labelX, labelY] = getSmoothStepPath({
        sourceX,
        sourceY,
        sourcePosition: Position.Bottom,
        targetX,
        targetY,
        targetPosition: Position.Bottom,
        borderRadius: 14,
        offset: 44 + loopLane * 36,
      });
      return { path, labelX, labelY };
    }

    if (parallelOffset !== 0) {
      const dx = Math.max(48, Math.abs(targetX - sourceX) * 0.45);
      const c1x = sourceX + dx;
      const c1y = sourceY + parallelOffset * 1.35;
      const c2x = targetX - dx;
      const c2y = targetY + parallelOffset * 1.35;
      const path = `M ${sourceX},${sourceY} C ${c1x},${c1y} ${c2x},${c2y} ${targetX},${targetY}`;
      return {
        path,
        labelX: 0.125 * sourceX + 0.375 * c1x + 0.375 * c2x + 0.125 * targetX,
        labelY: 0.125 * sourceY + 0.375 * c1y + 0.375 * c2y + 0.125 * targetY,
      };
    }

    if (forwardSkipArchTopY !== null) {
      const archControlY = forwardSkipArchTopY - 56;
      const dx = Math.max(60, (targetX - sourceX) * 0.32);
      const c1x = sourceX + dx;
      const c2x = targetX - dx;
      const path = `M ${sourceX},${sourceY} C ${c1x},${archControlY} ${c2x},${archControlY} ${targetX},${targetY}`;
      return {
        path,
        labelX: 0.125 * sourceX + 0.375 * c1x + 0.375 * c2x + 0.125 * targetX,
        labelY:
          0.125 * sourceY +
          0.375 * archControlY +
          0.375 * archControlY +
          0.125 * targetY,
      };
    }

    const [path, labelX, labelY] = getBezierPath({
      sourceX,
      sourceY,
      sourcePosition,
      targetX,
      targetY,
      targetPosition,
    });
    return { path, labelX, labelY };
  });

  const isHighlighted = $derived(selected || Boolean(data?.isSelected));
</script>

<BaseEdge
  {id}
  path={geometry.path}
  {markerEnd}
  interactionWidth={22}
  class={[
    "wf-flow-edge-path",
    data?.colorClass ?? "default",
    {
      traversed: Boolean(data?.traversed),
      dimmed: Boolean(data?.dimmed),
      "is-selected": isHighlighted,
    },
  ]}
/>

{#if data}
  <EdgeLabel
    x={geometry.labelX}
    y={geometry.labelY}
    transparent
    class="wf-edge-label-shell nodrag nopan"
  >
    {#if data.readOnly}
      <div
        class={[
          "wf-edge-pill-cluster",
          "readonly",
          { dimmed: data.dimmed },
        ]}
      >
        <span class={["wf-edge-outcome-pill", data.colorClass]}>
          {data.primaryText}
        </span>
        {#if data.limitLabel}
          <span class={["wf-edge-limit-pill", data.limitClass]}>
            {data.limitLabel}
          </span>
        {/if}
      </div>
    {:else}
      <button
        type="button"
        class={[
          "wf-edge-pill-cluster",
          "interactive",
          {
            dimmed: data.dimmed,
            selected: isHighlighted,
          },
        ]}
        title="Click to edit max traversals"
        aria-label="Edit edge {data.primaryText} max traversals"
        onclick={(e) => {
          e.stopPropagation();
          data.onEditEdge(data.edgeIndex);
        }}
      >
        <span class={["wf-edge-outcome-pill", data.colorClass]}>
          {data.primaryText}
        </span>
        {#if data.limitLabel}
          <span class={["wf-edge-limit-pill", data.limitClass]}>
            {data.limitLabel}
          </span>
        {/if}
      </button>
    {/if}
  </EdgeLabel>
{/if}

<style>
  :global(.wf-svelte-flow .svelte-flow__edge-path.wf-flow-edge-path) {
    fill: none;
    stroke: var(--edge-default);
    stroke-width: 2;
    stroke-linecap: round;
    transition:
      opacity 160ms var(--ease-out),
      stroke-width 160ms var(--ease-out);
  }

  :global(.wf-svelte-flow .svelte-flow__edge-path.wf-flow-edge-path.active),
  :global(.wf-svelte-flow .svelte-flow__edge-path.wf-flow-edge-path.approved),
  :global(.wf-svelte-flow .svelte-flow__edge-path.wf-flow-edge-path.done) {
    stroke: var(--edge-active);
    stroke-width: 2.25;
  }

  :global(
    .wf-svelte-flow .svelte-flow__edge-path.wf-flow-edge-path.changes_requested
  ) {
    stroke: var(--edge-handoff);
    stroke-dasharray: 6 4;
    stroke-width: 2;
  }

  :global(.wf-svelte-flow .svelte-flow__edge-path.wf-flow-edge-path.failed) {
    stroke: var(--danger-text);
    stroke-dasharray: 4 3;
    stroke-width: 2;
  }

  :global(.wf-svelte-flow .svelte-flow__edge-path.wf-flow-edge-path.traversed) {
    stroke-width: 3;
  }

  :global(
    .wf-svelte-flow .svelte-flow__edge-path.wf-flow-edge-path.traversed.default
  ),
  :global(
    .wf-svelte-flow .svelte-flow__edge-path.wf-flow-edge-path.traversed.active
  ),
  :global(
    .wf-svelte-flow .svelte-flow__edge-path.wf-flow-edge-path.traversed.approved
  ),
  :global(
    .wf-svelte-flow .svelte-flow__edge-path.wf-flow-edge-path.traversed.done
  ) {
    stroke: var(--edge-active);
    stroke-width: 3;
  }

  :global(
    .wf-svelte-flow
      .svelte-flow__edge-path.wf-flow-edge-path.traversed.changes_requested
  ) {
    stroke: var(--edge-handoff);
    stroke-width: 3;
  }

  :global(
    .wf-svelte-flow .svelte-flow__edge-path.wf-flow-edge-path.traversed.failed
  ) {
    stroke: var(--danger-text);
    stroke-width: 3;
  }

  :global(.wf-svelte-flow .svelte-flow__edge-path.wf-flow-edge-path.dimmed) {
    opacity: 0.36;
  }

  :global(
    .wf-svelte-flow .svelte-flow__edge-path.wf-flow-edge-path.is-selected
  ) {
    stroke-width: 3;
  }

  :global(.wf-svelte-flow .svelte-flow__edge-label.wf-edge-label-shell) {
    padding: 0;
    background: transparent;
  }

  .wf-edge-pill-cluster {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 0;
    margin: 0;
    border: 0;
    background: transparent;
    box-shadow: none;
    transition:
      opacity 160ms var(--ease-out),
      transform 120ms var(--ease-out);
  }

  button.wf-edge-pill-cluster.interactive {
    cursor: pointer;
  }

  button.wf-edge-pill-cluster.interactive:hover {
    background: transparent;
    border-color: transparent;
  }

  button.wf-edge-pill-cluster.interactive:hover .wf-edge-outcome-pill {
    border-color: var(--running-border);
    color: var(--text);
  }

  .wf-edge-pill-cluster.selected .wf-edge-outcome-pill {
    border-color: var(--running-border);
    box-shadow:
      0 0 0 2px var(--running-glow),
      var(--shadow-xs);
    color: var(--text);
  }

  .wf-edge-pill-cluster.readonly {
    cursor: default;
  }

  .wf-edge-pill-cluster.dimmed {
    opacity: 0.68;
  }

  .wf-edge-outcome-pill {
    display: inline-flex;
    align-items: center;
    padding: 2px 8px;
    border-radius: 999px;
    font-family: var(--font-mono);
    font-size: 10px;
    font-weight: 600;
    line-height: 1.35;
    white-space: nowrap;
    background: var(--surface);
    color: var(--text-secondary);
    border: 1px solid var(--border-strong);
    box-shadow: var(--shadow-xs);
    transition:
      border-color 140ms var(--ease-out),
      color 140ms var(--ease-out),
      box-shadow 140ms var(--ease-out);
  }

  .wf-edge-outcome-pill.changes_requested {
    color: var(--warn-text);
    border-color: var(--warn-border);
  }

  .wf-edge-outcome-pill.failed {
    color: var(--danger-text);
    border-color: var(--danger-border);
  }

  .wf-edge-limit-pill {
    display: inline-flex;
    align-items: center;
    padding: 2px 7px;
    border-radius: 999px;
    font-family: var(--font-mono);
    font-size: 9.5px;
    font-weight: 700;
    line-height: 1.35;
    white-space: nowrap;
    background: var(--warn-bg);
    color: var(--warn-text);
    border: 1px solid var(--warn-border);
    box-shadow: var(--shadow-xs);
  }

  .wf-edge-limit-pill.active {
    background: var(--info-bg);
    color: var(--info-text);
    border-color: var(--info-border);
  }

  .wf-edge-limit-pill.handoff {
    background: var(--warn-bg);
    color: var(--warn-text);
    border-color: var(--warn-border);
  }

  .wf-edge-limit-pill.idle {
    background: var(--surface-muted);
    color: var(--text-muted);
    border-color: var(--border-strong);
  }

  .wf-edge-limit-pill.exhausted {
    background: var(--danger-bg);
    color: var(--danger-text);
    border-color: var(--danger-border);
  }
</style>
