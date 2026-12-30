<script lang="ts">
  import { Handle, Position, type Node, type NodeProps } from "@xyflow/svelte";
  import type { WorkflowFinishNodeData } from "./types";

  type FinishNode = Node<WorkflowFinishNodeData, "workflowFinish">;

  let { data }: NodeProps<FinishNode> = $props();
</script>

<div
  class={[
    "wf-finish-node",
    {
      completed: data.completed,
      dimmed: data.dimmed,
      readonly: data.readOnly,
    },
  ]}
>
  <Handle
    id="left-target"
    type="target"
    position={Position.Left}
    isConnectable={!data.readOnly}
    class="wf-finish-handle"
  />
  <svg
    class="wf-finish-icon"
    viewBox="0 0 16 16"
    width="13"
    height="13"
    fill="none"
    aria-hidden="true"
  >
    <circle cx="8" cy="8" r="6.25" stroke="currentColor" stroke-width="1.5" />
    <path
      d="M5.2 8.2L7.1 10.1L10.9 6.1"
      stroke="currentColor"
      stroke-width="1.6"
      stroke-linecap="round"
      stroke-linejoin="round"
    />
  </svg>
  <span>Finish</span>
</div>

<style>
  .wf-finish-node {
    position: relative;
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 6px 14px 6px 11px;
    border-radius: 999px;
    background: var(--dag-card-ok-bg);
    color: var(--ok-text);
    border: 1.5px solid var(--dag-card-ok-border);
    font-size: 12px;
    font-weight: 650;
    letter-spacing: -0.01em;
    box-shadow: var(--shadow-sm);
    user-select: none;
    transition:
      box-shadow 150ms var(--ease-out),
      opacity 150ms var(--ease-out),
      border-color 150ms var(--ease-out);
  }

  .wf-finish-node.completed {
    box-shadow:
      0 0 0 3.5px var(--ok-bg),
      var(--shadow-md);
  }

  .wf-finish-node.dimmed {
    opacity: 0.52;
  }

  .wf-finish-node.readonly {
    cursor: default;
  }

  .wf-finish-icon {
    flex-shrink: 0;
  }

  .wf-finish-node :global(.wf-finish-handle) {
    width: 8px;
    height: 8px;
    min-width: 8px;
    min-height: 8px;
    border-radius: 999px;
    background: var(--dag-card-ok-bg);
    border: 1.5px solid var(--dag-card-ok-border);
  }

  .wf-finish-node :global(.wf-finish-handle:hover),
  .wf-finish-node :global(.wf-finish-handle.connectingto) {
    background: var(--ok-text);
    border-color: var(--ok-text);
  }
</style>
