//! Backend runtime that ties the five crates together: hands HTTP server + macOS hands, Pi
//! sidecar, ears (mic + VAD + STT), mouth (TTS), and one orchestrator thread that owns the
//! conversation state machine. The Rune windows only display a [`Snapshot`] and send [`Cmd`]s.
//!
//! Headless tooling (`--snap`, `--tree`, …) never starts the runtime so renders stay fast and
//! silent.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use wingman_brain::bundle;
use wingman_brain::pi::PiSpec;
use wingman_brain::{LiveBrain, LiveOut, LiveSpec, DirectBrain, DirectSpec, PiEvent, SidecarEvent, SidecarStatus, direct};
use wingman_core::config::WingmanConfig;
use wingman_ears::{AudioIn, AudioOut, CaptureConfig, CaptureEvent, ParakeetStt, SttEngine, VadConfig};
use wingman_hands::server::HandsServer;
use wingman_hands::timing::{self, Event as Perf, Trace};
#[cfg(target_os = "macos")]
use wingman_hands::live;
use wingman_hands::{ApprovalRequest, Hands};
use wingman_mouth::cache::PhraseCache;
use wingman_mouth::gemini::GeminiTts;
use wingman_mouth::cache::DONES;
use wingman_mouth::spoken::{self, spoken};
use wingman_mouth::tts::TtsEngine;

use crate::state::{AppController, ApprovalRequest as UiApproval, Effect, Phase, UIEvent};

/// Everything the orb view needs to draw, mirrored from the orchestrator.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub phase: Phase,
    pub caption: Option<String>,
    pub awake: bool,
    pub level: f32,
    pub brain_status: String,
    pub chat: Chat,
    pub question: Option<(u64,String)>,
}

/// The conversation panel beside the orb.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Chat {
    pub sharing: bool,
    /// What Wingman heard.
    pub you: String,
    /// What it is saying, or last said.
    pub wingman: String,
    /// What it is doing right now.
    pub doing: String,
    pub visible: bool,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self { question: None, phase: Phase::Asleep, caption: None, awake: false, level: 0.0, brain_status: String::new(), chat: Chat::default() }
    }
}

#[derive(Debug, Clone)]
pub enum Cmd {
    /// Orb tapped: wake / stop / sleep.
    Tap,
    /// Stop everything (menu Stop).
    Stop,
    /// The person moved the mouse while Wingman was using it.
    Takeover,
    /// Settings: wake up or go to sleep.
    Awake(bool),
    /// Inject text as if spoken (`--say`).
    Say(String),
    Answer(u64,bool),
    /// Ask Pi to answer a text prompt directly (no wake word).
    Ask(String),
    /// Feed 16 kHz mono PCM through the real STT + routing path (`--hear wav`).
    Hear(Vec<f32>),
    /// Reload config.json (menu settings change).
    ReloadConfig,
    /// Settings: say a line in the current voice.
    PreviewVoice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Discard,
    StopAll,
    Sleep,
    Wake,
    WakeAndSend,
    Send,
    Answer(bool),
}

struct RouteCtx {
    awake: bool,
    busy: bool,
    awaiting_answer: bool,
    gated: bool,
}

// MARK: voice routing (port of VoiceRouter)

fn normalize(s: &str) -> String {
    let folded = s.to_lowercase().replace('’', "'");
    let kept: String = folded
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '\'' { c } else { ' ' })
        .collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ").replace('\'', "")
}

const STOP_PHRASES: &[&str] = &[
    "stop", "cancel", "stop it", "stop that", "stop stop", "wait stop", "wait stop it", "wait cancel",
    "no stop", "stop please", "please stop", "cancel that", "cancel it", "never mind", "nevermind",
    "abort", "hold on stop", "stop talking", "be quiet", "quiet", "enough", "stop stop stop",
    "wait wait stop",
];
const SLEEP_PHRASES: &[&str] = &[
    "go to sleep", "thats all", "that is all", "thats it", "that will be all", "goodnight",
    "good night", "sleep", "thats all thanks", "thats all thank you", "go to sleep now",
    "thank you thats all",
];
const FILLER_LEAD: &[&str] = &["hey", "ok", "okay", "hi", "yo", "hello"];
const YES_WORDS: &[&str] = &[
    "yes", "yeah", "yep", "yup", "sure", "ok", "okay", "alright", "affirmative", "correct", "please",
    "absolutely", "definitely",
];
const NO_WORDS: &[&str] = &[
    "no", "nope", "nah", "dont", "not", "stop", "cancel", "never", "wait", "deny", "negative", "hold",
];
const YES_PHRASES: &[&str] = &["go ahead", "do it", "go for it", "thats fine", "sounds good", "i approve", "you can"];

fn is_stop(text: &str) -> bool {
    STOP_PHRASES.contains(&normalize(text).as_str())
}
fn is_sleep(text: &str) -> bool {
    SLEEP_PHRASES.contains(&normalize(text).as_str())
}

fn edit_distance(a: &str, b: &str) -> usize {
    let x: Vec<char> = a.chars().collect();
    let y: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=y.len()).collect();
    for i in 1..=x.len() {
        let mut cur = vec![i; y.len() + 1];
        for j in 1..=y.len() {
            let cost = usize::from(x[i - 1] != y[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    prev[y.len()]
}

fn close(a: &str, b: &str) -> bool {
    let (ac, bc): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if ac.is_empty() || ac[0] != bc[0] || ac.len().abs_diff(bc.len()) > 2 {
        return false;
    }
    let limit = if bc.len() >= 7 { 2 } else if bc.len() >= 5 { 1 } else { 0 };
    edit_distance(a, b) <= limit
}

/// If the text starts with the wake name (or a close mishearing), return the rest.
fn strip_name(text: &str, name: &str) -> Option<String> {
    let target = normalize(name).replace(' ', "");
    if target.is_empty() {
        return None;
    }
    let raw: Vec<&str> = text.split_whitespace().collect();
    let mut i = 0;
    if i < raw.len() && FILLER_LEAD.contains(&normalize(raw[i]).as_str()) {
        i += 1;
    }
    if i >= raw.len() {
        return None;
    }
    let first = normalize(raw[i]).replace(' ', "");
    let mut consumed = 0;
    if close(&first, &target) {
        consumed = 1;
    } else if i + 1 < raw.len() {
        let joined = format!("{}{}", first, normalize(raw[i + 1]).replace(' ', ""));
        if first.chars().count() >= 2 && close(&joined, &target) {
            consumed = 2;
        }
    }
    if consumed == 0 {
        return None;
    }
    let rest = raw[i + consumed..].join(" ");
    Some(rest.trim_matches(|c: char| " ,.:;-—!?".contains(c) || c.is_whitespace()).to_string())
}

fn parse_yes_no(text: &str) -> Option<bool> {
    let n = normalize(text);
    let words: Vec<&str> = n.split_whitespace().collect();
    if words.iter().any(|w| NO_WORDS.contains(w)) || n.contains("do not") {
        return Some(false);
    }
    if words.iter().any(|w| YES_WORDS.contains(w)) || YES_PHRASES.iter().any(|p| n.contains(p)) {
        return Some(true);
    }
    None
}

fn route(text: &str, ctx: &RouteCtx, wake_name: &str) -> Route {
    let trimmed = text.trim();
    if normalize(trimmed).is_empty() {
        return Route::Discard;
    }
    let named = strip_name(trimmed, wake_name);
    let body = named.as_deref().unwrap_or(trimmed);

    if is_stop(body) {
        return if ctx.busy || ctx.awaiting_answer { Route::StopAll } else { Route::Discard };
    }
    if ctx.gated {
        return Route::Discard;
    }
    if ctx.awaiting_answer {
        return Route::Answer(parse_yes_no(trimmed).unwrap_or(false));
    }
    // No wake word: any speech while the app is alive is a request. The name is optional.
    if named.as_deref().is_some_and(|r| r.is_empty()) {
        return Route::Wake;
    }
    if ctx.awake && is_sleep(body) {
        return Route::Sleep;
    }
    if ctx.awake {
        Route::Send
    } else {
        Route::WakeAndSend
    }
}

/// Reads a WAV for `--hear`: mono 16 kHz PCM (i16 or f32). Converts to f32.
fn load_wav_16k(path: &str) -> Result<Vec<f32>, String> {
    let mut reader = hound::WavReader::open(path).map_err(|e| e.to_string())?;
    let spec = reader.spec();
    if spec.channels != 1 {
        return Err(format!("expected mono, got {} channels", spec.channels));
    }
    if spec.sample_rate != 16_000 {
        return Err(format!("expected 16000 Hz, got {}", spec.sample_rate));
    }
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i16>()
                .map(|s| s.map(|v| v as f32 * scale).map_err(|e| e.to_string()))
                .collect::<Result<_, _>>()?
        }
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .map(|s| s.map_err(|e| e.to_string()))
            .collect::<Result<_, _>>()?,
    };
    Ok(samples)
}

// MARK: runtime handle

struct RuntimeHandle {
    snap: Arc<Mutex<Snapshot>>,
    cmd_tx: mpsc::Sender<BackendMsg>,
}

static RUNTIME: OnceLock<Option<RuntimeHandle>> = OnceLock::new();
static WAKER: Mutex<Option<rune::Waker>> = Mutex::new(None);

/// True when Rune tooling (snapshots, traces) is driving the binary: no mic, no Pi, no speakers.
pub fn is_headless() -> bool {
    std::env::args().any(|a| {
        matches!(
            a.as_str(),
            "--snap" | "--tree" | "--list-windows" | "--list-scenes" | "--trace" | "--frames"
                | "--strip" | "--first-pixels" | "--script" | "--desktop" | "--video" | "--html"
                | "--self-check"
        )
    })
}

/// True when running as an installed `.app`: stderr goes to `~/Library/Logs/Wingman/wingman.log`
/// and the live-loop trace is always on (mic levels excluded).
static LOG_TO_FILE: AtomicBool = AtomicBool::new(false);

fn in_app_bundle() -> bool {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().contains(".app/Contents/MacOS/"))
        .unwrap_or(false)
}

