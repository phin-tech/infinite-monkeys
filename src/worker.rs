//! Built-in external pull-based worker (`monkeys worker`).
//!
//! Strictly follows the server-authoritative worker contract:
//! - Never coupled to `monkeys serve` — communicates exclusively over HTTP.
//! - Reads `GET /agent-types` and `GET /agent-profiles` (zero hardcoded CLI flags).
//! - Fails loudly pointing to **Settings** when a profile or agent type is missing.
//! - Auto-clones GitHub repos into isolated per-run git worktrees (`task/<issue>-<run>`).
//! - Caps concurrent subprocesses at `max_workers`, posts check-ins, and reports outcomes.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub server_url: String,
    pub token: Option<String>,
    pub name: String,
    pub max_workers: usize,
    pub poll_seconds: u64,
    pub lease_seconds: i64,
    pub workspace_dir: PathBuf,
    pub log_dir: PathBuf,
    pub repo_map: HashMap<String, PathBuf>,
    pub default_cwd: PathBuf,
    pub dry_run: bool,
    pub once: bool,
}

struct ActiveJob {
    run_id: String,
    issue_id: Option<String>,
    step_key: Option<String>,
    cwd: PathBuf,
    default_branch: String,
    child: Child,
    started_at: Instant,
    log_path: PathBuf,
    pending_logs: Arc<Mutex<Vec<String>>>,
    _mcp_socket: Option<crate::mcp_proxy::RunMcpSocket>,
}

impl Drop for ActiveJob {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Match a run's `agent_name` to a server `agent_profile` by `label`, `id`, then `agent`.
pub fn resolve_profile<'a>(agent_name: &str, profiles: &'a [Value]) -> Result<&'a Value> {
    let needle = agent_name.trim().to_ascii_lowercase();
    for p in profiles {
        if str_field(p, "label").trim().to_ascii_lowercase() == needle
            || str_field(p, "id").trim().to_ascii_lowercase() == needle
        {
            return Ok(p);
        }
    }
    for p in profiles {
        if str_field(p, "agent").trim().to_ascii_lowercase() == needle {
            return Ok(p);
        }
    }
    bail!("No agent profile matches '{agent_name}'. Configure it in Settings before running.")
}

/// Match a profile's `agent` field to an authoritative `agent_type` record.
pub fn resolve_agent_type<'a>(profile: &Value, agent_types: &'a [Value]) -> Result<&'a Value> {
    let agent_id = str_field(profile, "agent").trim();
    for entry in agent_types {
        if str_field(entry, "id") == agent_id {
            return Ok(entry);
        }
    }
    let label = opt_str_field(profile, "label")
        .or_else(|| opt_str_field(profile, "id"))
        .unwrap_or("unknown");
    bail!(
        "Unknown agent type '{agent_id}' referenced by profile '{label}'. Configure it in Settings."
    )
}

/// Build subprocess argv strictly from server-supplied `agent_type` + `profile`.
pub fn build_command(agent_type: &Value, profile: &Value, prompt: &str) -> Result<Vec<String>> {
    let binary = opt_str_field(agent_type, "bin").filter(|s| !s.is_empty());
    let Some(binary) = binary else {
        let id = str_field(agent_type, "id");
        bail!("Agent type '{id}' is missing 'bin'. Fix it in Settings.");
    };

    let mut argv = vec![binary.to_string()];
    argv.extend(str_vec_field(agent_type, "subcommand"));

    match str_field(profile, "permission_mode")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "yolo" => argv.extend(str_vec_field(agent_type, "yolo_args")),
        "auto_edit" | "auto-edit" | "write" => {
            argv.extend(str_vec_field(agent_type, "auto_edit_args"))
        }
        "ask" => argv.extend(str_vec_field(agent_type, "ask_args")),
        _ => {}
    }

    if matches!(
        str_field(profile, "sandbox")
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "off" | "disabled" | "none"
    ) {
        argv.extend(str_vec_field(agent_type, "sandbox_off_args"));
    }

    argv.extend(str_vec_field(agent_type, "mcp_approve_args"));

    if let (Some(model), Some(flag)) = (
        opt_str_field(profile, "model").filter(|s| !s.is_empty()),
        opt_str_field(agent_type, "model_flag").filter(|s| !s.is_empty()),
    ) {
        argv.push(flag.to_string());
        argv.push(model.to_string());
    }

    if let (Some(effort), Some(flag)) = (
        opt_str_field(profile, "effort").filter(|s| !s.is_empty()),
        opt_str_field(agent_type, "effort_flag").filter(|s| !s.is_empty()),
    ) {
        argv.push(flag.to_string());
        argv.push(effort.to_string());
    }

    argv.extend(str_vec_field(agent_type, "extra_args"));

    let prompt_flag = opt_str_field(agent_type, "print_prompt_flag")
        .filter(|s| !s.is_empty())
        .or_else(|| opt_str_field(agent_type, "prompt_flag").filter(|s| !s.is_empty()));
    if let Some(flag) = prompt_flag {
        argv.push(flag.to_string());
    }
    argv.push(prompt.to_string());
    Ok(argv)
}

/// Normalize `'owner/repo'` or GitHub URL into `'owner/repo'`.
pub fn normalize_repo_slug(repo: &str) -> String {
    let mut text = repo.trim().trim_end_matches('/');
    if let Some(stripped) = text.strip_suffix(".git") {
        text = stripped;
    }
    for prefix in [
        "https://github.com/",
        "http://github.com/",
        "git@github.com:",
    ] {
        if let Some(rest) = text.strip_prefix(prefix) {
            return rest.to_string();
        }
    }
    text.to_string()
}

/// Parse repeatable `owner/repo=/local/path` overrides.
pub fn parse_repo_mappings(entries: &[String]) -> Result<HashMap<String, PathBuf>> {
    let mut map = HashMap::new();
    for raw in entries {
        let Some((repo, path)) = raw.split_once('=') else {
            bail!("Invalid --repo mapping '{raw}' (expected owner/repo=/path)");
        };
        map.insert(normalize_repo_slug(repo), PathBuf::from(path.trim()));
    }
    Ok(map)
}

