//! `wingman-mouth` — everything Wingman says.
//!
//! - [`tts`]: the [`TtsEngine`] trait (streaming 24 kHz mono f32 PCM chunks) and
//!   [`SentenceSplitter`], which turns streamed reply text into speakable sentences.
//! - [`gemini`]: Gemini TTS over HTTP SSE (the only voice) with an 8 s first-audio timeout.
//! - [`cache`]: stock-phrase cache keyed by `sha256(voice|text)` → WAV.
//! - [`metrics`]: per-turn latency struct appended to `latency.jsonl`.

pub mod cache;
pub mod gemini;
pub mod keystore;
pub mod spoken;
pub mod tts;

pub use cache::{PhraseCache, STOCK_PHRASES};
pub use gemini::GeminiTts;
pub use tts::{SAMPLE_RATE, SentenceSplitter, TtsEngine, TtsError};
