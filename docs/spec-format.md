# Specification format (`gru/v1`)

Everything in `gru/v1` is JSON. Workflow and task files are plain JSON
documents, validated against JSON Schema draft 2020-12 meta-schemas in
[`schemas/`](../schemas):

- `schemas/workflow.schema.json`
- `schemas/task.schema.json`

The meta-schemas are generated from the Rust types in
`crates/gru-spec/src/model.rs`. Do not edit them by hand; run
`cargo run -p gru-cli -- schema --write` after changing the model.

## Common conventions

- **Strict objects.** Every object rejects unknown fields
  (`additionalProperties: false`). Typos and future fields fail validation.
- **No comments or trailing commas.** Files must be valid JSON.
- **`$schema`** is an optional string on workflow and task documents. It is an
  editor hint only and is not dereferenced by the validator.
- **Versions.** `apiVersion` must be `gru/v1`; `kind` must be `Workflow` or
  `Task`. Breaking changes require a new API version.
- **Identifiers.** `name`, step `id`, branch `id` and stage `id` must match
  `^[a-z][a-z0-9-]*$` and be at most 64 characters. All ids within a workflow
  (stage ids, branch ids and step ids) share one namespace and must be unique.
- **JSON Schemas in fields.** `inputs`, `inputSchema` and `outputSchema` must
  be valid JSON Schema documents whose root declares `"type": "object"`.
  `gru/v1` supports local `$ref`/`$defs` only; external references are not
  fetched and fail schema compilation.
- **Paths.** `prompt` and `systemPrompt` are relative to the task file's
  directory, must not be absolute, and must point to a non-empty file.

## Workflow document

| Field | Required | Type | Rules |
| --- | --- | --- | --- |
| `$schema` | no | string | Editor hint |
| `apiVersion` | yes | string | `gru/v1` |
| `kind` | yes | string | `Workflow` |
| `name` | yes | string | Identifier |
| `description` | no | string | Human-readable summary |
| `inputs` | yes | JSON Schema | Root `type: object`; describes run inputs |
| `steps` | yes | array of stages | At least one stage |
| `outputs` | no | object | Map of name to template value; default `{}` |
| `limits` | yes | object | `maxRunBudgetUsd`, `maxConcurrency` |

### Limits

- `maxRunBudgetUsd`: finite number greater than 0 — total model spend ceiling for
  the run in US dollars.
- `maxConcurrency`: integer at least 1 — maximum number of concurrent attempts.

### Stages

`steps` is an ordered list. Each element is exactly one of:

**Task stage** — runs one task:

```json
{ "id": "plan", "task": "plan-task", "inputs": { "ticket": "${{ inputs.ticket }}" } }
```

| Field | Required | Rules |
| --- | --- | --- |
| `id` | yes | Unique identifier for this step |
| `task` | yes | Identifier of a task document in the validated catalog |
| `inputs` | no | Object of task input values, default `{}`; values may be templates |

**Parallel stage** — runs branches concurrently and joins on an all-succeed
barrier:

```json
{
  "id": "checks",
  "parallel": [
    { "id": "review-branch", "steps": [ { "id": "review", "task": "review-task", "inputs": {} } ] },
    { "id": "summary-branch", "steps": [ { "id": "summary", "task": "summarize-task", "inputs": {} } ] }
  ]
}
```

| Field | Required | Rules |
| --- | --- | --- |
| `id` | yes | Unique identifier for this stage |
| `parallel` | yes | At least two branches |
| `parallel[].id` | yes | Unique branch identifier |
| `parallel[].steps` | yes | Non-empty sequence of task stages (no nested parallel stages) |

Execution semantics:

1. Task stages in a parallel branch run sequentially.
2. A branch may reference steps from stages before the parallel block and
   earlier steps in the **same** branch. It may not reference steps in sibling
   branches, later stages, or itself.
3. The stage completes only when every branch succeeds. If a branch fails after
   its retries are exhausted, the engine cancels sibling branches and fails the
   workflow; later stages do not start.
4. There are no conditions, loops, fan-out over arrays, or cross-branch joins
   in v1 (see ADR 0004 and ADR 0005).

### Outputs

`outputs` maps an output name to any JSON value, recursively rendered as a
template after the last stage completes. Outputs may reference any step declared
in the workflow. The rendered document is stored as the run result.

