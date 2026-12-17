//! Pure stop detectors, ported from `the first Swift version, {StopMonitor,Gestures}.swift`.
//!
//! Rules:
//! - Esc twice within 0.6 s fires only while a request is busy.
//! - Real mouse movement (~40 pt) fires only while the hands are injecting
//!   input (clicking, typing, scrolling, dragging) or just did, never during read-only
//!   calls such as `see`, `apps` or `status`.
//! - Events Wingman posts itself carry [`WINGMAN_EVENT_TAG`] in
//!   `kCGEventSourceUserData` and are ignored.

/// `wingmanEventTag` from the Swift app (`0x57494E47`, "WING").
pub const WINGMAN_EVENT_TAG: i64 = 0x5749_4E47;
/// macOS virtual key code for Escape.
pub const KEY_ESCAPE: u16 = 53;

/// Watch the physical Esc key and call `on_stop` on a double press while `busy`. Reads the hardware
/// key state, so keys Wingman types itself never count. No-op off macOS.
pub fn watch_double_esc(
    busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    on_stop: impl Fn() + Send + 'static,
) {
    #[cfg(target_os = "macos")]
    std::thread::Builder::new()
        .name("wingman-esc".into())
        .spawn(move || {
            use std::sync::atomic::Ordering;
            #[link(name = "CoreGraphics", kind = "framework")]
            unsafe extern "C" {
                fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
            }
            const HID_STATE: i32 = 1;
            let start = std::time::Instant::now();
            let mut esc = DoubleEsc::default();
            let mut was_down = false;
            loop {
                if !busy.load(Ordering::Relaxed) {
                    esc.reset();
                    was_down = false;
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    continue;
                }
                let down = unsafe { CGEventSourceKeyState(HID_STATE, KEY_ESCAPE) };
                if down && !was_down && esc.press(start.elapsed().as_secs_f64()) {
                    esc.reset();
                    on_stop();
                }
                was_down = down;
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        })
        .ok();
    #[cfg(not(target_os = "macos"))]
    let _ = (busy, on_stop);
}

/// Watch for the person taking the mouse and call `on_stop` once they have moved it about 40 pt.
///
/// Listen-only: it never holds back or changes an event. The tap is on only while `busy`, so an
/// idle Wingman isn't woken by every mouse move. `injecting` is asked per event.
/// Needs Accessibility; without it, it retries while busy. No-op off macOS.
pub fn watch_mouse(
    busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    injecting: impl Fn() -> bool + Send + 'static,
    on_stop: impl Fn() + Send + 'static,
) {
    #[cfg(target_os = "macos")]
    std::thread::Builder::new()
        .name("wingman-mouse".into())
        .spawn(move || mouse_tap::run(&busy, Box::new(injecting), Box::new(on_stop)))
        .ok();
    #[cfg(not(target_os = "macos"))]
    let _ = (busy, injecting, on_stop);
}

#[cfg(target_os = "macos")]
mod mouse_tap {
    use super::StopMonitor;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    type Ptr = *const c_void;
    type Callback = extern "C" fn(Ptr, u32, Ptr, *mut c_void) -> Ptr;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventTapCreate(tap: u32, place: u32, options: u32, mask: u64, cb: Callback, info: *mut c_void) -> Ptr;
        fn CGEventTapEnable(tap: Ptr, enable: bool);
        fn CGEventTapIsEnabled(tap: Ptr) -> bool;
        fn CGEventGetIntegerValueField(ev: Ptr, field: u32) -> i64;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: Ptr;
        fn CFMachPortCreateRunLoopSource(alloc: Ptr, port: Ptr, order: isize) -> Ptr;
        fn CFRunLoopGetCurrent() -> Ptr;
        fn CFRunLoopAddSource(rl: Ptr, src: Ptr, mode: Ptr);
        fn CFRunLoopRunInMode(mode: Ptr, seconds: f64, return_after_source: u8) -> i32;
        fn CFRelease(cf: Ptr);
    }

    const SESSION_TAP: u32 = 1;
    const TAIL_APPEND: u32 = 1;
    const LISTEN_ONLY: u32 = 1;
    /// Mouse moved, or dragged with any button.
    const MOVES: u64 = 1 << 5 | 1 << 6 | 1 << 7 | 1 << 27;
    const DELTA_X: u32 = 4;
    const DELTA_Y: u32 = 5;
    /// Process that made the event; 0 for the real mouse.
    const SOURCE_PID: u32 = 41;
    const USER_DATA: u32 = 42;

    struct State {
        monitor: StopMonitor,
        start: Instant,
        /// Last few movements, for the log.
        seen: Vec<String>,
        injecting: Box<dyn Fn() -> bool>,
        on_stop: Box<dyn Fn()>,
    }

    extern "C" fn on_event(_proxy: Ptr, kind: u32, ev: Ptr, info: *mut c_void) -> Ptr {
        // Tap-disabled notices use huge type numbers and carry no mouse data.
        if kind < 32 && !ev.is_null() {
            // SAFETY: `info` is the `State` owned by `run`, used only on its thread.
            let s = unsafe { &mut *(info as *mut State) };
            let field = |f| unsafe { CGEventGetIntegerValueField(ev, f) };
            let (dx, dy) = (field(DELTA_X) as f64, field(DELTA_Y) as f64);
            let at = s.start.elapsed().as_secs_f64();
            let acting = (s.injecting)();
            if acting && field(USER_DATA) != super::WINGMAN_EVENT_TAG {
                s.seen.push(format!("{dx},{dy} from {}", field(SOURCE_PID)));
                if s.seen.len() > 8 {
                    s.seen.remove(0);
                }
            }
            if s.monitor.mouse_move(dx, dy, field(USER_DATA), at, acting) {
                eprintln!("[wingman] mouse moved by the person: {}", s.seen.join(" | "));
                s.seen.clear();
                (s.on_stop)();
            }
        }
        ev
    }

    pub fn run(busy: &AtomicBool, injecting: Box<dyn Fn() -> bool>, on_stop: Box<dyn Fn()>) {
        let state = Box::into_raw(Box::new(State {
            monitor: StopMonitor::new(),
            start: Instant::now(),
            seen: Vec::new(),
            injecting,
            on_stop,
        }));
        let mut tap: Ptr = std::ptr::null();
        loop {
            if !busy.load(Ordering::Relaxed) {
                if !tap.is_null() && unsafe { CGEventTapIsEnabled(tap) } {
                    unsafe { CGEventTapEnable(tap, false) };
                    // SAFETY: callbacks only run inside CFRunLoopRunInMode below, on this thread.
                    unsafe { (*state).monitor.reset_for_new_request() };
                }
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            if tap.is_null() {
                // SAFETY: `state` lives as long as this thread, which never returns.
                unsafe {
                    tap = CGEventTapCreate(SESSION_TAP, TAIL_APPEND, LISTEN_ONLY, MOVES, on_event, state.cast());
                    if tap.is_null() {
                        std::thread::sleep(Duration::from_secs(1));
                        continue;
                    }
                    let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
                    CFRunLoopAddSource(CFRunLoopGetCurrent(), src, kCFRunLoopDefaultMode);
                    CFRelease(src);
                }
            }
            unsafe {
                // Also recovers when macOS switches a slow tap off.
                if !CGEventTapIsEnabled(tap) {
                    CGEventTapEnable(tap, true);
                }
                CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.05, 0);
            }
        }
    }
}

