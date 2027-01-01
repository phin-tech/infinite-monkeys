//! Real-HTTP end-to-end integration tests that spawn the compiled `monkeys` binary on an ephemeral localhost
//! port against a temporary SQLite database and talk to it over TCP with `ureq`.

use std::fs::{self, File};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ureq::Agent;
use ureq::config::Config;
use uuid::Uuid;

const BIN: &str = env!("CARGO_BIN_EXE_monkeys");

/// A running `monkeys serve` child process backed by a temporary SQLite database.
struct TestServer {
    base_url: String,
    dir: PathBuf,
    log_path: PathBuf,
    child: Child,
    builder_token: String,
    reviewer_token: String,
    admin_token: String,
    client: Agent,
}

impl TestServer {
    fn start() -> Self {
        let dir =
            std::env::temp_dir().join(format!("infinite-monkeys-it-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).expect("create temp dir for integration test");
        let db_path = dir.join("work.sqlite");
        let log_path = dir.join("server.log");

        let builder_token = add_agent(&db_path, "builder");
        let reviewer_token = add_agent(&db_path, "reviewer");
        let admin_token = add_agent(&db_path, "admin");

        let port = pick_free_port();
        let listen = format!("127.0.0.1:{port}");
        let base_url = format!("http://{listen}");

        let stdout_log = File::create(&log_path).expect("create server log file");
        let stderr_log = stdout_log.try_clone().expect("clone server log file");

        let child = Command::new(BIN)
            .args(["serve", "--db"])
            .arg(&db_path)
            .args(["--listen", &listen])
            .stdout(Stdio::from(stdout_log))
            .stderr(Stdio::from(stderr_log))
            .spawn()
            .expect("spawn monkeys serve");

        let client = Agent::new_with_config(
            Config::builder()
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(15)))
                .build(),
        );

        let mut server = Self {
            base_url,
            dir,
            log_path,
            child,
            builder_token,
            reviewer_token,
            admin_token,
            client,
        };
        server.wait_until_healthy(Duration::from_secs(5));
        server
    }

    fn wait_until_healthy(&mut self, timeout: Duration) {
        let url = format!("{}/healthz", self.base_url);
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().expect("poll server child") {
                let log = fs::read_to_string(&self.log_path).unwrap_or_default();
                panic!("monkeys exited early with {status}\n--- server log ---\n{log}");
            }
            let reason = match self.client.get(&url).call() {
                Ok(resp) if resp.status().as_u16() == 200 => return,
                Ok(resp) => format!("HTTP {}", resp.status().as_u16()),
                Err(err) => err.to_string(),
            };
            if Instant::now() >= deadline {
                let log = fs::read_to_string(&self.log_path).unwrap_or_default();
                panic!(
                    "monkeys did not become healthy within {timeout:?} (last error: {reason})\n--- server log ---\n{log}"
                );
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn get(&self, path: &str, token: Option<&str>) -> (u16, Value) {
        let url = format!("{}{path}", self.base_url);
        let mut req = self.client.get(&url);
        if let Some(tok) = token {
            req = req.header("Authorization", &format!("Bearer {tok}"));
        }
        let mut resp = req
            .call()
            .unwrap_or_else(|e| panic!("GET {url} failed: {e}"));
        let status = resp.status().as_u16();
        let body: Value = resp
            .body_mut()
            .read_json()
            .unwrap_or_else(|e| panic!("GET {url} invalid JSON (status {status}): {e}"));
        (status, body)
    }

    fn post(&self, path: &str, token: Option<&str>, payload: &Value) -> (u16, Value) {
        post_json(&self.client, &self.base_url, path, token, payload)
    }

    fn patch(&self, path: &str, token: Option<&str>, payload: &Value) -> (u16, Value) {
        let url = format!("{}{path}", self.base_url);
        let mut req = self.client.patch(&url);
        if let Some(tok) = token {
            req = req.header("Authorization", &format!("Bearer {tok}"));
        }
        let mut resp = req
            .send_json(payload)
            .unwrap_or_else(|e| panic!("PATCH {url} failed: {e}"));
        let status = resp.status().as_u16();
        let body: Value = resp
            .body_mut()
            .read_json()
            .unwrap_or_else(|e| panic!("PATCH {url} invalid JSON (status {status}): {e}"));
        (status, body)
    }

    fn mcp(&self, token: &str, id: u64, method: &str, params: Value) -> Value {
        mcp_call(&self.client, &self.base_url, token, id, method, params)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn post_json(
    client: &Agent,
    base_url: &str,
    path: &str,
    token: Option<&str>,
    payload: &Value,
) -> (u16, Value) {
    let url = format!("{base_url}{path}");
    let mut req = client.post(&url);
    if let Some(tok) = token {
        req = req.header("Authorization", &format!("Bearer {tok}"));
    }
    let mut resp = req
        .send_json(payload)
        .unwrap_or_else(|e| panic!("POST {url} failed: {e}"));
    let status = resp.status().as_u16();
    let body: Value = resp
        .body_mut()
        .read_json()
        .unwrap_or_else(|e| panic!("POST {url} invalid JSON (status {status}): {e}"));
    (status, body)
}

fn mcp_call(
    client: &Agent,
    base_url: &str,
    token: &str,
    id: u64,
    method: &str,
    params: Value,
) -> Value {
    let (status, body) = post_json(
        client,
        base_url,
        "/mcp",
        Some(token),
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }),
    );
    assert_eq!(status, 200, "MCP {method} HTTP status, body: {body}");
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["id"], id);
    assert!(
        body.get("error").is_none(),
        "MCP {method} returned JSON-RPC error: {body}"
    );
    body["result"].clone()
}

fn pick_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral localhost port");
    let port = listener.local_addr().expect("read local addr").port();
    drop(listener);
    port
}

