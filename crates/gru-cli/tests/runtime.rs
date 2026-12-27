//! End-to-end runtime and CLI tests using temporary git repositories and the
//! deterministic fake backend (never a live model CLI).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use gru_backend::{BackendSessionMode, FakeBackend, FakeResponse};
use gru_cli::runtime::{
    BackendFactory, BackendPreparation, FakeBackendFactory, LiveBackendFactory, PreparedBackend,
    RunOptions, RuntimeError, SharedFakeBackend, dry_run, execute_resume, execute_run, inspect_run,
    load_manifest, replay_run,
};
use gru_core::{AttemptCompleted, AttemptFailure, Event, RunFailure, RunState, Usage};
use gru_isolation::{AUTH_ENV_VARS, PLATFORM_ENV_VARS, ToolPolicy, is_git_worktree_root};
use gru_journal::{Journal, JournalRecord};
use gru_spec::load::{
    default_task_paths, load_task_catalog, load_workflow_file, verify_workflow_tasks,
};
use serde_json::{Value, json};

struct TempProject {
    root: PathBuf,
    repo: PathBuf,
    workflow: PathBuf,
    input: PathBuf,
    specs: PathBuf,
    state: PathBuf,
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn git(cwd: &Path, args: &[&str]) -> Output {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("git must be available for runtime tests");
    assert!(
        output.status.success(),
        "git {args:?} failed in {}: {}\n{}",
        cwd.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn write_json(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

fn init_repo(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(
        &repo,
        &["config", "user.email", "gru-tests@example.invalid"],
    );
    git(&repo, &["config", "user.name", "Gru Tests"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("README.md"), "initial\n").unwrap();
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-q", "-m", "initial"]);
    repo
}

impl TempProject {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "gru-cli-{label}-{}-{}",
            std::process::id(),
            next_id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let repo = init_repo(&root);
        let specs = root.join("specs");
        fs::create_dir_all(specs.join("workflows")).unwrap();
        fs::create_dir_all(specs.join("tasks")).unwrap();
        fs::create_dir_all(specs.join("prompts")).unwrap();
        Self {
            workflow: specs.join("workflows").join("main.json"),
            input: root.join("inputs.json"),
            specs,
            state: root.join("state"),
            repo,
            root,
        }
    }

    fn state_dir(&self) -> &Path {
        &self.state
    }

    fn run_options(&self, run_id: &str) -> RunOptions {
        RunOptions {
            workflow_path: self.workflow.clone(),
            input_path: self.input.clone(),
            task_paths: Vec::new(),
            repo: self.repo.clone(),
            base: "HEAD".to_owned(),
            state_dir: Some(self.state.clone()),
            run_id: Some(run_id.to_owned()),
            allow_dirty: false,
        }
    }

    fn write_prompt(&self, file_name: &str, content: &str) {
        fs::write(self.specs.join("prompts").join(file_name), content).unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn write_task(&self, task: &TaskSpec) {
        self.write_prompt(&format!("{}.md", task.name), &task.prompt);
        let prompt_path = format!("../prompts/{}.md", task.name);
        let system_path = task.system_prompt.as_ref().map(|system| {
            let file_name = format!("{}.system.md", task.name);
            self.write_prompt(&file_name, system);
            format!("../prompts/{file_name}")
        });
        let mut value = json!({
            "apiVersion": "gru/v1",
            "kind": "Task",
            "name": task.name,
            "description": "runtime test task",
            "backend": "claude",
            "prompt": prompt_path,
            "tools": {
                "allow": task.allow,
                "deny": task.deny,
            },
            "inputSchema": task.input_schema,
            "outputSchema": task.output_schema,
            "limits": {
                "timeoutSeconds": task.timeout_seconds,
                "maxBudgetUsd": task.max_budget_usd,
            },
            "retry": {
                "max": task.retry_max,
                "on": ["schema_invalid"],
            },
        });
        if let Some(path) = system_path {
            value["systemPrompt"] = Value::String(path);
        }
        write_json(
            &self.specs.join("tasks").join(format!("{}.json", task.name)),
            &value,
        );
    }

    fn write_workflow(
        &self,
        steps: Value,
        outputs: Value,
        inputs_schema: Value,
        inputs: Value,
        max_run_budget_usd: f64,
    ) {
        let workflow = json!({
            "apiVersion": "gru/v1",
            "kind": "Workflow",
            "name": "runtime-test",
            "description": "runtime integration test workflow",
            "inputs": inputs_schema,
            "steps": steps,
            "outputs": outputs,
            "limits": {
                "maxRunBudgetUsd": max_run_budget_usd,
                "maxConcurrency": 2,
            },
        });
        write_json(&self.workflow, &workflow);
        write_json(&self.input, &inputs);
    }
}

struct TaskSpec {
    name: String,
    prompt: String,
    system_prompt: Option<String>,
    allow: Vec<String>,
    deny: Vec<String>,
    input_schema: Value,
    output_schema: Value,
    timeout_seconds: u64,
    max_budget_usd: f64,
    retry_max: u32,
}

impl TaskSpec {
    fn simple(name: &str, output_schema: Value) -> Self {
        Self {
            name: name.to_owned(),
            prompt: format!("Execute {name}."),
            system_prompt: None,
            allow: vec!["Read".to_owned()],
            deny: Vec::new(),
            input_schema: json!({"type": "object"}),
            output_schema,
            timeout_seconds: 30,
            max_budget_usd: 1.0,
            retry_max: 0,
        }
    }
}

fn value_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["value"],
        "properties": {"value": {"type": "integer"}},
    })
}

fn fixture(structured: Value, session: Option<&str>, usage: Option<(u64, u64, f64)>) -> String {
    let mut lines = Vec::new();
    if let Some(session) = session {
        lines.push(json!({
            "type": "session_started",
            "sessionId": session,
            "backend": "fake",
            "flagsHash": "fake-flags-v1",
        }));
    }
    if let Some((input, output, cost)) = usage {
        lines.push(json!({
            "type": "usage",
            "inputTokens": input,
            "outputTokens": output,
            "costUsd": cost,
        }));
    }
    lines.push(json!({"type": "completed", "structured": structured}));
    let mut text = String::new();
    for line in lines {
        text.push_str(&line.to_string());
        text.push('\n');
    }
    text
}

fn simple_workflow(project: &TempProject) {
    project.write_task(&TaskSpec::simple("work", value_schema()));
    project.write_workflow(
        json!([{"id": "work", "task": "work", "inputs": {}}]),
        json!({"result": "${{ steps.work.output.value }}"}),
        json!({"type": "object"}),
        json!({}),
        5.0,
    );
}

struct Capture {
    step_id: String,
    attempt: u32,
    inputs: Value,
    worktree: PathBuf,
    scratch_home: PathBuf,
    env: BTreeMap<String, String>,
    policy: ToolPolicy,
    prompt: String,
    system_prompt: Option<String>,
}

struct CapturingFactory {
    fake: Arc<Mutex<FakeBackend>>,
    captures: Arc<Mutex<Vec<Capture>>>,
}

impl BackendFactory for CapturingFactory {
    fn prepare(
        &mut self,
        context: &BackendPreparation<'_>,
    ) -> Result<PreparedBackend, RuntimeError> {
        self.captures.lock().unwrap().push(Capture {
            step_id: context.step_id.to_owned(),
            attempt: context.attempt,
            inputs: context.inputs.clone(),
            worktree: context.worktree.to_path_buf(),
            scratch_home: context.scratch_home.to_path_buf(),
            env: context.env.clone(),
            policy: context.policy.clone(),
            prompt: context.prompt.to_owned(),
            system_prompt: context.system_prompt.map(str::to_owned),
        });
        Ok(PreparedBackend {
            backend: Box::new(SharedFakeBackend(Arc::clone(&self.fake))),
            flags_hash: "fake-flags-v1".to_owned(),
        })
    }
}

struct FailingFactory;

impl BackendFactory for FailingFactory {
    fn prepare(
        &mut self,
        _context: &BackendPreparation<'_>,
    ) -> Result<PreparedBackend, RuntimeError> {
        Err(RuntimeError::VersionProbe {
            program: "simulated-crash".to_owned(),
            message: "simulated crash before spawning backend".to_owned(),
        })
    }
}

fn journal_record_kinds(run_dir: &Path) -> Vec<&'static str> {
    let journal = Journal::open(run_dir).unwrap();
    journal
        .records()
        .iter()
        .map(|record| match record {
            JournalRecord::RunStarted { .. } => "run_started",
            JournalRecord::Decision { .. } => "decision",
            JournalRecord::EngineEvent { .. } => "engine_event",
            JournalRecord::CancelRequested => "cancel_requested",
            JournalRecord::RawBackendEvent { .. } => "raw_backend_event",
            JournalRecord::CacheHit { .. } => "cache_hit",
            JournalRecord::RunFinished { .. } => "run_finished",
        })
        .collect()
}

#[test]
fn run_success_persists_manifest_journal_outputs_and_cache() {
    let project = TempProject::new("success");
    simple_workflow(&project);
    let (factory, fake) = FakeBackendFactory::new(FakeBackend::with_responses(
        "fake",
        "0.1",
        [FakeResponse::Fixture(fixture(
            json!({"value": 42}),
            Some("sess-work"),
            Some((100, 20, 0.125)),
        ))],
    ));
    let report = execute_run(&project.run_options("run-success"), Box::new(factory)).unwrap();
    assert_eq!(report.run_id, "run-success");
    assert!(matches!(report.snapshot.state, RunState::Succeeded));
    assert_eq!(report.snapshot.outputs, Some(json!({"result": 42})));
    assert_eq!(report.snapshot.spent_usd, 0.125);
    assert!(report.snapshot.active_attempts.is_empty());
    assert!(report.journal_records > 5);
    assert!(report.run_dir.ends_with("runs/run-success"));

    let manifest = load_manifest(&report.run_dir).unwrap();
    assert_eq!(manifest.run_id, "run-success");
    assert_eq!(manifest.base_commit.len(), 40);
    assert!(manifest.tasks.contains_key("work"));
    assert_eq!(manifest.inputs, json!({}));

    let records = journal_record_kinds(&report.run_dir);
    assert_eq!(records.first(), Some(&"run_started"));
    assert_eq!(records.last(), Some(&"run_finished"));
    assert!(records.contains(&"decision"));
    assert!(records.contains(&"raw_backend_event"));
    assert!(records.contains(&"engine_event"));

    let backend = fake.lock().unwrap();
    assert_eq!(backend.calls().len(), 1);
    let call = &backend.calls()[0];
    assert_eq!(call.step_id, "work");
    assert_eq!(call.task, "work");
    assert_eq!(call.attempt, 1);
    assert_eq!(call.mode, BackendSessionMode::Fresh);
    assert_eq!(call.inputs, json!({}));
    assert_eq!(call.timeout_seconds, 30);
    assert_eq!(call.max_budget_usd, 1.0);

    // A valid successful output is stored in the content-addressed cache.
    let cache_dir = project.state_dir().join("cache");
    let entries: Vec<_> = fs::read_dir(&cache_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    assert_eq!(entries.len(), 1);

    // The step runs in a dedicated worktree branch; the main checkout is clean.
    let worktree = report.run_dir.join("worktrees").join("work");
    assert!(is_git_worktree_root(&worktree));
    assert!(worktree.join("README.md").is_file());
    assert!(!project.repo.join("unexpected").exists());
    let status = git(&project.repo, &["status", "--porcelain=v1"]);
    assert!(String::from_utf8_lossy(&status.stdout).trim().is_empty());
    let branch = git(
        &project.repo,
        &["rev-parse", "--verify", "refs/heads/gru/run-success/work"],
    );
    assert!(branch.status.success());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let journal_mode = fs::metadata(report.run_dir.join("journal.jsonl"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let manifest_mode = fs::metadata(report.run_dir.join("run.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(journal_mode, 0o600);
        assert_eq!(manifest_mode, 0o600);
    }

    // A finished run can be inspected and replayed offline without a backend.
    let inspection = inspect_run("run-success", Some(project.state_dir())).unwrap();
    assert!(inspection.finished);
    assert!(!inspection.pending_decision);
    assert!(inspection.succeeded());
    assert_eq!(inspection.journal_records, report.journal_records);
    assert_eq!(inspection.attempts.len(), 1);
    assert_eq!(inspection.attempts[0].status, "completed");
    assert_eq!(
        inspection.attempts[0].detail.as_deref(),
        Some("costUsd=0.125 estimated=false")
    );
    let replay = replay_run("run-success", Some(project.state_dir())).unwrap();
    assert_eq!(replay.snapshot, inspection.snapshot);
    assert_eq!(replay.decisions_checked, inspection.decisions_checked);

    // Resuming an already finished run is a no-op and does not call the backend.
    let (resume_factory, resume_fake) = FakeBackendFactory::new(FakeBackend::new("fake", "0.1"));
    let resumed = execute_resume(
        "run-success",
        Some(project.state_dir()),
        Box::new(resume_factory),
    )
    .unwrap();
    assert_eq!(resumed.snapshot, report.snapshot);
    assert_eq!(resumed.journal_records, report.journal_records);
    assert!(resume_fake.lock().unwrap().calls().is_empty());
}

#[test]
fn cache_hit_reuses_attempt_without_calling_backend() {
    let project = TempProject::new("cache");
    simple_workflow(&project);
    let response = FakeResponse::Fixture(fixture(
        json!({"value": 7}),
        Some("sess-cache"),
        Some((50, 10, 0.01)),
    ));
    let (factory, _) = FakeBackendFactory::new(FakeBackend::with_responses(
        "fake",
        "0.1",
        [response.clone()],
    ));
    let first = execute_run(&project.run_options("run-cache-1"), Box::new(factory)).unwrap();
    assert!(matches!(first.snapshot.state, RunState::Succeeded));

    let (factory, fake) = FakeBackendFactory::new(FakeBackend::with_responses("fake", "0.1", []));
    let second = execute_run(&project.run_options("run-cache-2"), Box::new(factory)).unwrap();
    assert!(matches!(second.snapshot.state, RunState::Succeeded));
    assert_eq!(second.snapshot.outputs, Some(json!({"result": 7})));
    assert_eq!(second.snapshot.spent_usd, 0.0);
    assert!(fake.lock().unwrap().calls().is_empty());

    let records = journal_record_kinds(&second.run_dir);
    assert!(records.contains(&"cache_hit"));
    assert!(!records.contains(&"raw_backend_event"));
    let inspection = inspect_run("run-cache-2", Some(project.state_dir())).unwrap();
    assert_eq!(inspection.cache_hits, 1);
    assert_eq!(inspection.attempts[0].status, "completed");
}

#[test]
fn schema_invalid_retry_resumes_same_session_with_feedback() {
    let project = TempProject::new("retry");
    let mut task = TaskSpec::simple("work", value_schema());
    task.retry_max = 1;
    project.write_task(&task);
    project.write_workflow(
        json!([{"id": "work", "task": "work", "inputs": {}}]),
        json!({"result": "${{ steps.work.output.value }}"}),
        json!({"type": "object"}),
        json!({}),
        5.0,
    );
    let (factory, fake) = FakeBackendFactory::new(FakeBackend::with_responses(
        "fake",
        "0.1",
        [
            FakeResponse::Fixture(fixture(
                json!({"value": "not-an-integer"}),
                Some("sess-retry"),
                Some((20, 5, 0.01)),
            )),
            FakeResponse::Fixture(fixture(json!({"value": 9}), None, Some((30, 8, 0.02)))),
        ],
    ));
    let report = execute_run(&project.run_options("run-retry"), Box::new(factory)).unwrap();
    assert!(matches!(report.snapshot.state, RunState::Succeeded));
    assert_eq!(report.snapshot.outputs, Some(json!({"result": 9})));
    // Usage is cumulative per attempt and retained across retries.
    assert_eq!(report.snapshot.spent_usd, 0.03);
    let calls = fake.lock().unwrap().calls().to_vec();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].attempt, 1);
    assert_eq!(calls[0].mode, BackendSessionMode::Fresh);
    assert_eq!(calls[1].attempt, 2);
    match &calls[1].mode {
        BackendSessionMode::Resume {
            session_id,
            feedback,
        } => {
            assert_eq!(session_id, "sess-retry");
            assert!(feedback.contains("value"), "feedback was: {feedback}");
        }
        other => panic!("expected resume mode, got {other:?}"),
    }

    // Only the second, schema-valid attempt is cached.
    let cache_dir = project.state_dir().join("cache");
    let entries = fs::read_dir(&cache_dir).unwrap().count();
    assert_eq!(entries, 1);
    let inspection = inspect_run("run-retry", Some(project.state_dir())).unwrap();
    assert_eq!(inspection.attempts.len(), 2);
    assert_eq!(inspection.attempts[0].status, "completed");
    assert_eq!(inspection.attempts[1].status, "completed");
    assert_ne!(inspection.attempts[0].detail, inspection.attempts[1].detail);
    assert!(journal_record_kinds(&report.run_dir).contains(&"run_finished"));
}

#[test]
fn schema_invalid_without_retry_fails_and_is_not_cached() {
    let project = TempProject::new("schema-fail");
    simple_workflow(&project);
    let (factory, _) = FakeBackendFactory::new(FakeBackend::with_responses(
        "fake",
        "0.1",
        [FakeResponse::Fixture(fixture(
            json!({"value": "bad"}),
            Some("sess-bad"),
            Some((10, 2, 0.01)),
        ))],
    ));
    let report = execute_run(&project.run_options("run-schema-fail"), Box::new(factory)).unwrap();
    match &report.snapshot.state {
        RunState::Failed {
            reason:
                RunFailure::SchemaInvalid {
                    step_id,
                    attempts,
                    errors,
                },
        } => {
            assert_eq!(step_id, "work");
            assert_eq!(*attempts, 1);
            assert!(!errors.is_empty());
        }
        other => panic!("unexpected state: {other:?}"),
    }
    assert_eq!(report.snapshot.spent_usd, 0.01);
    assert!(!project.state_dir().join("cache").exists());
    let inspection = inspect_run("run-schema-fail", Some(project.state_dir())).unwrap();
    assert!(inspection.finished);
    assert!(!inspection.succeeded());
    assert_eq!(inspection.attempts[0].status, "completed");
}

#[test]
fn backend_failure_maps_timeout_and_redacts_error_messages() {
    let project = TempProject::new("failure");
    simple_workflow(&project);
    let (factory, _) = FakeBackendFactory::new(FakeBackend::with_responses(
        "fake",
        "0.1",
        [FakeResponse::Timeout],
    ));
    let timeout = execute_run(&project.run_options("run-timeout"), Box::new(factory)).unwrap();
    assert!(matches!(
        &timeout.snapshot.state,
        RunState::Failed {
            reason: RunFailure::AttemptFailed {
                failure: AttemptFailure::Timeout,
                ..
            }
        }
    ));
    assert!(journal_record_kinds(&timeout.run_dir).contains(&"run_finished"));

    let (factory, _) = FakeBackendFactory::new(FakeBackend::with_responses(
        "fake",
        "0.1",
        [FakeResponse::NonZeroExit {
            code: 3,
            message: "failed with sk-ant-secret-token-123456".to_owned(),
        }],
    ));
    let failed = execute_run(&project.run_options("run-nonzero"), Box::new(factory)).unwrap();
    let RunState::Failed {
        reason: RunFailure::AttemptFailed { failure, .. },
    } = &failed.snapshot.state
    else {
        panic!("expected attempt failure, got {:?}", failed.snapshot.state);
    };
    match failure {
        AttemptFailure::Backend { message } => {
            assert!(message.contains("exited with status 3"));
            assert!(message.contains("[REDACTED]"));
            assert!(!message.contains("secret-token"));
        }
        other => panic!("unexpected failure: {other:?}"),
    }
    let inspection = inspect_run("run-nonzero", Some(project.state_dir())).unwrap();
    assert!(inspection.finished);
    assert_eq!(inspection.attempts[0].status, "failed");
}

#[test]
fn streaming_usage_budget_overruns_cancel_attempt_and_finish_terminal() {
    for (label, task_budget, run_budget, expected) in
        [("attempt", 0.5, 10.0, "attempt"), ("run", 10.0, 0.5, "run")]
    {
        let project = TempProject::new(&format!("budget-{label}"));
        let mut task = TaskSpec::simple("work", value_schema());
        task.max_budget_usd = task_budget;
        project.write_task(&task);
        project.write_workflow(
            json!([{"id": "work", "task": "work", "inputs": {}}]),
            json!({"result": "${{ steps.work.output.value }}"}),
            json!({"type": "object"}),
            json!({}),
            run_budget,
        );
        let (factory, _) = FakeBackendFactory::new(FakeBackend::with_responses(
            "fake",
            "0.1",
            [FakeResponse::Fixture(fixture(
                json!({"value": 1}),
                Some("sess-budget"),
                Some((100, 50, 0.75)),
            ))],
        ));
        let run_id = format!("run-budget-{label}");
        let report = execute_run(&project.run_options(&run_id), Box::new(factory)).unwrap();
        assert_eq!(report.snapshot.spent_usd, 0.75);
        match (&report.snapshot.state, expected) {
            (
                RunState::Failed {
                    reason:
                        RunFailure::AttemptBudgetExceeded {
                            step_id,
                            attempt,
                            limit_usd,
                            spent_usd,
                        },
                },
                "attempt",
            ) => {
                assert_eq!(step_id, "work");
                assert_eq!(*attempt, 1);
                assert_eq!(*limit_usd, 0.5);
                assert_eq!(*spent_usd, 0.75);
            }
            (
                RunState::Failed {
                    reason:
                        RunFailure::RunBudgetExceeded {
                            limit_usd,
                            spent_usd,
                        },
                },
                "run",
            ) => {
                assert_eq!(*limit_usd, 0.5);
                assert_eq!(*spent_usd, 0.75);
            }
            (state, _) => panic!("unexpected state for {label}: {state:?}"),
        }
        assert!(!project.state_dir().join("cache").exists());
        let inspection = inspect_run(&run_id, Some(project.state_dir())).unwrap();
        assert!(inspection.finished);
        assert!(!inspection.succeeded());
        assert_eq!(inspection.attempts.len(), 1);
        assert!(inspection.snapshot.outputs.is_none());
        let replay = replay_run(&run_id, Some(project.state_dir())).unwrap();
        assert_eq!(replay.snapshot, report.snapshot);
    }
}

#[test]
fn preparation_uses_isolated_worktree_scratch_home_environment_and_policy() {
    let project = TempProject::new("isolation");
    let mut task = TaskSpec::simple("work", value_schema());
    task.prompt = "Work on ${{ inputs.ticket }}".to_owned();
    task.system_prompt = Some("System for ${{ inputs.ticket }}".to_owned());
    task.allow = vec![
        "Read".to_owned(),
        "Bash(cargo *)".to_owned(),
        "WebFetch".to_owned(),
    ];
    task.deny = vec!["Bash(rm *)".to_owned()];
    task.input_schema = json!({
        "type": "object",
        "required": ["ticket"],
        "properties": {"ticket": {"type": "string"}},
    });
    project.write_task(&task);
    project.write_workflow(
        json!([{
            "id": "work",
            "task": "work",
            "inputs": {"ticket": "${{ inputs.ticket }}"},
        }]),
        json!({"result": "${{ steps.work.output.value }}"}),
        json!({
            "type": "object",
            "required": ["ticket"],
            "properties": {"ticket": {"type": "string"}},
        }),
        json!({"ticket": "T-1"}),
        5.0,
    );
    let shared = Arc::new(Mutex::new(FakeBackend::with_responses(
        "fake",
        "0.1",
        [FakeResponse::Fixture(fixture(
            json!({"value": 5}),
            Some("sess-isolation"),
            Some((1, 1, 0.0)),
        ))],
    )));
    let captures = Arc::new(Mutex::new(Vec::new()));
    let factory = CapturingFactory {
        fake: Arc::clone(&shared),
        captures: Arc::clone(&captures),
    };
    let report = execute_run(&project.run_options("run-isolation"), Box::new(factory)).unwrap();
    assert!(matches!(report.snapshot.state, RunState::Succeeded));
    let captures = captures.lock().unwrap();
    assert_eq!(captures.len(), 1);
    let capture = &captures[0];
    assert_eq!(capture.step_id, "work");
    assert_eq!(capture.attempt, 1);
    assert_eq!(capture.inputs, json!({"ticket": "T-1"}));
    assert_eq!(capture.prompt, "Work on T-1");
    assert_eq!(capture.system_prompt.as_deref(), Some("System for T-1"));
    assert_eq!(
        capture.worktree,
        fs::canonicalize(report.run_dir.join("worktrees").join("work")).unwrap()
    );
    assert!(is_git_worktree_root(&capture.worktree));
    assert!(capture.scratch_home.is_dir());
    assert!(capture.scratch_home.starts_with(&report.run_dir));
    assert_eq!(
        capture.env.get("HOME").map(String::as_str),
        Some(capture.scratch_home.to_string_lossy().as_ref())
    );
    assert_eq!(
        capture.env.get("USERPROFILE").map(String::as_str),
        Some(capture.scratch_home.to_string_lossy().as_ref())
    );
    assert!(capture.env.contains_key("TMPDIR"));
    assert!(capture.env.contains_key("GIT_TERMINAL_PROMPT"));
    let allowed_keys: Vec<&str> = PLATFORM_ENV_VARS
        .iter()
        .chain(AUTH_ENV_VARS.iter())
        .copied()
        .collect();
    for key in capture.env.keys() {
        let is_scratch_key = matches!(
            key.as_str(),
            "HOME"
                | "USERPROFILE"
                | "XDG_CONFIG_HOME"
                | "XDG_CACHE_HOME"
                | "XDG_DATA_HOME"
                | "XDG_STATE_HOME"
                | "APPDATA"
                | "LOCALAPPDATA"
                | "TMPDIR"
                | "TEMP"
                | "TMP"
                | "CLAUDE_CONFIG_DIR"
                | "OPENCODE_CONFIG_DIR"
                | "GIT_CONFIG_NOSYSTEM"
                | "GIT_TERMINAL_PROMPT"
        );
        assert!(
            is_scratch_key || allowed_keys.contains(&key.as_str()),
            "unexpected environment key {key}"
        );
    }
    assert!(capture.policy.is_allowed_call("Read"));
    assert!(capture.policy.is_allowed_call("Bash(cargo test)"));
    assert!(!capture.policy.is_allowed_call("Bash(rm -rf .)"));
    assert!(!capture.policy.is_allowed_call("WebFetch"));
    assert!(
        !capture
            .policy
            .effective_allowed()
            .contains(&"WebFetch".to_owned())
    );
    assert!(capture.policy.is_denied_call("WebSearch"));
}

#[test]
fn dry_run_validates_renders_pins_base_and_creates_no_state() {
    let project = TempProject::new("dry-run");
    let mut task = TaskSpec::simple("work", value_schema());
    task.prompt = "Ticket ${{ inputs.ticket }}".to_owned();
    task.input_schema = json!({
        "type": "object",
        "required": ["ticket"],
        "properties": {"ticket": {"type": "string"}},
    });
    project.write_task(&task);
    project.write_workflow(
        json!([{
            "id": "work",
            "task": "work",
            "inputs": {"ticket": "${{ inputs.ticket }}"},
        }]),
        json!({"result": "${{ steps.work.output.value }}"}),
        json!({
            "type": "object",
            "required": ["ticket"],
            "properties": {"ticket": {"type": "string"}},
        }),
        json!({"ticket": "T-2"}),
        5.0,
    );
    let report = dry_run(&project.run_options("unused")).unwrap();
    let head = git(&project.repo, &["rev-parse", "HEAD"]);
    let head = String::from_utf8_lossy(&head.stdout).trim().to_owned();
    assert_eq!(report.workflow, "runtime-test");
    assert_eq!(report.base_commit, head);
    assert_eq!(report.starts.len(), 1);
    assert_eq!(report.starts[0].step_id, "work");
    assert_eq!(report.starts[0].inputs, json!({"ticket": "T-2"}));
    assert!(!project.state_dir().exists());

    // The loaders resolve default task paths and reject invalid documents.
    let workflow = load_workflow_file(&project.workflow).unwrap();
    let paths = default_task_paths(&project.workflow);
    assert_eq!(paths, vec![project.specs.join("tasks")]);
    let catalog = load_task_catalog(&paths).unwrap();
    verify_workflow_tasks(&workflow, &catalog).unwrap();
    assert!(catalog.contains_key("work"));

    // Dirty main checkout is rejected unless explicitly allowed.
    fs::write(project.repo.join("dirty.txt"), "dirty").unwrap();
    let error = dry_run(&project.run_options("unused")).unwrap_err();
    assert!(matches!(error, RuntimeError::Isolation(_)));
    let mut options = project.run_options("unused");
    options.allow_dirty = true;
    assert!(dry_run(&options).is_ok());
}

#[test]
fn resume_restarts_attempt_after_crash_before_backend_spawn() {
    let project = TempProject::new("resume-crash");
    simple_workflow(&project);
    let error = execute_run(
        &project.run_options("run-resume-crash"),
        Box::new(FailingFactory),
    )
    .unwrap_err();
    assert!(matches!(error, RuntimeError::VersionProbe { .. }));

    // The committed start decision and partial run directory survive.
    let run_dir = gru_cli::runtime::run_directory(project.state_dir(), "run-resume-crash");
    assert!(load_manifest(&run_dir).is_ok());
    let before = inspect_run("run-resume-crash", Some(project.state_dir())).unwrap();
    assert!(!before.finished);
    assert!(!before.pending_decision);
    assert!(!before.succeeded());
    assert_eq!(before.snapshot.active_attempts.len(), 1);

    // Starting the same run id again is rejected rather than overwriting state.
    let (dup_factory, _) = FakeBackendFactory::new(FakeBackend::new("fake", "0.1"));
    let duplicate = execute_run(
        &project.run_options("run-resume-crash"),
        Box::new(dup_factory),
    )
    .unwrap_err();
    assert!(matches!(duplicate, RuntimeError::RunExists { .. }));

    let (factory, fake) = FakeBackendFactory::new(FakeBackend::with_responses(
        "fake",
        "0.1",
        [FakeResponse::Fixture(fixture(
            json!({"value": 11}),
            Some("sess-resumed"),
            Some((10, 3, 0.02)),
        ))],
    ));
    let report = execute_resume(
        "run-resume-crash",
        Some(project.state_dir()),
        Box::new(factory),
    )
    .unwrap();
    assert!(matches!(report.snapshot.state, RunState::Succeeded));
    assert_eq!(report.snapshot.outputs, Some(json!({"result": 11})));
    let calls = fake.lock().unwrap().calls().to_vec();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].step_id, "work");
    assert_eq!(calls[0].attempt, 1);
    assert_eq!(calls[0].mode, BackendSessionMode::Fresh);
    let after = inspect_run("run-resume-crash", Some(project.state_dir())).unwrap();
    assert!(after.finished);
    assert!(after.succeeded());
}

#[test]
fn resume_commits_pending_decision_and_runs_remaining_stage() {
    let project = TempProject::new("resume-pending");
    let mut first = TaskSpec::simple("first", value_schema());
    first.retry_max = 0;
    let second = TaskSpec::simple("second", value_schema());
    project.write_task(&first);
    project.write_task(&second);
    project.write_workflow(
        json!([
            {"id": "first", "task": "first", "inputs": {}},
            {
                "id": "second",
                "task": "second",
                "inputs": {"value": "${{ steps.first.output.value }}"},
            },
        ]),
        json!({"result": "${{ steps.second.output.value }}"}),
        json!({"type": "object"}),
        json!({}),
        5.0,
    );
    let error = execute_run(
        &project.run_options("run-pending"),
        Box::new(FailingFactory),
    )
    .unwrap_err();
    assert!(matches!(error, RuntimeError::VersionProbe { .. }));

    // Simulate a crash after an engine event was appended but before its
    // decision was committed.
    let run_dir = gru_cli::runtime::run_directory(project.state_dir(), "run-pending");
    {
        let mut journal = Journal::open(&run_dir).unwrap();
        journal
            .append(JournalRecord::EngineEvent {
                event: Event::AttemptCompleted(AttemptCompleted {
                    step_id: "first".to_owned(),
                    attempt: 1,
                    output: json!({"value": 1}),
                    usage: Usage::new(10, 2, 0.01),
                }),
            })
            .unwrap();
    }
    let pending = inspect_run("run-pending", Some(project.state_dir())).unwrap();
    assert!(!pending.finished);
    assert!(pending.pending_decision);
    assert_eq!(pending.pending_commands.len(), 1);
    assert!(matches!(
        &pending.pending_commands[0],
        gru_core::Command::StartAttempt(start) if start.step_id == "second"
    ));
    assert_eq!(pending.snapshot.spent_usd, 0.01);
    assert_eq!(pending.snapshot.active_attempts.len(), 1);

    let (factory, fake) = FakeBackendFactory::new(FakeBackend::with_responses(
        "fake",
        "0.1",
        [FakeResponse::Fixture(fixture(
            json!({"value": 2}),
            Some("sess-second"),
            Some((20, 4, 0.02)),
        ))],
    ));
    let report =
        execute_resume("run-pending", Some(project.state_dir()), Box::new(factory)).unwrap();
    assert!(matches!(report.snapshot.state, RunState::Succeeded));
    assert_eq!(report.snapshot.outputs, Some(json!({"result": 2})));
    assert_eq!(report.snapshot.spent_usd, 0.03);
    let calls = fake.lock().unwrap().calls().to_vec();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].step_id, "second");
    assert_eq!(calls[0].inputs, json!({"value": 1}));
    let after = inspect_run("run-pending", Some(project.state_dir())).unwrap();
    assert!(after.finished);
    assert!(!after.pending_decision);
    assert!(after.succeeded());
}

