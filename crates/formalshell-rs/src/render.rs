//! Rasterises dirty rects of the scene into one persistent premultiplied
//! RGBA canvas. Only nodes crossing a rect are encoded, and only that rect is
//! rasterised; the rest of the canvas keeps what it last held. The canvas
//! is a vello_cpu pixmap, or a texture vello_hybrid draws into on the GPU
//! path (`gpu.rs`); one walk over the scene drives either through [`Raster`].

use std::collections::HashMap;
use std::sync::Arc;

use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::kurbo::{Affine, BezPath, Cap, Join, Point, Rect, RoundedRect, Shape, Stroke, Vec2};
use vello_cpu::peniko::{BlendMode, Compose, Fill, Gradient, ImageSampler, Mix};
use vello_cpu::{Pixmap, RenderContext, Resources};

use crate::scene::{Bitmap, Brush, Drawn, Fade, Fit, LitLine, Outline, Paint, RimInk, Scene, Snap, VOp};
use fs_types::IRect;
use crate::paint::shoulders::{self, Walls};
use crate::text::{ColorGlyph, Coverage, ShapedText};
use fs_theme::color::Rgba;

/// What the scene walk draws with: vello_cpu's context, or a GPU tile's
/// vello_hybrid scene. Both take the same kurbo paths and peniko paints;
/// only their picture types differ, so a picture goes in as a pixmap.
pub trait Raster {
    fn set_transform(&mut self, t: Affine);
    fn set_color(&mut self, c: AlphaColor<Srgb>);
    fn set_gradient(&mut self, g: Gradient);
    fn set_image(&mut self, pixmap: Arc<Pixmap>, sampler: ImageSampler);
    fn set_paint_transform(&mut self, t: Affine);
    fn reset_paint_transform(&mut self);
    fn set_stroke(&mut self, s: Stroke);
    fn set_fill_rule(&mut self, f: Fill);
    fn fill_path(&mut self, p: &BezPath);
    fn fill_rect(&mut self, r: &Rect);
    fn stroke_path(&mut self, p: &BezPath);
    fn fill_blurred_rounded_rect(&mut self, r: &Rect, radius: f32, std_dev: f32);
    fn push_clip_layer(&mut self, p: &BezPath);
    /// A clip that cuts the geometry drawn under it, so no paint is worked
    /// out past it, rather than a layer composited through it.
    fn push_clip_path(&mut self, p: &BezPath);
    fn pop_clip(&mut self);
    fn push_group(&mut self);
    fn push_blend_layer(&mut self, b: BlendMode);
    fn push_blur_layer(&mut self, radius: f32);
    fn pop_layer(&mut self);
}

impl Raster for RenderContext {
    fn set_transform(&mut self, t: Affine) {
        RenderContext::set_transform(self, t);
    }

    fn set_color(&mut self, c: AlphaColor<Srgb>) {
        self.set_paint(c);
    }

    fn set_gradient(&mut self, g: Gradient) {
        self.set_paint(g);
    }

    fn set_image(&mut self, pixmap: Arc<Pixmap>, sampler: ImageSampler) {
        self.set_paint(vello_cpu::Image { image: vello_cpu::ImageSource::Pixmap(pixmap), sampler });
    }

    fn set_paint_transform(&mut self, t: Affine) {
        RenderContext::set_paint_transform(self, t);
    }

    fn reset_paint_transform(&mut self) {
        RenderContext::reset_paint_transform(self);
    }

    fn set_stroke(&mut self, s: Stroke) {
        RenderContext::set_stroke(self, s);
    }

    fn set_fill_rule(&mut self, f: Fill) {
        RenderContext::set_fill_rule(self, f);
    }

    fn fill_path(&mut self, p: &BezPath) {
        RenderContext::fill_path(self, p);
    }

    fn fill_rect(&mut self, r: &Rect) {
        RenderContext::fill_rect(self, r);
    }

    fn stroke_path(&mut self, p: &BezPath) {
        RenderContext::stroke_path(self, p);
    }

    fn fill_blurred_rounded_rect(&mut self, r: &Rect, radius: f32, std_dev: f32) {
        RenderContext::fill_blurred_rounded_rect(self, r, radius, std_dev, false);
    }

    fn push_clip_layer(&mut self, p: &BezPath) {
        RenderContext::push_clip_layer(self, p);
    }

    fn push_clip_path(&mut self, p: &BezPath) {
        RenderContext::push_clip_path(self, p);
    }

    fn pop_clip(&mut self) {
        RenderContext::pop_clip(self);
    }

    fn push_group(&mut self) {
        self.push_layer(None, None, None, None, None);
    }

    fn push_blend_layer(&mut self, b: BlendMode) {
        self.push_layer(None, Some(b), None, None, None);
    }

    fn push_blur_layer(&mut self, radius: f32) {
        let f = vello_cpu::filter_effects::Filter::from_function(vello_cpu::filter_effects::FilterFunction::Blur { radius });
        self.push_filter_layer(f);
    }

    fn pop_layer(&mut self) {
        RenderContext::pop_layer(self);
    }
}

enum Target {
    /// `tile` is what each draw renders into before its rows are copied to
    /// the canvas, kept between draws: one made per draw cost its pages
    /// faulted in, zeroed and unmapped again on every frame.
    Cpu { ctx: Box<RenderContext>, canvas: Pixmap, tile: Pixmap },
    Gpu(crate::gpu::Canvas),
}

pub struct Renderer {
    /// `size` times `scale`, rounded: the scene stays in logical pixels and
    /// only the canvas is in the output's own.
    target: Target,
    caches: Caches,
    size: (u16, u16),
    scale: f64,
}

/// What both targets draw from: pictures made once and reused.
struct Caches {
    resources: Resources,
    /// The canvas's scale, for the walk.
    scale: f64,
    /// Glyph coverage tinted for an ink, by the coverage's address; the
    /// entry holds the coverage so the address is never reused under it.
    inked: HashMap<(usize, [u8; 3]), (Arc<Coverage>, Arc<Pixmap>)>,
    /// [`coverage_lift`]'s curve by the ink's luma in 256ths: an ink
    /// tweening between two colours is a new ink every frame, and each
    /// curve is 256 `powf`s.
    lifts: HashMap<u8, [u8; 256]>,
    /// Glyph outlines rasterised at `scale`, by the outline's address, the
    /// scale and the origin's quarter pixel across.
    scaled: HashMap<(usize, u64, u8), (Arc<BezPath>, Option<Arc<Coverage>>)>,
    /// Colour glyphs made at the canvas's pixel size, by source and size.
    colors: HashMap<(usize, u32), (Arc<ColorGlyph>, Option<(Bitmap, i32, i32)>)>,
    /// A line's glow drawn once into a pixmap of its own (a band's ink
    /// shadow is 9 taps of every glyph's outline per layer), by the glyphs,
    /// the glow, the scale and where the node's origin falls inside a
    /// canvas pixel; the entry holds the line so its glyphs' addresses are
    /// never reused under it. A scrolling marquee only moves it.
    glows: HashMap<GlowKey, (ShapedText, Arc<Pixmap>)>,
    #[cfg(test)]
    no_glow_cache: bool,
    #[cfg(test)]
    no_cast_cache: bool,
    #[cfg(test)]
    no_cast_clip: bool,
    /// Every cast's pixmap worked out whole, for a test to compare.
    #[cfg(test)]
    no_cast_stretch: bool,
}

/// The glyphs' outline addresses and places, the glow's colour, offset and
/// blur, the scale, and the origin's eighth of a canvas pixel down and across.
type GlowKey = (u64, [u8; 4], [u32; 3], u64, (u8, u8));

/// Glows are a few lines' worth on a strip; a crossfade's every alpha
/// step is its own entry, so the table is cleared rather than kept.
const GLOWS_LIMIT: usize = 64;

/// A blurred rect's size, radius and deviation, its full-strength ink and
/// the canvas's scale.
type BlurKey = (u64, u64, u32, u32, [u8; 4], u64);

/// An unfolding card makes one entry a frame.
const BLURS_BYTES: usize = 8 << 20;

/// A cast's blurred rect drawn once into a pixmap of its own (a
/// notification's five wide blurs were most of a stack's frame), by
/// `BlurKey`. Every surface on the thread shares them: a card's look is
/// drawn on four surfaces, all made again each time it opens.
#[derive(Default)]
struct Blurs {
    made: HashMap<BlurKey, Arc<Pixmap>>,
    bytes: usize,
}

thread_local! {
    static BLURS: std::cell::RefCell<Blurs> = std::cell::RefCell::default();
}

fn kept_blur(key: &BlurKey) -> Option<Arc<Pixmap>> {
    BLURS.with_borrow(|b| b.made.get(key).cloned())
}

fn keep_blur(key: BlurKey, pixmap: Pixmap) -> Arc<Pixmap> {
    let bytes = usize::from(pixmap.width()) * usize::from(pixmap.height()) * 4;
    let pixmap = Arc::new(pixmap);
    BLURS.with_borrow_mut(|b| {
        if b.bytes + bytes > BLURS_BYTES {
            b.made.clear();
            b.bytes = 0;
        }
        b.made.insert(key, pixmap.clone());
        b.bytes += bytes;
    });
    pixmap
}

/// The pixels a cast's pixmap spends on its deviation. The blur has no
/// detail finer than its deviation, so sampling it up from pixels a third
/// of one apart lands within two steps of the blur worked out in place, at
/// a twentieth of the pixels or fewer for a toast's casts.
const BLUR_SAMPLES: f64 = 3.0;

const INKED_LIMIT: usize = 8192;
/// An emoji at 20 px is 1.6 KB, so a full table stays under a megabyte.
const COLORS_LIMIT: usize = 512;

/// A logical length at `scale`, rounded half away from zero the way
/// wp_fractional_scale_v1 asks a buffer to be.
/// How far past the canvas pixels its logical bounds touch a node can draw
/// at a fractional scale: an outline's edges round to whole pixels and a
/// picture goes on one pixel to a pixel from a rounded corner (`fits`,
/// `one_to_one`), each up to a pixel out.
const REACH: i32 = 1;

pub fn scaled(n: i32, scale: f64) -> i32 {
    if scale == 1.0 { n } else { (f64::from(n) * scale).round() as i32 }
}

impl Renderer {
    pub fn new(width: u16, height: u16) -> Self {
        Self::with_target(Target::Cpu { ctx: Box::new(RenderContext::new(1, 1)), canvas: Pixmap::new(width, height), tile: Pixmap::new(1, 1) }, width, height)
    }

    /// A renderer drawing into a GPU canvas; None once the device is gone.
    pub fn gpu(width: u16, height: u16) -> Option<Self> {
        let canvas = crate::gpu::Canvas::new(u32::from(width), u32::from(height))?;
        Some(Self::with_target(Target::Gpu(canvas), width, height))
    }

    fn with_target(target: Target, width: u16, height: u16) -> Self {
        Self {
            target,
            caches: Caches {
                resources: Resources::new(),
                scale: 1.0,
                inked: HashMap::new(),
                lifts: HashMap::new(),
                scaled: HashMap::new(),
                colors: HashMap::new(),
                glows: HashMap::new(),
                #[cfg(test)]
                no_glow_cache: false,
                #[cfg(test)]
                no_cast_cache: false,
                #[cfg(test)]
                no_cast_clip: false,
                #[cfg(test)]
                no_cast_stretch: false,
            },
            size: (width, height),
            scale: 1.0,
        }
    }

