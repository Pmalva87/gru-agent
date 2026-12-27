use std::collections::BTreeMap;
use std::fs::{OpenOptions, read_to_string};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gru_core::{
    AttemptCompleted, AttemptFailed, AttemptFailure, AttemptMode, Command, Event, RunEngine,
    RunFailure, RunSnapshot, RunState, StartAttempt, Usage,
};
use gru_spec::{
    API_VERSION, Backend, RetryCondition, RetryPolicy, Stage, TASK_KIND, Task, TaskLimits,
    TaskStep, ToolsConfig, WORKFLOW_KIND, Workflow, WorkflowLimits,
};
use proptest::prelude::*;
use serde_json::{Value, json};

use super::*;

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "gru-journal-{label}-{}-{unique}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn object_schema() -> Value {
    json!({"type": "object"})
}

fn value_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["value"],
        "properties": { "value": { "type": "integer" } }
    })
}

fn task(name: &str, retry_max: u32, max_budget_usd: f64) -> Task {
    Task {
        schema: None,
        api_version: API_VERSION.to_owned(),
        kind: TASK_KIND.to_owned(),
        name: name.to_owned(),
        description: None,
        backend: Backend::Claude,
        model: None,
        prompt: "prompt.md".to_owned(),
        system_prompt: None,
        tools: ToolsConfig::default(),
        input_schema: object_schema(),
        output_schema: value_output_schema(),
        limits: TaskLimits {
            timeout_seconds: 30,
            max_budget_usd,
        },
        retry: RetryPolicy {
            max: retry_max,
            on: vec![RetryCondition::SchemaInvalid],
        },
    }
}

fn catalog(tasks: &[Task]) -> BTreeMap<String, Task> {
    tasks
        .iter()
        .cloned()
        .map(|task| (task.name.clone(), task))
        .collect()
}

fn step(id: &str, task: &str) -> TaskStep {
    TaskStep {
        id: id.to_owned(),
        task: task.to_owned(),
        inputs: BTreeMap::new(),
    }
}

fn workflow(steps: Vec<Stage>, max_budget_usd: f64, max_concurrency: u32) -> Workflow {
    Workflow {
        schema: None,
        api_version: API_VERSION.to_owned(),
        kind: WORKFLOW_KIND.to_owned(),
        name: "journal-test".to_owned(),
        description: None,
        inputs: object_schema(),
        steps,
        outputs: BTreeMap::new(),
        limits: WorkflowLimits {
            max_run_budget_usd: max_budget_usd,
            max_concurrency,
        },
    }
}

fn retry_workflow() -> (Workflow, BTreeMap<String, Task>, Value) {
    let mut wf = workflow(
        vec![
            Stage::Task(step("work", "work-task")),
            Stage::Task(step("finish", "work-task")),
        ],
        5.0,
        1,
    );
    wf.outputs
        .insert("result".to_owned(), json!("${{ steps.work.output.value }}"));
    let tasks = catalog(&[task("work-task", 1, 5.0)]);
    (wf, tasks, json!({}))
}

fn single_step_workflow(retry_max: u32) -> (Workflow, BTreeMap<String, Task>, Value) {
    let wf = workflow(vec![Stage::Task(step("work", "t"))], 5.0, 1);
    (wf, catalog(&[task("t", retry_max, 5.0)]), json!({}))
}

fn completed(step_id: &str, attempt: u32, value: Value, cost_usd: f64) -> AttemptCompleted {
    AttemptCompleted {
        step_id: step_id.to_owned(),
        attempt,
        output: json!({"value": value}),
        usage: Usage::new(10, 5, cost_usd),
    }
}

fn start_commands(wf: &Workflow, tasks: &BTreeMap<String, Task>, inputs: &Value) -> Vec<Command> {
    let mut engine = RunEngine::new(wf.clone(), tasks.clone(), inputs.clone()).unwrap();
    engine.start().unwrap()
}

fn append_all(journal: &mut Journal, records: Vec<JournalRecord>) {
    for record in records {
        journal.append(record).unwrap();
    }
}

fn read_entry(path: &Path) -> Value {
    serde_json::from_str(&read_to_string(path).unwrap()).unwrap()
}

