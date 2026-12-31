//! The work server's own store: Projects, Milestones, Issues, Links, Attachments, Events, Comments, the agents
//! allowed to take work, and the tables for Schedules, Workflows, and Runs.
//!
//! Every rule that decides who holds an Issue or what state values are accepted is here, not in the HTTP layer, so it
//! can be tested without a socket. Times are whole seconds since the Unix epoch, passed in by the caller, so a test
//! can say when things happen.

use std::collections::HashSet;
use std::path::Path;

use rusqlite::Connection;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

use crate::db::{Db, DbError, DbRow};
use crate::state::{ApprovalStatus, IntegrationStatus, IssueState, LinkKind, ProjectStatus};

/// How long a sign-in may take between starting at the provider and coming back: ten minutes.
const LOGIN_SECS: i64 = 600;
/// How long a session lasts before the person must sign in again: a week.
const SESSION_SECS: i64 = 7 * 24 * 3600;

const ISSUE_COLUMNS: &str = "id, title, body, project, milestone, parent, state, priority, \
    position, labels, verification, claimed_by, lease_until, created_at, updated_at, archived_at";

const PROJECT_COLUMNS: &str = "id, name, summary, spec, status, approval_status, approved_by, \
    approved_at, approval_note, created_by, created_at, updated_at, archived_at, repo, default_branch, \
    spec_version, review_agent, build_agent, auto_advance";

const MILESTONE_COLUMNS: &str = "id, project, name, description, position, target_date, \
    branch, pr_url, integration_status, created_at, updated_at";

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
        ('agy', 'Antigravity (agy)', 'agy', '[]', '--model', '-i', '-p', '[]', '["--mode","accept-edits"]', '["--dangerously-skip-permissions"]', '[]', '--effort', '[]', '["acp"]', '[]', 0, 0),
        ('pi', 'Pi', 'pi', '[]', '--model', NULL, '-p', '["--no-approve"]', '[]', '[]', '[]', '--thinking', '[]', '[]', '[]', 0, 0),
        ('omp', 'Oh My Pi (omp)', 'omp', '[]', '--model', NULL, '-p', '["--approval-mode","always-ask"]', '["--approval-mode","write"]', '["--approval-mode","yolo"]', '[]', '--thinking', '[]', '["--mode=acp"]', '[]', 0, 0),
        ('cursor-agent', 'Cursor Agent', 'cursor-agent', '[]', '--model', NULL, '-p', '[]', '["--trust"]', '["--yolo"]', '["--sandbox","disabled"]', NULL, '["--approve-mcps"]', '[]', '[]', 0, 0)
    ON CONFLICT (id) DO NOTHING;
"#;

