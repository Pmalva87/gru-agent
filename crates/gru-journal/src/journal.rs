use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use gru_core::{Command, Event, RunEngine, RunSnapshot};
use gru_spec::{Task, Workflow};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Version stored in every journal line.
pub const JOURNAL_VERSION: u32 = 1;
/// File name inside a run directory.
pub const JOURNAL_FILE_NAME: &str = "journal.jsonl";

/// Join a run directory with the journal file name.
pub fn journal_path(run_dir: &Path) -> PathBuf {
    run_dir.join(JOURNAL_FILE_NAME)
}

/// Hex-encoded SHA-256 digest.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}

/// Deterministic canonical JSON serialization with object keys sorted.
///
/// `serde_json::Value` uses sorted maps by default, but sorting explicitly
/// keeps hashes and checksums independent of any future `preserve_order`
/// feature selection.
pub fn canonical_json(value: &Value) -> String {
    let mut output = String::new();
    write_canonical(value, &mut output);
    output
}

fn write_canonical(value: &Value, output: &mut String) {
    match value {
        Value::Null => output.push_str("null"),
        Value::Bool(true) => output.push_str("true"),
        Value::Bool(false) => output.push_str("false"),
        Value::Number(number) => output.push_str(&number.to_string()),
        Value::String(text) => {
            output
                .push_str(&serde_json::to_string(text).expect("serializing a string cannot fail"));
        }
        Value::Array(items) => {
            output.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                write_canonical(item, output);
            }
            output.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by_key(|(key, _)| *key);
            output.push('{');
            for (index, (key, item)) in entries.into_iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                output
                    .push_str(&serde_json::to_string(key).expect("serializing a key cannot fail"));
                output.push(':');
                write_canonical(item, output);
            }
            output.push('}');
        }
    }
}

/// SHA-256 of a value's canonical JSON representation.
pub fn digest_json(value: &Value) -> String {
    sha256_hex(canonical_json(value).as_bytes())
}

