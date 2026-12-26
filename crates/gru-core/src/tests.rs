use std::collections::BTreeMap;

use gru_spec::{
    API_VERSION, Backend, Branch, ParallelStage, RetryCondition, RetryPolicy, Stage, TASK_KIND,
    Task, TaskLimits, TaskStep, ToolsConfig, WORKFLOW_KIND, Workflow, WorkflowLimits,
};
use proptest::prelude::*;
use serde_json::{Value, json};

use super::*;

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

fn task_with(name: &str, retry_max: u32, max_budget: f64) -> Task {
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
            max_budget_usd: max_budget,
        },
        retry: RetryPolicy {
            max: retry_max,
            on: vec![RetryCondition::SchemaInvalid],
        },
    }
}

fn task(name: &str) -> Task {
    task_with(name, 0, 10.0)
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

fn task_step(id: &str, task: &str) -> Stage {
    Stage::Task(step(id, task))
}

fn parallel_stage(id: &str, branches: &[(&str, &[(&str, &str)])]) -> Stage {
    Stage::Parallel(ParallelStage {
        id: id.to_owned(),
        parallel: branches
            .iter()
            .map(|(branch_id, steps)| Branch {
                id: (*branch_id).to_owned(),
                steps: steps
                    .iter()
                    .map(|(step_id, task_name)| step(step_id, task_name))
                    .collect(),
            })
            .collect(),
    })
}

fn workflow(steps: Vec<Stage>, max_budget: f64, max_concurrency: u32) -> Workflow {
    Workflow {
        schema: None,
        api_version: API_VERSION.to_owned(),
        kind: WORKFLOW_KIND.to_owned(),
        name: "test-workflow".to_owned(),
        description: None,
        inputs: object_schema(),
        steps,
        outputs: BTreeMap::new(),
        limits: WorkflowLimits {
            max_run_budget_usd: max_budget,
            max_concurrency,
        },
    }
}

fn single_stage_engine(workflow: Workflow, tasks: &[Task]) -> RunEngine {
    RunEngine::new(workflow, catalog(tasks), json!({})).unwrap()
}

fn started(mut engine: RunEngine) -> (RunEngine, Vec<Command>) {
    let commands = engine.start().unwrap();
    (engine, commands)
}

fn start_commands(commands: &[Command]) -> Vec<&StartAttempt> {
    commands
        .iter()
        .filter_map(|command| match command {
            Command::StartAttempt(start) => Some(start),
            Command::CancelAttempt(_) => None,
        })
        .collect()
}

fn cancel_commands(commands: &[Command]) -> Vec<(&str, u32)> {
    commands
        .iter()
        .filter_map(|command| match command {
            Command::CancelAttempt(cancel) => Some((cancel.step_id.as_str(), cancel.attempt)),
            Command::StartAttempt(_) => None,
        })
        .collect()
}

fn completed(step_id: &str, attempt: u32, output: Value, cost_usd: f64) -> Event {
    Event::AttemptCompleted(AttemptCompleted {
        step_id: step_id.to_owned(),
        attempt,
        output,
        usage: Usage::new(10, 5, cost_usd),
    })
}

fn failed(step_id: &str, attempt: u32, failure: AttemptFailure) -> Event {
    Event::AttemptFailed(AttemptFailed {
        step_id: step_id.to_owned(),
        attempt,
        failure,
        usage: None,
    })
}

#[test]
fn sequential_run_succeeds_and_renders_outputs() {
    let mut workflow = workflow(vec![task_step("plan", "plan-task")], 5.0, 2);
    workflow.inputs = json!({
        "type": "object",
        "required": ["ticket"],
        "properties": { "ticket": { "type": "string" } }
    });
    task_step_mut(&mut workflow.steps[0])
        .inputs
        .insert("ticket".to_owned(), json!("${{ inputs.ticket }}"));
    workflow
        .outputs
        .insert("value".to_owned(), json!("${{ steps.plan.output.value }}"));
    workflow
        .outputs
        .insert("ticket".to_owned(), json!("${{ inputs.ticket }}"));

    let mut task = task("plan-task");
    task.input_schema = json!({
        "type": "object",
        "required": ["ticket"],
        "properties": { "ticket": { "type": "string" } }
    });
    task.limits.timeout_seconds = 90;
    task.limits.max_budget_usd = 1.25;

    let mut engine =
        RunEngine::new(workflow, catalog(&[task]), json!({"ticket": "GRU-1"})).unwrap();
    let commands = engine.start().unwrap();
    assert_eq!(commands.len(), 1);
    let start = start_commands(&commands)[0];
    assert_eq!(start.step_id, "plan");
    assert_eq!(start.task, "plan-task");
    assert_eq!(start.attempt, 1);
    assert_eq!(start.mode, AttemptMode::Fresh);
    assert_eq!(start.inputs, json!({"ticket": "GRU-1"}));
    assert_eq!(start.timeout_seconds, 90);
    assert_eq!(start.max_budget_usd, 1.25);
    assert_eq!(engine.snapshot().active_attempts.len(), 1);

    let next = engine
        .handle(completed("plan", 1, json!({"value": 7}), 0.25))
        .unwrap();
    assert!(next.is_empty());
    assert_eq!(engine.state(), &RunState::Succeeded);
    assert!(engine.is_terminal());
    let snapshot = engine.snapshot();
    assert_eq!(
        snapshot.outputs,
        Some(json!({"value": 7, "ticket": "GRU-1"}))
    );
    assert_eq!(snapshot.spent_usd, 0.25);
    assert!(snapshot.active_attempts.is_empty());
    assert_eq!(engine.cancel().unwrap(), Vec::<Command>::new());
}

fn task_step_mut(stage: &mut Stage) -> &mut TaskStep {
    match stage {
        Stage::Task(step) => step,
        Stage::Parallel(_) => panic!("expected task stage"),
    }
}

#[test]
fn workflow_inputs_are_validated_before_starting() {
    let mut workflow = workflow(vec![task_step("plan", "plan-task")], 5.0, 2);
    workflow.inputs = json!({
        "type": "object",
        "required": ["ticket"],
        "properties": { "ticket": { "type": "string" } }
    });
    let error = RunEngine::new(workflow.clone(), catalog(&[task("plan-task")]), json!({}))
        .err()
        .unwrap();
    match error {
        EngineError::InvalidInputs(message) => assert!(message.contains("ticket")),
        other => panic!("unexpected error: {other:?}"),
    }

    let error = RunEngine::new(
        workflow,
        catalog(&[task("plan-task")]),
        json!({"ticket": 5}),
    )
    .err()
    .unwrap();
    assert!(matches!(error, EngineError::InvalidInputs(_)));
}

#[test]
fn construction_rejects_invalid_structure_catalog_and_schemas() {
    let empty = workflow(vec![], 1.0, 1);
    assert!(matches!(
        RunEngine::new(empty, catalog(&[]), json!({})),
        Err(EngineError::InvalidWorkflow(_))
    ));

    let bad_budget = workflow(vec![task_step("a", "a-task")], 0.0, 1);
    assert!(matches!(
        RunEngine::new(bad_budget, catalog(&[task("a-task")]), json!({})),
        Err(EngineError::InvalidWorkflow(_))
    ));

    let bad_concurrency = workflow(vec![task_step("a", "a-task")], 1.0, 0);
    assert!(matches!(
        RunEngine::new(bad_concurrency, catalog(&[task("a-task")]), json!({})),
        Err(EngineError::InvalidWorkflow(_))
    ));

    let one_branch = Stage::Parallel(ParallelStage {
        id: "fan".to_owned(),
        parallel: vec![Branch {
            id: "only".to_owned(),
            steps: vec![step("a", "a-task")],
        }],
    });
    assert!(matches!(
        RunEngine::new(
            workflow(vec![one_branch], 1.0, 2),
            catalog(&[task("a-task")]),
            json!({})
        ),
        Err(EngineError::InvalidWorkflow(_))
    ));

    let empty_branch = Stage::Parallel(ParallelStage {
        id: "fan".to_owned(),
        parallel: vec![
            Branch {
                id: "left".to_owned(),
                steps: vec![],
            },
            Branch {
                id: "right".to_owned(),
                steps: vec![step("a", "a-task")],
            },
        ],
    });
    assert!(matches!(
        RunEngine::new(
            workflow(vec![empty_branch], 1.0, 2),
            catalog(&[task("a-task")]),
            json!({})
        ),
        Err(EngineError::InvalidWorkflow(_))
    ));

    let duplicate_steps = workflow(
        vec![
            task_step("dup", "a-task"),
            parallel_stage(
                "fan",
                &[
                    ("left", &[("dup", "a-task")]),
                    ("right", &[("b", "a-task")]),
                ],
            ),
        ],
        1.0,
        2,
    );
    assert!(matches!(
        RunEngine::new(duplicate_steps, catalog(&[task("a-task")]), json!({})),
        Err(EngineError::InvalidWorkflow(_))
    ));

    let missing_task = workflow(vec![task_step("a", "unknown")], 1.0, 1);
    assert!(matches!(
        RunEngine::new(missing_task, catalog(&[]), json!({})),
        Err(EngineError::UnknownTask { .. })
    ));

    let bad_task_timeout = {
        let mut task = task("a-task");
        task.limits.timeout_seconds = 0;
        task
    };
    assert!(matches!(
        RunEngine::new(
            workflow(vec![task_step("a", "a-task")], 1.0, 1),
            catalog(&[bad_task_timeout]),
            json!({})
        ),
        Err(EngineError::InvalidWorkflow(_))
    ));

    let bad_task_budget = {
        let mut task = task("a-task");
        task.limits.max_budget_usd = 0.0;
        task
    };
    assert!(matches!(
        RunEngine::new(
            workflow(vec![task_step("a", "a-task")], 1.0, 1),
            catalog(&[bad_task_budget]),
            json!({})
        ),
        Err(EngineError::InvalidWorkflow(_))
    ));

    let too_many_retries = {
        let mut task = task("a-task");
        task.retry.max = 11;
        task
    };
    assert!(matches!(
        RunEngine::new(
            workflow(vec![task_step("a", "a-task")], 1.0, 1),
            catalog(&[too_many_retries]),
            json!({})
        ),
        Err(EngineError::InvalidWorkflow(_))
    ));

    let bad_schema = {
        let mut task = task("a-task");
        task.output_schema = json!({"type": "not-a-json-type"});
        task
    };
    assert!(matches!(
        RunEngine::new(
            workflow(vec![task_step("a", "a-task")], 1.0, 1),
            catalog(&[bad_schema]),
            json!({})
        ),
        Err(EngineError::InvalidSchema { .. })
    ));
}

#[test]
fn schema_invalid_retries_resume_with_feedback() {
    let engine = single_stage_engine(
        workflow(vec![task_step("work", "work-task")], 5.0, 2),
        &[task_with("work-task", 2, 5.0)],
    );
    let (mut engine, commands) = started(engine);
    assert_eq!(start_commands(&commands)[0].mode, AttemptMode::Fresh);

    let retry_commands = engine
        .handle(completed("work", 1, json!({"value": "wrong"}), 0.1))
        .unwrap();
    let starts = start_commands(&retry_commands);
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0].attempt, 2);
    match &starts[0].mode {
        AttemptMode::Resume { feedback } => {
            assert!(feedback.contains("value"));
            assert!(feedback.contains("integer"));
            assert!(feedback.contains("corrected JSON object"));
        }
        AttemptMode::Fresh => panic!("retry must resume the same session"),
    }
    assert_eq!(engine.snapshot().active_attempts.len(), 1);
    assert_eq!(engine.snapshot().active_attempts[0].attempt, 2);

    let final_commands = engine
        .handle(completed("work", 2, json!({"value": 9}), 0.2))
        .unwrap();
    assert!(final_commands.is_empty());
    assert_eq!(engine.state(), &RunState::Succeeded);
    assert_eq!(engine.snapshot().outputs, Some(json!({})),);
    assert!((engine.snapshot().spent_usd - 0.3).abs() < 1e-12);
}

