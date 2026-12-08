//! The harness's one tool, `bash`, and how a call runs: a child process with a model-set
//! timeout, its output returned to the model.

use std::io::Read;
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

/// Run `command` under `bash -c`, collecting stdout and stderr, killed after `timeout` seconds.
pub fn run_bash(command: &str, timeout: Duration, cwd: &std::path::Path) -> CommandResult {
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

    // Read both pipes on their own threads so a chatty command cannot deadlock the wait.
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = stdout.as_mut() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = stderr.as_mut() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let started = Instant::now();
    let mut timed_out = false;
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
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => break None,
        }
    };

    let mut output = String::from_utf8_lossy(&out_thread.join().unwrap_or_default()).into_owned();
    let err_out = String::from_utf8_lossy(&err_thread.join().unwrap_or_default()).into_owned();
    if !err_out.is_empty() {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&err_out);
    }
    if timed_out {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&format!("[harness] killed after {}s", timeout.as_secs()));
    }
    if output.is_empty() {
        output.push_str("[harness] no output");
    }

    CommandResult {
        output,
        exit: status.and_then(|s| s.code()),
        timed_out,
    }
}
