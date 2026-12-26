# ADR 0011: Fixture-based testing; no live contract tests for now

- Status: Accepted
- Date: 2026-12-26

## Context

Real backend calls cost credentials/tokens and are non-deterministic. The
project wants repeatable tests from day one, but fixtures can drift from CLI
releases.

## Decision

Test the engine and adapters with a fake backend and recorded NDJSON fixtures
kept in the repository. CI never invokes live Claude or OpenCode sessions. Add
fault-injection tests and property tests on the scheduler.

Live contract tests are deferred; a manual fixture-recording command
(`gru smoke`) will be added later outside CI to refresh fixtures when CLI
versions change. Adapters probe CLI versions at startup and fail fast on
missing expected flags.

## Consequences

CI is fast, free and deterministic on Linux and Windows. A CLI update can break
real runs until fixtures are refreshed; that risk is accepted for now and
documented in `docs/testing.md` and `docs/compatibility.md`.
