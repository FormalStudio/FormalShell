//! The capture overlay's model: the candidate rectangles, what a click,
//! a drag, the wheel and the keys select, the toolbar's toggles, the held
//! selection Annotate keeps up, and the status `screenshot status`
//! reports. The surface and its drawing are in `draw`; the freeze, the
//! commit and the teardown are the owner's.

use std::collections::{BTreeMap, HashSet};

use fs_system::capture::{self as model, Handle, Region};
use serde_json::{Value, json};

use crate::scene::Bitmap;
use crate::services::capture::Prefs;
use fs_types::{Rect, Window, WindowId, WorkspaceId};

use crate::services::compositor::Snapshot;

pub fn rect_json(r: &Rect) -> Value {
    json!({"x": fs_js::json_number(r.x), "y": fs_js::json_number(r.y), "width": fs_js::json_number(r.width), "height": fs_js::json_number(r.height)})
}

pub fn region(r: Rect) -> Region {
    Region::new(r.x, r.y, r.width, r.height)
}

pub fn rect(r: Region) -> Rect {
    Rect::new(r.x, r.y, r.width, r.height)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Output,
    Window,
    Drag,
}

impl EntryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Output => "output",
            Self::Window => "window",
            Self::Drag => "region",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub kind: EntryKind,
    pub label: String,
    pub sublabel: String,
    pub window_id: WindowId,
    pub floating: bool,
    pub focused: bool,
    pub rect: Option<Rect>,
}

impl Entry {
    pub fn region(r: Rect) -> Self {
        Self { kind: EntryKind::Drag, label: String::new(), sublabel: String::new(), window_id: WindowId::default(), floating: false, focused: false, rect: Some(r) }
    }
}

/// A screen: logical position and size.
#[derive(Clone, Debug, PartialEq)]
pub struct Screen {
    pub name: String,
    pub rect: Rect,
}

/// What a click or a drag means: the toolbar's segmented control. Text
/// takes what Selection does and reads it rather than photographing it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    Screen,
    #[default]
    Selection,
    Window,
    Text,
}

impl Scope {
    pub const ALL: [Scope; 4] = [Scope::Screen, Scope::Selection, Scope::Window, Scope::Text];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Screen => "screen",
            Self::Selection => "selection",
            Self::Window => "window",
            Self::Text => "text",
        }
    }

    /// An IPC mode: `""` is the fused default.
    pub fn parse(word: &str) -> Result<Self, String> {
        match word {
            "" | "selection" => Ok(Self::Selection),
            "screen" => Ok(Self::Screen),
            "window" => Ok(Self::Window),
            "text" => Ok(Self::Text),
            _ => Err(format!("unknown mode \"{word}\" (screen|selection|window|text)")),
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(1)
    }
}

/// The toolbar's open list, if any.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Menu {
    #[default]
    None,
    Timer,
    Audio,
}

impl Menu {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Timer => "timer",
            Self::Audio => "audio",
        }
    }
}

pub const TIMERS: [u32; 4] = [0, 3, 5, 10];
pub const AUDIO: [(&str, &str, &str); 3] = [("none", "volume-x", "Off"), ("desktop", "volume-2", "Desktop"), ("desktopmic", "mic", "Desktop and microphone")];

/// Where an in-place editor's picture sits: the output it was frozen on,
/// that output's logical origin, and logical pixels per picture pixel.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub output: String,
    pub origin: (f64, f64),
    pub k: f64,
}

impl Place {
    /// From the picture's pixels to the surface whose output sits at
    /// `surface`.
    pub fn to(&self, surface: (f64, f64)) -> vello_cpu::kurbo::Affine {
        vello_cpu::kurbo::Affine::translate((self.origin.0 - surface.0, self.origin.1 - surface.1)) * vello_cpu::kurbo::Affine::scale(self.k)
    }

    pub fn picture(&self, gx: f64, gy: f64) -> (f64, f64) {
        ((gx - self.origin.0) / self.k, (gy - self.origin.1) / self.k)
    }

    /// A global logical box in the picture's pixels, on whole ones.
    pub fn pixels(&self, r: Rect) -> (i32, i32, i32, i32) {
        let (x0, y0) = self.picture(r.x, r.y);
        let (x1, y1) = self.picture(r.x + r.width, r.y + r.height);
        (x0.round() as i32, y0.round() as i32, x1.round() as i32, y1.round() as i32)
    }
}

