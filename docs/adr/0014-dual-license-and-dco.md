# ADR 0014: Dual MIT/Apache-2.0 license and DCO sign-off

- Status: Accepted
- Date: 2026-12-26

## Context

This is a new public Rust project. It needs a permissive, ecosystem-standard
license and a lightweight contribution certification.

## Decision

License the project under MIT OR Apache-2.0 at the user's option, with both
license files committed. Contributors sign off commits (`git commit -s`) under
the Developer Certificate of Origin; no CLA is required. Security reports go
through GitHub private vulnerability reporting.

## Consequences

The project is compatible with the Rust ecosystem and corporate use. License
metadata is checked in CI via `cargo-deny`.
