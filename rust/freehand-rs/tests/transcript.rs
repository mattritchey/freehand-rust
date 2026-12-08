//! The transcript converters the runtime shares with the rust-anything port: the expectations
//! below were taken from the Python original (`src/freehand/runtime/providers.py`) run over the
//! same inputs, and the port itself is gated against 464 recorded Python cases.

use freehand_rs::transcript::{
    chat_to_responses, claude_name, convert, deployment, image_mime, responses_to_chat,
    takes_system, to_anthropic,
};
use serde_json::{Value, json};

/// A transcript in chat form: a prompt, a call to `bash`, its output, and the answer.
fn chat_transcript() -> Value {
    json!([
        {"role": "user", "content": "list it"},
        {"role": "assistant", "content": "", "tool_calls": [
            {"id": "call_0", "type": "function",
             "function": {"name": "bash", "arguments": "{\"command\": \"ls\"}"}}]},
        {"role": "tool", "tool_call_id": "call_0", "content": "file.txt"},
        {"role": "assistant", "content": "done"},
    ])
}

#[test]
fn chat_round_trips_through_the_responses_format() {
    let chat = chat_transcript();
    let responses =
        Value::Array(chat_to_responses(chat.clone()).expect("chat converts to responses"));
    assert_eq!(
        responses,
        json!([
            {"type": "message", "role": "user",
             "content": [{"type": "input_text", "text": "list it"}]},
            {"type": "function_call", "call_id": "call_0", "name": "bash",
             "arguments": "{\"command\": \"ls\"}"},
            {"type": "function_call_output", "call_id": "call_0", "output": "file.txt"},
            {"type": "message", "role": "assistant",
             "content": [{"type": "output_text", "text": "done"}]},
        ])
    );
    let back = responses_to_chat(responses).expect("responses convert back to chat");
    assert_eq!(Value::Array(back), chat, "the round trip loses nothing");
}

#[test]
fn a_tool_call_becomes_a_tool_use_and_its_result_a_tool_result() {
    let responses = Value::Array(chat_to_responses(chat_transcript()).expect("converted"));
    let anthropic = to_anthropic(responses).expect("converted");
    assert_eq!(
        Value::Array(anthropic),
        json!([
            {"role": "user", "content": [{"type": "text", "text": "list it"}]},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "call_0", "name": "bash", "input": {"command": "ls"}}]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "call_0", "content": "file.txt"}]},
            {"role": "assistant", "content": [{"type": "text", "text": "done"}]},
        ])
    );
}

#[test]
fn convert_routes_between_the_three_wire_formats() {
    let chat = chat_transcript();
    let anthropic = convert(chat.clone(), "openai-chat".into(), "anthropic".into())
        .expect("conversion succeeds")
        .expect("a known source format converts");
    assert_eq!(anthropic[1]["content"][0]["type"], "tool_use");

    // Same source and destination: the transcript comes back untouched.
    let same = convert(chat.clone(), "openai-chat".into(), "openai-chat".into())
        .expect("conversion succeeds")
        .expect("a known source format converts");
    assert_eq!(same, chat);

    // An unknown source format is refused rather than guessed at: `None`, as the original does.
    assert_eq!(
        convert(chat, "carrier-pigeon".into(), "anthropic".into()).expect("no failure"),
        None
    );
}

#[test]
fn gateway_names_are_split_and_deployments_are_qualified() {
    assert_eq!(
        claude_name(json!("my-gateway-claude-opus-5-5")).unwrap(),
        "claude-opus-5-5"
    );
    assert_eq!(claude_name(json!("gpt-4o")).unwrap(), "gpt-4o");
    assert_eq!(
        deployment(json!("gw-gpt-6-astra"), json!({"gw-": "team-a"})).unwrap(),
        "gw/gpt-6-astra@team-a"
    );
    assert_eq!(deployment(json!("gpt-4o"), json!({})).unwrap(), "gpt-4o");
    assert!(takes_system("claude-opus-5-5".into()).unwrap());
    assert!(!takes_system("gpt-4o".into()).unwrap());
}

#[test]
fn image_mime_sniffs_the_supported_formats() {
    assert_eq!(
        image_mime(b"\x89PNG\r\n\x1a\nrest".to_vec()).unwrap(),
        "image/png"
    );
    assert_eq!(image_mime(b"GIF89a...".to_vec()).unwrap(), "image/gif");
    assert_eq!(image_mime(b"<html>error page".to_vec()).unwrap(), "");
}
