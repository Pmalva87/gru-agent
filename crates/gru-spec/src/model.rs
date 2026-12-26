//! Typed model for `gru/v1` workflow and task specifications.
//!
//! Every struct denies unknown fields so that typos and forward-incompatible
//! additions fail loudly instead of being silently ignored. The JSON Schemas in
//! `schemas/` are generated from these types by [`crate::schema`].

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The only specification API version understood by this crate.
pub const API_VERSION: &str = "gru/v1";
/// Value of `kind` for workflow documents.
pub const WORKFLOW_KIND: &str = "Workflow";
/// Value of `kind` for task documents.
pub const TASK_KIND: &str = "Task";

/// Headless agent CLI used to execute a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    /// Claude Code (`claude -p`).
    Claude,
    /// OpenCode (`opencode run`).
    Opencode,
}

/// An executable workflow definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Workflow {
    /// Optional editor hint pointing at `schemas/workflow.schema.json`.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// Specification API version. Must be `gru/v1`.
    pub api_version: String,
    /// Document kind. Must be `Workflow`.
    pub kind: String,
    /// Workflow identifier (`^[a-z][a-z0-9-]*$`, at most 64 characters).
    pub name: String,
    /// Human-readable summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema (object at the root) describing the workflow inputs.
    pub inputs: Value,
    /// Ordered execution stages. Each stage is a task step or a parallel block.
    pub steps: Vec<Stage>,
    /// Workflow outputs keyed by name, rendered as templates after the last stage.
    #[serde(default)]
    pub outputs: BTreeMap<String, Value>,
    /// Run-wide budget and concurrency limits.
    pub limits: WorkflowLimits,
}

/// Run-wide limits declared by a workflow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WorkflowLimits {
    /// Maximum total model spend for one run, in US dollars.
    pub max_run_budget_usd: f64,
    /// Maximum number of task attempts executing concurrently.
    pub max_concurrency: u32,
}

/// One stage of a workflow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Stage {
    /// A single task step.
    Task(TaskStep),
    /// A block of branches that execute concurrently and join when all succeed.
    Parallel(ParallelStage),
}

/// A step that runs one task specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct TaskStep {
    /// Step identifier (`^[a-z][a-z0-9-]*$`), unique within the workflow.
    pub id: String,
    /// Name of the task specification to execute.
    pub task: String,
    /// Task inputs, whose values may contain `${{ ... }}` templates.
    #[serde(default)]
    pub inputs: BTreeMap<String, Value>,
}

/// A set of branches that run concurrently and join at an all-succeed barrier.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ParallelStage {
    /// Stage identifier (`^[a-z][a-z0-9-]*$`), unique within the workflow.
    pub id: String,
    /// At least two branches. Branches cannot reference each other's steps.
    pub parallel: Vec<Branch>,
}

/// One branch of a parallel stage: a sequential list of task steps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Branch {
    /// Branch identifier (`^[a-z][a-z0-9-]*$`), unique within the workflow.
    pub id: String,
    /// Sequential task steps belonging to this branch. Must not be empty.
    pub steps: Vec<TaskStep>,
}

/// An agent task definition, stored separately from workflows and referenced by name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Task {
    /// Optional editor hint pointing at `schemas/task.schema.json`.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// Specification API version. Must be `gru/v1`.
    pub api_version: String,
    /// Document kind. Must be `Task`.
    pub kind: String,
    /// Task identifier (`^[a-z][a-z0-9-]*$`, at most 64 characters).
    pub name: String,
    /// Human-readable summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Agent CLI used to execute this task.
    pub backend: Backend,
    /// Backend-specific model name or alias. Omit to use the backend default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Path to the task prompt template, relative to this task file.
    pub prompt: String,
    /// Optional path to a system prompt template, relative to this task file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    /// Tool permission patterns enforced by the policy isolation layer.
    #[serde(default)]
    pub tools: ToolsConfig,
    /// JSON Schema (object at the root) describing this task's inputs.
    pub input_schema: Value,
    /// JSON Schema (object at the root) describing the required structured output.
    pub output_schema: Value,
    /// Per-attempt execution limits.
    pub limits: TaskLimits,
    /// Retry policy applied when structured output validation fails.
    #[serde(default)]
    pub retry: RetryPolicy,
}

/// Tool permission patterns for a task. Deny entries take precedence over allow.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ToolsConfig {
    /// Tool names or patterns the task may use. Empty means policy default (no blanket approval).
    #[serde(default)]
    pub allow: Vec<String>,
    /// Tool names or patterns the task must never use.
    #[serde(default)]
    pub deny: Vec<String>,
}

/// Limits applied to each attempt of a task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct TaskLimits {
    /// Wall-clock timeout for one attempt, from 1 to 86400 seconds.
    pub timeout_seconds: u64,
    /// Maximum model spend for one attempt, in US dollars. Must be greater than zero.
    pub max_budget_usd: f64,
}

/// Retry policy for schema-invalid structured output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RetryPolicy {
    /// Maximum retries after the first attempt, from 0 to 10. Defaults to 0.
    #[serde(default)]
    pub max: u32,
    /// Conditions that trigger a retry. Only `schema_invalid` exists in v1.
    #[serde(default = "default_retry_on")]
    pub on: Vec<RetryCondition>,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max: 0,
            on: default_retry_on(),
        }
    }
}

fn default_retry_on() -> Vec<RetryCondition> {
    vec![RetryCondition::SchemaInvalid]
}

/// Failure conditions that can trigger a retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RetryCondition {
    /// The backend returned output that did not match `outputSchema`.
    SchemaInvalid,
}
