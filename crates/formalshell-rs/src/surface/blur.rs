//! The blur region a surface publishes through `ext_background_effect_v1`:
//! the bodies its scene fills (cards, bands, boxes), so the compositor blurs
//! behind those and nothing else, the casts, the transparent margins and the
//! scrims left out by construction rather than by an alpha mark.
//!
//! A rounded outline goes as one rect per logical row its span changes on,
//! each the part of the row the outline covers top to bottom, so the stair
//! stays inside the arc and is under a logical pixel deep.
//!
//! An empty region is sent as an empty `wl_region`, never a null one: both
//! mean no blur to the protocol, and a surface that has said so is told
//! apart from one that never spoke, which a compositor can fall back on.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::reexports::client::globals::GlobalList;
use smithay_client_toolkit::reexports::client::protocol::wl_compositor::WlCompositor;
use smithay_client_toolkit::reexports::client::protocol::wl_surface::WlSurface;
use smithay_client_toolkit::reexports::client::{Connection, Proxy, QueueHandle, WEnum};
use smithay_client_toolkit::reexports::protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1::{self, Capability, ExtBackgroundEffectManagerV1};
use smithay_client_toolkit::reexports::protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;
use vello_cpu::kurbo::{BezPath, PathEl, Point, Shape};

use super::{Dispatcher, Ignore};
use crate::scene::Scene;
use fs_types::IRect;

struct Manager {
    manager: ExtBackgroundEffectManagerV1,
    compositor: WlCompositor,
    caps: Caps,
}

static MANAGER: OnceLock<Option<Manager>> = OnceLock::new();

/// Every region published, by effect object: what `debug dump` reports.
static PUBLISHED: Mutex<BTreeMap<u32, (&'static str, Vec<IRect>)>> = Mutex::new(BTreeMap::new());

/// The capabilities the manager last sent.
#[derive(Clone, Default)]
pub struct Caps(Arc<AtomicU32>);

impl<D> Dispatch2<ExtBackgroundEffectManagerV1, D> for Caps {
    fn event(&self, _: &mut D, _: &ExtBackgroundEffectManagerV1, event: ext_background_effect_manager_v1::Event, _: &Connection, _: &QueueHandle<D>) {
        if let ext_background_effect_manager_v1::Event::Capabilities { flags } = event {
            let bits = match flags {
                WEnum::Value(v) => v.bits(),
                WEnum::Unknown(v) => v,
            };
            self.0.store(bits, Ordering::Relaxed);
        }
    }
}

/// Binds the manager where the compositor offers it, once per process.
pub fn bind<D: Dispatcher>(globals: &GlobalList, qh: &QueueHandle<D>) {
    MANAGER.get_or_init(|| {
        let caps = Caps::default();
        let manager = globals.bind(qh, 1..=1, caps.clone()).ok()?;
        let compositor = globals.bind(qh, 1..=4, Ignore).ok()?;
        Some(Manager { manager, compositor, caps })
    });
}

/// The manager, when the compositor offers blur through it.
fn offered() -> Option<&'static Manager> {
    MANAGER.get()?.as_ref().filter(|m| m.caps.0.load(Ordering::Relaxed) & Capability::Blur.bits() != 0)
}

/// One surface's effect object and the region it last sent.
pub struct Glass {
    effect: Option<ExtBackgroundEffectSurfaceV1>,
    sent: Option<Vec<IRect>>,
    own: Vec<IRect>,
}

impl Glass {
    pub fn new() -> Self {
        Self { effect: None, sent: None, own: Vec::new() }
    }

    /// The scene's bodies as the region to publish.
    pub fn take_scene(&mut self, scene: &Scene) {
        self.own = region(scene);
    }

    /// No body on the surface: it shows nothing.
    pub fn clear(&mut self) {
        self.own.clear();
    }

    /// Sets the region on `surface` for its next commit when it changed;
    /// true when it was set.
    pub fn publish<D: Dispatcher>(&mut self, name: &'static str, surface: &WlSurface, qh: &QueueHandle<D>) -> bool {
        let Some(m) = offered() else { return false };
        if self.sent.as_ref() == Some(&self.own) {
            return false;
        }
        let effect = self.effect.get_or_insert_with(|| m.manager.get_background_effect(surface, qh, Ignore));
        let region = m.compositor.create_region(qh, Ignore);
        for r in &self.own {
            region.add(r.x, r.y, r.w, r.h);
        }
        effect.set_blur_region(Some(&region));
        region.destroy();
        if let Ok(mut map) = PUBLISHED.lock() {
            map.insert(effect.id().protocol_id(), (name, self.own.clone()));
        }
        self.sent = Some(self.own.clone());
        true
    }
}