/// Dev diagnostics: set `WINGMAN_DEBUG=1` to trace the live loop on stderr.
pub fn dlog(msg: impl AsRef<str>) {
    if std::env::var_os("WINGMAN_DEBUG").is_some() || LOG_TO_FILE.load(Ordering::Relaxed) {
        eprintln!("[wingman] {}", msg.as_ref());
    }
}

pub fn wake_ui() {
    if let Ok(g) = WAKER.lock()
        && let Some(w) = g.as_ref()
    {
        w();
    }
}

/// Called by the orb window's `setup`: stores the waker and starts the backend once.
pub fn setup(waker: rune::Waker) {
    if let Ok(mut g) = WAKER.lock() {
        *g = Some(waker);
    }
    if is_headless() {
        return;
    }
    if in_app_bundle() && wingman_hands::logfile::redirect_stderr().is_some() {
        LOG_TO_FILE.store(true, Ordering::Relaxed);
        if timing::init().is_err() { dlog("Timing log unavailable"); }
        dlog(format!("Wingman {} started", env!("CARGO_PKG_VERSION")));
    }
    crate::tray::install();
    let _ = RUNTIME.get_or_init(|| start_backend());
    if let Some(rt) = RUNTIME.get().and_then(|o| o.as_ref()) {
        if let Some(text) = crate::window::cli().say.clone() {
            let _ = rt.cmd_tx.send(BackendMsg::Cmd(Cmd::Say(text)));
        }
        if let Some(path) = crate::window::cli().hear.clone() {
            match load_wav_16k(&path) {
                Ok(samples) => {
                    dlog(format!("--hear {} ({} samples)", path, samples.len()));
                    let _ = rt.cmd_tx.send(BackendMsg::Cmd(Cmd::Hear(samples)));
                }
                Err(e) => eprintln!("[wingman] --hear: {e}"),
            }
        }
    }
    // 30 fps wake for the orb animator while the app runs.
    std::thread::Builder::new()
        .name("wingman-ui-ticker".into())
        .spawn(|| loop {
            std::thread::sleep(Duration::from_millis(33));
            if let Some(wake) = crate::window::ANNOTATION_WAKE.lock().unwrap().as_ref() { wake(); }
            wake_ui();
        })
        .ok();
}

pub fn snapshot() -> Option<Snapshot> {
    let rt = RUNTIME.get()?.as_ref()?;
    rt.snap.lock().ok().map(|g| g.clone())
}

pub fn send(cmd: Cmd) -> bool {
    match RUNTIME.get().and_then(|o| o.as_ref()) {
        Some(rt) => rt.cmd_tx.send(BackendMsg::Cmd(cmd)).is_ok(),
        None => false,
    }
}

pub fn stop() {
    let _ = send(Cmd::Stop);
}

/// Re-read config.json and apply live settings (voice, model, thinking, freedom, speak replies).
pub fn reload_config() {
    let _ = send(Cmd::ReloadConfig);
}

// MARK: TTS worker

struct TtsJob {
    trace: Option<Trace>,
    gen_id: u64,
    text: String,
}

enum WorkerMsg {
    Job(TtsJob),
    Reload(WingmanConfig),
}

struct TtsEnginePair {
    primary: Box<dyn TtsEngine>,
    fallback: Option<Box<dyn TtsEngine>>,
}

pub fn key_kind(p: direct::Provider) -> wingman_mouth::keystore::Kind {
    match p {
        direct::Provider::DeepSeek => wingman_mouth::keystore::Kind::DeepSeek,
        direct::Provider::OpenCodeGo => wingman_mouth::keystore::Kind::OpenCodeGo,
    }
}

fn brain_key(cfg: &WingmanConfig) -> Option<String> {
    wingman_mouth::keystore::load(key_kind(direct::choose(&cfg.model).0))
}

fn brain_spec(cfg: &WingmanConfig, key: Option<String>) -> DirectSpec {
    let (provider, model) = direct::choose(&cfg.model);
    DirectSpec {
        url: provider.url().into(),
        key,
        model: model.id,
        images: model.images,
        thinking: cfg.thinking.clone(),
        fresh_session_after: Duration::from_secs_f64(cfg.fresh_session_after.max(0.0)),
        max_tool_calls: cfg.max_tool_calls,
        max_request: Duration::from_secs_f64(cfg.max_request_seconds.max(1.0)),
    }
}

/// How to start Pi, when it is switched on and present.
fn pi_spec(cfg: &WingmanConfig, server: Option<&HandsServer>) -> Option<PiSpec> {
    let rt = cfg.use_pi.then(bundle::resolve).flatten()?;
    let mut spec = PiSpec::from_config(cfg, &rt);
    spec.env.extend(server.into_iter().flat_map(|s| s.env()));
    Some(spec)
}

fn build_engines(cfg: &WingmanConfig) -> Option<TtsEnginePair> {
    // Gemini is the only voice.
    let gemini = GeminiTts::from_config(cfg)?.with_first_audio_timeout(Duration::from_secs(5));
    Some(TtsEnginePair { primary: Box::new(gemini) as Box<dyn TtsEngine>, fallback: None })
}

/// Live conversation. The key is only looked up when it is switched on.
fn live_spec(cfg: &WingmanConfig) -> LiveSpec {
    LiveSpec {
        key: (cfg.live_voice && cfg!(target_os = "macos")).then(wingman_mouth::gemini::load_api_key).flatten(),
        voice: cfg.effective_gemini_voice().into(),
        fresh_session_after: Duration::from_secs_f64(cfg.fresh_session_after.max(0.0)),
        max_tool_calls: cfg.max_tool_calls,
        max_request: Duration::from_secs_f64(cfg.max_request_seconds.max(10.0)),
    }
}

/// Load the key off the caller's thread, then let the mic use the live connection.
fn set_live(live: Arc<LiveBrain>, on: Arc<AtomicBool>, cfg: WingmanConfig) {
    std::thread::spawn(move || {
        let spec = live_spec(&cfg);
        on.store(spec.key.is_some(), Ordering::Relaxed);
        if cfg.live_voice && spec.key.is_none() {
            eprintln!("[wingman] live conversation is on but there is no Gemini key");
        }
        live.configure(spec);
    });
}

#[cfg(not(target_os = "macos"))]
fn connect_live() -> wingman_brain::live::Connect {
    Arc::new(|_, _| None) // the connection uses macOS networking
}

#[cfg(target_os = "macos")]
fn connect_live() -> wingman_brain::live::Connect {
    use wingman_brain::live::{URL, Wire, WireEvent};
    use wingman_hands::ws::{Event, Socket};
    struct Line(Socket);
    impl Wire for Line {
        fn send(&self, text: &str) { self.0.send(text) }
    }
    Arc::new(|key, tell| {
        let socket = Socket::open(URL, key, Box::new(move |ev| tell(match ev {
            Event::Message(m) => WireEvent::Message(m),
            Event::Closed(why) => WireEvent::Closed(why),
        })))?;
        Some(Box::new(Line(socket)) as Box<dyn Wire>)
    })
}

/// Record the stock phrases in the chosen voice on the side, so "On it." plays instantly.
fn prewarm(cfg: &WingmanConfig) {
    let cfg = cfg.clone();
    std::thread::spawn(move || {
        if let Some(p) = build_engines(&cfg) {
            PhraseCache::new().prewarm(p.primary.as_ref());
        }
    });
}

// MARK: orchestrator

#[derive(Debug)]
enum BackendMsg {
    Ear(CaptureEvent, Option<Trace>),
    Pi(SidecarEvent),
    Approval(UiApproval, mpsc::Sender<bool>),
    Cmd(Cmd),
    /// Talk key down / up.
    Hold(bool),
    /// The person finished a live request; the model already has the sound.
    LiveTurn(Trace),
    /// The last seconds of speech so far, to show the words while they talk.
    Partial(Vec<f32>),
    Audio { gen_id: u64, chunk: Vec<f32>, first: Option<Trace> },
    TtsDone { gen_id: u64, ok: bool },
    /// A quick command finished. `turn` says which request it belonged to.
    Quick { turn: usize, text: String, did: String, result: Result<(), wingman_hands::WingError> },
}

fn platform_hands(approver: wingman_hands::Approver, freedom: wingman_hands::FreedomLevel) -> Arc<dyn Hands> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(wingman_hands::mac::MacHands::new().with_freedom(freedom).with_approver(approver))
    }
    #[cfg(target_os = "linux")]
    {
        Arc::new(wingman_hands::linux::LinuxHands::new().with_freedom(freedom).with_approver(approver))
    }
    #[cfg(target_os = "windows")]
    {
        Arc::new(wingman_hands::windows::WindowsHands::new().with_freedom(freedom).with_approver(approver))
    }
}

