use crate::safety::FreedomLevel;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum VoiceChoice {
    /// Gemini TTS is the only voice. Old configs saying `"kokoro"` load as Gemini.
    #[default]
    #[serde(alias = "kokoro")]
    Gemini,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WingmanConfig {
    pub model: String,
    pub thinking: String,
    pub freedom: FreedomLevel,
    pub speak_replies: bool,
    /// Listen all the time. Off = only while the talk key is held.
    pub hands_free: bool,
    pub voice: VoiceChoice,
    pub gemini_voice: String,
    pub gemini_tts_model: String,
    /// Talk to Gemini Live: it hears the person and sees the screen directly, and answers in its own voice.
    pub live_voice: bool,
    /// App that opens web links, e.g. "Ardia". Empty: the Mac's default browser.
    pub browser: String,
    pub wake_name: String,
    pub awake_timeout: f64,
    pub piece_silence: f64,
    pub request_end_silence: f64,
    pub hold_timeout: f64,
    pub echo_cancellation: bool,
    pub max_tool_calls: u32,
    pub max_request_seconds: f64,
    pub fresh_session_after: f64,
    /// Let Wingman hand terminal, file and skill work to Pi. Off: it works alone.
    pub use_pi: bool,
    /// Model Pi uses, as `provider/id`.
    pub pi_model: String,
}

impl Default for WingmanConfig {
    fn default() -> Self {
        Self {
            model: "deepseek/deepseek-flash".into(),
            thinking: "off".into(),
            // Sending, deleting and the like ask first; Full access is a choice.
            freedom: FreedomLevel::AskRisky,
            speak_replies: true,
            hands_free: false,
            voice: VoiceChoice::Gemini,
            gemini_voice: "Sulafat".into(),
            gemini_tts_model: "gemini-3.8-flash-lite-tts".into(),
            live_voice: false,
            browser: String::new(),
            wake_name: "wingman".into(),
            awake_timeout: 20.0,
            piece_silence: 0.4,
            request_end_silence: 0.8,
            hold_timeout: 8.0,
            echo_cancellation: true,
            max_tool_calls: 40,
            max_request_seconds: 300.0,
            fresh_session_after: 600.0,
            use_pi: false,
            pi_model: "opencode-go/deepseek-v4.1-flash".into(),
        }
    }
}

impl WingmanConfig {
    pub fn effective_gemini_voice(&self) -> &str {
        if self.gemini_voice.trim().is_empty() { "Sulafat" } else { self.gemini_voice.trim() }
    }
    pub fn effective_gemini_model(&self) -> &str {
        if self.gemini_tts_model.trim().is_empty() { "gemini-3.8-flash-lite-tts" } else { self.gemini_tts_model.trim() }
    }
}

pub fn config_dir() -> PathBuf {
    directories::ProjectDirs::from("", "", "Wingman")
        .map(|d| d.config_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from(".wingman"))
}

pub fn data_dir() -> PathBuf {
    directories::ProjectDirs::from("", "", "Wingman")
        .map(|d| d.data_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from(".wingman"))
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

impl WingmanConfig {
    pub fn load_from(path: &std::path::Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default()
    }
    pub fn load() -> Self {
        Self::load_from(&config_path())
    }
    pub fn save_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let data = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, data)
    }
    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&config_path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_work_without_pi() {
        let c = WingmanConfig::default();
        assert!(!c.use_pi);
        assert_eq!(c.voice, VoiceChoice::Gemini);
        assert_eq!(c.freedom, FreedomLevel::AskRisky);
        assert_eq!(c.effective_gemini_voice(), "Sulafat");
        assert_eq!(c.effective_gemini_model(), "gemini-3.8-flash-lite-tts");
    }

    #[test]
    fn missing_fields_get_defaults_and_roundtrip() {
        let c: WingmanConfig = serde_json::from_str(r#"{"brain":"pi","freedom":"askRisky","voice":"gemini"}"#).unwrap();
        assert_eq!(c.voice, VoiceChoice::Gemini);
        assert_eq!(c.model, "deepseek/deepseek-flash");
        let tmp = std::env::temp_dir().join(format!("wingman-cfg-{}.json", std::process::id()));
        c.save_to(&tmp).unwrap();
        let back = WingmanConfig::load_from(&tmp);
        assert_eq!(back, c);
        std::fs::remove_file(tmp).ok();
    }

    #[test]
    fn blank_voices_fall_back() {
        let mut c = WingmanConfig { gemini_voice: "".into(), ..Default::default() };
        assert_eq!(c.effective_gemini_voice(), "Sulafat");
        c.gemini_voice = "Aoede".into();
        assert_eq!(c.effective_gemini_voice(), "Aoede");
    }

    #[test]
    fn old_kokoro_config_loads_as_gemini() {
        let c: WingmanConfig = serde_json::from_str(r#"{"voice":"kokoro","tts_voice":"af_heart"}"#).unwrap();
        assert_eq!(c.voice, VoiceChoice::Gemini);
    }

    #[test]
    fn old_pi_configs_now_work_directly() {
        let c: WingmanConfig = serde_json::from_str(r#"{"model":"opencode-go/deepseek-v4.1-flash","brain":"pi"}"#).unwrap();
        assert!(!c.use_pi);
        assert_eq!(c.model, "opencode-go/deepseek-v4.1-flash");
    }
}
