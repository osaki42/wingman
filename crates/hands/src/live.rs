//! Gemini Live suggestions and explicit, transcript-bound desktop tasks.
use std::ffi::{CString, c_char};

unsafe extern "C" {
    fn wing_live_start(key: *const c_char, task: *const c_char) -> u64;
    fn wing_task_poll(token: u64, buffer: *mut c_char, capacity: usize) -> usize;
    fn wing_task_reply(token: u64, ok: bool);
    fn wing_task_active() -> bool;
    fn wing_task_current(token: u64) -> bool;
    fn wing_live_audio(samples: *const i16, count: usize);
    fn wing_live_finish();
    fn wing_live_cancel();
    fn wing_live_sharing() -> bool;
    fn wing_live_hint(buffer: *mut c_char, capacity: usize) -> usize;
}

pub fn start(key: &CString) {
    // Native code copies the key and samples before returning.
    unsafe { wing_live_start(key.as_ptr(), std::ptr::null()); }
}

pub fn audio(samples: &[i16]) {
    unsafe { wing_live_audio(samples.as_ptr(), samples.len()) }
}

pub fn finish() {
    unsafe { wing_live_finish() }
}

pub fn cancel() {
    unsafe { wing_live_cancel() }
}

pub fn sharing() -> bool { unsafe { wing_live_sharing() } }

pub fn hint() -> Option<String> {
    let mut bytes = [0u8; 1024];
    let n = unsafe { wing_live_hint(bytes.as_mut_ptr().cast(), bytes.len()) };
    let text = std::str::from_utf8(bytes.get(..n)?).ok()?.trim();
    (!text.is_empty()).then(|| text.split_whitespace().collect::<Vec<_>>().join(" "))
}

pub fn match_ref<'a>(items: &'a [wingman_core::contract::Element], hint: &str) -> Option<&'a str> {
    let label = hint.trim().trim_end_matches('.').trim_matches('"');
    if label.is_empty() { return None; }
    let mut matches = items.iter().filter(|e| e.label.trim().eq_ignore_ascii_case(label));
    let item = matches.next()?;
    if matches.next().is_some() || item.secure || item.enabled == Some(false) {
        return None;
    }
    Some(item.ref_.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wingman_core::contract::Element;

    #[test]
    fn hints_must_match_one_current_safe_label() {
        let mut item = Element { ref_: "e1".into(), label: "Search".into(), ..Default::default() };
        let items = std::slice::from_ref(&item);
        assert_eq!(match_ref(items, "search"), Some("e1"));
        assert_eq!(match_ref(items, "Search and click"), None);
        assert_eq!(match_ref(&[item.clone(), item.clone()], "Search"), None);
        item.secure = true;
        assert_eq!(match_ref(&[item.clone()], "Search"), None);
        item.secure = false;
        item.enabled = Some(false);
        assert_eq!(match_ref(&[item], "Search"), None);
    }
}

#[cfg(test)]
mod task_tests {
    use super::*;
    use wingman_core::contract::Element;

    #[test]
    fn exact_sequence_and_no_cloud_supplied_typing() {
        let items = [Element { ref_: "e2".into(), label: "Search".into(), ..Default::default() }];
        let plan = plan("Live click Search, then type Paris.").unwrap();
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].step("click", "Search", &items).unwrap().ref_.as_deref(), Some("e2"));
        assert!(plan[0].step("click", "Send", &items).is_none());
        assert!(plan[1].step("type", "Paris", &items).is_none());
        let focused = [Element { role: "textField".into(), focused: Some(true), ..Default::default() }];
        assert!(plan[1].step("type", "London", &focused).is_none());
        assert_eq!(plan[1].step("type", "paris", &focused).unwrap().text.as_deref(), Some("Paris"));
    }

    #[test]
    fn reject_unrelated_or_partial_plans() {
        for text in ["click Search", "Live click", "Live type hi then send it", "Live open Mail"] {
            assert!(plan(text).is_none());
        }
    }
}

use crate::{Hands, Element, Step};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct Intent {
    action: String,
    value: String,
}

pub fn plan(text: &str) -> Option<Vec<Intent>> {
    let (prefix, rest) = text.trim().trim_end_matches('.').split_once(' ')?;
    if !prefix.eq_ignore_ascii_case("live") { return None; }
    let mut result = Vec::new();
    let mut remaining = rest;
    loop {
        let end = remaining.to_ascii_lowercase().find(" then ");
        let part = remaining[..end.unwrap_or(remaining.len())].trim().trim_end_matches(',');
        let (action, value) = part.split_once(' ')?;
        let action = action.to_ascii_lowercase();
        let value = value.trim();
        if !matches!(action.as_str(), "click" | "type") || result.len() >= 6
            || value.is_empty() || value.len() > 256 || value.chars().any(char::is_control)
        { return None; }
        result.push(Intent { action, value: value.to_owned() });
        let Some(i) = end else { return Some(result); };
        remaining = &remaining[i + 6..];
    }
}

