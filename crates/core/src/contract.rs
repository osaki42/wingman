use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub cmd: String,
    #[serde(default)]
    pub args: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    NoPermission,
    Halted,
    Denied,
    StaleRef,
    NotFound,
    SecureField,
    Failed,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::BadRequest => "bad_request",
            ErrorCode::NoPermission => "no_permission",
            ErrorCode::Halted => "halted",
            ErrorCode::Denied => "denied",
            ErrorCode::StaleRef => "stale_ref",
            ErrorCode::NotFound => "not_found",
            ErrorCode::SecureField => "secure_field",
            ErrorCode::Failed => "failed",
        }
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WingError {
    pub code: ErrorCode,
    pub message: String,
}

impl WingError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

impl std::fmt::Display for WingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for WingError {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reply {
    pub id: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<WingError>,
}

impl Reply {
    pub fn ok(id: impl Into<String>, result: serde_json::Value) -> Self {
        Self { id: id.into(), ok: true, result: Some(result), error: None }
    }
    pub fn err(id: impl Into<String>, err: WingError) -> Self {
        Self { id: id.into(), ok: false, result: None, error: Some(err) }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Status {
    pub version: String,
    pub accessibility: bool,
    pub screen_recording: bool,
    pub halted: bool,
    pub freedom: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppInfo {
    pub name: String,
    pub bundle_id: String,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Screen {
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Element {
    #[serde(rename = "ref")]
    pub ref_: String,
    pub role: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focused: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip)]
    pub secure: bool,
    #[serde(skip)]
    pub alt_labels: Vec<String>,
}

impl Element {
    pub fn centre(&self) -> (f64, f64) {
        (self.x as f64 + self.w as f64 / 2.0, self.y as f64 + self.h as f64 / 2.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageData {
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    pub data: String,
    pub w: i32,
    pub h: i32,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeeResult {
    pub app: String,
    pub window: String,
    pub screen: Screen,
    pub elements: Vec<Element>,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageData>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepResult {
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActResult {
    pub done: usize,
    pub steps: Vec<StepResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<SeeResult>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Step {
    #[serde(rename = "do")]
    pub action: String,
    #[serde(rename = "ref")]
    pub ref_: Option<String>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub button: Option<String>,
    pub count: Option<u32>,
    pub text: Option<String>,
    pub combo: Option<String>,
    pub dx: Option<i32>,
    pub dy: Option<i32>,
    pub from: Option<serde_json::Value>,
    pub to: Option<serde_json::Value>,
    pub app: Option<String>,
    pub url: Option<String>,
    pub ms: Option<u64>,
    /// Menu names from the menu bar down, like ["File", "Save"].
    pub path: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FocusContext {
    pub app: String,
    #[serde(default)]
    pub bundle_id: String,
    #[serde(default)]
    pub window_title: String,
    #[serde(default)]
    pub focused: Option<Element>,
    #[serde(default)]
    pub default_button_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Assessment {
    pub summary: String,
    pub activity: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub risk: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_reply_roundtrip() {
        let r: Request = serde_json::from_str(r#"{"id":"1","cmd":"see","args":{"app":"Safari"}}"#).unwrap();
        assert_eq!(r.cmd, "see");
        let rep = Reply::ok("1", serde_json::json!({"app":"Safari"}));
        let s = serde_json::to_string(&rep).unwrap();
        assert!(s.contains("\"ok\":true"));
    }

    #[test]
    fn error_code_names() {
        assert_eq!(ErrorCode::StaleRef.as_str(), "stale_ref");
        assert_eq!(serde_json::to_string(&ErrorCode::BadRequest).unwrap(), "\"bad_request\"");
    }

    #[test]
    fn click_step_parsing() {
        let s: Step = serde_json::from_str(r#"{"do":"click","ref":"e12"}"#).unwrap();
        assert_eq!(s.action, "click");
        assert_eq!(s.ref_.as_deref(), Some("e12"));
        let s: Step = serde_json::from_str(r#"{"do":"click","x":1,"y":2,"count":2}"#).unwrap();
        assert_eq!(s.count, Some(2));
    }
}
