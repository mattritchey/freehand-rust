//! The built-in provider behind `--mock`: a scripted stream that shows thinking, a tool call
//! and a streamed answer without a network or an API key.

use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use crate::client::ChatClient;

/// Replays a fixed conversation: one turn that thinks and calls `bash`, one that thinks and
/// answers. Every chunk goes through the same SSE reader as a real endpoint.
pub struct MockClient {
    calls: AtomicUsize,
}

impl MockClient {
    pub fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }
}

impl Default for MockClient {
    fn default() -> Self {
        Self::new()
    }
}

fn chunk(delta: Value, finish: Value) -> String {
    let body = json!({
        "id": "mock-chunk",
        "object": "chat.completion.chunk",
        "model": "mock-astra",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    });
    format!("data: {body}\n\n")
}

fn usage() -> String {
    let body = json!({
        "id": "mock-chunk",
        "object": "chat.completion.chunk",
        "model": "mock-astra",
        "choices": [],
        "usage": {
            "prompt_tokens": 148,
            "completion_tokens": 63,
            "prompt_tokens_details": {"cached_tokens": 96},
            "completion_tokens_details": {"reasoning_tokens": 24},
        },
    });
    format!("data: {body}\n\n")
}

fn script(call: usize) -> String {
    let mut out = String::new();
    if call == 0 {
        for piece in [
            "The user wants to see this directory. ",
            "One bash command will do it; I will run `echo` as a stand-in here.",
        ] {
            out.push_str(&chunk(json!({"reasoning_content": piece}), Value::Null));
        }
        out.push_str(&chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_0", "type": "function",
                                   "function": {"name": "bash", "arguments": ""}}]}),
            Value::Null,
        ));
        for piece in [r#"{"command":"#, r#""echo hello from bash""#, r#"}"#] {
            out.push_str(&chunk(
                json!({"tool_calls": [{"index": 0, "function": {"arguments": piece}}]}),
                Value::Null,
            ));
        }
        out.push_str(&chunk(json!({}), json!("tool_calls")));
    } else {
        for piece in [
            "The command ran and printed its greeting. ",
            "Now I can answer in one short paragraph.",
        ] {
            out.push_str(&chunk(json!({"reasoning_content": piece}), Value::Null));
        }
        for piece in [
            "The command ",
            "printed `hello from bash` ",
            "and exited 0. ",
            "Everything in this transcript ",
            "streamed token by token: thinking first, then the tool call, then this answer.",
        ] {
            out.push_str(&chunk(json!({"content": piece}), Value::Null));
        }
        out.push_str(&chunk(json!({}), json!("stop")));
    }
    out.push_str(&usage());
    out.push_str("data: [DONE]\n\n");
    out
}

impl ChatClient for MockClient {
    fn stream(&self, _body: &Value) -> Result<Box<dyn std::io::Read>, String> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Cursor::new(script(call))))
    }

    fn label(&self) -> String {
        "mock-astra (scripted)".into()
    }
}
