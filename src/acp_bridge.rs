//! Loopback-only HTTP-to-stdio ACP bridge (`monkeys acp-bridge`).
//!
//! Runs as a standalone helper process (never inside `monkeys serve`) so browser
//! clients can connect to local ACP coding agents using the exact same JSON
//! contract as the Tauri desktop shell.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

const MAX_EVENTS: usize = 400;
const ACP_PROTOCOL_VERSION: u64 = 1;

#[derive(Debug, Clone, Serialize)]
struct AcpEventItem {
    seq: u64,
    kind: String,
    payload: Value,
}

#[derive(Debug, Clone, Serialize)]
struct AcpStatusSnapshot {
    running: bool,
    connected: bool,
    pid: Option<u32>,
    session_id: Option<String>,
    profile_id: Option<String>,
    agent_bin: Option<String>,
    cwd: Option<String>,
    last_error: Option<String>,
    next_seq: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct AcpStartRequest {
    bin: String,
    #[serde(default)]
    args: Vec<String>,
    cwd: String,
    mcp_url: String,
    #[serde(default)]
    mcp_token: Option<String>,
    #[serde(default)]
    profile_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct AcpPromptRequest {
    text: String,
    #[serde(default)]
    images: Vec<AcpImageAttachment>,
}

#[derive(Debug, Clone, Deserialize)]
struct AcpImageAttachment {
    mime_type: String,
    data_base64: String,
}

#[derive(Debug, Clone, Deserialize)]
struct AcpPermissionResponse {
    request_id: Value,
    #[serde(default)]
    option_id: Option<String>,
    #[serde(default)]
    cancelled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingKind {
    Initialize,
    SessionNew,
    Prompt,
}

struct AcpInner {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    pid: Option<u32>,
    connected: bool,
    session_id: Option<String>,
    profile_id: Option<String>,
    agent_bin: Option<String>,
    cwd: Option<String>,
    last_error: Option<String>,
    next_rpc_id: u64,
    pending: HashMap<u64, PendingKind>,
    next_seq: u64,
    events: VecDeque<AcpEventItem>,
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
            agent_bin: None,
            cwd: None,
            last_error: None,
            next_rpc_id: 1,
            pending: HashMap::new(),
            next_seq: 1,
            events: VecDeque::new(),
        }
    }
}

#[derive(Clone, Default)]
struct AcpState(Arc<Mutex<AcpInner>>);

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

fn push_event_locked(inner: &mut AcpInner, kind: &str, payload: Value) {
    let seq = inner.next_seq;
    inner.next_seq += 1;
    inner.events.push_back(AcpEventItem {
        seq,
        kind: kind.to_string(),
        payload,
    });
    while inner.events.len() > MAX_EVENTS {
        inner.events.pop_front();
    }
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
    if let Some(mut child) = inner.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    inner.pid = None;
}

fn augmented_path() -> String {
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
    for sys in [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/bin",
        "/bin",
        "/usr/sbin",
        "/sbin",
    ] {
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

fn send_session_new(state: &AcpState, cwd: &str, mcp_url: &str, mcp_token: Option<&str>) {
    let mut headers = Vec::new();
    if let Some(tok) = mcp_token.filter(|t| !t.trim().is_empty()) {
        headers.push(json!({
            "name": "Authorization",
            "value": format!("Bearer {}", tok.trim())
        }));
    }

    let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
    let id = inner.next_rpc_id;
    inner.next_rpc_id += 1;
    let msg = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/new",
        "params": {
            "cwd": cwd,
            "mcpServers": [
                {
                    "type": "http",
                    "name": "infinite-monkeys",
                    "url": mcp_url,
                    "headers": headers
                }
            ]
        }
    });
    inner.pending.insert(id, PendingKind::SessionNew);
    if let Some(stdin) = inner.stdin.as_mut()
        && let Err(err) = write_rpc(stdin, &msg)
    {
        inner.last_error = Some(err.clone());
        push_event_locked(&mut inner, "error", json!({ "message": err }));
    }
}

fn handle_stdout_line(
    state: &AcpState,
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
        push_event_locked(&mut inner, "log", json!({ "text": trimmed }));
        return;
    };

