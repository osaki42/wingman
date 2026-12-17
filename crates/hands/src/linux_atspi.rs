//! Linux AT-SPI accessibility snapshot helper.
//!
//! This module is deliberately self-contained and synchronous so [`crate::linux`] can
//! call it without owning an async runtime. Internally it opens the AT-SPI
//! accessibility bus on a short-lived worker thread, walks the accessible tree of
//! the requested application/window with hard depth/node/time caps, and returns
//! contract-shaped [`Element`] values with stable `e1..` references.
//!
//! Failure model:
//! - Missing/disabled accessibility bus -> `NoPermission` with a clear message.
//! - No matching app/window -> `NotFound`.
//! - A live bus that stalls -> bounded by [`TIME_BUDGET`]; traversal returns the
//!   partial snapshot with `truncated = true` rather than hanging. Setup failures
//!   return `Failed`.
//!
//! No AT-SPI connection is opened at import time or by unit tests.

use std::collections::HashMap;
use std::future::Future;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use atspi::proxy::accessible::AccessibleProxy;
use atspi::proxy::bus::BusProxy;
use atspi::proxy::component::ComponentProxy;
use atspi::proxy::text::TextProxy;
use atspi::proxy::value::ValueProxy;
use atspi::{CoordType, ObjectRefOwned, Role, State, StateSet};
use wingman_core::contract::{Element, ErrorCode, WingError};
use zbus::Connection;

/// Maximum tree depth walked below the selected window.
pub const MAX_DEPTH: usize = 12;
/// Maximum accessible nodes inspected per snapshot (interactive or not).
pub const MAX_NODES: usize = 500;
/// Maximum elements emitted in one snapshot.
pub const MAX_ELEMENTS: usize = 300;
/// Traversal/setup time budget. The outer thread has a small grace margin on top.
pub const TIME_BUDGET: Duration = Duration::from_millis(750);
const WORKER_GRACE: Duration = Duration::from_millis(350);
const MAX_LABEL_CHARS: usize = 160;
const MAX_TEXT_VALUE_CHARS: i32 = 200;

/// Result of an AT-SPI snapshot for one application window.
///
/// `app` and `window` are accessible names (the window may fall back to the
/// caller-provided title). `elements` use the shared contract `Element` shape and
/// sequential `e1..` refs. `focused` and `default_button` are clones of emitted
/// elements (with the same refs) for `FocusContext`/Return-risk integration.
#[derive(Debug, Clone, Default)]
pub struct AtspiSnapshot {
    pub app: String,
    pub window: String,
    pub elements: Vec<Element>,
    pub truncated: bool,
    pub focused: Option<Element>,
    pub default_button: Option<Element>,
}

/// Snapshot the AT-SPI app whose accessibility-bus connection belongs to `pid`.
///
/// The active window of that app is chosen (the first active/focused top-level
/// window, otherwise the first window). Returns `NotFound` when no registered app
/// has that PID, and `NoPermission` if the accessibility bus is unavailable.
pub fn snapshot_for_pid(pid: i32) -> Result<AtspiSnapshot, WingError> {
    snapshot_for_app(pid, None, None)
}

/// Like [`snapshot_for_pid`], but when the PID does not match a registered app,
/// falls back to matching a top-level window title (case-insensitive substring).
pub fn snapshot_for_pid_window(pid: i32, window_title: &str) -> Result<AtspiSnapshot, WingError> {
    snapshot_for_app(pid, None, Some(window_title))
}

/// General synchronous entry point.
///
/// Resolution order for the application:
/// 1. accessibility-bus connection PID == `pid` (ignored when `pid <= 0`);
/// 2. exact/contains match against `app_name`;
/// 3. any application with a top-level window whose name matches `window_title`.
///
/// Once an app is chosen, the window is selected by `window_title` when given
/// (exact then contains), else the active/focused window, else the first window.
pub fn snapshot_for_app(
    pid: i32,
    app_name: Option<&str>,
    window_title: Option<&str>,
) -> Result<AtspiSnapshot, WingError> {
    let pid = pid;
    let app_name = app_name.map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let window_title = window_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = run_snapshot(pid, app_name.as_deref(), window_title.as_deref());
        let _ = tx.send(result);
    });

    match rx.recv_timeout(TIME_BUDGET + WORKER_GRACE) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(WingError::new(
            ErrorCode::Failed,
            "AT-SPI accessibility lookup timed out.",
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(WingError::new(
            ErrorCode::Failed,
            "AT-SPI accessibility lookup worker stopped unexpectedly.",
        )),
    }
}

