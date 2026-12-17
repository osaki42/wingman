//! Pure Wingman UI state machine and controller core.
//!
//! Ported from the Swift reference `the first Swift version, WingmanApp/{AppState,Controller}.swift`
//! (and the `wakeSleep` / `speech` checks in `SelfTest.swift`). Everything here is a plain value
//! plus a deterministic, tick-driven state machine: no threads, no clocks, no OS calls, so the
//! whole app brain can be unit tested.
//!
//! Timers mirror the Swift controller:
//! - wake timeout: 20 s (`awakeTimeout`) — the orb sleeps when idle for that long;
//! - caption life: 4 s after a reply, error captions 4 s + 2 s;
//! - error flicker: 1.4 s before `DismissError`;
//! - spoken approval: 15 s for a yes/no answer after the question finished being spoken.

/// How long Wingman stays awake after the last activity (seconds).
pub const AWAKE_TIMEOUT: f64 = 20.0;
/// Seconds a reply caption stays up after speech ends.
pub const CAPTION_LIFE: f64 = 4.0;
/// Seconds the error flicker lasts before the orb resumes.
pub const ERROR_FLASH: f64 = 1.4;
/// Seconds to wait for a spoken yes/no answer to an approval question.
pub const ANSWER_TIMEOUT: f64 = 15.0;
/// Host activity without a busy brain settles after this many seconds.
pub const ACTIVITY_WATCHDOG: f64 = 5.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Phase {
    #[default]
    Asleep,
    Listening,
    Thinking,
    Acting,
    Speaking,
    Error,
}

impl Phase {
    pub const ALL: [Phase; 6] = [
        Phase::Asleep,
        Phase::Listening,
        Phase::Thinking,
        Phase::Acting,
        Phase::Speaking,
        Phase::Error,
    ];

    /// Shader weight slot: asleep, listening, thinking, acting, speaking, error.
    pub fn orb_index(self) -> usize {
        match self {
            Phase::Asleep => 0,
            Phase::Listening => 1,
            Phase::Thinking => 2,
            Phase::Acting => 3,
            Phase::Speaking => 4,
            Phase::Error => 5,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Asleep => "asleep",
            Phase::Listening => "listening",
            Phase::Thinking => "thinking",
            Phase::Acting => "acting",
            Phase::Speaking => "speaking",
            Phase::Error => "error",
        }
    }
}

/// Everything the overlay needs. A plain value so transitions are pure and testable.
/// `listening` means awake and waiting for the person; `asleep` means waiting for the name.
#[derive(Debug, Clone, PartialEq)]
pub struct UIModel {
    pub phase: Phase,
    /// Voice level 0...1: the mic while listening, word pulses while speaking.
    pub level: f32,
    /// The one-line caption under the orb. The controller clears it after a few seconds.
    pub caption: Option<String>,
    /// Where to go after an error flicker.
    pub resume_phase: Phase,
    /// Where to go after speech ends (an approval question returns to the busy phase).
    pub after_speech: Phase,
}

impl Default for UIModel {
    fn default() -> Self {
        Self {
            phase: Phase::Asleep,
            level: 0.0,
            caption: None,
            resume_phase: Phase::Asleep,
            after_speech: Phase::Listening,
        }
    }
}

