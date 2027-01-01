mod acp;

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

const LOCAL_LISTEN: &str = "127.0.0.1:8088";
const CONNECT_TIMEOUT: Duration = Duration::from_millis(150);
const READY_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_LOG_LINES: usize = 500;

struct WorkerInner {
    child: Option<Child>,
    pid: Option<u32>,
    max_workers: Option<u32>,
    lines: VecDeque<String>,
}

#[derive(Clone, Default)]
struct LocalWorkerState(Arc<Mutex<WorkerInner>>);

#[derive(Clone, Default)]
struct LocalServerState {
    url: Arc<Mutex<Option<String>>>,
    port: Arc<Mutex<Option<u16>>>,
}

fn port_file_path() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".config/monkeys/PORT"))
}

fn write_port_file(port: u16) {
    if let Some(path) = port_file_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, format!("{port}\n"));
    }
}

fn remove_port_file_if_matches(port: u16) {
    if let Some(path) = port_file_path()
        && let Ok(contents) = std::fs::read_to_string(&path)
        && contents.trim() == port.to_string()
    {
        let _ = std::fs::remove_file(path);
    }
}

#[tauri::command]
fn local_server_url(state: State<'_, LocalServerState>) -> Option<String> {
    state.url.lock().ok().and_then(|g| g.clone())
}

impl Default for WorkerInner {
    fn default() -> Self {
        Self {
            child: None,
            pid: None,
            max_workers: None,
            lines: VecDeque::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct WorkerStatus {
    running: bool,
    pid: Option<u32>,
    max_workers: Option<u32>,
    lines: Vec<String>,
}

fn snapshot_locked(inner: &mut WorkerInner) -> WorkerStatus {
    if let Some(child) = inner.child.as_mut()
        && let Ok(Some(_)) = child.try_wait()
    {
        inner.child = None;
        inner.pid = None;
    }
    WorkerStatus {
        running: inner.child.is_some(),
        pid: inner.pid,
        max_workers: inner.max_workers,
        lines: inner.lines.iter().cloned().collect(),
    }
}

fn push_log_line(state: &LocalWorkerState, app: &AppHandle, line: String) {
    if let Ok(mut inner) = state.0.lock() {
        inner.lines.push_back(line.clone());
        while inner.lines.len() > MAX_LOG_LINES {
            inner.lines.pop_front();
        }
    }
    let _ = app.emit("worker-log", line);
}

fn resolve_monkeys_binary() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        let local_bin = PathBuf::from(home).join(".local/bin/monkeys");
        if local_bin.is_file() {
            return local_bin;
        }
    }
    PathBuf::from("monkeys")
}

#[tauri::command]
fn local_worker_status(state: State<'_, LocalWorkerState>) -> WorkerStatus {
    let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
    snapshot_locked(&mut inner)
}

#[derive(Debug, Clone, Serialize)]
struct OAuthResult {
    token: String,
    user: Option<String>,
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_value(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(percent_decode(v));
        }
    }
    None
}

#[tauri::command]
fn desktop_oauth_login(server_url: String) -> Result<OAuthResult, String> {
    let base = server_url.trim().trim_end_matches('/');
    if !base.starts_with("http://") && !base.starts_with("https://") {
        return Err("Server URL must start with http:// or https://".to_string());
    }

    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("Could not bind local OAuth callback listener: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Could not read callback port: {e}"))?
        .port();
    let callback_url = format!("http://127.0.0.1:{port}/callback");
    let login_url = format!("{base}/login?desktop_callback={callback_url}");

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(&login_url)
            .spawn()
            .map_err(|e| format!("Could not open browser: {e}"))?;
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = &login_url;
        return Err("Browser OAuth launch is currently configured for macOS only.".to_string());
    }

    listener
        .set_nonblocking(true)
        .map_err(|e| format!("Could not configure callback listener: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut stream = loop {
        match listener.accept() {
            Ok((s, _)) => break s,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err("Timed out waiting for OAuth sign-in in browser.".to_string());
                }
                std::thread::sleep(Duration::from_millis(80));
            }
            Err(err) => return Err(format!("OAuth callback accept failed: {err}")),
        }
    };

    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = [0u8; 4096];
    let n = stream.read(&mut buf).unwrap_or(0);
    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next().unwrap_or("");
    let target = first_line.split_whitespace().nth(1).unwrap_or("");
    let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
    let token = query_value(query, "token").filter(|t| !t.trim().is_empty());
    let user = query_value(query, "user").filter(|u| !u.trim().is_empty());

    let (status, body) = if token.is_some() {
        (
            "200 OK",
            "<!doctype html><html><body style='font-family:system-ui;padding:40px'><h2>Signed in</h2><p>You can close this tab and return to Infinite Monkeys.</p></body></html>",
        )
    } else {
        (
            "400 Bad Request",
            "<!doctype html><html><body style='font-family:system-ui;padding:40px'><h2>Sign-in failed</h2><p>No token was returned. Try again in Infinite Monkeys.</p></body></html>",
        )
    };
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();

    match token {
        Some(tok) => Ok(OAuthResult { token: tok, user }),
        None => Err("OAuth callback did not include a token.".to_string()),
    }
}

