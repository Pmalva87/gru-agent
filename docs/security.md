# Security model

gru-agent orchestrates agent CLIs that can edit files and, when permitted,
execute commands. This document states the threats considered, the controls
implemented for the v1 policy tier and their limits. The M3 policy tier is
implemented in `crates/gru-isolation`, `crates/gru-backend` and the runtime in
`crates/gru-cli`; the optional container tier lands in M6.

## Assets

- The user's main working tree and other local files.
- Credentials available in the environment or on disk (API keys, SSH keys, cloud
  tokens, browser sessions).
- Integrity of commits, branches and the run journal.
- Integrity of the machine's other processes and data.

## Trust levels

- **Trusted repository (default v1 assumption).** Your own codebase on your
  machine. Agents may run commands only through the policy layer, but you
  accept that code they write may later be built or tested on the host.
- **Untrusted repository.** Code, prompts, build scripts or instructions you
  did not write. The v1 policy tier is **not** sufficient here. Use the
  container tier (deferred to M6) or a disposable VM.

Prompt injection from repository files, issues or tool output is assumed to be
possible. Isolation and validation — not prompt instructions — are the defense.

## v1 policy isolation (implemented in M3)

Every task attempt runs with all of the following:

### Workspace

- One git worktree on a fresh branch (`gru/<run-id>/<step-id>`) created from a
  pinned base commit. Engine-created worktrees use `core.autocrlf=false`, an
  empty private `core.hooksPath` and explicit argv git commands.
- The user's main checkout is never the agent's working directory; agents
  cannot merge, push or delete branches. Branches are retained for future
  engine-owned merge/cherry-pick decisions; M3 performs no automatic merge into
  the main checkout or between step worktrees.
- Refuse to start from a dirty working tree unless `--allow-dirty` is passed.
- Run artifacts, journals, worktrees, scratch homes and the cache live under the
  private state directory, not in the repository.
- One worktree per step means parallel branches cannot corrupt each other's
  files. Reusing a worktree on resume deliberately preserves uncommitted edits
  from the interrupted attempt only after verifying the checkout is a git
  worktree root on the expected branch containing the pinned base commit.

### Permission brokerage instead of blanket bypass

- Agents are **not** launched with `--dangerously-skip-permissions` or blanket
  `--auto` on the host.
- Claude (M3): `--permission-mode manual --permission-prompts none` so anything
  that would prompt is denied automatically, combined with per-run
  `--allowedTools` / `--disallowedTools` and `--settings` JSON carrying the
  effective allow/deny lists. There is no runtime approval callback in M3; a
  tool not permitted by the task policy fails instead of prompting.
- OpenCode (M4): per-run configuration with per-tool allow/deny rules and
  explicit permission enforcement verified against the installed version.
- Policy rules enforced by the engine, not by prompt text:
  - canonical path containment for worktree/scratch paths (resolving existing
    symlinks/junctions, rejecting `..` tails and Windows verbatim/UNC
    prefixes, case-insensitive comparison on Windows);
  - shell commands only when matched by the task's `tools.allow` patterns and
    outside a deny list; denied tools always win;
  - network tools (`WebFetch`, `WebSearch`) denied by default;
  - `allowedTools` patterns are passed to the CLI, while `ToolPolicy` also
    provides deterministic matching used by tests and future runtime
    interception.
- The task's `tools` arrays are inputs to this policy. An empty `allow` list
  means deny-by-default, never "allow everything".

### Strict per-run CLI configuration

Repository-controlled configuration can execute code (git hooks, Claude hooks
and plugins, MCP servers). Each run therefore gets:

- a fresh per-attempt scratch home directory (`HOME`, `USERPROFILE`,
  `XDG_CONFIG_HOME`/`XDG_CACHE_HOME`/`XDG_DATA_HOME`/`XDG_STATE_HOME`,
  `APPDATA`, `LOCALAPPDATA`, `TEMP`/`TMP`/`TMPDIR`, `CLAUDE_CONFIG_DIR`,
  `OPENCODE_CONFIG_DIR`) so user/repo plugins, history and credentials on disk
  do not leak in or out;
- a cleared environment (`env_clear`) with an allowlist: backend auth
  variables (`ANTHROPIC_*`, `CLAUDE_CODE_OAUTH_TOKEN`, `OPENAI_API_KEY`,
  `OPENCODE_API_KEY`), `PATH`/`PATHEXT`, platform basics, locale, scratch temp
  variables and `GIT_CONFIG_NOSYSTEM=1` / `GIT_TERMINAL_PROMPT=0`;
