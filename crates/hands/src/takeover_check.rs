//! Real-event check of mouse takeover: `open -n -a Wingman --args --check-takeover`.
//!
//! Posts mouse-moved events at the pointer's own position, so nothing moves or is clicked. It runs
//! inside the app because macOS only shows mouse events to apps with Accessibility.

/// Runs the check and returns a plain-text report.
pub fn run() -> String {
    let out = std::cell::RefCell::new(String::new());
    let say = |line: String| {
        out.borrow_mut().push_str(&line);
        out.borrow_mut().push('\n');
    };
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};
    use crate::stop::{WINGMAN_EVENT_TAG, watch_mouse};
    use crate::{Hands, Step, mac::MacHands};

    type Ptr = *const c_void;
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point { x: f64, y: f64 }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreate(src: Ptr) -> Ptr;
        fn CGEventGetLocation(ev: Ptr) -> Point;
        fn CGEventCreateMouseEvent(src: Ptr, kind: u32, at: Point, button: u32) -> Ptr;
        fn CGEventSetIntegerValueField(ev: Ptr, field: u32, value: i64);
        fn CGEventPost(tap: u32, ev: Ptr);
        fn CFRelease(p: Ptr);
    }
    // A short real-looking movement: four events of 12 pt.
    let nudge = |tag: i64| for _ in 0..4 { unsafe {
        let here = CGEventCreate(std::ptr::null());
        let ev = CGEventCreateMouseEvent(std::ptr::null(), 5, CGEventGetLocation(here), 0);
        CGEventSetIntegerValueField(ev, 4, 12);
        CGEventSetIntegerValueField(ev, 42, tag);
        CGEventPost(0, ev);
        CFRelease(ev);
        CFRelease(here);
    } };

    let hands = Arc::new(MacHands::new());
    let (busy, acting) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (tx, rx) = mpsc::channel();
    let (a, h) = (acting.clone(), hands.clone());
    watch_mouse(busy.clone(), move || a.load(Ordering::SeqCst), move || {
        h.halt();
        let _ = tx.send(());
    });
    let quiet = |what: &str| {
        let fired = rx.recv_timeout(Duration::from_millis(400)).is_ok();
        say(format!("{}: {what}", if fired { "FAIL" } else { "ok" }));
    };
    nudge(0);
    quiet("ignored while idle");
    busy.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(300));
    nudge(0);
    quiet("ignored while only thinking");
    acting.store(true, Ordering::SeqCst);
    nudge(WINGMAN_EVENT_TAG);
    quiet("ignores Wingman's own mouse events");

    // Detection alone, which needs no Accessibility for the batch.
    let mut seen = Vec::new();
    for _ in 0..20 {
        while rx.try_recv().is_ok() {}
        let t = Instant::now();
        nudge(0);
        if rx.recv_timeout(Duration::from_secs(1)).is_err() {
            say(format!("FAIL: movement was not noticed"));
            return out.take();
        }
        seen.push(t.elapsed().as_secs_f64() * 1000.0);
        std::thread::sleep(Duration::from_millis(30));
    }
    seen.sort_by(f64::total_cmp);
    say(format!("noticed after: median {:.1} ms, worst {:.1} ms (20 runs)", seen[10], seen[19]));

    // Time from the person's movement to a running batch giving up.
    let mut times = Vec::new();
    for _ in 0..20 {
        hands.new_request();
        hands.resume();
        while rx.try_recv().is_ok() {}
        let h = hands.clone();
        let batch = std::thread::spawn(move || {
            let step: Step = serde_json::from_str(r#"{"do":"wait","ms":2000}"#).unwrap();
            let r = h.act(vec![step], false, false);
            (Instant::now(), r.err().map(|e| e.to_string()))
        });
        std::thread::sleep(Duration::from_millis(120));
        let t = Instant::now();
        nudge(0);
        let (end, err) = batch.join().unwrap();
        if err.is_none() || rx.try_recv().is_err() {
            say(format!("FAIL: batch was not stopped by the mouse (batch said: {err:?})"));
            return out.take();
        }
        times.push(end.duration_since(t).as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    say(format!("stop after movement: median {:.1} ms, worst {:.1} ms (20 runs)", times[10], times[19]));
    out.take()
}
