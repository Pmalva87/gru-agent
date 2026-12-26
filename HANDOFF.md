# HANDOFF

Notes for a new working session picking up `gru-agent`. Last updated
2026-12-26 (after commit `62c9268`).

## Where things are

- Repository: <https://github.com/Pmalva87/gru-agent> (public), default branch
  `main`, remote `origin` (`git@github.com:Pmalva87/gru-agent.git`).
- Local checkout: `/home/pcorreia/dev/gru-agent`.
- State: **pre-alpha**. Milestones **M0** (repository bootstrap), **M1**
  (specification layer) and **M2** (pure engine, journal/cache, backend
  protocol with fake backend and fixtures) are implemented. The runtime loop,
  live Claude/OpenCode adapters, policy isolation, CLI run commands and TUI are
  specified in `docs/` and tracked in `docs/roadmap.md` but **not implemented
  yet**. The `gru` binary currently exposes only `validate` and `schema`; it
  cannot run agents yet.
- Latest commits:
  - `8656da3` Initial gru-agent project bootstrap
  - `1dcbc72` Add sanitizer, Miri and coverage quality gates (and `HANDOFF.md`)
  - `62c9268` Implement M2 pure engine, journal and backend fixtures
  - plus the docs-only commit updating this `HANDOFF.md` after `62c9268`.

## What is implemented

- `crates/gru-spec`: typed `gru/v1` workflow/task model (`model.rs`), generated
  JSON Schema draft 2020-12 meta-schemas (`schema.rs` → `schemas/`), strict
  placeholder template parser/linter/renderer (`template.rs`), semantic and
  directory validation (`validate.rs`). 16 unit tests.
- `crates/gru-core`: pure deterministic state machine (`engine.rs`):
  `RunEngine` constructed from validated workflow/tasks/inputs, `start`,
  `handle(Event)` and `cancel` returning `Command`s (`StartAttempt`,
  `CancelAttempt`), `RunSnapshot`/`RunState`/`RunFailure`, usage
  reconciliation, ordered stages, parallel all-succeed barriers with sibling
  cancellation, schema-invalid-only retries with resume feedback, per-attempt
  and run budgets, concurrency caps, timeouts/cancellation and rendered
  final outputs. No I/O, processes, clocks or randomness. 25 tests including
  `proptest` scheduler invariants.
- `crates/gru-journal`: versioned checksummed append-only `journal.jsonl`
  (`journal.rs`, `JOURNAL_VERSION = 1`) with contiguous sequence checks,
  torn-final-line truncation/recovery, strict corruption errors, metadata-only
  `RunStarted` digests (including `baseCommit`), `replay_engine` verifying
  recorded decisions/snapshots and exposing crash-prefix pending commands, plus
  `AttemptCache` (`cache.rs`): canonical content-addressed SHA-256 keys,
  immutable checksummed entries, temp+atomic-rename writes, schema validation
  on store and lookup. 15 tests.
- `crates/gru-backend`: shared `Backend` trait, normalized `BackendEvent` model,
  strict NDJSON fixture parser with line/stream/output caps, CRLF/blank/
  unknown-event tolerance, typed errors for malformed/truncated/oversized/
  invalid-usage/terminal/exit failures, conservative missing-usage estimation
  marked `estimated: true`, session continuity, and deterministic `FakeBackend`
  with scripted fixtures/timeouts/non-zero exits. 13 tests plus 14 NDJSON
  fixtures under `crates/gru-backend/tests/fixtures/`.
- `crates/gru-cli`: `gru validate <PATH>...` and `gru schema --write|--check`.
- `examples/`: workflow `implement-ticket`, four tasks and Markdown prompts
  exercising sequential stages, a parallel barrier, templates, retries and both
  backends.
- Stub crates with documented responsibilities only: `gru-isolation`,
  `gru-tui` (plus CLI runtime wiring not yet added).
- Docs: `README.md`, `CONTRIBUTING.md`, `SECURITY.md`, `CODE_OF_CONDUCT.md`,
  `CHANGELOG.md`, dual licenses (`LICENSE-MIT`, `LICENSE-APACHE`), and
  `docs/{architecture,spec-format,cli,tui,security,compatibility,testing,roadmap}.md`.
- ADRs `docs/adr/0001`–`0016` (through worktree/policy isolation, testing,
  sanitizers/coverage, and pure engine/journal/cache/backend protocol).

## CI and branch protection

Workflows:

- `.github/workflows/ci.yml` → **CI**: `Check (ubuntu-latest)`,
  `Check (windows-latest)` (fmt, clippy `-D warnings`, tests, schema check,
  validate examples), `cargo deny`, and `Coverage (llvm-cov)`.
- `.github/workflows/sanitizers.yml` → **Sanitizers**: `ASan + LSan`, `TSan`,
  `MSan (non-blocking)`, `Miri (non-blocking)`.

Last verified runs on `62c9268` (all green):

- CI: <https://github.com/Pmalva87/gru-agent/actions/runs/51988161019> —
  `Check (ubuntu-latest)`, `Check (windows-latest)`, `cargo deny` and
  `Coverage (llvm-cov)` all succeeded. Coverage artifact `coverage-report`
  contains `lcov.info` and HTML; workspace lines **84.67%**, `gru-spec`
  **78.40%**, `gru-core` **95.18%**, `gru-journal` **86.33%**, `gru-backend`
  **91.67%** (floors 80% / 75% / 90% / 85% / 90% enforced).
- Sanitizers: <https://github.com/Pmalva87/gru-agent/actions/runs/51988161054> —
  `ASan + LSan`, `TSan`, `MSan (non-blocking)` and `Miri (non-blocking)` all
  succeeded (Miri ran pure `gru-spec` template tests and pure `gru-core`
  tests; the slow scheduling proptest is ignored under Miri).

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
  deliberately (update `sanitizers.yml`, `docs/testing.md`, `docs/adr/0015`,
  this file), run the jobs and verify before merging.
