//! Status and settings menu (a Rune window in this milestone; the Swift app used an `NSStatusItem`).
//!
//! Sections mirror `the first Swift version, WingmanApp/StatusMenu.swift`:
//! status line, wake/sleep, Stop, Gemini voice picker, model, thinking
//! level, freedom (askAll / askRisky / full), read-replies toggle, the setup checklist tab and
//! Quit. Every change persists through `wingman_core::config::WingmanConfig`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use rune::tok;
use rune::{Icon, icon, AppSpec, Color, Cx, El, ScrollSpec, TextStyle, Tx, col, el, row, text};
use wingman_core::config::{VoiceChoice, WingmanConfig};
use wingman_core::safety::FreedomLevel;

use crate::orb::srgb;
use wingman_brain::direct::{self, Provider};
use wingman_mouth::keystore::{self, Kind};

/// Gemini TTS voices offered in the picker.
pub const GEMINI_VOICES: [&str; 5] = ["Sulafat", "Aoede", "Charon", "Kore", "Puck"];
/// Thinking levels offered in the picker .
pub const THINKING_LEVELS: [&str; 3] = ["off", "low", "high"];

static CONFIG_REV: AtomicU64 = AtomicU64::new(0);

fn config_rev() -> u64 {
    CONFIG_REV.load(Ordering::Relaxed)
}

/// Change a setting from outside the window (the menu bar) and apply it everywhere.
pub fn update_config(change: impl FnOnce(&mut WingmanConfig)) {
    let mut cfg = WingmanConfig::load();
    change(&mut cfg);
    if let Err(e) = cfg.save() {
        crate::runtime::dlog(format!("could not save settings: {e}"));
        return;
    }
    CONFIG_REV.fetch_add(1, Ordering::Relaxed);
    crate::runtime::reload_config();
}

/// Swift's `FreedomLevel.plainName` for the core's freedom enum.
pub trait FreedomExt {
    fn plain_name(self) -> &'static str;
}

impl FreedomExt for FreedomLevel {
    fn plain_name(self) -> &'static str {
        match self {
            FreedomLevel::AskAll => "Ask me every time",
            FreedomLevel::AskRisky => "Ask for risky things",
            FreedomLevel::Full => "Full access",
        }
    }
}

pub fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    General,
    Voice,
    Brain,
    Setup,
}

const TABS: [(Tab, &str, &str); 4] = [
    (Tab::General, "tab-general", "General"),
    (Tab::Voice, "tab-voice", "Voice"),
    (Tab::Brain, "tab-brain", "Brain"),
    (Tab::Setup, "tab-setup", "Permissions"),
];

/// Where the Gemini key stands, as the Voice tab shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyState {
    /// Not looked up yet.
    Unknown,
    Missing,
    /// Added here, in the Keychain.
    Saved,
    /// From the environment or the local vault.
    Found,
    Checking,
    Problem(String),
}

/// One key entry in Settings.
pub struct KeyField {
    pub state: KeyState,
    /// What is being pasted. Masked, and emptied as soon as it is sent off.
    pub edit: rune::TextEdit,
    /// Answer from a lookup or check running on the side.
    result: Option<std::sync::mpsc::Receiver<KeyState>>,
}

impl Default for KeyField {
    fn default() -> Self {
        Self { state: KeyState::Unknown, edit: rune::TextEdit::default().secure(), result: None }
    }
}

impl KeyField {
    fn look_up(kind: Kind) -> KeyState {
        if keystore::saved_key(kind).is_some() {
            KeyState::Saved
        } else if keystore::load(kind).is_some() {
            KeyState::Found
        } else {
            KeyState::Missing
        }
    }

    /// Off the UI thread: the Keychain and the check can both be slow.
    fn job(&mut self, job: impl FnOnce() -> KeyState + Send + 'static) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.result = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(job());
            crate::runtime::wake_ui();
        });
    }

    /// Check the pasted key with its service, then keep it in the Keychain.
    fn save(&mut self, kind: Kind) {
        if self.state == KeyState::Checking {
            return;
        }
        let pasted = keystore::clean(&self.edit.text);
        self.edit = rune::TextEdit::default().secure();
        let Some(key) = pasted else {
            self.state = KeyState::Problem("That doesn't look like a key. Copy the whole key and paste it again.".into());
            return;
        };
        self.state = KeyState::Checking;
        self.job(move || {
            let checked = match kind {
                Kind::Gemini => keystore::check_gemini(&key),
                Kind::DeepSeek | Kind::OpenCodeGo => {
                    let model = direct::models().into_iter().find(|m| Provider::parse(&m.provider).map(crate::runtime::key_kind) == Some(kind));
                    let provider = model.as_ref().and_then(|m| Provider::parse(&m.provider));
                    match (provider, model) {
                        (Some(p), Some(m)) => direct::check_key(p.url(), &m.id, &key),
                        _ => Err("That service isn't available.".into()),
                    }
                }
            };
            match checked.and_then(|()| keystore::save_key(kind, &key)) {
                Ok(()) => {
                    crate::runtime::reload_config();
                    KeyState::Saved
                }
                Err(why) => KeyState::Problem(why),
            }
        });
    }

    fn remove(&mut self, kind: Kind) {
        self.state = KeyState::Checking;
        self.job(move || match keystore::remove_key(kind) {
            Ok(()) => {
                crate::runtime::reload_config();
                Self::look_up(kind)
            }
            Err(why) => KeyState::Problem(why),
        });
    }

    /// Returns true when the status changed.
    fn poll(&mut self, kind: Kind) -> bool {
        if self.state == KeyState::Unknown && self.result.is_none() {
            self.job(move || Self::look_up(kind));
        }
        let Some(state) = self.result.as_ref().and_then(|rx| rx.try_recv().ok()) else { return false };
        self.result = None;
        self.state = state;
        true
    }
}

