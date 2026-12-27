//! Portable child-process execution with line streaming, timeouts and
//! process-tree termination.
//!
//! Commands are always spawned with explicit argv and a cleared environment
//! populated from the isolation allowlist. Output is read incrementally with
//! line and stream caps; wall-clock timeouts and cancellation terminate the
//! entire child process tree (Unix process group on Unix, `taskkill /T /F` on
//! Windows, with a direct kill fallback everywhere).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use crate::events::{MAX_LINE_BYTES, MAX_STREAM_BYTES};
use crate::fake::BackendError;

/// Maximum captured stderr bytes before truncation.
pub const MAX_STDERR_BYTES: usize = 64 * 1024;
/// Marker appended when stderr or diagnostic previews are truncated.
pub const STDERR_TRUNCATION_MARKER: &str = "\n[stderr truncated]";

/// Complete specification for one child process invocation.
#[derive(Debug, Clone)]
pub struct ProcessSpec {
    /// Executable to spawn (no shell interpretation).
    pub program: PathBuf,
    /// Explicit argument vector.
    pub args: Vec<String>,
    /// Working directory for the child.
    pub workdir: PathBuf,
    /// Complete allowlisted environment (the parent environment is cleared).
    pub env: BTreeMap<String, String>,
    /// Optional bytes written to stdin and then closed.
    pub stdin: Option<Vec<u8>>,
    /// Wall-clock timeout in seconds.
    pub timeout_seconds: u64,
    /// Cooperative cancellation flag checked while the child runs.
    pub cancel: Option<Arc<AtomicBool>>,
}

/// Successful process completion details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutput {
    /// Process exit code when the OS reported one.
    pub exit_code: Option<i32>,
    /// True when the process exited with status 0.
    pub success: bool,
    /// Captured stderr, sanitized and truncated to [`MAX_STDERR_BYTES`].
    pub stderr: String,
    /// Number of complete stdout lines observed.
    pub lines: usize,
}

enum StreamEvent {
    Line(Vec<u8>),
    Truncated { line: usize, bytes: usize },
    LineTooLarge { line: usize, bytes: usize },
    StreamTooLarge { bytes: usize },
    ReadError(String),
    Eof,
}

