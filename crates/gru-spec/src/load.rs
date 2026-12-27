//! Loading validated workflow/task specifications and prompt templates from
//! disk for runtime execution.
//!
//! Validation mirrors `gru validate`: meta-schema and semantic checks for each
//! document, prompt file existence and template linting, and duplicate task
//! names or missing workflow task references across a catalog.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use walkdir::WalkDir;

use crate::model::{Stage, TASK_KIND, Task, WORKFLOW_KIND, Workflow};
use crate::template::{Template, TemplateError};
use crate::validate::{
    Issue, check_task_prompt_files, validate_task_value, validate_workflow_value,
};

/// A validated task together with its prompt template contents.
///
/// Prompt paths are resolved relative to the original task file when loading,
/// so the returned bundle is self-contained and safe to persist in a run
/// directory for crash resume and offline replay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct TaskBundle {
    /// Validated task definition.
    pub task: Task,
    /// Raw Markdown prompt template referencing only `inputs.*`.
    pub prompt_template: String,
    /// Optional raw Markdown system prompt template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_template: Option<String>,
}

impl TaskBundle {
    /// Render the task prompt for one attempt's resolved inputs.
    pub fn render_prompt(&self, inputs: &Value) -> Result<String, TemplateError> {
        render_prompt_template(&self.prompt_template, inputs)
    }

    /// Render the optional system prompt for one attempt's resolved inputs.
    pub fn render_system_prompt(&self, inputs: &Value) -> Result<Option<String>, TemplateError> {
        self.system_prompt_template
            .as_deref()
            .map(|text| render_prompt_template(text, inputs))
            .transpose()
    }
}

fn render_prompt_template(text: &str, inputs: &Value) -> Result<String, TemplateError> {
    let template = Template::parse(text)?;
    template.render_string(inputs, &BTreeMap::new())
}

/// Errors from loading or validating specification files.
#[derive(Debug, Error)]
pub enum LoadError {
    /// A file or directory could not be read or walked.
    #[error("I/O error at {path}: {source}")]
    Io {
        /// Path involved.
        path: PathBuf,
        /// Underlying operating-system error.
        #[source]
        source: std::io::Error,
    },
    /// JSON parsing failed.
    #[error("invalid JSON in {path}: {source}")]
    Json {
        /// File containing invalid JSON.
        path: PathBuf,
        /// Parser diagnostic.
        #[source]
        source: serde_json::Error,
    },
    /// Document kind was missing or wrong for the requested loader.
    #[error("{path}: expected `kind` `{expected}`")]
    UnexpectedKind {
        /// File that was loaded.
        path: PathBuf,
        /// Expected document kind.
        expected: &'static str,
    },
    /// One or more validation issues were found.
    #[error("{}", format_issues(path, issues))]
    Invalid {
        /// File or directory with problems.
        path: PathBuf,
        /// Validation diagnostics.
        issues: Vec<Issue>,
    },
    /// Two task files declare the same task name.
    #[error("duplicate task name `{name}` declared in both {first} and {second}")]
    DuplicateTask {
        /// Duplicated name.
        name: String,
        /// First file declaring the task.
        first: PathBuf,
        /// Second file declaring the task.
        second: PathBuf,
    },
    /// A workflow references tasks missing from the loaded catalog.
    #[error("workflow references unknown task(s): {tasks}")]
    UnknownTasks {
        /// Missing task names in sorted order.
        tasks: String,
    },
}

fn format_issues(path: &Path, issues: &[Issue]) -> String {
    let mut output = format!("{} validation failed:", path.display());
    for issue in issues {
        output.push_str("\n  ");
        output.push_str(&issue.location);
        output.push_str(": ");
        output.push_str(&issue.message);
    }
    output
}

