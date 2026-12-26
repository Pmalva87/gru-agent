# Security Policy

## Supported versions

This project is pre-alpha. There are no supported stable releases; security
fixes target the `main` branch. Pin a commit if you build from source.

## Reporting a vulnerability

**Do not open a public issue or pull request for a security problem.**

Report it privately through GitHub's private vulnerability reporting:

<https://github.com/Pmalva87/gru-agent/security/advisories/new>

Please include:

- a description of the issue and its impact,
- the affected commit or version and operating system,
- reproduction steps or a proof of concept,
- any suggested mitigation.

This is a volunteer project with no response SLA. Reports will be acknowledged
and investigated on a best-effort basis, and coordinated disclosure is
appreciated.

## Scope and threat model

Read [docs/security.md](docs/security.md) before relying on gru-agent with
untrusted code or repositories.

Key points:

- gru-agent runs headless agent CLIs that can edit files and, where allowed,
  execute commands. You are responsible for the credentials, repositories and
  machine you point it at.
- The planned v1 isolation tier is **policy isolation**: a per-task git worktree,
  permission brokerage instead of blanket bypass, strict per-run CLI
  configuration, an allowlisted environment, write-path restrictions and log
  redaction. This is defense in depth for repositories you trust, **not** a
  hostile-code security boundary.
- Code written by an agent and then executed by a validator or build tool runs
  with your privileges unless you use the optional container tier (deferred to
  milestone M6). Use a container or disposable VM for untrusted repositories.
- Examples and documentation must never contain real credentials. The
  repository's CI never invokes live model CLIs.
