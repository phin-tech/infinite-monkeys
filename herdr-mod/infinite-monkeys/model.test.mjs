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
    queued: 1,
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

test("agentCliFlags translates normalized profile modes for supported agent CLIs", () => {
  assert.deepEqual(
    agentCliFlags({ agent: "claude", model: "claude-opus-4-6", permission_mode: "auto_edit", effort: "high" }),
    ["--model", "claude-opus-4-6", "--permission-mode", "acceptEdits", "--effort", "high"],
  );
  assert.deepEqual(
    agentCliFlags({ agent: "codex", permission_mode: "yolo", sandbox: "off" }),
    ["--dangerously-bypass-approvals-and-sandbox"],
  );
  assert.deepEqual(
    agentCliFlags({ agent: "gemini", permission_mode: "yolo" }),
    ["--yolo"],
  );
  assert.deepEqual(
    agentCliFlags({ agent: "opencode", model: "anthropic/claude-sonnet-4-6", permission_mode: "yolo", effort: "high" }),
    ["--model", "anthropic/claude-sonnet-4-6", "--auto", "--variant", "high"],
  );
  assert.deepEqual(
    agentCliFlags({ agent: "agy", permission_mode: "auto_edit", effort: "medium" }),
    ["--mode", "accept-edits", "--effort", "medium"],
  );
  assert.deepEqual(
    agentCliFlags({ agent: "pi", permission_mode: "ask", effort: "high" }),
    ["--no-approve", "--thinking", "high"],
  );
  assert.deepEqual(
    agentCliFlags({ agent: "omp", permission_mode: "yolo", effort: "high" }),
    ["--approval-mode", "yolo", "--thinking", "high"],
  );
  assert.deepEqual(
    agentCliFlags({ agent: "cursor-agent", permission_mode: "yolo", sandbox: "off" }),
    ["--yolo", "--sandbox", "disabled"],
  );
});

test("buildHcLaunchArgs creates detached hc command with labels and review prompt", () => {
  const snap = demoSnapshot();
  const run = snap.runs[0];
  const profile = findProfileForRun(run, snap.profiles);
  const review = {
    spec_version: 3,
    approval_note: "Tighten rollout steps",
    comments: [{ id: "SCM-1", status: "open" }],
  };
  const args = buildHcLaunchArgs(run, profile, review, { cwd: "/tmp/repo" });
  assert.equal(args[0], "run");
  assert.ok(args.includes("--bg"));
  assert.ok(args.includes("--outlive-parent"));
  assert.ok(args.includes("monkeys.run_id=RUN-DEMO1"));
  assert.ok(args.includes("monkeys.project_id=PRJ-DEMO1"));
  assert.ok(args.includes("/tmp/repo"));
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
