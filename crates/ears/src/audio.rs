//! Microphone capture and speaker playback.
//!
//! - [`AudioIn`]: opens the default input via cpal, downmixes to mono, resamples
//!   to 16 kHz with rubato and runs the [`Capture`] state machine (250 ms
//!   pre-roll ring buffer + [`crate::vad::Vad`], ported from the Swift
//!   `Listener`).
//! - [`AudioOut`]: plays queued 24 kHz mono PCM16 through the default output
//!   via cpal, with an `on_level` loudness callback and cancel-on-stop.
//!
//! The resampling, ring buffer and utterance cutting logic is pure and tested
//! without touching audio hardware (see `tests/audio_test.rs`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamConfig};
use rubato::{FftFixedIn, Resampler};

use crate::vad::{Vad, VadConfig, VadEvent};

/// Sample rate of the mono stream that VAD and STT consume.
pub const MIC_RATE: u32 = 16_000;
/// Sample rate of PCM queued to [`AudioOut`] (Kokoro / Gemini TTS output).
pub const PLAYBACK_RATE: u32 = 24_000;
/// Audio kept from before the voice started.
pub const PRE_ROLL: f32 = 0.25;
/// Pieces with less actual speech than this are discarded.
pub const MIN_VOICED: f32 = 0.25;
/// Shortest utterance we hand downstream.
pub const MIN_UTTERANCE: f32 = 0.3;

// MARK: pure helpers

/// Root-mean-square of a sample buffer.
pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

/// Average interleaved frames down to mono.
pub fn downmix_mono(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    interleaved
        .chunks(channels)
        .map(|frame| frame.iter().sum::<f32>() / frame.len() as f32)
        .collect()
}

/// 0..=1 loudness for the orb while speaking (matches the Swift `PCMPlayer`).
pub fn playback_level(rms: f32) -> f32 {
    (rms * 5.0).min(1.0)
}

/// Streaming mono resampler (rubato `FftFixedIn`). Buffers arbitrary input
/// chunks and returns whatever can be resampled so far.
pub struct MonoResampler {
    inner: FftFixedIn<f32>,
    pending: Vec<f32>,
}

impl MonoResampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Result<Self, String> {
        if in_rate == 0 || out_rate == 0 {
            return Err("sample rate must be > 0".into());
        }
        let inner = FftFixedIn::<f32>::new(in_rate as usize, out_rate as usize, 1024, 2, 1)
            .map_err(|e| format!("resampler {in_rate}->{out_rate} Hz: {e}"))?;
        Ok(Self {
            inner,
            pending: Vec::new(),
        })
    }

    /// Resample the new input; output may lag by up to one internal chunk.
    pub fn push(&mut self, mono: &[f32]) -> Vec<f32> {
        self.pending.extend_from_slice(mono);
        let need = self.inner.input_frames_next();
        let mut out = Vec::new();
        while need > 0 && self.pending.len() >= need {
            let chunk: Vec<f32> = self.pending.drain(..need).collect();
            if let Ok(res) = self.inner.process(&[chunk], None) {
                out.extend_from_slice(&res[0]);
            }
        }
        out
    }

    /// Delay of the resampler in output frames.
    pub fn output_delay(&self) -> usize {
        self.inner.output_delay()
    }

    /// Feed the buffered tail (zero padded if short) and return what comes out.
    pub fn flush_partial(&mut self) -> Vec<f32> {
        let tail = std::mem::take(&mut self.pending);
        let res = if tail.is_empty() {
            self.inner.process_partial::<Vec<f32>>(None, None)
        } else {
            self.inner.process_partial(Some(&[tail]), None)
        };
        match res {
            Ok(r) => r[0].clone(),
            Err(_) => Vec::new(),
        }
    }
}

