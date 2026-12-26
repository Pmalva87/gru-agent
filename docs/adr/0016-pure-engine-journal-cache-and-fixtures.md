# ADR 0016: Pure engine command/event boundary, checksummed journal and content-addressed cache

- Status: Accepted
- Date: 2026-12-26

## Context

M2 turns the specification layer into an executable but still pure core:
deterministic scheduling, retries, budgets, crash recovery and replay. The
runtime (M3) will own processes, clocks, filesystem isolation and signals, so
the engine must be driven only by facts and emit only commands. The journal
and attempt cache must be durable across Unix and Windows while remaining
auditable and tamper-evident, and backend streams are untrusted input that may
be malformed, truncated, oversized or contain unknown event types.

## Decision

1. **Command/event engine API.** `gru-core::RunEngine` is constructed from a
   validated workflow, task catalog and inputs. `start`, `handle(Event)` and
   `cancel` return `Vec<Command>` (`StartAttempt`, `CancelAttempt`) and keep no
   I/O, clocks, randomness or process handles. `RunSnapshot` exposes terminal
   state, outputs, cumulative spend and active attempts for journaling.
   Attempt usage is cumulative and reconciled incrementally; spend from failed
   attempts is retained. Only `schema_invalid` retries (bounded by `retry.max`),
   resuming the step's session with deterministic validation feedback; every
   other failure is terminal, and a parallel branch failure cancels siblings.
2. **Append-only journal.** Each run directory holds `journal.jsonl` with
   versioned records (`version`, `runId`, `seq`, `payload`, `checksum`). The
   checksum is SHA-256 over canonical JSON of version/run/seq/payload; `seq`
   is contiguous from zero, run ids are validated and every record must
   serialize/deserialize strictly. Appends flush to disk. Opening truncates an
   unterminated trailing line (`recovered_torn_bytes`), rejects corrupt
   complete lines (`CorruptLine`, `ChecksumMismatch`, `SequenceMismatch`,
   `UnsupportedVersion`, `RunIdMismatch`) and never silently skips data.
   `RunStarted` stores spec/input hashes and `baseCommit`, never raw inputs or
   prompts. `RunFinished` carries the terminal snapshot.
3. **Replay.** `replay_engine` reconstructs `RunEngine` from a journal and the
   same workflow/tasks/inputs, verifying `RunStarted` hashes and base commit,
   checking each recorded `Decision` equals the commands the engine emits, and
   returning any uncommitted commands for crash prefixes (facts recorded
   without their decision). Non-decision records (`RawBackendEvent`, `CacheHit`)
   are retained for audit but do not drive the engine.
4. **Attempt cache.** Entries are keyed by SHA-256 of canonical
   `(task spec, resolved inputs, backend name, backend version, flags hash,
   base commit)`. Keys are lowercase 64-hex strings and map to immutable,
   checksummed JSON entries under the run/cache directory, written via a
   temporary file and atomic rename. `store` validates the schema and output
   and refuses non-finite/negative cost or existing keys; `lookup` re-validates
   stored checksums and the current output schema, rejecting corrupt or no
   longer valid entries. Only successful schema-valid attempts are stored.
5. **Backend protocol and fixtures.** `gru-backend` defines one `Backend` trait
   and normalized events (`SessionStarted`, `TextDelta`, `ToolCall`,
   `ToolResult`, `Usage`, `Completed`, `Failed`, plus verbatim `Unknown`).
   Known events reject unknown/missing fields; unrecognized types never fail
   parsing. The NDJSON parser enforces line, stream and output caps, rejects
   malformed JSON, non-UTF-8 and unterminated final lines as typed errors, and
   tolerates CRLF/blank lines. `interpret_events` enforces one terminal event
   at the end, maps non-zero exits to `NonZeroExit`, rejects decreasing or
   invalid usage, and conservatively estimates missing usage marked
   `estimated: true`. `FakeBackend` consumes scripted fixtures, timeouts and
   exit failures in order, routes fixtures through the real parser and enforces
   session continuity on resume.

## Consequences

The runtime can persist decisions/events and recover without re-running
completed work, and replay determinism is tested against live engine
execution. Journal/cache corruption fails loudly instead of silently changing
semantics. The cache is content-addressed and safe to share across runs once
filesystem permissions are handled by the runtime. The engine API is
synchronous; M3 wraps it in an async runtime without changing pure semantics.
Checksums detect accidental corruption/tampering but are not signatures.
