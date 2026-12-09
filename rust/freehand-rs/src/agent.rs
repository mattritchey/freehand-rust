//! The agent loop: one system prompt, a transcript, a streamed reply, and the single `bash`
//! tool the model can call. Every step is reported to the caller as an `AgentEvent`.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::client::{ChatClient, request_body};
use crate::stream::{Event, read_chat_stream};
use crate::tools::{run_bash, tool_spec};

/// What the loop is doing, in the order the UI shows it.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// The model opened a reasoning block.
    ThinkingStarted,
    ThinkingDelta(String),
    /// A tool call is being assembled from streamed fragments.
    ToolCallStarted {
        index: usize,
        id: String,
        name: String,
    },
    ToolCallArguments {
        index: usize,
        arguments: String,
    },
    /// A line the running tool printed, forwarded while it still runs.
    ToolOutputDelta {
        index: usize,
        text: String,
    },
    /// The tool ran; `output` is what goes back to the model.
    ToolFinished {
        index: usize,
        command: String,
        output: String,
        exit: Option<i32>,
        timed_out: bool,
    },
    TextDelta(String),
    /// The turn is over: the assembled assistant message and its usage.
    TurnFinished {
        message: Value,
        usage: Value,
        model: Option<String>,
    },
    /// The loop stopped with a problem the user should see.
    Failed(String),
}

/// One session of work in `cwd`.
pub struct Agent {
    client: Box<dyn ChatClient>,
    cwd: PathBuf,
    system: String,
    messages: Vec<Value>,
    effort: Option<String>,
    max_turns: usize,
}

impl Agent {
    pub fn new(
        client: Box<dyn ChatClient>,
        cwd: PathBuf,
        system: String,
        effort: Option<String>,
    ) -> Self {
        Self {
            client,
            cwd,
            system,
            messages: Vec::new(),
            effort,
            max_turns: 40,
        }
    }

    /// The transcript as the next request will send it (system prompt included).
    pub fn request_messages(&self) -> Vec<Value> {
        let mut out = vec![json!({"role": "system", "content": self.system})];
        out.extend(self.messages.iter().cloned());
        out
    }

    /// Run one user turn to completion, calling `emit` for every streamed step.
    pub fn run(&mut self, prompt: &str, emit: &mut dyn FnMut(AgentEvent)) -> Result<(), String> {
        self.messages
            .push(json!({"role": "user", "content": prompt}));
        for _turn in 0..self.max_turns {
            let body = request_body(
                &self.client.label(),
                self.request_messages(),
                vec![tool_spec()],
                self.effort.as_deref(),
            );
            let reader = self.client.stream(&body)?;
            let outcome = read_chat_stream(reader, |event| match event {
                Event::ReasoningStarted => emit(AgentEvent::ThinkingStarted),
                Event::ReasoningDelta(piece) => {
                    if !piece.is_empty() {
                        emit(AgentEvent::ThinkingDelta(piece));
                    }
                }
                Event::ToolCallDelta {
                    index,
                    id,
                    name,
                    arguments,
                } => {
                    if let Some(id) = id.filter(|s| !s.is_empty()) {
                        emit(AgentEvent::ToolCallStarted {
                            index,
                            id,
                            name: name.unwrap_or_default(),
                        });
                    }
                    if let Some(arguments) = arguments.filter(|s| !s.is_empty()) {
                        emit(AgentEvent::ToolCallArguments { index, arguments });
                    }
                }
                Event::TextDelta(piece) => emit(AgentEvent::TextDelta(piece)),
                Event::Done => {}
            })
            .map_err(|err| err.to_string())?;

            let message = Value::Object(outcome.message.clone());
            emit(AgentEvent::TurnFinished {
                message: message.clone(),
                usage: Value::Object(outcome.usage.clone()),
                model: outcome.model.clone(),
            });
            self.messages.push(message.clone());

            let Some(calls) = message.get("tool_calls").and_then(Value::as_array) else {
                return Ok(());
            };
            if calls.is_empty() {
                return Ok(());
            }
            for (slot, call) in calls.iter().enumerate() {
                let id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let name = call
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let raw = call
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let args: Value = serde_json::from_str(raw).unwrap_or(json!({}));
                let command = args
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let seconds = args
                    .get("timeout_seconds")
                    .and_then(Value::as_u64)
                    .unwrap_or(120)
                    .clamp(1, 3600);
                let result = run_bash(
                    &command,
                    std::time::Duration::from_secs(seconds),
                    &self.cwd,
                    |text| {
                        emit(AgentEvent::ToolOutputDelta {
                            index: slot,
                            text: text.to_string(),
                        });
                    },
                );
                emit(AgentEvent::ToolFinished {
                    index: slot,
                    command: command.clone(),
                    output: result.output.clone(),
                    exit: result.exit,
                    timed_out: result.timed_out,
                });
                let _ = name;
                self.messages.push(json!({
                    "role": "tool",
                    "tool_call_id": id,
                    "content": result.output,
                }));
            }
        }
        Err("the model kept calling tools without answering (turn limit reached)".into())
    }
}