fn add_agent(db_path: &PathBuf, name: &str) -> String {
    let output = Command::new(BIN)
        .args(["agent", "add", name, "--db"])
        .arg(db_path)
        .output()
        .unwrap_or_else(|e| panic!("run monkeys agent add {name}: {e}"));
    assert!(
        output.status.success(),
        "agent add {name} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("agent token utf8")
        .trim()
        .to_string()
}

#[test]
fn workers_long_poll_grab_runs_and_complete_a_multi_agent_workflow_loop() {
    let server = TestServer::start();

    // Unauthenticated health endpoint.
    let (status, health) = server.get("/healthz", None);
    assert_eq!(status, 200);
    assert_eq!(health, json!({ "ok": true }));

    // Create a Plan via POST /projects (returns the project directly).
    let (status, project) = server.post(
        "/projects",
        Some(&server.admin_token),
        &json!({
            "name": "Workflow Loop E2E",
            "summary": "Verify live long-polling and loop-back over HTTP.",
            "spec": "Guard against nil input before dereferencing."
        }),
    );
    assert_eq!(status, 201, "create project: {project}");
    let project_id = project["id"].as_str().expect("project id").to_string();

    // Create a 2-step Plan Workflow: implement (builder) -> review (reviewer), with loop-back on changes_requested.
    let (status, workflow) = server.post(
        "/workflows",
        Some(&server.admin_token),
        &json!({
            "name": "Implement and Review",
            "project_id": project_id,
            "max_loops": 3,
            "steps": [
                {
                    "step_key": "implement",
                    "name": "Implement",
                    "agent_name": "builder",
                    "prompt_template": "Implement {{project.name}}: {{project.spec}}",
                    "is_entry": true
                },
                {
                    "step_key": "review",
                    "name": "Review",
                    "agent_name": "reviewer",
                    "prompt_template": "Review {{project.name}}",
                    "is_entry": false
                }
            ],
            "edges": [
                {
                    "from_step": "implement",
                    "to_step": "review",
                    "on_outcome": "done"
                },
                {
                    "from_step": "review",
                    "to_step": "implement",
                    "on_outcome": "changes_requested"
                },
                {
                    "from_step": "review",
                    "to_step": null,
                    "on_outcome": "approved",
                    "set_project_status": "completed"
                }
            ]
        }),
    );
    assert_eq!(status, 201, "create workflow: {workflow}");
    let wf_id = workflow["workflow"]["id"]
        .as_str()
        .expect("workflow id")
        .to_string();

    // Spawn the builder worker to long-poll BEFORE the workflow starts.
    let poll_client = server.client.clone();
    let poll_base_url = server.base_url.clone();
    let poll_token = server.builder_token.clone();
    let poll_handle = thread::spawn(move || {
        let started = Instant::now();
        let reply = post_json(
            &poll_client,
            &poll_base_url,
            "/runs/next",
            Some(&poll_token),
            &json!({ "lease_seconds": 900, "wait_seconds": 5 }),
        );
        (reply, started.elapsed())
    });

    // Give the long-poll request time to block on the server's Condvar.
    thread::sleep(Duration::from_millis(150));

    // Start the workflow via the native Plan-centric workflow start endpoint.
    let (status, started_run) = server.post(
        &format!("/workflows/{wf_id}/start"),
        Some(&server.admin_token),
        &json!({ "project_id": project_id }),
    );
    assert_eq!(status, 201, "start workflow: {started_run}");
    let wf_run_id = started_run["workflow_run"]["id"]
        .as_str()
        .expect("workflow_run id")
        .to_string();

    // The long-polling builder worker should wake up promptly (well under the 5s timeout).
    let ((status, build1), elapsed) = poll_handle.join().expect("builder poll thread");
    assert_eq!(status, 200, "builder long-poll: {build1}");
    assert!(
        elapsed < Duration::from_secs(3),
        "long-poll took too long to wake up: {elapsed:?}"
    );
    let build1_id = build1["id"].as_str().expect("build1 id").to_string();
    assert_eq!(build1["agent_name"], "builder");
    assert_eq!(build1["step_key"], "implement");

    // Builder renews its lease and finishes build #1 with usage.
    let (status, renewed) = server.post(
        &format!("/runs/{build1_id}/renew"),
        Some(&server.builder_token),
        &json!({ "lease_seconds": 300 }),
    );
    assert_eq!(status, 200, "renew build1: {renewed}");
    assert_eq!(renewed["id"], build1_id);

    let (status, build1_done) = server.post(
        &format!("/runs/{build1_id}/finish"),
        Some(&server.builder_token),
        &json!({
            "outcome": "done",
            "comment": "Initial implementation pushed",
            "usage": {
                "model": "claude-sonnet-4",
                "input_tokens": 10_000,
                "output_tokens": 2_000,
                "cache_read_tokens": 0
            }
        }),
    );
    assert_eq!(status, 200, "finish build1: {build1_done}");
    assert_eq!(build1_done["next_run"]["step_key"], "review");

    // Reviewer polls and requests changes with feedback.
    let (status, rev1) = server.post(
        "/runs/next",
        Some(&server.reviewer_token),
        &json!({ "lease_seconds": 900, "wait_seconds": 1 }),
    );
    assert_eq!(status, 200, "reviewer poll 1: {rev1}");
    let rev1_id = rev1["id"].as_str().expect("rev1 id").to_string();

    let (status, rev1_done) = server.post(
        &format!("/runs/{rev1_id}/finish"),
        Some(&server.reviewer_token),
        &json!({
            "outcome": "changes_requested",
            "comment": "Please add a nil check",
            "usage": {
                "model": "claude-opus-4",
                "input_tokens": 5_000,
                "output_tokens": 1_000,
                "cache_read_tokens": 0
            }
        }),
    );
    assert_eq!(status, 200, "finish rev1: {rev1_done}");
    assert_eq!(rev1_done["next_run"]["step_key"], "implement");

    // Builder polls again, sees the reviewer's feedback in prompt, and finishes.
    let (status, build2) = server.post(
        "/runs/next",
        Some(&server.builder_token),
        &json!({ "lease_seconds": 900, "wait_seconds": 1 }),
    );
    assert_eq!(status, 200, "builder poll 2: {build2}");
    let build2_prompt = build2["prompt"].as_str().expect("build2 prompt");
    assert!(
        build2_prompt.contains("Please add a nil check"),
        "expected reviewer feedback in prompt, got: {build2_prompt}"
    );
    let build2_id = build2["id"].as_str().expect("build2 id").to_string();

    let (status, build2_done) = server.post(
        &format!("/runs/{build2_id}/finish"),
        Some(&server.builder_token),
        &json!({
            "outcome": "done",
            "comment": "Added nil check",
            "usage": {
                "model": "claude-sonnet-4",
                "input_tokens": 10_000,
                "output_tokens": 2_000,
                "cache_read_tokens": 0
            }
        }),
    );
    assert_eq!(status, 200, "finish build2: {build2_done}");
    assert_eq!(build2_done["next_run"]["step_key"], "review");

    // Reviewer polls again and approves.
    let (status, rev2) = server.post(
        "/runs/next",
        Some(&server.reviewer_token),
        &json!({ "lease_seconds": 900, "wait_seconds": 1 }),
    );
    assert_eq!(status, 200, "reviewer poll 2: {rev2}");
    let rev2_id = rev2["id"].as_str().expect("rev2 id").to_string();

    let (status, rev2_done) = server.post(
        &format!("/runs/{rev2_id}/finish"),
        Some(&server.reviewer_token),
        &json!({
            "outcome": "approved",
            "comment": "Looks good",
            "usage": {
                "model": "claude-opus-4",
                "input_tokens": 5_000,
                "output_tokens": 1_000,
                "cache_read_tokens": 0
            }
        }),
    );
    assert_eq!(status, 200, "finish rev2: {rev2_done}");
    assert_eq!(rev2_done["workflow_run"]["status"], "completed");

    // Verify final workflow run rollup and Plan status over HTTP.
    let (status, detail) = server.get(
        &format!("/workflow-runs/{wf_run_id}"),
        Some(&server.admin_token),
    );
    assert_eq!(status, 200, "get workflow run: {detail}");
    assert_eq!(detail["workflow_run"]["status"], "completed");
    assert_eq!(detail["workflow_run"]["loop_count"], 1);
    let total_cost = detail["workflow_run"]["total_cost_usd"]
        .as_f64()
        .expect("total_cost_usd");
    assert!(total_cost > 0.0, "expected positive cost, got {total_cost}");
    let total_input_tokens = detail["workflow_run"]["total_input_tokens"]
        .as_i64()
        .expect("total_input_tokens");
    assert!(
        total_input_tokens > 0,
        "expected positive input tokens, got {total_input_tokens}"
    );
    assert_eq!(
        detail["steps_runs"].as_array().expect("steps_runs").len(),
        4
    );

    let (status, proj_detail) = server.get(
        &format!("/projects/{project_id}"),
        Some(&server.admin_token),
    );
    assert_eq!(status, 200, "get project: {proj_detail}");
    assert_eq!(proj_detail["project"]["status"], "completed");
}

#[test]
fn mcp_and_plan_lifecycle_work_over_live_http() {
    let server = TestServer::start();

    // initialize
    let init = server.mcp(
        &server.builder_token,
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "integration-test", "version": "0.1.0" }
        }),
    );
    assert_eq!(init["serverInfo"]["name"], "infinite-monkeys");
    assert!(init["capabilities"]["tools"].is_object());
    assert!(init["capabilities"]["resources"].is_object());
    assert!(init["capabilities"]["experimental"]["events"].is_object());

    // create_plan returns the Project directly in structuredContent.
    let created = server.mcp(
        &server.admin_token,
        2,
        "tools/call",
        json!({
            "name": "create_plan",
            "arguments": {
                "name": "MCP Live Plan",
                "summary": "Verify Plan lifecycle through live MCP HTTP endpoint.",
                "spec": "# Contract\n\nInitial draft schema.",
                "repo": "phin-tech/demo",
                "default_branch": "main"
            }
        }),
    );
    assert_eq!(created["isError"], false, "create_plan: {created}");
    let project_id = created["structuredContent"]["id"]
        .as_str()
        .expect("project id")
        .to_string();

    // submit_plan_spec advances to v2 with optimistic concurrency
    let revised = server.mcp(
        &server.builder_token,
        3,
        "tools/call",
        json!({
            "name": "submit_plan_spec",
            "arguments": {
                "project": project_id,
                "base_spec_version": 1,
                "spec": "# Contract\n\nRevised v2 schema with status codes.",
                "note": "Clarified HTTP status codes"
            }
        }),
    );
    assert_eq!(revised["isError"], false, "submit_plan_spec: {revised}");
    assert_eq!(revised["structuredContent"]["project"]["spec_version"], 2);

    // get_plan_review returns unified diff from v1
    let review_view = server.mcp(
        &server.reviewer_token,
        4,
        "tools/call",
        json!({
            "name": "get_plan_review",
            "arguments": {
                "project": project_id,
                "after_version": 1
            }
        }),
    );
    assert_eq!(
        review_view["isError"], false,
        "get_plan_review: {review_view}"
    );
    assert!(
        review_view["structuredContent"]["spec_diff"]
            .as_str()
            .unwrap_or("")
            .contains("+Revised v2 schema with status codes.")
    );

    // approve_plan
    let approved = server.mcp(
        &server.reviewer_token,
        5,
        "tools/call",
        json!({
            "name": "approve_plan",
            "arguments": {
                "project": project_id,
                "status": "approved",
                "note": "Ready to execute"
            }
        }),
    );
    assert_eq!(approved["isError"], false, "approve_plan: {approved}");
    assert_eq!(
        approved["structuredContent"]["project"]["approval_status"],
        "approved"
    );

    // comment_plan
    let commented = server.mcp(
        &server.builder_token,
        6,
        "tools/call",
        json!({
            "name": "comment_plan",
            "arguments": {
                "project": project_id,
                "body": "Kicking off Plan build"
            }
        }),
    );
    assert_eq!(commented["isError"], false, "comment_plan: {commented}");
    assert_eq!(
        commented["structuredContent"]["body"],
        "Kicking off Plan build"
    );

    // start_build seeds Default Plan Workflow and launches implement step
    let started = server.mcp(
        &server.builder_token,
        7,
        "tools/call",
        json!({
            "name": "start_build",
            "arguments": {
                "project": project_id
            }
        }),
    );
    assert_eq!(started["isError"], false, "start_build: {started}");
    assert_eq!(started["structuredContent"]["already_active"], false);
    assert_eq!(
        started["structuredContent"]["workflow_run"]["project_id"],
        project_id
    );
    assert_eq!(started["structuredContent"]["run"]["step_key"], "implement");

    // list_workflow_runs filtered by project_id returns the active WorkflowRun
    let wf_runs = server.mcp(
        &server.admin_token,
        8,
        "tools/call",
        json!({
            "name": "list_workflow_runs",
            "arguments": {
                "project_id": project_id
            }
        }),
    );
    assert_eq!(wf_runs["isError"], false, "list_workflow_runs: {wf_runs}");
    assert_eq!(
        wf_runs["structuredContent"]
            .as_array()
            .expect("workflow_runs array")
            .len(),
        1
    );

    // resources/read returns rendered Markdown for monkeys://plans/{id}
    let resource = server.mcp(
        &server.builder_token,
        9,
        "resources/read",
        json!({ "uri": format!("monkeys://plans/{project_id}") }),
    );
    let contents = resource["contents"].as_array().expect("resource contents");
    assert_eq!(contents.len(), 1);
    assert_eq!(contents[0]["mimeType"], "text/markdown");
    let markdown = contents[0]["text"].as_str().expect("markdown text");
    assert!(
        markdown.contains("MCP Live Plan"),
        "got markdown:\n{markdown}"
    );
    assert!(
        markdown.contains("Revised v2 schema with status codes."),
        "got markdown:\n{markdown}"
    );
    assert!(
        markdown.contains("Kicking off Plan build"),
        "got markdown:\n{markdown}"
    );
}

