//! A pinned picture's content (`specs/2026-12-02-capture.md` §5): the
//! picture at its zoom inside the table's card border and cast at
//! `radiusMd`, the thumbnail's card, and while the pointer is on it a
//! close button over its top-left corner. The surface is the card with
//! the cast's reach round it.

use fs_theme::color::Rgba;
use fs_theme::theme::Theme;
use fs_types::IRect;

use crate::paint::{Kit, Painter};
use crate::scene::{Bitmap, NodeId, Paint, Scene};
use crate::surfaces::thumb;

/// The smallest a pin's shorter side zooms down to, in logical pixels.
pub const MIN_SIDE: f64 = 48.0;
/// The most a pin zooms in past the picture's own pixels.
pub const MAX_ZOOM: f64 = 4.0;

/// How far the surface reaches past the card on every side: the cast's.
pub fn pad(theme: &Theme) -> i32 {
    thumb::cast(theme).ceil() as i32
}

/// The surface for a card `card` big.
pub fn surface_size(card: (i32, i32), theme: &Theme) -> (i32, i32) {
    let p = pad(theme);
    (card.0 + p * 2, card.1 + p * 2)
}

/// The close button over the card's top-left corner.
pub fn close_rect(card: IRect, theme: &Theme) -> IRect {
    let s = &theme.space;
    let d = (s.control_height * 0.75).round() as i32;
    let inset = s.xs.round() as i32;
    IRect::new(card.x + inset, card.y + inset, d, d)
}

pub struct Sheet {
    pub scene: Scene,
    nodes: Vec<NodeId>,
    pub card: IRect,
}

impl Sheet {
    pub fn new(card: (i32, i32), theme: &Theme) -> Self {
        let p = pad(theme);
        let size = surface_size(card, theme);
        Self { scene: Scene::clear(size.0, size.1), nodes: Vec::new(), card: IRect::new(p, p, card.0, card.1) }
    }

    /// The card with the picture in it; `close` carries the close button
    /// and whether the pointer is on it.
    pub fn draw(&mut self, picture: &Bitmap, close: Option<bool>, theme: &Theme, kit: &mut Kit) {
        let card = self.card;
        let b = thumb::card_box(theme);
        let radius = theme.radii.md;
        let bw = b.border.as_ref().map_or(0.0, |l| l.width).round() as i32;
        let mut p = Painter::new(&mut self.scene, &mut self.nodes, None);
        crate::ui::boxes::paint(&mut p, card, &b, radius, 1.0, 0.0);
        let inner = IRect::new(card.x + bw, card.y + bw, card.w - bw * 2, card.h - bw * 2);
        let inner_radius = (radius - f64::from(bw)).max(0.0) as f32;
        p.shape(inner, Paint::Picture { image: picture.clone(), alpha: 1.0, radius: inner_radius });
        if let Some(hot) = close {
            // The thumbnail's play mark, a plate any picture under it reads on.
            let r = close_rect(card, theme);
            p.rect(r, Rgba::BLACK.with_alpha(if hot { 0.75 } else { 0.55 }), r.w as f32 / 2.0);
            kit.glyph(&mut p, "x", theme.font_size.body as f32, r, Rgba::WHITE);
        }
        p.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_sits_a_cast_in_on_every_side_with_its_close_button_inside() {
        let theme = Theme::default();
        let sheet = Sheet::new((300, 200), &theme);
        let p = pad(&theme);
        assert_eq!((sheet.scene.size.w, sheet.scene.size.h), (300 + p * 2, 200 + p * 2));
        assert_eq!((sheet.card.x, sheet.card.y), (p, p));
        let close = close_rect(sheet.card, &theme);
        assert!(close.x > sheet.card.x && close.right() < sheet.card.right() && close.bottom() < sheet.card.bottom());
    }
}