impl UIModel {
    pub fn is_awake(&self) -> bool {
        self.phase != Phase::Asleep
    }
    pub fn is_busy(&self) -> bool {
        matches!(self.phase, Phase::Thinking | Phase::Acting | Phase::Speaking)
    }
    /// Status line shown by the menu / tray.
    pub fn status_line(&self, wake_name: &str) -> String {
        match self.phase {
            Phase::Asleep => format!("Asleep: say “{}”", capitalize(wake_name)),
            Phase::Listening => "Awake: listening".into(),
            Phase::Thinking => "Thinking…".into(),
            Phase::Acting => "Acting…".into(),
            Phase::Speaking => "Speaking…".into(),
            Phase::Error => self
                .caption
                .clone()
                .unwrap_or_else(|| "Error".into()),
        }
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum UIEvent {
    Wake,
    Sleep,
    /// Microphone / speaker level 0...1.
    Level(f32),
    /// A request went to the brain.
    Heard(String),
    /// The core is doing something.
    Activity(String),
    ToolStarted,
    /// Pi's final reply is being spoken.
    Reply(String),
    /// A spoken question (approval).
    Ask(String),
    /// A reply that is shown but not spoken.
    Quiet(String),
    SpeechFinished,
    /// Pi finished with nothing to say.
    Settled,
    Failed(String),
    DismissError,
    Stopped,
    CaptionExpired,
}

/// Pure reducer, a direct port of `Reducer.reduce` in `AppState.swift`.
pub struct Reducer;

impl Reducer {
    pub fn reduce(m: UIModel, e: UIEvent) -> UIModel {
        let mut m = m;
        match e {
            UIEvent::Wake => {
                if m.phase == Phase::Asleep {
                    m.phase = Phase::Listening;
                    m.level = 0.0;
                    m.caption = None;
                }
            }
            UIEvent::Sleep => {
                m.phase = Phase::Asleep;
                m.level = 0.0;
                m.caption = None;
            }
            UIEvent::Level(v) => {
                if matches!(m.phase, Phase::Listening | Phase::Speaking) {
                    m.level = v.clamp(0.0, 1.0);
                }
            }
            UIEvent::Heard(t) => {
                if m.phase != Phase::Error {
                    m.phase = Phase::Thinking;
                }
                m.caption = Some(format!("“{t}”"));
                m.level = 0.0;
            }
            UIEvent::Activity(s) => {
                if m.phase != Phase::Error {
                    m.phase = Phase::Acting;
                }
                m.caption = Some(s);
            }
            UIEvent::ToolStarted => {
                if m.phase == Phase::Thinking {
                    m.phase = Phase::Acting;
                }
            }
            UIEvent::Reply(t) => {
                m.caption = Some(t);
                m.after_speech = Phase::Listening;
                m.phase = Phase::Speaking;
            }
            UIEvent::Ask(q) => {
                m.after_speech = if matches!(m.phase, Phase::Thinking | Phase::Acting) {
                    m.phase
                } else {
                    Phase::Listening
                };
                m.caption = Some(q);
                m.phase = Phase::Speaking;
            }
            UIEvent::Quiet(t) => {
                m.caption = Some(t);
                m.phase = Phase::Listening;
            }
            UIEvent::SpeechFinished => {
                if m.phase == Phase::Speaking {
                    m.phase = m.after_speech;
                    m.level = 0.0;
                }
            }
            UIEvent::Settled => {
                if matches!(m.phase, Phase::Thinking | Phase::Acting) {
                    m.phase = Phase::Listening;
                }
            }
            UIEvent::Failed(msg) => {
                if m.phase != Phase::Error {
                    m.resume_phase = if m.phase == Phase::Asleep {
                        Phase::Asleep
                    } else {
                        Phase::Listening
                    };
                }
                m.phase = Phase::Error;
                m.caption = Some(msg);
                m.level = 0.0;
            }
            UIEvent::DismissError => {
                if m.phase == Phase::Error {
                    m.phase = m.resume_phase;
                }
            }
            UIEvent::Stopped => {
                m.phase = if m.phase == Phase::Asleep {
                    Phase::Asleep
                } else {
                    Phase::Listening
                };
                m.level = 0.0;
                m.caption = None;
            }
            UIEvent::CaptionExpired => {
                if m.phase != Phase::Error {
                    m.caption = None;
                }
            }
        }
        m
    }
}

/// A spoken approval request, as handed to the UI by the hands layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    /// e.g. `Click “Send” in Mail`.
    pub summary: String,
    /// Front app name, e.g. `Mail`.
    pub app: String,
}

/// Side effects the controller asks its host (voice loop, hands, brain) to perform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Speak this text with TTS.
    Speak(String),
    /// Stop speaking immediately.
    StopSpeaking,
    /// Halt the hands layer (make `resume()` the only way back).
    HaltHands,
    /// Interrupt the brain's current turn.
    InterruptBrain,
    /// Answer a pending approval request.
    Answer(bool),
}

/// Turn a request summary into the spoken question. Port of `AppController.question(for:)`:
/// "Click “Send” in Mail" + app "Mail" → "Is it okay to click Send in Mail?".
pub fn question_for(summary: &str, app: &str) -> String {
    let stripped: String = summary
        .chars()
        .filter(|c| !matches!(c, '“' | '”' | '"'))
        .collect();
    let trimmed = stripped.trim();
    let mut chars: Vec<char> = trimmed.chars().collect();
    if chars.len() >= 2 && chars[1].is_lowercase() {
        if let Some(lower) = chars[0].to_lowercase().next() {
            chars[0] = lower;
        }
    }
    let mut s: String = chars.into_iter().collect();
    if !app.is_empty() && !s.to_lowercase().contains(&app.to_lowercase()) {
        s.push_str(&format!(" in {app}"));
    }
    format!("Is it okay to {s}?")
}

/// The core of `AppController`: wake/sleep, captions, approvals and error handling, driven by
/// `tick(dt)` instead of async timers. Hosts wire the emitted [`Effect`]s to voice/hands/brain.
#[derive(Debug, Clone)]
pub struct AppController {
    pub model: UIModel,
    pub awake_timeout: f64,
    pub caption_life: f64,
    pub error_flash: f64,
    pub answer_timeout: f64,
    pub speak_replies: bool,
    /// Brain (or voice loop) is busy with a turn.
    pub busy: bool,
    /// A spoken approval question is waiting for yes/no.
    pub awaiting_answer: bool,
    /// The approval request currently being asked.
    pub pending: Option<ApprovalRequest>,
    approval_queue: Vec<ApprovalRequest>,
    sleep_timer: Option<f64>,
    caption_timer: Option<f64>,
    error_timer: Option<f64>,
    answer_timer: Option<f64>,
    activity_watchdog: Option<f64>,
    reply_delivered: bool,
    effects: Vec<Effect>,
    /// Timestamp of the last spoken approval answer (for the UI / tests): `Some((yes, at))` is
    /// surfaced through [`Effect::Answer`] only; kept here as a record of the last resolution.
    last_answer: Option<bool>,
}

