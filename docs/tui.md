# Terminal UI (planned, M5)

`gru-tui` will provide a read-only terminal dashboard over the journal and live
run events using `ratatui`. It is specified now so the journal event model
contains everything the UI needs. It is **not implemented yet**.

## Views

1. **Run list** — recent runs with workflow name, status, started time, spend
   against budget and base commit.
2. **Run overview** — ordered stage tree, including parallel branches, with
   status per step (`pending`, `running`, `retrying`, `succeeded`, `failed`,
   `cancelled`) and attempt counts.
3. **Attempt detail** — live normalized events for the selected attempt: text,
   tool calls (with input digests, not raw secrets), usage, validation errors
   and retry feedback. Raw NDJSON is available via a separate pane.
4. **Budget panel** — run spend, per-attempt spend, remaining run budget and
   concurrency usage.
5. **Artifacts** — validated output JSON per step and the final workflow
   outputs.

## Keys (proposed)

| Key | Action |
| --- | --- |
| `q` / `Ctrl-C` | Quit the UI (does not cancel the run) |
| `↑` / `↓` or `j` / `k` | Move selection |
| `Enter` | Open selected step/attempt details |
| `Esc` | Go back |
| `Tab` | Switch panes |
| `r` | Force refresh from journal |
| `x` | Request cancellation of the selected branch (with confirmation) |

Attaching the TUI never changes run semantics. Cancellation prompts before
sending a cancel request to the runtime. If stdout is not a TTY, `gru` falls
back to plain line-oriented output so CI and scripts work unchanged.