## Task document

| Field | Required | Type | Rules |
| --- | --- | --- | --- |
| `$schema` | no | string | Editor hint |
| `apiVersion` | yes | string | `gru/v1` |
| `kind` | yes | string | `Task` |
| `name` | yes | string | Identifier; unique across the validated catalog |
| `description` | no | string | Human-readable summary |
| `backend` | yes | string | `claude` or `opencode` |
| `model` | no | string | Non-empty if present; omit for backend default |
| `prompt` | yes | string | Path to prompt template relative to the task file |
| `systemPrompt` | no | string | Path to system prompt template relative to the task file |
| `tools` | no | object | `allow` and `deny` arrays of non-empty patterns; default empty |
| `inputSchema` | yes | JSON Schema | Root `type: object`; validates resolved inputs |
| `outputSchema` | yes | JSON Schema | Root `type: object`; required structured output |
| `limits` | yes | object | `timeoutSeconds`, `maxBudgetUsd` |
| `retry` | no | object | `max` (0–10, default 0), `on` (default `["schema_invalid"]`) |

### Limits

- `timeoutSeconds`: integer from 1 to 86400 — wall-clock limit per attempt.
- `maxBudgetUsd`: finite number greater than 0 — spend limit per attempt.

### Tools

- `allow` and `deny` contain backend-specific tool names or patterns. Entries
  must be non-empty, unique within their array, and must not appear in both
  arrays.
- `deny` takes precedence over `allow`.
- Empty `allow` does **not** mean blanket approval; it means the policy layer's
  default (no approval outside the declared policy). See `docs/security.md`.
- The tasks' patterns are policy inputs, not a substitute for OS isolation.

### Retry

- `max` is the number of retries after the first attempt (0 to 10).
- `on` may only contain `"schema_invalid"` in v1 and must be non-empty when
  `max > 0`.
- A retry resumes the same CLI session and sends back **only** the schema
  validation errors (ADR 0006).

### Prompt templates

Prompt and system prompt files are Markdown and may use placeholders, but may
only reference `inputs.*`:

```md
Ticket: ${{ inputs.ticket }}
```

Referencing `steps.*`, unknown roots, or malformed placeholders is a validation
error. A task's rendered prompt is not logged verbatim in the journal when it
could contain sensitive inputs; hashes and redacted previews are stored instead.

## Template grammar

Placeholders are `${{ path }}` with optional surrounding whitespace.

Valid paths:

- `inputs` or `inputs.<field>` or `inputs.<field>.<field>` — field segments are
  ASCII letters, digits, `_` or `-`; numeric segments index arrays during
  rendering.
- `steps.<id>.output` or `steps.<id>.output.<field>...` — output of an earlier
  visible step (`<id>` matches the identifier grammar).

Rendering rules:

- If a **whole string** is exactly one placeholder, the referenced JSON value is
  inserted with its type preserved (object, array, number, boolean, null,
  string).
- If a placeholder is embedded in text with other literal characters, the
  referenced value must be a scalar (string, number, boolean or null); arrays
  and objects are errors. Numbers use JSON formatting; booleans render
  `true`/`false`; null renders `null`.
- `$${{` produces a literal `${{` and does not start a placeholder.
- There is no expression evaluation: no arithmetic, function calls, conditionals
  or fallbacks. Missing paths, unclosed `${{`, empty expressions, unknown roots
  and invalid paths are errors.
- Template syntax is validated for step inputs, workflow outputs and task
  prompt files during `gru validate`.

## What `gru validate` checks

For each JSON file (or each `*.json` under a directory, skipping `target`,
`.git`, `.gru`, `schemas` and `node_modules`):

1. valid JSON and a recognised `kind`;
2. generated meta-schema validation (including unknown-field rejection);
3. semantic rules listed above (identifiers, schemas, limits, tools, retry,
   templates and visibility);
4. prompt file existence, non-emptiness and placeholder linting;
5. across a validation set: duplicate task/workflow names and workflow
   references to unknown tasks.

Explicit file arguments are always validated. Directory validation performs
cross-reference checks against all task files found in the same invocation, so
pass the directory containing both `workflows/` and `tasks/` (for example
`gru validate examples`).
