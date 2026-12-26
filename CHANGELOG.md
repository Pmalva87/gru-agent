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

[Unreleased]: https://github.com/Pmalva87/gru-agent/commits/main
