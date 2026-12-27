//! Runtime wiring for `gru-agent`: manifest persistence, engine loop, journal
//! ordering, cache reuse, worktree/policy isolation and CLI-facing run
//! inspection/replay.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use gru_backend::{
    AttemptRequest, AttemptResult, Backend, BackendError, BackendEvent, BackendSessionMode,
    ClaudeAdapter, ClaudeLaunch, FakeBackend, ProcessSpec, run_process,
};
use gru_core::{
    AttemptCompleted, AttemptFailed, AttemptFailure, AttemptMode, Command, Event, RunEngine,
    RunFailure, RunSnapshot, RunState, StartAttempt, Usage, UsageReported,
};
use gru_isolation::{
    Redactor, ToolPolicy, WorktreeManager, build_isolated_env, ensure_within, parent_env,
    prepare_repository, sanitize_terminal,
};
use gru_journal::{
    AttemptCache, Journal, JournalRecord, ReplayOutcome, replay_engine, run_started_record,
    validate_run_id,
};
use gru_spec::load::{
    LoadError, TaskBundle, default_task_paths, load_task_catalog, load_workflow_file,
    verify_workflow_tasks,
};
use gru_spec::model::{Backend as SpecBackend, Task, Workflow};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Manifest format version stored in `run.json`.
pub const MANIFEST_VERSION: u32 = 1;
/// File name of the run manifest inside a run directory.
pub const MANIFEST_FILE_NAME: &str = "run.json";

/// Errors from runtime preparation, execution, resume, inspect and replay.
#[derive(Debug, Error)]
pub enum RuntimeError {
    /// Loading or validating specs, inputs or manifests failed.
    #[error(transparent)]
    Load(#[from] LoadError),
    /// Filesystem operation failed.
    #[error("runtime I/O error at {path}: {source}")]
    Io {
        /// Path involved.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
    /// JSON serialization or parsing failed.
    #[error("runtime JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// Engine construction or transition failed.
    #[error(transparent)]
    Engine(#[from] gru_core::EngineError),
    /// Journal operation failed.
    #[error(transparent)]
    Journal(#[from] gru_journal::JournalError),
    /// Attempt cache operation failed.
    #[error(transparent)]
    Cache(#[from] gru_journal::CacheError),
    /// Isolation or worktree operation failed.
    #[error(transparent)]
    Isolation(#[from] gru_isolation::IsolationError),
    /// Backend adapter failed outside an attempt fact.
    #[error(transparent)]
    Backend(#[from] BackendError),
    /// A task asked for a backend adapter not available in this milestone.
    #[error("backend `{0}` is not supported in this milestone (OpenCode adapter lands in M4)")]
    UnsupportedBackend(String),
    /// Prompt template rendering failed after input validation.
    #[error("failed to render prompt for task `{task}`: {message}")]
    Prompt {
        /// Task name.
        task: String,
        /// Template diagnostic.
        message: String,
    },
    /// The requested run directory or manifest does not exist.
    #[error("run `{run_id}` not found under {root}")]
    RunNotFound {
        /// Requested run id.
        run_id: String,
        /// State root searched.
        root: PathBuf,
    },
    /// Manifest contents were invalid or inconsistent with the journal.
    #[error("invalid run manifest at {path}: {message}")]
    Manifest {
        /// Manifest path.
        path: PathBuf,
        /// Problem detail.
        message: String,
    },
    /// An active replayed attempt had no matching committed StartAttempt.
    #[error("journal has active attempt {step_id}#{attempt} without a committed start command")]
    MissingStartCommand {
        /// Step identifier.
        step_id: String,
        /// Attempt number.
        attempt: u32,
    },
    /// A resumed attempt lacked the session id required by `--resume`.
    #[error("cannot resume attempt {step_id}#{attempt}: no session id was recorded")]
    MissingSession {
        /// Step identifier.
        step_id: String,
        /// Attempt number.
        attempt: u32,
    },
    /// A CLI version probe failed.
    #[error("failed to probe `{program}` version: {message}")]
    VersionProbe {
        /// Program probed.
        program: String,
        /// Failure detail.
        message: String,
    },
    /// The run finished unsuccessfully.
    #[error("run `{run_id}` finished with state {state}")]
    RunFailed {
        /// Run identifier.
        run_id: String,
        /// Terminal state rendered for diagnostics.
        state: String,
    },
    /// A new run was requested with an id that already has state on disk.
    #[error("run `{run_id}` already exists at {path}")]
    RunExists {
        /// Run identifier.
        run_id: String,
        /// Existing run directory.
        path: PathBuf,
    },
}

fn io_error(path: impl Into<PathBuf>, source: std::io::Error) -> RuntimeError {
    RuntimeError::Io {
        path: path.into(),
        source,
    }
}

fn create_private_dir_all(path: &Path) -> Result<(), RuntimeError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .or_else(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    Ok(())
                } else {
                    Err(error)
                }
            })
            .map_err(|error| io_error(path, error))
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path).map_err(|error| io_error(path, error))
    }
}

/// Persisted run manifest needed to resume, inspect and replay offline.
///
/// The journal stores only digests and metadata; this manifest lives in the
/// user state directory (never in the target repository) and keeps the
/// validated workflow, task bundles/prompts, concrete inputs and pinned git
/// base.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RunManifest {
    /// Manifest format version.
    pub version: u32,
    /// Run identifier shared with the journal.
    pub run_id: String,
    /// Validated workflow.
    pub workflow: Workflow,
    /// Task bundles keyed by task name.
    pub tasks: BTreeMap<String, TaskBundle>,
    /// Concrete workflow inputs.
    pub inputs: Value,
    /// Pinned base commit SHA.
    pub base_commit: String,
    /// Canonical target repository root.
    pub repo: PathBuf,
}

impl RunManifest {
    fn task_catalog(&self) -> BTreeMap<String, Task> {
        self.tasks
            .iter()
            .map(|(name, bundle)| (name.clone(), bundle.task.clone()))
            .collect()
    }
}

/// Resolve the user state root according to platform conventions.
pub fn default_state_root() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join("gru");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("gru");
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        if let Some(state) = std::env::var_os("XDG_STATE_HOME")
            && !state.is_empty()
        {
            return PathBuf::from(state).join("gru");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(".local").join("state").join("gru");
        }
    }
    std::env::temp_dir().join("gru-state")
}

