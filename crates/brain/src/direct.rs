//! The main brain: Wingman talks to the model itself, over one streaming HTTPS request per step.
//! Nothing else has to be installed or running.
//!
//! It emits the same [`SidecarEvent`]s as Pi, so the app treats both alike. Pi is optional: when
//! switched on in Settings it becomes one more tool (`ask_pi`) for terminal, file and skill work.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wingman_core::contract::{Reply, Request};

use crate::pi::{DEFAULT_SYSTEM_PROMPT, PiSidecar, PiSpec, SidecarEvent, SidecarStatus};
use crate::protocol::{ModelChoice, PiEvent, tool_detail};
use crate::tools::{self, Outcome};

/// Who serves the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    OpenCodeGo,
    DeepSeek,
}

impl Provider {
    pub fn parse(id: &str) -> Option<Self> {
        match id {
            "opencode-go" => Some(Self::OpenCodeGo),
            "deepseek" => Some(Self::DeepSeek),
            _ => None,
        }
    }
    pub fn id(self) -> &'static str {
        match self {
            Self::OpenCodeGo => "opencode-go",
            Self::DeepSeek => "deepseek",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::OpenCodeGo => "OpenCode Go",
            Self::DeepSeek => "DeepSeek",
        }
    }
    pub fn url(self) -> &'static str {
        match self {
            Self::OpenCodeGo => "https://opencode.ai/zen/go/v1/chat/completions",
            Self::DeepSeek => "https://api.deepseek.com/chat/completions",
        }
    }
}

/// Models Wingman can talk to by itself.
pub fn models() -> Vec<ModelChoice> {
    [(Provider::DeepSeek, "deepseek-flash"), (Provider::OpenCodeGo, "deepseek-v4.1-flash")]
        .into_iter()
        .map(|(p, id)| ModelChoice { provider: p.id().into(), id: id.into(), name: "DeepSeek V4.1 Flash".into(), images: true })
        .collect()
}

/// More models on the same plan, for comparing. Not listed in Settings.
pub const OTHER_GO_MODELS: &[&str] = &[
    "deepseek-v4.1-flash-fast", "gpt-6-luna", "grok-4.7", "claude-haiku-5-5", "qwen3.8-max", "qwen4-max", "mimo-v2.6-pro", "mimo-v2.6-flash",
    "kimi-k3.1-pro", "glm-5.4", "minimax-m4", "muse-ember-1.1", "step-5", "gemini-4-argon",
];

/// The chosen model if Wingman can reach it directly, else the default one.
pub fn choose(key: &str) -> (Provider, ModelChoice) {
    // Any picture-reading model on the OpenCode Go plan works with the same tools.
    if let Some(id) = key.strip_prefix("opencode-go/").filter(|id| OTHER_GO_MODELS.contains(id)) {
        return (Provider::OpenCodeGo, ModelChoice { provider: "opencode-go".into(), id: id.into(), name: id.into(), images: true });
    }
    let all = models();
    let m = all.iter().find(|m| m.key() == key).or_else(|| all.iter().find(|m| **m == ModelChoice { images: true, name: m.name.clone(), ..ModelChoice::default() })).unwrap_or(&all[0]).clone();
    (Provider::parse(&m.provider).unwrap_or(Provider::DeepSeek), m)
}

/// Runs one hands command: `see`, `act`, `apps`, `note` or `draw`.
pub type Hands = Arc<dyn Fn(Request) -> Reply + Send + Sync>;

#[derive(Clone)]
pub struct DirectSpec {
    pub url: String,
    pub key: Option<String>,
    pub model: String,
    pub images: bool,
    /// off, low, medium or high.
    pub thinking: String,
    pub fresh_session_after: Duration,
    pub max_tool_calls: u32,
    pub max_request: Duration,
}

