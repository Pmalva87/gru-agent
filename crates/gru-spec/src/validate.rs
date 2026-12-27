//! Validation of workflow and task specifications against their meta-schema and
//! semantic rules.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use jsonschema::Validator;
use serde_json::Value;
use walkdir::WalkDir;

use crate::model::{
    API_VERSION, Branch, ParallelStage, RetryPolicy, Stage, TASK_KIND, Task, TaskLimits, TaskStep,
    ToolsConfig, WORKFLOW_KIND, Workflow, WorkflowLimits,
};
use crate::schema;
use crate::template::{Template, TemplatePath};

/// Maximum retry count accepted by the v1 specification.
const MAX_RETRIES: u32 = 10;
/// Maximum accepted task timeout (24 hours).
const MAX_TIMEOUT_SECONDS: u64 = 86_400;
/// Maximum length of a spec identifier.
const MAX_ID_LENGTH: usize = 64;

/// One validation issue without file context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// Location inside the JSON document, for example `$.steps[0].id`.
    pub location: String,
    /// Human-readable explanation.
    pub message: String,
}

impl Issue {
    fn new(location: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            location: location.into(),
            message: message.into(),
        }
    }
}

/// One validation diagnostic tied to a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// File containing the problem.
    pub file: PathBuf,
    /// Location inside the JSON document.
    pub location: String,
    /// Human-readable explanation.
    pub message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}: {}: {}",
            self.file.display(),
            self.location,
            self.message
        )
    }
}

/// Aggregate result of validating one or more files or directories.
#[derive(Debug, Clone, Default)]
pub struct ValidationSummary {
    /// Number of JSON files inspected.
    pub files_checked: usize,
    /// Number of task documents encountered.
    pub tasks_checked: usize,
    /// Number of workflow documents encountered.
    pub workflows_checked: usize,
    /// All problems found, in file order followed by cross-reference checks.
    pub diagnostics: Vec<Diagnostic>,
}

impl ValidationSummary {
    /// True when no diagnostics were produced.
    pub fn is_ok(&self) -> bool {
        self.diagnostics.is_empty()
    }
}

fn workflow_meta_validator() -> &'static Validator {
    static VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
        jsonschema::validator_for(&schema::workflow_schema())
            .expect("generated workflow meta-schema must compile")
    });
    &VALIDATOR
}

fn task_meta_validator() -> &'static Validator {
    static VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
        jsonschema::validator_for(&schema::task_schema())
            .expect("generated task meta-schema must compile")
    });
    &VALIDATOR
}

fn meta_schema_issues(value: &Value, validator: &Validator) -> Vec<Issue> {
    validator
        .iter_errors(value)
        .map(|error| {
            let pointer = error.instance_path().to_string();
            let location = if pointer.is_empty() {
                "$".to_owned()
            } else {
                format!("${pointer}")
            };
            Issue::new(location, error.to_string())
        })
        .collect()
}