#[test]
fn mcp_events_subscribe_wait_and_wakeup_timer_over_live_http() {
    let server = TestServer::start();

    let created = server.mcp(
        &server.admin_token,
        1,
        "tools/call",
        json!({
            "name": "create_plan",
            "arguments": {
                "name": "MCP Events Live Plan",
                "spec": "Verify live wait_for_event and set_wakeup_timer."
            }
        }),
    );
    assert_eq!(created["isError"], false, "create_plan: {created}");
    let project_id = created["structuredContent"]["id"]
        .as_str()
        .expect("project id")
        .to_string();

    // Subscribe to comment_created and timer_fired events for this Plan.
    let sub = server.mcp(
        &server.builder_token,
        2,
        "tools/call",
        json!({
            "name": "subscribe_events",
            "arguments": {
                "project_id": project_id,
                "event_kinds": ["comment_created", "timer_fired"]
            }
        }),
    );
    assert_eq!(sub["isError"], false, "subscribe_events: {sub}");
    let sub_id = sub["structuredContent"]["subscription_id"]
        .as_str()
        .expect("subscription_id")
        .to_string();

    // 1. Live wait_for_event blocks until comment_plan publishes a matching event.
    let wait_client = server.client.clone();
    let wait_base = server.base_url.clone();
    let wait_token = server.builder_token.clone();
    let wait_sub_id = sub_id.clone();
    let wait_handle = thread::spawn(move || {
        let started = Instant::now();
        let res = mcp_call(
            &wait_client,
            &wait_base,
            &wait_token,
            3,
            "tools/call",
            json!({
                "name": "wait_for_event",
                "arguments": {
                    "subscription_id": wait_sub_id,
                    "timeout_seconds": 5
                }
            }),
        );
        (res, started.elapsed())
    });
    thread::sleep(Duration::from_millis(150));

    let (status, posted) = server.post(
        &format!("/projects/{project_id}/comments"),
        Some(&server.reviewer_token),
        &json!({ "body": "wake up subscriber" }),
    );
    assert_eq!(status, 201, "post comment: {posted}");

    let (comment_wait, comment_elapsed) = wait_handle.join().expect("join comment wait thread");
    assert_eq!(
        comment_wait["isError"], false,
        "wait_for_event comment: {comment_wait}"
    );
    assert!(
        comment_elapsed < Duration::from_secs(3),
        "wait_for_event took too long to wake on comment: {comment_elapsed:?}"
    );
    let sc = &comment_wait["structuredContent"];
    assert_eq!(sc["timed_out"], false);
    assert_eq!(sc["subscription_id"], sub_id);
    let events = sc["events"].as_array().expect("events array");
    assert_eq!(events.len(), 1, "expected 1 comment event: {sc}");
    assert_eq!(events[0]["kind"], "comment_created");
    assert_eq!(events[0]["project"], project_id);
    let notifications = sc["notifications"].as_array().expect("notifications array");
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0]["method"], "notifications/monkeys/event");
    assert_eq!(notifications[0]["params"]["subscription_id"], sub_id);
    let cursor = sc["cursor"].as_i64().expect("cursor");

    // 2. Live set_wakeup_timer (1s) wakes a waiting wait_for_event call.
    let wait_client2 = server.client.clone();
    let wait_base2 = server.base_url.clone();
    let wait_token2 = server.builder_token.clone();
    let wait_sub_id2 = sub_id.clone();
    let timer_wait_handle = thread::spawn(move || {
        let started = Instant::now();
        let res = mcp_call(
            &wait_client2,
            &wait_base2,
            &wait_token2,
            4,
            "tools/call",
            json!({
                "name": "wait_for_event",
                "arguments": {
                    "subscription_id": wait_sub_id2,
                    "after_event_id": cursor,
                    "timeout_seconds": 5
                }
            }),
        );
        (res, started.elapsed())
    });
    thread::sleep(Duration::from_millis(120));

    let timer = server.mcp(
        &server.builder_token,
        5,
        "tools/call",
        json!({
            "name": "set_wakeup_timer",
            "arguments": {
                "delay_seconds": 1,
                "label": "nudge-test",
                "project_id": project_id,
                "payload": { "check": true }
            }
        }),
    );
    assert_eq!(timer["isError"], false, "set_wakeup_timer: {timer}");
    assert_eq!(timer["structuredContent"]["fired"], false);
    let timer_id = timer["structuredContent"]["timer_id"]
        .as_str()
        .expect("timer_id")
        .to_string();

    let (timer_wait, timer_elapsed) = timer_wait_handle.join().expect("join timer wait thread");
    assert_eq!(
        timer_wait["isError"], false,
        "wait_for_event timer: {timer_wait}"
    );
    assert!(
        timer_elapsed < Duration::from_secs(4),
        "wait_for_event took too long to wake on timer: {timer_elapsed:?}"
    );
    let tsc = &timer_wait["structuredContent"];
    assert_eq!(tsc["timed_out"], false);
    let tevents = tsc["events"].as_array().expect("timer events array");
    assert!(
        tevents.iter().any(|e| {
            e["kind"] == "timer_fired"
                && e["detail"]["timer_id"] == timer_id
                && e["detail"]["label"] == "nudge-test"
                && e["detail"]["payload"]["check"] == true
        }),
        "expected timer_fired event matching {timer_id}: {tsc}"
    );

    // 3. Zero-delay timer fires immediately and returns event_id.
    let instant_timer = server.mcp(
        &server.builder_token,
        6,
        "tools/call",
        json!({
            "name": "set_wakeup_timer",
            "arguments": {
                "delay_seconds": 0,
                "label": "instant",
                "project_id": project_id
            }
        }),
    );
    assert_eq!(
        instant_timer["isError"], false,
        "instant timer: {instant_timer}"
    );
    assert_eq!(instant_timer["structuredContent"]["fired"], true);
    assert!(
        instant_timer["structuredContent"]["event_id"]
            .as_i64()
            .is_some()
    );

    // 4. Unsubscribe cleans up the subscription idempotently.
    let unsub = server.mcp(
        &server.builder_token,
        7,
        "tools/call",
        json!({
            "name": "unsubscribe_events",
            "arguments": { "subscription_id": sub_id }
        }),
    );
    assert_eq!(unsub["isError"], false, "unsubscribe_events: {unsub}");
    assert_eq!(unsub["structuredContent"]["removed"], true);
}

