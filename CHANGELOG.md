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

[Unreleased]: https://github.com/Pmalva87/gru-agent/commits/main