fn run_snapshot(
    pid: i32,
    app_name: Option<&str>,
    window_title: Option<&str>,
) -> Result<AtspiSnapshot, WingError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(|e| {
            WingError::new(
                ErrorCode::Failed,
                format!("Could not start AT-SPI runtime: {e}"),
            )
        })?;
    rt.block_on(async move { snapshot_async(pid, app_name, window_title).await })
}

// ---------------------------------------------------------------------------
// Pure helpers (unit tested without a live AT-SPI bus)
// ---------------------------------------------------------------------------

fn compact_role(raw: &str) -> String {
    raw.trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

/// Map a raw AT-SPI role name to the contract's compact lowercase role vocabulary.
pub(crate) fn normalize_role(raw: &str) -> String {
    let compact = compact_role(raw);
    match compact.as_str() {
        "pushbutton" | "button" | "pushbuttonmenu" | "menubutton" => "button",
        "togglebutton" | "switch" => "switch",
        "checkbox" | "checkmenuitem" | "menuitemcheckbox" => "checkbox",
        "radiobutton" | "radiomenuitem" | "menuitemradio" => "radio",
        "combobox" | "autocomplete" => "combobox",
        "entry" | "editbar" | "textfield" | "textbox" | "textentry" => "textfield",
        "text" | "textarea" | "multilinetext" => "textarea",
        "passwordtext" | "password" | "secure" | "securetext" | "securetextfield"
        | "protectedtext" | "protectedtextfield" => "secure",
        "searchfield" | "searchbox" | "searchtext" => "searchfield",
        "link" | "hyperlink" => "link",
        "menuitem" | "menubaritem" | "tearoffmenuitem" => "menuitem",
        "pagetab" | "tab" => "tab",
        "listitem" | "treeitem" => "listitem",
        "slider" => "slider",
        "spinbutton" => "spinbutton",
        "scrollbar" => "scrollbar",
        "progressbar" => "progressbar",
        "label" | "static" | "caption" => "label",
        "unknown" | "invalid" | "" => "unknown",
        _ => compact.as_str(),
    }
    .to_string()
}

fn is_secure_role(raw: &str) -> bool {
    let compact = compact_role(raw);
    matches!(
        compact.as_str(),
        "password"
            | "passwordtext"
            | "secure"
            | "securetext"
            | "securetextfield"
            | "protectedtext"
            | "protectedtextfield"
    ) || compact.contains("password")
        || compact.contains("secure")
}

/// Secure-field detection from the raw/atspi role and an explicit protected hint
/// (e.g. accessibility attributes). Note: AT-SPI's `State::Sensitive` means
/// "sensitive to user interaction", not secret, so it is intentionally not used.
pub(crate) fn detect_secure(raw_role: &str, protected_hint: bool) -> bool {
    protected_hint || is_secure_role(raw_role)
}

fn attrs_indicate_protected(attrs: &HashMap<String, String>) -> bool {
    attrs.iter().any(|(key, value)| {
        let k = key.to_ascii_lowercase();
        let v = value.trim().to_ascii_lowercase();
        let secretish_key =
            k.contains("protected") || k.contains("sensitive") || k.contains("password");
        secretish_key && matches!(v.as_str(), "true" | "1" | "yes" | "on")
    })
}

/// Clean an accessible name/description for display and risk matching:
/// collapse whitespace/control characters, trim, and cap at 160 chars.
pub(crate) fn clean_label(raw: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    let trimmed = out.trim();
    if trimmed.chars().count() > MAX_LABEL_CHARS {
        let mut s: String = trimmed
            .chars()
            .take(MAX_LABEL_CHARS.saturating_sub(1))
            .collect();
        s.push('…');
        s
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn is_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "switch"
            | "checkbox"
            | "radio"
            | "combobox"
            | "textfield"
            | "textarea"
            | "secure"
            | "searchfield"
            | "link"
            | "menuitem"
            | "tab"
            | "listitem"
            | "slider"
            | "spinbutton"
            | "scrollbar"
    )
}

fn is_meaningful_element(
    role: &str,
    label: &str,
    value: Option<&str>,
    w: i32,
    h: i32,
    focused: bool,
) -> bool {
    if !is_interactive_role(role) {
        return false;
    }
    if (w <= 0 || h <= 0) && !focused {
        return false;
    }
    let has_identity = !label.trim().is_empty()
        || value.is_some_and(|v| !v.trim().is_empty())
        || matches!(role, "textfield" | "textarea" | "secure" | "searchfield");
    has_identity
}

fn format_numeric_value(v: f64) -> Option<String> {
    if !v.is_finite() {
        return None;
    }
    if v.fract() == 0.0 {
        Some(format!("{}", v as i64))
    } else {
        let s = format!("{v:.2}");
        Some(s.trim_end_matches('0').trim_end_matches('.').to_string())
    }
}

fn title_matches(candidate: &str, wanted: &str) -> bool {
    let c = candidate.trim().to_lowercase();
    let w = wanted.trim().to_lowercase();
    !c.is_empty() && !w.is_empty() && (c == w || c.contains(&w))
}

// ---------------------------------------------------------------------------
// Bus / traversal
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum CallError {
    Timeout,
    Bus(String),
}

async fn budgeted<T, F, E>(deadline: Instant, fut: F) -> Result<T, CallError>
where
    F: Future<Output = Result<T, E>>,
    E: std::fmt::Display,
{
    let remain = deadline.saturating_duration_since(Instant::now());
    if remain.is_zero() {
        return Err(CallError::Timeout);
    }
    match tokio::time::timeout(remain, fut).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(CallError::Bus(e.to_string())),
        Err(_) => Err(CallError::Timeout),
    }
}

