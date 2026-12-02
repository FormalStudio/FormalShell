//! The capture thumbnail's surface (`specs/2026-12-02-capture.md` §4):
//! one `formalshell:capture-thumb` overlay in the bottom-right corner of
//! the output a shot or a recording was taken on, its card drawn by
//! `surfaces::thumb`. It slides in from the right on the spatial clock and
//! out the same way once `screenshot.thumbnailSeconds` pass with nothing
//! holding it: the pointer on it, its menu, a press, a swipe or a drag.
//!
//! A click opens the file, a right click its menu, a press dragged past
//! `DRAG` a real `wl_data_device` drag with the card as its icon. Two
//! fingers carry it right to close it and down to delete the file, the
//! toast's swipe (`scroll::Swipe`), and a sideways wheel notch closes it.
//! What each of those does to the file is `capture_host`'s.

use std::io::Write;
use std::time::{Duration, Instant};

use fs_types::IRect;
use smithay_client_toolkit::compositor::Region;
use smithay_client_toolkit::data_device_manager::data_device::{DataDevice, DataDeviceHandler};
use smithay_client_toolkit::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use smithay_client_toolkit::data_device_manager::data_source::{DataSourceHandler, DragSource};
use smithay_client_toolkit::data_device_manager::{DataDeviceManagerState, WritePipe};
use smithay_client_toolkit::reexports::client::globals::GlobalList;
use smithay_client_toolkit::reexports::client::protocol::wl_data_device::WlDataDevice;
use smithay_client_toolkit::reexports::client::protocol::wl_data_device_manager::DndAction;
use smithay_client_toolkit::reexports::client::protocol::wl_data_source::WlDataSource;
use smithay_client_toolkit::reexports::client::protocol::wl_output::WlOutput;
use smithay_client_toolkit::reexports::client::protocol::wl_pointer::AxisSource;
use smithay_client_toolkit::reexports::client::protocol::wl_surface::WlSurface;
use smithay_client_toolkit::reexports::client::{Connection, Proxy, QueueHandle};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, Layer};

use super::{App, Target, capture_host as cap};
use crate::motion::{Animated, Kind as Clock};
use crate::scene::Bitmap;
use crate::scroll::{self, Travel};
use crate::settings;
use crate::surface::{Backend, Role, Surface};
use crate::surfaces::thumb::{self as draw, Kind, Sheet};

/// How far a press travels before it is a drag rather than a click.
const DRAG: f64 = 6.0;
/// The card while its drag is out: the icon is the picture.
const DRAGGING: f32 = 0.35;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const MIMES: [&str; 3] = ["text/uri-list", "text/plain;charset=utf-8", "text/plain"];

