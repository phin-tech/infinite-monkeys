<script lang="ts">
  import {
    formatQuestionAnswers,
    type AgentQuestion,
    type QuestionAnswer,
  } from "../lib/questions";

  let {
    questions,
    submitted = false,
    disabled = false,
    onSubmit,
  }: {
    questions: AgentQuestion[];
    submitted?: boolean;
    disabled?: boolean;
    onSubmit: (formattedReply: string) => void;
  } = $props();

  let activeIndex = $state(0);
  let answers = $state<Record<string, QuestionAnswer>>({});
  let expanded = $state(false);

  let current = $derived(questions[Math.min(activeIndex, Math.max(0, questions.length - 1))]);

  function getAnswer(id: string): QuestionAnswer {
    return answers[id] ?? { selected: [], note: "" };
  }

  function isAnswered(id: string): boolean {
    const a = answers[id];
    if (!a) return false;
    return a.selected.length > 0 || a.note.trim().length > 0;
  }

  let answeredCount = $derived(questions.filter((q) => isAnswered(q.id)).length);

  function toggleOption(q: AgentQuestion, label: string) {
    if (submitted || disabled) return;
    const prev = getAnswer(q.id);
    let nextSelected: string[];
    if (q.multiSelect) {
      nextSelected = prev.selected.includes(label)
        ? prev.selected.filter((s) => s !== label)
        : [...prev.selected, label];
    } else {
      nextSelected = prev.selected[0] === label ? [] : [label];
    }
    answers = {
      ...answers,
      [q.id]: { ...prev, selected: nextSelected },
    };
  }

  function setNote(q: AgentQuestion, value: string) {
    const prev = getAnswer(q.id);
    answers = {
      ...answers,
      [q.id]: { ...prev, note: value },
    };
  }

  function goPrev() {
    if (activeIndex > 0) activeIndex -= 1;
  }

  function goNext() {
    if (activeIndex < questions.length - 1) activeIndex += 1;
  }

  function handleSubmit() {
    if (submitted || disabled || answeredCount === 0) return;
    expanded = false;
    onSubmit(formatQuestionAnswers(questions, answers));
  }

  function handleWindowKeydown(e: KeyboardEvent) {
    if (!expanded) return;
    if (e.key === "Escape") {
      e.preventDefault();
      expanded = false;
    }
  }
</script>

<svelte:window onkeydown={handleWindowKeydown} />

