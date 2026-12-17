//! Gemini TTS over HTTP SSE (port of `GeminiTTS` from the Swift app's
//! `Speaker.swift`).
//!
//! The API streams base64 PCM16 (24 kHz mono) inside SSE `data:` lines of the
//! shape `{"delta":{"type":"audio","data":"..."}}` and ends with `data: [DONE]`.
//! If no audio arrives within the first-audio timeout (8 s by default) or the
//! stream ends without audio, [`TtsEngine::synthesize`] returns an error.

use crate::tts::{TtsEngine, TtsError, validate_text};
use base64::Engine as _;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};
use wingman_core::config::WingmanConfig;

pub const DEFAULT_ENDPOINT: &str = "https://generativelanguage.googleapis.com/v1beta/interactions";
/// Style hint sent with every request (same as the Swift app).
pub const DEFAULT_STYLE: &str = "warm, calm and quick, like a trusted assistant";
/// How long to wait for the first audio chunk before giving up (fallback).
pub const DEFAULT_FIRST_AUDIO_TIMEOUT: Duration = Duration::from_secs(8);
/// Longest silence between audio chunks once speech has started.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How often a request checks whether it was cancelled.
const POLL_STEP: Duration = Duration::from_millis(50);
/// Environment variable checked first for the API key.
pub const KEY_ENV: &str = "GEMINI_API_KEY";

/// Builds the Gemini TTS request body (port of `GeminiTTS.requestBody`).
pub fn request_body(text: &str, model: &str, voice: &str, style: &str) -> Value {
    json!({
        "model": model,
        "input": [{
            "type": "user_input",
            "content": [{
                "type": "text",
                "text": text,
                "annotations": [{
                    "type": "speech_metadata",
                    "style": style
                }]
            }]
        }],
        "response_format": { "type": "audio" },
        "generation_config": { "speech_config": [{ "voice": voice }] },
        "stream": true
    })
}

/// Extracts raw PCM16 LE 24 kHz mono bytes from one SSE `data:` line
/// (port of `GeminiTTS.audioChunk(fromSSELine:)`). `[DONE]`, comments, other
/// delta types and malformed lines return `None`.
pub fn audio_chunk_from_sse_line(line: &str) -> Option<Vec<u8>> {
    let trimmed = line.trim();
    let json_text = trimmed.strip_prefix("data:")?.trim();
    if json_text.is_empty() || json_text == "[DONE]" {
        return None;
    }
    let obj: Value = serde_json::from_str(json_text).ok()?;
    let delta = obj.get("delta")?;
    if delta.get("type")?.as_str()? != "audio" {
        return None;
    }
    let b64 = delta.get("data")?.as_str()?;
    base64::engine::general_purpose::STANDARD.decode(b64).ok()
}

fn pcm16_to_f32(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
        .collect()
}

/// Loads the Gemini API key: the one added in Settings, else `GEMINI_API_KEY`
/// from the environment, else on
/// macOS `~/.local/bin/kps GEMINI_API_KEY`. `None` means Gemini TTS is
/// unavailable and replies are shown, not spoken.
pub fn load_api_key() -> Option<String> {
    crate::keystore::load(crate::keystore::Kind::Gemini)
}

/// Injectable core of [`load_api_key`] (env lookup, then vault lookup).
pub fn load_api_key_with(env: impl Fn() -> Option<String>, kps: impl Fn() -> Option<String>) -> Option<String> {
    if let Some(key) = env() {
        let key = key.trim().to_string();
        if !key.is_empty() {
            return Some(key);
        }
    }
    kps().map(|k| k.trim().to_string()).filter(|k| k.len() > 20)
}