/// What a capture hands the thumbnail.
pub struct Request {
    pub path: String,
    pub kind: Kind,
    /// The output's name, the bar's output when no output carries it.
    pub output: String,
    /// The file its picture is read from: the shot itself, a recording's
    /// preview frame.
    pub picture: String,
    pub remove_picture: bool,
    /// The file lives only as long as the thumbnail (`screenshot.save` off).
    pub transient: bool,
    /// The shot's copy replaced the clipboard, which a delete puts back.
    pub restore: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Leave {
    /// Out the right edge: the timeout, a swipe, Close.
    Close,
    /// Down and out, the file gone.
    Delete,
    /// Faded where it was, the drop having taken the file.
    Dropped,
}

impl Leave {
    fn as_str(self) -> &'static str {
        match self {
            Self::Close => "close",
            Self::Delete => "delete",
            Self::Dropped => "dropped",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Axis {
    X,
    Y,
}

/// The drag icon: a bare surface the drag gives its role.
struct Icon(WlSurface);

impl Role for Icon {
    fn role_surface(&self) -> &WlSurface {
        &self.0
    }

    fn role_commit(&self) {
        self.0.commit();
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        self.0.destroy();
    }
}

struct Drag {
    source: DragSource,
    _icon: Surface<Icon>,
}

struct Press {
    at: (f64, f64),
    serial: u32,
}

pub(super) struct Shown {
    surface: Surface,
    sheet: Sheet,
    output: String,
    /// The surface's top left in the global layout.
    origin: (i32, i32),
    size: (i32, i32),
    path: String,
    kind: Kind,
    picture: Option<Bitmap>,
    transient: bool,
    restore: bool,
    /// The file went to something that reads it later (a viewer, a drop,
    /// a file manager), so a transient one stays.
    handed: bool,
    slide: Animated,
    sink: Animated,
    fade: Animated,
    hold_until: Option<Instant>,
    hovered: bool,
    menu: bool,
    press: Option<Press>,
    swipe: Option<(Axis, scroll::Swipe)>,
    drag: Option<Drag>,
    leaving: Option<Leave>,
    dirty: bool,
    was_animating: bool,
    region: Option<Vec<IRect>>,
}

impl Shown {
    fn held(&self) -> bool {
        self.hovered || self.menu || self.press.is_some() || self.swipe.is_some() || self.drag.is_some()
    }

    fn animating(&self, now: Instant) -> bool {
        self.slide.running(now) || self.sink.running(now) || self.fade.running(now)
    }

    /// The input region: the card at rest and, while it is up, the menu
    /// with the gap between them.
    fn input(&self) -> Vec<IRect> {
        if self.leaving.is_some() || self.drag.is_some() {
            return Vec::new();
        }
        let card = self.sheet.card;
        let mut rects = vec![card];
        if let Some((m, _)) = self.sheet.menu().filter(|_| self.menu) {
            rects.push(m);
            rects.push(IRect::new(m.x, m.bottom(), m.w, (card.y - m.bottom()).max(0)));
        }
        rects
    }

    fn on_card(&self, (x, y): (f64, f64)) -> bool {
        let c = self.sheet.card;
        x >= f64::from(c.x) && x < f64::from(c.right()) && y >= f64::from(c.y) && y < f64::from(c.bottom())
    }
}

pub struct Thumb {
    data: Option<DataDeviceManagerState>,
    device: Option<DataDevice>,
    /// The decode in flight and what it is for.
    pending: Option<(u64, Request)>,
    pub(super) shown: Option<Shown>,
}

impl Thumb {
    pub(super) fn bind(globals: &GlobalList, qh: &QueueHandle<App>) -> Self {
        Self { data: DataDeviceManagerState::bind(globals, qh).ok(), device: None, pending: None, shown: None }
    }

    pub(super) fn wake(&self) -> Option<Instant> {
        self.shown.as_ref().filter(|s| s.leaving.is_none() && !s.held()).and_then(|s| s.hold_until)
    }
}

fn hold_for(app: &App) -> Duration {
    Duration::from_secs_f64(settings::SCREENSHOT_THUMBNAIL_SECONDS.get(&app.store.config).max(0.0))
}

impl App {
    /// A capture finished: its picture is fitted on the pool, and the
    /// thumbnail shows once it lands.
    pub(crate) fn thumb_request(&mut self, req: Request) {
        let generation = self.capture.generation();
        let scales = &self.store.display.scales;
        let scale = self.thumb_output(&req.output).map_or_else(|| scales.primary(), |(o, _)| scales.on(&o));
        let (picture, remove) = (req.picture.clone(), req.remove_picture);
        self.thumb.pending = Some((generation, req));
        self.runtime.service(move |ctx| crate::services::capture::thumb(ctx, generation, picture, scale, draw::FIT, remove));
    }

    /// The output named `name` and its logical box, else the bar's.
    fn thumb_output(&self, name: &str) -> Option<(WlOutput, fs_types::Rect)> {
        let outputs = self.screen_outputs();
        let bar = self.bar_wl();
        outputs.iter().find(|(_, s)| s.name == name).or_else(|| outputs.iter().find(|(o, _)| Some(o) == bar)).or(outputs.first()).map(|(o, s)| (o.clone(), s.rect))
    }

    /// The picture landed: the old thumbnail goes and this one comes in.
    pub(crate) fn thumb_landed(&mut self, generation: u64, picture: Option<(Bitmap, (i32, i32))>) {
        if self.thumb.pending.as_ref().is_none_or(|(g, _)| *g != generation) {
            return;
        }
        let Some((_, req)) = self.thumb.pending.take() else { return };
        self.thumb_drop();
        let Some((output, screen)) = self.thumb_output(&req.output) else { return };
        let theme = &self.store.theme.theme;
        let (picture, card) = picture.map_or((None, draw::BLANK), |(b, size)| (Some(b), size));
        let size = draw::surface_size(card, theme);
        let rest = draw::card_rect(size, card, theme);
        let out = draw::out_x(size, rest, theme);
        // Clear of the bar and the frame on their output, as every card is.
        let insets = if self.bar_wl() == Some(&output) { self.chrome().place(None).insets() } else { fs_types::Insets::default() };
        let (right, bottom) = (insets.right.round() as i32, insets.bottom.round() as i32);
        let ls = self.overlay_on("formalshell:capture-thumb", Layer::Overlay, Anchor::BOTTOM | Anchor::RIGHT, (size.0 as u32, size.1 as u32), -1, Some(&output));
        ls.set_margin(0, right, bottom, 0);
        ls.commit();
        let mut surface = Surface::new("capture-thumb", Backend::Gpu, ls, &self.shm, self.store.display.scales.on(&output));
        surface.wait_map = true;
        let origin = ((screen.x + screen.width).round() as i32 - right - size.0, (screen.y + screen.height).round() as i32 - bottom - size.1);
        let curve = Clock::Spatial.curve();
        let now = Instant::now();
        self.thumb.shown = Some(Shown {
            surface,
            sheet: Sheet::new(size, rest),
            output: req.output,
            origin,
            size,
            path: req.path,
            kind: req.kind,
            picture,
            transient: req.transient,
            restore: req.restore,
            handed: false,
            slide: Animated::new(out, curve),
            sink: Animated::new(0.0, curve),
            fade: Animated::new(1.0, Clock::Effects.curve()),
            hold_until: Some(now + hold_for(self)),
            hovered: false,
            menu: false,
            press: None,
            swipe: None,
            drag: None,
            leaving: None,
            dirty: true,
            was_animating: false,
            region: None,
        });
    }

    /// The thumbnail off screen at once, its transient file with it.
    pub(crate) fn thumb_drop(&mut self) {
        let Some(s) = self.thumb.shown.take() else { return };
        if s.transient && !s.handed && s.leaving != Some(Leave::Delete) {
            cap::thumb_forget(self, &s.path);
        }
        crate::trace::mapped(crate::trace::Surface::CaptureThumb, crate::trace::State::Unmapped);
    }

    fn thumb_leave(&mut self, how: Leave, now: Instant) {
        let theme = &self.store.theme.theme;
        let (spatial, effects) = (Clock::Spatial.ms(theme), Clock::Effects.ms(theme));
        let Some(s) = &mut self.thumb.shown else { return };
        if s.leaving.is_some() {
            return;
        }
        s.leaving = Some(how);
        s.menu = false;
        s.swipe = None;
        s.press = None;
        s.dirty = true;
        let rest = s.sheet.card;
        match how {
            Leave::Close => s.slide.set(now, draw::out_x(s.size, rest, theme), spatial),
            Leave::Delete => {
                s.sink.set(now, draw::out_y(s.size, rest, theme), spatial);
                s.fade.set(now, 0.0, spatial);
            }
            Leave::Dropped => s.fade.set(now, 0.0, effects),
        }
    }

    /// One of the thumbnail's words: a menu row's, or `screenshot
    /// thumbnail`'s.
    pub fn thumb_act(&mut self, action: &str) -> Result<(), String> {
        let Some(s) = self.thumb.shown.as_mut().filter(|s| s.leaving.is_none()) else { return Err("no thumbnail".into()) };
        let (path, kind, restore) = (s.path.clone(), s.kind, s.restore);
        let now = Instant::now();
        match action {
            "open" | "edit" | "play" => {
                s.handed = true;
                cap::thumb_open(self, &path, kind);
                self.thumb_leave(Leave::Close, now);
            }
            "copy" => {
                s.menu = false;
                s.dirty = true;
                cap::thumb_copy(self, &path, kind);
            }
            "copyText" if kind == Kind::Shot => {
                s.menu = false;
                s.dirty = true;
                cap::thumb_text(self, &path)?;
            }
            "folder" => {
                s.handed = true;
                cap::thumb_folder(self, &path);
                self.thumb_leave(Leave::Close, now);
            }
            "pin" if kind == Kind::Shot => {
                s.handed = true;
                self.pin_file(&path, None)?;
                self.thumb_leave(Leave::Close, now);
            }
            "gif" => {
                s.menu = false;
                s.dirty = true;
                cap::record::gif(self, &path)?;
            }
            "delete" => {
                cap::thumb_delete(self, &path, restore);
                self.thumb_leave(Leave::Delete, now);
            }
            "dismiss" | "close" => self.thumb_leave(Leave::Close, now),
            "menu" => {
                s.menu = !s.menu;
                s.dirty = true;
            }
            _ => return Err(format!("unknown thumbnail action \"{action}\" (open|copy|copyText|pin|delete|dismiss|menu)")),
        }
        Ok(())
    }

    pub(super) fn thumb_owns(&self, surface: &WlSurface) -> bool {
        self.thumb.shown.as_ref().is_some_and(|s| s.surface.layer.wl_surface() == surface)
    }

    pub(super) fn thumb_configure(&mut self) {
        if let Some(s) = &mut self.thumb.shown {
            s.surface.configure(s.size.0, s.size.1);
        }
    }

    /// The first frame on screen starts the slide in.
    pub(super) fn thumb_frame(&mut self, now: Instant) {
        let ms = Clock::Spatial.ms(&self.store.theme.theme);
        let hold = hold_for(self);
        let Some(s) = &mut self.thumb.shown else { return };
        if s.surface.landed(now) {
            s.slide.set(now, 0.0, ms);
            if !s.held() {
                s.hold_until = Some(now + Duration::from_secs_f64(ms / 1000.0) + hold);
            }
            s.dirty = true;
            crate::trace::mapped(crate::trace::Surface::CaptureThumb, crate::trace::State::Mapped);
        }
    }

    pub(super) fn thumb_present(&mut self, now: Instant) {
        let timed_out = self.thumb.shown.as_ref().is_some_and(|s| s.leaving.is_none() && !s.held() && s.hold_until.is_some_and(|t| t <= now));
        if timed_out {
            self.thumb_leave(Leave::Close, now);
        }
        if self.thumb.shown.as_ref().is_some_and(|s| s.leaving.is_some() && !s.animating(now)) {
            self.thumb_drop();
            return;
        }
        let qh = self.qh.clone();
        let theme = &self.store.theme.theme;
        let Some(s) = &mut self.thumb.shown else { return };
        let animating = s.animating(now);
        if s.dirty || animating || s.was_animating {
            let dim = if s.drag.is_some() { DRAGGING } else { 1.0 };
            let alpha = s.fade.value(now) as f32 * dim;
            let offset = (s.slide.value(now), s.sink.value(now));
            let menu = s.menu && s.leaving.is_none();
            let floats = s.sheet.draw(s.picture.as_ref(), s.kind, offset, alpha, menu, theme, &mut self.kit, now);
            s.dirty = floats;
            s.was_animating = animating;
        }
        let input = s.input();
        if s.region.as_ref() != Some(&input) {
            if let Ok(region) = Region::new(&self.compositor) {
                for r in &input {
                    region.add(r.x, r.y, r.w, r.h);
                }
                s.surface.layer.set_input_region(Some(region.wl_region()));
            }
            s.region = Some(input);
            s.sheet.scene.touch(IRect::new(0, 0, 1, 1));
        }
        let animating = animating || s.dirty;
        s.surface.present(&mut s.sheet.scene, animating, &qh);
    }

    /// Its whole gesture: the hover holds it, a press clicks, opens the
    /// menu or starts a drag, and an axis frame swipes. Hover and leave go
    /// on to the shared cursor.
    pub(super) fn thumb_pointer(&mut self, e: &PointerEvent, target: Option<Target>) -> bool {
        if target != Some(Target::Thumb) {
            return false;
        }
        let hold = hold_for(self);
        let now = Instant::now();
        let Some(s) = &mut self.thumb.shown else { return false };
        let at = e.position;
        match e.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                s.hovered = true;
                s.hold_until = None;
                let hover = s.sheet.ui.hit(at.0, at.1).filter(|h| h.on.is_some()).map(|h| h.path.clone());
                if hover != s.sheet.ui.hover {
                    s.sheet.ui.hover = hover;
                    s.dirty = true;
                }
                let far = s.press.as_ref().is_some_and(|p| (at.0 - p.at.0).hypot(at.1 - p.at.1) > DRAG);
                if far && !s.menu && s.leaving.is_none() {
                    self.thumb_drag_start();
                }
                false
            }
            PointerEventKind::Leave { .. } => {
                s.hovered = false;
                s.press = None;
                s.hold_until = Some(now + hold);
                if s.menu || s.sheet.ui.hover.is_some() {
                    s.menu = false;
                    s.sheet.ui.hover = None;
                    s.dirty = true;
                }
                false
            }
            PointerEventKind::Press { button, serial, .. } => {
                if button == BTN_RIGHT && s.on_card(at) {
                    s.menu = !s.menu;
                    s.dirty = true;
                } else if button == BTN_LEFT && s.on_card(at) && !s.menu {
                    s.press = Some(Press { at, serial });
                }
                true
            }
            PointerEventKind::Release { button, .. } => {
                if button != BTN_LEFT {
                    return true;
                }
                if s.menu {
                    let row = s.sheet.ui.hit(at.0, at.1).and_then(|h| h.on.as_ref()).map(|o| o.as_str().to_owned()).filter(|o| o != "float");
                    match row {
                        Some(row) => {
                            let _ = self.thumb_act(&row);
                        }
                        None => {
                            s.menu = false;
                            s.dirty = true;
                        }
                    }
                } else if s.press.take().is_some() && s.on_card(at) {
                    let _ = self.thumb_act("open");
                }
                true
            }
            PointerEventKind::Axis { time, horizontal, vertical, source } => {
                let finger = source == Some(AxisSource::Finger);
                let lift = ((horizontal.stop || vertical.stop) && finger).then_some(time);
                let (h, v) = (scroll::travel(&horizontal, source, time), scroll::travel(&vertical, source, time));
                self.thumb_swipe(h, v, lift, now);
                true
            }
        }
    }