/// Resample a whole mono buffer (used for queued playback and WAV fixtures).
/// Same rate returns a copy.
pub fn resample_all(input: &[f32], in_rate: u32, out_rate: u32) -> Vec<f32> {
    if input.is_empty() || in_rate == out_rate {
        return input.to_vec();
    }
    let mut r = match MonoResampler::new(in_rate, out_rate) {
        Ok(r) => r,
        Err(_) => return input.to_vec(),
    };
    let want = (input.len() as u64 * out_rate as u64 / in_rate as u64) as usize;
    let delay = r.output_delay();
    let target = want + delay;
    let mut out = r.push(input);
    // Push the zero-padded tail through, then drain the resampler delay.
    let mut guard = 0;
    while out.len() < target && guard < 64 {
        guard += 1;
        let chunk = r.flush_partial();
        if chunk.is_empty() {
            break;
        }
        out.extend(chunk);
    }
    let skip = delay.min(out.len());
    let end = (skip + want).min(out.len());
    out[skip..end].to_vec()
}

// MARK: capture state machine

/// Longest hold-to-talk recording, in seconds.
pub const MAX_HELD: f32 = 120.0;

/// Tunables for [`Capture`]. Defaults match the Swift `Listener` / `VoiceSettings`.
#[derive(Clone, Debug, PartialEq)]
pub struct CaptureConfig {
    /// Audio kept from before the voice started.
    pub pre_roll: f32,
    /// Pieces with less voiced speech than this are dropped.
    pub min_voiced: f32,
    /// Shortest utterance delivered.
    pub min_utterance: f32,
    /// Minimum spacing between level callbacks.
    pub level_interval: f32,
    pub vad: VadConfig,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            pre_roll: PRE_ROLL,
            min_voiced: MIN_VOICED,
            min_utterance: MIN_UTTERANCE,
            level_interval: 0.03,
            vad: VadConfig::default(),
        }
    }
}

/// What [`Capture::process`] emits. Samples are 16 kHz mono f32.
#[derive(Clone, Debug, PartialEq)]
pub enum CaptureEvent {
    /// Loudness for the orb: `level` is 0..=1, `rms` is the raw frame RMS.
    Level { level: f32, rms: f32 },
    /// A finished piece of speech, with pre-roll and a short trailing tail.
    /// `voiced` is the seconds of speech above the stay threshold (for a
    /// forced hold-to-talk utterance it is the captured duration).
    Utterance {
        samples: Vec<f32>,
        voiced: f32,
        forced: bool,
    },
    /// The silence after an utterance lasted `request_end_silence`.
    RequestEnded,
}

/// Pure port of the Swift `Listener.process`: 250 ms pre-roll ring buffer,
/// VAD-driven utterance cutting, hold-to-talk ("forced") capture, mic gating.
pub struct Capture {
    config: CaptureConfig,
    vad: Vad,
    ring: VecDeque<f32>,
    current: Vec<f32>,
    capturing: bool,
    forced: bool,
    live_cursor: usize,
    ignoring: bool,
    since_level: f32,
}

impl Capture {
    pub fn new(config: CaptureConfig) -> Self {
        let vad = Vad::new(config.vad.clone());
        let capacity = ((config.pre_roll + 0.2) * MIC_RATE as f32) as usize + 1;
        Self {
            config,
            vad,
            ring: VecDeque::with_capacity(capacity),
            current: Vec::new(),
            capturing: false,
            forced: false,
            live_cursor: 0,
            ignoring: false,
            since_level: 0.0,
        }
    }

    pub fn config(&self) -> &CaptureConfig {
        &self.config
    }

    pub fn vad(&self) -> &Vad {
        &self.vad
    }

    pub fn is_capturing(&self) -> bool {
        self.capturing
    }

    pub fn is_forced(&self) -> bool {
        self.forced
    }

    pub fn is_ignoring(&self) -> bool {
        self.ignoring
    }

    /// While true the mic is ignored (Wingman is speaking and can't cancel its own echo).
    pub fn set_ignoring(&mut self, v: bool) {
        self.ignoring = v;
        if v {
            self.capturing = false;
            self.current.clear();
            self.vad.reset();
        }
    }

