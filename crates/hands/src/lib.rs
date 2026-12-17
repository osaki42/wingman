//! The "hands" layer: see the screen, act on it, enforce approvals, and serve a
//! loopback HTTP API for the Pi extension.

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;
pub use wingman_core::contract::*;
pub use wingman_core::safety::{self, FreedomLevel};

pub mod logfile;
pub mod timing;
pub mod permissions;
pub mod server;
pub mod hold;
pub mod stop;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub mod linux_atspi;
#[cfg(target_os = "macos")]
pub mod mac;
#[cfg(target_os = "macos")]
pub mod live;
#[cfg(target_os = "macos")]
pub mod ws;
#[cfg(target_os = "macos")]
pub mod takeover_check;
#[cfg(target_os = "windows")]
pub mod windows;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const MAX_STEPS: usize = 50;
pub const MAX_DRAW_ITEMS: usize = 12;

/// Asks the app's UI whether a step the safety rules flagged may run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub summary: String,
    pub app: String,
}

pub type Approver = Arc<dyn Fn(&ApprovalRequest) -> bool + Send + Sync>;

/// What `note` and `draw` last stored for the overlay UI.
#[derive(Default)]
pub struct UiState {
    note: Mutex<Option<String>>,
    draw: Mutex<Vec<Value>>,
}

impl UiState {
    pub fn set_note(&self, text: Option<String>) {
        if let Ok(mut g) = self.note.lock() {
            *g = text;
        }
    }
    pub fn set_draw(&self, items: Vec<Value>) {
        if let Ok(mut g) = self.draw.lock() {
            *g = items;
        }
    }
    pub fn note_text(&self) -> Option<String> {
        self.note.lock().map(|g| g.clone()).unwrap_or(None)
    }
    pub fn draw_items(&self) -> Vec<Value> {
        self.draw.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

/// One OS backend behind the whole contract.
pub trait Hands: Send + Sync {
    fn status(&self) -> Result<Status, WingError>;
    fn apps(&self) -> Result<Vec<AppInfo>, WingError>;
    /// `screenshot` = include the screen capture (main display, JPEG).
    fn see(&self, app: Option<&str>, screenshot: bool) -> Result<SeeResult, WingError>;
    /// Runs steps serially, stopping at the first failure. All safety checks are
    /// made here, before each step touches the OS.
    fn act(&self, steps: Vec<Step>, see_after: bool, screenshot: bool) -> Result<ActResult, WingError>;
    /// Capture before waiting for the executor so corrections invalidate queued work.
    fn request_revision(&self) -> u64 { 0 }
    fn act_for(&self, _revision: u64, steps: Vec<Step>, see_after: bool, screenshot: bool) -> Result<ActResult, WingError> {
        self.act(steps, see_after, screenshot)
    }
    fn note(&self, text: Option<String>) -> Result<(), WingError>;
    fn draw(&self, items: Vec<Value>) -> Result<(), WingError>;
    fn halt(&self);
    fn resume(&self);

    /// True while the hands are injecting input (click, type, key, scroll, drag)
    /// and for a moment after, so the gaps between steps count too. The stop monitor uses this so real mouse movement during
    /// read-only calls (`see`, `apps`, `status`) never aborts a turn.
    fn injecting(&self) -> bool {
        false
    }
    /// Default: deny. A backend without an approval UI will not run risky steps.
    fn approve(&self, req: &ApprovalRequest) -> bool {
        let _ = req;
        false
    }
    /// The person asked for something new: forget answers given for the last request.
    fn new_request(&self) {}
    /// Work in whatever app is in front. For commands that don't name one ("scroll down").
    fn use_front_app(&self, _revision: u64) -> Result<(), WingError> { Ok(()) }
    /// Opt-in, scoped to a desktop tool session.
    fn observe_desktop(&self, _enabled: bool) {}
    /// May Pi run this command or change this file? Asks the person when needed. Default: no.
    fn check_tool(&self, _check: &wingman_core::safety::ToolCheck) -> Result<(), WingError> {
        Err(WingError::new(ErrorCode::Denied, "Commands aren't available here."))
    }
    /// Update the approval mode at runtime (menu change).
    fn set_freedom(&self, _level: FreedomLevel) {}
}

fn bad(msg: impl Into<String>) -> WingError {
    WingError::new(ErrorCode::BadRequest, msg)
}

fn point_pair(v: &Value) -> Option<(f64, f64)> {
    let a = v.as_array()?;
    if a.len() != 2 {
        return None;
    }
    let x = a[0].as_f64()?;
    let y = a[1].as_f64()?;
    Some((x, y))
}

fn is_ref(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.is_empty())
}

fn is_http_url(u: &str) -> bool {
    let lower = u.to_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        r
    } else if let Some(r) = lower.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty() && !u.chars().any(|c| c.is_whitespace())
}

