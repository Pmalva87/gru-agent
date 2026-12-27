//! Claude Code headless adapter.
//!
//! The adapter launches `claude --print --output-format stream-json` with an
//! explicit argv vector, strict per-run configuration and the isolated
//! environment supplied by the runtime. Tool permissions come from the task's
//! [`ToolPolicy`] and never use blanket permission bypass flags. Raw stream
//! events are translated to the normalized [`BackendEvent`] model; every raw
//! line is processed before normalization so observers can journal events as
//! they arrive.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gru_isolation::{Redactor, ToolPolicy};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::events::{
    AttemptRequest, AttemptResult, BackendEvent, BackendSessionMode, MAX_LINE_BYTES,
};
use crate::fake::{Backend, BackendError};
use crate::parser::{for_each_raw_line, interpret_events, parse_raw_json};
use crate::process::{ProcessSpec, run_process};

/// Configuration for one Claude Code task launch.
#[derive(Debug, Clone)]
pub struct ClaudeLaunch {
    /// Claude executable path or name.
    pub program: PathBuf,
    /// Approved worktree used as the child's working directory.
    pub workdir: PathBuf,
    /// Complete allowlisted environment for the child.
    pub env: BTreeMap<String, String>,
    /// Optional model alias or full name.
    pub model: Option<String>,
    /// Rendered task prompt sent on a fresh attempt.
    pub prompt: String,
    /// Optional task system prompt appended to Claude's default prompt.
    pub system_prompt: Option<String>,
    /// Task output JSON Schema passed to `--json-schema`.
    pub output_schema: Value,
    /// Tool allow/deny policy enforced through CLI flags and settings.
    pub policy: ToolPolicy,
    /// Redactor used for stderr previews and failure diagnostics.
    pub redactor: Redactor,
    /// Version string reported by the CLI and included in cache keys.
    pub version: String,
    /// Optional cooperative cancellation flag for process termination.
    pub cancel: Option<Arc<AtomicBool>>,
}

/// Claude Code backend adapter bound to one task worktree and prompt.
#[derive(Debug, Clone)]
pub struct ClaudeAdapter {
    launch: ClaudeLaunch,
    flags_hash: String,
}

impl ClaudeAdapter {
    /// Create an adapter and compute its non-secret flags digest.
    pub fn new(launch: ClaudeLaunch) -> Self {
        let flags_hash = claude_flags_hash(&launch);
        Self { launch, flags_hash }
    }

    /// Stable digest of the non-secret CLI flags and policy for this launch.
    pub fn flags_hash(&self) -> &str {
        &self.flags_hash
    }

    /// Launch configuration.
    pub fn launch(&self) -> &ClaudeLaunch {
        &self.launch
    }
}

impl Backend for ClaudeAdapter {
    fn name(&self) -> &str {
        "claude"
    }

    fn version(&self) -> &str {
        &self.launch.version
    }

    fn run(&mut self, request: &AttemptRequest) -> Result<AttemptResult, BackendError> {
        self.run_observed(request, &mut |_| Ok(()))
    }

