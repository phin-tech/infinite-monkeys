//! Thin database abstraction over SQLite (`rusqlite`) and Postgres (`postgres`).
//!
//! Both backends share the same `?1`-style SQL interface: on Postgres, numbered placeholders outside string literals
//! and line comments are rewritten to `$1`, and rows are extracted eagerly into [`DbRow`] so query closures stay
//! backend-agnostic.

use std::cell::{Cell, RefCell};
use std::error::Error as StdError;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use postgres::error::SqlState;
use postgres::types::{self as pg_types, ToSql as PgToSql, Type as PgType};
use postgres::{Client as PgClient, NoTls};
use rusqlite::types::{ToSql as SqliteToSql, ToSqlOutput, Value as SqliteValue, ValueRef};
use rusqlite::{Connection, params_from_iter};

use crate::state::{
    ApprovalStatus, BuiltinCheck, IntegrationStatus, IssueState, LinkKind, ProjectStatus,
    RunOutcome, RunStatus, ScheduleKind, StepKind, TriggerEventKind, WebhookSource,
    WorkflowRunStatus,
};

static NEXT_TX_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// Tracks Postgres transaction nesting depth on the current thread so nested `with_transaction` calls use
    /// `SAVEPOINT` instead of a second `BEGIN`.
    static PG_TX_DEPTH: Cell<usize> = const { Cell::new(0) };
}

const POSTGRES_SCHEMA_MIGRATIONS: &str = "
    CREATE TABLE IF NOT EXISTS schema_migrations (
        version INTEGER PRIMARY KEY
    );
";

