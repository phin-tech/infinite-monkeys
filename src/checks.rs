//! Built-in deterministic checks executed directly by the server for `StepKind::Check` workflow steps.

use serde::Deserialize;

use crate::checklist;
use crate::state::{BuiltinCheck, LinkKind, RunOutcome};
use crate::store::{Issue, Project, Store, WorkError};

const GITHUB_API_BASE: &str = "https://api.github.com";
const USER_AGENT: &str = "infinite-monkeys";

/// Outcome of running a built-in check step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckResult {
    Outcome {
        outcome: RunOutcome,
        comment: String,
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
}

#[derive(Debug, Deserialize)]
struct CreatePrResponse {
    html_url: String,
}

/// Executes `check` against `issue` using store state and, when required, the GitHub REST API.
pub fn run_builtin_check(
    store: &Store,
    check: BuiltinCheck,
    issue: &Issue,
    actor: &str,
    now: i64,
) -> Result<CheckResult, WorkError> {
    match check {
        BuiltinCheck::HasPr => check_has_pr(store, issue),
        BuiltinCheck::CriteriaComplete => Ok(check_criteria_complete(issue)),
        BuiltinCheck::HasVerification => Ok(check_has_verification(issue)),
        BuiltinCheck::NoOpenBlockers => check_no_open_blockers(store, issue),
        BuiltinCheck::PrChecksGreen => check_pr_checks_green(store, issue),
        BuiltinCheck::CreatePr => check_create_pr(store, issue, actor, now),
        BuiltinCheck::MilestoneComplete => check_milestone_complete(store, issue),
    }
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

fn find_attached_pr(
    store: &Store,
    issue_id: &str,
) -> Result<Option<(String, GithubPrRef)>, WorkError> {
    for attachment in store.attachments(issue_id)? {
        if let Some(parsed) = parse_github_pr_url(&attachment.url) {
            return Ok(Some((attachment.url, parsed)));
        }
    }
    Ok(None)
}

/// Parses `owner/repo` or `https://github.com/<owner>/<repo>` (stripping optional `.git`, trailing `/`, query, fragment).
pub fn parse_github_repo(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rest = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .unwrap_or(trimmed);
    if rest.contains("://") {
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

fn find_attached_branch(
    store: &Store,
    issue_id: &str,
    project: Option<&Project>,
) -> Result<Option<(String, GithubBranchRef)>, WorkError> {
    let project_repo = project
        .and_then(|p| p.repo.as_deref())
        .and_then(parse_github_repo);
    for attachment in store.attachments(issue_id)? {
        if let Some(parsed) = parse_github_branch_url(&attachment.url) {
            return Ok(Some((attachment.url, parsed)));
        }
        if let Some(branch_raw) = attachment.url.trim().strip_prefix("branch:") {
            let branch = branch_raw.trim().to_string();
            if !branch.is_empty()
                && let Some((ref owner, ref repo)) = project_repo
            {
                return Ok(Some((
                    attachment.url,
                    GithubBranchRef {
                        owner: owner.clone(),
                        repo: repo.clone(),
                        branch,
                    },
                )));
            }
        }
    }
    Ok(None)
}

fn check_has_pr(store: &Store, issue: &Issue) -> Result<CheckResult, WorkError> {
    if let Some((url, _)) = find_attached_pr(store, &issue.id)? {
        return Ok(CheckResult::Outcome {
            outcome: RunOutcome::Done,
            comment: format!("PR attached: {url}"),
        });
    }
    Ok(CheckResult::Outcome {
        outcome: RunOutcome::ChangesRequested,
        comment: "No GitHub PR URL is attached to this issue yet. Push your branch, open a PR, and attach the PR URL.".to_string(),
    })
}

fn check_criteria_complete(issue: &Issue) -> CheckResult {
    let boxes = checklist::checkboxes(&issue.body);
    if boxes.is_empty() {
        return CheckResult::Outcome {
            outcome: RunOutcome::Done,
            comment: "No checklist items found in the issue body.".to_string(),
        };
    }
    let unticked: Vec<String> = boxes
        .iter()
        .filter(|item| !item.ticked)
        .map(|item| format!("- [ ] {}", item.text))
        .collect();
    if unticked.is_empty() {
        CheckResult::Outcome {
            outcome: RunOutcome::Done,
            comment: format!("All {} checklist item(s) are complete.", boxes.len()),
        }
    } else {
        CheckResult::Outcome {
            outcome: RunOutcome::ChangesRequested,
            comment: format!(
                "{} checklist item(s) remain unchecked:\n{}",
                unticked.len(),
                unticked.join("\n")
            ),
        }
    }
}

fn check_has_verification(issue: &Issue) -> CheckResult {
    if !issue.verification.trim().is_empty() {
        CheckResult::Outcome {
            outcome: RunOutcome::Done,
            comment: "Verification notes recorded.".to_string(),
        }
    } else {
        CheckResult::Outcome {
            outcome: RunOutcome::ChangesRequested,
            comment: "No verification notes recorded on this issue yet.".to_string(),
        }
    }
}

fn check_milestone_complete(store: &Store, issue: &Issue) -> Result<CheckResult, WorkError> {
    let Some(milestone_id) = issue.milestone.as_deref() else {
        return Ok(CheckResult::Outcome {
            outcome: RunOutcome::Done,
            comment: "Issue is not assigned to a milestone.".to_string(),
        });
    };
    let Some(project_id) = issue.project.as_deref() else {
        return Ok(CheckResult::Outcome {
            outcome: RunOutcome::Done,
            comment: "Issue is not assigned to a project.".to_string(),
        });
    };
    let issues = store.project_issues_filtered(project_id, false)?;
    let remaining: Vec<String> = issues
        .into_iter()
        .filter(|i| {
            i.id != issue.id && i.milestone.as_deref() == Some(milestone_id) && i.state.is_open()
        })
        .map(|i| i.id)
        .collect();
    if remaining.is_empty() {
        Ok(CheckResult::Outcome {
            outcome: RunOutcome::Done,
            comment: format!("All tasks in milestone {milestone_id} are complete."),
        })
    } else {
        Ok(CheckResult::Outcome {
            outcome: RunOutcome::ChangesRequested,
            comment: format!(
                "Milestone {milestone_id} still has {} open task(s): {}",
                remaining.len(),
                remaining.join(", ")
            ),
        })
    }
}

fn check_no_open_blockers(store: &Store, issue: &Issue) -> Result<CheckResult, WorkError> {
    let mut open_blockers = Vec::new();
    for link in store.links_for_issue(&issue.id)? {
        if link.kind == LinkKind::Blocks && link.other == issue.id {
            let blocker = store.issue(&link.issue)?;
            if blocker.state.is_open() {
                open_blockers.push(blocker.id);
            }
        }
    }
    if open_blockers.is_empty() {
        Ok(CheckResult::Outcome {
            outcome: RunOutcome::Done,
            comment: "No open blockers.".to_string(),
        })
    } else {
        Ok(CheckResult::Outcome {
            outcome: RunOutcome::Failed,
            comment: format!("Open blocker(s) remain: {}", open_blockers.join(", ")),
        })
    }
}

fn check_pr_checks_green(store: &Store, issue: &Issue) -> Result<CheckResult, WorkError> {
    let Some((url, pr)) = find_attached_pr(store, &issue.id)? else {
        return Ok(CheckResult::Outcome {
            outcome: RunOutcome::ChangesRequested,
            comment: "No GitHub PR URL is attached to this issue yet. Push your branch, open a PR, and attach the PR URL.".to_string(),
        });
    };

    let token = match crate::github::token_for_repo(&pr.owner, &pr.repo) {
        Ok(token) => token,
        Err(message) => {
            return Ok(CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!(
                    "Failed to obtain GitHub auth token for {}/{}: {message}",
                    pr.owner, pr.repo
                ),
            });
        }
    };
    let pr_endpoint = format!(
        "{GITHUB_API_BASE}/repos/{}/{}/pulls/{}",
        pr.owner, pr.repo, pr.number
    );
    let pr_data: PrResponse = match github_get_json(&pr_endpoint, token.as_deref()) {
        Ok(data) => data,
        Err(message) => {
            return Ok(CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!("Failed to fetch PR metadata for {url}: {message}"),
            });
        }
    };

    let checks_endpoint = format!(
        "{GITHUB_API_BASE}/repos/{}/{}/commits/{}/check-runs",
        pr.owner, pr.repo, pr_data.head.sha
    );
    let checks_data: CheckRunsResponse = match github_get_json(&checks_endpoint, token.as_deref()) {
        Ok(data) => data,
        Err(message) => {
            return Ok(CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!(
                    "Failed to fetch check runs for commit {}: {message}",
                    pr_data.head.sha
                ),
            });
        }
    };

    if checks_data.check_runs.is_empty() {
        return Ok(CheckResult::Pending {
            comment: format!(
                "No GitHub check runs reported yet for {}; waiting for CI to start.",
                pr_data.head.sha
            ),
        });
    }

    let mut failing = Vec::new();
    let mut pending = Vec::new();
    for run in &checks_data.check_runs {
        if run.status != "completed" {
            pending.push(format!("{} ({})", run.name, run.status));
            continue;
        }
        let conclusion = run.conclusion.as_deref().unwrap_or("unknown");
        if !matches!(conclusion, "success" | "neutral" | "skipped") {
            failing.push(format!("{} ({conclusion})", run.name));
        }
    }

    if !failing.is_empty() {
        Ok(CheckResult::Outcome {
            outcome: RunOutcome::ChangesRequested,
            comment: format!("GitHub check(s) failed: {}", failing.join(", ")),
        })
    } else if !pending.is_empty() {
        Ok(CheckResult::Pending {
            comment: format!("GitHub check(s) still running: {}", pending.join(", ")),
        })
    } else {
        Ok(CheckResult::Outcome {
            outcome: RunOutcome::Done,
            comment: format!(
                "All {} GitHub check run(s) passed for {}.",
                checks_data.check_runs.len(),
                pr_data.head.sha
            ),
        })
    }
}