    if val.get("method").is_none() && val.get("id").is_some() {
        let id_num = val.get("id").and_then(Value::as_u64);
        let mut send_new_session = false;
        {
            let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
            let kind = id_num.and_then(|id| inner.pending.remove(&id));
            if let Some(err) = val.get("error") {
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("ACP error")
                    .to_string();
                inner.last_error = Some(message.clone());
                push_event_locked(&mut inner, "error", json!({ "message": message }));
                if kind == Some(PendingKind::Prompt) {
                    push_event_locked(&mut inner, "turn_end", json!({ "error": message }));
                }
            } else {
                let result = val.get("result").cloned().unwrap_or(Value::Null);
                match kind {
                    Some(PendingKind::Initialize) => {
                        push_event_locked(&mut inner, "initialized", result);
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
                        push_event_locked(
                            &mut inner,
                            "session_ready",
                            json!({ "session_id": sid }),
                        );
                    }
                    Some(PendingKind::Prompt) => {
                        push_event_locked(&mut inner, "turn_end", result);
                    }
                    None => {}
                }
            }
        }
        if send_new_session {
            send_session_new(state, cwd, mcp_url, mcp_token);
        }
        return;
    }

    if let (Some(method), Some(req_id)) = (
        val.get("method").and_then(Value::as_str),
        val.get("id").cloned(),
    ) {
        let params = val.get("params").cloned().unwrap_or(Value::Null);
        if method == "session/request_permission" {
            let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
            push_event_locked(
                &mut inner,
                "permission_request",
                json!({
                    "request_id": req_id,
                    "params": params
                }),
            );
            return;
        }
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

    if let Some(method) = val.get("method").and_then(Value::as_str) {
        let params = val.get("params").cloned().unwrap_or(Value::Null);
        let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
        if method == "session/update" {
            let update = params.get("update").cloned().unwrap_or(params);
            push_event_locked(&mut inner, "update", update);
        } else {
            push_event_locked(
                &mut inner,
                "notification",
                json!({ "method": method, "params": params }),
            );
        }
    }
}

fn start_session(state: &AcpState, req: AcpStartRequest) -> Result<AcpStatusSnapshot, String> {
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
    let init_msg = json!({
        "jsonrpc": "2.0",
        "id": init_id,
        "method": "initialize",
        "params": {
            "protocolVersion": ACP_PROTOCOL_VERSION,
            "clientCapabilities": {},
            "clientInfo": {
                "name": "infinite-monkeys-acp-bridge",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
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

    let shared_out = state.clone();
    let mcp_token_out = req.mcp_token.clone();
    if let Some(stream) = stdout {
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                handle_stdout_line(&shared_out, &line, &cwd, &mcp_url, mcp_token_out.as_deref());
            }
            let mut guard = shared_out.0.lock().unwrap_or_else(|p| p.into_inner());
            let _ = snapshot_locked(&mut guard);
            push_event_locked(&mut guard, "exited", json!({ "pid": pid }));
        });
    }

    let shared_err = state.clone();
    if let Some(stream) = stderr {
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                let mut guard = shared_err.0.lock().unwrap_or_else(|p| p.into_inner());
                push_event_locked(&mut guard, "stderr", json!({ "text": line }));
            }
        });
    }

    Ok(snap)
}

fn is_loopback_origin(origin: &str) -> bool {
    origin.starts_with("http://localhost:")
        || origin == "http://localhost"
        || origin.starts_with("http://127.0.0.1:")
        || origin == "http://127.0.0.1"
}

fn reply_json(request: Request, origin: Option<&str>, status: u16, body: &Value) {
    let payload = body.to_string();
    let mut headers = Vec::new();
    if let Ok(h) = Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]) {
        headers.push(h);
    }
    if let Some(orig) = origin.filter(|o| is_loopback_origin(o)) {
        if let Ok(h) = Header::from_bytes(&b"Access-Control-Allow-Origin"[..], orig.as_bytes()) {
            headers.push(h);
        }
        if let Ok(h) =
            Header::from_bytes(&b"Access-Control-Allow-Headers"[..], &b"Content-Type"[..])
        {
            headers.push(h);
        }
        if let Ok(h) = Header::from_bytes(
            &b"Access-Control-Allow-Methods"[..],
            &b"GET, POST, OPTIONS"[..],
        ) {
            headers.push(h);
        }
    }
    let mut response = Response::from_string(payload).with_status_code(StatusCode(status));
    for h in headers {
        response = response.with_header(h);
    }
    let _ = request.respond(response);
}

fn parse_after_seq(query: &str) -> u64 {
    for pair in query.split('&') {
        if let Some(v) = pair.strip_prefix("after_seq=")
            && let Ok(n) = v.parse::<u64>()
        {
            return n;
        }
    }
    0
}

fn read_body(request: &mut Request) -> Result<String, String> {
    let mut buf = String::new();
    request
        .as_reader()
        .read_to_string(&mut buf)
        .map_err(|e| format!("read body: {e}"))?;
    Ok(buf)
}