#[test]
fn parallel_stage_runs_deterministically_and_cancels_sibling_on_failure() {
    let project = TempProject::new("parallel");
    project.write_task(&TaskSpec::simple("left", value_schema()));
    project.write_task(&TaskSpec::simple("right", value_schema()));
    project.write_workflow(
        json!([{
            "id": "both",
            "parallel": [
                {"id": "l", "steps": [{"id": "left", "task": "left", "inputs": {}}]},
                {"id": "r", "steps": [{"id": "right", "task": "right", "inputs": {}}]},
            ],
        }]),
        json!({
            "left": "${{ steps.left.output.value }}",
            "right": "${{ steps.right.output.value }}",
        }),
        json!({"type": "object"}),
        json!({}),
        5.0,
    );
    let (factory, fake) = FakeBackendFactory::new(FakeBackend::with_responses(
        "fake",
        "0.1",
        [
            FakeResponse::Fixture(fixture(
                json!({"value": 1}),
                Some("sess-left"),
                Some((10, 2, 0.01)),
            )),
            FakeResponse::Fixture(fixture(
                json!({"value": 2}),
                Some("sess-right"),
                Some((10, 2, 0.01)),
            )),
        ],
    ));
    let report = execute_run(&project.run_options("run-parallel"), Box::new(factory)).unwrap();
    assert!(matches!(report.snapshot.state, RunState::Succeeded));
    assert_eq!(
        report.snapshot.outputs,
        Some(json!({"left": 1, "right": 2}))
    );
    let calls = fake.lock().unwrap().calls().to_vec();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].step_id, "left");
    assert_eq!(calls[1].step_id, "right");

    // Failure of the first branch cancels the sibling before it is spawned.
    // Use a fresh project so the successful run's cache cannot satisfy it.
    let failing_project = TempProject::new("parallel-fail");
    failing_project.write_task(&TaskSpec::simple("left", value_schema()));
    failing_project.write_task(&TaskSpec::simple("right", value_schema()));
    failing_project.write_workflow(
        json!([{
            "id": "both",
            "parallel": [
                {"id": "l", "steps": [{"id": "left", "task": "left", "inputs": {}}]},
                {"id": "r", "steps": [{"id": "right", "task": "right", "inputs": {}}]},
            ],
        }]),
        json!({
            "left": "${{ steps.left.output.value }}",
            "right": "${{ steps.right.output.value }}",
        }),
        json!({"type": "object"}),
        json!({}),
        5.0,
    );
    let (factory, fake) = FakeBackendFactory::new(FakeBackend::with_responses(
        "fake",
        "0.1",
        [FakeResponse::Fixture(fixture(
            json!({"value": "invalid"}),
            Some("sess-left"),
            Some((10, 2, 0.01)),
        ))],
    ));
    let failed = execute_run(
        &failing_project.run_options("run-parallel-fail"),
        Box::new(factory),
    )
    .unwrap();
    match &failed.snapshot.state {
        RunState::Failed {
            reason: RunFailure::SchemaInvalid { step_id, .. },
        } => assert_eq!(step_id, "left"),
        other => panic!("unexpected state: {other:?}"),
    }
    let calls = fake.lock().unwrap().calls().to_vec();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].step_id, "left");
    let records = journal_record_kinds(&failed.run_dir);
    assert!(records.contains(&"run_finished"));
}