const BASELINE_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS issues (
        id TEXT PRIMARY KEY,
        title TEXT NOT NULL,
        body TEXT NOT NULL DEFAULT '',
        claimed_by TEXT,
        lease_until INTEGER,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS comments (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        issue TEXT NOT NULL REFERENCES issues (id),
        agent TEXT NOT NULL,
        body TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS agents (
        name TEXT PRIMARY KEY,
        token_hash TEXT NOT NULL UNIQUE,
        revoked INTEGER NOT NULL DEFAULT 0
    );
    -- A sign-in that has started and not yet come back: its state, nonce and PKCE verifier.
    CREATE TABLE IF NOT EXISTS oidc_logins (
        state TEXT PRIMARY KEY,
        nonce TEXT NOT NULL,
        verifier TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    -- A person who has signed in with the provider, for as long as the session cookie is good.
    CREATE TABLE IF NOT EXISTS sessions (
        id TEXT PRIMARY KEY,
        username TEXT NOT NULL,
        expires_at INTEGER NOT NULL
    );
";

const V2_TABLES: &str = "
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
        spec_version INTEGER NOT NULL DEFAULT 1,
        review_agent TEXT,
        build_agent TEXT,
        auto_advance INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS project_spec_revisions (
        project_id TEXT NOT NULL,
        version INTEGER NOT NULL,
        spec TEXT NOT NULL,
        actor TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (project_id, version)
    );
    CREATE TABLE IF NOT EXISTS spec_comments (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL,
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
        ('agy', 'Antigravity (agy)', 'agy', '[]', '--model', '-i', '-p', '[]', '[\"--mode\",\"accept-edits\"]', '[\"--dangerously-skip-permissions\"]', '[]', '--effort', '[]', '[\"acp\"]', '[]', 0, 0),
        ('pi', 'Pi', 'pi', '[]', '--model', NULL, '-p', '[\"--no-approve\"]', '[]', '[]', '[]', '--thinking', '[]', '[]', '[]', 0, 0),
        ('omp', 'Oh My Pi (omp)', 'omp', '[]', '--model', NULL, '-p', '[\"--approval-mode\",\"always-ask\"]', '[\"--approval-mode\",\"write\"]', '[\"--approval-mode\",\"yolo\"]', '[]', '--thinking', '[]', '[\"--mode=acp\"]', '[]', 0, 0),
        ('cursor-agent', 'Cursor Agent', 'cursor-agent', '[]', '--model', NULL, '-p', '[]', '[\"--trust\"]', '[\"--yolo\"]', '[\"--sandbox\",\"disabled\"]', NULL, '[\"--approve-mcps\"]', '[]', '[]', 0, 0)
    ON CONFLICT (id) DO NOTHING;
    CREATE TABLE IF NOT EXISTS milestones (
        id TEXT PRIMARY KEY,
        project TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        name TEXT NOT NULL,
        description TEXT NOT NULL DEFAULT '',
        position REAL NOT NULL DEFAULT 0,
        target_date TEXT,
        branch TEXT,
        pr_url TEXT,
        integration_status TEXT NOT NULL DEFAULT 'open',
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS links (
        issue TEXT NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
        other TEXT NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
        kind TEXT NOT NULL,
        PRIMARY KEY (issue, other, kind)
    );
    CREATE TABLE IF NOT EXISTS attachments (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        issue TEXT NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
        url TEXT NOT NULL,
        label TEXT NOT NULL DEFAULT '',
        added_by TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        UNIQUE(issue, url)
    );
    CREATE TABLE IF NOT EXISTS events (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project TEXT,
        issue TEXT,
        actor TEXT NOT NULL,
        kind TEXT NOT NULL,
        detail TEXT NOT NULL DEFAULT '{}',
        created_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS schedules (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        enabled INTEGER NOT NULL DEFAULT 1,
        kind TEXT NOT NULL,
        cron_expr TEXT,
        from_state TEXT,
        to_state TEXT,
        label_filter TEXT,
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
    CREATE TABLE IF NOT EXISTS workflows (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        description TEXT NOT NULL DEFAULT '',
        enabled INTEGER NOT NULL DEFAULT 1,
        project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
        trigger_state TEXT,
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
        enter_state TEXT,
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
        set_state TEXT,
        label TEXT NOT NULL DEFAULT '',
        max_traversals INTEGER
    );
    CREATE TABLE IF NOT EXISTS workflow_runs (
        id TEXT PRIMARY KEY,
        workflow_id TEXT NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
        workflow_version INTEGER NOT NULL DEFAULT 1,
        issue_id TEXT NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
        milestone_id TEXT REFERENCES milestones(id) ON DELETE SET NULL,
        parent_workflow_run_id TEXT REFERENCES workflow_runs(id) ON DELETE SET NULL,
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
        project_id TEXT,
        milestone_id TEXT REFERENCES milestones(id) ON DELETE SET NULL,
        issue_id TEXT,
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
        error TEXT,
        created_at INTEGER NOT NULL,
        started_at INTEGER,
        finished_at INTEGER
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
";

const V2_ISSUE_COLUMNS: &[(&str, &str)] = &[
    ("project", "TEXT REFERENCES projects(id) ON DELETE SET NULL"),
    (
        "milestone",
        "TEXT REFERENCES milestones(id) ON DELETE SET NULL",
    ),
    ("parent", "TEXT REFERENCES issues(id) ON DELETE SET NULL"),
    ("state", "TEXT NOT NULL DEFAULT 'todo'"),
    ("priority", "INTEGER NOT NULL DEFAULT 0"),
    ("position", "REAL NOT NULL DEFAULT 0"),
    ("labels", "TEXT NOT NULL DEFAULT '[]'"),
    ("verification", "TEXT NOT NULL DEFAULT ''"),
    ("archived_at", "INTEGER"),
];

const V2_INDEXES: &str = "
    CREATE INDEX IF NOT EXISTS idx_milestones_project ON milestones(project);
    CREATE INDEX IF NOT EXISTS idx_issues_project ON issues(project);
    CREATE INDEX IF NOT EXISTS idx_issues_milestone ON issues(milestone);
    CREATE INDEX IF NOT EXISTS idx_issues_state ON issues(state);
    CREATE INDEX IF NOT EXISTS idx_links_other ON links(other);
    CREATE INDEX IF NOT EXISTS idx_attachments_issue ON attachments(issue);
    CREATE INDEX IF NOT EXISTS idx_events_project ON events(project, id);
    CREATE INDEX IF NOT EXISTS idx_events_issue ON events(issue, id);
    CREATE INDEX IF NOT EXISTS idx_runs_status ON runs(status, created_at);
    CREATE INDEX IF NOT EXISTS idx_workflow_runs_workflow ON workflow_runs(workflow_id);
    CREATE INDEX IF NOT EXISTS idx_workflow_runs_issue ON workflow_runs(issue_id);
";

#[derive(Debug, thiserror::Error)]
pub enum WorkError {
    #[error("there is no Issue called {0}")]
    NotFound(String),
    /// Another agent holds the Issue, and its lease hasn't run out.
    #[error("{id} is claimed by {by} until {until}")]
    Held { id: String, by: String, until: i64 },
    /// The agent doesn't hold the Issue, so it can't renew or release it.
    #[error("{id} is not claimed by {agent}")]
    NotHolder { id: String, agent: String },
    /// The agent held the Issue, but its lease ran out before it renewed, so the Issue is free again.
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
    pub spec_version: i64,
    pub review_agent: Option<String>,
    pub build_agent: Option<String>,
    pub auto_advance: bool,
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
    #[serde(default)]
    pub base_spec_version: Option<i64>,
    #[serde(default, deserialize_with = "double_option")]
    pub review_agent: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub build_agent: Option<Option<String>>,
    #[serde(default)]
    pub auto_advance: Option<bool>,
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
pub struct Milestone {
    pub id: String,
    pub project: String,
    pub name: String,
    pub description: String,
    pub position: f64,
    pub target_date: Option<String>,
    pub branch: Option<String>,
    pub pr_url: Option<String>,
    pub integration_status: IntegrationStatus,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MilestonePatch {
    pub name: Option<String>,
    pub description: Option<String>,
    pub position: Option<f64>,
    #[serde(default, deserialize_with = "double_option")]
    pub target_date: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub branch: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub pr_url: Option<Option<String>>,
    pub integration_status: Option<IntegrationStatus>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Issue {
    pub id: String,
    pub title: String,
    pub body: String,
    pub project: Option<String>,
    pub milestone: Option<String>,
    pub parent: Option<String>,
    pub state: IssueState,
    pub priority: i64,
    pub position: f64,
    pub labels: Vec<String>,
    pub verification: String,
    /// Who holds the Issue, if anyone; a claim past its lease is still listed here until someone else takes it.
    pub claimed_by: Option<String>,
    pub lease_until: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    pub archived_at: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct IssueDraft<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub project: Option<&'a str>,
    pub milestone: Option<&'a str>,
    pub parent: Option<&'a str>,
    pub state: Option<IssueState>,
    pub priority: i64,
    pub position: f64,
    pub labels: &'a [String],
    pub verification: &'a str,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct IssuePatch {
    pub title: Option<String>,
    pub body: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    pub project: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub milestone: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub parent: Option<Option<String>>,
    pub state: Option<IssueState>,
    pub priority: Option<i64>,
    pub position: Option<f64>,
    pub labels: Option<Vec<String>>,
    pub verification: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Link {
    pub issue: String,
    pub other: String,
    pub kind: LinkKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Attachment {
    pub id: i64,
    pub issue: String,
    pub url: String,
    pub label: String,
    pub added_by: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Event {
    pub id: i64,
    pub project: Option<String>,
    pub issue: Option<String>,
    pub actor: String,
    pub kind: String,
    pub detail: serde_json::Value,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Comment {
    pub id: i64,
    pub issue: String,
    pub agent: String,
    pub body: String,
    pub created_at: i64,
}

pub struct Store {
    db: Db,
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
        Ok(Store { db })
    }

    /// A store in memory, for tests.
    #[cfg(test)]
    pub fn in_memory() -> Result<Store, WorkError> {
        Store::with_sqlite(Connection::open_in_memory()?)
    }

    fn with_sqlite(mut connection: Connection) -> Result<Store, WorkError> {
        // Comments and child records belong to parents, so the database enforces every foreign key.
        connection.execute_batch("PRAGMA foreign_keys = ON;")?;
        connection.execute_batch(BASELINE_SCHEMA)?;
        let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version < 2 {
            migrate_v2(&mut connection)?;
        }
        if version < 3 {
            migrate_v3(&mut connection)?;
        }
        if version < 4 {
            migrate_v4(&mut connection)?;
        }
        if version < 5 {
            migrate_v5(&mut connection)?;
        }
        if version < 6 {
            migrate_v6(&mut connection)?;
        }
        if version < 7 {
            migrate_v7(&mut connection)?;
        }
        if version < 8 {
            migrate_v8(&mut connection)?;
        }
        if version < 9 {
            migrate_v9(&mut connection)?;
        }
        if version < 10 {
            migrate_v10(&mut connection)?;
        }
        if version < 11 {
            migrate_v11(&mut connection)?;
        }
        if version < 12 {
            migrate_v12(&mut connection)?;
        }
        if version < 13 {
            migrate_v13(&mut connection)?;
        }
        if version < 14 {
            migrate_v14(&mut connection)?;
        }
        if version < 15 {
            migrate_v15(&mut connection)?;
        }
        if version < 16 {
            migrate_v16(&mut connection)?;
        }
        if version < 17 {
            migrate_v17(&mut connection)?;
        }
        if version < 18 {
            migrate_v18(&mut connection)?;
        }
        if version < 19 {
            migrate_v19(&mut connection)?;
        }
        if version < 20 {
            migrate_v20(&mut connection)?;
        }
        if version < 21 {
            migrate_v21(&mut connection)?;
        }
        Ok(Store {
            db: Db::Sqlite(connection),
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
            let auto_advance = patch.auto_advance.unwrap_or(current.auto_advance);

            db.execute(
                "UPDATE projects
                 SET name = ?2, summary = ?3, spec = ?4, status = ?5, repo = ?6, default_branch = ?7,
                     spec_version = ?8, review_agent = ?9, build_agent = ?10, auto_advance = ?11, updated_at = ?12
                 WHERE id = ?1",
                &[
                    id.into(),
                    name.into(),
                    summary.into(),
                    spec.into(),
                    status.into(),
                    repo.as_deref().into(),
                    default_branch.as_str().into(),
                    next_spec_version.into(),
                    review_agent.as_deref().into(),
                    build_agent.as_deref().into(),
                    i64::from(auto_advance).into(),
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

    #[cfg(test)]
    pub fn set_project_approval(
        &self,
        id: &str,
        approval_status: ApprovalStatus,
        actor: &str,
        note: Option<&str>,
        now: i64,
    ) -> Result<Project, WorkError> {
        self.project(id)?;
        let (approved_by, approved_at) = if approval_status == ApprovalStatus::Draft {
            (None, None)
        } else {
            (Some(actor), Some(now))
        };
        self.db.execute(
            "UPDATE projects
             SET approval_status = ?2, approved_by = ?3, approved_at = ?4, approval_note = ?5, updated_at = ?6
             WHERE id = ?1",
            &[
                id.into(),
                approval_status.into(),
                approved_by.into(),
                approved_at.into(),
                note.into(),
                now.into(),
            ],
        )?;
        self.project(id)
    }

    // -------------------------------------------------------------------------
    // Milestones
    // -------------------------------------------------------------------------

    pub fn add_milestone(
        &self,
        project: &str,
        name: &str,
        description: &str,
        position: f64,
        target_date: Option<&str>,
        now: i64,
    ) -> Result<Milestone, WorkError> {
        self.project(project)?;
        if name.trim().is_empty() {
            return Err(WorkError::Invalid(
                "milestone name must not be empty".to_string(),
            ));
        }
        let id = new_id("MLS");
        self.db.execute(
            "INSERT INTO milestones (id, project, name, description, position, target_date, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            &[
                id.as_str().into(),
                project.into(),
                name.into(),
                description.into(),
                position.into(),
                target_date.into(),
                now.into(),
            ],
        )?;
        self.milestone(&id)
    }

    pub fn milestones(&self, project: &str) -> Result<Vec<Milestone>, WorkError> {
        self.project(project)?;
        let sql = format!(
            "SELECT {MILESTONE_COLUMNS} FROM milestones WHERE project = ?1 ORDER BY position, created_at, id"
        );
        Ok(self
            .db
            .query_all(&sql, &[project.into()], milestone_from_row)?)
    }

    pub fn milestone(&self, id: &str) -> Result<Milestone, WorkError> {
        let sql = format!("SELECT {MILESTONE_COLUMNS} FROM milestones WHERE id = ?1");
        self.db
            .query_opt(&sql, &[id.into()], milestone_from_row)?
            .ok_or_else(|| WorkError::NotFound(id.to_string()))
    }

    pub fn update_milestone(
        &self,
        id: &str,
        patch: &MilestonePatch,
        now: i64,
    ) -> Result<Milestone, WorkError> {
        let current = self.milestone(id)?;
        let name = patch.name.as_deref().unwrap_or(&current.name);
        if name.trim().is_empty() {
            return Err(WorkError::Invalid(
                "milestone name must not be empty".to_string(),
            ));
        }
        let description = patch.description.as_deref().unwrap_or(&current.description);
        let position = patch.position.unwrap_or(current.position);
        let target_date = match &patch.target_date {
            Some(value) => value.as_deref(),
            None => current.target_date.as_deref(),
        };
        let branch = match &patch.branch {
            Some(value) => value.as_deref(),
            None => current.branch.as_deref(),
        };
        let pr_url = match &patch.pr_url {
            Some(value) => value.as_deref(),
            None => current.pr_url.as_deref(),
        };
        let integration_status = patch.integration_status.unwrap_or(current.integration_status);
        self.db.execute(
            "UPDATE milestones SET
                 name = ?2, description = ?3, position = ?4, target_date = ?5,
                 branch = ?6, pr_url = ?7, integration_status = ?8, updated_at = ?9
             WHERE id = ?1",
            &[
                id.into(),
                name.into(),
                description.into(),
                position.into(),
                target_date.into(),
                branch.into(),
                pr_url.into(),
                integration_status.into(),
                now.into(),
            ],
        )?;
        self.milestone(id)
    }

    // -------------------------------------------------------------------------
    // Issues
    // -------------------------------------------------------------------------

    #[cfg(test)]
    pub fn create_issue(&self, title: &str, body: &str, now: i64) -> Result<Issue, WorkError> {
        self.create_issue_in(
            &IssueDraft {
                title,
                body,
                ..IssueDraft::default()
            },
            now,
        )
    }

    pub fn create_issue_in(&self, draft: &IssueDraft<'_>, now: i64) -> Result<Issue, WorkError> {
        let state = draft.state.unwrap_or(IssueState::Todo);
        self.validate_issue_refs(None, draft.project, draft.milestone, draft.parent)?;
        let id = new_id("WORK");
        let labels = serde_json::to_string(draft.labels)
            .map_err(|error| WorkError::Invalid(format!("labels could not be encoded: {error}")))?;
        self.db.execute(
            "INSERT INTO issues (
                 id, title, body, project, milestone, parent, state, priority, position, labels, verification,
                 created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
            &[
                id.as_str().into(),
                draft.title.into(),
                draft.body.into(),
                draft.project.into(),
                draft.milestone.into(),
                draft.parent.into(),
                state.into(),
                draft.priority.into(),
                draft.position.into(),
                labels.into(),
                draft.verification.into(),
                now.into(),
            ],
        )?;
        self.issue(&id)
    }

    /// Updates an Issue with `patch`. Returns `(updated_issue, previous_state)` where `previous_state` is `Some`
    /// only when `state` actually changed.
    pub fn update_issue(
        &self,
        id: &str,
        patch: &IssuePatch,
        now: i64,
    ) -> Result<(Issue, Option<IssueState>), WorkError> {
        let current = self.issue(id)?;
        let title = patch.title.as_deref().unwrap_or(&current.title);
        let body = patch.body.as_deref().unwrap_or(&current.body);
        let project = match &patch.project {
            Some(value) => value.as_deref(),
            None => current.project.as_deref(),
        };
        let milestone = match &patch.milestone {
            Some(value) => value.as_deref(),
            None => current.milestone.as_deref(),
        };
        let parent = match &patch.parent {
            Some(value) => value.as_deref(),
            None => current.parent.as_deref(),
        };
        let state = patch.state.unwrap_or(current.state);
        self.validate_issue_refs(Some(id), project, milestone, parent)?;
        let priority = patch.priority.unwrap_or(current.priority);
        let position = patch.position.unwrap_or(current.position);
        let labels = match &patch.labels {
            Some(items) => serde_json::to_string(items).map_err(|error| {
                WorkError::Invalid(format!("labels could not be encoded: {error}"))
            })?,
            None => serde_json::to_string(&current.labels).map_err(|error| {
                WorkError::Invalid(format!("labels could not be encoded: {error}"))
            })?,
        };
        let verification = patch
            .verification
            .as_deref()
            .unwrap_or(&current.verification);

        let previous_state = (state != current.state).then_some(current.state);

        self.db.execute(
            "UPDATE issues SET
                 title = ?2, body = ?3, project = ?4, milestone = ?5, parent = ?6,
                 state = ?7, priority = ?8, position = ?9, labels = ?10, verification = ?11,
                 updated_at = ?12
             WHERE id = ?1",
            &[
                id.into(),
                title.into(),
                body.into(),
                project.into(),
                milestone.into(),
                parent.into(),
                state.into(),
                priority.into(),
                position.into(),
                labels.into(),
                verification.into(),
                now.into(),
            ],
        )?;
        let updated = self.issue(id)?;
        if previous_state.is_some()
            && state == IssueState::Done
            && let Some(project_id) = project
            && let Ok(proj) = self.project(project_id)
            && !matches!(
                proj.status,
                crate::state::ProjectStatus::Completed | crate::state::ProjectStatus::Canceled
            )
            && let Ok(proj_issues) = self.project_issues_filtered(project_id, false)
        {
            let has_non_canceled = proj_issues
                .iter()
                .any(|i| i.state != IssueState::Canceled);
            let has_open = proj_issues.iter().any(|i| i.state.is_open());
            if has_non_canceled && !has_open {
                let _ = self.update_project(
                    project_id,
                    &ProjectPatch {
                        status: Some(crate::state::ProjectStatus::Completed),
                        ..ProjectPatch::default()
                    },
                    now,
                );
            }
        }
        Ok((updated, previous_state))
    }

    pub fn issues(&self) -> Result<Vec<Issue>, WorkError> {
        self.issues_filtered(false)
    }

    pub fn issues_filtered(&self, include_archived: bool) -> Result<Vec<Issue>, WorkError> {
        let sql = if include_archived {
            format!("SELECT {ISSUE_COLUMNS} FROM issues ORDER BY created_at, id")
        } else {
            format!(
                "SELECT {ISSUE_COLUMNS} FROM issues WHERE archived_at IS NULL ORDER BY created_at, id"
            )
        };
        Ok(self.db.query_all(&sql, &[], issue_from_row)?)
    }

    pub fn project_issues(&self, project: &str) -> Result<Vec<Issue>, WorkError> {
        self.project_issues_filtered(project, false)
    }

    pub fn project_issues_filtered(
        &self,
        project_id: &str,
        include_archived: bool,
    ) -> Result<Vec<Issue>, WorkError> {
        self.project(project_id)?;
        let sql = if include_archived {
            format!(
                "SELECT {ISSUE_COLUMNS} FROM issues WHERE project = ?1 ORDER BY position, created_at, id"
            )
        } else {
            format!(
                "SELECT {ISSUE_COLUMNS} FROM issues WHERE project = ?1 AND archived_at IS NULL ORDER BY position, created_at, id"
            )
        };
        Ok(self
            .db
            .query_all(&sql, &[project_id.into()], issue_from_row)?)
    }

    pub fn set_issue_archived(
        &self,
        id: &str,
        archived: bool,
        actor: &str,
        now: i64,
    ) -> Result<Issue, WorkError> {
        let current = self.issue(id)?;
        let archived_at: Option<i64> = archived.then_some(now);
        self.db.execute(
            "UPDATE issues SET archived_at = ?2, updated_at = ?3 WHERE id = ?1",
            &[id.into(), archived_at.into(), now.into()],
        )?;
        let kind = if archived {
            "issue_archived"
        } else {
            "issue_unarchived"
        };
        self.record_event(
            current.project.as_deref(),
            Some(id),
            actor,
            kind,
            &serde_json::json!({ "archived": archived }),
            now,
        )?;
        self.issue(id)
    }

    /// Archives all non-archived Issues in `done` or `canceled` state, optionally scoped to one project.
    pub fn archive_done_issues(
        &self,
        project_id: Option<&str>,
        actor: &str,
        now: i64,
    ) -> Result<Vec<Issue>, WorkError> {
        if let Some(pid) = project_id {
            self.project(pid)?;
        }
        self.db.with_transaction(|tx| {
            let mut candidates = match project_id {
                Some(pid) => {
                    let sql = format!(
                        "SELECT {ISSUE_COLUMNS} FROM issues
                         WHERE project = ?1 AND archived_at IS NULL AND state IN ('done', 'canceled')
                         ORDER BY created_at, id"
                    );
                    tx.query_all(&sql, &[pid.into()], issue_from_row)?
                }
                None => {
                    let sql = format!(
                        "SELECT {ISSUE_COLUMNS} FROM issues
                         WHERE archived_at IS NULL AND state IN ('done', 'canceled')
                         ORDER BY created_at, id"
                    );
                    tx.query_all(&sql, &[], issue_from_row)?
                }
            };
            for issue in &mut candidates {
                tx.execute(
                    "UPDATE issues SET archived_at = ?2, updated_at = ?2 WHERE id = ?1",
                    &[issue.id.as_str().into(), now.into()],
                )?;
                let detail = serde_json::to_string(&serde_json::json!({
                    "archived": true,
                    "bulk": true,
                }))
                .map_err(|error| {
                    WorkError::Invalid(format!("event detail could not be encoded: {error}"))
                })?;
                tx.execute(
                    "INSERT INTO events (project, issue, actor, kind, detail, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    &[
                        issue.project.as_deref().into(),
                        issue.id.as_str().into(),
                        actor.into(),
                        "issue_archived".into(),
                        detail.into(),
                        now.into(),
                    ],
                )?;
                issue.archived_at = Some(now);
                issue.updated_at = now;
            }
            Ok(candidates)
        })
    }

    pub fn issue(&self, id: &str) -> Result<Issue, WorkError> {
        let sql = format!("SELECT {ISSUE_COLUMNS} FROM issues WHERE id = ?1");
        self.db
            .query_opt(&sql, &[id.into()], issue_from_row)?
            .ok_or_else(|| WorkError::NotFound(id.to_string()))
    }

    /// Takes the Issue for `lease_secs` seconds. An agent that already holds it renews it; another agent's claim
    /// holds until its lease runs out.
    pub fn claim(
        &self,
        id: &str,
        agent: &str,
        now: i64,
        lease_secs: i64,
    ) -> Result<Issue, WorkError> {
        let issue = self.issue(id)?;
        if let (Some(by), Some(until)) = (&issue.claimed_by, issue.lease_until)
            && by != agent
            && until > now
        {
            return Err(WorkError::Held {
                id: id.to_string(),
                by: by.clone(),
                until,
            });
        }
        self.db.execute(
            "UPDATE issues SET claimed_by = ?2, lease_until = ?3, updated_at = ?4 WHERE id = ?1",
            &[
                id.into(),
                agent.into(),
                (now + lease_secs).into(),
                now.into(),
            ],
        )?;
        self.issue(id)
    }

    /// Extends a claim the agent still holds. A claim whose lease has run out can't be renewed; it must be taken again.
    pub fn renew(
        &self,
        id: &str,
        agent: &str,
        now: i64,
        lease_secs: i64,
    ) -> Result<Issue, WorkError> {
        let issue = self.holder_of(id, agent)?;
        if issue.lease_until.is_none_or(|until| until <= now) {
            return Err(WorkError::Lapsed {
                id: id.to_string(),
                agent: agent.to_string(),
            });
        }
        self.db.execute(
            "UPDATE issues SET lease_until = ?2, updated_at = ?3 WHERE id = ?1",
            &[id.into(), (now + lease_secs).into(), now.into()],
        )?;
        self.issue(id)
    }

    /// Gives the Issue back, so another agent can take it at once.
    pub fn release(&self, id: &str, agent: &str, now: i64) -> Result<Issue, WorkError> {
        self.holder_of(id, agent)?;
        self.db.execute(
            "UPDATE issues SET claimed_by = NULL, lease_until = NULL, updated_at = ?2 WHERE id = ?1",
            &[id.into(), now.into()],
        )?;
        self.issue(id)
    }

    // -------------------------------------------------------------------------
    // Links
    // -------------------------------------------------------------------------

    pub fn add_link(&self, issue: &str, other: &str, kind: LinkKind) -> Result<Link, WorkError> {
        if issue == other {
            return Err(WorkError::Invalid(
                "an issue cannot be linked to itself".to_string(),
            ));
        }
        self.issue(issue)?;
        self.issue(other)?;
        match self.db.execute(
            "INSERT INTO links (issue, other, kind) VALUES (?1, ?2, ?3)",
            &[issue.into(), other.into(), kind.into()],
        ) {
            Ok(_) => Ok(Link {
                issue: issue.to_string(),
                other: other.to_string(),
                kind,
            }),
            Err(error) if error.is_unique_violation() => Err(WorkError::Conflict(format!(
                "link {issue} {kind} {other} already exists"
            ))),
            Err(error) => Err(WorkError::Database(error)),
        }
    }

    pub fn remove_link(&self, issue: &str, other: &str, kind: LinkKind) -> Result<(), WorkError> {
        let changed = self.db.execute(
            "DELETE FROM links WHERE issue = ?1 AND other = ?2 AND kind = ?3",
            &[issue.into(), other.into(), kind.into()],
        )?;
        if changed == 0 {
            return Err(WorkError::NotFound(format!("{issue} {kind} {other}")));
        }
        Ok(())
    }

    pub fn links_for_issue(&self, issue: &str) -> Result<Vec<Link>, WorkError> {
        self.issue(issue)?;
        Ok(self.db.query_all(
            "SELECT issue, other, kind FROM links
             WHERE issue = ?1 OR other = ?1
             ORDER BY issue, other, kind",
            &[issue.into()],
            link_from_row,
        )?)
    }

    pub fn links_for_project(&self, project: &str) -> Result<Vec<Link>, WorkError> {
        self.project(project)?;
        Ok(self.db.query_all(
            "SELECT issue, other, kind FROM links
             WHERE issue IN (SELECT id FROM issues WHERE project = ?1)
                OR other IN (SELECT id FROM issues WHERE project = ?1)
             ORDER BY issue, other, kind",
            &[project.into()],
            link_from_row,
        )?)
    }

    // -------------------------------------------------------------------------
    // Attachments
    // -------------------------------------------------------------------------

    pub fn attach_url(
        &self,
        issue: &str,
        url: &str,
        label: &str,
        added_by: &str,
        now: i64,
    ) -> Result<Attachment, WorkError> {
        self.issue(issue)?;
        if url.trim().is_empty() {
            return Err(WorkError::Invalid(
                "attachment url must not be empty".to_string(),
            ));
        }
        match self.db.query_row(
            "INSERT INTO attachments (issue, url, label, added_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             RETURNING id",
            &[
                issue.into(),
                url.into(),
                label.into(),
                added_by.into(),
                now.into(),
            ],
            |row| row.get_i64(0),
        ) {
            Ok(id) => Ok(Attachment {
                id,
                issue: issue.to_string(),
                url: url.to_string(),
                label: label.to_string(),
                added_by: added_by.to_string(),
                created_at: now,
            }),
            Err(error) if error.is_unique_violation() => Err(WorkError::Conflict(format!(
                "{url} is already attached to {issue}"
            ))),
            Err(error) => Err(WorkError::Database(error)),
        }
    }

    pub fn detach_url(&self, issue: &str, attachment_id: i64) -> Result<(), WorkError> {
        self.issue(issue)?;
        let changed = self.db.execute(
            "DELETE FROM attachments WHERE issue = ?1 AND id = ?2",
            &[issue.into(), attachment_id.into()],
        )?;
        if changed == 0 {
            return Err(WorkError::NotFound(format!(
                "attachment {attachment_id} on {issue}"
            )));
        }
        Ok(())
    }

    pub fn attachments(&self, issue: &str) -> Result<Vec<Attachment>, WorkError> {
        self.issue(issue)?;
        Ok(self.db.query_all(
            "SELECT id, issue, url, label, added_by, created_at
             FROM attachments WHERE issue = ?1 ORDER BY id",
            &[issue.into()],
            |row| {
                Ok(Attachment {
                    id: row.get_i64(0)?,
                    issue: row.get_string(1)?,
                    url: row.get_string(2)?,
                    label: row.get_string(3)?,
                    added_by: row.get_string(4)?,
                    created_at: row.get_i64(5)?,
                })
            },
        )?)
    }

    /// Looks up the first Issue that has `url` attached, for deduplicating inbound webhook deliveries.
    pub fn find_issue_by_attachment_url(&self, url: &str) -> Result<Option<Issue>, WorkError> {
        let sql = format!(
            "SELECT {ISSUE_COLUMNS} FROM issues
             WHERE id = (SELECT issue FROM attachments WHERE url = ?1 ORDER BY id ASC LIMIT 1)"
        );
        Ok(self.db.query_opt(&sql, &[url.into()], issue_from_row)?)
    }

    // -------------------------------------------------------------------------
    // Events
    // -------------------------------------------------------------------------

    pub fn record_event(
        &self,
        project: Option<&str>,
        issue: Option<&str>,
        actor: &str,
        kind: &str,
        detail: &serde_json::Value,
        now: i64,
    ) -> Result<Event, WorkError> {
        let encoded = serde_json::to_string(detail).map_err(|error| {
            WorkError::Invalid(format!("event detail could not be encoded: {error}"))
        })?;
        let id = self.db.query_row(
            "INSERT INTO events (project, issue, actor, kind, detail, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             RETURNING id",
            &[
                project.into(),
                issue.into(),
                actor.into(),
                kind.into(),
                encoded.into(),
                now.into(),
            ],
            |row| row.get_i64(0),
        )?;
        Ok(Event {
            id,
            project: project.map(str::to_string),
            issue: issue.map(str::to_string),
            actor: actor.to_string(),
            kind: kind.to_string(),
            detail: detail.clone(),
            created_at: now,
        })
    }

    pub fn events_for_project(&self, project: &str) -> Result<Vec<Event>, WorkError> {
        self.project(project)?;
        Ok(self.db.query_all(
            "SELECT id, project, issue, actor, kind, detail, created_at
             FROM events WHERE project = ?1 ORDER BY id",
            &[project.into()],
            event_from_row,
        )?)
    }

    pub fn events_for_issue(&self, issue: &str) -> Result<Vec<Event>, WorkError> {
        self.issue(issue)?;
        Ok(self.db.query_all(
            "SELECT id, project, issue, actor, kind, detail, created_at
             FROM events WHERE issue = ?1 ORDER BY id",
            &[issue.into()],
            event_from_row,
        )?)
    }

    // -------------------------------------------------------------------------
    // Comments & Agents
    // -------------------------------------------------------------------------

    pub fn comment(
        &self,
        id: &str,
        agent: &str,
        body: &str,
        now: i64,
    ) -> Result<Comment, WorkError> {
        self.issue(id)?;
        let comment_id = self.db.query_row(
            "INSERT INTO comments (issue, agent, body, created_at)
             VALUES (?1, ?2, ?3, ?4)
             RETURNING id",
            &[id.into(), agent.into(), body.into(), now.into()],
            |row| row.get_i64(0),
        )?;
        Ok(Comment {
            id: comment_id,
            issue: id.to_string(),
            agent: agent.to_string(),
            body: body.to_string(),
            created_at: now,
        })
    }

    pub fn comments(&self, id: &str) -> Result<Vec<Comment>, WorkError> {
        self.issue(id)?;
        Ok(self.db.query_all(
            "SELECT id, issue, agent, body, created_at FROM comments WHERE issue = ?1 ORDER BY id",
            &[id.into()],
            |row| {
                Ok(Comment {
                    id: row.get_i64(0)?,
                    issue: row.get_string(1)?,
                    agent: row.get_string(2)?,
                    body: row.get_string(3)?,
                    created_at: row.get_i64(4)?,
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

    fn holder_of(&self, id: &str, agent: &str) -> Result<Issue, WorkError> {
        let issue = self.issue(id)?;
        if issue.claimed_by.as_deref() != Some(agent) {
            return Err(WorkError::NotHolder {
                id: id.to_string(),
                agent: agent.to_string(),
            });
        }
        Ok(issue)
    }

    fn validate_issue_refs(
        &self,
        self_id: Option<&str>,
        project: Option<&str>,
        milestone: Option<&str>,
        parent: Option<&str>,
    ) -> Result<(), WorkError> {
        if let Some(project_id) = project {
            self.project(project_id)?;
        }
        if let Some(milestone_id) = milestone {
            let found = self.milestone(milestone_id)?;
            if let Some(project_id) = project
                && found.project != project_id
            {
                return Err(WorkError::Invalid(format!(
                    "milestone {milestone_id} belongs to project {}, not {project_id}",
                    found.project
                )));
            }
        }
        if let Some(parent_id) = parent {
            if self_id == Some(parent_id) {
                return Err(WorkError::Invalid(
                    "an issue cannot be its own parent".to_string(),
                ));
            }
            self.issue(parent_id)?;
        }
        Ok(())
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

fn migrate_v2(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    tx.execute_batch(V2_TABLES)?;

    // Inspect existing columns so a partially migrated database won't fail on duplicate column adds.
    let existing: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(issues)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };

    for (name, definition) in V2_ISSUE_COLUMNS {
        if !existing.contains(*name) {
            let sql = format!("ALTER TABLE issues ADD COLUMN {name} {definition}");
            tx.execute_batch(&sql)?;
        }
    }

    tx.execute_batch(V2_INDEXES)?;
    tx.pragma_update(None, "user_version", 2)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v3(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let existing: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(runs)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !existing.contains("step_order") {
        tx.execute_batch("ALTER TABLE runs ADD COLUMN step_order INTEGER NOT NULL DEFAULT 0;")?;
    }
    tx.pragma_update(None, "user_version", 3)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v4(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let edge_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(workflow_edges)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !edge_cols.contains("max_traversals") {
        tx.execute_batch("ALTER TABLE workflow_edges ADD COLUMN max_traversals INTEGER;")?;
    }
    let run_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(runs)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !run_cols.contains("via_edge_id") {
        tx.execute_batch("ALTER TABLE runs ADD COLUMN via_edge_id TEXT;")?;
    }
    tx.pragma_update(None, "user_version", 4)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v5(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let schedule_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(schedules)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !schedule_cols.contains("workflow_id") {
        tx.execute_batch(
            "ALTER TABLE schedules ADD COLUMN workflow_id TEXT REFERENCES workflows(id) ON DELETE SET NULL;",
        )?;
    }
    if !schedule_cols.contains("event_kind") {
        tx.execute_batch("ALTER TABLE schedules ADD COLUMN event_kind TEXT;")?;
    }
    if !schedule_cols.contains("mention_filter") {
        tx.execute_batch("ALTER TABLE schedules ADD COLUMN mention_filter TEXT;")?;
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS webhooks (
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
        );",
    )?;
    tx.pragma_update(None, "user_version", 5)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v6(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let step_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(workflow_steps)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !step_cols.contains("step_kind") {
        tx.execute_batch(
            "ALTER TABLE workflow_steps ADD COLUMN step_kind TEXT NOT NULL DEFAULT 'agent';",
        )?;
    }
    tx.pragma_update(None, "user_version", 6)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v7(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let project_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(projects)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !project_cols.contains("archived_at") {
        tx.execute_batch("ALTER TABLE projects ADD COLUMN archived_at INTEGER;")?;
    }
    let issue_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(issues)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !issue_cols.contains("archived_at") {
        tx.execute_batch("ALTER TABLE issues ADD COLUMN archived_at INTEGER;")?;
    }
    tx.pragma_update(None, "user_version", 7)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v8(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let step_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(workflow_steps)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !step_cols.contains("check_kind") {
        tx.execute_batch("ALTER TABLE workflow_steps ADD COLUMN check_kind TEXT;")?;
    }
    tx.pragma_update(None, "user_version", 8)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v9(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let project_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(projects)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !project_cols.contains("repo") {
        tx.execute_batch("ALTER TABLE projects ADD COLUMN repo TEXT;")?;
    }
    if !project_cols.contains("default_branch") {
        tx.execute_batch(
            "ALTER TABLE projects ADD COLUMN default_branch TEXT NOT NULL DEFAULT 'main';",
        )?;
    }
    tx.pragma_update(None, "user_version", 9)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v10(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let step_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(workflow_steps)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !step_cols.contains("sub_workflow_id") {
        tx.execute_batch(
            "ALTER TABLE workflow_steps ADD COLUMN sub_workflow_id TEXT REFERENCES workflows(id) ON DELETE SET NULL;",
        )?;
    }
    let wf_run_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(workflow_runs)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !wf_run_cols.contains("parent_workflow_run_id") {
        tx.execute_batch(
            "ALTER TABLE workflow_runs ADD COLUMN parent_workflow_run_id TEXT REFERENCES workflow_runs(id) ON DELETE SET NULL;",
        )?;
    }
    tx.pragma_update(None, "user_version", 10)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v11(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let project_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(projects)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !project_cols.contains("spec_version") {
        tx.execute_batch(
            "ALTER TABLE projects ADD COLUMN spec_version INTEGER NOT NULL DEFAULT 1;",
        )?;
    }
    if !project_cols.contains("review_agent") {
        tx.execute_batch("ALTER TABLE projects ADD COLUMN review_agent TEXT;")?;
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS project_spec_revisions (
            project_id TEXT NOT NULL,
            version INTEGER NOT NULL,
            spec TEXT NOT NULL,
            actor TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (project_id, version)
        );
        CREATE TABLE IF NOT EXISTS spec_comments (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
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
        INSERT OR IGNORE INTO project_spec_revisions (project_id, version, spec, actor, created_at)
        SELECT id, 1, spec, created_by, created_at FROM projects;",
    )?;
    tx.pragma_update(None, "user_version", 11)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v12(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS agent_profiles (
            id TEXT PRIMARY KEY,
            label TEXT NOT NULL,
            plugin_id TEXT,
            agent TEXT NOT NULL,
            model TEXT,
            permission_mode TEXT NOT NULL DEFAULT 'ask',
            sandbox TEXT NOT NULL DEFAULT 'default',
            effort TEXT,
            is_default_review INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );",
    )?;
    tx.pragma_update(None, "user_version", 12)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v13(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    tx.execute_batch(AGENT_TYPES_TABLE_AND_SEED_SQL)?;
    tx.pragma_update(None, "user_version", 13)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v14(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let project_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(projects)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !project_cols.contains("build_agent") {
        tx.execute_batch("ALTER TABLE projects ADD COLUMN build_agent TEXT;")?;
    }
    let profile_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(agent_profiles)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !profile_cols.contains("default_roles_json") {
        tx.execute_batch(
            "ALTER TABLE agent_profiles ADD COLUMN default_roles_json TEXT NOT NULL DEFAULT '[]';",
        )?;
    }
    tx.execute_batch(
        "UPDATE agent_profiles
         SET default_roles_json = '[\"plan_review\"]'
         WHERE is_default_review = 1 AND default_roles_json = '[]';",
    )?;
    tx.pragma_update(None, "user_version", 14)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v15(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let project_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(projects)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !project_cols.contains("auto_advance") {
        tx.execute_batch(
            "ALTER TABLE projects ADD COLUMN auto_advance INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    tx.pragma_update(None, "user_version", 15)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v16(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(agent_types)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !cols.contains("print_prompt_flag") {
        tx.execute_batch("ALTER TABLE agent_types ADD COLUMN print_prompt_flag TEXT;")?;
    }
    tx.execute_batch(
        "UPDATE agent_types
         SET print_prompt_flag = '-p'
         WHERE print_prompt_flag IS NULL
           AND id IN ('claude', 'agy', 'pi', 'omp', 'cursor-agent');",
    )?;
    tx.pragma_update(None, "user_version", 16)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v17(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS workers (
            id TEXT PRIMARY KEY,
            owner TEXT NOT NULL,
            name TEXT NOT NULL,
            kind TEXT NOT NULL DEFAULT 'herdr',
            repos_json TEXT NOT NULL DEFAULT '[]',
            status TEXT NOT NULL DEFAULT 'online',
            last_seen_at BIGINT NOT NULL,
            created_at BIGINT NOT NULL,
            UNIQUE (owner, name)
        );",
    )?;
    tx.pragma_update(None, "user_version", 17)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v18(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(milestones)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !cols.contains("branch") {
        tx.execute_batch("ALTER TABLE milestones ADD COLUMN branch TEXT;")?;
    }
    if !cols.contains("pr_url") {
        tx.execute_batch("ALTER TABLE milestones ADD COLUMN pr_url TEXT;")?;
    }
    if !cols.contains("integration_status") {
        tx.execute_batch(
            "ALTER TABLE milestones ADD COLUMN integration_status TEXT NOT NULL DEFAULT 'open';",
        )?;
    }
    tx.pragma_update(None, "user_version", 18)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v19(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let wf_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(workflow_runs)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !wf_cols.contains("milestone_id") {
        tx.execute_batch(
            "ALTER TABLE workflow_runs ADD COLUMN milestone_id TEXT REFERENCES milestones(id) ON DELETE SET NULL;",
        )?;
    }
    let run_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(runs)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !run_cols.contains("milestone_id") {
        tx.execute_batch(
            "ALTER TABLE runs ADD COLUMN milestone_id TEXT REFERENCES milestones(id) ON DELETE SET NULL;",
        )?;
    }
    tx.pragma_update(None, "user_version", 19)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v20(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let wf_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(workflows)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !wf_cols.contains("version") {
        tx.execute_batch(
            "ALTER TABLE workflows ADD COLUMN version INTEGER NOT NULL DEFAULT 1;",
        )?;
    }
    let wfr_cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(workflow_runs)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !wfr_cols.contains("workflow_version") {
        tx.execute_batch(
            "ALTER TABLE workflow_runs ADD COLUMN workflow_version INTEGER NOT NULL DEFAULT 1;",
        )?;
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS workflow_revisions (
            id TEXT PRIMARY KEY,
            workflow_id TEXT NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
            version INTEGER NOT NULL,
            snapshot_json TEXT NOT NULL,
            created_by TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            UNIQUE (workflow_id, version)
        );",
    )?;
    tx.pragma_update(None, "user_version", 20)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v21(connection: &mut Connection) -> Result<(), WorkError> {
    let tx = connection.transaction()?;
    let cols: HashSet<String> = {
        let mut statement = tx.prepare("PRAGMA table_info(agent_types)")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(1))?;
        mapped.collect::<Result<HashSet<_>, _>>()?
    };
    if !cols.contains("acp_args_json") {
        tx.execute_batch(
            "ALTER TABLE agent_types ADD COLUMN acp_args_json TEXT NOT NULL DEFAULT '[]';",
        )?;
    }
    tx.execute(
        "UPDATE agent_types SET acp_args_json = '[\"--mode=acp\"]' WHERE id = 'omp' AND acp_args_json = '[]'",
        [],
    )?;
    tx.execute(
        "UPDATE agent_types SET acp_args_json = '[\"acp\"]' WHERE id = 'agy' AND acp_args_json = '[]'",
        [],
    )?;
    tx.pragma_update(None, "user_version", 21)?;
    tx.commit()?;
    Ok(())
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
        |row| {
            Ok((
                row.get_string(0)?,
                row.get_i64(1)? != 0,
                row.get_string(2)?,
            ))
        },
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
        spec_version: row.get_i64(15)?,
        review_agent: row.get_opt_string(16)?,
        build_agent: row.get_opt_string(17)?,
        auto_advance: row.get_i64(18)? != 0,
    })
}

fn milestone_from_row(row: &DbRow) -> Result<Milestone, DbError> {
    Ok(Milestone {
        id: row.get_string(0)?,
        project: row.get_string(1)?,
        name: row.get_string(2)?,
        description: row.get_string(3)?,
        position: row.get_f64(4)?,
        target_date: row.get_opt_string(5)?,
        branch: row.get_opt_string(6)?,
        pr_url: row.get_opt_string(7)?,
        integration_status: parse_col(IntegrationStatus::parse(&row.get_string(8)?))?,
        created_at: row.get_i64(9)?,
        updated_at: row.get_i64(10)?,
    })
}

fn issue_from_row(row: &DbRow) -> Result<Issue, DbError> {
    let labels_json = row.get_string(9)?;
    let labels: Vec<String> = serde_json::from_str(&labels_json).unwrap_or_default();
    Ok(Issue {
        id: row.get_string(0)?,
        title: row.get_string(1)?,
        body: row.get_string(2)?,
        project: row.get_opt_string(3)?,
        milestone: row.get_opt_string(4)?,
        parent: row.get_opt_string(5)?,
        state: parse_col(IssueState::parse(&row.get_string(6)?))?,
        priority: row.get_i64(7)?,
        position: row.get_f64(8)?,
        labels,
        verification: row.get_string(10)?,
        claimed_by: row.get_opt_string(11)?,
        lease_until: row.get_opt_i64(12)?,
        created_at: row.get_i64(13)?,
        updated_at: row.get_i64(14)?,
        archived_at: row.get_opt_i64(15)?,
    })
}

fn link_from_row(row: &DbRow) -> Result<Link, DbError> {
    Ok(Link {
        issue: row.get_string(0)?,
        other: row.get_string(1)?,
        kind: parse_col(LinkKind::parse(&row.get_string(2)?))?,
    })
}

fn event_from_row(row: &DbRow) -> Result<Event, DbError> {
    let detail_json = row.get_string(5)?;
    let detail: serde_json::Value =
        serde_json::from_str(&detail_json).unwrap_or_else(|_| serde_json::json!({}));
    Ok(Event {
        id: row.get_i64(0)?,
        project: row.get_opt_string(1)?,
        issue: row.get_opt_string(2)?,
        actor: row.get_string(3)?,
        kind: row.get_string(4)?,
        detail,
        created_at: row.get_i64(6)?,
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

    const LEASE: i64 = 600;

    fn store_with_issue() -> (Store, String) {
        let store = Store::in_memory().unwrap();
        let issue = store
            .create_issue("Fix the cork", "It sticks.", 1_000)
            .unwrap();
        (store, issue.id)
    }

    #[test]
    fn a_new_issue_is_unclaimed_and_listed() {
        let (store, id) = store_with_issue();
        let issue = store.issue(&id).unwrap();
        assert_eq!(issue.title, "Fix the cork");
        assert_eq!(issue.claimed_by, None);
        assert_eq!(issue.state, IssueState::Todo);
        assert_eq!(issue.priority, 0);
        assert_eq!(issue.position, 0.0);
        assert!(issue.labels.is_empty());
        assert_eq!(issue.verification, "");
        assert_eq!(issue.project, None);
        assert_eq!(issue.milestone, None);
        assert_eq!(issue.parent, None);
        assert_eq!(store.issues().unwrap().len(), 1);
    }

    #[test]
    fn an_agent_claims_an_unclaimed_issue_for_its_lease() {
        let (store, id) = store_with_issue();
        let issue = store.claim(&id, "builder", 1_000, LEASE).unwrap();
        assert_eq!(issue.claimed_by.as_deref(), Some("builder"));
        assert_eq!(issue.lease_until, Some(1_000 + LEASE));
    }

    #[test]
    fn a_second_agent_cannot_take_an_issue_while_its_lease_holds() {
        let (store, id) = store_with_issue();
        store.claim(&id, "builder", 1_000, LEASE).unwrap();
        let error = store.claim(&id, "reviewer", 1_100, LEASE).unwrap_err();
        assert!(matches!(error, WorkError::Held { ref by, .. } if by == "builder"));
    }

    #[test]
    fn a_second_agent_takes_an_issue_once_the_lease_has_run_out() {
        let (store, id) = store_with_issue();
        store.claim(&id, "builder", 1_000, LEASE).unwrap();
        let issue = store.claim(&id, "reviewer", 1_000 + LEASE, LEASE).unwrap();
        assert_eq!(issue.claimed_by.as_deref(), Some("reviewer"));
    }

    #[test]
    fn the_holder_renews_its_lease_before_it_runs_out() {
        let (store, id) = store_with_issue();
        store.claim(&id, "builder", 1_000, LEASE).unwrap();
        let issue = store.renew(&id, "builder", 1_500, LEASE).unwrap();
        assert_eq!(issue.lease_until, Some(1_500 + LEASE));
    }

    #[test]
    fn a_claim_whose_lease_ran_out_cannot_be_renewed() {
        let (store, id) = store_with_issue();
        store.claim(&id, "builder", 1_000, LEASE).unwrap();
        let error = store
            .renew(&id, "builder", 1_000 + LEASE, LEASE)
            .unwrap_err();
        assert!(matches!(error, WorkError::Lapsed { .. }));
    }

    #[test]
    fn only_the_holder_can_renew_or_release_an_issue() {
        let (store, id) = store_with_issue();
        store.claim(&id, "builder", 1_000, LEASE).unwrap();
        assert!(matches!(
            store.renew(&id, "reviewer", 1_100, LEASE),
            Err(WorkError::NotHolder { .. })
        ));
        assert!(matches!(
            store.release(&id, "reviewer", 1_100),
            Err(WorkError::NotHolder { .. })
        ));
    }

    #[test]
    fn releasing_an_issue_lets_another_agent_take_it_at_once() {
        let (store, id) = store_with_issue();
        store.claim(&id, "builder", 1_000, LEASE).unwrap();
        let released = store.release(&id, "builder", 1_100).unwrap();
        assert_eq!(released.claimed_by, None);
        assert_eq!(
            store
                .claim(&id, "reviewer", 1_100, LEASE)
                .unwrap()
                .claimed_by
                .as_deref(),
            Some("reviewer")
        );
    }

    #[test]
    fn comments_are_kept_in_the_order_they_were_written() {
        let (store, id) = store_with_issue();
        store.comment(&id, "builder", "First.", 1_100).unwrap();
        store.comment(&id, "reviewer", "Second.", 1_200).unwrap();
        let bodies: Vec<_> = store
            .comments(&id)
            .unwrap()
            .into_iter()
            .map(|c| c.body)
            .collect();
        assert_eq!(bodies, ["First.", "Second."]);
    }

    #[test]
    fn a_comment_on_a_missing_issue_is_refused() {
        let store = Store::in_memory().unwrap();
        assert!(matches!(
            store.comment("WORK-nope", "builder", "Hello.", 1_000),
            Err(WorkError::NotFound(_))
        ));
    }

    #[test]
    fn a_token_identifies_its_agent_and_stops_working_when_revoked() {
        let store = Store::in_memory().unwrap();
        let token = store.add_agent("builder").unwrap();
        assert_eq!(
            store.agent_for_token(&token).unwrap().as_deref(),
            Some("builder")
        );
        assert_eq!(store.agent_for_token("imk_guess").unwrap(), None);
        store.revoke_agent("builder").unwrap();
        assert_eq!(store.agent_for_token(&token).unwrap(), None);
    }

    #[test]
    fn the_store_keeps_only_a_hash_of_each_token() {
        let store = Store::in_memory().unwrap();
        let token = store.add_agent("builder").unwrap();
        let stored = store
            .db
            .query_row(
                "SELECT token_hash FROM agents WHERE name = 'builder'",
                &[],
                |row| row.get_string(0),
            )
            .unwrap();
        assert_ne!(stored, token);
        assert_eq!(stored.len(), 64);
    }

    #[test]
    fn opening_a_v0_database_preserves_existing_rows_and_migrates_to_v2() {
        let dir = std::env::temp_dir().join(format!(
            "infinite-monkeys-migration-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("work.sqlite");

        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(BASELINE_SCHEMA).unwrap();
            conn.execute(
                "INSERT INTO issues (id, title, body, claimed_by, lease_until, created_at, updated_at)
                 VALUES ('WORK-old1', 'Legacy task', 'Before v2', 'builder', 2000, 1000, 1000)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO comments (issue, agent, body, created_at)
                 VALUES ('WORK-old1', 'builder', 'Started.', 1100)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO agents (name, token_hash, revoked)
                 VALUES ('builder', ?1, 0)",
                rusqlite::params![hash("imk_legacy")],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions (id, username, expires_at)
                 VALUES ('sess-1', 'sam', 9999)",
                [],
            )
            .unwrap();
            let v: i64 = conn
                .query_row("PRAGMA user_version", [], |row| row.get(0))
                .unwrap();
            assert_eq!(v, 0);
        }

        let store = Store::open(&db_path).unwrap();
        let v = store
            .db()
            .query_row("PRAGMA user_version", &[], |row| row.get_i64(0))
            .unwrap();
        // v3 adds runs.step_order, v4 adds workflow_edges.max_traversals and runs.via_edge_id,
        // v5 adds schedules.{workflow_id, event_kind, mention_filter} and webhooks,
        // v6 adds workflow_steps.step_kind, v7 adds archived_at to projects and issues,
        // v8 adds workflow_steps.check_kind, v9 adds repo and default_branch to projects,
        // and v10 adds workflow_steps.sub_workflow_id and workflow_runs.parent_workflow_run_id,
        // and v11 adds projects.{spec_version, review_agent}, project_spec_revisions, and spec_comments,
        // and v12 adds agent_profiles,
        // and v13 adds agent_types with seeded built-in defaults,
        // v14 adds projects.build_agent and agent_profiles.default_roles_json,
        // v15 adds projects.auto_advance,
        // v16 adds agent_types.print_prompt_flag,
        // v17 adds workers tracking by owner,
        // and v18 adds milestones.{branch, pr_url, integration_status},
        // and v19 adds milestone_id to workflow_runs and runs.
        assert_eq!(v, 20);
        store.health_check().unwrap();

        let issue = store.issue("WORK-old1").unwrap();
        assert_eq!(issue.title, "Legacy task");
        assert_eq!(issue.body, "Before v2");
        assert_eq!(issue.claimed_by.as_deref(), Some("builder"));
        assert_eq!(issue.state, IssueState::Todo);
        assert_eq!(issue.labels, Vec::<String>::new());

        let comments = store.comments("WORK-old1").unwrap();
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].body, "Started.");

        assert_eq!(
            store.agent_for_token("imk_legacy").unwrap().as_deref(),
            Some("builder")
        );
        assert_eq!(
            store.session_user("sess-1", 1000).unwrap().as_deref(),
            Some("sam")
        );

        let project = store
            .create_project("Migrated plan", "Summary", "Spec", "sam", 1200)
            .unwrap();
        let (updated, prev) = store
            .update_issue(
                "WORK-old1",
                &IssuePatch {
                    project: Some(Some(project.id.clone())),
                    state: Some(IssueState::InProgress),
                    ..IssuePatch::default()
                },
                1300,
            )
            .unwrap();
        assert_eq!(updated.project.as_deref(), Some(project.id.as_str()));
        assert_eq!(prev, Some(IssueState::Todo));

        for table in [
            "projects",
            "milestones",
            "links",
            "attachments",
            "events",
            "schedules",
            "workflows",
            "workflow_steps",
            "workflow_edges",
            "workflow_runs",
            "runs",
            "webhooks",
        ] {
            let count = store
                .db()
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    &[table.into()],
                    |row| row.get_i64(0),
                )
                .unwrap();
            assert_eq!(count, 1, "expected table {table} to exist");
        }

        let run_cols = store
            .db()
            .query_all("PRAGMA table_info(runs)", &[], |row| row.get_string(1))
            .unwrap();
        assert!(run_cols.iter().any(|name| name == "step_order"));
        assert!(run_cols.iter().any(|name| name == "via_edge_id"));

        let edge_cols = store
            .db()
            .query_all("PRAGMA table_info(workflow_edges)", &[], |row| {
                row.get_string(1)
            })
            .unwrap();
        assert!(edge_cols.iter().any(|name| name == "max_traversals"));

        let schedule_cols = store
            .db()
            .query_all("PRAGMA table_info(schedules)", &[], |row| row.get_string(1))
            .unwrap();
        assert!(schedule_cols.iter().any(|name| name == "workflow_id"));
        assert!(schedule_cols.iter().any(|name| name == "event_kind"));
        assert!(schedule_cols.iter().any(|name| name == "mention_filter"));

        let step_cols = store
            .db()
            .query_all("PRAGMA table_info(workflow_steps)", &[], |row| {
                row.get_string(1)
            })
            .unwrap();
        assert!(step_cols.iter().any(|name| name == "step_kind"));
        assert!(step_cols.iter().any(|name| name == "check_kind"));
        assert!(step_cols.iter().any(|name| name == "sub_workflow_id"));

        let wf_run_cols = store
            .db()
            .query_all("PRAGMA table_info(workflow_runs)", &[], |row| {
                row.get_string(1)
            })
            .unwrap();
        assert!(
            wf_run_cols
                .iter()
                .any(|name| name == "parent_workflow_run_id")
        );

        let project_cols = store
            .db()
            .query_all("PRAGMA table_info(projects)", &[], |row| row.get_string(1))
            .unwrap();
        assert!(project_cols.iter().any(|name| name == "archived_at"));
        assert!(project_cols.iter().any(|name| name == "repo"));
        assert!(project_cols.iter().any(|name| name == "default_branch"));

        let issue_cols = store
            .db()
            .query_all("PRAGMA table_info(issues)", &[], |row| row.get_string(1))
            .unwrap();
        assert!(issue_cols.iter().any(|name| name == "archived_at"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn projects_and_milestones_are_created_updated_and_approved() {
        let store = Store::in_memory().unwrap();
        let project = store
            .create_project("Cork v2", "Better corks", "# Spec", "sam", 1_000)
            .unwrap();
        assert_eq!(project.status, ProjectStatus::Planned);
        assert_eq!(project.approval_status, ApprovalStatus::Draft);
        assert_eq!(project.approved_by, None);
        assert_eq!(store.projects().unwrap().len(), 1);

        let updated = store
            .update_project(
                &project.id,
                &ProjectPatch {
                    summary: Some("Even better".to_string()),
                    status: Some(ProjectStatus::Started),
                    ..ProjectPatch::default()
                },
                1_100,
            )
            .unwrap();
        assert_eq!(updated.summary, "Even better");
        assert_eq!(updated.status, ProjectStatus::Started);

        assert!(matches!(
            ProjectStatus::parse("shipped"),
            Err(WorkError::Invalid(_))
        ));
        assert!(serde_json::from_str::<ProjectPatch>(r#"{"status":"shipped"}"#).is_err());

        let approved = store
            .set_project_approval(
                &project.id,
                ApprovalStatus::Approved,
                "sam",
                Some("Looks good"),
                1_200,
            )
            .unwrap();
        assert_eq!(approved.approval_status, ApprovalStatus::Approved);
        assert_eq!(approved.approved_by.as_deref(), Some("sam"));
        assert_eq!(approved.approved_at, Some(1_200));
        assert_eq!(approved.approval_note.as_deref(), Some("Looks good"));

        let reset = store
            .set_project_approval(&project.id, ApprovalStatus::Draft, "sam", None, 1_300)
            .unwrap();
        assert_eq!(reset.approval_status, ApprovalStatus::Draft);
        assert_eq!(reset.approved_by, None);
        assert_eq!(reset.approved_at, None);

        let m2 = store
            .add_milestone(
                &project.id,
                "Ship",
                "Release it",
                2.0,
                Some("2027-01-15"),
                1_400,
            )
            .unwrap();
        let m1 = store
            .add_milestone(&project.id, "Build", "Core work", 1.0, None, 1_410)
            .unwrap();
        let ordered: Vec<_> = store
            .milestones(&project.id)
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ordered, [m1.id.clone(), m2.id]);
        assert_eq!(store.milestone(&m1.id).unwrap().name, "Build");
    }

    #[test]
    fn milestone_patches_update_branch_pr_and_integration_status() {
        let store = Store::in_memory().unwrap();
        let project = store
            .create_project("Cork v2", "", "", "sam", 1_000)
            .unwrap();
        let milestone = store
            .add_milestone(&project.id, "Build", "Core work", 1.0, None, 1_010)
            .unwrap();
        // New milestones start open, with no branch or PR.
        assert_eq!(milestone.integration_status, IntegrationStatus::Open);
        assert_eq!(milestone.branch, None);
        assert_eq!(milestone.pr_url, None);

        let updated = store
            .update_milestone(
                &milestone.id,
                &MilestonePatch {
                    branch: Some(Some("feat/cork".to_string())),
                    pr_url: Some(Some("https://example.test/pr/1".to_string())),
                    integration_status: Some(IntegrationStatus::PrOpen),
                    ..MilestonePatch::default()
                },
                1_020,
            )
            .unwrap();
        assert_eq!(updated.branch.as_deref(), Some("feat/cork"));
        assert_eq!(updated.pr_url.as_deref(), Some("https://example.test/pr/1"));
        assert_eq!(updated.integration_status, IntegrationStatus::PrOpen);
        assert_eq!(updated.updated_at, 1_020);
        // Fields the patch left alone survive.
        assert_eq!(updated.name, "Build");
        assert_eq!(updated.description, "Core work");
        assert_eq!(updated.position, 1.0);

        // A JSON patch round-trips a valid status and clears a field with null.
        let json_patch: MilestonePatch =
            serde_json::from_str(r#"{"integration_status":"merged","branch":null}"#).unwrap();
        let merged = store
            .update_milestone(&milestone.id, &json_patch, 1_030)
            .unwrap();
        assert_eq!(merged.integration_status, IntegrationStatus::Merged);
        assert_eq!(merged.branch, None);
        assert_eq!(merged.pr_url.as_deref(), Some("https://example.test/pr/1"));

        // Every canonical status is accepted and round-trips through its wire form.
        for &status in IntegrationStatus::ALL {
            assert_eq!(IntegrationStatus::parse(status.as_str()).unwrap(), status);
        }

        // An unknown status is rejected before it reaches the store.
        assert!(matches!(
            IntegrationStatus::parse("shipped"),
            Err(WorkError::Invalid(_))
        ));
        assert!(serde_json::from_str::<MilestonePatch>(r#"{"integration_status":"shipped"}"#).is_err());
    }

    #[test]
    fn migrate_v18_adds_milestone_integration_columns() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        // A pre-v18 milestones table, before the integration columns existed.
        conn.execute_batch(
            "CREATE TABLE milestones (
                id TEXT PRIMARY KEY,
                project TEXT NOT NULL,
                name TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                position REAL NOT NULL DEFAULT 0,
                target_date TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            INSERT INTO milestones (id, project, name, description, position, target_date, created_at, updated_at)
            VALUES ('MLS-1', 'PRJ-1', 'Legacy', '', 1.0, NULL, 1, 1);",
        )
        .unwrap();

        migrate_v18(&mut conn).unwrap();

        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(v, 18);
        let (branch, pr_url, status): (Option<String>, Option<String>, String) = conn
            .query_row(
                "SELECT branch, pr_url, integration_status FROM milestones WHERE id = 'MLS-1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(branch, None);
        assert_eq!(pr_url, None);
        assert_eq!(status, "open");
    }

    #[test]
    fn issue_patches_validate_state_and_return_previous_state_on_change() {
        let store = Store::in_memory().unwrap();
        let p1 = store.create_project("Alpha", "", "", "sam", 1_000).unwrap();
        let p2 = store.create_project("Beta", "", "", "sam", 1_000).unwrap();
        let m1 = store
            .add_milestone(&p1.id, "M1", "", 1.0, None, 1_000)
            .unwrap();

        let labels = vec!["backend".to_string(), "urgent".to_string()];
        let issue = store
            .create_issue_in(
                &IssueDraft {
                    title: "Wire API",
                    body: "Details",
                    project: Some(&p1.id),
                    milestone: Some(&m1.id),
                    state: Some(IssueState::Backlog),
                    priority: 2,
                    position: 10.0,
                    labels: &labels,
                    verification: "cargo test",
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();
        assert_eq!(issue.state, IssueState::Backlog);
        assert_eq!(issue.labels, labels);
        assert_eq!(store.project_issues(&p1.id).unwrap().len(), 1);

        // Changing state reports the previous state.
        let (moved, prev) = store
            .update_issue(
                &issue.id,
                &IssuePatch {
                    state: Some(IssueState::InProgress),
                    priority: Some(3),
                    ..IssuePatch::default()
                },
                1_100,
            )
            .unwrap();
        assert_eq!(moved.state, IssueState::InProgress);
        assert_eq!(moved.priority, 3);
        assert_eq!(prev, Some(IssueState::Backlog));

        // Setting the same state returns None for previous_state.
        let (_, prev_same) = store
            .update_issue(
                &issue.id,
                &IssuePatch {
                    state: Some(IssueState::InProgress),
                    ..IssuePatch::default()
                },
                1_150,
            )
            .unwrap();
        assert_eq!(prev_same, None);

        // Invalid state rejected.
        assert!(matches!(
            IssueState::parse("limbo"),
            Err(WorkError::Invalid(_))
        ));
        assert!(serde_json::from_str::<IssuePatch>(r#"{"state":"limbo"}"#).is_err());

        // Milestone belonging to another project rejected.
        let wrong_milestone = store.update_issue(
            &issue.id,
            &IssuePatch {
                project: Some(Some(p2.id)),
                ..IssuePatch::default()
            },
            1_200,
        );
        assert!(matches!(wrong_milestone, Err(WorkError::Invalid(_))));

        // Clearing project and milestone succeeds via Some(None), including through JSON deserialization.
        let json_patch: IssuePatch =
            serde_json::from_str(r#"{"project":null,"milestone":null}"#).unwrap();
        let (cleared, _) = store.update_issue(&issue.id, &json_patch, 1_250).unwrap();
        assert_eq!(cleared.project, None);
        assert_eq!(cleared.milestone, None);

        // Self-parent is refused.
        let self_parent = store.update_issue(
            &issue.id,
            &IssuePatch {
                parent: Some(Some(issue.id.clone())),
                ..IssuePatch::default()
            },
            1_300,
        );
        assert!(matches!(self_parent, Err(WorkError::Invalid(_))));
    }

    #[test]
    fn links_validate_kinds_refuse_self_links_and_query_by_project() {
        let store = Store::in_memory().unwrap();
        let project = store.create_project("Plan", "", "", "sam", 1_000).unwrap();
        let a = store
            .create_issue_in(
                &IssueDraft {
                    title: "A",
                    project: Some(&project.id),
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();
        let b = store.create_issue("B", "", 1_000).unwrap();

        assert!(matches!(
            store.add_link(&a.id, &a.id, LinkKind::Blocks),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            LinkKind::parse("depends_on"),
            Err(WorkError::Invalid(_))
        ));

        let link = store.add_link(&a.id, &b.id, LinkKind::Blocks).unwrap();
        assert_eq!(link.kind, LinkKind::Blocks);
        assert!(matches!(
            store.add_link(&a.id, &b.id, LinkKind::Blocks),
            Err(WorkError::Conflict(_))
        ));

        assert_eq!(store.links_for_issue(&a.id).unwrap(), vec![link.clone()]);
        assert_eq!(store.links_for_issue(&b.id).unwrap(), vec![link.clone()]);
        assert_eq!(store.links_for_project(&project.id).unwrap(), vec![link]);

        store.remove_link(&a.id, &b.id, LinkKind::Blocks).unwrap();
        assert!(store.links_for_issue(&a.id).unwrap().is_empty());
        assert!(matches!(
            store.remove_link(&a.id, &b.id, LinkKind::Blocks),
            Err(WorkError::NotFound(_))
        ));
    }

    #[test]
    fn attachments_and_events_are_recorded_and_listed() {
        let store = Store::in_memory().unwrap();
        let project = store.create_project("Plan", "", "", "sam", 1_000).unwrap();
        let issue = store
            .create_issue_in(
                &IssueDraft {
                    title: "Doc task",
                    project: Some(&project.id),
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();

        let att = store
            .attach_url(&issue.id, "https://example.test/spec", "Spec", "sam", 1_050)
            .unwrap();
        assert!(matches!(
            store.attach_url(&issue.id, "https://example.test/spec", "Dup", "sam", 1_060),
            Err(WorkError::Conflict(_))
        ));
        assert_eq!(store.attachments(&issue.id).unwrap().len(), 1);
        store.detach_url(&issue.id, att.id).unwrap();
        assert!(store.attachments(&issue.id).unwrap().is_empty());

        let detail = serde_json::json!({ "from": "todo", "to": "in_progress" });
        let event = store
            .record_event(
                Some(&project.id),
                Some(&issue.id),
                "builder",
                "state_changed",
                &detail,
                1_100,
            )
            .unwrap();
        assert_eq!(event.detail, detail);
        assert_eq!(
            store.events_for_project(&project.id).unwrap(),
            vec![event.clone()]
        );
        assert_eq!(store.events_for_issue(&issue.id).unwrap(), vec![event]);
    }

    #[test]
    fn projects_and_issues_archive_unarchive_and_filter_properly() {
        let store = Store::in_memory().unwrap();
        let p_active = store
            .create_project("Active", "", "", "sam", 1_000)
            .unwrap();
        let p_arch = store.create_project("Old", "", "", "sam", 1_010).unwrap();

        let i_active = store
            .create_issue_in(
                &IssueDraft {
                    title: "Open",
                    project: Some(&p_active.id),
                    ..IssueDraft::default()
                },
                1_020,
            )
            .unwrap();
        let i_arch = store
            .create_issue_in(
                &IssueDraft {
                    title: "Hidden",
                    project: Some(&p_active.id),
                    ..IssueDraft::default()
                },
                1_030,
            )
            .unwrap();

        // Archive and unarchive project.
        let archived_p = store
            .set_project_archived(&p_arch.id, true, "sam", 1_100)
            .unwrap();
        assert_eq!(archived_p.archived_at, Some(1_100));
        assert_eq!(store.projects().unwrap().len(), 1);
        assert_eq!(store.projects().unwrap()[0].id, p_active.id);
        assert_eq!(store.projects_filtered(true).unwrap().len(), 2);
        assert_eq!(
            store
                .events_for_project(&p_arch.id)
                .unwrap()
                .last()
                .unwrap()
                .kind,
            "project_archived"
        );

        let restored_p = store
            .set_project_archived(&p_arch.id, false, "sam", 1_150)
            .unwrap();
        assert_eq!(restored_p.archived_at, None);
        assert_eq!(store.projects().unwrap().len(), 2);
        assert_eq!(
            store
                .events_for_project(&p_arch.id)
                .unwrap()
                .last()
                .unwrap()
                .kind,
            "project_unarchived"
        );

        // Archive and unarchive issue.
        let archived_i = store
            .set_issue_archived(&i_arch.id, true, "sam", 1_200)
            .unwrap();
        assert_eq!(archived_i.archived_at, Some(1_200));
        assert_eq!(store.issues().unwrap().len(), 1);
        assert_eq!(store.issues().unwrap()[0].id, i_active.id);
        assert_eq!(store.issues_filtered(true).unwrap().len(), 2);
        assert_eq!(store.project_issues(&p_active.id).unwrap().len(), 1);
        assert_eq!(
            store
                .project_issues_filtered(&p_active.id, true)
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            store
                .events_for_issue(&i_arch.id)
                .unwrap()
                .last()
                .unwrap()
                .kind,
            "issue_archived"
        );

        let restored_i = store
            .set_issue_archived(&i_arch.id, false, "sam", 1_250)
            .unwrap();
        assert_eq!(restored_i.archived_at, None);
        assert_eq!(store.issues().unwrap().len(), 2);
        assert_eq!(
            store
                .events_for_issue(&i_arch.id)
                .unwrap()
                .last()
                .unwrap()
                .kind,
            "issue_unarchived"
        );
    }

    #[test]
    fn archive_done_issues_handles_project_scope_and_global_scope() {
        let store = Store::in_memory().unwrap();
        let p1 = store.create_project("P1", "", "", "sam", 1_000).unwrap();
        let p2 = store.create_project("P2", "", "", "sam", 1_000).unwrap();

        let p1_todo = store
            .create_issue_in(
                &IssueDraft {
                    title: "P1 todo",
                    project: Some(&p1.id),
                    state: Some(IssueState::Todo),
                    ..IssueDraft::default()
                },
                1_000,
            )
            .unwrap();
        let p1_done = store
            .create_issue_in(
                &IssueDraft {
                    title: "P1 done",
                    project: Some(&p1.id),
                    state: Some(IssueState::Done),
                    ..IssueDraft::default()
                },
                1_010,
            )
            .unwrap();
        let p1_canceled = store
            .create_issue_in(
                &IssueDraft {
                    title: "P1 canceled",
                    project: Some(&p1.id),
                    state: Some(IssueState::Canceled),
                    ..IssueDraft::default()
                },
                1_020,
            )
            .unwrap();
        let p2_done = store
            .create_issue_in(
                &IssueDraft {
                    title: "P2 done",
                    project: Some(&p2.id),
                    state: Some(IssueState::Done),
                    ..IssueDraft::default()
                },
                1_030,
            )
            .unwrap();
        let global_canceled = store
            .create_issue_in(
                &IssueDraft {
                    title: "Global canceled",
                    state: Some(IssueState::Canceled),
                    ..IssueDraft::default()
                },
                1_040,
            )
            .unwrap();

        // Scoped to p1: archives p1_done and p1_canceled only.
        let archived_p1 = store
            .archive_done_issues(Some(&p1.id), "sam", 1_100)
            .unwrap();
        let p1_ids: Vec<_> = archived_p1.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(p1_ids, vec![p1_done.id.as_str(), p1_canceled.id.as_str()]);
        assert!(archived_p1.iter().all(|i| i.archived_at == Some(1_100)));
        assert_eq!(store.project_issues(&p1.id).unwrap().len(), 1);
        assert_eq!(store.project_issues(&p1.id).unwrap()[0].id, p1_todo.id);
        assert_eq!(store.project_issues(&p2.id).unwrap().len(), 1);

        // Global: archives p2_done and global_canceled, skipping already-archived p1 issues and p1_todo.
        let archived_all = store.archive_done_issues(None, "sam", 1_200).unwrap();
        let all_ids: Vec<_> = archived_all.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(
            all_ids,
            vec![p2_done.id.as_str(), global_canceled.id.as_str()]
        );
        assert_eq!(store.issues().unwrap().len(), 1);
        assert_eq!(store.issues().unwrap()[0].id, p1_todo.id);
        assert_eq!(store.issues_filtered(true).unwrap().len(), 5);

        assert_eq!(
            store
                .events_for_issue(&p2_done.id)
                .unwrap()
                .last()
                .unwrap()
                .kind,
            "issue_archived"
        );
    }

    #[test]
    fn project_repo_and_default_branch_persist_trim_and_default_to_main() {
        let store = Store::in_memory().unwrap();
        let default_proj = store
            .create_project("Default Branch", "", "", "sam", 1_000)
            .unwrap();
        assert_eq!(default_proj.repo, None);
        assert_eq!(default_proj.default_branch, "main");

        let with_repo = store
            .create_project_with_repo(
                "With Repo",
                "",
                "",
                Some("  phin-tech/infinite-monkeys  "),
                Some("  develop  "),
                "sam",
                1_010,
            )
            .unwrap();
        assert_eq!(
            with_repo.repo.as_deref(),
            Some("phin-tech/infinite-monkeys")
        );
        assert_eq!(with_repo.default_branch, "develop");

        // Omitting repo/default_branch in ProjectPatch JSON preserves existing values.
        let partial: ProjectPatch = serde_json::from_str(r#"{"summary":"Updated"}"#).unwrap();
        let preserved = store
            .update_project(&with_repo.id, &partial, 1_020)
            .unwrap();
        assert_eq!(preserved.summary, "Updated");
        assert_eq!(
            preserved.repo.as_deref(),
            Some("phin-tech/infinite-monkeys")
        );
        assert_eq!(preserved.default_branch, "develop");

        // Empty repo clears to None; empty default_branch falls back to "main".
        let cleared = store
            .update_project(
                &with_repo.id,
                &ProjectPatch {
                    repo: Some("   ".to_string()),
                    default_branch: Some("".to_string()),
                    ..ProjectPatch::default()
                },
                1_030,
            )
            .unwrap();
        assert_eq!(cleared.repo, None);
        assert_eq!(cleared.default_branch, "main");

        let set_again = store
            .update_project(
                &with_repo.id,
                &ProjectPatch {
                    repo: Some("https://github.com/phin-tech/corkboard".to_string()),
                    default_branch: Some("trunk".to_string()),
                    ..ProjectPatch::default()
                },
                1_040,
            )
            .unwrap();
        assert_eq!(
            set_again.repo.as_deref(),
            Some("https://github.com/phin-tech/corkboard")
        );
        assert_eq!(set_again.default_branch, "trunk");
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
    fn migrate_v14_adds_build_agent_and_backfills_default_roles() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(BASELINE_SCHEMA).unwrap();
        migrate_v2(&mut conn).unwrap();
        migrate_v3(&mut conn).unwrap();
        migrate_v4(&mut conn).unwrap();
        migrate_v5(&mut conn).unwrap();
        migrate_v6(&mut conn).unwrap();
        migrate_v7(&mut conn).unwrap();
        migrate_v8(&mut conn).unwrap();
        migrate_v9(&mut conn).unwrap();
        migrate_v10(&mut conn).unwrap();
        migrate_v11(&mut conn).unwrap();
        migrate_v12(&mut conn).unwrap();
        migrate_v13(&mut conn).unwrap();

        // Seed a legacy v13 project and a default-review agent profile.
        conn.execute(
            "INSERT INTO projects (id, name, created_at, updated_at) VALUES ('PRJ-1', 'Legacy', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agent_profiles (id, label, agent, is_default_review, created_at, updated_at)
             VALUES ('PRF-1', 'Reviewer', 'claude', 1, 1, 1)",
            [],
        )
        .unwrap();

        let store = Store::with_sqlite(conn).unwrap();
        let v: i64 = store
            .db()
            .query_row("PRAGMA user_version", &[], |row| row.get_i64(0))
            .unwrap();
        assert_eq!(v, 20);

        let proj = store.project("PRJ-1").unwrap();
        assert_eq!(proj.build_agent, None);
        assert!(!proj.auto_advance);

        let profile = store.agent_profile("PRF-1").unwrap();
        assert!(profile.is_default_review);
        assert!(!profile.is_default_build);
        assert_eq!(profile.default_roles, vec!["plan_review".to_string()]);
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
                    default_roles: vec!["BUILD".to_string(), "triage".to_string(), "triage".to_string()],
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
