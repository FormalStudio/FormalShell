//! The one draw path for the screenshot editor's annotations: the model's
//! marks turned into vector nodes through a picture-to-surface transform.
//! The live overlay draws them over the freeze at its scale, zoom and pan;
//! the export draws the same nodes over the picture at its native pixels
//! on the pool. Each shape is one node (a pen trail one per run of
//! samples), kept while it and the transform hold, so a stroke growing
//! damages only its newest run.

use std::collections::HashMap;
use std::sync::Arc;

use fs_system::capture::Region;
use fs_system::capture::annotate::{self as an, HIGHLIGHT_ALPHA, Kind, Mark, Seg, Shape};
use fs_theme::color::Rgba;
use vello_cpu::kurbo::{Affine, BezPath, Rect, Shape as _};
use vello_cpu::peniko::{BlendMode, Compose, Mix};

use crate::paint::{Kit, Painter};
use crate::render::Renderer;
use crate::scene::{Bitmap, Brush, Cast, Fit, Outline, Paint, Scene, Snap, VOp};
use crate::text::TextStyle;
use fs_types::IRect;

/// Samples a pen trail's node carries before the next one starts.
const RUN: usize = 24;

#[derive(Clone)]
pub struct Piece {
    pub bounds: IRect,
    pub ops: Arc<Vec<VOp>>,
}

/// What each piece was built from, so an unchanged one keeps its node.
#[derive(Default)]
pub struct Cache {
    pieces: HashMap<(u64, usize), (Shape, [f64; 6], Piece)>,
    spot: Option<(Vec<Region>, Region, [f64; 6], Piece)>,
}

/// One text box's lines: byte ranges into its text, the line advance and
/// the inset the text sits at, in picture pixels.
pub struct Lines {
    pub ranges: Vec<(usize, usize)>,
    pub advance: f64,
    pub inset: f64,
}

pub fn text_style(kit: &Kit, size: f64, marker: bool) -> TextStyle {
    kit.weight(kit.look.sans, size as f32, if marker { 700.0 } else { 600.0 })
}

/// The inset a text box keeps round its words.
pub fn text_inset(size: f64) -> f64 {
    (size * 0.3).round()
}

/// `text` wrapped to `width` at `style`, a word too long for a line cut
/// between characters.
pub fn wrap(kit: &mut Kit, text: &str, style: TextStyle, width: f64) -> Lines {
    let size = style.size as f64;
    let advance = (size * 1.3).round();
    let inset = text_inset(size);
    let room = (width - inset * 2.0).max(size);
    let fits = |kit: &mut Kit, s: &str| f64::from(kit.shape(s, style).width) <= room + 0.5;
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < text.len() {
        if fits(kit, &text[start..]) {
            ranges.push((start, text.len()));
            break;
        }
        // The longest prefix ending at a space that fits, else the longest
        // that fits at all.
        let mut best_space = None;
        let mut best_char = None;
        for (i, c) in text[start..].char_indices().skip(1) {
            let end = start + i;
            if !fits(kit, &text[start..end]) {
                break;
            }
            best_char = Some(end);
            if c == ' ' {
                best_space = Some(end);
            }
        }
        let end = best_space.or(best_char).unwrap_or_else(|| start + text[start..].chars().next().map_or(1, char::len_utf8));
        ranges.push((start, end));
        start = end;
        while text[start..].starts_with(' ') && best_space.is_some() {
            start += 1;
        }
    }
    if ranges.is_empty() {
        ranges.push((0, 0));
    }
    Lines { ranges, advance, inset }
}

/// A text box's height for its wrapped lines.
pub fn text_height(kit: &mut Kit, s: &Shape) -> f64 {
    let Kind::Text { text } = &s.kind else { return 0.0 };
    let size = s.text_size();
    let lines = wrap(kit, text, text_style(kit, size, false), s.rect().width);
    lines.ranges.len() as f64 * lines.advance + lines.inset * 2.0
}

