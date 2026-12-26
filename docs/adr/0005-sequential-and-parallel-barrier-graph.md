# ADR 0005: Sequential stages and parallel all-succeed barriers only

- Status: Accepted
- Date: 2026-12-26

## Context

Workflow graphs can range from a linear chain to arbitrary DAGs with fan-out,
joins, loops and conditionals. The selected v1 needs only sequential steps and
parallel branches.

## Decision

A workflow is an ordered list of stages. A stage is either one task step or a
parallel block of at least two branches, each a non-empty sequence of task
steps. A parallel block joins only when every branch succeeds; on branch
failure the engine cancels siblings and fails the run. Branch steps may only
reference steps from earlier stages or earlier in their own branch.

No nested parallel blocks, fan-out over arrays, loops, joins with custom
policies, or `needs` DAG declarations exist in v1.

## Consequences

Visibility and completion rules are simple to validate statically and easy to
reason about. More expressive graph shapes remain future work behind new ADRs.