    /// Two fingers carry the card along the axis their first frame leans
    /// to, right to close and down to delete, and the lift sends it on or
    /// springs it back; a sideways wheel notch closes it.
    fn thumb_swipe(&mut self, h: Travel, v: Travel, lift: Option<u32>, now: Instant) {
        let ms = Clock::Spatial.ms(&self.store.theme.theme);
        let hold = hold_for(self).max(Duration::from_secs_f64(ms / 1000.0));
        if matches!(h, Travel::Notches(n) if n != 0.0) {
            if self.thumb.shown.as_ref().is_some_and(|s| s.drag.is_none()) {
                self.thumb_leave(Leave::Close, now);
            }
            return;
        }
        let Some(s) = self.thumb.shown.as_mut().filter(|s| s.leaving.is_none() && s.drag.is_none()) else { return };
        let px = |t: &Travel| match *t {
            Travel::Pixels { px, finger: true, time } => Some((px, time)),
            _ => None,
        };
        let (dx, dy) = (px(&h), px(&v));
        if dx.is_some_and(|d| d.0 != 0.0) || dy.is_some_and(|d| d.0 != 0.0) {
            let (dx, dy) = (dx.unwrap_or((0.0, 0)), dy.unwrap_or((0.0, 0)));
            let card = s.sheet.card;
            let (axis, sw) = s.swipe.get_or_insert_with(|| (if dx.0.abs() >= dy.0.abs() { Axis::X } else { Axis::Y }, scroll::Swipe::default()));
            let (px, extent, anim) = match axis {
                Axis::X => (dx.0, card.w, &mut s.slide),
                Axis::Y => (dy.0, card.h, &mut s.sink),
            };
            sw.push(px, dx.1.max(dy.1));
            anim.jump(sw.shown(1.0, f64::from(extent)));
            s.menu = false;
            s.dirty = true;
        }
        let Some(time) = lift else { return };
        let Some((axis, sw)) = s.swipe.take() else { return };
        s.dirty = true;
        if !sw.goes(time, 1.0) {
            s.slide.set(now, 0.0, ms);
            s.sink.set(now, 0.0, ms);
            s.hold_until = Some(now + hold);
        } else if axis == Axis::X {
            self.thumb_leave(Leave::Close, now);
        } else {
            let _ = self.thumb_act("delete");
        }
    }

