//! Energy-based voice activity detection with an adaptive noise floor.
//!
//! Pure state machine ported from `VoiceDetector` in the Swift app
//! (`the first Swift version, WingmanApp/Voice.swift`). Feed it frame RMS values
//! and durations; it emits [`VadEvent`]s. No audio, threads or OS calls here.

/// Tunables for [`Vad`]. Defaults match the Swift `VoiceSettings` / `VoiceDetector`.
#[derive(Clone, Debug, PartialEq)]
pub struct VadConfig {
    /// Level one: this much silence ends a piece (goes to STT / Pi).
    pub piece_silence: f32,
    /// Level two: this much total silence ends the whole request.
    pub request_end_silence: f32,
    /// Hard cap on a single piece of speech.
    pub max_utterance: f32,
    /// Speech threshold = max(floor * start_ratio, min_start).
    pub start_ratio: f32,
    /// Stay threshold = max(floor * stay_ratio, min_stay).
    pub stay_ratio: f32,
    pub min_start: f32,
    pub min_stay: f32,
    /// How much continuous loud audio is needed before speech is considered started.
    pub onset_needed: f32,
    /// Initial period learning the room; never triggers during it.
    pub calibration: f32,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            piece_silence: 0.4,
            request_end_silence: 0.8,
            max_utterance: 30.0,
            start_ratio: 3.0,
            stay_ratio: 1.8,
            min_start: 0.008,
            min_stay: 0.005,
            onset_needed: 0.06,
            calibration: 0.8,
        }
    }
}

/// What [`Vad::feed`] reports.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VadEvent {
    /// Speech started.
    Started,
    /// Level one: enough silence to send what was said so far.
    /// `voiced` is the seconds of actual speech above the stay threshold.
    PieceEnded { voiced: f32, truncated: bool },
    /// Level two: the silence has lasted long enough that the whole request is finished.
    RequestEnded,
}

/// Energy VAD with an adaptive noise floor (port of Swift `VoiceDetector`).
#[derive(Clone, Debug)]
pub struct Vad {
    config: VadConfig,
    floor: f32,
    in_speech: bool,
    onset: f32,
    silence: f32,
    voiced: f32,
    length: f32,
    elapsed: f32,
    request_end_sent: bool,
}

impl Default for Vad {
    fn default() -> Self {
        Self::new(VadConfig::default())
    }
}

impl Vad {
    pub fn new(config: VadConfig) -> Self {
        Self {
            config,
            floor: 0.002,
            in_speech: false,
            onset: 0.0,
            silence: 0.0,
            voiced: 0.0,
            length: 0.0,
            elapsed: 0.0,
            request_end_sent: true,
        }
    }

    pub fn config(&self) -> &VadConfig {
        &self.config
    }

    /// Current noise floor estimate.
    pub fn floor(&self) -> f32 {
        self.floor
    }

    pub fn in_speech(&self) -> bool {
        self.in_speech
    }

    pub fn in_calibration(&self) -> bool {
        self.elapsed < self.config.calibration
    }

    pub fn start_threshold(&self) -> f32 {
        (self.floor * self.config.start_ratio).max(self.config.min_start)
    }

    pub fn stay_threshold(&self) -> f32 {
        (self.floor * self.config.stay_ratio).max(self.config.min_stay)
    }

    /// 0..=1 loudness above the noise floor, for the orb.
    pub fn level(&self, rms: f32) -> f32 {
        ((rms - self.floor * 1.5) * 14.0).clamp(0.0, 1.0)
    }

    /// Forget the current utterance. Keeps the learned noise floor and calibration
    /// state, matching the Swift detector.
    pub fn reset(&mut self) {
        self.in_speech = false;
        self.onset = 0.0;
        self.silence = 0.0;
        self.voiced = 0.0;
        self.length = 0.0;
        self.request_end_sent = true;
    }

    /// Feed one frame's RMS and duration in seconds.
    pub fn feed(&mut self, rms: f32, dt: f32) -> Option<VadEvent> {
        let cfg = self.config.clone();
        self.elapsed += dt;
        if self.elapsed < cfg.calibration {
            // First moments: learn the room, never trigger.
            self.floor += (rms - self.floor) * (dt / 0.15).min(1.0);
            return None;
        }
        if !self.in_speech {
            self.adapt_floor(rms, dt);
            if rms > self.start_threshold() {
                self.onset += dt;
            } else {
                self.onset = 0.0;
            }
            if self.onset >= cfg.onset_needed {
                self.in_speech = true;
                self.silence = 0.0;
                self.voiced = self.onset;
                self.length = self.onset;
                self.onset = 0.0;
                self.request_end_sent = false;
                return Some(VadEvent::Started);
            }
            if !self.request_end_sent {
                self.silence += dt;
                if self.silence >= cfg.request_end_silence {
                    self.request_end_sent = true;
                    return Some(VadEvent::RequestEnded);
                }
            }
            return None;
        }

        // In speech.
        self.length += dt;
        if rms > self.stay_threshold() {
            self.silence = 0.0;
            self.voiced += dt;
        } else {
            self.silence += dt;
        }
        // Quiet stretches inside speech keep teaching the floor, slowly.
        if rms < self.floor * 2.5 {
            self.floor += (rms - self.floor) * (dt / 8.0).min(1.0);
        }
        if self.length >= cfg.max_utterance {
            return Some(self.end_piece(true));
        }
        if self.silence >= cfg.piece_silence {
            return Some(self.end_piece(false));
        }
        None
    }

    fn end_piece(&mut self, truncated: bool) -> VadEvent {
        let voiced = self.voiced;
        self.in_speech = false;
        self.onset = 0.0;
        self.request_end_sent = false;
        // Silence already counted toward the next level; a truncated piece drops it.
        if truncated {
            self.silence = 0.0;
        }
        self.voiced = 0.0;
        self.length = 0.0;
        VadEvent::PieceEnded { voiced, truncated }
    }

    fn adapt_floor(&mut self, rms: f32, dt: f32) {
        // Rises slowly, falls quickly.
        let tau: f32 = if rms > self.floor { 4.0 } else { 0.5 };
        self.floor += (rms - self.floor) * (1.0 - (-dt / tau).exp());
        self.floor = self.floor.clamp(0.0003, 0.05);
    }
}
