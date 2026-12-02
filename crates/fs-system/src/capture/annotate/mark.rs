use super::{Kind, Shape};
use crate::capture::Region;

/// A path segment, absolute, in picture pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Seg {
    Move(f64, f64),
    Line(f64, f64),
    Cubic(f64, f64, f64, f64, f64, f64),
    Close,
}

/// What a shape paints, for any rasteriser: the overlay and the export
/// draw the same list.
#[derive(Debug, Clone, PartialEq)]
pub enum Mark {
    Fill { path: Vec<Seg>, color: [u8; 4] },
    /// Round caps and joins.
    Stroke { path: Vec<Seg>, color: [u8; 4], width: f64 },
    /// Multiplied over what is under it, at `HIGHLIGHT_ALPHA`.
    Highlight { path: Vec<Seg>, color: [u8; 4], width: f64 },
    /// The base picture in `rect` averaged over `block` square cells,
    /// counted from the box's own corner, opaque.
    Mosaic { rect: Region, block: f64 },
    /// `rect` darkened by black at `alpha`, but for the ellipses each hole
    /// spans.
    Dim { rect: Region, holes: Vec<Region>, alpha: f64 },
    /// Wrapped to `rect`'s width, or one line centred on it.
    Text { rect: Region, text: String, size: f64, color: [u8; 4], centred: bool },
}

pub const HIGHLIGHT_ALPHA: f64 = 0.4;
pub const SPOTLIGHT_ALPHA: f64 = 0.6;

/// Everything on the picture in paint order: the mosaics over the base,
/// one dim for every spotlight, then the rest as drawn.
pub fn marks(shapes: &[Shape], canvas: Region) -> Vec<Mark> {
    let mosaics = shapes.iter().filter(|s| matches!(s.kind, Kind::Mosaic { .. }));
    let rest = shapes.iter().filter(|s| !matches!(s.kind, Kind::Mosaic { .. }));
    let mut out: Vec<Mark> = mosaics.flat_map(shape_marks).collect();
    out.extend(spotlight(shapes, canvas));
    out.extend(rest.flat_map(shape_marks));
    out
}

/// The one dim every spotlight on the picture cuts a hole in.
pub fn spotlight(shapes: &[Shape], canvas: Region) -> Option<Mark> {
    let holes: Vec<Region> = shapes.iter().filter(|s| s.kind == Kind::Spotlight).map(|s| s.rect()).collect();
    (!holes.is_empty()).then_some(Mark::Dim { rect: canvas, holes, alpha: SPOTLIGHT_ALPHA })
}

/// One shape's marks; a spotlight paints through `spotlight` instead.
pub fn shape_marks(s: &Shape) -> Vec<Mark> {
    let color = s.color;
    let width = s.stroke();
    match &s.kind {
        Kind::Rect { filled, rounded } => {
            let r = s.rect();
            let radius = if *rounded { (4.0 * s.unit + 2.0 * width).min(r.width.min(r.height) / 2.0) } else { 0.0 };
            let path = rect_path(r, radius);
            vec![if *filled { Mark::Fill { path, color } } else { Mark::Stroke { path, color, width } }]
        }
        Kind::Ellipse => vec![Mark::Stroke { path: ellipse(s.rect()), color, width }],
        Kind::Line => vec![Mark::Stroke { path: vec![Seg::Move(s.points[0].0, s.points[0].1), Seg::Line(s.points[1].0, s.points[1].1)], color, width }],
        Kind::Arrow { double } => arrow(s, *double),
        Kind::Pen => trail(&s.points, color, width, false),
        Kind::Highlighter => trail(&s.points, color, s.highlight_width(), true),
        Kind::Marker { number } => {
            let (cx, cy) = s.points[0];
            let r = s.marker_radius();
            let disc = Region::new(cx - r, cy - r, 2.0 * r, 2.0 * r);
            vec![
                Mark::Fill { path: ellipse(disc), color },
                Mark::Text { rect: disc, text: number.to_string(), size: r * 1.15, color: ink_on(color), centred: true },
            ]
        }
        Kind::Text { text } => vec![Mark::Text { rect: s.rect(), text: text.clone(), size: s.text_size(), color, centred: false }],
        Kind::Mosaic { block } => vec![Mark::Mosaic { rect: s.rect(), block: *block }],
        Kind::Spotlight => Vec::new(),
    }
}

/// Black on a light colour, white on the rest.
pub fn ink_on(c: [u8; 4]) -> [u8; 4] {
    let l = 0.2126 * c[0] as f64 + 0.7152 * c[1] as f64 + 0.0722 * c[2] as f64;
    if l > 160.0 { [0, 0, 0, 255] } else { [255, 255, 255, 255] }
}