/// Append concise progress check-in instructions when a run is linked to an issue.
pub fn with_checkin_instructions(
    prompt: &str,
    server_url: &str,
    issue_id: Option<&str>,
    run_id: &str,
) -> String {
    let base = server_url.trim_end_matches('/');
    let mcp_url = format!("{base}/mcp");
    let flag_section = format!(
        "## Completion & Error Reporting ({run_id})\n\
         MCP server: `{mcp_url}` (`infinite-monkeys`). When `MONKEYS_MCP_SOCKET` is set, use the \
         `infinite-monkeys` MCP tools (stdio proxy) rather than raw `curl`.\n\
         - When finished, call `finish_run` with `run_id: \"{run_id}\"`, the step's required `outcome` \
         (`\"done\"`, `\"approved\"`, `\"changes_requested\"`, or `\"failed\"`), and a concise `comment` \
         with branch/commit SHA and verification results.\n\
         - If you hit a blocker, missing tool/CLI, failed MCP server, permission denial, or warning that \
         needs human attention, call `flag_error` with `run_id: \"{run_id}\"`, `message`, `severity` \
         (`\"warning\"` or `\"error\"`), `issue`/`project` when applicable, and `fail_run: true` to fail cleanly."
    );
    let Some(issue_id) = issue_id.filter(|s| !s.is_empty()) else {
        return format!("{prompt}\n\n{flag_section}");
    };
    let url = format!("{base}/issues/{issue_id}/comments");
    format!(
        "{prompt}\n\n\
         ## Progress Check-ins ({run_id})\n\
         Post brief progress updates (after plan, major edits, and tests) to this task page:\n\
         ```bash\n\
         curl -s -X POST {url} -H 'Content-Type: application/json' \
         -d '{{\"body\": \"[progress] <one-line update>\"}}'\n\
         ```\n\n\
         {flag_section}"
    )
}

/// Return oldest queued run matching a configured server profile.
pub fn pick_claimable_run<'a>(
    queued_runs: &'a [Value],
    profiles: &[Value],
    warned_unknown: &mut HashSet<String>,
) -> Option<&'a Value> {
    for run in queued_runs.iter().rev() {
        let run_id = str_field(run, "id");
        let agent_name = str_field(run, "agent_name");
        match resolve_profile(agent_name, profiles) {
            Ok(_) => return Some(run),
            Err(err) => {
                if warned_unknown.insert(run_id.to_string()) {
                    eprintln!("[worker] skipping {run_id}: {err}");
                }
            }
        }
    }
    None
}

fn resolve_local_repo_path(repo: &str) -> Option<PathBuf> {
    let trimmed = repo.trim();
    let candidate = if let Some(stripped) = trimmed.strip_prefix("file://") {
        PathBuf::from(stripped)
    } else if let Some(stripped) = trimmed.strip_prefix("~/") {
        let home = std::env::var("HOME").ok()?;
        PathBuf::from(home).join(stripped)
    } else {
        PathBuf::from(trimmed)
    };
    if candidate.is_dir() {
        Some(candidate)
    } else {
        None
    }
}

fn ensure_workspace(
    repo: Option<&str>,
    default_branch: &str,
    run_id: &str,
    issue_id: Option<&str>,
    repo_map: &HashMap<String, PathBuf>,
    workspace_dir: &Path,
    default_cwd: &Path,
) -> Result<PathBuf> {
    let Some(repo) = repo.filter(|s| !s.trim().is_empty()) else {
        return Ok(default_cwd.to_path_buf());
    };
    if let Some(local_path) = resolve_local_repo_path(repo) {
        if !local_path.join(".git").exists() {
            return Ok(local_path);
        }
        let branch = match issue_id {
            Some(iss) => format!("task/{iss}-{run_id}"),
            None => format!("run/{run_id}"),
        };
        let worktree_dir = workspace_dir.join("worktrees").join(run_id);
        if let Some(parent) = worktree_dir.parent() {
            fs::create_dir_all(parent)?;
        }
        if worktree_dir.is_dir() {
            let _ = Command::new("git")
                .arg("-C")
                .arg(&local_path)
                .args(["worktree", "remove", "--force"])
                .arg(&worktree_dir)
                .status();
        }
        let status = Command::new("git")
            .arg("-C")
            .arg(&local_path)
            .args(["worktree", "add", "-B", &branch])
            .arg(&worktree_dir)
            .arg("HEAD")
            .status()
            .context("failed to run git worktree add for local repo")?;
        if !status.success() {
            bail!("git worktree add for local repo exited with {status}");
        }
        return Ok(worktree_dir);
    }
    let slug = normalize_repo_slug(repo);
    if let Some(mapped) = repo_map.get(&slug) {
        return Ok(mapped.clone());
    }

    let cache_dir = workspace_dir.join("repos").join(slug.replace('/', "__"));
    if !cache_dir.join(".git").is_dir() {
        if let Some(parent) = cache_dir.parent() {
            fs::create_dir_all(parent)?;
        }
        let url = format!("https://github.com/{slug}.git");
        let status = Command::new("git")
            .args(["clone", &url])
            .arg(&cache_dir)
            .status()
            .with_context(|| format!("failed to run git clone {url}"))?;
        if !status.success() {
            bail!("git clone {url} exited with {status}");
        }
    } else {
        let status = Command::new("git")
            .arg("-C")
            .arg(&cache_dir)
            .args(["fetch", "origin", default_branch])
            .status()
            .context("failed to run git fetch")?;
        if !status.success() {
            bail!("git fetch origin {default_branch} exited with {status}");
        }
    }

    let branch = match issue_id {
        Some(iss) => format!("task/{iss}-{run_id}"),
        None => format!("run/{run_id}"),
    };
    let worktree_dir = workspace_dir.join("worktrees").join(run_id);
    if let Some(parent) = worktree_dir.parent() {
        fs::create_dir_all(parent)?;
    }
    if worktree_dir.is_dir() {
        let _ = Command::new("git")
            .arg("-C")
            .arg(&cache_dir)
            .args(["worktree", "remove", "--force"])
            .arg(&worktree_dir)
            .status();
    }
    let origin_ref = format!("origin/{default_branch}");
    let status = Command::new("git")
        .arg("-C")
        .arg(&cache_dir)
        .args(["worktree", "add", "-B", &branch])
        .arg(&worktree_dir)
        .arg(&origin_ref)
        .status()
        .context("failed to run git worktree add")?;
    if !status.success() {
        bail!("git worktree add exited with {status}");
    }
    Ok(worktree_dir)
}

fn tail_file(path: &Path, max_chars: usize) -> String {
    let Ok(content) = fs::read_to_string(path) else {
        return String::new();
    };
    let trimmed = content.trim();
    if trimmed.len() <= max_chars {
        return trimmed.to_string();
    }
    let start = trimmed
        .char_indices()
        .rev()
        .nth(max_chars.saturating_sub(1))
        .map(|(i, _)| i)
        .unwrap_or(0);
    trimmed[start..].to_string()
}

