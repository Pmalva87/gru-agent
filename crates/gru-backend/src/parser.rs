use serde::Deserialize;
use serde_json::Value;

use crate::events::{
    AttemptResult, AttemptUsage, BackendEvent, ESTIMATED_INPUT_USD_PER_MILLION,
    ESTIMATED_OUTPUT_USD_PER_MILLION, MAX_LINE_BYTES, MAX_OUTPUT_BYTES, MAX_STREAM_BYTES,
};
use crate::fake::BackendError;

/// Parse an NDJSON byte stream into normalized events.
///
/// Rules:
/// - the entire stream is capped at [`MAX_STREAM_BYTES`];
/// - every line must end with `\n`; unterminated trailing bytes are reported as
///   [`BackendError::TruncatedLine`] (a torn attempt stream);
/// - lines longer than [`MAX_LINE_BYTES`] are rejected;
/// - blank/whitespace lines and CRLF endings are tolerated;
/// - malformed JSON, non-UTF-8 bytes and malformed known events are errors with
///   one-based line numbers;
/// - valid JSON objects with an unrecognized or missing `type` become
///   [`BackendEvent::Unknown`] and never fail parsing.
pub fn parse_ndjson(bytes: &[u8]) -> Result<Vec<BackendEvent>, BackendError> {
    let mut events = Vec::new();
    for_each_raw_line(bytes, |line_number, line| {
        let raw = parse_raw_json(line_number, line)?;
        events.push(parse_event(raw, line_number)?);
        Ok(())
    })?;
    Ok(events)
}

/// Shared NDJSON framing: enforces stream/line caps and trailing newline,
/// tolerates blank lines/CRLF and yields each non-blank raw line without its
/// line terminator.
pub(crate) fn for_each_raw_line(
    bytes: &[u8],
    mut on_line: impl FnMut(usize, &[u8]) -> Result<(), BackendError>,
) -> Result<(), BackendError> {
    if bytes.len() > MAX_STREAM_BYTES {
        return Err(BackendError::StreamTooLarge {
            bytes: bytes.len(),
            limit: MAX_STREAM_BYTES,
        });
    }

    let mut offset = 0usize;
    let mut line_number = 0usize;
    while offset < bytes.len() {
        line_number += 1;
        let rest = &bytes[offset..];
        let Some(relative_end) = rest.iter().position(|byte| *byte == b'\n') else {
            return Err(BackendError::TruncatedLine {
                line: line_number,
                bytes: rest.len(),
            });
        };
        let end = offset + relative_end;
        let mut line = &bytes[offset..end];
        if line.ends_with(b"\r") {
            line = &line[..line.len() - 1];
        }
        offset = end + 1;

        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        if line.len() > MAX_LINE_BYTES {
            return Err(BackendError::LineTooLarge {
                line: line_number,
                bytes: line.len(),
                limit: MAX_LINE_BYTES,
            });
        }
        on_line(line_number, line)?;
    }
    Ok(())
}

/// Parse one UTF-8 JSON line with a one-based line number.
pub(crate) fn parse_raw_json(line_number: usize, line: &[u8]) -> Result<Value, BackendError> {
    let text = std::str::from_utf8(line).map_err(|error| BackendError::MalformedLine {
        line: line_number,
        message: format!("invalid UTF-8: {error}"),
    })?;
    serde_json::from_str(text).map_err(|error| BackendError::MalformedLine {
        line: line_number,
        message: error.to_string(),
    })
}

/// Parse NDJSON bytes and interpret them into one completed attempt result.
pub fn parse_fixture(bytes: &[u8]) -> Result<AttemptResult, BackendError> {
    let events = parse_ndjson(bytes)?;
    interpret_events(&events)
}

