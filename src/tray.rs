//! Menu bar item: the always-there way to stop or quit Wingman.
//!
//! Holds the basic settings; the full set lives in the settings window.
//! Stop interrupts whatever Wingman is doing (speech, Pi turn, mouse/keyboard).
//! Settings… opens the status/settings window. Quit Wingman exits the app.

use std::sync::{Mutex, OnceLock};

use wingman_core::config::WingmanConfig;
use wingman_core::safety::FreedomLevel;

use crate::ui::menu::{FreedomExt, GEMINI_VOICES, THINKING_LEVELS, capitalize, update_config};
use rune::{Tray, TrayEvent, TrayIcon, TrayItem, TraySpec};

const APP_ID: &str = "com.mrigashira.wingman";

fn slot() -> &'static Mutex<Option<Tray>> {
    static SLOT: OnceLock<Mutex<Option<Tray>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Install once (windowed runs only). Safe to call repeatedly.
pub fn install() {
    let mut g = slot().lock().unwrap_or_else(|e| e.into_inner());
    if g.is_some() {
        return;
    }
    let spec = TraySpec::new(APP_ID, "Wingman", icon())
        .tooltip("Wingman")
        .menu(menu());
    match Tray::new(spec, |event: TrayEvent| {
        if let TrayEvent::Menu(id) = event {
            pick(&id);
        }
    }) {
        Ok(t) => *g = Some(t),
        Err(e) => crate::runtime::dlog(format!("menu bar item unavailable: {e}")),
    }
}

/// Redraw the checkmarks after a setting or the listening state changed.
pub fn refresh() {
    if let Some(t) = slot().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        t.set_menu(menu());
    }
}

fn pick(id: &str) {
    match id {
        "stop" => crate::runtime::stop(),
        "hands-free" => update_config(|c| c.hands_free = !c.hands_free),
        "settings" => {
            crate::window::want_menu();
        }
        "quit" => quit(),
        "speak" => update_config(|c| c.speak_replies = !c.speak_replies),
        _ => {
            if let Some(v) = id.strip_prefix("voice:") {
                update_config(|c| c.gemini_voice = v.to_string());
            } else if let Some(i) = id.strip_prefix("freedom:").and_then(|i| i.parse::<usize>().ok()) {
                update_config(|c| c.freedom = LEVELS[i.min(LEVELS.len() - 1)]);
            } else if let Some(l) = id.strip_prefix("thinking:") {
                update_config(|c| c.thinking = l.to_string());
            }
        }
    }
    refresh();
}

const LEVELS: [FreedomLevel; 3] = [FreedomLevel::AskAll, FreedomLevel::AskRisky, FreedomLevel::Full];

fn menu() -> Vec<TrayItem> {
    let cfg = WingmanConfig::load();
    let voices = GEMINI_VOICES.map(|v| TrayItem::check(format!("voice:{v}"), v, cfg.effective_gemini_voice() == v));
    let freedom = LEVELS.iter().enumerate().map(|(i, l)| {
        TrayItem::check(format!("freedom:{i}"), l.plain_name(), cfg.freedom == *l)
    });
    let thinking = THINKING_LEVELS.map(|l| TrayItem::check(format!("thinking:{l}"), capitalize(l), cfg.thinking == l));
    vec![
        TrayItem::action("stop", "Stop  (Esc twice)"),
        TrayItem::check("hands-free", "Hands-Free Listening", cfg.hands_free),
        TrayItem::check("speak", "Speak Replies", cfg.speak_replies),
        TrayItem::Separator,
        TrayItem::submenu("Voice", voices),
        TrayItem::submenu("Thinking", thinking),
        TrayItem::submenu("When to Ask First", freedom),
        TrayItem::Separator,
        TrayItem::action("settings", "Settings…"),
        TrayItem::action("quit", "Quit Wingman"),
    ]
}

/// Stop everything, then exit. The Pi child exits when its stdin closes with us.
pub fn quit() {
    crate::runtime::stop();
    std::process::exit(0);
}

/// Template glyph (macOS tints it for light/dark menu bars): a ring with a filled core.
fn icon() -> TrayIcon {
    const S: u32 = 36;
    let c = (S as f32 - 1.0) / 2.0;
    let mut px = vec![0u8; (S * S * 4) as usize];
    for y in 0..S {
        for x in 0..S {
            let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2)).sqrt();
            // ring 13..16 px, core radius 6
            let ring = 1.0 - ((d - 14.5).abs() - 1.5).clamp(0.0, 1.0);
            let core = (6.5 - d).clamp(0.0, 1.0);
            let a = ring.max(core);
            let i = ((y * S + x) * 4) as usize;
            px[i + 3] = (a * 255.0) as u8;
        }
    }
    TrayIcon::rgba(S, S, px).point_size(18.0, 18.0).template(true)
}
