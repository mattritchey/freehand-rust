//! `bash` as the screen sees it: every line is forwarded while the command still runs, and the
//! harness's own notes go through the same callback, so the model and the display read one text.

use std::path::Path;
use std::time::{Duration, Instant};

use freehand_rs::tools::run_bash;

fn lines(
    command: &str,
    timeout: u64,
) -> (Vec<(Instant, String)>, freehand_rs::tools::CommandResult) {
    let mut seen = Vec::new();
    let result = run_bash(
        command,
        Duration::from_secs(timeout),
        Path::new(env!("CARGO_MANIFEST_DIR")),
        |text| seen.push((Instant::now(), text.to_string())),
    );
    (seen, result)
}

#[test]
fn output_reaches_the_callback_while_the_command_still_runs() {
    let (seen, result) = lines("printf 'one\\n'; sleep 1; printf 'two\\n'", 30);

    let text: Vec<&str> = seen.iter().map(|(_, line)| line.as_str()).collect();
    assert_eq!(text, ["one\n", "two\n"], "line by line, in order");
    // The first line arrived well before the second: nothing waited for the command to end.
    let gap = seen[1].0.duration_since(seen[0].0);
    assert!(
        gap >= Duration::from_millis(500),
        "streamed, not dumped: {gap:?}"
    );
    assert_eq!(result.output, "one\ntwo\n", "the model sees the same text");
    assert_eq!(result.exit, Some(0));
    assert!(!result.timed_out);
}

#[test]
fn a_command_that_prints_nothing_says_so_in_both_places() {
    let (seen, result) = lines("true", 5);

    assert!(
        result.output.contains("[harness] no output"),
        "{:?}",
        result.output
    );
    let forwarded: Vec<&str> = seen.iter().map(|(_, line)| line.as_str()).collect();
    assert!(
        forwarded.contains(&"[harness] no output"),
        "the screen hears it too: {forwarded:?}"
    );
}

#[test]
fn a_killed_command_forwards_the_harness_note_on_its_own_line() {
    let (seen, result) = lines("printf 'partial'; sleep 30", 1);

    assert!(result.timed_out, "the timeout kills it");
    assert!(result.exit.is_none(), "killed, so no exit code");
    assert!(
        result.output.ends_with("[harness] killed after 1s"),
        "{:?}",
        result.output
    );
    assert!(
        result.output.contains("partial\n[harness]"),
        "the note starts a line: {:?}",
        result.output
    );
    let forwarded: Vec<&str> = seen.iter().map(|(_, line)| line.as_str()).collect();
    let last = seen.last().map(|(_, line)| line.trim_start()).unwrap_or("");
    assert_eq!(
        last, "[harness] killed after 1s",
        "the note is forwarded last: {forwarded:?}"
    );
}

/// A command that exits while a detached grandchild still holds the pipes must not block the
/// caller until the grandchild finishes: bash is done, so the call is done (Python reads a file
/// back and never waits on pipes). Detached jobs surviving a successful command is by design —
/// the tool spec advertises `nohup … &` — so this asserts prompt return, not grandchild death.
#[test]
fn a_backgrounded_grandchild_does_not_block_the_return() {
    let started = Instant::now();
    let (seen, result) = lines("(sleep 30) & echo hi", 60);
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(5),
        "returned promptly after bash exited, took {elapsed:?}"
    );
    assert_eq!(result.exit, Some(0));
    assert!(!result.timed_out);
    assert!(result.output.contains("hi"), "{:?}", result.output);
    let forwarded: String = seen.iter().map(|(_, text)| text.as_str()).collect();
    assert!(forwarded.contains("hi"), "screen saw it too: {forwarded:?}");
}

/// On timeout the whole process group dies, not just the shell: a backgrounded subshell that
/// would touch a marker two seconds later must never get there.
#[test]
fn a_timeout_kills_the_whole_process_group() {
    let dir = std::env::temp_dir().join(format!("freehand-group-kill-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let marker = dir.join("marker");
    let command = format!("(sleep 2; touch {}) & wait", marker.display());

    let started = Instant::now();
    let (_, result) = lines(&command, 1);
    let elapsed = started.elapsed();

    assert!(result.timed_out, "the timeout fires");
    assert!(
        elapsed < Duration::from_secs(5),
        "returned promptly after the kill, took {elapsed:?}"
    );
    std::thread::sleep(Duration::from_secs(3));
    assert!(
        !marker.exists(),
        "grandchild survived the timeout and ran: {}",
        marker.display()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Same shape, loudly: a grandchild that keeps printing after bash exits must not keep
/// the drain alive either — the post-exit deadline applies however much arrives.
/// The flood is sub-10ms-per-line and self-limiting (~6s of $SECONDS), so a broken
/// drain fails this test in bounded time instead of hanging the suite forever.
#[test]
fn a_chatty_grandchild_does_not_extend_the_drain() {
    let command = "(end=$((SECONDS+6)); while [ $SECONDS -lt $end ]; do echo noise; done) & echo hi";
    let started = Instant::now();
    let (_, result) = lines(command, 60);
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(5),
        "returned promptly despite a printing grandchild, took {elapsed:?}"
    );
    assert_eq!(result.exit, Some(0));
    assert!(result.output.contains("hi"), "{:?}", result.output);
}

/// One giant newline-less line is bounded too: the pump must not accumulate it whole,
/// and forwarding must not hand the screen (or the callback) a 300 KB string.
#[test]
fn a_giant_newline_less_line_is_bounded() {
    let (seen, result) = lines("head -c 300000 /dev/zero | tr '\\0' a", 30);

    let chars = result.output.chars().count();
    assert!(chars <= 41_000, "returned output capped, got {chars}");
    assert!(result.output.starts_with('a'), "head kept");
    let forwarded: usize = seen.iter().map(|(_, text)| text.chars().count()).sum();
    assert!(
        forwarded <= 40_000,
        "forwarded stream sliced to budget, got {forwarded}"
    );
}

/// Long output is capped head+tail (Python's truncate_middle): the model — and the forwarded
/// stream — never accumulate an unbounded string.
#[test]
fn long_output_is_capped_head_and_tail() {
    let (seen, result) = lines("seq 1 100000", 30);

    let chars = result.output.chars().count();
    assert!(
        chars <= 41_000,
        "returned output capped near 40_000 chars, got {chars}"
    );
    assert!(
        result.output.contains("chars truncated"),
        "the marker says what happened: {:?}",
        &result.output[..result.output.len().min(200)]
    );
    assert!(result.output.starts_with("1\n2\n"), "head kept");
    assert!(
        result.output.ends_with("100000\n"),
        "tail kept: {:?}",
        &result.output[result.output.len().saturating_sub(60)..]
    );
    let forwarded: usize = seen.iter().map(|(_, text)| text.len()).sum();
    assert!(
        forwarded <= 40_000,
        "forwarded stream sliced to the 40_000-char budget, got {forwarded}"
    );
}