fn read_text(path: &Path) -> Result<String, LoadError> {
    fs::read_to_string(path).map_err(|source| LoadError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn parse_json(path: &Path) -> Result<Value, LoadError> {
    let text = read_text(path)?;
    serde_json::from_str(&text).map_err(|source| LoadError::Json {
        path: path.to_path_buf(),
        source,
    })
}

/// Load and validate a workflow document from a JSON file.
pub fn load_workflow_file(path: &Path) -> Result<Workflow, LoadError> {
    let value = parse_json(path)?;
    match value.get("kind").and_then(Value::as_str) {
        Some(WORKFLOW_KIND) => {}
        _ => {
            return Err(LoadError::UnexpectedKind {
                path: path.to_path_buf(),
                expected: WORKFLOW_KIND,
            });
        }
    }
    let issues = validate_workflow_value(&value);
    if !issues.is_empty() {
        return Err(LoadError::Invalid {
            path: path.to_path_buf(),
            issues,
        });
    }
    serde_json::from_value(value).map_err(|source| LoadError::Json {
        path: path.to_path_buf(),
        source,
    })
}

/// Load and validate one task file along with its prompt templates.
pub fn load_task_file(path: &Path) -> Result<TaskBundle, LoadError> {
    let value = parse_json(path)?;
    match value.get("kind").and_then(Value::as_str) {
        Some(TASK_KIND) => {}
        _ => {
            return Err(LoadError::UnexpectedKind {
                path: path.to_path_buf(),
                expected: TASK_KIND,
            });
        }
    }
    let mut issues = validate_task_value(&value);
    let parsed: Option<Task> = serde_json::from_value(value).ok();
    if let Some(task) = &parsed {
        issues.extend(check_task_prompt_files(task, path));
    }
    if !issues.is_empty() {
        return Err(LoadError::Invalid {
            path: path.to_path_buf(),
            issues,
        });
    }
    let task = parsed.ok_or_else(|| LoadError::UnexpectedKind {
        path: path.to_path_buf(),
        expected: TASK_KIND,
    })?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let prompt_template = read_text(&base.join(&task.prompt))?;
    let system_prompt_template = match &task.system_prompt {
        Some(relative) => Some(read_text(&base.join(relative))?),
        None => None,
    };
    Ok(TaskBundle {
        task,
        prompt_template,
        system_prompt_template,
    })
}

fn collect_json_files(paths: &[PathBuf]) -> Result<Vec<(PathBuf, bool)>, LoadError> {
    let mut files: BTreeMap<PathBuf, bool> = BTreeMap::new();
    for path in paths {
        if path.is_file() {
            files.insert(path.clone(), true);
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
                let entry = entry.map_err(|error| LoadError::Io {
                    path: path.clone(),
                    source: std::io::Error::other(error.to_string()),
                })?;
                if entry.file_type().is_file()
                    && entry.path().extension().and_then(|ext| ext.to_str()) == Some("json")
                {
                    files.entry(entry.into_path()).or_insert(false);
                }
            }
        } else {
            return Err(LoadError::Io {
                path: path.clone(),
                source: std::io::Error::new(std::io::ErrorKind::NotFound, "path does not exist"),
            });
        }
    }
    Ok(files.into_iter().collect())
}

/// Load all task documents from files or directories into a catalog keyed by
/// task name.
///
/// Non-task JSON files found while walking directories are ignored; explicit
/// task files must have `kind: Task`. Duplicate task names are rejected.
pub fn load_task_catalog(paths: &[PathBuf]) -> Result<BTreeMap<String, TaskBundle>, LoadError> {
    let files = collect_json_files(paths)?;
    let mut catalog: BTreeMap<String, TaskBundle> = BTreeMap::new();
    let mut sources: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (file, explicit) in files {
        let value = parse_json(&file)?;
        if value.get("kind").and_then(Value::as_str) != Some(TASK_KIND) {
            if explicit {
                return Err(LoadError::UnexpectedKind {
                    path: file,
                    expected: TASK_KIND,
                });
            }
            continue;
        }
        let bundle = load_task_file(&file)?;
        let name = bundle.task.name.clone();
        if let Some(first) = sources.get(&name) {
            return Err(LoadError::DuplicateTask {
                name,
                first: first.clone(),
                second: file,
            });
        }
        sources.insert(name.clone(), file);
        catalog.insert(name, bundle);
    }
    Ok(catalog)
}

/// Return task search locations derived from the workflow file's location.
///
/// Workflows conventionally live in a `workflows/` directory beside `tasks/`;
/// when that layout is detected the sibling `tasks/` directory is used,
/// otherwise the workflow's own directory is searched.
pub fn default_task_paths(workflow_path: &Path) -> Vec<PathBuf> {
    let parent = workflow_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if parent.file_name().and_then(|name| name.to_str()) == Some("workflows")
        && let Some(root) = parent.parent()
    {
        let sibling = root.join("tasks");
        if sibling.is_dir() {
            return vec![sibling];
        }
    }
    vec![parent.to_path_buf()]
}

/// Ensure every task referenced by the workflow exists in the catalog.
pub fn verify_workflow_tasks(
    workflow: &Workflow,
    catalog: &BTreeMap<String, TaskBundle>,
) -> Result<(), LoadError> {
    let mut missing = BTreeSet::new();
    for stage in &workflow.steps {
        match stage {
            Stage::Task(step) => {
                if !catalog.contains_key(&step.task) {
                    missing.insert(step.task.clone());
                }
            }
            Stage::Parallel(parallel) => {
                for branch in &parallel.parallel {
                    for step in &branch.steps {
                        if !catalog.contains_key(&step.task) {
                            missing.insert(step.task.clone());
                        }
                    }
                }
            }
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(LoadError::UnknownTasks {
            tasks: missing.into_iter().collect::<Vec<_>>().join(", "),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    use super::*;

    struct TempTree(PathBuf);

    impl TempTree {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "gru-load-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_json(path: &Path, value: &serde_json::Value) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
    }

    fn task_json(name: &str, prompt: &str) -> serde_json::Value {
        let system = Path::new(prompt)
            .with_file_name("system.md")
            .to_string_lossy()
            .into_owned();
        json!({
            "apiVersion": "gru/v1",
            "kind": "Task",
            "name": name,
            "description": "loader test task",
            "backend": "claude",
            "prompt": prompt,
            "systemPrompt": system,
            "tools": {"allow": ["Read"], "deny": []},
            "inputSchema": {
                "type": "object",
                "required": ["name"],
                "properties": {"name": {"type": "string"}}
            },
            "outputSchema": {"type": "object"},
            "limits": {"timeoutSeconds": 30, "maxBudgetUsd": 1.0},
            "retry": {"max": 0, "on": ["schema_invalid"]}
        })
    }

    fn workflow_json(steps: serde_json::Value) -> serde_json::Value {
        json!({
            "apiVersion": "gru/v1",
            "kind": "Workflow",
            "name": "loader-test",
            "inputs": {"type": "object"},
            "steps": steps,
            "outputs": {},
            "limits": {"maxRunBudgetUsd": 5.0, "maxConcurrency": 2}
        })
    }

    #[test]
    fn workflow_loader_reports_io_json_kind_and_validation_errors() {
        let tree = TempTree::new("workflow");
        let missing = tree.0.join("missing.json");
        assert!(matches!(
            load_workflow_file(&missing),
            Err(LoadError::Io { .. })
        ));

        let bad_json = tree.0.join("bad.json");
        fs::write(&bad_json, b"{not json").unwrap();
        assert!(matches!(
            load_workflow_file(&bad_json),
            Err(LoadError::Json { .. })
        ));

        let wrong_kind = tree.0.join("task.json");
        write_json(&wrong_kind, &json!({"kind": "Task"}));
        assert!(matches!(
            load_workflow_file(&wrong_kind),
            Err(LoadError::UnexpectedKind { .. })
        ));

        let invalid = tree.0.join("invalid.json");
        write_json(&invalid, &json!({"kind": "Workflow"}));
        assert!(matches!(
            load_workflow_file(&invalid),
            Err(LoadError::Invalid { .. })
        ));

        let valid = tree.0.join("valid.json");
        write_json(
            &valid,
            &workflow_json(json!([{"id": "one", "task": "task-a", "inputs": {}}])),
        );
        let workflow = load_workflow_file(&valid).unwrap();
        assert_eq!(workflow.name, "loader-test");
        assert_eq!(workflow.steps.len(), 1);
    }

    #[test]
    fn task_loader_renders_prompts_and_reports_missing_or_invalid_files() {
        let tree = TempTree::new("task");
        let prompts = tree.0.join("prompts");
        fs::create_dir_all(&prompts).unwrap();
        fs::write(prompts.join("prompt.md"), "Hello ${{ inputs.name }}").unwrap();
        fs::write(prompts.join("system.md"), "System ${{ inputs.name }}").unwrap();
        let task_path = tree.0.join("task-a.json");
        write_json(&task_path, &task_json("task-a", "prompts/prompt.md"));
        let bundle = load_task_file(&task_path).unwrap();
        let inputs = json!({"name": "Ada"});
        assert_eq!(bundle.render_prompt(&inputs).unwrap(), "Hello Ada");
        assert_eq!(
            bundle.render_system_prompt(&inputs).unwrap().as_deref(),
            Some("System Ada")
        );

        let wrong_kind = tree.0.join("wrong.json");
        write_json(&wrong_kind, &json!({"kind": "Workflow"}));
        assert!(matches!(
            load_task_file(&wrong_kind),
            Err(LoadError::UnexpectedKind { .. })
        ));

        let invalid_path = tree.0.join("invalid.json");
        let mut invalid = task_json("invalid", "prompts/prompt.md");
        invalid["limits"]["timeoutSeconds"] = json!(0);
        write_json(&invalid_path, &invalid);
        assert!(matches!(
            load_task_file(&invalid_path),
            Err(LoadError::Invalid { .. })
        ));

        let missing_prompt = tree.0.join("missing-prompt.json");
        write_json(&missing_prompt, &task_json("task-b", "prompts/absent.md"));
        assert!(matches!(
            load_task_file(&missing_prompt),
            Err(LoadError::Invalid { .. }) | Err(LoadError::Io { .. })
        ));

        // A valid task whose system prompt vanished after validation fails at
        // read time.
        fs::remove_file(prompts.join("system.md")).unwrap();
        let missing_system = tree.0.join("missing-system.json");
        write_json(&missing_system, &task_json("task-c", "prompts/prompt.md"));
        assert!(matches!(
            load_task_file(&missing_system),
            Err(LoadError::Invalid { .. }) | Err(LoadError::Io { .. })
        ));
    }

    #[test]
    fn catalog_scans_directories_ignores_non_tasks_and_rejects_duplicates() {
        let tree = TempTree::new("catalog");
        let tasks_dir = tree.0.join("tasks");
        let prompts = tree.0.join("prompts");
        fs::create_dir_all(&tasks_dir).unwrap();
        fs::create_dir_all(&prompts).unwrap();
        fs::write(prompts.join("prompt.md"), "Do ${{ inputs.name }}").unwrap();
        fs::write(prompts.join("system.md"), "System ${{ inputs.name }}").unwrap();
        write_json(
            &tasks_dir.join("a.json"),
            &task_json("task-a", "../prompts/prompt.md"),
        );
        write_json(
            &tasks_dir.join("b.json"),
            &task_json("task-b", "../prompts/prompt.md"),
        );
        // A workflow JSON in the directory is ignored when scanning for tasks.
        write_json(
            &tasks_dir.join("workflow.json"),
            &workflow_json(json!([{"id": "one", "task": "task-a", "inputs": {}}])),
        );
        fs::write(tasks_dir.join("notes.txt"), "ignored").unwrap();
        fs::create_dir_all(tasks_dir.join("target")).unwrap();
        fs::write(tasks_dir.join("target").join("ignored.json"), "not json").unwrap();

        let catalog = load_task_catalog(std::slice::from_ref(&tasks_dir)).unwrap();
        assert_eq!(catalog.len(), 2);
        assert!(catalog.contains_key("task-a"));
        assert!(catalog.contains_key("task-b"));

        // Explicit non-task files are rejected.
        let workflow_file = tasks_dir.join("workflow.json");
        assert!(matches!(
            load_task_catalog(&[workflow_file]),
            Err(LoadError::UnexpectedKind { .. })
        ));

        // Malformed JSON in a walked directory is still an error.
        fs::write(tasks_dir.join("malformed.json"), "{").unwrap();
        assert!(matches!(
            load_task_catalog(std::slice::from_ref(&tasks_dir)),
            Err(LoadError::Json { .. })
        ));
        fs::remove_file(tasks_dir.join("malformed.json")).unwrap();

        // Duplicate task names across files are rejected.
        write_json(
            &tasks_dir.join("a-copy.json"),
            &task_json("task-a", "../prompts/prompt.md"),
        );
        assert!(matches!(
            load_task_catalog(std::slice::from_ref(&tasks_dir)),
            Err(LoadError::DuplicateTask { .. })
        ));
        fs::remove_file(tasks_dir.join("a-copy.json")).unwrap();

        // Non-existent paths report I/O errors.
        assert!(matches!(
            load_task_catalog(&[tree.0.join("absent")]),
            Err(LoadError::Io { .. })
        ));
    }

    #[test]
    fn task_paths_default_to_sibling_tasks_and_verify_missing_tasks() {
        let tree = TempTree::new("paths");
        let workflows = tree.0.join("workflows");
        fs::create_dir_all(&workflows).unwrap();
        let workflow = workflows.join("main.json");
        // Without a sibling tasks directory the workflow directory is searched.
        assert_eq!(default_task_paths(&workflow), vec![workflows.clone()]);
        let sibling_tasks = tree.0.join("tasks");
        fs::create_dir_all(&sibling_tasks).unwrap();
        assert_eq!(default_task_paths(&workflow), vec![sibling_tasks.clone()]);
        // A workflow at the root uses its own directory.
        let root_workflow = tree.0.join("main.json");
        assert_eq!(default_task_paths(&root_workflow), vec![tree.0.clone()]);

        let workflow = load_workflow_file(&{
            let path = workflows.join("validation.json");
            write_json(
                &path,
                &workflow_json(json!([
                    {"id": "one", "task": "missing-a", "inputs": {}},
                    {
                        "id": "parallel",
                        "parallel": [
                            {"id": "left", "steps": [{"id": "l", "task": "missing-b", "inputs": {}}]},
                            {"id": "right", "steps": [{"id": "r", "task": "task-a", "inputs": {}}]}
                        ]
                    }
                ])),
            );
            path
        })
        .unwrap();
        let prompts = tree.0.join("prompts");
        fs::create_dir_all(&prompts).unwrap();
        fs::write(prompts.join("prompt.md"), "Do ${{ inputs.name }}").unwrap();
        fs::write(prompts.join("system.md"), "System ${{ inputs.name }}").unwrap();
        write_json(
            &sibling_tasks.join("a.json"),
            &task_json("task-a", "../prompts/prompt.md"),
        );
        let catalog = load_task_catalog(std::slice::from_ref(&sibling_tasks)).unwrap();
        let error = verify_workflow_tasks(&workflow, &catalog).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("missing-a"), "{message}");
        assert!(message.contains("missing-b"), "{message}");
    }
}
