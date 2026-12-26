# Contributing to gru-agent

Thanks for considering a contribution. This is a pre-alpha project; design
discussion before large changes is strongly recommended.

## Ground rules

- Be respectful; see [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
- Report security issues privately as described in [SECURITY.md](SECURITY.md),
  never in public issues or pull requests.
- Never include secrets, tokens, private prompts or proprietary repository
  contents in issues, fixtures or commits.
- Sign off every commit (`git commit -s`) to certify the
  [Developer Certificate of Origin](https://developercertificate.org/). No CLA
  is required.

## Development setup

- Rust 1.100.1 is pinned in `rust-toolchain.toml` with `rustfmt` and `clippy`.
- `cargo-deny` is optional locally, required in CI.
- Sanitizer jobs use a pinned nightly (`nightly-2026-12-25`) with `rust-src`
  and `miri`; bump it deliberately (Dependabot does not).
- Coverage uses stable `1.100.1`, `llvm-tools-preview` and `cargo-llvm-cov`
  version `0.9.4`.
- No live Claude or OpenCode credentials are needed for the test suite.

Run the full local check before opening a pull request:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo run --locked -p gru-cli -- schema --check
cargo run --locked -p gru-cli -- validate examples
cargo deny check
```

### Sanitizers, Miri and coverage

These run in CI; reproduce them locally when touching unsafe-adjacent
dependencies, concurrency, parsing or tests. Full flags, rationale and the
current thresholds are in [docs/testing.md](docs/testing.md).

```sh
# Sanitizers (Linux x86_64, pinned nightly with rust-src)
export RUSTUP_TOOLCHAIN=nightly-2026-12-25
CARGO_TARGET_DIR=target/asan RUSTFLAGS="-Zsanitizer=address -Cdebuginfo=2" \
  ASAN_OPTIONS="detect_leaks=1:abort_on_error=1" LSAN_OPTIONS="detect_leaks=1" \
  cargo test -Zbuild-std --target x86_64-unknown-linux-gnu --workspace --locked --all-targets
CARGO_TARGET_DIR=target/tsan RUSTFLAGS="-Zsanitizer=thread -Cdebuginfo=2" \
  TSAN_OPTIONS="halt_on_error=1:second_deadlock_stack=1" \
  cargo test -Zbuild-std --target x86_64-unknown-linux-gnu --workspace --locked --all-targets

# Miri on the pure template tests
CARGO_TARGET_DIR=target/miri cargo miri test --locked -p gru-spec --lib template::

# Coverage gates (stable toolchain)
rustup component add llvm-tools-preview
cargo install cargo-llvm-cov --version 0.9.4 --locked
cargo llvm-cov --workspace --locked --lcov --output-path target/lcov.info
cargo llvm-cov report --summary-only
cargo llvm-cov report --fail-under-lines 70
cargo llvm-cov report --package gru-spec --fail-under-lines 75
```

ASan + LSan and TSan are blocking; MSan and Miri are non-blocking for now. CFI
is documented in `docs/testing.md` but not enabled yet. Coverage floors are a
ratchet: raise them as tests improve and never lower
one without explaining why in the PR. New code should come with meaningful
tests; avoid excluding production error paths just to raise the number.
Coverage is Linux-only because llvm-cov runs there; Windows correctness is
covered by the regular test matrix. Sanitizer runs use `--all-targets` to skip
doctests, which cannot link against instrumented std under TSan/MSan.

## Changing the specification

`crates/gru-spec/src/model.rs` is the source of truth for `gru/v1`. Any change
to the spec grammar or semantics must:

1. Update the Rust types with doc comments (they become schema descriptions).
2. Regenerate schemas with `cargo run -p gru-cli -- schema --write` and commit
   the result.
3. Add or update semantic checks and tests in `crates/gru-spec/src/validate.rs`.
4. Update `docs/spec-format.md` and add an ADR in `docs/adr/` when the decision
   is non-trivial.
5. Keep `examples/` valid so `gru validate examples` passes.

Breaking spec changes require a new `apiVersion` (for example `gru/v2`) rather
than silently changing `gru/v1` behaviour.

## Coding guidelines

- Keep `gru-core` pure: no I/O, process spawning, wall-clock time or
  randomness in its logic.
- Do not execute untrusted model output through a shell; pass argv arrays.
- Avoid `unsafe` (`unsafe_code = "forbid"` is set workspace-wide).
- New code must build and pass tests on Linux and Windows. If a feature is
  OS-specific, gate it behind `#[cfg(...)]` and document the fallback.
- Prefer explicit errors and typed data over stringly-typed interfaces.
- Keep dependencies minimal; CI runs `cargo deny` and Dependabot is enabled.

## Pull requests

- Keep changes focused and describe the motivation in the PR template.
- Add tests for behaviour changes; fixture-based tests are preferred over live
  CLI calls. Add tests for new branches/error paths so coverage does not drop.
- CI must be green: Linux + Windows checks, `cargo deny`, ASan + LSan, TSan and
  the coverage floors (MSan and Miri are currently non-blocking).
- By contributing you agree that your contribution is dual-licensed under
  MIT OR Apache-2.0.