    pub fn is_gpu(&self) -> bool {
        matches!(self.target, Target::Gpu(_))
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        self.size = (width, height);
        let (w, h) = (scaled(i32::from(width), self.scale), scaled(i32::from(height), self.scale));
        let (w, h) = (w.clamp(1, i32::from(u16::MAX)) as u16, h.clamp(1, i32::from(u16::MAX)) as u16);
        match &mut self.target {
            Target::Cpu { canvas, .. } => *canvas = Pixmap::new(w, h),
            Target::Gpu(canvas) => {
                if let Some(c) = crate::gpu::Canvas::new(u32::from(w), u32::from(h)) {
                    *canvas = c;
                }
            }
        }
    }

    pub fn set_scale(&mut self, scale: f64) {
        if scale != self.scale {
            self.scale = scale;
            self.caches.scaled.clear();
            self.caches.colors.clear();
            self.caches.glows.clear();
            self.resize(self.size.0, self.size.1);
        }
    }

    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// The logical size the canvas stands for.
    pub fn width(&self) -> u16 {
        self.size.0
    }

    pub fn height(&self) -> u16 {
        self.size.1
    }

    /// The canvas in its own pixels.
    pub fn pixels(&self) -> (i32, i32) {
        match &self.target {
            Target::Cpu { canvas, .. } => (i32::from(canvas.width()), i32::from(canvas.height())),
            Target::Gpu(canvas) => (canvas.size().0 as i32, canvas.size().1 as i32),
        }
    }

    /// The canvas pixels the nodes inside a logical rect can draw: the
    /// pixels it touches and, at a fractional scale, [`REACH`] past them.
    /// Damage, clears and copies all go through this, so a frame redraws
    /// every pixel a node drew before it moved.
    pub fn device(&self, rect: IRect) -> IRect {
        if self.scale == 1.0 {
            return rect;
        }
        let s = self.scale;
        let (x0, y0) = ((f64::from(rect.x) * s).floor() as i32, (f64::from(rect.y) * s).floor() as i32);
        let (x1, y1) = ((f64::from(rect.right()) * s).ceil() as i32, (f64::from(rect.bottom()) * s).ceil() as i32);
        let reach = if s.fract() == 0.0 { 0 } else { REACH };
        let (w, h) = self.pixels();
        IRect::new(x0 - reach, y0 - reach, x1 - x0 + reach * 2, y1 - y0 + reach * 2).intersect(&IRect::new(0, 0, w, h))
    }

    /// The CPU canvas; a GPU renderer's lives on the device and is copied
    /// out by [`crate::gpu::Buffer::fill`] instead.
    pub fn canvas(&self) -> &Pixmap {
        match &self.target {
            Target::Cpu { canvas, .. } => canvas,
            Target::Gpu(_) => unreachable!("a GPU canvas is read on the device"),
        }
    }

    pub fn gpu_canvas(&mut self) -> Option<&mut crate::gpu::Canvas> {
        match &mut self.target {
            Target::Gpu(canvas) => Some(canvas),
            Target::Cpu { .. } => None,
        }
    }

    /// The CPU canvas's bytes, empty on the GPU.
    pub fn canvas_bytes_mut(&mut self) -> &mut [u8] {
        match &mut self.target {
            Target::Cpu { canvas, .. } => canvas.data_as_u8_slice_mut(),
            Target::Gpu(_) => &mut [],
        }
    }

    /// `rect` back to transparent, without drawing anything.
    pub fn clear(&mut self, rect: IRect) {
        let size = IRect::new(0, 0, self.width() as i32, self.height() as i32);
        let rect = self.device(rect.intersect(&size));
        if rect.is_empty() {
            return;
        }
        match &mut self.target {
            Target::Cpu { canvas, .. } => {
                let stride = canvas.width() as usize * 4;
                let bytes = canvas.data_as_u8_slice_mut();
                for row in rect.y..rect.bottom() {
                    let start = row as usize * stride + rect.x as usize * 4;
                    bytes[start..start + rect.w as usize * 4].fill(0);
                }
            }
            Target::Gpu(canvas) => canvas.clear(rect),
        }
    }

    pub fn render(&mut self, scene: &Scene, rect: IRect) {
        self.render_all(scene, &[rect]);
    }

    /// Every rect of `rects`, a frame's damage (no two touching), drawn.
    /// On the GPU they share one scene and one render per tile of their
    /// bounding box, since each render costs an encoder, its uploads and a
    /// submit whatever it draws.
    pub fn render_all(&mut self, scene: &Scene, rects: &[IRect]) {
        let parts: Vec<IRect> = rects.iter().map(|r| self.device(r.intersect(&scene.size))).filter(|d| !d.is_empty()).collect();
        if !matches!(self.target, Target::Gpu(_)) {
            for device in parts {
                self.draw(scene, device, &[device]);
            }
            return;
        }
        let Some(bounds) = parts.iter().copied().reduce(|u, d| u.union(&d)) else { return };
        let mut inside = Vec::new();
        for tile in crate::gpu::tiles(bounds) {
            inside.clear();
            inside.extend(parts.iter().map(|d| d.intersect(&tile)).filter(|d| !d.is_empty()));
            if !inside.is_empty() {
                self.draw(scene, tile, &inside);
            }
        }
    }

    /// The part of `rect` the scene's nodes draw into, none when no node
    /// does. A node draws inside its bounds and those under its transform,
    /// as the scene's own damage has it, and at a fractional scale a
    /// snapped pixel further.
    pub fn extent(&self, scene: &Scene, rect: IRect) -> Option<IRect> {
        let rect = rect.intersect(&scene.size);
        let device = self.device(rect);
        if device.is_empty() {
            return None;
        }
        let reach = self.reach(device);
        let pad = (reach.w - rect.w).max(reach.h - rect.h).max(0) + 1;
        let mut all: Option<IRect> = None;
        for n in scene.nodes().filter(|n| !n.clip.is_some_and(|c| c.is_empty())) {
            let b = n.bounds;
            let moved = (n.transform != Affine::IDENTITY).then(|| Scene::cover(Rect::new(b.x as f64, b.y as f64, b.right() as f64, b.bottom() as f64), n.transform, 1.0));
            for at in [Some(b), moved].into_iter().flatten().filter(|at| at.intersects(&reach)) {
                let at = IRect::new(at.x - pad, at.y - pad, at.w + pad * 2, at.h + pad * 2);
                all = Some(all.map_or(at, |all| all.union(&at)));
            }
        }
        all.map(|all| all.intersect(&rect)).filter(|r| !r.is_empty())
    }

    /// The scene rect whose nodes can reach the canvas pixels of `device`.
    fn reach(&self, device: IRect) -> IRect {
        let s = self.scale;
        if s == 1.0 {
            return device;
        }
        // Every node reaching a canvas pixel the rect only partly covers
        // is drawn into it, or that pixel loses whatever it misses: the
        // nodes whose own pixels touch it, and at a fractional scale the
        // ones whose snapped draw reaches it from a pixel further on.
        let (x0, y0) = ((f64::from(device.x) / s).floor() as i32, (f64::from(device.y) / s).floor() as i32);
        let (x1, y1) = ((f64::from(device.right()) / s).ceil() as i32, (f64::from(device.bottom()) / s).ceil() as i32);
        let k = if s.fract() == 0.0 { 0 } else { (f64::from(REACH + 1) / s).floor() as i32 + 1 };
        IRect::new(x0 - k, y0 - k, x1 - x0 + k * 2, y1 - y0 + k * 2)
    }

    /// `parts`, canvas pixels inside `tile`, drawn with the tile's corner
    /// as the origin.
    fn draw(&mut self, scene: &Scene, tile: IRect, parts: &[IRect]) {
        let s = self.scale;
        let mut origin = Affine::translate((-tile.x as f64, -tile.y as f64));
        if s != 1.0 {
            origin *= Affine::scale(s);
        }
        let rects: Vec<IRect> = parts.iter().map(|d| self.reach(*d)).collect();
        let caches = &mut self.caches;
        caches.scale = s;
        match &mut self.target {
            Target::Cpu { ctx, canvas, tile: drawn } => {
                let device = tile;
                let (w, h) = (device.w as u16, device.h as u16);
                ctx.reset_and_resize(w, h);
                caches.paint(&mut **ctx, scene, &rects, origin);
                ctx.flush();
                drawn.resize(w, h);
                ctx.render(&mut *drawn, &mut caches.resources);
                let stride = canvas.width() as usize;
                let src = drawn.data();
                let dst = canvas.data_mut();
                for row in 0..device.h as usize {
                    let d = (device.y as usize + row) * stride + device.x as usize;
                    let s = row * device.w as usize;
                    dst[d..d + device.w as usize].copy_from_slice(&src[s..s + device.w as usize]);
                }
            }
            Target::Gpu(canvas) => canvas.draw(tile, parts, |frame| caches.paint(frame, scene, &rects, origin)),
        }
    }
}

