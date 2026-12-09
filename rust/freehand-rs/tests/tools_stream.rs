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
