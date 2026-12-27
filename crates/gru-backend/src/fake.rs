use std::collections::{BTreeMap, VecDeque};

use thiserror::Error;

use crate::events::{AttemptRequest, AttemptResult, BackendEvent, BackendSessionMode};
use crate::parser::parse_fixture;

/// Errors surfaced by backend adapters and stream normalization.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BackendError {
    /// One NDJSON line exceeded the configured line cap.
    #[error("backend stream line {line} is {bytes} bytes (limit {limit})")]
    LineTooLarge {
        /// One-based line number.
        line: usize,
        /// Line length in bytes.
        bytes: usize,
        /// Maximum accepted line length.
        limit: usize,
    },
    /// The whole stream exceeded the configured cap.
    #[error("backend stream is {bytes} bytes (limit {limit})")]
    StreamTooLarge {
        /// Observed stream size in bytes.
        bytes: usize,
        /// Maximum accepted stream size.
        limit: usize,
    },
    /// A line was not valid UTF-8 JSON.
    #[error("malformed JSON on backend stream line {line}: {message}")]
    MalformedLine {
        /// One-based line number.
        line: usize,
        /// Parser diagnostic.
        message: String,
    },
    /// A known event type had missing, extra or wrongly typed fields.
    #[error("malformed backend event on line {line}: {message}")]
    MalformedEvent {
        /// One-based line number.
        line: usize,
        /// Deserialization diagnostic.
        message: String,
    },
    /// The stream ended with bytes that had no terminating newline.
    #[error("truncated final backend line {line} ({bytes} bytes without newline)")]
    TruncatedLine {
        /// One-based line number.
        line: usize,
        /// Number of unterminated bytes.
        bytes: usize,
    },
    /// The stream ended without a completed or failed terminal event.
    #[error("backend stream ended without a completed or failed event")]
    IncompleteStream,
    /// The stream contained an event after its terminal event.
    #[error("backend stream contained an event after the terminal event")]
    EventAfterTerminal,
    /// The completed event lacked a structured object output.
    #[error("completed attempt has invalid output: {0}")]
    MissingOutput(String),
    /// Structured output exceeded the configured size cap.
    #[error("completed output is {bytes} bytes (limit {limit})")]
    OutputTooLarge {
        /// Serialized output size.
        bytes: usize,
        /// Maximum accepted size.
        limit: usize,
    },
    /// A usage or cost value was malformed or decreased.
    #[error("invalid usage: {0}")]
    InvalidUsage(String),
    /// The event stream violated a protocol invariant.
    #[error("backend protocol error: {message}")]
    Protocol {
        /// Human-readable explanation.
        message: String,
    },
    /// The backend reported a generic failure.
    #[error("backend failed: {message}")]
    BackendFailed {
        /// Failure message from the backend.
        message: String,
    },
    /// The backend process exited with a non-zero code.
    #[error("backend exited with status {code}: {message}")]
    NonZeroExit {
        /// Process exit code.
        code: i32,
        /// Failure detail from the stream.
        message: String,
    },
    /// The runtime's wall-clock timeout fired.
    #[error("backend process exceeded the {timeout_seconds}s timeout")]
    TimedOut {
        /// Timeout that fired.
        timeout_seconds: u64,
    },
    /// The fake backend had no scripted response left.
    #[error("fake backend script is exhausted")]
    ScriptExhausted,
    /// A resumed attempt referenced a different session than the step's first attempt.
    #[error("session mismatch: expected `{expected}`, found `{found}`")]
    SessionMismatch {
        /// Session expected from the earlier attempt.
        expected: String,
        /// Session observed in the request or fixture.
        found: String,
    },
    /// The child process could not be spawned or its stdin could not be written.
    #[error("failed to launch backend `{program}`: {message}")]
    Spawn {
        /// Program that failed to start.
        program: String,
        /// Operating-system or pipe error detail.
        message: String,
    },
    /// The process or attempt was cancelled by the runtime.
    #[error("backend process was cancelled")]
    Cancelled,
    /// An observer callback (for example the journal writer) rejected an event.
    #[error("backend event observer failed: {message}")]
    Observer {
        /// Callback failure detail.
        message: String,
    },
}

/// One backend adapter behind a shared trait.
///
/// M2 defines the synchronous shape used by the fake backend and fixture
/// tests. Process adapters in M3 wrap these calls with spawning, cancellation
/// and timeout enforcement while returning the same normalized result.
pub trait Backend {
    /// Backend name (for example `claude` or `opencode`).
    fn name(&self) -> &str;
    /// Backend version string included in cache keys.
    fn version(&self) -> &str;
    /// Execute one attempt, freshly or resuming a previous session.
    fn run(&mut self, request: &AttemptRequest) -> Result<AttemptResult, BackendError>;

