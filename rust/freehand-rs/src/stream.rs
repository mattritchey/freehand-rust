//! Server-sent events and the Chat Completions stream reader.
//!
//! Ported from `src/freehand/runtime/providers.py`: `iter_sse` (the SSE framing) and
//! `Chat.read_stream` (assembling the chunks into the message a non-streamed call returns).
//! The generator and callback signatures kept those two in Python for `rust-anything`, so this
//! file is the same logic in Rust, checked against the original by `tests/stream_parity.rs`.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};

use serde_json::{Map, Value, json};

/// One streamed step of the reply, in the order the UI wants it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The first reasoning piece arrived: open a thinking block.
    ReasoningStarted,
    ReasoningDelta(String),
    /// A tool call appeared (index first seen) or grew.
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments: Option<String>,
    },
    TextDelta(String),
    /// The stream is over: the assembled response follows.
    Done,
}

/// The stream reported a failure after HTTP 200 (`error` chunk).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamFailure {
    pub code: Option<String>,
    pub body: String,
}

impl std::fmt::Display for StreamFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `f"{code or 'error'}: {body[:2000]}"`
        let body: String = self.body.chars().take(2000).collect();
        write!(
            f,
            "{}: {}",
            self.code.clone().unwrap_or_else(|| "error".into()),
            body
        )
    }
}

impl std::error::Error for StreamFailure {}

/// The stream ended before its final chunk; the request did not succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamInterrupted(pub String);

impl std::fmt::Display for StreamInterrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StreamInterrupted {}

/// `(event, data)` pairs from a server-sent-events byte stream: `iter_sse`.
pub fn iter_sse<R: Read>(reader: R) -> impl Iterator<Item = (Option<String>, String)> {
    let mut lines = BufReader::new(reader).lines().map(|line| match line {
        Ok(line) => line,
        Err(err) => format!("\u{fffd}{err}"),
    });
    std::iter::from_fn(move || {
        let mut event: Option<String> = None;
        let mut data: Vec<String> = Vec::new();
        loop {
            let raw = match lines.next() {
                Some(raw) => raw,
                None => {
                    // The trailing block without a blank line still counts.
                    return if data.is_empty() {
                        None
                    } else {
                        Some((event.take(), data.join("\n")))
                    };
                }
            };
            // `str.rstrip("\r\n")`: every trailing CR and LF, not just one.
            let line = raw.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                if data.is_empty() {
                    event = None;
                    continue;
                }
                return Some((event.take(), data.join("\n")));
            }
            if line.starts_with(':') {
                continue;
            }
            let (field, value) = match line.split_once(':') {
                Some((field, value)) => (field, value),
                None => (line, ""),
            };
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" => event = Some(value.to_string()),
                "data" => data.push(value.to_string()),
                _ => {}
            }
        }
    })
}

/// One assembled Chat Completions reply, shaped like `Chat.read_stream`'s return value.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChatOutcome {
    /// The assistant message: content, tool_calls, reasoning fields.
    pub message: Map<String, Value>,
    pub usage: Map<String, Value>,
    pub model: Option<String>,
    pub status: String,
    pub refusal: Option<Value>,
    pub incomplete_details: Option<Value>,
}

impl ChatOutcome {
    /// The text the model wrote, or "" when it only called a tool.
    pub fn text(&self) -> String {
        self.message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }

