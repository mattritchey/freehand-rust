//! The harness's one tool, `bash`, and how a call runs: a child process with a model-set
//! timeout, its output returned to the model.

use std::collections::VecDeque;
use std::io::{BufReader, Read};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Retained-output budget in chars, mirroring Python's `tool_output_max_chars`
/// (runtime/agent.py:212): a tool result longer than this reaches the model as
/// head + truncation marker + tail, never as an unbounded string.
pub const OUTPUT_MAX_CHARS: usize = 40_000;
const OUTPUT_HALF: usize = OUTPUT_MAX_CHARS / 2;
/// After the command's status is known, buffered lines get this long to land
/// before we stop listening — a grandchild holding the pipes must not block
/// the return (Python reads a file back and never waits on pipes at all).
const DRAIN_GRACE: Duration = Duration::from_millis(500);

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

/// Bounded retention for one command's output: the first OUTPUT_HALF chars and a rolling
/// window of the last OUTPUT_HALF, with the dropped middle counted. Memory stays near
/// OUTPUT_MAX_CHARS no matter what the command prints (`yes` included).
#[derive(Debug, Clone, PartialEq)]
pub struct OutputCap {
    head: String,
    head_chars: usize,
    tail: VecDeque<String>,
    tail_chars: usize,
    dropped: usize,
}