- `cargo-llvm-cov` pinned to **0.9.4** in CI and docs; `cargo-deny` 0.22.3 was
  used locally.

### Sanitizers and coverage details

See `docs/testing.md` for full rationale, flags, local commands and thresholds,
and ADR 0015/0016. Key points not to regress:

- Sanitizer jobs use `-Zbuild-std --target x86_64-unknown-linux-gnu --all-targets`
  (`--all-targets` skips doctests, which cannot link against instrumented std
  under TSan/MSan because rustdoc does not receive `RUSTFLAGS`). `unsafe_code`
  is forbidden workspace-wide, but dependencies and future runtime code still
  benefit.
- **ASan + LSan** and **TSan** are blocking. **MSan** and **Miri** are
  non-blocking (`continue-on-error: true` on the test step). Miri runs:
  `cargo miri test --locked -p gru-spec --lib template::` and
  `cargo miri test --locked -p gru-core --lib tests::`. Local Miri run on
  `gru-core` passed 24 tests with the proptest ignored (~103s after build).
- **CFI is not enabled.** It was evaluated on `nightly-2026-12-25`; with
  `-Zsanitizer=cfi -C lto=fat -C linker-plugin-lto -C codegen-units=1
  -C embed-bitcode=yes` the build completed but the `gru-spec` test binary
  trapped with `SIGILL`. It is optional hardening, not a bug detector; revisit
  later if desired.
- Coverage floors: **workspace ≥ 80% lines**, **`gru-spec` ≥ 75%**,
  **`gru-core` ≥ 90%**, **`gru-journal` ≥ 85%**, **`gru-backend` ≥ 90%**.
  Baseline is 84.67% / 78.40% / 95.18% / 86.33% / 91.67% (`gru-cli/src/main.rs`
  is still at 0% and untested). Raise floors as tests grow; never lower a floor
  without documented reason in the PR.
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

## Next step: M3 (runtime loop, Claude adapter, policy isolation)

Read `docs/architecture.md`, `docs/roadmap.md` (M3), `docs/security.md`,
`docs/compatibility.md`, `docs/cli.md`, `docs/testing.md` and ADRs
0005/0006/0008/0009/0011/0013/0016 before starting. Work items:

1. Runtime loop wiring `RunEngine`, `Journal` and a `Backend`:
   `journal.append(...)` decisions/events before acting; reconstruct state via
   `replay_engine`; execute pending commands; persist terminal snapshot and
   cache successful schema-valid attempts via `AttemptCache`; support crash
   resume without re-running completed steps.
2. CLI commands `gru run`, `gru resume`, `gru inspect`, `gru replay` (and add
   integration tests with `FakeBackend`; lift `gru-cli` coverage above 0%).
3. Git worktree lifecycle per task from a pinned base commit (`gru-isolation`),
   merge decisions owned by the engine; policy isolation (permission brokerage,
   env allowlist, scratch home, secret redaction, output caps, process-tree
   termination on Unix/Windows); schema validation of task inputs before spawn
   and outputs after.
4. Claude Code adapter using `--output-format stream-json`, `--json-schema`,
   `--resume` and strict per-run flags; fresh session per attempt, retry
   resumes the same session with schema validation feedback only. Adapt
   backend stream errors to `AttemptFailed`/`AttemptCompleted` facts.
5. Fault-injection tests around the live-process wrapper using fixtures where
   practical (hanging child, crash mid-stream, partial/garbage lines, oversized
   line, unknown events, missing usage, non-UTF-8, non-zero exit after partial
   output); never require credentials or live model CLIs in CI.

Later milestones (M4–M6) cover the OpenCode adapter, TUI + hardening, and
optional container isolation + fixture tooling. Live Claude/OpenCode CLI calls
remain out of CI (`gru smoke` planned later).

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
  schema errors only. `gru-core` must stay free of I/O, clocks, randomness and
  process spawning.
- Journal recovery truncates only an unterminated final line; complete corrupt
  lines fail loudly. Replay validates `RunStarted` metadata (including base
  commit) and recorded decisions. Cache is content-addressed and immutable;
  only schema-valid successful outputs are stored.
- Security default is worktree + policy isolation for trusted repositories,
  not a hostile-code boundary; container tier deferred. Never run live model
  CLIs in CI or commit credentials/prompts from private work.
- Sign off commits (`git commit -s`, DCO). CI must be green on Linux + Windows,
  `cargo deny`, coverage floors, ASan + LSan and TSan. Keep `main` linear
  (rebase/squash or direct fast-forward commits) because linear history is
  required; open PRs for non-trivial work and update required checks when a
  gate is promoted.
- `cargo deny` policy is in `deny.toml` (MIT, MIT-0, Apache-2.0, etc. allowed);
  Dependabot is configured for Cargo and GitHub Actions. New dependencies are
  `sha2`, `proptest` (dev), and path deps among workspace crates.
- Update this `HANDOFF.md` at the end of each session with state, verified
  runs, decisions and the next concrete step.

## Open follow-ups

- Configure `CODECOV_TOKEN` + Codecov app and enable patch coverage status.
- Decide when MSan/Miri are stable enough to promote to blocking; revisit CFI
  optionally.
- Add CLI integration tests to lift `gru-cli` coverage above 0% (planned M3).
- Raise remaining coverage floors as M3 runtime tests land (especially
  `gru-spec` toward 85–90%).
- Bump `actions/upload-artifact` to clear the Node 20 deprecation annotation.
