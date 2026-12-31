<script lang="ts">
  import { parseMarkdown, type BlockNode, type InlineNode } from "../lib/markdown";
  import MermaidBlock from "./MermaidBlock.svelte";

  interface Props {
    source: string;
  }

  let { source }: Props = $props();
  let blocks = $derived(parseMarkdown(source));
</script>

{#snippet renderInlines(nodes: InlineNode[])}
  {#each nodes as node, idx (idx)}
    {#if node.type === "text"}
      {node.text}
    {:else if node.type === "code"}
      <code class="md-inline-code">{node.text}</code>
    {:else if node.type === "bold"}
      <strong>{@render renderInlines(node.children)}</strong>
    {:else if node.type === "italic"}
      <em>{@render renderInlines(node.children)}</em>
    {:else if node.type === "strike"}
      <del>{@render renderInlines(node.children)}</del>
    {:else if node.type === "link"}
      <a
        class="md-link"
        href={node.href}
        target={node.href.startsWith("#") ? undefined : "_blank"}
        rel={node.href.startsWith("#") ? undefined : "noopener noreferrer"}
      >
        {@render renderInlines(node.text)}
      </a>
    {/if}
  {/each}
{/snippet}

{#snippet renderBlock(block: BlockNode)}
  {#if block.type === "heading"}
    {#if block.level === 1}
      <h1 class="md-h1">{@render renderInlines(block.children)}</h1>
    {:else if block.level === 2}
      <h2 class="md-h2">{@render renderInlines(block.children)}</h2>
    {:else if block.level === 3}
      <h3 class="md-h3">{@render renderInlines(block.children)}</h3>
    {:else}
      <h4 class="md-h4">{@render renderInlines(block.children)}</h4>
    {/if}
  {:else if block.type === "paragraph"}
    <p class="md-p">{@render renderInlines(block.children)}</p>
  {:else if block.type === "code"}
    {#if block.lang.toLowerCase() === "mermaid"}
      <MermaidBlock code={block.code} />
    {:else}
      <pre class="md-pre"><code>{#if block.lang}<span class="md-code-lang">{block.lang}</span>{/if}{block.code}</code></pre>
    {/if}
  {:else if block.type === "blockquote"}
    <blockquote class="md-quote">{@render renderInlines(block.children)}</blockquote>
  {:else if block.type === "hr"}
    <hr class="md-hr" />
  {:else if block.type === "image"}
    <figure class="md-figure">
      <img class="md-image" src={block.src} alt={block.alt || "Embedded image"} loading="lazy" />
      {#if block.alt}
        <figcaption class="md-caption">{block.alt}</figcaption>
      {/if}
    </figure>
  {:else if block.type === "table"}
    <div class="md-table-wrap">
      <table class="md-table">
        <thead>
          <tr>
            {#each block.headers as cell, cIdx (cIdx)}
              <th>{@render renderInlines(cell)}</th>
            {/each}
          </tr>
        </thead>
        <tbody>
          {#each block.rows as row, rIdx (rIdx)}
            <tr>
              {#each row as cell, cIdx (cIdx)}
                <td>{@render renderInlines(cell)}</td>
              {/each}
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {:else if block.type === "list"}
    {#if block.ordered}
      <ol class="md-list">
        {#each block.items as item, idx (idx)}
          <li class={["md-li", item.checked !== null && "md-task-item"]}>
            {#if item.checked !== null}
              <input
                type="checkbox"
                checked={item.checked}
                disabled
                aria-label="Checklist item"
              />
            {/if}
            <span>{@render renderInlines(item.children)}</span>
          </li>
        {/each}
      </ol>
    {:else}
      <ul class="md-list">
        {#each block.items as item, idx (idx)}
          <li class={["md-li", item.checked !== null && "md-task-item"]}>
            {#if item.checked !== null}
              <input
                type="checkbox"
                checked={item.checked}
                disabled
                aria-label="Checklist item"
              />
            {/if}
            <span>{@render renderInlines(item.children)}</span>
          </li>
        {/each}
      </ul>
    {/if}
  {/if}
{/snippet}

<div class="md-flow">
  {#each blocks as block (block.id)}
    {@render renderBlock(block)}
  {/each}
</div>

<style>
  .md-flow {
    display: flex;
    flex-direction: column;
    gap: 8px;
    font-size: 13px;
    line-height: 1.55;
    color: var(--text);
    word-break: break-word;
  }

  .md-h1,
  .md-h2,
  .md-h3,
  .md-h4 {
    margin: 4px 0 0;
    font-weight: 600;
    line-height: 1.3;
  }
  .md-h1 { font-size: 17px; }
  .md-h2 { font-size: 15px; }
  .md-h3 { font-size: 13.5px; }
  .md-h4 { font-size: 13px; }

  .md-p {
    margin: 0;
  }

  .md-inline-code {
    font-family: var(--mono, ui-monospace, SFMono-Regular, Menlo, monospace);
    font-size: 12px;
    background: var(--surface-2, rgba(127, 127, 127, 0.12));
    padding: 1px 4px;
    border-radius: 4px;
  }

  .md-pre {
    margin: 0;
    padding: 10px 12px;
    border-radius: 6px;
    background: var(--surface-2, rgba(127, 127, 127, 0.12));
    font-family: var(--mono, ui-monospace, SFMono-Regular, Menlo, monospace);
    font-size: 12px;
    overflow-x: auto;
  }

  .md-code-lang {
    display: block;
    font-size: 10px;
    text-transform: uppercase;
    opacity: 0.65;
    margin-bottom: 4px;
  }

  .md-quote {
    margin: 0;
    padding-left: 10px;
    border-left: 2px solid var(--border, rgba(127, 127, 127, 0.35));
    opacity: 0.85;
  }

  .md-hr {
    border: 0;
    border-top: 1px solid var(--border, rgba(127, 127, 127, 0.25));
    margin: 4px 0;
  }

  .md-list {
    margin: 0;
    padding-left: 18px;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .md-task-item {
    list-style: none;
    margin-left: -18px;
    display: flex;
    align-items: flex-start;
    gap: 6px;
  }

  .md-task-item input[type="checkbox"] {
    margin-top: 3px;
  }

  .md-link {
    color: var(--accent, #2563eb);
    text-decoration: underline;
  }

  .md-figure {
    margin: 4px 0;
    border: 1px solid var(--border, rgba(23, 23, 26, 0.12));
    border-radius: 8px;
    overflow: hidden;
    background: var(--surface-muted, #f1efe9);
  }

  .md-image {
    display: block;
    max-width: 100%;
    height: auto;
  }

  .md-caption {
    padding: 6px 10px;
    font-size: 11.5px;
    color: var(--text-muted, #565862);
    background: var(--subnav-bg, #faf9f5);
    border-top: 1px solid var(--border, rgba(23, 23, 26, 0.09));
  }

  .md-table-wrap {
    margin: 4px 0;
    overflow-x: auto;
    border: 1px solid var(--border-strong, rgba(23, 23, 26, 0.16));
    border-radius: 7px;
  }
  .md-table {
    width: 100%;
    border-collapse: collapse;
    font-size: 12px;
    line-height: 1.45;
  }
  .md-table th,
  .md-table td {
    padding: 6px 9px;
    text-align: left;
    vertical-align: top;
    border-bottom: 1px solid var(--border, rgba(23, 23, 26, 0.09));
  }
  .md-table th {
    font-weight: 600;
    background: var(--surface-muted, #f1efe9);
  }
  .md-table tbody tr:last-child td {
    border-bottom: 0;
  }
</style>
