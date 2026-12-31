<script lang="ts">
  import mermaid from "mermaid";

  let { code }: { code: string } = $props();

  let showSource = $state(false);
  let errorMsg = $state("");
  let svgHost = $state<HTMLElement | null>(null);
  let renderSeq = 0;

  function detectTheme(): "dark" | "default" {
    if (typeof document === "undefined") return "default";
    const explicit = document.documentElement.getAttribute("data-theme");
    if (explicit === "dark") return "dark";
    if (explicit === "light") return "default";
    return window.matchMedia?.("(prefers-color-scheme: dark)").matches
      ? "dark"
      : "default";
  }

  let currentTheme = $state<"dark" | "default">(detectTheme());

  $effect(() => {
    if (typeof document === "undefined") return;
    const sync = () => {
      currentTheme = detectTheme();
    };
    const obs = new MutationObserver(sync);
    obs.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme"],
    });
    const mq = window.matchMedia?.("(prefers-color-scheme: dark)");
    mq?.addEventListener?.("change", sync);
    return () => {
      obs.disconnect();
      mq?.removeEventListener?.("change", sync);
    };
  });

  function sanitizeSvgFragment(svgText: string): SVGElement | null {
    const parser = new DOMParser();
    const doc = parser.parseFromString(svgText, "image/svg+xml");
    const svg = doc.documentElement;
    if (svg.nodeName.toLowerCase() !== "svg") return null;

    // Strip any script/foreignObject elements or inline event handlers as defense-in-depth.
    for (const el of Array.from(svg.querySelectorAll("script, foreignObject"))) {
      if (el.tagName.toLowerCase() === "script") {
        el.remove();
      }
    }
    for (const el of Array.from(svg.querySelectorAll("*"))) {
      for (const attr of Array.from(el.attributes)) {
        const name = attr.name.toLowerCase();
        if (name.startsWith("on")) {
          el.removeAttribute(attr.name);
        }
        if (
          (name === "href" || name === "xlink:href") &&
          /^\s*javascript:/i.test(attr.value)
        ) {
          el.removeAttribute(attr.name);
        }
      }
    }
    return document.importNode(svg, true) as unknown as SVGElement;
  }

  $effect(() => {
    const source = code.trim();
    const host = svgHost;
    const theme = currentTheme;
    if (showSource || !host || !source) return;

    const seq = ++renderSeq;
    errorMsg = "";
    const id = `imk-mermaid-${seq}-${Math.random().toString(36).slice(2, 8)}`;

    mermaid.initialize({
      startOnLoad: false,
      securityLevel: "strict",
      theme,
    });

    void mermaid
      .render(id, source)
      .then(({ svg }) => {
        if (seq !== renderSeq || !svgHost) return;
        const cleanSvg = sanitizeSvgFragment(svg);
        if (!cleanSvg) {
          errorMsg = "Mermaid returned invalid SVG.";
          svgHost.replaceChildren();
          return;
        }
        svgHost.replaceChildren(cleanSvg);
      })
      .catch((err) => {
        if (seq !== renderSeq) return;
        errorMsg = err instanceof Error ? err.message : String(err);
        svgHost?.replaceChildren();
      });
  });
</script>

<div class="mermaid-card">
  <div class="mermaid-bar">
    <span class="mono mermaid-label">mermaid</span>
    {#if errorMsg}
      <button
        type="button"
        class="mermaid-toggle"
        onclick={() => {
          showSource = false;
          errorMsg = "";
        }}
      >
        Retry
      </button>
    {:else}
      <button
        type="button"
        class="mermaid-toggle"
        onclick={() => (showSource = !showSource)}
      >
        {showSource ? "Diagram" : "Source"}
      </button>
    {/if}
  </div>

  {#if showSource || errorMsg}
    {#if errorMsg}
      <div class="mermaid-error">Diagram syntax error: {errorMsg}</div>
    {/if}
    <pre class="mermaid-src"><code>{code}</code></pre>
  {:else}
    <div class="mermaid-viewport" bind:this={svgHost}></div>
  {/if}
</div>

<style>
  .mermaid-card {
    margin: 4px 0;
    border: 1px solid var(--border-strong, rgba(23, 23, 26, 0.16));
    border-radius: 8px;
    background: var(--surface, #fff);
    overflow: hidden;
  }

  .mermaid-src {
    margin: 0;
    padding: 10px 12px;
    overflow-x: auto;
    font-size: 12px;
    line-height: 1.45;
    background: var(--surface-muted, #f1efe9);
    color: var(--text, #17171a);
  }

  .mermaid-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 5px 10px;
    background: var(--surface-muted, #f1efe9);
    border-bottom: 1px solid var(--border, rgba(23, 23, 26, 0.09));
  }

  .mermaid-label {
    font-size: 10.5px;
    text-transform: uppercase;
    letter-spacing: 0.4px;
    color: var(--text-muted, #565862);
  }

  .mermaid-toggle {
    border: 0;
    background: transparent;
    box-shadow: none;
    padding: 2px 6px;
    border-radius: 4px;
    font-size: 11px;
    font-weight: 500;
    color: var(--text-secondary, #484951);
    cursor: pointer;
  }
  .mermaid-toggle:hover {
    background: var(--surface-hover, #e9e6de);
  }

  .mermaid-viewport {
    padding: 12px;
    overflow-x: auto;
    display: flex;
    justify-content: center;
  }

  .mermaid-viewport :global(svg) {
    max-width: 100%;
    height: auto;
  }

  .mermaid-error {
    padding: 7px 10px;
    font-size: 11.5px;
    color: var(--danger-text, #b8221e);
    background: var(--danger-bg, #fdf1f0);
    border-bottom: 1px solid var(--danger-border, rgba(184, 34, 30, 0.2));
  }

  .mermaid-src {
    border-radius: 0;
    border: 0;
    margin: 0;
  }
</style>