/// A selection kept up after the pointer let go, with Annotate on: the
/// editor's place. A region carries handles and moves; a window or an
/// output stays as it was taken.
#[derive(Clone, Debug, PartialEq)]
pub struct Held {
    pub entry: Entry,
    /// The handle being dragged, the region it started from and where the
    /// press went down.
    pub grab: Option<(Handle, Region, f64, f64)>,
}

impl Held {
    pub fn handles(&self) -> bool {
        self.entry.kind == EntryKind::Drag
    }

    pub fn rect(&self) -> Rect {
        self.entry.rect.unwrap_or_default()
    }
}

/// How far in a handle catches the pointer, and the smallest a region
/// resizes to.
pub const GRIP_REACH: f64 = 8.0;
pub const MIN_REGION: f64 = 8.0;

/// The candidate sets, rebuilt from the compositor's model on every read
/// so they never go stale.
#[derive(Clone, Debug, Default)]
pub struct Cands {
    pub outputs: Vec<Entry>,
    pub with_rect: Vec<Entry>,
    pub without_rect: Vec<Entry>,
    pub focused_output: String,
}

impl Cands {
    pub fn new(screens: &[Screen], snap: &Snapshot) -> Self {
        let outputs = screens
            .iter()
            .map(|s| Entry {
                kind: EntryKind::Output,
                label: s.name.clone(),
                sublabel: String::new(),
                window_id: WindowId::default(),
                floating: false,
                focused: false,
                rect: Some(s.rect),
            })
            .collect();
        // Hyprland keeps a box for every window on every workspace, all of
        // them laid over the same monitor, and the scrolling layout parks
        // columns past the monitor's edges. Only what is on screen counts.
        let active: HashSet<&WorkspaceId> = snap.workspaces.iter().filter(|w| w.is_active).map(|w| &w.id).collect();
        let shown = |w: &Window| active.is_empty() || w.workspace_id.is_empty() || active.contains(&w.workspace_id) || snap.overlaid.contains(&w.id);
        let on_screen = |r: Rect| screens.iter().filter_map(|s| s.rect.intersect(&r)).max_by(|a, b| (a.width * a.height).total_cmp(&(b.width * b.height)));
        let mut seen = HashSet::new();
        let (mut with_rect, mut without_rect) = (Vec::new(), Vec::new());
        for w in snap.windows.iter().filter(|w| shown(w)) {
            let label = [&w.title, &w.app_id].into_iter().find(|s| !s.is_empty()).cloned().unwrap_or_else(|| "(untitled)".into());
            let rect = match w.rect {
                Some(r) => match on_screen(r.into()) {
                    Some(r) => Some(r),
                    None => continue,
                },
                None => None,
            };
            let entry = Entry { kind: EntryKind::Window, label, sublabel: w.app_id.clone(), window_id: w.id.clone(), floating: w.is_floating, focused: w.is_focused, rect };
            match rect {
                None => without_rect.push(entry),
                Some(r) => {
                    if seen.insert(format!("{},{} {}x{}", r.x, r.y, r.width, r.height)) {
                        with_rect.push(entry);
                    }
                }
            }
        }
        with_rect.sort_by(|a, b| {
            let (a, b) = (a.rect.unwrap(), b.rect.unwrap());
            (a.y, a.x).partial_cmp(&(b.y, b.x)).unwrap_or(std::cmp::Ordering::Equal)
        });
        without_rect.sort_by(|a, b| a.label.cmp(&b.label));
        Self { outputs, with_rect, without_rect, focused_output: snap.focused_output_name.clone() }
    }

    pub fn focused_output_rect(&self) -> Option<&Entry> {
        self.outputs.iter().find(|o| o.label == self.focused_output).or(self.outputs.first())
    }

    pub fn output_at(&self, x: f64, y: f64) -> Option<&Entry> {
        self.outputs.iter().find(|o| o.rect.is_some_and(|r| r.contains(x, y)))
    }

    pub fn output_name_for(&self, r: Rect) -> String {
        self.output_at(r.x + r.width / 2.0, r.y + r.height / 2.0).map(|o| o.label.clone()).unwrap_or_default()
    }