fn write_entry(path: &Path, value: &Value) {
    let mut bytes = serde_json::to_vec(value).unwrap();
    bytes.push(b'\n');
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn append_round_trip_writes_versioned_checksummed_jsonl() {
    let dir = TestDir::new("round-trip");
    let (wf, tasks, inputs) = retry_workflow();
    let mut journal = Journal::create(dir.path(), "run-round-trip").unwrap();
    assert_eq!(journal.run_id(), "run-round-trip");
    assert_eq!(journal.path(), journal_path(dir.path()));
    assert!(journal.is_empty());
    assert_eq!(journal.next_seq(), 0);
    assert_eq!(journal.recovered_torn_bytes(), 0);

    let started = run_started_record(&wf, &tasks, &inputs, "base-sha").unwrap();
    assert_eq!(journal.append(started.clone()).unwrap(), 0);
    let initial = start_commands(&wf, &tasks, &inputs);
    assert_eq!(
        journal
            .append(JournalRecord::Decision {
                commands: initial.clone()
            })
            .unwrap(),
        1
    );
    assert_eq!(
        journal
            .append(JournalRecord::RawBackendEvent {
                step_id: "work".to_owned(),
                attempt: 1,
                event: json!({"type": "text_delta", "text": "hi"}),
            })
            .unwrap(),
        2
    );
    assert_eq!(journal.len(), 3);
    assert!(!journal.is_empty());
    assert_eq!(journal.next_seq(), 3);
    assert_eq!(
        journal.records(),
        &[
            started,
            JournalRecord::Decision { commands: initial },
            JournalRecord::RawBackendEvent {
                step_id: "work".to_owned(),
                attempt: 1,
                event: json!({"type": "text_delta", "text": "hi"}),
            }
        ]
    );

    let lines: Vec<String> = read_to_string(journal.path())
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(lines.len(), 3);
    for (index, line) in lines.iter().enumerate() {
        let value: Value = serde_json::from_str(line).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["runId"], "run-round-trip");
        assert_eq!(value["seq"], index as u64);
        let checksum = value["checksum"].as_str().unwrap();
        assert_eq!(checksum.len(), 64);
        assert!(
            checksum
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        );
    }

    drop(journal);
    let reopened = Journal::open(dir.path()).unwrap();
    assert_eq!(reopened.run_id(), "run-round-trip");
    assert_eq!(reopened.len(), 3);
    assert_eq!(reopened.next_seq(), 3);
    assert_eq!(reopened.recovered_torn_bytes(), 0);
    assert_eq!(reopened.records().len(), 3);

    let missing = Journal::open(&dir.path().join("does-not-exist")).unwrap_err();
    assert!(matches!(missing, JournalError::NotFound(_)));

    let created_again = Journal::create(dir.path(), "run-round-trip").unwrap_err();
    assert!(matches!(created_again, JournalError::AlreadyExists(_)));
    assert!(matches!(
        Journal::open_for_run(dir.path(), "other-run").unwrap_err(),
        JournalError::RunIdMismatch {
            line: 1,
            expected,
            found,
        } if expected == "other-run" && found == "run-round-trip"
    ));
    assert!(matches!(
        Journal::create(&dir.path().join("fresh"), "bad/id").unwrap_err(),
        JournalError::InvalidRunId(_)
    ));
    assert!(matches!(
        Journal::create(&dir.path().join("fresh"), "").unwrap_err(),
        JournalError::InvalidRunId(_)
    ));
    assert!(matches!(
        Journal::create(&dir.path().join("fresh"), &"a".repeat(129)).unwrap_err(),
        JournalError::InvalidRunId(_)
    ));
    for invalid in ["..", "../escape", ".hidden", "run..id", "run/child"] {
        assert!(
            matches!(
                Journal::create(&dir.path().join("fresh"), invalid).unwrap_err(),
                JournalError::InvalidRunId(_)
            ),
            "expected `{invalid}` to be rejected"
        );
    }
    assert!(validate_run_id("run.1_ok").is_ok());
}

#[test]
fn torn_final_line_is_discarded_and_append_continues() {
    let dir = TestDir::new("torn");
    let mut journal = Journal::create(dir.path(), "run-torn").unwrap();
    journal.append(JournalRecord::CancelRequested).unwrap();
    journal
        .append(JournalRecord::Decision { commands: vec![] })
        .unwrap();
    let committed_len = std::fs::metadata(journal.path()).unwrap().len() as usize;
    drop(journal);

    let partial = b"{\"version\":1,\"run_id\":\"run-torn\",\"seq\":2";
    {
        let mut file = OpenOptions::new()
            .append(true)
            .open(journal_path(dir.path()))
            .unwrap();
        file.write_all(partial).unwrap();
        file.flush().unwrap();
    }
    assert_eq!(
        std::fs::metadata(journal_path(dir.path())).unwrap().len() as usize,
        committed_len + partial.len()
    );

    let mut recovered = Journal::open(dir.path()).unwrap();
    assert_eq!(recovered.len(), 2);
    assert_eq!(recovered.next_seq(), 2);
    assert_eq!(recovered.recovered_torn_bytes(), partial.len() as u64);
    assert_eq!(
        std::fs::metadata(recovered.path()).unwrap().len() as usize,
        committed_len
    );
    assert_eq!(
        recovered
            .append(JournalRecord::RawBackendEvent {
                step_id: "work".to_owned(),
                attempt: 1,
                event: json!({"type": "text_delta", "text": "after recovery"}),
            })
            .unwrap(),
        2
    );
    drop(recovered);

    let fully_recovered = Journal::open(dir.path()).unwrap();
    assert_eq!(fully_recovered.len(), 3);
    assert_eq!(fully_recovered.recovered_torn_bytes(), 0);
}

#[test]
fn complete_json_without_trailing_newline_is_not_committed() {
    let dir = TestDir::new("missing-newline");
    let mut journal = Journal::create(dir.path(), "run-no-newline").unwrap();
    journal.append(JournalRecord::CancelRequested).unwrap();
    let path = journal.path().to_path_buf();
    drop(journal);

    // A second complete JSON object lacking the terminating newline is torn
    // relative to the commit protocol and must be discarded.
    let mut bytes = std::fs::read(&path).unwrap();
    let committed_len = bytes.len();
    let torn = b"{\"version\":1,\"run_id\":\"run-no-newline\",\"seq\":1,\"payload\":{\"type\":\"cancel_requested\"},\"checksum\":\"deadbeef\"}";
    bytes.extend_from_slice(torn);
    std::fs::write(&path, &bytes).unwrap();

    let reopened = Journal::open(dir.path()).unwrap();
    assert_eq!(reopened.len(), 1);
    assert_eq!(reopened.recovered_torn_bytes(), torn.len() as u64);
    assert_eq!(std::fs::read(&path).unwrap().len(), committed_len);
}