pub const NO_KEY: &str = "Add your DeepSeek key in Settings, under Brain.";
const USER_AGENT: &str = concat!("wingman/", env!("CARGO_PKG_VERSION"));
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest silence from the model before giving up.
const STALL: Duration = Duration::from_secs(45);
const POLL: Duration = Duration::from_millis(20);
/// Older turns are forgotten beyond this many characters of conversation.
const MAX_HISTORY: usize = 160_000;

const PI_PART: &str = "Pick the quickest reliable way: a skill that fits, then a command, then clicking on screen. \
Read a skill's file before using it the first time. Use skills for Blender, websites, video and the like; click and type for everything else. ";

pub fn system_prompt(helper: bool) -> String {
    let part = if helper {
        "Use the screen tools yourself for anything you can see, click or type. Hand terminal commands, files, Blender, websites and video to ask_pi. "
    } else {
        "You work through the screen: look, click, type and open things. You can't run commands or read files directly, so use the apps the way a person would. "
    };
    let mut prompt = DEFAULT_SYSTEM_PROMPT.replace(PI_PART, part);
    let browser = wingman_core::config::WingmanConfig::load().browser;
    if !browser.trim().is_empty() {
        prompt.push_str(&format!("\nBROWSER: use {} for anything on the web, unless they name another browser.", browser.trim()));
    }
    prompt
}

#[derive(Default)]
struct Inbox {
    /// Things the person said, with the epoch they belong to.
    said: VecDeque<(u64, String)>,
    quit: bool,
}

struct Shared {
    events: Sender<SidecarEvent>,
    spec: Mutex<DirectSpec>,
    inbox: Mutex<Inbox>,
    arrived: Condvar,
    busy: AtomicBool,
    /// Goes up on every stop; work from an older epoch is dropped.
    epoch: AtomicU64,
    helper: Mutex<Option<Helper>>,
    hands: Hands,
}

struct Helper {
    pi: PiSidecar,
    events: Receiver<SidecarEvent>,
}

