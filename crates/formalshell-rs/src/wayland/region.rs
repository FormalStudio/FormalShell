//! The capture overlay's Wayland side: one Overlay surface per screen with
//! Exclusive keyboard focus while the overlay is open, its pointer and
//! keys, the toolbar's tooltips, a timed capture's input-transparent
//! countdown surface, the freeze decode, and the timers the capture
//! family's watchdogs and settles run on.

use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use fs_types::{IRect, Rect};
use smithay_client_toolkit::compositor::Region;
use smithay_client_toolkit::reexports::client::protocol::wl_surface;
use smithay_client_toolkit::reexports::protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use super::App;
use super::capture_host as cap;
use crate::scene::Bitmap;
use crate::services::capture::Event;
use crate::store::Diff;
use crate::surface::{Backend, Surface};
use crate::surfaces::capture::draw::Sheet;
use crate::surfaces::capture::picker::{Entry, Screen};
use crate::surfaces::tooltip;
use crate::ui::{Button, Ui};
use fs_system::capture as model;

const NAMESPACE: &str = "formalshell:capture";
const COUNTDOWN: &str = "formalshell:capture-countdown";
const TIP_OWNER: &str = "capture";

pub struct PickerSurface {
    pub output: String,
    pub origin: (f64, f64),
    pub surface: Surface,
    pub sheet: Sheet,
    /// A timed capture's chip rather than the overlay.
    pub countdown: bool,
    pub(super) dirty: bool,
    /// The box a long shot cut out of the input region, in surface
    /// coordinates.
    cut: Option<IRect>,
}

/// Where the left button went down, in global coordinates, and what it
/// went down on.
#[derive(Clone)]
struct Press {
    x: f64,
    y: f64,
    /// A toolbar press: the hit's path, fired if the release lands on it.
    on: Option<String>,
    /// A held region's handle follows the pointer.
    grab: bool,
    /// The editor over the selection took the press.
    edit: bool,
}

#[derive(Default)]
pub struct Pickers {
    pub surfaces: Vec<PickerSurface>,
    press: Option<Press>,
    /// A touchpad's scroll short of a whole notch.
    wheel: f64,
}

impl App {
    /// Runs `f` on the UI loop after `ms`.
    pub fn capture_after(&self, ms: u64, f: impl FnOnce(&mut App) + 'static) {
        let mut f = Some(f);
        let _ = self.handle.insert_source(Timer::from_duration(Duration::from_millis(ms)), move |_, _, app: &mut App| {
            if let Some(f) = f.take() {
                f(app);
            }
            TimeoutAction::Drop
        });
    }

    /// Every output's logical box, in announce order.
    pub fn capture_screens(&self) -> Vec<Screen> {
        self.screen_outputs().into_iter().map(|(_, s)| s).collect()
    }

    /// [`App::capture_screens`] beside the output each one is.
    pub(super) fn screen_outputs(&self) -> Vec<(smithay_client_toolkit::reexports::client::protocol::wl_output::WlOutput, Screen)> {
        self.outputs
            .outputs()
            .filter_map(|o| {
                let i = self.outputs.info(&o)?;
                let (x, y) = i.logical_position.unwrap_or((0, 0));
                let (w, h) = i.logical_size.or_else(|| i.modes.iter().find(|m| m.current).map(|m| m.dimensions))?;
                Some((o, Screen { name: i.name.clone().unwrap_or_default(), rect: Rect::new(x as f64, y as f64, w as f64, h as f64) }))
            })
            .collect()
    }

    /// A freeze's PNG decoded on the pool, landing as an event.
    pub fn capture_decode(&self, generation: u64, output: String, path: String) {
        self.runtime.service(move |ctx| {
            let job = ctx.pool().run(move || {
                let img = image::open(&path).ok()?.to_rgba8();
                let (w, h) = img.dimensions();
                Some(Bitmap::from_rgba(u16::try_from(w).ok()?, u16::try_from(h).ok()?, img.into_raw()))
            });
            let publisher = ctx.publisher().clone();
            ctx.spawn(async move {
                let frame = job.await.flatten();
                publisher.publish(Diff::Capture(Event::Frame { generation, output, frame }));
            });
        });
    }