    /// Hold-to-talk: start capturing from now (plus pre-roll), bypassing the VAD.
    pub fn begin_forced(&mut self) {
        self.forced = true;
        self.capturing = true;
        self.ignoring = false;
        self.current = self.ring_suffix(self.config.pre_roll);
        self.live_cursor = self.current.len(); // Never stream pre-roll.
        self.vad.reset();
    }

    fn take_live(&mut self) -> Vec<i16> {
        if !self.forced || self.current.len() <= self.live_cursor {
            return Vec::new();
        }
        let chunk = &self.current[self.live_cursor..];
        self.live_cursor = self.current.len();
        chunk.iter().map(|v| (v.clamp(-1.0, 1.0) * 32767.0) as i16).collect()
    }

    /// Hold-to-talk released: returns the utterance if it is long enough.
    pub fn end_forced(&mut self) -> Option<CaptureEvent> {
        if !self.forced {
            return None;
        }
        self.forced = false;
        self.capturing = false;
        let samples = std::mem::take(&mut self.current);
        let secs = samples.len() as f32 / MIC_RATE as f32;
        if secs < self.config.min_utterance {
            return None;
        }
        Some(CaptureEvent::Utterance {
            samples,
            voiced: secs,
            forced: true,
        })
    }

    /// Hold-to-talk called off: forget what was recorded.
    pub fn cancel_forced(&mut self) {
        if self.forced {
            self.forced = false;
            self.capturing = false;
            self.current.clear();
            self.vad.reset();
        }
    }

    /// Feed a chunk of 16 kHz mono f32 samples.
    pub fn process(&mut self, samples: &[f32]) -> Vec<CaptureEvent> {
        let mut events = Vec::new();
        if self.ignoring || samples.is_empty() {
            return events;
        }
        let rate = MIC_RATE as f32;
        let frame_rms = rms(samples);
        let dt = samples.len() as f32 / rate;

        // 250 ms pre-roll (+ a little slack), as in the Swift Listener.
        self.ring.extend(samples.iter().copied());
        let max_ring = ((self.config.pre_roll + 0.2) * rate) as usize;
        if self.ring.len() > max_ring {
            let drop = self.ring.len() - max_ring;
            self.ring.drain(..drop);
        }

        let level;
        let mut utterance: Option<CaptureEvent> = None;
        let mut request_ended = false;

        if self.forced {
            self.current.extend_from_slice(samples);
            level = (frame_rms * 12.0).min(1.0);
            if self.current.len() as f32 / rate >= MAX_HELD {
                let samples = std::mem::take(&mut self.current);
                let secs = samples.len() as f32 / rate;
                self.capturing = false;
                self.forced = false;
                utterance = Some(CaptureEvent::Utterance {
                    samples,
                    voiced: secs,
                    forced: true,
                });
            }
        } else {
            level = self.vad.level(frame_rms);
            if self.capturing {
                self.current.extend_from_slice(samples);
            }
            match self.vad.feed(frame_rms, dt) {
                Some(VadEvent::Started) => {
                    self.capturing = true;
                    // Pre-roll plus the onset frames already heard.
                    self.current = self.ring_suffix(self.config.pre_roll + 0.1);
                }
                Some(VadEvent::PieceEnded { voiced, .. }) => {
                    self.capturing = false;
                    // Keep a little trailing silence, drop the rest.
                    let tail = (0.2 * rate) as usize;
                    let silent = (self.config.vad.piece_silence * rate) as usize;
                    if silent > tail && self.current.len() > silent + tail {
                        let new_len = self.current.len() - (silent - tail);
                        self.current.truncate(new_len);
                    }
                    let samples = std::mem::take(&mut self.current);
                    let secs = samples.len() as f32 / rate;
                    if voiced >= self.config.min_voiced && secs >= self.config.min_utterance {
                        utterance = Some(CaptureEvent::Utterance {
                            samples,
                            voiced,
                            forced: false,
                        });
                    }
                }
                Some(VadEvent::RequestEnded) => request_ended = true,
                None => {}
            }
        }

        self.since_level += dt;
        if self.since_level >= self.config.level_interval {
            self.since_level = 0.0;
            events.push(CaptureEvent::Level {
                level,
                rms: frame_rms,
            });
        }
        if let Some(u) = utterance {
            events.push(u);
        }
        if request_ended {
            events.push(CaptureEvent::RequestEnded);
        }
        events
    }

