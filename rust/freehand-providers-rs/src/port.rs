//! The Rust port of `src/freehand/runtime/providers.py`.
//!
//! Replace each `unimplemented!` with the port of the source function. Return `Err` where
//! the source throws or raises: the caller gets an error there too. After changing a
//! signature, run `rust-anything refresh` to regenerate the bindings. `rust-anything diff` checks
//! behavior against what the source recorded.

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

// ---- Python value semantics --------------------------------------------------------------- //

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `bool(v)` in Python: 0, 0.0, "", [], {} and None are false.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `for x in v` in Python: strings yield characters, dicts yield keys, everything else is a list.
fn iterate_or_empty(v: &Value) -> Result<Vec<Value>, String> {
    match v {
        Value::Array(a) => Ok(a.clone()),
        Value::String(s) => Ok(s.chars().map(|c| Value::String(c.to_string())).collect()),
        Value::Object(o) => Ok(o.keys().map(|k| Value::String(k.clone())).collect()),
        Value::Null | Value::Bool(false) => Ok(Vec::new()),
        Value::Bool(true) => Err("TypeError: 'bool' object is not iterable".into()),
        Value::Number(_) => {
            if truthy(v) {
                Err(format!(
                    "TypeError: '{}' object is not iterable",
                    type_name(v)
                ))
            } else {
                Ok(Vec::new())
            }
        }
    }
}

/// `for x in v` where `v` itself must be iterable (the loop over a transcript, not `v or []`).
fn iterate_strict(v: &Value) -> Result<Vec<Value>, String> {
    match v {
        Value::Array(a) => Ok(a.clone()),
        Value::String(s) => Ok(s.chars().map(|c| Value::String(c.to_string())).collect()),
        Value::Object(o) => Ok(o.keys().map(|k| Value::String(k.clone())).collect()),
        other => Err(format!(
            "TypeError: '{}' object is not iterable",
            type_name(other)
        )),
    }
}

/// `repr()` of a string, the quote style CPython picks: double quotes when the text holds a
/// single quote and no double quote, single quotes otherwise.
fn repr_str(s: &str) -> String {
    let double = s.contains('\'') && !s.contains('"');
    let quote = if double { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `str()` of a float, the shortest round-trip digits CPython prints with `repr`.
fn float_str(f: f64) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf".into() } else { "-inf".into() };
    }
    // Rust's shortest round-trip digits match Python's; only the shape differs.
    let sci = format!("{:e}", f);
    let (sign, sci) = match sci.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", sci.as_str()),
    };
    // INFALLIBLE: Rust's `{:e}` always writes a mantissa and an `e` exponent for a finite float.
    let (mantissa, exp) = sci.split_once('e').expect("format produced an exponent");
    // INFALLIBLE: an f64 exponent is at most 308, which always parses as i32.
    let exp: i32 = exp.parse().expect("exponent digits");
    // Python switches to scientific notation below 1e-5 and at 1e16 or above.
    if exp >= 16 || exp <= -5 {
        return format!("{sign}{mantissa}e{:+03}", exp);
    }
    let digits = mantissa.trim_end_matches('.');
    let mut out = String::from(sign);
    if exp >= 0 {
        let int_len = exp as usize + 1;
        if digits.len() <= int_len {
            out.push_str(digits);
            out.extend(std::iter::repeat_n('0', int_len - digits.len()));
            out.push_str(".0");
        } else {
            out.push_str(&digits[..int_len]);
            out.push('.');
            out.push_str(&digits[int_len..]);
        }
    } else {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-exp - 1) as usize));
        out.push_str(digits);
    }
    out
}

/// `repr()` of a JSON value with Python's rules (used inside `str(list)` and `str(dict)`).
fn repr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Number(n) => {
            if n.is_f64() {
                float_str(n.as_f64().unwrap_or(f64::NAN))
            } else {
                n.to_string()
            }
        }
        Value::String(s) => repr_str(s),
        Value::Array(a) => {
            let inner: Vec<String> = a.iter().map(repr).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(o) => {
            let inner: Vec<String> = o
                .iter()
                .map(|(k, v)| format!("{}: {}", repr_str(k), repr(v)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
    }
}

/// `str(v)` in Python.
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => repr(other),
    }
}