/// True when `id` matches `^[a-z][a-z0-9-]*$` and is at most 64 characters.
pub fn is_valid_id(id: &str) -> bool {
    let mut characters = id.chars();
    matches!(characters.next(), Some(c) if c.is_ascii_lowercase())
        && id.len() <= MAX_ID_LENGTH
        && characters.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn check_header(api_version: &str, kind: &str, expected_kind: &str, name: &str) -> Vec<Issue> {
    let mut issues = Vec::new();
    if api_version != API_VERSION {
        issues.push(Issue::new(
            "$.apiVersion",
            format!("must be `{API_VERSION}`"),
        ));
    }
    if kind != expected_kind {
        issues.push(Issue::new("$.kind", format!("must be `{expected_kind}`")));
    }
    if !is_valid_id(name) {
        issues.push(Issue::new(
            "$.name",
            "name must match ^[a-z][a-z0-9-]*$ and be at most 64 characters",
        ));
    }
    issues
}

fn check_object_schema(schema: &Value, name: &str, location: &str, issues: &mut Vec<Issue>) {
    let Some(object) = schema.as_object() else {
        issues.push(Issue::new(
            location,
            format!("{name} must be a JSON Schema object with \"type\": \"object\""),
        ));
        return;
    };
    if object.get("type").and_then(Value::as_str) != Some("object") {
        issues.push(Issue::new(
            location,
            format!("{name} must declare \"type\": \"object\""),
        ));
    }
    if let Err(error) = jsonschema::validator_for(schema) {
        issues.push(Issue::new(
            location,
            format!("{name} is not a valid JSON Schema: {error}"),
        ));
    }
}

/// Validate a raw task document against the generated meta-schema and semantic
/// rules. Prompt file existence and template roots are checked by
/// [`validate_paths`], which knows the task file's directory.
pub fn validate_task_value(value: &Value) -> Vec<Issue> {
    let meta_issues = meta_schema_issues(value, task_meta_validator());
    if !meta_issues.is_empty() {
        return meta_issues;
    }

    let task: Task = match serde_json::from_value(value.clone()) {
        Ok(task) => task,
        Err(error) => return vec![Issue::new("$", format!("invalid task: {error}"))],
    };

    semantic_task_issues(&task)
}

fn semantic_task_issues(task: &Task) -> Vec<Issue> {
    let mut issues = check_header(&task.api_version, &task.kind, TASK_KIND, &task.name);

    if task.prompt.trim().is_empty() {
        issues.push(Issue::new("$.prompt", "prompt path must not be empty"));
    }
    if let Some(system_prompt) = &task.system_prompt
        && system_prompt.trim().is_empty()
    {
        issues.push(Issue::new(
            "$.systemPrompt",
            "system prompt path must not be empty when present",
        ));
    }
    if let Some(model) = &task.model
        && model.trim().is_empty()
    {
        issues.push(Issue::new(
            "$.model",
            "model must not be empty when present; omit it to use the backend default",
        ));
    }

    check_object_schema(
        &task.input_schema,
        "inputSchema",
        "$.inputSchema",
        &mut issues,
    );
    check_object_schema(
        &task.output_schema,
        "outputSchema",
        "$.outputSchema",
        &mut issues,
    );

    check_tools(&task.tools, &mut issues);
    check_task_limits(&task.limits, &mut issues);
    check_retry(&task.retry, &mut issues);

    issues
}

fn check_tools(tools: &ToolsConfig, issues: &mut Vec<Issue>) {
    let mut seen_allow = BTreeSet::new();
    for (index, pattern) in tools.allow.iter().enumerate() {
        let location = format!("$.tools.allow[{index}]");
        if pattern.trim().is_empty() {
            issues.push(Issue::new(location, "tool pattern must not be empty"));
        } else if !seen_allow.insert(pattern.as_str()) {
            issues.push(Issue::new(
                location,
                format!("duplicate tool pattern `{pattern}`"),
            ));
        }
    }

    let mut seen_deny = BTreeSet::new();
    for (index, pattern) in tools.deny.iter().enumerate() {
        let location = format!("$.tools.deny[{index}]");
        if pattern.trim().is_empty() {
            issues.push(Issue::new(location, "tool pattern must not be empty"));
        } else if !seen_deny.insert(pattern.as_str()) {
            issues.push(Issue::new(
                location,
                format!("duplicate tool pattern `{pattern}`"),
            ));
        } else if seen_allow.contains(pattern.as_str()) {
            issues.push(Issue::new(
                location,
                format!("tool pattern `{pattern}` appears in both allow and deny"),
            ));
        }
    }
}

fn check_task_limits(limits: &TaskLimits, issues: &mut Vec<Issue>) {
    if limits.timeout_seconds == 0 || limits.timeout_seconds > MAX_TIMEOUT_SECONDS {
        issues.push(Issue::new(
            "$.limits.timeoutSeconds",
            format!("must be between 1 and {MAX_TIMEOUT_SECONDS} seconds"),
        ));
    }
    if !limits.max_budget_usd.is_finite() || limits.max_budget_usd <= 0.0 {
        issues.push(Issue::new(
            "$.limits.maxBudgetUsd",
            "must be a finite number greater than 0",
        ));
    }
}

fn check_retry(retry: &RetryPolicy, issues: &mut Vec<Issue>) {
    if retry.max > MAX_RETRIES {
        issues.push(Issue::new(
            "$.retry.max",
            format!("must be at most {MAX_RETRIES}"),
        ));
    }
    if retry.max > 0 && retry.on.is_empty() {
        issues.push(Issue::new(
            "$.retry.on",
            "must list at least one condition when retry.max is greater than 0",
        ));
    }
    if retry.on.len() > 1 {
        issues.push(Issue::new(
            "$.retry.on",
            "duplicate condition `schema_invalid`",
        ));
    }
}

fn check_workflow_limits(limits: &WorkflowLimits, issues: &mut Vec<Issue>) {
    if !limits.max_run_budget_usd.is_finite() || limits.max_run_budget_usd <= 0.0 {
        issues.push(Issue::new(
            "$.limits.maxRunBudgetUsd",
            "must be a finite number greater than 0",
        ));
    }
    if limits.max_concurrency == 0 {
        issues.push(Issue::new("$.limits.maxConcurrency", "must be at least 1"));
    }
}

/// Validate a raw workflow document against the generated meta-schema and
/// semantic rules. Task-name resolution is performed by [`validate_paths`].
pub fn validate_workflow_value(value: &Value) -> Vec<Issue> {
    let meta_issues = meta_schema_issues(value, workflow_meta_validator());
    if !meta_issues.is_empty() {
        return meta_issues;
    }

    let workflow: Workflow = match serde_json::from_value(value.clone()) {
        Ok(workflow) => workflow,
        Err(error) => return vec![Issue::new("$", format!("invalid workflow: {error}"))],
    };

    semantic_workflow_issues(&workflow)
}

fn semantic_workflow_issues(workflow: &Workflow) -> Vec<Issue> {
    let mut issues = check_header(
        &workflow.api_version,
        &workflow.kind,
        WORKFLOW_KIND,
        &workflow.name,
    );

    check_object_schema(&workflow.inputs, "inputs", "$.inputs", &mut issues);
    check_workflow_limits(&workflow.limits, &mut issues);

    if workflow.steps.is_empty() {
        issues.push(Issue::new(
            "$.steps",
            "workflow must declare at least one stage",
        ));
    }

    // Pass 1: register identifiers and check structural rules.
    let mut registered: BTreeMap<String, String> = BTreeMap::new();
    let mut all_step_ids: BTreeSet<String> = BTreeSet::new();

    for (stage_index, stage) in workflow.steps.iter().enumerate() {
        match stage {
            Stage::Task(step) => {
                let location = format!("$.steps[{stage_index}]");
                register_id(&step.id, &location, &mut registered, &mut issues);
                check_task_reference_name(step, &location, &mut issues);
                all_step_ids.insert(step.id.clone());
            }
            Stage::Parallel(parallel) => {
                let stage_location = format!("$.steps[{stage_index}]");
                register_id(&parallel.id, &stage_location, &mut registered, &mut issues);
                check_parallel_structure(parallel, &stage_location, &mut registered, &mut issues);
                for branch in &parallel.parallel {
                    for step in &branch.steps {
                        all_step_ids.insert(step.id.clone());
                    }
                }
            }
        }
    }

    // Pass 2: check template visibility for each stage in execution order.
    let mut completed: BTreeSet<String> = BTreeSet::new();

    for (stage_index, stage) in workflow.steps.iter().enumerate() {
        match stage {
            Stage::Task(step) => {
                let location = format!("$.steps[{stage_index}]");
                check_step_templates(step, &location, &completed, &all_step_ids, &mut issues);
                completed.insert(step.id.clone());
            }
            Stage::Parallel(parallel) => {
                let prior = completed.clone();
                let mut after = completed.clone();
                for (branch_index, branch) in parallel.parallel.iter().enumerate() {
                    let mut visible = prior.clone();
                    for (step_index, step) in branch.steps.iter().enumerate() {
                        let location = format!(
                            "$.steps[{stage_index}].parallel[{branch_index}].steps[{step_index}]"
                        );
                        check_step_templates(step, &location, &visible, &all_step_ids, &mut issues);
                        visible.insert(step.id.clone());
                        after.insert(step.id.clone());
                    }
                }
                completed = after;
            }
        }
    }

    // Workflow outputs are rendered after every stage has completed.
    for (name, value) in &workflow.outputs {
        let location = format!("$.outputs.{name}");
        check_value_templates(value, &location, &completed, &all_step_ids, &mut issues);
    }

    issues
}

fn register_id(
    id: &str,
    location: &str,
    registered: &mut BTreeMap<String, String>,
    issues: &mut Vec<Issue>,
) {
    if !is_valid_id(id) {
        issues.push(Issue::new(
            format!("{location}.id"),
            "id must match ^[a-z][a-z0-9-]*$ and be at most 64 characters",
        ));
    }
    if let Some(previous) = registered.insert(id.to_owned(), location.to_owned()) {
        issues.push(Issue::new(
            format!("{location}.id"),
            format!("duplicate id `{id}` (already declared at {previous})"),
        ));
    }
}

fn check_task_reference_name(step: &TaskStep, location: &str, issues: &mut Vec<Issue>) {
    if !is_valid_id(&step.task) {
        issues.push(Issue::new(
            format!("{location}.task"),
            "task reference must match ^[a-z][a-z0-9-]*$ and be at most 64 characters",
        ));
    }
}

fn check_parallel_structure(
    parallel: &ParallelStage,
    stage_location: &str,
    registered: &mut BTreeMap<String, String>,
    issues: &mut Vec<Issue>,
) {
    if parallel.parallel.len() < 2 {
        issues.push(Issue::new(
            format!("{stage_location}.parallel"),
            "parallel stage must declare at least two branches",
        ));
    }
    for (branch_index, branch) in parallel.parallel.iter().enumerate() {
        let branch_location = format!("{stage_location}.parallel[{branch_index}]");
        check_branch(branch, &branch_location, registered, issues);
    }
}

fn check_branch(
    branch: &Branch,
    branch_location: &str,
    registered: &mut BTreeMap<String, String>,
    issues: &mut Vec<Issue>,
) {
    register_id(&branch.id, branch_location, registered, issues);
    if branch.steps.is_empty() {
        issues.push(Issue::new(
            format!("{branch_location}.steps"),
            "branch must declare at least one step",
        ));
    }
    for (step_index, step) in branch.steps.iter().enumerate() {
        let location = format!("{branch_location}.steps[{step_index}]");
        register_id(&step.id, &location, registered, issues);
        check_task_reference_name(step, &location, issues);
    }
}

fn check_step_templates(
    step: &TaskStep,
    location: &str,
    visible: &BTreeSet<String>,
    all_step_ids: &BTreeSet<String>,
    issues: &mut Vec<Issue>,
) {
    for (name, value) in &step.inputs {
        let input_location = format!("{location}.inputs.{name}");
        check_value_templates(value, &input_location, visible, all_step_ids, issues);
    }
}

fn check_value_templates(
    value: &Value,
    location: &str,
    visible: &BTreeSet<String>,
    all_step_ids: &BTreeSet<String>,
    issues: &mut Vec<Issue>,
) {
    match value {
        Value::String(text) => {
            let template = match Template::parse(text) {
                Ok(template) => template,
                Err(error) => {
                    issues.push(Issue::new(location, format!("invalid template: {error}")));
                    return;
                }
            };
            for placeholder in template.placeholders() {
                match &placeholder.path {
                    TemplatePath::Inputs { .. } => {}
                    TemplatePath::StepOutput { step_id, .. } => {
                        if !visible.contains(step_id) {
                            let message = if all_step_ids.contains(step_id) {
                                format!(
                                    "step `{step_id}` is not complete here; parallel branches cannot reference each other"
                                )
                            } else {
                                format!("references unknown step `{step_id}`")
                            };
                            issues.push(Issue::new(location, message));
                        }
                    }
                }
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                let item_location = format!("{location}[{index}]");
                check_value_templates(item, &item_location, visible, all_step_ids, issues);
            }
        }
        Value::Object(map) => {
            for (key, item) in map {
                let key_location = format!("{location}.{key}");
                check_value_templates(item, &key_location, visible, all_step_ids, issues);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

pub(crate) fn check_task_prompt_files(task: &Task, task_file: &Path) -> Vec<Issue> {
    let base = task_file.parent().unwrap_or_else(|| Path::new("."));
    let mut issues = Vec::new();
    check_prompt_file(&task.prompt, "prompt", base, &mut issues);
    if let Some(system_prompt) = &task.system_prompt {
        check_prompt_file(system_prompt, "systemPrompt", base, &mut issues);
    }
    issues
}

fn check_prompt_file(relative: &str, field: &str, base: &Path, issues: &mut Vec<Issue>) {
    let location = format!("$.{field}");
    if relative.trim().is_empty() {
        return;
    }
    let path = Path::new(relative);
    if path.is_absolute() {
        issues.push(Issue::new(
            location,
            "must be a path relative to the task file",
        ));
        return;
    }
    let full_path = base.join(path);
    match fs::read_to_string(&full_path) {
        Ok(content) => {
            if content.trim().is_empty() {
                issues.push(Issue::new(
                    location,
                    format!("prompt file `{relative}` is empty"),
                ));
            } else {
                lint_task_prompt(&content, field, relative, issues);
            }
        }
        Err(error) => {
            issues.push(Issue::new(
                location,
                format!("cannot read prompt file `{relative}`: {error}"),
            ));
        }
    }
}

pub(crate) fn lint_task_prompt(
    prompt: &str,
    field: &str,
    relative_path: &str,
    issues: &mut Vec<Issue>,
) {
    match Template::parse(prompt) {
        Ok(template) => {
            for placeholder in template.placeholders() {
                if let TemplatePath::StepOutput { .. } = placeholder.path {
                    issues.push(Issue::new(
                        format!("$.{field}"),
                        format!(
                            "prompt file `{relative_path}` uses `{}`; task prompts may only reference `inputs.*`",
                            placeholder.raw
                        ),
                    ));
                }
            }
        }
        Err(error) => {
            issues.push(Issue::new(
                format!("$.{field}"),
                format!("prompt file `{relative_path}` has an invalid template: {error}"),
            ));
        }
    }
}

fn collect_json_files(paths: &[PathBuf], summary: &mut ValidationSummary) -> Vec<PathBuf> {
    let mut files = Vec::new();

    for path in paths {
        if path.is_file() {
            files.push(path.clone());
        } else if path.is_dir() {
            let walker = WalkDir::new(path).into_iter().filter_entry(|entry| {
                if entry.depth() == 0 || !entry.file_type().is_dir() {
                    return true;
                }
                let name = entry.file_name().to_string_lossy();
                !matches!(
                    name.as_ref(),
                    "target" | ".git" | ".gru" | "schemas" | "node_modules"
                )
            });
            for entry in walker {
                match entry {
                    Ok(entry)
                        if entry.file_type().is_file()
                            && entry.path().extension().and_then(|ext| ext.to_str())
                                == Some("json") =>
                    {
                        files.push(entry.into_path());
                    }
                    Ok(_) => {}
                    Err(error) => {
                        summary.diagnostics.push(Diagnostic {
                            file: path.clone(),
                            location: "$".to_owned(),
                            message: format!("cannot walk directory: {error}"),
                        });
                    }
                }
            }
        } else {
            summary.diagnostics.push(Diagnostic {
                file: path.clone(),
                location: "$".to_owned(),
                message: "path does not exist".to_owned(),
            });
        }
    }

    files.sort();
    files.dedup();
    files
}

/// Validate JSON spec files and directories.
///
/// Directories are walked recursively for `*.json` files, skipping `target`,
/// `.git`, `.gru`, `schemas` and `node_modules` directories. In addition to
/// per-file checks, duplicate workflow/task names and workflow references to
/// unknown task names are reported.
pub fn validate_paths(paths: &[PathBuf]) -> ValidationSummary {
    let mut summary = ValidationSummary::default();
    let files = collect_json_files(paths, &mut summary);

    let mut task_names: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut workflow_names: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut parsed_workflows: Vec<(PathBuf, Workflow)> = Vec::new();

    for file in files {
        summary.files_checked += 1;

        let text = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) => {
                summary.diagnostics.push(Diagnostic {
                    file,
                    location: "$".to_owned(),
                    message: format!("cannot read file: {error}"),
                });
                continue;
            }
        };

        let value: Value = match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(error) => {
                summary.diagnostics.push(Diagnostic {
                    file,
                    location: "$".to_owned(),
                    message: format!("invalid JSON: {error}"),
                });
                continue;
            }
        };

        match value.get("kind").and_then(Value::as_str) {
            Some(TASK_KIND) => {
                summary.tasks_checked += 1;
                let mut issues = validate_task_value(&value);
                let parsed = serde_json::from_value::<Task>(value.clone()).ok();

                if let Some(task) = &parsed {
                    issues.extend(check_task_prompt_files(task, &file));
                    if let Some(previous) = task_names.get(&task.name) {
                        issues.push(Issue::new(
                            "$.name",
                            format!(
                                "duplicate task name `{}` (also declared in {})",
                                task.name,
                                previous.display()
                            ),
                        ));
                    } else {
                        task_names.insert(task.name.clone(), file.clone());
                    }
                }

                for issue in issues {
                    summary.diagnostics.push(Diagnostic {
                        file: file.clone(),
                        location: issue.location,
                        message: issue.message,
                    });
                }
            }
            Some(WORKFLOW_KIND) => {
                summary.workflows_checked += 1;
                let issues = validate_workflow_value(&value);
                for issue in issues {
                    summary.diagnostics.push(Diagnostic {
                        file: file.clone(),
                        location: issue.location,
                        message: issue.message,
                    });
                }

                if let Ok(workflow) = serde_json::from_value::<Workflow>(value.clone()) {
                    if let Some(previous) = workflow_names.get(&workflow.name) {
                        summary.diagnostics.push(Diagnostic {
                            file: file.clone(),
                            location: "$.name".to_owned(),
                            message: format!(
                                "duplicate workflow name `{}` (also declared in {})",
                                workflow.name,
                                previous.display()
                            ),
                        });
                    } else {
                        workflow_names.insert(workflow.name.clone(), file.clone());
                    }
                    parsed_workflows.push((file, workflow));
                }
            }
            Some(other) => {
                summary.diagnostics.push(Diagnostic {
                    file,
                    location: "$.kind".to_owned(),
                    message: format!(
                        "unsupported kind `{other}` (expected `{WORKFLOW_KIND}` or `{TASK_KIND}`)"
                    ),
                });
            }
            None => {
                summary.diagnostics.push(Diagnostic {
                    file,
                    location: "$.kind".to_owned(),
                    message: format!(
                        "missing or non-string `kind` (expected `{WORKFLOW_KIND}` or `{TASK_KIND}`)"
                    ),
                });
            }
        }
    }

    for (file, workflow) in &parsed_workflows {
        for (stage_index, stage) in workflow.steps.iter().enumerate() {
            match stage {
                Stage::Task(step) => {
                    let location = format!("$.steps[{stage_index}]");
                    check_task_exists(file, step, &location, &task_names, &mut summary.diagnostics);
                }
                Stage::Parallel(parallel) => {
                    for (branch_index, branch) in parallel.parallel.iter().enumerate() {
                        for (step_index, step) in branch.steps.iter().enumerate() {
                            let location = format!(
                                "$.steps[{stage_index}].parallel[{branch_index}].steps[{step_index}]"
                            );
                            check_task_exists(
                                file,
                                step,
                                &location,
                                &task_names,
                                &mut summary.diagnostics,
                            );
                        }
                    }
                }
            }
        }
    }

    summary
}

fn check_task_exists(
    file: &Path,
    step: &TaskStep,
    location: &str,
    task_names: &BTreeMap<String, PathBuf>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if !task_names.contains_key(&step.task) {
        diagnostics.push(Diagnostic {
            file: file.to_path_buf(),
            location: format!("{location}.task"),
            message: format!("references unknown task `{}`", step.task),
        });
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::*;

    static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn examples_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples")
    }

    fn minimal_task() -> Value {
        json!({
            "$schema": "../../schemas/task.schema.json",
            "apiVersion": "gru/v1",
            "kind": "Task",
            "name": "sample-task",
            "backend": "claude",
            "prompt": "../prompts/sample.md",
            "inputSchema": { "type": "object" },
            "outputSchema": { "type": "object", "properties": { "ok": { "type": "boolean" } } },
            "limits": { "timeoutSeconds": 60, "maxBudgetUsd": 0.5 }
        })
    }

    #[test]
    fn examples_directory_validates_cleanly() {
        let summary = validate_paths(&[examples_dir()]);
        assert!(
            summary.diagnostics.is_empty(),
            "unexpected diagnostics: {:#?}",
            summary.diagnostics
        );
        assert_eq!(summary.workflows_checked, 1);
        assert_eq!(summary.tasks_checked, 4);
    }

    #[test]
    fn unknown_task_field_is_rejected() {
        let mut task = minimal_task();
        task.as_object_mut()
            .unwrap()
            .insert("unexpected".to_owned(), json!(true));
        let issues = validate_task_value(&task);
        assert!(!issues.is_empty());
        assert!(
            issues
                .iter()
                .any(|issue| issue.message.contains("unexpected")
                    || issue.message.contains("Additional properties")),
            "issues were: {issues:#?}"
        );
    }

    #[test]
    fn invalid_output_schema_is_rejected() {
        let mut task = minimal_task();
        task["outputSchema"] = json!({ "type": "string" });
        let issues = validate_task_value(&task);
        assert!(
            issues
                .iter()
                .any(|issue| issue.location == "$.outputSchema"),
            "issues were: {issues:#?}"
        );
    }

    #[test]
    fn overlapping_tool_patterns_are_rejected() {
        let mut task = minimal_task();
        task["tools"] = json!({ "allow": ["Read"], "deny": ["Read"] });
        let issues = validate_task_value(&task);
        assert!(
            issues
                .iter()
                .any(|issue| issue.message.contains("both allow and deny"))
        );
    }

    #[test]
    fn workflow_value_rejects_sibling_branch_reference() {
        let workflow = json!({
            "apiVersion": "gru/v1",
            "kind": "Workflow",
            "name": "parallel-sample",
            "inputs": { "type": "object" },
            "steps": [
                {
                    "id": "fan",
                    "parallel": [
                        {
                            "id": "left",
                            "steps": [
                                { "id": "a", "task": "task-a", "inputs": {} }
                            ]
                        },
                        {
                            "id": "right",
                            "steps": [
                                {
                                    "id": "b",
                                    "task": "task-b",
                                    "inputs": { "value": "${{ steps.a.output.value }}" }
                                }
                            ]
                        }
                    ]
                }
            ],
            "limits": { "maxRunBudgetUsd": 1.0, "maxConcurrency": 2 }
        });

        let issues = validate_workflow_value(&workflow);
        assert!(
            issues
                .iter()
                .any(|issue| issue.message.contains("not complete here")),
            "issues were: {issues:#?}"
        );
    }

    #[test]
    fn prompt_templates_only_reference_inputs() {
        let mut issues = Vec::new();
        lint_task_prompt(
            "Use ${{ inputs.ticket }} for ${{ steps.plan.output }}",
            "prompt",
            "prompt.md",
            &mut issues,
        );
        assert_eq!(issues.len(), 1);
        assert!(issues[0].message.contains("only reference `inputs.*`"));
    }

    #[test]
    fn directory_validation_reports_unknown_task_and_missing_prompt() {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = env::temp_dir().join(format!(
            "gru-validate-test-{}-{counter}",
            std::process::id()
        ));
        let workflows = root.join("workflows");
        let tasks = root.join("tasks");
        fs::create_dir_all(&workflows).unwrap();
        fs::create_dir_all(&tasks).unwrap();

        let task = minimal_task();
        fs::write(
            tasks.join("sample.json"),
            serde_json::to_string_pretty(&task).unwrap(),
        )
        .unwrap();

        let workflow = json!({
            "apiVersion": "gru/v1",
            "kind": "Workflow",
            "name": "missing-task-sample",
            "inputs": { "type": "object" },
            "steps": [
                { "id": "run", "task": "does-not-exist", "inputs": {} }
            ],
            "limits": { "maxRunBudgetUsd": 1.0, "maxConcurrency": 1 }
        });
        fs::write(
            workflows.join("missing.json"),
            serde_json::to_string_pretty(&workflow).unwrap(),
        )
        .unwrap();

        let summary = validate_paths(std::slice::from_ref(&root));
        let _ = fs::remove_dir_all(&root);

        assert!(summary.diagnostics.iter().any(|diagnostic| {
            diagnostic.location == "$.steps[0].task"
                && diagnostic.message.contains("unknown task `does-not-exist`")
        }));
        assert!(summary.diagnostics.iter().any(|diagnostic| {
            diagnostic.location == "$.prompt"
                && diagnostic.message.contains("cannot read prompt file")
        }));
    }

    #[test]
    fn identifier_rules() {
        assert!(is_valid_id("plan"));
        assert!(is_valid_id("plan-2"));
        assert!(!is_valid_id("Plan"));
        assert!(!is_valid_id("2plan"));
        assert!(!is_valid_id("plan_2"));
        assert!(!is_valid_id(""));
    }
}
