//! Top capsule, click-through annotations and settings.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use rune::{AnyWindowSpec, AppSpec, Display, WindowHandle, WindowOptions, WindowSpec};

use crate::orb::OrbState;
use crate::state::ApprovalRequest;
use crate::ui::annotations::AnnotationsState;
use crate::ui::menu::{MenuState, Tab};

/// Logical size of the orb window (points).
pub const ORB_POINTS: f64 = 48.0;
/// Gap between the orb and the work-area corner (points).
pub const ORB_MARGIN: f64 = 10.0;

/// Wingman's own debug flags. Rune tooling flags pass through untouched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cli {
    /// `--say "text"`: wake + submit text (real backend when windowed).
    pub say: Option<String>,
    /// `--hear file.wav`: feed a 16 kHz mono WAV through the real STT + voice routing path.
    pub hear: Option<String>,
    /// `--check-takeover`: test the mouse stop with real events, write a report and exit.
    pub check_takeover: bool,
    /// `--menu`: show the menu window at launch.
    pub menu: bool,
    /// `--setup`: show the menu window on its Setup tab at launch.
    pub setup: bool,
}

static CLI: OnceLock<Cli> = OnceLock::new();

/// Handle to the status/settings window, captured from `on_created` in windowed runs so the orb
/// can reveal and focus the hidden window on a secondary click. (`on_created` does not run in
/// headless tooling; there `--window menu` selects the window directly.)
fn menu_slot() -> &'static Mutex<Option<WindowHandle>> {
    static SLOT: OnceLock<Mutex<Option<WindowHandle>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

static MENU_WANTED: AtomicBool = AtomicBool::new(false);

/// Open the settings window, from any thread. The orb's next frame does it on the UI thread.
pub fn want_menu() {
    MENU_WANTED.store(true, Ordering::Relaxed);
    crate::runtime::wake_ui();
}

/// UI thread only: open or focus the settings window if someone asked for it.
pub fn open_wanted_menu() {
    if MENU_WANTED.swap(false, Ordering::Relaxed) && !reveal_menu() {
        let handle = rune::open_window(menu_spec());
        if let Some(why) = handle.failure() {
            crate::runtime::dlog(format!("settings window did not open: {why:?}"));
        }
    }
}

/// Show and focus the existing menu window. Returns false when it is not open (headless, closed,
/// or never created), so the caller can open a fresh one.
fn reveal_menu() -> bool {
    let mut slot = menu_slot().lock().unwrap_or_else(|e| e.into_inner());
    match slot.as_ref() {
        Some(handle) if !handle.is_closed() => {
            handle.show();
            handle.focus();
            true
        }
        Some(_) => {
            *slot = None;
            false
        }
        None => false,
    }
}

/// The parsed host flags (defaults when the binary is driven by tests).
pub fn cli() -> &'static Cli {
    CLI.get_or_init(Cli::default)
}

/// Store the parsed host flags once at startup (ignored if already set, e.g. in tests).
pub fn set_cli(c: Cli) {
    let _ = CLI.set(c);
}

