//! The text-to-speech contract shared by every mouth engine, plus the streaming
//! sentence splitter that turns a reply into speakable sentences as it arrives.

use std::fmt;

/// Sample rate of every chunk produced by [`TtsEngine`] (Hz, mono f32 in `-1.0..=1.0`).
pub const SAMPLE_RATE: u32 = 24_000;

/// Everything that can go wrong while producing speech.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TtsError {
    /// The text was empty or whitespace only; engines refuse to synthesize it.
    EmptyText,
    /// The engine cannot run (missing model, missing API key, ...). Callers fall back.
    Unavailable(String),
    /// No audio arrived in time (first chunk or mid-stream). Callers fall back.
    Timeout(String),
    /// Network/HTTP failure (Gemini TTS).
    Http(String),
    /// The engine ran but failed to produce audio.
    Synthesis(String),
    /// Local I/O failure.
    Io(String),
}

impl fmt::Display for TtsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyText => write!(f, "text is empty"),
            Self::Unavailable(msg) => write!(f, "engine unavailable: {msg}"),
            Self::Timeout(msg) => write!(f, "timed out: {msg}"),
            Self::Http(msg) => write!(f, "http error: {msg}"),
            Self::Synthesis(msg) => write!(f, "synthesis failed: {msg}"),
            Self::Io(msg) => write!(f, "io error: {msg}"),
        }
    }
}

impl std::error::Error for TtsError {}

impl From<std::io::Error> for TtsError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value.to_string())
    }
}

/// Trims `text` and refuses empty input.
pub fn validate_text(text: &str) -> Result<&str, TtsError> {
    let trimmed = text.trim();
    if trimmed.is_empty() { Err(TtsError::EmptyText) } else { Ok(trimmed) }
}

/// A streaming speech engine.
///
/// `on_chunk` is invoked with 24 kHz mono f32 PCM in `-1.0..=1.0` as soon as each
/// chunk is ready, so the first chunk can play before the utterance is finished.
pub trait TtsEngine: Send + Sync {
    /// Stable identifier for the voice, used as the stock-phrase cache key prefix
    /// (`"kokoro:af_heart"`, `"gemini:Sulafat"`).
    fn voice_id(&self) -> String;

    /// Synthesizes `text`. Whitespace-only text returns [`TtsError::EmptyText`].
    fn synthesize(&self, text: &str, on_chunk: &mut dyn FnMut(Vec<f32>)) -> Result<(), TtsError>;

    /// Like [`TtsEngine::synthesize`], but gives up quietly once `cancelled` returns true
    /// (the person interrupted), so the next line doesn't wait behind a dead one.
    fn synthesize_until(
        &self,
        text: &str,
        on_chunk: &mut dyn FnMut(Vec<f32>),
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<(), TtsError> {
        self.synthesize(text, on_chunk)
    }

    /// Convenience: collect the whole utterance into one buffer.
    fn synthesize_all(&self, text: &str) -> Result<Vec<f32>, TtsError> {
        let mut all = Vec::new();
        self.synthesize(text, &mut |chunk| all.extend_from_slice(&chunk))?;
        Ok(all)
    }
}

/// Splits streamed reply text into speakable sentences.
///
/// A sentence ends at `.`, `!` or `?` (or a newline) followed by whitespace or the
/// end of the buffered text, so the first sentence is emitted as soon as its
/// terminator arrives even if more deltas follow. Short greetings ("Hi.") are
/// emitted immediately; the remainder stays buffered until [`flush`](Self::flush).
#[derive(Debug, Default)]
pub struct SentenceSplitter {
    buf: String,
}

impl SentenceSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a delta of reply text; returns every sentence completed so far.
    pub fn push(&mut self, delta: &str) -> Vec<String> {
        self.buf.push_str(delta);
        self.take_complete()
    }

    /// Returns the remaining buffered text once the reply has ended.
    pub fn flush(&mut self) -> Option<String> {
        let rest = self.buf.trim();
        let out = if rest.is_empty() { None } else { Some(rest.to_string()) };
        self.buf.clear();
        out
    }

    /// Text buffered so far that is not yet a complete sentence.
    pub fn pending(&self) -> &str {
        &self.buf
    }

    fn take_complete(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        loop {
            // Drop leading whitespace so a newline boundary can never sit at index 0.
            let lead = self.buf.len() - self.buf.trim_start().len();
            if lead > 0 {
                self.buf.drain(..lead);
            }
            if self.buf.is_empty() {
                break;
            }
            let Some(end) = next_boundary(&self.buf) else { break };
            let sentence = self.buf[..end].trim().to_string();
            self.buf.drain(..end);
            if !sentence.is_empty() {
                out.push(sentence);
            }
        }
        out
    }
}

