//! Guided onboarding support: agent CLI detection, starter preset catalog & installer,
//! deterministic `monkeys demo-agent` runner, and demo workflow bootstrap/cleanup.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::automation::{self, WorkflowEdgeInput, WorkflowInput, WorkflowStepInput};
use crate::plan::{self, CreatePlanInput};
use crate::state::{RunOutcome, StepKind};
use crate::store::{NewAgentProfile, NewAgentType, Store, WorkError};

pub const DEMO_AGENT_TYPE_ID: &str = "demo";
pub const DEMO_PROFILE_LABEL: &str = "Demo Agent";
pub const DEMO_WORKFLOW_NAME: &str = "Onboarding Demo Workflow";
pub const DEMO_PROJECT_NAME: &str = "Onboarding Demo";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedAgent {
    pub id: String,
    pub label: String,
    pub bin: String,
    pub available: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    pub install_hint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OnboardingPreset {
    pub key: String,
    pub label: String,
    pub agent: String,
    pub role_summary: String,
    pub description: String,
    pub permission_mode: String,
    pub sandbox: String,
    pub effort: Option<String>,
    pub is_default_build: bool,
    pub is_default_review: bool,
    pub default_roles: Vec<String>,
    pub already_installed: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InstallPresetsRequest {
    pub preset_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallPresetsResponse {
    pub installed: Vec<String>,
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DemoStartResponse {
    pub project_id: String,
    pub workflow_id: String,
    pub workflow_run_id: String,
    pub first_run_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DemoCleanupResponse {
    pub deleted_workflows: usize,
    pub archived_projects: usize,
}

fn install_hint_for(agent_id: &str, bin: &str) -> String {
    match agent_id {
        "claude" => "npm install -g @anthropic-ai/claude-code".to_string(),
        "codex" => "npm install -g @openai/codex".to_string(),
        "gemini" => "npm install -g @google/gemini-cli".to_string(),
        _ => format!("Install `{bin}` and ensure it is on your PATH."),
    }
}

fn is_executable_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = path.metadata() {
            return (meta.permissions().mode() & 0o111) != 0;
        }
    }
    true
}

/// Locate `bin` on PATH (plus common user/macOS bin directories when launched from Finder).
pub fn find_binary(bin: &str) -> Option<PathBuf> {
    let candidate = Path::new(bin);
    if candidate.components().count() > 1 {
        return is_executable_file(candidate).then(|| candidate.to_path_buf());
    }

    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(path_env) = std::env::var("PATH") {
        dirs.extend(std::env::split_paths(&path_env));
    }
    if let Ok(home) = std::env::var("HOME") {
        let h = PathBuf::from(home);
        for rel in [
            ".local/bin",
            ".bun/bin",
            ".cargo/bin",
            ".deno/bin",
            ".opencode/bin",
            ".npm-global/bin",
            ".volta/bin",
            ".asdf/shims",
            ".mise/shims",
            "bin",
        ] {
            dirs.push(h.join(rel));
        }
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/usr/local/bin"));

    for dir in dirs {
        let full = dir.join(bin);
        if is_executable_file(&full) {
            return Some(full);
        }
    }
    None
}

fn probe_version(path: &Path) -> Option<String> {
    let mut child = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_millis(1200);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return None,
        }
    }
    let output = child.wait_with_output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    let trimmed: String = line.chars().take(80).collect();
    Some(trimmed)
}

/// Inspects all registered non-demo `agent_types` and reports whether their CLI binary is available.
pub fn detect_agents(store: &Store) -> Result<Vec<DetectedAgent>, WorkError> {
    let types = store.list_agent_types()?;
    let mut out = Vec::new();
    for at in types {
        if at.id == DEMO_AGENT_TYPE_ID {
            continue;
        }
        let found = find_binary(&at.bin);
        let version = found.as_deref().and_then(probe_version);
        out.push(DetectedAgent {
            install_hint: install_hint_for(&at.id, &at.bin),
            id: at.id,
            label: at.label,
            bin: at.bin,
            available: found.is_some(),
            path: found.map(|p| p.display().to_string()),
            version,
        });
    }
    Ok(out)
}

struct PresetTemplate {
    key: &'static str,
    label: &'static str,
    agent: &'static str,
    role_summary: &'static str,
    description: &'static str,
    permission_mode: &'static str,
    sandbox: &'static str,
    effort: Option<&'static str>,
    is_default_build: bool,
    is_default_review: bool,
    default_roles: &'static [&'static str],
}

const STARTER_PRESETS: &[PresetTemplate] = &[
    PresetTemplate {
        key: "agy-builder",
        label: "Antigravity Builder",
        agent: "agy",
        role_summary: "Build & implement tasks",
        description: "Runs Antigravity (agy) with accept-edits enabled for end-to-end feature builds and multi-file refactors.",
        permission_mode: "auto_edit",
        sandbox: "default",
        effort: Some("high"),
        is_default_build: true,
        is_default_review: false,
        default_roles: &["build"],
    },
    PresetTemplate {
        key: "agy-reviewer",
        label: "Antigravity Reviewer",
        agent: "agy",
        role_summary: "Plan & code review",
        description: "Runs Antigravity (agy) in ask mode to critique plans and review pull requests without editing files.",
        permission_mode: "ask",
        sandbox: "default",
        effort: Some("medium"),
        is_default_build: false,
        is_default_review: true,
        default_roles: &["plan_review", "code_review"],
    },
    PresetTemplate {
        key: "omp-builder",
        label: "Oh My Pi Builder",
        agent: "omp",
        role_summary: "Build & implement tasks",
        description: "Runs Oh My Pi (omp) with write approval enabled for fast, iterative coding runs.",
        permission_mode: "auto_edit",
        sandbox: "default",
        effort: Some("high"),
        is_default_build: true,
        is_default_review: false,
        default_roles: &["build"],
    },
    PresetTemplate {
        key: "omp-reviewer",
        label: "Oh My Pi Reviewer",
        agent: "omp",
        role_summary: "Plan & code review",
        description: "Runs Oh My Pi (omp) in always-ask mode for independent second-opinion reviews.",
        permission_mode: "ask",
        sandbox: "default",
        effort: Some("medium"),
        is_default_build: false,
        is_default_review: true,
        default_roles: &["plan_review", "code_review"],
    },
    PresetTemplate {
        key: "claude-builder",
        label: "Claude Builder",
        agent: "claude",
        role_summary: "Build & implement tasks",
        description: "Runs Claude Code with edit permissions enabled so it can write code, run tests, and open PRs autonomously.",
        permission_mode: "auto_edit",
        sandbox: "default",
        effort: Some("high"),
        is_default_build: true,
        is_default_review: false,
        default_roles: &["build"],
    },
    PresetTemplate {
        key: "claude-reviewer",
        label: "Claude Reviewer",
        agent: "claude",
        role_summary: "Plan & code review",
        description: "Runs Claude Code in read-only/ask mode to review specs and pull requests without modifying files.",
        permission_mode: "ask",
        sandbox: "default",
        effort: Some("medium"),
        is_default_build: false,
        is_default_review: true,
        default_roles: &["plan_review", "code_review"],
    },
    PresetTemplate {
        key: "codex-builder",
        label: "Codex Builder",
        agent: "codex",
        role_summary: "Build & implement tasks",
        description: "Runs OpenAI Codex CLI in full-auto mode for fast, sandboxed implementation runs.",
        permission_mode: "auto_edit",
        sandbox: "default",
        effort: None,
        is_default_build: true,
        is_default_review: false,
        default_roles: &["build"],
    },
    PresetTemplate {
        key: "gemini-reviewer",
        label: "Gemini Reviewer",
        agent: "gemini",
        role_summary: "Plan & code review",
        description: "Runs Gemini CLI to critique plans and review diffs with broad codebase context.",
        permission_mode: "ask",
        sandbox: "default",
        effort: None,
        is_default_build: false,
        is_default_review: true,
        default_roles: &["plan_review", "code_review"],
    },
    PresetTemplate {
        key: "opencode-builder",
        label: "OpenCode Builder",
        agent: "opencode",
        role_summary: "Build & implement tasks",
        description: "Runs OpenCode in auto mode for terminal-native implementation tasks.",
        permission_mode: "auto_edit",
        sandbox: "default",
        effort: None,
        is_default_build: true,
        is_default_review: false,
        default_roles: &["build"],
    },
    PresetTemplate {
        key: "cursor-builder",
        label: "Cursor Agent Builder",
        agent: "cursor-agent",
        role_summary: "Build & implement tasks",
        description: "Runs Cursor Agent CLI with trust mode enabled for automated edits.",
        permission_mode: "auto_edit",
        sandbox: "default",
        effort: None,
        is_default_build: true,
        is_default_review: false,
        default_roles: &["build"],
    },
];

/// Returns the starter preset catalog annotated with whether each preset is already installed.
pub fn list_presets(store: &Store) -> Result<Vec<OnboardingPreset>, WorkError> {
    let existing = store.list_agent_profiles()?;
    let existing_labels: std::collections::HashSet<String> = existing
        .iter()
        .map(|p| p.label.trim().to_ascii_lowercase())
        .collect();

    Ok(STARTER_PRESETS
        .iter()
        .map(|t| OnboardingPreset {
            key: t.key.to_string(),
            label: t.label.to_string(),
            agent: t.agent.to_string(),
            role_summary: t.role_summary.to_string(),
            description: t.description.to_string(),
            permission_mode: t.permission_mode.to_string(),
            sandbox: t.sandbox.to_string(),
            effort: t.effort.map(str::to_string),
            is_default_build: t.is_default_build,
            is_default_review: t.is_default_review,
            default_roles: t.default_roles.iter().map(|r| (*r).to_string()).collect(),
            already_installed: existing_labels.contains(&t.label.to_ascii_lowercase()),
        })
        .collect())
}

/// Idempotently installs the selected starter presets as `agent_profiles`.
pub fn install_presets(
    store: &Store,
    keys: &[String],
    now: i64,
) -> Result<InstallPresetsResponse, WorkError> {
    let existing = store.list_agent_profiles()?;
    let mut existing_labels: std::collections::HashSet<String> = existing
        .iter()
        .map(|p| p.label.trim().to_ascii_lowercase())
        .collect();
    let mut has_default_build = existing.iter().any(|p| p.is_default_build);
    let mut has_default_review = existing.iter().any(|p| p.is_default_review);

    let mut installed = Vec::new();
    let mut skipped = Vec::new();

    for key in keys {
        let Some(template) = STARTER_PRESETS.iter().find(|t| t.key == key) else {
            skipped.push(key.clone());
            continue;
        };
        let label_lower = template.label.to_ascii_lowercase();
        if existing_labels.contains(&label_lower) {
            skipped.push(template.label.to_string());
            continue;
        }
        let is_default_build = template.is_default_build && !has_default_build;
        let is_default_review = template.is_default_review && !has_default_review;
        store.create_agent_profile(
            &NewAgentProfile {
                label: template.label.to_string(),
                plugin_id: None,
                agent: template.agent.to_string(),
                model: None,
                permission_mode: Some(template.permission_mode.to_string()),
                sandbox: Some(template.sandbox.to_string()),
                effort: template.effort.map(str::to_string),
                is_default_review,
                is_default_build,
                default_roles: template
                    .default_roles
                    .iter()
                    .map(|r| (*r).to_string())
                    .collect(),
            },
            now,
        )?;
        if is_default_build {
            has_default_build = true;
        }
        if is_default_review {
            has_default_review = true;
        }
        existing_labels.insert(label_lower);
        installed.push(template.label.to_string());
    }

    Ok(InstallPresetsResponse { installed, skipped })
}

fn ensure_demo_agent_and_profile(store: &Store, now: i64) -> Result<(), WorkError> {
    if store.agent_type(DEMO_AGENT_TYPE_ID).is_err() {
        let monkeys_bin = std::env::current_exe()
            .ok()
            .filter(|p| p.file_name().and_then(|n| n.to_str()) == Some("monkeys"))
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "monkeys".to_string());

        store.create_agent_type(
            &NewAgentType {
                id: DEMO_AGENT_TYPE_ID.to_string(),
                label: "Demo Agent (Deterministic)".to_string(),
                bin: monkeys_bin,
                subcommand: vec!["demo-agent".to_string()],
                model_flag: None,
                prompt_flag: Some("--prompt".to_string()),
                print_prompt_flag: Some("--prompt".to_string()),
                ask_args: vec![],
                auto_edit_args: vec![],
                yolo_args: vec![],
                sandbox_off_args: vec![],
                effort_flag: None,
                mcp_approve_args: vec![],
                acp_args: vec![],
                extra_args: vec![],
            },
            now,
        )?;
    }

    let profiles = store.list_agent_profiles()?;
    if !profiles
        .iter()
        .any(|p| p.label.eq_ignore_ascii_case(DEMO_PROFILE_LABEL))
    {
        store.create_agent_profile(
            &NewAgentProfile {
                label: DEMO_PROFILE_LABEL.to_string(),
                plugin_id: None,
                agent: DEMO_AGENT_TYPE_ID.to_string(),
                model: None,
                permission_mode: Some("ask".to_string()),
                sandbox: Some("default".to_string()),
                effort: None,
                is_default_review: false,
                is_default_build: false,
                default_roles: vec![],
            },
            now,
        )?;
    }
    Ok(())
}

