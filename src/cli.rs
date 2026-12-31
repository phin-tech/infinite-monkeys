//! HTTP client CLI subcommands for agents and operators talking to a running `monkeys` server.
//!
//! Global options (`--url`, `--token`, `--json`) are accepted anywhere in the argument list and fall back to
//! `MONKEYS_URL` (default `http://127.0.0.1:8088`) and `MONKEYS_TOKEN`.

use std::fs;
use std::io::Read;
use std::time::Duration;

use anyhow::{Context, bail};
use serde_json::{Map, Value, json};
use ureq::Agent;
use ureq::config::Config;

const DEFAULT_URL: &str = "http://127.0.0.1:8088";
const DEFAULT_TIMEOUT_SECS: u64 = 30;
const WAIT_TIMEOUT_BUFFER_SECS: u64 = 15;

pub(crate) const USAGE: &str = "\
usage: monkeys <command> [options]

server commands:
  serve [--db <file> | --database-url <url>] [--listen <addr>] [--no-auth]
        [--public-url <url> --oidc-issuer <url> --oidc-client-id <id>
         --oidc-client-secret-file <file>]
  agent add <name> [--db <file> | --database-url <url>]
  agent revoke <name> [--db <file> | --database-url <url>]
  plugin-worker [--plugins-dir <dir>] [--wait <secs>] [--once]
  worker [--max-workers <n>] [--name <name>] [--workspace-dir <dir>] [--repo owner/repo=/path] [--log-dir <dir>] [--poll-seconds <n>] [--dry-run] [--once]

