//! Microphone probe: opens the default input and prints its RMS once a second.
//!
//! `cargo run -p wingman-ears --example audio_probe [seconds]`
//!
//! Proves the mic opens through cpal and that audio reaches the 16 kHz capture
//! pipeline. Default duration is 3 seconds.

use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use wingman_ears::audio::{AudioIn, CaptureConfig, CaptureEvent};

fn main() {
    let seconds: f32 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(3.0);
    let seconds = seconds.clamp(0.5, 60.0);

    let mut mic = match AudioIn::start(CaptureConfig::default()) {
        Ok(mic) => mic,
        Err(e) => {
            eprintln!("audio_probe: {e}");
            std::process::exit(1);
        }
    };
    println!(
        "mic open: {} Hz, {} ch -> {} Hz mono; probing {:.1}s",
        mic.input_rate(),
        mic.channels(),
        wingman_ears::audio::MIC_RATE,
        seconds
    );

    let started = Instant::now();
    let mut window_start = started;
    let mut sum_sq = 0.0f64;
    let mut levels = 0u64;

    loop {
        match mic.events().recv_timeout(Duration::from_millis(50)) {
            Ok(CaptureEvent::Level { rms, .. }) => {
                sum_sq += (rms as f64) * (rms as f64);
                levels += 1;
            }
            Ok(CaptureEvent::Utterance {
                samples,
                voiced,
                forced,
            }) => {
                println!(
                    "  utterance: {:.2}s total, {:.2}s voiced{}, {} samples",
                    samples.len() as f32 / wingman_ears::audio::MIC_RATE as f32,
                    voiced,
                    if forced { " (forced)" } else { "" },
                    samples.len()
                );
            }
            Ok(CaptureEvent::RequestEnded) => println!("  request ended"),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        let now = Instant::now();
        if now.duration_since(window_start) >= Duration::from_secs(1)
            || started.elapsed().as_secs_f32() >= seconds
        {
            let elapsed = now.duration_since(started).as_secs_f32().min(seconds);
            let rms = if levels > 0 {
                (sum_sq / levels as f64).sqrt() as f32
            } else {
                0.0
            };
            let dbfs = 20.0 * (rms.max(1e-6) as f64).log10();
            println!("{elapsed:>4.1}s  rms={rms:.5}  ({dbfs:.1} dBFS)  frames={levels}");
            window_start = now;
            sum_sq = 0.0;
            levels = 0;
            if started.elapsed().as_secs_f32() >= seconds {
                break;
            }
        }
    }

    mic.stop();
    println!("done");
}
