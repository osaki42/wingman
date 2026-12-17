//! OS permission status + requests (macOS TCC: microphone, Accessibility, Screen Recording).
//!
//! Status is read live from the OS so the in-app Setup screen can show green ticks the moment
//! the person allows something. Requests pop the native prompt where macOS has one; otherwise
//! (or after a denial) `open_settings` jumps straight to the right System Settings pane.
//! Windows/Linux have no equivalent gates, so everything reports granted there.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mic,
    Accessibility,
    ScreenRecording,
}

/// Live OS answer for one permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Granted,
    /// Never asked: a request will show the system prompt.
    NotAsked,
    /// Denied or restricted: only System Settings can change it.
    Denied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub mic: State,
    pub accessibility: State,
    pub screen_recording: State,
}

impl Status {
    pub fn get(&self, k: Kind) -> State {
        match k {
            Kind::Mic => self.mic,
            Kind::Accessibility => self.accessibility,
            Kind::ScreenRecording => self.screen_recording,
        }
    }
    pub fn all_granted(&self) -> bool {
        [self.mic, self.accessibility, self.screen_recording]
            .iter()
            .all(|s| *s == State::Granted)
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{Kind, State, Status};
    use std::ffi::c_void;

    type CFTypeRef = *const c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        fn CFDictionaryCreate(
            alloc: CFTypeRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            n: isize,
            kcb: *const c_void,
            vcb: *const c_void,
        ) -> CFTypeRef;
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        static kAXTrustedCheckOptionPrompt: CFTypeRef;
        fn AXIsProcessTrusted() -> u8;
        fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> u8;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> u8;
        fn CGRequestScreenCaptureAccess() -> bool;
    }

    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {
        static AVMediaTypeAudio: &'static objc2::runtime::AnyObject;
    }

    /// AVAuthorizationStatus: 0 notDetermined, 1 restricted, 2 denied, 3 authorized.
    fn mic_raw() -> isize {
        let Some(cls) = objc2::runtime::AnyClass::get(c"AVCaptureDevice") else {
            return 3;
        };
        unsafe { objc2::msg_send![cls, authorizationStatusForMediaType: AVMediaTypeAudio] }
    }

    pub fn status() -> Status {
        let mic = match mic_raw() {
            3 => State::Granted,
            0 => State::NotAsked,
            _ => State::Denied,
        };
        let accessibility = if unsafe { AXIsProcessTrusted() } != 0 {
            State::Granted
        } else {
            // macOS has no "never asked" query for AX; the prompt is safe to repeat.
            State::NotAsked
        };
        let screen_recording = if unsafe { CGPreflightScreenCaptureAccess() } != 0 {
            State::Granted
        } else {
            State::NotAsked
        };
        Status { mic, accessibility, screen_recording }
    }

    pub fn request(k: Kind) {
        match k {
            Kind::Mic => {
                if mic_raw() != 0 {
                    super::open_settings(k);
                    return;
                }
                let Some(cls) = objc2::runtime::AnyClass::get(c"AVCaptureDevice") else { return };
                let block = block2::RcBlock::new(|_granted: objc2::runtime::Bool| {});
                unsafe {
                    let _: () = objc2::msg_send![
                        cls,
                        requestAccessForMediaType: AVMediaTypeAudio,
                        completionHandler: &*block
                    ];
                }
            }
            Kind::Accessibility => unsafe {
                let keys = [kAXTrustedCheckOptionPrompt];
                let vals = [kCFBooleanTrue];
                let dict = CFDictionaryCreate(
                    std::ptr::null(),
                    keys.as_ptr(),
                    vals.as_ptr(),
                    1,
                    &kCFTypeDictionaryKeyCallBacks,
                    &kCFTypeDictionaryValueCallBacks,
                );
                if !dict.is_null() {
                    AXIsProcessTrustedWithOptions(dict);
                    CFRelease(dict);
                }
            },
            Kind::ScreenRecording => unsafe {
                // Shows the prompt once; later calls are no-ops, so also open the pane.
                if !CGRequestScreenCaptureAccess() {
                    super::open_settings(k);
                }
            },
        }
    }

    pub fn settings_url(k: Kind) -> &'static str {
        match k {
            Kind::Mic => "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone",
            Kind::Accessibility => "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
            Kind::ScreenRecording => "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::{Kind, State, Status};
    pub fn status() -> Status {
        Status { mic: State::Granted, accessibility: State::Granted, screen_recording: State::Granted }
    }
    pub fn request(_k: Kind) {}
    pub fn settings_url(_k: Kind) -> &'static str {
        ""
    }
}

/// Live permission status from the OS.
pub fn status() -> Status {
    imp::status()
}

/// Show the system prompt for `k` (or open its Settings pane when a prompt is no longer possible).
pub fn request(k: Kind) {
    imp::request(k)
}

/// Jump to the System Settings pane for `k`.
pub fn open_settings(k: Kind) {
    let url = imp::settings_url(k);
    if !url.is_empty() {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reads_without_panicking() {
        let s = status();
        let _ = s.all_granted();
        assert!(matches!(s.get(Kind::Mic), State::Granted | State::NotAsked | State::Denied));
    }
}
