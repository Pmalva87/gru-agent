use std::path::PathBuf;

use thiserror::Error;

/// Errors from worktree, path, environment or policy isolation.
#[derive(Debug, Error)]
pub enum IsolationError {
    /// Filesystem operation failed.
    #[error("isolation I/O error at {path}: {source}")]
    Io {
        /// Path involved.
        path: PathBuf,
        /// Underlying operating-system error.
        #[source]
        source: std::io::Error,
    },
    /// A git command failed.
    #[error("git command `{command}` failed{}: {stderr}", format_code(*code))]
    Git {
        /// Git arguments joined for diagnostics (never a shell string).
        command: String,
        /// Process exit code when available.
        code: Option<i32>,
        /// Captured stderr with secrets redacted.
        stderr: String,
    },
    /// The repository path is not a git working tree.
    #[error("path `{path}` is not inside a git repository")]
    NotGitRepository {
        /// Candidate repository path.
        path: PathBuf,
    },
    /// The requested base commit could not be resolved.
    #[error("invalid base commit `{base}`: {message}")]
    InvalidBaseCommit {
        /// Requested revision.
        base: String,
        /// Diagnostic detail.
        message: String,
    },
    /// The main working tree has uncommitted changes.
    #[error("working tree at {path} is dirty (use --allow-dirty to override):\n{details}")]
    DirtyWorktree {
        /// Repository root.
        path: PathBuf,
        /// Short porcelain status preview.
        details: String,
    },
    /// An identifier was unsafe for use in paths or branch names.
    #[error("invalid {kind} `{value}`")]
    InvalidName {
        /// What kind of identifier was rejected.
        kind: &'static str,
        /// Rejected value.
        value: String,
    },
    /// A path that was expected to be an existing worktree is occupied or
    /// belongs to a different branch.
    #[error("worktree path {path} conflicts with an existing checkout: {message}")]
    WorktreeConflict {
        /// Conflicting path.
        path: PathBuf,
        /// Why it could not be reused.
        message: String,
    },
    /// A path escaped the approved root or could not be resolved safely.
    #[error("path {candidate} is outside the approved root {root}")]
    PathOutsideRoot {
        /// Approved containment root.
        root: PathBuf,
        /// Rejected candidate path.
        candidate: PathBuf,
    },
}

fn format_code(code: Option<i32>) -> String {
    match code {
        Some(code) => format!(" (exit {code})"),
        None => String::new(),
    }
}
