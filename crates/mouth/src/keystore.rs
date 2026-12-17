//! Keys a person adds in Settings. They live in the macOS Keychain, never in config.json.

const SERVICE: &str = "com.mrigashira.wingman";
const MODELS_URL: &str = "https://generativelanguage.googleapis.com/v1beta/models?pageSize=1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Gemini,
    DeepSeek,
    OpenCodeGo,
}

impl Kind {
    fn account(self) -> &'static str {
        match self {
            Kind::Gemini => "gemini-api-key",
            Kind::DeepSeek => "deepseek-api-key",
            Kind::OpenCodeGo => "opencode-go-api-key",
        }
    }
    /// Environment variable, also tried as a title in the local `kps` vault.
    fn env(self) -> &'static str {
        match self {
            Kind::Gemini => "GEMINI_API_KEY",
            Kind::DeepSeek => "DEEPSEEK_API_KEY",
            Kind::OpenCodeGo => "opencode_go_api_key",
        }
    }
}

/// The key to use: the one added in Settings, else the environment, else the vault. May be slow.
pub fn load(kind: Kind) -> Option<String> {
    saved_key(kind).or_else(|| crate::gemini::load_api_key_with(|| std::env::var(kind.env()).ok(), || crate::gemini::kps_key(kind.env())))
}

#[cfg(target_os = "macos")]
pub fn saved_key(kind: Kind) -> Option<String> {
    let bytes = security_framework::passwords::get_generic_password(SERVICE, kind.account()).ok()?;
    String::from_utf8(bytes).ok().map(|k| k.trim().to_string()).filter(|k| !k.is_empty())
}

#[cfg(target_os = "macos")]
pub fn save_key(kind: Kind, key: &str) -> Result<(), String> {
    security_framework::passwords::set_generic_password(SERVICE, kind.account(), key.trim().as_bytes())
        .map_err(|e| format!("The Keychain didn't accept it: {e}"))
}

#[cfg(target_os = "macos")]
pub fn remove_key(kind: Kind) -> Result<(), String> {
    security_framework::passwords::delete_generic_password(SERVICE, kind.account())
        .map_err(|e| format!("The Keychain didn't remove it: {e}"))
}

#[cfg(not(target_os = "macos"))]
pub fn saved_key(_kind: Kind) -> Option<String> {
    None
}
#[cfg(not(target_os = "macos"))]
pub fn save_key(_kind: Kind, _key: &str) -> Result<(), String> {
    Err("Saving a key only works on a Mac for now. Set it as an environment variable instead.".into())
}
#[cfg(not(target_os = "macos"))]
pub fn remove_key(_kind: Kind) -> Result<(), String> {
    Ok(())
}

/// Tidy a pasted key. `None` when it can't be one.
pub fn clean(raw: &str) -> Option<String> {
    let key = raw.trim().trim_matches(['"', '\'']).trim();
    (key.len() > 20 && key.chars().all(|c| c.is_ascii_graphic())).then(|| key.to_string())
}

/// What Google's answer to a key check means.
fn verdict(status: u16) -> Result<(), String> {
    match status {
        200..=299 => Ok(()),
        // Busy or out of quota still means the key itself is real.
        429 => Ok(()),
        400 | 401 | 403 => Err("Google didn't accept this key. Copy it again from Google AI Studio.".into()),
        _ => Err("Google couldn't check the key just now. Try again in a minute.".into()),
    }
}

/// Ask Google whether a Gemini key works. Free: it only lists a model. Blocks for up to 10 s.
pub fn check_gemini(key: &str) -> Result<(), String> {
    let offline = |_| "Couldn't reach Google. Check your internet and try again.".to_string();
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(offline)?;
    let status = client.get(MODELS_URL).header("x-goog-api-key", key).send().map_err(offline)?.status();
    verdict(status.as_u16())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_keys_are_tidied_and_nonsense_is_refused() {
        let key = "AIzaTestTestTestTestTestTest";
        assert_eq!(clean(&format!("  \"{key}\"\n")).as_deref(), Some(key));
        assert_eq!(clean("short"), None);
        assert_eq!(clean("two words that are long enough"), None);
    }

    #[test]
    fn only_a_refusal_blames_the_key() {
        assert!(verdict(200).is_ok());
        assert!(verdict(429).is_ok());
        assert!(verdict(400).unwrap_err().contains("didn't accept"));
        assert!(verdict(503).unwrap_err().contains("Try again"));
    }
}