/// Interpret a normalized event sequence as one attempt outcome.
///
/// Terminal rules:
/// - exactly one terminal `completed` or `failed` event must be the last event;
/// - events after a terminal event are rejected;
/// - a failed event with a non-zero exit code becomes
///   [`BackendError::NonZeroExit`], otherwise [`BackendError::BackendFailed`];
/// - a completed event must include an object in `structured`, within
///   [`MAX_OUTPUT_BYTES`];
/// - usage events are cumulative and must not decrease;
/// - if no usage event was emitted, conservative usage is estimated from the
///   output size and marked `estimated: true`.
pub fn interpret_events(events: &[BackendEvent]) -> Result<AttemptResult, BackendError> {
    let mut session_id: Option<String> = None;
    let mut usage: Option<AttemptUsage> = None;
    let mut completed: Option<(Option<String>, Value, Option<f64>)> = None;
    let mut failed: Option<(String, Option<i32>)> = None;
    let mut terminal = false;

    for event in events {
        if terminal {
            return Err(BackendError::EventAfterTerminal);
        }
        match event {
            BackendEvent::SessionStarted {
                session_id: started_id,
                ..
            } => {
                if let Some(existing) = &session_id
                    && existing != started_id
                {
                    return Err(BackendError::Protocol {
                        message: format!(
                            "session_started changed session id from `{existing}` to `{started_id}`"
                        ),
                    });
                }
                session_id = Some(started_id.clone());
            }
            BackendEvent::TextDelta { .. }
            | BackendEvent::ToolCall { .. }
            | BackendEvent::ToolResult { .. }
            | BackendEvent::Unknown { .. } => {}
            BackendEvent::Usage {
                input_tokens,
                output_tokens,
                cost_usd,
                estimated,
            } => {
                let reported = AttemptUsage {
                    input_tokens: *input_tokens,
                    output_tokens: *output_tokens,
                    cost_usd: *cost_usd,
                    estimated: *estimated,
                };
                reported.validate().map_err(BackendError::InvalidUsage)?;
                if let Some(previous) = &usage
                    && (reported.input_tokens < previous.input_tokens
                        || reported.output_tokens < previous.output_tokens
                        || reported.cost_usd < previous.cost_usd)
                {
                    return Err(BackendError::InvalidUsage(format!(
                        "usage decreased from {previous:?} to {reported:?}"
                    )));
                }
                usage = Some(reported);
            }
            BackendEvent::Completed {
                text,
                structured,
                cost_usd,
            } => {
                if let Some(cost) = cost_usd
                    && (!cost.is_finite() || *cost < 0.0)
                {
                    return Err(BackendError::InvalidUsage(
                        "completed costUsd must be finite and non-negative".to_owned(),
                    ));
                }
                let structured = structured.clone().ok_or_else(|| {
                    BackendError::MissingOutput(
                        "completed event has no structured output".to_owned(),
                    )
                })?;
                if !structured.is_object() {
                    return Err(BackendError::MissingOutput(format!(
                        "structured output must be a JSON object, found {}",
                        json_kind(&structured)
                    )));
                }
                completed = Some((text.clone(), structured, *cost_usd));
                terminal = true;
            }
            BackendEvent::Failed { message, exit_code } => {
                failed = Some((message.clone(), *exit_code));
                terminal = true;
            }
        }
    }

    if let Some((message, exit_code)) = failed {
        return match exit_code {
            Some(code) if code != 0 => Err(BackendError::NonZeroExit { code, message }),
            _ => Err(BackendError::BackendFailed { message }),
        };
    }

    let Some((text, output, completed_cost)) = completed else {
        return Err(BackendError::IncompleteStream);
    };

    let output_bytes = serde_json::to_vec(&output)
        .map_err(|error| BackendError::Protocol {
            message: format!("could not size structured output: {error}"),
        })?
        .len();
    if output_bytes > MAX_OUTPUT_BYTES {
        return Err(BackendError::OutputTooLarge {
            bytes: output_bytes,
            limit: MAX_OUTPUT_BYTES,
        });
    }

    let usage = match usage {
        Some(usage) => usage,
        None => estimate_usage(&output, text.as_deref(), completed_cost),
    };

    Ok(AttemptResult {
        session_id,
        output,
        text,
        usage,
        events: events.to_vec(),
    })
}