/// Only with `WINGMAN_DEBUG=1`: this is what was said and done, so it never goes in a normal log.
pub(crate) fn trace(what: &str, text: &str) {
    if std::env::var_os("WINGMAN_DEBUG").is_some() {
        eprintln!("[wingman] {what}: {}", text.chars().take(1500).collect::<String>());
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct DirectBrain {
    shared: Arc<Shared>,
}

impl DirectBrain {
    pub fn start(spec: DirectSpec, hands: Hands, events: Sender<SidecarEvent>) -> Self {
        let shared = Arc::new(Shared {
            events,
            spec: Mutex::new(spec),
            inbox: Mutex::default(),
            arrived: Condvar::new(),
            busy: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            helper: Mutex::new(None),
            hands,
        });
        let s = shared.clone();
        let _ = std::thread::Builder::new().name("wingman-brain".into()).spawn(move || work(&s));
        Self { shared }
    }

    /// A request when idle, a correction when busy. True when it started a new run.
    pub fn submit(&self, text: &str) -> bool {
        let mut inbox = lock(&self.shared.inbox);
        inbox.said.push_back((self.shared.epoch.load(Ordering::SeqCst), text.to_string()));
        let fresh = !self.shared.busy.swap(true, Ordering::SeqCst);
        self.shared.arrived.notify_all();
        fresh
    }

    /// Drop the current run at once. No settled event follows.
    pub fn abort(&self) {
        let mut inbox = lock(&self.shared.inbox);
        self.shared.epoch.fetch_add(1, Ordering::SeqCst);
        inbox.said.clear();
        self.shared.busy.store(false, Ordering::SeqCst);
    }

    /// Open the connection early (the person started talking), so the request doesn't wait for it.
    pub fn warm(&self) {
        let url = lock(&self.shared.spec).url.clone();
        std::thread::spawn(move || {
            if let Ok(res) = client().and_then(|c| c.get(url).timeout(CONNECT_TIMEOUT).send().map_err(|_| String::new())) {
                let _ = res.bytes(); // a read-out connection goes back to the pool
            }
        });
    }

    pub fn is_busy(&self) -> bool {
        self.shared.busy.load(Ordering::SeqCst)
    }

    pub fn has_key(&self) -> bool {
        lock(&self.shared.spec).key.is_some()
    }

    /// New settings; used from the next model call on.
    pub fn configure(&self, spec: DirectSpec) {
        *lock(&self.shared.spec) = spec;
    }

    /// Switch Pi on or off. Off stops its process.
    pub fn set_helper(&self, spec: Option<PiSpec>) {
        let next = spec.map(|s| {
            let (tx, events) = mpsc::channel();
            Helper { pi: PiSidecar::spawn(s, tx), events }
        });
        let shared = self.shared.clone();
        // Stopping Pi waits for its process, and a running task holds the lock.
        std::thread::spawn(move || {
            let old = std::mem::replace(&mut *lock(&shared.helper), next);
            drop(old);
        });
    }
}

impl Drop for DirectBrain {
    fn drop(&mut self) {
        self.abort();
        lock(&self.shared.inbox).quit = true;
        self.shared.arrived.notify_all();
    }
}

/// One conversation, kept until a long silence.
struct Session {
    id: String,
    messages: Vec<Value>,
    last_use: Instant,
}

impl Session {
    fn new() -> Self {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        Self { id: format!("wingman-{:x}-{:x}", now.as_nanos(), std::process::id()), messages: Vec::new(), last_use: Instant::now() }
    }

    /// Keep whole turns only: a tool result without its call is an error to the model.
    fn trim(&mut self, max: usize) {
        let size = |m: &Value| m.to_string().len();
        let mut total: usize = self.messages.iter().map(size).sum();
        while total > max {
            let Some(next) = (1..self.messages.len()).find(|&i| self.messages[i]["role"] == "user" && self.messages[i]["content"].is_string()) else { return };
            total -= self.messages.drain(..next).map(|m| size(&m)).sum::<usize>();
        }
    }

    /// Only the newest screenshot stays.
    fn add_picture(&mut self, url: String) {
        self.messages.retain(|m| !m["content"].is_array());
        self.messages.push(json!({"role": "user", "content": [
            {"type": "text", "text": "The screenshot you asked for."},
            {"type": "image_url", "image_url": {"url": url}},
        ]}));
    }
}

fn work(s: &Arc<Shared>) {
    let mut session = Session::new();
    let status = if lock(&s.spec).key.is_some() { SidecarStatus::Ready } else { SidecarStatus::Unavailable(NO_KEY.into()) };
    if status == SidecarStatus::Ready {
        let _ = s.events.send(SidecarEvent::Status(status));
    }
    loop {
        let epoch = {
            let mut inbox = lock(&s.inbox);
            loop {
                if inbox.quit {
                    return;
                }
                if let Some((epoch, _)) = inbox.said.front() {
                    break *epoch;
                }
                inbox = s.arrived.wait(inbox).unwrap_or_else(|e| e.into_inner());
            }
        };
        if session.last_use.elapsed() > lock(&s.spec).fresh_session_after {
            session = Session::new();
        }
        session.trim(MAX_HISTORY);
        let run = Run { s, epoch };
        run.emit(PiEvent::AgentStart);
        let result = run.turn(&mut session);
        session.last_use = Instant::now();
        match result {
            Ok(()) => run.emit(PiEvent::AgentSettled { aborted: false }),
            Err(Stop::Aborted) => {}
            Err(Stop::Failed(why)) => {
                if run.current() {
                    s.busy.store(false, Ordering::SeqCst);
                    let _ = s.events.send(SidecarEvent::Error(why));
                }
            }
        }
    }
}

#[derive(Debug)]
enum Stop {
    Aborted,
    Failed(String),
}

struct Run<'a> {
    s: &'a Arc<Shared>,
    epoch: u64,
}

impl Run<'_> {
    fn current(&self) -> bool {
        self.s.epoch.load(Ordering::SeqCst) == self.epoch
    }

    fn emit(&self, ev: PiEvent) {
        if self.current() {
            let _ = self.s.events.send(SidecarEvent::Pi(ev));
        }
    }

    /// Move what the person has said since into the conversation.
    fn listen(&self, session: &mut Session) -> bool {
        let said: Vec<String> = {
            let mut inbox = lock(&self.s.inbox);
            if !self.current() { return false; }
            inbox.said.drain(..).map(|(_, t)| t).collect()
        };
        for text in &said {
            session.messages.push(json!({"role": "user", "content": text}));
        }
        !said.is_empty()
    }

    /// Nothing new was said: the run is over. Checked and marked idle in one go, so a correction
    /// can't slip in between.
    fn finish(&self) -> bool {
        let inbox = lock(&self.s.inbox);
        if !inbox.said.is_empty() {
            return false;
        }
        if self.current() {
            self.s.busy.store(false, Ordering::SeqCst);
        }
        true
    }

    fn turn(&self, session: &mut Session) -> Result<(), Stop> {
        let started = Instant::now();
        let mut calls_made = 0;
        let mut circles = tools::Circles::default();
        loop {
            self.listen(session);
            if !self.current() {
                return Err(Stop::Aborted);
            }
            let spec = lock(&self.s.spec).clone();
            let Some(key) = spec.key.clone() else { return Err(Stop::Failed(NO_KEY.into())) };
            if started.elapsed() > spec.max_request || calls_made >= spec.max_tool_calls {
                return Err(Stop::Failed("That was taking too long, so I stopped.".into()));
            }
            let helper = lock(&self.s.helper).is_some();
            let body = request_body(&spec, &session.messages, helper);
            let answer = self.ask(&spec.url, &key, &session.id, body)?;
            trace("model", &answer.text);
            self.emit(PiEvent::AssistantMessage {
                text: answer.text.trim().to_string(),
                has_tool_call: !answer.calls.is_empty(),
                stop_reason: None,
                error_message: None,
                tokens: 0,
            });
            session.messages.push(answer.message());
            if answer.calls.is_empty() {
                if self.finish() {
                    return if self.current() { Ok(()) } else { Err(Stop::Aborted) };
                }
                continue;
            }
            let mut picture = None;
            for call in &answer.calls {
                calls_made += 1;
                let mut out = if !self.current() {
                    Outcome { text: "Stopped by the person.".into(), is_error: true, image: None }
                } else if !lock(&self.s.inbox).said.is_empty() {
                    Outcome { text: "Skipped: the person said something new.".into(), is_error: true, image: None }
                } else {
                    self.call(call, spec.images)
                };
                if let Some(note) = serde_json::from_str(&call.args).ok().and_then(|a| circles.note(&call.name, &a)) {
                    out.text = format!("{}\n{note}", out.text);
                }
                session.messages.push(json!({"role": "tool", "tool_call_id": call.id, "content": out.text}));
                picture = out.image.or(picture);
            }
            if let Some(url) = picture {
                session.add_picture(url);
            }
        }
    }

    fn call(&self, call: &Call, images: bool) -> Outcome {
        let bad = |text: String| Outcome { text, is_error: true, image: None };
        let args: Value = if call.args.trim().is_empty() { json!({}) } else {
            match serde_json::from_str(&call.args) {
                Ok(v) => v,
                Err(e) => return bad(format!("FAILED: those arguments aren't valid JSON ({e}). Try again.")),
            }
        };
        trace(&call.name, &call.args);
        self.emit(PiEvent::ToolStart { name: call.name.clone(), detail: tool_detail(&args) });
        let out = if call.name == "ask_pi" {
            self.ask_pi(args["task"].as_str().unwrap_or_default())
        } else if let Some((cmd, args)) = tools::command(&call.name, &args, images) {
            tools::outcome(&call.name, &(self.s.hands)(Request { id: call.id.clone(), cmd: cmd.into(), args }))
        } else {
            bad(format!("FAILED: there is no tool called {}.", call.name))
        };
        trace("result", &out.text);
        if out.is_error {
            eprintln!("[wingman] {} {}", call.name, out.text.chars().take(240).collect::<String>());
        }
        self.emit(PiEvent::ToolEnd { name: call.name.clone(), is_error: out.is_error });
        out
    }

    /// Hand a task to Pi and wait for it. What it does shows in the panel like our own work.
    fn ask_pi(&self, task: &str) -> Outcome {
        let done = |text: String, is_error| Outcome { text, is_error, image: None };
        let guard = lock(&self.s.helper);
        let Some(h) = guard.as_ref() else { return done("FAILED: Pi is switched off in Settings.".into(), true) };
        let waiting = Instant::now();
        while !h.pi.is_running() {
            if !self.current() || waiting.elapsed() > Duration::from_secs(10) {
                return done("FAILED: Pi didn't start.".into(), true);
            }
            std::thread::sleep(POLL);
        }
        while h.events.try_recv().is_ok() {}
        if task.trim().is_empty() || !h.pi.submit(task) {
            return done("FAILED: Pi couldn't take that task.".into(), true);
        }
        let mut answer = String::new();
        loop {
            if !self.current() {
                h.pi.abort();
                return done("Stopped by the person.".into(), true);
            }
            if !lock(&self.s.inbox).said.is_empty() {
                // The correction is for us to understand; stop Pi and think again.
                h.pi.abort();
                return done(format!("Interrupted: the person said something new. Pi's work so far: {answer}"), true);
            }
            match h.events.recv_timeout(POLL) {
                Ok(SidecarEvent::Pi(ev @ PiEvent::ToolStart { .. })) => self.emit(ev),
                Ok(SidecarEvent::Pi(PiEvent::AssistantMessage { text, error_message, .. })) => {
                    if let Some(e) = error_message {
                        answer = format!("Pi had a problem: {e}");
                    } else if !text.is_empty() {
                        answer = text;
                    }
                }
                Ok(SidecarEvent::Pi(PiEvent::AgentSettled { aborted })) => {
                    if answer.is_empty() {
                        answer = "Pi finished without saying anything.".into();
                    }
                    return done(answer, aborted);
                }
                Ok(SidecarEvent::Error(e)) => return done(format!("FAILED: {e}"), true),
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return done("FAILED: Pi stopped.".into(), true),
            }
        }
    }

    /// One model call. The network runs on its own thread so a stop never waits for it.
    fn ask(&self, url: &str, key: &str, session: &str, body: Value) -> Result<Answer, Stop> {
        let (tx, rx) = mpsc::channel();
        let (url, key, session) = (url.to_string(), key.to_string(), session.to_string());
        std::thread::spawn(move || {
            if let Err(why) = stream(&url, &key, &session, &body, &tx) {
                let _ = tx.send(Piece::Failed(why));
            }
        });
        let mut answer = Answer::default();
        let mut heard = Instant::now();
        loop {
            if !self.current() {
                return Err(Stop::Aborted); // dropping `rx` ends the request
            }
            match rx.recv_timeout(POLL) {
                Ok(Piece::Data(v)) => {
                    heard = Instant::now();
                    if let Some(delta) = answer.add(&v) {
                        self.emit(PiEvent::TextDelta { delta });
                    }
                }
                Ok(Piece::Done) => {
                    if answer.text.trim().is_empty() && answer.calls.is_empty() {
                        return Err(Stop::Failed("I didn't get an answer. Try that again?".into()));
                    }
                    return Ok(answer);
                }
                Ok(Piece::Failed(why)) => return Err(Stop::Failed(why)),
                Err(RecvTimeoutError::Timeout) if heard.elapsed() < STALL => {}
                Err(_) => return Err(Stop::Failed("The model went quiet. Try that again?".into())),
            }
        }
    }
}