/// Run the pull-based worker loop until interrupted (or once when `cfg.once` is true).
pub fn run(cfg: &WorkerConfig) -> Result<()> {
    let base = cfg.server_url.trim_end_matches('/');
    let advertised: Vec<String> = if cfg.repo_map.is_empty() {
        vec!["*".to_string()]
    } else {
        cfg.repo_map.keys().cloned().collect()
    };
    eprintln!(
        "[worker] started name={} server={base} max_workers={} repos={:?}",
        cfg.name, cfg.max_workers, advertised
    );

    let mut active: Vec<ActiveJob> = Vec::new();
    let mut warned_unknown: HashSet<String> = HashSet::new();
    let mut last_heartbeat: Option<Instant> = None;
    let mut last_pr_poll: Option<Instant> = None;
    let mut server_down = false;

    loop {
        active = reap_finished(base, cfg.token.as_deref(), active, cfg.dry_run);

        let hb_due = last_heartbeat.is_none_or(|t| t.elapsed() >= Duration::from_secs(15));
        if hb_due {
            let status = if active.len() >= cfg.max_workers {
                "busy"
            } else {
                "idle"
            };
            match http_json(
                "POST",
                &format!("{base}/workers/heartbeat"),
                cfg.token.as_deref(),
                Some(&json!({
                    "name": cfg.name,
                    "kind": "monkeys-worker",
                    "repos": advertised,
                    "status": status,
                })),
            ) {
                Ok(_) => {
                    if server_down {
                        eprintln!("[worker] reconnected to {base}");
                        server_down = false;
                    }
                }
                Err(err) => {
                    if !server_down {
                        eprintln!("[worker] heartbeat failed: {err}");
                    }
                    server_down = true;
                }
            }
            last_heartbeat = Some(Instant::now());
        }

        let pr_poll_due =
            !cfg.dry_run && last_pr_poll.is_none_or(|t| t.elapsed() >= Duration::from_secs(60));
        if pr_poll_due {
            poll_open_prs(base, cfg.token.as_deref(), &cfg.workspace_dir);
            last_pr_poll = Some(Instant::now());
        }

        if active.len() < cfg.max_workers {
            match (
                http_json(
                    "GET",
                    &format!("{base}/runs?status=queued&limit=50"),
                    cfg.token.as_deref(),
                    None,
                ),
                http_json(
                    "GET",
                    &format!("{base}/agent-profiles"),
                    cfg.token.as_deref(),
                    None,
                ),
            ) {
                (Ok(queued_val), Ok(profiles_val)) => {
                    if server_down {
                        eprintln!("[worker] reconnected to {base}");
                        server_down = false;
                    }
                    let queued = queued_val.as_array().map(Vec::as_slice).unwrap_or(&[]);
                    let profiles = profiles_val.as_array().map(Vec::as_slice).unwrap_or(&[]);
                    if let Some(candidate) =
                        pick_claimable_run(queued, profiles, &mut warned_unknown)
                    {
                        let run_id = str_field(candidate, "id").to_string();
                        match http_json(
                            "POST",
                            &format!("{base}/runs/{run_id}/claim"),
                            cfg.token.as_deref(),
                            Some(&json!({ "lease_seconds": cfg.lease_seconds })),
                        ) {
                            Ok(claimed) => {
                                match spawn_job(base, cfg, &claimed, profiles) {
                                    Ok(Some(job)) => active.push(job),
                                    Ok(None) => {}
                                    Err(err) => {
                                        eprintln!("[worker] spawn error for {run_id}: {err}");
                                        if !cfg.dry_run {
                                            let _ = http_json(
                                                "POST",
                                                &format!("{base}/runs/{run_id}/finish"),
                                                cfg.token.as_deref(),
                                                Some(&json!({
                                                    "outcome": "failed",
                                                    "error": err.to_string(),
                                                })),
                                            );
                                        }
                                    }
                                }
                            }
                            Err(err) => eprintln!("[worker] claim failed for {run_id}: {err}"),
                        }
                    } else if !cfg.once {
                        thread::sleep(Duration::from_secs(cfg.poll_seconds.max(1)));
                    }
                }
                (Err(err), _) | (_, Err(err)) => {
                    if !server_down {
                        eprintln!("[worker] poll failed: {err}");
                    }
                    server_down = true;
                    if !cfg.once {
                        thread::sleep(Duration::from_secs(cfg.poll_seconds.max(1)));
                    }
                }
            }
        } else if !cfg.once {
            thread::sleep(Duration::from_secs(1));
        }

        if cfg.once {
            break;
        }
    }

    // Reap remaining active jobs if we broke out with --once
    while !active.is_empty() {
        active = reap_finished(base, cfg.token.as_deref(), active, cfg.dry_run);
        if !active.is_empty() {
            thread::sleep(Duration::from_millis(250));
        }
    }
    Ok(())
}

