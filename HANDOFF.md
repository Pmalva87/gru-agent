# HANDOFF

Notes for a new working session picking up `gru-agent`. Last updated
2026-12-27 (after M3 implementation commit `7755f7e`).

## Where things are

- Repository: <https://github.com/Pmalva87/gru-agent> (public), default branch
  `main`, remote `origin` (`git@github.com:Pmalva87/gru-agent.git`).
- Local checkout: `/home/pcorreia/dev/gru-agent`.
- State: **pre-alpha**. Milestones **M0** (repository bootstrap), **M1**
  (specification layer), **M2** (pure engine, journal/cache, backend protocol
  with fake backend and fixtures) and **M3** (runtime loop, Claude Code
  adapter, policy isolation, `run`/`resume`/`inspect`/`replay` CLI commands)
  are implemented. OpenCode (M4), TUI + live parallel execution/cross-platform
  hardening (M5), and optional container isolation + fixture tooling (M6) are
  specified in `docs/` and tracked in `docs/roadmap.md` but are **not
  implemented yet**. M3 executes attempts sequentially, rejects OpenCode tasks
  until M4, and does not automatically merge task branches.
- Latest commits:
  - `8656da3` Initial gru-agent project bootstrap
  - `1dcbc72` Add sanitizer, Miri and coverage quality gates (and `HANDOFF.md`)
  - `62c9268` Implement M2 pure engine, journal and backend fixtures
  - `4cdbcd4` Update HANDOFF after M2 verification
  - `7755f7e` Implement M3 runtime, Claude adapter and policy isolation
  - plus the docs-only commit updating this `HANDOFF.md` after `7755f7e`.

## What is implemented

- `crates/gru-spec`: typed `gru/v1` workflow/task model (`model.rs`), generated
  JSON Schema draft 2020-12 meta-schemas (`schema.rs` → `schemas/`), strict
  placeholder template parser/linter/renderer (`template.rs`), semantic and
  directory validation (`validate.rs`), and runtime loaders (`load.rs`):
  workflow/task loading, prompt/system-prompt rendering, repeatable task
  catalogs, default task path resolution and workflow-task verification. 20
  unit tests.
- `crates/gru-core`: pure deterministic state machine (`engine.rs`):
  `RunEngine` constructed from validated workflow/tasks/inputs, `start`,
  `handle(Event)` and `cancel` returning `Command`s (`StartAttempt`,
  `CancelAttempt`), `RunSnapshot`/`RunState`/`RunFailure`, usage
  reconciliation, ordered stages, parallel all-succeed barriers with sibling
  cancellation, schema-invalid-only retries with resume feedback, per-attempt
  and run budgets, concurrency caps, timeouts/cancellation and rendered final
  outputs. No I/O, processes, clocks or randomness. 25 tests including
  `proptest` scheduler invariants.
- `crates/gru-journal`: versioned checksummed append-only `journal.jsonl`
  (`journal.rs`, `JOURNAL_VERSION = 1`) with contiguous sequence checks,
  torn-final-line truncation/recovery, strict corruption errors, metadata-only
  `RunStarted` digests (including `baseCommit`), `replay_engine` verifying
  recorded decisions/snapshots and exposing crash-prefix pending commands and
  `pending_decision`, plus `AttemptCache` (`cache.rs`): canonical
  content-addressed SHA-256 keys, immutable checksummed entries, temp+atomic
  rename writes, schema validation on store and lookup. Private Unix
  permissions (`0600` files / `0700` dirs) and hardened `validate_run_id`. 15
  tests.
- `crates/gru-backend`: shared `Backend` trait with `run` and streaming
  `run_observed`, normalized `BackendEvent` model, strict NDJSON fixture parser
  with line/stream/output caps, CRLF/blank/unknown-event tolerance, typed
  errors for malformed/truncated/oversized/invalid-usage/terminal/exit
  failures, conservative missing-usage estimation marked `estimated: true`,
  session continuity, deterministic `FakeBackend` with scripted
  fixtures/timeouts/non-zero exits, shared bounded process wrapper
  (`process.rs`: explicit argv, `env_clear`, streaming stdout lines, stdin
  writer thread, timeout/cancel, line/stream/stderr caps, Unix process-group
  tree termination and Windows `taskkill /T /F` + direct-kill fallback), and
  the Claude Code adapter (`claude.rs`): strict per-run flags, version probe,
  flags digest, stream-json translation for sessions/text/tool
  calls/results/usage/errors, cumulative usage monotonicity, redaction and
  `--resume` retry support. 29 active unit tests plus one ignored process
  helper entry point, and NDJSON fixtures under
  `crates/gru-backend/tests/fixtures/`.
