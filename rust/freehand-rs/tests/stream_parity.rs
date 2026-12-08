//! The stream reader is checked against FreeHand's own `Chat.read_stream`: the same fixture
//! bytes go through the Python original (tests/python_read_stream.py) and through the Rust port,
//! and the assembled response plus the listener events must be identical. No model is called.

use std::io::Cursor;
use std::path::PathBuf;
use std::process::Command;

use freehand_rs::stream::{Event, iter_sse, read_chat_stream};
use serde_json::Value;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Read one fixture with both implementations and return `(rust, python)` as JSON values.
fn both(name: &str) -> (Value, Value) {
    let path = fixture(name);
    let bytes = std::fs::read(&path).expect("fixture readable");
    let mut events = Vec::new();
    let rust = match read_chat_stream(Cursor::new(bytes), |event| events.push(event)) {
        Ok(outcome) => serde_json::json!({
            "result": {
                "output": Value::Object(outcome.message),
                "usage": Value::Object(outcome.usage),
                "model": outcome.model,
                "status": outcome.status,
                "refusal": outcome.refusal,
                "incomplete_details": outcome.incomplete_details,
            },
            "events": python_event_names(&events),
        }),
        Err(err) => {
            let class = if err.is::<freehand_rs::stream::StreamFailure>() {
                "StreamFailure"
            } else if err.is::<freehand_rs::stream::StreamInterrupted>() {
                "StreamInterrupted"
            } else {
                "unknown"
            };
            serde_json::json!({"error": {"class": class, "message": err.to_string()}})
        }
    };

    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/python_read_stream.py");
    let output = Command::new("python3")
        .arg(&script)
        .arg(&path)
        .output()
        .expect("python3 runs the original reader");
    assert!(
        output.status.success(),
        "python3 failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let python: Value = serde_json::from_slice(&output.stdout).expect("the script printed JSON");
    (rust, python)
}

/// The listener events the original reports, in its own names, skipping the per-chunk callbacks
/// (those carry the raw chunk and would only compare the fixture to itself).
fn python_event_names(events: &[Event]) -> Vec<Value> {
    let mut out = Vec::new();
    let mut reasoning_open = false;
    for event in events {
        let (kind, delta) = match event {
            Event::ReasoningStarted => {
                reasoning_open = true;
                ("response.reasoning_summary_part.added", None)
            }
            Event::ReasoningDelta(piece) => {
                ("response.reasoning_summary_text.delta", Some(piece.clone()))
            }
            Event::TextDelta(piece) => ("response.output_text.delta", Some(piece.clone())),
            // The original reports no listener event per tool-call fragment.
            Event::ToolCallDelta { .. } => continue,
            Event::Done => {
                if reasoning_open {
                    out.push(serde_json::json!({
                        "kind": "response.reasoning_summary_part.done", "delta": Value::Null
                    }));
                }
                out.push(
                    serde_json::json!({"kind": "response.output_item.done", "delta": Value::Null}),
                );
                out.push(serde_json::json!({"kind": "response.completed", "delta": Value::Null}));
                continue;
            }
        };
        out.push(serde_json::json!({
            "kind": kind,
            "delta": delta.map(Value::String).unwrap_or(Value::Null),
        }));
    }
    out
}

#[test]
fn streamed_tool_call_turn_matches_the_original() {
    let (rust, python) = both("chat_stream.sse");
    assert_eq!(rust, python, "\nrust:   {rust:#}\npython: {python:#}");
}

#[test]
fn streamed_text_turn_matches_the_original() {
    let (rust, python) = both("chat_text.sse");
    assert_eq!(rust, python, "\nrust:   {rust:#}\npython: {python:#}");
}

#[test]
fn an_error_chunk_matches_the_original() {
    let (rust, python) = both("chat_error.sse");
    assert_eq!(rust, python, "\nrust:   {rust:#}\npython: {python:#}");
}

#[test]
fn a_stream_cut_short_matches_the_original() {
    let (rust, python) = both("chat_short.sse");
    assert_eq!(rust, python, "\nrust:   {rust:#}\npython: {python:#}");
}

/// The fragments of one tool call arrive as separate chunks and must assemble in order.
#[test]
fn tool_call_arguments_assemble_across_chunks() {
    let bytes = std::fs::read(fixture("chat_stream.sse")).expect("fixture readable");
    let mut arguments = String::new();
    let mut name = String::new();
    let mut id = None;
    let outcome = read_chat_stream(Cursor::new(bytes), |event| {
        if let Event::ToolCallDelta {
            id: chunk_id,
            name: chunk_name,
            arguments: piece,
            ..
        } = event
        {
            if let Some(value) = chunk_id {
                id = Some(value);
            }
            name += chunk_name.as_deref().unwrap_or("");
            arguments += piece.as_deref().unwrap_or("");
        }
    })
    .expect("the fixture is a complete stream");

    assert_eq!(id.as_deref(), Some("call_7"));
    assert_eq!(name, "bash");
    assert_eq!(arguments, r#"{"command": "ls -la"}"#);
    // The assembled call is valid JSON with the vendor field kept.
    let call = &outcome.message["tool_calls"][0];
    let parsed: Value = serde_json::from_str(call["function"]["arguments"].as_str().unwrap())
        .expect("the arguments are one JSON object");
    assert_eq!(parsed["command"], "ls -la");
    assert_eq!(
        call["extra_content"]["google"]["thought_signature"],
        "sig=="
    );
    assert_eq!(outcome.status, "completed");
}

/// `iter_sse` framing: comments, a named event, multi-line data, CRLF, and a trailing block
/// that never gets its blank line.
#[test]
fn sse_framing_matches_the_original_rules() {
    let wire = ": comment\r\n\
                event: message\r\n\
                data: first\r\n\
                data: second\r\n\
                \r\n\
                data: no-newline-at-eof";
    let frames: Vec<(Option<String>, String)> = iter_sse(Cursor::new(wire)).collect();
    assert_eq!(
        frames,
        vec![
            (Some("message".to_string()), "first\nsecond".to_string()),
            (None, "no-newline-at-eof".to_string()),
        ]
    );
}