fn spawn_job(
    base: &str,
    cfg: &WorkerConfig,
    run: &Value,
    profiles: &[Value],
) -> Result<Option<ActiveJob>> {
    let run_id = str_field(run, "id").to_string();
    let agent_name = str_field(run, "agent_name");
    let issue_id = opt_str_field(run, "issue_id").map(str::to_string);
    let prompt = str_field(run, "prompt");

    let agent_types_val = http_json(
        "GET",
        &format!("{base}/agent-types"),
        cfg.token.as_deref(),
        None,
    )?;
    let agent_types = agent_types_val
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let profile = resolve_profile(agent_name, profiles)?;
    let agent_type = resolve_agent_type(profile, agent_types)?;
    let full_prompt = with_checkin_instructions(prompt, base, issue_id.as_deref(), &run_id);
    let argv = build_command(agent_type, profile, &full_prompt)?;

    let (mut repo, mut default_branch) = (None::<String>, "main".to_string());
    if let Some(project_id) = opt_str_field(run, "project_id")
        && let Ok(detail) = http_json(
            "GET",
            &format!("{base}/projects/{project_id}"),
            cfg.token.as_deref(),
            None,
        )
    {
        let proj = detail.get("project").unwrap_or(&detail);
        repo = opt_str_field(proj, "repo").map(str::to_string);
        if let Some(b) = opt_str_field(proj, "default_branch").filter(|s| !s.is_empty()) {
            default_branch = b.to_string();
        }
    }

    let cwd = if cfg.dry_run {
        cfg.default_cwd.clone()
    } else {
        ensure_workspace(
            repo.as_deref(),
            &default_branch,
            &run_id,
            issue_id.as_deref(),
            &cfg.repo_map,
            &cfg.workspace_dir,
            &cfg.default_cwd,
        )?
    };

    if cfg.dry_run {
        eprintln!("[worker] dry-run {run_id} cwd={} argv={argv:?}", cwd.display());
        return Ok(None);
    }

    fs::create_dir_all(&cfg.log_dir)?;
    let log_path = cfg.log_dir.join(format!("{run_id}.log"));
    let log_file = Arc::new(Mutex::new(File::create(&log_path)?));
    let mcp_socket_path = cfg.log_dir.join(format!("{run_id}.mcp.sock"));
    let mcp_socket = match crate::mcp_proxy::spawn_run_socket(
        &mcp_socket_path,
        base,
        cfg.token.as_deref(),
    ) {
        Ok(sock) => Some(sock),
        Err(err) => {
            eprintln!("[worker] warning: could not start MCP socket for {run_id}: {err}");
            None
        }
    };

    if let Some(iss) = issue_id.as_deref() {
        let label = opt_str_field(profile, "label").unwrap_or(agent_name);
        let model_note = opt_str_field(profile, "model")
            .filter(|m| !m.is_empty())
            .map(|m| format!(" (`{}` / `{m}`)", str_field(profile, "agent")))
            .unwrap_or_default();
        let body = format!(
            "Started `{run_id}` on worker `{}` via `{label}`{model_note} in `{}`.",
            cfg.name,
            cwd.display()
        );
        let _ = http_json(
            "POST",
            &format!("{base}/issues/{iss}/comments"),
            cfg.token.as_deref(),
            Some(&json!({ "body": body })),
        );
    }

    eprintln!(
        "[worker] spawning {run_id} ({agent_name}) cwd={} log={}",
        cwd.display(),
        log_path.display()
    );
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(&cwd)
        .env("MONKEYS_SERVER", base)
        .env("MONKEYS_WORKER_NAME", &cfg.name)
        .env("MONKEYS_RUN_ID", &run_id)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(sock) = mcp_socket.as_ref() {
        cmd.env("MONKEYS_MCP_SOCKET", sock.path());
    }
    if let Some(iss) = issue_id.as_deref() {
        cmd.env("MONKEYS_ISSUE_ID", iss);
    }
    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn {}", argv[0]))?;

    let pending_logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    if let Some(stdout) = child.stdout.take() {
        let log_out = Arc::clone(&log_file);
        let pending_out = Arc::clone(&pending_logs);
        let id_out = run_id.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(mut f) = log_out.lock() {
                    let _ = writeln!(f, "{line}");
                }
                if let Ok(mut buf) = pending_out.lock()
                    && buf.len() < 500
                {
                    buf.push(line.clone());
                }
                eprintln!("[{id_out}] {line}");
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        let log_err = Arc::clone(&log_file);
        let pending_err = Arc::clone(&pending_logs);
        let id_err = run_id.clone();
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Ok(mut f) = log_err.lock() {
                    let _ = writeln!(f, "{line}");
                }
                if let Ok(mut buf) = pending_err.lock()
                    && buf.len() < 500
                {
                    buf.push(format!("[err] {line}"));
                }
                eprintln!("[{id_err}:err] {line}");
            }
        });
    }

    let step_key = opt_str_field(run, "step_key").map(str::to_string);
    Ok(Some(ActiveJob {
        run_id,
        issue_id: issue_id.clone(),
        step_key,
        cwd,
        default_branch,
        child,
        started_at: Instant::now(),
        log_path,
        pending_logs,
        _mcp_socket: mcp_socket,
    }))
}

/// Parse `https://github.com/<owner>/<repo>/pull/<number>` into `(owner_repo, number)`.
pub fn parse_github_pr_url(url: &str) -> Option<(String, u64)> {
    let rest = url
        .trim()
        .strip_prefix("https://github.com/")
        .or_else(|| url.trim().strip_prefix("http://github.com/"))?;
    let mut parts = rest.split('/');
    let owner = parts.next()?.trim();
    let repo = parts.next()?.trim();
    if parts.next()? != "pull" {
        return None;
    }
    let num_str = parts.next()?.split(['?', '#', '/']).next()?;
    let number = num_str.parse::<u64>().ok()?;
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some((format!("{owner}/{repo}"), number))
}

