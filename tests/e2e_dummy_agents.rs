//! End-to-end integration tests driving real `monkeys serve` + `monkeys worker`
//! processes with the deterministic `monkeys-dummy-agent` binary over the
//! offline per-run Unix socket MCP proxy.

use serde_json::{Value, json};
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use uuid::Uuid;

fn monkeys_bin() -> &'static str {
    env!("CARGO_BIN_EXE_monkeys")
}

fn dummy_bin() -> &'static str {
    env!("CARGO_BIN_EXE_monkeys-dummy-agent")
}

fn pick_free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local addr")
        .port()
}

fn run_git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed in {}:\nstdout: {}\nstderr: {}",
        args,
        cwd.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

struct E2eHarness {
    root: PathBuf,
    repo_dir: PathBuf,
    ws_dir: PathBuf,
    log_dir: PathBuf,
    state_dir: PathBuf,
    base_url: String,
    token: String,
    server: Child,
}

impl E2eHarness {
    fn new() -> Self {
        // Short /tmp path avoids macOS 104-byte Unix socket sun_path limit.
        let suffix = &Uuid::new_v4().simple().to_string()[..8];
        let root = PathBuf::from(format!("/tmp/imk-e2e-{suffix}"));
        let remote_dir = root.join("remote.git");
        let repo_dir = root.join("repo");
        let ws_dir = root.join("ws");
        let log_dir = root.join("logs");
        let state_dir = root.join("state");
        for dir in [&remote_dir, &ws_dir, &log_dir, &state_dir] {
            fs::create_dir_all(dir).expect("create temp dir");
        }

        run_git(&remote_dir, &["init", "--bare", "-b", "main"]);
        run_git(
            &root,
            &[
                "clone",
                remote_dir.to_str().unwrap(),
                repo_dir.to_str().unwrap(),
            ],
        );
        fs::write(repo_dir.join("README.md"), "# E2E Repo\n").expect("write README");
        run_git(&repo_dir, &["add", "README.md"]);
        run_git(
            &repo_dir,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-m",
                "init",
            ],
        );
        run_git(&repo_dir, &["push", "-u", "origin", "main"]);

        let db_path = root.join("work.sqlite");
        let port = pick_free_port();
        let listen = format!("127.0.0.1:{port}");
        let base_url = format!("http://{listen}");

        let token_out = Command::new(monkeys_bin())
            .args([
                "agent",
                "add",
                "e2e-admin",
                "--db",
                db_path.to_str().unwrap(),
            ])
            .output()
            .expect("mint token");
        assert!(
            token_out.status.success(),
            "agent add failed: {}",
            String::from_utf8_lossy(&token_out.stderr)
        );
        let token = String::from_utf8_lossy(&token_out.stdout)
            .lines()
            .find(|l| l.starts_with("imk_"))
            .expect("token line")
            .trim()
            .to_string();

        let server = Command::new(monkeys_bin())
            .args([
                "serve",
                "--db",
                db_path.to_str().unwrap(),
                "--listen",
                &listen,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn monkeys serve");

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if ureq::get(&format!("{base_url}/healthz")).call().is_ok() {
                break;
            }
            assert!(Instant::now() < deadline, "server did not start in time");
            thread::sleep(Duration::from_millis(50));
        }

        let harness = Self {
            root,
            repo_dir,
            ws_dir,
            log_dir,
            state_dir,
            base_url,
            token,
            server,
        };
        harness.register_dummy_agent_type();
        harness
    }

    fn register_dummy_agent_type(&self) {
        let (code, body) = self.request(
            "POST",
            "/agent-types",
            Some(json!({
                "id": "dummy",
                "label": "Dummy Test Agent",
                "bin": dummy_bin(),
                "subcommand": ["run"],
                "model_flag": "--model",
                "effort_flag": "--effort",
                "print_prompt_flag": "--prompt",
                "ask_args": ["--mode", "ask"],
                "auto_edit_args": ["--mode", "auto_edit"],
                "yolo_args": ["--mode", "yolo"],
                "sandbox_off_args": ["--sandbox", "off"],
                "mcp_approve_args": ["--mcp-bin", monkeys_bin()],
                "extra_args": ["--state-dir", self.state_dir.to_str().unwrap()]
            })),
        );
        assert_eq!(code, 201, "create dummy agent_type: {body}");
    }