fn start_backend() -> Option<RuntimeHandle> {
    let cfg = WingmanConfig::load();
    let snap = Arc::new(Mutex::new(Snapshot::default()));
    let (msg_tx, msg_rx) = mpsc::channel::<BackendMsg>();

    // --- hands + server ---
    let (approval_tx, approval_rx) = mpsc::channel::<(UiApproval, mpsc::Sender<bool>)>();
    // Bridge approval callback (called on HTTP thread) into the orchestrator channel.
    let approval_msg_tx = msg_tx.clone();
    std::thread::Builder::new()
        .name("wingman-approval-bridge".into())
        .spawn(move || {
            while let Ok((req, resp)) = approval_rx.recv() {
                if approval_msg_tx.send(BackendMsg::Approval(req, resp)).is_err() {
                    break;
                }
            }
        })
        .ok();

    let approval_tx = Mutex::new(approval_tx);
    let approver: wingman_hands::Approver = Arc::new(move |req: &ApprovalRequest| {
        let (tx, rx) = mpsc::channel::<bool>();
        let ui_req = UiApproval { summary: req.summary.clone(), app: req.app.clone() };
        let sent = approval_tx.lock().map(|g| g.send((ui_req, tx)).is_ok()).unwrap_or(false);
        if !sent {
            return false;
        }
        rx.recv_timeout(Duration::from_secs(20)).unwrap_or(false)
    });
    let hands: Arc<dyn Hands> = platform_hands(approver, cfg.freedom);
    let hands_dyn: Arc<dyn Hands> = hands.clone();
    let server = match HandsServer::start(hands_dyn.clone()) {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("[wingman] hands server failed: {e}");
            None
        }
    };

    // --- brain ---
    let (pi_tx, pi_rx) = mpsc::channel::<SidecarEvent>();
    let pi_msg_tx = msg_tx.clone();
    std::thread::Builder::new()
        .name("wingman-brain-bridge".into())
        .spawn(move || {
            while let Ok(ev) = pi_rx.recv() {
                if pi_msg_tx.send(BackendMsg::Pi(ev)).is_err() {
                    break;
                }
            }
        })
        .ok();
    // Finding the key can take a second; speech recognition loads meanwhile.
    let key_cfg = cfg.clone();
    let key_job = std::thread::spawn(move || brain_key(&key_cfg));

    let live_hands = hands_dyn.clone();
    let live_gate = server.as_ref().map(|s| s.action_gate.clone()).unwrap_or_default();
    let live_brain = Arc::new(LiveBrain::start(
        live_spec(&WingmanConfig { live_voice: false, ..cfg.clone() }),
        Arc::new(move |req| wingman_hands::server::dispatch(&*live_hands, &req, &live_gate)),
        connect_live(),
        pi_tx.clone(),
    ));
    let live_on = Arc::new(AtomicBool::new(false));
    if cfg.live_voice {
        set_live(live_brain.clone(), live_on.clone(), cfg.clone());
    }

    // --- ears: mic thread with gate flag ---
    let asking = Arc::new(AtomicBool::new(false));
    let partial_busy = Arc::new(AtomicBool::new(false));
    let (ear_live, ear_live_on, ear_asking, ear_partial) = (live_brain.clone(), live_on.clone(), asking.clone(), partial_busy.clone());
    let ear_hands = hands_dyn.clone();
    let gate = Arc::new(AtomicBool::new(false));
    let ear_msg_tx = msg_tx.clone();
    let ear_gate = gate.clone();
    let vad_cfg = VadConfig {
        // Hands-free: wait out a thinking pause instead of cutting the sentence up.
        piece_silence: (cfg.piece_silence as f32).max(1.2),
        request_end_silence: (cfg.request_end_silence as f32).max(2.0),
        ..VadConfig::default()
    };
    let hands_free = Arc::new(AtomicBool::new(cfg.hands_free));
    let ear_hands_free = hands_free.clone();
    let (hold_tx, hold_rx) = mpsc::channel();
    wingman_hands::hold::watch(move |ev| {
        let trace = (ev == wingman_hands::hold::HoldEvent::Release).then(|| {
            let t = Trace::new(Instant::now());
            t.mark(Perf::Release);
            t
        });
        let _ = hold_tx.send((ev, trace));
    });
    std::thread::Builder::new()
        .name("wingman-ears-thread".into())
        .spawn(move || {
            #[cfg(target_os = "macos")]
            let live_key = (std::env::var_os("WINGMAN_CLOUD_LIVE").as_deref() == Some(std::ffi::OsStr::new("1")))
                .then(wingman_mouth::gemini::load_api_key)
                .flatten()
                .and_then(|key| std::ffi::CString::new(key).ok());
            #[cfg(target_os = "macos")]
            let mut streaming = false;
            let mut audio_in = match AudioIn::start(CaptureConfig { vad: vad_cfg, ..CaptureConfig::default() }) {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("[wingman] mic unavailable: {e}");
                    return;
                }
            };
            dlog("mic opened");
            let mut ignoring = false;
            let mut release = None;
            let mut talking_live = false;
            // What has been said during this hold, for showing the words as they come.
            let mut said: Option<(Vec<f32>, Instant)> = None;
            loop {
                while let Ok((ev, trace)) = hold_rx.try_recv() {
                    use wingman_hands::hold::HoldEvent;
                    let talking = match ev {
                        HoldEvent::Press => {
                            release = None;
                            audio_in.begin_forced();
                            continue;
                        }
                        HoldEvent::Talking => {
                            #[cfg(target_os = "macos")]
                            if let Some(key) = &live_key && !live::task_active() {
                                live::start(key);
                                streaming = true;
                            }
                            // A yes or no to a question is heard here, never by the model.
                            if ear_live_on.load(Ordering::Relaxed) && !ear_asking.load(Ordering::Relaxed) {
                                ear_hands.resume();
                                ear_live.talk();
                                talking_live = true;
                            }
                            said = Some((Vec::new(), Instant::now()));
                            true
                        }
                        HoldEvent::Release => {
                            #[cfg(target_os = "macos")]
                            if streaming {
                                live::audio(&audio_in.take_live());
                                live::finish();
                                streaming = false;
                            }
                            said = None;
                            if talking_live {
                                ear_live.audio(audio_in.take_live());
                                // Before the end goes out, so its first answer finds the request open.
                                let t = trace.unwrap_or_else(|| Trace::new(Instant::now()));
                                let _ = ear_msg_tx.send(BackendMsg::Hold(false));
                                let _ = ear_msg_tx.send(BackendMsg::LiveTurn(t));
                                ear_live.end();
                                talking_live = false;
                            }
                            release = trace;
                            audio_in.end_forced();
                            false
                        }
                        HoldEvent::Cancel => {
                            #[cfg(target_os = "macos")]
                            if streaming {
                                live::cancel();
                                streaming = false;
                            }
                            said = None;
                            if talking_live {
                                ear_live.cancel();
                                talking_live = false;
                            }
                            audio_in.cancel_forced();
                            false
                        }
                    };
                    let _ = ear_msg_tx.send(BackendMsg::Hold(talking));
                }
                if let Some((words, last)) = &mut said {
                    let new = audio_in.take_live();
                    words.extend(new.iter().map(|s| *s as f32 / 32768.0));
                    let extra = words.len().saturating_sub(PARTIAL_SAMPLES);
                    words.drain(..extra);
                    if last.elapsed() >= PARTIAL_EVERY && !ear_partial.swap(true, Ordering::Relaxed) {
                        *last = Instant::now();
                        let _ = ear_msg_tx.send(BackendMsg::Partial(words.clone()));
                    }
                    #[cfg(target_os = "macos")]
                    if streaming {
                        live::audio(&new);
                    }
                    if talking_live {
                        ear_live.audio(new);
                    }
                }
                match audio_in.events().recv_timeout(Duration::from_millis(50)) {
                    Ok(ev) => {
                        let timing = if matches!(&ev, CaptureEvent::Utterance { forced: true, .. }) {
                            release.take()
                        } else { None };
                        if ear_msg_tx.send(BackendMsg::Ear(ev, timing)).is_err() {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                // With the talk key, speech stops the moment it is pressed, so the mic never needs closing.
                let want = ear_gate.load(Ordering::Relaxed) && ear_hands_free.load(Ordering::Relaxed);
                if want != ignoring {
                    ignoring = want;
                    audio_in.set_ignoring(want);
                }
            }
            #[cfg(target_os = "macos")]
            live::cancel();
            audio_in.stop();
        })
        .ok();

    // --- mouth worker ---
    let (tts_tx, tts_rx) = mpsc::channel::<WorkerMsg>();
    let mouth_msg_tx = msg_tx.clone();
    let mouth_cfg = cfg.clone();
    let live_gen = Arc::new(AtomicU64::new(0));
    let mouth_gen = live_gen.clone();
    let busy_flag = Arc::new(AtomicBool::new(false));
    let esc_tx = msg_tx.clone();
    // Both stop the hands right here: the orchestrator may be busy turning speech into text.
    let esc_hands = hands_dyn.clone();
    wingman_hands::stop::watch_double_esc(busy_flag.clone(), move || {
        esc_hands.halt();
        dlog("esc twice");
        let _ = esc_tx.send(BackendMsg::Cmd(Cmd::Stop));
    });
    let mouse_tx = msg_tx.clone();
    let (mouse_hands, acting) = (hands_dyn.clone(), hands_dyn.clone());
    wingman_hands::stop::watch_mouse(busy_flag.clone(), move || acting.injecting(), move || {
        mouse_hands.halt();
        dlog("mouse taken over");
        let _ = mouse_tx.send(BackendMsg::Cmd(Cmd::Takeover));
    });
    std::thread::Builder::new()
        .name("wingman-mouth".into())
        .spawn(move || {
            let mut pair = build_engines(&mouth_cfg);
            if pair.is_none() {
                eprintln!("[wingman] no voice: GEMINI_API_KEY not found");
            } else {
                dlog("tts ready");
            }
            let cache = PhraseCache::new();
            prewarm(&mouth_cfg);
            while let Ok(msg) = tts_rx.recv() {
                let job = match msg {
                    WorkerMsg::Reload(c) => {
                        pair = build_engines(&c);
                        prewarm(&c);
                        dlog(if pair.is_some() { "tts engines reloaded" } else { "tts reload: no engine" });
                        continue;
                    }
                    WorkerMsg::Job(j) => j,
                };
                if job.gen_id != mouth_gen.load(Ordering::Relaxed) {
                    continue; // interrupted before it started
                }
                let cancelled = || job.gen_id != mouth_gen.load(Ordering::Relaxed);
                let Some(p) = pair.as_mut() else {
                    let _ = mouth_msg_tx.send(BackendMsg::TtsDone { gen_id: job.gen_id, ok: false });
                    continue;
                };
                let first = std::cell::Cell::new(job.trace);
                let send_chunk = |chunk: Vec<f32>| {
                    if mouth_msg_tx.send(BackendMsg::Audio { gen_id: job.gen_id, chunk, first: first.take() }).is_err() {}
                };
                let mut result: Result<(), wingman_mouth::tts::TtsError> = Err(
                    wingman_mouth::tts::TtsError::Unavailable("no engine".into()),
                );
                // Stock phrases are recorded already and play at once.
                if cache.get(&p.primary.voice_id(), &job.text).is_some() {
                    if let Ok(audio) = cache.synthesize_cached(p.primary.as_ref(), &job.text) {
                        send_chunk(audio);
                        result = Ok(());
                    }
                }
                // Play it as it arrives. A request now and then hangs, so one that gives no sound is tried again.
                for _ in 0..2 {
                    if result.is_ok() || cancelled() {
                        break;
                    }
                    let sound = std::cell::Cell::new(false);
                    result = p.primary.synthesize_until(&job.text, &mut |c| { sound.set(true); send_chunk(c) }, &cancelled);
                    if sound.get() {
                        break;
                    }
                }
                if result.is_err()
                    && let Some(fb) = p.fallback.as_ref()
                {
                    result = fb.synthesize(&job.text, &mut |c| send_chunk(c));
                }
                if result.is_err() {
                    eprintln!("[wingman] TTS failed");
                }
                let _ = mouth_msg_tx.send(BackendMsg::TtsDone { gen_id: job.gen_id, ok: result.is_ok() });
            }
        })
        .ok();

    // --- STT ---
    let stt = match ParakeetStt::from_resources() {
        Ok(s) => {
            dlog("stt ready");
            Some(s)
        }
        Err(e) => {
            // First launch: fetch Parakeet in the background; tick() loads it when it lands.
            dlog(format!("STT not ready ({e}); starting model download"));
            wingman_ears::models::start_parakeet_download();
            None
        }
    };
    let stt: Option<Box<dyn SttEngine>> = stt.map(|s| Box::new(s) as Box<dyn SttEngine>);

    let hands_for_brain = hands_dyn.clone();
    let brain_gate = server.as_ref().map(|s| s.action_gate.clone()).unwrap_or_default();
    let brain = Arc::new(DirectBrain::start(
        brain_spec(&cfg, key_job.join().ok().flatten()),
        Arc::new(move |req| wingman_hands::server::dispatch(&*hands_for_brain, &req, &brain_gate)),
        pi_tx,
    ));
    dlog(format!("brain {} key={} pi={}", direct::choose(&cfg.model).1.key(), brain.has_key(), cfg.use_pi));
    let pi_on = cfg.use_pi.then(|| cfg.pi_model.clone());
    if cfg.use_pi {
        brain.set_helper(pi_spec(&cfg, server.as_ref()));
    }

    // --- speaker ---
    let audio_out = open_speaker(&snap);

    let snap_for_thread = snap.clone();
    let orch_cfg = cfg.clone();
    let orch_tx = msg_tx.clone();
    std::thread::Builder::new()
        .name("wingman-orchestrator".into())
        .spawn(move || {
            let mut o = Orchestrator {
                #[cfg(target_os = "macos")]
                live_task: None,
                #[cfg(target_os = "macos")]
                action_key: (std::env::var_os("WINGMAN_LIVE_ACTIONS").as_deref() == Some(std::ffi::OsStr::new("1")))
                    .then(|| wingman_mouth::gemini::load_api_key().and_then(|s| std::ffi::CString::new(s).ok())),
                cfg: orch_cfg,
                snap: snap_for_thread,
                tts_tx,
                ctl: AppController::new(),
                hands: hands_dyn,
                gate,
                brain,
                pi_on,
                _server: server,
                audio_out,
                stt,
                last_stt_try: Instant::now(),
                speak_gen: 0,
                speaking: false,
                pending_tts: 0,
                tts_finished: true,
                speak_end_reply: false,
                turn_settled: false,
                turn: Turn::default(),
                turns: 0,
                live_brain,
                live_on,
                live_said: LiveSaid::default(),
                live_spoken: false,
                asking,
                partial_busy,
                partial: String::new(),
                waiting_text: None,
                quick_done: Vec::new(),
                msg_tx: orch_tx,
                live_gen,
                busy_flag,
                open_mic: false,
                hands_free,
                holding: false,
                hold_level: 0.0,
                muted_gen: None,
                saying: String::new(),
                chat: Chat::default(),
                chat_at: Instant::now(),
                pending_answer: None,
                question_id: 0,
                t0: Instant::now(),
                last_tick: Instant::now(),
                last_speech_check: Instant::now(),
            };
            o.ctl = AppController::new().with_awake_timeout(o.cfg.awake_timeout);
            o.ctl.speak_replies = o.cfg.speak_replies;
            o.open_mic = wingman_ears::audio::output_is_headset();
            dlog(format!("talk-over {}", if o.open_mic { "on (headset)" } else { "off (speakers)" }));
            o.publish();
            let mut shown: Option<Snapshot> = None;
            let mut woke = Instant::now();
            loop {
                match msg_rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(m) => o.handle(m),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        #[cfg(target_os = "macos")]
                        live::cancel();
                        o.hands.observe_desktop(false);
                        break;
                    }
                }
                o.tick();
                // Redraw only for news, plus a slow beat for the permission checks.
                let now = o.snap.lock().ok().map(|s| s.clone());
                if now != shown || woke.elapsed() >= Duration::from_secs(1) {
                    shown = now;
                    woke = Instant::now();
                    wake_ui();
                }
            }
        })
        .ok();

    Some(RuntimeHandle { snap, cmd_tx: msg_tx })
}

