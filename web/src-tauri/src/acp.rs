use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};

use agent_client_protocol_schema::v1::{
    CancelNotification, ClientCapabilities, EnvVariable, HttpHeader, Implementation,
    InitializeRequest, McpServer, McpServerHttp, McpServerStdio, NewSessionRequest,
    RequestPermissionOutcome, RequestPermissionResponse, SelectedPermissionOutcome,
};
use agent_client_protocol_schema::ProtocolVersion;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, State};

const MAX_EVENTS: usize = 400;

#[derive(Debug, Clone, Serialize)]
pub struct AcpEventItem {
    pub seq: u64,
    pub kind: String,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct AcpStatusSnapshot {
    pub running: bool,
    pub connected: bool,
    pub pid: Option<u32>,
    pub session_id: Option<String>,
    pub profile_id: Option<String>,
    pub agent_bin: Option<String>,
    pub cwd: Option<String>,
    pub last_error: Option<String>,
    pub next_seq: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AcpStartRequest {
    pub bin: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub cwd: String,
    pub mcp_url: String,
    #[serde(default)]
    pub mcp_token: Option<String>,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AcpPromptRequest {
    pub text: String,
    #[serde(default)]
    pub images: Vec<AcpImageAttachment>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AcpImageAttachment {
    pub mime_type: String,
    pub data_base64: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AcpPermissionResponse {
    pub request_id: Value,
    #[serde(default)]
    pub option_id: Option<String>,
    #[serde(default)]
    pub cancelled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingKind {
    Initialize,
    SessionNew,
    SetModel,
    Prompt,
}

struct AcpInner {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    pid: Option<u32>,
    connected: bool,
    session_id: Option<String>,
    profile_id: Option<String>,
    desired_model: Option<String>,
    agent_bin: Option<String>,
    cwd: Option<String>,
    last_error: Option<String>,
    next_rpc_id: u64,
    pending: HashMap<u64, PendingKind>,
    next_seq: u64,
    events: VecDeque<AcpEventItem>,
    mcp_socket: Option<infinite_monkeys::RunMcpSocket>,
}

impl Default for AcpInner {
    fn default() -> Self {
        Self {
            child: None,
            stdin: None,
            pid: None,
            connected: false,
            session_id: None,
            profile_id: None,
            desired_model: None,
            agent_bin: None,
            cwd: None,
            last_error: None,
            next_rpc_id: 1,
            pending: HashMap::new(),
            next_seq: 1,
            events: VecDeque::new(),
            mcp_socket: None,
        }
    }
}

#[derive(Clone, Default)]
pub struct AcpState(Arc<Mutex<AcpInner>>);

impl AcpState {
    pub fn shutdown(&self) {
        let mut inner = self.0.lock().unwrap_or_else(|p| p.into_inner());
        stop_locked(&mut inner);
    }
}

fn snapshot_locked(inner: &mut AcpInner) -> AcpStatusSnapshot {
    if let Some(child) = inner.child.as_mut()
        && let Ok(Some(_)) = child.try_wait()
    {
        inner.child = None;
        inner.stdin = None;
        inner.pid = None;
        inner.connected = false;
        inner.session_id = None;
    }
    AcpStatusSnapshot {
        running: inner.child.is_some(),
        connected: inner.connected,
        pid: inner.pid,
        session_id: inner.session_id.clone(),
        profile_id: inner.profile_id.clone(),
        agent_bin: inner.agent_bin.clone(),
        cwd: inner.cwd.clone(),
        last_error: inner.last_error.clone(),
        next_seq: inner.next_seq,
    }
}

fn push_event_locked(inner: &mut AcpInner, app: &AppHandle, kind: &str, payload: Value) {
    let seq = inner.next_seq;
    inner.next_seq += 1;
    let item = AcpEventItem {
        seq,
        kind: kind.to_string(),
        payload,
    };
    inner.events.push_back(item.clone());
    while inner.events.len() > MAX_EVENTS {
        inner.events.pop_front();
    }
    let _ = app.emit("acp-event", item);
}

fn write_rpc(stdin: &mut ChildStdin, msg: &Value) -> Result<(), String> {
    let mut line = serde_json::to_vec(msg).map_err(|e| format!("serialize rpc: {e}"))?;
    line.push(b'\n');
    stdin
        .write_all(&line)
        .and_then(|()| stdin.flush())
        .map_err(|e| format!("write to ACP agent stdin: {e}"))
}

fn stop_locked(inner: &mut AcpInner) {
    inner.stdin = None;
    inner.connected = false;
    inner.session_id = None;
    inner.pending.clear();
    inner.mcp_socket = None;
    if let Some(mut child) = inner.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    inner.pid = None;
}

fn send_session_new(
    state: &AcpState,
    app: &AppHandle,
    cwd: &str,
    mcp_url: &str,
    mcp_token: Option<&str>,
) {
    let base_url = mcp_url.trim_end_matches("/mcp");
    let monkeys_bin = resolve_agent_bin("monkeys", &augmented_path());
    let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
    let pid = inner.pid.unwrap_or(0);
    let sock_path = PathBuf::from(format!("/tmp/imk-acp-{pid}.sock"));
    let mcp_server = if monkeys_bin.is_file()
        && let Ok(sock) = infinite_monkeys::spawn_run_socket(&sock_path, base_url, mcp_token)
    {
        let cmd = McpServerStdio::new("infinite-monkeys", monkeys_bin)
            .args(vec![
                "mcp-proxy".to_string(),
                "--socket".to_string(),
                sock_path.to_string_lossy().into_owned(),
            ])
            .env(Vec::<EnvVariable>::new());
        inner.mcp_socket = Some(sock);
        McpServer::Stdio(cmd)
    } else {
        let mut headers = Vec::new();
        if let Some(tok) = mcp_token.filter(|t| !t.trim().is_empty()) {
            headers.push(HttpHeader::new("Authorization", format!("Bearer {}", tok.trim())));
        }
        McpServer::Http(McpServerHttp::new("infinite-monkeys", mcp_url).headers(headers))
    };
    let params = NewSessionRequest::new(PathBuf::from(cwd)).mcp_servers(vec![mcp_server]);

    let id = inner.next_rpc_id;
    inner.next_rpc_id += 1;
    let msg = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/new",
        "params": params
    });
    inner.pending.insert(id, PendingKind::SessionNew);
    if let Some(stdin) = inner.stdin.as_mut() {
        if let Err(err) = write_rpc(stdin, &msg) {
            inner.last_error = Some(err.clone());
            push_event_locked(&mut inner, app, "error", json!({ "message": err }));
        }
    }
}

fn handle_stdout_line(
    state: &AcpState,
    app: &AppHandle,
    line: &str,
    cwd: &str,
    mcp_url: &str,
    mcp_token: Option<&str>,
) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
        push_event_locked(&mut inner, app, "log", json!({ "text": trimmed }));
        return;
    };

    // 1. Response to a client-initiated JSON-RPC request.
    if val.get("method").is_none() && val.get("id").is_some() {
        let id_num = val.get("id").and_then(Value::as_u64);
        let mut send_new_session = false;
        let mut status_opt = None;
        {
            let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
            let kind = id_num.and_then(|id| inner.pending.remove(&id));
            if let Some(err) = val.get("error") {
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("ACP error")
                    .to_string();
                if kind == Some(PendingKind::SetModel) {
                    push_event_locked(
                        &mut inner,
                        app,
                        "log",
                        json!({ "text": format!("ACP session/set_model ignored: {message}") }),
                    );
                } else {
                    inner.last_error = Some(message.clone());
                    push_event_locked(&mut inner, app, "error", json!({ "message": message }));
                    if kind == Some(PendingKind::Prompt) {
                        push_event_locked(&mut inner, app, "turn_end", json!({ "error": message }));
                    }
                }
            } else {
                let result = val.get("result").cloned().unwrap_or(Value::Null);
                match kind {
                    Some(PendingKind::Initialize) => {
                        push_event_locked(&mut inner, app, "initialized", result);
                        send_new_session = true;
                    }
                    Some(PendingKind::SessionNew) => {
                        let sid = result
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned);
                        inner.session_id = sid.clone();
                        inner.connected = true;
                        inner.last_error = None;
                        if let (Some(session_id), Some(model_id)) =
                            (sid.as_deref(), inner.desired_model.clone())
                        {
                            let id = inner.next_rpc_id;
                            inner.next_rpc_id += 1;
                            let msg = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "method": "session/set_model",
                                "params": {
                                    "sessionId": session_id,
                                    "modelId": model_id
                                }
                            });
                            inner.pending.insert(id, PendingKind::SetModel);
                            if let Some(stdin) = inner.stdin.as_mut() {
                                let _ = write_rpc(stdin, &msg);
                            }
                        }
                        push_event_locked(
                            &mut inner,
                            app,
                            "session_ready",
                            json!({ "session_id": sid }),
                        );
                        status_opt = Some(snapshot_locked(&mut inner));
                    }
                    Some(PendingKind::SetModel) => {}
                    Some(PendingKind::Prompt) => {
                        push_event_locked(&mut inner, app, "turn_end", result);
                    }
                    None => {}
                }
            }
        }
        if let Some(snap) = status_opt {
            let _ = app.emit("acp-status", snap);
        }
        if send_new_session {
            send_session_new(state, app, cwd, mcp_url, mcp_token);
        }
        return;
    }

    // 2. Agent-initiated request (e.g. session/request_permission).
    if let (Some(method), Some(req_id)) = (
        val.get("method").and_then(Value::as_str),
        val.get("id").cloned(),
    ) {
        let params = val.get("params").cloned().unwrap_or(Value::Null);
        if method == "session/request_permission" {
            let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
            push_event_locked(
                &mut inner,
                app,
                "permission_request",
                json!({
                    "request_id": req_id,
                    "params": params
                }),
            );
            return;
        }
        // Unsupported client method -> return standard JSON-RPC method-not-found.
        let reply = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {
                "code": -32601,
                "message": format!("Unsupported ACP client method: {method}")
            }
        });
        let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(stdin) = inner.stdin.as_mut() {
            let _ = write_rpc(stdin, &reply);
        }
        return;
    }

    // 3. Notification (e.g. session/update).
    if let Some(method) = val.get("method").and_then(Value::as_str) {
        let params = val.get("params").cloned().unwrap_or(Value::Null);
        let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
        if method == "session/update" {
            let update = params.get("update").cloned().unwrap_or(params);
            push_event_locked(&mut inner, app, "update", update);
        } else {
            push_event_locked(
                &mut inner,
                app,
                "notification",
                json!({ "method": method, "params": params }),
            );
        }
    }
}

