# ADR 0008: Event journal, crash resume, replay and content-addressed cache

- Status: Accepted
- Date: 2026-12-26

## Context

Agent runs are slow and expensive, and non-deterministic outputs need an audit
trail. Crashes should not force completed work to be redone. Identical
attempts should be reusable.

## Decision

Each run writes an append-only JSONL journal under the user state directory
(never in the target repository) recording spec hashes, rendered input
digests, raw backend events, validated outputs, validator results (future),
git base commits, costs and engine decisions. Run state is derived from the
journal; restarting replays it and resumes the next unfinished effect. Offline
replay drives the pure engine from the journal.

Attempts are keyed by the hash of canonical spec content, resolved inputs,
backend name/version/flags and base commit. Only successful schema-valid
attempts are cache hits. Raw prompts or secrets are not stored verbatim when
they may contain sensitive data; hashes and redacted previews are stored.

## Consequences

Crashes are recoverable, runs are auditable and deterministic engine replay is
possible. Journal format must be versioned, checksummed and tested for torn
writes on both Unix and Windows.
