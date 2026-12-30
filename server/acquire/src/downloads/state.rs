//! Task and attempt states.
//!
//! The persisted vocabulary mirrors the `download_tasks.status` CHECK
//! exactly; `retrying` and `awaiting_review` stay SSE-only signals and are
//! never written. Terminal states have no outgoing edges:
//! a retry always spawns a fresh task carrying `retry_count + 1` while the
//! original stays terminal for audit.

/// Persisted download-task status.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Created but never enqueued; startup re-dispatches these.
    Queued,
    /// Transfers are polling against the download client.
    Downloading,
    /// Files landed; import and verification own the task now.
    Processing,
    /// Every transfer landed and imported.
    Completed,
    /// Landed short of the full release; still counts as landed.
    Partial,
    /// Terminal failure; auto-retry may spawn a successor task.
    Failed,
    /// Cancelled by operator or request withdrawal.
    Cancelled,
}

impl TaskStatus {
    /// All seven persisted statuses in lifecycle order.
    pub const ALL: [TaskStatus; 7] = [
        TaskStatus::Queued,
        TaskStatus::Downloading,
        TaskStatus::Processing,
        TaskStatus::Completed,
        TaskStatus::Partial,
        TaskStatus::Failed,
        TaskStatus::Cancelled,
    ];

    /// Wire string stored in `download_tasks.status`.
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Queued => "queued",
            TaskStatus::Downloading => "downloading",
            TaskStatus::Processing => "processing",
            TaskStatus::Completed => "completed",
            TaskStatus::Partial => "partial",
            TaskStatus::Failed => "failed",
            TaskStatus::Cancelled => "cancelled",
        }
    }

    /// Parse a status read back from SQLite.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "queued" => Some(TaskStatus::Queued),
            "downloading" => Some(TaskStatus::Downloading),
            "processing" => Some(TaskStatus::Processing),
            "completed" => Some(TaskStatus::Completed),
            "partial" => Some(TaskStatus::Partial),
            "failed" => Some(TaskStatus::Failed),
            "cancelled" => Some(TaskStatus::Cancelled),
            _ => None,
        }
    }

    /// True once the task has reached a final state.
    pub fn is_terminal(self) -> bool {
        is_terminal(self.as_str())
    }
}

/// Attempt-journal state. Mirrors the `download_attempts.state` CHECK.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttemptState {
    /// Candidate handed off; the client has not confirmed materialization.
    Acquiring,
    /// Source files exist and the acquisition still needs them.
    InUse,
    /// Terminal result settled; source cleanup is owed.
    CleanupPending,
    /// Workspace gone; client-side records may remain.
    WorkspaceRemoved,
    /// Cleanup debt fully paid.
    Complete,
    /// Kept on purpose (held for review, or preserved on failure).
    Preserved,
    /// Needs an operator: unsafe to clean automatically.
    NeedsAttention,
}

droppedneedle_kernel::spelled!(AttemptState {
    Acquiring => "acquiring",
    InUse => "in_use",
    CleanupPending => "cleanup_pending",
    WorkspaceRemoved => "workspace_removed",
    Complete => "complete",
    Preserved => "preserved",
    NeedsAttention => "needs_attention",
});

/// What cleanup does with an attempt's files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttemptDisposition {
    /// Not settled yet.
    Undecided,
    /// Removed from the download client.
    Discard,
    /// Kept on purpose.
    Preserve,
}

droppedneedle_kernel::spelled!(AttemptDisposition {
    Undecided => "undecided",
    Discard => "discard",
    Preserve => "preserve",
});

/// True for `completed`, `partial`, `failed`, `cancelled`.
///
/// Accepts the wire string so bare database values work without parsing.
pub fn is_terminal(status: &str) -> bool {
    matches!(status, "completed" | "partial" | "failed" | "cancelled")
}

/// Whether `from -> to` is a defined transition.
///
/// Advisory only: the store never rejects a write for a
/// missing edge, because a wrongly narrow map would block a legitimate
/// flow. Tests and reviewers use this to assert legality instead.
pub fn can_transition(from: TaskStatus, to: TaskStatus) -> bool {
    match from {
        TaskStatus::Queued => matches!(
            to,
            TaskStatus::Downloading | TaskStatus::Failed | TaskStatus::Cancelled
        ),
        // Downloading/Processing fall back to Queued when the poll pass
        // finds no pollable attempt or fails an attempt over; Queued fails
        // directly when no source can serve the release.
        TaskStatus::Downloading => matches!(
            to,
            TaskStatus::Queued
                | TaskStatus::Processing
                | TaskStatus::Failed
                | TaskStatus::Cancelled
        ),
        TaskStatus::Processing => matches!(
            to,
            TaskStatus::Queued
                | TaskStatus::Completed
                | TaskStatus::Partial
                | TaskStatus::Failed
                | TaskStatus::Cancelled
        ),
        // Terminal states have no outgoing transitions; a retry creates a
        // new task. (The transient SSE-only `retrying` / `awaiting_review`
        // signals are not representable here by design.)
        TaskStatus::Completed
        | TaskStatus::Partial
        | TaskStatus::Failed
        | TaskStatus::Cancelled => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exactly completed, partial, failed and cancelled are terminal (as the
    /// stores read the stored string), they have no outgoing edge, and the
    /// happy path from queued to completed exists.
    #[test]
    fn task_state_edges() {
        for status in ["completed", "partial", "failed", "cancelled"] {
            assert!(is_terminal(status), "{status} is terminal");
        }
        for status in ["queued", "downloading", "processing"] {
            assert!(!is_terminal(status), "{status} is not terminal");
        }
        for from in TaskStatus::ALL {
            if from.is_terminal() {
                for to in TaskStatus::ALL {
                    assert!(!can_transition(from, to), "{from:?} -> {to:?}");
                }
            }
        }
        assert!(can_transition(TaskStatus::Queued, TaskStatus::Downloading));
        assert!(can_transition(
            TaskStatus::Downloading,
            TaskStatus::Processing
        ));
        assert!(can_transition(
            TaskStatus::Processing,
            TaskStatus::Completed
        ));
    }
}
