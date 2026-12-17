//! Metadata-only latency traces. No command, transcript, image, audio, or tool arguments.
use std::sync::{Mutex, OnceLock, atomic::{AtomicU64, Ordering}, mpsc};
use std::time::Instant;
use std::io::Write;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Startup, QuickStart, Release, HandsFree, Direct, ClipMs, PeakPermille, SttStart, SttDone,
    SttMissing, Empty, Ignored, ApprovalAnswer, Control, PiSubmit, Correction,
    AgentStart, FirstText, ScreenTool, ActionTool, CommandTool, OtherTool, ToolDone,
    ToolFailed, ScreenStart, ScreenDone, ScreenFailed, StepStart, StepDone, StepFailed,
    ApprovalStart, ApprovalEnd, Click, Type, Key, Scroll, Drag, Open, LiveStart, LiveCall, TextShown,
    SpeechQueued, AudioQueued, Reply, Stop, Done, Failed, Aborted, Superseded,
}

pub fn tool(name: &str) -> Event {
    match name {
        "mac_see" => Event::ScreenTool,
        "mac_act" => Event::ActionTool,
        "bash" => Event::CommandTool,
        _ => Event::OtherTool,
    }
}

#[derive(Serialize)]
struct Record { request: u64, ms: u64, event: Event, value: u64 }

#[derive(Debug, Clone, Copy)]
pub struct Trace { id: u64, start: Instant }

static SINK: OnceLock<mpsc::SyncSender<Record>> = OnceLock::new();
static CURRENT: Mutex<Option<Trace>> = Mutex::new(None);

pub fn init() -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if SINK.get().is_some() { return Ok(()); }
    let path = crate::logfile::log_path().with_file_name("timing.jsonl");
    if path.exists() {
        std::fs::rename(&path, path.with_file_name("timing.prev.jsonl"))?;
    }
    let mut file = std::fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(path)?;
    let (tx, rx) = mpsc::sync_channel::<Record>(2048);
    writeln!(file, "{}", serde_json::to_string(&Record {
        request: 0, ms: 0, event: Event::Startup, value: std::process::id() as u64,
    })?)?;
    std::thread::Builder::new().name("wingman-timing".into()).spawn(move || {
        let mut open: std::collections::BTreeMap<u64, Summary> = Default::default();
        loop {
            match rx.recv_timeout(std::time::Duration::from_secs(1)) {
                Ok(row) => {
                    if let Ok(json) = serde_json::to_string(&row) {
                        if writeln!(file, "{json}").is_err() { break; }
                    }
                    if row.request > 0 { open.entry(row.request).or_default().add(&row); }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            open.retain(|id, s| {
                let ready = s.ready();
                if ready && let Some(line) = s.line(*id) { eprintln!("[wingman] {line}"); }
                !ready
            });
        }
    })?;
    let _ = SINK.set(tx);
    Ok(())
}

/// One request in a line anyone can read. No words from the request, only times and counts.
#[derive(Default)]
struct Summary {
    route: &'static str,
    speech: u64, words: Option<u64>, action: Option<u64>, shown: Option<u64>, voice: Option<u64>,
    calls: u32, failed: u32, voice_due: bool,
    end: Option<(u64, Event, Instant)>,
}

impl Summary {
    fn add(&mut self, r: &Record) {
        use Event::*;
        let first = |slot: &mut Option<u64>| { slot.get_or_insert(r.ms); };
        match r.event {
            ClipMs => self.speech = r.value,
            SttDone => first(&mut self.words),
            QuickStart => self.route = "quick",
            PiSubmit => self.route = "text model",
            LiveStart => self.route = "live",
            ScreenTool | ActionTool | CommandTool | OtherTool => self.calls += 1,
            ToolFailed => self.failed += 1,
            Click | Type | Key | Scroll | Drag | Open => first(&mut self.action),
            SpeechQueued => self.voice_due = true,
            TextShown => first(&mut self.shown),
            AudioQueued => first(&mut self.voice),
            Empty | Ignored | ApprovalAnswer | Control | Stop | Done | Failed | Aborted | Superseded if self.end.is_none() =>
                self.end = Some((r.ms, r.event, Instant::now())),
            _ => {}
        }
    }
    /// Finished, and its voice has started or isn't coming.
    fn ready(&self) -> bool {
        self.end.is_some_and(|(_, _, at)| !self.voice_due || self.voice.is_some() || at.elapsed().as_secs() >= 8)
    }
    fn line(&self, id: u64) -> Option<String> {
        let (ms, how, _) = self.end?;
        if self.route.is_empty() { return None; }
        let secs = |ms: u64| format!("{:.1} s", ms as f64 / 1000.0);
        let mut out = format!("request {id} ({})", self.route);
        if self.speech > 0 { out += &format!(" | spoke for {}", secs(self.speech)); }
        for (name, at) in [("words", self.words), ("first action", self.action), ("text", self.shown), ("voice", self.voice)] {
            if let Some(at) = at { out += &format!(" | {name} at {}", secs(at)); }
        }
        Some(out + &format!(" | {} tool calls, {} failed | {} at {}", self.calls, self.failed, format!("{how:?}").to_lowercase(), secs(ms)))
    }
}

impl Trace {
    pub fn new(start: Instant) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self { id: NEXT.fetch_add(1, Ordering::Relaxed), start }
    }
    fn record(self, event: Event, now: Instant, value: u64) -> Record {
        Record { request: self.id, ms: now.saturating_duration_since(self.start).as_millis() as u64, event, value }
    }
    pub fn mark(self, event: Event) { self.value(event, 0); }
    pub fn value(self, event: Event, value: u64) {
        if let Some(tx) = SINK.get() {
            let _ = tx.try_send(self.record(event, Instant::now(), value));
        }
    }
    pub fn activate(self) {
        if let Ok(mut active) = CURRENT.lock() {
            if let Some(old) = active.replace(self) { old.mark(Event::Superseded); }
        }
    }
}