#[test]
fn open_recovers_known_run_and_creates_missing_journal() {
    let dir = TestDir::new("open-for-run");
    let run_dir = dir.path().join("nested");
    let mut created = Journal::open_for_run(&run_dir, "run-new").unwrap();
    assert_eq!(created.len(), 0);
    assert_eq!(created.run_id(), "run-new");
    created.append(JournalRecord::CancelRequested).unwrap();

    let empty_dir = dir.path().join("empty");
    std::fs::create_dir_all(&empty_dir).unwrap();
    std::fs::write(journal_path(&empty_dir), b"").unwrap();
    assert!(matches!(
        Journal::open(&empty_dir).unwrap_err(),
        JournalError::EmptyJournal(_)
    ));
    let opened = Journal::open_for_run(&empty_dir, "run-empty").unwrap();
    assert_eq!(opened.len(), 0);
    assert_eq!(opened.next_seq(), 0);
}

#[test]
fn corrupt_lines_are_reported_with_line_numbered_errors() {
    let base = |label: &str| -> (TestDir, Journal) {
        let dir = TestDir::new(label);
        let journal = Journal::create(dir.path(), "run-err").unwrap();
        (dir, journal)
    };

    // Corrupt JSON.
    {
        let (dir, journal) = base("bad-json");
        let path = journal.path().to_path_buf();
        drop(journal);
        std::fs::write(&path, b"not json\n").unwrap();
        assert!(matches!(
            Journal::open(dir.path()).unwrap_err(),
            JournalError::CorruptLine { line: 1, .. }
        ));
    }

    // Unknown line field.
    {
        let (dir, mut journal) = base("unknown-field");
        journal.append(JournalRecord::CancelRequested).unwrap();
        let path = journal.path().to_path_buf();
        drop(journal);
        let mut line: Value = read_entry(&path);
        line["extra"] = json!(true);
        write_entry(&path, &line);
        assert!(matches!(
            Journal::open(dir.path()).unwrap_err(),
            JournalError::CorruptLine { line: 1, .. }
        ));
    }

    // Unsupported version.
    {
        let (dir, mut journal) = base("version");
        journal.append(JournalRecord::CancelRequested).unwrap();
        let path = journal.path().to_path_buf();
        drop(journal);
        let mut line: Value = read_entry(&path);
        line["version"] = json!(99);
        write_entry(&path, &line);
        assert!(matches!(
            Journal::open(dir.path()).unwrap_err(),
            JournalError::UnsupportedVersion { line: 1, found: 99 }
        ));
    }

    // Run id changed on a later line.
    {
        let (dir, mut journal) = base("run-id");
        append_all(
            &mut journal,
            vec![
                JournalRecord::CancelRequested,
                JournalRecord::Decision { commands: vec![] },
            ],
        );
        let path = journal.path().to_path_buf();
        drop(journal);
        let mut lines: Vec<Value> = read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        lines[1]["runId"] = json!("different-run");
        let content = lines
            .iter()
            .map(|line| serde_json::to_string(line).unwrap())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(&path, content).unwrap();
        assert!(matches!(
            Journal::open(dir.path()).unwrap_err(),
            JournalError::RunIdMismatch { line: 2, expected, found }
                if expected == "run-err" && found == "different-run"
        ));
    }

    // Invalid run id characters on a line.
    {
        let (dir, mut journal) = base("line-run-id");
        journal.append(JournalRecord::CancelRequested).unwrap();
        let path = journal.path().to_path_buf();
        drop(journal);
        let mut line: Value = read_entry(&path);
        line["runId"] = json!("bad/id");
        write_entry(&path, &line);
        assert!(matches!(
            Journal::open(dir.path()).unwrap_err(),
            JournalError::CorruptLine { line: 1, .. }
        ));
    }

    // Non-contiguous sequence.
    {
        let (dir, mut journal) = base("seq");
        append_all(
            &mut journal,
            vec![
                JournalRecord::CancelRequested,
                JournalRecord::Decision { commands: vec![] },
            ],
        );
        let path = journal.path().to_path_buf();
        drop(journal);
        let mut lines: Vec<Value> = read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        lines[1]["seq"] = json!(5);
        let content = lines
            .iter()
            .map(|line| serde_json::to_string(line).unwrap())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(&path, content).unwrap();
        assert!(matches!(
            Journal::open(dir.path()).unwrap_err(),
            JournalError::SequenceMismatch {
                line: 2,
                expected: 1,
                found: 5
            }
        ));
    }

    // Tampered payload fails checksum.
    {
        let (dir, mut journal) = base("checksum");
        journal
            .append(JournalRecord::Decision { commands: vec![] })
            .unwrap();
        let path = journal.path().to_path_buf();
        drop(journal);
        let mut line: Value = read_entry(&path);
        line["payload"]["commands"] = json!([]);
        line["payload"]["type"] = json!("cancel_requested");
        write_entry(&path, &line);
        assert!(matches!(
            Journal::open(dir.path()).unwrap_err(),
            JournalError::ChecksumMismatch { line: 1 }
        ));
    }
}

