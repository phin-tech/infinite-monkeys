mod acp;

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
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

#[tauri::command]
fn start_local_worker(
    app: AppHandle,
    state: State<'_, LocalWorkerState>,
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

    let mut child = Command::new(&bin)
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

    let shared_out = state.inner().clone();
    let app_out = app.clone();
    if let Some(stream) = stdout {
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                push_log_line(&shared_out, &app_out, line);
            }
        });
    }

    let shared_err = state.inner().clone();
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
    let Ok(addr) = LOCAL_LISTEN.parse::<SocketAddr>() else {
        eprintln!("invalid embedded server address: {LOCAL_LISTEN}");
        return;
    };
    if server_listening(addr) {
        return;
    }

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
    let db_path = data_dir.join("monkeys.sqlite");
    std::thread::spawn(move || {
        if let Err(error) = infinite_monkeys::serve_local(&db_path, LOCAL_LISTEN) {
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
    let acp_state = acp::AcpState::default();
    let acp_cleanup_state = acp_state.clone();
    tauri::Builder::default()
        .manage(worker_state)
        .manage(acp_state)
        .invoke_handler(tauri::generate_handler![
            local_worker_status,
            start_local_worker,
            stop_local_worker,
            clear_local_worker_logs,
            pick_local_folder,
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
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(move |_app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                acp_cleanup_state.shutdown();
                if let Ok(mut inner) = cleanup_state.0.lock()
                    && let Some(mut child) = inner.child.take()
                {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        });
}
