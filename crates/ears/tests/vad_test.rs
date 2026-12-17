//! VAD tests with synthetic RMS streams (port of the Swift `VoiceDetector` tests).

use wingman_ears::vad::{Vad, VadConfig, VadEvent};

const DT: f32 = 0.02; // 20 ms frames

/// Feed a constant RMS for `secs` and collect events.
fn run(vad: &mut Vad, rms: f32, secs: f32) -> Vec<VadEvent> {
    let frames = (secs / DT).round() as usize;
    let mut events = Vec::new();
    for _ in 0..frames {
        if let Some(e) = vad.feed(rms, DT) {
            events.push(e);
        }
    }
    events
}

/// 1 s of quiet room: passes the 0.8 s calibration and settles the floor.
fn calibrate(vad: &mut Vad) {
    let events = run(vad, 0.001, 1.0);
    assert!(events.is_empty(), "calibration must not trigger: {events:?}");
}

#[test]
fn calibration_never_triggers_even_when_loud() {
    let mut vad = Vad::default();
    // 0.78 s of loud audio: still inside the 0.8 s calibration window.
    let events = run(&mut vad, 0.2, 0.78);
    assert!(events.is_empty(), "no events during calibration: {events:?}");
    assert!(vad.in_calibration());
    // The floor learned the room, not the 0.002 default.
    assert!(vad.floor() > 0.01, "floor = {}", vad.floor());
}

#[test]
fn steady_noise_adapts_floor_and_never_triggers() {
    let mut vad = Vad::default();
    let events = run(&mut vad, 0.004, 4.0);
    assert!(events.is_empty(), "steady room noise must not wake VAD: {events:?}");
    assert!(
        (vad.floor() - 0.004).abs() < 0.001,
        "floor should track the room: {}",
        vad.floor()
    );
    // Threshold is now above the room noise.
    assert!(vad.start_threshold() > 0.004);
    // Real speech still triggers.
    let events = run(&mut vad, 0.08, 0.2);
    assert_eq!(events.first(), Some(&VadEvent::Started));
}

#[test]
fn floor_falls_quickly_when_room_goes_quiet() {
    let mut vad = Vad::default();
    run(&mut vad, 0.02, 0.78); // loud during calibration
    let loud_floor = vad.floor();
    assert!(loud_floor > 0.01, "loud floor = {loud_floor}");
    run(&mut vad, 0.0005, 2.5); // quiet: falls with tau 0.5 s
    assert!(
        vad.floor() < loud_floor * 0.2,
        "floor should fall fast: {} -> {}",
        loud_floor,
        vad.floor()
    );
    assert!(vad.floor() >= 0.0003, "floor is clamped at 0.0003");
}

#[test]
fn starts_after_onset_needed() {
    let mut vad = Vad::default();
    calibrate(&mut vad);

    // A single loud frame is not enough.
    assert_eq!(vad.feed(0.1, DT), None);
    assert!(!vad.in_speech());

    // onset_needed = 0.06 s = 3 frames of 20 ms.
    assert_eq!(vad.feed(0.1, DT), None);
    assert_eq!(vad.feed(0.1, DT), Some(VadEvent::Started));
    assert!(vad.in_speech());
}

#[test]
fn piece_ends_after_piece_silence() {
    let mut vad = Vad::default();
    calibrate(&mut vad);
    assert_eq!(vad.config().piece_silence, 0.4);

    let events = run(&mut vad, 0.1, 0.5);
    assert_eq!(events, vec![VadEvent::Started]);

    // 0.38 s of silence: not yet.
    let events = run(&mut vad, 0.001, 0.38);
    assert!(events.is_empty(), "too early: {events:?}");
    assert!(vad.in_speech());

    // Crossing 0.4 s of silence ends the piece with ~0.5 s voiced.
    let events = run(&mut vad, 0.001, 0.04);
    match events.as_slice() {
        [VadEvent::PieceEnded { voiced, truncated }] => {
            assert!(!truncated);
            assert!((*voiced - 0.5).abs() < 0.05, "voiced = {voiced}");
        }
        other => panic!("expected PieceEnded, got {other:?}"),
    }
    assert!(!vad.in_speech());
}

#[test]
fn request_ends_after_request_end_silence() {
    let mut vad = Vad::default();
    calibrate(&mut vad);
    assert_eq!(vad.config().request_end_silence, 0.8);

    run(&mut vad, 0.1, 0.3);
    // 0.4 s silence ends the piece; the same silence counts toward level two.
    let events = run(&mut vad, 0.001, 0.4);
    assert!(matches!(events.as_slice(), [VadEvent::PieceEnded { .. }]));

    // 0.3 s more (0.7 s total): not yet a full request end.
    let events = run(&mut vad, 0.001, 0.3);
    assert!(events.is_empty(), "request ended too early: {events:?}");

    // 0.1 s more (0.8 s total): request ended.
    let events = run(&mut vad, 0.001, 0.12);
    assert!(
        events.contains(&VadEvent::RequestEnded),
        "expected RequestEnded, got {events:?}"
    );
    assert_eq!(events.len(), 1, "only one RequestEnded: {events:?}");

    // And nothing more while it stays quiet.
    let events = run(&mut vad, 0.001, 1.0);
    assert!(events.is_empty(), "no repeated RequestEnded: {events:?}");
}