- Claude `--bare`, `--strict-mcp-config`, explicit `--settings` JSON,
  `--add-dir` limited to the worktree and `--append-system-prompt` for task
  system prompts;
- OpenCode environment overrides (`OPENCODE_CONFIG_DIR`) pointing at the
  scratch config dir (adapter lands in M4);
- git hooks disabled for engine-driven git operations via a private empty
  `core.hooksPath`; engine git commands use explicit argv, never a shell.

### Secret hygiene and output handling

- Never pass model output, file content or tool arguments to a shell; always
  spawn with explicit argv arrays (the shared process wrapper uses
  `std::process::Command` with `env_clear`).
- Treat prompts, env values and backend stderr as potentially sensitive:
  known secret env values and token-like patterns (including bearer tokens and
  secret-key assignments) are redacted from text, unknown events, failure
  messages and diagnostic previews; tool inputs are stored only as SHA-256
  digests; credential variables are never logged. The journal stores normalized
  events and validated attempt outputs (not raw CLI stdout lines), and the run
  manifest stores specs/prompts/inputs; both live under private `0600`/`0700`
  state-directory permissions on Unix.
- Cap captured stdout/stderr/stream line sizes and truncate oversized events
  with markers (`[truncated]`, `[stderr truncated]`); oversized lines/streams
  and outputs are typed errors or capped stderr.
- Strip ANSI/control characters before terminal display; diagnostics use
  sanitized previews.
- Do not include real secrets in fixtures, examples or tests.

### Process control

- Enforce per-attempt timeout and budget ceilings from the engine and the
  bounded process wrapper; streaming usage reports can cancel a live process as
  soon as a budget ceiling is exceeded.
- Terminate the entire process tree on timeout, budget overrun or cancellation:
  Unix uses a dedicated process group (`setsid`-equivalent via
  `process_group(0)`) with SIGTERM then SIGKILL, verified with a grandchild
  test; Windows uses `taskkill /PID <pid> /T /F` with a direct-kill fallback.
  Windows Job Objects are a planned M5 hardening improvement.
- Cancel sibling branches when a parallel branch fails (engine semantics; the
  M3 runtime executes attempts sequentially so live sibling cancellation is M5).

## What the policy tier does not protect against

- A bug in a backend CLI's permission enforcement, or a tool the policy cannot
  intercept.
- Agent-written code executed by a validator, test runner or build script on
  the host. That code runs with your privileges. This is the main reason to use
  the container tier for untrusted work.
- Malicious local processes or a compromised account.
- Kernel or container-runtime escapes (the container tier reduces, not
  eliminates, these risks).

## Container tier (deferred, M6)

Behind the same `Isolation` trait, a Linux OCI container via Docker or Podman
(Docker Desktop / WSL2 on Windows) will provide:

- the worktree bind-mounted read-write and nothing else from the host;
- toolchain and package caches mounted read-only;
- `--network none`, non-root user, dropped capabilities, resource limits;
- the agent CLI and validators both executed inside the container.

This gives identical filesystem/network isolation on Linux and Windows for
Linux-targeted workloads. Windows-native MSVC builds are not supported inside
Linux containers; use a Windows VM or accept the policy tier for trusted code.
A future VM tier (for example Windows Sandbox on Pro/Enterprise/Education, or a
disposable cloud VM) is out of scope for v1.

## Windows notes

- M3 terminates process trees with `taskkill /PID <pid> /T /F` plus a direct
  kill fallback; move to Job Objects in M5 so termination is race-free without
  relying on an external command.
- Canonicalize before containment checks: handle verbatim (`\\?\`) paths,
  junctions, symlinks, drive-letter case and UNC paths. Compare normalized,
  case-folded paths.
- Per-run isolation must override `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`,
  `TEMP`/`TMP` and `HOME`; config discovery differs per CLI.
- Run validators with argv, not through `cmd.exe`; handle `.exe` versus
  `.cmd`/`.bat` explicitly and never invoke a shell implicitly.
- Force UTF-8 output for child processes and parse non-UTF-8 defensively.
- Journal reliability: flush and atomic-rename files rather than relying on
  directory fsync, which is not available on Windows.
- Git worktrees created by the engine set `core.autocrlf=false` and long paths
  are handled explicitly.

## Reporting

See [SECURITY.md](../SECURITY.md) for private reporting instructions. Never open
a public issue for a vulnerability.
