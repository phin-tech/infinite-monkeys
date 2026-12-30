import assert from "node:assert/strict";
import test from "node:test";
import {
  applySnapshot,
  approvalLabel,
  buildReviewRequest,
  createInitialState,
  demoSnapshot,
  findModBlockId,
  formatProfileBadge,
  isRiskyProfile,
  normalizeServerUrl,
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
