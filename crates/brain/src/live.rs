//! Live voice: one open connection to Gemini Live. It hears the person directly, answers in its own
//! voice, and works the computer through the same tools and safety checks as the direct brain.
//!
//! Turns are explicit (talk key down and up), so nothing is heard between them.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};
use wingman_core::contract::Request;

use crate::direct::{Hands, system_prompt, trace};
use crate::pi::SidecarEvent;
use crate::protocol::{PiEvent, tool_detail};
use crate::tools::{self, Outcome};

pub const URL: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
pub const MODEL: &str = "gemini-live-1";
/// Google hangs up after 120 s of silence; leave first and pick the conversation up again later.
const IDLE: Duration = Duration::from_secs(90);
/// Longest wait for the model before giving up.
const STALL: Duration = Duration::from_secs(25);

const SILENT_PART: &str = "reply with exactly (silent) and do nothing.";

#[derive(Debug, Clone, PartialEq)]
pub enum LiveOut {
    /// More of what the person is saying.
    Heard(String),
    /// More of what Wingman is saying.
    Says(String),
    /// Its voice, 24 kHz mono.
    Audio(Vec<f32>),
    /// No more sound is coming for this answer.
    SpeechEnd,
}

#[derive(Debug, Clone)]
pub struct LiveSpec {
    pub key: Option<String>,
    pub voice: String,
    pub fresh_session_after: Duration,
    pub max_tool_calls: u32,
    pub max_request: Duration,
}

pub enum WireEvent {
    Message(Vec<u8>),
    Closed(String),
}

/// An open connection. Dropping it hangs up.
pub trait Wire: Send {
    fn send(&self, text: &str);
}

pub type Connect = Arc<dyn Fn(&str, Box<dyn Fn(WireEvent) + Send>) -> Option<Box<dyn Wire>> + Send + Sync>;

enum In {
    Talk,
    Audio(Vec<i16>),
    End,
    Say(String),
    /// Forget what was being said; the app handled it.
    Cancel,
    Wire(u64, WireEvent),
    Frame(u64, String),
    ToolDone { conn: u64, turn: u64, id: String, name: String, out: Outcome },
    Quit,
}

struct Shared {
    spec: Mutex<LiveSpec>,
    busy: AtomicBool,
    /// Goes up on every stop; work from an older epoch is dropped.
    epoch: AtomicU64,
    /// Number of the current request. Talking over one moves it on.
    turn: AtomicU64,
}

pub struct LiveBrain {
    tx: Sender<In>,
    shared: Arc<Shared>,
}

impl LiveBrain {
    pub fn start(spec: LiveSpec, hands: Hands, connect: Connect, events: Sender<SidecarEvent>) -> Self {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared { spec: Mutex::new(spec), busy: AtomicBool::new(false), epoch: AtomicU64::new(0), turn: AtomicU64::new(0) });
        let mut w = Worker {
            shared: shared.clone(), hands, connect, events, tx: tx.clone(), wire: None, conn: 0, ready: false,
            waiting: Vec::new(), handle: None, last_use: Instant::now(), talking: false, generating: false,
            stale: false, turn: None, cancelled: HashSet::new(), epoch: 0, leaving: false, retried: false,
        };
        let _ = std::thread::Builder::new().name("wingman-live".into()).spawn(move || {
            loop {
                match rx.recv_timeout(Duration::from_millis(500)) {
                    Ok(In::Quit) | Err(RecvTimeoutError::Disconnected) => return,
                    Ok(msg) => w.take(msg),
                    Err(RecvTimeoutError::Timeout) => {}
                }
                w.check_clock();
            }
        });
        Self { tx, shared }
    }

    pub fn has_key(&self) -> bool {
        self.shared.spec.lock().unwrap().key.is_some()
    }
    pub fn is_busy(&self) -> bool {
        self.shared.busy.load(Ordering::SeqCst)
    }
    pub fn configure(&self, spec: LiveSpec) {
        *self.shared.spec.lock().unwrap() = spec;
    }
    /// The person started talking.
    pub fn talk(&self) {
        let _ = self.tx.send(In::Talk);
    }
    /// 16 kHz mono.
    pub fn audio(&self, pcm: Vec<i16>) {
        if !pcm.is_empty() {
            let _ = self.tx.send(In::Audio(pcm));
        }
    }
    /// The person finished talking: answer.
    pub fn end(&self) {
        self.shared.busy.store(true, Ordering::SeqCst);
        let _ = self.tx.send(In::End);
    }
    /// A typed request.
    pub fn say(&self, text: &str) {
        self.shared.busy.store(true, Ordering::SeqCst);
        let _ = self.tx.send(In::Say(text.into()));
    }
    /// What was just said needs no answer from the model.
    pub fn cancel(&self) {
        let _ = self.tx.send(In::Cancel);
    }
    /// Drop the current work at once. No settled event follows.
    pub fn abort(&self) {
        self.shared.epoch.fetch_add(1, Ordering::SeqCst);
        self.shared.busy.store(false, Ordering::SeqCst);
        self.cancel();
    }
}

