//! Streamable HTTP MCP (JSON-RPC 2.0) server handler for `infinite-monkeys`.
//!
//! Exposes Plans (`Project` + spec), Collaborative Review, Workflows, Swarming, Schedules, Webhooks,
//! and durable Runs over `POST /mcp`. All business rules delegate to `store`, `plan`, `automation`, and `webhooks`.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::automation::{self, FinishRunInput, ScheduleInput, SwarmSliceInput};
use crate::plan::{
    self, CreatePlanInput, ResolveSpecCommentInput, ReviewRequest, StartBuildRequest,
};
use crate::state::{ApprovalStatus, RunOutcome, RunStatus, WorkflowRunStatus};
use crate::store::{Event, ProjectPatch, Store, WorkError};
use crate::webhooks::{self, WebhookInput};

const PROTOCOL_VERSION: &str = "2025-06-18";
const DEFAULT_LEASE_SECS: i64 = 900;
const MAX_LEASE_SECS: i64 = 86_400;
const DEFAULT_RUN_LIMIT: usize = 50;
const MAX_RUN_LIMIT: usize = 500;

const SERVER_INSTRUCTIONS: &str = "\
Infinite Monkeys coordinates multi-agent software Plans, collaborative Spec reviews, Workflows, Swarming, Schedules, and Runs.\n\
- Plans: Create a Plan with `create_plan`, collaborate on `spec` via `get_plan_review` / `submit_plan_spec` / `resolve_spec_comment`, approve with `approve_plan`, and export with `export_plan`.\n\
- Rich Specs: Project `spec` Markdown renders with CommonMark + GFM, inline `mermaid` diagrams, and safe images.\n\
- Execution: Start a Plan's multi-step Workflow with `start_build` (runs implement -> code_review -> create_pr -> ci_and_pr_gate -> fix_pr -> merge). Use `swarm_plan` only for opt-in parallel slice execution.\n\
- Runs & Usage: Pull queued work with `next_run` (or `claim_run`) and finish with `finish_run`. Always include `usage` (`model`, `input_tokens`, `output_tokens`, `cache_read_tokens`, optional `cost_usd`) so cost rollups stay accurate.\n\
- In-Session Events: Use `subscribe_events` / `unsubscribe_events` (SSE stream on `GET /mcp`), `wait_for_event` (long-poll wake-up with `after_event_id` cursor), and `set_wakeup_timer` (one-shot `timer_fired` wake-up) instead of polling or cold-restarting.";

/// JSON-RPC notification method pushed for matching in-session events.
pub const EVENT_NOTIFICATION_METHOD: &str = "notifications/monkeys/event";
/// Maximum long-poll wait seconds for `wait_for_plan_review`.
pub(crate) const MAX_PLAN_WAIT_SECONDS: u64 = 20;
/// Default long-poll wait seconds for `wait_for_event`.
pub(crate) const DEFAULT_EVENT_WAIT_SECONDS: u64 = 20;
/// Maximum long-poll wait seconds for `wait_for_event`.
pub(crate) const MAX_EVENT_WAIT_SECONDS: u64 = 60;
/// Maximum delay for `set_wakeup_timer` (1 hour).
pub(crate) const MAX_TIMER_DELAY_SECONDS: u64 = 3600;
const DEFAULT_EVENT_LIMIT: usize = 20;
const MAX_EVENT_LIMIT: usize = 100;
const MAX_RECENT_EVENTS: usize = 512;
const SSE_CHANNEL_CAPACITY: usize = 128;

/// Filter applied to persisted and live events for subscriptions and `wait_for_event`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_kinds: Vec<String>,
}

impl EventFilter {
    pub fn matches(&self, event: &Event) -> bool {
        if let Some(ref pid) = self.project_id
            && event.project.as_deref() != Some(pid.as_str())
        {
            return false;
        }
        if let Some(ref wf_id) = self.workflow_run_id
            && event.workflow_run_id.as_deref() != Some(wf_id.as_str())
        {
            return false;
        }
        if !self.event_kinds.is_empty() && !self.event_kinds.iter().any(|k| k == &event.kind) {
            return false;
        }
        true
    }
}

/// Public metadata returned by `subscribe_events`.
#[derive(Debug, Clone, Serialize)]
pub struct SubscriptionInfo {
    pub subscription_id: String,
    pub agent: String,
    pub project_id: Option<String>,
    pub workflow_run_id: Option<String>,
    pub event_kinds: Vec<String>,
    pub last_event_id: i64,
    pub notification_method: &'static str,
    pub sse_url: String,
}

struct EventSubscription {
    agent: String,
    filter: EventFilter,
    last_event_id: i64,
    ephemeral: bool,
    sse_tx: Option<SyncSender<Value>>,
}

/// One-shot timer queued in `EventHub` that emits a `timer_fired` (or custom) event when due.
#[derive(Debug, Clone)]
pub struct ScheduledTimer {
    pub timer_id: String,
    pub actor: String,
    pub project_id: Option<String>,
    pub workflow_run_id: Option<String>,
    pub run_id: Option<String>,
    pub event_kind: String,
    pub label: Option<String>,
    pub payload: Value,
    pub fire_at: Instant,
    pub fires_at_unix: i64,
    pub delay_seconds: u64,
}

#[derive(Default)]
struct EventHubInner {
    seq: u64,
    recent: VecDeque<(u64, Event)>,
    subscriptions: HashMap<String, EventSubscription>,
    timers: Vec<ScheduledTimer>,
    synthetic_event_id: i64,
    timer_thread_started: bool,
}

/// In-memory broadcast bus, subscription registry, and one-shot timer scheduler for MCP events.
///
/// Lock ordering invariant: callers may hold `Mutex<Store>` when invoking `publish`, so `EventHub`
/// methods MUST NEVER acquire `Mutex<Store>` while holding `self.inner`.
pub struct EventHub {
    inner: Mutex<EventHubInner>,
    cvar: Condvar,
}

impl Default for EventHub {
    fn default() -> Self {
        Self::new()
    }
}

