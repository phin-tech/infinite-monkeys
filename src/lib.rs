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

mod automation;
mod checklist;
mod checks;
mod cli;
mod cost;
mod cron;
mod db;
mod github;
mod http;
mod mcp;
mod oidc;
mod plan;
mod plugins;
mod state;
mod store;
mod webhooks;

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
            let plugins =
                load_plugins(option_or_env(rest, "--plugins-dir", "MONKEYS_PLUGINS_DIR"))?;
            serve(store, &listen, sign_in, plugins)
        }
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
    let plugins_dir = std::env::var("MONKEYS_PLUGINS_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            let default_dir = db_path.parent()?.join("plugins");
            default_dir
                .is_dir()
                .then(|| default_dir.to_string_lossy().into_owned())
        });
    let plugins = load_plugins(plugins_dir)?;
    serve(store, listen, sign_in, plugins)
}

fn load_plugins(dir: Option<String>) -> anyhow::Result<Vec<plugins::LoadedPlugin>> {
    let Some(dir) = dir.filter(|s| !s.trim().is_empty()) else {
        return Ok(Vec::new());
    };
    let loaded = plugins::discover_plugins(Path::new(&dir))
        .with_context(|| format!("could not load plugins from {dir}"))?;
    eprintln!("loaded {} plugin(s) from {dir}", loaded.len());
    Ok(loaded)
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
fn serve(
    store: Store,
    listen: &str,
    sign_in: SignIn,
    loaded_plugins: Vec<plugins::LoadedPlugin>,
) -> anyhow::Result<()> {
    if sign_in.no_auth && !is_loopback_listen(listen) {
        bail!(
            "--no-auth / MONKEYS_NO_AUTH is only allowed on a loopback listen address \
             (127.0.0.1, localhost, or ::1), got {listen}"
        );
    }
    let shared: SharedStore = Arc::new((Mutex::new(store), Condvar::new()));
    let sign_in = Arc::new(sign_in);
    let loaded_plugins = Arc::new(loaded_plugins);
    spawn_scheduler(Arc::clone(&shared));
    if !loaded_plugins.is_empty() {
        spawn_plugin_worker(Arc::clone(&shared), Arc::clone(&loaded_plugins));
    }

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
        let sign_in = Arc::clone(&sign_in);
        let loaded_plugins = Arc::clone(&loaded_plugins);
        std::thread::spawn(move || handle_request(request, &shared, &sign_in, &loaded_plugins));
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

fn handle_request(
    mut request: tiny_http::Request,
    shared: &SharedStore,
    sign_in: &SignIn,
    loaded_plugins: &[plugins::LoadedPlugin],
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
                    Ok(_) => {
                        let infos: Vec<plugins::PluginInfo> = loaded_plugins
                            .iter()
                            .map(plugins::LoadedPlugin::info)
                            .collect();
                        json(200, &serde_json::json!(infos).to_string())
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
            let mut outcome = if method == "POST"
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
            drop(locked);
            if should_notify {
                cvar.notify_all();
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

/// Wakes every `SCHEDULER_INTERVAL` to enqueue due cron Schedules, notify long-polling workers, and dispatch webhooks.
fn spawn_scheduler(shared: SharedStore) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(SCHEDULER_INTERVAL);
            let (store_lock, cvar) = &*shared;
            let (webhooks, enqueued) = {
                let guard = store_lock
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                match automation::tick_cron_schedules(&guard, now()) {
                    Ok(triggered) => {
                        let enqueued = !triggered.is_empty();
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
                        (Vec::new(), false)
                    }
                }
            };
            if enqueued {
                cvar.notify_all();
            }
            for (url, payload) in webhooks {
                send_webhook(&url, &payload);
            }
        }
    });
}

/// How long the in-process plugin worker waits on the condvar before checking the `runs` queue again.
const PLUGIN_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Claims queued `plan_review` Runs targeted at any loaded executable plugin, invokes the plugin outside the
/// global store lock, and applies structured results atomically via `plan::submit_review`.
fn spawn_plugin_worker(shared: SharedStore, loaded_plugins: Arc<Vec<plugins::LoadedPlugin>>) {
    std::thread::spawn(move || {
        loop {
            let (store_lock, cvar) = &*shared;
            let claimed = {
                let mut guard = store_lock
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                let mut found = None;
                let all_profiles = guard.list_agent_profiles().unwrap_or_default();
                for plugin in loaded_plugins.iter() {
                    if !plugin.manifest.hooks.iter().any(|h| h == "plan_review") {
                        continue;
                    }
                    let lease_secs = plugin.manifest.timeout().as_secs().max(60) as i64;
                    let plugin_profiles: Vec<&store::AgentProfile> = all_profiles
                        .iter()
                        .filter(|p| p.plugin_id.as_deref() == Some(plugin.manifest.id.as_str()))
                        .collect();

                    match automation::claim_next_run(&guard, &plugin.manifest.id, lease_secs, now())
                    {
                        Ok(Some(run)) => {
                            let review = run
                                .project_id
                                .as_deref()
                                .and_then(|pid| plan::get_plan_review(&guard, pid, None).ok());
                            let default_profile = plugin_profiles
                                .iter()
                                .copied()
                                .find(|p| p.is_default_review)
                                .cloned();
                            found = Some((plugin.clone(), run, review, default_profile));
                            break;
                        }
                        Ok(None) => {}
                        Err(err) => {
                            eprintln!(
                                "plugin worker failed to claim run for {}: {err}",
                                plugin.manifest.id
                            );
                        }
                    }

                    for profile in plugin_profiles {
                        match automation::claim_next_run(&guard, &profile.id, lease_secs, now()) {
                            Ok(Some(run)) => {
                                let review = run
                                    .project_id
                                    .as_deref()
                                    .and_then(|pid| plan::get_plan_review(&guard, pid, None).ok());
                                found = Some((plugin.clone(), run, review, Some(profile.clone())));
                                break;
                            }
                            Ok(None) => {}
                            Err(err) => {
                                eprintln!(
                                    "plugin worker failed to claim run for {} (profile {}): {err}",
                                    plugin.manifest.id, profile.id
                                );
                            }
                        }
                    }
                    if found.is_some() {
                        break;
                    }
                }
                if found.is_none() {
                    let (new_guard, _) = cvar
                        .wait_timeout(guard, PLUGIN_POLL_INTERVAL)
                        .unwrap_or_else(|poison| poison.into_inner());
                    guard = new_guard;
                }
                drop(guard);
                found
            };

            let Some((plugin, run, review_opt, profile_opt)) = claimed else {
                continue;
            };

            let base_spec_version = review_opt.as_ref().map(|r| r.spec_version);
            let mut payload = match &review_opt {
                Some(review) => serde_json::json!({
                    "run_id": run.id,
                    "project_id": review.project_id,
                    "spec_version": review.spec_version,
                    "approval_status": review.approval_status,
                    "summary_note": review.approval_note,
                    "spec": review.spec,
                    "spec_diff": review.spec_diff,
                    "comments": review.comments,
                    "prompt": run.prompt,
                }),
                None => serde_json::json!({
                    "run_id": run.id,
                    "project_id": run.project_id,
                    "prompt": run.prompt,
                }),
            };
            if let Some(profile) = &profile_opt {
                payload["profile"] = serde_json::json!({
                    "id": profile.id,
                    "label": profile.label,
                    "agent": profile.agent,
                    "model": profile.model,
                    "permission_mode": profile.permission_mode,
                    "sandbox": profile.sandbox,
                    "effort": profile.effort,
                });
            }

            let mut context_env: Vec<(&str, &str)> = vec![("MONKEYS_RUN_ID", &run.id)];
            if let Some(pid) = run.project_id.as_deref() {
                context_env.push(("MONKEYS_PROJECT_ID", pid));
            }

            let invoke_result =
                plugins::invoke_plugin(&plugin, "plan_review", &payload, &context_env);

            let (mutated, webhooks) = {
                let guard = store_lock
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                let mut mutated = true;
                let mut hooks = Vec::new();
                let finish_input = match invoke_result {
                    Ok(outcome) => {
                        if let (plugins::PluginResultStatus::Done, Some(pid)) =
                            (outcome.result.status, run.project_id.as_deref())
                            && (outcome.result.updated_spec.is_some()
                                || outcome
                                    .result
                                    .resolved_comments
                                    .as_ref()
                                    .is_some_and(|c| !c.is_empty()))
                        {
                            let resolve_comments = outcome
                                .result
                                .resolved_comments
                                .unwrap_or_default()
                                .into_iter()
                                .map(|c| plan::ResolveSpecCommentInput {
                                    id: c.id,
                                    resolution_note: c.resolution_note,
                                })
                                .collect();
                            let req = plan::ReviewRequest {
                                status: Some(state::ApprovalStatus::Draft),
                                note: outcome.result.note.clone(),
                                spec: outcome.result.updated_spec,
                                base_spec_version,
                                comments: Vec::new(),
                                resolve_comments,
                            };
                            match plan::submit_review(&guard, pid, &req, &plugin.manifest.id, now())
                            {
                                Ok((_, triggered)) => {
                                    for (triggered_run, url) in triggered {
                                        if let Some(url) = url.filter(|u| !u.trim().is_empty()) {
                                            hooks.push((
                                                url,
                                                http::run_webhook_payload(&triggered_run),
                                            ));
                                        }
                                    }
                                    automation::FinishRunInput {
                                        outcome: state::RunOutcome::Done,
                                        comment: outcome.result.note,
                                        error: None,
                                        usage: cost::Usage::default(),
                                    }
                                }
                                Err(err) => automation::FinishRunInput {
                                    outcome: state::RunOutcome::Failed,
                                    comment: None,
                                    error: Some(format!("failed to apply plugin result: {err}")),
                                    usage: cost::Usage::default(),
                                },
                            }
                        } else {
                            automation::FinishRunInput {
                                outcome: state::RunOutcome::Done,
                                comment: outcome.result.note,
                                error: None,
                                usage: cost::Usage::default(),
                            }
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "plugin {} failed for run {}: {err}",
                            plugin.manifest.id, run.id
                        );
                        automation::FinishRunInput {
                            outcome: state::RunOutcome::Failed,
                            comment: None,
                            error: Some(err.to_string()),
                            usage: cost::Usage::default(),
                        }
                    }
                };
                let holder = run.claimed_by.as_deref().unwrap_or(&plugin.manifest.id);
                if automation::get_run(&guard, &run.id)
                    .is_ok_and(|r| r.status == state::RunStatus::Running)
                {
                    if let Err(err) =
                        automation::finish_run(&guard, &run.id, holder, &finish_input, now())
                    {
                        eprintln!("plugin worker failed to finish run {}: {err}", run.id);
                        mutated = false;
                    }
                } else {
                    mutated = false;
                }
                (mutated, hooks)
            };

            if mutated {
                cvar.notify_all();
            }
            dispatch_webhooks(webhooks);
        }
    });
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
            if store.start_login(&state, &nonce, &verifier, now).is_err() {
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
            "Authorization, Content-Type",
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
