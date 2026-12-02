//! The editor on a file: one modal surface, a plain 0.5 black scrim over
//! the desktop and an opaque card holding the picture fitted in its middle
//! (zoomed and panned through `View`), the annotations over it, and the
//! tools card along the card's foot.

use std::time::Instant;

use fs_theme::color::Rgba;
use fs_theme::style::Role;
use fs_theme::theme::Theme;
use vello_cpu::kurbo::{Affine, Rect};

use super::editor::{self, Editor};
use super::marks;
use crate::paint::{Kit, Painter};
use crate::scene::{NodeId, Paint, Scene};
use crate::ui::Ui;
use fs_types::IRect;

/// The zoom over the fitted picture and the pan off its centred place, in
/// logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub zoom: f64,
    pub pan: (f64, f64),
}

impl Default for View {
    fn default() -> Self {
        Self { zoom: 1.0, pan: (0.0, 0.0) }
    }
}

pub const MAX_ZOOM: f64 = 16.0;

impl View {
    /// The fitted scale in `viewport` for a picture `size` pixels drawn at
    /// `unit` pixels a point: never past one picture pixel to a device one.
    pub fn fit(viewport: IRect, size: (f64, f64), unit: f64) -> f64 {
        (f64::from(viewport.w) / size.0).min(f64::from(viewport.h) / size.1).min(1.0 / unit)
    }

    /// Where the picture lands, on whole pixels.
    pub fn place(&self, viewport: IRect, size: (f64, f64), unit: f64) -> IRect {
        let k = Self::fit(viewport, size, unit) * self.zoom;
        let (w, h) = (size.0 * k, size.1 * k);
        let x = f64::from(viewport.x) + (f64::from(viewport.w) - w) / 2.0 + self.pan.0;
        let y = f64::from(viewport.y) + (f64::from(viewport.h) - h) / 2.0 + self.pan.1;
        IRect::new(x.round() as i32, y.round() as i32, w.round().max(1.0) as i32, h.round().max(1.0) as i32)
    }

    /// Zoomed by `factor` about (x, y), the picture's point under it held
    /// there.
    pub fn zoom_about(&mut self, viewport: IRect, size: (f64, f64), unit: f64, factor: f64, (x, y): (f64, f64)) {
        let fit = Self::fit(viewport, size, unit);
        let before = self.place(viewport, size, unit);
        let k = fit * self.zoom;
        let (px, py) = ((x - f64::from(before.x)) / k, (y - f64::from(before.y)) / k);
        self.zoom = (self.zoom * factor).clamp(1.0, MAX_ZOOM / (fit * unit).max(1e-6));
        let k2 = fit * self.zoom;
        let (w, h) = (size.0 * k2, size.1 * k2);
        let centred = (f64::from(viewport.x) + (f64::from(viewport.w) - w) / 2.0, f64::from(viewport.y) + (f64::from(viewport.h) - h) / 2.0);
        self.pan = (x - px * k2 - centred.0, y - py * k2 - centred.1);
        if self.zoom == 1.0 {
            self.pan = (0.0, 0.0);
        }
    }
}

/// From the picture's pixels to the surface, off where it was placed.
pub fn to_surface(placed: IRect, size: (f64, f64)) -> Affine {
    Affine::translate((f64::from(placed.x), f64::from(placed.y))) * Affine::scale_non_uniform(f64::from(placed.w) / size.0, f64::from(placed.h) / size.1)
}

pub struct FileSheet {
    pub scene: Scene,
    base: Vec<NodeId>,
    marks: Vec<NodeId>,
    nodes: Vec<NodeId>,
    pub toolbar: Ui,
    /// The modal card, the picture's viewport and the toolbar's row, as
    /// last drawn.
    pub card: IRect,
    pub viewport: IRect,
    pub bar: IRect,
    /// Where the picture landed.
    pub placed: IRect,
}

impl FileSheet {
    pub fn new(width: i32, height: i32) -> Self {
        Self {
            scene: Scene::clear(width, height),
            base: Vec::new(),
            marks: Vec::new(),
            nodes: Vec::new(),
            toolbar: Ui::new(None),
            card: IRect::default(),
            viewport: IRect::default(),
            bar: IRect::default(),
            placed: IRect::default(),
        }
    }

