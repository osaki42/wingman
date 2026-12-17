//! Local speech-to-text with NVIDIA Parakeet TDT 0.6B v3 (int8 ONNX via sherpa-onnx).
//!
//! Our VAD already cuts speech into phrases, and Parakeet is an
//! offline (whole-phrase) recognizer, so [`SttEngine::feed`] just buffers PCM and
//! [`SttEngine::finalize`] transcribes the phrase in one pass (~0.1–0.3 s on Apple silicon).
//! Model files live in `resources/stt-parakeet/` (downloaded by the app on first launch).
//! Nothing leaves the machine.

use std::fmt;
use std::path::{Path, PathBuf};

use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig};

/// Sample rate the recognizer expects.
pub const STT_RATE: i32 = 16_000;
/// Directory name of the pinned model inside `resources/stt-parakeet/`.
pub const MODEL_DIR_NAME: &str = "sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8";
/// Resource folder holding the model directory.
pub const RESOURCE_DIR: &str = "stt-parakeet";
/// Silence padded after each phrase so the last word is not clipped.
const TAIL_PAD_SECONDS: f32 = 0.3;

/// Phrase recognizer: feed PCM as it arrives, get the transcript on finalize.
pub trait SttEngine: Send {
    /// Feed 16 kHz mono `f32` PCM. Returns an updated partial transcript when the engine has
    /// one (Parakeet is whole-phrase, so it returns `None`).
    fn feed(&mut self, pcm: &[f32]) -> Option<String>;
    /// Finish the phrase and return the final transcript. Resets the engine.
    fn finalize(&mut self) -> String;
    /// Drop any in-progress phrase.
    fn reset(&mut self);
}

#[derive(Debug, Clone, PartialEq)]
pub enum SttError {
    ModelNotFound(String),
    Init(String),
}

impl fmt::Display for SttError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SttError::ModelNotFound(m) => write!(f, "STT model not found: {m}"),
            SttError::Init(m) => write!(f, "STT init failed: {m}"),
        }
    }
}

impl std::error::Error for SttError {}

/// Resolve the Parakeet model directory.
///
/// Checks `WINGMAN_STT_MODEL_DIR`, then `resources/stt-parakeet` relative to the working
/// directory, the repo root (dev/tests), and the executable (including a macOS `.app`
/// `Contents/Resources/stt-parakeet`).
pub fn find_model_dir() -> Option<PathBuf> {
    for root in model_roots() {
        if is_model_dir(&root) {
            return Some(root);
        }
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && is_model_dir(p))
            .collect();
        dirs.sort();
        if let Some(d) = dirs.into_iter().next() {
            return Some(d);
        }
    }
    None
}

fn model_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(dir) = std::env::var("WINGMAN_STT_MODEL_DIR") {
        roots.push(PathBuf::from(dir));
    }
    // Downloaded on first launch (shared by every build on this machine).
    roots.push(crate::models::parakeet_root());
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd.join("resources").join(RESOURCE_DIR));
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    roots.push(manifest.join("..").join("..").join("resources").join(RESOURCE_DIR));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.join("resources").join(RESOURCE_DIR));
            roots.push(dir.join("..").join("Resources").join(RESOURCE_DIR));
        }
    }
    roots
}

fn is_model_dir(dir: &Path) -> bool {
    dir.join("tokens.txt").is_file()
        && find_model_file(dir, "encoder").is_some()
        && find_model_file(dir, "decoder").is_some()
        && find_model_file(dir, "joiner").is_some()
}

/// Find `{prefix}.onnx`, or any `{prefix}*.onnx` (e.g. `encoder.int8.onnx`) in `dir`.
fn find_model_file(dir: &Path, prefix: &str) -> Option<String> {
    let exact = dir.join(format!("{prefix}.onnx"));
    if exact.is_file() {
        return Some(exact.to_string_lossy().into_owned());
    }
    let mut names: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with(prefix) && n.ends_with(".onnx"))
                    .unwrap_or(false)
        })
        .collect();
    names.sort();
    names
        .into_iter()
        .next()
        .map(|p| p.to_string_lossy().into_owned())
}

/// Parakeet TDT (NeMo transducer) through sherpa-onnx's offline recognizer.
pub struct ParakeetStt {
    recognizer: OfflineRecognizer,
    buf: Vec<f32>,
}

impl ParakeetStt {
    /// Load `encoder*.onnx`, `decoder*.onnx`, `joiner*.onnx`, `tokens.txt` from `dir`.
    pub fn from_model_dir(dir: &Path, num_threads: i32) -> Result<Self, SttError> {
        if !is_model_dir(dir) {
            return Err(SttError::ModelNotFound(dir.display().to_string()));
        }
        let encoder = find_model_file(dir, "encoder")
            .ok_or_else(|| SttError::ModelNotFound("encoder onnx".into()))?;
        let decoder = find_model_file(dir, "decoder")
            .ok_or_else(|| SttError::ModelNotFound("decoder onnx".into()))?;
        let joiner = find_model_file(dir, "joiner")
            .ok_or_else(|| SttError::ModelNotFound("joiner onnx".into()))?;
        let tokens = dir.join("tokens.txt").to_string_lossy().into_owned();

        // Mirror sherpa-onnx's own nemo_parakeet example: defaults for features / model type
        // (the NeMo loader reads feat_dim=128 etc. from the model metadata).
        let mut config = OfflineRecognizerConfig::default();
        config.model_config.transducer = OfflineTransducerModelConfig {
            encoder: Some(encoder),
            decoder: Some(decoder),
            joiner: Some(joiner),
        };
        config.model_config.tokens = Some(tokens);
        config.model_config.num_threads = num_threads.max(1);
        config.model_config.provider = Some("cpu".to_string());
        config.model_config.debug = std::env::var_os("WINGMAN_STT_DEBUG").is_some();

        let recognizer = OfflineRecognizer::create(&config)
            .ok_or_else(|| SttError::Init(format!("could not create recognizer for {}", dir.display())))?;
        Ok(Self { recognizer, buf: Vec::new() })
    }

    /// Load from `resources/stt-parakeet/` (see [`find_model_dir`]).
    pub fn from_resources() -> Result<Self, SttError> {
        let dir = find_model_dir().ok_or_else(|| {
            SttError::ModelNotFound(
                "resources/stt-parakeet (Wingman downloads it on first launch)".into(),
            )
        })?;
        Self::from_model_dir(&dir, 4)
    }

    /// Transcribe one whole phrase.
    pub fn transcribe(&self, pcm: &[f32]) -> String {
        if pcm.is_empty() {
            return String::new();
        }
        // An offline stream accepts audio exactly once, so append the tail pad before feeding.
        let mut audio = Vec::with_capacity(pcm.len() + (STT_RATE as f32 * TAIL_PAD_SECONDS) as usize);
        audio.extend_from_slice(pcm);
        audio.resize(audio.len() + (STT_RATE as f32 * TAIL_PAD_SECONDS) as usize, 0.0);
        let stream = self.recognizer.create_stream();
        stream.accept_waveform(STT_RATE, &audio);
        self.recognizer.decode(&stream);
        stream.get_result().map(|r| r.text.trim().to_string()).unwrap_or_default()
    }
}

impl SttEngine for ParakeetStt {
    fn feed(&mut self, pcm: &[f32]) -> Option<String> {
        self.buf.extend_from_slice(pcm);
        None
    }

    fn finalize(&mut self) -> String {
        let pcm = std::mem::take(&mut self.buf);
        self.transcribe(&pcm)
    }

    fn reset(&mut self) {
        self.buf.clear();
    }
}