#[test]
fn short_blip_reports_small_voiced() {
    let mut vad = Vad::default();
    calibrate(&mut vad);

    // 0.12 s blip: starts at 0.06 s, then cuts off at 0.12 s of voiced audio.
    let events = run(&mut vad, 0.1, 0.12);
    assert_eq!(events, vec![VadEvent::Started]);

    let events = run(&mut vad, 0.001, 0.42);
    match events.as_slice() {
        [VadEvent::PieceEnded { voiced, truncated }] => {
            assert!(!truncated);
            assert!(*voiced < 0.25, "blip voiced = {voiced}");
            assert!((*voiced - 0.12).abs() < 0.03, "blip voiced = {voiced}");
        }
        other => panic!("expected PieceEnded, got {other:?}"),
    }
}

#[test]
fn quiet_dip_inside_speech_does_not_split() {
    let mut vad = Vad::default();
    calibrate(&mut vad);

    run(&mut vad, 0.1, 0.3);
    // 0.2 s quiet dip (below piece_silence 0.4): still the same piece.
    let events = run(&mut vad, 0.001, 0.2);
    assert!(events.is_empty(), "dip must not end the piece: {events:?}");
    assert!(vad.in_speech());
    // Speech resumes and resets silence.
    let events = run(&mut vad, 0.1, 0.2);
    assert!(events.is_empty(), "{events:?}");
    // Now 0.4 s silence ends the piece with voiced ≈ 0.3 + 0.2 = 0.5 s.
    let events = run(&mut vad, 0.001, 0.42);
    match events.as_slice() {
        [VadEvent::PieceEnded { voiced, .. }] => {
            assert!((*voiced - 0.5).abs() < 0.08, "voiced = {voiced}");
        }
        other => panic!("expected PieceEnded, got {other:?}"),
    }
}

#[test]
fn truncates_at_max_utterance() {
    let config = VadConfig {
        max_utterance: 0.5,
        ..VadConfig::default()
    };
    let mut vad = Vad::new(config);
    calibrate(&mut vad);

    let events = run(&mut vad, 0.1, 0.4);
    assert_eq!(events, vec![VadEvent::Started]);
    assert!(vad.in_speech());

    // Continue speaking: the piece is cut at max_utterance (0.5 s of speech).
    let mut piece = None;
    for _ in 0..10 {
        match vad.feed(0.1, DT) {
            Some(e @ VadEvent::PieceEnded { .. }) => {
                piece = Some(e);
                break;
            }
            other => assert!(other.is_none(), "unexpected {other:?}"),
        }
    }
    match piece {
        Some(VadEvent::PieceEnded { voiced, truncated }) => {
            assert!(truncated, "max utterance must be marked truncated");
            assert!((voiced - 0.5).abs() < 0.05, "voiced = {voiced}");
        }
        other => panic!("expected truncated PieceEnded, got {other:?}"),
    }
    assert!(!vad.in_speech());

    // A truncated piece still ends the request after request_end_silence.
    let events = run(&mut vad, 0.001, 0.78);
    assert!(events.is_empty(), "too early: {events:?}");
    let events = run(&mut vad, 0.001, 0.06);
    assert_eq!(
        events,
        vec![VadEvent::RequestEnded],
        "expected RequestEnded after truncated piece"
    );
}

#[test]
fn custom_silence_thresholds_are_honoured() {
    let config = VadConfig {
        piece_silence: 0.2,
        request_end_silence: 0.3,
        onset_needed: 0.04,
        ..VadConfig::default()
    };
    let mut vad = Vad::new(config);
    calibrate(&mut vad);

    let events = run(&mut vad, 0.1, 0.2);
    assert_eq!(events, vec![VadEvent::Started]);

    // 0.2 s silence -> piece ended, then only 0.1 s more for request end.
    let events = run(&mut vad, 0.001, 0.22);
    assert!(matches!(events.as_slice(), [VadEvent::PieceEnded { .. }]));
    let events = run(&mut vad, 0.001, 0.1);
    assert_eq!(events, vec![VadEvent::RequestEnded]);
}

#[test]
fn reset_clears_utterance_and_keeps_floor() {
    let mut vad = Vad::default();
    calibrate(&mut vad);

    run(&mut vad, 0.1, 0.3);
    assert!(vad.in_speech());
    let floor_before = vad.floor();

    vad.reset();
    assert!(!vad.in_speech());
    assert_eq!(vad.floor(), floor_before, "floor survives reset");

    // Quiet after reset must not produce a RequestEnded for the dropped piece.
    let events = run(&mut vad, 0.001, 1.0);
    assert!(events.is_empty(), "reset piece is forgotten: {events:?}");

    // It can go back to sleep immediately, without re-calibrating.
    let events = run(&mut vad, 0.1, 0.08);
    assert_eq!(events, vec![VadEvent::Started]);
}

#[test]
fn level_is_zero_at_floor_and_clamped_to_one() {
    let vad = Vad::default();
    assert_eq!(vad.level(0.0), 0.0);
    assert_eq!(vad.level(vad.floor() * 1.5), 0.0);
    assert_eq!(vad.level(1.0), 1.0);
    let mid = vad.level(0.05);
    assert!(mid > 0.0 && mid < 1.0, "mid level = {mid}");
    assert!(vad.level(0.05) > vad.level(0.02));
}
