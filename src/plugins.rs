//! Out-of-process executable plugin discovery and hardened invocation.
//!
//! Each plugin lives in its own subdirectory under `--plugins-dir` / `MONKEYS_PLUGINS_DIR`
//! and declares a `plugin.json` manifest (see `docs/adr/0002-spec-review-and-plugins.md`,
//! Section 5). Plugins run directly via `std::process::Command` with a cleared environment,
//! canonicalized executable path containment, bounded stdout/stderr capture, and timeout
//! handling that never hangs on surviving grandchild pipe descriptors.

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Default execution timeout for a plugin invocation, in seconds.
pub const DEFAULT_TIMEOUT_SECS: u64 = 300;

/// Maximum number of bytes captured from a plugin's `stdout`.
pub const MAX_STDOUT_BYTES: usize = 4 * 1024 * 1024;

/// Maximum number of bytes captured from a plugin's `stderr`.
pub const MAX_STDERR_BYTES: usize = 64 * 1024;

/// How long to wait for `stdout`/`stderr` reader threads after a plugin exits or is killed.
const READER_RECV_TIMEOUT: Duration = Duration::from_secs(2);

/// Poll interval while waiting for a child process to exit or time out.
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Maximum characters included in `InvalidOutput` stdout previews.
const STDOUT_PREVIEW_CHARS: usize = 512;

/// Minimal OS environment variables forwarded from the parent process when present.
const MINIMAL_ENV_VARS: &[&str] = &["PATH", "HOME", "TMPDIR", "LANG"];

/// Exact environment variable names forbidden in `env_passthrough`.
const DENIED_ENV_VARS: &[&str] = &[
    "MONKEYS_DATABASE_URL",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "BASH_ENV",
    "ENV",
];

/// Environment variable prefixes forbidden in `env_passthrough`.
const DENIED_ENV_PREFIXES: &[&str] = &["MONKEYS_OIDC_", "MONKEYS_GITHUB_APP_", "DYLD_"];

/// Manifest loaded from `<plugin_dir>/plugin.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub command: Vec<String>,
    #[serde(default)]
    pub hooks: Vec<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub env_passthrough: Vec<String>,
}

impl PluginManifest {
    /// Returns the effective invocation timeout for this plugin.
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS))
    }
}

/// Public, safe metadata exposed by `GET /plugins` (never paths or env vars).
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginInfo {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub hooks: Vec<String>,
}

#[cfg(test)]
impl From<&PluginManifest> for PluginInfo {
    fn from(manifest: &PluginManifest) -> Self {
        Self {
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            description: manifest.description.clone(),
            hooks: manifest.hooks.clone(),
        }
    }
}

#[cfg(test)]
impl From<&LoadedPlugin> for PluginInfo {
    fn from(plugin: &LoadedPlugin) -> Self {
        Self::from(&plugin.manifest)
    }
}

/// A validated plugin discovered from disk with canonicalized paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedPlugin {
    pub manifest: PluginManifest,
    pub dir: PathBuf,
    pub executable: PathBuf,
}

impl LoadedPlugin {
    #[cfg(test)]
    /// Returns the safe public metadata for this plugin.
    pub fn info(&self) -> PluginInfo {
        PluginInfo::from(self)
    }
}

/// Completion status returned by a plugin on `stdout`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginResultStatus {
    Done,
    Accepted,
}

/// Spec comment resolution emitted by a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedCommentInput {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_note: Option<String>,
}

/// Structured JSON output expected on a plugin's `stdout`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginResult {
    pub status: PluginResultStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_spec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_comments: Option<Vec<ResolvedCommentInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Outcome of a successful plugin invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginOutcome {
    pub exit_code: Option<i32>,
    pub result: PluginResult,
    pub stderr: String,
}

