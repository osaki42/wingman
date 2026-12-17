//! Linux hands for Hyprland/Wayland.
//!
//! Hyprland/Wayland backend:
//! - Windows/apps and focus via `hyprctl -j`.
//! - AT-SPI accessibility tree when available, screenshot fallback when not.
//! - Mouse/click/scroll/drag via wlroots virtual pointer (`zwlr_virtual_pointer_v1`).
//! - Text typing via `wtype`; key shortcuts via `ydotool` (needs `ydotoold` + `/dev/uinput`).
//! - Screenshots via `grim`.
//! - Same approval, halt, secure-field refusal and focus-guard pipeline as macOS.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::linux_atspi;
use crate::{ApprovalRequest, Approver, Hands, UiState, VERSION};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_pointer, wl_registry,
        wl_seat::{self, WlSeat},
    },
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};
use wingman_core::contract::{
    ActResult, AppInfo, Element, ErrorCode, FocusContext, ImageData, Screen, SeeResult, Status,
    Step, StepResult, WingError,
};
use wingman_core::safety::{self, FreedomLevel};

const HYPRLAND_MISSING: &str =
    "Linux hands currently need Hyprland/Wayland (hyprctl was not found).";
const HALTED: &str = "Wingman is stopped. The user has to resume it.";

// ---------------------------------------------------------------------------
// LinuxHands
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct StoredSnap {
    pid: i32,
    wx: i32,
    wy: i32,
    app: String,
    window: String,
    elements: Vec<Element>,
    focused: Option<Element>,
    default_button: Option<Element>,
}

pub struct LinuxHands {
    halted: Arc<AtomicBool>,
    injecting: Arc<AtomicBool>,
    freedom: Mutex<FreedomLevel>,
    approver: Option<Approver>,
    /// The app this request is working in. Input only goes there.
    target: Mutex<Option<String>>,
    /// Answers that hold for the rest of the current request, by reason.
    answered: Mutex<HashMap<String, bool>>,
    /// Latest accessible snapshot for refs, focused element and default button.
    latest: Mutex<Option<StoredSnap>>,
    ui: Arc<UiState>,
}

impl Default for LinuxHands {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxHands {
    /// No approval UI attached: risky steps are denied until an approver is set.
    pub fn new() -> Self {
        Self {
            halted: Arc::new(AtomicBool::new(false)),
            injecting: Arc::new(AtomicBool::new(false)),
            freedom: Mutex::new(FreedomLevel::default()),
            approver: None,
            target: Mutex::default(),
            answered: Mutex::default(),
            latest: Mutex::new(None),
            ui: Arc::new(UiState::default()),
        }
    }

    pub fn with_approver(mut self, approver: Approver) -> Self {
        self.approver = Some(approver);
        self
    }

    pub fn with_freedom(self, level: FreedomLevel) -> Self {
        self.set_freedom(level);
        self
    }

    pub fn set_freedom(&self, level: FreedomLevel) {
        *self.freedom.lock().unwrap_or_else(|e| e.into_inner()) = level;
    }

    pub fn ui_state(&self) -> Arc<UiState> {
        self.ui.clone()
    }

    pub fn note_text(&self) -> Option<String> {
        self.ui.note_text()
    }

    pub fn draw_items(&self) -> Vec<serde_json::Value> {
        self.ui.draw_items()
    }