#[test]
fn retry_exhaustion_fails_run_and_stops_later_stages() {
    let engine = single_stage_engine(
        workflow(
            vec![
                task_step("first", "retry-task"),
                task_step("later", "retry-task"),
            ],
            5.0,
            1,
        ),
        &[task_with("retry-task", 1, 5.0)],
    );
    let (mut engine, _) = started(engine);
    let retry_commands = engine
        .handle(completed("first", 1, json!({"value": "bad"}), 0.1))
        .unwrap();
    assert_eq!(start_commands(&retry_commands)[0].attempt, 2);

    let commands = engine
        .handle(completed("first", 2, json!({"value": "still bad"}), 0.1))
        .unwrap();
    assert!(commands.is_empty());
    match engine.state() {
        RunState::Failed {
            reason:
                RunFailure::SchemaInvalid {
                    step_id,
                    errors,
                    attempts,
                },
        } => {
            assert_eq!(step_id, "first");
            assert_eq!(*attempts, 2);
            assert!(!errors.is_empty());
        }
        other => panic!("unexpected state: {other:?}"),
    }
    assert!(engine.snapshot().active_attempts.is_empty());
}

#[test]
fn retry_requires_schema_invalid_condition() {
    let mut task = task_with("retry-task", 2, 5.0);
    task.retry.on.clear();
    let engine = single_stage_engine(
        workflow(vec![task_step("first", "retry-task")], 5.0, 1),
        &[task],
    );
    let (mut engine, _) = started(engine);
    let commands = engine
        .handle(completed("first", 1, json!({"value": "bad"}), 0.0))
        .unwrap();
    assert!(commands.is_empty());
    assert!(matches!(
        engine.state(),
        RunState::Failed {
            reason: RunFailure::SchemaInvalid { attempts: 1, .. }
        }
    ));
}

