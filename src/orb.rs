//! The Wingman orb: graphite glass with a silver voice indicator as a
//! Rune WGSL fragment shader (`El::shader`), driven by a `Live<f32>` voice level and the current
//! [`Phase`]. Ported from `the first Swift version, WingmanApp/{OrbShader,OrbRenderer}.swift` and
//! `Theme.Orb`.
//!
//! Layers:
//! - [`OrbAnimator`]: pure CPU side (phase weights + smoothed level), ported from `OrbAnimator`.
//! - [`orb_shader`]: uniforms packed for the WGSL port of the Metal shader.
//! - [`view`]: the orb window view (shader over a gradient fallback so a failed shader compile
//!   still shows the voice mark instead of an empty window).
//! - [`OrbState`]: app state machine + live level + `--say` stub brain for the orb window.

use rune::{Cx, Color, El, ElementShader, Live, ShaderSpec, ShaderUniforms, el};

use crate::state::{AppController, EchoBrain, Phase};

/// Ported `Theme.Orb` colours (display sRGB, as authored for the Metal shader).
const CORE_SRGB: [f32; 4] = [0.024, 0.027, 0.037, 1.0];
const BODY_SRGB: [f32; 4] = [0.20, 0.22, 0.27, 1.0];
const LIGHT_SRGB: [f32; 4] = [0.86, 0.90, 0.98, 1.0];
const HOT_SRGB: [f32; 4] = [0.98, 0.99, 1.00, 1.0];
const RIM_SRGB: [f32; 4] = [0.75, 0.80, 0.90, 1.0];
const ERR_SRGB: [f32; 4] = [1.00, 0.34, 0.28, 1.0];

/// Smoothing constants from `Theme.Orb`.
pub const BLEND_TIME: f64 = 0.22;
pub const LEVEL_ATTACK: f64 = 0.04;
pub const LEVEL_RELEASE: f64 = 0.25;

/// `Theme.Orb` motion + layout constants shared with the shader.
pub const BASE_SCALE: f32 = 0.66;
pub const ASLEEP_SCALE: f32 = 0.46;
pub const GLOW_STRENGTH: f32 = 0.36;
pub const ASLEEP_BRIGHTNESS: f32 = 0.42;
pub const LISTEN_SWELL: f32 = 0.24;
pub const SPARKS: f32 = 1.0;
pub const BREATHE_RATE: f32 = 0.25;
pub const SWIRL_SPEED: f32 = 0.9;
pub const PULSE_RATE: f32 = 1.1;
pub const RIPPLE_SPEED: f32 = 0.9;
pub const FLOW_SPEED: f32 = 0.35;

/// Convert an authored sRGB colour to Rune's linear-sRGB [`Color`].
pub fn srgb(r: f32, g: f32, b: f32, a: f32) -> Color {
    Color {
        r: decode(r),
        g: decode(g),
        b: decode(b),
        a,
    }
}

