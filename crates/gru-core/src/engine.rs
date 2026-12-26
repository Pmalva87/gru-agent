use std::collections::{BTreeMap, BTreeSet};

use gru_spec::model::{RetryCondition, Stage, Task, Workflow};
use gru_spec::template::render_value;
use jsonschema::Validator;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Maximum number of retries accepted by `gru/v1`.
const MAX_RETRIES: u32 = 10;
/// Maximum accepted timeout for one task attempt.
const MAX_TIMEOUT_SECONDS: u64 = 86_400;

/// Token and cost usage reported for one attempt.
///
/// Usage reports are cumulative for an attempt. An adapter reports its latest
/// best knowledge; the engine adjusts run spend by the difference so streaming
/// usage events are never double-counted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Usage {
    /// Input tokens reported so far.
    pub input_tokens: u64,
    /// Output tokens reported so far.
    pub output_tokens: u64,
    /// Cost in US dollars reported so far.
    pub cost_usd: f64,
    /// True when the adapter had to estimate any part of the cost.
    pub estimated: bool,
}

impl Usage {
    /// Zero usage with no estimate marker.
    pub fn zero() -> Self {
        Self {
            input_tokens: 0,
            output_tokens: 0,
            cost_usd: 0.0,
            estimated: false,
        }
    }

    /// Construct a non-estimated usage report.
    pub fn new(input_tokens: u64, output_tokens: u64, cost_usd: f64) -> Self {
        Self {
            input_tokens,
            output_tokens,
            cost_usd,
            estimated: false,
        }
    }

    fn validate(&self) -> Result<(), String> {
        if !self.cost_usd.is_finite() || self.cost_usd < 0.0 {
            return Err("costUsd must be a finite number greater than or equal to 0".to_owned());
        }
        Ok(())
    }
}

/// Whether an attempt starts a fresh backend session or resumes the previous
/// session of the same step with schema-validation feedback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AttemptMode {
    /// Start a fresh backend session.
    Fresh,
    /// Resume the same session and send only schema validation feedback.
    Resume {
        /// Minimal prompt feedback containing the validation errors.
        feedback: String,
    },
}

/// Effect emitted by the engine to start one task attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct StartAttempt {
    /// Step whose attempt should run.
    pub step_id: String,
    /// Task specification name to execute.
    pub task: String,
    /// One-based attempt number for this step.
    pub attempt: u32,
    /// Rendered and schema-validated task inputs.
    pub inputs: Value,
    /// Fresh-session or resume-with-feedback mode.
    pub mode: AttemptMode,
    /// Wall-clock timeout for this attempt, in seconds.
    pub timeout_seconds: u64,
    /// Spend ceiling for this attempt, in US dollars.
    pub max_budget_usd: f64,
}

/// Effect emitted by the engine to terminate an in-flight attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CancelAttempt {
    /// Step whose attempt should be terminated.
    pub step_id: String,
    /// One-based attempt number to terminate.
    pub attempt: u32,
}

/// Side effect decided by the pure engine and executed by the runtime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    /// Spawn a fresh session or resume the step's session with feedback.
    StartAttempt(StartAttempt),
    /// Terminate the attempt's process tree.
    CancelAttempt(CancelAttempt),
}

/// Fact reported when an attempt finishes and returns an output object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AttemptCompleted {
    /// Step the attempt belongs to.
    pub step_id: String,
    /// Attempt number that finished.
    pub attempt: u32,
    /// Structured output candidate; validated by the engine.
    pub output: Value,
    /// Cumulative usage for the attempt.
    pub usage: Usage,
}

/// Non-schema failure of one attempt. None of these failures are retried in v1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AttemptFailure {
    /// The backend CLI failed, exited non-zero or crashed.
    Backend {
        /// Human-readable failure detail.
        message: String,
    },
    /// The runtime's wall-clock timeout fired and terminated the process tree.
    Timeout,
    /// The backend stream was malformed or ended without a valid completion.
    Protocol {
        /// Human-readable failure detail.
        message: String,
    },
    /// The process was cancelled for a reason outside the engine.
    Cancelled,
}

/// Fact reported when an attempt failed without producing a usable output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AttemptFailed {
    /// Step the attempt belongs to.
    pub step_id: String,
    /// Attempt number that failed.
    pub attempt: u32,
    /// Why the attempt ended unsuccessfully.
    pub failure: AttemptFailure,
    /// Cumulative usage, including spend from failed attempts.
    pub usage: Option<Usage>,
}

/// Fact reported when an in-flight attempt's cumulative usage changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct UsageReported {
    /// Step the attempt belongs to.
    pub step_id: String,
    /// In-flight attempt number.
    pub attempt: u32,
    /// Latest cumulative usage for the attempt.
    pub usage: Usage,
}