fn timeout_setup(what: &str) -> WingError {
    WingError::new(
        ErrorCode::Failed,
        format!("AT-SPI {what} timed out."),
    )
}

fn bus_setup(what: &str, e: impl std::fmt::Display) -> WingError {
    WingError::new(ErrorCode::Failed, format!("AT-SPI {what} failed: {e}"))
}

async fn open_accessibility_bus(deadline: Instant) -> Result<Connection, WingError> {
    let session = match budgeted(deadline, Connection::session()).await {
        Ok(c) => c,
        Err(CallError::Timeout) => {
            return Err(WingError::new(
                ErrorCode::NoPermission,
                "AT-SPI accessibility isn't available (session bus timed out).",
            ));
        }
        Err(CallError::Bus(e)) => {
            return Err(WingError::new(
                ErrorCode::NoPermission,
                format!("AT-SPI accessibility isn't available (session bus: {e})."),
            ));
        }
    };

    let bus = match budgeted(deadline, async { BusProxy::new(&session).await }).await {
        Ok(b) => b,
        Err(CallError::Timeout) => return Err(timeout_setup("bus proxy")),
        Err(CallError::Bus(e)) => return Err(bus_setup("bus proxy", e)),
    };
    let address = match budgeted(deadline, async { bus.get_address().await }).await {
        Ok(a) => a,
        Err(CallError::Timeout) => return Err(timeout_setup("bus address lookup")),
        Err(CallError::Bus(e)) => {
            return Err(WingError::new(
                ErrorCode::NoPermission,
                format!("AT-SPI accessibility bus isn't available: {e}"),
            ));
        }
    };
    match budgeted(deadline, async {
        zbus::connection::Builder::address(address.as_str())?
            .build()
            .await
    })
    .await
    {
        Ok(c) => Ok(c),
        Err(CallError::Timeout) => Err(timeout_setup("accessibility bus connection")),
        Err(CallError::Bus(e)) => Err(WingError::new(
            ErrorCode::NoPermission,
            format!("Could not connect to the AT-SPI accessibility bus: {e}"),
        )),
    }
}

async fn acc_proxy<'a>(
    conn: &'a Connection,
    r: &ObjectRefOwned,
) -> zbus::Result<AccessibleProxy<'a>> {
    let name: zbus::names::BusName = r
        .name()
        .ok_or(zbus::Error::MissingParameter("name"))?
        .clone()
        .into();
    let path = r.path().clone();
    AccessibleProxy::builder(conn)
        .destination(name)?
        .path(path)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
}

async fn comp_proxy<'a>(
    conn: &'a Connection,
    r: &ObjectRefOwned,
) -> zbus::Result<ComponentProxy<'a>> {
    let name: zbus::names::BusName = r
        .name()
        .ok_or(zbus::Error::MissingParameter("name"))?
        .clone()
        .into();
    let path = r.path().clone();
    ComponentProxy::builder(conn)
        .destination(name)?
        .path(path)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
}

