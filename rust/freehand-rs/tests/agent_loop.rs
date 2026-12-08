//! The agent loop over the scripted provider: thinking first, then a tool call, then a streamed
//! answer, with the transcript in the shape the next request needs. No network, no model.

use std::path::PathBuf;

use freehand_rs::agent::{Agent, AgentEvent};
use freehand_rs::mock::MockClient;
use serde_json::Value;

fn agent() -> Agent {
    Agent::new(
        Box::new(MockClient::new()),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        "You are Freehand.".into(),
        None,
    )
}

#[test]
fn a_turn_streams_thinking_a_tool_call_and_an_answer() {
    let mut agent = agent();
    let mut events = Vec::new();
    agent
        .run("list this directory", &mut |event| {
            events.push(event.clone())
        })
        .expect("the scripted provider finishes both turns");

    // First turn: thinking, then the call; second turn: thinking, then the answer.
    assert!(
        matches!(events.first(), Some(AgentEvent::ThinkingStarted)),
        "a turn opens with thinking: {events:?}"
    );
    let thinking: String = events
        .iter()
        .take_while(|e| !matches!(e, AgentEvent::ToolCallStarted { .. }))
        .filter_map(|e| match e {
            AgentEvent::ThinkingDelta(piece) => Some(piece.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        thinking.contains("bash command"),
        "thinking streamed: {thinking:?}"
    );

    let call = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::ToolCallStarted { id, name, .. } => Some((id.clone(), name.clone())),
            _ => None,
        })
        .expect("the first turn calls a tool");
    assert_eq!(call, ("call_0".to_string(), "bash".to_string()));

    let arguments: String = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolCallArguments { arguments, .. } => Some(arguments.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(arguments, r#"{"command":"echo hello from bash"}"#);

    let output = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::ToolFinished { output, exit, .. } => Some((output.clone(), *exit)),
            _ => None,
        })
        .expect("the tool ran");
    assert!(
        output.0.contains("hello from bash"),
        "tool output: {:?}",
        output.0
    );
    assert_eq!(output.1, Some(0));

    let answer: String = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TextDelta(piece) => Some(piece.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        answer.contains("streamed token by token"),
        "answer: {answer:?}"
    );

    // Two turns, each reported as finished with its usage.
    let finished = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::TurnFinished { .. }))
        .count();
    assert_eq!(finished, 2, "one TurnFinished per model call");
    assert!(
        !events.iter().any(|e| matches!(e, AgentEvent::Failed(_))),
        "no failure: {events:?}"
    );
}

#[test]
fn the_transcript_is_ready_for_the_next_request() {
    let mut agent = agent();
    agent
        .run("list this directory", &mut |_| {})
        .expect("the scripted provider finishes");

    let messages = agent.request_messages();
    let roles: Vec<&str> = messages
        .iter()
        .map(|m| m.get("role").and_then(Value::as_str).unwrap_or(""))
        .collect();
    assert_eq!(roles, ["system", "user", "assistant", "tool", "assistant"]);

    let tool_call = &messages[2];
    assert_eq!(tool_call["content"], ""); // no text, only the call
    assert_eq!(tool_call["tool_calls"][0]["function"]["name"], "bash");
    assert_eq!(
        tool_call["tool_calls"][0]["function"]["arguments"],
        r#"{"command":"echo hello from bash"}"#
    );

    // The tool's output goes back under the id the model gave the call.
    let result = &messages[3];
    assert_eq!(result["tool_call_id"], "call_0");
    assert!(
        result["content"]
            .as_str()
            .unwrap_or("")
            .contains("hello from bash"),
        "the model sees what the command printed: {result}"
    );

    let final_answer = &messages[4];
    assert_eq!(final_answer["role"], "assistant");
    assert!(
        final_answer["content"]
            .as_str()
            .unwrap_or("")
            .contains("streamed token by token")
    );
}
