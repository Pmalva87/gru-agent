# ADR 0009: Worktree plus policy isolation by default; container tier deferred

- Status: Accepted
- Date: 2026-12-26

## Context

Headless agents need non-interactive permissions to avoid hanging on prompts.
Running them with blanket bypass on the host lets them execute arbitrary
commands as the user. The project must run on Windows as well as Linux and
macOS. OS sandbox primitives differ per platform.

## Decision

Keep an `Isolation` trait with tiers. v1 (M3) implements the default **policy
tier**:

- one git worktree and branch per task from a pinned base commit;
- permission brokerage through CLI allow/deny rules and callbacks instead of
  blanket bypass on the host;
- strict per-run CLI configuration (scratch home, cleared environment with
  allowlist, `--bare`/`--strict-mcp-config`, explicit settings);
- path containment checks, secret redaction and stream caps;
- cross-platform process-tree termination (process group / Job Object).

A **container tier** (Linux OCI container via Docker/Podman, WSL2 on Windows)
is deferred to M6 behind the same trait for untrusted repositories and real
filesystem/network isolation. A VM tier is out of scope for v1.

## Consequences

The default tier works on Linux, macOS and Windows without a container runtime,
but is defense in depth for trusted repositories, not a hostile-code boundary.
Agent-written code executed by validators/build tools still runs with host
privileges in the policy tier. This limitation is documented in
`docs/security.md`.
