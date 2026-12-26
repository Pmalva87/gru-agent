# ADR 0003: Workflow tasks are the only sub-agents in v1

- Status: Accepted
- Date: 2026-12-26

## Context

Both Claude Code and OpenCode can spawn native sub-agents within a session.
Alternatively each agent can be a separate workflow step with its own CLI
session.

## Decision

Every agent in v1 is a workflow task executed in its own CLI session. Workflow
task specs are the only place sub-agents are modelled. Backend-native
sub-agents are not used as an orchestration mechanism.

## Consequences

Every agent invocation is isolated, observable, independently retryable and
audited. Parallelism is explicit in the workflow. Using a backend's native
sub-agents for exploration inside one task remains an internal implementation
detail of that backend and its output is only trusted through the task's
validated structured output.
