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
  plan create --file <path|->
  plan update <id> [--repo <r>] [--branch <b>] [--review-agent <p>]
              [--build-agent <p>] [--workflow <id>] [--merge-method squash|merge|rebase]
              [--name <n>] [--summary <s>]
  plan approve <id> [--status approved|changes_requested] [--note <text>]
  plan build <id> [--workflow <id>] [--agent <p>]
  plan comment <id> <body...>
  plan export <id>
  plan archive <id> [--unarchive]
  profile list
  agent-type list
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
  workflow start <workflow-id> <project-id>
  workflow runs [--project <id>] [--workflow <id>] [--status <s>]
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
    PlanCreate {
        file: String,
    },
    PlanUpdate {
        id: String,
        repo: Option<String>,
        default_branch: Option<String>,
        branch: Option<String>,
        workflow_id: Option<String>,
        merge_method: Option<String>,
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
        workflow_id: Option<String>,
        agent_name: Option<String>,
    },
    PlanComment {
        id: String,
        body: String,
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
        project_id: String,
    },
    WorkflowRuns {
        project_id: Option<String>,
        workflow_id: Option<String>,
        status: Option<String>,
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

fn is_loopback_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    let rest = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
        .unwrap_or(&lower);
    let host = rest.split('/').next().unwrap_or("");
    host == "localhost"
        || host.starts_with("localhost:")
        || host == "127.0.0.1"
        || host.starts_with("127.0.0.1:")
        || host == "[::1]"
        || host.starts_with("[::1]:")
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
            match self.token.as_deref().filter(|t| !t.is_empty()) {
                Some(t) => Some(t),
                None if is_loopback_url(&self.base_url) => None,
                None => anyhow::bail!("missing token: pass --token <token> or set MONKEYS_TOKEN"),
            }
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
    if matches!(
        args[0].as_str(),
        "serve" | "agent" | "acp-bridge" | "mcp-proxy"
    ) {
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
            "usage: monkeys plan <list|show|create|update|approve|build|comment|export|archive|wait> ..."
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
        "create" => {
            let mut file = None;
            let mut i = 0;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--file" || arg.starts_with("--file=") {
                    file = Some(take_value(tail, &mut i, "--file")?);
                } else {
                    bail!("unknown option '{arg}' for `plan create`");
                }
            }
            let Some(file) = file else {
                bail!("`plan create` requires --file <path|->");
            };
            Ok(Command::PlanCreate { file })
        }
        "update" => {
            let Some(id) = tail.first() else {
                bail!(
                    "usage: monkeys plan update <id> [--repo <r>] [--default-branch <b>] [--branch <b>] [--workflow <id>] [--merge-method <m>] [--review-agent <p>] [--build-agent <p>] [--name <n>] [--summary <s>]"
                );
            };
            let mut repo = None;
            let mut default_branch = None;
            let mut branch = None;
            let mut workflow_id = None;
            let mut merge_method = None;
            let mut review_agent = None;
            let mut build_agent = None;
            let mut name = None;
            let mut summary = None;
            let mut i = 1;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--repo" || arg.starts_with("--repo=") {
                    repo = Some(take_value(tail, &mut i, "--repo")?);
                } else if arg == "--default-branch" || arg.starts_with("--default-branch=") {
                    default_branch = Some(take_value(tail, &mut i, "--default-branch")?);
                } else if arg == "--branch" || arg.starts_with("--branch=") {
                    branch = Some(take_value(tail, &mut i, "--branch")?);
                } else if arg == "--workflow" || arg.starts_with("--workflow=") {
                    workflow_id = Some(take_value(tail, &mut i, "--workflow")?);
                } else if arg == "--merge-method" || arg.starts_with("--merge-method=") {
                    merge_method = Some(take_value(tail, &mut i, "--merge-method")?);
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
                branch,
                workflow_id,
                merge_method,
                review_agent,
                build_agent,
                name,
                summary,
            })
        }
        "approve" => {
            let Some(id) = tail.first() else {
                bail!(
                    "usage: monkeys plan approve <id> [--status approved|changes_requested] [--note <text>]"
                );
            };
            let mut status = "approved".to_string();
            let mut note = None;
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
            Ok(Command::PlanApprove {
                id: id.clone(),
                status,
                note,
            })
        }
        "build" => {
            let Some(id) = tail.first() else {
                bail!("usage: monkeys plan build <id> [--workflow <id>] [--agent <p>]");
            };
            let mut workflow_id = None;
            let mut agent_name = None;
            let mut i = 1;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--workflow" || arg.starts_with("--workflow=") {
                    workflow_id = Some(take_value(tail, &mut i, "--workflow")?);
                } else if arg == "--agent" || arg.starts_with("--agent=") {
                    agent_name = Some(take_value(tail, &mut i, "--agent")?);
                } else {
                    bail!("unknown option '{arg}' for `plan build`");
                }
            }
            Ok(Command::PlanBuild {
                id: id.clone(),
                workflow_id,
                agent_name,
            })
        }
        "comment" => {
            if tail.len() < 2 {
                bail!("usage: monkeys plan comment <id> <body...>");
            }
            Ok(Command::PlanComment {
                id: tail[0].clone(),
                body: tail[1..].join(" "),
            })
        }
        "export" => {
            let [id] = tail else {
                bail!("usage: monkeys plan export <id>");
            };
            Ok(Command::PlanExport { id: id.clone() })
        }
        "archive" => {
            let Some(id) = tail.first() else {
                bail!("usage: monkeys plan archive <id> [--unarchive]");
            };
            let archived = match tail.get(1).map(String::as_str) {
                None => true,
                Some("--unarchive") if tail.len() == 2 => false,
                _ => bail!("usage: monkeys plan archive <id> [--unarchive]"),
            };
            Ok(Command::PlanArchive {
                id: id.clone(),
                archived,
            })
        }
        "wait" => {
            let Some(id) = tail.first() else {
                bail!("usage: monkeys plan wait <id> [--after-version <n>] [--timeout <secs>]");
            };
            let mut after_version = None;
            let mut timeout_secs = 600u64;
            let mut i = 1;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--after-version" || arg.starts_with("--after-version=") {
                    after_version = Some(parse_i64_value(
                        &take_value(tail, &mut i, "--after-version")?,
                        "--after-version",
                    )?);
                } else if arg == "--timeout" || arg.starts_with("--timeout=") {
                    timeout_secs =
                        parse_u64_value(&take_value(tail, &mut i, "--timeout")?, "--timeout")?;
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
        _ => bail!("unknown `plan` subcommand '{sub}'"),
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
        bail!("usage: monkeys workflow <list|start|runs|resume|signal> ...");
    };
    let tail = &args[1..];
    match sub {
        "list" => {
            ensure_no_extra(tail, "workflow list")?;
            Ok(Command::WorkflowList)
        }
        "start" => {
            let [workflow_id, project_id] = tail else {
                bail!("usage: monkeys workflow start <workflow-id> <project-id>");
            };
            Ok(Command::WorkflowStart {
                workflow_id: workflow_id.clone(),
                project_id: project_id.clone(),
            })
        }
        "runs" => {
            let mut project_id = None;
            let mut workflow_id = None;
            let mut status = None;
            let mut i = 0;
            while i < tail.len() {
                let arg = tail[i].as_str();
                if arg == "--project" || arg.starts_with("--project=") {
                    project_id = Some(take_value(tail, &mut i, "--project")?);
                } else if arg == "--workflow" || arg.starts_with("--workflow=") {
                    workflow_id = Some(take_value(tail, &mut i, "--workflow")?);
                } else if arg == "--status" || arg.starts_with("--status=") {
                    status = Some(take_value(tail, &mut i, "--status")?);
                } else {
                    bail!("unknown option '{arg}' for `workflow runs`");
                }
            }
            Ok(Command::WorkflowRuns {
                project_id,
                workflow_id,
                status,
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
        Command::Help => Ok(Value::Null),
        Command::Me => client.get("/me", true),
        Command::Health => client.get("/healthz", false),
        Command::PlanList => client.get("/projects", true),
        Command::PlanShow { id } => client.get(&format!("/projects/{}", encode_segment(id)), true),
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
            let body: Value =
                serde_json::from_str(&raw).context("plan input must be valid JSON")?;
            client.post("/projects", Some(body))
        }
        Command::PlanUpdate {
            id,
            repo,
            default_branch,
            branch,
            workflow_id,
            merge_method,
            review_agent,
            build_agent,
            name,
            summary,
        } => {
            let mut body = Map::new();
            if let Some(v) = repo {
                body.insert("repo".to_string(), json!(v));
            }
            if let Some(v) = default_branch {
                body.insert("default_branch".to_string(), json!(v));
            }
            if let Some(v) = branch {
                body.insert("branch".to_string(), json!(v));
            }
            if let Some(v) = workflow_id {
                body.insert("workflow_id".to_string(), json!(v));
            }
            if let Some(v) = merge_method {
                body.insert("merge_method".to_string(), json!(v));
            }
            if let Some(v) = review_agent {
                body.insert("review_agent".to_string(), json!(v));
            }
            if let Some(v) = build_agent {
                body.insert("build_agent".to_string(), json!(v));
            }
            if let Some(v) = name {
                body.insert("name".to_string(), json!(v));
            }
            if let Some(v) = summary {
                body.insert("summary".to_string(), json!(v));
            }
            client.patch(
                &format!("/projects/{}", encode_segment(id)),
                Value::Object(body),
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
        Command::PlanBuild {
            id,
            workflow_id,
            agent_name,
        } => {
            let mut body = Map::new();
            if let Some(v) = workflow_id {
                body.insert("workflow_id".to_string(), json!(v));
            }
            if let Some(v) = agent_name {
                body.insert("agent_name".to_string(), json!(v));
            }
            client.post(
                &format!("/projects/{}/build", encode_segment(id)),
                Some(Value::Object(body)),
            )
        }
        Command::PlanComment { id, body } => client.post(
            &format!("/projects/{}/comments", encode_segment(id)),
            Some(json!({ "body": body })),
        ),
        Command::PlanExport { id } => {
            client.get(&format!("/projects/{}/export", encode_segment(id)), true)
        }
        Command::PlanArchive { id, archived } => {
            let action = if *archived { "archive" } else { "unarchive" };
            client.post(&format!("/projects/{}/{action}", encode_segment(id)), None)
        }
        Command::PlanWait {
            id,
            after_version,
            timeout_secs,
        } => {
            let start = std::time::Instant::now();
            loop {
                let path = match after_version {
                    Some(v) => {
                        format!("/projects/{}/reviews?after_version={v}", encode_segment(id))
                    }
                    None => format!("/projects/{}/reviews", encode_segment(id)),
                };
                let review = client.get(&path, true)?;
                let current_v = review
                    .get("spec_version")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if after_version.is_none_or(|v| current_v > v) {
                    return Ok(review);
                }
                if start.elapsed() >= Duration::from_secs(*timeout_secs) {
                    return Ok(json!({ "timed_out": true, "spec_version": current_v }));
                }
                std::thread::sleep(Duration::from_secs(2));
            }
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
            let default_cwd = std::env::current_dir()?;
            let ws_dir = workspace_dir
                .as_ref()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| default_cwd.join(".monkeys-work"));
            let lg_dir = log_dir
                .as_ref()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| ws_dir.join("logs"));
            crate::worker::run(&crate::worker::WorkerConfig {
                server_url: client.base_url.clone(),
                token: client.token.clone(),
                name: name.clone(),
                max_workers: *max_workers,
                poll_seconds: *poll_seconds,
                lease_seconds: *lease_seconds,
                workspace_dir: ws_dir,
                log_dir: lg_dir,
                repo_map,
                default_cwd,
                dry_run: *dry_run,
                once: *once,
            })?;
            Ok(json!({ "ok": true }))
        }
        Command::RunList {
            agent,
            status,
            limit,
        } => {
            let mut params = Vec::new();
            let limit_s = limit.map(|n| n.to_string());
            if let Some(a) = agent.as_deref() {
                params.push(("agent", a));
            }
            if let Some(st) = status.as_deref() {
                params.push(("status", st));
            }
            if let Some(l) = limit_s.as_deref() {
                params.push(("limit", l));
            }
            client.get(&format!("/runs{}", format_query(&params)), true)
        }
        Command::RunNext {
            lease_seconds,
            wait_seconds,
        } => {
            let mut body = Map::new();
            if let Some(l) = lease_seconds {
                body.insert("lease_seconds".to_string(), json!(l));
            }
            if let Some(w) = wait_seconds {
                body.insert("wait_seconds".to_string(), json!(w));
            }
            let timeout = Duration::from_secs(
                wait_seconds
                    .unwrap_or(0)
                    .saturating_add(WAIT_TIMEOUT_BUFFER_SECS)
                    .max(DEFAULT_TIMEOUT_SECS),
            );
            client.post_with_timeout("/runs/next", Some(Value::Object(body)), timeout)
        }
        Command::RunRenew { id, lease_seconds } => client.post(
            &format!("/runs/{}/renew", encode_segment(id)),
            lease_body(*lease_seconds),
        ),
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
            let mut usage = Map::new();
            if let Some(m) = model {
                usage.insert("model".to_string(), json!(m));
            }
            if let Some(v) = input_tokens {
                usage.insert("input_tokens".to_string(), json!(v));
            }
            if let Some(v) = output_tokens {
                usage.insert("output_tokens".to_string(), json!(v));
            }
            if let Some(v) = cache_read_tokens {
                usage.insert("cache_read_tokens".to_string(), json!(v));
            }
            if let Some(v) = cost_usd {
                usage.insert("cost_usd".to_string(), json!(v));
            }
            let mut body = Map::new();
            body.insert("outcome".to_string(), json!(outcome));
            if let Some(c) = comment {
                body.insert("comment".to_string(), json!(c));
            }
            if let Some(e) = error {
                body.insert("error".to_string(), json!(e));
            }
            if !usage.is_empty() {
                body.insert("usage".to_string(), Value::Object(usage));
            }
            client.post(
                &format!("/runs/{}/finish", encode_segment(id)),
                Some(Value::Object(body)),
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
            let mut body = Map::new();
            body.insert("name".to_string(), json!(name));
            if let Some(v) = source {
                body.insert("source".to_string(), json!(v));
            }
            if let Some(v) = workflow_id {
                body.insert("workflow_id".to_string(), json!(v));
            }
            if let Some(v) = agent_name {
                body.insert("agent_name".to_string(), json!(v));
            }
            if let Some(v) = project_id {
                body.insert("project_id".to_string(), json!(v));
            }
            if let Some(v) = label_filter {
                body.insert("label_filter".to_string(), json!(v));
            }
            if let Some(v) = prompt_template {
                body.insert("prompt_template".to_string(), json!(v));
            }
            client.post("/webhooks", Some(Value::Object(body)))
        }
        Command::WebhookDelete { id } => {
            client.delete(&format!("/webhooks/{}", encode_segment(id)))
        }
        Command::WorkflowList => client.get("/workflows", true),
        Command::WorkflowStart {
            workflow_id,
            project_id,
        } => client.post(
            &format!("/workflows/{}/start", encode_segment(workflow_id)),
            Some(json!({ "project_id": project_id })),
        ),
        Command::WorkflowRuns {
            project_id,
            workflow_id,
            status,
        } => {
            let mut params = Vec::new();
            if let Some(p) = project_id.as_deref() {
                params.push(("project_id", p));
            }
            if let Some(w) = workflow_id.as_deref() {
                params.push(("workflow_id", w));
            }
            if let Some(s) = status.as_deref() {
                params.push(("status", s));
            }
            client.get(&format!("/workflow-runs{}", format_query(&params)), true)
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
            let mut body = Map::new();
            body.insert("outcome".to_string(), json!(outcome));
            if let Some(c) = comment {
                body.insert("comment".to_string(), json!(c));
            }
            client.post(
                &format!("/workflow-runs/{}/signal", encode_segment(id)),
                Some(Value::Object(body)),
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

fn format_human(_command: &Command, value: &Value) -> String {
    if value.is_null() {
        return String::new();
    }
    if let Some(md) = value.get("markdown").and_then(Value::as_str) {
        return format!("{md}\n");
    }
    match serde_json::to_string_pretty(value) {
        Ok(text) => format!("{text}\n"),
        Err(_) => format!("{value}\n"),
    }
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
                repos.push(
                    args.get(i)
                        .context("--repo requires owner/repo=/path")?
                        .clone(),
                );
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
    fn global_flags_and_plan_workflow_commands_parse_cleanly() {
        let parsed = parse_invocation(
            &args(&[
                "--json",
                "plan",
                "build",
                "--url",
                "http://example.test:9000",
                "PRJ-1",
                "--workflow",
                "WFL-2",
            ]),
            None,
            Some("tok"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(parsed.global.url, "http://example.test:9000");
        assert_eq!(parsed.global.token.as_deref(), Some("tok"));
        assert!(parsed.global.json);
        assert_eq!(
            parsed.command,
            Command::PlanBuild {
                id: "PRJ-1".to_string(),
                workflow_id: Some("WFL-2".to_string()),
                agent_name: None,
            }
        );

        let wf = parse_invocation(&args(&["workflow", "start", "WFL-1", "PRJ-9"]), None, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            wf.command,
            Command::WorkflowStart {
                workflow_id: "WFL-1".to_string(),
                project_id: "PRJ-9".to_string(),
            }
        );
    }

    #[test]
    fn removed_issue_command_is_not_recognized() {
        let res = parse_invocation(&args(&["issue", "list"]), None, None).unwrap();
        assert!(res.is_none());
    }

    #[test]
    fn is_loopback_url_allows_local_hosts_and_rejects_remote() {
        assert!(is_loopback_url("http://127.0.0.1:61577"));
        assert!(is_loopback_url("http://localhost:8088"));
        assert!(is_loopback_url("http://[::1]:8088"));
        assert!(!is_loopback_url("https://monkeys.phin.tech"));
        assert!(!is_loopback_url("http://192.168.1.10:8088"));
    }
}
