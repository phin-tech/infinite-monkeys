<script lang="ts">
  import { Handle, Position, type Node, type NodeProps } from "@xyflow/svelte";
  import { formatCost, formatTokens } from "../../lib/api";
  import type { WorkflowStepNodeData } from "./types";

  type StepNode = Node<WorkflowStepNodeData, "workflowStep">;

  let { data, selected = false, dragging = false }: NodeProps<StepNode> = $props();
</script>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  class={[
    "wf-node",
    "wf-flow-step-node",
    data.runState ? data.runState.className : "",
    {
      selected: !data.readOnly && (selected || data.isSelected),
      dragging,
      "wf-step-readonly": data.readOnly,
      "gate-step": data.stepKind === "wait",
      "check-step": data.stepKind === "check",
      "subworkflow-step": data.stepKind === "sub_workflow",
      "swarm-step": data.stepKind === "swarm",
    },
  ]}
  ondblclick={(e) => {
    if (!data.readOnly) {
      e.stopPropagation();
      data.onDoubleClick(data.stepKey);
    }
  }}
>
  <Handle
    id="left-target"
    type="target"
    position={Position.Left}
    isConnectable={!data.readOnly}
    class="wf-flow-handle wf-flow-handle-side"
  />

  <div class="wf-node-head">
    <span class="meta mono wf-step-key">{data.stepKey || "unnamed"}</span>
    <div class="row" style="gap: 4px; flex-wrap: nowrap;">
      {#if data.isEntry}
        <span class="pill info">entry</span>
      {/if}
      {#if data.stepKind === "wait"}
        <span class="pill warn">GATE</span>
      {:else if data.stepKind === "check"}
        <span class="pill ok">CHECK · $0</span>
      {:else if data.stepKind === "sub_workflow"}
        <span class="pill accent">SUB-WF</span>
      {:else if data.stepKind === "swarm"}
        <span class="pill info">SWARM</span>
      {/if}
      {#if data.runState}
        <span class="pill {data.runState.badgeClass}">{data.runState.badge}</span>
      {/if}
    </div>
  </div>

  <div class="wf-node-title">{data.name || data.stepKey || "Untitled step"}</div>

  {#if data.stepKind === "check"}
    <div class="meta" style="color: var(--ok-text); font-weight: 500;">
      {data.checkLabel}
    </div>
  {:else if data.stepKind === "sub_workflow"}
    <div class="meta" style="color: var(--purple-text); font-weight: 500;">
      {data.subWorkflowLabel}
    </div>
  {:else if data.stepKind === "swarm"}
    <div class="meta" style="color: var(--info-text); font-weight: 500;">
      Parallel slice fan-out
    </div>
  {:else}
    <div class="meta mono">
      {#if data.stepKind === "wait"}
        Wait / Gate · $0
      {:else}
        {data.agentName || "unassigned"}
      {/if}
    </div>
  {/if}

  {#if data.metrics.attempts > 0}
    <div class="wf-node-metrics">
      <span class="pill mono">{formatTokens(data.metrics.tokens)} tok</span>
      <span class="pill mono">{formatCost(data.metrics.cost)}</span>
      {#if data.metrics.attempts > 1}
        <span class="meta mono">×{data.metrics.attempts}</span>
      {/if}
    </div>
  {/if}

  <Handle
    id="right-source"
    type="source"
    position={Position.Right}
    isConnectable={!data.readOnly}
    class="wf-flow-handle wf-flow-handle-side"
  />

  <Handle
    id="bottom-target"
    type="target"
    position={Position.Bottom}
    isConnectable={!data.readOnly}
    class="wf-flow-handle wf-flow-handle-bottom"
    style="left: 38%;"
  />

  <Handle
    id="bottom-source"
    type="source"
    position={Position.Bottom}
    isConnectable={!data.readOnly}
    class="wf-flow-handle wf-flow-handle-bottom"
    style="left: 62%;"
  />
</div>

<style>
  .wf-node.wf-flow-step-node {
    position: relative;
    left: auto;
    top: auto;
    width: 212px;
  }

  .wf-node.wf-flow-step-node.wf-step-readonly {
    cursor: default;
  }

  .wf-step-key {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 110px;
  }

  .wf-flow-step-node :global(.wf-flow-handle) {
    width: 8px;
    height: 8px;
    min-width: 8px;
    min-height: 8px;
    border-radius: 999px;
    background: var(--surface);
    border: 1.5px solid var(--edge-default);
    transition:
      border-color 140ms var(--ease-out),
      background-color 140ms var(--ease-out),
      box-shadow 140ms var(--ease-out);
  }

  .wf-flow-step-node :global(.wf-flow-handle-bottom) {
    width: 7px;
    height: 7px;
    min-width: 7px;
    min-height: 7px;
    opacity: 0.72;
  }

  .wf-flow-step-node:hover :global(.wf-flow-handle) {
    border-color: var(--running-border);
    opacity: 1;
  }

  .wf-flow-step-node :global(.wf-flow-handle:hover),
  .wf-flow-step-node :global(.wf-flow-handle.connectingfrom),
  .wf-flow-step-node :global(.wf-flow-handle.connectingto) {
    background: var(--running-border);
    border-color: var(--running-border);
    box-shadow: 0 0 0 3px var(--running-glow);
    opacity: 1;
  }
</style>