/// Errors produced during plugin discovery or execution.
#[derive(Debug, Error)]
pub enum PluginError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid plugin manifest at {path}: {source}")]
    InvalidManifest {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid plugin id '{id}' in {path}: must match [a-zA-Z0-9_-]+")]
    InvalidPluginId { id: String, path: PathBuf },
    #[error("duplicate plugin id '{id}'")]
    DuplicatePluginId { id: String },
    #[error("plugin '{id}' has an empty command array")]
    EmptyCommand { id: String },
    #[error("plugin '{id}' executable '{command}' escapes plugin directory {dir}")]
    ExecutableEscapesDir {
        id: String,
        command: String,
        dir: PathBuf,
    },
    #[error("plugin '{id}' executable at {path} is not executable")]
    NotExecutable { id: String, path: PathBuf },
    #[error("plugin '{id}' requests denied env var '{var}' in env_passthrough")]
    DeniedEnvVar { id: String, var: String },
    #[error("failed to serialize payload for plugin: {source}")]
    SerializePayload {
        #[source]
        source: serde_json::Error,
    },
    #[error("failed to spawn plugin '{id}': {source}")]
    SpawnFailed {
        id: String,
        #[source]
        source: std::io::Error,
    },
    #[error("plugin '{id}' timed out after {timeout_secs}s")]
    Timeout { id: String, timeout_secs: u64 },
    #[error("plugin '{id}' exited with status {exit_code:?}: {stderr}")]
    NonZeroExit {
        id: String,
        exit_code: Option<i32>,
        stderr: String,
    },
    #[error("plugin '{id}' produced no JSON output on stdout (stderr: {stderr})")]
    MissingOutput { id: String, stderr: String },
    #[error("plugin '{id}' produced invalid JSON on stdout: {source} (preview: {stdout_preview})")]
    InvalidOutput {
        id: String,
        #[source]
        source: serde_json::Error,
        stdout_preview: String,
    },
}

/// Returns `true` if `id` is non-empty and contains only `[a-zA-Z0-9_-]`.
fn is_valid_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Returns `true` if `var` is forbidden from being passed through to a plugin.
pub fn is_denied_env_var(var: &str) -> bool {
    let upper = var.to_ascii_uppercase();
    DENIED_ENV_VARS.iter().any(|&denied| upper == denied)
        || DENIED_ENV_PREFIXES
            .iter()
            .any(|&prefix| upper.starts_with(prefix))
}

/// Discovers and validates all plugins inside `plugins_dir`.
///
/// Each direct subdirectory containing a `plugin.json` is validated for:
/// - a valid, unique `id` matching `[a-zA-Z0-9_-]+`,
/// - no denied entries in `env_passthrough`,
/// - a non-empty `command` whose `command[0]` canonicalizes inside the canonicalized plugin directory,
/// - and on Unix, at least one executable permission bit (`0o111`).
pub fn discover_plugins(plugins_dir: &Path) -> Result<Vec<LoadedPlugin>, PluginError> {
    let canonical_root = fs::canonicalize(plugins_dir).map_err(|source| PluginError::Io {
        path: plugins_dir.to_path_buf(),
        source,
    })?;

    let read_dir = fs::read_dir(&canonical_root).map_err(|source| PluginError::Io {
        path: canonical_root.clone(),
        source,
    })?;

    let mut plugins = Vec::new();
    let mut seen_ids = HashSet::new();

    for entry in read_dir {
        let entry = entry.map_err(|source| PluginError::Io {
            path: canonical_root.clone(),
            source,
        })?;
        let raw_dir = entry.path();
        if !raw_dir.is_dir() {
            continue;
        }

        let canonical_dir = fs::canonicalize(&raw_dir).map_err(|source| PluginError::Io {
            path: raw_dir.clone(),
            source,
        })?;
        let manifest_path = canonical_dir.join("plugin.json");
        if !manifest_path.is_file() {
            continue;
        }

        let manifest_bytes = fs::read(&manifest_path).map_err(|source| PluginError::Io {
            path: manifest_path.clone(),
            source,
        })?;
        let manifest: PluginManifest =
            serde_json::from_slice(&manifest_bytes).map_err(|source| {
                PluginError::InvalidManifest {
                    path: manifest_path.clone(),
                    source,
                }
            })?;

        if !is_valid_plugin_id(&manifest.id) {
            return Err(PluginError::InvalidPluginId {
                id: manifest.id,
                path: manifest_path,
            });
        }

        if !seen_ids.insert(manifest.id.clone()) {
            return Err(PluginError::DuplicatePluginId { id: manifest.id });
        }

        for var in &manifest.env_passthrough {
            if is_denied_env_var(var) {
                return Err(PluginError::DeniedEnvVar {
                    id: manifest.id,
                    var: var.clone(),
                });
            }
        }

        let command0 = manifest
            .command
            .first()
            .ok_or_else(|| PluginError::EmptyCommand {
                id: manifest.id.clone(),
            })?;

        let candidate_exe = canonical_dir.join(command0);
        let canonical_exe = fs::canonicalize(&candidate_exe).map_err(|source| {
            // If canonicalization fails because of traversal or missing target outside dir,
            // surface Io with the resolved candidate path.
            PluginError::Io {
                path: candidate_exe,
                source,
            }
        })?;

        if !canonical_exe.starts_with(&canonical_dir) {
            return Err(PluginError::ExecutableEscapesDir {
                id: manifest.id,
                command: command0.clone(),
                dir: canonical_dir,
            });
        }

        let metadata = fs::metadata(&canonical_exe).map_err(|source| PluginError::Io {
            path: canonical_exe.clone(),
            source,
        })?;
        if !metadata.is_file() {
            return Err(PluginError::NotExecutable {
                id: manifest.id,
                path: canonical_exe,
            });
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o111 == 0 {
                return Err(PluginError::NotExecutable {
                    id: manifest.id,
                    path: canonical_exe,
                });
            }
        }

        plugins.push(LoadedPlugin {
            manifest,
            dir: canonical_dir,
            executable: canonical_exe,
        });
    }

    plugins.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    Ok(plugins)
}