/// Poll open GitHub PRs attached to non-archived issues:
/// - `MERGED`: automatically approves any `waiting` (`wait-pr`) workflow run for that issue.
/// - `OPEN` + `CONFLICTING`/`DIRTY`: posts an idempotent `[PR CONFLICT]` warning comment, tries a
///   clean `git rebase origin/<base>` first, and if conflicts remain queues a `resolve-conflicts`
///   agent run (without ever giving the agent GitHub credentials).
pub fn poll_open_prs(base: &str, token: Option<&str>, workspace_dir: &Path) {
    let Ok(issues_val) = http_json(
        "GET",
        &format!("{base}/issues?include_archived=false"),
        token,
        None,
    ) else {
        return;
    };
    let Some(issues) = issues_val.as_array() else {
        return;
    };
    let wf_runs_val = http_json("GET", &format!("{base}/workflow-runs"), token, None).ok();
    let wf_runs = wf_runs_val
        .as_ref()
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    for issue in issues {
        let issue_id = str_field(issue, "id");
        if issue_id.is_empty() {
            continue;
        }
        let Ok(atts_val) = http_json(
            "GET",
            &format!("{base}/issues/{issue_id}/attachments"),
            token,
            None,
        ) else {
            continue;
        };
        let Some(atts) = atts_val.as_array() else {
            continue;
        };
        for att in atts {
            let url = str_field(att, "url");
            let Some((repo, number)) = parse_github_pr_url(url) else {
                continue;
            };
            let out = Command::new("gh")
                .args([
                    "pr",
                    "view",
                    &number.to_string(),
                    "--repo",
                    &repo,
                    "--json",
                    "state,mergeable,mergeStateStatus,url,headRefName,baseRefName",
                ])
                .output();
            let Ok(out) = out else {
                continue;
            };
            if !out.status.success() {
                continue;
            }
            let Ok(pr) = serde_json::from_slice::<Value>(&out.stdout) else {
                continue;
            };
            let state = str_field(&pr, "state");
            let mergeable = str_field(&pr, "mergeable");
            let merge_state = str_field(&pr, "mergeStateStatus");
            let pr_url = opt_str_field(&pr, "url").unwrap_or(url);

            if state == "MERGED" {
                for wr in wf_runs {
                    if str_field(wr, "issue_id") == issue_id
                        && str_field(wr, "status") == "waiting"
                    {
                        let wr_id = str_field(wr, "id");
                        eprintln!("[worker] PR #{number} merged; approving {wr_id}");
                        let _ = http_json(
                            "POST",
                            &format!("{base}/workflow-runs/{wr_id}/signal"),
                            token,
                            Some(&json!({
                                "outcome": "approved",
                                "comment": format!("PR #{number} merged on GitHub: {pr_url}")
                            })),
                        );
                    }
                }
            } else if state == "OPEN" && (mergeable == "CONFLICTING" || merge_state == "DIRTY") {
                let marker = format!("[PR CONFLICT] PR #{number} ({repo})");
                let already_noted = http_json(
                    "GET",
                    &format!("{base}/issues/{issue_id}/comments"),
                    token,
                    None,
                )
                .ok()
                .and_then(|v| {
                    v.as_array().map(|arr| {
                        arr.iter()
                            .any(|c| str_field(c, "body").contains(&marker))
                    })
                })
                .unwrap_or(false);
                if !already_noted {
                    eprintln!("[worker] PR conflict detected: {repo}#{number} ({issue_id})");
                    let body = format!(
                        "{marker} has merge conflicts ({mergeable} / {merge_state}): {pr_url}\n\
                         Rebase or resolve conflicts against the base branch."
                    );
                    let _ = http_json(
                        "POST",
                        &format!("{base}/issues/{issue_id}/comments"),
                        token,
                        Some(&json!({ "body": body })),
                    );
                }

                let head_branch = str_field(&pr, "headRefName");
                let base_branch = opt_str_field(&pr, "baseRefName").unwrap_or("main");
                if !head_branch.is_empty() {
                    try_auto_rebase_or_queue_agent(
                        base,
                        token,
                        issue,
                        &repo,
                        number,
                        pr_url,
                        head_branch,
                        base_branch,
                        workspace_dir,
                    );
                }
            }
        }
    }
}

const PR_STATUS_MARKER: &str = "<!-- infinite-monkeys-status -->";

