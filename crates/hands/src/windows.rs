//! Windows hands — compile-only stub.
//!
//! TODO: UI Automation element walk + refs (revalidate → stale_ref),
//! SendInput click/type/key/scroll/drag, screen capture via Windows Graphics
//! Capture (or `xcap`), same approval/halt pipeline as the macOS backend.
//! For now every OS-touching call returns `no_permission` clearly.

use crate::{ApprovalRequest, Approver, Hands, UiState};
use std::sync::atomic::{AtomicBool, Ordering};
use wingman_core::contract::{
    ActResult, AppInfo, ErrorCode, SeeResult, Status, Step, WingError,
};
use wingman_core::safety::FreedomLevel;

pub struct WindowsHands {
    halted: AtomicBool,
    freedom: FreedomLevel,
    approver: Option<Approver>,
    ui: std::sync::Arc<UiState>,
}

impl WindowsHands {
    pub fn new() -> Self {
        Self {
            halted: AtomicBool::new(false),
            freedom: FreedomLevel::default(),
            approver: None,
            ui: std::sync::Arc::new(UiState::default()),
        }
    }

    pub fn with_freedom(mut self, level: FreedomLevel) -> Self {
        self.freedom = level;
        self
    }

    pub fn with_approver(mut self, approver: Approver) -> Self {
        self.approver = Some(approver);
        self
    }

    pub fn ui_state(&self) -> &std::sync::Arc<UiState> {
        &self.ui
    }

    fn todo_err() -> WingError {
        WingError::new(
            ErrorCode::NoPermission,
            "Windows hands are not implemented yet (UI Automation + SendInput).",
        )
    }
}

impl Default for WindowsHands {
    fn default() -> Self {
        Self::new()
    }
}

impl Hands for WindowsHands {
    fn status(&self) -> Result<Status, WingError> {
        Ok(Status {
            version: crate::VERSION.into(),
            accessibility: false,
            screen_recording: false,
            halted: self.halted.load(Ordering::SeqCst),
            freedom: match self.freedom {
                FreedomLevel::AskAll => "askAll",
                FreedomLevel::AskRisky => "askRisky",
                FreedomLevel::Full => "full",
            }
            .into(),
        })
    }
    fn apps(&self) -> Result<Vec<AppInfo>, WingError> {
        Err(Self::todo_err())
    }
    fn see(&self, _app: Option<&str>, _screenshot: bool) -> Result<SeeResult, WingError> {
        Err(Self::todo_err())
    }
    fn act(&self, _steps: Vec<Step>, _see_after: bool, _screenshot: bool) -> Result<ActResult, WingError> {
        Err(Self::todo_err())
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
    fn approve(&self, req: &ApprovalRequest) -> bool {
        match &self.approver {
            Some(f) => f(req),
            None => false,
        }
    }
}