impl EventHub {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(EventHubInner::default()),
            cvar: Condvar::new(),
        }
    }

    /// Starts the background timer loop attached to a weak reference to the server's `SharedStore`.
    pub fn start_timer_thread(self: &Arc<Self>, store: Weak<(Mutex<Store>, Condvar)>) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.timer_thread_started {
            return;
        }
        guard.timer_thread_started = true;
        drop(guard);
        let hub = Arc::clone(self);
        std::thread::spawn(move || hub.run_timer_loop(Some(store)));
    }

    fn ensure_standalone_timer_thread(self: &Arc<Self>) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.timer_thread_started {
            return;
        }
        guard.timer_thread_started = true;
        drop(guard);
        let hub = Arc::clone(self);
        std::thread::spawn(move || hub.run_timer_loop(None));
    }

    /// Publishes an event to buffered waiters and connected SSE subscription streams.
    pub fn publish(&self, event: Event) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.seq += 1;
        let seq = guard.seq;
        if guard.recent.len() >= MAX_RECENT_EVENTS {
            guard.recent.pop_front();
        }
        guard.recent.push_back((seq, event.clone()));
        if event.id > guard.synthetic_event_id {
            guard.synthetic_event_id = event.id;
        }

        let mut disconnected = Vec::new();
        for (id, sub) in &mut guard.subscriptions {
            if !sub.filter.matches(&event) {
                continue;
            }
            if let Some(ref tx) = sub.sse_tx {
                let frame = format_event_notification(&event, Some(id));
                match tx.try_send(frame) {
                    Ok(()) => {
                        sub.last_event_id = sub.last_event_id.max(event.id);
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        disconnected.push(id.clone());
                    }
                    Err(TrySendError::Full(_)) => {}
                }
            }
        }
        for id in disconnected {
            if let Some(sub) = guard.subscriptions.get_mut(&id) {
                if sub.ephemeral {
                    guard.subscriptions.remove(&id);
                } else {
                    sub.sse_tx = None;
                }
            }
        }
        self.cvar.notify_all();
    }

    /// Registers a named subscription owned by `agent`.
    pub fn subscribe(
        &self,
        agent: &str,
        filter: EventFilter,
        last_event_id: i64,
    ) -> SubscriptionInfo {
        let id = format!("sub-{}", uuid::Uuid::new_v4().simple());
        let info = SubscriptionInfo {
            subscription_id: id.clone(),
            agent: agent.to_string(),
            project_id: filter.project_id.clone(),
            workflow_run_id: filter.workflow_run_id.clone(),
            event_kinds: filter.event_kinds.clone(),
            last_event_id,
            notification_method: EVENT_NOTIFICATION_METHOD,
            sse_url: format!("/mcp?subscription_id={id}"),
        };
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.subscriptions.insert(
            id,
            EventSubscription {
                agent: agent.to_string(),
                filter,
                last_event_id,
                ephemeral: false,
                sse_tx: None,
            },
        );
        info
    }

    /// Removes a subscription owned by `agent`. Returns `true` if a matching subscription existed.
    pub fn unsubscribe(&self, agent: &str, subscription_id: &str) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let owned = guard
            .subscriptions
            .get(subscription_id)
            .is_some_and(|sub| sub.agent == agent);
        if owned {
            guard.subscriptions.remove(subscription_id);
            true
        } else {
            false
        }
    }

    /// Returns `(filter, last_event_id)` for a subscription owned by `agent`.
    pub fn get_subscription(
        &self,
        agent: &str,
        subscription_id: &str,
    ) -> Option<(EventFilter, i64)> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let sub = guard.subscriptions.get(subscription_id)?;
        if sub.agent != agent {
            return None;
        }
        Some((sub.filter.clone(), sub.last_event_id))
    }

    /// Advances the stored cursor for a subscription owned by `agent`.
    pub fn advance_subscription(&self, agent: &str, subscription_id: &str, event_id: i64) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(sub) = guard.subscriptions.get_mut(subscription_id)
            && sub.agent == agent
            && event_id > sub.last_event_id
        {
            sub.last_event_id = event_id;
        }
    }

    /// Attaches an SSE stream receiver to an existing subscription owned by `agent`.
    pub fn attach_sse(
        self: &Arc<Self>,
        agent: &str,
        subscription_id: &str,
        replay_events: Vec<Event>,
    ) -> Option<(Receiver<Value>, SseSubscriptionGuard)> {
        let (tx, rx) = mpsc::sync_channel(SSE_CHANNEL_CAPACITY);
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let sub = guard.subscriptions.get_mut(subscription_id)?;
        if sub.agent != agent {
            return None;
        }
        for ev in replay_events {
            if tx
                .try_send(format_event_notification(&ev, Some(subscription_id)))
                .is_ok()
            {
                sub.last_event_id = sub.last_event_id.max(ev.id);
            }
        }
        sub.sse_tx = Some(tx);
        Some((
            rx,
            SseSubscriptionGuard {
                hub: Arc::clone(self),
                subscription_id: subscription_id.to_string(),
                ephemeral: false,
            },
        ))
    }

    /// Creates an ephemeral SSE subscription for a direct `GET /mcp` stream.
    pub fn attach_ephemeral_sse(
        self: &Arc<Self>,
        agent: &str,
        filter: EventFilter,
        last_event_id: i64,
        replay_events: Vec<Event>,
    ) -> (String, Receiver<Value>, SseSubscriptionGuard) {
        let id = format!("sub-{}", uuid::Uuid::new_v4().simple());
        let (tx, rx) = mpsc::sync_channel(SSE_CHANNEL_CAPACITY);
        let mut cursor = last_event_id;
        for ev in replay_events {
            if tx
                .try_send(format_event_notification(&ev, Some(&id)))
                .is_ok()
            {
                cursor = cursor.max(ev.id);
            }
        }
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.subscriptions.insert(
            id.clone(),
            EventSubscription {
                agent: agent.to_string(),
                filter,
                last_event_id: cursor,
                ephemeral: true,
                sse_tx: Some(tx),
            },
        );
        (
            id.clone(),
            rx,
            SseSubscriptionGuard {
                hub: Arc::clone(self),
                subscription_id: id,
                ephemeral: true,
            },
        )
    }

    /// Blocks on `EventHub`'s own condvar (never holding `Mutex<Store>`) until a matching event with
    /// `id > after_event_id` is published or `deadline` expires.
    pub fn wait_for_matching_in_hub(
        &self,
        after_event_id: i64,
        filter: &EventFilter,
        deadline: Instant,
        limit: usize,
    ) -> Vec<Event> {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            let matched: Vec<Event> = guard
                .recent
                .iter()
                .filter(|(_, ev)| ev.id > after_event_id && filter.matches(ev))
                .take(limit.max(1))
                .map(|(_, ev)| ev.clone())
                .collect();
            if !matched.is_empty() {
                return matched;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Vec::new();
            }
            let (next_guard, _) = self
                .cvar
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|p| p.into_inner());
            guard = next_guard;
        }
    }

    /// Schedules a one-shot wake-up timer on `EventHub`.
    pub fn schedule_timer(self: &Arc<Self>, timer: ScheduledTimer) {
        self.ensure_standalone_timer_thread();
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.timers.push(timer);
        self.cvar.notify_all();
    }

    fn run_timer_loop(self: Arc<Self>, store_weak: Option<Weak<(Mutex<Store>, Condvar)>>) {
        loop {
            let due = {
                let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                let now_inst = Instant::now();
                if guard.timers.is_empty() {
                    if let Some(ref weak) = store_weak
                        && weak.strong_count() == 0
                    {
                        return;
                    }
                    let _ = self.cvar.wait_timeout(guard, Duration::from_secs(5));
                    continue;
                }
                let next_fire = guard.timers.iter().map(|t| t.fire_at).min().unwrap();
                if next_fire > now_inst {
                    let wait = next_fire.saturating_duration_since(now_inst);
                    let _ = self.cvar.wait_timeout(guard, wait);
                    continue;
                }
                let mut ready = Vec::new();
                let mut pending = Vec::new();
                for timer in guard.timers.drain(..) {
                    if timer.fire_at <= now_inst {
                        ready.push(timer);
                    } else {
                        pending.push(timer);
                    }
                }
                guard.timers = pending;
                ready
            };

            for timer in due {
                let detail = json!({
                    "timer_id": timer.timer_id,
                    "label": timer.label,
                    "delay_seconds": timer.delay_seconds,
                    "payload": timer.payload,
                });
                let now_unix = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|elapsed| elapsed.as_secs() as i64)
                    .unwrap_or(timer.fires_at_unix);
                if let Some(shared) = store_weak.as_ref().and_then(Weak::upgrade) {
                    let (store_lock, store_cvar) = &*shared;
                    let recorded = {
                        let store = store_lock
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner());
                        store.record_event(
                            timer.project_id.as_deref(),
                            timer.workflow_run_id.as_deref(),
                            timer.run_id.as_deref(),
                            &timer.actor,
                            &timer.event_kind,
                            &detail,
                            now_unix,
                        )
                    };
                    match recorded {
                        Ok(_) => store_cvar.notify_all(),
                        Err(err) => {
                            eprintln!("wakeup timer {} persist failed: {err}", timer.timer_id);
                            self.publish_synthetic_timer_event(&timer, detail, now_unix);
                        }
                    }
                } else {
                    self.publish_synthetic_timer_event(&timer, detail, now_unix);
                }
            }
        }
    }

    fn publish_synthetic_timer_event(&self, timer: &ScheduledTimer, detail: Value, now_unix: i64) {
        let id = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.synthetic_event_id += 1;
            guard.synthetic_event_id
        };
        self.publish(Event {
            id,
            project: timer.project_id.clone(),
            workflow_run_id: timer.workflow_run_id.clone(),
            run_id: timer.run_id.clone(),
            actor: timer.actor.clone(),
            kind: timer.event_kind.clone(),
            detail,
            created_at: now_unix,
        });
    }
}

/// Detaches (or removes if ephemeral) an SSE channel when its reader drops.
pub struct SseSubscriptionGuard {
    hub: Arc<EventHub>,
    subscription_id: String,
    ephemeral: bool,
}

impl Drop for SseSubscriptionGuard {
    fn drop(&mut self) {
        let mut guard = self.hub.inner.lock().unwrap_or_else(|p| p.into_inner());
        if self.ephemeral {
            guard.subscriptions.remove(&self.subscription_id);
        } else if let Some(sub) = guard.subscriptions.get_mut(&self.subscription_id) {
            sub.sse_tx = None;
        }
    }
}

/// Formats a single JSON-RPC 2.0 notification frame for an event.
pub fn format_event_notification(event: &Event, subscription_id: Option<&str>) -> Value {
    let mut params = Map::new();
    if let Some(sub_id) = subscription_id {
        params.insert("subscription_id".to_string(), json!(sub_id));
    }
    params.insert(
        "event".to_string(),
        serde_json::to_value(event).unwrap_or(Value::Null),
    );
    json!({
        "jsonrpc": "2.0",
        "method": EVENT_NOTIFICATION_METHOD,
        "params": Value::Object(params),
    })
}

#[cfg(test)]
pub fn handle(store: &Store, agent: &str, body: &str, now: i64) -> (u16, Value) {
    let (status, value, _webhooks, _mutated) = handle_with_webhooks(store, agent, body, now);
    (status, value)
}

