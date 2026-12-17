//! The voice mark and conversation share one window and one redraw cycle.
use crate::orb::{OrbState, srgb};
use crate::runtime::{Chat, Cmd, send};
use crate::state::Phase;
use rune::{El, TextStyle, Tx, row, col, el, text};

#[derive(Default)]
pub struct Panel {
    pub chat: Chat,
    pub question: Option<(u64, String)>,
    pub ready: bool,
    pub typing: Option<bool>,
    pub edit: rune::TextEdit,
    pub side: i8,
    pub frame: Option<(f32, f32, i8)>,
}

enum Mode<'a> {
    Idle,
    Ready,
    Listening,
    Working(&'a str),
    Asking(u64, &'a str),
    Done(&'a str),
}

fn mode(s: &OrbState) -> Mode<'_> {
    let p = &s.panel;
    let c = &p.chat;
    if let Some((id, q)) = &p.question {
        return Mode::Asking(*id, q);
    }
    if s.ctl.model.phase == Phase::Listening
        && (!c.visible || c.doing.starts_with("Listening") || !s.external)
    {
        return Mode::Listening;
    }
    if c.visible {
        if !c.doing.is_empty() { return Mode::Working(&c.doing); }
        if !c.wingman.is_empty() { return Mode::Done(&c.wingman); }
    }
    if p.ready { Mode::Ready } else { Mode::Idle }
}

/// What the person said, kept to two small lines: the latest words while talking, the start afterwards.
fn heard(s: &OrbState) -> Option<String> {
    let c = &s.panel.chat;
    let listening = matches!(mode(s), Mode::Listening);
    if !c.visible || c.you.trim().is_empty() || matches!(mode(s), Mode::Idle | Mode::Ready | Mode::Asking(..)) {
        return None;
    }
    let you = c.you.trim();
    let n = you.chars().count();
    Some(if n <= HEARD { you.into() }
        else if listening { format!("…{}", you.chars().skip(n - HEARD).collect::<String>().trim_start()) }
        else { format!("{}…", you.chars().take(HEARD).collect::<String>().trim_end()) })
}
const HEARD: usize = 72;

pub fn size(s: &OrbState) -> (f32, f32) {
    if let Some(you) = heard(s) {
        let (main, extra) = match mode(s) {
            Mode::Working(t) => (t, 110.),
            Mode::Done(t) => (t, 76.),
            _ => ("", 110.),
        };
        let longest = (you.chars().count() as f32 * 7.2).max(main.chars().count() as f32 * 8.);
        let w = (extra + longest).clamp(166., 368.);
        let rows = |t: &str, each: f32| -> f32 {
            let cols = ((w - extra) / each).max(1.) as usize;
            t.lines().map(|l| l.chars().count().max(1).div_ceil(cols)).sum::<usize>() as f32
        };
        let h = 24. + rows(&you, 7.2) * 17. + if main.is_empty() { 0. } else { 4. + rows(main, 8.) * 20. };
        return (w, h.clamp(48., 284.));
    }
    let (label, extra) = match mode(s) {
        Mode::Idle => return (48., 48.),
        Mode::Ready => return (232., 48.),
        Mode::Listening => return (166., 48.),
        Mode::Working(t) => (t, 110.),
        Mode::Asking(_, t) => (t, 163.),
        Mode::Done(t) => (t, 76.),
    };
    let w = (extra + label.chars().count() as f32 * 8.).clamp(138., 368.);
    let cols = ((w - extra) / 8.).max(1.) as usize;
    let lines: usize = label.lines().map(|l| l.chars().count().max(1).div_ceil(cols)).sum();
    (w, (24. + lines as f32 * 20.).clamp(48., 284.))
}

fn submit(s: &mut OrbState, _: &mut Tx) {
    let t = s.panel.edit.text.trim();
    if !t.is_empty() && send(Cmd::Say(t.into())) {
        s.panel.edit = Default::default();
        s.panel.ready = false;
    }
}

pub fn view(s: &OrbState) -> El {
    let ink = srgb(1., 1., 1., 1.);
    let font = TextStyle::new(13., 500.);
    let (w, h) = size(s);
    let mark = row().key("orb").size(38., 38.).center().radius(19.)
        .fill(ink.alpha(0.09)).border(1., ink.alpha(0.25))
        .child(super::voice_mark(ink, 0.85))
        .on_drag(|s: &mut OrbState, d: &mut rune::Drag, _: &mut Tx| {
            if d.dx.abs() > 24. {
                s.panel.side = if d.dx < 0. { -1 } else { 1 };
            }
        })
        .on_press(|s: &mut OrbState| match mode(s) {
            Mode::Idle | Mode::Ready => s.panel.ready = !s.panel.ready,
            _ => crate::runtime::stop(),
        });
    let mut bar = row().key("capsule").size(w, h).center_y().padding(5.).gap(10.).radius(24.)
        .border(1., ink.alpha(0.22)).fill(srgb(0.055, 0.06, 0.07, 0.94))
        .on_secondary_press(|s: &mut OrbState, _: rune::PointerPress, _: &mut Tx| s.open_menu())
        .child(mark);
    let label = |t: &str| col().grow(1.).min_w(0.).max_h(h - 12.)
        .scroll(rune::ScrollSpec { stick_bottom: false })
        .gap(4.)
        .children(heard(s).map(|you| text(you).key("heard").font(TextStyle::new(12., 450.)).color(ink.alpha(0.62)).wrap()))
        .children((!t.is_empty()).then(|| text(t).font(font).color(ink).wrap()));
    let button = || row().size(36., 30.).radius(15.).fill(ink.alpha(0.11)).center();
    match mode(s) {
        Mode::Idle => {}
        Mode::Ready => bar = bar.child(rune::text_input(&s.panel.edit, font)
            .single_line().key("request").grow(1.).color(ink)
            .placeholder("Talk or type", ink.alpha(0.83))
            .on_edit(|s: &mut OrbState| &mut s.panel.edit).on_submit(submit)),
        Mode::Listening => {
            let words = heard(s).is_some();
            if words { bar = bar.child(label("")); }
            let mut bars = row().center().gap(4.);
            if words { bars = bars.size(42., 30.); }
            for i in 0..if words { 5 } else { 13 } {
                let a = (s.last_t as f32 * 9. + i as f32 * 1.5).sin().abs();
                let height = 4. + a * (10. + s.anim.level() * 14.);
                bars = bars.child(el().size(2.5, height).radius(2.).fill(ink));
            }
            bar = bar.child(bars);
        }
        Mode::Working(t) => bar = bar.child(label(t))
            .child(button().key("stop").label("Stop")
                .child(el().size(9., 9.).radius(2.).fill(ink))
                .on_press(|_: &mut OrbState| crate::runtime::stop())),
        Mode::Asking(id, t) => {
            bar = bar.child(label(t));
            for (yes, name) in [(true, "Yes"), (false, "No")] {
                bar = bar.child(button().key(name).child(text(name).font(font).color(ink))
                    .on_press(move |_: &mut OrbState| { send(Cmd::Answer(id, yes)); }));
            }
        }
        Mode::Done(t) => {
            bar = bar.child(label(t));
        }
    }
    if s.panel.chat.visible && s.panel.chat.sharing {
        bar = bar.child(el().absolute(33., 6.).size(6., 6.).radius(3.)
            .fill(srgb(1., 0.7, 0.2, 1.)).label("Screen sharing"));
    }
    bar
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn approval_replaces_work_controls() {
        for asking in [false, true] {
            let mut s = OrbState::new();
            s.panel.chat.visible = true;
            s.panel.chat.doing = "Checking controls".into();
            s.panel.question = asking.then(|| (1, "Continue?".into()));
            let dimensions = size(&s);
            let mut rt = Runtime::new(s, crate::orb::view, dimensions, Env::new(true, 2.));
            rt.frame(0.);
            assert_eq!(rt.find("stop").is_some(), !asking);
            assert_eq!(rt.find("Yes").is_some(), asking);
            assert_eq!(rt.find("No").is_some(), asking);
        }
    }

    #[test]
    fn the_persons_words_stay_above_the_answer() {
        let mut s = OrbState::new();
        s.panel.chat.visible = true;
        s.panel.chat.wingman = "Saved.".into();
        let short = size(&s).1;
        s.panel.chat.you = "save this file to my desktop".into();
        assert!(size(&s).1 > short);
        let dimensions = size(&s);
        let mut rt = Runtime::new(s, crate::orb::view, dimensions, Env::new(true, 2.));
        rt.frame(0.);
        assert!(rt.find("heard").is_some());
    }

    #[test]
    fn long_answers_grow_down_then_scroll() {
        let mut s = OrbState::new();
        s.panel.chat.visible = true;
        s.panel.chat.wingman = "Line one\nLine two".into();
        assert!(size(&s).1 > 48.);
        s.panel.chat.wingman = "Line\n".repeat(100);
        assert_eq!(size(&s).1, 284.);
    }
}