    fn ring_suffix(&self, secs: f32) -> Vec<f32> {
        let n = ((secs * MIC_RATE as f32) as usize).min(self.ring.len());
        self.ring.iter().skip(self.ring.len() - n).copied().collect()
    }
}

// MARK: AudioIn (cpal capture)

/// Open microphone. Delivers [`CaptureEvent`]s on `events()`; keep it on the
/// thread that created it (cpal streams are not `Send` on every platform).
pub struct AudioIn {
    stream: Option<cpal::Stream>,
    events: mpsc::Receiver<CaptureEvent>,
    ev_tx: mpsc::Sender<CaptureEvent>,
    capture: Arc<Mutex<Capture>>,
    worker: Option<JoinHandle<()>>,
    stop_flag: Arc<AtomicBool>,
    input_rate: u32,
    channels: u16,
}

/// Pick the mic. A Bluetooth headset mic is narrowband (8–16 kHz "call mode"),
/// garbles STT, and flips the headphones out of high-quality playback (which
/// kills our output stream). So when the default input is Bluetooth, prefer a
/// built-in mic and leave the headphones for playback only.
fn pick_input_device(host: &cpal::Host) -> Result<cpal::Device, String> {
    use cpal::InterfaceType;
    let default = host
        .default_input_device()
        .ok_or_else(|| "no microphone found".to_string())?;
    // macOS often reports InterfaceType::Unknown, so also treat a low-rate
    // default mic (headset "call mode" runs at 8–24 kHz) as Bluetooth.
    let is_bt = default
        .description()
        .map(|d| d.interface_type() == InterfaceType::Bluetooth)
        .unwrap_or(false)
        || default
            .default_input_config()
            .map(|c| c.sample_rate() <= 24_000)
            .unwrap_or(false);
    if !is_bt || std::env::var_os("WINGMAN_USE_BT_MIC").is_some() {
        return Ok(default);
    }
    if let Ok(devices) = host.input_devices() {
        for d in devices {
            if d.description()
                .map(|x| {
                    let n = x.name().to_lowercase();
                    x.interface_type() == InterfaceType::BuiltIn
                        || n.contains("macbook")
                        || n.contains("built-in")
                        || n.contains("imac")
                })
                .unwrap_or(false)
            {
                if std::env::var_os("WINGMAN_DEBUG").is_some() {
                    let name = d.description().map(|x| x.name().to_string()).unwrap_or_default();
                    eprintln!("[wingman] default mic is Bluetooth; using built-in mic: {name}");
                }
                return Ok(d);
            }
        }
    }
    Ok(default)
}

/// True when sound plays into a headset: the default output shares its name with a low-rate
/// ("call mode") input. The mic can then stay open while Wingman talks, because it can't hear itself.
pub fn output_is_headset() -> bool {
    let host = cpal::default_host();
    let Some(out) = host.default_output_device().and_then(|d| d.description().ok()) else { return false };
    host.input_devices().map(|mut ds| {
        ds.any(|d| {
            d.description().map(|x| x.name() == out.name()).unwrap_or(false)
                && d.default_input_config().map(|c| c.sample_rate() <= 24_000).unwrap_or(false)
        })
    }).unwrap_or(false)
}

