# ADR 0002: The deterministic Rust engine owns control flow

- Status: Accepted
- Date: 2026-12-26

## Context

Agentic workflows can be driven by a model that decides what to do next, or by
orchestration code. Model-driven control flow gives up determinism, typed
handoffs, budget ceilings and clean auditing.

## Decision

A pure Rust state machine decides ordering, parallelism, retry, cancellation
and termination. Agents only execute one task, receive rendered inputs and
return output validated against the task's `outputSchema`. The engine never
asks a model which step to run next.

`gru-core` contains only this decision logic and has no I/O, process spawning,
clock or randomness dependencies. The runtime records facts in the journal and
feeds them to the engine; effects are derived from engine decisions.

## Consequences

Workflow behaviour is testable with property tests and replay. New workflow
shape features require engine changes and tests, not prompt engineering.
Model planners are out of scope for v1.