global client options (accepted anywhere; env fallbacks in parentheses):
  --url <url>      Server base URL (MONKEYS_URL, default http://127.0.0.1:8088)
  --token <token>  Agent bearer token (MONKEYS_TOKEN)
  --json           Print pretty-printed JSON to stdout

client commands:
  me
  health
  plan list
  plan show <id>
  plan status <id>
  plan create --file <path|->
  plan update <id> [--repo <r>] [--branch <b>] [--review-agent <p>]
              [--build-agent <p>] [--name <n>] [--summary <s>]
  plan approve <id> [--status approved|changes_requested] [--note <text>]
  plan build <id> [--agent <p>] [--issue <id>] [--prompt <text>]
  plan next <id> [--lease <secs>] [--force]
  plan export <id>
  plan archive <id> [--unarchive]
  profile list
  agent-type list
  issue list
  issue show <id>
  issue create <title> [--body <text>] [--project <id>] [--milestone <id>]
               [--priority <n>] [--label <l>]...
  issue update <id> [--state <s>] [--title <t>] [--body <b>] [--priority <n>]
  issue claim <id> [--lease <secs>]
  issue renew <id> [--lease <secs>]
  issue release <id>
  issue check <id> <item> [--undone]
  issue complete <id> [--check-all] [--verification <text>] [--attach <url>]...
                 [--state <s>] [--force]
  issue comment <id> <body...>
  issue attach <id> <url> [--label <l>]
  issue link <id> <blocks|related|duplicate> <other-id>
  issue unlink <id> <blocks|related|duplicate> <other-id>
  issue archive <id> [--unarchive]
  issue archive-done [--project <id>]
  run list [--agent <a>] [--status <s>] [--limit <n>]
  run next [--lease <secs>] [--wait <secs>]
  run renew <id> [--lease <secs>]
  run finish <id> --outcome <done|approved|changes_requested|failed>
             [--comment <text>] [--error <text>] [--model <m>]
             [--input-tokens <n>] [--output-tokens <n>]
             [--cache-read-tokens <n>] [--cost-usd <f>]
  run cancel <id>
  schedule list
  schedule trigger <id>
  webhook list
  webhook create <name> [--source generic|github|linear] [--workflow <id>]
                 [--agent <name>] [--project <id>] [--label <l>] [--prompt <p>]
  webhook delete <id>
  workflow list
  workflow start <workflow-id> <issue-id>
  workflow runs [--workflow <id>] [--issue <id>]
  workflow resume <workflow-run-id>
  workflow signal <workflow-run-id> --outcome <done|approved|changes_requested|failed>
                  [--comment <text>]
  help | --help | -h";

/// Global configuration extracted from CLI flags and environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GlobalOpts {
    url: String,
    token: Option<String>,
    json: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum Command {
    Help,
    Me,
    Health,
    PlanList,
    PlanShow {
        id: String,
    },
    PlanStatus {
        id: String,
    },
    PlanCreate {
        file: String,
    },
    PlanUpdate {
        id: String,
        repo: Option<String>,
        default_branch: Option<String>,
        review_agent: Option<String>,
        build_agent: Option<String>,
        name: Option<String>,
        summary: Option<String>,
    },
    PlanApprove {
        id: String,
        status: String,
        note: Option<String>,
    },
    PlanBuild {
        id: String,
        agent_name: Option<String>,
        issue_id: Option<String>,
        prompt: Option<String>,
    },
    PlanNext {
        id: String,
        lease_seconds: Option<i64>,
        force: bool,
    },
    PlanExport {
        id: String,
    },
    PlanArchive {
        id: String,
        archived: bool,
    },
    PlanWait {
        id: String,
        after_version: Option<i64>,
        timeout_secs: u64,
    },
    PluginWorker {
        plugins_dir: String,
        wait_seconds: u64,
        once: bool,
    },
    Worker {
        name: String,
        max_workers: usize,
        poll_seconds: u64,
        lease_seconds: i64,
        workspace_dir: Option<String>,
        log_dir: Option<String>,
        repos: Vec<String>,
        dry_run: bool,
        once: bool,
    },
    IssueList,
    IssueShow {
        id: String,
    },
    IssueCreate {
        title: String,
        body: Option<String>,
        project: Option<String>,
        milestone: Option<String>,
        priority: Option<i64>,
        labels: Vec<String>,
    },
    IssueUpdate {
        id: String,
        state: Option<String>,
        title: Option<String>,
        body: Option<String>,
        priority: Option<i64>,
    },
    IssueClaim {
        id: String,
        lease_seconds: Option<i64>,
    },
    IssueRenew {
        id: String,
        lease_seconds: Option<i64>,
    },
    IssueRelease {
        id: String,
    },
    IssueCheck {
        id: String,
        item: String,
        done: bool,
    },
    IssueComplete {
        id: String,
        check_all: bool,
        verification: Option<String>,
        attachments: Vec<String>,
        state: Option<String>,
        force: bool,
    },
    IssueComment {
        id: String,
        body: String,
    },
    IssueAttach {
        id: String,
        url: String,
        label: Option<String>,
    },
    IssueLink {
        id: String,
        kind: String,
        other: String,
    },
    IssueUnlink {
        id: String,
        kind: String,
        other: String,
    },
    IssueArchive {
        id: String,
        archived: bool,
    },
    IssueArchiveDone {
        project: Option<String>,
    },
    RunList {
        agent: Option<String>,
        status: Option<String>,
        limit: Option<usize>,
    },
    RunNext {
        lease_seconds: Option<i64>,
        wait_seconds: Option<u64>,
    },
    RunRenew {
        id: String,
        lease_seconds: Option<i64>,
    },
    RunFinish {
        id: String,
        outcome: String,
        comment: Option<String>,
        error: Option<String>,
        model: Option<String>,
        input_tokens: Option<i64>,
        output_tokens: Option<i64>,
        cache_read_tokens: Option<i64>,
        cost_usd: Option<f64>,
    },
    RunCancel {
        id: String,
    },
    ScheduleList,
    ScheduleTrigger {
        id: String,
    },
    WebhookList,
    WebhookCreate {
        name: String,
        source: Option<String>,
        workflow_id: Option<String>,
        agent_name: Option<String>,
        project_id: Option<String>,
        label_filter: Option<String>,
        prompt_template: Option<String>,
    },
    WebhookDelete {
        id: String,
    },
    WorkflowList,
    WorkflowStart {
        workflow_id: String,
        issue_id: String,
    },
    WorkflowRuns {
        workflow_id: Option<String>,
        issue_id: Option<String>,
    },
    WorkflowResume {
        id: String,
    },
    WorkflowSignal {
        id: String,
        outcome: String,
        comment: Option<String>,
    },
    ProfileList,
    AgentTypeList,
}

#[derive(Debug, PartialEq)]
struct ParsedInvocation {
    global: GlobalOpts,
    command: Command,
}

#[derive(Debug)]
enum RequestMethod {
    Get,
    Post(Option<Value>),
    Patch(Value),
    Delete,
}

struct Client {
    base_url: String,
    token: Option<String>,
}

impl Client {
    fn new(global: &GlobalOpts) -> Self {
        Self {
            base_url: global.url.trim_end_matches('/').to_string(),
            token: global.token.clone(),
        }
    }

    fn request(
        &self,
        method: RequestMethod,
        path: &str,
        auth_required: bool,
        timeout: Duration,
    ) -> anyhow::Result<Value> {
        let token = if auth_required {
            Some(
                self.token
                    .as_deref()
                    .filter(|t| !t.is_empty())
                    .context("missing token: pass --token <token> or set MONKEYS_TOKEN")?,
            )
        } else {
            None
        };

        let agent = Agent::new_with_config(
            Config::builder()
                .http_status_as_error(false)
                .timeout_global(Some(timeout))
                .build(),
        );
        let url = format!("{}{path}", self.base_url);

        let mut response = match method {
            RequestMethod::Get => {
                let mut req = agent.get(&url);
                if let Some(tok) = token {
                    req = req.header("Authorization", &format!("Bearer {tok}"));
                }
                req.call()
                    .with_context(|| format!("request failed: GET {url}"))?
            }
            RequestMethod::Post(body) => {
                let mut req = agent.post(&url);
                if let Some(tok) = token {
                    req = req.header("Authorization", &format!("Bearer {tok}"));
                }
                match body {
                    Some(payload) => req
                        .send_json(&payload)
                        .with_context(|| format!("request failed: POST {url}"))?,
                    None => req
                        .send_empty()
                        .with_context(|| format!("request failed: POST {url}"))?,
                }
            }
            RequestMethod::Patch(payload) => {
                let mut req = agent.patch(&url);
                if let Some(tok) = token {
                    req = req.header("Authorization", &format!("Bearer {tok}"));
                }
                req.send_json(&payload)
                    .with_context(|| format!("request failed: PATCH {url}"))?
            }
            RequestMethod::Delete => {
                let mut req = agent.delete(&url);
                if let Some(tok) = token {
                    req = req.header("Authorization", &format!("Bearer {tok}"));
                }
                req.call()
                    .with_context(|| format!("request failed: DELETE {url}"))?
            }
        };

        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .read_to_string()
            .with_context(|| format!("failed to read response body from {url}"))?;

        let parsed_json: Option<Value> = if text.trim().is_empty() {
            None
        } else {
            serde_json::from_str(&text).ok()
        };

        if !(200..300).contains(&status) {
            if let Some(err_msg) = parsed_json
                .as_ref()
                .and_then(|v| v.get("error"))
                .and_then(Value::as_str)
            {
                bail!("server returned HTTP {status}: {err_msg}");
            }
            let snippet = text.trim();
            if snippet.is_empty() {
                bail!("server returned HTTP {status}");
            }
            bail!("server returned HTTP {status}: {snippet}");
        }

        match parsed_json {
            Some(value) => Ok(value),
            None => bail!("server returned invalid JSON (HTTP {status}): {text}"),
        }
    }

    fn get(&self, path: &str, auth_required: bool) -> anyhow::Result<Value> {
        self.request(
            RequestMethod::Get,
            path,
            auth_required,
            Duration::from_secs(DEFAULT_TIMEOUT_SECS),
        )
    }

    fn post(&self, path: &str, body: Option<Value>) -> anyhow::Result<Value> {
        self.request(
            RequestMethod::Post(body),
            path,
            true,
            Duration::from_secs(DEFAULT_TIMEOUT_SECS),
        )
    }

    fn post_with_timeout(
        &self,
        path: &str,
        body: Option<Value>,
        timeout: Duration,
    ) -> anyhow::Result<Value> {
        self.request(RequestMethod::Post(body), path, true, timeout)
    }

    fn patch(&self, path: &str, body: Value) -> anyhow::Result<Value> {
        self.request(
            RequestMethod::Patch(body),
            path,
            true,
            Duration::from_secs(DEFAULT_TIMEOUT_SECS),
        )
    }

    fn delete(&self, path: &str) -> anyhow::Result<Value> {
        self.request(
            RequestMethod::Delete,
            path,
            true,
            Duration::from_secs(DEFAULT_TIMEOUT_SECS),
        )
    }
}

/// Attempts to run a client CLI subcommand. Returns `Ok(true)` if handled, `Ok(false)` if not a client subcommand.
pub fn try_run(args: &[String]) -> anyhow::Result<bool> {
    if args.is_empty() {
        return Ok(false);
    }
    if matches!(args[0].as_str(), "serve" | "agent" | "acp-bridge" | "mcp-proxy") {
        return Ok(false);
    }

    let env_url = std::env::var("MONKEYS_URL")
        .ok()
        .filter(|value| !value.is_empty());
    let env_token = std::env::var("MONKEYS_TOKEN")
        .ok()
        .filter(|value| !value.is_empty());

    let Some(invocation) = parse_invocation(args, env_url.as_deref(), env_token.as_deref())? else {
        return Ok(false);
    };

    if invocation.command == Command::Help {
        println!("{USAGE}");
        return Ok(true);
    }

    let client = Client::new(&invocation.global);
    let as_json = invocation.global.json;
    let value = execute(&client, &invocation.command)?;

    if as_json {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        print!("{}", format_human(&invocation.command, &value));
    }
    Ok(true)
}

fn parse_invocation(
    args: &[String],
    env_url: Option<&str>,
    env_token: Option<&str>,
) -> anyhow::Result<Option<ParsedInvocation>> {
    let mut url = env_url.unwrap_or(DEFAULT_URL).to_string();
    let mut token = env_token.map(ToOwned::to_owned);
    let mut json_output = false;
    let mut rest: Vec<String> = Vec::with_capacity(args.len());

    let mut i = 0;
    let mut after_double_dash = false;
    while i < args.len() {
        let arg = &args[i];
        if after_double_dash {
            rest.push(arg.clone());
            i += 1;
            continue;
        }
        match arg.as_str() {
            "--" => {
                after_double_dash = true;
                rest.push(arg.clone());
                i += 1;
            }
            "--json" => {
                json_output = true;
                i += 1;
            }
            "--url" => {
                let value = args
                    .get(i + 1)
                    .context("--url requires a value")?
                    .to_string();
                url = value;
                i += 2;
            }
            "--token" => {
                let value = args
                    .get(i + 1)
                    .context("--token requires a value")?
                    .to_string();
                token = Some(value);
                i += 2;
            }
            _ => {
                if let Some(value) = arg.strip_prefix("--url=") {
                    url = value.to_string();
                    i += 1;
                } else if let Some(value) = arg.strip_prefix("--token=") {
                    token = Some(value.to_string());
                    i += 1;
                } else {
                    rest.push(arg.clone());
                    i += 1;
                }
            }
        }
    }

    let Some(first) = rest.first().map(String::as_str) else {
        return Ok(None);
    };
    if matches!(first, "serve" | "agent") {
        return Ok(None);
    }

    let command = match first {
        "help" | "--help" | "-h" => Command::Help,
        "me" => {
            ensure_no_extra(&rest[1..], "me")?;
            Command::Me
        }
        "health" => {
            ensure_no_extra(&rest[1..], "health")?;
            Command::Health
        }
        "plan" => parse_plan(&rest[1..])?,
        "plugin-worker" => parse_plugin_worker(&rest[1..])?,
        "worker" => parse_worker(&rest[1..])?,
        "issue" => parse_issue(&rest[1..])?,
        "run" => parse_run(&rest[1..])?,
        "schedule" => parse_schedule(&rest[1..])?,
        "webhook" => parse_webhook(&rest[1..])?,
        "workflow" => parse_workflow(&rest[1..])?,
        "profile" => parse_profile(&rest[1..])?,
        "agent-type" => parse_agent_type(&rest[1..])?,
        _ => return Ok(None),
    };

    Ok(Some(ParsedInvocation {
        global: GlobalOpts {
            url,
            token,
            json: json_output,
        },
        command,
    }))
}

fn ensure_no_extra(args: &[String], context: &str) -> anyhow::Result<()> {
    if let Some(first) = args.first() {
        bail!("unexpected argument '{first}' for `{context}`");
    }
    Ok(())
}

fn take_value(args: &[String], index: &mut usize, flag: &str) -> anyhow::Result<String> {
    let arg = &args[*index];
    if let Some((_, val)) = arg.split_once('=') {
        *index += 1;
        return Ok(val.to_string());
    }
    let val = args
        .get(*index + 1)
        .with_context(|| format!("{flag} requires a value"))?;
    *index += 2;
    Ok(val.clone())
}

fn parse_i64_value(raw: &str, flag: &str) -> anyhow::Result<i64> {
    raw.parse::<i64>()
        .with_context(|| format!("{flag} expects an integer, got '{raw}'"))
}

fn parse_u64_value(raw: &str, flag: &str) -> anyhow::Result<u64> {
    raw.parse::<u64>()
        .with_context(|| format!("{flag} expects a non-negative integer, got '{raw}'"))
}

fn parse_usize_value(raw: &str, flag: &str) -> anyhow::Result<usize> {
    raw.parse::<usize>()
        .with_context(|| format!("{flag} expects a non-negative integer, got '{raw}'"))
}

fn parse_f64_value(raw: &str, flag: &str) -> anyhow::Result<f64> {
    let value = raw
        .parse::<f64>()
        .with_context(|| format!("{flag} expects a number, got '{raw}'"))?;
    if !value.is_finite() {
        bail!("{flag} expects a finite number, got '{raw}'");
    }
    Ok(value)
}

fn parse_plan(args: &[String]) -> anyhow::Result<Command> {
    let Some(sub) = args.first().map(String::as_str) else {
        bail!(
            "usage: monkeys plan <list|show|status|create|update|approve|build|next|export|archive|wait> ..."
        );
    };
    let tail = &args[1..];
    match sub {
        "list" => {
            ensure_no_extra(tail, "plan list")?;
            Ok(Command::PlanList)
        }
        "show" => {
            let [id] = tail else {
                bail!("usage: monkeys plan show <id>");
            };
            Ok(Command::PlanShow { id: id.clone() })
        }
        "status" => {
            let [id] = tail else {
                bail!("usage: monkeys plan status <id>");
            };
            Ok(Command::PlanStatus { id: id.clone() })
        }
        "export" => {
            let [id] = tail else {
                bail!("usage: monkeys plan export <id>");
            };
            Ok(Command::PlanExport { id: id.clone() })
        }
        "create" => {
            let mut file: Option<String> = None;
            let mut i = 0;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--file" || arg.starts_with("--file=") {
                    file = Some(take_value(tail, &mut i, "--file")?);
                } else {
                    bail!("unknown option '{arg}' for `plan create`");
                }
            }
            let file = file.context("usage: monkeys plan create --file <path|->")?;
            Ok(Command::PlanCreate { file })
        }
        "update" => {
            let Some(id) = tail.first() else {
                bail!(
                    "usage: monkeys plan update <id> [--repo <r>] [--branch <b>] [--review-agent <p>] [--build-agent <p>] [--name <n>] [--summary <s>]"
                );
            };
            let mut repo = None;
            let mut default_branch = None;
            let mut review_agent = None;
            let mut build_agent = None;
            let mut name = None;
            let mut summary = None;
            let mut i = 1;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--repo" || arg.starts_with("--repo=") {
                    repo = Some(take_value(tail, &mut i, "--repo")?);
                } else if arg == "--branch" || arg.starts_with("--branch=") {
                    default_branch = Some(take_value(tail, &mut i, "--branch")?);
                } else if arg == "--review-agent" || arg.starts_with("--review-agent=") {
                    review_agent = Some(take_value(tail, &mut i, "--review-agent")?);
                } else if arg == "--build-agent" || arg.starts_with("--build-agent=") {
                    build_agent = Some(take_value(tail, &mut i, "--build-agent")?);
                } else if arg == "--name" || arg.starts_with("--name=") {
                    name = Some(take_value(tail, &mut i, "--name")?);
                } else if arg == "--summary" || arg.starts_with("--summary=") {
                    summary = Some(take_value(tail, &mut i, "--summary")?);
                } else {
                    bail!("unknown option '{arg}' for `plan update`");
                }
            }
            Ok(Command::PlanUpdate {
                id: id.clone(),
                repo,
                default_branch,
                review_agent,
                build_agent,
                name,
                summary,
            })
        }
        "build" => {
            let Some(id) = tail.first() else {
                bail!("usage: monkeys plan build <id> [--agent <p>] [--issue <id>] [--prompt <text>]");
            };
            let mut agent_name = None;
            let mut issue_id = None;
            let mut prompt = None;
            let mut i = 1;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--agent" || arg.starts_with("--agent=") {
                    agent_name = Some(take_value(tail, &mut i, "--agent")?);
                } else if arg == "--issue" || arg.starts_with("--issue=") {
                    issue_id = Some(take_value(tail, &mut i, "--issue")?);
                } else if arg == "--prompt" || arg.starts_with("--prompt=") {
                    prompt = Some(take_value(tail, &mut i, "--prompt")?);
                } else {
                    bail!("unknown option '{arg}' for `plan build`");
                }
            }
            Ok(Command::PlanBuild {
                id: id.clone(),
                agent_name,
                issue_id,
                prompt,
            })
        }
        "approve" => {
            let Some(id) = tail.first() else {
                bail!(
                    "usage: monkeys plan approve <id> [--status approved|changes_requested] [--note <text>]"
                );
            };
            let mut status = "approved".to_string();
            let mut note: Option<String> = None;
            let mut i = 1;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--status" || arg.starts_with("--status=") {
                    status = take_value(tail, &mut i, "--status")?;
                } else if arg == "--note" || arg.starts_with("--note=") {
                    note = Some(take_value(tail, &mut i, "--note")?);
                } else {
                    bail!("unknown option '{arg}' for `plan approve`");
                }
            }
            if !matches!(status.as_str(), "approved" | "changes_requested") {
                bail!("--status must be 'approved' or 'changes_requested', got '{status}'");
            }
            Ok(Command::PlanApprove {
                id: id.clone(),
                status,
                note,
            })
        }
        "next" => {
            let Some(id) = tail.first() else {
                bail!("usage: monkeys plan next <id> [--lease <secs>] [--force]");
            };
            let mut lease_seconds = None;
            let mut force = false;
            let mut i = 1;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--lease" || arg.starts_with("--lease=") {
                    let raw = take_value(tail, &mut i, "--lease")?;
                    lease_seconds = Some(parse_i64_value(&raw, "--lease")?);
                } else if arg == "--force" {
                    force = true;
                    i += 1;
                } else {
                    bail!("unknown option '{arg}' for `plan next`");
                }
            }
            Ok(Command::PlanNext {
                id: id.clone(),
                lease_seconds,
                force,
            })
        }
        "archive" => {
            let Some(id) = tail.first() else {
                bail!("usage: monkeys plan archive <id> [--unarchive]");
            };
            let mut archived = true;
            for arg in &tail[1..] {
                if arg == "--unarchive" {
                    archived = false;
                } else {
                    bail!("unknown option '{arg}' for `plan archive`");
                }
            }
            Ok(Command::PlanArchive {
                id: id.clone(),
                archived,
            })
        }
        "wait" => {
            let Some(id) = tail.first() else {
                bail!(
                    "usage: monkeys plan wait <project> [--after-version <n>] [--timeout <secs>]"
                );
            };
            let mut after_version = None;
            let mut timeout_secs: u64 = 120;
            let mut i = 1;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--after-version" || arg.starts_with("--after-version=") {
                    let raw = take_value(tail, &mut i, "--after-version")?;
                    after_version = Some(parse_i64_value(&raw, "--after-version")?);
                } else if arg == "--timeout" || arg.starts_with("--timeout=") {
                    let raw = take_value(tail, &mut i, "--timeout")?;
                    let parsed = parse_i64_value(&raw, "--timeout")?;
                    if parsed < 0 {
                        bail!("--timeout must be non-negative, got {parsed}");
                    }
                    timeout_secs = parsed as u64;
                } else {
                    bail!("unknown option '{arg}' for `plan wait`");
                }
            }
            Ok(Command::PlanWait {
                id: id.clone(),
                after_version,
                timeout_secs,
            })
        }
        _ => bail!(
            "unknown `plan` subcommand '{sub}'; expected list, show, status, create, update, approve, build, next, export, archive, or wait"
        ),
    }
}

