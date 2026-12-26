# ADR 0004: No condition or expression language in v1

- Status: Accepted
- Date: 2026-12-26

## Context

Transition guards and computed inputs could use a general expression language
(CEL, Rhai), a fixed predicate enum, or nothing at all.

## Decision

v1 has no conditions on transitions. Workflow control flow is expressed only
by ordered stages and parallel blocks with an all-succeed barrier. The only
dynamic syntax is the strict placeholder template grammar:

- `${{ inputs.<path> }}`
- `${{ steps.<id>.output.<path> }}`
- typed values when a whole string is one placeholder, scalar-only when
  embedded in text;
- `$${{` for a literal `${{`.

There are no operators, functions or conditionals.

## Consequences

The engine's transition semantics stay small and provable. Conditional
branching, loops and computed conditions are later features that require an
ADR and engine tests.
