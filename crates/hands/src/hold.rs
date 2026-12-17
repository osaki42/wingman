//! Hold-to-talk: hold the right Command key, speak, let go.
//!
//! The key is read from the hardware state, so nothing is intercepted: right Command still works in
//! shortcuts. Pressing another key while it is down means a shortcut, not talking, and cancels.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// macOS virtual key code for right Command.
pub const KEY_RIGHT_COMMAND: u16 = 54;
/// Shorter presses are accidents.
pub const MIN_HOLD: f64 = 0.2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldEvent {
    /// Key went down: start recording, but show nothing yet.
    Press,
    /// Held long enough to be talking.
    Talking,
    /// Let go after talking.
    Release,
    /// A tap or a shortcut: throw the recording away.
    Cancel,
}

#[derive(Debug, Default)]
pub struct Hold {
    since: Option<f64>,
    talking: bool,
    /// Cancelled; wait for the key to come up.
    dead: bool,
}

impl Hold {
    /// `other_key`: some other key was pressed since the last call.
    pub fn step(&mut self, down: bool, other_key: bool, now: f64) -> Option<HoldEvent> {
        if !down {
            let ev = match (self.since, self.talking) {
                (Some(_), true) => Some(HoldEvent::Release),
                (Some(_), false) => Some(HoldEvent::Cancel),
                (None, _) => None,
            };
            *self = Self::default();
            return ev;
        }
        if self.dead {
            return None;
        }
        let Some(since) = self.since else {
            self.since = Some(now);
            return Some(HoldEvent::Press);
        };
        if other_key {
            *self = Self { dead: true, ..Self::default() };
            return Some(HoldEvent::Cancel);
        }
        if !self.talking && now - since >= MIN_HOLD {
            self.talking = true;
            return Some(HoldEvent::Talking);
        }
        None
    }
}

static HELD: AtomicBool = AtomicBool::new(false);

/// True while the key is physically down. Wingman must not type then: the person's Command key
/// would turn its letters into shortcuts.
pub fn held() -> bool {
    HELD.load(Ordering::Relaxed)
}

/// Watch the key for the life of the app. No-op off macOS.
pub fn watch(on: impl Fn(HoldEvent) + Send + 'static) {
    #[cfg(target_os = "macos")]
    std::thread::Builder::new()
        .name("wingman-hold".into())
        .spawn(move || {
            #[link(name = "CoreGraphics", kind = "framework")]
            unsafe extern "C" {
                fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
                fn CGEventSourceFlagsState(state: i32) -> u64;
                fn CGEventSourceCounterForEventType(state: i32, event: u32) -> u32;
            }
            const HID_STATE: i32 = 1;
            const KEY_DOWN: u32 = 10;
            /// Device-specific flag for the right Command key.
            const RIGHT_COMMAND_FLAG: u64 = 0x10;
            let start = std::time::Instant::now();
            let mut hold = Hold::default();
            let mut keys = 0;
            loop {
                let (down, count) = unsafe {
                    (
                        CGEventSourceKeyState(HID_STATE, KEY_RIGHT_COMMAND)
                            || CGEventSourceFlagsState(HID_STATE) & RIGHT_COMMAND_FLAG != 0,
                        CGEventSourceCounterForEventType(HID_STATE, KEY_DOWN),
                    )
                };
                HELD.store(down, Ordering::Relaxed);
                let other = count != keys;
                keys = count;
                if let Some(ev) = hold.step(down, other, start.elapsed().as_secs_f64()) {
                    on(ev);
                }
                std::thread::sleep(Duration::from_millis(12));
            }
        })
        .ok();
    #[cfg(not(target_os = "macos"))]
    let _ = on;
}

#[cfg(test)]
mod tests {
    use super::*;
    use HoldEvent::*;

    #[test]
    fn hold_talk_release() {
        let mut h = Hold::default();
        assert_eq!(h.step(false, true, 0.0), None);
        assert_eq!(h.step(true, false, 1.0), Some(Press));
        assert_eq!(h.step(true, false, 1.1), None);
        assert_eq!(h.step(true, false, 1.3), Some(Talking));
        assert_eq!(h.step(true, false, 60.0), None, "talk as long as you like");
        assert_eq!(h.step(false, false, 61.0), Some(Release));
        assert_eq!(h.step(false, false, 61.1), None);
    }

    #[test]
    fn taps_and_shortcuts_are_not_talking() {
        let mut h = Hold::default();
        h.step(true, false, 0.0);
        assert_eq!(h.step(false, false, 0.1), Some(Cancel));
        h.step(true, false, 1.0);
        assert_eq!(h.step(true, true, 1.1), Some(Cancel));
        assert_eq!(h.step(true, false, 5.0), None, "still down after a shortcut");
        assert_eq!(h.step(false, false, 5.1), None);
        assert_eq!(h.step(true, false, 6.0), Some(Press));
    }
}