    fn freedom(&self) -> FreedomLevel {
        *self.freedom.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_halted(&self) -> bool {
        self.halted.load(Ordering::SeqCst)
    }

    fn check_halt(&self) -> Result<(), WingError> {
        if self.is_halted() {
            Err(WingError::new(ErrorCode::Halted, HALTED))
        } else {
            Ok(())
        }
    }

    fn sleep_checked(&self, secs: f64) -> Result<(), WingError> {
        let mut left = secs.max(0.0);
        while left > 0.0 {
            self.check_halt()?;
            let slice = left.min(0.025);
            thread::sleep(Duration::from_secs_f64(slice));
            left -= slice;
        }
        self.check_halt()
    }

    fn set_target(&self, app: &str) {
        if !app.trim().is_empty() {
            *self.target.lock().unwrap_or_else(|e| e.into_inner()) = Some(app.to_string());
        }
    }

    fn target(&self) -> Option<String> {
        self.target
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn target_in_front(&self, target: &str) -> Result<(), String> {
        let active = active_window().ok();
        match active.as_ref().and_then(app_name_of) {
            Some(name) if same_app(target, &name) => Ok(()),
            Some(name) => Err(name),
            None => Err("no active window".into()),
        }
    }

    /// Mouse and keyboard input land in whatever is in front. Refuse unless that is the app
    /// being worked in. Waits briefly for an app that is still opening.
    fn require_front(&self) -> Result<(), WingError> {
        let Some(target) = self.target() else {
            return Err(bad_request(
                "Look at the screen or open the app first, so it's clear where this goes.",
            ));
        };
        let mut front = String::new();
        for _ in 0..8 {
            match self.target_in_front(&target) {
                Ok(()) => return Ok(()),
                Err(f) => front = f,
            }
            self.sleep_checked(0.2)?;
        }
        Err(WingError::new(
            ErrorCode::Failed,
            format!(
                "{front} is in front, not {target}, so nothing was typed or clicked. The user may be working in {front}. \
                 Don't take over: use a command or skill that works in the background, or tell them you need {target} in front."
            ),
        ))
    }

    fn focus_context(&self) -> FocusContext {
        let Some(active) = active_window().ok() else {
            return FocusContext::default();
        };
        let app = app_name_of(&active).unwrap_or_default();
        let window_title = str_field(&active, "title").unwrap_or_default();
        let mut c = FocusContext {
            app: app.clone(),
            bundle_id: app,
            window_title,
            ..Default::default()
        };
        if let Ok(guard) = self.latest.lock()
            && let Some(snap) = guard.as_ref()
            && (same_app(&snap.app, &c.app) || same_app(&snap.window, &c.window_title))
        {
            c.focused = snap.focused.clone();
            c.default_button_label = snap
                .default_button
                .as_ref()
                .map(|e| e.label.clone())
                .filter(|s| !s.is_empty());
        }
        c
    }

    fn snapshot_result(&self, app: Option<&str>, screenshot: bool) -> Result<SeeResult, WingError> {
        let active = active_window().unwrap_or(serde_json::Value::Null);
        let mut snap_app = app_name_of(&active).unwrap_or_default();
        let mut window = str_field(&active, "title").unwrap_or_default();
        let mut target_info = active;

        if let Some(wanted) = app.map(str::trim).filter(|s| !s.is_empty()) {
            let clients = hypr_clients()?;
            let found = clients.iter().find(|c| {
                app_name_of(c).is_some_and(|name| same_app(wanted, &name))
                    || str_field(c, "title").is_some_and(|t| t.eq_ignore_ascii_case(wanted))
            });
            let Some(found) = found else {
                return Err(WingError::new(
                    ErrorCode::NotFound,
                    format!("No window found for app “{wanted}”."),
                ));
            };
            target_info = found.clone();
            snap_app = app_name_of(found).unwrap_or_else(|| wanted.to_string());
            window = str_field(found, "title").unwrap_or_default();
        }

        if snap_app.is_empty() && window.is_empty() {
            return Err(WingError::new(
                ErrorCode::NotFound,
                "No active window on this Hyprland session.",
            ));
        }

        let pid = target_info.get("pid").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let (wx, wy) = target_info
            .get("at")
            .and_then(|v| v.as_array())
            .and_then(|a| Some((a.first()?.as_i64()?, a.get(1)?.as_i64()?)))
            .unwrap_or((0, 0));
        let mut elements = Vec::new();
        let mut truncated = false;
        let mut focused = None;
        let mut default_button = None;
        if let Ok(snap) = linux_atspi::snapshot_for_app(pid, Some(&snap_app), Some(&window)) {
            // On Wayland, toolkits report AT-SPI extents relative to the toplevel surface.
            // Convert to Hyprland logical screen coordinates using the window's origin.
            let mut snap_elements = snap.elements;
            for e in &mut snap_elements {
                e.x += wx as i32;
                e.y += wy as i32;
            }
            let focused_shifted = snap.focused.map(|mut e| {
                if let Some(found) = snap_elements.iter().find(|x| x.ref_ == e.ref_) {
                    found.clone()
                } else {
                    e.x += wx as i32;
                    e.y += wy as i32;
                    e
                }
            });
            let default_shifted = snap.default_button.map(|mut e| {
                if let Some(found) = snap_elements.iter().find(|x| x.ref_ == e.ref_) {
                    found.clone()
                } else {
                    e.x += wx as i32;
                    e.y += wy as i32;
                    e
                }
            });
            elements = snap_elements;
            truncated = snap.truncated;
            focused = focused_shifted;
            default_button = default_shifted;
        }
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(StoredSnap {
            pid,
            wx: wx as i32,
            wy: wy as i32,
            app: snap_app.clone(),
            window: window.clone(),
            elements: elements.clone(),
            focused: focused.clone(),
            default_button: default_button.clone(),
        });

        let monitor = focused_monitor()?;
        let (_, _, logical_w, logical_h) = monitor_logical_rect(&monitor);
        let screen = Screen {
            w: logical_w,
            h: logical_h,
        };
        let image = if screenshot {
            Some(capture_screenshot(&monitor)?)
        } else {
            None
        };

        Ok(SeeResult {
            app: snap_app,
            window,
            screen,
            elements,
            truncated,
            image,
        })
    }

    /// Looks up a ref in the latest snapshot and re-checks it against AT-SPI.
    fn resolve_ref(&self, ref_: &str) -> Result<Element, WingError> {
        let stored = self
            .latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(st) = stored else {
            return Err(WingError::new(
                ErrorCode::StaleRef,
                format!(
                    "{ref_} isn't in the latest snapshot. Call see again and use the new refs."
                ),
            ));
        };
        let Some(cached) = st.elements.iter().find(|e| e.ref_ == ref_).cloned() else {
            return Err(WingError::new(
                ErrorCode::StaleRef,
                format!(
                    "{ref_} isn't in the latest snapshot. Call see again and use the new refs."
                ),
            ));
        };
        let fresh = linux_atspi::snapshot_for_app(st.pid, Some(&st.app), Some(&st.window)).map_err(|e| {
            WingError::new(
                ErrorCode::StaleRef,
                format!("Couldn't re-check {ref_}: {}. Call see again with a screenshot and use x,y if needed.", e.message),
            )
        })?;
        let matched = fresh
            .elements
            .into_iter()
            .map(|mut e| {
                e.x += st.wx;
                e.y += st.wy;
                e
            })
            .find(|e| {
                e.role == cached.role
                    && e.label == cached.label
                    && (e.x - cached.x).abs() <= 16
                    && (e.y - cached.y).abs() <= 16
                    && (e.w - cached.w).abs() <= 16
                    && (e.h - cached.h).abs() <= 16
            });
        match matched {
            Some(mut el) => {
                el.ref_ = ref_.to_string();
                Ok(el)
            }
            None => Err(WingError::new(
                ErrorCode::StaleRef,
                format!(
                    "{ref_} “{}” has changed or disappeared. Call see again.",
                    cached.label
                ),
            )),
        }
    }

    fn run_step(&self, step: &Step) -> Result<String, WingError> {
        if step.action == "wait" {
            let ms = step.ms.unwrap_or(0).min(5000);
            self.sleep_checked(ms as f64 / 1000.0)?;
            return Ok(format!("waited {ms} ms"));
        }

        let mut element: Option<Element> = None;
        if matches!(step.action.as_str(), "click" | "type" | "scroll")
            && let Some(r) = step.ref_.as_deref().filter(|s| !s.is_empty())
        {
            element = Some(self.resolve_ref(r)?);
        }

        let ctx = self.focus_context();

        // Password fields cannot be detected without AT-SPI yet. Keep the same hook so a
        // future element tree plugs in here; explicit secure refs are still refused.
        if step.action == "type"
            && (safety::refuse_secure_typing(element.as_ref())
                || safety::refuse_secure_typing(ctx.focused.as_ref()))
        {
            return Err(WingError::new(
                ErrorCode::SecureField,
                "That is a password field. Wingman never types into those. Ask the user to type it.",
            ));
        }

        let parsed_key = if step.action == "key" {
            Some(parse_key(step.combo.as_deref().unwrap_or(""))?)
        } else {
            None
        };

        let enters_text = parsed_key.as_ref().is_some_and(|k| {
            let has = |m: &str| k.mods.iter().any(|x| x == m);
            safety::key_enters_text(&k.key, has("ctrl") || has("logo"), has("shift"))
        });
        if (enters_text && safety::refuse_secure_typing(ctx.focused.as_ref()))
            || safety::pastes_into_secure(&step.action, element.as_ref(), ctx.focused.as_ref())
        {
            return Err(WingError::new(
                ErrorCode::SecureField,
                "A password field is focused. Wingman never types or pastes into those.",
            ));
        }

        let assessment = safety::assess(step, element.as_ref(), None, None, &ctx);
        let level = self.freedom();
        if safety::needs_approval(level, step, &assessment) {
            let app = if ctx.app.is_empty() {
                "your desktop".into()
            } else {
                ctx.app.clone()
            };
            let req = ApprovalRequest {
                summary: assessment.summary.clone(),
                app,
            };
            self.check_halt()?;
            if !self.approve(&req) {
                return Err(WingError::new(
                    ErrorCode::Denied,
                    format!(
                        "The user declined: {}. Nothing was done.",
                        assessment.summary
                    ),
                ));
            }
        }
        self.check_halt()?;

        let detail;
        match step.action.as_str() {
            "click" => {
                let right = step.button.as_deref() == Some("right");
                let count = step.count.unwrap_or(1).clamp(1, 3);
                self.require_front()?;
                if let Some(e) = &element {
                    let (x, y) = e.centre();
                    {
                        let _inject = InjectGuard::new(&self.injecting);
                        inject_click(x, y, right, count, &|| self.is_halted())?;
                    }
                    detail = format!(
                        "clicked {} “{}” at {},{}",
                        e.ref_, e.label, x as i64, y as i64
                    );
                } else {
                    let (Some(x), Some(y)) = (step.x, step.y) else {
                        return Err(bad_request("click needs \"ref\" or \"x\" and \"y\"."));
                    };
                    {
                        let _inject = InjectGuard::new(&self.injecting);
                        inject_click(x, y, right, count, &|| self.is_halted())?;
                    }
                    detail = format!("clicked at {},{}", x as i64, y as i64);
                }
            }
            "type" => {
                let text = step.text.as_deref().unwrap_or("");
                self.require_front()?;
                {
                    let _inject = InjectGuard::new(&self.injecting);
                    let target = self.target().unwrap_or_default();
                    let stop = || self.is_halted() || self.target_in_front(&target).is_err();
                    if let Some(e) = &element {
                        let (x, y) = e.centre();
                        inject_click(x, y, false, 1, &stop)?;
                        self.sleep_checked(0.08)?;
                        let focus = self.focus_context();
                        if safety::refuse_secure_typing(focus.focused.as_ref()) {
                            return Err(WingError::new(
                                ErrorCode::SecureField,
                                "Focus landed in a password field. Wingman never types into those.",
                            ));
                        }
                    }
                    inject_type(text, &stop)?;
                }
                detail = format!("typed {} characters", text.chars().count());
            }
            "key" => {
                let combo = parsed_key.expect("parsed above");
                self.require_front()?;
                {
                    let _inject = InjectGuard::new(&self.injecting);
                    inject_key(&combo, &|| self.is_halted())?;
                }
                detail = format!("pressed {}", combo.description());
            }
            "scroll" => {
                let dx = step.dx.unwrap_or(0);
                let dy = step.dy.unwrap_or(0);
                let (px, py) = if let Some(e) = &element {
                    e.centre()
                } else if let (Some(x), Some(y)) = (step.x, step.y) {
                    (x, y)
                } else {
                    let (sx, sy, sw, sh) = focused_monitor_rect()?;
                    (sx + sw / 2.0, sy + sh / 2.0)
                };
                self.require_front()?;
                {
                    let _inject = InjectGuard::new(&self.injecting);
                    inject_scroll(px, py, dx, dy, &|| self.is_halted())?;
                }
                detail = format!("scrolled dx={dx} dy={dy} at {},{}", px as i64, py as i64);
            }
            "drag" => {
                let from = step.from.as_ref().and_then(point_pair);
                let to = step.to.as_ref().and_then(point_pair);
                let (Some(from), Some(to)) = (from, to) else {
                    return Err(bad_request("\"from\" and \"to\" must be [x, y]."));
                };
                self.require_front()?;
                {
                    let _inject = InjectGuard::new(&self.injecting);
                    let target = self.target().unwrap_or_default();
                    let stop = || self.is_halted() || self.target_in_front(&target).is_err();
                    inject_drag(from, to, &stop)?;
                }
                detail = format!(
                    "dragged {},{} to {},{}",
                    from.0 as i64, from.1 as i64, to.0 as i64, to.1 as i64
                );
            }
            "open" => {
                if let Some(app) = step.app.as_deref().filter(|s| !s.is_empty()) {
                    let before = self.focus_context().app;
                    let resolved = open_app(app)?;
                    let mut launched = String::new();
                    for _ in 0..10 {
                        self.sleep_checked(0.2)?;
                        let active = self.focus_context().app;
                        if !active.is_empty() && !same_app(&active, &before) {
                            launched = active;
                            break;
                        }
                    }
                    if launched.is_empty() {
                        let active = self.focus_context().app;
                        launched = if active.is_empty() {
                            resolved.clone()
                        } else {
                            active
                        };
                    }
                    self.set_target(&launched);
                    detail = format!("opened {resolved}");
                    return Ok(detail);
                }
                let url = step.url.as_deref().unwrap_or("");
                open_url(url)?;
                detail = format!("opened {url}");
                self.sleep_checked(0.6)?;
                self.set_target(&self.focus_context().app);
                return Ok(detail);
            }
            other => return Err(bad_request(format!("Unknown step “{other}”."))),
        }
        self.sleep_checked(0.12)?;
        Ok(detail)
    }
}

fn bad_request(msg: impl Into<String>) -> WingError {
    WingError::new(ErrorCode::BadRequest, msg)
}

fn normalize_app_name(s: &str) -> String {
    let lower = s.trim().to_lowercase();
    let lower = lower.strip_suffix(".desktop").unwrap_or(&lower);
    lower
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn same_app(a: &str, b: &str) -> bool {
    let a = normalize_app_name(a);
    let b = normalize_app_name(b);
    !a.is_empty()
        && !b.is_empty()
        && (a == b || a.ends_with(&format!(" {b}")) || b.ends_with(&format!(" {a}")))
}

fn point_pair(v: &serde_json::Value) -> Option<(f64, f64)> {
    let a = v.as_array()?;
    if a.len() != 2 {
        return None;
    }
    Some((a[0].as_f64()?, a[1].as_f64()?))
}

struct InjectGuard<'a>(&'a AtomicBool);
impl<'a> InjectGuard<'a> {
    fn new(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::SeqCst);
        Self(flag)
    }
}
impl Drop for InjectGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Hands for LinuxHands {
    fn status(&self) -> Result<Status, WingError> {
        let accessibility = self
            .latest
            .lock()
            .map(|g| g.as_ref().is_some_and(|s| !s.elements.is_empty()))
            .unwrap_or(false);
        Ok(Status {
            version: VERSION.into(),
            accessibility,
            screen_recording: tool_exists("grim") && env_wayland(),
            halted: self.is_halted(),
            freedom: match self.freedom() {
                FreedomLevel::AskAll => "askAll",
                FreedomLevel::AskRisky => "askRisky",
                FreedomLevel::Full => "full",
            }
            .into(),
        })
    }

