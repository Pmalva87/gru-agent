//! Command line interface for `gru-agent`.

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{ArgGroup, Parser, Subcommand};
use gru_cli::runtime::{
    LiveBackendFactory, RunOptions, execute_resume, execute_run, inspect_run, replay_run,
};
use gru_core::{Command as EngineCommand, RunSnapshot, RunState};
use gru_spec::schema;
use gru_spec::validate::validate_paths;

#[derive(Debug, Parser)]
#[command(
    name = "gru",
    version,
    about = "Deterministic workflow engine for headless Claude Code and OpenCode sessions"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Validate workflow and task specification files or directories
    Validate {
        /// JSON spec files, or directories walked recursively for *.json files
        #[arg(value_name = "PATH", required = true)]
        paths: Vec<PathBuf>,
    },
    /// Write or check the generated JSON meta-schemas
    #[command(group(
        ArgGroup::new("mode")
            .required(true)
            .multiple(false)
            .args(["write", "check"])
    ))]
    Schema {
        /// Write schema files into the target directory
        #[arg(long)]
        write: bool,
        /// Verify that committed schema files match generator output
        #[arg(long)]
        check: bool,
        /// Directory containing the generated schema files
        #[arg(long, value_name = "DIR", default_value = "schemas")]
        dir: PathBuf,
    },
    /// Start a new run from a workflow and inputs
    Run {
        /// Workflow JSON document
        workflow: PathBuf,
        /// Inputs JSON document (use `-` for stdin)
        #[arg(long, value_name = "FILE")]
        input: PathBuf,
        /// Target repository (default: current directory)
        #[arg(long, value_name = "DIR", default_value = ".")]
        repo: PathBuf,
        /// Base revision pinned for task worktrees
        #[arg(long, value_name = "REV", default_value = "HEAD")]
        base: String,
        /// Explicit task spec file or directory (repeatable)
        #[arg(long = "tasks", value_name = "PATH")]
        tasks: Vec<PathBuf>,
        /// Override the user state directory
        #[arg(long, value_name = "DIR")]
        state_dir: Option<PathBuf>,
        /// Explicit run identifier
        #[arg(long, value_name = "ID")]
        run_id: Option<String>,
        /// Allow starting from a dirty main working tree
        #[arg(long)]
        allow_dirty: bool,
        /// Validate and render initial attempts without spawning agents
        #[arg(long)]
        dry_run: bool,
        /// Claude Code executable path
        #[arg(long, value_name = "PROGRAM", env = "GRU_CLAUDE_BIN")]
        claude_bin: Option<PathBuf>,
    },
    /// Resume an interrupted run from its journal
    Resume {
        /// Run identifier
        run_id: String,
        /// Override the user state directory
        #[arg(long, value_name = "DIR")]
        state_dir: Option<PathBuf>,
        /// Claude Code executable path
        #[arg(long, value_name = "PROGRAM", env = "GRU_CLAUDE_BIN")]
        claude_bin: Option<PathBuf>,
    },
    /// Print run summary, attempts, budgets and validation errors
    Inspect {
        /// Run identifier
        run_id: String,
        /// Override the user state directory
        #[arg(long, value_name = "DIR")]
        state_dir: Option<PathBuf>,
        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Re-drive the pure engine from the journal and verify decisions
    Replay {
        /// Run identifier
        run_id: String,
        /// Override the user state directory
        #[arg(long, value_name = "DIR")]
        state_dir: Option<PathBuf>,
        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Validate { paths } => run_validate(&paths),
        Command::Schema { write, check, dir } => run_schema(write, check, &dir),
        Command::Run {
            workflow,
            input,
            repo,
            base,
            tasks,
            state_dir,
            run_id,
            allow_dirty,
            dry_run,
            claude_bin,
        } => run_start(
            &workflow,
            &input,
            &repo,
            &base,
            &tasks,
            state_dir.as_deref(),
            run_id,
            allow_dirty,
            dry_run,
            claude_bin.as_deref(),
        ),
        Command::Resume {
            run_id,
            state_dir,
            claude_bin,
        } => run_resume(&run_id, state_dir.as_deref(), claude_bin.as_deref()),
        Command::Inspect {
            run_id,
            state_dir,
            json,
        } => run_inspect(&run_id, state_dir.as_deref(), json),
        Command::Replay {
            run_id,
            state_dir,
            json,
        } => run_replay(&run_id, state_dir.as_deref(), json),
    }
}

