//! Audio pipeline tests: pure capture state machine (ring buffer, pre-roll,
//! utterance cutting), resampling and downmix. No audio hardware needed.

use std::f32::consts::PI;

use wingman_ears::audio::{
    Capture, CaptureConfig, CaptureEvent, MIC_RATE, MonoResampler, downmix_mono, playback_level,
    resample_all, rms,
};
use wingman_ears::vad::VadConfig;

const CHUNK: usize = 320; // 20 ms at 16 kHz

fn const_chunk(level: f32) -> Vec<f32> {
    vec![level; CHUNK]
}

fn sine(amp: f32, freq: f32, rate: u32, samples: usize) -> Vec<f32> {
    (0..samples)
        .map(|i| amp * (2.0 * PI * freq * i as f32 / rate as f32).sin())
        .collect()
}

/// Rough frequency estimate from zero crossings in the middle of the buffer.
fn estimate_freq(samples: &[f32], rate: u32) -> f32 {
    let n = samples.len();
    let a = n / 4;
    let b = (n * 3) / 4;
    let mut crossings = 0usize;
    let mut prev = samples[a];
    for &s in &samples[a + 1..b] {
        if (prev < 0.0) != (s < 0.0) {
            crossings += 1;
        }
        prev = s;
    }
    let secs = (b - a) as f32 / rate as f32;
    crossings as f32 / (2.0 * secs)
}

// MARK: helpers

#[test]
fn rms_and_downmix_mono() {
    assert_eq!(rms(&[]), 0.0);
    assert!((rms(&[0.5, -0.5, 0.5, -0.5]) - 0.5).abs() < 1e-6);
    assert!((rms(&sine(0.25, 440.0, 16_000, 16_000)) - 0.25 * 0.7071).abs() < 0.01);

    // Stereo: left 1.0, right 0.0 -> mono 0.5; left 0.8, right -0.4 -> 0.2.
    let stereo = [1.0f32, 0.0, 0.8, -0.4];
    let mono = downmix_mono(&stereo, 2);
    assert_eq!(mono.len(), 2);
    assert!((mono[0] - 0.5).abs() < 1e-6);
    assert!((mono[1] - 0.2).abs() < 1e-6);

    // Mono passes through unchanged.
    assert_eq!(downmix_mono(&[0.1, 0.2, 0.3], 1), vec![0.1, 0.2, 0.3]);
}

#[test]
fn playback_level_matches_swift_scaling() {
    assert_eq!(playback_level(0.0), 0.0);
    assert!((playback_level(0.1) - 0.5).abs() < 1e-6);
    assert_eq!(playback_level(0.5), 1.0);
    assert_eq!(playback_level(2.0), 1.0);
}

// MARK: resampling

#[test]
fn resample_all_48k_to_16k_keeps_length_rms_and_tone() {
    let input = sine(0.5, 1000.0, 48_000, 48_000); // 1 s, 1 kHz
    let out = resample_all(&input, 48_000, 16_000);
    assert!(
        (out.len() as i64 - 16_000).abs() <= 2,
        "len = {} (want 16000)",
        out.len()
    );
    let r = rms(&out[800..out.len() - 800]);
    assert!((r - 0.3536).abs() < 0.03, "rms = {r}");
    let f = estimate_freq(&out, 16_000);
    assert!((f - 1000.0).abs() < 30.0, "freq = {f}");
}

#[test]
fn resample_all_44k1_to_16k() {
    let input = sine(0.4, 600.0, 44_100, 44_100); // 1 s, 600 Hz
    let out = resample_all(&input, 44_100, 16_000);
    assert!(
        (out.len() as i64 - 16_000).abs() <= 3,
        "len = {} (want 16000)",
        out.len()
    );
    let f = estimate_freq(&out, 16_000);
    assert!((f - 600.0).abs() < 30.0, "freq = {f}");
}