/// Create or update a single reusable Infinite Monkeys status comment on a GitHub PR
/// so conflict/rebase/push updates never spam the PR thread.
fn upsert_pr_status_comment(repo: &str, pr_number: u64, message: &str) {
    let body = format!("{PR_STATUS_MARKER}\n**Infinite Monkeys Status**\n\n{message}");
    let existing_id = Command::new("gh")
        .args([
            "api",
            &format!("repos/{repo}/issues/{pr_number}/comments"),
            "--jq",
            &format!("[.[] | select(.body | contains(\"{PR_STATUS_MARKER}\"))][0].id // \"\""),
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty() && s != "null");

    if let Some(comment_id) = existing_id {
        let _ = Command::new("gh")
            .args([
                "api",
                "-X",
                "PATCH",
                &format!("repos/{repo}/issues/comments/{comment_id}"),
                "-f",
                &format!("body={body}"),
            ])
            .output();
    } else {
        let _ = Command::new("gh")
            .args([
                "pr",
                "comment",
                &pr_number.to_string(),
                "--repo",
                repo,
                "--body",
                &body,
            ])
            .output();
    }
}

/// Attempt to look up the first attached GitHub PR `(repo, number)` for an issue.
fn attached_pr_for_issue(base: &str, token: Option<&str>, issue_id: &str) -> Option<(String, u64)> {
    let atts = http_json(
        "GET",
        &format!("{base}/issues/{issue_id}/attachments"),
        token,
        None,
    )
    .ok()?;
    for att in atts.as_array()? {
        if let Some(pair) = parse_github_pr_url(str_field(att, "url")) {
            return Some(pair);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn try_auto_rebase_or_queue_agent(
    base: &str,
    token: Option<&str>,
    issue: &Value,
    repo: &str,
    pr_number: u64,
    pr_url: &str,
    head_branch: &str,
    base_branch: &str,
    workspace_dir: &Path,
) {
    let issue_id = str_field(issue, "id");
    let queued_marker = format!("[PR REBASE QUEUED] PR #{pr_number} ({repo})");
    let already_queued = http_json(
        "GET",
        &format!("{base}/issues/{issue_id}/comments"),
        token,
        None,
    )
    .ok()
    .and_then(|v| {
        v.as_array().map(|arr| {
            arr.iter()
                .any(|c| str_field(c, "body").contains(&queued_marker))
        })
    })
    .unwrap_or(false);
    if already_queued {
        return;
    }

    let Some(project_id) = opt_str_field(issue, "project") else {
        return;
    };
    let Ok(proj_detail) = http_json("GET", &format!("{base}/projects/{project_id}"), token, None)
    else {
        return;
    };
    let proj = proj_detail.get("project").unwrap_or(&proj_detail);
    let Some(repo_val) = opt_str_field(proj, "repo") else {
        return;
    };
    let Some(local_repo) = resolve_local_repo_path(repo_val) else {
        return;
    };

    // Fetch latest origin/<base> and origin/<head>.
    let _ = Command::new("git")
        .current_dir(&local_repo)
        .args(["fetch", "origin", base_branch, head_branch])
        .status();

    let rebase_dir = workspace_dir.join("worktrees").join(format!("rebase-{issue_id}"));
    let _ = Command::new("git")
        .current_dir(&local_repo)
        .args(["worktree", "remove", "--force", rebase_dir.to_str().unwrap_or("")])
        .status();
    let _ = fs::create_dir_all(workspace_dir.join("worktrees"));

    let add_ok = Command::new("git")
        .current_dir(&local_repo)
        .args([
            "worktree",
            "add",
            "--detach",
            rebase_dir.to_str().unwrap_or(""),
            &format!("origin/{head_branch}"),
        ])
        .status()
        .is_ok_and(|s| s.success());
    if !add_ok {
        return;
    }

    // Attempt deterministic clean rebase first ($0, no LLM).
    let rebase_ok = Command::new("git")
        .current_dir(&rebase_dir)
        .args(["rebase", &format!("origin/{base_branch}")])
        .status()
        .is_ok_and(|s| s.success());

    if rebase_ok {
        let pushed = Command::new("git")
            .current_dir(&rebase_dir)
            .args([
                "push",
                "--force-with-lease",
                "origin",
                &format!("HEAD:refs/heads/{head_branch}"),
            ])
            .status()
            .is_ok_and(|s| s.success());
        let _ = Command::new("git")
            .current_dir(&local_repo)
            .args(["worktree", "remove", "--force", rebase_dir.to_str().unwrap_or("")])
            .status();
        if pushed {
            eprintln!("[worker] cleanly rebased {repo}#{pr_number} onto origin/{base_branch}");
            upsert_pr_status_comment(
                repo,
                pr_number,
                &format!("✅ Cleanly rebased `{head_branch}` onto `origin/{base_branch}` and pushed."),
            );
            let _ = http_json(
                "POST",
                &format!("{base}/issues/{issue_id}/comments"),
                token,
                Some(&json!({
                    "body": format!(
                        "[PR CONFLICT RESOLVED] Cleanly rebased `{head_branch}` onto `origin/{base_branch}` and pushed: {pr_url}"
                    )
                })),
            );
        }
        return;
    }

    // Conflicts remain: collect conflicted files, abort temp rebase, and queue agent run.
    let conflicted = Command::new("git")
        .current_dir(&rebase_dir)
        .args(["diff", "--name-only", "--diff-filter=U"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let _ = Command::new("git")
        .current_dir(&rebase_dir)
        .args(["rebase", "--abort"])
        .status();
    let _ = Command::new("git")
        .current_dir(&local_repo)
        .args(["worktree", "remove", "--force", rebase_dir.to_str().unwrap_or("")])
        .status();

    let build_agent = opt_str_field(proj, "build_agent")
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            http_json("GET", &format!("{base}/agent-profiles"), token, None)
                .ok()
                .and_then(|v| {
                    v.as_array()?.iter().find_map(|p| {
                        let is_default = p.get("is_default_build").and_then(Value::as_bool) == Some(true);
                        if is_default {
                            p.get("id").and_then(Value::as_str).map(str::to_string)
                        } else {
                            None
                        }
                    })
                })
        });
    let Some(agent_name) = build_agent else {
        eprintln!("[worker] no build agent configured to resolve conflicts for {repo}#{pr_number}");
        return;
    };

    let files_note = if conflicted.is_empty() {
        "(check `git status` after rebasing)".to_string()
    } else {
        conflicted
            .lines()
            .map(|f| format!("- `{f}`"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let prompt = format!(
        "Resolve merge conflicts for PR #{pr_number} ({pr_url}) on issue `{issue_id}`.\n\n\
         - Head branch: `{head_branch}`\n\
         - Base branch: `origin/{base_branch}`\n\
         - Conflicted files:\n{files_note}\n\n\
         ## Important\n\
         - Do NOT push to GitHub and do NOT run `gh`. The worker pushes with `--force-with-lease` after you finish.\n\n\
         ## Steps\n\
         1. Run `git fetch origin {base_branch} {head_branch}` and `git checkout -B {head_branch} origin/{head_branch}`.\n\
         2. Run `git rebase origin/{base_branch}`, resolve all conflicts cleanly (keeping intended changes from both sides), and finish the rebase.\n\
         3. Run the repository's tests/linters to verify everything passes.\n\
         4. Call `finish_run(run_id=\"$MONKEYS_RUN_ID\", outcome=\"done\", comment=\"Rebased `{head_branch}` onto `origin/{base_branch}` and verified tests.\")`."
    );

    let wf = http_json(
        "POST",
        &format!("{base}/workflows"),
        token,
        Some(&json!({
            "name": format!("Resolve PR #{pr_number} Conflicts"),
            "enabled": true,
            "project_id": project_id,
            "steps": [{
                "step_key": "resolve-conflicts",
                "name": "Resolve Conflicts",
                "step_kind": "agent",
                "agent_name": agent_name,
                "prompt_template": prompt,
                "is_entry": true
            }],
            "edges": []
        })),
    );
    let Ok(wf_val) = wf else {
        return;
    };
    let Some(wf_id) = wf_val.get("workflow").and_then(|w| w.get("id")).and_then(Value::as_str) else {
        return;
    };
    if let Ok(started) = http_json(
        "POST",
        &format!("{base}/workflows/{wf_id}/start"),
        token,
        Some(&json!({ "issue_id": issue_id })),
    ) {
        let run_id = started
            .get("run")
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("?");
        eprintln!("[worker] queued resolve-conflicts run {run_id} for {repo}#{pr_number}");
        upsert_pr_status_comment(
            repo,
            pr_number,
            &format!(
                "🔧 Merge conflicts detected against `origin/{base_branch}`.\nQueued agent run `{run_id}` to rebase `{head_branch}` and resolve:\n{files_note}"
            ),
        );
        let _ = http_json(
            "POST",
            &format!("{base}/issues/{issue_id}/comments"),
            token,
            Some(&json!({
                "body": format!("{queued_marker} — queued agent run `{run_id}` to rebase `{head_branch}` onto `origin/{base_branch}`.")
            })),
        );
    }
}

/// Push the rebased branch after a `resolve-conflicts` agent run succeeds.
fn push_rebased_branch_from_worker(base: &str, token: Option<&str>, job: &ActiveJob) {
    let Some(issue_id) = job.issue_id.as_deref() else {
        return;
    };
    let branch_out = Command::new("git")
        .current_dir(&job.cwd)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output();
    let branch = match branch_out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => return,
    };
    if branch.is_empty() || branch == "HEAD" {
        return;
    }
    let pushed = Command::new("git")
        .current_dir(&job.cwd)
        .args(["push", "--force-with-lease", "origin", &branch])
        .status()
        .is_ok_and(|s| s.success());
    if pushed {
        eprintln!("[worker] pushed rebased branch {branch} for {issue_id}");
        if let Some((repo, pr_number)) = attached_pr_for_issue(base, token, issue_id) {
            let rid = &job.run_id;
            upsert_pr_status_comment(
                &repo,
                pr_number,
                &format!("✅ Agent resolved conflicts in `{rid}` and pushed `{branch}` via `--force-with-lease`."),
            );
        }
        let _ = http_json(
            "POST",
            &format!("{base}/issues/{issue_id}/comments"),
            token,
            Some(&json!({
                "body": format!("[PR CONFLICT RESOLVED] Pushed rebased branch `{branch}` via `--force-with-lease`.")
            })),
        );
    } else {
        eprintln!("[worker] failed to force-with-lease push {branch} for {issue_id}");
    }
}

/// Deterministically push the latest task branch and create/update a GitHub PR via `gh`
/// when an `open-pr` workflow step completes — keeping GitHub credentials strictly on the worker.
fn publish_pr_from_worker(base: &str, token: Option<&str>, job: &ActiveJob, fallback_text: &str) {
    let Some(issue_id) = job.issue_id.as_deref() else {
        return;
    };
    let branch_out = Command::new("git")
        .current_dir(&job.cwd)
        .args([
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname:short)",
            &format!("refs/heads/task/{issue_id}-*"),
        ])
        .output();
    let branch = match branch_out {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_string),
        _ => None,
    };
    let Some(branch) = branch else {
        eprintln!("[worker] open-pr: no task/{issue_id}-* branch found to push.");
        return;
    };
    let push_ok = Command::new("git")
        .current_dir(&job.cwd)
        .args(["push", "-u", "origin", &branch])
        .status()
        .is_ok_and(|s| s.success());
    if !push_ok {
        eprintln!("[worker] open-pr: git push origin {branch} failed.");
        return;
    }

    // Read drafted PR title/body from the latest issue comment or run log tail.
    let draft = http_json(
        "GET",
        &format!("{base}/issues/{issue_id}/comments"),
        token,
        None,
    )
    .ok()
    .and_then(|v| {
        v.as_array()?
            .last()
            .and_then(|c| c.get("body"))
            .and_then(Value::as_str)
            .map(str::to_string)
    })
    .unwrap_or_else(|| fallback_text.to_string());

    let mut lines = draft.lines();
    let raw_title = lines
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().trim_start_matches('#').trim())
        .filter(|l| !l.is_empty())
        .unwrap_or(issue_id);
    let title: String = raw_title.chars().take(120).collect();
    let body = draft.trim();

    let existing = Command::new("gh")
        .current_dir(&job.cwd)
        .args(["pr", "view", &branch, "--json", "url", "-q", ".url"])
        .output();
    let pr_url = if let Ok(out) = existing
        && out.status.success()
        && !String::from_utf8_lossy(&out.stdout).trim().is_empty()
    {
        let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let _ = Command::new("gh")
            .current_dir(&job.cwd)
            .args(["pr", "edit", &branch, "--title", &title, "--body", body])
            .status();
        Some(url)
    } else {
        Command::new("gh")
            .current_dir(&job.cwd)
            .args([
                "pr",
                "create",
                "--base",
                &job.default_branch,
                "--head",
                &branch,
                "--title",
                &title,
                "--body",
                body,
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|u| !u.is_empty())
    };

    if let Some(url) = pr_url {
        eprintln!("[worker] open-pr: published {url}");
        let _ = http_json(
            "POST",
            &format!("{base}/issues/{issue_id}/attachments"),
            token,
            Some(&json!({ "url": url, "label": format!("PR for {issue_id}") })),
        );
    }
}

fn detect_silent_failure(tail: &str) -> Option<&'static str> {
    let lower = tail.to_ascii_lowercase();
    if lower.contains("auto-denied")
        && lower.contains("permission")
    {
        return Some("Agent exited 0 after a headless permission auto-denial.");
    }
    if lower.contains("no output produced") && lower.contains("headless") {
        return Some("Agent exited 0 with no output produced in headless mode.");
    }
    None
}

fn flush_job_logs(base: &str, token: Option<&str>, job: &ActiveJob) {
    let lines: Vec<String> = job
        .pending_logs
        .lock()
        .map(|mut buf| std::mem::take(&mut *buf))
        .unwrap_or_default();
    if lines.is_empty() {
        return;
    }
    let _ = http_json(
        "POST",
        &format!("{base}/runs/{}/logs", job.run_id),
        token,
        Some(&json!({ "lines": lines })),
    );
}

fn reap_finished(
    base: &str,
    token: Option<&str>,
    active: Vec<ActiveJob>,
    dry_run: bool,
) -> Vec<ActiveJob> {
    let mut still_running = Vec::new();
    for mut job in active {
        if !dry_run {
            flush_job_logs(base, token, &job);
        }
        match job.child.try_wait() {
            Ok(Some(status)) => {
                let elapsed = job.started_at.elapsed().as_secs_f64();
                let tail = tail_file(&job.log_path, 2000);
                if status.success() {
                    if let Some(reason) = detect_silent_failure(&tail) {
                        let err_text = if tail.is_empty() {
                            format!("{reason} ({elapsed:.1}s)")
                        } else {
                            format!("{reason}\n{tail}")
                        };
                        eprintln!("[worker] {} failed silently: {reason}", job.run_id);
                        if !dry_run {
                            let _ = http_json(
                                "POST",
                                &format!("{base}/runs/{}/finish", job.run_id),
                                token,
                                Some(&json!({ "outcome": "failed", "error": err_text })),
                            );
                        }
                        continue;
                    }
                    let is_review_step = job.step_key.as_deref() == Some("review");
                    let is_open_pr_step = job.step_key.as_deref() == Some("open-pr");
                    let is_resolve_step = job.step_key.as_deref() == Some("resolve-conflicts");
                    eprintln!("[worker] {} finished ok ({elapsed:.1}s)", job.run_id);
                    if !dry_run {
                        if is_open_pr_step {
                            publish_pr_from_worker(base, token, &job, &tail);
                        } else if is_resolve_step {
                            push_rebased_branch_from_worker(base, token, &job);
                        }
                        let payload = if is_review_step {
                            json!({
                                "outcome": "failed",
                                "error": format!(
                                    "Review agent exited 0 in {elapsed:.1}s without calling finish_run(approved|changes_requested)."
                                )
                            })
                        } else {
                            let comment = if tail.is_empty() {
                                format!("Exited 0 in {elapsed:.1}s.")
                            } else {
                                tail
                            };
                            json!({ "outcome": "done", "comment": comment })
                        };
                        if let Err(err) = http_json(
                            "POST",
                            &format!("{base}/runs/{}/finish", job.run_id),
                            token,
                            Some(&payload),
                        ) {
                            if err.to_string().contains("409") {
                                eprintln!(
                                    "[worker] {} already finished by agent; skipping.",
                                    job.run_id
                                );
                            } else {
                                eprintln!("[worker] finish failed for {}: {err}", job.run_id);
                            }
                        }
                    }
                } else {
                    let msg = format!("Exited with {status} after {elapsed:.1}s.");
                    eprintln!("[worker] {} failed: {msg}", job.run_id);
                    if !dry_run {
                        let err_text = if tail.is_empty() {
                            msg
                        } else {
                            format!("{msg}\n{tail}")
                        };
                        let _ = http_json(
                            "POST",
                            &format!("{base}/runs/{}/finish", job.run_id),
                            token,
                            Some(&json!({ "outcome": "failed", "error": err_text })),
                        );
                    }
                }
            }
            Ok(None) => {
                if !dry_run
                    && let Ok(remote) =
                        http_json("GET", &format!("{base}/runs/{}", job.run_id), token, None)
                    && str_field(&remote, "status") == "canceled"
                {
                    eprintln!("[worker] {} canceled remotely; killing child.", job.run_id);
                    let _ = job.child.kill();
                    let _ = job.child.wait();
                    continue;
                }
                still_running.push(job);
            }
            Err(err) => {
                eprintln!("[worker] try_wait error for {}: {err}", job.run_id);
            }
        }
    }
    still_running
}

fn http_json(method: &str, url: &str, token: Option<&str>, body: Option<&Value>) -> Result<Value> {
    let mut resp = match method {
        "GET" => {
            let mut req = ureq::get(url).header("Accept", "application/json");
            if let Some(tok) = token {
                req = req.header("Authorization", &format!("Bearer {tok}"));
            }
            req.call()
        }
        "POST" => {
            let mut req = ureq::post(url).header("Accept", "application/json");
            if let Some(tok) = token {
                req = req.header("Authorization", &format!("Bearer {tok}"));
            }
            match body {
                Some(payload) => req.send_json(payload),
                None => req.send_empty(),
            }
        }
        other => bail!("unsupported HTTP method {other}"),
    }
    .map_err(|err| anyhow::anyhow!("{method} {url}: {err}"))?;
    let text = resp.body_mut().read_to_string()?;
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_str(&text)?)
}

fn str_field<'a>(val: &'a Value, key: &str) -> &'a str {
    val.get(key).and_then(Value::as_str).unwrap_or("")
}