#[test]
fn non_schema_attempt_failures_are_never_retried() {
    for failure in [
        AttemptFailure::Backend {
            message: "exit 1".to_owned(),
        },
        AttemptFailure::Timeout,
        AttemptFailure::Protocol {
            message: "truncated".to_owned(),
        },
        AttemptFailure::Cancelled,
    ] {
        let engine = single_stage_engine(
            workflow(vec![task_step("work", "retry-task")], 5.0, 1),
            &[task_with("retry-task", 5, 5.0)],
        );
        let (mut engine, _) = started(engine);
        let commands = engine.handle(failed("work", 1, failure.clone())).unwrap();
        assert!(commands.is_empty());
        match engine.state() {
            RunState::Failed {
                reason:
                    RunFailure::AttemptFailed {
                        step_id,
                        attempt,
                        failure: recorded,
                    },
            } => {
                assert_eq!(step_id, "work");
                assert_eq!(*attempt, 1);
                assert_eq!(recorded, &failure);
            }
            other => panic!("unexpected state: {other:?}"),
        }
    }
}

#[test]
fn parallel_barrier_waits_for_every_branch_then_runs_next_stage() {
    let engine = single_stage_engine(
        workflow(
            vec![
                parallel_stage(
                    "fan",
                    &[
                        ("left", &[("a1", "t"), ("a2", "t")]),
                        ("right", &[("b1", "t")]),
                    ],
                ),
                task_step("after", "t"),
            ],
            5.0,
            2,
        ),
        &[task("t")],
    );
    let (mut engine, commands) = started(engine);
    let starts = start_commands(&commands);
    assert_eq!(
        starts
            .iter()
            .map(|start| start.step_id.as_str())
            .collect::<Vec<_>>(),
        vec!["a1", "b1"]
    );

    let commands = engine
        .handle(completed("a1", 1, json!({"value": 1}), 0.0))
        .unwrap();
    assert_eq!(
        start_commands(&commands)
            .iter()
            .map(|start| start.step_id.as_str())
            .collect::<Vec<_>>(),
        vec!["a2"]
    );

    let commands = engine
        .handle(completed("b1", 1, json!({"value": 2}), 0.0))
        .unwrap();
    assert!(commands.is_empty(), "a2 is still running");

    let commands = engine
        .handle(completed("a2", 1, json!({"value": 3}), 0.0))
        .unwrap();
    assert_eq!(
        start_commands(&commands)
            .iter()
            .map(|start| start.step_id.as_str())
            .collect::<Vec<_>>(),
        vec!["after"]
    );

    let commands = engine
        .handle(completed("after", 1, json!({"value": 4}), 0.0))
        .unwrap();
    assert!(commands.is_empty());
    assert_eq!(engine.state(), &RunState::Succeeded);
}