/// One committed journal record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JournalRecord {
    /// Metadata pinned at the start of a run. Raw inputs and prompts are not
    /// stored; only digests and run-shaping limits are kept.
    RunStarted {
        /// Workflow identifier.
        workflow_name: String,
        /// Digest of canonical workflow JSON.
        workflow_sha256: String,
        /// Digest of the canonical task catalog JSON.
        tasks_sha256: String,
        /// Digest of resolved run input JSON.
        inputs_sha256: String,
        /// Pinned base commit.
        base_commit: String,
        /// Run spend ceiling.
        max_run_budget_usd: f64,
        /// Run concurrency ceiling.
        max_concurrency: u32,
    },
    /// Commands returned by one engine call.
    Decision {
        /// Commands produced by `start`, `handle` or `cancel`.
        commands: Vec<Command>,
    },
    /// Normalized fact fed into the engine.
    EngineEvent {
        /// Event supplied to `RunEngine::handle`.
        event: Event,
    },
    /// The runtime requested cooperative cancellation.
    CancelRequested,
    /// Raw normalized backend event captured for audit and future adapters.
    RawBackendEvent {
        /// Step that produced the event.
        step_id: String,
        /// Attempt that produced the event.
        attempt: u32,
        /// JSON event payload.
        event: Value,
    },
    /// Informational record that an attempt outcome came from the cache.
    CacheHit {
        /// Content-addressed attempt key.
        key: String,
    },
    /// Terminal snapshot of the engine.
    RunFinished {
        /// Final run state, outputs, spend and empty active set.
        snapshot: RunSnapshot,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct JournalLine {
    version: u32,
    run_id: String,
    seq: u64,
    payload: JournalRecord,
    checksum: String,
}

/// Errors from opening, appending to or replaying a journal.
#[derive(Debug, Error)]
pub enum JournalError {
    /// Filesystem operation failed.
    #[error("journal I/O error at {path}: {source}")]
    Io {
        /// Path involved.
        path: PathBuf,
        /// Underlying operating-system error.
        #[source]
        source: std::io::Error,
    },
    /// JSON encoding or decoding failed.
    #[error("journal JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// Run identifier is empty, too long or contains unsupported characters.
    #[error("invalid run id `{0}` (use 1-128 ASCII letters, digits, `-`, `_` or `.`)")]
    InvalidRunId(String),
    /// A new journal was requested where a non-empty journal already exists.
    #[error("journal already exists at {0}")]
    AlreadyExists(PathBuf),
    /// No journal file exists in the requested directory.
    #[error("journal not found at {0}")]
    NotFound(PathBuf),
    /// A journal file has no complete records and no explicit run id was given.
    #[error("journal at {0} has no committed records")]
    EmptyJournal(PathBuf),
    /// A complete line is malformed or fails validation.
    #[error("corrupt journal line {line} in {path}: {message}")]
    CorruptLine {
        /// Journal path.
        path: PathBuf,
        /// One-based line number.
        line: usize,
        /// Validation detail.
        message: String,
    },
    /// A line uses a different journal format version.
    #[error("unsupported journal version {found} at line {line} (expected {JOURNAL_VERSION})")]
    UnsupportedVersion {
        /// One-based line number.
        line: usize,
        /// Version found in the line.
        found: u32,
    },
    /// A line belongs to another run.
    #[error("journal run id mismatch at line {line}: expected `{expected}`, found `{found}`")]
    RunIdMismatch {
        /// One-based line number.
        line: usize,
        /// Expected run id.
        expected: String,
        /// Run id found in the line.
        found: String,
    },
    /// Sequence numbers are not contiguous.
    #[error("journal sequence mismatch at line {line}: expected {expected}, found {found}")]
    SequenceMismatch {
        /// One-based line number.
        line: usize,
        /// Expected sequence number.
        expected: u64,
        /// Sequence number found.
        found: u64,
    },
    /// A line checksum does not match its contents.
    #[error("journal checksum mismatch at line {line}")]
    ChecksumMismatch {
        /// One-based line number.
        line: usize,
    },
    /// Recorded decisions or metadata do not match a fresh engine run.
    #[error("journal replay failed: {0}")]
    Replay(String),
    /// The engine rejected a replayed operation.
    #[error("engine rejected replayed operation: {0}")]
    Engine(#[from] gru_core::EngineError),
}

/// Result of replaying a journal through a fresh engine.
#[derive(Debug)]
pub struct ReplayOutcome {
    /// Rebuilt engine, at the final or crash-prefix state.
    pub engine: RunEngine,
    /// Commands from the last engine call if no matching `Decision` record was
    /// committed yet; empty when the journal is complete or ends after a
    /// committed decision.
    pub pending_commands: Vec<Command>,
    /// True when a `Decision` record is still pending, including the initial
    /// decision after `start` or one produced by an `EngineEvent` or
    /// `CancelRequested`, even when that decision has no commands.
    pub pending_decision: bool,
    /// True when a matching `RunFinished` record completed the journal.
    pub finished: bool,
    /// Number of decision records verified against the engine.
    pub decisions_checked: usize,
    /// Number of engine events applied.
    pub events_applied: usize,
    /// Number of raw backend event records skipped as informational.
    pub raw_events: usize,
    /// Number of cache-hit records skipped as informational.
    pub cache_hits: usize,
}

/// Append-only, checksummed JSONL run journal.
#[derive(Debug)]
pub struct Journal {
    path: PathBuf,
    run_id: String,
    file: File,
    next_seq: u64,
    records: Vec<JournalRecord>,
    recovered_torn_bytes: u64,
}

impl Journal {
    /// Create a journal in `run_dir` for `run_id`.
    ///
    /// Fails if a non-empty journal already exists there. An empty file or a
    /// directory without a journal is accepted.
    pub fn create(run_dir: &Path, run_id: &str) -> Result<Self, JournalError> {
        validate_run_id(run_id)?;
        let path = journal_path(run_dir);
        if let Ok(metadata) = std::fs::metadata(&path)
            && metadata.len() > 0
        {
            return Err(JournalError::AlreadyExists(path));
        }
        Self::open_internal(run_dir, Some(run_id), true, true)
    }

    /// Open an existing journal and recover any torn final line.
    ///
    /// The run id is read from the first committed line. Missing files are
    /// reported as [`JournalError::NotFound`].
    pub fn open(run_dir: &Path) -> Result<Self, JournalError> {
        let path = journal_path(run_dir);
        if !path.exists() {
            return Err(JournalError::NotFound(path));
        }
        Self::open_internal(run_dir, None, false, false)
    }

    /// Open an existing journal for a known run id, creating it if missing.
    ///
    /// A crashed process can call this with its run id and continue appending
    /// after any torn final line has been truncated. A mismatched run id is an
    /// error.
    pub fn open_for_run(run_dir: &Path, run_id: &str) -> Result<Self, JournalError> {
        validate_run_id(run_id)?;
        Self::open_internal(run_dir, Some(run_id), true, true)
    }

    fn open_internal(
        run_dir: &Path,
        expected_run_id: Option<&str>,
        create: bool,
        create_dir: bool,
    ) -> Result<Self, JournalError> {
        let path = journal_path(run_dir);
        if create_dir {
            std::fs::create_dir_all(run_dir).map_err(|source| JournalError::Io {
                path: run_dir.to_path_buf(),
                source,
            })?;
        }
        if !create && !path.exists() {
            return Err(JournalError::NotFound(path));
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(create);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path).map_err(|source| JournalError::Io {
            path: path.clone(),
            source,
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|source| JournalError::Io {
                    path: path.clone(),
                    source,
                })?;
        }

        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|source| JournalError::Io {
                path: path.clone(),
                source,
            })?;

        let mut records = Vec::new();
        let mut offset = 0usize;
        let mut expected_seq = 0u64;
        let mut run_id = expected_run_id.map(str::to_owned);

        while let Some(relative_end) = bytes[offset..].iter().position(|byte| *byte == b'\n') {
            let end = offset + relative_end;
            let line_number = records.len() + 1;
            let line = parse_line(
                &bytes[offset..end],
                expected_seq,
                run_id.as_deref(),
                line_number,
                &path,
            )?;
            if run_id.is_none() {
                run_id = Some(line.run_id.clone());
            }
            records.push(line.payload);
            expected_seq += 1;
            offset = end + 1;
        }

        let torn_bytes = (bytes.len() - offset) as u64;
        if torn_bytes > 0 {
            file.set_len(offset as u64)
                .map_err(|source| JournalError::Io {
                    path: path.clone(),
                    source,
                })?;
        }
        file.seek(SeekFrom::Start(offset as u64))
            .map_err(|source| JournalError::Io {
                path: path.clone(),
                source,
            })?;

        let run_id = match run_id {
            Some(run_id) => run_id,
            None => return Err(JournalError::EmptyJournal(path)),
        };

        Ok(Self {
            path,
            run_id,
            file,
            next_seq: expected_seq,
            records,
            recovered_torn_bytes: torn_bytes,
        })
    }

    /// Append one record durably and return its sequence number.
    ///
    /// The line is written in one buffer, flushed and synced before the in-memory
    /// journal is updated. A crash mid-write leaves a torn final line that the
    /// next open discards.
    pub fn append(&mut self, record: JournalRecord) -> Result<u64, JournalError> {
        let seq = self.next_seq;
        let checksum = line_checksum(&self.run_id, seq, &record)?;
        let line = JournalLine {
            version: JOURNAL_VERSION,
            run_id: self.run_id.clone(),
            seq,
            payload: record.clone(),
            checksum,
        };
        let mut bytes = serde_json::to_vec(&line)?;
        bytes.push(b'\n');
        self.file
            .write_all(&bytes)
            .map_err(|source| JournalError::Io {
                path: self.path.clone(),
                source,
            })?;
        self.file.flush().map_err(|source| JournalError::Io {
            path: self.path.clone(),
            source,
        })?;
        self.file.sync_data().map_err(|source| JournalError::Io {
            path: self.path.clone(),
            source,
        })?;
        self.records.push(record);
        self.next_seq += 1;
        Ok(seq)
    }

    /// Committed records in order.
    pub fn records(&self) -> &[JournalRecord] {
        &self.records
    }

    /// Run identifier stored in every line.
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// Path of the underlying JSONL file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Number of committed records.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// True when no records have been appended.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Next sequence number that will be assigned.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Bytes discarded from a torn final line during the most recent open.
    pub fn recovered_torn_bytes(&self) -> u64 {
        self.recovered_torn_bytes
    }
}

/// Build the canonical `RunStarted` record with content digests.
pub fn run_started_record(
    workflow: &Workflow,
    tasks: &BTreeMap<String, Task>,
    inputs: &Value,
    base_commit: &str,
) -> Result<JournalRecord, JournalError> {
    let workflow_value = serde_json::to_value(workflow)?;
    let tasks_value = serde_json::to_value(tasks)?;
    Ok(JournalRecord::RunStarted {
        workflow_name: workflow.name.clone(),
        workflow_sha256: digest_json(&workflow_value),
        tasks_sha256: digest_json(&tasks_value),
        inputs_sha256: digest_json(inputs),
        base_commit: base_commit.to_owned(),
        max_run_budget_usd: workflow.limits.max_run_budget_usd,
        max_concurrency: workflow.limits.max_concurrency,
    })
}

/// Replay a journal through a fresh pure engine and verify every decision.
///
/// The journal must begin with `RunStarted` matching the supplied workflow,
/// task catalog and inputs. Every `Decision` must equal the commands computed
/// by the fresh engine, and a `RunFinished` record must equal the engine's
/// terminal snapshot. A crash-prefix journal without `RunFinished` is allowed
/// and returns the reconstructed engine plus any uncommitted next commands.
pub fn replay_engine(
    journal: &Journal,
    workflow: Workflow,
    tasks: BTreeMap<String, Task>,
    inputs: Value,
    base_commit: &str,
) -> Result<ReplayOutcome, JournalError> {
    let expected_start = run_started_record(&workflow, &tasks, &inputs, base_commit)?;
    let mut engine = RunEngine::new(workflow, tasks, inputs)?;
    let mut expected_commands = Some(engine.start()?);
    let mut decisions_checked = 0usize;
    let mut events_applied = 0usize;
    let mut raw_events = 0usize;
    let mut cache_hits = 0usize;
    let mut finished = false;
    let mut saw_start = false;

    for (index, record) in journal.records().iter().enumerate() {
        let record_number = index + 1;
        if finished {
            return Err(JournalError::Replay(format!(
                "record {record_number} appears after RunFinished"
            )));
        }
        match record {
            JournalRecord::RunStarted {
                workflow_name,
                workflow_sha256,
                tasks_sha256,
                inputs_sha256,
                base_commit,
                max_run_budget_usd,
                max_concurrency,
            } => {
                if saw_start {
                    return Err(JournalError::Replay(format!(
                        "duplicate RunStarted record at record {record_number}"
                    )));
                }
                saw_start = true;
                let JournalRecord::RunStarted {
                    workflow_name: expected_name,
                    workflow_sha256: expected_workflow,
                    tasks_sha256: expected_tasks,
                    inputs_sha256: expected_inputs,
                    base_commit: expected_commit,
                    max_run_budget_usd: expected_budget,
                    max_concurrency: expected_concurrency,
                } = &expected_start
                else {
                    unreachable!("run_started_record returns RunStarted")
                };
                if workflow_name != expected_name
                    || workflow_sha256 != expected_workflow
                    || tasks_sha256 != expected_tasks
                    || inputs_sha256 != expected_inputs
                    || base_commit != expected_commit
                    || max_run_budget_usd != expected_budget
                    || max_concurrency != expected_concurrency
                {
                    return Err(JournalError::Replay(format!(
                        "RunStarted record {record_number} does not match the supplied workflow, tasks, inputs or base commit"
                    )));
                }
            }
            JournalRecord::Decision { commands } => {
                if !saw_start {
                    return Err(JournalError::Replay(format!(
                        "record {record_number}: Decision before RunStarted"
                    )));
                }
                let Some(expected) = expected_commands.take() else {
                    return Err(JournalError::Replay(format!(
                        "record {record_number}: Decision without a preceding engine event or cancel request"
                    )));
                };
                if commands != &expected {
                    return Err(JournalError::Replay(format!(
                        "record {record_number}: recorded decision differs from deterministic engine output"
                    )));
                }
                decisions_checked += 1;
            }
            JournalRecord::EngineEvent { event } => {
                if !saw_start {
                    return Err(JournalError::Replay(format!(
                        "record {record_number}: EngineEvent before RunStarted"
                    )));
                }
                if expected_commands.is_some() {
                    return Err(JournalError::Replay(format!(
                        "record {record_number}: EngineEvent before the preceding Decision was recorded"
                    )));
                }
                let commands = engine.handle(event.clone())?;
                expected_commands = Some(commands);
                events_applied += 1;
            }
            JournalRecord::CancelRequested => {
                if !saw_start {
                    return Err(JournalError::Replay(format!(
                        "record {record_number}: CancelRequested before RunStarted"
                    )));
                }
                if expected_commands.is_some() {
                    return Err(JournalError::Replay(format!(
                        "record {record_number}: CancelRequested before the preceding Decision was recorded"
                    )));
                }
                let commands = engine.cancel()?;
                expected_commands = Some(commands);
            }
            JournalRecord::RawBackendEvent { .. } => {
                if !saw_start {
                    return Err(JournalError::Replay(format!(
                        "record {record_number}: RawBackendEvent before RunStarted"
                    )));
                }
                raw_events += 1;
            }
            JournalRecord::CacheHit { .. } => {
                if !saw_start {
                    return Err(JournalError::Replay(format!(
                        "record {record_number}: CacheHit before RunStarted"
                    )));
                }
                cache_hits += 1;
            }
            JournalRecord::RunFinished { snapshot } => {
                if !saw_start {
                    return Err(JournalError::Replay(format!(
                        "record {record_number}: RunFinished before RunStarted"
                    )));
                }
                if expected_commands.is_some() {
                    return Err(JournalError::Replay(format!(
                        "record {record_number}: RunFinished before the preceding Decision was recorded"
                    )));
                }
                let actual = engine.snapshot();
                if !actual.state.is_terminal() {
                    return Err(JournalError::Replay(format!(
                        "record {record_number}: RunFinished recorded before the engine reached a terminal state"
                    )));
                }
                if &actual != snapshot {
                    return Err(JournalError::Replay(format!(
                        "record {record_number}: RunFinished snapshot differs from replayed state"
                    )));
                }
                finished = true;
            }
        }
    }

    if !saw_start {
        return Err(JournalError::Replay(
            "journal has no RunStarted record".to_owned(),
        ));
    }

    let pending_decision = !finished && expected_commands.is_some();
    let pending_commands = if finished {
        Vec::new()
    } else {
        expected_commands.unwrap_or_default()
    };

    Ok(ReplayOutcome {
        engine,
        pending_commands,
        pending_decision,
        finished,
        decisions_checked,
        events_applied,
        raw_events,
        cache_hits,
    })
}

fn parse_line(
    bytes: &[u8],
    expected_seq: u64,
    expected_run_id: Option<&str>,
    line_number: usize,
    path: &Path,
) -> Result<JournalLine, JournalError> {
    let line: JournalLine =
        serde_json::from_slice(bytes).map_err(|error| JournalError::CorruptLine {
            path: path.to_path_buf(),
            line: line_number,
            message: error.to_string(),
        })?;
    if line.version != JOURNAL_VERSION {
        return Err(JournalError::UnsupportedVersion {
            line: line_number,
            found: line.version,
        });
    }
    validate_run_id(&line.run_id).map_err(|_| JournalError::CorruptLine {
        path: path.to_path_buf(),
        line: line_number,
        message: "invalid run id".to_owned(),
    })?;
    if let Some(expected) = expected_run_id
        && line.run_id != expected
    {
        return Err(JournalError::RunIdMismatch {
            line: line_number,
            expected: expected.to_owned(),
            found: line.run_id,
        });
    }
    if line.seq != expected_seq {
        return Err(JournalError::SequenceMismatch {
            line: line_number,
            expected: expected_seq,
            found: line.seq,
        });
    }
    let expected_checksum =
        line_checksum(&line.run_id, line.seq, &line.payload).map_err(|error| {
            JournalError::CorruptLine {
                path: path.to_path_buf(),
                line: line_number,
                message: error.to_string(),
            }
        })?;
    if line.checksum != expected_checksum {
        return Err(JournalError::ChecksumMismatch { line: line_number });
    }
    Ok(line)
}

fn line_checksum(run_id: &str, seq: u64, payload: &JournalRecord) -> Result<String, JournalError> {
    let payload_value = serde_json::to_value(payload)?;
    let material = format!(
        "gru-journal/v{JOURNAL_VERSION}\0{run_id}\0{seq}\0{}",
        canonical_json(&payload_value)
    );
    Ok(sha256_hex(material.as_bytes()))
}

/// Validate a run identifier used as a directory name and in journal lines.
///
/// Valid identifiers are 1-128 ASCII letters, digits, `-`, `_` or `.`, do
/// not start with `.` and never contain `..` (so they are safe as path
/// components and git branch segments).
pub fn validate_run_id(run_id: &str) -> Result<(), JournalError> {
    let valid = !run_id.is_empty()
        && run_id.len() <= 128
        && !run_id.starts_with('.')
        && !run_id.contains("..")
        && run_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if valid {
        Ok(())
    } else {
        Err(JournalError::InvalidRunId(run_id.to_owned()))
    }
}
