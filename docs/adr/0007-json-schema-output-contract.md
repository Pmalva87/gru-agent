# ADR 0007: JSON Schema output contract only in v1

- Status: Accepted
- Date: 2026-12-26

## Context

Task results could be accepted on the model's word, validated only by JSON
Schema, or additionally gated by arbitrary validator commands declared in the
task spec.

## Decision

Every task declares `inputSchema` and `outputSchema` (both root `type: object`)
and returns a JSON object validated by `jsonschema` in the engine. Claude may
enforce the schema natively with `--json-schema`, but the engine always
re-validates. Task-declared validator commands (fmt, clippy, tests, proofs)
are **not** part of v1, following the scope decision to keep validation to
structured output.

## Consequences

Output shape is reliably enforced across both backends. Semantic correctness of
code written by agents is not automatically gated in v1. Validators as task
gates can be added later as an optional field without weakening the schema
contract; they must be argv-only and will require sandboxing considerations.
