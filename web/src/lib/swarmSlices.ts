import type { SwarmSliceInput } from "./types";

export interface ProposedSwarmSlice extends SwarmSliceInput {
  rationale?: string;
}

export type SwarmSliceSegment =
  | { kind: "markdown"; text: string }
  | { kind: "swarm_slices"; slices: ProposedSwarmSlice[] }
  | { kind: "swarm_slices_error"; raw: string; error: string };

function sanitizeKey(raw: string, fallbackIndex: number): string {
  const cleaned = raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9._-]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return cleaned || `slice-${fallbackIndex + 1}`;
}

function normalizeSlicesPayload(raw: unknown): ProposedSwarmSlice[] | null {
  const list = Array.isArray(raw)
    ? raw
    : raw && typeof raw === "object" && Array.isArray((raw as Record<string, unknown>).slices)
      ? ((raw as Record<string, unknown>).slices as unknown[])
      : null;
  if (!list || list.length === 0) return null;

  const out: ProposedSwarmSlice[] = [];
  const seen = new Set<string>();
  for (let i = 0; i < list.length; i++) {
    const item = list[i];
    if (!item || typeof item !== "object") continue;
    const obj = item as Record<string, unknown>;
    const title = typeof obj.title === "string" ? obj.title.trim() : "";
    const prompt = typeof obj.prompt === "string" ? obj.prompt.trim() : "";
    if (!title || !prompt) continue;
    let key = sanitizeKey(typeof obj.key === "string" ? obj.key : title, i);
    if (seen.has(key)) {
      key = `${key}-${i + 1}`;
    }
    seen.add(key);
    const rationale =
      typeof obj.rationale === "string" && obj.rationale.trim()
        ? obj.rationale.trim()
        : typeof obj.tradeoffs === "string" && obj.tradeoffs.trim()
          ? obj.tradeoffs.trim()
          : undefined;
    const agent =
      typeof obj.agent === "string" && obj.agent.trim() ? obj.agent.trim() : null;
    out.push({ key, title, prompt, agent, rationale });
  }
  return out.length > 0 ? out : null;
}

const SWARM_FENCE_RE = /```swarm-slices[ \t]*\r?\n([\s\S]*?)```/gi;

export function splitAgentSwarmSlices(text: string): SwarmSliceSegment[] {
  if (!text || !text.includes("```")) {
    return [{ kind: "markdown", text }];
  }

  const segments: SwarmSliceSegment[] = [];
  let cursor = 0;
  let match: RegExpExecArray | null;
  SWARM_FENCE_RE.lastIndex = 0;

  while ((match = SWARM_FENCE_RE.exec(text)) !== null) {
    const body = match[1].trim();
    let parsed: ProposedSwarmSlice[] | null = null;
    let parseError: string | null = null;
    try {
      const json = JSON.parse(body);
      parsed = normalizeSlicesPayload(json);
      if (!parsed) {
        parseError =
          'Expected a JSON object with a non-empty "slices" array of { key, title, prompt } items.';
      }
    } catch (err) {
      parseError = err instanceof Error ? err.message : String(err);
    }
    const before = text.slice(cursor, match.index).trim();
    if (before) {
      segments.push({ kind: "markdown", text: before });
    }
    if (parsed) {
      segments.push({ kind: "swarm_slices", slices: parsed });
    } else {
      segments.push({
        kind: "swarm_slices_error",
        raw: body,
        error: parseError ?? "Invalid swarm-slices JSON.",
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
