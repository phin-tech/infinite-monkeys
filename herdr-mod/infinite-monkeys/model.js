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

export function findAgentType(agentId, agentTypes = []) {
  if (!agentId || !Array.isArray(agentTypes)) return null;
  return agentTypes.find((t) => t && t.id === agentId) ?? null;
}

export function agentCliFlags(profile, agentTypes = []) {
  const agent = (profile?.agent || "claude").trim();
  const model = (profile?.model || "").trim();
  const permissionMode = (profile?.permission_mode || "ask").trim();
  const sandbox = (profile?.sandbox || "default").trim();
  const effort = (profile?.effort || "").trim();

  const custom = findAgentType(agent, agentTypes);
  if (custom) {
    const flags = [];
    if (model && custom.model_flag) flags.push(custom.model_flag, model);
    if (permissionMode === "yolo" && Array.isArray(custom.yolo_args)) {
      flags.push(...custom.yolo_args);
    } else if (permissionMode === "auto_edit" && Array.isArray(custom.auto_edit_args)) {
      flags.push(...custom.auto_edit_args);
    } else if (permissionMode === "ask" && Array.isArray(custom.ask_args)) {
      flags.push(...custom.ask_args);
    }
    if (sandbox === "off" && Array.isArray(custom.sandbox_off_args)) {
      flags.push(...custom.sandbox_off_args);
    }
    if (
      (effort === "low" || effort === "medium" || effort === "high") &&
      custom.effort_flag
    ) {
      flags.push(custom.effort_flag, effort);
    }
    if (permissionMode === "yolo" && Array.isArray(custom.mcp_approve_args)) {
      flags.push(...custom.mcp_approve_args);
    }
    if (Array.isArray(custom.extra_args)) {
      flags.push(...custom.extra_args);
    }
    return flags;
  }

  const flags = [];
  if (model) flags.push("--model", model);

  if (agent === "claude") {
    if (permissionMode === "yolo") flags.push("--dangerously-skip-permissions");
    else if (permissionMode === "auto_edit") flags.push("--permission-mode", "acceptEdits");
    if (effort === "low" || effort === "medium" || effort === "high") {
      flags.push("--effort", effort);
    }
  } else if (agent === "codex") {
    if (permissionMode === "yolo") flags.push("--dangerously-bypass-approvals-and-sandbox");
    else if (permissionMode === "auto_edit") flags.push("--full-auto");
    if (sandbox === "off" && permissionMode !== "yolo") {
      flags.push("--sandbox", "danger-full-access");
    }
  } else if (agent === "gemini") {
    if (permissionMode === "yolo") flags.push("--yolo");
    else if (permissionMode === "auto_edit") flags.push("--approval-mode", "auto_edit");
  } else if (agent === "opencode") {
    if (permissionMode === "yolo" || permissionMode === "auto_edit") flags.push("--auto");
    if (effort === "low" || effort === "medium" || effort === "high") {
      flags.push("--variant", effort);
    }
  } else if (agent === "agy") {
    if (permissionMode === "yolo") flags.push("--dangerously-skip-permissions");
    else if (permissionMode === "auto_edit") flags.push("--mode", "accept-edits");
    if (effort === "low" || effort === "medium" || effort === "high") {
      flags.push("--effort", effort);
    }
  } else if (agent === "pi") {
    if (permissionMode === "ask") flags.push("--no-approve");
    if (effort === "low" || effort === "medium" || effort === "high") {
      flags.push("--thinking", effort);
    }
  } else if (agent === "omp") {
    if (permissionMode === "yolo") flags.push("--approval-mode", "yolo");
    else if (permissionMode === "auto_edit") flags.push("--approval-mode", "write");
    else flags.push("--approval-mode", "always-ask");
    if (effort === "low" || effort === "medium" || effort === "high") {
      flags.push("--thinking", effort);
    }
  } else if (agent === "cursor-agent") {
    if (permissionMode === "yolo") flags.push("--yolo");
    else if (permissionMode === "auto_edit") flags.push("--trust");
    if (sandbox === "off") flags.push("--sandbox", "disabled");
  }
  return flags;
}