pub fn handle_with_webhooks(
    store: &Store,
    agent: &str,
    body: &str,
    now: i64,
) -> (u16, Value, Vec<(String, Value)>, bool) {
    handle_with_hub(store, None, agent, body, now)
}

pub fn handle_with_hub(
    store: &Store,
    hub: Option<&Arc<EventHub>>,
    agent: &str,
    body: &str,
    now: i64,
) -> (u16, Value, Vec<(String, Value)>, bool) {
    let request: Value = match serde_json::from_str(body) {
        Ok(value) => value,
        Err(error) => {
            return (
                400,
                jsonrpc_error(Value::Null, -32700, format!("parse error: {error}")),
                Vec::new(),
                false,
            );
        }
    };

    let Some(object) = request.as_object() else {
        return (
            400,
            jsonrpc_error(Value::Null, -32600, "invalid request: expected JSON object"),
            Vec::new(),
            false,
        );
    };

    let method = match object.get("method").and_then(Value::as_str) {
        Some(method) => method,
        None => {
            let id = object.get("id").cloned().unwrap_or(Value::Null);
            return (
                400,
                jsonrpc_error(id, -32600, "invalid request: missing string 'method'"),
                Vec::new(),
                false,
            );
        }
    };

    let Some(id) = object.get("id").cloned() else {
        return (202, json!({}), Vec::new(), false);
    };
    if method == "notifications/initialized" {
        return (202, json!({}), Vec::new(), false);
    }

    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return (
            400,
            jsonrpc_error(id, -32600, "invalid request: jsonrpc must be \"2.0\""),
            Vec::new(),
            false,
        );
    }

    let params = object
        .get("params")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));

    let mut webhooks = Vec::new();
    let mut mutated = false;
    let outcome = match method {
        "initialize" => Ok(handle_initialize()),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(handle_tools_list()),
        "tools/call" => {
            handle_tools_call(store, hub, agent, &params, now, &mut webhooks, &mut mutated)
        }
        "resources/list" => Ok(handle_resources_list()),
        "resources/templates/list" => Ok(handle_resource_templates_list()),
        "resources/read" => handle_resources_read(store, &params, now),
        "prompts/list" => Ok(handle_prompts_list()),
        "prompts/get" => handle_prompts_get(store, &params),
        _ => Err((-32601, format!("method not found: {method}"))),
    };

    match outcome {
        Ok(result) => (200, jsonrpc_ok(id, result), webhooks, mutated),
        Err((code, message)) => (200, jsonrpc_error(id, code, message), webhooks, false),
    }
}

/// Parses a `tools/call` request for `wait_for_plan_review` so `src/lib.rs` can wait outside the global `Store` lock.
pub(crate) fn parse_wait_for_plan_review(body: &str) -> Option<(Value, String, Option<i64>, u64)> {
    let request: Value = serde_json::from_str(body).ok()?;
    if request.get("method").and_then(Value::as_str)? != "tools/call" {
        return None;
    }
    let id = request.get("id")?.clone();
    let params = request.get("params")?;
    if params.get("name").and_then(Value::as_str)? != "wait_for_plan_review" {
        return None;
    }
    let args = params.get("arguments")?;
    let project = args.get("project").and_then(Value::as_str)?.to_string();
    let after_version = args.get("after_version").and_then(Value::as_i64);
    let wait_seconds = args
        .get("wait_seconds")
        .and_then(Value::as_u64)
        .unwrap_or(MAX_PLAN_WAIT_SECONDS)
        .min(MAX_PLAN_WAIT_SECONDS);
    Some((id, project, after_version, wait_seconds))
}

pub(crate) fn format_wait_for_plan_review_reply(id: Value, value: &Value) -> Value {
    jsonrpc_ok(id, tool_ok(value))
}

/// Parsed `wait_for_event` tool call so `src/lib.rs` can block outside `Mutex<Store>`.
#[derive(Debug, Clone)]
pub(crate) struct WaitForEventRequest {
    pub rpc_id: Value,
    pub project_id: Option<String>,
    pub workflow_run_id: Option<String>,
    pub event_kinds: Option<Vec<String>>,
    pub after_event_id: Option<i64>,
    pub subscription_id: Option<String>,
    pub timeout_seconds: u64,
    pub limit: usize,
}

/// Parses a `tools/call` request for `wait_for_event` so `src/lib.rs` can wait outside the global `Store` lock.
pub(crate) fn parse_wait_for_event(body: &str) -> Option<WaitForEventRequest> {
    let request: Value = serde_json::from_str(body).ok()?;
    if request.get("method").and_then(Value::as_str)? != "tools/call" {
        return None;
    }
    let rpc_id = request.get("id")?.clone();
    let params = request.get("params")?;
    if params.get("name").and_then(Value::as_str)? != "wait_for_event" {
        return None;
    }
    let args = params
        .get("arguments")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let project_id = args
        .get("project_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let workflow_run_id = args
        .get("workflow_run_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let event_kinds = args
        .get("event_kinds")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });
    let after_event_id = args.get("after_event_id").and_then(Value::as_i64);
    let subscription_id = args
        .get("subscription_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let timeout_seconds = args
        .get("timeout_seconds")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_EVENT_WAIT_SECONDS)
        .min(MAX_EVENT_WAIT_SECONDS);
    let limit = args
        .get("limit")
        .and_then(Value::as_i64)
        .map(|n| n.clamp(1, MAX_EVENT_LIMIT as i64) as usize)
        .unwrap_or(DEFAULT_EVENT_LIMIT);
    Some(WaitForEventRequest {
        rpc_id,
        project_id,
        workflow_run_id,
        event_kinds,
        after_event_id,
        subscription_id,
        timeout_seconds,
        limit,
    })
}

pub(crate) fn format_wait_for_event_reply(id: Value, value: &Value) -> Value {
    jsonrpc_ok(id, tool_ok(value))
}

pub(crate) fn format_wait_for_event_error(id: Value, message: impl Into<String>) -> Value {
    jsonrpc_ok(id, tool_error(message))
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        },
    })
}

fn handle_initialize() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {
            "tools": {},
            "resources": {},
            "prompts": {},
            "logging": {},
            "experimental": {
                "events": {
                    "subscribe": true,
                    "notifications": EVENT_NOTIFICATION_METHOD,
                    "transport": "sse",
                    "streamPath": "/mcp",
                }
            }
        },
        "serverInfo": {
            "name": "infinite-monkeys",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": SERVER_INSTRUCTIONS,
    })
}

fn tool_def(name: &str, description: &str, read_only: bool, input_schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema,
        "annotations": {
            "readOnlyHint": read_only,
        },
    })
}