    /// The screen the toolbar sits on: the focused one when the overlay
    /// covers it.
    pub fn picker_toolbar_output(&self) -> Option<String> {
        if let Some(place) = &self.capture.picker.place {
            return Some(place.output.clone());
        }
        let focused = &self.store.compositor.snapshot.focused_output_name;
        let overlay = || self.pickers.surfaces.iter().filter(|p| !p.countdown);
        overlay().find(|p| &p.output == focused).or_else(|| overlay().next()).map(|p| p.output.clone())
    }

    /// The toolbar's buttons by their `screenshot tool` word, in global
    /// coordinates, and its card.
    pub fn picker_toolbar(&self) -> Option<(IRect, Vec<(String, IRect)>)> {
        let name = self.picker_toolbar_output()?;
        let p = self.pickers.surfaces.iter().find(|p| !p.countdown && p.output == name)?;
        let card = p.sheet.card?;
        let (ox, oy) = (p.origin.0.round() as i32, p.origin.1.round() as i32);
        let shift = |r: IRect| IRect::new(r.x + ox, r.y + oy, r.w, r.h);
        let buttons = p
            .sheet
            .toolbar
            .hits
            .iter()
            .filter_map(|h| {
                let ev = Ui::event(h, h.rect.x as f64, Button::Left)?;
                Some((tool_word(&ev), shift(h.rect)))
            })
            .collect();
        Some((shift(card), buttons))
    }

