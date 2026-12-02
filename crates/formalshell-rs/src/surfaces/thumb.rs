//! The capture thumbnail's content (`specs/2026-12-02-capture.md` §4),
//! macOS's floating screenshot preview: the picture fitted in `FIT`, inside
//! the table's card border and cast at `radiusMd`, a recording's carrying a
//! play mark, and the right-click menu floating off its top edge through
//! the kit's own float.
//!
//! The surface is a fixed box in the output's corner with the card resting
//! `screenPadding` in from its right and bottom edges, room above for the
//! menu and room to the left for the swipe's rubber band and the cast. The
//! card is painted at rest and moved by its nodes' transform, so the slide
//! and the swipe travel by fractional offsets.

use std::time::Instant;

use fs_theme::color::Rgba;
use fs_theme::palette::ColorRole;
use fs_theme::style::Role;
use fs_theme::theme::Theme;
use fs_types::IRect;
use vello_cpu::kurbo::{Affine, Rect};

use crate::paint::{Kit, Painter};
use crate::scene::{Bitmap, NodeId, Paint, Scene};
use crate::scroll;
use crate::ui::{Size, Ui, w};

/// The box a picture is fitted in, in logical pixels, never enlarged.
pub const FIT: (f64, f64) = (240.0, 160.0);
/// A card with no picture to show (a recording whose frame could not be
/// read): 16:9 in the box.
pub const BLANK: (i32, i32) = (240, 135);
/// The most rows a menu holds.
const ROWS: f64 = 7.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Shot,
    Recording,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shot => "shot",
            Self::Recording => "recording",
        }
    }
}

/// One row of the right-click menu: the `screenshot thumbnail` word its
/// press carries, its glyph and its label.
pub struct Row {
    pub id: &'static str,
    pub glyph: &'static str,
    pub label: &'static str,
}

const SHOT: [Row; 7] = [
    Row { id: "edit", glyph: "square-pen", label: "Edit" },
    Row { id: "copy", glyph: "copy", label: "Copy" },
    Row { id: "copyText", glyph: "scan-text", label: "Copy text" },
    Row { id: "pin", glyph: "pin", label: "Pin" },
    Row { id: "folder", glyph: "folder-open", label: "Show in folder" },
    Row { id: "delete", glyph: "trash-2", label: "Delete" },
    Row { id: "close", glyph: "x", label: "Close" },
];

const RECORDING: [Row; 5] = [
    Row { id: "play", glyph: "play", label: "Play" },
    Row { id: "gif", glyph: "image-play", label: "Make GIF" },
    Row { id: "folder", glyph: "folder-open", label: "Show in folder" },
    Row { id: "delete", glyph: "trash-2", label: "Delete" },
    Row { id: "close", glyph: "x", label: "Close" },
];

pub fn rows(kind: Kind) -> &'static [Row] {
    match kind {
        Kind::Shot => &SHOT,
        Kind::Recording => &RECORDING,
    }
}

pub fn card_box(theme: &Theme) -> fs_theme::style::BoxStyle<Rgba> {
    theme.box_style(Role::Card, Some("opaque"))
}

/// How far the card's cast reaches past it.
pub fn cast(theme: &Theme) -> f64 {
    fs_theme::style::geometry::cast_pad(&card_box(theme).casts)
}

/// The surface for a card `card` big: `screenPadding` right of and under
/// it, the rubber band and the cast left of it (and the box's whole width,
/// which a narrow card's menu may need), and the menu over it.
pub fn surface_size(card: (i32, i32), theme: &Theme) -> (i32, i32) {
    let s = &theme.space;
    let menu = s.control_height * ROWS + s.xxs * 3.0;
    let w = f64::from(card.0).max(FIT.0) + s.screen_padding + scroll::REACH_MAX + cast(theme);
    let h = f64::from(card.1) + s.screen_padding + menu + scroll::REACH_MAX + cast(theme);
    (w.ceil() as i32, h.ceil() as i32)
}

/// The card's resting rect in a surface `size` big.
pub fn card_rect(size: (i32, i32), card: (i32, i32), theme: &Theme) -> IRect {
    let pad = theme.space.screen_padding.round() as i32;
    IRect::new(size.0 - pad - card.0, size.1 - pad - card.1, card.0, card.1)
}

/// How far right the card goes to be wholly off the surface, cast and all.
pub fn out_x(size: (i32, i32), card: IRect, theme: &Theme) -> f64 {
    f64::from(size.0 - card.x) + cast(theme)
}

/// How far down it goes to be wholly off the surface.
pub fn out_y(size: (i32, i32), card: IRect, theme: &Theme) -> f64 {
    f64::from(size.1 - card.y) + cast(theme)
}

