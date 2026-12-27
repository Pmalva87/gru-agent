//! Isolation boundary for `gru-agent` tasks.
//!
//! Milestone M3 implements the default policy tier: one git worktree and branch
//! per task, strict per-run CLI configuration, secret redaction and permission
//! brokerage. The container tier is deferred behind the same `Isolation` trait;
//! see `docs/security.md` and ADR 0009.

pub mod env;
pub mod error;
pub mod path;
pub mod policy;
pub mod redact;
pub mod worktree;

pub use env::{
    AUTH_ENV_VARS, PLATFORM_ENV_VARS, build_isolated_env, env_pairs, is_secret_key, parent_env,
};
pub use error::IsolationError;
pub use path::{ensure_within, normalize_for_compare, path_is_within};
pub use policy::{DEFAULT_DENIED_TOOLS, ToolPolicy, glob_matches};
pub use redact::{REDACTED, Redactor, TRUNCATION_MARKER, sanitize_terminal};
pub use worktree::{Worktree, WorktreeManager, is_git_worktree_root, prepare_repository};