    fn apps(&self) -> Result<Vec<AppInfo>, WingError> {
        let active = active_window().ok();
        let active_name = active.as_ref().and_then(app_name_of);
        let clients = hypr_clients()?;
        let mut seen: HashMap<String, AppInfo> = HashMap::new();
        for c in clients {
            let name = app_name_of(&c).unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            let key = name.to_lowercase();
            let is_active = active_name.as_deref().is_some_and(|a| same_app(a, &name));
            let entry = seen.entry(key).or_insert(AppInfo {
                name: name.clone(),
                bundle_id: name,
                active: false,
            });
            entry.active |= is_active;
        }
        let mut apps: Vec<AppInfo> = seen.into_values().collect();
        apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        Ok(apps)
    }

    fn see(&self, app: Option<&str>, screenshot: bool) -> Result<SeeResult, WingError> {
        let r = self.snapshot_result(app, screenshot)?;
        self.set_target(&r.app);
        Ok(r)
    }

    fn act(
        &self,
        steps: Vec<Step>,
        see_after: bool,
        screenshot: bool,
    ) -> Result<ActResult, WingError> {
        if self.is_halted() {
            return Err(WingError::new(
                ErrorCode::Halted,
                "Wingman is stopped. The user has to resume it.",
            ));
        }
        let mut results: Vec<StepResult> = Vec::new();
        let mut done = 0usize;
        for step in &steps {
            if self.is_halted() {
                return Err(WingError::new(
                    ErrorCode::Halted,
                    format!("Stopped before step {}.", done + 1),
                ));
            }
            match self.run_step(step) {
                Ok(detail) => {
                    results.push(StepResult { ok: true, detail });
                    done += 1;
                }
                Err(e) => {
                    return Err(WingError::new(
                        e.code,
                        format!("Step {} failed ({} done): {}", done + 1, done, e.message),
                    ));
                }
            }
        }
        let after = if see_after || screenshot {
            self.snapshot_result(None, screenshot).ok()
        } else {
            None
        };
        Ok(ActResult {
            done,
            steps: results,
            after,
        })
    }

    fn note(&self, text: Option<String>) -> Result<(), WingError> {
        self.ui.set_note(text);
        Ok(())
    }

    fn draw(&self, items: Vec<serde_json::Value>) -> Result<(), WingError> {
        self.ui.set_draw(items);
        Ok(())
    }

    fn halt(&self) {
        self.halted.store(true, Ordering::SeqCst);
    }

    fn resume(&self) {
        self.halted.store(false, Ordering::SeqCst);
    }

    fn injecting(&self) -> bool {
        self.injecting.load(Ordering::SeqCst)
    }