fn parse_issue(args: &[String]) -> anyhow::Result<Command> {
    let Some(sub) = args.first().map(String::as_str) else {
        bail!(
            "usage: monkeys issue <list|show|create|update|claim|renew|release|check|complete|comment|attach|link|archive|archive-done> ..."
        );
    };
    let tail = &args[1..];
    match sub {
        "list" => {
            ensure_no_extra(tail, "issue list")?;
            Ok(Command::IssueList)
        }
        "show" => {
            let [id] = tail else {
                bail!("usage: monkeys issue show <id>");
            };
            Ok(Command::IssueShow { id: id.clone() })
        }
        "create" => {
            let mut title: Option<String> = None;
            let mut body: Option<String> = None;
            let mut project: Option<String> = None;
            let mut milestone: Option<String> = None;
            let mut priority: Option<i64> = None;
            let mut labels: Vec<String> = Vec::new();
            let mut i = 0;
            let mut after_dd = false;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if after_dd {
                    if title.is_none() {
                        title = Some(arg.to_string());
                        i += 1;
                    } else {
                        bail!("unexpected positional argument '{arg}' for `issue create`");
                    }
                    continue;
                }
                if arg == "--" {
                    after_dd = true;
                    i += 1;
                } else if arg == "--body" || arg.starts_with("--body=") {
                    body = Some(take_value(tail, &mut i, "--body")?);
                } else if arg == "--project" || arg.starts_with("--project=") {
                    project = Some(take_value(tail, &mut i, "--project")?);
                } else if arg == "--milestone" || arg.starts_with("--milestone=") {
                    milestone = Some(take_value(tail, &mut i, "--milestone")?);
                } else if arg == "--priority" || arg.starts_with("--priority=") {
                    let raw = take_value(tail, &mut i, "--priority")?;
                    priority = Some(parse_i64_value(&raw, "--priority")?);
                } else if arg == "--label" || arg.starts_with("--label=") {
                    labels.push(take_value(tail, &mut i, "--label")?);
                } else if arg.starts_with('-') {
                    bail!("unknown option '{arg}' for `issue create`");
                } else if title.is_none() {
                    title = Some(arg.to_string());
                    i += 1;
                } else {
                    bail!("unexpected positional argument '{arg}' for `issue create`");
                }
            }
            let title = title.context(
                "usage: monkeys issue create <title> [--body <text>] [--project <id>] [--milestone <id>] [--priority <n>] [--label <l>]...",
            )?;
            Ok(Command::IssueCreate {
                title,
                body,
                project,
                milestone,
                priority,
                labels,
            })
        }
        "update" => {
            let Some(id) = tail.first() else {
                bail!(
                    "usage: monkeys issue update <id> [--state <s>] [--title <t>] [--body <b>] [--priority <n>]"
                );
            };
            let mut state = None;
            let mut title = None;
            let mut body = None;
            let mut priority = None;
            let mut i = 1;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--state" || arg.starts_with("--state=") {
                    state = Some(take_value(tail, &mut i, "--state")?);
                } else if arg == "--title" || arg.starts_with("--title=") {
                    title = Some(take_value(tail, &mut i, "--title")?);
                } else if arg == "--body" || arg.starts_with("--body=") {
                    body = Some(take_value(tail, &mut i, "--body")?);
                } else if arg == "--priority" || arg.starts_with("--priority=") {
                    let raw = take_value(tail, &mut i, "--priority")?;
                    priority = Some(parse_i64_value(&raw, "--priority")?);
                } else {
                    bail!("unknown option '{arg}' for `issue update`");
                }
            }
            Ok(Command::IssueUpdate {
                id: id.clone(),
                state,
                title,
                body,
                priority,
            })
        }
        "claim" => {
            let (id, lease_seconds) = parse_id_and_lease(tail, "issue claim")?;
            Ok(Command::IssueClaim { id, lease_seconds })
        }
        "renew" => {
            let (id, lease_seconds) = parse_id_and_lease(tail, "issue renew")?;
            Ok(Command::IssueRenew { id, lease_seconds })
        }
        "release" => {
            let [id] = tail else {
                bail!("usage: monkeys issue release <id>");
            };
            Ok(Command::IssueRelease { id: id.clone() })
        }
        "check" => {
            let mut positionals = Vec::new();
            let mut done = true;
            let mut i = 0;
            let mut after_dd = false;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if after_dd {
                    positionals.push(arg.to_string());
                    i += 1;
                    continue;
                }
                if arg == "--" {
                    after_dd = true;
                    i += 1;
                } else if arg == "--undone" {
                    done = false;
                    i += 1;
                } else if arg.starts_with('-') {
                    bail!("unknown option '{arg}' for `issue check`");
                } else {
                    positionals.push(arg.to_string());
                    i += 1;
                }
            }
            let [id, item] = positionals.as_slice() else {
                bail!("usage: monkeys issue check <id> <item> [--undone]");
            };
            Ok(Command::IssueCheck {
                id: id.clone(),
                item: item.clone(),
                done,
            })
        }
        "complete" => {
            let Some(id) = tail.first() else {
                bail!(
                    "usage: monkeys issue complete <id> [--check-all] [--verification <text>] [--attach <url>]... [--state <s>] [--force]"
                );
            };
            let mut check_all = false;
            let mut verification = None;
            let mut attachments = Vec::new();
            let mut state = None;
            let mut force = false;
            let mut i = 1;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--check-all" {
                    check_all = true;
                    i += 1;
                } else if arg == "--verification" || arg.starts_with("--verification=") {
                    verification = Some(take_value(tail, &mut i, "--verification")?);
                } else if arg == "--attach" || arg.starts_with("--attach=") {
                    attachments.push(take_value(tail, &mut i, "--attach")?);
                } else if arg == "--state" || arg.starts_with("--state=") {
                    state = Some(take_value(tail, &mut i, "--state")?);
                } else if arg == "--force" {
                    force = true;
                    i += 1;
                } else {
                    bail!("unknown option '{arg}' for `issue complete`");
                }
            }
            Ok(Command::IssueComplete {
                id: id.clone(),
                check_all,
                verification,
                attachments,
                state,
                force,
            })
        }
        "comment" => {
            let Some(id) = tail.first() else {
                bail!("usage: monkeys issue comment <id> <body...>");
            };
            let body_parts = match tail.get(1).map(String::as_str) {
                Some("--") => &tail[2..],
                _ => &tail[1..],
            };
            if body_parts.is_empty() {
                bail!("usage: monkeys issue comment <id> <body...>");
            }
            Ok(Command::IssueComment {
                id: id.clone(),
                body: body_parts.join(" "),
            })
        }
        "attach" => {
            let mut positionals = Vec::new();
            let mut label = None;
            let mut i = 0;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--label" || arg.starts_with("--label=") {
                    label = Some(take_value(tail, &mut i, "--label")?);
                } else if arg.starts_with('-') {
                    bail!("unknown option '{arg}' for `issue attach`");
                } else {
                    positionals.push(arg.to_string());
                    i += 1;
                }
            }
            let [id, url] = positionals.as_slice() else {
                bail!("usage: monkeys issue attach <id> <url> [--label <l>]");
            };
            Ok(Command::IssueAttach {
                id: id.clone(),
                url: url.clone(),
                label,
            })
        }
        "link" => {
            let [id, kind, other] = tail else {
                bail!("usage: monkeys issue link <id> <blocks|related|duplicate> <other-id>");
            };
            if !matches!(kind.as_str(), "blocks" | "related" | "duplicate") {
                bail!("link kind must be 'blocks', 'related', or 'duplicate', got '{kind}'");
            }
            Ok(Command::IssueLink {
                id: id.clone(),
                kind: kind.clone(),
                other: other.clone(),
            })
        }
        "unlink" => {
            let [id, kind, other] = tail else {
                bail!("usage: monkeys issue unlink <id> <blocks|related|duplicate> <other-id>");
            };
            if !matches!(kind.as_str(), "blocks" | "related" | "duplicate") {
                bail!("link kind must be 'blocks', 'related', or 'duplicate', got '{kind}'");
            }
            Ok(Command::IssueUnlink {
                id: id.clone(),
                kind: kind.clone(),
                other: other.clone(),
            })
        }
        "archive" => {
            let Some(id) = tail.first() else {
                bail!("usage: monkeys issue archive <id> [--unarchive]");
            };
            let mut archived = true;
            for arg in &tail[1..] {
                if arg == "--unarchive" {
                    archived = false;
                } else {
                    bail!("unknown option '{arg}' for `issue archive`");
                }
            }
            Ok(Command::IssueArchive {
                id: id.clone(),
                archived,
            })
        }
        "archive-done" => {
            let mut project = None;
            let mut i = 0;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--project" || arg.starts_with("--project=") {
                    project = Some(take_value(tail, &mut i, "--project")?);
                } else {
                    bail!("unknown option '{arg}' for `issue archive-done`");
                }
            }
            Ok(Command::IssueArchiveDone { project })
        }
        _ => bail!(
            "unknown `issue` subcommand '{sub}'; expected list, show, create, update, claim, renew, release, check, complete, comment, attach, link, archive, or archive-done"
        ),
    }
}

fn parse_run(args: &[String]) -> anyhow::Result<Command> {
    let Some(sub) = args.first().map(String::as_str) else {
        bail!("usage: monkeys run <list|next|renew|finish|cancel> ...");
    };
    let tail = &args[1..];
    match sub {
        "list" => {
            let mut agent = None;
            let mut status = None;
            let mut limit = None;
            let mut i = 0;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--agent" || arg.starts_with("--agent=") {
                    agent = Some(take_value(tail, &mut i, "--agent")?);
                } else if arg == "--status" || arg.starts_with("--status=") {
                    status = Some(take_value(tail, &mut i, "--status")?);
                } else if arg == "--limit" || arg.starts_with("--limit=") {
                    let raw = take_value(tail, &mut i, "--limit")?;
                    limit = Some(parse_usize_value(&raw, "--limit")?);
                } else {
                    bail!("unknown option '{arg}' for `run list`");
                }
            }
            Ok(Command::RunList {
                agent,
                status,
                limit,
            })
        }
        "next" => {
            let mut lease_seconds = None;
            let mut wait_seconds = None;
            let mut i = 0;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--lease" || arg.starts_with("--lease=") {
                    let raw = take_value(tail, &mut i, "--lease")?;
                    lease_seconds = Some(parse_i64_value(&raw, "--lease")?);
                } else if arg == "--wait" || arg.starts_with("--wait=") {
                    let raw = take_value(tail, &mut i, "--wait")?;
                    wait_seconds = Some(parse_u64_value(&raw, "--wait")?);
                } else {
                    bail!("unknown option '{arg}' for `run next`");
                }
            }
            Ok(Command::RunNext {
                lease_seconds,
                wait_seconds,
            })
        }
        "renew" => {
            let (id, lease_seconds) = parse_id_and_lease(tail, "run renew")?;
            Ok(Command::RunRenew { id, lease_seconds })
        }
        "finish" => {
            let Some(id) = tail.first() else {
                bail!(
                    "usage: monkeys run finish <id> --outcome <done|approved|changes_requested|failed> [--comment <text>] [--error <text>] [--model <m>] [--input-tokens <n>] [--output-tokens <n>] [--cache-read-tokens <n>] [--cost-usd <f>]"
                );
            };
            let mut outcome = None;
            let mut comment = None;
            let mut error = None;
            let mut model = None;
            let mut input_tokens = None;
            let mut output_tokens = None;
            let mut cache_read_tokens = None;
            let mut cost_usd = None;
            let mut i = 1;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--outcome" || arg.starts_with("--outcome=") {
                    outcome = Some(take_value(tail, &mut i, "--outcome")?);
                } else if arg == "--comment" || arg.starts_with("--comment=") {
                    comment = Some(take_value(tail, &mut i, "--comment")?);
                } else if arg == "--error" || arg.starts_with("--error=") {
                    error = Some(take_value(tail, &mut i, "--error")?);
                } else if arg == "--model" || arg.starts_with("--model=") {
                    model = Some(take_value(tail, &mut i, "--model")?);
                } else if arg == "--input-tokens" || arg.starts_with("--input-tokens=") {
                    let raw = take_value(tail, &mut i, "--input-tokens")?;
                    input_tokens = Some(parse_i64_value(&raw, "--input-tokens")?);
                } else if arg == "--output-tokens" || arg.starts_with("--output-tokens=") {
                    let raw = take_value(tail, &mut i, "--output-tokens")?;
                    output_tokens = Some(parse_i64_value(&raw, "--output-tokens")?);
                } else if arg == "--cache-read-tokens" || arg.starts_with("--cache-read-tokens=") {
                    let raw = take_value(tail, &mut i, "--cache-read-tokens")?;
                    cache_read_tokens = Some(parse_i64_value(&raw, "--cache-read-tokens")?);
                } else if arg == "--cost-usd" || arg.starts_with("--cost-usd=") {
                    let raw = take_value(tail, &mut i, "--cost-usd")?;
                    cost_usd = Some(parse_f64_value(&raw, "--cost-usd")?);
                } else {
                    bail!("unknown option '{arg}' for `run finish`");
                }
            }
            let outcome = outcome
                .context("--outcome is required (done, approved, changes_requested, or failed)")?;
            if !matches!(
                outcome.as_str(),
                "done" | "approved" | "changes_requested" | "failed"
            ) {
                bail!(
                    "--outcome must be 'done', 'approved', 'changes_requested', or 'failed', got '{outcome}'"
                );
            }
            Ok(Command::RunFinish {
                id: id.clone(),
                outcome,
                comment,
                error,
                model,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cost_usd,
            })
        }
        "cancel" => {
            let [id] = tail else {
                bail!("usage: monkeys run cancel <id>");
            };
            Ok(Command::RunCancel { id: id.clone() })
        }
        _ => {
            bail!("unknown `run` subcommand '{sub}'; expected list, next, renew, finish, or cancel")
        }
    }
}

