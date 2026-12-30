#!/usr/bin/env python3
"""Zero-dependency pull-based process spawner worker for Infinite Monkeys.

Follows the server-authoritative contract in workers/README.md:
- Sends periodic POST /workers/heartbeat
- Only claims new runs when active subprocesses < --max-workers
- Reads GET /agent-types and GET /agent-profiles (zero hardcoded CLI flags)
- Fails loudly pointing to Settings when a profile or agent type is missing
- Reports POST /runs/:id/finish with exit status and truncated output
"""

from __future__ import annotations

import argparse
import json
import os
import signal
import subprocess
import sys
import time
import urllib.error
import urllib.request
from dataclasses import dataclass
from typing import Any


class ConfigError(RuntimeError):
    """Raised when a required agent profile or agent type is missing on the server."""


@dataclass
class ActiveJob:
    run_id: str
    agent_name: str
    process: subprocess.Popen[str]
    started_at: float
    log_path: str


def resolve_profile(agent_name: str, profiles: list[dict[str, Any]]) -> dict[str, Any]:
    """Match a run's agent_name to a server agent_profile by label, id, or agent."""
    needle = agent_name.strip().lower()
    for profile in profiles:
        if str(profile.get("label", "")).strip().lower() == needle:
            return profile
        if str(profile.get("id", "")).strip().lower() == needle:
            return profile
    for profile in profiles:
        if str(profile.get("agent", "")).strip().lower() == needle:
            return profile
    raise ConfigError(
        f"No agent profile matches '{agent_name}'. Configure it in Settings before running."
    )


def resolve_agent_type(
    profile: dict[str, Any], agent_types: list[dict[str, Any]]
) -> dict[str, Any]:
    """Match a profile's agent field to an authoritative agent_type record."""
    agent_id = str(profile.get("agent", "")).strip()
    for entry in agent_types:
        if entry.get("id") == agent_id:
            return entry
    raise ConfigError(
        f"Unknown agent type '{agent_id}' referenced by profile "
        f"'{profile.get('label') or profile.get('id')}'. Configure it in Settings."
    )


def build_command(
    agent_type: dict[str, Any], profile: dict[str, Any], prompt: str
) -> list[str]:
    """Build subprocess argv strictly from server-supplied agent_type + profile."""
    binary = agent_type.get("bin")
    if not binary:
        raise ConfigError(
            f"Agent type '{agent_type.get('id')}' is missing 'bin'. Fix it in Settings."
        )

    argv: list[str] = [str(binary)]
    argv.extend(str(x) for x in (agent_type.get("subcommand") or []))

    perm = str(profile.get("permission_mode") or "").strip().lower()
    if perm == "yolo":
        argv.extend(str(x) for x in (agent_type.get("yolo_args") or []))
    elif perm in ("auto_edit", "auto-edit", "write"):
        argv.extend(str(x) for x in (agent_type.get("auto_edit_args") or []))
    elif perm == "ask":
        argv.extend(str(x) for x in (agent_type.get("ask_args") or []))

    sandbox = str(profile.get("sandbox") or "").strip().lower()
    if sandbox in ("off", "disabled", "none"):
        argv.extend(str(x) for x in (agent_type.get("sandbox_off_args") or []))

    argv.extend(str(x) for x in (agent_type.get("mcp_approve_args") or []))

    model = profile.get("model")
    model_flag = agent_type.get("model_flag")
    if model and model_flag:
        argv.extend([str(model_flag), str(model)])

    effort = profile.get("effort")
    effort_flag = agent_type.get("effort_flag")
    if effort and effort_flag:
        argv.extend([str(effort_flag), str(effort)])

    argv.extend(str(x) for x in (agent_type.get("extra_args") or []))

    prompt_flag = agent_type.get("print_prompt_flag") or agent_type.get("prompt_flag")
    if prompt_flag:
        argv.extend([str(prompt_flag), prompt])
    else:
        argv.append(prompt)

    return argv


def parse_repo_mappings(entries: list[str]) -> dict[str, str]:
    mapping: dict[str, str] = {}
    for raw in entries:
        if "=" not in raw:
            raise ValueError(f"Invalid --repo mapping '{raw}' (expected owner/repo=/path)")
        repo, path = raw.split("=", 1)
        mapping[repo.strip()] = os.path.abspath(os.path.expanduser(path.strip()))
    return mapping


