# Testing strategy

The test suite must give strong confidence in the deterministic core without
ever calling a live model CLI. Live model tests are intentionally excluded for
now (ADR 0011). Quality gates — sanitizers, Miri and coverage — are described
below and recorded in ADR 0015.

## Current tests (M0–M3)

`crates/gru-spec` contains 20 tests covering:

- template parsing, escaping, whole-value type preservation, nested fields and
  array indices, error cases;
- meta-schema rejection of unknown fields and invalid output schemas;
- semantic checks (overlapping tool patterns, identifiers, workflow parallel
  visibility);
- prompt template root restrictions;
- directory validation: the committed `examples/` validate cleanly, and a
  temporary directory test verifies unknown-task and missing-prompt reporting;
- runtime spec loaders: workflow/task file loading, prompt and system-prompt
  rendering, kind/JSON/I/O errors, task catalog directory scans (ignoring
  non-task JSON), duplicate detection and default task path resolution.

`crates/gru-core` contains 25 tests covering every state transition
(sequence, parallel barrier, branch failure cancelling siblings, retries only
on schema-invalid with feedback, retry exhaustion, attempt/run budgets
including failed-attempt usage, concurrency cap, timeout/cancel, invalid
inputs/outputs, usage monotonicity) plus `proptest` invariants over generated
workflows (dependency order, barriers, retry bounds, budget ceilings,
concurrency, termination).

`crates/gru-journal` contains 15 tests covering journal append/open round
trips, JSONL version/sequence/checksum fields, torn final-line recovery and
truncation, every corruption/error case, canonical JSON/digest stability,
metadata privacy in `RunStarted`, replay equality with live engine runs
(success, retry, cancel, failed), crash-prefix pending commands, replay
mismatch/ordering rejection, cache key sensitivity, immutable checksummed
entries, schema re-validation on lookup, and `proptest` key invariants.

`crates/gru-backend` contains 29 active unit tests (plus one ignored process
helper entry point used by subprocess tests) covering the normalized event
model, all NDJSON fixtures, unknown event retention, missing-usage conservative
estimation, malformed JSON/UTF-8/fields, empty/CRLF/truncated streams, terminal
failure mapping, line/stream/output caps, session continuity and scripted
fault injection through `FakeBackend`, plus a `proptest` parser no-panic
sweep. M3 additions cover the bounded process wrapper (streaming lines,
stdin writing, non-zero exits, timeout and cancellation, Unix process-group
grandchild termination, callback errors, stderr truncation and line/stream
caps), the Claude adapter (strict flag/args generation, flags hash, stream
translation for text/tool/usage/errors, redaction, CRLF/blank lines, missing
usage estimates and spawn/non-zero failures) and `run_observed` streaming.

`crates/gru-isolation` contains 12 tests covering canonical path containment
(including symlink escape rejection and normalization), env allowlist/scratch
home setup, secret redaction and terminal sanitization, tool policy
(deny-wins, default network denial, globs, empty allow = deny), and real git
worktree lifecycle (pinned base, dirty-tree refusal, branch/hook/autocrlf
configuration, reuse conflict checks, preserved uncommitted work on reuse and
branch retention after removal).

`crates/gru-cli` contains 18 integration tests under `tests/runtime.rs` driven
by temporary git repositories, `FakeBackend` and (on Unix) local fake Claude
shell scripts. They cover successful runs, manifest/journal/output/cache
persistence, cache hits (including preserving usage baseline after a crashed
in-flight attempt), schema-invalid retries resuming a session with feedback,
non-retried failures and cache exclusion, backend error mapping/redaction,
streaming usage journaling and budget-overrun cancellation of live scripts,
isolated worktree/scratch/env/policy preparation, dry-run without state or
worktrees, crash-prefix resume (including committing pending decisions),
parallel-stage deterministic sequencing and sibling cancellation, validation
and missing-run errors, and CLI `run`/`resume`/`inspect`/`replay`/`schema`/
`validate` behavior including exit codes and JSON output.

### Checks run in CI

| Gate | Where | Blocking? | What it catches |
| --- | --- | --- | --- |
| `cargo fmt --all --check` | `ci.yml` (Linux + Windows) | yes | formatting drift |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | `ci.yml` (Linux + Windows) | yes | common mistakes and lint regressions |
| `cargo test --workspace --locked` | `ci.yml` (Linux + Windows) | yes | unit/integration test failures |
| `gru schema --check` | `ci.yml` (Linux + Windows) | yes | generated meta-schemas out of sync with Rust types |
| `gru validate examples` | `ci.yml` (Linux + Windows) | yes | committed examples invalid |
| `cargo deny check` | `ci.yml` | yes | advisories, banned crates, license/source policy |
| ASan + LSan, TSan | `sanitizers.yml` | yes | memory errors, leaks, data races |
| MSan, Miri | `sanitizers.yml` | no (non-blocking) | uninitialized memory, Rust-level UB |
| LLVM coverage floors + artifacts | `ci.yml` | yes | coverage dropping below agreed floors |
| Codecov upload + patch status | `ci.yml` / `codecov.yml` | upload only (when token set) | changed-lines coverage once enabled |