fn run_cli(
    server: &TestServer,
    token: Option<&str>,
    args: &[&str],
    stdin_data: Option<&str>,
) -> String {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .env("MONKEYS_URL", &server.base_url)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(tok) = token {
        cmd.env("MONKEYS_TOKEN", tok);
    } else {
        cmd.env_remove("MONKEYS_TOKEN");
    }
    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd
        .spawn()
        .unwrap_or_else(|e| panic!("spawn monkeys {args:?}: {e}"));
    if let Some(data) = stdin_data {
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .expect("stdin pipe")
            .write_all(data.as_bytes())
            .expect("write stdin to monkeys CLI");
    }
    let output = child
        .wait_with_output()
        .unwrap_or_else(|e| panic!("wait monkeys {args:?}: {e}"));
    assert!(
        output.status.success(),
        "monkeys {args:?} failed ({}):\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("monkeys CLI stdout utf8")
}

#[test]
fn agent_cli_commands_drive_plan_and_run_queue_against_live_server() {
    let server = TestServer::start();

    // health requires no token
    let health_out = run_cli(&server, None, &["health", "--json"], None);
    let health: Value = serde_json::from_str(&health_out).expect("health JSON");
    assert_eq!(health, json!({ "ok": true }));

    // me identifies the token holder
    let me_out = run_cli(
        &server,
        Some(&server.builder_token),
        &["me", "--json"],
        None,
    );
    let me: Value = serde_json::from_str(&me_out).expect("me JSON");
    assert_eq!(me["agent"], "builder");
    assert_eq!(me["via"], "token");

    // plan create reads JSON from stdin (`-`) and returns the Project directly
    let plan_input = json!({
        "name": "CLI Live Plan",
        "summary": "Drive Plan commands over the monkeys CLI.",
        "spec": "# Alpha\n\nWire route and check edge cases."
    })
    .to_string();
    let create_out = run_cli(
        &server,
        Some(&server.admin_token),
        &["plan", "create", "--file", "-", "--json"],
        Some(&plan_input),
    );
    let created: Value = serde_json::from_str(&create_out).expect("plan create JSON");
    let project_id = created["id"].as_str().expect("project id").to_string();

    // plan update sets repo and default_branch
    let update_out = run_cli(
        &server,
        Some(&server.admin_token),
        &[
            "plan",
            "update",
            &project_id,
            "--repo",
            "phin-tech/cli-demo",
            "--json",
        ],
        None,
    );
    let updated: Value = serde_json::from_str(&update_out).expect("plan update JSON");
    assert_eq!(updated["repo"], "phin-tech/cli-demo");

    // plan approve
    let approve_out = run_cli(
        &server,
        Some(&server.reviewer_token),
        &[
            "plan",
            "approve",
            &project_id,
            "--note",
            "ship it",
            "--json",
        ],
        None,
    );
    let approved: Value = serde_json::from_str(&approve_out).expect("plan approve JSON");
    assert_eq!(approved["approval_status"], "approved");
    assert_eq!(approved["approval_note"], "ship it");

    // plan comment
    let comment_out = run_cli(
        &server,
        Some(&server.builder_token),
        &[
            "plan",
            "comment",
            &project_id,
            "Ready",
            "for",
            "build",
            "--json",
        ],
        None,
    );
    let commented: Value = serde_json::from_str(&comment_out).expect("plan comment JSON");
    assert_eq!(commented["body"], "Ready for build");

    // plan build launches Default Plan Workflow
    let build_out = run_cli(
        &server,
        Some(&server.builder_token),
        &["plan", "build", &project_id, "--json"],
        None,
    );
    let built: Value = serde_json::from_str(&build_out).expect("plan build JSON");
    assert_eq!(built["already_active"], false);
    assert_eq!(built["workflow_run"]["project_id"], project_id);
    assert_eq!(built["run"]["step_key"], "implement");

    // plan export prints raw Markdown without --json
    let markdown = run_cli(
        &server,
        Some(&server.builder_token),
        &["plan", "export", &project_id],
        None,
    );
    assert!(
        markdown.contains("CLI Live Plan"),
        "expected plan name in markdown:\n{markdown}"
    );
    assert!(
        markdown.contains("Wire route and check edge cases."),
        "expected spec in markdown:\n{markdown}"
    );
    assert!(
        markdown.contains("Ready for build"),
        "expected comment in markdown:\n{markdown}"
    );
}

fn hmac_sha256_hex(secret: &str, body: &str) -> String {
    const BLOCK_SIZE: usize = 64;
    let key = secret.as_bytes();
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        key_block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(body.as_bytes());
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn github_webhook_hmac_signature_and_label_filter_delegate_to_workflow_live() {
    let server = TestServer::start();

    let (status, project) = server.post(
        "/projects",
        Some(&server.admin_token),
        &json!({
            "name": "Webhook E2E"
        }),
    );
    assert_eq!(status, 201, "create project: {project}");
    let project_id = project["id"].as_str().expect("project id").to_string();

    let (status, wf) = server.post(
        "/workflows",
        Some(&server.admin_token),
        &json!({
            "name": "Auto-fix Workflow",
            "project_id": project_id,
            "max_loops": 2,
            "steps": [
                {
                    "step_key": "fix",
                    "name": "Fix",
                    "agent_name": "builder",
                    "prompt_template": "Fix {{project.name}}",
                    "is_entry": true
                }
            ],
            "edges": [
                {
                    "from_step": "fix",
                    "to_step": null,
                    "on_outcome": "done",
                    "set_project_status": "completed"
                }
            ]
        }),
    );
    assert_eq!(status, 201, "create workflow: {wf}");
    let wf_id = wf["workflow"]["id"]
        .as_str()
        .expect("workflow id")
        .to_string();

    let (status, created) = server.post(
        "/webhooks",
        Some(&server.admin_token),
        &json!({
            "name": "GH Issues Hook",
            "source": "github",
            "project_id": project_id,
            "label_filter": "auto-fix",
            "workflow_id": wf_id
        }),
    );
    assert_eq!(status, 201, "create webhook: {created}");
    let hook_id = created["webhook"]["id"]
        .as_str()
        .expect("webhook id")
        .to_string();
    let secret = created["signing_secret"]
        .as_str()
        .expect("signing secret")
        .to_string();

    let receive_url = format!("{}/webhooks/{hook_id}/receive", server.base_url);

    // Spawn a long-polling builder worker before delivering the webhook to confirm Condvar wakeup.
    let poll_client = server.client.clone();
    let poll_base_url = server.base_url.clone();
    let poll_token = server.builder_token.clone();
    let poll_handle = thread::spawn(move || {
        let started = Instant::now();
        let reply = post_json(
            &poll_client,
            &poll_base_url,
            "/runs/next",
            Some(&poll_token),
            &json!({ "lease_seconds": 300, "wait_seconds": 5 }),
        );
        (reply, started.elapsed())
    });
    thread::sleep(Duration::from_millis(120));

    // Invalid signature is rejected with 401 (no Bearer token required).
    let mut bad_resp = server
        .client
        .post(&receive_url)
        .header("X-GitHub-Event", "issues")
        .header("X-Hub-Signature-256", "sha256=deadbeef")
        .header("Content-Type", "application/json")
        .send("{}")
        .expect("send bad signature webhook");
    assert_eq!(bad_resp.status().as_u16(), 401);
    let _ = bad_resp.body_mut().read_to_string();

    // Non-matching label is accepted and ignored.
    let ignored_body = json!({
        "action": "opened",
        "issue": {
            "title": "Docs typo",
            "body": "Small typo",
            "html_url": "https://github.com/phin-tech/demo/issues/100",
            "labels": [{ "name": "docs" }]
        }
    })
    .to_string();
    let ignored_sig = format!("sha256={}", hmac_sha256_hex(&secret, &ignored_body));
    let mut ignored_resp = server
        .client
        .post(&receive_url)
        .header("X-GitHub-Event", "issues")
        .header("X-Hub-Signature-256", &ignored_sig)
        .header("Content-Type", "application/json")
        .send(&ignored_body)
        .expect("send ignored webhook");
    assert_eq!(ignored_resp.status().as_u16(), 200);
    let ignored_json: Value = ignored_resp.body_mut().read_json().expect("ignored json");
    assert_eq!(ignored_json["accepted"], true);
    assert_eq!(ignored_json["ignored"], true);

    // Matching label launches the Workflow on the Plan and wakes the long-polling worker.
    let matching_body = json!({
        "action": "opened",
        "issue": {
            "title": "Fix nil deref",
            "body": "Occurs when payload is empty.",
            "html_url": "https://github.com/phin-tech/demo/issues/101",
            "labels": [{ "name": "bug" }, { "name": "auto-fix" }]
        }
    })
    .to_string();
    let matching_sig = format!("sha256={}", hmac_sha256_hex(&secret, &matching_body));
    let mut ok_resp = server
        .client
        .post(&receive_url)
        .header("X-GitHub-Event", "issues")
        .header("X-Hub-Signature-256", &matching_sig)
        .header("Content-Type", "application/json")
        .send(&matching_body)
        .expect("send matching webhook");
    assert_eq!(ok_resp.status().as_u16(), 200);
    let ok_json: Value = ok_resp.body_mut().read_json().expect("ok json");
    assert_eq!(ok_json["accepted"], true);
    assert_eq!(ok_json["ignored"], false);
    assert_eq!(ok_json["project"]["id"], project_id);
    assert_eq!(ok_json["workflow_run"]["workflow_id"], wf_id);
    assert_eq!(ok_json["run"]["trigger_kind"], "workflow");

    let ((poll_status, claimed), elapsed) = poll_handle.join().expect("join poll thread");
    assert_eq!(poll_status, 200, "builder long-poll: {claimed}");
    assert!(
        elapsed < Duration::from_secs(3),
        "webhook should wake long-polling worker promptly, took {elapsed:?}"
    );
    assert_eq!(claimed["id"], ok_json["run"]["id"]);
    assert_eq!(claimed["step_key"], "fix");
}

#[test]
fn github_pr_review_and_check_suite_drive_wait_gate_loop_live() {
    let server = TestServer::start();

    let (status, project) = server.post(
        "/projects",
        Some(&server.admin_token),
        &json!({
            "name": "Add PR gate loop",
            "spec": "Ship feature via autonomous PR gate."
        }),
    );
    assert_eq!(status, 201, "create project: {project}");
    let project_id = project["id"].as_str().expect("project id").to_string();

    let (status, wf) = server.post(
        "/workflows",
        Some(&server.admin_token),
        &json!({
            "name": "PR Wait Gate Loop",
            "max_loops": 3,
            "steps": [
                {
                    "step_key": "implement",
                    "name": "Implement",
                    "step_kind": "agent",
                    "agent_name": "builder",
                    "prompt_template": "Implement {{project.id}}",
                    "is_entry": true
                },
                {
                    "step_key": "wait-pr",
                    "name": "Wait for PR",
                    "step_kind": "wait",
                    "agent_name": "",
                    "prompt_template": "",
                    "is_entry": false
                }
            ],
            "edges": [
                {
                    "from_step": "implement",
                    "to_step": "wait-pr",
                    "on_outcome": "done"
                },
                {
                    "from_step": "wait-pr",
                    "to_step": "implement",
                    "on_outcome": "changes_requested",
                    "max_traversals": 3
                },
                {
                    "from_step": "wait-pr",
                    "to_step": null,
                    "on_outcome": "approved",
                    "set_project_status": "completed"
                }
            ]
        }),
    );
    assert_eq!(status, 201, "create workflow: {wf}");
    let wf_id = wf["workflow"]["id"]
        .as_str()
        .expect("workflow id")
        .to_string();

    let (status, hook) = server.post(
        "/webhooks",
        Some(&server.admin_token),
        &json!({
            "name": "GH PR Signals",
            "source": "github",
            "workflow_id": wf_id
        }),
    );
    assert_eq!(status, 201, "create webhook: {hook}");
    let hook_id = hook["webhook"]["id"].as_str().expect("hook id").to_string();
    let secret = hook["signing_secret"]
        .as_str()
        .expect("signing secret")
        .to_string();
    let receive_url = format!("{}/webhooks/{hook_id}/receive", server.base_url);

    let send_github = |event: &str, payload: &Value| -> Value {
        let body = payload.to_string();
        let sig = format!("sha256={}", hmac_sha256_hex(&secret, &body));
        let mut resp = server
            .client
            .post(&receive_url)
            .header("X-GitHub-Event", event)
            .header("X-Hub-Signature-256", &sig)
            .header("Content-Type", "application/json")
            .send(&body)
            .expect("send github webhook");
        assert_eq!(resp.status().as_u16(), 200);
        resp.body_mut().read_json().expect("webhook json")
    };

    // Start workflow and set PR URL directly on the Plan during implement step.
    let (status, started) = server.post(
        &format!("/workflows/{wf_id}/start"),
        Some(&server.admin_token),
        &json!({ "project_id": project_id }),
    );
    assert_eq!(status, 201, "start workflow: {started}");
    let wf_run_id = started["workflow_run"]["id"]
        .as_str()
        .expect("workflow run id")
        .to_string();

    let pr_html_url = "https://github.com/phin-tech/infinite-monkeys/pull/42";
    let pr_api_url = "https://api.github.com/repos/phin-tech/infinite-monkeys/pulls/42";

    let (status, patched) = server.patch(
        &format!("/projects/{project_id}"),
        Some(&server.builder_token),
        &json!({ "pr_url": pr_html_url }),
    );
    assert_eq!(status, 200, "set project pr_url: {patched}");
    assert_eq!(patched["pr_url"], pr_html_url);

    // Builder finishes first implement pass -> parks at wait-pr.
    let (status, run1) = server.post(
        "/runs/next",
        Some(&server.builder_token),
        &json!({ "lease_seconds": 300 }),
    );
    assert_eq!(status, 200, "claim run 1: {run1}");
    let run1_id = run1["id"].as_str().expect("run 1 id");
    let (status, fin1) = server.post(
        &format!("/runs/{run1_id}/finish"),
        Some(&server.builder_token),
        &json!({ "outcome": "done", "comment": "Opened PR #42" }),
    );
    assert_eq!(status, 200, "finish run 1: {fin1}");
    assert_eq!(fin1["workflow_run"]["status"], "waiting");
    assert_eq!(fin1["workflow_run"]["current_step"], "wait-pr");
    assert!(fin1["next_run"].is_null());

    // Review requests changes -> immediately loops back to implement with feedback.
    let reject = send_github(
        "pull_request_review",
        &json!({
            "action": "submitted",
            "review": {
                "state": "changes_requested",
                "body": "add error handling"
            },
            "pull_request": {
                "html_url": pr_html_url
            }
        }),
    );
    assert_eq!(reject["accepted"], true);
    assert_eq!(reject["ignored"], false);
    assert_eq!(reject["workflow_run"]["id"], wf_run_id);
    assert_eq!(reject["workflow_run"]["status"], "running");
    assert_eq!(reject["workflow_run"]["current_step"], "implement");
    assert!(
        reject["run"]["prompt"]
            .as_str()
            .unwrap_or("")
            .contains("add error handling")
    );

    // Builder fixes feedback and parks at wait-pr again.
    let (status, run2) = server.post(
        "/runs/next",
        Some(&server.builder_token),
        &json!({ "lease_seconds": 300 }),
    );
    assert_eq!(status, 200, "claim run 2: {run2}");
    let run2_id = run2["id"].as_str().expect("run 2 id");
    let (status, fin2) = server.post(
        &format!("/runs/{run2_id}/finish"),
        Some(&server.builder_token),
        &json!({ "outcome": "done", "comment": "Added error handling" }),
    );
    assert_eq!(status, 200, "finish run 2: {fin2}");
    assert_eq!(fin2["workflow_run"]["status"], "waiting");

    // Green check_suite using API PR URL matches projects.pr_url and holds waiting for approval.
    let check_ok = send_github(
        "check_suite",
        &json!({
            "action": "completed",
            "check_suite": {
                "conclusion": "success",
                "url": "https://api.github.com/repos/phin-tech/infinite-monkeys/check-suites/99",
                "app": { "name": "GitHub Actions" },
                "pull_requests": [{ "url": pr_api_url }]
            }
        }),
    );
    assert_eq!(check_ok["accepted"], true);
    assert_eq!(check_ok["ignored"], false);
    assert_eq!(check_ok["reason"], "waiting for checks/approval");
    assert_eq!(check_ok["workflow_run"]["status"], "waiting");

    // Final approved review satisfies both gates -> completes workflow and moves Plan to completed.
    let approve = send_github(
        "pull_request_review",
        &json!({
            "action": "submitted",
            "review": {
                "state": "approved",
                "body": "LGTM!"
            },
            "pull_request": {
                "html_url": pr_html_url
            }
        }),
    );
    assert_eq!(approve["accepted"], true);
    assert_eq!(approve["ignored"], false);
    assert_eq!(approve["workflow_run"]["status"], "completed");

    let (status, final_proj) = server.get(
        &format!("/projects/{project_id}"),
        Some(&server.admin_token),
    );
    assert_eq!(status, 200, "get final project: {final_proj}");
    assert_eq!(final_proj["project"]["status"], "completed");
}