impl AudioIn {
    /// Open the mic (built-in preferred over Bluetooth) and start the capture thread.
    pub fn start(config: CaptureConfig) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = pick_input_device(&host)?;
        let supported = device
            .default_input_config()
            .map_err(|e| format!("no default input config: {e}"))?;
        let input_rate = supported.sample_rate();
        let channels = supported.channels();
        let sample_format = supported.sample_format();
        let stream_config: StreamConfig = supported.config();

        let (raw_tx, raw_rx) = mpsc::channel::<Vec<f32>>();
        let (ev_tx, ev_rx) = mpsc::channel::<CaptureEvent>();
        let capture = Arc::new(Mutex::new(Capture::new(config)));
        let stop_flag = Arc::new(AtomicBool::new(false));

        // Worker: resample to 16 kHz, run the capture state machine, forward events.
        let worker_capture = capture.clone();
        let worker_stop = stop_flag.clone();
        let worker_ev_tx = ev_tx.clone();
        let worker = thread::Builder::new()
            .name("wingman-audio-in".into())
            .spawn(move || {
                let mut resampler = if input_rate == MIC_RATE {
                    None
                } else {
                    match MonoResampler::new(input_rate, MIC_RATE) {
                        Ok(r) => Some(r),
                        Err(e) => {
                            eprintln!("wingman-ears: {e}");
                            None
                        }
                    }
                };
                while !worker_stop.load(Ordering::Relaxed) {
                    match raw_rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(mono) => {
                            let pcm = if input_rate == MIC_RATE {
                                mono
                            } else if let Some(r) = resampler.as_mut() {
                                r.push(&mono)
                            } else {
                                continue;
                            };
                            if pcm.is_empty() {
                                continue;
                            }
                            let events = worker_capture
                                .lock()
                                .map(|mut c| c.process(&pcm))
                                .unwrap_or_default();
                            for ev in events {
                                if worker_ev_tx.send(ev).is_err() {
                                    return;
                                }
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .map_err(|e| format!("could not spawn audio thread: {e}"))?;

        let ch = channels as usize;
        let stream = match sample_format {
            SampleFormat::F32 => build_input::<f32>(&device, &stream_config, ch, raw_tx),
            SampleFormat::I16 => build_input::<i16>(&device, &stream_config, ch, raw_tx),
            SampleFormat::U16 => build_input::<u16>(&device, &stream_config, ch, raw_tx),
            SampleFormat::I32 => build_input::<i32>(&device, &stream_config, ch, raw_tx),
            other => Err(format!("unsupported input sample format: {other:?}")),
        }?;
        if let Err(e) = stream.play() {
            stop_flag.store(true, Ordering::Relaxed);
            let _ = worker.join();
            return Err(format!("could not start microphone: {e}"));
        }

        Ok(Self {
            stream: Some(stream),
            events: ev_rx,
            ev_tx,
            capture,
            worker: Some(worker),
            stop_flag,
            input_rate,
            channels,
        })
    }

    /// Device sample rate (before resampling to 16 kHz).
    pub fn input_rate(&self) -> u32 {
        self.input_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    pub fn events(&self) -> &mpsc::Receiver<CaptureEvent> {
        &self.events
    }

    /// Ignore the mic while Wingman is speaking.
    pub fn set_ignoring(&self, v: bool) {
        if let Ok(mut c) = self.capture.lock() {
            c.set_ignoring(v);
        }
    }

    /// Hold-to-talk: start capturing now (plus pre-roll).
    pub fn begin_forced(&self) {
        if let Ok(mut c) = self.capture.lock() {
            c.begin_forced();
        }
    }

    /// Hold-to-talk called off (a tap or a shortcut).
    pub fn cancel_forced(&self) {
        if let Ok(mut c) = self.capture.lock() {
            c.cancel_forced();
        }
    }

    /// New 16 kHz mono PCM during an explicit hold, without the pre-roll.
    pub fn take_live(&self) -> Vec<i16> {
        self.capture.lock().map(|mut c| c.take_live()).unwrap_or_default()
    }

    /// Hold-to-talk released: delivers the utterance on `events()` if long enough.
    pub fn end_forced(&self) {
        let ev = self
            .capture
            .lock()
            .ok()
            .and_then(|mut c| c.end_forced());
        if let Some(ev) = ev {
            let _ = self.ev_tx.send(ev);
        }
    }

    /// Stop the mic and join the worker thread.
    pub fn stop(&mut self) {
        self.stream = None; // drops the cpal stream -> callback sender disconnects
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }

    pub fn is_running(&self) -> bool {
        self.stream.is_some()
    }
}

impl Drop for AudioIn {
    fn drop(&mut self) {
        self.stop();
    }
}

fn build_input<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    channels: usize,
    tx: mpsc::Sender<Vec<f32>>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    device
        .build_input_stream::<T, _, _>(
            config.clone(),
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                if data.is_empty() {
                    return;
                }
                let floats: Vec<f32> = data.iter().map(|&s| f32::from_sample(s)).collect();
                let _ = tx.send(downmix_mono(&floats, channels));
            },
            |err| eprintln!("wingman-ears: input stream error: {err}"),
            None,
        )
        .map_err(|e| format!("could not open microphone: {e}"))
}

// MARK: AudioOut (cpal playback)

struct OutState {
    /// Samples at the device rate, ready for the audio callback.
    queue: VecDeque<f32>,
    on_level: Option<Arc<dyn Fn(f32) + Send + Sync>>,
    last_level: Option<Instant>,
    was_playing: bool,
    /// Set by the stream's error callback (e.g. default output device changed).
    broken: bool,
}

/// Speaker playback: queue 24 kHz mono PCM16 (or f32) chunks, get a loudness
/// callback while they play, cancel with [`AudioOut::stop`].
pub struct AudioOut {
    /// Kept alive for as long as playback is possible; dropping it stops the stream.
    _stream: cpal::Stream,
    shared: Arc<Mutex<OutState>>,
    device_rate: u32,
}

impl AudioOut {
    /// Open the default output device.
    pub fn open() -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "no speaker found".to_string())?;
        let supported = device
            .default_output_config()
            .map_err(|e| format!("no default output config: {e}"))?;
        let device_rate = supported.sample_rate();
        let sample_format = supported.sample_format();
        let stream_config: StreamConfig = supported.config();
        let shared = Arc::new(Mutex::new(OutState {
            queue: VecDeque::new(),
            on_level: None,
            last_level: None,
            was_playing: false,
            broken: false,
        }));
        let stream = match sample_format {
            SampleFormat::F32 => build_output::<f32>(&device, &stream_config, shared.clone()),
            SampleFormat::I16 => build_output::<i16>(&device, &stream_config, shared.clone()),
            SampleFormat::U16 => build_output::<u16>(&device, &stream_config, shared.clone()),
            SampleFormat::I32 => build_output::<i32>(&device, &stream_config, shared.clone()),
            other => Err(format!("unsupported output sample format: {other:?}")),
        }?;
        stream
            .play()
            .map_err(|e| format!("could not start speaker: {e}"))?;
        Ok(Self {
            _stream: stream,
            shared,
            device_rate,
        })
    }

    /// Output device sample rate (queued 24 kHz audio is resampled to this).
    pub fn device_rate(&self) -> u32 {
        self.device_rate
    }

    /// Called with loudness `0..=1` while audio plays (and once with 0 when it runs dry).
    pub fn set_on_level<F: Fn(f32) + Send + Sync + 'static>(&mut self, cb: F) {
        if let Ok(mut st) = self.shared.lock() {
            st.on_level = Some(Arc::new(cb));
        }
    }