#[cfg(target_os = "macos")]
pub(crate) fn kps_key(title: &str) -> Option<String> {
    let home = std::env::var("HOME").ok()?;
    let kps = PathBuf::from(&home).join(".local/bin/kps");
    if !kps.is_file() {
        return None;
    }
    let path = format!("{home}/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin");
    let out = std::process::Command::new(&kps)
        .arg(title)
        .env("PATH", path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn kps_key(_title: &str) -> Option<String> {
    None
}

/// Streaming Gemini TTS client.
#[derive(Debug, Clone)]
pub struct GeminiTts {
    endpoint: String,
    api_key: String,
    model: String,
    voice: String,
    style: String,
    first_audio_timeout: Duration,
}

impl GeminiTts {
    pub fn new(api_key: impl Into<String>, model: impl Into<String>, voice: impl Into<String>) -> Self {
        Self {
            endpoint: DEFAULT_ENDPOINT.to_string(),
            api_key: api_key.into(),
            model: model.into(),
            voice: voice.into(),
            style: DEFAULT_STYLE.to_string(),
            first_audio_timeout: DEFAULT_FIRST_AUDIO_TIMEOUT,
        }
    }

    /// Builds a client from config; `None` when no API key is available.
    pub fn from_config(config: &WingmanConfig) -> Option<Self> {
        let key = load_api_key()?;
        Some(Self::new(key, config.effective_gemini_model(), config.effective_gemini_voice()))
    }

    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }

    pub fn with_style(mut self, style: impl Into<String>) -> Self {
        self.style = style.into();
        self
    }

    pub fn with_first_audio_timeout(mut self, timeout: Duration) -> Self {
        self.first_audio_timeout = timeout;
        self
    }
}

impl TtsEngine for GeminiTts {
    fn voice_id(&self) -> String {
        format!("gemini:{}", self.voice)
    }

    fn synthesize(&self, text: &str, on_chunk: &mut dyn FnMut(Vec<f32>)) -> Result<(), TtsError> {
        self.synthesize_until(text, on_chunk, &|| false)
    }

    fn synthesize_until(
        &self,
        text: &str,
        on_chunk: &mut dyn FnMut(Vec<f32>),
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), TtsError> {
        let text = validate_text(text)?;
        let body = request_body(text, &self.model, &self.voice, &self.style).to_string();
        let client = http_client()?;

        let (tx, rx) = mpsc::channel::<Result<Vec<f32>, TtsError>>();
        let endpoint = self.endpoint.clone();
        let key = self.api_key.clone();
        std::thread::spawn(move || {
            if let Err(err) = stream_request(&client, &endpoint, &key, &body, &tx) {
                let _ = tx.send(Err(err));
            }
        });

        let mut got_audio = false;
        let mut waiting_since = Instant::now();
        loop {
            if cancelled() {
                return Ok(()); // dropping `rx` ends the request thread at its next chunk
            }
            let limit = if got_audio { STALL_TIMEOUT } else { self.first_audio_timeout };
            let step = POLL_STEP.min(limit.saturating_sub(waiting_since.elapsed()));
            match rx.recv_timeout(step) {
                Ok(Ok(chunk)) => {
                    got_audio = true;
                    waiting_since = Instant::now();
                    if !chunk.is_empty() {
                        on_chunk(chunk);
                    }
                }
                Ok(Err(err)) => return Err(err),
                Err(mpsc::RecvTimeoutError::Timeout) if waiting_since.elapsed() < limit => {}
                Err(mpsc::RecvTimeoutError::Timeout) if got_audio => {
                    return Err(TtsError::Timeout("Gemini TTS stalled mid-stream".into()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(TtsError::Timeout(format!("Gemini TTS produced no audio within {limit:?}")));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) if got_audio => return Ok(()),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(TtsError::Http("Gemini TTS stream ended without audio".into()));
                }
            }
        }
    }
}

/// One shared client, so later lines reuse the open connection instead of a new TLS handshake.
fn http_client() -> Result<reqwest::blocking::Client, TtsError> {
    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c.clone());
    }
    let c = reqwest::blocking::Client::builder()
        .connect_timeout(DEFAULT_FIRST_AUDIO_TIMEOUT)
        .timeout(None)
        .build()
        .map_err(|e| TtsError::Http(e.to_string()))?;
    Ok(CLIENT.get_or_init(|| c).clone())
}

