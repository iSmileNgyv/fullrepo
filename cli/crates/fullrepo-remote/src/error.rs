//! Error type for all remote operations.

use crate::id::CommitId;
use crate::pack::PackError;

/// Error raised by the local object store behind [`crate::flows::LocalObjects`].
pub type LocalError = Box<dyn std::error::Error + Send + Sync + 'static>;

#[derive(Debug, thiserror::Error)]
pub enum RemoteError {
    /// The remote branch moved: either the server answered 409 `non_fast_forward`, or the
    /// client rejected the push locally because the remote tip is not an ancestor of (or is
    /// unknown to) the local head.
    #[error("{}", nff_message(.current_head, *.local))]
    NonFastForward {
        current_head: Option<CommitId>,
        /// True if detected by the client before sending anything.
        local: bool,
    },
    /// The server reported missing objects/parents or an invalid path (422), or a download
    /// referenced objects the server does not have (404 `object_not_found`).
    #[error("server rejected request ({code}): {message}{}", fmt_missing(.missing))]
    MissingObjects {
        code: String,
        message: String,
        missing: Vec<String>,
    },
    #[error("authentication failed (401): check your token / run `fullrepo login`{}", fmt_msg(.message))]
    Unauthorized { message: String },
    #[error("permission denied (403{}){}", fmt_code(.code, .detail), fmt_msg(.message))]
    Forbidden {
        message: String,
        /// Server error code (`rule_violation`, `task_branch_only`, `path_forbidden`, ...).
        code: Option<String>,
        /// Rule names (`rule_violation`) or denied paths (`path_forbidden`) from the body.
        detail: Vec<String>,
    },
    #[error("not found (404){}", fmt_msg(.message))]
    NotFound { message: String },
    #[error("server error {status}: {body}")]
    Server { status: u16, body: String },
    #[error("network error: {0}")]
    Network(String),
    /// The server's answer is malformed or violates the protocol contract.
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error(transparent)]
    Pack(#[from] PackError),
    /// A path from the server (or a local commit about to be pushed) fails §2.5.
    #[error("invalid path: {0}")]
    InvalidPath(String),
    #[error("local repository error: {0}")]
    Local(LocalError),
    #[error("{0}")]
    Usage(String),
}

fn nff_message(head: &Option<CommitId>, local: bool) -> String {
    let at = match head {
        Some(h) => format!(" (remote head is {h})"),
        None => String::new(),
    };
    if local {
        format!("rejected: remote branch has commits you do not have{at}; fetch/pull first")
    } else {
        format!("rejected (non-fast-forward): remote branch moved{at}; fetch/pull first")
    }
}

fn fmt_code(code: &Option<String>, detail: &[String]) -> String {
    let Some(code) = code else {
        return String::new();
    };
    if detail.is_empty() {
        format!(" {code}")
    } else {
        format!(" {code}: {}", detail.join(", "))
    }
}

fn fmt_msg(m: &str) -> String {
    if m.is_empty() {
        String::new()
    } else {
        format!(": {m}")
    }
}

fn fmt_missing(m: &[String]) -> String {
    if m.is_empty() {
        return String::new();
    }
    let shown: Vec<&str> = m.iter().take(5).map(String::as_str).collect();
    let more = if m.len() > 5 {
        format!(" and {} more", m.len() - 5)
    } else {
        String::new()
    };
    format!(" [{}{}]", shown.join(", "), more)
}

impl RemoteError {
    /// Whether an idempotent request may be retried after this error.
    pub fn is_retryable(&self) -> bool {
        match self {
            RemoteError::Network(_) => true,
            RemoteError::Server { status, .. } => *status >= 500,
            RemoteError::Pack(PackError::Io(_)) => true,
            _ => false,
        }
    }

    pub fn local(e: impl Into<LocalError>) -> Self {
        RemoteError::Local(e.into())
    }
}