    fn run_observed(
        &mut self,
        request: &AttemptRequest,
        observer: &mut dyn FnMut(&BackendEvent) -> Result<(), BackendError>,
    ) -> Result<AttemptResult, BackendError> {
        let args = build_claude_args(&self.launch, request)?;
        let prompt = claude_prompt(&self.launch, request);
        let spec = ProcessSpec {
            program: self.launch.program.clone(),
            args,
            workdir: self.launch.workdir.clone(),
            env: self.launch.env.clone(),
            stdin: Some(prompt.into_bytes()),
            timeout_seconds: request.timeout_seconds,
            cancel: self.launch.cancel.clone(),
        };
        let mut translator = ClaudeTranslator::new(
            self.flags_hash.clone(),
            self.launch.model.clone(),
            self.launch.redactor.clone(),
        );
        let mut events = Vec::new();
        let output = run_process(&spec, &mut |line| {
            let translated = translator.translate_line(line)?;
            for event in translated {
                observer(&event)?;
                events.push(event);
            }
            Ok(())
        })?;

        if !output.success || output.exit_code != Some(0) {
            return Err(BackendError::NonZeroExit {
                code: output.exit_code.unwrap_or(-1),
                message: self.launch.redactor.preview(&output.stderr, 2000),
            });
        }
        let result = interpret_events(&events)?;
        match &request.mode {
            BackendSessionMode::Fresh => {
                if result.session_id.is_none() {
                    return Err(BackendError::Protocol {
                        message: "claude stream did not report a session id".to_owned(),
                    });
                }
            }
            BackendSessionMode::Resume { session_id, .. } => match &result.session_id {
                Some(found) if found != session_id => {
                    return Err(BackendError::SessionMismatch {
                        expected: session_id.clone(),
                        found: found.clone(),
                    });
                }
                Some(_) => {}
                None => {
                    return Err(BackendError::Protocol {
                        message: "claude resume stream did not report a session id".to_owned(),
                    });
                }
            },
        }
        Ok(result)
    }
}

/// Build the explicit Claude CLI argument vector for one attempt.
pub fn build_claude_args(
    launch: &ClaudeLaunch,
    request: &AttemptRequest,
) -> Result<Vec<String>, BackendError> {
    if !request.max_budget_usd.is_finite() || request.max_budget_usd <= 0.0 {
        return Err(BackendError::Protocol {
            message: "attempt max budget must be finite and greater than zero".to_owned(),
        });
    }
    let schema =
        serde_json::to_string(&launch.output_schema).map_err(|error| BackendError::Protocol {
            message: format!("cannot serialize output schema: {error}"),
        })?;
    let workdir = launch.workdir.to_string_lossy().into_owned();
    let settings = serde_json::to_string(&json!({
        "permissions": {
            "allow": launch.policy.effective_allowed(),
            "deny": launch.policy.effective_denied(),
        }
    }))
    .expect("settings JSON serialization cannot fail");
    let mut args = vec![
        "--print".to_owned(),
        "--verbose".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--bare".to_owned(),
        "--strict-mcp-config".to_owned(),
        "--permission-mode".to_owned(),
        "manual".to_owned(),
        "--permission-prompts".to_owned(),
        "none".to_owned(),
        "--settings".to_owned(),
        settings,
        "--add-dir".to_owned(),
        workdir,
        "--json-schema".to_owned(),
        schema,
        "--max-budget-usd".to_owned(),
        request.max_budget_usd.to_string(),
    ];
    if let Some(model) = &launch.model {
        args.push("--model".to_owned());
        args.push(model.clone());
    }
    if let Some(system_prompt) = &launch.system_prompt {
        args.push("--append-system-prompt".to_owned());
        args.push(system_prompt.clone());
    }
    let allowed = launch.policy.effective_allowed();
    if !allowed.is_empty() {
        args.push("--allowedTools".to_owned());
        args.push(allowed.join(","));
    }
    let denied = launch.policy.effective_denied();
    if !denied.is_empty() {
        args.push("--disallowedTools".to_owned());
        args.push(denied.join(","));
    }
    if let BackendSessionMode::Resume { session_id, .. } = &request.mode {
        args.push("--resume".to_owned());
        args.push(session_id.clone());
    }
    Ok(args)
}

/// Prompt written to stdin: fresh attempts get the task prompt, retries send
/// only schema-validation feedback to the resumed session.
pub fn claude_prompt(launch: &ClaudeLaunch, request: &AttemptRequest) -> String {
    match &request.mode {
        BackendSessionMode::Fresh => launch.prompt.clone(),
        BackendSessionMode::Resume { feedback, .. } => feedback.clone(),
    }
}