impl Drop for LiveBrain {
    fn drop(&mut self) {
        self.shared.epoch.fetch_add(1, Ordering::SeqCst);
        let _ = self.tx.send(In::Quit);
    }
}

struct Turn {
    started: Instant,
    /// Last sign of life from the model.
    heard: Instant,
    calls: u32,
    pending: usize,
    circles: tools::Circles,
}

struct Worker {
    shared: Arc<Shared>,
    hands: Hands,
    connect: Connect,
    events: Sender<SidecarEvent>,
    tx: Sender<In>,
    wire: Option<Box<dyn Wire>>,
    /// Number of the current connection; anything from an older one is ignored.
    conn: u64,
    ready: bool,
    waiting: Vec<String>,
    /// Lets the next connection carry on this conversation.
    handle: Option<String>,
    last_use: Instant,
    talking: bool,
    generating: bool,
    /// The answer being sent belongs to a request the person talked over.
    stale: bool,
    turn: Option<Turn>,
    cancelled: HashSet<String>,
    epoch: u64,
    leaving: bool,
    retried: bool,
}

impl Worker {
    fn emit(&self, ev: SidecarEvent) {
        if self.shared.epoch.load(Ordering::SeqCst) == self.epoch {
            let _ = self.events.send(ev);
        }
    }

    fn hang_up(&mut self) {
        self.conn += 1;
        self.wire = None;
        self.ready = false;
        self.waiting.clear();
        self.talking = false;
        self.generating = false;
        self.stale = false;
        self.turn = None;
        self.leaving = false;
        self.cancelled.clear();
    }

    fn fail(&mut self, why: &str) {
        self.hang_up();
        self.shared.busy.store(false, Ordering::SeqCst);
        self.emit(SidecarEvent::Error(why.into()));
    }

    fn open(&mut self) -> bool {
        self.epoch = self.shared.epoch.load(Ordering::SeqCst);
        let spec = self.shared.spec.lock().unwrap().clone();
        if self.last_use.elapsed() > spec.fresh_session_after {
            self.handle = None;
        }
        self.last_use = Instant::now();
        if self.leaving && self.turn.is_none() && !self.talking {
            self.hang_up();
        }
        if self.wire.is_some() {
            return true;
        }
        let Some(key) = spec.key.clone() else {
            self.fail("Add your Gemini key in Settings, under Voice.");
            return false;
        };
        self.conn += 1;
        let (conn, tx) = (self.conn, self.tx.clone());
        self.wire = (self.connect)(&key, Box::new(move |ev| { let _ = tx.send(In::Wire(conn, ev)); }));
        let Some(wire) = &self.wire else {
            self.fail("I couldn't reach Gemini. Try that again?");
            return false;
        };
        wire.send(&setup(&spec, self.handle.as_deref()).to_string());
        true
    }