fn parse_schedule(args: &[String]) -> anyhow::Result<Command> {
    let Some(sub) = args.first().map(String::as_str) else {
        bail!("usage: monkeys schedule <list|trigger> ...");
    };
    let tail = &args[1..];
    match sub {
        "list" => {
            ensure_no_extra(tail, "schedule list")?;
            Ok(Command::ScheduleList)
        }
        "trigger" => {
            let [id] = tail else {
                bail!("usage: monkeys schedule trigger <id>");
            };
            Ok(Command::ScheduleTrigger { id: id.clone() })
        }
        _ => bail!("unknown `schedule` subcommand '{sub}'; expected list or trigger"),
    }
}

fn parse_webhook(args: &[String]) -> anyhow::Result<Command> {
    let Some(sub) = args.first().map(String::as_str) else {
        bail!("usage: monkeys webhook <list|create|delete> ...");
    };
    let tail = &args[1..];
    match sub {
        "list" => {
            ensure_no_extra(tail, "webhook list")?;
            Ok(Command::WebhookList)
        }
        "create" => {
            let mut name: Option<String> = None;
            let mut source: Option<String> = None;
            let mut workflow_id: Option<String> = None;
            let mut agent_name: Option<String> = None;
            let mut project_id: Option<String> = None;
            let mut label_filter: Option<String> = None;
            let mut prompt_template: Option<String> = None;
            let mut i = 0;
            let mut after_dd = false;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if after_dd {
                    if name.is_none() {
                        name = Some(arg.to_string());
                        i += 1;
                    } else {
                        bail!("unexpected positional argument '{arg}' for `webhook create`");
                    }
                    continue;
                }
                if arg == "--" {
                    after_dd = true;
                    i += 1;
                } else if arg == "--source" || arg.starts_with("--source=") {
                    source = Some(take_value(tail, &mut i, "--source")?);
                } else if arg == "--workflow" || arg.starts_with("--workflow=") {
                    workflow_id = Some(take_value(tail, &mut i, "--workflow")?);
                } else if arg == "--agent" || arg.starts_with("--agent=") {
                    agent_name = Some(take_value(tail, &mut i, "--agent")?);
                } else if arg == "--project" || arg.starts_with("--project=") {
                    project_id = Some(take_value(tail, &mut i, "--project")?);
                } else if arg == "--label" || arg.starts_with("--label=") {
                    label_filter = Some(take_value(tail, &mut i, "--label")?);
                } else if arg == "--prompt" || arg.starts_with("--prompt=") {
                    prompt_template = Some(take_value(tail, &mut i, "--prompt")?);
                } else if arg.starts_with('-') {
                    bail!("unknown option '{arg}' for `webhook create`");
                } else if name.is_none() {
                    name = Some(arg.to_string());
                    i += 1;
                } else {
                    bail!("unexpected positional argument '{arg}' for `webhook create`");
                }
            }
            if let Some(ref src) = source
                && !matches!(src.as_str(), "generic" | "github" | "linear")
            {
                bail!("--source must be 'generic', 'github', or 'linear', got '{src}'");
            }
            let name = name.context(
                "usage: monkeys webhook create <name> [--source generic|github|linear] [--workflow <id>] [--agent <name>] [--project <id>] [--label <l>] [--prompt <p>]",
            )?;
            Ok(Command::WebhookCreate {
                name,
                source,
                workflow_id,
                agent_name,
                project_id,
                label_filter,
                prompt_template,
            })
        }
        "delete" => {
            let [id] = tail else {
                bail!("usage: monkeys webhook delete <id>");
            };
            Ok(Command::WebhookDelete { id: id.clone() })
        }
        _ => bail!("unknown `webhook` subcommand '{sub}'; expected list, create, or delete"),
    }
}

fn parse_workflow(args: &[String]) -> anyhow::Result<Command> {
    let Some(sub) = args.first().map(String::as_str) else {
        bail!("usage: monkeys workflow <list|start|runs|resume> ...");
    };
    let tail = &args[1..];
    match sub {
        "list" => {
            ensure_no_extra(tail, "workflow list")?;
            Ok(Command::WorkflowList)
        }
        "start" => {
            let [workflow_id, issue_id] = tail else {
                bail!("usage: monkeys workflow start <workflow-id> <issue-id>");
            };
            Ok(Command::WorkflowStart {
                workflow_id: workflow_id.clone(),
                issue_id: issue_id.clone(),
            })
        }
        "runs" => {
            let mut workflow_id = None;
            let mut issue_id = None;
            let mut i = 0;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--workflow" || arg.starts_with("--workflow=") {
                    workflow_id = Some(take_value(tail, &mut i, "--workflow")?);
                } else if arg == "--issue" || arg.starts_with("--issue=") {
                    issue_id = Some(take_value(tail, &mut i, "--issue")?);
                } else {
                    bail!("unknown option '{arg}' for `workflow runs`");
                }
            }
            Ok(Command::WorkflowRuns {
                workflow_id,
                issue_id,
            })
        }
        "resume" => {
            let [id] = tail else {
                bail!("usage: monkeys workflow resume <workflow-run-id>");
            };
            Ok(Command::WorkflowResume { id: id.clone() })
        }
        "signal" => {
            let Some(id) = tail.first() else {
                bail!(
                    "usage: monkeys workflow signal <workflow-run-id> --outcome <done|approved|changes_requested|failed> [--comment <text>]"
                );
            };
            let mut outcome = None;
            let mut comment = None;
            let mut i = 1;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--outcome" || arg.starts_with("--outcome=") {
                    outcome = Some(take_value(tail, &mut i, "--outcome")?);
                } else if arg == "--comment" || arg.starts_with("--comment=") {
                    comment = Some(take_value(tail, &mut i, "--comment")?);
                } else {
                    bail!("unknown option '{arg}' for `workflow signal`");
                }
            }
            let Some(outcome) = outcome else {
                bail!("`workflow signal` requires --outcome");
            };
            Ok(Command::WorkflowSignal {
                id: id.clone(),
                outcome,
                comment,
            })
        }
        _ => bail!(
            "unknown `workflow` subcommand '{sub}'; expected list, start, runs, resume, or signal"
        ),
    }
}

fn parse_profile(args: &[String]) -> anyhow::Result<Command> {
    let Some(sub) = args.first().map(String::as_str) else {
        bail!("usage: monkeys profile list");
    };
    let tail = &args[1..];
    match sub {
        "list" => {
            ensure_no_extra(tail, "profile list")?;
            Ok(Command::ProfileList)
        }
        _ => bail!("unknown `profile` subcommand '{sub}'; expected list"),
    }
}

fn parse_agent_type(args: &[String]) -> anyhow::Result<Command> {
    let Some(sub) = args.first().map(String::as_str) else {
        bail!("usage: monkeys agent-type list");
    };
    let tail = &args[1..];
    match sub {
        "list" => {
            ensure_no_extra(tail, "agent-type list")?;
            Ok(Command::AgentTypeList)
        }
        _ => bail!("unknown `agent-type` subcommand '{sub}'; expected list"),
    }
}

fn parse_id_and_lease(tail: &[String], context: &str) -> anyhow::Result<(String, Option<i64>)> {
    let Some(id) = tail.first() else {
        bail!("usage: monkeys {context} <id> [--lease <secs>]");
    };
    let mut lease_seconds = None;
    let mut i = 1;
    while i < tail.len() {
        let arg = tail[i].as_str();
        if arg == "--lease" || arg.starts_with("--lease=") {
            let raw = take_value(tail, &mut i, "--lease")?;
            lease_seconds = Some(parse_i64_value(&raw, "--lease")?);
        } else {
            bail!("unknown option '{arg}' for `{context}`");
        }
    }
    Ok((id.clone(), lease_seconds))
}

