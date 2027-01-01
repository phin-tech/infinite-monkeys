//! `infinite-monkeys`: plan, schedule, and multi-agent workflow server, which agents claim Issues and Runs from over
//! HTTP, and people reach through a page after they sign in with an OpenID Connect provider.
//!
//! ```text
//! monkeys serve --db work.sqlite --listen 127.0.0.1:8080 \
//!     --public-url https://monkeys.example.test \
//!     --oidc-issuer https://auth.example.test --oidc-client-id infinite-monkeys \
//!     --oidc-client-secret-file /etc/infinite-monkeys/CLIENT_SECRET
//! monkeys serve --database-url postgres://user:pass@host/work --listen 127.0.0.1:8080
//! monkeys agent add builder --db work.sqlite     # prints the token once
//! monkeys agent revoke builder --db work.sqlite
//! ```
//!
//! Each `--oidc-*`, `--public-url`, `--db`, and `--database-url` option may instead come from the environment
//! (`MONKEYS_OIDC_ISSUER`, `MONKEYS_DB_PATH`, `MONKEYS_DATABASE_URL`, …). Without an issuer there is no
//! sign-in, and the page works with agents' tokens alone.

mod acp_bridge;
mod automation;
mod checks;
mod cli;
mod cost;
mod cron;
mod db;
mod github;
mod http;
mod log_store;
mod mcp;
mod mcp_proxy;
mod oidc;
mod onboarding;

pub use mcp_proxy::{RunMcpSocket, spawn_run_socket};
mod plan;
mod plugins;
mod state;
mod store;
mod webhooks;
mod worker;

use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use serde_json::Value;
use store::Store;

/// How often the background scheduler checks for due cron Schedules.
const SCHEDULER_INTERVAL: Duration = Duration::from_secs(15);

/// Runs the `monkeys` CLI entrypoint.
pub fn cli_main() -> anyhow::Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if cli::try_run(&arguments)? {
        return Ok(());
    }
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["serve", rest @ ..] => {
            let store = open_store(rest)?;
            let listen = option(rest, "--listen").unwrap_or_else(|_| "127.0.0.1:8080".to_string());
            let sign_in = SignIn::from_options(rest)?;
            serve(store, &listen, sign_in)
        }
        ["acp-bridge", rest @ ..] => {
            let listen = option(rest, "--listen").unwrap_or_else(|_| "127.0.0.1:8089".to_string());
            acp_bridge::serve_bridge(&listen)
        }
        ["mcp-proxy", rest @ ..] => {
            let sock = option(rest, "--socket")
                .or_else(|_| std::env::var("MONKEYS_MCP_SOCKET").map_err(anyhow::Error::from))?;
            mcp_proxy::run_stdio_proxy(Path::new(&sock))
        }
        ["demo-agent", rest @ ..] => onboarding::run_demo_agent(rest),
        ["agent", "add", name, rest @ ..] => {
            let store = open_store(rest)?;
            let token = store.add_agent(name)?;
            println!("{token}");
            eprintln!("Keep this token: the server does not keep it, only a hash of it.");
            Ok(())
        }
        ["agent", "revoke", name, rest @ ..] => {
            let store = open_store(rest)?;
            store.revoke_agent(name)?;
            eprintln!("Revoked {name}'s token.");
            Ok(())
        }
        _ => bail!("{}", cli::USAGE),
    }
}

/// Starts the embedded server on a loopback address with SQLite and no auth (for the desktop app).
pub fn serve_local(db_path: &Path, listen: &str) -> anyhow::Result<()> {
    let store = Store::open(db_path)?;
    let sign_in = SignIn {
        client: None,
        public_url: format!("http://{listen}"),
        no_auth: true,
    };
    serve(store, listen, sign_in)
}

/// Default SQLite database path when neither `--database-url` nor `--db` is specified.
const DEFAULT_DB_PATH: &str = "monkeys.sqlite";

/// Opens Postgres when `--database-url` / `MONKEYS_DATABASE_URL` is set, or SQLite via `--db` / `MONKEYS_DB_PATH`
/// (defaulting to `monkeys.sqlite`).
fn open_store(words: &[&str]) -> anyhow::Result<Store> {
    if let Some(url) = option_or_env(words, "--database-url", "MONKEYS_DATABASE_URL") {
        if url.starts_with("postgres://") || url.starts_with("postgresql://") {
            return Ok(Store::open_postgres(&url)?);
        }
        bail!("--database-url / MONKEYS_DATABASE_URL must start with postgres:// or postgresql://");
    }
    let db = option_or_env(words, "--db", "MONKEYS_DB_PATH")
        .unwrap_or_else(|| DEFAULT_DB_PATH.to_string());
    Ok(Store::open(Path::new(&db))?)
}

/// Returns `true` when `flag` is passed or `variable` is set to a truthy value (`1`, `true`, `yes`).
fn flag_or_env(words: &[&str], flag: &str, variable: &str) -> bool {
    words.contains(&flag)
        || std::env::var(variable).ok().is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        })
}

/// Returns `true` only when `listen` binds to a loopback address (`127.0.0.1`, `::1`, or `localhost`).
fn is_loopback_listen(listen: &str) -> bool {
    if let Ok(addr) = listen.parse::<std::net::SocketAddr>() {
        return addr.ip().is_loopback();
    }
    listen.rsplit_once(':').is_some_and(|(host, port)| {
        host.eq_ignore_ascii_case("localhost") && port.parse::<u16>().is_ok()
    })
}

/// The value after `flag`, which must be given.
fn option(words: &[&str], flag: &str) -> anyhow::Result<String> {
    words
        .windows(2)
        .find(|pair| pair[0] == flag)
        .map(|pair| pair[1].to_string())
        .with_context(|| format!("{flag} is required"))
}

/// The value after `flag`, or else the environment's `variable`, if either is set.
fn option_or_env(words: &[&str], flag: &str, variable: &str) -> Option<String> {
    words
        .windows(2)
        .find(|pair| pair[0] == flag)
        .map(|pair| pair[1].to_string())
        .or_else(|| {
            std::env::var(variable)
                .ok()
                .filter(|value| !value.is_empty())
        })
}

