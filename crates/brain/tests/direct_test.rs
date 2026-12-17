//! The direct brain against a local pretend model.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wingman_brain::PiEvent;
use wingman_brain::direct::{DirectBrain, DirectSpec};
use wingman_brain::pi::SidecarEvent;
use wingman_core::contract::Reply;

struct Canned { status: u16, delay: Duration, chunks: Vec<Value> }

fn says(text: &str) -> Canned {
    Canned { status: 200, delay: Duration::ZERO, chunks: vec![json!({"content": text})] }
}
fn calls(name: &str, args: &str) -> Canned {
    Canned { status: 200, delay: Duration::ZERO, chunks: vec![json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": name, "arguments": args}}]})] }
}

/// Serves the answers in order and hands back each request (headers, body).
fn model(answers: Vec<Canned>) -> (String, Receiver<(String, Value)>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/chat", l.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let answers = Arc::new(Mutex::new(answers.into_iter()));
    std::thread::spawn(move || {
        for conn in l.incoming().flatten() {
            let (tx, answers) = (tx.clone(), answers.clone());
            std::thread::spawn(move || {
                let mut r = BufReader::new(conn.try_clone().unwrap());
                let (mut head, mut len) = (String::new(), 0);
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 { return; }
                    if let Some(v) = line.to_lowercase().strip_prefix("content-length:") { len = v.trim().parse().unwrap(); }
                    if line == "\r\n" { break; }
                    head.push_str(&line.to_lowercase());
                }
                let mut body = vec![0; len];
                r.read_exact(&mut body).unwrap();
                let Some(a) = answers.lock().unwrap().next() else { return };
                tx.send((head, serde_json::from_slice(&body).unwrap())).unwrap();
                std::thread::sleep(a.delay);
                let mut out = String::new();
                for c in a.chunks { out.push_str(&format!("data: {}\n\n", json!({"choices": [{"delta": c}]}))); }
                out.push_str("data: [DONE]\n\n");
                let mut w = conn;
                let _ = write!(w, "HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}", a.status, out.len());
            });
        }
    });
    (url, rx)
}

type Ran = Arc<Mutex<Vec<(String, Value)>>>;

fn brain(url: String) -> (DirectBrain, Receiver<SidecarEvent>, Ran) {
    let ran: Ran = Arc::default();
    let log = ran.clone();
    let (tx, rx) = mpsc::channel();
    let spec = DirectSpec {
        url, key: Some("secret".into()), model: "m".into(), images: true, thinking: "off".into(),
        fresh_session_after: Duration::from_secs(600), max_tool_calls: 10, max_request: Duration::from_secs(20),
    };
    let hands = Arc::new(move |r: wingman_core::contract::Request| {
        log.lock().unwrap().push((r.cmd.clone(), r.args.clone()));
        Reply::ok(r.id, json!({"done": 1, "steps": [{"ok": true, "detail": "opened Notes"}]}))
    });
    (DirectBrain::start(spec, hands, tx), rx, ran)
}

/// Events up to and including the end of the run.
fn until_settled(rx: &Receiver<SidecarEvent>) -> Vec<SidecarEvent> {
    let mut out = Vec::new();
    loop {
        let ev = rx.recv_timeout(Duration::from_secs(5)).expect("run should end");
        let end = matches!(ev, SidecarEvent::Pi(PiEvent::AgentSettled { .. }) | SidecarEvent::Error(_));
        out.push(ev);
        if end { return out; }
    }
}

fn reply(evs: &[SidecarEvent]) -> String {
    evs.iter().rev().find_map(|e| match e {
        SidecarEvent::Pi(PiEvent::AssistantMessage { text, .. }) => Some(text.clone()),
        _ => None,
    }).unwrap_or_default()
}

#[test]
fn acts_then_answers_and_remembers() {
    let (url, seen) = model(vec![calls("mac_act", r#"{"steps":[{"do":"open","app":"Notes"}]}"#), says("It's open."), says("Notes.")]);
    let (b, rx, ran) = brain(url);
    assert!(b.submit("open notes"));
    let evs = until_settled(&rx);
    assert_eq!(reply(&evs), "It's open.");
    assert!(evs.contains(&SidecarEvent::Pi(PiEvent::ToolStart { name: "mac_act".into(), detail: "Notes".into() })));
    assert_eq!(ran.lock().unwrap()[0].0, "act");
    assert!(!b.is_busy());

    let (head, first) = seen.recv().unwrap();
    assert!(head.contains("authorization: bearer secret") && head.contains("user-agent: wingman/") && head.contains("x-opencode-session: wingman-"));
    assert_eq!(first["thinking"]["type"], "disabled");
    let second = seen.recv().unwrap().1;
    assert_eq!(second["messages"][3]["tool_call_id"], "c1");
    assert!(second["messages"][3]["content"].as_str().unwrap().contains("opened Notes"));

    b.submit("which app was that");
    until_settled(&rx);
    assert_eq!(seen.recv().unwrap().1["messages"].as_array().unwrap().len(), 6, "earlier turns are kept");
}

#[test]
fn stopping_is_immediate_and_the_next_request_is_clean() {
    let slow = Canned { delay: Duration::from_secs(3), ..says("late") };
    let (url, seen) = model(vec![slow, says("Hello.")]);
    let (b, rx, _) = brain(url);
    b.submit("first");
    seen.recv_timeout(Duration::from_secs(2)).unwrap();
    let t = Instant::now();
    b.abort();
    assert!(!b.is_busy());
    b.submit("second");
    let evs = until_settled(&rx);
    assert!(t.elapsed() < Duration::from_secs(2), "didn't wait for the old answer");
    assert_eq!(reply(&evs), "Hello.");
    assert!(!evs.iter().any(|e| matches!(e, SidecarEvent::Pi(PiEvent::AgentSettled { aborted: true }))), "no stale stop");
}

#[test]
fn a_correction_joins_the_running_request() {
    let slow = Canned { delay: Duration::from_millis(400), ..calls("mac_act", r#"{"steps":[]}"#) };
    let (url, seen) = model(vec![slow, says("Okay, Pages.")]);
    let (b, rx, ran) = brain(url);
    b.submit("open notes");
    seen.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(!b.submit("no, pages"), "a correction, not a new run");
    assert_eq!(reply(&until_settled(&rx)), "Okay, Pages.");
    assert!(ran.lock().unwrap().is_empty(), "the outdated action never ran");
    let msgs = seen.recv().unwrap().1["messages"].clone();
    assert_eq!(msgs.as_array().unwrap().last().unwrap()["content"], "no, pages");
}

#[test]
fn a_refused_key_is_explained() {
    let (url, _seen) = model(vec![Canned { status: 401, ..says("") }]);
    let (b, rx, _) = brain(url);
    b.submit("hi");
    let evs = until_settled(&rx);
    assert!(matches!(evs.last(), Some(SidecarEvent::Error(e)) if e.contains("key wasn't accepted")));
    assert!(!b.is_busy());
}

#[test]
fn pi_is_absent_until_switched_on_and_then_does_the_task() {
    use wingman_brain::pi::PiSpec;
    let has_pi = |body: &Value| body["tools"].to_string().contains("ask_pi");
    let (url, seen) = model(vec![says("No."), calls("ask_pi", r#"{"task":"list my files"}"#), says("All listed.")]);
    let (b, rx, ran) = brain(url);
    b.submit("can you use pi");
    until_settled(&rx);
    assert!(!has_pi(&seen.recv().unwrap().1), "off by default");

    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_pi.mjs");
    b.set_helper(Some(PiSpec::new("node", script, "p", "m", "low")));
    std::thread::sleep(Duration::from_millis(300)); // switched over on the side
    b.submit("list my files");
    assert_eq!(reply(&until_settled(&rx)), "All listed.");
    assert!(has_pi(&seen.recv().unwrap().1));
    let told = seen.recv().unwrap().1["messages"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(told["role"], "tool");
    let text = told["content"].as_str().unwrap();
    assert!(!text.is_empty() && !text.contains("FAILED"), "Pi's answer came back: {text}");
    assert!(ran.lock().unwrap().is_empty(), "Pi's work isn't a screen action");
}
