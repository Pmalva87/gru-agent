# gru-agent

[![CI](https://github.com/Pmalva87/gru-agent/actions/workflows/ci.yml/badge.svg)](https://github.com/Pmalva87/gru-agent/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

A deterministic workflow engine for agentic workflows built on headless
[Claude Code](https://claude.com/claude-code) (`claude -p`) and
[OpenCode](https://opencode.ai) (`opencode run`) sessions.

Workflows and tasks are declared as strict, schema-validated JSON specs. A pure
Rust engine owns ordering, parallelism, retries, budgets and termination; agents
only execute individual tasks and return structured, schema-validated outputs.

> **Status: pre-alpha.** Milestones M0 (repository bootstrap), M1
> (specification layer), M2 (pure engine, journal/cache, backend protocol with
> fake backend and fixtures) and M3 (runtime loop, Claude Code adapter, policy
> isolation, `run`/`resume`/`inspect`/`replay` CLI commands) are implemented.
> The OpenCode adapter (M4), TUI and live parallel execution/cross-platform
> hardening (M5), and optional container tier (M6) are specified in `docs/` and
> tracked on the [roadmap](docs/roadmap.md) but are **not implemented yet**.
> In M3 the runtime executes attempts sequentially, rejects OpenCode tasks until
> M4, and does not automatically merge task branches; this is research-preview
> software, not production-grade assurance. Use it only with trusted
> repositories and be mindful that it launches your locally installed Claude
> Code CLI with credentials from your environment.

## What is defined here

- **Specs in one format: JSON.** Workflow and task files validate against
  JSON Schema draft 2020-12 meta-schemas generated from Rust types.
- **Deterministic control flow.** Ordered stages and parallel all-succeed
  barriers; no expression language in v1. Templates are strict placeholders
  (`${{ inputs.ticket }}`, `${{ steps.plan.output.plan }}`).
- **Tasks as the only sub-agents.** Every agent runs in its own CLI session and
  returns an object validated against the task's `outputSchema`. Schema failures
  retry with the validation errors as feedback, resuming the same session.
- **Both backends behind one trait.** Claude Code and OpenCode adapters with a
  normalized event model, driven by recorded fixtures in tests.
- **Auditable runs.** Append-only event journal, crash resume, offline replay
  and content-addressed attempt cache.
- **Defense in depth for codebases.** One git worktree per task, strict per-run
  CLI configuration and permission policy on Linux, macOS and Windows; an
  optional container isolation tier is deferred behind a trait. See
  [docs/security.md](docs/security.md).
- **Hardened CI.** Formatting, clippy, tests, schema drift and example
  validation on Linux and Windows; `cargo-deny`; nightly ASan/LSan and TSan
  (with MSan and Miri non-blocking); LLVM coverage floors and reports
  via `cargo-llvm-cov`. See [docs/testing.md](docs/testing.md).

## Quickstart

Requires Rust 1.100.1 (pinned in `rust-toolchain.toml`).

```sh
cargo run -p gru-cli -- validate examples
cargo run -p gru-cli -- schema --check
cargo run -p gru-cli -- schema --write
```

`validate` walks directories recursively for `*.json` files (skipping `target`,
`.git`, `.gru`, `schemas` and `node_modules`), checks each document against its
meta-schema, runs semantic checks and validates cross-references between
workflows and tasks.

The M3 runtime commands are available on a clean git repository with a
locally installed Claude Code CLI:

```sh
# Validate, resolve the base commit and render initial attempts (no state or spawn)
cargo run -p gru-cli -- run examples/workflows/implement-ticket.json \
  --input inputs.json --repo /path/to/repo --dry-run
# Execute with the Claude adapter (OpenCode tasks fail until M4)
cargo run -p gru-cli -- run examples/workflows/implement-ticket.json \
  --input inputs.json --repo /path/to/repo --run-id demo
# Resume an interrupted run, inspect it, or verify the journal offline
cargo run -p gru-cli -- resume demo
cargo run -p gru-cli -- inspect demo --json
cargo run -p gru-cli -- replay demo
```

Run state lives under the user state directory (`$XDG_STATE_HOME/gru` on Linux,
`~/Library/Application Support/gru` on macOS, `%LOCALAPPDATA%\gru` on Windows;
override with `--state-dir`). Each step runs in its own git worktree on branch
`gru/<run-id>/<step-id>` from the pinned base; branches are retained and M3
does not merge them automatically. See [docs/cli.md](docs/cli.md) and
[docs/security.md](docs/security.md) for flags, journal/cache layout and the
isolation model.

The examples show the complete v1 grammar:

- [`examples/workflows/implement-ticket.json`](examples/workflows/implement-ticket.json)
- [`examples/tasks/implement-task.json`](examples/tasks/implement-task.json)
- [`examples/prompts/implement.md`](examples/prompts/implement.md)

```json
{
  "apiVersion": "gru/v1",
  "kind": "Workflow",
  "name": "implement-ticket",
  "inputs": { "type": "object", "required": ["ticket"], "properties": { "ticket": { "type": "string" } } },
  "steps": [
    { "id": "plan", "task": "plan-task", "inputs": { "ticket": "${{ inputs.ticket }}" } },
    { "id": "implement", "task": "implement-task", "inputs": {
        "ticket": "${{ inputs.ticket }}", "plan": "${{ steps.plan.output.plan }}" } }
  ],
  "limits": { "maxRunBudgetUsd": 10.0, "maxConcurrency": 2 }
}
```

## Documentation

| Document | Contents |
| --- | --- |
| [docs/architecture.md](docs/architecture.md) | Layers, crate graph, run lifecycle, dependency rules |
| [docs/spec-format.md](docs/spec-format.md) | Complete workflow/task grammar and template rules |
| [docs/cli.md](docs/cli.md) | Implemented commands, planned commands, exit codes, state locations |
| [docs/tui.md](docs/tui.md) | Planned terminal dashboard |
| [docs/security.md](docs/security.md) | Threat model, isolation tiers, Windows notes |
| [docs/compatibility.md](docs/compatibility.md) | Observed Claude/OpenCode versions and required flags |
| [docs/testing.md](docs/testing.md) | Test strategy, sanitizers, Miri, coverage gates, fixtures, fault injection |
| [docs/roadmap.md](docs/roadmap.md) | Milestones M0 to M6 |
| [docs/adr/](docs/adr/) | Architecture decision records |

## Repository layout

```
crates/
  gru-spec/       typed specs, generated schemas, templates, validation and runtime loaders (implemented)
  gru-core/       pure deterministic state machine (implemented)
  gru-journal/    event journal, replay, content-addressed cache (implemented)
  gru-backend/    backend trait, NDJSON parser, fake backend, process wrapper, Claude adapter (implemented); OpenCode adapter (M4)
  gru-isolation/  policy-tier worktree/env/redaction/permission isolation (implemented); container tier later (M6)
  gru-tui/        terminal run dashboard (M5)
  gru-cli/        `gru` binary: validate, schema, run, resume, inspect, replay (implemented); tui (M5)
schemas/          generated JSON meta-schemas (committed, checked in CI)
examples/         example workflow, tasks and prompt templates
docs/             design, security, compatibility and roadmap documents
.github/          CI (checks, sanitizers, coverage), templates and Dependabot
codecov.yml       Codecov patch/project status configuration
HANDOFF.md        handoff notes for the next working session
```

## Development

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo run --locked -p gru-cli -- schema --check
cargo run --locked -p gru-cli -- validate examples
cargo deny check
```

Sanitizer and coverage checks also run in CI (see
[docs/testing.md](docs/testing.md) for exact flags, why each gate is useful and
how to run them locally):

- `.github/workflows/sanitizers.yml`: pinned nightly `nightly-2026-12-25`,
  ASan + LSan and TSan (blocking), plus MSan and Miri (non-blocking).
- `ci.yml` `coverage` job: `cargo-llvm-cov` 0.9.4 on stable, workspace line
  floor 80%, `gru-spec` 75%, `gru-core` 90%, `gru-journal` 85%,
  `gru-backend` 90%, uploaded lcov/HTML artifacts and an optional Codecov
  upload when `CODECOV_TOKEN` is configured. The M3 baseline is 87.24%
  workspace-wide; see [docs/testing.md](docs/testing.md) for per-package
  numbers.

The test suite never invokes a live model CLI. CI runs on Linux and Windows
plus `cargo deny`, sanitizers and coverage. See
[CONTRIBUTING.md](CONTRIBUTING.md).

## Security

Please report vulnerabilities privately via
[GitHub security advisories](https://github.com/Pmalva87/gru-agent/security/advisories/new).
The v1 isolation model is described in [docs/security.md](docs/security.md);
the policy tier is defense in depth for trusted repositories, not a hostile-code
security boundary.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you explicitly state otherwise, any contribution
intentionally submitted for inclusion in this project shall be dual-licensed as
above, without any additional terms or conditions.