#[tauri::command]
fn pick_local_folder() -> Result<Option<String>, String> {
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("osascript")
            .args([
                "-e",
                "POSIX path of (choose folder with prompt \"Select a repository folder\")",
            ])
            .output()
            .map_err(|err| format!("Could not open folder picker: {err}"))?;
        if !output.status.success() {
            return Ok(None);
        }
        let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if path.is_empty() {
            Ok(None)
        } else {
            Ok(Some(path.trim_end_matches('/').to_string()))
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("Folder picker is only available on macOS.".to_string())
    }
}

#[tauri::command]
fn clear_local_worker_logs(state: State<'_, LocalWorkerState>) {
    if let Ok(mut inner) = state.0.lock() {
        inner.lines.clear();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DesktopPrefs {
    #[serde(default)]
    auto_start_worker: bool,
    #[serde(default = "default_max_workers")]
    max_workers: u32,
}

fn default_max_workers() -> u32 {
    2
}

impl Default for DesktopPrefs {
    fn default() -> Self {
        Self {
            auto_start_worker: false,
            max_workers: default_max_workers(),
        }
    }
}

fn desktop_prefs_path(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|d| d.join("desktop-prefs.json"))
}

fn load_desktop_prefs(app: &AppHandle) -> DesktopPrefs {
    let Some(path) = desktop_prefs_path(app) else {
        return DesktopPrefs::default();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<DesktopPrefs>(&s).ok())
        .unwrap_or_default()
}

fn save_desktop_prefs(app: &AppHandle, prefs: &DesktopPrefs) -> Result<(), String> {
    let path = desktop_prefs_path(app)
        .ok_or_else(|| "Could not resolve app data directory.".to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create app data dir: {e}"))?;
    }
    let body = serde_json::to_string_pretty(prefs)
        .map_err(|e| format!("Could not serialize desktop prefs: {e}"))?;
    std::fs::write(path, body).map_err(|e| format!("Could not write desktop prefs: {e}"))
}

#[tauri::command]
fn get_desktop_prefs(app: AppHandle) -> DesktopPrefs {
    load_desktop_prefs(&app)
}

#[tauri::command]
fn set_desktop_prefs(
    app: AppHandle,
    auto_start_worker: bool,
    max_workers: Option<u32>,
) -> Result<DesktopPrefs, String> {
    let mut prefs = load_desktop_prefs(&app);
    prefs.auto_start_worker = auto_start_worker;
    if let Some(mw) = max_workers {
        prefs.max_workers = mw.max(1);
    }
    save_desktop_prefs(&app, &prefs)?;
    Ok(prefs)
}

fn spawn_local_worker(
    app: &AppHandle,
    state: &LocalWorkerState,
    server_url: Option<String>,
    max_workers: Option<u32>,
) -> Result<WorkerStatus, String> {
    let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
    let snap = snapshot_locked(&mut inner);
    if snap.running {
        return Ok(snap);
    }

    let url = server_url
        .map(|s| s.trim().to_string())
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
        .unwrap_or_else(|| format!("http://{LOCAL_LISTEN}"));
    let max_w = max_workers.unwrap_or(2).max(1);
    let bin = resolve_monkeys_binary();
    let worker_cwd = app
        .path()
        .app_data_dir()
        .ok()
        .or_else(|| std::env::var("HOME").ok().map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&worker_cwd);

    let mut child = Command::new(&bin)
        .current_dir(&worker_cwd)
        .env("PATH", acp::augmented_path())
        .args([
            "worker",
            "--url",
            &url,
            "--max-workers",
            &max_w.to_string(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("Could not start {}: {err}", bin.display()))?;

    let pid = child.id();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    inner.child = Some(child);
    inner.pid = Some(pid);
    inner.max_workers = Some(max_w);
    inner.lines.push_back(format!(
        "[desktop] started {} worker --url {url} --max-workers {max_w} (pid {pid})",
        bin.display()
    ));
    let out = snapshot_locked(&mut inner);
    drop(inner);

    let shared_out = state.clone();
    let app_out = app.clone();
    if let Some(stream) = stdout {
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                push_log_line(&shared_out, &app_out, line);
            }
        });
    }

    let shared_err = state.clone();
    let app_err = app.clone();
    if let Some(stream) = stderr {
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                push_log_line(&shared_err, &app_err, line);
            }
            if let Ok(mut guard) = shared_err.0.lock() {
                let s = snapshot_locked(&mut guard);
                let _ = app_err.emit("worker-status", s);
            }
        });
    }

    let _ = app.emit("worker-status", &out);
    Ok(out)
}

