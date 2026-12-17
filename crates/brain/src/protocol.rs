//! Pi RPC protocol: JSONL framing, event parsing and stream accumulation.
//!
//! Wire shapes follow `@earendil-works/pi-coding-agent` RPC mode (see docs/rpc.md,
//! docs/json.md) and the Swift reference `PiProtocol.swift`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A model Pi can use, filled from `get_available_models`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChoice {
    pub provider: String,
    pub id: String,
    pub name: String,
    /// false = text only: never send screenshots to this model.
    pub images: bool,
}

impl ModelChoice {
    pub fn key(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }

    /// Parse `"provider/id"`. Missing slash is not a valid key.
    pub fn parse_key(key: &str) -> Option<Self> {
        let (provider, id) = key.split_once('/')?;
        if provider.is_empty() || id.is_empty() {
            return None;
        }
        Some(Self {
            provider: provider.to_string(),
            id: id.to_string(),
            name: id.to_string(),
            images: true,
        })
    }

    pub fn parse_config(key: &str) -> Self {
        Self::parse_key(key).unwrap_or_else(Self::default)
    }

    pub fn fallback() -> Vec<Self> {
        vec![
            Self::default(),
            Self { provider: "openai-codex".into(), id: "gpt-6.1-terra".into(), name: "gpt-6.1-terra".into(), images: true },
            Self { provider: "openai-codex".into(), id: "gpt-6-luna".into(), name: "gpt-6-luna".into(), images: true },
        ]
    }
}

impl Default for ModelChoice {
    fn default() -> Self {
        Self {
            provider: "opencode-go".into(),
            id: "deepseek-v4.1-flash".into(),
            name: "deepseek-v4.1-flash".into(),
            images: false,
        }
    }
}

