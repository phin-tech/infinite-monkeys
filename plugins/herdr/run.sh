#!/usr/bin/env bash
set -euo pipefail

# Example plugin adapter that reads an Infinite Monkeys plan_review payload on stdin,
# translates normalized Agent Profile settings (`agent`, `model`, `permission_mode`,
# `sandbox`, `effort`) into CLI flags, and hands the job off to herdr-core (`hc`).
#
# Customize HERDR_CMD if your binary is named differently or needs extra subcommand args.
HERDR_CMD="${HERDR_CMD:-hc}"

if ! command -v python3 >/dev/null 2>&1; then
  echo "python3 is required to parse the plugin JSON payload" >&2
  exit 1
fi

python3 - "$HERDR_CMD" <<'PY'
import json
import os
import shutil
import subprocess
import sys

herdr_cmd = sys.argv[1]
payload = json.load(sys.stdin)

project_id = payload.get("project_id") or os.environ.get("MONKEYS_PROJECT_ID", "")
run_id = payload.get("run_id") or os.environ.get("MONKEYS_RUN_ID", "")
spec_version = payload.get("spec_version")
profile = payload.get("profile") or {}

agent = (profile.get("agent") or "claude").strip()
model = (profile.get("model") or "").strip()
permission_mode = (profile.get("permission_mode") or "ask").strip()
sandbox = (profile.get("sandbox") or "default").strip()
effort = (profile.get("effort") or "").strip()

agent_flags = []
if model:
    agent_flags.extend(["--model", model])

if agent == "claude":
    if permission_mode == "yolo":
        agent_flags.append("--dangerously-skip-permissions")
    elif permission_mode == "auto_edit":
        agent_flags.extend(["--permission-mode", "acceptEdits"])
    if effort in ("low", "medium", "high"):
        agent_flags.extend(["--effort", effort])
elif agent == "codex":
    if permission_mode == "yolo":
        agent_flags.append("--dangerously-bypass-approvals-and-sandbox")
    elif permission_mode == "auto_edit":
        agent_flags.append("--full-auto")
    if sandbox == "off" and permission_mode != "yolo":
        agent_flags.extend(["--sandbox", "danger-full-access"])
elif agent == "gemini":
    if permission_mode == "yolo":
        agent_flags.append("--yolo")
    elif permission_mode == "auto_edit":
        agent_flags.extend(["--approval-mode", "auto_edit"])

summary = (payload.get("summary_note") or "").strip()
comments = payload.get("comments") or []
open_comments = [c for c in comments if c.get("status") != "resolved"]

prompt_parts = [
    f"Review and revise the Infinite Monkeys plan `{project_id}` (spec v{spec_version}, run `{run_id}`).",
    "Call `get_plan_review` to inspect the latest spec, diff, and inline comments.",
]
if summary:
    prompt_parts.append(f"Reviewer summary: {summary}")
if open_comments:
    prompt_parts.append(f"There are {len(open_comments)} open inline spec comment(s) to address.")
prompt_parts.append(
    "When finished, update the spec with `submit_plan_spec` and resolve addressed comments with `resolve_spec_comment`."
)
prompt = " ".join(prompt_parts)

herdr_bin = shutil.which(herdr_cmd)
if not herdr_bin and "/" not in herdr_cmd:
    for candidate in (
        os.path.expanduser(f"~/.local/bin/{herdr_cmd}"),
        f"/opt/homebrew/bin/{herdr_cmd}",
        f"/usr/local/bin/{herdr_cmd}",
    ):
        if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            herdr_bin = candidate
            break
if not herdr_bin:
    print(f"herdr binary '{herdr_cmd}' not found on PATH or standard locations", file=sys.stderr)
    sys.exit(1)

# Spawn detached in a persistent herdr-core terminal (`hc run --bg --outlive-parent`).
cmd = [
    herdr_bin,
    "run",
    "--bg",
    "--outlive-parent",
    "--json",
    "--label", f"monkeys.project_id={project_id}",
    "--label", f"monkeys.run_id={run_id}",
    "--label", f"monkeys.agent={agent}",
    "--",
    agent,
    *agent_flags,
    prompt,
]
proc = subprocess.run(cmd, capture_output=True, text=True)
if proc.returncode != 0:
    print(proc.stderr.strip() or f"hc run exited with {proc.returncode}", file=sys.stderr)
    sys.exit(proc.returncode)

terminal_addr = ""
try:
    info = json.loads(proc.stdout)
    terminal_addr = info.get("address") or info.get("id") or ""
except Exception:
    pass

label = profile.get("label") or agent
where = f" in {terminal_addr}" if terminal_addr else ""
print(json.dumps({
    "status": "accepted",
    "note": f"Spawned {label} via {herdr_cmd}{where} for {project_id} (spec v{spec_version})."
}))
PY