/// Fact supplied to the engine by the runtime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    /// An attempt returned a structured output object.
    AttemptCompleted(AttemptCompleted),
    /// An attempt failed for a non-schema reason.
    AttemptFailed(AttemptFailed),
    /// An attempt reported cumulative usage while still running.
    UsageReported(UsageReported),
}

/// Why a run did not succeed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunFailure {
    /// A rendered step input failed JSON Schema validation.
    StepInputInvalid {
        /// Step whose input failed validation.
        step_id: String,
        /// Deterministic validation diagnostics.
        errors: Vec<String>,
    },
    /// A step input template or the final workflow outputs could not render.
    TemplateRender {
        /// Step whose input failed, or `outputs` for the final document.
        step_id: String,
        /// Template error detail.
        message: String,
    },
    /// The task output failed validation and retries were exhausted or disabled.
    SchemaInvalid {
        /// Step that failed validation.
        step_id: String,
        /// Validation diagnostics used for retry feedback.
        errors: Vec<String>,
        /// Number of attempts made for the step.
        attempts: u32,
    },
    /// An attempt failed with a non-schema error.
    AttemptFailed {
        /// Step that failed.
        step_id: String,
        /// Attempt number that failed.
        attempt: u32,
        /// Non-schema failure detail.
        failure: AttemptFailure,
    },
    /// One attempt exceeded its task's spend ceiling.
    AttemptBudgetExceeded {
        /// Step that exceeded its task budget.
        step_id: String,
        /// Attempt number that exceeded the budget.
        attempt: u32,
        /// Task limit in US dollars.
        limit_usd: f64,
        /// Reported spend for the attempt in US dollars.
        spent_usd: f64,
    },
    /// Total reported run spend exceeded the workflow's spend ceiling.
    RunBudgetExceeded {
        /// Workflow limit in US dollars.
        limit_usd: f64,
        /// Total reported spend in US dollars.
        spent_usd: f64,
    },
}

/// Terminal or in-progress state of a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RunState {
    /// Engine is running and may have active attempts.
    Running,
    /// All stages completed and workflow outputs rendered.
    Succeeded,
    /// The run terminated because a step, budget or validation failed.
    Failed {
        /// Failure that terminated the run.
        reason: RunFailure,
    },
    /// The operator cancelled the run.
    Cancelled,
}

impl RunState {
    /// True for succeeded, failed and cancelled states.
    pub fn is_terminal(&self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// Reference to one in-flight attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AttemptRef {
    /// Step identifier.
    pub step_id: String,
    /// One-based attempt number.
    pub attempt: u32,
}

/// Serializable point-in-time view of a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RunSnapshot {
    /// Run state.
    pub state: RunState,
    /// Rendered workflow outputs once the run succeeded.
    pub outputs: Option<Value>,
    /// Total reported spend in US dollars, including failed attempts.
    pub spent_usd: f64,
    /// Currently in-flight attempts in deterministic step order.
    pub active_attempts: Vec<AttemptRef>,
}

/// Errors from constructing or driving the state machine.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum EngineError {
    /// Workflow structure, limits or catalog is not runnable.
    #[error("invalid workflow: {0}")]
    InvalidWorkflow(String),
    /// A workflow references a task missing from the catalog.
    #[error("step `{step}` references unknown task `{task}`")]
    UnknownTask {
        /// Step containing the reference.
        step: String,
        /// Missing task name.
        task: String,
    },
    /// A JSON Schema could not be compiled.
    #[error("invalid schema for {owner}: {message}")]
    InvalidSchema {
        /// Workflow input schema or task schema owner.
        owner: String,
        /// Compiler diagnostic.
        message: String,
    },
    /// Concrete run inputs do not match the workflow input schema.
    #[error("run inputs are invalid: {0}")]
    InvalidInputs(String),
    /// The engine has not been started yet.
    #[error("run has not been started")]
    NotStarted,
    /// The engine was already started.
    #[error("run has already been started")]
    AlreadyStarted,
    /// Events or cancel requests cannot be applied after a terminal state.
    #[error("run is already terminal")]
    RunTerminal,
    /// An event references a step/attempt that is not currently in flight.
    #[error("event references inactive attempt {step_id}#{attempt}")]
    InactiveAttempt {
        /// Step identifier from the event.
        step_id: String,
        /// Attempt number from the event.
        attempt: u32,
    },
    /// A usage report is impossible or malformed.
    #[error("invalid usage report for attempt {step_id}#{attempt}: {message}")]
    InvalidUsage {
        /// Step identifier from the event.
        step_id: String,
        /// Attempt number from the event.
        attempt: u32,
        /// Explanation of the problem.
        message: String,
    },
    /// Usage must be cumulative and non-decreasing for an attempt.
    #[error(
        "usage for attempt {step_id}#{attempt} decreased from {previous_usd} to {reported_usd}"
    )]
    UsageDecreased {
        /// Step identifier from the event.
        step_id: String,
        /// Attempt number from the event.
        attempt: u32,
        /// Earlier reported cost.
        previous_usd: f64,
        /// New lower reported cost.
        reported_usd: f64,
    },
}