/// Resolve a provided state directory or the platform default.
pub fn state_root(override_dir: Option<&Path>) -> PathBuf {
    override_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(default_state_root)
}

/// Directory for one run under a state root.
pub fn run_directory(state_root: &Path, run_id: &str) -> PathBuf {
    state_root.join("runs").join(run_id)
}

/// Inputs for starting a new run from disk.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// Workflow JSON file.
    pub workflow_path: PathBuf,
    /// Workflow inputs JSON file (or `-` for stdin).
    pub input_path: PathBuf,
    /// Optional explicit task spec files/directories; defaults to the
    /// workflow's sibling tasks directory.
    pub task_paths: Vec<PathBuf>,
    /// Target git repository.
    pub repo: PathBuf,
    /// Base revision to pin (default `HEAD`).
    pub base: String,
    /// Optional state directory override.
    pub state_dir: Option<PathBuf>,
    /// Optional run id override (useful for deterministic tests).
    pub run_id: Option<String>,
    /// Allow starting from a dirty main working tree.
    pub allow_dirty: bool,
}

/// A backend adapter prepared for one attempt with isolated context.
pub struct PreparedBackend {
    /// Backend implementation.
    pub backend: Box<dyn Backend>,
    /// Non-secret flags digest for cache keys and SessionStarted metadata.
    pub flags_hash: String,
}

/// Context supplied to a [`BackendFactory`] when preparing an attempt.
pub struct BackendPreparation<'a> {
    /// Task being executed.
    pub task: &'a Task,
    /// Step identifier.
    pub step_id: &'a str,
    /// One-based attempt number.
    pub attempt: u32,
    /// Resolved task inputs.
    pub inputs: &'a Value,
    /// Approved worktree path.
    pub worktree: &'a Path,
    /// Per-attempt scratch home.
    pub scratch_home: &'a Path,
    /// Isolated child environment.
    pub env: &'a BTreeMap<String, String>,
    /// Effective tool permission policy.
    pub policy: &'a ToolPolicy,
    /// Rendered task prompt.
    pub prompt: &'a str,
    /// Rendered optional system prompt.
    pub system_prompt: Option<&'a str>,
    /// Redactor for secrets in diagnostics.
    pub redactor: &'a Redactor,
    /// Per-attempt cancellation flag the adapter may poll while running.
    pub cancel: &'a Arc<AtomicBool>,
}

/// Factory that constructs one backend adapter per attempt.
pub trait BackendFactory {
    /// Prepare a backend for the supplied attempt context without spawning it.
    fn prepare(
        &mut self,
        context: &BackendPreparation<'_>,
    ) -> Result<PreparedBackend, RuntimeError>;
}

/// Live backend factory: Claude Code in M3 and a clear error for OpenCode.
#[derive(Debug, Clone)]
pub struct LiveBackendFactory {
    /// Claude executable to invoke.
    pub claude_program: PathBuf,
    /// Cached detected Claude CLI version.
    version: Option<String>,
}

impl LiveBackendFactory {
    /// Construct a live factory for the given Claude executable.
    pub fn new(claude_program: impl Into<PathBuf>) -> Self {
        Self {
            claude_program: claude_program.into(),
            version: None,
        }
    }

    fn claude_version(&mut self) -> Result<String, RuntimeError> {
        if let Some(version) = &self.version {
            return Ok(version.clone());
        }
        let version = probe_cli_version(&self.claude_program)?;
        self.version = Some(version.clone());
        Ok(version)
    }
}

/// Probe `<program> --version` using the bounded process wrapper.
///
/// Version output is sanitized and capped, and failure diagnostics are
/// redacted before they reach errors or logs.
pub fn probe_cli_version(program: &Path) -> Result<String, RuntimeError> {
    let redactor = Redactor::from_env(&parent_env());
    let mut env = BTreeMap::new();
    if let Some(path) = std::env::var_os("PATH") {
        env.insert("PATH".to_owned(), path.to_string_lossy().into_owned());
    }
    let spec = ProcessSpec {
        program: program.to_path_buf(),
        args: vec!["--version".to_owned()],
        workdir: std::env::current_dir().map_err(|source| io_error(".", source))?,
        env,
        stdin: None,
        timeout_seconds: 15,
        cancel: None,
    };
    let mut captured = String::new();
    let output = run_process(&spec, &mut |line| {
        captured.push_str(&String::from_utf8_lossy(line));
        Ok(())
    })
    .map_err(|error| RuntimeError::VersionProbe {
        program: program.display().to_string(),
        message: redactor.preview(&error.to_string(), 2000),
    })?;
    if !output.success {
        let status = output
            .exit_code
            .map_or_else(|| "signal".to_owned(), |code| code.to_string());
        return Err(RuntimeError::VersionProbe {
            program: program.display().to_string(),
            message: redactor.preview(
                &format!("exit status {status}: {}", output.stderr.trim()),
                2000,
            ),
        });
    }
    let version = sanitize_terminal(captured.lines().next().unwrap_or(""))
        .trim()
        .chars()
        .take(128)
        .collect::<String>();
    if version.is_empty() {
        return Err(RuntimeError::VersionProbe {
            program: program.display().to_string(),
            message: "empty version output".to_owned(),
        });
    }
    Ok(version)
}

impl BackendFactory for LiveBackendFactory {
    fn prepare(
        &mut self,
        context: &BackendPreparation<'_>,
    ) -> Result<PreparedBackend, RuntimeError> {
        match context.task.backend {
            SpecBackend::Claude => {
                let version = self.claude_version()?;
                let launch = ClaudeLaunch {
                    program: self.claude_program.clone(),
                    workdir: context.worktree.to_path_buf(),
                    env: context.env.clone(),
                    model: context.task.model.clone(),
                    prompt: context.prompt.to_owned(),
                    system_prompt: context.system_prompt.map(str::to_owned),
                    output_schema: context.task.output_schema.clone(),
                    policy: context.policy.clone(),
                    redactor: context.redactor.clone(),
                    version,
                    cancel: Some(context.cancel.clone()),
                };
                let adapter = ClaudeAdapter::new(launch);
                let flags_hash = adapter.flags_hash().to_owned();
                Ok(PreparedBackend {
                    backend: Box::new(adapter),
                    flags_hash,
                })
            }
            SpecBackend::Opencode => Err(RuntimeError::UnsupportedBackend("opencode".to_owned())),
        }
    }
}