- `crates/gru-isolation`: policy-tier isolation. `worktree.rs` creates one git
  worktree and `gru/<run-id>/<step-id>` branch per step from the pinned base
  commit with an empty private hooks dir and `core.autocrlf=false`; verifies
  branch/base ancestry on reuse while deliberately preserving uncommitted work
  from an interrupted attempt; refuses dirty main trees. `env.rs` builds the
  allowlisted per-attempt environment and scratch home/config/temp directories;
  `path.rs` provides canonical containment (symlink escape rejection, Windows
  prefix/case normalization); `policy.rs` implements deny-wins tool patterns
  with default network-tool denial and deny-by-default empty allow lists;
  `redact.rs` redacts known secrets/token patterns and sanitizes terminal
  previews. 12 tests.
- `crates/gru-cli`: `gru validate`, `gru schema --write|--check`, plus M3
  runtime commands `gru run` (including `--dry-run`, `--allow-dirty`,
  `--repo`, `--base`, `--tasks`, `--state-dir`, `--run-id`, `--claude-bin` /
  `GRU_CLAUDE_BIN`), `gru resume`, `gru inspect [--json]` and
  `gru replay [--json]`. `src/runtime.rs` wires `RunEngine`, `Journal`,
  `AttemptCache`, `gru-isolation` and backend factories: atomic manifest
  persistence, private state layout, deterministic journal ordering
  (`RunStarted`, event/decision pairs, synchronous `RawBackendEvent` streaming
  records, cache-hit records, `RunFinished`), crash-prefix resume committing
  pending decisions and restarting in-flight attempts, run/pending
  cancellation, inspect/replay reports. 18 integration tests in
  `tests/runtime.rs` using temporary git repos, `FakeBackend` and Unix-only
  local fake Claude scripts (never live model CLIs).
- `examples/`: workflow `implement-ticket`, four tasks and Markdown prompts
  exercising sequential stages, a parallel barrier, templates, retries and both
  backends.
- Stub crate: `gru-tui` (M5).
- Docs: `README.md`, `CONTRIBUTING.md`, `SECURITY.md`, `CODE_OF_CONDUCT.md`,
  `CHANGELOG.md`, dual licenses (`LICENSE-MIT`, `LICENSE-APACHE`), and
  `docs/{architecture,spec-format,cli,tui,security,compatibility,testing,roadmap}.md`.
- ADRs `docs/adr/0001`–`0016` (through worktree/policy isolation, testing,
  sanitizers/coverage, and pure engine/journal/cache/backend protocol).

### M3 decisions and limitations

- The runtime executes queued attempts sequentially even in parallel stages;
  live parallel execution/cancellation is deferred to M5. The pure engine's
  parallel/sibling-cancellation semantics are already implemented and tested.
- Each step worktree branches from the pinned base commit. M3 performs no
  automatic merge/cherry-pick into the main checkout or between step
  worktrees; branches are retained for future engine-owned merge decisions and
  operator inspection.
- Cache key includes backend version and flags digest, so cache lookup happens
  after worktree/scratch preparation and the `--version` probe. A cache hit
  never spawns a model session but still pays setup/probe. A cache hit after a
  crashed in-flight attempt completes with the journal's committed usage
  baseline rather than zero so recorded spend is never lowered.
- Raw CLI stdout lines are not persisted; redacted normalized backend events are
  journaled synchronously as `RawBackendEvent` before the engine applies the
  attempt outcome. Observer errors propagate. Streaming cumulative usage is
  journaled as event/decision pairs and can cancel a live process when a budget
  ceiling is crossed.
- Claude permission brokerage uses `--permission-mode manual
  --permission-prompts none` plus per-run `--allowedTools`/`--disallowedTools`
  and `--settings` JSON; there is no runtime approval callback in M3 and
  permission-bypass flags are never emitted. Prompts/retry feedback go on
  stdin, never argv.
- Unix process-tree termination uses a process group (`process_group(0)`) with
  SIGTERM then SIGKILL. Windows M3 uses `taskkill /PID <pid> /T /F` plus a
  direct-kill fallback; Job Objects are deferred to M5.
- Engine-created worktrees preserve uncommitted edits on resume/retry only
  after verifying the checkout is a git worktree root on the expected branch
  containing the pinned base.
- State root/run/cache directories are private `0700` on Unix and
  manifest/journal/cache files `0600`; writes use atomic temp-file + rename
  where applicable.

## CI and branch protection

Workflows:

- `.github/workflows/ci.yml` → **CI**: `Check (ubuntu-latest)`,
  `Check (windows-latest)` (fmt, clippy `-D warnings`, tests, schema check,
  validate examples), `cargo deny`, and `Coverage (llvm-cov)`.
