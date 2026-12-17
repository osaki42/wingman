//! Try the live conversation for real with recorded speech and a pretend computer (no real screen).
//! cargo run --example live_probe -- one.wav two.wav   (16 kHz mono 16-bit)
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use serde_json::json;
use wingman_brain::live::{LiveBrain, LiveOut, LiveSpec, URL, Wire, WireEvent};
use wingman_brain::{PiEvent, SidecarEvent};
use wingman_core::contract::Reply;
use wingman_hands::ws::{Event, Socket};

struct Line(Socket);
impl Wire for Line { fn send(&self, t: &str) { self.0.send(t) } }

fn main() {
    let (tx, rx) = mpsc::channel();
    let spec = LiveSpec { key: wingman_mouth::gemini::load_api_key(), voice: "Sulafat".into(),
        fresh_session_after: Duration::from_secs(600), max_tool_calls: 20, max_request: Duration::from_secs(60) };
    assert!(spec.key.is_some(), "no Gemini key");
    let hands = Arc::new(|r: wingman_core::contract::Request| {
        println!("    hands: {} {}", r.cmd, r.args);
        let screen = json!({"app": "Google Chrome", "window": "Untitled spreadsheet - Google Sheets", "screen": {"w": 1512, "h": 982},
            "elements": [{"ref": "e1", "role": "text field", "label": "Name Box", "value": "A1", "x": 60, "y": 180, "w": 90, "h": 24}]});
        Reply::ok(r.id.clone(), if r.cmd == "act" {
            let n = r.args["steps"].as_array().map_or(0, Vec::len);
            json!({"done": n, "steps": vec![json!({"detail": "done"}); n], "after": screen})
        } else { screen })
    });
    let live = LiveBrain::start(spec, hands, Arc::new(|key, tell| {
        Some(Box::new(Line(Socket::open(URL, key, Box::new(move |ev| tell(match ev {
            Event::Message(m) => WireEvent::Message(m), Event::Closed(w) => WireEvent::Closed(w) })))?)) as Box<dyn Wire>)
    }), tx);
    for path in std::env::args().skip(1) {
        let bytes = std::fs::read(&path).unwrap();
        let at = bytes.windows(4).position(|w| w == b"data").unwrap() + 8;
        let pcm: Vec<i16> = bytes[at..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        println!("{path} ({:.1} s)", pcm.len() as f32 / 16000.0);
        live.talk();
        for c in pcm.chunks(1600) { live.audio(c.to_vec()); std::thread::sleep(Duration::from_millis(100)); }
        live.end();
        let (t, mut voice, mut words, mut heard, mut samples) = (Instant::now(), None, None, String::new(), 0);
        let mut says = String::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(40)) {
                Ok(SidecarEvent::Live(LiveOut::Audio(a))) => { samples += a.len(); voice.get_or_insert(t.elapsed()); }
                Ok(SidecarEvent::Live(LiveOut::Says(s))) => { words.get_or_insert(t.elapsed()); says += &s; }
                Ok(SidecarEvent::Live(LiveOut::Heard(s))) => heard += &s,
                Ok(SidecarEvent::Pi(PiEvent::ToolStart { name, .. })) => println!("    {name} at {:?}", t.elapsed()),
                Ok(SidecarEvent::Pi(PiEvent::AgentSettled { .. })) => break,
                Ok(SidecarEvent::Error(e)) => { println!("    ERROR {e}"); break }
                Ok(_) => {}
                Err(_) => { println!("    nothing for 40 s"); break }
            }
        }
        println!("    heard: {heard}\n    said: {says}\n    voice {voice:?}, words {words:?}, {:.1} s of sound, done {:?}", samples as f32 / 24000.0, t.elapsed());
    }
}