/// Spawn a process, stream complete stdout lines to `on_line`, enforce limits,
/// timeout and cancellation, and terminate the whole process tree on abort.
pub fn run_process(
    spec: &ProcessSpec,
    on_line: &mut dyn FnMut(&[u8]) -> Result<(), BackendError>,
) -> Result<ProcessOutput, BackendError> {
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .current_dir(&spec.workdir)
        .stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear();
    for (key, value) in &spec.env {
        command.env(key, value);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }

    let mut child = command.spawn().map_err(|source| BackendError::Spawn {
        program: spec.program.display().to_string(),
        message: source.to_string(),
    })?;

    let stdin_writer = spec.stdin.clone().map(|input| {
        let stdin = child.stdin.take();
        std::thread::spawn(move || -> Result<(), std::io::Error> {
            let Some(mut stdin) = stdin else {
                return Ok(());
            };
            let result = stdin.write_all(&input).and_then(|()| stdin.flush());
            drop(stdin);
            result
        })
    });
    if spec.stdin.is_none() {
        drop(child.stdin.take());
    }

    let Some(stdout) = child.stdout.take() else {
        terminate_tree(&mut child);
        let _ = child.wait();
        let _ = join_stdin(stdin_writer);
        return Err(BackendError::Spawn {
            program: spec.program.display().to_string(),
            message: "stdout pipe was not captured".to_owned(),
        });
    };
    let Some(stderr) = child.stderr.take() else {
        terminate_tree(&mut child);
        let _ = child.wait();
        let _ = join_stdin(stdin_writer);
        return Err(BackendError::Spawn {
            program: spec.program.display().to_string(),
            message: "stderr pipe was not captured".to_owned(),
        });
    };

    let (line_sender, line_receiver) = channel();
    let stdout_thread = std::thread::spawn(move || read_stdout(stdout, &line_sender));
    let stderr_thread = std::thread::spawn(move || read_stderr_capped(stderr));

    let deadline = Instant::now() + Duration::from_secs(spec.timeout_seconds);
    let mut stream_error: Option<BackendError> = None;
    let mut callback_error: Option<BackendError> = None;
    let mut lines = 0usize;
    let mut stdout_closed = false;

    'outer: loop {
        if check_abort(spec, &deadline, &mut child)? {
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            let _ = join_stdin(stdin_writer);
            return abort_result(spec, &deadline, &mut child);
        }
        match line_receiver.recv_timeout(Duration::from_millis(25)) {
            Ok(StreamEvent::Line(bytes)) => {
                lines += 1;
                if let Err(error) = on_line(&bytes) {
                    callback_error = Some(error);
                    break 'outer;
                }
            }
            Ok(StreamEvent::Truncated { line, bytes }) => {
                stream_error = Some(BackendError::TruncatedLine { line, bytes });
                break 'outer;
            }
            Ok(StreamEvent::LineTooLarge { line, bytes }) => {
                stream_error = Some(BackendError::LineTooLarge {
                    line,
                    bytes,
                    limit: MAX_LINE_BYTES,
                });
                break 'outer;
            }
            Ok(StreamEvent::StreamTooLarge { bytes }) => {
                stream_error = Some(BackendError::StreamTooLarge {
                    bytes,
                    limit: MAX_STREAM_BYTES,
                });
                break 'outer;
            }
            Ok(StreamEvent::ReadError(message)) => {
                stream_error = Some(BackendError::Protocol { message });
                break 'outer;
            }
            Ok(StreamEvent::Eof) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                stdout_closed = true;
                break 'outer;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
    }

    if callback_error.is_some() || (!stdout_closed && stream_error.is_some()) {
        terminate_tree(&mut child);
    }
    let status_result = wait_child(spec, &deadline, &mut child);
    let (stderr_bytes, stderr_truncated) = stderr_thread.join().unwrap_or_default();
    let _ = stdout_thread.join();
    let stdin_error = join_stdin(stdin_writer);
    let status = status_result?;

    if let Some(error) = callback_error {
        return Err(error);
    }
    if check_cancelled(spec) {
        return Err(BackendError::Cancelled);
    }
    if Instant::now() >= deadline && !status.success() {
        // A process that exited cleanly at the deadline is accepted; one
        // killed by the deadline is reported as a timeout.
        return check_timeout_or_status(spec, &status, &stderr_bytes);
    }
    if let Some(error) = stream_error {
        return Err(error);
    }
    if let Err(error) = stdin_error
        && error.kind() != std::io::ErrorKind::BrokenPipe
    {
        return Err(BackendError::Spawn {
            program: spec.program.display().to_string(),
            message: format!("failed to write stdin: {error}"),
        });
    }
    let mut stderr_text = String::from_utf8_lossy(&stderr_bytes).into_owned();
    if stderr_truncated {
        stderr_text.push_str(STDERR_TRUNCATION_MARKER);
    }
    Ok(ProcessOutput {
        exit_code: status.code(),
        success: status.success(),
        stderr: stderr_text,
        lines,
    })
}

fn check_timeout_or_status(
    spec: &ProcessSpec,
    status: &std::process::ExitStatus,
    _stderr: &[u8],
) -> Result<ProcessOutput, BackendError> {
    // Reaching this branch means the deadline elapsed and the wait loop
    // terminated the process tree, so report a timeout consistently.
    let _ = status;
    Err(BackendError::TimedOut {
        timeout_seconds: spec.timeout_seconds,
    })
}

fn abort_result(
    spec: &ProcessSpec,
    _deadline: &Instant,
    _child: &mut Child,
) -> Result<ProcessOutput, BackendError> {
    if check_cancelled(spec) {
        Err(BackendError::Cancelled)
    } else {
        Err(BackendError::TimedOut {
            timeout_seconds: spec.timeout_seconds,
        })
    }
}

fn check_cancelled(spec: &ProcessSpec) -> bool {
    spec.cancel
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::Relaxed))
}