/// Ensures the demo agent, demo project, and 3-step demo workflow exist, then starts a workflow run.
pub fn start_demo_workflow(
    store: &Store,
    actor: &str,
    now: i64,
) -> Result<DemoStartResponse, WorkError> {
    ensure_demo_agent_and_profile(store, now)?;

    let project = match store
        .projects_filtered(false)?
        .into_iter()
        .find(|p| p.name == DEMO_PROJECT_NAME)
    {
        Some(existing) => existing.id,
        None => {
            let created = plan::create_plan(
                store,
                &CreatePlanInput {
                    name: DEMO_PROJECT_NAME.to_string(),
                    summary: "Sandbox project used by the onboarding demo workflow.".to_string(),
                    spec: "# Onboarding Demo\n\nDeterministic 3-step demo workflow.".to_string(),
                    repo: None,
                    default_branch: None,
                    branch: None,
                    workflow_id: None,
                    merge_method: None,
                    review_agent: None,
                    build_agent: None,
                },
                actor,
                now,
            )?;
            created.id
        }
    };

    let workflow = match automation::list_workflows(store)?
        .into_iter()
        .find(|w| w.workflow.name == DEMO_WORKFLOW_NAME)
    {
        Some(existing) => existing.workflow.id,
        None => {
            let created = automation::create_workflow(
                store,
                &WorkflowInput {
                    name: DEMO_WORKFLOW_NAME.to_string(),
                    description:
                        "Deterministic 3-step demo workflow (Plan → Build → Review) using fake agents."
                            .to_string(),
                    enabled: true,
                    project_id: Some(project.clone()),
                    is_default: false,
                    max_loops: 3,
                    budget_usd: None,
                    steps: vec![
                        WorkflowStepInput {
                            step_key: "plan".to_string(),
                            name: "1. Draft Plan".to_string(),
                            step_kind: StepKind::Agent,
                            check_kind: None,
                            sub_workflow_id: None,
                            agent_name: DEMO_PROFILE_LABEL.to_string(),
                            prompt_template:
                                "[role:plan] Draft a short implementation plan for the onboarding demo."
                                    .to_string(),
                            is_entry: true,
                            pos_x: 80.0,
                            pos_y: 140.0,
                        },
                        WorkflowStepInput {
                            step_key: "build".to_string(),
                            name: "2. Implement Changes".to_string(),
                            step_kind: StepKind::Agent,
                            check_kind: None,
                            sub_workflow_id: None,
                            agent_name: DEMO_PROFILE_LABEL.to_string(),
                            prompt_template:
                                "[role:build] Implement the planned changes and run unit tests."
                                    .to_string(),
                            is_entry: false,
                            pos_x: 380.0,
                            pos_y: 140.0,
                        },
                        WorkflowStepInput {
                            step_key: "review".to_string(),
                            name: "3. Code Review".to_string(),
                            step_kind: StepKind::Agent,
                            check_kind: None,
                            sub_workflow_id: None,
                            agent_name: DEMO_PROFILE_LABEL.to_string(),
                            prompt_template:
                                "[role:review] Review the implementation for correctness and style."
                                    .to_string(),
                            is_entry: false,
                            pos_x: 680.0,
                            pos_y: 140.0,
                        },
                    ],
                    edges: vec![
                        WorkflowEdgeInput {
                            from_step: "plan".to_string(),
                            to_step: Some("build".to_string()),
                            on_outcome: RunOutcome::Done,
                            set_project_status: None,
                            label: "plan ready".to_string(),
                            max_traversals: None,
                        },
                        WorkflowEdgeInput {
                            from_step: "build".to_string(),
                            to_step: Some("review".to_string()),
                            on_outcome: RunOutcome::Done,
                            set_project_status: None,
                            label: "tests pass".to_string(),
                            max_traversals: None,
                        },
                        WorkflowEdgeInput {
                            from_step: "review".to_string(),
                            to_step: None,
                            on_outcome: RunOutcome::Done,
                            set_project_status: None,
                            label: "approved".to_string(),
                            max_traversals: None,
                        },
                    ],
                },
                actor,
                now,
            )?;
            created.workflow.id
        }
    };

    let (wf_run, first_run) = automation::start_workflow(store, &workflow, &project, actor, now)?;

    Ok(DemoStartResponse {
        project_id: project,
        workflow_id: workflow,
        workflow_run_id: wf_run.id,
        first_run_id: first_run.id,
    })
}

