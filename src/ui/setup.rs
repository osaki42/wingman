//! Setup checklist: microphone, Accessibility and Screen Recording status with request buttons.
//!
//! Status is read live from the OS (`wingman_hands::permissions`) and refreshed about once a
//! second while the window is open, so rows turn green the moment the person allows something.
//! "Allow" shows the native macOS prompt; "Open Settings" jumps to the exact Settings pane.

/// What the OS currently allows Wingman to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PermissionStatus {
    pub mic: bool,
    pub accessibility: bool,
    pub screen_recording: bool,
}

impl PermissionStatus {
    pub fn ready(&self) -> bool {
        self.mic && self.accessibility && self.screen_recording
    }

    pub fn all_granted() -> Self {
        Self {
            mic: true,
            accessibility: true,
            screen_recording: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    Mic,
    Accessibility,
    ScreenRecording,
}

pub const PERMISSIONS: [Permission; 3] = [
    Permission::Mic,
    Permission::Accessibility,
    Permission::ScreenRecording,
];

impl Permission {
    pub fn kind(self) -> wingman_hands::permissions::Kind {
        use wingman_hands::permissions::Kind;
        match self {
            Permission::Mic => Kind::Mic,
            Permission::Accessibility => Kind::Accessibility,
            Permission::ScreenRecording => Kind::ScreenRecording,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Permission::Mic => 0,
            Permission::Accessibility => 1,
            Permission::ScreenRecording => 2,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Permission::Mic => "Microphone",
            Permission::Accessibility => "Accessibility",
            Permission::ScreenRecording => "Screen Recording",
        }
    }

    /// One-line reason shown under the title.
    pub fn detail(self) -> &'static str {
        match self {
            Permission::Mic => "Hear what you ask for.",
            Permission::Accessibility => "Read the screen's elements and click or type.",
            Permission::ScreenRecording => "See screenshots when Wingman looks at the screen.",
        }
    }

    /// Where to send someone on macOS when the prompt was dismissed.
    pub fn settings_hint(self) -> &'static str {
        match self {
            Permission::Mic => "System Settings › Privacy & Security › Microphone",
            Permission::Accessibility => "System Settings › Privacy & Security › Accessibility",
            Permission::ScreenRecording => "System Settings › Privacy & Security › Screen Recording",
        }
    }

    pub fn granted(self, s: &PermissionStatus) -> bool {
        match self {
            Permission::Mic => s.mic,
            Permission::Accessibility => s.accessibility,
            Permission::ScreenRecording => s.screen_recording,
        }
    }
}

/// State for the setup checklist screen.
#[derive(Debug, Clone, Default)]
pub struct SetupState {
    pub status: PermissionStatus,
    /// Parakeet speech model (downloaded on first launch).
    pub model: ModelState,
    pub requested: [bool; 3],
    /// Last action taken, shown as a status line.
    pub last_action: Option<String>,
}

pub use wingman_ears::models::ModelState;

/// True when permissions and the speech model are all in place (used at launch).
pub fn live_all_ready() -> bool {
    live_status().ready() && wingman_ears::models::parakeet_state() == ModelState::Available
}

/// Live permission status from the OS.
pub fn live_status() -> PermissionStatus {
    use wingman_hands::permissions::State;
    let s = wingman_hands::permissions::status();
    PermissionStatus {
        mic: s.mic == State::Granted,
        accessibility: s.accessibility == State::Granted,
        screen_recording: s.screen_recording == State::Granted,
    }
}

impl SetupState {
    pub fn new(status: PermissionStatus) -> Self {
        Self {
            status,
            model: ModelState::Available,
            requested: [false; 3],
            last_action: None,
        }
    }

    /// Re-read the OS status. Returns true when anything changed.
    pub fn refresh(&mut self) -> bool {
        let now = live_status();
        let model = wingman_ears::models::parakeet_state();
        let changed = now != self.status || model != self.model;
        self.status = now;
        self.model = model;
        changed
    }

    /// Permissions granted and the speech model is on disk.
    pub fn all_ready(&self) -> bool {
        self.status.ready() && self.model == ModelState::Available
    }

    /// Status chip text for the speech model row.
    pub fn model_status(&self) -> (String, bool) {
        match &self.model {
            ModelState::Available => ("Available".into(), true),
            ModelState::Missing => ("Not downloaded".into(), false),
            ModelState::Downloading(p) => (format!("Downloading {}%", (p * 100.0).round() as u32), false),
            ModelState::Unpacking => ("Unpacking…".into(), false),
            ModelState::Failed(_) => ("Failed".into(), false),
        }
    }

    /// Show the macOS prompt for `p` (or its Settings pane when a prompt is no longer possible).
    pub fn request(&mut self, p: Permission) -> String {
        self.requested[p.index()] = true;
        #[cfg(not(test))]
        wingman_hands::permissions::request(p.kind());
        let line = match p {
            Permission::Mic => "Microphone: click Allow in the macOS prompt.".to_string(),
            Permission::Accessibility => {
                "Accessibility: click Open System Settings, then switch Wingman on.".to_string()
            }
            Permission::ScreenRecording => {
                "Screen Recording: switch Wingman on, then press Restart Wingman.".to_string()
            }
        };
        self.last_action = Some(line.clone());
        line
    }

    /// Jump to the System Settings pane for `p`.
    pub fn open_settings(&mut self, p: Permission) -> String {
        #[cfg(not(test))]
        wingman_hands::permissions::open_settings(p.kind());
        let line = format!("Opened {}. Switch Wingman on there.", p.settings_hint());
        self.last_action = Some(line.clone());
        line
    }

    /// Screen Recording only takes effect after a relaunch on macOS.
    pub fn needs_restart(&self) -> bool {
        self.requested[Permission::ScreenRecording.index()] && !self.status.screen_recording
    }

    pub fn row_status(&self, p: Permission) -> (&'static str, bool, bool) {
        if p.granted(&self.status) {
            ("Allowed", true, true)
        } else if self.requested[p.index()] {
            ("Waiting", false, true)
        } else {
            ("Needed", false, false)
        }
    }
}

/// Relaunch the app (needed after Screen Recording is switched on) and quit this instance.
pub fn restart_app() {
    if let Ok(exe) = std::env::current_exe() {
        // Inside a bundle: …/Wingman.app/Contents/MacOS/<bin> → reopen the .app.
        let bundle = exe.ancestors().find(|p| p.extension().map(|e| e == "app").unwrap_or(false));
        let _ = match bundle {
            Some(app) => std::process::Command::new("open").arg("-n").arg(app).spawn(),
            None => std::process::Command::new(&exe).spawn(),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_starts_unready_and_marks_requests() {
        let mut s = SetupState::default();
        assert!(!s.status.ready());
        assert_eq!(s.row_status(Permission::Mic).0, "Needed");
        // Mark requested without calling the OS (tests must not pop system prompts).
        s.requested[Permission::Mic.index()] = true;
        assert_eq!(s.row_status(Permission::Mic).0, "Waiting");
        s.requested[Permission::ScreenRecording.index()] = true;
        assert!(s.needs_restart());
        let all = SetupState::new(PermissionStatus::all_granted());
        assert!(all.status.ready());
        assert!(!all.needs_restart());
        assert_eq!(all.row_status(Permission::ScreenRecording).0, "Allowed");
        for p in PERMISSIONS {
            assert!(!p.detail().is_empty());
            assert!(p.settings_hint().contains("Privacy & Security"));
        }
    }
}
