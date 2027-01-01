//! Built-in deterministic checks executed directly by the server for `StepKind::Check` workflow steps.
//!
//! Network calls to GitHub live in [`evaluate_builtin_check`], which takes a plain [`CheckContext`] snapshot so
//! callers (including the background scheduler) can drop `Mutex<Store>` before hitting `api.github.com`.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::state::{BuiltinCheck, RunOutcome};
use crate::store::{Project, ProjectPatch, Store, WorkError};

const GITHUB_API_BASE: &str = "https://api.github.com";
const GITHUB_API_VERSION: &str = "2022-11-28";
const USER_AGENT: &str = "infinite-monkeys";

/// Pure snapshot of the Plan and WorkflowRun inputs needed to run a built-in check without holding a DB lock.
#[derive(Debug, Clone)]
pub struct CheckContext {
    pub project: Project,
    /// Effective branch for this run (slice branch for a Swarm child, else `project.branch`).
    pub branch: Option<String>,
}

impl CheckContext {
    pub fn from_project(project: &Project, branch_override: Option<&str>) -> Self {
        let branch = branch_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| project.branch.clone());
        Self {
            project: project.clone(),
            branch,
        }
    }
}

/// Outcome of running a built-in check step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckResult {
    Outcome {
        outcome: RunOutcome,
        comment: String,
        /// Populated by `CreatePr` when a PR URL is adopted or created and should be persisted on `projects.pr_url`.
        pr_url: Option<String>,
    },
    Pending {
        comment: String,
    },
}

/// Parsed coordinates of a GitHub pull request URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubPrRef {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

/// Parsed coordinates of a GitHub branch URL (`.../tree/<branch>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubBranchRef {
    pub owner: String,
    pub repo: String,
    pub branch: String,
}

#[derive(Debug, Deserialize)]
struct PrResponse {
    state: Option<String>,
    merged: Option<bool>,
    mergeable: Option<bool>,
    mergeable_state: Option<String>,
    html_url: Option<String>,
    head: PrHead,
}

#[derive(Debug, Deserialize)]
struct PrHead {
    sha: String,
}

#[derive(Debug, Deserialize)]
struct CheckRunsResponse {
    check_runs: Vec<CheckRunItem>,
}

