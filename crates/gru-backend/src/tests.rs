use proptest::prelude::*;
use serde_json::json;

use super::*;

const VALID_FIXTURE: &str = include_str!("../tests/fixtures/valid.ndjson");
const UNKNOWN_FIXTURE: &str = include_str!("../tests/fixtures/unknown-events.ndjson");
const MISSING_USAGE_FIXTURE: &str = include_str!("../tests/fixtures/missing-usage.ndjson");
const MISSING_USAGE_COST_FIXTURE: &str =
    include_str!("../tests/fixtures/missing-usage-with-cost.ndjson");
const FAILED_NONZERO_FIXTURE: &str = include_str!("../tests/fixtures/failed-nonzero.ndjson");
const FAILED_MESSAGE_FIXTURE: &str = include_str!("../tests/fixtures/failed-message.ndjson");
const MALFORMED_FIXTURE: &str = include_str!("../tests/fixtures/malformed.ndjson");
const INCOMPLETE_FIXTURE: &str = include_str!("../tests/fixtures/incomplete.ndjson");
const AFTER_TERMINAL_FIXTURE: &str = include_str!("../tests/fixtures/after-terminal.ndjson");
const MISSING_OUTPUT_FIXTURE: &str = include_str!("../tests/fixtures/missing-output.ndjson");
const INVALID_USAGE_FIXTURE: &str = include_str!("../tests/fixtures/invalid-usage.ndjson");
const DECREASING_USAGE_FIXTURE: &str = include_str!("../tests/fixtures/decreasing-usage.ndjson");
const NO_SESSION_FIXTURE: &str = include_str!("../tests/fixtures/no-session.ndjson");
const SCHEMA_INVALID_FIXTURE: &str = include_str!("../tests/fixtures/schema-invalid.ndjson");
const SCHEMA_VALID_FIXTURE: &str = include_str!("../tests/fixtures/schema-valid.ndjson");

fn request(step_id: &str, attempt: u32, mode: BackendSessionMode) -> AttemptRequest {
    AttemptRequest {
        step_id: step_id.to_owned(),
        task: "task".to_owned(),
        attempt,
        inputs: json!({"ticket": "GRU-1"}),
        mode,
        timeout_seconds: 30,
        max_budget_usd: 1.0,
    }
}

#[test]
fn valid_fixture_parses_and_interpret_all_fields() {
    let events = parse_ndjson(VALID_FIXTURE.as_bytes()).unwrap();
    assert_eq!(events.len(), 6);
    assert!(matches!(
        &events[0],
        BackendEvent::SessionStarted {
            session_id,
            backend,
            model,
            flags_hash,
        } if session_id == "sess-valid"
            && backend == "claude"
            && model.as_deref() == Some("test-model")
            && flags_hash == "flags-v1"
    ));
    assert_eq!(
        events[1],
        BackendEvent::TextDelta {
            text: "working".to_owned()
        }
    );
    assert_eq!(
        events[2],
        BackendEvent::ToolCall {
            name: "read".to_owned(),
            input_digest: "sha256-input".to_owned()
        }
    );
    assert_eq!(
        events[3],
        BackendEvent::ToolResult {
            tool_call_id: "call-1".to_owned(),
            is_error: false
        }
    );
    assert_eq!(
        events[4],
        BackendEvent::Usage {
            input_tokens: 120,
            output_tokens: 30,
            cost_usd: 0.0123,
            estimated: false
        }
    );

    let result = interpret_events(&events).unwrap();
    assert_eq!(result.session_id.as_deref(), Some("sess-valid"));
    assert_eq!(result.output, json!({"value": 42}));
    assert_eq!(result.text.as_deref(), Some("done"));
    assert_eq!(result.usage, AttemptUsage::new(120, 30, 0.0123));
    assert!(!result.usage.estimated);
    assert_eq!(result.events, events);
    assert_eq!(parse_fixture(VALID_FIXTURE.as_bytes()).unwrap(), result);
}

