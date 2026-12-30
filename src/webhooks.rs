//! Inbound webhooks for GitHub, Linear, and generic JSON payloads with HMAC-SHA256 verification and
//! label-based Workflow delegation.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::automation::{self, EnqueueRun, Run, WorkflowRun};
use crate::db::{DbError, DbRow};
use crate::state::{RunOutcome, WebhookSource, WorkflowRunStatus};
use crate::store::{Issue, IssueDraft, IssuePatch, Store, WorkError, parse_col};

const WEBHOOK_COLUMNS: &str = "id, name, enabled, source, project_id, label_filter, \
    workflow_id, agent_name, prompt_template, created_by, created_at, updated_at";

const WEBHOOK_SECRET_COLUMNS: &str = "id, name, enabled, source, signing_secret, project_id, \
    label_filter, workflow_id, agent_name, prompt_template, created_by, created_at, updated_at";

fn default_true() -> bool {
    true
}

fn default_source() -> WebhookSource {
    WebhookSource::Generic
}

/// Public representation of an inbound Webhook. Deliberately omits `signing_secret`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Webhook {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub source: WebhookSource,
    pub project_id: Option<String>,
    pub label_filter: Option<String>,
    pub workflow_id: Option<String>,
    pub agent_name: Option<String>,
    pub prompt_template: String,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Returned only when creating a Webhook so the caller can copy `signing_secret` once.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebhookCreated {
    pub webhook: Webhook,
    pub signing_secret: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WebhookInput {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_source")]
    pub source: WebhookSource,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub label_filter: Option<String>,
    #[serde(default)]
    pub workflow_id: Option<String>,
    #[serde(default)]
    pub agent_name: Option<String>,
    #[serde(default)]
    pub prompt_template: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct WebhookPatch {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub source: Option<WebhookSource>,
    #[serde(default, deserialize_with = "double_option")]
    pub project_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub label_filter: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub workflow_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub agent_name: Option<Option<String>>,
    pub prompt_template: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct WebhookHeaders<'a> {
    pub github_sig: Option<&'a str>,
    pub github_event: Option<&'a str>,
    pub linear_sig: Option<&'a str>,
    pub monkeys_sig: Option<&'a str>,
    pub secret_header: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebhookOutcome {
    pub accepted: bool,
    pub ignored: bool,
    pub reason: Option<String>,
    pub issue: Option<Issue>,
    pub run: Option<Run>,
    pub workflow_run: Option<WorkflowRun>,
}

struct ParsedPayload {
    title: Option<String>,
    body: String,
    labels: Vec<String>,
    url: Option<String>,
    issue_id: Option<String>,
    prompt: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrReviewState {
    Approved,
    ChangesRequested,
}

enum PrGateSignal {
    Review {
        pr_urls: Vec<String>,
        state: PrReviewState,
        comment: String,
    },
    Check {
        pr_urls: Vec<String>,
        conclusion: String,
        detail_url: Option<String>,
        name: String,
    },
}

// -----------------------------------------------------------------------------
// HMAC-SHA256 (RFC 2104)
// -----------------------------------------------------------------------------

/// Computes HMAC-SHA256 using `sha2::Sha256` without extra dependencies.
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        key_block[..32].copy_from_slice(&hashed);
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
    inner.update(msg);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn verify_hmac_hex(secret: &str, raw_body: &str, provided_hex: &str) -> bool {
    let expected = hex_encode(&hmac_sha256(secret.as_bytes(), raw_body.as_bytes()));
    let provided = provided_hex.trim().to_ascii_lowercase();
    constant_time_eq(expected.as_bytes(), provided.as_bytes())
}

fn verify_signature(
    source: WebhookSource,
    secret: &str,
    headers: &WebhookHeaders<'_>,
    raw_body: &str,
) -> bool {
    match source {
        WebhookSource::Github => headers
            .github_sig
            .and_then(|sig| sig.strip_prefix("sha256="))
            .is_some_and(|hex| verify_hmac_hex(secret, raw_body, hex)),
        WebhookSource::Linear => headers
            .linear_sig
            .is_some_and(|hex| verify_hmac_hex(secret, raw_body, hex)),
        WebhookSource::Generic => {
            let sig_ok = headers
                .monkeys_sig
                .and_then(|sig| sig.strip_prefix("sha256="))
                .is_some_and(|hex| verify_hmac_hex(secret, raw_body, hex));
            let header_ok = headers
                .secret_header
                .is_some_and(|value| constant_time_eq(value.as_bytes(), secret.as_bytes()));
            sig_ok || header_ok
        }
    }
}

// -----------------------------------------------------------------------------
// CRUD
// -----------------------------------------------------------------------------

pub fn create_webhook(
    store: &Store,
    input: &WebhookInput,
    actor: &str,
    now: i64,
) -> Result<WebhookCreated, WorkError> {
    let label_filter = clean_opt(input.label_filter.as_deref());
    let workflow_id = clean_opt(input.workflow_id.as_deref());
    let agent_name = clean_opt(input.agent_name.as_deref());
    validate_webhook_fields(
        store,
        &input.name,
        input.project_id.as_deref(),
        workflow_id,
        agent_name,
    )?;

    let id = new_id("WHK");
    let signing_secret = format!("whsec_{}", uuid::Uuid::new_v4().simple());
    store.db().execute(
        "INSERT INTO webhooks (
             id, name, enabled, source, signing_secret, project_id, label_filter,
             workflow_id, agent_name, prompt_template, created_by, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
        &[
            id.as_str().into(),
            input.name.as_str().into(),
            input.enabled.into(),
            input.source.into(),
            signing_secret.as_str().into(),
            input.project_id.as_deref().into(),
            label_filter.into(),
            workflow_id.into(),
            agent_name.into(),
            input.prompt_template.as_str().into(),
            actor.into(),
            now.into(),
        ],
    )?;
    let webhook = get_webhook(store, &id)?;
    Ok(WebhookCreated {
        webhook,
        signing_secret,
    })
}

pub fn list_webhooks(store: &Store) -> Result<Vec<Webhook>, WorkError> {
    let sql = format!("SELECT {WEBHOOK_COLUMNS} FROM webhooks ORDER BY created_at, id");
    Ok(store.db().query_all(&sql, &[], webhook_from_row)?)
}

pub fn get_webhook(store: &Store, id: &str) -> Result<Webhook, WorkError> {
    let sql = format!("SELECT {WEBHOOK_COLUMNS} FROM webhooks WHERE id = ?1");
    store
        .db()
        .query_opt(&sql, &[id.into()], webhook_from_row)?
        .ok_or_else(|| WorkError::NotFound(id.to_string()))
}

pub fn update_webhook(
    store: &Store,
    id: &str,
    patch: &WebhookPatch,
    now: i64,
) -> Result<Webhook, WorkError> {
    let current = get_webhook(store, id)?;
    let name = patch.name.as_deref().unwrap_or(&current.name);
    let enabled = patch.enabled.unwrap_or(current.enabled);
    let source = patch.source.unwrap_or(current.source);
    let project_id = match &patch.project_id {
        Some(value) => value.as_deref(),
        None => current.project_id.as_deref(),
    };
    let label_filter = match &patch.label_filter {
        Some(value) => clean_opt(value.as_deref()),
        None => current.label_filter.as_deref(),
    };
    let workflow_id = match &patch.workflow_id {
        Some(value) => clean_opt(value.as_deref()),
        None => current.workflow_id.as_deref(),
    };
    let agent_name = match &patch.agent_name {
        Some(value) => clean_opt(value.as_deref()),
        None => current.agent_name.as_deref(),
    };
    let prompt_template = patch
        .prompt_template
        .as_deref()
        .unwrap_or(&current.prompt_template);

    validate_webhook_fields(store, name, project_id, workflow_id, agent_name)?;

    store.db().execute(
        "UPDATE webhooks SET
             name = ?2, enabled = ?3, source = ?4, project_id = ?5, label_filter = ?6,
             workflow_id = ?7, agent_name = ?8, prompt_template = ?9, updated_at = ?10
         WHERE id = ?1",
        &[
            id.into(),
            name.into(),
            enabled.into(),
            source.into(),
            project_id.into(),
            label_filter.into(),
            workflow_id.into(),
            agent_name.into(),
            prompt_template.into(),
            now.into(),
        ],
    )?;
    get_webhook(store, id)
}

pub fn delete_webhook(store: &Store, id: &str) -> Result<(), WorkError> {
    let changed = store
        .db()
        .execute("DELETE FROM webhooks WHERE id = ?1", &[id.into()])?;
    if changed == 0 {
        return Err(WorkError::NotFound(id.to_string()));
    }
    Ok(())
}

// -----------------------------------------------------------------------------
// Inbound Delivery
// -----------------------------------------------------------------------------

pub fn receive(
    store: &Store,
    id: &str,
    headers: &WebhookHeaders<'_>,
    raw_body: &str,
    now: i64,
) -> Result<WebhookOutcome, WorkError> {
    let (webhook, signing_secret) = get_webhook_with_secret(store, id)?;
    if !webhook.enabled {
        return Err(WorkError::Conflict(format!("webhook {id} is disabled")));
    }
    if !verify_signature(webhook.source, &signing_secret, headers, raw_body) {
        return Err(WorkError::Invalid("invalid webhook signature".to_string()));
    }

    let payload_json: Value = serde_json::from_str(raw_body)
        .map_err(|error| WorkError::Invalid(format!("invalid webhook JSON: {error}")))?;

    let actor = format!("webhook:{}", webhook.name);

    // GitHub PR review and CI check events target an existing waiting Workflow by attached PR URL,
    // bypassing label_filter because GitHub check_suite/review payloads rarely carry Issue labels.
    if webhook.source == WebhookSource::Github
        && let Some(signal) = parse_github_pr_gate_signal(headers.github_event, &payload_json)
    {
        if let Some(outcome) = handle_pr_gate_signal(store, &webhook, &signal, &actor, now)? {
            return Ok(outcome);
        }
        if matches!(
            headers.github_event,
            Some("pull_request_review" | "check_suite")
        ) {
            return Ok(WebhookOutcome {
                accepted: true,
                ignored: true,
                reason: Some("no waiting workflow matched PR URL".to_string()),
                issue: None,
                run: None,
                workflow_run: None,
            });
        }
    }

    let parsed = match parse_payload(webhook.source, headers, &payload_json) {
        Ok(Some(payload)) => payload,
        Ok(None) => {
            return Ok(WebhookOutcome {
                accepted: true,
                ignored: true,
                reason: Some("event or action ignored".to_string()),
                issue: None,
                run: None,
                workflow_run: None,
            });
        }
        Err(reason) => {
            return Ok(WebhookOutcome {
                accepted: true,
                ignored: true,
                reason: Some(reason),
                issue: None,
                run: None,
                workflow_run: None,
            });
        }
    };

    if let Some(required_label) = clean_opt(webhook.label_filter.as_deref())
        && !parsed
            .labels
            .iter()
            .any(|label| label.eq_ignore_ascii_case(required_label))
    {
        return Ok(WebhookOutcome {
            accepted: true,
            ignored: true,
            reason: Some("label filter did not match".to_string()),
            issue: None,
            run: None,
            workflow_run: None,
        });
    }

    let issue = resolve_issue(store, &webhook, &parsed, &actor, now)?;

    if let Some(wf_id) = clean_opt(webhook.workflow_id.as_deref()) {
        if automation::has_active_workflow_run(store, wf_id, &issue.id)? {
            return Ok(WebhookOutcome {
                accepted: true,
                ignored: true,
                reason: Some("workflow already active for issue".to_string()),
                issue: Some(issue),
                run: None,
                workflow_run: None,
            });
        }
        let (wf_run, run) = automation::start_workflow(store, wf_id, &issue.id, &actor, now)?;
        store.record_event(
            issue.project.as_deref(),
            Some(&issue.id),
            &actor,
            "webhook_triggered",
            &serde_json::json!({
                "webhook_id": webhook.id,
                "source": webhook.source,
                "workflow_id": wf_id,
                "workflow_run_id": wf_run.id,
                "run_id": run.id,
            }),
            now,
        )?;
        return Ok(WebhookOutcome {
            accepted: true,
            ignored: false,
            reason: None,
            issue: Some(issue),
            run: Some(run),
            workflow_run: Some(wf_run),
        });
    }

    let agent_name = clean_opt(webhook.agent_name.as_deref()).ok_or_else(|| {
        WorkError::Invalid("webhook has neither workflow_id nor agent_name".to_string())
    })?;
    let project = issue
        .project
        .as_deref()
        .and_then(|id| store.project(id).ok());
    let mut prompt =
        automation::render_prompt(&webhook.prompt_template, &issue, None, project.as_ref());
    if let Some(extra) = clean_opt(parsed.prompt.as_deref()) {
        if prompt.trim().is_empty() {
            prompt = extra.to_string();
        } else {
            prompt.push_str("\n\n");
            prompt.push_str(extra);
        }
    }

    let run = automation::enqueue_run(
        store,
        &EnqueueRun {
            trigger_kind: "webhook",
            trigger_id: Some(&webhook.id),
            project_id: issue.project.as_deref(),
            issue_id: Some(&issue.id),
            agent_name,
            prompt: &prompt,
            ..EnqueueRun::default()
        },
        now,
    )?;
    store.record_event(
        issue.project.as_deref(),
        Some(&issue.id),
        &actor,
        "webhook_triggered",
        &serde_json::json!({
            "webhook_id": webhook.id,
            "source": webhook.source,
            "run_id": run.id,
        }),
        now,
    )?;
    Ok(WebhookOutcome {
        accepted: true,
        ignored: false,
        reason: None,
        issue: Some(issue),
        run: Some(run),
        workflow_run: None,
    })
}

fn parse_payload(
    source: WebhookSource,
    headers: &WebhookHeaders<'_>,
    payload: &Value,
) -> Result<Option<ParsedPayload>, String> {
    match source {
        WebhookSource::Github => parse_github_payload(headers.github_event, payload),
        WebhookSource::Linear => parse_linear_payload(payload),
        WebhookSource::Generic => Ok(Some(parse_generic_payload(payload))),
    }
}

fn parse_github_pr_gate_signal(
    event_header: Option<&str>,
    payload: &Value,
) -> Option<PrGateSignal> {
    let event = event_header?;
    let action = payload.get("action").and_then(Value::as_str).unwrap_or("");
    match event {
        "pull_request_review" => {
            if action != "submitted" {
                return None;
            }
            let review = payload.get("review")?;
            let state = match review
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str()
            {
                "changes_requested" => PrReviewState::ChangesRequested,
                "approved" => PrReviewState::Approved,
                _ => return None,
            };
            let pr = payload.get("pull_request")?;
            let mut pr_urls = Vec::new();
            for key in ["html_url", "url"] {
                if let Some(u) = pr
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    pr_urls.push(u.to_string());
                }
            }
            if pr_urls.is_empty() {
                return None;
            }
            let default_comment = match state {
                PrReviewState::ChangesRequested => "PR review requested changes.",
                PrReviewState::Approved => "PR review approved.",
            };
            let comment = review
                .get("body")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default_comment)
                .to_string();
            Some(PrGateSignal::Review {
                pr_urls,
                state,
                comment,
            })
        }
        "check_suite" => {
            if action != "completed" {
                return None;
            }
            let suite = payload.get("check_suite")?;
            let conclusion = suite
                .get("conclusion")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            if !matches!(
                conclusion.as_str(),
                "failure" | "timed_out" | "cancelled" | "success"
            ) {
                return None;
            }
            let pr_urls = extract_pr_urls(suite.get("pull_requests"));
            if pr_urls.is_empty() {
                return None;
            }
            let detail_url = suite
                .get("html_url")
                .or_else(|| suite.get("url"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let name = suite
                .get("app")
                .and_then(|app| app.get("name"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("CI checks")
                .to_string();
            Some(PrGateSignal::Check {
                pr_urls,
                conclusion,
                detail_url,
                name,
            })
        }
        "workflow_run" => {
            if action != "completed" {
                return None;
            }
            let wf = payload.get("workflow_run")?;
            let conclusion = wf
                .get("conclusion")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            if !matches!(
                conclusion.as_str(),
                "failure" | "timed_out" | "cancelled" | "success"
            ) {
                return None;
            }
            let mut pr_urls = extract_pr_urls(wf.get("pull_requests"));
            if pr_urls.is_empty()
                && let Some(url) = wf
                    .get("html_url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                pr_urls.push(url.to_string());
            }
            if pr_urls.is_empty() {
                return None;
            }
            let detail_url = wf
                .get("html_url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let name = wf
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("workflow")
                .to_string();
            Some(PrGateSignal::Check {
                pr_urls,
                conclusion,
                detail_url,
                name,
            })
        }
        _ => None,
    }
}

fn extract_pr_urls(raw: Option<&Value>) -> Vec<String> {
    let mut urls = Vec::new();
    let Some(items) = raw.and_then(Value::as_array) else {
        return urls;
    };
    for item in items {
        for key in ["html_url", "url"] {
            if let Some(u) = item
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                && !urls.iter().any(|existing| existing == u)
            {
                urls.push(u.to_string());
            }
        }
    }
    urls
}

/// Normalizes GitHub PR URLs across `html_url` (`/owner/repo/pull/N`) and API `url` (`/repos/owner/repo/pulls/N`).
fn normalize_github_pr_url(url: &str) -> Vec<String> {
    let clean = url
        .trim()
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/');
    let mut candidates = Vec::new();
    if !clean.is_empty() {
        candidates.push(clean.to_string());
    }
    if let Some(rest) = clean
        .strip_prefix("https://api.github.com/repos/")
        .or_else(|| clean.strip_prefix("http://api.github.com/repos/"))
    {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() == 4
            && parts[2] == "pulls"
            && !parts[3].is_empty()
            && parts[3].chars().all(|c| c.is_ascii_digit())
        {
            let html = format!(
                "https://github.com/{}/{}/pull/{}",
                parts[0], parts[1], parts[3]
            );
            if !candidates.contains(&html) {
                candidates.push(html);
            }
        }
    } else if let Some(rest) = clean
        .strip_prefix("https://github.com/")
        .or_else(|| clean.strip_prefix("http://github.com/"))
    {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() == 4
            && parts[2] == "pull"
            && !parts[3].is_empty()
            && parts[3].chars().all(|c| c.is_ascii_digit())
        {
            let api = format!(
                "https://api.github.com/repos/{}/{}/pulls/{}",
                parts[0], parts[1], parts[3]
            );
            if !candidates.contains(&api) {
                candidates.push(api);
            }
        }
    }
    candidates
}

fn find_issue_by_pr_urls(store: &Store, pr_urls: &[String]) -> Result<Option<Issue>, WorkError> {
    for raw_url in pr_urls {
        for candidate in normalize_github_pr_url(raw_url) {
            if let Some(issue) = store.find_issue_by_attachment_url(&candidate)? {
                return Ok(Some(issue));
            }
        }
    }
    Ok(None)
}

fn handle_pr_gate_signal(
    store: &Store,
    webhook: &Webhook,
    signal: &PrGateSignal,
    actor: &str,
    now: i64,
) -> Result<Option<WebhookOutcome>, WorkError> {
    let pr_urls = match signal {
        PrGateSignal::Review { pr_urls, .. } | PrGateSignal::Check { pr_urls, .. } => pr_urls,
    };
    let Some(issue) = find_issue_by_pr_urls(store, pr_urls)? else {
        return Ok(None);
    };

    let waiting_runs: Vec<WorkflowRun> =
        automation::list_workflow_runs(store, None, Some(&issue.id))?
            .into_iter()
            .filter(|wr| wr.status == WorkflowRunStatus::Waiting)
            .collect();
    let preferred_wf = clean_opt(webhook.workflow_id.as_deref());
    let Some(wf_run) = preferred_wf
        .and_then(|wf_id| waiting_runs.iter().find(|wr| wr.workflow_id == wf_id))
        .or_else(|| waiting_runs.first())
        .cloned()
    else {
        return Ok(None);
    };

    // Scope review/check readiness to the current wait cycle via the strictly increasing event id
    // so approvals or green checks from an earlier iteration cannot leak across a loop-back.
    let existing_events = store.events_for_issue(&issue.id)?;
    let since_event_id = existing_events
        .iter()
        .filter(|e| {
            e.kind == "workflow_waiting"
                && e.detail.get("workflow_run_id").and_then(Value::as_str)
                    == Some(wf_run.id.as_str())
        })
        .map(|e| e.id)
        .max()
        .unwrap_or(0);

    match signal {
        PrGateSignal::Review {
            state: PrReviewState::ChangesRequested,
            comment,
            ..
        } => {
            let (updated_wf, next_run, _) = automation::signal_workflow_run(
                store,
                &wf_run.id,
                RunOutcome::ChangesRequested,
                Some(comment),
                actor,
                now,
            )?;
            Ok(Some(WebhookOutcome {
                accepted: true,
                ignored: false,
                reason: None,
                issue: Some(issue),
                run: next_run,
                workflow_run: Some(updated_wf),
            }))
        }
        PrGateSignal::Check {
            conclusion,
            detail_url,
            name,
            ..
        } if conclusion != "success" => {
            let mut comment = format!("CI check `{name}` finished with `{conclusion}`.");
            if let Some(url) = detail_url.as_deref() {
                comment.push('\n');
                comment.push_str(url);
            }
            let (updated_wf, next_run, _) = automation::signal_workflow_run(
                store,
                &wf_run.id,
                RunOutcome::ChangesRequested,
                Some(&comment),
                actor,
                now,
            )?;
            Ok(Some(WebhookOutcome {
                accepted: true,
                ignored: false,
                reason: None,
                issue: Some(issue),
                run: next_run,
                workflow_run: Some(updated_wf),
            }))
        }
        PrGateSignal::Review {
            state: PrReviewState::Approved,
            comment,
            ..
        } => {
            store.record_event(
                issue.project.as_deref(),
                Some(&issue.id),
                actor,
                "pr_gate_review",
                &serde_json::json!({
                    "workflow_run_id": wf_run.id,
                    "state": "approved",
                    "comment": comment,
                }),
                now,
            )?;
            let (has_approval, has_green_checks, approval_comment) =
                pr_gate_readiness(store, &issue.id, &wf_run.id, since_event_id)?;
            if has_approval && has_green_checks {
                let msg = approval_comment.as_deref().unwrap_or(comment);
                let (updated_wf, next_run, _) = automation::signal_workflow_run(
                    store,
                    &wf_run.id,
                    RunOutcome::Approved,
                    Some(msg),
                    actor,
                    now,
                )?;
                Ok(Some(WebhookOutcome {
                    accepted: true,
                    ignored: false,
                    reason: None,
                    issue: Some(issue),
                    run: next_run,
                    workflow_run: Some(updated_wf),
                }))
            } else {
                Ok(Some(WebhookOutcome {
                    accepted: true,
                    ignored: false,
                    reason: Some("waiting for checks/approval".to_string()),
                    issue: Some(issue),
                    run: None,
                    workflow_run: Some(wf_run),
                }))
            }
        }
        PrGateSignal::Check {
            conclusion,
            detail_url,
            name,
            ..
        } => {
            store.record_event(
                issue.project.as_deref(),
                Some(&issue.id),
                actor,
                "pr_gate_check",
                &serde_json::json!({
                    "workflow_run_id": wf_run.id,
                    "conclusion": conclusion,
                    "name": name,
                    "url": detail_url,
                }),
                now,
            )?;
            let (has_approval, has_green_checks, approval_comment) =
                pr_gate_readiness(store, &issue.id, &wf_run.id, since_event_id)?;
            if has_approval && has_green_checks {
                let msg = approval_comment
                    .as_deref()
                    .unwrap_or("Checks green and PR approved.");
                let (updated_wf, next_run, _) = automation::signal_workflow_run(
                    store,
                    &wf_run.id,
                    RunOutcome::Approved,
                    Some(msg),
                    actor,
                    now,
                )?;
                Ok(Some(WebhookOutcome {
                    accepted: true,
                    ignored: false,
                    reason: None,
                    issue: Some(issue),
                    run: next_run,
                    workflow_run: Some(updated_wf),
                }))
            } else {
                Ok(Some(WebhookOutcome {
                    accepted: true,
                    ignored: false,
                    reason: Some("waiting for checks/approval".to_string()),
                    issue: Some(issue),
                    run: None,
                    workflow_run: Some(wf_run),
                }))
            }
        }
    }
}

fn pr_gate_readiness(
    store: &Store,
    issue_id: &str,
    wf_run_id: &str,
    since_event_id: i64,
) -> Result<(bool, bool, Option<String>), WorkError> {
    let events = store.events_for_issue(issue_id)?;
    let mut has_approval = false;
    let mut has_green_checks = false;
    let mut approval_comment = None;
    for event in events {
        if event.id <= since_event_id {
            continue;
        }
        if event.detail.get("workflow_run_id").and_then(Value::as_str) != Some(wf_run_id) {
            continue;
        }
        if event.kind == "pr_gate_review"
            && event.detail.get("state").and_then(Value::as_str) == Some("approved")
        {
            has_approval = true;
            if let Some(comment) = event.detail.get("comment").and_then(Value::as_str) {
                approval_comment = Some(comment.to_string());
            }
        } else if event.kind == "pr_gate_check"
            && event.detail.get("conclusion").and_then(Value::as_str) == Some("success")
        {
            has_green_checks = true;
        }
    }
    Ok((has_approval, has_green_checks, approval_comment))
}

fn parse_github_payload(
    event_header: Option<&str>,
    payload: &Value,
) -> Result<Option<ParsedPayload>, String> {
    let event = event_header.unwrap_or("issues");
    let action = payload.get("action").and_then(Value::as_str).unwrap_or("");
    match event {
        "issues" => {
            if !matches!(action, "opened" | "labeled" | "reopened") {
                return Err(format!("ignored github issues action '{action}'"));
            }
            let obj = payload
                .get("issue")
                .ok_or_else(|| "missing github 'issue' payload".to_string())?;
            Ok(Some(ParsedPayload {
                title: obj.get("title").and_then(Value::as_str).map(str::to_string),
                body: obj
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                labels: extract_named_labels(obj.get("labels")),
                url: obj
                    .get("html_url")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                issue_id: None,
                prompt: None,
            }))
        }
        "pull_request" => {
            if !matches!(action, "opened" | "labeled") {
                return Err(format!("ignored github pull_request action '{action}'"));
            }
            let obj = payload
                .get("pull_request")
                .ok_or_else(|| "missing github 'pull_request' payload".to_string())?;
            Ok(Some(ParsedPayload {
                title: obj.get("title").and_then(Value::as_str).map(str::to_string),
                body: obj
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                labels: extract_named_labels(obj.get("labels")),
                url: obj
                    .get("html_url")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                issue_id: None,
                prompt: None,
            }))
        }
        "workflow_run" => {
            let obj = payload
                .get("workflow_run")
                .ok_or_else(|| "missing github 'workflow_run' payload".to_string())?;
            let conclusion = obj.get("conclusion").and_then(Value::as_str).unwrap_or("");
            if action != "completed" || conclusion != "failure" {
                return Err(format!(
                    "ignored github workflow_run action '{action}' conclusion '{conclusion}'"
                ));
            }
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("workflow");
            let branch = obj
                .get("head_branch")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let url = obj
                .get("html_url")
                .and_then(Value::as_str)
                .map(str::to_string);
            let body = format!(
                "GitHub Actions workflow `{name}` failed on branch `{branch}`.\n{}",
                url.as_deref().unwrap_or("")
            );
            Ok(Some(ParsedPayload {
                title: Some(format!("CI failure: {name}")),
                body: body.trim().to_string(),
                labels: extract_named_labels(payload.get("labels")),
                url,
                issue_id: None,
                prompt: None,
            }))
        }
        other => Err(format!("ignored github event '{other}'")),
    }
}

fn parse_linear_payload(payload: &Value) -> Result<Option<ParsedPayload>, String> {
    let kind = payload.get("type").and_then(Value::as_str).unwrap_or("");
    let action = payload.get("action").and_then(Value::as_str).unwrap_or("");
    if kind != "Issue" || !matches!(action, "create" | "update") {
        return Err(format!(
            "ignored linear event type '{kind}' action '{action}'"
        ));
    }
    let data = payload
        .get("data")
        .ok_or_else(|| "missing linear 'data' payload".to_string())?;
    let url = payload
        .get("url")
        .or_else(|| data.get("url"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(Some(ParsedPayload {
        title: data
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string),
        body: data
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        labels: extract_named_labels(data.get("labels")),
        url,
        issue_id: None,
        prompt: None,
    }))
}

fn parse_generic_payload(payload: &Value) -> ParsedPayload {
    let labels = payload
        .get("labels")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.as_str()
                        .or_else(|| item.get("name").and_then(Value::as_str))
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default();
    ParsedPayload {
        title: payload
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string),
        body: payload
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        labels,
        url: payload
            .get("url")
            .and_then(Value::as_str)
            .map(str::to_string),
        issue_id: payload
            .get("issue_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        prompt: payload
            .get("prompt")
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

fn extract_named_labels(raw: Option<&Value>) -> Vec<String> {
    raw.and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.get("name")
                        .and_then(Value::as_str)
                        .or_else(|| item.as_str())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn resolve_issue(
    store: &Store,
    webhook: &Webhook,
    parsed: &ParsedPayload,
    actor: &str,
    now: i64,
) -> Result<Issue, WorkError> {
    if let Some(issue_id) = clean_opt(parsed.issue_id.as_deref()) {
        let existing = store.issue(issue_id)?;
        return merge_labels(store, existing, &parsed.labels, now);
    }
    if let Some(url) = clean_opt(parsed.url.as_deref())
        && let Some(existing) = store.find_issue_by_attachment_url(url)?
    {
        return merge_labels(store, existing, &parsed.labels, now);
    }

    let title = clean_opt(parsed.title.as_deref())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Webhook: {}", webhook.name));
    let issue = store.create_issue_in(
        &IssueDraft {
            title: &title,
            body: &parsed.body,
            project: webhook.project_id.as_deref(),
            labels: &parsed.labels,
            ..IssueDraft::default()
        },
        now,
    )?;
    if let Some(url) = clean_opt(parsed.url.as_deref()) {
        let label = format!("{} webhook", webhook.source);
        let _ = store.attach_url(&issue.id, url, &label, actor, now);
    }
    Ok(issue)
}

fn merge_labels(
    store: &Store,
    existing: Issue,
    incoming: &[String],
    now: i64,
) -> Result<Issue, WorkError> {
    let mut merged = existing.labels.clone();
    let mut changed = false;
    for label in incoming {
        if !merged.iter().any(|item| item.eq_ignore_ascii_case(label)) {
            merged.push(label.clone());
            changed = true;
        }
    }
    if !changed {
        return Ok(existing);
    }
    let (updated, _) = store.update_issue(
        &existing.id,
        &IssuePatch {
            labels: Some(merged),
            ..IssuePatch::default()
        },
        now,
    )?;
    Ok(updated)
}

// -----------------------------------------------------------------------------
// Validation & Row Helpers
// -----------------------------------------------------------------------------

fn validate_webhook_fields(
    store: &Store,
    name: &str,
    project_id: Option<&str>,
    workflow_id: Option<&str>,
    agent_name: Option<&str>,
) -> Result<(), WorkError> {
    if name.trim().is_empty() {
        return Err(WorkError::Invalid(
            "webhook name must not be empty".to_string(),
        ));
    }
    if let Some(pid) = project_id {
        store.project(pid)?;
    }
    if let Some(wf_id) = workflow_id {
        automation::get_workflow(store, wf_id)?;
    }
    if workflow_id.is_none() && agent_name.is_none() {
        return Err(WorkError::Invalid(
            "webhook requires either workflow_id or agent_name".to_string(),
        ));
    }
    Ok(())
}

fn get_webhook_with_secret(store: &Store, id: &str) -> Result<(Webhook, String), WorkError> {
    let sql = format!("SELECT {WEBHOOK_SECRET_COLUMNS} FROM webhooks WHERE id = ?1");
    store
        .db()
        .query_opt(&sql, &[id.into()], webhook_secret_from_row)?
        .ok_or_else(|| WorkError::NotFound(id.to_string()))
}

fn webhook_from_row(row: &DbRow) -> Result<Webhook, DbError> {
    Ok(Webhook {
        id: row.get_string(0)?,
        name: row.get_string(1)?,
        enabled: row.get_bool(2)?,
        source: parse_col(WebhookSource::parse(&row.get_string(3)?))?,
        project_id: row.get_opt_string(4)?,
        label_filter: row.get_opt_string(5)?,
        workflow_id: row.get_opt_string(6)?,
        agent_name: row.get_opt_string(7)?,
        prompt_template: row.get_string(8)?,
        created_by: row.get_string(9)?,
        created_at: row.get_i64(10)?,
        updated_at: row.get_i64(11)?,
    })
}

fn webhook_secret_from_row(row: &DbRow) -> Result<(Webhook, String), DbError> {
    let secret = row.get_string(4)?;
    let webhook = Webhook {
        id: row.get_string(0)?,
        name: row.get_string(1)?,
        enabled: row.get_bool(2)?,
        source: parse_col(WebhookSource::parse(&row.get_string(3)?))?,
        project_id: row.get_opt_string(5)?,
        label_filter: row.get_opt_string(6)?,
        workflow_id: row.get_opt_string(7)?,
        agent_name: row.get_opt_string(8)?,
        prompt_template: row.get_string(9)?,
        created_by: row.get_string(10)?,
        created_at: row.get_i64(11)?,
        updated_at: row.get_i64(12)?,
    };
    Ok((webhook, secret))
}

fn clean_opt(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

fn new_id(prefix: &str) -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}-{}", &raw[..8])
}

/// Distinguishes a missing JSON field (`None`) from an explicit `null` (`Some(None)`) and a value (`Some(Some(v))`).
fn double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::{WorkflowEdgeInput, WorkflowInput, WorkflowStepInput, create_workflow};
    use crate::state::{IssueState, RunOutcome, StepKind};

    fn sample_workflow(store: &Store) -> String {
        create_workflow(
            store,
            &WorkflowInput {
                name: "Auto-fix".to_string(),
                description: "Fix and review".to_string(),
                enabled: true,
                project_id: None,
                trigger_state: None,
                max_loops: 2,
                budget_usd: None,
                steps: vec![
                    WorkflowStepInput {
                        step_key: "fix".to_string(),
                        name: "Fix".to_string(),
                        step_kind: StepKind::Agent,
                        check_kind: None,
                        sub_workflow_id: None,
                        agent_name: "builder".to_string(),
                        prompt_template: "Fix {{issue.title}}".to_string(),
                        enter_state: Some(IssueState::InProgress),
                        is_entry: true,
                        pos_x: 0.0,
                        pos_y: 0.0,
                    },
                    WorkflowStepInput {
                        step_key: "review".to_string(),
                        name: "Review".to_string(),
                        step_kind: StepKind::Agent,
                        check_kind: None,
                        sub_workflow_id: None,
                        agent_name: "reviewer".to_string(),
                        prompt_template: "Review {{issue.title}}".to_string(),
                        enter_state: Some(IssueState::InReview),
                        is_entry: false,
                        pos_x: 200.0,
                        pos_y: 0.0,
                    },
                ],
                edges: vec![WorkflowEdgeInput {
                    from_step: "fix".to_string(),
                    to_step: Some("review".to_string()),
                    on_outcome: RunOutcome::Done,
                    set_state: None,
                    label: "done".to_string(),
                    max_traversals: None,
                }],
            },
            "sam",
            1_000,
        )
        .unwrap()
        .workflow
        .id
    }

    #[test]
    fn hmac_sha256_matches_rfc4231_test_vector() {
        let key = b"Jefe";
        let data = b"what do ya want for nothing?";
        let digest = hex_encode(&hmac_sha256(key, data));
        assert_eq!(
            digest,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn webhook_get_and_list_never_serialize_signing_secret() {
        let store = Store::in_memory().unwrap();
        let created = create_webhook(
            &store,
            &WebhookInput {
                name: "Hook".to_string(),
                enabled: true,
                source: WebhookSource::Github,
                project_id: None,
                label_filter: None,
                workflow_id: None,
                agent_name: Some("builder".to_string()),
                prompt_template: String::new(),
            },
            "sam",
            1_000,
        )
        .unwrap();
        assert!(created.signing_secret.starts_with("whsec_"));

        let fetched = get_webhook(&store, &created.webhook.id).unwrap();
        let json = serde_json::to_string(&fetched).unwrap();
        assert!(!json.contains("signing_secret"));
        assert!(!json.contains(&created.signing_secret));

        let listed = serde_json::to_string(&list_webhooks(&store).unwrap()).unwrap();
        assert!(!listed.contains("signing_secret"));
        assert!(!listed.contains(&created.signing_secret));
    }

    #[test]
    fn github_webhook_verifies_hmac_filters_labels_deduplicates_url_and_delegates_to_workflow() {
        let store = Store::in_memory().unwrap();
        let project = store.create_project("Repo", "", "", "sam", 1_000).unwrap();
        let wf_id = sample_workflow(&store);
        let created = create_webhook(
            &store,
            &WebhookInput {
                name: "GH Issues".to_string(),
                enabled: true,
                source: WebhookSource::Github,
                project_id: Some(project.id.clone()),
                label_filter: Some("auto-fix".to_string()),
                workflow_id: Some(wf_id.clone()),
                agent_name: None,
                prompt_template: String::new(),
            },
            "sam",
            1_000,
        )
        .unwrap();
        let secret = &created.signing_secret;

        let matching_body = serde_json::json!({
            "action": "opened",
            "issue": {
                "title": "Panic on empty input",
                "body": "Steps to reproduce...",
                "html_url": "https://github.com/phin-tech/demo/issues/42",
                "labels": [{ "name": "bug" }, { "name": "Auto-Fix" }]
            }
        })
        .to_string();
        let bad_sig = receive(
            &store,
            &created.webhook.id,
            &WebhookHeaders {
                github_sig: Some("sha256=deadbeef"),
                github_event: Some("issues"),
                ..WebhookHeaders::default()
            },
            &matching_body,
            1_010,
        );
        assert!(matches!(bad_sig, Err(WorkError::Invalid(_))));

        // Non-matching label is accepted and ignored without creating an issue.
        let non_matching_body = serde_json::json!({
            "action": "opened",
            "issue": {
                "title": "Docs typo",
                "body": "Minor typo",
                "html_url": "https://github.com/phin-tech/demo/issues/43",
                "labels": [{ "name": "documentation" }]
            }
        })
        .to_string();
        let nm_sig = format!(
            "sha256={}",
            hex_encode(&hmac_sha256(
                secret.as_bytes(),
                non_matching_body.as_bytes()
            ))
        );
        let ignored = receive(
            &store,
            &created.webhook.id,
            &WebhookHeaders {
                github_sig: Some(&nm_sig),
                github_event: Some("issues"),
                ..WebhookHeaders::default()
            },
            &non_matching_body,
            1_020,
        )
        .unwrap();
        assert!(ignored.accepted);
        assert!(ignored.ignored);
        assert!(ignored.issue.is_none());
        assert!(store.issues().unwrap().is_empty());

        // Matching label creates an issue, attaches its URL, and starts the workflow.
        let sig = format!(
            "sha256={}",
            hex_encode(&hmac_sha256(secret.as_bytes(), matching_body.as_bytes()))
        );
        let outcome = receive(
            &store,
            &created.webhook.id,
            &WebhookHeaders {
                github_sig: Some(&sig),
                github_event: Some("issues"),
                ..WebhookHeaders::default()
            },
            &matching_body,
            1_030,
        )
        .unwrap();
        assert!(outcome.accepted);
        assert!(!outcome.ignored);
        let issue = outcome.issue.unwrap();
        assert_eq!(issue.title, "Panic on empty input");
        assert_eq!(issue.project.as_deref(), Some(project.id.as_str()));
        assert!(outcome.workflow_run.is_some());
        assert_eq!(outcome.run.unwrap().trigger_kind, "workflow");
        assert_eq!(
            store
                .find_issue_by_attachment_url("https://github.com/phin-tech/demo/issues/42")
                .unwrap()
                .map(|i| i.id),
            Some(issue.id.clone())
        );

        // Redelivery with same URL deduplicates the issue and active workflow run.
        let redelivery = serde_json::json!({
            "action": "labeled",
            "issue": {
                "title": "Panic on empty input",
                "body": "Steps to reproduce...",
                "html_url": "https://github.com/phin-tech/demo/issues/42",
                "labels": [{ "name": "bug" }, { "name": "auto-fix" }, { "name": "urgent" }]
            }
        })
        .to_string();
        let redel_sig = format!(
            "sha256={}",
            hex_encode(&hmac_sha256(secret.as_bytes(), redelivery.as_bytes()))
        );
        let dup = receive(
            &store,
            &created.webhook.id,
            &WebhookHeaders {
                github_sig: Some(&redel_sig),
                github_event: Some("issues"),
                ..WebhookHeaders::default()
            },
            &redelivery,
            1_040,
        )
        .unwrap();
        assert!(dup.accepted);
        assert!(dup.ignored);
        assert_eq!(store.issues().unwrap().len(), 1);
        assert!(
            store
                .issue(&issue.id)
                .unwrap()
                .labels
                .iter()
                .any(|l| l == "urgent")
        );
        assert_eq!(
            automation::list_workflow_runs(&store, Some(&wf_id), Some(&issue.id))
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn linear_webhook_verifies_signature_and_delegates_by_label_to_workflow() {
        let store = Store::in_memory().unwrap();
        let wf_id = sample_workflow(&store);
        let created = create_webhook(
            &store,
            &WebhookInput {
                name: "Linear Triage".to_string(),
                enabled: true,
                source: WebhookSource::Linear,
                project_id: None,
                label_filter: Some("agent-ready".to_string()),
                workflow_id: Some(wf_id),
                agent_name: None,
                prompt_template: String::new(),
            },
            "sam",
            1_000,
        )
        .unwrap();

        let body = serde_json::json!({
            "action": "create",
            "type": "Issue",
            "url": "https://linear.app/phin/issue/PHN-123",
            "data": {
                "title": "Add webhook verification",
                "description": "Verify Linear-Signature header.",
                "labels": [{ "name": "agent-ready" }, { "name": "backend" }]
            }
        })
        .to_string();
        let sig = hex_encode(&hmac_sha256(
            created.signing_secret.as_bytes(),
            body.as_bytes(),
        ));

        let outcome = receive(
            &store,
            &created.webhook.id,
            &WebhookHeaders {
                linear_sig: Some(&sig),
                ..WebhookHeaders::default()
            },
            &body,
            1_050,
        )
        .unwrap();
        assert!(outcome.accepted);
        assert!(!outcome.ignored);
        let issue = outcome.issue.unwrap();
        assert_eq!(issue.title, "Add webhook verification");
        assert_eq!(issue.body, "Verify Linear-Signature header.");
        assert!(outcome.workflow_run.is_some());
        assert_eq!(
            store
                .find_issue_by_attachment_url("https://linear.app/phin/issue/PHN-123")
                .unwrap()
                .map(|i| i.id),
            Some(issue.id)
        );
    }

    #[test]
    fn generic_webhook_accepts_secret_header_or_hmac_and_enqueues_run() {
        let store = Store::in_memory().unwrap();
        let created = create_webhook(
            &store,
            &WebhookInput {
                name: "Generic Hook".to_string(),
                enabled: true,
                source: WebhookSource::Generic,
                project_id: None,
                label_filter: None,
                workflow_id: None,
                agent_name: Some("builder".to_string()),
                prompt_template: "Handle {{issue.title}}".to_string(),
            },
            "sam",
            1_000,
        )
        .unwrap();

        let body = serde_json::json!({
            "title": "Check alert",
            "body": "Latency spike",
            "prompt": "Investigate p99."
        })
        .to_string();

        let outcome = receive(
            &store,
            &created.webhook.id,
            &WebhookHeaders {
                secret_header: Some(&created.signing_secret),
                ..WebhookHeaders::default()
            },
            &body,
            1_060,
        )
        .unwrap();
        assert!(outcome.accepted);
        assert!(!outcome.ignored);
        let run = outcome.run.unwrap();
        assert_eq!(run.trigger_kind, "webhook");
        assert_eq!(run.agent_name, "builder");
        assert_eq!(run.prompt, "Handle Check alert\n\nInvestigate p99.");

        // Disabling refuses deliveries with Conflict.
        let disabled = update_webhook(
            &store,
            &created.webhook.id,
            &WebhookPatch {
                enabled: Some(false),
                ..WebhookPatch::default()
            },
            1_070,
        )
        .unwrap();
        assert!(!disabled.enabled);
        let err = receive(
            &store,
            &created.webhook.id,
            &WebhookHeaders {
                secret_header: Some(&created.signing_secret),
                ..WebhookHeaders::default()
            },
            &body,
            1_080,
        );
        assert!(matches!(err, Err(WorkError::Conflict(_))));
        delete_webhook(&store, &created.webhook.id).unwrap();
        assert!(matches!(
            get_webhook(&store, &created.webhook.id),
            Err(WorkError::NotFound(_))
        ));
    }
}
