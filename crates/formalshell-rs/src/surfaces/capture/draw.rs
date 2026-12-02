//! The capture overlay's surface, one per screen: the frozen frame under a
//! scrim with a hole for the selection, its 1px line and size readout, a
//! held region's handles, and the toolbar card on the focused screen. A
//! timed capture's countdown chip is drawn on a surface of its own.

use std::time::Instant;

use fs_system::capture::Handle;
use fs_theme::color::Rgba;
use fs_theme::palette::ColorRole;
use fs_theme::style::Role;
use fs_theme::theme::Theme;
use vello_cpu::kurbo::Rect;

use super::marks;
use crate::wayland::capture_scroll::View;
use super::picker::{AUDIO, Cands, EntryKind, Menu, Picker, Scope, TIMERS, region};
use crate::motion::{Animated, Kind as Clock};
use crate::paint::{Kit, Painter};
use crate::scene::{NodeId, Paint, Scene};
use crate::ui::el::{CellState, Variant};
use crate::ui::{El, Ink, Ui, w};
use fs_types::IRect;

/// A grip's side, in logical pixels.
const GRIP: i32 = 8;

pub struct Sheet {
    pub scene: Scene,
    /// The freeze, the annotations over it, then the rest, each its own
    /// run of nodes so one changing leaves the others alone.
    base: Vec<NodeId>,
    marks: Vec<NodeId>,
    nodes: Vec<NodeId>,
    readout: Ui,
    pub toolbar: Ui,
    /// The toolbar card drawn last, in surface coordinates.
    pub card: Option<IRect>,
    /// The selection box on the move clock, in surface coordinates.
    sel: [Animated; 4],
    placed: bool,
}

impl Sheet {
    pub fn new(width: i32, height: i32) -> Self {
        let c = Clock::Spatial.curve();
        Self {
            scene: Scene::clear(width, height),
            base: Vec::new(),
            marks: Vec::new(),
            nodes: Vec::new(),
            readout: Ui::new(None),
            toolbar: Ui::new(None),
            card: None,
            sel: [Animated::new(0.0, c), Animated::new(0.0, c), Animated::new(0.0, c), Animated::new(0.0, c)],
            placed: false,
        }
    }

