//! The bar: three regions out of `bar.layout`
//! (fs-chrome's resolver), the room rule that shares the strip between them
//! (free labels give ground first, then whole cells hide from an end
//! region's inner edge), on whichever edge `bar.position` names, painted as
//! wingpanel's band. `bar.style` picks the band's paint (read off the
//! wallpaper, or solid, or solid with `corners` filleted into the desktop on
//! the bar's own window). With the screen frame on, the window is the whole
//! output and paints the ring, strip included, under its cells.
//!
//! The bar is the host: the window, its edge and zone, the joins, the
//! band's paint, the input region and the resolved layout. What it carries
//! is its [`Body`]: the strip of cells, or the sidebar's column. Cells are
//! [`cell::Cell`]s in `cells/`, placed as [`slot::Slot`]s.

pub mod cell;
pub mod cells;
pub mod slot;

use std::time::{Duration, Instant};

use fs_chrome::bar::layout::{self, Builtin, Entry, Label, Rails, Resolved};
use fs_chrome::bar::panels::{self, PanelId};
use fs_chrome::frame::{self, Gaps};
use fs_types::{Edge, IRect, Insets, Region};
use fs_theme::palette::ColorRole;
use fs_theme::barpaint;
use fs_theme::color::Rgba;
use fs_theme::style::{Glow, Role};
use fs_theme::theme::{BarStyle, Theme};

use crate::settings::Layout;
use serde_json::{Value, json};
use vello_cpu::kurbo::{Arc, BezPath, Point, Rect, RoundedRect, Shape, SvgArc, Vec2};

use crate::scene::{NodeId, Paint, Scene};
use crate::store::{Store, Topic};
use crate::surfaces::card::Join;
use crate::surfaces::sidebar::{self, Sidebar};
use crate::paint::{Kit, Painter};
use cell::{Action, Button, Env};
use cells::{app_menu::AppMenu, tray::Tray, workspaces::Workspaces};
use slot::{Pass, Slot};

/// The two cells whose text runs free, in the order they keep their room.
const LABELS: [Builtin; 2] = [Builtin::NowPlaying, Builtin::ActiveWindow];
/// Nodes held behind every cell for the strip's own paint.
const STRIP_NODES: usize = 6;
/// How long after it maps the strip holds its cells' size clocks off, so a
/// session's first answers land as one layout.
const REVEAL: Duration = Duration::from_millis(1500);

/// The theme's paint for the band and the ring.
struct Style {
    bar_style: BarStyle,
    /// The fillets' radius under `corners` with no ring, 0 otherwise: the
    /// window reaches this far past the band into the desktop.
    corners: f64,
    thickness: f64,
    /// The cells' room across a vertical strip (`Look::cell_width`).
    cell_width: f64,
    margin: f64,
    inset: f64,
    gap: f64,
    frame: (bool, f64, f64),
    /// `layout: sidebar`: its width open and as the rail, which take the
    /// place of the cells' thickness.
    sidebar: Option<(f64, f64)>,
}

impl Style {
    fn new(theme: &Theme, layout: Layout) -> Self {
        let s = &theme.space;
        Self {
            bar_style: theme.bar_style,
            corners: if theme.bar_style == BarStyle::Corners && !theme.frame_enabled() { theme.frame_radius } else { 0.0 },
            thickness: s.bar_cell_height,
            cell_width: s.bar_cell_width,
            margin: s.bar_margin,
            inset: s.sm,
            gap: s.sm,
            frame: (theme.frame_enabled() && layout != Layout::Sidebar, theme.frame_thickness, theme.frame_radius),
            sidebar: (layout == Layout::Sidebar).then_some((s.sidebar_width, s.sidebar_rail)),
        }
    }
}

/// What the band settled on and why (`bar paint`).
#[derive(Clone, Debug, PartialEq)]
pub struct PaintState {
    pub paint: barpaint::Paint,
    pub pin: barpaint::Pin,
    pub fullscreen: bool,
}

/// The band's and the ring's paint, none of it before the first.
#[derive(Clone, PartialEq)]
struct Paints {
    state: Option<PaintState>,
    /// The wingpanel band's ink and glow for its cells.
    band: Option<(Rgba, Vec<Glow<Rgba>>)>,
    /// The two inks a cell on a bare band picks between off its own stretch
    /// of wallpaper: the `light` paint's and the `dark` paint's.
    bare: Option<[(Rgba, Vec<Glow<Rgba>>); 2]>,
    fill: Option<Rgba>,
    /// The band's line facing the desktop, drawn round any join's gap.
    line: Option<(Rgba, f64)>,
    /// The ring's fill, line width and line colour.
    ring: (Rgba, f64, Rgba),
}

impl Paints {
    fn none() -> Self {
        Self { state: None, band: None, bare: None, fill: None, line: None, ring: (Rgba::TRANSPARENT, 0.0, Rgba::TRANSPARENT) }
    }
}

/// What the bar carries.
pub enum Body {
    Strip(Strip),
    /// `layout: sidebar`: the card column drawn instead of cells.
    Sidebar(Box<Sidebar>),
}

/// The cells along the strip and the room it last gave them.
pub struct Strip {
    pub slots: Vec<Slot>,
    room: Room,
    /// Cells built (a new theme or layout) and not yet read in full: that
    /// read places them where they were rather than growing every one of
    /// them out of nothing, which blanked the strip on each wallpaper change.
    rebuilt: bool,
}

pub struct Bar {
    pub scene: Scene,
    style: Style,
    edge: Edge,
    paints: Paints,
    pub resolved: Resolved,
    pub body: Body,
    strip_nodes: Vec<NodeId>,
    strip_key: Option<String>,
    /// The gaps joined cards open in the lines, `[start, end)` along each:
    /// the strip's own, and a frame ring's side a walled card runs out to.
    gaps: Vec<(Edge, (i32, i32))>,
    line_rects: Vec<IRect>,
    pub output: String,
    /// The scale the bar's surface draws at, which its cells' pictures are
    /// made at.
    pub raster: f64,
    pub hover: Option<usize>,
    /// The bar is off screen (a fullscreen window over it): nothing runs a
    /// clock.
    hidden: bool,
    /// The output is idle (screensaver or lock up): marquees hold still.
    idle: bool,
    /// The exclusive zone last handed to the bar's layer.
    pub reserved: i32,
    /// The compositor's outer gap on the bar's own edge.
    gap_out: i32,
    born: Instant,
    /// The sidebar folded to its rail (state.json's `sidebarCollapsed`).
    collapsed: bool,
    /// The input region the window was last given.
    pub input_sent: Option<Vec<IRect>>,
}

/// Strip room as last laid out, for `bar room`.
#[derive(Default, Clone)]
struct Room {
    slack: f64,
    cells: [usize; 3],
    hidden: [usize; 3],
}