#[derive(Debug, Deserialize)]
struct CheckRunItem {
    name: String,
    status: String,
    conclusion: Option<String>,
    html_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ReviewUser {
    login: String,
}

#[derive(Debug, Deserialize)]
struct PrReviewItem {
    user: Option<ReviewUser>,
    state: String,
    body: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PrReviewCommentItem {
    user: Option<ReviewUser>,
    path: Option<String>,
    line: Option<i64>,
    body: String,
    commit_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CreatePrResponse {
    html_url: String,
}

/// Evaluates `check` against a detached [`CheckContext`] snapshot (safe to call without holding `Mutex<Store>`).
pub fn evaluate_builtin_check(check: BuiltinCheck, ctx: &CheckContext) -> CheckResult {
    match check {
        BuiltinCheck::HasPr => check_has_pr(&ctx.project),
        BuiltinCheck::CreatePr => check_create_pr(ctx),
        BuiltinCheck::PrChecksGreen => check_pr_checks_green(&ctx.project),
        BuiltinCheck::PrGate => check_pr_gate(&ctx.project),
        BuiltinCheck::MergePr => check_merge_pr(&ctx.project),
    }
}

/// Runs `check` against `project` and persists any side effect (such as `projects.pr_url` from `CreatePr`).
pub fn run_builtin_check(
    store: &Store,
    check: BuiltinCheck,
    project: &Project,
    branch_override: Option<&str>,
    actor: &str,
    now: i64,
) -> Result<CheckResult, WorkError> {
    let ctx = CheckContext::from_project(project, branch_override);
    let result = evaluate_builtin_check(check, &ctx);
    persist_check_side_effects(store, &project.id, &result, actor, now)?;
    Ok(result)
}

/// Persists any database side effects produced by [`evaluate_builtin_check`].
pub fn persist_check_side_effects(
    store: &Store,
    project_id: &str,
    result: &CheckResult,
    actor: &str,
    now: i64,
) -> Result<(), WorkError> {
    if let CheckResult::Outcome {
        pr_url: Some(url), ..
    } = result
    {
        store.update_project_by(
            project_id,
            &ProjectPatch {
                pr_url: Some(Some(url.clone())),
                ..ProjectPatch::default()
            },
            actor,
            now,
        )?;
    }
    Ok(())
}

/// Parses `https://github.com/<owner>/<repo>/pull/<number>` (with optional trailing segments/query/fragment).
pub fn parse_github_pr_url(url: &str) -> Option<GithubPrRef> {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))?;
    let path = rest.split(['?', '#']).next()?;
    let mut parts = path.trim_matches('/').split('/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    let kind = parts.next()?;
    let number_str = parts.next()?;
    if owner.is_empty() || repo.is_empty() || kind != "pull" {
        return None;
    }
    let number = number_str.parse::<u64>().ok()?;
    if number == 0 {
        return None;
    }
    Some(GithubPrRef {
        owner: owner.to_string(),
        repo: repo.to_string(),
        number,
    })
}

/// Parses `https://github.com/<owner>/<repo>/tree/<branch>` (branch may include `/`).
#[allow(dead_code)]
pub fn parse_github_branch_url(url: &str) -> Option<GithubBranchRef> {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))?;
    let path = rest.split(['?', '#']).next()?;
    let mut parts = path.trim_matches('/').splitn(4, '/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    let kind = parts.next()?;
    let branch = parts.next()?.trim_matches('/');
    if owner.is_empty() || repo.is_empty() || kind != "tree" || branch.is_empty() {
        return None;
    }
    Some(GithubBranchRef {
        owner: owner.to_string(),
        repo: repo.to_string(),
        branch: branch.to_string(),
    })
}

/// Parses `owner/repo`, `https://github.com/<owner>/<repo>`, `git@github.com:<owner>/<repo>`,
/// or a local git repo path (by reading `git remote get-url origin`).
pub fn parse_github_repo(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(pair) = parse_github_repo_str(trimmed) {
        return Some(pair);
    }
    // If `raw` is a local directory path, resolve its `origin` remote URL.
    let path = std::path::Path::new(trimmed.strip_prefix("file://").unwrap_or(trimmed));
    if path.is_dir()
        && let Ok(out) = std::process::Command::new("git")
            .arg("-C")
            .arg(path)
            .args(["remote", "get-url", "origin"])
            .output()
        && out.status.success()
    {
        let remote = String::from_utf8_lossy(&out.stdout);
        return parse_github_repo_str(remote.trim());
    }
    None
}

fn parse_github_repo_str(trimmed: &str) -> Option<(String, String)> {
    let rest = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .or_else(|| trimmed.strip_prefix("ssh://git@github.com/"))
        .or_else(|| trimmed.strip_prefix("git@github.com:"))
        .unwrap_or(trimmed);
    if rest.contains("://") || rest.starts_with('/') {
        return None;
    }
    let path = rest.split(['?', '#']).next()?.trim_matches('/');
    let mut parts = path.split('/');
    let owner = parts.next()?;
    let repo_raw = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let repo = repo_raw.strip_suffix(".git").unwrap_or(repo_raw);
    if owner.is_empty()
        || repo.is_empty()
        || owner.contains(char::is_whitespace)
        || repo.contains(char::is_whitespace)
    {
        return None;
    }
    Some((owner.to_string(), repo.to_string()))
}

fn check_has_pr(project: &Project) -> CheckResult {
    if let Some(url) = project.pr_url.as_deref()
        && parse_github_pr_url(url).is_some()
    {
        return CheckResult::Outcome {
            outcome: RunOutcome::Done,
            comment: format!("PR recorded on Plan: {url}"),
            pr_url: None,
        };
    }
    CheckResult::Outcome {
        outcome: RunOutcome::ChangesRequested,
        comment: "No valid GitHub PR URL is recorded on this Plan yet.".to_string(),
        pr_url: None,
    }
}

fn check_create_pr(ctx: &CheckContext) -> CheckResult {
    let project = &ctx.project;
    if let Some(existing) = project.pr_url.as_deref()
        && parse_github_pr_url(existing).is_some()
    {
        return CheckResult::Outcome {
            outcome: RunOutcome::Done,
            comment: format!("Using existing PR: {existing}"),
            pr_url: None,
        };
    }

    let Some(repo_raw) = project.repo.as_deref() else {
        return CheckResult::Outcome {
            outcome: RunOutcome::Failed,
            comment: "Plan has no `repo` configured; cannot create a GitHub PR.".to_string(),
            pr_url: None,
        };
    };
    let Some((owner, repo)) = parse_github_repo(repo_raw) else {
        return CheckResult::Outcome {
            outcome: RunOutcome::Failed,
            comment: format!("Invalid GitHub repo `{repo_raw}`; expected `owner/repo`."),
            pr_url: None,
        };
    };
    let Some(branch) = ctx
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
    else {
        return CheckResult::Outcome {
            outcome: RunOutcome::Failed,
            comment: "Plan has no `branch` configured; cannot create a GitHub PR.".to_string(),
            pr_url: None,
        };
    };
    let base_branch = project.default_branch.trim();
    let base_branch = if base_branch.is_empty() {
        "main"
    } else {
        base_branch
    };

    let token = match crate::github::token_for_repo(&owner, &repo) {
        Ok(Some(token)) => token,
        Ok(None) => {
            return CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: "GitHub authentication is not configured; set MONKEYS_GITHUB_APP_ID + MONKEYS_GITHUB_APP_PRIVATE_KEY_FILE, MONKEYS_GITHUB_TOKEN, or enable `gh auth token`.".to_string(),
                pr_url: None,
            };
        }
        Err(message) => {
            return CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!(
                    "Failed to obtain GitHub auth token for {owner}/{repo}: {message}"
                ),
                pr_url: None,
            };
        }
    };

    // Idempotently adopt an existing open PR for this branch before creating a new one.
    let list_url =
        format!("{GITHUB_API_BASE}/repos/{owner}/{repo}/pulls?head={owner}:{branch}&state=open");
    if let Ok(existing_prs) = github_get_json::<Vec<CreatePrResponse>>(&list_url, Some(&token))
        && let Some(first) = existing_prs.first()
    {
        return CheckResult::Outcome {
            outcome: RunOutcome::Done,
            comment: format!("Adopted existing open PR: {}", first.html_url),
            pr_url: Some(first.html_url.clone()),
        };
    }

    let body = if project.summary.trim().is_empty() {
        project.spec.clone()
    } else if project.spec.trim().is_empty() {
        project.summary.clone()
    } else {
        format!("{}\n\n{}", project.summary.trim(), project.spec.trim())
    };

    let endpoint = format!("{GITHUB_API_BASE}/repos/{owner}/{repo}/pulls");
    let payload = serde_json::json!({
        "title": project.name,
        "head": branch,
        "base": base_branch,
        "body": body,
    });

    let mut response = match ureq::post(&endpoint)
        .header("Authorization", &format!("Bearer {token}"))
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
        .send_json(&payload)
    {
        Ok(resp) => resp,
        Err(error) => {
            return CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!("Failed to create GitHub PR via {endpoint}: {error}"),
                pr_url: None,
            };
        }
    };

    let created: CreatePrResponse = match response.body_mut().read_json() {
        Ok(data) => data,
        Err(error) => {
            return CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!("GitHub returned an invalid PR response: {error}"),
                pr_url: None,
            };
        }
    };

    CheckResult::Outcome {
        outcome: RunOutcome::Done,
        comment: format!("Opened PR: {}", created.html_url),
        pr_url: Some(created.html_url),
    }
}