    fn new_request(&self) {
        self.answered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        *self.target.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn check_tool(&self, c: &safety::ToolCheck) -> Result<(), WingError> {
        self.check_halt()?;
        let risk = safety::command_risk(c);
        let ask = match self.freedom() {
            FreedomLevel::AskAll => c.tool != "read" || risk.is_some(),
            FreedomLevel::AskRisky => risk.is_some(),
            FreedomLevel::Full => false,
        };
        if !ask {
            return Ok(());
        }
        let what = if c.tool == "bash" {
            "run a command"
        } else {
            "use a file"
        };
        let summary = match &risk {
            Some(r) => format!("{what} that {r}"),
            None => what.to_string(),
        };
        let once = risk.as_deref().filter(|r| {
            safety::asked_once_per_request(r) && self.freedom() == FreedomLevel::AskRisky
        });
        let earlier = once.and_then(|r| {
            self.answered
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(r)
                .copied()
        });
        let yes = earlier.unwrap_or_else(|| {
            self.approve(&ApprovalRequest {
                summary: summary.clone(),
                app: String::new(),
            })
        });
        if let Some(r) = once {
            self.answered
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(r.to_string(), yes);
        }
        if !yes {
            return Err(WingError::new(
                ErrorCode::Denied,
                format!(
                    "The user declined to {summary}. Nothing was done. Don't try another way round."
                ),
            ));
        }
        self.check_halt()
    }

    fn approve(&self, req: &ApprovalRequest) -> bool {
        match &self.approver {
            Some(f) => f(req),
            None => false,
        }
    }

    fn set_freedom(&self, level: FreedomLevel) {
        LinuxHands::set_freedom(self, level);
    }
}

// ---------------------------------------------------------------------------
// Hyprland / tool helpers
// ---------------------------------------------------------------------------

fn tool_exists(name: &str) -> bool {
    if name.contains('/') {
        return Path::new(name).is_file();
    }
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| {
            let p = dir.join(name);
            p.is_file()
                && (p
                    .metadata()
                    .map(|m| m.permissions().mode() & 0o111 != 0)
                    .unwrap_or(false))
        })
    })
}

fn env_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

fn run_command(cmd: &str, args: &[&str], context: &str) -> Result<Vec<u8>, WingError> {
    run_command_with_input(cmd, args, context, None, COMMAND_TIMEOUT)
}

fn read_pipe(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    if let Some(mut pipe) = pipe {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
    } else {
        let _ = tx.send(Vec::new());
    }
    rx
}

fn receive_pipe(rx: &mpsc::Receiver<Vec<u8>>, deadline: Instant) -> Vec<u8> {
    let wait = deadline.saturating_duration_since(Instant::now());
    rx.recv_timeout(wait).unwrap_or_default()
}

fn run_command_with_input(
    cmd: &str,
    args: &[&str],
    context: &str,
    input: Option<&[u8]>,
    timeout: Duration,
) -> Result<Vec<u8>, WingError> {
    let mut command = Command::new(cmd);
    command
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| {
        WingError::new(
            ErrorCode::Failed,
            format!("{context}: couldn't run {cmd}: {e}"),
        )
    })?;

    if let Some(data) = input {
        if let Some(mut stdin) = child.stdin.take()
            && let Err(e) = stdin.write_all(data)
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(WingError::new(
                ErrorCode::Failed,
                format!("{context}: couldn't write to {cmd}: {e}"),
            ));
        }
        // Drop stdin so the child sees EOF.
    }

    let stdout_rx = read_pipe(child.stdout.take());
    let stderr_rx = read_pipe(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(WingError::new(
                    ErrorCode::Failed,
                    format!(
                        "{context}: {cmd} timed out after {}s",
                        timeout.as_secs_f64()
                    ),
                ));
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(WingError::new(
                    ErrorCode::Failed,
                    format!("{context}: couldn't wait for {cmd}: {e}"),
                ));
            }
        }
    };

    // A launched app may inherit the pipes and keep them open. Give readers a short grace
    // period after the direct child exits instead of waiting forever on EOF.
    let read_deadline = Instant::now() + Duration::from_secs(1);
    let stdout = receive_pipe(&stdout_rx, read_deadline);
    let stderr = receive_pipe(&stderr_rx, read_deadline);
    if !status.success() {
        let err = String::from_utf8_lossy(&stderr);
        let msg = err.trim();
        return Err(WingError::new(
            ErrorCode::Failed,
            if msg.is_empty() {
                format!("{context}: {cmd} exited with {status}")
            } else {
                format!("{context}: {msg}")
            },
        ));
    }
    Ok(stdout)
}

fn hypr_json(args: &[&str]) -> Result<serde_json::Value, WingError> {
    if !tool_exists("hyprctl") {
        return Err(WingError::new(ErrorCode::NoPermission, HYPRLAND_MISSING));
    }
    let mut argv = vec!["-j"];
    argv.extend_from_slice(args);
    let out = run_command("hyprctl", &argv, "Hyprland IPC")?;
    serde_json::from_slice(&out).map_err(|e| {
        WingError::new(
            ErrorCode::Failed,
            format!("Hyprland IPC returned invalid JSON: {e}"),
        )
    })
}

fn active_window() -> Result<serde_json::Value, WingError> {
    let v = hypr_json(&["activewindow"])?;
    if v.get("address").is_none() || v.get("address").and_then(|a| a.as_str()) == Some("") {
        return Err(WingError::new(
            ErrorCode::NotFound,
            "No active window on this Hyprland session.",
        ));
    }
    Ok(v)
}

fn hypr_clients() -> Result<Vec<serde_json::Value>, WingError> {
    let v = hypr_json(&["clients"])?;
    let arr = v.as_array().ok_or_else(|| {
        WingError::new(
            ErrorCode::Failed,
            "Hyprland clients output wasn't a JSON array.",
        )
    })?;
    Ok(arr
        .iter()
        .filter(|c| c.get("mapped").and_then(|m| m.as_bool()) != Some(false))
        .filter(|c| c.get("hidden").and_then(|m| m.as_bool()) != Some(true))
        .cloned()
        .collect())
}