/// Open the default speaker and mirror its loudness onto the orb while speaking.
fn open_speaker(snap: &Arc<Mutex<Snapshot>>) -> Option<AudioOut> {
    let mut out = AudioOut::open().ok()?;
    let level_snap = snap.clone();
    out.set_on_level(move |l| {
        if let Ok(mut s) = level_snap.lock() {
            if s.phase == Phase::Speaking {
                s.level = (l * 0.9).clamp(0.0, 1.0);
            }
        }
    });
    Some(out)
}

/// Words shown while talking: how often, and how much of the latest speech (8 s at 16 kHz).
const PARTIAL_EVERY: Duration = Duration::from_millis(900);
const PARTIAL_SAMPLES: usize = 8 * 16_000;
/// Longest the text waits for its voice.
const VOICE_WAIT: Duration = Duration::from_secs(5);

/// How long the panel stays after the last word.
const CHAT_LINGER: Duration = Duration::from_secs(12);

/// Plain words for what a tool call is doing.
fn doing(tool: &str, detail: &str) -> String {
    let short = |s: &str| -> String {
        let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if one.chars().count() > 70 { one.chars().take(70).collect::<String>() + "…" } else { one }
    };
    let file = detail.rsplit('/').next().unwrap_or(detail);
    match tool {
        "mac_see" => "Looking at the screen".into(),
        "mac_apps" => "Checking open apps".into(),
        "mac_draw" | "mac_note" => "Pointing at something".into(),
        "mac_act" => match detail {
            "click" | "drag" => "Clicking".into(),
            "type" | "key" => "Typing".into(),
            "scroll" => "Scrolling".into(),
            "" | "wait" => "Working".into(),
            what => format!("Opening {}", short(what)),
        },
        "read" if file == "SKILL.md" => "Reading up on how to do this".into(),
        "read" => format!("Reading {}", short(file)),
        "write" | "edit" => format!("Writing {}", short(file)),
        "ask_pi" => "Asking Pi".into(),
        "bash" => format!("Running: {}", short(detail)),
        other => short(other),
    }
}


/// What the live model has said in this request.
#[derive(Default)]
struct LiveSaid {
    text: String,
    sound: bool,
    /// It worked since its last words, so the next ones start a new line.
    fresh: bool,
}

/// One request, from the person speaking to Pi settling.
#[derive(Default)]
struct Turn {
    active: bool,
    /// Answered by Gemini Live, in its own voice.
    live: bool,
    /// The person asked for a long answer ("read it to me").
    long: bool,
    used_tools: bool,
    received_text: bool,
    /// An answer was given (spoken or shown), or the model chose to stay silent.
    answered: bool,
    error: Option<String>,
}