fn escape_json_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if (c as u32) > 0x7e => {
                // `ensure_ascii=True`: every code point becomes \uXXXX, surrogate pairs for astral.
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `json.dumps(v)` with Python's defaults: `", "` and `": "` separators, `ensure_ascii=True`.
fn py_json_dumps(v: &Value) -> String {
    let mut out = String::new();
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if n.is_f64() {
                let f = n.as_f64().unwrap_or(f64::NAN);
                if f.is_nan() {
                    out.push_str("NaN");
                } else if f.is_infinite() {
                    out.push_str(if f > 0.0 { "Infinity" } else { "-Infinity" });
                } else {
                    out.push_str(&float_str(f));
                }
            } else {
                out.push_str(&n.to_string());
            }
        }
        Value::String(s) => escape_json_str(s, &mut out),
        Value::Array(a) => {
            out.push('[');
            for (i, item) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&py_json_dumps(item));
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            for (i, (k, val)) in o.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                escape_json_str(k, &mut out);
                out.push_str(": ");
                out.push_str(&py_json_dumps(val));
            }
            out.push('}');
        }
    }
    out
}

// ---- sha256 (for Anthropic tool IDs) ------------------------------------------------------ //

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256_hex(input: &[u8]) -> String {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}

// ---- transcript helpers ------------------------------------------------------------------- //

const OTHER_URL_IMAGE: &str =
    "[harness] an image that was not inline data was left out when the transcript changed format";

fn data_url(url: &str) -> Option<(String, String)> {
    if !url.starts_with("data:") || !url.contains(";base64,") {
        return None;
    }
    let rest = &url[5..];
    let (head, data) = rest.split_once(";base64,")?;
    Some((head.to_string(), data.to_string()))
}

/// `str(p.get("text") or "")` over the content parts, for `_plain`.
fn plain(content: &Value) -> Result<String, String> {
    if let Value::String(s) = content {
        return Ok(s.clone());
    }
    let mut out = String::new();
    for p in iterate_or_empty(content)? {
        if let Value::Object(o) = &p {
            let t = o.get("type");
            if matches!(t, Some(Value::String(s)) if s == "text" || s == "input_text" || s == "output_text")
            {
                let text = o.get("text").cloned().unwrap_or(Value::Null);
                if truthy(&text) {
                    out.push_str(&py_str(&text));
                }
            }
        }
    }
    Ok(out)
}

