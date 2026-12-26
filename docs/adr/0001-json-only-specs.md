# ADR 0001: JSON-only specs with generated JSON Schema meta-schemas

- Status: Accepted
- Date: 2026-12-26

## Context

Workflow and task specifications need a strict, reviewable format and typed
contracts for agent inputs and outputs. An earlier proposal used YAML specs
validated against separate hand-written JSON Schemas, which introduced two
syntaxes and risk of drift.

## Decision

Use JSON for everything:

- workflow and task files are plain JSON with no comments or trailing commas;
- task `inputSchema`/`outputSchema` are inline JSON Schema objects;
- the meta-schemas in `schemas/` are generated from the Rust types with
  `schemars` and committed, checked in CI for drift;
- long-form prompts live in separate Markdown files referenced by relative path,
  so JSON escaping does not hurt prompt readability;
- external `$ref` fetching is disabled; only local `$defs` references work.

## Consequences

One syntax, one schema dialect, one validator. Rust types are the source of
truth and unknown fields are rejected. Spec changes require regenerating schemas
and an ADR for non-trivial semantics. Prompts are not inline in task files.
