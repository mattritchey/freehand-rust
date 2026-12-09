//! The harness's one tool, `bash`, and how a call runs: a child process with a model-set
//! timeout, its output returned to the model.

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The tool the model is given. Freehand's whole tool suite is this one command.
pub fn tool_spec() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "bash",
            "description": "Run a bash command in the working directory and return its stdout and stderr. \
                           Use it for everything: reading and writing files, running tests, git, package managers. \
                           Long jobs can be detached with nohup ... & or written to a file you read later.",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "The shell command to run."},
                    "timeout_seconds": {"type": "integer",
                                        "description": "Seconds before the command is killed (default 120, max 3600)."}
                },
                "required": ["command"]
            }
        }
    })
}

use serde_json::{Value, json};

/// What one command did: its combined output, its exit code, and whether it was killed.
pub struct CommandResult {
    pub output: String,
    pub exit: Option<i32>,
    pub timed_out: bool,
}

/// Run `command` under `bash -c`, forwarding every line it prints to `on_output` as it arrives,
/// killed after `timeout` seconds. What comes back is everything that was forwarded plus the
/// harness's own notes, so the model and the screen see the same text.
pub fn run_bash(
    command: &str,
    timeout: Duration,
    cwd: &std::path::Path,
    mut on_output: impl FnMut(&str),
) -> CommandResult {
    let mut child = match Command::new("bash")
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            return CommandResult {
                output: format!("[harness] could not start bash: {err}"),
                exit: None,
                timed_out: false,
            };
        }
    };

    // Each pipe is drained on its own thread and forwarded line by line: a chatty command
    // cannot deadlock the wait, and the screen sees output while the command still runs. A line
    // boundary never splits a UTF-8 sequence, so every forwarded piece decodes on its own.
    fn pump<R: Read + Send + 'static>(pipe: R, tx: std::sync::mpsc::Sender<String>) {
        let mut lines = BufReader::new(pipe);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match lines.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    if tx.send(text).is_err() {
                        break;
                    }
                }
            }
        }
    }

    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let mut pumps = Vec::new();
    if let Some(pipe) = child.stdout.take() {
        let tx = tx.clone();
        pumps.push(std::thread::spawn(move || pump(pipe, tx)));
    }
    if let Some(pipe) = child.stderr.take() {
        let tx = tx.clone();
        pumps.push(std::thread::spawn(move || pump(pipe, tx)));
    }
    drop(tx); // the drain below ends once both pumps are done

    let started = Instant::now();
    let mut timed_out = false;
    let mut output = String::new();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                match rx.recv_timeout(Duration::from_millis(30)) {
                    Ok(text) => {
                        output.push_str(&text);
                        on_output(&text);
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    // Both pipes closed while the command still runs: wait without spinning.
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        std::thread::sleep(Duration::from_millis(30));
                    }
                }
            }
            Err(_) => break None,
        }
    };

    // The pipes reach EOF once the child is gone, so everything still buffered lands here.
    for text in rx.iter() {
        output.push_str(&text);
        on_output(&text);
    }
    for reader in pumps {
        let _ = reader.join();
    }
    if timed_out {
        // The note lands on its own line, the way the model reads it.
        let mut note = format!("[harness] killed after {}s", timeout.as_secs());
        if !output.is_empty() && !output.ends_with('\n') {
            note.insert(0, '\n');
        }
        on_output(&note);
        output.push_str(&note);
    }
    if output.is_empty() {
        let note = "[harness] no output";
        on_output(note);
        output.push_str(note);
    }

    CommandResult {
        output,
        exit: status.and_then(|s| s.code()),
        timed_out,
    }
}
