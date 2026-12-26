# ADR 0012: Separate task files, referenced by name

- Status: Accepted
- Date: 2026-12-26

## Context

Task definitions (prompt, agent/tools, schemas, limits, retry) could live inline
inside workflows or in separate reusable files.

## Decision

Tasks are separate JSON documents under a tasks directory, referenced by name
from workflow steps. Validation of a directory checks that every workflow task
reference resolves to exactly one task and that task/workflow names are unique
within the validated set. Prompts and system prompts are separate Markdown
files referenced relative to the task file.

## Consequences

Tasks are reviewed and versioned independently, reusable across workflows and
easy to lint. Renaming a task requires updating workflows; `gru validate`
catches dangling references when validating the containing tree.