    fn create_profile(&self, label: &str, agent: &str, model: &str, default_roles: &[&str]) -> String {
        let (code, body) = self.request(
            "POST",
            "/agent-profiles",
            Some(json!({
                "label": label,
                "agent": agent,
                "model": model,
                "permission_mode": "auto_edit",
                "default_roles": default_roles,
            })),
        );
        assert_eq!(code, 201, "create profile {label}: {body}");
        body["id"].as_str().expect("profile id").to_string()
    }

    fn request(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let url = format!("{}{}", self.base_url, path);
        let auth = format!("Bearer {}", self.token);
        let resp = match method {
            "GET" => ureq::get(&url)
                .header("Authorization", &auth)
                .config()
                .http_status_as_error(false)
                .build()
                .call(),
            "POST" => {
                let req = ureq::post(&url)
                    .header("Authorization", &auth)
                    .config()
                    .http_status_as_error(false)
                    .build();
                match body {
                    Some(v) => req.send_json(v),
                    None => req.send_empty(),
                }
            }
            "PATCH" => ureq::patch(&url)
                .header("Authorization", &auth)
                .config()
                .http_status_as_error(false)
                .build()
                .send_json(body.unwrap_or_else(|| json!({}))),
            other => panic!("unsupported method {other}"),
        }
        .expect("HTTP request failed");
        let code = resp.status().as_u16();
        let text = resp.into_body().read_to_string().unwrap_or_default();
        let parsed = serde_json::from_str(&text).unwrap_or(Value::String(text));
        (code, parsed)
    }

    fn run_worker_once(&self) -> Output {
        let out = Command::new(monkeys_bin())
            .args([
                "worker",
                "--url",
                &self.base_url,
                "--token",
                &self.token,
                "--name",
                "e2e-worker",
                "--once",
                "--max-workers",
                "1",
                "--workspace-dir",
                self.ws_dir.to_str().unwrap(),
                "--log-dir",
                self.log_dir.to_str().unwrap(),
            ])
            .output()
            .expect("run monkeys worker --once");
        assert!(
            out.status.success(),
            "worker --once failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        out
    }

    fn read_invocation(&self, run_id: &str) -> Value {
        let path = self.state_dir.join(format!("{run_id}.invocation.json"));
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("missing invocation {}: {e}", path.display()));
        serde_json::from_str(&text).expect("parse invocation json")
    }
}

impl Drop for E2eHarness {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn happy_path_plan_review_workflow_rework_to_shipped() {
    let h = E2eHarness::new();
    let builder_id = h.create_profile("Dummy Builder", "dummy", "builder", &["build"]);
    let reviewer_id = h.create_profile(
        "Dummy Code Reviewer",
        "dummy",
        "code-reviewer-rework",
        &["code_review"],
    );

    // 1. Create plan with repo, milestone, and task containing checkboxes.
    let (code, created) = h.request(
        "POST",
        "/projects",
        Some(json!({
            "name": "Wilderness E2E",
            "summary": "End-to-end test plan",
            "spec": "# Spec\n\nInitial draft spec.",
            "repo": h.repo_dir.to_str().unwrap(),
            "default_branch": "main",
            "build_agent": builder_id,
            "milestones": [{ "name": "Milestone 1" }],
            "issues": [{
                "key": "t1",
                "milestone": "Milestone 1",
                "title": "Build grid parser",
                "body": "Acceptance:\n- [ ] Parse grid\n- [ ] Add test\n"
            }]
        })),
    );
    assert_eq!(code, 201, "create plan: {created}");
    let project_id = created["project"]["id"].as_str().unwrap().to_string();
    let issue_id = created["issues"][0]["id"].as_str().unwrap().to_string();

    // 2. Spec review round with quote-anchored comment, revision to v2, then approval.
    let (code, review1) = h.request(
        "POST",
        &format!("/projects/{project_id}/reviews"),
        Some(json!({
            "base_spec_version": 1,
            "status": "changes_requested",
            "note": "Clarify rollback",
            "comments": [{
                "heading": "Spec",
                "quote": "Initial draft spec.",
                "line_start": 3,
                "body": "Add acceptance details"
            }]
        })),
    );
    assert_eq!(code, 200, "submit review changes_requested: {review1}");