#[tauri::command]
fn start_local_worker(
    app: AppHandle,
    state: State<'_, LocalWorkerState>,
    server_url: Option<String>,
    max_workers: Option<u32>,
) -> Result<WorkerStatus, String> {
    spawn_local_worker(&app, state.inner(), server_url, max_workers)
}

#[tauri::command]
fn stop_local_worker(
    app: AppHandle,
    state: State<'_, LocalWorkerState>,
) -> Result<WorkerStatus, String> {
    let mut inner = state.0.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(mut child) = inner.child.take() {
        let _ = child.kill();
        let _ = child.wait();
        inner.pid = None;
        inner
            .lines
            .push_back("[desktop] stopped local worker".to_string());
    }
    let out = snapshot_locked(&mut inner);
    drop(inner);
    let _ = app.emit("worker-status", &out);
    Ok(out)
}

fn server_listening(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).is_ok()
}

fn ensure_local_server(app: &tauri::App) {
    let data_dir = match app.path().app_data_dir() {
        Ok(dir) => dir,
        Err(error) => {
            eprintln!("could not resolve app data directory: {error}");
            return;
        }
    };
    if let Err(error) = std::fs::create_dir_all(&data_dir) {
        eprintln!(
            "could not create app data directory {}: {error}",
            data_dir.display()
        );
        return;
    }

    // Always bind a fresh free loopback port so the desktop app never collides with
    // or accidentally reuses a stale external `monkeys serve` on 8088.
    let port = match TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()) {
        Ok(addr) => addr.port(),
        Err(error) => {
            eprintln!("could not allocate local server port: {error}");
            return;
        }
    };
    let listen = format!("127.0.0.1:{port}");
    let Ok(addr) = listen.parse::<SocketAddr>() else {
        eprintln!("invalid embedded server address: {listen}");
        return;
    };
    let url = format!("http://{listen}");

    if let Some(state) = app.try_state::<LocalServerState>() {
        if let Ok(mut g) = state.url.lock() {
            *g = Some(url.clone());
        }
        if let Ok(mut g) = state.port.lock() {
            *g = Some(port);
        }
    }
    write_port_file(port);

    let db_path = data_dir.join("monkeys.sqlite");
    std::thread::spawn(move || {
        if let Err(error) = infinite_monkeys::serve_local(&db_path, &listen) {
            eprintln!("embedded infinite-monkeys server exited: {error}");
        }
    });

    let deadline = Instant::now() + READY_TIMEOUT;
    while Instant::now() < deadline {
        if server_listening(addr) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let worker_state = LocalWorkerState::default();
    let cleanup_state = worker_state.clone();
    let server_state = LocalServerState::default();
    let server_cleanup = server_state.clone();
    let acp_state = acp::AcpState::default();
    let acp_cleanup_state = acp_state.clone();
    tauri::Builder::default()
        .manage(worker_state)
        .manage(server_state)
        .manage(acp_state)
        .invoke_handler(tauri::generate_handler![
            local_server_url,
            local_worker_status,
            start_local_worker,
            stop_local_worker,
            clear_local_worker_logs,
            get_desktop_prefs,
            set_desktop_prefs,
            pick_local_folder,
            desktop_oauth_login,
            acp::acp_session_status,
            acp::acp_read_events,
            acp::acp_start_session,
            acp::acp_send_prompt,
            acp::acp_respond_permission,
            acp::acp_cancel,
            acp::acp_stop_session
        ])
        .setup(|app| {
            ensure_local_server(app);
            let handle = app.handle();
            let prefs = load_desktop_prefs(handle);
            if prefs.auto_start_worker
                && let Some(worker_state) = app.try_state::<LocalWorkerState>()
            {
                let server_url = app
                    .try_state::<LocalServerState>()
                    .and_then(|s| s.url.lock().ok().and_then(|g| g.clone()));
                if let Err(err) = spawn_local_worker(
                    handle,
                    worker_state.inner(),
                    server_url,
                    Some(prefs.max_workers),
                ) {
                    eprintln!("auto-start local worker failed: {err}");
                }
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(move |_app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                acp_cleanup_state.shutdown();
                if let Ok(mut port_guard) = server_cleanup.port.lock()
                    && let Some(port) = port_guard.take()
                {
                    remove_port_file_if_matches(port);
                }
                if let Ok(mut inner) = cleanup_state.0.lock()
                    && let Some(mut child) = inner.child.take()
                {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        });
}