pub fn request_body(spec: &DirectSpec, messages: &[Value], helper: bool) -> Value {
    let mut all = vec![json!({"role": "system", "content": system_prompt(helper)})];
    all.extend_from_slice(messages);
    let mut body = json!({
        "model": spec.model, "stream": true, "messages": all,
        "tools": tools::definitions(spec.images, helper),
    });
    match spec.thinking.as_str() {
        "low" => body["reasoning_effort"] = "low".into(),
        "medium" | "high" => body["reasoning_effort"] = "high".into(),
        // These can't switch thinking off; low is their quickest.
        _ if ["gpt-", "grok-", "claude-", "muse-", "gemini-"].iter().any(|m| spec.model.starts_with(m)) => body["reasoning_effort"] = "low".into(),
        _ => body["thinking"] = json!({"type": "disabled"}),
    }
    body
}

#[derive(Debug, Default, Clone, PartialEq)]
struct Call {
    id: String,
    name: String,
    args: String,
}

#[derive(Debug, Default)]
struct Answer {
    text: String,
    reasoning: String,
    calls: Vec<Call>,
}

impl Answer {
    /// Add one streamed chunk; returns new text to show.
    fn add(&mut self, chunk: &Value) -> Option<String> {
        let delta = &chunk["choices"][0]["delta"];
        if let Some(r) = delta["reasoning_content"].as_str() {
            self.reasoning.push_str(r);
        }
        for c in delta["tool_calls"].as_array().into_iter().flatten() {
            let i = c["index"].as_u64().unwrap_or(0).min(63) as usize;
            if self.calls.len() <= i {
                self.calls.resize(i + 1, Call::default());
            }
            let call = &mut self.calls[i];
            if let Some(id) = c["id"].as_str().filter(|s| !s.is_empty()) {
                call.id = id.into();
            }
            if let Some(n) = c["function"]["name"].as_str().filter(|s| !s.is_empty()) {
                call.name = n.into();
            }
            call.args.push_str(c["function"]["arguments"].as_str().unwrap_or(""));
        }
        let text = delta["content"].as_str().filter(|t| !t.is_empty())?;
        self.text.push_str(text);
        Some(text.to_string())
    }