/// Removes the demo workflow and archives the demo project.
pub fn cleanup_demo(
    store: &Store,
    actor: &str,
    now: i64,
) -> Result<DemoCleanupResponse, WorkError> {
    let mut deleted_workflows = 0;
    for wf in automation::list_workflows(store)? {
        if wf.workflow.name == DEMO_WORKFLOW_NAME {
            automation::delete_workflow(store, &wf.workflow.id)?;
            deleted_workflows += 1;
        }
    }

    let mut archived_projects = 0;
    for proj in store.projects_filtered(false)? {
        if proj.name == DEMO_PROJECT_NAME {
            store.set_project_archived(&proj.id, true, actor, now)?;
            archived_projects += 1;
        }
    }

    Ok(DemoCleanupResponse {
        deleted_workflows,
        archived_projects,
    })
}

/// Runs the deterministic fake agent CLI (`monkeys demo-agent`).
pub fn run_demo_agent(args: &[&str]) -> Result<()> {
    let mut prompt = String::new();
    let mut fast = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--prompt" | "-p" => {
                if let Some(val) = args.get(i + 1) {
                    prompt = (*val).to_string();
                    i += 2;
                    continue;
                }
            }
            "--fast" => {
                fast = true;
            }
            other => {
                if !other.starts_with('-') && prompt.is_empty() {
                    prompt = other.to_string();
                }
            }
        }
        i += 1;
    }

    let step_delay = if fast {
        Duration::from_millis(10)
    } else {
        Duration::from_millis(650)
    };

    let role = if prompt.contains("[role:build]") {
        "build"
    } else if prompt.contains("[role:review]") {
        "review"
    } else {
        "plan"
    };

    let script: &[&str] = match role {
        "plan" => &[
            "[demo-agent] Starting step 1/3: Draft Plan",
            "[demo-agent] Inspecting workspace and requirements...",
            "[demo-agent] Identified 2 small changes and 1 regression test.",
            "[demo-agent] Plan complete — handing off to Implement Changes.",
        ],
        "build" => &[
            "[demo-agent] Starting step 2/3: Implement Changes",
            "[demo-agent] Applying planned edits to demo module...",
            "[demo-agent] Running unit tests: 12 passed, 0 failed.",
            "[demo-agent] Build clean — handing off to Code Review.",
        ],
        _ => &[
            "[demo-agent] Starting step 3/3: Code Review",
            "[demo-agent] Reviewing diff for correctness, safety, and tests...",
            "[demo-agent] No blocking issues found. All checks green.",
            "[demo-agent] Approved! Demo workflow complete.",
        ],
    };

    for line in script {
        println!("{line}");
        thread::sleep(step_delay);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_presets_is_idempotent() {
        let store = Store::in_memory().unwrap();
        let first = install_presets(
            &store,
            &["claude-builder".to_string(), "claude-reviewer".to_string()],
            100,
        )
        .unwrap();
        assert_eq!(first.installed.len(), 2);
        assert!(first.skipped.is_empty());

        let second = install_presets(
            &store,
            &["claude-builder".to_string(), "unknown-key".to_string()],
            101,
        )
        .unwrap();
        assert!(second.installed.is_empty());
        assert_eq!(second.skipped.len(), 2);

        let presets = list_presets(&store).unwrap();
        let builder = presets.iter().find(|p| p.key == "claude-builder").unwrap();
        assert!(builder.already_installed);
    }

    #[test]
    fn demo_workflow_start_and_cleanup_round_trip() {
        let store = Store::in_memory().unwrap();
        let started = start_demo_workflow(&store, "tester", 200).unwrap();
        assert!(!started.workflow_id.is_empty());
        assert!(!started.workflow_run_id.is_empty());
        assert!(!started.first_run_id.is_empty());

        let cleaned = cleanup_demo(&store, "tester", 201).unwrap();
        assert_eq!(cleaned.deleted_workflows, 1);
        assert_eq!(cleaned.archived_projects, 1);
    }

    #[test]
    fn demo_agent_runs_deterministically() {
        run_demo_agent(&["--fast", "--prompt", "[role:build] test"]).unwrap();
    }
}
