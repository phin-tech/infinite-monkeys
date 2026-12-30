// Pure ES module for the Infinite Monkeys Herdr mod.
// Zero `herdr` or `gpui-kit` imports so `node --test model.test.mjs` runs anywhere.

export const DEFAULT_SERVER_URL = "http://127.0.0.1:8088";

export function findModBlockId(node, modName) {
  if (!node || typeof node !== "object") return null;
  if (node.content?.mod === modName && typeof node.id === "string") return node.id;
  for (const child of node.children ?? []) {
    const hit = findModBlockId(child, modName);
    if (hit) return hit;
  }
  return node.root ? findModBlockId(node.root, modName) : null;
}

export function normalizeServerUrl(raw) {
  const value = typeof raw === "string" ? raw.trim() : "";
  return (value || DEFAULT_SERVER_URL).replace(/\/+$/, "");
}

export function approvalLabel(status) {
  switch (status) {
    case "approved":
      return "Approved";
    case "changes_requested":
      return "Changes requested";
    default:
      return "Draft";
  }
}

export function formatProfileBadge(profile) {
  if (!profile || typeof profile !== "object") return "Unassigned";
  const parts = [profile.label || profile.agent || profile.id];
  if (profile.model) parts.push(profile.model);
  if (profile.permission_mode === "yolo") parts.push("YOLO");
  else if (profile.permission_mode === "auto_edit") parts.push("auto-edit");
  if (profile.sandbox === "off") parts.push("no-sandbox");
  return parts.join(" · ");
}

export function isRiskyProfile(profile) {
  if (!profile || typeof profile !== "object") return false;
  return profile.permission_mode === "yolo" || profile.sandbox === "off";
}

export function buildReviewRequest({ status, note, baseSpecVersion }) {
  const body = { status };
  if (typeof note === "string" && note.trim()) body.note = note.trim();
  if (typeof baseSpecVersion === "number") body.base_spec_version = baseSpecVersion;
  return body;
}

export function createInitialState(serverUrl = DEFAULT_SERVER_URL) {
  return {
    serverUrl: normalizeServerUrl(serverUrl),
    projects: [],
    runs: [],
    profiles: [],
    plugins: [],
    selectedProjectId: null,
    selectedProfileId: null,
    error: null,
    notice: null,
    lastUpdatedAt: null,
    pollSeq: 0,
    mutationSeq: 0,
  };
}

export function applySnapshot(state, snapshot, { seq, startedAtMutation, now = Date.now() }) {
  if (seq !== state.pollSeq || startedAtMutation !== state.mutationSeq) {
    return state;
  }
  const projects = Array.isArray(snapshot?.projects) ? snapshot.projects : [];
  const runs = Array.isArray(snapshot?.runs) ? snapshot.runs : [];
  const profiles = Array.isArray(snapshot?.profiles) ? snapshot.profiles : [];
  const plugins = Array.isArray(snapshot?.plugins) ? snapshot.plugins : [];

  const stillHasProject = projects.some((p) => p.id === state.selectedProjectId);
  const selectedProjectId = stillHasProject
    ? state.selectedProjectId
    : projects[0]?.id ?? null;

  const stillHasProfile = profiles.some((p) => p.id === state.selectedProfileId);
  const defaultProfile = profiles.find((p) => p.is_default_review) ?? profiles[0] ?? null;
  const selectedProfileId = stillHasProfile
    ? state.selectedProfileId
    : defaultProfile?.id ?? null;

  return {
    ...state,
    projects,
    runs,
    profiles,
    plugins,
    selectedProjectId,
    selectedProfileId,
    error: null,
    lastUpdatedAt: now,
  };
}

export function summarizeCounts(projects, runs) {
  const queued = runs.filter((r) => r.status === "queued").length;
  const running = runs.filter((r) => r.status === "running").length;
  const waitingReview = projects.filter(
    (p) => p.approval_status !== "approved" && !p.archived_at,
  ).length;
  return {
    plans: projects.filter((p) => !p.archived_at).length,
    waitingReview,
    queued,
    running,
  };
}

export function demoSnapshot() {
  return {
    projects: [
      {
        id: "PRJ-DEMO1",
        name: "Spec review & plugin runner",
        approval_status: "changes_requested",
        spec_version: 3,
        review_agent: "PRF-CLAUDE",
        counts: { ready: 2, in_progress: 1, blocked: 0, done: 4 },
      },
      {
        id: "PRJ-DEMO2",
        name: "Remote plugin-worker TLS",
        approval_status: "approved",
        spec_version: 1,
        review_agent: "PRF-CODEX",
        counts: { ready: 1, in_progress: 0, blocked: 1, done: 2 },
      },
    ],
    runs: [
      {
        id: "RUN-DEMO1",
        project_id: "PRJ-DEMO1",
        agent_name: "PRF-CLAUDE",
        trigger_kind: "plan_review",
        status: "running",
      },
      {
        id: "RUN-DEMO2",
        project_id: "PRJ-DEMO2",
        agent_name: "PRF-CODEX",
        trigger_kind: "cron",
        status: "queued",
      },
    ],
    profiles: [
      {
        id: "PRF-CLAUDE",
        label: "Claude Opus (Herdr)",
        plugin_id: "herdr",
        agent: "claude",
        model: "claude-opus-4-6",
        permission_mode: "auto_edit",
        sandbox: "default",
        effort: "high",
        is_default_review: true,
      },
      {
        id: "PRF-CODEX",
        label: "Codex YOLO (Herdr)",
        plugin_id: "herdr",
        agent: "codex",
        model: "o3",
        permission_mode: "yolo",
        sandbox: "off",
        effort: null,
        is_default_review: false,
      },
    ],
    plugins: [
      { id: "herdr", name: "Herdr Agent (hc)", hooks: ["plan_review"] },
    ],
  };
}
