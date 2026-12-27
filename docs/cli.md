# Command line interface

The binary is `gru` (package `gru-cli`). Run it with
`cargo run -p gru-cli -- <args>` from a checkout.

## Specification commands (M0/M1)

### `gru validate <PATH>...`

Validates workflow and task JSON files or directories.

- Each file is checked against its generated meta-schema, then against
  semantic rules and prompt template files.
- Directories are walked recursively for `*.json`; directories named `target`,
  `.git`, `.gru`, `schemas` and `node_modules` are skipped.
- When multiple files are validated together, duplicate workflow/task names and
  workflow references to unknown tasks are reported.
- Diagnostics are printed to stderr as
  `<file>: <jsonpath>: <message>`.

Exit status: `0` when clean, `1` when any diagnostic is found.

Example:

```text
$ cargo run -p gru-cli -- validate examples
ok: validated 5 file(s): 1 workflow(s), 4 task(s)
```

### `gru schema --write` / `gru schema --check`

- `--write` writes `workflow.schema.json` and `task.schema.json` into `--dir`
  (default `schemas`).
- `--check` compares the files on disk with generator output and exits `1` if a
  file is missing or stale. CI runs this to prevent schema drift.
- Exactly one of `--write` or `--check` is required.

Common flags: `--dir <DIR>` (default `schemas`), `-h/--help`, `-V/--version`.

## Runtime commands (M3)

These commands wire `RunEngine` to the journal, isolation layer and backend
adapters. The Claude Code adapter is available in M3; tasks declaring
`"backend": "opencode"` fail with an unsupported-backend error until the M4
adapter lands. In M3 attempts execute sequentially even inside parallel stages;
live parallel execution and cancellation arrive in M5.

### `gru run <workflow.json> --input <file.json>`

Starts a new run pinned to a git base commit and drives it to a terminal state
(or stops on a runtime/setup error that can be resumed).

| Flag | Meaning |
| --- | --- |
| `--input <FILE>` | Inputs JSON document; use `-` to read stdin (required) |
| `--repo <DIR>` | Target git repository (default `.`) |
| `--base <REV>` | Revision pinned for task worktrees (default `HEAD`) |
| `--tasks <PATH>` | Explicit task file or directory, repeatable (default: sibling `tasks/` directory of the workflow, or the workflow directory) |
| `--state-dir <DIR>` | Override the user state directory |
| `--run-id <ID>` | Explicit run identifier (default: workflow name + pid + timestamp) |
| `--allow-dirty` | Allow starting from a dirty main working tree |
| `--dry-run` | Validate specs/inputs, resolve the base commit and render the initial attempts without creating state, worktrees or spawning agents |
| `--claude-bin <PROGRAM>` | Claude Code executable (default `claude`; also read from `GRU_CLAUDE_BIN`) |

Before any agent process starts, the runtime:

1. loads and validates the workflow, task catalog, prompt templates and inputs;
2. refuses to start from a dirty main working tree unless `--allow-dirty` is
   set, and resolves `--base` to a full commit SHA;
3. persists the run manifest (`run.json`) and starts `journal.jsonl` in a
   private run directory under the state root;
4. validates rendered task inputs through the engine, creates (or verifies on
   resume) a per-step git worktree and branch from the pinned base, prepares a
   per-attempt scratch home/environment and tool policy, then checks the attempt
   cache before spawning the Claude CLI.

The Claude adapter is launched with strict per-run flags (`--print --verbose
--output-format stream-json --bare --strict-mcp-config --permission-mode manual
--permission-prompts none --settings <allow/deny JSON> --add-dir <worktree>
--json-schema <output schema> --max-budget-usd <limit>`, plus optional
`--model` and `--append-system-prompt`, and `--allowedTools` /
`--disallowedTools` derived from the task policy and default network denies).
It never passes `--dangerously-skip-permissions` or
`--allow-dangerously-skip-permissions`. Retries resume the same session with
schema-feedback text on stdin only.

Exit status: `0` when the run reached `succeeded` (or dry-run succeeded), `1`
when a run finished unsuccessfully (`failed` or `cancelled`) or a runtime error
occurred.

### `gru resume <run-id>`

Reopens a run directory, replays the journal through a fresh pure engine to
verify recorded decisions, commits any pending crash-prefix decision, and
continues unfinished work. Completed steps are not re-run; an interrupted
in-flight attempt is restarted with the same attempt number (reusing its
worktree/branch and preserved uncommitted edits) and, where applicable, resumed
session id. A finished run reports its existing terminal snapshot without
preparing a backend.

Flags: `--state-dir <DIR>`, `--claude-bin <PROGRAM>` /
`GRU_CLAUDE_BIN`. Exit status follows `gru run`.

### `gru inspect <run-id>`

Replays the journal and prints the current/terminal state, spend, journal record
counts (decisions checked, engine events, raw backend events, cache hits),
outputs when present, pending commands for an unfinished crash prefix, and an
attempt table reconstructed from decisions and engine events. `--json` emits the
same information as machine-readable JSON. Flags: `--state-dir <DIR>`,
`--json`.

### `gru replay <run-id>`

Re-drives the pure engine from the journal and verifies that every recorded
decision and any `RunFinished` snapshot matches deterministic engine output.
The report format and flags match `gru inspect`. A mismatch or corrupt journal
exits `1`.

## Planned commands

| Command | Purpose |
| --- | --- |
| `gru tui [<run-id>]` | Open the terminal dashboard (see `docs/tui.md`, M5) |
| `gru smoke` | Manually record live backend fixtures (M6, never in CI) |

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success |
| `1` | Validation failed, a run finished unsuccessfully, or a runtime error occurred |
| `2` | Command-line usage error (produced by clap) |

## State locations

Run state lives outside the target repository, under the user state directory:

- Linux: `$XDG_STATE_HOME/gru` or `~/.local/state/gru`
- macOS: `~/Library/Application Support/gru`
- Windows: `%LOCALAPPDATA%\gru`

Override with `--state-dir`. Layout:

```text
<state-root>/
  cache/<sha256>.json             # immutable content-addressed attempt cache
  runs/<run-id>/
    run.json                      # versioned manifest: specs, prompts, inputs, base
    journal.jsonl                 # append-only checksummed journal
    hooks/                        # private empty git hooks dir used by engine git
    worktrees/<step-id>/          # git worktree on branch gru/<run-id>/<step-id>
    scratch/<step-id>/attempt-<n>/
      home/ .claude/ .config/ .cache/ .local/ AppData/ settings/
      tmp/
```

Nothing is written to the target repository itself except the engine-created
worktree branches and git worktree administrative metadata; the main working
checkout is never modified by an agent. On Unix, state/cache/run directories
are created `0700` and manifest/journal/cache files `0600`.

Each step worktree branches from the pinned base commit. M3 does not merge task
branches automatically into the main checkout or into later steps' worktrees;
branches (`gru/<run-id>/<step-id>`) are retained so an operator or a future
engine-owned merge decision can inspect or cherry-pick task commits. The cache
key includes backend version and flags digest, so cache lookup happens after
per-attempt isolation preparation and the backend `--version` probe; a cache
hit never spawns a model session.
