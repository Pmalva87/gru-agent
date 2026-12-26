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

Minimum supported versions are not finalised. At adapter startup (M3/M4) gru
will run `<cli> --version`, compare against tested ranges, record the version
in the journal and fail fast if a required flag is unavailable.

## Claude Code adapter (planned, M3)

Flags observed via `claude --help`:

| Need | Flag used | Notes |
| --- | --- | --- |
| Headless run | `-p`, `--print` | Required with structured output formats |
| Streaming events | `--output-format stream-json` | With `--print`; parser must tolerate unknown event types |
| Single JSON result | `--output-format json` | Fallback / non-streaming |
| Structured output | `--json-schema <schema>` | Task `outputSchema`; always re-validated by gru |
| Resume session | `--resume <session-id>` | Used on schema-failure retry with feedback |
| Fixed session id | `--session-id <uuid>` | Optional deterministic correlation |
| Session fork | `--fork-session` | Not used in v1 (retries resume the same session) |
| Tool permissions | `--permission-mode`, `--allowedTools`, `--disallowedTools`, `--tools` | Exact budget mode selection verified in M3 |
| Permission callback | `--permission-prompt-tool` | Referenced in help text; verify headless behaviour in M3 |
| Isolated config | `--bare`, `--strict-mcp-config`, `--settings <file-or-json>` | Avoid repo hooks/plugins/MCP and user settings |
| Sub-agents | `--agents <json-or-file>` | Only if needed for persona; workflow-level sub-agents are separate CLI sessions |
| System prompt | `--append-system-prompt-file` or `--append-system-prompt` | Task `systemPrompt` |
| Extra directories | `--add-dir <directories...>` | Restricted to approved worktree only |
| No persistence | `--no-session-persistence` | Optional for single-attempt tasks that cannot retry |

Not used: `--dangerously-skip-permissions`, `--allow-dangerously-skip-permissions`
(only acceptable inside the M6 container tier).

## OpenCode adapter (planned, M4)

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

Because live contract tests are deferred (ADR 0011), each adapter must ship
recorded NDJSON fixtures under `tests/fixtures/<backend>/` for at least:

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