async fn text_proxy<'a>(
    conn: &'a Connection,
    r: &ObjectRefOwned,
) -> zbus::Result<TextProxy<'a>> {
    let name: zbus::names::BusName = r
        .name()
        .ok_or(zbus::Error::MissingParameter("name"))?
        .clone()
        .into();
    let path = r.path().clone();
    TextProxy::builder(conn)
        .destination(name)?
        .path(path)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
}

async fn value_proxy<'a>(
    conn: &'a Connection,
    r: &ObjectRefOwned,
) -> zbus::Result<ValueProxy<'a>> {
    let name: zbus::names::BusName = r
        .name()
        .ok_or(zbus::Error::MissingParameter("name"))?
        .clone()
        .into();
    let path = r.path().clone();
    ValueProxy::builder(conn)
        .destination(name)?
        .path(path)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
}

struct AppCandidate {
    root: ObjectRefOwned,
    name: String,
    pid: Option<u32>,
}

async fn find_apps(
    conn: &Connection,
    deadline: Instant,
) -> Result<Vec<AppCandidate>, WingError> {
    let registry = match budgeted(deadline, async {
        AccessibleProxy::builder(conn)
            .destination("org.a11y.atspi.Registry")?
            .path("/org/a11y/atspi/accessible/root")?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
    })
    .await
    {
        Ok(r) => r,
        Err(CallError::Timeout) => return Err(timeout_setup("registry connection")),
        Err(CallError::Bus(e)) => {
            return Err(WingError::new(
                ErrorCode::NoPermission,
                format!("AT-SPI accessibility registry isn't available: {e}"),
            ));
        }
    };

    let children = match budgeted(deadline, async { registry.get_children().await }).await {
        Ok(c) => c,
        Err(CallError::Timeout) => return Err(timeout_setup("registry app list")),
        Err(CallError::Bus(e)) => return Err(bus_setup("registry app list", e)),
    };

    let dbus = match budgeted(deadline, async { zbus::fdo::DBusProxy::new(conn).await }).await {
        Ok(d) => d,
        Err(CallError::Timeout) => return Err(timeout_setup("D-Bus proxy")),
        Err(CallError::Bus(e)) => return Err(bus_setup("D-Bus proxy", e)),
    };

    let mut apps = Vec::new();
    for app_ref in children {
        if Instant::now() >= deadline {
            break;
        }
        if app_ref.is_null() {
            continue;
        }
        let Some(bus_name_str) = app_ref.name_as_str().map(String::from) else {
            continue;
        };

        let mut pid = None;
        if let Ok(bus_name) = zbus::names::BusName::try_from(bus_name_str.as_str()) {
            match budgeted(
                deadline,
                async { dbus.get_connection_unix_process_id(bus_name).await },
            )
            .await
            {
                Ok(p) => pid = Some(p),
                Err(CallError::Timeout) => break,
                Err(CallError::Bus(_)) => {}
            }
        }

        let name = match budgeted(deadline, acc_proxy(conn, &app_ref)).await {
            Ok(acc) => match budgeted(deadline, async { acc.name().await }).await {
                Ok(n) => n,
                Err(CallError::Timeout) => break,
                Err(CallError::Bus(_)) => bus_name_str.clone(),
            },
            Err(CallError::Timeout) => break,
            Err(CallError::Bus(_)) => bus_name_str.clone(),
        };
        apps.push(AppCandidate {
            root: app_ref,
            name: if name.trim().is_empty() {
                bus_name_str
            } else {
                name
            },
            pid,
        });
    }
    Ok(apps)
}

async fn window_children(
    conn: &Connection,
    root: &ObjectRefOwned,
    deadline: Instant,
) -> Result<Vec<ObjectRefOwned>, CallError> {
    let acc = budgeted(deadline, acc_proxy(conn, root)).await?;
    budgeted(deadline, async { acc.get_children().await }).await
}

