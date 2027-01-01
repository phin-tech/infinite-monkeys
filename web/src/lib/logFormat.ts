function fmtTokens(n: number): string {
  if (n >= 1000) return `${(n / 1000).toFixed(1)}k`;
  return String(n);
}

function fmtDuration(secs: unknown): string {
  if (typeof secs !== "number" || !Number.isFinite(secs)) return "";
  if (secs < 10) return `${secs.toFixed(1)}s`;
  return `${Math.round(secs)}s`;
}

function shortPath(p: string): string {
  const parts = p.split("/").filter(Boolean);
  if (parts.length <= 3) return p;
  return `…/${parts.slice(-3).join("/")}`;
}

function truncate(s: string, max: number): string {
  const oneLine = s.replace(/\s+/g, " ").trim();
  return oneLine.length > max ? `${oneLine.slice(0, max - 1)}…` : oneLine;
}

/**
 * Formats an `agy --output-format stream-json` NDJSON line into a concise
 * human-readable log line. Non-JSON or unrecognized lines are returned as-is.
 */
export function formatRunLogLine(raw: string): string {
  const prefixMatch = raw.match(/^(\[RUN-[^\]]+\]\s*)(.*)$/);
  const prefix = prefixMatch ? prefixMatch[1] : "";
  const body = (prefixMatch ? prefixMatch[2] : raw).trim();

  if (!body.startsWith("{") || !body.endsWith("}")) {
    return raw;
  }

  let parsed: Record<string, unknown>;
  try {
    parsed = JSON.parse(body) as Record<string, unknown>;
  } catch {
    return raw;
  }

  if (parsed.event === "step_update" && parsed.step_update && typeof parsed.step_update === "object") {
    const su = parsed.step_update as Record<string, unknown>;
    const state = typeof su.state === "string" ? su.state : "";
    const stepType = typeof su.step_type === "string" ? su.step_type : "";
    const dur = fmtDuration(su.duration_seconds);

    if (stepType === "tool") {
      const toolName = typeof su.tool_name === "string" ? su.tool_name : "tool";
      const toolInfo =
        su.tool_info && typeof su.tool_info === "object"
          ? (su.tool_info as Record<string, unknown>)
          : null;
      const params =
        toolInfo?.parameters && typeof toolInfo.parameters === "object"
          ? (toolInfo.parameters as Record<string, unknown>)
          : null;

      let detail = "";
      if (params) {
        if (typeof params.CommandLine === "string" && params.CommandLine.trim()) {
          detail = `: ${truncate(params.CommandLine, 96)}`;
        } else if (typeof params.Path === "string" && params.Path.trim()) {
          const range =
            typeof params.StartLine === "number" && typeof params.EndLine === "number"
              ? `:${params.StartLine}-${params.EndLine}`
              : "";
          detail = ` ${shortPath(params.Path)}${range}`;
        }
      }

      if (state === "ACTIVE") {
        return `${prefix}▸ ${toolName}${detail}`;
      }
      if (state === "DONE") {
        const durPart = dur ? ` (${dur})` : "";
        let outHint = "";
        if (typeof toolInfo?.output === "string" && toolInfo.output.trim()) {
          const firstLine = toolInfo.output.trim().split(/\r?\n/)[0] ?? "";
          if (/error|failed|exit status: [1-9]|conflict/i.test(firstLine)) {
            outHint = ` — ${truncate(firstLine, 80)}`;
          }
        }
        return `${prefix}✓ ${toolName}${detail}${durPart}${outHint}`;
      }
    }

    if (stepType === "agent_response") {
      if (state === "ACTIVE") {
        return `${prefix}◆ thinking…`;
      }
      if (state === "DONE") {
        const usage =
          su.usage && typeof su.usage === "object"
            ? (su.usage as Record<string, unknown>)
            : null;
        const parts: string[] = [];
        if (dur) parts.push(dur);
        if (usage) {
          const inp = typeof usage.input_tokens === "number" ? usage.input_tokens : 0;
          const out = typeof usage.output_tokens === "number" ? usage.output_tokens : 0;
          const cache = typeof usage.cache_read_tokens === "number" ? usage.cache_read_tokens : 0;
          if (inp > 0 || out > 0) {
            parts.push(`${fmtTokens(inp)} in / ${fmtTokens(out)} out`);
          }
          if (cache > 0) {
            parts.push(`${fmtTokens(cache)} cached`);
          }
        }
        const meta = parts.length > 0 ? ` (${parts.join(" · ")})` : "";
        return `${prefix}◆ agent response${meta}`;
      }
    }
  }

  return raw;
}