    /// The windows on the output under a point, top first. The snapshot
    /// carries no stacking order, so the focused window leads, floating
    /// windows (which Hyprland keeps over tiles) come next, then the tiles
    /// in reading order.
    pub fn stack_at(&self, x: f64, y: f64) -> Vec<Entry> {
        let Some(out) = self.output_at(x, y).and_then(|o| o.rect) else { return Vec::new() };
        let mut list: Vec<Entry> = self.with_rect.iter().filter(|e| e.rect.is_some_and(|r| r.intersect(&out).is_some())).cloned().collect();
        list.sort_by_key(|e| (!e.focused, !e.floating));
        list
    }
}

pub struct Picker {
    pub scope: Scope,
    pub open: bool,
    /// Output name to its frozen frame.
    pub frames: BTreeMap<String, Option<Bitmap>>,
    pub pending_freezes: usize,
    pub last_freeze_error: String,
    /// Whether the freeze carries the pointer: a shot taken with the
    /// Pointer toggle flipped since is photographed live.
    pub frozen_pointer: bool,
    pub drag: Option<Rect>,
    pub hover: Option<Entry>,
    pub cursor: i32,
    /// The wheel's place in [`Cands::stack_at`] and where the pointer was
    /// when it started walking.
    pub walk: Option<usize>,
    pub walk_from: (f64, f64),
    pub held: Option<Held>,
    pub menu: Menu,
    pub prefs: Prefs,
    pub record: bool,
    /// Seconds left before a timed capture, the selection and its output.
    pub countdown: Option<(u32, Rect, String)>,
    /// The run a freeze, a settle or a teardown belongs to.
    pub generation: u64,
    /// The editor over the held selection, with Annotate on.
    pub editor: Option<super::editor::Editor>,
    pub place: Option<Place>,
}

impl Default for Picker {
    fn default() -> Self {
        Self {
            scope: Scope::Selection,
            open: false,
            frames: BTreeMap::new(),
            pending_freezes: 0,
            last_freeze_error: String::new(),
            frozen_pointer: false,
            drag: None,
            hover: None,
            cursor: -1,
            walk: None,
            walk_from: (0.0, 0.0),
            held: None,
            menu: Menu::None,
            prefs: Prefs::default(),
            record: false,
            countdown: None,
            generation: 0,
            editor: None,
            place: None,
        }
    }
}

impl Picker {
    /// Clears every selection for a fresh run or a new scope.
    pub fn reset(&mut self) {
        self.drag = None;
        self.hover = None;
        self.cursor = -1;
        self.walk = None;
        self.held = None;
        self.menu = Menu::None;
        self.editor = None;
        self.place = None;
    }

    pub fn drags(&self) -> bool {
        matches!(self.scope, Scope::Selection | Scope::Text)
    }

    /// What a pointer can land on.
    pub fn hint_rects(&self, c: &Cands) -> Vec<Entry> {
        match self.scope {
            Scope::Window => c.with_rect.clone(),
            Scope::Screen => c.outputs.clone(),
            Scope::Selection | Scope::Text => c.outputs.iter().chain(&c.with_rect).cloned().collect(),
        }
    }

    /// What Tab walks.
    pub fn selectable(&self, c: &Cands) -> Vec<Entry> {
        match self.scope {
            Scope::Screen => c.outputs.clone(),
            Scope::Window => c.with_rect.clone(),
            Scope::Selection | Scope::Text => c.with_rect.iter().chain(&c.outputs).cloned().collect(),
        }
    }

    pub fn current(&self, c: &Cands) -> Option<Entry> {
        if let Some(h) = &self.held {
            return Some(h.entry.clone());
        }
        if let Some(d) = self.drag {
            return Some(Entry::region(d));
        }
        let sel = self.selectable(c);
        if self.cursor >= 0 && (self.cursor as usize) < sel.len() {
            return Some(sel[self.cursor as usize].clone());
        }
        self.hover.clone()
    }

    /// The box under a point: a floating window over a tiled one, then the
    /// smallest, the first on a tie.
    pub fn resolve_at(&self, c: &Cands, x: f64, y: f64) -> Option<Entry> {
        let mut best: Option<(bool, f64, Entry)> = None;
        for cand in self.hint_rects(c) {
            let Some(r) = cand.rect else { continue };
            if !r.contains(x, y) {
                continue;
            }
            let area = r.width * r.height;
            let better = match &best {
                None => true,
                Some((floating, best_area, _)) => (cand.floating && !floating) || (cand.floating == *floating && area < *best_area),
            };
            if better {
                best = Some((cand.floating, area, cand));
            }
        }
        best.map(|(_, _, e)| e)
    }