fn opt_str_field<'a>(val: &'a Value, key: &str) -> Option<&'a str> {
    val.get(key).and_then(Value::as_str)
}

fn str_vec_field(val: &Value, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn omp_type() -> Value {
        json!({
            "id": "omp",
            "bin": "omp",
            "subcommand": [],
            "model_flag": "--model",
            "effort_flag": "--thinking",
            "prompt_flag": null,
            "print_prompt_flag": "-p",
            "ask_args": ["--approval-mode", "always-ask"],
            "auto_edit_args": ["--approval-mode", "write"],
            "yolo_args": ["--approval-mode", "yolo"],
            "sandbox_off_args": [],
            "mcp_approve_args": [],
            "extra_args": []
        })
    }

    #[test]
    fn build_command_uses_server_agent_type_flags() {
        let profile = json!({
            "id": "PRF-1",
            "label": "OMP Fireworks DeepSeek",
            "agent": "omp",
            "model": "fireworks/deepseek-v4.1-flash",
            "effort": "high",
            "permission_mode": "auto_edit",
            "sandbox": "default"
        });
        let argv = build_command(&omp_type(), &profile, "Ship it").unwrap();
        assert_eq!(
            argv,
            vec![
                "omp",
                "--approval-mode",
                "write",
                "--model",
                "fireworks/deepseek-v4.1-flash",
                "--thinking",
                "high",
                "-p",
                "Ship it",
            ]
        );
    }

    #[test]
    fn missing_profile_and_unknown_agent_type_point_to_settings() {
        let err = resolve_profile("missing", &[]).unwrap_err();
        assert!(err.to_string().contains("Settings"));

        let profile = json!({ "id": "PRF-1", "label": "Mystery", "agent": "unknown-cli" });
        let err = resolve_agent_type(&profile, &[omp_type()]).unwrap_err();
        assert!(err.to_string().contains("Settings"));
    }

    #[test]
    fn resolve_local_repo_path_detects_existing_dirs() {
        let dir = std::env::temp_dir();
        assert_eq!(
            resolve_local_repo_path(dir.to_str().unwrap()),
            Some(dir.clone())
        );
        let file_url = format!("file://{}", dir.to_str().unwrap());
        assert_eq!(resolve_local_repo_path(&file_url), Some(dir));
        assert_eq!(resolve_local_repo_path("phin-tech/infinite-monkeys"), None);
    }

    #[test]
    fn normalize_repo_slug_handles_urls_and_slugs() {
        assert_eq!(
            normalize_repo_slug("https://github.com/phin-tech/infinite-monkeys.git"),
            "phin-tech/infinite-monkeys"
        );
        assert_eq!(normalize_repo_slug("phin-tech/test"), "phin-tech/test");
    }

    #[test]
    fn pick_claimable_run_skips_unknown_and_picks_oldest() {
        let profiles = vec![json!({ "id": "PRF-1", "label": "OMP", "agent": "omp" })];
        let queued = vec![
            json!({ "id": "RUN-new", "agent_name": "PRF-1" }),
            json!({ "id": "RUN-old", "agent_name": "OMP" }),
            json!({ "id": "RUN-bad", "agent_name": "triage-bot" }),
        ];
        let mut warned = HashSet::new();
        let picked = pick_claimable_run(&queued, &profiles, &mut warned).unwrap();
        assert_eq!(str_field(picked, "id"), "RUN-old");
        assert!(warned.contains("RUN-bad"));
    }

    #[test]
    fn checkin_instructions_include_comment_endpoint_when_issue_set() {
        let out = with_checkin_instructions("Work", "http://127.0.0.1:8088", Some("WORK-1"), "RUN-2");
        assert!(out.contains("/issues/WORK-1/comments"));
        assert!(out.contains("RUN-2"));
        let solo = with_checkin_instructions("Solo", "http://127.0.0.1:8088", None, "RUN-1");
        assert!(solo.starts_with("Solo"));
        assert!(solo.contains("flag_error"));
        assert!(solo.contains("http://127.0.0.1:8088/mcp"));
    }

    #[test]
    fn parse_github_pr_url_extracts_repo_and_number() {
        assert_eq!(
            parse_github_pr_url("https://github.com/phin-tech/monkeys-fastapi-test/pull/2"),
            Some(("phin-tech/monkeys-fastapi-test".to_string(), 2))
        );
        assert_eq!(
            parse_github_pr_url("https://github.com/org/repo/pull/42/files?diff=split"),
            Some(("org/repo".to_string(), 42))
        );
        assert_eq!(parse_github_pr_url("https://github.com/org/repo/issues/2"), None);
        assert_eq!(parse_github_pr_url("https://gitlab.com/org/repo/pull/2"), None);
    }
}