#[test]
fn validation_errors_and_missing_runs_are_reported_without_spawning() {
    let project = TempProject::new("errors");
    simple_workflow(&project);
    let mut options = project.run_options("run-bad-id");
    options.run_id = Some("../escape".to_owned());
    let (factory, _) = FakeBackendFactory::new(FakeBackend::new("fake", "0.1"));
    let error = execute_run(&options, Box::new(factory)).unwrap_err();
    assert!(matches!(error, RuntimeError::Journal(_)));

    // Invalid inputs fail before creating the run directory.
    write_json(&project.input, &json!([1, 2, 3]));
    let (factory, _) = FakeBackendFactory::new(FakeBackend::new("fake", "0.1"));
    let error =
        execute_run(&project.run_options("run-invalid-input"), Box::new(factory)).unwrap_err();
    assert!(matches!(error, RuntimeError::Engine(_)));
    assert!(!gru_cli::runtime::run_directory(project.state_dir(), "run-invalid-input").exists());

    let missing_inspect = inspect_run("missing", Some(project.state_dir())).unwrap_err();
    assert!(matches!(missing_inspect, RuntimeError::RunNotFound { .. }));
    let missing_resume = execute_resume(
        "missing",
        Some(project.state_dir()),
        Box::new(FakeBackendFactory::new(FakeBackend::new("fake", "0.1")).0),
    )
    .unwrap_err();
    assert!(matches!(missing_resume, RuntimeError::RunNotFound { .. }));

    // The live factory reports OpenCode as unsupported and probes Claude via
    // the bounded process wrapper without ever launching a model session.
    let mut live = LiveBackendFactory::new(project.root.join("no-such-claude"));
    let task = gru_spec::Task {
        schema: None,
        api_version: "gru/v1".to_owned(),
        kind: "Task".to_owned(),
        name: "work".to_owned(),
        description: None,
        backend: gru_spec::Backend::Claude,
        model: None,
        prompt: "p".to_owned(),
        system_prompt: None,
        tools: Default::default(),
        input_schema: json!({"type": "object"}),
        output_schema: value_schema(),
        limits: gru_spec::TaskLimits {
            timeout_seconds: 1,
            max_budget_usd: 1.0,
        },
        retry: Default::default(),
    };
    let env = BTreeMap::new();
    let policy = ToolPolicy::default();
    let redactor = gru_isolation::Redactor::default();
    let input = json!({});
    let worktree = project.root.clone();
    let scratch = project.root.join("scratch");
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let prompt = String::from("p");
    let context = BackendPreparation {
        task: &task,
        step_id: "work",
        attempt: 1,
        inputs: &input,
        worktree: &worktree,
        scratch_home: &scratch,
        env: &env,
        policy: &policy,
        prompt: &prompt,
        system_prompt: None,
        redactor: &redactor,
        cancel: &cancel,
    };
    let probe = live.prepare(&context).err().expect("probe must fail");
    assert!(matches!(probe, RuntimeError::VersionProbe { .. }));
    let mut opencode_task = task.clone();
    opencode_task.backend = gru_spec::Backend::Opencode;
    let context = BackendPreparation {
        task: &opencode_task,
        ..context
    };
    let unsupported = live
        .prepare(&context)
        .err()
        .expect("opencode must be unsupported");
    assert!(matches!(unsupported, RuntimeError::UnsupportedBackend(_)));

    // Loader rejects non-task explicit files and directory scans ignore them.
    let bad_task = project.specs.join("tasks").join("not-a-task.json");
    write_json(&bad_task, &json!({"kind": "Workflow"}));
    let paths = vec![project.specs.join("tasks")];
    let catalog = load_task_catalog(&paths).unwrap();
    assert!(catalog.contains_key("work"));
    let error = load_task_catalog(&[bad_task]).unwrap_err();
    assert!(matches!(error, gru_spec::LoadError::UnexpectedKind { .. }));

    // Manifest version mismatches are rejected explicitly.
    let run_dir = project.root.join("manual-run");
    fs::create_dir_all(&run_dir).unwrap();
    let workflow = load_workflow_file(&project.workflow).unwrap();
    write_json(
        &run_dir.join("run.json"),
        &serde_json::to_value(gru_cli::runtime::RunManifest {
            version: 999,
            run_id: "manual".to_owned(),
            workflow,
            tasks: catalog,
            inputs: json!({}),
            base_commit: "0".repeat(40),
            repo: fs::canonicalize(&project.repo).unwrap(),
        })
        .unwrap(),
    );
    assert!(matches!(
        load_manifest(&run_dir).unwrap_err(),
        RuntimeError::Manifest { .. }
    ));
}