    /// Lays the card out for the toolbar `el` would draw.
    fn layout(&mut self, el: &crate::ui::El, theme: &Theme, kit: &mut Kit) -> f64 {
        let (sw, sh) = (self.scene.size.w, self.scene.size.h);
        let s = &theme.space;
        let margin = (s.screen_padding * 2.0).round() as i32;
        let pad = s.sm;
        let (tw, th) = crate::ui::measure(el, f64::from(sw), theme, kit);
        self.card = IRect::new(margin, margin, sw - margin * 2, sh - margin * 2);
        let foot = (th + pad * 2.0).round() as i32;
        let p = pad.round() as i32;
        self.viewport = IRect::new(self.card.x + p, self.card.y + p, self.card.w - p * 2, self.card.h - p - foot);
        let bw = (tw.round() as i32).min(self.card.w - p * 2);
        self.bar = IRect::new(self.card.x + (self.card.w - bw) / 2, self.card.bottom() - foot + p, bw, th.round() as i32);
        th
    }

    pub fn draw(&mut self, ed: &mut Editor, view: &View, theme: &Theme, kit: &mut Kit, now: Instant) -> bool {
        let (sw, sh) = (self.scene.size.w, self.scene.size.h);
        let el = ed.toolbar(theme, false);
        self.layout(&el, theme, kit);
        let size = (f64::from(ed.base.pixmap.width()), f64::from(ed.base.pixmap.height()));
        self.placed = view.place(self.viewport, size, ed.unit);
        let to = to_surface(self.placed, size);

        let mut p = Painter::new(&mut self.scene, &mut self.base, None);
        p.rect(IRect::new(0, 0, sw, sh), Rgba::BLACK.with_alpha(0.5), 0.0);
        let card_box = theme.box_style(Role::Card, Some("opaque"));
        let radius = theme.box_radius(&card_box, f64::from(self.card.h));
        crate::ui::boxes::paint(&mut p, self.card, &card_box, radius, 1.0, 0.0);
        p.shape_in(self.placed, Paint::Picture { image: ed.base.clone(), alpha: 1.0, radius: 0.0 }, self.viewport);
        let anchor = p.last();
        p.finish();

        ed.settle(kit);
        let clip = self.viewport.intersect(&self.placed);
        let canvas = ed.bounds();
        let pieces = marks::pieces(&mut ed.cache, &ed.doc.shapes, canvas, &ed.base, to, kit);
        let mut p = Painter::new(&mut self.scene, &mut self.marks, None).after(anchor);
        marks::paint(&mut p, &pieces, clip);
        let anchor = p.last();
        p.finish();

        let mut p = Painter::new(&mut self.scene, &mut self.nodes, None).after(anchor);
        editor::chrome(&mut p, ed, to, self.viewport, kit, theme);
        let anchor = p.last();
        p.finish();

        self.toolbar.anchor = anchor;
        self.toolbar.float_room = Some(IRect::new(0, 0, sw, sh));
        let b = self.bar;
        let rect = Rect::new(f64::from(b.x), f64::from(b.y), f64::from(b.right()), f64::from(b.bottom()));
        self.toolbar.draw(&el, rect, None, 1.0, theme, kit, &mut self.scene, now).animating
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_fits_its_viewport_and_never_grows_past_its_pixels() {
        let vp = IRect::new(0, 0, 1000, 500);
        assert_eq!(View::default().place(vp, (2000.0, 500.0), 1.0), IRect::new(0, 125, 1000, 250));
        assert_eq!(View::default().place(vp, (100.0, 50.0), 1.25), IRect::new(460, 230, 80, 40));
    }

    #[test]
    fn zoom_holds_the_point_under_the_pointer() {
        let vp = IRect::new(0, 0, 1000, 500);
        let size = (2000.0, 1000.0);
        let mut v = View::default();
        let at = (300.0, 200.0);
        let before = v.place(vp, size, 1.0);
        let k = f64::from(before.w) / size.0;
        let pic = ((at.0 - f64::from(before.x)) / k, (at.1 - f64::from(before.y)) / k);
        v.zoom_about(vp, size, 1.0, 2.0, at);
        let after = v.place(vp, size, 1.0);
        let k2 = f64::from(after.w) / size.0;
        let back = (f64::from(after.x) + pic.0 * k2, f64::from(after.y) + pic.1 * k2);
        assert!((back.0 - at.0).abs() <= 1.0 && (back.1 - at.1).abs() <= 1.0, "{back:?}");
        v.zoom_about(vp, size, 1.0, 0.1, at);
        assert_eq!(v, View::default());
    }
}