#[tauri::command]
pub fn acp_session_status(state: State<'_, AcpState>) -> AcpStatusSnapshot {
    let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
    snapshot_locked(&mut inner)
}

#[tauri::command]
pub fn acp_read_events(state: State<'_, AcpState>, after_seq: Option<u64>) -> Vec<AcpEventItem> {
    let since = after_seq.unwrap_or(0);
    let inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
    inner
        .events
        .iter()
        .filter(|e| e.seq > since)
        .cloned()
        .collect()
}

pub(crate) fn augmented_path() -> String {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(existing) = std::env::var("PATH") {
        for p in std::env::split_paths(&existing) {
            if !p.as_os_str().is_empty() && !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let h = PathBuf::from(home);
        for rel in [
            ".local/bin",
            ".bun/bin",
            ".cargo/bin",
            ".deno/bin",
            ".opencode/bin",
            "bin",
        ] {
            let p = h.join(rel);
            if !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    for sys in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
        let p = PathBuf::from(sys);
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    std::env::join_paths(dirs)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|_| std::env::var("PATH").unwrap_or_default())
}

fn resolve_agent_bin(bin: &str, path_env: &str) -> PathBuf {
    let candidate = Path::new(bin);
    if candidate.components().count() > 1 || candidate.is_absolute() {
        return candidate.to_path_buf();
    }
    for dir in std::env::split_paths(path_env) {
        let full = dir.join(bin);
        if full.is_file() {
            return full;
        }
    }
    PathBuf::from(bin)
}

#[tauri::command]
pub fn acp_start_session(
    app: AppHandle,
    state: State<'_, AcpState>,
    req: AcpStartRequest,
) -> Result<AcpStatusSnapshot, String> {
    let bin = req.bin.trim().to_string();
    if bin.is_empty() {
        return Err("Agent binary is empty. Check your agent type in Settings.".to_string());
    }
    let cwd = req.cwd.trim().to_string();
    if cwd.is_empty() || !Path::new(&cwd).is_dir() {
        return Err(format!(
            "Project repo directory does not exist: {}",
            req.cwd
        ));
    }
    let mcp_url = req.mcp_url.trim().to_string();
    if !mcp_url.starts_with("http://") && !mcp_url.starts_with("https://") {
        return Err(format!("Invalid MCP URL: {mcp_url}"));
    }

    let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
    stop_locked(&mut inner);
    inner.events.clear();
    inner.next_seq = 1;
    inner.last_error = None;
    inner.desired_model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(ToOwned::to_owned);

    let path_env = augmented_path();
    let resolved_bin = resolve_agent_bin(&bin, &path_env);

    let mut cmd = Command::new(&resolved_bin);
    cmd.args(&req.args)
        .env("PATH", &path_env)
        .current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|err| {
        format!(
            "Failed to start ACP agent `{bin}` (resolved `{}`): {err}",
            resolved_bin.display()
        )
    })?;

    let pid = child.id();
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Failed to open ACP agent stdin".to_string())?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let init_id = inner.next_rpc_id;
    inner.next_rpc_id += 1;
    let init_params = InitializeRequest::new(ProtocolVersion::V1)
        .client_capabilities(ClientCapabilities::new())
        .client_info(Implementation::new("infinite-monkeys-desktop", env!("CARGO_PKG_VERSION")));
    let init_msg = json!({
        "jsonrpc": "2.0",
        "id": init_id,
        "method": "initialize",
        "params": init_params
    });
    write_rpc(&mut stdin, &init_msg)?;
    inner.pending.insert(init_id, PendingKind::Initialize);

    inner.child = Some(child);
    inner.stdin = Some(stdin);
    inner.pid = Some(pid);
    inner.profile_id = req.profile_id.clone();
    inner.agent_bin = Some(bin);
    inner.cwd = Some(cwd.clone());
    let snap = snapshot_locked(&mut inner);
    drop(inner);

    let shared_out = state.inner().clone();
    let app_out = app.clone();
    let mcp_token_out = req.mcp_token.clone();
    if let Some(stream) = stdout {
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                handle_stdout_line(
                    &shared_out,
                    &app_out,
                    &line,
                    &cwd,
                    &mcp_url,
                    mcp_token_out.as_deref(),
                );
            }
            let mut guard = shared_out.0.lock().unwrap_or_else(|p| p.into_inner());
            let s = snapshot_locked(&mut guard);
            push_event_locked(&mut guard, &app_out, "exited", json!({ "pid": pid }));
            drop(guard);
            let _ = app_out.emit("acp-status", s);
        });
    }

    let shared_err = state.inner().clone();
    let app_err = app.clone();
    if let Some(stream) = stderr {
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                let mut guard = shared_err.0.lock().unwrap_or_else(|p| p.into_inner());
                push_event_locked(&mut guard, &app_err, "stderr", json!({ "text": line }));
            }
        });
    }

    let _ = app.emit("acp-status", &snap);
    Ok(snap)
}