    fn send(&mut self, msg: Value) {
        let text = msg.to_string();
        match &self.wire {
            Some(w) if self.ready => w.send(&text),
            Some(_) => self.waiting.push(text),
            None => {}
        }
    }

    fn begin_turn(&mut self) {
        let now = Instant::now();
        self.last_use = now;
        self.shared.busy.store(true, Ordering::SeqCst);
        self.turn = Some(Turn { started: now, heard: now, calls: 0, pending: 0, circles: tools::Circles::default() });
        self.emit(SidecarEvent::Pi(PiEvent::AgentStart));
    }

    /// Show the model the screen as it is now.
    fn look(&self) {
        let (hands, tx, conn) = (self.hands.clone(), self.tx.clone(), self.conn);
        std::thread::spawn(move || {
            let reply = hands(Request { id: "look".into(), cmd: "see".into(), args: json!({"screenshot": true}) });
            if let Some(data) = reply.result.as_ref().and_then(|r| r["image"]["data"].as_str()).filter(|d| !d.is_empty()) {
                let _ = tx.send(In::Frame(conn, data.into()));
            }
        });
    }

    fn take(&mut self, msg: In) {
        match msg {
            In::Talk => {
                if self.open() {
                    self.retried = false;
                    self.stale = self.generating;
                    self.talking = true;
                    self.turn = None;
                    self.shared.turn.fetch_add(1, Ordering::SeqCst);
                    self.send(json!({"realtimeInput": {"activityStart": {}}}));
                    self.look();
                }
            }
            In::Audio(pcm) if self.talking => {
                let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
                self.send(json!({"realtimeInput": {"audio": {"mimeType": "audio/pcm;rate=16000", "data": B64.encode(bytes)}}}));
            }
            In::End if self.talking => {
                self.talking = false;
                self.send(json!({"realtimeInput": {"activityEnd": {}}}));
                self.begin_turn();
            }
            In::End => {
                // The connection was lost while they talked; the error has been reported.
                self.shared.busy.store(false, Ordering::SeqCst);
            }
            In::Say(text) => {
                if self.open() {
                    self.retried = false;
                    self.stale = self.generating;
                    self.shared.turn.fetch_add(1, Ordering::SeqCst);
                    self.send(json!({"clientContent": {"turns": [{"role": "user", "parts": [{"text": text}]}], "turnComplete": true}}));
                    self.begin_turn();
                }
            }
            In::Cancel => {
                // Speech can't be taken back, so leave; the last handle still has the conversation before it.
                if self.talking || self.turn.is_some() {
                    self.hang_up();
                    self.shared.busy.store(false, Ordering::SeqCst);
                    // Silent after abort(); otherwise it closes a request they had talked over.
                    self.emit(SidecarEvent::Pi(PiEvent::AgentSettled { aborted: true }));
                }
            }
            In::Frame(conn, data) if conn == self.conn => self.picture(&data),
            In::ToolDone { conn, turn, id, name, out } if conn == self.conn => self.tool_done(turn, id, name, out),
            In::Wire(conn, ev) if conn == self.conn => match ev {
                WireEvent::Message(bytes) => {
                    if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                        self.message(&v);
                    }
                }
                WireEvent::Closed(why) => self.closed(&why),
            },
            _ => {}
        }
    }

    fn picture(&mut self, data: &str) {
        self.send(json!({"realtimeInput": {"video": {"mimeType": "image/jpeg", "data": data}}}));
    }

    fn closed(&mut self, why: &str) {
        eprintln!("[wingman] live connection ended: {}", why.chars().take(300).collect::<String>());
        let wanted = self.talking || self.turn.is_some();
        if wanted && !self.ready && self.handle.take().is_some() && !self.retried {
            // The old conversation can't be picked up any more: start a new one with the same words.
            self.retried = true;
            let waiting = std::mem::take(&mut self.waiting);
            self.wire = None;
            if self.open() {
                self.waiting = waiting;
            }
            return;
        }
        if wanted {
            let key = ["API key", "API_KEY", "http 401", "http 403"].iter().any(|s| why.contains(s));
            self.fail(if key { "Gemini didn't accept your key. Check it in Settings, under Voice." } else { "I lost the connection to Gemini. Try that again?" });
        } else {
            self.hang_up();
        }
    }

    fn message(&mut self, v: &Value) {
        if v.get("setupComplete").is_some() {
            self.ready = true;
            for m in std::mem::take(&mut self.waiting) {
                if let Some(w) = &self.wire {
                    w.send(&m);
                }
            }
        }
        if let Some(t) = &mut self.turn {
            t.heard = Instant::now();
        }
        let update = &v["sessionResumptionUpdate"];
        if update["resumable"] == true && let Some(h) = update["newHandle"].as_str().filter(|h| !h.is_empty()) {
            self.handle = Some(h.into());
        }
        if v.get("goAway").is_some() {
            self.leaving = true;
        }
        let u = &v["usageMetadata"];
        if u.is_object() {
            trace("live tokens", &format!("in {} out {}", u["promptTokenCount"], u["responseTokenCount"]));
        }
        let c = &v["serverContent"];
        if let Some(t) = c["inputTranscription"]["text"].as_str().filter(|t| !t.is_empty()) {
            self.emit(SidecarEvent::Live(LiveOut::Heard(t.into())));
        }
        if c.is_object() {
            self.content(c);
        }
        for id in v["toolCallCancellation"]["ids"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            self.cancelled.insert(id.into());
        }
        if let Some(calls) = v["toolCall"]["functionCalls"].as_array() {
            self.tool_calls(calls);
        }
    }

    fn content(&mut self, c: &Value) {
        let over = c["turnComplete"] == true;
        if self.stale {
            if over || c["interrupted"] == true {
                self.stale = false;
                self.generating = false;
            }
            return;
        }
        for part in c["modelTurn"]["parts"].as_array().into_iter().flatten() {
            self.generating = true;
            if let Some(bytes) = part["inlineData"]["data"].as_str().and_then(|d| B64.decode(d).ok()) {
                let pcm = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect();
                self.emit(SidecarEvent::Live(LiveOut::Audio(pcm)));
            }
        }
        if let Some(t) = c["outputTranscription"]["text"].as_str().filter(|t| !t.is_empty()) {
            self.generating = true;
            self.emit(SidecarEvent::Live(LiveOut::Says(t.into())));
        }
        if over {
            self.generating = false;
            self.emit(SidecarEvent::Live(LiveOut::SpeechEnd));
            if self.turn.as_ref().is_some_and(|t| t.pending == 0) {
                self.turn = None;
                self.last_use = Instant::now();
                self.shared.busy.store(self.talking, Ordering::SeqCst);
                self.emit(SidecarEvent::Pi(PiEvent::AgentSettled { aborted: false }));
            }
        }
    }

    fn tool_calls(&mut self, calls: &[Value]) {
        let max = self.shared.spec.lock().unwrap().max_tool_calls;
        if self.stale || self.talking {
            return; // they are already saying something else
        }
        let Some(turn) = &mut self.turn else { return };
        self.generating = true;
        turn.calls += calls.len() as u32;
        if turn.calls > max {
            return self.fail("That was taking too long, so I stopped.");
        }
        turn.pending += calls.len();
        let calls: Vec<(Value, Option<String>)> = calls.iter()
            .map(|c| (c.clone(), turn.circles.note(c["name"].as_str().unwrap_or_default(), &c["args"])))
            .collect();
        let (hands, tx, events, shared) = (self.hands.clone(), self.tx.clone(), self.events.clone(), self.shared.clone());
        let (conn, epoch, turn) = (self.conn, self.epoch, self.shared.turn.load(Ordering::SeqCst));
        std::thread::spawn(move || {
            let current = || shared.epoch.load(Ordering::SeqCst) == epoch;
            for (call, note) in calls {
                let (id, name) = (call["id"].as_str().unwrap_or_default().to_string(), call["name"].as_str().unwrap_or_default().to_string());
                let args = call["args"].clone();
                if !current() {
                    return;
                }
                trace(&name, &args.to_string());
                if shared.turn.load(Ordering::SeqCst) != turn {
                    let out = Outcome { text: "Skipped: the person said something new.".into(), is_error: true, image: None };
                    let _ = tx.send(In::ToolDone { conn, turn, id, name, out });
                    continue;
                }
                let _ = events.send(SidecarEvent::Pi(PiEvent::ToolStart { name: name.clone(), detail: tool_detail(&args) }));
                let mut out = match tools::command(&name, &args, true) {
                    Some((cmd, args)) => tools::outcome(&name, &hands(Request { id: id.clone(), cmd: cmd.into(), args })),
                    None => Outcome { text: format!("FAILED: there is no tool called {name}."), is_error: true, image: None },
                };
                if let Some(note) = note {
                    out.text = format!("{}\n{note}", out.text);
                }
                trace("result", &out.text);
                if !current() {
                    return;
                }
                if out.is_error {
                    eprintln!("[wingman] {name} {}", out.text.chars().take(240).collect::<String>());
                }
                let _ = events.send(SidecarEvent::Pi(PiEvent::ToolEnd { name: name.clone(), is_error: out.is_error }));
                let _ = tx.send(In::ToolDone { conn, turn, id, name, out });
            }
        });
    }

    fn tool_done(&mut self, turn: u64, id: String, name: String, out: Outcome) {
        if let Some(t) = &mut self.turn
            && self.shared.turn.load(Ordering::SeqCst) == turn
        {
            t.pending = t.pending.saturating_sub(1);
            t.heard = Instant::now();
        }
        if self.cancelled.remove(&id) {
            return;
        }
        if let Some(data) = out.image.as_deref().and_then(|u| u.split_once("base64,")).map(|(_, d)| d.to_string()) {
            self.picture(&data);
        }
        self.send(json!({"toolResponse": {"functionResponses": [{"id": id, "name": name, "response": {"result": out.text}}]}}));
    }

    fn check_clock(&mut self) {
        let max = self.shared.spec.lock().unwrap().max_request;
        if let Some(t) = &self.turn {
            if t.started.elapsed() > max {
                self.fail("That was taking too long, so I stopped.");
            } else if t.pending == 0 && !self.talking && t.heard.elapsed() > STALL {
                self.fail("Gemini went quiet. Try that again?");
            }
        } else if !self.talking && self.wire.is_some() && self.last_use.elapsed() > IDLE {
            self.hang_up();
        }
    }
}