#[test]
fn parallel_branch_failure_cancels_siblings_and_cancels_retries() {
    let engine = single_stage_engine(
        workflow(
            vec![
                parallel_stage(
                    "fan",
                    &[
                        ("left", &[("a1", "t")]),
                        ("right", &[("b1", "t"), ("b2", "t")]),
                    ],
                ),
                task_step("after", "t"),
            ],
            5.0,
            2,
        ),
        &[task_with("t", 1, 5.0)],
    );
    let (mut engine, commands) = started(engine);
    assert_eq!(start_commands(&commands).len(), 2);

    let commands = engine
        .handle(completed("a1", 1, json!({"value": "bad"}), 0.1))
        .unwrap();
    assert_eq!(
        start_commands(&commands)
            .iter()
            .map(|start| start.step_id.as_str())
            .collect::<Vec<_>>(),
        vec!["a1"]
    );

    let commands = engine
        .handle(failed(
            "a1",
            2,
            AttemptFailure::Backend {
                message: "boom".to_owned(),
            },
        ))
        .unwrap();
    assert_eq!(cancel_commands(&commands), vec![("b1", 1)]);
    assert!(matches!(
        engine.state(),
        RunState::Failed {
            reason: RunFailure::AttemptFailed { step_id, attempt: 2, .. }
        } if step_id == "a1"
    ));
    assert!(engine.snapshot().active_attempts.is_empty());
}

#[test]
fn timeout_fails_parallel_stage_and_cancels_sibling() {
    let engine = single_stage_engine(
        workflow(
            vec![parallel_stage(
                "fan",
                &[("left", &[("a", "t")]), ("right", &[("b", "t")])],
            )],
            5.0,
            2,
        ),
        &[task("t")],
    );
    let (mut engine, _) = started(engine);
    let commands = engine
        .handle(failed("b", 1, AttemptFailure::Timeout))
        .unwrap();
    assert_eq!(cancel_commands(&commands), vec![("a", 1)]);
    assert!(matches!(
        engine.state(),
        RunState::Failed {
            reason: RunFailure::AttemptFailed {
                step_id,
                failure: AttemptFailure::Timeout,
                ..
            }
        } if step_id == "b"
    ));
}

#[test]
fn max_concurrency_limits_parallel_start_attempts() {
    let engine = single_stage_engine(
        workflow(
            vec![parallel_stage(
                "fan",
                &[
                    ("a", &[("a1", "t")]),
                    ("b", &[("b1", "t")]),
                    ("c", &[("c1", "t")]),
                ],
            )],
            5.0,
            2,
        ),
        &[task("t")],
    );
    let (mut engine, commands) = started(engine);
    assert_eq!(
        start_commands(&commands)
            .iter()
            .map(|start| start.step_id.as_str())
            .collect::<Vec<_>>(),
        vec!["a1", "b1"]
    );
    assert_eq!(engine.snapshot().active_attempts.len(), 2);

    let commands = engine
        .handle(completed("a1", 1, json!({"value": 1}), 0.0))
        .unwrap();
    // Branch order gives branch a no further work, so branch c fills the slot.
    assert_eq!(
        start_commands(&commands)
            .iter()
            .map(|start| start.step_id.as_str())
            .collect::<Vec<_>>(),
        vec!["c1"]
    );
    assert_eq!(engine.snapshot().active_attempts.len(), 2);

    engine
        .handle(completed("b1", 1, json!({"value": 2}), 0.0))
        .unwrap();
    engine
        .handle(completed("c1", 1, json!({"value": 3}), 0.0))
        .unwrap();
    assert_eq!(engine.state(), &RunState::Succeeded);
}

#[test]
fn step_inputs_are_rendered_and_validated_before_spawning() {
    let mut workflow = workflow(vec![task_step("plan", "plan-task")], 5.0, 1);
    workflow.inputs = json!({
        "type": "object",
        "required": ["ticket"],
        "properties": { "ticket": { "type": "integer" } }
    });
    task_step_mut(&mut workflow.steps[0])
        .inputs
        .insert("ticket".to_owned(), json!("${{ inputs.ticket }}"));
    let mut task = task("plan-task");
    task.input_schema = json!({
        "type": "object",
        "required": ["ticket"],
        "properties": { "ticket": { "type": "string" } }
    });
    let mut engine = RunEngine::new(workflow, catalog(&[task]), json!({"ticket": 5})).unwrap();
    let commands = engine.start().unwrap();
    assert!(commands.is_empty());
    match engine.state() {
        RunState::Failed {
            reason: RunFailure::StepInputInvalid { step_id, errors },
        } => {
            assert_eq!(step_id, "plan");
            assert!(errors.iter().any(|error| error.contains("string")));
        }
        other => panic!("unexpected state: {other:?}"),
    }
    assert_eq!(engine.snapshot().spent_usd, 0.0);
}

#[test]
fn missing_step_output_field_fails_template_render_before_start() {
    let mut workflow = workflow(
        vec![task_step("one", "free-task"), task_step("two", "free-task")],
        5.0,
        1,
    );
    task_step_mut(&mut workflow.steps[1])
        .inputs
        .insert("thing".to_owned(), json!("${{ steps.one.output.missing }}"));
    let mut free = task("free-task");
    free.output_schema = object_schema();

    let (mut engine, _) = started(single_stage_engine(workflow, &[free]));
    let commands = engine.handle(completed("one", 1, json!({}), 0.0)).unwrap();
    assert!(commands.is_empty());
    match engine.state() {
        RunState::Failed {
            reason: RunFailure::TemplateRender { step_id, message },
        } => {
            assert_eq!(step_id, "two");
            assert!(message.contains("missing"));
        }
        other => panic!("unexpected state: {other:?}"),
    }
}

