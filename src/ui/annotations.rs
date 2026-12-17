//! Fullscreen click-through annotation overlay: circles, an arrow and short notes drawn over the
//! screen while Wingman points something out. The window is a `WindowOptions::overlay` with
//! click-through left on, so it never intercepts input meant for the app below.
//!
//! Skeleton: stores a note, rings and a demo scene; the hands layer feeds real items.

use rune::tok::{self, type_};
use rune::{Cx, El, el, text};

use crate::orb::srgb;

/// A ring to draw in window points, top-left origin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ring {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Ring {
    pub fn circle(x: f32, y: f32, d: f32) -> Self {
        Self { x, y, w: d, h: d }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AnnotationsState {
    pub click: Option<(f32,f32)>,
    /// A short text note, e.g. "Click here".
    pub note: Option<String>,
    /// Gold rings around elements.
    pub rings: Vec<Ring>,
    /// Emerald pointer arrow (start point + rotation in radians).
    pub arrow: Option<((f32, f32), f32)>,
    /// Whether the example annotation should be shown (for snapshots; off in real use).
    pub demo: bool,
}

impl AnnotationsState {
    /// The `--scene demo` annotation set: one gold ring, an emerald arrow and a note.
    pub fn demo() -> Self {
        Self {
            note: Some("Click here".into()),
            rings: vec![Ring::circle(430.0, 220.0, 190.0)],
            arrow: Some(((700.0, 360.0), -0.55)),
            demo: true,
            click: Some((330.,250.)),
        }
    }

    pub fn clear(&mut self) {
        self.note = None;
        self.rings.clear();
        self.arrow = None;
        self.demo = false;
        self.click = None;
    }
}

pub fn view(s: &AnnotationsState, _cx: &mut Cx<AnnotationsState>) -> El {
    let gold = srgb(1.0, 0.62, 0.18, 1.0);
    let emerald = srgb(0.20, 0.95, 0.60, 1.0);
    let dark = tok::theme(true);

    // Transparent root: no opaque fill, so the overlay window stays see-through and click-through.
    let mut root = el().key("annotations-root").w_full().h_full();

    if let Some((x,y)) = s.click {
        let white = srgb(1.,1.,1.,0.92);
        let black = srgb(0.,0.,0.,0.78);
        root = root.child(el().absolute(x,y).child(text("➤").font(rune::TextStyle::new(24.,600.)).color(white).rotate(-2.35)))
            .child(el().absolute(x+17.,y+22.).px(8.).py(4.).radius(12.).fill(white)
                .border(1.,black.alpha(0.2)).child(text("Wingman").font(type_::LABEL).color(black)));
    }
    for (i, ring) in s.rings.iter().enumerate() {
        root = root.child(
            el()
                .key(format!("anno-ring-{i}"))
                .absolute(ring.x, ring.y)
                .size(ring.w, ring.h)
                .radius(ring.w.min(ring.h) / 2.0)
                .border(4.0, gold),
        );
    }

    if let Some(((x, y), angle)) = s.arrow {
        let shaft = el()
            .key("anno-arrow")
            .absolute(x, y)
            .size(140.0, 6.0)
            .radius(3.0)
            .origin(0.5, 0.5)
            .rotate(angle)
            .fill(emerald)
            .shadow(0.0, 12.0, srgb(0.20, 0.95, 0.60, 0.45));
        root = root.child(shaft);
    }

    if let Some(note) = &s.note {
        let pill = el()
            .key("anno-note")
            .absolute(430.0, 130.0)
            .padding(10.0)
            .radius(10.0)
            .fill(srgb(0.02, 0.05, 0.06, 0.88))
            .border(1.0, srgb(1.0, 0.62, 0.18, 0.6))
            .child(text(note.as_str()).font(type_::LABEL).color(dark.text));
        root = root.child(pill);
    }

    root
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn empty_overlay_draws_nothing_and_demo_adds_items() {
        let mut rt = Runtime::new(
            AnnotationsState::default(),
            view,
            (960.0, 540.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);
        assert!(rt.find("anno-ring-0").is_none(), "no rings when empty");

        let mut rt = Runtime::new(
            AnnotationsState::demo(),
            view,
            (960.0, 540.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);
        assert!(rt.find("anno-ring-0").is_some(), "demo ring present");
        assert!(rt.find("anno-arrow").is_some(), "demo arrow present");
        assert!(rt.find("anno-note").is_some(), "demo note present");
    }

    #[test]
    fn clear_removes_everything() {
        let mut s = AnnotationsState::demo();
        s.clear();
        assert!(s.note.is_none() && s.rings.is_empty() && s.arrow.is_none() && !s.demo);
    }
}