/// Every shape's nodes in the model's paint order, built through `to`
/// (picture pixels to the node's own coordinates). `canvas` is the box a
/// spotlight dims, in picture pixels.
pub fn pieces(cache: &mut Cache, shapes: &[Shape], canvas: Region, base: &Bitmap, to: Affine, kit: &mut Kit) -> Vec<Piece> {
    let key = to.as_coeffs();
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut piece = |cache: &mut Cache, out: &mut Vec<Piece>, id: u64, i: usize, sub: Shape, kit: &mut Kit| {
        seen.insert((id, i));
        if let Some((s, k, p)) = cache.pieces.get(&(id, i))
            && *s == sub
            && *k == key
        {
            out.push(p.clone());
            return;
        }
        let p = build(&sub, base, to, kit);
        cache.pieces.insert((id, i), (sub, key, p.clone()));
        out.push(p);
    };
    for s in shapes.iter().filter(|s| matches!(s.kind, Kind::Mosaic { .. })) {
        piece(cache, &mut out, s.id, 0, s.clone(), kit);
    }
    let holes: Vec<Region> = shapes.iter().filter(|s| s.kind == Kind::Spotlight).map(Shape::rect).collect();
    if holes.is_empty() {
        cache.spot = None;
    } else {
        let hit = cache.spot.as_ref().filter(|(h, c, k, _)| *h == holes && *c == canvas && *k == key).map(|(.., p)| p.clone());
        let p = hit.unwrap_or_else(|| {
            let mark = an::spotlight(shapes, canvas).expect("a spotlight");
            let p = piece_of(&[mark], canvas, base, to, kit);
            cache.spot = Some((holes, canvas, key, p.clone()));
            p
        });
        out.push(p);
    }
    for s in shapes.iter().filter(|s| !matches!(s.kind, Kind::Mosaic { .. } | Kind::Spotlight)) {
        if s.kind == Kind::Pen && s.points.len() > RUN {
            let mut i = 0;
            let mut at = 0;
            while at + 1 < s.points.len() {
                let end = (at + RUN).min(s.points.len() - 1);
                let sub = Shape { points: s.points[at..=end].to_vec(), ..s.clone() };
                piece(cache, &mut out, s.id, i, sub, kit);
                at = end;
                i += 1;
            }
        } else {
            piece(cache, &mut out, s.id, 0, s.clone(), kit);
        }
    }
    cache.pieces.retain(|k, _| seen.contains(k));
    out
}

fn build(s: &Shape, base: &Bitmap, to: Affine, kit: &mut Kit) -> Piece {
    let marks = an::shape_marks(s);
    piece_of(&marks, s.bounds(), base, to, kit)
}

fn piece_of(marks: &[Mark], within: Region, base: &Bitmap, to: Affine, kit: &mut Kit) -> Piece {
    let k = to.as_coeffs()[0];
    let mut ops = Vec::new();
    for m in marks {
        push(&mut ops, m, base, to, k, kit);
    }
    let r = to.transform_rect_bbox(Rect::new(within.x, within.y, within.right(), within.bottom()));
    let bounds = IRect::new(r.x0.floor() as i32 - 2, r.y0.floor() as i32 - 2, (r.width().ceil() as i32) + 5, (r.height().ceil() as i32) + 5);
    Piece { bounds, ops: Arc::new(ops) }
}

pub fn rgba(c: [u8; 4]) -> Rgba {
    Rgba { r: f32::from(c[0]) / 255.0, g: f32::from(c[1]) / 255.0, b: f32::from(c[2]) / 255.0, a: f32::from(c[3]) / 255.0 }
}

fn path(segs: &[Seg], to: Affine) -> BezPath {
    let mut p = BezPath::new();
    for s in segs {
        match *s {
            Seg::Move(x, y) => p.move_to((x, y)),
            Seg::Line(x, y) => p.line_to((x, y)),
            Seg::Cubic(a, b, c, d, e, f) => p.curve_to((a, b), (c, d), (e, f)),
            Seg::Close => p.close_path(),
        }
    }
    p.apply_affine(to);
    p
}

fn rect_path(r: Region, to: Affine) -> BezPath {
    path(&an::rect_path(r, 0.0), to)
}