/// The Pi events the app cares about. Everything else becomes [`PiEvent::Other`].
#[derive(Debug, Clone, PartialEq)]
pub enum PiEvent {
    AgentStart,
    AgentSettled { aborted: bool },
    /// `detail` is the command, file or step list, for showing what is going on.
    ToolStart { name: String, detail: String },
    ToolEnd { name: String, is_error: bool },
    /// One streamed text piece from `message_update` (`text_delta`).
    TextDelta { delta: String },
    /// A finished assistant message; `text` is its plain text.
    AssistantMessage {
        text: String,
        has_tool_call: bool,
        stop_reason: Option<String>,
        error_message: Option<String>,
        tokens: u64,
    },
    Models { id: Option<String>, models: Vec<ModelChoice> },
    Levels { id: Option<String>, levels: Vec<String> },
    Response { id: Option<String>, command: String, success: bool, error: Option<String> },
    ExtensionDialog { id: String, method: String },
    Retry { message: String },
    Other,
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

pub(crate) fn tool_detail(args: &Value) -> String {
    if let Some(s) = ["command", "path", "file_path", "app"].iter().find_map(|k| str_of(args, k)) {
        return s;
    }
    let step = args.get("steps").and_then(Value::as_array).and_then(|s| s.first());
    step.and_then(|s| str_of(s, "app").or_else(|| str_of(s, "url")).or_else(|| str_of(s, "do"))).unwrap_or_default()
}

/// Parse one JSON line into a [`PiEvent`]. Returns `None` for non-JSON lines or
/// JSON without a string `type`.
pub fn parse_line(line: &str) -> Option<PiEvent> {
    let v: Value = serde_json::from_str(line).ok()?;
    let ty = v.get("type")?.as_str()?;
    Some(match ty {
        "agent_start" => PiEvent::AgentStart,
        "agent_settled" => PiEvent::AgentSettled { aborted: v.get("aborted").and_then(Value::as_bool).unwrap_or(false) },
        "tool_execution_start" => PiEvent::ToolStart {
            name: str_of(&v, "toolName").unwrap_or_default(),
            detail: v.get("args").map(tool_detail).unwrap_or_default(),
        },
        "tool_execution_end" => PiEvent::ToolEnd {
            name: str_of(&v, "toolName").unwrap_or_default(),
            is_error: v.get("isError").and_then(Value::as_bool).unwrap_or(false),
        },
        "message_update" => parse_message_update(&v),
        "message_end" => parse_message_end(&v),
        "response" => parse_response(&v),
        "extension_ui_request" => {
            let method = str_of(&v, "method").unwrap_or_default();
            match (str_of(&v, "id"), method.as_str()) {
                (Some(id), "select" | "confirm" | "input" | "editor") => PiEvent::ExtensionDialog { id, method },
                _ => PiEvent::Other,
            }
        }
        "auto_retry_start" => PiEvent::Retry { message: str_of(&v, "errorMessage").unwrap_or_default() },
        _ => PiEvent::Other,
    })
}

fn parse_message_update(v: &Value) -> PiEvent {
    let Some(ev) = v.get("assistantMessageEvent") else { return PiEvent::Other };
    if ev.get("type").and_then(Value::as_str) != Some("text_delta") {
        return PiEvent::Other;
    }
    match ev.get("delta").and_then(Value::as_str) {
        Some(delta) if !delta.is_empty() => PiEvent::TextDelta { delta: delta.to_string() },
        _ => PiEvent::Other,
    }
}

fn parse_message_end(v: &Value) -> PiEvent {
    let Some(msg) = v.get("message") else { return PiEvent::Other };
    if msg.get("role").and_then(Value::as_str) != Some("assistant") {
        return PiEvent::Other;
    }
    let mut text = String::new();
    let mut has_tool_call = false;
    match msg.get("content") {
        Some(Value::String(s)) => text = s.clone(),
        Some(Value::Array(blocks)) => {
            for b in blocks {
                match b.get("type").and_then(Value::as_str) {
                    Some("text") => text.push_str(b.get("text").and_then(Value::as_str).unwrap_or("")),
                    Some("toolCall") => has_tool_call = true,
                    _ => {}
                }
            }
        }
        _ => {}
    }
    PiEvent::AssistantMessage {
        text: text.trim().to_string(),
        has_tool_call,
        stop_reason: str_of(msg, "stopReason"),
        error_message: str_of(msg, "errorMessage"),
        tokens: token_count(msg.get("usage")),
    }
}

fn parse_response(v: &Value) -> PiEvent {
    let id = str_of(v, "id");
    let command = str_of(v, "command").unwrap_or_default();
    let success = v.get("success").and_then(Value::as_bool).unwrap_or(false);
    if success {
        if let Some(data) = v.get("data") {
            if command == "get_available_models" {
                if let Some(arr) = data.get("models").and_then(Value::as_array) {
                    let models = arr.iter().filter_map(parse_model).collect();
                    return PiEvent::Models { id, models };
                }
            }
            if command == "get_available_thinking_levels" {
                if let Some(arr) = data.get("levels").and_then(Value::as_array) {
                    let levels = arr.iter().filter_map(|l| l.as_str().map(str::to_string)).collect();
                    return PiEvent::Levels { id, levels };
                }
            }
        }
    }
    PiEvent::Response { id, command, success, error: str_of(v, "error") }
}

fn parse_model(m: &Value) -> Option<ModelChoice> {
    let provider = m.get("provider")?.as_str()?.to_string();
    let id = m.get("id")?.as_str()?.to_string();
    let name = str_of(m, "name").unwrap_or_else(|| id.clone());
    let images = match m.get("input").and_then(Value::as_array) {
        Some(input) => input.iter().any(|i| i.as_str() == Some("image")),
        None => true,
    };
    Some(ModelChoice { provider, id, name, images })
}

pub fn token_count(usage: Option<&Value>) -> u64 {
    let Some(u) = usage else { return 0 };
    if let Some(t) = u.get("totalTokens").and_then(Value::as_u64) {
        if t > 0 {
            return t;
        }
    }
    u.get("input").and_then(Value::as_u64).unwrap_or(0) + u.get("output").and_then(Value::as_u64).unwrap_or(0)
}

/// Accumulates streamed text for the current assistant message.
///
/// `message_update` text deltas append; `agent_start` clears; the authoritative
/// `message_end` replaces the accumulated text (and clears it after a tool-call
/// message, so the next message starts fresh).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TextAccumulator {
    text: String,
}