#[test]
fn unknown_event_types_are_retained_verbatim() {
    let events = parse_ndjson(UNKNOWN_FIXTURE.as_bytes()).unwrap();
    assert_eq!(events.len(), 5);
    assert_eq!(
        events[0],
        BackendEvent::Unknown {
            raw: json!({"type": "thinking", "summary": "not part of the v1 event model"})
        }
    );
    assert_eq!(
        events[2],
        BackendEvent::Unknown {
            raw: json!({"type": "future_metric", "nested": {"count": 3}})
        }
    );
    let result = interpret_events(&events).unwrap();
    assert_eq!(result.output, json!({"value": 7}));
    assert_eq!(result.session_id.as_deref(), Some("sess-unknown"));

    // Non-object JSON, missing type and non-string type are retained as unknown.
    let odd = parse_ndjson(b"[]\n42\n{\"noType\":true}\n{\"type\":5}\n").unwrap();
    assert_eq!(odd.len(), 4);
    assert!(
        odd.iter()
            .all(|event| matches!(event, BackendEvent::Unknown { .. }))
    );

    let encoded = serde_json::to_value(BackendEvent::Unknown {
        raw: json!({"type": "future", "value": 1}),
    })
    .unwrap();
    let decoded: BackendEvent = serde_json::from_value(encoded).unwrap();
    assert_eq!(
        decoded,
        BackendEvent::Unknown {
            raw: json!({"type": "future", "value": 1})
        }
    );
}

#[test]
fn missing_usage_is_conservatively_estimated_and_marked() {
    let result = parse_fixture(MISSING_USAGE_FIXTURE.as_bytes()).unwrap();
    assert!(result.usage.estimated);
    assert_eq!(result.usage.input_tokens, 0);
    assert!(result.usage.output_tokens >= 1);
    assert!(result.usage.cost_usd > 0.0);
    let expected_tokens = serde_json::to_vec(&result.output)
        .unwrap()
        .len()
        .div_ceil(4)
        .max(1) as u64;
    assert_eq!(result.usage.output_tokens, expected_tokens);
    let expected_cost =
        result.usage.output_tokens as f64 / 1_000_000.0 * ESTIMATED_OUTPUT_USD_PER_MILLION;
    assert!((result.usage.cost_usd - expected_cost).abs() < 1e-12);

    let with_cost = parse_fixture(MISSING_USAGE_COST_FIXTURE.as_bytes()).unwrap();
    assert!(with_cost.usage.estimated);
    assert_eq!(with_cost.usage.cost_usd, 0.25);
    assert_eq!(with_cost.text, None);
}

#[test]
fn malformed_json_utf8_and_known_events_are_typed_errors() {
    let error = parse_ndjson(MALFORMED_FIXTURE.as_bytes()).unwrap_err();
    match error {
        BackendError::MalformedLine { line, .. } => assert_eq!(line, 3),
        other => panic!("unexpected error: {other:?}"),
    }

    let error = parse_ndjson(b"\xff\xfe\n").unwrap_err();
    match error {
        BackendError::MalformedLine { line, message } => {
            assert_eq!(line, 1);
            assert!(message.contains("UTF-8"));
        }
        other => panic!("unexpected error: {other:?}"),
    }

    let error = parse_ndjson(b"{\"type\":\"usage\",\"inputTokens\":\"ten\"}\n").unwrap_err();
    match error {
        BackendError::MalformedEvent { line, .. } => assert_eq!(line, 1),
        other => panic!("unexpected error: {other:?}"),
    }

    let error = parse_ndjson(b"{\"type\":\"session_started\",\"sessionId\":\"s\"}\n").unwrap_err();
    assert!(matches!(
        error,
        BackendError::MalformedEvent { line: 1, .. }
    ));

    let error = parse_ndjson(b"{\"type\":\"session_started\",\"sessionId\":\"s\",\"backend\":\"b\",\"flagsHash\":\"f\",\"extra\":1}\n")
        .unwrap_err();
    assert!(matches!(
        error,
        BackendError::MalformedEvent { line: 1, .. }
    ));
}