fn claude_program(override_path: Option<&std::path::Path>) -> PathBuf {
    override_path
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("claude"))
}

#[allow(clippy::too_many_arguments)]
fn run_start(
    workflow: &std::path::Path,
    input: &std::path::Path,
    repo: &std::path::Path,
    base: &str,
    tasks: &[PathBuf],
    state_dir: Option<&std::path::Path>,
    run_id: Option<String>,
    allow_dirty: bool,
    dry_run: bool,
    claude_bin: Option<&std::path::Path>,
) -> ExitCode {
    let options = RunOptions {
        workflow_path: workflow.to_path_buf(),
        input_path: input.to_path_buf(),
        task_paths: tasks.to_vec(),
        repo: repo.to_path_buf(),
        base: base.to_owned(),
        state_dir: state_dir.map(std::path::Path::to_path_buf),
        run_id,
        allow_dirty,
    };
    if dry_run {
        return match gru_cli::runtime::dry_run(&options) {
            Ok(report) => {
                println!(
                    "dry-run: workflow {} (base {})",
                    report.workflow, report.base_commit
                );
                for start in &report.starts {
                    println!(
                        "would start {}#{} task {} mode {:?} timeout {}s budget ${}",
                        start.step_id,
                        start.attempt,
                        start.task,
                        start.mode,
                        start.timeout_seconds,
                        start.max_budget_usd
                    );
                    if let Ok(inputs) = serde_json::to_string(&start.inputs) {
                        println!("  inputs: {inputs}");
                    }
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("error: {error}");
                ExitCode::from(1)
            }
        };
    }
    let factory = Box::new(LiveBackendFactory::new(claude_program(claude_bin)));
    match execute_run(&options, factory) {
        Ok(report) => report_exit(&report, "run"),
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(1)
        }
    }
}

fn run_resume(
    run_id: &str,
    state_dir: Option<&std::path::Path>,
    claude_bin: Option<&std::path::Path>,
) -> ExitCode {
    let factory = Box::new(LiveBackendFactory::new(claude_program(claude_bin)));
    match execute_resume(run_id, state_dir, factory) {
        Ok(report) => report_exit(&report, "resume"),
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(1)
        }
    }
}

