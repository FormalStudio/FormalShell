//! The controller as a picture: `render` draws the lit model at the
//! surface's own scale, and the picture is kept until the pad, the camera
//! or the theme changes what it shows.
//!
//! The pad is ink on the card. A dark card carries a white pad with dark
//! controls, a light card a graphite one with pale controls, so the shell
//! and its controls stand apart in both and the shaded back stays clear of
//! the card it sits on.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use fs_pad::{Kind, PadState};
use fs_theme::color::Rgba;
use fs_theme::palette::ColorRole;
use fs_theme::theme::Mode;
use vello_cpu::kurbo::Rect;

use super::model;
use super::render::{self, Camera, Frame, Palette, Scratch, Tone};
use crate::scene::Bitmap;
use crate::ui::{Cx, Hit, HitWhat, On, Widget, irect};

/// The picture's width to its height at most: the widest either pad
/// draws, lying flat under the default camera.
const ASPECT: f64 = 1.85;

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
    palette: Palette,
}

#[derive(Default)]
struct Kept {
    scratch: Scratch,
    last: Option<(Key, Bitmap)>,
}

thread_local! {
    static KEPT: RefCell<Kept> = RefCell::default();
}

/// The last render's triangles and its time, for `controller status`.
static DRAWN: AtomicU64 = AtomicU64::new(0);
static BUILD_US: AtomicU64 = AtomicU64::new(0);

pub fn last_draw() -> (u64, u64) {
    (DRAWN.load(Ordering::Relaxed), BUILD_US.load(Ordering::Relaxed))
}

fn rgb(c: Rgba) -> [f32; 3] {
    [c.r, c.g, c.b]
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
}

/// The pad's materials off the card, its ink and the wallpaper's colour.
fn palette(card: [f32; 3], ink: [f32; 3], primary: [f32; 3], light: bool) -> Palette {
    let at = |t: f32| mix(card, ink, t);
    let active = Tone { shade: mix(primary, [0.0; 3], 0.35), lit: primary, shine: mix(primary, [1.0; 3], 0.6) };
    if light {
        Palette {
            shell: Tone { shade: at(0.97), lit: at(0.78), shine: at(0.45) },
            trim: Tone { shade: at(0.66), lit: at(0.34), shine: at(0.16) },
            control: Tone { shade: at(0.62), lit: at(0.28), shine: at(0.12) },
            active,
            glow: at(0.3),
            marks: MARKS,
            touch: primary,
        }
    } else {
        Palette {
            shell: Tone { shade: at(0.30), lit: at(0.93), shine: [1.0; 3] },
            trim: Tone { shade: at(0.06), lit: at(0.30), shine: at(0.75) },
            control: Tone { shade: at(0.07), lit: at(0.34), shine: at(0.8) },
            active,
            glow: at(0.5),
            marks: MARKS,
            touch: primary,
        }
    }
}

impl Widget for View3d {
    fn measure(&self, _cx: &mut Cx, avail: f64) -> (f64, f64) {
        (avail, self.height)
    }

    fn paint(&self, cx: &mut Cx, inner: Rect, path: &str) {
        let colors = &cx.theme.colors;
        let palette = palette(rgb(colors.get(ColorRole::Card)), rgb(colors.get(ColorRole::Foreground)), rgb(colors.get(ColorRole::Primary)), colors.mode == Mode::Light);
        let wide = inner.width().min(inner.height() * ASPECT);
        let px = |v: f64| ((v * self.raster).round() as usize).clamp(1, u16::MAX as usize);
        let key = Key { kind: self.kind, state: self.state.clone(), lightbar: self.lightbar, camera: self.camera, size: (px(wide), px(inner.height())), palette };
        let picture = KEPT.with_borrow_mut(|kept| {
            if let Some((_, picture)) = kept.last.as_ref().filter(|(k, _)| *k == key) {
                return picture.clone();
            }
            let start = Instant::now();
            let frame = Frame { kind: key.kind, state: &key.state, lightbar: key.lightbar, camera: key.camera, size: key.size };
            let (rgba, sent) = render::render(&mut kept.scratch, model::for_kind(key.kind), &frame, &key.palette);
            DRAWN.store(sent as u64, Ordering::Relaxed);
            BUILD_US.store(start.elapsed().as_micros() as u64, Ordering::Relaxed);
            let picture = Bitmap::from_premultiplied(key.size.0 as u16, key.size.1 as u16, rgba).at(self.raster);
            kept.last = Some((key, picture.clone()));
            picture
        });

        let at = ((inner.x0 + (inner.width() - wide) / 2.0).round() as i32, inner.y0.round() as i32);
        let alpha = cx.alpha;
        let mut p = cx.painter(path);
        p.image(&picture, at, alpha);
        let last = p.last();
        p.finish();
        cx.done(last);
        cx.hit(Hit { rect: irect(inner), path: path.into(), on: Some(self.on.clone()), tip: None, stop: None, what: HitWhat::Drag });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luma(c: [f32; 3]) -> f32 {
        0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
    }

    #[test]
    fn the_shell_its_controls_and_the_card_stand_apart_in_both_modes() {
        let primary = [0.4, 0.6, 1.0];
        for (card, ink, light) in [([0.11; 3], [0.96; 3], false), ([1.0; 3], [0.1; 3], true)] {
            let p = palette(card, ink, primary, light);
            assert!((luma(p.shell.lit) - luma(p.control.lit)).abs() > 0.4, "light {light}: the controls read on the shell");
            assert!((luma(p.shell.lit) - luma(card)).abs() > 0.4, "light {light}: the lit shell reads on the card");
            assert!((luma(p.shell.shade) - luma(card)).abs() > 0.15, "light {light}: the shaded back reads on the card");
            assert!(luma(p.shell.lit) > luma(p.shell.shade) && luma(p.control.lit) > luma(p.control.shade), "light {light}: the lit side is the brighter one");
        }
    }
}