/// Split Wingman's flags from the arguments handed to Rune's tooling parser.
pub fn parse_cli<I: IntoIterator<Item = String>>(raw: I) -> (Cli, Vec<String>) {
    let raw: Vec<String> = raw.into_iter().collect();
    let mut cli = Cli::default();
    let mut rest = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let a = raw[i].as_str();
        if a == "--say" {
            if i + 1 < raw.len() {
                cli.say = Some(raw[i + 1].clone());
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if a == "--hear" {
            if i + 1 < raw.len() {
                cli.hear = Some(raw[i + 1].clone());
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(v) = a.strip_prefix("--say=") {
            cli.say = Some(v.to_string());
            i += 1;
            continue;
        }
        if a == "--check-takeover" {
            cli.check_takeover = true;
            i += 1;
            continue;
        }
        if a == "--menu" {
            cli.menu = true;
            i += 1;
            continue;
        }
        if a == "--setup" {
            cli.setup = true;
            cli.menu = true;
            i += 1;
            continue;
        }
        rest.push(raw[i].clone());
        i += 1;
    }
    (cli, rest)
}

// MARK: scenes

fn orb_scene_asleep(s: &mut OrbState) {
    s.ctl.wake();
    s.ctl.sleep_now();
    s.sync_scene();
}

fn orb_scene_listening(s: &mut OrbState) {
    s.ctl.wake();
    s.ctl.set_level(0.55);
    s.panel.chat = crate::runtime::Chat { visible: true, you: "make a small table of three fruits with prices and".into(), doing: "Listening".into(), wingman: "".into(), ..Default::default() };
    s.sync_scene();
}

fn orb_scene_thinking(s: &mut OrbState) {
    s.ctl.wake();
    s.ctl.submit("open Safari");
    s.sync_scene();
}

fn orb_scene_acting(s: &mut OrbState) {
    s.ctl.wake();
    s.ctl.submit("open Safari");
    s.ctl.tool_started();
    s.ctl.activity("Clicking Save");
    s.panel.chat = crate::runtime::Chat { visible: true, you: "make a small table of three fruits with prices and quantities".into(), doing: "Typing".into(), wingman: "".into(), ..Default::default() };
    s.sync_scene();
}

fn orb_scene_speaking(s: &mut OrbState) {
    s.ctl.wake();
    s.ctl.submit("open Safari");
    s.ctl.tool_started();
    s.ctl.deliver_reply("Done. I opened Safari.");
    s.ctl.set_level(0.7);
    s.panel.chat = crate::runtime::Chat { visible: true, you: "how tall is the Burj Khalifa".into(), doing: "".into(), wingman: "The Burj Khalifa, 828 metres.".into(), ..Default::default() };
    s.sync_scene();
    s.drain_effects();
}

fn orb_scene_error(s: &mut OrbState) {
    s.ctl.wake();
    s.ctl.fail("Pi not found");
    s.sync_scene();
}

fn orb_scene_approval(s: &mut OrbState) {
    s.ctl.wake();
    s.ctl.submit("send it");
    s.ctl.tool_started();
    s.ctl.ask_approval(ApprovalRequest {
        summary: "Click “Send” in Mail".into(),
        app: "Mail".into(),
    });
    s.ctl.set_level(0.5);
    s.sync_scene();
    s.drain_effects();
}

fn orb_scene_say(s: &mut OrbState) {
    s.start_say("open Safari");
}

/// Named orb snapshot states (`--scene`).
pub const ORB_SCENES: &[(&str, fn(&mut OrbState))] = &[
    ("ready", |s| s.panel.ready=true),
    ("working", |s| { s.panel.chat.visible=true; s.panel.chat.doing="Finding the recipe".into(); }),
    ("asking", |s| s.panel.question=Some((0,"Send this to Anna?".into()))),
    ("done", |s| { s.panel.chat.visible=true; s.panel.chat.wingman="Saved.".into(); }),
    ("asleep", orb_scene_asleep),
    ("listening", orb_scene_listening),
    ("thinking", orb_scene_thinking),
    ("acting", orb_scene_acting),
    ("speaking", orb_scene_speaking),
    ("error", orb_scene_error),
    ("approval", orb_scene_approval),
    ("say", orb_scene_say),
];

// MARK: runtime hooks

fn orb_setup(s: &mut OrbState, waker: rune::Waker) {
    crate::runtime::setup(waker);
    let _ = s;
}

fn orb_poll(s: &mut OrbState, t: f64, _tx: &mut rune::Tx) -> bool {
    let dt = (t - s.last_t).clamp(0.0, 0.25);
    s.last_t = t;
    open_wanted_menu();
    if let Some(snap) = crate::runtime::snapshot() {
        let changed = s.apply_snapshot(&snap, dt, t);
        #[cfg(target_os = "macos")]
        {
            let typing = s.panel.ready && _tx.text_focused();
            if s.panel.typing != Some(typing)
                && let Some((handle, ..)) = PANEL.lock().unwrap().as_ref()
                && let Some(number) = handle.window_number()
            {
                wingman_hands::mac::capsule_keys(number, typing);
                s.panel.typing = Some(typing);
            }
        }
        let (w,h) = crate::ui::chat::size(s);
        let frame = (w,h,s.panel.side);
        if s.panel.frame != Some(frame) {
            s.panel.frame = Some(frame);
            if let Some((handle,left,top,width)) = PANEL.lock().unwrap().as_ref() {
                let x = match s.panel.side { -1 => 10., 1 => width-w-10., _ => (width-w)/2. };
                handle.set_outer_frame(((left+x) as f64,*top as f64),(w,h));
            }
            return true;
        }
        return changed;
    }
    s.advance(dt, t)
}

// MARK: specs

pub static ANNOTATION_WAKE: Mutex<Option<rune::Waker>> = Mutex::new(None);
static PANEL: Mutex<Option<(WindowHandle,f32,f32,f32)>> = Mutex::new(None);
pub fn orb_spec(display: &Display) -> WindowSpec<OrbState> {
    let scale = if display.scale > 0.0 { display.scale } else { 1.0 };
    let px = (ORB_POINTS * scale).round().max(1.0) as u32;
    let ((wx, wy), (ww, _wh)) = display.work_area();
    let margin = (ORB_MARGIN * scale).round() as i32;
    let x = wx + (ww as i32 - px as i32)/2;
    let y = wy + margin;

    let app = AppSpec::<OrbState> {
        scenes: ORB_SCENES,
        min_size: Some((0.0, 0.0)),
        setup: Some(orb_setup),
        poll: Some(orb_poll),
        ..AppSpec::new(
            "Wingman",
            if crate::runtime::is_headless() { (368.,48.) } else { (48.,48.) },
            OrbState::new,
            crate::orb::view,
        )
    };
    let options = WindowOptions::overlay(display)
        .macos(|m| m.nonactivating_panel(true))
        .click_through(false)
        .physical_size((px, px))
        .position((x, y))
        .resizable(true)
        .min_size((0.0, 0.0));
    WindowSpec::new("orb", app).options(options).on_created(move |handle| {
        *PANEL.lock().unwrap() = Some((handle,wx as f32/scale as f32,y as f32/scale as f32,ww as f32/scale as f32));
    })
}

/// Fullscreen annotation overlay, click-through so the desktop below keeps receiving input.
pub fn annotations_spec(display: &Display) -> WindowSpec<AnnotationsState> {
    let scale = if display.scale > 0.0 { display.scale } else { 1.0 };
    let logical = (
        (display.size.0 as f64 / scale) as f32,
        (display.size.1 as f64 / scale) as f32,
    );
    let app = AppSpec::<AnnotationsState> {
        #[cfg(target_os="macos")]
        setup: Some(|_,wake| *ANNOTATION_WAKE.lock().unwrap()=Some(wake)),
        #[cfg(target_os="macos")]
        poll: Some(|s,_,_| {
            let click=wingman_hands::mac::recent_click();
            let changed=click!=s.click;
            s.click=click;
            changed
        }),
        scenes: &[("demo", |s| *s = AnnotationsState::demo())],
        min_size: Some((0.0, 0.0)),
        ..AppSpec::new(
            "Wingman annotations",
            logical,
            AnnotationsState::default,
            crate::ui::annotations::view,
        )
    };
    WindowSpec::new("annotations", app).options(WindowOptions::overlay(display))
}

/// Open settings at launch? Yes until every permission and the speech model are in place.
fn menu_at_launch() -> bool {
    cli().menu || cli().setup || !crate::ui::setup::live_all_ready()
}

/// Settings window. Created only when it is opened: a hidden Rune window that polls keeps a full
/// CPU core busy (measured 15 Dec 2026, rev e816bf7).
pub fn menu_spec() -> WindowSpec<MenuState> {
    let options = WindowOptions::default()
        .resizable(false)
        .min_size((640.0, 460.0));
    WindowSpec::new("menu", crate::ui::menu::app_spec())
        .options(options)
        .on_created(|handle| {
            let mut slot = menu_slot().lock().unwrap_or_else(|e| e.into_inner());
            *slot = Some(handle);
        })
}

/// All windows for the process. Order matters: the orb is first so a plain
/// `--snap out.png` renders it.
pub fn windows(displays: &[Display]) -> Vec<AnyWindowSpec> {
    let primary = displays
        .iter()
        .find(|d| d.primary)
        .or_else(|| displays.first());
    let mut out: Vec<AnyWindowSpec> = Vec::new();
    if let Some(d) = primary {
        out.push(orb_spec(d).into());
        out.push(annotations_spec(d).into());

    }
    // Headless tooling picks windows by name, so it always gets all of them.
    if menu_at_launch() || crate::runtime::is_headless() {
        out.push(menu_spec().into());
    }
    out
}

/// Initial tab for the menu window when `--setup` was passed.
pub fn initial_tab() -> Tab {
    if cli().setup {
        Tab::Setup
    } else {
        Tab::General
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_host_flags_and_passes_rune_args_through() {
        let raw = vec![
            "--say".to_string(),
            "open Safari".to_string(),
            "--snap".to_string(),
            "out.png".to_string(),
            "--scene".to_string(),
            "listening".to_string(),
            "--menu".to_string(),
        ];
        let (cli, rest) = parse_cli(raw);
        assert_eq!(cli.say.as_deref(), Some("open Safari"));
        assert!(cli.menu && !cli.setup);
        assert_eq!(rest, vec!["--snap", "out.png", "--scene", "listening"]);

        let (cli, rest) = parse_cli(vec!["--say=hello".to_string(), "--setup".to_string()]);
        assert_eq!(cli.say.as_deref(), Some("hello"));
        assert!(cli.setup && cli.menu);
        assert!(rest.is_empty());

        let (cli, rest) = parse_cli(vec!["--snap".to_string(), "orb.png".to_string()]);
        assert_eq!(cli, Cli::default());
        assert_eq!(rest, vec!["--snap", "orb.png"]);
    }

    #[test]
    fn orb_window_is_small_top_center_and_tappable() {
        let display = Display {
            id: None,
            name: Some("virtual".into()),
            position: (0, 0),
            size: (1920, 1080),
            scale: 2.0,
            primary: true,
        };
        let spec = orb_spec(&display);
        assert_eq!(spec.key, "orb");
        assert!(spec.options.transparent, "transparent");
        assert!(spec.options.borderless, "borderless");
        assert!(spec.options.always_on_top, "always on top");
        assert!(!spec.options.click_through, "orb must be tappable");
        assert_eq!(spec.options.physical_size, Some((96,96)));
        let ((wx, wy), (ww, _)) = display.work_area();
        assert_eq!(spec.options.position, Some((wx+(ww as i32-96)/2,wy+20)));
        let names: Vec<&str> = ORB_SCENES.iter().map(|(n, _)| *n).collect();
        for want in [
            "asleep",
            "listening",
            "thinking",
            "acting",
            "speaking",
            "error",
            "approval",
            "say",
        ] {
            assert!(names.contains(&want), "scene {want} registered");
        }
    }

    #[test]
    fn annotations_window_is_fullscreen_click_through_overlay() {
        let display = Display {
            id: None,
            name: Some("virtual".into()),
            position: (0, 0),
            size: (1920, 1080),
            scale: 2.0,
            primary: true,
        };
        let spec = annotations_spec(&display);
        assert_eq!(spec.key, "annotations");
        assert!(spec.options.transparent && spec.options.borderless && spec.options.always_on_top);
        assert!(spec.options.click_through, "annotations are click-through");
        assert_eq!(spec.options.physical_size, Some((1920, 1080)), "full display");
        assert_eq!(spec.options.position, Some((0, 0)));
    }

    #[test]
    fn windows_put_orb_first_then_annotations_and_menu() {
        let display = Display {
            id: None,
            name: Some("virtual".into()),
            position: (0, 0),
            size: (1920, 1080),
            scale: 2.0,
            primary: true,
        };
        let list = windows(std::slice::from_ref(&display));
        let keys: Vec<String> = list.iter().map(|w| w.key().to_string()).collect();
        assert_eq!(keys, vec!["orb", "annotations", "menu"]);
    }

    #[test]
    fn menu_window_starts_hidden_without_flags() {
        let spec = menu_spec();
        assert_eq!(spec.key, "menu");
        // Hidden at launch unless an OS permission is still missing (then Setup opens itself).
        let ready = crate::ui::setup::live_all_ready();
        assert_eq!(spec.options.visible, !ready, "menu window shows only when setup is needed");
        assert!(!spec.options.click_through);
    }
}