{#snippet carouselBody(inLightbox: boolean)}
  <header class="q-header">
    <div class="q-header-left">
      <span class="q-badge mono">
        {activeIndex + 1} / {questions.length}
      </span>
      {#if current?.title}
        <span class="q-title">{current.title}</span>
      {:else}
        <span class="q-title">Decision</span>
      {/if}
      {#if submitted}
        <span class="q-submitted-pill">Answered</span>
      {/if}
    </div>
    <div class="q-header-right">
      {#if questions.length > 1}
        <div class="q-dots" role="tablist" aria-label="Questions">
          {#each questions as q, idx (q.id)}
            <button
              type="button"
              class="q-dot"
              class:active={idx === activeIndex}
              class:answered={isAnswered(q.id)}
              role="tab"
              aria-selected={idx === activeIndex}
              aria-label={`Question ${idx + 1}${q.title ? `: ${q.title}` : ""}`}
              onclick={() => (activeIndex = idx)}
            ></button>
          {/each}
        </div>
      {/if}
      {#if inLightbox}
        <button
          type="button"
          class="ghost small q-pop-btn"
          aria-label="Close expanded view"
          title="Close (Esc)"
          onclick={() => (expanded = false)}
        >
          ×
        </button>
      {:else}
        <button
          type="button"
          class="ghost small q-pop-btn"
          aria-label="Pop out questions"
          title="Pop out"
          onclick={() => (expanded = true)}
        >
          ⤢
        </button>
      {/if}
    </div>
  </header>

  {#if current}
    {@const ans = getAnswer(current.id)}
    <div class="q-pane" class:lightbox={inLightbox}>
      <p class="q-question">{current.question}</p>
      {#if current.context}
        <p class="q-context">{current.context}</p>
      {/if}

      {#if current.options.length > 0}
        <div
          class="q-options"
          role={current.multiSelect ? "group" : "radiogroup"}
          aria-label={current.question}
        >
          {#each current.options as opt (opt.label)}
            {@const checked = ans.selected.includes(opt.label)}
            <button
              type="button"
              class="q-option"
              class:selected={checked}
              disabled={submitted || disabled}
              role={current.multiSelect ? "checkbox" : "radio"}
              aria-checked={checked}
              onclick={() => toggleOption(current, opt.label)}
            >
              <span class="q-option-check" class:multi={current.multiSelect} aria-hidden="true">
                {#if checked}
                  <span class="q-option-check-fill"></span>
                {/if}
              </span>
              <span class="q-option-body">
                <span class="q-option-head">
                  <span class="q-option-label">{opt.label}</span>
                  {#if opt.recommended}
                    <span class="q-rec-pill">Recommended</span>
                  {/if}
                </span>
                {#if opt.summary}
                  <span class="q-option-summary">{opt.summary}</span>
                {/if}
                {#if opt.tradeoffs}
                  <span class="q-option-tradeoffs">
                    <span class="q-tradeoff-tag">Tradeoffs</span>
                    {opt.tradeoffs}
                  </span>
                {/if}
              </span>
            </button>
          {/each}
        </div>
      {/if}

      <div class="q-note-wrap">
        <textarea
          class="q-note"
          rows={inLightbox ? 3 : 2}
          disabled={submitted || disabled}
          placeholder={current.options.length > 0
            ? "Add notes or type a custom answer…"
            : "Type your answer…"}
          value={ans.note}
          oninput={(e) => setNote(current, (e.currentTarget as HTMLTextAreaElement).value)}
        ></textarea>
      </div>
    </div>
  {/if}

  <footer class="q-footer">
    <div class="q-nav">
      {#if questions.length > 1}
        <button
          type="button"
          class="ghost small"
          disabled={activeIndex === 0}
          onclick={goPrev}
        >
          ← Prev
        </button>
        <button
          type="button"
          class="ghost small"
          disabled={activeIndex >= questions.length - 1}
          onclick={goNext}
        >
          Next →
        </button>
      {/if}
    </div>
    <div class="q-actions">
      <span class="q-progress mono">
        {answeredCount}/{questions.length} answered
      </span>
      {#if !submitted}
        <button
          type="button"
          class="primary small"
          disabled={disabled || answeredCount === 0}
          onclick={handleSubmit}
        >
          Send answers
        </button>
      {/if}
    </div>
  </footer>
{/snippet}

<div class="q-carousel" class:submitted>
  {@render carouselBody(false)}
</div>

{#if expanded}
  <div
    class="q-lightbox-backdrop"
    role="presentation"
    onclick={(e) => {
      if (e.target === e.currentTarget) expanded = false;
    }}
  >
    <div
      class="q-lightbox-card"
      role="dialog"
      aria-modal="true"
      aria-label="Agent questions"
    >
      {@render carouselBody(true)}
    </div>
  </div>
{/if}

<style>
  .q-carousel {
    margin: 8px 0 4px;
    border: 1px solid var(--border-strong);
    border-radius: 10px;
    background: var(--surface);
    overflow: hidden;
  }

  .q-carousel.submitted {
    opacity: 0.78;
  }

  .q-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 8px 11px;
    background: var(--surface-muted);
    border-bottom: 1px solid var(--border);
  }

  .q-header-left {
    display: flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
  }

  .q-header-right {
    display: flex;
    align-items: center;
    gap: 8px;
    flex: none;
  }

  .q-pop-btn {
    padding: 2px 6px;
    font-size: 13px;
    line-height: 1;
  }

  .q-lightbox-backdrop {
    position: fixed;
    inset: 0;
    z-index: 900;
    background: rgba(10, 12, 18, 0.56);
    backdrop-filter: blur(4px);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 24px 16px;
  }

  .q-lightbox-card {
    width: min(680px, calc(100vw - 32px));
    max-height: calc(100vh - 48px);
    display: flex;
    flex-direction: column;
    border-radius: 12px;
    border: 1px solid var(--border-strong);
    background: var(--surface);
    box-shadow: var(--shadow-lg);
    overflow: hidden;
  }

  .q-pane.lightbox {
    overflow-y: auto;
    padding: 16px 18px;
    gap: 12px;
  }

  .q-badge {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-muted);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 5px;
    padding: 1px 6px;
    font-variant-numeric: tabular-nums;
  }

  .q-title {
    font-size: 12px;
    font-weight: 600;
    color: var(--text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .q-submitted-pill {
    font-size: 10.5px;
    font-weight: 600;
    color: var(--ok-text);
    background: var(--ok-bg);
    border: 1px solid var(--ok-border);
    border-radius: 999px;
    padding: 1px 7px;
  }

  .q-dots {
    display: flex;
    align-items: center;
    gap: 5px;
    flex: none;
  }

  .q-dot {
    width: 8px;
    height: 8px;
    padding: 0;
    border-radius: 999px;
    border: 1px solid var(--border-strong);
    background: var(--surface);
    cursor: pointer;
    box-shadow: none;
    transition: background-color 140ms var(--ease-out), border-color 140ms var(--ease-out), transform 140ms var(--ease-out);
  }

  .q-dot.answered {
    background: var(--ok-text);
    border-color: var(--ok-text);
  }

  .q-dot.active {
    transform: scale(1.25);
    border-color: var(--accent);
    background: var(--accent);
  }

  .q-pane {
    padding: 11px 12px;
    display: flex;
    flex-direction: column;
    gap: 9px;
  }

  .q-question {
    margin: 0;
    font-size: 13px;
    font-weight: 600;
    line-height: 1.4;
    color: var(--text);
  }

  .q-context {
    margin: 0;
    font-size: 12px;
    line-height: 1.45;
    color: var(--text-secondary);
  }

  .q-options {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .q-option {
    display: flex;
    align-items: flex-start;
    gap: 9px;
    width: 100%;
    text-align: left;
    padding: 8px 10px;
    border-radius: 8px;
    border: 1px solid var(--border-strong);
    background: var(--surface-muted);
    color: var(--text);
    cursor: pointer;
    box-shadow: none;
    transition: border-color 140ms var(--ease-out), background-color 140ms var(--ease-out);
  }

  .q-option:hover:not(:disabled) {
    border-color: var(--accent);
    background: var(--surface-hover);
  }

  .q-option.selected {
    border-color: var(--info-text);
    background: var(--info-bg);
  }

  .q-option:disabled {
    cursor: default;
  }

  .q-option-check {
    width: 15px;
    height: 15px;
    margin-top: 2px;
    flex: none;
    border-radius: 999px;
    border: 1.5px solid var(--border-strong);
    background: var(--surface);
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }

  .q-option-check.multi {
    border-radius: 4px;
  }

  .q-option.selected .q-option-check {
    border-color: var(--info-text);
  }

  .q-option-check-fill {
    width: 7px;
    height: 7px;
    border-radius: 999px;
    background: var(--info-text);
  }

  .q-option-check.multi .q-option-check-fill {
    border-radius: 2px;
  }

  .q-option-body {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
    flex: 1;
  }

  .q-option-head {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }

  .q-option-label {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text);
  }

  .q-rec-pill {
    font-size: 10px;
    font-weight: 600;
    color: var(--ok-text);
    background: var(--ok-bg);
    border: 1px solid var(--ok-border);
    border-radius: 999px;
    padding: 0 6px;
    line-height: 1.6;
  }

  .q-option-summary {
    font-size: 12px;
    line-height: 1.4;
    color: var(--text-secondary);
  }

  .q-option-tradeoffs {
    margin-top: 2px;
    font-size: 11.5px;
    line-height: 1.4;
    color: var(--warn-text);
    background: var(--warn-bg);
    border: 1px solid var(--warn-border);
    border-radius: 6px;
    padding: 4px 7px;
  }

  .q-tradeoff-tag {
    font-weight: 650;
    margin-right: 4px;
  }

  .q-note-wrap {
    display: flex;
  }

  .q-note {
    width: 100%;
    resize: vertical;
    min-height: 44px;
    padding: 6px 8px;
    font-size: 12px;
    border-radius: 7px;
    border: 1px solid var(--border-strong);
    background: var(--surface);
    color: var(--text);
  }

  .q-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 7px 11px;
    background: var(--surface-muted);
    border-top: 1px solid var(--border);
  }

  .q-nav,
  .q-actions {
    display: flex;
    align-items: center;
    gap: 6px;
  }

  .q-progress {
    font-size: 11px;
    color: var(--text-muted);
    font-variant-numeric: tabular-nums;
  }
</style>