fn anthropic_parts(content: &Value) -> Result<Vec<Value>, String> {
    if let Value::String(s) = content {
        return Ok(if s.is_empty() {
            Vec::new()
        } else {
            vec![json!({"type": "text", "text": s})]
        });
    }
    let mut out = Vec::new();
    for p in iterate_or_empty(content)? {
        let Value::Object(o) = &p else { continue };
        let t = o.get("type").and_then(Value::as_str);
        match t {
            Some("input_text" | "output_text" | "text") => {
                if truthy(o.get("text").unwrap_or(&Value::Null)) {
                    out.push(json!({"type": "text", "text": o.get("text").cloned().unwrap_or(Value::Null)}));
                }
            }
            Some("refusal") => {
                if truthy(o.get("refusal").unwrap_or(&Value::Null)) {
                    out.push(json!({"type": "text", "text": o.get("refusal").cloned().unwrap_or(Value::Null)}));
                }
            }
            Some("input_image" | "image_url") => {
                let raw = o.get("image_url").cloned().unwrap_or(Value::Null);
                let url = match &raw {
                    Value::Object(inner) => inner.get("url").cloned().unwrap_or(Value::Null),
                    other => other.clone(),
                };
                let url = py_str(&url);
                match data_url(&url) {
                    Some((media, data)) => out.push(json!({
                        "type": "image",
                        "source": {"type": "base64", "media_type": media, "data": data}
                    })),
                    None => out.push(json!({"type": "text", "text": OTHER_URL_IMAGE})),
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn responses_parts(blocks: &Value) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for b in iterate_or_empty(blocks)? {
        let Value::Object(o) = &b else { continue };
        let t = o.get("type").and_then(Value::as_str);
        match t {
            Some("text" | "input_text" | "output_text") => {
                if truthy(o.get("text").unwrap_or(&Value::Null)) {
                    out.push(json!({"type": "input_text", "text": o.get("text").cloned().unwrap_or(Value::Null)}));
                }
            }
            Some("image") => {
                let src = o.get("source").and_then(Value::as_object);
                match src.and_then(|s| s.get("type")).and_then(Value::as_str) {
                    Some("base64") => {
                        let media = src
                            .and_then(|s| s.get("media_type"))
                            .cloned()
                            .unwrap_or(Value::Null);
                        let data = src
                            .and_then(|s| s.get("data"))
                            .cloned()
                            .unwrap_or(Value::Null);
                        out.push(json!({
                            "type": "input_image",
                            "image_url": format!("data:{};base64,{}", py_str(&media), py_str(&data))
                        }))
                    }
                    _ => out.push(json!({"type": "input_text", "text": OTHER_URL_IMAGE})),
                }
            }
            Some("image_url") => {
                let raw = o.get("image_url").cloned().unwrap_or(Value::Null);
                let url = match &raw {
                    Value::Object(inner) => inner.get("url").cloned().unwrap_or(Value::Null),
                    other => other.clone(),
                };
                if truthy(&url) {
                    out.push(json!({"type": "input_image", "image_url": py_str(&url)}));
                }
            }
            Some("input_image") => match o.get("image_url") {
                Some(url) if truthy(url) => {
                    out.push(json!({"type": "input_image", "image_url": url.clone()}));
                }
                _ => {}
            },
            _ => {}
        }
    }
    Ok(out)
}

const ANTHROPIC_TOOL_ID_OK: fn(char) -> bool =
    |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';

fn anthropic_id(raw: &Value, mapping: &mut Map<String, Value>) -> String {
    let s = py_str(raw);
    if let Some(kept) = mapping.get(&s) {
        return py_str(kept);
    }
    if s.chars().count() <= 64
        && s.chars().all(ANTHROPIC_TOOL_ID_OK)
        && !mapping.values().any(|v| py_str(v) == s)
    {
        mapping.insert(s.clone(), Value::String(s.clone()));
        return s;
    }
    let stem: String = s
        .chars()
        .map(|c| if ANTHROPIC_TOOL_ID_OK(c) { c } else { '_' })
        .take(48)
        .collect();
    let stem = stem.trim_matches('_');
    let stem = if stem.is_empty() { "call" } else { stem };
    let hash = sha256_hex(s.as_bytes());
    let cand: String = format!("{stem}_{}", &hash[..12]).chars().take(64).collect();
    mapping.insert(s.clone(), Value::String(cand.clone()));
    cand
}

fn parse_json_arg(value: &Value) -> Result<Value, String> {
    let raw = if truthy(value) {
        value
    } else {
        &Value::String("{}".into())
    };
    let text = match raw {
        Value::String(s) => s.clone(),
        other => {
            return Err(format!(
                "TypeError: the JSON object must be str, bytes or bytearray, not {}",
                type_name(other)
            ));
        }
    };
    Ok(serde_json::from_str::<Value>(&text).unwrap_or(Value::Null))
}

// ---- the ported functions ----------------------------------------------------------------- //

/// Port of `image_mime` (`src/freehand/runtime/providers.py:171`).
pub fn image_mime(data: Vec<u8>) -> Result<String, String> {
    Ok(
        if data.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
            "image/png".into()
        } else if data.starts_with(&[0xff, 0xd8, 0xff]) {
            "image/jpeg".into()
        } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
            "image/gif".into()
        } else if data.starts_with(b"RIFF") && data.len() >= 12 && &data[8..12] == b"WEBP" {
            "image/webp".into()
        } else {
            String::new()
        },
    )
}

/// Port of `claude_name` (`src/freehand/runtime/providers.py:1096`).
pub fn claude_name(model: Value) -> Result<String, String> {
    let name = if truthy(&model) {
        py_str(&model)
    } else {
        String::new()
    };
    Ok(match name.find("claude-") {
        Some(i) => name[i..].to_string(),
        None => name,
    })
}

/// Port of `deployment` (`src/freehand/runtime/providers.py:1103`).
pub fn deployment(model: Value, accounts: Value) -> Result<String, String> {
    let name = if truthy(&model) {
        py_str(&model)
    } else {
        String::new()
    };
    let entries: Vec<(String, Value)> = match accounts {
        Value::Object(o) => o.into_iter().collect(),
        _ => Vec::new(),
    };
    for (prefix, account) in entries {
        if !truthy(&Value::String(prefix.clone())) || !truthy(&account) {
            continue;
        }
        if !name.starts_with(&prefix) || name.len() <= prefix.len() {
            continue;
        }
        let trimmed = prefix.trim_end_matches('-');
        let rest = &name[prefix.len()..];
        return Ok(format!("{trimmed}/{rest}@{}", py_str(&account)));
    }
    Ok(name)
}

/// Port of `takes_system` (`src/freehand/runtime/providers.py:1115`).
pub fn takes_system(model: String) -> Result<bool, String> {
    const SYSTEM_MESSAGES: [&str; 9] = [
        "claude-opus-5-5",
        "claude-opus-5",
        "claude-opus-4-8",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
        "claude-fable-5-2",
        "claude-fable-5-1",
        "claude-fable-5",
        "claude-mythos",
    ];
    let name = claude_name(Value::String(model))?.to_lowercase();
    if SYSTEM_MESSAGES.iter().any(|m| name.starts_with(m)) {
        return Ok(true);
    }
    for family in ["opus", "sonnet", "haiku", "fable"] {
        let head = format!("claude-{family}-");
        if let Some(rest) = name.strip_prefix(&head) {
            let digits: Vec<char> = rest.chars().collect();
            if let Some(&first) = digits.first() {
                if ('6'..='9').contains(&first) {
                    return Ok(true);
                }
                if first.is_ascii_digit() && digits.len() >= 2 && digits[1].is_ascii_digit() {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// Port of `to_anthropic` (`src/freehand/runtime/providers.py:1625`).
pub fn to_anthropic(items: Value) -> Result<Vec<Value>, String> {
    let mut out: Vec<Value> = Vec::new();
    let mut id_map: Map<String, Value> = Map::new();

    fn push(out: &mut Vec<Value>, role: &str, blocks: Vec<Value>) -> Result<(), String> {
        if blocks.is_empty() {
            return Ok(());
        }
        if role == "assistant"
            && let Some(last) = out.last_mut()
            && last.get("role").and_then(Value::as_str) == Some("assistant")
        {
            let content = last
                .get_mut("content")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| "TypeError: 'str' object is not iterable".to_string())?;
            content.extend(blocks);
            return Ok(());
        }
        out.push(json!({"role": role, "content": blocks}));
        Ok(())
    }

    for it in iterate_strict(&items)? {
        let Value::Object(o) = &it else {
            return Err(format!(
                "AttributeError: '{}' object has no attribute 'get'",
                type_name(&it)
            ));
        };
        let t = o.get("type").and_then(Value::as_str);
        let role = o.get("role").and_then(Value::as_str).unwrap_or("");
        match t {
            Some("function_call") => {
                let input = parse_json_arg(o.get("arguments").unwrap_or(&Value::Null))?;
                let input = if input.is_object() { input } else { json!({}) };
                push(
                    &mut out,
                    "assistant",
                    vec![json!({
                        "type": "tool_use",
                        "id": anthropic_id(o.get("call_id").unwrap_or(&Value::Null), &mut id_map),
                        "name": o.get("name").cloned().unwrap_or(Value::Null),
                        "input": input
                    })],
                )?;
            }
            Some("function_call_output") => {
                let raw = o.get("output").cloned().unwrap_or(Value::Null);
                let content = match &raw {
                    Value::String(s) => Value::String(s.clone()),
                    other => {
                        let parts = anthropic_parts(other)?;
                        if parts.is_empty() {
                            Value::String(String::new())
                        } else {
                            Value::Array(parts)
                        }
                    }
                };
                push(
                    &mut out,
                    "user",
                    vec![json!({
                        "type": "tool_result",
                        "tool_use_id": anthropic_id(o.get("call_id").unwrap_or(&Value::Null), &mut id_map),
                        "content": content
                    })],
                )?;
            }
            Some("reasoning") => {}
            _ if role == "developer" || role == "system" => {
                out.push(json!({
                    "role": role,
                    "content": plain(o.get("content").unwrap_or(&Value::Null))?
                }));
            }
            _ if role == "user" || role == "assistant" => {
                let blocks = anthropic_parts(o.get("content").unwrap_or(&Value::Null))?;
                push(&mut out, role, blocks)?;
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Port of `to_responses` (`src/freehand/runtime/providers.py:1681`).
pub fn to_responses(items: Value) -> Result<Vec<Value>, String> {
    let mut out: Vec<Value> = Vec::new();
    for it in iterate_strict(&items)? {
        let Value::Object(o) = &it else {
            return Err(format!(
                "AttributeError: '{}' object has no attribute 'get'",
                type_name(&it)
            ));
        };
        let role = o.get("role").and_then(Value::as_str);
        let content = o.get("content").cloned().unwrap_or(Value::Null);
        if role == Some("system") {
            out.push(json!({
                "type": "message",
                "role": "developer",
                "content": [{"type": "input_text", "text": plain(&content)?}]
            }));
            continue;
        }
        let blocks: Vec<Value> = if let Value::String(s) = &content {
            vec![json!({"type": "text", "text": s})]
        } else {
            iterate_or_empty(&content)?
                .into_iter()
                .filter(|b| b.is_object())
                .collect()
        };
        match role {
            Some("assistant") => {
                let mut texts: Vec<Value> = Vec::new();
                for b in blocks {
                    // INFALLIBLE: `blocks` holds only objects, filtered above.
                    let bo = b.as_object().expect("filtered to objects");
                    match bo.get("type").and_then(Value::as_str) {
                        Some("text") if truthy(bo.get("text").unwrap_or(&Value::Null)) => {
                            texts.push(json!({
                                "type": "output_text",
                                "text": bo.get("text").cloned().unwrap_or(Value::Null)
                            }));
                        }
                        Some("tool_use") => {
                            if !texts.is_empty() {
                                out.push(json!({"type": "message", "role": "assistant", "content": texts}));
                                texts = Vec::new();
                            }
                            let input = bo.get("input").cloned().unwrap_or(Value::Null);
                            let input = if truthy(&input) { input } else { json!({}) };
                            out.push(json!({
                                "type": "function_call",
                                "call_id": bo.get("id").cloned().unwrap_or(Value::Null),
                                "name": bo.get("name").cloned().unwrap_or(Value::Null),
                                "arguments": py_json_dumps(&input)
                            }));
                        }
                        _ => {}
                    }
                }
                if !texts.is_empty() {
                    out.push(json!({"type": "message", "role": "assistant", "content": texts}));
                }
            }
            Some("user") => {
                let mut parts: Vec<Value> = Vec::new();
                for b in blocks {
                    // INFALLIBLE: `blocks` holds only objects, filtered above.
                    let bo = b.as_object().expect("filtered to objects");
                    if bo.get("type").and_then(Value::as_str) == Some("tool_result") {
                        let rc = bo.get("content").cloned().unwrap_or(Value::Null);
                        let sub = if rc.is_array() {
                            responses_parts(&rc)?
                        } else {
                            Vec::new()
                        };
                        let text = if let Value::String(s) = &rc {
                            s.clone()
                        } else if rc.is_array() {
                            plain(&rc)?
                        } else {
                            py_str(&rc)
                        };
                        out.push(json!({
                            "type": "function_call_output",
                            "call_id": bo.get("tool_use_id").cloned().unwrap_or(Value::Null),
                            "output": text
                        }));
                        let images: Vec<Value> = sub
                            .iter()
                            .filter(|p| {
                                p.get("type").and_then(Value::as_str) == Some("input_image")
                            })
                            .cloned()
                            .collect();
                        if !images.is_empty() {
                            out.push(json!({"type": "message", "role": "user", "content": images}));
                        }
                    } else {
                        parts.extend(responses_parts(&Value::Array(vec![b.clone()]))?);
                    }
                }
                if !parts.is_empty() {
                    out.push(json!({"type": "message", "role": "user", "content": parts}));
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Port of `responses_to_chat` (`src/freehand/runtime/providers.py:1722`).
pub fn responses_to_chat(items: Value) -> Result<Vec<Value>, String> {
    fn chat_note(text: String) -> Value {
        json!({"role": "user", "content": text})
    }
    fn chat_user(parts: Vec<Value>) -> Result<Value, String> {
        let all_text = parts
            .iter()
            .all(|p| p.get("type").and_then(Value::as_str) == Some("input_text"));
        if all_text {
            let mut joined = String::new();
            for (i, p) in parts.iter().enumerate() {
                let text = p
                    .get("text")
                    .cloned()
                    .unwrap_or(Value::String(String::new()));
                match &text {
                    Value::String(s) => joined.push_str(s),
                    other => {
                        return Err(format!(
                            "TypeError: sequence item {i}: expected str instance, {} found",
                            type_name(other)
                        ));
                    }
                }
            }
            return Ok(json!({"role": "user", "content": joined}));
        }
        let mut content = Vec::new();
        for p in parts {
            if p.get("type").and_then(Value::as_str) == Some("input_image") {
                content
                    .push(json!({"type": "image_url", "image_url": {"url": p.get("image_url")}}));
            } else {
                content.push(json!({"type": "text", "text": p.get("text").unwrap_or(&Value::String(String::new()))}));
            }
        }
        Ok(json!({"role": "user", "content": content}))
    }

    let mut out: Vec<Value> = Vec::new();
    for it in iterate_strict(&items)? {
        let Value::Object(o) = &it else {
            return Err(format!(
                "AttributeError: '{}' object has no attribute 'get'",
                type_name(&it)
            ));
        };
        let t = o.get("type").and_then(Value::as_str);
        let role = o.get("role").and_then(Value::as_str).unwrap_or("");
        if t == Some("reasoning") {
            continue;
        }
        if t == Some("function_call") {
            let call = json!({
                "id": o.get("call_id"),
                "type": "function",
                "function": {
                    "name": o.get("name").and_then(Value::as_str).unwrap_or(""),
                    "arguments": if truthy(o.get("arguments").unwrap_or(&Value::Null)) {
                        o.get("arguments").cloned().unwrap_or(Value::Null)
                    } else {
                        Value::String("{}".into())
                    }
                }
            });
            if let Some(last) = out.last_mut()
                && last.get("role").and_then(Value::as_str) == Some("assistant")
            {
                if let Some(map) = last.as_object_mut() {
                    let slot = map
                        .entry("tool_calls")
                        .or_insert_with(|| Value::Array(Vec::new()));
                    if let Some(calls) = slot.as_array_mut() {
                        calls.push(call);
                    }
                }
                continue;
            }
            out.push(json!({"role": "assistant", "content": "", "tool_calls": [call]}));
        } else if t == Some("function_call_output") {
            let raw = o.get("output").cloned().unwrap_or(Value::Null);
            let content = match &raw {
                Value::String(s) => Value::String(s.clone()),
                other => Value::String(plain(other)?),
            };
            out.push(json!({
                "role": "tool",
                "tool_call_id": o.get("call_id"),
                "content": content
            }));
        } else if role == "developer" || role == "system" {
            out.push(chat_note(plain(o.get("content").unwrap_or(&Value::Null))?));
        } else if role == "user" {
            let c = o.get("content").cloned().unwrap_or(Value::Null);
            if c.is_string() {
                out.push(json!({"role": "user", "content": c}));
            } else {
                out.push(chat_user(responses_parts(&if truthy(&c) {
                    c
                } else {
                    json!([])
                })?)?);
            }
        } else if role == "assistant" {
            let text = plain(o.get("content").unwrap_or(&Value::Null))?;
            if !text.is_empty() {
                let merge = out.last().is_some_and(|last| {
                    last.get("role").and_then(Value::as_str) == Some("assistant")
                        && last.get("tool_calls").is_none()
                });
                if merge {
                    // INFALLIBLE: `merge` is only true when `out` ends with an assistant message.
                    let last = out.last_mut().expect("checked");
                    let base = match last.get("content").cloned().unwrap_or(Value::Null) {
                        Value::String(s) => s,
                        Value::Null => String::new(),
                        other => {
                            return Err(format!(
                                "TypeError: can only concatenate str (not \"{}\") to str",
                                type_name(&other)
                            ));
                        }
                    };
                    last["content"] = Value::String(base + &text);
                } else {
                    out.push(json!({"role": "assistant", "content": text}));
                }
            }
        }
    }
    Ok(out)
}

/// Port of `chat_to_responses` (`src/freehand/runtime/providers.py:1756`).
pub fn chat_to_responses(items: Value) -> Result<Vec<Value>, String> {
    let mut out: Vec<Value> = Vec::new();
    for it in iterate_strict(&items)? {
        let Value::Object(o) = &it else {
            return Err(format!(
                "AttributeError: '{}' object has no attribute 'get'",
                type_name(&it)
            ));
        };
        let role = o.get("role").and_then(Value::as_str).unwrap_or("");
        let c = o.get("content").cloned().unwrap_or(Value::Null);
        if role == "system" || role == "developer" {
            out.push(json!({
                "type": "message",
                "role": "developer",
                "content": [{"type": "input_text", "text": plain(&c)?}]
            }));
        } else if role == "user" {
            let parts: Vec<Value> = if c.is_string() {
                vec![json!({"type": "input_text", "text": c})]
            } else {
                responses_parts(&if truthy(&c) { c } else { json!([]) })?
            };
            if !parts.is_empty() {
                out.push(json!({"type": "message", "role": "user", "content": parts}));
            }
        } else if role == "assistant" {
            let text = plain(&c)?;
            if !text.is_empty() {
                out.push(json!({
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": text}]
                }));
            }
            let tool_calls = o.get("tool_calls").cloned().unwrap_or(Value::Null);
            for tc in iterate_or_empty(&tool_calls)? {
                let Value::Object(tc) = tc else {
                    return Err(format!(
                        "AttributeError: '{}' object has no attribute 'get'",
                        type_name(&tc)
                    ));
                };
                let f = tc.get("function").cloned().unwrap_or(Value::Null);
                let f = match f {
                    Value::Object(map) => map,
                    other if !truthy(&other) => Map::new(),
                    other => {
                        return Err(format!(
                            "AttributeError: '{}' object has no attribute 'get'",
                            type_name(&other)
                        ));
                    }
                };
                let arguments = match f.get("arguments") {
                    Some(v) if truthy(v) => v.clone(),
                    _ => Value::String("{}".into()),
                };
                out.push(json!({
                    "type": "function_call",
                    "call_id": tc.get("id"),
                    "name": f.get("name"),
                    "arguments": arguments
                }));
            }
        } else if role == "tool" {
            let output = match &c {
                Value::String(s) => Value::String(s.clone()),
                other => Value::String(plain(other)?),
            };
            out.push(json!({
                "type": "function_call_output",
                "call_id": o.get("tool_call_id"),
                "output": output
            }));
        }
    }
    Ok(out)
}

/// Port of `convert` (`src/freehand/runtime/providers.py:1781`).
pub fn convert(items: Value, src: String, dst: String) -> Result<Option<Value>, String> {
    const PROVIDERS: [&str; 4] = ["openai-responses", "anthropic", "openai-chat", "copilot"];
    if src == dst && PROVIDERS.contains(&src.as_str()) {
        return Ok(Some(items));
    }
    let to_responses_of = match src.as_str() {
        "openai-responses" => Some(0),
        "anthropic" => Some(1),
        "openai-chat" | "copilot" => Some(2),
        _ => None,
    };
    let from_responses_of = match dst.as_str() {
        "openai-responses" => Some(0),
        "anthropic" => Some(1),
        "openai-chat" | "copilot" => Some(2),
        _ => None,
    };
    let (Some(to), Some(from)) = (to_responses_of, from_responses_of) else {
        return Ok(None);
    };
    let mid = match to {
        0 => items,
        1 => Value::Array(to_responses(items)?),
        _ => Value::Array(chat_to_responses(items)?),
    };
    let out = match from {
        0 => mid,
        1 => Value::Array(to_anthropic(mid)?),
        _ => Value::Array(responses_to_chat(mid)?),
    };
    Ok(Some(out))
}