fn str_field(v: &serde_json::Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(|s| s.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn app_name_of(v: &serde_json::Value) -> Option<String> {
    str_field(v, "class")
        .or_else(|| str_field(v, "initialClass"))
        .or_else(|| str_field(v, "title"))
}

fn focused_monitor() -> Result<serde_json::Value, WingError> {
    let v = hypr_json(&["monitors"])?;
    let arr = v.as_array().ok_or_else(|| {
        WingError::new(
            ErrorCode::Failed,
            "Hyprland monitors output wasn't a JSON array.",
        )
    })?;
    arr.iter()
        .find(|m| m.get("focused").and_then(|f| f.as_bool()) == Some(true))
        .or_else(|| arr.first())
        .cloned()
        .ok_or_else(|| WingError::new(ErrorCode::Failed, "No Hyprland monitor found."))
}

fn capture_screenshot(monitor: &serde_json::Value) -> Result<ImageData, WingError> {
    if !tool_exists("grim") {
        return Err(WingError::new(
            ErrorCode::NoPermission,
            "grim is missing, so no screenshot. Install grim (Wayland screenshot tool).",
        ));
    }
    let name = str_field(monitor, "name")
        .ok_or_else(|| WingError::new(ErrorCode::Failed, "Hyprland monitor has no name."))?;
    let bytes = run_command("grim", &["-o", &name, "-t", "png", "-"], "screen capture")?;
    let (w, h) = png_size(&bytes)
        .ok_or_else(|| WingError::new(ErrorCode::Failed, "grim returned data that isn't a PNG."))?;
    let (lx, ly, _, _) = monitor_logical_rect(monitor);
    // `w`/`h` are the actual PNG dimensions, while `x`/`y` are the monitor's logical
    // Hyprland layout origin (the same coordinate space as click/scroll coordinates).
    // Multi-output screenshots currently capture only the focused monitor; binding
    // wlr-screencopy output v2 for per-output buffers is out of scope here.
    Ok(ImageData {
        mime_type: "image/png".into(),
        data: base64_encode(&bytes),
        w,
        h,
        x: lx.round() as i32,
        y: ly.round() as i32,
    })
}

fn png_size(bytes: &[u8]) -> Option<(i32, i32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((w as i32, h as i32))
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

// Hyprland supports wlroots' virtual pointer protocol. Driving a virtual pointer
// avoids ydotool/uinput and gives real pointer motion, buttons and wheel axes.

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

struct VpState;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for VpState {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlSeat, ()> for VpState {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ZwlrVirtualPointerManagerV1, ()> for VpState {
    fn event(
        _: &mut Self,
        _: &ZwlrVirtualPointerManagerV1,
        _: <ZwlrVirtualPointerManagerV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ZwlrVirtualPointerV1, ()> for VpState {
    fn event(
        _: &mut Self,
        _: &ZwlrVirtualPointerV1,
        _: <ZwlrVirtualPointerV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

struct VirtualPointer {
    conn: Connection,
    queue: wayland_client::EventQueue<VpState>,
    state: VpState,
    vptr: ZwlrVirtualPointerV1,
    origin_x: f64,
    origin_y: f64,
    width: u32,
    height: u32,
    started: Instant,
}

impl VirtualPointer {
    fn new(space: &DesktopSpace) -> Result<Self, WingError> {
        let conn = Connection::connect_to_env().map_err(|e| {
            WingError::new(
                ErrorCode::NoPermission,
                format!("Couldn't connect to Wayland for virtual pointer: {e}"),
            )
        })?;
        let (globals, queue) = registry_queue_init::<VpState>(&conn).map_err(|e| {
            WingError::new(
                ErrorCode::Failed,
                format!("Couldn't read Wayland globals: {e}"),
            )
        })?;
        let qh = queue.handle();
        let seat = globals.bind::<WlSeat, _, _>(&qh, 1..=5, ()).map_err(|e| {
            WingError::new(
                ErrorCode::NoPermission,
                format!("No Wayland seat for virtual pointer: {e}"),
            )
        })?;
        let mgr = globals
            .bind::<ZwlrVirtualPointerManagerV1, _, _>(&qh, 1..=2, ())
            .map_err(|e| {
                WingError::new(
                    ErrorCode::NoPermission,
                    format!("Hyprland didn't expose virtual pointer protocol: {e}"),
                )
            })?;
        let vptr = mgr.create_virtual_pointer(Some(&seat), &qh, ());
        let mut vp = Self {
            conn,
            queue,
            state: VpState,
            vptr,
            origin_x: space.min_x,
            origin_y: space.min_y,
            width: space.width.max(1),
            height: space.height.max(1),
            started: Instant::now(),
        };
        vp.roundtrip()?;
        Ok(vp)
    }

    fn roundtrip(&mut self) -> Result<(), WingError> {
        self.conn
            .flush()
            .map_err(|e| WingError::new(ErrorCode::Failed, format!("Wayland flush failed: {e}")))?;
        self.queue.roundtrip(&mut self.state).map_err(|e| {
            WingError::new(ErrorCode::Failed, format!("Wayland roundtrip failed: {e}"))
        })?;
        Ok(())
    }

    fn tick(&self) -> u32 {
        (self.started.elapsed().as_millis() as u32).max(1)
    }

    fn move_to(&mut self, x: f64, y: f64) -> Result<(), WingError> {
        // Input coordinates are Hyprland logical desktop coordinates. The virtual pointer
        // maps motion_absolute into the full layout box, so normalize by its top-left.
        let max_x = self.width.saturating_sub(1);
        let max_y = self.height.saturating_sub(1);
        let px = (x - self.origin_x).round().clamp(0.0, max_x as f64) as u32;
        let py = (y - self.origin_y).round().clamp(0.0, max_y as f64) as u32;
        let t = self.tick();
        self.vptr
            .motion_absolute(t, px, py, self.width, self.height);
        self.vptr.frame();
        self.roundtrip()
    }

    fn button(&mut self, button: u32, pressed: bool) -> Result<(), WingError> {
        let t = self.tick();
        let state = if pressed {
            wl_pointer::ButtonState::Pressed
        } else {
            wl_pointer::ButtonState::Released
        };
        self.vptr.button(t, button, state);
        self.vptr.frame();
        self.roundtrip()
    }

    fn scroll(&mut self, dx: i32, dy: i32) -> Result<(), WingError> {
        // Contract: negative dy scrolls down, negative dx scrolls right.
        // Wayland axis signs are the opposite: positive = down/right.
        let t = self.tick();
        self.vptr.axis_source(wl_pointer::AxisSource::Wheel);
        if dy != 0 {
            self.vptr
                .axis(t, wl_pointer::Axis::VerticalScroll, -(dy as f64) / 30.0);
        }
        if dx != 0 {
            self.vptr
                .axis(t, wl_pointer::Axis::HorizontalScroll, -(dx as f64) / 30.0);
        }
        self.vptr.frame();
        self.roundtrip()
    }
}

fn scale_to_logical(px: f64, scale: f64) -> i32 {
    (px / scale.max(0.1)).round() as i32
}

fn logical_rect_from_parts(
    x: i64,
    y: i64,
    width: i64,
    height: i64,
    scale: f64,
) -> (f64, f64, f64, f64) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale.max(0.1)
    } else {
        1.0
    };
    (
        x as f64,
        y as f64,
        scale_to_logical(width as f64, scale).max(1) as f64,
        scale_to_logical(height as f64, scale).max(1) as f64,
    )
}

fn monitor_logical_rect(monitor: &serde_json::Value) -> (f64, f64, i32, i32) {
    let rect = logical_rect_from_parts(
        monitor.get("x").and_then(|v| v.as_i64()).unwrap_or(0),
        monitor.get("y").and_then(|v| v.as_i64()).unwrap_or(0),
        monitor
            .get("width")
            .and_then(|v| v.as_i64())
            .unwrap_or(1366),
        monitor
            .get("height")
            .and_then(|v| v.as_i64())
            .unwrap_or(768),
        monitor.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0),
    );
    (rect.0, rect.1, rect.2 as i32, rect.3 as i32)
}

fn focused_monitor_rect() -> Result<(f64, f64, f64, f64), WingError> {
    let monitor = focused_monitor()?;
    let (x, y, w, h) = monitor_logical_rect(&monitor);
    Ok((x, y, w as f64, h as f64))
}

fn bounding_box(rects: &[(f64, f64, f64, f64)]) -> Option<(f64, f64, f64, f64)> {
    let mut iter = rects
        .iter()
        .copied()
        .filter(|(_, _, w, h)| *w > 0.0 && *h > 0.0);
    let (mut min_x, mut min_y, mut max_x, mut max_y) = {
        let (x, y, w, h) = iter.next()?;
        (x, y, x + w, y + h)
    };
    for (x, y, w, h) in iter {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x + w);
        max_y = max_y.max(y + h);
    }
    Some((
        min_x,
        min_y,
        (max_x - min_x).max(1.0),
        (max_y - min_y).max(1.0),
    ))
}

struct DesktopSpace {
    min_x: f64,
    min_y: f64,
    width: u32,
    height: u32,
}

fn desktop_space() -> Result<DesktopSpace, WingError> {
    let v = hypr_json(&["monitors"])?;
    let arr = v.as_array().ok_or_else(|| {
        WingError::new(
            ErrorCode::Failed,
            "Hyprland monitors output wasn't a JSON array.",
        )
    })?;
    let rects: Vec<_> = arr
        .iter()
        .map(|m| {
            let (x, y, w, h) = monitor_logical_rect(m);
            (x, y, w as f64, h as f64)
        })
        .collect();
    let (min_x, min_y, width, height) = bounding_box(&rects)
        .ok_or_else(|| WingError::new(ErrorCode::Failed, "No Hyprland monitor found."))?;
    // Best effort: motion_absolute is mapped over the bounding box of the monitor
    // layout. Non-rectangular monitor arrangements can still be slightly off; proper
    // per-output mapping would require binding wlr-output-management/xdg-output.
    Ok(DesktopSpace {
        min_x,
        min_y,
        width: width.ceil() as u32,
        height: height.ceil() as u32,
    })
}

fn inject_click(
    x: f64,
    y: f64,
    right: bool,
    count: u32,
    stop: &dyn Fn() -> bool,
) -> Result<(), WingError> {
    if stop() {
        return Err(WingError::new(ErrorCode::Halted, HALTED));
    }
    let space = desktop_space()?;
    let mut vp = VirtualPointer::new(&space)?;
    vp.move_to(x, y)?;
    thread::sleep(Duration::from_millis(60));
    let button = if right { BTN_RIGHT } else { BTN_LEFT };
    for _ in 0..count.max(1) {
        if stop() {
            return Err(WingError::new(ErrorCode::Halted, HALTED));
        }
        vp.button(button, true)?;
        thread::sleep(Duration::from_millis(30));
        if stop() {
            let _ = vp.button(button, false);
            return Err(WingError::new(ErrorCode::Halted, HALTED));
        }
        vp.button(button, false)?;
        thread::sleep(Duration::from_millis(40));
    }
    Ok(())
}

fn inject_drag(from: (f64, f64), to: (f64, f64), stop: &dyn Fn() -> bool) -> Result<(), WingError> {
    if stop() {
        return Err(WingError::new(ErrorCode::Halted, HALTED));
    }
    let space = desktop_space()?;
    let mut vp = VirtualPointer::new(&space)?;
    vp.move_to(from.0, from.1)?;
    thread::sleep(Duration::from_millis(50));
    if stop() {
        return Err(WingError::new(ErrorCode::Halted, HALTED));
    }
    vp.button(BTN_LEFT, true)?;
    thread::sleep(Duration::from_millis(40));
    for i in 1..=8 {
        if stop() {
            let _ = vp.button(BTN_LEFT, false);
            return Err(WingError::new(ErrorCode::Halted, HALTED));
        }
        let t = i as f64 / 8.0;
        vp.move_to(from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t)?;
        thread::sleep(Duration::from_millis(20));
    }
    vp.button(BTN_LEFT, false)?;
    Ok(())
}

fn inject_type(text: &str, stop: &dyn Fn() -> bool) -> Result<(), WingError> {
    if !tool_exists("wtype") {
        return Err(WingError::new(
            ErrorCode::NoPermission,
            "wtype is missing, so keyboard input is unavailable. Install wtype.",
        ));
    }
    if text.is_empty() {
        return Ok(());
    }
    // Chunk so halt/focus loss stops typing instead of dumping the whole string.
    let chars: Vec<char> = text.chars().collect();
    for chunk in chars.chunks(24) {
        if stop() {
            return Err(WingError::new(ErrorCode::Halted, HALTED));
        }
        let s: String = chunk.iter().collect();
        run_command_with_input(
            "wtype",
            &["-"],
            "keyboard input",
            Some(s.as_bytes()),
            COMMAND_TIMEOUT,
        )?;
        thread::sleep(Duration::from_millis(20));
    }
    if stop() {
        return Err(WingError::new(ErrorCode::Halted, HALTED));
    }
    Ok(())
}

fn inject_scroll(
    px: f64,
    py: f64,
    dx: i32,
    dy: i32,
    stop: &dyn Fn() -> bool,
) -> Result<(), WingError> {
    if stop() {
        return Err(WingError::new(ErrorCode::Halted, HALTED));
    }
    let space = desktop_space()?;
    let mut vp = VirtualPointer::new(&space)?;
    vp.move_to(px, py)?;
    thread::sleep(Duration::from_millis(40));
    if stop() {
        return Err(WingError::new(ErrorCode::Halted, HALTED));
    }
    vp.scroll(dx, dy)?;
    if stop() {
        return Err(WingError::new(ErrorCode::Halted, HALTED));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct KeyCombo {
    mods: Vec<String>,
    key: String,
}

impl KeyCombo {
    fn description(&self) -> String {
        if self.mods.is_empty() {
            self.key.clone()
        } else {
            format!("{}+{}", self.mods.join("+"), self.key)
        }
    }
}

fn map_modifier(raw: &str) -> Option<String> {
    match raw.trim().to_lowercase().as_str() {
        "ctrl" | "control" | "cmd" | "command" => Some("ctrl".into()),
        "shift" => Some("shift".into()),
        "alt" | "option" | "opt" => Some("alt".into()),
        "super" | "meta" | "win" | "logo" | "windows" => Some("logo".into()),
        "altgr" => Some("altgr".into()),
        _ => None,
    }
}

fn map_key(raw: &str) -> String {
    let low = raw.trim().to_lowercase();
    match low.as_str() {
        "return" | "enter" => "Return".into(),
        "esc" | "escape" => "Escape".into(),
        "tab" => "Tab".into(),
        "space" | "spacebar" => "space".into(),
        "backspace" | "back" => "BackSpace".into(),
        "delete" | "del" => "Delete".into(),
        "insert" | "ins" => "Insert".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        "pageup" | "pgup" => "Prior".into(),
        "pagedown" | "pgdn" | "pagedn" => "Next".into(),
        "up" | "arrowup" => "Up".into(),
        "down" | "arrowdown" => "Down".into(),
        "left" | "arrowleft" => "Left".into(),
        "right" | "arrowright" => "Right".into(),
        "plus" => "plus".into(),
        "minus" => "minus".into(),
        "comma" => "comma".into(),
        "period" | "dot" => "period".into(),
        "slash" => "slash".into(),
        "semicolon" => "semicolon".into(),
        "apostrophe" | "quote" => "apostrophe".into(),
        "grave" | "backtick" => "grave".into(),
        "bracketleft" => "bracketleft".into(),
        "bracketright" => "bracketright".into(),
        _ if low.starts_with('f')
            && low[1..].chars().all(|c| c.is_ascii_digit())
            && low.len() > 1 =>
        {
            raw.trim().to_uppercase()
        }
        _ => raw.trim().to_string(),
    }
}

fn parse_key(text: &str) -> Result<KeyCombo, WingError> {
    let parts: Vec<&str> = text
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(bad_request("key needs \"combo\", e.g. \"ctrl+s\"."));
    }
    let mut mods = Vec::new();
    let mut key = String::new();
    for part in parts {
        if key.is_empty() {
            if let Some(m) = map_modifier(part) {
                if !mods.contains(&m) {
                    mods.push(m);
                }
                continue;
            }
        }
        if !key.is_empty() {
            return Err(bad_request(format!("Unknown key combo “{text}”.")));
        }
        key = map_key(part);
    }
    if key.is_empty() {
        return Err(bad_request(format!("Key combo “{text}” has no key.")));
    }
    Ok(KeyCombo { mods, key })
}

fn map_modifier_keycode(m: &str) -> Option<u32> {
    match m {
        "ctrl" => Some(29),
        "shift" => Some(42),
        "alt" => Some(56),
        "logo" => Some(125),
        "altgr" => Some(100),
        _ => None,
    }
}

fn keycode_for(raw: &str) -> Option<(u32, bool)> {
    let low = raw.trim().to_lowercase();
    let named = match low.as_str() {
        "return" | "enter" => Some((28, false)),
        "escape" | "esc" => Some((1, false)),
        "tab" => Some((15, false)),
        "space" | "spacebar" => Some((57, false)),
        "backspace" | "back" => Some((14, false)),
        "delete" | "del" => Some((111, false)),
        "insert" | "ins" => Some((110, false)),
        "home" => Some((102, false)),
        "end" => Some((107, false)),
        "pageup" | "pgup" | "prior" => Some((104, false)),
        "pagedown" | "pgdn" | "pagedn" | "next" => Some((109, false)),
        "up" | "arrowup" => Some((103, false)),
        "down" | "arrowdown" => Some((108, false)),
        "left" | "arrowleft" => Some((105, false)),
        "right" | "arrowright" => Some((106, false)),
        "minus" => Some((12, false)),
        "equal" | "equals" => Some((13, false)),
        "plus" => Some((13, true)),
        "comma" => Some((51, false)),
        "period" | "dot" => Some((52, false)),
        "slash" => Some((53, false)),
        "semicolon" => Some((39, false)),
        "apostrophe" | "quote" => Some((40, false)),
        "grave" | "backtick" => Some((41, false)),
        "backslash" => Some((43, false)),
        "bracketleft" => Some((26, false)),
        "bracketright" => Some((27, false)),
        "f1" => Some((59, false)),
        "f2" => Some((60, false)),
        "f3" => Some((61, false)),
        "f4" => Some((62, false)),
        "f5" => Some((63, false)),
        "f6" => Some((64, false)),
        "f7" => Some((65, false)),
        "f8" => Some((66, false)),
        "f9" => Some((67, false)),
        "f10" => Some((68, false)),
        "f11" => Some((87, false)),
        "f12" => Some((88, false)),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    let mut chars = raw.trim().chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let lower = c.to_ascii_lowercase();
    let (code, shift) = match lower {
        'a'..='z' => {
            let code = match lower {
                'a' => 30,
                'b' => 48,
                'c' => 46,
                'd' => 32,
                'e' => 18,
                'f' => 33,
                'g' => 34,
                'h' => 35,
                'i' => 23,
                'j' => 36,
                'k' => 37,
                'l' => 38,
                'm' => 50,
                'n' => 49,
                'o' => 24,
                'p' => 25,
                'q' => 16,
                'r' => 19,
                's' => 31,
                't' => 20,
                'u' => 22,
                'v' => 47,
                'w' => 17,
                'x' => 45,
                'y' => 21,
                'z' => 44,
                _ => return None,
            };
            (code, c.is_ascii_uppercase())
        }
        '1'..='9' => (2 + (lower as u32 - '1' as u32), false),
        '0' => (11, false),
        '-' => (12, false),
        '_' => (12, true),
        '=' => (13, false),
        '+' => (13, true),
        '[' => (26, false),
        '{' => (26, true),
        ']' => (27, false),
        '}' => (27, true),
        ';' => (39, false),
        ':' => (39, true),
        '\'' => (40, false),
        '"' => (40, true),
        '`' => (41, false),
        '~' => (41, true),
        '\\' => (43, false),
        '|' => (43, true),
        ',' => (51, false),
        '<' => (51, true),
        '.' => (52, false),
        '>' => (52, true),
        '/' => (53, false),
        '?' => (53, true),
        ' ' => (57, false),
        _ => return None,
    };
    Some((code, shift))
}

fn inject_key(combo: &KeyCombo, stop: &dyn Fn() -> bool) -> Result<(), WingError> {
    if stop() {
        return Err(WingError::new(ErrorCode::Halted, HALTED));
    }
    if !tool_exists("ydotool") {
        return Err(WingError::new(
            ErrorCode::NoPermission,
            "ydotool is missing, so keyboard shortcuts are unavailable. Install ydotool and start ydotoold.",
        ));
    }
    let Some((keycode, needs_shift)) = keycode_for(&combo.key) else {
        return Err(bad_request(format!("Unknown key “{}”.", combo.key)));
    };
    let mut mod_codes: Vec<u32> = Vec::new();
    for m in &combo.mods {
        let Some(code) = map_modifier_keycode(m) else {
            return Err(bad_request(format!("Unknown modifier “{m}”.")));
        };
        if !mod_codes.contains(&code) {
            mod_codes.push(code);
        }
    }
    if needs_shift && !mod_codes.contains(&42) {
        mod_codes.push(42);
    }
    let mut events: Vec<String> = Vec::new();
    for code in &mod_codes {
        events.push(format!("{code}:1"));
    }
    events.push(format!("{keycode}:1"));
    events.push(format!("{keycode}:0"));
    for code in mod_codes.iter().rev() {
        events.push(format!("{code}:0"));
    }
    let mut args: Vec<&str> = vec!["key"];
    args.extend(events.iter().map(String::as_str));
    run_command("ydotool", &args, "keyboard shortcut").map_err(|e| {
        WingError::new(
            e.code,
            format!(
                "{} (is ydotoold running and /dev/uinput accessible?)",
                e.message
            ),
        )
    })?;
    if stop() {
        return Err(WingError::new(ErrorCode::Halted, HALTED));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Opening apps and URLs
// ---------------------------------------------------------------------------

fn desktop_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        dirs.push(PathBuf::from(xdg).join("applications"));
    } else if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/applications"));
    }
    dirs.push(PathBuf::from("/usr/local/share/applications"));
    dirs.push(PathBuf::from("/usr/share/applications"));
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/flatpak/exports/share/applications"));
    }
    dirs
}

struct DesktopEntry {
    id: String,
    name: String,
    exec: String,
}

fn desktop_id_from_relative_path(rel: &Path) -> Option<String> {
    if rel.extension().and_then(|e| e.to_str()) != Some("desktop") {
        return None;
    }
    let mut parts = Vec::new();
    for component in rel.components() {
        let std::path::Component::Normal(part) = component else {
            return None;
        };
        parts.push(part.to_str()?);
    }
    let last = parts.pop()?.strip_suffix(".desktop")?;
    if last.is_empty() {
        return None;
    }
    parts.push(last);
    Some(parts.join("-"))
}

fn collect_desktop_entries(dir: &Path, rel: &Path, depth: usize, out: &mut Vec<DesktopEntry>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file_name) = path.file_name() else {
            continue;
        };
        let child_rel = rel.join(file_name);
        if path.is_dir() {
            collect_desktop_entries(&path, &child_rel, depth + 1, out);
            continue;
        }
        let Some(id) = desktop_id_from_relative_path(&child_rel) else {
            continue;
        };
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let mut name = String::new();
        let mut exec = String::new();
        let mut hidden = false;
        let mut in_desktop = false;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_desktop = line == "[Desktop Entry]";
                continue;
            }
            if !in_desktop {
                continue;
            }
            if let Some(v) = line.strip_prefix("Name=")
                && name.is_empty()
            {
                name = v.trim().to_string();
            } else if let Some(v) = line.strip_prefix("Exec=") {
                exec = v.trim().to_string();
            } else if line == "NoDisplay=true" || line == "Hidden=true" {
                hidden = true;
            }
        }
        if !hidden && !name.is_empty() {
            out.push(DesktopEntry { id, name, exec });
        }
    }
}

fn scan_desktop_entries() -> Vec<DesktopEntry> {
    let mut out = Vec::new();
    for dir in desktop_dirs() {
        collect_desktop_entries(&dir, Path::new(""), 0, &mut out);
    }
    out
}

fn select_desktop_entry<'a>(entries: &'a [DesktopEntry], query: &str) -> Option<&'a DesktopEntry> {
    let lower = query.trim().to_lowercase();
    if lower.is_empty() {
        return None;
    }
    let lower_no_ext = lower.strip_suffix(".desktop").unwrap_or(&lower);
    entries
        .iter()
        .find(|e| {
            e.name.to_lowercase() == lower
                || e.id.to_lowercase() == lower
                || e.id.to_lowercase() == lower_no_ext
        })
        .or_else(|| {
            entries.iter().find(|e| {
                let id = e.id.to_lowercase();
                id.ends_with(&format!(".{lower_no_ext}")) || e.name.to_lowercase().contains(&lower)
            })
        })
        .or_else(|| {
            entries.iter().find(|e| {
                e.exec
                    .to_lowercase()
                    .split_whitespace()
                    .any(|w| w == lower_no_ext)
            })
        })
}

