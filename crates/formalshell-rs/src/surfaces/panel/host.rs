//! One open panel's window. A full-output layer surface on the
//! bar's edge that takes input everywhere while the panel is open, so a
//! click outside the card closes it, and none at all once it is closing or
//! handed over. Inside it, the card (`card::Card`) and its contents: the
//! header row, the seam under it and the body, which scrolls past the
//! output's room.
//!
//! The frame's size follows the content on `spatial`:
//! tracked while open, frozen on close, and armed off the surface being
//! mapped rather than its enter settling. A panel opened over another is
//! a handoff: this card is seeded on the outgoing one's rect and travels
//! to its own on `spatial`, its contents coming up on `effects` over the
//! same movement.

use std::time::Instant;

use fs_chrome::bar::panels::{PanelId, Width};
use fs_types::{Edge, IRect, Insets};
use fs_info::notifications::PositionSpec;
use fs_theme::color::Rgba;
use fs_theme::style::Role;
use fs_theme::theme::Theme;
use smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity;
use vello_cpu::kurbo::Rect;

use super::quick::Origin;
use super::{Edit, Effect, Out, Panel, View, Walk};
use crate::motion::{Animated, Kind as Clock};
use crate::runtime::Runtime;
use crate::scene::{NodeId, Paint};
use crate::scroll::{Touchpad, Travel};
use crate::services::wants::Holding;
use crate::store::Store;
use crate::surface::Surface;
use crate::paint::{Kit, Painter};
use crate::surfaces::card::{Card, CardSpec, Ends, Sizing};
use crate::surfaces::card_window::CardWindow;
use crate::ui::{self, Button, El, Event, On, Ui, What, w};

/// Where a card hangs: the line it comes out of, its ends, and the cell
/// it is centred on.
#[derive(Clone, Copy, Debug)]
pub struct Place {
    pub edge: Edge,
    /// The output's (width, height).
    pub output: (f64, f64),
    /// The line, across from the output's edge.
    pub line_at: f64,
    pub ends: Ends,
    /// The far inset across, a frame ring's on the opposite edge.
    pub far_inset: f64,
    /// The opening cell's centre along the line, or none for the line's end.
    pub anchor: Option<f64>,
}

impl Place {
    fn along_len(&self) -> f64 {
        if self.edge.is_vertical() { self.output.1 } else { self.output.0 }
    }

    fn across_len(&self) -> f64 {
        if self.edge.is_vertical() { self.output.0 } else { self.output.1 }
    }
    /// What a card clears on each output edge: the line on its own edge,
    /// the far inset across from it and the ends' insets along it.
    pub fn insets(&self) -> Insets {
        let (start, end) = (self.ends.inset_start, self.ends.inset_end);
        let mut i = if self.edge.is_vertical() {
            Insets { top: start, bottom: end, left: self.far_inset, right: self.far_inset }
        } else {
            Insets { top: self.far_inset, bottom: self.far_inset, left: start, right: end }
        };
        match self.edge {
            Edge::Top => i.top = self.line_at,
            Edge::Bottom => i.bottom = self.line_at,
            Edge::Left => i.left = self.line_at,
            Edge::Right => i.right = self.line_at,
        }
        i
    }

    /// The corner a stack with no cell of its own (the toasts) takes:
    /// beside a side line, where every panel hangs, at the end the
    /// configured corner names; along a top or bottom line, the configured
    /// corner itself.
    pub fn corner(&self, spec: PositionSpec) -> PositionSpec {
        let right = match self.edge {
            Edge::Left => false,
            Edge::Right => true,
            _ => spec.right,
        };
        PositionSpec { left: !right, right, ..spec }
    }
}

/// The cursor: where it is, whether it shows, and whether the
/// keyboard put it there.
#[derive(Default)]
pub struct Cursor {
    pub index: usize,
    pub key: Option<On>,
    pub active: bool,
    pub keyed: bool,
    pub travels: bool,
}

impl Cursor {
    pub fn starting(key: Option<On>) -> Self {
        Self { key, ..Self::default() }
    }

    /// The stop under the cursor, while it shows.
    pub fn shown(&self) -> Option<&On> {
        self.key.as_ref().filter(|_| self.active)
    }

    /// Keeps the cursor on its stop through a relayout, or on the nearest
    /// one when its stop went. The stop as drawn replaces the one held, so
    /// a key a panel named by its words carries the drawn value after.
    pub fn sync(&mut self, stops: &[ui::Stop]) {
        if stops.is_empty() {
            self.key = None;
            return;
        }
        if let Some(i) = self.key.as_ref().and_then(|k| stops.iter().position(|st| st.key == *k)) {
            self.index = i;
        } else {
            self.index = self.index.min(stops.len() - 1);
        }
        self.key = Some(stops[self.index].key.clone());
    }

    /// Puts the cursor on `key`, taking the stop as drawn where there is one.
    fn land(&mut self, key: On, stops: &[ui::Stop]) {
        match stops.iter().position(|st| st.key == key) {
            Some(i) => {
                self.index = i;
                self.key = Some(stops[i].key.clone());
            }
            None => self.key = Some(key),
        }
    }

    /// The stop a panel moved the cursor to by itself.
    pub fn take(&mut self, module: &mut dyn Panel, stops: &[ui::Stop]) {
        if let Some(k) = module.take_cursor() {
            self.travels = self.active;
            self.land(k, stops);
        }
    }

    /// An arrow: steps the value on a stop that carries one, else walks.
    /// True when the cursor landed on another stop.
    fn walk(&mut self, module: &mut dyn Panel, stops: &[ui::Stop], dx: i32, dy: i32, fx: &mut Effect) -> bool {
        let nav = module.nav(self.key.as_ref());
        if self.active
            && dy == 0
            && dx != 0
            && nav.steps
            && let Some(k) = self.key.clone()
        {
            module.step(&k, dx.signum(), fx);
            self.keyed = true;
            return false;
        }
        if stops.is_empty() {
            return false;
        }
        let next = match nav.walk {
            Walk::Spatial if self.active && self.index < stops.len() => nearest(stops, self.index, dx, dy),
            Walk::Grid(columns) => step(self.index, stops.len(), self.active, dx, dy, columns),
            Walk::Spatial | Walk::List => step(self.index, stops.len(), self.active, dx, dy, 1),
        };
        self.travels = self.active && next != self.index;
        self.index = next;
        self.key = Some(stops[next].key.clone());
        self.active = true;
        self.keyed = true;
        true
    }
}