#[test]
fn resample_all_24k_to_48k_doubles_length() {
    let input = sine(0.4, 500.0, 24_000, 24_000); // 1 s at 24 kHz (TTS rate)
    let out = resample_all(&input, 24_000, 48_000);
    assert!(
        (out.len() as i64 - 48_000).abs() <= 4,
        "len = {} (want 48000)",
        out.len()
    );
    let f = estimate_freq(&out, 48_000);
    assert!((f - 500.0).abs() < 30.0, "freq = {f}");
}

#[test]
fn resample_same_rate_is_identity() {
    let input = vec![0.1, -0.2, 0.3, 0.0];
    assert_eq!(resample_all(&input, 16_000, 16_000), input);
    assert!(resample_all(&[], 48_000, 16_000).is_empty());
}

#[test]
fn streaming_resampler_handles_arbitrary_chunk_sizes() {
    let input = sine(0.5, 440.0, 48_000, 48_000); // 1 s at 48 kHz
    let mut r = MonoResampler::new(48_000, 16_000).unwrap();
    let mut out = Vec::new();
    // Irregular chunk sizes like a real cpal callback.
    for (i, chunk) in input.chunks(1000).enumerate() {
        let take = chunk.len().min(200 + (i % 5) * 137);
        out.extend(r.push(&chunk[..take]));
        if take < chunk.len() {
            out.extend(r.push(&chunk[take..]));
        }
    }
    // One final partial chunk drains the buffered tail.
    out.extend(r.flush_partial());
    assert!(
        out.len() >= 15_800 && out.len() <= 16_400,
        "streamed len = {}",
        out.len()
    );
    let r_rms = rms(&out[800..out.len() - 800]);
    assert!((r_rms - 0.3536).abs() < 0.04, "rms = {r_rms}");
    let f = estimate_freq(&out, 16_000);
    assert!((f - 440.0).abs() < 25.0, "freq = {f}");
}

// MARK: capture state machine

fn feed(cap: &mut Capture, samples: &[f32], events: &mut Vec<CaptureEvent>) {
    events.extend(cap.process(samples));
}

fn calibrate(cap: &mut Capture, events: &mut Vec<CaptureEvent>) {
    // 1 s of quiet room: passes calibration, settles the floor.
    for _ in 0..50 {
        feed(cap, &const_chunk(0.001), events);
    }
    events.clear();
}

fn utterances(events: &[CaptureEvent]) -> Vec<&CaptureEvent> {
    events
        .iter()
        .filter(|e| matches!(e, CaptureEvent::Utterance { .. }))
        .collect()
}

#[test]
fn capture_cuts_an_utterance_with_preroll_and_tail() {
    let mut cap = Capture::new(CaptureConfig::default());
    let mut events = Vec::new();
    calibrate(&mut cap, &mut events);

    // 0.5 s of speech (RMS 0.1), then 1.2 s of room noise.
    let mut speech_at = 0usize;
    for i in 0..25 {
        if i == 0 {
            speech_at = events.len();
        }
        feed(&mut cap, &const_chunk(0.1), &mut events);
    }
    // Quiet burst of 0.001 (below stay threshold) for 1.2 s.
    let mut request_end_chunk = None;
    for i in 0..60 {
        let before = events.len();
        feed(&mut cap, &const_chunk(0.001), &mut events);
        if events[before..]
            .iter()
            .any(|e| matches!(e, CaptureEvent::RequestEnded))
        {
            request_end_chunk = Some(i);
        }
    }

    // Levels were emitted while listening (throttled to ~30 ms).
    let levels: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            CaptureEvent::Level { level, rms } => Some((*level, *rms)),
            _ => None,
        })
        .collect();
    assert!(levels.len() > 35, "level events = {}", levels.len());
    let max_level = levels.iter().map(|(l, _)| *l).fold(0.0f32, f32::max);
    assert!(max_level > 0.5, "speech level = {max_level}");
    let min_rms = levels.iter().map(|(_, r)| *r).fold(f32::MAX, f32::min);
    assert!(min_rms < 0.01, "quiet rms = {min_rms}");

    // Exactly one utterance + one request end, in that order.
    let utts = utterances(&events);
    assert_eq!(utts.len(), 1, "utterances: {utts:?}");
    let utt_pos = events
        .iter()
        .position(|e| matches!(e, CaptureEvent::Utterance { .. }))
        .unwrap();
    let end_pos = events
        .iter()
        .position(|e| matches!(e, CaptureEvent::RequestEnded))
        .expect("request ended");
    assert!(utt_pos < end_pos, "request end must follow the piece");

    let CaptureEvent::Utterance {
        samples,
        voiced,
        forced,
    } = &events[utt_pos]
    else {
        unreachable!()
    };
    assert!(!forced);
    assert!((*voiced - 0.5).abs() < 0.06, "voiced = {voiced}");

    // 0.35 s pre-roll + 0.5 s speech + 0.2 s tail, minus one chunk boundary.
    let secs = samples.len() as f32 / MIC_RATE as f32;
    assert!((0.85..=1.15).contains(&secs), "utterance secs = {secs}");

    // It really starts with pre-roll (quiet), then the loud speech.
    let pre = rms(&samples[..4000]);
    assert!(pre < 0.02, "pre-roll rms = {pre}");
    let mid = rms(&samples[7000..12_000]);
    assert!(mid > 0.05, "speech rms = {mid}");

    // Level two fires at 0.8 s of total silence (0.4 s of piece silence +
    // 0.4 s more), i.e. quiet chunk 40 of 20 ms chunks.
    let req_chunk = request_end_chunk.expect("request end chunk");
    assert!(
        (37..=43).contains(&req_chunk),
        "request end at quiet chunk {req_chunk}, expected ~40 (0.8 s total silence)"
    );
    assert!(speech_at == 0);
}