def normalize_repo_slug(repo: str) -> str:
    """Turn 'owner/repo' or 'https://github.com/owner/repo' into 'owner/repo'."""
    text = repo.strip().rstrip("/")
    if text.endswith(".git"):
        text = text[:-4]
    for prefix in ("https://github.com/", "http://github.com/", "git@github.com:"):
        if text.startswith(prefix):
            return text[len(prefix) :]
    return text


def ensure_workspace(
    repo: str | None,
    default_branch: str,
    run_id: str,
    issue_id: str | None,
    repo_map: dict[str, str],
    workspace_dir: str,
    default_cwd: str,
) -> str:
    """Return a clean cwd for a run, auto-cloning and creating a worktree if unmapped."""
    if not repo:
        return default_cwd

    slug = normalize_repo_slug(repo)
    if slug in repo_map:
        return repo_map[slug]

    os.makedirs(workspace_dir, exist_ok=True)
    cache_dir = os.path.join(workspace_dir, "repos", slug.replace("/", "__"))
    if not os.path.isdir(os.path.join(cache_dir, ".git")):
        os.makedirs(os.path.dirname(cache_dir), exist_ok=True)
        clone_url = f"https://github.com/{slug}.git"
        subprocess.run(["git", "clone", clone_url, cache_dir], check=True)
    else:
        subprocess.run(["git", "-C", cache_dir, "fetch", "origin", default_branch], check=True)

    branch_name = f"task/{issue_id}-{run_id}" if issue_id else f"run/{run_id}"
    worktree_dir = os.path.join(workspace_dir, "worktrees", run_id)
    os.makedirs(os.path.dirname(worktree_dir), exist_ok=True)
    if os.path.isdir(worktree_dir):
        subprocess.run(
            ["git", "-C", cache_dir, "worktree", "remove", "--force", worktree_dir],
            check=False,
        )
    subprocess.run(
        [
            "git",
            "-C",
            cache_dir,
            "worktree",
            "add",
            "-B",
            branch_name,
            worktree_dir,
            f"origin/{default_branch}",
        ],
        check=True,
    )
    return worktree_dir


def tail_file(path: str, max_chars: int = 2000) -> str:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as handle:
            content = handle.read()
    except OSError:
        return ""
    if len(content) <= max_chars:
        return content.strip()
    return content[-max_chars:].strip()


class MonkeysClient:
    def __init__(self, base_url: str, token: str | None = None, timeout: float = 30.0):
        self.base_url = base_url.rstrip("/")
        self.token = token
        self.timeout = timeout

    def request(
        self,
        method: str,
        path: str,
        body: dict[str, Any] | None = None,
        timeout: float | None = None,
    ) -> Any:
        url = f"{self.base_url}{path}"
        data = json.dumps(body).encode("utf-8") if body is not None else None
        headers = {"Accept": "application/json"}
        if data is not None:
            headers["Content-Type"] = "application/json"
        if self.token:
            headers["Authorization"] = f"Bearer {self.token}"

        req = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=timeout or self.timeout) as resp:
                raw = resp.read().decode("utf-8")
                return json.loads(raw) if raw.strip() else None
        except urllib.error.HTTPError as err:
            detail = err.read().decode("utf-8", errors="replace")
            raise RuntimeError(f"HTTP {err.code} {method} {path}: {detail}") from err

    def heartbeat(self, name: str, repos: list[str], status: str) -> None:
        self.request(
            "POST",
            "/workers/heartbeat",
            {"name": name, "kind": "spawner", "repos": repos, "status": status},
        )

    def agent_types(self) -> list[dict[str, Any]]:
        return self.request("GET", "/agent-types") or []

    def agent_profiles(self) -> list[dict[str, Any]]:
        return self.request("GET", "/agent-profiles") or []

    def project(self, project_id: str) -> dict[str, Any] | None:
        return self.request("GET", f"/projects/{project_id}")

    def list_queued_runs(self, limit: int = 50) -> list[dict[str, Any]]:
        return self.request("GET", f"/runs?status=queued&limit={limit}") or []

    def claim_next_run(self, wait_seconds: int = 0, lease_seconds: int = 1800) -> dict[str, Any] | None:
        return self.request(
            "POST",
            "/runs/next",
            {"wait_seconds": wait_seconds, "lease_seconds": lease_seconds},
            timeout=max(self.timeout, wait_seconds + 10),
        )

    def claim_run(self, run_id: str, lease_seconds: int = 1800) -> dict[str, Any]:
        return self.request(
            "POST",
            f"/runs/{run_id}/claim",
            {"lease_seconds": lease_seconds},
        )

    def finish_run(
        self,
        run_id: str,
        outcome: str,
        comment: str | None = None,
        error: str | None = None,
    ) -> dict[str, Any]:
        payload: dict[str, Any] = {"outcome": outcome}
        if comment:
            payload["comment"] = comment
        if error:
            payload["error"] = error
        return self.request("POST", f"/runs/{run_id}/finish", payload)

    def post_issue_comment(self, issue_id: str, body: str) -> dict[str, Any]:
        return self.request("POST", f"/issues/{issue_id}/comments", {"body": body})


