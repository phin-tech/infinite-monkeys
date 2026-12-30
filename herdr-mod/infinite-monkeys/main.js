import {
  checking,
  closeOverlay,
  exec,
  focused,
  hc,
  layout,
  panes,
  props,
  run,
  spaces,
  terminals,
  theme,
  window as herdrWindow,
} from "herdr";
import { View, div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import {
  applySnapshot,
  approvalLabel,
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
  isRiskyProfile,
  normalizeServerUrl,
  profileLabel,
  summarizeCounts,
} from "./model.js";

const MOD_NAME = "infinite-monkeys";
const POLL_MS = 5000;
const RENDER_BUDGET_MS = 28;

function label(value) {
  return div().child(String(value));
}

function actionBtn() {
  return div().cursor_pointer();
}

function closeSelf() {
  const p = props() ?? {};
  if (p.overlay) return void closeOverlay(p.overlay);
  const myPane = panes().find((item) => item.mod === MOD_NAME && (!p.pane || item.pane === p.pane));
  if (myPane) return void run("pane.close", { pane: myPane.pane });
  const blockId = findModBlockId(layout(), MOD_NAME);
  if (blockId) run("layout.hide", { id: blockId });
}

function toggleExpand() {
  const p = props() ?? {};
  if (p.expanded) {
    const currentTab = focused()?.tab;
    const tabPanes = panes().filter((item) => item.tab === currentTab);
    if (tabPanes.some((item) => Boolean(item.terminal))) {
      run("pane.zoom");
      return;
    }
    if (p.from) run("tab.select", { id: p.from });
    if (currentTab) run("tab.close", { id: currentTab, confirmed: true });
    return;
  }
  const from = focused()?.tab ?? null;
  run("tab.new", {
    name: "Infinite Monkeys",
    mod: MOD_NAME,
    props: { ...p, view: "board", expanded: true, from },
  });
}

async function fetchJson(url, options = {}) {
  const args = ["-sfS", "-m", "5"];
  if (options.method && options.method !== "GET") {
    args.push("-X", options.method);
  }
  if (options.token) {
    args.push("-H", `Authorization: Bearer ${options.token}`);
  }
  if (options.body !== undefined) {
    args.push("-H", "Content-Type: application/json", "-d", JSON.stringify(options.body));
  }
  args.push(url);
  const res = await exec("curl", args);
  if (!res || res.code !== 0) {
    throw new Error(res?.stderr?.trim() || `curl failed (${res?.code ?? "?"})`);
  }
  return res.stdout ? JSON.parse(res.stdout) : null;
}

export default class InfiniteMonkeysMod extends View {
  constructor() {
    super();
    const p = props() ?? {};
    this.demo = Boolean(p.demo);
    this.token = p.token || "";
    this.state = createInitialState(normalizeServerUrl(p.serverUrl));
    this.inFlight = false;
    this.timerStarted = false;
    this.launchedByRunId = {};
    this.lastLaunchedTerminal = null;
    this.showCanceled = false;
  }

  init(_props, cx) {
    if (checking()) return;
    if (this.demo) {
      this.state = applySnapshot(
        { ...this.state, pollSeq: 1 },
        demoSnapshot(),
        { seq: 1, startedAtMutation: 0 },
      );
      return;
    }
    this.poll(cx);
    this.startTimer(cx);
  }

  startTimer(cx) {
    if (this.timerStarted || this.demo) return;
    this.timerStarted = true;
    cx.timer.every(POLL_MS, (tickCx) => {
      if (herdrWindow() && !herdrWindow().visible) return;
      this.poll(tickCx);
    });
  }

  poll(cx, force = false) {
    if (this.demo) return;
    if (this.inFlight && !force) return;
    if (!force && herdrWindow() && !herdrWindow().visible) return;
    this.inFlight = true;
    const base = this.state.serverUrl;
    const startedAtMutation = this.state.mutationSeq;
    const seq = this.state.pollSeq + 1;
    this.state = { ...this.state, pollSeq: seq };

    cx.spawn(async (spawnCx) => {
      try {
        const opts = { token: this.token };
        const [projects, runs, profiles, plugins, agentTypes] = await Promise.all([
          fetchJson(`${base}/projects`, opts),
          fetchJson(`${base}/runs?limit=40`, opts),
          fetchJson(`${base}/agent-profiles`, opts).catch(() => []),
          fetchJson(`${base}/plugins`, opts).catch(() => []),
          fetchJson(`${base}/agent-types`, opts).catch(() => []),
        ]);
        this.state = applySnapshot(
          this.state,
          { projects, runs, profiles, plugins, agentTypes },
          { seq, startedAtMutation },
        );
      } catch (err) {
        if (seq === this.state.pollSeq) {
          this.state = { ...this.state, error: String(err?.message || err) };
        }
      } finally {
        this.inFlight = false;
        spawnCx.notify();
      }
    });
  }

  submitReview(cx, project, status) {
    if (this.demo) {
      const updated = this.state.projects.map((p) =>
        p.id === project.id ? { ...p, approval_status: status } : p,
      );
      this.state = {
        ...this.state,
        projects: updated,
        notice: `Demo: marked ${project.name} as ${approvalLabel(status)}.`,
      };
      cx.notify();
      return;
    }

    const base = this.state.serverUrl;
    this.state = { ...this.state, mutationSeq: this.state.mutationSeq + 1, error: null };
    const body = buildReviewRequest({
      status,
      baseSpecVersion: project.spec_version,
    });
    cx.spawn(async (spawnCx) => {
      try {
        await fetchJson(`${base}/projects/${encodeURIComponent(project.id)}/reviews`, {
          method: "POST",
          token: this.token,
          body,
        });
        const updated = this.state.projects.map((p) =>
          p.id === project.id ? { ...p, approval_status: status } : p,
        );
        this.state = {
          ...this.state,
          projects: updated,
          mutationSeq: this.state.mutationSeq + 1,
          notice: `${project.name}: ${approvalLabel(status)}.`,
        };
        this.poll(spawnCx, true);
      } catch (err) {
        this.state = { ...this.state, error: String(err?.message || err) };
      } finally {
        spawnCx.notify();
      }
    });
  }

  startBuild(cx, project) {
    if (this.demo) {
      this.state = {
        ...this.state,
        notice: `Demo: started build for ${project.name}.`,
      };
      cx.notify();
      return;
    }

    const base = this.state.serverUrl;
    this.state = { ...this.state, mutationSeq: this.state.mutationSeq + 1, error: null };
    cx.spawn(async (spawnCx) => {
      try {
        await fetchJson(`${base}/projects/${encodeURIComponent(project.id)}/build`, {
          method: "POST",
          token: this.token,
        });
        this.state = {
          ...this.state,
          mutationSeq: this.state.mutationSeq + 1,
          notice: `Started build for ${project.name}.`,
        };
        this.poll(spawnCx, true);
      } catch (err) {
        this.state = { ...this.state, error: String(err?.message || err) };
      } finally {
        spawnCx.notify();
      }
    });
  }

  assignProfile(cx, project, profileId, field) {
    const targetField =
      field || (project.approval_status === "approved" ? "build_agent" : "review_agent");
    if (this.demo) {
      const updated = this.state.projects.map((p) =>
        p.id === project.id ? { ...p, [targetField]: profileId || null } : p,
      );
      this.state = { ...this.state, projects: updated, selectedProfileId: profileId };
      cx.notify();
      return;
    }
    const base = this.state.serverUrl;
    this.state = { ...this.state, mutationSeq: this.state.mutationSeq + 1, error: null };
    cx.spawn(async (spawnCx) => {
      try {
        await fetchJson(`${base}/projects/${encodeURIComponent(project.id)}`, {
          method: "PATCH",
          token: this.token,
          body: { [targetField]: profileId || null },
        });
        const updated = this.state.projects.map((p) =>
          p.id === project.id ? { ...p, [targetField]: profileId || null } : p,
        );
        this.state = {
          ...this.state,
          projects: updated,
          mutationSeq: this.state.mutationSeq + 1,
          selectedProfileId: profileId,
          notice: `Assigned ${profileId || "none"} as ${targetField === "build_agent" ? "build" : "review"} agent for ${project.name}.`,
        };
        this.poll(spawnCx, true);
      } catch (err) {
        this.state = { ...this.state, error: String(err?.message || err) };
      } finally {
        spawnCx.notify();
      }
    });
  }

  launchRun(cx, targetRun) {
    const profile = findProfileForRun(targetRun, this.state.profiles, this.state.projects);
    const activeSpaceId = focused()?.space ?? null;
    const activeSpace = spaces().find((s) => s.id === activeSpaceId) ?? null;
    const options = {
      cwd: activeSpace?.folder || undefined,
      machine: activeSpace?.machine || undefined,
      agentTypes: this.state.agentTypes,
    };

    if (this.demo) {
      this.state = {
        ...this.state,
        notice: `Demo: launched ${profile?.label || targetRun.agent_name} via hc for ${targetRun.id}.`,
      };
      cx.notify();
      return;
    }

    const base = this.state.serverUrl;
    this.state = { ...this.state, error: null, notice: `Launching ${targetRun.id} via hc…` };
    cx.notify();

    cx.spawn(async (spawnCx) => {
      try {
        let review = null;
        if (targetRun.trigger_kind === "plan_review" && targetRun.project_id) {
          review = await fetchJson(
            `${base}/projects/${encodeURIComponent(targetRun.project_id)}/reviews`,
            { token: this.token },
          ).catch(() => null);
        }
        const args = buildHcLaunchArgs(targetRun, profile, review, options);
        const res = await hc(args);
        if (!res || res.code !== 0) {
          throw new Error(res?.stderr?.trim() || `hc run failed (${res?.code ?? "?"})`);
        }
        let addr = "";
        try {
          const parsed = JSON.parse(res.stdout || "{}");
          addr = parsed.address || parsed.id || "";
        } catch {
          // Leave addr empty if stdout wasn't JSON.
        }
        const where = addr ? ` in ${addr}` : "";
        const labelText = profile?.label || targetRun.agent_name;
        if (addr) {
          this.launchedByRunId[targetRun.id] = addr;
          this.lastLaunchedTerminal = addr;
        }
        this.state = {
          ...this.state,
          error: null,
          notice: `Launched ${labelText}${where} for ${targetRun.id}.`,
        };
      } catch (err) {
        this.state = { ...this.state, error: String(err?.message || err), notice: null };
      } finally {
        spawnCx.notify();
      }
    });
  }

  cancelRun(cx, targetRun) {
    if (this.demo) {
      const updated = this.state.runs.map((r) =>
        r.id === targetRun.id ? { ...r, status: "canceled" } : r,
      );
      this.state = { ...this.state, runs: updated, notice: `Demo: canceled ${targetRun.id}.` };
      cx.notify();
      return;
    }
    const base = this.state.serverUrl;
    this.state = { ...this.state, mutationSeq: this.state.mutationSeq + 1, error: null };
    cx.spawn(async (spawnCx) => {
      try {
        await fetchJson(`${base}/runs/${encodeURIComponent(targetRun.id)}/cancel`, {
          method: "POST",
          token: this.token,
        });
        const updated = this.state.runs.map((r) =>
          r.id === targetRun.id ? { ...r, status: "canceled" } : r,
        );
        this.state = {
          ...this.state,
          runs: updated,
          mutationSeq: this.state.mutationSeq + 1,
          notice: `Canceled ${targetRun.id}.`,
        };
        this.poll(spawnCx, true);
      } catch (err) {
        this.state = { ...this.state, error: String(err?.message || err) };
      } finally {
        spawnCx.notify();
      }
    });
  }

  killTerminal(cx, addr) {
    if (!addr) return;
    run("terminal.kill", { terminal: addr });
    if (this.lastLaunchedTerminal === addr) {
      this.lastLaunchedTerminal = null;
    }
    this.state = { ...this.state, notice: `Killed terminal ${addr}.` };
    cx.notify();
  }

  async close() {
    this.timerStarted = false;
  }

  render(cx) {
    if (!this.timerStarted && !this.demo && !checking() && (!herdrWindow() || herdrWindow().visible)) {
      this.startTimer(cx);
    }
    const t = theme();
    const p = props() ?? {};
    const t0 = Date.now();
    const counts = summarizeCounts(this.state.projects, this.state.runs);
    const activeProject =
      this.state.projects.find((item) => item.id === this.state.selectedProjectId) ?? null;

    const header = h_flex()
      .items_center()
      .justify_between()
      .px(12)
      .py(8)
      .border_b(1)
      .border_color(t.border)
      .bg(t.chrome)
      .child(
        v_flex()
          .gap(1)
          .child(label("Infinite Monkeys").text_color(t.foreground).text_sm().font_semibold())
          .child(
            label(
              `${counts.plans} plans · ${counts.waitingReview} review · ${counts.running} running · ${counts.queued} queued`,
            )
              .text_color(t.muted)
              .text_xs(),
          ),
      )
      .child(
        h_flex()
          .gap(6)
          .child(
            actionBtn()
              .child(label("Refresh").text_xs().text_color(t.foreground))
              .px(8)
              .py(3)
              .rounded(5)
              .bg(t.surface)
              .border(1)
              .border_color(t.border)
              .on_click((_, clickCx) => this.poll(clickCx)),
          )
          .child(
            actionBtn()
              .child(label(p.expanded ? "Collapse" : "Expand").text_xs().text_color(t.foreground))
              .px(8)
              .py(3)
              .rounded(5)
              .bg(t.surface)
              .border(1)
              .border_color(t.border)
              .on_click(() => toggleExpand()),
          )
          .child(
            actionBtn()
              .child(label("Close").text_xs().text_color(t.muted))
              .px(8)
              .py(3)
              .rounded(5)
              .bg(t.surface)
              .border(1)
              .border_color(t.border)
              .on_click(() => closeSelf()),
          ),
      );

    const banners = v_flex().gap(4).px(12).pt(this.state.error || this.state.notice ? 8 : 0);
    if (this.state.error) {
      banners.child(
        div()
          .px(8)
          .py(6)
          .rounded(6)
          .bg(t.surface)
          .border(1)
          .border_color(t.blocked)
          .child(label(this.state.error).text_xs().text_color(t.blocked)),
      );
    }
    if (this.state.notice) {
      const noticeRow = h_flex().justify_between().items_center().gap(8);
      noticeRow.child(label(this.state.notice).text_xs().text_color(t.done));
      if (this.lastLaunchedTerminal) {
        const addr = this.lastLaunchedTerminal;
        noticeRow.child(
          h_flex()
            .gap(4)
            .child(
              actionBtn()
                .px(7)
                .py(2)
                .rounded(4)
                .bg(t.accent)
                .on_click(() => run("terminal.peek", { terminal: addr }))
                .child(label(`Attach ${addr}`).text_xs().text_color(t.accent_foreground)),
            )
            .child(
              actionBtn()
                .px(7)
                .py(2)
                .rounded(4)
                .bg(t.surface)
                .border(1)
                .border_color(t.border)
                .on_click(() => run("terminal.keep", { terminal: addr, place: "tab" }))
                .child(label("Tab").text_xs().text_color(t.foreground)),
            ),
        );
      }
      banners.child(
        div()
          .px(8)
          .py(6)
          .rounded(6)
          .bg(t.surface)
          .border(1)
          .border_color(t.done)
          .child(noticeRow),
      );
    }

    const planRows = v_flex().gap(6);
    for (const proj of this.state.projects) {
      if (Date.now() - t0 > RENDER_BUDGET_MS) break;
      const selected = proj.id === this.state.selectedProjectId;
      const badgeColor =
        proj.approval_status === "approved"
          ? t.done
          : proj.approval_status === "changes_requested"
            ? t.blocked
            : t.muted;
      planRows.child(
        div()
          .px(10)
          .py(8)
          .rounded(6)
          .bg(selected ? t.selected : t.surface)
          .border(1)
          .border_color(selected ? t.accent : t.border)
          .on_click((_, clickCx) => {
            this.state = { ...this.state, selectedProjectId: proj.id };
            clickCx.notify();
          })
          .child(
            v_flex()
              .gap(3)
              .child(
                h_flex()
                  .justify_between()
                  .items_center()
                  .child(label(proj.name).text_sm().text_color(t.foreground).font_medium())
                  .child(label(`v${proj.spec_version ?? 1}`).text_xs().text_color(t.dim)),
              )
              .child(
                h_flex()
                  .justify_between()
                  .items_center()
                  .child(label(approvalLabel(proj.approval_status)).text_xs().text_color(badgeColor))
                  .child(
                    label(
                      profileLabel(
                        proj.approval_status === "approved"
                          ? proj.build_agent
                          : proj.review_agent,
                        this.state.profiles,
                      ),
                    )
                      .text_xs()
                      .text_color(t.muted),
                  ),
              ),
          ),
      );
    }

    const detail = v_flex().gap(8);
    if (activeProject) {
      const isApproved = activeProject.approval_status === "approved";
      const profileField = isApproved ? "build_agent" : "review_agent";
      const actionRow = isApproved
        ? h_flex()
            .gap(6)
            .child(
              actionBtn()
                .child(label("Start Build").text_xs().text_color(t.accent_foreground))
                .px(10)
                .py(4)
                .rounded(5)
                .bg(t.done)
                .on_click((_, clickCx) => this.startBuild(clickCx, activeProject)),
            )
            .child(
              actionBtn()
                .child(label("Request Changes").text_xs().text_color(t.muted))
                .px(10)
                .py(4)
                .rounded(5)
                .bg(t.surface)
                .border(1)
                .border_color(t.border)
                .on_click((_, clickCx) =>
                  this.submitReview(clickCx, activeProject, "changes_requested"),
                ),
            )
        : h_flex()
            .gap(6)
            .child(
              actionBtn()
                .child(label("Approve").text_xs().text_color(t.accent_foreground))
                .px(10)
                .py(4)
                .rounded(5)
                .bg(t.done)
                .on_click((_, clickCx) =>
                  this.submitReview(clickCx, activeProject, "approved"),
                ),
            )
            .child(
              actionBtn()
                .child(label("Request Changes").text_xs().text_color(t.accent_foreground))
                .px(10)
                .py(4)
                .rounded(5)
                .bg(t.blocked)
                .on_click((_, clickCx) =>
                  this.submitReview(clickCx, activeProject, "changes_requested"),
                ),
            );

      detail.child(
        div()
          .p(10)
          .rounded(6)
          .bg(t.raised)
          .border(1)
          .border_color(t.border)
          .child(
            v_flex()
              .gap(8)
              .child(
                label(`Selected: ${activeProject.name} (${activeProject.id})`)
                  .text_xs()
                  .text_color(t.foreground)
                  .font_semibold(),
              )
              .child(actionRow),
          ),
      );

      if (this.state.profiles.length > 0 && Date.now() - t0 <= RENDER_BUDGET_MS) {
        const profileList = v_flex().gap(4);
        profileList.child(
          label(isApproved ? "Build Agent Profiles" : "Review Agent Profiles")
            .text_xs()
            .text_color(t.muted)
            .font_semibold(),
        );
        for (const profile of this.state.profiles) {
          if (Date.now() - t0 > RENDER_BUDGET_MS) break;
          const assigned = activeProject[profileField] === profile.id;
          const risky = isRiskyProfile(profile);
          profileList.child(
            actionBtn()
              .px(8)
              .py(6)
              .rounded(5)
              .bg(assigned ? t.selected : t.surface)
              .border(1)
              .border_color(risky ? t.blocked : assigned ? t.accent : t.border)
              .on_click((_, clickCx) =>
                this.assignProfile(clickCx, activeProject, profile.id, profileField),
              )
              .child(
                h_flex()
                  .justify_between()
                  .items_center()
                  .child(
                    label(formatProfileBadge(profile))
                      .text_xs()
                      .text_color(risky ? t.blocked : t.foreground),
                  )
                  .child(
                    label(assigned ? "assigned" : "assign")
                      .text_xs()
                      .text_color(assigned ? t.accent : t.dim),
                  ),
              ),
          );
        }
        detail.child(profileList);
      }
    }

    const liveTerminals = checking() ? [] : terminals();
    const visibleRuns = this.showCanceled
      ? this.state.runs
      : this.state.runs.filter((r) => r.status !== "canceled");
    const canceledCount =
      this.state.runs.length - this.state.runs.filter((r) => r.status !== "canceled").length;
    const { planReviews, buildRuns } = groupRuns(visibleRuns);

    const renderRunRow = (r) => {
      const info = describeRun(r, this.state.projects, this.state.profiles);
      const matchedTerm = findTerminalForRun(r, liveTerminals);
      const termAddr = matchedTerm?.address || this.launchedByRunId[r.id] || null;
      const termStatus = matchedTerm?.status || matchedTerm?.state || null;
      const termIsLive = matchedTerm ? matchedTerm.state === "live" : Boolean(termAddr);
      const isPlanBuild = r.trigger_kind === "plan_build";
      const statusColor =
        r.status === "running"
          ? t.working
          : r.status === "failed"
            ? t.blocked
            : r.status === "completed"
              ? t.done
              : t.muted;
      const canLaunch = r.status === "queued" || r.status === "failed";
      const canCancel = r.status === "queued" || r.status === "running";
      const rightControls = h_flex().gap(5).items_center();
      if (termAddr) {
        rightControls.child(
          actionBtn()
            .px(7)
            .py(2)
            .rounded(4)
            .bg(t.surface)
            .border(1)
            .border_color(t.accent)
            .on_click(() => run("terminal.peek", { terminal: termAddr }))
            .child(
              label(termStatus ? `Attach ${termAddr} · ${termStatus}` : `Attach ${termAddr}`)
                .text_xs()
                .text_color(t.accent),
            ),
        );
        rightControls.child(
          actionBtn()
            .px(6)
            .py(2)
            .rounded(4)
            .bg(t.surface)
            .border(1)
            .border_color(t.border)
            .on_click(() => run("terminal.keep", { terminal: termAddr, place: "tab" }))
            .child(label("Tab").text_xs().text_color(t.foreground)),
        );
        if (termIsLive) {
          rightControls.child(
            actionBtn()
              .px(6)
              .py(2)
              .rounded(4)
              .bg(t.surface)
              .border(1)
              .border_color(t.blocked)
              .on_click((_, clickCx) => this.killTerminal(clickCx, termAddr))
              .child(label("Kill").text_xs().text_color(t.blocked)),
          );
        }
      }
      if (canCancel) {
        rightControls.child(
          actionBtn()
            .px(6)
            .py(2)
            .rounded(4)
            .bg(t.surface)
            .border(1)
            .border_color(t.border)
            .on_click((_, clickCx) => this.cancelRun(clickCx, r))
            .child(label("Cancel").text_xs().text_color(t.muted)),
        );
      }
      if (canLaunch) {
        rightControls.child(
          actionBtn()
            .px(7)
            .py(2)
            .rounded(4)
            .bg(t.accent)
            .on_click((_, clickCx) => this.launchRun(clickCx, r))
            .child(label(termAddr ? "Re-launch" : "Launch").text_xs().text_color(t.accent_foreground)),
        );
      }
      const rowBody = v_flex()
        .gap(3)
        .child(
          h_flex()
            .justify_between()
            .items_center()
            .gap(6)
            .child(label(info.title).text_xs().text_color(t.foreground).font_medium())
            .child(label(r.status).text_xs().text_color(statusColor)),
        )
        .child(
          h_flex()
            .justify_between()
            .items_center()
            .gap(6)
            .child(label(info.subtitle).text_xs().text_color(isPlanBuild ? t.foreground : t.muted))
            .child(rightControls),
        );
      if (info.detail) {
        rowBody.child(
          label(info.detail)
            .text_xs()
            .text_color(r.status === "failed" ? t.blocked : t.dim),
        );
      }
      return div()
        .px(9)
        .py(7)
        .rounded(6)
        .bg(isPlanBuild ? t.raised : t.surface)
        .border(1)
        .border_color(isPlanBuild ? t.accent : t.border)
        .child(rowBody);
    };

    const runRows = v_flex().gap(8);
    const runsHeader = h_flex().justify_between().items_center();
    runsHeader.child(label("Recent Runs").text_xs().text_color(t.muted).font_semibold());
    if (canceledCount > 0) {
      runsHeader.child(
        actionBtn()
          .px(6)
          .py(2)
          .rounded(4)
          .bg(t.surface)
          .border(1)
          .border_color(t.border)
          .on_click((_, clickCx) => {
            this.showCanceled = !this.showCanceled;
            clickCx.notify();
          })
          .child(
            label(this.showCanceled ? "Hide canceled" : `Show canceled (${canceledCount})`)
              .text_xs()
              .text_color(t.dim),
          ),
      );
    }
    runRows.child(runsHeader);

    const reviewSection = v_flex().gap(6);
    reviewSection.child(
      label(`Plan Reviews (${planReviews.length})`).text_xs().text_color(t.muted).font_semibold(),
    );
    if (planReviews.length === 0) {
      reviewSection.child(label("No plan review runs.").text_xs().text_color(t.dim));
    } else {
      for (const r of planReviews.slice(0, 8)) {
        if (Date.now() - t0 > RENDER_BUDGET_MS) break;
        reviewSection.child(renderRunRow(r));
      }
    }
    runRows.child(reviewSection);

    const buildSection = v_flex().gap(6);
    buildSection.child(
      label(`Build Runs (${buildRuns.length})`).text_xs().text_color(t.muted).font_semibold(),
    );
    if (buildRuns.length === 0) {
      buildSection.child(label("No build runs.").text_xs().text_color(t.dim));
    } else {
      for (const r of buildRuns.slice(0, 8)) {
        if (Date.now() - t0 > RENDER_BUDGET_MS) break;
        buildSection.child(renderRunRow(r));
      }
    }
    runRows.child(buildSection);

    return v_flex()
      .size_full()
      .bg(t.background)
      .child(header)
      .child(banners)
      .child(
        v_flex()
          .flex_1()
          .p(12)
          .gap(12)
          .overflow_y_scroll()
          .child(planRows)
          .child(detail)
          .child(runRows),
      );
  }
}