/// State of the status/settings window.
pub struct MenuState {
    pub gemini_key: KeyField,
    /// Key for the service of the chosen model.
    pub brain_key: KeyField,
    /// Pi's files are in this app.
    pub pi_present: bool,
    pub cfg: WingmanConfig,
    pub tab: Tab,
    /// Mirrors the orb's awake state for the status line (the orb owns the live controller).
    pub awake: bool,
    /// Status of the brain connection shown under the status line (stub until the Pi sidecar
    /// crate is wired).
    pub brain_status: String,
    pub setup: crate::ui::setup::SetupState,
    /// Where to persist config; `None` saves to `wingman_core::config::config_path()`.
    pub save_path: Option<PathBuf>,
    /// Result of the last save, shown in the footer.
    pub last_saved: Option<String>,
    pub quit_requested: bool,
    /// Last [`config_rev`] seen; a newer one means the menu bar changed a setting.
    pub seen_rev: u64,
    /// When the OS permission status was last re-read (polled ~1/s while the window is open).
    pub last_perm_check: Option<std::time::Instant>,
    /// Set once the live app has decided whether to land on the Setup tab.
    pub auto_setup_done: bool,
}

impl Default for MenuState {
    fn default() -> Self {
        Self::new()
    }
}

impl MenuState {
    pub fn new() -> Self {
        Self::with_config(WingmanConfig::load())
    }

    pub fn with_config(cfg: WingmanConfig) -> Self {
        Self {
            gemini_key: KeyField::default(),
            brain_key: KeyField::default(),
            pi_present: wingman_brain::resolve().is_some(),
            cfg,
            tab: crate::window::initial_tab(),
            awake: false,
            brain_status: "Starting".into(),
            setup: crate::ui::setup::SetupState::default(),
            save_path: None,
            last_saved: None,
            quit_requested: false,
            seen_rev: config_rev(),
            last_perm_check: None,
            auto_setup_done: false,
        }
    }

    /// How to talk to it right now.
    pub fn status_line(&self) -> String {
        if self.cfg.hands_free { "Always listening".into() } else { "Hold right ⌘ to talk".into() }
    }

    pub fn save(&mut self) {
        let res = match &self.save_path {
            Some(path) => self.cfg.save_to(path),
            None => self.cfg.save(),
        };
        self.last_saved = Some(match res {
            Ok(()) => {
                if self.save_path.is_none() {
                    crate::runtime::reload_config();
                    crate::tray::refresh();
                }
                "Saved".into()
            }
            Err(e) => format!("Could not save: {e}"),
        });
    }

    pub fn set_awake(&mut self, awake: bool) {
        self.awake = awake;
        if awake {
            self.brain_status = "Ready".into();
        }
    }

    /// Menu Stop: interrupts the turn (halts hands, aborts Pi, stops speech).
    pub fn stop(&mut self) {
        crate::runtime::stop();
        self.brain_status = "Stopped".into();
        self.awake = true;
    }

    /// Mirror the live backend snapshot into this window's status fields.
    fn sync_runtime(&mut self) -> bool {
        let Some(snap) = crate::runtime::snapshot() else { return false };
        let mut changed = false;
        if self.awake != snap.awake {
            self.awake = snap.awake;
            changed = true;
        }
        if !snap.brain_status.is_empty() && self.brain_status != snap.brain_status && !self.brain_status.contains("Stopped") {
            self.brain_status = snap.brain_status.clone();
            changed = true;
        }
        if self.seen_rev != config_rev() {
            self.seen_rev = config_rev();
            self.cfg = WingmanConfig::load();
            changed = true;
        }
        changed
    }

    pub fn set_voice(&mut self, v: VoiceChoice) {
        self.cfg.voice = v;
        self.save();
    }

    pub fn set_gemini_voice(&mut self, v: &str) {
        self.cfg.gemini_voice = v.to_string();
        self.save();
    }

    pub fn set_model(&mut self, key: &str) {
        self.cfg.model = key.to_string();
        self.brain_key = KeyField::default();
        self.save();
    }

    pub fn set_thinking(&mut self, level: &str) {
        self.cfg.thinking = level.to_string();
        self.save();
    }

    pub fn set_freedom(&mut self, level: FreedomLevel) {
        self.cfg.freedom = level;
        self.save();
    }

    pub fn toggle_speak_replies(&mut self) {
        self.cfg.speak_replies = !self.cfg.speak_replies;
        self.save();
    }

    pub fn request_permission(&mut self, p: crate::ui::setup::Permission) {
        self.setup.request(p);
        self.last_perm_check = None;
    }

    pub fn open_permission_settings(&mut self, p: crate::ui::setup::Permission) {
        self.setup.open_settings(p);
        self.last_perm_check = None;
    }

    /// Re-read OS permissions at most once a second. Returns true when anything changed.
    pub fn poll_permissions(&mut self) -> bool {
        let due = self
            .last_perm_check
            .map(|t| t.elapsed() >= std::time::Duration::from_secs(1))
            .unwrap_or(true);
        if !due {
            return false;
        }
        self.last_perm_check = Some(std::time::Instant::now());
        self.setup.refresh()
    }