impl Caches {
    /// The nodes crossing any of `rects` into `ctx`, whose origin is `origin`.
    fn paint(&mut self, ctx: &mut impl Raster, scene: &Scene, rects: &[IRect], origin: Affine) {
        let s = self.scale;
        // A clip is a layer composited on its own, so a run of nodes under
        // one clip shares a layer, and a node the clip cannot cut (its box
        // inside the clip, moved by a plain translation at most) needs none.
        // A launcher frame is a few hundred rows under the body's one clip.
        let mut active: Option<IRect> = None;
        for node in scene.nodes().filter(|n| rects.iter().any(|r| n.bounds.intersects(r)) && !n.clip.is_some_and(|c| c.is_empty())) {
            // Casts and glows paint past their own box.
            let (paint, fade) = match &node.paint {
                Paint::Faded { paint, fade } => (&**paint, Some(*fade)),
                paint => (paint, None),
            };
            let spills = matches!(paint, Paint::Casts { .. } | Paint::Glow { .. });
            let drawn = drawn_box(node.bounds, node.transform).filter(|_| !spills);
            let inside = |c: &IRect| drawn.is_some_and(|d| c.contains(&d));
            let want = node.clip.filter(|c| !inside(c));
            match want {
                Some(c) if active != Some(c) => {
                    if active.is_some() {
                        ctx.pop_layer();
                    }
                    ctx.set_transform(origin);
                    let r = Rect::new(c.x as f64, c.y as f64, c.right() as f64, c.bottom() as f64);
                    ctx.push_clip_layer(&r.to_path(0.1));
                    active = Some(c);
                }
                None if active.is_some_and(|a| !inside(&a)) => {
                    ctx.pop_layer();
                    active = None;
                }
                _ => {}
            }
            let at = origin * node.transform;
            if fade.is_some() {
                ctx.set_transform(origin);
                ctx.push_group();
            }
            match paint {
                Paint::Rect { fill, radius } => {
                    ctx.set_transform(at);
                    ctx.set_color(color(*fill));
                    let b = node.bounds;
                    let r = Rect::new(b.x as f64, b.y as f64, b.right() as f64, b.bottom() as f64);
                    if *radius > 0.0 {
                        ctx.fill_path(&RoundedRect::from_rect(r, *radius as f64).to_path(0.1));
                    } else {
                        ctx.fill_rect(&r);
                    }
                }
                Paint::Framed { fill, radius, border, width } => {
                    let g = Grid::new(origin, node.transform, s, Snap::Edges);
                    let b = node.bounds;
                    let rect = Rect::new(b.x as f64, b.y as f64, b.right() as f64, b.bottom() as f64);
                    let drawn = g.drawn(&Outline::Box { rect, radius: *radius as f64, border: *width as f64 });
                    ctx.set_transform(g.lift);
                    outlined(ctx, &drawn, *fill, *border, Rgba::TRANSPARENT, Stroke::new(drawn.width));
                }
                Paint::Outlined { fit, fill, border, near, lit } => {
                    let g = Grid::fit(origin, node.transform, s, fit);
                    let drawn = g.drawn(&fit.outline);
                    ctx.set_transform(g.lift);
                    // ShapePath's own defaults, which the joined shape's runs want.
                    let stroke = Stroke::new(drawn.width).with_caps(Cap::Square).with_join(Join::Bevel);
                    outlined(ctx, &drawn, *fill, *border, *near, stroke);
                    if let Some(lit) = lit {
                        lit_line(ctx, &drawn, g.line(lit.width), lit);
                    }
                }
                Paint::Lips { radius, border, lips } => {
                    // CSS's unblurred inset shadow: the body less itself
                    // moved by the offset, which runs the line along its
                    // edge and thins it to nothing round both arcs, so two
                    // lips meeting at a corner never stack on the arc.
                    let g = Grid::new(origin, node.transform, s, Snap::Edges);
                    ctx.set_transform(g.lift);
                    let b = node.bounds;
                    let (outer, radius) = g.outline(Rect::new(b.x as f64, b.y as f64, b.right() as f64, b.bottom() as f64), *radius as f64);
                    let bw = g.line(*border as f64);
                    let body = outer.inflate(-bw, -bw);
                    let inner = (radius - bw).min(body.width() / 2.0).min(body.height() / 2.0).max(0.0);
                    if body.width() > 0.0 && body.height() > 0.0 {
                        let shape = rounded(body, inner);
                        ctx.push_clip_layer(&shape);
                        ctx.set_fill_rule(Fill::EvenOdd);
                        for (dx, dy, ink) in lips {
                            if ink.to_u8()[3] == 0 {
                                continue;
                            }
                            let off = Vec2::new(dx.signum() * g.line(dx.abs()), dy.signum() * g.line(dy.abs()));
                            let mut path = body.inflate(2.0, 2.0).to_path(0.1);
                            path.extend(rounded(body + off, inner));
                            ctx.set_color(color(*ink));
                            ctx.fill_path(&path);
                        }
                        ctx.set_fill_rule(Fill::NonZero);
                        ctx.pop_layer();
                    }
                }
                Paint::Face { from, to, radius, border } => {
                    let g = Grid::new(origin, node.transform, s, Snap::Edges);
                    ctx.set_transform(g.lift);
                    let b = node.bounds;
                    let (outer, radius) = g.outline(Rect::new(b.x as f64, b.y as f64, b.right() as f64, b.bottom() as f64), *radius as f64);
                    let bw = g.line(*border as f64);
                    let r = outer.inflate(-bw, -bw);
                    if r.width() > 0.0 && r.height() > 0.0 {
                        let inner = (radius - bw).min(r.width() / 2.0).min(r.height() / 2.0).max(0.0);
                        let gradient = vello_cpu::peniko::Gradient::new_linear((r.x0, r.y0), (r.x0, r.y1)).with_stops([color(*from), color(*to)]);
                        ctx.set_gradient(gradient);
                        ctx.fill_path(&rounded(r, inner));
                    }
                }
                Paint::Glow { text, color: ink, x, y, blur } if self.cached_glow(ctx, node.bounds, at, text, *ink, (*x, *y, *blur)) => {}
                Paint::Glow { text, color: ink, x, y, blur } => {
                    // A box of taps over the blur's reach, each carrying its
                    // share of the alpha: cheap, and close enough at the 2px
                    // the tables ask for.
                    let reach = (*blur / 2.0).max(0.0);
                    let taps: &[(f32, f32)] = if reach < 0.25 {
                        &[(0.0, 0.0)]
                    } else {
                        &[(0.0, 0.0), (-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (-0.7, -0.7), (0.7, -0.7), (-0.7, 0.7), (0.7, 0.7)]
                    };
                    let share = ink.with_alpha(ink.a / taps.len() as f32 * if taps.len() > 1 { 2.0 } else { 1.0 });
                    ctx.set_color(color(share));
                    for (dx, dy) in taps {
                        for glyph in &text.glyphs {
                            let p = (
                                node.bounds.x as f32 + glyph.x as f32 + x + dx * reach,
                                node.bounds.y as f32 + glyph.y as f32 + y + dy * reach,
                            );
                            ctx.set_transform(at * Affine::translate((p.0 as f64, p.1 as f64)));
                            ctx.fill_path(&glyph.path);
                        }
                    }
                }
                Paint::Blur { text, color: ink, blur } => {
                    // The layer's transform scales the radius to the canvas.
                    ctx.set_transform(origin);
                    ctx.push_blur_layer(*blur);
                    ctx.set_color(color(*ink));
                    for glyph in &text.glyphs {
                        let p = (node.bounds.x + glyph.x, node.bounds.y + glyph.y);
                        ctx.set_transform(at * Affine::translate((p.0 as f64, p.1 as f64)));
                        ctx.fill_path(&glyph.path);
                    }
                    ctx.pop_layer();
                }
                Paint::Vector(ops) => {
                    ctx.set_transform(at);
                    let mut depth = 0;
                    for op in ops.iter() {
                        match op {
                            VOp::Fill(path, brush) => {
                                self.set_brush(ctx, brush);
                                ctx.fill_path(path);
                            }
                            VOp::Stroke(path, brush, width) => {
                                self.set_brush(ctx, brush);
                                ctx.set_stroke(Stroke::new(*width));
                                ctx.stroke_path(path);
                            }
                            VOp::Clip(path) => {
                                ctx.push_clip_layer(path);
                                depth += 1;
                            }
                            VOp::Blend(mode) => {
                                ctx.push_blend_layer(*mode);
                                depth += 1;
                            }
                            VOp::Pop => {
                                if depth > 0 {
                                    ctx.pop_layer();
                                    depth -= 1;
                                }
                            }
                            VOp::Image(image, (x, y), alpha) => {
                                let sampler = vello_cpu::peniko::ImageSampler::default().with_quality(vello_cpu::peniko::ImageQuality::Low).with_alpha(*alpha);
                                self.image(ctx, image, at * Affine::translate((*x, *y)), sampler);
                                ctx.set_transform(at);
                            }
                        }
                    }
                    for _ in 0..depth {
                        ctx.pop_layer();
                    }
                }
                Paint::Cells { rects, glyphs } => {
                    ctx.set_transform(at);
                    for (r, ink) in rects {
                        ctx.set_color(color(*ink));
                        ctx.fill_rect(r);
                    }
                    for (path, x, y, ink) in glyphs {
                        ctx.set_color(color(*ink));
                        ctx.set_transform(at * Affine::translate((*x, *y)));
                        ctx.fill_path(path);
                    }
                }
                Paint::Text { text, color: ink } => {
                    for glyph in &text.glyphs {
                        let p = (node.bounds.x + glyph.x, node.bounds.y + glyph.y);
                        ctx.set_transform(at * Affine::translate((p.0 as f64, p.1 as f64)));
                        if s != 1.0 && glyph.image.is_none() && glyph.coverage.is_some() {
                            self.scaled_glyph(ctx, &glyph.path, at * Affine::translate((p.0 as f64, p.1 as f64)), *ink);
                        } else if let (None, Some(coverage)) = (&glyph.image, &glyph.coverage) {
                            let pixmap = self.inked(coverage, *ink);
                            let shift = Affine::translate(((p.0 + coverage.x) as f64, (p.1 + coverage.y) as f64));
                            ctx.set_transform(at * shift);
                            ctx.set_image(pixmap, blit(at * shift).with_alpha(ink.a));
                            ctx.fill_rect(&Rect::new(0.0, 0.0, coverage.w as f64, coverage.h as f64));
                        } else if let Some(image) = &glyph.image {
                            // A colour glyph keeps its own colours and takes only the ink's alpha.
                            let sampler = vello_cpu::peniko::ImageSampler::default().with_alpha(ink.a);
                            let pen = at * Affine::translate((p.0 as f64, p.1 as f64));
                            match glyph.color.as_ref().filter(|_| s != 1.0).and_then(|c| self.color_glyph(c, pen)) {
                                Some((image, x, y)) => {
                                    ctx.set_transform(Affine::translate((x, y)));
                                    ctx.set_image(image.pixmap.clone(), sampler);
                                    ctx.fill_rect(&Rect::new(0.0, 0.0, f64::from(image.pixmap.width()), f64::from(image.pixmap.height())));
                                }
                                None => self.image(ctx, image, pen, sampler),
                            }
                        } else {
                            ctx.set_color(color(*ink));
                            ctx.fill_path(&glyph.path);
                        }
                    }
                }
                Paint::Image { image, alpha } => {
                    let b = node.bounds;
                    let sampler = vello_cpu::peniko::ImageSampler::default().with_alpha(*alpha);
                    self.image(ctx, image, at * Affine::translate((b.x as f64, b.y as f64)), sampler);
                }
                Paint::Picture { image, alpha, radius } => {
                    let b = node.bounds;
                    let r = Rect::new(b.x as f64, b.y as f64, b.right() as f64, b.bottom() as f64);
                    let (iw, ih) = (image.pixmap.width() as f64, image.pixmap.height() as f64);
                    // A picture made at the canvas's own size for the box
                    // goes on one pixel to a pixel, its corner on a whole one.
                    if let Some((x, y)) = (s != 1.0).then(|| fits(at, r, (iw, ih))).flatten() {
                        ctx.set_transform(Affine::translate((x, y)));
                        let sampler = vello_cpu::peniko::ImageSampler::default().with_alpha(*alpha);
                        ctx.set_image(image.pixmap.clone(), sampler);
                        let k = at.as_coeffs()[0];
                        ctx.fill_path(&RoundedRect::new(0.0, 0.0, iw, ih, (f64::from(*radius) * k).max(0.0)).to_path(0.1));
                        continue;
                    }
                    ctx.set_transform(at);
                    ctx.set_paint_transform(
                        Affine::translate((r.x0, r.y0)) * Affine::scale_non_uniform(r.width() / iw.max(1.0), r.height() / ih.max(1.0)),
                    );
                    let sampler = vello_cpu::peniko::ImageSampler::default().with_alpha(*alpha);
                    ctx.set_image(image.pixmap.clone(), sampler);
                    ctx.fill_path(&RoundedRect::from_rect(r, (*radius as f64).max(0.0)).to_path(0.1));
                    ctx.reset_paint_transform();
                }
                Paint::Shape { fill, strokes } => {
                    ctx.set_transform(at);
                    if let Some((path, ink)) = fill {
                        // Even-odd, so a band carries its cut-out as a second subpath.
                        ctx.set_fill_rule(Fill::EvenOdd);
                        ctx.set_color(color(*ink));
                        ctx.fill_path(path);
                        ctx.set_fill_rule(Fill::NonZero);
                    }
                    for (path, ink, width) in strokes {
                        if ink.to_u8()[3] == 0 {
                            continue;
                        }
                        // ShapePath's own defaults.
                        ctx.set_stroke(Stroke::new(*width).with_caps(Cap::Square).with_join(Join::Bevel));
                        ctx.set_color(color(*ink));
                        ctx.stroke_path(path);
                    }
                }
                Paint::Rim(lines, fit) => {
                    // A box's rim goes on the pixels its fill takes, each
                    // line rebuilt off the snapped outline.
                    let grid = fit.map(|f| {
                        let g = Grid::fit(origin, node.transform, s, &f);
                        let drawn = g.drawn(&f.outline);
                        (g, drawn)
                    });
                    let at = grid.as_ref().map_or(at, |(g, _)| g.lift);
                    ctx.set_transform(at);
                    // The stops are placed in surface pixels, so the sweep
                    // undoes the node's own transform (and the snapped
                    // geometry's canvas units).
                    let back = match &grid {
                        Some((g, _)) => g.lift.inverse() * g.origin,
                        None => node.transform.inverse(),
                    };
                    for line in lines {
                        if line.ink.clear() {
                            continue;
                        }
                        let fitted = grid.as_ref().map(|(_, drawn)| line.fitted(drawn));
                        let line = fitted.as_ref().unwrap_or(line);
                        ctx.set_transform(at);
                        match &line.ink {
                            RimInk::Flat(c) => ctx.set_color(color(*c)),
                            RimInk::Sweep { centre, stops } => {
                                let stops: Vec<(f32, AlphaColor<Srgb>)> = stops.iter().map(|(o, c)| (*o, color(*c))).collect();
                                ctx.set_paint_transform(back);
                                ctx.set_gradient(vello_cpu::peniko::Gradient::new_sweep(*centre, 0.0, std::f32::consts::TAU).with_stops(stops.as_slice()));
                            }
                            RimInk::Picture { image, rect } => {
                                let (w, h) = (f64::from(image.pixmap.width()), f64::from(image.pixmap.height()));
                                ctx.set_paint_transform(Affine::translate((rect.x0, rect.y0)) * Affine::scale_non_uniform(rect.width() / w, rect.height() / h));
                                ctx.set_image(image.pixmap.clone(), vello_cpu::peniko::ImageSampler::default().with_quality(vello_cpu::peniko::ImageQuality::Medium));
                            }
                        }
                        if line.width == 0.0 {
                            match line.depth {
                                Some(depth) => {
                                    // Only the ring the line reaches.
                                    let mut ring = line.path.clone();
                                    let hole = line.path.bounding_box().inflate(-depth, -depth);
                                    if hole.width() > 0.0 && hole.height() > 0.0 {
                                        ring.extend(hole.to_path(0.1));
                                    }
                                    ctx.set_fill_rule(Fill::EvenOdd);
                                    ctx.fill_path(&ring);
                                    ctx.set_fill_rule(Fill::NonZero);
                                }
                                None => ctx.fill_path(&line.path),
                            }
                        } else {
                            ctx.set_stroke(Stroke::new(line.width).with_caps(Cap::Square).with_join(Join::Bevel));
                            ctx.stroke_path(&line.path);
                        }
                        ctx.reset_paint_transform();
                    }
                }
                Paint::Faded { .. } => {}
                Paint::Casts { rect: card, radius, layers, cutout } => self.draw_casts(ctx, origin, node.transform, *card, *radius, layers, cutout),
            }
            if let Some(fade) = fade {
                self.fade_out(ctx, origin, fade);
                ctx.pop_layer();
            }
        }
        if active.is_some() {
            ctx.pop_layer();
        }
    }
}

/// A blurred side `len` long as the pixmap is made: no longer than `flat`
/// plus a part pixel, and the whole pixmap pixels left out of its middle,
/// so both ends sit on the pixels the whole side's would.
fn short(len: f64, flat: f64, s: f64) -> (f64, usize) {
    let k = ((len - flat) * s).floor();
    if k >= 1.0 { (len - k / s, k as usize) } else { (len, 0) }
}

/// `from` with column `sx` drawn `kx` more times and row `sy` `ky` more.
fn stretch(from: &Pixmap, (sx, kx): (usize, usize), (sy, ky): (usize, usize)) -> Pixmap {
    let (w, h) = (usize::from(from.width()), usize::from(from.height()));
    let mut to = Pixmap::new((w + kx) as u16, (h + ky) as u16);
    let (src, wide, cut) = (from.data_as_u8_slice(), (w + kx) * 4, (sx + 1) * 4);
    let dst = to.data_as_u8_slice_mut();
    for y in 0..h + ky {
        if y > sy && y <= sy + ky {
            dst.copy_within((y - 1) * wide..y * wide, y * wide);
            continue;
        }
        let row = &src[(if y > sy { y - ky } else { y }) * w * 4..][..w * 4];
        let out = &mut dst[y * wide..][..wide];
        out[..cut].copy_from_slice(&row[..cut]);
        for px in out[cut..cut + kx * 4].as_chunks_mut::<4>().0 {
            px.copy_from_slice(&row[cut - 4..cut]);
        }
        out[cut + kx * 4..].copy_from_slice(&row[cut..]);
    }
    to
}

impl Caches {
    /// A card's casts, filled and cut out of the card, under `origin` and
    /// the node's `transform`.
    #[allow(clippy::too_many_arguments)]
    fn draw_casts(&mut self, ctx: &mut impl Raster, origin: Affine, transform: Affine, card: Rect, radius: f64, layers: &[crate::scene::Cast], cutout: &Fit) {
        let at = origin * transform;
        let g = Grid::fit(origin, transform, self.scale, cutout);
        let mut fill = g.drawn(&cutout.outline).fill;
        fill.apply_affine(g.lift);
        let reach = matches!(cutout.outline, Outline::Box { .. }).then(|| self.cast_reach(card, layers)).flatten();
        if let Some(reach) = reach {
            let mut clip = at.transform_rect_bbox(reach).to_path(0.1);
            clip.extend(fill.iter());
            self.fill_casts(ctx, at, card, radius, layers, Some((&fill, &clip)));
            return;
        }
        ctx.set_transform(at);
        ctx.push_group();
        self.fill_casts(ctx, at, card, radius, layers, None);
        ctx.push_blend_layer(BlendMode::new(Mix::Normal, Compose::DestOut));
        ctx.set_color(color(Rgba::hex(0)));
        ctx.set_transform(Affine::IDENTITY);
        ctx.fill_path(&fill);
        ctx.pop_layer();
        ctx.pop_layer();
    }