#[derive(Debug)]
struct StepPlan {
    id: String,
    task: String,
    input_templates: BTreeMap<String, Value>,
}

#[derive(Debug)]
enum StagePlan {
    Task { step: usize },
    Parallel { branches: Vec<Vec<usize>> },
}

#[derive(Debug, Clone)]
enum StepFailure {
    TemplateRender {
        message: String,
    },
    InputInvalid {
        errors: Vec<String>,
    },
    SchemaInvalid {
        errors: Vec<String>,
        attempts: u32,
    },
    AttemptFailed {
        attempt: u32,
        failure: AttemptFailure,
    },
    AttemptBudgetExceeded {
        attempt: u32,
        limit_usd: f64,
        spent_usd: f64,
    },
}

impl StepFailure {
    fn into_run_failure(self, step_id: &str) -> RunFailure {
        match self {
            Self::TemplateRender { message } => RunFailure::TemplateRender {
                step_id: step_id.to_owned(),
                message,
            },
            Self::InputInvalid { errors } => RunFailure::StepInputInvalid {
                step_id: step_id.to_owned(),
                errors,
            },
            Self::SchemaInvalid { errors, attempts } => RunFailure::SchemaInvalid {
                step_id: step_id.to_owned(),
                errors,
                attempts,
            },
            Self::AttemptFailed { attempt, failure } => RunFailure::AttemptFailed {
                step_id: step_id.to_owned(),
                attempt,
                failure,
            },
            Self::AttemptBudgetExceeded {
                attempt,
                limit_usd,
                spent_usd,
            } => RunFailure::AttemptBudgetExceeded {
                step_id: step_id.to_owned(),
                attempt,
                limit_usd,
                spent_usd,
            },
        }
    }
}

#[derive(Debug)]
enum StepStatus {
    Pending,
    Running { attempt: u32 },
    RetryPending { feedback: String },
    Succeeded,
    Failed(StepFailure),
    Cancelled,
}

#[derive(Debug)]
struct StepRuntime {
    status: StepStatus,
    resolved_inputs: Option<Value>,
    attempts_started: u32,
}

#[derive(Debug)]
struct TaskValidators {
    input: Validator,
    output: Validator,
}

#[derive(Debug)]
struct ActiveAttempt {
    usage: Usage,
}

enum StageCheck {
    Incomplete,
    Complete,
    Failed(RunFailure),
}

enum LaunchOutcome {
    Launched,
    NothingReady,
    InputFailed(StepFailure, String),
}

enum BudgetOverrun {
    None,
    Attempt {
        attempt: u32,
        limit_usd: f64,
        spent_usd: f64,
    },
    Run {
        limit_usd: f64,
        spent_usd: f64,
    },
}

/// Pure deterministic run state machine.
#[derive(Debug)]
pub struct RunEngine {
    max_concurrency: usize,
    max_run_budget_usd: f64,
    task_validators: BTreeMap<String, TaskValidators>,
    tasks: BTreeMap<String, Task>,
    inputs: Value,
    completed_outputs: BTreeMap<String, Value>,
    output_templates: BTreeMap<String, Value>,
    steps: Vec<StepRuntime>,
    step_plans: Vec<StepPlan>,
    step_lookup: BTreeMap<String, usize>,
    stages: Vec<StagePlan>,
    current_stage: usize,
    active: BTreeMap<usize, ActiveAttempt>,
    state: RunState,
    final_outputs: Option<Value>,
    spent_usd: f64,
    started: bool,
}