#[test]
fn run_started_record_digests_inputs_without_storing_them() {
    let dir = TestDir::new("started");
    let (wf, tasks, _) = retry_workflow();
    let inputs = json!({"secret": "do-not-store-this-value"});
    let record = run_started_record(&wf, &tasks, &inputs, "abc123").unwrap();
    match &record {
        JournalRecord::RunStarted {
            workflow_name,
            workflow_sha256,
            tasks_sha256,
            inputs_sha256,
            base_commit,
            max_run_budget_usd,
            max_concurrency,
        } => {
            assert_eq!(workflow_name, "journal-test");
            assert_eq!(
                workflow_sha256,
                &digest_json(&serde_json::to_value(&wf).unwrap())
            );
            assert_eq!(
                tasks_sha256,
                &digest_json(&serde_json::to_value(&tasks).unwrap())
            );
            assert_eq!(inputs_sha256, &digest_json(&inputs));
            assert_eq!(base_commit, "abc123");
            assert_eq!(*max_run_budget_usd, 5.0);
            assert_eq!(*max_concurrency, 1);
        }
        other => panic!("unexpected record: {other:?}"),
    }
    let serialized = serde_json::to_string(&record).unwrap();
    assert!(!serialized.contains("do-not-store-this-value"));

    let mut journal = Journal::create(dir.path(), "run-secret").unwrap();
    journal.append(record).unwrap();
    let on_disk = read_to_string(journal.path()).unwrap();
    assert!(!on_disk.contains("do-not-store-this-value"));
}