impl Bar {
    pub fn new(edge: Edge, theme: &Theme, layout: Layout) -> Self {
        let style = Style::new(theme, layout);
        let mut bar = Self {
            scene: Scene::new(1, 1),
            style,
            edge,
            paints: Paints::none(),
            resolved: layout::resolve(None, &[]),
            body: Body::Strip(Strip { slots: Vec::new(), room: Room::default(), rebuilt: true }),
            strip_nodes: Vec::new(),
            strip_key: None,
            gaps: Vec::new(),
            line_rects: Vec::new(),
            output: String::new(),
            raster: 1.0,
            hover: None,
            hidden: false,
            idle: false,
            reserved: 0,
            gap_out: 0,
            born: Instant::now(),
            collapsed: false,
            input_sent: None,
        };
        let (w, h) = bar.placed_size(true);
        bar.scene = Scene::new(w, h);
        bar.rebuild();
        bar
    }

    pub fn edge(&self) -> Edge {
        self.edge
    }

    pub fn hidden(&self) -> bool {
        self.hidden
    }

    /// Off screen under a fullscreen window and back: the cells hear it at
    /// once, since no paint reaches them while the bar has no window.
    pub fn set_hidden(&mut self, hidden: bool) {
        self.hidden = hidden;
        match &mut self.body {
            Body::Strip(strip) => {
                for slot in &mut strip.slots {
                    slot.cell.visible(!hidden);
                }
            }
            Body::Sidebar(sb) => sb.visible(!hidden),
        }
    }

    /// The sidebar's column, under `layout: sidebar`.
    pub fn sidebar(&self) -> Option<&Sidebar> {
        match &self.body {
            Body::Sidebar(sb) => Some(sb),
            Body::Strip(_) => None,
        }
    }

    pub fn sidebar_mut(&mut self) -> Option<&mut Sidebar> {
        match &mut self.body {
            Body::Sidebar(sb) => Some(sb),
            Body::Strip(_) => None,
        }
    }

    /// The strip's slots, none under the sidebar.
    fn slots(&self) -> &[Slot] {
        match &self.body {
            Body::Strip(strip) => &strip.slots,
            Body::Sidebar(_) => &[],
        }
    }

    /// Folds the sidebar to its rail or opens it; true when its thickness
    /// moved, which re-places the window.
    pub fn set_collapsed(&mut self, collapsed: bool) -> bool {
        if collapsed == self.collapsed {
            return false;
        }
        let before = self.thickness();
        self.collapsed = collapsed;
        self.strip_key = None;
        // The rail's rows are not walked by the keys (`sidebar focus` refuses it).
        if let Some(sb) = self.sidebar_mut().filter(|_| collapsed) {
            sb.map.cursor = None;
        }
        before != self.thickness()
    }

    /// `sidebar status`, none under the bar layout.
    pub fn sidebar_status(&self) -> Option<Value> {
        let sb = self.sidebar()?;
        Some(sb.status(self.collapsed, self.edge, self.thickness()))
    }

    /// A press on hit `i`; under the sidebar it may lift a minimap icon.
    /// True when the press is on a minimap icon, whose long press needs a
    /// pass to schedule its wake.
    pub fn sidebar_press(&mut self, i: usize, at: (f64, f64)) -> bool {
        let Some(sb) = self.sidebar_mut() else { return false };
        sb.press(i, at);
        sb.map.drag.is_some()
    }

    /// The pointer moved with a button held.
    pub fn sidebar_motion(&mut self, at: (f64, f64)) -> crate::surfaces::sidebar::minimap::Moved {
        self.sidebar_mut().map_or(crate::surfaces::sidebar::minimap::Moved::Still, |sb| sb.map.motion(at))
    }

    /// A minimap press held past its long press goes to the overview:
    /// true when it did now.
    pub fn sidebar_hand_over(&mut self, now: Instant) -> bool {
        self.sidebar_mut().is_some_and(|sb| sb.map.hand_over(now))
    }

    /// The button let go over the sidebar: a drop's commands, or `None`
    /// when the press is a click.
    pub fn sidebar_release(&mut self, at: (f64, f64)) -> Option<Vec<crate::services::compositor::Command>> {
        self.sidebar_mut()?.release(at, Instant::now())
    }

    /// Whether hit `i` takes a click: a cell that is interactive, any
    /// control the sidebar drew.
    pub fn clickable(&self, i: usize) -> bool {
        match &self.body {
            Body::Sidebar(_) => true,
            Body::Strip(strip) => strip.slots.get(i).is_some_and(|s| s.view.interactive),
        }
    }

    /// The layout the strip was last styled for.
    pub fn chrome_layout(&self) -> Layout {
        if self.style.sidebar.is_some() { Layout::Sidebar } else { Layout::Bar }
    }

    pub fn framed(&self) -> bool {
        self.style.frame.0
    }

    /// `frame` in `debug dump`.
    pub fn frame_state(&self) -> Value {
        let (enabled, thickness, _) = self.style.frame;
        json!({"enabled": enabled, "thickness": fs_js::json_number(thickness)})
    }

    pub fn frame_thickness(&self) -> f64 {
        self.style.frame.1
    }

    /// The strip's extent across its edge, which is also its exclusive zone.
    pub fn thickness(&self) -> i32 {
        if let Some((open, rail)) = self.style.sidebar {
            return (if self.collapsed { rail } else { open }) as i32;
        }
        let across = if self.edge.is_vertical() { self.style.cell_width } else { self.style.thickness };
        (across + self.style.margin * 2.0) as i32
    }

    /// The exclusive zone the bar reserves. A floating band (no fill, no
    /// line) reserves only its outer margin and its cells, so the
    /// compositor's outer gap is all that sits between the cells and the
    /// windows, the same gap as at the screen's other edges. A solid strip
    /// reserves the whole of itself. The sidebar leaves the compositor's
    /// outer gap out of its zone, so a window starts at the column's edge
    /// and sits as far off the cards as the cards sit off the screen's.
    pub fn zone(&self) -> i32 {
        let t = self.thickness();
        if self.sidebar().is_some() {
            (t - self.gap_out).max(0)
        } else if self.floating() {
            t - self.style.margin as i32
        } else {
            t
        }
    }

    fn floating(&self) -> bool {
        if self.sidebar().is_some() {
            return false;
        }
        let fill = self.paints.fill.unwrap_or(Rgba::TRANSPARENT);
        let line = self.paints.line.is_some_and(|(c, w)| c.a > 0.0 && w > 0.0);
        !self.framed() && fill.a <= 0.0 && !line
    }

    fn vertical(&self) -> bool {
        self.edge.is_vertical()
    }

    /// The window's extent across its edge: the strip, and the fillets
    /// `corners` hangs past it.
    pub fn across(&self) -> i32 {
        self.thickness() + self.style.corners as i32
    }

    /// Whether the window is the strip and nothing else, rather than a
    /// framed output or a band with fillets past it, which take input on
    /// the strip alone.
    pub fn strip_only(&self) -> bool {
        !self.framed() && self.style.corners <= 0.0
    }

    /// The boxes of the window that take the pointer: under the sidebar its
    /// cards and controls alone, else the strip; `None` for the whole
    /// window.
    pub fn input_rects(&self) -> Option<Vec<IRect>> {
        if self.hidden {
            return Some(Vec::new());
        }
        match &self.body {
            Body::Sidebar(sb) => Some(sb.input_rects()),
            Body::Strip(_) if self.strip_only() => None,
            Body::Strip(_) => Some(vec![self.strip()]),
        }
    }