impl RunEngine {
    /// Construct an engine for a workflow, its task catalog and concrete inputs.
    ///
    /// This validates workflow inputs, referenced tasks and all JSON Schemas
    /// used by the run. It performs no I/O.
    pub fn new(
        workflow: Workflow,
        tasks: BTreeMap<String, Task>,
        inputs: Value,
    ) -> Result<Self, EngineError> {
        if workflow.steps.is_empty() {
            return Err(EngineError::InvalidWorkflow(
                "workflow must declare at least one stage".to_owned(),
            ));
        }
        if !workflow.limits.max_run_budget_usd.is_finite()
            || workflow.limits.max_run_budget_usd <= 0.0
        {
            return Err(EngineError::InvalidWorkflow(
                "maxRunBudgetUsd must be finite and greater than 0".to_owned(),
            ));
        }
        if workflow.limits.max_concurrency == 0 {
            return Err(EngineError::InvalidWorkflow(
                "maxConcurrency must be at least 1".to_owned(),
            ));
        }

        let input_validator = compile_validator(&workflow.inputs, "workflow inputs")?;
        let input_errors = validate(&input_validator, &inputs);
        if !input_errors.is_empty() {
            return Err(EngineError::InvalidInputs(input_errors.join("; ")));
        }

        let mut step_plans = Vec::new();
        let mut step_lookup = BTreeMap::new();
        let mut stages = Vec::new();
        let mut referenced_tasks = BTreeSet::new();

        for stage in &workflow.steps {
            match stage {
                Stage::Task(step) => {
                    let index = register_step(
                        step,
                        &mut step_plans,
                        &mut step_lookup,
                        &mut referenced_tasks,
                    )?;
                    stages.push(StagePlan::Task { step: index });
                }
                Stage::Parallel(parallel) => {
                    if parallel.parallel.len() < 2 {
                        return Err(EngineError::InvalidWorkflow(format!(
                            "parallel stage `{}` must declare at least two branches",
                            parallel.id
                        )));
                    }
                    let mut branches = Vec::new();
                    for branch in &parallel.parallel {
                        if branch.steps.is_empty() {
                            return Err(EngineError::InvalidWorkflow(format!(
                                "parallel branch `{}` must declare at least one step",
                                branch.id
                            )));
                        }
                        let mut indices = Vec::new();
                        for step in &branch.steps {
                            indices.push(register_step(
                                step,
                                &mut step_plans,
                                &mut step_lookup,
                                &mut referenced_tasks,
                            )?);
                        }
                        branches.push(indices);
                    }
                    stages.push(StagePlan::Parallel { branches });
                }
            }
        }

        let mut task_validators = BTreeMap::new();
        for name in &referenced_tasks {
            let Some(task) = tasks.get(name) else {
                let step = step_plans
                    .iter()
                    .find(|plan| plan.task == *name)
                    .map(|plan| plan.id.clone())
                    .unwrap_or_default();
                return Err(EngineError::UnknownTask {
                    step,
                    task: name.clone(),
                });
            };
            validate_task_limits(task, name)?;
            let input =
                compile_validator(&task.input_schema, &format!("task `{name}` inputSchema"))?;
            let output =
                compile_validator(&task.output_schema, &format!("task `{name}` outputSchema"))?;
            task_validators.insert(name.clone(), TaskValidators { input, output });
        }

        let steps = (0..step_plans.len())
            .map(|_| StepRuntime {
                status: StepStatus::Pending,
                resolved_inputs: None,
                attempts_started: 0,
            })
            .collect();
        let output_templates = workflow.outputs;

        Ok(Self {
            max_concurrency: usize::try_from(workflow.limits.max_concurrency).unwrap_or(usize::MAX),
            max_run_budget_usd: workflow.limits.max_run_budget_usd,
            task_validators,
            tasks,
            inputs,
            completed_outputs: BTreeMap::new(),
            output_templates,
            steps,
            step_plans,
            step_lookup,
            stages,
            current_stage: 0,
            active: BTreeMap::new(),
            state: RunState::Running,
            final_outputs: None,
            spent_usd: 0.0,
            started: false,
        })
    }

    /// Start the run and return the initial effects.
    pub fn start(&mut self) -> Result<Vec<Command>, EngineError> {
        if self.started {
            return Err(EngineError::AlreadyStarted);
        }
        self.started = true;
        let mut commands = Vec::new();
        self.pump(&mut commands);
        Ok(commands)
    }

    /// Apply one fact from the runtime and return the next effects.
    pub fn handle(&mut self, event: Event) -> Result<Vec<Command>, EngineError> {
        if !self.started {
            return Err(EngineError::NotStarted);
        }
        if self.state.is_terminal() {
            return Err(EngineError::RunTerminal);
        }

        let mut commands = Vec::new();
        match event {
            Event::AttemptCompleted(completed) => {
                self.on_completed(completed, &mut commands)?;
            }
            Event::AttemptFailed(failed) => {
                self.on_failed(failed, &mut commands)?;
            }
            Event::UsageReported(reported) => {
                self.on_usage_reported(reported, &mut commands)?;
            }
        }
        Ok(commands)
    }

    /// Request cooperative cancellation of the run.
    ///
    /// Cancelling an already terminal run is a no-op returning no commands.
    pub fn cancel(&mut self) -> Result<Vec<Command>, EngineError> {
        if !self.started {
            return Err(EngineError::NotStarted);
        }
        if self.state.is_terminal() {
            return Ok(Vec::new());
        }
        let mut commands = Vec::new();
        self.cancel_active(&mut commands);
        for step in &mut self.steps {
            if is_in_progress(&step.status) {
                step.status = StepStatus::Cancelled;
            }
        }
        self.state = RunState::Cancelled;
        self.final_outputs = None;
        Ok(commands)
    }