impl Default for AppController {
    fn default() -> Self {
        Self::new()
    }
}

impl AppController {
    pub fn new() -> Self {
        Self {
            model: UIModel::default(),
            awake_timeout: AWAKE_TIMEOUT,
            caption_life: CAPTION_LIFE,
            error_flash: ERROR_FLASH,
            answer_timeout: ANSWER_TIMEOUT,
            speak_replies: true,
            busy: false,
            awaiting_answer: false,
            pending: None,
            approval_queue: Vec::new(),
            sleep_timer: None,
            caption_timer: None,
            error_timer: None,
            answer_timer: None,
            activity_watchdog: None,
            reply_delivered: false,
            effects: Vec::new(),
            last_answer: None,
        }
    }

    /// Configure timeouts from `wingman_core::config::WingmanConfig`.
    pub fn with_awake_timeout(mut self, secs: f64) -> Self {
        if secs.is_finite() && secs > 0.0 {
            self.awake_timeout = secs;
        }
        self
    }

    pub fn send(&mut self, e: UIEvent) {
        let next = Reducer::reduce(self.model.clone(), e);
        if next != self.model {
            self.model = next;
        }
    }

    pub fn set_level(&mut self, v: f32) {
        self.send(UIEvent::Level(v));
    }

    /// Take the effects queued since the last call.
    pub fn drain_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    pub fn last_answer(&self) -> Option<bool> {
        self.last_answer
    }

    pub fn sleep_timer_armed(&self) -> bool {
        self.sleep_timer.is_some()
    }

    // MARK: wake / sleep

    pub fn wake(&mut self) {
        self.send(UIEvent::Wake);
        self.arm_sleep();
    }

    /// Go to sleep unless a spoken approval answer is still pending.
    pub fn sleep_now(&mut self) {
        if self.awaiting_answer {
            return;
        }
        self.sleep_timer = None;
        self.send(UIEvent::Sleep);
    }

    fn arm_sleep(&mut self) {
        self.sleep_timer = Some(self.awake_timeout);
    }