    /// Queue 24 kHz mono PCM16 (e.g. from TTS).
    pub fn enqueue(&self, pcm16: &[i16]) {
        let f: Vec<f32> = pcm16.iter().map(|&s| s as f32 / 32768.0).collect();
        self.enqueue_samples(&f);
    }

    /// Queue 24 kHz mono f32 samples.
    pub fn enqueue_samples(&self, pcm24k: &[f32]) {
        if pcm24k.is_empty() {
            return;
        }
        let resampled = resample_all(pcm24k, PLAYBACK_RATE, self.device_rate);
        if let Ok(mut st) = self.shared.lock() {
            st.queue.extend(resampled);
        }
    }

    /// Cancel playback: drop everything still queued.
    pub fn stop(&self) {
        if let Ok(mut st) = self.shared.lock() {
            st.queue.clear();
        }
    }

    /// The stream died (device unplugged/switched); reopen with [`AudioOut::open`].
    pub fn is_broken(&self) -> bool {
        self.shared.lock().map(|st| st.broken).unwrap_or(true)
    }

    pub fn is_playing(&self) -> bool {
        self.shared
            .lock()
            .map(|st| !st.queue.is_empty())
            .unwrap_or(false)
    }

    /// Samples waiting to play, at the device rate.
    pub fn queued_samples(&self) -> usize {
        self.shared.lock().map(|st| st.queue.len()).unwrap_or(0)
    }
}