#[test]
fn streaming_usage_is_journaled_and_reconciled_once() {
    let project = TempProject::new("stream-usage");
    simple_workflow(&project);
    let mut fixture_text = String::new();
    for line in [
        json!({
            "type": "session_started",
            "sessionId": "sess-stream",
            "backend": "fake",
            "flagsHash": "fake-flags-v1",
        }),
        json!({
            "type": "usage",
            "inputTokens": 100,
            "outputTokens": 10,
            "costUsd": 0.05,
        }),
        json!({"type": "text_delta", "text": "working"}),
        json!({
            "type": "usage",
            "inputTokens": 200,
            "outputTokens": 25,
            "costUsd": 0.12,
        }),
        json!({"type": "completed", "structured": {"value": 4}}),
    ] {
        fixture_text.push_str(&line.to_string());
        fixture_text.push('\n');
    }
    let (factory, _) = FakeBackendFactory::new(FakeBackend::with_responses(
        "fake",
        "0.1",
        [FakeResponse::Fixture(fixture_text)],
    ));
    let report = execute_run(&project.run_options("run-stream-usage"), Box::new(factory)).unwrap();
    assert!(matches!(report.snapshot.state, RunState::Succeeded));
    assert_eq!(report.snapshot.outputs, Some(json!({"result": 4})));
    assert!((report.snapshot.spent_usd - 0.12).abs() < 1e-12);

    let journal = Journal::open(&report.run_dir).unwrap();
    let mut raw_events = 0usize;
    let mut usage_events = Vec::new();
    for record in journal.records() {
        match record {
            JournalRecord::RawBackendEvent { .. } => raw_events += 1,
            JournalRecord::EngineEvent {
                event: Event::UsageReported(reported),
            } => usage_events.push(reported.usage.clone()),
            _ => {}
        }
    }
    assert_eq!(raw_events, 5);
    assert_eq!(usage_events.len(), 2);
    assert!((usage_events[0].cost_usd - 0.05).abs() < 1e-12);
    assert!((usage_events[1].cost_usd - 0.12).abs() < 1e-12);

    let inspection = inspect_run("run-stream-usage", Some(project.state_dir())).unwrap();
    assert!(inspection.finished);
    assert!(inspection.succeeded());
    assert_eq!(inspection.raw_events, 5);
    assert_eq!(
        inspection.attempts[0].detail.as_deref(),
        Some("costUsd=0.12 estimated=false")
    );
    let replay = replay_run("run-stream-usage", Some(project.state_dir())).unwrap();
    assert_eq!(replay.snapshot, report.snapshot);
}