impl TextAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn apply(&mut self, ev: &PiEvent) {
        match ev {
            PiEvent::AgentStart => self.text.clear(),
            PiEvent::TextDelta { delta } => self.text.push_str(delta),
            PiEvent::AssistantMessage { text, has_tool_call, .. } => {
                if *has_tool_call {
                    self.text.clear();
                } else if !text.is_empty() {
                    self.text = text.clone();
                }
            }
            _ => {}
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn take(&mut self) -> String {
        std::mem::take(&mut self.text)
    }
}

/// Splits a byte stream into lines on LF only (never U+2028/2029, which are
/// valid inside JSON strings). Strips one optional trailing CR; skips empty lines.
#[derive(Debug, Default)]
pub struct LineSplitter {
    buf: Vec<u8>,
}

impl LineSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(nl) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line = &self.buf[..nl];
            if line.last() == Some(&b'\r') {
                line = &line[..line.len() - 1];
            }
            if !line.is_empty() {
                out.push(String::from_utf8_lossy(line).into_owned());
            }
            self.buf.drain(..=nl);
        }
        out
    }
}

/// Encode one command as a single LF-terminated JSON line.
pub fn command_line(fields: &Value) -> String {
    let mut s = serde_json::to_string(fields).unwrap_or_else(|_| "{}".into());
    s.push('\n');
    s
}

/// Turn raw failures into one plain sentence the person can act on.
pub fn friendly_error(raw: Option<&str>) -> String {
    let r = raw.unwrap_or("").trim();
    let l = r.to_lowercase();
    if r.is_empty() {
        return "Something went wrong talking to Pi.".into();
    }
    if l.contains("401") || l.contains("unauthorized") || l.contains("not logged in") || l.contains("no api key") || l.contains("auth") {
        return "Pi isn't signed in to this model. Sign in with Pi in Terminal, then try again.".into();
    }
    if l.contains("429") || l.contains("rate limit") {
        return "The model is busy right now. Try again in a moment.".into();
    }
    if l.contains("network") || l.contains("enotfound") || l.contains("fetch failed") || l.contains("offline") {
        return "Can't reach the model. Check your internet and try again.".into();
    }
    r.chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitter_ignores_unicode_line_separators() {
        let mut s = LineSplitter::new();
        let chunk = "{\"delta\":\"a\u{2028}b\"}\r\n{\"t\":1}\n\n".as_bytes();
        let lines = s.feed(chunk);
        assert_eq!(lines, vec!["{\"delta\":\"a\u{2028}b\"}", "{\"t\":1}"]);
    }

    #[test]
    fn splitter_joins_partial_chunks() {
        let mut s = LineSplitter::new();
        assert!(s.feed(b"{\"ty").is_empty());
        assert_eq!(s.feed(b"pe\":\"agent_start\"}\n"), vec!["{\"type\":\"agent_start\"}"]);
    }

    #[test]
    fn model_config_parsing() {
        let m = ModelChoice::parse_config("openai-codex/gpt-6.1-terra");
        assert_eq!(m.provider, "openai-codex");
        assert_eq!(m.id, "gpt-6.1-terra");
        assert_eq!(ModelChoice::parse_config("nonsense"), ModelChoice::default());
    }

    #[test]
    fn friendly_errors() {
        assert!(friendly_error(Some("401 Unauthorized")).contains("isn't signed in"));
        assert!(friendly_error(Some("429 rate limit")).contains("busy"));
        assert!(friendly_error(None).contains("Something went wrong"));
    }
}