    /// The reasoning the model streamed, if the service sent one.
    pub fn reasoning(&self) -> String {
        self.message
            .get("reasoning_content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }

    /// The finished tool calls in index order.
    pub fn tool_calls(&self) -> Vec<&Value> {
        self.message
            .get("tool_calls")
            .and_then(Value::as_array)
            .map(|calls| calls.iter().collect())
            .unwrap_or_default()
    }
}

/// `Chat.usage`: the usage object in the shape the agent loop and meter read.
fn usage_of(raw: &Value) -> Map<String, Value> {
    let empty = Map::new();
    let u = raw.as_object().unwrap_or(&empty);
    let details = u
        .get("prompt_tokens_details")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let completion = u
        .get("completion_tokens_details")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    // `int(details.get("cached_tokens") or u.get("prompt_cache_hit_tokens") or 0)`: a zero or a
    // null cache count falls through to the gateway's own field.
    let cached = match details.get("cached_tokens") {
        Some(value) if truthy(value) => int_or(Some(value), 0),
        _ => int_or(u.get("prompt_cache_hit_tokens"), 0),
    };
    let written = int_or(details.get("cache_write_tokens"), 0);
    let mut out = Map::new();
    out.insert(
        "input_tokens".into(),
        Value::from(int_or(u.get("prompt_tokens"), 0)),
    );
    out.insert(
        "input_tokens_details".into(),
        json_map([
            ("cached_tokens", Value::from(cached)),
            ("cache_write_tokens", Value::from(written)),
        ]),
    );
    out.insert(
        "output_tokens".into(),
        Value::from(int_or(u.get("completion_tokens"), 0)),
    );
    out.insert(
        "output_tokens_details".into(),
        json_map([(
            "reasoning_tokens",
            Value::from(int_or(completion.get("reasoning_tokens"), 0)),
        )]),
    );
    // `isinstance(u.get("cost"), (int, float))` — a bool is an int in Python.
    if let Some(cost) = u.get("cost") {
        match cost {
            Value::Number(_) => {
                out.insert("cost_usd".into(), Value::from(cost.as_f64().unwrap_or(0.0)));
            }
            Value::Bool(flag) => {
                out.insert(
                    "cost_usd".into(),
                    Value::from(if *flag { 1.0 } else { 0.0 }),
                );
            }
            _ => {}
        }
    }
    out
}

/// `int(value or 0)`: falsy values and non-numbers become `fallback`.
fn int_or(value: Option<&Value>, fallback: i64) -> i64 {
    match value {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(fallback),
        Some(Value::String(s)) => s
            .trim()
            .parse::<f64>()
            .map(|f| f as i64)
            .unwrap_or(fallback),
        Some(Value::Bool(true)) => 1,
        _ => fallback,
    }
}

fn json_map<K: Into<String>, const N: usize>(pairs: [(K, Value); N]) -> Value {
    let mut map = Map::new();
    for (k, v) in pairs {
        map.insert(k.into(), v);
    }
    Value::Object(map)
}

/// `json.dumps(value)` as the original writes it: `", "` and `": "` separators, and every
/// non-ASCII code unit escaped (surrogate pairs included) by `ensure_ascii`.
fn py_dumps(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(n) => match n.as_i64() {
            Some(int) => int.to_string(),
            // A float body is rare in an error payload; Rust's shortest digits match Python's.
            None => format!("{}", n.as_f64().unwrap_or(0.0)),
        },
        Value::String(text) => ensure_ascii(&serde_json::to_string(text).unwrap_or_default()),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(py_dumps).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(key, item)| {
                    format!(
                        "{}: {}",
                        ensure_ascii(&serde_json::to_string(key).unwrap_or_default()),
                        py_dumps(item)
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

/// `json.dumps(..., ensure_ascii=True)`: every non-ASCII code unit becomes `\uXXXX`, surrogate
/// pairs included, because that is how the original writes an error body.
fn ensure_ascii(text: &str) -> String {
    if text.is_ascii() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_ascii() {
            out.push(ch);
            continue;
        }
        let mut units = [0u16; 2];
        for unit in ch.encode_utf16(&mut units) {
            out.push_str(&format!("\\u{unit:04x}"));
        }
    }
    out
}

/// Assemble a streamed Chat Completions call, emitting `Event`s as the chunks arrive:
/// `Chat.read_stream`.
pub fn read_chat_stream<R: Read>(
    reader: R,
    mut on_event: impl FnMut(Event),
) -> Result<ChatOutcome, Box<dyn std::error::Error>> {
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut reasoning_details: Vec<Value> = Vec::new();
    let mut model: Option<String> = None;
    let mut finish: Option<String> = None;
    let mut usage: Value = Value::Null;
    let mut done = false;
    let mut started_reasoning = false;
    let mut refused = false;
    let mut calls: BTreeMap<usize, Map<String, Value>> = BTreeMap::new();

    for (_event, data) in iter_sse(reader) {
        if data.trim() == "[DONE]" {
            done = true;
            break;
        }
        let chunk: Value = match serde_json::from_str(&data) {
            Ok(chunk) => chunk,
            Err(_) => continue,
        };
        if let Some(err) = chunk.get("error").filter(|e| truthy(e)) {
            // `err = chunk["error"] if isinstance(...) else {"message": str(chunk["error"])}`
            let wrapped = match err {
                Value::Object(_) => err.clone(),
                Value::String(text) => json!({"message": text}),
                other => json!({"message": other.to_string()}),
            };
            let code = wrapped
                .get("code")
                .or_else(|| wrapped.get("type"))
                .filter(|c| truthy(c))
                .map(|c| c.to_string().trim_matches('"').to_string());
            let body = py_dumps(&json!({"error": wrapped}));
            return Err(Box::new(StreamFailure { code, body }));
        }
        // `model = chunk.get("model") or model`
        if let Some(m) = chunk.get("model").filter(|m| truthy(m)) {
            model = Some(m.as_str().unwrap_or_default().to_string());
        }
        if let Some(u) = chunk.get("usage").filter(|u| truthy(u)) {
            usage = u.clone();
        }
        let Some(choices) = chunk.get("choices").and_then(Value::as_array) else {
            continue;
        };
        for choice in choices {
            let delta = choice.get("delta").cloned().unwrap_or(Value::Null);
            let delta = delta.as_object();
            let delta = delta.cloned().unwrap_or_default();
            refused = refused || delta.get("refusal").is_some_and(truthy);
            if let Some(details) = delta.get("reasoning_details") {
                merge_stream_list(&mut reasoning_details, details);
            }
            // `piece = delta.get("reasoning_content") or delta.get("reasoning")`, kept only if str.
            let piece = match delta.get("reasoning_content") {
                Some(value) if truthy(value) => value.as_str(),
                _ => delta
                    .get("reasoning")
                    .filter(|v| truthy(v))
                    .and_then(Value::as_str),
            };
            if let Some(piece) = piece {
                if !started_reasoning {
                    started_reasoning = true;
                    on_event(Event::ReasoningStarted);
                }
                reasoning.push_str(piece);
                on_event(Event::ReasoningDelta(piece.to_string()));
            }
            if let Some(piece) = delta
                .get("content")
                .filter(|v| truthy(v))
                .and_then(Value::as_str)
            {
                content.push_str(piece);
                on_event(Event::TextDelta(piece.to_string()));
            }
            if let Some(delta_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for tc in delta_calls {
                    let Some(tc) = tc.as_object() else { continue };
                    let index = tc
                        .get("index")
                        .and_then(Value::as_u64)
                        .map(|i| i as usize)
                        .unwrap_or(calls.len());
                    let slot = calls.entry(index).or_insert_with(|| {
                        let mut slot = Map::new();
                        slot.insert("id".into(), Value::Null);
                        slot.insert("type".into(), Value::String("function".into()));
                        slot.insert(
                            "function".into(),
                            json_map([
                                ("name", Value::String(String::new())),
                                ("arguments", Value::String(String::new())),
                            ]),
                        );
                        slot
                    });
                    // `slot["id"] = tc.get("id") or slot["id"]`
                    if let Some(id) = tc.get("id").filter(|v| truthy(v)) {
                        slot.insert("id".into(), id.clone());
                    }
                    if let Some(function) = tc.get("function").and_then(Value::as_object) {
                        // The slot always carries a `function` object of its own; extend it in place.
                        if let Some(slot_fn) =
                            slot.get_mut("function").and_then(Value::as_object_mut)
                        {
                            if let Some(name) = function.get("name").and_then(Value::as_str)
                                && let Some(Value::String(text)) = slot_fn.get_mut("name")
                            {
                                text.push_str(name);
                            }
                            if let Some(arguments) =
                                function.get("arguments").and_then(Value::as_str)
                                && let Some(Value::String(text)) = slot_fn.get_mut("arguments")
                            {
                                text.push_str(arguments);
                            }
                        }
                    }
                    // Keep vendor fields (a Gemini thought signature, a provider's own metadata).
                    for (key, value) in tc {
                        if matches!(key.as_str(), "index" | "id" | "type" | "function")
                            || value.is_null()
                        {
                            continue;
                        }
                        match (slot.get_mut(key.as_str()), value) {
                            (Some(Value::Object(existing)), Value::Object(extra)) => {
                                existing.extend(extra.clone());
                            }
                            (Some(slot), value) => *slot = value.clone(),
                            (None, value) => {
                                slot.insert(key.clone(), value.clone());
                            }
                        }
                    }
                    let function = tc.get("function");
                    on_event(Event::ToolCallDelta {
                        index,
                        id: slot.get("id").and_then(Value::as_str).map(String::from),
                        name: function
                            .and_then(|f| f.get("name"))
                            .and_then(Value::as_str)
                            .map(String::from),
                        arguments: function
                            .and_then(|f| f.get("arguments"))
                            .and_then(Value::as_str)
                            .map(String::from),
                    });
                }
            }
            // `finish = choice.get("finish_reason") or finish`
            if let Some(reason) = choice.get("finish_reason").filter(|r| truthy(r)) {
                finish = Some(reason.as_str().unwrap_or_default().to_string());
            }
        }
    }

    if !done && finish.is_none() {
        return Err(Box::new(StreamInterrupted(
            "the stream ended before its final chunk".into(),
        )));
    }
    on_event(Event::Done);

    let mut message = Map::new();
    message.insert("role".into(), Value::String("assistant".into()));
    if !content.is_empty() || !calls.is_empty() {
        message.insert("content".into(), Value::String(content));
    } else {
        message.insert("content".into(), Value::Null);
    }
    if !calls.is_empty() {
        let mut list = Vec::new();
        for (n, mut call) in calls.into_values().enumerate() {
            if call.get("id").is_none_or(Value::is_null) {
                call.insert("id".into(), Value::String(format!("call_{n}")));
            }
            list.push(Value::Object(call));
        }
        message.insert("tool_calls".into(), Value::Array(list));
    }
    if !reasoning.is_empty() {
        message.insert("reasoning_content".into(), Value::String(reasoning));
    }
    if !reasoning_details.is_empty() {
        message.insert("reasoning_details".into(), Value::Array(reasoning_details));
    }

    let status = if finish.as_deref() == Some("length") {
        "incomplete"
    } else {
        "completed"
    };
    let refusal = if refused || finish.as_deref() == Some("content_filter") {
        Some(json_map([("type", Value::String("refusal".into()))]))
    } else {
        None
    };
    let incomplete_details = if finish.as_deref() == Some("length") {
        Some(json_map([("reason", Value::String("length".into()))]))
    } else {
        None
    };

    Ok(ChatOutcome {
        message,
        usage: usage_of(&usage),
        model,
        status: status.into(),
        refusal,
        incomplete_details,
    })
}

/// Python truthiness, used wherever the original writes `a or b` or `bool(x)`.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `_merge_stream_list`: accumulate streamed indexed dicts (OpenRouter `reasoning_details`).
fn merge_stream_list(acc: &mut Vec<Value>, incoming: &Value) {
    let Value::Array(items) = incoming else {
        return;
    };
    for item in items {
        let Value::Object(fields) = item else {
            continue;
        };
        let idx = fields
            .get("index")
            .and_then(Value::as_i64)
            .filter(|i| *i >= 0);
        let merge_with = idx.and_then(|i| {
            let current = acc.get(i as usize)?;
            (current.get("type") == item.get("type")).then_some(i as usize)
        });
        match merge_with {
            Some(i) => {
                let Some(cur) = acc[i].as_object_mut() else {
                    continue;
                };
                for (key, value) in fields {
                    let text_field =
                        matches!(key.as_str(), "text" | "summary" | "data" | "signature");
                    if text_field && value.is_string() {
                        let previous = cur
                            .get(key)
                            .filter(|v| truthy(v))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let piece = value.as_str().unwrap_or_default();
                        let joined = format!("{previous}{piece}");
                        cur.insert(key.clone(), Value::String(joined));
                    } else if !value.is_null() {
                        cur.insert(key.clone(), value.clone());
                    }
                }
            }
            None => acc.push(Value::Object(fields.clone())),
        }
    }
}