    /// `cut`, the card's fill and everything the casts reach less it, in
    /// canvas pixels, is left out of each cast: a cast drawn from its pixmap
    /// fills its own box less the fill, one worked out in place is clipped.
    #[allow(clippy::too_many_arguments)]
    fn fill_casts(&mut self, ctx: &mut impl Raster, at: Affine, card: Rect, radius: f64, layers: &[crate::scene::Cast], cut: Option<(&BezPath, &BezPath)>) {
        for cast in layers {
            let shrink = (-cast.spread).max(0.0);
            let grow = cast.spread.max(0.0);
            let r = card.inflate(grow - shrink, grow - shrink) + Vec2::new(cast.x, cast.y);
            // RectangularShadow's blur is CSS's blur radius, twice the deviation.
            let (radius, deviation) = ((radius - shrink).max(0.0) as f32, (cast.blur / 2.0) as f32);
            if !self.cached_blur(ctx, at, r, radius, deviation, cast.color, cut.map(|c| c.0)) {
                if let Some((_, clip)) = cut {
                    ctx.set_transform(Affine::IDENTITY);
                    ctx.set_fill_rule(Fill::EvenOdd);
                    ctx.push_clip_path(clip);
                    ctx.set_fill_rule(Fill::NonZero);
                }
                ctx.set_transform(at);
                ctx.set_color(color(cast.color));
                ctx.fill_blurred_rounded_rect(&r, radius, deviation);
                if cut.is_some() {
                    ctx.pop_clip();
                }
            }
        }
    }

    /// One cast's blurred rect drawn from its pixmap, made at a fraction of
    /// the canvas's pixels and sampled up; false when `at` rotates or
    /// squeezes it, for the caller to fill it. The pixmap holds the rect in
    /// `ink` at full strength and the ink's alpha is the sampler's, so a
    /// fade reuses it: a blur is its coverage times its ink, so that is the
    /// same fill. Worked out at the canvas's own pixels, each costs several
    /// `powf`s: thirty toasts arriving at once took 25ms a frame at 1.25.
    #[allow(clippy::too_many_arguments)]
    fn cached_blur(&mut self, ctx: &mut impl Raster, at: Affine, r: Rect, radius: f32, deviation: f32, ink: Rgba, cut: Option<&BezPath>) -> bool {
        #[cfg(test)]
        if self.no_cast_cache {
            return false;
        }
        let [a, b, c, d, _, _] = at.as_coeffs();
        if b != 0.0 || c != 0.0 || a != d || a <= 0.0 || ink.a <= 0.0 {
            return false;
        }
        // vello's blurred rect paints its rect grown by 2.5 deviations.
        let reach = f64::from(deviation) * 2.5 + 1.0;
        let s = self.scale * (BLUR_SAMPLES / (f64::from(deviation) * self.scale)).min(1.0);
        let full = ink.with_alpha(1.0);
        let scale = self.scale.to_bits();
        let key = |w: f64, h: f64| (w.to_bits(), h.to_bits(), radius.to_bits(), deviation.to_bits(), full.to_u8(), scale);
        let whole = key(r.width(), r.height());
        let pixmap = match kept_blur(&whole) {
            Some(p) => p,
            None => {
                // Three deviations and the corner in from an edge the blur
                // no longer changes along that edge, so a long side is one
                // pixmap column or row repeated: the pixels are worked out
                // for a rect just past that, whatever size the card is.
                let flat = (f64::from(radius) + f64::from(deviation) * 3.0 + 1.0) * 2.0 + 8.0 / s;
                let ((cw, kx), (ch, ky)) = (short(r.width(), flat, s), short(r.height(), flat, s));
                #[cfg(test)]
                let ((cw, kx), (ch, ky)) = if self.no_cast_stretch { ((r.width(), 0), (r.height(), 0)) } else { ((cw, kx), (ch, ky)) };
                let made = key(cw, ch);
                let canon = match kept_blur(&made) {
                    Some(p) => p,
                    None => {
                        // A pixel clear round it, for the sampler's edge to pad.
                        let w = ((cw + reach * 2.0) * s).ceil() as u16 + 2;
                        let h = ((ch + reach * 2.0) * s).ceil() as u16 + 2;
                        let mut blur = RenderContext::new(w, h);
                        blur.set_transform(Affine::translate((1.0, 1.0)) * Affine::scale(s) * Affine::translate((reach, reach)));
                        blur.set_paint(color(full));
                        blur.fill_blurred_rounded_rect(&Rect::new(0.0, 0.0, cw, ch), radius, deviation, false);
                        blur.flush();
                        let mut pixmap = Pixmap::new(w, h);
                        blur.render(&mut pixmap, &mut self.resources);
                        keep_blur(made, pixmap)
                    }
                };
                if kx == 0 && ky == 0 {
                    canon
                } else {
                    let middle = |len: f64| (1.0 + s * (reach + len / 2.0)) as usize;
                    keep_blur(whole, stretch(&canon, (middle(cw), kx), (middle(ch), ky)))
                }
            }
        };
        let (w, h) = (f64::from(pixmap.width()), f64::from(pixmap.height()));
        let corner = at * Point::new(r.x0 - reach, r.y0 - reach);
        let place = Affine::translate(corner.to_vec2()) * Affine::scale(a / s) * Affine::translate((-1.0, -1.0));
        ctx.set_image(pixmap, vello_cpu::peniko::ImageSampler::default().with_alpha(ink.a));
        match cut {
            Some(cut) => {
                let mut ring = place.transform_rect_bbox(Rect::new(0.0, 0.0, w, h)).to_path(0.1);
                ring.extend(cut.iter());
                ctx.set_transform(Affine::IDENTITY);
                ctx.set_paint_transform(place);
                ctx.set_fill_rule(Fill::EvenOdd);
                ctx.fill_path(&ring);
                ctx.set_fill_rule(Fill::NonZero);
                ctx.reset_paint_transform();
            }
            None => {
                ctx.set_transform(place);
                ctx.fill_rect(&Rect::new(0.0, 0.0, w, h));
            }
        }
        true
    }

