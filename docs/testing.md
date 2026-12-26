# Testing strategy

The test suite must give strong confidence in the deterministic core without
ever calling a live model CLI. Live model tests are intentionally excluded for
now (ADR 0011).

## Current tests (M0/M1)

`crates/gru-spec` contains 16 tests covering:

- template parsing, escaping, whole-value type preservation, nested fields and
  array indices, error cases;
- meta-schema rejection of unknown fields and invalid output schemas;
- semantic checks (overlapping tool patterns, identifiers, workflow parallel
  visibility);
- prompt template root restrictions;
- directory validation: the committed `examples/` validate cleanly, and a
  temporary directory test verifies unknown-task and missing-prompt reporting.

CI additionally checks:

- `cargo fmt --all --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace --locked`
- `gru schema --check` (generated schemas match committed files)
- `gru validate examples`
- `cargo deny check` (advisories, licenses, sources)

The check job runs on `ubuntu-latest` and `windows-latest`.

## Planned tests by layer

### `gru-core` (M2)

- Unit tests for every transition: sequential success/failure, parallel
  barrier success, branch failure cancels siblings, retry allowance exhausted,
  budget exhaustion before and during an attempt, cancellation.
- **Property tests** (`proptest`) over generated workflows and event sequences:
  - no step starts before its dependencies succeeded;
  - parallel barriers never complete while any branch is still running;
  - retries never exceed `retry.max`;
  - run spend never exceeds `maxRunBudgetUsd` without the run terminating;
  - the number of in-flight attempts never exceeds `maxConcurrency`;
  - every reachable run reaches a terminal state within bounded events;
  - replaying the same journal produces the same decision sequence.
- Exhaustive small-graph enumeration for stage orderings.

### `gru-journal` (M2)

- Append/flush/read round trips, including torn final line recovery.
- Replay equals live state for recorded journals.
- Content-addressed key stability across platforms and key changes on any
  input/spec/base commit change.
- Cache never returns failed or schema-invalid attempts.

### `gru-backend` (M3/M4)

- **Fake backend** plus recorded NDJSON fixtures for every case listed in
  [compatibility.md](compatibility.md).
- **Fault injection**: hanging child, crash mid-stream, partial/garbage lines,
  oversized line, unknown event types, missing usage fields, non-UTF-8 output,
  non-zero exit after partial output.
- Parser never panics on arbitrary bytes (fuzz-style input sweep or proptest).

### Runtime and isolation (M3)

- Worktree creation/cleanup against real temporary git repositories.
- Policy checks: writes outside worktree denied, sibling-branch isolation,
  env scrub allowlist verified from inside a test helper process, Windows path
  normalization cases (case, junctions, `\\?\`) behind platform-specific tests.
- Process-tree termination tests on Unix (process group) and Windows (Job
  Object) using a helper process that spawns a grandchild.
- Budget overrun cancels the child and records spend.

### CLI and TUI (M3/M5)

- CLI integration tests using a fake backend.
- Snapshot tests for validation diagnostics.
- TUI state rendering tests against synthetic journals; no real terminal
  needed (ratatui `TestBackend`).

## What is deliberately not tested in CI

- Live Claude Code or OpenCode sessions: they cost credentials/tokens, need
  network access and are non-deterministic. A manual `gru smoke` command is
  planned for later to refresh fixtures, but is not part of CI.

When adding a bug fix, prefer a deterministic regression test using a fixture
or fake backend over a live test.