fn check_pr_checks_green(project: &Project) -> CheckResult {
    let Some((url, pr)) = project_pr(project) else {
        return CheckResult::Outcome {
            outcome: RunOutcome::ChangesRequested,
            comment: "No valid GitHub PR URL is recorded on this Plan yet.".to_string(),
            pr_url: None,
        };
    };

    let token = match crate::github::token_for_repo(&pr.owner, &pr.repo) {
        Ok(token) => token,
        Err(message) => {
            return CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!(
                    "Failed to obtain GitHub auth token for {}/{}: {message}",
                    pr.owner, pr.repo
                ),
                pr_url: None,
            };
        }
    };

    let pr_endpoint = format!(
        "{GITHUB_API_BASE}/repos/{}/{}/pulls/{}",
        pr.owner, pr.repo, pr.number
    );
    let pr_data: PrResponse = match github_get_json(&pr_endpoint, token.as_deref()) {
        Ok(data) => data,
        Err(message) => {
            return CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!("Failed to fetch PR metadata for {url}: {message}"),
                pr_url: None,
            };
        }
    };

    let checks_endpoint = format!(
        "{GITHUB_API_BASE}/repos/{}/{}/commits/{}/check-runs",
        pr.owner, pr.repo, pr_data.head.sha
    );
    let checks_data: CheckRunsResponse = match github_get_json(&checks_endpoint, token.as_deref()) {
        Ok(data) => data,
        Err(message) => {
            return CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!(
                    "Failed to fetch check runs for commit {}: {message}",
                    pr_data.head.sha
                ),
                pr_url: None,
            };
        }
    };

    if checks_data.check_runs.is_empty() {
        return CheckResult::Pending {
            comment: format!(
                "No GitHub check runs reported yet for {}; waiting for CI to start.",
                pr_data.head.sha
            ),
        };
    }

    let (failing, pending) = classify_check_runs(&checks_data.check_runs);
    if !failing.is_empty() {
        CheckResult::Outcome {
            outcome: RunOutcome::ChangesRequested,
            comment: format!("GitHub check(s) failed: {}", failing.join(", ")),
            pr_url: None,
        }
    } else if !pending.is_empty() {
        CheckResult::Pending {
            comment: format!("GitHub check(s) still running: {}", pending.join(", ")),
        }
    } else {
        CheckResult::Outcome {
            outcome: RunOutcome::Done,
            comment: format!(
                "All {} GitHub check run(s) passed for {}.",
                checks_data.check_runs.len(),
                pr_data.head.sha
            ),
            pr_url: None,
        }
    }
}