/// Byte offset just past the first sentence boundary in `s`, if any.
fn next_boundary(s: &str) -> Option<usize> {
    let mut i = 0;
    while i < s.len() {
        let c = s[i..].chars().next().unwrap();
        let clen = c.len_utf8();
        if c == '\n' {
            return Some(i);
        }
        if matches!(c, '.' | '!' | '?') {
            // Consume a run of terminators ("?!", "...").
            let mut j = i + clen;
            while let Some(nc) = s[j..].chars().next() {
                if matches!(nc, '.' | '!' | '?') { j += nc.len_utf8(); } else { break; }
            }
            // Allow closing quotes/brackets directly after the punctuation.
            let mut k = j;
            while let Some(nc) = s[k..].chars().next() {
                if matches!(nc, '"' | '\'' | ')' | ']' | '}' | '”' | '’') { k += nc.len_utf8(); } else { break; }
            }
            if k == s.len() {
                return Some(k);
            }
            if s[k..].chars().next().is_some_and(char::is_whitespace) {
                return Some(k);
            }
            i = k;
            continue;
        }
        i += clen;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeEngine {
        voice: String,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl TtsEngine for FakeEngine {
        fn voice_id(&self) -> String {
            self.voice.clone()
        }
        fn synthesize(&self, text: &str, on_chunk: &mut dyn FnMut(Vec<f32>)) -> Result<(), TtsError> {
            let text = validate_text(text)?;
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            on_chunk(vec![0.1; text.len()]);
            Ok(())
        }
    }

    #[test]
    fn empty_text_is_refused() {
        assert_eq!(validate_text(""), Err(TtsError::EmptyText));
        assert_eq!(validate_text("   \n\t "), Err(TtsError::EmptyText));
        assert_eq!(validate_text("  Hi  "), Ok("Hi"));
        let engine = FakeEngine { voice: "fake".into(), calls: 0.into() };
        assert_eq!(engine.synthesize_all("  "), Err(TtsError::EmptyText));
        assert_eq!(engine.synthesize_all("hello").unwrap().len(), 5);
    }

    #[test]
    fn emits_first_sentence_immediately_and_streams_remainder() {
        let mut s = SentenceSplitter::new();
        assert_eq!(s.push("Hello there."), vec!["Hello there.".to_string()]);
        assert_eq!(s.push(" How are"), Vec::<String>::new());
        assert_eq!(s.pending(), "How are");
        assert_eq!(s.push(" you doing?"), vec!["How are you doing?".to_string()]);
        assert_eq!(s.flush(), None);
    }

    #[test]
    fn short_greeting_is_emitted_at_first_boundary() {
        let mut s = SentenceSplitter::new();
        assert_eq!(s.push("Hi."), vec!["Hi.".to_string()]);
        assert_eq!(s.push(" Done!"), vec!["Done!".to_string()]);
    }

    #[test]
    fn multiple_sentences_in_one_delta() {
        let mut s = SentenceSplitter::new();
        assert_eq!(s.push("One. Two! Three?"), vec!["One.", "Two!", "Three?"]);
        assert_eq!(s.flush(), None);
    }

    #[test]
    fn splits_across_delta_boundaries() {
        let mut s = SentenceSplitter::new();
        let mut got = Vec::new();
        for delta in ["The file is ", "open", " now. Should I ", "close it", "?"] {
            got.extend(s.push(delta));
        }
        assert_eq!(got, vec!["The file is open now.", "Should I close it?"]);
    }

    #[test]
    fn decimals_and_infix_punctuation_do_not_split() {
        let mut s = SentenceSplitter::new();
        assert_eq!(s.push("Pi is 3.14 today"), Vec::<String>::new());
        assert_eq!(s.flush(), Some("Pi is 3.14 today".to_string()));
    }

    #[test]
    fn terminator_runs_and_closing_quotes_stay_attached() {
        let mut s = SentenceSplitter::new();
        assert_eq!(s.push("Really?! Yes"), vec!["Really?!"]);
        assert_eq!(s.push(" he said \"hi.\" Then"), vec!["Yes he said \"hi.\""]);
        assert_eq!(s.pending(), "Then");
        assert_eq!(s.flush(), Some("Then".to_string()));
    }

    #[test]
    fn flush_returns_trailing_text_without_terminator() {
        let mut s = SentenceSplitter::new();
        assert_eq!(s.push("No punctuation yet"), Vec::<String>::new());
        assert_eq!(s.flush(), Some("No punctuation yet".to_string()));
        assert_eq!(s.flush(), None);
    }

    #[test]
    fn newline_ends_a_sentence_and_whitespace_is_ignored() {
        let mut s = SentenceSplitter::new();
        assert_eq!(s.push("First line\nSecond line"), vec!["First line"]);
        assert_eq!(s.pending(), "Second line");
        assert_eq!(s.flush(), Some("Second line".to_string()));
        assert_eq!(s.push("   \n  "), Vec::<String>::new());
    }
}
