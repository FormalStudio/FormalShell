//! Pinned pictures (`specs/2026-12-02-capture.md` §5): each one a Top
//! layer surface of its own, `formalshell:capture-pin`, anchored to its
//! output's top left with the card placed by the layer's margins, drawn by
//! `surfaces::pin`. A drag moves it, the wheel zooms it about the pointer,
//! a click gives it the keyboard (OnDemand) for Escape to close it, and the
//! close button the pointer shows closes it too. Moves and zooms are taken
//! on the surface's frame callbacks, and a pin at rest commits nothing.
//! Pins live as long as the session.

use std::time::Instant;

use fs_types::{IRect, Rect};
use smithay_client_toolkit::compositor::Region;
use smithay_client_toolkit::reexports::client::protocol::wl_surface::WlSurface;
use smithay_client_toolkit::reexports::protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape as Cursor;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use super::{App, Target};
use crate::scene::Bitmap;
use crate::surface::{Backend, Surface};
use crate::surfaces::pin::{self as draw, MAX_ZOOM, MIN_SIDE, Sheet};

const NAMESPACE: &str = "formalshell:capture-pin";
/// How far a press travels before it is a drag rather than a click.
const DRAG: f64 = 4.0;
/// What one wheel notch zooms by.
const NOTCH: f64 = 1.1;

pub struct Pin {
    id: u64,
    path: String,
    picture: Bitmap,
    output: String,
    surface: Surface,
    sheet: Sheet,
    /// The picture's size at its own pixels on the output, logical.
    native: (f64, f64),
    zoom: f64,
    /// The card's top left on its output, logical: shown, and asked for by
    /// a drag or a zoom until the next frame takes it.
    at: (i32, i32),
    want_at: Option<(i32, i32)>,
    want_zoom: Option<f64>,
    hovered: bool,
    hot: bool,
    /// Where a press went down on the surface, and whether it has moved.
    press: Option<((f64, f64), bool)>,
    wheel: f64,
    dirty: bool,
}

impl Pin {
    fn card(&self) -> (i32, i32) {
        ((self.native.0 * self.zoom).round().max(1.0) as i32, (self.native.1 * self.zoom).round().max(1.0) as i32)
    }
}

#[derive(Default)]
pub struct Pins {
    list: Vec<Pin>,
    next: u64,
    /// Decodes in flight: their generation, the file and where the card
    /// goes (a selection's global box, or centred).
    pending: Vec<(u64, String, Option<Rect>)>,
    /// The pin holding the keyboard.
    focus: Option<u64>,
}

impl App {
    /// `path` decoded on the pool and pinned once it lands, over `place`
    /// (a selection's global box) or centred on the focused output.
    pub fn pin_file(&mut self, path: &str, place: Option<Rect>) -> Result<String, String> {
        if !std::path::Path::new(path).is_file() {
            return Err(format!("{path}: no such file"));
        }
        let g = self.capture.generation();
        self.pins.pending.push((g, path.to_owned(), place));
        let load = path.to_owned();
        self.runtime.service(move |ctx| crate::services::capture::load(ctx, g, load));
        Ok(path.to_owned())
    }

    /// Whether `generation` is a pin's decode.
    pub(crate) fn pin_wants(&self, generation: u64) -> bool {
        self.pins.pending.iter().any(|(g, ..)| *g == generation)
    }

