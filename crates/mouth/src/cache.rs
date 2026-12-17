//! Stock-phrase cache: phrases such as "Done." are synthesized once and stored
//! as 16-bit PCM WAV under `<app data>/voice-cache/<sha256(voice|text)>.wav`,
//! so later turns load the audio instantly without touching the engine.

use crate::tts::{SAMPLE_RATE, TtsEngine, TtsError};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Phrases synthesized at app start so the common short replies are instant.
pub const STOCK_PHRASES: [&str; 3] = ["Done.", "All done.", "Is that okay?"];
/// Said when a task finished and the model had no words for it.
pub const DONES: [&str; 2] = ["Done.", "All done."];

/// Cache key: hex SHA-256 of `voice + "|" + text`.
pub fn cache_key(voice: &str, text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(voice.as_bytes());
    hasher.update(b"|");
    hasher.update(text.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Encodes 24 kHz mono f32 samples as a 16-bit PCM WAV file.
pub fn encode_wav(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_len = samples.len() * 2;
    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    for &sample in samples {
        let clamped = sample.clamp(-1.0, 1.0);
        let value = (clamped * 32767.0).round() as i16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

/// Decodes a 16-bit PCM mono WAV file into `(sample_rate, samples)`.
pub fn decode_wav(bytes: &[u8]) -> Option<(u32, Vec<f32>)> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12;
    let mut sample_rate = 0u32;
    let mut channels = 0u16;
    let mut bits = 0u16;
    let mut data: Option<&[u8]> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        pos += 8;
        let end = pos.checked_add(size)?.min(bytes.len());
        let body = &bytes[pos..end];
        match id {
            b"fmt " if body.len() >= 16 => {
                let format = u16::from_le_bytes([body[0], body[1]]);
                if format != 1 {
                    return None;
                }
                channels = u16::from_le_bytes([body[2], body[3]]);
                sample_rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
                bits = u16::from_le_bytes([body[14], body[15]]);
            }
            b"data" => data = Some(body),
            _ => {}
        }
        // Chunks are word-aligned.
        pos = end + (size & 1);
    }
    if channels != 1 || bits != 16 {
        return None;
    }
    let data = data?;
    let samples = data
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
        .collect();
    Some((sample_rate, samples))
}

/// Stock-phrase cache rooted at a directory (default `<app data>/voice-cache`).
#[derive(Debug, Clone)]
pub struct PhraseCache {
    dir: PathBuf,
}

impl Default for PhraseCache {
    fn default() -> Self {
        Self::new()
    }
}

impl PhraseCache {
    /// Cache inside the platform app data directory (`wingman_core::config::data_dir`).
    pub fn new() -> Self {
        Self { dir: wingman_core::config::data_dir().join("voice-cache") }
    }

    pub fn with_dir(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path_for(&self, voice: &str, text: &str) -> PathBuf {
        self.dir.join(format!("{}.wav", cache_key(voice, text)))
    }

    /// Returns cached audio (24 kHz f32) for `voice` + `text`, if present and valid.
    pub fn get(&self, voice: &str, text: &str) -> Option<Vec<f32>> {
        let bytes = std::fs::read(self.path_for(voice, text)).ok()?;
        let (rate, samples) = decode_wav(&bytes)?;
        if rate != SAMPLE_RATE {
            return None;
        }
        Some(samples)
    }

    /// Stores audio for `voice` + `text` as a PCM16 WAV (atomic replace).
    pub fn put(&self, voice: &str, text: &str, samples: &[f32]) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let path = self.path_for(voice, text);
        let tmp = path.with_extension("wav.tmp");
        std::fs::write(&tmp, encode_wav(samples, SAMPLE_RATE))?;
        std::fs::rename(&tmp, &path)
    }

    /// Returns cached audio, or synthesizes through `engine` and caches the result.
    pub fn synthesize_cached(&self, engine: &dyn TtsEngine, text: &str) -> Result<Vec<f32>, TtsError> {
        let voice = engine.voice_id();
        if let Some(hit) = self.get(&voice, text) {
            return Ok(hit);
        }
        let audio = engine.synthesize_all(text)?;
        if let Err(err) = self.put(&voice, text, &audio) {
            eprintln!("wingman-mouth: could not cache phrase {text:?}: {err}");
        }
        Ok(audio)
    }

    /// Streams cached audio in one chunk, or synthesizes live (forwarding each
    /// chunk to `on_chunk`) and caches the complete result afterwards.
    pub fn synthesize_stream(
        &self,
        engine: &dyn TtsEngine,
        text: &str,
        on_chunk: &mut dyn FnMut(Vec<f32>),
    ) -> Result<(), TtsError> {
        let voice = engine.voice_id();
        if let Some(hit) = self.get(&voice, text) {
            on_chunk(hit);
            return Ok(());
        }
        let mut full = Vec::new();
        engine.synthesize(text, &mut |chunk| {
            full.extend_from_slice(&chunk);
            on_chunk(chunk);
        })?;
        if let Err(err) = self.put(&voice, text, &full) {
            eprintln!("wingman-mouth: could not cache phrase {text:?}: {err}");
        }
        Ok(())
    }

    /// Synthesizes every [`STOCK_PHRASES`] entry not yet cached for the engine's
    /// voice. Returns how many phrases were synthesized.
    pub fn prewarm(&self, engine: &dyn TtsEngine) -> usize {
        let voice = engine.voice_id();
        let mut synthesized = 0;
        for phrase in STOCK_PHRASES {
            if self.get(&voice, phrase).is_some() {
                continue;
            }
            match self.synthesize_cached(engine, phrase) {
                Ok(_) => synthesized += 1,
                Err(err) => eprintln!("wingman-mouth: prewarm failed for {phrase:?}: {err}"),
            }
        }
        synthesized
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Deterministic fake engine: one chunk per character, counting calls.
    struct FakeTts {
        voice: String,
        calls: AtomicUsize,
        fail: bool,
        chunk_size: usize,
    }

    impl FakeTts {
        fn new(voice: &str) -> Self {
            Self { voice: voice.into(), calls: AtomicUsize::new(0), fail: false, chunk_size: 0 }
        }
        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl TtsEngine for FakeTts {
        fn voice_id(&self) -> String {
            self.voice.clone()
        }
        fn synthesize(&self, text: &str, on_chunk: &mut dyn FnMut(Vec<f32>)) -> Result<(), TtsError> {
            crate::tts::validate_text(text)?;
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(TtsError::Synthesis("fake failure".into()));
            }
            let samples: Vec<f32> = text.bytes().map(|b| (b as f32 / 255.0) * 0.5).collect();
            if self.chunk_size == 0 || samples.len() <= self.chunk_size {
                on_chunk(samples);
            } else {
                for chunk in samples.chunks(self.chunk_size) {
                    on_chunk(chunk.to_vec());
                }
            }
            Ok(())
        }
    }

    fn temp_cache(tag: &str) -> PhraseCache {
        let dir = std::env::temp_dir().join(format!(
            "wingman-mouth-cache-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        PhraseCache::with_dir(&dir)
    }

    #[test]
    fn key_depends_on_voice_and_text() {
        let a = cache_key("kokoro:af_heart", "Done.");
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(a, cache_key("kokoro:af_heart", "Done."));
        assert_ne!(a, cache_key("kokoro:af_bella", "Done."), "voice must change the hash");
        assert_ne!(a, cache_key("kokoro:af_heart", "Done!"), "text must change the hash");
        assert_ne!(a, cache_key("gemini:Sulafat", "Done."));
    }

    #[test]
    fn wav_roundtrip_is_16bit_mono_24k() {
        let samples: Vec<f32> = (0..100).map(|i| (i as f32 / 100.0) * 2.0 - 1.0).collect();
        let wav = encode_wav(&samples, SAMPLE_RATE);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + samples.len() * 2);
        let (rate, back) = decode_wav(&wav).expect("decode");
        assert_eq!(rate, 24_000);
        assert_eq!(back.len(), samples.len());
        for (a, b) in samples.iter().zip(&back) {
            assert!((a - b).abs() < 0.001, "{a} vs {b}");
        }
        assert_eq!(decode_wav(b"not a wav"), None);
        assert_eq!(decode_wav(&wav[..30]), None);
    }

    #[test]
    fn second_call_does_not_hit_engine() {
        let cache = temp_cache("second-call");
        let engine = FakeTts::new("kokoro:af_heart");
        let first = cache.synthesize_cached(&engine, "On it.").expect("first synthesis");
        assert_eq!(engine.calls(), 1);
        assert!(!first.is_empty());
        assert!(cache.path_for("kokoro:af_heart", "On it.").exists());

        let second = cache.synthesize_cached(&engine, "On it.").expect("cached");
        assert_eq!(engine.calls(), 1, "second call must be served from cache");
        assert_eq!(second.len(), first.len());
        for (a, b) in first.iter().zip(&second) {
            assert!((a - b).abs() < 0.001);
        }

        // A different voice misses the cache and calls the engine again.
        let other_voice = FakeTts::new("kokoro:af_bella");
        cache.synthesize_cached(&other_voice, "On it.").expect("other voice");
        assert_eq!(other_voice.calls(), 1);
        let _ = std::fs::remove_dir_all(cache.dir());
    }

    #[test]
    fn stream_uses_cache_and_forwards_chunks() {
        let cache = temp_cache("stream");
        let engine = FakeTts { chunk_size: 3, ..FakeTts::new("kokoro:af_heart") };
        let mut first_chunks: Vec<Vec<f32>> = Vec::new();
        cache.synthesize_stream(&engine, "Done.", &mut |c| first_chunks.push(c)).expect("stream");
        assert!(first_chunks.len() > 1, "live synthesis should stream multiple chunks");
        assert_eq!(engine.calls(), 1);

        let mut cached_chunks: Vec<Vec<f32>> = Vec::new();
        cache.synthesize_stream(&engine, "Done.", &mut |c| cached_chunks.push(c)).expect("cached stream");
        assert_eq!(engine.calls(), 1, "cached stream must not hit the engine");
        assert_eq!(cached_chunks.len(), 1, "cached audio is returned as one chunk");
        let live: Vec<f32> = first_chunks.concat();
        assert_eq!(live.len(), cached_chunks[0].len());
        let _ = std::fs::remove_dir_all(cache.dir());
    }

    #[test]
    fn prewarm_synthesizes_each_stock_phrase_once() {
        let cache = temp_cache("prewarm");
        let engine = FakeTts::new("kokoro:af_heart");
        assert_eq!(cache.prewarm(&engine), STOCK_PHRASES.len());
        for p in &DONES {
            assert!(STOCK_PHRASES.contains(p), "{p} must be prewarmed");
        }
        assert_eq!(engine.calls(), STOCK_PHRASES.len());
        for phrase in STOCK_PHRASES {
            assert!(cache.get("kokoro:af_heart", phrase).is_some(), "missing cache for {phrase:?}");
        }
        // Second warm-up is a no-op.
        assert_eq!(cache.prewarm(&engine), 0);
        assert_eq!(engine.calls(), STOCK_PHRASES.len());

        // One missing phrase is the only one synthesized.
        let cache2 = temp_cache("prewarm-partial");
        cache2.put("kokoro:af_heart", "Done.", &[0.1; 10]).unwrap();
        let engine2 = FakeTts::new("kokoro:af_heart");
        assert_eq!(cache2.prewarm(&engine2), STOCK_PHRASES.len() - 1);
        assert_eq!(engine2.calls(), STOCK_PHRASES.len() - 1);
        let _ = std::fs::remove_dir_all(cache.dir());
        let _ = std::fs::remove_dir_all(cache2.dir());
    }

    #[test]
    fn engine_failures_are_not_cached() {
        let cache = temp_cache("failure");
        let failing = FakeTts { fail: true, ..FakeTts::new("kokoro:af_heart") };
        assert!(matches!(cache.synthesize_cached(&failing, "Done."), Err(TtsError::Synthesis(_))));
        assert!(cache.get("kokoro:af_heart", "Done.").is_none());
        let working = FakeTts::new("kokoro:af_heart");
        assert_eq!(cache.prewarm(&working), STOCK_PHRASES.len());
        assert_eq!(working.calls(), STOCK_PHRASES.len());
        let _ = std::fs::remove_dir_all(cache.dir());
    }
}