/// Where people sign in: the provider's client, the public address the browser returns to, and whether loopback
/// requests may bypass auth (`--no-auth` / `MONKEYS_NO_AUTH`).
struct SignIn {
    client: Option<oidc::Client>,
    public_url: String,
    no_auth: bool,
}

impl SignIn {
    fn from_options(words: &[&str]) -> anyhow::Result<SignIn> {
        let public_url = option_or_env(words, "--public-url", "MONKEYS_PUBLIC_URL")
            .unwrap_or_else(|| "http://127.0.0.1:8080".to_string())
            .trim_end_matches('/')
            .to_string();
        let no_auth = flag_or_env(words, "--no-auth", "MONKEYS_NO_AUTH");
        let Some(issuer) = option_or_env(words, "--oidc-issuer", "MONKEYS_OIDC_ISSUER") else {
            return Ok(SignIn {
                client: None,
                public_url,
                no_auth,
            });
        };
        if no_auth {
            return Ok(SignIn {
                client: None,
                public_url,
                no_auth: true,
            });
        }
        let client_id = option_or_env(words, "--oidc-client-id", "MONKEYS_OIDC_CLIENT_ID")
            .context("--oidc-client-id is needed with --oidc-issuer")?;
        let secret_file = option_or_env(
            words,
            "--oidc-client-secret-file",
            "MONKEYS_OIDC_CLIENT_SECRET_FILE",
        )
        .context("--oidc-client-secret-file is needed with --oidc-issuer")?;
        let secret = std::fs::read_to_string(&secret_file)
            .with_context(|| format!("could not read the client secret in {secret_file}"))?
            .trim()
            .to_string();
        let client = oidc::Client::discover(
            &issuer,
            &client_id,
            &secret,
            &format!("{public_url}/auth/callback"),
        )
        .with_context(|| format!("could not read {issuer}'s sign-in settings"))?;
        Ok(SignIn {
            client: Some(client),
            public_url,
            no_auth: false,
        })
    }

    /// Cookies are sent only over HTTPS, except when the server is only ever reached on this machine.
    fn secure(&self) -> bool {
        self.public_url.starts_with("https://")
    }
}

type Response = tiny_http::ResponseBox;
type SharedStore = Arc<(Mutex<Store>, Condvar)>;

/// Answers each request on its own thread so long-polling workers never block other HTTP traffic, while a background
/// thread wakes periodically for due cron Schedules.
fn serve(mut store: Store, listen: &str, sign_in: SignIn) -> anyhow::Result<()> {
    if sign_in.no_auth && !is_loopback_listen(listen) {
        bail!(
            "--no-auth / MONKEYS_NO_AUTH is only allowed on a loopback listen address \
             (127.0.0.1, localhost, or ::1), got {listen}"
        );
    }
    let hub = Arc::new(mcp::EventHub::new());
    let listener_hub = Arc::clone(&hub);
    store.set_event_listener(move |event| {
        listener_hub.publish(event.clone());
    });
    let shared: SharedStore = Arc::new((Mutex::new(store), Condvar::new()));
    hub.start_timer_thread(Arc::downgrade(&shared));
    let sign_in = Arc::new(sign_in);
    spawn_scheduler(Arc::clone(&shared));

    let server = tiny_http::Server::http(listen)
        .map_err(|error| anyhow::anyhow!("could not listen on {listen}: {error}"))?;
    match (&sign_in.client, sign_in.no_auth) {
        (_, true) => {
            eprintln!("infinite-monkeys listening on {listen}, with no auth (loopback only)")
        }
        (Some(_), false) => eprintln!(
            "infinite-monkeys listening on {listen}, signing people in at {}",
            sign_in.public_url
        ),
        (None, false) => eprintln!("infinite-monkeys listening on {listen}, without sign-in"),
    }
    for request in server.incoming_requests() {
        let shared = Arc::clone(&shared);
        let hub = Arc::clone(&hub);
        let sign_in = Arc::clone(&sign_in);
        std::thread::spawn(move || handle_request(request, &shared, &hub, &sign_in));
    }
    Ok(())
}

/// Origins allowed to call the API from the Tauri desktop app or local Vite dev server.
const ALLOWED_CORS_ORIGINS: &[&str] = &[
    "tauri://localhost",
    "http://tauri.localhost",
    "https://tauri.localhost",
    "http://localhost:5173",
    "http://127.0.0.1:5173",
];

fn allowed_cors_origin(origin: Option<&str>) -> Option<&'static str> {
    let origin = origin?;
    ALLOWED_CORS_ORIGINS
        .iter()
        .copied()
        .find(|allowed| *allowed == origin)
}

/// Returns whether `path` serves the embedded SPA shell rather than an API or auth route.
fn is_spa_path(path: &str) -> bool {
    path == "/" || path == "/app" || path.starts_with("/app/")
}

const LOG_MAX_LINES_PER_RUN: usize = 500;
const LOG_MAX_RUNS: usize = 50;

#[derive(Default)]
struct RunLogBuf {
    next_seq: u64,
    lines: std::collections::VecDeque<(u64, String)>,
}

struct LogHub {
    runs: std::collections::HashMap<String, RunLogBuf>,
    order: std::collections::VecDeque<String>,
    backend: Option<Box<dyn log_store::LogStore>>,
}

impl Default for LogHub {
    fn default() -> Self {
        Self {
            runs: std::collections::HashMap::new(),
            order: std::collections::VecDeque::new(),
            backend: log_store::from_env(),
        }
    }
}

impl LogHub {
    fn push(&mut self, run_id: &str, new_lines: &[String]) -> u64 {
        if !self.runs.contains_key(run_id) {
            if self.order.len() >= LOG_MAX_RUNS
                && let Some(oldest) = self.order.pop_front()
            {
                self.runs.remove(&oldest);
            }
            self.order.push_back(run_id.to_string());
        }
        let buf = self.runs.entry(run_id.to_string()).or_default();
        for text in new_lines {
            buf.next_seq += 1;
            let seq = buf.next_seq;
            if buf.lines.len() >= LOG_MAX_LINES_PER_RUN {
                buf.lines.pop_front();
            }
            buf.lines.push_back((seq, text.clone()));
        }
        let next_seq = buf.next_seq;
        if let Some(backend) = self.backend.as_ref() {
            let full: Vec<String> = buf.lines.iter().map(|(_, t)| t.clone()).collect();
            if let Err(err) = backend.append(run_id, &full, new_lines) {
                eprintln!("[logs] persist failed for {run_id}: {err}");
            }
        }
        next_seq
    }

