//! Generated JSON Schema (draft 2020-12) meta-schemas for spec files.
//!
//! The Rust types in [`crate::model`] are the source of truth. `gru schema
//! --write` regenerates the committed files in `schemas/`, and CI runs `gru
//! schema --check` to catch drift.

use schemars::{JsonSchema, generate::SchemaSettings};
use serde_json::Value;

use crate::model::{Task, Workflow};

/// File name of the generated workflow meta-schema.
pub const WORKFLOW_SCHEMA_FILE: &str = "workflow.schema.json";
/// File name of the generated task meta-schema.
pub const TASK_SCHEMA_FILE: &str = "task.schema.json";

fn render_schema<T: JsonSchema>() -> String {
    let schema = SchemaSettings::draft2020_12()
        .into_generator()
        .into_root_schema_for::<T>();
    let value = serde_json::to_value(schema).expect("generated schema must serialize to JSON");
    format!(
        "{}\n",
        serde_json::to_string_pretty(&value).expect("generated schema must format as JSON")
    )
}

/// Render the workflow meta-schema as pretty JSON with a trailing newline.
pub fn workflow_schema_string() -> String {
    render_schema::<Workflow>()
}

/// Render the task meta-schema as pretty JSON with a trailing newline.
pub fn task_schema_string() -> String {
    render_schema::<Task>()
}

/// Render the workflow meta-schema as a JSON value.
pub fn workflow_schema() -> Value {
    serde_json::from_str(&workflow_schema_string())
        .expect("generated workflow schema must parse as JSON")
}

/// Render the task meta-schema as a JSON value.
pub fn task_schema() -> Value {
    serde_json::from_str(&task_schema_string()).expect("generated task schema must parse as JSON")
}

/// Return both `(file_name, contents)` schema documents in a stable order.
pub fn schema_documents() -> Vec<(&'static str, String)> {
    vec![
        (WORKFLOW_SCHEMA_FILE, workflow_schema_string()),
        (TASK_SCHEMA_FILE, task_schema_string()),
    ]
}
