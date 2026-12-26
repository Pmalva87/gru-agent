use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum size of one NDJSON line, excluding the trailing newline.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;
/// Maximum size of an entire backend stream in bytes.
pub const MAX_STREAM_BYTES: usize = 8 * 1024 * 1024;
/// Maximum serialized size of a completed structured output object.
pub const MAX_OUTPUT_BYTES: usize = 512 * 1024;
/// Conservative input price used only when a backend omits usage.
pub const ESTIMATED_INPUT_USD_PER_MILLION: f64 = 10.0;
/// Conservative output price used only when a backend omits usage.
pub const ESTIMATED_OUTPUT_USD_PER_MILLION: f64 = 50.0;

/// Normalized event emitted by a backend adapter or fixture stream.
///
/// Known events are strict: unknown fields are rejected by the parser.
/// Unrecognized event types are preserved verbatim in [`BackendEvent::Unknown`]
/// so newer backend releases do not break older engines and so the raw event
/// can still be journaled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum BackendEvent {
    /// A backend session was created or resumed.
    SessionStarted {
        /// Backend-assigned session identifier used for retries.
        session_id: String,
        /// Backend name (for example `claude` or `opencode`).
        backend: String,
        /// Model selected by the task or backend default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Digest of the non-secret backend flags/config.
        flags_hash: String,
    },
    /// Incremental human-readable text from the model.
    TextDelta {
        /// Text fragment.
        text: String,
    },
    /// A structured tool invocation; only the input digest is normalized.
    ToolCall {
        /// Tool name.
        name: String,
        /// Digest of the canonical tool input (never the raw input).
        input_digest: String,
    },
    /// Completion of a tool invocation.
    ToolResult {
        /// Identifier correlating the call and result.
        tool_call_id: String,
        /// Whether the tool reported an error.
        is_error: bool,
    },
    /// Latest cumulative usage reported by the backend for this attempt.
    Usage {
        /// Cumulative input tokens so far.
        input_tokens: u64,
        /// Cumulative output tokens so far.
        output_tokens: u64,
        /// Cumulative cost in US dollars so far.
        cost_usd: f64,
        /// True when the adapter had to estimate this usage.
        #[serde(default)]
        estimated: bool,
    },
    /// Successful terminal event carrying the structured output object.
    Completed {
        /// Optional final assistant text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// Structured output candidate; must be a JSON object.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        structured: Option<Value>,
        /// Optional final cost fallback when no usage event was emitted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
    },
    /// Failed terminal event reported by the backend.
    Failed {
        /// Human-readable failure detail.
        message: String,
        /// Process exit code when the adapter observed one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
    },
    /// Unrecognized event type retained verbatim.
    Unknown {
        /// Original JSON payload.
        raw: Value,
    },
}

/// Cumulative usage extracted from a backend attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AttemptUsage {
    /// Cumulative input tokens.
    pub input_tokens: u64,
    /// Cumulative output tokens.
    pub output_tokens: u64,
    /// Cumulative cost in US dollars.
    pub cost_usd: f64,
    /// True when any part of the usage was estimated.
    pub estimated: bool,
}

impl AttemptUsage {
    /// Zero non-estimated usage.
    pub fn zero() -> Self {
        Self {
            input_tokens: 0,
            output_tokens: 0,
            cost_usd: 0.0,
            estimated: false,
        }
    }

    /// Construct non-estimated usage.
    pub fn new(input_tokens: u64, output_tokens: u64, cost_usd: f64) -> Self {
        Self {
            input_tokens,
            output_tokens,
            cost_usd,
            estimated: false,
        }
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        if !self.cost_usd.is_finite() || self.cost_usd < 0.0 {
            return Err("costUsd must be a finite number greater than or equal to 0".to_owned());
        }
        Ok(())
    }
}

/// How the backend should address the session for one attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendSessionMode {
    /// Start a fresh backend session.
    Fresh,
    /// Resume the same session and send only schema-validation feedback.
    Resume {
        /// Session identifier created by the first attempt of the step.
        session_id: String,
        /// Minimal schema validation feedback from the engine.
        feedback: String,
    },
}

/// Everything a backend adapter needs to execute one attempt.
#[derive(Debug, Clone, PartialEq)]
pub struct AttemptRequest {
    /// Workflow step identifier.
    pub step_id: String,
    /// Task name from the catalog.
    pub task: String,
    /// One-based attempt number.
    pub attempt: u32,
    /// Rendered and schema-validated task inputs.
    pub inputs: Value,
    /// Fresh-session or resume-with-feedback mode.
    pub mode: BackendSessionMode,
    /// Wall-clock timeout enforced by the runtime, in seconds.
    pub timeout_seconds: u64,
    /// Per-attempt spend ceiling, in US dollars.
    pub max_budget_usd: f64,
}

/// Successful normalized outcome of one backend attempt.
#[derive(Debug, Clone, PartialEq)]
pub struct AttemptResult {
    /// Backend session identifier (always present after a completed attempt).
    pub session_id: Option<String>,
    /// Structured JSON object output; the engine validates its schema.
    pub output: Value,
    /// Optional final assistant text.
    pub text: Option<String>,
    /// Cumulative usage, estimated conservatively when the stream omitted it.
    pub usage: AttemptUsage,
    /// Normalized events observed while interpreting the stream.
    pub events: Vec<BackendEvent>,
}