fn execute(client: &Client, command: &Command) -> anyhow::Result<Value> {
    match command {
        Command::Help => unreachable!("help is handled before execute"),
        Command::Me => client.get("/me", true),
        Command::Health => client.get("/healthz", false),
        Command::PlanList => client.get("/projects", true),
        Command::PlanShow { id } => client.get(&format!("/projects/{}", encode_segment(id)), true),
        Command::PlanStatus { id } => {
            client.get(&format!("/projects/{}/status", encode_segment(id)), true)
        }
        Command::PlanCreate { file } => {
            let raw = if file == "-" {
                let mut buf = String::new();
                std::io::stdin()
                    .read_to_string(&mut buf)
                    .context("failed to read plan JSON from stdin")?;
                buf
            } else {
                fs::read_to_string(file)
                    .with_context(|| format!("failed to read plan file '{file}'"))?
            };
            let payload: Value =
                serde_json::from_str(&raw).context("plan input is not valid JSON")?;
            client.post("/projects", Some(payload))
        }
        Command::PlanUpdate {
            id,
            repo,
            default_branch,
            review_agent,
            build_agent,
            name,
            summary,
        } => {
            let mut body = Map::new();
            if let Some(repo) = repo {
                body.insert("repo".to_string(), json!(repo));
            }
            if let Some(default_branch) = default_branch {
                body.insert("default_branch".to_string(), json!(default_branch));
            }
            if let Some(review_agent) = review_agent {
                body.insert("review_agent".to_string(), json!(review_agent));
            }
            if let Some(build_agent) = build_agent {
                body.insert("build_agent".to_string(), json!(build_agent));
            }
            if let Some(name) = name {
                body.insert("name".to_string(), json!(name));
            }
            if let Some(summary) = summary {
                body.insert("summary".to_string(), json!(summary));
            }
            client.patch(
                &format!("/projects/{}", encode_segment(id)),
                Value::Object(body),
            )
        }
        Command::PlanBuild {
            id,
            agent_name,
            issue_id,
            prompt,
        } => {
            let mut body = Map::new();
            if let Some(agent_name) = agent_name {
                body.insert("agent_name".to_string(), json!(agent_name));
            }
            if let Some(issue_id) = issue_id {
                body.insert("issue_id".to_string(), json!(issue_id));
            }
            if let Some(prompt) = prompt {
                body.insert("prompt".to_string(), json!(prompt));
            }
            client.post(
                &format!("/projects/{}/build", encode_segment(id)),
                Some(Value::Object(body)),
            )
        }
        Command::PlanApprove { id, status, note } => {
            let mut body = Map::new();
            body.insert("status".to_string(), json!(status));
            if let Some(note) = note {
                body.insert("note".to_string(), json!(note));
            }
            client.post(
                &format!("/projects/{}/approve", encode_segment(id)),
                Some(Value::Object(body)),
            )
        }
        Command::PlanNext {
            id,
            lease_seconds,
            force,
        } => {
            let mut body = Map::new();
            if let Some(secs) = lease_seconds {
                body.insert("lease_seconds".to_string(), json!(secs));
            }
            if *force {
                body.insert("force".to_string(), json!(true));
            }
            client.post(
                &format!("/projects/{}/next", encode_segment(id)),
                Some(Value::Object(body)),
            )
        }
        Command::PlanExport { id } => {
            client.get(&format!("/projects/{}/export", encode_segment(id)), true)
        }
        Command::PlanArchive { id, archived } => {
            let action = if *archived { "archive" } else { "unarchive" };
            client.post(&format!("/projects/{}/{action}", encode_segment(id)), None)
        }
        Command::PluginWorker {
            plugins_dir,
            wait_seconds,
            once,
        } => execute_plugin_worker(client, plugins_dir, *wait_seconds, *once),
        Command::Worker {
            name,
            max_workers,
            poll_seconds,
            lease_seconds,
            workspace_dir,
            log_dir,
            repos,
            dry_run,
            once,
        } => {
            let repo_map = crate::worker::parse_repo_mappings(repos)?;
            let default_ws = std::env::var("HOME")
                .map(|h| {
                    std::path::PathBuf::from(h).join(".local/share/infinite-monkeys/workspaces")
                })
                .unwrap_or_else(|_| std::path::PathBuf::from("/tmp/monkeys-workspaces"));
            let ws_dir = workspace_dir
                .as_deref()
                .map(std::path::PathBuf::from)
                .unwrap_or(default_ws);
            let logs = log_dir
                .as_deref()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from("/tmp/monkeys-worker-logs"));
            let default_cwd = std::env::current_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."));
            crate::worker::run(&crate::worker::WorkerConfig {
                server_url: client.base_url.clone(),
                token: client.token.clone(),
                name: name.clone(),
                max_workers: *max_workers,
                poll_seconds: *poll_seconds,
                lease_seconds: *lease_seconds,
                workspace_dir: ws_dir,
                log_dir: logs,
                repo_map,
                default_cwd,
                dry_run: *dry_run,
                once: *once,
            })?;
            Ok(json!({ "ok": true }))
        }
        Command::PlanWait {
            id,
            after_version,
            timeout_secs,
        } => {
            let path = match after_version {
                Some(v) => format!("/projects/{}/reviews?after_version={v}", encode_segment(id)),
                None => format!("/projects/{}/reviews", encode_segment(id)),
            };
            let deadline = std::time::Instant::now() + Duration::from_secs(*timeout_secs);
            let mut initial_status: Option<String> = None;
            loop {
                let mut value = client.get(&path, true)?;
                let current_version = value
                    .get("spec_version")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let current_status = value
                    .get("approval_status")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let baseline_status = initial_status.get_or_insert_with(|| current_status.clone());
                let changed = after_version.is_some_and(|v| current_version > v)
                    || current_status != *baseline_status;
                if changed {
                    if let Some(map) = value.as_object_mut() {
                        map.insert("timed_out".to_string(), json!(false));
                    }
                    break Ok(value);
                }
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    if let Some(map) = value.as_object_mut() {
                        map.insert("timed_out".to_string(), json!(true));
                    }
                    break Ok(value);
                }
                std::thread::sleep(remaining.min(Duration::from_secs(2)));
            }
        }
        Command::IssueList => client.get("/issues", true),
        Command::IssueShow { id } => client.get(&format!("/issues/{}", encode_segment(id)), true),
        Command::IssueCreate {
            title,
            body,
            project,
            milestone,
            priority,
            labels,
        } => {
            let mut payload = Map::new();
            payload.insert("title".to_string(), json!(title));
            if let Some(body) = body {
                payload.insert("body".to_string(), json!(body));
            }
            if let Some(project) = project {
                payload.insert("project".to_string(), json!(project));
            }
            if let Some(milestone) = milestone {
                payload.insert("milestone".to_string(), json!(milestone));
            }
            if let Some(priority) = priority {
                payload.insert("priority".to_string(), json!(priority));
            }
            if !labels.is_empty() {
                payload.insert("labels".to_string(), json!(labels));
            }
            client.post("/issues", Some(Value::Object(payload)))
        }
        Command::IssueUpdate {
            id,
            state,
            title,
            body,
            priority,
        } => {
            let mut payload = Map::new();
            if let Some(state) = state {
                payload.insert("state".to_string(), json!(state));
            }
            if let Some(title) = title {
                payload.insert("title".to_string(), json!(title));
            }
            if let Some(body) = body {
                payload.insert("body".to_string(), json!(body));
            }
            if let Some(priority) = priority {
                payload.insert("priority".to_string(), json!(priority));
            }
            client.patch(
                &format!("/issues/{}", encode_segment(id)),
                Value::Object(payload),
            )
        }
        Command::IssueClaim { id, lease_seconds } => {
            let body = lease_body(*lease_seconds);
            client.post(&format!("/issues/{}/claim", encode_segment(id)), body)
        }
        Command::IssueRenew { id, lease_seconds } => {
            let body = lease_body(*lease_seconds);
            client.post(&format!("/issues/{}/renew", encode_segment(id)), body)
        }
        Command::IssueRelease { id } => {
            client.post(&format!("/issues/{}/release", encode_segment(id)), None)
        }
        Command::IssueCheck { id, item, done } => client.post(
            &format!("/issues/{}/check", encode_segment(id)),
            Some(json!({ "item": item, "done": done })),
        ),
        Command::IssueComplete {
            id,
            check_all,
            verification,
            attachments,
            state,
            force,
        } => {
            let mut payload = Map::new();
            if *check_all {
                payload.insert("check_all".to_string(), json!(true));
            }
            if let Some(verification) = verification {
                payload.insert("verification".to_string(), json!(verification));
            }
            if !attachments.is_empty() {
                payload.insert("attachments".to_string(), json!(attachments));
            }
            if let Some(state) = state {
                payload.insert("state".to_string(), json!(state));
            }
            if *force {
                payload.insert("force".to_string(), json!(true));
            }
            client.post(
                &format!("/issues/{}/complete", encode_segment(id)),
                Some(Value::Object(payload)),
            )
        }
        Command::IssueComment { id, body } => client.post(
            &format!("/issues/{}/comments", encode_segment(id)),
            Some(json!({ "body": body })),
        ),
        Command::IssueAttach { id, url, label } => {
            let mut payload = Map::new();
            payload.insert("url".to_string(), json!(url));
            if let Some(label) = label {
                payload.insert("label".to_string(), json!(label));
            }
            client.post(
                &format!("/issues/{}/attachments", encode_segment(id)),
                Some(Value::Object(payload)),
            )
        }
        Command::IssueLink { id, kind, other } => client.post(
            &format!("/issues/{}/links", encode_segment(id)),
            Some(json!({ "kind": kind, "other": other })),
        ),
        Command::IssueUnlink { id, kind, other } => client.delete(&format!(
            "/issues/{}/links?kind={}&other={}",
            encode_segment(id),
            encode_segment(kind),
            encode_segment(other)
        )),
        Command::IssueArchive { id, archived } => {
            let action = if *archived { "archive" } else { "unarchive" };
            client.post(&format!("/issues/{}/{action}", encode_segment(id)), None)
        }
        Command::IssueArchiveDone { project } => {
            let mut payload = Map::new();
            if let Some(project) = project {
                payload.insert("project".to_string(), json!(project));
            }
            client.post("/issues/archive-done", Some(Value::Object(payload)))
        }
        Command::RunList {
            agent,
            status,
            limit,
        } => {
            let mut params = Vec::new();
            if let Some(agent) = agent {
                params.push(("agent", agent.as_str()));
            }
            if let Some(status) = status {
                params.push(("status", status.as_str()));
            }
            let limit_str = limit.map(|n| n.to_string());
            if let Some(ref limit_str) = limit_str {
                params.push(("limit", limit_str.as_str()));
            }
            let path = format!("/runs{}", format_query(&params));
            client.get(&path, true)
        }
        Command::RunNext {
            lease_seconds,
            wait_seconds,
        } => {
            let mut payload = Map::new();
            if let Some(secs) = lease_seconds {
                payload.insert("lease_seconds".to_string(), json!(secs));
            }
            let wait = wait_seconds.unwrap_or(0);
            if wait_seconds.is_some() {
                payload.insert("wait_seconds".to_string(), json!(wait));
            }
            let timeout = Duration::from_secs(
                wait.saturating_add(WAIT_TIMEOUT_BUFFER_SECS)
                    .max(DEFAULT_TIMEOUT_SECS),
            );
            client.post_with_timeout("/runs/next", Some(Value::Object(payload)), timeout)
        }
        Command::RunRenew { id, lease_seconds } => {
            let body = lease_body(*lease_seconds);
            client.post(&format!("/runs/{}/renew", encode_segment(id)), body)
        }
        Command::RunFinish {
            id,
            outcome,
            comment,
            error,
            model,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cost_usd,
        } => {
            let mut payload = Map::new();
            payload.insert("outcome".to_string(), json!(outcome));
            if let Some(comment) = comment {
                payload.insert("comment".to_string(), json!(comment));
            }
            if let Some(error) = error {
                payload.insert("error".to_string(), json!(error));
            }
            let mut usage = Map::new();
            if let Some(model) = model {
                usage.insert("model".to_string(), json!(model));
            }
            if let Some(input_tokens) = input_tokens {
                usage.insert("input_tokens".to_string(), json!(input_tokens));
            }
            if let Some(output_tokens) = output_tokens {
                usage.insert("output_tokens".to_string(), json!(output_tokens));
            }
            if let Some(cache_read_tokens) = cache_read_tokens {
                usage.insert("cache_read_tokens".to_string(), json!(cache_read_tokens));
            }
            if let Some(cost_usd) = cost_usd {
                usage.insert("cost_usd".to_string(), json!(cost_usd));
            }
            if !usage.is_empty() {
                payload.insert("usage".to_string(), Value::Object(usage));
            }
            client.post(
                &format!("/runs/{}/finish", encode_segment(id)),
                Some(Value::Object(payload)),
            )
        }
        Command::RunCancel { id } => {
            client.post(&format!("/runs/{}/cancel", encode_segment(id)), None)
        }
        Command::ScheduleList => client.get("/schedules", true),
        Command::ScheduleTrigger { id } => {
            client.post(&format!("/schedules/{}/trigger", encode_segment(id)), None)
        }
        Command::WebhookList => client.get("/webhooks", true),
        Command::WebhookCreate {
            name,
            source,
            workflow_id,
            agent_name,
            project_id,
            label_filter,
            prompt_template,
        } => {
            let mut payload = Map::new();
            payload.insert("name".to_string(), json!(name));
            if let Some(source) = source {
                payload.insert("source".to_string(), json!(source));
            }
            if let Some(workflow_id) = workflow_id {
                payload.insert("workflow_id".to_string(), json!(workflow_id));
            }
            if let Some(agent_name) = agent_name {
                payload.insert("agent_name".to_string(), json!(agent_name));
            }
            if let Some(project_id) = project_id {
                payload.insert("project_id".to_string(), json!(project_id));
            }
            if let Some(label_filter) = label_filter {
                payload.insert("label_filter".to_string(), json!(label_filter));
            }
            if let Some(prompt_template) = prompt_template {
                payload.insert("prompt_template".to_string(), json!(prompt_template));
            }
            client.post("/webhooks", Some(Value::Object(payload)))
        }
        Command::WebhookDelete { id } => {
            client.delete(&format!("/webhooks/{}", encode_segment(id)))
        }
        Command::WorkflowList => client.get("/workflows", true),
        Command::WorkflowStart {
            workflow_id,
            issue_id,
        } => client.post(
            &format!("/workflows/{}/start", encode_segment(workflow_id)),
            Some(json!({ "issue_id": issue_id })),
        ),
        Command::WorkflowRuns {
            workflow_id,
            issue_id,
        } => {
            let mut params = Vec::new();
            if let Some(workflow_id) = workflow_id {
                params.push(("workflow_id", workflow_id.as_str()));
            }
            if let Some(issue_id) = issue_id {
                params.push(("issue_id", issue_id.as_str()));
            }
            let path = format!("/workflow-runs{}", format_query(&params));
            client.get(&path, true)
        }
        Command::WorkflowResume { id } => client.post(
            &format!("/workflow-runs/{}/resume", encode_segment(id)),
            None,
        ),
        Command::WorkflowSignal {
            id,
            outcome,
            comment,
        } => {
            let mut payload = Map::new();
            payload.insert("outcome".to_string(), json!(outcome));
            if let Some(comment) = comment {
                payload.insert("comment".to_string(), json!(comment));
            }
            client.post(
                &format!("/workflow-runs/{}/signal", encode_segment(id)),
                Some(Value::Object(payload)),
            )
        }
        Command::ProfileList => client.get("/agent-profiles", true),
        Command::AgentTypeList => client.get("/agent-types", true),
    }
}

fn lease_body(lease_seconds: Option<i64>) -> Option<Value> {
    lease_seconds.map(|secs| json!({ "lease_seconds": secs }))
}

fn encode_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(hex_digit(byte >> 4));
            out.push(hex_digit(byte & 0x0f));
        }
    }
    out
}

fn format_query(params: &[(&str, &str)]) -> String {
    if params.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{}={}", encode_segment(k), encode_segment(v)))
        .collect();
    format!("?{}", parts.join("&"))
}

fn hex_digit(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => unreachable!("nibble is 0..=15"),
    }
}