export function buildAgentPrompt(run, review) {
  const projectId = run?.project_id || review?.project_id || "";
  const runId = run?.id || "";
  const parts = [];
  if (run?.trigger_kind === "plan_review" && projectId) {
    const ver = review?.spec_version ?? "?";
    parts.push(
      `Review and revise Infinite Monkeys plan ${projectId} (spec v${ver}, run ${runId}).`,
    );
    parts.push("Call `get_plan_review` to inspect the latest spec, diff, and inline comments.");
    if (review?.approval_note) {
      parts.push(`Reviewer summary: ${review.approval_note}`);
    }
    const openComments = (review?.comments ?? []).filter((c) => c.status !== "resolved");
    if (openComments.length > 0) {
      parts.push(`There are ${openComments.length} open inline spec comment(s) to address.`);
    }
    parts.push(
      "When finished, update the spec with `submit_plan_spec` and resolve addressed comments with `resolve_spec_comment`.",
    );
  } else {
    parts.push(run?.prompt || `Execute Infinite Monkeys run ${runId}.`);
  }
  return parts.join(" ");
}

export function buildHcLaunchArgs(run, profile, review = null, options = {}) {
  const agent = (profile?.agent || "claude").trim();
  const agentTypes = options.agentTypes ?? [];
  const custom = findAgentType(agent, agentTypes);
  const bin = custom?.bin || agent;
  const subcommand = Array.isArray(custom?.subcommand) ? custom.subcommand : [];
  const flags = agentCliFlags(profile, agentTypes);
  const prompt = buildAgentPrompt(run, review);
  const args = [
    "run",
    "--bg",
    "--outlive-parent",
    "--json",
    "--label",
    `monkeys.run_id=${run?.id || ""}`,
    "--label",
    `monkeys.agent=${agent}`,
  ];
  if (run?.project_id) {
    args.push("--label", `monkeys.project_id=${run.project_id}`);
  }
  if (options.cwd) {
    args.push("--cwd", options.cwd);
  }
  if (options.machine) {
    args.push("--on", options.machine);
  }
  if (custom) {
    args.push("--", bin, ...subcommand, ...flags);
    if (custom.prompt_flag) {
      args.push(custom.prompt_flag, prompt);
    } else {
      args.push(prompt);
    }
  } else if (agent === "opencode") {
    args.push("--", agent, "run", ...flags, prompt);
  } else if (agent === "agy") {
    args.push("--", agent, ...flags, "-i", prompt);
  } else {
    args.push("--", agent, ...flags, prompt);
  }
  return args;
}

export function findProfileForRun(run, profiles) {
  if (!run || !Array.isArray(profiles) || profiles.length === 0) return null;
  return (
    profiles.find((p) => p.id === run.agent_name) ??
    profiles.find((p) => p.plugin_id && p.plugin_id === run.agent_name && p.is_default_review) ??
    profiles.find((p) => p.is_default_review) ??
    profiles[0] ??
    null
  );
}

export function findTerminalForRun(run, liveTerminals) {
  if (!run || !Array.isArray(liveTerminals)) return null;
  const matches = liveTerminals.filter(
    (t) => t && t.labels && t.labels["monkeys.run_id"] === run.id,
  );
  return matches.find((t) => t.state === "live") ?? matches[0] ?? null;
}

export function profileLabel(idOrName, profiles) {
  if (!idOrName) return "unassigned";
  const found = (profiles ?? []).find((p) => p.id === idOrName);
  return found ? found.label : idOrName;
}

export function triggerLabel(kind) {
  switch (kind) {
    case "plan_review":
      return "Plan review";
    case "cron":
      return "Scheduled";
    case "state_transition":
      return "State trigger";
    case "plan_approved":
      return "Plan approved";
    case "comment_created":
      return "Comment";
    case "workflow":
      return "Workflow";
    default:
      return kind || "Run";
  }
}

export function truncateLine(text, max = 96) {
  if (typeof text !== "string") return "";
  const oneLine = text.replace(/\s+/g, " ").trim();
  if (oneLine.length <= max) return oneLine;
  return `${oneLine.slice(0, max - 1)}…`;
}

export function describeRun(run, projects, profiles) {
  const project = (projects ?? []).find((p) => p.id === run?.project_id) ?? null;
  const profile = findProfileForRun(run, profiles);
  const title = project ? project.name : run?.project_id || run?.id || "Run";
  const who = profile ? profile.label : run?.agent_name || "agent";
  const subtitle = `${triggerLabel(run?.trigger_kind)} · ${who}`;
  const detail =
    run?.status === "failed" && run?.error
      ? truncateLine(run.error, 110)
      : truncateLine(run?.prompt, 110);
  return { title, subtitle, detail };
}

export function createInitialState(serverUrl = DEFAULT_SERVER_URL) {
  return {
    serverUrl: normalizeServerUrl(serverUrl),
    projects: [],
    runs: [],
    profiles: [],
    plugins: [],
    agentTypes: [],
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
  const agentTypes = Array.isArray(snapshot?.agentTypes) ? snapshot.agentTypes : [];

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
    agentTypes,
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
