# Backend compatibility

Both agent CLIs change quickly. This document records the versions and flags
observed during design and the contract the adapters expect. No live CLI is
invoked by the test suite, so fixture drift is possible; see
[testing.md](testing.md).

## Versions observed on 2026-12-26

| Backend | Version observed | Location |
| --- | --- | --- |
| Claude Code | `2.1.358` | `/home/pcorreia/.local/bin/claude` |
| OpenCode | `v2.6.7` | `/home/pcorreia/.opencode/bin/opencode` |

Minimum supported versions are not finalised. For Claude, the runtime probes
`<cli> --version` once per backend factory (bounded process wrapper, sanitized
and capped output), includes the version in the attempt cache key, and records
it in the normalized `SessionStarted` metadata/flags digest. The probe fails
the attempt if the CLI is missing, exits non-zero or prints no version. Version
range assertions and flag-availability probing are deferred until the adapter
matrix is finalized; OpenCode probing/launching lands in M4.

## Claude Code adapter (implemented in M3)

Flags observed via `claude --help`:

| Need | Flag used | Notes |
| --- | --- | --- |
| Headless run | `--print` | Required with structured output formats |
| Streaming events | `--output-format stream-json` with `--verbose` | Used by the M3 adapter; parser tolerates unknown event types |
| Single JSON result | `--output-format json` | Not used by the M3 adapter |
| Structured output | `--json-schema <schema>` | Task `outputSchema`; always re-validated by gru |
| Budget cap | `--max-budget-usd <amount>` | Task per-attempt budget |
| Model | `--model <model>` | Optional task `model` |
| Resume session | `--resume <session-id>` | Used on schema-failure retry; stdin carries validation feedback only |
| Fixed session id | `--session-id <uuid>` | Not used in M3 |
| Session fork | `--fork-session` | Not used in v1 (retries resume the same session) |
| Tool permissions | `--permission-mode manual`, `--permission-prompts none`, `--settings <json>`, `--allowedTools`, `--disallowedTools` | Deny-by-default; allow/deny lists come from `ToolPolicy`; anything that would prompt is auto-denied |
| Permission callback | `--permission-prompt-tool` | Not used in M3 (no runtime approval callback) |
| Isolated config | `--bare`, `--strict-mcp-config`, `--settings <json>` | Avoids repo hooks/plugins/MCP and user settings |
| Sub-agents | `--agents <json-or-file>` | Not used; workflow-level sub-agents are separate CLI sessions |
| System prompt | `--append-system-prompt <prompt>` | Task `systemPrompt`, rendered before launch and sent in argv |
| Extra directories | `--add-dir <directories...>` | Set to the approved task worktree only |
| No persistence | `--no-session-persistence` | Not used in M3; retries need the session |

Not used: `--dangerously-skip-permissions`, `--allow-dangerously-skip-permissions`
(only acceptable inside the M6 container tier); neither string is ever emitted
by the adapter, and tests assert it.

The adapter passes the prompt (or retry feedback) on stdin, never in argv.
`--settings` contains only the effective allow/deny permission lists (no
secrets). The per-run scratch home and cleared environment come from the
runtime. A non-zero exit maps to `NonZeroExit`; a missing session id or session
id mismatch on resume maps to protocol/session errors and fails the attempt.

## OpenCode adapter (planned, M4)

The M3 runtime rejects tasks with `"backend": "opencode"` with an
unsupported-backend error; the host configuration probing below is the M4
target.

Flags observed via `opencode run --help` and `opencode --help`:

| Need | Flag/mechanism | Notes |
| --- | --- | --- |
| Headless run | `opencode run --format json` | Emits JSON events; capture exact event schema in fixtures |
| Session id | `--session <id>` | Creates the session if it does not exist; used for retry resume |
| Agent/persona | `--agent <name>` | Per-run config defines agents and prompts |
| Model | `--model provider/model[#variant]`, `-m` | Task `model` is passed through |
| Auto-approval | `--auto` | Only inside a sandbox or with policy broker approval; not on host by default |
| Worktree | `--worktree [=name]` | Not used: gru owns worktrees itself (per task) |
| Archived sessions | `--archived` | Useful for scripted runs so they do not clutter session lists |
| Config isolation | `--standalone` / per-run config dir | Exact config path mechanism verified in M4 |
| Permissions | per-run config allow/deny, plugin or server permission API | Mechanism must be verified against v2.6.7 in M4 |
| Server/API | `opencode serve`, `opencode api`, `opencode acp` | Alternative structured integration path if `run --format json` is insufficient |

OpenCode session storage lives under the user's state/config directories; the
per-run scratch home must redirect those paths so sessions are isolated.

## Normalized event contract

Adapters must map raw streams into the common event model documented in
[architecture.md](architecture.md). Requirements:

- Every raw line is journaled before normalization; lines longer than the
  configured cap are truncated with a marker.
- Unknown event types are kept as `Unknown` and do not fail the attempt.
- Partial trailing lines at EOF are treated as an incomplete attempt, not a
  successful completion.
- Usage/cost fields are recorded when present; missing cost falls back to a
  conservative estimate marked as estimated.
- Session ids are extracted from the earliest event that exposes them.
- All captured child environments exclude inherited secrets except the
  backend's own auth variables.

## Fixture policy

Because live contract tests are deferred (ADR 0011), adapter tests use inline
NDJSON fixtures, shared fixtures under `crates/gru-backend/tests/fixtures/`,
and (on Unix) local fake executable scripts; no test invokes a live model CLI.
Each live adapter must cover at least the following scenarios in fixtures or
equivalent deterministic tests:

1. successful structured completion,
2. tool call and tool result events,
3. usage/cost reporting,
4. schema-invalid completion (for retry tests),
5. malformed JSON line,
6. truncated final line,
7. unknown event type,
8. backend process failure / non-zero exit,
9. timeout / cancellation.

A manual fixture-recording command (`gru smoke`, deferred) will be added later
to refresh fixtures against new CLI versions.
