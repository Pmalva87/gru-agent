# ADR 0013: Limits are timeouts, budgets and concurrency — no max-turns in v1

- Status: Accepted
- Date: 2026-12-26

## Context

Runs need hard ceilings on cost and execution. Agent CLIs expose different
turn-limit flags, and turn counts are a poor proxy for spend.

## Decision

Enforce:

- per-attempt wall-clock timeout (`limits.timeoutSeconds`, 1–86400);
- per-attempt spend budget (`limits.maxBudgetUsd`, finite and > 0);
- run-wide spend budget (`limits.maxRunBudgetUsd`, finite and > 0);
- concurrency cap (`limits.maxConcurrency`, at least 1).

Token/cost usage is read from backend events; overruns terminate the process
tree. A maximum number of agent turns is not modelled in v1 because it is
backend-specific and total spend is the property that matters.

## Consequences

Budgets are portable across backends. Cost accounting depends on adapters
reporting usage; missing costs trigger conservative estimates marked as such in
the journal. A turn cap can be added later as an optional backend-specific
limit if needed.