fn decode(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// CPU side of the orb: blends between phase weights and smooths the voice level.
/// Pure and testable; port of `OrbAnimator` in `OrbRenderer.swift`.
#[derive(Debug, Clone)]
pub struct OrbAnimator {
    weights: [f32; 6],
    level: f32,
    time: f64,
}

impl Default for OrbAnimator {
    fn default() -> Self {
        Self {
            weights: [1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            level: 0.0,
            time: 0.0,
        }
    }
}

impl OrbAnimator {
    pub fn weights(&self) -> [f32; 6] {
        self.weights
    }

    pub fn level(&self) -> f32 {
        self.level
    }

    pub fn time(&self) -> f64 {
        self.time
    }

    pub fn settled_asleep(&self) -> bool {
        self.weights[0] > 0.995 && self.level < 0.01
    }

    /// Advance `dt` seconds toward `phase` and `level_target`. Under Reduce Motion the weights
    /// snap and the level is ignored (matches Swift).
    pub fn step(&mut self, dt: f64, phase: Phase, level_target: f32, reduce_motion: bool) {
        if reduce_motion {
            self.snap(phase, 0.0);
            self.time = 0.0;
            return;
        }
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        self.time += dt;
        let k = (1.0 - (-dt / BLEND_TIME).exp()) as f32;
        let target_index = phase.orb_index();
        for i in 0..6 {
            let target: f32 = if i == target_index { 1.0 } else { 0.0 };
            self.weights[i] += (target - self.weights[i]) * k;
        }
        let target = level_target.clamp(0.0, 1.0);
        let tau = if target > self.level { LEVEL_ATTACK } else { LEVEL_RELEASE };
        let kl = (1.0 - (-dt / tau).exp()) as f32;
        self.level += (target - self.level) * kl;
    }

    /// Jump straight to a phase (used by `--scene` snapshots and initial `--say`).
    pub fn snap(&mut self, phase: Phase, level: f32) {
        self.weights = [0.0; 6];
        self.weights[phase.orb_index()] = 1.0;
        self.level = level.clamp(0.0, 1.0);
    }

    /// Shader motion flag: 0 under Reduce Motion, 1 otherwise.
    pub fn motion(&self, reduce_motion: bool) -> f32 {
        if reduce_motion { 0.0 } else { 1.0 }
    }
}

/// WGSL port of `orbShaderSource` in `OrbShader.swift`.
///
/// Uniform layout (`u_rune.params`):
/// - `[0]` asleep/listening/thinking/acting weights
/// - `[1]` speaking/error weights, -, -
/// - `[2]` `(level (Live<f32>), motion, -, -)`
/// - `[3..9]` core, body, light, hot, rim, errTint (display sRGB, as the Metal uniform block)
pub const ORB_WGSL: &str = r#"
const ORB_TAU: f32 = 6.2831853;

fn orb_hash31(p: vec3<f32>) -> f32 {
    return fract(sin(dot(p, vec3<f32>(127.1, 311.7, 74.7))) * 43758.5453);
}
fn orb_hash21(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453);
}
fn orb_noise3(x: vec3<f32>) -> f32 {
    let ip = floor(x);
    let fp = fract(x);
    let u = fp * fp * (3.0 - 2.0 * fp);
    let a = mix(
        mix(orb_hash31(ip), orb_hash31(ip + vec3<f32>(1.0, 0.0, 0.0)), u.x),
        mix(orb_hash31(ip + vec3<f32>(0.0, 1.0, 0.0)), orb_hash31(ip + vec3<f32>(1.0, 1.0, 0.0)), u.x),
        u.y,
    );
    let b = mix(
        mix(orb_hash31(ip + vec3<f32>(0.0, 0.0, 1.0)), orb_hash31(ip + vec3<f32>(1.0, 0.0, 1.0)), u.x),
        mix(orb_hash31(ip + vec3<f32>(0.0, 1.0, 1.0)), orb_hash31(ip + vec3<f32>(1.0, 1.0, 1.0)), u.x),
        u.y,
    );
    return mix(a, b, u.z);
}
fn orb_fbm(p0: vec3<f32>) -> f32 {
    var a = 0.5;
    var s = 0.0;
    var p = p0;
    for (var i = 0; i < 3; i = i + 1) {
        s = s + a * orb_noise3(p);
        p = p * 2.0 + vec3<f32>(1.7, 9.2, 3.1);
        a = a * 0.45;
    }
    return s;
}
// One translucent shell of silk: x = soft sheet, y = bright filament, z = fine filament.
fn orb_silk(P: vec3<f32>, tt: f32, seed: f32) -> vec3<f32> {
    let sv = vec3<f32>(seed, seed, seed);
    let f1 = orb_fbm(P * 0.55 + sv + vec3<f32>(0.0, 0.0, tt));
    let f2 = orb_fbm(P * 0.80 + vec3<f32>(f1 * 2.4, f1 * 1.7, tt * 0.6) + sv * 2.0);
    let f3 = orb_fbm(P * 1.05 + vec3<f32>(f2 * 2.6, f1 * 1.6, -tt * 0.4) + sv * 5.0);
    let sheet = smoothstep(0.46, 0.74, f2);
    let fil = pow(1.0 - abs(2.0 * f3 - 1.0), 6.0) + 0.7 * pow(1.0 - abs(2.0 * f2 - 1.0), 9.0);
    let fine = pow(1.0 - abs(2.0 * f2 - 1.0), 16.0);
    return vec3<f32>(sheet, fil, fine);
}
fn orb_sparks(q: vec2<f32>, t: f32) -> f32 {
    let g = q * 9.0;
    let id = floor(g);
    let f = fract(g) - vec2<f32>(0.5, 0.5);
    let h = orb_hash21(id);
    let off = (vec2<f32>(orb_hash21(id + vec2<f32>(7.1, 7.1)), orb_hash21(id + vec2<f32>(3.3, 3.3))) - vec2<f32>(0.5, 0.5)) * 0.6;
    let dd = length(f - off);
    let tw = 0.55 + 0.45 * sin(t * (1.0 + h * 3.0) + h * 40.0);
    return step(0.88, h) * (1.0 - smoothstep(0.0, 0.17, dd)) * tw;
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let w0 = u_rune.params[0];
    let w1 = u_rune.params[1];
    let p2 = u_rune.params[2];
    let core = u_rune.params[3];
    let body = u_rune.params[4];
    let light = u_rune.params[5];
    let hot = u_rune.params[6];
    let rim = u_rune.params[7];
    let errTint = u_rune.params[8];

    let wA = w0.x;
    let wL = w0.y;
    let wT = w0.z;
    let wC = w0.w;
    let wS = w1.x;
    let wE = w1.y;
    let t = u_rune.time;
    let level = p2.x;
    let mot = p2.y;

    // Theme.Orb motion constants (Hz unless noted).
    let breathe_rate = 0.25;
    let swirl_speed = 0.9;
    let pulse_rate = 1.1;
    let ripple_speed = 0.9;
    let flow_speed = 0.35;
    let asleep_scale = 0.46;
    let glow_strength = 0.36;
    let asleep_brightness = 0.42;
    let listen_swell = 0.24;
    let base_scale = 0.66;

    let uv = in.uv * 2.0 - vec2<f32>(1.0, 1.0);
    let p = vec2<f32>(uv.x, -uv.y);

    // Size: small and breathing when asleep, swelling with the voice when listening.
    let breathe = sin(t * breathe_rate * ORB_TAU);
    var rsel = mix(base_scale, asleep_scale, wA);
    rsel = rsel * (1.0 + wA * 0.05 * breathe * mot);
    rsel = rsel * (1.0 + wL * listen_swell * level + wS * 0.05 * level + wC * 0.02 * sin(t * pulse_rate * ORB_TAU) * mot);
    let R = min(rsel, 0.93);

    let r = length(p);
    let d = r / R;
    let edge = max(fwidth(d), 1e-4);
    let alpha = 1.0 - smoothstep(1.0 - edge, 1.0 + edge, d);

    let q = p / R;
    let z = sqrt(max(0.0, 1.0 - dot(q, q)));

    // Flow speed per mood: nearly still asleep, faster and steady when acting.
    let speed = flow_speed * mix(1.0, 0.10, wA) * (1.0 + 1.7 * wC + 0.4 * wT) * mot;
    let tt = t * speed;

    // Thinking: spiral swirl, tighter towards the centre.
    let ang = wT * (3.4 * pow(1.0 - min(d, 1.0), 1.6) + t * swirl_speed * 0.4 * mot) + 0.25 * sin(tt * 0.6);
    let cs = cos(ang);
    let sn = sin(ang);
    let qs = vec2<f32>(cs * q.x - sn * q.y, sn * q.x + cs * q.y);

    // Two shells at different depths give the look of layered silk.
    let s1 = orb_silk(vec3<f32>(qs * 1.25, z * 0.9), tt, 0.0);
    let s2 = orb_silk(vec3<f32>(qs.yx * 0.85 + vec2<f32>(3.1, 3.1), z * 0.5 - 1.7), tt * 0.7, 7.0);
    var sheet = max(s1.x * 0.85, s2.x * 0.6);
    var fil = s1.y + 0.6 * s2.y;
    fil = fil / (1.0 + 0.5 * fil);
    var fine = min(s1.z + 0.6 * s2.z, 1.0);

    // Speaking: horizontal ripples driven by voice level.
    let y = q.y + (0.05 + 0.10 * level) * sin(q.x * 4.0 + t * 1.6) * mot;
    let band = sin(y * 12.0 - t * ripple_speed * ORB_TAU * mot);
    let line = pow(max(band, 0.0), 10.0) * (0.45 + 1.1 * level);
    fil = mix(fil, line * 1.3, wS * 0.85);
    fine = mix(fine, line * 0.6, wS * 0.8);
    sheet = mix(sheet, 0.35 + 0.35 * band, wS * 0.5);

    // Glass depth: more material seen near the edge.
    let edge_boost = 0.55 + 1.1 * (1.0 - z);
    var col = core.rgb;
    col = mix(col, body.rgb, sheet * 0.80);
    col = col + light.rgb * (fil * 2.1 * edge_boost * (0.30 + sheet) + sheet * sheet * 0.10);
    col = col + hot.rgb * fine * fil * 0.35;

    // Sparks.
    col = col + hot.rgb * orb_sparks(q, t * mot) * 0.16 * (0.2 + 1.8 * fil + sheet) * 1.5;

    // Listening and thinking: light gathers at the centre.
    let centre = exp(-dot(q, q) * 3.2);
    col = col + mix(light.rgb, hot.rgb, 0.08) * centre * (wL * (0.10 + 1.1 * level) + wT * 0.35);

    // Glass: bright rim, thin edge line, soft highlight.
    let fres = pow(1.0 - z, 3.0);
    col = col + rim.rgb * fres * 0.55;
    col = col + rim.rgb * smoothstep(0.94, 1.0, d) * 0.45;
    let hp = (q - vec2<f32>(-0.40, 0.55)) * vec2<f32>(1.0, 2.3);
    col = col + vec3<f32>(0.9, 1.0, 1.0) * exp(-dot(hp, hp) * 10.0) * 0.40;
    let hp2 = (q - vec2<f32>(0.45, -0.62)) * vec2<f32>(1.0, 2.6);
    col = col + rim.rgb * exp(-dot(hp2, hp2) * 12.0) * 0.25;

    // Asleep: dim.
    col = col * mix(1.0, asleep_brightness, wA);
    // Error: brief dim flicker towards the error tint.
    let flick = 0.5 + 0.5 * orb_noise3(vec3<f32>(t * 17.0, 3.0, 1.0));
    col = mix(col, errTint.rgb * (0.25 + fil * 0.8 + fres), wE * 0.6);
    col = col * mix(1.0, 0.35 + 0.65 * flick, wE);

    col = col / (1.0 + 0.30 * col);

    // Five capsule strokes. The audio level drives their peaks, with no idle timer.
    let bar = clamp(round(q.x / 0.15), -2.0, 2.0);
    let peak = 0.09 + 0.27 * exp(-bar * bar * 0.65);
    let amplitude = (wL + wS) * level * (0.15 + 0.10 * cos(bar * 2.0 + tt * 5.0 * mot));
    let delta = vec2<f32>(q.x - bar * 0.15, max(abs(q.y) - peak - amplitude + 0.043, 0.0));
    let shape = 1.0 - smoothstep(0.043 - edge * 0.55, 0.043 + edge * 0.55, length(delta));
    col = mix(col * (0.44 + 0.56 * smoothstep(0.34, 0.86, d)), vec3<f32>(0.99), shape);

    // Soft outer glow.
    let gd = max(d - 1.0, 0.0);
    var gi = exp(-gd * 3.0) * glow_strength * (0.10 + 0.20 * wL * level + 0.10 * wS * level + 0.08 * wC + 0.04 * wT);
    gi = gi * (1.0 - 0.7 * wA) * (1.0 - smoothstep(0.72, 1.0, r));
    let glow_col = mix(body.rgb, light.rgb, 0.5);
    let a = clamp(alpha + gi * (1.0 - alpha), 0.0, 1.0);
    if a <= 0.0005 {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    let rgb = (col * alpha + glow_col * gi * (1.0 - alpha)) / a;
    return rune_from_srgb(vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), a));
}
"#;

