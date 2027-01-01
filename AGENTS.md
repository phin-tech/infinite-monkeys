# Infinite Monkeys — Agent Guidelines

## Core Architectural Principle: Server Authoritative, Clients Thin

- **The server (`monkeys serve`, also embedded in the Tauri desktop app) is the single source of truth** for plans, specs, revisions, comments, tasks (`issues`), dependencies (`links`), workflows, schedules, `agent_types`, `agent_profiles`, and the durable `runs` queue.
- **Keep clients thin.** The web UI (`web/`) and the Herdr desktop mod (`workers/herdr/infinite-monkeys/`) must NOT hardcode agent CLI flags, permission mappings, fallback agent definitions, or duplicate server business logic.
  - Define agent CLI flags (e.g., `model_flag`, `prompt_flag`, `print_prompt_flag`, `ask_args`, `auto_edit_args`, `yolo_args`, `sandbox_off_args`, `effort_flag`, `mcp_approve_args`, `extra_args`) in `agent_types` on the server.
  - Define role defaults (`plan_review`, `build`, `code_review`, or custom roles) in `agent_profiles` on the server.
  - If a client encounters an unknown agent type or missing profile, fail loudly with a clear message pointing to **Settings** rather than guessing defaults.
- **Do not spawn coding agents inside the server process.** The server stores state and orchestrates the `runs` queue; external pull-based runners (such as the Herdr mod calling `hc run --bg`) claim runs and launch agents in the user's real shell environment.
- **Runner workspace contract.** Plans must have `repo` (and `default_branch`) set before starting a build (`POST /projects/:id/build`). Clients/runners are responsible for provisioning a clean working space for `repo` (matching checkout, git worktree, clone, or container) — the server does not dictate how.

## Schema & Safety Rules

- `Db` supports both SQLite and Postgres (`src/db.rs`, `src/store.rs`). Keep new migrations in sync across both (`V2_TABLES` + `migrate_vN` in `src/store.rs`, `POSTGRES_V2_SCHEMA` + versioned migration in `src/db.rs`).
- Use only `TEXT`, `BIGINT`/`INTEGER`, and `REAL`/`DOUBLE PRECISION` columns — `DbRow::from_postgres` rejects `JSONB`, `TIMESTAMPTZ`, `UUID`, `BYTEA`, and `TEXT[]`.
- Render user/agent Markdown with native Svelte AST components (no `{@html}`).
- In `workers/herdr/infinite-monkeys/`, keep `model.js` 100% pure (zero `herdr` or `gpui-kit` imports) so `node --test model.test.mjs` runs standalone. Always copy (never symlink) into `~/.config/herdr-app/mods/infinite-monkeys/`.

## Verification

- **Always add a regression test** for every bug fix or behavior change (covering the failing case before or alongside the fix) and run the relevant test suite before finishing.
- Backend: `cargo test --lib && cargo clippy --all-targets -- -D warnings`
- Web UI: `npm --prefix web run check && npm --prefix web run build`
- Herdr mod: `node --test workers/herdr/infinite-monkeys/model.test.mjs && herdr-app check ~/.config/herdr-app/mods/infinite-monkeys`
- Desktop app rebuild (only when backend or embedded bundle changes): `just build-desktop`
- Fast UI iteration: `just dev-web` (Vite HMR on `http://localhost:5173` proxying to `http://127.0.0.1:8088`)
