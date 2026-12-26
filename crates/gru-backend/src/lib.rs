//! Agent backend abstraction for `gru-agent`.
//!
//! Defines the normalized event model and adapters for headless Claude Code
//! (`claude -p`) and OpenCode (`opencode run`) sessions. Adapters are driven by
//! recorded NDJSON fixtures in tests; live CLI invocation is never required for
//! the test suite.
//!
//! Implementation lands in milestones M3 (Claude) and M4 (OpenCode); see
//! `docs/compatibility.md` and `docs/architecture.md`.