    /// A pin's picture landed: its surface goes up.
    pub(crate) fn pin_landed(&mut self, generation: u64, frame: Option<Bitmap>) {
        let Some(at) = self.pins.pending.iter().position(|(g, ..)| *g == generation) else { return };
        let (_, path, place) = self.pins.pending.remove(at);
        let Some(frame) = frame else {
            crate::wayland::capture_host::notify_failed(self, "PIN FAILED", &format!("{path}: not a picture"));
            return;
        };
        let outputs = self.screen_outputs();
        let centre = place.map(|r| (r.x + r.width / 2.0, r.y + r.height / 2.0));
        let focused = self.store.compositor.snapshot.focused_output_name.clone();
        let found = match centre {
            Some((x, y)) => outputs.iter().find(|(_, s)| x >= s.rect.x && x < s.rect.x + s.rect.width && y >= s.rect.y && y < s.rect.y + s.rect.height),
            None => outputs.iter().find(|(_, s)| s.name == focused),
        };
        let Some((o, screen)) = found.or(outputs.first()).cloned() else { return };
        let scale = self.store.display.scales.on(&o);
        let theme = &self.store.theme.theme;
        let (pw, ph) = (f64::from(frame.pixmap.width()), f64::from(frame.pixmap.height()));
        let native = (pw / scale, ph / scale);
        let room = (screen.rect.width - theme.space.screen_padding * 2.0, screen.rect.height - theme.space.screen_padding * 2.0);
        let zoom = (room.0 / native.0).min(room.1 / native.1).min(1.0);
        let card = ((native.0 * zoom).round() as i32, (native.1 * zoom).round() as i32);
        let at = match place {
            Some(r) => ((r.x - screen.rect.x).round() as i32, (r.y - screen.rect.y).round() as i32),
            None => (((screen.rect.width - f64::from(card.0)) / 2.0).round() as i32, ((screen.rect.height - f64::from(card.1)) / 2.0).round() as i32),
        };
        let sheet = Sheet::new(card, theme);
        let pad = draw::pad(theme);
        let size = (sheet.scene.size.w, sheet.scene.size.h);
        let ls = self.overlay_on(NAMESPACE, Layer::Top, Anchor::TOP | Anchor::LEFT, (size.0 as u32, size.1 as u32), -1, Some(&o));
        ls.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        ls.set_margin(at.1 - pad, 0, 0, at.0 - pad);
        if let Ok(region) = Region::new(&self.compositor) {
            region.add(sheet.card.x, sheet.card.y, sheet.card.w, sheet.card.h);
            ls.set_input_region(Some(region.wl_region()));
        }
        ls.commit();
        let surface = Surface::new("capture-pin", Backend::Gpu, ls, &self.shm, scale);
        let id = self.pins.next;
        self.pins.next += 1;
        self.pins.list.push(Pin {
            id,
            path,
            picture: frame.at(scale),
            output: screen.name,
            surface,
            sheet,
            native,
            zoom,
            at,
            want_at: None,
            want_zoom: None,
            hovered: false,
            hot: false,
            press: None,
            wheel: 0.0,
            dirty: true,
        });
    }

    /// `unpin(index)`: the pin at that place in `status()`'s list.
    pub fn pin_close(&mut self, index: usize) -> Result<(), String> {
        if index >= self.pins.list.len() {
            return Err(format!("no pin {index}"));
        }
        let pin = self.pins.list.remove(index);
        if self.pins.focus == Some(pin.id) {
            self.pins.focus = None;
        }
        Ok(())
    }

    fn pin_index(&self, id: u64) -> Option<usize> {
        self.pins.list.iter().position(|p| p.id == id)
    }

    fn pin_of(&self, surface: &WlSurface) -> Option<u64> {
        self.pins.list.iter().find(|p| p.surface.layer.wl_surface() == surface).map(|p| p.id)
    }

    pub(super) fn pin_owns(&self, surface: &WlSurface) -> Option<Target> {
        self.pin_of(surface).map(Target::Pin)
    }

    pub(super) fn pin_configure(&mut self, surface: &WlSurface, (w, h): (i32, i32)) {
        let theme = &self.store.theme.theme;
        let Some(p) = self.pins.list.iter_mut().find(|p| p.surface.layer.wl_surface() == surface) else { return };
        let size = draw::surface_size(p.card(), theme);
        let (w, h) = if w > 0 && h > 0 { (w, h) } else { size };
        if (p.sheet.scene.size.w, p.sheet.scene.size.h) != (w, h) {
            p.sheet = Sheet::new(p.card(), theme);
        }
        p.surface.configure(w, h);
        p.dirty = true;
    }

