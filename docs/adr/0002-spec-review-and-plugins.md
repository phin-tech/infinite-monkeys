---
status: proposed
---

# Plan spec review rounds and executable plugins reuse the Run queue

Infinite Monkeys already stores `projects.spec`, enforces `approval_status == approved` before `next_step`, exposes
a durable `runs` queue with leases and long-polling, and serves Streamable HTTP MCP. Yet in the web UI, `spec` is a
read-only collapsed `<details>` box, and `POST /projects/:id/approve` overwrites a single `approval_note` column with
no history, no inline feedback, and no way to deliver feedback to either an MCP agent or a local/server program.

This ADR defines one shared **spec review round** contract plus one **out-of-process executable plugin** runner
that works identically on a developer's laptop and against a hosted server.

## Decisions

### 1. Schema (`migrate_v11` in SQLite and Postgres)

All new columns use only `TEXT`, `BIGINT`, and `INTEGER`/`DOUBLE PRECISION` to satisfy `DbRow::from_postgres`
(which rejects `JSONB`, `TIMESTAMPTZ`, `UUID`, `BYTEA`, and `TEXT[]`).

- `projects`:
  - `spec_version BIGINT NOT NULL DEFAULT 1`
  - `review_agent TEXT` (optional target agent/plugin name, e.g. `claude-reviewer`)
- `project_spec_revisions`:
  - `(project_id TEXT NOT NULL, version BIGINT NOT NULL, spec TEXT NOT NULL, actor TEXT NOT NULL, created_at BIGINT NOT NULL, PRIMARY KEY (project_id, version))`
  - Stores immutable snapshots only; unified line diffs are computed on read so snapshots and diffs cannot drift.
- `spec_comments`:
  - `id TEXT PRIMARY KEY` (prefixed `SCM-...`)
  - `project_id TEXT NOT NULL`
  - `spec_version BIGINT NOT NULL`
  - `heading TEXT` (nullable)
  - `quote TEXT` (nullable; primary anchor alongside `heading`)
  - `line_start BIGINT` (nullable; best-effort display hint only)
  - `body TEXT NOT NULL`
  - `author TEXT NOT NULL`
  - `status TEXT NOT NULL DEFAULT 'open'` (`open` | `resolved`)
  - `resolution_note TEXT`
  - `created_at BIGINT NOT NULL`
  - `resolved_at BIGINT`
  - `resolved_by TEXT`

### 2. Optimistic Concurrency & Approval Semantics

- `update_project` (when `spec` changes) and `plan::submit_review` accept `base_spec_version: Option<i64>`.
- When supplied and not equal to `projects.spec_version`, return `409 Conflict` (`WorkError::Conflict`).
- Every `spec` change increments `spec_version` and writes a row to `project_spec_revisions`.
- In an atomic review round that *both* edits `spec` and submits new `spec_comments`, those comments anchor to the
  new post-edit `spec_version`.
- The web UI tracks dirty edit state against `spec_version` so the 10-second `GET /projects` poll never overwrites
  unsaved typing.

### 3. Unified Review Round Operations & Endpoints

All review submissions (HTTP and MCP) go through `plan::submit_review` so event recording, lifecycle triggers,
and webhook delivery stay consistent.

- `POST /projects/:id/reviews` — atomic review round:
  - Request: `{ status?: "draft"|"approved"|"changes_requested", note?: string, spec?: string, base_spec_version?: number, comments?: [{ heading?, quote?, line_start?, body }], resolve_comments?: [{ id, resolution_note? }] }`
  - Records `"plan_reviewed"` event, updates `approval_status`/`approval_note`, triggers `TriggerEventKind::PlanApproved`
    (when `approved`) or `TriggerEventKind::PlanChangesRequested` (when `changes_requested`), and if `review_agent`
    is set on `changes_requested`, enqueues a durable `Run` (`trigger_kind: "plan_review"`, `issue_id: null`).
- `POST /projects/:id/approve` — kept for backwards compatibility; delegates to `plan::submit_review`.
- `GET /projects/:id/reviews?after_version=N` — returns `project_id`, `spec_version`, `approval_status`,
  `approval_note`, `spec`, `after_version`, `spec_diff` (unified line diff computed on read), `revisions[]`, and
  `comments[]`.
- `PATCH /projects/:id/comments/:cid` — resolve or reopen an inline spec comment (`{ status: "open"|"resolved", resolution_note? }`).

### 4. MCP Wait & CLI Wait (No Deadlocks, No Wake Storms)

- `POST /mcp` executes `mcp::handle` while holding the process-wide `Mutex<Store>`. Therefore
  `wait_for_plan_review(project, after_version?, wait_seconds?)` must **never** sleep inside `mcp.rs`.
