---
status: proposed
---

# A work server lets agents claim Issues over the network, with its own SQLite store

This reverses the part of 0001 that says a server is not something the app has. The app stays a client of its
Accounts; the work server is a second process, for agents in a software factory, that keeps the work itself.

Agents in the factory run on several machines and in containers, so `corkboard mcp`, which reads the Local copy of
one Mac, cannot serve them. They need one place to take work from, to read what it asks, to say what they did and to
record Changes, with no two agents taking the same Issue.

Its work lives in a SQLite database the server owns, and it also serves Notebooks (ADR 0007) as Accounts: plain files
on the server's disk, typically a repository checked out there, that agents read and change through the same
operations. A Notebook is a Source the server writes directly, as the app does for its own Notebooks. Linear and
Microfiche stay as they are for people: the server doesn't sync them, so it is the only sender for its own Issues and
Notebooks, and no Source is written by two processes.

A Notebook in a repository is cloned onto the server's volume. The server makes each change as a commit and pushes it
to GitHub, pulling and rebasing first, so the server is the only writer to the checkout and the history shows every
change an agent made. Its GitHub credential is a secret in the cluster, not a file in the repository. Agents on any
machine reach a Notebook through the server, not through their own checkouts of it.

The server serves the same tools as `corkboard mcp` (search, read, link, Nest, move, Capture, history) over HTTP,
through the same `corkboard_core` operations, so an edit is worked out once. On top of them it adds:

- **Claims.** An agent claims an Issue for a lease. The claim is the Issue's `assignee` plus a lease time; an agent
  that stops renewing loses the Issue, which goes back to the queue. A second claim on a held Issue is refused.
- **Tokens.** Each agent has its own token, so its work is attributed and a token can be revoked without the others.
- **Attribution.** Every Change says which agent made it, as the Agent panel's do.

It runs as a server left running, unlike `corkboard mcp`, so it is its own binary, `corkboard-work` (`crates/work`),
with `serve`, `agent add` and `agent revoke`, and its own database file, which one process writes. It is not part of
the app's bundle; folding it into `corkboard` is a later choice. The first deployment is the homelab's k3s cluster through the Argo CD setup,
with the SQLite file on a persistent volume; a backup of that file is part of the deployment. That is a default, not
settled: running it elsewhere changes only the deployment and the backup, not the design.

## Considered Options

- **Keep the work in Linear, Microfiche or a Notebook.** The team already sees it there, but every claim would race
  the Source's own sync, and two senders would write one Issue.
- **A hosted service in a database such as Postgres.** More capable, and a second database to run; the factory's
  work is one process's worth, so SQLite with one writer is enough.
- **Webhooks from Linear to the server.** Would remove polling, but it's a second design; it can follow once the
  server has a store of its own to receive into.

## Consequences

The server is the first long-running process, so it needs logging, health checks and crash recovery that the app
never did. Claims mean an Issue can be stale for as long as its lease, and an agent must renew it while it works.

## Status of the build

Built: the backend-agnostic store (`Db::Sqlite` with `PRAGMA user_version` migrations and `Db::Postgres` via
`--database-url` / `CORKBOARD_DATABASE_URL`) for Projects (plans), Milestones, Issues, Links, Attachments, Comments,
Events, agent tokens (only a hash is kept), OpenID Connect sign-in (PKCE + session cookies), claims with leases, typed
native Rust enum state machines, durable Run queue with optional webhook push, Schedules (cron and state-transition
triggers), multi-agent Workflows (with review→implement loop-backs, comment handoffs, `max_loops`/`budget_usd` safety
caps, and per-step token/cost tracking), the HTTP API (`/healthz`, `/projects/*`, `/issues/*`, `/runs/*`,
`/schedules/*`, `/workflows/*`, `/workflow-runs/*`), the remote MCP endpoint (`POST /mcp` with Tools, Resources, and
Prompts), the embedded web UI (Plans, Schedules, and Visual Workflow Canvas), and the standalone `corkboard-work`
binary. Tested in `crates/work` without any client workspace dependencies.

Not built yet: Notebooks (the git clone, commit and push described above), structured logging, and the homelab
deployment with its secrets and backup. This stays `proposed` until those are in.
