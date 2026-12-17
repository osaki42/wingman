//! `cargo run -p wingman-ears --example parakeet_probe -- file16k.wav`
fn main() {
    let path = std::env::args().nth(1).expect("wav");
    let mut r = hound::WavReader::open(&path).unwrap();
    let pcm: Vec<f32> = r.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect();
    eprintln!("step: load");
    let dir = wingman_ears::stt::find_model_dir().expect("model");
    let stt = wingman_ears::ParakeetStt::from_model_dir(&dir, 4).expect("create");
    eprintln!("step: created; transcribing {} samples", pcm.len());
    let t = std::time::Instant::now();
    let text = stt.transcribe(&pcm);
    eprintln!("step: done {:?} -> {text:?}", t.elapsed());
}