#[test]
fn workflow_output_render_failure_marks_run_failed() {
    let mut workflow = workflow(vec![task_step("one", "free-task")], 5.0, 1);
    workflow
        .outputs
        .insert("bad".to_owned(), json!("${{ steps.one.output.missing }}"));
    let mut free = task("free-task");
    free.output_schema = object_schema();

    let (mut engine, _) = started(single_stage_engine(workflow, &[free]));
    let commands = engine.handle(completed("one", 1, json!({}), 0.0)).unwrap();
    assert!(commands.is_empty());
    match engine.state() {
        RunState::Failed {
            reason: RunFailure::TemplateRender { step_id, message },
        } => {
            assert_eq!(step_id, "outputs");
            assert!(message.contains("missing"));
        }
        other => panic!("unexpected state: {other:?}"),
    }
    assert_eq!(engine.snapshot().outputs, None);
}

#[test]
fn run_budget_overrun_cancels_all_active_attempts() {
    let engine = single_stage_engine(
        workflow(
            vec![parallel_stage(
                "fan",
                &[("a", &[("a1", "t")]), ("b", &[("b1", "t")])],
            )],
            1.0,
            2,
        ),
        &[task_with("t", 0, 10.0)],
    );
    let (mut engine, _) = started(engine);
    let commands = engine
        .handle(Event::UsageReported(UsageReported {
            step_id: "a1".to_owned(),
            attempt: 1,
            usage: Usage::new(10, 0, 0.6),
        }))
        .unwrap();
    assert!(commands.is_empty());
    assert!((engine.snapshot().spent_usd - 0.6).abs() < 1e-12);

    let commands = engine
        .handle(Event::UsageReported(UsageReported {
            step_id: "b1".to_owned(),
            attempt: 1,
            usage: Usage::new(10, 0, 0.5),
        }))
        .unwrap();
    assert_eq!(cancel_commands(&commands), vec![("a1", 1), ("b1", 1)]);
    match engine.state() {
        RunState::Failed {
            reason:
                RunFailure::RunBudgetExceeded {
                    limit_usd,
                    spent_usd,
                },
        } => {
            assert_eq!(*limit_usd, 1.0);
            assert!((*spent_usd - 1.1).abs() < 1e-12);
        }
        other => panic!("unexpected state: {other:?}"),
    }
    assert!(engine.snapshot().active_attempts.is_empty());
}

#[test]
fn attempt_budget_overrun_cancels_attempt_and_siblings() {
    let engine = single_stage_engine(
        workflow(
            vec![parallel_stage(
                "fan",
                &[("a", &[("a1", "t")]), ("b", &[("b1", "t")])],
            )],
            10.0,
            2,
        ),
        &[task_with("t", 0, 0.5)],
    );
    let (mut engine, _) = started(engine);
    let commands = engine
        .handle(Event::UsageReported(UsageReported {
            step_id: "a1".to_owned(),
            attempt: 1,
            usage: Usage::new(10, 0, 0.6),
        }))
        .unwrap();
    assert_eq!(cancel_commands(&commands), vec![("a1", 1), ("b1", 1)]);
    match engine.state() {
        RunState::Failed {
            reason:
                RunFailure::AttemptBudgetExceeded {
                    step_id,
                    attempt,
                    limit_usd,
                    spent_usd,
                },
        } => {
            assert_eq!(step_id, "a1");
            assert_eq!(*attempt, 1);
            assert_eq!(*limit_usd, 0.5);
            assert_eq!(*spent_usd, 0.6);
        }
        other => panic!("unexpected state: {other:?}"),
    }
}

#[test]
fn budget_overrun_on_completion_fails_even_with_valid_output() {
    let engine = single_stage_engine(
        workflow(vec![task_step("work", "t")], 10.0, 1),
        &[task_with("t", 3, 0.5)],
    );
    let (mut engine, _) = started(engine);
    let commands = engine
        .handle(completed("work", 1, json!({"value": 1}), 0.75))
        .unwrap();
    assert!(commands.is_empty());
    assert!(matches!(
        engine.state(),
        RunState::Failed {
            reason: RunFailure::AttemptBudgetExceeded {
                step_id,
                attempt: 1,
                ..
            }
        } if step_id == "work"
    ));
    assert!((engine.snapshot().spent_usd - 0.75).abs() < 1e-12);
}

#[test]
fn cumulative_usage_is_not_double_counted() {
    let engine = single_stage_engine(workflow(vec![task_step("work", "t")], 5.0, 1), &[task("t")]);
    let (mut engine, _) = started(engine);
    engine
        .handle(Event::UsageReported(UsageReported {
            step_id: "work".to_owned(),
            attempt: 1,
            usage: Usage::new(5, 2, 0.2),
        }))
        .unwrap();
    assert!((engine.snapshot().spent_usd - 0.2).abs() < 1e-12);
    engine
        .handle(completed("work", 1, json!({"value": 1}), 0.3))
        .unwrap();
    assert_eq!(engine.state(), &RunState::Succeeded);
    assert!((engine.snapshot().spent_usd - 0.3).abs() < 1e-12);
}

#[test]
fn failed_attempt_usage_is_accounted_and_usage_must_not_decrease() {
    let engine = single_stage_engine(workflow(vec![task_step("work", "t")], 5.0, 1), &[task("t")]);
    let (mut engine, _) = started(engine);
    engine
        .handle(Event::UsageReported(UsageReported {
            step_id: "work".to_owned(),
            attempt: 1,
            usage: Usage::new(1, 0, 0.2),
        }))
        .unwrap();

    let error = engine
        .handle(Event::UsageReported(UsageReported {
            step_id: "work".to_owned(),
            attempt: 1,
            usage: Usage::new(2, 0, 0.1),
        }))
        .unwrap_err();
    assert!(matches!(error, EngineError::UsageDecreased { .. }));

    let error = engine
        .handle(Event::UsageReported(UsageReported {
            step_id: "work".to_owned(),
            attempt: 1,
            usage: Usage::new(2, 0, f64::NAN),
        }))
        .unwrap_err();
    assert!(matches!(error, EngineError::InvalidUsage { .. }));

    let error = engine
        .handle(Event::UsageReported(UsageReported {
            step_id: "work".to_owned(),
            attempt: 1,
            usage: Usage::new(2, 0, -1.0),
        }))
        .unwrap_err();
    assert!(matches!(error, EngineError::InvalidUsage { .. }));

    let commands = engine
        .handle(Event::AttemptFailed(AttemptFailed {
            step_id: "work".to_owned(),
            attempt: 1,
            failure: AttemptFailure::Backend {
                message: "failed after spending".to_owned(),
            },
            usage: Some(Usage::new(5, 2, 0.4)),
        }))
        .unwrap();
    assert!(commands.is_empty());
    assert!(matches!(
        engine.state(),
        RunState::Failed {
            reason: RunFailure::AttemptFailed { .. }
        }
    ));
    assert!((engine.snapshot().spent_usd - 0.4).abs() < 1e-12);
}