    /// The strip's own box in the window: the whole window, or the bar's
    /// edge of a framed one or of one carrying fillets.
    pub fn strip(&self) -> IRect {
        let IRect { w, h, .. } = self.scene.size;
        let t = self.thickness();
        if self.strip_only() {
            return IRect::new(0, 0, w, h);
        }
        match self.edge {
            Edge::Top => IRect::new(0, 0, w, t),
            Edge::Bottom => IRect::new(0, h - t, w, t),
            Edge::Left => IRect::new(0, 0, t, h),
            Edge::Right => IRect::new(w - t, 0, t, h),
        }
    }

    pub fn length(&self) -> i32 {
        let s = self.strip();
        if self.vertical() { s.h } else { s.w }
    }

    /// The scene size before the compositor has sent one: the thickness
    /// across and the current length along, or a placeholder.
    pub fn placed_size(&self, turned: bool) -> (i32, i32) {
        let IRect { w, h, .. } = self.scene.size;
        let t = self.across();
        if self.framed() {
            return (w.max(1), h.max(1));
        }
        match (turned, self.vertical()) {
            (false, true) => (t, h),
            (false, false) => (w, t),
            (true, true) => (t, 1),
            (true, false) => (1, t),
        }
    }

    pub fn set_edge(&mut self, edge: Edge) -> bool {
        if edge == self.edge {
            return false;
        }
        let turned = edge.is_vertical() != self.edge.is_vertical();
        self.edge = edge;
        self.gaps.clear();
        let (w, h) = self.placed_size(turned);
        self.scene = Scene::new(w, h);
        self.rebuild();
        true
    }

    pub fn resize(&mut self, width: i32, height: i32) {
        if (width, height) == (self.scene.size.w, self.scene.size.h) {
            return;
        }
        self.scene.resize(width, height);
        self.strip_key = None;
    }

    /// A new theme: every metric and ink. True when the strip's
    /// framing changed with it, which re-places the window.
    pub fn set_theme(&mut self, theme: &Theme, layout: Layout) -> bool {
        let framed = self.framed();
        self.style = Style::new(theme, layout);
        let (w, h) = self.placed_size(false);
        self.scene = Scene::new(w, h);
        self.rebuild();
        framed != self.framed()
    }

    /// `bar.layout` and `bar.modules` resolved again; a changed layout
    /// builds its cells afresh.
    pub fn set_layout(&mut self, resolved: Resolved) -> bool {
        if resolved.regions == self.resolved.regions {
            return false;
        }
        for w in &resolved.warnings {
            eprintln!("bar: {w}");
        }
        self.resolved = resolved;
        let size = self.scene.size;
        self.scene = Scene::new(size.w, size.h);
        self.rebuild();
        true
    }

    fn rebuild(&mut self) {
        self.strip_nodes.clear();
        self.strip_key = None;
        for _ in 0..STRIP_NODES {
            let id = self.scene.add(IRect::default(), Paint::Rect { fill: Rgba::TRANSPARENT, radius: 0.0 });
            self.scene.set_visible(id, false);
            self.strip_nodes.push(id);
        }
        self.hover = None;
        self.body = match self.style.sidebar {
            Some(_) => Body::Sidebar(Box::new(Sidebar::new())),
            None => {
                let mut slots: Vec<Slot> = Vec::new();
                for region in Region::ALL {
                    let entries = self.resolved.regions.get(region).to_vec();
                    for e in entries.iter().filter(|e| !e.collapsible) {
                        let unit = slots.last().map_or(0, |s| s.unit + 1);
                        slots.extend(Slot::rail(e, &entries, unit));
                    }
                }
                let room = match &self.body {
                    Body::Strip(strip) => strip.room.clone(),
                    Body::Sidebar(_) => Room::default(),
                };
                Body::Strip(Strip { slots, room, rebuilt: true })
            }
        };
        if self.hidden {
            self.set_hidden(true);
        }
        self.set_idle(self.idle);
    }

    /// What `region`'s chevron answers for: whether there is one, the
    /// entries it reads and what of them is drawn elsewhere. Under the
    /// sidebar the one chevron is the column's foot button, on the right.
    fn chevron(&self, region: Region) -> (bool, Vec<Entry>, Option<&'static [Builtin]>) {
        match self.sidebar() {
            Some(_) => (region == Region::Right, sidebar::chevron_entries(self.resolved.regions.get(Region::Right)), Some(sidebar::DRAWN)),
            None => {
                let entries = self.resolved.regions.get(region);
                (layout::has_chevron(entries), entries.to_vec(), None)
            }
        }
    }

    /// The entries `region`'s chevron holds, which `bar chevron status`
    /// lists.
    pub fn overflow_entries(&self, region: Region) -> Vec<Entry> {
        let (_, entries, drawn) = self.chevron(region);
        layout::overflow_entries(&entries, drawn)
    }

    /// The entries quick settings opened off `region`'s chevron shows as
    /// info tiles: what that chevron holds, less what the card draws
    /// itself.
    pub fn quick_extras(&self, region: Region) -> Vec<Entry> {
        let (_, entries, drawn) = self.chevron(region);
        layout::quick_extras(&entries, drawn)
    }

    /// The panel of the right region's nth panel-bearing cell, 1-based
    /// (`panel toggleAt`).
    pub fn panel_at(&self, n: i64) -> Option<PanelId> {
        panels::panel_at(&self.resolved, n)
    }

    /// Where the sidebar's control carrying `intent` sits along it.
    pub fn sidebar_anchor(&self, intent: crate::surfaces::sidebar::Intent) -> Option<f64> {
        self.sidebar()?.anchor_of(intent)
    }

    /// Where `region`'s chevron sits along the strip.
    pub fn chevron_anchor(&self, region: Region) -> Option<f64> {
        let i = self.slots().iter().position(|s| s.builtin == Some(Builtin::Chevron) && s.region == region)?;
        Some(self.slot_anchor(i))
    }

    /// The regions carrying a chevron, in the strip's order.
    pub fn chevron_regions(&self) -> Vec<Region> {
        Region::ALL.into_iter().filter(|r| self.has_chevron(*r)).collect()
    }

    /// `bar chevron status`: each region's chevron, the cells it collapses
    /// and whether its card is the one open (`open`), then the regions
    /// carrying one.
    pub fn chevron_status(&self, open: Option<Region>) -> Value {
        let mut regions = serde_json::Map::new();
        for r in Region::ALL {
            let chevron = self.has_chevron(r);
            let collapses: Vec<String> = if chevron { self.overflow_entries(r).iter().map(|e| e.name()).collect() } else { Vec::new() };
            regions.insert(r.as_str().into(), json!({"chevron": chevron, "collapses": collapses, "open": open == Some(r)}));
        }
        let names: Vec<&str> = self.chevron_regions().iter().map(|r| r.as_str()).collect();
        json!({"regions": regions, "chevronRegions": names})
    }

    pub fn has_chevron(&self, region: Region) -> bool {
        self.chevron(region).0
    }