const POSTGRES_V2_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS projects (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        summary TEXT NOT NULL DEFAULT '',
        spec TEXT NOT NULL DEFAULT '',
        status TEXT NOT NULL DEFAULT 'planned',
        approval_status TEXT NOT NULL DEFAULT 'draft',
        approved_by TEXT,
        approved_at BIGINT,
        approval_note TEXT,
        created_by TEXT NOT NULL DEFAULT '',
        created_at BIGINT NOT NULL,
        updated_at BIGINT NOT NULL,
        archived_at BIGINT,
        repo TEXT,
        default_branch TEXT NOT NULL DEFAULT 'main',
        spec_version BIGINT NOT NULL DEFAULT 1,
        review_agent TEXT,
        build_agent TEXT,
        auto_advance BIGINT NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS project_spec_revisions (
        project_id TEXT NOT NULL,
        version BIGINT NOT NULL,
        spec TEXT NOT NULL,
        actor TEXT NOT NULL,
        created_at BIGINT NOT NULL,
        PRIMARY KEY (project_id, version)
    );
    CREATE TABLE IF NOT EXISTS spec_comments (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL,
        spec_version BIGINT NOT NULL,
        heading TEXT,
        quote TEXT,
        line_start BIGINT,
        body TEXT NOT NULL,
        author TEXT NOT NULL,
        status TEXT NOT NULL DEFAULT 'open',
        resolution_note TEXT,
        created_at BIGINT NOT NULL,
        resolved_at BIGINT,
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
        is_default_review BIGINT NOT NULL DEFAULT 0,
        default_roles_json TEXT NOT NULL DEFAULT '[]',
        created_at BIGINT NOT NULL,
        updated_at BIGINT NOT NULL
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
    CREATE TABLE IF NOT EXISTS milestones (
        id TEXT PRIMARY KEY,
        project TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        name TEXT NOT NULL,
        description TEXT NOT NULL DEFAULT '',
        position DOUBLE PRECISION NOT NULL DEFAULT 0,
        target_date TEXT,
        branch TEXT,
        pr_url TEXT,
        integration_status TEXT NOT NULL DEFAULT 'open',
        created_at BIGINT NOT NULL,
        updated_at BIGINT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS issues (
        id TEXT PRIMARY KEY,
        title TEXT NOT NULL,
        body TEXT NOT NULL DEFAULT '',
        project TEXT REFERENCES projects(id) ON DELETE SET NULL,
        milestone TEXT REFERENCES milestones(id) ON DELETE SET NULL,
        parent TEXT REFERENCES issues(id) ON DELETE SET NULL,
        state TEXT NOT NULL DEFAULT 'todo',
        priority BIGINT NOT NULL DEFAULT 0,
        position DOUBLE PRECISION NOT NULL DEFAULT 0,
        labels TEXT NOT NULL DEFAULT '[]',
        verification TEXT NOT NULL DEFAULT '',
        claimed_by TEXT,
        lease_until BIGINT,
        created_at BIGINT NOT NULL,
        updated_at BIGINT NOT NULL,
        archived_at BIGINT
    );
    CREATE TABLE IF NOT EXISTS comments (
        id BIGSERIAL PRIMARY KEY,
        issue TEXT NOT NULL REFERENCES issues(id),
        agent TEXT NOT NULL,
        body TEXT NOT NULL,
        created_at BIGINT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS agents (
        name TEXT PRIMARY KEY,
        token_hash TEXT NOT NULL UNIQUE,
        revoked BIGINT NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS oidc_logins (
        state TEXT PRIMARY KEY,
        nonce TEXT NOT NULL,
        verifier TEXT NOT NULL,
        created_at BIGINT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS sessions (
        id TEXT PRIMARY KEY,
        username TEXT NOT NULL,
        expires_at BIGINT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS links (
        issue TEXT NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
        other TEXT NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
        kind TEXT NOT NULL,
        PRIMARY KEY (issue, other, kind)
    );
    CREATE TABLE IF NOT EXISTS attachments (
        id BIGSERIAL PRIMARY KEY,
        issue TEXT NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
        url TEXT NOT NULL,
        label TEXT NOT NULL DEFAULT '',
        added_by TEXT NOT NULL,
        created_at BIGINT NOT NULL,
        UNIQUE(issue, url)
    );
    CREATE TABLE IF NOT EXISTS events (
        id BIGSERIAL PRIMARY KEY,
        project TEXT,
        issue TEXT,
        actor TEXT NOT NULL,
        kind TEXT NOT NULL,
        detail TEXT NOT NULL DEFAULT '{}',
        created_at BIGINT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS schedules (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        enabled BIGINT NOT NULL DEFAULT 1,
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
        last_run_at BIGINT,
        next_run_at BIGINT,
        created_by TEXT NOT NULL,
        created_at BIGINT NOT NULL,
        updated_at BIGINT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS webhooks (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        enabled BIGINT NOT NULL DEFAULT 1,
        source TEXT NOT NULL DEFAULT 'generic',
        signing_secret TEXT NOT NULL,
        project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
        label_filter TEXT,
        workflow_id TEXT REFERENCES workflows(id) ON DELETE SET NULL,
        agent_name TEXT,
        prompt_template TEXT NOT NULL DEFAULT '',
        created_by TEXT NOT NULL,
        created_at BIGINT NOT NULL,
        updated_at BIGINT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS workflows (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        description TEXT NOT NULL DEFAULT '',
        enabled BIGINT NOT NULL DEFAULT 1,
        project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
        trigger_state TEXT,
        max_loops BIGINT NOT NULL DEFAULT 3,
        budget_usd DOUBLE PRECISION,
        version BIGINT NOT NULL DEFAULT 1,
        created_by TEXT NOT NULL,
        created_at BIGINT NOT NULL,
        updated_at BIGINT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS workflow_revisions (
        id TEXT PRIMARY KEY,
        workflow_id TEXT NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
        version BIGINT NOT NULL,
        snapshot_json TEXT NOT NULL,
        created_by TEXT NOT NULL,
        created_at BIGINT NOT NULL,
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
        is_entry BIGINT NOT NULL DEFAULT 0,
        pos_x DOUBLE PRECISION NOT NULL DEFAULT 0,
        pos_y DOUBLE PRECISION NOT NULL DEFAULT 0,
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
        max_traversals BIGINT
    );
    CREATE TABLE IF NOT EXISTS workflow_runs (
        id TEXT PRIMARY KEY,
        workflow_id TEXT NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
        workflow_version BIGINT NOT NULL DEFAULT 1,
        issue_id TEXT NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
        milestone_id TEXT REFERENCES milestones(id) ON DELETE SET NULL,
        parent_workflow_run_id TEXT REFERENCES workflow_runs(id) ON DELETE SET NULL,
        status TEXT NOT NULL,
        current_step TEXT,
        loop_count BIGINT NOT NULL DEFAULT 0,
        total_input_tokens BIGINT NOT NULL DEFAULT 0,
        total_output_tokens BIGINT NOT NULL DEFAULT 0,
        total_cache_read_tokens BIGINT NOT NULL DEFAULT 0,
        total_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0.0,
        started_by TEXT NOT NULL,
        started_at BIGINT NOT NULL,
        finished_at BIGINT
    );
    CREATE TABLE IF NOT EXISTS runs (
        id TEXT PRIMARY KEY,
        trigger_kind TEXT NOT NULL,
        trigger_id TEXT,
        workflow_run_id TEXT REFERENCES workflow_runs(id) ON DELETE SET NULL,
        step_key TEXT,
        attempt BIGINT NOT NULL DEFAULT 1,
        step_order BIGINT NOT NULL DEFAULT 0,
        via_edge_id TEXT,
        project_id TEXT,
        milestone_id TEXT REFERENCES milestones(id) ON DELETE SET NULL,
        issue_id TEXT,
        agent_name TEXT NOT NULL,
        prompt TEXT NOT NULL DEFAULT '',
        status TEXT NOT NULL DEFAULT 'queued',
        outcome TEXT,
        claimed_by TEXT,
        lease_until BIGINT,
        model TEXT,
        input_tokens BIGINT NOT NULL DEFAULT 0,
        output_tokens BIGINT NOT NULL DEFAULT 0,
        cache_read_tokens BIGINT NOT NULL DEFAULT 0,
        cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0.0,
        comment_id BIGINT,
        error TEXT,
        created_at BIGINT NOT NULL,
        started_at BIGINT,
        finished_at BIGINT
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
pub enum DbError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Postgres(#[from] postgres::Error),
    #[error("{0}")]
    Message(String),
}

impl DbError {
    /// Returns `true` when the backend rejected a write due to a `UNIQUE` or `PRIMARY KEY` constraint.
    pub fn is_unique_violation(&self) -> bool {
        match self {
            Self::Sqlite(error) => matches!(
                error,
                rusqlite::Error::SqliteFailure(ffi, _)
                    if ffi.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
                        || ffi.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY
            ),
            Self::Postgres(error) => error
                .as_db_error()
                .is_some_and(|db_error| *db_error.code() == SqlState::UNIQUE_VIOLATION),
            Self::Message(_) => false,
        }
    }

    /// Returns `true` when the backend rejected a write due to a foreign key constraint.
    #[allow(dead_code)]
    pub fn is_foreign_key_violation(&self) -> bool {
        match self {
            Self::Sqlite(error) => matches!(
                error,
                rusqlite::Error::SqliteFailure(ffi, _)
                    if ffi.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY
            ),
            Self::Postgres(error) => error
                .as_db_error()
                .is_some_and(|db_error| *db_error.code() == SqlState::FOREIGN_KEY_VIOLATION),
            Self::Message(_) => false,
        }
    }
}

/// Backend-agnostic parameter and column value.
#[derive(Debug, Clone, PartialEq)]
pub enum DbVal {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
}

impl DbVal {
    fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Int(_) => "integer",
            Self::Real(_) => "real",
            Self::Text(_) => "text",
        }
    }
}

impl From<i64> for DbVal {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<i32> for DbVal {
    fn from(value: i32) -> Self {
        Self::Int(i64::from(value))
    }
}

impl From<f64> for DbVal {
    fn from(value: f64) -> Self {
        Self::Real(value)
    }
}

impl From<&str> for DbVal {
    fn from(value: &str) -> Self {
        Self::Text(value.to_string())
    }
}

impl From<String> for DbVal {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<bool> for DbVal {
    fn from(value: bool) -> Self {
        Self::Int(i64::from(value))
    }
}

impl<T: Into<DbVal>> From<Option<T>> for DbVal {
    fn from(value: Option<T>) -> Self {
        match value {
            Some(inner) => inner.into(),
            None => Self::Null,
        }
    }
}

macro_rules! impl_state_enum_into_dbval {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl From<$ty> for DbVal {
                fn from(value: $ty) -> Self {
                    Self::Text(value.as_str().to_string())
                }
            }
        )+
    };
}

impl_state_enum_into_dbval!(
    IssueState,
    ProjectStatus,
    ApprovalStatus,
    IntegrationStatus,
    LinkKind,
    ScheduleKind,
    TriggerEventKind,
    WebhookSource,
    RunStatus,
    RunOutcome,
    StepKind,
    BuiltinCheck,
    WorkflowRunStatus,
);

impl SqliteToSql for DbVal {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        match self {
            Self::Null => Ok(ToSqlOutput::Owned(SqliteValue::Null)),
            Self::Int(value) => Ok(ToSqlOutput::Owned(SqliteValue::Integer(*value))),
            Self::Real(value) => Ok(ToSqlOutput::Owned(SqliteValue::Real(*value))),
            Self::Text(value) => Ok(ToSqlOutput::Borrowed(ValueRef::Text(value.as_bytes()))),
        }
    }
}

impl PgToSql for DbVal {
    fn to_sql(
        &self,
        ty: &PgType,
        out: &mut pg_types::private::BytesMut,
    ) -> Result<pg_types::IsNull, Box<dyn StdError + Sync + Send>> {
        match self {
            Self::Null => Ok(pg_types::IsNull::Yes),
            Self::Int(value) => match *ty {
                PgType::INT8 => PgToSql::to_sql(value, ty, out),
                PgType::INT4 => PgToSql::to_sql(&i32::try_from(*value)?, ty, out),
                PgType::INT2 => PgToSql::to_sql(&i16::try_from(*value)?, ty, out),
                PgType::BOOL => PgToSql::to_sql(&(*value != 0), ty, out),
                ref other => {
                    Err(format!("cannot bind integer {value} to postgres type {other}").into())
                }
            },
            Self::Real(value) => match *ty {
                PgType::FLOAT8 => PgToSql::to_sql(value, ty, out),
                PgType::FLOAT4 => PgToSql::to_sql(&(*value as f32), ty, out),
                ref other => {
                    Err(format!("cannot bind real {value} to postgres type {other}").into())
                }
            },
            Self::Text(value) => {
                if !String::accepts(ty) {
                    return Err(format!("cannot bind text to postgres type {ty}").into());
                }
                PgToSql::to_sql(value, ty, out)
            }
        }
    }

    // Returning true lets DbVal::Null bind to any column type; non-null variants are checked above.
    fn accepts(_ty: &PgType) -> bool {
        true
    }

    pg_types::to_sql_checked!();
}

/// An eagerly decoded row from either SQLite or Postgres.
#[derive(Debug, Clone)]
pub struct DbRow {
    cols: Vec<DbVal>,
}

impl DbRow {
    fn from_sqlite(row: &rusqlite::Row<'_>) -> Result<Self, DbError> {
        let count = row.as_ref().column_count();
        let mut cols = Vec::with_capacity(count);
        for idx in 0..count {
            let value = match row.get_ref(idx)? {
                ValueRef::Null => DbVal::Null,
                ValueRef::Integer(v) => DbVal::Int(v),
                ValueRef::Real(v) => DbVal::Real(v),
                ValueRef::Text(bytes) => {
                    let text = std::str::from_utf8(bytes).map_err(|error| {
                        DbError::Message(format!("column {idx} is not valid UTF-8: {error}"))
                    })?;
                    DbVal::Text(text.to_string())
                }
                ValueRef::Blob(_) => {
                    return Err(DbError::Message(format!(
                        "column {idx} has unsupported blob type"
                    )));
                }
            };
            cols.push(value);
        }
        Ok(Self { cols })
    }

    fn from_postgres(row: &postgres::Row) -> Result<Self, DbError> {
        let columns = row.columns();
        let mut cols = Vec::with_capacity(columns.len());
        for (idx, col) in columns.iter().enumerate() {
            let value = match *col.type_() {
                PgType::INT8 => row
                    .try_get::<_, Option<i64>>(idx)?
                    .map_or(DbVal::Null, DbVal::Int),
                PgType::INT4 => row
                    .try_get::<_, Option<i32>>(idx)?
                    .map_or(DbVal::Null, |v| DbVal::Int(i64::from(v))),
                PgType::INT2 => row
                    .try_get::<_, Option<i16>>(idx)?
                    .map_or(DbVal::Null, |v| DbVal::Int(i64::from(v))),
                PgType::FLOAT8 => row
                    .try_get::<_, Option<f64>>(idx)?
                    .map_or(DbVal::Null, DbVal::Real),
                PgType::FLOAT4 => row
                    .try_get::<_, Option<f32>>(idx)?
                    .map_or(DbVal::Null, |v| DbVal::Real(f64::from(v))),
                PgType::BOOL => row
                    .try_get::<_, Option<bool>>(idx)?
                    .map_or(DbVal::Null, |v| DbVal::Int(i64::from(v))),
                PgType::TEXT | PgType::VARCHAR | PgType::BPCHAR | PgType::NAME => row
                    .try_get::<_, Option<String>>(idx)?
                    .map_or(DbVal::Null, DbVal::Text),
                ref other => {
                    return Err(DbError::Message(format!(
                        "column {idx} ({}) has unsupported postgres type {other}",
                        col.name()
                    )));
                }
            };
            cols.push(value);
        }
        Ok(Self { cols })
    }

    fn col(&self, idx: usize) -> Result<&DbVal, DbError> {
        self.cols.get(idx).ok_or_else(|| {
            DbError::Message(format!(
                "column index {idx} out of bounds (row has {} columns)",
                self.cols.len()
            ))
        })
    }

    pub fn get_string(&self, idx: usize) -> Result<String, DbError> {
        match self.col(idx)? {
            DbVal::Text(v) => Ok(v.clone()),
            other => Err(DbError::Message(format!(
                "expected text in column {idx}, got {}",
                other.type_name()
            ))),
        }
    }

    pub fn get_opt_string(&self, idx: usize) -> Result<Option<String>, DbError> {
        match self.col(idx)? {
            DbVal::Null => Ok(None),
            DbVal::Text(v) => Ok(Some(v.clone())),
            other => Err(DbError::Message(format!(
                "expected nullable text in column {idx}, got {}",
                other.type_name()
            ))),
        }
    }

    pub fn get_i64(&self, idx: usize) -> Result<i64, DbError> {
        match self.col(idx)? {
            DbVal::Int(v) => Ok(*v),
            other => Err(DbError::Message(format!(
                "expected integer in column {idx}, got {}",
                other.type_name()
            ))),
        }
    }

    pub fn get_opt_i64(&self, idx: usize) -> Result<Option<i64>, DbError> {
        match self.col(idx)? {
            DbVal::Null => Ok(None),
            DbVal::Int(v) => Ok(Some(*v)),
            other => Err(DbError::Message(format!(
                "expected nullable integer in column {idx}, got {}",
                other.type_name()
            ))),
        }
    }

    pub fn get_f64(&self, idx: usize) -> Result<f64, DbError> {
        match self.col(idx)? {
            DbVal::Real(v) => Ok(*v),
            DbVal::Int(v) => Ok(*v as f64),
            other => Err(DbError::Message(format!(
                "expected real in column {idx}, got {}",
                other.type_name()
            ))),
        }
    }

    pub fn get_opt_f64(&self, idx: usize) -> Result<Option<f64>, DbError> {
        match self.col(idx)? {
            DbVal::Null => Ok(None),
            DbVal::Real(v) => Ok(Some(*v)),
            DbVal::Int(v) => Ok(Some(*v as f64)),
            other => Err(DbError::Message(format!(
                "expected nullable real in column {idx}, got {}",
                other.type_name()
            ))),
        }
    }

    pub fn get_bool(&self, idx: usize) -> Result<bool, DbError> {
        match self.col(idx)? {
            DbVal::Int(v) => Ok(*v != 0),
            other => Err(DbError::Message(format!(
                "expected boolean integer in column {idx}, got {}",
                other.type_name()
            ))),
        }
    }
}

/// Active database connection for `infinite-monkeys`.
pub enum Db {
    Sqlite(Connection),
    Postgres(RefCell<PgClient>),
}

impl Db {
    #[allow(dead_code)]
    pub fn open_sqlite(path: &Path) -> Result<Db, DbError> {
        Ok(Db::Sqlite(Connection::open(path)?))
    }

    #[cfg(test)]
    pub fn open_sqlite_in_memory() -> Result<Db, DbError> {
        Ok(Db::Sqlite(Connection::open_in_memory()?))
    }

    pub fn open_postgres(url: &str) -> Result<Db, DbError> {
        let client = PgClient::connect(url, NoTls)?;
        Ok(Db::Postgres(RefCell::new(client)))
    }

    #[allow(dead_code)]
    pub fn is_postgres(&self) -> bool {
        matches!(self, Db::Postgres(_))
    }

    pub fn execute(&self, sql: &str, params: &[DbVal]) -> Result<usize, DbError> {
        match self {
            Db::Sqlite(conn) => Ok(conn.execute(sql, params_from_iter(params.iter()))?),
            Db::Postgres(client) => {
                let rewritten = rewrite_placeholders(sql);
                let refs: Vec<&(dyn PgToSql + Sync)> =
                    params.iter().map(|v| v as &(dyn PgToSql + Sync)).collect();
                let changed = client.borrow_mut().execute(rewritten.as_str(), &refs)?;
                usize::try_from(changed).map_err(|_| {
                    DbError::Message(format!("affected row count {changed} overflows usize"))
                })
            }
        }
    }

    pub fn execute_batch(&self, sql: &str) -> Result<(), DbError> {
        match self {
            Db::Sqlite(conn) => Ok(conn.execute_batch(sql)?),
            Db::Postgres(client) => Ok(client.borrow_mut().batch_execute(sql)?),
        }
    }

    pub fn query_row<T>(
        &self,
        sql: &str,
        params: &[DbVal],
        f: impl FnOnce(&DbRow) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        match self {
            Db::Sqlite(conn) => {
                let mut stmt = conn.prepare(sql)?;
                let mut rows = stmt.query(params_from_iter(params.iter()))?;
                match rows.next()? {
                    Some(row) => {
                        let decoded = DbRow::from_sqlite(row)?;
                        f(&decoded)
                    }
                    None => Err(DbError::Sqlite(rusqlite::Error::QueryReturnedNoRows)),
                }
            }
            Db::Postgres(client) => {
                let rewritten = rewrite_placeholders(sql);
                let refs: Vec<&(dyn PgToSql + Sync)> =
                    params.iter().map(|v| v as &(dyn PgToSql + Sync)).collect();
                let row = client.borrow_mut().query_one(rewritten.as_str(), &refs)?;
                let decoded = DbRow::from_postgres(&row)?;
                f(&decoded)
            }
        }
    }

    pub fn query_opt<T>(
        &self,
        sql: &str,
        params: &[DbVal],
        f: impl FnOnce(&DbRow) -> Result<T, DbError>,
    ) -> Result<Option<T>, DbError> {
        match self {
            Db::Sqlite(conn) => {
                let mut stmt = conn.prepare(sql)?;
                let mut rows = stmt.query(params_from_iter(params.iter()))?;
                match rows.next()? {
                    Some(row) => {
                        let decoded = DbRow::from_sqlite(row)?;
                        f(&decoded).map(Some)
                    }
                    None => Ok(None),
                }
            }
            Db::Postgres(client) => {
                let rewritten = rewrite_placeholders(sql);
                let refs: Vec<&(dyn PgToSql + Sync)> =
                    params.iter().map(|v| v as &(dyn PgToSql + Sync)).collect();
                match client.borrow_mut().query_opt(rewritten.as_str(), &refs)? {
                    Some(row) => {
                        let decoded = DbRow::from_postgres(&row)?;
                        f(&decoded).map(Some)
                    }
                    None => Ok(None),
                }
            }
        }
    }

    pub fn query_all<T>(
        &self,
        sql: &str,
        params: &[DbVal],
        mut f: impl FnMut(&DbRow) -> Result<T, DbError>,
    ) -> Result<Vec<T>, DbError> {
        match self {
            Db::Sqlite(conn) => {
                let mut stmt = conn.prepare(sql)?;
                let mut rows = stmt.query(params_from_iter(params.iter()))?;
                let mut out = Vec::new();
                while let Some(row) = rows.next()? {
                    let decoded = DbRow::from_sqlite(row)?;
                    out.push(f(&decoded)?);
                }
                Ok(out)
            }
            Db::Postgres(client) => {
                let rewritten = rewrite_placeholders(sql);
                let refs: Vec<&(dyn PgToSql + Sync)> =
                    params.iter().map(|v| v as &(dyn PgToSql + Sync)).collect();
                let rows = client.borrow_mut().query(rewritten.as_str(), &refs)?;
                let mut out = Vec::with_capacity(rows.len());
                for row in &rows {
                    let decoded = DbRow::from_postgres(row)?;
                    out.push(f(&decoded)?);
                }
                Ok(out)
            }
        }
    }

    /// Runs `f` inside a transaction, using savepoints so nested calls roll back independently.
    pub fn with_transaction<T, E: From<DbError>>(
        &self,
        f: impl FnOnce(&Db) -> Result<T, E>,
    ) -> Result<T, E> {
        match self {
            Db::Sqlite(conn) => {
                let sp = next_savepoint();
                conn.execute_batch(&format!("SAVEPOINT {sp}"))
                    .map_err(DbError::from)?;
                match f(self) {
                    Ok(val) => {
                        conn.execute_batch(&format!("RELEASE SAVEPOINT {sp}"))
                            .map_err(DbError::from)?;
                        Ok(val)
                    }
                    Err(err) => {
                        let _ = conn.execute_batch(&format!(
                            "ROLLBACK TO SAVEPOINT {sp}; RELEASE SAVEPOINT {sp}"
                        ));
                        Err(err)
                    }
                }
            }
            Db::Postgres(client) => {
                let depth = PG_TX_DEPTH.with(Cell::get);
                if depth == 0 {
                    client
                        .borrow_mut()
                        .batch_execute("BEGIN")
                        .map_err(DbError::from)?;
                    let guard = PgDepthGuard::new(depth);
                    let result = f(self);
                    drop(guard);
                    match result {
                        Ok(val) => {
                            client
                                .borrow_mut()
                                .batch_execute("COMMIT")
                                .map_err(DbError::from)?;
                            Ok(val)
                        }
                        Err(err) => {
                            let _ = client.borrow_mut().batch_execute("ROLLBACK");
                            Err(err)
                        }
                    }
                } else {
                    let sp = next_savepoint();
                    client
                        .borrow_mut()
                        .batch_execute(&format!("SAVEPOINT {sp}"))
                        .map_err(DbError::from)?;
                    let guard = PgDepthGuard::new(depth);
                    let result = f(self);
                    drop(guard);
                    match result {
                        Ok(val) => {
                            client
                                .borrow_mut()
                                .batch_execute(&format!("RELEASE SAVEPOINT {sp}"))
                                .map_err(DbError::from)?;
                            Ok(val)
                        }
                        Err(err) => {
                            let _ = client.borrow_mut().batch_execute(&format!(
                                "ROLLBACK TO SAVEPOINT {sp}; RELEASE SAVEPOINT {sp}"
                            ));
                            Err(err)
                        }
                    }
                }
            }
        }
    }

    /// Creates all v2 tables and indexes in Postgres if version 2 has not yet been applied, then applies v4 through v18 migrations.
    pub fn migrate_postgres(&self) -> Result<(), DbError> {
        self.execute_batch(POSTGRES_SCHEMA_MIGRATIONS)?;
        self.with_transaction(|tx| {
            let applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(2)],
                |row| row.get_i64(0),
            )?;
            if applied.is_none() {
                tx.execute_batch(POSTGRES_V2_SCHEMA)?;
                tx.execute_batch(crate::store::AGENT_TYPES_TABLE_AND_SEED_SQL)?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(2)],
                )?;
            }
            let v4_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(4)],
                |row| row.get_i64(0),
            )?;
            if v4_applied.is_none() {
                tx.execute_batch(
                    "ALTER TABLE workflow_edges ADD COLUMN IF NOT EXISTS max_traversals BIGINT;
                     ALTER TABLE runs ADD COLUMN IF NOT EXISTS via_edge_id TEXT;",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(4)],
                )?;
            }
            let v5_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(5)],
                |row| row.get_i64(0),
            )?;
            if v5_applied.is_none() {
                tx.execute_batch(
                    "ALTER TABLE schedules ADD COLUMN IF NOT EXISTS workflow_id TEXT REFERENCES workflows(id) ON DELETE SET NULL;
                     ALTER TABLE schedules ADD COLUMN IF NOT EXISTS event_kind TEXT;
                     ALTER TABLE schedules ADD COLUMN IF NOT EXISTS mention_filter TEXT;
                     CREATE TABLE IF NOT EXISTS webhooks (
                         id TEXT PRIMARY KEY,
                         name TEXT NOT NULL,
                         enabled BIGINT NOT NULL DEFAULT 1,
                         source TEXT NOT NULL DEFAULT 'generic',
                         signing_secret TEXT NOT NULL,
                         project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
                         label_filter TEXT,
                         workflow_id TEXT REFERENCES workflows(id) ON DELETE SET NULL,
                         agent_name TEXT,
                         prompt_template TEXT NOT NULL DEFAULT '',
                         created_by TEXT NOT NULL,
                         created_at BIGINT NOT NULL,
                         updated_at BIGINT NOT NULL
                     );",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(5)],
                )?;
            }
            let v6_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(6)],
                |row| row.get_i64(0),
            )?;
            if v6_applied.is_none() {
                tx.execute_batch(
                    "ALTER TABLE workflow_steps ADD COLUMN IF NOT EXISTS step_kind TEXT NOT NULL DEFAULT 'agent';",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(6)],
                )?;
            }
            let v7_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(7)],
                |row| row.get_i64(0),
            )?;
            if v7_applied.is_none() {
                tx.execute_batch(
                    "ALTER TABLE projects ADD COLUMN IF NOT EXISTS archived_at BIGINT;
                     ALTER TABLE issues ADD COLUMN IF NOT EXISTS archived_at BIGINT;",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(7)],
                )?;
            }
            let v8_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(8)],
                |row| row.get_i64(0),
            )?;
            if v8_applied.is_none() {
                tx.execute_batch(
                    "ALTER TABLE workflow_steps ADD COLUMN IF NOT EXISTS check_kind TEXT;",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(8)],
                )?;
            }
            let v9_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(9)],
                |row| row.get_i64(0),
            )?;
            if v9_applied.is_none() {
                tx.execute_batch(
                    "ALTER TABLE projects ADD COLUMN IF NOT EXISTS repo TEXT;
                     ALTER TABLE projects ADD COLUMN IF NOT EXISTS default_branch TEXT NOT NULL DEFAULT 'main';",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(9)],
                )?;
            }
            let v10_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(10)],
                |row| row.get_i64(0),
            )?;
            if v10_applied.is_none() {
                tx.execute_batch(
                    "ALTER TABLE workflow_steps ADD COLUMN IF NOT EXISTS sub_workflow_id TEXT REFERENCES workflows(id) ON DELETE SET NULL;
                     ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS parent_workflow_run_id TEXT REFERENCES workflow_runs(id) ON DELETE SET NULL;",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(10)],
                )?;
            }
            let v11_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(11)],
                |row| row.get_i64(0),
            )?;
            if v11_applied.is_none() {
                tx.execute_batch(
                    "ALTER TABLE projects ADD COLUMN IF NOT EXISTS spec_version BIGINT NOT NULL DEFAULT 1;
                     ALTER TABLE projects ADD COLUMN IF NOT EXISTS review_agent TEXT;
                     CREATE TABLE IF NOT EXISTS project_spec_revisions (
                         project_id TEXT NOT NULL,
                         version BIGINT NOT NULL,
                         spec TEXT NOT NULL,
                         actor TEXT NOT NULL,
                         created_at BIGINT NOT NULL,
                         PRIMARY KEY (project_id, version)
                     );
                     CREATE TABLE IF NOT EXISTS spec_comments (
                         id TEXT PRIMARY KEY,
                         project_id TEXT NOT NULL,
                         spec_version BIGINT NOT NULL,
                         heading TEXT,
                         quote TEXT,
                         line_start BIGINT,
                         body TEXT NOT NULL,
                         author TEXT NOT NULL,
                         status TEXT NOT NULL DEFAULT 'open',
                         resolution_note TEXT,
                         created_at BIGINT NOT NULL,
                         resolved_at BIGINT,
                         resolved_by TEXT
                     );
                     INSERT INTO project_spec_revisions (project_id, version, spec, actor, created_at)
                     SELECT id, 1, spec, created_by, created_at FROM projects
                     ON CONFLICT (project_id, version) DO NOTHING;",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(11)],
                )?;
            }
            let v12_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(12)],
                |row| row.get_i64(0),
            )?;
            if v12_applied.is_none() {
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
                         is_default_review BIGINT NOT NULL DEFAULT 0,
                         created_at BIGINT NOT NULL,
                         updated_at BIGINT NOT NULL
                     );",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(12)],
                )?;
            }
            let v13_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(13)],
                |row| row.get_i64(0),
            )?;
            if v13_applied.is_none() {
                tx.execute_batch(crate::store::AGENT_TYPES_TABLE_AND_SEED_SQL)?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(13)],
                )?;
            }
            let v14_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(14)],
                |row| row.get_i64(0),
            )?;
            if v14_applied.is_none() {
                tx.execute_batch(
                    "ALTER TABLE projects ADD COLUMN IF NOT EXISTS build_agent TEXT;
                     ALTER TABLE agent_profiles ADD COLUMN IF NOT EXISTS default_roles_json TEXT NOT NULL DEFAULT '[]';
                     UPDATE agent_profiles
                     SET default_roles_json = '[\"plan_review\"]'
                     WHERE is_default_review = 1 AND default_roles_json = '[]';",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(14)],
                )?;
            }
            let v15_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(15)],
                |row| row.get_i64(0),
            )?;
            if v15_applied.is_none() {
                tx.execute_batch(
                    "ALTER TABLE projects ADD COLUMN IF NOT EXISTS auto_advance BIGINT NOT NULL DEFAULT 0;",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(15)],
                )?;
            }
            let v16_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(16)],
                |row| row.get_i64(0),
            )?;
            if v16_applied.is_none() {
                tx.execute_batch(
                    "ALTER TABLE agent_types ADD COLUMN IF NOT EXISTS print_prompt_flag TEXT;
                     UPDATE agent_types
                     SET print_prompt_flag = '-p'
                     WHERE print_prompt_flag IS NULL
                       AND id IN ('claude', 'agy', 'pi', 'omp', 'cursor-agent');",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(16)],
                )?;
            }
            let v17_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(17)],
                |row| row.get_i64(0),
            )?;
            if v17_applied.is_none() {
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
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(17)],
                )?;
            }
            let v18_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(18)],
                |row| row.get_i64(0),
            )?;
            if v18_applied.is_none() {
                tx.execute_batch(
                    "ALTER TABLE milestones ADD COLUMN IF NOT EXISTS branch TEXT;
                     ALTER TABLE milestones ADD COLUMN IF NOT EXISTS pr_url TEXT;
                     ALTER TABLE milestones ADD COLUMN IF NOT EXISTS integration_status TEXT NOT NULL DEFAULT 'open';",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(18)],
                )?;
            }
            let v19_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(19)],
                |row| row.get_i64(0),
            )?;
            if v19_applied.is_none() {
                tx.execute_batch(
                    "ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS milestone_id TEXT REFERENCES milestones(id) ON DELETE SET NULL;
                     ALTER TABLE runs ADD COLUMN IF NOT EXISTS milestone_id TEXT REFERENCES milestones(id) ON DELETE SET NULL;",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(19)],
                )?;
            }
            let v20_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(20)],
                |row| row.get_i64(0),
            )?;
            if v20_applied.is_none() {
                tx.execute_batch(
                    "ALTER TABLE workflows ADD COLUMN IF NOT EXISTS version BIGINT NOT NULL DEFAULT 1;
                     ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS workflow_version BIGINT NOT NULL DEFAULT 1;
                     CREATE TABLE IF NOT EXISTS workflow_revisions (
                         id TEXT PRIMARY KEY,
                         workflow_id TEXT NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
                         version BIGINT NOT NULL,
                         snapshot_json TEXT NOT NULL,
                         created_by TEXT NOT NULL,
                         created_at BIGINT NOT NULL,
                         UNIQUE (workflow_id, version)
                     );",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(20)],
                )?;
            }
            let v21_applied = tx.query_opt(
                "SELECT version FROM schema_migrations WHERE version = ?1",
                &[DbVal::Int(21)],
                |row| row.get_i64(0),
            )?;
            if v21_applied.is_none() {
                tx.execute_batch(
                    "ALTER TABLE agent_types ADD COLUMN IF NOT EXISTS acp_args_json TEXT NOT NULL DEFAULT '[]';
                     UPDATE agent_types SET acp_args_json = '[\"--mode=acp\"]' WHERE id = 'omp' AND acp_args_json = '[]';
                     UPDATE agent_types SET acp_args_json = '[\"acp\"]' WHERE id = 'agy' AND acp_args_json = '[]';",
                )?;
                tx.execute(
                    "INSERT INTO schema_migrations (version) VALUES (?1) ON CONFLICT (version) DO NOTHING",
                    &[DbVal::Int(21)],
                )?;
            }
            Ok::<(), DbError>(())
        })
    }
}