    /// Lays out and paints; true while the selection box is travelling.
    /// `toolbar` is whether this screen carries the toolbar, `recording`
    /// whether a recording runs, which the Record button then stops. `live`
    /// is a long shot on this screen: the hole then shows the screen itself,
    /// which the shot reads, and the strip card stands clear of it.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        picker: &mut Picker,
        c: &Cands,
        origin: (f64, f64),
        frame: Option<&crate::scene::Bitmap>,
        toolbar: bool,
        recording: bool,
        live: Option<&View>,
        theme: &Theme,
        kit: &mut Kit,
        now: Instant,
    ) -> bool {
        let (sw, sh) = (self.scene.size.w, self.scene.size.h);
        let s = &theme.space;
        let current = picker.current(c);
        let target = current.as_ref().and_then(|e| e.rect).map(|r| fs_types::Rect::new(r.x - origin.0, r.y - origin.1, r.width, r.height));
        if let Some(t) = target {
            let travel = self.placed && picker.drag.is_none() && picker.held.as_ref().is_none_or(|h| h.grab.is_none());
            let ms = Clock::Spatial.ms(theme);
            for (a, v) in self.sel.iter_mut().zip([t.x, t.y, t.width, t.height]) {
                if travel {
                    if a.target() != v {
                        a.set(now, v, ms);
                    }
                } else {
                    a.jump(v);
                }
            }
            self.placed = true;
        }
        let [x, y, bw, bh] = [0, 1, 2, 3].map(|i| self.sel[i].value(now));
        let animating = self.sel.iter().any(|a| a.running(now));

        let mut p = Painter::new(&mut self.scene, &mut self.base, None);
        // The freeze is the output's native pixels, which the surface draws
        // at: a scaled output's frame lands one to one.
        if let Some(f) = frame.filter(|_| live.is_none()) {
            p.shape(IRect::new(0, 0, sw, sh), Paint::Picture { image: f.clone(), alpha: 1.0, radius: 0.0 });
        }
        let anchor = p.last();
        p.finish();
        let (xi, yi, wi, hi) = (x.round() as i32, y.round() as i32, bw.round() as i32, bh.round() as i32);
        let hole = IRect::new(xi, yi, wi, hi);
        let place = picker.place.as_ref().map(|pl| pl.to(origin));
        let mut p = Painter::new(&mut self.scene, &mut self.marks, None).after(anchor);
        if let (Some(ed), Some(to), None) = (picker.editor.as_mut(), place, live) {
            ed.settle(kit);
            let canvas = ed.bounds();
            let pieces = marks::pieces(&mut ed.cache, &ed.doc.shapes, canvas, &ed.base, to, kit);
            marks::paint(&mut p, &pieces, hole);
        }
        let anchor = p.last();
        p.finish();
        let picker = &*picker;

        let mut p = Painter::new(&mut self.scene, &mut self.nodes, None).after(anchor);
        let scrim = Rgba::BLACK.with_alpha(0.5);
        let card_box = theme.box_style(Role::Card, Some("opaque"));
        let pad = s.sm;
        let toolbar_el = match live {
            Some(v) => Some(strip_el(v, theme)),
            None => toolbar.then(|| match &picker.editor {
                Some(ed) => ed.toolbar(theme, true),
                None => toolbar_el(picker, recording, theme),
            }),
        };
        let card = toolbar_el.as_ref().map(|el| {
            let (tw, th) = crate::ui::measure(el, sw as f64, theme, kit);
            let (cw, ch) = ((tw + pad * 2.0).round() as i32, (th + pad * 2.0).round() as i32);
            if live.is_some() {
                return strip_card(IRect::new(xi, yi, wi, hi), (cw, ch), (sw, sh), s.screen_padding.round() as i32);
            }
            match &picker.editor {
                // Hugging the selection's foot: under it, over its top when
                // the screen ends first, and just inside its foot when it
                // has neither, as a whole output does.
                Some(_) => {
                    let gap = s.sm.round() as i32;
                    let cy = if yi + hi + gap + ch <= sh - gap {
                        yi + hi + gap
                    } else if yi - gap - ch >= gap {
                        yi - gap - ch
                    } else {
                        (yi + hi - gap - ch).max(gap)
                    };
                    let cx = (xi + (wi - cw) / 2).clamp(gap, (sw - cw - gap).max(gap));
                    IRect::new(cx, cy, cw, ch)
                }
                None => IRect::new((sw - cw) / 2, sh - s.screen_padding.round() as i32 - ch, cw, ch),
            }
        });
        let shown = target.is_some() || self.placed && current.is_some();
        if shown {
            // One frame whose border is the scrim, snapped like the line: four
            // plain rects meet on part pixels at a fractional scale and seam.
            let reach = sw + sh;
            p.framed(IRect::new(xi - reach, yi - reach, wi + reach * 2, hi + reach * 2), Rgba::TRANSPARENT, 0.0, scrim, reach as f32);
            let ink = theme.colors.get(if picker.record { ColorRole::Destructive } else { ColorRole::Primary });
            let line = theme.border_width.round().max(1.0) as i32;
            p.framed(IRect::new(xi - line, yi - line, wi + line * 2, hi + line * 2), Rgba::TRANSPARENT, 0.0, ink, line as f32);
            if live.is_none() && picker.held.as_ref().is_some_and(|h| h.handles()) {
                let fill = theme.colors.get(ColorRole::Background);
                let r = region(fs_types::Rect::new(x, y, bw, bh));
                for h in Handle::GRIPS {
                    let (ax, ay) = h.anchor(&r);
                    let g = IRect::new(ax.round() as i32 - GRIP / 2, ay.round() as i32 - GRIP / 2, GRIP, GRIP);
                    p.framed(g, fill, 2.0, ink, line as f32);
                }
            }
            if let (Some(ed), Some(to), None) = (picker.editor.as_ref(), place, live) {
                super::editor::chrome(&mut p, ed, to, hole, kit, theme);
            }
        } else {
            p.rect(IRect::new(0, 0, sw, sh), scrim, 0.0);
        }
        if let Some(card) = card {
            let radius = theme.box_radius(&card_box, card.h as f64);
            crate::ui::boxes::paint(&mut p, card, &card_box, radius, 1.0, 0.0);
        }
        let anchor = p.last();
        p.finish();
        self.card = card;

        let mut drawn_animating = false;
        self.readout.anchor = anchor;
        self.toolbar.anchor = anchor;
        match current.as_ref().filter(|_| shown && live.is_none()).and_then(|e| e.rect.map(|r| (r, e))) {
            Some((r, e)) => {
                let label = if e.kind == EntryKind::Drag { "" } else { e.label.as_str() };
                // An elided label takes all the width it is offered, so the
                // chip is measured unelided and given that, at most a
                // narrow popup's or the selection's width.
                let natural = crate::ui::measure(&readout(r, label, false, theme), sw as f64, theme, kit).0;
                let el = readout(r, label, true, theme);
                let cap = natural.min(s.popup_width_narrow.max(bw)).min(sw as f64);
                let (rw, rh) = crate::ui::measure(&el, cap, theme, kit);
                let rw = rw.min(cap);
                let above = y - rh - s.xs - 1.0;
                let (rx, ry) = if above >= 0.0 { (x, above) } else { (x + s.xs, y + s.xs) };
                let rx = rx.clamp(0.0, (sw as f64 - rw).max(0.0));
                drawn_animating |= self.readout.draw(&el, Rect::new(rx, ry, rx + rw, ry + rh), None, 1.0, theme, kit, &mut self.scene, now).animating;
            }
            None => self.readout.hide(&mut self.scene),
        }
        match (toolbar_el, card) {
            (Some(el), Some(card)) => {
                self.toolbar.float_room = Some(IRect::new(0, 0, sw, sh));
                let (cx, cy) = (card.x as f64 + pad, card.y as f64 + pad);
                let rect = Rect::new(cx, cy, card.right() as f64 - pad, card.bottom() as f64 - pad);
                drawn_animating |= self.toolbar.draw(&el, rect, None, 1.0, theme, kit, &mut self.scene, now).animating;
            }
            _ => self.toolbar.hide(&mut self.scene),
        }
        animating || drawn_animating
    }

    /// A timed capture's chip, `secs` left, where the toolbar stood.
    pub fn countdown(&mut self, secs: u32, theme: &Theme, kit: &mut Kit, now: Instant) -> bool {
        let (sw, sh) = (self.scene.size.w, self.scene.size.h);
        let s = &theme.space;
        let el = w::row(s.sm, vec![w::icon("timer"), w::text(secs.to_string()).mono().ink(Ink::Fg)]);
        let (tw, th) = crate::ui::measure(&el, sw as f64, theme, kit);
        let (px, py) = (s.lg, s.sm);
        let (cw, ch) = ((tw + px * 2.0).round() as i32, (th + py * 2.0).round().max(s.control_height) as i32);
        let card = IRect::new((sw - cw) / 2, sh - s.screen_padding.round() as i32 - ch, cw, ch);
        let card_box = theme.box_style(Role::Card, Some("opaque"));
        let mut p = Painter::new(&mut self.scene, &mut self.nodes, None);
        let radius = theme.box_radius(&card_box, card.h as f64);
        crate::ui::boxes::paint(&mut p, card, &card_box, radius, 1.0, 0.0);
        self.toolbar.anchor = p.last();
        p.finish();
        self.card = Some(card);
        let (cx, cy) = (card.x as f64 + px, card.y as f64 + (card.h as f64 - th) / 2.0);
        self.toolbar.draw(&el, Rect::new(cx, cy, cx + tw, cy + th), None, 1.0, theme, kit, &mut self.scene, now).animating
    }
}

