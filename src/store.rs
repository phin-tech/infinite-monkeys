//! The work server's own store: Plans (`Project` + spec), Events, Comments, agent profiles/types, workers,
//! auth sessions, and the tables for Schedules, Webhooks, Workflows, and Runs.
//!
//! Times are whole seconds since the Unix epoch, passed in by the caller, so a test can say when things happen.

use std::collections::HashSet;
use std::path::Path;

use rusqlite::Connection;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

use crate::db::{Db, DbError, DbRow};
use crate::state::{ApprovalStatus, ProjectStatus};

/// How long a sign-in may take between starting at the provider and coming back: ten minutes.
const LOGIN_SECS: i64 = 600;
/// How long a session lasts before the person must sign in again: a week.
const SESSION_SECS: i64 = 7 * 24 * 3600;

const PROJECT_COLUMNS: &str = "id, name, summary, spec, status, approval_status, approved_by, \
    approved_at, approval_note, created_by, created_at, updated_at, archived_at, repo, default_branch, \
    branch, pr_url, workflow_id, merge_method, spec_version, review_agent, build_agent";

const AGENT_TYPE_COLUMNS: &str = "id, label, bin, subcommand_json, model_flag, prompt_flag, \
    print_prompt_flag, ask_args_json, auto_edit_args_json, yolo_args_json, sandbox_off_args_json, \
    effort_flag, mcp_approve_args_json, acp_args_json, extra_args_json, created_at, updated_at";

pub(crate) const AGENT_TYPES_TABLE_AND_SEED_SQL: &str = r#"
    CREATE TABLE IF NOT EXISTS agent_types (
        id TEXT PRIMARY KEY,
        label TEXT NOT NULL,
        bin TEXT NOT NULL,
        subcommand_json TEXT NOT NULL DEFAULT '[]',
        model_flag TEXT,
        prompt_flag TEXT,
        print_prompt_flag TEXT,
        ask_args_json TEXT NOT NULL DEFAULT '[]',
        auto_edit_args_json TEXT NOT NULL DEFAULT '[]',
        yolo_args_json TEXT NOT NULL DEFAULT '[]',
        sandbox_off_args_json TEXT NOT NULL DEFAULT '[]',
        effort_flag TEXT,
        mcp_approve_args_json TEXT NOT NULL DEFAULT '[]',
        acp_args_json TEXT NOT NULL DEFAULT '[]',
        extra_args_json TEXT NOT NULL DEFAULT '[]',
        created_at BIGINT NOT NULL,
        updated_at BIGINT NOT NULL
    );
    INSERT INTO agent_types (
        id, label, bin, subcommand_json, model_flag, prompt_flag, print_prompt_flag,
        ask_args_json, auto_edit_args_json, yolo_args_json, sandbox_off_args_json,
        effort_flag, mcp_approve_args_json, acp_args_json, extra_args_json, created_at, updated_at
    ) VALUES
        ('claude', 'Claude Code', 'claude', '[]', '--model', NULL, '-p', '[]', '["--permission-mode","acceptEdits"]', '["--dangerously-skip-permissions"]', '[]', '--effort', '[]', '[]', '[]', 0, 0),
        ('codex', 'Codex', 'codex', '[]', '--model', NULL, NULL, '[]', '["--full-auto"]', '["--dangerously-bypass-approvals-and-sandbox"]', '["--sandbox","danger-full-access"]', NULL, '[]', '[]', '[]', 0, 0),
        ('gemini', 'Gemini CLI', 'gemini', '[]', '--model', NULL, NULL, '[]', '["--approval-mode","auto_edit"]', '["--yolo"]', '[]', NULL, '[]', '[]', '[]', 0, 0),
        ('opencode', 'OpenCode', 'opencode', '["run"]', '--model', NULL, NULL, '[]', '["--auto"]', '["--auto"]', '[]', '--variant', '[]', '[]', '[]', 0, 0),
        ('agy', 'Antigravity (agy)', 'agy', '[]', '--model', '-i', '-p', '[]', '["--mode","accept-edits"]', '["--dangerously-skip-permissions"]', '[]', '--effort', '[]', '["acp"]', '["--output-format","stream-json"]', 0, 0),
        ('pi', 'Pi', 'pi', '[]', '--model', NULL, '-p', '["--no-approve"]', '[]', '[]', '[]', '--thinking', '[]', '[]', '[]', 0, 0),
        ('omp', 'Oh My Pi (omp)', 'omp', '[]', '--model', NULL, '-p', '["--approval-mode","always-ask"]', '["--approval-mode","write"]', '["--approval-mode","yolo"]', '[]', '--thinking', '[]', '["--mode=acp"]', '[]', 0, 0),
        ('cursor-agent', 'Cursor Agent', 'cursor-agent', '[]', '--model', NULL, '-p', '[]', '["--trust"]', '["--yolo"]', '["--sandbox","disabled"]', NULL, '["--approve-mcps"]', '[]', '[]', 0, 0)
    ON CONFLICT (id) DO NOTHING;
"#;