    /// As the model must get it back: its reasoning belongs with its tool calls.
    fn message(&self) -> Value {
        let mut m = json!({"role": "assistant", "content": self.text});
        if !self.calls.is_empty() {
            m["tool_calls"] = self.calls.iter()
                .map(|c| json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": c.args}}))
                .collect();
            if !self.reasoning.is_empty() {
                m["reasoning_content"] = self.reasoning.as_str().into();
            }
        }
        m
    }
}

enum Piece {
    Data(Value),
    Done,
    Failed(String),
}

/// One shared client, so later calls reuse the open connection.
fn client() -> Result<reqwest::blocking::Client, String> {
    static CLIENT: Mutex<Option<reqwest::blocking::Client>> = Mutex::new(None);
    let mut slot = lock(&CLIENT);
    if slot.is_none() {
        *slot = Some(
            reqwest::blocking::Client::builder()
                .user_agent(USER_AGENT)
                .connect_timeout(CONNECT_TIMEOUT)
                .timeout(None)
                .build()
                .map_err(|_| "Couldn't start a connection.".to_string())?,
        );
    }
    Ok(slot.clone().expect("just set"))
}

/// Plain words for a refused request. Never includes the key or the server's raw text.
fn refusal(status: u16) -> String {
    match status {
        401 | 403 => "Your DeepSeek key wasn't accepted. Check it in Settings, under Brain.".into(),
        402 => "Your DeepSeek account is out of credit.".into(),
        429 => "The model is busy right now. Try again in a moment.".into(),
        500..=599 => "The model is having trouble right now. Try again in a moment.".into(),
        _ => format!("The model didn't accept that (error {status})."),
    }
}

fn post(url: &str, key: &str, session: &str, body: &Value) -> Result<reqwest::blocking::Response, String> {
    let res = client()?
        .post(url)
        .bearer_auth(key)
        .header("Content-Type", "application/json")
        // OpenCode Go asks for one ID per conversation; others ignore it.
        .header("x-opencode-session", session)
        .body(body.to_string())
        .send()
        .map_err(|_| "Can't reach the model. Check your internet and try again.".to_string())?;
    let status = res.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(res);
    }
    let mut why = String::new();
    let _ = res.take(300).read_to_string(&mut why);
    eprintln!("[wingman] model refused: HTTP {status} {why}");
    Err(refusal(status))
}