def reap_finished(
    client: MonkeysClient, active: list[ActiveJob], dry_run: bool = False
) -> list[ActiveJob]:
    still_running: list[ActiveJob] = []
    for job in active:
        code = job.process.poll()
        if code is None:
            still_running.append(job)
            continue

        elapsed = time.monotonic() - job.started_at
        output_tail = tail_file(job.log_path)
        if code == 0:
            print(f"[spawner] {job.run_id} finished ok ({elapsed:.1f}s)")
            if not dry_run:
                try:
                    client.finish_run(
                        job.run_id,
                        outcome="done",
                        comment=output_tail or f"Exited 0 in {elapsed:.1f}s.",
                    )
                except RuntimeError as exc:
                    if "HTTP 409" in str(exc):
                        print(f"[spawner] {job.run_id} already finished by agent; skipping.")
                    else:
                        print(f"[spawner] finish failed for {job.run_id}: {exc}", file=sys.stderr)
        else:
            msg = f"Exited with code {code} after {elapsed:.1f}s."
            print(f"[spawner] {job.run_id} failed: {msg}")
            if not dry_run:
                try:
                    client.finish_run(
                        job.run_id,
                        outcome="failed",
                        error=f"{msg}\n{output_tail}".strip(),
                    )
                except RuntimeError as exc:
                    if "HTTP 409" in str(exc):
                        print(f"[spawner] {job.run_id} already finished by agent; skipping.")
                    else:
                        print(f"[spawner] finish failed for {job.run_id}: {exc}", file=sys.stderr)
    return still_running


def with_checkin_instructions(
    prompt: str, server_url: str, issue_id: str | None, run_id: str
) -> str:
    """Append concise progress check-in instructions when a run is linked to an issue."""
    if not issue_id:
        return prompt
    url = f"{server_url.rstrip('/')}/issues/{issue_id}/comments"
    return (
        f"{prompt}\n\n"
        f"## Progress Check-ins ({run_id})\n"
        f"Post brief progress updates (after plan, major edits, and tests) to this task page:\n"
        f"```bash\n"
        f"curl -s -X POST {url} -H 'Content-Type: application/json' "
        f"-d '{{\"body\": \"[progress] <one-line update>\"}}'\n"
        f"```"
    )


def build_subprocess_env(
    base_env: dict[str, str],
    server_url: str,
    worker_name: str,
    run_id: str,
    issue_id: str | None,
) -> dict[str, str]:
    """Export standard Monkeys context env vars so harness post-tool hooks can check in."""
    env = dict(base_env)
    env["MONKEYS_SERVER"] = server_url.rstrip("/")
    env["MONKEYS_WORKER_NAME"] = worker_name
    env["MONKEYS_RUN_ID"] = run_id
    if issue_id:
        env["MONKEYS_ISSUE_ID"] = issue_id
    return env