/// Esc pressed twice inside a window.
#[derive(Debug, Clone)]
pub struct DoubleEsc {
    pub window: f64,
    last: Option<f64>,
}

impl Default for DoubleEsc {
    fn default() -> Self {
        Self { window: 0.6, last: None }
    }
}

impl DoubleEsc {
    pub fn new(window: f64) -> Self {
        Self { window, last: None }
    }

    /// True on the second press when both presses fall inside `window`.
    pub fn press(&mut self, at: f64) -> bool {
        if let Some(last) = self.last
            && at - last <= self.window
        {
            self.last = None;
            return true;
        }
        self.last = Some(at);
        false
    }

    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// Most one event can add. When Wingman jumps the pointer, the next tiny real movement can report
/// the whole jump; a person moving the mouse makes many events.
const MAX_PER_EVENT: f64 = 15.0;

/// Real mouse movement of about 40 pt. Small jitters are forgotten after a short pause.
#[derive(Debug, Clone)]
pub struct MouseMoveDetector {
    pub threshold: f64,
    pub forget_after: f64,
    travelled: f64,
    last_at: Option<f64>,
}

impl Default for MouseMoveDetector {
    fn default() -> Self {
        Self { threshold: 40.0, forget_after: 0.4, travelled: 0.0, last_at: None }
    }
}

impl MouseMoveDetector {
    pub fn move_by(&mut self, dx: f64, dy: f64, at: f64) -> bool {
        if let Some(last) = self.last_at
            && at - last > self.forget_after
        {
            self.travelled = 0.0;
        }
        self.last_at = Some(at);
        self.travelled += (dx * dx + dy * dy).sqrt().min(MAX_PER_EVENT);
        if self.travelled >= self.threshold {
            self.travelled = 0.0;
            return true;
        }
        false
    }