fn prompt() -> String {
    format!("{}\nYou hear the person yourself and answer with your own voice. When they start talking you are sent a picture of the screen; \
use it to understand what they mean, but get refs from mac_see before clicking. Keep quiet until the job is done.",
        system_prompt(false).replace(SILENT_PART, "say nothing and do nothing."))
}

/// First message on a connection.
pub fn setup(spec: &LiveSpec, handle: Option<&str>) -> Value {
    let functions: Vec<Value> = tools::definitions(true, false).iter().map(|t| {
        let f = &t["function"];
        let mut out = json!({"name": f["name"], "description": f["description"], "behavior": "BLOCKING"});
        if f["parameters"]["properties"].as_object().is_some_and(|p| !p.is_empty()) {
            out["parameters"] = schema(&f["parameters"]);
        }
        out
    }).collect();
    json!({"setup": {
        "model": format!("models/{MODEL}"),
        "generationConfig": {
            "responseModalities": ["AUDIO"],
            "speechConfig": {"voiceConfig": {"prebuiltVoiceConfig": {"voiceName": spec.voice}}},
        },
        "systemInstruction": {"parts": [{"text": prompt()}]},
        "tools": [{"functionDeclarations": functions}],
        "inputAudioTranscription": {},
        "outputAudioTranscription": {},
        "realtimeInputConfig": {"automaticActivityDetection": {"disabled": true}},
        "contextWindowCompression": {"slidingWindow": {}},
        "sessionResumption": handle.map_or(json!({}), |h| json!({"handle": h})),
    }})
}

