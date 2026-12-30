import assert from "node:assert/strict";
import test from "node:test";
import {
  agentCliFlags,
  applySnapshot,
  approvalLabel,
  buildAgentPrompt,
  buildHcLaunchArgs,
  buildReviewRequest,
  createInitialState,
  demoSnapshot,
  describeRun,
  findModBlockId,
  findProfileForRun,
  findTerminalForRun,
  formatProfileBadge,
  groupRuns,
  isDefaultForRole,
  isRiskyProfile,
  normalizeServerUrl,
  profileLabel,
  summarizeCounts,
} from "./model.js";

test("normalizeServerUrl trims trailing slashes and falls back to loopback", () => {
  assert.equal(normalizeServerUrl("http://127.0.0.1:8088///"), "http://127.0.0.1:8088");
  assert.equal(normalizeServerUrl(""), "http://127.0.0.1:8088");
});

test("applySnapshot fences stale polls and preserves selections", () => {
  let state = createInitialState();
  state.pollSeq = 2;
  state.mutationSeq = 1;

  const snap = demoSnapshot();
  // Stale poll is dropped.
  const dropped = applySnapshot(state, snap, { seq: 1, startedAtMutation: 1 });
  assert.equal(dropped.projects.length, 0);

  // Stale mutation fence is dropped.
  const droppedMut = applySnapshot(state, snap, { seq: 2, startedAtMutation: 0 });
  assert.equal(droppedMut.projects.length, 0);

  // Current poll applies and picks default review profile.
  const next = applySnapshot(state, snap, { seq: 2, startedAtMutation: 1, now: 1234 });
  assert.equal(next.projects.length, 2);
  assert.equal(next.selectedProjectId, "PRJ-DEMO1");
  assert.equal(next.selectedProfileId, "PRF-CLAUDE");
  assert.equal(next.lastUpdatedAt, 1234);
});

test("profile helpers format badges and flag yolo/no-sandbox", () => {
  const safe = demoSnapshot().profiles[0];
  const risky = demoSnapshot().profiles[1];

  assert.equal(isRiskyProfile(safe), false);
  assert.equal(isRiskyProfile(risky), true);
  assert.match(formatProfileBadge(safe), /claude-opus-4-6/);
  assert.match(formatProfileBadge(risky), /YOLO/);
  assert.match(formatProfileBadge(risky), /no-sandbox/);
});

test("summarizeCounts and approvalLabel compute expected dashboard totals", () => {
  const snap = demoSnapshot();
  const counts = summarizeCounts(snap.projects, snap.runs);
  assert.deepEqual(counts, {
    plans: 2,
    waitingReview: 1,
    queued: 2,
    running: 1,
  });
  assert.equal(approvalLabel("approved"), "Approved");
  assert.equal(approvalLabel("changes_requested"), "Changes requested");
  assert.equal(approvalLabel("draft"), "Draft");
});

test("buildReviewRequest includes optional note and base_spec_version", () => {
  assert.deepEqual(
    buildReviewRequest({
      status: "changes_requested",
      note: "  Tighten step 2  ",
      baseSpecVersion: 3,
    }),
    {
      status: "changes_requested",
      note: "Tighten step 2",
      base_spec_version: 3,
    },
  );
});

test("findModBlockId walks nested layout trees", () => {
  const tree = {
    id: "root",
    children: [
      { id: "left", content: { terminal: "t1" } },
      { id: "right", content: { mod: "infinite-monkeys" } },
    ],
  };
  assert.equal(findModBlockId(tree, "infinite-monkeys"), "right");
  assert.equal(findModBlockId(tree, "missing"), null);
});

test("agentCliFlags throws when agent type is missing from server agentTypes", () => {
  assert.throws(
    () => agentCliFlags({ agent: "unknown-cli", permission_mode: "ask" }, []),
    /Unknown agent type "unknown-cli"/,
  );
});

