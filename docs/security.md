# Security model

gru-agent orchestrates agent CLIs that can edit files and, when permitted,
execute commands. This document states the threats considered, the controls
planned for v1 and their limits. Only spec validation exists in the current
code; runtime controls below land in milestones M3 and M6.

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

## v1 policy isolation (planned, M3)

Every task attempt runs with all of the following:

### Workspace

- One git worktree on a fresh branch created from a pinned base commit.
- The user's main checkout is never the agent's working directory; agents
  cannot merge, push or delete branches.
- Refuse to start from a dirty working tree unless explicitly allowed.
- Clean untracked/generated junk before running validation; run artifacts and
  journals live in the state directory, not in the repository.
- One worktree per task means parallel branches cannot corrupt each other's
  files. The engine owns any later merge/cherry-pick decision.

### Permission brokerage instead of blanket bypass

- Agents are **not** launched with `--dangerously-skip-permissions` or blanket
  `--auto` on the host.
- Claude: `--permission-mode` without bypass, `--allowedTools` /
  `--disallowedTools` patterns, and a permission callback
  (`--permission-prompt-tool`) that asks the engine for approval (verify exact
  headless behaviour in M3).
- OpenCode: per-run configuration with per-tool allow/deny rules; if the
  installed version requires it, a local permission plugin or server permission
  endpoint (verify in M4).
- Policy rules enforced by the engine, not by prompt text:
  - file writes only inside the canonical worktree path (case-insensitive on
    Windows, resolving symlinks/junctions and `\\?\` prefixes);
  - shell commands only when allowed by the task's `tools.allow` patterns and
    outside a deny list; denied tools always win;
  - network tools (`WebFetch`, `WebSearch`) denied by default.
- The task's `tools` arrays are inputs to this policy. An empty `allow` list
  means the restrictive default, never "allow everything".

### Strict per-run CLI configuration

Repository-controlled configuration can execute code (git hooks, Claude hooks
and plugins, MCP servers). Each run therefore gets:

- a fresh scratch home directory (Linux `HOME`/`XDG_*`; Windows
  `USERPROFILE`/`APPDATA`/`LOCALAPPDATA`; macOS equivalents) so user/repo
  plugins and history do not leak in or out;
- a cleared environment (`env_clear`) with an allowlist: backend auth
  variables, `PATH`, temp directories and platform-required basics;
- Claude `--bare` where appropriate, `--strict-mcp-config`, explicit
  `--settings`, `--add-dir` limited to the worktree and explicit agent config;
- OpenCode `--config`/environment overrides pointing at the per-run config dir;
- git hooks disabled for engine-driven git operations.

### Secret hygiene and output handling

- Never pass model output, file content or tool arguments to a shell; always
  spawn with argv arrays (`std::process::Command` / `tokio::process::Command`).
- Treat prompts, env values and backend stderr as potentially sensitive: store
  hashes/redacted previews in the journal, redact token-like patterns, never
  log credential variables.
- Cap captured stdout/stderr/stream line sizes and truncate oversized events
  with a marker.
- Strip ANSI/control characters before terminal display; keep raw bytes only
  in restricted journal files.
- Do not include real secrets in fixtures, examples or tests.

### Process control

- Enforce per-attempt timeout and budget ceilings.
- Kill the entire process tree on timeout, budget overrun or cancellation
  (Unix process group; Windows Job Object).
- Cancel sibling branches when a parallel branch fails.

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

- Terminate process trees with Job Objects, not `child.kill()`.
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