fn format_human(command: &Command, value: &Value) -> String {
    match command {
        Command::Help => format!("{USAGE}\n"),
        Command::Me => format!("{} (via {})\n", s(value, "agent"), s(value, "via")),
        Command::Health => {
            if value.get("ok").and_then(Value::as_bool) == Some(true) {
                "ok\n".to_string()
            } else {
                "unhealthy\n".to_string()
            }
        }
        Command::PlanList => {
            let Some(items) = value.as_array() else {
                return format!("{value}\n");
            };
            if items.is_empty() {
                return "no plans\n".to_string();
            }
            let mut out = String::new();
            for item in items {
                let p = &item["project"];
                let c = &item["counts"];
                out.push_str(&format!(
                    "{}  {}  [{}/{}]  {}/{} done ({} ready, {} blocked)\n",
                    s(p, "id"),
                    s(p, "name"),
                    s(p, "approval_status"),
                    s(p, "status"),
                    n(c, "done"),
                    n(c, "total"),
                    n(c, "ready"),
                    n(c, "blocked"),
                ));
            }
            out
        }
        Command::PlanShow { .. } => {
            let p = &value["project"];
            let mut out = format!(
                "{}  {}  [{}/{}]\n",
                s(p, "id"),
                s(p, "name"),
                s(p, "approval_status"),
                s(p, "status"),
            );
            let summary = s(p, "summary");
            if !summary.is_empty() {
                out.push_str(&format!("{summary}\n"));
            }
            for (label, key) in [
                ("repo", "repo"),
                ("default_branch", "default_branch"),
                ("review_agent", "review_agent"),
                ("build_agent", "build_agent"),
            ] {
                if let Some(val) = p.get(key).and_then(Value::as_str).filter(|v| !v.is_empty()) {
                    out.push_str(&format!("{label}: {val}\n"));
                }
            }
            if let Some(issues) = value.get("issues").and_then(Value::as_array) {
                for issue in issues {
                    out.push_str(&format!(
                        "  {}  [{}]  {}\n",
                        s(issue, "id"),
                        s(issue, "state"),
                        s(issue, "title"),
                    ));
                }
            }
            out
        }
        Command::PlanStatus { .. } => {
            let p = &value["project"];
            let c = &value["counts"];
            let mut out = format!(
                "{}  {}  [{}/{}]\n{}/{} done, {} in_progress, {} in_review, {} ready, {} blocked\n",
                s(p, "id"),
                s(p, "name"),
                s(p, "approval_status"),
                s(p, "status"),
                n(c, "done"),
                n(c, "total"),
                n(c, "in_progress"),
                n(c, "in_review"),
                n(c, "ready"),
                n(c, "blocked"),
            );
            for (label, key) in [("ready", "ready"), ("in_progress", "in_progress")] {
                if let Some(arr) = value.get(key).and_then(Value::as_array)
                    && !arr.is_empty()
                {
                    out.push_str(&format!("{label}:\n"));
                    for issue in arr {
                        out.push_str(&format!("  {}  {}\n", s(issue, "id"), s(issue, "title")));
                    }
                }
            }
            if let Some(arr) = value.get("blocked").and_then(Value::as_array)
                && !arr.is_empty()
            {
                out.push_str("blocked:\n");
                for entry in arr {
                    let issue = &entry["issue"];
                    let blockers: Vec<&str> = entry
                        .get("blocked_by")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "  {}  {} (by {})\n",
                        s(issue, "id"),
                        s(issue, "title"),
                        blockers.join(", "),
                    ));
                }
            }
            out
        }
        Command::PlanCreate { .. } => {
            let p = &value["project"];
            let issue_count = value
                .get("issues")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let ready_count = value
                .get("ready")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            format!(
                "created {} ({}): {issue_count} issue(s), {ready_count} ready\n",
                s(p, "id"),
                s(p, "name"),
            )
        }
        Command::PlanUpdate { .. } => {
            format!(
                "updated {}  {}  [{}/{}]\n",
                s(value, "id"),
                s(value, "name"),
                s(value, "approval_status"),
                s(value, "status"),
            )
        }
        Command::PlanBuild { .. } => {
            let run = &value["run"];
            let queued = if value.get("already_queued").and_then(Value::as_bool) == Some(true) {
                " (already queued)"
            } else {
                ""
            };
            format!(
                "{}  [{}]  {}{queued}\n",
                s(run, "id"),
                s(run, "status"),
                s(run, "agent_name"),
            )
        }
        Command::PlanApprove { .. } => {
            let note = value
                .get("approval_note")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            match note {
                Some(note) => format!(
                    "{}: {} ({note})\n",
                    s(value, "id"),
                    s(value, "approval_status"),
                ),
                None => format!("{}: {}\n", s(value, "id"), s(value, "approval_status")),
            }
        }
        Command::PlanNext { .. } => {
            if value.is_null() {
                return "no ready step\n".to_string();
            }
            let issue = &value["issue"];
            let mut out = format!(
                "{}  [{}]  {}\n",
                s(issue, "id"),
                s(issue, "state"),
                s(issue, "title"),
            );
            if let Some(warning) = value.get("warning").and_then(Value::as_str) {
                out.push_str(&format!("warning: {warning}\n"));
            }
            out
        }
        Command::PlanExport { .. } => {
            let md = value.get("markdown").and_then(Value::as_str).unwrap_or("");
            if md.is_empty() || md.ends_with('\n') {
                md.to_string()
            } else {
                format!("{md}\n")
            }
        }
        Command::PlanArchive { archived, .. } | Command::IssueArchive { archived, .. } => {
            let label = if *archived { "archived" } else { "unarchived" };
            format!("{}: {label}\n", s(value, "id"))
        }
        Command::PluginWorker { .. } => {
            let processed = value.get("processed").and_then(Value::as_u64).unwrap_or(0);
            format!("plugin-worker exited after processing {processed} run(s)\n")
        }
        Command::Worker { .. } => "worker exited cleanly\n".to_string(),
        Command::PlanWait { .. } => {
            let timed_out = value
                .get("timed_out")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let version = value
                .get("spec_version")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if timed_out {
                format!(
                    "{}: timed out at spec v{version} ({})\n",
                    s(value, "project_id"),
                    s(value, "approval_status"),
                )
            } else {
                format!(
                    "{}: spec v{version} ({})\n",
                    s(value, "project_id"),
                    s(value, "approval_status"),
                )
            }
        }
        Command::IssueList => {
            let Some(items) = value.as_array() else {
                return format!("{value}\n");
            };
            if items.is_empty() {
                return "no issues\n".to_string();
            }
            let mut out = String::new();
            for issue in items {
                out.push_str(&format!(
                    "{}  [{}]  p{}  {}\n",
                    s(issue, "id"),
                    s(issue, "state"),
                    n(issue, "priority"),
                    s(issue, "title"),
                ));
            }
            out
        }
        Command::IssueShow { .. } => {
            let mut out = format!(
                "{}  [{}]  p{}  {}\n",
                s(value, "id"),
                s(value, "state"),
                n(value, "priority"),
                s(value, "title"),
            );
            if let Some(project) = value.get("project").and_then(Value::as_str) {
                out.push_str(&format!("project: {project}\n"));
            }
            if let Some(claimed_by) = value.get("claimed_by").and_then(Value::as_str) {
                let until = n(value, "lease_until");
                out.push_str(&format!("claimed_by: {claimed_by} (until {until})\n"));
            }
            let body = s(value, "body");
            if !body.is_empty() {
                out.push_str(&format!("\n{body}\n"));
            }
            out
        }
        Command::IssueCreate { .. } | Command::IssueUpdate { .. } => {
            format!(
                "{}  [{}]  {}\n",
                s(value, "id"),
                s(value, "state"),
                s(value, "title"),
            )
        }
        Command::IssueClaim { .. } => format!(
            "{} claimed by {} until {}\n",
            s(value, "id"),
            s(value, "claimed_by"),
            n(value, "lease_until"),
        ),
        Command::IssueRenew { .. } => format!(
            "{} renewed until {}\n",
            s(value, "id"),
            n(value, "lease_until"),
        ),
        Command::IssueRelease { .. } => format!("{} released\n", s(value, "id")),
        Command::IssueCheck { .. } => {
            let issue = &value["issue"];
            let criteria = value.get("criteria").and_then(Value::as_array);
            match criteria {
                Some(items) => {
                    let done = items
                        .iter()
                        .filter(|c| c.get("checked").and_then(Value::as_bool) == Some(true))
                        .count();
                    format!(
                        "{} updated ({done}/{} checked)\n",
                        s(issue, "id"),
                        items.len()
                    )
                }
                None => format!("{} updated\n", s(issue, "id")),
            }
        }
        Command::IssueComplete { .. } => {
            let issue = &value["issue"];
            let mut out = format!("{}  [{}]\n", s(issue, "id"), s(issue, "state"));
            if let Some(ready) = value.get("newly_ready").and_then(Value::as_array)
                && !ready.is_empty()
            {
                let ids: Vec<&str> = ready
                    .iter()
                    .filter_map(|i| i.get("id").and_then(Value::as_str))
                    .collect();
                out.push_str(&format!("newly ready: {}\n", ids.join(", ")));
            }
            out
        }
        Command::IssueComment { .. } => {
            format!("comment #{} on {}\n", n(value, "id"), s(value, "issue"),)
        }
        Command::IssueAttach { .. } => format!(
            "attachment #{} on {}: {}\n",
            n(value, "id"),
            s(value, "issue"),
            s(value, "url"),
        ),
        Command::IssueLink { .. } => format!(
            "{} {} {}\n",
            s(value, "issue"),
            s(value, "kind"),
            s(value, "other"),
        ),
        Command::IssueUnlink { id, kind, other } => {
            format!("unlinked {id} {kind} {other}\n")
        }
        Command::IssueArchiveDone { .. } => {
            let count = n(value, "archived");
            if count == 0 {
                return "no done issues to archive\n".to_string();
            }
            let ids: Vec<&str> = value
                .get("issues")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|i| i.get("id").and_then(Value::as_str))
                        .collect()
                })
                .unwrap_or_default();
            if ids.is_empty() {
                format!("archived {count} issue(s)\n")
            } else {
                format!("archived {count} issue(s): {}\n", ids.join(", "))
            }
        }
        Command::RunList { .. } => {
            let Some(items) = value.as_array() else {
                return format!("{value}\n");
            };
            if items.is_empty() {
                return "no runs\n".to_string();
            }
            let mut out = String::new();
            for run in items {
                out.push_str(&format_run_line(run));
            }
            out
        }
        Command::RunNext { .. } => {
            if value.is_null() {
                return "no queued run\n".to_string();
            }
            let mut out = format_run_line(value);
            let prompt = s(value, "prompt");
            if !prompt.is_empty() {
                out.push_str(&format!("\n{prompt}\n"));
            }
            out
        }
        Command::RunRenew { .. } => format!(
            "{} renewed until {}\n",
            s(value, "id"),
            n(value, "lease_until"),
        ),
        Command::RunFinish { .. } => {
            let run = &value["run"];
            let mut out = format!(
                "{}  [{}]  outcome={}\n",
                s(run, "id"),
                s(run, "status"),
                s(run, "outcome"),
            );
            if let Some(wf) = value.get("workflow_run").filter(|v| !v.is_null()) {
                out.push_str(&format!(
                    "workflow_run: {} [{}]\n",
                    s(wf, "id"),
                    s(wf, "status"),
                ));
            }
            if let Some(next) = value.get("next_run").filter(|v| !v.is_null()) {
                out.push_str(&format!(
                    "next_run: {} ({})\n",
                    s(next, "id"),
                    s(next, "agent_name"),
                ));
            }
            out
        }
        Command::RunCancel { .. } => format!("{}  [{}]\n", s(value, "id"), s(value, "status")),
        Command::ScheduleList => {
            let Some(items) = value.as_array() else {
                return format!("{value}\n");
            };
            if items.is_empty() {
                return "no schedules\n".to_string();
            }
            let mut out = String::new();
            for sched in items {
                let enabled = if sched.get("enabled").and_then(Value::as_bool) == Some(true) {
                    "enabled"
                } else {
                    "disabled"
                };
                out.push_str(&format!(
                    "{}  {enabled}  {}  {}  {}\n",
                    s(sched, "id"),
                    s(sched, "kind"),
                    s(sched, "agent_name"),
                    s(sched, "name"),
                ));
            }
            out
        }
        Command::ScheduleTrigger { .. } => format!(
            "enqueued {} for {}\n",
            s(value, "id"),
            s(value, "agent_name"),
        ),
        Command::WebhookList => {
            let Some(items) = value.as_array() else {
                return format!("{value}\n");
            };
            if items.is_empty() {
                return "no webhooks\n".to_string();
            }
            let mut out = String::new();
            for hook in items {
                let enabled = if hook.get("enabled").and_then(Value::as_bool) == Some(true) {
                    "enabled"
                } else {
                    "disabled"
                };
                let target = hook
                    .get("workflow_id")
                    .and_then(Value::as_str)
                    .or_else(|| hook.get("agent_name").and_then(Value::as_str))
                    .unwrap_or("-");
                let label = hook
                    .get("label_filter")
                    .and_then(Value::as_str)
                    .map(|l| format!("  label={l}"))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "{}  {enabled}  {}  {target}  {}{label}\n",
                    s(hook, "id"),
                    s(hook, "source"),
                    s(hook, "name"),
                ));
            }
            out
        }
        Command::WebhookCreate { .. } => {
            let hook = &value["webhook"];
            format!(
                "created {}  [{}]  {}\nreceive: /webhooks/{}/receive\nsigning_secret: {}\n(save this secret now; it is only shown once)\n",
                s(hook, "id"),
                s(hook, "source"),
                s(hook, "name"),
                s(hook, "id"),
                s(value, "signing_secret"),
            )
        }
        Command::WebhookDelete { id } => format!("deleted {id}\n"),
        Command::WorkflowList => {
            let Some(items) = value.as_array() else {
                return format!("{value}\n");
            };
            if items.is_empty() {
                return "no workflows\n".to_string();
            }
            let mut out = String::new();
            for wf in items {
                let enabled = if wf.get("enabled").and_then(Value::as_bool) == Some(true) {
                    "enabled"
                } else {
                    "disabled"
                };
                out.push_str(&format!("{}  {enabled}  {}\n", s(wf, "id"), s(wf, "name"),));
            }
            out
        }
        Command::WorkflowStart { .. } | Command::WorkflowResume { .. } => {
            let wf_run = &value["workflow_run"];
            let run = &value["run"];
            format!(
                "workflow_run={} [{}]  run={}\n",
                s(wf_run, "id"),
                s(wf_run, "status"),
                s(run, "id"),
            )
        }
        Command::WorkflowSignal { .. } => {
            let wf_run = &value["workflow_run"];
            let run_id = value
                .get("run")
                .filter(|v| !v.is_null())
                .and_then(|v| v.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("-");
            format!(
                "workflow_run={} [{}]  run={run_id}\n",
                s(wf_run, "id"),
                s(wf_run, "status"),
            )
        }
        Command::WorkflowRuns { .. } => {
            let Some(items) = value.as_array() else {
                return format!("{value}\n");
            };
            if items.is_empty() {
                return "no workflow runs\n".to_string();
            }
            let mut out = String::new();
            for wf_run in items {
                let step = wf_run
                    .get("current_step")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                out.push_str(&format!(
                    "{}  [{}]  wf={}  issue={}  step={step}  loops={}\n",
                    s(wf_run, "id"),
                    s(wf_run, "status"),
                    s(wf_run, "workflow_id"),
                    s(wf_run, "issue_id"),
                    n(wf_run, "loop_count"),
                ));
            }
            out
        }
        Command::ProfileList => {
            let Some(items) = value.as_array() else {
                return format!("{value}\n");
            };
            if items.is_empty() {
                return "no agent profiles\n".to_string();
            }
            let mut out = String::new();
            for p in items {
                let model = p
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|m| !m.is_empty())
                    .unwrap_or("-");
                out.push_str(&format!(
                    "{}  {}  agent={}  model={model}\n",
                    s(p, "id"),
                    s(p, "label"),
                    s(p, "agent"),
                ));
            }
            out
        }
        Command::AgentTypeList => {
            let Some(items) = value.as_array() else {
                return format!("{value}\n");
            };
            if items.is_empty() {
                return "no agent types\n".to_string();
            }
            let mut out = String::new();
            for t in items {
                out.push_str(&format!(
                    "{}  {}  bin={}\n",
                    s(t, "id"),
                    s(t, "label"),
                    s(t, "bin"),
                ));
            }
            out
        }
    }
}