fn stream(url: &str, key: &str, session: &str, body: &Value, tx: &Sender<Piece>) -> Result<(), String> {
    for line in BufReader::new(post(url, key, session, body)?).lines() {
        let line = line.map_err(|_| "The connection dropped. Try that again?".to_string())?;
        let Some(data) = line.strip_prefix("data:").map(str::trim) else { continue };
        if data == "[DONE]" {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else { continue };
        if v.get("error").is_some() {
            return Err("The model had a problem. Try that again?".into());
        }
        if tx.send(Piece::Data(v)).is_err() {
            return Ok(()); // stopped
        }
    }
    let _ = tx.send(Piece::Done);
    Ok(())
}

/// Does this key work? Asks for a one-word answer.
pub fn check_key(url: &str, model: &str, key: &str) -> Result<(), String> {
    let body = json!({"model": model, "max_tokens": 1, "thinking": {"type": "disabled"}, "messages": [{"role": "user", "content": "hi"}]});
    post(url, key, &Session::new().id, &body).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_matches_what_is_switched_on() {
        assert!(DEFAULT_SYSTEM_PROMPT.contains(PI_PART), "the part to swap must exist");
        assert!(!system_prompt(false).contains("skill"));
        assert!(!system_prompt(false).contains("ask_pi"));
        assert!(system_prompt(true).contains("ask_pi"));
    }

    #[test]
    fn unknown_models_fall_back_to_one_we_can_reach() {
        assert_eq!(choose("deepseek/deepseek-flash").0, Provider::DeepSeek);
        assert_eq!(choose("opencode-go/deepseek-v4.1-flash").1.id, "deepseek-v4.1-flash");
        assert_eq!(choose("opencode-go/grok-4.7").1.id, "grok-4.7");
        assert_eq!(choose("opencode-go/no-such-model").1.id, "deepseek-v4.1-flash");
        assert_eq!(choose("openai-codex/gpt-6-luna").0, Provider::OpenCodeGo);
    }

    #[test]
    fn streamed_tool_calls_are_joined() {
        let mut a = Answer::default();
        let d = |v: Value| json!({"choices": [{"delta": v}]});
        assert_eq!(a.add(&d(json!({"content": "Hi"}))).as_deref(), Some("Hi"));
        a.add(&d(json!({"reasoning_content": "hmm"})));
        a.add(&d(json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "mac_act", "arguments": ""}}]})));
        a.add(&d(json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"steps\":"}}]})));
        a.add(&d(json!({"tool_calls": [{"index": 0, "function": {"arguments": "[]}"}}]})));
        assert_eq!(a.calls, vec![Call { id: "c1".into(), name: "mac_act".into(), args: "{\"steps\":[]}".into() }]);
        assert_eq!(a.message()["reasoning_content"], "hmm");
    }

    #[test]
    fn trimming_drops_whole_turns() {
        let mut s = Session::new();
        for i in 0..3 {
            s.messages.push(json!({"role": "user", "content": format!("q{i}")}));
            s.messages.push(json!({"role": "assistant", "content": "", "tool_calls": []}));
            s.messages.push(json!({"role": "tool", "content": "x".repeat(500)}));
        }
        s.trim(1300);
        assert_eq!(s.messages[0]["content"], "q1");
        s.trim(1);
        assert_eq!(s.messages[0]["content"], "q2", "the newest turn always stays whole");
        assert_eq!(s.messages.len(), 3);
    }

    #[test]
    fn errors_are_plain_words() {
        assert!(refusal(401).contains("key"));
        assert!(refusal(402).contains("credit"));
        assert!(refusal(503).contains("Try again"));
    }
}
