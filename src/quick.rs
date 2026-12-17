//! Familiar commands that need no thinking: "open Calculator", "scroll down", "new tab".
//!
//! Asking the model costs about two seconds; these run at once through the same checked
//! [`Hands::act_for`](wingman_hands::Hands::act_for) path. Only an exact, whole-sentence match
//! counts. Anything else, or a quick command that fails, goes to Pi as usual.

use std::path::{Path, PathBuf};

use wingman_hands::Step;

#[derive(Debug, Clone)]
pub struct Quick {
    pub step: Step,
    /// Acts on whatever app is in front, instead of naming one.
    pub front: bool,
    /// Shown in the panel while it runs.
    pub doing: String,
}

const LEAD: &[&str] = &["hey", "ok", "okay", "please", "just", "now", "can you", "could you", "would you", "will you"];
const TAIL: &[&str] = &["please", "for me", "now", "thanks", "thank you"];
const OPEN: &[&str] = &["open up", "open", "launch", "start", "switch to", "go to", "bring up", "show me"];
const VENDORS: &[&str] = &["google", "microsoft", "adobe"];
/// One spoken "scroll down", in pixels.
const SCROLL: i32 = 500;

fn strip_lead<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    text.strip_prefix(word)?.strip_prefix(' ')
}

fn strip_tail<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    text.strip_suffix(word)?.strip_suffix(' ')
}

/// Drop polite words around the command.
fn core(mut text: &str) -> &str {
    while let Some(rest) = LEAD.iter().find_map(|w| strip_lead(text, w)).or_else(|| TAIL.iter().find_map(|w| strip_tail(text, w))) {
        text = rest;
    }
    text
}

fn squash(name: &str) -> String {
    name.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

/// The one installed app called `said`: its full name, or that minus the maker ("Chrome").
fn find_app<'a>(said: &str, apps: &'a [String]) -> Option<&'a String> {
    let said = squash(said);
    if said.is_empty() {
        return None;
    }
    if let Some(app) = apps.iter().find(|a| squash(a) == said) {
        return Some(app);
    }
    let mut hits = apps.iter().filter(|a| {
        let full = squash(a);
        VENDORS.iter().any(|v| full.strip_prefix(v) == Some(said.as_str()))
    });
    let hit = hits.next()?;
    hits.next().is_none().then_some(hit)
}

/// `text` must already be lower case without punctuation. `apps` are installed app names.
pub fn parse(text: &str, apps: impl FnOnce() -> Vec<String>) -> Option<Quick> {
    let text = core(text);
    let key = |combo: &str, doing: &str| {
        let step = Step { action: "key".into(), combo: Some(combo.into()), ..Default::default() };
        Some(Quick { step, front: true, doing: doing.into() })
    };
    let scroll = |dy: i32| {
        let step = Step { action: "scroll".into(), dx: Some(0), dy: Some(dy), ..Default::default() };
        Some(Quick { step, front: true, doing: "Scrolling".into() })
    };
    match text {
        "scroll down" | "scroll down a bit" | "page down" => return scroll(-SCROLL),
        "scroll up" | "scroll up a bit" | "page up" => return scroll(SCROLL),
        "new tab" | "open a new tab" | "open new tab" => return key("cmd+t", "Opening a tab"),
        "copy" | "copy that" | "copy this" => return key("cmd+c", "Copying"),
        "paste" | "paste it" | "paste that" | "paste it here" => return key("cmd+v", "Pasting"),
        "undo" | "undo that" => return key("cmd+z", "Undoing"),
        "select all" | "select everything" => return key("cmd+a", "Selecting"),
        _ => {}
    }
    let said = OPEN.iter().find_map(|w| strip_lead(text, w))?;
    let said = strip_lead(said, "the").or_else(|| strip_lead(said, "my")).unwrap_or(said);
    let apps = apps();
    let app = find_app(said, &apps).or_else(|| find_app(strip_tail(said, "app")?, &apps))?;
    let step = Step { action: "open".into(), app: Some(app.clone()), ..Default::default() };
    Some(Quick { step, front: false, doing: format!("Opening {app}") })
}

/// Names of the apps on this Mac, as Finder shows them. A folder listing, so always current.
pub fn installed_apps() -> Vec<String> {
    let mut dirs: Vec<PathBuf> = [
        "/Applications", "/Applications/Utilities", "/System/Applications", "/System/Applications/Utilities",
        "/System/Cryptexes/App/System/Applications",
    ].iter().map(PathBuf::from).collect();
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(Path::new(&home).join("Applications"));
    }
    let mut names = vec!["Finder".to_string()];
    for entry in dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "app")
            && let Some(name) = path.file_stem().and_then(|n| n.to_str())
        {
            names.push(name.to_string());
        }
    }
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apps() -> Vec<String> {
        ["Calculator", "Google Chrome", "Notes", "Microsoft Word", "FaceTime", "App Store", "Google Docs", "Microsoft Docs"]
            .map(String::from).to_vec()
    }

    fn opens(text: &str) -> Option<String> {
        parse(text, apps).and_then(|q| q.step.app)
    }

    #[test]
    fn opens_installed_apps_however_politely_asked() {
        for (said, app) in [
            ("open calculator", "Calculator"),
            ("hey can you open the calculator app for me please", "Calculator"),
            ("open chrome", "Google Chrome"),
            ("switch to google chrome", "Google Chrome"),
            ("launch face time", "FaceTime"),
            ("open the app store", "App Store"),
        ] {
            assert_eq!(opens(said).as_deref(), Some(app), "{said}");
        }
    }

    #[test]
    fn anything_unclear_is_left_to_pi() {
        for said in [
            "open", "open calculator and add two and two", "open my email", "open docs", "open the door",
            "dont open calculator", "why did you open calculator", "start", "start over", "scroll down to the prices",
            "copy the second paragraph", "undo the last three changes", "",
        ] {
            assert!(parse(said, apps).is_none(), "{said}");
        }
    }

    #[test]
    fn keys_and_scrolls_use_the_front_app_and_are_valid_steps() {
        for said in ["scroll down", "please scroll up", "new tab", "copy that", "paste", "undo", "select all"] {
            let q = parse(said, || panic!("no app list needed")).unwrap();
            assert!(q.front);
            wingman_hands::validate_step(&q.step).unwrap();
        }
        assert_eq!(parse("scroll down", Vec::new).unwrap().step.dy, Some(-SCROLL));
    }

    #[test]
    fn this_mac_has_apps() {
        if cfg!(target_os = "macos") {
            assert!(installed_apps().iter().any(|a| a == "Calculator"));
        }
    }
}