/// Runs the standalone loopback ACP bridge on `listen` (must be a loopback IP).
pub fn serve_bridge(listen: &str) -> anyhow::Result<()> {
    let addr: SocketAddr = listen
        .parse()
        .with_context(|| format!("invalid listen address: {listen}"))?;
    if !addr.ip().is_loopback() {
        bail!(
            "monkeys acp-bridge must bind to a loopback address (e.g. 127.0.0.1:8089), got {listen}"
        );
    }

    let server = Server::http(addr)
        .map_err(|e| anyhow::anyhow!("could not bind ACP bridge on {addr}: {e}"))?;
    let state = AcpState::default();
    eprintln!("monkeys acp-bridge listening on http://{addr}");

    for mut request in server.incoming_requests() {
        let origin = request
            .headers()
            .iter()
            .find(|h| h.field.equiv("Origin"))
            .map(|h| h.value.as_str().to_string());
        let url = request.url().to_string();
        let (path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));
        let method = request.method().clone();

        if method == Method::Options {
            reply_json(request, origin.as_deref(), 204, &json!({}));
            continue;
        }

        match (method, path) {
            (Method::Get, "/acp/status") => {
                let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
                let snap = snapshot_locked(&mut inner);
                reply_json(request, origin.as_deref(), 200, &json!(snap));
            }
            (Method::Get, "/acp/events") => {
                let since = parse_after_seq(query);
                let inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
                let out: Vec<AcpEventItem> = inner
                    .events
                    .iter()
                    .filter(|e| e.seq > since)
                    .cloned()
                    .collect();
                reply_json(request, origin.as_deref(), 200, &json!(out));
            }
            (Method::Post, "/acp/start") => {
                let parsed = read_body(&mut request).and_then(|b| {
                    serde_json::from_str::<AcpStartRequest>(&b)
                        .map_err(|e| format!("invalid start payload: {e}"))
                });
                match parsed.and_then(|req| start_session(&state, req)) {
                    Ok(snap) => reply_json(request, origin.as_deref(), 200, &json!(snap)),
                    Err(err) => {
                        reply_json(request, origin.as_deref(), 400, &json!({ "error": err }))
                    }
                }
            }
            (Method::Post, "/acp/prompt") => {
                let parsed = read_body(&mut request).and_then(|b| {
                    serde_json::from_str::<AcpPromptRequest>(&b)
                        .map_err(|e| format!("invalid prompt payload: {e}"))
                });
                let result = parsed.and_then(|req| {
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
                });
                match result {
                    Ok(()) => reply_json(request, origin.as_deref(), 200, &json!({ "ok": true })),
                    Err(err) => {
                        reply_json(request, origin.as_deref(), 400, &json!({ "error": err }))
                    }
                }
            }
            (Method::Post, "/acp/permission") => {
                let parsed = read_body(&mut request).and_then(|b| {
                    serde_json::from_str::<AcpPermissionResponse>(&b)
                        .map_err(|e| format!("invalid permission payload: {e}"))
                });
                let result = parsed.and_then(|req| {
                    let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
                    let outcome = if req.cancelled {
                        json!({ "outcome": "cancelled" })
                    } else if let Some(option_id) = req.option_id {
                        json!({ "outcome": "selected", "optionId": option_id })
                    } else {
                        json!({ "outcome": "cancelled" })
                    };
                    let reply = json!({
                        "jsonrpc": "2.0",
                        "id": req.request_id,
                        "result": { "outcome": outcome }
                    });
                    let stdin = inner
                        .stdin
                        .as_mut()
                        .ok_or_else(|| "ACP agent stdin is closed.".to_string())?;
                    write_rpc(stdin, &reply)
                });
                match result {
                    Ok(()) => reply_json(request, origin.as_deref(), 200, &json!({ "ok": true })),
                    Err(err) => {
                        reply_json(request, origin.as_deref(), 400, &json!({ "error": err }))
                    }
                }
            }
            (Method::Post, "/acp/cancel") => {
                let result = (|| -> Result<(), String> {
                    let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
                    let Some(session_id) = inner.session_id.clone() else {
                        return Ok(());
                    };
                    let msg = json!({
                        "jsonrpc": "2.0",
                        "method": "session/cancel",
                        "params": { "sessionId": session_id }
                    });
                    if let Some(stdin) = inner.stdin.as_mut() {
                        write_rpc(stdin, &msg)?;
                    }
                    Ok(())
                })();
                match result {
                    Ok(()) => reply_json(request, origin.as_deref(), 200, &json!({ "ok": true })),
                    Err(err) => {
                        reply_json(request, origin.as_deref(), 400, &json!({ "error": err }))
                    }
                }
            }
            (Method::Post, "/acp/stop") => {
                let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
                stop_locked(&mut inner);
                let snap = snapshot_locked(&mut inner);
                reply_json(request, origin.as_deref(), 200, &json!(snap));
            }
            _ => {
                reply_json(
                    request,
                    origin.as_deref(),
                    404,
                    &json!({ "error": "not found" }),
                );
            }
        }
    }

    Ok(())
}