#[test]
fn budget_overrun_on_failed_attempt_accounts_cost_and_fails_budget() {
    let engine = single_stage_engine(
        workflow(vec![task_step("work", "t")], 10.0, 1),
        &[task_with("t", 3, 0.5)],
    );
    let (mut engine, _) = started(engine);
    let commands = engine
        .handle(Event::AttemptFailed(AttemptFailed {
            step_id: "work".to_owned(),
            attempt: 1,
            failure: AttemptFailure::Timeout,
            usage: Some(Usage::new(1, 1, 0.75)),
        }))
        .unwrap();
    assert!(
        commands.is_empty(),
        "the attempt already ended; only live siblings are cancelled"
    );
    assert!(matches!(
        engine.state(),
        RunState::Failed {
            reason: RunFailure::AttemptBudgetExceeded {
                step_id,
                attempt: 1,
                spent_usd,
                ..
            }
        } if step_id == "work" && *spent_usd == 0.75
    ));
    assert!((engine.snapshot().spent_usd - 0.75).abs() < 1e-12);
}

#[test]
fn run_budget_overrun_on_completion_cancels_live_siblings_only() {
    let engine = single_stage_engine(
        workflow(
            vec![parallel_stage(
                "fan",
                &[("a", &[("a1", "t")]), ("b", &[("b1", "t")])],
            )],
            1.0,
            2,
        ),
        &[task_with("t", 0, 10.0)],
    );
    let (mut engine, _) = started(engine);
    let commands = engine
        .handle(completed("a1", 1, json!({"value": 1}), 1.5))
        .unwrap();
    assert_eq!(cancel_commands(&commands), vec![("b1", 1)]);
    assert!(matches!(
        engine.state(),
        RunState::Failed {
            reason: RunFailure::RunBudgetExceeded { .. }
        }
    ));
    assert!((engine.snapshot().spent_usd - 1.5).abs() < 1e-12);
}

#[test]
fn operator_cancel_terminates_active_attempts_and_is_idempotent() {
    let engine = single_stage_engine(
        workflow(
            vec![parallel_stage(
                "fan",
                &[("a", &[("a1", "t")]), ("b", &[("b1", "t")])],
            )],
            5.0,
            2,
        ),
        &[task("t")],
    );
    let (mut engine, _) = started(engine);
    let commands = engine.cancel().unwrap();
    assert_eq!(cancel_commands(&commands), vec![("a1", 1), ("b1", 1)]);
    assert_eq!(engine.state(), &RunState::Cancelled);
    assert!(engine.snapshot().active_attempts.is_empty());
    assert!(engine.cancel().unwrap().is_empty());
    assert_eq!(
        engine
            .handle(completed("a1", 1, json!({"value": 1}), 0.0))
            .unwrap_err(),
        EngineError::RunTerminal
    );
}

#[test]
fn lifecycle_and_inactive_attempt_errors_are_reported() {
    let engine = single_stage_engine(workflow(vec![task_step("work", "t")], 5.0, 1), &[task("t")]);
    let mut engine = engine;
    assert_eq!(
        engine
            .handle(completed("work", 1, json!({"value": 1}), 0.0))
            .unwrap_err(),
        EngineError::NotStarted
    );
    assert_eq!(engine.cancel().unwrap_err(), EngineError::NotStarted);
    engine.start().unwrap();
    assert_eq!(engine.start().unwrap_err(), EngineError::AlreadyStarted);
    assert_eq!(
        engine
            .handle(completed("work", 2, json!({"value": 1}), 0.0))
            .unwrap_err(),
        EngineError::InactiveAttempt {
            step_id: "work".to_owned(),
            attempt: 2,
        }
    );
    assert_eq!(
        engine
            .handle(failed("other", 1, AttemptFailure::Timeout))
            .unwrap_err(),
        EngineError::InactiveAttempt {
            step_id: "other".to_owned(),
            attempt: 1,
        }
    );
    engine
        .handle(completed("work", 1, json!({"value": 1}), 0.0))
        .unwrap();
    assert_eq!(
        engine
            .handle(completed("work", 1, json!({"value": 1}), 0.0))
            .unwrap_err(),
        EngineError::RunTerminal
    );
}

#[test]
fn retry_mode_serializes_and_deserializes() {
    let resume = AttemptMode::Resume {
        feedback: "fix value".to_owned(),
    };
    let encoded = serde_json::to_value(&resume).unwrap();
    assert_eq!(encoded["kind"], "resume");
    assert_eq!(encoded["feedback"], "fix value");
    let decoded: AttemptMode = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded, resume);

    let command = Command::CancelAttempt(CancelAttempt {
        step_id: "a".to_owned(),
        attempt: 2,
    });
    let encoded = serde_json::to_value(&command).unwrap();
    let decoded: Command = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded, command);

    let event = Event::AttemptFailed(AttemptFailed {
        step_id: "a".to_owned(),
        attempt: 1,
        failure: AttemptFailure::Timeout,
        usage: None,
    });
    let encoded = serde_json::to_value(&event).unwrap();
    let decoded: Event = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded, event);
}