    /// The strip with the pass its cells are read against, none under the
    /// sidebar.
    fn strip_pass<'a>(&'a mut self, store: &'a Store, now: Instant) -> Option<(&'a mut Strip, Pass<'a>)> {
        let along = self.length() as f64;
        let Body::Strip(strip) = &mut self.body else { return None };
        let animate = !strip.rebuilt && now.saturating_duration_since(self.born) > REVEAL;
        let env = Env { store, edge: self.edge, output: &self.output, raster: self.raster };
        Some((strip, Pass { env, band: self.paints.band.is_some(), animate, along, now }))
    }

    /// Re-reads the cells that read `topic` (all of them with `None`).
    pub fn read(&mut self, kit: &mut Kit, store: &Store, topic: Option<Topic>, now: Instant) {
        let Some((strip, pass)) = self.strip_pass(store, now) else { return };
        for slot in &mut strip.slots {
            if topic.is_none_or(|t| slot.cell.reads().contains(&t)) {
                slot.refresh(kit, &pass);
            }
        }
        if topic.is_none() {
            strip.rebuilt = false;
        }
    }

    /// Reads the cells whose own timer ran out.
    pub fn tick(&mut self, kit: &mut Kit, store: &Store, now: Instant) {
        let Some((strip, pass)) = self.strip_pass(store, now) else { return };
        for slot in &mut strip.slots {
            if slot.cell.wake().is_some_and(|t| t <= now) {
                slot.refresh(kit, &pass);
            }
        }
    }

    /// The pointer over the strip, handed to each cell that washes its own
    /// parts in the cell's own coordinates; true when the strip needs a pass.
    pub fn pointer(&mut self, kit: &mut Kit, over: Option<usize>, at: (f64, f64), store: &Store, now: Instant) -> bool {
        let strip = match &mut self.body {
            Body::Sidebar(sb) => return sb.hover(over),
            Body::Strip(strip) => strip,
        };
        let (mut redraw, mut relayout) = (false, false);
        for (i, s) in strip.slots.iter_mut().enumerate() {
            let local = (Some(i) == over).then(|| (at.0 - s.rect.x as f64, at.1 - s.rect.y as f64));
            if let Some(c) = s.cell.custom() {
                let (r, l) = c.pointer(local);
                s.dirty |= r;
                (redraw, relayout) = (redraw | r, relayout | l);
            }
        }
        if relayout {
            self.read(kit, store, Some(Topic::Compositor), now);
        }
        redraw
    }

    /// The slot under the pointer; true when it moved, which repaints
    /// every slot.
    pub fn set_hover(&mut self, hover: Option<usize>) -> bool {
        if hover == self.hover {
            return false;
        }
        self.hover = hover;
        if let Body::Strip(strip) = &mut self.body {
            for s in &mut strip.slots {
                s.dirty = true;
            }
        }
        true
    }

    /// `workspaces status`'s cell, when the strip carries one.
    pub fn workspaces_status(&self) -> Option<Value> {
        self.slots().iter().find_map(|s| s.builtin::<Workspaces>(Builtin::Workspaces)).map(Workspaces::status)
    }

    /// `debug r0Spinner`: the agent badge on the workspaces cell.
    pub fn spinner(&mut self, on: bool, now: Instant) {
        if let Body::Strip(strip) = &mut self.body {
            for ws in strip.slots.iter_mut().filter_map(|s| s.builtin_mut::<Workspaces>(Builtin::Workspaces)) {
                ws.spinner(on, now);
            }
        }
    }

    /// Which panel each cell has open; a chevron reads as open while the
    /// quick settings card it opened is up.
    pub fn set_open(&mut self, kit: &Kit, panel: Option<PanelId>, overflow: Option<Region>, now: Instant) {
        if let Body::Strip(strip) = &mut self.body {
            for slot in &mut strip.slots {
                slot.set_open(panel, overflow, kit, now);
            }
        }
    }

    /// The band's paint off `bar.style`, the shared wallpaper reading and
    /// the output's fullscreen state; true when it moved. The ring wears the
    /// same paint.
    pub fn update_paint(&mut self, kit: &mut Kit, store: &Store) -> bool {
        let g = store.compositor.gaps_out;
        self.gap_out = match self.edge {
            Edge::Top => g.top,
            Edge::Right => g.right,
            Edge::Bottom => g.bottom,
            Edge::Left => g.left,
        };
        let theme = &store.theme.theme;
        let pin = self.style.bar_style.pin();
        let fullscreen = store.compositor.snapshot.fullscreen_outputs.contains(&self.output);
        let stats = store.bar_paint.stats();
        let [r, g, b, _] = theme.colors.get(ColorRole::Background).to_u8();
        let blank = barpaint::Stats::flat([r, g, b]);
        let paint = Some(PaintState { paint: barpaint::decide(stats.as_ref(), &blank, fullscreen, pin), pin, fullscreen });
        let state = paint.as_ref().map(|p| p.paint.as_str());
        let bar = theme.box_style(Role::Bar, state);
        let ring = theme.box_style(Role::Frame, state);
        let line = ring.border.clone().unwrap_or(fs_theme::style::Line { color: Rgba::TRANSPARENT, width: 0.0 });
        let band_box = paint.as_ref().map(|_| (bar.ink, bar.ink_shadow.clone()));
        let bare_inks = paint.as_ref().map(|_| {
            [barpaint::Paint::Light, barpaint::Paint::Dark].map(|p| {
                let b = theme.box_style(Role::Bar, Some(p.as_str()));
                (b.ink, b.ink_shadow)
            })
        });
        let band_fill = paint.as_ref().map(|_| bar.fill);
        let band_edge = paint.as_ref().and_then(|_| bar.edge.as_ref().map(|l| (l.color, l.width)));
        let ring_box = (ring.fill, line.width, line.color);
        let next = Paints { state: paint, band: band_box, bare: bare_inks, fill: band_fill, line: band_edge, ring: ring_box };
        let changed = next != self.paints;
        if changed {
            let ink_changed = next.band != self.paints.band;
            self.paints = next;
            self.strip_key = None;
            if ink_changed {
                // Labels go semibold on a band.
                self.read(kit, store, None, Instant::now());
            }
        }
        changed
    }

    /// `bar paint`'s answer for this bar, null before its first paint. `cells` is the
    /// ink each placed cell wears, the band's own unless its stretch of a
    /// bare band read otherwise.
    pub fn paint_state(&self, store: &Store) -> Value {
        let Some(p) = &self.paints.state else { return Value::Null };
        let s = store.bar_paint.numbers();
        let cells: Vec<Value> = self
            .slots()
            .iter()
            .filter(|s| !s.rect.is_empty())
            .map(|s| json!({"name": s.name, "paint": s.ink.unwrap_or(p.paint).as_str()}))
            .collect();
        json!({
            "paint": p.paint.as_str(),
            "cells": cells,
            "source": store.bar_paint.source,
            "style": self.style.bar_style.as_str(),
            "mean": s.mean,
            "std": s.std,
            "acutance": s.acutance,
            "sampled": s.sampled,
            "fullscreen": p.fullscreen,
        })
    }

    /// Whether the band's paint reads the wallpaper under it: a band
    /// pinned solid starts no reading.
    pub fn reads_wallpaper(&self) -> bool {
        !matches!(self.style.bar_style, BarStyle::Solid | BarStyle::Corners)
    }

    pub fn line_rects(&self) -> &[IRect] {
        &self.line_rects
    }

    /// The joins cards publish (`join`): each one's edge, its
    /// start and width along that line and the fillets' reach.
    /// Every gap open this frame, one per edge at most.
    pub fn set_joins(&mut self, joins: &[Join]) {
        let gaps: Vec<(Edge, (i32, i32))> =
            joins.iter().map(|j| (j.edge, ((j.x - j.reach).round() as i32, (j.x + j.width + j.reach).round() as i32))).collect();
        if gaps != self.gaps {
            self.gaps = gaps;
            self.strip_key = None;
        }
    }

    /// The gap in the strip's own line.
    fn gap(&self) -> Option<(i32, i32)> {
        self.gaps.iter().find(|(e, _)| *e == self.edge).map(|(_, g)| *g)
    }

    /// One pass: budgets, positions and paint. Cheap enough per frame;
    /// unchanged nodes damage nothing.
    pub fn layout(&mut self, kit: &mut Kit, store: &Store, now: Instant) {
        if self.sidebar().is_some() {
            self.paint_strip();
            let anchor = self.strip_nodes.last().copied();
            let (strip, edge, collapsed, raster) = (self.strip(), self.edge, self.collapsed, self.raster);
            if let Body::Sidebar(sb) = &mut self.body {
                sb.draw(store, &self.output, collapsed, edge, strip, raster, kit, &mut self.scene, anchor, now);
            }
            return;
        }
        self.refit(kit, store, now);
        self.place(now);
        if self.fit_rooms(kit, store, now) {
            self.place(now);
        }
        self.ink_cells(store);
        self.paint_strip();
        let visible = !self.hidden;
        let edge = self.edge;
        let (band, bare) = (&self.paints.band, &self.paints.bare);
        let Body::Strip(strip) = &mut self.body else { return };
        for (i, slot) in strip.slots.iter_mut().enumerate() {
            if slot.rect.is_empty() {
                slot.hide(&mut self.scene);
                continue;
            }
            let ink = slot_ink(band, bare, slot.ink);
            slot.paint(kit, &mut self.scene, edge, self.hover == Some(i), ink, 1.0, visible, now);
        }
    }

    /// Each placed cell's ink off the stretch of wallpaper under it
    /// (`barpaint::cell`), read where the cell stands now, so a cell
    /// gliding across a bright-to-dark seam flips as it crosses.
    fn ink_cells(&mut self, store: &Store) {
        let bounds = self.strip();
        let vertical = self.edge.is_vertical();
        let Body::Strip(strip) = &mut self.body else { return };
        let Some(p) = &self.paints.state else {
            for slot in &mut strip.slots {
                slot.ink = None;
            }
            return;
        };
        let profile = store.bar_paint.profile.as_ref();
        for slot in &mut strip.slots {
            let r = slot.rect;
            slot.ink = match profile {
                Some(profile) if !r.is_empty() => {
                    let (from, to) = if vertical {
                        ((r.y - bounds.y) as f64 / bounds.h.max(1) as f64, (r.bottom() - bounds.y) as f64 / bounds.h.max(1) as f64)
                    } else {
                        ((r.x - bounds.x) as f64 / bounds.w.max(1) as f64, (r.right() - bounds.x) as f64 / bounds.w.max(1) as f64)
                    };
                    Some(barpaint::cell(p.paint, p.pin, &profile.span(from, to)))
                }
                _ => Some(p.paint),
            };
        }
    }

    /// Tells each self-drawn cell the room it has (its own extent plus the
    /// strip's slack, which the cell's own change cannot move); true when
    /// one measured again.
    fn fit_rooms(&mut self, kit: &mut Kit, store: &Store, now: Instant) -> bool {
        if self.length() <= 1 {
            return false;
        }
        let Some((strip, pass)) = self.strip_pass(store, now) else { return false };
        let slack = strip.room.slack;
        let mut moved = false;
        for slot in &mut strip.slots {
            let own = slot.extent(now);
            if slot.builtin_mut::<Tray>(Builtin::Tray).is_some_and(|t| t.room(own + slack)) {
                slot.refresh(kit, &pass);
                moved = true;
            }
        }
        moved
    }

    /// The two free labels share the room the cells leave
    /// (`labelCap`, `labelMin`); a moved budget measures its cell again.
    fn refit(&mut self, kit: &mut Kit, store: &Store, now: Instant) {
        let (inset, gap) = (self.style.inset, self.style.gap);
        let Some((strip, pass)) = self.strip_pass(store, now) else { return };
        let slots = &mut strip.slots;
        let rail = |slots: &[Slot], r: Region| {
            let exts: Vec<f64> = slots.iter().filter(|s| s.region == r && s.present()).map(|s| s.natural).collect();
            exts.iter().sum::<f64>() + gap * exts.len().saturating_sub(1) as f64
        };
        let rails = Rails { left: rail(slots, Region::Left), center: rail(slots, Region::Center), right: rail(slots, Region::Right) };
        let mut at = Vec::new();
        let mut labels = Vec::new();
        // Any other free label (Activity's title) first, so the window
        // title and the track stay last, the ones that take what is left.
        let named = LABELS.iter().filter_map(|b| slots.iter().position(|s| s.builtin == Some(*b) && s.present()));
        let others = (0..slots.len()).filter(|&i| !slots[i].builtin.is_some_and(|b| LABELS.contains(&b)) && slots[i].present());
        for i in others.chain(named).collect::<Vec<_>>() {
            let s = &slots[i];
            let Some(limits) = s.limits else { continue };
            labels.push(Label { region: s.region, extent: s.free_extent(), natural: s.free_natural(), cap: limits.cap, min: limits.min });
            at.push(i);
        }
        if labels.is_empty() {
            return;
        }
        let budgets = layout::label_budgets(pass.along, inset, gap, rails, &labels);
        for (i, budget) in at.into_iter().zip(budgets) {
            if (slots[i].budget - budget).abs() > 0.25 {
                slots[i].budget = budget;
                slots[i].refresh(kit, &pass);
            }
        }
    }

    /// The regions: the centre held at the middle between the two end
    /// rails, each end region fitting whole cells from its own anchored edge.
    fn place(&mut self, now: Instant) {
        let along = self.length() as f64;
        let (inset, gap) = (self.style.inset, self.style.gap);
        let bounds = self.strip();
        let across = if self.vertical() { self.style.cell_width } else { self.style.thickness };
        let margin = self.style.margin;
        let vertical = self.vertical();
        let Body::Strip(strip) = &mut self.body else { return };
        let exts = |slots: &[Slot], r: Region| -> Vec<(usize, f64)> {
            slots.iter().enumerate().filter(|(_, s)| s.region == r).map(|(i, s)| (i, s.extent(now))).filter(|(_, e)| *e > 0.0).collect()
        };
        let implicit = |e: &[(usize, f64)]| e.iter().map(|x| x.1).sum::<f64>() + gap * e.len().saturating_sub(1) as f64;
        let (left, center, right) = (exts(&strip.slots, Region::Left), exts(&strip.slots, Region::Center), exts(&strip.slots, Region::Right));
        let (li, ci, ri) = (implicit(&left), implicit(&center), implicit(&right));
        let floor = inset + gap + li;
        let ceiling = along - inset - gap - ri - ci;
        let middle = (along - ci) / 2.0;
        let c_at = floor.max(middle.min(ceiling));
        let left_room = (c_at - inset - gap).max(0.0);
        let right_room = (along - inset - gap - c_at - ci).max(0.0);
        // A rail's cells are one delegate to the region: kept or hidden whole.
        let units = |items: &[(usize, f64)], slots: &[Slot]| -> Vec<f64> {
            let mut out: Vec<(usize, f64)> = Vec::new();
            for (i, e) in items {
                match out.last_mut() {
                    Some((unit, ext)) if *unit == slots[*i].unit => *ext += gap + e,
                    _ => out.push((slots[*i].unit, *e)),
                }
            }
            out.into_iter().map(|u| u.1).collect()
        };
        let (left_units, center_units, mut right_rev) = (units(&left, &strip.slots), units(&center, &strip.slots), units(&right, &strip.slots));
        right_rev.reverse();
        let left_fit = layout::fit_extent(&left_units, gap, left_room);
        let right_fit = layout::fit_extent(&right_rev, gap, right_room);
        strip.room = Room {
            slack: along - inset * 2.0 - gap * 2.0 - li - ci - ri,
            cells: [left_units.len(), center_units.len(), right_rev.len()],
            hidden: [left_units.len() - left_fit.count, 0, right_rev.len() - right_fit.count],
        };

        let rect = |from: f64, extent: f64| -> IRect {
            let (a0, a1) = (from.round() as i32, (from + extent).round() as i32);
            if vertical {
                IRect::new(bounds.x + margin as i32, bounds.y + a0, across as i32, a1 - a0)
            } else {
                IRect::new(bounds.x + a0, bounds.y + margin as i32, a1 - a0, across as i32)
            }
        };
        for s in &mut strip.slots {
            s.rect = IRect::default();
        }
        let lay = |items: &[(usize, f64)], start: f64, clip: IRect, slots: &mut [Slot]| {
            let mut at = start;
            for (i, e) in items {
                slots[*i].rect = rect(at, *e);
                slots[*i].clip = clip;
                at += e + gap;
            }
        };
        let left_box = rect(inset, left_fit.extent);
        let right_box = rect(along - inset - right_fit.extent, right_fit.extent);
        lay(&left, inset, left_box, &mut strip.slots);
        lay(&center, c_at, bounds, &mut strip.slots);
        lay(&right, along - inset - ri, right_box, &mut strip.slots);
        for s in &mut strip.slots {
            if !s.rect.intersects(&s.clip) {
                s.rect = IRect::default();
            }
        }
    }

    /// The strip's own paint: the band's fill with its own line and
    /// `corners`' fillets, or the frame's ring with its line.
    fn paint_strip(&mut self) {
        let key = format!("{:?} {:?} {:?} {:?} {:?}", self.scene.size, self.gaps, self.edge, self.paints.state, self.paints.ring);
        if self.strip_key.as_deref() == Some(key.as_str()) {
            return;
        }
        self.strip_key = Some(key);
        let size = self.scene.size;
        let strip = self.strip();
        let len = self.length();
        let mut lines = Vec::new();
        let t = self.thickness() as f64;
        let edge = self.edge;
        let ring = self.paints.ring;
        let gap = self.gap();
        let all_gaps = self.gaps.clone();
        let band_fill = self.paints.fill;
        let mut p = Painter::new(&mut self.scene, &mut self.strip_nodes, None);
        if self.style.frame.0 {
            let (_, ft, fr) = self.style.frame;
            let on = |e: Edge| if e == edge { t } else { ft };
            let insets = Insets { top: on(Edge::Top), bottom: on(Edge::Bottom), left: on(Edge::Left), right: on(Edge::Right) };
            let g = frame::frame_geometry(size.w as f64, size.h as f64, insets, fr);
            let mut band = BezPath::new();
            band.extend(Rect::new(g.outer.x, g.outer.y, g.outer.x + g.outer.width, g.outer.y + g.outer.height).path_elements(0.1));
            let inner = Rect::new(g.inner.x, g.inner.y, g.inner.x + g.inner.width, g.inner.y + g.inner.height);
            band.extend(RoundedRect::from_rect(inner, g.radius).path_elements(0.1));
            let mut gaps = Gaps::default();
            for (e, (a, b)) in &all_gaps {
                let gap = Some((*a as f64, *b as f64));
                match e {
                    Edge::Top => gaps.top = gap,
                    Edge::Bottom => gaps.bottom = gap,
                    Edge::Left => gaps.left = gap,
                    Edge::Right => gaps.right = gap,
                }
            }
            let sr = frame::stroke_rect(g.inner, g.radius, ring.1);
            let line = frame::ring_line(fs_types::Rect::new(sr.x, sr.y, sr.width, sr.height), sr.radius, gaps);
            let mut path = BezPath::new();
            let s = &line.sides;
            for seg in [s.top, s.right, s.bottom, s.left].iter().flatten() {
                if (seg.x2 - seg.x1).abs() + (seg.y2 - seg.y1).abs() > 0.01 {
                    path.move_to((seg.x1, seg.y1));
                    path.line_to((seg.x2, seg.y2));
                }
            }
            for c in line.corners.iter().filter(|c| !c.gone) {
                let from = Point::new(c.x1, c.y1);
                path.move_to(from);
                let arc = SvgArc { from, to: Point::new(c.x2, c.y2), radii: Vec2::new(sr.radius, sr.radius), x_rotation: 0.0, large_arc: false, sweep: true };
                match Arc::from_svg_arc(&arc) {
                    Some(a) => path.extend(a.append_iter(0.05)),
                    None => path.line_to((c.x2, c.y2)),
                }
            }
            p.shape(size, Paint::Shape { fill: Some((band, ring.0)), strokes: vec![(path, ring.2, ring.1)] });
        } else {
            let (fill, line) = (band_fill.unwrap_or(Rgba::TRANSPARENT), self.paints.line);
            p.rect(strip, fill, 0.0);
            if let Some((color, width)) = line.filter(|(c, w)| c.a > 0.0 && *w > 0.0) {
                let t = width.round().max(1.0) as i32;
                let (start, end) = gap.unwrap_or((0, 0));
                let (start, end) = (start.clamp(0, len), end.clamp(start.clamp(0, len), len));
                let IRect { x, y, w, h } = strip;
                let segment = |a: i32, b: i32| match edge {
                    Edge::Top => IRect::new(x + a, y + h - t, b - a, t),
                    Edge::Bottom => IRect::new(x + a, y, b - a, t),
                    Edge::Left => IRect::new(x + w - t, y + a, t, b - a),
                    Edge::Right => IRect::new(x, y + a, t, b - a),
                };
                let (first, second) = (segment(0, start), segment(end, len));
                lines = vec![first, second];
                if start > 0 {
                    p.rect(first, color, 0.0);
                }
                if end < len {
                    p.rect(second, color, 0.0);
                }
            }
            let r = self.style.corners;
            if band_fill.is_some() && r > 0.0 {
                p.shape(size, Paint::Shape { fill: Some((fillets(edge, size, t, len as f64, r), fill)), strokes: Vec::new() });
            }
        }
        p.finish();
        self.line_rects = lines;
    }

    /// A frame in which only cells' own drawing moves (a badge's spinner):
    /// those slots repainted where they are, with no layout of the strip.
    /// False when anything along it changes, for a whole layout instead.
    pub fn step_in_place(&mut self, kit: &mut Kit, now: Instant) -> bool {
        let visible = !self.hidden;
        let vertical = self.edge.is_vertical();
        let edge = self.edge;
        let (band, bare) = (&self.paints.band, &self.paints.bare);
        let strip = match &mut self.body {
            Body::Sidebar(sb) => return visible && sb.step_rims(&mut self.scene, now),
            Body::Strip(strip) => strip,
        };
        if !strip.slots.iter_mut().all(|s| s.moves_in_place(kit, vertical, band.is_some(), now)) {
            return false;
        }
        for (i, slot) in strip.slots.iter_mut().enumerate() {
            if slot.rect.is_empty() || !(slot.drawing(kit, now) || slot.marquee_due(kit, visible, now)) {
                continue;
            }
            let ink = slot_ink(band, bare, slot.ink);
            slot.paint(kit, &mut self.scene, edge, self.hover == Some(i), ink, 1.0, visible, now);
        }
        true
    }

    /// A clock wanting a frame every vsync.
    pub fn animating(&mut self, kit: &Kit, now: Instant) -> bool {
        let visible = !self.hidden;
        match &mut self.body {
            Body::Sidebar(sb) => visible && sb.animating,
            Body::Strip(strip) => strip.slots.iter_mut().any(|s| s.animating(kit, visible, now)),
        }
    }

    pub fn marquee_due(&mut self, kit: &Kit, now: Instant) -> bool {
        let visible = !self.hidden;
        let Body::Strip(strip) = &mut self.body else { return false };
        strip.slots.iter_mut().any(|s| s.marquee_due(kit, visible, now))
    }

    /// The next time something holding still starts to move again (a
    /// marquee ending its hold).
    pub fn wake(&self, kit: &Kit, now: Instant) -> Option<Instant> {
        let visible = !self.hidden;
        match &self.body {
            Body::Sidebar(sb) => sb.wake.filter(|_| visible),
            Body::Strip(strip) => strip.slots.iter().filter_map(|s| s.wake(kit, visible, now)).min(),
        }
    }

    /// The output went idle (screensaver or lock) or came back: an idle
    /// bar's marquees hold still.
    pub fn set_idle(&mut self, idle: bool) {
        self.idle = idle;
        if let Body::Strip(strip) = &mut self.body {
            for slot in &mut strip.slots {
                slot.held = idle;
            }
        }
    }

    /// The slot under a point of the window, if it is the strip's.
    pub fn hit(&self, x: f64, y: f64) -> Option<usize> {
        let strip = match &self.body {
            Body::Sidebar(sb) => return sb.hit(x, y),
            Body::Strip(strip) => strip,
        };
        let (x, y) = (x.floor() as i32, y.floor() as i32);
        strip.slots.iter().position(|s| {
            let r = s.rect.intersect(&s.clip);
            !r.is_empty() && x >= r.x && x < r.right() && y >= r.y && y < r.bottom()
        })
    }

    pub fn click(&mut self, i: usize, button: Button, x: f64, y: f64, store: &Store) -> Action {
        let s = match &mut self.body {
            Body::Sidebar(sb) => return if button == Button::Left { sb.clicked(x, y) } else { Action::None },
            Body::Strip(strip) => &mut strip.slots[i],
        };
        let env = Env { store, edge: self.edge, output: &self.output, raster: self.raster };
        if !s.view.interactive {
            return Action::None;
        }
        s.cell.click(button, (x - s.rect.x as f64, y - s.rect.y as f64), &env)
    }

    /// One axis event over hit `i`: the workspaces cell sums a touchpad's
    /// fractions to a notch, every other cell steps once per event.
    pub fn wheel(&mut self, i: usize, vertical: f64, sideways: f64, store: &Store) -> Action {
        let s = match &mut self.body {
            Body::Sidebar(sb) => {
                sb.wheel(i, vertical);
                return Action::None;
            }
            Body::Strip(strip) => &mut strip.slots[i],
        };
        let env = Env { store, edge: self.edge, output: &self.output, raster: self.raster };
        if let Some(ws) = s.builtin_mut::<Workspaces>(Builtin::Workspaces) {
            return ws.wheel_by(vertical, sideways, &env);
        }
        if vertical == 0.0 { Action::None } else { s.cell.wheel(vertical < 0.0, &env) }
    }

    /// The anchor a tooltip hangs off (the tooltip surface is the
    /// panels'): the hovered cell's text, its rect in the window and the
    /// edge the card opens away from.
    pub fn tooltip(&self) -> Option<(String, IRect, Edge)> {
        let s = match &self.body {
            Body::Sidebar(sb) => return sb.tip(self.hover?).map(|(text, rect)| (text, rect, self.edge)),
            Body::Strip(strip) => strip.slots.get(self.hover?)?,
        };
        if let Some((text, start, extent)) = s.builtin::<Tray>(Builtin::Tray).and_then(Tray::tip_at) {
            let (start, extent) = (start.round() as i32, extent.round() as i32);
            let r = s.rect;
            let part = if self.vertical() { IRect::new(r.x, r.y + start, r.w, extent) } else { IRect::new(r.x + start, r.y, extent, r.h) };
            return Some((text, part, self.edge));
        }
        (!s.view.tooltip.is_empty()).then(|| (s.view.tooltip.clone(), s.rect, self.edge))
    }

    /// Where a panel's own cell sits along the strip, for an open with no
    /// click to read one off.
    pub fn panel_anchor(&self, id: PanelId) -> Option<f64> {
        let strip = match &self.body {
            Body::Sidebar(sb) => return sb.panel_anchor(id),
            Body::Strip(strip) => strip,
        };
        let s = strip.slots.iter().find(|s| s.view.panel == Some(id) && !s.rect.is_empty())?;
        Some(self.rect_anchor(s.rect))
    }

    /// Where the notification centre's own cell (the bell) or card sits.
    pub fn center_anchor(&self) -> Option<f64> {
        let strip = match &self.body {
            Body::Sidebar(sb) => return sb.center_anchor(),
            Body::Strip(strip) => strip,
        };
        let s = strip.slots.iter().find(|s| s.builtin == Some(Builtin::Bell) && !s.rect.is_empty())?;
        Some(self.rect_anchor(s.rect))
    }

    /// Where the title of the Mac app's menu `id` sits along the line.
    pub fn app_menu_anchor(&self, id: i32) -> Option<f64> {
        let strip = match &self.body {
            Body::Sidebar(sb) => return sb.anchor_of(crate::surfaces::sidebar::Intent::AppMenu(id)),
            Body::Strip(strip) => strip,
        };
        let s = strip.slots.iter().find(|s| s.builtin == Some(Builtin::AppMenu) && !s.rect.is_empty())?;
        let mid = s.builtin::<AppMenu>(Builtin::AppMenu)?.title_mid(id)?;
        Some(if self.vertical() { s.rect.y as f64 + mid } else { s.rect.x as f64 + mid })
    }

    /// Each title of the Mac app's menu on the strip: its id and its box
    /// along the line, from the strip's start. None on a vertical strip or
    /// a sidebar, which draw no titles.
    pub fn app_menu_titles(&self) -> Vec<(i32, f64, f64)> {
        let Body::Strip(strip) = &self.body else { return Vec::new() };
        if self.vertical() {
            return Vec::new();
        }
        let origin = self.strip().x;
        strip
            .slots
            .iter()
            .filter(|s| !s.rect.is_empty())
            .filter_map(|s| Some((s.rect.x - origin, s.builtin::<AppMenu>(Builtin::AppMenu)?)))
            .flat_map(|(x, cell)| cell.title_boxes().map(move |(id, start, extent)| (id, f64::from(x) + start, extent)))
            .collect()
    }

    /// The Mac menu title under a point of the bar.
    pub fn app_menu_at(&self, x: f64, y: f64) -> Option<i32> {
        let strip = match &self.body {
            Body::Sidebar(sb) => return sb.app_menu_at(x, y),
            Body::Strip(strip) => strip,
        };
        let s = &strip.slots[self.hit(x, y)?];
        let along = if self.vertical() { y - f64::from(s.rect.y) } else { x - f64::from(s.rect.x) };
        s.builtin::<AppMenu>(Builtin::AppMenu)?.title_at(along)
    }

    /// The Mac app's menu whose card is up, for its title's mark; true
    /// when the bar draws differently for it.
    pub fn set_app_menu(&mut self, open: Option<i32>) -> bool {
        match &mut self.body {
            Body::Sidebar(sb) => sb.set_app_menu(open),
            Body::Strip(strip) => strip.slots.iter_mut().filter_map(|s| s.builtin_mut::<AppMenu>(Builtin::AppMenu)).fold(false, |moved, cell| cell.set_open(open) || moved),
        }
    }

    fn rect_anchor(&self, r: IRect) -> f64 {
        if self.vertical() { r.y as f64 + r.h as f64 / 2.0 } else { r.x as f64 + r.w as f64 / 2.0 }
    }

    pub fn slot_anchor(&self, i: usize) -> f64 {
        let strip = match &self.body {
            Body::Sidebar(sb) => return sb.anchor(i),
            Body::Strip(strip) => strip,
        };
        let r = strip.slots[i].rect;
        if self.vertical() { r.y as f64 + r.h as f64 / 2.0 } else { r.x as f64 + r.w as f64 / 2.0 }
    }

    /// `bar room`'s answer for this bar.
    pub fn room(&self, kit: &Kit) -> Value {
        let strip = self.strip();
        let slots = self.slots();
        let label = |b: Builtin| {
            let Some(s) = slots.iter().find(|s| s.builtin == Some(b) && s.present()) else {
                return json!({"budget": -1, "natural": 0, "extent": 0, "cap": 0, "min": 0, "scrolling": false});
            };
            let limits = s.limits.unwrap_or(cell::Limits { cap: 0.0, min: 0.0 });
            json!({
                "budget": if s.budget.is_finite() { fs_js::json_number(s.budget) } else { json!(-1) },
                "cap": fs_js::json_number(limits.cap),
                "min": fs_js::json_number(limits.min),
                "natural": fs_js::json_number(s.free_natural()),
                "extent": fs_js::json_number(s.free_extent()),
                "scrolling": s.scrolling(kit, !self.hidden),
            })
        };
        let cells: Vec<Value> = slots
            .iter()
            .filter_map(|s| {
                let r = s.rect.intersect(&s.clip).intersect(&strip);
                (!r.is_empty()).then(|| {
                    json!({
                        "region": s.region.as_str(),
                        "name": s.name,
                        "x": r.x - strip.x,
                        "y": r.y - strip.y,
                        "width": r.w,
                        "height": r.h,
                        "whole": r == s.rect,
                    })
                })
            })
            .collect();
        let room = match &self.body {
            Body::Strip(s) => s.room.clone(),
            Body::Sidebar(_) => Room::default(),
        };
        json!({
            "screen": self.output,
            "edge": self.edge.as_str(),
            "along": self.length(),
            "edgeInset": fs_js::json_number(self.style.inset),
            "gap": fs_js::json_number(self.style.gap),
            "slack": fs_js::json_number(room.slack),
            "regions": {
                "left": {"cells": room.cells[0], "hidden": room.hidden[0]},
                "center": {"cells": room.cells[1], "hidden": 0},
                "right": {"cells": room.cells[2], "hidden": room.hidden[2]},
            },
            "nowPlaying": label(Builtin::NowPlaying),
            "activeWindow": label(Builtin::ActiveWindow),
            "cells": cells,
        })
    }
}