/// An arrow's head: its length along the shaft and its half width. Four
/// stroke widths and a floor that keeps a thin arrow's head readable, cut
/// down on a short arrow so the heads never meet.
pub(super) fn head(s: &Shape) -> (f64, f64) {
    let (a, b) = (s.points[0], s.points[1]);
    let len = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
    let heads = if matches!(s.kind, Kind::Arrow { double: true }) { 2.5 } else { 1.5 };
    let l = (4.0 * s.stroke() + 12.0 * s.unit).min(len / heads);
    (l, l * HEAD_SPREAD)
}

/// A head's half width over its length.
const HEAD_SPREAD: f64 = 0.55;
/// Where the head's back edge meets the shaft, as a share of its length.
const HEAD_NOTCH: f64 = 0.85;
/// Where the shaft stops, as a share of the head's length back from the
/// tip: its round cap stays inside the head however wide the stroke.
const SHAFT_END: f64 = 0.6;

fn arrow(s: &Shape, double: bool) -> Vec<Mark> {
    let (a, b) = (s.points[0], s.points[1]);
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-6 {
        return Vec::new();
    }
    let (ux, uy) = (dx / len, dy / len);
    let (l, hw) = head(s);
    let tip = |t: (f64, f64), sign: f64| {
        let (ux, uy) = (ux * sign, uy * sign);
        let base = (t.0 - ux * l, t.1 - uy * l);
        let notch = (t.0 - ux * l * HEAD_NOTCH, t.1 - uy * l * HEAD_NOTCH);
        vec![
            Seg::Move(t.0, t.1),
            Seg::Line(base.0 - uy * hw, base.1 + ux * hw),
            Seg::Line(notch.0, notch.1),
            Seg::Line(base.0 + uy * hw, base.1 - ux * hw),
            Seg::Close,
        ]
    };
    let inset = l * SHAFT_END;
    let start = if double { (a.0 + ux * inset, a.1 + uy * inset) } else { a };
    let end = (b.0 - ux * inset, b.1 - uy * inset);
    let color = s.color;
    let mut out = vec![Mark::Stroke { path: vec![Seg::Move(start.0, start.1), Seg::Line(end.0, end.1)], color, width: s.stroke() }];
    out.push(Mark::Fill { path: tip(b, 1.0), color });
    if double {
        out.push(Mark::Fill { path: tip(a, -1.0), color });
    }
    out
}

/// A pointer's trail, smoothed through the midpoints between samples; a
/// lone sample is a dot, a stub too short to see whose round caps meet.
fn trail(points: &[(f64, f64)], color: [u8; 4], width: f64, highlight: bool) -> Vec<Mark> {
    let mut path = vec![Seg::Move(points[0].0, points[0].1)];
    if points.len() == 1 {
        path.push(Seg::Line(points[0].0 + 0.01, points[0].1));
        return vec![if highlight { Mark::Highlight { path, color, width } } else { Mark::Stroke { path, color, width } }];
    }
    let mut at = points[0];
    for w in points[1..].windows(2) {
        let (c, n) = (w[0], w[1]);
        let mid = ((c.0 + n.0) / 2.0, (c.1 + n.1) / 2.0);
        path.push(Seg::Cubic(at.0 + (c.0 - at.0) * 2.0 / 3.0, at.1 + (c.1 - at.1) * 2.0 / 3.0, mid.0 + (c.0 - mid.0) * 2.0 / 3.0, mid.1 + (c.1 - mid.1) * 2.0 / 3.0, mid.0, mid.1));
        at = mid;
    }
    let last = points[points.len() - 1];
    path.push(Seg::Line(last.0, last.1));
    vec![if highlight { Mark::Highlight { path, color, width } } else { Mark::Stroke { path, color, width } }]
}

pub fn rect_path(r: Region, radius: f64) -> Vec<Seg> {
    let (x0, y0, x1, y1) = (r.x, r.y, r.right(), r.bottom());
    if radius <= 0.0 {
        return vec![Seg::Move(x0, y0), Seg::Line(x1, y0), Seg::Line(x1, y1), Seg::Line(x0, y1), Seg::Close];
    }
    let k = radius * (1.0 - KAPPA);
    vec![
        Seg::Move(x0 + radius, y0),
        Seg::Line(x1 - radius, y0),
        Seg::Cubic(x1 - k, y0, x1, y0 + k, x1, y0 + radius),
        Seg::Line(x1, y1 - radius),
        Seg::Cubic(x1, y1 - k, x1 - k, y1, x1 - radius, y1),
        Seg::Line(x0 + radius, y1),
        Seg::Cubic(x0 + k, y1, x0, y1 - k, x0, y1 - radius),
        Seg::Line(x0, y0 + radius),
        Seg::Cubic(x0, y0 + k, x0 + k, y0, x0 + radius, y0),
        Seg::Close,
    ]
}