    fn read_after(&self, run_id: &str, after_seq: u64) -> (Vec<Value>, u64) {
        if let Some(buf) = self.runs.get(run_id) {
            let items = buf
                .lines
                .iter()
                .filter(|(seq, _)| *seq > after_seq)
                .map(|(seq, text)| serde_json::json!({ "seq": seq, "text": text }))
                .collect();
            return (items, buf.next_seq);
        }
        if let Some(backend) = self.backend.as_ref() {
            match backend.read_after(run_id, after_seq) {
                Ok(res) => return res,
                Err(err) => eprintln!("[logs] backend read failed for {run_id}: {err}"),
            }
        }
        (Vec::new(), 0)
    }
}

fn log_hub() -> &'static Mutex<LogHub> {
    static HUB: std::sync::OnceLock<Mutex<LogHub>> = std::sync::OnceLock::new();
    HUB.get_or_init(|| Mutex::new(LogHub::default()))
}

const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

struct SseEventReader {
    rx: std::sync::mpsc::Receiver<Value>,
    buf: Vec<u8>,
    pos: usize,
    _guard: mcp::SseSubscriptionGuard,
}

impl std::io::Read for SseEventReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.buf.len() {
            self.buf.clear();
            self.pos = 0;
            match self.rx.recv_timeout(SSE_KEEPALIVE_INTERVAL) {
                Ok(frame) => {
                    let event_id = frame
                        .pointer("/params/event/id")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    let chunk = if event_id > 0 {
                        format!("id: {event_id}\nevent: message\ndata: {frame}\n\n")
                    } else {
                        format!("event: message\ndata: {frame}\n\n")
                    };
                    self.buf.extend_from_slice(chunk.as_bytes());
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    self.buf.extend_from_slice(b": keepalive\n\n");
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(0),
            }
        }
        let n = (self.buf.len() - self.pos).min(out.len());
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

fn handle_request(
    mut request: tiny_http::Request,
    shared: &SharedStore,
    hub: &Arc<mcp::EventHub>,
    sign_in: &SignIn,
) {
    let method = request.method().as_str().to_string();
    let url = request.url().to_string();
    let (path, query) = match url.split_once('?') {
        Some((path, query)) => (path.to_string(), query.to_string()),
        None => (url.clone(), String::new()),
    };
    let origin = header_value(&request, "Origin");
    let cors_origin = allowed_cors_origin(origin.as_deref());
    let authorization = header_value(&request, "Authorization");
    let cookie = header_value(&request, "Cookie");
    if method == "OPTIONS"
        && let Some(origin) = cors_origin
    {
        if let Err(error) = request.respond(cors_preflight(origin)) {
            eprintln!("could not answer {method} {path}: {error}");
        }
        return;
    }
    let mut body = String::new();
    if request.as_reader().read_to_string(&mut body).is_err() {
        body.clear();
    }
    let mut response = if method == "GET" && is_spa_path(&path) {
        // The page is served without a token: it holds no Issues, only the script that asks for them.
        html(http::PAGE)
    } else if method == "GET" && path == "/healthz" {
        let healthy = shared
            .0
            .lock()
            .ok()
            .is_some_and(|guard| guard.health_check().is_ok());
        if healthy {
            json(200, r#"{"ok":true}"#)
        } else {
            json(503, r#"{"ok":false}"#)
        }
    } else {
        let (store_lock, cvar) = &**shared;
        let mut locked = store_lock
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(response) = browser_route(
            &locked,
            sign_in,
            &method,
            &path,
            &query,
            cookie.as_deref(),
            now(),
        ) {
            drop(locked);
            response
        } else {
            let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
            if let ["runs", run_id, "logs"] = segments.as_slice()
                && (method == "GET" || method == "POST")
            {
                let auth = http::identify_with_mode(
                    &locked,
                    authorization.as_deref(),
                    cookie.as_deref(),
                    now(),
                    sign_in.no_auth,
                );
                drop(locked);
                let mut resp = match auth {
                    Err(reply) => json(reply.status, &reply.body.to_string()),
                    Ok(_) if method == "POST" => {
                        let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                        let mut lines: Vec<String> = parsed
                            .get("lines")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(|s| s.chars().take(2000).collect())
                                    .collect()
                            })
                            .unwrap_or_default();
                        if lines.is_empty()
                            && let Some(single) = parsed.get("line").and_then(Value::as_str)
                        {
                            lines.push(single.chars().take(2000).collect());
                        }
                        let next_seq = log_hub()
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push(run_id, &lines);
                        json(
                            200,
                            &serde_json::json!({ "next_seq": next_seq }).to_string(),
                        )
                    }
                    Ok(_) => {
                        let after_seq = query
                            .split('&')
                            .find_map(|pair| pair.strip_prefix("after="))
                            .and_then(|v| v.parse::<u64>().ok())
                            .unwrap_or(0);
                        let (lines, next_seq) = log_hub()
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .read_after(run_id, after_seq);
                        json(
                            200,
                            &serde_json::json!({
                                "run_id": run_id,
                                "lines": lines,
                                "next_seq": next_seq,
                            })
                            .to_string(),
                        )
                    }
                };
                if let Some(origin) = cors_origin {
                    resp.add_header(header("Access-Control-Allow-Origin", origin));
                    resp.add_header(header("Access-Control-Allow-Credentials", "true"));
                    resp.add_header(header("Vary", "Origin"));
                }
                if let Err(error) = request.respond(resp) {
                    eprintln!("could not answer {method} {path}: {error}");
                }
                return;
            }
            if method == "GET" && segments.as_slice() == ["plugins"] {
                let auth = http::identify_with_mode(
                    &locked,
                    authorization.as_deref(),
                    cookie.as_deref(),
                    now(),
                    sign_in.no_auth,
                );
                drop(locked);
                let mut resp = match auth {
                    Ok(_) => json(200, "[]"),
                    Err(reply) => json(reply.status, &reply.body.to_string()),
                };
                if let Some(origin) = cors_origin {
                    resp.add_header(header("Access-Control-Allow-Origin", origin));
                    resp.add_header(header("Access-Control-Allow-Credentials", "true"));
                    resp.add_header(header("Vary", "Origin"));
                }
                if let Err(error) = request.respond(resp) {
                    eprintln!("could not answer {method} {path}: {error}");
                }
                return;
            }
            if method == "GET" && segments.as_slice() == ["mcp"] {
                let auth = http::identify_with_mode(
                    &locked,
                    authorization.as_deref(),
                    cookie.as_deref(),
                    now(),
                    sign_in.no_auth,
                );
                let agent = match auth {
                    Ok((agent, _)) => agent,
                    Err(reply) => {
                        drop(locked);
                        let mut resp = json(reply.status, &reply.body.to_string());
                        if let Some(origin) = cors_origin {
                            resp.add_header(header("Access-Control-Allow-Origin", origin));
                            resp.add_header(header("Access-Control-Allow-Credentials", "true"));
                            resp.add_header(header("Vary", "Origin"));
                        }
                        if let Err(error) = request.respond(resp) {
                            eprintln!("could not answer {method} {path}: {error}");
                        }
                        return;
                    }
                };
                let sub_id_param = header_value(&request, "Mcp-Session-Id")
                    .or_else(|| http::query_param(&query, "subscription_id"))
                    .filter(|s| !s.trim().is_empty());
                let after_override = header_value(&request, "Last-Event-ID")
                    .or_else(|| http::query_param(&query, "after_event_id"))
                    .and_then(|s| s.trim().parse::<i64>().ok());

                let attached = if let Some(sub_id) = sub_id_param {
                    let Some((filter, saved_cursor)) = hub.get_subscription(&agent, &sub_id) else {
                        drop(locked);
                        let mut resp = json(404, r#"{"error":"event subscription not found"}"#);
                        if let Some(origin) = cors_origin {
                            resp.add_header(header("Access-Control-Allow-Origin", origin));
                            resp.add_header(header("Access-Control-Allow-Credentials", "true"));
                            resp.add_header(header("Vary", "Origin"));
                        }
                        if let Err(error) = request.respond(resp) {
                            eprintln!("could not answer {method} {path}: {error}");
                        }
                        return;
                    };
                    let after_id = after_override.unwrap_or(saved_cursor);
                    let replay = locked
                        .events_after(
                            after_id,
                            filter.project_id.as_deref(),
                            filter.workflow_run_id.as_deref(),
                            &filter.event_kinds,
                            100,
                        )
                        .unwrap_or_default();
                    drop(locked);
                    hub.attach_sse(&agent, &sub_id, replay)
                        .map(|(rx, guard)| (sub_id, rx, guard))
                } else {
                    let filter = mcp::EventFilter {
                        project_id: http::query_param(&query, "project_id")
                            .filter(|s| !s.trim().is_empty()),
                        workflow_run_id: http::query_param(&query, "workflow_run_id")
                            .filter(|s| !s.trim().is_empty()),
                        event_kinds: http::query_param(&query, "event_kinds")
                            .map(|raw| {
                                raw.split(',')
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default(),
                    };
                    let after_id =
                        after_override.unwrap_or_else(|| locked.latest_event_id().unwrap_or(0));
                    let replay = if after_override.is_some() {
                        locked
                            .events_after(
                                after_id,
                                filter.project_id.as_deref(),
                                filter.workflow_run_id.as_deref(),
                                &filter.event_kinds,
                                100,
                            )
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    drop(locked);
                    Some(hub.attach_ephemeral_sse(&agent, filter, after_id, replay))
                };

                let Some((session_id, rx, guard)) = attached else {
                    let resp = json(404, r#"{"error":"event subscription not found"}"#);
                    if let Err(error) = request.respond(resp) {
                        eprintln!("could not answer {method} {path}: {error}");
                    }
                    return;
                };
                let reader = SseEventReader {
                    rx,
                    buf: b": connected\n\n".to_vec(),
                    pos: 0,
                    _guard: guard,
                };
                let mut headers = vec![
                    header("Content-Type", "text/event-stream; charset=utf-8"),
                    header("Cache-Control", "no-cache"),
                    header("Connection", "keep-alive"),
                    header("X-Accel-Buffering", "no"),
                    header("Mcp-Session-Id", &session_id),
                ];
                if let Some(origin) = cors_origin {
                    headers.push(header("Access-Control-Allow-Origin", origin));
                    headers.push(header("Access-Control-Allow-Credentials", "true"));
                    headers.push(header("Access-Control-Expose-Headers", "Mcp-Session-Id"));
                    headers.push(header("Vary", "Origin"));
                }
                let resp = tiny_http::Response::new(
                    tiny_http::StatusCode(200),
                    headers,
                    reader,
                    None,
                    None,
                );
                if let Err(error) = request.respond(resp) {
                    eprintln!("could not answer {method} {path}: {error}");
                }
                return;
            }
            if method == "DELETE" && segments.as_slice() == ["mcp"] {
                let auth = http::identify_with_mode(
                    &locked,
                    authorization.as_deref(),
                    cookie.as_deref(),
                    now(),
                    sign_in.no_auth,
                );
                drop(locked);
                let mut resp = match auth {
                    Ok((agent, _)) => {
                        if let Some(sub_id) = header_value(&request, "Mcp-Session-Id")
                            .or_else(|| http::query_param(&query, "subscription_id"))
                        {
                            hub.unsubscribe(&agent, &sub_id);
                        }
                        tiny_http::Response::empty(204).boxed()
                    }
                    Err(reply) => json(reply.status, &reply.body.to_string()),
                };
                if let Some(origin) = cors_origin {
                    resp.add_header(header("Access-Control-Allow-Origin", origin));
                    resp.add_header(header("Access-Control-Allow-Credentials", "true"));
                    resp.add_header(header("Vary", "Origin"));
                }
                if let Err(error) = request.respond(resp) {
                    eprintln!("could not answer {method} {path}: {error}");
                }
                return;
            }
            let mcp_event_wait = (method == "POST" && segments.as_slice() == ["mcp"])
                .then(|| mcp::parse_wait_for_event(&body))
                .flatten();
            if let Some(req) = mcp_event_wait {
                let agent = match http::identify_with_mode(
                    &locked,
                    authorization.as_deref(),
                    cookie.as_deref(),
                    now(),
                    sign_in.no_auth,
                ) {
                    Ok((agent, _)) => agent,
                    Err(reply) => {
                        drop(locked);
                        let mut resp = json(reply.status, &reply.body.to_string());
                        if let Some(origin) = cors_origin {
                            resp.add_header(header("Access-Control-Allow-Origin", origin));
                            resp.add_header(header("Access-Control-Allow-Credentials", "true"));
                            resp.add_header(header("Vary", "Origin"));
                        }
                        if let Err(error) = request.respond(resp) {
                            eprintln!("could not answer {method} {path}: {error}");
                        }
                        return;
                    }
                };
                let (base_filter, base_cursor) = if let Some(ref sub_id) = req.subscription_id {
                    match hub.get_subscription(&agent, sub_id) {
                        Some(pair) => pair,
                        None => {
                            drop(locked);
                            let body = mcp::format_wait_for_event_error(
                                req.rpc_id,
                                format!("event subscription not found: {sub_id}"),
                            );
                            let mut resp = json(200, &body.to_string());
                            if let Some(origin) = cors_origin {
                                resp.add_header(header("Access-Control-Allow-Origin", origin));
                                resp.add_header(header("Access-Control-Allow-Credentials", "true"));
                                resp.add_header(header("Vary", "Origin"));
                            }
                            if let Err(error) = request.respond(resp) {
                                eprintln!("could not answer {method} {path}: {error}");
                            }
                            return;
                        }
                    }
                } else {
                    (
                        mcp::EventFilter::default(),
                        locked.latest_event_id().unwrap_or(0),
                    )
                };
                let filter = mcp::EventFilter {
                    project_id: req.project_id.or(base_filter.project_id),
                    workflow_run_id: req.workflow_run_id.or(base_filter.workflow_run_id),
                    event_kinds: req.event_kinds.unwrap_or(base_filter.event_kinds),
                };
                let after_event_id = req.after_event_id.unwrap_or(base_cursor);
                let initial_events = locked
                    .events_after(
                        after_event_id,
                        filter.project_id.as_deref(),
                        filter.workflow_run_id.as_deref(),
                        &filter.event_kinds,
                        req.limit,
                    )
                    .unwrap_or_default();
                drop(locked);

                let events = if !initial_events.is_empty() || req.timeout_seconds == 0 {
                    initial_events
                } else {
                    let deadline = Instant::now() + Duration::from_secs(req.timeout_seconds);
                    hub.wait_for_matching_in_hub(after_event_id, &filter, deadline, req.limit)
                };
                let cursor = events.iter().map(|e| e.id).max().unwrap_or(after_event_id);
                if let Some(ref sub_id) = req.subscription_id
                    && !events.is_empty()
                {
                    hub.advance_subscription(&agent, sub_id, cursor);
                }
                let notifications: Vec<Value> = events
                    .iter()
                    .map(|ev| mcp::format_event_notification(ev, req.subscription_id.as_deref()))
                    .collect();
                let mut value = serde_json::json!({
                    "timed_out": events.is_empty(),
                    "cursor": cursor,
                    "events": events,
                    "notifications": notifications,
                });
                if let Some(ref sub_id) = req.subscription_id
                    && let Some(map) = value.as_object_mut()
                {
                    map.insert("subscription_id".to_string(), serde_json::json!(sub_id));
                }
                let reply_body = mcp::format_wait_for_event_reply(req.rpc_id, &value);
                let mut resp = json(200, &reply_body.to_string());
                if let Some(origin) = cors_origin {
                    resp.add_header(header("Access-Control-Allow-Origin", origin));
                    resp.add_header(header("Access-Control-Allow-Credentials", "true"));
                    resp.add_header(header("Vary", "Origin"));
                }
                if let Err(error) = request.respond(resp) {
                    eprintln!("could not answer {method} {path}: {error}");
                }
                return;
            }
            let mcp_wait = (method == "POST" && segments.as_slice() == ["mcp"])
                .then(|| mcp::parse_wait_for_plan_review(&body))
                .flatten();
            if let Some((rpc_id, project_id, after_version, wait_secs)) = mcp_wait {
                if let Err(reply) = http::identify_with_mode(
                    &locked,
                    authorization.as_deref(),
                    cookie.as_deref(),
                    now(),
                    sign_in.no_auth,
                ) {
                    drop(locked);
                    let mut resp = json(reply.status, &reply.body.to_string());
                    if let Some(origin) = cors_origin {
                        resp.add_header(header("Access-Control-Allow-Origin", origin));
                        resp.add_header(header("Access-Control-Allow-Credentials", "true"));
                        resp.add_header(header("Vary", "Origin"));
                    }
                    if let Err(error) = request.respond(resp) {
                        eprintln!("could not answer {method} {path}: {error}");
                    }
                    return;
                }
                let deadline = Instant::now() + Duration::from_secs(wait_secs);
                let result_value = loop {
                    match plan::get_plan_review(&locked, &project_id, after_version) {
                        Ok(review) => {
                            let changed = after_version.is_none_or(|v| review.spec_version > v);
                            if changed {
                                let mut value = serde_json::to_value(review).unwrap_or(Value::Null);
                                if let Some(map) = value.as_object_mut() {
                                    map.insert("timed_out".to_string(), serde_json::json!(false));
                                }
                                break value;
                            }
                            let remaining = deadline.saturating_duration_since(Instant::now());
                            if remaining.is_zero() {
                                break serde_json::json!({
                                    "timed_out": true,
                                    "project_id": review.project_id,
                                    "spec_version": review.spec_version,
                                    "approval_status": review.approval_status,
                                });
                            }
                            let (guard, _) = cvar
                                .wait_timeout(locked, remaining)
                                .unwrap_or_else(|poison| poison.into_inner());
                            locked = guard;
                        }
                        Err(err) => {
                            break serde_json::json!({ "error": err.to_string() });
                        }
                    }
                };
                drop(locked);
                let body = mcp::format_wait_for_plan_review_reply(rpc_id, &result_value);
                let mut resp = json(200, &body.to_string());
                if let Some(origin) = cors_origin {
                    resp.add_header(header("Access-Control-Allow-Origin", origin));
                    resp.add_header(header("Access-Control-Allow-Credentials", "true"));
                    resp.add_header(header("Vary", "Origin"));
                }
                if let Err(error) = request.respond(resp) {
                    eprintln!("could not answer {method} {path}: {error}");
                }
                return;
            }
            let mut outcome = if method == "POST" && segments.as_slice() == ["mcp"] {
                match http::identify_with_mode(
                    &locked,
                    authorization.as_deref(),
                    cookie.as_deref(),
                    now(),
                    sign_in.no_auth,
                ) {
                    Ok((agent, _)) => {
                        let (status, response_body, webhooks, mutated) =
                            mcp::handle_with_hub(&locked, Some(hub), &agent, &body, now());
                        http::HttpOutcome {
                            reply: http::Reply {
                                status,
                                body: response_body,
                            },
                            webhooks,
                            mutated,
                            wake_check_workflow_run_id: None,
                        }
                    }
                    Err(reply) => http::HttpOutcome {
                        reply,
                        webhooks: Vec::new(),
                        mutated: false,
                        wake_check_workflow_run_id: None,
                    },
                }
            } else if method == "POST"
                && let ["webhooks", id, "receive"] = segments.as_slice()
            {
                let github_sig = header_value(&request, "X-Hub-Signature-256");
                let github_event = header_value(&request, "X-GitHub-Event");
                let linear_sig = header_value(&request, "Linear-Signature");
                let monkeys_sig = header_value(&request, "X-Monkeys-Signature");
                let secret_header = header_value(&request, "X-Webhook-Secret");
                let headers = webhooks::WebhookHeaders {
                    github_sig: github_sig.as_deref(),
                    github_event: github_event.as_deref(),
                    linear_sig: linear_sig.as_deref(),
                    monkeys_sig: monkeys_sig.as_deref(),
                    secret_header: secret_header.as_deref(),
                };
                http::handle_webhook_receive(&locked, id, &headers, &body, now())
            } else {
                http::handle_with_query_with_auth(
                    &locked,
                    &method,
                    &path,
                    &query,
                    authorization.as_deref(),
                    cookie.as_deref(),
                    &body,
                    now(),
                    sign_in.no_auth,
                )
            };
            let wait_secs = http::long_poll_wait_seconds(&method, &path, &query, &body);
            if wait_secs > 0 && http::is_empty_claim_reply(&outcome.reply) {
                let deadline = Instant::now() + Duration::from_secs(wait_secs);
                loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    let (guard, _) = cvar
                        .wait_timeout(locked, remaining)
                        .unwrap_or_else(|poison| poison.into_inner());
                    locked = guard;
                    outcome = http::handle_with_query_with_auth(
                        &locked,
                        &method,
                        &path,
                        &query,
                        authorization.as_deref(),
                        cookie.as_deref(),
                        &body,
                        now(),
                        sign_in.no_auth,
                    );
                    if !http::is_empty_claim_reply(&outcome.reply) {
                        break;
                    }
                }
            }
            let should_notify = outcome.mutated;
            let wake_check_wf = outcome.wake_check_workflow_run_id;
            drop(locked);
            if should_notify {
                cvar.notify_all();
            }
            if let Some(wf_run_id) = wake_check_wf {
                let shared_bg = Arc::clone(shared);
                std::thread::spawn(move || poll_waiting_checks(&shared_bg, Some(&wf_run_id)));
            }
            dispatch_webhooks(outcome.webhooks);
            if outcome.reply.status == 204 {
                tiny_http::Response::empty(204).boxed()
            } else {
                json(outcome.reply.status, &outcome.reply.body.to_string())
            }
        }
    };
    if let Some(origin) = cors_origin {
        response.add_header(header("Access-Control-Allow-Origin", origin));
        response.add_header(header("Access-Control-Allow-Credentials", "true"));
        response.add_header(header("Vary", "Origin"));
    }
    if let Err(error) = request.respond(response) {
        eprintln!("could not answer {method} {path}: {error}");
    }
}

/// Wakes every `SCHEDULER_INTERVAL` to requeue expired leases, enqueue due cron Schedules,
/// re-evaluate waiting `StepKind::Check` steps (without holding `Mutex<Store>` during GitHub HTTP calls),
/// notify long-polling workers, and dispatch webhooks.
fn spawn_scheduler(shared: SharedStore) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(SCHEDULER_INTERVAL);
            let (store_lock, cvar) = &*shared;
            let (webhooks, enqueued) = {
                let guard = store_lock
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                let ts = now();
                let mut requeued = false;
                if let Ok(expired) = guard.db().query_all(
                    "SELECT id, claimed_by FROM runs
                     WHERE status = 'running'
                       AND lease_until IS NOT NULL
                       AND lease_until <= ?1",
                    &[ts.into()],
                    |row| Ok((row.get_string(0)?, row.get_opt_string(1)?)),
                ) {
                    for (run_id, holder) in expired {
                        if let Some(agent) = holder.as_deref() {
                            if let Err(err) = automation::release_run(&guard, &run_id, agent, ts) {
                                eprintln!("expired lease requeue failed for {run_id}: {err}");
                            } else {
                                requeued = true;
                            }
                        } else if let Ok(changed) = guard.db().execute(
                            "UPDATE runs SET status = 'queued', claimed_by = NULL, lease_until = NULL
                             WHERE id = ?1 AND status = 'running'",
                            &[run_id.as_str().into()],
                        ) && changed > 0
                        {
                            requeued = true;
                        }
                    }
                }
                match automation::tick_cron_schedules(&guard, ts) {
                    Ok(triggered) => {
                        let enqueued = requeued || !triggered.is_empty();
                        let hooks = triggered
                            .into_iter()
                            .filter_map(|(run, webhook_url)| {
                                let url = webhook_url.filter(|u| !u.trim().is_empty())?;
                                Some((url, http::run_webhook_payload(&run)))
                            })
                            .collect::<Vec<_>>();
                        (hooks, enqueued)
                    }
                    Err(error) => {
                        eprintln!("cron scheduler tick failed: {error}");
                        (Vec::new(), requeued)
                    }
                }
            };
            if enqueued {
                cvar.notify_all();
            }
            for (url, payload) in webhooks {
                send_webhook(&url, &payload);
            }
            poll_waiting_checks(&shared, None);
        }
    });
}

/// Evaluates `Waiting` check steps outside `Mutex<Store>`, then re-acquires the lock to advance
/// any run whose `(status, current_step)` is still unchanged.
fn poll_waiting_checks(shared: &SharedStore, only_workflow_run_id: Option<&str>) {
    let (store_lock, cvar) = &**shared;
    let snapshots = {
        let guard = store_lock
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        match automation::list_waiting_check_runs(&guard) {
            Ok(all) => match only_workflow_run_id {
                Some(target) => all
                    .into_iter()
                    .filter(|s| s.workflow_run_id == target)
                    .collect(),
                None => all,
            },
            Err(err) => {
                eprintln!("check poller snapshot failed: {err}");
                return;
            }
        }
    };
    if snapshots.is_empty() {
        return;
    }

    let mut advanced_any = false;
    for snap in snapshots {
        // GitHub HTTP calls happen here with Mutex<Store> completely unlocked.
        let result = checks::evaluate_builtin_check(snap.check_kind, &snap.ctx);
        if matches!(result, checks::CheckResult::Pending { .. }) {
            continue;
        }
        let guard = store_lock
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        match automation::apply_check_poll_result(&guard, &snap, result, now()) {
            Ok(true) => advanced_any = true,
            Ok(false) => {}
            Err(err) => eprintln!(
                "check poller apply failed for {} ({}): {err}",
                snap.workflow_run_id, snap.step_key
            ),
        }
    }
    if advanced_any {
        cvar.notify_all();
    }
}

/// Fires outbound webhooks on a detached thread so HTTP requests never block on slow receivers.
fn dispatch_webhooks(webhooks: Vec<(String, Value)>) {
    if webhooks.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        for (url, payload) in webhooks {
            send_webhook(&url, &payload);
        }
    });
}

