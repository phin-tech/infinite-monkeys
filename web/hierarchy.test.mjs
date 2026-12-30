import test from "node:test";
import assert from "node:assert/strict";
import { createServer } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";

test("issue order preserves ties and leaves the source untouched", async () => {
  const { orderIssues } = await import("./src/lib/orderIssues.ts");
  const items = Object.freeze(["done","todo","in_review","backlog","in_progress","todo","canceled"]
    .map((state, id) => ({ state, id })));
  assert.deepEqual(orderIssues(items).map(i => i.id), [2,4,1,5,3,0,6]);
});

test("both issue views start with a collapsed composer", async t => {
  const server = await createServer({ configFile: false, plugins: [svelte()], resolve: { dedupe: ["svelte"] }, server: { ws: false, middlewareMode: true, hmr: false, watch: null } });
  t.after(() => server.close());
  const { render } = await server.ssrLoadModule("svelte/server");
  const { default: Plans } = await server.ssrLoadModule("/src/components/PlansView.svelte");
  for (const selectedProjectId of [null, "p"]) {
    const { body } = render(Plans, { props: {
      projects: [{ id: "p", name: "Launch", counts: {total: 0, done: 0}, approval_status: "approved" }],
      issues: [], workflows: [], selectedProjectId, selectedIssueId: null, showArchived: false
    } });
    assert.ok(/<details\b(?![^>]*\bopen\b)[^>]*>\s*<summary[^>]*>Add Issue<\/summary>\s*<form/.test(body), selectedProjectId ?? "All Issues");
  }
});

for (const [view, labels] of [
  ["Schedules", ["New Schedule", "New Webhook"]],
  ["Workflows", ["Workflow settings"]],
]) {
  test(view + " separates configuration from monitoring", async t => {
    const server = await createServer({ configFile: false, plugins: [svelte()], server: { ws: false, middlewareMode: true, watch: null } });
    t.after(() => server.close());
    const { render } = await server.ssrLoadModule("svelte/server");
    const { default: View } = await server.ssrLoadModule("/src/components/" + view + "View.svelte");
    const { body } = render(View, { props: { projects: [], workflows: [], issues: [], selectedWorkflowId: null, selectedWorkflowRunId: null } });
    for (const label of labels) {
      const details = body.split("<details").find(part => part.includes("<summary>" + label));
      assert.ok(details, label);
      assert.equal(details.split(">")[0].includes("open"), view === "Workflows");
    }
  });
}
