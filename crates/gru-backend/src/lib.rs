//! Agent backend abstraction, normalized event model, NDJSON fixture parser and
//! deterministic fake backend for `gru-agent`.
//!
//! The runtime talks to Claude Code and OpenCode through one [`Backend`] trait
//! and consumes normalized [`BackendEvent`] streams. Raw NDJSON streams are
//! parsed defensively: line and stream sizes are capped, malformed JSON and
//! known-event schema errors become typed [`BackendError`]s, unknown event
//! types are retained as [`BackendEvent::Unknown`] without failing the attempt,
//! and a final line without a newline is rejected as a torn stream.
//!
//! A completed stream without usage is converted into a conservative estimate
//! marked `estimated: true` so budgets remain enforceable (see
//! [`interpret_events`]).
//!
//! Tests are driven by recorded NDJSON fixtures and [`FakeBackend`]; live
//! Claude/OpenCode CLI execution is never required.

mod events;
mod fake;
mod parser;

pub use events::{
    AttemptRequest, AttemptResult, AttemptUsage, BackendEvent, BackendSessionMode,
    ESTIMATED_INPUT_USD_PER_MILLION, ESTIMATED_OUTPUT_USD_PER_MILLION, MAX_LINE_BYTES,
    MAX_OUTPUT_BYTES, MAX_STREAM_BYTES,
};
pub use fake::{Backend, BackendError, FakeBackend, FakeResponse};
pub use parser::{interpret_events, parse_fixture, parse_ndjson};

#[cfg(test)]
mod tests;