/// Checks one parsed step against the contract's shapes.
pub fn validate_step(step: &Step) -> Result<(), WingError> {
    match step.action.as_str() {
        "click" => {
            let has_ref = step.ref_.as_deref().is_some_and(|s| !s.is_empty());
            let has_xy = step.x.is_some() && step.y.is_some();
            if !has_ref && !has_xy {
                return Err(bad("click needs \"ref\" or \"x\" and \"y\"."));
            }
            if step.x.is_some() != step.y.is_some() && !has_ref {
                return Err(bad("x and y must both be numbers."));
            }
            if let Some(b) = step.button.as_deref()
                && b != "left"
                && b != "right"
            {
                return Err(bad("button must be \"left\" or \"right\"."));
            }
            if let Some(c) = step.count
                && !(1..=3).contains(&c)
            {
                return Err(bad("count must be 1, 2 or 3."));
            }
            if step.ref_.as_deref() == Some("") {
                return Err(bad("\"ref\" must be a string like \"e12\"."));
            }
        }
        "type" => {
            if step.text.is_none() {
                return Err(bad("type needs \"text\"."));
            }
        }
        "key" => {
            if step.combo.as_deref().is_none_or(|s| s.trim().is_empty()) {
                return Err(bad("key needs \"combo\", e.g. \"cmd+s\"."));
            }
        }
        "scroll" => {
            let dx = step.dx.unwrap_or(0);
            let dy = step.dy.unwrap_or(0);
            if dx == 0 && dy == 0 {
                return Err(bad("scroll needs a non-zero integer dx or dy."));
            }
        }
        "drag" => {
            let from = step.from.as_ref().and_then(point_pair);
            let to = step.to.as_ref().and_then(point_pair);
            if from.is_none() {
                return Err(bad("\"from\" must be [x, y]."));
            }
            if to.is_none() {
                return Err(bad("\"to\" must be [x, y]."));
            }
        }
        "open" => {
            if step.app.as_deref().is_some_and(|s| !s.is_empty()) {
                return Ok(());
            }
            match step.url.as_deref() {
                Some(u) if is_http_url(u) => {}
                Some(_) => return Err(bad("open only takes http or https URLs.")),
                None => return Err(bad("open needs \"app\" or \"url\".")),
            }
        }
        "wait" => {
            if let Some(app) = &step.app {
                if app.trim().is_empty() || step.ms.unwrap_or(0) < 25 {
                    return Err(bad("Conditional wait needs an app and at least 25 ms."));
                }
            }
            if step.ms.is_none() {
                return Err(bad("wait needs \"ms\"."));
            }
        }
        "menu" => {
            if !step.path.as_ref().is_some_and(|p| !p.is_empty() && p.iter().all(|n| !n.trim().is_empty())) {
                return Err(bad("menu needs \"path\", e.g. [\"File\",\"Save\"]."));
            }
        }
        other => return Err(bad(format!("Unknown step “{other}”."))),
    }
    Ok(())
}

/// Parses and validates `args.steps` (non-empty, at most 50 steps).
pub fn parse_steps(args: &Value) -> Result<Vec<Step>, WingError> {
    let raw = args
        .get("steps")
        .and_then(|v| v.as_array())
        .ok_or_else(|| bad("\"steps\" must be a non-empty array."))?;
    if raw.is_empty() {
        return Err(bad("\"steps\" must be a non-empty array."));
    }
    if raw.len() > MAX_STEPS {
        return Err(bad(format!("At most {MAX_STEPS} steps per act.")));
    }
    let mut out = Vec::with_capacity(raw.len());
    for (i, v) in raw.iter().enumerate() {
        if !v.is_object() {
            return Err(bad(format!("Step {} isn't an object.", i + 1)));
        }
        let step: Step = serde_json::from_value(v.clone())
            .map_err(|e| bad(format!("Step {}: {e}", i + 1)))?;
        validate_step(&step).map_err(|e| bad(format!("Step {}: {}", i + 1, e.message)))?;
        out.push(step);
    }
    Ok(out)
}

/// `screenshot` may be a bool or "window"/"display"/"screen".
pub fn parse_screenshot(args: &Value) -> Result<bool, WingError> {
    match args.get("screenshot") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(Value::String(s)) if matches!(s.as_str(), "window" | "display" | "screen") => Ok(true),
        _ => Err(bad(
            "\"screenshot\" must be true, \"window\" or \"display\".",
        )),
    }
}

pub fn parse_see_app(args: &Value) -> Result<Option<String>, WingError> {
    match args.get("app") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        _ => Err(bad("\"app\" must be a string.")),
    }
}