/// Stable SHA-256 digest of non-secret Claude flags and policy.
pub fn claude_flags_hash(launch: &ClaudeLaunch) -> String {
    let material = json!({
        "domain": "gru/claude/v1",
        "model": launch.model,
        "outputSchema": launch.output_schema,
        "allow": launch.policy.effective_allowed(),
        "deny": launch.policy.effective_denied(),
        "permissionMode": "manual",
        "permissionPrompts": "none",
        "bare": true,
        "strictMcpConfig": true,
        "systemPrompt": launch.system_prompt,
    });
    sha256_hex(&serde_json::to_vec(&material).expect("canonical JSON serialization cannot fail"))
}

/// Translate a complete Claude NDJSON stream into normalized events.
pub fn parse_claude_stream(
    bytes: &[u8],
    flags_hash: &str,
    default_model: Option<&str>,
    redactor: &Redactor,
) -> Result<Vec<BackendEvent>, BackendError> {
    let mut translator = ClaudeTranslator::new(
        flags_hash.to_owned(),
        default_model.map(str::to_owned),
        redactor.clone(),
    );
    let mut events = Vec::new();
    for_each_raw_line(bytes, |line_number, line| {
        events.extend(translator.translate_line_at(line_number, line)?);
        Ok(())
    })?;
    Ok(events)
}

/// Translate a Claude NDJSON stream and interpret it into one attempt result.
pub fn parse_claude_fixture(
    bytes: &[u8],
    flags_hash: &str,
    default_model: Option<&str>,
    redactor: &Redactor,
) -> Result<AttemptResult, BackendError> {
    let events = parse_claude_stream(bytes, flags_hash, default_model, redactor)?;
    interpret_events(&events)
}

struct ClaudeTranslator {
    flags_hash: String,
    default_model: Option<String>,
    redactor: Redactor,
    line_number: usize,
    seen_session: bool,
    last_input: u64,
    last_output: u64,
    last_cost: f64,
}

impl ClaudeTranslator {
    fn new(flags_hash: String, default_model: Option<String>, redactor: Redactor) -> Self {
        Self {
            flags_hash,
            default_model,
            redactor,
            line_number: 0,
            seen_session: false,
            last_input: 0,
            last_output: 0,
            last_cost: 0.0,
        }
    }

    fn translate_line(&mut self, raw_line: &[u8]) -> Result<Vec<BackendEvent>, BackendError> {
        self.line_number += 1;
        let line_number = self.line_number;
        self.translate_line_at(line_number, raw_line)
    }

    fn translate_line_at(
        &mut self,
        line_number: usize,
        raw_line: &[u8],
    ) -> Result<Vec<BackendEvent>, BackendError> {
        let mut line = raw_line;
        if line.ends_with(b"\n") {
            line = &line[..line.len() - 1];
        }
        if line.ends_with(b"\r") {
            line = &line[..line.len() - 1];
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            return Ok(Vec::new());
        }
        if line.len() > MAX_LINE_BYTES {
            return Err(BackendError::LineTooLarge {
                line: line_number,
                bytes: line.len(),
                limit: MAX_LINE_BYTES,
            });
        }
        let raw = parse_raw_json(line_number, line)?;
        Ok(self.translate_event(&raw))
    }

