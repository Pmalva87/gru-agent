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
  CLI calls.
- CI must be green on Linux and Windows plus `cargo deny`.
- By contributing you agree that your contribution is dual-licensed under
  MIT OR Apache-2.0.