    pub(super) fn pin_frame(&mut self, surface: &WlSurface, now: Instant) {
        if let Some(p) = self.pins.list.iter_mut().find(|p| p.surface.layer.wl_surface() == surface) {
            p.surface.landed(now);
        }
    }

    pub(super) fn pin_closed(&mut self, surface: &WlSurface) {
        if let Some(id) = self.pin_of(surface)
            && let Some(i) = self.pin_index(id)
        {
            let _ = self.pin_close(i);
        }
    }

    pub(super) fn pin_present(&mut self) {
        let qh = self.qh.clone();
        let theme = &self.store.theme.theme;
        let pad = draw::pad(theme);
        for p in &mut self.pins.list {
            if p.surface.frame_pending() {
                continue;
            }
            let mut moved = false;
            if let Some(zoom) = p.want_zoom.take() {
                p.zoom = zoom;
                let size = draw::surface_size(p.card(), theme);
                p.surface.layer.set_size(size.0 as u32, size.1 as u32);
                let card = IRect::new(pad, pad, p.card().0, p.card().1);
                if let Ok(region) = Region::new(&self.compositor) {
                    region.add(card.x, card.y, card.w, card.h);
                    p.surface.layer.set_input_region(Some(region.wl_region()));
                }
                moved = true;
            }
            if let Some(at) = p.want_at.take() {
                p.at = at;
                moved = true;
            }
            if moved {
                p.surface.layer.set_margin(p.at.1 - pad, 0, 0, p.at.0 - pad);
            }
            if p.dirty {
                let close = p.hovered.then_some(p.hot);
                p.sheet.draw(&p.picture, close, theme, &mut self.kit);
                p.dirty = false;
            }
            // Hyprland neither moves a layer nor sends a callback for a
            // commit that carries new margins and no buffer, so a move
            // redraws a clear pixel of the cast's reach and asks for none.
            if moved {
                p.sheet.scene.touch(IRect::new(0, 0, 1, 1));
            }
            p.surface.present(&mut p.sheet.scene, false, &qh);
        }
    }

    pub(super) fn pin_rescaled(&mut self) {
        for p in &mut self.pins.list {
            p.dirty = true;
        }
    }

    pub(super) fn pin_counts(&self, out: &mut Vec<String>) {
        out.extend(self.pins.list.iter().map(|p| p.surface.report()));
    }

    /// The keyboard came to a surface, or left one.
    pub(super) fn pin_keyboard(&mut self, surface: &WlSurface, entered: bool) {
        let id = self.pin_of(surface);
        if entered {
            self.pins.focus = id;
        } else if id.is_some() && self.pins.focus == id {
            self.pins.focus = None;
        }
    }

    /// Escape closes the pin holding the keyboard; it takes every key.
    pub(super) fn pin_key(&mut self, event: &KeyEvent) -> bool {
        let Some(id) = self.pins.focus else { return false };
        let Some(i) = self.pin_index(id) else {
            self.pins.focus = None;
            return false;
        };
        if event.keysym == Keysym::Escape {
            let _ = self.pin_close(i);
        }
        true
    }