fn handle_tools_list() -> Value {
    json!({
        "tools": [
            tool_def(
                "list_projects",
                "List Plans (`projects`) with their active WorkflowRun summary.",
                true,
                json!({
                    "type": "object",
                    "properties": {
                        "include_archived": { "type": "boolean" }
                    },
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "show_project",
                "Inspect a Plan (`project`), its active WorkflowRun, workflow run history, and comments.",
                true,
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" }
                    },
                    "required": ["project"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "create_plan",
                "Create a new Plan (`project`) with an optional spec, repo, branch, workflow_id, merge_method, and agents.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "summary": { "type": "string" },
                        "spec": { "type": "string" },
                        "repo": { "type": "string" },
                        "default_branch": { "type": "string" },
                        "branch": { "type": "string" },
                        "workflow_id": { "type": "string" },
                        "merge_method": { "type": "string", "enum": ["squash", "merge", "rebase"] },
                        "review_agent": { "type": "string" },
                        "build_agent": { "type": "string" }
                    },
                    "required": ["name"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "update_plan",
                "Update a Plan's metadata, spec (with optional base_spec_version), repo, branch, pr_url, workflow_id, merge_method, or agents.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "name": { "type": "string" },
                        "summary": { "type": "string" },
                        "spec": { "type": "string" },
                        "base_spec_version": { "type": "integer" },
                        "status": { "type": "string", "enum": ["planned", "started", "paused", "completed", "canceled"] },
                        "repo": { "type": "string" },
                        "default_branch": { "type": "string" },
                        "branch": { "type": ["string", "null"] },
                        "pr_url": { "type": ["string", "null"] },
                        "workflow_id": { "type": ["string", "null"] },
                        "merge_method": { "type": "string", "enum": ["squash", "merge", "rebase"] },
                        "review_agent": { "type": ["string", "null"] },
                        "build_agent": { "type": ["string", "null"] }
                    },
                    "required": ["project"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "export_plan",
                "Render a Plan as Markdown.",
                true,
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" }
                    },
                    "required": ["project"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "archive_project",
                "Archive or unarchive a Plan.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "archived": { "type": "boolean" }
                    },
                    "required": ["project"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "get_plan_review",
                "Fetch a Plan's spec, revision history, inline spec_comments, and optional unified diff from after_version.",
                true,
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "after_version": { "type": "integer" }
                    },
                    "required": ["project"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "submit_plan_spec",
                "Submit a revised spec (with optimistic concurrency base_spec_version) and optionally resolve inline comments.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "spec": { "type": "string" },
                        "base_spec_version": { "type": "integer" },
                        "note": { "type": "string" },
                        "resolve_comments": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string" },
                                    "resolution_note": { "type": "string" }
                                },
                                "required": ["id"],
                                "additionalProperties": false
                            }
                        }
                    },
                    "required": ["project", "spec"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "resolve_spec_comment",
                "Resolve or reopen an inline spec comment on a Plan.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "comment_id": { "type": "string" },
                        "status": { "type": "string", "enum": ["open", "resolved"] },
                        "resolution_note": { "type": "string" }
                    },
                    "required": ["project", "comment_id"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "approve_plan",
                "Record a review decision (`approved`, `changes_requested`, or `draft`) on a Plan.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "status": { "type": "string", "enum": ["draft", "approved", "changes_requested"] },
                        "note": { "type": "string" }
                    },
                    "required": ["project", "status"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "wait_for_plan_review",
                "Long-poll until a Plan's spec_version advances past after_version (up to wait_seconds).",
                true,
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "after_version": { "type": "integer" },
                        "wait_seconds": { "type": "integer" }
                    },
                    "required": ["project"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "start_build",
                "Start the Plan's multi-step WorkflowRun (seeding the Default Plan Workflow if none is configured).",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "workflow_id": { "type": "string" },
                        "agent_name": { "type": "string" }
                    },
                    "required": ["project"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "swarm_plan",
                "Opt-in parallel fan-out: spawn concurrent child WorkflowRuns with isolated slice branches for a Plan.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "slice_workflow_id": { "type": "string" },
                        "slices": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "key": { "type": "string" },
                                    "title": { "type": "string" },
                                    "prompt": { "type": "string" }
                                },
                                "required": ["key", "title", "prompt"],
                                "additionalProperties": false
                            }
                        }
                    },
                    "required": ["project", "slices"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "comment_plan",
                "Post a comment on a Plan (optionally linked to a workflow_run_id or run_id).",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "body": { "type": "string" },
                        "workflow_run_id": { "type": "string" },
                        "run_id": { "type": "string" }
                    },
                    "required": ["project", "body"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "list_workflows",
                "List configured Workflows with their steps and edges.",
                true,
                json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ),
            tool_def(
                "start_workflow",
                "Start a specific Workflow on a Plan (`project_id`).",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "workflow_id": { "type": "string" },
                        "project_id": { "type": "string" }
                    },
                    "required": ["workflow_id", "project_id"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "list_workflow_runs",
                "List WorkflowRuns filtered optionally by project_id, workflow_id, or status.",
                true,
                json!({
                    "type": "object",
                    "properties": {
                        "project_id": { "type": "string" },
                        "workflow_id": { "type": "string" },
                        "status": { "type": "string" }
                    },
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "signal_workflow_run",
                "Signal a `waiting` WorkflowRun with an outcome and optional comment.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "workflow_run_id": { "type": "string" },
                        "outcome": { "type": "string", "enum": ["done", "approved", "changes_requested", "failed"] },
                        "comment": { "type": "string" }
                    },
                    "required": ["workflow_run_id", "outcome"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "list_runs",
                "List Runs newest first, optionally filtered by agent and status.",
                true,
                json!({
                    "type": "object",
                    "properties": {
                        "agent": { "type": "string" },
                        "status": { "type": "string", "enum": ["queued", "running", "completed", "failed", "canceled"] },
                        "limit": { "type": "integer" }
                    },
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "next_run",
                "Claim the oldest queued Run (or expired running Run) for the caller agent.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "lease_seconds": { "type": "integer" }
                    },
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "claim_run",
                "Claim a specific Run by id for the caller agent.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "run_id": { "type": "string" },
                        "lease_seconds": { "type": "integer" }
                    },
                    "required": ["run_id"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "finish_run",
                "Finish a claimed Run with outcome, optional comment, error, and usage metrics.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "run_id": { "type": "string" },
                        "outcome": { "type": "string", "enum": ["done", "approved", "changes_requested", "failed"] },
                        "comment": { "type": "string" },
                        "error": { "type": "string" },
                        "usage": {
                            "type": "object",
                            "properties": {
                                "model": { "type": "string" },
                                "input_tokens": { "type": "integer" },
                                "output_tokens": { "type": "integer" },
                                "cache_read_tokens": { "type": "integer" },
                                "cost_usd": { "type": "number" }
                            }
                        }
                    },
                    "required": ["run_id", "outcome"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "flag_error",
                "Record a structured error event/comment on a Plan and optionally fail the active Run.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "run_id": { "type": "string" },
                        "project": { "type": "string" },
                        "severity": { "type": "string" },
                        "message": { "type": "string" },
                        "fail_run": { "type": "boolean" }
                    },
                    "required": ["message"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "list_agent_profiles",
                "List configured agent profiles.",
                true,
                json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ),
            tool_def(
                "list_agent_types",
                "List configured declarative agent CLI types.",
                true,
                json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ),
            tool_def(
                "list_schedules",
                "List cron and Plan lifecycle-event Schedules.",
                true,
                json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ),
            tool_def(
                "create_schedule",
                "Create a cron or Plan lifecycle-event Schedule.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "enabled": { "type": "boolean" },
                        "kind": { "type": "string", "enum": ["cron", "event"] },
                        "cron_expr": { "type": "string" },
                        "project_id": { "type": "string" },
                        "agent_name": { "type": "string" },
                        "prompt_template": { "type": "string" },
                        "webhook_url": { "type": "string" },
                        "workflow_id": { "type": "string" },
                        "event_kind": { "type": "string", "enum": ["plan_approved", "plan_changes_requested", "plan_completed", "comment_created"] },
                        "mention_filter": { "type": "string" }
                    },
                    "required": ["name", "kind"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "trigger_schedule",
                "Manually trigger a Schedule right away.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "schedule_id": { "type": "string" },
                        "project_id": { "type": "string" }
                    },
                    "required": ["schedule_id"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "list_webhooks",
                "List configured inbound Webhooks (secrets omitted).",
                true,
                json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ),
            tool_def(
                "create_webhook",
                "Create an inbound Webhook and return its signing secret once.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "enabled": { "type": "boolean" },
                        "source": { "type": "string", "enum": ["generic", "github", "linear"] },
                        "project_id": { "type": "string" },
                        "label_filter": { "type": "string" },
                        "workflow_id": { "type": "string" },
                        "agent_name": { "type": "string" },
                        "prompt_template": { "type": "string" }
                    },
                    "required": ["name"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "subscribe_events",
                "Register an in-session event subscription so matching Plan/Workflow/Run/PR/timer events push `notifications/monkeys/event` over `GET /mcp` SSE.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "project_id": { "type": "string" },
                        "workflow_run_id": { "type": "string" },
                        "event_kinds": {
                            "type": "array",
                            "items": { "type": "string" }
                        },
                        "after_event_id": { "type": "integer" }
                    },
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "unsubscribe_events",
                "Remove an active in-session event subscription by `subscription_id`.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "subscription_id": { "type": "string" }
                    },
                    "required": ["subscription_id"],
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "wait_for_event",
                "Block (up to `timeout_seconds`, max 60) until a matching event or wake-up timer arrives, returning matching events and notification frames immediately.",
                true,
                json!({
                    "type": "object",
                    "properties": {
                        "project_id": { "type": "string" },
                        "workflow_run_id": { "type": "string" },
                        "event_kinds": {
                            "type": "array",
                            "items": { "type": "string" }
                        },
                        "after_event_id": { "type": "integer" },
                        "subscription_id": { "type": "string" },
                        "timeout_seconds": { "type": "integer", "minimum": 0, "maximum": 60 },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                    },
                    "additionalProperties": false
                }),
            ),
            tool_def(
                "set_wakeup_timer",
                "Schedule a one-shot wake-up event (`timer_fired` by default) after `delay_seconds` (0..=3600) to wake waiting agents and event subscribers.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "delay_seconds": { "type": "integer", "minimum": 0, "maximum": 3600 },
                        "label": { "type": "string" },
                        "payload": {},
                        "project_id": { "type": "string" },
                        "workflow_run_id": { "type": "string" },
                        "run_id": { "type": "string" },
                        "event_kind": { "type": "string" }
                    },
                    "required": ["delay_seconds"],
                    "additionalProperties": false
                }),
            ),
        ]
    })
}