test("buildHcLaunchArgs creates detached hc command from server agentTypes", () => {
  const snap = demoSnapshot();
  const run = snap.runs[0];
  const profile = findProfileForRun(run, snap.profiles);
  const review = {
    spec_version: 3,
    approval_note: "Tighten rollout steps",
    comments: [{ id: "SCM-1", status: "open" }],
  };
  const agentTypes = [
    {
      id: "claude",
      label: "Claude Code",
      bin: "claude",
      subcommand: [],
      model_flag: "--model",
      prompt_flag: null,
      ask_args: [],
      auto_edit_args: ["--permission-mode", "acceptEdits"],
      yolo_args: ["--dangerously-skip-permissions"],
      sandbox_off_args: [],
      effort_flag: "--effort",
      mcp_approve_args: [],
      extra_args: [],
    },
  ];
  const args = buildHcLaunchArgs(run, profile, review, { cwd: "/tmp/repo", agentTypes });
  assert.equal(args[0], "run");
  assert.ok(args.includes("--bg"));
  assert.ok(args.includes("--outlive-parent"));
  assert.ok(args.includes("monkeys.run_id=RUN-DEMO1"));
  assert.ok(args.includes("monkeys.project_id=PRJ-DEMO1"));
  assert.ok(args.includes("/tmp/repo"));
  assert.ok(args.includes("acceptEdits"));
  const prompt = args[args.length - 1];
  assert.match(prompt, /Tighten rollout steps/);
  assert.match(prompt, /1 open inline spec comment/);
});

test("buildAgentPrompt falls back to run prompt for non-review runs", () => {
  assert.equal(
    buildAgentPrompt({ id: "RUN-9", trigger_kind: "cron", prompt: "Run nightly check" }, null),
    "Run nightly check",
  );
});

test("findTerminalForRun prefers live terminals matching monkeys.run_id", () => {
  const run = { id: "RUN-42" };
  const terms = [
    { address: "t1", state: "finished", labels: { "monkeys.run_id": "RUN-42" } },
    { address: "t2", state: "live", labels: { "monkeys.run_id": "RUN-42" } },
    { address: "t3", state: "live", labels: { "monkeys.run_id": "RUN-99" } },
  ];
  assert.equal(findTerminalForRun(run, terms)?.address, "t2");
  assert.equal(findTerminalForRun({ id: "RUN-NONE" }, terms), null);
});

test("describeRun and profileLabel return human-readable titles and labels", () => {
  const snap = demoSnapshot();
  assert.equal(profileLabel("PRF-CLAUDE", snap.profiles), "Claude Opus (Herdr)");
  const info = describeRun(snap.runs[0], snap.projects, snap.profiles);
  assert.equal(info.title, "Spec review & plugin runner");
  assert.equal(info.subtitle, "Plan review · Claude Opus (Herdr)");
});

test("server-defined agentTypes override flags including mcp_approve_args and prompt_flag", () => {
  const customTypes = [
    {
      id: "amp",
      label: "Amp",
      bin: "amp-cli",
      subcommand: ["exec"],
      model_flag: "-m",
      prompt_flag: "-p",
      ask_args: ["--ask"],
      auto_edit_args: ["--auto-edit"],
      yolo_args: ["--dangerously-allow-all"],
      sandbox_off_args: ["--no-sandbox"],
      effort_flag: "--effort",
      mcp_approve_args: ["--approve-mcps"],
      extra_args: ["--no-banner"],
    },
  ];
  const profile = {
    agent: "amp",
    model: "amp-fast",
    permission_mode: "yolo",
    sandbox: "off",
    effort: "high",
  };
  assert.deepEqual(agentCliFlags(profile, customTypes), [
    "-m",
    "amp-fast",
    "--dangerously-allow-all",
    "--no-sandbox",
    "--effort",
    "high",
    "--approve-mcps",
    "--no-banner",
  ]);
  const args = buildHcLaunchArgs(
    { id: "RUN-7", trigger_kind: "cron", prompt: "Do work" },
    profile,
    null,
    { agentTypes: customTypes },
  );
  const sep = args.indexOf("--");
  assert.deepEqual(args.slice(sep + 1), [
    "amp-cli",
    "exec",
    "-m",
    "amp-fast",
    "--dangerously-allow-all",
    "--no-sandbox",
    "--effort",
    "high",
    "--approve-mcps",
    "--no-banner",
    "-p",
    "Do work",
  ]);
});

test("isDefaultForRole checks default_roles and legacy boolean flags", () => {
  assert.equal(isDefaultForRole({ default_roles: ["build"] }, "build"), true);
  assert.equal(isDefaultForRole({ default_roles: ["build"] }, "plan_review"), false);
  assert.equal(isDefaultForRole({ is_default_review: true }, "plan_review"), true);
  assert.equal(isDefaultForRole({ is_default_build: true }, "build"), true);
  assert.equal(isDefaultForRole(null, "build"), false);
});

test("groupRuns splits plan_review runs from build and other runs", () => {
  const snap = demoSnapshot();
  const { planReviews, buildRuns } = groupRuns(snap.runs);
  assert.deepEqual(
    planReviews.map((r) => r.id),
    ["RUN-DEMO1"],
  );
  assert.deepEqual(
    buildRuns.map((r) => r.id),
    ["RUN-DEMO2", "RUN-DEMO3"],
  );
});