    /// Maps or unmaps the overlay's surfaces, or the countdown's, to match
    /// the picker's state, and redraws.
    pub fn picker_sync(&mut self) {
        let want_overlay = self.capture.picker.open;
        let want_countdown = !want_overlay && self.capture.picker.countdown.is_some();
        let had = !self.pickers.surfaces.is_empty();
        self.pickers.surfaces.retain(|p| if p.countdown { want_countdown } else { want_overlay });
        if !want_overlay {
            self.pickers.press = None;
        }
        if !want_overlay || self.capture.picker.menu != crate::surfaces::capture::picker::Menu::None {
            self.tips.hide(Some(TIP_OWNER), Instant::now());
        }
        if want_overlay && self.pickers.surfaces.is_empty() {
            for (o, s) in self.screen_outputs() {
                let surface = self.compositor.create_surface(&self.qh);
                let ls = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Overlay, Some(NAMESPACE), Some(&o));
                ls.set_anchor(Anchor::all());
                ls.set_size(0, 0);
                ls.set_exclusive_zone(-1);
                ls.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
                ls.commit();
                let (w, h) = (s.rect.width as i32, s.rect.height as i32);
                self.pickers.surfaces.push(PickerSurface {
                    output: s.name,
                    origin: (s.rect.x, s.rect.y),
                    surface: Surface::new("capture", Backend::Gpu, ls, &self.shm, self.store.display.scales.on(&o)),
                    sheet: Sheet::new(w, h),
                    countdown: false,
                    dirty: true,
                    cut: None,
                });
            }
            crate::trace::mapped(crate::trace::Surface::CapturePicker, crate::trace::State::Mapped);
        }
        if want_countdown && self.pickers.surfaces.is_empty() {
            let name = self.capture.picker.countdown.as_ref().map(|c| c.2.clone()).unwrap_or_default();
            let outputs = self.screen_outputs();
            if let Some((o, s)) = outputs.iter().find(|(_, s)| s.name == name).or(outputs.first()).cloned() {
                let ls = self.overlay_on(COUNTDOWN, Layer::Overlay, Anchor::all(), (0, 0), -1, Some(&o));
                let (w, h) = (s.rect.width as i32, s.rect.height as i32);
                self.pickers.surfaces.push(PickerSurface {
                    output: s.name,
                    origin: (s.rect.x, s.rect.y),
                    surface: Surface::new("capture-countdown", Backend::Gpu, ls, &self.shm, self.store.display.scales.on(&o)),
                    sheet: Sheet::new(w, h),
                    countdown: true,
                    dirty: true,
                    cut: None,
                });
            }
        }
        if had && self.pickers.surfaces.is_empty() {
            crate::trace::mapped(crate::trace::Surface::CapturePicker, crate::trace::State::Unmapped);
        }
        for p in &mut self.pickers.surfaces {
            p.dirty = true;
        }
    }

    pub(super) fn picker_owner(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        self.pickers.surfaces.iter().position(|p| p.surface.layer.wl_surface() == surface)
    }

    pub(super) fn picker_configure(&mut self, i: usize, width: i32, height: i32) {
        let Some(p) = self.pickers.surfaces.get_mut(i) else { return };
        let (w, h) = if width > 0 && height > 0 { (width, height) } else { (p.sheet.scene.size.w, p.sheet.scene.size.h) };
        if (p.sheet.scene.size.w, p.sheet.scene.size.h) != (w, h) {
            p.sheet = Sheet::new(w, h);
        }
        p.surface.configure(w, h);
        p.dirty = true;
    }

    pub(super) fn picker_frame(&mut self, i: usize) {
        let Some(p) = self.pickers.surfaces.get_mut(i) else { return };
        p.surface.landed(Instant::now());
        p.dirty = true;
    }

    pub(super) fn picker_closed(&mut self, i: usize) {
        if i < self.pickers.surfaces.len() {
            self.pickers.surfaces.remove(i);
        }
    }

    pub(super) fn present_picker(&mut self, now: Instant) {
        if self.pickers.surfaces.is_empty() {
            return;
        }
        let c = cap::cands(self);
        let toolbar = self.picker_toolbar_output();
        let recording = self.capture.rec.active();
        let holes: Vec<(String, Rect)> = self.pickers.surfaces.iter().filter_map(|p| Some((p.output.clone(), crate::wayland::capture_scroll::hole(self, &p.output)?))).collect();
        let qh = self.qh.clone();
        let theme = &self.store.theme.theme;
        let kit = &mut self.kit;
        let long = self.capture.scroll.long.as_ref().map(|l| (l.output.as_str(), &l.view));
        for p in &mut self.pickers.surfaces {
            // A long shot's hole lets the pointer through to the app under it.
            let cut = holes.iter().find(|(o, _)| *o == p.output).map(|(_, r)| {
                let (x0, y0) = ((r.x - p.origin.0).round() as i32, (r.y - p.origin.1).round() as i32);
                IRect::new(x0, y0, (r.x + r.width - p.origin.0).round() as i32 - x0, (r.y + r.height - p.origin.1).round() as i32 - y0)
            });
            if cut != p.cut {
                match cut {
                    Some(h) => {
                        if let Ok(region) = Region::new(&self.compositor) {
                            region.add(0, 0, p.sheet.scene.size.w, p.sheet.scene.size.h);
                            region.subtract(h.x, h.y, h.w, h.h);
                            p.surface.layer.set_input_region(Some(region.wl_region()));
                        }
                    }
                    None => p.surface.layer.set_input_region(None),
                }
                p.cut = cut;
                p.dirty = true;
            }
            if !p.dirty {
                continue;
            }
            let animating = if p.countdown {
                let secs = self.capture.picker.countdown.as_ref().map_or(0, |c| c.0);
                p.sheet.countdown(secs, theme, kit, now)
            } else {
                let frame = self.capture.picker.frames.get(&p.output).and_then(|f| f.clone());
                let bar = toolbar.as_deref() == Some(p.output.as_str());
                let live = long.filter(|(o, _)| *o == p.output).map(|(_, v)| v);
                p.sheet.draw(&mut self.capture.picker, &c, p.origin, frame.as_ref(), bar, recording, live, theme, kit, now)
            };
            p.dirty = animating;
            p.surface.present(&mut p.sheet.scene, animating, &qh);
        }
    }

    pub(super) fn picker_pointer(&mut self, i: usize, e: &PointerEvent) {
        let Some(p) = self.pickers.surfaces.get(i).filter(|p| !p.countdown) else { return };
        let (ox, oy) = p.origin;
        let (lx, ly) = e.position;
        let (gx, gy) = (lx + ox, ly + oy);
        let point = IRect::new(lx.floor() as i32, ly.floor() as i32, 1, 1);
        let on_toolbar = p.sheet.card.is_some_and(|c| c.intersects(&point)) || p.sheet.toolbar.over_float(lx, ly);
        let hit = p.sheet.toolbar.hit(lx, ly).filter(|_| on_toolbar).cloned();
        match e.kind {
            PointerEventKind::Enter { serial } => {
                if let Some(device) = &self.cursor_device {
                    device.set_shape(serial, Shape::Crosshair);
                }
                self.cursor = Some((serial, Shape::Crosshair));
                self.picker_motion(i, gx, gy, on_toolbar, hit);
            }
            PointerEventKind::Motion { .. } => self.picker_motion(i, gx, gy, on_toolbar, hit),
            PointerEventKind::Press { button, .. } => {
                if button == crate::input::BTN_RIGHT {
                    let _ = cap::overlay_close(self, "cancelled by right-click");
                    return;
                }
                if button != crate::input::BTN_LEFT {
                    return;
                }
                let picker = &mut self.capture.picker;
                if on_toolbar {
                    self.pickers.press = Some(Press { x: gx, y: gy, on: hit.map(|h| h.path), grab: false, edit: false });
                    return;
                }
                if self.capture.scroll.long.is_some() {
                    return;
                }
                if picker.editor.is_some() {
                    let edit = crate::wayland::capture_edit::place_press(self, gx, gy);
                    let grab = !edit && self.capture.picker.grab(gx, gy);
                    self.pickers.press = Some(Press { x: gx, y: gy, on: None, grab, edit });
                    self.picker_sync();
                    return;
                }
                if picker.menu != crate::surfaces::capture::picker::Menu::None {
                    picker.menu = crate::surfaces::capture::picker::Menu::None;
                    self.picker_sync();
                    return;
                }
                let grab = picker.grab(gx, gy);
                if !grab && picker.held.is_some() {
                    picker.held = None;
                }
                self.pickers.press = Some(Press { x: gx, y: gy, on: None, grab, edit: false });
                self.picker_sync();
            }
            PointerEventKind::Release { button, .. } if button == crate::input::BTN_LEFT => {
                let Some(press) = self.pickers.press.take() else { return };
                if let Some(path) = press.on {
                    if let Some(h) = hit.filter(|h| h.path == path)
                        && let Some(ev) = Ui::event(&h, lx, Button::Left)
                    {
                        let _ = cap::tool(self, &tool_word(&ev));
                    }
                    return;
                }
                if press.edit {
                    crate::wayland::capture_edit::place_release(self);
                    self.picker_sync();
                    return;
                }
                if press.grab || self.capture.picker.editor.is_some() {
                    if let Some(h) = &mut self.capture.picker.held {
                        h.grab = None;
                    }
                    crate::wayland::capture_edit::layer_sync(self, false);
                    self.picker_sync();
                    return;
                }
                if let Some(d) = self.capture.picker.drag.take() {
                    cap::select(self, Entry::region(d));
                    return;
                }
                let c = cap::cands(self);
                match self.capture.picker.resolve_at(&c, gx, gy) {
                    Some(entry) => cap::select(self, entry),
                    None => self.picker_sync(),
                }
            }
            PointerEventKind::Axis { vertical, .. } => {
                if on_toolbar || self.capture.scroll.long.is_some() {
                    return;
                }
                if self.capture.picker.editor.is_some() {
                    // A wheel inside the held selection starts a long shot.
                    let inside = self.capture.picker.held.as_ref().is_some_and(|h| h.entry.kind != crate::surfaces::capture::picker::EntryKind::Output && h.rect().contains(gx, gy));
                    if inside {
                        self.pickers.wheel += crate::scroll::notches(&vertical);
                        if self.pickers.wheel.abs() >= 1.0 {
                            self.pickers.wheel = 0.0;
                            if let Err(why) = crate::wayland::capture_scroll::start(self) {
                                eprintln!("RegionPicker: long shot: {why}");
                            }
                        }
                    }
                    return;
                }
                self.pickers.wheel += crate::scroll::notches(&vertical);
                let c = cap::cands(self);
                while self.pickers.wheel.abs() >= 1.0 {
                    let step = self.pickers.wheel.signum();
                    self.pickers.wheel -= step;
                    self.capture.picker.wheel(&c, gx, gy, step as i32);
                }
                self.picker_sync();
            }
            _ => {}
        }
    }

    fn picker_motion(&mut self, i: usize, gx: f64, gy: f64, on_toolbar: bool, hit: Option<crate::ui::Hit>) {
        let now = Instant::now();
        if let Some(p) = self.pickers.surfaces.get_mut(i) {
            let path = hit.as_ref().map(|h| h.path.clone());
            if p.sheet.toolbar.hover != path {
                p.sheet.toolbar.hover = path;
            }
        }
        let menu_open = self.capture.picker.menu != crate::surfaces::capture::picker::Menu::None;
        match hit.as_ref().filter(|_| !menu_open).and_then(|h| h.tip.clone().map(|t| (t, h.rect))) {
            Some((text, rect)) => self.tips.show(tooltip::Ask { owner: TIP_OWNER.into(), text, rect, bar: None }, now),
            None => self.tips.hide(Some(TIP_OWNER), now),
        }
        let picker = &mut self.capture.picker;
        match self.pickers.press.clone() {
            Some(Press { on: Some(_), .. }) => {}
            Some(Press { edit: true, .. }) => crate::wayland::capture_edit::place_motion(self, gx, gy),
            Some(Press { grab: true, .. }) => {
                let c = cap::cands(self);
                let held = self.capture.picker.held.as_ref().map(|h| h.rect()).unwrap_or_default();
                let bounds = c.output_at(held.x + held.width / 2.0, held.y + held.height / 2.0).and_then(|o| o.rect).unwrap_or(held);
                self.capture.picker.regrab(gx, gy, bounds);
            }
            Some(Press { .. }) if picker.editor.is_some() => {}
            Some(Press { x, y, .. }) => {
                if picker.drags() && (picker.drag.is_some() || model::is_drag(x, y, gx, gy)) {
                    picker.walk = None;
                    picker.cursor = -1;
                    picker.drag = Some(crate::surfaces::capture::picker::rect(model::span(x, y, gx, gy)));
                }
            }
            None if !on_toolbar && picker.held.is_none() => {
                let c = cap::cands(self);
                self.capture.picker.track(&c, gx, gy);
            }
            None if picker.editor.is_some() => crate::wayland::capture_edit::place_hover(self, gx, gy),
            None => {}
        }
        self.picker_sync();
    }

    /// The overlay has no field: a paste while it holds the keyboard is its
    /// and goes nowhere.
    pub(super) fn picker_paste(&mut self, text: &str) -> bool {
        if self.capture.picker.editor.is_some() {
            crate::wayland::capture_edit::place_paste(self, text);
        }
        self.capture.picker.open
    }

    /// True when the overlay took the key.
    pub(super) fn picker_key_event(&mut self, event: &KeyEvent) -> bool {
        if !self.capture.picker.open {
            return false;
        }
        if crate::wayland::capture_scroll::active(self) {
            let _ = match event.keysym {
                Keysym::Escape => crate::wayland::capture_scroll::cancel(self),
                Keysym::Return | Keysym::KP_Enter => crate::wayland::capture_scroll::finish(self),
                _ => Ok(()),
            };
            return true;
        }
        if self.capture.picker.editor.is_some() && self.capture.picker.menu == crate::surfaces::capture::picker::Menu::None {
            return crate::wayland::capture_edit::place_key_event(self, event);
        }
        let name = match event.keysym {
            Keysym::Escape => "escape",
            Keysym::Return | Keysym::KP_Enter => "return",
            Keysym::Tab => "tab",
            Keysym::ISO_Left_Tab => "shift-tab",
            Keysym::Left => "left",
            Keysym::Right => "right",
            Keysym::Up => "up",
            Keysym::Down => "down",
            Keysym::_1 => "1",
            Keysym::_2 => "2",
            Keysym::_3 => "3",
            Keysym::t | Keysym::T => "t",
            Keysym::e | Keysym::E => "e",
            Keysym::r | Keysym::R => "r",
            _ => return true,
        };
        let _ = cap::key(self, name);
        true
    }
}

/// The `screenshot tool` word a toolbar press is: a segment names its
/// scope.
fn tool_word(ev: &crate::ui::Event) -> String {
    use crate::surfaces::capture::picker::Scope;
    match ev.what {
        crate::ui::What::Pick(i) if ev.on.as_str() == "scope" => Scope::ALL.get(i).map_or("selection", |s| s.as_str()).to_owned(),
        _ => ev.on.as_str().to_owned(),
    }
}
