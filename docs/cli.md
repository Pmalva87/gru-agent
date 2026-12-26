# Command line interface

The binary is `gru` (package `gru-cli`). Run it with
`cargo run -p gru-cli -- <args>` from a checkout.

## Implemented commands (M0/M1)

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

## Planned commands (M3+)

These commands are specified but not yet implemented. They are listed so the
CLI surface is stable and reviewable.

| Command | Purpose |
| --- | --- |
| `gru run <workflow.json> --input <file.json>` | Start a run from a workflow and inputs |
| `gru resume <run-id>` | Resume an interrupted run from its journal |
| `gru inspect <run-id>` | Print run summary, attempts, budgets and validation errors |
| `gru replay <run-id>` | Re-drive the pure engine from the journal; optionally compare decisions |
| `gru tui [<run-id>]` | Open the terminal dashboard (see `docs/tui.md`) |

Planned `gru run` flags include `--repo <path>` (target repository, default
current directory), `--base <commit>` (pinned base, default `HEAD`), `--tui`
(attach the dashboard), and `--dry-run` (validate and render inputs without
spawning agents). Flags are subject to change before M3.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success |
| `1` | Validation failed or a run finished unsuccessfully |
| `2` | Command-line usage error (produced by clap) |

## State locations (planned)

Run state lives outside the target repository, under the user state directory:

- Linux: `$XDG_STATE_HOME/gru` or `~/.local/state/gru`
- macOS: `~/Library/Application Support/gru`
- Windows: `%LOCALAPPDATA%\gru`

Each run gets its own directory containing `journal.jsonl`, attempt artifacts
and worktrees. Nothing is written to the target repository itself; the working
checkout is never modified by an agent (see `docs/security.md`).
