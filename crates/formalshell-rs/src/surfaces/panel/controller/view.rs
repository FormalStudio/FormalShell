//! The controller as a picture: `render` draws the lit model at the
//! surface's own scale into pixels kept between frames, cut into tiles so
//! a frame that moved one stick replaces the tiles under it and damages
//! nothing else.
//!
//! The pad wears its own colours on either card: white shells, a black
//! middle and bridge, dark controls, as the pads themselves are made. What
//! follows the card is the light. On a dark card the faces seen edge on
//! catch a rim of light and the black parts sit a step above the card; on a
//! light one the same faces fall into shade, which draws the white shell's
//! outline on the white card.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use fs_pad::{Kind, PadState};
use fs_theme::color::Rgba;
use fs_theme::palette::ColorRole;
use fs_theme::theme::Mode;
use vello_cpu::kurbo::Rect;

use super::model;
use super::raster::Span;
use super::render::{self, Camera, Frame, Palette, Scratch, Tone};
use crate::scene::Bitmap;
use crate::ui::{Cx, Hit, HitWhat, On, Widget, irect};

/// The picture's width to its height at most: the widest either pad
/// draws, lying flat under the default camera.
const ASPECT: f64 = 1.85;

/// A tile's side in logical pixels, at least.
const TILE: usize = 64;

/// A turn of the pad too small to move any of it a quarter of a pixel, in
/// radians: a pad lying still reads its sensors' noise as such turns, and
/// the picture holds through them.
const STILL: f32 = 0.0009;

/// The face buttons' symbols, in [`model::Mark`]'s order: green, red,
/// blue, yellow, pink.
const MARKS: [[f32; 3]; 5] = [[0.25, 0.75, 0.42], [0.90, 0.28, 0.30], [0.30, 0.55, 1.0], [0.90, 0.71, 0.13], [0.90, 0.40, 0.69]];

#[derive(Clone, Debug, PartialEq)]
pub struct View3d {
    pub kind: Kind,
    pub state: PadState,
    /// The lightbar's colour, which runs down the touchpad's sides.
    pub lightbar: Option<[u8; 3]>,
    pub camera: Camera,
    pub height: f64,
    /// The scale the card's surface draws at.
    pub raster: f64,
    pub on: On,
}

#[derive(Clone, PartialEq)]
struct Key {
    kind: Kind,
    state: PadState,
    lightbar: Option<[u8; 3]>,
    camera: Camera,
    size: (usize, usize),
    raster: f64,
    palette: Palette,
}

#[derive(Default)]
struct Kept {
    scratch: Scratch,
    key: Option<Key>,
    /// The picture, premultiplied RGBA.
    pixels: Vec<u8>,
    /// The picture again as tiles `step` pixels square, row by row.
    tiles: Vec<Bitmap>,
    step: usize,
}

thread_local! {
    static KEPT: RefCell<Kept> = RefCell::default();
}

/// The last frame's triangles and its time, then the same for the last
/// frame that drew the whole pad, for `controller status`.
static LAST: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub fn last_draw() -> [u64; 4] {
    [0, 1, 2, 3].map(|i| LAST[i].load(Ordering::Relaxed))
}

/// Lets go of the picture and the buffers it was drawn in.
pub fn release() {
    KEPT.with_borrow_mut(|kept| *kept = Kept::default());
}

