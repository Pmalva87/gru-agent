# ADR 0006: Fresh session per attempt, resume with schema feedback on retry

- Status: Accepted
- Date: 2026-12-26

## Context

Agent sessions can be kept alive across steps or attempts. Persistent sessions
save tokens but leak context, complicate isolation and make retries harder to
audit. A retry without feedback is an identical coin flip.

## Decision

Each task attempt starts a fresh backend session. A task may retry only when
its structured output fails JSON Schema validation (`schema_invalid`, bounded
by `retry.max` up to 10). A retry resumes the **same** session and sends only
the schema validation error messages plus a minimal request to return a
corrected object. Other failures are terminal for the attempt in v1.

## Consequences

Sessions are isolated per attempt and correlated with run/step/attempt in the
journal. Retry prompts contain no extra conversation history. Adapters use
Claude `--resume` and OpenCode `--session` for the resume path.