    /// The pointer moved with no button down: the box under it, unless the
    /// wheel is walking and the pointer has not left where it started.
    pub fn track(&mut self, c: &Cands, x: f64, y: f64) {
        if self.walk.is_some() && !model::is_drag(self.walk_from.0, self.walk_from.1, x, y) {
            return;
        }
        self.walk = None;
        self.cursor = -1;
        self.hover = self.resolve_at(c, x, y);
    }

    /// A wheel notch over the overlay, positive going down the stack.
    pub fn wheel(&mut self, c: &Cands, x: f64, y: f64, delta: i32) {
        if self.scope == Scope::Screen || self.held.is_some() {
            return;
        }
        let stack = c.stack_at(x, y);
        if self.walk.is_none() {
            self.walk_from = (x, y);
        }
        self.walk = model::walk(stack.len(), self.walk, delta);
        if let Some(i) = self.walk {
            self.cursor = -1;
            self.hover = Some(stack[i].clone());
        }
    }

    pub fn move_cursor(&mut self, c: &Cands, delta: i32) {
        let sel = self.selectable(c);
        let n = sel.len() as i32;
        if n == 0 {
            return;
        }
        if self.cursor < 0 {
            let at = self
                .hover
                .as_ref()
                .and_then(|h| sel.iter().position(|e| e.window_id == h.window_id && e.label == h.label))
                .map_or(-1, |i| i as i32);
            self.cursor = if at >= 0 { at } else if delta > 0 { 0 } else { n - 1 };
            return;
        }
        self.cursor = (self.cursor + delta + n) % n;
    }

    pub fn move_spatial(&mut self, c: &Cands, direction: &str) {
        let from = self.current(c);
        let Some(from_rect) = from.as_ref().and_then(|f| f.rect) else {
            self.move_cursor(c, if direction == "up" || direction == "left" { -1 } else { 1 });
            return;
        };
        let (ox, oy) = (from_rect.x + from_rect.width / 2.0, from_rect.y + from_rect.height / 2.0);
        let mut best = -1i32;
        let mut best_score = 0.0;
        for (i, entry) in self.selectable(c).iter().enumerate() {
            let Some(r) = entry.rect else { continue };
            if Some(entry) == from.as_ref() {
                continue;
            }
            let (cx, cy) = (r.x + r.width / 2.0, r.y + r.height / 2.0);
            let (primary, perp) = match direction {
                "left" => (ox - cx, cy - oy),
                "right" => (cx - ox, cy - oy),
                "up" => (oy - cy, cx - ox),
                _ => (cy - oy, cx - ox),
            };
            if primary <= 0.0 {
                continue;
            }
            let score = primary + perp.abs() * 2.0;
            if best < 0 || score < best_score {
                best = i as i32;
                best_score = score;
            }
        }
        if best >= 0 {
            self.cursor = best;
        }
    }

    /// Narrows what a click means, preselecting what the scope has one
    /// obvious answer for.
    pub fn set_scope(&mut self, c: &Cands, scope: Scope) {
        self.scope = scope;
        self.reset();
        match scope {
            Scope::Screen => {
                let focused = c.focused_output_rect().map(|o| o.label.clone());
                let at = focused.and_then(|f| self.selectable(c).iter().position(|e| e.label == f));
                self.cursor = at.map_or(0, |i| i as i32);
            }
            Scope::Window if !self.selectable(c).is_empty() => self.cursor = 0,
            _ => {}
        }
    }

    /// Keeps `entry` up for the editor.
    pub fn hold(&mut self, entry: Entry) {
        self.drag = None;
        self.walk = None;
        self.held = Some(Held { entry, grab: None });
    }

    /// A press while a selection is held: true when it caught a handle or
    /// the inside of a region, which then follows the pointer.
    pub fn grab(&mut self, x: f64, y: f64) -> bool {
        let Some(h) = self.held.as_mut().filter(|h| h.handles()) else { return false };
        let r = region(h.rect());
        let Some(handle) = model::handle_at(&r, x, y, GRIP_REACH) else { return false };
        h.grab = Some((handle, r, x, y));
        true
    }