impl OutputCap {
    pub fn new() -> OutputCap {
        OutputCap { head: String::new(), head_chars: 0, tail: VecDeque::new(), tail_chars: 0, dropped: 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.head_chars == 0 && self.tail_chars == 0
    }

    pub fn push(&mut self, text: &str) {
        let mut rest = text;
        if self.head_chars < OUTPUT_HALF {
            let room = OUTPUT_HALF - self.head_chars;
            let count = rest.chars().count();
            if count <= room {
                self.head.push_str(rest);
                self.head_chars += count;
                return;
            }
            let at = rest.char_indices().nth(room).map(|(i, _)| i).unwrap_or(rest.len());
            self.head.push_str(&rest[..at]);
            self.head_chars += room;
            rest = &rest[at..];
        }
        let mut count = rest.chars().count();
        if count > OUTPUT_HALF {
            // One giant line: keep only its last OUTPUT_HALF chars in the tail window.
            let skip = count - OUTPUT_HALF;
            let at = rest.char_indices().nth(skip).map(|(i, _)| i).unwrap_or(rest.len());
            self.dropped += skip;
            count = OUTPUT_HALF;
            // SAFETY of slicing: `at` is a char boundary by construction.
            let kept = rest[at..].to_string();
            self.tail.push_back(kept);
        } else {
            self.tail.push_back(rest.to_string());
        }
        self.tail_chars += count;
        while self.tail_chars > OUTPUT_HALF {
            match self.tail.pop_front() {
                Some(front) => {
                    let n = front.chars().count();
                    self.tail_chars -= n;
                    self.dropped += n;
                }
                None => break,
            }
        }
    }

    /// Wrap text that is already capped upstream (run_bash's finished output): it is
    /// retained verbatim — re-capping would miscount its marker as dropped text.
    pub fn from_capped(text: String) -> OutputCap {
        let chars = text.chars().count();
        OutputCap { head: text, head_chars: chars, tail: VecDeque::new(), tail_chars: 0, dropped: 0 }
    }

    /// The retained text as it should be shown/read: head, then the counted-truncation
    /// marker if anything was dropped, then the tail — Python's truncate_middle shape,
    /// minus its file path (the Rust port keeps no output file).
    pub fn render(&self) -> String {
        let mut out = self.head.clone();
        if self.dropped > 0 {
            out.push_str(&format!("\n…[{} chars truncated]…\n", self.dropped));
        }
        for chunk in &self.tail {
            out.push_str(chunk);
        }
        out
    }

    pub fn finish(self) -> String {
        self.render()
    }
}

impl Default for OutputCap {
    fn default() -> OutputCap {
        OutputCap::new()
    }
}

/// Accumulate one forwarded line and (while the budget lasts) show it. The screen cap
/// matters during the run, not just at the end: `ToolFinished` replaces the block, but a
/// `yes` would grow it without bound until then. A piece larger than the remaining budget
/// is sliced at a char boundary so forwarded text never exceeds OUTPUT_MAX_CHARS in total.
fn record(text: &str, cap: &mut OutputCap, forwarded: &mut usize, on_output: &mut impl FnMut(&str)) {
    cap.push(text);
    if *forwarded < OUTPUT_MAX_CHARS {
        let room = OUTPUT_MAX_CHARS - *forwarded;
        if text.chars().count() <= room {
            on_output(text);
        } else {
            let at = text.char_indices().nth(room).map(|(i, _)| i).unwrap_or(text.len());
            on_output(&text[..at]);
        }
    }
    *forwarded += text.chars().count();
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
    let mut cmd = Command::new("bash");
    // Own process group (pgid == child pid) so a timeout can kill the whole tree, the way
    // Python's start_new_session + os.killpg does (agent.py:1519,1533). A direct-child kill
    // leaves grandchildren (`sleep 300 & wait`) alive holding the pipes.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = match cmd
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
    // cannot deadlock the wait, and the screen sees output while the command still runs.
    // Reads are chunked (never read_until): one newline-less giant line must not grow the
    // pending buffer without bound before anything reaches OutputCap. Complete lines are
    // emitted whole; a >64 KiB newline-less run is flushed as one piece (lossy UTF-8 only
    // if a multi-byte char straddles that flush — printable, and bounded).
    fn pump<R: Read + Send + 'static>(pipe: R, tx: std::sync::mpsc::Sender<String>) {
        const FLUSH_AT: usize = 65_536;
        let mut reader = BufReader::new(pipe);
        let mut pending: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => pending.extend_from_slice(&chunk[..n]),
            }
            while let Some(at) = pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = pending.drain(..=at).collect();
                if tx.send(String::from_utf8_lossy(&line).into_owned()).is_err() {
                    return;
                }
            }
            if pending.len() > FLUSH_AT {
                let piece = std::mem::take(&mut pending);
                if tx.send(String::from_utf8_lossy(&piece).into_owned()).is_err() {
                    return;
                }
            }
        }
        if !pending.is_empty() {
            let _ = tx.send(String::from_utf8_lossy(&pending).into_owned());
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
    let mut cap = OutputCap::new();
    let mut forwarded = 0usize;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    timed_out = true;
                    kill_group(&mut child);
                    let _ = child.wait();
                    break None;
                }
                match rx.recv_timeout(Duration::from_millis(30)) {
                    Ok(text) => record(&text, &mut cap, &mut forwarded, &mut on_output),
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

    // Bounded drain: lines already buffered in the pipes land within the grace window;
    // past it we return anyway. The deadline is checked on EVERY iteration — a
    // grandchild printing continuously (each recv returning Ok inside 10ms) must not
    // extend the drain past it, which is exactly how the unbounded drain hung before.
    // Dropping the receiver ends pumps on their next send; a pump blocked reading a
    // grandchild-held pipe stays blocked until data/EOF (bounded by the grandchild's
    // lifetime, and only on the successful-exit path where detached jobs are by design).
    let deadline = Instant::now() + DRAIN_GRACE;
    loop {
        if Instant::now() >= deadline {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(text) => record(&text, &mut cap, &mut forwarded, &mut on_output),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    drop(rx);
    drop(pumps); // detach, never join past a grandchild-held pipe
    let nothing_printed = cap.is_empty();
    let mut output = cap.finish();
    if timed_out {
        // The note lands on its own line, the way the model reads it.
        let mut note = format!("[harness] killed after {}s", timeout.as_secs());
        if !output.is_empty() && !output.ends_with('\n') {
            note.insert(0, '\n');
        }
        on_output(&note);
        output.push_str(&note);
    }
    if nothing_printed && !timed_out {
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

/// Kill the command's whole process group on timeout (pgid == child pid, set at spawn).
/// Direct-child kill is not enough: `sleep & wait` would leave the sleep alive holding
/// the pipes. ESRCH (group already gone) is expected noise. Non-Unix keeps the old
/// direct-child kill — no process-group primitive in std there.
fn kill_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        // SAFETY: kill() with a negative pid signals the group; the pid is our own
        // just-spawned child, unreaped, so the group id cannot have been recycled yet.
        unsafe {
            libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
        }
        // Fallback: if the group signal missed (ESRCH — e.g. the child had not run
        // setpgid yet), still kill the direct child so the caller's wait cannot hang.
        // The pid is unreaped here, so this cannot hit a recycled process.
        let _ = child.kill();
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
    }
}