async fn select_window(
    conn: &Connection,
    app: &AppCandidate,
    window_title: Option<&str>,
    deadline: Instant,
) -> Result<(ObjectRefOwned, String, bool), WingError> {
    let children = match window_children(conn, &app.root, deadline).await {
        Ok(c) => c,
        Err(CallError::Timeout) => return Err(timeout_setup("window list")),
        Err(CallError::Bus(e)) => return Err(bus_setup("window list", e)),
    };
    if children.is_empty() {
        return Ok((app.root.clone(), app.name.clone(), false));
    }

    let mut best: Option<(usize, ObjectRefOwned, String)> = None;
    let mut first: Option<(ObjectRefOwned, String)> = None;
    let mut truncated = false;

    for win_ref in children {
        if Instant::now() >= deadline {
            truncated = true;
            break;
        }
        if win_ref.is_null() {
            continue;
        }
        let acc = match budgeted(deadline, acc_proxy(conn, &win_ref)).await {
            Ok(a) => a,
            Err(CallError::Timeout) => {
                truncated = true;
                break;
            }
            Err(CallError::Bus(_)) => continue,
        };
        let name = match budgeted(deadline, async { acc.name().await }).await {
            Ok(n) => n,
            Err(CallError::Timeout) => {
                truncated = true;
                break;
            }
            Err(CallError::Bus(_)) => String::new(),
        };
        if first.is_none() {
            first = Some((win_ref.clone(), name.clone()));
        }
        let states = match budgeted(deadline, async { acc.get_state().await }).await {
            Ok(s) => Some(s),
            Err(CallError::Timeout) => {
                truncated = true;
                break;
            }
            Err(CallError::Bus(_)) => None,
        };
        let active = states.is_some_and(|s| {
            s.contains(State::Active) || s.contains(State::Focused) || s.contains(State::Modal)
        });

        let score = match window_title {
            Some(wanted) if title_matches(&name, wanted) => {
                if name.trim().eq_ignore_ascii_case(wanted.trim()) {
                    100
                } else {
                    80
                }
            }
            _ => {
                if active {
                    20
                } else {
                    0
                }
            }
        };
        if score > 0 && best.as_ref().is_none_or(|(b, _, _)| score > *b) {
            best = Some((score, win_ref, name));
        }
    }

    if let Some((_, root, name)) = best {
        return Ok((root, name, truncated));
    }
    if let Some((root, name)) = first {
        return Ok((root, name, truncated));
    }
    Err(WingError::new(
        ErrorCode::NotFound,
        format!("No accessible windows found for app “{}”.", app.name),
    ))
}

async fn app_has_matching_window(
    conn: &Connection,
    app: &AppCandidate,
    wanted: &str,
    deadline: Instant,
) -> bool {
    let Ok(children) = window_children(conn, &app.root, deadline).await else {
        return false;
    };
    for win_ref in children {
        if Instant::now() >= deadline {
            return false;
        }
        if win_ref.is_null() {
            continue;
        }
        let Ok(acc) = budgeted(deadline, acc_proxy(conn, &win_ref)).await else {
            continue;
        };
        if let Ok(name) = budgeted(deadline, async { acc.name().await }).await
            && title_matches(&name, wanted)
        {
            return true;
        }
    }
    false
}

struct Collected {
    elements: Vec<Element>,
    truncated: bool,
    focused: Option<Element>,
    default_button: Option<Element>,
}