/// One run outcome returned by start/resume.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunReport {
    /// Run identifier.
    pub run_id: String,
    /// Final or current snapshot.
    pub snapshot: RunSnapshot,
    /// Number of committed journal records.
    pub journal_records: usize,
    /// Run directory under the state root.
    pub run_dir: PathBuf,
}

/// Result of `--dry-run`: validated/rendered initial attempts without spawning.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DryRunReport {
    /// Workflow name.
    pub workflow: String,
    /// Resolved pinned base commit.
    pub base_commit: String,
    /// Initial attempt plans produced by the pure engine.
    pub starts: Vec<StartAttempt>,
}

/// One attempt row for human/JSON inspection.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttemptInspection {
    /// Step identifier.
    pub step_id: String,
    /// Attempt number.
    pub attempt: u32,
    /// Task name when known from a start command.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// Lifecycle status (`started`, `completed`, `failed`, `cancelled`).
    pub status: String,
    /// Optional failure/detail text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Inspect/replay summary of a journal.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunInspection {
    /// Run identifier.
    pub run_id: String,
    /// Replayed snapshot.
    pub snapshot: RunSnapshot,
    /// True when the journal ends with a verified RunFinished.
    pub finished: bool,
    /// True when an EngineEvent/CancelRequested awaits its Decision record.
    pub pending_decision: bool,
    /// Commands awaiting execution when unfinished.
    pub pending_commands: Vec<Command>,
    /// Recorded decisions verified during replay.
    pub decisions_checked: usize,
    /// Engine events applied during replay.
    pub events_applied: usize,
    /// Informational raw backend event records.
    pub raw_events: usize,
    /// Informational cache-hit records.
    pub cache_hits: usize,
    /// Total journal records.
    pub journal_records: usize,
    /// Attempt lifecycle rows reconstructed from the journal.
    pub attempts: Vec<AttemptInspection>,
}

impl RunInspection {
    /// True when the replayed run reached a successful terminal state.
    pub fn succeeded(&self) -> bool {
        matches!(self.snapshot.state, RunState::Succeeded)
    }
}

struct Runner {
    manifest: RunManifest,
    run_dir: PathBuf,
    journal: Journal,
    engine: RunEngine,
    manager: WorktreeManager,
    cache: AttemptCache,
    parent_env: BTreeMap<String, String>,
    redactor: Redactor,
    sessions: BTreeMap<String, String>,
    attempt_usage_baseline: BTreeMap<(String, u32), Usage>,
    factory: Box<dyn BackendFactory>,
}

impl Runner {
    fn new(
        manifest: RunManifest,
        run_dir: PathBuf,
        journal: Journal,
        engine: RunEngine,
        state_root: &Path,
        factory: Box<dyn BackendFactory>,
    ) -> Result<Self, RuntimeError> {
        let hooks_dir = run_dir.join("hooks");
        reset_hooks_dir(&hooks_dir)?;
        let manager = WorktreeManager::new(&manifest.repo, &hooks_dir)?;
        let cache = AttemptCache::new(state_root.join("cache"));
        let parent = parent_env();
        let redactor = Redactor::from_env(&parent);
        let mut sessions = BTreeMap::new();
        let mut attempt_usage_baseline = BTreeMap::new();
        for record in journal.records() {
            match record {
                JournalRecord::RawBackendEvent { step_id, event, .. } => {
                    if let Ok(BackendEvent::SessionStarted { session_id, .. }) =
                        serde_json::from_value::<BackendEvent>(event.clone())
                    {
                        sessions.insert(step_id.clone(), session_id);
                    }
                }
                JournalRecord::EngineEvent {
                    event: Event::UsageReported(reported),
                } => {
                    attempt_usage_baseline.insert(
                        (reported.step_id.clone(), reported.attempt),
                        reported.usage.clone(),
                    );
                }
                _ => {}
            }
        }
        Ok(Self {
            manifest,
            run_dir,
            journal,
            engine,
            manager,
            cache,
            parent_env: parent,
            redactor,
            sessions,
            attempt_usage_baseline,
            factory,
        })
    }

    fn report(&self) -> RunReport {
        RunReport {
            run_id: self.manifest.run_id.clone(),
            snapshot: self.engine.snapshot(),
            journal_records: self.journal.len(),
            run_dir: self.run_dir.clone(),
        }
    }

    fn apply_event(&mut self, event: Event) -> Result<Vec<Command>, RuntimeError> {
        let commands = self.engine.handle(event.clone())?;
        self.journal.append(JournalRecord::EngineEvent { event })?;
        self.journal.append(JournalRecord::Decision {
            commands: commands.clone(),
        })?;
        Ok(commands)
    }

    fn finish_if_terminal(&mut self) -> Result<(), RuntimeError> {
        if self.engine.is_terminal() {
            let snapshot = self.engine.snapshot();
            self.journal
                .append(JournalRecord::RunFinished { snapshot })?;
        }
        Ok(())
    }

    fn execute_queue(&mut self, mut queue: VecDeque<Command>) -> Result<(), RuntimeError> {
        while let Some(command) = queue.pop_front() {
            if self.engine.is_terminal() {
                break;
            }
            match command {
                Command::StartAttempt(start) => {
                    let commands = self.execute_attempt(&start)?;
                    queue.extend(commands);
                }
                Command::CancelAttempt(_cancel) => {
                    // M3 runtime executes attempts sequentially, so there is
                    // no live child to signal when a cancellation command is
                    // dequeued. Live parallel cancellation arrives in M5.
                }
            }
        }
        self.finish_if_terminal()
    }

