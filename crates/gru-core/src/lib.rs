//! Pure, deterministic workflow state machine for `gru-agent`.
//!
//! The engine owns ordering, parallelism, retries, budgets, concurrency
//! accounting and cancellation. It performs no I/O and reads no clocks,
//! environment or randomness. The runtime translates backend processes into
//! [`Event`] facts and executes the [`Command`] effects returned by
//! [`RunEngine::start`], [`RunEngine::handle`] and [`RunEngine::cancel`].
//!
//! See `docs/architecture.md` and ADR 0016 for the protocol and invariants.

mod engine;

pub use engine::{
    AttemptCompleted, AttemptFailed, AttemptFailure, AttemptMode, AttemptRef, CancelAttempt,
    Command, EngineError, Event, RunEngine, RunFailure, RunSnapshot, RunState, StartAttempt, Usage,
    UsageReported,
};

#[cfg(test)]
mod tests;