    /// Tick timers by `dt` seconds. Pure and deterministic.
    pub fn tick(&mut self, dt: f64) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        if let Some(t) = self.sleep_timer.as_mut() {
            *t -= dt;
            if *t <= 0.0 {
                self.sleep_timer = None;
                if self.busy
                    || self.model.is_busy()
                    || self.awaiting_answer
                    || self.model.phase == Phase::Speaking
                {
                    self.arm_sleep();
                } else {
                    self.sleep_now();
                }
            }
        }
        if let Some(t) = self.activity_watchdog.as_mut() {
            *t -= dt;
            if *t <= 0.0 {
                self.activity_watchdog = None;
                if !self.busy {
                    self.send(UIEvent::Settled);
                    self.arm_sleep();
                }
            }
        }
        if let Some(t) = self.answer_timer.as_mut() {
            *t -= dt;
            if *t <= 0.0 {
                self.answer_timer = None;
                self.resolve_answer(false);
            }
        }
        if let Some(t) = self.caption_timer.as_mut() {
            *t -= dt;
            if *t <= 0.0 {
                self.caption_timer = None;
                self.send(UIEvent::CaptionExpired);
            }
        }
        if let Some(t) = self.error_timer.as_mut() {
            *t -= dt;
            if *t <= 0.0 {
                self.error_timer = None;
                self.send(UIEvent::DismissError);
            }
        }
    }

    // MARK: speech / brain events

    /// Text from any source (wake word, voice loop, `--say`) goes to the brain.
    pub fn submit(&mut self, text: &str) {
        // dispatch(): a new request clears drawings, stops speech, cancels expiry and re-enters
        // the thinking phase.
        if self.model.phase == Phase::Speaking {
            self.effects.push(Effect::StopSpeaking);
        }
        self.caption_timer = None;
        self.reply_delivered = false;
        self.sleep_timer = None;
        self.busy = true;
        self.send(UIEvent::Heard(text.to_string()));
    }

    pub fn tool_started(&mut self) {
        self.send(UIEvent::ToolStarted);
    }

    /// The core is doing something; a 5 s watchdog settles when the brain is idle.
    pub fn activity(&mut self, text: &str) {
        self.send(UIEvent::Activity(text.to_string()));
        self.activity_watchdog = if self.busy {
            None
        } else {
            Some(ACTIVITY_WATCHDOG)
        };
    }

    /// Pi's final reply. Speaks it when `speak_replies`, otherwise shows it quietly.
    pub fn deliver_reply(&mut self, raw: &str) {
        let t = raw.trim();
        if t.is_empty() {
            return;
        }
        self.reply_delivered = true;
        if self.speak_replies {
            self.send(UIEvent::Reply(t.to_string()));
            self.effects.push(Effect::Speak(t.to_string()));
        } else {
            self.quiet(t);
        }
    }

    /// A reply shown but not spoken.
    pub fn quiet(&mut self, text: &str) {
        self.send(UIEvent::Quiet(text.to_string()));
        self.after_reply();
    }

    /// The speaker finished the reply (or the approval question).
    pub fn speech_finished(&mut self) {
        self.send(UIEvent::SpeechFinished);
        if self.awaiting_answer {
            self.answer_timer = Some(self.answer_timeout);
        } else {
            // The turn's speech is over, so the brain is no longer busy.
            self.busy = false;
            self.after_reply();
        }
    }

    /// Pi finished with nothing more to say.
    pub fn settled(&mut self) {
        self.busy = false;
        self.send(UIEvent::Settled);
        self.arm_sleep();
    }

    /// Fail with an error flicker and a caption that outlives the flash.
    pub fn fail(&mut self, message: &str) {
        self.busy = false;
        self.send(UIEvent::Failed(message.to_string()));
        self.error_timer = Some(self.error_flash);
        self.expire_caption(self.caption_life + 2.0);
    }

    pub fn dismiss_error(&mut self) {
        self.send(UIEvent::DismissError);
    }

    fn after_reply(&mut self) {
        self.arm_sleep();
        self.expire_caption(self.caption_life);
    }

    fn expire_caption(&mut self, after: f64) {
        self.caption_timer = Some(after);
    }

    /// Returns true if a reply was delivered this turn.
    pub fn reply_delivered(&self) -> bool {
        self.reply_delivered
    }

    // MARK: stop / tap

    /// Esc twice, mouse movement while acting, "stop", the menu's Stop, or a tap on the orb
    /// while busy. Always works, even mid-question.
    pub fn stop(&mut self) {
        self.effects.push(Effect::HaltHands);
        self.effects.push(Effect::InterruptBrain);
        self.effects.push(Effect::StopSpeaking);
        self.resolve_answer(false);
        self.busy = false;
        self.reply_delivered = false;
        self.activity_watchdog = None;
        self.caption_timer = None;
        self.answer_timer = None;
        self.send(UIEvent::Stopped);
        self.arm_sleep();
    }

    /// Tap on the orb: asleep wakes it, busy stops it, otherwise it goes to sleep.
    pub fn orb_tapped(&mut self) {
        if !self.model.is_awake() {
            self.wake();
        } else if self.model.is_busy() || self.busy {
            self.stop();
        } else {
            self.sleep_now();
        }
    }

    // MARK: approvals by voice

    /// Ask an approval question out loud and wait for a spoken answer.
    /// Unclear, or `answer_timeout` seconds of silence after the question, resolves to no.
    pub fn ask_approval(&mut self, req: ApprovalRequest) {
        if self.awaiting_answer || self.pending.is_some() {
            self.approval_queue.push(req);
            return;
        }
        self.begin_approval(req);
    }

    fn begin_approval(&mut self, req: ApprovalRequest) {
        let q = question_for(&req.summary, &req.app);
        self.pending = Some(req);
        self.answer_timer = None;
        self.answer_waiter_begin();
        // wakeForAnswer(): the orb must not fall asleep mid-question.
        self.sleep_timer = None;
        self.caption_timer = None;
        self.send(UIEvent::Ask(q.clone()));
        self.effects.push(Effect::Speak(q));
    }

    fn answer_waiter_begin(&mut self) {
        self.awaiting_answer = true;
    }

    /// Spoken answer: `Some(true)` yes, `Some(false)` no, `None` unclear (counts as no).
    pub fn answer(&mut self, yes: Option<bool>) {
        self.resolve_answer(yes.unwrap_or(false));
    }

    fn resolve_answer(&mut self, yes: bool) {
        self.answer_timer = None;
        if !self.awaiting_answer && self.pending.is_none() {
            self.awaiting_answer = false;
            return;
        }
        self.awaiting_answer = false;
        let had = self.pending.take().is_some();
        if had {
            self.last_answer = Some(yes);
            self.effects.push(Effect::Answer(yes));
        }
        self.send(UIEvent::CaptionExpired);
        self.arm_sleep();
        if had && !self.approval_queue.is_empty() {
            let next = self.approval_queue.remove(0);
            self.begin_approval(next);
        }
    }

    /// Number of approval requests waiting behind the active one.
    pub fn queued_approvals(&self) -> usize {
        self.approval_queue.len()
    }
}

/// Stub brain used by `--say "text"` until the Pi sidecar crate is wired: wakes the orb, submits
/// the text, then echoes a reply on a short deterministic timeline.
#[derive(Debug, Clone)]
pub struct EchoBrain {
    pub text: String,
    elapsed: f64,
    stage: u8,
    speech_for: f64,
}

impl EchoBrain {
    pub const TOOL_AT: f64 = 0.7;
    pub const REPLY_AT: f64 = 1.4;

    /// Wake the controller and submit `text`, returning the stub that will finish the turn.
    pub fn start(ctl: &mut AppController, text: &str) -> Self {
        ctl.wake();
        ctl.submit(text);
        Self::armed(text.to_string())
    }

    pub fn armed(text: String) -> Self {
        let speech_for = (0.5 + 0.045 * text.chars().count() as f64).clamp(0.6, 6.0);
        Self { text, elapsed: 0.0, stage: 0, speech_for }
    }

    pub fn reply_text(&self) -> String {
        format!("You said: {}", self.text)
    }

