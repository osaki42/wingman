//! A WebSocket over macOS's own networking, so no extra library is needed.

use std::ffi::{CString, c_char, c_int, c_void};

pub enum Event {
    Message(Vec<u8>),
    Closed(String),
}

type Callback = Box<dyn Fn(Event) + Send>;

unsafe extern "C" {
    fn wing_ws_open(url: *const c_char, key: *const c_char, cb: extern "C" fn(*mut c_void, c_int, *const u8, usize), ctx: *mut c_void) -> *mut c_void;
    fn wing_ws_send(handle: *mut c_void, bytes: *const u8, len: usize);
    fn wing_ws_close(handle: *mut c_void);
}

pub struct Socket {
    handle: *mut c_void,
    ctx: *mut Callback,
}

// SAFETY: the handle is an NSURLSession task wrapper, which may be used from any thread.
unsafe impl Send for Socket {}

extern "C" fn deliver(ctx: *mut c_void, closed: c_int, bytes: *const u8, len: usize) {
    // SAFETY: `ctx` is the boxed callback, freed only after wing_ws_close has ended all calls.
    let callback = unsafe { &*(ctx as *const Callback) };
    let data = if bytes.is_null() || len == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(bytes, len) }.to_vec() };
    callback(if closed != 0 { Event::Closed(String::from_utf8_lossy(&data).into_owned()) } else { Event::Message(data) });
}

impl Socket {
    /// `key` goes in the request header, never in the address.
    pub fn open(url: &str, key: &str, on_event: Callback) -> Option<Self> {
        let (url, key) = (CString::new(url).ok()?, CString::new(key).ok()?);
        let ctx = Box::into_raw(Box::new(on_event));
        let handle = unsafe { wing_ws_open(url.as_ptr(), key.as_ptr(), deliver, ctx.cast()) };
        Some(Self { handle, ctx })
    }

    pub fn send(&self, text: &str) {
        unsafe { wing_ws_send(self.handle, text.as_ptr(), text.len()) }
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        unsafe {
            wing_ws_close(self.handle);
            drop(Box::from_raw(self.ctx));
        }
    }
}