/// A long shot's card: the strip so far, newest rows at its foot, what it
/// holds or why the last frame was left out, Cancel and Finish.
fn strip_el(v: &View, theme: &Theme) -> El {
    let s = &theme.space;
    let (image, (pw, ph)) = match &v.preview {
        Some((b, size)) => (Some(b.clone()), *size),
        None => (None, (s.picker_tile, s.picker_tile * 0.5)),
    };
    let words = if v.finishing {
        "Stitching".to_string()
    } else if v.frames == 0 {
        "Scroll to capture".to_string()
    } else {
        format!("{} frames, {} px", v.frames, v.rows)
    };
    let mut parts = vec![w::tile_picture(image, pw, ph, false, false, None), w::caption(words)];
    if !v.reason.is_empty() && !v.finishing {
        parts.push(w::caption(v.reason.clone()).ink(Ink::Destructive));
    }
    let actions = w::row(s.xs, vec![
        w::spacer(),
        w::icon_button("x").on("cancel").tip("Cancel (Escape)"),
        w::icon_text_button("check", "Finish").on("finish").tip("Finish (Return)"),
    ]);
    parts.push(actions);
    w::column(s.xs, parts).width(crate::ui::Size::Px(pw))
}

/// The strip card's box: the first corner of the screen, bottom right then
/// bottom left, top right and top left, that keeps clear of the hole, since
/// a region's frames are read off the screen and would carry it.
fn strip_card(hole: IRect, (cw, ch): (i32, i32), (sw, sh): (i32, i32), pad: i32) -> IRect {
    let clear = IRect::new(hole.x - 2, hole.y - 2, hole.w + 4, hole.h + 4);
    let (l, r, t, b) = (pad, sw - pad - cw, pad, sh - pad - ch);
    [(r, b), (l, b), (r, t), (l, t)]
        .into_iter()
        .map(|(x, y)| IRect::new(x, y, cw, ch))
        .find(|c| !c.intersects(&clear))
        .unwrap_or(IRect::new(r, b, cw, ch))
}

