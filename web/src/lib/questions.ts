export interface QuestionOption {
  label: string;
  summary?: string;
  tradeoffs?: string;
  recommended?: boolean;
}

export interface AgentQuestion {
  id: string;
  title?: string;
  question: string;
  context?: string;
  multiSelect: boolean;
  options: QuestionOption[];
}

export interface QuestionAnswer {
  selected: string[];
  note: string;
}

export type AgentMessageSegment =
  | { kind: "markdown"; text: string }
  | { kind: "questions"; questions: AgentQuestion[] }
  | { kind: "questions_error"; raw: string; error: string };

function normalizeOption(raw: unknown): QuestionOption | null {
  if (typeof raw === "string") {
    const trimmed = raw.trim();
    if (!trimmed) return null;
    const recommended = /\(recommended\)/i.test(trimmed);
    return {
      label: trimmed.replace(/\s*\(recommended\)\s*/i, "").trim() || trimmed,
      recommended,
    };
  }
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  const rawLabel = typeof obj.label === "string" ? obj.label.trim() : "";
  if (!rawLabel) return null;
  const recommended =
    Boolean(obj.recommended) || /\(recommended\)/i.test(rawLabel);
  const label = rawLabel.replace(/\s*\(recommended\)\s*/i, "").trim() || rawLabel;
  const summary =
    typeof obj.summary === "string" && obj.summary.trim()
      ? obj.summary.trim()
      : typeof obj.description === "string" && obj.description.trim()
        ? obj.description.trim()
        : undefined;

  let tradeoffs: string | undefined;
  if (typeof obj.tradeoffs === "string" && obj.tradeoffs.trim()) {
    tradeoffs = obj.tradeoffs.trim();
  } else if (typeof obj.tradeoff === "string" && obj.tradeoff.trim()) {
    tradeoffs = obj.tradeoff.trim();
  } else {
    const pros = typeof obj.pros === "string" && obj.pros.trim() ? `Pros: ${obj.pros.trim()}` : "";
    const cons = typeof obj.cons === "string" && obj.cons.trim() ? `Cons: ${obj.cons.trim()}` : "";
    const combined = [pros, cons].filter(Boolean).join(" · ");
    if (combined) tradeoffs = combined;
  }

  return { label, summary, tradeoffs, recommended };
}

function normalizeQuestionsPayload(raw: unknown): AgentQuestion[] | null {
  const list = Array.isArray(raw)
    ? raw
    : raw && typeof raw === "object" && Array.isArray((raw as Record<string, unknown>).questions)
      ? ((raw as Record<string, unknown>).questions as unknown[])
      : null;
  if (!list || list.length === 0) return null;

  const out: AgentQuestion[] = [];
  for (let i = 0; i < list.length; i++) {
    const item = list[i];
    if (!item || typeof item !== "object") continue;
    const obj = item as Record<string, unknown>;
    const question = typeof obj.question === "string" ? obj.question.trim() : "";
    if (!question) continue;
    const id =
      typeof obj.id === "string" && obj.id.trim() ? obj.id.trim() : `q-${i + 1}`;
    const title =
      typeof obj.title === "string" && obj.title.trim() ? obj.title.trim() : undefined;
    const context =
      typeof obj.context === "string" && obj.context.trim()
        ? obj.context.trim()
        : undefined;
    const multiSelect = Boolean(obj.multiSelect ?? obj.multi_select);
    const rawOptions = Array.isArray(obj.options) ? obj.options : [];
    const options = rawOptions
      .map(normalizeOption)
      .filter((o): o is QuestionOption => o !== null);

    out.push({ id, title, question, context, multiSelect, options });
  }
  return out.length > 0 ? out : null;
}

const QUESTIONS_FENCE_RE = /```questions[ \t]*\r?\n([\s\S]*?)```/gi;

/**
 * Splits an agent markdown message into prose segments and parsed `questions`
 * carousel blocks. Invalid or incomplete JSON blocks are left as markdown.
 */
export function splitAgentQuestions(text: string): AgentMessageSegment[] {
  if (!text || !text.includes("```")) {
    return [{ kind: "markdown", text }];
  }

  const segments: AgentMessageSegment[] = [];
  let cursor = 0;
  let match: RegExpExecArray | null;
  QUESTIONS_FENCE_RE.lastIndex = 0;

  while ((match = QUESTIONS_FENCE_RE.exec(text)) !== null) {
    const body = match[1].trim();
    let parsed: AgentQuestion[] | null = null;
    let parseError: string | null = null;
    try {
      const json = JSON.parse(body);
      parsed = normalizeQuestionsPayload(json);
      if (!parsed) {
        parseError = 'Expected a JSON object with a non-empty "questions" array of { question, options } items.';
      }
    } catch (err) {
      parseError = err instanceof Error ? err.message : String(err);
    }
    const before = text.slice(cursor, match.index).trim();
    if (before) {
      segments.push({ kind: "markdown", text: before });
    }
    if (parsed) {
      segments.push({ kind: "questions", questions: parsed });
    } else {
      segments.push({
        kind: "questions_error",
        raw: body,
        error: parseError ?? "Invalid questions JSON.",
      });
    }
    cursor = match.index + match[0].length;
  }

  if (segments.length === 0) {
    return [{ kind: "markdown", text }];
  }

  const after = text.slice(cursor).trim();
  if (after) {
    segments.push({ kind: "markdown", text: after });
  }
  return segments;
}

export function formatQuestionAnswers(
  questions: AgentQuestion[],
  answers: Record<string, QuestionAnswer>,
): string {
  const lines: string[] = ["My answers to your questions:"];
  for (let i = 0; i < questions.length; i++) {
    const q = questions[i];
    const ans = answers[q.id];
    const selected = ans?.selected ?? [];
    const note = ans?.note?.trim() ?? "";
    if (selected.length === 0 && !note) continue;
    const heading = q.title ? `${q.title} — ${q.question}` : q.question;
    const parts: string[] = [];
    if (selected.length > 0) {
      parts.push(selected.join(", "));
    }
    if (note) {
      parts.push(selected.length > 0 ? `Note: ${note}` : note);
    }
    lines.push(`${i + 1}. **${heading}**\n   ${parts.join(" — ")}`);
  }
  return lines.join("\n\n");
}