async fn collect_elements(
    conn: &Connection,
    root: &ObjectRefOwned,
    deadline: Instant,
) -> Collected {
    let mut out = Collected {
        elements: Vec::new(),
        truncated: false,
        focused: None,
        default_button: None,
    };
    let mut stack: Vec<(ObjectRefOwned, usize)> = vec![(root.clone(), 0)];
    let mut visited = 0usize;

    while let Some((node_ref, depth)) = stack.pop() {
        if Instant::now() >= deadline {
            out.truncated = true;
            break;
        }
        if visited >= MAX_NODES {
            out.truncated = true;
            break;
        }
        if node_ref.is_null() {
            continue;
        }
        visited += 1;

        let acc = match budgeted(deadline, acc_proxy(conn, &node_ref)).await {
            Ok(a) => a,
            Err(CallError::Timeout) => {
                out.truncated = true;
                break;
            }
            Err(CallError::Bus(_)) => continue,
        };

        let role_enum = match budgeted(deadline, async { acc.get_role().await }).await {
            Ok(r) => r,
            Err(CallError::Timeout) => {
                out.truncated = true;
                break;
            }
            Err(CallError::Bus(_)) => continue,
        };
        let raw_role = if matches!(role_enum, Role::Unknown | Role::Extended | Role::Invalid) {
            match budgeted(deadline, async { acc.get_role_name().await }).await {
                Ok(n) if !n.trim().is_empty() => n,
                Ok(_) => role_enum.name().to_string(),
                Err(CallError::Timeout) => {
                    out.truncated = true;
                    break;
                }
                Err(CallError::Bus(_)) => role_enum.name().to_string(),
            }
        } else {
            role_enum.name().to_string()
        };
        let mut role = normalize_role(&raw_role);

        let states = match budgeted(deadline, async { acc.get_state().await }).await {
            Ok(s) => s,
            Err(CallError::Timeout) => {
                out.truncated = true;
                break;
            }
            Err(CallError::Bus(_)) => StateSet::empty(),
        };
        let focused = states.contains(State::Focused);
        let enabled = states.contains(State::Enabled);
        let editable = states.contains(State::Editable);
        let focusable = states.contains(State::Focusable);
        let defunct = states.contains(State::Defunct) || states.contains(State::Stale);

        // Generic Text roles are only useful as editable/input targets. Read-only
        // paragraphs/labels are filtered out to keep the element list actionable.
        let generic_text = matches!(role_enum, Role::Text) && role == "textarea";
        let should_inspect = is_interactive_role(&role)
            && !defunct
            && (!generic_text || editable || focusable || focused);

        if should_inspect {
            let name = match budgeted(deadline, async { acc.name().await }).await {
                Ok(n) => n,
                Err(CallError::Timeout) => {
                    out.truncated = true;
                    break;
                }
                Err(CallError::Bus(_)) => String::new(),
            };
            let description = match budgeted(deadline, async { acc.description().await }).await {
                Ok(d) => d,
                Err(CallError::Timeout) => {
                    out.truncated = true;
                    break;
                }
                Err(CallError::Bus(_)) => String::new(),
            };

            let mut protected_hint = false;
            if matches!(
                role.as_str(),
                "textfield" | "textarea" | "searchfield" | "secure"
            ) {
                match budgeted(deadline, async { acc.get_attributes().await }).await {
                    Ok(attrs) => protected_hint = attrs_indicate_protected(&attrs),
                    Err(CallError::Timeout) => {
                        out.truncated = true;
                        break;
                    }
                    Err(CallError::Bus(_)) => {}
                }
            }
            let secure = detect_secure(&raw_role, protected_hint);
            if secure {
                role = "secure".to_string();
            }

            let (x, y, w, h) = match budgeted(deadline, comp_proxy(conn, &node_ref)).await {
                Ok(cp) => {
                    match budgeted(deadline, async { cp.get_extents(CoordType::Screen).await }).await {
                        Ok((x, y, w, h)) => (x, y, w, h),
                        Err(CallError::Timeout) => {
                            out.truncated = true;
                            break;
                        }
                        Err(CallError::Bus(_)) => (0, 0, 0, 0),
                    }
                }
                Err(CallError::Timeout) => {
                    out.truncated = true;
                    break;
                }
                Err(CallError::Bus(_)) => (0, 0, 0, 0),
            };

            let mut value: Option<String> = None;
            if !secure {
                if matches!(role.as_str(), "textfield" | "textarea" | "searchfield") {
                    match budgeted(deadline, text_proxy(conn, &node_ref)).await {
                        Ok(tp) => {
                            match budgeted(deadline, async { tp.character_count().await }).await {
                                Ok(count) if count > 0 => {
                                    let end = count.min(MAX_TEXT_VALUE_CHARS);
                                    match budgeted(deadline, async { tp.get_text(0, end).await }).await {
                                        Ok(text) if !text.trim().is_empty() => {
                                            value = Some(clean_label(&text));
                                        }
                                        Ok(_) => {}
                                        Err(CallError::Timeout) => {
                                            out.truncated = true;
                                            break;
                                        }
                                        Err(CallError::Bus(_)) => {}
                                    }
                                }
                                Ok(_) => {}
                                Err(CallError::Timeout) => {
                                    out.truncated = true;
                                    break;
                                }
                                Err(CallError::Bus(_)) => {}
                            }
                        }
                        Err(CallError::Timeout) => {
                            out.truncated = true;
                            break;
                        }
                        Err(CallError::Bus(_)) => {}
                    }
                } else if matches!(role.as_str(), "slider" | "spinbutton" | "progressbar") {
                    match budgeted(deadline, value_proxy(conn, &node_ref)).await {
                        Ok(vp) => {
                            match budgeted(deadline, async { vp.current_value().await }).await {
                                Ok(v) => value = format_numeric_value(v),
                                Err(CallError::Timeout) => {
                                    out.truncated = true;
                                    break;
                                }
                                Err(CallError::Bus(_)) => {}
                            }
                        }
                        Err(CallError::Timeout) => {
                            out.truncated = true;
                            break;
                        }
                        Err(CallError::Bus(_)) => {}
                    }
                }
            }

            let label = clean_label(if name.trim().is_empty() {
                &description
            } else {
                &name
            });
            let mut alt_labels = Vec::new();
            let desc_clean = clean_label(&description);
            if !desc_clean.is_empty() && desc_clean != label {
                alt_labels.push(desc_clean);
            }
            if !label.is_empty() && label != clean_label(&name) {
                let name_clean = clean_label(&name);
                if !name_clean.is_empty() && name_clean != label {
                    alt_labels.push(name_clean);
                }
            }

            if is_meaningful_element(
                &role,
                &label,
                value.as_deref(),
                w,
                h,
                focused,
            ) {
                if out.elements.len() >= MAX_ELEMENTS {
                    out.truncated = true;
                    break;
                }
                let ref_ = format!("e{}", out.elements.len() + 1);
                let element = Element {
                    ref_,
                    role: role.clone(),
                    label,
                    value,
                    x,
                    y,
                    w,
                    h,
                    focused: Some(focused),
                    enabled: Some(enabled),
                    secure,
                    alt_labels,
                };
                if focused {
                    out.focused = Some(element.clone());
                }
                if states.contains(State::IsDefault)
                    && matches!(role.as_str(), "button" | "switch")
                {
                    out.default_button = Some(element.clone());
                }
                out.elements.push(element);
            }
        }

        // Always walk children of containers (and still detect truncation at the
        // depth cap). Children are pushed in reverse so DFS emits natural order.
        match budgeted(deadline, async { acc.get_children().await }).await {
            Ok(children) => {
                if !children.is_empty() {
                    if depth >= MAX_DEPTH {
                        out.truncated = true;
                    } else {
                        for child in children.into_iter().rev() {
                            stack.push((child, depth + 1));
                        }
                    }
                }
            }
            Err(CallError::Timeout) => {
                out.truncated = true;
                break;
            }
            Err(CallError::Bus(_)) => {}
        }
    }

    out
}