#[test]
fn canonical_json_and_digest_are_sorted_and_stable() {
    let first = json!({"b": [1, {"z": true, "a": null}], "a": "x"});
    let second = json!({"a": "x", "b": [1, {"a": null, "z": true}]});
    assert_eq!(canonical_json(&first), canonical_json(&second));
    assert_eq!(
        canonical_json(&first),
        r#"{"a":"x","b":[1,{"a":null,"z":true}]}"#
    );
    assert_eq!(digest_json(&first), digest_json(&second));
    assert_eq!(digest_json(&first).len(), 64);
    assert_ne!(digest_json(&first), digest_json(&json!({"a": "y"})));
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn replay_reconstructs_full_retry_run_and_skips_informational_records() {
    let (wf, tasks, inputs) = retry_workflow();
    let dir = TestDir::new("replay-success");
    let mut journal = Journal::create(dir.path(), "run-success").unwrap();
    journal
        .append(run_started_record(&wf, &tasks, &inputs, "base123").unwrap())
        .unwrap();

    let mut engine = RunEngine::new(wf.clone(), tasks.clone(), inputs.clone()).unwrap();
    let initial = engine.start().unwrap();
    journal
        .append(JournalRecord::Decision {
            commands: initial.clone(),
        })
        .unwrap();
    journal
        .append(JournalRecord::RawBackendEvent {
            step_id: "work".to_owned(),
            attempt: 1,
            event: json!({"type": "text_delta", "text": "raw"}),
        })
        .unwrap();
    journal
        .append(JournalRecord::CacheHit {
            key: "a".repeat(64),
        })
        .unwrap();

    let first_event = Event::AttemptCompleted(completed("work", 1, json!("bad"), 0.1));
    let retry_commands = engine.handle(first_event.clone()).unwrap();
    assert!(matches!(
        retry_commands.as_slice(),
        [Command::StartAttempt(StartAttempt {
            step_id,
            attempt: 2,
            mode: AttemptMode::Resume { .. },
            ..
        })] if step_id == "work"
    ));
    journal
        .append(JournalRecord::EngineEvent { event: first_event })
        .unwrap();
    journal
        .append(JournalRecord::Decision {
            commands: retry_commands.clone(),
        })
        .unwrap();

    let second_event = Event::AttemptCompleted(completed("work", 2, json!(9), 0.2));
    let finish_commands = engine.handle(second_event.clone()).unwrap();
    assert_eq!(finish_commands.len(), 1);
    journal
        .append(JournalRecord::EngineEvent {
            event: second_event,
        })
        .unwrap();
    journal
        .append(JournalRecord::Decision {
            commands: finish_commands,
        })
        .unwrap();

    let final_event = Event::AttemptCompleted(completed("finish", 1, json!(10), 0.3));
    let final_commands = engine.handle(final_event.clone()).unwrap();
    assert!(final_commands.is_empty());
    journal
        .append(JournalRecord::EngineEvent { event: final_event })
        .unwrap();
    journal
        .append(JournalRecord::Decision {
            commands: final_commands,
        })
        .unwrap();

    let snapshot = engine.snapshot();
    assert_eq!(snapshot.state, RunState::Succeeded);
    assert_eq!(snapshot.outputs, Some(json!({"result": 9})));
    assert!((snapshot.spent_usd - 0.6).abs() < 1e-12);
    journal
        .append(JournalRecord::RunFinished {
            snapshot: snapshot.clone(),
        })
        .unwrap();

    let outcome = replay_engine(
        &journal,
        wf.clone(),
        tasks.clone(),
        inputs.clone(),
        "base123",
    )
    .unwrap();
    assert!(outcome.finished);
    assert!(outcome.pending_commands.is_empty());
    assert_eq!(outcome.decisions_checked, 4);
    assert_eq!(outcome.events_applied, 3);
    assert_eq!(outcome.raw_events, 1);
    assert_eq!(outcome.cache_hits, 1);
    assert_eq!(outcome.engine.snapshot(), snapshot);

    // Replaying again and replaying a reopened journal produce the same state.
    let second = replay_engine(
        &journal,
        wf.clone(),
        tasks.clone(),
        inputs.clone(),
        "base123",
    )
    .unwrap();
    assert_eq!(second.engine.snapshot(), snapshot);
    drop(journal);
    let reopened = Journal::open(dir.path()).unwrap();
    let third = replay_engine(&reopened, wf, tasks, inputs, "base123").unwrap();
    assert_eq!(third.engine.snapshot(), snapshot);
    assert!(third.finished);
}

#[test]
fn replay_exposes_uncommitted_next_commands_for_crash_prefixes() {
    let (wf, tasks, inputs) = retry_workflow();
    let dir = TestDir::new("replay-prefix");
    let mut journal = Journal::create(dir.path(), "run-prefix").unwrap();
    journal
        .append(run_started_record(&wf, &tasks, &inputs, "base").unwrap())
        .unwrap();

    // Before any Decision is committed, start commands are pending.
    let only_started =
        replay_engine(&journal, wf.clone(), tasks.clone(), inputs.clone(), "base").unwrap();
    assert!(!only_started.finished);
    assert_eq!(
        only_started.pending_commands,
        start_commands(&wf, &tasks, &inputs)
    );
    assert_eq!(only_started.decisions_checked, 0);

    let initial = start_commands(&wf, &tasks, &inputs);
    journal
        .append(JournalRecord::Decision {
            commands: initial.clone(),
        })
        .unwrap();
    let after_decision =
        replay_engine(&journal, wf.clone(), tasks.clone(), inputs.clone(), "base").unwrap();
    assert!(!after_decision.finished);
    assert!(after_decision.pending_commands.is_empty());
    assert_eq!(after_decision.decisions_checked, 1);
    assert_eq!(after_decision.engine.snapshot().active_attempts.len(), 1);

    let mut engine = RunEngine::new(wf.clone(), tasks.clone(), inputs.clone()).unwrap();
    assert_eq!(engine.start().unwrap(), initial);
    let event = Event::AttemptCompleted(completed("work", 1, json!("bad"), 0.05));
    let next_commands = engine.handle(event.clone()).unwrap();
    journal
        .append(JournalRecord::EngineEvent { event })
        .unwrap();

    // Crash after appending the event but before appending its Decision.
    let crash_prefix =
        replay_engine(&journal, wf.clone(), tasks.clone(), inputs.clone(), "base").unwrap();
    assert!(!crash_prefix.finished);
    assert_eq!(crash_prefix.pending_commands, next_commands);
    assert_eq!(crash_prefix.events_applied, 1);
    assert_eq!(crash_prefix.engine.snapshot().active_attempts.len(), 1);
    assert_eq!(crash_prefix.engine.snapshot().active_attempts[0].attempt, 2);
}

#[test]
fn replay_handles_cancel_and_failed_terminal_runs() {
    let (wf, tasks, inputs) = single_step_workflow(0);
    let dir = TestDir::new("replay-cancel");
    let mut journal = Journal::create(dir.path(), "run-cancel").unwrap();
    journal
        .append(run_started_record(&wf, &tasks, &inputs, "base").unwrap())
        .unwrap();
    let mut engine = RunEngine::new(wf.clone(), tasks.clone(), inputs.clone()).unwrap();
    let initial = engine.start().unwrap();
    journal
        .append(JournalRecord::Decision { commands: initial })
        .unwrap();
    journal.append(JournalRecord::CancelRequested).unwrap();
    let replay_pending =
        replay_engine(&journal, wf.clone(), tasks.clone(), inputs.clone(), "base").unwrap();
    let cancel_commands = engine.cancel().unwrap();
    assert!(!cancel_commands.is_empty());
    assert_eq!(replay_pending.pending_commands, cancel_commands);
    assert_eq!(replay_pending.engine.state(), &RunState::Cancelled);
    journal
        .append(JournalRecord::Decision {
            commands: cancel_commands,
        })
        .unwrap();
    let snapshot = engine.snapshot();
    journal
        .append(JournalRecord::RunFinished {
            snapshot: snapshot.clone(),
        })
        .unwrap();
    let cancelled =
        replay_engine(&journal, wf.clone(), tasks.clone(), inputs.clone(), "base").unwrap();
    assert!(cancelled.finished);
    assert_eq!(cancelled.engine.snapshot(), snapshot);
    assert_eq!(cancelled.decisions_checked, 2);

    // Failed terminal run.
    let dir = TestDir::new("replay-failed");
    let mut journal = Journal::create(dir.path(), "run-failed").unwrap();
    journal
        .append(run_started_record(&wf, &tasks, &inputs, "base").unwrap())
        .unwrap();
    let mut engine = RunEngine::new(wf.clone(), tasks.clone(), inputs.clone()).unwrap();
    let initial = engine.start().unwrap();
    journal
        .append(JournalRecord::Decision { commands: initial })
        .unwrap();
    let event = Event::AttemptFailed(AttemptFailed {
        step_id: "work".to_owned(),
        attempt: 1,
        failure: AttemptFailure::Timeout,
        usage: None,
    });
    let commands = engine.handle(event.clone()).unwrap();
    assert!(commands.is_empty());
    journal
        .append(JournalRecord::EngineEvent { event })
        .unwrap();
    journal
        .append(JournalRecord::Decision { commands })
        .unwrap();
    let snapshot = engine.snapshot();
    assert!(matches!(
        snapshot.state,
        RunState::Failed {
            reason: RunFailure::AttemptFailed { .. }
        }
    ));
    journal
        .append(JournalRecord::RunFinished {
            snapshot: snapshot.clone(),
        })
        .unwrap();
    let failed =
        replay_engine(&journal, wf.clone(), tasks.clone(), inputs.clone(), "base").unwrap();
    assert!(failed.finished);
    assert_eq!(failed.engine.snapshot(), snapshot);
}

fn reject(
    dir: &TestDir,
    wf: &Workflow,
    tasks: &BTreeMap<String, Task>,
    inputs: &Value,
    records: Vec<JournalRecord>,
) -> JournalError {
    let mut journal = Journal::create(dir.path(), "run-bad").unwrap();
    append_all(&mut journal, records);
    replay_engine(&journal, wf.clone(), tasks.clone(), inputs.clone(), "base").unwrap_err()
}

#[test]
fn replay_rejects_wrong_decisions_metadata_and_ordering() {
    let (wf, tasks, inputs) = single_step_workflow(0);
    let valid_start = run_started_record(&wf, &tasks, &inputs, "base").unwrap();
    let initial = start_commands(&wf, &tasks, &inputs);

    // Empty journal.
    let dir = TestDir::new("replay-empty");
    assert!(matches!(
        reject(&dir, &wf, &tasks, &inputs, vec![]),
        JournalError::Replay(message) if message.contains("no RunStarted")
    ));

    // Decision before RunStarted.
    let dir = TestDir::new("replay-decision-first");
    assert!(matches!(
        reject(
            &dir,
            &wf,
            &tasks,
            &inputs,
            vec![JournalRecord::Decision {
                commands: initial.clone()
            }]
        ),
        JournalError::Replay(message) if message.contains("Decision before RunStarted")
    ));

    // Raw record before RunStarted.
    let dir = TestDir::new("replay-raw-first");
    assert!(matches!(
        reject(
            &dir,
            &wf,
            &tasks,
            &inputs,
            vec![JournalRecord::RawBackendEvent {
                step_id: "work".to_owned(),
                attempt: 1,
                event: json!({}),
            }]
        ),
        JournalError::Replay(message) if message.contains("RawBackendEvent before RunStarted")
    ));

    // Metadata mismatches.
    let dir = TestDir::new("replay-workflow-mismatch");
    let mut bad_hash = valid_start.clone();
    if let JournalRecord::RunStarted {
        workflow_sha256, ..
    } = &mut bad_hash
    {
        *workflow_sha256 = "0".repeat(64);
    }
    assert!(matches!(
        reject(&dir, &wf, &tasks, &inputs, vec![bad_hash]),
        JournalError::Replay(message) if message.contains("does not match")
    ));

    let dir = TestDir::new("replay-base-mismatch");
    let other_base = run_started_record(&wf, &tasks, &inputs, "other").unwrap();
    assert!(matches!(
        reject(&dir, &wf, &tasks, &inputs, vec![other_base]),
        JournalError::Replay(message) if message.contains("base commit")
    ));

    let dir = TestDir::new("replay-duplicate-start");
    assert!(matches!(
        reject(
            &dir,
            &wf,
            &tasks,
            &inputs,
            vec![valid_start.clone(), valid_start.clone()]
        ),
        JournalError::Replay(message) if message.contains("duplicate RunStarted")
    ));

    // Wrong initial decision.
    let dir = TestDir::new("replay-bad-decision");
    assert!(matches!(
        reject(
            &dir,
            &wf,
            &tasks,
            &inputs,
            vec![
                valid_start.clone(),
                JournalRecord::Decision { commands: vec![] }
            ]
        ),
        JournalError::Replay(message) if message.contains("differs")
    ));

    // Event before the Decision for the initial start commands.
    let dir = TestDir::new("replay-event-before-decision");
    assert!(matches!(
        reject(
            &dir,
            &wf,
            &tasks,
            &inputs,
            vec![
                valid_start.clone(),
                JournalRecord::EngineEvent {
                    event: Event::AttemptCompleted(completed("work", 1, json!(1), 0.0))
                }
            ]
        ),
        JournalError::Replay(message) if message.contains("EngineEvent before the preceding Decision")
    ));

    // Cancel request before the initial Decision.
    let dir = TestDir::new("replay-cancel-before-decision");
    assert!(matches!(
        reject(
            &dir,
            &wf,
            &tasks,
            &inputs,
            vec![valid_start.clone(), JournalRecord::CancelRequested]
        ),
        JournalError::Replay(message) if message.contains("CancelRequested before")
    ));

    // Decision without a preceding event.
    let dir = TestDir::new("replay-extra-decision");
    assert!(matches!(
        reject(
            &dir,
            &wf,
            &tasks,
            &inputs,
            vec![
                valid_start.clone(),
                JournalRecord::Decision {
                    commands: initial.clone()
                },
                JournalRecord::Decision { commands: vec![] }
            ]
        ),
        JournalError::Replay(message) if message.contains("without a preceding engine event")
    ));

    // RunFinished before terminal state and before the preceding decision.
    let dir = TestDir::new("replay-finished-early");
    let running_snapshot = {
        let mut engine = RunEngine::new(wf.clone(), tasks.clone(), inputs.clone()).unwrap();
        engine.start().unwrap();
        engine.snapshot()
    };
    assert!(matches!(
        reject(
            &dir,
            &wf,
            &tasks,
            &inputs,
            vec![
                valid_start.clone(),
                JournalRecord::Decision {
                    commands: initial.clone()
                },
                JournalRecord::RunFinished {
                    snapshot: running_snapshot.clone()
                }
            ]
        ),
        JournalError::Replay(message) if message.contains("before the engine reached a terminal state")
    ));
    let dir = TestDir::new("replay-finished-before-decision");
    assert!(matches!(
        reject(
            &dir,
            &wf,
            &tasks,
            &inputs,
            vec![
                valid_start.clone(),
                JournalRecord::RunFinished {
                    snapshot: running_snapshot
                }
            ]
        ),
        JournalError::Replay(message) if message.contains("RunFinished before the preceding Decision")
    ));

    // Terminal snapshot mismatch and records after RunFinished.
    let failed_prefix = {
        let mut engine = RunEngine::new(wf.clone(), tasks.clone(), inputs.clone()).unwrap();
        let initial = engine.start().unwrap();
        let event = Event::AttemptFailed(AttemptFailed {
            step_id: "work".to_owned(),
            attempt: 1,
            failure: AttemptFailure::Backend {
                message: "boom".to_owned(),
            },
            usage: None,
        });
        let commands = engine.handle(event.clone()).unwrap();
        let snapshot = engine.snapshot();
        (
            vec![
                valid_start.clone(),
                JournalRecord::Decision { commands: initial },
                JournalRecord::EngineEvent { event },
                JournalRecord::Decision { commands },
            ],
            snapshot,
        )
    };

    let dir = TestDir::new("replay-snapshot-mismatch");
    let (mut records, _snapshot) = failed_prefix.clone();
    records.push(JournalRecord::RunFinished {
        snapshot: RunSnapshot {
            state: RunState::Cancelled,
            outputs: None,
            spent_usd: 0.0,
            active_attempts: vec![],
        },
    });
    assert!(matches!(
        reject(&dir, &wf, &tasks, &inputs, records),
        JournalError::Replay(message) if message.contains("snapshot differs")
    ));

    let dir = TestDir::new("replay-after-finished");
    let (mut records, snapshot) = failed_prefix;
    records.push(JournalRecord::RunFinished {
        snapshot: snapshot.clone(),
    });
    records.push(JournalRecord::RawBackendEvent {
        step_id: "work".to_owned(),
        attempt: 1,
        event: json!({"type": "late"}),
    });
    assert!(matches!(
        reject(&dir, &wf, &tasks, &inputs, records),
        JournalError::Replay(message) if message.contains("after RunFinished")
    ));
}

#[test]
fn cache_key_is_content_addressed_and_sensitive_to_every_input() {
    let spec = json!({"name": "task", "prompt": "do it"});
    let inputs = json!({"ticket": "GRU-1", "count": 2});
    let key = attempt_cache_key(
        &spec,
        &inputs,
        "claude",
        "1.2.3",
        "flags-digest",
        "base-sha",
    );
    assert!(is_valid_cache_key(&key));
    assert_eq!(key.len(), 64);
    assert!(
        key.bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    );
    assert_eq!(
        key,
        attempt_cache_key(
            &spec,
            &inputs,
            "claude",
            "1.2.3",
            "flags-digest",
            "base-sha"
        )
    );

    // Object key order within spec and inputs is canonicalized.
    let reordered_spec = json!({"prompt": "do it", "name": "task"});
    let reordered_inputs = json!({"count": 2, "ticket": "GRU-1"});
    assert_eq!(
        key,
        attempt_cache_key(
            &reordered_spec,
            &reordered_inputs,
            "claude",
            "1.2.3",
            "flags-digest",
            "base-sha"
        )
    );

    let different = [
        attempt_cache_key(
            &json!({"name": "task", "prompt": "do it differently"}),
            &inputs,
            "claude",
            "1.2.3",
            "flags-digest",
            "base-sha",
        ),
        attempt_cache_key(
            &spec,
            &json!({"ticket": "GRU-2", "count": 2}),
            "claude",
            "1.2.3",
            "flags-digest",
            "base-sha",
        ),
        attempt_cache_key(
            &spec,
            &inputs,
            "opencode",
            "1.2.3",
            "flags-digest",
            "base-sha",
        ),
        attempt_cache_key(
            &spec,
            &inputs,
            "claude",
            "1.2.4",
            "flags-digest",
            "base-sha",
        ),
        attempt_cache_key(&spec, &inputs, "claude", "1.2.3", "other-flags", "base-sha"),
        attempt_cache_key(
            &spec,
            &inputs,
            "claude",
            "1.2.3",
            "flags-digest",
            "other-base",
        ),
    ];
    for changed in different {
        assert_ne!(key, changed);
    }

    assert!(!is_valid_cache_key(""));
    assert!(!is_valid_cache_key(&key[..63]));
    assert!(!is_valid_cache_key(&format!("{key}0")));
    assert!(!is_valid_cache_key(&key.to_uppercase()));
    assert!(!is_valid_cache_key(&"g".repeat(64)));
    assert!(!is_valid_cache_key("../escape"));
}

#[test]
fn cache_stores_and_returns_only_schema_valid_successes() {
    let dir = TestDir::new("cache-round-trip");
    let cache = AttemptCache::new(dir.path().join("cache"));
    let key = "a".repeat(64);
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["value"],
        "properties": { "value": { "type": "integer" } }
    });
    let output = json!({"value": 42});

    assert_eq!(cache.dir(), dir.path().join("cache"));
    assert_eq!(
        cache.entry_path(&key).unwrap(),
        dir.path().join("cache").join(format!("{key}.json"))
    );
    assert!(matches!(
        cache.entry_path("not-a-key").unwrap_err(),
        CacheError::InvalidKey(_)
    ));
    assert!(cache.lookup(&key, &schema).unwrap().is_none());

    assert!(cache.store(&key, &output, &schema, 0.125).unwrap());
    assert!(
        !cache
            .store(&key, &json!({"value": 7}), &schema, 9.0)
            .unwrap(),
        "existing immutable entries are not overwritten"
    );
    let entry_path = cache.entry_path(&key).unwrap();
    let stored = read_entry(&entry_path);
    assert_eq!(stored["version"], 1);
    assert_eq!(stored["key"], key);
    assert_eq!(stored["output"], output);
    assert_eq!(stored["originalCostUsd"], 0.125);
    assert_eq!(stored["checksum"].as_str().unwrap().len(), 64);
    let entries: Vec<_> = std::fs::read_dir(dir.path().join("cache"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].to_string_lossy(), format!("{key}.json"));

    let hit = cache.lookup(&key, &schema).unwrap().unwrap();
    assert_eq!(hit.output, output);
    assert_eq!(hit.original_cost_usd, 0.125);

    // Invalid key, schema, output and cost are rejected without writing.
    let bad_key = "B".repeat(64);
    assert!(matches!(
        cache.store(&bad_key, &output, &schema, 0.0).unwrap_err(),
        CacheError::InvalidKey(_)
    ));
    assert!(matches!(
        cache.lookup(&bad_key, &schema).unwrap_err(),
        CacheError::InvalidKey(_)
    ));
    assert!(matches!(
        cache
            .store(
                &"b".repeat(64),
                &output,
                &json!({"type": "not-a-type"}),
                0.0
            )
            .unwrap_err(),
        CacheError::InvalidSchema(_)
    ));
    assert!(matches!(
        cache
            .store(&"c".repeat(64), &json!({"value": "bad"}), &schema, 0.0)
            .unwrap_err(),
        CacheError::InvalidAttempt(_)
    ));
    assert!(matches!(
        cache
            .store(&"d".repeat(64), &output, &schema, -0.1)
            .unwrap_err(),
        CacheError::InvalidAttempt(_)
    ));
    assert!(matches!(
        cache
            .store(&"e".repeat(64), &output, &schema, f64::NAN)
            .unwrap_err(),
        CacheError::InvalidAttempt(_)
    ));
    for key in ["b", "c", "d", "e"] {
        let absent_key = key.repeat(64);
        assert!(!cache.entry_path(&absent_key).unwrap().exists());
    }
}