    /// Execute one attempt while reporting each normalized event as soon as it
    /// is observed. Adapters that stream process output override this to invoke
    /// the observer before parsing completes; the default reports the final
    /// event list from [`Backend::run`].
    fn run_observed(
        &mut self,
        request: &AttemptRequest,
        observer: &mut dyn FnMut(&BackendEvent) -> Result<(), BackendError>,
    ) -> Result<AttemptResult, BackendError> {
        let result = self.run(request)?;
        for event in &result.events {
            observer(event)?;
        }
        Ok(result)
    }
}

/// One scripted response for [`FakeBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeResponse {
    /// Parse an NDJSON fixture stream through the normal parser.
    Fixture(String),
    /// Simulate a hung process: return [`BackendError::TimedOut`] using the
    /// request's timeout.
    Timeout,
    /// Simulate a non-zero process exit without a fixture stream.
    NonZeroExit {
        /// Process exit code.
        code: i32,
        /// Failure detail.
        message: String,
    },
}

/// Deterministic scripted backend for tests and fault injection.
///
/// Responses are consumed in order. The fake records every request, tracks
/// per-step session identifiers, enforces resume session continuity and routes
/// fixtures through the same parser as real adapters.
#[derive(Debug)]
pub struct FakeBackend {
    name: String,
    version: String,
    responses: VecDeque<FakeResponse>,
    calls: Vec<AttemptRequest>,
    sessions: BTreeMap<String, String>,
}

impl FakeBackend {
    /// Create an empty scripted backend.
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            responses: VecDeque::new(),
            calls: Vec::new(),
            sessions: BTreeMap::new(),
        }
    }

    /// Create a backend with an initial response script.
    pub fn with_responses(
        name: impl Into<String>,
        version: impl Into<String>,
        responses: impl IntoIterator<Item = FakeResponse>,
    ) -> Self {
        let mut backend = Self::new(name, version);
        backend.responses.extend(responses);
        backend
    }

    /// Queue an NDJSON fixture string.
    pub fn push_fixture(&mut self, fixture: impl Into<String>) -> &mut Self {
        self.responses
            .push_back(FakeResponse::Fixture(fixture.into()));
        self
    }

    /// Queue a scripted response.
    pub fn push_response(&mut self, response: FakeResponse) -> &mut Self {
        self.responses.push_back(response);
        self
    }

    /// Requests received so far, in call order.
    pub fn calls(&self) -> &[AttemptRequest] {
        &self.calls
    }

    /// Recorded session identifier for a step, if any attempt succeeded in
    /// establishing one.
    pub fn session_for(&self, step_id: &str) -> Option<&str> {
        self.sessions.get(step_id).map(String::as_str)
    }

    /// Number of scripted responses not yet consumed.
    pub fn remaining(&self) -> usize {
        self.responses.len()
    }
}

fn ensure_session_event(result: &mut AttemptResult, backend: &str, session_id: &str) {
    if result
        .events
        .iter()
        .any(|event| matches!(event, BackendEvent::SessionStarted { .. }))
    {
        return;
    }
    result.events.insert(
        0,
        BackendEvent::SessionStarted {
            session_id: session_id.to_owned(),
            backend: backend.to_owned(),
            model: None,
            flags_hash: "fake-flags-v1".to_owned(),
        },
    );
}

impl Backend for FakeBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn run(&mut self, request: &AttemptRequest) -> Result<AttemptResult, BackendError> {
        self.calls.push(request.clone());
        let Some(response) = self.responses.pop_front() else {
            return Err(BackendError::ScriptExhausted);
        };

        match response {
            FakeResponse::Timeout => Err(BackendError::TimedOut {
                timeout_seconds: request.timeout_seconds,
            }),
            FakeResponse::NonZeroExit { code, message } => {
                Err(BackendError::NonZeroExit { code, message })
            }
            FakeResponse::Fixture(fixture) => {
                let mut result = parse_fixture(fixture.as_bytes())?;
                match &request.mode {
                    BackendSessionMode::Fresh => match result.session_id.clone() {
                        Some(session_id) => {
                            ensure_session_event(&mut result, &self.name, &session_id);
                            self.sessions.insert(request.step_id.clone(), session_id);
                        }
                        None => {
                            let session_id =
                                format!("fake-{}-{}", request.step_id, request.attempt);
                            result.session_id = Some(session_id.clone());
                            ensure_session_event(&mut result, &self.name, &session_id);
                            self.sessions.insert(request.step_id.clone(), session_id);
                        }
                    },
                    BackendSessionMode::Resume { session_id, .. } => {
                        if let Some(recorded) = self.sessions.get(&request.step_id)
                            && recorded != session_id
                        {
                            return Err(BackendError::SessionMismatch {
                                expected: recorded.clone(),
                                found: session_id.clone(),
                            });
                        }
                        if let Some(found) = &result.session_id
                            && found != session_id
                        {
                            return Err(BackendError::SessionMismatch {
                                expected: session_id.clone(),
                                found: found.clone(),
                            });
                        }
                        result.session_id = Some(session_id.clone());
                        ensure_session_event(&mut result, &self.name, session_id);
                        self.sessions
                            .insert(request.step_id.clone(), session_id.clone());
                    }
                }
                Ok(result)
            }
        }
    }
}