fn readout(r: fs_types::Rect, label: &str, elide: bool, theme: &Theme) -> El {
    let s = &theme.space;
    let mut parts = vec![w::caption(format!("{} \u{d7} {}", r.width.round(), r.height.round())).mono().ink(Ink::Fg)];
    if !label.is_empty() {
        let text = w::caption(label.to_owned()).ink(Ink::Muted);
        parts.push(if elide { text.elide() } else { text });
    }
    w::cell(w::row(s.sm, parts)).cell_state(|c: &mut CellState| {
        c.chip = true;
        c.small = true;
    })
}

/// The toolbar's row: what a click means, the capture's toggles, the
/// recorder's, then done (a held selection) and cancel. Every press names
/// the `screenshot tool` word it is. Text reads at once, so the toggles
/// that shape a picture or a recording stand down in it.
fn toolbar_el(picker: &Picker, recording: bool, theme: &Theme) -> El {
    let s = &theme.space;
    let scopes = [("monitor", "Screen (1)"), ("square-dashed", "Selection (2)"), ("app-window", "Window (3)"), ("scan-text", "Text (T)")];
    let scope = w::icon_segmented(&scopes, picker.scope.index()).on("scope");
    let shoots = picker.scope != Scope::Text;
    let annotate = w::icon_toggle("pencil-line", picker.prefs.annotate && shoots).enabled(shoots).on("annotate").tip("Annotate (E)");
    let t = picker.prefs.timer;
    let mut timer = w::menu_button(if t > 0 { "timer" } else { "timer-off" }, if t > 0 { format!("{t}s") } else { String::new() }, picker.menu == Menu::Timer, t > 0 && shoots)
        .enabled(shoots)
        .on("timer")
        .tip("Timer");
    if picker.menu == Menu::Timer {
        let rows = TIMERS.iter().map(|&n| w::menu_item(s, "", if n == 0 { "Off".to_owned() } else { format!("{n} seconds") }, n == t, Vec::new()).on(format!("timer-{n}")));
        timer = timer.float(w::column(0.0, rows.collect()));
    }
    let pointer = w::icon_toggle("mouse-pointer-2", picker.prefs.pointer && shoots).enabled(shoots).on("pointer").tip("Show pointer");
    let record = w::icon_button(if recording { "circle-stop" } else { "circle-dot" })
        .variant(if picker.record { Variant::Destructive } else { Variant::Ghost })
        .enabled(shoots || recording)
        .on("record")
        .tip(if recording { "Stop recording" } else { "Record (R)" });
    let glyph = AUDIO.iter().find(|a| a.0 == picker.prefs.audio).map_or("volume-x", |a| a.1);
    let mut audio = w::menu_button(glyph, "", picker.menu == Menu::Audio, false).enabled(shoots).on("audio").tip("Audio");
    if picker.menu == Menu::Audio {
        let rows = AUDIO.iter().map(|(id, glyph, label)| w::menu_item(s, glyph, *label, *id == picker.prefs.audio, Vec::new()).on(format!("audio-{id}")));
        audio = audio.float(w::column(0.0, rows.collect()));
    }
    let mut end = Vec::new();
    if picker.held.is_some() {
        end.push(w::icon_button("check").variant(Variant::Default).on("done").tip("Capture"));
    }
    end.push(w::icon_button("x").on("close").tip("Cancel"));
    let mut parts = vec![scope, w::separator_vertical(), annotate, timer, pointer, w::separator_vertical(), record, audio, w::separator_vertical()];
    parts.extend(end);
    w::row(s.xs, parts)
}