    /// Current serializable run snapshot.
    pub fn snapshot(&self) -> RunSnapshot {
        RunSnapshot {
            state: self.state.clone(),
            outputs: self.final_outputs.clone(),
            spent_usd: self.spent_usd,
            active_attempts: self
                .active
                .keys()
                .map(|&index| AttemptRef {
                    step_id: self.step_plans[index].id.clone(),
                    attempt: match &self.steps[index].status {
                        StepStatus::Running { attempt }
                        | StepStatus::Failed(StepFailure::AttemptBudgetExceeded {
                            attempt, ..
                        }) => *attempt,
                        _ => 0,
                    },
                })
                .collect(),
        }
    }

    /// Current run state.
    pub fn state(&self) -> &RunState {
        &self.state
    }

    /// True once the run has succeeded, failed or been cancelled.
    pub fn is_terminal(&self) -> bool {
        self.state.is_terminal()
    }

    fn pump(&mut self, commands: &mut Vec<Command>) {
        if self.state.is_terminal() {
            return;
        }

        loop {
            match self.current_stage_check() {
                StageCheck::Failed(failure) => {
                    self.fail_run(failure, commands);
                    return;
                }
                StageCheck::Complete => {
                    if self.current_stage + 1 >= self.stages.len() {
                        self.finish_success(commands);
                        return;
                    }
                    self.current_stage += 1;
                    continue;
                }
                StageCheck::Incomplete => {}
            }

            match self.launch_ready(commands) {
                LaunchOutcome::Launched | LaunchOutcome::NothingReady => return,
                LaunchOutcome::InputFailed(failure, step_id) => {
                    self.fail_run(failure.into_run_failure(&step_id), commands);
                    return;
                }
            }
        }
    }

    fn current_stage_check(&self) -> StageCheck {
        match &self.stages[self.current_stage] {
            StagePlan::Task { step } => match &self.steps[*step].status {
                StepStatus::Succeeded => StageCheck::Complete,
                StepStatus::Failed(failure) => {
                    StageCheck::Failed(failure.clone().into_run_failure(&self.step_plans[*step].id))
                }
                _ => StageCheck::Incomplete,
            },
            StagePlan::Parallel { branches } => {
                let mut all_succeeded = true;
                for branch in branches {
                    for step in branch {
                        match &self.steps[*step].status {
                            StepStatus::Failed(failure) => {
                                return StageCheck::Failed(
                                    failure.clone().into_run_failure(&self.step_plans[*step].id),
                                );
                            }
                            StepStatus::Succeeded => {}
                            _ => all_succeeded = false,
                        }
                    }
                }
                if all_succeeded {
                    StageCheck::Complete
                } else {
                    StageCheck::Incomplete
                }
            }
        }
    }

    fn launch_ready(&mut self, commands: &mut Vec<Command>) -> LaunchOutcome {
        let slots = self.max_concurrency.saturating_sub(self.active.len());
        if slots == 0 {
            return LaunchOutcome::NothingReady;
        }

        let mut candidates = Vec::new();
        match &self.stages[self.current_stage] {
            StagePlan::Task { step } => {
                if !self.active.contains_key(step)
                    && matches!(
                        self.steps[*step].status,
                        StepStatus::Pending | StepStatus::RetryPending { .. }
                    )
                {
                    candidates.push(*step);
                }
            }
            StagePlan::Parallel { branches } => {
                'branches: for branch in branches {
                    for &step in branch {
                        match &self.steps[step].status {
                            StepStatus::Succeeded => continue,
                            StepStatus::Pending | StepStatus::RetryPending { .. } => {
                                if !self.active.contains_key(&step) {
                                    candidates.push(step);
                                }
                                if candidates.len() >= slots {
                                    break 'branches;
                                }
                                break;
                            }
                            StepStatus::Running { .. }
                            | StepStatus::Failed(_)
                            | StepStatus::Cancelled => break,
                        }
                    }
                }
            }
        }

        if candidates.is_empty() {
            return LaunchOutcome::NothingReady;
        }

        // Prepare every candidate before mutating status or emitting commands
        // so an input error cannot leave half a batch of new attempts running.
        let mut prepared = Vec::with_capacity(candidates.len());
        for index in candidates {
            match self.prepare_step(index) {
                Ok(inputs) => prepared.push((index, inputs)),
                Err(failure) => {
                    let step_id = self.step_plans[index].id.clone();
                    return LaunchOutcome::InputFailed(failure, step_id);
                }
            }
        }