The `check` job runs on `ubuntu-latest` and `windows-latest`; sanitizer and
coverage jobs run on `ubuntu-latest` x86_64 only (see limitations below).

## Sanitizers (nightly, Linux x86_64)

Why these exist: `unsafe_code = "forbid"` is set workspace-wide and our own
crates avoid `unsafe`, but dependencies (JSON parsing, filesystem walking, and
later process/async code) are not all `unsafe`-free, and future runtime code
will manage child processes, threads and shared state. Sanitizers catch classes
of bugs that ordinary tests and the type system cannot: out-of-bounds accesses,
use-after-free, leaks, uninitialized reads and data races.

### Toolchain and invocation

- Rust's sanitizer flags (`-Zsanitizer=...`) are nightly-only and instrumenting
  `std` requires `-Zbuild-std`, so these jobs use a **pinned nightly**:
  `nightly-2026-12-25` with the `rust-src` component (and `miri` for Miri).
- The nightly pin is deliberate and is **not** touched by Dependabot. Bump it
  manually, run the sanitizer jobs locally or through a PR, and update this
  document and `HANDOFF.md` when the pin changes.
- Commands compile for the explicit host target
  (`--target x86_64-unknown-linux-gnu`) and use `--all-targets` instead of the
  default test set. `--all-targets` runs lib, bin, test, bench and example
  targets but skips doctests: rustdoc compiles doctests without `RUSTFLAGS`, so
  linking them against a TSan/MSan-instrumented `std` fails with a sanitizer
  ABI mismatch. We have no doctests; if that changes, test them under the normal
  `cargo test` job rather than the sanitizers.
- Each sanitizer uses its own cache prefix and target directory so builds do
  not clobber each other. Cold sanitizer builds are slow (rebuilding `std` with
  instrumentation/LTO); caches make subsequent runs much faster.

| Backend | Flags / environment | Blocking | Why it is useful here |
| --- | --- | --- | --- |
| ASan + LSan | `RUSTFLAGS="-Zsanitizer=address -Cdebuginfo=2"`, `ASAN_OPTIONS=detect_leaks=1:abort_on_error=1`, `LSAN_OPTIONS=detect_leaks=1` | **yes** | Catches out-of-bounds, use-after-free, double-free and leaks. Most valuable for dependencies and the future process/exec runtime. Runs all workspace targets. |
| TSan | `RUSTFLAGS="-Zsanitizer=thread -Cdebuginfo=2"`, `TSAN_OPTIONS=halt_on_error=1:second_deadlock_stack=1` | **yes** | Detects data races and some lock misuse. Mostly a smoke gate until async/concurrency lands in M2/M3, then essential for the journal, scheduler and parallel branches. Runs all workspace targets. |
| MSan | `RUSTFLAGS="-Zsanitizer=memory -Zsanitizer-memory-track-origins -Cdebuginfo=2"`, `MSAN_OPTIONS=halt_on_error=1:exit_code=86` | no | Detects use of uninitialized memory with origin tracking. Kept non-blocking initially because whole-tree instrumentation can surface issues in third-party crates or std and may need triage; promote to blocking once its signal is stable. |
| Miri | `cargo miri test --locked -p gru-spec --lib template::` and `cargo miri test --locked -p gru-core --lib tests::` | no | Interprets Rust MIR and checks aliasing/Stacked Borrows, uninitialized values, invalid casts and other UB that ASan cannot see. Scoped to pure template and engine tests because Miri is very slow and does not support all filesystem/process/FFI behaviour needed by other tests; the slow scheduling proptest is ignored under Miri. Expand to other pure modules as they land. |

### CFI (not enabled yet)

**Control-Flow Integrity** instruments indirect call targets so that
control-flow hijacking through corrupted function pointers or vtable pointers is
detected. It is hardening rather than a bug detector, requires fat LTO (slow
builds), and is optional for this project. It was tried locally on
`nightly-2026-12-25` with
`RUSTFLAGS="-Zsanitizer=cfi -C lto=fat -C linker-plugin-lto -C codegen-units=1 -C embed-bitcode=yes -Cdebuginfo=2"`:
the workspace built, but the `gru-spec` test binary trapped with `SIGILL`,
indicating CFI failures that need investigation (linker/LTO configuration or
false positives) before the gate would carry useful signal. It is therefore
**not part of CI yet**; revisit as an optional non-blocking job in M5 once a
working configuration is found. Do not add it as a required check before then.

### Deliberately skipped sanitizers