#[test]
fn cache_hit_after_in_flight_attempt_preserves_usage_baseline() {
    let project = TempProject::new("cache-baseline");
    simple_workflow(&project);
    // Populate the cache with a successful run of the same task/inputs/base.
    let (factory, _) = FakeBackendFactory::new(FakeBackend::with_responses(
        "fake",
        "0.1",
        [FakeResponse::Fixture(fixture(
            json!({"value": 21}),
            Some("sess-cache-source"),
            Some((10, 2, 0.9)),
        ))],
    ));
    let source = execute_run(&project.run_options("run-cache-source"), Box::new(factory)).unwrap();
    assert!(matches!(source.snapshot.state, RunState::Succeeded));

    // Start a second run whose backend fails to prepare, leaving an active
    // attempt and its committed StartAttempt in the journal.
    let error = execute_run(
        &project.run_options("run-cache-resume"),
        Box::new(FailingFactory),
    )
    .unwrap_err();
    assert!(matches!(error, RuntimeError::VersionProbe { .. }));

    // Simulate a crash after a streaming usage report was committed but before
    // the attempt completed.
    let run_dir = gru_cli::runtime::run_directory(project.state_dir(), "run-cache-resume");
    {
        let mut journal = Journal::open(&run_dir).unwrap();
        journal
            .append(JournalRecord::EngineEvent {
                event: Event::UsageReported(gru_core::UsageReported {
                    step_id: "work".to_owned(),
                    attempt: 1,
                    usage: Usage::new(10, 2, 0.25),
                }),
            })
            .unwrap();
        journal
            .append(JournalRecord::Decision { commands: vec![] })
            .unwrap();
    }

    let (factory, fake) = FakeBackendFactory::new(FakeBackend::new("fake", "0.1"));
    let report = execute_resume(
        "run-cache-resume",
        Some(project.state_dir()),
        Box::new(factory),
    )
    .unwrap();
    assert!(matches!(report.snapshot.state, RunState::Succeeded));
    assert_eq!(report.snapshot.outputs, Some(json!({"result": 21})));
    // Cache hits cost nothing new, but the already committed streaming usage
    // must remain accounted for.
    assert!((report.snapshot.spent_usd - 0.25).abs() < 1e-12);
    assert!(fake.lock().unwrap().calls().is_empty());
    let records = journal_record_kinds(&run_dir);
    assert!(records.contains(&"cache_hit"));
    let inspection = inspect_run("run-cache-resume", Some(project.state_dir())).unwrap();
    assert!(inspection.finished);
    assert_eq!(inspection.cache_hits, 1);
}