    pub fn done(&self) -> bool {
        self.stage >= 3
    }

    pub fn elapsed(&self) -> f64 {
        self.elapsed
    }

    /// Advance the stub turn. Returns true when it changed the controller's model.
    pub fn tick(&mut self, dt: f64, ctl: &mut AppController) -> bool {
        if dt <= 0.0 || self.done() {
            return false;
        }
        self.elapsed += dt;
        let before = (ctl.model.phase, ctl.model.caption.clone());
        match self.stage {
            0 if self.elapsed >= Self::TOOL_AT => {
                ctl.tool_started();
                ctl.activity("Working… (stub brain)");
                self.stage = 1;
            }
            1 if self.elapsed >= Self::REPLY_AT => {
                ctl.deliver_reply(&self.reply_text());
                ctl.settled();
                self.stage = 2;
            }
            2 if self.elapsed >= Self::REPLY_AT + self.speech_for => {
                ctl.speech_finished();
                self.stage = 3;
            }
            _ => {}
        }
        before.0 != ctl.model.phase || before.1 != ctl.model.caption
    }

    /// Word pulse level while the stub reply is "spoken".
    pub fn speaking_level(&self, t: f64) -> f32 {
        if self.stage == 2 {
            let pulse = 0.5 + 0.5 * (t * 9.0).sin();
            (0.25 + 0.6 * pulse) as f32
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- Reducer: ported from SelfTest.swift `wakeSleep()` ----

    #[test]
    fn reducer_wake_sleep_parity() {
        let mut m = UIModel::default();
        assert_eq!(m.phase, Phase::Asleep, "starts asleep");
        m = Reducer::reduce(m, UIEvent::Wake);
        assert_eq!(m.phase, Phase::Listening, "wake");
        m = Reducer::reduce(m, UIEvent::Level(0.7));
        assert_eq!(m.level, 0.7, "level while listening");
        m = Reducer::reduce(m, UIEvent::Heard("open safari".into()));
        assert_eq!(m.phase, Phase::Thinking, "heard -> thinking");
        assert_eq!(m.caption.as_deref(), Some("“open safari”"), "caption shows what was heard");
        m = Reducer::reduce(m, UIEvent::Level(0.9));
        assert_eq!(m.level, 0.0, "no level while thinking");
        m = Reducer::reduce(m, UIEvent::ToolStarted);
        assert_eq!(m.phase, Phase::Acting, "tool -> acting");
        m = Reducer::reduce(m, UIEvent::Activity("Clicking Save".into()));
        assert_eq!(m.caption.as_deref(), Some("Clicking Save"), "activity caption");
        m = Reducer::reduce(m, UIEvent::Reply("Done.".into()));
        assert_eq!(m.phase, Phase::Speaking, "reply -> speaking");
        m = Reducer::reduce(m, UIEvent::SpeechFinished);
        assert_eq!(m.phase, Phase::Listening, "speech done -> awake, listening");
        m = Reducer::reduce(m, UIEvent::Sleep);
        assert_eq!(m.phase, Phase::Asleep, "sleep");
        assert_eq!(m.caption, None, "sleep clears caption");
        m = Reducer::reduce(m, UIEvent::Level(0.8));
        assert_eq!(m.level, 0.0, "no level asleep");
        m = Reducer::reduce(m, UIEvent::Failed("oops".into()));
        assert_eq!(m.phase, Phase::Error, "error flicker");
        m = Reducer::reduce(m, UIEvent::DismissError);
        assert_eq!(m.phase, Phase::Asleep, "error from asleep returns to asleep");
        m = Reducer::reduce(m, UIEvent::Wake);
        m = Reducer::reduce(m, UIEvent::Failed("oops".into()));
        m = Reducer::reduce(m, UIEvent::DismissError);
        assert_eq!(m.phase, Phase::Listening, "error while awake returns to listening");
        m = Reducer::reduce(m, UIEvent::Heard("x".into()));
        m = Reducer::reduce(m, UIEvent::Stopped);
        assert_eq!(m.phase, Phase::Listening, "stop keeps it awake");
        m = Reducer::reduce(m, UIEvent::Sleep);
        m = Reducer::reduce(m, UIEvent::Stopped);
        assert_eq!(m.phase, Phase::Asleep, "stop keeps it asleep");
        // A spoken question returns to the busy phase after it is asked.
        m = Reducer::reduce(m, UIEvent::Wake);
        m = Reducer::reduce(m, UIEvent::Heard("send it".into()));
        m = Reducer::reduce(m, UIEvent::ToolStarted);
        m = Reducer::reduce(m, UIEvent::Ask("Is it okay to send?".into()));
        assert_eq!(m.phase, Phase::Speaking, "question is spoken");
        m = Reducer::reduce(m, UIEvent::SpeechFinished);
        assert_eq!(m.phase, Phase::Acting, "back to acting after the question");
        m = Reducer::reduce(m, UIEvent::Settled);
        assert_eq!(m.phase, Phase::Listening, "settled -> listening");
        assert!(!UIModel::default().is_busy(), "asleep is not busy");
    }

    #[test]
    fn waiter_captions_and_error_do_not_get_overwritten() {
        // heard while in error keeps the error phase but updates the caption
        let m = UIModel { phase: Phase::Error, resume_phase: Phase::Listening, ..Default::default() };
        let m = Reducer::reduce(m, UIEvent::Heard("open mail".into()));
        assert_eq!(m.phase, Phase::Error);
        assert_eq!(m.caption.as_deref(), Some("“open mail”"));
        // error captions survive CaptionExpired
        let m = Reducer::reduce(m, UIEvent::CaptionExpired);
        assert!(m.caption.is_some());
        // level clamps to 0..1
        let m = UIModel { phase: Phase::Listening, ..Default::default() };
        assert_eq!(Reducer::reduce(m.clone(), UIEvent::Level(3.5)).level, 1.0);
        assert_eq!(Reducer::reduce(m, UIEvent::Level(-2.0)).level, 0.0);
    }

    #[test]
    fn quiet_reply_shows_without_speaking() {
        let m = Reducer::reduce(UIModel::default(), UIEvent::Wake);
        let m = Reducer::reduce(m, UIEvent::Heard("hi".into()));
        let m = Reducer::reduce(m, UIEvent::Quiet("Hello.".into()));
        assert_eq!(m.phase, Phase::Listening);
        assert_eq!(m.caption.as_deref(), Some("Hello."));
    }

    #[test]
    fn ask_from_listening_returns_to_listening() {
        let m = UIModel::default();
        let m = Reducer::reduce(m, UIEvent::Wake);
        let m = Reducer::reduce(m, UIEvent::Ask("Is it okay?".into()));
        assert_eq!(m.phase, Phase::Speaking);
        let m = Reducer::reduce(m, UIEvent::SpeechFinished);
        assert_eq!(m.phase, Phase::Listening);
    }

    // ---- question formatting: from SelfTest.swift `speech()` ----

    #[test]
    fn approval_question_formatting() {
        assert_eq!(
            question_for("Click “Send” in Mail", "Mail"),
            "Is it okay to click Send in Mail?"
        );
        assert_eq!(
            question_for("Press Return", "Messages"),
            "Is it okay to press Return in Messages?"
        );
        assert_eq!(question_for("\"Delete file\"", ""), "Is it okay to delete file?");
    }

    // ---- AppController: wake, sleep arm/cancel, captions, errors ----

    #[test]
    fn wake_arms_sleep_and_it_expires_after_20s() {
        let mut c = AppController::new();
        c.wake();
        assert_eq!(c.model.phase, Phase::Listening);
        assert!(c.sleep_timer_armed());
        c.tick(19.9);
        assert_eq!(c.model.phase, Phase::Listening, "still awake before 20 s");
        c.tick(0.2);
        assert_eq!(c.model.phase, Phase::Asleep, "sleeps after 20 s idle");
    }

    #[test]
    fn sleep_arm_is_reset_by_wake_and_busy() {
        let mut c = AppController::new();
        c.wake();
        c.tick(15.0);
        c.wake();
        assert_eq!(c.sleep_timer_armed(), true, "wake re-arms the timer");
        c.tick(10.0);
        assert_eq!(c.model.phase, Phase::Listening, "timer restarted from 20 s");

        // busy phases re-arm instead of sleeping
        c.submit("open safari");
        assert_eq!(c.model.phase, Phase::Thinking);
        c.tick(25.0);
        assert_eq!(c.model.phase, Phase::Thinking, "never sleeps while busy");
        let _ = c.drain_effects();
        c.stop();
        assert_eq!(c.model.phase, Phase::Listening, "stop -> listening");
        c.tick(20.1);
        assert_eq!(c.model.phase, Phase::Asleep, "sleeps once idle again");
        let effects = c.drain_effects();
        assert!(effects.contains(&Effect::HaltHands));
        assert!(effects.contains(&Effect::InterruptBrain));
        assert!(effects.contains(&Effect::StopSpeaking));
    }

    #[test]
    fn sleep_cancelled_during_submit_and_restored_after_reply() {
        let mut c = AppController::new();
        c.wake();
        c.tick(10.0);
        c.submit("what time is it");
        assert!(!c.sleep_timer_armed(), "dispatch cancels the sleep timer");
        c.tick(30.0);
        assert_eq!(c.model.phase, Phase::Thinking);
        c.deliver_reply("It is noon.");
        assert_eq!(c.model.phase, Phase::Speaking);
        assert_eq!(c.drain_effects(), vec![Effect::Speak("It is noon.".into())]);
        c.tick(30.0);
        assert_eq!(c.model.phase, Phase::Speaking, "speaking re-arms the sleep timer");
        c.speech_finished();
        assert_eq!(c.model.phase, Phase::Listening);
        assert!(c.sleep_timer_armed(), "after a reply the sleep timer is armed again");
        c.tick(19.5);
        assert_eq!(c.model.phase, Phase::Listening);
        c.tick(1.0);
        assert_eq!(c.model.phase, Phase::Asleep);
    }

    #[test]
    fn caption_expires_after_reply_speech() {
        let mut c = AppController::new();
        c.wake();
        c.submit("open safari");
        c.deliver_reply("Done.");
        c.speech_finished();
        assert_eq!(c.model.caption.as_deref(), Some("Done."));
        c.tick(3.9);
        assert_eq!(c.model.caption.as_deref(), Some("Done."), "caption still up");
        c.tick(0.2);
        assert_eq!(c.model.caption, None, "caption expires after caption_life");
        assert_eq!(c.model.phase, Phase::Listening);
    }

    #[test]
    fn quiet_reply_starts_caption_expiry_immediately() {
        let mut c = AppController::new();
        c.speak_replies = false;
        c.wake();
        c.submit("open safari");
        c.deliver_reply("Done.");
        assert_eq!(c.model.phase, Phase::Listening, "quiet reply lands in listening");
        assert_eq!(c.model.caption.as_deref(), Some("Done."));
        assert!(c.drain_effects().is_empty(), "nothing spoken");
        c.tick(4.1);
        assert_eq!(c.model.caption, None);
    }

    #[test]
    fn fail_flashes_error_then_restores_phase_and_expires_caption() {
        let mut c = AppController::new();
        c.wake();
        c.submit("open safari");
        c.fail("Pi not found");
        assert_eq!(c.model.phase, Phase::Error);
        assert_eq!(c.model.caption.as_deref(), Some("Pi not found"));
        c.tick(1.3);
        assert_eq!(c.model.phase, Phase::Error, "flash lasts error_flash seconds");
        c.tick(0.2);
        assert_eq!(c.model.phase, Phase::Listening, "dismiss returns to listening when awake");
        assert_eq!(c.model.caption.as_deref(), Some("Pi not found"), "caption outlives the flash");
        c.tick(4.6);
        assert_eq!(c.model.caption, None, "error caption expires after caption_life + 2");
        // asleep -> error -> back to asleep
        let mut c2 = AppController::new();
        c2.fail("no mic");
        c2.tick(1.5);
        assert_eq!(c2.model.phase, Phase::Asleep, "error from asleep returns to asleep");
        c2.tick(4.6);
        assert_eq!(c2.model.caption, None, "error caption expires after caption_life + 2");
    }

    #[test]
    fn orb_tap_wakes_then_stops_then_sleeps() {
        let mut c = AppController::new();
        c.orb_tapped();
        assert_eq!(c.model.phase, Phase::Listening, "asleep orb tap wakes");
        c.orb_tapped();
        assert_eq!(c.model.phase, Phase::Asleep, "idle orb tap sleeps");
        c.orb_tapped();
        c.submit("open safari");
        assert_eq!(c.model.phase, Phase::Thinking);
        c.orb_tapped();
        assert_eq!(c.model.phase, Phase::Listening, "tap while busy stops");
        assert!(c.drain_effects().contains(&Effect::InterruptBrain));
    }

    #[test]
    fn activity_watchdog_settles_when_brain_idle() {
        let mut c = AppController::new();
        c.wake();
        c.activity("Clicking Save");
        assert_eq!(c.model.phase, Phase::Acting);
        c.tick(4.9);
        assert_eq!(c.model.phase, Phase::Acting);
        c.tick(0.2);
        assert_eq!(c.model.phase, Phase::Listening, "idle activity settles after 5 s");
    }

    // ---- approvals by voice ----

    #[test]
    fn approval_asks_yes() {
        let mut c = AppController::new();
        c.wake();
        c.submit("send it");
        c.tool_started();
        assert_eq!(c.model.phase, Phase::Acting);
        c.ask_approval(ApprovalRequest { summary: "Click “Send” in Mail".into(), app: "Mail".into() });
        assert!(c.awaiting_answer);
        assert_eq!(c.model.phase, Phase::Speaking, "question is spoken");
        assert_eq!(c.model.caption.as_deref(), Some("Is it okay to click Send in Mail?"));
        assert!(!c.sleep_timer_armed(), "no sleep while waiting for an answer");
        assert!(c.drain_effects().contains(&Effect::Speak("Is it okay to click Send in Mail?".into())));

        c.speech_finished();
        assert_eq!(c.model.phase, Phase::Acting, "returns to acting after the question");
        assert_eq!(c.model.caption.as_deref(), Some("Is it okay to click Send in Mail?"), "caption stays for the answer");

        c.answer(Some(true));
        assert!(!c.awaiting_answer);
        assert_eq!(c.last_answer(), Some(true));
        assert_eq!(c.model.caption, None, "caption clears when the question is resolved");
        assert!(c.drain_effects().contains(&Effect::Answer(true)));
    }

    #[test]
    fn approval_no_and_unclear() {
        let mut c = AppController::new();
        c.wake();
        c.ask_approval(ApprovalRequest { summary: "Press Return".into(), app: "Messages".into() });
        c.speech_finished();
        c.answer(Some(false));
        assert_eq!(c.last_answer(), Some(false));
        assert!(c.drain_effects().contains(&Effect::Answer(false)));
        assert_eq!(c.model.phase, Phase::Listening);

        // Unclear spoken answer counts as no.
        c.ask_approval(ApprovalRequest { summary: "Delete “Draft”".into(), app: "Notes".into() });
        c.speech_finished();
        c.answer(None);
        assert_eq!(c.last_answer(), Some(false));
        assert!(c.drain_effects().contains(&Effect::Answer(false)));
    }

    #[test]
    fn approval_times_out_after_15s_of_silence() {
        let mut c = AppController::new();
        c.wake();
        c.ask_approval(ApprovalRequest { summary: "Click “Buy”".into(), app: "Safari".into() });
        c.speech_finished();
        c.tick(14.9);
        assert!(c.awaiting_answer, "waits 15 s after the question finished");
        assert!(!c.drain_effects().contains(&Effect::Answer(false)));
        c.tick(0.2);
        assert!(!c.awaiting_answer);
        assert_eq!(c.last_answer(), Some(false), "silence is no");
        assert!(c.drain_effects().contains(&Effect::Answer(false)));
        assert_eq!(c.model.phase, Phase::Listening);
        assert!(c.sleep_timer_armed());
    }

    #[test]
    fn approval_does_not_sleep_while_waiting() {
        let mut c = AppController::new();
        c.wake();
        c.ask_approval(ApprovalRequest { summary: "Click “Send”".into(), app: "Mail".into() });
        // No speechFinished yet: the answer timer is not running and the orb stays awake.
        c.tick(25.0);
        assert!(c.awaiting_answer, "no timeout before the question was spoken");
        assert_ne!(c.model.phase, Phase::Asleep);
        c.sleep_now();
        assert_ne!(c.model.phase, Phase::Asleep, "cannot sleep mid-question");
        // The question finished being spoken: the 15 s answer timer runs and the orb still stays
        // awake even when a full wake timeout would have elapsed.
        c.speech_finished();
        assert!(c.awaiting_answer);
        c.tick(20.1);
        // 20.1 s covers the 15 s answer timeout: the question times out as "no" and only then may
        // the orb sleep.
        assert!(!c.awaiting_answer);
        assert_eq!(c.last_answer(), Some(false), "silence times out to no");
        // Answering arms the sleep timer again.
        c.ask_approval(ApprovalRequest { summary: "Click “Buy”".into(), app: "Safari".into() });
        c.speech_finished();
        c.tick(10.0);
        assert!(c.awaiting_answer && c.model.phase != Phase::Asleep, "awake while waiting");
        c.answer(Some(true));
        c.tick(19.9);
        assert_ne!(c.model.phase, Phase::Asleep, "sleep timer restarted after the answer");
        c.tick(0.2);
        assert_eq!(c.model.phase, Phase::Asleep);
    }

    #[test]
    fn stop_resolves_pending_question_as_no() {
        let mut c = AppController::new();
        c.wake();
        c.ask_approval(ApprovalRequest { summary: "Click “Send”".into(), app: "Mail".into() });
        c.speech_finished();
        c.stop();
        assert!(!c.awaiting_answer);
        assert_eq!(c.last_answer(), Some(false));
        let effects = c.drain_effects();
        assert!(effects.contains(&Effect::Answer(false)), "stop denies the pending approval");
        assert_eq!(c.model.phase, Phase::Listening);
        assert!(c.model.caption.is_none());
    }

    #[test]
    fn approvals_queue_while_one_is_active() {
        let mut c = AppController::new();
        c.wake();
        c.ask_approval(ApprovalRequest { summary: "Click “Send”".into(), app: "Mail".into() });
        c.ask_approval(ApprovalRequest { summary: "Click “Delete”".into(), app: "Notes".into() });
        assert_eq!(c.queued_approvals(), 1);
        c.speech_finished();
        c.answer(Some(true));
        assert!(c.awaiting_answer, "the queued request becomes active");
        assert_eq!(c.model.caption.as_deref(), Some("Is it okay to click Delete in Notes?"));
        c.speech_finished();
        c.answer(Some(false));
        assert!(!c.awaiting_answer);
        assert_eq!(c.last_answer(), Some(false));
        let _ = c.drain_effects();
        assert_eq!(c.queued_approvals(), 0);
    }

    // ---- stub brain for --say ----

    #[test]
    fn echo_brain_wakes_submits_replies_and_settles() {
        let mut c = AppController::new();
        let mut echo = EchoBrain::start(&mut c, "open safari");
        assert_eq!(c.model.phase, Phase::Thinking);
        assert_eq!(c.model.caption.as_deref(), Some("“open safari”"));
        assert!(!echo.tick(0.5, &mut c));
        assert!(echo.tick(0.3, &mut c));
        assert_eq!(c.model.phase, Phase::Acting);
        assert!(echo.tick(0.7, &mut c));
        assert_eq!(c.model.phase, Phase::Speaking, "echo reply is spoken");
        assert_eq!(c.model.caption.as_deref(), Some("You said: open safari"));
        assert!(c.drain_effects().iter().any(|e| matches!(e, Effect::Speak(t) if t == "You said: open safari")));
        assert!(echo.speaking_level(0.05) > 0.0);
        assert!(echo.tick(1.5, &mut c));
        assert_eq!(c.model.phase, Phase::Listening, "speech finished returns to listening");
        assert!(echo.done());
        assert!(!c.model.is_busy());
    }
}