const SQLITE_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS projects (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        summary TEXT NOT NULL DEFAULT '',
        spec TEXT NOT NULL DEFAULT '',
        status TEXT NOT NULL DEFAULT 'planned',
        approval_status TEXT NOT NULL DEFAULT 'draft',
        approved_by TEXT,
        approved_at INTEGER,
        approval_note TEXT,
        created_by TEXT NOT NULL DEFAULT '',
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        archived_at INTEGER,
        repo TEXT,
        default_branch TEXT NOT NULL DEFAULT 'main',
        branch TEXT,
        pr_url TEXT,
        workflow_id TEXT,
        merge_method TEXT NOT NULL DEFAULT 'squash',
        spec_version INTEGER NOT NULL DEFAULT 1,
        review_agent TEXT,
        build_agent TEXT
    );
    CREATE TABLE IF NOT EXISTS project_spec_revisions (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        version INTEGER NOT NULL,
        spec TEXT NOT NULL,
        actor TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (project_id, version)
    );
    CREATE TABLE IF NOT EXISTS spec_comments (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        spec_version INTEGER NOT NULL,
        heading TEXT,
        quote TEXT,
        line_start INTEGER,
        body TEXT NOT NULL,
        author TEXT NOT NULL,
        status TEXT NOT NULL DEFAULT 'open',
        resolution_note TEXT,
        created_at INTEGER NOT NULL,
        resolved_at INTEGER,
        resolved_by TEXT
    );
    CREATE TABLE IF NOT EXISTS agent_profiles (
        id TEXT PRIMARY KEY,
        label TEXT NOT NULL,
        plugin_id TEXT,
        agent TEXT NOT NULL,
        model TEXT,
        permission_mode TEXT NOT NULL DEFAULT 'ask',
        sandbox TEXT NOT NULL DEFAULT 'default',
        effort TEXT,
        is_default_review INTEGER NOT NULL DEFAULT 0,
        default_roles_json TEXT NOT NULL DEFAULT '[]',
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS agent_types (
        id TEXT PRIMARY KEY,
        label TEXT NOT NULL,
        bin TEXT NOT NULL,
        subcommand_json TEXT NOT NULL DEFAULT '[]',
        model_flag TEXT,
        prompt_flag TEXT,
        print_prompt_flag TEXT,
        ask_args_json TEXT NOT NULL DEFAULT '[]',
        auto_edit_args_json TEXT NOT NULL DEFAULT '[]',
        yolo_args_json TEXT NOT NULL DEFAULT '[]',
        sandbox_off_args_json TEXT NOT NULL DEFAULT '[]',
        effort_flag TEXT,
        mcp_approve_args_json TEXT NOT NULL DEFAULT '[]',
        acp_args_json TEXT NOT NULL DEFAULT '[]',
        extra_args_json TEXT NOT NULL DEFAULT '[]',
        created_at BIGINT NOT NULL,
        updated_at BIGINT NOT NULL
    );
    INSERT INTO agent_types (
        id, label, bin, subcommand_json, model_flag, prompt_flag, print_prompt_flag,
        ask_args_json, auto_edit_args_json, yolo_args_json, sandbox_off_args_json,
        effort_flag, mcp_approve_args_json, acp_args_json, extra_args_json, created_at, updated_at
    ) VALUES
        ('claude', 'Claude Code', 'claude', '[]', '--model', NULL, '-p', '[]', '[\"--permission-mode\",\"acceptEdits\"]', '[\"--dangerously-skip-permissions\"]', '[]', '--effort', '[]', '[]', '[]', 0, 0),
        ('codex', 'Codex', 'codex', '[]', '--model', NULL, NULL, '[]', '[\"--full-auto\"]', '[\"--dangerously-bypass-approvals-and-sandbox\"]', '[\"--sandbox\",\"danger-full-access\"]', NULL, '[]', '[]', '[]', 0, 0),
        ('gemini', 'Gemini CLI', 'gemini', '[]', '--model', NULL, NULL, '[]', '[\"--approval-mode\",\"auto_edit\"]', '[\"--yolo\"]', '[]', NULL, '[]', '[]', '[]', 0, 0),
        ('opencode', 'OpenCode', 'opencode', '[\"run\"]', '--model', NULL, NULL, '[]', '[\"--auto\"]', '[\"--auto\"]', '[]', '--variant', '[]', '[]', '[]', 0, 0),
        ('agy', 'Antigravity (agy)', 'agy', '[]', '--model', '-i', '-p', '[]', '[\"--mode\",\"accept-edits\"]', '[\"--dangerously-skip-permissions\"]', '[]', '--effort', '[]', '[\"acp\"]', '[\"--output-format\",\"stream-json\"]', 0, 0),
        ('pi', 'Pi', 'pi', '[]', '--model', NULL, '-p', '[\"--no-approve\"]', '[]', '[]', '[]', '--thinking', '[]', '[]', '[]', 0, 0),
        ('omp', 'Oh My Pi (omp)', 'omp', '[]', '--model', NULL, '-p', '[\"--approval-mode\",\"always-ask\"]', '[\"--approval-mode\",\"write\"]', '[\"--approval-mode\",\"yolo\"]', '[]', '--thinking', '[]', '[\"--mode=acp\"]', '[]', 0, 0),
        ('cursor-agent', 'Cursor Agent', 'cursor-agent', '[]', '--model', NULL, '-p', '[]', '[\"--trust\"]', '[\"--yolo\"]', '[\"--sandbox\",\"disabled\"]', NULL, '[\"--approve-mcps\"]', '[]', '[]', 0, 0)
    ON CONFLICT (id) DO NOTHING;
    CREATE TABLE IF NOT EXISTS agents (
        name TEXT PRIMARY KEY,
        token_hash TEXT NOT NULL UNIQUE,
        revoked INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS oidc_logins (
        state TEXT PRIMARY KEY,
        nonce TEXT NOT NULL,
        verifier TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS sessions (
        id TEXT PRIMARY KEY,
        username TEXT NOT NULL,
        expires_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS events (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project TEXT,
        workflow_run_id TEXT,
        run_id TEXT,
        actor TEXT NOT NULL,
        kind TEXT NOT NULL,
        detail TEXT NOT NULL DEFAULT '{}',
        created_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS workflows (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        description TEXT NOT NULL DEFAULT '',
        enabled INTEGER NOT NULL DEFAULT 1,
        project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
        is_default INTEGER NOT NULL DEFAULT 0,
        max_loops INTEGER NOT NULL DEFAULT 3,
        budget_usd REAL,
        version INTEGER NOT NULL DEFAULT 1,
        created_by TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS workflow_revisions (
        id TEXT PRIMARY KEY,
        workflow_id TEXT NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
        version INTEGER NOT NULL,
        snapshot_json TEXT NOT NULL,
        created_by TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        UNIQUE (workflow_id, version)
    );
    CREATE TABLE IF NOT EXISTS workflow_steps (
        id TEXT PRIMARY KEY,
        workflow_id TEXT NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
        step_key TEXT NOT NULL,
        name TEXT NOT NULL,
        step_kind TEXT NOT NULL DEFAULT 'agent',
        check_kind TEXT,
        sub_workflow_id TEXT REFERENCES workflows(id) ON DELETE SET NULL,
        agent_name TEXT NOT NULL,
        prompt_template TEXT NOT NULL DEFAULT '',
        is_entry INTEGER NOT NULL DEFAULT 0,
        pos_x REAL NOT NULL DEFAULT 0,
        pos_y REAL NOT NULL DEFAULT 0,
        UNIQUE(workflow_id, step_key)
    );
    CREATE TABLE IF NOT EXISTS workflow_edges (
        id TEXT PRIMARY KEY,
        workflow_id TEXT NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
        from_step TEXT NOT NULL,
        to_step TEXT,
        on_outcome TEXT NOT NULL,
        set_project_status TEXT,
        label TEXT NOT NULL DEFAULT '',
        max_traversals INTEGER
    );
    CREATE TABLE IF NOT EXISTS workflow_runs (
        id TEXT PRIMARY KEY,
        workflow_id TEXT NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
        workflow_version INTEGER NOT NULL DEFAULT 1,
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        parent_workflow_run_id TEXT REFERENCES workflow_runs(id) ON DELETE SET NULL,
        slice_key TEXT,
        slice_title TEXT,
        slice_prompt TEXT,
        branch TEXT,
        status TEXT NOT NULL,
        current_step TEXT,
        loop_count INTEGER NOT NULL DEFAULT 0,
        total_input_tokens INTEGER NOT NULL DEFAULT 0,
        total_output_tokens INTEGER NOT NULL DEFAULT 0,
        total_cache_read_tokens INTEGER NOT NULL DEFAULT 0,
        total_cost_usd REAL NOT NULL DEFAULT 0.0,
        started_by TEXT NOT NULL,
        started_at INTEGER NOT NULL,
        finished_at INTEGER
    );
    CREATE TABLE IF NOT EXISTS runs (
        id TEXT PRIMARY KEY,
        trigger_kind TEXT NOT NULL,
        trigger_id TEXT,
        workflow_run_id TEXT REFERENCES workflow_runs(id) ON DELETE SET NULL,
        step_key TEXT,
        attempt INTEGER NOT NULL DEFAULT 1,
        step_order INTEGER NOT NULL DEFAULT 0,
        via_edge_id TEXT,
        project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
        branch TEXT,
        agent_name TEXT NOT NULL,
        prompt TEXT NOT NULL DEFAULT '',
        status TEXT NOT NULL DEFAULT 'queued',
        outcome TEXT,
        claimed_by TEXT,
        lease_until INTEGER,
        model TEXT,
        input_tokens INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0,
        cache_read_tokens INTEGER NOT NULL DEFAULT 0,
        cost_usd REAL NOT NULL DEFAULT 0.0,
        comment_id INTEGER,
        output_comment TEXT,
        error TEXT,
        created_at INTEGER NOT NULL,
        started_at INTEGER,
        finished_at INTEGER
    );
    CREATE TABLE IF NOT EXISTS comments (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        workflow_run_id TEXT REFERENCES workflow_runs(id) ON DELETE SET NULL,
        run_id TEXT REFERENCES runs(id) ON DELETE SET NULL,
        agent TEXT NOT NULL,
        body TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS schedules (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        enabled INTEGER NOT NULL DEFAULT 1,
        kind TEXT NOT NULL,
        cron_expr TEXT,
        project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
        agent_name TEXT NOT NULL,
        prompt_template TEXT NOT NULL DEFAULT '',
        webhook_url TEXT,
        workflow_id TEXT REFERENCES workflows(id) ON DELETE SET NULL,
        event_kind TEXT,
        mention_filter TEXT,
        last_run_at INTEGER,
        next_run_at INTEGER,
        created_by TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS webhooks (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        enabled INTEGER NOT NULL DEFAULT 1,
        source TEXT NOT NULL DEFAULT 'generic',
        signing_secret TEXT NOT NULL,
        project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
        label_filter TEXT,
        workflow_id TEXT REFERENCES workflows(id) ON DELETE SET NULL,
        agent_name TEXT,
        prompt_template TEXT NOT NULL DEFAULT '',
        created_by TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS workers (
        id TEXT PRIMARY KEY,
        owner TEXT NOT NULL,
        name TEXT NOT NULL,
        kind TEXT NOT NULL DEFAULT 'herdr',
        repos_json TEXT NOT NULL DEFAULT '[]',
        status TEXT NOT NULL DEFAULT 'online',
        last_seen_at BIGINT NOT NULL,
        created_at BIGINT NOT NULL,
        UNIQUE (owner, name)
    );
    CREATE INDEX IF NOT EXISTS idx_events_project ON events(project, id);
    CREATE INDEX IF NOT EXISTS idx_comments_project ON comments(project_id, id);
    CREATE INDEX IF NOT EXISTS idx_runs_status ON runs(status, created_at);
    CREATE INDEX IF NOT EXISTS idx_runs_workflow_run ON runs(workflow_run_id, step_order);
    CREATE INDEX IF NOT EXISTS idx_workflow_runs_workflow ON workflow_runs(workflow_id);
    CREATE INDEX IF NOT EXISTS idx_workflow_runs_project ON workflow_runs(project_id);
    CREATE INDEX IF NOT EXISTS idx_workflow_runs_parent ON workflow_runs(parent_workflow_run_id);
    CREATE INDEX IF NOT EXISTS idx_workflow_runs_waiting ON workflow_runs(status);
";

#[derive(Debug, thiserror::Error)]
pub enum WorkError {
    #[error("not found: {0}")]
    NotFound(String),
    /// The agent doesn't hold the Run, so it can't renew or release it.
    #[error("{id} is not claimed by {agent}")]
    NotHolder { id: String, agent: String },
    /// The agent held the Run, but its lease ran out before it renewed.
    #[error("{id}'s claim by {agent} ran out; claim it again")]
    Lapsed { id: String, agent: String },
    /// The request carried a value or reference the store cannot accept.
    #[error("{0}")]
    Invalid(String),
    /// The change conflicts with what is already in the store.
    #[error("{0}")]
    Conflict(String),
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<rusqlite::Error> for WorkError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(DbError::Sqlite(error))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub spec: String,
    pub status: ProjectStatus,
    pub approval_status: ApprovalStatus,
    pub approved_by: Option<String>,
    pub approved_at: Option<i64>,
    pub approval_note: Option<String>,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub archived_at: Option<i64>,
    pub repo: Option<String>,
    pub default_branch: String,
    pub branch: Option<String>,
    pub pr_url: Option<String>,
    pub workflow_id: Option<String>,
    pub merge_method: String,
    pub spec_version: i64,
    pub review_agent: Option<String>,
    pub build_agent: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProjectPatch {
    pub name: Option<String>,
    pub summary: Option<String>,
    pub spec: Option<String>,
    pub status: Option<ProjectStatus>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub default_branch: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    pub branch: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub pr_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub workflow_id: Option<Option<String>>,
    #[serde(default)]
    pub merge_method: Option<String>,
    #[serde(default)]
    pub base_spec_version: Option<i64>,
    #[serde(default, deserialize_with = "double_option")]
    pub review_agent: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub build_agent: Option<Option<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentProfile {
    pub id: String,
    pub label: String,
    pub plugin_id: Option<String>,
    pub agent: String,
    pub model: Option<String>,
    pub permission_mode: String,
    pub sandbox: String,
    pub effort: Option<String>,
    pub is_default_review: bool,
    pub is_default_build: bool,
    pub default_roles: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewAgentProfile {
    pub label: String,
    #[serde(default)]
    pub plugin_id: Option<String>,
    pub agent: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<String>,
    #[serde(default)]
    pub sandbox: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub is_default_review: bool,
    #[serde(default)]
    pub is_default_build: bool,
    #[serde(default)]
    pub default_roles: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentProfilePatch {
    pub label: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    pub plugin_id: Option<Option<String>>,
    pub agent: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    pub model: Option<Option<String>>,
    pub permission_mode: Option<String>,
    pub sandbox: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    pub effort: Option<Option<String>>,
    pub is_default_review: Option<bool>,
    pub is_default_build: Option<bool>,
    pub default_roles: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentType {
    pub id: String,
    pub label: String,
    pub bin: String,
    pub subcommand: Vec<String>,
    pub model_flag: Option<String>,
    pub prompt_flag: Option<String>,
    pub print_prompt_flag: Option<String>,
    pub ask_args: Vec<String>,
    pub auto_edit_args: Vec<String>,
    pub yolo_args: Vec<String>,
    pub sandbox_off_args: Vec<String>,
    pub effort_flag: Option<String>,
    pub mcp_approve_args: Vec<String>,
    pub acp_args: Vec<String>,
    pub extra_args: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewAgentType {
    pub id: String,
    pub label: String,
    pub bin: String,
    #[serde(default)]
    pub subcommand: Vec<String>,
    #[serde(default)]
    pub model_flag: Option<String>,
    #[serde(default)]
    pub prompt_flag: Option<String>,
    #[serde(default)]
    pub print_prompt_flag: Option<String>,
    #[serde(default)]
    pub ask_args: Vec<String>,
    #[serde(default)]
    pub auto_edit_args: Vec<String>,
    #[serde(default)]
    pub yolo_args: Vec<String>,
    #[serde(default)]
    pub sandbox_off_args: Vec<String>,
    #[serde(default)]
    pub effort_flag: Option<String>,
    #[serde(default)]
    pub mcp_approve_args: Vec<String>,
    #[serde(default)]
    pub acp_args: Vec<String>,
    #[serde(default)]
    pub extra_args: Vec<String>,
}

/// Window in seconds during which a worker heartbeat counts as online.
pub const WORKER_ONLINE_WINDOW_SECS: i64 = 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worker {
    pub id: String,
    pub owner: String,
    pub name: String,
    pub kind: String,
    pub repos: Vec<String>,
    pub status: String,
    pub last_seen_at: i64,
    pub created_at: i64,
    pub online: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkerHeartbeatInput {
    pub name: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub repos: Vec<String>,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentTypePatch {
    pub label: Option<String>,
    pub bin: Option<String>,
    pub subcommand: Option<Vec<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub model_flag: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub prompt_flag: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub print_prompt_flag: Option<Option<String>>,
    pub ask_args: Option<Vec<String>>,
    pub auto_edit_args: Option<Vec<String>>,
    pub yolo_args: Option<Vec<String>>,
    pub sandbox_off_args: Option<Vec<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub effort_flag: Option<Option<String>>,
    pub mcp_approve_args: Option<Vec<String>>,
    pub acp_args: Option<Vec<String>>,
    pub extra_args: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Event {
    pub id: i64,
    pub project: Option<String>,
    pub workflow_run_id: Option<String>,
    pub run_id: Option<String>,
    pub actor: String,
    pub kind: String,
    pub detail: serde_json::Value,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Comment {
    pub id: i64,
    pub project_id: String,
    pub workflow_run_id: Option<String>,
    pub run_id: Option<String>,
    pub agent: String,
    pub body: String,
    pub created_at: i64,
}

type EventListener = std::sync::Arc<dyn Fn(&Event) + Send + Sync>;

pub struct Store {
    db: Db,
    event_listener: Option<EventListener>,
}

impl Store {
    /// Opens the SQLite store at `path`, creating or migrating its tables as needed.
    pub fn open(path: &Path) -> Result<Store, WorkError> {
        Store::with_sqlite(Connection::open(path)?)
    }

    /// Opens the Postgres store at `url`, creating its schema if needed.
    pub fn open_postgres(url: &str) -> Result<Store, WorkError> {
        let db = Db::open_postgres(url)?;
        db.migrate_postgres()?;
        Ok(Store {
            db,
            event_listener: None,
        })
    }

    /// A store in memory, for tests.
    #[cfg(test)]
    pub fn in_memory() -> Result<Store, WorkError> {
        Store::with_sqlite(Connection::open_in_memory()?)
    }

    /// Installs a non-blocking callback invoked after each event is persisted to the `events` table.
    pub fn set_event_listener(&mut self, listener: impl Fn(&Event) + Send + Sync + 'static) {
        self.event_listener = Some(std::sync::Arc::new(listener));
    }

    fn with_sqlite(connection: Connection) -> Result<Store, WorkError> {
        connection.execute_batch("PRAGMA foreign_keys = ON;")?;
        let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version < 1 {
            connection.execute_batch(SQLITE_SCHEMA)?;
            connection.pragma_update(None, "user_version", 1)?;
        }
        Ok(Store {
            db: Db::Sqlite(connection),
            event_listener: None,
        })
    }

    /// Exposes the underlying database handle to sibling store modules (`plan`, `automation`).
    pub(crate) fn db(&self) -> &Db {
        &self.db
    }

    /// Confirms the database connection answers a trivial query.
    pub fn health_check(&self) -> Result<(), WorkError> {
        let _: i64 = self.db.query_row("SELECT 1", &[], |row| row.get_i64(0))?;
        Ok(())
    }

    /// Remembers a sign-in that has started, so its return can be checked against it.
    pub fn start_login(
        &self,
        state: &str,
        nonce: &str,
        verifier: &str,
        now: i64,
    ) -> Result<(), WorkError> {
        self.db.execute(
            "INSERT INTO oidc_logins (state, nonce, verifier, created_at) VALUES (?1, ?2, ?3, ?4)",
            &[state.into(), nonce.into(), verifier.into(), now.into()],
        )?;
        Ok(())
    }

    /// Takes a sign-in back by its state, so it can only come back once. `(nonce, verifier)` if it's known and recent.
    pub fn finish_login(
        &self,
        state: &str,
        now: i64,
    ) -> Result<Option<(String, String)>, WorkError> {
        let login = self.db.query_opt(
            "SELECT nonce, verifier, created_at FROM oidc_logins WHERE state = ?1",
            &[state.into()],
            |row| Ok((row.get_string(0)?, row.get_string(1)?, row.get_i64(2)?)),
        )?;
        self.db
            .execute("DELETE FROM oidc_logins WHERE state = ?1", &[state.into()])?;
        Ok(login
            .filter(|(_, _, created_at)| now - created_at <= LOGIN_SECS)
            .map(|(nonce, verifier, _)| (nonce, verifier)))
    }

    /// Starts a session for a person who has signed in, lasting `SESSION_SECS`, and returns its id for the cookie.
    pub fn start_session(&self, username: &str, now: i64) -> Result<String, WorkError> {
        let id = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        self.db.execute(
            "INSERT INTO sessions (id, username, expires_at) VALUES (?1, ?2, ?3)",
            &[
                id.as_str().into(),
                username.into(),
                (now + SESSION_SECS).into(),
            ],
        )?;
        Ok(id)
    }

    /// Who a session belongs to, if it hasn't run out.
    pub fn session_user(&self, id: &str, now: i64) -> Result<Option<String>, WorkError> {
        Ok(self.db.query_opt(
            "SELECT username FROM sessions WHERE id = ?1 AND expires_at > ?2",
            &[id.into(), now.into()],
            |row| row.get_string(0),
        )?)
    }

    /// Ends a session, as signing out does.
    pub fn end_session(&self, id: &str) -> Result<(), WorkError> {
        self.db
            .execute("DELETE FROM sessions WHERE id = ?1", &[id.into()])?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Projects
    // -------------------------------------------------------------------------

    #[cfg(test)]
    pub fn create_project(
        &self,
        name: &str,
        summary: &str,
        spec: &str,
        created_by: &str,
        now: i64,
    ) -> Result<Project, WorkError> {
        self.create_project_with_repo(name, summary, spec, None, None, created_by, now)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_project_with_repo(
        &self,
        name: &str,
        summary: &str,
        spec: &str,
        repo: Option<&str>,
        default_branch: Option<&str>,
        created_by: &str,
        now: i64,
    ) -> Result<Project, WorkError> {
        if name.trim().is_empty() {
            return Err(WorkError::Invalid(
                "project name must not be empty".to_string(),
            ));
        }
        let repo = normalize_repo(repo);
        let default_branch = normalize_default_branch(default_branch);
        let id = new_id("PRJ");
        self.db.with_transaction(|db| {
            db.execute(
                "INSERT INTO projects (id, name, summary, spec, created_by, created_at, updated_at, repo, default_branch, spec_version)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?8, 1)",
                &[
                    id.as_str().into(),
                    name.into(),
                    summary.into(),
                    spec.into(),
                    created_by.into(),
                    now.into(),
                    repo.as_deref().into(),
                    default_branch.as_str().into(),
                ],
            )?;
            db.execute(
                "INSERT INTO project_spec_revisions (project_id, version, spec, actor, created_at)
                 VALUES (?1, 1, ?2, ?3, ?4)",
                &[id.as_str().into(), spec.into(), created_by.into(), now.into()],
            )?;
            Ok::<(), WorkError>(())
        })?;
        self.project(&id)
    }

    pub fn projects(&self) -> Result<Vec<Project>, WorkError> {
        self.projects_filtered(false)
    }

    pub fn projects_filtered(&self, include_archived: bool) -> Result<Vec<Project>, WorkError> {
        let sql = if include_archived {
            format!("SELECT {PROJECT_COLUMNS} FROM projects ORDER BY created_at, id")
        } else {
            format!(
                "SELECT {PROJECT_COLUMNS} FROM projects WHERE archived_at IS NULL ORDER BY created_at, id"
            )
        };
        Ok(self.db.query_all(&sql, &[], project_from_row)?)
    }

    pub fn set_project_archived(
        &self,
        id: &str,
        archived: bool,
        actor: &str,
        now: i64,
    ) -> Result<Project, WorkError> {
        self.project(id)?;
        let archived_at: Option<i64> = archived.then_some(now);
        self.db.execute(
            "UPDATE projects SET archived_at = ?2, updated_at = ?3 WHERE id = ?1",
            &[id.into(), archived_at.into(), now.into()],
        )?;
        let kind = if archived {
            "project_archived"
        } else {
            "project_unarchived"
        };
        self.record_event(
            Some(id),
            None,
            None,
            actor,
            kind,
            &serde_json::json!({ "archived": archived }),
            now,
        )?;
        self.project(id)
    }

    pub fn project(&self, id: &str) -> Result<Project, WorkError> {
        let sql = format!("SELECT {PROJECT_COLUMNS} FROM projects WHERE id = ?1");
        self.db
            .query_opt(&sql, &[id.into()], project_from_row)?
            .ok_or_else(|| WorkError::NotFound(id.to_string()))
    }

    /// Looks up the first Project with matching canonical `pr_url`.
    pub fn find_project_by_pr_url(&self, url: &str) -> Result<Option<Project>, WorkError> {
        let trimmed = url.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Ok(None);
        }
        let sql = format!(
            "SELECT {PROJECT_COLUMNS} FROM projects
             WHERE pr_url = ?1 OR pr_url = ?2
             ORDER BY updated_at DESC, id ASC
             LIMIT 1"
        );
        let with_slash = format!("{trimmed}/");
        Ok(self.db.query_opt(
            &sql,
            &[trimmed.into(), with_slash.as_str().into()],
            project_from_row,
        )?)
    }

    pub fn update_project(
        &self,
        id: &str,
        patch: &ProjectPatch,
        now: i64,
    ) -> Result<Project, WorkError> {
        self.update_project_by(id, patch, "system", now)
    }

    pub fn update_project_by(
        &self,
        id: &str,
        patch: &ProjectPatch,
        actor: &str,
        now: i64,
    ) -> Result<Project, WorkError> {
        self.db.with_transaction(|db| {
            let sql = format!("SELECT {PROJECT_COLUMNS} FROM projects WHERE id = ?1");
            let current = db
                .query_opt(&sql, &[id.into()], project_from_row)?
                .ok_or_else(|| WorkError::NotFound(id.to_string()))?;
            let name = patch.name.as_deref().unwrap_or(&current.name);
            if name.trim().is_empty() {
                return Err(WorkError::Invalid(
                    "project name must not be empty".to_string(),
                ));
            }
            let summary = patch.summary.as_deref().unwrap_or(&current.summary);
            let spec = patch.spec.as_deref().unwrap_or(&current.spec);
            let spec_changed = patch.spec.as_deref().is_some_and(|s| s != current.spec);
            let next_spec_version = if spec_changed {
                if let Some(base) = patch.base_spec_version
                    && base != current.spec_version
                {
                    return Err(WorkError::Conflict(format!(
                        "spec version conflict for {id}: expected {base}, current is {}",
                        current.spec_version
                    )));
                }
                current.spec_version + 1
            } else {
                current.spec_version
            };
            let status = patch.status.unwrap_or(current.status);
            let repo = match patch.repo.as_deref() {
                Some(raw) => normalize_repo(Some(raw)),
                None => current.repo.clone(),
            };
            let default_branch = match patch.default_branch.as_deref() {
                Some(raw) => normalize_default_branch(Some(raw)),
                None => current.default_branch.clone(),
            };
            let branch = match &patch.branch {
                Some(opt) => normalize_opt_string(opt.as_deref()),
                None => current.branch.clone(),
            };
            let pr_url = match &patch.pr_url {
                Some(opt) => normalize_opt_string(opt.as_deref()),
                None => current.pr_url.clone(),
            };
            let workflow_id = match &patch.workflow_id {
                Some(opt) => normalize_opt_string(opt.as_deref()),
                None => current.workflow_id.clone(),
            };
            let merge_method = match patch.merge_method.as_deref() {
                Some(raw) => validate_merge_method(raw)?,
                None => current.merge_method.clone(),
            };
            let review_agent = match &patch.review_agent {
                Some(opt) => opt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                None => current.review_agent.clone(),
            };
            let build_agent = match &patch.build_agent {
                Some(opt) => opt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                None => current.build_agent.clone(),
            };

            db.execute(
                "UPDATE projects
                 SET name = ?2, summary = ?3, spec = ?4, status = ?5, repo = ?6, default_branch = ?7,
                     branch = ?8, pr_url = ?9, workflow_id = ?10, merge_method = ?11,
                     spec_version = ?12, review_agent = ?13, build_agent = ?14, updated_at = ?15
                 WHERE id = ?1",
                &[
                    id.into(),
                    name.into(),
                    summary.into(),
                    spec.into(),
                    status.into(),
                    repo.as_deref().into(),
                    default_branch.as_str().into(),
                    branch.as_deref().into(),
                    pr_url.as_deref().into(),
                    workflow_id.as_deref().into(),
                    merge_method.as_str().into(),
                    next_spec_version.into(),
                    review_agent.as_deref().into(),
                    build_agent.as_deref().into(),
                    now.into(),
                ],
            )?;
            if spec_changed {
                db.execute(
                    "INSERT INTO project_spec_revisions (project_id, version, spec, actor, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    &[
                        id.into(),
                        next_spec_version.into(),
                        spec.into(),
                        actor.into(),
                        now.into(),
                    ],
                )?;
            }
            db.query_opt(&sql, &[id.into()], project_from_row)?
                .ok_or_else(|| WorkError::NotFound(id.to_string()))
        })
    }

    // -------------------------------------------------------------------------
    // Events
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn record_event(
        &self,
        project: Option<&str>,
        workflow_run_id: Option<&str>,
        run_id: Option<&str>,
        actor: &str,
        kind: &str,
        detail: &serde_json::Value,
        now: i64,
    ) -> Result<Event, WorkError> {
        let encoded = serde_json::to_string(detail).map_err(|error| {
            WorkError::Invalid(format!("event detail could not be encoded: {error}"))
        })?;
        let id = self.db.query_row(
            "INSERT INTO events (project, workflow_run_id, run_id, actor, kind, detail, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             RETURNING id",
            &[
                project.into(),
                workflow_run_id.into(),
                run_id.into(),
                actor.into(),
                kind.into(),
                encoded.into(),
                now.into(),
            ],
            |row| row.get_i64(0),
        )?;
        let event = Event {
            id,
            project: project.map(str::to_string),
            workflow_run_id: workflow_run_id.map(str::to_string),
            run_id: run_id.map(str::to_string),
            actor: actor.to_string(),
            kind: kind.to_string(),
            detail: detail.clone(),
            created_at: now,
        };
        if let Some(ref listener) = self.event_listener {
            listener(&event);
        }
        Ok(event)
    }

    pub fn events_for_project(&self, project: &str) -> Result<Vec<Event>, WorkError> {
        self.project(project)?;
        Ok(self.db.query_all(
            "SELECT id, project, workflow_run_id, run_id, actor, kind, detail, created_at
             FROM events WHERE project = ?1 ORDER BY id",
            &[project.into()],
            event_from_row,
        )?)
    }

    /// Returns the highest persisted event id, or `0` when the `events` table is empty.
    pub fn latest_event_id(&self) -> Result<i64, WorkError> {
        Ok(self
            .db
            .query_row("SELECT COALESCE(MAX(id), 0) FROM events", &[], |row| {
                row.get_i64(0)
            })?)
    }

    /// Returns persisted events with `id > after_id` matching the optional filters, ordered oldest first.
    pub fn events_after(
        &self,
        after_id: i64,
        project: Option<&str>,
        workflow_run_id: Option<&str>,
        kinds: &[String],
        limit: usize,
    ) -> Result<Vec<Event>, WorkError> {
        let mut sql = String::from(
            "SELECT id, project, workflow_run_id, run_id, actor, kind, detail, created_at
             FROM events
             WHERE id > ?1",
        );
        let mut params: Vec<crate::db::DbVal> = vec![after_id.into()];
        if let Some(project_id) = project {
            params.push(project_id.into());
            sql.push_str(&format!(" AND project = ?{}", params.len()));
        }
        if let Some(wf_run_id) = workflow_run_id {
            params.push(wf_run_id.into());
            sql.push_str(&format!(" AND workflow_run_id = ?{}", params.len()));
        }
        if !kinds.is_empty() {
            let placeholders: Vec<String> = kinds
                .iter()
                .map(|kind| {
                    params.push(kind.as_str().into());
                    format!("?{}", params.len())
                })
                .collect();
            sql.push_str(&format!(" AND kind IN ({})", placeholders.join(", ")));
        }
        params.push((limit.max(1) as i64).into());
        sql.push_str(&format!(" ORDER BY id ASC LIMIT ?{}", params.len()));
        Ok(self.db.query_all(&sql, &params, event_from_row)?)
    }

    // -------------------------------------------------------------------------
    // Comments & Agents
    // -------------------------------------------------------------------------

    pub fn comment(
        &self,
        project_id: &str,
        workflow_run_id: Option<&str>,
        run_id: Option<&str>,
        agent: &str,
        body: &str,
        now: i64,
    ) -> Result<Comment, WorkError> {
        self.project(project_id)?;
        let comment_id = self.db.query_row(
            "INSERT INTO comments (project_id, workflow_run_id, run_id, agent, body, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             RETURNING id",
            &[
                project_id.into(),
                workflow_run_id.into(),
                run_id.into(),
                agent.into(),
                body.into(),
                now.into(),
            ],
            |row| row.get_i64(0),
        )?;
        Ok(Comment {
            id: comment_id,
            project_id: project_id.to_string(),
            workflow_run_id: workflow_run_id.map(str::to_string),
            run_id: run_id.map(str::to_string),
            agent: agent.to_string(),
            body: body.to_string(),
            created_at: now,
        })
    }

    pub fn comments(&self, project_id: &str) -> Result<Vec<Comment>, WorkError> {
        self.project(project_id)?;
        Ok(self.db.query_all(
            "SELECT id, project_id, workflow_run_id, run_id, agent, body, created_at
             FROM comments WHERE project_id = ?1 ORDER BY id",
            &[project_id.into()],
            |row| {
                Ok(Comment {
                    id: row.get_i64(0)?,
                    project_id: row.get_string(1)?,
                    workflow_run_id: row.get_opt_string(2)?,
                    run_id: row.get_opt_string(3)?,
                    agent: row.get_string(4)?,
                    body: row.get_string(5)?,
                    created_at: row.get_i64(6)?,
                })
            },
        )?)
    }

    /// Makes a new agent, returning its token. The token is shown once and never stored, only its hash.
    pub fn add_agent(&self, name: &str) -> Result<String, WorkError> {
        let token = format!(
            "imk_{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        self.db.execute(
            "INSERT INTO agents (name, token_hash, revoked) VALUES (?1, ?2, 0)
             ON CONFLICT (name) DO UPDATE SET token_hash = excluded.token_hash, revoked = 0",
            &[name.into(), hash(&token).into()],
        )?;
        Ok(token)
    }

    /// Stops a token working. The agent's name stays, so its past Comments and claims still say who made them.
    pub fn revoke_agent(&self, name: &str) -> Result<(), WorkError> {
        let changed = self.db.execute(
            "UPDATE agents SET revoked = 1 WHERE name = ?1",
            &[name.into()],
        )?;
        if changed == 0 {
            return Err(WorkError::NotFound(name.to_string()));
        }
        Ok(())
    }

    /// The agent a token belongs to, if the token is one the server still accepts.
    pub fn agent_for_token(&self, token: &str) -> Result<Option<String>, WorkError> {
        Ok(self.db.query_opt(
            "SELECT name FROM agents WHERE token_hash = ?1 AND revoked = 0",
            &[hash(token).into()],
            |row| row.get_string(0),
        )?)
    }

    /// Lists all configured agent profiles in creation order.
    pub fn list_agent_profiles(&self) -> Result<Vec<AgentProfile>, WorkError> {
        let rows = self.db.query_all(
            "SELECT id, label, plugin_id, agent, model, permission_mode, sandbox, effort, \
                    is_default_review, default_roles_json, created_at, updated_at \
             FROM agent_profiles \
             ORDER BY created_at ASC, id ASC",
            &[],
            agent_profile_from_row,
        )?;
        Ok(rows)
    }

    /// Returns a single agent profile by id.
    pub fn agent_profile(&self, id: &str) -> Result<AgentProfile, WorkError> {
        self.db
            .query_opt(
                "SELECT id, label, plugin_id, agent, model, permission_mode, sandbox, effort, \
                        is_default_review, default_roles_json, created_at, updated_at \
                 FROM agent_profiles \
                 WHERE id = ?1",
                &[id.into()],
                agent_profile_from_row,
            )?
            .ok_or_else(|| WorkError::NotFound(format!("agent profile {id}")))
    }

    /// Returns the agent profile configured as default for `role`, if any.
    pub fn default_agent_profile_for_role(
        &self,
        role: &str,
    ) -> Result<Option<AgentProfile>, WorkError> {
        let role = validate_default_role(role)?;
        let profiles = self.list_agent_profiles()?;
        Ok(profiles
            .into_iter()
            .find(|p| p.default_roles.iter().any(|r| r == &role)))
    }

    /// Creates a new agent profile. Enforces per-role exclusivity across all roles in `default_roles` atomically.
    pub fn create_agent_profile(
        &self,
        input: &NewAgentProfile,
        now: i64,
    ) -> Result<AgentProfile, WorkError> {
        let label = require_non_empty(&input.label, "label")?;
        let agent = require_non_empty(&input.agent, "agent")?;
        let plugin_id = normalize_opt_string(input.plugin_id.as_deref());
        let model = normalize_opt_string(input.model.as_deref());
        let permission_mode =
            validate_permission_mode(input.permission_mode.as_deref().unwrap_or("ask"))?;
        let sandbox = validate_sandbox(input.sandbox.as_deref().unwrap_or("default"))?;
        let effort = validate_effort(input.effort.as_deref())?;
        let default_roles = normalize_default_roles(
            &input.default_roles,
            input.is_default_review,
            input.is_default_build,
        )?;
        let default_roles_json = encode_string_vec(&default_roles, "default_roles_json")?;
        let is_default_review = i64::from(default_roles.iter().any(|r| r == "plan_review"));
        let id = new_id("PRF");

        self.db.with_transaction(|db| {
            if !default_roles.is_empty() {
                clear_default_roles_on_others(db, &id, &default_roles, now)?;
            }
            db.execute(
                "INSERT INTO agent_profiles (
                    id, label, plugin_id, agent, model, permission_mode, sandbox, effort,
                    is_default_review, default_roles_json, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
                &[
                    id.as_str().into(),
                    label.as_str().into(),
                    plugin_id.as_deref().into(),
                    agent.as_str().into(),
                    model.as_deref().into(),
                    permission_mode.as_str().into(),
                    sandbox.as_str().into(),
                    effort.as_deref().into(),
                    is_default_review.into(),
                    default_roles_json.as_str().into(),
                    now.into(),
                ],
            )?;
            Ok::<(), WorkError>(())
        })?;
        self.agent_profile(&id)
    }

    /// Updates an existing agent profile. Enforces per-role exclusivity across all roles in `default_roles` atomically.
    pub fn update_agent_profile(
        &self,
        id: &str,
        patch: &AgentProfilePatch,
        now: i64,
    ) -> Result<AgentProfile, WorkError> {
        let mut profile = self.agent_profile(id)?;
        if let Some(raw) = &patch.label {
            profile.label = require_non_empty(raw, "label")?;
        }
        if let Some(raw) = &patch.plugin_id {
            profile.plugin_id = normalize_opt_string(raw.as_deref());
        }
        if let Some(raw) = &patch.agent {
            profile.agent = require_non_empty(raw, "agent")?;
        }
        if let Some(raw) = &patch.model {
            profile.model = normalize_opt_string(raw.as_deref());
        }
        if let Some(raw) = &patch.permission_mode {
            profile.permission_mode = validate_permission_mode(raw)?;
        }
        if let Some(raw) = &patch.sandbox {
            profile.sandbox = validate_sandbox(raw)?;
        }
        if let Some(raw) = &patch.effort {
            profile.effort = validate_effort(raw.as_deref())?;
        }
        let mut roles = match &patch.default_roles {
            Some(raw_roles) => normalize_default_roles(raw_roles, false, false)?,
            None => profile.default_roles.clone(),
        };
        if let Some(flag) = patch.is_default_review {
            set_default_role(&mut roles, "plan_review", flag);
        }
        if let Some(flag) = patch.is_default_build {
            set_default_role(&mut roles, "build", flag);
        }
        profile.default_roles = roles;
        profile.is_default_review = profile.default_roles.iter().any(|r| r == "plan_review");
        profile.is_default_build = profile.default_roles.iter().any(|r| r == "build");
        let default_roles_json = encode_string_vec(&profile.default_roles, "default_roles_json")?;
        profile.updated_at = now;

        self.db.with_transaction(|db| {
            if !profile.default_roles.is_empty() {
                clear_default_roles_on_others(db, id, &profile.default_roles, now)?;
            }
            db.execute(
                "UPDATE agent_profiles SET
                    label = ?1, plugin_id = ?2, agent = ?3, model = ?4,
                    permission_mode = ?5, sandbox = ?6, effort = ?7,
                    is_default_review = ?8, default_roles_json = ?9, updated_at = ?10
                 WHERE id = ?11",
                &[
                    profile.label.as_str().into(),
                    profile.plugin_id.as_deref().into(),
                    profile.agent.as_str().into(),
                    profile.model.as_deref().into(),
                    profile.permission_mode.as_str().into(),
                    profile.sandbox.as_str().into(),
                    profile.effort.as_deref().into(),
                    i64::from(profile.is_default_review).into(),
                    default_roles_json.as_str().into(),
                    now.into(),
                    id.into(),
                ],
            )?;
            Ok::<(), WorkError>(())
        })?;
        self.agent_profile(id)
    }

    /// Deletes an agent profile by id.
    pub fn delete_agent_profile(&self, id: &str) -> Result<(), WorkError> {
        let deleted = self
            .db
            .execute("DELETE FROM agent_profiles WHERE id = ?1", &[id.into()])?;
        if deleted == 0 {
            return Err(WorkError::NotFound(format!("agent profile {id}")));
        }
        Ok(())
    }

    /// Lists all declarative agent types ordered by id.
    pub fn list_agent_types(&self) -> Result<Vec<AgentType>, WorkError> {
        let rows = self.db.query_all(
            &format!("SELECT {AGENT_TYPE_COLUMNS} FROM agent_types ORDER BY id ASC"),
            &[],
            agent_type_from_row,
        )?;
        Ok(rows)
    }

    /// Returns a single agent type by id.
    pub fn agent_type(&self, id: &str) -> Result<AgentType, WorkError> {
        self.db
            .query_opt(
                &format!("SELECT {AGENT_TYPE_COLUMNS} FROM agent_types WHERE id = ?1"),
                &[id.into()],
                agent_type_from_row,
            )?
            .ok_or_else(|| WorkError::NotFound(format!("agent type {id}")))
    }

    /// Creates a new declarative agent type.
    pub fn create_agent_type(
        &self,
        input: &NewAgentType,
        now: i64,
    ) -> Result<AgentType, WorkError> {
        let id = validate_agent_type_id(&input.id)?;
        let label = require_non_empty(&input.label, "label")?;
        let bin = require_non_empty(&input.bin, "bin")?;
        let subcommand_json = encode_string_vec(&input.subcommand, "subcommand")?;
        let model_flag = normalize_opt_string(input.model_flag.as_deref());
        let prompt_flag = normalize_opt_string(input.prompt_flag.as_deref());
        let print_prompt_flag = normalize_opt_string(input.print_prompt_flag.as_deref());
        let ask_args_json = encode_string_vec(&input.ask_args, "ask_args")?;
        let auto_edit_args_json = encode_string_vec(&input.auto_edit_args, "auto_edit_args")?;
        let yolo_args_json = encode_string_vec(&input.yolo_args, "yolo_args")?;
        let sandbox_off_args_json = encode_string_vec(&input.sandbox_off_args, "sandbox_off_args")?;
        let effort_flag = normalize_opt_string(input.effort_flag.as_deref());
        let mcp_approve_args_json = encode_string_vec(&input.mcp_approve_args, "mcp_approve_args")?;
        let acp_args_json = encode_string_vec(&input.acp_args, "acp_args")?;
        let extra_args_json = encode_string_vec(&input.extra_args, "extra_args")?;

        match self.db.execute(
            "INSERT INTO agent_types (
                id, label, bin, subcommand_json, model_flag, prompt_flag, print_prompt_flag,
                ask_args_json, auto_edit_args_json, yolo_args_json, sandbox_off_args_json,
                effort_flag, mcp_approve_args_json, acp_args_json, extra_args_json, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?16)",
            &[
                id.as_str().into(),
                label.as_str().into(),
                bin.as_str().into(),
                subcommand_json.as_str().into(),
                model_flag.as_deref().into(),
                prompt_flag.as_deref().into(),
                print_prompt_flag.as_deref().into(),
                ask_args_json.as_str().into(),
                auto_edit_args_json.as_str().into(),
                yolo_args_json.as_str().into(),
                sandbox_off_args_json.as_str().into(),
                effort_flag.as_deref().into(),
                mcp_approve_args_json.as_str().into(),
                acp_args_json.as_str().into(),
                extra_args_json.as_str().into(),
                now.into(),
            ],
        ) {
            Ok(_) => self.agent_type(&id),
            Err(error) if error.is_unique_violation() => {
                Err(WorkError::Conflict(format!("agent type {id} already exists")))
            }
            Err(error) => Err(WorkError::Database(error)),
        }
    }

    /// Updates an existing declarative agent type.
    pub fn update_agent_type(
        &self,
        id: &str,
        patch: &AgentTypePatch,
        now: i64,
    ) -> Result<AgentType, WorkError> {
        let mut agent_type = self.agent_type(id)?;
        if let Some(raw) = &patch.label {
            agent_type.label = require_non_empty(raw, "label")?;
        }
        if let Some(raw) = &patch.bin {
            agent_type.bin = require_non_empty(raw, "bin")?;
        }
        if let Some(values) = &patch.subcommand {
            agent_type.subcommand = values.clone();
        }
        if let Some(raw) = &patch.model_flag {
            agent_type.model_flag = normalize_opt_string(raw.as_deref());
        }
        if let Some(raw) = &patch.prompt_flag {
            agent_type.prompt_flag = normalize_opt_string(raw.as_deref());
        }
        if let Some(raw) = &patch.print_prompt_flag {
            agent_type.print_prompt_flag = normalize_opt_string(raw.as_deref());
        }
        if let Some(values) = &patch.ask_args {
            agent_type.ask_args = values.clone();
        }
        if let Some(values) = &patch.auto_edit_args {
            agent_type.auto_edit_args = values.clone();
        }
        if let Some(values) = &patch.yolo_args {
            agent_type.yolo_args = values.clone();
        }
        if let Some(values) = &patch.sandbox_off_args {
            agent_type.sandbox_off_args = values.clone();
        }
        if let Some(raw) = &patch.effort_flag {
            agent_type.effort_flag = normalize_opt_string(raw.as_deref());
        }
        if let Some(values) = &patch.mcp_approve_args {
            agent_type.mcp_approve_args = values.clone();
        }
        if let Some(values) = &patch.acp_args {
            agent_type.acp_args = values.clone();
        }
        if let Some(values) = &patch.extra_args {
            agent_type.extra_args = values.clone();
        }

        let subcommand_json = encode_string_vec(&agent_type.subcommand, "subcommand")?;
        let ask_args_json = encode_string_vec(&agent_type.ask_args, "ask_args")?;
        let auto_edit_args_json = encode_string_vec(&agent_type.auto_edit_args, "auto_edit_args")?;
        let yolo_args_json = encode_string_vec(&agent_type.yolo_args, "yolo_args")?;
        let sandbox_off_args_json =
            encode_string_vec(&agent_type.sandbox_off_args, "sandbox_off_args")?;
        let mcp_approve_args_json =
            encode_string_vec(&agent_type.mcp_approve_args, "mcp_approve_args")?;
        let acp_args_json = encode_string_vec(&agent_type.acp_args, "acp_args")?;
        let extra_args_json = encode_string_vec(&agent_type.extra_args, "extra_args")?;

        self.db.execute(
            "UPDATE agent_types SET
                label = ?1, bin = ?2, subcommand_json = ?3, model_flag = ?4, prompt_flag = ?5,
                print_prompt_flag = ?6, ask_args_json = ?7, auto_edit_args_json = ?8,
                yolo_args_json = ?9, sandbox_off_args_json = ?10, effort_flag = ?11,
                mcp_approve_args_json = ?12, acp_args_json = ?13, extra_args_json = ?14, updated_at = ?15
             WHERE id = ?16",
            &[
                agent_type.label.as_str().into(),
                agent_type.bin.as_str().into(),
                subcommand_json.as_str().into(),
                agent_type.model_flag.as_deref().into(),
                agent_type.prompt_flag.as_deref().into(),
                agent_type.print_prompt_flag.as_deref().into(),
                ask_args_json.as_str().into(),
                auto_edit_args_json.as_str().into(),
                yolo_args_json.as_str().into(),
                sandbox_off_args_json.as_str().into(),
                agent_type.effort_flag.as_deref().into(),
                mcp_approve_args_json.as_str().into(),
                acp_args_json.as_str().into(),
                extra_args_json.as_str().into(),
                now.into(),
                id.into(),
            ],
        )?;
        self.agent_type(id)
    }

    /// Deletes a declarative agent type by id.
    pub fn delete_agent_type(&self, id: &str) -> Result<(), WorkError> {
        let deleted = self
            .db
            .execute("DELETE FROM agent_types WHERE id = ?1", &[id.into()])?;
        if deleted == 0 {
            return Err(WorkError::NotFound(format!("agent type {id}")));
        }
        Ok(())
    }

    /// Inserts or updates a worker registration for the authenticated owner.
    pub fn upsert_worker_heartbeat(
        &self,
        owner: &str,
        input: &WorkerHeartbeatInput,
        now: i64,
    ) -> Result<Worker, WorkError> {
        let owner = owner.trim();
        if owner.is_empty() {
            return Err(WorkError::Invalid(
                "worker owner must not be empty".to_string(),
            ));
        }
        let name = input.name.trim();
        if name.is_empty() {
            return Err(WorkError::Invalid(
                "worker name must not be empty".to_string(),
            ));
        }
        let kind = input
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("herdr");
        let status = input
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("online");

        let mut seen = HashSet::new();
        let mut repos = Vec::new();
        for raw in &input.repos {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                repos.push(trimmed.to_string());
            }
        }
        let repos_json = encode_string_vec(&repos, "repos")?;
        let id = new_id("WRK");

        self.db.execute(
            "INSERT INTO workers (
                id, owner, name, kind, repos_json, status, last_seen_at, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (owner, name) DO UPDATE SET
                kind = excluded.kind,
                repos_json = excluded.repos_json,
                status = excluded.status,
                last_seen_at = excluded.last_seen_at",
            &[
                id.as_str().into(),
                owner.into(),
                name.into(),
                kind.into(),
                repos_json.as_str().into(),
                status.into(),
                now.into(),
                now.into(),
            ],
        )?;

        self.db
            .query_row(
                "SELECT id, owner, name, kind, repos_json, status, last_seen_at, created_at
                 FROM workers
                 WHERE owner = ?1 AND name = ?2",
                &[owner.into(), name.into()],
                |row| worker_from_row(row, now),
            )
            .map_err(WorkError::from)
    }

    /// Lists registered workers, optionally scoped to a single owner, ordered by recency then name.
    pub fn list_workers(&self, owner: Option<&str>, now: i64) -> Result<Vec<Worker>, WorkError> {
        match owner {
            Some(owner) => self.db.query_all(
                "SELECT id, owner, name, kind, repos_json, status, last_seen_at, created_at
                 FROM workers
                 WHERE owner = ?1
                 ORDER BY last_seen_at DESC, name ASC",
                &[owner.into()],
                |row| worker_from_row(row, now),
            ),
            None => self.db.query_all(
                "SELECT id, owner, name, kind, repos_json, status, last_seen_at, created_at
                 FROM workers
                 ORDER BY last_seen_at DESC, name ASC",
                &[],
                |row| worker_from_row(row, now),
            ),
        }
        .map_err(WorkError::from)
    }

    /// Deletes a worker registration if owned by `owner`.
    pub fn delete_worker(&self, id: &str, owner: &str) -> Result<(), WorkError> {
        let existing_owner = self.db.query_opt(
            "SELECT owner FROM workers WHERE id = ?1",
            &[id.into()],
            |row| row.get_string(0),
        )?;
        match existing_owner {
            None => Err(WorkError::NotFound(format!("worker {id}"))),
            Some(existing) if existing != owner => Err(WorkError::Conflict(format!(
                "worker {id} is owned by another user"
            ))),
            Some(_) => {
                self.db.execute(
                    "DELETE FROM workers WHERE id = ?1 AND owner = ?2",
                    &[id.into(), owner.into()],
                )?;
                Ok(())
            }
        }
    }
}

fn worker_from_row(row: &DbRow, now: i64) -> Result<Worker, DbError> {
    let last_seen_at = row.get_i64(6)?;
    Ok(Worker {
        id: row.get_string(0)?,
        owner: row.get_string(1)?,
        name: row.get_string(2)?,
        kind: row.get_string(3)?,
        repos: decode_string_vec(row.get_string(4)?, "repos")?,
        status: row.get_string(5)?,
        last_seen_at,
        created_at: row.get_i64(7)?,
        online: now.saturating_sub(last_seen_at) <= WORKER_ONLINE_WINDOW_SECS,
    })
}

fn validate_default_role(raw: &str) -> Result<String, WorkError> {
    let role = raw.trim().to_ascii_lowercase();
    if role.is_empty()
        || !role
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(WorkError::Invalid(format!(
            "invalid default role '{raw}': must match [a-z0-9_-]+"
        )));
    }
    Ok(role)
}

fn normalize_default_roles(
    raw_roles: &[String],
    include_plan_review: bool,
    include_build: bool,
) -> Result<Vec<String>, WorkError> {
    let mut out = Vec::new();
    for raw in raw_roles {
        let role = validate_default_role(raw)?;
        if !out.contains(&role) {
            out.push(role);
        }
    }
    if include_plan_review && !out.iter().any(|r| r == "plan_review") {
        out.push("plan_review".to_string());
    }
    if include_build && !out.iter().any(|r| r == "build") {
        out.push("build".to_string());
    }
    Ok(out)
}

fn set_default_role(roles: &mut Vec<String>, role: &str, enabled: bool) {
    if enabled {
        if !roles.iter().any(|r| r == role) {
            roles.push(role.to_string());
        }
    } else {
        roles.retain(|r| r != role);
    }
}

fn clear_default_roles_on_others(
    db: &Db,
    exclude_id: &str,
    roles_to_clear: &[String],
    now: i64,
) -> Result<(), WorkError> {
    let rows = db.query_all(
        "SELECT id, is_default_review, default_roles_json
         FROM agent_profiles
         WHERE id != ?1",
        &[exclude_id.into()],
        |row| Ok((row.get_string(0)?, row.get_i64(1)? != 0, row.get_string(2)?)),
    )?;
    for (other_id, was_default_review, roles_json) in rows {
        let mut other_roles =
            decode_string_vec(roles_json, "default_roles_json").unwrap_or_default();
        if was_default_review && !other_roles.iter().any(|r| r == "plan_review") {
            other_roles.push("plan_review".to_string());
        }
        let before_len = other_roles.len();
        other_roles.retain(|r| !roles_to_clear.iter().any(|c| c == r));
        let now_default_review = other_roles.iter().any(|r| r == "plan_review");
        if other_roles.len() != before_len || now_default_review != was_default_review {
            let encoded = encode_string_vec(&other_roles, "default_roles_json")?;
            db.execute(
                "UPDATE agent_profiles
                 SET is_default_review = ?2, default_roles_json = ?3, updated_at = ?4
                 WHERE id = ?1",
                &[
                    other_id.as_str().into(),
                    i64::from(now_default_review).into(),
                    encoded.as_str().into(),
                    now.into(),
                ],
            )?;
        }
    }
    Ok(())
}

fn validate_agent_type_id(raw: &str) -> Result<String, WorkError> {
    let id = require_non_empty(raw, "id")?;
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(WorkError::Invalid(format!(
            "invalid id '{id}': must match [a-zA-Z0-9_-]+"
        )));
    }
    Ok(id)
}

fn encode_string_vec(values: &[String], field: &str) -> Result<String, WorkError> {
    serde_json::to_string(values)
        .map_err(|error| WorkError::Invalid(format!("{field} could not be encoded: {error}")))
}

fn decode_string_vec(raw: String, field: &str) -> Result<Vec<String>, DbError> {
    serde_json::from_str(&raw)
        .map_err(|error| DbError::Message(format!("{field} could not be decoded: {error}")))
}

fn require_non_empty(raw: &str, field: &str) -> Result<String, WorkError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(WorkError::Invalid(format!("{field} must not be empty")));
    }
    Ok(trimmed.to_string())
}

fn normalize_opt_string(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn validate_permission_mode(raw: &str) -> Result<String, WorkError> {
    match raw.trim() {
        "ask" | "auto_edit" | "yolo" => Ok(raw.trim().to_string()),
        other => Err(WorkError::Invalid(format!(
            "invalid permission_mode '{other}': expected ask, auto_edit, or yolo"
        ))),
    }
}

fn validate_sandbox(raw: &str) -> Result<String, WorkError> {
    match raw.trim() {
        "default" | "off" => Ok(raw.trim().to_string()),
        other => Err(WorkError::Invalid(format!(
            "invalid sandbox '{other}': expected default or off"
        ))),
    }
}

fn validate_effort(raw: Option<&str>) -> Result<Option<String>, WorkError> {
    match normalize_opt_string(raw) {
        None => Ok(None),
        Some(value) if matches!(value.as_str(), "low" | "medium" | "high") => Ok(Some(value)),
        Some(other) => Err(WorkError::Invalid(format!(
            "invalid effort '{other}': expected low, medium, or high"
        ))),
    }
}

fn agent_profile_from_row(row: &DbRow) -> Result<AgentProfile, DbError> {
    let legacy_review = row.get_i64(8)? != 0;
    let mut default_roles = decode_string_vec(row.get_string(9)?, "default_roles_json")?;
    if legacy_review && !default_roles.iter().any(|r| r == "plan_review") {
        default_roles.push("plan_review".to_string());
    }
    let is_default_review = default_roles.iter().any(|r| r == "plan_review");
    let is_default_build = default_roles.iter().any(|r| r == "build");
    Ok(AgentProfile {
        id: row.get_string(0)?,
        label: row.get_string(1)?,
        plugin_id: row.get_opt_string(2)?,
        agent: row.get_string(3)?,
        model: row.get_opt_string(4)?,
        permission_mode: row.get_string(5)?,
        sandbox: row.get_string(6)?,
        effort: row.get_opt_string(7)?,
        is_default_review,
        is_default_build,
        default_roles,
        created_at: row.get_i64(10)?,
        updated_at: row.get_i64(11)?,
    })
}

fn agent_type_from_row(row: &DbRow) -> Result<AgentType, DbError> {
    Ok(AgentType {
        id: row.get_string(0)?,
        label: row.get_string(1)?,
        bin: row.get_string(2)?,
        subcommand: decode_string_vec(row.get_string(3)?, "subcommand_json")?,
        model_flag: row.get_opt_string(4)?,
        prompt_flag: row.get_opt_string(5)?,
        print_prompt_flag: row.get_opt_string(6)?,
        ask_args: decode_string_vec(row.get_string(7)?, "ask_args_json")?,
        auto_edit_args: decode_string_vec(row.get_string(8)?, "auto_edit_args_json")?,
        yolo_args: decode_string_vec(row.get_string(9)?, "yolo_args_json")?,
        sandbox_off_args: decode_string_vec(row.get_string(10)?, "sandbox_off_args_json")?,
        effort_flag: row.get_opt_string(11)?,
        mcp_approve_args: decode_string_vec(row.get_string(12)?, "mcp_approve_args_json")?,
        acp_args: decode_string_vec(row.get_string(13)?, "acp_args_json")?,
        extra_args: decode_string_vec(row.get_string(14)?, "extra_args_json")?,
        created_at: row.get_i64(15)?,
        updated_at: row.get_i64(16)?,
    })
}

fn normalize_repo(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn normalize_default_branch(raw: Option<&str>) -> String {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("main")
        .to_string()
}

pub(crate) fn parse_col<T>(parsed: Result<T, WorkError>) -> Result<T, DbError> {
    parsed.map_err(|error| DbError::Message(error.to_string()))
}

pub(crate) fn parse_opt_col<T>(
    raw: Option<String>,
    parse: impl FnOnce(&str) -> Result<T, WorkError>,
) -> Result<Option<T>, DbError> {
    raw.map(|text| parse_col(parse(&text))).transpose()
}

pub(crate) fn new_id(prefix: &str) -> String {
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

fn validate_merge_method(raw: &str) -> Result<String, WorkError> {
    match raw.trim() {
        "squash" | "merge" | "rebase" => Ok(raw.trim().to_string()),
        other => Err(WorkError::Invalid(format!(
            "invalid merge_method '{other}': expected squash, merge, or rebase"
        ))),
    }
}

fn project_from_row(row: &DbRow) -> Result<Project, DbError> {
    Ok(Project {
        id: row.get_string(0)?,
        name: row.get_string(1)?,
        summary: row.get_string(2)?,
        spec: row.get_string(3)?,
        status: parse_col(ProjectStatus::parse(&row.get_string(4)?))?,
        approval_status: parse_col(ApprovalStatus::parse(&row.get_string(5)?))?,
        approved_by: row.get_opt_string(6)?,
        approved_at: row.get_opt_i64(7)?,
        approval_note: row.get_opt_string(8)?,
        created_by: row.get_string(9)?,
        created_at: row.get_i64(10)?,
        updated_at: row.get_i64(11)?,
        archived_at: row.get_opt_i64(12)?,
        repo: row.get_opt_string(13)?,
        default_branch: row.get_string(14)?,
        branch: row.get_opt_string(15)?,
        pr_url: row.get_opt_string(16)?,
        workflow_id: row.get_opt_string(17)?,
        merge_method: row.get_string(18)?,
        spec_version: row.get_i64(19)?,
        review_agent: row.get_opt_string(20)?,
        build_agent: row.get_opt_string(21)?,
    })
}

fn event_from_row(row: &DbRow) -> Result<Event, DbError> {
    let detail_json = row.get_string(6)?;
    let detail: serde_json::Value =
        serde_json::from_str(&detail_json).unwrap_or_else(|_| serde_json::json!({}));
    Ok(Event {
        id: row.get_i64(0)?,
        project: row.get_opt_string(1)?,
        workflow_run_id: row.get_opt_string(2)?,
        run_id: row.get_opt_string(3)?,
        actor: row.get_string(4)?,
        kind: row.get_string(5)?,
        detail,
        created_at: row.get_i64(7)?,
    })
}

fn hash(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_persist_plan_workflow_fields_and_lookup_by_pr_url() {
        let store = Store::in_memory().unwrap();
        let created = store
            .create_project_with_repo(
                "Plan A",
                "Summary",
                "# Spec",
                Some("phin-tech/infinite-monkeys"),
                Some("main"),
                "alice",
                1_000,
            )
            .unwrap();
        assert_eq!(created.branch, None);
        assert_eq!(created.pr_url, None);
        assert_eq!(created.workflow_id, None);
        assert_eq!(created.merge_method, "squash");
        assert_eq!(created.default_branch, "main");
        assert_eq!(created.spec_version, 1);

        let updated = store
            .update_project_by(
                &created.id,
                &ProjectPatch {
                    branch: Some(Some("plan/prj-test".to_string())),
                    pr_url: Some(Some(
                        "https://github.com/phin-tech/infinite-monkeys/pull/42".to_string(),
                    )),
                    merge_method: Some("rebase".to_string()),
                    ..ProjectPatch::default()
                },
                "alice",
                1_010,
            )
            .unwrap();
        assert_eq!(updated.branch.as_deref(), Some("plan/prj-test"));
        assert_eq!(
            updated.pr_url.as_deref(),
            Some("https://github.com/phin-tech/infinite-monkeys/pull/42")
        );
        assert_eq!(updated.merge_method, "rebase");

        let found = store
            .find_project_by_pr_url("https://github.com/phin-tech/infinite-monkeys/pull/42/")
            .unwrap()
            .unwrap();
        assert_eq!(found.id, created.id);
        assert!(
            store
                .find_project_by_pr_url("https://github.com/phin-tech/infinite-monkeys/pull/99")
                .unwrap()
                .is_none()
        );

        let bad_merge = store.update_project(
            &created.id,
            &ProjectPatch {
                merge_method: Some("fast-forward".to_string()),
                ..ProjectPatch::default()
            },
            1_020,
        );
        assert!(matches!(bad_merge, Err(WorkError::Invalid(_))));
    }

    #[test]
    fn comments_and_events_are_keyed_on_project_and_ordered() {
        let store = Store::in_memory().unwrap();
        let project = store
            .create_project("Plan B", "", "", "alice", 1_000)
            .unwrap();

        let c1 = store
            .comment(&project.id, None, None, "builder", "First note", 1_010)
            .unwrap();
        let c2 = store
            .comment(&project.id, None, None, "reviewer", "Second note", 1_020)
            .unwrap();
        let comments = store.comments(&project.id).unwrap();
        assert_eq!(comments, vec![c1, c2]);

        let err = store.comment("PRJ-missing", None, None, "builder", "nope", 1_030);
        assert!(matches!(err, Err(WorkError::NotFound(_))));

        store
            .record_event(
                Some(&project.id),
                None,
                None,
                "alice",
                "plan_created",
                &serde_json::json!({ "ok": true }),
                1_040,
            )
            .unwrap();
        let events = store.events_for_project(&project.id).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "plan_created");
        assert_eq!(events[0].detail, serde_json::json!({ "ok": true }));
    }

    #[test]
    fn a_token_identifies_its_agent_and_stops_working_when_revoked() {
        let store = Store::in_memory().unwrap();
        let token = store.add_agent("builder").unwrap();
        assert_eq!(
            store.agent_for_token(&token).unwrap().as_deref(),
            Some("builder")
        );
        store.revoke_agent("builder").unwrap();
        assert_eq!(store.agent_for_token(&token).unwrap(), None);
        assert!(matches!(
            store.revoke_agent("missing"),
            Err(WorkError::NotFound(_))
        ));
    }

    #[test]
    fn projects_archive_unarchive_and_filter() {
        let store = Store::in_memory().unwrap();
        let project = store
            .create_project("Archivable", "", "", "alice", 1_000)
            .unwrap();
        assert_eq!(store.projects().unwrap().len(), 1);
        store
            .set_project_archived(&project.id, true, "alice", 1_010)
            .unwrap();
        assert_eq!(store.projects().unwrap().len(), 0);
        assert_eq!(store.projects_filtered(true).unwrap().len(), 1);
        store
            .set_project_archived(&project.id, false, "alice", 1_020)
            .unwrap();
        assert_eq!(store.projects().unwrap().len(), 1);
    }

    #[test]
    fn agent_profile_crud_validation_and_default_review_exclusivity() {
        let store = Store::in_memory().unwrap();

        let p1 = store
            .create_agent_profile(
                &NewAgentProfile {
                    label: "Claude Reviewer".to_string(),
                    plugin_id: Some("herdr".to_string()),
                    agent: "claude".to_string(),
                    model: Some("claude-sonnet-4".to_string()),
                    permission_mode: None,
                    sandbox: None,
                    effort: Some("high".to_string()),
                    is_default_review: true,
                    ..NewAgentProfile::default()
                },
                100,
            )
            .unwrap();
        assert!(p1.id.starts_with("PRF-"));
        assert_eq!(p1.permission_mode, "ask");
        assert_eq!(p1.sandbox, "default");
        assert_eq!(p1.effort.as_deref(), Some("high"));
        assert!(p1.is_default_review);

        // Creating a second default review profile clears the flag on the first.
        let p2 = store
            .create_agent_profile(
                &NewAgentProfile {
                    label: "Codex Fast".to_string(),
                    plugin_id: None,
                    agent: "codex".to_string(),
                    model: None,
                    permission_mode: Some("auto_edit".to_string()),
                    sandbox: Some("off".to_string()),
                    effort: Some("low".to_string()),
                    is_default_review: true,
                    ..NewAgentProfile::default()
                },
                200,
            )
            .unwrap();
        assert!(p2.is_default_review);
        assert!(!store.agent_profile(&p1.id).unwrap().is_default_review);

        let listed = store.list_agent_profiles().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, p1.id);
        assert_eq!(listed[1].id, p2.id);

        // Patching p1 back to default clears p2 and updates nullable fields via double_option.
        let updated = store
            .update_agent_profile(
                &p1.id,
                &AgentProfilePatch {
                    model: Some(None),
                    effort: Some(Some("medium".to_string())),
                    permission_mode: Some("yolo".to_string()),
                    is_default_review: Some(true),
                    ..AgentProfilePatch::default()
                },
                300,
            )
            .unwrap();
        assert_eq!(updated.model, None);
        assert_eq!(updated.effort.as_deref(), Some("medium"));
        assert_eq!(updated.permission_mode, "yolo");
        assert!(updated.is_default_review);
        assert!(!store.agent_profile(&p2.id).unwrap().is_default_review);

        // Validation errors.
        assert!(matches!(
            store.create_agent_profile(
                &NewAgentProfile {
                    label: "   ".to_string(),
                    agent: "claude".to_string(),
                    ..NewAgentProfile::default()
                },
                400,
            ),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            store.create_agent_profile(
                &NewAgentProfile {
                    label: "Bad".to_string(),
                    agent: "".to_string(),
                    ..NewAgentProfile::default()
                },
                400,
            ),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            store.create_agent_profile(
                &NewAgentProfile {
                    label: "Bad Mode".to_string(),
                    agent: "claude".to_string(),
                    permission_mode: Some("bypass".to_string()),
                    ..NewAgentProfile::default()
                },
                400,
            ),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            store.create_agent_profile(
                &NewAgentProfile {
                    label: "Bad Sandbox".to_string(),
                    agent: "claude".to_string(),
                    sandbox: Some("strict".to_string()),
                    ..NewAgentProfile::default()
                },
                400,
            ),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            store.create_agent_profile(
                &NewAgentProfile {
                    label: "Bad Effort".to_string(),
                    agent: "claude".to_string(),
                    effort: Some("max".to_string()),
                    ..NewAgentProfile::default()
                },
                400,
            ),
            Err(WorkError::Invalid(_))
        ));

        // Delete.
        store.delete_agent_profile(&p2.id).unwrap();
        assert!(matches!(
            store.agent_profile(&p2.id),
            Err(WorkError::NotFound(_))
        ));
        assert!(matches!(
            store.delete_agent_profile(&p2.id),
            Err(WorkError::NotFound(_))
        ));
    }

    #[test]
    fn agent_type_seeds_crud_and_validation() {
        let store = Store::in_memory().unwrap();

        let seeded = store.list_agent_types().unwrap();
        let seeded_ids: Vec<&str> = seeded.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(
            seeded_ids,
            vec![
                "agy",
                "claude",
                "codex",
                "cursor-agent",
                "gemini",
                "omp",
                "opencode",
                "pi",
            ]
        );

        let opencode = store.agent_type("opencode").unwrap();
        assert_eq!(opencode.label, "OpenCode");
        assert_eq!(opencode.subcommand, vec!["run"]);
        assert_eq!(opencode.effort_flag.as_deref(), Some("--variant"));

        let cursor = store.agent_type("cursor-agent").unwrap();
        assert_eq!(cursor.sandbox_off_args, vec!["--sandbox", "disabled"]);
        assert_eq!(cursor.mcp_approve_args, vec!["--approve-mcps"]);

        let agy = store.agent_type("agy").unwrap();
        assert_eq!(agy.prompt_flag.as_deref(), Some("-i"));
        assert_eq!(agy.print_prompt_flag.as_deref(), Some("-p"));
        assert_eq!(agy.auto_edit_args, vec!["--mode", "accept-edits"]);

        for id in ["claude", "agy", "pi", "omp", "cursor-agent"] {
            assert_eq!(
                store.agent_type(id).unwrap().print_prompt_flag.as_deref(),
                Some("-p"),
                "expected {id} print_prompt_flag to be -p"
            );
        }
        for id in ["codex", "gemini", "opencode"] {
            assert_eq!(
                store.agent_type(id).unwrap().print_prompt_flag,
                None,
                "expected {id} print_prompt_flag to be None"
            );
        }

        // Create.
        let created = store
            .create_agent_type(
                &NewAgentType {
                    id: "custom_agent-1".to_string(),
                    label: "Custom Agent".to_string(),
                    bin: "custom-cli".to_string(),
                    subcommand: vec!["chat".to_string()],
                    model_flag: Some("-m".to_string()),
                    prompt_flag: Some("-i".to_string()),
                    print_prompt_flag: Some("-p".to_string()),
                    ask_args: vec!["--ask".to_string()],
                    auto_edit_args: vec!["--auto".to_string()],
                    yolo_args: vec!["--yolo".to_string()],
                    sandbox_off_args: vec!["--no-sandbox".to_string()],
                    effort_flag: Some("--effort".to_string()),
                    mcp_approve_args: vec!["--yes-mcp".to_string()],
                    acp_args: vec![],
                    extra_args: vec!["--verbose".to_string()],
                },
                100,
            )
            .unwrap();
        assert_eq!(created.id, "custom_agent-1");
        assert_eq!(created.print_prompt_flag.as_deref(), Some("-p"));
        assert_eq!(created.created_at, 100);
        assert_eq!(created.updated_at, 100);

        // Duplicate id returns Conflict.
        assert!(matches!(
            store.create_agent_type(
                &NewAgentType {
                    id: "custom_agent-1".to_string(),
                    label: "Dup".to_string(),
                    bin: "dup".to_string(),
                    ..NewAgentType::default()
                },
                150,
            ),
            Err(WorkError::Conflict(_))
        ));

        // Update with double_option clearing nullable fields.
        let updated = store
            .update_agent_type(
                "custom_agent-1",
                &AgentTypePatch {
                    label: Some("Updated Agent".to_string()),
                    model_flag: Some(None),
                    prompt_flag: Some(Some("--prompt".to_string())),
                    print_prompt_flag: Some(None),
                    extra_args: Some(vec![]),
                    ..AgentTypePatch::default()
                },
                200,
            )
            .unwrap();
        assert_eq!(updated.label, "Updated Agent");
        assert_eq!(updated.model_flag, None);
        assert_eq!(updated.prompt_flag.as_deref(), Some("--prompt"));
        assert_eq!(updated.print_prompt_flag, None);
        assert_eq!(updated.extra_args, Vec::<String>::new());
        assert_eq!(updated.updated_at, 200);

        // Validation errors.
        for bad_id in ["", "   ", "has space", "bad/id", "dot.id"] {
            assert!(matches!(
                store.create_agent_type(
                    &NewAgentType {
                        id: bad_id.to_string(),
                        label: "Bad".to_string(),
                        bin: "bad".to_string(),
                        ..NewAgentType::default()
                    },
                    300,
                ),
                Err(WorkError::Invalid(_))
            ));
        }
        assert!(matches!(
            store.create_agent_type(
                &NewAgentType {
                    id: "ok-id".to_string(),
                    label: "   ".to_string(),
                    bin: "ok".to_string(),
                    ..NewAgentType::default()
                },
                300,
            ),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            store.create_agent_type(
                &NewAgentType {
                    id: "ok-id".to_string(),
                    label: "Ok".to_string(),
                    bin: " ".to_string(),
                    ..NewAgentType::default()
                },
                300,
            ),
            Err(WorkError::Invalid(_))
        ));

        // Delete.
        store.delete_agent_type("custom_agent-1").unwrap();
        assert!(matches!(
            store.agent_type("custom_agent-1"),
            Err(WorkError::NotFound(_))
        ));
        let missing = store.delete_agent_type("custom_agent-1");
        assert!(matches!(missing, Err(WorkError::NotFound(_))));
    }

    #[test]
    fn agent_profile_multi_role_exclusivity_and_lookup() {
        let store = Store::in_memory().unwrap();

        let p1 = store
            .create_agent_profile(
                &NewAgentProfile {
                    label: "All-in-One".to_string(),
                    agent: "claude".to_string(),
                    is_default_review: true,
                    is_default_build: true,
                    default_roles: vec![
                        "BUILD".to_string(),
                        "triage".to_string(),
                        "triage".to_string(),
                    ],
                    ..NewAgentProfile::default()
                },
                100,
            )
            .unwrap();
        assert!(p1.is_default_review);
        assert!(p1.is_default_build);
        assert_eq!(
            p1.default_roles,
            vec![
                "build".to_string(),
                "triage".to_string(),
                "plan_review".to_string()
            ]
        );
        assert_eq!(
            store
                .default_agent_profile_for_role("build")
                .unwrap()
                .map(|p| p.id),
            Some(p1.id.clone())
        );

        // Creating p2 with `build` clears `build` on p1 without touching `plan_review` or `triage`.
        let p2 = store
            .create_agent_profile(
                &NewAgentProfile {
                    label: "Builder".to_string(),
                    agent: "codex".to_string(),
                    is_default_build: true,
                    ..NewAgentProfile::default()
                },
                200,
            )
            .unwrap();
        let p1_after = store.agent_profile(&p1.id).unwrap();
        assert!(p1_after.is_default_review);
        assert!(!p1_after.is_default_build);
        assert_eq!(
            p1_after.default_roles,
            vec!["triage".to_string(), "plan_review".to_string()]
        );
        assert!(p2.is_default_build);
        assert_eq!(
            store
                .default_agent_profile_for_role("build")
                .unwrap()
                .map(|p| p.id),
            Some(p2.id.clone())
        );

        // Invalid role rejected.
        assert!(matches!(
            store.create_agent_profile(
                &NewAgentProfile {
                    label: "Bad".to_string(),
                    agent: "claude".to_string(),
                    default_roles: vec!["bad role!".to_string()],
                    ..NewAgentProfile::default()
                },
                300,
            ),
            Err(WorkError::Invalid(_))
        ));

        // Update p1 to take back `build` and clear `plan_review`.
        let p1_updated = store
            .update_agent_profile(
                &p1.id,
                &AgentProfilePatch {
                    is_default_review: Some(false),
                    is_default_build: Some(true),
                    ..AgentProfilePatch::default()
                },
                400,
            )
            .unwrap();
        assert!(!p1_updated.is_default_review);
        assert!(p1_updated.is_default_build);
        assert!(!store.agent_profile(&p2.id).unwrap().is_default_build);
    }

    #[test]
    fn workers_upsert_scope_online_and_delete() {
        let store = Store::in_memory().unwrap();

        let created = store
            .upsert_worker_heartbeat(
                "alice",
                &WorkerHeartbeatInput {
                    name: "  macbook-pro  ".to_string(),
                    kind: None,
                    repos: vec![
                        "org/repo-a".to_string(),
                        "  ".to_string(),
                        "org/repo-a".to_string(),
                        "org/repo-b".to_string(),
                    ],
                    status: None,
                },
                1000,
            )
            .unwrap();
        assert!(created.id.starts_with("WRK-"));
        assert_eq!(created.owner, "alice");
        assert_eq!(created.name, "macbook-pro");
        assert_eq!(created.kind, "herdr");
        assert_eq!(created.status, "online");
        assert_eq!(
            created.repos,
            vec!["org/repo-a".to_string(), "org/repo-b".to_string()]
        );
        assert_eq!(created.created_at, 1000);
        assert_eq!(created.last_seen_at, 1000);
        assert!(created.online);

        // Idempotent upsert preserves id and created_at while updating fields.
        let updated = store
            .upsert_worker_heartbeat(
                "alice",
                &WorkerHeartbeatInput {
                    name: "macbook-pro".to_string(),
                    kind: Some("cli".to_string()),
                    repos: vec!["org/repo-c".to_string()],
                    status: Some("busy".to_string()),
                },
                1045,
            )
            .unwrap();
        assert_eq!(updated.id, created.id);
        assert_eq!(updated.created_at, 1000);
        assert_eq!(updated.last_seen_at, 1045);
        assert_eq!(updated.kind, "cli");
        assert_eq!(updated.status, "busy");
        assert_eq!(updated.repos, vec!["org/repo-c".to_string()]);

        // Same worker name under another owner gets a distinct row.
        let bob = store
            .upsert_worker_heartbeat(
                "bob",
                &WorkerHeartbeatInput {
                    name: "macbook-pro".to_string(),
                    ..WorkerHeartbeatInput::default()
                },
                1020,
            )
            .unwrap();
        assert_ne!(bob.id, created.id);
        assert_eq!(bob.owner, "bob");

        // Owner scoping and online threshold (60s).
        let alice_only = store.list_workers(Some("alice"), 1105).unwrap();
        assert_eq!(alice_only.len(), 1);
        assert_eq!(alice_only[0].id, created.id);
        assert!(alice_only[0].online); // 1105 - 1045 == 60

        let alice_stale = store.list_workers(Some("alice"), 1106).unwrap();
        assert!(!alice_stale[0].online); // 1106 - 1045 == 61

        let all = store.list_workers(None, 1100).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].owner, "alice"); // 1045 > 1020
        assert_eq!(all[1].owner, "bob");
        assert!(!all[1].online); // 1100 - 1020 == 80

        // Blank name rejected.
        assert!(matches!(
            store.upsert_worker_heartbeat(
                "alice",
                &WorkerHeartbeatInput {
                    name: "   ".to_string(),
                    ..WorkerHeartbeatInput::default()
                },
                1100,
            ),
            Err(WorkError::Invalid(_))
        ));

        // Delete ownership check.
        assert!(matches!(
            store.delete_worker(&created.id, "bob"),
            Err(WorkError::Conflict(_))
        ));
        assert!(matches!(
            store.delete_worker("WRK-missing", "alice"),
            Err(WorkError::NotFound(_))
        ));
        store.delete_worker(&created.id, "alice").unwrap();
        assert!(store.list_workers(Some("alice"), 1100).unwrap().is_empty());
    }
}
