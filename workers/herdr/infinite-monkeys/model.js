// Pure ES module for the Infinite Monkeys Herdr mod.
// Zero `herdr` or `gpui-kit` imports so `node --test model.test.mjs` runs anywhere.

export const DEFAULT_SERVER_URL = "http://127.0.0.1:8088";
export const ALL_PROFILES = "*";

export function selectAutoGrabCandidate(
  runs,
  {
    projects = [],
    profiles = [],
    liveTerminals = [],
    launchedByRunId = {},
    autoLaunching = {},
    autoPlanId = null,
    folderBase = "",
    profileFilter = ALL_PROFILES,
  } = {},
) {
  const list = Array.isArray(runs) ? runs : [];
  for (const r of list) {
    if (!r || r.status !== "queued") continue;
    if (launchedByRunId[r.id] || autoLaunching[r.id]) continue;
    if (isLiveTerminalForRun(r, liveTerminals)) continue;

    if (autoPlanId) {
      if (r.project_id !== autoPlanId) continue;
    } else {
      const proj = projects.find((p) => p && p.id === r.project_id);
      if (!proj?.repo || !folderBase) continue;
      const repoBase = proj.repo.replace(/\.git$/, "").split("/").filter(Boolean).pop() || "";
      if (repoBase.toLowerCase() !== folderBase.toLowerCase()) continue;
    }

    if (profileFilter && profileFilter !== ALL_PROFILES) {
      const resolved = findProfileForRun(r, profiles, projects);
      if (r.agent_name !== profileFilter && resolved?.id !== profileFilter) continue;
    }

    return r;
  }
  return null;
}

export function nextProfileFilter(current, profiles = []) {
  const ids = [
    ALL_PROFILES,
    ...(Array.isArray(profiles) ? profiles.map((p) => p?.id).filter(Boolean) : []),
  ];
  const idx = ids.indexOf(current);
  return ids[(idx + 1) % ids.length];
}

export function formatProfileFilterLabel(filter, profiles = []) {
  if (!filter || filter === ALL_PROFILES) return "All profiles";
  return profileLabel(filter, profiles);
}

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

export function parseCurlResponse(stdout) {
  const text = typeof stdout === "string" ? stdout : "";
  const idx = text.lastIndexOf("\n");
  const bodyText = idx >= 0 ? text.slice(0, idx) : "";
  const codeText = (idx >= 0 ? text.slice(idx + 1) : text).trim();
  const status = /^\d{3}$/.test(codeText) ? Number(codeText) : 0;
  let data = null;
  if (bodyText.trim()) {
    try {
      data = JSON.parse(bodyText);
    } catch {
      data = null;
    }
  }
  return { status, bodyText, data };
}

export function formatHttpError(status, data, bodyText = "", fallback = "Request failed") {
  const detail =
    (data && typeof data === "object" && (data.error || data.message)) ||
    (typeof bodyText === "string" && bodyText.trim()) ||
    fallback;
  return status ? `HTTP ${status}: ${detail}` : String(detail);
}

export function formatClaimConflict(runId, err) {
  const source = typeof err === "string" ? err : err?.message || "";
  const raw = String(source).replace(/^HTTP 409:\s*/i, "").trim();
  return raw
    ? `Already claimed (409 Conflict): ${raw}`
    : `Already claimed (409 Conflict): ${runId} is held by another machine.`;
}

export function isLiveTerminalForRun(run, liveTerminals) {
  const term = findTerminalForRun(run, liveTerminals);
  return term && term.state === "live" ? term : null;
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
  const agent = (profile?.agent || "").trim();
  const def = findAgentType(agent, agentTypes);
  if (!def) {
    throw new Error(
      `Unknown agent type "${agent || "unspecified"}". Define it on the server under Settings → Agent Types.`,
    );
  }
  const model = (profile?.model || "").trim();
  const permissionMode = (profile?.permission_mode || "ask").trim();
  const sandbox = (profile?.sandbox || "default").trim();
  const effort = (profile?.effort || "").trim();

  const flags = [];
  if (model && def.model_flag) flags.push(def.model_flag, model);
  if (permissionMode === "yolo" && Array.isArray(def.yolo_args)) {
    flags.push(...def.yolo_args);
  } else if (permissionMode === "auto_edit" && Array.isArray(def.auto_edit_args)) {
    flags.push(...def.auto_edit_args);
  } else if (permissionMode === "ask" && Array.isArray(def.ask_args)) {
    flags.push(...def.ask_args);
  }
  if (sandbox === "off" && Array.isArray(def.sandbox_off_args)) {
    flags.push(...def.sandbox_off_args);
  }
  if (
    (effort === "low" || effort === "medium" || effort === "high") &&
    def.effort_flag
  ) {
    flags.push(def.effort_flag, effort);
  }
  if (permissionMode === "yolo" && Array.isArray(def.mcp_approve_args)) {
    flags.push(...def.mcp_approve_args);
  }
  if (Array.isArray(def.extra_args)) {
    flags.push(...def.extra_args);
  }
  return flags;
}