    fn key_field(&mut self, kind: Kind) -> &mut KeyField {
        if kind == Kind::Gemini { &mut self.gemini_key } else { &mut self.brain_key }
    }

    fn brain_kind(&self) -> Kind {
        crate::runtime::key_kind(direct::choose(&self.cfg.model).0)
    }

    fn poll_keys(&mut self) -> bool {
        let kind = self.brain_kind();
        self.gemini_key.poll(Kind::Gemini) | self.brain_key.poll(kind)
    }

    pub fn toggle_live_voice(&mut self) {
        self.cfg.live_voice = !self.cfg.live_voice;
        self.save();
    }

    pub fn toggle_pi(&mut self) {
        self.cfg.use_pi = !self.cfg.use_pi;
        self.save();
    }

    /// Voice picker entries (Gemini voices).
    pub fn voices(&self) -> &'static [&'static str] {
        &GEMINI_VOICES
    }

    /// The active voice name.
    pub fn active_voice(&self) -> &str {
        self.cfg.effective_gemini_voice()
    }
}

// MARK: view

/// Colors for one frame.
#[derive(Clone, Copy)]
struct Paint {
    t: tok::Theme,
    accent: Color,
    warn: Color,
}

fn paint(dark: bool) -> Paint {
    let mut t = tok::theme(dark);
    let gray = |d: f32, l: f32| {
        let g = if dark { d } else { l };
        srgb(g, g, g + 0.005, 1.0)
    };
    t.bg = gray(0.045, 0.995);
    t.card = gray(0.077, 0.985);
    t.card_border = gray(0.157, 0.89);
    t.separator = gray(0.138, 0.91);
    t.text = gray(0.96, 0.065);
    t.text_secondary = gray(0.65, 0.36);
    t.control_track = gray(0.136, 0.935);
    t.indicator = gray(0.245, 0.995);
    t.control_off = gray(0.27, 0.74);
    t.hover = gray(0.114, 0.95);
    Paint {
        t, accent: t.text,
        warn: if dark { srgb(1.0, 0.71, 0.34, 1.0) } else { srgb(0.64, 0.34, 0.05, 1.0) },
    }
}