    fn execute_attempt(&mut self, start: &StartAttempt) -> Result<Vec<Command>, RuntimeError> {
        let bundle = self
            .manifest
            .tasks
            .get(&start.task)
            .ok_or_else(|| RuntimeError::Manifest {
                path: self.run_dir.join(MANIFEST_FILE_NAME),
                message: format!(
                    "step `{}` references task `{}` missing from manifest",
                    start.step_id, start.task
                ),
            })?
            .clone();
        let task = &bundle.task;
        let prompt = match bundle.render_prompt(&start.inputs) {
            Ok(prompt) => prompt,
            Err(error) => {
                let message = self.redactor.preview(
                    &format!("failed to render prompt for task `{}`: {error}", task.name),
                    2000,
                );
                let event = Event::AttemptFailed(AttemptFailed {
                    step_id: start.step_id.clone(),
                    attempt: start.attempt,
                    failure: AttemptFailure::Protocol { message },
                    usage: None,
                });
                return self.apply_event(event);
            }
        };
        let system_prompt = match bundle.render_system_prompt(&start.inputs) {
            Ok(system_prompt) => system_prompt,
            Err(error) => {
                let message = self.redactor.preview(
                    &format!(
                        "failed to render system prompt for task `{}`: {error}",
                        task.name
                    ),
                    2000,
                );
                let event = Event::AttemptFailed(AttemptFailed {
                    step_id: start.step_id.clone(),
                    attempt: start.attempt,
                    failure: AttemptFailure::Protocol { message },
                    usage: None,
                });
                return self.apply_event(event);
            }
        };

        let worktrees_root = self.run_dir.join("worktrees");
        fs::create_dir_all(&worktrees_root).map_err(|error| io_error(&worktrees_root, error))?;
        let worktree_path = worktrees_root.join(&start.step_id);
        let worktree = self.manager.create_or_reuse(
            &self.manifest.run_id,
            &start.step_id,
            &self.manifest.base_commit,
            &worktree_path,
        )?;
        let worktree_path = ensure_within(&worktrees_root, worktree.path())?;

        let scratch_root = self
            .run_dir
            .join("scratch")
            .join(&start.step_id)
            .join(format!("attempt-{}", start.attempt));
        if scratch_root.exists() {
            fs::remove_dir_all(&scratch_root).map_err(|error| io_error(&scratch_root, error))?;
        }
        let scratch_home = scratch_root.join("home");
        let temp_dir = scratch_root.join("tmp");
        for dir in [
            &scratch_home,
            &temp_dir,
            &scratch_home.join(".config"),
            &scratch_home.join(".cache"),
            &scratch_home.join(".local").join("share"),
            &scratch_home.join(".local").join("state"),
            &scratch_home.join("AppData").join("Roaming"),
            &scratch_home.join("AppData").join("Local"),
            &scratch_home.join(".claude"),
            &scratch_home.join(".config").join("opencode"),
            &scratch_root.join("settings"),
        ] {
            fs::create_dir_all(dir).map_err(|error| io_error(dir, error))?;
        }
        let env = build_isolated_env(&self.parent_env, &scratch_home, &temp_dir);
        let policy = ToolPolicy::new(task.tools.allow.clone(), task.tools.deny.clone());

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let baseline_usage = self
            .attempt_usage_baseline
            .get(&(start.step_id.clone(), start.attempt))
            .cloned()
            .unwrap_or_else(Usage::zero);
        let preparation = BackendPreparation {
            task,
            step_id: &start.step_id,
            attempt: start.attempt,
            inputs: &start.inputs,
            worktree: &worktree_path,
            scratch_home: &scratch_home,
            env: &env,
            policy: &policy,
            prompt: &prompt,
            system_prompt: system_prompt.as_deref(),
            redactor: &self.redactor,
            cancel: &cancel_flag,
        };
        // Cache lookup happens after isolation preparation because the key
        // includes the backend version and flags digest (for Claude this
        // requires a bounded `--version` probe) and the adapter is prepared
        // against the task worktree and scratch environment. A cache hit
        // never spawns a model session.
        let prepared = self.factory.prepare(&preparation)?;
        let backend_name = prepared.backend.name().to_owned();
        let backend_version = prepared.backend.version().to_owned();
        let task_value = serde_json::to_value(&bundle)?;
        let cache_key = gru_journal::attempt_cache_key(
            &task_value,
            &start.inputs,
            &backend_name,
            &backend_version,
            &prepared.flags_hash,
            &self.manifest.base_commit,
        );

        if let Some(cached) = self.cache.lookup(&cache_key, &task.output_schema)? {
            self.journal
                .append(JournalRecord::CacheHit { key: cache_key })?;
            // A cache hit after a crashed in-flight attempt must not lower the
            // cumulative usage already committed to the engine.
            let event = Event::AttemptCompleted(AttemptCompleted {
                step_id: start.step_id.clone(),
                attempt: start.attempt,
                output: cached.output,
                usage: baseline_usage.clone(),
            });
            return self.apply_event(event);
        }

        let backend_mode = match &start.mode {
            AttemptMode::Fresh => BackendSessionMode::Fresh,
            AttemptMode::Resume { feedback } => {
                let Some(session_id) = self.sessions.get(&start.step_id).cloned() else {
                    let event = Event::AttemptFailed(AttemptFailed {
                        step_id: start.step_id.clone(),
                        attempt: start.attempt,
                        failure: AttemptFailure::Protocol {
                            message: "no session id was recorded for the step".to_owned(),
                        },
                        usage: None,
                    });
                    return self.apply_event(event);
                };
                BackendSessionMode::Resume {
                    session_id,
                    feedback: feedback.clone(),
                }
            }
        };
        let expected_resume_session = match &backend_mode {
            BackendSessionMode::Resume { session_id, .. } => Some(session_id.clone()),
            BackendSessionMode::Fresh => None,
        };
        let request = AttemptRequest {
            step_id: start.step_id.clone(),
            task: start.task.clone(),
            attempt: start.attempt,
            inputs: start.inputs.clone(),
            mode: backend_mode,
            timeout_seconds: start.timeout_seconds,
            max_budget_usd: start.max_budget_usd,
        };

        let mut backend = prepared.backend;
        let mut observed_usage: Option<Usage> = None;
        let mut observer_error: Option<RuntimeError> = None;
        let step_id = start.step_id.clone();
        let attempt = start.attempt;
        let run_result = {
            let journal = &mut self.journal;
            let engine = &mut self.engine;
            let sessions = &mut self.sessions;
            let cancel_flag = Arc::clone(&cancel_flag);
            backend.run_observed(&request, &mut |event| {
                let value = match serde_json::to_value(event) {
                    Ok(value) => value,
                    Err(error) => {
                        let message = error.to_string();
                        observer_error = Some(RuntimeError::Json(error));
                        return Err(BackendError::Observer { message });
                    }
                };
                if let Err(error) = journal.append(JournalRecord::RawBackendEvent {
                    step_id: step_id.clone(),
                    attempt,
                    event: value,
                }) {
                    observer_error = Some(RuntimeError::Journal(error));
                    return Err(BackendError::Observer {
                        message: "failed to append raw backend event".to_owned(),
                    });
                }
                match event {
                    BackendEvent::SessionStarted { session_id, .. } => {
                        sessions.insert(step_id.clone(), session_id.clone());
                    }
                    BackendEvent::Usage {
                        input_tokens,
                        output_tokens,
                        cost_usd,
                        estimated,
                    } => {
                        let raw_usage = Usage {
                            input_tokens: *input_tokens,
                            output_tokens: *output_tokens,
                            cost_usd: *cost_usd,
                            estimated: *estimated,
                        };
                        let valid = raw_usage.cost_usd.is_finite() && raw_usage.cost_usd >= 0.0;
                        let cumulative = add_usage(&baseline_usage, &raw_usage);
                        let monotonic = observed_usage.as_ref().is_none_or(|previous| {
                            cumulative.input_tokens >= previous.input_tokens
                                && cumulative.output_tokens >= previous.output_tokens
                                && cumulative.cost_usd >= previous.cost_usd
                        });
                        if valid && monotonic {
                            observed_usage = Some(cumulative.clone());
                            if !engine.is_terminal() {
                                let engine_event = Event::UsageReported(UsageReported {
                                    step_id: step_id.clone(),
                                    attempt,
                                    usage: cumulative,
                                });
                                match engine.handle(engine_event.clone()) {
                                    Ok(commands) => {
                                        if let Err(error) =
                                            journal.append(JournalRecord::EngineEvent {
                                                event: engine_event,
                                            })
                                        {
                                            observer_error = Some(RuntimeError::Journal(error));
                                            return Err(BackendError::Observer {
                                                message: "failed to append usage event".to_owned(),
                                            });
                                        }
                                        if let Err(error) =
                                            journal.append(JournalRecord::Decision {
                                                commands: commands.clone(),
                                            })
                                        {
                                            observer_error = Some(RuntimeError::Journal(error));
                                            return Err(BackendError::Observer {
                                                message: "failed to append decision".to_owned(),
                                            });
                                        }
                                        for command in commands {
                                            if let Command::CancelAttempt(cancel) = command
                                                && cancel.step_id == step_id
                                                && cancel.attempt == attempt
                                            {
                                                cancel_flag.store(true, Ordering::SeqCst);
                                            }
                                        }
                                    }
                                    Err(error) => {
                                        observer_error = Some(RuntimeError::Engine(error));
                                        return Err(BackendError::Observer {
                                            message: "engine rejected usage report".to_owned(),
                                        });
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
                Ok(())
            })
        };
        if let Some(error) = observer_error {
            return Err(error);
        }
        if self.engine.is_terminal() {
            // A streaming usage event exceeded a budget ceiling; the engine
            // already recorded cancellation and the terminal state. Ignore the
            // backend's late completion/cancellation result.
            return Ok(Vec::new());
        }

        let mut cache_candidate: Option<(Value, f64)> = None;
        let event = match run_result {
            Ok(result) => {
                if let Some(session_id) = &result.session_id {
                    if let Some(expected) = &expected_resume_session
                        && expected != session_id
                    {
                        Event::AttemptFailed(AttemptFailed {
                            step_id: start.step_id.clone(),
                            attempt: start.attempt,
                            failure: AttemptFailure::Protocol {
                                message: format!(
                                    "backend resumed wrong session: expected `{expected}`, got `{session_id}`"
                                ),
                            },
                            usage: Some(add_usage(&baseline_usage, &usage_from_result(&result))),
                        })
                    } else {
                        self.sessions
                            .insert(start.step_id.clone(), session_id.clone());
                        let usage = add_usage(&baseline_usage, &usage_from_result(&result));
                        cache_candidate = Some((result.output.clone(), usage.cost_usd));
                        Event::AttemptCompleted(AttemptCompleted {
                            step_id: start.step_id.clone(),
                            attempt: start.attempt,
                            output: result.output,
                            usage,
                        })
                    }
                } else if expected_resume_session.is_some() {
                    Event::AttemptFailed(AttemptFailed {
                        step_id: start.step_id.clone(),
                        attempt: start.attempt,
                        failure: AttemptFailure::Protocol {
                            message: "backend did not report a session id on resume".to_owned(),
                        },
                        usage: Some(add_usage(&baseline_usage, &usage_from_result(&result))),
                    })
                } else {
                    Event::AttemptFailed(AttemptFailed {
                        step_id: start.step_id.clone(),
                        attempt: start.attempt,
                        failure: AttemptFailure::Protocol {
                            message: "backend did not report a session id on fresh attempt"
                                .to_owned(),
                        },
                        usage: Some(add_usage(&baseline_usage, &usage_from_result(&result))),
                    })
                }
            }
            Err(error) => {
                let failure = map_backend_error(&error, &self.redactor);
                Event::AttemptFailed(AttemptFailed {
                    step_id: start.step_id.clone(),
                    attempt: start.attempt,
                    failure,
                    usage: observed_usage,
                })
            }
        };
        let commands = self.apply_event(event)?;
        if let Some((output, cost)) = cache_candidate {
            let budget_failed = matches!(
                &self.engine.snapshot().state,
                RunState::Failed {
                    reason: RunFailure::AttemptBudgetExceeded { .. }
                        | RunFailure::RunBudgetExceeded { .. }
                }
            );
            if !budget_failed {
                match self
                    .cache
                    .store(&cache_key, &output, &task.output_schema, cost)
                {
                    Ok(_) => {}
                    // Schema-invalid outputs and invalid costs are expected on
                    // retry paths and are never cached; other cache errors are
                    // surfaced.
                    Err(gru_journal::CacheError::InvalidAttempt(_)) => {}
                    Err(error) => return Err(RuntimeError::Cache(error)),
                }
            }
        }
        Ok(commands)
    }
}

fn usage_from_result(result: &AttemptResult) -> Usage {
    Usage {
        input_tokens: result.usage.input_tokens,
        output_tokens: result.usage.output_tokens,
        cost_usd: result.usage.cost_usd,
        estimated: result.usage.estimated,
    }
}

fn add_usage(base: &Usage, current: &Usage) -> Usage {
    Usage {
        input_tokens: base.input_tokens.saturating_add(current.input_tokens),
        output_tokens: base.output_tokens.saturating_add(current.output_tokens),
        cost_usd: base.cost_usd + current.cost_usd,
        estimated: base.estimated || current.estimated,
    }
}

fn map_backend_error(error: &BackendError, redactor: &Redactor) -> AttemptFailure {
    match error {
        BackendError::TimedOut { .. } => AttemptFailure::Timeout,
        BackendError::Cancelled => AttemptFailure::Cancelled,
        BackendError::NonZeroExit { .. }
        | BackendError::BackendFailed { .. }
        | BackendError::Spawn { .. }
        | BackendError::ScriptExhausted => AttemptFailure::Backend {
            message: redactor.preview(&error.to_string(), 2000),
        },
        _ => AttemptFailure::Protocol {
            message: redactor.preview(&error.to_string(), 2000),
        },
    }
}

fn reset_hooks_dir(hooks_dir: &Path) -> Result<(), RuntimeError> {
    if hooks_dir.exists() {
        fs::remove_dir_all(hooks_dir).map_err(|error| io_error(hooks_dir, error))?;
    }
    fs::create_dir_all(hooks_dir).map_err(|error| io_error(hooks_dir, error))
}

fn read_inputs(path: &Path) -> Result<Value, RuntimeError> {
    let text = if path == Path::new("-") {
        let mut buffer = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer)
            .map_err(|error| io_error("-", error))?;
        buffer
    } else {
        fs::read_to_string(path).map_err(|error| io_error(path, error))?
    };
    Ok(serde_json::from_str(&text)?)
}

struct LoadedSpecs {
    workflow: Workflow,
    bundles: BTreeMap<String, TaskBundle>,
    tasks: BTreeMap<String, Task>,
    inputs: Value,
}

fn load_specs(options: &RunOptions) -> Result<LoadedSpecs, RuntimeError> {
    let workflow = load_workflow_file(&options.workflow_path)?;
    let task_paths = if options.task_paths.is_empty() {
        default_task_paths(&options.workflow_path)
    } else {
        options.task_paths.clone()
    };
    let bundles = load_task_catalog(&task_paths)?;
    verify_workflow_tasks(&workflow, &bundles)?;
    let tasks = bundles
        .iter()
        .map(|(name, bundle)| (name.clone(), bundle.task.clone()))
        .collect();
    let inputs = read_inputs(&options.input_path)?;
    Ok(LoadedSpecs {
        workflow,
        bundles,
        tasks,
        inputs,
    })
}

/// Validate specs/inputs/repository and return the rendered initial attempts
/// without creating a run, worktree or spawning an agent.
pub fn dry_run(options: &RunOptions) -> Result<DryRunReport, RuntimeError> {
    let specs = load_specs(options)?;
    let repo = fs::canonicalize(&options.repo).map_err(|error| io_error(&options.repo, error))?;
    let temp_hooks = std::env::temp_dir().join(format!(
        "gru-dry-run-hooks-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let result = (|| -> Result<DryRunReport, RuntimeError> {
        let (_manager, base_commit) =
            prepare_repository(&repo, &temp_hooks, &options.base, options.allow_dirty)?;
        let mut engine = RunEngine::new(specs.workflow.clone(), specs.tasks, specs.inputs)?;
        let commands = engine.start()?;
        let starts: Vec<StartAttempt> = commands
            .into_iter()
            .filter_map(|command| match command {
                Command::StartAttempt(start) => Some(start),
                Command::CancelAttempt(_) => None,
            })
            .collect();
        for start in &starts {
            let Some(bundle) = specs.bundles.get(&start.task) else {
                return Err(RuntimeError::Manifest {
                    path: options.workflow_path.clone(),
                    message: format!(
                        "step `{}` references task `{}` missing from catalog",
                        start.step_id, start.task
                    ),
                });
            };
            bundle
                .render_prompt(&start.inputs)
                .map_err(|error| RuntimeError::Prompt {
                    task: start.task.clone(),
                    message: error.to_string(),
                })?;
            bundle
                .render_system_prompt(&start.inputs)
                .map_err(|error| RuntimeError::Prompt {
                    task: start.task.clone(),
                    message: error.to_string(),
                })?;
        }
        Ok(DryRunReport {
            workflow: specs.workflow.name,
            base_commit,
            starts,
        })
    })();
    let _ = fs::remove_dir_all(&temp_hooks);
    result
}

fn generated_run_id(workflow_name: &str) -> String {
    let micros = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_micros())
        .unwrap_or(0);
    format!("{workflow_name}-{}-{micros}", std::process::id())
}

fn write_manifest(run_dir: &Path, manifest: &RunManifest) -> Result<(), RuntimeError> {
    let path = run_dir.join(MANIFEST_FILE_NAME);
    let bytes = serde_json::to_vec_pretty(manifest)?;
    let temp = run_dir.join(format!(".{MANIFEST_FILE_NAME}.tmp-{}", std::process::id()));
    let write_result = (|| -> Result<(), RuntimeError> {
        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&temp)
                .map_err(|error| io_error(&temp, error))?
        };
        #[cfg(not(unix))]
        let mut file = fs::File::create(&temp).map_err(|error| io_error(&temp, error))?;
        file.write_all(&bytes)
            .map_err(|error| io_error(&temp, error))?;
        file.flush().map_err(|error| io_error(&temp, error))?;
        file.sync_all().map_err(|error| io_error(&temp, error))?;
        #[cfg(windows)]
        {
            // `rename` does not overwrite an existing destination on Windows.
            if path.exists() {
                fs::remove_file(&path).map_err(|error| io_error(&path, error))?;
            }
        }
        fs::rename(&temp, &path).map_err(|error| io_error(&path, error))
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write_result
}

/// Load a run manifest from a run directory.
pub fn load_manifest(run_dir: &Path) -> Result<RunManifest, RuntimeError> {
    let path = run_dir.join(MANIFEST_FILE_NAME);
    let text = fs::read_to_string(&path).map_err(|error| io_error(&path, error))?;
    let manifest: RunManifest = serde_json::from_str(&text)?;
    if manifest.version != MANIFEST_VERSION {
        return Err(RuntimeError::Manifest {
            path,
            message: format!(
                "unsupported manifest version {} (expected {MANIFEST_VERSION})",
                manifest.version
            ),
        });
    }
    Ok(manifest)
}

/// Start one new run and drive the engine until it reaches a terminal state.
pub fn execute_run(
    options: &RunOptions,
    factory: Box<dyn BackendFactory>,
) -> Result<RunReport, RuntimeError> {
    let specs = load_specs(options)?;
    let run_id = options
        .run_id
        .clone()
        .unwrap_or_else(|| generated_run_id(&specs.workflow.name));
    validate_run_id(&run_id)?;
    let mut engine = RunEngine::new(
        specs.workflow.clone(),
        specs.tasks.clone(),
        specs.inputs.clone(),
    )?;
    let commands = engine.start()?;
    let state_root = state_root(options.state_dir.as_deref());
    create_private_dir_all(&state_root)?;
    let run_dir = run_directory(&state_root, &run_id);
    if run_dir.exists() {
        let mut entries = fs::read_dir(&run_dir).map_err(|error| io_error(&run_dir, error))?;
        if entries
            .next()
            .transpose()
            .map_err(|error| io_error(&run_dir, error))?
            .is_some()
        {
            return Err(RuntimeError::RunExists {
                run_id,
                path: run_dir,
            });
        }
    }
    let repo = fs::canonicalize(&options.repo).map_err(|error| io_error(&options.repo, error))?;
    create_private_dir_all(&run_dir)?;
    let setup = (|| -> Result<RunManifest, RuntimeError> {
        let hooks_dir = run_dir.join("hooks");
        reset_hooks_dir(&hooks_dir)?;
        let (manager, base_commit) =
            prepare_repository(&repo, &hooks_dir, &options.base, options.allow_dirty)?;
        drop(manager);
        let manifest = RunManifest {
            version: MANIFEST_VERSION,
            run_id: run_id.clone(),
            workflow: specs.workflow.clone(),
            tasks: specs.bundles.clone(),
            inputs: specs.inputs.clone(),
            base_commit,
            repo,
        };
        write_manifest(&run_dir, &manifest)?;
        Ok(manifest)
    })();
    let manifest = match setup {
        Ok(manifest) => manifest,
        Err(error) => {
            let _ = fs::remove_dir_all(&run_dir);
            return Err(error);
        }
    };
    let base_commit = manifest.base_commit.clone();

    let mut journal = Journal::create(&run_dir, &run_id)?;
    journal.append(run_started_record(
        &manifest.workflow,
        &specs.tasks,
        &manifest.inputs,
        &base_commit,
    )?)?;
    journal.append(JournalRecord::Decision {
        commands: commands.clone(),
    })?;

    let mut runner = Runner::new(manifest, run_dir, journal, engine, &state_root, factory)?;
    runner.execute_queue(commands.into())?;
    Ok(runner.report())
}

fn replay_from_dir(run_dir: &Path) -> Result<(RunManifest, Journal, ReplayOutcome), RuntimeError> {
    let manifest = load_manifest(run_dir)?;
    let journal = Journal::open(run_dir)?;
    if journal.run_id() != manifest.run_id {
        return Err(RuntimeError::Manifest {
            path: run_dir.join(MANIFEST_FILE_NAME),
            message: format!(
                "manifest run id `{}` does not match journal run id `{}`",
                manifest.run_id,
                journal.run_id()
            ),
        });
    }
    let outcome = replay_engine(
        &journal,
        manifest.workflow.clone(),
        manifest.task_catalog(),
        manifest.inputs.clone(),
        &manifest.base_commit,
    )?;
    Ok((manifest, journal, outcome))
}

/// Resume an interrupted run from its journal without re-running completed
/// steps. In-flight crash-prefix attempts are restarted as the same attempt
/// number; committed decisions/events are replayed and verified first.
pub fn execute_resume(
    run_id: &str,
    state_dir: Option<&Path>,
    factory: Box<dyn BackendFactory>,
) -> Result<RunReport, RuntimeError> {
    validate_run_id(run_id)?;
    let state_root = state_root(state_dir);
    let run_dir = run_directory(&state_root, run_id);
    if !run_dir.join(MANIFEST_FILE_NAME).exists() || !gru_journal::journal_path(&run_dir).exists() {
        return Err(RuntimeError::RunNotFound {
            run_id: run_id.to_owned(),
            root: state_root,
        });
    }
    let (manifest, mut journal, outcome) = replay_from_dir(&run_dir)?;
    if outcome.finished {
        return Ok(RunReport {
            run_id: manifest.run_id,
            snapshot: outcome.engine.snapshot(),
            journal_records: journal.len(),
            run_dir,
        });
    }

    let mut queue: VecDeque<Command> = VecDeque::new();
    if outcome.pending_decision {
        journal.append(JournalRecord::Decision {
            commands: outcome.pending_commands.clone(),
        })?;
        queue.extend(outcome.pending_commands.clone());
    }
    let mut queued_starts: BTreeSet<(String, u32)> = BTreeSet::new();
    let mut queued_cancels: BTreeSet<(String, u32)> = BTreeSet::new();
    for command in &queue {
        match command {
            Command::StartAttempt(start) => {
                queued_starts.insert((start.step_id.clone(), start.attempt));
            }
            Command::CancelAttempt(cancel) => {
                queued_cancels.insert((cancel.step_id.clone(), cancel.attempt));
            }
        }
    }
    for active in outcome.engine.snapshot().active_attempts {
        let key = (active.step_id.clone(), active.attempt);
        if queued_starts.contains(&key) || queued_cancels.contains(&key) {
            continue;
        }
        let start = find_start_command(&journal, &active.step_id, active.attempt).ok_or(
            RuntimeError::MissingStartCommand {
                step_id: active.step_id,
                attempt: active.attempt,
            },
        )?;
        queued_starts.insert(key);
        queue.push_back(Command::StartAttempt(start));
    }

    let engine = outcome.engine;
    let mut runner = Runner::new(manifest, run_dir, journal, engine, &state_root, factory)?;
    runner.execute_queue(queue)?;
    Ok(runner.report())
}

fn find_start_command(journal: &Journal, step_id: &str, attempt: u32) -> Option<StartAttempt> {
    for record in journal.records().iter().rev() {
        if let JournalRecord::Decision { commands } = record {
            for command in commands.iter().rev() {
                if let Command::StartAttempt(start) = command
                    && start.step_id == step_id
                    && start.attempt == attempt
                {
                    return Some(start.clone());
                }
            }
        }
    }
    None
}

fn build_inspection(
    manifest: &RunManifest,
    journal: &Journal,
    outcome: &ReplayOutcome,
) -> RunInspection {
    let mut attempts: Vec<AttemptInspection> = Vec::new();
    for record in journal.records() {
        match record {
            JournalRecord::Decision { commands } => {
                for command in commands {
                    match command {
                        Command::StartAttempt(start) => attempts.push(AttemptInspection {
                            step_id: start.step_id.clone(),
                            attempt: start.attempt,
                            task: Some(start.task.clone()),
                            status: "started".to_owned(),
                            detail: Some(format!("mode {:?}", start.mode)),
                        }),
                        Command::CancelAttempt(cancel) => {
                            if let Some(row) = attempts.iter_mut().rev().find(|row| {
                                row.step_id == cancel.step_id && row.attempt == cancel.attempt
                            }) {
                                if row.status == "started" {
                                    row.status = "cancel_requested".to_owned();
                                    row.detail = None;
                                }
                            } else {
                                attempts.push(AttemptInspection {
                                    step_id: cancel.step_id.clone(),
                                    attempt: cancel.attempt,
                                    task: None,
                                    status: "cancel_requested".to_owned(),
                                    detail: None,
                                });
                            }
                        }
                    }
                }
            }
            JournalRecord::EngineEvent { event } => {
                match event {
                    Event::AttemptCompleted(completed) => {
                        if let Some(row) = attempts.iter_mut().rev().find(|row| {
                            row.step_id == completed.step_id && row.attempt == completed.attempt
                        }) {
                            row.status = "completed".to_owned();
                            row.detail = Some(format!(
                                "costUsd={} estimated={}",
                                completed.usage.cost_usd, completed.usage.estimated
                            ));
                        }
                    }
                    Event::AttemptFailed(failed) => {
                        if let Some(row) = attempts.iter_mut().rev().find(|row| {
                            row.step_id == failed.step_id && row.attempt == failed.attempt
                        }) {
                            row.status = "failed".to_owned();
                            row.detail = Some(format!("{:?}", failed.failure));
                        }
                    }
                    Event::UsageReported(reported) => {
                        if let Some(row) = attempts.iter_mut().rev().find(|row| {
                            row.step_id == reported.step_id && row.attempt == reported.attempt
                        }) {
                            row.detail = Some(format!("usageCostUsd={}", reported.usage.cost_usd));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    RunInspection {
        run_id: manifest.run_id.clone(),
        snapshot: outcome.engine.snapshot(),
        finished: outcome.finished,
        pending_decision: outcome.pending_decision,
        pending_commands: outcome.pending_commands.clone(),
        decisions_checked: outcome.decisions_checked,
        events_applied: outcome.events_applied,
        raw_events: outcome.raw_events,
        cache_hits: outcome.cache_hits,
        journal_records: journal.len(),
        attempts,
    }
}

/// Inspect a run by replaying its journal and summarizing attempts/budgets.
pub fn inspect_run(run_id: &str, state_dir: Option<&Path>) -> Result<RunInspection, RuntimeError> {
    validate_run_id(run_id)?;
    let state_root = state_root(state_dir);
    let run_dir = run_directory(&state_root, run_id);
    if !run_dir.exists() {
        return Err(RuntimeError::RunNotFound {
            run_id: run_id.to_owned(),
            root: state_root,
        });
    }
    let (manifest, journal, outcome) = replay_from_dir(&run_dir)?;
    Ok(build_inspection(&manifest, &journal, &outcome))
}

/// Replay a run's journal through a fresh pure engine and verify decisions.
pub fn replay_run(run_id: &str, state_dir: Option<&Path>) -> Result<RunInspection, RuntimeError> {
    inspect_run(run_id, state_dir)
}

/// Shared helper to run the scripted fake backend in tests and local harnesses.
#[derive(Debug, Clone)]
pub struct SharedFakeBackend(pub Arc<Mutex<FakeBackend>>);

impl Backend for SharedFakeBackend {
    fn name(&self) -> &str {
        "fake"
    }

    fn version(&self) -> &str {
        "0.1"
    }

    fn run(&mut self, request: &AttemptRequest) -> Result<AttemptResult, BackendError> {
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.run(request)
    }

    fn run_observed(
        &mut self,
        request: &AttemptRequest,
        observer: &mut dyn FnMut(&BackendEvent) -> Result<(), BackendError>,
    ) -> Result<AttemptResult, BackendError> {
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.run_observed(request, observer)
    }
}

/// Factory returning a shared fake backend regardless of task backend name.
#[derive(Debug, Clone)]
pub struct FakeBackendFactory {
    /// Shared fake backend inspected by tests after the run.
    pub backend: Arc<Mutex<FakeBackend>>,
}

impl FakeBackendFactory {
    /// Wrap an existing fake backend.
    pub fn new(backend: FakeBackend) -> (Self, Arc<Mutex<FakeBackend>>) {
        let shared = Arc::new(Mutex::new(backend));
        (
            Self {
                backend: Arc::clone(&shared),
            },
            shared,
        )
    }
}

impl BackendFactory for FakeBackendFactory {
    fn prepare(
        &mut self,
        _context: &BackendPreparation<'_>,
    ) -> Result<PreparedBackend, RuntimeError> {
        Ok(PreparedBackend {
            backend: Box::new(SharedFakeBackend(Arc::clone(&self.backend))),
            flags_hash: "fake-flags-v1".to_owned(),
        })
    }
}