    fn translate_event(&mut self, raw: &Value) -> Vec<BackendEvent> {
        let mut out = Vec::new();
        self.ensure_session(raw, &mut out);
        match raw.get("type").and_then(Value::as_str) {
            Some("system") => {
                if !self.seen_session {
                    out.push(BackendEvent::Unknown {
                        raw: self.redactor.redact_json(raw),
                    });
                }
            }
            Some("assistant") => {
                if let Some(content) = raw.pointer("/message/content").and_then(Value::as_array) {
                    for block in content {
                        match block.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(text) = block.get("text").and_then(Value::as_str) {
                                    out.push(BackendEvent::TextDelta {
                                        text: self.redactor.redact(text),
                                    });
                                }
                            }
                            Some("tool_use") => {
                                if let Some(name) = block.get("name").and_then(Value::as_str) {
                                    let input = block.get("input").cloned().unwrap_or(Value::Null);
                                    out.push(BackendEvent::ToolCall {
                                        name: name.to_owned(),
                                        input_digest: sha256_hex(
                                            &serde_json::to_vec(&input)
                                                .expect("JSON serialization cannot fail"),
                                        ),
                                    });
                                }
                            }
                            Some("thinking") => {}
                            _ => out.push(BackendEvent::Unknown {
                                raw: self.redactor.redact_json(block),
                            }),
                        }
                    }
                }
                if let Some(usage) = raw.pointer("/message/usage") {
                    let (input, output) = usage_tokens(usage);
                    self.push_usage(&mut out, input, output, 0.0, true);
                }
            }
            Some("user") => {
                if let Some(content) = raw.pointer("/message/content").and_then(Value::as_array) {
                    for block in content {
                        if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                            let tool_call_id = block
                                .get("tool_use_id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            let is_error = block
                                .get("is_error")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            out.push(BackendEvent::ToolResult {
                                tool_call_id,
                                is_error,
                            });
                        }
                    }
                }
            }
            Some("result") => {
                let subtype = raw.get("subtype").and_then(Value::as_str);
                let is_error = raw
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || subtype.is_some_and(|subtype| subtype != "success");
                let result_text = raw.get("result").and_then(Value::as_str).map(str::to_owned);
                let total_cost = raw
                    .get("total_cost_usd")
                    .and_then(Value::as_f64)
                    .filter(|cost| cost.is_finite() && *cost >= 0.0);
                if let Some(usage) = raw.get("usage") {
                    let (input, output) = usage_tokens(usage);
                    self.push_usage(
                        &mut out,
                        input,
                        output,
                        total_cost.unwrap_or(self.last_cost),
                        total_cost.is_none(),
                    );
                } else if let Some(cost) = total_cost {
                    self.push_usage(&mut out, self.last_input, self.last_output, cost, false);
                }
                if is_error {
                    out.push(BackendEvent::Failed {
                        message: self
                            .redactor
                            .redact(result_text.as_deref().unwrap_or("claude reported an error")),
                        exit_code: raw
                            .get("exit_code")
                            .and_then(Value::as_i64)
                            .map(|code| code as i32),
                    });
                } else {
                    let structured = raw
                        .get("structured_output")
                        .filter(|value| !value.is_null())
                        .cloned()
                        .or_else(|| result_text.as_deref().and_then(parse_json_object_from_text));
                    out.push(BackendEvent::Completed {
                        text: result_text
                            .as_deref()
                            .map(|text| self.redactor.redact(text)),
                        structured,
                        cost_usd: total_cost,
                    });
                }
            }
            _ => out.push(BackendEvent::Unknown {
                raw: self.redactor.redact_json(raw),
            }),
        }
        out
    }

    fn ensure_session(&mut self, raw: &Value, out: &mut Vec<BackendEvent>) {
        if self.seen_session {
            return;
        }
        let session_id = raw
            .get("session_id")
            .or_else(|| raw.get("sessionId"))
            .and_then(Value::as_str);
        let Some(session_id) = session_id else {
            return;
        };
        let model = raw
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                raw.pointer("/message/model")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .or_else(|| self.default_model.clone());
        out.push(BackendEvent::SessionStarted {
            session_id: session_id.to_owned(),
            backend: "claude".to_owned(),
            model,
            flags_hash: self.flags_hash.clone(),
        });
        self.seen_session = true;
    }

    fn push_usage(
        &mut self,
        out: &mut Vec<BackendEvent>,
        input: u64,
        output: u64,
        cost: f64,
        estimated: bool,
    ) {
        let input = input.max(self.last_input);
        let output = output.max(self.last_output);
        let cost = if cost.is_finite() && cost >= 0.0 {
            cost.max(self.last_cost)
        } else {
            self.last_cost
        };
        self.last_input = input;
        self.last_output = output;
        self.last_cost = cost;
        out.push(BackendEvent::Usage {
            input_tokens: input,
            output_tokens: output,
            cost_usd: cost,
            estimated,
        });
    }
}