fn check_create_pr(
    store: &Store,
    issue: &Issue,
    actor: &str,
    now: i64,
) -> Result<CheckResult, WorkError> {
    let project = issue
        .project
        .as_deref()
        .and_then(|id| store.project(id).ok());
    let base_branch = project
        .as_ref()
        .map(|p| p.default_branch.as_str())
        .filter(|b| !b.trim().is_empty())
        .unwrap_or("main");
    let Some((_, branch)) = find_attached_branch(store, &issue.id, project.as_ref())? else {
        return Ok(CheckResult::Outcome {
            outcome: RunOutcome::Failed,
            comment: "No GitHub branch URL (https://github.com/<owner>/<repo>/tree/<branch>) or branch:<name> attachment (with project repo set) is attached to this issue.".to_string(),
        });
    };

    let token = match crate::github::token_for_repo(&branch.owner, &branch.repo) {
        Ok(Some(token)) => token,
        Ok(None) => {
            return Ok(CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: "GitHub authentication is not configured; set either MONKEYS_GITHUB_APP_ID + MONKEYS_GITHUB_APP_PRIVATE_KEY_FILE, MONKEYS_GITHUB_TOKEN, or MONKEYS_GITHUB_CLI=1 (to use `gh auth token`) to open a GitHub pull request.".to_string(),
            });
        }
        Err(message) => {
            return Ok(CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!(
                    "Failed to obtain GitHub auth token for {}/{}: {message}",
                    branch.owner, branch.repo
                ),
            });
        }
    };

    let body = if issue.verification.trim().is_empty() {
        issue.body.clone()
    } else if issue.body.trim().is_empty() {
        format!("## Verification\n{}", issue.verification.trim())
    } else {
        format!(
            "{}\n\n## Verification\n{}",
            issue.body.trim_end(),
            issue.verification.trim()
        )
    };

    let endpoint = format!(
        "{GITHUB_API_BASE}/repos/{}/{}/pulls",
        branch.owner, branch.repo
    );
    let payload = serde_json::json!({
        "title": issue.title,
        "head": branch.branch,
        "base": base_branch,
        "body": body,
    });

    let mut response = match ureq::post(&endpoint)
        .header("Authorization", &format!("Bearer {token}"))
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .send_json(&payload)
    {
        Ok(resp) => resp,
        Err(error) => {
            return Ok(CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!("Failed to create GitHub PR via {endpoint}: {error}"),
            });
        }
    };

    let created: CreatePrResponse = match response.body_mut().read_json() {
        Ok(data) => data,
        Err(error) => {
            return Ok(CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                comment: format!("GitHub returned an invalid PR response: {error}"),
            });
        }
    };

    match store.attach_url(&issue.id, &created.html_url, "Pull Request", actor, now) {
        Ok(_) | Err(WorkError::Conflict(_)) => {}
        Err(err) => return Err(err),
    }

    Ok(CheckResult::Outcome {
        outcome: RunOutcome::Done,
        comment: format!("Opened PR: {}", created.html_url),
    })
}