fn report_exit(report: &gru_cli::runtime::RunReport, verb: &str) -> ExitCode {
    println!(
        "{verb} {}: {}",
        report.run_id,
        describe_state(&report.snapshot)
    );
    println!("runDir: {}", report.run_dir.display());
    println!("journalRecords: {}", report.journal_records);
    println!("spentUsd: {}", report.snapshot.spent_usd);
    if let Some(outputs) = &report.snapshot.outputs
        && let Ok(pretty) = serde_json::to_string_pretty(outputs)
    {
        println!("outputs: {pretty}");
    }
    if report.snapshot.state.is_terminal() && !matches!(report.snapshot.state, RunState::Succeeded)
    {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn describe_state(snapshot: &RunSnapshot) -> String {
    match &snapshot.state {
        RunState::Running => "running".to_owned(),
        RunState::Succeeded => "succeeded".to_owned(),
        RunState::Cancelled => "cancelled".to_owned(),
        RunState::Failed { reason } => format!(
            "failed: {}",
            serde_json::to_string(reason).unwrap_or_else(|_| format!("{reason:?}"))
        ),
    }
}

fn print_inspection(
    prefix: &str,
    inspection: &gru_cli::runtime::RunInspection,
    json: bool,
) -> ExitCode {
    if json {
        match serde_json::to_string_pretty(inspection) {
            Ok(text) => println!("{text}"),
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::from(1);
            }
        }
        return ExitCode::SUCCESS;
    }
    println!("{prefix} {}", inspection.run_id);
    println!("state: {}", describe_state(&inspection.snapshot));
    println!("spentUsd: {}", inspection.snapshot.spent_usd);
    println!("finished: {}", inspection.finished);
    println!("pendingDecision: {}", inspection.pending_decision);
    println!(
        "journal: {} records (decisions checked {}, events {}, raw backend events {}, cache hits {})",
        inspection.journal_records,
        inspection.decisions_checked,
        inspection.events_applied,
        inspection.raw_events,
        inspection.cache_hits
    );
    if let Some(outputs) = &inspection.snapshot.outputs
        && let Ok(pretty) = serde_json::to_string_pretty(outputs)
    {
        println!("outputs: {pretty}");
    }
    if !inspection.pending_commands.is_empty() {
        let pending: Vec<String> = inspection
            .pending_commands
            .iter()
            .map(|command| match command {
                EngineCommand::StartAttempt(start) => {
                    format!("start {}#{} ({})", start.step_id, start.attempt, start.task)
                }
                EngineCommand::CancelAttempt(cancel) => {
                    format!("cancel {}#{}", cancel.step_id, cancel.attempt)
                }
            })
            .collect();
        println!("pendingCommands: {}", pending.join(", "));
    }
    if !inspection.attempts.is_empty() {
        println!("attempts:");
        for attempt in &inspection.attempts {
            let task = attempt
                .task
                .as_deref()
                .map_or_else(String::new, |task| format!(" task={task}"));
            let detail = attempt
                .detail
                .as_deref()
                .map_or_else(String::new, |detail| format!(" ({detail})"));
            println!(
                "  {}#{} {} {}{detail}",
                attempt.step_id, attempt.attempt, attempt.status, task
            );
        }
    }
    ExitCode::SUCCESS
}

fn run_inspect(run_id: &str, state_dir: Option<&std::path::Path>, json: bool) -> ExitCode {
    match inspect_run(run_id, state_dir) {
        Ok(inspection) => print_inspection("run", &inspection, json),
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(1)
        }
    }
}

fn run_replay(run_id: &str, state_dir: Option<&std::path::Path>, json: bool) -> ExitCode {
    match replay_run(run_id, state_dir) {
        Ok(inspection) => print_inspection("replay ok:", &inspection, json),
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(1)
        }
    }
}

fn run_validate(paths: &[PathBuf]) -> ExitCode {
    let summary = validate_paths(paths);

    for diagnostic in &summary.diagnostics {
        eprintln!("{diagnostic}");
    }

    if summary.is_ok() {
        println!(
            "ok: validated {} file(s): {} workflow(s), {} task(s)",
            summary.files_checked, summary.workflows_checked, summary.tasks_checked
        );
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "failed: {} issue(s) across {} file(s) checked",
            summary.diagnostics.len(),
            summary.files_checked
        );
        ExitCode::from(1)
    }
}

fn run_schema(write: bool, check: bool, dir: &std::path::Path) -> ExitCode {
    if write {
        if let Err(error) = fs::create_dir_all(dir) {
            eprintln!("cannot create schema directory {}: {error}", dir.display());
            return ExitCode::from(1);
        }
        for (name, contents) in schema::schema_documents() {
            let path = dir.join(name);
            if let Err(error) = fs::write(&path, contents) {
                eprintln!("cannot write {}: {error}", path.display());
                return ExitCode::from(1);
            }
            println!("wrote {}", path.display());
        }
        ExitCode::SUCCESS
    } else if check {
        let mut stale = false;
        for (name, expected) in schema::schema_documents() {
            let path = dir.join(name);
            match fs::read_to_string(&path) {
                Ok(actual) if actual == expected => {}
                Ok(_) => {
                    eprintln!(
                        "{} is out of date; run `cargo run -p gru-cli -- schema --write`",
                        path.display()
                    );
                    stale = true;
                }
                Err(error) => {
                    eprintln!("cannot read {}: {error}", path.display());
                    stale = true;
                }
            }
        }
        if stale {
            ExitCode::from(1)
        } else {
            println!("schemas are up to date");
            ExitCode::SUCCESS
        }
    } else {
        unreachable!("clap requires --write or --check")
    }
}