pub fn parse_note_text(args: &Value) -> Result<Option<String>, WingError> {
    match args.get("text") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        _ => Err(bad("\"text\" must be a string or null.")),
    }
}

fn validate_draw_pos(v: &Value) -> bool {
    is_ref(v) || point_pair(v).is_some()
}

fn validate_draw_item(v: &Value) -> Result<(), WingError> {
    let d = v
        .as_object()
        .ok_or_else(|| bad("needs a \"type\" (text, arrow or circle)."))?;
    let ty = d
        .get("type")
        .and_then(|t| t.as_str())
        .ok_or_else(|| bad("needs a \"type\" (text, arrow or circle)."))?;
    match ty {
        "text" => {
            let text = d.get("text").and_then(|t| t.as_str()).unwrap_or("");
            if text.trim().is_empty() {
                return Err(bad("text needs \"text\"."));
            }
            let has_ref = d.get("ref").is_some_and(is_ref);
            let has_xy = d.get("x").and_then(|x| x.as_f64()).is_some()
                && d.get("y").and_then(|y| y.as_f64()).is_some();
            if !has_ref && !has_xy {
                return Err(bad("text needs \"ref\" or \"x\" and \"y\"."));
            }
        }
        "arrow" => {
            let from = d.get("from").or_else(|| d.get("fromRef"));
            let to = d.get("to").or_else(|| d.get("toRef")).or_else(|| d.get("ref"));
            if !from.is_some_and(validate_draw_pos) || !to.is_some_and(validate_draw_pos) {
                return Err(bad("arrow needs \"from\" and \"to\" ([x,y] or a ref)."));
            }
        }
        "circle" => {
            let has_ref = d.get("ref").is_some_and(is_ref);
            let has_xy = d.get("x").and_then(|x| x.as_f64()).is_some()
                && d.get("y").and_then(|y| y.as_f64()).is_some();
            if !has_ref && !has_xy {
                return Err(bad(
                    "circle needs \"ref\", or \"x\",\"y\" with \"w\",\"h\" or \"r\".",
                ));
            }
        }
        other => return Err(bad(format!("unknown type “{other}”."))),
    }
    Ok(())
}

/// Parses and validates `args.items` for `draw` (empty clears, max 12).
pub fn parse_draw_items(args: &Value) -> Result<Vec<Value>, WingError> {
    let raw = args
        .get("items")
        .and_then(|v| v.as_array())
        .ok_or_else(|| bad("\"items\" must be an array (an empty one clears the drawing)."))?;
    if raw.len() > MAX_DRAW_ITEMS {
        return Err(bad(format!("At most {MAX_DRAW_ITEMS} drawing items.")));
    }
    for (i, item) in raw.iter().enumerate() {
        validate_draw_item(item).map_err(|e| bad(format!("Item {}: {}", i + 1, e.message)))?;
    }
    Ok(raw.clone())
}

/// The contract's status JSON (camelCase `screenRecording`, unlike the struct).
pub fn status_json(s: &Status) -> Value {
    serde_json::json!({
        "version": s.version,
        "accessibility": s.accessibility,
        "screenRecording": s.screen_recording,
        "halted": s.halted,
        "freedom": s.freedom,
    })
}

/// The contract's apps JSON (camelCase `bundleId`).
pub fn apps_json(apps: &[AppInfo]) -> Value {
    let list: Vec<Value> = apps
        .iter()
        .map(|a| serde_json::json!({"name": a.name, "bundleId": a.bundle_id, "active": a.active}))
        .collect();
    serde_json::json!({ "apps": list })
}