const LABEL: TextStyle = TextStyle::new(12.0, 430.0);
const BODY: TextStyle = TextStyle::new(13.0, 520.0);
const SMALL: TextStyle = TextStyle::new(11.0, 500.0);
static GENERAL: Icon = Icon { name: "wm-general", view: 20.0,
    body: r#"<path d="M2 6h4m4 0h8M2 14h8m4 0h4" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/><g stroke="currentColor" stroke-width="1.5" fill="none"><circle cx="8" cy="6" r="2"/><circle cx="12" cy="14" r="2"/></g>"# };
static VOICE: Icon = Icon { name: "wm-voice", view: 20.0,
    body: r#"<path d="M3 8v4M6.5 5v10M10 2v16M13.5 6v8M17 8v4" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"/>"# };
static BRAIN: Icon = Icon { name: "wm-model", view: 20.0,
    body: r#"<path d="M10 2L18 6.5L10 11L2 6.5Z M2 10L10 14.5L18 10 M2 13.5L10 18L18 13.5" stroke="currentColor" stroke-width="1.5" fill="none" stroke-linejoin="round"/>"# };
static PERMS: Icon = Icon { name: "wm-access", view: 20.0,
    body: r#"<path d="M10 2L17 5V9Q17 15 10 18Q3 15 3 9V5Z M7 10L9 12L13 8" stroke="currentColor" stroke-width="1.5" fill="none" stroke-linejoin="round"/>"# };

fn note(s: impl Into<String>, p: Paint) -> El {
    text(s.into()).font(LABEL).color(p.t.text_secondary).wrap()
}

fn button(
    key: impl Into<String>,
    title: impl Into<String>,
    main: bool,
    p: Paint,
    on: impl Fn(&mut MenuState) + 'static,
) -> El {
    let title = title.into();
    row()
        .key(key.into())
        .role("button")
        .label(title.clone())
        .focusable(true)
        .h(28.0)
        .px(12.0)
        .center_y()
        .radius(7.0)
        .fill(if main { p.accent } else { p.t.control_track })
        .hover_brightness(1.08)
        .on_press(move |s: &mut MenuState| on(s))
        .child(text(title).font(TextStyle::new(12.0, 550.0)).color(if main { p.t.card } else { p.t.text }))
}

/// A titled card; rows are separated by hairlines.
fn section(title: &str, p: Paint, rows: Vec<El>) -> El {
    let mut card = col().w_full().radius(10.0).fill(p.t.card).border(1.0, p.t.card_border);
    for (i, r) in rows.into_iter().enumerate() {
        if i > 0 {
            card = card.child(row().w_full().px(14.0).child(el().grow(1.0).h(1.0).fill(p.t.separator)));
        }
        card = card.child(r);
    }
    let mut out = col().w_full().gap(6.0);
    if !title.is_empty() {
        out = out.child(text(title).font(TextStyle::new(12.0, 580.0)).color(p.t.text_secondary));
    }
    out.child(card)
}

/// Title and explanation on the left, a control on the right.
fn line(title: &str, detail: &str, control: El, p: Paint) -> El {
    let mut words = col().grow(1.0).min_w(0.0).gap(2.0).child(text(title).font(BODY).color(p.t.text));
    if !detail.is_empty() {
        words = words.child(note(detail, p));
    }
    row().w_full().px(14.0).py(10.0).gap(14.0).center_y().child(words).child(control)
}

fn switch(key: &str, title: &str, on: bool, p: Paint, flip: impl Fn(&mut MenuState) + 'static) -> El {
    row()
        .key(key)
        .role("switch")
        .label(title)
        .checked(on)
        .focusable(true)
        .w(34.0)
        .h(20.0)
        .px(2.0)
        .center_y()
        .radius(11.0)
        .fill(if on { p.accent } else { p.t.control_off })
        .on_press(move |s: &mut MenuState| flip(s))
        .child(el().grow(if on { 1.0 } else { 0.0 }))
        .child(el().size(16.0, 16.0).radius(8.0).fill(if on { p.t.bg } else { p.t.knob }))
}

/// One row of a pick-one list, with a radio dot.
fn option(
    key: impl Into<String>,
    title: &str,
    detail: &str,
    selected: bool,
    p: Paint,
    on: impl Fn(&mut MenuState) + 'static,
) -> El {
    let dot = row()
        .w(16.0)
        .h(16.0)
        .radius(8.0)
        .items_center()
        .justify_center()
        .border(1.5, if selected { p.accent } else { p.t.control_off })
        .child(el().w(8.0).h(8.0).radius(4.0).fill(p.accent.alpha(if selected { 1.0 } else { 0.0 })));
    let mut words = col().grow(1.0).min_w(0.0).gap(2.0).child(text(title).font(BODY).color(p.t.text));
    if !detail.is_empty() {
        words = words.child(note(detail, p));
    }
    row()
        .key(key.into())
        .role("radio")
        .label(title)
        .checked(selected)
        .focusable(true)
        .w_full()
        .px(14.0)
        .py(9.0)
        .gap(12.0)
        .center_y()
        .radius(10.0)
        .hover_fill(p.t.hover)
        .on_press(move |s: &mut MenuState| on(s))
        .child(words)
        .child(dot)
}

fn status_tag(label: &str, color: Color) -> El {
    row()
        .gap(6.0)
        .center_y()
        .child(el().w(7.0).h(7.0).radius(4.0).fill(color))
        .child(text(label).font(LABEL).color(color))
}

fn voice_detail(v: &str) -> &'static str {
    match v {
        "Sulafat" => "Warm",
        "Aoede" => "Breezy",
        "Charon" => "Calm and informative",
        "Kore" => "Firm",
        "Puck" => "Upbeat",
        _ => "",
    }
}

pub fn view(s: &MenuState, cx: &mut Cx<MenuState>) -> El {
    let p = paint(cx.system_dark());

    let mut nav = col().w_full().gap(4.0);
    for (tab, key, title) in TABS {
        let on = s.tab == tab;
        let glyph = match tab {
            Tab::General => &GENERAL, Tab::Voice => &VOICE,
            Tab::Brain => &BRAIN, Tab::Setup => &PERMS,
        };
        let ink = if on { p.t.text } else { p.t.text_secondary };
        let mut item = row()
            .key(key).role("tab").label(title).focusable(true)
            .w_full().h(34.0).px(10.0).center_y().gap(10.0).radius(8.0)
            .fill(if on { p.t.control_track } else { p.t.hover.alpha(0.0) })
            .on_press(move |s: &mut MenuState| s.tab = tab)
            .child(icon(glyph, 16.0).color(ink))
            .child(text(title).font(BODY).color(ink))
            .child(el().grow(1.0));
        if !on {
            item = item.hover_fill(p.t.hover);
        }
        if tab == Tab::Setup && !s.setup.all_ready() {
            item = item.child(el().w(8.0).h(8.0).radius(4.0).fill(p.warn));
        }
        nav = nav.child(item);
    }

    let sidebar = col()
        .w(176.0).h_full().padding(12.0).gap(20.0)
        .fill(p.t.card)
        .child(row().w_full().px(9.0).pt(10.0).gap(10.0).center_y()
            .child(super::voice_mark(p.t.text, 1.0))
            .child(text("Wingman").font(TextStyle::new(16.0, 660.0)).color(p.t.text)))
        .child(nav)
        .child(el().grow(1.0))
        .child(col().w_full().px(8.0).gap(8.0)
            .child(status_tag(if s.setup.all_ready() { "Setup complete" } else { "Setup needed" },
                if s.setup.all_ready() { p.t.text_secondary } else { p.warn }))
            .child(text(s.status_line()).font(SMALL).color(p.t.text_secondary)))
        .child(el().w_full().h(1.0).fill(p.t.separator))
        .child(
            row()
                .key("quit")
                .role("button")
                .label("Quit Wingman")
                .focusable(true)
                .w_full()
                .h(32.0)
                .px(10.0)
                .center_y()
                .radius(7.0)
                .hover_fill(p.t.hover)
                .on_press(|s: &mut MenuState, tx: &mut Tx| {
                    s.quit_requested = true;
                    tx.quit();
                })
                .child(text("Quit Wingman").font(BODY).color(p.t.text_secondary)),
        );

    let (title, body) = match s.tab {
        Tab::General => ("General", general_tab(s, p)),
        Tab::Voice => ("Voice", voice_tab(s, p)),
        Tab::Brain => ("Brain", brain_tab(s, p)),
        Tab::Setup => ("Permissions", setup_tab(s, p)),
    };
    let mut head = row()
        .w_full()
        .justify_between()
        .center_y()
        .child(text(title).font(TextStyle::new(21.0, 630.0)).color(p.t.text));
    if let Some(e) = s.last_saved.as_ref().filter(|m| *m != "Saved") {
        head = head.child(text(e.clone()).font(LABEL).color(p.warn));
    }

    row()
        .key("menu-root")
        .w_full()
        .h_full()
        .fill(p.t.bg)
        .child(sidebar)
        .child(el().w(1.0).h_full().fill(p.t.separator))
        .child(
            col()
                // A key per tab, so each one starts at its own scroll position.
                .key(format!("content-{title}"))
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .padding(25.0)
                .gap(18.0)
                .child(head)
                .child(body),
        )
}

fn page() -> El {
    col().w_full().gap(18.0)
}

fn general_tab(s: &MenuState, p: Paint) -> El {
    let mut out = page();
    if !s.setup.all_ready() {
        out = out.child(section(
            "",
            p,
            vec![line(
                "Finish setup",
                "Review access and speech recognition on this Mac.",
                button("open-setup", "Set up", true, p, |s| s.tab = Tab::Setup),
                p,
            )],
        ));
    } else {
        let keycap = row().key("talk-shortcut").center_y().gap(7.0).px(11.0).h(33.0)
            .radius(8.0).fill(p.t.control_track).border(1.0, p.t.control_off)
            .child(text("Right").font(LABEL).color(p.t.text))
            .child(text("⌘").font(TextStyle::new(17.0, 520.0)).color(p.t.text));
        out = out.child(row().w_full().center_y().padding(16.0).gap(15.0)
            .radius(12.0).fill(p.t.card).border(1.0, p.t.card_border)
            .child(row().size(42.0, 42.0).center().radius(21.0).fill(p.t.text)
                .child(super::voice_mark(p.t.bg, 1.0)))
            .child(col().grow(1.0).min_w(0.0).gap(3.0)
                .child(text("Hold to talk").font(TextStyle::new(15.0, 590.0)).color(p.t.text))
                .child(note("Release the key to send your request.", p)))
            .child(keycap));
    }
    let mut freedom = Vec::new();
    for (level, key, detail) in [
        (FreedomLevel::AskAll, "freedom-askAll", "Review each click and keystroke."),
        (FreedomLevel::AskRisky, "freedom-askRisky", "Review sensitive actions like sending or deleting."),
        (FreedomLevel::Full, "freedom-full", "Run actions without asking for approval."),
    ] {
        let label = match level {
            FreedomLevel::AskAll => "Always ask",
            FreedomLevel::AskRisky => "Ask for sensitive actions",
            FreedomLevel::Full => "Full access",
        };
        freedom.push(option(key, label, detail, s.cfg.freedom == level, p, move |s| s.set_freedom(level)));
    }
    out.child(section(
        "",
        p,
        vec![
            line(
                "Hands-free listening",
                "Respond to speech without holding right ⌘.",
                switch("hands-free", "Hands-free listening", s.cfg.hands_free, p, |s| {
                    s.cfg.hands_free = !s.cfg.hands_free;
                    s.save();
                }),
                p,
            ),
            line(
                "Stop current task",
                "Press Esc twice or click the orb.",
                button("stop", "Stop", false, p, |s| s.stop()),
                p,
            ),
        ],
    ))
    .child(section("Action approvals", p, freedom))
}

fn voice_tab(s: &MenuState, p: Paint) -> El {
    let voices = s
        .voices()
        .iter()
        .map(|v| {
            let v = *v;
            option(format!("voice-{v}"), v, voice_detail(v), s.active_voice() == v, p, move |s| s.set_gemini_voice(v))
        })
        .collect();
    page()
        .child(section(
            "",
            p,
            vec![
                line(
                    "Live conversation",
                    "Gemini hears you and sees your screen while you hold the talk key, and answers in its own voice. Uses your Gemini key; Google may charge for it.",
                    switch("live-voice", "Live conversation", s.cfg.live_voice, p, |s| s.toggle_live_voice()),
                    p,
                ),
                line(
                    "Speak replies",
                    "Read answers aloud as they appear.",
                    switch("speak-replies", "Speak replies", s.cfg.speak_replies, p, |s| s.toggle_speak_replies()),
                    p,
                ),
                line(
                    "Voice preview",
                    s.active_voice(),
                    button("voice-preview", "Play", false, p, |_| {
                        crate::runtime::send(crate::runtime::Cmd::PreviewVoice);
                    }),
                    p,
                ),
            ],
        ))
        .child(section("Gemini key", p, vec![key_row(&s.gemini_key, Kind::Gemini, p)]))
        .child(section("Voice", p, voices))
}

fn key_row(field: &KeyField, kind: Kind, p: Paint) -> El {
    let (id, label, need) = match kind {
        Kind::Gemini => ("gemini-key", "Gemini key", "Wingman needs a Gemini key to speak. Get one free at aistudio.google.com/apikey."),
        Kind::DeepSeek => ("brain-key", "DeepSeek key", "Wingman needs a DeepSeek key to think. Get one at platform.deepseek.com/api_keys."),
        Kind::OpenCodeGo => ("brain-key", "OpenCode Go key", "Wingman needs your OpenCode Go key to think. Copy it from opencode.ai."),
    };
    let (detail, tag) = match &field.state {
        KeyState::Unknown => ("Looking for a key.".to_string(), None),
        KeyState::Missing => (need.into(), Some(("Needed", p.warn))),
        KeyState::Saved => ("Your key is in this Mac's Keychain. Paste a new one to replace it.".into(), Some(("Added", p.accent))),
        KeyState::Found => ("Using the key already set up on this Mac. Paste your own to use that instead.".into(), Some(("Ready", p.accent))),
        KeyState::Checking => ("Checking your key.".into(), Some(("Checking", p.t.text_secondary))),
        KeyState::Problem(why) => (why.clone(), Some(("Not saved", p.warn))),
    };
    let mut head = row().w_full().gap(14.0).center_y()
        .child(col().grow(1.0).min_w(0.0).child(note(detail, p)));
    if let Some((label, color)) = tag {
        head = head.child(status_tag(label, color));
    }
    let input = rune::text_input(&field.edit, BODY)
        .single_line()
        .key(id)
        .label(label)
        .w_full()
        .color(p.t.text)
        .placeholder("Paste your key", p.t.text_secondary)
        .on_submit(move |s: &mut MenuState, _tx: &mut Tx| s.key_field(kind).save(kind));
    let input = if kind == Kind::Gemini {
        input.on_edit(|s: &mut MenuState| &mut s.gemini_key.edit)
    } else {
        input.on_edit(|s: &mut MenuState| &mut s.brain_key.edit)
    };
    let box_ = row().grow(1.0).min_w(0.0).h(30.0).px(10.0).center_y().radius(7.0)
        .fill(p.t.control_track).border(1.0, p.t.card_border).child(input);
    let mut entry = row().w_full().gap(8.0).center_y().child(box_)
        .child(button(format!("{id}-save"), "Save", true, p, move |s| s.key_field(kind).save(kind)));
    if field.state == KeyState::Saved {
        entry = entry.child(button(format!("{id}-remove"), "Remove", false, p, move |s| s.key_field(kind).remove(kind)));
    }
    col().w_full().px(14.0).py(12.0).gap(10.0).child(head).child(entry)
}

fn brain_tab(s: &MenuState, p: Paint) -> El {
    let mut levels = row().w_full().padding(3.0).gap(3.0).radius(9.0).fill(p.t.control_track);
    for level in THINKING_LEVELS {
        let on = s.cfg.thinking == level;
        levels = levels.child(
            row()
                .key(format!("thinking-{level}"))
                .role("radio")
                .label(capitalize(level))
                .checked(on)
                .focusable(true)
                .grow(1.0)
                .h(26.0)
                .items_center()
                .justify_center()
                .radius(7.0)
                .fill(if on { p.t.indicator } else { p.t.indicator.alpha(0.0) })
                .on_press(move |s: &mut MenuState| s.set_thinking(level))
                .child(text(capitalize(level)).font(LABEL).color(if on { p.t.text } else { p.t.text_secondary })),
        );
    }
    let (provider, chosen) = direct::choose(&s.cfg.model);
    let services = direct::models()
        .into_iter()
        .map(|m| {
            let key = m.key();
            let (name, detail) = match Provider::parse(&m.provider) {
                Some(Provider::OpenCodeGo) => ("OpenCode Go", "DeepSeek V4.1 Flash, on your OpenCode Go plan"),
                _ => ("DeepSeek", "DeepSeek V4.1 Flash, with your own DeepSeek key"),
            };
            option(format!("model-{key}"), name, detail, key == chosen.key(), p, move |s| s.set_model(&key))
        })
        .collect();
    let pi = if s.pi_present {
        line(
            "Use Pi for extra tasks",
            "Lets Wingman run commands, work with files and use your Pi skills.",
            switch("use-pi", "Use Pi for extra tasks", s.cfg.use_pi, p, |s| s.toggle_pi()),
            p,
        )
    } else {
        line("Use Pi for extra tasks", "Pi isn't included in this version of Wingman.", status_tag("Not included", p.t.text_secondary), p).key("use-pi")
    };
    page()
        .child(section("Model", p, services))
        .child(section(&format!("{} key", provider.name()), p, vec![key_row(&s.brain_key, s.brain_kind(), p)]))
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(text("Thinking").font(TextStyle::new(12.0, 580.0)).color(p.t.text_secondary))
                .child(levels)
                .child(note("Off is the quickest. Higher levels take longer and handle harder requests.", p)),
        )
        .child(section("Optional", p, vec![pi]))
}

fn setup_tab(s: &MenuState, p: Paint) -> El {
    use crate::ui::setup::{ModelState, PERMISSIONS};

    let mut rows = Vec::new();
    for perm in PERMISSIONS {
        let (_, granted, requested) = s.setup.row_status(perm);
        let control = if granted {
            status_tag("Allowed", p.accent)
        } else {
            let mut r = row().gap(8.0).center_y();
            if requested {
                r = r.child(button(format!("settings-{}", perm.title()), "Open Settings", false, p, move |s| {
                    s.open_permission_settings(perm)
                }));
            }
            r.child(button(format!("request-{}", perm.title()), "Allow", !requested, p, move |s| s.request_permission(perm)))
        };
        rows.push(line(perm.title(), perm.detail(), control, p).key(format!("perm-{}", perm.title())));
    }

    let (label, ok) = s.setup.model_status();
    let detail = match &s.setup.model {
        ModelState::Failed(e) => e.clone(),
        ModelState::Available => "Turns your speech into text on this Mac.".to_string(),
        _ => "Download once to transcribe speech on this Mac (490 MB).".to_string(),
    };
    let control = match s.setup.model {
        ModelState::Missing | ModelState::Failed(_) => button("download-model", "Download", true, p, |s| {
            wingman_ears::models::start_parakeet_download();
            s.last_perm_check = None;
        }),
        _ => status_tag(&label, if ok { p.accent } else { p.warn }),
    };
    let model = line("Speech model", &detail, control, p).key("perm-Speech");

    let mut out = page()
        .child(note(
            if s.setup.all_ready() {
                "All set. Wingman can hear you, see the screen and use the mouse and keyboard."
            } else {
                "Allow each permission below. Wingman checks for changes automatically."
            },
            p,
        ))
        .child(section("macOS permissions", p, rows))
        .child(section("On this Mac", p, vec![model]));
    if let Some(action) = s.setup.last_action.as_ref().filter(|_| !s.setup.all_ready()) {
        out = out.child(note(action.clone(), p));
    }
    if s.setup.needs_restart() {
        out = out.child(row().child(button("restart-app", "Restart Wingman", true, p, |_| {
            crate::ui::setup::restart_app();
            std::process::exit(0);
        })));
    }
    out
}

fn menu_poll(s: &mut MenuState, _t: f64, _tx: &mut rune::Tx) -> bool {
    let a = s.sync_runtime();
    let b = !crate::runtime::is_headless() && (s.poll_permissions() | s.poll_keys());
    // Live app only (headless snapshots have no runtime): land on Setup until everything is allowed.
    let mut c = false;
    if !s.auto_setup_done && crate::runtime::snapshot().is_some() {
        s.auto_setup_done = true;
        if !s.setup.all_ready() {
            s.tab = Tab::Setup;
            c = true;
        }
    }
    a || b || c
}

/// AppSpec for the status/settings window.
pub fn app_spec() -> AppSpec<MenuState> {
    AppSpec {
        scenes: &[
            ("ready", |s| {
                s.setup.status = crate::ui::setup::PermissionStatus::all_granted();
                s.setup.model = crate::ui::setup::ModelState::Available;
                s.set_awake(true);
            }),
            ("awake", |s| s.set_awake(true)),
            ("setup", |s| {
                s.tab = Tab::Setup;
                s.set_awake(true);
            }),
            ("granted", |s| {
                s.tab = Tab::Setup;
                s.setup.status = crate::ui::setup::PermissionStatus::all_granted();
                s.setup.model = crate::ui::setup::ModelState::Available;
                s.set_awake(true);
            }),
            ("voice", |s| {
                s.tab = Tab::Voice;
                s.set_awake(true);
            }),
            ("key", |s| {
                s.tab = Tab::Voice;
                s.gemini_key.state = KeyState::Missing;
                s.set_awake(true);
            }),
            ("brain", |s| {
                s.tab = Tab::Brain;
                s.brain_key.state = KeyState::Missing;
                s.set_awake(true);
            }),
            ("full", |s| {
                s.set_awake(true);
                s.cfg.freedom = FreedomLevel::Full;
            }),
        ],
        min_size: Some((640.0, 460.0)),
        poll: Some(menu_poll),
        ..AppSpec::new("Wingman", (720.0, 540.0), MenuState::new, view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};
    use std::path::PathBuf;

    fn temp_config(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "wingman-menu-test-{tag}-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&p);
        p
    }

    fn state_with_temp(tag: &str) -> (MenuState, PathBuf) {
        let path = temp_config(tag);
        let mut s = MenuState::with_config(WingmanConfig::default());
        s.save_path = Some(path.clone());
        (s, path)
    }

    #[test]
    fn defaults_match_swift_settings() {
        let s = MenuState::with_config(WingmanConfig::default());
        assert_eq!(s.cfg.voice, VoiceChoice::Gemini);
        assert_eq!(s.cfg.freedom, FreedomLevel::AskRisky);
        assert_eq!(s.active_voice(), "Sulafat");
        assert_eq!(s.status_line(), "Hold right ⌘ to talk");
        assert!(s.cfg.speak_replies);
        assert_eq!(s.cfg.model, "deepseek/deepseek-flash");
        assert!(!s.cfg.use_pi, "works without Pi");
    }

    #[test]
    fn plain_names_match_swift() {
        assert_eq!(FreedomLevel::AskAll.plain_name(), "Ask me every time");
        assert_eq!(FreedomLevel::AskRisky.plain_name(), "Ask for risky things");
        assert_eq!(FreedomLevel::Full.plain_name(), "Full access");
    }

    #[test]
    fn setters_persist_to_config_and_reload() {
        let (mut s, path) = state_with_temp("persist");
        s.set_voice(VoiceChoice::Gemini);
        s.set_gemini_voice("Aoede");
        s.set_model("opencode-go/deepseek-v4.1-flash");
        s.set_thinking("high");
        s.set_freedom(FreedomLevel::Full);
        s.toggle_speak_replies();
        assert_eq!(s.last_saved.as_deref(), Some("Saved"));

        let back = WingmanConfig::load_from(&path);
        assert_eq!(back.voice, VoiceChoice::Gemini);
        assert_eq!(back.effective_gemini_voice(), "Aoede");
        assert_eq!(back.model, "opencode-go/deepseek-v4.1-flash");
        assert_eq!(back.thinking, "high");
        assert_eq!(back.freedom, FreedomLevel::Full);
        assert!(!back.speak_replies);
        assert_eq!(MenuState::with_config(back).active_voice(), "Aoede");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn voice_picker_lists_gemini_voices() {
        let s = MenuState::with_config(WingmanConfig::default());
        assert_eq!(s.voices(), &GEMINI_VOICES);
        assert_eq!(s.active_voice(), "Sulafat", "blank or default Gemini voice");
    }

    #[test]
    fn each_service_has_its_own_key() {
        let (mut s, path) = state_with_temp("model");
        assert_eq!(s.brain_kind(), Kind::DeepSeek);
        s.brain_key.state = KeyState::Saved;
        s.set_model("opencode-go/deepseek-v4.1-flash");
        assert_eq!(s.brain_kind(), Kind::OpenCodeGo);
        assert_eq!(s.brain_key.state, KeyState::Unknown, "looked up again");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn setup_status_and_permission_polling() {
        let (mut s, path) = state_with_temp("setup");
        assert!(!s.setup.status.ready());
        // First poll reads the OS; an immediate second poll is throttled.
        s.poll_permissions();
        assert!(s.last_perm_check.is_some());
        assert!(!s.poll_permissions());
        s.setup.status = crate::ui::setup::PermissionStatus::all_granted();
        assert!(s.setup.status.ready());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn ready_screen_shows_shortcut_in_both_themes() {
        for dark in [false, true] {
            let mut s = MenuState::with_config(WingmanConfig::default());
            s.setup = crate::ui::setup::SetupState::new(crate::ui::setup::PermissionStatus::all_granted());
            let mut rt = Runtime::new(s, view, (720.0, 540.0), Env::new(dark, 2.0));
            rt.frame(0.0);
            assert!(rt.find("talk-shortcut").is_some());
            assert!(rt.find("open-setup").is_none());
        }
    }

    #[test]
    fn every_tab_builds_its_controls() {
        for (tab, keys) in [
            (Tab::General, vec!["stop", "hands-free", "freedom-askRisky", "freedom-full", "quit", "tab-brain"]),
            (Tab::Voice, vec!["live-voice", "speak-replies", "voice-preview", "voice-Sulafat", "voice-Puck", "gemini-key", "gemini-key-save"]),
            (Tab::Brain, vec!["thinking-low", "model-opencode-go/deepseek-v4.1-flash", "brain-key", "brain-key-save", "use-pi"]),
            (Tab::Setup, vec!["perm-Microphone", "perm-Accessibility", "perm-Screen Recording", "perm-Speech"]),
        ] {
            let mut s = MenuState::with_config(WingmanConfig::default());
            s.tab = tab;
            let mut rt = Runtime::new(s, view, (720.0, 540.0), Env::new(true, 2.0));
            rt.frame(0.0);
            for key in keys {
                assert!(rt.find(key).is_some(), "{tab:?}: {key} present");
            }
        }
    }

    #[test]
    fn tapping_menu_controls_mutates_and_persists() {
        let (s, path) = state_with_temp("tap");
        let mut rt = Runtime::new(s, view, (720.0, 540.0), Env::new(true, 2.0));
        rt.frame(0.0);
        let tap = |rt: &mut Runtime<MenuState>, key: &str| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
        };
        tap(&mut rt, "hands-free");
        assert!(rt.state.cfg.hands_free);
        assert_eq!(rt.state.status_line(), "Always listening");
        tap(&mut rt, "freedom-full");
        assert_eq!(rt.state.cfg.freedom, FreedomLevel::Full);
        tap(&mut rt, "stop");
        assert!(rt.state.brain_status.contains("Stopped"));
        tap(&mut rt, "tab-voice");
        tap(&mut rt, "voice-Aoede");
        assert_eq!(rt.state.cfg.effective_gemini_voice(), "Aoede");
        tap(&mut rt, "tab-brain");
        tap(&mut rt, "thinking-high");
        assert_eq!(rt.state.cfg.thinking, "high");
        tap(&mut rt, "model-opencode-go/deepseek-v4.1-flash");
        assert_eq!(rt.state.cfg.model, "opencode-go/deepseek-v4.1-flash");
        tap(&mut rt, "tab-setup");
        assert_eq!(rt.state.tab, Tab::Setup);
        assert!(rt.find("perm-Microphone").is_some());
        tap(&mut rt, "request-Microphone");
        assert_eq!(rt.state.setup.row_status(crate::ui::setup::Permission::Mic).0, "Waiting");

        let back = WingmanConfig::load_from(&path);
        assert_eq!(back.voice, VoiceChoice::Gemini);
        assert_eq!(back.effective_gemini_voice(), "Aoede");
        assert_eq!(back.freedom, FreedomLevel::Full);
        assert_eq!(back.thinking, "high");
        assert_eq!(back.model, "opencode-go/deepseek-v4.1-flash");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_bad_paste_is_explained_and_wiped_without_calling_google() {
        let (mut s, path) = state_with_temp("key");
        s.tab = Tab::Voice;
        s.gemini_key.edit = rune::TextEdit::new("nope").secure();
        s.gemini_key.save(Kind::Gemini);
        assert!(matches!(s.gemini_key.state, KeyState::Problem(_)));
        assert!(s.gemini_key.edit.text.is_empty());
        assert!(s.gemini_key.result.is_none(), "no lookup or request started");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn scenes_are_registered() {
        let spec = app_spec();
        let names: Vec<&str> = spec.scenes.iter().map(|(n, _)| *n).collect();
        for want in ["awake", "setup", "granted", "voice", "brain", "full"] {
            assert!(names.contains(&want), "scene {want} registered");
        }
    }
}