- **DFSan** (data-flow/taint tracking): custom instrumentation and large
  overhead for a threat (secret taint tracking) better handled by the policy
  layer; not useful for this codebase now.
- **HWASan**: requires aarch64 hardware tagging; GitHub-hosted Linux x86_64
  runners do not support it.
- **SafeStack / ShadowCallStack**: hardening techniques, not bug detectors, and
  platform/ABI limited.
- **Valgrind**: slower and largely redundant with ASan + LSan.

### Reproducing locally

```sh
rustup toolchain install nightly-2026-12-25 --profile minimal \
  --component rust-src --component miri

# ASan + LSan
CARGO_TARGET_DIR=target/asan RUSTUP_TOOLCHAIN=nightly-2026-12-25 \
  RUSTFLAGS="-Zsanitizer=address -Cdebuginfo=2" \
  ASAN_OPTIONS="detect_leaks=1:abort_on_error=1" LSAN_OPTIONS="detect_leaks=1" \
  cargo test -Zbuild-std --target x86_64-unknown-linux-gnu --workspace --locked --all-targets

# TSan
CARGO_TARGET_DIR=target/tsan RUSTUP_TOOLCHAIN=nightly-2026-12-25 \
  RUSTFLAGS="-Zsanitizer=thread -Cdebuginfo=2" \
  TSAN_OPTIONS="halt_on_error=1:second_deadlock_stack=1" \
  cargo test -Zbuild-std --target x86_64-unknown-linux-gnu --workspace --locked --all-targets

# MSan
CARGO_TARGET_DIR=target/msan RUSTUP_TOOLCHAIN=nightly-2026-12-25 \
  RUSTFLAGS="-Zsanitizer=memory -Zsanitizer-memory-track-origins -Cdebuginfo=2" \
  MSAN_OPTIONS="halt_on_error=1:exit_code=86" \
  cargo test -Zbuild-std --target x86_64-unknown-linux-gnu --workspace --locked --all-targets

# Miri (pure template and engine tests)
CARGO_TARGET_DIR=target/miri RUSTUP_TOOLCHAIN=nightly-2026-12-25 \
  cargo miri test --locked -p gru-spec --lib template::
CARGO_TARGET_DIR=target/miri RUSTUP_TOOLCHAIN=nightly-2026-12-25 \
  cargo miri test --locked -p gru-core --lib tests::
```

If ASan or TSan aborts on a newer kernel with an "unexpected memory mapping"
error, the kernel's ASLR entropy is too high for the sanitizer runtime. Either
run the test command under `setarch "$(uname -m)" -R` or, in a disposable CI
runner, lower `vm.mmap_rnd_bits` to 28.

### Sanitizer limitations

- Linux x86_64 only. Windows and macOS still get the normal test, clippy, fmt,
  schema and validation jobs.
- They execute the same unit tests as normal CI with instrumentation; they do
  not add new behavioural assertions, and they never invoke live model CLIs.
- M3 adds threads/channels in the shared process wrapper and journaled runtime
  loops; TSan now covers that code under the same workspace test run. MSan
  still has limited value until more FFI/unsafe dependencies are exercised.
- Miri covers only the selected pure tests, not the whole workspace.
- CFI is not enabled yet (see above); if added later it will be non-blocking and
  optional hardening rather than a correctness requirement.

## Code coverage

We use [`cargo-llvm-cov`](https://github.com/taiki-e/cargo-llvm-cov) `0.9.4`
on the pinned stable toolchain (`1.100.1`) with the `llvm-tools-preview`
component. It uses LLVM's source-based coverage instrumentation (accurate
line/region/function mapping, including generics and macros) and works without
changing test code. Alternatives considered:

- **tarpaulin**: single-platform, less accurate line mapping and historically
  more quirks with async/proc macros.
- **grcov**: works but needs a more manual instrument/merge workflow; useful
  later only if we need to merge coverage from multiple platforms.

Coverage is a tool to find untested code and error paths and to prevent silent
regressions, not a correctness proof. A high line percentage can still assert
little; tests still need meaningful assertions.

### Local usage

```sh
rustup component add llvm-tools-preview
cargo install cargo-llvm-cov --version 0.9.4 --locked

cargo llvm-cov --workspace --locked --lcov --output-path target/lcov.info
cargo llvm-cov report --summary-only
cargo llvm-cov report --html   # opens/creates target/llvm-cov/html
```

### CI gates and baseline

The CI `coverage` job runs on `ubuntu-latest` on every push to `main` and every
pull request:

1. runs the workspace tests with coverage and writes `target/lcov.info`;
2. prints a summary and builds `target/llvm-cov/html`;
3. enforces the **workspace line floor: 80%**;
4. enforces package line floors: **`gru-spec` 75%**, **`gru-core` 90%**,
   **`gru-journal` 85%**, **`gru-backend` 90%**;
