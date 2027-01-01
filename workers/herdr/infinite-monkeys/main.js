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
  ALL_PROFILES,
  applySnapshot,
  buildHcLaunchArgs,
  buildWorkerHeartbeat,
  createInitialState,
  demoSnapshot,
  describeRun,
  findModBlockId,
  findProfileForRun,
  findTerminalForRun,
  formatClaimConflict,
  formatHttpError,
  formatProfileFilterLabel,
  groupRuns,
  isLiveTerminalForRun,
  nextProfileFilter,
  normalizeServerUrl,
  parseCurlResponse,
  resolveSpaceForProject,
  selectAutoGrabCandidate,
  stalledReason,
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
  const args = ["-sS", "-m", "5", "-w", "\n%{http_code}"];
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
  const { status, bodyText, data } = parseCurlResponse(res.stdout);
  if (status >= 400) {
    const err = new Error(formatHttpError(status, data, bodyText, `HTTP ${status}`));
    err.status = status;
    err.data = data;
    throw err;
  }
  return data;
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
    this.showHistory = false;
    this.autoGrab = false;
    this.autoGrabProfileFilter =
      typeof p.profileId === "string" && p.profileId.trim() ? p.profileId.trim() : ALL_PROFILES;
    this.autoPlanId = null;
    this.autoLaunching = {};
    this.autoFinishedRunIds = {};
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
        const [projects, runs, profiles, agentTypes] = await Promise.all([
          fetchJson(`${base}/projects`, opts),
          fetchJson(`${base}/runs?limit=40`, opts),
          fetchJson(`${base}/agent-profiles`, opts).catch(() => []),
          fetchJson(`${base}/agent-types`, opts).catch(() => []),
        ]);
        this.state = applySnapshot(
          this.state,
          { projects, runs, profiles, plugins: [], agentTypes },
          { seq, startedAtMutation },
        );
        const allSpaces = spaces();
        const focusedSpace = allSpaces.find((s) => s.id === focused()?.space) ?? null;
        const propWorkerName =
          typeof props()?.workerName === "string" ? props().workerName.trim() : "";
        const workerName =
          propWorkerName ||
          (focusedSpace?.machine ? `herdr-${focusedSpace.machine}` : "herdr-local");
        void fetchJson(`${base}/workers/heartbeat`, {
          method: "POST",
          token: this.token,
          body: buildWorkerHeartbeat(allSpaces, this.state.runs, workerName),
        }).catch(() => {});
        await this.reconcileFinishedRuns(base, opts);
        this.maybeAutoGrab(spawnCx);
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

  async reconcileFinishedRuns(base, opts) {
    if (this.demo || checking()) return;
    const allTerminals = terminals();
    for (const r of this.state.runs) {
      if (r.status !== "running") continue;
      if (this.autoFinishedRunIds[r.id]) continue;
      const term = findTerminalForRun(r, allTerminals);
      if (!term || term.state !== "finished" || term.exit_code !== 0) continue;
      this.autoFinishedRunIds[r.id] = true;
      const addr = term.address || this.launchedByRunId[r.id] || "unknown";
      try {
        const finished = await fetchJson(
          `${base}/runs/${encodeURIComponent(r.id)}/finish`,
          {
            method: "POST",
            token: opts.token,
            body: {
              outcome: "done",
              comment: `Terminal ${addr} exited cleanly (0).`,
            },
          },
        );
        this.state = {
          ...this.state,
          mutationSeq: this.state.mutationSeq + 1,
          runs: this.state.runs.map((item) =>
            item.id === r.id
              ? finished && finished.id
                ? finished
                : { ...item, status: "completed" }
              : item,
          ),
          notice: `Auto-finished ${r.id} (terminal ${addr} exited cleanly).`,
        };
      } catch (err) {
        if (!err?.status || err.status >= 500) {
          delete this.autoFinishedRunIds[r.id];
        }
      }
    }
  }

  maybeAutoGrab(cx) {
    if (!this.autoGrab || this.demo) return;
    if (herdrWindow() && !herdrWindow().visible) return;
    const liveTerminals = checking() ? [] : terminals();
    const activeSpaceId = focused()?.space ?? null;
    const activeSpace = spaces().find((s) => s.id === activeSpaceId) ?? null;
    const folderBase = (activeSpace?.folder || "").split("/").filter(Boolean).pop() || "";

    const candidate = selectAutoGrabCandidate(this.state.runs, {
      projects: this.state.projects,
      profiles: this.state.profiles,
      liveTerminals,
      launchedByRunId: this.launchedByRunId,
      autoLaunching: this.autoLaunching,
      autoPlanId: this.autoPlanId,
      folderBase,
      profileFilter: this.autoGrabProfileFilter,
    });
    if (!candidate) return;
    this.autoLaunching[candidate.id] = true;
    this.launchRun(cx, candidate);
  }

  launchRun(cx, targetRun) {
    const profile = findProfileForRun(targetRun, this.state.profiles, this.state.projects);
    const targetProject =
      this.state.projects.find((p) => p.id === targetRun.project_id) ?? null;
    const requiresRepo = Boolean(targetProject?.repo && targetProject.repo.trim());
    const targetSpace = resolveSpaceForProject(
      targetProject,
      spaces(),
      requiresRepo ? null : focused()?.space ?? null,
    );
    if (requiresRepo && !targetSpace) {
      delete this.autoLaunching[targetRun.id];
      this.state = {
        ...this.state,
        error: `No Herdr Space matches repo "${targetProject.repo}". Open that repository in Herdr before launching.`,
        notice: null,
      };
      cx.notify();
      return;
    }
    const options = {
      cwd: targetSpace?.folder || undefined,
      machine: targetSpace?.machine || undefined,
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
    const liveTerminals = checking() ? [] : terminals();
    const existingTerm = isLiveTerminalForRun(targetRun, liveTerminals);
    if (existingTerm) {
      delete this.autoLaunching[targetRun.id];
      this.launchedByRunId[targetRun.id] = existingTerm.address;
      this.lastLaunchedTerminal = existingTerm.address;
      this.state = {
        ...this.state,
        error: null,
        notice: `Skipped spawn for ${targetRun.id}: live terminal ${existingTerm.address} is already attached.`,
      };
      cx.notify();
      return;
    }

    this.state = { ...this.state, error: null, notice: `Claiming ${targetRun.id}…` };
    cx.notify();

    cx.spawn(async (spawnCx) => {
      let claimed = false;
      try {
        const claimedRun = await fetchJson(
          `${base}/runs/${encodeURIComponent(targetRun.id)}/claim`,
          { method: "POST", token: this.token },
        );
        claimed = true;
        if (claimedRun && claimedRun.id) {
          this.state = {
            ...this.state,
            mutationSeq: this.state.mutationSeq + 1,
            runs: this.state.runs.map((r) => (r.id === claimedRun.id ? claimedRun : r)),
            notice: `Launching ${targetRun.id} via hc…`,
          };
          spawnCx.notify();
        }

        let review = null;
        if (targetRun.project_id && targetRun.trigger_kind === "plan_review") {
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
          if (targetRun.project_id) {
            await fetchJson(
              `${base}/projects/${encodeURIComponent(targetRun.project_id)}/comments`,
              {
                method: "POST",
                token: this.token,
                body: {
                  body: `Launched run ${targetRun.id} in Herdr terminal ${addr}.`,
                  workflow_run_id: targetRun.workflow_run_id || null,
                  run_id: targetRun.id,
                },
              },
            ).catch(() => null);
          }
        }
        delete this.autoLaunching[targetRun.id];
        this.state = {
          ...this.state,
          error: null,
          notice: `Launched ${labelText}${where}.`,
        };
      } catch (err) {
        delete this.autoLaunching[targetRun.id];
        if (claimed) {
          await fetchJson(
            `${base}/runs/${encodeURIComponent(targetRun.id)}/release`,
            { method: "POST", token: this.token },
          ).catch(() => null);
          this.state = {
            ...this.state,
            mutationSeq: this.state.mutationSeq + 1,
            error: String(err?.message || err),
            notice: null,
          };
          this.poll(spawnCx, true);
        } else if (err?.status === 409) {
          this.state = {
            ...this.state,
            error: formatClaimConflict(targetRun.id, err),
            notice: null,
          };
          this.poll(spawnCx, true);
        } else {
          this.state = { ...this.state, error: String(err?.message || err), notice: null };
        }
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

  nudgeTerminal(cx, addr, targetRun) {
    if (!addr) return;
    const msg =
      targetRun?.trigger_kind === "plan_review"
        ? "Please finish reviewing the plan, update the spec with submit_plan_spec, resolve comments with resolve_spec_comment, and call finish_run."
        : "Please finish the task without stopping to ask, tick acceptance criteria checkboxes, call complete_step, and call finish_run.";
    cx.spawn(async (spawnCx) => {
      try {
        const res = await hc(["send", addr, msg]);
        if (!res || res.code !== 0) {
          throw new Error(res?.stderr?.trim() || `hc send failed (${res?.code ?? "?"})`);
        }
        this.state = { ...this.state, error: null, notice: `Nudged ${addr}.` };
      } catch (err) {
        this.state = { ...this.state, error: String(err?.message || err) };
      } finally {
        spawnCx.notify();
      }
    });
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
    const liveTerminals = checking() ? [] : terminals();
    const counts = summarizeCounts(this.state.projects, this.state.runs);
    const liveCount = liveTerminals.filter(
      (term) => term?.state === "live" && term?.labels?.["monkeys.run_id"],
    ).length;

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
          .child(label("Monkeys Runner").text_color(t.foreground).text_sm().font_semibold())
          .child(
            label(`${counts.queued} queued · ${counts.running} running · ${liveCount} live`)
              .text_color(t.muted)
              .text_xs(),
          ),
      )
      .child(
        h_flex()
          .gap(6)
          .child(
            actionBtn()
              .child(
                label(formatProfileFilterLabel(this.autoGrabProfileFilter, this.state.profiles))
                  .text_xs()
                  .text_color(
                    this.autoGrabProfileFilter === ALL_PROFILES ? t.muted : t.foreground,
                  ),
              )
              .px(8)
              .py(3)
              .rounded(5)
              .bg(t.surface)
              .border(1)
              .border_color(
                this.autoGrabProfileFilter === ALL_PROFILES ? t.border : t.accent,
              )
              .on_click((_, clickCx) => {
                this.autoGrabProfileFilter = nextProfileFilter(
                  this.autoGrabProfileFilter,
                  this.state.profiles,
                );
                const filterLabel = formatProfileFilterLabel(
                  this.autoGrabProfileFilter,
                  this.state.profiles,
                );
                this.state = {
                  ...this.state,
                  notice: `Auto-grab profile filter: ${filterLabel}.`,
                };
                if (this.autoGrab) this.maybeAutoGrab(clickCx);
                clickCx.notify();
              }),
          )
          .child(
            actionBtn()
              .child(
                label(this.autoGrab ? "Auto: on" : "Auto: off")
                  .text_xs()
                  .text_color(this.autoGrab ? t.accent_foreground : t.muted),
              )
              .px(8)
              .py(3)
              .rounded(5)
              .bg(this.autoGrab ? t.done : t.surface)
              .border(1)
              .border_color(this.autoGrab ? t.done : t.border)
              .on_click((_, clickCx) => {
                this.autoGrab = !this.autoGrab;
                const filterLabel = formatProfileFilterLabel(
                  this.autoGrabProfileFilter,
                  this.state.profiles,
                );
                this.state = {
                  ...this.state,
                  notice: this.autoGrab
                    ? `Auto-grab on (${filterLabel}) — launching queued runs matching this Space.`
                    : "Auto-grab off.",
                };
                if (this.autoGrab) this.maybeAutoGrab(clickCx);
                clickCx.notify();
              }),
          )
          .child(
            actionBtn()
              .child(label("Refresh").text_xs().text_color(t.foreground))
              .px(8)
              .py(3)
              .rounded(5)
              .bg(t.surface)
              .border(1)
              .border_color(t.border)
              .on_click((_, clickCx) => this.poll(clickCx, true)),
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

    const isActiveRun = (r) => r.status === "queued" || r.status === "running";
    const historyCount = this.state.runs.filter((r) => !isActiveRun(r)).length;
    const visibleRuns = this.showHistory
      ? this.state.runs
      : this.state.runs.filter((r) => {
          if (isActiveRun(r)) return true;
          const term = findTerminalForRun(r, liveTerminals);
          return Boolean(term && term.state === "live");
        });
    const { planReviews, buildRuns } = groupRuns(visibleRuns);

    const renderRunRow = (r, isBuildGroup) => {
      const info = describeRun(r, this.state.projects, this.state.profiles);
      const matchedTerm = findTerminalForRun(r, liveTerminals);
      const termAddr = matchedTerm?.address || this.launchedByRunId[r.id] || null;
      const termStatus = matchedTerm?.status || matchedTerm?.state || null;
      const termIsLive = matchedTerm ? matchedTerm.state === "live" : Boolean(termAddr);
      const isPlanBuild = isBuildGroup && r.trigger_kind === "plan_build";
      const stalled = stalledReason(r, matchedTerm);
      const statusLabel = stalled ? `stalled · ${stalled}` : r.status;
      const statusColor = stalled
        ? t.blocked
        : r.status === "running"
          ? t.working
          : r.status === "failed"
            ? t.blocked
            : r.status === "completed"
              ? t.done
              : t.muted;
      const canLaunch = r.status === "queued" || r.status === "failed" || Boolean(stalled);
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
        if (termIsLive && stalled) {
          rightControls.child(
            actionBtn()
              .px(6)
              .py(2)
              .rounded(4)
              .bg(t.surface)
              .border(1)
              .border_color(t.accent)
              .on_click((_, clickCx) => this.nudgeTerminal(clickCx, termAddr, r))
              .child(label("Nudge").text_xs().text_color(t.accent)),
          );
        }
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
            .px(8)
            .py(2)
            .rounded(4)
            .bg(t.accent)
            .on_click((_, clickCx) => this.launchRun(clickCx, r))
            .child(label(termAddr ? "Re-launch" : "Launch").text_xs().text_color(t.accent_foreground)),
        );
      }

      const rowBody = v_flex()
        .gap(4)
        .child(
          h_flex()
            .justify_between()
            .items_center()
            .gap(6)
            .child(label(info.title).text_xs().text_color(t.foreground).font_semibold())
            .child(label(statusLabel).text_xs().text_color(statusColor)),
        )
        .child(
          h_flex()
            .justify_between()
            .items_center()
            .gap(6)
            .child(label(info.subtitle).text_xs().text_color(t.muted))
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
        .px(10)
        .py(8)
        .rounded(6)
        .bg(isPlanBuild ? t.raised : t.surface)
        .border(1)
        .border_color(stalled ? t.blocked : isPlanBuild ? t.accent : t.border)
        .child(rowBody);
    };

    const body = v_flex().flex_1().p(12).gap(14).overflow_y_scroll();

    const activeProjects = this.state.projects.filter((proj) => !proj.archived_at);
    if (activeProjects.length > 0) {
      const autoRow = h_flex().gap(5).items_center().flex_wrap();
      autoRow.child(label("Auto-grab:").text_xs().text_color(t.dim));
      autoRow.child(
        actionBtn()
          .px(7)
          .py(2)
          .rounded(4)
          .bg(this.autoGrab && !this.autoPlanId ? t.done : t.surface)
          .border(1)
          .border_color(this.autoGrab && !this.autoPlanId ? t.done : t.border)
          .on_click((_, clickCx) => {
            if (this.autoGrab && !this.autoPlanId) {
              this.autoGrab = false;
              this.state = { ...this.state, notice: "Auto-grab off." };
            } else {
              this.autoGrab = true;
              this.autoPlanId = null;
              this.state = { ...this.state, notice: "Auto-grab on — matching active Space." };
              this.maybeAutoGrab(clickCx);
            }
            clickCx.notify();
          })
          .child(
            label("Space")
              .text_xs()
              .text_color(this.autoGrab && !this.autoPlanId ? t.accent_foreground : t.muted),
          ),
      );
      for (const proj of activeProjects.slice(0, 6)) {
        const selected = this.autoGrab && this.autoPlanId === proj.id;
        autoRow.child(
          actionBtn()
            .px(7)
            .py(2)
            .rounded(4)
            .bg(selected ? t.done : t.surface)
            .border(1)
            .border_color(selected ? t.done : t.border)
            .on_click((_, clickCx) => {
              if (selected) {
                this.autoGrab = false;
                this.autoPlanId = null;
                this.state = { ...this.state, notice: "Auto-grab off." };
              } else {
                this.autoGrab = true;
                this.autoPlanId = proj.id;
                this.state = {
                  ...this.state,
                  notice: `Auto-grab on — watching ${proj.name}.`,
                };
                this.maybeAutoGrab(clickCx);
              }
              clickCx.notify();
            })
            .child(
              label(proj.name.length > 22 ? `${proj.name.slice(0, 21)}…` : proj.name)
                .text_xs()
                .text_color(selected ? t.accent_foreground : t.muted),
            ),
        );
      }
      body.child(autoRow);
    }

    const buildSection = v_flex().gap(6);
    buildSection.child(
      h_flex()
        .justify_between()
        .items_center()
        .child(label(`Build Runs (${buildRuns.length})`).text_xs().text_color(t.foreground).font_semibold())
        .child(label("Active Space cwd").text_xs().text_color(t.dim)),
    );
    if (buildRuns.length === 0) {
      buildSection.child(
        div()
          .px(10)
          .py(10)
          .rounded(6)
          .bg(t.surface)
          .border(1)
          .border_color(t.border)
          .child(
            label("No queued build runs. Start a build from Infinite Monkeys.")
              .text_xs()
              .text_color(t.muted),
          ),
      );
    } else {
      for (const r of buildRuns.slice(0, 12)) {
        if (Date.now() - t0 > RENDER_BUDGET_MS) break;
        buildSection.child(renderRunRow(r, true));
      }
    }
    body.child(buildSection);

    const reviewSection = v_flex().gap(6);
    reviewSection.child(
      label(`Plan Reviews (${planReviews.length})`).text_xs().text_color(t.foreground).font_semibold(),
    );
    if (planReviews.length === 0) {
      reviewSection.child(
        div()
          .px(10)
          .py(10)
          .rounded(6)
          .bg(t.surface)
          .border(1)
          .border_color(t.border)
          .child(label("No pending plan reviews.").text_xs().text_color(t.muted)),
      );
    } else {
      for (const r of planReviews.slice(0, 8)) {
        if (Date.now() - t0 > RENDER_BUDGET_MS) break;
        reviewSection.child(renderRunRow(r, false));
      }
    }
    body.child(reviewSection);

    if (historyCount > 0) {
      body.child(
        h_flex()
          .justify_center()
          .pt(2)
          .child(
            actionBtn()
              .px(10)
              .py(4)
              .rounded(5)
              .bg(t.surface)
              .border(1)
              .border_color(t.border)
              .on_click((_, clickCx) => {
                this.showHistory = !this.showHistory;
                clickCx.notify();
              })
              .child(
                label(
                  this.showHistory
                    ? "Hide completed / failed / canceled"
                    : `Show history (${historyCount})`,
                )
                  .text_xs()
                  .text_color(t.muted),
              ),
          ),
      );
    }

    return v_flex()
      .size_full()
      .bg(t.background)
      .child(header)
      .child(banners)
      .child(body);
  }
}
