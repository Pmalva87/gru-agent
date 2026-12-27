//! Append-only run journal, offline replay and content-addressed attempt cache
//! for `gru-agent`.
//!
//! Each run directory contains a versioned, checksummed `journal.jsonl`.
//! Records append one JSON object per line; a torn final line without a
//! newline is discarded on recovery so a crash mid-append cannot corrupt
//! earlier committed records. `replay_engine` re-drives the pure state machine
//! from the journal and verifies recorded decisions, while `AttemptCache`
//! stores only schema-valid successful outputs under deterministic request
//! keys.
//!
//! Implementation lives in milestone M2; see `docs/architecture.md` and
//! ADR 0016.

mod cache;
mod journal;

pub use cache::{AttemptCache, CacheError, CachedAttempt, attempt_cache_key, is_valid_cache_key};
pub use journal::{
    JOURNAL_FILE_NAME, JOURNAL_VERSION, Journal, JournalError, JournalRecord, ReplayOutcome,
    canonical_json, digest_json, journal_path, replay_engine, run_started_record, sha256_hex,
    validate_run_id,
};

#[cfg(test)]
mod tests;