#[derive(Debug, Clone)]
enum GeneratedStage {
    Task,
    Parallel { branch_lengths: Vec<usize> },
}

#[derive(Debug, Clone)]
struct GeneratedPlan {
    stages: Vec<GeneratedStage>,
    retry_max: u32,
    max_concurrency: u32,
    run_budget: f64,
    attempt_budget: f64,
}

fn generated_workflow(plan: &GeneratedPlan) -> (Workflow, BTreeMap<String, Task>, Value) {
    let mut stages = Vec::new();
    let mut stage_counter = 0usize;
    let mut step_counter = 0usize;
    for generated_stage in &plan.stages {
        match generated_stage {
            GeneratedStage::Task => {
                let step_id = format!("p{step_counter}");
                stages.push(task_step(&step_id, "t"));
                stage_counter += 1;
                step_counter += 1;
            }
            GeneratedStage::Parallel { branch_lengths } => {
                let mut branches = Vec::new();
                for (branch_index, length) in branch_lengths.iter().enumerate() {
                    let mut steps = Vec::new();
                    for _ in 0..*length {
                        let step_id = format!("p{step_counter}");
                        steps.push(step(&step_id, "t"));
                        step_counter += 1;
                    }
                    branches.push(Branch {
                        id: format!("b{stage_counter}-{branch_index}"),
                        steps,
                    });
                }
                stages.push(Stage::Parallel(ParallelStage {
                    id: format!("s{stage_counter}"),
                    parallel: branches,
                }));
                stage_counter += 1;
            }
        }
    }
    let wf = workflow(stages, plan.run_budget, plan.max_concurrency);
    (
        wf,
        catalog(&[task_with("t", plan.retry_max, plan.attempt_budget)]),
        json!({}),
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    #[cfg_attr(miri, ignore = "proptest scheduling is too slow under Miri")]
    fn random_runs_preserve_scheduler_invariants(
        stage_shapes in prop::collection::vec(
            prop_oneof![
                Just(GeneratedStage::Task),
                prop::collection::vec(1usize..=2, 2..=3)
                    .prop_map(|branch_lengths| GeneratedStage::Parallel { branch_lengths }),
            ],
            1..=4,
        ),
        retry_max in 0u32..=2,
        max_concurrency in 1u32..=3,
        budget_choice in 0u8..=3,
        attempt_budget_choice in 0u8..=3,
        event_seed in prop::collection::vec(any::<u8>(), 0..256),
    ) {
        let run_budget = [0.2, 0.7, 2.0, 100.0][budget_choice as usize];
        let attempt_budget = [0.1, 0.5, 2.0, 100.0][attempt_budget_choice as usize];
        let plan = GeneratedPlan {
            stages: stage_shapes,
            retry_max,
            max_concurrency,
            run_budget,
            attempt_budget,
        };
        let (workflow, tasks, inputs) = generated_workflow(&plan);
        let stage_count = workflow.steps.len();
        let mut engine = RunEngine::new(workflow.clone(), tasks.clone(), inputs.clone()).unwrap();

        // Track static ordering: step ids in declaration order and per-stage membership.
        let mut stage_steps: Vec<Vec<String>> = Vec::new();
        let mut step_order: Vec<String> = Vec::new();
        let mut predecessors: BTreeMap<String, Option<String>> = BTreeMap::new();
        for stage in &workflow.steps {
            match stage {
                Stage::Task(step) => {
                    stage_steps.push(vec![step.id.clone()]);
                    step_order.push(step.id.clone());
                    predecessors.insert(step.id.clone(), None);
                }
                Stage::Parallel(parallel) => {
                    let mut ids = Vec::new();
                    for branch in &parallel.parallel {
                        let mut previous = None;
                        for step in &branch.steps {
                            ids.push(step.id.clone());
                            step_order.push(step.id.clone());
                            predecessors.insert(step.id.clone(), previous.clone());
                            previous = Some(step.id.clone());
                        }
                    }
                    stage_steps.push(ids);
                }
            }
        }
        let step_stage: BTreeMap<String, usize> = step_order
            .iter()
            .map(|id| {
                let stage_index = stage_steps
                    .iter()
                    .position(|ids| ids.contains(id))
                    .unwrap();
                (id.clone(), stage_index)
            })
            .collect();
        let mut successes = std::collections::BTreeSet::new();
        let mut attempts_started: BTreeMap<String, u32> = BTreeMap::new();
        let mut active: BTreeMap<String, u32> = BTreeMap::new();
        let mut event_cursor = 0usize;
        let mut usage_reported_once = std::collections::BTreeSet::new();
        let mut reported_costs: BTreeMap<String, f64> = BTreeMap::new();

        let mut commands = engine.start().unwrap();
        let check = CheckConfig {
            step_stage: &step_stage,
            predecessors: &predecessors,
            max_concurrency,
            retry_max,
            stage_count,
        };
        apply_commands(
            &commands,
            &mut active,
            &mut attempts_started,
            &successes,
            &check,
        );
        prop_assert!(engine.snapshot().spent_usd <= run_budget + 1e-9 || engine.is_terminal());

        let mut steps_guard = 0usize;
        while !engine.is_terminal() {
            steps_guard += 1;
            prop_assert!(steps_guard < 2_000, "run failed to terminate");
            prop_assert!(!active.is_empty(), "running engine has no active attempts");
            prop_assert!(active.len() <= max_concurrency as usize);
            prop_assert!(engine.snapshot().active_attempts.len() <= max_concurrency as usize);

            let seed = event_seed
                .get(event_cursor % event_seed.len().max(1))
                .copied()
                .unwrap_or(0);
            event_cursor += 1;
            let active_ids: Vec<String> = active.keys().cloned().collect();
            let chosen = active_ids[seed as usize % active_ids.len()].clone();
            let attempt = *active.get(&chosen).unwrap();

            let event = match seed % 8 {
                0 => Event::AttemptFailed(AttemptFailed {
                    step_id: chosen.clone(),
                    attempt,
                    failure: if seed % 16 == 0 {
                        AttemptFailure::Timeout
                    } else {
                        AttemptFailure::Backend {
                            message: "injected failure".to_owned(),
                        }
                    },
                    usage: None,
                }),
                1 if !usage_reported_once.contains(&chosen) => {
                    usage_reported_once.insert(chosen.clone());
                    let cost = if seed % 2 == 0 { 0.05 } else { 1.5 };
                    reported_costs.insert(chosen.clone(), cost);
                    Event::UsageReported(UsageReported {
                        step_id: chosen.clone(),
                        attempt,
                        usage: Usage::new(10, 5, cost),
                    })
                }
                2 | 3 => {
                    let base: f64 = if seed % 3 == 0 { 0.1 } else { 0.01 };
                    let cost = base.max(reported_costs.get(&chosen).copied().unwrap_or(0.0));
                    Event::AttemptCompleted(AttemptCompleted {
                        step_id: chosen.clone(),
                        attempt,
                        output: json!({"value": 41}),
                        usage: Usage::new(10, 5, cost),
                    })
                }
                _ => {
                    let cost = 0.01_f64.max(reported_costs.get(&chosen).copied().unwrap_or(0.0));
                    Event::AttemptCompleted(AttemptCompleted {
                        step_id: chosen.clone(),
                        attempt,
                        output: json!({"value": "invalid"}),
                        usage: Usage::new(5, 1, cost),
                    })
                }
            };

            let valid_completion = matches!(
                &event,
                Event::AttemptCompleted(completed) if completed.output.get("value") == Some(&json!(41))
            );
            let finishes_attempt = !matches!(event, Event::UsageReported(_));
            let completed_step = chosen.clone();
            if finishes_attempt {
                active.remove(&chosen);
                reported_costs.remove(&chosen);
            }
            commands = engine.handle(event).unwrap();
            prop_assert!(
                engine.snapshot().spent_usd <= run_budget + 1e-9 || engine.is_terminal(),
                "non-terminal run exceeded its budget"
            );
            if valid_completion && !engine.is_terminal() {
                successes.insert(completed_step);
            }
            apply_commands(
                &commands,
                &mut active,
                &mut attempts_started,
                &successes,
                &check,
            );
        }

        prop_assert!(engine.is_terminal());
        prop_assert!(active.is_empty());
        prop_assert!(engine.snapshot().active_attempts.is_empty());
        for (step, count) in &attempts_started {
            prop_assert!(*count <= 1 + retry_max, "{} started {} times", step, count);
        }
        let budget_error = matches!(
            engine.state(),
            RunState::Failed {
                reason: RunFailure::RunBudgetExceeded { .. }
            }
        );
        prop_assert!(engine.snapshot().spent_usd <= run_budget + 1e-9 || budget_error);
    }
}

struct CheckConfig<'a> {
    step_stage: &'a BTreeMap<String, usize>,
    predecessors: &'a BTreeMap<String, Option<String>>,
    max_concurrency: u32,
    retry_max: u32,
    stage_count: usize,
}