fn estimate_usage(output: &Value, text: Option<&str>, reported_cost: Option<f64>) -> AttemptUsage {
    let output_bytes =
        serde_json::to_vec(output).map_or(0, |bytes| bytes.len()) + text.map_or(0, str::len);
    let output_tokens = output_bytes.div_ceil(4).max(1) as u64;
    let input_tokens = 0u64;
    let cost_usd = match reported_cost {
        Some(cost) if cost.is_finite() && cost >= 0.0 => cost,
        _ => {
            (input_tokens as f64 / 1_000_000.0) * ESTIMATED_INPUT_USD_PER_MILLION
                + (output_tokens as f64 / 1_000_000.0) * ESTIMATED_OUTPUT_USD_PER_MILLION
        }
    };
    AttemptUsage {
        input_tokens,
        output_tokens,
        cost_usd,
        estimated: true,
    }
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SessionStartedFields {
    session_id: String,
    backend: String,
    #[serde(default)]
    model: Option<String>,
    flags_hash: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct TextDeltaFields {
    text: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ToolCallFields {
    name: String,
    input_digest: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ToolResultFields {
    tool_call_id: String,
    is_error: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct UsageFields {
    input_tokens: u64,
    output_tokens: u64,
    cost_usd: f64,
    #[serde(default)]
    estimated: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CompletedFields {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    structured: Option<Value>,
    #[serde(default)]
    cost_usd: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FailedFields {
    message: String,
    #[serde(default)]
    exit_code: Option<i32>,
}

fn parse_event(raw: Value, line: usize) -> Result<BackendEvent, BackendError> {
    let kind = raw.get("type").and_then(Value::as_str).map(str::to_owned);
    let Some(kind) = kind else {
        return Ok(BackendEvent::Unknown { raw });
    };

    let known = matches!(
        kind.as_str(),
        "session_started"
            | "text_delta"
            | "tool_call"
            | "tool_result"
            | "usage"
            | "completed"
            | "failed"
    );
    if !known {
        return Ok(BackendEvent::Unknown { raw });
    }

    let Value::Object(mut fields) = raw else {
        return Err(BackendError::MalformedEvent {
            line,
            message: "event payload must be a JSON object".to_owned(),
        });
    };
    fields.remove("type");
    let fields = Value::Object(fields);
    let malformed = |error: serde_json::Error| BackendError::MalformedEvent {
        line,
        message: error.to_string(),
    };

    match kind.as_str() {
        "session_started" => {
            let parsed: SessionStartedFields = serde_json::from_value(fields).map_err(malformed)?;
            Ok(BackendEvent::SessionStarted {
                session_id: parsed.session_id,
                backend: parsed.backend,
                model: parsed.model,
                flags_hash: parsed.flags_hash,
            })
        }
        "text_delta" => {
            let parsed: TextDeltaFields = serde_json::from_value(fields).map_err(malformed)?;
            Ok(BackendEvent::TextDelta { text: parsed.text })
        }
        "tool_call" => {
            let parsed: ToolCallFields = serde_json::from_value(fields).map_err(malformed)?;
            Ok(BackendEvent::ToolCall {
                name: parsed.name,
                input_digest: parsed.input_digest,
            })
        }
        "tool_result" => {
            let parsed: ToolResultFields = serde_json::from_value(fields).map_err(malformed)?;
            Ok(BackendEvent::ToolResult {
                tool_call_id: parsed.tool_call_id,
                is_error: parsed.is_error,
            })
        }
        "usage" => {
            let parsed: UsageFields = serde_json::from_value(fields).map_err(malformed)?;
            Ok(BackendEvent::Usage {
                input_tokens: parsed.input_tokens,
                output_tokens: parsed.output_tokens,
                cost_usd: parsed.cost_usd,
                estimated: parsed.estimated,
            })
        }
        "completed" => {
            let parsed: CompletedFields = serde_json::from_value(fields).map_err(malformed)?;
            Ok(BackendEvent::Completed {
                text: parsed.text,
                structured: parsed.structured,
                cost_usd: parsed.cost_usd,
            })
        }
        "failed" => {
            let parsed: FailedFields = serde_json::from_value(fields).map_err(malformed)?;
            Ok(BackendEvent::Failed {
                message: parsed.message,
                exit_code: parsed.exit_code,
            })
        }
        _ => unreachable!("known event types are matched above"),
    }
}