fn format_run_line(run: &Value) -> String {
    let step_or_kind = run
        .get("step_key")
        .and_then(Value::as_str)
        .unwrap_or_else(|| s(run, "trigger_kind"));
    let issue = run.get("issue_id").and_then(Value::as_str).unwrap_or("-");
    format!(
        "{}  [{}]  {}  {step_or_kind}  {issue}\n",
        s(run, "id"),
        s(run, "status"),
        s(run, "agent_name"),
    )
}

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn n(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn parse_worker(args: &[String]) -> anyhow::Result<Command> {
    let mut name = std::env::var("MONKEYS_WORKER_NAME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "monkeys-worker".to_string());
    let mut max_workers: usize = 2;
    let mut poll_seconds: u64 = 2;
    let mut lease_seconds: i64 = 1800;
    let mut workspace_dir: Option<String> = None;
    let mut log_dir: Option<String> = None;
    let mut repos: Vec<String> = Vec::new();
    let mut dry_run = false;
    let mut once = false;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--name" => {
                i += 1;
                name = args.get(i).context("--name requires a value")?.clone();
            }
            "--max-workers" => {
                i += 1;
                max_workers = args
                    .get(i)
                    .context("--max-workers requires a value")?
                    .parse::<usize>()
                    .context("--max-workers must be a positive integer")?;
                if max_workers == 0 {
                    bail!("--max-workers must be >= 1");
                }
            }
            "--poll-seconds" => {
                i += 1;
                poll_seconds = args
                    .get(i)
                    .context("--poll-seconds requires a value")?
                    .parse::<u64>()
                    .context("--poll-seconds must be a non-negative integer")?;
            }
            "--lease-seconds" => {
                i += 1;
                lease_seconds = args
                    .get(i)
                    .context("--lease-seconds requires a value")?
                    .parse::<i64>()
                    .context("--lease-seconds must be a positive integer")?;
            }
            "--workspace-dir" => {
                i += 1;
                workspace_dir = Some(
                    args.get(i)
                        .context("--workspace-dir requires a value")?
                        .clone(),
                );
            }
            "--log-dir" => {
                i += 1;
                log_dir = Some(args.get(i).context("--log-dir requires a value")?.clone());
            }
            "--repo" => {
                i += 1;
                repos.push(args.get(i).context("--repo requires owner/repo=/path")?.clone());
            }
            "--dry-run" => dry_run = true,
            "--once" => once = true,
            other => bail!("unexpected worker option: {other}"),
        }
        i += 1;
    }

    Ok(Command::Worker {
        name,
        max_workers,
        poll_seconds,
        lease_seconds,
        workspace_dir,
        log_dir,
        repos,
        dry_run,
        once,
    })
}

fn parse_plugin_worker(args: &[String]) -> anyhow::Result<Command> {
    let mut plugins_dir = std::env::var("MONKEYS_PLUGINS_DIR")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let mut wait_seconds: u64 = 20;
    let mut once = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--plugins-dir" => {
                let value = args
                    .get(i + 1)
                    .context("--plugins-dir requires a value")?
                    .to_string();
                plugins_dir = Some(value);
                i += 2;
            }
            "--wait" => {
                let raw = args.get(i + 1).context("--wait requires a value")?;
                wait_seconds = raw
                    .parse::<u64>()
                    .with_context(|| format!("invalid --wait value: {raw}"))?;
                i += 2;
            }
            "--once" => {
                once = true;
                i += 1;
            }
            _ => {
                if let Some(value) = arg.strip_prefix("--plugins-dir=") {
                    plugins_dir = Some(value.to_string());
                    i += 1;
                } else if let Some(value) = arg.strip_prefix("--wait=") {
                    wait_seconds = value
                        .parse::<u64>()
                        .with_context(|| format!("invalid --wait value: {value}"))?;
                    i += 1;
                } else {
                    bail!("unexpected plugin-worker option: {arg}");
                }
            }
        }
    }
    let plugins_dir = plugins_dir
        .filter(|v| !v.trim().is_empty())
        .context("plugin-worker requires --plugins-dir or MONKEYS_PLUGINS_DIR")?;
    Ok(Command::PluginWorker {
        plugins_dir,
        wait_seconds: wait_seconds.min(30),
        once,
    })
}