/// What a key did to a panel, for whoever holds its card.
#[derive(Debug, PartialEq)]
pub enum Driven {
    /// Escape the panel did not take: the card's to close.
    Escape,
    /// The cursor walked onto another stop: the card scrolls to it.
    Walked,
    Done,
}

/// One key into a panel outside a text field: the cursor model every card
/// holding a panel shares, the host's and the launcher's.
pub fn drive(module: &mut dyn Panel, cursor: &mut Cursor, stops: &[ui::Stop], name: Key, fx: &mut Effect) -> Driven {
    let stop = cursor.shown().cloned();
    let mut walked = false;
    match name {
        Key::Escape if module.escape() => {}
        Key::Escape => return Driven::Escape,
        Key::Tab(d) => {
            if let Some(k) = module.tab(cursor.key.as_ref(), d) {
                cursor.travels = cursor.active;
                cursor.land(k, stops);
            }
            cursor.active = true;
            cursor.keyed = true;
        }
        Key::Move(dx, dy) => walked = cursor.walk(module, stops, dx, dy, fx),
        Key::Back => module.back(fx),
        Key::Edit(..) => {}
        Key::Activate => {
            if let Some(k) = stop.filter(|_| !stops.is_empty()) {
                module.activate(&k, fx);
            }
        }
        Key::Text(t) => match t.as_str() {
            "j" => walked = cursor.walk(module, stops, 0, 1, fx),
            "k" => walked = cursor.walk(module, stops, 0, -1, fx),
            "l" => walked = cursor.walk(module, stops, 1, 0, fx),
            "h" => walked = cursor.walk(module, stops, -1, 0, fx),
            "x" => {
                if let Some(k) = stop {
                    module.delete(&k, fx);
                }
            }
            _ => module.key(stop.as_ref(), &t, fx),
        },
    }
    if let Some(k) = cursor.shown().cloned() {
        module.reached(&k, fx);
    }
    cursor.take(module, stops);
    if walked { Driven::Walked } else { Driven::Done }
}

/// A held press the pointer's moves go to: a track's value, or a free
/// drag's steps.
enum Drag {
    Track { path: String, rect: IRect, inset: f64 },
    Free { path: String, at: (f64, f64), moved: bool },
}

struct Handoff {
    from: Rect,
    travel: Animated,
    alpha: Animated,
    started: bool,
}

pub struct Host {
    pub module: Box<dyn Panel>,
    /// The module's wants, held from its start until the card closes.
    wants: Holding,
    pub win: CardWindow,
    head: Ui,
    body: Ui,
    halo_nodes: Vec<NodeId>,
    rule_nodes: Vec<NodeId>,
    pub place: Place,
    open: bool,
    /// Cut outright: the card that took this one's place is on top of it.
    pub handed: bool,
    morph: Option<(Animated, Animated)>,
    morph_armed: bool,
    cursor: Cursor,
    halo: [Animated; 4],
    halo_shown: bool,
    scroll: Animated,
    /// A touchpad's pull past either end, drawn over `scroll`, and the
    /// coast after a flick, which moves `scroll` frame by frame.
    touch: Touchpad,
    /// A scroll moved the body since the last frame went out: drawn on the
    /// card's next callback, one frame a refresh however fast a touchpad
    /// reports.
    pub paced: bool,
    content_h: f64,
    viewport: IRect,
    handoff: Option<Handoff>,
    /// The keyboard's prime: Exclusive until this moment, then OnDemand.
    pub prime_until: Option<Instant>,
    pressed: Option<String>,
    dragging: Option<Drag>,
    pub wake: Option<Instant>,
    /// The last draw's content had a tween or a rim still landing, rather
    /// than only a loop asking for frames.
    content_settling: bool,
    /// The frame's height, the most the output leaves it and whether the
    /// content was cut to that, as of the last layout.
    pub fit: std::cell::Cell<(f64, f64, bool)>,
    /// The height an overflowing body is shown at, by its own height, its
    /// width and the room it had, so a frame that changed none of them
    /// measures its rows once.
    rows: std::cell::Cell<Option<([f64; 3], f64)>>,
    /// The card's `panel` name (a plugin's interned key, or the name of a
    /// card no `panel` verb opens: the gallery, the centre, a peek).
    name: &'static str,
    /// What opened it.
    pub from: Origin,
    /// The card that handed over to this one: the header carries a back
    /// button to it, and Backspace goes back too.
    pub back: Option<Opener>,
}

/// A card that handed over to another, as the one it handed to goes back.
pub struct Opener {
    pub id: PanelId,
    pub from: Origin,
    /// Its title as it handed over, the back button's tooltip.
    pub title: String,
}

const PRIME_MS: u64 = 75;

impl Host {
    pub fn new(module: Box<dyn Panel>, name: &'static str, place: Place, theme: &Theme, surface: Surface, cast: bool) -> Self {
        let size = (place.along_len() as i32, place.across_len() as i32);
        let rest = Rect::new(0.0, place.line_at, 0.0, place.line_at);
        let spec = CardSpec { ends: place.ends, ..CardSpec::new(place.edge, place.line_at, Sizing::Surface { size, rest }) };
        let mut card = Card::new(theme, spec, cast);
        let top = card.top_node();
        let halo = card.scene.add_after(Some(top), IRect::default(), Paint::Rect { fill: Rgba::TRANSPARENT, radius: 0.0 });
        card.scene.set_visible(halo, false);
        let rule = card.scene.add_after(Some(halo), IRect::default(), Paint::Rect { fill: Rgba::TRANSPARENT, radius: 0.0 });
        card.scene.set_visible(rule, false);
        let mut module = module;
        module.opened();
        let start = module.cursor_start();
        let keyboard = module.takes_keyboard();
        Self {
            module,
            wants: Holding::default(),
            win: CardWindow::new(card, surface),
            head: Ui::new(Some(rule)),
            body: Ui::new(Some(rule)),
            halo_nodes: vec![halo],
            rule_nodes: vec![rule],
            place,
            open: true,
            handed: false,
            morph: None,
            morph_armed: false,
            cursor: Cursor::starting(start),
            halo: std::array::from_fn(|_| Animated::new(0.0, Clock::Spatial.curve())),
            halo_shown: false,
            scroll: Animated::new(0.0, Clock::SpatialFast.curve()),
            touch: Touchpad::new(),
            paced: false,
            content_h: 0.0,
            viewport: IRect::default(),
            handoff: None,
            prime_until: keyboard.then(|| Instant::now() + std::time::Duration::from_millis(PRIME_MS)),
            pressed: None,
            dragging: None,
            wake: None,
            content_settling: false,
            fit: std::cell::Cell::new((0.0, 0.0, false)),
            rows: std::cell::Cell::new(None),
            name,
            from: Origin::Ipc,
            back: None,
        }
    }

