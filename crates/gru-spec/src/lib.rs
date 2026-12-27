//! `gru-spec`: typed JSON specs, generated schemas, templates and validation.
//!
//! This crate is the single source of truth for the `gru/v1` specification
//! language. It is pure and synchronous: no processes, network or async runtime.

pub mod load;
pub mod model;
pub mod schema;
pub mod template;
pub mod validate;

pub use load::{LoadError, TaskBundle, load_task_catalog, load_task_file, load_workflow_file};
pub use model::{
    API_VERSION, Backend, Branch, ParallelStage, RetryCondition, RetryPolicy, Stage, TASK_KIND,
    Task, TaskLimits, TaskStep, ToolsConfig, WORKFLOW_KIND, Workflow, WorkflowLimits,
};