        for (index, inputs) in prepared {
            self.start_step(index, inputs, commands);
        }
        LaunchOutcome::Launched
    }

    fn prepare_step(&mut self, index: usize) -> Result<Value, StepFailure> {
        if let Some(resolved) = &self.steps[index].resolved_inputs {
            return Ok(resolved.clone());
        }

        let template = Value::Object(
            self.step_plans[index]
                .input_templates
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        );
        let rendered =
            render_value(&template, &self.inputs, &self.completed_outputs).map_err(|error| {
                StepFailure::TemplateRender {
                    message: error.to_string(),
                }
            })?;
        let task_name = &self.step_plans[index].task;
        let validator = &self
            .task_validators
            .get(task_name)
            .expect("referenced task validators are built in new")
            .input;
        let errors = validate(validator, &rendered);
        if !errors.is_empty() {
            return Err(StepFailure::InputInvalid { errors });
        }
        self.steps[index].resolved_inputs = Some(rendered.clone());
        Ok(rendered)
    }

    fn start_step(&mut self, index: usize, inputs: Value, commands: &mut Vec<Command>) {
        let step_id = self.step_plans[index].id.clone();
        let task_name = self.step_plans[index].task.clone();
        let mode = match &self.steps[index].status {
            StepStatus::Pending => AttemptMode::Fresh,
            StepStatus::RetryPending { feedback } => AttemptMode::Resume {
                feedback: feedback.clone(),
            },
            _ => return,
        };
        let attempt = self.steps[index].attempts_started + 1;
        self.steps[index].attempts_started = attempt;
        self.steps[index].status = StepStatus::Running { attempt };
        let task = self
            .tasks
            .get(&task_name)
            .expect("referenced task is present in the catalog");
        let start = StartAttempt {
            step_id: step_id.clone(),
            task: task_name,
            attempt,
            inputs,
            mode,
            timeout_seconds: task.limits.timeout_seconds,
            max_budget_usd: task.limits.max_budget_usd,
        };
        self.active.insert(
            index,
            ActiveAttempt {
                usage: Usage::zero(),
            },
        );
        commands.push(Command::StartAttempt(start));
    }

    fn on_completed(
        &mut self,
        completed: AttemptCompleted,
        commands: &mut Vec<Command>,
    ) -> Result<(), EngineError> {
        let index = self.active_index(&completed.step_id, completed.attempt)?;
        let overrun = self.reconcile_usage(
            index,
            &completed.step_id,
            completed.attempt,
            &completed.usage,
        )?;
        self.active.remove(&index);

        match overrun {
            BudgetOverrun::Run {
                limit_usd,
                spent_usd,
            } => {
                self.fail_run(
                    RunFailure::RunBudgetExceeded {
                        limit_usd,
                        spent_usd,
                    },
                    commands,
                );
                return Ok(());
            }
            BudgetOverrun::Attempt {
                attempt,
                limit_usd,
                spent_usd,
            } => {
                self.steps[index].status = StepStatus::Failed(StepFailure::AttemptBudgetExceeded {
                    attempt,
                    limit_usd,
                    spent_usd,
                });
                let step_id = self.step_plans[index].id.clone();
                self.fail_run(
                    RunFailure::AttemptBudgetExceeded {
                        step_id,
                        attempt,
                        limit_usd,
                        spent_usd,
                    },
                    commands,
                );
                return Ok(());
            }
            BudgetOverrun::None => {}
        }

        // Apply the output validation before mutating state so both validators
        // and retry policy come from immutable task data.
        let task_name = self.step_plans[index].task.clone();
        let errors = validate(
            &self
                .task_validators
                .get(&task_name)
                .expect("task validators exist")
                .output,
            &completed.output,
        );
        let task = self
            .tasks
            .get(&task_name)
            .expect("referenced task exists in catalog");

        if errors.is_empty() {
            self.steps[index].status = StepStatus::Succeeded;
            self.completed_outputs
                .insert(completed.step_id, completed.output);
        } else {
            let attempts_started = self.steps[index].attempts_started;
            let can_retry = task.retry.max > 0
                && task.retry.on.contains(&RetryCondition::SchemaInvalid)
                && attempts_started <= task.retry.max;
            if can_retry {
                self.steps[index].status = StepStatus::RetryPending {
                    feedback: schema_feedback(&errors),
                };
            } else {
                self.steps[index].status = StepStatus::Failed(StepFailure::SchemaInvalid {
                    errors,
                    attempts: attempts_started,
                });
            }
        }

        self.pump(commands);
        Ok(())
    }

    fn on_failed(
        &mut self,
        failed: AttemptFailed,
        commands: &mut Vec<Command>,
    ) -> Result<(), EngineError> {
        let index = self.active_index(&failed.step_id, failed.attempt)?;
        let mut overrun = BudgetOverrun::None;
        if let Some(usage) = &failed.usage {
            overrun = self.reconcile_usage(index, &failed.step_id, failed.attempt, usage)?;
        }
        self.active.remove(&index);

        match overrun {
            BudgetOverrun::Run {
                limit_usd,
                spent_usd,
            } => {
                self.fail_run(
                    RunFailure::RunBudgetExceeded {
                        limit_usd,
                        spent_usd,
                    },
                    commands,
                );
                return Ok(());
            }
            BudgetOverrun::Attempt {
                attempt,
                limit_usd,
                spent_usd,
            } => {
                self.steps[index].status = StepStatus::Failed(StepFailure::AttemptBudgetExceeded {
                    attempt,
                    limit_usd,
                    spent_usd,
                });
                let step_id = self.step_plans[index].id.clone();
                self.fail_run(
                    RunFailure::AttemptBudgetExceeded {
                        step_id,
                        attempt,
                        limit_usd,
                        spent_usd,
                    },
                    commands,
                );
                return Ok(());
            }
            BudgetOverrun::None => {}
        }

        self.steps[index].status = StepStatus::Failed(StepFailure::AttemptFailed {
            attempt: failed.attempt,
            failure: failed.failure,
        });
        self.pump(commands);
        Ok(())
    }

    fn on_usage_reported(
        &mut self,
        reported: UsageReported,
        commands: &mut Vec<Command>,
    ) -> Result<(), EngineError> {
        let index = self.active_index(&reported.step_id, reported.attempt)?;
        match self.reconcile_usage(index, &reported.step_id, reported.attempt, &reported.usage)? {
            BudgetOverrun::None => Ok(()),
            BudgetOverrun::Run {
                limit_usd,
                spent_usd,
            } => {
                self.fail_run(
                    RunFailure::RunBudgetExceeded {
                        limit_usd,
                        spent_usd,
                    },
                    commands,
                );
                Ok(())
            }
            BudgetOverrun::Attempt {
                attempt,
                limit_usd,
                spent_usd,
            } => {
                self.steps[index].status = StepStatus::Failed(StepFailure::AttemptBudgetExceeded {
                    attempt,
                    limit_usd,
                    spent_usd,
                });
                let step_id = self.step_plans[index].id.clone();
                self.fail_run(
                    RunFailure::AttemptBudgetExceeded {
                        step_id,
                        attempt,
                        limit_usd,
                        spent_usd,
                    },
                    commands,
                );
                Ok(())
            }
        }
    }

    fn active_index(&self, step_id: &str, attempt: u32) -> Result<usize, EngineError> {
        let inactive = || EngineError::InactiveAttempt {
            step_id: step_id.to_owned(),
            attempt,
        };
        let Some(&index) = self.step_lookup.get(step_id) else {
            return Err(inactive());
        };
        if !self.active.contains_key(&index) {
            return Err(inactive());
        }
        match &self.steps[index].status {
            StepStatus::Running {
                attempt: running_attempt,
            } if *running_attempt == attempt => Ok(index),
            _ => Err(inactive()),
        }
    }

    fn reconcile_usage(
        &mut self,
        index: usize,
        step_id: &str,
        attempt: u32,
        reported: &Usage,
    ) -> Result<BudgetOverrun, EngineError> {
        reported
            .validate()
            .map_err(|message| EngineError::InvalidUsage {
                step_id: step_id.to_owned(),
                attempt,
                message,
            })?;

        let Some(active) = self.active.get_mut(&index) else {
            return Err(EngineError::InactiveAttempt {
                step_id: step_id.to_owned(),
                attempt,
            });
        };
        let previous = active.usage.cost_usd;
        if reported.cost_usd < previous {
            return Err(EngineError::UsageDecreased {
                step_id: step_id.to_owned(),
                attempt,
                previous_usd: previous,
                reported_usd: reported.cost_usd,
            });
        }
        active.usage = reported.clone();

        let adjusted = self.spent_usd + (reported.cost_usd - previous);
        if !adjusted.is_finite() {
            return Err(EngineError::InvalidUsage {
                step_id: step_id.to_owned(),
                attempt,
                message: "accumulated run spend is not finite".to_owned(),
            });
        }
        self.spent_usd = adjusted;

        if self.spent_usd > self.max_run_budget_usd {
            return Ok(BudgetOverrun::Run {
                limit_usd: self.max_run_budget_usd,
                spent_usd: self.spent_usd,
            });
        }

        let task_name = &self.step_plans[index].task;
        let limit_usd = self
            .tasks
            .get(task_name)
            .expect("referenced task exists in catalog")
            .limits
            .max_budget_usd;
        if reported.cost_usd > limit_usd {
            return Ok(BudgetOverrun::Attempt {
                attempt,
                limit_usd,
                spent_usd: reported.cost_usd,
            });
        }
        Ok(BudgetOverrun::None)
    }

    fn finish_success(&mut self, commands: &mut Vec<Command>) {
        let templates = Value::Object(
            self.output_templates
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        );
        match render_value(&templates, &self.inputs, &self.completed_outputs) {
            Ok(outputs) => {
                self.state = RunState::Succeeded;
                self.final_outputs = Some(outputs);
                self.active.clear();
            }
            Err(error) => {
                let failure = RunFailure::TemplateRender {
                    step_id: "outputs".to_owned(),
                    message: error.to_string(),
                };
                self.fail_run(failure, commands);
            }
        }
    }

    fn fail_run(&mut self, reason: RunFailure, commands: &mut Vec<Command>) {
        self.cancel_active(commands);
        for step in &mut self.steps {
            if is_in_progress(&step.status) {
                step.status = StepStatus::Cancelled;
            }
        }
        self.state = RunState::Failed { reason };
        self.final_outputs = None;
    }

    fn cancel_active(&mut self, commands: &mut Vec<Command>) {
        let active = std::mem::take(&mut self.active);
        for index in active.into_keys() {
            let Some(attempt) = self.running_attempt(index) else {
                continue;
            };
            debug_assert_eq!(self.steps[index].attempts_started, attempt);
            commands.push(Command::CancelAttempt(CancelAttempt {
                step_id: self.step_plans[index].id.clone(),
                attempt,
            }));
        }
    }

    fn running_attempt(&self, index: usize) -> Option<u32> {
        match &self.steps[index].status {
            StepStatus::Running { attempt } => Some(*attempt),
            StepStatus::Failed(StepFailure::AttemptBudgetExceeded { attempt, .. }) => {
                Some(*attempt)
            }
            _ => None,
        }
    }
}