- `src/lib.rs` handles MCP wait requests in the same `Condvar::wait_timeout` loop as `POST /runs/next`, releasing
  `MutexGuard<Store>` while waiting.
- `wait_seconds` is capped at **20 seconds** (default 20) so responses return `{ timed_out: true, spec_version }`
  before typical 30s–60s client/proxy timeouts.
- `HttpOutcome` carries an explicit `mutated: bool` flag (or `is_wait_route` guard) so read-only `POST /mcp` calls
  and timed-out waiters do **not** call `cvar.notify_all()` and trigger wake storms.
- Add `monkeys plan wait <project>` as a zero-LLM-token blocking CLI loop for terminal agents.

### 5. Out-of-Process Executable Plugins (Unified on `runs`)

- **No separate `plugin_runs` table or unbounded detached threads.** Plugins run through the existing durable `runs`
  queue (`trigger_kind: "plan_review"`), giving bounded concurrency and lease-based crash recovery.
- **Discovery:** `--plugins-dir` / `MONKEYS_PLUGINS_DIR` (also honored in `serve_local` for Tauri). Each plugin lives
  in its own subdirectory with `plugin.json` (reusing `serde_json`; no new `toml` crate):
  ```json
  {
    "id": "claude-reviewer",
    "name": "Claude Plan Reviewer",
    "description": "Optional summary",
    "command": ["./run.sh"],
    "hooks": ["plan_review"],
    "timeout_secs": 300,
    "env_passthrough": ["ANTHROPIC_API_KEY"]
  }
  ```
- **Security & Portability:**
  - Canonicalize `plugin_dir` *before* checking `canonical_cmd.starts_with(&canonical_plugin_dir)` (handles macOS
    `/var` → `/private/var`).
  - Execute `command` directly via `std::process::Command` (argv array, never `sh -c`), `current_dir` = plugin dir.
  - `env_clear()` + minimal OS vars + scoped `MONKEYS_*` context vars + explicit `env_passthrough`, with a hard
    denylist for `MONKEYS_DATABASE_URL`, `MONKEYS_OIDC_*`, `MONKEYS_GITHUB_APP_*`, `LD_PRELOAD`, `DYLD_*`, `BASH_ENV`.
  - Under `unsafe_code = "deny"`, use `std::os::unix::process::CommandExt::process_group(0)` so timed-out trees can
    be terminated cleanly. Write `stdin` on a separate thread; drain `stdout` and `stderr` concurrently with byte caps
    and channel `recv_timeout` after kill so surviving grandchildren cannot deadlock readers.
- **Protocol:** JSON payload on `stdin`, JSON result on `stdout` (`{ status: "done"|"accepted", updated_spec?, resolved_comments?: [...], note? }`), logs on `stderr` (truncated).
- **Local & Hosted Parity:**
  - The hosted `Dockerfile` is `debian:bookworm-slim` with only `/usr/local/bin/monkeys`, so `monkeys plugin-worker --plugins-dir ... --server ...` is the primary hosted path (claiming `runs` outbound over HTTPS).
  - Passing `--plugins-dir` to `monkeys serve` (or `serve_local`) runs the **exact same** bounded worker loop in-process.
- **Metadata API:** `GET /plugins` exposes metadata only (`id`, `name`, `description`, `hooks` — never paths or secrets). Add `/plugins` to `web/vite.config.ts` proxy prefixes.

### 6. XSS-Safe Spec UI

- `web/src/components/PlansView.svelte` promotes Spec to a first-class tab/panel alongside Issues.
- Markdown is rendered via native Svelte `{#each}` DOM nodes (zero `{@html}`), matching the repo's zero-runtime-dep
  frontend and preventing XSS from untrusted agent/plugin specs.
- Supports dirty-aware Edit mode (`base_spec_version`), click-to-comment draft tray anchored to heading/quote,
  diff view against a prior revision, and a single atomic Submit Review bar (Approve / Request Changes).

## Considered Options

- **Separate `plugin_runs` table with detached `std::thread::spawn`.** Rejected: duplicates `runs`, adds no
  concurrency cap or crash recovery, and diverges between local and hosted deployments.
- **WebAssembly plugins (`wasmtime`/`extism`).** Deferred: heavier dependency/authoring cost than executable
  scripts; can be added later behind the same JSON hook contract if single-file uploadable plugins are needed.
- **HTTP/webhook-only plugins.** Already supported by `schedules` webhooks; executable plugins cover local scripts
  and developer laptops without running a separate HTTP daemon.
- **Raw `{@html}` Markdown library.** Rejected: introduces XSS risk in a UI holding session cookies and bearer
  tokens; a tiny structured Markdown parser rendered with Svelte templates is safer and enables exact block anchoring.
