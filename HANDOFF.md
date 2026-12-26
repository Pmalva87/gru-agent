# HANDOFF

Notes for a new working session picking up `gru-agent`. Last updated
2026-12-26 (after commit `a060bcc`).

## Where things are

- Repository: <https://github.com/Pmalva87/gru-agent> (public), default branch
  `main`, remote `origin` (`git@github.com:Pmalva87/gru-agent.git`).
- Local checkout: `/home/pcorreia/dev/gru-agent`.
- State: **pre-alpha**. Milestones **M0** (repository bootstrap) and **M1**
  (specification layer) are implemented; the execution engine, journal,
  backend adapters, isolation runtime and TUI are specified in `docs/` and
  tracked in `docs/roadmap.md` but **not implemented yet**. The `gru` binary
  currently exposes only `validate` and `schema`; it cannot run agents yet.
- Latest commits:
  - `8656da3` Initial gru-agent project bootstrap
  - `a060bcc` Add sanitizer, Miri and coverage quality gates
  - plus the commit adding this `HANDOFF.md` (docs-only).

## What is implemented

- `crates/gru-spec`: typed `gru/v1` workflow/task model (`model.rs`), generated
  JSON Schema draft 2020-12 meta-schemas (`schema.rs` → `schemas/`), strict
  placeholder template parser/linter/renderer (`template.rs`), semantic and
  directory validation (`validate.rs`). 16 unit tests.
- `crates/gru-cli`: `gru validate <PATH>...` and `gru schema --write|--check`.
- `examples/`: workflow `implement-ticket`, four tasks and Markdown prompts
  exercising sequential stages, a parallel barrier, templates, retries and both
  backends.
- Stub crates with documented responsibilities only: `gru-core`, `gru-journal`,
  `gru-backend`, `gru-isolation`, `gru-tui`.
- Docs: `README.md`, `CONTRIBUTING.md`, `SECURITY.md`, `CODE_OF_CONDUCT.md`,
  `CHANGELOG.md`, dual licenses (`LICENSE-MIT`, `LICENSE-APACHE`), and
  `docs/{architecture,spec-format,cli,tui,security,compatibility,testing,roadmap}.md`.
- ADRs `docs/adr/0001`–`0015` (spec format, deterministic engine, workflow tasks
  as only sub-agents, no condition language, stage/barrier graph, fresh session
  + retry feedback, JSON Schema output contract, journal/resume/replay/cache,
  worktree + policy isolation with container tier deferred, CLI + TUI, fixture
  testing with no live contract tests, separate task files, limits without
  max-turns, dual license + DCO, sanitizers/Miri/coverage gates).

## CI and branch protection

Workflows:

- `.github/workflows/ci.yml` → **CI**: `Check (ubuntu-latest)`,
  `Check (windows-latest)` (fmt, clippy `-D warnings`, tests, schema check,
  validate examples), `cargo deny`, and `Coverage (llvm-cov)`.
- `.github/workflows/sanitizers.yml` → **Sanitizers**: `ASan + LSan`, `TSan`,
  `MSan (non-blocking)`, `Miri (non-blocking)`.

Last verified runs on `a060bcc` (both green):

- CI: <https://github.com/Pmalva87/gru-agent/actions/runs/51983428143> —
  `Check (ubuntu-latest)`, `Check (windows-latest)`, `cargo deny`,
  `Coverage (llvm-cov)` all succeeded. Coverage artifact `coverage-report`
  contains `lcov.info` and HTML; workspace lines **74.67%**, `gru-spec` lines
  **78.40%** (floors 70% / 75% enforced).
- Sanitizers: <https://github.com/Pmalva87/gru-agent/actions/runs/51983428004> —
  `ASan + LSan`, `TSan`, `MSan (non-blocking)` and `Miri (non-blocking)` all
  succeeded.