pub fn current() -> Option<Trace> { CURRENT.lock().ok().and_then(|guard| *guard) }

pub fn mark(event: Event) {
    if let Some(t) = current() { t.mark(event); }
}

pub fn finish(event: Event) {
    if let Ok(mut active) = CURRENT.lock() {
        if let Some(t) = active.take() { t.mark(event); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn elapsed_time_is_from_release_and_stays_with_the_original_request() {
        let start = Instant::now();
        let trace = Trace::new(start);
        let next = Trace::new(start + Duration::from_millis(90));
        let row = trace.record(Event::Click, start + Duration::from_millis(123), 0);
        assert_ne!(row.request, next.id);
        assert_eq!(serde_json::to_value(row).unwrap(),
            serde_json::json!({"request":trace.id,"event":"click","ms":123,"value":0}));
    }

    #[test]
    fn a_request_becomes_one_plain_line_once_its_voice_starts() {
        let mut s = Summary::default();
        let t = Trace::new(Instant::now());
        let at = |ms, event, value| Record { request: t.id, ms, event, value };
        for (ms, ev, v) in [(0, Event::ClipMs, 1500), (300, Event::SttDone, 0), (310, Event::PiSubmit, 0), (2000, Event::ActionTool, 0),
            (2100, Event::Click, 0), (4000, Event::SpeechQueued, 0), (4100, Event::Done, 0)] { s.add(&at(ms, ev, v)); }
        assert!(!s.ready());
        s.add(&at(6900, Event::TextShown, 0));
        s.add(&at(6900, Event::AudioQueued, 0));
        assert!(s.ready());
        assert_eq!(s.line(3).unwrap(), "request 3 (text model) | spoke for 1.5 s | words at 0.3 s | first action at 2.1 s | text at 6.9 s | voice at 6.9 s | 1 tool calls, 0 failed | done at 4.1 s");
    }

    #[test]
    fn tool_names_never_reach_disk() {
        let event = tool("private synthetic input");
        assert_eq!(serde_json::to_string(&event).unwrap(), "\"other_tool\"");
        assert_eq!(serde_json::to_string(&tool("mac_see")).unwrap(), "\"screen_tool\"");
    }
}

// One input marker per step, even when typing is split into several OS events.
// Bind the trace to this worker so a correction cannot inherit an old input.
thread_local! {
    static STEP: std::cell::Cell<Option<Trace>> = const { std::cell::Cell::new(None) };
}

pub fn step<T, E>(run: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    let trace = current();
    if let Some(t) = trace { t.mark(Event::StepStart); }
    let previous = STEP.replace(trace);
    let result = run();
    STEP.set(previous);
    if let Some(t) = trace { t.mark(if result.is_ok() { Event::StepDone } else { Event::StepFailed }); }
    result
}

pub fn input(event: Event) {
    if let Some(t) = STEP.take() { t.mark(event); }
}