fn github_get_json<T: for<'de> Deserialize<'de>>(
    url: &str,
    token: Option<&str>,
) -> Result<T, String> {
    let mut request = ureq::get(url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json");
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
    use crate::state::{IssueState, LinkKind};
    use crate::store::IssuePatch;

    #[test]
    fn github_pr_and_branch_url_parsers_handle_valid_and_invalid_urls() {
        assert_eq!(
            parse_github_pr_url("https://github.com/phin-tech/infinite-monkeys/pull/42"),
            Some(GithubPrRef {
                owner: "phin-tech".to_string(),
                repo: "infinite-monkeys".to_string(),
                number: 42,
            })
        );
        assert_eq!(
            parse_github_pr_url("https://github.com/org/repo/pull/7/files?diff=split#top"),
            Some(GithubPrRef {
                owner: "org".to_string(),
                repo: "repo".to_string(),
                number: 7,
            })
        );
        assert_eq!(
            parse_github_pr_url("https://github.com/org/repo/issues/7"),
            None
        );
        assert_eq!(
            parse_github_pr_url("https://github.com/org/repo/pull/0"),
            None
        );
        assert_eq!(
            parse_github_pr_url("https://gitlab.com/org/repo/pull/7"),
            None
        );

        assert_eq!(
            parse_github_branch_url("https://github.com/phin-tech/infinite-monkeys/tree/main"),
            Some(GithubBranchRef {
                owner: "phin-tech".to_string(),
                repo: "infinite-monkeys".to_string(),
                branch: "main".to_string(),
            })
        );
        assert_eq!(
            parse_github_branch_url(
                "https://github.com/phin-tech/infinite-monkeys/tree/feature/builtin-checks?tab=1"
            ),
            Some(GithubBranchRef {
                owner: "phin-tech".to_string(),
                repo: "infinite-monkeys".to_string(),
                branch: "feature/builtin-checks".to_string(),
            })
        );
        assert_eq!(
            parse_github_branch_url("https://github.com/org/repo/tree/"),
            None
        );
        assert_eq!(
            parse_github_branch_url("https://github.com/org/repo/blob/main/README.md"),
            None
        );
    }

    #[test]
    fn has_pr_check_requires_an_attached_github_pr_url() {
        let store = Store::in_memory().unwrap();
        let issue = store.create_issue("Ship checks", "", 1_000).unwrap();

        let missing =
            run_builtin_check(&store, BuiltinCheck::HasPr, &issue, "builtin-check", 1_010).unwrap();
        assert!(matches!(
            missing,
            CheckResult::Outcome {
                outcome: RunOutcome::ChangesRequested,
                ref comment,
            } if comment.contains("No GitHub PR URL")
        ));

        // Non-PR URL does not satisfy the check.
        store
            .attach_url(
                &issue.id,
                "https://github.com/org/repo/issues/5",
                "Issue",
                "builder",
                1_020,
            )
            .unwrap();
        let still_missing =
            run_builtin_check(&store, BuiltinCheck::HasPr, &issue, "builtin-check", 1_030).unwrap();
        assert!(matches!(
            still_missing,
            CheckResult::Outcome {
                outcome: RunOutcome::ChangesRequested,
                ..
            }
        ));

        let pr_url = "https://github.com/org/repo/pull/12";
        store
            .attach_url(&issue.id, pr_url, "PR", "builder", 1_040)
            .unwrap();
        let ok =
            run_builtin_check(&store, BuiltinCheck::HasPr, &issue, "builtin-check", 1_050).unwrap();
        assert!(matches!(
            ok,
            CheckResult::Outcome {
                outcome: RunOutcome::Done,
                ref comment,
            } if comment.contains(pr_url)
        ));
    }

    #[test]
    fn criteria_complete_check_lists_unticked_checkboxes_and_passes_when_done_or_empty() {
        let store = Store::in_memory().unwrap();
        let empty = store.create_issue("No boxes", "Plain body", 1_000).unwrap();
        assert!(matches!(
            run_builtin_check(
                &store,
                BuiltinCheck::CriteriaComplete,
                &empty,
                "builtin-check",
                1_010
            )
            .unwrap(),
            CheckResult::Outcome {
                outcome: RunOutcome::Done,
                ..
            }
        ));

        let partial = store
            .create_issue(
                "With boxes",
                "- [x] Design\n- [ ] Tests\n- [ ] Docs\n",
                1_020,
            )
            .unwrap();
        let fail = run_builtin_check(
            &store,
            BuiltinCheck::CriteriaComplete,
            &partial,
            "builtin-check",
            1_030,
        )
        .unwrap();
        assert!(matches!(
            fail,
            CheckResult::Outcome {
                outcome: RunOutcome::ChangesRequested,
                ref comment,
            } if comment.contains("Tests") && comment.contains("Docs") && !comment.contains("Design")
        ));

        let (completed, _) = store
            .update_issue(
                &partial.id,
                &IssuePatch {
                    body: Some("- [x] Design\n- [x] Tests\n- [X] Docs\n".to_string()),
                    ..IssuePatch::default()
                },
                1_040,
            )
            .unwrap();
        assert!(matches!(
            run_builtin_check(
                &store,
                BuiltinCheck::CriteriaComplete,
                &completed,
                "builtin-check",
                1_050
            )
            .unwrap(),
            CheckResult::Outcome {
                outcome: RunOutcome::Done,
                ..
            }
        ));
    }

    #[test]
    fn has_verification_check_requires_non_whitespace_verification_notes() {
        let store = Store::in_memory().unwrap();
        let issue = store.create_issue("Verify me", "", 1_000).unwrap();
        assert!(matches!(
            run_builtin_check(
                &store,
                BuiltinCheck::HasVerification,
                &issue,
                "builtin-check",
                1_010
            )
            .unwrap(),
            CheckResult::Outcome {
                outcome: RunOutcome::ChangesRequested,
                ..
            }
        ));

        let (whitespace, _) = store
            .update_issue(
                &issue.id,
                &IssuePatch {
                    verification: Some("   \n\t ".to_string()),
                    ..IssuePatch::default()
                },
                1_020,
            )
            .unwrap();
        assert!(matches!(
            run_builtin_check(
                &store,
                BuiltinCheck::HasVerification,
                &whitespace,
                "builtin-check",
                1_030
            )
            .unwrap(),
            CheckResult::Outcome {
                outcome: RunOutcome::ChangesRequested,
                ..
            }
        ));

        let (verified, _) = store
            .update_issue(
                &issue.id,
                &IssuePatch {
                    verification: Some("cargo test passed".to_string()),
                    ..IssuePatch::default()
                },
                1_040,
            )
            .unwrap();
        assert!(matches!(
            run_builtin_check(
                &store,
                BuiltinCheck::HasVerification,
                &verified,
                "builtin-check",
                1_050
            )
            .unwrap(),
            CheckResult::Outcome {
                outcome: RunOutcome::Done,
                ..
            }
        ));
    }

    #[test]
    fn no_open_blockers_check_fails_for_open_incoming_blockers_and_ignores_outgoing_or_closed() {
        let store = Store::in_memory().unwrap();
        let blocker = store.create_issue("Blocker", "", 1_000).unwrap();
        let target = store.create_issue("Target", "", 1_000).unwrap();
        let downstream = store.create_issue("Downstream", "", 1_000).unwrap();

        // Outgoing block does not block `target`.
        store
            .add_link(&target.id, &downstream.id, LinkKind::Blocks)
            .unwrap();
        assert!(matches!(
            run_builtin_check(
                &store,
                BuiltinCheck::NoOpenBlockers,
                &target,
                "builtin-check",
                1_010
            )
            .unwrap(),
            CheckResult::Outcome {
                outcome: RunOutcome::Done,
                ..
            }
        ));

        // Incoming open blocker causes Failed with blocker ID.
        store
            .add_link(&blocker.id, &target.id, LinkKind::Blocks)
            .unwrap();
        let blocked = run_builtin_check(
            &store,
            BuiltinCheck::NoOpenBlockers,
            &target,
            "builtin-check",
            1_020,
        )
        .unwrap();
        assert!(matches!(
            blocked,
            CheckResult::Outcome {
                outcome: RunOutcome::Failed,
                ref comment,
            } if comment.contains(&blocker.id)
        ));

        // Closing the blocker makes the check pass.
        store
            .update_issue(
                &blocker.id,
                &IssuePatch {
                    state: Some(IssueState::Done),
                    ..IssuePatch::default()
                },
                1_030,
            )
            .unwrap();
        assert!(matches!(
            run_builtin_check(
                &store,
                BuiltinCheck::NoOpenBlockers,
                &target,
                "builtin-check",
                1_040
            )
            .unwrap(),
            CheckResult::Outcome {
                outcome: RunOutcome::Done,
                ..
            }
        ));
    }

    #[test]
    fn parse_github_repo_and_create_pr_branch_resolution_use_project_repo() {
        assert_eq!(
            parse_github_repo("phin-tech/infinite-monkeys"),
            Some(("phin-tech".to_string(), "infinite-monkeys".to_string()))
        );
        assert_eq!(
            parse_github_repo("https://github.com/phin-tech/infinite-monkeys.git/"),
            Some(("phin-tech".to_string(), "infinite-monkeys".to_string()))
        );
        assert_eq!(
            parse_github_repo("https://github.com/phin-tech/infinite-monkeys?tab=readme"),
            Some(("phin-tech".to_string(), "infinite-monkeys".to_string()))
        );
        assert_eq!(parse_github_repo(""), None);
        assert_eq!(parse_github_repo("just-a-repo"), None);
        assert_eq!(parse_github_repo("https://gitlab.com/org/repo"), None);
        assert_eq!(
            parse_github_repo("https://github.com/org/repo/tree/main"),
            None
        );

        let store = Store::in_memory().unwrap();
        let project = store
            .create_project_with_repo(
                "Monkeys",
                "",
                "",
                Some("phin-tech/infinite-monkeys"),
                Some("develop"),
                "sam",
                1_000,
            )
            .unwrap();
        let issue = store
            .create_issue_in(
                &crate::store::IssueDraft {
                    title: "Branch attachment test",
                    project: Some(&project.id),
                    ..crate::store::IssueDraft::default()
                },
                1_000,
            )
            .unwrap();

        // Plain branch attachment fails without project repo, succeeds with it.
        store
            .attach_url(
                &issue.id,
                "branch:feature/project-repo",
                "Branch",
                "builder",
                1_010,
            )
            .unwrap();
        assert_eq!(find_attached_branch(&store, &issue.id, None).unwrap(), None);
        let (_, resolved) = find_attached_branch(&store, &issue.id, Some(&project))
            .unwrap()
            .unwrap();
        assert_eq!(
            resolved,
            GithubBranchRef {
                owner: "phin-tech".to_string(),
                repo: "infinite-monkeys".to_string(),
                branch: "feature/project-repo".to_string(),
            }
        );

        // create_pr resolves the branch from project.repo before checking GitHub auth env vars.
        let check_res = run_builtin_check(
            &store,
            BuiltinCheck::CreatePr,
            &issue,
            "builtin-check",
            1_020,
        )
        .unwrap();
        let has_github_auth_env = [
            "MONKEYS_GITHUB_TOKEN",
            "MONKEYS_GITHUB_APP_ID",
            "MONKEYS_GITHUB_APP_PRIVATE_KEY_FILE",
        ]
        .iter()
        .any(|var| {
            std::env::var(var)
                .ok()
                .is_some_and(|value| !value.trim().is_empty())
        });
        if !has_github_auth_env {
            assert!(matches!(
                check_res,
                CheckResult::Outcome {
                    outcome: RunOutcome::Failed,
                    ref comment,
                } if comment.contains("MONKEYS_GITHUB_APP_ID")
                    && comment.contains("MONKEYS_GITHUB_APP_PRIVATE_KEY_FILE")
                    && comment.contains("MONKEYS_GITHUB_TOKEN")
            ));
        }

        // Full GitHub tree URL works even without a project.
        let standalone = store.create_issue("Standalone", "", 1_030).unwrap();
        store
            .attach_url(
                &standalone.id,
                "https://github.com/org/other/tree/feat/url",
                "Branch",
                "builder",
                1_040,
            )
            .unwrap();
        let (_, from_url) = find_attached_branch(&store, &standalone.id, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            from_url,
            GithubBranchRef {
                owner: "org".to_string(),
                repo: "other".to_string(),
                branch: "feat/url".to_string(),
            }
        );
    }
}