fn check_pr_gate(project: &Project) -> CheckResult {
    let Some((url, pr)) = project_pr(project) else {
        return CheckResult::Outcome {
            outcome: RunOutcome::ChangesRequested,
            comment: "No valid GitHub PR URL is recorded on this Plan yet.".to_string(),
            pr_url: None,
        };
    };

    let token = match crate::github::token_for_repo(&pr.owner, &pr.repo) {
        Ok(token) => token,
        Err(message) => {
            return CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!(
                    "Failed to obtain GitHub auth token for {}/{}: {message}",
                    pr.owner, pr.repo
                ),
                pr_url: None,
            };
        }
    };

    let pr_endpoint = format!(
        "{GITHUB_API_BASE}/repos/{}/{}/pulls/{}",
        pr.owner, pr.repo, pr.number
    );
    let pr_data: PrResponse = match github_get_json(&pr_endpoint, token.as_deref()) {
        Ok(data) => data,
        Err(message) => {
            return CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!("Failed to fetch PR metadata for {url}: {message}"),
                pr_url: None,
            };
        }
    };

    if pr_data.merged.unwrap_or(false) {
        return CheckResult::Outcome {
            outcome: RunOutcome::Approved,
            comment: format!("PR {url} is already merged."),
            pr_url: None,
        };
    }
    if pr_data.state.as_deref() == Some("closed") {
        return CheckResult::Outcome {
            outcome: RunOutcome::Failed,
            comment: format!("PR {url} was closed without merging."),
            pr_url: None,
        };
    }

    let checks_endpoint = format!(
        "{GITHUB_API_BASE}/repos/{}/{}/commits/{}/check-runs",
        pr.owner, pr.repo, pr_data.head.sha
    );
    let checks_data: CheckRunsResponse = match github_get_json(&checks_endpoint, token.as_deref()) {
        Ok(data) => data,
        Err(message) => {
            return CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!(
                    "Failed to fetch check runs for commit {}: {message}",
                    pr_data.head.sha
                ),
                pr_url: None,
            };
        }
    };

    let reviews_endpoint = format!(
        "{GITHUB_API_BASE}/repos/{}/{}/pulls/{}/reviews",
        pr.owner, pr.repo, pr.number
    );
    let reviews: Vec<PrReviewItem> =
        github_get_json(&reviews_endpoint, token.as_deref()).unwrap_or_default();

    let comments_endpoint = format!(
        "{GITHUB_API_BASE}/repos/{}/{}/pulls/{}/comments",
        pr.owner, pr.repo, pr.number
    );
    let comments: Vec<PrReviewCommentItem> =
        github_get_json(&comments_endpoint, token.as_deref()).unwrap_or_default();

    evaluate_pr_gate_snapshot(&url, &pr_data, &checks_data.check_runs, &reviews, &comments)
}

