//! Typed enum state machines for `infinite-monkeys` statuses and kinds.
//!
//! Every enum serializes as `snake_case` JSON matching the historical wire format and SQLite column values,
//! while turning illegal status transitions into compile-time types and runtime `WorkError::Conflict` checks.

use std::fmt;

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use serde::{Deserialize, Serialize};

use crate::store::WorkError;

macro_rules! string_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident, label = $label:literal {
            $( $(#[$vmeta:meta])* $variant:ident => $text:literal ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        $vis enum $name {
            $( $(#[$vmeta])* $variant ),+
        }

        impl $name {
            /// All valid variants, in canonical order.
            #[cfg(test)]
            pub const ALL: &'static [Self] = &[ $( Self::$variant ),+ ];

            /// Returns the canonical `snake_case` string representation stored in SQLite and JSON.
            pub const fn as_str(&self) -> &'static str {
                match self {
                    $( Self::$variant => $text ),+
                }
            }

            /// Parses the canonical `snake_case` string representation.
            pub fn parse(value: &str) -> Result<Self, WorkError> {
                match value {
                    $( $text => Ok(Self::$variant), )+
                    _ => Err(WorkError::Invalid(format!(
                        "invalid {} '{value}'; expected one of: {}",
                        $label,
                        [ $( $text ),+ ].join(", ")
                    ))),
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromSql for $name {
            fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
                let text = value.as_str()?;
                Self::parse(text).map_err(|error| FromSqlError::Other(Box::new(error)))
            }
        }

        impl ToSql for $name {
            fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
                Ok(ToSqlOutput::from(self.as_str()))
            }
        }
    };
}

string_enum! {
    /// Lifecycle status for a Project.
    pub enum ProjectStatus, label = "project status" {
        Planned => "planned",
        Started => "started",
        Paused => "paused",
        Completed => "completed",
        Canceled => "canceled",
    }
}

string_enum! {
    /// Approval status for a Project plan.
    pub enum ApprovalStatus, label = "approval status" {
        Draft => "draft",
        Approved => "approved",
        ChangesRequested => "changes_requested",
    }
}

string_enum! {
    /// Trigger kind for a Schedule.
    pub enum ScheduleKind, label = "schedule kind" {
        Cron => "cron",
        Event => "event",
    }
}

string_enum! {
    /// Lifecycle event kind for an event-triggered Schedule.
    pub enum TriggerEventKind, label = "trigger event kind" {
        PlanApproved => "plan_approved",
        PlanChangesRequested => "plan_changes_requested",
        PlanCompleted => "plan_completed",
        CommentCreated => "comment_created",
    }
}

string_enum! {
    /// Origin format and signature scheme for an inbound Webhook.
    pub enum WebhookSource, label = "webhook source" {
        Generic => "generic",
        Github => "github",
        Linear => "linear",
    }
}

string_enum! {
    /// Outcome recorded when finishing a Run or matching a Workflow edge.
    pub enum RunOutcome, label = "outcome" {
        Done => "done",
        Approved => "approved",
        ChangesRequested => "changes_requested",
        Failed => "failed",
    }
}

string_enum! {
    /// Execution state machine for a durable Run.
    pub enum RunStatus, label = "run status" {
        Queued => "queued",
        Running => "running",
        Completing => "completing",
        Completed => "completed",
        Failed => "failed",
        Canceled => "canceled",
    }
}

impl RunStatus {
    /// Validates and returns the next state in the Run lifecycle.
    ///
    /// Legal transitions:
    /// - `Queued -> Running | Canceled`
    /// - `Running -> Queued | Running | Completing | Completed | Failed | Canceled`
    /// - `Completing -> Completed | Failed | Canceled`
    /// - Terminal states (`Completed`, `Failed`, `Canceled`) reject all transitions.
    pub fn transition(self, next: RunStatus) -> Result<RunStatus, WorkError> {
        match (self, next) {
            (Self::Queued, Self::Running | Self::Canceled)
            | (
                Self::Running,
                Self::Queued
                | Self::Running
                | Self::Completing
                | Self::Completed
                | Self::Failed
                | Self::Canceled,
            )
            | (Self::Completing, Self::Completed | Self::Failed | Self::Canceled) => Ok(next),
            _ => Err(WorkError::Conflict(format!(
                "cannot transition run status from '{self}' to '{next}'"
            ))),
        }
    }
}

string_enum! {
    /// Execution kind for a Workflow step.
    #[derive(Default)]
    pub enum StepKind, label = "step kind" {
        #[default]
        Agent => "agent",
        Wait => "wait",
        Check => "check",
        SubWorkflow => "sub_workflow",
        Swarm => "swarm",
    }
}

string_enum! {
    /// Built-in deterministic check executed directly by the server for a `StepKind::Check` step.
    pub enum BuiltinCheck, label = "builtin check" {
        HasPr => "has_pr",
        CreatePr => "create_pr",
        PrChecksGreen => "pr_checks_green",
        PrGate => "pr_gate",
        MergePr => "merge_pr",
    }
}

string_enum! {
    /// Execution state machine for a multi-agent Workflow run.
    pub enum WorkflowRunStatus, label = "workflow run status" {
        Running => "running",
        Waiting => "waiting",
        Completed => "completed",
        Failed => "failed",
        Paused => "paused",
        PausedMaxLoops => "paused_max_loops",
        PausedBudget => "paused_budget",
        Canceled => "canceled",
    }
}

impl WorkflowRunStatus {
    /// Validates and returns the next state in the Workflow run lifecycle.
    ///
    /// Legal transitions:
    /// - `Running -> Running | Waiting | Completed | Failed | Paused | PausedMaxLoops | PausedBudget | Canceled`
    /// - `Waiting -> Running | Waiting | Completed | Failed | Paused | PausedMaxLoops | PausedBudget | Canceled`
    /// - `Paused | PausedMaxLoops | PausedBudget | Failed -> Running | Canceled`
    /// - Terminal states (`Completed`, `Canceled`) reject all transitions.
    pub fn transition(self, next: WorkflowRunStatus) -> Result<WorkflowRunStatus, WorkError> {
        match (self, next) {
            (
                Self::Running | Self::Waiting,
                Self::Running
                | Self::Waiting
                | Self::Completed
                | Self::Failed
                | Self::Paused
                | Self::PausedMaxLoops
                | Self::PausedBudget
                | Self::Canceled,
            )
            | (
                Self::Paused | Self::PausedMaxLoops | Self::PausedBudget | Self::Failed,
                Self::Running | Self::Canceled,
            ) => Ok(next),
            _ => Err(WorkError::Conflict(format!(
                "cannot transition workflow run status from '{self}' to '{next}'"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_round_trip<T>(all: &[T])
    where
        T: Copy + Eq + fmt::Debug + fmt::Display + Serialize + for<'de> Deserialize<'de>,
    {
        for &item in all {
            let encoded = serde_json::to_string(&item).unwrap();
            let decoded: T = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, item);
            assert_eq!(encoded, format!("\"{item}\""));
        }
    }

    #[test]
    fn all_state_enums_round_trip_through_serde_display_and_parse() {
        assert_round_trip(ProjectStatus::ALL);
        assert_round_trip(ApprovalStatus::ALL);
        assert_round_trip(ScheduleKind::ALL);
        assert_round_trip(TriggerEventKind::ALL);
        assert_round_trip(WebhookSource::ALL);
        assert_round_trip(RunOutcome::ALL);
        assert_round_trip(RunStatus::ALL);
        assert_round_trip(StepKind::ALL);
        assert_round_trip(BuiltinCheck::ALL);
        assert_round_trip(WorkflowRunStatus::ALL);

        for &s in ProjectStatus::ALL {
            assert_eq!(ProjectStatus::parse(s.as_str()).unwrap(), s);
        }
        for &s in ApprovalStatus::ALL {
            assert_eq!(ApprovalStatus::parse(s.as_str()).unwrap(), s);
        }
        for &s in ScheduleKind::ALL {
            assert_eq!(ScheduleKind::parse(s.as_str()).unwrap(), s);
        }
        for &s in TriggerEventKind::ALL {
            assert_eq!(TriggerEventKind::parse(s.as_str()).unwrap(), s);
        }
        for &s in WebhookSource::ALL {
            assert_eq!(WebhookSource::parse(s.as_str()).unwrap(), s);
        }
        for &s in RunOutcome::ALL {
            assert_eq!(RunOutcome::parse(s.as_str()).unwrap(), s);
        }
        for &s in RunStatus::ALL {
            assert_eq!(RunStatus::parse(s.as_str()).unwrap(), s);
        }
        for &s in StepKind::ALL {
            assert_eq!(StepKind::parse(s.as_str()).unwrap(), s);
        }
        for &s in BuiltinCheck::ALL {
            assert_eq!(BuiltinCheck::parse(s.as_str()).unwrap(), s);
        }
        for &s in WorkflowRunStatus::ALL {
            assert_eq!(WorkflowRunStatus::parse(s.as_str()).unwrap(), s);
        }

        // Spot-check snake_case wire format spellings.
        assert_eq!(
            ApprovalStatus::ChangesRequested.as_str(),
            "changes_requested"
        );
        assert_eq!(ScheduleKind::Cron.as_str(), "cron");
        assert_eq!(ScheduleKind::Event.as_str(), "event");
        assert_eq!(TriggerEventKind::PlanApproved.as_str(), "plan_approved");
        assert_eq!(TriggerEventKind::PlanCompleted.as_str(), "plan_completed");
        assert_eq!(TriggerEventKind::CommentCreated.as_str(), "comment_created");
        assert_eq!(WebhookSource::Generic.as_str(), "generic");
        assert_eq!(WebhookSource::Github.as_str(), "github");
        assert_eq!(WebhookSource::Linear.as_str(), "linear");
        assert_eq!(RunOutcome::ChangesRequested.as_str(), "changes_requested");
        assert_eq!(StepKind::Agent.as_str(), "agent");
        assert_eq!(StepKind::Wait.as_str(), "wait");
        assert_eq!(StepKind::Check.as_str(), "check");
        assert_eq!(StepKind::SubWorkflow.as_str(), "sub_workflow");
        assert_eq!(StepKind::Swarm.as_str(), "swarm");
        assert_eq!(StepKind::default(), StepKind::Agent);
        assert_eq!(BuiltinCheck::HasPr.as_str(), "has_pr");
        assert_eq!(BuiltinCheck::CreatePr.as_str(), "create_pr");
        assert_eq!(BuiltinCheck::PrChecksGreen.as_str(), "pr_checks_green");
        assert_eq!(BuiltinCheck::PrGate.as_str(), "pr_gate");
        assert_eq!(BuiltinCheck::MergePr.as_str(), "merge_pr");
        assert_eq!(WorkflowRunStatus::Waiting.as_str(), "waiting");
        assert_eq!(
            WorkflowRunStatus::PausedMaxLoops.as_str(),
            "paused_max_loops"
        );
        assert_eq!(WorkflowRunStatus::PausedBudget.as_str(), "paused_budget");

        // Invalid values are rejected with WorkError::Invalid.
        assert!(matches!(
            ProjectStatus::parse("shipped"),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            ApprovalStatus::parse("pending"),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            ScheduleKind::parse("state_transition"),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            TriggerEventKind::parse("issue_created"),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            WebhookSource::parse("gitlab"),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            RunOutcome::parse("unknown"),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            RunStatus::parse("paused"),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            StepKind::parse("human"),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            BuiltinCheck::parse("always_true"),
            Err(WorkError::Invalid(_))
        ));
        assert!(matches!(
            WorkflowRunStatus::parse("queued"),
            Err(WorkError::Invalid(_))
        ));
    }

    #[test]
    fn run_status_transition_matrix_allows_only_legal_edges() {
        use RunStatus::*;
        for &from in RunStatus::ALL {
            for &to in RunStatus::ALL {
                let expected = matches!(
                    (from, to),
                    (Queued, Running | Canceled)
                        | (
                            Running,
                            Queued | Running | Completing | Completed | Failed | Canceled
                        )
                        | (Completing, Completed | Failed | Canceled)
                );
                let result = from.transition(to);
                if expected {
                    assert_eq!(result.unwrap(), to, "expected {from} -> {to} to succeed");
                } else {
                    assert!(
                        matches!(result, Err(WorkError::Conflict(_))),
                        "expected {from} -> {to} to fail with Conflict, got {result:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn workflow_run_status_transition_matrix_allows_only_legal_edges() {
        use WorkflowRunStatus::*;
        for &from in WorkflowRunStatus::ALL {
            for &to in WorkflowRunStatus::ALL {
                let expected = matches!(
                    (from, to),
                    (
                        Running | Waiting,
                        Running
                            | Waiting
                            | Completed
                            | Failed
                            | Paused
                            | PausedMaxLoops
                            | PausedBudget
                            | Canceled
                    ) | (
                        Paused | PausedMaxLoops | PausedBudget | Failed,
                        Running | Canceled
                    )
                );
                let result = from.transition(to);
                if expected {
                    assert_eq!(result.unwrap(), to, "expected {from} -> {to} to succeed");
                } else {
                    assert!(
                        matches!(result, Err(WorkError::Conflict(_))),
                        "expected {from} -> {to} to fail with Conflict, got {result:?}"
                    );
                }
            }
        }
    }
}