#[test]
fn cache_rejects_tampered_corrupt_and_newly_invalid_entries() {
    let dir = TestDir::new("cache-corrupt");
    let cache = AttemptCache::new(dir.path().join("cache"));
    let key = "f".repeat(64);
    let schema = json!({
        "type": "object",
        "required": ["value"],
        "properties": { "value": { "type": "integer" } }
    });
    assert!(
        cache
            .store(&key, &json!({"value": 5}), &schema, 0.5)
            .unwrap()
    );
    let path = cache.entry_path(&key).unwrap();
    let original = read_entry(&path);

    // Malformed JSON.
    std::fs::write(&path, b"not json\n").unwrap();
    assert!(matches!(
        cache.lookup(&key, &schema).unwrap_err(),
        CacheError::CorruptEntry { .. }
    ));

    // Unknown field.
    let mut value = original.clone();
    value["extra"] = json!(1);
    write_entry(&path, &value);
    assert!(matches!(
        cache.lookup(&key, &schema).unwrap_err(),
        CacheError::CorruptEntry { .. }
    ));

    // Wrong version.
    let mut value = original.clone();
    value["version"] = json!(99);
    write_entry(&path, &value);
    assert!(matches!(
        cache.lookup(&key, &schema).unwrap_err(),
        CacheError::CorruptEntry { message, .. } if message.contains("version")
    ));

    // Key mismatch.
    let mut value = original.clone();
    value["key"] = json!("e".repeat(64));
    write_entry(&path, &value);
    assert!(matches!(
        cache.lookup(&key, &schema).unwrap_err(),
        CacheError::CorruptEntry { message, .. } if message.contains("key")
    ));

    // Invalid cost.
    let mut value = original.clone();
    value["originalCostUsd"] = json!(-1.0);
    write_entry(&path, &value);
    assert!(matches!(
        cache.lookup(&key, &schema).unwrap_err(),
        CacheError::CorruptEntry { message, .. } if message.contains("cost") || message.contains("Cost")
    ));

    // Tampered output without updating checksum.
    let mut value = original.clone();
    value["output"]["value"] = json!(999);
    write_entry(&path, &value);
    assert!(matches!(
        cache.lookup(&key, &schema).unwrap_err(),
        CacheError::CorruptEntry { message, .. } if message.contains("checksum")
    ));

    // Restore the original, then look it up under a stricter schema.
    write_entry(&path, &original);
    assert!(
        cache
            .lookup(
                &key,
                &json!({
                    "type": "object",
                    "required": ["value"],
                    "properties": { "value": { "type": "string" } }
                })
            )
            .unwrap_err()
            .to_string()
            .contains("no longer matches")
    );

    // Invalid schema on lookup is a schema error, not corruption.
    assert!(matches!(
        cache.lookup(&key, &json!({"type": "bogus"})).unwrap_err(),
        CacheError::InvalidSchema(_)
    ));
}

fn json_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(|value| json!(value)),
        "[ -~]{0,12}".prop_map(Value::String),
    ];
    leaf.prop_recursive(2, 8, 3, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            prop::collection::vec(("[a-z]{1,4}", inner), 0..4)
                .prop_map(|pairs| Value::Object(pairs.into_iter().collect())),
        ]
    })
}

proptest! {
    #[test]
    fn cache_keys_are_valid_and_change_with_base_commit(
        spec in json_value(),
        inputs in json_value(),
        backend in "[a-z]{1,8}",
        version in "[0-9.]{1,8}",
    ) {
        let key_a = attempt_cache_key(&spec, &inputs, &backend, &version, "flags", "base-a");
        let key_a_again = attempt_cache_key(&spec, &inputs, &backend, &version, "flags", "base-a");
        let key_b = attempt_cache_key(&spec, &inputs, &backend, &version, "flags", "base-b");
        prop_assert_eq!(&key_a, &key_a_again);
        prop_assert!(is_valid_cache_key(&key_a));
        prop_assert_ne!(&key_a, &key_b);
    }
}