fn evaluate_pr_gate_snapshot(
    url: &str,
    pr_data: &PrResponse,
    check_runs: &[CheckRunItem],
    reviews: &[PrReviewItem],
    comments: &[PrReviewCommentItem],
) -> CheckResult {
    let mut issues = Vec::new();

    // 1. Merge conflicts against base branch.
    let has_conflict =
        pr_data.mergeable == Some(false) || pr_data.mergeable_state.as_deref() == Some("dirty");
    if has_conflict {
        issues.push(format!(
            "Merge conflict detected against base branch (mergeable={:?}, mergeable_state={:?}). Fetch and rebase onto the base branch, resolve conflicts, and push.",
            pr_data.mergeable, pr_data.mergeable_state
        ));
    }

    // 2. CI check-runs.
    let (failing, pending) = classify_check_runs(check_runs);
    if !failing.is_empty() {
        issues.push(format!("Failing CI check(s): {}", failing.join(", ")));
    }

    // 3. Active CHANGES_REQUESTED reviews (latest decisive review per reviewer).
    let mut latest_reviews: BTreeMap<String, (&str, Option<&str>)> = BTreeMap::new();
    for review in reviews {
        let state = review.state.as_str();
        if !matches!(state, "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED") {
            continue;
        }
        let reviewer = review
            .user
            .as_ref()
            .map(|u| u.login.clone())
            .unwrap_or_else(|| "reviewer".to_string());
        latest_reviews.insert(reviewer, (state, review.body.as_deref()));
    }
    let change_requests: Vec<String> = latest_reviews
        .iter()
        .filter(|(_, (state, _))| *state == "CHANGES_REQUESTED")
        .map(|(reviewer, (_, body))| {
            let note = body.map(str::trim).unwrap_or("");
            if note.is_empty() {
                format!("- @{reviewer} requested changes")
            } else {
                format!("- @{reviewer} requested changes: {note}")
            }
        })
        .collect();
    if !change_requests.is_empty() {
        issues.push(format!(
            "Active PR review change request(s):\n{}",
            change_requests.join("\n")
        ));
    }

    // Include inline comments targeting the current head SHA when there are active issues or change requests.
    let head_comments: Vec<String> = comments
        .iter()
        .filter(|c| c.commit_id.as_deref() == Some(pr_data.head.sha.as_str()))
        .map(|c| {
            let author = c
                .user
                .as_ref()
                .map(|u| u.login.as_str())
                .unwrap_or("reviewer");
            let loc = match (c.path.as_deref(), c.line) {
                (Some(path), Some(line)) => format!("{path}:{line}"),
                (Some(path), None) => path.to_string(),
                _ => "PR".to_string(),
            };
            format!("- @{author} on `{loc}`: {}", c.body.trim())
        })
        .collect();
    if !change_requests.is_empty() && !head_comments.is_empty() {
        issues.push(format!(
            "Inline review comment(s) on {}:\n{}",
            pr_data.head.sha,
            head_comments.join("\n")
        ));
    }

    if !issues.is_empty() {
        return CheckResult::Outcome {
            outcome: RunOutcome::ChangesRequested,
            comment: format!("PR gate failed for {url}:\n\n{}", issues.join("\n\n")),
            pr_url: pr_data.html_url.clone(),
        };
    }

    if !pending.is_empty() {
        return CheckResult::Pending {
            comment: format!("Waiting on GitHub check(s): {}", pending.join(", ")),
        };
    }

    if pr_data.mergeable.is_none() {
        return CheckResult::Pending {
            comment: format!(
                "GitHub is still computing mergeability for PR {url} ({}).",
                pr_data.head.sha
            ),
        };
    }

    if check_runs.is_empty() && pr_data.mergeable_state.as_deref() != Some("clean") {
        return CheckResult::Pending {
            comment: format!(
                "No check runs reported yet for {} and mergeable_state={:?}; waiting for CI.",
                pr_data.head.sha, pr_data.mergeable_state
            ),
        };
    }

    CheckResult::Outcome {
        outcome: RunOutcome::Approved,
        comment: format!(
            "PR gate passed for {url} ({}; {} check run(s), conflict-free, review-clean).",
            pr_data.head.sha,
            check_runs.len()
        ),
        pr_url: None,
    }
}

