//! The screenshot editor's annotations: shapes in the picture's own pixels,
//! what a point hits, the document with its history, and the description
//! (`mark`) the shell draws for both the live overlay and the export.

mod doc;
mod mark;
mod mosaic;

pub use doc::{Doc, Grip, Pen, Pressed};
pub use mark::{HIGHLIGHT_ALPHA, Mark, SPOTLIGHT_ALPHA, Seg, ellipse, ink_on, marks, rect_path, shape_marks, spotlight};
pub use mosaic::{mosaic_block, pixelate};

use super::{Handle, Region};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Select,
    Rect,
    Ellipse,
    Arrow,
    Line,
    Pen,
    Highlighter,
    Text,
    Marker,
    Mosaic,
    Spotlight,
}

impl Tool {
    pub const ALL: [Tool; 11] = [
        Tool::Select,
        Tool::Rect,
        Tool::Ellipse,
        Tool::Arrow,
        Tool::Line,
        Tool::Pen,
        Tool::Highlighter,
        Tool::Text,
        Tool::Marker,
        Tool::Mosaic,
        Tool::Spotlight,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Tool::Select => "select",
            Tool::Rect => "rect",
            Tool::Ellipse => "ellipse",
            Tool::Arrow => "arrow",
            Tool::Line => "line",
            Tool::Pen => "pen",
            Tool::Highlighter => "highlighter",
            Tool::Text => "text",
            Tool::Marker => "marker",
            Tool::Mosaic => "mosaic",
            Tool::Spotlight => "spotlight",
        }
    }

    pub fn parse(s: &str) -> Option<Tool> {
        Tool::ALL.into_iter().find(|t| t.as_str() == s)
    }

    /// The key that picks it, as the toolbar's tooltip shows it.
    pub fn key(self) -> &'static str {
        match self {
            Tool::Select => "V",
            Tool::Rect => "R",
            Tool::Ellipse => "E",
            Tool::Arrow => "A",
            Tool::Line => "W",
            Tool::Pen => "D",
            Tool::Highlighter => "H",
            Tool::Text => "T",
            Tool::Marker => "B",
            Tool::Mosaic => "G",
            Tool::Spotlight => "Shift+B",
        }
    }
}

/// The variants a tool's popover picks, kept across shapes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Variant {
    pub filled: bool,
    pub rounded: bool,
    pub double: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Rect { filled: bool, rounded: bool },
    Ellipse,
    Arrow { double: bool },
    Line,
    Pen,
    Highlighter,
    Text { text: String },
    Marker { number: u32 },
    Mosaic { block: f64 },
    Spotlight,
}

impl Kind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Kind::Rect { .. } => "rect",
            Kind::Ellipse => "ellipse",
            Kind::Arrow { .. } => "arrow",
            Kind::Line => "line",
            Kind::Pen => "pen",
            Kind::Highlighter => "highlighter",
            Kind::Text { .. } => "text",
            Kind::Marker { .. } => "marker",
            Kind::Mosaic { .. } => "mosaic",
            Kind::Spotlight => "spotlight",
        }
    }

    /// Spanned by two corners and resized by the eight grips.
    fn boxed(&self) -> bool {
        matches!(self, Kind::Rect { .. } | Kind::Ellipse | Kind::Mosaic { .. } | Kind::Spotlight | Kind::Text { .. })
    }
}

/// The three stroke widths, in points before the picture's own scale.
pub const WIDTHS: [f64; 3] = [2.0, 4.0, 8.0];
/// A text box's type size at each width.
pub const TEXT_SIZES: [f64; 3] = [16.0, 22.0, 30.0];

/// One annotation. Every coordinate is a pixel of the picture; `unit` is the
/// picture's pixels per point when it was drawn, so a width or a marker's
/// size reads the same on screen whatever the output's scale.
///
/// `points`: two corners for a boxed kind (a text box's top left and bottom
/// right, its height set by the shell once wrapped), start and end for a
/// line or an arrow, the trail for a pen or highlighter, the centre for a
/// marker.
#[derive(Debug, Clone, PartialEq)]
pub struct Shape {
    pub id: u64,
    pub kind: Kind,
    pub color: [u8; 4],
    pub level: usize,
    pub unit: f64,
    pub points: Vec<(f64, f64)>,
}

