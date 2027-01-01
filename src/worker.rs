//! Built-in external pull-based worker (`monkeys worker`).
//!
//! Strictly follows the server-authoritative worker contract:
//! - Never coupled to `monkeys serve` — communicates exclusively over HTTP.
//! - Reads `GET /agent-types` and `GET /agent-profiles` (zero hardcoded CLI flags).
//! - Fails loudly pointing to **Settings** when a profile or agent type is missing.
//! - Auto-clones GitHub repos into isolated worktrees keyed on `workflow_run_id` (falling back to `run_id`)
//!   on `run.branch`, pushing changes with `--force-with-lease` on clean exit.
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
    workflow_run_id: Option<String>,
    branch: Option<String>,
    cwd: PathBuf,
    is_git_repo: bool,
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
    for p in profiles {
        if let Some(roles) = p.get("default_roles").and_then(Value::as_array)
            && roles
                .iter()
                .filter_map(Value::as_str)
                .any(|role| role.trim().to_ascii_lowercase() == needle)
        {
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

/// Append concise progress check-in instructions when a run is linked to a Plan (`project_id`).
pub fn with_checkin_instructions(
    prompt: &str,
    server_url: &str,
    project_id: Option<&str>,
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
         (`\"warning\"` or `\"error\"`), `project` when applicable, and `fail_run: true` to fail cleanly."
    );
    let Some(project_id) = project_id.filter(|s| !s.is_empty()) else {
        return format!("{prompt}\n\n{flag_section}");
    };
    let url = format!("{base}/projects/{project_id}/comments");
    format!(
        "{prompt}\n\n\
         ## Progress Check-ins ({run_id})\n\
         Post brief progress updates (after plan, major edits, and tests) to this Plan:\n\
         ```bash\n\
         curl -s -X POST {url} -H 'Content-Type: application/json' \
         -d '{{\"body\": \"[progress] <one-line update>\"}}'\n\
         ```\n\n\
         {flag_section}"
    )
}

/// Return oldest queued run matching a configured server profile whose
/// `workflow_run_id` does not already have an active child process on this worker.
pub fn pick_claimable_run<'a>(
    queued_runs: &'a [Value],
    profiles: &[Value],
    active_workflow_runs: &HashSet<String>,
    warned_unknown: &mut HashSet<String>,
) -> Option<&'a Value> {
    for run in queued_runs.iter().rev() {
        let run_id = str_field(run, "id");
        if let Some(wf_id) = opt_str_field(run, "workflow_run_id")
            && active_workflow_runs.contains(wf_id)
        {
            continue;
        }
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

#[allow(clippy::too_many_arguments)]
fn remove_stale_branch_worktrees(repo_path: &Path, worktrees_root: &Path, branch: &str) {
    let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args(["worktree", "list", "--porcelain"])
        .output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let target_ref = format!("refs/heads/{branch}");
    let root_canon =
        fs::canonicalize(worktrees_root).unwrap_or_else(|_| worktrees_root.to_path_buf());
    let text = String::from_utf8_lossy(&out.stdout);
    let mut cur_path: Option<PathBuf> = None;
    let mut cur_branch: Option<String> = None;

    let check_and_remove = |path: Option<PathBuf>, br: Option<String>| {
        if let (Some(p), Some(b)) = (path, br)
            && b == target_ref
        {
            let p_canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if p_canon.starts_with(&root_canon) {
                let _ = Command::new("git")
                    .arg("-C")
                    .arg(repo_path)
                    .args(["worktree", "remove", "--force"])
                    .arg(&p)
                    .output();
            }
        }
    };

    for line in text.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            check_and_remove(cur_path.take(), cur_branch.take());
            cur_path = Some(PathBuf::from(p.trim()));
        } else if let Some(b) = line.strip_prefix("branch ") {
            cur_branch = Some(b.trim().to_string());
        } else if line.trim().is_empty() {
            check_and_remove(cur_path.take(), cur_branch.take());
        }
    }
    check_and_remove(cur_path, cur_branch);
}