async fn snapshot_async(
    pid: i32,
    app_name: Option<&str>,
    window_title: Option<&str>,
) -> Result<AtspiSnapshot, WingError> {
    let deadline = Instant::now() + TIME_BUDGET;
    let conn = open_accessibility_bus(deadline).await?;
    let apps = find_apps(&conn, deadline).await?;
    if apps.is_empty() {
        return Err(WingError::new(
            ErrorCode::NotFound,
            "No applications are registered with AT-SPI accessibility.",
        ));
    }

    let mut chosen_idx: Option<usize> = None;
    if pid > 0
        && let Some(idx) = apps
            .iter()
            .position(|a| a.pid.is_some_and(|p| p == pid as u32))
    {
        chosen_idx = Some(idx);
    }

    if chosen_idx.is_none()
        && let Some(wanted) = app_name
    {
        let lower = wanted.to_lowercase();
        if let Some(idx) = apps.iter().position(|a| {
            let n = a.name.to_lowercase();
            n == lower || n.contains(&lower) || lower.contains(&n)
        }) {
            chosen_idx = Some(idx);
        }
    }

    if chosen_idx.is_none()
        && let Some(wanted) = window_title
    {
        for (idx, app) in apps.iter().enumerate() {
            if app_has_matching_window(&conn, app, wanted, deadline).await {
                chosen_idx = Some(idx);
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
        }
    }

    let Some(idx) = chosen_idx else {
        let mut detail = String::new();
        if pid > 0 {
            detail.push_str(&format!("pid {pid}"));
        }
        if let Some(name) = app_name {
            if !detail.is_empty() {
                detail.push_str(", ");
            }
            detail.push_str(&format!("app “{name}”"));
        }
        if let Some(title) = window_title {
            if !detail.is_empty() {
                detail.push_str(", ");
            }
            detail.push_str(&format!("window “{title}”"));
        }
        if detail.is_empty() {
            detail.push_str("the requested target");
        }
        return Err(WingError::new(
            ErrorCode::NotFound,
            format!("No AT-SPI accessible application found for {detail}."),
        ));
    };

    let app = &apps[idx];
    let (window_ref, window_name, pre_truncated) =
        select_window(&conn, app, window_title, deadline).await?;
    let collected = collect_elements(&conn, &window_ref, deadline).await;

    Ok(AtspiSnapshot {
        app: app.name.clone(),
        window: if window_name.trim().is_empty() {
            window_title.unwrap_or(&app.name).to_string()
        } else {
            window_name
        },
        elements: collected.elements,
        truncated: collected.truncated || pre_truncated,
        focused: collected.focused,
        default_button: collected.default_button,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_mapping_covers_common_atspi_roles() {
        assert_eq!(normalize_role("push button"), "button");
        assert_eq!(normalize_role("ToggleButton"), "switch");
        assert_eq!(normalize_role("check box"), "checkbox");
        assert_eq!(normalize_role("radio button"), "radio");
        assert_eq!(normalize_role("combo box"), "combobox");
        assert_eq!(normalize_role("entry"), "textfield");
        assert_eq!(normalize_role("text"), "textarea");
        assert_eq!(normalize_role("password text"), "secure");
        assert_eq!(normalize_role("search field"), "searchfield");
        assert_eq!(normalize_role("link"), "link");
        assert_eq!(normalize_role("menu item"), "menuitem");
        assert_eq!(normalize_role("page tab"), "tab");
        assert_eq!(normalize_role("list item"), "listitem");
        assert_eq!(normalize_role("slider"), "slider");
        assert_eq!(normalize_role("window"), "window");
        assert_eq!(normalize_role("unknown"), "unknown");
    }

    #[test]
    fn secure_detection_uses_roles_and_hints_but_not_sensitive_state() {
        assert!(detect_secure("password text", false));
        assert!(detect_secure("secure text field", false));
        assert!(detect_secure("Entry", true));
        assert!(!detect_secure("entry", false));
        assert!(!detect_secure("button", false));

        let mut attrs = HashMap::new();
        attrs.insert("protected".into(), "true".into());
        assert!(attrs_indicate_protected(&attrs));
        attrs.insert("protected".into(), "false".into());
        assert!(!attrs_indicate_protected(&attrs));
    }

    #[test]
    fn label_cleaning_collapses_whitespace_controls_and_truncates() {
        assert_eq!(clean_label("  Save \n\t changes  "), "Save changes");
        assert_eq!(clean_label("a\u{0007}b"), "a b");
        let long = "x".repeat(MAX_LABEL_CHARS + 20);
        let cleaned = clean_label(&long);
        assert_eq!(cleaned.chars().count(), MAX_LABEL_CHARS);
        assert!(cleaned.ends_with('…'));
    }

    #[test]
    fn filtering_keeps_useful_interactive_elements_only() {
        assert!(is_interactive_role("button"));
        assert!(is_interactive_role("textfield"));
        assert!(is_interactive_role("secure"));
        assert!(is_interactive_role("listitem"));
        assert!(!is_interactive_role("label"));
        assert!(!is_interactive_role("window"));
        assert!(!is_interactive_role("panel"));

        assert!(is_meaningful_element("button", "Save", None, 10, 10, false));
        assert!(!is_meaningful_element("button", "", None, 10, 10, false));
        assert!(!is_meaningful_element("button", "Save", None, 0, 0, false));
        assert!(is_meaningful_element("button", "Save", None, 0, 0, true));
        assert!(is_meaningful_element("textfield", "", None, 10, 10, false));
        assert!(!is_meaningful_element("label", "Save", None, 10, 10, false));
        assert!(!is_meaningful_element("listitem", "", None, 10, 10, false));
    }

    #[test]
    fn numeric_values_format_compactly() {
        assert_eq!(format_numeric_value(5.0).as_deref(), Some("5"));
        assert_eq!(format_numeric_value(2.5).as_deref(), Some("2.5"));
        assert_eq!(format_numeric_value(1.25).as_deref(), Some("1.25"));
        assert_eq!(format_numeric_value(f64::NAN), None);
    }

    #[test]
    fn title_matching_is_case_insensitive_substring() {
        assert!(title_matches("Inbox — Mail", "inbox"));
        assert!(title_matches("Settings", "SETTINGS"));
        assert!(!title_matches("", "Settings"));
        assert!(!title_matches("Mail", ""));
    }
}