impl Shape {
    pub fn stroke(&self) -> f64 {
        WIDTHS[self.level.min(2)] * self.unit
    }

    pub fn highlight_width(&self) -> f64 {
        self.stroke() * 5.0
    }

    pub fn marker_radius(&self) -> f64 {
        (10.0 + WIDTHS[self.level.min(2)] * 1.5) * self.unit
    }

    pub fn text_size(&self) -> f64 {
        TEXT_SIZES[self.level.min(2)] * self.unit
    }

    /// The box two points span, for a boxed kind.
    pub fn rect(&self) -> Region {
        let (a, b) = (self.points[0], *self.points.last().unwrap_or(&self.points[0]));
        super::span(a.0, a.1, b.0, b.1)
    }

    /// Everything it paints, ink included.
    pub fn bounds(&self) -> Region {
        let pad = match self.kind {
            Kind::Highlighter => self.highlight_width() / 2.0,
            Kind::Arrow { .. } => mark::head(self).0,
            Kind::Marker { .. } => self.marker_radius(),
            _ => self.stroke() / 2.0,
        };
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for &(x, y) in &self.points {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        Region::new(x0 - pad, y0 - pad, x1 - x0 + 2.0 * pad, y1 - y0 + 2.0 * pad)
    }

    /// Whether (x, y) lands on it, `slop` pixels of grace past its ink.
    pub fn hit(&self, x: f64, y: f64, slop: f64) -> bool {
        let reach = self.stroke() / 2.0 + slop;
        match &self.kind {
            Kind::Rect { filled: true, .. } | Kind::Mosaic { .. } | Kind::Spotlight | Kind::Text { .. } => {
                let r = self.rect();
                Region::new(r.x - reach, r.y - reach, r.width + 2.0 * reach, r.height + 2.0 * reach).contains(x, y)
            }
            Kind::Rect { .. } => {
                let r = self.rect();
                let outside = Region::new(r.x - reach, r.y - reach, r.width + 2.0 * reach, r.height + 2.0 * reach);
                let inside = Region::new(r.x + reach, r.y + reach, r.width - 2.0 * reach, r.height - 2.0 * reach);
                outside.contains(x, y) && !(inside.width > 0.0 && inside.height > 0.0 && inside.contains(x, y))
            }
            Kind::Ellipse => {
                let r = self.rect();
                let (rx, ry) = (r.width / 2.0, r.height / 2.0);
                if rx < 1.0 || ry < 1.0 {
                    return r.contains(x, y);
                }
                let (dx, dy) = ((x - r.x - rx) / rx, (y - r.y - ry) / ry);
                ((dx * dx + dy * dy).sqrt() - 1.0).abs() * rx.min(ry) <= reach
            }
            Kind::Marker { .. } => {
                let (cx, cy) = self.points[0];
                ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() <= self.marker_radius() + slop
            }
            Kind::Highlighter => trail_distance(&self.points, x, y) <= self.highlight_width() / 2.0 + slop,
            Kind::Arrow { .. } => trail_distance(&self.points, x, y) <= reach.max(mark::head(self).1),
            Kind::Line | Kind::Pen => trail_distance(&self.points, x, y) <= reach,
        }
    }

    /// The grips a selected shape offers, each with its centre.
    pub fn grips(&self) -> Vec<(Grip, (f64, f64))> {
        match self.kind {
            Kind::Text { .. } => {
                let r = self.rect();
                [Handle::West, Handle::East].into_iter().map(|h| (Grip::Box(h), h.anchor(&r))).collect()
            }
            _ if self.kind.boxed() => {
                let r = self.rect();
                Handle::GRIPS.into_iter().map(|h| (Grip::Box(h), h.anchor(&r))).collect()
            }
            Kind::Arrow { .. } | Kind::Line => vec![(Grip::Start, self.points[0]), (Grip::End, self.points[1])],
            _ => Vec::new(),
        }
    }

    pub fn translate(&mut self, dx: f64, dy: f64) {
        for p in &mut self.points {
            p.0 += dx;
            p.1 += dy;
        }
    }
}

fn segment_distance(a: (f64, f64), b: (f64, f64), x: f64, y: f64) -> f64 {
    let (vx, vy) = (b.0 - a.0, b.1 - a.1);
    let len2 = vx * vx + vy * vy;
    let t = if len2 == 0.0 { 0.0 } else { (((x - a.0) * vx + (y - a.1) * vy) / len2).clamp(0.0, 1.0) };
    let (px, py) = (a.0 + t * vx, a.1 + t * vy);
    ((x - px).powi(2) + (y - py).powi(2)).sqrt()
}

fn trail_distance(points: &[(f64, f64)], x: f64, y: f64) -> f64 {
    match points {
        [] => f64::MAX,
        [p] => ((x - p.0).powi(2) + (y - p.1).powi(2)).sqrt(),
        _ => points.windows(2).map(|w| segment_distance(w[0], w[1], x, y)).fold(f64::MAX, f64::min),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(kind: Kind, points: &[(f64, f64)]) -> Shape {
        Shape { id: 1, kind, color: [255, 0, 0, 255], level: 1, unit: 1.0, points: points.to_vec() }
    }

    #[test]
    fn an_outlined_rect_is_hit_on_its_border_and_not_its_middle() {
        let s = shape(Kind::Rect { filled: false, rounded: false }, &[(10.0, 10.0), (110.0, 60.0)]);
        assert!(s.hit(10.0, 30.0, 3.0));
        assert!(s.hit(60.0, 61.0, 3.0));
        assert!(!s.hit(60.0, 35.0, 3.0));
        assert!(!s.hit(200.0, 35.0, 3.0));
    }

    #[test]
    fn a_filled_rect_is_hit_anywhere_inside() {
        let s = shape(Kind::Rect { filled: true, rounded: false }, &[(10.0, 10.0), (110.0, 60.0)]);
        assert!(s.hit(60.0, 35.0, 3.0));
    }

    #[test]
    fn an_ellipse_is_hit_on_its_ring() {
        let s = shape(Kind::Ellipse, &[(0.0, 0.0), (100.0, 50.0)]);
        assert!(s.hit(50.0, 0.0, 3.0));
        assert!(s.hit(100.0, 25.0, 3.0));
        assert!(!s.hit(50.0, 25.0, 3.0));
        assert!(!s.hit(2.0, 2.0, 3.0));
    }

    #[test]
    fn a_pen_trail_is_hit_along_its_segments() {
        let s = shape(Kind::Pen, &[(0.0, 0.0), (50.0, 0.0), (50.0, 50.0)]);
        assert!(s.hit(25.0, 1.0, 2.0));
        assert!(s.hit(51.0, 30.0, 2.0));
        assert!(!s.hit(25.0, 25.0, 2.0));
    }

    #[test]
    fn a_marker_is_hit_inside_its_disc() {
        let s = shape(Kind::Marker { number: 1 }, &[(40.0, 40.0)]);
        let r = s.marker_radius();
        assert!(s.hit(40.0 + r - 1.0, 40.0, 0.0));
        assert!(!s.hit(40.0 + r + 2.0, 40.0, 0.0));
    }

    #[test]
    fn grips_follow_the_kind() {
        assert_eq!(shape(Kind::Ellipse, &[(0.0, 0.0), (10.0, 10.0)]).grips().len(), 8);
        assert_eq!(shape(Kind::Line, &[(0.0, 0.0), (10.0, 10.0)]).grips().len(), 2);
        assert_eq!(shape(Kind::Text { text: String::new() }, &[(0.0, 0.0), (10.0, 10.0)]).grips().len(), 2);
        assert!(shape(Kind::Pen, &[(0.0, 0.0), (10.0, 10.0)]).grips().is_empty());
    }

    #[test]
    fn tools_round_trip_their_names() {
        for t in Tool::ALL {
            assert_eq!(Tool::parse(t.as_str()), Some(t));
        }
    }
}