test("findProfileForRun resolves plan_build and plan_review by project assignment and role", () => {
  const profiles = [
    { id: "PRF-REV", label: "Reviewer", plugin_id: "herdr", is_default_review: true },
    { id: "PRF-BLD", label: "Builder", plugin_id: "herdr", is_default_build: true },
    { id: "PRF-ALT", label: "Alt Builder", plugin_id: "other", default_roles: [] },
  ];
  const projects = [
    { id: "PRJ-1", review_agent: "PRF-REV", build_agent: "PRF-ALT" },
    { id: "PRJ-2" },
  ];

  // Exact match always wins.
  assert.equal(
    findProfileForRun({ agent_name: "PRF-BLD", trigger_kind: "plan_review", project_id: "PRJ-1" }, profiles, projects)?.id,
    "PRF-BLD",
  );
  // plan_build prefers project.build_agent.
  assert.equal(
    findProfileForRun({ agent_name: "herdr", trigger_kind: "plan_build", project_id: "PRJ-1" }, profiles, projects)?.id,
    "PRF-ALT",
  );
  // plan_build falls back to plugin_id + build default role.
  assert.equal(
    findProfileForRun({ agent_name: "herdr", trigger_kind: "plan_build", project_id: "PRJ-2" }, profiles, projects)?.id,
    "PRF-BLD",
  );
  // plan_review prefers project.review_agent.
  assert.equal(
    findProfileForRun({ agent_name: "unknown", trigger_kind: "plan_review", project_id: "PRJ-1" }, profiles, projects)?.id,
    "PRF-REV",
  );
});

test("buildAgentPrompt handles plan_build with and without issue_id", () => {
  const withIssue = buildAgentPrompt(
    { id: "RUN-B1", project_id: "PRJ-1", issue_id: "ISS-9", trigger_kind: "plan_build" },
    null,
  );
  assert.match(withIssue, /ISS-9/);
  assert.match(withIssue, /PRJ-1/);
  assert.match(withIssue, /RUN-B1/);
  assert.match(withIssue, /show_issue/);
  assert.match(withIssue, /claim_issue/);
  assert.match(withIssue, /complete_step/);
  assert.match(withIssue, /finish_run/);

  const withoutIssue = buildAgentPrompt(
    { id: "RUN-B2", project_id: "PRJ-1", trigger_kind: "plan_build" },
    null,
  );
  assert.match(withoutIssue, /PRJ-1/);
  assert.match(withoutIssue, /RUN-B2/);
  assert.match(withoutIssue, /plan_status/);
  assert.match(withoutIssue, /next_step/);

  const customPrompt = buildAgentPrompt(
    { id: "RUN-B3", project_id: "PRJ-1", issue_id: "ISS-10", trigger_kind: "plan_build", prompt: "Custom build instructions" },
    null,
  );
  assert.equal(customPrompt, "Custom build instructions");
});

test("buildHcLaunchArgs includes trigger_kind and optional issue_id labels", () => {
  const agentTypes = [
    {
      id: "codex",
      label: "Codex",
      bin: "codex",
      subcommand: [],
      model_flag: "--model",
      prompt_flag: null,
      ask_args: [],
      auto_edit_args: [],
      yolo_args: [],
      sandbox_off_args: [],
      effort_flag: null,
      mcp_approve_args: [],
      extra_args: [],
    },
  ];
  const profile = { id: "PRF-CODEX", agent: "codex" };
  const args = buildHcLaunchArgs(
    { id: "RUN-B1", project_id: "PRJ-2", issue_id: "ISS-42", trigger_kind: "plan_build" },
    profile,
    null,
    { agentTypes },
  );
  assert.ok(args.includes("monkeys.trigger_kind=plan_build"));
  assert.ok(args.includes("monkeys.issue_id=ISS-42"));

  const noIssueArgs = buildHcLaunchArgs(
    { id: "RUN-R1", project_id: "PRJ-2", trigger_kind: "plan_review" },
    profile,
    null,
    { agentTypes },
  );
  assert.ok(noIssueArgs.includes("monkeys.trigger_kind=plan_review"));
  assert.ok(!noIssueArgs.some((a) => a.startsWith("monkeys.issue_id=")));
});

test("describeRun formats plan_build subtitle with issue_id", () => {
  const snap = demoSnapshot();
  const buildRun = snap.runs.find((r) => r.id === "RUN-DEMO3");
  const info = describeRun(buildRun, snap.projects, snap.profiles);
  assert.equal(info.title, "Remote plugin-worker TLS");
  assert.equal(info.subtitle, "Build · ISS-DEMO1 · Codex YOLO (Herdr)");
});