fn check_merge_pr(project: &Project) -> CheckResult {
    let Some((url, pr)) = project_pr(project) else {
        return CheckResult::Outcome {
            outcome: RunOutcome::Failed,
            comment: "No valid GitHub PR URL is recorded on this Plan; cannot merge.".to_string(),
            pr_url: None,
        };
    };

    let token = match crate::github::token_for_repo(&pr.owner, &pr.repo) {
        Ok(Some(token)) => token,
        Ok(None) => {
            return CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: "GitHub authentication is not configured; cannot merge PR.".to_string(),
                pr_url: None,
            };
        }
        Err(message) => {
            return CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!(
                    "Failed to obtain GitHub auth token for {}/{}: {message}",
                    pr.owner, pr.repo
                ),
                pr_url: None,
            };
        }
    };

    let pr_endpoint = format!(
        "{GITHUB_API_BASE}/repos/{}/{}/pulls/{}",
        pr.owner, pr.repo, pr.number
    );
    let pr_data: PrResponse = match github_get_json(&pr_endpoint, Some(&token)) {
        Ok(data) => data,
        Err(message) => {
            return CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!("Failed to fetch PR metadata for {url}: {message}"),
                pr_url: None,
            };
        }
    };

    if pr_data.merged.unwrap_or(false) {
        return CheckResult::Outcome {
            outcome: RunOutcome::Done,
            comment: format!("PR {url} is already merged."),
            pr_url: None,
        };
    }

    let merge_endpoint = format!(
        "{GITHUB_API_BASE}/repos/{}/{}/pulls/{}/merge",
        pr.owner, pr.repo, pr.number
    );
    let method = match project.merge_method.as_str() {
        "merge" | "rebase" => project.merge_method.as_str(),
        _ => "squash",
    };
    let payload = serde_json::json!({
        "sha": pr_data.head.sha,
        "merge_method": method,
        "commit_title": project.name,
    });

    match ureq::put(&merge_endpoint)
        .header("Authorization", &format!("Bearer {token}"))
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
        .send_json(&payload)
    {
        Ok(_) => CheckResult::Outcome {
            outcome: RunOutcome::Done,
            comment: format!("Merged PR {url} ({method}, sha {}).", pr_data.head.sha),
            pr_url: None,
        },
        Err(ureq::Error::StatusCode(code @ (405 | 409))) => CheckResult::Outcome {
            outcome: RunOutcome::ChangesRequested,
            comment: format!(
                "GitHub refused merge for {url} (HTTP {code}); base branch moved or PR state changed. Returning to PR gate."
            ),
            pr_url: None,
        },
        Err(error) => CheckResult::Outcome {
            outcome: RunOutcome::Failed,
            comment: format!("Failed to merge PR {url}: {error}"),
            pr_url: None,
        },
    }
}

fn project_pr(project: &Project) -> Option<(String, GithubPrRef)> {
    let url = project.pr_url.as_deref()?;
    let parsed = parse_github_pr_url(url)?;
    Some((url.to_string(), parsed))
}