    pub fn id(&self) -> &'static str {
        self.name
    }

    /// The table's panel it holds, if it holds one.
    pub fn panel(&self) -> Option<PanelId> {
        PanelId::parse(self.name)
    }

    /// The module's title as it reads now.
    pub fn title(&self, store: &Store, theme: &Theme) -> String {
        self.module.title(&self.view(store, theme, Instant::now()))
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The lists floating over the card and how far each is scrolled.
    pub fn floats(&self) -> &[(IRect, f64)] {
        &self.body.float_cards
    }

    /// The body's viewport, its content's height, how far it is scrolled
    /// and the row the cursor sits on, as last drawn.
    pub fn viewport(&self) -> (IRect, f64, f64, Option<(&str, IRect)>) {
        let row = self.cursor.shown().and_then(|k| self.body.stops.iter().find(|s| s.key == *k)).map(|s| (s.key.as_str(), s.rect));
        (self.viewport, self.content_h, self.scroll.target(), row)
    }

    /// `debug dump`'s `panel` block.
    pub fn report(&self) -> serde_json::Value {
        use serde_json::json;
        let rect = |r: &IRect| serde_json::json!(r);
        let (viewport, content_h, scroll, row) = self.viewport();
        let cursor = row.map(|(key, r)| json!({"key": key, "rect": rect(&r)}));
        json!({
            "id": self.id(),
            "open": self.is_open(),
            "header": self.module.header(),
            "buttons": self.head_boxes().into_iter().map(|(key, r)| json!({"key": key, "rect": rect(&r)})).collect::<Vec<_>>(),
            "rest": rect(&self.win.card.rest_rect()),
            "live": rect(&self.win.card.live_rect()),
            "viewport": rect(&viewport),
            "contentH": content_h.round(),
            "scroll": scroll.round(),
            "cursor": cursor,
            "floats": self.floats().iter().map(|(r, scroll)| json!({"rect": rect(r), "scroll": scroll.round()})).collect::<Vec<_>>(),
        })
    }

    /// A text field in the body holds the keyboard.
    pub fn editing(&self) -> bool {
        self.open && self.module.editing()
    }

    /// Gone from the screen: closed and landed, or cut by a handoff.
    pub fn finished(&self, now: Instant) -> bool {
        self.handed || self.win.finished(now)
    }

    pub fn close(&mut self, now: Instant) {
        if !self.open {
            return;
        }
        self.open = false;
        self.module.closed();
        self.wants.set(&[]);
        self.cursor.active = false;
        self.handoff = None;
        self.win.card.set_bypass(false);
        self.win.card.set_open(now, false);
        self.win.set_keyboard(KeyboardInteractivity::None);
    }

    /// The outgoing half of a handoff: closed for input, held open on
    /// screen and no longer joined, until the incoming card starts moving.
    pub fn hand_over(&mut self) {
        self.open = false;
        self.module.closed();
        self.wants.set(&[]);
        self.cursor.active = false;
        self.win.card.set_joined(false);
        self.win.set_keyboard(KeyboardInteractivity::None);
    }

    /// The incoming half, seeded on `from` (the outgoing card's live rect).
    pub fn take_over(&mut self, from: Rect) {
        self.handoff = Some(Handoff {
            from,
            travel: Animated::new(0.0, Clock::Spatial.curve()),
            alpha: Animated::new(0.0, Clock::Effects.curve()),
            started: false,
        });
        self.win.card.set_bypass(true);
    }

    /// The surface is up and the card entering: a handoff starts
    /// travelling. True when the outgoing card has to go now.
    pub fn mapped(&mut self, theme: &Theme, now: Instant) -> bool {
        let Some(h) = &mut self.handoff else { return false };
        if h.started {
            return false;
        }
        h.started = true;
        h.travel.set(now, 1.0, Clock::Spatial.ms(theme));
        h.alpha.set(now, 1.0, Clock::Effects.ms(theme));
        true
    }

    /// The prime's end: the keyboard stays, the pointer is the
    /// compositor's to route again.
    pub fn primed(&mut self) {
        self.prime_until = None;
        if self.open {
            self.win.set_keyboard(KeyboardInteractivity::OnDemand);
        }
    }

    pub fn animating(&self, now: Instant) -> bool {
        self.win.card.animating(now)
            || self.morph.as_ref().is_some_and(|(w, h)| w.running(now) || h.running(now))
            || self.handoff.as_ref().is_some_and(|h| !h.started || h.travel.running(now) || h.alpha.running(now))
            || self.halo.iter().any(|a| a.running(now))
            || self.scroll.running(now)
            || self.touch.running(now)
    }

    fn view<'a>(&'a self, store: &'a Store, theme: &'a Theme, now: Instant) -> View<'a> {
        View {
            store,
            theme,
            output: self.place.output,
            cursor: self.cursor.shown(),
            hovered: self.hovered_stop(),
            now,
            raster: self.win.surface.scale(),
        }
    }

    /// The stop under the pointer: the hit's own, else the smallest row
    /// round it that has one.
    fn hovered_stop(&self) -> Option<On> {
        let path = self.body.hover.as_ref()?;
        let hit = self.body.hits.iter().find(|h| &h.path == path)?;
        if hit.stop.is_some() {
            return hit.stop.clone();
        }
        let r = hit.rect;
        self.body
            .hits
            .iter()
            .filter(|h| h.stop.is_some() && h.rect.x <= r.x && h.rect.y <= r.y && h.rect.right() >= r.right() && h.rect.bottom() >= r.bottom())
            .min_by_key(|h| h.rect.w * h.rect.h)
            .and_then(|h| h.stop.clone())
    }

    /// The frame's target size off the content, before the morph.
    fn target_size(&self, theme: &Theme, kit: &mut Kit, store: &Store, now: Instant) -> (f64, f64, f64, bool) {
        let s = &theme.space;
        let v = self.view(store, theme, now);
        let vertical = self.place.edge.is_vertical();
        let p = &self.place;
        let class = self.panel().map_or(Width::Default, |p| p.desc().width);
        let width = super::card_width(self.module.as_ref(), class, &v, kit);
        let body = self.module.body(&v);
        let content_w = (width - s.panel_row_inset * 2.0).max(0.0);
        let content_h = ui::measure(&body, content_w, theme, kit).1;
        let f = self.frame(theme).closing(theme, &body);
        let (head, gap) = (f.head, f.gap);
        let max_frame = if vertical {
            (p.output.1 - p.ends.inset_start - p.ends.inset_end - s.screen_padding * 2.0).max(0.0)
        } else {
            (p.across_len() - p.line_at - p.far_inset - s.bar_margin - s.screen_padding).max(0.0)
        };
        let ends = f.top + f.foot;
        let max_content = (max_frame - ends - head - gap).max(0.0);
        // A body past the room ends on a whole row, never part way down one.
        let shown = if content_h > max_content {
            let key = [content_h, content_w, max_content];
            match self.rows.get() {
                Some((k, shown)) if k == key => shown,
                _ => {
                    let shown = ui::fit_rows(&ui::row_ends(&body, content_w, theme, kit), content_h, max_content);
                    self.rows.set(Some((key, shown)));
                    shown
                }
            }
        } else {
            content_h
        };
        let height = ends + head + gap + shown;
        self.fit.set((height, max_frame, content_h > max_content));
        (width, height, content_h, self.module.follows(&v))
    }

    fn frame(&self, theme: &Theme) -> super::Frame {
        super::Frame::new(theme, self.module.header())
    }

    /// Lays the frame out for this frame and draws everything on it.
    pub fn layout(&mut self, store: &Store, theme: &Theme, kit: &mut Kit, now: Instant) {
        let t0 = Instant::now();
        let (tw, th, content_h, follows) = self.target_size(theme, kit, store, now);
        let sized = t0.elapsed();
        self.content_h = content_h;
        let spatial = Clock::Spatial.ms(theme);
        let morph = self.morph.get_or_insert_with(|| (Animated::new(tw, Clock::Spatial.curve()), Animated::new(th, Clock::Spatial.curve())));
        if self.open {
            let armed = self.win.surface.mapped() && self.handoff.is_none() && self.morph_armed;
            for (a, t, morphs) in [(&mut morph.0, tw, true), (&mut morph.1, th, !follows)] {
                if armed && morphs { a.set(now, t, spatial) } else { a.jump(t) }
            }
            self.morph_armed = true;
        }
        let (fw, fh) = (morph.0.value(now), morph.1.value(now));
        let s = &theme.space;
        let p = &self.place;
        let vertical = p.edge.is_vertical();
        let (along_size, across_size) = if vertical { (fh, fw) } else { (fw, fh) };
        let (start, end) = (p.ends.inset_start + s.screen_padding, p.along_len() - p.ends.inset_end - s.screen_padding);
        // With no anchor the card sits at the line's far end.
        let u = crate::paint::place_along(p.anchor.unwrap_or(end), along_size, start, end);
        let v = p.line_at + s.bar_margin;
        let rest = Rect::new(u, v, u + along_size, v + across_size);
        let live = match &self.handoff {
            Some(h) => {
                let t = h.travel.value(now);
                let f = h.from;
                Rect::new(f.x0 + (rest.x0 - f.x0) * t, f.y0 + (rest.y0 - f.y0) * t, f.x1 + (rest.x1 - f.x1) * t, f.y1 + (rest.y1 - f.y1) * t)
            }
            None => rest,
        };
        if self.handoff.as_ref().is_some_and(|h| h.started && !h.travel.running(now)) {
            self.handoff = None;
            self.win.card.set_bypass(false);
        }
        let moved = (rest, live) != (self.win.card.rest(), self.win.card.live());
        self.win.card.set_rect(rest, live);
        if moved && !self.win.card.animating(now) || !self.win.surface.mapped() {
            self.win.card.tick(now);
        }
        self.draw(store, theme, kit, now);
        if self.open {
            self.wants.set(&self.module.wants(store));
        }
        crate::trace::slow("panel", t0.elapsed(), format_args!("{} size_us={} total_us={}", self.name, sized.as_micros(), t0.elapsed().as_micros()));
    }

    /// Input everywhere while open (a click outside closes) but over the
    /// boxes the bar takes the pointer over (`holes`: its strip, or the
    /// sidebar's cards), over the card's resting rect alone for a card that
    /// takes no keyboard, and nowhere once closing. The strip stays the
    /// bar's: a click on another cell opens that cell's panel, and one
    /// landing as this surface goes away is not lost with it.
    pub fn sync_region(&mut self, compositor: &smithay_client_toolkit::compositor::CompositorState, holes: &[IRect]) {
        let (want, holes) = match (self.open, self.module.takes_keyboard()) {
            (false, _) => (IRect::default(), &[][..]),
            (true, true) => (self.win.card.scene.size, holes),
            (true, false) => (self.win.card.rest_rect(), &[][..]),
        };
        self.win.sync_region(compositor, want, holes);
    }

    fn header(&self, v: &View, s: &fs_theme::tokens::Space) -> El {
        let mut parts = vec![super::title(self.module.title(v)), w::space(s.panel_gap)];
        let mut actions = self.module.actions(v);
        if let Some(back) = &self.back {
            actions.insert(0, w::icon_button("chevron-left").tip(back.title.clone()).on("back").key("back"));
        }
        if !actions.is_empty() {
            parts.push(w::row(s.panel_gap, actions));
        }
        if self.module.closable() {
            parts.push(w::icon_button("x").tip("Close").on("close").key("close"));
        }
        // The row takes the header's whole height so the title and its
        // buttons centre in it: the card's edge to the title then matches
        // the title to the hairline.
        w::row(0.0, parts).fill().height(s.panel_row)
    }

    fn draw(&mut self, store: &Store, theme: &Theme, kit: &mut Kit, now: Instant) {
        let (frame, card_alpha) = self.win.card.content;
        let alpha = card_alpha * self.handoff.as_ref().map_or(1.0, |h| h.alpha.value(now).clamp(0.0, 1.0) as f32);
        let clip = self.win.card.content_clip();
        let s = theme.space.clone();
        // The body's rows start `panelRowInset` in, their text at
        // `panelInset`; the header's title sits on that text column and its
        // last button's glyph ends on it.
        let pad = s.panel_row_inset;
        let f = self.frame(theme);
        let (vpad, head_h, head_gap) = (f.top, f.head, f.gap);
        let fx = frame.x as f64;
        let fy = frame.y as f64;
        let fw = frame.w as f64;
        let inner_w = (fw - pad * 2.0).max(0.0);
        let head_end = s.panel_inset - (s.control_height - s.panel_mark) / 2.0;
        let ring = theme.ring_width();

        self.body.float_room = Some(self.win.card.past_line().intersect(&IRect::new(
            s.screen_padding.round() as i32,
            s.screen_padding.round() as i32,
            (self.win.card.scene.size.w as f64 - s.screen_padding * 2.0).round() as i32,
            (self.win.card.scene.size.h as f64 - s.screen_padding * 2.0).round() as i32,
        )));
        self.wake = None;
        self.content_settling = false;
        let v = self.view(store, theme, now);
        let head = if self.module.header() { Some(self.header(&v, &s)) } else { None };
        let body = self.module.body(&v);
        let foot = f.closing(theme, &body).foot;
        let module_wake = self.module.wake(&v);

        let scene = &mut self.win.card.scene;
        if let Some(head) = head {
            self.head.halo_owned = false;
            let r = Rect::new(fx + s.panel_inset, fy + vpad, fx + fw - head_end, fy + vpad + head_h);
            let d = self.head.draw(&head, r, Some(clip), alpha, theme, kit, scene, now);
            self.wake = if d.animating { Some(now) } else { d.wake };
            self.content_settling = d.settling;
            let mut p = Painter::new(scene, &mut self.rule_nodes, Some(clip));
            let (sx, sw) = ((fx + s.panel_inset).round() as i32, (fw - s.panel_inset * 2.0).max(0.0).round() as i32);
            let seam = IRect::new(sx, (fy + f.rule(theme)).round() as i32, sw, theme.border_width.round().max(1.0) as i32);
            let sep = theme.box_style(Role::Separator, None).fill;
            p.rect(seam, sep.with_alpha(sep.a * alpha), 0.0);
            p.finish();
        } else {
            self.head.hide(scene);
            let p = Painter::new(scene, &mut self.rule_nodes, Some(clip));
            p.finish();
        }

        let top = fy + f.body();
        let viewport_h = (frame.h as f64 - vpad - foot - head_h - head_gap).max(0.0);
        self.viewport = IRect::new((fx + pad).round() as i32, top.round() as i32, inner_w.round() as i32, viewport_h.round() as i32);
        let max_scroll = (self.content_h - viewport_h).max(0.0);
        if self.scroll.target() > max_scroll {
            self.scroll.jump(max_scroll);
        }
        if let Some(coast) = self.touch.tick(now, max_scroll) {
            self.scroll.jump(coast);
        }
        let scroll = self.scroll.value(now) + self.touch.value(now);
        let vp = self.viewport;
        let r_ = ring.ceil() as i32;
        let body_clip = IRect::new(vp.x - r_, vp.y - r_, vp.w + r_ * 2, vp.h + r_ * 2).intersect(&clip);
        self.body.halo_owned = true;
        self.body.cursor = self.cursor.shown().map(On::to_string);
        self.body.ring = self.cursor.keyed;
        let origin = (fx + pad, top - scroll);
        let d = self.body.draw(&body, Rect::new(origin.0, origin.1, origin.0 + inner_w, origin.1 + self.content_h), Some(body_clip), alpha, theme, kit, scene, now);
        self.wake_by(d.wake);
        self.content_settling |= d.settling;
        // A panel moves the cursor on its own clock too (into a menu once
        // its rows show), not only after a key.
        self.cursor.take(self.module.as_mut(), &self.body.stops);
        self.cursor.sync(&self.body.stops);

        // One halo for the whole list travelling on a key step,
        // with the cursor's fill riding it.
        let stop = self.cursor.key.as_ref().filter(|_| self.cursor.active && self.cursor.keyed).and_then(|k| self.body.stops.iter().find(|s| s.key == *k)).cloned();
        let cr = theme.cursor_ring();
        let motion = theme.motion();
        let curve = crate::motion::Curve::from_table(&motion.cursor_curve);
        match stop {
            Some(st) => {
                let local = [st.rect.x as f64 - origin.0, st.rect.y as f64 - origin.1, st.rect.w as f64, st.rect.h as f64];
                for (a, t) in self.halo.iter_mut().zip(local) {
                    if self.halo_shown && self.cursor.travels { a.set_on(now, t, motion.cursor, curve) } else { a.jump(t) }
                }
                self.halo_shown = true;
                let [x, y, w, h] = [0, 1, 2, 3].map(|i| self.halo[i].value(now));
                let sp = cr.spread;
                let row = Rect::new(origin.0 + x, origin.1 + y, origin.0 + x + w, origin.1 + y + h);
                let rect = row.inflate(sp, sp);
                let fill = theme.box_style(Role::Cursor, None).fill;
                let mut p = Painter::new(&mut self.win.card.scene, &mut self.halo_nodes, Some(body_clip));
                p.rect(ui::irect(rect), cr.color.with_alpha(cr.color.a * alpha), (st.radius + sp) as f32);
                p.rect(ui::irect(row), fill.with_alpha(fill.a * alpha), st.radius as f32);
                p.finish();
            }
            None => {
                self.halo_shown = false;
                let p = Painter::new(&mut self.win.card.scene, &mut self.halo_nodes, None);
                p.finish();
            }
        }
        self.cursor.travels = false;
        self.wake_by(module_wake);
        if d.animating {
            self.wake = Some(now);
        }
    }

    /// The content wakes at `at` too, if that comes first.
    fn wake_by(&mut self, at: Option<Instant>) {
        self.wake = self.wake.into_iter().chain(at).min();
    }

    /// Whether the content asks for frames on its own (a marquee, a fade).
    pub fn content_animating(&self, now: Instant) -> bool {
        self.wake.is_some_and(|w| w <= now)
    }

    /// Whether the frames asked for land somewhere: the card or a tween in
    /// it moving, not only a loop such as the power flow's chevrons.
    pub fn settling(&self, now: Instant) -> bool {
        self.animating(now) || self.content_settling
    }

    /// The smallest scroll that shows the cursor row.
    fn follow(&mut self, theme: &Theme) {
        let Some(st) = self.body.stops.get(self.cursor.index) else { return };
        // A floating list keeps its own rows in view.
        if self.body.in_float(&st.key) {
            return;
        }
        let now = Instant::now();
        let scroll = self.scroll.value(now);
        let top = st.rect.y as f64 - self.viewport.y as f64 + scroll;
        let (h, view) = (st.rect.h as f64, self.viewport.h as f64);
        let next = crate::scroll::follow(top, h, scroll, view, self.content_h);
        if (next - scroll).abs() > 0.5 {
            // With the halo it keeps in view, on the same clock.
            let m = theme.motion();
            self.scroll.set_on(now, next, m.cursor, crate::motion::Curve::from_table(&m.cursor_curve));
        }
    }

    /// `Panel::start` with the store in reach, then the cursor's start
    /// asked again, since a panel may only know it once it has read the
    /// store.
    pub fn start(&mut self, store: &Store, runtime: &Runtime) -> Vec<Out> {
        self.wants.set(&self.module.wants(store));
        let mut fx = Effect::new(store, runtime);
        self.module.start(&mut fx);
        if let Some(key) = self.module.cursor_start() {
            self.cursor.key = Some(key);
        }
        fx.outs()
    }

    /// Enter on `stop` as though the cursor sat there: the stop drawn with
    /// its words where there is one, so an IPC verb naming a stop by its
    /// words reaches the panel's own value.
    pub fn activate(&mut self, stop: On, store: &Store, runtime: &Runtime) -> Vec<Out> {
        if !self.open {
            return Vec::new();
        }
        let stop = self.body.stops.iter().find(|st| st.key == stop).map_or(stop, |st| st.key.clone());
        let mut fx = Effect::new(store, runtime);
        self.module.activate(&stop, &mut fx);
        fx.outs()
    }

    /// The header's buttons by their action, as last drawn.
    pub fn head_boxes(&self) -> Vec<(&str, IRect)> {
        self.head.hits.iter().filter_map(|h| Some((h.on.as_deref()?, h.rect))).collect()
    }

    /// Every quick settings piece's box by its key, as last drawn, then
    /// every other stop's (a slider's track, a menu's rows).
    pub fn quick_boxes(&self) -> Vec<(String, IRect)> {
        let mut out = self.body.keyed.clone();
        for st in &self.body.stops {
            if !out.iter().any(|(k, _)| st.key == *k) {
                out.push((st.key.to_string(), st.rect));
            }
        }
        out
    }

    /// The clipboard's text into the field holding the keyboard.
    pub fn paste(&mut self, text: String, store: &Store, runtime: &Runtime) -> Vec<Out> {
        if !self.open || !self.module.editing() {
            return Vec::new();
        }
        let mut fx = Effect::new(store, runtime);
        self.module.edit(Edit::Paste(text), &mut fx);
        fx.outs()
    }

    pub fn key(&mut self, name: Key, store: &Store, runtime: &Runtime) -> Vec<Out> {
        if !self.open {
            return Vec::new();
        }
        if let Some(back) = self.back.as_ref().filter(|_| name == Key::Back && !self.module.editing()) {
            return vec![Out::Back(back.id, back.from)];
        }
        let mut fx = Effect::new(store, runtime);
        if self.module.editing() {
            let edit = match name {
                Key::Escape => Edit::Cancel,
                Key::Tab(_) => Edit::Tab,
                Key::Activate => Edit::Submit,
                Key::Edit(k, mods, t) => Edit::Key(k, mods, t),
                Key::Back | Key::Text(_) | Key::Move(..) => return Vec::new(),
            };
            self.module.edit(edit, &mut fx);
            return fx.outs();
        }
        match drive(self.module.as_mut(), &mut self.cursor, &self.body.stops, name, &mut fx) {
            Driven::Escape => return vec![Out::Close],
            Driven::Walked => {
                self.touch.settle();
                self.follow(&store.theme.theme);
            }
            Driven::Done => {}
        }
        fx.outs()
    }

    fn hit_at(&self, x: f64, y: f64) -> Option<(bool, ui::Hit)> {
        let in_body = self.viewport.intersects(&IRect::new(x.floor() as i32, y.floor() as i32, 1, 1)) || self.body.over_float(x, y);
        if in_body && let Some(h) = self.body.hit(x, y) {
            return Some((true, h.clone()));
        }
        self.head.hit(x, y).map(|h| (false, h.clone()))
    }

    /// The pointer moved, or left (`None`). True when what is under it
    /// changed.
    pub fn pointer(&mut self, at: Option<(f64, f64)>, store: &Store, runtime: &Runtime) -> bool {
        let mut dragged = false;
        if let (Some(drag), Some((x, y))) = (self.dragging.as_mut(), at) {
            let (path, what) = match drag {
                Drag::Track { path, rect, inset } => (path.clone(), Some(What::Fraction(ui::track_fraction(*rect, *inset, x)))),
                Drag::Free { path, at, moved } => {
                    let (dx, dy) = (x - at.0, y - at.1);
                    *at = (x, y);
                    *moved |= dx != 0.0 || dy != 0.0;
                    dragged = *moved;
                    (path.clone(), (dx != 0.0 || dy != 0.0).then_some(What::Drag(dx, dy)))
                }
            };
            if let Some(what) = what
                && let Some(on) = self.body.hits.iter().chain(self.head.hits.iter()).find(|h| h.path == path).and_then(|h| h.on.clone())
            {
                let mut fx = Effect::new(store, runtime);
                self.module.event(&Event { on, what, button: Button::Left }, &mut fx);
                fx.none("drag");
            }
        }
        let hit = at.and_then(|(x, y)| self.hit_at(x, y));
        let (body_hover, head_hover) = match &hit {
            Some((true, h)) => (Some(h.path.clone()), None),
            Some((false, h)) => (None, Some(h.path.clone())),
            None => (None, None),
        };
        let changed = dragged || self.body.hover != body_hover || self.head.hover != head_hover;
        let before = self.hovered_stop();
        self.body.hover = body_hover;
        self.head.hover = head_hover;
        let after = self.hovered_stop();
        if after != before {
            self.module.pointed(after.as_ref());
        }
        // A row the pointer reaches takes the cursor, without the ring.
        if let Some((true, h)) = &hit
            && let Some(stop) = &h.stop
            && (self.cursor.key.as_ref() != Some(stop) || !self.cursor.active)
        {
            self.cursor.key = Some(stop.clone());
            self.cursor.active = true;
            self.cursor.keyed = false;
        }
        let on_card = at.is_some_and(|(x, y)| self.win.on_card(x, y));
        if !on_card && self.cursor.active && !self.cursor.keyed {
            self.cursor.active = false;
        }
        changed
    }

    /// Whether the pointer is over something that answers a click.
    pub fn hand(&self) -> bool {
        let on = |ui: &Ui| ui.hover.as_ref().and_then(|p| ui.hits.iter().find(|h| &h.path == p)).is_some_and(|h| h.on.is_some());
        on(&self.body) || on(&self.head)
    }

    /// The tooltip the hit under the pointer carries, with its rect.
    pub fn tooltip(&self) -> Option<(String, IRect)> {
        let find = |ui: &Ui| ui.hover.as_ref().and_then(|p| ui.hits.iter().find(|h| &h.path == p)).and_then(|h| h.tip.clone().map(|t| (t, h.rect)));
        find(&self.body).or_else(|| find(&self.head))
    }

    pub fn press(&mut self, x: f64, y: f64, store: &Store, runtime: &Runtime) {
        let hit = self.hit_at(x, y);
        self.pressed = hit.as_ref().map(|(_, h)| h.path.clone());
        self.body.pressed = self.pressed.clone();
        self.head.pressed = self.pressed.clone();
        let Some((_, h)) = hit else { return };
        match h.what {
            ui::HitWhat::Drag => self.dragging = Some(Drag::Free { path: h.path.clone(), at: (x, y), moved: false }),
            ui::HitWhat::Track(inset) => {
                self.dragging = Some(Drag::Track { path: h.path.clone(), rect: h.rect, inset });
                if let Some(e) = Ui::event(&h, x, Button::Left) {
                    let mut fx = Effect::new(store, runtime);
                    self.module.event(&e, &mut fx);
                    fx.none("press");
                }
            }
            _ => {}
        }
    }

    pub fn release(&mut self, x: f64, y: f64, button: Button, store: &Store, runtime: &Runtime) -> Vec<Out> {
        let pressed = self.pressed.take();
        self.body.pressed = None;
        self.head.pressed = None;
        // A free drag let go where it was pressed is a click.
        if self.dragging.take().is_some_and(|d| !matches!(d, Drag::Free { moved: false, .. })) {
            return Vec::new();
        }
        let hit = self.hit_at(x, y);
        let on_card = self.win.on_card(x, y);
        if !on_card && pressed.is_none() {
            return vec![Out::Close];
        }
        let Some((_, h)) = hit.filter(|(_, h)| Some(&h.path) == pressed.as_ref()) else { return Vec::new() };
        let Some(e) = Ui::event(&h, x, button) else { return Vec::new() };
        if e.on == "close" {
            return vec![Out::Close];
        }
        if let Some(back) = self.back.as_ref().filter(|_| e.on == "back") {
            return vec![Out::Back(back.id, back.from)];
        }
        let mut fx = Effect::new(store, runtime);
        self.module.event(&e, &mut fx);
        self.cursor.take(self.module.as_mut(), &self.body.stops);
        let r = h.rect;
        let along = if self.place.edge.is_vertical() { r.y as f64 + r.h as f64 / 2.0 } else { r.x as f64 + r.w as f64 / 2.0 };
        fx.outs()
            .into_iter()
            .map(|out| match out {
                Out::Menu(id, None) => Out::Menu(id, Some(along)),
                out => out,
            })
            .collect()
    }

    /// A scroll of `dx`, `dy` wheel notches: a scroll region under the
    /// pointer takes both axes (a pane the host moves a control height a
    /// notch, as WheelHandler's angleDelta over 120 does), a track under it
    /// steps on a vertical one, and anything else scrolls the body
    /// vertically by `travel`, the same frame read as a wheel's or a
    /// touchpad's.
    #[allow(clippy::too_many_arguments)]
    pub fn scroll(&mut self, x: f64, y: f64, (dx, dy): (f64, f64), (across, travel): (Travel, Travel), store: &Store, runtime: &Runtime) -> Vec<Out> {
        let (view, ms) = (self.viewport.h as f64, Clock::SpatialFast.ms(&store.theme.theme));
        if let Travel::Lift(_) = travel {
            let max = (self.content_h - view).max(0.0);
            self.touch.travel(travel, self.scroll.target(), max, crate::scroll::BODY_NOTCH, view, ms, store.theme.theme.motion_scale);
            return Vec::new();
        }
        self.paced = true;
        let point = IRect::new(x.floor() as i32, y.floor() as i32, 1, 1);
        if (self.viewport.intersects(&point) || self.body.over_float(x, y))
            && let Some(h) = self.body.scroll_hit(x, y).cloned()
            && let Some(on) = h.on.clone()
        {
            // A touchpad's pixels move it as far as they move the body.
            let px = |t: Travel| if let Travel::Pixels { px, .. } = t { Some(px) } else { None };
            let what = match (px(across), px(travel)) {
                (None, None) => What::Scroll(dx, dy),
                (x, y) => What::Pan(x.unwrap_or(0.0), y.unwrap_or(0.0)),
            };
            match what {
                What::Pan(_, y) => self.body.scroll(&h.path, -y, false),
                _ => self.body.scroll(&h.path, -dy * store.theme.theme.space.control_height, true),
            }
            let mut fx = Effect::new(store, runtime);
            self.module.event(&Event { on, what, button: Button::Left }, &mut fx);
            return fx.outs();
        }
        if dy == 0.0 {
            return Vec::new();
        }
        let up = dy < 0.0;
        if let Some((_, h)) = self.hit_at(x, y)
            && matches!(h.what, ui::HitWhat::Track(_))
            && let Some(on) = h.on.clone()
        {
            let mut fx = Effect::new(store, runtime);
            self.module.event(&Event { on, what: What::Wheel(if up { 1 } else { -1 }), button: Button::Left }, &mut fx);
            return fx.outs();
        }
        let max = (self.content_h - view).max(0.0);
        if max <= 0.0 {
            return Vec::new();
        }
        // A notch glides on `effectsFast`, which never overshoots an end,
        // as the launcher's does.
        if let Some((next, glide)) = self.touch.travel(travel, self.scroll.target(), max, crate::scroll::BODY_NOTCH, view, ms, store.theme.theme.motion_scale) {
            if glide {
                let theme = &store.theme.theme;
                self.scroll.set_on(Instant::now(), next, Clock::EffectsFast.ms(theme), Clock::EffectsFast.curve());
            } else {
                self.scroll.jump(next);
            }
        }
        Vec::new()
    }
}

