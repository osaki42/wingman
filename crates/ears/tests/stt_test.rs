//! Parakeet STT tests against the pinned model in `resources/stt-parakeet/`.
//!
//! The model is not committed: the app downloads it on first launch. When it is missing
//! these tests pass with a SKIP notice so `cargo test` stays green on a fresh checkout.

use std::path::Path;
use std::time::Instant;

use wingman_ears::stt::{self, ParakeetStt, SttEngine, STT_RATE};

fn read_wav(path: &Path) -> Vec<f32> {
    let mut r = hound::WavReader::open(path).unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
    let spec = r.spec();
    assert_eq!(spec.channels, 1);
    let pcm: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => r.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect(),
        hound::SampleFormat::Float => r.samples::<f32>().map(|s| s.unwrap()).collect(),
    };
    // Linear resample to 16 kHz.
    let ratio = spec.sample_rate as f64 / STT_RATE as f64;
    let n = (pcm.len() as f64 / ratio) as usize;
    (0..n)
        .map(|i| {
            let x = i as f64 * ratio;
            let j = x as usize;
            let f = (x - j as f64) as f32;
            let a = pcm[j];
            let b = *pcm.get(j + 1).unwrap_or(&a);
            a + (b - a) * f
        })
        .collect()
}

#[test]
fn parakeet_transcribes_bundled_test_wav() {
    let Some(dir) = stt::find_model_dir() else {
        println!("SKIP: Parakeet not downloaded; open the app once first");
        return;
    };
    let mut engine = ParakeetStt::from_model_dir(&dir, 4).expect("load parakeet");
    let wav = std::fs::read_dir(dir.join("test_wavs"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().map(|e| e == "wav").unwrap_or(false) && p.file_name().unwrap().to_string_lossy().starts_with("en"))
        .or_else(|| std::fs::read_dir(dir.join("test_wavs")).unwrap().flatten().map(|e| e.path()).next())
        .expect("a test wav");
    let pcm = read_wav(&wav);
    // Feed like the live pipeline (20 ms chunks), then finalize.
    for c in pcm.chunks(320) {
        assert!(engine.feed(c).is_none(), "whole-phrase engine has no partials");
    }
    let t0 = Instant::now();
    let text = engine.finalize();
    println!("{} -> {text:?} in {:?}", wav.display(), t0.elapsed());
    assert!(text.split_whitespace().count() >= 3, "expected a real transcript, got {text:?}");
    // Engine resets after finalize.
    assert_eq!(engine.finalize(), "");
}

#[test]
fn missing_or_empty_model_dir_errors() {
    assert!(ParakeetStt::from_model_dir(Path::new("/nonexistent/wingman-stt"), 1).is_err());
    let empty = std::env::temp_dir().join(format!("wingman-stt-empty-{}", std::process::id()));
    std::fs::create_dir_all(&empty).unwrap();
    assert!(ParakeetStt::from_model_dir(&empty, 1).is_err());
    std::fs::remove_dir_all(&empty).ok();
}
