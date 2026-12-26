# ADR 0015: Sanitizers, Miri and coverage as CI quality gates

- Status: Accepted
- Date: 2026-12-26

## Context

The workspace forbids `unsafe` in our crates, but pulls in dependencies and will
soon own process spawning, threads, git worktrees and an append-only journal.
Ordinary tests on stable Linux and Windows do not catch memory errors, data
races, uninitialized reads, aliasing UB or untested error paths. We also want
PRs to be unable to merge code that lowers test coverage, without making the
pipeline slow or fragile.

## Decision

Keep the stable Linux + Windows check matrix and `cargo deny` as the primary
gate. Add two complementary layers on `ubuntu-latest` x86_64:

1. **Sanitizers** in `.github/workflows/sanitizers.yml` on a pinned nightly
   (`nightly-2026-12-25`), built with `-Zbuild-std` and `--all-targets`:
   ASan + LSan and TSan are blocking; MSan and Miri (scoped initially to the
   pure `gru-spec` template tests) are non-blocking until their signal is
   stable. CFI was evaluated locally: with fat LTO and
   `-C embed-bitcode=yes -C codegen-units=1` it built, but test binaries
   trapped with `SIGILL`, so CFI is documented and deferred rather than added
   as a failing/noisy job. Doctests are excluded from sanitizer runs because
   rustdoc does not receive `RUSTFLAGS` and cannot link against instrumented
   std under TSan/MSan. The nightly pin is bumped deliberately, not by
   Dependabot.
2. **Coverage** in the `ci.yml` `coverage` job using `cargo-llvm-cov` 0.9.4 on
   the pinned stable toolchain with `llvm-tools-preview`: enforce a 70% workspace
   line floor and a 75% `gru-spec` package line floor (baseline 74.67% /
   78.40%), upload lcov + HTML artifacts on every run, and optionally upload to
   Codecov when `CODECOV_TOKEN` is configured. `codecov.yml` asks Codecov for
   an 80% patch (changed-lines) target once enabled. Floors ratchet upward;
   `gru-core` is intended to reach ≥ 90% lines when it lands.

## Consequences

Memory/UB regressions and coverage drops fail PRs before merge, while
experimental detectors cannot block unrelated work. Sanitizer jobs are slower
and Linux-only and must be kept in sync with the nightly pin; coverage numbers
are an incomplete proxy for test quality, so meaningful tests remain required
and MSan/Miri and Codecov promotion (and any future CFI work) is tracked in
`docs/testing.md` and `HANDOFF.md`.