    let (code, rev2) = h.request(
        "POST",
        &format!("/projects/{project_id}/reviews"),
        Some(json!({
            "base_spec_version": 1,
            "spec": "# Spec\n\nRevised v2 spec with rollback details.",
            "status": "approved",
            "note": "Looks good!"
        })),
    );
    assert_eq!(code, 200, "approve v2: {rev2}");
    assert_eq!(rev2["project"]["spec_version"].as_i64(), Some(2));

    // 3. Start build -> starts Default Milestone Workflow using code_review default profile.
    let (code, started) = h.request(
        "POST",
        &format!("/projects/{project_id}/build"),
        Some(json!({})),
    );
    assert_eq!(code, 201, "start_build: {started}");
    let wf_run_id = started["workflow_run"]["id"].as_str().unwrap().to_string();
    let run1_id = started["run"]["id"].as_str().unwrap().to_string();

    // Attempt 1: Implement (builder)
    h.run_worker_once();
    let inv1 = h.read_invocation(&run1_id);
    assert_eq!(inv1["has_bearer_token"], false);
    assert_eq!(inv1["issue_id"].as_str(), Some(issue_id.as_str()));

    // Attempt 1: Review (code-reviewer-rework -> changes_requested -> loops back to implement!)
    let (_, wf_after_impl1) = h.request("GET", &format!("/workflow-runs/{wf_run_id}"), None);
    let rev_run1 = wf_after_impl1["steps_runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["status"] == "queued")
        .expect("queued review run 1");
    assert_eq!(rev_run1["agent_name"].as_str(), Some(reviewer_id.as_str()));
    h.run_worker_once();

    // Attempt 2: Implement rework -> Review approved -> Milestone check -> open-pr -> Wait PR
    h.run_worker_once();
    h.run_worker_once();
    // open-pr step (dummy agent drafts PR comment; local bare remote skips gh pr create cleanly)
    h.run_worker_once();

    let (code, wf_waiting) = h.request("GET", &format!("/workflow-runs/{wf_run_id}"), None);
    assert_eq!(code, 200);
    assert_eq!(
        wf_waiting["workflow_run"]["status"].as_str(),
        Some("waiting"),
        "expected waiting at wait-pr: {wf_waiting}"
    );
    assert_eq!(
        wf_waiting["workflow_run"]["current_step"].as_str(),
        Some("wait-pr")
    );

    // 4. Signal PR approved -> shipped!
    let (code, shipped) = h.request(
        "POST",
        &format!("/workflow-runs/{wf_run_id}/signal"),
        Some(json!({ "outcome": "approved", "comment": "PR merged" })),
    );
    assert_eq!(code, 200, "signal approved: {shipped}");

    let (_, wf_final) = h.request("GET", &format!("/workflow-runs/{wf_run_id}"), None);
    assert_eq!(wf_final["workflow_run"]["status"].as_str(), Some("completed"));

    let (_, issue_final) = h.request("GET", &format!("/issues/{issue_id}"), None);
    assert_eq!(issue_final["state"].as_str(), Some("done"));
    assert!(
        issue_final["body"]
            .as_str()
            .unwrap()
            .contains("- [x] Parse grid")
    );

    let (_, proj_final) = h.request("GET", &format!("/projects/{project_id}"), None);
    assert_eq!(proj_final["project"]["status"].as_str(), Some("completed"));
}

#[test]
fn whole_spec_and_start_build_guards() {
    let h = E2eHarness::new();
    let whole_id = h.create_profile("Whole Spec", "dummy", "whole-spec", &["build"]);

    let (code, created) = h.request(
        "POST",
        "/projects",
        Some(json!({
            "name": "Guards Project",
            "spec": "# Spec\n\nBuild everything.",
            "issues": [
                { "ref": "a", "title": "Task A", "body": "- [ ] Item A1\n" },
                { "ref": "b", "title": "Task B", "body": "- [ ] Item B1\n", "blocked_by": ["a"] }
            ]
        })),
    );
    assert_eq!(code, 201);
    let project_id = created["project"]["id"].as_str().unwrap().to_string();
    let task_a = created["issues"][0]["id"].as_str().unwrap().to_string();
    let task_b = created["issues"][1]["id"].as_str().unwrap().to_string();

    // Unapproved -> 409
    let (code, _) = h.request("POST", &format!("/projects/{project_id}/build"), Some(json!({})));
    assert_eq!(code, 409);

    // Approve without repo -> 400
    h.request(
        "POST",
        &format!("/projects/{project_id}/approve"),
        Some(json!({ "status": "approved" })),
    );
    let (code, _) = h.request("POST", &format!("/projects/{project_id}/build"), Some(json!({})));
    assert_eq!(code, 400);

    // Set repo
    h.request(
        "PATCH",
        &format!("/projects/{project_id}"),
        Some(json!({ "repo": h.repo_dir.to_str().unwrap(), "default_branch": "main" })),
    );

    // Conflicting whole_spec + issue_id -> 400
    let (code, _) = h.request(
        "POST",
        &format!("/projects/{project_id}/build"),
        Some(json!({ "whole_spec": true, "issue_id": task_a })),
    );
    assert_eq!(code, 400);

    // Move task A to in_progress so 0 tasks are ready (A in_progress, B blocked) -> 409
    let (code, _) = h.request(
        "PATCH",
        &format!("/issues/{task_a}"),
        Some(json!({ "state": "in_progress" })),
    );
    assert_eq!(code, 200);
    let (code, body) = h.request("POST", &format!("/projects/{project_id}/build"), Some(json!({})));
    assert_eq!(code, 409, "expected 409 with no ready tasks: {body}");

    // Explicit whole_spec=true -> enqueues plan_build checking off sub-issues
    let (code, started) = h.request(
        "POST",
        &format!("/projects/{project_id}/build"),
        Some(json!({ "whole_spec": true, "agent_name": whole_id })),
    );
    assert_eq!(code, 201, "whole_spec build: {started}");
    assert_eq!(started["run"]["trigger_kind"].as_str(), Some("plan_build"));
    assert!(started["workflow_run"].is_null());

    h.run_worker_once();

    let (_, a_after) = h.request("GET", &format!("/issues/{task_a}"), None);
    let (_, b_after) = h.request("GET", &format!("/issues/{task_b}"), None);
    assert_eq!(a_after["state"].as_str(), Some("done"));
    assert_eq!(b_after["state"].as_str(), Some("done"));
    assert!(a_after["body"].as_str().unwrap().contains("- [x] Item A1"));
    assert!(b_after["body"].as_str().unwrap().contains("- [x] Item B1"));
}

#[test]
fn flag_error_crash_and_config_errors() {
    let h = E2eHarness::new();
    let warn_id = h.create_profile("Flag Warn", "dummy", "flag-warning", &[]);
    let fail_id = h.create_profile("Flag Fail", "dummy", "flag-fail", &[]);
    let crash_id = h.create_profile("Crasher", "dummy", "crash", &[]);
    let unknown_type_id = h.create_profile("Bad Type", "mystery-cli", "m", &[]);

    let (_, created) = h.request(
        "POST",
        "/projects",
        Some(json!({
            "name": "Error Cases",
            "spec": "spec",
            "repo": h.repo_dir.to_str().unwrap(),
            "default_branch": "main",
            "issues": [
                { "key": "w", "title": "Warn task", "body": "" },
                { "key": "f", "title": "Fail task", "body": "" },
                { "key": "c", "title": "Crash task", "body": "" },
                { "key": "u", "title": "Unknown type task", "body": "" }
            ]
        })),
    );
    let project_id = created["project"]["id"].as_str().unwrap().to_string();
    let iss_w = created["issues"][0]["id"].as_str().unwrap().to_string();
    let iss_f = created["issues"][1]["id"].as_str().unwrap().to_string();
    let iss_c = created["issues"][2]["id"].as_str().unwrap().to_string();
    let iss_u = created["issues"][3]["id"].as_str().unwrap().to_string();

    let (code, _) = h.request(
        "POST",
        &format!("/projects/{project_id}/approve"),
        Some(json!({ "status": "approved" })),
    );
    assert_eq!(code, 200);

    let enqueue = |issue_id: &str, agent_name: &str| -> String {
        let (code, wf) = h.request(
            "POST",
            "/workflows",
            Some(json!({
                "name": format!("Single {agent_name}"),
                "enabled": true,
                "steps": [{
                    "step_key": "run",
                    "name": "Run",
                    "step_kind": "agent",
                    "agent_name": agent_name,
                    "prompt_template": "Run {{issue.id}}",
                    "is_entry": true
                }],
                "edges": []
            })),
        );
        assert_eq!(code, 201, "create workflow: {wf}");
        let wf_id = wf["workflow"]["id"].as_str().unwrap();
        let (code, started) = h.request(
            "POST",
            &format!("/workflows/{wf_id}/start"),
            Some(json!({ "issue_id": issue_id })),
        );
        assert_eq!(code, 201, "start workflow: {started}");
        started["run"]["id"]
            .as_str()
            .or_else(|| started["entry_run"]["id"].as_str())
            .unwrap_or_else(|| panic!("no run id in {started}"))
            .to_string()
    };

    // Missing profile is skipped loudly pointing to Settings
    let missing_run_id = enqueue(&iss_w, "no-such-profile");
    let missing_out = h.run_worker_once();
    let missing_stderr = String::from_utf8_lossy(&missing_out.stderr);
    assert!(missing_stderr.contains("Settings"), "stderr: {missing_stderr}");
    let (_, missing_check) = h.request("GET", &format!("/runs/{missing_run_id}"), None);
    assert_eq!(missing_check["status"].as_str(), Some("queued"));
    h.request("POST", &format!("/runs/{missing_run_id}/cancel"), None);

    // 1. flag-warning -> completed + warning comment
    let r_warn_id = enqueue(&iss_w, &warn_id);
    h.run_worker_once();
    let (_, r_warn_after) = h.request("GET", &format!("/runs/{r_warn_id}"), None);
    assert_eq!(r_warn_after["status"].as_str(), Some("completed"));
    let (_, w_comments) = h.request("GET", &format!("/issues/{iss_w}/comments"), None);
    assert!(
        w_comments
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["body"].as_str().unwrap_or("").contains("[FLAGGED WARNING]"))
    );