fn is_read_only_tool(name: &str) -> bool {
    matches!(
        name,
        "list_projects"
            | "show_project"
            | "export_plan"
            | "get_plan_review"
            | "wait_for_plan_review"
            | "list_workflows"
            | "list_workflow_runs"
            | "list_runs"
            | "list_agent_profiles"
            | "list_agent_types"
            | "list_schedules"
            | "list_webhooks"
            | "wait_for_event"
    )
}

fn handle_tools_call(
    store: &Store,
    hub: Option<&Arc<EventHub>>,
    agent: &str,
    params: &Value,
    now: i64,
    webhooks: &mut Vec<(String, Value)>,
    mutated: &mut bool,
) -> Result<Value, (i64, String)> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err((-32602, "tools/call requires string 'name'".to_string()));
    };
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    if !args.is_object() {
        return Err((
            -32602,
            "tools/call 'arguments' must be a JSON object".to_string(),
        ));
    }

    match dispatch_tool(store, hub, agent, name, &args, now, webhooks) {
        Ok(value) => {
            if !is_read_only_tool(name) {
                *mutated = true;
            }
            Ok(tool_ok(&value))
        }
        Err(message) => Ok(tool_error(message)),
    }
}

fn tool_ok(value: &Value) -> Value {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": value,
        "isError": false,
    })
}

fn tool_error(message: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": message.into() }],
        "isError": true,
    })
}

