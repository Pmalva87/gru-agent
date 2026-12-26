# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Initial `gru/v1` specification model for workflows and tasks, with strict
  unknown-field rejection and JSON Schemas generated from Rust types.
- Strict placeholder template parser, linter and renderer (`inputs.*`,
  `steps.<id>.output.*`, `$${{` escaping).
- `gru validate PATH...` command with meta-schema validation, semantic checks,
  prompt template linting, duplicate-name detection and workflow/task
  cross-reference checks.
- `gru schema --write|--check` commands for generated meta-schemas.
- Example workflow, tasks and prompt templates under `examples/`.
- Project documentation: architecture, spec format, CLI, TUI, security,
  compatibility, testing, roadmap and architecture decision records.
- CI workflow (Linux + Windows + `cargo deny`), issue and PR templates,
  Dependabot configuration, dual MIT/Apache-2.0 licensing and code of conduct.
- Sanitizer workflow on pinned nightly `nightly-2026-12-25`: ASan + LSan and
  TSan blocking; MSan and Miri non-blocking. CFI was evaluated and is
  documented but deferred (not enabled).
- LLVM coverage job (`cargo-llvm-cov` 0.9.4): workspace line floor 70%,
  `gru-spec` line floor 75%, lcov/HTML artifacts, optional Codecov upload and
  `codecov.yml` with an 80% patch target.
- Documentation of sanitizers, Miri, coverage rationale, thresholds and how to
  run them locally; ADR 0015.
- `HANDOFF.md` with current state and next steps for a new session.
- M2 pure engine in `gru-core`: `RunEngine` command/event state machine for
  ordered stages, parallel all-succeed barriers with sibling cancellation,
  schema-invalid retries that resume the same session with validation feedback,
  per-attempt and run budgets, concurrency caps, timeouts/cancellation,
  cumulative usage reconciliation and rendered workflow outputs; 25 unit and
  `proptest` tests.
- M2 journal and cache in `gru-journal`: versioned checksummed append-only
  JSONL with torn-final-line recovery, `replay_engine` equality and crash
  prefix handling, `RunStarted` metadata digests, and immutable
  content-addressed schema-validated attempt cache; 15 tests.
- M2 backend protocol in `gru-backend`: shared `Backend` trait, normalized
  event model, strict NDJSON fixture parser with line/stream/output caps,
  conservative missing-usage estimation, session continuity and deterministic
  `FakeBackend`; NDJSON fixtures and fault-injection/proptest tests (13 tests).
- M2 quality gates: coverage floors raised to workspace 80%, `gru-core` 90%,
  `gru-journal` 85% and `gru-backend` 90% lines (baseline 84.67% / 95.18% /
  86.33% / 91.67%); Miri now also runs pure `gru-core` tests.
- ADR 0016 documenting the engine boundary, journal/replay checks, cache and
  backend protocol.

[Unreleased]: https://github.com/Pmalva87/gru-agent/commits/main