/// The first key only reveals the cursor where it sits;
/// above one column the stops are a grid, vertical steps a whole row and
/// horizontal stops at the ends of its own.
pub fn step(index: usize, count: usize, active: bool, dx: i32, dy: i32, columns: usize) -> usize {
    if count == 0 {
        return 0;
    }
    let clamp = |i: i64| i.clamp(0, count as i64 - 1) as usize;
    let index = index as i64;
    if !active {
        return clamp(index);
    }
    let cols = columns.max(1) as i64;
    if dy != 0 {
        clamp(index + dy as i64 * cols)
    } else if cols == 1 {
        clamp(index + dx as i64)
    } else {
        let start = (clamp(index) as i64 / cols) * cols;
        clamp((index + dx as i64).clamp(start, start + cols - 1))
    }
}

/// The stop an arrow from `from` lands on by the boxes on screen: Up and
/// Down the closest row past this one, Left and Right the closest stop
/// along this row, each the one nearest across; none there stays put.
pub fn nearest(stops: &[ui::Stop], from: usize, dx: i32, dy: i32) -> usize {
    let a = stops[from].rect;
    let centre = |r: IRect| (r.x as f64 + r.w as f64 / 2.0, r.y as f64 + r.h as f64 / 2.0);
    let (ax, ay) = centre(a);
    let mut best: Option<(i32, f64, usize)> = None;
    for (i, st) in stops.iter().enumerate() {
        let r = st.rect;
        let (rx, ry) = centre(r);
        let (along, across) = if dy != 0 {
            (if dy > 0 { r.y - a.bottom() } else { a.y - r.bottom() }, (rx - ax).abs())
        } else {
            if r.y >= a.bottom() || r.bottom() <= a.y {
                continue;
            }
            (if dx > 0 { r.x - a.right() } else { a.x - r.right() }, (ry - ay).abs())
        };
        if i == from || along < 0 {
            continue;
        }
        if best.is_none_or(|(d, c, _)| along < d || (along == d && across < c)) {
            best = Some((along, across, i));
        }
    }
    best.map_or(from, |(.., i)| i)
}