fn usage_tokens(usage: &Value) -> (u64, u64) {
    let input = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .saturating_add(
            usage
                .get("cache_creation_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        )
        .saturating_add(
            usage
                .get("cache_read_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        );
    let output = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    (input, output)
}

fn parse_json_object_from_text(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    serde_json::from_str::<Value>(trimmed)
        .ok()
        .filter(Value::is_object)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn flags_hash_and_args_are_stable_and_strict() {
        let launch = ClaudeLaunch {
            program: PathBuf::from("claude"),
            workdir: PathBuf::from("/work"),
            env: BTreeMap::new(),
            model: Some("sonnet".to_owned()),
            prompt: "do the task".to_owned(),
            system_prompt: Some("system".to_owned()),
            output_schema: json!({"type":"object"}),
            policy: ToolPolicy::new(
                ["Read".to_owned(), "WebFetch".to_owned()],
                ["Bash(rm *)".to_owned()],
            ),
            redactor: Redactor::default(),
            version: "2".to_owned(),
            cancel: None,
        };
        let hash = claude_flags_hash(&launch);
        assert_eq!(hash.len(), 64);
        let request = AttemptRequest {
            step_id: "step".to_owned(),
            task: "task".to_owned(),
            attempt: 2,
            inputs: json!({}),
            mode: BackendSessionMode::Resume {
                session_id: "sess".to_owned(),
                feedback: "fix it".to_owned(),
            },
            timeout_seconds: 30,
            max_budget_usd: 1.5,
        };
        let args = build_claude_args(&launch, &request).unwrap();
        assert!(args.contains(&"--print".to_owned()));
        assert!(args.contains(&"--bare".to_owned()));
        assert!(args.contains(&"--strict-mcp-config".to_owned()));
        assert!(args.contains(&"--resume".to_owned()));
        assert!(args.contains(&"sess".to_owned()));
        assert!(args.contains(&"manual".to_owned()));
        assert!(args.contains(&"none".to_owned()));
        assert!(args.iter().any(|arg| arg.contains("WebFetch")));
        assert!(!args.iter().any(|arg| arg.contains("dangerously")));
        let fresh = AttemptRequest {
            mode: BackendSessionMode::Fresh,
            ..request.clone()
        };
        assert_eq!(claude_prompt(&launch, &fresh), "do the task");
        assert_eq!(claude_prompt(&launch, &request), "fix it");
        let bad = AttemptRequest {
            max_budget_usd: 0.0,
            ..request
        };
        assert!(matches!(
            build_claude_args(&launch, &bad),
            Err(BackendError::Protocol { .. })
        ));
    }

    #[test]
    fn stream_translation_handles_tools_usage_and_errors() {
        let raw = br#"{"type":"system","subtype":"init","session_id":"s1","model":"m","extra":1}
{"type":"assistant","message":{"model":"m","content":[{"type":"text","text":"hi"},{"type":"tool_use","name":"Read","input":{"path":"a"}},{"type":"thinking","thinking":"x"}],"usage":{"input_tokens":10,"output_tokens":2}}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true}]}}
{"type":"future_event","x":1}
{"type":"result","subtype":"success","session_id":"s1","result":"{\"value\":3}","usage":{"input_tokens":10,"output_tokens":5},"total_cost_usd":0.2}
"#;
        let events = parse_claude_stream(raw, "fh", Some("m"), &Redactor::default()).unwrap();
        assert!(
            matches!(&events[0], BackendEvent::SessionStarted { session_id, .. } if session_id == "s1")
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, BackendEvent::TextDelta { text } if text == "hi"))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, BackendEvent::ToolCall { name, .. } if name == "Read"))
        );
        assert!(events.iter().any(|e| matches!(e, BackendEvent::ToolResult { tool_call_id, is_error } if tool_call_id == "t1" && *is_error)));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, BackendEvent::Unknown { .. }))
        );
        let result = parse_claude_fixture(raw, "fh", Some("m"), &Redactor::default()).unwrap();
        assert_eq!(result.output, json!({"value": 3}));
        assert_eq!(result.usage.cost_usd, 0.2);
        assert!(!result.usage.estimated);

        let failed = br#"{"type":"result","subtype":"error","is_error":true,"session_id":"s2","result":"bad thing","usage":{"input_tokens":1,"output_tokens":1}}