def spawn_job(
    client: MonkeysClient,
    run: dict[str, Any],
    repo_map: dict[str, str],
    workspace_dir: str,
    default_cwd: str,
    log_dir: str,
    worker_name: str = "python-spawner",
    dry_run: bool = False,
) -> ActiveJob | None:
    run_id = str(run["id"])
    issue_id = str(run["issue_id"]) if run.get("issue_id") else None
    agent_name = str(run.get("agent_name") or "")
    prompt = str(run.get("prompt") or "")

    agent_types = client.agent_types()
    profiles = client.agent_profiles()
    profile = resolve_profile(agent_name, profiles)
    agent_type = resolve_agent_type(profile, agent_types)
    full_prompt = with_checkin_instructions(prompt, client.base_url, issue_id, run_id)
    argv = build_command(agent_type, profile, full_prompt)

    repo: str | None = None
    default_branch = "main"
    project_id = run.get("project_id")
    if project_id:
        detail = client.project(str(project_id))
        if isinstance(detail, dict):
            project = detail.get("project") if isinstance(detail.get("project"), dict) else detail
            repo = project.get("repo")
            default_branch = str(project.get("default_branch") or "main")

    cwd = (
        default_cwd
        if dry_run
        else ensure_workspace(
            repo=repo,
            default_branch=default_branch,
            run_id=run_id,
            issue_id=issue_id,
            repo_map=repo_map,
            workspace_dir=workspace_dir,
            default_cwd=default_cwd,
        )
    )
    os.makedirs(log_dir, exist_ok=True)
    log_path = os.path.join(log_dir, f"{run_id}.log")

    if dry_run:
        print(f"[spawner] dry-run {run_id} cwd={cwd} argv={argv}")
        return None

    if issue_id:
        model = profile.get("model")
        model_note = f" (`{profile.get('agent')}` / `{model}`)" if model else ""
        try:
            client.post_issue_comment(
                issue_id,
                f"Started `{run_id}` on worker `{worker_name}` via "
                f"`{profile.get('label') or agent_name}`{model_note} in `{cwd}`.",
            )
        except Exception as exc:  # pragma: no cover - best-effort check-in
            print(f"[spawner] start check-in failed for {issue_id}: {exc}", file=sys.stderr)

    print(f"[spawner] spawning {run_id} ({agent_name}) cwd={cwd} log={log_path}")
    log_file = open(log_path, "w", encoding="utf-8")
    proc = subprocess.Popen(
        argv,
        cwd=cwd,
        env=build_subprocess_env(
            dict(os.environ), client.base_url, worker_name, run_id, issue_id
        ),
        stdout=log_file,
        stderr=subprocess.STDOUT,
        text=True,
    )
    log_file.close()
    return ActiveJob(
        run_id=run_id,
        agent_name=agent_name,
        process=proc,
        started_at=time.monotonic(),
        log_path=log_path,
    )