fn send_webhook(url: &str, payload: &Value) {
    if let Err(error) = ureq::post(url).send_json(payload) {
        eprintln!("webhook delivery to {url} failed: {error}");
    }
}

fn is_valid_desktop_callback(raw: &str) -> bool {
    let Some(rest) = raw.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let Some((host, port)) = authority.rsplit_once(':') else {
        return false;
    };
    (host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost"))
        && port.parse::<u16>().is_ok()
        && !raw.contains('#')
        && !raw.contains('\r')
        && !raw.contains('\n')
}

fn desktop_callbacks() -> &'static Mutex<std::collections::HashMap<String, String>> {
    static MAP: std::sync::OnceLock<Mutex<std::collections::HashMap<String, String>>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// The routes a browser follows to sign in and out. `None` for any other path.
fn browser_route(
    store: &Store,
    sign_in: &SignIn,
    method: &str,
    path: &str,
    query: &str,
    cookie: Option<&str>,
    now: i64,
) -> Option<Response> {
    match (method, path) {
        ("GET", "/login") => {
            let Some(client) = &sign_in.client else {
                return Some(plain(404, "Sign-in isn't set up on this server."));
            };
            let verifier = oidc::new_verifier();
            let state = oidc::new_token();
            let nonce = oidc::new_token();
            if let Some(cb) = http::query_param(query, "desktop_callback") {
                if !is_valid_desktop_callback(&cb) {
                    return Some(plain(
                        400,
                        "desktop_callback must be an http://127.0.0.1:<port>/... or http://localhost:<port>/... URL.",
                    ));
                }
                if let Ok(mut map) = desktop_callbacks().lock() {
                    map.insert(state.clone(), cb);
                }
            }
            if store.start_login(&state, &nonce, &verifier, now).is_err() {
                if let Ok(mut map) = desktop_callbacks().lock() {
                    map.remove(&state);
                }
                return Some(plain(500, "The store could not start the sign-in."));
            }
            Some(redirect(
                &client.login_url(&state, &nonce, &oidc::challenge(&verifier)),
                None,
            ))
        }
        ("GET", "/auth/callback") => {
            let Some(client) = &sign_in.client else {
                return Some(plain(404, "Sign-in isn't set up on this server."));
            };
            if let Some(error) = http::query_param(query, "error") {
                return Some(plain(
                    400,
                    &format!("The sign-in provider said no: {error}."),
                ));
            }
            let (Some(state), Some(code)) = (
                http::query_param(query, "state"),
                http::query_param(query, "code"),
            ) else {
                return Some(plain(400, "The sign-in came back without a code."));
            };
            let (nonce, verifier) = match store.finish_login(&state, now) {
                Ok(Some(login)) => login,
                Ok(None) => {
                    return Some(plain(
                        400,
                        "That sign-in has run out or was already used. Start again from /login.",
                    ));
                }
                Err(_) => return Some(plain(500, "The store could not check the sign-in.")),
            };
            let id_token = match client.exchange(&code, &verifier) {
                Ok(token) => token,
                Err(error) => return Some(plain(502, &error.to_string())),
            };
            let identity = match client.verify(&id_token, &nonce) {
                Ok(identity) => identity,
                Err(error) => return Some(plain(401, &error.to_string())),
            };
            let desktop_cb = desktop_callbacks()
                .lock()
                .ok()
                .and_then(|mut map| map.remove(&state));
            if let Some(cb) = desktop_cb {
                let short = oidc::new_token();
                let short_suffix = short.chars().take(6).collect::<String>();
                let agent_name = format!("desktop-{}-{short_suffix}", identity.username);
                let token = match store.add_agent(&agent_name) {
                    Ok(tok) => tok,
                    Err(_) => return Some(plain(500, "Could not mint desktop token.")),
                };
                let sep = if cb.contains('?') { '&' } else { '?' };
                let dest = format!("{cb}{sep}token={token}&user={}", identity.username);
                return Some(redirect(&dest, None));
            }
            match store.start_session(&identity.username, now) {
                Ok(session) => Some(redirect(
                    "/",
                    Some(session_cookie(&session, sign_in.secure(), false)),
                )),
                Err(_) => Some(plain(500, "The store could not start the session.")),
            }
        }
        ("GET" | "POST", "/logout") => {
            if let Some(session) =
                cookie.and_then(|cookies| cookie_value(cookies, http::SESSION_COOKIE))
            {
                let _ = store.end_session(&session);
            }
            Some(redirect(
                "/",
                Some(session_cookie("", sign_in.secure(), true)),
            ))
        }
        _ => None,
    }
}

/// The session cookie: HttpOnly, and SameSite=Lax so another site's page can't send it along with a request.
fn session_cookie(session: &str, secure: bool, clear: bool) -> String {
    let mut cookie = format!(
        "{}={session}; Path=/; HttpOnly; SameSite=Lax",
        http::SESSION_COOKIE
    );
    if clear {
        cookie.push_str("; Max-Age=0");
    } else {
        cookie.push_str("; Max-Age=604800");
    }
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

fn cookie_value(cookies: &str, name: &str) -> Option<String> {
    cookies
        .split(';')
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.to_string())
}

fn html(body: &str) -> Response {
    tiny_http::Response::from_string(body)
        .with_header(header("Content-Type", "text/html; charset=utf-8"))
        .boxed()
}

fn json(status: u16, body: &str) -> Response {
    tiny_http::Response::from_string(body)
        .with_status_code(status)
        .with_header(header("Content-Type", "application/json"))
        .boxed()
}

fn plain(status: u16, body: &str) -> Response {
    tiny_http::Response::from_string(body)
        .with_status_code(status)
        .with_header(header("Content-Type", "text/plain; charset=utf-8"))
        .boxed()
}

fn cors_preflight(origin: &str) -> Response {
    tiny_http::Response::empty(204)
        .with_header(header("Access-Control-Allow-Origin", origin))
        .with_header(header("Access-Control-Allow-Credentials", "true"))
        .with_header(header(
            "Access-Control-Allow-Methods",
            "GET, POST, PUT, PATCH, DELETE, OPTIONS",
        ))
        .with_header(header(
            "Access-Control-Allow-Headers",
            "Authorization, Content-Type, Mcp-Session-Id, Last-Event-ID",
        ))
        .with_header(header("Vary", "Origin"))
        .boxed()
}

fn redirect(location: &str, set_cookie: Option<String>) -> Response {
    let mut response = tiny_http::Response::empty(302)
        .with_header(header("Location", location))
        .boxed();
    if let Some(cookie) = set_cookie {
        response.add_header(header("Set-Cookie", &cookie));
    }
    response
}

/// The value of a request's header, if it sent one.
fn header_value(request: &tiny_http::Request, name: &str) -> Option<String> {
    request
        .headers()
        .iter()
        .find(|header| header.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|header| header.value.as_str().to_string())
}

fn header(name: &str, value: &str) -> tiny_http::Header {
    tiny_http::Header::from_bytes(name, value).expect("a valid header")
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_value_is_decoded_back_to_what_was_sent() {
        assert_eq!(
            http::query_param("code=a%2Bb&state=s-1", "code").as_deref(),
            Some("a+b")
        );
        assert_eq!(
            http::query_param("code=a+b", "code").as_deref(),
            Some("a b")
        );
        assert_eq!(http::query_param("state=s-1", "code"), None);
    }

    #[test]
    fn a_malformed_escape_is_kept_as_written_rather_than_panicking() {
        assert_eq!(http::percent_decode("ab%zz%"), "ab%zz%");
        assert_eq!(http::percent_decode("é%20x"), "é x");
    }

    #[test]
    fn the_session_cookie_is_named_for_the_session_and_read_back() {
        let cookie = "theme=dark; imk_session=abc123";
        assert_eq!(
            cookie_value(cookie, "imk_session").as_deref(),
            Some("abc123")
        );
        assert_eq!(cookie_value(cookie, "missing"), None);
    }

    #[test]
    fn a_session_cookie_is_httponly_and_secure_only_over_https() {
        assert!(session_cookie("x", true, false).contains("; Secure"));
        assert!(!session_cookie("x", false, false).contains("; Secure"));
        assert!(session_cookie("x", false, false).contains("HttpOnly; SameSite=Lax"));
        assert!(session_cookie("", false, true).contains("Max-Age=0"));
    }

    #[test]
    fn cors_allows_only_tauri_and_local_vite_origins() {
        for origin in [
            "tauri://localhost",
            "http://tauri.localhost",
            "https://tauri.localhost",
            "http://localhost:5173",
            "http://127.0.0.1:5173",
        ] {
            assert_eq!(allowed_cors_origin(Some(origin)), Some(origin));
        }
        assert_eq!(allowed_cors_origin(Some("https://evil.example")), None);
        assert_eq!(allowed_cors_origin(Some("http://localhost:3000")), None);
        assert_eq!(allowed_cors_origin(None), None);
    }

    #[test]
    fn spa_paths_match_root_and_app_without_api_collisions() {
        assert!(is_spa_path("/"));
        assert!(is_spa_path("/app"));
        assert!(is_spa_path("/app/runs/WFR-123"));
        assert!(!is_spa_path("/projects"));
        assert!(!is_spa_path("/issues/WORK-1"));
        assert!(!is_spa_path("/login"));
        assert!(!is_spa_path("/api"));
        assert!(!is_spa_path("/application"));
    }

    #[test]
    fn loopback_listen_accepts_only_local_addresses() {
        assert!(is_loopback_listen("127.0.0.1:8088"));
        assert!(is_loopback_listen("127.0.0.2:8080"));
        assert!(is_loopback_listen("[::1]:8088"));
        assert!(is_loopback_listen("localhost:8088"));
        assert!(is_loopback_listen("LOCALHOST:8088"));

        assert!(!is_loopback_listen("0.0.0.0:8088"));
        assert!(!is_loopback_listen("[::]:8088"));
        assert!(!is_loopback_listen("192.168.1.10:8088"));
        assert!(!is_loopback_listen("example.com:8088"));
        assert!(!is_loopback_listen("localhost:notaport"));
    }
}