#[test]
fn capture_discards_short_blips() {
    let mut cap = Capture::new(CaptureConfig::default());
    let mut events = Vec::new();
    calibrate(&mut cap, &mut events);

    // 0.12 s blip: VAD starts but voiced < 0.25 s -> dropped.
    for _ in 0..6 {
        feed(&mut cap, &const_chunk(0.1), &mut events);
    }
    for _ in 0..60 {
        feed(&mut cap, &const_chunk(0.001), &mut events);
    }
    assert!(
        utterances(&events).is_empty(),
        "short blip must be discarded: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, CaptureEvent::RequestEnded)),
        "request end still fires after a discarded blip"
    );

    // A real 0.5 s utterance after the blip is delivered.
    events.clear();
    for _ in 0..25 {
        feed(&mut cap, &const_chunk(0.1), &mut events);
    }
    for _ in 0..60 {
        feed(&mut cap, &const_chunk(0.001), &mut events);
    }
    assert_eq!(utterances(&events).len(), 1);
}

#[test]
fn capture_drops_piece_under_min_voiced_threshold() {
    // Even with VAD start, 0.2 s of voiced audio is below 0.25 s.
    let mut cap = Capture::new(CaptureConfig {
        min_voiced: 0.25,
        ..Default::default()
    });
    let mut events = Vec::new();
    calibrate(&mut cap, &mut events);
    for _ in 0..10 {
        feed(&mut cap, &const_chunk(0.1), &mut events);
    }
    for _ in 0..60 {
        feed(&mut cap, &const_chunk(0.001), &mut events);
    }
    assert!(utterances(&events).is_empty());
}

#[test]
fn capture_truncates_at_max_utterance() {
    let mut cap = Capture::new(CaptureConfig {
        vad: VadConfig {
            max_utterance: 0.5,
            ..VadConfig::default()
        },
        ..Default::default()
    });
    let mut events = Vec::new();
    calibrate(&mut cap, &mut events);

    // 0.7 s of continuous speech: cut at 0.5 s.
    for _ in 0..35 {
        feed(&mut cap, &const_chunk(0.1), &mut events);
    }
    let utts = utterances(&events);
    assert_eq!(utts.len(), 1, "expected one truncated piece: {utts:?}");
    let CaptureEvent::Utterance { voiced, .. } = utts[0] else {
        unreachable!()
    };
    assert!((*voiced - 0.5).abs() < 0.06, "voiced = {voiced}");

    // Silence afterwards still ends the request.
    for _ in 0..60 {
        feed(&mut cap, &const_chunk(0.001), &mut events);
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, CaptureEvent::RequestEnded))
    );
}