impl Intent {
    fn step(&self, action: &str, value: &str, items: &[Element]) -> Option<Step> {
        if action != self.action || !value.eq_ignore_ascii_case(&self.value) { return None; }
        let mut step = Step { action: self.action.clone(), ..Default::default() };
        match action {
            "click" => {
                let mut matches = items.iter().filter(|e| e.label.trim().eq_ignore_ascii_case(value));
                let item = matches.next()?;
                if matches.next().is_some() || item.secure || item.enabled == Some(false) { return None; }
                step.ref_ = Some(item.ref_.clone());
            }
            "type" => {
                let mut focused = items.iter().filter(|e| e.focused == Some(true));
                let field = focused.next()?;
                if focused.next().is_some() || field.secure || field.enabled == Some(false)
                    || !matches!(field.role.to_ascii_lowercase().as_str(), "textfield" | "searchfield" | "textarea")
                { return None; }
                step.text = Some(self.value.clone());
                step.ref_ = Some(field.ref_.clone());
            }
            _ => return None,
        }
        crate::validate_step(&step).ok()?;
        Some(step)
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Call { action: String, value: String }

pub fn task_active() -> bool { unsafe { wing_task_active() } }

pub fn current(token: u64) -> bool {
    unsafe { wing_task_current(token) }
}

pub fn begin(key: &CString, text: &str) -> Option<u64> {
    let task = CString::new(text).ok()?;
    let token = unsafe { wing_live_start(key.as_ptr(), task.as_ptr()) };
    (token != 0).then_some(token)
}

// The thread that performs an action checks the connection again inside MacHands,
// including after an approval dialog and during long typing operations.
thread_local! { static EXECUTING: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) }; }
pub(crate) fn disconnected() -> bool {
    EXECUTING.get().is_some_and(|token| !current(token))
}

pub fn run(
    token: u64, revision: u64, steps: Vec<Intent>, hands: Arc<dyn Hands>, gate: Arc<Mutex<()>>,
) -> Result<usize, &'static str> {
    let mut buffer = [0u8; 2048];
    let front = hands.apps().map_err(|_| "Cannot identify the front app.")?
        .into_iter().find(|app| app.active).ok_or("No front app.")?.name;
    for intent in &steps {
        let start = Instant::now();
        let call: Call = loop {
            if hands.request_revision() != revision || start.elapsed() >= Duration::from_secs(12) {
                return Err("Live request expired.");
            }
            let len = unsafe { wing_task_poll(token, buffer.as_mut_ptr().cast(), buffer.len()) };
            match len {
                0 => return Err("Live connection ended."),
                1 => std::thread::sleep(Duration::from_millis(15)),
                _ => break serde_json::from_slice(&buffer[..len]).map_err(|_| "Unexpected live action.")?,
            }
        };
        let _lock = gate.try_lock().map_err(|_| "Desktop is busy.")?;
        if !current(token) || hands.request_revision() != revision { return Err("Live task interrupted."); }
        crate::timing::mark(crate::timing::Event::LiveCall);
        EXECUTING.set(Some(token));
        let result = perform(&*hands, revision, &front, intent, &call.action, &call.value);
        EXECUTING.set(None);
        unsafe { wing_task_reply(token, result.is_ok()); }
        result?;
    }
    Ok(steps.len())
}

pub(crate) fn perform(
    hands: &dyn Hands, revision: u64, front: &str, intent: &Intent, action: &str, value: &str,
) -> Result<(), &'static str> {
    if disconnected() || revision != hands.request_revision() { return Err("Live task interrupted."); }
    let view = hands.see(None, false).map_err(|_| "Could not read the front window.")?;
    if front != view.app || view.truncated {
        return Err("The app changed or its control list was incomplete.");
    }
    let step = intent.step(action, value, &view.elements)
        .ok_or("Could not confirm the requested control or text.")?;
    if disconnected() || revision != hands.request_revision() { return Err("Live task interrupted."); }
    match hands.act_for(revision, vec![step], false, false) {
        Ok(result) if result.done == 1 => Ok(()),
        _ => Err("Desktop action stopped."),
    }
}