    /// Everything a boxed card's casts reach. Each is cut by the card's own
    /// drawn fill, as a hole in what it fills or a clip, rather than a layer
    /// they are cut out of, which was composited over the whole reach on
    /// every frame the card drew. Each blurred pixel worked out in place
    /// costs several `powf`s, and none past the clip is: thirty toasts'
    /// casts over their card took 20ms a frame. A join's cutout rounds its
    /// near corners off the card's rect while it detaches, and keeps the
    /// layer.
    fn cast_reach(&self, card: Rect, layers: &[crate::scene::Cast]) -> Option<Rect> {
        #[cfg(test)]
        if self.no_cast_clip {
            return None;
        }
        // vello's blurred rect paints its rect grown by 2.5 deviations.
        let reach = layers.iter().map(|c| {
            let grow = c.spread.max(0.0) - (-c.spread).max(0.0);
            (card.inflate(grow, grow) + Vec2::new(c.x, c.y)).inflate(c.blur * 1.25 + 1.0, c.blur * 1.25 + 1.0)
        });
        reach.reduce(|a, b| a.union(b))
    }

    /// A bitmap with its top-left at `at`'s origin, over its logical box:
    /// one of its pixels to a canvas pixel on a whole one where `at` scales
    /// by exactly its density, stretched by the difference otherwise.
    fn image(&mut self, ctx: &mut impl Raster, image: &Bitmap, at: Affine, sampler: vello_cpu::peniko::ImageSampler) {
        let (w, h) = (f64::from(image.pixmap.width()), f64::from(image.pixmap.height()));
        let d = f64::from(image.density);
        match one_to_one(at, d).filter(|_| self.scale != 1.0 || d != 1.0) {
            Some((x, y)) => ctx.set_transform(Affine::translate((x, y))),
            None if d == 1.0 => ctx.set_transform(at),
            None => ctx.set_transform(at * Affine::scale(1.0 / d)),
        }
        ctx.set_image(image.pixmap.clone(), sampler);
        ctx.fill_rect(&Rect::new(0.0, 0.0, w, h));
    }

    /// A colour glyph made again at the canvas's pixel size for its pen at
    /// `pen`, and the whole canvas pixel its top-left lands on; `None` when
    /// `pen` rotates or squeezes it, or the face has nothing at that size.
    fn color_glyph(&mut self, color: &Arc<ColorGlyph>, pen: Affine) -> Option<(Bitmap, f64, f64)> {
        let [a, b, c, d, e, f] = pen.as_coeffs();
        if b != 0.0 || c != 0.0 || a != d || a <= 0.0 {
            return None;
        }
        let size = color.size * a as f32;
        let key = (Arc::as_ptr(color) as usize, size.to_bits());
        let made = match self.colors.get(&key) {
            Some((_, hit)) => hit.clone(),
            None => {
                if self.colors.len() >= COLORS_LIMIT {
                    self.colors.clear();
                }
                let made = color.at(size);
                self.colors.insert(key, (color.clone(), made.clone()));
                made
            }
        };
        let (image, dx, dy) = made?;
        // The 1x bitmap sits `dx`, `dy` off the pen; the pen goes on a
        // whole canvas pixel, as a 1x glyph's does.
        let pen = (e - f64::from(color.dx) * a, f - f64::from(color.dy) * a);
        Some((image, half_up(pen.0) + f64::from(dx), half_up(pen.1) + f64::from(dy)))
    }

    /// A glyph at a scale past 1, rasterised at that scale rather than its
    /// 1x coverage stretched: its origin on a whole canvas pixel down and a
    /// quarter one across, the way the 1x coverage sits on whole pixels.
    /// A transform that rotates or squeezes it fills the outline instead.
    fn scaled_glyph(&mut self, ctx: &mut impl Raster, path: &Arc<BezPath>, at: Affine, ink: Rgba) {
        let [a, b, c, d, e, f] = at.as_coeffs();
        if b != 0.0 || c != 0.0 || a != d || a <= 0.0 {
            ctx.set_color(color(ink));
            ctx.fill_path(path);
            return;
        }
        let quarter = ((e - e.floor()) * 4.0).round();
        let (x, across) = if quarter >= 4.0 { (e.floor() + 1.0, 0) } else { (e.floor(), quarter as u8) };
        let key = (Arc::as_ptr(path) as usize, a.to_bits(), across);
        let coverage = match self.scaled.get(&key) {
            Some((_, c)) => c.clone(),
            None => {
                if self.scaled.len() >= INKED_LIMIT {
                    self.scaled.clear();
                }
                let c = Coverage::scaled(path, a, f64::from(across) / 4.0).map(Arc::new);
                self.scaled.insert(key, (path.clone(), c.clone()));
                c
            }
        };
        let Some(coverage) = coverage else { return };
        let pixmap = self.inked(&coverage, ink);
        let place = Affine::translate((x + f64::from(coverage.x), half_up(f) + f64::from(coverage.y)));
        ctx.set_transform(place);
        ctx.set_image(pixmap, blit(place).with_alpha(ink.a));
        ctx.fill_rect(&Rect::new(0.0, 0.0, f64::from(coverage.w), f64::from(coverage.h)));
    }

    /// Erases the open layer toward `fade`'s ends: opaque at each end,
    /// nothing `low` or `high` px in.
    fn fade_out(&mut self, ctx: &mut impl Raster, origin: Affine, fade: Fade) {
        let v = fade.view;
        let (x0, y0, x1, y1) = (f64::from(v.x), f64::from(v.y), f64::from(v.right()), f64::from(v.bottom()));
        ctx.set_transform(origin);
        ctx.push_blend_layer(BlendMode::new(Mix::Normal, Compose::DestOut));
        let ramps = if fade.vertical {
            [(fade.low, (x0, y0), (x0, y0 + fade.low), Rect::new(x0, y0, x1, y0 + fade.low)), (fade.high, (x0, y1), (x0, y1 - fade.high), Rect::new(x0, y1 - fade.high, x1, y1))]
        } else {
            [(fade.low, (x0, y0), (x0 + fade.low, y0), Rect::new(x0, y0, x0 + fade.low, y1)), (fade.high, (x1, y0), (x1 - fade.high, y0), Rect::new(x1 - fade.high, y0, x1, y1))]
        };
        for (width, from, to, rect) in ramps {
            if width < 0.5 {
                continue;
            }
            let gradient = vello_cpu::peniko::Gradient::new_linear(from, to).with_stops([color(Rgba::BLACK), color(Rgba::TRANSPARENT)]);
            ctx.set_gradient(gradient);
            ctx.fill_rect(&rect);
        }
        ctx.pop_layer();
    }

    /// A glow node drawn from its cached pixmap, made on a miss; false when
    /// `at` rotates or squeezes it, for the caller to fill the outlines.
    fn cached_glow(&mut self, ctx: &mut impl Raster, bounds: IRect, at: Affine, text: &ShapedText, ink: Rgba, (x, y, blur): (f32, f32, f32)) -> bool {
        // The pixmap holds the whole line and its reach, not the node's
        // bounds: a marquee's node is cut to its viewport, and the same
        // line is drawn again at every scroll with other bounds.
        let reach = (blur / 2.0).max(0.0);
        let margin = (x.abs() + y.abs() + reach).ceil() as i32 + 2;
        let (tw, th) = text.box_size();
        let origin = at * Affine::translate((f64::from(bounds.x - margin), f64::from(bounds.y - margin)));
        let [a, b, c, d, e, f] = origin.as_coeffs();
        if b != 0.0 || c != 0.0 || a != d || a <= 0.0 || bounds.is_empty() {
            return false;
        }
        #[cfg(test)]
        if self.no_glow_cache {
            return false;
        }
        let eighth = |v: f64| {
            let q = ((v - v.floor()) * 8.0).round();
            if q >= 8.0 { (v.floor() + 1.0, 0u8) } else { (v.floor(), q as u8) }
        };
        let ((px, qx), (py, qy)) = (eighth(e), eighth(f));
        let glyphs = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for g in &text.glyphs {
                (Arc::as_ptr(&g.path) as usize, g.x, g.y).hash(&mut h);
            }
            h.finish()
        };
        let key = (glyphs, ink.to_u8(), [x.to_bits(), y.to_bits(), blur.to_bits()], a.to_bits(), (qx, qy));
        let pixmap = match self.glows.get(&key) {
            Some((_, p)) => p.clone(),
            None => {
                if self.glows.len() >= GLOWS_LIMIT {
                    self.glows.clear();
                }
                let w = (f64::from(tw + margin * 2) * a).ceil() as u16 + 2;
                let h = (f64::from(th + margin * 2) * a).ceil() as u16 + 2;
                let mut glow = RenderContext::new(w, h);
                let taps: &[(f32, f32)] = if reach < 0.25 {
                    &[(0.0, 0.0)]
                } else {
                    &[(0.0, 0.0), (-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (-0.7, -0.7), (0.7, -0.7), (-0.7, 0.7), (0.7, 0.7)]
                };
                let share = ink.with_alpha(ink.a / taps.len() as f32 * if taps.len() > 1 { 2.0 } else { 1.0 });
                glow.set_paint(color(share));
                let base = Affine::translate((f64::from(qx) / 8.0, f64::from(qy) / 8.0)) * Affine::scale(a) * Affine::translate((f64::from(margin), f64::from(margin)));
                for (dx, dy) in taps {
                    for glyph in &text.glyphs {
                        let p = (glyph.x as f32 + x + dx * reach, glyph.y as f32 + y + dy * reach);
                        glow.set_transform(base * Affine::translate((f64::from(p.0), f64::from(p.1))));
                        glow.fill_path(&glyph.path);
                    }
                }
                glow.flush();
                let mut pixmap = Pixmap::new(w, h);
                glow.render(&mut pixmap, &mut self.resources);
                let pixmap = Arc::new(pixmap);
                self.glows.insert(key, (text.clone(), pixmap.clone()));
                pixmap
            }
        };
        let (w, h) = (f64::from(pixmap.width()), f64::from(pixmap.height()));
        ctx.set_transform(Affine::translate((px, py)));
        ctx.set_image(pixmap, blit(Affine::translate((px, py))));
        ctx.fill_rect(&Rect::new(0.0, 0.0, w, h));
        true
    }

    /// `coverage` in `ink`'s colour, opaque: the ink's alpha is the
    /// sampler's, so a fade reuses the same pixmap.
    fn inked(&mut self, coverage: &Arc<Coverage>, ink: Rgba) -> Arc<Pixmap> {
        let [r, g, b, _] = ink.to_u8();
        let key = (Arc::as_ptr(coverage) as usize, [r, g, b]);
        if let Some((_, pixmap)) = self.inked.get(&key) {
            return pixmap.clone();
        }
        if self.inked.len() >= INKED_LIMIT {
            self.inked.clear();
        }
        let lift = *self.lifts.entry(luma([r, g, b])).or_insert_with_key(|l| coverage_lift(*l));
        let mut px = Vec::with_capacity(coverage.alpha.len() * 4);
        for a in &coverage.alpha {
            let a = u32::from(lift[*a as usize]);
            for c in [r, g, b] {
                px.push(((u32::from(c) * a + 127) / 255) as u8);
            }
            px.push(a as u8);
        }
        let pixmap = Bitmap::from_premultiplied(coverage.w, coverage.h, px).pixmap;
        self.inked.insert(key, (coverage.clone(), pixmap.clone()));
        pixmap
    }