/// True when most of what was heard is what Wingman is saying itself.
fn is_echo(heard: &str, saying: &str) -> bool {
    let norm = |s: &str| -> Vec<String> {
        s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect()
    };
    let (h, s) = (norm(heard), norm(saying));
    !h.is_empty() && h.iter().filter(|w| s.contains(w)).count() * 10 >= h.len() * 7
}

/// The orchestrator's owned state.
struct Orchestrator {
    #[cfg(target_os = "macos")]
    action_key: Option<Option<std::ffi::CString>>,
    #[cfg(target_os = "macos")]
    live_task: Option<mpsc::Receiver<Result<usize, &'static str>>>,
    cfg: WingmanConfig,
    snap: Arc<Mutex<Snapshot>>,
    tts_tx: mpsc::Sender<WorkerMsg>,
    ctl: AppController,
    hands: Arc<dyn Hands>,
    gate: Arc<AtomicBool>,
    brain: Arc<DirectBrain>,
    /// Pi settings the helper was last started with; `None` when it's off.
    pi_on: Option<String>,
    _server: Option<HandsServer>,
    audio_out: Option<AudioOut>,
    stt: Option<Box<dyn SttEngine>>,
    last_stt_try: Instant,
    speak_gen: u64,
    speaking: bool,
    pending_tts: usize,
    tts_finished: bool,
    speak_end_reply: bool,
    turn_settled: bool,
    turn: Turn,
    live_brain: Arc<LiveBrain>,
    /// Live conversation is switched on and has a key.
    live_on: Arc<AtomicBool>,
    live_said: LiveSaid,
    /// The clip about to arrive was already sent to the live model.
    live_spoken: bool,
    /// A yes/no question is open (for the mic thread).
    asking: Arc<AtomicBool>,
    partial_busy: Arc<AtomicBool>,
    /// The words so far while the talk key is down.
    partial: String,
    /// An answer waiting for its voice, so both arrive together.
    waiting_text: Option<(String, Instant, Option<Trace>)>,
    /// Requests so far; rotates the stock phrases.
    turns: usize,
    /// Quick commands Pi hasn't been told about yet.
    quick_done: Vec<String>,
    msg_tx: mpsc::Sender<BackendMsg>,
    /// Mirrors `speak_gen` for the mouth thread, so it can drop interrupted lines.
    live_gen: Arc<AtomicU64>,
    /// True while there is something Esc-twice could stop.
    busy_flag: Arc<AtomicBool>,
    /// Sound goes to a headset, so the mic stays open while Wingman talks.
    open_mic: bool,
    /// Listening all the time (setting), instead of only while the talk key is held.
    hands_free: Arc<AtomicBool>,
    /// The talk key is down.
    holding: bool,
    hold_level: f32,
    /// A reply that came in while the person was talking: shown, not spoken.
    muted_gen: Option<u64>,
    /// What is being said right now (to ignore our own voice if it leaks into the mic).
    saying: String,
    chat: Chat,
    /// Last change to the panel; it fades out a while after.
    chat_at: Instant,
    question_id: u64,
    pending_answer: Option<mpsc::Sender<bool>>,
    t0: Instant,
    last_tick: Instant,
    last_speech_check: Instant,
}

impl Orchestrator {
    fn publish(&mut self) {
        self.asking.store(self.ctl.awaiting_answer, Ordering::Relaxed);
        let busy = self.ctl.model.is_busy() || self.ctl.busy || self.speaking || self.ctl.awaiting_answer;
        self.busy_flag.store(busy, Ordering::Relaxed);
        if let Ok(mut s) = self.snap.lock() {
            s.phase = self.ctl.model.phase;
            s.caption = self.ctl.model.caption.clone();
            s.awake = self.ctl.model.is_awake();
            self.chat.visible = self.holding || busy || self.turn.active || self.chat_at.elapsed() < CHAT_LINGER;
            s.chat = self.chat.clone();
            s.question = self.ctl.pending.as_ref().map(|q| (self.question_id, crate::state::question_for(&q.summary, &q.app)));
            #[cfg(target_os = "macos")]
            if self.turn.active && !self.ctl.awaiting_answer && s.chat.doing == "Thinking"
                && let Some(target) = live::hint()
            {
                s.chat.doing = format!("Possible target · {target}");
            }
            s.brain_status = if self.brain.has_key() { "Ready".into() } else { direct::NO_KEY.into() };
            if self.ctl.model.phase == Phase::Listening {
                s.level = self.ctl.model.level;
            }
            if self.holding {
                s.phase = Phase::Listening;
                s.awake = true;
                s.level = self.hold_level;
                s.chat = Chat { you: self.partial.clone(), doing: "Listening · release to send".into(), visible: true, ..Chat::default() };
                #[cfg(target_os = "macos")]
                { s.chat.sharing = live::sharing(); }
            } else if !self.hands_free.load(Ordering::Relaxed) && s.phase == Phase::Listening {
                // Waiting for the talk key, not listening: rest calmly.
                s.phase = Phase::Asleep;
                s.awake = false;
                s.level = 0.0;
            }
        }
    }

    fn set_gate(&self, on: bool) {
        self.gate.store(on, Ordering::Relaxed);
    }

    /// Queue one line for the voice. Lines never overlap; each is a single TTS request.
    fn enqueue(&mut self, text: &str) {
        timing::mark(Perf::SpeechQueued);
        self.saying = text.to_string();
        self.waiting_text = Some((text.to_string(), Instant::now(), timing::current()));
        self.pending_tts += 1;
        self.tts_finished = false;
        self.speaking = true;
        // Approval questions always close the mic: nothing said over them may count as a yes.
        self.set_gate(!self.open_mic || self.ctl.awaiting_answer);
        let _ = self.tts_tx.send(WorkerMsg::Job(TtsJob { trace: timing::current(), gen_id: self.speak_gen, text: text.to_string() }));
    }

    /// The answer: short out loud, with the caption matching.
    fn reply(&mut self, raw: &str) {
        self.turn.answered = true;
        let limit = if self.turn.long { spoken::LONG } else { spoken::REPLY };
        let t = spoken(raw, limit);
        if t.is_empty() {
            return;
        }
        self.ctl.deliver_reply(&t);
        self.drain_effects_keeping_speak();
        if self.speak_active() {
            self.enqueue(&t);
        } else {
            timing::mark(Perf::TextShown);
            self.show(t);
        }
    }

    fn show(&mut self, text: String) {
        self.waiting_text = None;
        self.chat.wingman = text;
        self.chat.doing.clear();
        self.chat_at = Instant::now();
    }

    /// The voice has started, failed or is taking too long: show the words.
    fn show_waiting(&mut self) {
        if let Some((t, _, trace)) = self.waiting_text.take() {
            if let Some(trace) = trace { trace.mark(Perf::TextShown); }
            self.show(t);
        }
    }

    /// A live request was just spoken. The model is already answering it.
    fn live_turn(&mut self, trace: Trace) {
        #[cfg(target_os = "macos")]
        if self.live_task.is_some() { self.stop_all(); }
        if !self.ctl.model.is_awake() { self.ctl.wake(); }
        self.hands.resume();
        trace.activate();
        trace.mark(Perf::LiveStart);
        self.turns += 1;
        self.hands.new_request();
        self.live_spoken = true;
        self.live_said = LiveSaid::default();
        self.waiting_text = None;
        self.turn = Turn { active: true, live: true, ..Turn::default() };
        self.turn_settled = false;
        self.speak_end_reply = false;
        self.chat = Chat { sharing: true, you: std::mem::take(&mut self.partial), doing: "Thinking".into(), ..Chat::default() };
        self.chat_at = Instant::now();
        self.ctl.submit("");
        self.drain_effects_keeping_speak();
    }

    fn handle_live(&mut self, out: LiveOut) {
        if !self.turn.active || self.holding {
            return; // stopped or talked over
        }
        match out {
            // Our own transcript usually lands first; this is the stand-in when there is none.
            LiveOut::Heard(t) => {
                if self.stt.is_none() { self.chat.you.push_str(&t); }
            }
            LiveOut::Says(t) => {
                if std::mem::take(&mut self.live_said.fresh) { self.live_said.text.clear(); }
                self.live_said.text.push_str(&t);
                self.show_live();
            }
            LiveOut::Audio(pcm) => {
                if self.cfg.speak_replies && let Some(out) = &self.audio_out {
                    out.enqueue_samples(&pcm);
                    if !self.speaking {
                        timing::mark(Perf::SpeechQueued);
                        timing::mark(Perf::AudioQueued);
                        self.speaking = true;
                        self.tts_finished = false;
                        self.set_gate(!self.open_mic);
                    }
                }
                self.live_said.sound = true;
                self.show_live();
            }
            LiveOut::SpeechEnd => {
                self.live_said.sound = true;
                self.show_live();
                self.tts_finished = true;
            }
        }
    }

    /// Words appear once the sound has begun, then grow with it.
    fn show_live(&mut self) {
        let text = self.live_said.text.trim().to_string();
        if !self.live_said.sound || text.is_empty() || text == self.chat.wingman {
            return;
        }
        self.saying = text.clone();
        if !self.turn.answered {
            self.turn.answered = true;
            timing::mark(Perf::Reply);
            timing::mark(Perf::TextShown);
            self.ctl.deliver_reply(&text);
            self.drain_effects_keeping_speak();
        }
        self.chat.wingman = text;
        self.chat.doing.clear();
        self.chat_at = Instant::now();
    }