    // 2. flag-fail -> failed + single [FLAGGED ERROR] comment (no duplicate!)
    let r_fail_id = enqueue(&iss_f, &fail_id);
    h.run_worker_once();
    let (_, r_fail_after) = h.request("GET", &format!("/runs/{r_fail_id}"), None);
    assert_eq!(r_fail_after["status"].as_str(), Some("failed"));
    let (_, f_comments) = h.request("GET", &format!("/issues/{iss_f}/comments"), None);
    let flagged_count = f_comments
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["body"].as_str().unwrap_or("").contains("[FLAGGED ERROR]"))
        .count();
    assert_eq!(flagged_count, 1, "expected exactly 1 flagged error comment");

    // 3. crash -> failed with stderr sentinel
    let r_crash_id = enqueue(&iss_c, &crash_id);
    h.run_worker_once();
    let (_, r_crash_after) = h.request("GET", &format!("/runs/{r_crash_id}"), None);
    assert_eq!(r_crash_after["status"].as_str(), Some("failed"));
    assert!(
        r_crash_after["error"]
            .as_str()
            .unwrap_or("")
            .contains("fatal dummy crash sentinel")
    );
    let (log_code, logs_resp) = h.request("GET", &format!("/runs/{r_crash_id}/logs?after=0"), None);
    assert_eq!(log_code, 200, "get run logs: {logs_resp}");
    assert!(
        logs_resp["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["text"].as_str().unwrap_or("").contains("fatal dummy crash sentinel")),
        "expected crash sentinel in in-memory logs: {logs_resp}"
    );
    let next_seq = logs_resp["next_seq"].as_u64().unwrap();
    let (_, empty_after) = h.request(
        "GET",
        &format!("/runs/{r_crash_id}/logs?after={next_seq}"),
        None,
    );
    assert_eq!(empty_after["lines"].as_array().unwrap().len(), 0);

    // 4. unknown agent_type -> failed pointing to Settings
    let r_unk_id = enqueue(&iss_u, &unknown_type_id);
    h.run_worker_once();
    let (_, r_unk_after) = h.request("GET", &format!("/runs/{r_unk_id}"), None);
    assert_eq!(r_unk_after["status"].as_str(), Some("failed"));
    assert!(
        r_unk_after["error"]
            .as_str()
            .unwrap_or("")
            .contains("Settings")
    );
}
