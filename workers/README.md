# Workers

External pull-based runners that claim and execute queued `runs` from an Infinite Monkeys server (local desktop app or hosted server). The server itself never spawns coding agents.

## Worker Contract

See [`worker.schema.json`](worker.schema.json) for the JSON Schema (Draft 2020-12) covering every request/response payload below.

1. **Heartbeat** — Periodically `POST /workers/heartbeat` with `{ name, kind, repos, status }` so the server tracks online workers and which repositories each can provision.
2. **Claim** — Claim queued runs atomically via `POST /runs/:id/claim` (or long-poll `POST /runs/next`).
3. **Provision workspace** — Plans must have `repo` (and `default_branch`) set before starting a build. Each worker decides how to provide a clean workspace for that repo (matching local checkout, git worktree, clone, or container).
4. **Launch & read server config** — Read `GET /agent-types` and `GET /agent-profiles` for authoritative CLI flags (`model_flag`, `prompt_flag`, `print_prompt_flag`, `ask_args`, `auto_edit_args`, `yolo_args`, `sandbox_off_args`, `effort_flag`, `mcp_approve_args`, `extra_args`). Do not hardcode CLI flags in workers.
5. **Finish** — Close runs via `POST /runs/:id/finish` with `outcome` (`done` | `approved` | `changes_requested` | `failed`), optional comment/error, and token usage/cost.

## Included Workers

- **`herdr/infinite-monkeys/`** — Native GPUI-Kit **Monkeys Runner** mod for the Herdr desktop app (`hc run --bg --outlive-parent`).