Required checks on `main` (strict, linear history; force pushes/deletions
disabled): `Check (ubuntu-latest)`, `Check (windows-latest)`, `cargo deny`,
`Coverage (llvm-cov)`, `ASan + LSan`, `TSan`. `MSan` and `Miri` are
intentionally **not required** yet. `enforce_admins` is `false`, so direct
pushes by an admin bypass the checks; do not rely on that — verify CI is green.

### Toolchain pins

- Stable for the main build/tests/coverage: **Rust 1.100.1**
  (`rust-toolchain.toml`, plus `llvm-tools-preview` for coverage).
- Nightly for sanitizers/Miri: **`nightly-2026-12-25`** with `rust-src` and
  `miri`. This pin is manual and **not** managed by Dependabot. Bump it
  deliberately (update `sanitizers.yml`, `docs/testing.md`, this file), run
  the jobs and verify before merging.
- `cargo-llvm-cov` pinned to **0.9.4** in CI and docs; `cargo-deny` 0.22.3 was
  used locally.

### Sanitizers and coverage details

See `docs/testing.md` for full rationale, flags, local commands and thresholds,
and ADR 0015. Key points not to regress:

- Sanitizer jobs use `-Zbuild-std --target x86_64-unknown-linux-gnu --all-targets`
  (`--all-targets` skips doctests, which cannot link against instrumented std
  under TSan/MSan because rustdoc does not receive `RUSTFLAGS`). `unsafe_code`
  is forbidden workspace-wide, but dependencies and future runtime code still
  benefit.
- **ASan + LSan** and **TSan** are blocking. **MSan** and **Miri** are
  non-blocking (`continue-on-error: true` on the test step). Miri currently
  runs only `cargo miri test --locked -p gru-spec --lib template::`; expand it
  to `gru-core` and other pure modules as they land.
- **CFI is not enabled.** It was evaluated on `nightly-2026-12-25`; with
  `-Zsanitizer=cfi -C lto=fat -C linker-plugin-lto -C codegen-units=1
  -C embed-bitcode=yes` the build completed but the `gru-spec` test binary
  trapped with `SIGILL`. It is optional hardening, not a bug detector; revisit
  later if desired.
- Coverage floors: **workspace ≥ 70% lines**, **`gru-spec` ≥ 75% lines**.
  Baseline is 74.67% / 78.40% (`gru-cli/src/main.rs` is at 0% and untested).
  Raise the floors as tests grow; target `gru-core` ≥ 90% and `gru-spec` ≥
  85–90% once the engine exists. Never lower a floor without documented reason
  in the PR.
- Coverage gates run after building lcov + HTML; artifacts upload `if: always()`.
  `codecov.yml` sets an **80% patch target** (project `target: auto`), but the
  **Codecov upload is currently disabled** because no `CODECOV_TOKEN` secret is
  configured (the step is skipped when empty). To enable: install the Codecov
  GitHub app for the repo, add `CODECOV_TOKEN` as a repository secret, confirm
  `coverage` on a PR, then decide whether to require the Codecov patch status.
  Upload uses `fail_ci_if_error: false` so an outage cannot block PRs.
- Non-blocking CI annotation seen: `actions/upload-artifact@v4` is forced onto
  Node 24 with a Node 20 deprecation warning. Harmless for now; bump the action
  version when convenient.

## How to verify locally

