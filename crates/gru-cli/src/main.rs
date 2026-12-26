//! Command line interface for `gru-agent`.

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{ArgGroup, Parser, Subcommand};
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
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Validate { paths } => run_validate(&paths),
        Command::Schema { write, check, dir } => run_schema(write, check, &dir),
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