fn build_output<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    shared: Arc<Mutex<OutState>>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32> + Send + 'static,
{
    let channels = config.channels as usize;
    let err_shared = shared.clone();
    device
        .build_output_stream::<T, _, _>(
            config.clone(),
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                let mut sum = 0.0f32;
                let mut frames = 0usize;
                let mut popped = 0usize;
                let cb: Option<Arc<dyn Fn(f32) + Send + Sync>>;
                let mut emit_level = 0.0f32;

                {
                    let Ok(mut st) = shared.lock() else { return };
                    for frame in data.chunks_mut(channels) {
                        let v = match st.queue.pop_front() {
                            Some(v) => {
                                popped += 1;
                                v
                            }
                            None => 0.0,
                        };
                        sum += v * v;
                        frames += 1;
                        let s = T::from_sample(v);
                        for slot in frame.iter_mut() {
                            *slot = s;
                        }
                    }
                    let playing = popped > 0;
                    let frame_rms = if frames > 0 {
                        (sum / frames as f32).sqrt()
                    } else {
                        0.0
                    };
                    let due = st
                        .last_level
                        .map(|t| t.elapsed() >= Duration::from_millis(30))
                        .unwrap_or(true);
                    let emit = (playing && due) || (st.was_playing && !playing);
                    if emit {
                        st.last_level = Some(Instant::now());
                        emit_level = if playing {
                            playback_level(frame_rms)
                        } else {
                            0.0
                        };
                        cb = st.on_level.clone();
                    } else {
                        cb = None;
                    }
                    st.was_playing = playing;
                }
                if let Some(cb) = cb {
                    cb(emit_level);
                }
            },
            move |err| {
                eprintln!("wingman-ears: output stream error: {err}");
                if let Ok(mut st) = err_shared.lock() {
                    st.broken = true;
                    st.queue.clear();
                }
            },
            None,
        )
        .map_err(|e| format!("could not open speaker: {e}"))
}

#[cfg(test)]
mod live_tests {
    use super::*;

    #[test]
    fn cloud_audio_excludes_preroll_and_does_not_repeat() {
        let mut mic = Capture::new(CaptureConfig::default());
        mic.process(&[0.5; 1600]);
        mic.begin_forced();
        assert!(mic.take_live().is_empty());
        mic.process(&[1.0, -1.0, 0.0]);
        assert_eq!(mic.take_live(), vec![32767, -32767, 0]);
        assert!(mic.take_live().is_empty());
        mic.process(&[0.3; 80]);
        mic.cancel_forced();
        assert!(mic.take_live().is_empty());
        mic.begin_forced();
        assert!(mic.take_live().is_empty());
    }
}