Run in `/home/pcorreia/dev/gru-agent`:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --locked -p gru-cli -- schema --check
cargo run --locked -p gru-cli -- validate examples
cargo deny check
```

Sanitizers, Miri and coverage commands are in `docs/testing.md` and
`CONTRIBUTING.md`. Local helper binaries and nightly toolchains existed under
`/tmp/opencode/bin` and `rustup` during the last session, but `/tmp` may be
cleaned: reinstall with `cargo install cargo-deny --locked` / download release,
`cargo install cargo-llvm-cov --version 0.9.4 --locked`,
`rustup component add llvm-tools-preview`, and
`rustup toolchain install nightly-2026-12-25 --profile minimal --component rust-src --component miri`.
Run sanitizer builds with separate `CARGO_TARGET_DIR`s (for example
`target/asan`, `target/tsan`, `target/msan`, `target/miri`) to avoid clobbering
the normal target directory.

## Next step: M2 (pure engine and journal)

Read `docs/architecture.md`, `docs/roadmap.md` (M2), `docs/testing.md` and
ADR 0005/0006/0008/0013 before starting. Work items:

1. Implement `gru-core` as a pure deterministic state machine: ordered stages,
   parallel all-succeed barriers with sibling cancellation on failure, retries
   only on `schema_invalid` (bounded by `retry.max`, resume same session with
   validation errors), per-attempt and run budgets, `maxConcurrency`
   accounting, timeouts/cancellation and terminal states. No I/O, clocks,
   randomness or process spawning in `gru-core`.
2. Unit tests for every transition, plus `proptest` invariants (dependencies
   before start, barriers, retry limits, budget ceilings, concurrency cap,
   termination, journal replay determinism).
3. `gru-journal`: append-only JSONL journal (versioned, checksummed, atomic
   flush behavior), torn-final-line recovery, replay/reconstruction,
   content-addressed attempt cache (only successful schema-valid attempts).
4. Fake backend and NDJSON fixture format; fault-injection tests (hangs,
   malformed/partial lines, oversized output, unknown events, missing usage,
   non-zero exit).
5. As soon as `gru-core` exists: raise coverage floors (target `gru-core`
   ≥ 90%), add Miri over pure `gru-core` tests, update `docs/testing.md`,
   `docs/roadmap.md`, `CHANGELOG.md` and this handoff.

Later milestones (M3–M6) cover the runtime wiring + Claude adapter + policy
isolation, OpenCode adapter, TUI + hardening, and optional container isolation
+ fixture tooling. Live Claude/OpenCode CLI calls remain out of CI
(`gru smoke` planned later).

## Working agreements and gotchas

- Specs/workflows are **JSON only**; unknown fields are errors; both
  `inputSchema` and `outputSchema` must be root `type: object` JSON Schemas.
  Spec changes start in `crates/gru-spec/src/model.rs`, then regenerate schemas
  with `cargo run -p gru-cli -- schema --write` and commit them; `schema
  --check` gates drift in CI. Keep `examples/` valid.
- Template language is strict placeholders only (`${{ inputs.x }}`,
  `${{ steps.<id>.output... }}`, `$${{` escapes); prompt files may only
  reference `inputs.*`.
- Determinism: engine owns control flow; agents only execute tasks; every task
  attempt is a fresh backend session; retry resumes that same session with
  schema errors only.
- Security default is worktree + policy isolation for trusted repositories,
  not a hostile-code boundary; container tier deferred. Never run live model
  CLIs in CI or commit credentials/prompts from private work.
- Sign off commits (`git commit -s`, DCO). CI must be green on Linux + Windows,
  `cargo deny`, coverage floors, ASan + LSan and TSan. Keep `main` linear
  (rebase/squash or direct fast-forward commits) because linear history is
  required; open PRs for non-trivial work and update required checks when a
  gate is promoted.
- `cargo deny` policy is in `deny.toml` (MIT, MIT-0, Apache-2.0, etc. allowed);
  Dependabot is configured for Cargo and GitHub Actions.
- Update this `HANDOFF.md` at the end of each session with state, verified
  runs, decisions and the next concrete step.

## Open follow-ups

- Configure `CODECOV_TOKEN` + Codecov app and enable patch coverage status.
- Decide when MSan/Miri are stable enough to promote to blocking; revisit CFI
  optionally.
- Raise coverage floors and add Miri/coverage focus to `gru-core` in M2.
- Consider adding CLI integration tests to lift `gru-cli` coverage above 0%.
- Bump `actions/upload-artifact` to clear the Node 20 deprecation annotation.
