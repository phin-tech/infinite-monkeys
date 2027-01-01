//! Stdio-to-Unix-socket MCP proxy (`monkeys mcp-proxy --socket <path>`).
//!
//! Keeps coding agents credential-free and offline: `monkeys worker` owns the
//! outbound HTTPS connection + bearer token to `<server>/mcp`, and exposes a
//! per-run `0600` Unix domain socket that agents talk to via stdio MCP.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

/// Read timeout for proxied MCP requests (must exceed `wait_for_event`'s 60s maximum).
const MCP_PROXY_READ_TIMEOUT: Duration = Duration::from_secs(75);

use anyhow::{Context, Result, bail};
use serde_json::Value;

/// Active per-run Unix socket forwarding MCP JSON-RPC requests to `<server>/mcp`.
pub struct RunMcpSocket {
    path: PathBuf,
    stop: Arc<AtomicBool>,
}

impl RunMcpSocket {
    /// Path to the per-run Unix domain socket.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for RunMcpSocket {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = std::fs::remove_file(&self.path);
    }
}

fn forward_to_server(mcp_url: &str, token: Option<&str>, request_line: &str) -> Option<String> {
    let payload: Value = serde_json::from_str(request_line).ok()?;
    let is_notification = payload.get("id").is_none();

    let mut req = ureq::post(mcp_url).header("Content-Type", "application/json");
    if let Some(tok) = token.filter(|t| !t.trim().is_empty()) {
        req = req.header("Authorization", &format!("Bearer {}", tok.trim()));
    }

    match req.send(request_line) {
        Ok(mut resp) => {
            if is_notification {
                return None;
            }
            let text = resp.body_mut().read_to_string().ok()?;
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Err(err) => {
            if is_notification {
                return None;
            }
            let id = payload.get("id").cloned().unwrap_or(Value::Null);
            let reply = serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32000,
                    "message": format!("MCP proxy forward failed: {err}")
                }
            });
            Some(reply.to_string())
        }
    }
}

/// Bind a `0600` per-run Unix domain socket that proxies MCP requests to `server_url/mcp`.
pub fn spawn_run_socket(
    socket_path: &Path,
    server_url: &str,
    token: Option<&str>,
) -> Result<RunMcpSocket> {
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _ = std::fs::remove_file(socket_path);

    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("bind MCP socket {}", socket_path.display()))?;
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let mcp_url = format!("{}/mcp", server_url.trim_end_matches('/'));
    let token_owned = token.map(ToOwned::to_owned);

    thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let url = mcp_url.clone();
                    let tok = token_owned.clone();
                    thread::spawn(move || {
                        // On macOS/BSD, accepted UnixStreams inherit non-blocking mode from the listener.
                        // Switch back to blocking so large MCP responses (>8KB socket buffer) are never truncated.
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(MCP_PROXY_READ_TIMEOUT));
                        let mut reader = BufReader::new(match stream.try_clone() {
                            Ok(s) => s,
                            Err(_) => return,
                        });
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            return;
                        }
                        if let Some(reply) = forward_to_server(&url, tok.as_deref(), trimmed) {
                            let mut writer = stream;
                            let _ = writeln!(writer, "{reply}");
                            let _ = writer.flush();
                        }
                    });
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(25));
                }
                Err(_) => break,
            }
        }
    });

    Ok(RunMcpSocket {
        path: socket_path.to_path_buf(),
        stop,
    })
}

/// Pure stdio <-> Unix socket MCP relay (`monkeys mcp-proxy --socket <path>`).
pub fn run_stdio_proxy(socket_path: &Path) -> Result<()> {
    if !socket_path.exists() {
        bail!("MCP socket does not exist: {}", socket_path.display());
    }
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    for line_res in stdin.lock().lines() {
        let line = line_res?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut stream = UnixStream::connect(socket_path)
            .with_context(|| format!("connect MCP socket {}", socket_path.display()))?;
        let _ = stream.set_read_timeout(Some(MCP_PROXY_READ_TIMEOUT));
        writeln!(stream, "{trimmed}")?;
        stream.flush()?;

        let mut resp = String::new();
        let mut reader = BufReader::new(stream);
        if reader.read_line(&mut resp).unwrap_or(0) > 0 && !resp.trim().is_empty() {
            writeln!(out, "{}", resp.trim_end())?;
            out.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_http::{Header, Response, Server};

    #[test]
    fn socket_proxy_forwards_json_rpc_to_server_mcp() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap();
        let handle = thread::spawn(move || {
            let mut req = server.recv().unwrap();
            let auth = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("Authorization"))
                .map(|h| h.value.as_str().to_string());
            assert_eq!(auth.as_deref(), Some("Bearer imk_test_token"));
            let mut body = String::new();
            req.as_reader().read_to_string(&mut body).unwrap();
            assert!(body.contains("tools/list"));
            let ct = Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
            let resp = Response::from_string(r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#)
                .with_header(ct);
            req.respond(resp).unwrap();
        });

        let sock_path = PathBuf::from(format!(
            "/tmp/imk-{}.sock",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        let _sock = spawn_run_socket(
            &sock_path,
            &format!("http://{addr}"),
            Some("imk_test_token"),
        )
        .unwrap();

        let mut stream = UnixStream::connect(&sock_path).unwrap();
        writeln!(
            stream,
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list"}}"#
        )
        .unwrap();
        stream.flush().unwrap();
        let mut resp = String::new();
        BufReader::new(stream).read_line(&mut resp).unwrap();
        assert!(resp.contains(r#""tools":[]"#));

        handle.join().unwrap();
    }
}