/// Build the shader for the current animator state and `Live<f32>` level.
/// Asleep weight above which the orb counts as settled.
const AT_REST: f32 = 0.99;

pub fn orb_shader(weights: [f32; 6], level: &Live<f32>, motion: f32) -> ElementShader {
    let uniforms = ShaderUniforms::new()
        .vec4([weights[0], weights[1], weights[2], weights[3]])
        .vec4([weights[4], weights[5], 0.0, 0.0])
        .live_f32(level)
        .f32(motion)
        .f32(0.0)
        .f32(0.0)
        .vec4(CORE_SRGB)
        .vec4(BODY_SRGB)
        .vec4(LIGHT_SRGB)
        .vec4(HOT_SRGB)
        .vec4(RIM_SRGB)
        .vec4(ERR_SRGB);
    let shader = ElementShader::new(ShaderSpec::new(ORB_WGSL)).uniforms(uniforms);
    // At rest the orb holds still: a running clock redraws the screen forever.
    if weights[0] > AT_REST { shader } else { shader.with_clock() }
}

/// The software renderer uses the same graphite and silver tones as the shader.
pub fn fallback_orb() -> El {
    let disc = el().size(68.0, 68.0).radius(34.0)
        .radial_gradient([0.43, 0.35], 46.0, [
            (0.0, srgb(0.32, 0.34, 0.39, 1.0)),
            (0.45, srgb(0.10, 0.11, 0.14, 1.0)),
            (0.65, srgb(0.045, 0.048, 0.065, 1.0)),
            (0.83, srgb(0.40, 0.44, 0.52, 1.0)),
            (1.0, srgb(0.88, 0.92, 1.0, 1.0)),
        ])
        .border(1.0, srgb(0.83, 0.86, 0.92, 0.58))
        .shadow(2.0, 10.0, srgb(0.02, 0.03, 0.05, 0.28))
        .center().child(crate::ui::voice_mark(srgb(1.0, 1.0, 1.0, 1.0), 1.25));
    el().w_full().h_full().center().child(disc)
}