fn ensure_workspace(
    repo: Option<&str>,
    default_branch: &str,
    worktree_key: &str,
    branch: &str,
    repo_map: &HashMap<String, PathBuf>,
    workspace_dir: &Path,
    default_cwd: &Path,
) -> Result<(PathBuf, bool)> {
    let Some(repo) = repo.filter(|s| !s.trim().is_empty()) else {
        return Ok((default_cwd.to_path_buf(), false));
    };
    let worktree_dir = workspace_dir.join("worktrees").join(worktree_key);
    if let Some(parent) = worktree_dir.parent() {
        fs::create_dir_all(parent)?;
    }

    if let Some(local_path) = resolve_local_repo_path(repo) {
        if !local_path.join(".git").exists() {
            return Ok((local_path, false));
        }
        if worktree_dir.join(".git").exists() {
            return Ok((worktree_dir, true));
        }
        let worktrees_root = workspace_dir.join("worktrees");
        remove_stale_branch_worktrees(&local_path, &worktrees_root, branch);
        let out = Command::new("git")
            .arg("-C")
            .arg(&local_path)
            .args(["worktree", "add", "-B", branch])
            .arg(&worktree_dir)
            .arg("HEAD")
            .output()
            .context("failed to run git worktree add for local repo")?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            bail!(
                "git worktree add for local repo exited with {}{}",
                out.status,
                if stderr.is_empty() {
                    String::new()
                } else {
                    format!(": {stderr}")
                }
            );
        }
        return Ok((worktree_dir, true));
    }

    let slug = normalize_repo_slug(repo);
    if let Some(mapped) = repo_map.get(&slug) {
        let is_git = mapped.join(".git").exists();
        return Ok((mapped.clone(), is_git));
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
            .args(["fetch", "origin", "--prune"])
            .status()
            .context("failed to run git fetch")?;
        if !status.success() {
            bail!("git fetch origin exited with {status}");
        }
    }

    if worktree_dir.join(".git").exists() {
        let _ = Command::new("git")
            .arg("-C")
            .arg(&worktree_dir)
            .args(["checkout", branch])
            .status();
        return Ok((worktree_dir, true));
    }

    let remote_branch_exists = Command::new("git")
        .arg("-C")
        .arg(&cache_dir)
        .args(["rev-parse", "--verify", &format!("origin/{branch}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let start_ref = if remote_branch_exists {
        format!("origin/{branch}")
    } else {
        format!("origin/{default_branch}")
    };

    let status = Command::new("git")
        .arg("-C")
        .arg(&cache_dir)
        .args(["worktree", "add", "-B", branch])
        .arg(&worktree_dir)
        .arg(&start_ref)
        .status()
        .context("failed to run git worktree add")?;
    if !status.success() {
        bail!("git worktree add exited with {status}");
    }
    Ok((worktree_dir, true))
}

fn push_branch_if_ahead(job: &ActiveJob) {
    if !job.is_git_repo {
        return;
    }
    let Some(branch) = job.branch.as_deref().filter(|b| !b.trim().is_empty()) else {
        return;
    };
    let head = Command::new("git")
        .arg("-C")
        .arg(&job.cwd)
        .args(["rev-parse", "HEAD"])
        .output();
    let Ok(head_out) = head else { return };
    if !head_out.status.success() {
        return;
    }
    let head_sha = String::from_utf8_lossy(&head_out.stdout).trim().to_string();

    let remote_sha = Command::new("git")
        .arg("-C")
        .arg(&job.cwd)
        .args(["rev-parse", "--verify", &format!("origin/{branch}")])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

    if remote_sha.as_deref() == Some(head_sha.as_str()) {
        return;
    }

    let refspec = format!("HEAD:refs/heads/{branch}");
    match Command::new("git")
        .arg("-C")
        .arg(&job.cwd)
        .args(["push", "--force-with-lease", "origin", &refspec])
        .status()
    {
        Ok(status) if status.success() => {
            eprintln!("[worker] {} pushed {branch} ({head_sha})", job.run_id);
        }
        Ok(status) => {
            eprintln!(
                "[worker] {} failed to push {branch}: exited with {status}",
                job.run_id
            );
        }
        Err(err) => {
            eprintln!("[worker] {} failed to run git push: {err}", job.run_id);
        }
    }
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
                    let active_wf_runs: HashSet<String> = active
                        .iter()
                        .filter_map(|job| job.workflow_run_id.clone())
                        .collect();
                    if let Some(candidate) =
                        pick_claimable_run(queued, profiles, &active_wf_runs, &mut warned_unknown)
                    {
                        let run_id = str_field(candidate, "id").to_string();
                        match http_json(
                            "POST",
                            &format!("{base}/runs/{run_id}/claim"),
                            cfg.token.as_deref(),
                            Some(&json!({ "lease_seconds": cfg.lease_seconds })),
                        ) {
                            Ok(claimed) => match spawn_job(base, cfg, &claimed, profiles) {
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
                            },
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
    let project_id = opt_str_field(run, "project_id").map(str::to_string);
    let workflow_run_id = opt_str_field(run, "workflow_run_id").map(str::to_string);
    let run_branch = opt_str_field(run, "branch").map(str::to_string);
    let prompt = str_field(run, "prompt");

    let agent_types_val = http_json(
        "GET",
        &format!("{base}/agent-types"),
        cfg.token.as_deref(),
        None,
    )?;
    let agent_types = agent_types_val.as_array().map(Vec::as_slice).unwrap_or(&[]);
    let profile = resolve_profile(agent_name, profiles)?;
    let agent_type = resolve_agent_type(profile, agent_types)?;
    let full_prompt = with_checkin_instructions(prompt, base, project_id.as_deref(), &run_id);
    let argv = build_command(agent_type, profile, &full_prompt)?;

    let (mut repo, mut default_branch, mut plan_branch) =
        (None::<String>, "main".to_string(), None::<String>);
    if let Some(pid) = project_id.as_deref()
        && let Ok(detail) = http_json(
            "GET",
            &format!("{base}/projects/{pid}"),
            cfg.token.as_deref(),
            None,
        )
    {
        let proj = detail.get("project").unwrap_or(&detail);
        repo = opt_str_field(proj, "repo").map(str::to_string);
        plan_branch = opt_str_field(proj, "branch").map(str::to_string);
        if let Some(b) = opt_str_field(proj, "default_branch").filter(|s| !s.is_empty()) {
            default_branch = b.to_string();
        }
    }

    let branch = run_branch
        .or(plan_branch)
        .unwrap_or_else(|| format!("run/{run_id}"));
    let worktree_key = workflow_run_id.as_deref().unwrap_or(&run_id);

    let (cwd, is_git_repo) = if cfg.dry_run {
        (cfg.default_cwd.clone(), false)
    } else {
        ensure_workspace(
            repo.as_deref(),
            &default_branch,
            worktree_key,
            &branch,
            &cfg.repo_map,
            &cfg.workspace_dir,
            &cfg.default_cwd,
        )?
    };

    if cfg.dry_run {
        eprintln!(
            "[worker] dry-run {run_id} cwd={} branch={branch} argv={argv:?}",
            cwd.display()
        );
        return Ok(None);
    }

    fs::create_dir_all(&cfg.log_dir)?;
    let log_path = cfg.log_dir.join(format!("{run_id}.log"));
    let log_file = Arc::new(Mutex::new(File::create(&log_path)?));
    let mcp_socket_path = cfg.log_dir.join(format!("{run_id}.mcp.sock"));
    let mcp_socket =
        match crate::mcp_proxy::spawn_run_socket(&mcp_socket_path, base, cfg.token.as_deref()) {
            Ok(sock) => Some(sock),
            Err(err) => {
                eprintln!("[worker] warning: could not start MCP socket for {run_id}: {err}");
                None
            }
        };

    if let Some(pid) = project_id.as_deref() {
        let label = opt_str_field(profile, "label").unwrap_or(agent_name);
        let model_note = opt_str_field(profile, "model")
            .filter(|m| !m.is_empty())
            .map(|m| format!(" (`{}` / `{m}`)", str_field(profile, "agent")))
            .unwrap_or_default();
        let body = format!(
            "Started `{run_id}` on worker `{}` via `{label}`{model_note} on `{branch}` in `{}`.",
            cfg.name,
            cwd.display()
        );
        let _ = http_json(
            "POST",
            &format!("{base}/projects/{pid}/comments"),
            cfg.token.as_deref(),
            Some(&json!({ "body": body, "workflow_run_id": workflow_run_id, "run_id": run_id })),
        );
    }

    eprintln!(
        "[worker] spawning {run_id} ({agent_name}) branch={branch} cwd={} log={}",
        cwd.display(),
        log_path.display()
    );
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(&cwd)
        .env("MONKEYS_SERVER", base)
        .env("MONKEYS_WORKER_NAME", &cfg.name)
        .env("MONKEYS_RUN_ID", &run_id)
        .env("MONKEYS_BRANCH", &branch)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(sock) = mcp_socket.as_ref() {
        cmd.env("MONKEYS_MCP_SOCKET", sock.path());
    }
    if let Some(pid) = project_id.as_deref() {
        cmd.env("MONKEYS_PROJECT_ID", pid);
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

    Ok(Some(ActiveJob {
        run_id,
        workflow_run_id,
        branch: Some(branch),
        cwd,
        is_git_repo,
        child,
        started_at: Instant::now(),
        log_path,
        pending_logs,
        _mcp_socket: mcp_socket,
    }))
}

fn detect_silent_failure(tail: &str) -> Option<&'static str> {
    let lower = tail.to_ascii_lowercase();
    if lower.contains("auto-denied") && lower.contains("permission") {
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
                                Some(
                                    &json!({ "outcome": "failed", "error": err_text, "worker_reaped": true }),
                                ),
                            );
                        }
                        continue;
                    }
                    eprintln!("[worker] {} finished ok ({elapsed:.1}s)", job.run_id);
                    if !dry_run {
                        push_branch_if_ahead(&job);
                        let comment = if tail.is_empty() {
                            format!("Exited 0 in {elapsed:.1}s.")
                        } else {
                            tail
                        };
                        let payload =
                            json!({ "outcome": "done", "comment": comment, "worker_reaped": true });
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
        let active_wfs = HashSet::new();
        let mut warned = HashSet::new();
        let picked = pick_claimable_run(&queued, &profiles, &active_wfs, &mut warned).unwrap();
        assert_eq!(str_field(picked, "id"), "RUN-old");
        assert!(warned.contains("RUN-bad"));
    }

    #[test]
    fn pick_claimable_run_skips_active_workflow_run() {
        let profiles = vec![json!({ "id": "PRF-1", "label": "OMP", "agent": "omp" })];
        let queued = vec![
            json!({ "id": "RUN-other", "workflow_run_id": "WFR-2", "agent_name": "PRF-1" }),
            json!({ "id": "RUN-review", "workflow_run_id": "WFR-1", "agent_name": "PRF-1" }),
        ];
        let active_wfs = HashSet::from(["WFR-1".to_string()]);
        let mut warned = HashSet::new();
        let picked = pick_claimable_run(&queued, &profiles, &active_wfs, &mut warned).unwrap();
        assert_eq!(str_field(picked, "id"), "RUN-other");

        // When only the active workflow run's next step is queued, wait for it to exit.
        let only_busy =
            vec![json!({ "id": "RUN-review", "workflow_run_id": "WFR-1", "agent_name": "PRF-1" })];
        assert!(pick_claimable_run(&only_busy, &profiles, &active_wfs, &mut warned).is_none());
    }

    #[test]
    fn ensure_workspace_replaces_stale_worktree_holding_same_branch() {
        let base = std::env::temp_dir().join(format!("imk-wt-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo_dir = base.join("repo");
        let ws_dir = base.join("ws");
        fs::create_dir_all(&repo_dir).unwrap();
        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&repo_dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.email", "test@example.com"]);
        run_git(&["config", "user.name", "Test"]);
        fs::write(repo_dir.join("README.md"), "hello\n").unwrap();
        run_git(&["add", "README.md"]);
        run_git(&["commit", "-m", "init"]);

        let repo_str = repo_dir.to_str().unwrap();
        let empty_map = HashMap::new();
        let (wt1, is_git1) = ensure_workspace(
            Some(repo_str),
            "main",
            "WFR-1",
            "plan/prj-1",
            &empty_map,
            &ws_dir,
            &base,
        )
        .unwrap();
        assert!(is_git1);
        assert!(wt1.join(".git").exists());

        // Second workflow run on the same plan branch must succeed by replacing the stale worktree.
        let (wt2, is_git2) = ensure_workspace(
            Some(repo_str),
            "main",
            "WFR-2",
            "plan/prj-1",
            &empty_map,
            &ws_dir,
            &base,
        )
        .unwrap();
        assert!(is_git2);
        assert!(wt2.join(".git").exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_profile_matches_default_roles() {
        let profiles = vec![json!({
            "id": "PRF-agy-neon-low",
            "label": "Antigravity Neon Low",
            "agent": "agy",
            "default_roles": ["build", "plan_review"]
        })];
        let matched = resolve_profile("build", &profiles).unwrap();
        assert_eq!(str_field(matched, "id"), "PRF-agy-neon-low");
        let matched_review = resolve_profile("PLAN_REVIEW", &profiles).unwrap();
        assert_eq!(str_field(matched_review, "id"), "PRF-agy-neon-low");
        assert!(resolve_profile("code_review", &profiles).is_err());
    }

    #[test]
    fn checkin_instructions_include_project_comment_endpoint_when_set() {
        let out =
            with_checkin_instructions("Work", "http://127.0.0.1:8088", Some("PRJ-1"), "RUN-2");
        assert!(out.contains("/projects/PRJ-1/comments"));
        assert!(out.contains("RUN-2"));
        let solo = with_checkin_instructions("Solo", "http://127.0.0.1:8088", None, "RUN-1");
        assert!(solo.starts_with("Solo"));
        assert!(solo.contains("flag_error"));
        assert!(solo.contains("http://127.0.0.1:8088/mcp"));
    }
}