/// Invokes `plugin` directly without a shell, passing `payload` as JSON on `stdin`
/// and parsing `PluginResult` from `stdout`.
pub fn invoke_plugin(
    plugin: &LoadedPlugin,
    hook: &str,
    payload: &Value,
    context_env: &[(&str, &str)],
) -> Result<PluginOutcome, PluginError> {
    let payload_bytes =
        serde_json::to_vec(payload).map_err(|source| PluginError::SerializePayload { source })?;

    let mut cmd = Command::new(&plugin.executable);
    if plugin.manifest.command.len() > 1 {
        cmd.args(&plugin.manifest.command[1..]);
    }
    cmd.current_dir(&plugin.dir)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    for var in MINIMAL_ENV_VARS {
        if let Some(val) = std::env::var_os(var) {
            cmd.env(var, val);
        }
    }

    cmd.env("MONKEYS_HOOK", hook);
    for (key, value) in context_env {
        cmd.env(key, value);
    }

    for var in &plugin.manifest.env_passthrough {
        if is_denied_env_var(var) {
            return Err(PluginError::DeniedEnvVar {
                id: plugin.manifest.id.clone(),
                var: var.clone(),
            });
        }
        if let Some(val) = std::env::var_os(var) {
            cmd.env(var, val);
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = cmd.spawn().map_err(|source| PluginError::SpawnFailed {
        id: plugin.manifest.id.clone(),
        source,
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        thread::spawn(move || {
            let _ = stdin.write_all(&payload_bytes);
            let _ = stdin.flush();
            drop(stdin);
        });
    }

    let (stdout_tx, stdout_rx) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.take(MAX_STDOUT_BYTES as u64).read_to_end(&mut buf);
            let _ = stdout_tx.send(buf);
        });
    } else {
        let _ = stdout_tx.send(Vec::new());
    }

    let (stderr_tx, stderr_rx) = mpsc::channel();
    if let Some(stderr) = child.stderr.take() {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr.take(MAX_STDERR_BYTES as u64).read_to_end(&mut buf);
            let _ = stderr_tx.send(buf);
        });
    } else {
        let _ = stderr_tx.send(Vec::new());
    }

    let timeout = plugin.manifest.timeout();
    let timeout_secs = timeout.as_secs();
    let start = Instant::now();

    let exit_status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    let drain_deadline = Instant::now() + READER_RECV_TIMEOUT;
                    let _ = stdout_rx
                        .recv_timeout(drain_deadline.saturating_duration_since(Instant::now()));
                    let _ = stderr_rx
                        .recv_timeout(drain_deadline.saturating_duration_since(Instant::now()));
                    return Err(PluginError::Timeout {
                        id: plugin.manifest.id.clone(),
                        timeout_secs,
                    });
                }
                thread::sleep(WAIT_POLL_INTERVAL);
            }
            Err(source) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PluginError::Io {
                    path: plugin.executable.clone(),
                    source,
                });
            }
        }
    };

    let stdout_bytes = stdout_rx
        .recv_timeout(READER_RECV_TIMEOUT)
        .unwrap_or_default();
    let stderr_bytes = stderr_rx
        .recv_timeout(READER_RECV_TIMEOUT)
        .unwrap_or_default();
    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();

    if !exit_status.success() {
        return Err(PluginError::NonZeroExit {
            id: plugin.manifest.id.clone(),
            exit_code: exit_status.code(),
            stderr,
        });
    }

    if stdout_bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Err(PluginError::MissingOutput {
            id: plugin.manifest.id.clone(),
            stderr,
        });
    }

    let result: PluginResult =
        serde_json::from_slice(&stdout_bytes).map_err(|source| PluginError::InvalidOutput {
            id: plugin.manifest.id.clone(),
            source,
            stdout_preview: preview_utf8(&stdout_bytes, STDOUT_PREVIEW_CHARS),
        })?;

    Ok(PluginOutcome {
        exit_code: exit_status.code(),
        result,
        stderr,
    })
}

