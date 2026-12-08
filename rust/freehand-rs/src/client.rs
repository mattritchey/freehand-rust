//! Where the model is called: an OpenAI-compatible Chat Completions endpoint, or the built-in
//! scripted provider behind `--mock`.

use std::io::Read;

use serde_json::{Value, json};

/// One model call as a byte stream of SSE chunks.
pub trait ChatClient: Send {
    fn stream(&self, body: &Value) -> Result<Box<dyn Read>, String>;
    /// What the status line shows for this client.
    fn label(&self) -> String;
}

/// The OpenAI-compatible route: `<api-base>/chat/completions` with `stream: true`.
pub struct HttpChatClient {
    pub api_base: String,
    pub api_key: Option<String>,
    pub model: String,
    pub effort: Option<String>,
    agent: ureq::Agent,
}

impl HttpChatClient {
    pub fn new(
        api_base: String,
        api_key: Option<String>,
        model: String,
        effort: Option<String>,
    ) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(900))
            .build();
        Self {
            api_base: api_base.trim_end_matches('/').to_string(),
            api_key,
            model,
            effort,
            agent,
        }
    }
}

impl ChatClient for HttpChatClient {
    fn stream(&self, body: &Value) -> Result<Box<dyn Read>, String> {
        let url = format!("{}/chat/completions", self.api_base);
        let mut request = self
            .agent
            .post(&url)
            .set("Content-Type", "application/json");
        if let Some(key) = &self.api_key {
            request = request.set("Authorization", &format!("Bearer {key}"));
        }
        match request.send_json(body.clone()) {
            Ok(response) => Ok(response.into_reader()),
            Err(ureq::Error::Status(code, response)) => {
                let text = response.into_string().unwrap_or_default();
                Err(format!(
                    "HTTP {code}: {}",
                    text.chars().take(2000).collect::<String>()
                ))
            }
            Err(ureq::Error::Transport(err)) => Err(format!("transport: {err}")),
        }
    }

    fn label(&self) -> String {
        self.model.clone()
    }
}

/// The request body the runtime sends: one system prompt, the transcript in chat form, and the
/// single `bash` tool.
pub fn request_body(
    model: &str,
    messages: Vec<Value>,
    tools: Vec<Value>,
    effort: Option<&str>,
) -> Value {
    let mut body = json!({
        "model": model,
        "messages": messages,
        "tools": tools,
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    if let Some(effort) = effort {
        body["reasoning_effort"] = json!(effort);
    }
    body
}