- `.github/workflows/sanitizers.yml` → **Sanitizers**: `ASan + LSan`, `TSan`,
  `MSan (non-blocking)`, `Miri (non-blocking)`.

Last verified remote runs on `62c9268` (all green; M3 commit `7755f7e` has
not been pushed/verified in CI yet):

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
  M3 local baseline is **87.24%** workspace-wide, `gru-spec` **84.11%**,
  `gru-core` **95.18%**, `gru-journal` **85.94%**, `gru-backend` **93.18%**,
  `gru-isolation` **88.84%**, `gru-cli` **78.32%** (all current floors pass;
  `gru-cli` includes runtime wiring + integration tests). Raise floors as tests
  grow; never lower a floor without documented reason in the PR.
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

Verified locally on `7755f7e` (using `--offline` and local helper binaries):

- `cargo fmt --all --check` — clean.
- `cargo clippy --workspace --all-targets --offline -- -D warnings` — clean.
- `cargo test --workspace --offline` — all pass: `gru-backend` 29 passed + 1
  ignored, `gru-cli` integration 18 passed, `gru-core` 25 passed,
  `gru-isolation` 12 passed, `gru-journal` 15 passed, `gru-spec` 20 passed.
- `cargo run --offline -q -p gru-cli -- schema --check` and `validate examples`
  — schemas up to date, `ok: validated 5 file(s): 1 workflow(s), 4 task(s)`.
- `/tmp/opencode/bin/cargo-deny-0.22.3-x86_64-unknown-linux-musl/cargo-deny check`
  — `advisories ok, bans ok, licenses ok, sources ok` (non-fatal warnings for
  unmatched allowed licenses and duplicate `syn`/`windows-sys`/`windows-link`
  versions).
- Coverage via `PATH=/tmp/opencode/bin:$PATH cargo llvm-cov --workspace --offline --summary-only`
  — numbers above.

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

## Next step: verify M3 in CI, then implement M4 (OpenCode adapter)

Concrete next move:

1. Push `7755f7e` + the `HANDOFF.md` commit (or open a PR) and verify all
   required Linux/Windows checks, `cargo deny`, coverage floors, ASan + LSan and
   TSan pass remotely. Watch the Windows job specifically for process-kill,
   path normalization and private-permission behavior; fix before starting M4.
2. Implement M4 from `docs/roadmap.md`, `docs/architecture.md`,
   `docs/compatibility.md`, `docs/security.md` and relevant ADRs: OpenCode
   adapter (`opencode run`) using strict per-run configuration directory /
   environment overrides, NDJSON stream parsing, session continuation semantics,
   version probing and fixtures/fake-script integration tests (never live
   OpenCode in CI). Replace the M3 unsupported-backend rejection.

Later milestones (M5–M6) cover live parallel execution + TUI + hardened
Windows/Linux isolation, and optional container isolation + fixture tooling.
Live Claude/OpenCode CLI calls remain out of CI (`gru smoke` planned later).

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
  only schema-valid successful outputs are stored. Every `Decision` must
  directly follow an engine call and equal deterministic engine output;
  `RawBackendEvent`/`CacheHit` are informational.
- Security default is worktree + policy isolation for trusted repositories,
  not a hostile-code boundary; container tier deferred. Never run live model
  CLIs in CI or commit credentials/prompts from private work.
- Sign off commits (`git commit -s`, DCO). CI must be green on Linux + Windows,
  `cargo deny`, coverage floors, ASan + LSan and TSan. Keep `main` linear
  (rebase/squash or direct fast-forward commits) because linear history is
  required; open PRs for non-trivial work and update required checks when a
  gate is promoted.
- `cargo deny` policy is in `deny.toml` (MIT, MIT-0, Apache-2.0, etc. allowed);
  Dependabot is configured for Cargo and GitHub Actions. Workspace deps added
  in M3: `clap` `env` feature, `rustix 1.1.7` (Unix process groups), `sha2`,
  `thiserror`, `serde_json` in isolation, path deps among workspace crates.
- Update this `HANDOFF.md` at the end of each session with state, verified
  runs, decisions and the next concrete step.

## Open follow-ups

- Push M3 and verify CI/sanitizer jobs remotely (no M3 remote run yet).
- Configure `CODECOV_TOKEN` + Codecov app and enable patch coverage status.
- Decide when MSan/Miri are stable enough to promote to blocking; revisit CFI
  optionally.
- Add floors for `gru-isolation` and `gru-cli` once M4/M5 harden them; raise
  `gru-spec` toward 85–90% if more loader/validation paths are added.
- Move Windows process-tree control to Job Objects in M5; add Windows
  junction/verbatim-path policy tests.
- Bump `actions/upload-artifact` to clear the Node 20 deprecation annotation.