#[cfg(test)]
mod tests {
    use super::{Edge, Ends, Place, nearest, step};
    use fs_info::notifications::position_spec;

    fn place(edge: Edge) -> Place {
        let ends = Ends { along: 1080.0, inset_start: 6.0, inset_end: 6.0, radius: 0.0 };
        Place { edge, output: (1920.0, 1080.0), line_at: 160.0, ends, far_inset: 6.0, anchor: None }
    }

    #[test]
    fn a_stack_clears_the_line_and_sits_beside_a_side_one() {
        let i = place(Edge::Left).insets();
        assert_eq!((i.left, i.right, i.top, i.bottom), (160.0, 6.0, 6.0, 6.0));
        let i = place(Edge::Top).insets();
        assert_eq!((i.top, i.bottom, i.left, i.right), (160.0, 6.0, 6.0, 6.0));
        let spec = position_spec(Some("bottom-right"));
        let c = place(Edge::Left).corner(spec);
        assert!(c.left && !c.right && c.bottom);
        assert!(place(Edge::Right).corner(position_spec(Some("top-left"))).right);
        assert_eq!(place(Edge::Top).corner(spec), spec);
    }

    #[test]
    fn the_first_key_reveals_and_the_rest_walk() {
        assert_eq!(step(0, 3, false, 0, 1, 1), 0);
        assert_eq!(step(0, 3, true, 0, 1, 1), 1);
        assert_eq!(step(2, 3, true, 0, 1, 1), 2);
        assert_eq!(step(0, 1, true, 0, 1, 1), 0);
        assert_eq!(step(5, 3, false, 0, 1, 1), 2);
    }

