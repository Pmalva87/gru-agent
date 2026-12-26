//! Isolation boundary for `gru-agent` tasks.
//!
//! Milestone M3 implements the default policy tier: one git worktree and branch
//! per task, strict per-run CLI configuration, secret redaction and permission
//! brokerage. The container tier is deferred behind the same `Isolation` trait;
//! see `docs/security.md` and ADR 0009.