    /// A press carried past `DRAG`: the file goes out as a drag with the
    /// picture under the pointer where it was taken.
    fn thumb_drag_start(&mut self) {
        let Some(data) = &self.thumb.data else { return };
        if self.thumb.device.is_none() {
            let Some(seat) = self.seats.seats().next() else { return };
            self.thumb.device = Some(data.get_data_device(&self.qh, &seat));
        }
        let source = data.create_drag_and_drop_source(&self.qh, MIMES, DndAction::Copy);
        let icon_surface = self.compositor.create_surface(&self.qh);
        let theme = &self.store.theme.theme;
        let Some(s) = &mut self.thumb.shown else { return };
        let Some(press) = s.press.take() else { return };
        let Some(device) = &self.thumb.device else { return };
        let card = s.sheet.card;
        let scale = s.surface.scale();
        let mut icon = Surface::new("capture-thumb-drag", Backend::Cpu, Icon(icon_surface), &self.shm, scale);
        let mut sheet = Sheet::new((card.w, card.h), IRect::new(0, 0, card.w, card.h));
        sheet.draw(s.picture.as_ref(), s.kind, (0.0, 0.0), 1.0, false, theme, &mut self.kit, Instant::now());
        source.start_drag(device, s.surface.layer.wl_surface(), Some(icon.layer.role_surface()), press.serial);
        let grab = ((press.at.0 - f64::from(card.x)).round() as i32, (press.at.1 - f64::from(card.y)).round() as i32);
        if icon.layer.0.version() >= 5 {
            icon.layer.0.offset(-grab.0, -grab.1);
        }
        icon.configure(card.w, card.h);
        icon.present(&mut sheet.scene, false, &self.qh);
        s.drag = Some(Drag { source, _icon: icon });
        crate::trace::note(format_args!("capture thumb drag start serial={}", press.serial));
        s.menu = false;
        s.dirty = true;
    }