    /// The held region under a moving grab, kept on `bounds`.
    pub fn regrab(&mut self, x: f64, y: f64, bounds: Rect) {
        let Some(h) = self.held.as_mut() else { return };
        let Some((handle, from, px, py)) = h.grab else { return };
        h.entry.rect = Some(rect(model::drag(&from, handle, x - px, y - py, &region(bounds), MIN_REGION)));
    }

    pub fn status(&self, c: &Cands, screens: usize) -> Value {
        let current = self.current(c);
        let stage = if self.held.is_some() { "held" } else if self.drag.is_some() { "dragging" } else { "select" };
        json!({
            "open": self.open,
            "stage": stage,
            "scope": self.scope.as_str(),
            "annotate": self.prefs.annotate,
            "timer": self.prefs.timer,
            "pointer": self.prefs.pointer,
            "audio": self.prefs.audio,
            "record": self.record,
            "menu": self.menu.as_str(),
            "cursor": self.cursor,
            "walk": self.walk,
            "selection": current.as_ref().and_then(|e| e.rect).map_or(Value::Null, |r| rect_json(&r)),
            "selectionLabel": current.as_ref().map(|e| e.label.clone()).unwrap_or_default(),
            "selectionKind": current.as_ref().map_or("", |e| e.kind.as_str()),
            "handles": self.held.as_ref().is_some_and(Held::handles),
            "countdown": self.countdown.as_ref().map(|(s, ..)| *s),
            "drawableWindows": c.with_rect.len(),
            "namedWindows": c.without_rect.len(),
            "pendingFreezes": self.pending_freezes,
            "frames": self.frames.values().filter(|f| f.is_some()).count(),
            "screens": screens,
            "lastFreezeError": self.last_freeze_error,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs_types::{IRect, Workspace};

    fn win(id: &str, title: &str, rect: Option<(i32, i32, i32, i32)>) -> Window {
        Window {
            id: id.into(),
            title: title.into(),
            app_id: format!("app.{id}"),
            workspace_id: "1".into(),
            rect: rect.map(|(x, y, width, height)| IRect::new(x, y, width, height)),
            ..Default::default()
        }
    }

    fn snap(windows: Vec<Window>) -> Snapshot {
        let ws = |id: &str, is_active| Workspace { id: id.into(), output: "DP-1".into(), is_active, ..Default::default() };
        Snapshot { windows, workspaces: vec![ws("1", true), ws("2", false)], focused_output_name: "DP-1".into(), ..Default::default() }
    }

    fn screens() -> [Screen; 1] {
        [Screen { name: "DP-1".into(), rect: Rect::new(0.0, 0.0, 1920.0, 1080.0) }]
    }

    fn cands() -> Cands {
        let windows = vec![
            win("b", "Right", Some((960, 40, 960, 1040))),
            win("a", "Left", Some((0, 40, 960, 1040))),
            win("dup", "Dup", Some((0, 40, 960, 1040))),
            win("c", "Tabbed", None),
        ];
        Cands::new(&screens(), &snap(windows))
    }

    #[test]
    fn only_on_screen_windows_are_candidates_and_boxes_stop_at_the_edge() {
        let mut hidden = win("h", "Other workspace", Some((10, 50, 900, 900)));
        hidden.workspace_id = "2".into();
        let parked = win("p", "Parked column", Some((-1900, 40, 1800, 1040)));
        let half = win("s", "Half off", Some((1500, 40, 960, 1040)));
        let c = Cands::new(&screens(), &snap(vec![hidden, parked, half]));
        let rects: Vec<_> = c.with_rect.iter().map(|e| (e.label.as_str(), e.rect.unwrap())).collect();
        assert_eq!(rects, [("Half off", Rect::new(1500.0, 40.0, 420.0, 1040.0))]);
    }

    #[test]
    fn a_floating_window_wins_over_the_smaller_tile_under_it() {
        let tile = win("t", "Tile", Some((0, 0, 400, 400)));
        let mut float = win("f", "Float", Some((100, 100, 800, 600)));
        float.is_floating = true;
        let c = Cands::new(&screens(), &snap(vec![tile, float]));
        assert_eq!(Picker::default().resolve_at(&c, 200.0, 200.0).unwrap().label, "Float");
    }

    #[test]
    fn windows_sort_in_reading_order_and_duplicates_collapse() {
        let c = cands();
        let labels: Vec<_> = c.with_rect.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["Left", "Right"]);
        assert_eq!(c.without_rect.len(), 1);
    }

    #[test]
    fn tab_walks_windows_then_outputs() {
        let c = cands();
        let mut p = Picker { open: true, ..Default::default() };
        p.move_cursor(&c, 1);
        assert_eq!(p.cursor, 0);
        p.move_cursor(&c, 1);
        p.move_cursor(&c, 1);
        assert_eq!(p.current(&c).unwrap().label, "DP-1");
        p.move_cursor(&c, 1);
        assert_eq!(p.cursor, 0);
    }

    #[test]
    fn a_click_on_the_desktop_lands_on_the_output_and_a_window_wins_over_it() {
        let c = cands();
        let p = Picker::default();
        assert_eq!(p.resolve_at(&c, 100.0, 100.0).unwrap().label, "Left");
        assert_eq!(p.resolve_at(&c, 100.0, 10.0).unwrap().kind, EntryKind::Output);
    }

    #[test]
    fn each_scope_narrows_what_a_point_resolves_to() {
        let c = cands();
        let mut p = Picker { open: true, ..Default::default() };
        p.set_scope(&c, Scope::Screen);
        assert_eq!((p.cursor, p.current(&c).unwrap().label.as_str()), (0, "DP-1"));
        assert_eq!(p.resolve_at(&c, 100.0, 100.0).unwrap().kind, EntryKind::Output);
        assert!(!p.drags());
        p.set_scope(&c, Scope::Window);
        assert!(p.resolve_at(&c, 100.0, 10.0).is_none());
        assert!(!p.drags());
        p.set_scope(&c, Scope::Text);
        assert!(p.drags());
        assert_eq!(p.resolve_at(&c, 100.0, 100.0).unwrap().label, "Left");
        assert_eq!(Scope::parse("bogus"), Err("unknown mode \"bogus\" (screen|selection|window|text)".to_owned()));
    }

    #[test]
    fn the_wheel_walks_the_stack_top_first_and_stops_at_each_end() {
        let mut left = win("a", "Left", Some((0, 40, 960, 1040)));
        left.is_focused = true;
        let mut float = win("f", "Float", Some((800, 300, 400, 300)));
        float.is_floating = true;
        let c = Cands::new(&screens(), &snap(vec![win("b", "Right", Some((960, 40, 960, 1040))), left, float]));
        let mut p = Picker { open: true, ..Default::default() };
        let walk = |p: &mut Picker, d| {
            p.wheel(&c, 500.0, 500.0, d);
            p.current(&c).unwrap().label
        };
        assert_eq!(walk(&mut p, 1), "Left");
        assert_eq!(walk(&mut p, 1), "Float");
        assert_eq!(walk(&mut p, 1), "Right");
        assert_eq!(walk(&mut p, 1), "Right");
        assert_eq!(walk(&mut p, -1), "Float");
        p.track(&c, 502.0, 501.0);
        assert_eq!(p.current(&c).unwrap().label, "Float");
        p.track(&c, 100.0, 500.0);
        assert_eq!((p.walk, p.current(&c).unwrap().label.as_str()), (None, "Left"));
    }

    #[test]
    fn a_held_region_resizes_by_its_handles_and_a_window_has_none() {
        let mut p = Picker { open: true, ..Default::default() };
        p.hold(Entry::region(Rect::new(100.0, 100.0, 200.0, 100.0)));
        assert!(p.grab(300.0, 200.0));
        p.regrab(340.0, 260.0, Rect::new(0.0, 0.0, 1920.0, 1080.0));
        assert_eq!(p.held.as_ref().unwrap().rect(), Rect::new(100.0, 100.0, 240.0, 160.0));
        assert!(!p.grab(900.0, 900.0));
        let c = cands();
        p.hold(c.with_rect[0].clone());
        assert!(!p.grab(10.0, 50.0));
    }

    #[test]
    fn right_takes_the_nearest_centre_ahead() {
        let c = cands();
        let mut p = Picker { open: true, cursor: 0, ..Default::default() };
        p.move_spatial(&c, "right");
        assert_eq!(p.current(&c).unwrap().label, "DP-1");
        p.move_spatial(&c, "right");
        assert_eq!(p.current(&c).unwrap().label, "Right");
    }
}
