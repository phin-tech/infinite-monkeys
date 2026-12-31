---
name: infinite-monkeys
description: Interact with an infinite-monkeys server using the `monkeys` HTTP client CLI to manage plans, issues, durable agent runs, schedules, and workflows.
---

# infinite-monkeys CLI

The `monkeys` binary includes a full HTTP client CLI for agents and operators.

## Configuration

Global flags are accepted anywhere in the command arguments:

- `--url <url>` (env `MONKEYS_URL`, default `http://127.0.0.1:8088`)
- `--token <token>` (env `MONKEYS_TOKEN`, required for every command except `health` and `help`)
- `--json` — print pretty-printed JSON to stdout instead of concise human-readable text

Prefer setting `MONKEYS_URL` and `MONKEYS_TOKEN` in the environment and passing `--json` when scripting or parsing output.

## Commands

### Identity & Health

```sh
monkeys health [--json]
monkeys me [--json]
monkeys help
```

### Plans

```sh
monkeys plan list
monkeys plan show <id>
monkeys plan status <id>
monkeys plan create --file <path|->         # pass `-` to read plan JSON from stdin
monkeys plan approve <id> [--status approved|changes_requested] [--note <text>]
monkeys plan next <id> [--lease <secs>] [--force]
monkeys plan export <id>                    # raw Markdown unless --json
monkeys plan archive <id> [--unarchive]
```

### Spec Formatting (Rich Markdown)

Project `spec` content is rendered with `mdast` + GFM (never raw HTML). Agents authoring specs via MCP (`submit_plan_spec`, `create_plan`) or the API can use:

- **GFM tables, task lists, nested/wrapped lists, and multi-backtick fences**
- **Mermaid diagrams:** fenced ```` ```mermaid ```` blocks render interactively in the Spec UI with a **Source / Diagram** toggle
- **Safe images:** standalone `![alt](https://...)` or base64 PNG/JPEG/GIF/WEBP data URLs (SVG data URLs are stripped)
- **Inline review anchors:** reviewers can highlight any text in a spec block to create a quote-anchored comment in `spec_comments` (`get_plan_review` / `resolve_spec_comment`)

### Issues

```sh
monkeys issue list
monkeys issue show <id>
monkeys issue create <title> [--body <text>] [--project <id>] [--milestone <id>] \
                     [--priority <n>] [--label <l>]...
monkeys issue update <id> [--state <s>] [--title <t>] [--body <b>] [--priority <n>]
monkeys issue claim <id> [--lease <secs>]
monkeys issue renew <id> [--lease <secs>]
monkeys issue release <id>
monkeys issue check <id> <item> [--undone]
monkeys issue complete <id> [--check-all] [--verification <text>] \
                       [--attach <url>]... [--state <s>] [--force]
monkeys issue comment <id> <body...>
monkeys issue attach <id> <url> [--label <l>]
monkeys issue link <id> <blocks|related|duplicate> <other-id>
monkeys issue archive <id> [--unarchive]
monkeys issue archive-done [--project <id>]
```

### Runs

```sh
monkeys run list [--agent <a>] [--status <s>] [--limit <n>]
monkeys run next [--lease <secs>] [--wait <secs>]   # long-polls up to wait seconds
monkeys run renew <id> [--lease <secs>]
monkeys run finish <id> --outcome <done|approved|changes_requested|failed> \
                   [--comment <text>] [--error <text>] \
                   [--model <m>] [--input-tokens <n>] [--output-tokens <n>] \
                   [--cache-read-tokens <n>] [--cost-usd <f>]
monkeys run cancel <id>
```

### Schedules, Webhooks & Workflows

```sh
monkeys schedule list
monkeys schedule trigger <id>

monkeys webhook list
monkeys webhook create <name> [--source generic|github|linear] [--workflow <id>] \
                       [--agent <name>] [--project <id>] [--label <l>] [--prompt <p>]
monkeys webhook delete <id>

monkeys workflow list
monkeys workflow start <workflow-id> <issue-id>
monkeys workflow runs [--workflow <id>] [--issue <id>]
monkeys workflow resume <workflow-run-id>
monkeys workflow signal <workflow-run-id> --outcome <done|approved|changes_requested|failed> \
                        [--comment <text>]
```

## Example Workflow

```sh
export MONKEYS_URL="http://127.0.0.1:8088"
export MONKEYS_TOKEN="imk_..."

monkeys plan create --file - --json <<'EOF'
{
  "name": "Ship Feature",
  "issues": [
    { "ref": "api", "title": "Add endpoint", "body": "- [ ] Route wired" },
    { "ref": "test", "title": "Add tests", "blocked_by": ["api"] }
  ]
}
EOF

monkeys plan approve PRJ-1 --note "ready" --json
monkeys plan next PRJ-1 --json
monkeys issue complete ISS-1 --check-all --verification "cargo test green" --json
monkeys plan export PRJ-1
```

On non-2xx responses the CLI prints the server's error message to stderr and exits non-zero.