    fn speak_active(&self) -> bool {
        self.cfg.speak_replies
    }

    /// Drain controller effects; `Effect::Speak` is handled here (the streaming path schedules
    /// sentences itself, so it only fires for approval questions and errors).
    fn drain_effects(&mut self) {
        self.drain_effects_inner(true);
    }
    fn drain_effects_keeping_speak(&mut self) {
        self.drain_effects_inner(false);
    }

    fn drain_effects_inner(&mut self, handle_speak: bool) {
        for e in self.ctl.drain_effects() {
            match e {
                Effect::Speak(t) if handle_speak => self.speak_now(t, false),
                Effect::Speak(_) => {}
                Effect::StopSpeaking => self.stop_speech(),
                Effect::HaltHands => self.hands.halt(),
                Effect::InterruptBrain => {
                    self.brain.abort();
                    self.live_brain.abort();
                }
                Effect::Answer(yes) => {
                    if let Some(tx) = self.pending_answer.take() {
                        let _ = tx.send(yes);
                    }
                }
            }
        }
    }

    /// Speak one whole text (approval question, error message): not part of a streaming reply.
    fn speak_now(&mut self, text: String, end_turn: bool) {
        let t = text.trim().to_string();
        if t.is_empty() {
            return;
        }
        self.stop_speech();
        self.speak_end_reply = end_turn;
        self.enqueue(&t);
    }

    fn stop_speech(&mut self) {
        self.speak_gen += 1;
        self.live_gen.store(self.speak_gen, Ordering::Relaxed);
        self.show_waiting();
        self.saying.clear();
        self.pending_tts = 0;
        self.tts_finished = true;
        self.speaking = false;
        self.set_gate(false);
        if let Some(out) = &self.audio_out {
            out.stop();
        }
    }

    /// Speech ended or was cut off: the orb goes back to work or to rest.
    fn speech_over(&mut self) {
        if self.turn.active && !self.ctl.awaiting_answer {
            // Only a remark ended; the work goes on.
            self.ctl.send(UIEvent::SpeechFinished);
        } else {
            self.ctl.speech_finished();
        }
        if self.turn_settled && self.speak_end_reply {
            self.turn_settled = false;
            self.speak_end_reply = false;
            self.ctl.settled();
        }
        self.drain_effects();
    }

    /// Talk key down / up. Going quiet is instant; work in progress carries on.
    fn hold(&mut self, talking: bool) {
        if talking == self.holding {
            return;
        }
        dlog(format!("talk key {}", if talking { "down" } else { "up" }));
        #[cfg(target_os = "macos")]
        if talking && self.live_task.is_some() && !self.ctl.awaiting_answer {
            self.stop_all();
        }
        self.holding = talking;
        if talking {
            self.partial.clear();
            self.live_spoken = false;
        }
        if talking && !self.live_on.load(Ordering::Relaxed) { self.brain.warm(); }
        self.hold_level = 0.0;
        self.chat_at = Instant::now();
        if talking {
            if self.speaking {
                self.stop_speech();
                self.speech_over();
            }
        }
    }

    fn stop_all(&mut self) {
        timing::finish(Perf::Stop);
        #[cfg(target_os = "macos")]
        { self.live_task = None; }
        self.stop_speech();
        self.speaking = false;
        self.speak_end_reply = false;
        self.turn_settled = false;
        self.turn = Turn::default();
        self.chat.sharing = false;
        self.chat.doing.clear();
        self.chat_at = Instant::now();
        self.pending_tts = 0;
        self.brain.abort();
        if self.live_brain.is_busy() { self.live_brain.abort(); }
        #[cfg(target_os = "macos")]
        live::cancel();
        self.hands.halt();
        self.ctl.stop();
        self.drain_effects();
        self.publish();
    }

    #[cfg(target_os = "macos")]
    fn try_live(&mut self, text: &str, trace: Trace) -> bool {
        if self.action_key.is_none() || !text.split_whitespace().next().is_some_and(|w| w.eq_ignore_ascii_case("live")) {
            return false;
        }
        // Never submit the same instruction to Pi, even on a partial failure.
        if self.turn.active || self.brain.is_busy() || self.ctl.awaiting_answer {
            self.chat.doing = "Finish the current request before starting Live.".into();
            trace.mark(Perf::Failed);
            return true;
        }
        let Some(plan) = live::plan(text) else {
            self.ctl.fail("Use Live click followed by a label, or Live type followed by text.");
            trace.mark(Perf::Failed);
            return true;
        };
        let Some(server) = &self._server else {
            self.ctl.fail("Desktop controls are unavailable.");
            trace.mark(Perf::Failed);
            return true;
        };
        let gate = server.action_gate.clone();
        trace.mark(Perf::LiveStart);
        let Some(token) = self.action_key.as_ref().and_then(Option::as_ref).and_then(|key| live::begin(key, text)) else {
            self.ctl.fail("Live actions are unavailable. Check the Gemini connection.");
            trace.mark(Perf::Failed);
            return true;
        };
        trace.activate();
        self.hands.new_request();
        self.hands.resume();
        let hands = self.hands.clone();
        let revision = hands.request_revision();
        let (tx, rx) = mpsc::channel();
        self.live_task = Some(rx);
        if !self.ctl.model.is_awake() { self.ctl.wake(); }
        self.ctl.submit(text);
        self.ctl.tool_started();
        self.chat = Chat { sharing: true, you: text.to_string(), doing: "Checking controls".into(), ..Chat::default() };
        self.chat_at = Instant::now();
        self.publish();
        std::thread::Builder::new().name("wingman-live-actions".into()).spawn(move || {
            let result = live::run(token, revision, plan, hands, gate);
            let _ = tx.send(result);
        }).ok();
        true
    }

