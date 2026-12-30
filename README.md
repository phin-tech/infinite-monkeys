# Infinite Monkeys

Plan, schedule, and multi-agent workflow server written in Rust (`monkeys` binary, Apache-2.0).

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