pub struct Sheet {
    pub scene: Scene,
    nodes: Vec<NodeId>,
    /// The menu, floated off an anchor as big as the card.
    pub ui: Ui,
    pub card: IRect,
}

impl Sheet {
    pub fn new(size: (i32, i32), card: IRect) -> Self {
        let mut ui = Ui::new(None);
        ui.float_room = Some(IRect::new(0, 0, size.0, size.1));
        Self { scene: Scene::clear(size.0, size.1), nodes: Vec::new(), ui, card }
    }

    /// The card `offset` off its rest at `alpha`, its menu open over it
    /// when `menu`; true while the menu's own clocks run.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, picture: Option<&Bitmap>, kind: Kind, offset: (f64, f64), alpha: f32, menu: bool, theme: &Theme, kit: &mut Kit, now: Instant) -> bool {
        let card = self.card;
        for id in &self.nodes {
            self.scene.set_transform(*id, Affine::IDENTITY);
        }
        self.ui.set_transform(&mut self.scene, Affine::IDENTITY);
        let b = card_box(theme);
        let radius = theme.radii.md;
        let bw = b.border.as_ref().map_or(0.0, |l| l.width).round() as i32;
        let mut p = Painter::new(&mut self.scene, &mut self.nodes, None);
        crate::ui::boxes::paint(&mut p, card, &b, radius, alpha, 0.0);
        let inner = IRect::new(card.x + bw, card.y + bw, card.w - bw * 2, card.h - bw * 2);
        let inner_radius = (radius - f64::from(bw)).max(0.0) as f32;
        match picture {
            Some(image) => p.shape(inner, Paint::Picture { image: image.clone(), alpha, radius: inner_radius }),
            None => {
                let muted = theme.colors.get(ColorRole::MutedForeground);
                kit.glyph(&mut p, "film", theme.font_size.heading as f32 * 2.0, inner, muted.with_alpha(muted.a * alpha));
            }
        }
        if kind == Kind::Recording && picture.is_some() {
            // QuickTime's mark over a video's frame.
            let d = (theme.space.control_height * 1.25).round() as i32;
            let mark = IRect::new(inner.x + (inner.w - d) / 2, inner.y + (inner.h - d) / 2, d, d);
            p.rect(mark, Rgba::BLACK.with_alpha(0.45 * alpha), d as f32 / 2.0);
            kit.glyph(&mut p, "play", theme.font_size.heading as f32, mark, Rgba::WHITE.with_alpha(alpha));
        }
        self.ui.anchor = p.last();
        p.finish();
        let mut anchor = w::space(f64::from(card.h)).width(Size::Px(f64::from(card.w)));
        if menu {
            let s = &theme.space;
            let list = rows(kind).iter().map(|r| w::menu_item(s, r.glyph, r.label, false, Vec::new()).on(r.id));
            anchor = anchor.float(w::column(0.0, list.collect()));
        }
        let rect = Rect::new(f64::from(card.x), f64::from(card.y), f64::from(card.right()), f64::from(card.bottom()));
        let drawn = self.ui.draw(&anchor, rect, None, alpha, theme, kit, &mut self.scene, now);
        let t = Affine::translate(offset);
        for id in &self.nodes {
            self.scene.set_transform(*id, t);
        }
        self.ui.set_transform(&mut self.scene, t);
        drawn.animating
    }

    /// The open menu's card and each row's word and box, in the surface.
    pub fn menu(&self) -> Option<(IRect, Vec<(String, IRect)>)> {
        let (card, _) = *self.ui.float_cards.first()?;
        let rows = self.ui.hits.iter().filter(|h| h.on.as_ref().is_some_and(|o| o.as_str() != "float")).filter_map(|h| Some((h.on.as_ref()?.as_str().to_owned(), h.rect))).collect();
        Some((card, rows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_rests_a_screen_padding_in_from_both_edges_with_room_for_its_menu() {
        let theme = Theme::default();
        let size = surface_size((240, 135), &theme);
        let card = card_rect(size, (240, 135), &theme);
        let pad = theme.space.screen_padding as i32;
        assert_eq!((size.0 - card.right(), size.1 - card.bottom()), (pad, pad));
        assert!(f64::from(card.y) >= theme.space.control_height * ROWS);
        assert!(out_x(size, card, &theme) > f64::from(card.w + pad));
    }

    #[test]
    fn each_kind_has_its_own_rows_and_both_close() {
        assert_eq!(rows(Kind::Shot).iter().map(|r| r.id).collect::<Vec<_>>(), ["edit", "copy", "copyText", "pin", "folder", "delete", "close"]);
        assert_eq!(rows(Kind::Recording).iter().map(|r| r.id).collect::<Vec<_>>(), ["play", "gif", "folder", "delete", "close"]);
    }
}
