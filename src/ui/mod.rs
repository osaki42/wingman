//! Rune views for Wingman: status/settings menu, setup checklist, annotations overlay.

pub mod annotations;
pub mod chat;
pub mod menu;
pub mod setup;

/// Five rounded bars shared by the desktop panel and Settings.
pub(crate) fn voice_mark(ink: rune::Color, scale: f32) -> rune::El {
    let mut bars = rune::row().center_y().gap(2.0 * scale);
    for height in [6.0, 13.0, 20.0, 11.0, 7.0] {
        bars = bars.child(rune::el().size(2.5 * scale, height * scale).radius(2.0 * scale).fill(ink));
    }
    bars
}