/// `corners`' two fillets, concave quarter circles of radius `r` hanging
/// off either end of the band's inner edge into the desktop. Worked out for
/// a top bar, `u` along it and `v` away from the screen's edge, and turned
/// onto `edge` in the window's own coordinates.
fn fillets(edge: Edge, size: IRect, t: f64, len: f64, r: f64) -> BezPath {
    use std::f64::consts::FRAC_PI_2;
    let mut path = BezPath::new();
    for (end, at, sweep) in [(0.0, r, -FRAC_PI_2), (len, len - r, FRAC_PI_2)] {
        path.move_to((end, t));
        path.line_to((at, t));
        let arc = Arc { center: Point::new(at, t + r), radii: Vec2::new(r, r), start_angle: -FRAC_PI_2, sweep_angle: sweep, x_rotation: 0.0 };
        path.extend(arc.append_iter(0.05));
        path.close_path();
    }
    let depth = if edge.is_vertical() { size.w } else { size.h };
    crate::paint::edge_map(edge, depth as f64) * path
}

/// The band ink one slot draws with: the `light` or `dark` paint's when its
/// own stretch read one, the band's otherwise, none under a strip.
fn slot_ink<'a>(
    band: &'a Option<(Rgba, Vec<Glow<Rgba>>)>,
    bare: &'a Option<[(Rgba, Vec<Glow<Rgba>>); 2]>,
    ink: Option<barpaint::Paint>,
) -> Option<(Rgba, &'a [Glow<Rgba>])> {
    let own = match (ink, bare) {
        (Some(barpaint::Paint::Light), Some(b)) => Some(&b[0]),
        (Some(barpaint::Paint::Dark), Some(b)) => Some(&b[1]),
        _ => None,
    };
    own.or(band.as_ref()).map(|(c, g)| (*c, g.as_slice()))
}