#[cfg(unix)]
#[test]
fn streaming_usage_budget_overrun_cancels_live_script_early() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    let project = TempProject::new("stream-budget");
    let mut task = TaskSpec::simple("work", value_schema());
    task.max_budget_usd = 0.1;
    project.write_task(&task);
    project.write_workflow(
        json!([{"id": "work", "task": "work", "inputs": {}}]),
        json!({"result": "${{ steps.work.output.value }}"}),
        json!({"type": "object"}),
        json!({}),
        5.0,
    );
    let script = project.root.join("budget-claude.sh");
    fs::write(
        &script,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "2.1.0 (Claude Code)"
  exit 0
fi
cat >/dev/null
printf '%s\n' '{"type":"system","subtype":"init","session_id":"sess-budget-live","model":"sonnet"}'
printf '%s\n' '{"type":"result","subtype":"success","session_id":"sess-budget-live","result":"{\"value\":1}","usage":{"input_tokens":10,"output_tokens":5},"total_cost_usd":0.5}'
sleep 10
"#,
    )
    .unwrap();
    let mut permissions = fs::metadata(&script).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&script, permissions).unwrap();

    let started = Instant::now();
    let report = execute_run(
        &project.run_options("run-live-budget"),
        Box::new(LiveBackendFactory::new(&script)),
    )
    .unwrap();
    assert!(started.elapsed().as_secs() < 5);
    match &report.snapshot.state {
        RunState::Failed {
            reason:
                RunFailure::AttemptBudgetExceeded {
                    step_id,
                    attempt,
                    limit_usd,
                    spent_usd,
                },
        } => {
            assert_eq!(step_id, "work");
            assert_eq!(*attempt, 1);
            assert_eq!(*limit_usd, 0.1);
            assert_eq!(*spent_usd, 0.5);
        }
        other => panic!("unexpected state: {other:?}"),
    }
    assert!(report.snapshot.outputs.is_none());
    assert!(!project.state_dir().join("cache").exists());
    let inspection = inspect_run("run-live-budget", Some(project.state_dir())).unwrap();
    assert!(inspection.finished);
    assert_eq!(inspection.attempts.len(), 1);
    assert_eq!(inspection.attempts[0].status, "cancel_requested");
    let replay = replay_run("run-live-budget", Some(project.state_dir())).unwrap();
    assert_eq!(replay.snapshot, report.snapshot);
}