5. uploads `target/lcov.info` and `target/llvm-cov/html` as the
   `coverage-report` artifact even if a gate fails;
6. uploads to Codecov if the optional `CODECOV_TOKEN` repository secret is set.

Baseline measured after M3 (2026-12-27): **87.24% lines workspace-wide**,
`gru-spec` **84.11%**, `gru-core` **95.18%**, `gru-journal` **85.94%**,
`gru-backend` **93.18%**, `gru-isolation` **88.84%** and `gru-cli` **78.32%**
(including CLI runtime wiring and integration tests; `gru-tui` still has no
code). Floors remain workspace 80%, `gru-spec` 75%, `gru-core` 90%,
`gru-journal` 85% and `gru-backend` 90%; they are set a few points below the
baseline so formatting-only or CI-tooling PRs do not go red while still
catching regressions. Ratchet policy:

- raise a floor when the baseline moves up; never lower a floor without a
  documented reason in the PR;
- hold `gru-core` at **≥ 90%** (currently 95.18%) and consider adding floors
  for `gru-isolation`/`gru-cli` as M5 hardens them;
- gate pure logic per package. Workspace totals are diluted by the empty
  `gru-tui` stub, so per-package floors are more honest;
- keep adapters split into a pure parser/translator (fixture-tested and
  covered) plus a thin process-spawning shell, rather than excluding adapter
  code wholesale;
- exclude only `tests/` and `benches/` in `codecov.yml`; do not exclude
  production error paths just to improve a number.

### Codecov and patch coverage

`codecov.yml` configures a **patch (changed-lines) target of 80%** and an
informational project status (`target: auto`, 1% threshold). Patch coverage is
important because it stops new code from being merged without tests even when
the legacy baseline is lower. It needs the Codecov GitHub app installed and a
`CODECOV_TOKEN` secret; until then the upload step is skipped, the CI gates and
artifacts still work, and no Codecov status check is created. The upload uses
`fail_ci_if_error: false` so a Codecov outage cannot block PRs. Once the token
is configured, make the patch status a required check (and revisit making
MSan/Miri blocking once they have a stable signal) through branch protection.

## Tests by layer

### `gru-core` (implemented in M2)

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
- Run Miri on the pure state machine once it exists (enabled in M2; the
  proptest is skipped under Miri for speed).

### `gru-journal` (implemented in M2)

- Append/flush/read round trips, including torn final line recovery.
- Replay equals live state for recorded journals.
- Content-addressed key stability across platforms and key changes on any
  input/spec/base commit change.
- Cache never returns failed or schema-invalid attempts.

### `gru-backend` (protocol/fake/fixtures in M2; Claude adapter and process wrapper in M3; OpenCode in M4)

- **Fake backend** plus recorded NDJSON fixtures for every case listed in
  [compatibility.md](compatibility.md).
- **Fault injection**: hanging child, crash mid-stream, partial/garbage lines,
  oversized line, unknown event types, missing usage fields, non-UTF-8 output,
  non-zero exit after partial output.
- Parser never panics on arbitrary bytes (fuzz-style input sweep or proptest).

### Runtime and isolation (implemented in M3)

- Worktree creation/cleanup against real temporary git repositories, including
  pinned base checks, hook bypass and reuse/dirty-work preservation.
- Policy checks: containment/symlink escape rejection, env scrub allowlist,
  default tool denies, redaction and terminal sanitization. Windows-specific
  junction/verbatim-path cases remain in the M5 cross-platform hardening pass.
- Process-tree termination: Unix process-group test verifies a spawned
  grandchild is killed on timeout; the direct-child fallback runs on all
  platforms (Windows uses `taskkill /T /F` plus direct kill; Job Objects are
  planned for M5).
- Streaming usage budget overrun cancels a live child early and records spend.
- Runtime integration tests use temporary git repos and `FakeBackend`; Unix
  tests additionally exercise the real process wrapper through local fake
  Claude scripts without credentials or a live model CLI.

### CLI and TUI (CLI implemented in M3; TUI M5)

- CLI integration tests using a fake backend and fake Claude scripts.
- Snapshot tests for validation diagnostics.
- TUI state rendering tests against synthetic journals; no real terminal
  needed (ratatui `TestBackend`).

## What is deliberately not tested in CI

- Live Claude Code or OpenCode sessions: they cost credentials/tokens, need
  network access and are non-deterministic. A manual `gru smoke` command is
  planned for later to refresh fixtures, but is not part of CI.
- Sanitizer/coverage runs on Windows: the normal Linux + Windows test jobs cover
  correctness there, while sanitizer instrumentation is nightly/Linux x86_64.
- Doctests under sanitizers (see above).

When adding a bug fix, prefer a deterministic regression test using a fixture
or fake backend over a live test.
