# Infinite Monkeys

Plan, schedule, and multi-agent workflow server & macOS desktop app written in Rust (`monkeys` binary, Apache-2.0).

## Install the macOS App

Infinite Monkeys ships as a **signed and Apple-notarized** macOS desktop app with an embedded local server and built-in worker manager:

1. Download **`Infinite Monkeys_0.2.0_aarch64.dmg`** from the [latest GitHub Release](https://github.com/phin-tech/infinite-monkeys/releases/latest).
2. Open the `.dmg` and drag **Infinite Monkeys.app** into your **Applications** folder.
3. Launch **Infinite Monkeys** from Applications (or Spotlight).

> **Tip:** To also use the `monkeys` CLI from your terminal, build and copy it to `~/.local/bin/monkeys` (or run `cargo install --path .`).

## Getting Started Tutorial

On first launch (or anytime via **Settings → Run Onboarding Wizard**), the guided wizard walks you through setting up your local agents, worker, and a zero-cost multi-step demo run.

### 1. Detect Available Agents

The wizard scans your `PATH` and common tool directories (`~/.local/bin`, `~/.bun/bin`, `~/.cargo/bin`, `/opt/homebrew/bin`, etc.) for supported coding agent CLIs (`claude`, `codex`, `gemini`, `agy`, `omp`, `opencode`, `cursor-agent`).

![Detect Available Agents](docs/screenshots/onboarding-agents.png)

### 2. Choose a Style & Install Presets

**Agent Types** define how to invoke each CLI binary; **Presets (Agent Profiles)** bind an agent type to a role (`build`, `plan_review`, `code_review`) with permission and effort settings. Pick a style (*Balanced Team*, *All Detected Builders*, or *Review-Only*) and install the matching presets in one click.

![Install Agent Presets](docs/screenshots/onboarding-presets.png)

### 3. Launch a Local Worker

The server manages plans and queues runs; a **Worker** claims queued runs and executes agents in your real shell. In the macOS app, click **Start Local Worker Now** and optionally enable **Launch local worker automatically on app startup**. (In web-only mode, copy and run the `monkeys worker` command.)

![Launch Local Worker](docs/screenshots/onboarding-worker.png)

### 4. Run the Multi-Step Demo (Zero Tokens)

Click **Run Multi-Step Demo** to execute a real 3-step workflow (**1. Draft Plan → 2. Implement Changes → 3. Code Review**) using the built-in deterministic `monkeys demo-agent` — no API keys or GitHub repo required.

![Multi-Step Demo Run](docs/screenshots/onboarding-demo.png)

Click **Open Live Run in Workflows** to inspect the visual workflow graph, step transitions, and live run logs in the **Workflows** tab:

![Live Workflows Canvas](docs/screenshots/workflows-live.png)

When you're done exploring, click **Clean up demo data** in the wizard to remove the sample workflow and project.

## Building & Running a Spec (End-to-End)

Once your presets and worker are ready, the core Infinite Monkeys loop is **Author Spec → Approve → Run Workflow**:

### 1. Author & Review a Spec

Create a new Plan in the **Plans** tab with a Markdown spec, target repository, default branch, and acceptance criteria. You can iterate on the spec with an interactive agent or reviewer until it's ready to ship.

![Author and Review a Plan Spec](docs/screenshots/plan-spec.png)

### 2. Approve & Launch the Build

Approve the plan and click **Start Build** (or launch a workflow against it). Your local worker claims each step in order and streams live progress in the **Execution** tab.

![Live Plan Execution Pipeline](docs/screenshots/plan-running.png)

### 3. Inspect the Completed Workflow Run

Follow the full multi-step graph, per-step outcomes, and run logs in **Workflows** (or drill into individual runs in **Runs**).

![Completed Multi-Step Workflow Run](docs/screenshots/plan-completed.png)

## Features

- **Plans** — Author project DAGs with milestones, `blocked_by` dependencies, checkbox acceptance criteria, reviewer approval gates, and readiness/bottleneck exports.
- **Schedules** — Trigger queued Runs on cron schedules or Issue state transitions, with optional outbound webhook notifications.
- **Visual Multi-Agent Workflows** — Design and run multi-step workflows in the embedded web UI canvas, with review→implement loop-backs, comment handoffs, and `max_loops`/`budget_usd` safety caps.
- **Token Cost Tracking** — Record per-run model and token usage (`input_tokens`, `output_tokens`, `cache_read_tokens`, optional `cost_usd`) for workflow cost rollups and budget guards.
- **Remote MCP** — Streamable HTTP MCP endpoint (`POST /mcp`) exposing tools, resources (`monkeys://plans`, `monkeys://ready`, `monkeys://plan/{project}`, `monkeys://issue/{id}`), and prompts.
- **SQLite or Postgres** — Embedded SQLite (`--db` / `MONKEYS_DB_PATH`) with automatic migrations, or Postgres (`--database-url` / `MONKEYS_DATABASE_URL`).
- **Authelia / OIDC Sign-In** — Authorization Code + PKCE login with `HttpOnly` session cookies (`imk_session`), alongside SHA-256-hashed agent bearer tokens (`imk_...`).

## Quickstart

Start the server locally with SQLite (defaults to `monkeys.sqlite`) and no auth (loopback only):

```sh
monkeys serve --no-auth --listen 127.0.0.1:8088
```

Or require agent bearer tokens:

```sh
monkeys agent add builder --db work.sqlite
monkeys serve --db work.sqlite --listen 127.0.0.1:8080
```

Or with Postgres:

```sh
monkeys serve --database-url postgres://user:pass@host/monkeys --listen 0.0.0.0:8080
```

To enable OpenID Connect sign-in (such as Authelia):

```sh
monkeys serve --db work.sqlite --listen 0.0.0.0:8080 \
  --public-url https://monkeys.example.test \
  --oidc-issuer https://auth.example.test \
  --oidc-client-id infinite-monkeys \
  --oidc-client-secret-file /etc/infinite-monkeys/CLIENT_SECRET
```

Revoke an agent token at any time:

```sh
monkeys agent revoke builder --db work.sqlite
```

### Environment Variables

| Flag | Environment variable |
| --- | --- |
| `--db` | `MONKEYS_DB_PATH` (defaults to `monkeys.sqlite`) |
| `--database-url` | `MONKEYS_DATABASE_URL` |
| `--no-auth` | `MONKEYS_NO_AUTH` (loopback only; `1`/`true`/`yes`) |
| `--public-url` | `MONKEYS_PUBLIC_URL` |
| `--oidc-issuer` | `MONKEYS_OIDC_ISSUER` |
| `--oidc-client-id` | `MONKEYS_OIDC_CLIENT_ID` |
| `--oidc-client-secret-file` | `MONKEYS_OIDC_CLIENT_SECRET_FILE` |
| — | `MONKEYS_GITHUB_CLI` (defaults to using `gh auth token` when available; set `0`/`false`/`no` to disable) |

## Key Endpoints

All endpoints except `GET /healthz` require either an agent bearer token (`Authorization: Bearer imk_...`) or a signed-in session cookie (`imk_session`).

- **Health & Identity**: `GET /healthz`, `GET /me`
- **Web UI & Auth**: `GET /`, `GET /login`, `GET /auth/callback`, `POST /logout`
- **MCP (Streamable HTTP)**: `POST /mcp`
- **Plans / Projects**: `GET|POST /projects`, `GET|PATCH /projects/:id`, `POST /projects/:id/steps`, `GET /projects/:id/status`, `GET /projects/:id/export`, `POST /projects/:id/approve`, `POST /projects/:id/next`, `GET /projects/:id/events`
- **Issues**: `GET|POST /issues`, `GET|PATCH /issues/:id`, `POST /issues/:id/claim`, `POST /issues/:id/renew`, `POST /issues/:id/release`, `POST /issues/:id/check`, `POST /issues/:id/complete`, `GET|POST /issues/:id/comments`, `GET|POST|DELETE /issues/:id/links`, `GET|POST|DELETE /issues/:id/attachments`, `GET /issues/:id/events`
- **Run Queue**: `GET /runs`, `POST /runs/next` (long-poll capable), `GET /runs/:id`, `POST /runs/:id/renew`, `POST /runs/:id/finish`, `POST /runs/:id/cancel`
- **Schedules**: `GET|POST /schedules`, `GET|PATCH|DELETE /schedules/:id`, `POST /schedules/:id/trigger`, `GET /schedules/:id/runs`
- **Workflows**: `GET|POST /workflows`, `GET|PUT|DELETE /workflows/:id`, `POST /workflows/:id/start`, `GET /workflow-runs`, `GET /workflow-runs/:id`, `POST /workflow-runs/:id/resume`, `POST /workflow-runs/:id/cancel`

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```
