//! Pure, deterministic workflow state machine for `gru-agent`.
//!
//! This crate must stay free of I/O, process spawning, wall-clock time and
//! randomness so that scheduling, budgets, parallel barriers and retry rules can
//! be property-tested and replayed from a journal.
//!
//! Implementation lands in milestone M2; see `docs/architecture.md`.
