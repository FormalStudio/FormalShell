//! The flat readings beside the model: a stick's position in its circle
//! and the touchpad's fingers.

use fs_theme::palette::ColorRole;
use vello_cpu::kurbo::{Affine, BezPath, Circle, Point, Rect, RoundedRect, Shape};

use crate::scene::{Paint, Scene};
use crate::ui::{Cx, Widget};

/// A stick's travel: its circle with a cross through it and a dot where it
/// sits, `primary` while clicked.
#[derive(Clone, Debug, PartialEq)]
pub struct Stick {
    /// x right, y down, each -1..1.
    pub at: [f32; 2],
    pub pressed: bool,
    pub size: f64,
}

impl Widget for Stick {
    fn measure(&self, _cx: &mut Cx, _avail: f64) -> (f64, f64) {
        (self.size, self.size)
    }

    fn paint(&self, cx: &mut Cx, inner: Rect, path: &str) {
        let t = cx.theme;
        let line = cx.a(t.colors.get(ColorRole::Border));
        let ink = cx.a(t.colors.get(if self.pressed { ColorRole::Primary } else { ColorRole::Foreground }));
        let width = t.border_width;
        let c = inner.center();
        let radius = inner.width().min(inner.height()) / 2.0 - width;
        let dot = (radius * 0.12).max(width * 3.0);
        let reach = radius - dot;
        let mut cross = BezPath::new();
        cross.move_to((c.x - radius, c.y));
        cross.line_to((c.x + radius, c.y));
        cross.move_to((c.x, c.y - radius));
        cross.line_to((c.x, c.y + radius));
        let at = Point::new(c.x + self.at[0] as f64 * reach, c.y + self.at[1] as f64 * reach);
        let ring = Circle::new(c, radius).to_path(0.1);
        let cover = Scene::cover(inner, Affine::IDENTITY, 1.0);
        let mut p = cx.painter(path);
        p.shape(cover, Paint::Shape { fill: None, strokes: vec![(ring, line, width), (cross, line.with_alpha(line.a * 0.6), width)] });
        p.shape(cover, Paint::Shape { fill: Some((Circle::new(at, dot).to_path(0.1), ink)), strokes: Vec::new() });
        let last = p.last();
        p.finish();
        cx.done(last);
    }
}

/// The touchpad's outline at its own proportions, a ring per finger on it,
/// tinted `primary` while clicked.
#[derive(Clone, Debug, PartialEq)]
pub struct Touchpad {
    pub touches: [Option<[f32; 2]>; 2],
    pub pressed: bool,
    pub height: f64,
}

/// hid-playstation's touchpad: 1920 by 1070.
const ASPECT: f64 = 1920.0 / 1070.0;

impl Widget for Touchpad {
    fn measure(&self, _cx: &mut Cx, avail: f64) -> (f64, f64) {
        let h = self.height.min(avail / ASPECT);
        (h * ASPECT, h)
    }

    fn paint(&self, cx: &mut Cx, inner: Rect, path: &str) {
        let t = cx.theme;
        let line = cx.a(t.colors.get(ColorRole::Border));
        let primary = cx.a(t.colors.get(ColorRole::Primary));
        let ink = cx.a(t.colors.get(ColorRole::Foreground));
        let width = t.border_width;
        let pad = inner.inset(-width / 2.0);
        let outline = RoundedRect::from_rect(pad, t.radii.md).to_path(0.1);
        let fill = self.pressed.then(|| (outline.clone(), primary.with_alpha(primary.a * 0.25)));
        let finger = (pad.height() * 0.09).max(width * 4.0);
        let mut rings = BezPath::new();
        for touch in self.touches.iter().flatten() {
            let at = Point::new(pad.x0 + touch[0] as f64 * pad.width(), pad.y0 + touch[1] as f64 * pad.height());
            rings.extend(Circle::new(at, finger).path_elements(0.1));
        }
        let cover = Scene::cover(inner, Affine::IDENTITY, 1.0);
        let mut p = cx.painter(path);
        p.shape(cover, Paint::Shape { fill, strokes: vec![(outline, if self.pressed { primary } else { line }, width), (rings, ink, width * 2.0)] });
        let last = p.last();
        p.finish();
        cx.done(last);
    }
}