/// Element shape used by the UI layer; kept here so both backends share it.
pub fn element_json(e: &Element) -> Value {
    serde_json::to_value(e).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn step(v: Value) -> Result<Step, WingError> {
        let s: Step = serde_json::from_value(v).unwrap();
        validate_step(&s).map(|_| s)
    }

    #[test]
    fn step_validation_accepts_the_contract_shapes() {
        assert!(step(json!({"do":"click","ref":"e12"})).is_ok());
        assert!(step(json!({"do":"click","x":1,"y":2,"button":"right","count":2})).is_ok());
        assert!(step(json!({"do":"type","text":"hi"})).is_ok());
        assert!(step(json!({"do":"key","combo":"cmd+s"})).is_ok());
        assert!(step(json!({"do":"scroll","dx":0,"dy":-400})).is_ok());
        assert!(step(json!({"do":"drag","from":[1,2],"to":[3,4]})).is_ok());
        assert!(step(json!({"do":"open","app":"Safari"})).is_ok());
        assert!(step(json!({"do":"open","url":"https://example.com"})).is_ok());
        assert!(step(json!({"do":"wait","ms":300})).is_ok());
        assert!(step(json!({"do":"wait","app":"Notes","ms":500})).is_ok());
        assert!(step(json!({"do":"wait","app":" ","ms":500})).is_err());
        assert!(step(json!({"do":"wait","app":"Notes","ms":0})).is_err());
    }

    #[test]
    fn step_validation_rejects_bad_shapes() {
        assert!(step(json!({"do":"click"})).is_err());
        assert!(step(json!({"do":"click","x":1})).is_err());
        assert!(step(json!({"do":"click","ref":"e1","count":9})).is_err());
        assert!(step(json!({"do":"click","ref":"e1","button":"middle"})).is_err());
        assert!(step(json!({"do":"type"})).is_err());
        assert!(step(json!({"do":"key","combo":""})).is_err());
        assert!(step(json!({"do":"scroll","dx":0,"dy":0})).is_err());
        assert!(step(json!({"do":"drag","from":[1,2]})).is_err());
        assert!(step(json!({"do":"open","url":"file:///etc/passwd"})).is_err());
        assert!(step(json!({"do":"open"})).is_err());
        assert!(step(json!({"do":"wait"})).is_err());
        assert!(step(json!({"do":"fly"})).is_err());
    }

    #[test]
    fn parse_steps_limits() {
        let empty = json!({"steps": []});
        assert_eq!(parse_steps(&empty).unwrap_err().code, ErrorCode::BadRequest);
        let too_many = json!({"steps": vec![json!({"do":"wait","ms":1}); 51]});
        assert_eq!(parse_steps(&too_many).unwrap_err().code, ErrorCode::BadRequest);
        let one = json!({"steps":[{"do":"wait","ms":1}]});
        assert_eq!(parse_steps(&one).unwrap().len(), 1);
    }

    #[test]
    fn screenshot_and_note_parsing() {
        assert_eq!(parse_screenshot(&json!({})).unwrap(), false);
        assert_eq!(parse_screenshot(&json!({"screenshot": true})).unwrap(), true);
        assert_eq!(parse_screenshot(&json!({"screenshot": "window"})).unwrap(), true);
        assert!(parse_screenshot(&json!({"screenshot": 3})).is_err());
        assert_eq!(parse_note_text(&json!({"text": null})).unwrap(), None);
        assert_eq!(parse_note_text(&json!({"text":"hi"})).unwrap().as_deref(), Some("hi"));
        assert!(parse_note_text(&json!({"text": 1})).is_err());
        assert_eq!(parse_see_app(&json!({})).unwrap(), None);
        assert_eq!(parse_see_app(&json!({"app":"Safari"})).unwrap().as_deref(), Some("Safari"));
    }

    #[test]
    fn draw_items_validation() {
        assert!(parse_draw_items(&json!({"items": []})).unwrap().is_empty());
        let ok = json!({"items": [
            {"type":"text","text":"here","x":1,"y":2},
            {"type":"text","text":"beside","ref":"e1"},
            {"type":"arrow","from":[1,2],"to":"e3"},
            {"type":"circle","ref":"e2"},
            {"type":"circle","x":10,"y":10,"r":30}
        ]});
        assert_eq!(parse_draw_items(&ok).unwrap().len(), 5);
        assert_eq!(parse_draw_items(&json!({"items":[{"type":"text"}]})).unwrap_err().code, ErrorCode::BadRequest);
        assert!(parse_draw_items(&json!({"items":[{"type":"star"}]})).is_err());
        let many: Vec<Value> = (0..13).map(|_| json!({"type":"circle","ref":"e1"})).collect();
        assert!(parse_draw_items(&json!({"items": many})).is_err());
        assert!(parse_draw_items(&json!({})).is_err());
    }

    #[test]
    fn json_shapes_are_camel_case() {
        let s = Status {
            version: "0.1.0".into(),
            accessibility: true,
            screen_recording: false,
            halted: false,
            freedom: "askRisky".into(),
        };
        let j = status_json(&s);
        assert_eq!(j["screenRecording"], false);
        assert!(j.get("screen_recording").is_none());
        let a = apps_json(&[AppInfo { name: "Safari".into(), bundle_id: "com.apple.Safari".into(), active: true }]);
        assert_eq!(a["apps"][0]["bundleId"], "com.apple.Safari");
    }

    #[test]
    fn menu_steps_are_accepted() {
        assert!(parse_steps(&serde_json::json!({"steps": [{"do": "menu", "path": ["File", "Save"]}]})).is_ok());
        assert!(parse_steps(&serde_json::json!({"steps": [{"do": "menu", "path": []}]})).is_err());
    }
}