    #[test]
    fn spatial_arrows_land_on_the_nearest_box_in_their_direction() {
        use fs_types::IRect;
        let stop = |x, y, w, h| crate::ui::Stop { key: "".into(), rect: IRect::new(x, y, w, h), radius: 0.0 };
        // Two buttons at the right end of a short row, then a grid of two
        // 178 wide tiles, the second row's first tile split by its arrow.
        let stops = [
            stop(284, 0, 36, 36),
            stop(332, 0, 36, 36),
            stop(0, 48, 178, 48),
            stop(190, 48, 178, 48),
            stop(0, 108, 142, 48),
            stop(142, 108, 36, 48),
            stop(190, 108, 178, 48),
        ];
        assert_eq!(nearest(&stops, 1, 0, 1), 3);
        assert_eq!(nearest(&stops, 3, 0, -1), 0);
        assert_eq!(nearest(&stops, 2, 0, -1), 0);
        assert_eq!(nearest(&stops, 4, 1, 0), 5);
        assert_eq!(nearest(&stops, 5, 1, 0), 6);
        assert_eq!(nearest(&stops, 6, -1, 0), 5);
        assert_eq!(nearest(&stops, 5, 0, -1), 2);
        assert_eq!(nearest(&stops, 6, 0, 1), 6);
        assert_eq!(nearest(&stops, 0, -1, 0), 0);
    }

    #[test]
    fn a_grid_steps_weeks_and_stops_at_its_row() {
        assert_eq!(step(3, 14, true, 0, 1, 7), 10);
        assert_eq!(step(6, 14, true, 1, 0, 7), 6);
        assert_eq!(step(7, 14, true, -1, 0, 7), 7);
    }
}

/// What a key press means to a panel.
#[derive(Clone, Debug, PartialEq)]
pub enum Key {
    Escape,
    Tab(i32),
    Move(i32, i32),
    Activate,
    Back,
    Text(String),
    /// A key into the field that holds the keyboard, with what it types.
    Edit(crate::ui::field::Key, crate::ui::field::Modifiers, Option<String>),
}