fn execute_plugin_worker(
    client: &Client,
    plugins_dir: &str,
    wait_seconds: u64,
    once: bool,
) -> anyhow::Result<Value> {
    let loaded = crate::plugins::discover_plugins(std::path::Path::new(plugins_dir))
        .with_context(|| format!("could not load plugins from {plugins_dir}"))?;
    if loaded.is_empty() {
        bail!("no plugins found in {plugins_dir}");
    }
    eprintln!(
        "plugin-worker loaded {} plugin(s) from {plugins_dir}",
        loaded.len()
    );

    let mut processed: u64 = 0;
    loop {
        let profiles = client
            .get("/agent-profiles", true)
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();

        let timeout = Duration::from_secs(
            wait_seconds
                .saturating_add(WAIT_TIMEOUT_BUFFER_SECS)
                .max(DEFAULT_TIMEOUT_SECS),
        );
        let run_resp = client.post_with_timeout(
            "/runs/next",
            Some(json!({ "wait_seconds": if once { 0 } else { wait_seconds } })),
            timeout,
        )?;
        let run = run_resp.get("run").unwrap_or(&run_resp);
        let Some(run_id) = run.get("id").and_then(Value::as_str) else {
            if once {
                break;
            }
            continue;
        };

        let agent_name = run
            .get("agent_name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let project_id = run.get("project_id").and_then(Value::as_str);

        let matched_profile = profiles.iter().find(|p| {
            p.get("id").and_then(Value::as_str) == Some(agent_name)
                || (p.get("plugin_id").and_then(Value::as_str) == Some(agent_name)
                    && p.get("is_default_review")
                        .and_then(Value::as_bool)
                        .unwrap_or(false))
        });
        let target_plugin_id = matched_profile
            .and_then(|p| p.get("plugin_id").and_then(Value::as_str))
            .unwrap_or(agent_name);

        let Some(plugin) = loaded.iter().find(|p| p.manifest.id == target_plugin_id) else {
            let _ = client.post(
                &format!("/runs/{}/finish", encode_segment(run_id)),
                Some(json!({
                    "outcome": "failed",
                    "error": format!("no loaded plugin matches '{target_plugin_id}'"),
                })),
            );
            if once {
                break;
            }
            continue;
        };

        let review = project_id.and_then(|pid| {
            client
                .get(&format!("/projects/{}/reviews", encode_segment(pid)), true)
                .ok()
        });
        let base_spec_version = review
            .as_ref()
            .and_then(|r| r.get("spec_version").and_then(Value::as_i64));

        let mut payload = match &review {
            Some(rev) => json!({
                "run_id": run_id,
                "project_id": rev.get("project_id"),
                "spec_version": rev.get("spec_version"),
                "approval_status": rev.get("approval_status"),
                "summary_note": rev.get("approval_note"),
                "spec": rev.get("spec"),
                "spec_diff": rev.get("spec_diff"),
                "comments": rev.get("comments"),
                "prompt": run.get("prompt"),
            }),
            None => json!({
                "run_id": run_id,
                "project_id": project_id,
                "prompt": run.get("prompt"),
            }),
        };
        if let (Some(map), Some(prof)) = (payload.as_object_mut(), matched_profile) {
            map.insert(
                "profile".to_string(),
                json!({
                    "id": prof.get("id"),
                    "label": prof.get("label"),
                    "agent": prof.get("agent"),
                    "model": prof.get("model"),
                    "permission_mode": prof.get("permission_mode"),
                    "sandbox": prof.get("sandbox"),
                    "effort": prof.get("effort"),
                }),
            );
        }

        let mut context_env: Vec<(&str, &str)> = vec![("MONKEYS_RUN_ID", run_id)];
        if let Some(pid) = project_id {
            context_env.push(("MONKEYS_PROJECT_ID", pid));
        }

        let finish_body = match crate::plugins::invoke_plugin(
            plugin,
            "plan_review",
            &payload,
            &context_env,
        ) {
            Ok(outcome) => {
                let has_updates = outcome.result.updated_spec.is_some()
                    || outcome
                        .result
                        .resolved_comments
                        .as_ref()
                        .is_some_and(|c| !c.is_empty());
                if outcome.result.status == crate::plugins::PluginResultStatus::Done
                    && has_updates
                    && let Some(pid) = project_id
                {
                    let review_req = json!({
                        "status": "draft",
                        "note": outcome.result.note,
                        "spec": outcome.result.updated_spec,
                        "base_spec_version": base_spec_version,
                        "resolve_comments": outcome.result.resolved_comments.unwrap_or_default(),
                    });
                    match client.post(
                        &format!("/projects/{}/reviews", encode_segment(pid)),
                        Some(review_req),
                    ) {
                        Ok(_) => json!({
                            "outcome": "done",
                            "comment": outcome.result.note,
                        }),
                        Err(err) => json!({
                            "outcome": "failed",
                            "error": format!("failed to apply plugin result: {err}"),
                        }),
                    }
                } else {
                    json!({
                        "outcome": "done",
                        "comment": outcome.result.note,
                    })
                }
            }
            Err(err) => json!({
                "outcome": "failed",
                "error": err.to_string(),
            }),
        };

        let _ = client.post(
            &format!("/runs/{}/finish", encode_segment(run_id)),
            Some(finish_body),
        );
        processed += 1;
        if once {
            break;
        }
    }

    Ok(json!({ "processed": processed }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn global_flags_are_accepted_anywhere_and_default_from_env() {
        let parsed = parse_invocation(
            &args(&[
                "--json",
                "plan",
                "status",
                "--url",
                "http://example.test:9000",
                "PRJ-1",
                "--token",
                "tok-123",
            ]),
            Some("http://env.test"),
            Some("env-tok"),
        )
        .unwrap()
        .unwrap();

        assert_eq!(
            parsed.global,
            GlobalOpts {
                url: "http://example.test:9000".to_string(),
                token: Some("tok-123".to_string()),
                json: true,
            }
        );
        assert_eq!(
            parsed.command,
            Command::PlanStatus {
                id: "PRJ-1".to_string(),
            }
        );

        let from_env = parse_invocation(&args(&["me"]), Some("http://env.test"), Some("env-tok"))
            .unwrap()
            .unwrap();
        assert_eq!(from_env.global.url, "http://env.test");
        assert_eq!(from_env.global.token.as_deref(), Some("env-tok"));
        assert!(!from_env.global.json);
    }

    #[test]
    fn global_flags_support_equals_syntax_and_defaults() {
        let parsed = parse_invocation(
            &args(&["--url=http://127.0.0.1:7777", "--token=abc", "health"]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(parsed.global.url, "http://127.0.0.1:7777");
        assert_eq!(parsed.global.token.as_deref(), Some("abc"));
        assert_eq!(parsed.command, Command::Health);

        let default_url = parse_invocation(&args(&["health"]), None, None)
            .unwrap()
            .unwrap();
        assert_eq!(default_url.global.url, DEFAULT_URL);
        assert_eq!(default_url.global.token, None);
    }

    #[test]
    fn server_and_unknown_commands_are_not_claimed_by_client_cli() {
        assert_eq!(
            parse_invocation(&args(&["serve", "--db", "a.sqlite"]), None, None).unwrap(),
            None
        );
        assert_eq!(
            parse_invocation(
                &args(&["agent", "add", "bot", "--db", "a.sqlite"]),
                None,
                None
            )
            .unwrap(),
            None
        );
        assert_eq!(
            parse_invocation(&args(&["unknown"]), None, None).unwrap(),
            None
        );
        assert_eq!(parse_invocation(&args(&[]), None, None).unwrap(), None);
    }

    #[test]
    fn repeated_labels_and_attachments_parse_with_positionals() {
        let created = parse_invocation(
            &args(&[
                "issue",
                "create",
                "Ship CLI",
                "--body",
                "Add client commands",
                "--project",
                "PRJ-1",
                "--milestone",
                "MS-1",
                "--priority",
                "2",
                "--label",
                "cli",
                "--label=agent",
                "--json",
            ]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert!(created.global.json);
        assert_eq!(
            created.command,
            Command::IssueCreate {
                title: "Ship CLI".to_string(),
                body: Some("Add client commands".to_string()),
                project: Some("PRJ-1".to_string()),
                milestone: Some("MS-1".to_string()),
                priority: Some(2),
                labels: vec!["cli".to_string(), "agent".to_string()],
            }
        );

        let completed = parse_invocation(
            &args(&[
                "issue",
                "complete",
                "ISS-9",
                "--check-all",
                "--verification",
                "all green",
                "--attach",
                "https://example.test/pr/1",
                "--attach",
                "https://example.test/ci/2",
                "--state",
                "in_review",
                "--force",
            ]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            completed.command,
            Command::IssueComplete {
                id: "ISS-9".to_string(),
                check_all: true,
                verification: Some("all green".to_string()),
                attachments: vec![
                    "https://example.test/pr/1".to_string(),
                    "https://example.test/ci/2".to_string(),
                ],
                state: Some("in_review".to_string()),
                force: true,
            }
        );
    }

    #[test]
    fn issue_comment_check_attach_and_link_parse_correctly() {
        let comment = parse_invocation(
            &args(&["issue", "comment", "ISS-1", "Looks", "good", "to", "me"]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            comment.command,
            Command::IssueComment {
                id: "ISS-1".to_string(),
                body: "Looks good to me".to_string(),
            }
        );

        let check = parse_invocation(
            &args(&["issue", "check", "ISS-1", "Write tests", "--undone"]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            check.command,
            Command::IssueCheck {
                id: "ISS-1".to_string(),
                item: "Write tests".to_string(),
                done: false,
            }
        );

        let attach = parse_invocation(
            &args(&[
                "issue",
                "attach",
                "ISS-1",
                "https://example.test/log",
                "--label",
                "CI Log",
            ]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            attach.command,
            Command::IssueAttach {
                id: "ISS-1".to_string(),
                url: "https://example.test/log".to_string(),
                label: Some("CI Log".to_string()),
            }
        );

        let link = parse_invocation(
            &args(&["issue", "link", "ISS-1", "blocks", "ISS-2"]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            link.command,
            Command::IssueLink {
                id: "ISS-1".to_string(),
                kind: "blocks".to_string(),
                other: "ISS-2".to_string(),
            }
        );

        let unlink = parse_invocation(
            &args(&["issue", "unlink", "ISS-1", "blocks", "ISS-2"]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            unlink.command,
            Command::IssueUnlink {
                id: "ISS-1".to_string(),
                kind: "blocks".to_string(),
                other: "ISS-2".to_string(),
            }
        );
    }

    #[test]
    fn run_and_workflow_subcommands_parse_all_options() {
        let finish = parse_invocation(
            &args(&[
                "run",
                "finish",
                "RUN-7",
                "--outcome",
                "done",
                "--comment",
                "Shipped",
                "--model",
                "claude-sonnet-4",
                "--input-tokens",
                "1200",
                "--output-tokens",
                "300",
                "--cache-read-tokens",
                "400",
                "--cost-usd",
                "0.0125",
            ]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            finish.command,
            Command::RunFinish {
                id: "RUN-7".to_string(),
                outcome: "done".to_string(),
                comment: Some("Shipped".to_string()),
                error: None,
                model: Some("claude-sonnet-4".to_string()),
                input_tokens: Some(1200),
                output_tokens: Some(300),
                cache_read_tokens: Some(400),
                cost_usd: Some(0.0125),
            }
        );

        let next = parse_invocation(
            &args(&["run", "next", "--lease", "600", "--wait", "20"]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            next.command,
            Command::RunNext {
                lease_seconds: Some(600),
                wait_seconds: Some(20),
            }
        );

        let wf_runs = parse_invocation(
            &args(&["workflow", "runs", "--workflow", "WF-1", "--issue", "ISS-2"]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            wf_runs.command,
            Command::WorkflowRuns {
                workflow_id: Some("WF-1".to_string()),
                issue_id: Some("ISS-2".to_string()),
            }
        );

        let wf_signal = parse_invocation(
            &args(&[
                "workflow",
                "signal",
                "WFR-9",
                "--outcome",
                "changes_requested",
                "--comment",
                "fix tests",
            ]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            wf_signal.command,
            Command::WorkflowSignal {
                id: "WFR-9".to_string(),
                outcome: "changes_requested".to_string(),
                comment: Some("fix tests".to_string()),
            }
        );
    }

    #[test]
    fn help_flags_parse_to_help_command() {
        for flag in ["help", "--help", "-h"] {
            let parsed = parse_invocation(&args(&[flag]), None, None)
                .unwrap()
                .unwrap();
            assert_eq!(parsed.command, Command::Help);
        }
    }

    #[test]
    fn query_encoding_escapes_reserved_characters() {
        assert_eq!(
            format_query(&[("agent", "build bot"), ("status", "running")]),
            "?agent=build%20bot&status=running"
        );
        assert_eq!(format_query(&[]), "");
    }

    #[test]
    fn webhook_subcommands_parse_list_create_and_delete() {
        let list = parse_invocation(&args(&["webhook", "list"]), None, None)
            .unwrap()
            .unwrap();
        assert_eq!(list.command, Command::WebhookList);

        let create = parse_invocation(
            &args(&[
                "webhook",
                "create",
                "GH Auto-Fix",
                "--source",
                "github",
                "--workflow",
                "WFL-1234",
                "--project",
                "PRJ-5678",
                "--label",
                "auto-fix",
                "--prompt",
                "Fix {{issue.title}}",
            ]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            create.command,
            Command::WebhookCreate {
                name: "GH Auto-Fix".to_string(),
                source: Some("github".to_string()),
                workflow_id: Some("WFL-1234".to_string()),
                agent_name: None,
                project_id: Some("PRJ-5678".to_string()),
                label_filter: Some("auto-fix".to_string()),
                prompt_template: Some("Fix {{issue.title}}".to_string()),
            }
        );

        let delete = parse_invocation(&args(&["webhook", "delete", "WHK-9999"]), None, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            delete.command,
            Command::WebhookDelete {
                id: "WHK-9999".to_string(),
            }
        );

        assert!(
            parse_invocation(
                &args(&["webhook", "create", "Bad", "--source", "gitlab"]),
                None,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn archive_subcommands_parse_for_plans_and_issues() {
        let p_arch = parse_invocation(&args(&["plan", "archive", "PRJ-1"]), None, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            p_arch.command,
            Command::PlanArchive {
                id: "PRJ-1".to_string(),
                archived: true,
            }
        );

        let p_unarch = parse_invocation(
            &args(&["plan", "archive", "PRJ-1", "--unarchive"]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            p_unarch.command,
            Command::PlanArchive {
                id: "PRJ-1".to_string(),
                archived: false,
            }
        );

        let i_arch = parse_invocation(&args(&["issue", "archive", "WORK-1"]), None, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            i_arch.command,
            Command::IssueArchive {
                id: "WORK-1".to_string(),
                archived: true,
            }
        );

        let i_unarch = parse_invocation(
            &args(&["issue", "archive", "WORK-1", "--unarchive"]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            i_unarch.command,
            Command::IssueArchive {
                id: "WORK-1".to_string(),
                archived: false,
            }
        );

        let done_all = parse_invocation(&args(&["issue", "archive-done"]), None, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            done_all.command,
            Command::IssueArchiveDone { project: None }
        );

        let done_proj = parse_invocation(
            &args(&["issue", "archive-done", "--project", "PRJ-9"]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            done_proj.command,
            Command::IssueArchiveDone {
                project: Some("PRJ-9".to_string()),
            }
        );
    }

    #[test]
    fn plan_wait_parses_options() {
        let parsed = parse_invocation(
            &args(&[
                "plan",
                "wait",
                "PRJ-1",
                "--after-version",
                "2",
                "--timeout",
                "30",
            ]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            parsed.command,
            Command::PlanWait {
                id: "PRJ-1".to_string(),
                after_version: Some(2),
                timeout_secs: 30,
            }
        );
    }

    #[test]
    fn plugin_worker_parses_options() {
        let parsed = parse_invocation(
            &args(&[
                "plugin-worker",
                "--plugins-dir",
                "./plugins",
                "--wait",
                "15",
                "--once",
            ]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            parsed.command,
            Command::PluginWorker {
                plugins_dir: "./plugins".to_string(),
                wait_seconds: 15,
                once: true,
            }
        );
    }

    #[test]
    fn plan_update_build_profile_and_agent_type_subcommands_parse() {
        let update = parse_invocation(
            &args(&[
                "plan",
                "update",
                "PRJ-1",
                "--repo",
                "phin-tech/infinite-monkeys",
                "--branch",
                "develop",
                "--review-agent",
                "rev-prof",
                "--build-agent",
                "bld-prof",
                "--name",
                "Renamed",
                "--summary",
                "Updated summary",
            ]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            update.command,
            Command::PlanUpdate {
                id: "PRJ-1".to_string(),
                repo: Some("phin-tech/infinite-monkeys".to_string()),
                default_branch: Some("develop".to_string()),
                review_agent: Some("rev-prof".to_string()),
                build_agent: Some("bld-prof".to_string()),
                name: Some("Renamed".to_string()),
                summary: Some("Updated summary".to_string()),
            }
        );

        let build = parse_invocation(
            &args(&[
                "plan",
                "build",
                "PRJ-1",
                "--agent",
                "bld-prof",
                "--issue",
                "WORK-9",
                "--prompt",
                "Implement slice",
            ]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            build.command,
            Command::PlanBuild {
                id: "PRJ-1".to_string(),
                agent_name: Some("bld-prof".to_string()),
                issue_id: Some("WORK-9".to_string()),
                prompt: Some("Implement slice".to_string()),
            }
        );

        let profiles = parse_invocation(&args(&["profile", "list"]), None, None)
            .unwrap()
            .unwrap();
        assert_eq!(profiles.command, Command::ProfileList);

        let agent_types = parse_invocation(&args(&["agent-type", "list"]), None, None)
            .unwrap()
            .unwrap();
        assert_eq!(agent_types.command, Command::AgentTypeList);

        let shown = format_human(
            &Command::PlanShow {
                id: "PRJ-1".to_string(),
            },
            &json!({
                "project": {
                    "id": "PRJ-1",
                    "name": "Demo",
                    "approval_status": "approved",
                    "status": "started",
                    "summary": "A demo plan",
                    "repo": "phin-tech/infinite-monkeys",
                    "default_branch": "main",
                    "review_agent": "rev-prof",
                    "build_agent": "bld-prof",
                },
                "issues": [],
            }),
        );
        assert!(shown.contains("repo: phin-tech/infinite-monkeys\n"));
        assert!(shown.contains("default_branch: main\n"));
        assert!(shown.contains("review_agent: rev-prof\n"));
        assert!(shown.contains("build_agent: bld-prof\n"));
    }
}