export function isDefaultForRole(profile, role) {
  if (!profile || typeof profile !== "object") return false;
  if (Array.isArray(profile.default_roles) && profile.default_roles.includes(role)) {
    return true;
  }
  if (role === "plan_review" && profile.is_default_review) return true;
  if (role === "build" && profile.is_default_build) return true;
  return false;
}

export function groupRuns(runs) {
  const planReviews = [];
  const buildRuns = [];
  for (const run of Array.isArray(runs) ? runs : []) {
    if (run?.trigger_kind === "plan_review") {
      planReviews.push(run);
    } else {
      buildRuns.push(run);
    }
  }
  return { planReviews, buildRuns };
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
  } else if (run?.trigger_kind === "plan_build" && projectId) {
    if (run?.prompt) {
      parts.push(run.prompt);
    } else if (run?.issue_id) {
      parts.push(
        `Execute Infinite Monkeys build issue ${run.issue_id} for plan ${projectId} (run ${runId}).`,
      );
      parts.push(
        `Call \`show_issue\` and \`claim_issue\` for ${run.issue_id}, complete each step with \`complete_step\`, and finish with \`finish_run\`.`,
      );
    } else {
      parts.push(`Execute Infinite Monkeys build for plan ${projectId} (run ${runId}).`);
      parts.push(
        "Call `plan_status` and `next_step` to claim and execute the next ready work, then call `finish_run`.",
      );
    }
    parts.push(
      'Do not stop to ask for confirmation unless blocked on missing credentials or destructive ambiguity. Finish the task, tick acceptance-criteria checkboxes, call `complete_step`, and call `finish_run` with `outcome: "done"` or `"failed"`.',
    );
  } else {
    parts.push(run?.prompt || `Execute Infinite Monkeys run ${runId}.`);
  }
  return parts.join(" ");
}

export function resolveSpaceForProject(project, allSpaces = [], focusedSpaceId = null) {
  const spaceList = Array.isArray(allSpaces) ? allSpaces : [];
  const fallback =
    focusedSpaceId != null ? spaceList.find((s) => s && s.id === focusedSpaceId) ?? null : null;
  const rawRepo = typeof project?.repo === "string" ? project.repo.trim() : "";
  if (!rawRepo) return fallback;

  const cleaned = rawRepo.replace(/\.git$/i, "").replace(/\/+$/, "");
  if (!cleaned) return fallback;
  const segments = cleaned.split(/[/:]/).filter(Boolean);
  const repoName = segments.length >= 1 ? segments[segments.length - 1].toLowerCase() : "";
  const ownerRepo =
    segments.length >= 2
      ? `${segments[segments.length - 2]}/${segments[segments.length - 1]}`.toLowerCase()
      : null;

  const normalizeFolder = (space) =>
    typeof space?.folder === "string"
      ? space.folder.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase()
      : "";

  if (ownerRepo) {
    const exactMatch = spaceList.find((s) => {
      const folder = normalizeFolder(s);
      return folder === ownerRepo || folder.endsWith(`/${ownerRepo}`);
    });
    if (exactMatch) return exactMatch;
  }
  if (repoName) {
    const nameMatch = spaceList.find((s) => {
      const folder = normalizeFolder(s);
      return folder === repoName || folder.endsWith(`/${repoName}`);
    });
    if (nameMatch) return nameMatch;
  }
  return fallback;
}

export function buildHcLaunchArgs(run, profile, review = null, options = {}) {
  const agent = (profile?.agent || "").trim();
  const agentTypes = options.agentTypes ?? [];
  const def = findAgentType(agent, agentTypes);
  if (!def) {
    throw new Error(
      `Unknown agent type "${agent || "unspecified"}". Define it on the server under Settings → Agent Types.`,
    );
  }
  const subcommand = Array.isArray(def.subcommand) ? def.subcommand : [];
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
  if (run?.trigger_kind) {
    args.push("--label", `monkeys.trigger_kind=${run.trigger_kind}`);
  }
  if (run?.issue_id) {
    args.push("--label", `monkeys.issue_id=${run.issue_id}`);
  }
  if (options.cwd) {
    args.push("--cwd", options.cwd);
  }
  if (options.machine) {
    args.push("--on", options.machine);
  }
  args.push("--", def.bin || agent, ...subcommand, ...flags);
  const promptFlag =
    run?.trigger_kind === "plan_build"
      ? def.print_prompt_flag || def.prompt_flag
      : def.prompt_flag;
  if (promptFlag) {
    args.push(promptFlag, prompt);
  } else {
    args.push(prompt);
  }
  return args;
}