/// Our tool schema in Gemini's dialect: type names in capitals, and every field needs a type.
fn schema(v: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for (k, x) in v.as_object().into_iter().flatten() {
        let x = match k.as_str() {
            "type" => x.as_str().unwrap_or_default().to_uppercase().into(),
            "properties" => Value::Object(x.as_object().into_iter().flatten().map(|(n, p)| (n.clone(), schema(p))).collect()),
            "items" => schema(x),
            _ => x.clone(),
        };
        out.insert(k.clone(), x);
    }
    if !out.contains_key("type") {
        out.insert("anyOf".into(), json!([{"type": "ARRAY", "items": {"type": "NUMBER"}}, {"type": "STRING"}]));
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wingman_core::contract::Reply;

    struct Fake(Sender<Value>);
    impl Wire for Fake {
        fn send(&self, text: &str) {
            let _ = self.0.send(serde_json::from_str(text).unwrap());
        }
    }
    type Back = Arc<Mutex<Vec<Box<dyn Fn(WireEvent) + Send>>>>;

    fn rig() -> (LiveBrain, mpsc::Receiver<SidecarEvent>, mpsc::Receiver<Value>, Back) {
        let (etx, erx) = mpsc::channel();
        let (stx, srx) = mpsc::channel();
        let back: Back = Arc::default();
        let (b, stx) = (back.clone(), Mutex::new(stx));
        let connect: Connect = Arc::new(move |_, cb| {
            b.lock().unwrap().push(cb);
            Some(Box::new(Fake(stx.lock().unwrap().clone())))
        });
        let hands: Hands = Arc::new(|r| Reply::ok(r.id.clone(), json!({"done": 1, "steps": [{"detail": "opened Mail"}]})));
        let spec = LiveSpec { key: Some("k".into()), voice: "Sulafat".into(), fresh_session_after: Duration::from_secs(600), max_tool_calls: 5, max_request: Duration::from_secs(20) };
        (LiveBrain::start(spec, hands, connect, etx), erx, srx, back)
    }
    const WAIT: Duration = Duration::from_secs(5);
    fn sent(rx: &mpsc::Receiver<Value>, what: &str) -> Value {
        loop {
            let v = rx.recv_timeout(WAIT).unwrap_or_else(|_| panic!("never sent {what}"));
            if v.pointer(what).is_some() { return v; }
        }
    }
    fn server(back: &Back, v: Value) {
        back.lock().unwrap().last().unwrap()(WireEvent::Message(v.to_string().into_bytes()));
    }
    fn until(rx: &mpsc::Receiver<SidecarEvent>, want: impl Fn(&SidecarEvent) -> bool) -> Vec<SidecarEvent> {
        let mut all = vec![];
        loop {
            let ev = rx.recv_timeout(WAIT).expect("event");
            let hit = want(&ev);
            all.push(ev);
            if hit { return all; }
        }
    }
    fn settled(ev: &SidecarEvent) -> bool { matches!(ev, SidecarEvent::Pi(PiEvent::AgentSettled { .. })) }

    #[test]
    fn a_spoken_request_acts_then_answers_with_voice_and_words() {
        let (live, events, out, back) = rig();
        live.talk();
        live.audio(vec![1, 2]);
        sent(&out, "/setup");
        assert!(out.recv_timeout(Duration::from_millis(100)).is_err(), "nothing before setup is confirmed");
        server(&back, json!({"setupComplete": {}}));
        sent(&out, "/realtimeInput/activityStart");
        sent(&out, "/realtimeInput/audio");
        server(&back, json!({"serverContent": {"inputTranscription": {"text": "open mail"}}}));
        live.end();
        sent(&out, "/realtimeInput/activityEnd");
        server(&back, json!({"toolCall": {"functionCalls": [{"id": "1", "name": "mac_act", "args": {"steps": [{"do": "open", "app": "Mail"}]}}]}}));
        let r = sent(&out, "/toolResponse");
        assert!(r["toolResponse"]["functionResponses"][0]["response"]["result"].as_str().unwrap().contains("opened Mail"));
        server(&back, json!({"serverContent": {"modelTurn": {"parts": [{"inlineData": {"data": "AAAA"}}]}, "outputTranscription": {"text": "Open."}}}));
        server(&back, json!({"serverContent": {"turnComplete": true}}));
        let seen = until(&events, settled);
        assert!(seen.contains(&SidecarEvent::Live(LiveOut::Heard("open mail".into()))));
        assert!(seen.contains(&SidecarEvent::Live(LiveOut::Says("Open.".into()))));
        assert!(seen.contains(&SidecarEvent::Live(LiveOut::Audio(vec![0.0]))));
        assert!(!live.is_busy());
    }

    #[test]
    fn talking_over_an_answer_drops_the_rest_of_it() {
        let (live, events, _out, back) = rig();
        live.say("tell me a story");
        std::thread::sleep(Duration::from_millis(50));
        server(&back, json!({"setupComplete": {}}));
        server(&back, json!({"serverContent": {"outputTranscription": {"text": "Once"}}}));
        until(&events, |e| *e == SidecarEvent::Live(LiveOut::Says("Once".into())));
        live.talk();
        std::thread::sleep(Duration::from_millis(50));
        server(&back, json!({"serverContent": {"outputTranscription": {"text": " upon"}}}));
        server(&back, json!({"serverContent": {"interrupted": true}}));
        live.end();
        server(&back, json!({"serverContent": {"outputTranscription": {"text": "Sure."}}}));
        std::thread::sleep(Duration::from_millis(50));
        server(&back, json!({"serverContent": {"turnComplete": true}}));
        let seen = until(&events, settled);
        assert!(!seen.contains(&SidecarEvent::Live(LiveOut::Says(" upon".into()))));
    }

    #[test]
    fn a_stop_is_final_and_an_expired_conversation_starts_again() {
        let (live, events, out, back) = rig();
        live.say("one");
        sent(&out, "/setup");
        server(&back, json!({"setupComplete": {}}));
        server(&back, json!({"sessionResumptionUpdate": {"newHandle": "h1", "resumable": true}}));
        sent(&out, "/clientContent");
        std::thread::sleep(Duration::from_millis(50));
        live.abort();
        assert!(!live.is_busy());
        server(&back, json!({"serverContent": {"turnComplete": true}}));
        live.say("two");
        assert_eq!(sent(&out, "/setup")["setup"]["sessionResumption"]["handle"], "h1");
        back.lock().unwrap().last().unwrap()(WireEvent::Closed("close 1008".into()));
        assert!(sent(&out, "/setup")["setup"]["sessionResumption"]["handle"].is_null());
        server(&back, json!({"setupComplete": {}}));
        assert_eq!(sent(&out, "/clientContent")["clientContent"]["turns"][0]["parts"][0]["text"], "two");
        assert!(!events.try_iter().any(|e| settled(&e) || matches!(e, SidecarEvent::Error(_))));
    }

    #[test]
    fn every_schema_field_has_a_type() {
        fn walk(v: &Value) {
            assert!(v.get("type").is_some() || v.get("anyOf").is_some(), "{v}");
            for p in v["properties"].as_object().into_iter().flatten() { walk(p.1); }
            if v.get("items").is_some() { walk(&v["items"]); }
        }
        let spec = LiveSpec { key: None, voice: "x".into(), fresh_session_after: WAIT, max_tool_calls: 1, max_request: WAIT };
        for f in setup(&spec, None)["setup"]["tools"][0]["functionDeclarations"].as_array().unwrap() {
            if f.get("parameters").is_some() { walk(&f["parameters"]); }
        }
        assert!(!prompt().contains("(silent)"));
    }
}
