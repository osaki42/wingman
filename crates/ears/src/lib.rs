//! Wingman's ears: voice activity detection, microphone capture, speaker
//! playback and local streaming speech-to-text.
//!
//! - [`vad`]: pure energy VAD state machine (port of the Swift `VoiceDetector`).
//! - [`audio`]: cpal capture (mono, 16 kHz, 250 ms pre-roll) and playback
//!   (24 kHz PCM16 queue with a loudness callback), plus the pure pieces.
//! - [`stt`]: [`stt::SttEngine`] trait and the Parakeet (sherpa-onnx) implementation.
//! - [`models`]: first-launch download of the Parakeet model.

pub mod audio;
pub mod models;
pub mod stt;
pub mod vad;

pub use audio::{AudioIn, AudioOut, Capture, CaptureConfig, CaptureEvent};
pub use stt::{ParakeetStt, SttEngine, SttError};
pub use vad::{Vad, VadConfig, VadEvent};