    fn thumb_drag_of(&mut self, source: &WlDataSource) -> Option<&mut Shown> {
        self.thumb.shown.as_mut().filter(|s| s.drag.as_ref().is_some_and(|d| d.source.inner() == source))
    }

    pub fn thumb_status(&self) -> serde_json::Value {
        let Some(s) = &self.thumb.shown else { return serde_json::json!({"shown": false}) };
        let now = Instant::now();
        let at = |r: IRect| serde_json::json!({"x": s.origin.0 + r.x, "y": s.origin.1 + r.y, "width": r.w, "height": r.h});
        let menu = s.sheet.menu().filter(|_| s.menu);
        let rows: Vec<_> = draw::rows(s.kind)
            .iter()
            .map(|r| {
                let rect = menu.as_ref().and_then(|(_, rows)| rows.iter().find(|(id, _)| id == r.id)).map(|(_, b)| at(*b));
                serde_json::json!({"id": r.id, "label": r.label, "rect": rect})
            })
            .collect();
        serde_json::json!({
            "shown": true,
            "mapped": s.surface.mapped(),
            "path": s.path,
            "kind": s.kind.as_str(),
            "rect": at(s.sheet.card),
            "output": s.output,
            "picture": s.picture.is_some(),
            "held": s.held(),
            "hovered": s.hovered,
            "menu": {"open": s.menu, "card": menu.as_ref().map(|(c, _)| at(*c)), "rows": rows},
            "swipe": {"x": s.slide.value(now), "y": s.sink.value(now)},
            "alpha": s.fade.value(now),
            "dragging": s.drag.is_some(),
            "leaving": s.leaving.map(Leave::as_str),
        })
    }

