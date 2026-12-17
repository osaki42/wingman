use std::path::{Path, PathBuf};
use wingman_brain::protocol::{LineSplitter, PiEvent, TextAccumulator, friendly_error, parse_line};

fn fixture(name: &str) -> String {
    let p: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

fn parse_fixture(name: &str) -> Vec<PiEvent> {
    let mut splitter = LineSplitter::new();
    splitter.feed(fixture(name).as_bytes()).iter().filter_map(|l| parse_line(l)).collect()
}

#[test]
fn full_run_fixture_streams_deltas_and_accumulates_final_text() {
    let events = parse_fixture("run.jsonl");
    assert_eq!(events[0], PiEvent::AgentStart);
    assert!(events.iter().any(|e| matches!(e, PiEvent::ToolStart { name, .. } if name == "mac_see")));
    assert!(events.iter().any(|e| e == &PiEvent::ToolEnd { name: "mac_see".into(), is_error: false }));
    let deltas: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            PiEvent::TextDelta { delta } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, vec!["Let me look. ", "Hello", ", ", "world."]);
    assert_eq!(events.last(), Some(&PiEvent::AgentSettled { aborted: false }));

    // Tasks in Pi messages with usage tokens.
    let msgs: Vec<&PiEvent> = events.iter().filter(|e| matches!(e, PiEvent::AssistantMessage { .. })).collect();
    assert_eq!(msgs.len(), 2);
    match msgs[0] {
        PiEvent::AssistantMessage { text, has_tool_call, stop_reason, tokens, .. } => {
            assert_eq!(text, "Let me look.");
            assert!(has_tool_call);
            assert_eq!(stop_reason.as_deref(), Some("toolUse"));
            assert_eq!(*tokens, 120);
        }
        _ => unreachable!(),
    }
    match msgs[1] {
        PiEvent::AssistantMessage { text, has_tool_call, stop_reason, tokens, .. } => {
            assert_eq!(text, "Hello, world.");
            assert!(!has_tool_call);
            assert_eq!(stop_reason.as_deref(), Some("stop"));
            assert_eq!(*tokens, 204);
        }
        _ => unreachable!(),
    }

    // Accumulator: tool-call message clears, deltas rebuild, message_end confirms.
    let mut acc = TextAccumulator::new();
    for e in &events {
        acc.apply(e);
    }
    assert_eq!(acc.text(), "Hello, world.");
}

#[test]
fn aborted_run_keeps_partial_text_and_reports_aborted() {
    let events = parse_fixture("aborted.jsonl");
    assert_eq!(events, vec![
        PiEvent::AgentStart,
        PiEvent::TextDelta { delta: "Partial".into() },
        PiEvent::AgentSettled { aborted: true },
    ]);
    let mut acc = TextAccumulator::new();
    for e in &events {
        acc.apply(e);
    }
    assert_eq!(acc.text(), "Partial");
}

#[test]
fn response_models_levels_and_errors() {
    let events = parse_fixture("rpc.jsonl");
    assert_eq!(events.len(), 6);
    assert_eq!(events[0], PiEvent::Response { id: Some("w1".into()), command: "get_state".into(), success: true, error: None });
    match &events[1] {
        PiEvent::Models { id, models } => {
            assert_eq!(id.as_deref(), Some("w2"));
            assert_eq!(models.len(), 2);
            assert_eq!(models[0].provider, "opencode-go");
            assert_eq!(models[0].id, "deepseek-v4.1-flash");
            assert_eq!(models[0].key(), "opencode-go/deepseek-v4.1-flash");
            assert!(!models[0].images, "input:[text] means no images");
            assert_eq!(models[1].name, "gpt-6.1-terra");
            assert!(models[1].images);
        }
        other => panic!("expected models, got {other:?}"),
    }
    match &events[2] {
        PiEvent::Levels { id, levels } => {
            assert_eq!(id.as_deref(), Some("w3"));
            assert_eq!(levels, &vec!["off", "minimal", "low", "medium", "high"]);
        }
        other => panic!("expected levels, got {other:?}"),
    }
    assert_eq!(
        events[3],
        PiEvent::Response { id: Some("w4".into()), command: "set_model".into(), success: false, error: Some("Model not found: invalid/model".into()) }
    );
    assert_eq!(events[4], PiEvent::Response { id: Some("w5".into()), command: "set_model".into(), success: true, error: None });
    assert_eq!(
        events[5],
        PiEvent::Response { id: None, command: "parse".into(), success: false, error: Some("Failed to parse command: Unexpected token".into()) }
    );
}

#[test]
fn extension_dialog_retry_unknown_and_plain_message() {
    let events = parse_fixture("ui_retry.jsonl");
    assert_eq!(events[0], PiEvent::ExtensionDialog { id: "ui1".into(), method: "confirm".into() });
    assert_eq!(events[1], PiEvent::Other, "notify is not a dialog");
    assert_eq!(events[2], PiEvent::Retry { message: "529 overloaded".into() });
    assert_eq!(events[3], PiEvent::Other);
    match &events[4] {
        PiEvent::AssistantMessage { text, has_tool_call, stop_reason, error_message, tokens } => {
            assert_eq!(text, "Just text.");
            assert!(!has_tool_call);
            assert_eq!(stop_reason.as_deref(), Some("error"));
            assert_eq!(error_message.as_deref(), Some("boom"));
            assert_eq!(*tokens, 15, "falls back to input + output");
        }
        other => panic!("expected assistant message, got {other:?}"),
    }
}

#[test]
fn non_json_and_typeless_lines_are_ignored() {
    assert_eq!(parse_line("not json"), None);
    assert_eq!(parse_line("[]"), None);
    assert_eq!(parse_line(r#"{"foo":1}"#), None);
    assert_eq!(parse_line(""), None);
    assert_eq!(parse_line(r#"{"type":"unknown_event"}"#), Some(PiEvent::Other));
}

#[test]
fn splitter_handles_streamed_chunks_and_crlf() {
    let mut s = LineSplitter::new();
    let data = fixture("aborted.jsonl");
    let mut out = Vec::new();
    // Feed in awkward 7-byte chunks.
    for chunk in data.as_bytes().chunks(7) {
        out.extend(s.feed(chunk));
    }
    assert_eq!(out.len(), 3);
    assert!(out[2].contains("agent_settled"));

    let mut s = LineSplitter::new();
    assert_eq!(s.feed(b"{\"a\":1}\r\n{\"b\":2}\n"), vec!["{\"a\":1}", "{\"b\":2}"]);
    // U+2028 inside a JSON string is not a line break.
    let mut s = LineSplitter::new();
    assert_eq!(s.feed("{\"d\":\"x\u{2028}y\"}\n".as_bytes()), vec!["{\"d\":\"x\u{2028}y\"}"]);
}

#[test]
fn friendly_errors_are_plain_sentences() {
    assert!(friendly_error(Some("401 Unauthorized")).contains("isn't signed in"));
    assert!(friendly_error(Some("429 rate limit")).contains("busy"));
    assert!(friendly_error(Some("fetch failed")).contains("Can't reach"));
    assert!(friendly_error(None).contains("Something went wrong"));
}