#[test]
fn capture_forced_hold_to_talk() {
    // Long calibration so the regular VAD never fires on the history.
    let mut cap = Capture::new(CaptureConfig {
        vad: VadConfig {
            calibration: 100.0,
            ..VadConfig::default()
        },
        ..Default::default()
    });
    // 0.5 s of pre-roll history.
    for _ in 0..25 {
        cap.process(&const_chunk(0.1));
    }

    cap.begin_forced();
    assert!(cap.is_forced());
    for _ in 0..20 {
        cap.process(&const_chunk(0.1)); // 0.4 s
    }
    let ev = cap.end_forced().expect("forced utterance");
    assert!(!cap.is_forced());
    let CaptureEvent::Utterance {
        samples,
        voiced,
        forced,
    } = ev
    else {
        panic!("expected utterance");
    };
    assert!(forced);
    let secs = samples.len() as f32 / MIC_RATE as f32;
    // 0.25 s pre-roll + 0.4 s held.
    assert!((0.55..=0.72).contains(&secs), "forced secs = {secs}");
    // For forced capture `voiced` is the whole captured duration.
    assert!((voiced - secs).abs() < 1e-6, "voiced = {voiced}, secs = {secs}");

    // Too short: pre-roll + 0.04 s is under the 0.3 s minimum -> dropped.
    cap.begin_forced();
    for _ in 0..2 {
        cap.process(&const_chunk(0.1)); // 0.04 s
    }
    assert!(cap.end_forced().is_none());

    // Releasing without starting does nothing.
    assert!(cap.end_forced().is_none());

    // With no history at all, a brief press is dropped.
    let mut fresh = Capture::new(CaptureConfig {
        vad: VadConfig {
            calibration: 100.0,
            ..VadConfig::default()
        },
        ..Default::default()
    });
    fresh.begin_forced();
    for _ in 0..5 {
        fresh.process(&const_chunk(0.1)); // 0.1 s
    }
    assert!(fresh.end_forced().is_none());
}

#[test]
fn capture_forced_auto_delivers_at_the_longest_hold() {
    // The hands-free cut-off must not apply while the key is held.
    let mut c = Capture::new(CaptureConfig { vad: VadConfig { max_utterance: 1.0, ..VadConfig::default() }, ..CaptureConfig::default() });
    c.begin_forced();
    let second = vec![0.1f32; 16_000];
    let mut got = Vec::new();
    for i in 0..wingman_ears::audio::MAX_HELD as usize {
        assert!(got.is_empty(), "delivered early, after {i} s");
        got.extend(c.process(&second).into_iter().filter(|e| matches!(e, CaptureEvent::Utterance { forced: true, .. })));
    }
    assert_eq!(got.len(), 1);
    assert!(!c.is_forced());
}

#[test]
fn capture_cancelled_hold_delivers_nothing() {
    let mut c = Capture::new(CaptureConfig::default());
    c.begin_forced();
    c.process(&vec![0.1f32; 16_000]);
    c.cancel_forced();
    assert!(c.end_forced().is_none());
}

#[test]
fn capture_ignoring_drops_everything() {
    let mut cap = Capture::new(CaptureConfig::default());
    let mut events = Vec::new();
    calibrate(&mut cap, &mut events);

    cap.set_ignoring(true);
    assert!(cap.is_ignoring());
    for _ in 0..30 {
        let ev = cap.process(&const_chunk(0.2));
        assert!(ev.is_empty(), "ignored audio must emit nothing: {ev:?}");
    }
    assert!(!cap.is_capturing());

    // Released: the next utterance is captured normally.
    cap.set_ignoring(false);
    for _ in 0..25 {
        feed(&mut cap, &const_chunk(0.1), &mut events);
    }
    for _ in 0..60 {
        feed(&mut cap, &const_chunk(0.001), &mut events);
    }
    assert_eq!(utterances(&events).len(), 1);
}