export function findProfileForRun(run, profiles, projects = []) {
  if (!run || !Array.isArray(profiles) || profiles.length === 0) return null;
  const exact = profiles.find((p) => p.id === run.agent_name);
  if (exact) return exact;

  const project = Array.isArray(projects)
    ? projects.find((proj) => proj && proj.id === run.project_id) ?? null
    : null;

  if (run.trigger_kind === "plan_build") {
    if (project?.build_agent) {
      const assigned = profiles.find((p) => p.id === project.build_agent);
      if (assigned) return assigned;
    }
    return (
      profiles.find(
        (p) => p.plugin_id && p.plugin_id === run.agent_name && isDefaultForRole(p, "build"),
      ) ??
      profiles.find((p) => isDefaultForRole(p, "build")) ??
      profiles.find((p) => isDefaultForRole(p, "plan_review")) ??
      profiles[0] ??
      null
    );
  }

  if (run.trigger_kind === "plan_review") {
    if (project?.review_agent) {
      const assigned = profiles.find((p) => p.id === project.review_agent);
      if (assigned) return assigned;
    }
    return (
      profiles.find(
        (p) => p.plugin_id && p.plugin_id === run.agent_name && isDefaultForRole(p, "plan_review"),
      ) ??
      profiles.find((p) => isDefaultForRole(p, "plan_review")) ??
      profiles[0] ??
      null
    );
  }

  return profiles.find((p) => isDefaultForRole(p, "plan_review")) ?? profiles[0] ?? null;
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
    case "plan_build":
      return "Build";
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
  const profile = findProfileForRun(run, profiles, projects);
  const title = project ? project.name : run?.project_id || run?.id || "Run";
  const who = profile ? profile.label : run?.agent_name || "agent";
  const subtitle =
    run?.trigger_kind === "plan_build" && run?.issue_id
      ? `${triggerLabel(run.trigger_kind)} · ${run.issue_id} · ${who}`
      : `${triggerLabel(run?.trigger_kind)} · ${who}`;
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
  const defaultProfile =
    profiles.find((p) => isDefaultForRole(p, "plan_review")) ?? profiles[0] ?? null;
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
        build_agent: "PRF-CODEX",
        counts: { ready: 2, in_progress: 1, blocked: 0, done: 4 },
      },
      {
        id: "PRJ-DEMO2",
        name: "Remote plugin-worker TLS",
        approval_status: "approved",
        spec_version: 1,
        review_agent: "PRF-CLAUDE",
        build_agent: "PRF-CODEX",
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
      {
        id: "RUN-DEMO3",
        project_id: "PRJ-DEMO2",
        issue_id: "ISS-DEMO1",
        agent_name: "PRF-CODEX",
        trigger_kind: "plan_build",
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
        is_default_build: false,
        default_roles: ["plan_review"],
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
        is_default_build: true,
        default_roles: ["build"],
      },
    ],
    plugins: [
      { id: "herdr", name: "Herdr Agent (hc)", hooks: ["plan_review", "plan_build"] },
    ],
  };
}

export function buildWorkerHeartbeat(allSpaces, runs, workerName = "herdr-local") {
  const spaceList = Array.isArray(allSpaces) ? allSpaces : [];
  const seen = new Set();
  const repos = [];
  for (const space of spaceList) {
    const raw = typeof space?.folder === "string" ? space.folder.trim() : "";
    if (!raw) continue;
    const segments = raw.replace(/\\/g, "/").replace(/\/+$/, "").split("/").filter(Boolean);
    if (segments.length === 0) continue;
    const repo =
      segments.length >= 2
        ? `${segments[segments.length - 2]}/${segments[segments.length - 1]}`
        : segments[0];
    if (!seen.has(repo)) {
      seen.add(repo);
      repos.push(repo);
    }
  }
  const runList = Array.isArray(runs) ? runs : [];
  const status = runList.some((r) => r?.status === "running") ? "busy" : "online";
  const name =
    typeof workerName === "string" && workerName.trim() ? workerName.trim() : "herdr-local";
  return { name, kind: "herdr", repos, status };
}

export function stalledReason(run, matchedTerm = null, nowSec = Math.floor(Date.now() / 1000)) {
  if (!run || run.status !== "running") return null;
  if (matchedTerm && matchedTerm.state === "finished" && matchedTerm.exit_code !== 0) {
    return `terminal exited (${matchedTerm.exit_code ?? "?"})`;
  }
  if (run.lease_until && run.lease_until <= nowSec) {
    return "lease expired";
  }
  if (matchedTerm && matchedTerm.state === "live" && matchedTerm.status === "idle") {
    return "terminal idle";
  }
  return null;
}

export function milestoneBranchName(milestone, defaultBranch = "main") {
  if (milestone && typeof milestone.branch === "string" && milestone.branch.trim()) {
    return milestone.branch.trim();
  }
  if (milestone && typeof milestone.id === "string" && milestone.id.trim()) {
    return `milestone/${milestone.id.trim()}`;
  }
  return defaultBranch;
}

export function buildMergeResultRequest(status, error = null) {
  const normalized = String(status || "").trim().toLowerCase();
  if (!["clean", "conflict", "test_failed"].includes(normalized)) {
    throw new Error(`Invalid merge status '${status}': expected clean, conflict, or test_failed`);
  }
  const payload = { status: normalized };
  if (error) payload.error = String(error);
  return payload;
}