    fn set_brush(&mut self, ctx: &mut impl Raster, brush: &Brush) {
        match brush {
            Brush::Solid(c) => ctx.set_color(color(*c)),
            Brush::Radial { centre, r0, r1, stops } => {
                let stops: Vec<(f32, AlphaColor<Srgb>)> = stops.iter().map(|(o, c)| (*o, color(*c))).collect();
                let g = vello_cpu::peniko::Gradient::new_two_point_radial(*centre, *r0 as f32, *centre, *r1 as f32).with_stops(stops.as_slice());
                ctx.set_gradient(g);
            }
        }
    }
}

/// Where `at` puts a bitmap's top-left when it maps one bitmap pixel at
/// `density` to one canvas pixel, rounded to the whole pixel.
fn one_to_one(at: Affine, density: f64) -> Option<(f64, f64)> {
    let [a, b, c, d, e, f] = at.as_coeffs();
    (b == 0.0 && c == 0.0 && a == d && (a - density).abs() < 1e-3).then(|| (half_up(e), half_up(f)))
}

/// Where `rect`'s top-left lands on the canvas under `at`, rounded, when a
/// picture `size` pixels big is `rect` at `at`'s scale give or take the
/// rounding of a scaled length.
fn fits(at: Affine, rect: Rect, size: (f64, f64)) -> Option<(f64, f64)> {
    let [a, b, c, d, e, f] = at.as_coeffs();
    if b != 0.0 || c != 0.0 || a != d || a <= 0.0 {
        return None;
    }
    let near = |logical: f64, px: f64| (logical * a - px).abs() <= 1.0;
    (near(rect.width(), size.0) && near(rect.height(), size.1)).then(|| (half_up(rect.x0 * a + e), half_up(rect.y0 * a + f)))
}

/// A card's paint put on canvas pixels: the one place every box, card and
/// joined card is drawn through. At a fractional scale a logical edge lands
/// part way into a pixel and a 1px line spreads over two, read as a soft
/// doubled rim, so an outline's edges are rounded to whole pixels and its
/// lines to whole pixel widths, as a browser draws a CSS border. The
/// geometry is in canvas pixels under `lift`, the node's own transform
/// carried into canvas units, so a node moving by its transform still moves
/// by fractions; one at rest (`Snap::Placed`) has that offset rounded too.
struct Grid {
    origin: Affine,
    lift: Affine,
    scale: f64,
}

impl Grid {
    fn new(origin: Affine, transform: Affine, scale: f64, snap: Snap) -> Self {
        let mut lift = origin * transform * origin.inverse();
        let [a, b, c, d, e, f] = lift.as_coeffs();
        // Rounding the offset lands whole pixels on whole pixels only under
        // a quarter turn, a mirror or nothing.
        let square = [a, b, c, d].iter().all(|v| v.abs() < 1e-9 || (v.abs() - 1.0).abs() < 1e-9);
        if snap == Snap::Placed && square {
            lift = Affine::new([a, b, c, d, half_up(e), half_up(f)]);
        }
        Self { origin, lift, scale }
    }

    /// `new` for a fit's outline. A joined card's near edge is the line's
    /// own, which the bar draws on whole pixels, so while the card is
    /// attached that edge lands on a whole pixel too, easing off as it lets
    /// go. Attached, the deform pivots on that edge, so the rounding costs
    /// no motion; left at a fraction, the fill reaches a quarter into the
    /// line's row at 1.25.
    fn fit(origin: Affine, transform: Affine, scale: f64, fit: &Fit) -> Self {
        let mut g = Self::new(origin, transform, scale, fit.snap);
        if let Outline::Join(j) = &fit.outline {
            // Where `drawn` puts the near edge's start, on the canvas.
            let r = g.rect(Rect::new(0.0, 0.0, j.size.0, j.size.1));
            let at = g.lift * Point::new(r.x0, r.y0);
            let k = j.attach.clamp(0.0, 1.0);
            let [a, b, c, d, e, f] = g.lift.as_coeffs();
            // The card's depth runs down the canvas's y unless its edge is
            // a side one, where the edge map turns it onto x.
            g.lift = if d.abs() >= c.abs() {
                Affine::new([a, b, c, d, e, f + (half_up(at.y) - at.y) * k])
            } else {
                Affine::new([a, b, c, d, e + (half_up(at.x) - at.x) * k, f])
            };
        }
        g
    }

    fn rect(&self, r: Rect) -> Rect {
        let d = self.origin.transform_rect_bbox(r);
        Rect::new(half_up(d.x0), half_up(d.y0), half_up(d.x1), half_up(d.y1))
    }

    /// A line's width in whole canvas pixels, never thinner than one.
    fn line(&self, width: f64) -> f64 {
        if width <= 0.0 { 0.0 } else { (width * self.scale).round().max(1.0) }
    }

    fn radius(&self, radius: f64) -> f64 {
        (radius * self.scale).max(0.0)
    }

    /// A box's outline: its snapped rect and corner radius.
    fn outline(&self, r: Rect, radius: f64) -> (Rect, f64) {
        let r = self.rect(r);
        (r, self.radius(radius).min(r.width() / 2.0).min(r.height() / 2.0))
    }

    /// `outline` built on the canvas's pixels.
    fn drawn(&self, outline: &Outline) -> Drawn {
        match outline {
            Outline::Box { rect, radius, border } => {
                let (r, radius) = self.outline(*rect, *radius);
                let width = self.line(*border);
                let half = width / 2.0;
                let mut outer = rounded(r.inflate(-half, -half), radius - half);
                outer.close_path();
                Drawn { fill: rounded(r, radius), outer, near: None, width, rounded: Some((r, radius)) }
            }
            Outline::Join(j) => {
                let r = self.rect(Rect::new(0.0, 0.0, j.size.0, j.size.1));
                let k = self.scale;
                let width = self.line(j.border);
                let walls = Walls { start: scaled_wall(j.walls.start, k), end: scaled_wall(j.walls.end, k), attach: j.walls.attach, radius: j.walls.radius * k };
                // The near edge is a straight edge too, so its inset is whole pixels.
                let near_inset = (j.near_inset * k).round();
                let paths = shoulders::paths_with(r.width(), r.height(), j.radius * k, width, j.attach, near_inset, walls);
                let at = Affine::translate((r.x0, r.y0));
                Drawn { fill: at * paths.fill, outer: at * paths.outer, near: Some(at * paths.near), width, rounded: None }
            }
        }
    }
}

/// A wall's reach scaled, its no-wall sign kept.
fn scaled_wall(v: f64, k: f64) -> f64 {
    if v < 0.0 { v } else { v * k }
}

/// Rounded half up, so every tile a frame is drawn in, whose origin
/// differs by whole pixels, rounds an edge the same way: `f64::round`
/// takes a half away from zero, the other way once the tile's origin puts
/// the edge at a negative half.
/// The sampler for a pixmap drawn through `at`: nearest when `at` puts its
/// pixels on whole canvas pixels one to one, where filtering only costs
/// (vello_cpu filters every Medium image, whole pixels or not).
fn blit(at: Affine) -> vello_cpu::peniko::ImageSampler {
    let [a, b, c, d, e, f] = at.as_coeffs();
    let whole = a == 1.0 && d == 1.0 && b == 0.0 && c == 0.0 && e.fract() == 0.0 && f.fract() == 0.0;
    let quality = if whole { vello_cpu::peniko::ImageQuality::Low } else { vello_cpu::peniko::ImageQuality::Medium };
    vello_cpu::peniko::ImageSampler::default().with_quality(quality)
}

fn half_up(v: f64) -> f64 {
    (v + 0.5).floor()
}

/// An outline's fill, its border along the faces and its near edge.
fn outlined(ctx: &mut impl Raster, drawn: &Drawn, fill: Rgba, border: Rgba, near: Rgba, stroke: Stroke) {
    if fill.to_u8()[3] > 0 {
        ctx.set_color(color(fill));
        ctx.fill_path(&drawn.fill);
    }
    if drawn.width <= 0.0 {
        return;
    }
    ctx.set_stroke(stroke);
    if border.to_u8()[3] > 0 {
        ctx.set_color(color(border));
        ctx.stroke_path(&drawn.outer);
    }
    if let Some(path) = drawn.near.as_ref().filter(|_| near.to_u8()[3] > 0) {
        ctx.set_color(color(near));
        ctx.stroke_path(path);
    }
}

/// `lit`, `width` canvas pixels wide, on the band just inside the border
/// of `drawn`, following its arcs. A box's band is a rounded rect stroked
/// straight; a layer costs a launcher card's frame four times its fill,
/// and a resize drawn in slices past the slice budget never lands.
fn lit_line(ctx: &mut impl Raster, drawn: &Drawn, width: f64, lit: &LitLine) {
    if lit.color.to_u8()[3] == 0 || width <= 0.0 {
        return;
    }
    let bounds = drawn.fill.bounding_box();
    match lit.fade {
        Some(fade) => {
            let bottom = lit.color.with_alpha(lit.color.a * fade.clamp(0.0, 1.0) as f32);
            ctx.set_gradient(Gradient::new_linear((bounds.x0, bounds.y0), (bounds.x0, bounds.y1)).with_stops([color(lit.color), color(bottom)]));
        }
        None => ctx.set_color(color(lit.color)),
    }
    if let Some((r, radius)) = drawn.rounded {
        let inset = drawn.width + width / 2.0;
        let mut line = rounded(r.inflate(-inset, -inset), (radius - inset).max(0.0));
        line.close_path();
        ctx.set_stroke(Stroke::new(width));
        ctx.stroke_path(&line);
        return;
    }
    ctx.push_clip_layer(&drawn.fill);
    ctx.push_group();
    ctx.set_stroke(Stroke::new((drawn.width + width) * 2.0).with_join(Join::Round));
    ctx.stroke_path(&drawn.fill);
    if drawn.width > 0.0 {
        ctx.push_blend_layer(BlendMode::new(Mix::Normal, Compose::DestOut));
        ctx.set_color(color(Rgba::BLACK));
        ctx.set_stroke(Stroke::new(drawn.width * 2.0).with_join(Join::Round));
        ctx.stroke_path(&drawn.fill);
        ctx.pop_layer();
    }
    ctx.pop_layer();
    ctx.pop_layer();
}

fn rounded(r: Rect, radius: f64) -> BezPath {
    RoundedRect::from_rect(r, radius.max(0.0)).to_path(0.1)
}

/// The body `node` fills, which a compositor blurs behind (a card, a band, a
/// box), as the outline it is drawn on at scale 1 in scene pixels. `None`
/// for a clear fill and for anything that is not a body: text, pictures,
/// casts, rims, lines.
pub fn glass(node: &crate::scene::Node) -> Option<BezPath> {
    let paint = match &node.paint {
        Paint::Faded { paint, .. } => &**paint,
        paint => paint,
    };
    let clear = |c: &Rgba| c.to_u8()[3] == 0;
    let b = node.bounds;
    let rect = Rect::new(b.x as f64, b.y as f64, b.right() as f64, b.bottom() as f64);
    let drawn = |fit: &Fit| {
        let g = Grid::fit(Affine::IDENTITY, node.transform, 1.0, fit);
        g.lift * g.drawn(&fit.outline).fill
    };
    match paint {
        Paint::Rect { fill, radius } if !clear(fill) => Some(node.transform * rounded(rect, *radius as f64)),
        Paint::Framed { fill, radius, width, .. } if !clear(fill) => {
            Some(drawn(&Fit { outline: Outline::Box { rect, radius: *radius as f64, border: *width as f64 }, snap: Snap::Edges }))
        }
        Paint::Outlined { fit, fill, .. } if !clear(fill) => Some(drawn(fit)),
        Paint::Face { from, to, radius, .. } if !clear(from) || !clear(to) => Some(node.transform * rounded(rect, *radius as f64)),
        Paint::Shape { fill: Some((path, ink)), .. } if !clear(ink) => Some(node.transform * path.clone()),
        _ => None,
    }
}

/// A node's box where it lands, when its transform is a translation (or
/// nothing); `None` for anything that scales, rotates or skews it.
fn drawn_box(bounds: IRect, transform: Affine) -> Option<IRect> {
    let [a, b, c, d, e, f] = transform.as_coeffs();
    if a != 1.0 || b != 0.0 || c != 0.0 || d != 1.0 {
        return None;
    }
    let (dx, dy) = (e.floor() as i32, f.floor() as i32);
    let (ex, ey) = (i32::from(e.fract() != 0.0), i32::from(f.fract() != 0.0));
    Some(IRect::new(bounds.x + dx, bounds.y + dy, bounds.w + ex, bounds.h + ey))
}

/// The coverage curve for an ink of `luma` (in 256ths). vello_cpu blends in sRGB-encoded values,
/// as cairo does, so a pixel half covered by light ink on a dark card gives
/// off far less than half the light, and the antialiased edges of light
/// text fall away: stems read a pixel thin. The edges are lifted by a gamma
/// that grows with how light the ink looks (its luma), up to 1.8 for white,
/// the value macOS and Skia settle on, so muted words on a dark card keep
/// their weight too; black ink, which that blend already renders full, keeps
/// its coverage as drawn. A fully covered pixel stays fully covered either
/// way, so hinted stems stay as sharp.
fn coverage_lift(luma: u8) -> [u8; 256] {
    let exponent = 1.0 / (1.0 + 0.8 * f32::from(luma) / 255.0);
    std::array::from_fn(|a| ((a as f32 / 255.0).powf(exponent) * 255.0).round() as u8)
}

fn luma([r, g, b]: [u8; 3]) -> u8 {
    (0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)).round() as u8
}