fn dispatch_tool(
    store: &Store,
    hub: Option<&Arc<EventHub>>,
    agent: &str,
    name: &str,
    args: &Value,
    now: i64,
    webhooks: &mut Vec<(String, Value)>,
) -> Result<Value, String> {
    match name {
        "list_projects" => {
            let include_archived = opt_bool(args, "include_archived")?.unwrap_or(false);
            let projects = store
                .projects_filtered(include_archived)
                .map_err(err_text)?;
            let mut out = Vec::with_capacity(projects.len());
            for project in projects {
                let active_workflow_run =
                    automation::active_workflow_run_for_project(store, &project.id)
                        .map_err(err_text)?;
                let mut obj = serde_json::to_value(project).map_err(err_text)?;
                if let Some(map) = obj.as_object_mut() {
                    map.insert(
                        "active_workflow_run".to_string(),
                        serde_json::to_value(active_workflow_run).map_err(err_text)?,
                    );
                }
                out.push(obj);
            }
            Ok(Value::Array(out))
        }
        "show_project" => {
            let pid = req_str(args, "project")?;
            let project = store.project(pid).map_err(err_text)?;
            let active_workflow_run =
                automation::active_workflow_run_for_project(store, pid).map_err(err_text)?;
            let workflow_runs =
                automation::list_workflow_runs(store, Some(pid), None, None).map_err(err_text)?;
            let comments = store.comments(pid).map_err(err_text)?;
            Ok(json!({
                "project": project,
                "active_workflow_run": active_workflow_run,
                "workflow_runs": workflow_runs,
                "comments": comments,
            }))
        }
        "create_plan" => {
            let input: CreatePlanInput = serde_json::from_value(args.clone()).map_err(err_text)?;
            let project = plan::create_plan(store, &input, agent, now).map_err(err_text)?;
            serde_json::to_value(project).map_err(err_text)
        }
        "update_plan" => {
            let pid = req_str(args, "project")?;
            let patch: ProjectPatch = serde_json::from_value(args.clone()).map_err(err_text)?;
            let updated = store
                .update_project_by(pid, &patch, agent, now)
                .map_err(err_text)?;
            serde_json::to_value(updated).map_err(err_text)
        }
        "export_plan" => {
            let pid = req_str(args, "project")?;
            let markdown = plan::render_markdown(store, pid, now).map_err(err_text)?;
            Ok(json!({ "markdown": markdown }))
        }
        "archive_project" => {
            let pid = req_str(args, "project")?;
            let archived = opt_bool(args, "archived")?.unwrap_or(true);
            let project = store
                .set_project_archived(pid, archived, agent, now)
                .map_err(err_text)?;
            serde_json::to_value(project).map_err(err_text)
        }
        "get_plan_review" => {
            let pid = req_str(args, "project")?;
            let after_version = opt_i64(args, "after_version")?;
            let review = plan::get_plan_review(store, pid, after_version).map_err(err_text)?;
            serde_json::to_value(review).map_err(err_text)
        }
        "submit_plan_spec" => {
            let pid = req_str(args, "project")?;
            let spec = req_str(args, "spec")?.to_string();
            let base_spec_version = opt_i64(args, "base_spec_version")?;
            let note = opt_str(args, "note")?.map(str::to_string);
            let resolve_comments: Vec<ResolveSpecCommentInput> = args
                .get("resolve_comments")
                .cloned()
                .map(|v| serde_json::from_value(v).map_err(err_text))
                .transpose()?
                .unwrap_or_default();
            let (result, triggered) = plan::submit_review(
                store,
                pid,
                &ReviewRequest {
                    spec: Some(spec),
                    base_spec_version,
                    note,
                    resolve_comments,
                    ..ReviewRequest::default()
                },
                agent,
                now,
            )
            .map_err(err_text)?;
            collect_webhooks(webhooks, triggered);
            serde_json::to_value(result).map_err(err_text)
        }
        "resolve_spec_comment" => {
            let pid = req_str(args, "project")?;
            let cid = req_str(args, "comment_id")?;
            let status = opt_str(args, "status")?.unwrap_or("resolved");
            let note = opt_str(args, "resolution_note")?;
            let updated = plan::update_spec_comment(store, pid, cid, status, note, agent, now)
                .map_err(err_text)?;
            serde_json::to_value(updated).map_err(err_text)
        }
        "approve_plan" => {
            let pid = req_str(args, "project")?;
            let status_raw = req_str(args, "status")?;
            let status = ApprovalStatus::parse(status_raw).map_err(err_text)?;
            let note = opt_str(args, "note")?.map(str::to_string);
            let (result, triggered) = plan::submit_review(
                store,
                pid,
                &ReviewRequest {
                    status: Some(status),
                    note,
                    ..ReviewRequest::default()
                },
                agent,
                now,
            )
            .map_err(err_text)?;
            collect_webhooks(webhooks, triggered);
            serde_json::to_value(result).map_err(err_text)
        }
        "wait_for_plan_review" => {
            let pid = req_str(args, "project")?;
            let after_version = opt_i64(args, "after_version")?;
            let review = plan::get_plan_review(store, pid, after_version).map_err(err_text)?;
            serde_json::to_value(review).map_err(err_text)
        }
        "start_build" => {
            let pid = req_str(args, "project")?;
            let workflow_id = opt_str(args, "workflow_id")?.map(str::to_string);
            let agent_name = opt_str(args, "agent_name")?.map(str::to_string);
            let res = plan::start_build(
                store,
                pid,
                &StartBuildRequest {
                    workflow_id,
                    agent_name,
                    restart: false,
                },
                agent,
                now,
            )
            .map_err(err_text)?;
            serde_json::to_value(res).map_err(err_text)
        }
        "swarm_plan" => {
            let pid = req_str(args, "project")?;
            let slice_workflow_id = opt_str(args, "slice_workflow_id")?;
            let slices_raw = args
                .get("slices")
                .cloned()
                .ok_or_else(|| "missing required argument 'slices'".to_string())?;
            let slices: Vec<SwarmSliceInput> =
                serde_json::from_value(slices_raw).map_err(err_text)?;
            let (wf_run, children) =
                automation::swarm_plan(store, pid, &slices, slice_workflow_id, agent, now)
                    .map_err(err_text)?;
            Ok(json!({ "workflow_run": wf_run, "children": children }))
        }
        "comment_plan" => {
            let pid = req_str(args, "project")?;
            let body = req_str(args, "body")?;
            let wf_run_id = opt_str(args, "workflow_run_id")?;
            let run_id = opt_str(args, "run_id")?;
            let comment = store
                .comment(pid, wf_run_id, run_id, agent, body, now)
                .map_err(err_text)?;
            let project = store.project(pid).map_err(err_text)?;
            let triggered = automation::on_comment_created(store, &project, &comment, agent, now)
                .map_err(err_text)?;
            collect_webhooks(webhooks, triggered);
            serde_json::to_value(comment).map_err(err_text)
        }
        "list_workflows" => {
            let wfs = automation::list_workflows(store).map_err(err_text)?;
            serde_json::to_value(wfs).map_err(err_text)
        }
        "start_workflow" => {
            let wf_id = req_str(args, "workflow_id")?;
            let pid = req_str(args, "project_id")?;
            let (wf_run, run) =
                automation::start_workflow(store, wf_id, pid, agent, now).map_err(err_text)?;
            Ok(json!({ "workflow_run": wf_run, "run": run }))
        }
        "list_workflow_runs" => {
            let pid = opt_str(args, "project_id")?;
            let wf_id = opt_str(args, "workflow_id")?;
            let status = opt_str(args, "status")?
                .map(WorkflowRunStatus::parse)
                .transpose()
                .map_err(err_text)?;
            let runs =
                automation::list_workflow_runs(store, pid, wf_id, status).map_err(err_text)?;
            serde_json::to_value(runs).map_err(err_text)
        }
        "signal_workflow_run" => {
            let wf_run_id = req_str(args, "workflow_run_id")?;
            let outcome = RunOutcome::parse(req_str(args, "outcome")?).map_err(err_text)?;
            let comment = opt_str(args, "comment")?;
            let (wf_run, run, posted) =
                automation::signal_workflow_run(store, wf_run_id, outcome, comment, agent, now)
                    .map_err(err_text)?;
            Ok(json!({
                "workflow_run": wf_run,
                "run": run,
                "comment": posted,
            }))
        }
        "list_runs" => {
            let agent_filter = opt_str(args, "agent")?;
            let status = opt_str(args, "status")?
                .map(RunStatus::parse)
                .transpose()
                .map_err(err_text)?;
            let limit = opt_i64(args, "limit")?
                .map(|n| n.clamp(1, MAX_RUN_LIMIT as i64) as usize)
                .unwrap_or(DEFAULT_RUN_LIMIT);
            let runs =
                automation::list_runs(store, agent_filter, status, limit).map_err(err_text)?;
            serde_json::to_value(runs).map_err(err_text)
        }
        "next_run" => {
            let lease_secs = lease_secs_arg(args)?;
            let run =
                automation::claim_next_run(store, agent, lease_secs, now).map_err(err_text)?;
            serde_json::to_value(run).map_err(err_text)
        }
        "claim_run" => {
            let run_id = req_str(args, "run_id")?;
            let lease_secs = lease_secs_arg(args)?;
            let run = automation::claim_run_by_id(store, run_id, agent, lease_secs, now)
                .map_err(err_text)?;
            serde_json::to_value(run).map_err(err_text)
        }
        "finish_run" => {
            let run_id = req_str(args, "run_id")?;
            let mut input: FinishRunInput =
                serde_json::from_value(args.clone()).map_err(err_text)?;
            // Defer advancing the workflow until the worker reaps the child process
            // so the next step cannot race in the same worktree.
            input.defer_advance = true;
            let finished =
                automation::finish_run(store, run_id, agent, &input, now).map_err(err_text)?;
            serde_json::to_value(finished).map_err(err_text)
        }
        "flag_error" => {
            let message = req_str(args, "message")?;
            let severity = opt_str(args, "severity")?.unwrap_or("error");
            let run_id = opt_str(args, "run_id")?;
            let project_id = opt_str(args, "project")?.map(str::to_string).or_else(|| {
                run_id
                    .and_then(|id| automation::get_run(store, id).ok())
                    .and_then(|r| r.project_id)
            });
            let fail_run = opt_bool(args, "fail_run")?.unwrap_or(false);
            let comment = if let Some(ref pid) = project_id {
                Some(
                    store
                        .comment(
                            pid,
                            None,
                            run_id,
                            agent,
                            &format!("[{severity}] {message}"),
                            now,
                        )
                        .map_err(err_text)?,
                )
            } else {
                None
            };
            store
                .record_event(
                    project_id.as_deref(),
                    None,
                    run_id,
                    agent,
                    "agent_error",
                    &json!({ "severity": severity, "message": message }),
                    now,
                )
                .map_err(err_text)?;
            let failed = if fail_run && let Some(rid) = run_id {
                Some(
                    automation::finish_run(
                        store,
                        rid,
                        agent,
                        &FinishRunInput {
                            outcome: RunOutcome::Failed,
                            comment: Some(message.to_string()),
                            error: Some(message.to_string()),
                            usage: Default::default(),
                            defer_advance: false,
                            worker_reaped: false,
                        },
                        now,
                    )
                    .map_err(err_text)?,
                )
            } else {
                None
            };
            Ok(json!({ "recorded": true, "comment": comment, "finished": failed }))
        }
        "list_agent_profiles" => {
            let profiles = store.list_agent_profiles().map_err(err_text)?;
            serde_json::to_value(profiles).map_err(err_text)
        }
        "list_agent_types" => {
            let types = store.list_agent_types().map_err(err_text)?;
            serde_json::to_value(types).map_err(err_text)
        }
        "list_schedules" => {
            let schedules = automation::list_schedules(store).map_err(err_text)?;
            serde_json::to_value(schedules).map_err(err_text)
        }
        "create_schedule" => {
            let input: ScheduleInput = serde_json::from_value(args.clone()).map_err(err_text)?;
            let schedule =
                automation::create_schedule(store, &input, agent, now).map_err(err_text)?;
            serde_json::to_value(schedule).map_err(err_text)
        }
        "trigger_schedule" => {
            let schedule_id = req_str(args, "schedule_id")?;
            let project_id = opt_str(args, "project_id")?;
            let (run, webhook_url) =
                automation::trigger_schedule(store, schedule_id, project_id, agent, now)
                    .map_err(err_text)?;
            if let Some(url) = webhook_url
                && !url.trim().is_empty()
            {
                webhooks.push((url, crate::http::run_webhook_payload(&run)));
            }
            serde_json::to_value(run).map_err(err_text)
        }
        "list_webhooks" => {
            let hooks = webhooks::list_webhooks(store).map_err(err_text)?;
            serde_json::to_value(hooks).map_err(err_text)
        }
        "create_webhook" => {
            let input: WebhookInput = serde_json::from_value(args.clone()).map_err(err_text)?;
            let created = webhooks::create_webhook(store, &input, agent, now).map_err(err_text)?;
            serde_json::to_value(created).map_err(err_text)
        }
        "subscribe_events" => {
            let hub = hub.ok_or_else(|| "event hub is not attached".to_string())?;
            let filter = EventFilter {
                project_id: opt_str(args, "project_id")?.map(str::to_string),
                workflow_run_id: opt_str(args, "workflow_run_id")?.map(str::to_string),
                event_kinds: opt_str_vec(args, "event_kinds")?,
            };
            let after_event_id = match opt_i64(args, "after_event_id")? {
                Some(id) => id,
                None => store.latest_event_id().map_err(err_text)?,
            };
            let info = hub.subscribe(agent, filter, after_event_id);
            serde_json::to_value(info).map_err(err_text)
        }
        "unsubscribe_events" => {
            let hub = hub.ok_or_else(|| "event hub is not attached".to_string())?;
            let subscription_id = req_str(args, "subscription_id")?;
            let removed = hub.unsubscribe(agent, subscription_id);
            Ok(json!({
                "subscription_id": subscription_id,
                "removed": removed,
            }))
        }
        "wait_for_event" => {
            let subscription_id = opt_str(args, "subscription_id")?;
            let (base_filter, base_cursor) = if let Some(sub_id) = subscription_id {
                let hub = hub.ok_or_else(|| "event hub is not attached".to_string())?;
                hub.get_subscription(agent, sub_id)
                    .ok_or_else(|| format!("event subscription not found: {sub_id}"))?
            } else {
                (
                    EventFilter::default(),
                    store.latest_event_id().map_err(err_text)?,
                )
            };
            let filter = EventFilter {
                project_id: opt_str(args, "project_id")?
                    .map(str::to_string)
                    .or(base_filter.project_id),
                workflow_run_id: opt_str(args, "workflow_run_id")?
                    .map(str::to_string)
                    .or(base_filter.workflow_run_id),
                event_kinds: match args.get("event_kinds") {
                    None | Some(Value::Null) => base_filter.event_kinds,
                    Some(_) => opt_str_vec(args, "event_kinds")?,
                },
            };
            let after_event_id = opt_i64(args, "after_event_id")?.unwrap_or(base_cursor);
            let limit = opt_i64(args, "limit")?
                .map(|n| n.clamp(1, MAX_EVENT_LIMIT as i64) as usize)
                .unwrap_or(DEFAULT_EVENT_LIMIT);
            let events = store
                .events_after(
                    after_event_id,
                    filter.project_id.as_deref(),
                    filter.workflow_run_id.as_deref(),
                    &filter.event_kinds,
                    limit,
                )
                .map_err(err_text)?;
            let cursor = events.iter().map(|e| e.id).max().unwrap_or(after_event_id);
            if let (Some(sub_id), Some(hub)) = (subscription_id, hub)
                && !events.is_empty()
            {
                hub.advance_subscription(agent, sub_id, cursor);
            }
            let notifications: Vec<Value> = events
                .iter()
                .map(|e| format_event_notification(e, subscription_id))
                .collect();
            let mut out = json!({
                "timed_out": events.is_empty(),
                "cursor": cursor,
                "events": events,
                "notifications": notifications,
            });
            if let Some(sub_id) = subscription_id
                && let Some(map) = out.as_object_mut()
            {
                map.insert("subscription_id".to_string(), json!(sub_id));
            }
            Ok(out)
        }
        "set_wakeup_timer" => {
            let delay_raw = opt_i64(args, "delay_seconds")?
                .ok_or_else(|| "missing required integer argument 'delay_seconds'".to_string())?;
            if !(0..=MAX_TIMER_DELAY_SECONDS as i64).contains(&delay_raw) {
                return Err(format!(
                    "argument 'delay_seconds' must be between 0 and {MAX_TIMER_DELAY_SECONDS}"
                ));
            }
            let delay_seconds = delay_raw as u64;
            let label = opt_str(args, "label")?.map(str::to_string);
            let payload = args.get("payload").cloned().unwrap_or_else(|| json!({}));
            let project_id = opt_str(args, "project_id")?.map(str::to_string);
            let workflow_run_id = opt_str(args, "workflow_run_id")?.map(str::to_string);
            let run_id = opt_str(args, "run_id")?.map(str::to_string);
            let event_kind = opt_str(args, "event_kind")?
                .unwrap_or("timer_fired")
                .trim()
                .to_string();
            if event_kind.is_empty() {
                return Err("argument 'event_kind' must not be empty".to_string());
            }
            let timer_id = format!("tmr-{}", uuid::Uuid::new_v4().simple());
            let fires_at_unix = now + delay_seconds as i64;
            if delay_seconds == 0 {
                let detail = json!({
                    "timer_id": timer_id,
                    "label": label,
                    "delay_seconds": 0,
                    "payload": payload,
                });
                let event = store
                    .record_event(
                        project_id.as_deref(),
                        workflow_run_id.as_deref(),
                        run_id.as_deref(),
                        agent,
                        &event_kind,
                        &detail,
                        now,
                    )
                    .map_err(err_text)?;
                return Ok(json!({
                    "timer_id": timer_id,
                    "fires_at": fires_at_unix,
                    "delay_seconds": 0,
                    "event_kind": event_kind,
                    "project_id": project_id,
                    "workflow_run_id": workflow_run_id,
                    "label": label,
                    "fired": true,
                    "event_id": event.id,
                }));
            }
            let hub = hub.ok_or_else(|| "event hub is not attached".to_string())?;
            hub.schedule_timer(ScheduledTimer {
                timer_id: timer_id.clone(),
                actor: agent.to_string(),
                project_id: project_id.clone(),
                workflow_run_id: workflow_run_id.clone(),
                run_id,
                event_kind: event_kind.clone(),
                label: label.clone(),
                payload,
                fire_at: Instant::now() + Duration::from_secs(delay_seconds),
                fires_at_unix,
                delay_seconds,
            });
            Ok(json!({
                "timer_id": timer_id,
                "fires_at": fires_at_unix,
                "delay_seconds": delay_seconds,
                "event_kind": event_kind,
                "project_id": project_id,
                "workflow_run_id": workflow_run_id,
                "label": label,
                "fired": false,
            }))
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

fn handle_resources_list() -> Value {
    json!({
        "resources": [
            {
                "uri": "monkeys://plans",
                "name": "plans",
                "description": "All Plans and their active workflow status",
                "mimeType": "application/json",
            }
        ]
    })
}

fn handle_resource_templates_list() -> Value {
    json!({
        "resourceTemplates": [
            {
                "uriTemplate": "monkeys://plans/{project}",
                "name": "plan",
                "description": "Markdown export of a single Plan",
                "mimeType": "text/markdown",
            }
        ]
    })
}

fn handle_resources_read(store: &Store, params: &Value, now: i64) -> Result<Value, (i64, String)> {
    let uri = params
        .get("uri")
        .and_then(Value::as_str)
        .ok_or_else(|| (-32602, "resources/read requires string 'uri'".to_string()))?;
    if uri == "monkeys://plans" {
        let projects = store.projects().map_err(work_rpc_error)?;
        let text = serde_json::to_string_pretty(&projects).unwrap_or_else(|_| "[]".to_string());
        return Ok(json!({
            "contents": [{ "uri": uri, "mimeType": "application/json", "text": text }]
        }));
    }
    if let Some(pid) = uri.strip_prefix("monkeys://plans/") {
        let md = plan::render_markdown(store, pid, now).map_err(work_rpc_error)?;
        return Ok(json!({
            "contents": [{ "uri": uri, "mimeType": "text/markdown", "text": md }]
        }));
    }
    Err((-32002, format!("resource not found: {uri}")))
}

fn handle_prompts_list() -> Value {
    json!({
        "prompts": [
            {
                "name": "draft-plan",
                "description": "Draft a Plan specification",
                "arguments": [{ "name": "goal", "required": true }]
            },
            {
                "name": "review-plan",
                "description": "Review a Plan specification",
                "arguments": [{ "name": "project", "required": true }]
            },
            {
                "name": "plan-standup",
                "description": "Summarize active Plan workflow progress",
                "arguments": [{ "name": "project", "required": true }]
            }
        ]
    })
}

fn handle_prompts_get(store: &Store, params: &Value) -> Result<Value, (i64, String)> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| (-32602, "prompts/get requires string 'name'".to_string()))?;
    let args = params.get("arguments").unwrap_or(&Value::Null);
    match name {
        "draft-plan" => {
            let goal = args.get("goal").and_then(Value::as_str).unwrap_or("");
            Ok(json!({
                "messages": [{
                    "role": "user",
                    "content": { "type": "text", "text": format!("Draft a clear technical specification for: {goal}. Call `create_plan` once ready.") }
                }]
            }))
        }
        "review-plan" => {
            let project = args.get("project").and_then(Value::as_str).unwrap_or("");
            let p = store.project(project).map_err(work_rpc_error)?;
            Ok(json!({
                "messages": [{
                    "role": "user",
                    "content": { "type": "text", "text": format!("Review Plan {} ({}):\n\n{}", p.name, p.id, p.spec) }
                }]
            }))
        }
        "plan-standup" => {
            let project = args.get("project").and_then(Value::as_str).unwrap_or("");
            let md = plan::render_markdown(store, project, 0).map_err(work_rpc_error)?;
            Ok(json!({
                "messages": [{
                    "role": "user",
                    "content": { "type": "text", "text": format!("Summarize status, blockers, and next step:\n\n{md}") }
                }]
            }))
        }
        _ => Err((-32602, format!("unknown prompt: {name}"))),
    }
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing required string argument '{key}'"))
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("argument '{key}' must be a string")),
    }
}