/// True when the process was killed/aborted due to timeout or cancellation.
fn check_abort(
    spec: &ProcessSpec,
    deadline: &Instant,
    child: &mut Child,
) -> Result<bool, BackendError> {
    if check_cancelled(spec) || Instant::now() >= *deadline {
        terminate_tree(child);
        // Wait briefly so the caller's later join does not leave zombies.
        let grace = Instant::now() + Duration::from_millis(500);
        let mut reaped = false;
        while Instant::now() < grace {
            if let Ok(Some(_)) = child.try_wait() {
                reaped = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if !reaped {
            let _ = child.kill();
            let _ = child.wait();
        }
        return Ok(true);
    }
    Ok(false)
}

fn join_stdin(
    handle: Option<std::thread::JoinHandle<Result<(), std::io::Error>>>,
) -> Result<(), std::io::Error> {
    match handle {
        Some(handle) => match handle.join() {
            Ok(result) => result,
            Err(_) => Err(std::io::Error::other("stdin writer thread panicked")),
        },
        None => Ok(()),
    }
}

fn wait_child(
    spec: &ProcessSpec,
    deadline: &Instant,
    child: &mut Child,
) -> Result<std::process::ExitStatus, BackendError> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(error) => {
                terminate_tree(child);
                return Err(BackendError::Protocol {
                    message: format!("failed to wait for backend process: {error}"),
                });
            }
        }
        if check_cancelled(spec) {
            terminate_tree(child);
            let _ = child.wait();
            return Err(BackendError::Cancelled);
        }
        if Instant::now() >= *deadline {
            terminate_tree(child);
            let _ = child.wait();
            return Err(BackendError::TimedOut {
                timeout_seconds: spec.timeout_seconds,
            });
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn read_stdout(mut stdout: impl Read, sender: &Sender<StreamEvent>) {
    let mut total = 0usize;
    let mut line_number = 0usize;
    let mut pending: Vec<u8> = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        match stdout.read(&mut buffer) {
            Ok(0) => {
                if !pending.is_empty() {
                    line_number += 1;
                    let _ = sender.send(StreamEvent::Truncated {
                        line: line_number,
                        bytes: pending.len(),
                    });
                } else {
                    let _ = sender.send(StreamEvent::Eof);
                }
                return;
            }
            Ok(read) => {
                total += read;
                if total > MAX_STREAM_BYTES {
                    let _ = sender.send(StreamEvent::StreamTooLarge { bytes: total });
                    return;
                }
                let mut chunk = &buffer[..read];
                while let Some(position) = chunk.iter().position(|byte| *byte == b'\n') {
                    pending.extend_from_slice(&chunk[..=position]);
                    line_number += 1;
                    if pending.len() - 1 > MAX_LINE_BYTES {
                        let _ = sender.send(StreamEvent::LineTooLarge {
                            line: line_number,
                            bytes: pending.len() - 1,
                        });
                        return;
                    }
                    let _ = sender.send(StreamEvent::Line(std::mem::take(&mut pending)));
                    chunk = &chunk[position + 1..];
                }
                pending.extend_from_slice(chunk);
                if pending.len() > MAX_LINE_BYTES {
                    let _ = sender.send(StreamEvent::LineTooLarge {
                        line: line_number + 1,
                        bytes: pending.len(),
                    });
                    return;
                }
            }
            Err(error) => {
                let _ = sender.send(StreamEvent::ReadError(format!(
                    "failed to read backend stdout: {error}"
                )));
                return;
            }
        }
    }
}

fn read_stderr_capped(mut stderr: impl Read) -> (Vec<u8>, bool) {
    let mut captured = Vec::new();
    let mut truncated = false;
    let mut buffer = [0u8; 4096];
    loop {
        match stderr.read(&mut buffer) {
            Ok(0) => return (captured, truncated),
            Ok(read) => {
                let remaining = MAX_STDERR_BYTES.saturating_sub(captured.len());
                if read > remaining {
                    truncated = true;
                }
                if remaining > 0 {
                    captured.extend_from_slice(&buffer[..read.min(remaining)]);
                }
                // Continue draining after the cap so the child never blocks
                // on a full pipe while captured memory stays bounded.
            }
            Err(_) => return (captured, truncated),
        }
    }
}

fn terminate_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process_group};
        if let Some(pid) = Pid::from_raw(child.id() as i32) {
            let _ = kill_process_group(pid, Signal::TERM);
            let grace = Instant::now() + Duration::from_millis(150);
            while Instant::now() < grace {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            // Always force-kill the whole group: the direct child may have
            // exited on SIGTERM while a grandchild ignored it.
            let _ = kill_process_group(pid, Signal::KILL);
        }
    }
    #[cfg(windows)]
    {
        let pid = child.id().to_string();
        let _ = Command::new("taskkill")
            .args(["/PID", &pid, "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

/// Terminate a child tree; exposed for tests to exercise platform fallbacks.
pub fn terminate_child_tree(child: &mut Child) {
    terminate_tree(child);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    const HELPER_ARGS: &[&str] = &[
        "--exact",
        "tests::process_helper_entry",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
    ];

    fn helper_command(mode: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(HELPER_ARGS);
        command.env("GRU_HELPER_MODE", mode);
        command
    }

    fn helper_spec(mode: &str, timeout_seconds: u64) -> ProcessSpec {
        let env = BTreeMap::from([("GRU_HELPER_MODE".to_owned(), mode.to_owned())]);
        ProcessSpec {
            program: std::env::current_exe().unwrap(),
            args: HELPER_ARGS.iter().map(|arg| (*arg).to_owned()).collect(),
            workdir: std::env::temp_dir(),
            env,
            stdin: None,
            timeout_seconds,
            cancel: None,
        }
    }

    fn run_helper(spec: &ProcessSpec) -> (Result<ProcessOutput, BackendError>, Vec<Vec<u8>>) {
        let mut lines = Vec::new();
        let result = run_process(spec, &mut |line| {
            lines.push(line.to_vec());
            Ok(())
        });
        (result, lines)
    }

    fn contains_line(lines: &[Vec<u8>], marker: &[u8]) -> bool {
        lines.iter().any(|line| {
            let line = line.strip_suffix(b"\n").unwrap_or(line);
            line.windows(marker.len().max(1))
                .any(|window| window == marker)
                || marker.is_empty()
        })
    }

    /// Extract the payload after `marker` from any streamed line, ignoring
    /// test-harness banner lines that share stdout with the helper.
    fn payload_after<'a>(lines: &'a [Vec<u8>], marker: &str) -> Option<&'a [u8]> {
        lines.iter().find_map(|line| {
            let position = line
                .windows(marker.len())
                .position(|w| w == marker.as_bytes())?;
            Some(&line[position + marker.len()..])
        })
    }

    #[test]
    fn process_streams_lines_and_returns_exit_status() {
        let spec = helper_spec("lines", 10);
        let (result, lines) = run_helper(&spec);
        let output = result.unwrap();
        assert!(output.success);
        assert_eq!(output.exit_code, Some(0));
        assert!(output.lines >= 2);
        assert!(contains_line(&lines, b"first"));
        assert!(contains_line(&lines, b"second"));
    }

    #[test]
    fn process_reports_nonzero_exit_and_partial_and_raw_lines() {
        let (result, lines) = run_helper(&helper_spec("exit7", 10));
        let output = result.unwrap();
        assert!(!output.success);
        assert_eq!(output.exit_code, Some(7));
        assert!(contains_line(&lines, b"before-exit"));

        let err = run_helper(&helper_spec("partial", 10)).0.unwrap_err();
        assert!(matches!(err, BackendError::TruncatedLine { .. }));

        let (result, lines) = run_helper(&helper_spec("raw_bytes", 10));
        let output = result.unwrap();
        assert!(output.success);
        assert!(
            lines
                .iter()
                .any(|line| contains_line(std::slice::from_ref(line), &[0xff, 0xfe]))
        );
    }

    #[test]
    fn process_enforces_line_stream_and_stderr_caps() {
        let err = run_helper(&helper_spec("big_line", 10)).0.unwrap_err();
        assert!(matches!(err, BackendError::LineTooLarge { .. }));

        let err = run_helper(&helper_spec("huge_stream", 10)).0.unwrap_err();
        assert!(matches!(err, BackendError::StreamTooLarge { .. }));

        let (result, lines) = run_helper(&helper_spec("stderr", 10));
        let output = result.unwrap();
        assert!(output.success);
        assert!(output.stderr.ends_with(STDERR_TRUNCATION_MARKER));
        assert!(contains_line(&lines, b"finished"));
    }

    #[test]
    fn process_writes_stdin_without_deadlocking() {
        let mut spec = helper_spec("echo_stdin", 10);
        let payload = vec![b'a'; 256 * 1024];
        spec.stdin = Some(payload.clone());
        let (result, lines) = run_helper(&spec);
        let output = result.unwrap();
        assert!(output.success);
        assert!(contains_line(
            &lines,
            format!("read:{}", payload.len()).as_bytes()
        ));
    }

    #[test]
    fn process_timeout_and_cancel_terminate_the_child() {
        let spec = helper_spec("hang", 1);
        let started = Instant::now();
        let err = run_helper(&spec).0.unwrap_err();
        assert_eq!(err, BackendError::TimedOut { timeout_seconds: 1 });
        assert!(started.elapsed() < Duration::from_secs(5));

        let cancel = Arc::new(AtomicBool::new(false));
        let trigger = Arc::clone(&cancel);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            trigger.store(true, Ordering::SeqCst);
        });
        let mut spec = helper_spec("hang", 30);
        spec.cancel = Some(cancel);
        let err = run_helper(&spec).0.unwrap_err();
        assert_eq!(err, BackendError::Cancelled);
        handle.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn process_timeout_terminates_grandchild_in_same_group() {
        let (result, lines) = run_helper(&helper_spec("spawn_child", 1));
        assert!(matches!(
            result,
            Err(BackendError::TimedOut { timeout_seconds: 1 })
        ));
        let payload = payload_after(&lines, "child:").expect("helper reports grandchild pid");
        let text = String::from_utf8_lossy(payload);
        let pid = text.trim().parse::<u32>().unwrap();
        let mut gone = false;
        for _ in 0..40 {
            let alive = Command::new("kill")
                .arg("-0")
                .arg(pid.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|status| status.success())
                .unwrap_or(false);
            if !alive {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(gone, "grandchild process {pid} survived tree kill");
    }

    #[test]
    fn terminate_child_tree_kills_direct_child() {
        let mut child = helper_command("hang")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        terminate_child_tree(&mut child);
        let status = child.wait().unwrap();
        assert!(!status.success());
    }

    #[test]
    fn process_callback_error_terminates_child_and_returns_observer_error() {
        let mut spec = helper_spec("lines", 10);
        spec.stdin = Some(vec![b'x'; 1024]);
        let err = run_process(&spec, &mut |_| {
            Err(BackendError::Observer {
                message: "stop".to_owned(),
            })
        })
        .unwrap_err();
        assert!(matches!(err, BackendError::Observer { .. }));

        // A process that emits nothing still hits the read-error and
        // wait-error helpers below through direct unit calls.
        struct FailingReader;
        impl Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("read failed"))
            }
        }
        let (sender, receiver) = channel();
        read_stdout(FailingReader, &sender);
        match receiver.recv().unwrap() {
            StreamEvent::ReadError(message) => assert!(message.contains("read failed")),
            _ => panic!("expected read error event"),
        }
        let (captured, truncated) = read_stderr_capped(FailingReader);
        assert!(captured.is_empty());
        assert!(!truncated);

        let panicking = std::thread::spawn(|| -> Result<(), std::io::Error> {
            panic!("stdin writer panic");
        });
        assert!(join_stdin(Some(panicking)).is_err());

        let mut status_command = Command::new(std::env::current_exe().unwrap());
        status_command
            .args(["--version"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let exit = status_command.status().unwrap();
        let spec = helper_spec("lines", 2);
        let err = check_timeout_or_status(&spec, &exit, b"").unwrap_err();
        assert_eq!(err, BackendError::TimedOut { timeout_seconds: 2 });
    }

    #[test]
    fn wait_child_reports_cancellation_and_timeout_directly() {
        let cancel = Arc::new(AtomicBool::new(true));
        let mut spec = helper_spec("hang", 10);
        spec.cancel = Some(Arc::clone(&cancel));
        let mut child = helper_command("hang")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let err = wait_child(&spec, &deadline, &mut child).unwrap_err();
        assert_eq!(err, BackendError::Cancelled);
        let _ = child.wait();

        let mut child = helper_command("hang")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let spec = helper_spec("hang", 1);
        let deadline = Instant::now();
        let err = wait_child(&spec, &deadline, &mut child).unwrap_err();
        assert_eq!(err, BackendError::TimedOut { timeout_seconds: 1 });
        let _ = child.wait();
    }
}