#[test]
fn empty_blank_crlf_and_truncated_streams() {
    assert_eq!(parse_ndjson(b"").unwrap(), vec![]);
    assert_eq!(parse_ndjson(b"\n \n\t\r\n").unwrap(), vec![]);
    assert_eq!(
        interpret_events(&[]).unwrap_err(),
        BackendError::IncompleteStream
    );

    let crlf = VALID_FIXTURE.replace('\n', "\r\n");
    let result = parse_fixture(crlf.as_bytes()).unwrap();
    assert_eq!(result.output, json!({"value": 42}));

    let mut truncated = VALID_FIXTURE.as_bytes().to_vec();
    let removed = truncated.pop().unwrap();
    assert_eq!(removed, b'\n');
    let error = parse_ndjson(&truncated).unwrap_err();
    match error {
        BackendError::TruncatedLine { line, bytes } => {
            assert_eq!(line, 6);
            assert_eq!(
                bytes,
                truncated
                    .split(|byte| *byte == b'\n')
                    .next_back()
                    .unwrap()
                    .len()
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(
        parse_fixture(INCOMPLETE_FIXTURE.as_bytes()).unwrap_err(),
        BackendError::IncompleteStream
    );
}

#[test]
fn terminal_failure_variants_map_to_typed_errors() {
    assert_eq!(
        parse_fixture(FAILED_NONZERO_FIXTURE.as_bytes()).unwrap_err(),
        BackendError::NonZeroExit {
            code: 23,
            message: "process crashed".to_owned()
        }
    );
    assert_eq!(
        parse_fixture(FAILED_MESSAGE_FIXTURE.as_bytes()).unwrap_err(),
        BackendError::BackendFailed {
            message: "request rejected".to_owned()
        }
    );
    let zero_exit = b"{\"type\":\"failed\",\"message\":\"reported failure\",\"exitCode\":0}\n";
    assert_eq!(
        parse_fixture(zero_exit).unwrap_err(),
        BackendError::BackendFailed {
            message: "reported failure".to_owned()
        }
    );
    assert_eq!(
        parse_fixture(AFTER_TERMINAL_FIXTURE.as_bytes()).unwrap_err(),
        BackendError::EventAfterTerminal
    );
    let after_failed =
        b"{\"type\":\"failed\",\"message\":\"x\"}\n{\"type\":\"text_delta\",\"text\":\"late\"}\n";
    assert_eq!(
        parse_fixture(after_failed).unwrap_err(),
        BackendError::EventAfterTerminal
    );
}

#[test]
fn line_stream_and_output_size_limits_are_enforced() {
    let huge_line = format!(
        "{{\"type\":\"text_delta\",\"text\":\"{}\"}}\n",
        "x".repeat(MAX_LINE_BYTES)
    );
    let line_bytes = huge_line.len() - 1;
    match parse_ndjson(huge_line.as_bytes()).unwrap_err() {
        BackendError::LineTooLarge { line, bytes, limit } => {
            assert_eq!(line, 1);
            assert_eq!(bytes, line_bytes);
            assert_eq!(limit, MAX_LINE_BYTES);
        }
        other => panic!("unexpected error: {other:?}"),
    }

    let oversized_stream = vec![b' '; MAX_STREAM_BYTES + 1];
    match parse_ndjson(&oversized_stream).unwrap_err() {
        BackendError::StreamTooLarge { bytes, limit } => {
            assert_eq!(bytes, MAX_STREAM_BYTES + 1);
            assert_eq!(limit, MAX_STREAM_BYTES);
        }
        other => panic!("unexpected error: {other:?}"),
    }

    let huge_output = format!(
        "{{\"type\":\"completed\",\"structured\":{{\"blob\":\"{}\"}}}}\n",
        "x".repeat(MAX_OUTPUT_BYTES)
    );
    assert!(huge_output.len() <= MAX_LINE_BYTES);
    match parse_fixture(huge_output.as_bytes()).unwrap_err() {
        BackendError::OutputTooLarge { bytes, limit } => {
            assert!(bytes > MAX_OUTPUT_BYTES);
            assert_eq!(limit, MAX_OUTPUT_BYTES);
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn missing_output_and_invalid_usage_are_rejected() {
    match parse_fixture(MISSING_OUTPUT_FIXTURE.as_bytes()).unwrap_err() {
        BackendError::MissingOutput(message) => {
            assert!(message.contains("structured"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    let non_object = b"{\"type\":\"completed\",\"structured\":[1,2]}\n";
    match parse_fixture(non_object).unwrap_err() {
        BackendError::MissingOutput(message) => assert!(message.contains("object")),
        other => panic!("unexpected error: {other:?}"),
    }

    match parse_fixture(INVALID_USAGE_FIXTURE.as_bytes()).unwrap_err() {
        BackendError::InvalidUsage(message) => assert!(message.contains("costUsd")),
        other => panic!("unexpected error: {other:?}"),
    }
    match parse_fixture(DECREASING_USAGE_FIXTURE.as_bytes()).unwrap_err() {
        BackendError::InvalidUsage(message) => assert!(message.contains("decreased")),
        other => panic!("unexpected error: {other:?}"),
    }
    let negative_completed_cost =
        b"{\"type\":\"completed\",\"costUsd\":-0.5,\"structured\":{\"value\":1}}\n";
    assert!(matches!(
        parse_fixture(negative_completed_cost).unwrap_err(),
        BackendError::InvalidUsage(_)
    ));
    let duplicate_session = b"{\"type\":\"session_started\",\"sessionId\":\"a\",\"backend\":\"b\",\"flagsHash\":\"f\"}\n{\"type\":\"session_started\",\"sessionId\":\"c\",\"backend\":\"b\",\"flagsHash\":\"f\"}\n";
    assert!(matches!(
        parse_fixture(duplicate_session).unwrap_err(),
        BackendError::Protocol { .. }
    ));
}

#[test]
fn fake_backend_drives_fixtures_and_tracks_sessions() {
    let mut backend = FakeBackend::with_responses(
        "fake",
        "0.1",
        [
            FakeResponse::Fixture(SCHEMA_INVALID_FIXTURE.to_owned()),
            FakeResponse::Fixture(SCHEMA_VALID_FIXTURE.to_owned()),
        ],
    );
    assert_eq!(backend.name(), "fake");
    assert_eq!(backend.version(), "0.1");
    assert_eq!(backend.remaining(), 2);

    let fresh = request("work", 1, BackendSessionMode::Fresh);
    let first = backend.run(&fresh).unwrap();
    assert_eq!(first.session_id.as_deref(), Some("sess-retry"));
    assert_eq!(first.output, json!({"value": "not-an-integer"}));
    assert_eq!(backend.session_for("work"), Some("sess-retry"));
    assert_eq!(backend.calls().len(), 1);

    let resume = request(
        "work",
        2,
        BackendSessionMode::Resume {
            session_id: "sess-retry".to_owned(),
            feedback: "must be an integer".to_owned(),
        },
    );
    let second = backend.run(&resume).unwrap();
    assert_eq!(second.session_id.as_deref(), Some("sess-retry"));
    assert_eq!(second.output, json!({"value": 42}));
    assert_eq!(backend.calls()[1], resume);
    assert_eq!(backend.remaining(), 0);
    assert_eq!(
        backend.run(&resume).unwrap_err(),
        BackendError::ScriptExhausted
    );
}

#[test]
fn fake_backend_checks_resume_session_identity() {
    let mut backend = FakeBackend::new("fake", "1");
    backend.push_fixture(VALID_FIXTURE);
    backend.push_fixture(VALID_FIXTURE);
    backend.push_fixture(VALID_FIXTURE);

    backend
        .run(&request("work", 1, BackendSessionMode::Fresh))
        .unwrap();

    let mismatch = request(
        "work",
        2,
        BackendSessionMode::Resume {
            session_id: "other-session".to_owned(),
            feedback: "fix".to_owned(),
        },
    );
    assert_eq!(
        backend.run(&mismatch).unwrap_err(),
        BackendError::SessionMismatch {
            expected: "sess-valid".to_owned(),
            found: "other-session".to_owned()
        }
    );

    let matching = request(
        "work",
        3,
        BackendSessionMode::Resume {
            session_id: "sess-valid".to_owned(),
            feedback: "fix".to_owned(),
        },
    );
    backend.run(&matching).unwrap();

    // A fresh attempt on another step without a session event gets a
    // deterministic synthetic session id.
    let mut synthetic = FakeBackend::new("fake", "1");
    synthetic.push_fixture(NO_SESSION_FIXTURE);
    synthetic.push_fixture(NO_SESSION_FIXTURE);
    let first = synthetic
        .run(&request("no-session", 1, BackendSessionMode::Fresh))
        .unwrap();
    assert_eq!(first.session_id.as_deref(), Some("fake-no-session-1"));
    assert_eq!(
        synthetic.session_for("no-session"),
        Some("fake-no-session-1")
    );
    let resumed = synthetic
        .run(&request(
            "no-session",
            2,
            BackendSessionMode::Resume {
                session_id: "fake-no-session-1".to_owned(),
                feedback: "fix".to_owned(),
            },
        ))
        .unwrap();
    assert_eq!(resumed.session_id.as_deref(), Some("fake-no-session-1"));
}

#[test]
fn fake_backend_injects_timeouts_nonzero_exits_and_parser_faults() {
    let mut backend = FakeBackend::new("fake", "1");
    backend.push_response(FakeResponse::Timeout);
    backend.push_response(FakeResponse::NonZeroExit {
        code: 9,
        message: "killed".to_owned(),
    });
    backend.push_fixture(MALFORMED_FIXTURE);

    let req = request("step", 1, BackendSessionMode::Fresh);
    assert_eq!(
        backend.run(&req).unwrap_err(),
        BackendError::TimedOut {
            timeout_seconds: 30
        }
    );
    assert_eq!(
        backend.run(&req).unwrap_err(),
        BackendError::NonZeroExit {
            code: 9,
            message: "killed".to_owned()
        }
    );
    assert!(matches!(
        backend.run(&req).unwrap_err(),
        BackendError::MalformedLine { line: 3, .. }
    ));
    assert_eq!(backend.calls().len(), 3);
    assert_eq!(backend.session_for("step"), None);
}

#[test]
fn fixture_result_can_flow_into_retry_request_shape() {
    let mut backend = FakeBackend::new("fake", "1");
    backend.push_fixture(SCHEMA_INVALID_FIXTURE);
    backend.push_fixture(SCHEMA_VALID_FIXTURE);
    let first = backend
        .run(&request("step", 1, BackendSessionMode::Fresh))
        .unwrap();
    let feedback = format!(
        "The previous output failed JSON Schema validation: {}",
        "value must be integer"
    );
    let second = backend
        .run(&request(
            "step",
            2,
            BackendSessionMode::Resume {
                session_id: first.session_id.unwrap(),
                feedback: feedback.clone(),
            },
        ))
        .unwrap();
    assert_eq!(second.output, json!({"value": 42}));
    assert!(matches!(
        &backend.calls()[1].mode,
        BackendSessionMode::Resume { feedback: recorded, .. } if recorded == &feedback
    ));
}

#[test]
fn attempt_usage_constructors_expose_zero_and_new() {
    let zero = AttemptUsage::zero();
    assert_eq!(zero.input_tokens, 0);
    assert_eq!(zero.output_tokens, 0);
    assert_eq!(zero.cost_usd, 0.0);
    assert!(!zero.estimated);
    let usage = AttemptUsage::new(10, 2, 0.01);
    assert_eq!(usage.input_tokens, 10);
    assert_eq!(usage.output_tokens, 2);
    assert_eq!(usage.cost_usd, 0.01);
}

#[test]
fn claude_stream_handles_crlf_blocks_and_fallback_usage() {
    use gru_isolation::{Redactor, ToolPolicy};

    let raw = b"{\"type\":\"system\"}\r\n{\"type\":\"assistant\",\"session_id\":\"s-crlf\",\"message\":{\"content\":[{\"type\":\"thinking\"},{\"type\":\"redacted\"},{\"type\":\"text\"}],\"usage\":{\"input_tokens\":10,\"output_tokens\":4}}}\r\n{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\"},{\"type\":\"tool_result\"}]}}\r\n{\"type\":\"result\",\"subtype\":\"success\",\"session_id\":\"s-crlf\",\"result\":\"plain text\",\"total_cost_usd\":0.3}\r\n";
    let events = parse_claude_stream(raw, "fh", None, &Redactor::default()).unwrap();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, BackendEvent::Unknown { .. }))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, BackendEvent::ToolResult { tool_call_id, .. } if tool_call_id.is_empty()))
    );
    assert!(events.iter().any(|event| matches!(
        event,
        BackendEvent::Usage {
            input_tokens: 10,
            output_tokens: 4,
            cost_usd,
            estimated: false,
        } if (*cost_usd - 0.3).abs() < 1e-12
    )));

    let mut huge = vec![b'x'; MAX_LINE_BYTES + 8];
    huge.push(b'\n');
    assert!(matches!(
        parse_claude_stream(&huge, "fh", None, &Redactor::default()),
        Err(BackendError::LineTooLarge { line: 1, .. })
    ));

    let default_error = br#"{"type":"result","subtype":"error","is_error":true,"session_id":"s"}
"#;
    assert!(matches!(
        parse_claude_fixture(default_error, "fh", None, &Redactor::default()),
        Err(BackendError::BackendFailed { message }) if message == "claude reported an error"
    ));

    let _ = ToolPolicy::new(["Read".to_owned()], Vec::<String>::new());
}

#[test]
fn claude_adapter_exposes_metadata_and_maps_spawn_and_nonzero() {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use gru_isolation::{Redactor, ToolPolicy};

    let launch = ClaudeLaunch {
        program: PathBuf::from("definitely-missing-gru-claude-binary"),
        workdir: std::env::temp_dir(),
        env: BTreeMap::new(),
        model: None,
        prompt: "do".to_owned(),
        system_prompt: None,
        output_schema: json!({"type": "object"}),
        policy: ToolPolicy::default(),
        redactor: Redactor::default(),
        version: "test-version".to_owned(),
        cancel: None,
    };
    let adapter = ClaudeAdapter::new(launch.clone());
    assert_eq!(adapter.name(), "claude");
    assert_eq!(adapter.version(), "test-version");
    assert_eq!(adapter.launch().version, "test-version");
    assert_eq!(adapter.flags_hash(), claude_flags_hash(&launch));
    let request = request("step", 1, BackendSessionMode::Fresh);
    let err = adapter.clone().run(&request).unwrap_err();
    assert!(matches!(err, BackendError::Spawn { .. }));

    // A real process that exits non-zero (the test harness rejects claude
    // flags) is mapped to NonZeroExit with redacted stderr.
    let mut nonzero = launch;
    nonzero.program = std::env::current_exe().unwrap();
    let mut nonzero_request = request;
    nonzero_request.timeout_seconds = 10;
    let err = ClaudeAdapter::new(nonzero)
        .run(&nonzero_request)
        .unwrap_err();
    assert!(matches!(
        err,
        BackendError::NonZeroExit { .. } | BackendError::Spawn { .. }
    ));
}

proptest! {
    #[test]
    fn parser_never_panics_on_arbitrary_bytes(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
        if let Ok(events) = parse_ndjson(&bytes) {
            let _ = interpret_events(&events);
        }
    }
}

#[test]
#[ignore]
fn process_helper_entry() {
    use std::io::{Read, Write};

    let mode = std::env::var("GRU_HELPER_MODE").unwrap_or_default();
    match mode.as_str() {
        "lines" => {
            std::io::stdout().write_all(b"first\nsecond\n").unwrap();
        }
        "hang" => loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
        },
        "spawn_child" => {
            // The grandchild ignores SIGTERM so the test exercises the
            // forced SIGKILL of the whole process group.
            let child = std::process::Command::new("sh")
                .args(["-c", "trap '' TERM; while :; do sleep 1; done"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let mut stdout = std::io::stdout();
            writeln!(stdout, "child:{}", child.id()).unwrap();
            stdout.flush().unwrap();
            std::mem::forget(child);
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
        "exit7" => {
            std::io::stdout().write_all(b"before-exit\n").unwrap();
            std::io::stdout().flush().unwrap();
            std::process::exit(7);
        }
        "partial" => {
            std::io::stdout().write_all(b"no-newline").unwrap();
            std::io::stdout().flush().unwrap();
            std::process::exit(0);
        }
        "raw_bytes" => {
            std::io::stdout().write_all(&[0xff, 0xfe, b'\n']).unwrap();
            std::io::stdout().flush().unwrap();
        }
        "big_line" => {
            let payload = vec![b'x'; MAX_LINE_BYTES + 32];
            let mut stdout = std::io::stdout().lock();
            let _ = stdout.write_all(&payload);
            let _ = stdout.write_all(b"\n");
            let _ = stdout.flush();
        }
        "huge_stream" => {
            let mut chunk = vec![b'x'; 8191];
            chunk.push(b'\n');
            let mut stdout = std::io::stdout().lock();
            while stdout.write_all(&chunk).is_ok() {}
        }
        "stderr" => {
            let payload = vec![b'e'; MAX_STDERR_BYTES + 1024];
            std::io::stderr().write_all(&payload).unwrap();
            std::io::stdout().write_all(b"finished\n").unwrap();
        }
        "echo_stdin" => {
            let mut input = Vec::new();
            std::io::stdin().read_to_end(&mut input).unwrap();
            let mut stdout = std::io::stdout();
            writeln!(stdout, "read:{}", input.len()).unwrap();
            stdout.flush().unwrap();
        }
        _ => {}
    }
}