"#;
        assert!(matches!(
            parse_claude_fixture(failed, "fh", None, &Redactor::default()).unwrap_err(),
            BackendError::BackendFailed { message } if message == "bad thing"
        ));

        let missing_usage = br#"{"type":"result","subtype":"success","session_id":"s3","structured_output":{"value":4}}
"#;
        let estimated =
            parse_claude_fixture(missing_usage, "fh", None, &Redactor::default()).unwrap();
        assert!(estimated.usage.estimated);

        let malformed = b"\n{\"type\":\"system\"\n";
        assert!(matches!(
            parse_claude_stream(malformed, "fh", None, &Redactor::default()),
            Err(BackendError::MalformedLine { line: 2, .. })
        ));
        let no_newline = b"{\"type\":\"system\"}";
        assert!(matches!(
            parse_claude_stream(no_newline, "fh", None, &Redactor::default()),
            Err(BackendError::TruncatedLine { .. })
        ));
        let error_code =
            br#"{"type":"result","subtype":"error","session_id":"s","result":"fail","exit_code":7}
"#;
        assert!(matches!(
            parse_claude_fixture(error_code, "fh", None, &Redactor::default()).unwrap_err(),
            BackendError::NonZeroExit { code: 7, .. }
        ));
    }

    #[test]
    fn stream_translation_redacts_secret_text_and_unknown_payloads() {
        let redactor = Redactor::from_secrets(["TOP-SECRET-VALUE".to_owned()]);
        let raw = br#"{"type":"system","subtype":"init","session_id":"s-redact","model":"m"}
{"type":"assistant","message":{"content":[{"type":"text","text":"key TOP-SECRET-VALUE and sk-abcdefghijkl"},{"type":"mystery","value":"TOP-SECRET-VALUE"}]}}
{"type":"future_event","secret":"TOP-SECRET-VALUE"}
{"type":"result","subtype":"success","session_id":"s-redact","result":"plain TOP-SECRET-VALUE","total_cost_usd":0.01}
"#;
        let events = parse_claude_stream(raw, "fh", None, &redactor).unwrap();
        let rendered = format!("{events:?}");
        assert!(!rendered.contains("TOP-SECRET-VALUE"), "{rendered}");
        assert!(!rendered.contains("sk-abcdefghijkl"), "{rendered}");
        assert!(rendered.contains("[REDACTED]"));

        let failed = br#"{"type":"result","subtype":"error","session_id":"s-fail","result":"boom TOP-SECRET-VALUE sk-abcdefghijkl"}
"#;
        let error = parse_claude_fixture(failed, "fh", None, &redactor).unwrap_err();
        let message = error.to_string();
        assert!(!message.contains("TOP-SECRET-VALUE"), "{message}");
        assert!(!message.contains("sk-abcdefghijkl"), "{message}");
        assert!(message.contains("[REDACTED]"));
    }

    #[test]
    fn whitespace_and_unknown_events_and_object_filtering() {
        let events = parse_claude_stream(b"\n  \n[]\n", "fh", None, &Redactor::default()).unwrap();
        assert!(matches!(events.as_slice(), [BackendEvent::Unknown { .. }]));
        assert!(parse_json_object_from_text("[]").is_none());
        assert!(parse_json_object_from_text("nope").is_none());
        assert!(parse_json_object_from_text(" {\"a\":1} ").is_some());
    }
}