    pub fn reset(&mut self) {
        self.travelled = 0.0;
        self.last_at = None;
    }
}

/// Combines both detectors with the busy / injecting gates.
#[derive(Debug, Clone)]
pub struct StopMonitor {
    pub esc: DoubleEsc,
    pub mouse: MouseMoveDetector,
}

impl Default for StopMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl StopMonitor {
    pub fn new() -> Self {
        Self { esc: DoubleEsc::default(), mouse: MouseMoveDetector::default() }
    }

    /// Call when a fresh action run starts so earlier movement doesn't count.
    pub fn reset_for_new_request(&mut self) {
        self.mouse.reset();
        self.esc.reset();
    }

    /// A key event. `busy` = a request is in flight. Returns true when the user asked to stop.
    pub fn key(&mut self, keycode: u16, tag: i64, at: f64, busy: bool) -> bool {
        if keycode != KEY_ESCAPE || tag == WINGMAN_EVENT_TAG {
            return false;
        }
        self.esc.press(at) && busy
    }

    /// A relative mouse-move event. `injecting` = the hands are currently injecting
    /// input (click / type / key / scroll / drag). Read-only calls must pass `false`.
    pub fn mouse_move(&mut self, dx: f64, dy: f64, tag: i64, at: f64, injecting: bool) -> bool {
        if tag == WINGMAN_EVENT_TAG || !injecting {
            return false;
        }
        self.mouse.move_by(dx, dy, at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_esc_fires_within_window_when_busy() {
        let mut m = StopMonitor::new();
        assert!(!m.key(KEY_ESCAPE, 0, 10.0, true));
        assert!(m.key(KEY_ESCAPE, 0, 10.3, true));
        // A third press starts a new pair.
        assert!(!m.key(KEY_ESCAPE, 0, 10.4, true));
        assert!(m.key(KEY_ESCAPE, 0, 10.7, true));
    }

    #[test]
    fn double_esc_does_not_fire_when_idle() {
        let mut m = StopMonitor::new();
        assert!(!m.key(KEY_ESCAPE, 0, 1.0, false));
        assert!(!m.key(KEY_ESCAPE, 0, 1.2, false));
    }

    #[test]
    fn double_esc_outside_window_or_other_keys_do_not_fire() {
        let mut m = StopMonitor::new();
        assert!(!m.key(KEY_ESCAPE, 0, 1.0, true));
        assert!(!m.key(KEY_ESCAPE, 0, 1.61, true));
        assert!(!m.key(KEY_ESCAPE, 0, 2.3, true));
        assert!(m.key(KEY_ESCAPE, 0, 2.35, true));
        // key "a" (0) is not Esc
        assert!(!m.key(0, 0, 3.0, true));
        assert!(!m.key(0, 0, 3.1, true));
    }

    #[test]
    fn tagged_esc_events_are_ignored() {
        let mut m = StopMonitor::new();
        assert!(!m.key(KEY_ESCAPE, WINGMAN_EVENT_TAG, 1.0, true));
        assert!(!m.key(KEY_ESCAPE, WINGMAN_EVENT_TAG, 1.1, true));
    }

    #[test]
    fn mouse_fires_after_40px_within_400ms_only_while_injecting() {
        let mut m = StopMonitor::new();
        assert!(!m.mouse_move(15.0, 0.0, 0, 1.0, true));
        assert!(!m.mouse_move(15.0, 0.0, 0, 1.2, true));
        assert!(m.mouse_move(11.0, 0.0, 0, 1.35, true));
    }

    #[test]
    fn one_big_jump_is_not_a_person() {
        let mut m = StopMonitor::new();
        assert!(!m.mouse_move(900.0, 400.0, 0, 1.0, true));
        assert!(!m.mouse_move(1.0, 0.0, 0, 1.1, true));
    }

    #[test]
    fn mouse_never_fires_during_read_only_calls() {
        let mut m = StopMonitor::new();
        for i in 0..100 {
            assert!(!m.mouse_move(50.0, 50.0, 0, 1.0 + i as f64 * 0.01, false));
        }
        // Movement while not injecting does not accumulate for later.
        assert!(!m.mouse_move(39.0, 0.0, 0, 5.0, true));
    }

    #[test]
    fn mouse_jitter_is_forgotten_after_pause() {
        let mut m = StopMonitor::new();
        assert!(!m.mouse_move(15.0, 0.0, 0, 0.9, true));
        assert!(!m.mouse_move(15.0, 0.0, 0, 1.0, true));
        // Pause > 0.4 s resets the accumulated travel.
        assert!(!m.mouse_move(15.0, 0.0, 0, 1.5, true));
        assert!(!m.mouse_move(15.0, 0.0, 0, 1.6, true));
        assert!(m.mouse_move(10.0, 0.0, 0, 1.7, true));
    }

    #[test]
    fn tagged_and_stale_mouse_events_are_ignored_or_reset() {
        let mut m = StopMonitor::new();
        assert!(!m.mouse_move(100.0, 0.0, WINGMAN_EVENT_TAG, 1.0, true));
        assert!(!m.mouse_move(35.0, 0.0, 0, 2.0, true));
        m.reset_for_new_request();
        // Earlier movement doesn't carry into the new request (35 pt was dropped).
        assert!(!m.mouse_move(15.0, 0.0, 0, 2.1, true));
        assert!(!m.mouse_move(15.0, 0.0, 0, 2.2, true));
        assert!(m.mouse_move(15.0, 0.0, 0, 2.3, true));
        // And an earlier Esc doesn't pair with one after reset.
        assert!(!m.key(KEY_ESCAPE, 0, 3.0, true));
        m.reset_for_new_request();
        assert!(!m.key(KEY_ESCAPE, 0, 3.1, true));
        assert!(m.key(KEY_ESCAPE, 0, 3.2, true));
    }

    #[test]
    fn diagonal_movement_uses_euclidean_length() {
        let mut d = MouseMoveDetector::default();
        // 6,8 = 10 each time
        for at in [1.0, 1.1, 1.2] {
            assert!(!d.move_by(6.0, 8.0, at));
        }
        assert!(d.move_by(6.0, 8.0, 1.3));
    }
}
