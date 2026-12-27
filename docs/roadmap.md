# Roadmap

Status reflects the `main` branch. Design details for unimplemented items live
in [architecture.md](architecture.md), [security.md](security.md) and the ADRs.

## M0 — Repository bootstrap (complete)

- [x] Public repository, dual MIT/Apache-2.0 license, README, contributing,
      security policy, code of conduct, changelog.
- [x] Workspace with crates `gru-spec`, `gru-core`, `gru-journal`,
      `gru-backend`, `gru-isolation`, `gru-tui`, `gru-cli`.
- [x] Pinned toolchain, rustfmt, clippy `-D warnings`, `unsafe_code = forbid`,
      `cargo-deny` configuration, committed lockfile.
- [x] CI on Linux and Windows plus a `cargo deny` job; issue/PR templates and
      Dependabot.
- [x] Full project definition in `docs/` and `docs/adr/`.
- [x] Quality gates: Linux + Windows check matrix and `cargo deny`; nightly
      ASan + LSan and TSan (blocking) with MSan and Miri non-blocking (CFI
      evaluated but deferred); `cargo-llvm-cov` coverage floors (workspace
      70%, `gru-spec` 75%), artifacts and optional Codecov configuration
      (ADR 0015).

## M1 — Specification layer (complete, initial implementation)

- [x] Typed `gru/v1` workflow and task model with strict unknown-field
      rejection and doc comments.
- [x] JSON Schema draft 2020-12 meta-schema generation from Rust types.
- [x] Strict placeholder template parser, linter and renderer.
- [x] Semantic validation: identifiers, limits, tools, retry, schema roots,
      template visibility, prompt files and template roots.
- [x] `gru validate` (files, directories, cross-reference checks) and
      `gru schema --write|--check`.
- [x] Example workflow, tasks and prompts; unit tests; CI schema drift check.

## M2 — Pure engine and journal (complete)

- [x] `gru-core` state machine: ordered stages, parallel all-succeed barrier,
      retries with feedback, budgets, concurrency accounting, cancellation.
- [x] `gru-journal`: append-only JSONL, flush/recovery, replay, content-
      addressed attempt cache.
- [x] Fake backend, normalized event model, strict NDJSON fixture parser and
      fixtures.
- [x] Property tests for scheduler invariants; fault-injection tests.
- [x] Raise coverage floors now that `gru-core` exists (workspace 80%,
      `gru-core` 90%, `gru-journal` 85%, `gru-backend` 90% lines); added Miri
      coverage for the pure state machine.

## M3 — Runtime, Claude adapter, policy isolation (complete, initial implementation)

- [x] Runtime loop wiring engine, journal, backend and isolation; `gru run`,
      `gru resume`, `gru inspect`, `gru replay`.
- [x] Claude Code adapter using stream-json, `--json-schema`, `--resume` and
      per-run strict configuration.
- [x] Fresh session per attempt; retry resumes same session with schema errors
      as feedback.
- [x] Git worktree per task from a pinned base; task branches are retained for
      future engine-owned merge/cherry-pick decisions. M3 performs no automatic
      cross-step merge to the main checkout or between step worktrees.
- [x] Policy isolation: CLI permission brokerage (deny-by-default with task
      allow/deny patterns and default network denies), env allowlist, scratch
      home, secret redaction, output caps, process-tree termination on Unix
      (process groups) and Windows (`taskkill /T /F` plus direct-kill fallback).
- [x] JSON Schema validation of task inputs (before spawn) and outputs (after).
- [x] Runtime integration tests use temporary git repositories and the fake
      backend plus local fake Claude scripts on Unix; live model CLIs are never
      invoked in CI. In M3 parallel stages execute attempts sequentially; live
      parallel execution/cancellation is completed in M5.

## M4 — OpenCode adapter

- [ ] OpenCode `run --format json` adapter sharing the normalized event model.
- [ ] Verify and implement per-tool permission enforcement for OpenCode v2.
- [ ] Recorded NDJSON fixtures for both backends.

## M5 — Parallel runs, TUI and hardening

- [ ] Live parallel stage execution end-to-end with cancellation and budgets.
- [ ] `gru-tui` dashboard (ratatui): run list, stage tree, attempt detail,
      budget panel, artifacts.
- [ ] Cross-platform hardening pass (Windows path and process tests).
- [ ] End-to-end tests with fake backend and real temporary git repos.
- [ ] Promote stable non-blocking quality gates (MSan, Miri) and Codecov
      patch status to required checks where useful; evaluate CFI again as an
      optional hardening job; keep coverage floors ratcheting upward.

## M6 — Optional container isolation and fixture tooling

- [ ] Container isolation tier behind the `Isolation` trait using Docker/Podman
      (Linux + Windows via WSL2), no network, read-only caches.
- [ ] Manual `gru smoke` command to record live fixtures (never in CI).
- [ ] Decide whether a VM tier is worth pursuing.

## Later candidates (not committed)

- Typed predicate conditions (ADR 0004 rejected expressions for v1).
- Bounded loops or bounded fan-out stages.
- Validator commands as task gates (was not selected for v1).
- Live contract tests in a scheduled workflow.