/// The orb view: transparent root, one full-window interactive orb element with the shader.
pub fn view(s: &OrbState, _cx: &mut Cx<OrbState>) -> El {
    crate::ui::chat::view(s)
}

/// State of the orb overlay window.
pub struct OrbState {
    pub panel: crate::ui::chat::Panel,
    pub ctl: AppController,
    pub anim: OrbAnimator,
    /// Shared live voice level bound into the shader uniform (`Live<f32>`).
    pub level: Live<f32>,
    /// Stub brain for `--say` (echo reply on a deterministic timeline).
    pub echo: Option<EchoBrain>,
    /// Wall clock at the last `poll`.
    pub last_t: f64,
    /// Weights the current view was built with (to notice blend changes needing a rebuild).
    weights_built: [f32; 6],
    pub reduce_motion: bool,
    /// True when the real backend runtime is driving this state (not `--say` echo scenes).
    pub external: bool,
}

impl Default for OrbState {
    fn default() -> Self {
        Self::new()
    }
}

impl OrbState {
    /// Startup state: asleep unless the host CLI asked for `--say "text"`.
    pub fn new() -> Self {
        let cli = crate::window::cli();
        let cfg = wingman_core::config::WingmanConfig::load();
        let mut ctl = AppController::new().with_awake_timeout(cfg.awake_timeout);
        ctl.speak_replies = cfg.speak_replies;
        let mut s = Self {
            panel: Default::default(),
            ctl,
            anim: OrbAnimator::default(),
            level: Live::new(0.0),
            echo: None,
            last_t: 0.0,
            weights_built: [1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            reduce_motion: false,
            external: false,
        };
        if let Some(text) = cli.say.clone()
            && crate::runtime::is_headless()
        {
            s.start_say(&text);
        }
        s.anim.snap(s.ctl.model.phase, s.ctl.model.level);
        s.weights_built = s.anim.weights();
        s.level.set(s.anim.level());
        s
    }

    /// `--say "text"`: wake the orb and submit text. Uses the real backend when the runtime is
    /// running, otherwise the deterministic echo brain (tests / headless snapshots).
    pub fn start_say(&mut self, text: &str) {
        if !crate::runtime::is_headless() && crate::runtime::send(crate::runtime::Cmd::Say(text.to_string())) {
            return;
        }
        self.echo = Some(EchoBrain::start(&mut self.ctl, text));
        self.anim.snap(self.ctl.model.phase, self.ctl.model.level);
        self.weights_built = self.anim.weights();
        self.level.set(self.anim.level());
    }

    /// Orb tap: wake, stop if busy, otherwise sleep.
    pub fn tap(&mut self) {
        if self.external {
            crate::runtime::send(crate::runtime::Cmd::Tap);
            return;
        }
        self.ctl.orb_tapped();
        self.anim
            .step(1.0 / 60.0, self.ctl.model.phase, self.ctl.model.level, self.reduce_motion);
        self.level.set(self.anim.level());
    }

    /// Apply a backend snapshot to the view state and advance the animator.
    pub fn apply_snapshot(&mut self, snap: &crate::runtime::Snapshot, dt: f64, now: f64) -> bool {
        self.external = true;
        let before_phase = self.ctl.model.phase;
        let before_caption = self.ctl.model.caption.clone();
        let before_awake = self.ctl.model.is_awake();
        self.ctl.model.phase = snap.phase;
        self.ctl.model.caption = snap.caption.clone();
        self.ctl.model.level = snap.level;
        if snap.awake && self.ctl.model.phase == Phase::Asleep {
            self.ctl.model.phase = Phase::Listening;
        }
        let content_changed = self.panel.chat != snap.chat || self.panel.question != snap.question;
        if content_changed {
            self.panel.chat = snap.chat.clone();
            self.panel.question = snap.question.clone();
            if snap.chat.visible { self.panel.ready = false; }
        }
        let mut changed = content_changed || snap.phase == Phase::Listening || before_phase != snap.phase || before_caption != snap.caption || before_awake != snap.awake;
        if before_awake != snap.awake {
            crate::tray::refresh();
        }
        // Advance animator + live level.
        self.anim.step(dt, self.ctl.model.phase, self.ctl.model.level, self.reduce_motion);
        self.level.set(self.anim.level());
        let weights = self.anim.weights();
        let weights_moved = weights
            .iter()
            .zip(self.weights_built.iter())
            .any(|(a, b)| (a - b).abs() > 0.004);
        if weights_moved {
            self.weights_built = weights;
            changed = true;
        }
        let _ = now;
        changed
    }

    /// Right-click or double-click: open settings.
    pub fn open_menu(&mut self) {
        crate::window::want_menu();
    }

    /// Advance timers, the stub brain, the animator and the live level for `dt` seconds.
    /// Returns true when the view needs rebuilding (phase weights changed meaningfully).
    pub fn advance(&mut self, dt: f64, now: f64) -> bool {
        let dt = dt.clamp(0.0, 0.25);
        if let Some(mut echo) = self.echo.take() {
            echo.tick(dt, &mut self.ctl);
            if !echo.done() {
                self.echo = Some(echo);
            }
        }
        if !self.external {
            self.ctl.tick(dt);
        }
        // Stub speaker: pulse the orb level while the echo reply is "spoken".
        if let Some(echo) = &self.echo {
            if self.ctl.model.phase == Phase::Speaking {
                let level = echo.speaking_level(now);
                self.ctl.set_level(level);
            }
        }
        if self.ctl.model.phase != Phase::Speaking && self.ctl.model.phase != Phase::Listening {
            // Level collapses in any other phase (matches the reducer).
            self.ctl.set_level(0.0);
        }
        self.anim
            .step(dt, self.ctl.model.phase, self.ctl.model.level, self.reduce_motion);
        self.level.set(self.anim.level());

        let weights = self.anim.weights();
        let weights_moved = weights
            .iter()
            .zip(self.weights_built.iter())
            .any(|(a, b)| (a - b).abs() > 0.004);
        if weights_moved {
            self.weights_built = weights;
        }
        weights_moved
    }

    /// Snap the animator and live level to the controller's current phase/level (scenes).
    pub fn sync_scene(&mut self) {
        self.anim.snap(self.ctl.model.phase, self.ctl.model.level);
        self.weights_built = self.anim.weights();
        self.level.set(self.anim.level());
    }

    /// Drain controller effects (wired to the voice loop). Stub: log only.
    pub fn drain_effects(&mut self) {
        for effect in self.ctl.drain_effects() {
            match effect {
                crate::state::Effect::Speak(text) => eprintln!("[orb] speak: {text}"),
                other => eprintln!("[orb] effect: {other:?}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    // Port of SelfTest.swift `animator()`.
    #[test]
    fn animator_blends_to_listening_follows_level_and_settles() {
        let mut a = OrbAnimator::default();
        assert!(a.settled_asleep(), "starts settled asleep");
        for _ in 0..60 {
            a.step(1.0 / 60.0, Phase::Listening, 0.8, false);
        }
        assert!(a.weights()[1] > 0.95 && a.level() > 0.7, "blends to listening and follows level: {:?} {}", a.weights(), a.level());
        assert!((a.weights().iter().sum::<f32>() - 1.0).abs() < 0.01, "weights sum to 1");
        for _ in 0..200 {
            a.step(1.0 / 60.0, Phase::Asleep, 0.0, false);
        }
        assert!(a.settled_asleep(), "settles asleep again");
        a.step(0.5, Phase::Thinking, 1.0, true);
        assert_eq!(a.weights()[2], 1.0, "reduce motion snaps");
        assert_eq!(a.level(), 0.0, "reduce motion ignores level");
    }

    #[test]
    fn every_phase_gets_one_weight_and_snaps() {
        for p in Phase::ALL {
            let mut a = OrbAnimator::default();
            a.snap(p, 0.5);
            assert_eq!(a.weights()[p.orb_index()], 1.0);
            assert_eq!(a.weights().iter().sum::<f32>(), 1.0);
        }
    }

    #[test]
    fn orb_shader_has_live_level_and_all_color_slots() {
        let live = Live::new(0.4_f32);
        assert!(orb_shader([0.0, 1.0, 0.0, 0.0, 0.0, 0.0], &live, 1.0).uses_clock(), "moves while in use");
        let shader = orb_shader([1.0, 0.0, 0.0, 0.0, 0.0, 0.0], &live, 1.0);
        assert!(!shader.uses_clock(), "still at rest");
        assert!(shader.has_live(), "level is bound as a Live uniform");
        let (params, count) = shader.uniform_data().resolve();
        assert_eq!(count, 36, "9 vec4 slots");
        assert_eq!(params[0], [1.0, 0.0, 0.0, 0.0]);
        assert!((params[2][0] - 0.4).abs() < 1e-6, "live level resolved into params[2].x");
        assert_eq!(params[2][1], 1.0, "motion flag");
        assert_eq!(params[3], CORE_SRGB);
        assert_eq!(params[8], ERR_SRGB);
    }

    #[test]
    fn answer_change_redraws_even_without_phase_change() {
        let mut state = OrbState::new();
        let mut snap = crate::runtime::Snapshot::default();
        snap.chat.visible = true;
        snap.chat.doing = "Thinking".into();
        state.apply_snapshot(&snap,0.,0.);
        snap.chat.doing.clear();
        snap.chat.wingman = "Hello".into();
        assert!(state.apply_snapshot(&snap,0.,0.));
    }

    #[test]
    fn view_builds_with_orb_key_and_fallback() {
        let mut rt = Runtime::new(OrbState::new(), view, (120.0, 120.0), Env::new(true, 2.0));
        rt.frame(0.0);
        assert!(rt.find("orb").is_some(), "orb element is present and tappable");
    }

    #[test]
    fn tapping_the_orb_wakes_sleeps_and_stops() {
        let mut s = OrbState::new();
        s.reduce_motion = true;
        s.tap();
        assert_eq!(s.ctl.model.phase, Phase::Listening, "tap when asleep wakes");
        s.tap();
        assert_eq!(s.ctl.model.phase, Phase::Asleep, "tap when idle sleeps");
        s.tap();
        s.ctl.submit("open safari");
        s.tap();
        assert_eq!(s.ctl.model.phase, Phase::Listening, "tap while busy stops");
    }

    #[test]
    fn advance_drives_phase_weights_and_live_level() {
        let mut s = OrbState::new();
        s.ctl.wake();
        s.ctl.set_level(0.8);
        let mut rebuilt = false;
        for i in 0..80 {
            rebuilt |= s.advance(1.0 / 60.0, i as f64 / 60.0);
        }
        assert!(rebuilt, "blending to listening asks for rebuilds");
        assert!(s.anim.weights()[1] > 0.99);
        assert!((s.level.get() - 0.8).abs() < 0.02, "live level follows the model level: {}", s.level.get());
        assert!(!s.advance(1.0 / 60.0, 2.0), "settled weights need no rebuild");
    }

    #[test]
    fn say_stub_wakes_thinks_acts_speaks_and_settles() {
        let mut s = OrbState::new();
        s.start_say("open safari");
        assert_eq!(s.ctl.model.phase, Phase::Thinking);
        assert_eq!(s.ctl.model.caption.as_deref(), Some("“open safari”"));
        let mut t = 0.0;
        let mut phases = vec![s.ctl.model.phase];
        let mut spoke = false;
        while t < 10.0 {
            t += 1.0 / 30.0;
            s.advance(1.0 / 30.0, t);
            if phases.last() != Some(&s.ctl.model.phase) {
                phases.push(s.ctl.model.phase);
            }
            if s.ctl.model.phase == Phase::Speaking {
                spoke = true;
            }
            if spoke && s.ctl.model.phase == Phase::Listening {
                break;
            }
        }
        assert!(s.echo.is_none(), "stub brain finished and was dropped");
        assert_eq!(
            phases,
            vec![Phase::Thinking, Phase::Acting, Phase::Speaking, Phase::Listening],
            "stub brain walks heard -> acting -> speaking -> listening"
        );
        assert_eq!(s.ctl.model.caption.as_deref(), Some("You said: open safari"));
    }
}