    pub(super) fn thumb_counts(&self, out: &mut Vec<String>) {
        out.extend(self.thumb.shown.as_ref().map(|s| s.surface.report()));
    }

    pub(super) fn thumb_rescaled(&mut self) {
        if let Some(s) = &mut self.thumb.shown {
            s.dirty = true;
        }
    }

    pub(super) fn thumb_closed(&mut self) {
        self.thumb.shown = None;
    }
}

impl DataSourceHandler for App {
    fn accept_mime(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: Option<String>) {}

    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource, mime: String, mut fd: WritePipe) {
        let Some(s) = self.thumb_drag_of(source) else { return };
        let body = if mime == "text/uri-list" { format!("{}\r\n", cap::file_uri(&s.path)) } else { s.path.clone() };
        let _ = fd.write_all(body.as_bytes());
    }

    /// No drop took it: the card comes back.
    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        let hold = hold_for(self);
        let Some(s) = self.thumb_drag_of(source) else { return };
        s.drag = None;
        s.dirty = true;
        s.hold_until = Some(Instant::now() + hold);
        crate::trace::note(format_args!("capture thumb drag cancelled"));
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}

    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        let Some(s) = self.thumb_drag_of(source) else { return };
        s.handed = true;
        s.drag = None;
        self.thumb_leave(Leave::Dropped, Instant::now());
        crate::trace::note(format_args!("capture thumb drag finished"));
    }

    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

impl DataDeviceHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64, _: &WlSurface) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64) {}
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
}

impl DataOfferHandler for App {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}