fn preview_utf8(bytes: &[u8], max_chars: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut chars = text.chars();
    let preview: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{preview}...")
    } else {
        preview
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "monkeys-plugins-test-{}-{}",
                label,
                uuid::Uuid::new_v4()
            ));
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_file(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(path, contents).expect("write file");
    }

    #[cfg(unix)]
    fn make_executable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(path).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).expect("set_permissions");
    }

    fn write_plugin(
        root: &Path,
        subdir: &str,
        manifest: &Value,
        script_name: &str,
        script_body: &str,
        executable: bool,
    ) -> PathBuf {
        let dir = root.join(subdir);
        fs::create_dir_all(&dir).expect("create plugin dir");
        write_file(
            &dir.join("plugin.json"),
            &serde_json::to_string_pretty(manifest).expect("serialize manifest"),
        );
        let script_path = dir.join(script_name);
        write_file(&script_path, script_body);
        #[cfg(unix)]
        if executable {
            make_executable(&script_path);
        }
        dir
    }

    #[cfg(unix)]
    #[test]
    fn discover_valid_plugin_and_info_hides_paths_and_env() {
        let root = TempDir::new("discover-valid");
        write_plugin(
            root.path(),
            "alpha",
            &json!({
                "id": "claude-reviewer",
                "name": "Claude Plan Reviewer",
                "description": "Reviews plan specs",
                "command": ["./run.sh"],
                "hooks": ["plan_review"],
                "timeout_secs": 120,
                "env_passthrough": ["ANTHROPIC_API_KEY"]
            }),
            "run.sh",
            "#!/bin/sh\necho '{\"status\":\"done\"}'\n",
            true,
        );

        let plugins = discover_plugins(root.path()).expect("discover plugins");
        assert_eq!(plugins.len(), 1);
        let p = &plugins[0];
        assert_eq!(p.manifest.id, "claude-reviewer");
        assert_eq!(p.manifest.timeout(), Duration::from_secs(120));
        assert!(p.executable.starts_with(&p.dir));

        let info_json = serde_json::to_value(p.info()).expect("serialize PluginInfo");
        assert_eq!(info_json["id"], "claude-reviewer");
        assert_eq!(info_json["name"], "Claude Plan Reviewer");
        assert_eq!(info_json["description"], "Reviews plan specs");
        assert_eq!(info_json["hooks"], json!(["plan_review"]));
        assert!(info_json.get("dir").is_none());
        assert!(info_json.get("executable").is_none());
        assert!(info_json.get("command").is_none());
        assert!(info_json.get("env_passthrough").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn discover_rejects_path_traversal() {
        let root = TempDir::new("traversal");
        let outside = root.path().join("outside.sh");
        write_file(&outside, "#!/bin/sh\necho '{}'\n");
        make_executable(&outside);

        let plugin_dir = root.path().join("bad");
        fs::create_dir_all(&plugin_dir).expect("create plugin dir");
        write_file(
            &plugin_dir.join("plugin.json"),
            &serde_json::to_string(&json!({
                "id": "bad-traversal",
                "name": "Bad",
                "command": ["../outside.sh"],
                "hooks": ["plan_review"]
            }))
            .expect("serialize"),
        );

        let err = discover_plugins(root.path()).expect_err("must reject traversal");
        assert!(
            matches!(err, PluginError::ExecutableEscapesDir { .. }),
            "unexpected error: {err:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn discover_rejects_non_executable() {
        let root = TempDir::new("non-exec");
        write_plugin(
            root.path(),
            "noexec",
            &json!({
                "id": "no-exec",
                "name": "No Exec",
                "command": ["./run.sh"],
                "hooks": ["plan_review"]
            }),
            "run.sh",
            "#!/bin/sh\necho '{}'\n",
            false,
        );

        let err = discover_plugins(root.path()).expect_err("must reject non-executable");
        assert!(
            matches!(err, PluginError::NotExecutable { .. }),
            "unexpected error: {err:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn discover_rejects_denylisted_env_vars() {
        for var in [
            "MONKEYS_DATABASE_URL",
            "MONKEYS_OIDC_CLIENT_SECRET",
            "MONKEYS_GITHUB_APP_PRIVATE_KEY",
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "DYLD_INSERT_LIBRARIES",
            "DYLD_LIBRARY_PATH",
            "DYLD_FRAMEWORK_PATH",
            "BASH_ENV",
            "ENV",
        ] {
            let root = TempDir::new("denied-env");
            write_plugin(
                root.path(),
                "badenv",
                &json!({
                    "id": "bad-env",
                    "name": "Bad Env",
                    "command": ["./run.sh"],
                    "hooks": ["plan_review"],
                    "env_passthrough": [var]
                }),
                "run.sh",
                "#!/bin/sh\necho '{}'\n",
                true,
            );

            let err = discover_plugins(root.path()).expect_err("must reject denied env var");
            assert!(
                matches!(err, PluginError::DeniedEnvVar { .. }),
                "var {var} produced unexpected error: {err:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn discover_rejects_duplicate_ids_and_invalid_ids() {
        let root = TempDir::new("dup-id");
        write_plugin(
            root.path(),
            "one",
            &json!({
                "id": "same-id",
                "name": "One",
                "command": ["./run.sh"],
                "hooks": ["plan_review"]
            }),
            "run.sh",
            "#!/bin/sh\necho '{}'\n",
            true,
        );
        write_plugin(
            root.path(),
            "two",
            &json!({
                "id": "same-id",
                "name": "Two",
                "command": ["./run.sh"],
                "hooks": ["plan_review"]
            }),
            "run.sh",
            "#!/bin/sh\necho '{}'\n",
            true,
        );

        let err = discover_plugins(root.path()).expect_err("must reject duplicate id");
        assert!(
            matches!(err, PluginError::DuplicatePluginId { .. }),
            "unexpected error: {err:?}"
        );

        let bad_root = TempDir::new("bad-id");
        write_plugin(
            bad_root.path(),
            "bad",
            &json!({
                "id": "bad/id!",
                "name": "Bad",
                "command": ["./run.sh"],
                "hooks": ["plan_review"]
            }),
            "run.sh",
            "#!/bin/sh\necho '{}'\n",
            true,
        );

        let err = discover_plugins(bad_root.path()).expect_err("must reject invalid id");
        assert!(
            matches!(err, PluginError::InvalidPluginId { .. }),
            "unexpected error: {err:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn invoke_round_trip_json_stderr_and_env_clear() {
        let root = TempDir::new("invoke-round-trip");
        // Verify stdin is received, context env is present, stderr is captured, and
        // parent env vars not on the minimal/passthrough list are hidden.
        let script = r#"#!/bin/sh
echo "stderr-log-line" >&2
payload="$(cat)"
if [ -n "${CARGO_MANIFEST_DIR:-}" ] || [ -n "${CARGO_PKG_NAME:-}" ] || [ -n "${MONKEYS_SECRET_SHOULD_NOT_LEAK:-}" ]; then
  echo "leaked parent env" >&2
  exit 2
fi
printf '{"status":"done","updated_spec":"v2","resolved_comments":[{"id":"SCM-1","resolution_note":"fixed"}],"note":"hook=%s proj=%s bytes=%s"}\n' \
  "$MONKEYS_HOOK" "$MONKEYS_PROJECT_ID" "$(printf '%s' "$payload" | wc -c | tr -d ' ')"
"#;
        write_plugin(
            root.path(),
            "echoer",
            &json!({
                "id": "echoer",
                "name": "Echoer",
                "command": ["./run.sh"],
                "hooks": ["plan_review"]
            }),
            "run.sh",
            script,
            true,
        );

        let plugins = discover_plugins(root.path()).expect("discover");
        let payload = json!({ "spec": "hello" });
        let outcome = invoke_plugin(
            &plugins[0],
            "plan_review",
            &payload,
            &[("MONKEYS_PROJECT_ID", "PRJ-1")],
        )
        .expect("invoke");

        assert_eq!(outcome.exit_code, Some(0));
        assert_eq!(outcome.result.status, PluginResultStatus::Done);
        assert_eq!(outcome.result.updated_spec.as_deref(), Some("v2"));
        assert_eq!(
            outcome.result.resolved_comments,
            Some(vec![ResolvedCommentInput {
                id: "SCM-1".to_string(),
                resolution_note: Some("fixed".to_string()),
            }])
        );
        let note = outcome.result.note.expect("note");
        assert!(note.contains("hook=plan_review"), "note was: {note}");
        assert!(note.contains("proj=PRJ-1"), "note was: {note}");
        assert!(outcome.stderr.contains("stderr-log-line"));
    }

    #[cfg(unix)]
    #[test]
    fn invoke_timeout_kills_sleeping_script_without_hanging() {
        let root = TempDir::new("invoke-timeout");
        write_plugin(
            root.path(),
            "sleeper",
            &json!({
                "id": "sleeper",
                "name": "Sleeper",
                "command": ["./run.sh"],
                "hooks": ["plan_review"],
                "timeout_secs": 1
            }),
            "run.sh",
            "#!/bin/sh\nsleep 30\necho '{\"status\":\"done\"}'\n",
            true,
        );

        let plugins = discover_plugins(root.path()).expect("discover");
        let start = Instant::now();
        let err =
            invoke_plugin(&plugins[0], "plan_review", &json!({}), &[]).expect_err("must time out");
        let elapsed = start.elapsed();

        assert!(
            matches!(
                err,
                PluginError::Timeout {
                    timeout_secs: 1,
                    ..
                }
            ),
            "unexpected error: {err:?}"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "timeout hung too long: {elapsed:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn invoke_large_stdin_payload_does_not_deadlock() {
        let root = TempDir::new("large-stdin");
        let script = r#"#!/bin/sh
size="$(wc -c | tr -d ' ')"
printf '{"status":"done","note":"bytes=%s"}\n' "$size"
"#;
        write_plugin(
            root.path(),
            "sink",
            &json!({
                "id": "sink",
                "name": "Sink",
                "command": ["./run.sh"],
                "hooks": ["plan_review"],
                "timeout_secs": 10
            }),
            "run.sh",
            script,
            true,
        );

        let plugins = discover_plugins(root.path()).expect("discover");
        let big = "x".repeat(200 * 1024);
        let payload = json!({ "spec": big });
        let outcome = invoke_plugin(&plugins[0], "plan_review", &payload, &[])
            .expect("invoke with large payload");

        assert_eq!(outcome.result.status, PluginResultStatus::Done);
        let note = outcome.result.note.expect("note");
        let bytes: usize = note
            .strip_prefix("bytes=")
            .expect("bytes= prefix")
            .parse()
            .expect("numeric byte count");
        assert!(bytes > 128 * 1024, "expected >128KB payload, got {bytes}");
    }
}