    pub(super) fn pin_pointer(&mut self, e: &PointerEvent, target: Option<Target>) -> bool {
        let Some(Target::Pin(id)) = target else { return false };
        let Some(i) = self.pin_index(id) else { return false };
        let theme = &self.store.theme.theme;
        let screen = self.screen_outputs().into_iter().find(|(_, s)| s.name == self.pins.list[i].output).map(|(_, s)| s.rect);
        let p = &mut self.pins.list[i];
        let (x, y) = e.position;
        let close = draw::close_rect(p.sheet.card, theme);
        let on_close = x >= f64::from(close.x) && x < f64::from(close.right()) && y >= f64::from(close.y) && y < f64::from(close.bottom());
        let mut shape = None;
        match e.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                if !p.hovered || p.hot != on_close {
                    p.dirty = true;
                }
                p.hovered = true;
                p.hot = on_close;
                if let Some((from, moved)) = &mut p.press {
                    let (dx, dy) = (x - from.0, y - from.1);
                    if *moved || dx.hypot(dy) > DRAG {
                        *moved = true;
                        // The press keeps its place on the card, and the
                        // event is on the surface where it was last committed.
                        let mut next = ((f64::from(p.at.0) + dx).round() as i32, (f64::from(p.at.1) + dy).round() as i32);
                        if let Some(s) = screen {
                            let (card, keep) = (p.card(), MIN_SIDE as i32);
                            next.0 = next.0.min(s.width as i32 - keep).max(keep - card.0);
                            next.1 = next.1.min(s.height as i32 - keep).max(keep - card.1);
                        }
                        if next != p.want_at.unwrap_or(p.at) {
                            p.want_at = Some(next);
                        }
                    }
                    shape = Some(Cursor::Grabbing);
                } else {
                    shape = Some(if on_close { Cursor::Default } else { Cursor::Grab });
                }
            }
            PointerEventKind::Leave { .. } => {
                if p.hovered {
                    p.dirty = true;
                }
                p.hovered = false;
                p.hot = false;
            }
            PointerEventKind::Press { button, .. } if button == crate::input::BTN_LEFT => {
                p.press = Some(((x, y), false));
                if !on_close {
                    shape = Some(Cursor::Grabbing);
                }
            }
            PointerEventKind::Release { button, .. } if button == crate::input::BTN_LEFT => {
                let clicked = p.press.take().is_some_and(|(_, moved)| !moved);
                if clicked && on_close {
                    let _ = self.pin_close(i);
                    return true;
                }
                shape = Some(if on_close { Cursor::Default } else { Cursor::Grab });
            }
            PointerEventKind::Axis { vertical, .. } => {
                p.wheel += crate::scroll::notches(&vertical);
                let notches = p.wheel.trunc();
                if notches != 0.0 {
                    p.wheel -= notches;
                    let from = p.want_zoom.unwrap_or(p.zoom);
                    let least = (MIN_SIDE / p.native.0.min(p.native.1)).min(from);
                    let zoom = (from * NOTCH.powf(-notches)).clamp(least, MAX_ZOOM.max(from));
                    if zoom != from {
                        // The point under the pointer stays under it.
                        let at = p.want_at.unwrap_or(p.at);
                        let (cx, cy) = (x - f64::from(p.sheet.card.x), y - f64::from(p.sheet.card.y));
                        let k = zoom / from;
                        p.want_at = Some(((f64::from(at.0) + cx - cx * k).round() as i32, (f64::from(at.1) + cy - cy * k).round() as i32));
                        p.want_zoom = Some(zoom);
                    }
                }
            }
            _ => {}
        }
        if let Some(shape) = shape
            && let (Some(device), Some((serial, _))) = (&self.cursor_device, self.cursor)
        {
            device.set_shape(serial, shape);
        }
        true
    }

    /// `status()`'s `pins`: each one's place in the list, its file, its
    /// card and close button in global logical pixels, its output and zoom.
    pub fn pin_status(&self) -> serde_json::Value {
        let screens = self.screen_outputs();
        let theme = &self.store.theme.theme;
        self.pins
            .list
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let origin = screens.iter().find(|(_, s)| s.name == p.output).map_or((0.0, 0.0), |(_, s)| (s.rect.x, s.rect.y));
                let card = p.card();
                // The surface's own box to global: the card sits at `at`.
                let (dx, dy) = (origin.0 + f64::from(p.at.0 - p.sheet.card.x), origin.1 + f64::from(p.at.1 - p.sheet.card.y));
                let close = draw::close_rect(p.sheet.card, theme);
                serde_json::json!({
                    "index": i,
                    "path": p.path,
                    "rect": {"x": origin.0 + f64::from(p.at.0), "y": origin.1 + f64::from(p.at.1), "width": card.0, "height": card.1},
                    "output": p.output,
                    "zoom": p.zoom,
                    "close": {"x": dx + f64::from(close.x), "y": dy + f64::from(close.y), "width": close.w, "height": close.h},
                    "mapped": p.surface.mapped(),
                    "hovered": p.hovered,
                    "focused": self.pins.focus == Some(p.id),
                })
            })
            .collect()
    }
}
