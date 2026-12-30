# Python Process Spawner Worker

A minimal, zero-dependency Python worker that polls `POST /runs/next`, reads `GET /agent-types` and `GET /agent-profiles` from the server (never hardcoding CLI flags), auto-clones repos into isolated git worktrees, spawns up to `--max-workers` subprocesses, and reports exit status to `POST /runs/:id/finish`.

## Usage

```bash
python3 workers/spawner/spawner.py --server http://127.0.0.1:8088 --max-workers 2
```

No `--repo` flag is required — for any project with `repo` set, the worker automatically clones it once under `--workspace-dir/repos/` and creates an isolated git worktree per run under `--workspace-dir/worktrees/<run_id>` on branch `task/<issue_id>` (or `run/<run_id>`).

Options:
- `--max-workers N` — cap concurrent subprocesses (default `2`)
- `--workspace-dir PATH` — cache & worktree directory (default `~/.local/share/infinite-monkeys/workspaces`)
- `--repo owner/repo=/path` — optional override to use an existing local checkout instead of auto-cloning
- `--log-dir PATH` — per-run stdout/stderr log directory (default `/tmp/monkeys-spawner-logs`)
- `--dry-run` — print resolved argv without spawning or cloning
- `--once` — perform a single poll pass and exit

## Tests

```bash
python3 -m unittest workers/spawner/test_spawner.py
```
