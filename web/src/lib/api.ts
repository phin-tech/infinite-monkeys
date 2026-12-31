import type { CheckboxItem, Issue } from "./types";

const TOKEN_STORAGE_KEY = "imk-token";
const SERVER_URL_STORAGE_KEY = "imk-server-url";
const DEFAULT_TAURI_SERVER_URL = "http://127.0.0.1:8088";
let embeddedLocalServerUrl: string | null = null;

export function isTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export async function initLocalServerUrl(): Promise<string> {
  if (!isTauri()) return "";
  try {
    const win = window as unknown as {
      __TAURI_INTERNALS__?: {
        invoke?: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
      };
    };
    const url = await win.__TAURI_INTERNALS__?.invoke?.<string | null>("local_server_url");
    if (url && url.trim()) {
      embeddedLocalServerUrl = url.trim().replace(/\/+$/, "");
      return embeddedLocalServerUrl;
    }
  } catch {
    // Fall back to default localhost URL if invoke fails.
  }
  return embeddedLocalServerUrl || DEFAULT_TAURI_SERVER_URL;
}

export function getLocalServerUrl(): string {
  return embeddedLocalServerUrl || DEFAULT_TAURI_SERVER_URL;
}

export function getServerUrl(): string {
  try {
    const saved = localStorage.getItem(SERVER_URL_STORAGE_KEY);
    if (saved && saved.trim()) {
      return saved.trim().replace(/\/+$/, "");
    }
  } catch {
    // Ignore storage errors (e.g. restricted browsing contexts).
  }
  return isTauri() ? getLocalServerUrl() : "";
}

export function setServerUrl(url: string): void {
  try {
    const trimmed = url.trim().replace(/\/+$/, "");
    if (trimmed) {
      localStorage.setItem(SERVER_URL_STORAGE_KEY, trimmed);
    } else {
      localStorage.removeItem(SERVER_URL_STORAGE_KEY);
    }
  } catch {
    // Ignore storage errors (e.g. restricted browsing contexts).
  }
}

export function getToken(): string {
  try {
    return sessionStorage.getItem(TOKEN_STORAGE_KEY) || "";
  } catch {
    return "";
  }
}

export function setToken(token: string): void {
  try {
    const trimmed = token.trim();
    if (trimmed) {
      sessionStorage.setItem(TOKEN_STORAGE_KEY, trimmed);
    } else {
      sessionStorage.removeItem(TOKEN_STORAGE_KEY);
    }
  } catch {
    // Ignore storage errors (e.g. restricted browsing contexts).
  }
}

export class ApiError extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.name = "ApiError";
    this.status = status;
  }
}

export async function api<T = unknown>(
  method: string,
  path: string,
  body?: unknown,
): Promise<T> {
  const headers: Record<string, string> = {
    "Content-Type": "application/json",
  };
  const token = getToken();
  // Send Authorization only when a token exists so cookie sessions aren't rejected first.
  if (token) {
    headers.Authorization = "Bearer " + token;
  }
  const base = getServerUrl().replace(/\/+$/, "");
  const response = await fetch(`${base}${path}`, {
    method,
    credentials: isTauri() ? "include" : "same-origin",
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (response.status === 204) {
    return null as T;
  }
  const data = await response.json().catch(() => ({}));
  if (!response.ok) {
    const message =
      data && typeof data === "object" && "error" in data && data.error
        ? String((data as { error: unknown }).error)
        : `${response.status} ${response.statusText}`;
    throw new ApiError(response.status, message);
  }
  return data as T;
}

export function formatCost(usd: number | null | undefined): string {
  const num = Number(usd || 0);
  if (!Number.isFinite(num) || num === 0) return "$0.00";
  if (num < 0.01) return "$" + num.toFixed(4);
  if (num < 1) return "$" + num.toFixed(3);
  return "$" + num.toFixed(2);
}

export function formatTokens(n: number | null | undefined): string {
  const num = Math.max(0, Number(n || 0));
  if (num >= 1_000_000) return (num / 1_000_000).toFixed(2) + "M";
  if (num >= 1_000) return (num / 1_000).toFixed(1) + "k";
  return String(num);
}

export function formatTime(ts: number | null | undefined): string {
  if (!ts) return "—";
  return new Date(ts * 1000).toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

export function leaseText(
  issue: Pick<Issue, "claimed_by" | "lease_until">,
  nowSec: number = Math.floor(Date.now() / 1000),
): string {
  if (!issue.claimed_by) return "unclaimed";
  const remaining = (issue.lease_until || 0) - nowSec;
  if (!issue.lease_until || remaining <= 0) {
    return `claimed by ${issue.claimed_by} · lease expired`;
  }
  if (remaining < 120) {
    const mins = Math.floor(remaining / 60);
    const secs = String(remaining % 60).padStart(2, "0");
    return `claimed by ${issue.claimed_by} · ${mins}:${secs} left`;
  }
  const minutes = Math.ceil(remaining / 60);
  return `claimed by ${issue.claimed_by} · ${minutes} min left`;
}

// Mirrors src/checklist.rs parsing rules.
export function parseCheckboxes(body: string | null | undefined): CheckboxItem[] {
  if (!body) return [];
  const lines = body.split(/\r?\n/);
  const boxes: CheckboxItem[] = [];
  for (const line of lines) {
    const trimmed = line.replace(/^[ \t]+/, "");
    const rest = trimmed.startsWith("- ")
      ? trimmed.slice(2)
      : trimmed.startsWith("* ")
        ? trimmed.slice(2)
        : null;
    if (!rest || rest[0] !== "[") continue;
    const mark = rest[1];
    if (rest[2] !== "]") continue;
    if (mark !== " " && mark !== "x" && mark !== "X") continue;
    const after = rest.slice(3);
    if (after.length > 0 && after[0] !== " " && after[0] !== "\t") continue;
    boxes.push({
      index: boxes.length + 1,
      ticked: mark === "x" || mark === "X",
      text: after.trim(),
    });
  }
  return boxes;
}