struct PgDepthGuard {
    prev: usize,
}

impl PgDepthGuard {
    fn new(prev: usize) -> Self {
        PG_TX_DEPTH.with(|depth| depth.set(prev + 1));
        Self { prev }
    }
}

impl Drop for PgDepthGuard {
    fn drop(&mut self) {
        PG_TX_DEPTH.with(|depth| depth.set(self.prev));
    }
}

fn next_savepoint() -> String {
    let id = NEXT_TX_ID.fetch_add(1, Ordering::Relaxed);
    format!("monkeys_tx_{id}")
}

/// Rewrites SQLite numbered placeholders (`?1`, `?2`, ...) to Postgres syntax (`$1`, `$2`, ...), leaving single-quoted
/// string literals (including escaped `''`) and `--` line comments untouched.
pub(crate) fn rewrite_placeholders(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'\'' => {
                out.push('\'');
                i += 1;
                while i < bytes.len() {
                    let ch = sql[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                    if ch == '\'' {
                        if i < bytes.len() && bytes[i] == b'\'' {
                            out.push('\'');
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            b'-' if i + 1 < bytes.len() && bytes[i + 1] == b'-' => {
                out.push_str("--");
                i += 2;
                while i < bytes.len() {
                    let ch = sql[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                    if ch == '\n' {
                        break;
                    }
                }
            }
            b'?' if i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() => {
                out.push('$');
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    out.push(bytes[i] as char);
                    i += 1;
                }
            }
            _ => {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrite_placeholders_converts_numbered_params_and_skips_literals_and_comments() {
        assert_eq!(
            rewrite_placeholders("SELECT * FROM issues WHERE id = ?1 AND state = ?2"),
            "SELECT * FROM issues WHERE id = $1 AND state = $2"
        );
        assert_eq!(
            rewrite_placeholders("UPDATE t SET a = ?1, b = ?1, c = ?12 WHERE id = ?2"),
            "UPDATE t SET a = $1, b = $1, c = $12 WHERE id = $2"
        );
        assert_eq!(
            rewrite_placeholders("INSERT INTO t (a, b) VALUES ('keep ?1 and ''?2''', ?1)"),
            "INSERT INTO t (a, b) VALUES ('keep ?1 and ''?2''', $1)"
        );
        assert_eq!(
            rewrite_placeholders("SELECT ?1 -- comment with ?2 and ?3\nFROM t WHERE x = ?2"),
            "SELECT $1 -- comment with ?2 and ?3\nFROM t WHERE x = $2"
        );
        assert_eq!(
            rewrite_placeholders("SELECT '?' AS q, ?1 AS n"),
            "SELECT '?' AS q, $1 AS n"
        );
    }

    #[test]
    fn sqlite_db_round_trips_queries_transactions_and_unique_violations() {
        let db = Db::open_sqlite_in_memory().unwrap();
        assert!(!db.is_postgres());

        db.execute_batch(
            "CREATE TABLE items (
                id TEXT PRIMARY KEY,
                count INTEGER NOT NULL,
                score REAL,
                flag INTEGER NOT NULL,
                note TEXT
            );",
        )
        .unwrap();

        let inserted = db
            .execute(
                "INSERT INTO items (id, count, score, flag, note) VALUES (?1, ?2, ?3, ?4, ?5)",
                &[
                    "a".into(),
                    DbVal::from(42_i32),
                    DbVal::from(3.5_f64),
                    DbVal::from(true),
                    DbVal::from(Some("hello")),
                ],
            )
            .unwrap();
        assert_eq!(inserted, 1);

        db.execute(
            "INSERT INTO items (id, count, score, flag, note) VALUES (?1, ?2, ?3, ?4, ?5)",
            &[
                DbVal::from("b"),
                DbVal::from(0_i64),
                DbVal::from(None::<f64>),
                DbVal::from(false),
                DbVal::from(None::<&str>),
            ],
        )
        .unwrap();

        let row = db
            .query_row(
                "SELECT id, count, score, flag, note FROM items WHERE id = ?1",
                &["a".into()],
                |r| {
                    Ok((
                        r.get_string(0)?,
                        r.get_i64(1)?,
                        r.get_f64(2)?,
                        r.get_bool(3)?,
                        r.get_opt_string(4)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            row,
            ("a".to_string(), 42, 3.5, true, Some("hello".to_string()))
        );

        let opt_missing = db
            .query_opt(
                "SELECT id FROM items WHERE id = ?1",
                &["missing".into()],
                |r| r.get_string(0),
            )
            .unwrap();
        assert_eq!(opt_missing, None);

        let opt_b = db
            .query_opt(
                "SELECT score, note, flag FROM items WHERE id = ?1",
                &["b".into()],
                |r| Ok((r.get_opt_f64(0)?, r.get_opt_string(1)?, r.get_bool(2)?)),
            )
            .unwrap();
        assert_eq!(opt_b, Some((None, None, false)));

        let all = db
            .query_all("SELECT id FROM items ORDER BY id", &[], |r| r.get_string(0))
            .unwrap();
        assert_eq!(all, vec!["a".to_string(), "b".to_string()]);

        // Duplicate primary key reports a unique violation.
        let dup_err = db
            .execute(
                "INSERT INTO items (id, count, score, flag, note) VALUES (?1, ?2, ?3, ?4, ?5)",
                &[
                    "a".into(),
                    1_i64.into(),
                    DbVal::Null,
                    false.into(),
                    DbVal::Null,
                ],
            )
            .unwrap_err();
        assert!(dup_err.is_unique_violation());
        assert!(!dup_err.is_foreign_key_violation());

        // Rolled-back transaction discards writes.
        let rollback: Result<(), DbError> = db.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO items (id, count, score, flag, note) VALUES (?1, ?2, ?3, ?4, ?5)",
                &[
                    "rolled".into(),
                    1_i64.into(),
                    DbVal::Null,
                    false.into(),
                    DbVal::Null,
                ],
            )?;
            Err(DbError::Message("abort".to_string()))
        });
        assert!(rollback.is_err());
        assert_eq!(
            db.query_opt(
                "SELECT id FROM items WHERE id = ?1",
                &["rolled".into()],
                |r| r.get_string(0)
            )
            .unwrap(),
            None
        );

        // Committed nested transaction persists both outer and inner writes.
        db.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO items (id, count, score, flag, note) VALUES (?1, ?2, ?3, ?4, ?5)",
                &[
                    "outer".into(),
                    1_i64.into(),
                    DbVal::Null,
                    true.into(),
                    DbVal::Null,
                ],
            )?;
            tx.with_transaction(|inner| {
                inner.execute(
                    "INSERT INTO items (id, count, score, flag, note) VALUES (?1, ?2, ?3, ?4, ?5)",
                    &[
                        "inner".into(),
                        2_i64.into(),
                        DbVal::Null,
                        true.into(),
                        DbVal::Null,
                    ],
                )?;
                Ok::<(), DbError>(())
            })?;
            Ok::<(), DbError>(())
        })
        .unwrap();

        let all = db
            .query_all("SELECT id FROM items ORDER BY id", &[], |r| r.get_string(0))
            .unwrap();
        assert_eq!(
            all,
            vec![
                "a".to_string(),
                "b".to_string(),
                "inner".to_string(),
                "outer".to_string()
            ]
        );
    }
}