fn apply_commands(
    commands: &[Command],
    active: &mut BTreeMap<String, u32>,
    attempts_started: &mut BTreeMap<String, u32>,
    successes: &std::collections::BTreeSet<String>,
    check: &CheckConfig<'_>,
) {
    let max_concurrency = check.max_concurrency;
    let step_stage = check.step_stage;
    let retry_max = check.retry_max;
    let stage_count = check.stage_count;
    let predecessors = check.predecessors;
    for command in commands {
        match command {
            Command::CancelAttempt(cancel) => {
                active.remove(&cancel.step_id);
            }
            Command::StartAttempt(start) => {
                assert!(
                    active.len() < max_concurrency as usize,
                    "start exceeded maxConcurrency: {active:?} + {}",
                    start.step_id
                );
                assert!(
                    !active.contains_key(&start.step_id),
                    "step {} already active",
                    start.step_id
                );
                if let Some(attempt) = attempts_started.get(&start.step_id) {
                    assert_eq!(start.attempt, attempt + 1);
                    assert!(matches!(start.mode, AttemptMode::Resume { .. }));
                } else {
                    assert_eq!(start.attempt, 1);
                    assert_eq!(start.mode, AttemptMode::Fresh);
                }
                let stage = step_stage[&start.step_id];
                assert!(stage < stage_count);
                for earlier in 0..stage {
                    let earlier_ids: Vec<&String> = step_stage
                        .iter()
                        .filter(|(_, s)| **s == earlier)
                        .map(|(id, _)| id)
                        .collect();
                    assert!(
                        earlier_ids.iter().all(|id| successes.contains(*id)),
                        "step {} started before earlier stage {} completed",
                        start.step_id,
                        earlier
                    );
                }
                if let Some(Some(previous)) = predecessors.get(&start.step_id) {
                    assert!(
                        successes.contains(previous),
                        "step {} started before its branch predecessor {} succeeded",
                        start.step_id,
                        previous
                    );
                }
                attempts_started.insert(start.step_id.clone(), start.attempt);
                active.insert(start.step_id.clone(), start.attempt);
                assert!(
                    start.attempt <= 1 + retry_max,
                    "step started too many attempts"
                );
            }
        }
    }
}
