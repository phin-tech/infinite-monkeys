//! Deterministic dummy coding/review agent for end-to-end integration tests.
//!
//! Talks strictly through `monkeys mcp-proxy --socket $MONKEYS_MCP_SOCKET` over stdio
//! so integration tests prove offline credential-free agent isolation end-to-end.

use serde_json::{Value, json};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread;
use std::time::Duration;

#[derive(Default)]
struct Args {
    model: String,
    prompt: String,
    mcp_bin: Option<PathBuf>,
    state_dir: Option<PathBuf>,
    raw: Vec<String>,
}

fn parse_args() -> Args {
    let raw: Vec<String> = env::args().collect();
    let mut args = Args {
        raw: raw.clone(),
        ..Args::default()
    };
    let mut i = 1;
    while i < raw.len() {
        match raw[i].as_str() {
            "--model" if i + 1 < raw.len() => {
                args.model = raw[i + 1].clone();
                i += 2;
            }
            "--prompt" if i + 1 < raw.len() => {
                args.prompt = raw[i + 1].clone();
                i += 2;
            }
            "--mcp-bin" if i + 1 < raw.len() => {
                args.mcp_bin = Some(PathBuf::from(&raw[i + 1]));
                i += 2;
            }
            "--state-dir" if i + 1 < raw.len() => {
                args.state_dir = Some(PathBuf::from(&raw[i + 1]));
                i += 2;
            }
            _ => i += 1,
        }
    }
    args
}

struct McpProxyClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl McpProxyClient {
    fn spawn(mcp_bin: &Path, socket_path: &str) -> Result<Self, String> {
        let mut child = Command::new(mcp_bin)
            .args(["mcp-proxy", "--socket", socket_path])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("failed to spawn mcp-proxy: {e}"))?;
        let stdin = child.stdin.take().ok_or("mcp-proxy missing stdin")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("mcp-proxy missing stdout")?);
        let mut client = Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        let _ = client.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "monkeys-dummy-agent", "version": "0.1.0" }
            }),
        )?;
        Ok(client)
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let line = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
        writeln!(self.stdin, "{line}").map_err(|e| format!("mcp-proxy write failed: {e}"))?;
        self.stdin
            .flush()
            .map_err(|e| format!("mcp-proxy flush failed: {e}"))?;

        let mut resp_line = String::new();
        let n = self
            .stdout
            .read_line(&mut resp_line)
            .map_err(|e| format!("mcp-proxy read failed: {e}"))?;
        if n == 0 {
            return Err("mcp-proxy closed stdout".to_string());
        }
        let resp: Value =
            serde_json::from_str(&resp_line).map_err(|e| format!("bad mcp-proxy JSON: {e}"))?;
        if let Some(err) = resp.get("error") {
            return Err(format!("mcp-proxy error: {err}"));
        }
        Ok(resp.get("result").cloned().unwrap_or(Value::Null))
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Result<Value, String> {
        let result = self.request(
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments,
            }),
        )?;
        if result.get("isError").and_then(Value::as_bool) == Some(true) {
            return Err(format!("tool {name} returned error: {result}"));
        }
        let text = result
            .get("content")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|item| item.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("{}");
        Ok(serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string())))
    }
}

impl Drop for McpProxyClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn next_counter(state_dir: &Path, key: &str) -> u64 {
    let path = state_dir.join(format!("{key}.count"));
    let current = fs::read_to_string(&path)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let next = current + 1;
    let _ = fs::write(&path, next.to_string());
    next
}

fn git_commit_file(rel_path: &str, content: &str, message: &str) -> Result<(), String> {
    let path = PathBuf::from(rel_path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
    }
    fs::write(&path, content).map_err(|e| format!("write {rel_path} failed: {e}"))?;
    let status = Command::new("git")
        .args(["add", rel_path])
        .status()
        .map_err(|e| format!("git add failed: {e}"))?;
    if !status.success() {
        return Err(format!("git add exited with {status}"));
    }
    let status = Command::new("git")
        .args([
            "-c",
            "user.name=Dummy Agent",
            "-c",
            "user.email=dummy@example.invalid",
            "commit",
            "-m",
            message,
        ])
        .status()
        .map_err(|e| format!("git commit failed: {e}"))?;
    if !status.success() {
        return Err(format!("git commit exited with {status}"));
    }
    Ok(())
}

fn extract_project_id(prompt: &str) -> Option<String> {
    prompt
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .find(|tok| tok.starts_with("PRJ-") && tok.len() >= 8)
        .map(str::to_string)
}