impl Default for Glass {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Glass {
    fn drop(&mut self) {
        if let Some(effect) = self.effect.take() {
            if let Ok(mut map) = PUBLISHED.lock() {
                map.remove(&effect.id().protocol_id());
            }
            effect.destroy();
        }
    }
}

/// `debug dump`'s `blurRegions`: whether the compositor offers blur, and
/// each surface's published region in its own logical pixels.
pub fn report() -> Value {
    let surfaces: Vec<Value> = PUBLISHED
        .lock()
        .map(|map| map.values().map(|(name, rects)| json!({"surface": name, "rects": rects})).collect())
        .unwrap_or_default();
    json!({"offered": offered().is_some(), "surfaces": surfaces})
}

/// The bodies `scene` fills, as rects in its own pixels.
pub fn region(scene: &Scene) -> Vec<IRect> {
    let mut out = Vec::new();
    for node in scene.nodes() {
        let Some(path) = crate::render::glass(node) else { continue };
        let clip = node.clip.map_or(scene.size, |c| c.intersect(&scene.size));
        let b = path.bounding_box();
        let bounds = IRect::new(b.x0.ceil() as i32, b.y0.ceil() as i32, 0, 0);
        let bounds = IRect { w: b.x1.floor() as i32 - bounds.x, h: b.y1.floor() as i32 - bounds.y, ..bounds }.intersect(&clip);
        // A box inside a body already taken (a row on its card) adds nothing.
        if bounds.is_empty() || out.iter().any(|r: &IRect| r.contains(&bounds)) {
            continue;
        }
        strips(&path, clip, &mut out);
    }
    out
}

/// How far inside a row its top and bottom are read, so a row is never
/// read on the line an edge ends on.
const EDGE: f64 = 1.0 / 64.0;

/// `path`'s even-odd fill inside `clip` as rects, each row the part its
/// outline covers along both its top and its bottom, rows with the same
/// spans merged.
fn strips(path: &BezPath, clip: IRect, out: &mut Vec<IRect>) {
    let mut segments: Vec<(Point, Point)> = Vec::new();
    let (mut start, mut last) = (Point::ZERO, Point::ZERO);
    vello_cpu::kurbo::flatten(path.iter(), 0.1, |el| match el {
        PathEl::MoveTo(p) => {
            if last != start {
                segments.push((last, start));
            }
            (start, last) = (p, p);
        }
        PathEl::LineTo(p) => {
            segments.push((last, p));
            last = p;
        }
        PathEl::ClosePath => {
            segments.push((last, start));
            last = start;
        }
        _ => {}
    });
    if last != start {
        segments.push((last, start));
    }
    let b = path.bounding_box();
    let top = (b.y0.floor() as i32).max(clip.y);
    let bottom = (b.y1.ceil() as i32).min(clip.bottom());
    if bottom <= top {
        return;
    }
    let rows = (bottom - top) as usize;
    // Each row's crossings along its top line and its bottom line.
    let mut at: Vec<[Vec<f64>; 2]> = vec![[Vec::new(), Vec::new()]; rows];
    for (a, c) in segments {
        if a.y == c.y {
            continue;
        }
        let (lo, hi) = (a.y.min(c.y), a.y.max(c.y));
        let first = ((lo.floor() as i32).max(top) - top) as usize;
        let last = ((hi.ceil() as i32).min(bottom) - top) as usize;
        for (i, row) in at.iter_mut().enumerate().take(last).skip(first) {
            for (k, y) in [top as f64 + i as f64 + EDGE, top as f64 + i as f64 + 1.0 - EDGE].into_iter().enumerate() {
                if y >= lo && y < hi {
                    row[k].push(a.x + (y - a.y) * (c.x - a.x) / (c.y - a.y));
                }
            }
        }
    }
    let (left, right) = (f64::from(clip.x), f64::from(clip.right()));
    let mut open: Vec<(i32, i32)> = Vec::new();
    let mut since = top;
    for (i, [up, down]) in at.iter_mut().enumerate() {
        let spans: Vec<(i32, i32)> = meet(&pairs(up), &pairs(down))
            .into_iter()
            .map(|(x0, x1)| (x0.max(left).ceil() as i32, x1.min(right).floor() as i32))
            .filter(|(x0, x1)| x1 > x0)
            .collect();
        if spans != open {
            let y = top + i as i32;
            out.extend(open.iter().map(|(x0, x1)| IRect::new(*x0, since, x1 - x0, y - since)));
            (open, since) = (spans, y);
        }
    }
    out.extend(open.iter().map(|(x0, x1)| IRect::new(*x0, since, x1 - x0, bottom - since)));
}

/// A line's crossings as the spans an even-odd fill covers along it.
fn pairs(xs: &mut [f64]) -> Vec<(f64, f64)> {
    xs.sort_by(f64::total_cmp);
    xs.as_chunks::<2>().0.iter().map(|&[a, b]| (a, b)).filter(|(a, b)| b > a).collect()
}

/// Where two sorted span lists overlap.
fn meet(a: &[(f64, f64)], b: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let (x0, x1) = (a[i].0.max(b[j].0), a[i].1.min(b[j].1));
        if x1 > x0 {
            out.push((x0, x1));
        }
        if a[i].1 < b[j].1 { i += 1 } else { j += 1 }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::Paint;
    use fs_theme::color::Rgba;
    use vello_cpu::kurbo::{Rect, RoundedRect};

    fn area(rects: &[IRect]) -> i64 {
        rects.iter().map(IRect::area).sum()
    }

    #[test]
    fn a_square_box_is_one_rect() {
        let mut out = Vec::new();
        strips(&Rect::new(10.0, 20.0, 110.0, 70.0).to_path(0.1), IRect::new(0, 0, 400, 400), &mut out);
        assert_eq!(out, vec![IRect::new(10, 20, 100, 50)]);
    }

    #[test]
    fn a_rounded_box_stays_inside_its_arcs() {
        let mut out = Vec::new();
        let path = RoundedRect::new(0.0, 0.0, 200.0, 100.0, 15.0).to_path(0.1);
        strips(&path, IRect::new(0, 0, 400, 400), &mut out);
        // The corner's own row is nearly cut away; the stair never reaches
        // past the arc, and the middle is one rect.
        assert!(out.iter().all(|r| r.x >= 0 && r.right() <= 200 && r.y >= 0 && r.bottom() <= 100), "{out:?}");
        assert!(out.contains(&IRect::new(0, 15, 200, 70)), "{out:?}");
        for r in &out {
            for (x, y) in [(r.x, r.y), (r.right(), r.y), (r.x, r.bottom()), (r.right(), r.bottom())] {
                let (x, y) = (f64::from(x), f64::from(y));
                let (cx, cy) = (x.clamp(15.0, 185.0), y.clamp(15.0, 85.0));
                assert!(((x - cx).powi(2) + (y - cy).powi(2)).sqrt() <= 15.0 + 1e-6, "{r:?} past the arc at ({x}, {y})");
            }
        }
        // Short of the shape by under a pixel per row along each arc.
        let full = 200.0 * 100.0 - (4.0 - std::f64::consts::PI) * 15.0 * 15.0;
        assert!(full - area(&out) as f64 <= 4.0 * 15.0 * 2.0 + 4.0, "{}", area(&out));
    }

    #[test]
    fn a_band_keeps_its_cut_out() {
        let mut path = Rect::new(0.0, 0.0, 100.0, 100.0).to_path(0.1);
        path.extend(Rect::new(10.0, 10.0, 90.0, 90.0).path_elements(0.1));
        let mut out = Vec::new();
        strips(&path, IRect::new(0, 0, 100, 100), &mut out);
        assert_eq!(area(&out), 100 * 100 - 80 * 80);
        assert!(!out.iter().any(|r| r.intersects(&IRect::new(10, 10, 80, 80))), "{out:?}");
    }

    #[test]
    fn a_scene_publishes_its_bodies_and_not_its_clear_nodes() {
        let mut scene = Scene::clear(400, 300);
        scene.add(IRect::new(0, 0, 400, 300), Paint::Rect { fill: Rgba::TRANSPARENT, radius: 0.0 });
        scene.add(IRect::new(50, 40, 200, 100), Paint::Framed { fill: Rgba::BLACK.with_alpha(0.85), radius: 0.0, border: Rgba::BLACK, width: 1.0 });
        // A row on the card adds nothing.
        scene.add(IRect::new(60, 60, 100, 20), Paint::Rect { fill: Rgba::BLACK.with_alpha(0.1), radius: 0.0 });
        assert_eq!(region(&scene), vec![IRect::new(50, 40, 200, 100)]);
    }
}