fn rgb(c: Rgba) -> [f32; 3] {
    [c.r, c.g, c.b]
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

fn grey(v: f32) -> [f32; 3] {
    [v; 3]
}

/// The pad's materials for a card of this colour, with the wallpaper's
/// colour on whatever is held.
fn palette(card: [f32; 3], primary: [f32; 3], light: bool) -> Palette {
    let active = Tone { shade: [0, 1, 2].map(|i| primary[i] * 0.65), lit: primary, shine: [0, 1, 2].map(|i| primary[i] + (1.0 - primary[i]) * 0.6) };
    if light {
        Palette {
            shell: Tone { shade: grey(0.56), lit: grey(0.95), shine: grey(1.0) },
            trim: Tone { shade: grey(0.07), lit: grey(0.24), shine: grey(0.62) },
            control: Tone { shade: grey(0.13), lit: grey(0.36), shine: grey(0.74) },
            active,
            glow: grey(0.74),
            marks: MARKS,
            touch: primary,
            rim: -0.38,
        }
    } else {
        // Black plastic a step above the card, or the middle of the pad
        // reads as a hole in it.
        let floor = luma(card) + 0.035;
        Palette {
            shell: Tone { shade: grey(0.38), lit: grey(0.95), shine: grey(1.0) },
            trim: Tone { shade: grey(floor), lit: grey(floor + 0.16), shine: grey(0.66) },
            control: Tone { shade: grey(floor + 0.04), lit: grey(floor + 0.27), shine: grey(0.8) },
            active,
            glow: grey(0.5),
            marks: MARKS,
            touch: primary,
            rim: 0.2,
        }
    }
}

/// The side of a tile in pixels at `scale`: the fewest logical pixels past
/// [`TILE`] that are a whole number of device pixels, so every tile starts
/// on one. Wayland's fractional scales are 120ths.
fn tile_step(scale: f64) -> usize {
    let k = (scale * 120.0).round().max(1.0) as usize;
    let (mut a, mut b) = (k, 120);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let logical = 120 / a;
    logical * TILE.div_ceil(logical) * k / 120
}

impl Kept {
    /// The tiles `span` of the picture touches, cut again from the pixels;
    /// all of them when the picture's size or scale changed.
    fn cut(&mut self, size: (usize, usize), raster: f64, span: Span, whole: bool) {
        let step = tile_step(raster);
        let (cols, rows) = (size.0.div_ceil(step), size.1.div_ceil(step));
        let whole = whole || step != self.step || self.tiles.len() != cols * rows;
        if whole {
            self.tiles.clear();
            self.step = step;
        }
        for row in 0..rows {
            for col in 0..cols {
                let (x0, y0) = (col * step, row * step);
                let (x1, y1) = ((x0 + step).min(size.0), (y0 + step).min(size.1));
                if !whole && (span[0] >= x1 || span[2] <= x0 || span[1] >= y1 || span[3] <= y0) {
                    continue;
                }
                let mut rgba = Vec::with_capacity((x1 - x0) * (y1 - y0) * 4);
                for y in y0..y1 {
                    rgba.extend_from_slice(&self.pixels[(y * size.0 + x0) * 4..(y * size.0 + x1) * 4]);
                }
                let tile = Bitmap::from_premultiplied((x1 - x0) as u16, (y1 - y0) as u16, rgba).at(raster);
                if whole {
                    self.tiles.push(tile);
                } else {
                    self.tiles[row * cols + col] = tile;
                }
            }
        }
    }
}

impl Widget for View3d {
    fn measure(&self, _cx: &mut Cx, avail: f64) -> (f64, f64) {
        (avail, self.height)
    }

    fn paint(&self, cx: &mut Cx, inner: Rect, path: &str) {
        let colors = &cx.theme.colors;
        let palette = palette(rgb(colors.get(ColorRole::Card)), rgb(colors.get(ColorRole::Primary)), colors.mode == Mode::Light);
        let wide = inner.width().min(inner.height() * ASPECT);
        let px = |v: f64| ((v * self.raster).round() as usize).clamp(1, u16::MAX as usize);
        let mut state = self.state.clone();
        KEPT.with_borrow(|kept| {
            if let Some(drawn) = kept.key.as_ref().map(|k| k.state.orientation).filter(|_| state.has_motion) {
                let now = state.orientation;
                // Half the angle between two turns this close is the distance between their quaternions, of either sign.
                let apart = |sign: f32| [now.w - sign * drawn.w, now.x - sign * drawn.x, now.y - sign * drawn.y, now.z - sign * drawn.z].iter().map(|d| d * d).sum::<f32>();
                if apart(1.0).min(apart(-1.0)) < (STILL / 2.0) * (STILL / 2.0) {
                    state.orientation = drawn;
                }
            }
        });
        let key = Key { kind: self.kind, state, lightbar: self.lightbar, camera: self.camera, size: (px(wide), px(inner.height())), raster: self.raster, palette };
        let (tiles, step, cols) = KEPT.with_borrow_mut(|kept| {
            if kept.key.as_ref() != Some(&key) {
                let start = Instant::now();
                let frame = Frame { kind: key.kind, state: &key.state, lightbar: key.lightbar, camera: key.camera, size: key.size };
                let resized = kept.pixels.len() != key.size.0 * key.size.1 * 4;
                let whole = model::for_kind(key.kind).parts.iter().map(|p| p.triangles.len()).sum::<usize>();
                let drawn = render::render(&mut kept.scratch, model::for_kind(key.kind), &frame, &key.palette, &mut kept.pixels);
                kept.cut(key.size, key.raster, drawn.changed, resized);
                let cost = [drawn.triangles as u64, start.elapsed().as_micros() as u64];
                for (at, v) in cost.into_iter().enumerate() {
                    LAST[at].store(v, Ordering::Relaxed);
                    if drawn.triangles >= whole {
                        LAST[at + 2].store(v, Ordering::Relaxed);
                    }
                }
                kept.key = Some(key.clone());
            }
            (kept.tiles.clone(), kept.step, key.size.0.div_ceil(kept.step.max(1)))
        });

        let at = ((inner.x0 + (inner.width() - wide) / 2.0).round() as i32, inner.y0.round() as i32);
        let alpha = cx.alpha;
        let logical = (step as f64 / self.raster).round() as i32;
        let mut p = cx.painter(path);
        for (i, tile) in tiles.iter().enumerate() {
            p.image(tile, (at.0 + (i % cols) as i32 * logical, at.1 + (i / cols) as i32 * logical), alpha);
        }
        let last = p.last();
        p.finish();
        cx.done(last);
        cx.hit(Hit { rect: irect(inner), path: path.into(), on: Some(self.on.clone()), tip: None, stop: None, what: HitWhat::Drag });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DARK: [f32; 3] = [0.11, 0.11, 0.118];
    const LIGHT: [f32; 3] = [1.0; 3];
    const PRIMARY: [f32; 3] = [0.4, 0.6, 1.0];

    #[test]
    fn the_shell_its_controls_and_the_card_stand_apart_in_both_modes() {
        for (card, light) in [(DARK, false), (LIGHT, true)] {
            let p = palette(card, PRIMARY, light);
            assert!(luma(p.shell.lit) > 0.9, "light {light}: the shell is white");
            assert!(luma(p.shell.lit) - luma(p.control.lit) > 0.4 && luma(p.shell.lit) - luma(p.trim.lit) > 0.4, "light {light}: the black parts read on the shell");
            assert!((luma(p.shell.shade) - luma(card)).abs() > 0.2, "light {light}: the shaded shell reads on the card");
            assert!(luma(p.trim.shade) != luma(card) && luma(p.control.shade) != luma(card), "light {light}: no black part is the card's own colour");
            assert!(luma(p.shell.lit) > luma(p.shell.shade) && luma(p.control.lit) > luma(p.control.shade), "light {light}: the lit side is the brighter one");
            // The outline is drawn away from the card: lighter than a dark one, darker than a light one.
            assert!(if light { p.rim < 0.0 } else { p.rim > 0.0 }, "light {light}: rim {}", p.rim);
        }
        assert!(luma(palette(DARK, PRIMARY, false).trim.shade) > luma(DARK), "black plastic sits above a dark card");
    }

    #[test]
    fn a_tile_starts_on_a_whole_pixel_at_every_scale() {
        for scale in [1.0, 1.25, 1.5, 1.6, 1.75, 2.0, 121.0 / 120.0] {
            let step = tile_step(scale);
            let logical = step as f64 / scale;
            assert!((logical - logical.round()).abs() < 1e-9 && logical >= TILE as f64, "scale {scale}: {step} px is {logical} logical");
        }
        assert_eq!((tile_step(1.0), tile_step(1.25), tile_step(1.6)), (64, 80, 104));
    }

    fn picture(kept: &mut Kept, kind: Kind, state: &PadState, camera: Camera, size: (usize, usize), light: bool) -> render::Drawn {
        let palette = palette(if light { LIGHT } else { DARK }, PRIMARY, light);
        let frame = Frame { kind, state, lightbar: None, camera, size };
        let resized = kept.pixels.len() != size.0 * size.1 * 4;
        let drawn = render::render(&mut kept.scratch, model::for_kind(kind), &frame, &palette, &mut kept.pixels);
        kept.cut(size, 1.25, drawn.changed, resized);
        drawn
    }

    #[test]
    fn a_moved_stick_replaces_only_the_tiles_under_it() {
        let size = (600, 330);
        let mut kept = Kept::default();
        let mut state = PadState::default();
        picture(&mut kept, Kind::DualSense, &state, Camera::default(), size, false);
        state.sticks[0] = [0.4, 0.0];
        picture(&mut kept, Kind::DualSense, &state, Camera::default(), size, false);
        let before = kept.tiles.clone();
        state.sticks[0] = [0.8, 0.2];
        let drawn = picture(&mut kept, Kind::DualSense, &state, Camera::default(), size, false);
        let replaced = before.iter().zip(&kept.tiles).filter(|(a, b)| !a.same_as(b)).count();
        assert!((1..=4).contains(&replaced), "{replaced} of {} tiles replaced", before.len());
        let [x0, y0, x1, y1] = drawn.changed;
        assert!((x1 - x0) * (y1 - y0) < size.0 * size.1 / 12, "the frame changed {:?}", drawn.changed);
        // The tiles put together are the picture.
        let cols = size.0.div_ceil(kept.step);
        for (i, tile) in kept.tiles.iter().enumerate() {
            let (x, y) = (i % cols * kept.step, i / cols * kept.step);
            let w = tile.pixmap.width() as usize;
            let top = &kept.pixels[(y * size.0 + x) * 4..(y * size.0 + x + w) * 4];
            assert_eq!(&tile.pixmap.data_as_u8_slice()[..w * 4], top, "tile {i}");
        }
    }

    /// Both pads under a turn of cameras on both cards, written to
    /// `crates/target/pad-views/` to be read:
    /// `just cargo test -p formalshell-rs pad_views -- --ignored`, then
    /// `dev/remote.sh pull crates/target/pad-views artifacts/pad-views`.
    /// Built with `--release` it prints what a whole frame costs.
    #[test]
    #[ignore = "writes pictures to be read"]
    fn pad_views() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/pad-views");
        std::fs::create_dir_all(&dir).unwrap();
        let size = (755usize, 408usize);
        let views = [("front", 0.0f32, 58.0f32), ("back", 0.0, -84.0), ("back34", 140.0, -35.0), ("top", 0.0, 86.0), ("below", 20.0, -50.0), ("rear", 180.0, 52.0), ("side", 70.0, 20.0), ("low", 0.0, 18.0)];
        let mut held = PadState::default();
        held.pressed[fs_pad::Control::South as usize] = true;
        held.sticks = [[0.9, -0.3], [-0.5, 0.7]];
        held.triggers = [0.3, 0.9];
        held.touches[0] = Some([0.3, 0.5]);
        for (kind, name) in [(Kind::DualSense, "dualsense"), (Kind::Xbox, "xbox")] {
            for light in [false, true] {
                let card = if light { LIGHT } else { DARK };
                let mode = if light { "light" } else { "dark" };
                let mut shots: Vec<(String, PadState, Camera)> =
                    views.iter().map(|(n, yaw, pitch)| (n.to_string(), PadState::default(), Camera { yaw: yaw.to_radians(), pitch: pitch.to_radians() })).collect();
                shots.push(("held".into(), held.clone(), Camera::default()));
                for (view, state, camera) in shots {
                    let mut kept = Kept::default();
                    picture(&mut kept, kind, &state, camera, size, light);
                    let mut img = image::RgbImage::new(size.0 as u32, size.1 as u32);
                    for (i, px) in kept.pixels.chunks_exact(4).enumerate() {
                        let a = px[3] as f32 / 255.0;
                        let c = [0, 1, 2].map(|k| (px[k] as f32 + card[k] * 255.0 * (1.0 - a)).round() as u8);
                        img.put_pixel((i % size.0) as u32, (i / size.0) as u32, image::Rgb(c));
                    }
                    img.save(dir.join(format!("{name}-{mode}-{view}.png"))).unwrap();
                }
            }
            let mut kept = Kept::default();
            let mut state = PadState { has_motion: true, ..PadState::default() };
            let mut whole = Vec::new();
            for i in 0..200 {
                state.orientation = fs_pad::math::Quat::from_axis_angle([0.0, 1.0, 0.0], i as f32 * 0.01);
                let start = Instant::now();
                let drawn = picture(&mut kept, kind, &state, Camera::default(), size, false);
                whole.push((start.elapsed().as_micros(), drawn.triangles));
            }
            let mut stick = Vec::new();
            for i in 0..200 {
                state.sticks[0] = [(i as f32 * 0.1).cos(), (i as f32 * 0.1).sin()];
                let start = Instant::now();
                picture(&mut kept, kind, &state, Camera::default(), size, false);
                stick.push(start.elapsed().as_micros());
            }
            whole.sort();
            stick.sort();
            println!("{name} at {}x{}: a turning pad {} us ({} triangles), a moving stick {} us, medians of 200", size.0, size.1, whole[100].0, whole[100].1, stick[100]);
        }
    }
}