fn color(c: Rgba) -> AlphaColor<Srgb> {
    let [r, g, b, a] = c.to_u8();
    AlphaColor::from_rgba8(r, g, b, a)
}

#[cfg(test)]
mod tests {
    use super::{Renderer, coverage_lift, fits, one_to_one};
    use crate::scene::{Paint, Scene};
    use fs_types::IRect;
    use fs_theme::color::Rgba;
    use vello_cpu::kurbo::{Affine, Rect};

    /// A glow drawn from its cached pixmap lands within a step of the
    /// outlines filled in place, at 1x and at a fractional scale, and a
    /// scroll by whole pixels reuses the pixmap.
    #[test]
    fn a_cached_glow_draws_what_the_outlines_do() {
        let mut text = crate::text::Text::new();
        let style = crate::text::TextStyle {
            family: crate::text::Family::Generic(parley::GenericFamily::SansSerif),
            size: 16.0,
            weight: 600.0,
            tracking: 0.0,
            wdth: 100.0,
            wght: None,
        };
        let shaped = text.shape("Hide & Seek, But We STOLE", style);
        assert!(!shaped.glyphs.is_empty());
        for scale in [1.0, 1.25] {
            let draw = |cache: bool, shift: f64| {
                let mut scene = Scene::new(400, 40);
                let (w, h) = shaped.box_size();
                let paint = Paint::Glow { text: shaped.clone(), color: Rgba::BLACK.with_alpha(0.6), x: 0.0, y: 1.0, blur: 2.0 };
                let id = scene.add(IRect::new(20, 5, w + 6, h + 6), paint);
                scene.set_transform(id, Affine::translate((shift + 3.0, 3.0)));
                let mut r = Renderer::new(400, 40);
                r.set_scale(scale);
                r.caches.no_glow_cache = !cache;
                r.render(&scene, IRect::new(0, 0, 400, 40));
                (r.canvas().data_as_u8_slice().to_vec(), r.caches.glows.len())
            };
            for shift in [0.0, 7.0 / scale] {
                let (direct, _) = draw(false, shift);
                let (cached, entries) = draw(true, shift);
                assert_eq!(entries, 1);
                let worst = direct.iter().zip(&cached).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                assert!(worst <= 2, "scale {scale} shift {shift}: a channel off by {worst}");
            }
            // A marquee: the node cut to a viewport narrower than the line
            // and the line scrolled under it, drawn first at a narrower cut
            // so a pixmap sized to the bounds would be reused short.
            let (w, h) = shaped.box_size();
            let marquee = |r: &mut Renderer, cut: i32, scroll: f64| {
                let mut scene = Scene::new(400, 40);
                let paint = Paint::Glow { text: shaped.clone(), color: Rgba::BLACK.with_alpha(0.6), x: 0.0, y: 1.0, blur: 2.0 };
                let (bounds, clip) = (IRect::new(20, 5, cut, h + 6), IRect::new(20, 0, cut, 40));
                let id = scene.add(bounds, Paint::Rect { fill: Rgba::TRANSPARENT, radius: 0.0 });
                scene.update_with(id, bounds, paint, true, Affine::translate((3.0 - scroll, 3.0)), Some(clip));
                r.render(&scene, IRect::new(0, 0, 400, 40));
                r.canvas().data_as_u8_slice().to_vec()
            };
            // Half a pixel, on the cache's eighth-pixel grid at 1x and 1.25x.
            let (cut, scroll) = (w / 2, f64::from(w / 3) + 0.5);
            let mut direct = Renderer::new(400, 40);
            direct.set_scale(scale);
            direct.caches.no_glow_cache = true;
            let want = marquee(&mut direct, cut, scroll);
            let mut cached = Renderer::new(400, 40);
            cached.set_scale(scale);
            marquee(&mut cached, cut / 3, scroll);
            let got = marquee(&mut cached, cut, scroll);
            assert!(want.iter().any(|v| *v > 0), "the marquee drew nothing");
            let worst = want.iter().zip(&got).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
            assert!(worst <= 2, "scale {scale} marquee: a channel off by {worst}");
        }
    }

    #[test]
    fn a_box_at_a_fractional_scale_keeps_a_one_pixel_border_and_lips_that_thin_round_the_arc() {
        // x 17 lands at 21.25: unsnapped, the border spreads over two pixels.
        let (x, y, w, h) = (17, 13, 61, 41);
        let mut scene = Scene::new(100, 70);
        let border = Rgba::BLACK.with_alpha(0.75);
        scene.add(IRect::new(x, y, w, h), Paint::Framed { fill: Rgba::hex(0x18181b), radius: 8.0, border, width: 1.0 });
        // The card's own lips in light: top, bottom and the two sides.
        let lip = |a: f32| Rgba::WHITE.with_alpha(a);
        let lips = vec![(0.0, 1.0, lip(0.3)), (0.0, -1.0, lip(0.2)), (1.0, 0.0, lip(0.07)), (-1.0, 0.0, lip(0.07))];
        scene.add(IRect::new(x, y, w, h), Paint::Lips { radius: 8.0, border: 1.0, lips });
        let mut r = Renderer::new(100, 70);
        r.set_scale(1.25);
        r.render(&scene, IRect::new(0, 0, 100, 70));
        let (cw, _) = r.pixels();
        let data = r.canvas().data_as_u8_slice().to_vec();
        let px = |x: i32, y: i32| {
            let i = ((y * cw + x) * 4) as usize;
            [data[i], data[i + 1], data[i + 2], data[i + 3]]
        };
        // The left edge: one opaque border pixel, one lit, then the fill.
        let (left, mid) = (21, 40);
        assert_eq!(px(left - 1, mid)[3], 0, "nothing outside the box");
        assert_eq!(px(left, mid)[3], 255);
        assert!(px(left + 1, mid)[0] > px(left + 2, mid)[0]);
        assert_eq!(px(left + 2, mid), px(left + 6, mid), "the fill starts two pixels in");
        // The top: one border row, one lit row, then the fill.
        let (top, col) = (16, 50);
        assert_eq!(px(col, top - 1)[3], 0);
        assert_eq!(px(col, top)[3], 255);
        let (lit, fill) = (px(col, top + 1)[0], px(col, top + 2)[0]);
        assert!(lit > fill + 40, "the lip is lit: {lit} over {fill}");
        assert_eq!(px(col, top + 2), px(col, top + 8), "one row deep");
        // Round the top-right arc nothing is lit past the top lip: the two
        // lips meeting there each thin out along it rather than both
        // running its whole length.
        let right = super::scaled(x + w, 1.25);
        let arc = (top..top + 12).flat_map(|yy| (right - 12..right).map(move |xx| (xx, yy))).map(|(xx, yy)| px(xx, yy)[0]).max().unwrap();
        assert!(arc <= lit + 2, "the arc {arc} past a lip {lit}");
    }

    /// Casts clipped to their reach less their card's fill land within
    /// three steps of 255 of casts cut out of a layer by it (the layer
    /// rounds each cast into it, its cut and its composite), and a join,
    /// which keeps the layer, on the same pixels.
    #[test]
    fn casts_clipped_to_their_reach_draw_what_a_layer_cut_does() {
        use crate::scene::{Cast, Fit, Joined, Outline, Snap};
        use crate::paint::shoulders::Walls;
        let layers = vec![
            Cast { x: 0.0, y: 4.0, blur: 12.0, spread: -2.0, color: Rgba::BLACK.with_alpha(0.3) },
            Cast { x: 0.0, y: 1.0, blur: 3.0, spread: 1.0, color: Rgba::BLACK.with_alpha(0.2) },
        ];
        let card = Rect::new(0.0, 0.0, 60.0, 40.0);
        let join = Joined { size: (60.0, 40.0), radius: 10.0, border: 1.0, attach: 0.3, near_inset: 0.0, walls: Walls::NONE };
        for outline in [Outline::Box { rect: card, radius: 10.0, border: 1.0 }, Outline::Join(join)] {
            for scale in [1.0, 1.25] {
                // A toast's stack scales its cards about an edge.
                for at in [Affine::translate((30.0, 25.0)), Affine::translate((31.5, 26.0)) * Affine::scale(0.95)] {
                    let draw = |clip: bool| {
                        let mut scene = Scene::new(120, 100);
                        let cutout = Fit { outline, snap: Snap::Edges };
                        let id = scene.add(IRect::new(0, 0, 120, 100), Paint::Casts { rect: card, radius: 10.0, layers: layers.clone(), cutout });
                        scene.set_transform(id, at);
                        let mut r = Renderer::new(120, 100);
                        r.set_scale(scale);
                        r.caches.no_cast_clip = !clip;
                        r.render(&scene, IRect::new(0, 0, 120, 100));
                        r.canvas().data_as_u8_slice().to_vec()
                    };
                    let (layer, clip) = (draw(false), draw(true));
                    assert!(layer.iter().any(|v| *v > 0), "the casts drew nothing");
                    let worst = layer.iter().zip(&clip).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                    assert!(worst <= 3, "{outline:?} at {scale} under {at:?}: a channel off by {worst}");
                }
            }
        }
    }

    /// A card's casts drawn from their sampled pixmap land within a step
    /// of the casts worked out in place, faded and at a fraction of a
    /// pixel, the first frame and from the cache the next.
    #[test]
    fn cached_casts_draw_what_the_blurs_do() {
        use crate::scene::{Cast, Fit, Outline, Snap};
        let card = Rect::new(0.0, 0.0, 60.0, 40.0);
        let cutout = Fit { outline: Outline::Box { rect: card, radius: 10.0, border: 1.0 }, snap: Snap::Edges };
        for scale in [1.0, 1.25] {
            for fade in [1.0_f32, 0.4] {
                let layers = vec![
                    Cast { x: 0.0, y: -6.0, blur: 24.5, spread: 0.0, color: Rgba::BLACK.with_alpha(0.12 * fade) },
                    Cast { x: 0.0, y: 6.0, blur: 10.0, spread: 0.0, color: Rgba::BLACK.with_alpha(0.19 * fade) },
                ];
                for at in [Affine::translate((40.0, 35.0)), Affine::translate((41.3, 35.6)) * Affine::scale(0.95)] {
                    let draw = |r: &mut Renderer| {
                        let mut scene = Scene::new(140, 120);
                        let id = scene.add(IRect::new(0, 0, 140, 120), Paint::Casts { rect: card, radius: 10.0, layers: layers.clone(), cutout });
                        scene.set_transform(id, at);
                        r.render(&scene, IRect::new(0, 0, 140, 120));
                        r.canvas().data_as_u8_slice().to_vec()
                    };
                    let mut direct = Renderer::new(140, 120);
                    direct.set_scale(scale);
                    direct.caches.no_cast_cache = true;
                    let want = draw(&mut direct);
                    let mut cached = Renderer::new(140, 120);
                    cached.set_scale(scale);
                    super::BLURS.take();
                    assert!(want.iter().any(|v| *v > 0), "the casts drew nothing");
                    for pass in ["made", "cached"] {
                        let got = draw(&mut cached);
                        assert_eq!(super::BLURS.with_borrow(|b| b.made.len()), layers.len(), "{pass}: one pixmap a layer");
                        let worst = want.iter().zip(&got).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                        assert!(worst <= 2, "{pass} at scale {scale} fade {fade} under {at:?}: a channel off by {worst}");
                    }
                }
            }
        }
    }