#[cfg(unix)]
#[test]
fn live_factory_and_claude_adapter_run_against_a_local_script() {
    use std::os::unix::fs::PermissionsExt;

    let project = TempProject::new("claude-script");
    simple_workflow(&project);
    let script = project.root.join("fake-claude.sh");
    let args_file = project.root.join("captured-args.txt");
    let stdin_file = project.root.join("captured-stdin.txt");
    let script_text = format!(
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "2.1.0 (Claude Code)"
  exit 0
fi
printf '%s\n' "$@" > "{args}"
cat > "{stdin}"
cat <<'EOF'
{{"type":"system","subtype":"init","session_id":"sess-script","model":"sonnet"}}
{{"type":"assistant","message":{{"content":[{{"type":"text","text":"working"}}],"usage":{{"input_tokens":5,"output_tokens":1}}}}}}
{{"type":"result","subtype":"success","session_id":"sess-script","result":"{{\"value\":13}}","usage":{{"input_tokens":5,"output_tokens":2}},"total_cost_usd":0.04}}
EOF
"#,
        args = args_file.display(),
        stdin = stdin_file.display(),
    );
    fs::write(&script, script_text).unwrap();
    let mut permissions = fs::metadata(&script).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&script, permissions).unwrap();

    let factory = LiveBackendFactory::new(&script);
    let report = execute_run(&project.run_options("run-claude-script"), Box::new(factory)).unwrap();
    assert!(matches!(report.snapshot.state, RunState::Succeeded));
    assert_eq!(report.snapshot.outputs, Some(json!({"result": 13})));
    assert_eq!(report.snapshot.spent_usd, 0.04);

    let captured_args = fs::read_to_string(&args_file).unwrap();
    let args: Vec<&str> = captured_args.lines().collect();
    assert!(args.contains(&"--print"));
    assert!(args.contains(&"stream-json"));
    assert!(args.contains(&"--bare"));
    assert!(args.contains(&"--strict-mcp-config"));
    assert!(args.contains(&"--json-schema"));
    assert!(args.contains(&"--max-budget-usd"));
    assert!(args.contains(&"--permission-mode"));
    assert!(args.contains(&"manual"));
    assert!(args.contains(&"--permission-prompts"));
    assert!(args.contains(&"none"));
    assert!(args.iter().any(|arg| arg.contains("WebFetch")));
    assert!(!args.iter().any(|arg| arg.contains("dangerously")));
    assert_eq!(fs::read_to_string(&stdin_file).unwrap(), "Execute work.");

    let inspection = inspect_run("run-claude-script", Some(project.state_dir())).unwrap();
    assert!(inspection.finished);
    assert!(inspection.raw_events >= 3);
    assert!(inspection.events_applied >= 2);
    assert!(inspection.attempts[0].status == "completed");
}

#[cfg(unix)]
#[test]
fn cli_run_and_resume_execute_a_local_fake_claude_script() {
    use std::os::unix::fs::PermissionsExt;

    fn write_script(path: &Path) {
        fs::write(
            path,
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "2.1.0 (Claude Code)"
  exit 0
fi
cat >/dev/null
printf '%s\n' '{"type":"system","subtype":"init","session_id":"sess-cli-script","model":"sonnet"}'
printf '%s\n' '{"type":"result","subtype":"success","session_id":"sess-cli-script","result":"{\"value\":31}","usage":{"input_tokens":5,"output_tokens":2},"total_cost_usd":0.02}'
"#,
        )
        .unwrap();
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).unwrap();
    }

    // `gru run` through the live factory and Claude adapter.
    let project = TempProject::new("cli-script-run");
    simple_workflow(&project);
    let script = project.root.join("fake-claude.sh");
    write_script(&script);
    let run = cli(
        &[
            "run",
            project.workflow.to_str().unwrap(),
            "--input",
            project.input.to_str().unwrap(),
            "--repo",
            project.repo.to_str().unwrap(),
            "--state-dir",
            project.state.to_str().unwrap(),
            "--run-id",
            "cli-script-run",
            "--claude-bin",
            script.to_str().unwrap(),
        ],
        &project.root,
    );
    assert!(
        run.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(stdout.contains("run cli-script-run: succeeded"));
    assert!(stdout.contains("\"result\": 31"));
    let inspection = inspect_run("cli-script-run", Some(project.state_dir())).unwrap();
    assert!(inspection.finished);
    assert!(inspection.succeeded());
    assert_eq!(inspection.attempts[0].status, "completed");

    // `gru resume` completes a run that crashed before spawning the backend.
    let resume_project = TempProject::new("cli-script-resume");
    simple_workflow(&resume_project);
    let resume_script = resume_project.root.join("fake-claude.sh");
    write_script(&resume_script);
    let error = execute_run(
        &resume_project.run_options("cli-script-resume"),
        Box::new(FailingFactory),
    )
    .unwrap_err();
    assert!(matches!(error, RuntimeError::VersionProbe { .. }));
    let resumed = cli(
        &[
            "resume",
            "cli-script-resume",
            "--state-dir",
            resume_project.state.to_str().unwrap(),
            "--claude-bin",
            resume_script.to_str().unwrap(),
        ],
        &resume_project.root,
    );
    assert!(
        resumed.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&resumed.stdout),
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert!(
        String::from_utf8_lossy(&resumed.stdout).contains("resume cli-script-resume: succeeded")
    );
    let inspection = inspect_run("cli-script-resume", Some(resume_project.state_dir())).unwrap();
    assert!(inspection.finished);
    assert_eq!(inspection.snapshot.outputs, Some(json!({"result": 31})));

    // A finished failed run resumed via CLI reports failure with exit code 1.
    let failed_project = TempProject::new("cli-failed-resume");
    simple_workflow(&failed_project);
    let (factory, _) = FakeBackendFactory::new(FakeBackend::with_responses(
        "fake",
        "0.1",
        [FakeResponse::Fixture(fixture(
            json!({"value": "bad"}),
            Some("sess-cli-fail"),
            Some((5, 1, 0.01)),
        ))],
    ));
    let failed_run = execute_run(
        &failed_project.run_options("cli-failed-resume"),
        Box::new(factory),
    )
    .unwrap();
    assert!(matches!(failed_run.snapshot.state, RunState::Failed { .. }));
    let failed_resume = cli(
        &[
            "resume",
            "cli-failed-resume",
            "--state-dir",
            failed_project.state.to_str().unwrap(),
            "--claude-bin",
            failed_project.root.join("missing-claude").to_str().unwrap(),
        ],
        &failed_project.root,
    );
    assert_eq!(failed_resume.status.code(), Some(1));
    let failed_stdout = String::from_utf8_lossy(&failed_resume.stdout);
    assert!(failed_stdout.contains("resume cli-failed-resume: failed:"));
    assert!(failed_stdout.contains("schema_invalid"));
}