fn opt_bool(args: &Value, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("argument '{key}' must be a boolean")),
    }
}

fn opt_i64(args: &Value, key: &str) -> Result<Option<i64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .map(Some)
            .ok_or_else(|| format!("argument '{key}' must be an integer")),
    }
}

fn opt_str_vec(args: &Value, key: &str) -> Result<Vec<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("argument '{key}' must contain only strings"))
            })
            .collect(),
        Some(_) => Err(format!("argument '{key}' must be an array of strings")),
    }
}

fn lease_secs_arg(args: &Value) -> Result<i64, String> {
    Ok(opt_i64(args, "lease_seconds")?
        .unwrap_or(DEFAULT_LEASE_SECS)
        .clamp(1, MAX_LEASE_SECS))
}

fn collect_webhooks(
    webhooks: &mut Vec<(String, Value)>,
    triggered: Vec<(automation::Run, Option<String>)>,
) {
    for (run, webhook_url) in triggered {
        if let Some(url) = webhook_url
            && !url.trim().is_empty()
        {
            webhooks.push((url, crate::http::run_webhook_payload(&run)));
        }
    }
}

fn err_text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn work_rpc_error(error: WorkError) -> (i64, String) {
    let code = match error {
        WorkError::NotFound(_) => -32004,
        WorkError::Invalid(_) => -32602,
        WorkError::Conflict(_) | WorkError::Lapsed { .. } => -32009,
        WorkError::NotHolder { .. } => -32003,
        WorkError::Database(_) => -32603,
    };
    (code, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_list_drops_issue_dag_tools_and_exposes_plan_workflow_tools() {
        let store = Store::in_memory().unwrap();
        let (status, resp) = handle(
            &store,
            "alice",
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            1_000,
        );
        assert_eq!(status, 200);
        let names: Vec<&str> = resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();

        for removed in [
            "list_issues",
            "show_issue",
            "create_issue",
            "update_issue",
            "check_item",
            "claim_issue",
            "renew_claim",
            "release_issue",
            "comment_issue",
            "link_issues",
            "unlink_issues",
            "attach_url",
            "archive_issue",
            "archive_done",
            "add_plan_steps",
            "plan_status",
            "next_step",
            "complete_step",
        ] {
            assert!(
                !names.contains(&removed),
                "expected {removed} to be removed"
            );
        }
        for required in [
            "create_plan",
            "start_build",
            "swarm_plan",
            "comment_plan",
            "start_workflow",
            "list_workflow_runs",
            "signal_workflow_run",
            "finish_run",
            "subscribe_events",
            "unsubscribe_events",
            "wait_for_event",
            "set_wakeup_timer",
        ] {
            assert!(
                names.contains(&required),
                "expected {required} to be present"
            );
        }
    }

    #[test]
    fn initialize_advertises_events_capability() {
        let store = Store::in_memory().unwrap();
        let (status, resp) = handle(
            &store,
            "alice",
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            1_000,
        );
        assert_eq!(status, 200);
        let events_cap = &resp["result"]["capabilities"]["experimental"]["events"];
        assert_eq!(events_cap["subscribe"], json!(true));
        assert_eq!(
            events_cap["notifications"],
            json!(EVENT_NOTIFICATION_METHOD)
        );
    }

    #[test]
    fn wait_for_event_wakes_immediately_when_matching_event_arrives() {
        let hub = Arc::new(EventHub::new());
        let hub_writer = Arc::clone(&hub);
        let filter = EventFilter {
            project_id: Some("PRJ-1".to_string()),
            workflow_run_id: None,
            event_kinds: vec!["plan_approved".to_string()],
        };
        let started = Instant::now();
        let waiter = std::thread::spawn(move || {
            hub.wait_for_matching_in_hub(0, &filter, Instant::now() + Duration::from_secs(5), 10)
        });

        std::thread::sleep(Duration::from_millis(25));
        // Non-matching event must not wake the waiter.
        hub_writer.publish(Event {
            id: 1,
            project: Some("PRJ-1".to_string()),
            workflow_run_id: None,
            run_id: None,
            actor: "alice".to_string(),
            kind: "comment_created".to_string(),
            detail: json!({}),
            created_at: 1_000,
        });
        // Matching event wakes immediately.
        hub_writer.publish(Event {
            id: 2,
            project: Some("PRJ-1".to_string()),
            workflow_run_id: None,
            run_id: None,
            actor: "alice".to_string(),
            kind: "plan_approved".to_string(),
            detail: json!({ "ok": true }),
            created_at: 1_001,
        });

        let events = waiter.join().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id, 2);
        assert_eq!(events[0].kind, "plan_approved");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn set_wakeup_timer_fires_and_wakes_waiting_agent() {
        let mut store = Store::in_memory().unwrap();
        let hub = Arc::new(EventHub::new());
        let listener_hub = Arc::clone(&hub);
        store.set_event_listener(move |ev| listener_hub.publish(ev.clone()));

        // Zero-delay timer through MCP tools/call persists & emits immediately.
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "set_wakeup_timer",
                "arguments": {
                    "delay_seconds": 0,
                    "label": "ping-now",
                    "project_id": "PRJ-42",
                    "payload": { "step": "check" }
                }
            }
        });
        let (status, resp, _, mutated) =
            handle_with_hub(&store, Some(&hub), "agent-a", &req.to_string(), 2_000);
        assert_eq!(status, 200);
        assert!(mutated);
        let structured = &resp["result"]["structuredContent"];
        assert_eq!(structured["fired"], json!(true));
        assert_eq!(structured["event_kind"], json!("timer_fired"));

        // wait_for_event returns the recorded timer_fired event immediately.
        let wait_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "wait_for_event",
                "arguments": {
                    "project_id": "PRJ-42",
                    "event_kinds": ["timer_fired"],
                    "after_event_id": 0
                }
            }
        });
        let (_, wait_resp, _, _) =
            handle_with_hub(&store, Some(&hub), "agent-a", &wait_req.to_string(), 2_001);
        let content = &wait_resp["result"]["structuredContent"];
        assert_eq!(content["timed_out"], json!(false));
        assert_eq!(content["events"][0]["kind"], json!("timer_fired"));
        assert_eq!(content["events"][0]["detail"]["label"], json!("ping-now"));

        // Delayed timer wakes a blocked waiter asynchronously.
        let waiter_hub = Arc::clone(&hub);
        let timer_filter = EventFilter {
            project_id: Some("PRJ-99".to_string()),
            workflow_run_id: None,
            event_kinds: vec!["timer_fired".to_string()],
        };
        let started = Instant::now();
        let waiter = std::thread::spawn(move || {
            waiter_hub.wait_for_matching_in_hub(
                0,
                &timer_filter,
                Instant::now() + Duration::from_secs(5),
                10,
            )
        });
        hub.schedule_timer(ScheduledTimer {
            timer_id: "tmr-fast".to_string(),
            actor: "agent-a".to_string(),
            project_id: Some("PRJ-99".to_string()),
            workflow_run_id: None,
            run_id: None,
            event_kind: "timer_fired".to_string(),
            label: Some("short-nap".to_string()),
            payload: json!({ "n": 1 }),
            fire_at: Instant::now() + Duration::from_millis(40),
            fires_at_unix: 2_001,
            delay_seconds: 0,
        });
        let woke = waiter.join().unwrap();
        assert_eq!(woke.len(), 1);
        assert_eq!(woke[0].kind, "timer_fired");
        assert_eq!(woke[0].detail["label"], json!("short-nap"));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn subscribe_events_emits_jsonrpc_notification_frames_and_unsubscribes() {
        let mut store = Store::in_memory().unwrap();
        let hub = Arc::new(EventHub::new());
        let listener_hub = Arc::clone(&hub);
        store.set_event_listener(move |ev| listener_hub.publish(ev.clone()));

        let sub_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "subscribe_events",
                "arguments": {
                    "project_id": "PRJ-7",
                    "event_kinds": ["plan_approved", "comment_created"]
                }
            }
        });
        let (status, sub_resp, _, _) =
            handle_with_hub(&store, Some(&hub), "agent-x", &sub_req.to_string(), 3_000);
        assert_eq!(status, 200);
        let sub_id = sub_resp["result"]["structuredContent"]["subscription_id"]
            .as_str()
            .unwrap()
            .to_string();

        let (rx, _guard) = hub.attach_sse("agent-x", &sub_id, Vec::new()).unwrap();

        // Non-matching project event is ignored.
        store
            .record_event(
                Some("PRJ-other"),
                None,
                None,
                "alice",
                "plan_approved",
                &json!({}),
                3_001,
            )
            .unwrap();
        // Matching event emits a JSON-RPC notification frame.
        store
            .record_event(
                Some("PRJ-7"),
                None,
                None,
                "alice",
                "plan_approved",
                &json!({ "note": "ship it" }),
                3_002,
            )
            .unwrap();

        let frame = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(frame["jsonrpc"], json!("2.0"));
        assert_eq!(frame["method"], json!(EVENT_NOTIFICATION_METHOD));
        assert_eq!(frame["params"]["subscription_id"], json!(sub_id));
        assert_eq!(frame["params"]["event"]["kind"], json!("plan_approved"));
        assert_eq!(frame["params"]["event"]["project"], json!("PRJ-7"));

        // Another agent cannot unsubscribe agent-x's subscription.
        let bad_unsub = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "unsubscribe_events",
                "arguments": { "subscription_id": sub_id }
            }
        });
        let (_, bad_resp, _, _) = handle_with_hub(
            &store,
            Some(&hub),
            "other-agent",
            &bad_unsub.to_string(),
            3_003,
        );
        assert_eq!(
            bad_resp["result"]["structuredContent"]["removed"],
            json!(false)
        );

        // Owner unsubscribes cleanly.
        let (_, good_resp, _, _) =
            handle_with_hub(&store, Some(&hub), "agent-x", &bad_unsub.to_string(), 3_004);
        assert_eq!(
            good_resp["result"]["structuredContent"]["removed"],
            json!(true)
        );
        assert!(hub.get_subscription("agent-x", &sub_id).is_none());
    }
}