def pick_claimable_run(
    queued_runs: list[dict[str, Any]],
    profiles: list[dict[str, Any]],
    warned_unknown: set[str],
) -> dict[str, Any] | None:
    """Return oldest queued run matching a configured server profile."""
    for run in reversed(queued_runs):
        run_id = str(run.get("id") or "")
        agent_name = str(run.get("agent_name") or "")
        try:
            resolve_profile(agent_name, profiles)
            return run
        except ConfigError as exc:
            if run_id not in warned_unknown:
                warned_unknown.add(run_id)
                print(f"[spawner] skipping {run_id}: {exc}", file=sys.stderr)
    return None


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Simple pull-based process spawner for Infinite Monkeys."
    )
    parser.add_argument(
        "--server",
        default=os.environ.get("MONKEYS_SERVER", "http://127.0.0.1:8088"),
        help="Infinite Monkeys server URL (default: http://127.0.0.1:8088)",
    )
    parser.add_argument(
        "--name",
        default=os.environ.get("MONKEYS_WORKER_NAME", "python-spawner"),
        help="Worker name reported in heartbeats",
    )
    parser.add_argument(
        "--max-workers",
        type=int,
        default=2,
        help="Maximum concurrent subprocesses (default: 2)",
    )
    parser.add_argument(
        "--poll-seconds",
        type=float,
        default=2.0,
        help="Long-poll / sleep interval in seconds (default: 2.0)",
    )
    parser.add_argument(
        "--lease-seconds",
        type=int,
        default=1800,
        help="Lease duration when claiming runs (default: 1800)",
    )
    parser.add_argument(
        "--repo",
        action="append",
        default=[],
        help="Optional override mapping owner/repo=/local/checkout (otherwise auto-cloned)",
    )
    parser.add_argument(
        "--workspace-dir",
        default=os.path.expanduser("~/.local/share/infinite-monkeys/workspaces"),
        help="Directory for auto-cloned repos and per-run git worktrees",
    )
    parser.add_argument(
        "--cwd",
        default=os.getcwd(),
        help="Fallback working directory when a run's repo isn't mapped",
    )
    parser.add_argument(
        "--log-dir",
        default="/tmp/monkeys-spawner-logs",
        help="Directory for per-run stdout/stderr logs",
    )
    parser.add_argument(
        "--token",
        default=os.environ.get("MONKEYS_TOKEN"),
        help="Optional bearer token",
    )
    parser.add_argument("--dry-run", action="store_true", help="Print argv without spawning")
    parser.add_argument("--once", action="store_true", help="Run a single poll pass and exit")
    args = parser.parse_args(argv)

    if args.max_workers < 1:
        parser.error("--max-workers must be >= 1")

    repo_map = parse_repo_mappings(args.repo)
    client = MonkeysClient(args.server, token=args.token)
    active: list[ActiveJob] = []
    stopping = False

    def handle_signal(_sig: int, _frame: Any) -> None:
        nonlocal stopping
        stopping = True

    signal.signal(signal.SIGINT, handle_signal)
    signal.signal(signal.SIGTERM, handle_signal)

    print(
        f"[spawner] started name={args.name} server={args.server} "
        f"max_workers={args.max_workers} repos={list(repo_map.keys())}"
    )

    last_heartbeat = 0.0
    warned_unknown: set[str] = set()
    server_down = False
    try:
        while not stopping:
            active = reap_finished(client, active, dry_run=args.dry_run)

            now = time.monotonic()
            if now - last_heartbeat >= 15.0:
                status = "busy" if len(active) >= args.max_workers else "idle"
                advertised = list(repo_map.keys()) if repo_map else ["*"]
                try:
                    client.heartbeat(args.name, advertised, status)
                    if server_down:
                        print(f"[spawner] reconnected to {args.server}")
                        server_down = False
                except Exception as exc:  # pragma: no cover - best-effort heartbeat
                    if not server_down:
                        print(f"[spawner] heartbeat failed: {exc}", file=sys.stderr)
                    server_down = True
                last_heartbeat = now

            if len(active) < args.max_workers:
                run: dict[str, Any] | None = None
                try:
                    queued = client.list_queued_runs()
                    profiles = client.agent_profiles()
                    if server_down:
                        print(f"[spawner] reconnected to {args.server}")
                        server_down = False
                    candidate = pick_claimable_run(queued, profiles, warned_unknown)
                    if candidate is not None:
                        run = client.claim_run(
                            str(candidate["id"]),
                            lease_seconds=args.lease_seconds,
                        )
                except Exception as exc:
                    if not server_down:
                        print(f"[spawner] claim failed: {exc}", file=sys.stderr)
                    server_down = True
                    run = None

                if run:
                    try:
                        job = spawn_job(
                            client,
                            run,
                            repo_map,
                            args.workspace_dir,
                            args.cwd,
                            args.log_dir,
                            worker_name=args.name,
                            dry_run=args.dry_run,
                        )
                        if job is not None:
                            active.append(job)
                    except ConfigError as exc:
                        print(f"[spawner] config error for {run['id']}: {exc}", file=sys.stderr)
                        if not args.dry_run:
                            client.finish_run(str(run["id"]), outcome="failed", error=str(exc))
                    except Exception as exc:
                        print(f"[spawner] spawn error for {run['id']}: {exc}", file=sys.stderr)
                        if not args.dry_run:
                            client.finish_run(str(run["id"]), outcome="failed", error=str(exc))
                elif not args.once:
                    time.sleep(args.poll_seconds)
            else:
                time.sleep(min(args.poll_seconds, 1.0))

            if args.once:
                break
    finally:
        if stopping and active:
            print(f"[spawner] terminating {len(active)} active worker(s)...")
            for job in active:
                job.process.terminate()
            for job in active:
                try:
                    job.process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    job.process.kill()

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