    /// A whole surface's first damage comes down to what its nodes draw
    /// into: a node's box and where its transform puts it, and nothing of
    /// an empty scene.
    #[test]
    fn a_rects_extent_is_what_its_nodes_reach() {
        let whole = IRect::new(0, 0, 400, 300);
        let mut scene = Scene::new(400, 300);
        let r = Renderer::new(400, 300);
        assert_eq!(r.extent(&scene, whole), None);
        let id = scene.add(IRect::new(100, 80, 50, 40), Paint::Rect { fill: Rgba::BLACK, radius: 0.0 });
        assert_eq!(r.extent(&scene, whole), Some(IRect::new(99, 79, 52, 42)));
        scene.set_transform(id, Affine::translate((200.0, 0.0)));
        let moved = r.extent(&scene, whole).expect("a node in the rect");
        assert!(moved.contains(&IRect::new(100, 80, 250, 40)) && moved.right() <= 353, "{moved:?}");
        assert_eq!(r.extent(&scene, IRect::new(0, 200, 400, 100)), None);
    }

    /// A card longer than its casts' blur changes along its sides draws
    /// them from a short rect's pixmap with its middle repeated, within a
    /// step of a pixmap worked out for the whole card.
    #[test]
    fn long_casts_stretch_a_short_blur() {
        use crate::scene::{Cast, Fit, Outline, Snap};
        let layers = vec![
            Cast { x: 0.0, y: 1.0, blur: 3.0, spread: 0.0, color: Rgba::BLACK.with_alpha(0.3) },
            Cast { x: 0.0, y: 6.0, blur: 10.0, spread: -2.0, color: Rgba::BLACK.with_alpha(0.19) },
            Cast { x: 0.0, y: -6.0, blur: 24.5, spread: 0.0, color: Rgba::BLACK.with_alpha(0.12) },
        ];
        for scale in [1.0, 1.25] {
            for (w, h) in [(300.0, 200.0), (300.4, 200.7), (260.0, 30.0)] {
                let card = Rect::new(0.0, 0.0, w, h);
                let cutout = Fit { outline: Outline::Box { rect: card, radius: 10.0, border: 1.0 }, snap: Snap::Edges };
                let draw = |r: &mut Renderer| {
                    let mut scene = Scene::new(400, 300);
                    let id = scene.add(IRect::new(0, 0, 400, 300), Paint::Casts { rect: card, radius: 10.0, layers: layers.clone(), cutout });
                    scene.set_transform(id, Affine::translate((40.3, 35.6)));
                    r.render(&scene, IRect::new(0, 0, 400, 300));
                    r.canvas().data_as_u8_slice().to_vec()
                };
                let mut whole = Renderer::new(400, 300);
                whole.set_scale(scale);
                whole.caches.no_cast_stretch = true;
                super::BLURS.take();
                let mut cached = Renderer::new(400, 300);
                cached.set_scale(scale);
                let want = draw(&mut whole);
                super::BLURS.take();
                let got = draw(&mut cached);
                assert!(want.iter().any(|v| *v > 0), "the casts drew nothing");
                let worst = want.iter().zip(&got).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                assert!(worst <= 1, "{w}x{h} at scale {scale}: a channel off by {worst}");
                // The sharp cast's pixmap for the whole card, and the short one it came from.
                let sharp: Vec<f64> = super::BLURS.with_borrow(|b| b.made.keys().filter(|k| f32::from_bits(k.3) == 1.5).map(|k| f64::from_bits(k.0)).collect());
                assert!(sharp.len() == 2 && sharp.iter().any(|v| *v < 100.0), "{w}x{h} at scale {scale}: made {sharp:?} wide");
            }
        }
    }

    /// A card hanging off a bar 40 high starts its shape a border above
    /// the line's far side, at 39: 48.75 pixels at 1.25. Attached, its near
    /// edge lands on row 49 with the bar's line and its fill starts past
    /// that row rather than a quarter into it, drawn whole or through a
    /// damage band starting at row 48, and with the deform stretching it
    /// from that edge.
    #[test]
    fn an_attached_join_leaves_the_lines_row_to_the_bar() {
        use crate::scene::{Fit, Joined, Outline, Snap};
        use crate::paint::shoulders::Walls;
        let fill = Rgba::hex(0x18181b);
        let draw = |attach: f64, near_inset: f64, stretch: f64, damage: IRect| {
            let mut scene = Scene::new(100, 100);
            let join = Joined { size: (60.0, 40.0), radius: 10.0, border: 1.0, attach, near_inset, walls: Walls::NONE };
            let fit = Fit { outline: Outline::Join(join), snap: Snap::Edges };
            let id = scene.add(IRect::new(0, 0, 100, 100), Paint::Outlined { fit, fill, border: Rgba::BLACK, near: Rgba::TRANSPARENT, lit: None });
            scene.set_transform(id, Affine::translate((20.0, 39.0)) * Affine::scale_non_uniform(1.0, stretch));
            let mut r = Renderer::new(100, 100);
            r.set_scale(1.25);
            r.render(&scene, damage);
            let (cw, _) = r.pixels();
            let data = r.canvas().data_as_u8_slice().to_vec();
            move |y: i32| data[((y * cw + 62) * 4 + 3) as usize]
        };
        let whole = IRect::new(0, 0, 100, 100);
        for (stretch, damage) in [(1.0, whole), (1.02, whole), (1.02, IRect::new(0, 39, 100, 61))] {
            let on = draw(1.0, 0.0, stretch, damage);
            assert_eq!(on(49), 0, "stretch {stretch} damage {damage:?}: the fill reaches into the line's row");
            assert_eq!(on(51), 255, "stretch {stretch} damage {damage:?}");
        }
        let off = draw(0.0, 4.0, 1.0, whole);
        assert!((52..57).any(|y| off(y) > 0 && off(y) < 255), "a card off the line keeps its fractional place");
    }

    /// A box's lit line, stroked straight, lands on the band the layered
    /// cut leaves inside its border, faded or not.
    #[test]
    fn a_boxs_lit_line_is_the_band_inside_its_border() {
        use super::{Drawn, Pixmap, RenderContext, Resources, lit_line, rounded};
        use crate::scene::LitLine;
        for fade in [None, Some(0.0)] {
            let lit = LitLine { color: Rgba::WHITE.with_alpha(0.3), width: 1.0, fade };
            let draw = |boxed: bool| {
                let (r, radius) = (Rect::new(10.0, 10.0, 290.0, 190.0), 15.0);
                let mut outer = rounded(r.inflate(-0.5, -0.5), radius - 0.5);
                outer.close_path();
                let drawn = Drawn { fill: rounded(r, radius), outer, near: None, width: 1.0, rounded: boxed.then_some((r, radius)) };
                let mut ctx = RenderContext::new(300, 200);
                lit_line(&mut ctx, &drawn, 1.0, &lit);
                ctx.flush();
                let mut px = Pixmap::new(300, 200);
                ctx.render(&mut px, &mut Resources::new());
                px.data_as_u8_slice().to_vec()
            };
            let worst = draw(true).iter().zip(&draw(false)).map(|(x, y)| (i32::from(*x) - i32::from(*y)).abs()).max();
            assert!(worst.is_some_and(|w| w <= 1), "fade {fade:?}: {worst:?} levels off the layered band");
        }
    }

    #[test]
    fn a_picture_made_at_the_canvas_scale_lands_on_whole_pixels() {
        let at = Affine::scale(1.25).then_translate((10.0, 4.0).into()) * Affine::translate((3.1, 2.0));
        assert_eq!(one_to_one(at, 1.25), Some((14.0, 7.0)));
        assert_eq!(one_to_one(at, 1.0), None);
        assert_eq!(one_to_one(Affine::rotate(0.1), 1.0), None);
    }

    #[test]
    fn a_thumbnail_fits_its_box_give_or_take_a_rounded_pixel() {
        let rect = Rect::new(10.0, 10.0, 110.0, 66.0);
        assert_eq!(fits(Affine::scale(1.25), rect, (125.0, 70.0)), Some((13.0, 13.0)));
        assert_eq!(fits(Affine::scale(1.25), rect, (124.0, 71.0)), Some((13.0, 13.0)));
        assert_eq!(fits(Affine::scale(1.25), rect, (100.0, 56.0)), None);
    }

    /// At 1.25 a picture placed 1:1 off a rounded corner reaches a pixel
    /// past its bounds' cover. Moving it, and repainting the box beside
    /// it, through the damage alone leaves what a whole draw does.
    #[test]
    fn a_partial_redraw_at_a_fractional_scale_matches_a_whole_one() {
        use crate::scene::Bitmap;
        let (w, h) = (120, 60);
        let picture = || Bitmap::from_rgba(26, 26, vec![200; 26 * 26 * 4]).at(1.25);
        let mut scene = Scene::new(w, h);
        // x 14 lands at 17.5, rounded to 18, and 26 pixels end on pixel
        // 43, one past the cover of x 14..34 (17..42). The box at x 35
        // starts on pixel 43.
        let pic = scene.add(IRect::new(14, 10, 20, 20), Paint::Picture { image: picture(), alpha: 1.0, radius: 0.0 });
        let beside = scene.add(IRect::new(35, 10, 20, 20), Paint::Rect { fill: Rgba::hex(0x204060), radius: 0.0 });
        let mut partial = Renderer::new(w as u16, h as u16);
        partial.set_scale(1.25);
        let draw = |r: &mut Renderer, scene: &mut Scene| {
            for rect in scene.take_damage() {
                r.render(scene, rect);
            }
        };
        draw(&mut partial, &mut scene);
        let whole = |scene: &Scene| {
            let mut r = Renderer::new(w as u16, h as u16);
            r.set_scale(1.25);
            r.render(scene, scene.size);
            r.canvas().data_as_u8_slice().to_vec()
        };
        scene.update_with(beside, IRect::new(35, 10, 20, 20), Paint::Rect { fill: Rgba::hex(0x406080), radius: 0.0 }, true, Affine::IDENTITY, None);
        draw(&mut partial, &mut scene);
        assert!(partial.canvas().data_as_u8_slice() == whole(&scene).as_slice(), "the box beside it cut the picture's last column");
        scene.update_with(pic, IRect::new(14, 32, 20, 20), Paint::Picture { image: picture(), alpha: 1.0, radius: 0.0 }, true, Affine::IDENTITY, None);
        draw(&mut partial, &mut scene);
        assert!(partial.canvas().data_as_u8_slice() == whole(&scene).as_slice(), "the picture left its last column behind");
    }

    #[test]
    fn light_ink_lifts_the_edges_and_dark_ink_keeps_them() {
        let white = coverage_lift(super::luma([255, 255, 255]));
        let black = coverage_lift(super::luma([0, 0, 0]));
        assert_eq!((white[0], white[255]), (0, 255));
        assert!(white[64] > 100, "a quarter covered pixel under white ink: {}", white[64]);
        assert!((0..256).all(|a| black[a] as usize == a));
        assert!(white.windows(2).all(|w| w[0] <= w[1]));
    }
}