fn main() {
    if let Err(err) = run() {
        eprintln!("{err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args = parse_args();
    let run_id = env::var("MONKEYS_RUN_ID").unwrap_or_default();
    let project_id = env::var("MONKEYS_PROJECT_ID")
        .ok()
        .filter(|s| !s.is_empty());
    let branch = env::var("MONKEYS_BRANCH").ok().filter(|s| !s.is_empty());
    let socket =
        env::var("MONKEYS_MCP_SOCKET").map_err(|_| "MONKEYS_MCP_SOCKET is not set".to_string())?;
    let has_bearer_token = env::var("MONKEYS_TOKEN").is_ok_and(|v| !v.is_empty())
        || env::vars().any(|(_, v)| v.starts_with("imk_"));
    if has_bearer_token {
        return Err("security violation: bearer token leaked into agent env".to_string());
    }

    let state_dir = args
        .state_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("/tmp/imk-dummy-state"));
    let _ = fs::create_dir_all(&state_dir);

    let cwd = env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let invocation = json!({
        "run_id": run_id,
        "project_id": project_id,
        "branch": branch,
        "model": args.model,
        "cwd": cwd,
        "argv": args.raw,
        "has_bearer_token": has_bearer_token,
    });
    if !run_id.is_empty() {
        let _ = fs::write(
            state_dir.join(format!("{run_id}.invocation.json")),
            serde_json::to_string_pretty(&invocation).unwrap_or_default(),
        );
    }

    let mcp_bin = args
        .mcp_bin
        .clone()
        .unwrap_or_else(|| PathBuf::from("monkeys"));
    let mut mcp = McpProxyClient::spawn(&mcp_bin, &socket)?;

    match args.model.as_str() {
        "builder" => {
            let proj = project_id
                .clone()
                .ok_or("builder dummy requires MONKEYS_PROJECT_ID")?;
            let key = branch
                .as_deref()
                .map(|b| b.replace('/', "_"))
                .unwrap_or_else(|| proj.clone());
            let attempt = next_counter(&state_dir, &format!("{key}.build"));
            let rel = format!("artifacts/{key}-attempt-{attempt}.txt");
            git_commit_file(
                &rel,
                &format!("Built {proj} ({key}) attempt {attempt} in {run_id}\n"),
                &format!("dummy: implement {proj} (attempt {attempt})"),
            )?;

            let shown = mcp.call_tool("show_project", json!({ "project": proj }))?;
            let spec_version = shown
                .get("project")
                .and_then(|p| p.get("spec_version"))
                .and_then(Value::as_i64)
                .unwrap_or(1);
            let _ = mcp.call_tool(
                "comment_plan",
                json!({
                    "project": proj,
                    "run_id": run_id,
                    "body": format!("Implemented {proj} spec v{spec_version} (attempt {attempt})")
                }),
            )?;

            let _ = mcp.call_tool(
                "finish_run",
                json!({
                    "run_id": run_id,
                    "outcome": "done",
                    "comment": format!("Implemented {proj} attempt {attempt}"),
                    "usage": {
                        "model": "dummy-builder",
                        "input_tokens": 120,
                        "output_tokens": 45,
                        "cost_usd": 0.01
                    }
                }),
            )?;
            Ok(())
        }
        "code-reviewer-rework" => {
            let proj = project_id
                .clone()
                .ok_or("code-reviewer-rework dummy requires MONKEYS_PROJECT_ID")?;
            let attempt = next_counter(&state_dir, &format!("{proj}.review"));
            if attempt == 1 {
                let _ = mcp.call_tool(
                    "finish_run",
                    json!({
                        "run_id": run_id,
                        "outcome": "changes_requested",
                        "comment": "Attempt 1: add edge-case guard",
                        "usage": {
                            "model": "dummy-reviewer",
                            "input_tokens": 80,
                            "output_tokens": 25,
                            "cost_usd": 0.005
                        }
                    }),
                )?;
            } else {
                let _ = mcp.call_tool(
                    "finish_run",
                    json!({
                        "run_id": run_id,
                        "outcome": "approved",
                        "comment": format!("Attempt {attempt}: LGTM"),
                        "usage": {
                            "model": "dummy-reviewer",
                            "input_tokens": 70,
                            "output_tokens": 15,
                            "cost_usd": 0.004
                        }
                    }),
                )?;
            }
            Ok(())
        }
        "whole-spec" => {
            let proj_id = project_id
                .clone()
                .or_else(|| extract_project_id(&args.prompt))
                .ok_or("whole-spec dummy could not determine PRJ-... id")?;
            git_commit_file(
                "artifacts/whole-spec.txt",
                &format!("Built entire spec {proj_id} in {run_id}\n"),
                &format!("dummy: whole-spec build for {proj_id}"),
            )?;
            let _ = mcp.call_tool("show_project", json!({ "project": proj_id }))?;
            let _ = mcp.call_tool(
                "finish_run",
                json!({
                    "run_id": run_id,
                    "outcome": "done",
                    "comment": format!("Built whole spec for {proj_id}")
                }),
            )?;
            Ok(())
        }
        "flag-warning" => {
            let _ = mcp.call_tool(
                "flag_error",
                json!({
                    "severity": "warning",
                    "message": "Non-fatal lint warning",
                    "project": project_id,
                    "run_id": run_id,
                    "fail_run": false
                }),
            )?;
            let _ = mcp.call_tool(
                "finish_run",
                json!({
                    "run_id": run_id,
                    "outcome": "done",
                    "comment": "Completed with warning"
                }),
            )?;
            Ok(())
        }
        "flag-fail" => {
            let _ = mcp.call_tool(
                "flag_error",
                json!({
                    "severity": "error",
                    "message": "Missing required fixture",
                    "project": project_id,
                    "run_id": run_id,
                    "fail_run": true
                }),
            )?;
            std::process::exit(1);
        }
        "crash" => {
            eprintln!("fatal dummy crash sentinel");
            std::process::exit(42);
        }
        "sleep" => {
            if !run_id.is_empty() {
                let _ = fs::write(
                    state_dir.join(format!("{run_id}.started")),
                    std::process::id().to_string(),
                );
            }
            thread::sleep(Duration::from_secs(20));
            Ok(())
        }
        other => Err(format!("unknown dummy model scenario: {other}")),
    }
}
