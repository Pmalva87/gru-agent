//! Append-only run journal, offline replay and content-addressed attempt cache
//! for `gru-agent`.
//!
//! Records raw backend events, validated outputs, gate results and pinned git
//! commits so runs can be audited, resumed after a crash and inspected offline.
//!
//! Implementation lands in milestone M2; see `docs/architecture.md` and
//! ADR 0008.