#[tauri::command]
pub fn acp_send_prompt(
    state: State<'_, AcpState>,
    req: AcpPromptRequest,
) -> Result<(), String> {
    let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
    let session_id = inner
        .session_id
        .clone()
        .ok_or_else(|| "ACP session is not ready yet.".to_string())?;
    let mut content = vec![json!({ "type": "text", "text": req.text })];
    for img in &req.images {
        content.push(json!({
            "type": "image",
            "mimeType": img.mime_type,
            "data": img.data_base64
        }));
    }
    let id = inner.next_rpc_id;
    inner.next_rpc_id += 1;
    let msg = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": content
        }
    });
    let stdin = inner
        .stdin
        .as_mut()
        .ok_or_else(|| "ACP agent stdin is closed.".to_string())?;
    write_rpc(stdin, &msg)?;
    inner.pending.insert(id, PendingKind::Prompt);
    Ok(())
}

#[tauri::command]
pub fn acp_respond_permission(
    state: State<'_, AcpState>,
    req: AcpPermissionResponse,
) -> Result<(), String> {
    let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
    let outcome = if req.cancelled {
        RequestPermissionOutcome::Cancelled
    } else if let Some(option_id) = req.option_id {
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id))
    } else {
        RequestPermissionOutcome::Cancelled
    };
    let result = RequestPermissionResponse::new(outcome);
    let reply = json!({
        "jsonrpc": "2.0",
        "id": req.request_id,
        "result": result
    });
    let stdin = inner
        .stdin
        .as_mut()
        .ok_or_else(|| "ACP agent stdin is closed.".to_string())?;
    write_rpc(stdin, &reply)
}

#[tauri::command]
pub fn acp_cancel(state: State<'_, AcpState>) -> Result<(), String> {
    let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
    let Some(session_id) = inner.session_id.clone() else {
        return Ok(());
    };
    let params = CancelNotification::new(session_id);
    let msg = json!({
        "jsonrpc": "2.0",
        "method": "session/cancel",
        "params": params
    });
    if let Some(stdin) = inner.stdin.as_mut() {
        write_rpc(stdin, &msg)?;
    }
    Ok(())
}

#[tauri::command]
pub fn acp_stop_session(
    app: AppHandle,
    state: State<'_, AcpState>,
) -> Result<AcpStatusSnapshot, String> {
    let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
    stop_locked(&mut inner);
    let snap = snapshot_locked(&mut inner);
    drop(inner);
    let _ = app.emit("acp-status", &snap);
    Ok(snap)
}