const KAPPA: f64 = 0.552_284_749_830_793_6;

pub fn ellipse(r: Region) -> Vec<Seg> {
    let (rx, ry) = (r.width / 2.0, r.height / 2.0);
    let (cx, cy) = (r.x + rx, r.y + ry);
    let (kx, ky) = (rx * KAPPA, ry * KAPPA);
    vec![
        Seg::Move(cx + rx, cy),
        Seg::Cubic(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry),
        Seg::Cubic(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy),
        Seg::Cubic(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry),
        Seg::Cubic(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy),
        Seg::Close,
    ]
}

#[cfg(test)]
mod tests {
    use super::super::Shape;
    use super::*;

    fn shape(kind: Kind, points: &[(f64, f64)]) -> Shape {
        Shape { id: 1, kind, color: [255, 0, 0, 255], level: 1, unit: 1.0, points: points.to_vec() }
    }

    #[test]
    fn mosaics_go_under_the_dim_and_the_dim_under_the_rest() {
        let shapes = [
            shape(Kind::Line, &[(0.0, 0.0), (50.0, 0.0)]),
            shape(Kind::Spotlight, &[(10.0, 10.0), (40.0, 40.0)]),
            shape(Kind::Mosaic { block: 8.0 }, &[(0.0, 0.0), (40.0, 40.0)]),
            shape(Kind::Spotlight, &[(60.0, 10.0), (90.0, 40.0)]),
        ];
        let m = marks(&shapes, Region::new(0.0, 0.0, 100.0, 100.0));
        assert!(matches!(m[0], Mark::Mosaic { .. }));
        assert!(matches!(&m[1], Mark::Dim { holes, .. } if holes.len() == 2));
        assert!(matches!(m[2], Mark::Stroke { .. }));
        assert_eq!(m.len(), 3);
    }

    #[test]
    fn an_arrow_head_ends_on_the_tip_and_a_double_has_two() {
        let one = shape(Kind::Arrow { double: false }, &[(0.0, 0.0), (200.0, 0.0)]);
        let m = shape_marks(&one);
        assert_eq!(m.len(), 2);
        let Mark::Fill { path, .. } = &m[1] else { panic!() };
        assert_eq!(path[0], Seg::Move(200.0, 0.0));
        let two = shape(Kind::Arrow { double: true }, &[(0.0, 0.0), (200.0, 0.0)]);
        assert_eq!(shape_marks(&two).len(), 3);
    }

    #[test]
    fn an_arrow_head_is_four_strokes_long_or_more_and_hides_the_shaft_end() {
        for level in 0..3 {
            let mut s = shape(Kind::Arrow { double: false }, &[(0.0, 0.0), (400.0, 0.0)]);
            s.level = level;
            let w = s.stroke();
            let m = shape_marks(&s);
            let Mark::Fill { path, .. } = &m[1] else { panic!() };
            let Seg::Line(bx, by) = path[1] else { panic!() };
            let (l, hw) = (400.0 - bx, by.abs());
            assert!(l >= 4.0 * w && l >= 16.0, "level {level}: a head {l} long on a {w} stroke");
            assert!(hw * 2.0 >= 2.0 * w, "level {level}: a head {hw} half wide on a {w} stroke");
            let Mark::Stroke { path, .. } = &m[0] else { panic!() };
            let Seg::Line(ex, _) = path[1] else { panic!() };
            // The shaft's round cap reaches half a stroke past its end.
            assert!(400.0 - ex - w / 2.0 > 0.0 && 400.0 - ex <= l, "level {level}: the shaft pokes past the head");
            assert!(hw * (400.0 - ex - w / 2.0) / l >= w / 2.0, "level {level}: the shaft is wider than the head where it ends");
        }
    }

    #[test]
    fn a_marker_carries_its_number_in_ink_that_reads_on_it() {
        let mut m = shape(Kind::Marker { number: 7 }, &[(20.0, 20.0)]);
        m.color = [249, 196, 64, 255];
        let out = shape_marks(&m);
        assert!(matches!(&out[1], Mark::Text { text, color: [0, 0, 0, 255], centred: true, .. } if text == "7"));
    }
}