    #[cfg(target_os = "macos")]
    fn poll_live(&mut self) {
        let Some(rx) = &self.live_task else { return; };
        let result = match rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            Err(_) => Err("Live worker stopped."),
            Ok(result) => result,
        };
        timing::finish(if result.is_ok() { Perf::Done } else { Perf::Failed });
        self.live_task = None;
        live::cancel();
        self.chat.sharing = false;
        self.chat.doing.clear();
        self.chat_at = Instant::now();
        match result {
            Ok(n) => {
                self.chat.wingman = format!("Completed {n} live step{}.", if n == 1 { "" } else { "s" });
                self.ctl.settled();
            }
            Err(error) => {
                self.hands.halt();
                self.chat.wingman = error.into();
                self.ctl.fail(error);
            }
        }
    }

    fn dispatch(&mut self, text: String, trace: Trace) {
        #[cfg(target_os = "macos")]
        if self.live_task.is_some() { self.stop_all(); }
        if !self.ctl.model.is_awake() {
            self.ctl.wake();
        }
        // Waking un-halts the hands (a fresh thing the person said resumes).
        self.hands.resume();
        let fresh = !self.turn.active && !self.brain.is_busy() && !self.live_brain.is_busy();
        if self.turn.active { trace.mark(Perf::Correction); }
        trace.activate();
        self.turns += 1;
        self.hands.new_request();
        // Speech often arrives in pieces: while a request is running, show the pieces together.
        let mut you = text.clone();
        if self.turn.active && !self.chat.you.is_empty() {
            you = format!("{} {text}", self.chat.you);
            let n = you.chars().count();
            if n > 220 {
                you = format!("…{}", you.chars().skip(n - 220).collect::<String>());
            }
        }
        self.waiting_text = None;
        self.live_said = LiveSaid::default();
        self.turn = Turn { active: true, long: spoken::wants_long(&text), ..Turn::default() };
        self.turn_settled = false;
        self.speak_end_reply = false;
        self.chat = Chat { you, doing: "Thinking".into(), ..Chat::default() };
        self.chat_at = Instant::now();
        self.ctl.submit(&text);
        self.drain_effects_keeping_speak();
        if !(fresh && self.try_quick(&text, trace)) {
            self.ask_brain(&text);
        }
        self.publish();
    }

    /// Run a familiar command without asking the model. False = not one; nothing was done.
    fn try_quick(&mut self, text: &str, trace: Trace) -> bool {
        let Some(server) = &self._server else { return false };
        let Some(quick) = crate::quick::parse(&normalize(text), crate::quick::installed_apps) else { return false };
        trace.mark(Perf::QuickStart);
        self.chat.doing = quick.doing.clone();
        self.ctl.tool_started();
        let (gate, hands, tx) = (server.action_gate.clone(), self.hands.clone(), self.msg_tx.clone());
        let (turn, text, revision) = (self.turns, text.to_string(), self.hands.request_revision());
        std::thread::Builder::new()
            .name("wingman-quick".into())
            .spawn(move || {
                let _one_at_a_time = gate.lock().unwrap_or_else(|e| e.into_inner());
                let result = if quick.front { hands.use_front_app(revision) } else { Ok(()) }
                    .and_then(|()| hands.act_for(revision, vec![quick.step], false, false))
                    .map(|_| ());
                let _ = tx.send(BackendMsg::Quick { turn, text, did: quick.doing, result });
            })
            .is_ok()
    }

    fn quick_finished(&mut self, turn: usize, text: String, did: String, result: Result<(), wingman_hands::WingError>) {
        use wingman_hands::ErrorCode;
        if result.is_ok() {
            self.quick_done.push(did);
        }
        if !self.turn.active || turn != self.turns {
            return; // stopped, or the person has already asked for something else
        }
        match result {
            Ok(()) => {
                // Seeing it happen is the answer; saying "Done." each time would be noise.
                self.turn.answered = true;
                self.turn_over(false);
            }
            Err(e) if matches!(e.code, ErrorCode::Denied) => {
                self.reply("Okay, I left it alone.");
                self.turn_over(false);
            }
            Err(e) if matches!(e.code, ErrorCode::Halted) => self.turn_over(true),
            Err(e) => {
                dlog(format!("quick command failed ({:?}), asking the model", e.code));
                self.chat.doing = "Thinking".into();
                self.ask_brain(&text);
            }
        }
    }

    /// Hand the request to the model, along with anything done without it since last time.
    fn ask_brain(&mut self, text: &str) {
        let did = std::mem::take(&mut self.quick_done);
        let full = if did.is_empty() { text.to_string() } else {
            format!("(Already done at my request since we last spoke: {}.)\n{text}", did.join(", "))
        };
        if self.live_on.load(Ordering::Relaxed) {
            timing::mark(Perf::LiveStart);
            self.turn.live = true;
            self.chat.sharing = true;
            self.live_brain.say(&full);
        } else {
            timing::mark(Perf::PiSubmit);
            self.brain.submit(&full);
        }
    }

    fn handle(&mut self, msg: BackendMsg) {
        match msg {
            BackendMsg::Quick { turn, text, did, result } => self.quick_finished(turn, text, did, result),
            BackendMsg::Cmd(cmd) => self.handle_cmd(cmd),
            BackendMsg::Ear(ev, trace) => self.handle_ear(ev, trace),
            BackendMsg::Pi(ev) => self.handle_pi(ev),
            BackendMsg::Hold(talking) => self.hold(talking),
            BackendMsg::LiveTurn(trace) => self.live_turn(trace),
            BackendMsg::Partial(samples) => {
                if self.holding && let Some(stt) = self.stt.as_mut() {
                    let _ = stt.feed(&samples);
                    let t = stt.finalize();
                    if !t.trim().is_empty() { self.partial = t.trim().to_string(); }
                }
                self.partial_busy.store(false, Ordering::Relaxed);
            }
            BackendMsg::Approval(req, resp) => {
                self.question_id += 1;
                self.pending_answer = Some(resp);
                self.chat.doing = format!("Waiting for your yes or no. {}", self.chat.doing);
                self.ctl.ask_approval(req);
                self.drain_effects();
                self.publish();
            }
            BackendMsg::Audio { gen_id, chunk, first } => {
                if gen_id == self.speak_gen { self.show_waiting(); }
                if self.holding {
                    self.muted_gen = Some(gen_id);
                }
                if gen_id == self.speak_gen
                    && self.muted_gen != Some(gen_id)
                    && let Some(out) = &self.audio_out
                {
                    out.enqueue_samples(&chunk);
                    if let Some(t) = first { t.mark(Perf::AudioQueued); }
                }
            }
            BackendMsg::TtsDone { gen_id, ok } => {
                if gen_id == self.speak_gen {
                    self.show_waiting();
                    self.pending_tts = self.pending_tts.saturating_sub(1);
                    if !ok {
                        self.ctl.fail("Wingman couldn't make a voice.");
                    }
                    if self.pending_tts == 0 {
                        self.tts_finished = true;
                    }
                }
            }
        }
        self.publish();
    }

    fn handle_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Tap => {
                if !self.ctl.model.is_awake() {
                    self.ctl.wake();
                } else if self.ctl.model.is_busy() || self.ctl.busy || self.speaking {
                    self.stop_all();
                } else {
                    self.ctl.sleep_now();
                }
            }
            Cmd::Stop => self.stop_all(),
            Cmd::Takeover => {
                self.stop_all();
                self.chat.wingman = "You took the mouse, so I stopped.".into();
            }
            Cmd::Awake(true) => self.ctl.wake(),
            Cmd::Awake(false) => {
                self.stop_all();
                self.ctl.sleep_now();
            }
            Cmd::Answer(id, yes) => {
                if self.ctl.awaiting_answer && self.question_id == id {
                    self.ctl.answer(Some(yes));
                    self.drain_effects();
                }
            }
            Cmd::Say(text) => {
                #[cfg(target_os = "macos")]
                live::cancel();
                self.dispatch(text, Trace::new(Instant::now()));
            }
            Cmd::Ask(text) => {
                #[cfg(target_os = "macos")]
                live::cancel();
                self.ctl.wake();
                self.dispatch(text, Trace::new(Instant::now()));
            }
            Cmd::Hear(samples) => {
                self.handle_ear(CaptureEvent::Utterance { samples, voiced: 99.0, forced: true }, None);
            }
            Cmd::PreviewVoice => {
                if !self.turn.active && !self.ctl.awaiting_answer {
                    self.speak_now("Hey, it's me. This is how I sound.".into(), false);
                }
            }
            Cmd::ReloadConfig => {
                let cfg = WingmanConfig::load();
                dlog(format!("reload config: voice={:?} model={} thinking={} freedom={:?}", cfg.voice, cfg.model, cfg.thinking, cfg.freedom));
                self.cfg = cfg;
                #[cfg(target_os = "macos")]
                if self.action_key.is_some() {
                    self.action_key = Some(wingman_mouth::gemini::load_api_key().and_then(|s| std::ffi::CString::new(s).ok()));
                }
                self.hands_free.store(self.cfg.hands_free, Ordering::Relaxed);
                if !self.cfg.live_voice {
                    self.live_on.store(false, Ordering::Relaxed);
                }
                set_live(self.live_brain.clone(), self.live_on.clone(), self.cfg.clone());
                self.ctl.speak_replies = self.cfg.speak_replies;
                self.hands.set_freedom(self.cfg.freedom);
                // Finding the key can take a moment, so not on this thread.
                let (brain, cfg) = (self.brain.clone(), self.cfg.clone());
                std::thread::spawn(move || {
                    let key = brain_key(&cfg);
                    brain.configure(brain_spec(&cfg, key));
                });
                let pi_on = self.cfg.use_pi.then(|| self.cfg.pi_model.clone());
                if pi_on != self.pi_on {
                    self.brain.set_helper(pi_spec(&self.cfg, self._server.as_ref()));
                    self.pi_on = pi_on;
                }
                let _ = self.tts_tx.send(WorkerMsg::Reload(self.cfg.clone()));
            }
        }
    }

    fn handle_ear(&mut self, ev: CaptureEvent, release: Option<Trace>) {
        match ev {
            CaptureEvent::Level { level, .. } => {
                if level > 0.05 && std::env::var_os("WINGMAN_DEBUG").is_some() {
                    dlog(format!("mic level {level:.2} phase={:?} gated={}", self.ctl.model.phase, self.gate.load(Ordering::Relaxed)));
                }
                if self.holding {
                    self.hold_level = level;
                } else if self.ctl.model.phase == Phase::Listening && self.hands_free.load(Ordering::Relaxed) {
                    self.ctl.set_level(level);
                }
            }
            CaptureEvent::Utterance { samples, forced, .. } => {
                #[cfg(target_os = "macos")]
                if !forced && !self.holding && self.live_task.is_none() { live::cancel(); }
                if !forced && !self.hands_free.load(Ordering::Relaxed) {
                    return; // not holding the talk key
                }
                dlog(format!("utterance {} samples gated={}", samples.len(), self.gate.load(Ordering::Relaxed)));
                if !forced && self.gate.load(Ordering::Relaxed) {
                    return;
                }
                let trace = release.unwrap_or_else(|| {
                    let t = Trace::new(Instant::now());
                    t.mark(if forced { Perf::Direct } else { Perf::HandsFree });
                    t
                });
                trace.value(Perf::ClipMs, samples.len() as u64 / 16);
                let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
                trace.value(Perf::PeakPermille, (peak * 1000.0).round() as u64);
                trace.mark(Perf::SttStart);
                let text = match self.stt.as_mut() {
                    Some(stt) => {
                        let _ = stt.feed(&samples);
                        let t = stt.finalize();
                        t.trim().to_string()
                    }
                    None => {
                        trace.mark(Perf::SttMissing);
                        eprintln!("[wingman] heard speech but STT model is missing");
                        return;
                    }
                };
                trace.mark(Perf::SttDone);
                if forced && std::mem::take(&mut self.live_spoken) {
                    // The model has the sound already; only plain commands are ours to act on.
                    let ctx = RouteCtx { awake: true, busy: true, awaiting_answer: false, gated: false };
                    match route(&text, &ctx, &self.cfg.wake_name) {
                        Route::StopAll => self.stop_all(),
                        Route::Sleep => {
                            self.stop_all();
                            self.ctl.sleep_now();
                        }
                        _ if !text.is_empty() && self.turn.active => self.chat.you = text,
                        _ => {}
                    }
                    return;
                }
                if text.is_empty() {
                    trace.mark(Perf::Empty);
                    dlog("stt returned empty text");
                    return;
                }
                if !forced && self.speaking && self.open_mic {
                    // Talking over Wingman: skip our own voice and lone "mm"s, but always take "stop".
                    let one_word = text.split_whitespace().count() < 2;
                    if !is_stop(strip_name(&text, &self.cfg.wake_name).as_deref().unwrap_or(&text)) && (one_word || is_echo(&text, &self.saying)) {
                        trace.mark(Perf::Ignored);
                        return;
                    }
                }
                let ctx = RouteCtx {
                    awake: self.ctl.model.is_awake(),
                    busy: self.ctl.model.is_busy() || self.ctl.busy,
                    awaiting_answer: self.ctl.awaiting_answer,
                    gated: !forced && self.gate.load(Ordering::Relaxed),
                };
                let r = route(&text, &ctx, &self.cfg.wake_name);
                match &r {
                    Route::Discard => trace.mark(Perf::Ignored),
                    Route::Answer(_) => trace.mark(Perf::ApprovalAnswer),
                    Route::StopAll | Route::Sleep | Route::Wake => trace.mark(Perf::Control),
                    _ => {}
                }
                match r {
                    Route::Discard => {}
                    Route::StopAll => self.stop_all(),
                    Route::Sleep => {
                        self.ctl.sleep_now();
                    }
                    Route::Wake => {
                        self.ctl.wake();
                    }
                    Route::WakeAndSend | Route::Send => {
                        // Strip the optional name so "Wingman, X" and plain "X" both reach Pi as "X".
                        let payload = strip_name(&text, &self.cfg.wake_name)
                            .filter(|r| !r.is_empty())
                            .unwrap_or(text);
                        #[cfg(target_os = "macos")]
                        if forced && self.try_live(&payload, trace) { return; }
                        self.dispatch(payload, trace);
                    }
                    Route::Answer(yes) => {
                        self.ctl.answer(Some(yes));
                        self.drain_effects();
                    }
                }
            }
            CaptureEvent::RequestEnded => {}
        }
    }

    /// The request is finished: rest now, or once the last line has been spoken.
    fn turn_over(&mut self, aborted: bool) {
        timing::finish(if aborted { Perf::Aborted } else { Perf::Done });
        if self.waiting_text.is_none() { self.chat.doing.clear(); }
        self.chat_at = Instant::now();
        self.turn.active = false;
        if aborted {
            self.stop_speech();
        }
        if self.speaking {
            self.turn_settled = true;
            self.speak_end_reply = true;
        } else {
            self.ctl.settled();
        }
    }

    fn handle_pi(&mut self, ev: SidecarEvent) {
        match ev {
            SidecarEvent::Status(status) => match { dlog(format!("brain status {status:?}")); status } {
                SidecarStatus::Unavailable(msg) => {
                    self.hands.observe_desktop(false);
                    if self.turn.active { timing::finish(Perf::Failed); }
                    self.turn.active = false;
                    self.ctl.fail(&msg);
                    self.drain_effects();
                }
                SidecarStatus::Exited { was_busy } => {
                    self.hands.observe_desktop(false);
                    if was_busy {
                        if self.turn.active { timing::finish(Perf::Failed); }
                        self.ctl.fail("Something went wrong. Try that again?");
                        self.drain_effects();
                    }
                }
                _ => {}
            },
            SidecarEvent::Live(out) => self.handle_live(out),
            SidecarEvent::Error(msg) => {
                self.chat.sharing = false;
                self.hands.observe_desktop(false);
                if self.turn.active { timing::finish(Perf::Failed); }
                self.turn.active = false;
                self.chat.doing.clear();
                self.ctl.fail(&msg);
                self.drain_effects();
            }
            SidecarEvent::Pi(ev) => match ev {
                PiEvent::AgentStart => if self.turn.active { timing::mark(Perf::AgentStart); },
                PiEvent::ToolStart { name, detail } => {

                    if !self.turn.active {
                        return; // a straggler from a stopped turn
                    }
                    timing::mark(timing::tool(&name));
                    if matches!(name.as_str(), "mac_see" | "mac_act") {
                        self.hands.observe_desktop(true);
                    }
                    self.live_said.fresh = true;
                    self.chat.doing = doing(&name, &detail);
                    self.ctl.tool_started();
                    self.turn.used_tools = true;
                }
                PiEvent::TextDelta { .. } => {
                    if self.turn.active && !self.turn.received_text {
                        self.turn.received_text = true;
                        timing::mark(Perf::FirstText);
                    }
                }
                PiEvent::ToolEnd { is_error, .. } => {
                    if self.turn.active {
                        timing::mark(if is_error { Perf::ToolFailed } else { Perf::ToolDone });
                    }
                }
                PiEvent::AssistantMessage { text, has_tool_call, error_message, .. } => {

                    if !self.turn.active {
                        return;
                    }
                    if error_message.is_some() {
                        self.turn.error = error_message;
                    }
                    if spoken::is_silent(&text) {
                        self.turn.answered = true;
                    } else if !has_tool_call {
                        timing::mark(Perf::Reply);
                        self.reply(&text);
                    }
                    // Words alongside actions stay unsaid: the work on screen speaks for itself.
                }
                PiEvent::AgentSettled { aborted } => {
                    self.hands.observe_desktop(false);
                    dlog(format!("brain settled aborted={aborted}"));
                    self.chat.sharing = false;
                    if self.waiting_text.is_none() { self.chat.doing.clear(); }
                    self.chat_at = Instant::now();
                    if !self.turn.active {
                        return;
                    }
                    if !aborted && !self.turn.answered && !self.turn.live {
                        if self.turn.error.take().is_some() {
                            timing::finish(Perf::Failed);
                            self.turn.active = false;
                            self.ctl.fail("My brain hiccuped. Try that again?");
                            return;
                        }
                        if self.turn.used_tools {
                            self.reply(DONES[self.turns % DONES.len()]);
                        }
                    }
                    self.turn_over(aborted);
                }
                PiEvent::Models { .. } | PiEvent::Other | PiEvent::Levels { .. }
                | PiEvent::Response { .. } | PiEvent::ExtensionDialog { .. } | PiEvent::Retry { .. } => {}
            },
        }
    }

    fn tick(&mut self) {
        #[cfg(target_os = "macos")]
        self.poll_live();
        let now = Instant::now();
        if self.waiting_text.as_ref().is_some_and(|(_, at, _)| at.elapsed() > VOICE_WAIT) {
            self.show_waiting();
        }
        let dt = (now - self.last_tick).as_secs_f64().min(0.25);
        self.last_tick = now;
        self.ctl.tick(dt);

        // Speech model arrived (first-launch download): load it without a restart.
        if self.stt.is_none() && self.last_stt_try.elapsed() >= Duration::from_secs(2) {
            self.last_stt_try = now;
            if wingman_ears::models::parakeet_state() == wingman_ears::models::ModelState::Available
                && let Ok(s) = ParakeetStt::from_resources()
            {
                dlog("stt ready (downloaded)");
                self.stt = Some(Box::new(s));
            }
        }

        // Speaker died (headphones switched/unplugged): reopen on the current default device.
        if self.audio_out.as_ref().map(|o| o.is_broken()).unwrap_or(false) {
            self.audio_out = None;
            self.audio_out = open_speaker(&self.snap);
            self.open_mic = wingman_ears::audio::output_is_headset();
            dlog(format!("speaker reopened ok={}", self.audio_out.is_some()));
        }

        // Finish speaking once all scheduled sentences are done and the speaker queue is empty.
        if self.speaking && self.tts_finished && self.pending_tts == 0 {
            let playing = self.audio_out.as_ref().map(|o| o.is_playing()).unwrap_or(false);
            if !playing {
                if self.last_speech_check.elapsed() < Duration::from_millis(120) {
                    // brief grace so the last queued chunk has actually started
                } else {
                    self.last_speech_check = now;
                    self.speaking = false;
                    self.set_gate(false);
                    self.saying.clear();
                    self.speech_over();
                }
            }
        } else {
            self.last_speech_check = now;
        }
        self.drain_effects();
        self.publish();
    }

    #[allow(dead_code)]
    fn elapsed_ms(&self) -> u128 {
        self.t0.elapsed().as_millis()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_voice_is_an_echo_but_a_correction_is_not() {
        let saying = "Looks like your build finished, want me to open it?";
        assert!(is_echo("your build finished", saying));
        assert!(!is_echo("no wait open Safari instead", saying));
        assert!(!is_echo("", saying));
    }

    #[test]
    fn stop_and_sleep_and_wake_routes() {
        let ctx = |awake, busy, awaiting, gated| RouteCtx { awake, busy, awaiting_answer: awaiting, gated };
        assert_eq!(route("stop", &ctx(true, true, false, false), "wingman"), Route::StopAll);
        assert_eq!(route("stop", &ctx(true, false, false, false), "wingman"), Route::Discard);
        assert_eq!(route("what's on screen", &ctx(false, false, false, false), "wingman"), Route::WakeAndSend);
        assert_eq!(route("Wingman", &ctx(false, false, false, false), "wingman"), Route::Wake);
        assert_eq!(route("Wingman, what's on screen?", &ctx(false, false, false, false), "wingman"), Route::WakeAndSend);
        assert_eq!(route("go to sleep", &ctx(true, false, false, false), "wingman"), Route::Sleep);
        assert_eq!(route("yes", &ctx(true, true, true, false), "wingman"), Route::Answer(true));
        assert_eq!(route("nope", &ctx(true, true, true, false), "wingman"), Route::Answer(false));
        assert_eq!(route("hello there", &ctx(true, false, false, true), "wingman"), Route::Discard);
        // A mishearing of the wake name still wakes.
        assert_eq!(route("Wingmen open Safari", &ctx(false, false, false, false), "wingman"), Route::WakeAndSend);
    }

    #[test]
    fn strip_name_drops_filler_and_punctuation() {
        assert_eq!(strip_name("Hey Wingman, open Safari", "wingman").as_deref(), Some("open Safari"));
        assert_eq!(strip_name("wingman", "wingman").as_deref(), Some(""));
        assert_eq!(strip_name("open Safari", "wingman"), None);
    }
}