fn open_app(name: &str) -> Result<String, WingError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(bad_request("open needs \"app\" or \"url\"."));
    }
    let entries = scan_desktop_entries();
    let Some(entry) = select_desktop_entry(&entries, trimmed) else {
        return Err(WingError::new(
            ErrorCode::NotFound,
            format!("Couldn't find an app called “{trimmed}” in desktop entries."),
        ));
    };
    run_command(
        "gtk-launch",
        &[&entry.id],
        &format!("Couldn't launch {}", entry.name),
    )?;
    Ok(entry.name.clone())
}

fn open_url(url: &str) -> Result<(), WingError> {
    let lower = url.to_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(bad_request("open only takes http or https URLs."));
    }
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or("");
    if rest.is_empty() || rest.starts_with('/') {
        return Err(bad_request("open only takes http or https URLs."));
    }
    run_command("xdg-open", &[url], &format!("Couldn't open {url}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_is_only_allowed_into_the_app_being_worked_in() {
        assert!(same_app("Chrome", "Google Chrome"));
        assert!(same_app("Google Chrome", "google-chrome"));
        assert!(same_app("Firefox", "org.mozilla.firefox"));
        assert!(same_app("firefox", "Firefox"));
        assert!(!same_app("firefox", "Ardia"));
        assert!(!same_app("", "Firefox"));
        let h = LinuxHands::new();
        assert!(h.require_front().is_err(), "no target yet");
        h.set_target("No Such App");
        assert!(
            h.require_front().is_err(),
            "no active window or different app"
        );
        h.new_request();
        assert!(h.target().is_none());
    }

    #[test]
    fn key_parsing_maps_mac_names_and_linux_modifiers() {
        let c = parse_key("cmd+s").unwrap();
        assert_eq!(c.mods, vec!["ctrl"]);
        assert_eq!(c.key, "s");
        assert_eq!(c.description(), "ctrl+s");
        let c = parse_key("cmd+shift+4").unwrap();
        assert_eq!(c.mods, vec!["ctrl", "shift"]);
        assert_eq!(c.key, "4");
        let c = parse_key("return").unwrap();
        assert_eq!(c.key, "Return");
        assert!(parse_key("").is_err());
        assert!(parse_key("ctrl+shift").is_err());
        assert_eq!(map_modifier("super"), Some("logo".into()));
        assert_eq!(map_modifier("option"), Some("alt".into()));
        assert_eq!(keycode_for("Return"), Some((28, false)));
        assert_eq!(keycode_for("s"), Some((31, false)));
        assert_eq!(keycode_for("+"), Some((13, true)));
        assert_eq!(keycode_for("F12"), Some((88, false)));
    }

    #[test]
    fn screenshot_png_size_and_base64() {
        let mut png = vec![0u8; 24];
        png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        png[12..16].copy_from_slice(b"IHDR");
        png[16..20].copy_from_slice(&1366u32.to_be_bytes());
        png[20..24].copy_from_slice(&768u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((1366, 768)));
        assert_eq!(base64_encode(b"hi"), "aGk=");
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
    }

    #[test]
    fn status_reports_honest_flags_and_freedom() {
        let h = LinuxHands::new().with_freedom(FreedomLevel::AskRisky);
        let s = h.status().unwrap();
        assert!(!s.accessibility, "AT-SPI is not implemented yet");
        assert_eq!(s.freedom, "askRisky");
        assert!(!s.halted);
        h.set_freedom(FreedomLevel::Full);
        assert_eq!(h.status().unwrap().freedom, "full");
    }

    #[test]
    fn halt_resume_and_notes_draw() {
        let h = LinuxHands::new();
        h.halt();
        assert!(h.status().unwrap().halted);
        assert_eq!(
            h.act(vec![], false, false).unwrap_err().code,
            ErrorCode::Halted
        );
        h.resume();
        assert!(!h.status().unwrap().halted);
        h.note(Some("hello".into())).unwrap();
        assert_eq!(h.note_text().as_deref(), Some("hello"));
        h.note(None).unwrap();
        assert_eq!(h.note_text(), None);
        h.draw(vec![
            serde_json::json!({"type":"text","text":"hi","x":1,"y":2}),
        ])
        .unwrap();
        assert_eq!(h.draw_items().len(), 1);
    }

    #[test]
    fn desktop_ids_and_selection_handle_nested_and_dotted_entries() {
        assert_eq!(
            desktop_id_from_relative_path(Path::new("firefox.desktop")).as_deref(),
            Some("firefox")
        );
        assert_eq!(
            desktop_id_from_relative_path(Path::new("org.mozilla.firefox.desktop")).as_deref(),
            Some("org.mozilla.firefox")
        );
        assert_eq!(
            desktop_id_from_relative_path(Path::new("kde/org.kde.dolphin.desktop")).as_deref(),
            Some("kde-org.kde.dolphin")
        );
        assert_eq!(desktop_id_from_relative_path(Path::new("foo.txt")), None);
        let entries = vec![
            DesktopEntry {
                id: "firefox".into(),
                name: "Firefox".into(),
                exec: "firefox %u".into(),
            },
            DesktopEntry {
                id: "org.mozilla.firefox".into(),
                name: "Firefox ESR".into(),
                exec: "/usr/lib/firefox/firefox %u".into(),
            },
            DesktopEntry {
                id: "kde-org.kde.dolphin".into(),
                name: "Dolphin".into(),
                exec: "dolphin %u".into(),
            },
        ];
        assert_eq!(
            select_desktop_entry(&entries, "Firefox").unwrap().id,
            "firefox"
        );
        assert_eq!(
            select_desktop_entry(&entries, "org.mozilla.firefox")
                .unwrap()
                .id,
            "org.mozilla.firefox"
        );
        assert_eq!(
            select_desktop_entry(&entries, "org.mozilla.firefox.desktop")
                .unwrap()
                .id,
            "org.mozilla.firefox"
        );
        assert_eq!(
            select_desktop_entry(&entries, "dolphin").unwrap().id,
            "kde-org.kde.dolphin"
        );
        assert_eq!(
            select_desktop_entry(&entries, "firefox").unwrap().id,
            "firefox"
        );
        assert!(select_desktop_entry(&entries, "missing").is_none());
        assert!(select_desktop_entry(&entries, "  ").is_none());
    }

    #[test]
    fn scale_layout_and_desktop_bbox_math() {
        assert_eq!(scale_to_logical(3840.0, 2.0), 1920);
        assert_eq!(scale_to_logical(2560.0, 1.5), 1707);
        assert_eq!(scale_to_logical(100.0, 0.0), 1000);
        assert_eq!(
            logical_rect_from_parts(1920, 0, 3840, 2160, 2.0),
            (1920.0, 0.0, 1920.0, 1080.0)
        );
        assert_eq!(
            logical_rect_from_parts(-1920, 0, 1920, 1080, 1.0),
            (-1920.0, 0.0, 1920.0, 1080.0)
        );
        let bbox =
            bounding_box(&[(0.0, 0.0, 1920.0, 1080.0), (1920.0, 0.0, 1280.0, 1024.0)]).unwrap();
        assert_eq!(bbox, (0.0, 0.0, 3200.0, 1080.0));
        let bbox =
            bounding_box(&[(-1920.0, 0.0, 1920.0, 1080.0), (0.0, 0.0, 1920.0, 1080.0)]).unwrap();
        assert_eq!(bbox, (-1920.0, 0.0, 3840.0, 1080.0));
        assert!(bounding_box(&[]).is_none());
    }

    #[test]
    fn approvals_are_denied_without_an_approver() {
        let h = LinuxHands::new().with_freedom(FreedomLevel::AskAll);
        assert!(!h.approve(&ApprovalRequest {
            summary: "test".into(),
            app: "x".into()
        }));
        let check = wingman_core::safety::ToolCheck {
            tool: "bash".into(),
            text: "rm -rf /tmp/foo".into(),
            target: "".into(),
            page: "".into(),
            exists: true,
        };
        assert_eq!(h.check_tool(&check).unwrap_err().code, ErrorCode::Denied);
    }
}