fn cli(args: &[&str], cwd: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gru"))
        .args(args)
        .current_dir(cwd)
        .env_remove("GRU_CLAUDE_BIN")
        .output()
        .expect("gru binary must run")
}

#[test]
fn cli_validate_schema_dry_run_inspect_replay_and_errors() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let validate = cli(&["validate", "examples"], &repo_root);
    assert!(
        validate.status.success(),
        "{}",
        String::from_utf8_lossy(&validate.stderr)
    );
    let stdout = String::from_utf8_lossy(&validate.stdout);
    assert!(stdout.contains("1 workflow(s)") && stdout.contains("4 task(s)"));

    let schema_check = cli(&["schema", "--check", "--dir", "schemas"], &repo_root);
    assert!(schema_check.status.success());

    let project = TempProject::new("cli");
    simple_workflow(&project);
    let schema_dir = project.root.join("written-schemas");
    let schema_write = cli(
        &["schema", "--write", "--dir", schema_dir.to_str().unwrap()],
        &repo_root,
    );
    assert!(schema_write.status.success());
    assert!(schema_dir.join("workflow.schema.json").is_file());
    assert!(schema_dir.join("task.schema.json").is_file());

    let workflow_arg = project.workflow.to_str().unwrap();
    let input_arg = project.input.to_str().unwrap();
    let repo_arg = project.repo.to_str().unwrap();
    let state_arg = project.state.to_str().unwrap();
    let dry = cli(
        &[
            "run",
            workflow_arg,
            "--input",
            input_arg,
            "--repo",
            repo_arg,
            "--state-dir",
            state_arg,
            "--run-id",
            "cli-dry",
            "--dry-run",
        ],
        &project.root,
    );
    assert!(
        dry.status.success(),
        "{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_stdout = String::from_utf8_lossy(&dry.stdout);
    assert!(dry_stdout.contains("dry-run: workflow runtime-test"));
    assert!(dry_stdout.contains("would start work#1 task work"));
    assert!(!project.state_dir().exists());

    // A live run that fails during version probing reports an error and exits 1
    // without invoking a live model CLI.
    let missing_claude = project.root.join("no-such-claude");
    let failed_run = cli(
        &[
            "run",
            workflow_arg,
            "--input",
            input_arg,
            "--repo",
            repo_arg,
            "--state-dir",
            state_arg,
            "--run-id",
            "cli-probe-fail",
            "--claude-bin",
            missing_claude.to_str().unwrap(),
        ],
        &project.root,
    );
    assert_eq!(failed_run.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&failed_run.stderr).contains("failed to probe"));

    // Create a real successful run via the library and inspect/replay it via CLI.
    let (factory, _) = FakeBackendFactory::new(FakeBackend::with_responses(
        "fake",
        "0.1",
        [FakeResponse::Fixture(fixture(
            json!({"value": 77}),
            Some("sess-cli"),
            Some((100, 20, 0.25)),
        ))],
    ));
    let report = execute_run(&project.run_options("cli-run"), Box::new(factory)).unwrap();
    assert!(matches!(report.snapshot.state, RunState::Succeeded));

    let inspect_json = cli(
        &["inspect", "cli-run", "--state-dir", state_arg, "--json"],
        &project.root,
    );
    assert!(inspect_json.status.success());
    let value: Value = serde_json::from_slice(&inspect_json.stdout).unwrap();
    assert_eq!(value["runId"], "cli-run");
    assert_eq!(value["finished"], true);
    assert_eq!(value["snapshot"]["state"]["state"], "succeeded");
    assert_eq!(value["snapshot"]["outputs"]["result"], 77);

    let inspect_text = cli(
        &["inspect", "cli-run", "--state-dir", state_arg],
        &project.root,
    );
    assert!(inspect_text.status.success());
    let text = String::from_utf8_lossy(&inspect_text.stdout);
    assert!(text.contains("state: succeeded"));
    assert!(text.contains("attempts:"));
    assert!(text.contains("work#1 completed"));

    let replay = cli(
        &["replay", "cli-run", "--state-dir", state_arg, "--json"],
        &project.root,
    );
    assert!(replay.status.success());
    let replay_value: Value = serde_json::from_slice(&replay.stdout).unwrap();
    assert_eq!(replay_value["snapshot"], value["snapshot"]);
    assert_eq!(replay_value["decisionsChecked"], value["decisionsChecked"]);
    let replay_text = cli(
        &["replay", "cli-run", "--state-dir", state_arg],
        &project.root,
    );
    assert!(replay_text.status.success());
    assert!(String::from_utf8_lossy(&replay_text.stdout).contains("replay ok: cli-run"));

    let missing_inspect = cli(
        &["inspect", "does-not-exist", "--state-dir", state_arg],
        &project.root,
    );
    assert_eq!(missing_inspect.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing_inspect.stderr).contains("not found"));
    let missing_replay = cli(
        &["replay", "does-not-exist", "--state-dir", state_arg],
        &project.root,
    );
    assert_eq!(missing_replay.status.code(), Some(1));
    let missing_resume = cli(
        &["resume", "does-not-exist", "--state-dir", state_arg],
        &project.root,
    );
    assert_eq!(missing_resume.status.code(), Some(1));

    // `resume` on a finished run also succeeds via the CLI. Use the live
    // path with a nonexistent Claude binary? The finished journal returns
    // before preparing any backend, so no probe occurs.
    let resumed = cli(
        &[
            "resume",
            "cli-run",
            "--state-dir",
            state_arg,
            "--claude-bin",
            missing_claude.to_str().unwrap(),
        ],
        &project.root,
    );
    assert!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert!(String::from_utf8_lossy(&resumed.stdout).contains("resume cli-run: succeeded"));

    // Invalid spec returns exit 1 with diagnostics.
    let invalid_spec = project.root.join("invalid.json");
    fs::write(&invalid_spec, b"{\"kind\": \"Task\"}").unwrap();
    let invalid = cli(&["validate", invalid_spec.to_str().unwrap()], &project.root);
    assert_eq!(invalid.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("failed:"));
}
