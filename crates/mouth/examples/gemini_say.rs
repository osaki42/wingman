//! Speak a line through Gemini TTS into a WAV: `cargo run -p wingman-mouth --example gemini_say -- "text" out.wav`
use std::time::Instant;
use wingman_core::config::WingmanConfig;
use wingman_mouth::{GeminiTts, TtsEngine, SAMPLE_RATE};
fn main() {
    let mut a = std::env::args().skip(1);
    let text = a.next().unwrap_or_else(|| "Hi, I'm Wingman. What can I do for you?".into());
    let out = a.next().unwrap_or_else(|| "/tmp/gemini_say.wav".into());
    let cfg = WingmanConfig::load();
    let tts = GeminiTts::from_config(&cfg).expect("no GEMINI_API_KEY");
    let t0 = Instant::now();
    let mut first = None;
    let mut pcm: Vec<f32> = Vec::new();
    tts.synthesize(&text, &mut |c| { first.get_or_insert(t0.elapsed()); pcm.extend(c); }).expect("tts failed");
    let spec = hound::WavSpec { channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(&out, spec).unwrap();
    for s in &pcm { w.write_sample((s.clamp(-1.0, 1.0) * 32767.0) as i16).unwrap(); }
    w.finalize().unwrap();
    println!("{} | first audio {:?} | total {:?} | {:.1}s audio -> {out}", tts.voice_id(), first.unwrap_or_default(), t0.elapsed(), pcm.len() as f32 / SAMPLE_RATE as f32);
}
