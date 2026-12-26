# ADR 0010: CLI and TUI interface

- Status: Accepted
- Date: 2026-12-26

## Context

Users need a scriptable interface for automation and a live view for long
running agent runs. A web UI is significantly more work.

## Decision

Build a `gru` CLI as the primary interface (`validate`, `schema`, then `run`,
`resume`, `inspect`, `replay`), plus a read-only terminal dashboard in
`gru-tui` using `ratatui` starting in M5. `gru-tui` consumes the journal and
live run events and never changes run semantics. Non-TTY output stays plain
line-oriented text. A web UI is not planned.

## Consequences

The CLI is easy to test and script; the TUI adds observability without a
network service. TUI cancellation requests go through the runtime, not the
event log.