fn register_step(
    step: &gru_spec::TaskStep,
    plans: &mut Vec<StepPlan>,
    lookup: &mut BTreeMap<String, usize>,
    referenced_tasks: &mut BTreeSet<String>,
) -> Result<usize, EngineError> {
    if lookup.contains_key(&step.id) {
        return Err(EngineError::InvalidWorkflow(format!(
            "duplicate step identifier `{}`",
            step.id
        )));
    }
    let index = plans.len();
    lookup.insert(step.id.clone(), index);
    referenced_tasks.insert(step.task.clone());
    plans.push(StepPlan {
        id: step.id.clone(),
        task: step.task.clone(),
        input_templates: step.inputs.clone(),
    });
    Ok(index)
}

fn validate_task_limits(task: &Task, name: &str) -> Result<(), EngineError> {
    if task.limits.timeout_seconds == 0 || task.limits.timeout_seconds > MAX_TIMEOUT_SECONDS {
        return Err(EngineError::InvalidWorkflow(format!(
            "task `{name}` timeoutSeconds must be between 1 and {MAX_TIMEOUT_SECONDS}"
        )));
    }
    if !task.limits.max_budget_usd.is_finite() || task.limits.max_budget_usd <= 0.0 {
        return Err(EngineError::InvalidWorkflow(format!(
            "task `{name}` maxBudgetUsd must be finite and greater than 0"
        )));
    }
    if task.retry.max > MAX_RETRIES {
        return Err(EngineError::InvalidWorkflow(format!(
            "task `{name}` retry.max must be at most {MAX_RETRIES}"
        )));
    }
    Ok(())
}

fn compile_validator(schema: &Value, owner: &str) -> Result<Validator, EngineError> {
    jsonschema::validator_for(schema).map_err(|error| EngineError::InvalidSchema {
        owner: owner.to_owned(),
        message: error.to_string(),
    })
}

fn validate(validator: &Validator, instance: &Value) -> Vec<String> {
    let mut errors = validator
        .iter_errors(instance)
        .map(|error| {
            let pointer = error.instance_path().to_string();
            let location = if pointer.is_empty() {
                "$".to_owned()
            } else {
                format!("${pointer}")
            };
            format!("{location}: {error}")
        })
        .collect::<Vec<_>>();
    errors.sort();
    errors
}

fn schema_feedback(errors: &[String]) -> String {
    let mut feedback = String::from(
        "The previous output failed JSON Schema validation. Fix the reported issues and return a corrected JSON object that matches the required schema:\n",
    );
    for error in errors {
        feedback.push_str("- ");
        feedback.push_str(error);
        feedback.push('\n');
    }
    feedback
}

fn is_in_progress(status: &StepStatus) -> bool {
    matches!(
        status,
        StepStatus::Pending | StepStatus::Running { .. } | StepStatus::RetryPending { .. }
    )
}