/// Worker-thread body: POST the request and forward decoded audio chunks.
fn stream_request(
    client: &reqwest::blocking::Client,
    endpoint: &str,
    key: &str,
    body: &str,
    tx: &mpsc::Sender<Result<Vec<f32>, TtsError>>,
) -> Result<(), TtsError> {
    let response = client
        .post(endpoint)
        .header("x-goog-api-key", key)
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .map_err(|e| TtsError::Http(e.to_string()))?;
    let status = response.status();
    if !status.is_success() {
        let mut text = String::new();
        let _ = response.take(400).read_to_string(&mut text);
        return Err(TtsError::Http(format!("Gemini TTS HTTP {}: {text}", status.as_u16())));
    }
    for line in BufReader::new(response).lines() {
        let line = line.map_err(|e| TtsError::Http(e.to_string()))?;
        let Some(bytes) = audio_chunk_from_sse_line(&line) else { continue };
        let chunk = pcm16_to_f32(&bytes);
        if chunk.is_empty() {
            continue;
        }
        // Receiver gone (caller timed out or stopped): stop reading.
        if tx.send(Ok(chunk)).is_err() {
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::thread::{self, JoinHandle};
    use std::time::Instant;

    #[derive(Debug)]
    struct CapturedRequest {
        request_line: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl CapturedRequest {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
        }
    }

    fn b64_samples(samples: &[i16]) -> String {
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn audio_sse_line(samples: &[i16]) -> String {
        format!("data: {}\n\n", json!({ "delta": { "type": "audio", "data": b64_samples(samples) } }))
    }

    fn read_request(stream: &mut std::net::TcpStream) -> CapturedRequest {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        let header_end = loop {
            let n = stream.read(&mut tmp).expect("read request");
            assert!(n > 0, "client closed before sending headers");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let mut lines = head.split("\r\n");
        let request_line = lines.next().unwrap_or_default().to_string();
        let mut headers = Vec::new();
        let mut content_length = 0usize;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                let k = k.trim().to_ascii_lowercase();
                let v = v.trim().to_string();
                if k == "content-length" {
                    content_length = v.parse().unwrap_or(0);
                }
                headers.push((k, v));
            }
        }
        let mut body = buf[header_end + 4..].to_vec();
        while body.len() < content_length {
            let n = stream.read(&mut tmp).expect("read body");
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        CapturedRequest { request_line, headers, body: String::from_utf8_lossy(&body).to_string() }
    }

    /// Accepts one request on a loopback port, replies with `status` + `body`
    /// (after `delay` so tests can exercise timeouts), and returns the captured
    /// request plus the endpoint URL to point the client at.
    fn spawn_server(
        status: &'static str,
        body: Vec<u8>,
        delay: Duration,
    ) -> (String, JoinHandle<CapturedRequest>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let captured = read_request(&mut stream);
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).expect("write response head");
            stream.flush().expect("flush head");
            if !delay.is_zero() {
                thread::sleep(delay);
            }
            let _ = stream.write_all(&body);
            let _ = stream.flush();
            captured
        });
        (format!("http://{addr}/v1beta/interactions"), handle)
    }

    #[test]
    fn request_body_matches_swift_payload() {
        let body = request_body("Hello.", "gemini-3.8-flash-lite-tts", "Sulafat", DEFAULT_STYLE);
        let expected = json!({
            "model": "gemini-3.8-flash-lite-tts",
            "input": [{
                "type": "user_input",
                "content": [{
                    "type": "text",
                    "text": "Hello.",
                    "annotations": [{ "type": "speech_metadata", "style": "warm, calm and quick, like a trusted assistant" }]
                }]
            }],
            "response_format": { "type": "audio" },
            "generation_config": { "speech_config": [{ "voice": "Sulafat" }] },
            "stream": true
        });
        assert_eq!(body, expected);
    }

    #[test]
    fn audio_chunk_parser_ignores_done_and_non_audio_lines() {
        let good = format!("data: {}\n", json!({ "delta": { "type": "audio", "data": b64_samples(&[1, -2, 3]) } }));
        let decoded = audio_chunk_from_sse_line(&good).expect("audio line");
        assert_eq!(decoded.len(), 6);
        assert_eq!(i16::from_le_bytes([decoded[0], decoded[1]]), 1);
        assert_eq!(i16::from_le_bytes([decoded[2], decoded[3]]), -2);
        assert_eq!(i16::from_le_bytes([decoded[4], decoded[5]]), 3);

        assert_eq!(audio_chunk_from_sse_line("data: [DONE]"), None);
        assert_eq!(audio_chunk_from_sse_line("data: [DONE]\r\n"), None);
        assert_eq!(audio_chunk_from_sse_line("data: "), None);
        assert_eq!(audio_chunk_from_sse_line(""), None);
        assert_eq!(audio_chunk_from_sse_line(": keep-alive"), None);
        assert_eq!(audio_chunk_from_sse_line("event: message"), None);
        assert_eq!(audio_chunk_from_sse_line("data: not json"), None);
        assert_eq!(
            audio_chunk_from_sse_line(r#"data: {"delta":{"type":"text","data":"aGk="}}"#),
            None
        );
        // Invalid base64 is skipped rather than treated as audio.
        assert_eq!(
            audio_chunk_from_sse_line(r#"data: {"delta":{"type":"audio","data":"!!!"}}"#),
            None
        );
    }

    #[test]
    fn api_key_prefers_env_and_validates_kps_output() {
        let long_kps = "kps-key-that-is-definitely-long-enough";
        assert_eq!(
            load_api_key_with(|| Some(" env-key \n".into()), || Some(long_kps.into())),
            Some("env-key".into())
        );
        assert_eq!(
            load_api_key_with(|| Some("   ".into()), || Some(format!(" {long_kps}\n"))),
            Some(long_kps.into())
        );
        // Blank env falls through; short kps output is rejected.
        assert_eq!(load_api_key_with(|| None, || Some("short".into())), None);
        assert_eq!(load_api_key_with(|| Some("".into()), || None), None);
        assert_eq!(load_api_key_with(|| None, || Some(long_kps.into())), Some(long_kps.into()));
    }

    #[test]
    fn decodes_three_sse_chunks_and_ignores_done() {
        let mut body = Vec::new();
        body.extend_from_slice(b": keep-alive\n\n");
        body.extend_from_slice(audio_sse_line(&[0, 16384]).as_bytes());
        body.extend_from_slice(audio_sse_line(&[-16384, 32767]).as_bytes());
        body.extend_from_slice(
            format!("data: {}\n\n", json!({ "delta": { "type": "text", "data": "aGk=" } })).as_bytes(),
        );
        body.extend_from_slice(audio_sse_line(&[100]).as_bytes());
        body.extend_from_slice(b"data: [DONE]\n\n");

        let (endpoint, server) = spawn_server("200 OK", body, Duration::ZERO);
        let tts = GeminiTts::new("test-key", "gemini-3.8-flash-lite-tts", "Sulafat").with_endpoint(&endpoint);
        assert_eq!(tts.voice_id(), "gemini:Sulafat");

        let mut chunks: Vec<Vec<f32>> = Vec::new();
        tts.synthesize("Hello.", &mut |chunk| chunks.push(chunk)).expect("synthesize");
        assert_eq!(chunks.len(), 3, "expected three audio chunks, got {chunks:?}");
        assert_eq!(chunks[0], vec![0.0, 0.5]);
        assert_eq!(chunks[1].len(), 2);
        assert!((chunks[1][0] + 0.5).abs() < 1e-6, "{:?}", chunks[1]);
        assert!((chunks[1][1] - 32767.0 / 32768.0).abs() < 1e-6, "{:?}", chunks[1]);
        assert_eq!(chunks[2].len(), 1);
        assert!((chunks[2][0] - 100.0 / 32768.0).abs() < 1e-6, "{:?}", chunks[2]);

        let req = server.join().expect("server thread");
        assert_eq!(req.request_line, "POST /v1beta/interactions HTTP/1.1");
        assert_eq!(req.header("x-goog-api-key"), Some("test-key"));
        assert_eq!(req.header("content-type"), Some("application/json"));
        let sent: Value = serde_json::from_str(&req.body).expect("request body is JSON");
        assert_eq!(sent, request_body("Hello.", "gemini-3.8-flash-lite-tts", "Sulafat", DEFAULT_STYLE));
    }

    #[test]
    fn times_out_when_first_audio_is_late() {
        // Headers arrive immediately, audio only after 1.2s; the client gives up at 250ms.
        let body = audio_sse_line(&[1000]).into_bytes();
        let (endpoint, server) = spawn_server("200 OK", body, Duration::from_millis(1200));
        let tts = GeminiTts::new("test-key", "gemini-3.8-flash-lite-tts", "Sulafat")
            .with_endpoint(&endpoint)
            .with_first_audio_timeout(Duration::from_millis(250));

        let start = Instant::now();
        let mut chunks = Vec::new();
        let err = tts.synthesize("Hello.", &mut |c| chunks.push(c)).unwrap_err();
        let elapsed = start.elapsed();
        assert!(matches!(err, TtsError::Timeout(_)), "expected Timeout, got {err:?}");
        assert!(chunks.is_empty(), "no audio should be emitted on timeout");
        assert!(elapsed < Duration::from_millis(1000), "took {elapsed:?}, timeout not enforced");

        let _ = server.join();
    }

    #[test]
    fn http_errors_and_empty_streams_are_errors() {
        let (endpoint, server) = spawn_server("403 Forbidden", b"permission denied".to_vec(), Duration::ZERO);
        let tts = GeminiTts::new("bad-key", "m", "v").with_endpoint(&endpoint);
        let err = tts.synthesize_all("Hello.").unwrap_err();
        match err {
            TtsError::Http(msg) => assert!(msg.contains("403"), "{msg}"),
            other => panic!("expected Http error, got {other:?}"),
        }
        let _ = server.join();

        // Stream with only [DONE] (no audio at all) must error so callers fall back.
        let (endpoint, server) = spawn_server("200 OK", b"data: [DONE]\n\n".to_vec(), Duration::ZERO);
        let tts = GeminiTts::new("k", "m", "v").with_endpoint(&endpoint);
        let err = tts.synthesize_all("Hello.").unwrap_err();
        assert!(matches!(err, TtsError::Http(_)), "expected Http, got {err:?}");
        let _ = server.join();
    }

    #[test]
    fn empty_text_is_refused_before_any_request() {
        let tts = GeminiTts::new("k", "m", "v").with_endpoint("http://127.0.0.1:1/never");
        assert_eq!(tts.synthesize_all("  "), Err(TtsError::EmptyText));
    }
}