fn classify_check_runs(check_runs: &[CheckRunItem]) -> (Vec<String>, Vec<String>) {
    let mut failing = Vec::new();
    let mut pending = Vec::new();
    for run in check_runs {
        if run.status != "completed" {
            pending.push(format!("{} ({})", run.name, run.status));
            continue;
        }
        let conclusion = run.conclusion.as_deref().unwrap_or("unknown");
        if !matches!(conclusion, "success" | "neutral" | "skipped") {
            match run.html_url.as_deref() {
                Some(url) if !url.is_empty() => {
                    failing.push(format!("{} ({conclusion}: {url})", run.name));
                }
                _ => failing.push(format!("{} ({conclusion})", run.name)),
            }
        }
    }
    (failing, pending)
}

fn github_get_json<T: for<'de> Deserialize<'de>>(
    url: &str,
    token: Option<&str>,
) -> Result<T, String> {
    let mut request = ureq::get(url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", GITHUB_API_VERSION);
    if let Some(tok) = token {
        request = request.header("Authorization", &format!("Bearer {tok}"));
    }
    let mut response = request.call().map_err(|error| error.to_string())?;
    response
        .body_mut()
        .read_json()
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn github_pr_branch_and_repo_parsers_work() {
        assert_eq!(
            parse_github_pr_url("https://github.com/phin-tech/infinite-monkeys/pull/42"),
            Some(GithubPrRef {
                owner: "phin-tech".to_string(),
                repo: "infinite-monkeys".to_string(),
                number: 42,
            })
        );
        assert_eq!(
            parse_github_pr_url("https://github.com/org/repo/issues/7"),
            None
        );
        assert_eq!(
            parse_github_branch_url("https://github.com/org/repo/tree/plan/prj-1"),
            Some(GithubBranchRef {
                owner: "org".to_string(),
                repo: "repo".to_string(),
                branch: "plan/prj-1".to_string(),
            })
        );
        assert_eq!(
            parse_github_repo("https://github.com/phin-tech/infinite-monkeys.git"),
            Some(("phin-tech".to_string(), "infinite-monkeys".to_string()))
        );
        assert_eq!(
            parse_github_repo("git@github.com:phin-tech/retrotv.git"),
            Some(("phin-tech".to_string(), "retrotv".to_string()))
        );
        // Local git repo path resolves via `git remote get-url origin`.
        let tmp = std::env::temp_dir().join(format!("imk-check-repo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let _ = std::process::Command::new("git")
            .arg("-C")
            .arg(&tmp)
            .args(["init"])
            .output()
            .unwrap();
        let _ = std::process::Command::new("git")
            .arg("-C")
            .arg(&tmp)
            .args([
                "remote",
                "add",
                "origin",
                "git@github.com:phin-tech/retrotv.git",
            ])
            .output()
            .unwrap();
        assert_eq!(
            parse_github_repo(tmp.to_str().unwrap()),
            Some(("phin-tech".to_string(), "retrotv".to_string()))
        );
        let _ = std::fs::remove_dir_all(&tmp);
        assert_eq!(
            parse_github_repo("phin-tech/infinite-monkeys"),
            Some(("phin-tech".to_string(), "infinite-monkeys".to_string()))
        );
    }

    #[test]
    fn has_pr_check_reads_project_pr_url() {
        let store = Store::in_memory().unwrap();
        let project = store
            .create_project("Plan", "", "", "alice", 1_000)
            .unwrap();
        assert!(matches!(
            run_builtin_check(&store, BuiltinCheck::HasPr, &project, None, "bot", 1_010).unwrap(),
            CheckResult::Outcome {
                outcome: RunOutcome::ChangesRequested,
                ..
            }
        ));

        let with_pr = store
            .update_project(
                &project.id,
                &ProjectPatch {
                    pr_url: Some(Some("https://github.com/org/repo/pull/12".to_string())),
                    ..ProjectPatch::default()
                },
                1_020,
            )
            .unwrap();
        assert!(matches!(
            run_builtin_check(&store, BuiltinCheck::HasPr, &with_pr, None, "bot", 1_030).unwrap(),
            CheckResult::Outcome {
                outcome: RunOutcome::Done,
                ..
            }
        ));
    }

    #[test]
    fn pr_gate_reports_conflicts_ci_failures_reviews_pending_and_clean() {
        let url = "https://github.com/org/repo/pull/7";
        let green = vec![CheckRunItem {
            name: "test".to_string(),
            status: "completed".to_string(),
            conclusion: Some("success".to_string()),
            html_url: None,
        }];
        let running = vec![CheckRunItem {
            name: "ci".to_string(),
            status: "in_progress".to_string(),
            conclusion: None,
            html_url: None,
        }];
        let failing = vec![CheckRunItem {
            name: "lint".to_string(),
            status: "completed".to_string(),
            conclusion: Some("failure".to_string()),
            html_url: Some("https://ci.example/lint".to_string()),
        }];

        let clean_pr = PrResponse {
            state: Some("open".to_string()),
            merged: Some(false),
            mergeable: Some(true),
            mergeable_state: Some("clean".to_string()),
            html_url: Some(url.to_string()),
            head: PrHead {
                sha: "abc123".to_string(),
            },
        };
        assert!(matches!(
            evaluate_pr_gate_snapshot(url, &clean_pr, &green, &[], &[]),
            CheckResult::Outcome {
                outcome: RunOutcome::Approved,
                ..
            }
        ));

        // Running check -> Pending
        assert!(matches!(
            evaluate_pr_gate_snapshot(url, &clean_pr, &running, &[], &[]),
            CheckResult::Pending { .. }
        ));

        // Mergeable unknown with green checks -> Pending
        let unknown_pr = PrResponse {
            mergeable: None,
            mergeable_state: Some("unknown".to_string()),
            ..PrResponse {
                state: Some("open".to_string()),
                merged: Some(false),
                mergeable: Some(true),
                mergeable_state: Some("clean".to_string()),
                html_url: Some(url.to_string()),
                head: PrHead {
                    sha: "abc123".to_string(),
                },
            }
        };
        assert!(matches!(
            evaluate_pr_gate_snapshot(url, &unknown_pr, &green, &[], &[]),
            CheckResult::Pending { .. }
        ));

        // Dirty conflict + failing check + active change request -> ChangesRequested with report
        let dirty_pr = PrResponse {
            mergeable: Some(false),
            mergeable_state: Some("dirty".to_string()),
            ..PrResponse {
                state: Some("open".to_string()),
                merged: Some(false),
                mergeable: Some(false),
                mergeable_state: Some("dirty".to_string()),
                html_url: Some(url.to_string()),
                head: PrHead {
                    sha: "abc123".to_string(),
                },
            }
        };
        let reviews = vec![
            PrReviewItem {
                user: Some(ReviewUser {
                    login: "bob".to_string(),
                }),
                state: "CHANGES_REQUESTED".to_string(),
                body: Some("Please add a test".to_string()),
            },
            PrReviewItem {
                user: Some(ReviewUser {
                    login: "carol".to_string(),
                }),
                state: "CHANGES_REQUESTED".to_string(),
                body: None,
            },
            PrReviewItem {
                user: Some(ReviewUser {
                    login: "carol".to_string(),
                }),
                state: "APPROVED".to_string(),
                body: Some("LGTM".to_string()),
            },
        ];
        let comments = vec![PrReviewCommentItem {
            user: Some(ReviewUser {
                login: "bob".to_string(),
            }),
            path: Some("src/lib.rs".to_string()),
            line: Some(12),
            body: "Handle empty input".to_string(),
            commit_id: Some("abc123".to_string()),
        }];
        let res = evaluate_pr_gate_snapshot(url, &dirty_pr, &failing, &reviews, &comments);
        assert!(matches!(
            res,
            CheckResult::Outcome {
                outcome: RunOutcome::ChangesRequested,
                ref comment,
                ..
            } if comment.contains("Merge conflict")
                && comment.contains("lint")
                && comment.contains("@bob")
                && !comment.contains("@carol")
                && comment.contains("Handle empty input")
        ));
    }
}
