//! macOS hands: Accessibility (AXUIElement) tree + CGEvent input + screen capture.
//!
//! Ported from `the first Swift version, WingmanCore/{AXEyes,CGHands,ScreenShot}.swift`
//! and the approval/halt pipeline from `Engine.swift`. The AX/CG bindings are
//! plain `extern "C"` declarations against the system frameworks; CoreFoundation
//! types are handled through a small owned-pointer wrapper (`Cf`).

#![allow(non_snake_case)]

use std::collections::HashSet;
use std::ffi::{CString, c_char, c_int, c_void};
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use crate::timing::{self, Event as Perf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::stop::WINGMAN_EVENT_TAG;
use crate::{ApprovalRequest, Approver, Hands, UiState, VERSION};
use wingman_core::contract::{
    ActResult, AppInfo, Element, ErrorCode, FocusContext, ImageData, Screen, SeeResult, Status,
    Step, StepResult, WingError,
};
use wingman_core::safety::{self, FreedomLevel};

// ---------------------------------------------------------------------------
// Raw FFI: CoreFoundation / ApplicationServices (AX) / CoreGraphics
// ---------------------------------------------------------------------------

type CFTypeRef = *const c_void;
type AXElem = *const c_void;

const UTF8: u32 = 0x0800_0100;
const AX_SUCCESS: c_int = 0;
const AX_API_DISABLED: c_int = -25211;
const AX_NO_VALUE: c_int = -25212;

const AX_VALUE_CGPOINT: u32 = 1;
const AX_VALUE_CGSIZE: u32 = 2;
const AX_VALUE_AXERROR: u32 = 5;

const CF_NUMBER_SINT64: c_int = 4;
const CF_NUMBER_DOUBLE: c_int = 13;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGSize {
    w: f64,
    h: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[repr(C)]
struct CFArrayCallBacks {
    version: isize,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
    equal: *const c_void,
    hash: *const c_void,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFStringCreateWithCString(alloc: *const c_void, s: *const c_char, enc: u32) -> CFTypeRef;
    fn CFStringGetLength(s: CFTypeRef) -> isize;
    fn CFStringGetMaximumSizeForEncoding(len: isize, enc: u32) -> isize;
    fn CFStringGetCString(s: CFTypeRef, buf: *mut c_char, size: isize, enc: u32) -> u8;
    fn CFArrayGetCount(a: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(a: CFTypeRef, idx: isize) -> CFTypeRef;
    fn CFArrayCreate(
        alloc: *const c_void,
        values: *const CFTypeRef,
        num: isize,
        callbacks: *const c_void,
    ) -> CFTypeRef;
    fn CFNumberGetValue(n: CFTypeRef, ty: c_int, out: *mut c_void) -> u8;
    fn CFNumberIsFloatType(n: CFTypeRef) -> u8;
    fn CFBooleanGetValue(b: CFTypeRef) -> u8;
    fn CFDictionaryGetValue(d: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> u8;
    static kCFBooleanTrue: CFTypeRef;
    static kCFTypeArrayCallBacks: CFArrayCallBacks;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXUIElementCreateApplication(pid: c_int) -> AXElem;
    fn AXUIElementCreateSystemWide() -> AXElem;
    fn AXUIElementSetMessagingTimeout(el: AXElem, timeout: f32) -> c_int;
    fn AXUIElementCopyAttributeValue(
        el: AXElem,
        attr: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> c_int;
    fn AXUIElementCopyMultipleAttributeValues(
        el: AXElem,
        attrs: CFTypeRef,
        options: usize,
        values: *mut CFTypeRef,
    ) -> c_int;
    fn AXUIElementCopyActionNames(el: AXElem, names: *mut CFTypeRef) -> c_int;
    fn AXUIElementPerformAction(el: AXElem, action: CFTypeRef) -> c_int;
    fn AXUIElementSetAttributeValue(el: AXElem, attr: CFTypeRef, value: CFTypeRef) -> c_int;
    fn AXUIElementCopyElementAtPosition(
        el: AXElem,
        x: f32,
        y: f32,
        out: *mut AXElem,
    ) -> c_int;
    fn AXValueGetType(v: CFTypeRef) -> u32;
    fn AXValueGetValue(v: CFTypeRef, ty: u32, out: *mut c_void) -> u8;
    fn AXValueGetTypeID() -> usize;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceCreate(state: i32) -> CFTypeRef;
    fn CGEventSourceSetUserData(src: CFTypeRef, data: i64);
    fn CGEventCreateMouseEvent(
        src: CFTypeRef,
        ty: u32,
        pos: CGPoint,
        button: u32,
    ) -> CFTypeRef;
    fn CGEventCreateKeyboardEvent(src: CFTypeRef, key: u16, down: u8) -> CFTypeRef;
    fn CGEventCreateScrollWheelEvent2(
        src: CFTypeRef,
        units: u32,
        count: u32,
        w1: i32,
        w2: i32,
        w3: i32,
    ) -> CFTypeRef;
    fn CGEventSetFlags(ev: CFTypeRef, flags: u64);
    fn CGEventKeyboardSetUnicodeString(ev: CFTypeRef, len: usize, s: *const u16);
    fn CGEventSetIntegerValueField(ev: CFTypeRef, field: u32, value: i64);
    fn CGEventPost(tap: u32, ev: CFTypeRef);
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGPreflightScreenCaptureAccess() -> u8;
    fn CGWindowListCopyWindowInfo(option: u32, rel: u32) -> CFTypeRef;
    fn CGRectMakeWithDictionaryRepresentation(dict: CFTypeRef, rect: *mut CGRect) -> u8;
    static kCGWindowLayer: CFTypeRef;
    static kCGWindowOwnerPID: CFTypeRef;
    static kCGWindowNumber: CFTypeRef;
    static kCGWindowBounds: CFTypeRef;
}

// CGEvent constants (CoreGraphics/CGEventTypes.h)
const EV_LEFT_DOWN: u32 = 1;
const EV_LEFT_UP: u32 = 2;
const EV_RIGHT_DOWN: u32 = 3;
const EV_RIGHT_UP: u32 = 4;
const EV_MOUSE_MOVED: u32 = 5;
const EV_LEFT_DRAGGED: u32 = 6;
const BTN_LEFT: u32 = 0;
const BTN_RIGHT: u32 = 1;
const FIELD_CLICK_STATE: u32 = 1;
const FIELD_USER_DATA: u32 = 42;
const TAP_HID: u32 = 0;
const SOURCE_HID: i32 = 1;
const FLAG_SHIFT: u64 = 1 << 17;
const FLAG_CTRL: u64 = 1 << 18;
const FLAG_OPT: u64 = 1 << 19;
const FLAG_CMD: u64 = 1 << 20;
const FLAG_FN: u64 = 1 << 23;

// ---------------------------------------------------------------------------
// Owned CoreFoundation pointer
// ---------------------------------------------------------------------------

struct Cf(CFTypeRef);

impl Cf {
    /// Takes ownership of a +1 pointer (Create/Copy/Retain).
    fn new(p: CFTypeRef) -> Option<Self> {
        if p.is_null() { None } else { Some(Self(p)) }
    }
    /// Retains a borrowed pointer.
    unsafe fn retain_borrowed(p: CFTypeRef) -> Option<Self> {
        if p.is_null() {
            None
        } else {
            Self::new(unsafe { CFRetain(p) })
        }
    }
    fn ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Clone for Cf {
    fn clone(&self) -> Self {
        Self(unsafe { CFRetain(self.0) })
    }
}

impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

unsafe impl Send for Cf {}
unsafe impl Sync for Cf {}

fn cfstr(s: &str) -> Option<Cf> {
    let c = CString::new(s).ok()?;
    Cf::new(unsafe { CFStringCreateWithCString(ptr::null(), c.as_ptr(), UTF8) })
}

unsafe fn cf_to_string(p: CFTypeRef) -> Option<String> {
    if p.is_null() || unsafe { CFGetTypeID(p) } != unsafe { CFStringGetTypeID() } {
        return None;
    }
    let len = unsafe { CFStringGetLength(p) };
    let max = unsafe { CFStringGetMaximumSizeForEncoding(len, UTF8) };
    if max < 0 {
        return None;
    }
    let mut buf = vec![0u8; max as usize + 1];
    let ok = unsafe { CFStringGetCString(p, buf.as_mut_ptr() as *mut c_char, buf.len() as isize, UTF8) };
    if ok == 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Some(String::from_utf8_lossy(&buf[..end]).into_owned())
}

unsafe fn cf_bool(p: CFTypeRef) -> Option<bool> {
    if p.is_null() || unsafe { CFGetTypeID(p) } != unsafe { CFBooleanGetTypeID() } {
        return None;
    }
    Some(unsafe { CFBooleanGetValue(p) } != 0)
}

unsafe fn cf_number_string(p: CFTypeRef) -> Option<String> {
    if p.is_null() || unsafe { CFGetTypeID(p) } != unsafe { CFNumberGetTypeID() } {
        return None;
    }
    if unsafe { CFNumberIsFloatType(p) } != 0 {
        let mut d = 0f64;
        if unsafe { CFNumberGetValue(p, CF_NUMBER_DOUBLE, &mut d as *mut f64 as *mut c_void) } != 0 {
            if d.fract() == 0.0 && d.abs() < 1e15 {
                return Some(format!("{}", d as i64));
            }
            return Some(format!("{d}"));
        }
    } else {
        let mut i: i64 = 0;
        if unsafe { CFNumberGetValue(p, CF_NUMBER_SINT64, &mut i as *mut i64 as *mut c_void) } != 0 {
            return Some(i.to_string());
        }
    }
    None
}

unsafe fn cf_array_items(p: CFTypeRef) -> Vec<Cf> {
    if p.is_null() || unsafe { CFGetTypeID(p) } != unsafe { CFArrayGetTypeID() } {
        return Vec::new();
    }
    let n = unsafe { CFArrayGetCount(p) };
    let mut out = Vec::with_capacity(n.max(0) as usize);
    for i in 0..n {
        let item = unsafe { CFArrayGetValueAtIndex(p, i) };
        if let Some(c) = unsafe { Cf::retain_borrowed(item) } {
            out.push(c);
        }
    }
    out
}

fn cf_point(p: CFTypeRef) -> Option<CGPoint> {
    if p.is_null()
        || unsafe { CFGetTypeID(p) } != unsafe { AXValueGetTypeID() }
        || unsafe { AXValueGetType(p) } != AX_VALUE_CGPOINT
    {
        return None;
    }
    let mut pt = CGPoint::default();
    if unsafe { AXValueGetValue(p, AX_VALUE_CGPOINT, &mut pt as *mut CGPoint as *mut c_void) } != 0 {
        Some(pt)
    } else {
        None
    }
}

fn cf_size(p: CFTypeRef) -> Option<CGSize> {
    if p.is_null()
        || unsafe { CFGetTypeID(p) } != unsafe { AXValueGetTypeID() }
        || unsafe { AXValueGetType(p) } != AX_VALUE_CGSIZE
    {
        return None;
    }
    let mut sz = CGSize::default();
    if unsafe { AXValueGetValue(p, AX_VALUE_CGSIZE, &mut sz as *mut CGSize as *mut c_void) } != 0 {
        Some(sz)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// AX attribute reading
// ---------------------------------------------------------------------------

const ATTRS: [&str; 15] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXDescription",
    "AXValue",
    "AXPlaceholderValue",
    "AXHelp",
    "AXPosition",
    "AXSize",
    "AXEnabled",
    "AXFocused",
    "AXChildren",
    "AXMinimized",
    "AXIdentifier",
    "AXSelected",
];

const MAX_ELEMENTS: usize = 250;
const MAX_NODES: usize = 4000;
const MAX_DEPTH: usize = 30;
const MAX_LABEL_CHARS: usize = 120;
const TIME_BUDGET: Duration = Duration::from_millis(2500);

#[derive(Default)]
struct Attrs {
    role: String,
    subrole: String,
    title: String,
    desc: String,
    placeholder: String,
    help: String,
    ident: String,
    value: Option<Cf>,
    pos: Option<CGPoint>,
    size: Option<CGSize>,
    enabled: bool,
    focused: bool,
    minimized: bool,
    selected: bool,
    children: Vec<Cf>,
}

fn copy_attr(el: AXElem, name: &str) -> Option<Cf> {
    let key = cfstr(name)?;
    let mut out: CFTypeRef = ptr::null();
    let err = unsafe { AXUIElementCopyAttributeValue(el, key.ptr(), &mut out) };
    if err == AX_SUCCESS { Cf::new(out) } else { None }
}

fn copy_attr_err(el: AXElem, name: &str) -> (c_int, Option<Cf>) {
    let Some(key) = cfstr(name) else {
        return (-1, None);
    };
    let mut out: CFTypeRef = ptr::null();
    let err = unsafe { AXUIElementCopyAttributeValue(el, key.ptr(), &mut out) };
    if err == AX_SUCCESS { (err, Cf::new(out)) } else { (err, None) }
}

fn is_absent_value(p: CFTypeRef) -> bool {
    if p.is_null() {
        return true;
    }
    unsafe {
        CFGetTypeID(p) == AXValueGetTypeID() && AXValueGetType(p) == AX_VALUE_AXERROR
    }
}

/// One IPC round-trip for all 15 attributes, falling back to per-attribute reads.
fn read_attrs(el: AXElem) -> Option<Attrs> {
    let mut vals: Vec<Option<Cf>> = Vec::with_capacity(ATTRS.len());
    let mut batch_ok = false;
    unsafe {
        let mut keys: Vec<Cf> = Vec::with_capacity(ATTRS.len());
        let mut all_keys = true;
        for name in ATTRS {
            match cfstr(name) {
                Some(k) => keys.push(k),
                None => {
                    all_keys = false;
                    break;
                }
            }
        }
        if all_keys {
            let ptrs: Vec<CFTypeRef> = keys.iter().map(|k| k.ptr()).collect();
            let arr = CFArrayCreate(
                ptr::null(),
                ptrs.as_ptr(),
                ptrs.len() as isize,
                &raw const kCFTypeArrayCallBacks as *const c_void,
            );
            if let Some(arr) = Cf::new(arr) {
                let mut out: CFTypeRef = ptr::null();
                let err = AXUIElementCopyMultipleAttributeValues(el, arr.ptr(), 0, &mut out);
                if err == AX_SUCCESS
                    && let Some(out) = Cf::new(out)
                    && CFGetTypeID(out.ptr()) == CFArrayGetTypeID()
                    && CFArrayGetCount(out.ptr()) == ATTRS.len() as isize
                {
                    for i in 0..ATTRS.len() as isize {
                        let item = CFArrayGetValueAtIndex(out.ptr(), i);
                        if is_absent_value(item) {
                            vals.push(None);
                        } else {
                            vals.push(Cf::retain_borrowed(item));
                        }
                    }
                    batch_ok = true;
                }
            }
        }
    }
    if !batch_ok {
        vals.clear();
        for name in ATTRS {
            match copy_attr(el, name) {
                Some(v) if !is_absent_value(v.ptr()) => vals.push(Some(v)),
                _ => vals.push(None),
            }
        }
    }
    Some(attrs_from_values(&vals))
}

fn attrs_from_values(v: &[Option<Cf>]) -> Attrs {
    let p = |i: usize| -> CFTypeRef {
        v.get(i).and_then(|c| c.as_ref()).map(|c| c.ptr()).unwrap_or(ptr::null())
    };
    let s = |i: usize| -> String {
        let ptr = p(i);
        if ptr.is_null() { String::new() } else { unsafe { cf_to_string(ptr) }.unwrap_or_default() }
    };
    let b = |i: usize, default: bool| -> bool {
        let ptr = p(i);
        if ptr.is_null() { default } else { unsafe { cf_bool(ptr) }.unwrap_or(default) }
    };
    let mut a = Attrs {
        role: s(0),
        subrole: s(1),
        title: s(2),
        desc: s(3),
        value: v.get(4).and_then(|c| c.clone()),
        placeholder: s(5),
        help: s(6),
        pos: cf_point(p(7)),
        size: cf_size(p(8)),
        enabled: b(9, true),
        focused: b(10, false),
        children: Vec::new(),
        minimized: b(12, false),
        ident: s(13),
        selected: b(14, false),
    };
    if !p(11).is_null() {
        a.children = unsafe { cf_array_items(p(11)) };
    }
    a
}

// ---------------------------------------------------------------------------
// Element shaping (pure helpers, unit-tested)
// ---------------------------------------------------------------------------

const INTERACTIVE: &[&str] = &[
    "button", "link", "checkbox", "radio", "popup", "combobox", "menubutton", "menuitem",
    "menubaritem", "slider", "switch", "disclosure", "incrementor", "colorwell", "tab",
];
const INPUTS: &[&str] = &["textfield", "textarea", "secure", "searchfield"];
const LEAVES: &[&str] = &[
    "button", "link", "checkbox", "radio", "popup", "menubutton", "textfield", "textarea",
    "secure", "searchfield", "combobox", "slider", "switch", "text",
];

fn short_role(role: &str, subrole: &str) -> String {
    match subrole {
        "AXSecureTextField" => return "secure".into(),
        "AXSearchField" => return "searchfield".into(),
        "AXSwitch" => return "switch".into(),
        _ => {}
    }
    let r = role.strip_prefix("AX").unwrap_or(role);
    match r {
        "StaticText" => "text".into(),
        "RadioButton" => "radio".into(),
        "PopUpButton" => "popup".into(),
        "DisclosureTriangle" => "disclosure".into(),
        other => other.to_lowercase(),
    }
}

fn is_control_char(c: char) -> bool {
    c.is_control()
}

fn clean_label(s: &str) -> String {
    let flat: String = s.chars().map(|c| if is_control_char(c) { ' ' } else { c }).collect();
    let t = flat.trim();
    if t.chars().count() > MAX_LABEL_CHARS {
        t.chars().take(MAX_LABEL_CHARS).collect()
    } else {
        t.to_string()
    }
}

fn label_for(a: &Attrs, role: &str) -> String {
    for s in [&a.title, &a.desc] {
        let c = clean_label(s);
        if !c.is_empty() {
            return c;
        }
    }
    if role == "text" || role == "heading" {
        if let Some(v) = a.value.as_ref().and_then(|v| unsafe { cf_to_string(v.ptr()) }) {
            let c = clean_label(&v);
            if !c.is_empty() {
                return c;
            }
        }
    }
    if INPUTS.contains(&role) || role == "combobox" {
        for s in [&a.placeholder, &a.help] {
            let c = clean_label(s);
            if !c.is_empty() {
                return c;
            }
        }
        return String::new();
    }
    let h = clean_label(&a.help);
    if !h.is_empty() {
        return h;
    }
    if INTERACTIVE.contains(&role) && !a.ident.is_empty() {
        return clean_label(&a.ident);
    }
    String::new()
}

/// What a field holds, line breaks included, so a document can be read and checked as text.
fn clean_text(s: &str) -> String {
    const MAX: usize = 1500;
    let kept: String = s.replace("\r\n", "\n").replace('\r', "\n").chars().filter(|c| *c == '\n' || !is_control_char(*c)).collect();
    let kept = kept.trim_end_matches(' ');
    if kept.trim().is_empty() {
        return String::new();
    }
    if kept.chars().count() > MAX { kept.chars().take(MAX).collect::<String>() + "…" } else { kept.to_string() }
}

fn value_string(v: Option<&Cf>, role: &str) -> Option<String> {
    let c = v?;
    let p = c.ptr();
    if let Some(s) = unsafe { cf_to_string(p) } {
        let c = if INPUTS.contains(&role) { clean_text(&s) } else { clean_label(&s) };
        return if c.is_empty() { None } else { Some(c) };
    }
    if let Some(b) = unsafe { cf_bool(p) } {
        if matches!(role, "checkbox" | "switch" | "radio") {
            return Some(if b { "on" } else { "off" }.into());
        }
        return Some(b.to_string());
    }
    if let Some(n) = unsafe { cf_number_string(p) } {
        if matches!(role, "checkbox" | "switch" | "radio") {
            return Some(match n.as_str() {
                "0" => "off".into(),
                "1" => "on".into(),
                _ => "mixed".into(),
            });
        }
        return Some(n);
    }
    None
}

fn alt_labels(a: &Attrs, label: &str) -> Vec<String> {
    let mut out = Vec::new();
    for s in [&a.title, &a.desc, &a.help] {
        let c = clean_label(s);
        if !c.is_empty() && c != label && !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

fn frame_rect(a: &Attrs) -> Option<CGRect> {
    match (a.pos, a.size) {
        (Some(p), Some(s)) => Some(CGRect { x: p.x, y: p.y, w: s.w, h: s.h }),
        _ => None,
    }
}

fn rects_intersect(a: &CGRect, b: &CGRect) -> bool {
    if a.w <= 0.0 || a.h <= 0.0 || b.w <= 0.0 || b.h <= 0.0 {
        return false;
    }
    a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y
}

fn child_text(kids: &[Cf]) -> Option<String> {
    for k in kids.iter().take(6) {
        for attr in ["AXValue", "AXTitle", "AXDescription"] {
            if let Some(v) = copy_attr(k.ptr(), attr)
                && let Some(s) = unsafe { cf_to_string(v.ptr()) }
            {
                let c = clean_label(&s);
                if !c.is_empty() {
                    return Some(c);
                }
            }
        }
    }
    None
}

fn round_i32(v: f64) -> i32 {
    v.round() as i32
}

// ---------------------------------------------------------------------------
// Key parsing (ANSI US layout, ported from Keys.swift)
// ---------------------------------------------------------------------------

const MOD_CMD: u8 = 1;
const MOD_SHIFT: u8 = 2;
const MOD_OPT: u8 = 4;
const MOD_CTRL: u8 = 8;
const MOD_FN: u8 = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
struct KeyCombo {
    keycode: u16,
    mods: u8,
    name: String,
}

impl KeyCombo {
    #[allow(dead_code)]
    fn is_return(&self) -> bool {
        self.name == "return" || self.name == "enter"
    }
    #[allow(dead_code)]
    fn is_delete(&self) -> bool {
        self.name == "delete" || self.name == "forwarddelete"
    }
    fn enters_text(&self) -> bool {
        safety::key_enters_text(&self.name, self.mods & (MOD_CMD | MOD_CTRL) != 0, self.mods & MOD_SHIFT != 0)
    }
    fn description(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.mods & MOD_CMD != 0 {
            parts.push("cmd");
        }
        if self.mods & MOD_SHIFT != 0 {
            parts.push("shift");
        }
        if self.mods & MOD_OPT != 0 {
            parts.push("opt");
        }
        if self.mods & MOD_CTRL != 0 {
            parts.push("ctrl");
        }
        if self.mods & MOD_FN != 0 {
            parts.push("fn");
        }
        parts.push(&self.name);
        parts.join("+")
    }
    fn flags(&self) -> u64 {
        let mut f = 0u64;
        if self.mods & MOD_CMD != 0 {
            f |= FLAG_CMD;
        }
        if self.mods & MOD_SHIFT != 0 {
            f |= FLAG_SHIFT;
        }
        if self.mods & MOD_OPT != 0 {
            f |= FLAG_OPT;
        }
        if self.mods & MOD_CTRL != 0 {
            f |= FLAG_CTRL;
        }
        if self.mods & MOD_FN != 0 {
            f |= FLAG_FN;
        }
        f
    }
}

fn named_key(name: &str) -> Option<u16> {
    Some(match name {
        "a" => 0, "s" => 1, "d" => 2, "f" => 3, "h" => 4, "g" => 5, "z" => 6, "x" => 7, "c" => 8,
        "v" => 9, "b" => 11, "q" => 12, "w" => 13, "e" => 14, "r" => 15, "y" => 16, "t" => 17,
        "1" => 18, "2" => 19, "3" => 20, "4" => 21, "6" => 22, "5" => 23, "=" => 24, "9" => 25,
        "7" => 26, "-" => 27, "8" => 28, "0" => 29, "]" => 30, "o" => 31, "u" => 32, "[" => 33,
        "i" => 34, "p" => 35, "l" => 37, "j" => 38, "'" => 39, "k" => 40, ";" => 41, "\\" => 42,
        "," => 43, "/" => 44, "n" => 45, "m" => 46, "." => 47, "`" => 50, "return" => 36,
        "tab" => 48, "space" => 49, "delete" => 51, "escape" => 53, "enter" => 76,
        "forwarddelete" => 117, "home" => 115, "end" => 119, "pageup" => 116, "pagedown" => 121,
        "left" => 123, "right" => 124, "down" => 125, "up" => 126, "f1" => 122, "f2" => 120,
        "f3" => 99, "f4" => 118, "f5" => 96, "f6" => 97, "f7" => 98, "f8" => 100, "f9" => 101,
        "f10" => 109, "f11" => 103, "f12" => 111, "f13" => 105, "f14" => 107, "f15" => 113,
        "f16" => 106, "f17" => 64, "f18" => 79, "f19" => 80, "f20" => 90,
        _ => return None,
    })
}

fn key_alias(name: &str) -> &str {
    match name {
        "ret" => "return",
        "esc" => "escape",
        "backspace" => "delete",
        "bksp" => "delete",
        "del" => "forwarddelete",
        "fwddelete" => "forwarddelete",
        "pgup" => "pageup",
        "pgdn" => "pagedown",
        "minus" => "-",
        "equals" => "=",
        "comma" => ",",
        "period" => ".",
        "slash" => "/",
        "backslash" => "\\",
        "semicolon" => ";",
        "quote" => "'",
        "grave" => "`",
        "leftbracket" => "[",
        "rightbracket" => "]",
        "arrowup" => "up",
        "arrowdown" => "down",
        "arrowleft" => "left",
        "arrowright" => "right",
        other => other,
    }
}

fn key_mod(name: &str) -> Option<u8> {
    Some(match name {
        "cmd" | "command" | "meta" | "super" | "⌘" => MOD_CMD,
        "shift" | "⇧" => MOD_SHIFT,
        "opt" | "option" | "alt" | "⌥" => MOD_OPT,
        "ctrl" | "control" | "⌃" => MOD_CTRL,
        "fn" => MOD_FN,
        _ => return None,
    })
}

fn bad_request(msg: impl Into<String>) -> WingError {
    WingError::new(ErrorCode::BadRequest, msg)
}

fn parse_key(text: &str) -> Result<KeyCombo, WingError> {
    let raw = text.trim().to_lowercase();
    if raw.is_empty() {
        return Err(bad_request("Empty key combo"));
    }
    let mut tokens: Vec<String> = if raw == "+" {
        vec!["+".into()]
    } else if raw.ends_with("++") {
        let head = &raw[..raw.len() - 2];
        let mut t: Vec<String> = head.split('+').map(str::to_string).collect();
        t.push("+".into());
        t
    } else {
        raw.split('+').map(str::to_string).collect()
    };
    let key_token = tokens.pop().filter(|k| !k.is_empty()).ok_or_else(|| {
        bad_request(format!("Bad key combo “{text}”"))
    })?;
    let mut mods = 0u8;
    for t in &tokens {
        let m = key_mod(t.trim())
            .ok_or_else(|| bad_request(format!("Unknown modifier “{t}” in “{text}”")))?;
        mods |= m;
    }
    let mut key = key_token.trim().to_string();
    if key == "+" {
        key = "=".into();
        mods |= MOD_SHIFT;
    }
    let key = key_alias(&key).to_string();
    let keycode = named_key(&key)
        .ok_or_else(|| bad_request(format!("Unknown key “{key}” in “{text}”")))?;
    Ok(KeyCombo { keycode, mods, name: key })
}

// ---------------------------------------------------------------------------
// Running apps (NSWorkspace) and window list (CGWindowList)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RawApp {
    pid: i32,
    name: String,
    bundle_id: String,
    regular: bool,
    prohibited: bool,
    frontmost: bool,
}

fn raw_running_apps() -> Vec<RawApp> {
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::{NSApplicationActivationPolicy, NSWorkspace};

    autoreleasepool(|_| {
        let ws = NSWorkspace::sharedWorkspace();
        let front_pid = ws.frontmostApplication().map(|a| a.processIdentifier());
        let apps = ws.runningApplications();
        let mut out = Vec::new();
        for app in apps.to_vec() {
            let policy = app.activationPolicy();
            let pid = app.processIdentifier();
            let name = app.localizedName().map(|s| s.to_string()).unwrap_or_else(|| "?".into());
            let bundle_id = app.bundleIdentifier().map(|s| s.to_string()).unwrap_or_default();
            out.push(RawApp {
                pid,
                name,
                bundle_id,
                regular: policy == NSApplicationActivationPolicy::Regular,
                prohibited: policy == NSApplicationActivationPolicy::Prohibited,
                frontmost: Some(pid) == front_pid,
            });
        }
        out
    })
}

fn own_pid() -> i32 {
    std::process::id() as i32
}

fn screen_size() -> (i32, i32) {
    unsafe {
        let b = CGDisplayBounds(CGMainDisplayID());
        (b.w.round() as i32, b.h.round() as i32)
    }
}

/// Layer-0 on-screen windows front to back: (pid, window number, frame).
fn onscreen_windows() -> Vec<(i32, u32, CGRect)> {
    let mut out = Vec::new();
    let list = unsafe { CGWindowListCopyWindowInfo(1 | 16, 0) }; // OptionOnScreenOnly | ExcludeDesktopElements
    let Some(list) = Cf::new(list) else {
        return out;
    };
    for item in unsafe { cf_array_items(list.ptr()) } {
        let d = item.ptr();
        unsafe {
            let layer = CFDictionaryGetValue(d, kCGWindowLayer);
            let Some(layer) = cf_number_string(layer) else { continue };
            if layer != "0" {
                continue;
            }
            let Some(pid) = cf_number_string(CFDictionaryGetValue(d, kCGWindowOwnerPID))
                .and_then(|s| s.parse::<i32>().ok())
            else {
                continue;
            };
            let Some(num) = cf_number_string(CFDictionaryGetValue(d, kCGWindowNumber))
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            let mut rect = CGRect::default();
            if CGRectMakeWithDictionaryRepresentation(
                CFDictionaryGetValue(d, kCGWindowBounds),
                &mut rect as *mut CGRect,
            ) == 0
            {
                continue;
            }
            out.push((pid, num, rect));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// CGEvent input
// ---------------------------------------------------------------------------

const WINGMAN_TAG: i64 = WINGMAN_EVENT_TAG;

/// After an input, how long the person's mouse movement still counts as taking over. Covers the
/// pause between two steps.
const TAKEOVER_LINGER: Duration = Duration::from_millis(500);

/// When the hands are, or last were, putting input into the Mac.
#[derive(Default)]
struct Injecting {
    now: AtomicBool,
    ended: Mutex<Option<Instant>>,
}

impl Injecting {
    fn active(&self) -> bool {
        self.now.load(Ordering::SeqCst)
            || self
                .ended
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some_and(|t| t.elapsed() < TAKEOVER_LINGER)
    }
    /// A new request: input from the last one no longer counts.
    fn forget(&self) {
        *self.ended.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

struct InjectGuard<'a>(&'a Injecting);
impl<'a> InjectGuard<'a> {
    fn new(a: &'a Injecting) -> Self {
        a.now.store(true, Ordering::SeqCst);
        Self(a)
    }
}
impl Drop for InjectGuard<'_> {
    fn drop(&mut self) {
        *self.0.ended.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        self.0.now.store(false, Ordering::SeqCst);
    }
}

fn new_source() -> Option<Cf> {
    let src = Cf::new(unsafe { CGEventSourceCreate(SOURCE_HID) })?;
    unsafe { CGEventSourceSetUserData(src.ptr(), WINGMAN_TAG) };
    Some(src)
}

fn src_ptr(s: &Option<Cf>) -> CFTypeRef {
    s.as_ref().map(|c| c.ptr()).unwrap_or(ptr::null())
}

fn post_own(ev: Option<Cf>) {
    if let Some(ev) = ev {
        unsafe {
            CGEventSetIntegerValueField(ev.ptr(), FIELD_USER_DATA, WINGMAN_TAG);
            CGEventPost(TAP_HID, ev.ptr());
        }
    }
}

/// Text, clicks and scrolls: no modifier held. Events otherwise inherit the last shortcut's keys,
/// so words typed after cmd+a would arrive as cmd+letters and vanish.
fn post_plain(ev: Option<Cf>) {
    if let Some(ev) = &ev {
        unsafe { CGEventSetFlags(ev.ptr(), 0) };
    }
    post_own(ev);
}

fn pause_ms(ms: u64) {
    thread::sleep(Duration::from_millis(ms));
}

static LAST_CLICK: std::sync::Mutex<Option<(std::time::Instant, f32, f32)>> = std::sync::Mutex::new(None);

fn show_click((x,y): (f64,f64)) {
    if let Ok(mut slot) = LAST_CLICK.lock() {
        *slot = Some((std::time::Instant::now(),x as f32,y as f32));
    }
}

pub fn recent_click() -> Option<(f32,f32)> {
    let (at,x,y) = (*LAST_CLICK.lock().ok()?)?;
    (at.elapsed().as_millis() < 750).then_some((x,y))
}

/// The capsule lets clicks through while this is alive, so Wingman can't press its own buttons.
struct CapsuleThrough;
unsafe extern "C" {
    fn wing_capsule_through(on: bool);
}
impl CapsuleThrough {
    fn new() -> Self {
        unsafe { wing_capsule_through(true) };
        pause_ms(10);
        Self
    }
}
impl Drop for CapsuleThrough {
    fn drop(&mut self) {
        // The last event is still on its way to the app.
        pause_ms(30);
        unsafe { wing_capsule_through(false) };
    }
}

fn inject_click(x: f64, y: f64, right: bool, count: u32, should_stop: &dyn Fn() -> bool) -> Result<(), WingError> {
    let _through = CapsuleThrough::new();
    let src = new_source();
    let p = CGPoint { x, y };
    post_plain(Cf::new(unsafe {
        CGEventCreateMouseEvent(src_ptr(&src), EV_MOUSE_MOVED, p, BTN_LEFT)
    }));
    pause_ms(30);
    let (down, up, button) = if right {
        (EV_RIGHT_DOWN, EV_RIGHT_UP, BTN_RIGHT)
    } else {
        (EV_LEFT_DOWN, EV_LEFT_UP, BTN_LEFT)
    };
    for n in 1..=count.clamp(1, 3) {
        if should_stop() {
            return Err(WingError::new(ErrorCode::Halted, "Stopped before clicking."));
        }
        let d = Cf::new(unsafe { CGEventCreateMouseEvent(src_ptr(&src), down, p, button) });
        if let Some(d) = &d {
            unsafe { CGEventSetIntegerValueField(d.ptr(), FIELD_CLICK_STATE, n as i64) };
        }
        timing::input(Perf::Click);
        post_plain(d);
        show_click((x,y));
        pause_ms(20);
        let u = Cf::new(unsafe { CGEventCreateMouseEvent(src_ptr(&src), up, p, button) });
        if let Some(u) = &u {
            unsafe { CGEventSetIntegerValueField(u.ptr(), FIELD_CLICK_STATE, n as i64) };
        }
        post_plain(u);
        pause_ms(40);
    }
    Ok(())
}

fn inject_key(combo: &KeyCombo) -> Result<(), WingError> {
    let src = new_source();
    let flags = combo.flags();
    let d = Cf::new(unsafe { CGEventCreateKeyboardEvent(src_ptr(&src), combo.keycode, 1) });
    if let Some(d) = &d {
        unsafe { CGEventSetFlags(d.ptr(), flags) };
    }
    timing::input(Perf::Key);
    post_own(d);
    pause_ms(12);
    let u = Cf::new(unsafe { CGEventCreateKeyboardEvent(src_ptr(&src), combo.keycode, 0) });
    if let Some(u) = &u {
        unsafe { CGEventSetFlags(u.ptr(), flags) };
    }
    post_own(u);
    pause_ms(12);
    Ok(())
}

fn flush_unicode(src: &Option<Cf>, buf: &mut Vec<u16>, size: usize) {
    for chunk in buf.chunks(size) {
        let d = Cf::new(unsafe { CGEventCreateKeyboardEvent(src_ptr(src), 0, 1) });
        if let Some(d) = &d {
            unsafe { CGEventKeyboardSetUnicodeString(d.ptr(), chunk.len(), chunk.as_ptr()) };
        }
        timing::input(Perf::Type);
        post_plain(d);
        let u = Cf::new(unsafe { CGEventCreateKeyboardEvent(src_ptr(src), 0, 0) });
        if let Some(u) = &u {
            unsafe { CGEventKeyboardSetUnicodeString(u.ptr(), chunk.len(), chunk.as_ptr()) };
        }
        post_plain(u);
        pause_ms(6);
    }
    buf.clear();
}

/// `lumps`: text fields take many characters per key event; apps that read keys (Calculator, games) need one each.
fn inject_type(text: &str, lumps: bool, should_stop: &dyn Fn() -> bool) -> Result<(), WingError> {
    let halted = || WingError::new(ErrorCode::Halted, "Stopped while typing.");
    let src = new_source();
    // An emoji is two units and must not be split.
    let size = if lumps || text.chars().any(|c| c.len_utf16() == 2) { 16 } else { 1 };
    let mut buf: Vec<u16> = Vec::new();
    let ret = KeyCombo { keycode: 36, mods: 0, name: "return".into() };
    let tab = KeyCombo { keycode: 48, mods: 0, name: "tab".into() };
    for ch in text.chars() {
        if should_stop() {
            return Err(halted());
        }
        if ch == '\n' || ch == '\r' {
            flush_unicode(&src, &mut buf, size);
            inject_key(&ret)?;
            continue;
        }
        if ch == '\t' {
            flush_unicode(&src, &mut buf, size);
            inject_key(&tab)?;
            continue;
        }
        let mut enc = [0u16; 2];
        for u in ch.encode_utf16(&mut enc) {
            buf.push(*u);
        }
        if buf.len() >= 16 {
            flush_unicode(&src, &mut buf, size);
        }
    }
    if should_stop() {
        return Err(halted());
    }
    flush_unicode(&src, &mut buf, size);
    Ok(())
}

fn inject_scroll(x: f64, y: f64, dx: i32, dy: i32, should_stop: &dyn Fn() -> bool) -> Result<(), WingError> {
    let _through = CapsuleThrough::new();
    let src = new_source();
    post_plain(Cf::new(unsafe {
        CGEventCreateMouseEvent(
            src_ptr(&src),
            EV_MOUSE_MOVED,
            CGPoint { x, y },
            BTN_LEFT,
        )
    }));
    pause_ms(30);
    let steps = (dx.abs().max(dy.abs()) / 40).clamp(1, 20);
    timing::input(Perf::Scroll);
    for i in 0..steps {
        if should_stop() {
            return Err(WingError::new(ErrorCode::Halted, "Stopped while scrolling."));
        }
        let sx = dx / steps + if i == steps - 1 { dx % steps } else { 0 };
        let sy = dy / steps + if i == steps - 1 { dy % steps } else { 0 };
        post_plain(Cf::new(unsafe {
            CGEventCreateScrollWheelEvent2(src_ptr(&src), 0 /* pixel */, 2, sy, sx, 0)
        }));
        pause_ms(12);
    }
    Ok(())
}

fn inject_drag(
    from: (f64, f64),
    to: (f64, f64),
    should_stop: &dyn Fn() -> bool,
) -> Result<(), WingError> {
    let _through = CapsuleThrough::new();
    let src = new_source();
    let a = CGPoint { x: from.0, y: from.1 };
    let b = CGPoint { x: to.0, y: to.1 };
    let mouse = |ty: u32, p: CGPoint| {
        post_plain(Cf::new(unsafe {
            CGEventCreateMouseEvent(src_ptr(&src), ty, p, BTN_LEFT)
        }))
    };
    mouse(EV_MOUSE_MOVED, a);
    pause_ms(40);
    timing::input(Perf::Drag);
    mouse(EV_LEFT_DOWN, a);
    pause_ms(50);
    let n = 16;
    for i in 1..=n {
        if should_stop() {
            mouse(EV_LEFT_UP, a);
            return Err(WingError::new(ErrorCode::Halted, "Stopped while dragging."));
        }
        let t = i as f64 / n as f64;
        let p = CGPoint { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t };
        mouse(EV_LEFT_DRAGGED, p);
        pause_ms(12);
    }
    mouse(EV_LEFT_UP, b);
    pause_ms(30);
    Ok(())
}

fn ax_press(ax: &Cf) -> bool {
    let mut names: CFTypeRef = ptr::null();
    if unsafe { AXUIElementCopyActionNames(ax.ptr(), &mut names) } != AX_SUCCESS {
        return false;
    }
    let Some(names) = Cf::new(names) else {
        return false;
    };
    let has_press = unsafe { cf_array_items(names.ptr()) }.iter().any(|n| {
        unsafe { cf_to_string(n.ptr()) }.is_some_and(|s| s == "AXPress")
    });
    if !has_press {
        return false;
    }
    let Some(action) = cfstr("AXPress") else {
        return false;
    };
    timing::input(Perf::Click);
    unsafe { AXUIElementPerformAction(ax.ptr(), action.ptr()) == AX_SUCCESS }
}

fn ax_focus(ax: &Cf) -> bool {
    let Some(attr) = cfstr("AXFocused") else {
        return false;
    };
    let value = unsafe { kCFBooleanTrue };
    unsafe { AXUIElementSetAttributeValue(ax.ptr(), attr.ptr(), value) == AX_SUCCESS }
}

fn ax_set_bool(ax: &Cf, name: &str) {
    let Some(attr) = cfstr(name) else {
        return;
    };
    let value = unsafe { kCFBooleanTrue };
    unsafe { AXUIElementSetAttributeValue(ax.ptr(), attr.ptr(), value) };
}

// ---------------------------------------------------------------------------
// Screenshot
// ---------------------------------------------------------------------------

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(T[(b0 >> 2) as usize] as char);
        out.push(T[(((b0 & 3) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(T[(((b1 & 15) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(T[(b2 & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn screencapture_bin() -> &'static str {
    for p in ["/usr/sbin/screencapture", "/usr/bin/screencapture"] {
        if std::path::Path::new(p).exists() {
            return p;
        }
    }
    "screencapture"
}

fn image_pixel_size(path: &std::path::Path) -> Option<(i32, i32)> {
    let out = Command::new("/usr/bin/sips")
        .args(["-g", "pixelWidth", "-g", "pixelHeight"])
        .arg(path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let get = |key: &str| -> Option<i32> {
        text.lines()
            .find(|l| l.trim_start().starts_with(key))
            .and_then(|l| l.split(':').nth(1))
            .and_then(|v| v.trim().parse().ok())
    };
    Some((get("pixelWidth")?, get("pixelHeight")?))
}

fn capture_screenshot() -> Result<ImageData, WingError> {
    if unsafe { CGPreflightScreenCaptureAccess() } == 0 {
        return Err(WingError::new(
            ErrorCode::NoPermission,
            "Screen Recording permission is off, so no screenshot. Turn Wingman on in System Settings > Privacy & Security > Screen Recording, or call see without a screenshot.",
        ));
    }
    let (sw, sh) = screen_size();
    if sw <= 0 || sh <= 0 {
        return Err(WingError::new(ErrorCode::Failed, "No display found for the screenshot."));
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = std::env::temp_dir().join(format!(
        "wingman-shot-{}-{}.jpg",
        std::process::id(),
        nanos
    ));
    let status = Command::new(screencapture_bin())
        .args(["-x", "-t", "jpg"])
        .arg(&tmp)
        .status()
        .map_err(|e| WingError::new(ErrorCode::Failed, format!("Couldn't run screencapture: {e}")))?;
    if !status.success() || !tmp.exists() {
        let _ = std::fs::remove_file(&tmp);
        return Err(WingError::new(ErrorCode::Failed, "Couldn't capture the screen."));
    }
    // 1 image pixel = 1 screen point: downscale the Retina capture if needed.
    if let Some((pw, ph)) = image_pixel_size(&tmp)
        && (pw != sw || ph != sh)
    {
        let _ = Command::new("/usr/bin/sips")
            .args(["-z", &sh.to_string(), &sw.to_string()])
            .arg(&tmp)
            .status();
    }
    let bytes = std::fs::read(&tmp)
        .map_err(|e| WingError::new(ErrorCode::Failed, format!("Couldn't read the screenshot: {e}")));
    let _ = std::fs::remove_file(&tmp);
    let bytes = bytes?;
    if bytes.is_empty() {
        return Err(WingError::new(ErrorCode::Failed, "The screenshot was empty."));
    }
    Ok(ImageData {
        mime_type: "image/jpeg".into(),
        data: b64(&bytes),
        w: sw,
        h: sh,
        x: 0,
        y: 0,
    })
}

// ---------------------------------------------------------------------------
// Snapshot state
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Cached {
    el: Element,
    ax: Cf,
    label_direct: bool,
}

struct SnapInfo {
    app: String,
    bundle_id: String,
    pid: i32,
    window: String,
    truncated: bool,
    elements: Vec<Cached>,
}

#[derive(Default)]
struct Inner {
    latest: Option<SnapInfo>,
    enabled_pids: HashSet<i32>,
}

const CHROMIUM_BUNDLES: &[&str] = &[
    "com.google.Chrome",
    "com.google.Chrome.canary",
    "org.chromium.Chromium",
    "com.microsoft.edgemac",
    "com.brave.Browser",
    "com.operasoftware.Opera",
    "com.vivaldi.Vivaldi",
    "company.thebrowser.Browser",
];

fn find_app(name: Option<&str>, apps: &[RawApp]) -> Result<RawApp, WingError> {
    let me = own_pid();
    let running: Vec<&RawApp> = apps.iter().filter(|a| !a.prohibited && a.pid != me).collect();
    if let Some(name) = name.map(str::trim).filter(|s| !s.is_empty()) {
        let n = name.to_lowercase();
        if let Some(app) = running
            .iter()
            .find(|a| a.bundle_id.to_lowercase() == n)
            .or_else(|| running.iter().find(|a| a.name.to_lowercase() == n))
            .or_else(|| running.iter().find(|a| a.name.to_lowercase().starts_with(&n)))
            .or_else(|| running.iter().find(|a| a.name.to_lowercase().contains(&n)))
        {
            return Ok((*app).clone());
        }
        return Err(WingError::new(
            ErrorCode::NotFound,
            format!("{name} isn't running. Open it first (open \"{name}\")."),
        ));
    }
    if let Some(app) = running.iter().find(|a| a.frontmost) {
        return Ok((*app).clone());
    }
    // Wingman itself is in front: use the topmost window of another app.
    for (pid, _, _) in onscreen_windows() {
        if pid == me {
            continue;
        }
        if let Some(app) = running.iter().find(|a| a.pid == pid && a.regular) {
            return Ok((*app).clone());
        }
    }
    Err(WingError::new(ErrorCode::NotFound, "No app is in front."))
}

struct Walk {
    deadline: Instant,
    nodes: usize,
    elements: Vec<Cached>,
    truncated: bool,
    screen: CGRect,
}

fn apply_flags(el: &mut Element, a: &Attrs) {
    el.focused = a.focused.then_some(true);
    el.enabled = (!a.enabled).then_some(false);
}

fn element_from_parts(a: &Attrs, role: &str, label: &str, frame: CGRect, ref_: &str) -> Element {
    let secure = role == "secure";
    let is_input = INPUTS.contains(&role);
    let wants_value = is_input
        || matches!(role, "checkbox" | "switch" | "radio" | "slider" | "popup" | "combobox");
    let mut el = Element {
        ref_: ref_.into(),
        role: role.into(),
        label: label.into(),
        value: if wants_value && !secure { value_string(a.value.as_ref(), role) } else { None },
        x: round_i32(frame.x),
        y: round_i32(frame.y),
        w: round_i32(frame.w),
        h: round_i32(frame.h),
        ..Default::default()
    };
    // Text with its own name, like Calculator's display: the name alone hides what it says.
    if role == "text" {
        el.value = value_string(a.value.as_ref(), role).filter(|v| v != label);
    }
    apply_flags(&mut el, a);
    el.secure = secure;
    el.alt_labels = alt_labels(a, label);
    el
}

#[cfg(test)]
fn info_from_attrs(a: &Attrs, _ax: &Cf, ref_: String, _label_direct: bool) -> Option<Element> {
    let role = short_role(&a.role, &a.subrole);
    let label = label_for(a, &role);
    let frame = frame_rect(a).unwrap_or_default();
    Some(element_from_parts(a, &role, &label, frame, &ref_))
}

fn walk(ax: &Cf, depth: usize, parent_role: &str, w: &mut Walk) {
    if w.nodes >= MAX_NODES || Instant::now() > w.deadline || depth > MAX_DEPTH {
        w.truncated = true;
        return;
    }
    w.nodes += 1;
    let Some(a) = read_attrs(ax.ptr()) else {
        return;
    };
    if a.minimized {
        return;
    }
    let role = short_role(&a.role, &a.subrole);
    let frame = frame_rect(&a);
    if let Some(f) = frame
        && f.w > 0.0
        && f.h > 0.0
        && !rects_intersect(&f, &w.screen)
    {
        return;
    }
    if parent_role == "menubaritem" && role == "menu" && !a.selected {
        return;
    }

    let on_screen = frame.is_some_and(|f| f.w > 0.0 && f.h > 0.0 && rects_intersect(&f, &w.screen));
    let mut useful = false;
    let mut label = label_for(&a, &role);
    let mut direct = true;
    let is_input = INPUTS.contains(&role.as_str());
    if on_screen {
        if INTERACTIVE.contains(&role.as_str()) {
            if label.is_empty() {
                if let Some(t) = child_text(&a.children) {
                    label = t;
                    direct = false;
                }
            }
            useful = !label.is_empty();
        } else if is_input {
            useful = true;
        } else if role == "text" || role == "heading" {
            useful = !label.is_empty();
        } else if role == "image" {
            useful = !clean_label(&a.desc).is_empty();
        } else if role == "webarea" || role == "scrollarea" {
            useful = true;
        }
    }
    if useful && let Some(f) = frame {
        if w.elements.len() >= MAX_ELEMENTS {
            w.truncated = true;
            return;
        }
        let el = element_from_parts(&a, &role, &label, f, "");
        w.elements.push(Cached { el, ax: ax.clone(), label_direct: direct });
    }
    if LEAVES.contains(&role.as_str()) {
        return;
    }
    if role == "menu" && parent_role == "menubaritem" && !a.selected {
        return;
    }
    for c in &a.children {
        if w.truncated {
            return;
        }
        walk(c, depth + 1, &role, w);
    }
}

// ---------------------------------------------------------------------------
// MacHands
// ---------------------------------------------------------------------------

pub struct MacHands {
    revision: AtomicU64,
    halted: Arc<AtomicBool>,
    injecting: Injecting,
    freedom: Mutex<FreedomLevel>,
    approver: Option<Approver>,
    /// The app this request is working in. Real mouse and keyboard input only goes there.
    target: Mutex<Option<String>>,
    /// Answers that hold for the rest of the current request, by reason.
    answered: Mutex<std::collections::HashMap<String, bool>>,
    inner: Mutex<Inner>,
    ui: Arc<UiState>,
}

impl Default for MacHands {
    fn default() -> Self {
        Self::new()
    }
}

impl MacHands {
    /// No approval UI attached: risky steps are denied until an approver is set.
    pub fn new() -> Self {
        Self {
            revision: AtomicU64::new(0),
            halted: Arc::new(AtomicBool::new(false)),
            injecting: Injecting::default(),
            freedom: Mutex::new(FreedomLevel::default()),
            approver: None,
            target: Mutex::default(),
            answered: Mutex::default(),
            inner: Mutex::new(Inner::default()),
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
        if let Ok(mut g) = self.freedom.lock() {
            *g = level;
        }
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

    fn check_revision(&self, revision: u64) -> Result<(), WingError> {
        self.check_halt()?;
        if revision != self.request_revision() || crate::live::disconnected() {
            return Err(WingError::new(ErrorCode::Halted, "Request changed. Discard the old steps."));
        }
        Ok(())
    }

    fn check_halt(&self) -> Result<(), WingError> {
        if self.is_halted() {
            Err(WingError::new(
                ErrorCode::Halted,
                "Stopped. The user has to resume Wingman.",
            ))
        } else {
            Ok(())
        }
    }

    fn set_target(&self, revision: u64, app: &str) -> Result<(), WingError> {
        let mut target = self.target.lock().unwrap_or_else(|e| e.into_inner());
        self.check_revision(revision)?;
        if !app.is_empty() {
            *target = Some(app.to_string());
        }
        Ok(())
    }

    fn target(&self) -> Option<String> {
        self.target.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn target_in_front(&self, target: &str) -> Result<(), String> {
        let apps = raw_running_apps();
        match find_app(None, &apps) {
            Ok(a) if same_app(target, &a.name) || a.bundle_id.eq_ignore_ascii_case(target) => Ok(()),
            Ok(a) => Err(a.name.clone()),
            Err(_) => Err("another app".into()),
        }
    }

    /// Mouse and keyboard events land in whatever is in front. Refuse unless that is the app being
    /// worked in, so Wingman never types over what the person is doing. Waits briefly for an app
    /// that is still opening.
    fn require_front(&self, revision: u64) -> Result<(), WingError> {
        let Some(target) = self.target() else {
            return Err(bad_request("Look at the screen or open the app first, so it's clear where this goes."));
        };
        let mut front = String::new();
        for _ in 0..8 {
            match self.target_in_front(&target) {
                Ok(()) => return self.check_revision(revision),
                Err(f) => front = f,
            }
            self.sleep_checked(revision, 0.2)?;
        }
        Err(WingError::new(
            ErrorCode::Failed,
            format!(
                "{front} is in front, not {target}, so nothing was typed or clicked. If the user asked for {target} by name, \
                 start again with an open step for {target}. Otherwise they may be working in {front}: don't take over, tell them you need {target} in front."
            ),
        ))
    }

    /// Hold still while the person holds the talk key.
    fn wait_for_talk_key(&self, revision: u64) -> Result<(), WingError> {
        while crate::hold::held() {
            self.sleep_checked(revision, 0.05)?;
        }
        Ok(())
    }

    fn sleep_checked(&self, revision: u64, secs: f64) -> Result<(), WingError> {
        let mut left = secs.max(0.0);
        while left > 0.0 {
            self.check_revision(revision)?;
            let slice = left.min(0.025);
            thread::sleep(Duration::from_secs_f64(slice));
            left -= slice;
        }
        self.check_revision(revision)
    }

    // MARK: snapshot

    fn snapshot(&self, app_name: Option<&str>) -> Result<SnapInfo, WingError> {
        let apps = raw_running_apps();
        let app = find_app(app_name, &apps)?;
        let root = Cf::new(unsafe { AXUIElementCreateApplication(app.pid) })
            .ok_or_else(|| WingError::new(ErrorCode::Failed, "Couldn't create the app's accessibility root."))?;
        unsafe { AXUIElementSetMessagingTimeout(root.ptr(), 1.0) };

        // Probe permission / responsiveness.
        let (perr, _) = copy_attr_err(root.ptr(), "AXRole");
        if perr == AX_API_DISABLED {
            return Err(WingError::new(
                ErrorCode::NoPermission,
                "Accessibility permission is off. Turn Wingman on in System Settings > Privacy & Security > Accessibility.",
            ));
        }
        if perr != AX_SUCCESS && perr != AX_NO_VALUE {
            return Err(WingError::new(
                ErrorCode::Failed,
                format!("{} isn't answering accessibility requests (error {perr}).", app.name),
            ));
        }

        // Chromium / Electron: turn the web accessibility tree on once.
        let mut just_enabled = false;
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.enabled_pids.insert(app.pid) && CHROMIUM_BUNDLES.contains(&app.bundle_id.as_str()) {
                ax_set_bool(&root, "AXManualAccessibility");
                ax_set_bool(&root, "AXEnhancedUserInterface");
                just_enabled = true;
            }
        }
        if just_enabled {
            thread::sleep(Duration::from_millis(600));
        }

        let (sw, sh) = screen_size();
        let screen = CGRect { x: 0.0, y: 0.0, w: sw as f64, h: sh as f64 };
        let mut w = Walk {
            deadline: Instant::now() + TIME_BUDGET,
            nodes: 0,
            elements: Vec::new(),
            truncated: false,
            screen,
        };

        let focused_win = copy_attr(root.ptr(), "AXFocusedWindow");
        let kids = copy_attr(root.ptr(), "AXChildren")
            .map(|c| unsafe { cf_array_items(c.ptr()) })
            .unwrap_or_default();
        let mut roots: Vec<Cf> = Vec::new();
        if let Some(f) = &focused_win {
            roots.push(f.clone());
        }
        let mut menu_bars: Vec<Cf> = Vec::new();
        for k in kids {
            if let Some(f) = &focused_win
                && unsafe { CFEqual(k.ptr(), f.ptr()) } != 0
            {
                continue;
            }
            let is_menu_bar = copy_attr(k.ptr(), "AXRole")
                .and_then(|r| unsafe { cf_to_string(r.ptr()) })
                .is_some_and(|r| r == "AXMenuBar");
            if is_menu_bar {
                menu_bars.push(k);
            } else {
                roots.push(k);
            }
        }
        roots.extend(menu_bars);

        let window_title = focused_win
            .as_ref()
            .and_then(|f| read_attrs(f.ptr()))
            .map(|a| clean_label(&a.title))
            .unwrap_or_default();

        for r in &roots {
            if w.truncated {
                break;
            }
            walk(r, 0, "", &mut w);
        }
        for (i, c) in w.elements.iter_mut().enumerate() {
            c.el.ref_ = format!("e{}", i + 1);
        }

        let snap = SnapInfo {
            app: app.name.clone(),
            bundle_id: app.bundle_id.clone(),
            pid: app.pid,
            window: window_title,
            truncated: w.truncated,
            elements: w.elements,
        };
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.latest = Some(SnapInfo {
                app: snap.app.clone(),
                bundle_id: snap.bundle_id.clone(),
                pid: snap.pid,
                window: snap.window.clone(),
                truncated: snap.truncated,
                elements: snap.elements.clone(),
            });
        }
        Ok(snap)
    }

    fn snapshot_result(&self, app: Option<&str>, screenshot: bool) -> Result<SeeResult, WingError> {
        let trace = timing::current();
        if let Some(t) = trace { t.value(Perf::ScreenStart, screenshot as u64); }
        let result = self.read_snapshot(app, screenshot);
        if let Some(t) = trace { t.mark(if result.is_ok() { Perf::ScreenDone } else { Perf::ScreenFailed }); }
        result
    }

    fn read_snapshot(&self, app: Option<&str>, screenshot: bool) -> Result<SeeResult, WingError> {
        if unsafe { AXIsProcessTrusted() } == 0 {
            return Err(WingError::new(
                ErrorCode::NoPermission,
                "Accessibility permission is off. Turn Wingman on in System Settings > Privacy & Security > Accessibility.",
            ));
        }
        if screenshot && unsafe { CGPreflightScreenCaptureAccess() } == 0 {
            return Err(WingError::new(
                ErrorCode::NoPermission,
                "Screen Recording permission is off, so no screenshot. Turn Wingman on in System Settings > Privacy & Security > Screen Recording, or call see without a screenshot.",
            ));
        }
        let snap = self.snapshot(app)?;
        let image = if screenshot { Some(capture_screenshot()?) } else { None };
        let (sw, sh) = screen_size();
        Ok(SeeResult {
            app: snap.app,
            window: snap.window,
            screen: Screen { w: sw, h: sh },
            elements: snap.elements.into_iter().map(|c| c.el).collect(),
            truncated: snap.truncated,
            image,
        })
    }

    /// Looks up a ref in the latest snapshot and re-checks it against the OS.
    fn resolve_ref(&self, ref_: &str) -> Result<(Element, String, String), WingError> {
        let (cached, app, bundle_id) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(snap) = &inner.latest else {
                return Err(WingError::new(
                    ErrorCode::StaleRef,
                    format!("{ref_} isn't in the latest snapshot. Call see again and use the new refs."),
                ));
            };
            let Some(c) = snap.elements.iter().find(|c| c.el.ref_ == ref_) else {
                return Err(WingError::new(
                    ErrorCode::StaleRef,
                    format!("{ref_} isn't in the latest snapshot. Call see again and use the new refs."),
                ));
            };
            (c.clone(), snap.app.clone(), snap.bundle_id.clone())
        };
        let fresh = self.revalidate(&cached).ok_or_else(|| {
            WingError::new(
                ErrorCode::StaleRef,
                format!("{ref_} “{}” has changed or disappeared. Call see again.", cached.el.label),
            )
        })?;
        Ok((fresh, app, bundle_id))
    }

    fn revalidate(&self, c: &Cached) -> Option<Element> {
        let a = read_attrs(c.ax.ptr())?;
        let role = short_role(&a.role, &a.subrole);
        if role != c.el.role {
            return None;
        }
        let p = a.pos?;
        let s = a.size?;
        let (x, y, w, h) = (round_i32(p.x), round_i32(p.y), round_i32(s.w), round_i32(s.h));
        if (x - c.el.x).abs() > 8 || (y - c.el.y).abs() > 8 || (w - c.el.w).abs() > 8 || (h - c.el.h).abs() > 8 {
            return None;
        }
        if c.label_direct {
            let now = label_for(&a, &role);
            if now != c.el.label {
                return None;
            }
        }
        let mut fresh = c.el.clone();
        fresh.x = x;
        fresh.y = y;
        fresh.w = w;
        fresh.h = h;
        apply_flags(&mut fresh, &a);
        Some(fresh)
    }

    fn element_at(&self, x: f64, y: f64) -> Option<Element> {
        let system = Cf::new(unsafe { AXUIElementCreateSystemWide() })?;
        let mut hit: AXElem = ptr::null();
        let err = unsafe { AXUIElementCopyElementAtPosition(system.ptr(), x as f32, y as f32, &mut hit) };
        if err != AX_SUCCESS {
            return None;
        }
        let hit = Cf::new(hit)?;
        let mut el = hit.clone();
        for _ in 0..4 {
            let Some(e) = self.info_from_ax(&el) else {
                return None;
            };
            if INTERACTIVE.contains(&e.role.as_str()) || INPUTS.contains(&e.role.as_str()) {
                return Some(e);
            }
            let Some(parent) = copy_attr(el.ptr(), "AXParent") else {
                break;
            };
            if let Some(pe) = self.info_from_ax(&parent)
                && (INTERACTIVE.contains(&pe.role.as_str()) || INPUTS.contains(&pe.role.as_str()))
            {
                return Some(pe);
            }
            el = parent;
        }
        self.info_from_ax(&hit)
    }

    fn info_from_ax(&self, ax: &Cf) -> Option<Element> {
        let a = read_attrs(ax.ptr())?;
        let role = short_role(&a.role, &a.subrole);
        let mut label = label_for(&a, &role);
        if label.is_empty() && INTERACTIVE.contains(&role.as_str()) {
            if let Some(t) = child_text(&a.children) {
                label = t;
            }
        }
        let frame = frame_rect(&a).unwrap_or_default();
        let el = element_from_parts(&a, &role, &label, frame, "");
        Some(el)
    }

    fn focus_context(&self) -> FocusContext {
        let apps = raw_running_apps();
        let Ok(app) = find_app(None, &apps) else {
            return FocusContext::default();
        };
        let mut c = FocusContext {
            app: app.name.clone(),
            bundle_id: app.bundle_id.clone(),
            ..Default::default()
        };
        let Some(root) = Cf::new(unsafe { AXUIElementCreateApplication(app.pid) }) else {
            return c;
        };
        unsafe { AXUIElementSetMessagingTimeout(root.ptr(), 1.0) };
        if let Some(f) = copy_attr(root.ptr(), "AXFocusedUIElement") {
            c.focused = self.info_from_ax(&f);
        }
        if let Some(win) = copy_attr(root.ptr(), "AXFocusedWindow") {
            if let Some(title) = copy_attr(win.ptr(), "AXTitle")
                .and_then(|t| unsafe { cf_to_string(t.ptr()) })
            {
                c.window_title = clean_label(&title);
            }
            if let Some(btn) = copy_attr(win.ptr(), "AXDefaultButton")
                && let Some(bi) = self.info_from_ax(&btn)
            {
                c.default_button_label = std::iter::once(bi.label)
                    .chain(bi.alt_labels)
                    .find(|s| !s.is_empty());
            }
        }
        c
    }

    /// Walks the menu bar of the app being worked in. Reads it without opening any menu.
    fn find_menu_item(&self, path: &[String]) -> Result<(Cf, Element), WingError> {
        if path.len() < 2 {
            return Err(bad_request("menu needs \"path\" with the menu and the item, like [\"File\",\"Save\"]."));
        }
        let apps = raw_running_apps();
        let app = find_app(self.target().as_deref(), &apps)?;
        let root = Cf::new(unsafe { AXUIElementCreateApplication(app.pid) })
            .ok_or_else(|| WingError::new(ErrorCode::Failed, "Couldn't read the app's menus."))?;
        unsafe { AXUIElementSetMessagingTimeout(root.ptr(), 1.0) };
        let mut at = copy_attr(root.ptr(), "AXMenuBar")
            .ok_or_else(|| WingError::new(ErrorCode::NotFound, format!("{} has no menu bar.", app.name)))?;
        let kids = |of: &Cf| copy_attr(of.ptr(), "AXChildren").map(|c| unsafe { cf_array_items(c.ptr()) }).unwrap_or_default();
        for (depth, want) in path.iter().enumerate() {
            // Below the bar, the items sit inside one AXMenu.
            let items = if depth == 0 { kids(&at) } else { kids(&at).first().map(&kids).unwrap_or_default() };
            let named: Vec<(String, Cf)> = items
                .into_iter()
                .filter_map(|i| {
                    let t = copy_attr(i.ptr(), "AXTitle").and_then(|t| unsafe { cf_to_string(t.ptr()) })?;
                    (!t.trim().is_empty()).then_some((t, i))
                })
                .collect();
            let Some((_, found)) = named.iter().find(|(t, _)| menu_name(t) == menu_name(want)) else {
                let have: Vec<&str> = named.iter().map(|(t, _)| t.as_str()).take(40).collect();
                return Err(WingError::new(
                    ErrorCode::NotFound,
                    format!("{} has no menu item “{want}” there. It has: {}", app.name, have.join(", ")),
                ));
            };
            at = found.clone();
        }
        let item = self
            .info_from_ax(&at)
            .ok_or_else(|| WingError::new(ErrorCode::Failed, "Couldn't read that menu item."))?;
        if item.enabled == Some(false) {
            return Err(WingError::new(ErrorCode::Failed, format!("{} is greyed out right now.", path.join(" > "))));
        }
        Ok((at, item))
    }

    // MARK: act

    fn run_step(&self, step: &Step, revision: u64) -> Result<String, WingError> {
        self.check_revision(revision)?;
        // A lone symbol like "*" has no key of its own: type it, with every typing check.
        if step.action == "key"
            && let Some(c) = step.combo.as_deref().map(str::trim)
            && c.chars().count() == 1
            && parse_key(c).is_err()
        {
            return self.run_step(&Step { action: "type".into(), text: Some(c.into()), ..Default::default() }, revision);
        }
        if step.action == "wait" {
            let ms = step.ms.unwrap_or(0).min(5000);
            if let Some(app) = step.app.as_deref() {
                // Observe only. Waiting must never authorize input into a different app.
                await_activation(
                    || app_is_front(app),
                    || self.sleep_checked(revision, 0.025),
                    (ms / 25) as usize,
                )?;
                return Ok(format!("{app} is in front"));
            }
            self.sleep_checked(revision, ms as f64 / 1000.0)?;
            return Ok(format!("waited {ms} ms"));
        }

        // 1. Resolve the target and re-check it.
        let mut element: Option<Element> = None;
        let mut element_app: Option<String> = None;
        let mut element_bundle: Option<String> = None;
        let mut ref_target: Option<String> = None;
        let mut resolved_ax: Option<Cf> = None;

        let lookup_cached_ax = |ref_: &str| -> Option<Cf> {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner
                .latest
                .as_ref()
                .and_then(|s| s.elements.iter().find(|c| c.el.ref_ == ref_))
                .map(|c| c.ax.clone())
        };

        match step.action.as_str() {
            "click" => {
                if let Some(r) = step.ref_.as_deref().filter(|s| !s.is_empty()) {
                    let (e, app, bundle) = self.resolve_ref(r)?;
                    element = Some(e);
                    element_app = Some(app);
                    element_bundle = Some(bundle);
                    ref_target = Some(r.to_string());
                    resolved_ax = lookup_cached_ax(r);
                } else if let (Some(x), Some(y)) = (step.x, step.y) {
                    element = self.element_at(x, y);
                }
            }
            "type" => {
                if let Some(r) = step.ref_.as_deref().filter(|s| !s.is_empty()) {
                    let (e, app, bundle) = self.resolve_ref(r)?;
                    element = Some(e);
                    element_app = Some(app);
                    element_bundle = Some(bundle);
                    ref_target = Some(r.to_string());
                    resolved_ax = lookup_cached_ax(r);
                }
            }
            "scroll" => {
                if let Some(r) = step.ref_.as_deref().filter(|s| !s.is_empty()) {
                    let (e, app, bundle) = self.resolve_ref(r)?;
                    element = Some(e);
                    element_app = Some(app);
                    element_bundle = Some(bundle);
                    ref_target = Some(r.to_string());
                    resolved_ax = lookup_cached_ax(r);
                } else if let (Some(x), Some(y)) = (step.x, step.y) {
                    element = self.element_at(x, y);
                }
            }
            "menu" => {
                let (ax, item) = self.find_menu_item(step.path.as_deref().unwrap_or(&[]))?;
                element_app = self.target();
                element = Some(item);
                resolved_ax = Some(ax);
            }
            _ => {}
        }

        let ctx = self.focus_context();

        // 2. Password fields are never typed into, whatever the freedom level.
        match step.action.as_str() {
            "type" => {
                let secure_target = safety::refuse_secure_typing(element.as_ref())
                    || (step.ref_.is_none() && safety::refuse_secure_typing(ctx.focused.as_ref()));
                if secure_target {
                    return Err(WingError::new(
                        ErrorCode::SecureField,
                        "That is a password field. Wingman never types into those. Ask the user to type it.",
                    ));
                }
            }
            "key" => {
                let combo = parse_key(step.combo.as_deref().unwrap_or(""))?;
                if combo.enters_text() && safety::refuse_secure_typing(ctx.focused.as_ref()) {
                    return Err(WingError::new(
                        ErrorCode::SecureField,
                        "A password field is focused. Wingman never types into those.",
                    ));
                }
            }
            _ if safety::pastes_into_secure(&step.action, element.as_ref(), ctx.focused.as_ref()) => {
                return Err(WingError::new(
                    ErrorCode::SecureField,
                    "A password field is focused, and this could paste into it. Click somewhere else first.",
                ));
            }
            _ => {}
        }
        // Validate the key combo before asking for approval.
        let parsed_key = if step.action == "key" {
            Some(parse_key(step.combo.as_deref().unwrap_or(""))?)
        } else {
            None
        };

        // 3. Approval.
        // Choosing a menu item is a click on that item, so it is judged as one.
        let as_click = Step { action: "click".into(), ..step.clone() };
        let assessment = safety::assess(
            if step.action == "menu" { &as_click } else { step },
            element.as_ref(),
            element_app.as_deref(),
            element_bundle.as_deref(),
            &ctx,
        );
        let level = self.freedom();
        if safety::needs_approval(level, step, &assessment) {
            let app = element_app
                .clone()
                .unwrap_or_else(|| if ctx.app.is_empty() { "your Mac".into() } else { ctx.app.clone() });
            let req = ApprovalRequest { summary: assessment.summary.clone(), app };
            self.check_revision(revision)?;
            if !self.approve(&req) {
                return Err(WingError::new(
                    ErrorCode::Denied,
                    format!("The user declined: {}. Nothing was done.", assessment.summary),
                ));
            }
            // The screen may have changed while the approval card was up.
            if let Some(r) = ref_target.as_deref() {
                let (e, _, _) = self.resolve_ref(r)?;
                element = Some(e);
                resolved_ax = lookup_cached_ax(r);
            }
        }
        self.check_revision(revision)?;

        // 4. Do it.
        if let Some(app) = &element_app {
            self.set_target(revision, app)?;
        }
        if step.action != "open" {
            self.wait_for_talk_key(revision)?;
        }
        if matches!(step.action.as_str(), "type" | "key" | "scroll" | "drag" | "menu") {
            self.require_front(revision)?;
        }
        self.check_revision(revision)?;
        let initial_focus = focus_revision();
        let stopped = || self.check_revision(revision).is_err();
        let detail;
        match step.action.as_str() {
            "click" => {
                let right = step.button.as_deref() == Some("right");
                let count = step.count.unwrap_or(1).clamp(1, 3);
                {
                    let _inject = InjectGuard::new(&self.injecting);
                    if let (Some(r), Some(e), Some(ax)) =
                        (ref_target.as_deref(), element.as_ref(), resolved_ax.as_ref())
                    {
                        if !right && count == 1 && ax_press(ax) {
                            show_click(e.centre());
                            detail = format!("pressed {r} “{}”", e.label);
                        } else {
                            let (cx, cy) = e.centre();
                            self.require_front(revision)?;
                            inject_click(cx, cy, right, count, &stopped)?;
                            detail = format!("clicked {r} “{}” at {},{}", e.label, cx as i64, cy as i64);
                        }
                    } else if let (Some(x), Some(y)) = (step.x, step.y) {
                        self.require_front(revision)?;
                        inject_click(x, y, right, count, &stopped)?;
                        let mut d = format!("clicked at {},{}", x as i64, y as i64);
                        if let Some(e) = &element
                            && !e.label.is_empty()
                        {
                            d.push_str(&format!(" (“{}”)", e.label));
                        }
                        if let Some(n) = &assessment.note {
                            d.push_str(&format!("; {n}"));
                        }
                        detail = d;
                    } else {
                        return Err(bad_request("click needs \"ref\" or \"x\" and \"y\"."));
                    }
                }
            }
            "type" => {
                let text = step.text.as_deref().unwrap_or("");
                if let Some(e) = &element {
                    let focused_ok = resolved_ax.as_ref().is_some_and(ax_focus);
                    if !focused_ok {
                        let (cx, cy) = e.centre();
                        let _inject = InjectGuard::new(&self.injecting);
                        inject_click(cx, cy, false, 1, &stopped)?;
                    }
                    self.sleep_checked(revision, 0.08)?;
                    // The focus may have landed somewhere else, so look again.
                    let focus = self.focus_context();
                    if safety::refuse_secure_typing(focus.focused.as_ref()) {
                        return Err(WingError::new(
                            ErrorCode::SecureField,
                            "Focus landed in a password field. Wingman never types into those.",
                        ));
                    }
                }
                let before = focused_text();
                {
                    let _inject = InjectGuard::new(&self.injecting);
                    // Stop mid-word if the person switches to another app.
                    let target = self.target().unwrap_or_default();
                    let typed = std::cell::Cell::new(0usize);
                    let stop = || {
                        typed.set(typed.get() + 1);
                        if self.wait_for_talk_key(revision).is_err() {
                            return true;
                        }
                        self.check_revision(revision).is_err() || (typed.get() % 16 == 0 && self.target_in_front(&target).is_err())
                    };
                    if let Err(e) = inject_type(text, before.is_some(), &stop) {
                        self.check_revision(revision)?;
                        self.require_front(revision)?;
                        return Err(e);
                    }
                }
                let chars = text.chars().count();
                let into = ref_target.as_ref().map(|r| format!(" into {r}")).unwrap_or_default();
                let mut landed = typing_landed(before.as_deref(), focused_text().as_deref(), text);
                for _ in 0..12 {
                    if landed != Some(false) {
                        break;
                    }
                    self.sleep_checked(revision, 0.04)?;
                    landed = typing_landed(before.as_deref(), focused_text().as_deref(), text);
                }
                // Web pages can report their fields late, so there it is only a warning.
                let web = CHROMIUM_BUNDLES.contains(&ctx.bundle_id.as_str());
                detail = match landed {
                    Some(true) => format!("typed {chars} characters{into}, confirmed"),
                    Some(false) if !web => {
                        return Err(WingError::new(
                            ErrorCode::Failed,
                            format!("Sent {chars} characters{into}, but the field didn't change. Look again and focus the right field; later steps were not run."),
                        ));
                    }
                    Some(false) => format!("typed {chars} characters{into}, but the field doesn't show them yet: check before going on"),
                    None => format!("typed {chars} characters{into}"),
                };
            }
            "key" => {
                let combo = parsed_key.expect("parsed above");
                {
                    let _inject = InjectGuard::new(&self.injecting);
                    inject_key(&combo)?;
                }
                detail = format!("pressed {}", combo.description());
            }
            "menu" => {
                let name = step.path.as_deref().unwrap_or(&[]).join(" > ");
                let _inject = InjectGuard::new(&self.injecting);
                if !resolved_ax.as_ref().is_some_and(ax_press) {
                    return Err(WingError::new(ErrorCode::Failed, format!("The menu item {name} didn't respond.")));
                }
                detail = format!("chose {name}");
            }
            "scroll" => {
                let dx = step.dx.unwrap_or(0);
                let dy = step.dy.unwrap_or(0);
                let (px, py) = if let Some(e) = &element {
                    e.centre()
                } else if let (Some(x), Some(y)) = (step.x, step.y) {
                    (x, y)
                } else {
                    let (sw, sh) = screen_size();
                    (sw as f64 / 2.0, sh as f64 / 2.0)
                };
                {
                    let _inject = InjectGuard::new(&self.injecting);
                    inject_scroll(px, py, dx, dy, &stopped)?;
                }
                detail = format!("scrolled dx={dx} dy={dy} at {},{}", px as i64, py as i64);
            }
            "drag" => {
                let from = step.from.as_ref().and_then(|v| {
                    let a = v.as_array()?;
                    Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?))
                });
                let to = step.to.as_ref().and_then(|v| {
                    let a = v.as_array()?;
                    Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?))
                });
                let (Some(from), Some(to)) = (from, to) else {
                    return Err(bad_request("\"from\" and \"to\" must be [x, y]."));
                };
                {
                    let _inject = InjectGuard::new(&self.injecting);
                    inject_drag(from, to, &stopped)?;
                }
                detail = format!(
                    "dragged {},{} to {},{}",
                    from.0 as i64, from.1 as i64, to.0 as i64, to.1 as i64
                );
            }
            "open" => {
                if let Some(app) = step.app.as_deref().filter(|s| !s.is_empty()) {
                    let resolved = open_app(app)?;
                    self.set_target(revision, &resolved)?;
                    detail = format!("opened {resolved}");
                    // Allow slow launches up to 2.2 s, but resume on stable focus.
                    await_activation(
                        || app_is_front(&resolved),
                        || self.sleep_checked(revision, 0.025),
                        88,
                    )?;
                    return Ok(detail);
                }
                let url = step.url.as_deref().unwrap_or("");
                open_url(url)?;
                detail = format!("opened {url}");
                self.sleep_checked(revision, 0.6)?;
                self.set_target(revision, &self.focus_context().app)?;
                return Ok(detail);
            }
            other => return Err(bad_request(format!("Unknown step “{other}”."))),
        }
        settle_focus(initial_focus, focus_revision, |ms| self.sleep_checked(revision, ms as f64 / 1000.0))?;
        Ok(detail)
    }
}

/// "Save As…", "Save As..." and "save as" are the same item.
fn menu_name(s: &str) -> String {
    s.trim().trim_end_matches(['…', '.']).trim().to_lowercase()
}

/// What the focused field holds, when the app says. `None` for anything that isn't a text field.
fn focused_text() -> Option<String> {
    let apps = raw_running_apps();
    let app = find_app(None, &apps).ok()?;
    let root = Cf::new(unsafe { AXUIElementCreateApplication(app.pid) })?;
    unsafe { AXUIElementSetMessagingTimeout(root.ptr(), 0.5) };
    let field = copy_attr(root.ptr(), "AXFocusedUIElement")?;
    let a = read_attrs(field.ptr())?;
    let role = short_role(&a.role, &a.subrole);
    if role == "secure" || !INPUTS.contains(&role.as_str()) {
        return None;
    }
    // An empty field may have no value at all.
    Some(a.value.as_ref().and_then(|v| unsafe { cf_to_string(v.ptr()) }).unwrap_or_default())
}

/// Did typing change the field? `None` when it can't be told: no readable field, or Return/Tab may have moved on.
fn typing_landed(before: Option<&str>, after: Option<&str>, typed: &str) -> Option<bool> {
    let (before, after) = (before?, after?);
    if typed.trim().is_empty() {
        return None;
    }
    // Typing the same words over a selection leaves the text as it was.
    if before != after || after.contains(typed.trim()) {
        return Some(true);
    }
    if typed.contains(['\n', '\t']) { None } else { Some(false) }
}

/// "Chrome" and "Google Chrome" are the same app; "" matches nothing.
fn same_app(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim().to_lowercase(), b.trim().to_lowercase());
    !a.is_empty() && !b.is_empty() && (a == b || a.ends_with(&format!(" {b}")) || b.ends_with(&format!(" {a}")))
}

unsafe extern "C" {
    fn wing_observe(enabled: bool);
    fn wing_focus_revision() -> u64;
}

fn focus_revision() -> u64 {
    // Atomic counter only. No AppKit objects leave the main queue.
    unsafe { wing_focus_revision() }
}

fn settle_focus(
    start: u64,
    mut revision: impl FnMut() -> u64,
    mut wait: impl FnMut(u64) -> Result<(), WingError>,
) -> Result<(), WingError> {
    if start == 0 {
        return wait(120);
    }
    let mut last = start;
    let mut stable = 0;
    for _ in 0..6 {
        wait(20)?;
        let current = revision();
        if current != last {
            last = current;
            stable = 0;
        } else if current != 0 && current != start {
            stable += 1;
            if stable == 2 {
                break;
            }
        }
    }
    Ok(())
}

fn app_is_front(target: &str) -> bool {
    use objc2_app_kit::NSWorkspace;

    objc2::rc::autoreleasepool(|_| {
        NSWorkspace::sharedWorkspace().frontmostApplication().is_some_and(|app| {
            app.localizedName().is_some_and(|name| same_app(target, &name.to_string()))
                || app.bundleIdentifier().is_some_and(|id| id.to_string().eq_ignore_ascii_case(target))
        })
    })
}

// A transient focus change must not release the next step in the batch.
fn await_activation(
    mut in_front: impl FnMut() -> bool,
    mut wait: impl FnMut() -> Result<(), WingError>,
    intervals: usize,
) -> Result<(), WingError> {
    let mut previous = in_front();
    for _ in 0..intervals {
        wait()?;
        let current = in_front();
        if previous && current {
            return Ok(());
        }
        previous = current;
    }
    Err(WingError::new(ErrorCode::Failed, "The requested app did not stay in front. Batch stopped."))
}

fn open_app(name: &str) -> Result<String, WingError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(bad_request("open needs \"app\" or \"url\"."));
    }
    let apps = raw_running_apps();
    let lower = trimmed.to_lowercase();
    let running = apps.iter().find(|a| {
        a.name.to_lowercase() == lower
            || (!a.bundle_id.is_empty() && a.bundle_id.to_lowercase() == lower)
    });
    let (resolved, args): (String, Vec<String>) = match running {
        Some(a) if !a.bundle_id.is_empty() && a.bundle_id.to_lowercase() == lower && a.name.to_lowercase() != lower => {
            (a.name.clone(), vec!["-b".into(), a.bundle_id.clone()])
        }
        Some(a) => (a.name.clone(), vec!["-a".into(), a.name.clone()]),
        None if lower.contains('.') => (trimmed.to_string(), vec!["-b".into(), trimmed.to_string()]),
        None => (
            trimmed.trim_end_matches(".app").to_string(),
            vec!["-a".into(), trimmed.to_string()],
        ),
    };
    timing::input(Perf::Open);
    let status = Command::new("/usr/bin/open")
        .args(&args)
        .status()
        .map_err(|e| WingError::new(ErrorCode::Failed, format!("Couldn't run open: {e}")))?;
    if !status.success() {
        return Err(WingError::new(
            ErrorCode::NotFound,
            format!("Couldn't find an app called “{trimmed}”."),
        ));
    }
    Ok(resolved)
}

fn open_url(url: &str) -> Result<(), WingError> {
    let lower = url.to_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(bad_request("open only takes http or https URLs."));
    }
    timing::input(Perf::Open);
    let browser = wingman_core::config::WingmanConfig::load().browser;
    let mut open = Command::new("/usr/bin/open");
    if !browser.trim().is_empty() {
        open.args(["-a", browser.trim()]);
    }
    let status = open
        .arg(url)
        .status()
        .map_err(|e| WingError::new(ErrorCode::Failed, format!("Couldn't run open: {e}")))?;
    if !status.success() {
        return Err(WingError::new(
            ErrorCode::Failed,
            format!("Couldn't open {url}."),
        ));
    }
    Ok(())
}

impl Hands for MacHands {
    fn status(&self) -> Result<Status, WingError> {
        let accessibility = unsafe { AXIsProcessTrusted() } != 0;
        let screen_recording = unsafe { CGPreflightScreenCaptureAccess() } != 0;
        Ok(Status {
            version: VERSION.into(),
            accessibility,
            screen_recording,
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
        let me = own_pid();
        let mut apps: Vec<AppInfo> = raw_running_apps()
            .into_iter()
            .filter(|a| a.regular && a.pid != me)
            .map(|a| AppInfo { name: a.name, bundle_id: a.bundle_id, active: a.frontmost })
            .collect();
        apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        Ok(apps)
    }

    fn see(&self, app: Option<&str>, screenshot: bool) -> Result<SeeResult, WingError> {
        let revision = self.request_revision();
        let r = self.snapshot_result(app, screenshot)?;
        self.set_target(revision, &r.app)?;
        Ok(r)
    }

    fn act(&self, steps: Vec<Step>, see_after: bool, screenshot: bool) -> Result<ActResult, WingError> {
        self.act_for(self.request_revision(), steps, see_after, screenshot)
    }

    fn request_revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    fn act_for(&self, revision: u64, steps: Vec<Step>, see_after: bool, screenshot: bool) -> Result<ActResult, WingError> {
        self.check_revision(revision)?;
        if unsafe { AXIsProcessTrusted() } == 0 {
            return Err(WingError::new(
                ErrorCode::NoPermission,
                "Accessibility permission is off. Turn Wingman on in System Settings > Privacy & Security > Accessibility.",
            ));
        }
        let mut results: Vec<StepResult> = Vec::new();
        let mut done = 0usize;
        for step in &steps {
            // Naming another app on a step means "over there": bring it forward first, as an open step would.
            let elsewhere = step.app.as_deref().filter(|a| {
                !a.is_empty() && !matches!(step.action.as_str(), "open" | "wait") && !app_is_front(a)
            });
            if let Some(app) = elsewhere {
                let open = Step { action: "open".into(), app: Some(app.into()), ..Default::default() };
                timing::step(|| self.run_step(&open, revision)).map_err(|e| {
                    WingError::new(e.code, format!("Step {} failed ({} done): {}", done + 1, done, e.message))
                })?;
            }
            if self.is_halted() {
                return Err(WingError::new(
                    ErrorCode::Halted,
                    format!("Stopped before step {}.", done + 1),
                ));
            }
            match timing::step(|| self.run_step(step, revision)) {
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
        self.check_revision(revision)?;
        let after = if see_after || screenshot {
            match self.snapshot_result(None, screenshot) {
                Ok(a) => Some(a),
                Err(_) => None,
            }
        } else {
            None
        };
        self.check_revision(revision)?;
        Ok(ActResult { done, steps: results, after })
    }

    fn note(&self, text: Option<String>) -> Result<(), WingError> {
        self.ui.set_note(text);
        Ok(())
    }

    fn draw(&self, items: Vec<serde_json::Value>) -> Result<(), WingError> {
        self.ui.set_draw(items);
        Ok(())
    }

    fn observe_desktop(&self, enabled: bool) {
        if std::env::var_os("WINGMAN_LIVE_DESKTOP").as_deref() == Some(std::ffi::OsStr::new("1")) {
            unsafe { wing_observe(enabled && !self.is_halted()) };
        }
    }

    fn halt(&self) {
        self.observe_desktop(false);
        self.halted.store(true, Ordering::SeqCst);
        self.revision.fetch_add(1, Ordering::SeqCst);
    }

    fn resume(&self) {
        self.halted.store(false, Ordering::SeqCst);
    }

    fn injecting(&self) -> bool {
        self.injecting.active()
    }

    fn new_request(&self) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.injecting.forget();
        self.answered.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *self.target.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn use_front_app(&self, revision: u64) -> Result<(), WingError> {
        let front = find_app(None, &raw_running_apps())?;
        self.set_target(revision, &front.name)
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
        let what = if c.tool == "bash" { "run a command" } else { "use a file" };
        let summary = match &risk {
            Some(r) => format!("{what} that {r}"),
            None => what.to_string(),
        };
        let once = risk.as_deref().filter(|r| safety::asked_once_per_request(r) && self.freedom() == FreedomLevel::AskRisky);
        let earlier = once.and_then(|r| self.answered.lock().unwrap_or_else(|e| e.into_inner()).get(r).copied());
        let yes = earlier.unwrap_or_else(|| self.approve(&ApprovalRequest { summary: summary.clone(), app: String::new() }));
        if let Some(r) = once {
            self.answered.lock().unwrap_or_else(|e| e.into_inner()).insert(r.to_string(), yes);
        }
        if !yes {
            return Err(WingError::new(
                ErrorCode::Denied,
                format!("The user declined to {summary}. Nothing was done. Don't try another way round."),
            ));
        }
        self.check_halt()
    }

    fn approve(&self, req: &ApprovalRequest) -> bool {
        match &self.approver {
            Some(f) => {
                let trace = timing::current();
                if let Some(t) = trace { t.mark(Perf::ApprovalStart); }
                let allowed = f(req);
                if let Some(t) = trace { t.mark(Perf::ApprovalEnd); }
                allowed
            }
            None => false,
        }
    }

    fn set_freedom(&self, level: FreedomLevel) {
        MacHands::set_freedom(self, level);
    }
}

// ---------------------------------------------------------------------------
// Unit tests (pure helpers + permission-tolerant live probes)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    #[test]
    fn activation_tracks_focus_and_interrupts() {
        for (samples, expected) in [
            (vec![true, true], 1),
            (vec![false, true, false, true, true], 4),
        ] {
            let mut samples = samples.into_iter();
            let mut waits = 0;
            await_activation(|| samples.next().unwrap(), || { waits += 1; Ok(()) }, 10).unwrap();
            assert_eq!(waits, expected);
        }
        assert!(await_activation(|| false, || Ok(()), 3).is_err());
        let stopped = await_activation(|| false, || Err(WingError::new(ErrorCode::Halted, "stop")), 3);
        assert!(matches!(stopped.unwrap_err().code, ErrorCode::Halted));
    }

    use super::*;

    #[test]
    fn typing_is_only_allowed_into_the_app_being_worked_in() {
        assert!(same_app("Chrome", "Google Chrome"));
        assert!(same_app("textedit", "TextEdit"));
        assert!(!same_app("TextEdit", "Google Chrome"));
        assert!(!same_app("", "Google Chrome"));
        let h = MacHands::new();
        assert!(h.require_front(h.request_revision()).is_err(), "no target yet");
        h.set_target(h.request_revision(), "No Such App").unwrap();
        assert!(h.require_front(h.request_revision()).is_err(), "a different app is in front");
        h.new_request();
        assert!(h.target().is_none());
    }

    #[test]
    fn roles_map_like_the_swift_reference() {
        assert_eq!(short_role("AXButton", ""), "button");
        assert_eq!(short_role("AXStaticText", ""), "text");
        assert_eq!(short_role("AXTextField", "AXSecureTextField"), "secure");
        assert_eq!(short_role("AXTextField", "AXSearchField"), "searchfield");
        assert_eq!(short_role("AXCheckBox", "AXSwitch"), "switch");
        assert_eq!(short_role("AXRadioButton", ""), "radio");
        assert_eq!(short_role("AXPopUpButton", ""), "popup");
        assert_eq!(short_role("AXDisclosureTriangle", ""), "disclosure");
        assert_eq!(short_role("AXWebArea", ""), "webarea");
    }

    #[test]
    fn labels_are_cleaned_and_capped_at_120_chars() {
        assert_eq!(clean_label("  Hi\nthere\u{0007}  "), "Hi there");
        let long = "a".repeat(200);
        assert_eq!(clean_label(&long).chars().count(), 120);
        let multi = "é".repeat(130);
        assert_eq!(clean_label(&multi).chars().count(), 120);
    }

    #[test]
    fn label_prefers_title_then_description_then_role_specific() {
        let a = Attrs { title: "Save".into(), desc: "desc".into(), ..Default::default() };
        assert_eq!(label_for(&a, "button"), "Save");
        let a = Attrs { desc: "Close".into(), ..Default::default() };
        assert_eq!(label_for(&a, "button"), "Close");
        let a = Attrs { placeholder: "Search".into(), ..Default::default() };
        assert_eq!(label_for(&a, "textfield"), "Search");
        let a = Attrs { value: cfstr("Hello world").map(|c| c), ..Default::default() };
        assert_eq!(label_for(&a, "text"), "Hello world");
        let a = Attrs { help: "Helpful".into(), ..Default::default() };
        assert_eq!(label_for(&a, "button"), "Helpful");
        let a = Attrs { ident: "btn1".into(), ..Default::default() };
        assert_eq!(label_for(&a, "button"), "btn1");
        let a = Attrs::default();
        assert_eq!(label_for(&a, "button"), "");
    }

    #[test]
    fn value_string_handles_numbers_bools_and_strings() {
        // CFNumber
        unsafe extern "C" {
            fn CFNumberCreate(alloc: *const c_void, ty: c_int, val: *const c_void) -> CFTypeRef;
        }
        let n = Cf::new(unsafe {
            let v: i32 = 1;
            CFNumberCreate(ptr::null(), 9 /* kCFNumberIntType */, &v as *const i32 as *const c_void)
        })
        .unwrap();
        assert_eq!(value_string(Some(&n), "checkbox").as_deref(), Some("on"));
        let zero = Cf::new(unsafe {
            let v: i32 = 0;
            CFNumberCreate(ptr::null(), 9, &v as *const i32 as *const c_void)
        })
        .unwrap();
        assert_eq!(value_string(Some(&zero), "switch").as_deref(), Some("off"));
        assert_eq!(value_string(Some(&n), "slider").as_deref(), Some("1"));
        let s = cfstr("typed value").unwrap();
        assert_eq!(value_string(Some(&s), "textfield").as_deref(), Some("typed value"));
        let empty = cfstr("   ").unwrap();
        assert_eq!(value_string(Some(&empty), "textfield").as_deref(), None);
        assert_eq!(value_string(None, "textfield"), None);
    }

    #[test]
    fn attrs_parse_from_value_slice() {
        // Build CFValues for position/size.
        unsafe extern "C" {
            fn AXValueCreate(ty: u32, value: *const c_void) -> CFTypeRef;
        }
        unsafe {
            let p = CGPoint { x: 10.0, y: 20.0 };
            let s = CGSize { w: 30.5, h: 40.0 };
            let pv = Cf::new(AXValueCreate(AX_VALUE_CGPOINT, &p as *const _ as *const c_void));
            let sv = Cf::new(AXValueCreate(AX_VALUE_CGSIZE, &s as *const _ as *const c_void));
            let mut v: Vec<Option<Cf>> = vec![None; 15];
            v[0] = cfstr("AXButton");
            v[2] = cfstr("Send");
            v[7] = pv;
            v[8] = sv;
            v[9] = Cf::retain_borrowed(kCFBooleanTrue);
            v[10] = Cf::retain_borrowed(kCFBooleanTrue);
            v[14] = Cf::retain_borrowed(kCFBooleanTrue);
            let a = attrs_from_values(&v);
            assert_eq!(short_role(&a.role, &a.subrole), "button");
            let f = frame_rect(&a).unwrap();
            assert_eq!((f.x, f.y, f.w, f.h), (10.0, 20.0, 30.5, 40.0));
            assert!(a.enabled && a.focused && a.selected);
            assert_eq!(label_for(&a, "button"), "Send");
            let el = info_from_attrs(&a, &Cf(ptr::null()), "e1".into(), true).unwrap();
            assert_eq!(el.ref_, "e1");
            assert_eq!((el.x, el.y, el.w, el.h), (10, 20, 31, 40));
            assert_eq!(el.focused, Some(true));
            assert_eq!(el.enabled, None);
        }
    }

    #[test]
    fn typing_is_checked_against_the_field() {
        assert_eq!(typing_landed(Some("a"), Some("ab"), "b"), Some(true));
        assert_eq!(typing_landed(Some("a"), Some("a"), "b"), Some(false));
        assert_eq!(typing_landed(Some("Anna"), Some("Anna"), "Anna"), Some(true));
        assert_eq!(typing_landed(Some("a"), Some("a"), "b\n"), None);
        assert_eq!(typing_landed(None, Some("a"), "b"), None);
    }

    #[test]
    fn menu_names_ignore_dots_and_case() {
        assert_eq!(menu_name("Save As…"), menu_name("save as..."));
        assert_ne!(menu_name("Save"), menu_name("Save As…"));
    }

    #[test]
    fn field_text_keeps_its_lines() {
        assert_eq!(clean_text("Dear Anna,\r\nhi\u{7}\n"), "Dear Anna,\nhi\n");
        assert_eq!(clean_text(" \n "), "");
        assert_eq!(clean_text(&"x".repeat(2000)).chars().count(), 1501);
    }

    #[test]
    fn geometry_intersection_and_rounding() {
        let screen = CGRect { x: 0.0, y: 0.0, w: 1000.0, h: 800.0 };
        let inside = CGRect { x: 10.0, y: 10.0, w: 50.0, h: 50.0 };
        let off = CGRect { x: 2000.0, y: 10.0, w: 50.0, h: 50.0 };
        let zero = CGRect { x: 10.0, y: 10.0, w: 0.0, h: 0.0 };
        assert!(rects_intersect(&inside, &screen));
        assert!(!rects_intersect(&off, &screen));
        assert!(!rects_intersect(&zero, &screen));
        assert_eq!(round_i32(30.6), 31);
    }

    #[test]
    fn key_parser_matches_the_swift_reference() {
        let k = parse_key("cmd+s").unwrap();
        assert_eq!(k.keycode, 1);
        assert_eq!(k.mods, MOD_CMD);
        assert_eq!(k.description(), "cmd+s");
        assert!(!k.enters_text());
        let k = parse_key("cmd+shift+return").unwrap();
        assert_eq!((k.keycode, k.mods), (36, MOD_CMD | MOD_SHIFT));
        assert!(k.is_return());
        assert!(parse_key("esc").unwrap().keycode == 53);
        assert!(parse_key("cmd+esc").unwrap().description() == "cmd+escape");
        let plus = parse_key("cmd++").unwrap();
        assert_eq!((plus.keycode, plus.mods, plus.name.as_str()), (24, MOD_CMD | MOD_SHIFT, "="));
        let single = parse_key("a").unwrap();
        assert!(single.enters_text());
        assert!(parse_key("space").unwrap().enters_text());
        assert!(!parse_key("return").unwrap().enters_text());
        assert!(!parse_key("cmd+a").unwrap().enters_text());
        assert!(parse_key("backspace").unwrap().is_delete());
        assert!(parse_key("cmd+delete").unwrap().is_delete());
        assert_eq!(parse_key("arrowleft").unwrap().name, "left");
        assert!(parse_key("").is_err());
        assert!(parse_key("cmd+").is_err());
        assert!(parse_key("hyper+a").is_err());
        assert!(parse_key("cmd+nope").is_err());
    }

    #[test]
    fn key_flags_map_to_cg_flags() {
        let k = parse_key("cmd+shift+opt+ctrl+fn+a").unwrap();
        assert_eq!(k.flags(), FLAG_CMD | FLAG_SHIFT | FLAG_OPT | FLAG_CTRL | FLAG_FN);
        assert_eq!(parse_key("a").unwrap().flags(), 0);
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(b64(b""), "");
        assert_eq!(b64(b"f"), "Zg==");
        assert_eq!(b64(b"fo"), "Zm8=");
        assert_eq!(b64(b"foo"), "Zm9v");
        assert_eq!(b64(b"foobar"), "Zm9vYmFy");
        assert_eq!(b64(&[0xff, 0xfe, 0xfd]), "//79");
    }

    #[test]
    fn find_app_prefers_bundle_then_name_then_prefix() {
        let apps = vec![
            RawApp { pid: 10, name: "Safari".into(), bundle_id: "com.apple.Safari".into(), regular: true, prohibited: false, frontmost: false },
            RawApp { pid: 11, name: "Notes".into(), bundle_id: "com.apple.Notes".into(), regular: true, prohibited: false, frontmost: true },
            RawApp { pid: 12, name: "Background".into(), bundle_id: "com.x.bg".into(), regular: false, prohibited: false, frontmost: false },
            RawApp { pid: 13, name: "Agent".into(), bundle_id: "com.x.agent".into(), regular: false, prohibited: true, frontmost: false },
        ];
        assert_eq!(find_app(None, &apps).unwrap().pid, 11);
        assert_eq!(find_app(Some("com.apple.Safari"), &apps).unwrap().pid, 10);
        assert_eq!(find_app(Some("saf"), &apps).unwrap().pid, 10);
        assert_eq!(find_app(Some("ote"), &apps).unwrap().pid, 11);
        assert_eq!(find_app(Some("background"), &apps).unwrap().pid, 12);
        assert_eq!(find_app(Some("agent"), &apps).unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(find_app(Some("Chrome"), &apps).unwrap_err().code, ErrorCode::NotFound);
        let only_prohibited: Vec<RawApp> = vec![apps[3].clone()];
        assert!(find_app(None, &only_prohibited).is_err());
    }

    #[test]
    fn screenshot_scaling_helper_needs_a_file() {
        // Sanity-check the helper's failure path only (no capture in unit tests).
        assert!(image_pixel_size(std::path::Path::new("/nonexistent/wingman.jpg")).is_none());
    }

    #[test]
    fn live_status_is_permission_tolerant() {
        let h = MacHands::new();
        let s = h.status().unwrap();
        assert_eq!(s.version, VERSION);
        assert_eq!(s.freedom, "askRisky");
        assert!(!s.halted);
        assert!(!h.injecting());
    }

    #[test]
    fn live_apps_lists_running_apps() {
        let h = MacHands::new();
        let apps = h.apps().unwrap();
        assert!(apps.iter().all(|a| a.name != "?" || !a.bundle_id.is_empty()) || apps.is_empty());
    }

    #[test]
    fn live_see_without_accessibility_is_no_permission_or_ok() {
        let h = MacHands::new();
        match h.see(None, false) {
            Ok(r) => assert!(r.elements.len() <= MAX_ELEMENTS),
            Err(e) => assert_eq!(e.code, ErrorCode::NoPermission),
        }
        match h.see(None, true) {
            Ok(r) => assert!(r.image.is_some()),
            Err(e) => assert!(matches!(e.code, ErrorCode::NoPermission | ErrorCode::NotFound)),
        }
    }

    #[test]
    fn live_halt_state_and_note_draw() {
        let h = MacHands::new();
        h.note(Some("hello".into())).unwrap();
        assert_eq!(h.note_text().as_deref(), Some("hello"));
        h.note(None).unwrap();
        assert_eq!(h.note_text(), None);
        h.draw(vec![serde_json::json!({"type":"circle","ref":"e1"})]).unwrap();
        assert_eq!(h.draw_items().len(), 1);
        assert!(!h.status().unwrap().halted);
        h.halt();
        assert!(h.status().unwrap().halted);
        assert_eq!(h.act(vec![Step { action: "wait".into(), ms: Some(10), ..Default::default() }], false, false).unwrap_err().code, ErrorCode::Halted);
        h.resume();
        assert!(!h.status().unwrap().halted);
    }

    #[test]
    fn live_act_without_permission_is_no_permission_or_runs_wait() {
        let h = MacHands::new();
        let step = Step { action: "wait".into(), ms: Some(1), ..Default::default() };
        match h.act(vec![step], false, false) {
            Ok(r) => assert_eq!(r.done, 1),
            Err(e) => assert_eq!(e.code, ErrorCode::NoPermission),
        }
    }
}

#[cfg(test)]
mod observer_tests {
    use super::*;

    #[test]
    fn only_stable_focus_changes_shorten_wait() {
        let mut calls = 0;
        let mut changes = [1, 2, 2, 2].into_iter();
        settle_focus(1, || changes.next().unwrap(), |ms| { calls += ms; Ok(()) }).unwrap();
        assert_eq!(calls, 80);
        for start in [0, 1] {
            let mut elapsed = 0;
            settle_focus(start, || start, |ms| { elapsed += ms; Ok(()) }).unwrap();
            assert_eq!(elapsed, 120);
        }
    }

    #[test]
    fn takeover_window_covers_gaps_between_steps_and_ends_with_the_request() {
        let h = MacHands::new();
        assert!(!h.injecting());
        {
            let _inject = InjectGuard::new(&h.injecting);
            assert!(h.injecting());
        }
        assert!(h.injecting(), "the pause after a step still counts");
        h.new_request();
        assert!(!h.injecting(), "a new request starts clean");
    }

    #[test]
    fn stop_during_focus_wait_aborts() {
        let result = settle_focus(1, || 2, |_| Err(WingError::new(ErrorCode::Halted, "stop")));
        assert!(matches!(result.unwrap_err().code, ErrorCode::Halted));
    }
}

#[cfg(test)]
mod revision_tests {
    use super::*;

    #[test]
    fn correction_and_resume_cannot_revive_old_batches() {
        let h = MacHands::new();
        let old = h.request_revision();
        h.new_request();
        assert_eq!(h.act_for(old, vec![], false, false).unwrap_err().code, ErrorCode::Halted);
        assert!(h.set_target(old, "Old app").is_err());
        assert!(h.target().is_none());
        let next = h.request_revision();
        h.halt();
        h.resume();
        assert_eq!(h.sleep_checked(next, 0.0).unwrap_err().code, ErrorCode::Halted);
        assert!(h.sleep_checked(h.request_revision(), 0.0).is_ok());
    }

    #[test]
    fn conditional_wait_never_switches_apps_on_timeout() {
        let h = MacHands::new();
        h.set_target(h.request_revision(), "Original").unwrap();
        let step = Step { action: "wait".into(), app: Some("WingmanAbsentApp123".into()),
            ms: Some(25), ..Default::default() };
        assert_eq!(h.run_step(&step, h.request_revision()).unwrap_err().code, ErrorCode::Failed);
        assert_eq!(h.target().as_deref(), Some("Original"));
    }
}

pub fn capsule_keys(number: u32, typing: bool) {
    unsafe extern "C" {
        fn wing_capsule_keys(number: u32, typing: bool);
    }
    // AppKit resolves the window number on its main queue. No borrowed pointers.
    unsafe { wing_capsule_keys(number, typing) }
}