fn push(ops: &mut Vec<VOp>, m: &Mark, base: &Bitmap, to: Affine, k: f64, kit: &mut Kit) {
    match m {
        Mark::Fill { path: p, color } => ops.push(VOp::Fill(path(p, to), Brush::Solid(rgba(*color)))),
        Mark::Stroke { path: p, color, width } => ops.push(VOp::Stroke(path(p, to), Brush::Solid(rgba(*color)), width * k)),
        Mark::Highlight { path: p, color, width } => {
            let ink = rgba(*color).with_alpha(HIGHLIGHT_ALPHA as f32);
            ops.push(VOp::Blend(BlendMode::new(Mix::Multiply, Compose::SrcOver)));
            ops.push(VOp::Stroke(path(p, to), Brush::Solid(ink), width * k));
            ops.push(VOp::Pop);
        }
        Mark::Mosaic { rect, block } => {
            let (pw, ph) = (base.pixmap.width() as usize, base.pixmap.height() as usize);
            let b = block.max(1.0) as usize;
            let (x0, y0) = (rect.x.round() as i64, rect.y.round() as i64);
            let (cols, rows, cells) = an::pixelate(base.pixmap.data_as_u8_slice(), pw, ph, (x0, y0, rect.right().round() as i64, rect.bottom().round() as i64), b);
            if cols == 0 || rows == 0 {
                return;
            }
            let (cx, cy) = (x0.max(0) as f64, y0.max(0) as f64);
            let image = Bitmap::from_premultiplied(cols as u16, rows as u16, cells).at(1.0 / (*block * k));
            let at = to * vello_cpu::kurbo::Point::new(cx, cy);
            ops.push(VOp::Clip(rect_path(*rect, to)));
            ops.push(VOp::Image(image, (at.x, at.y), 1.0));
            ops.push(VOp::Pop);
        }
        Mark::Dim { rect, holes, alpha } => {
            ops.push(VOp::Blend(BlendMode::default()));
            ops.push(VOp::Fill(rect_path(*rect, to), Brush::Solid(Rgba::BLACK.with_alpha(*alpha as f32))));
            ops.push(VOp::Blend(BlendMode::new(Mix::Normal, Compose::DestOut)));
            for h in holes {
                ops.push(VOp::Fill(path(&an::ellipse(*h), to), Brush::Solid(Rgba::BLACK)));
            }
            ops.push(VOp::Pop);
            ops.push(VOp::Pop);
        }
        Mark::Text { rect, text, size, color, centred } => {
            let style = text_style(kit, *size, *centred);
            let ink = Brush::Solid(rgba(*color));
            let pad = f64::from(crate::text::PAD);
            if *centred {
                let shaped = kit.shape(text, style);
                let mut ink_box = Rect::ZERO;
                for g in &shaped.glyphs {
                    let b = g.path.bounding_box() + vello_cpu::kurbo::Vec2::new(f64::from(g.x), f64::from(g.y));
                    ink_box = if ink_box.area() == 0.0 { b } else { ink_box.union(b) };
                }
                let (cx, cy) = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
                let shift = (cx - ink_box.center().x, cy - ink_box.center().y);
                for g in &shaped.glyphs {
                    let mut p = (*g.path).clone();
                    p.apply_affine(to * Affine::translate((shift.0 + f64::from(g.x), shift.1 + f64::from(g.y))));
                    ops.push(VOp::Fill(p, ink.clone()));
                }
                return;
            }
            let lines = wrap(kit, text, style, rect.width);
            for (i, (a, b)) in lines.ranges.iter().enumerate() {
                let shaped = kit.shape(&text[*a..*b], style);
                let top = rect.y + lines.inset + i as f64 * lines.advance + (lines.advance - f64::from(shaped.line_height())) / 2.0;
                for g in &shaped.glyphs {
                    let mut p = (*g.path).clone();
                    p.apply_affine(to * Affine::translate((rect.x + lines.inset + f64::from(g.x) - pad, top + f64::from(g.y) - pad)));
                    ops.push(VOp::Fill(p, ink.clone()));
                }
            }
        }
    }
}

/// Every piece painted under `clip`.
pub fn paint(p: &mut Painter, pieces: &[Piece], clip: IRect) {
    for piece in pieces {
        if !piece.ops.is_empty() {
            p.shape_in(piece.bounds, Paint::Vector(piece.ops.clone()), clip);
        }
    }
}

/// The room a window shot's cast takes past the picture on every side.
pub fn shadow_pad(shadow: &[Cast]) -> i32 {
    shadow.iter().map(|c| (c.blur + c.spread.max(0.0) + c.x.abs().max(c.y.abs())).ceil()).fold(0.0, f64::max) as i32
}

/// `crop` grown by the cast's reach, the margin the cast falls on.
pub fn shadow_crop(crop: (i32, i32, i32, i32), shadow: &[Cast]) -> (i32, i32, i32, i32) {
    let p = shadow_pad(shadow);
    (crop.0 - p, crop.1 - p, crop.2 + p, crop.3 + p)
}

/// The picture's box (x0, y0)..(x1, y1) with the pieces over it, at its
/// own pixels, as straight-alpha RGBA. With a `shadow` the box is
/// [`shadow_crop`]'s and the cast lies under the picture in its margin.
/// Runs anywhere; the export runs it on the pool.
pub fn render(base: &Bitmap, crop: (i32, i32, i32, i32), pieces: &[Piece], shadow: &[Cast]) -> (u32, u32, Vec<u8>) {
    let (w, h) = ((crop.2 - crop.0).max(1), (crop.3 - crop.1).max(1));
    let mut scene = Scene::clear(w, h);
    let (bw, bh) = base.size();
    if !shadow.is_empty() {
        let p = f64::from(shadow_pad(shadow));
        let rect = Rect::new(p, p, f64::from(w) - p, f64::from(h) - p);
        let cutout = Fit { outline: Outline::Box { rect, radius: 0.0, border: 0.0 }, snap: Snap::Edges };
        scene.add(IRect::new(0, 0, w, h), Paint::Casts { rect, radius: 0.0, layers: shadow.to_vec(), cutout });
    }
    scene.add(IRect::new(-crop.0, -crop.1, bw, bh), Paint::Image { image: base.clone().at(1.0), alpha: 1.0 });
    for p in pieces {
        scene.add(p.bounds, Paint::Vector(p.ops.clone()));
    }
    let mut r = Renderer::new(w as u16, h as u16);
    r.render(&scene, IRect::new(0, 0, w, h));
    let mut px = r.canvas().data_as_u8_slice().to_vec();
    for c in px.as_chunks_mut::<4>().0 {
        let a = u32::from(c[3]);
        if a > 0 && a < 255 {
            for v in &mut c[..3] {
                *v = ((u32::from(*v) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    (w as u32, h as u32, px)
}

/// The transform the export draws through: picture pixels to the crop's.
pub fn export_to(crop: (i32, i32, i32, i32)) -> Affine {
    Affine::translate((-f64::from(crop.0), -f64::from(crop.1)))
}
