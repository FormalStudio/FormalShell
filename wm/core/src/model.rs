//! What the engine knows: outputs, their stacks of workspaces, each
//! workspace's tape and floats, the overlays, and who has the focus. Every
//! operation of the binds and the socket is a method here; nothing in this
//! file touches the compositor.

use std::collections::BTreeMap;

use crate::{
    geom::Rect,
    tape::{Side, Tape, WinId},
};

pub use crate::tape::Big;

pub type WsId = String;

/// The shell's `space.md`, the band the zen window keeps from the output's
/// edge (`wayland/zen.rs`).
const ZEN_MARGIN: f64 = 12.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub default_width: f64,
    pub presets: Vec<f64>,
    /// Per window side.
    pub gaps_in: f64,
    /// At the output's edge.
    pub gaps_out: f64,
    /// The border drawn around a window's rect. Gaps are measured to its
    /// outer edge, as Hyprland's are.
    pub border: f64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            default_width: 0.5,
            presets: vec![0.333, 0.5, 0.667, 1.0],
            gaps_in: 4.0,
            gaps_out: 8.0,
            border: 0.0,
        }
    }
}

impl Options {
    /// What a tile keeps clear on each side of its cell.
    pub fn tile_inset(&self) -> f64 {
        self.gaps_in + self.border
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceSpec {
    pub name: String,
    /// The output it lives on when that output is connected.
    pub pin: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OutputGeo {
    pub name: String,
    /// Global logical.
    pub rect: Rect,
    /// Global logical, what the layers leave free.
    pub usable: Rect,
    pub scale: f64,
    /// The id of the workspace it shows first.
    pub default_workspace: Option<WsId>,
    /// New tiles join the focused column as a row below the focus.
    pub stack: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub geo: OutputGeo,
    pub active: WsId,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Workspace {
    pub id: WsId,
    pub name: String,
    pub output: String,
    pub pin: Option<String>,
    /// The output it was on when that one went; it goes back there.
    pub from: Option<String>,
    /// From the settings. One opened in the overview is not, and goes when
    /// it is empty and off screen.
    pub named: bool,
    pub tape: Tape,
    /// Bottom to top.
    pub floats: Vec<WinId>,
    /// The top float has the focus, not the tape.
    pub float_focused: bool,
    pub zen: Option<WinId>,
}

impl Workspace {
    fn new(id: WsId, name: String, pin: Option<String>, named: bool) -> Self {
        Self {
            id,
            name,
            output: String::new(),
            pin,
            from: None,
            named,
            tape: Tape::default(),
            floats: Vec::new(),
            float_focused: false,
            zen: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tape.is_empty() && self.floats.is_empty()
    }

    /// A float that takes the focus in zen has it over the zen window,
    /// which stays where it is.
    pub fn focused(&self) -> Option<&WinId> {
        if self.float_focused
            && let Some(top) = self.floats.last()
        {
            return Some(top);
        }
        if let Some(zen) = &self.zen {
            return Some(zen);
        }
        self.tape.focused().or(self.floats.last())
    }

    /// Zen goes with the focus to the tiled window it lands on.
    fn follow_zen(&mut self) {
        if self.zen.is_some()
            && !self.float_focused
            && let Some(focused) = self.tape.focused()
        {
            self.zen = Some(focused.clone());
        }
    }

    pub fn windows(&self) -> impl Iterator<Item = &WinId> {
        self.tape.windows().chain(self.floats.iter())
    }

    /// The tape's focused column when it is big and on top: no zen window
    /// and no float has the focus.
    fn active_big(&self) -> Option<(usize, Big)> {
        if self.zen.is_some() || self.float_focused {
            return None;
        }
        let column = self.tape.columns.get(self.tape.focus)?;
        column.big.map(|big| (self.tape.focus, big))
    }

    /// Forgets the zen mark of a window that is leaving.
    fn unmark(&mut self, id: &str) {
        if self.zen.as_deref() == Some(id) {
            self.zen = None;
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Overlay {
    pub name: String,
    /// Bottom to top.
    pub windows: Vec<WinId>,
    pub shown_on: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Home {
    Workspace(WsId),
    Overlay(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowRec {
    pub id: WinId,
    pub title: String,
    pub app_id: String,
    pub initial_title: String,
    pub initial_app_id: String,
    pub pid: i64,
    pub home: Home,
    pub floating: bool,
    /// Relative to its output's origin; kept while tiled for the next float.
    pub float_rect: Rect,
    /// Shown on every workspace of its output.
    pub pinned: bool,
    /// Picture in picture: pinned, and drawn over every window of its output.
    pub pip: bool,
    /// Arrives without the keyboard, as a picture does.
    pub notification: bool,
    pub urgent: bool,
    /// What it shows: `game`, `video` or `photo`, empty where nothing says.
    pub content: String,
    /// The most the client will draw, 0 on an axis it leaves free.
    pub max_size: Option<(f64, f64)>,
    /// A float's maximize or fullscreen. A tile's is its column's, in the
    /// tape.
    pub big: Option<Big>,
}

/// Where a new window goes, the window rules already applied.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Placement {
    pub workspace: Option<WsId>,
    pub overlay: Option<String>,
    pub floating: bool,
    /// Relative to the output's origin.
    pub float_rect: Option<Rect>,
    pub pinned: bool,
    pub pip: bool,
    pub notification: bool,
    pub fullscreen: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewWindow {
    pub id: WinId,
    pub title: String,
    pub app_id: String,
    pub pid: i64,
    /// The size it asked for, for a float with no rule about its size.
    pub size: Option<(f64, f64)>,
    /// The window it is transient for: its xdg parent, or an X11
    /// `WM_TRANSIENT_FOR` through xwayland-satellite.
    pub parent: Option<WinId>,
    /// An X11 window: every one through xwayland-satellite shares one
    /// client, so its pid is `_NET_WM_PID` and says less.
    pub x11: bool,
    /// The client marks it a dialog: transient, dialog-typed, or fixed in
    /// size (min == max).
    pub dialog: bool,
}

/// Stacking classes, bottom to top.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    /// A big float while a tile has the focus.
    Behind,
    Tile,
    Maximized,
    Zen,
    Float,
    Pinned,
    Fullscreen,
    Overlay,
    /// A picture in picture, over everything else an output shows.
    Pip,
}

/// One window's place at rest.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub id: WinId,
    pub output: String,
    /// None on an overlay.
    pub workspace: Option<WsId>,
    /// Global logical, as if its workspace were the active one, the tape's
    /// scroll left out for a window that `scrolls`.
    pub rect: Rect,
    pub layer: Layer,
    /// Order inside the layer, bottom to top.
    pub order: usize,
    pub scrolls: bool,
    /// -1 when not in a column.
    pub column: i32,
    pub row: i32,
    /// On screen at rest: on its output's active workspace, or on a shown
    /// overlay.
    pub shown: bool,
}

impl Placed {
    /// One of its workspace's tiles: in the tape's columns, its zen window
    /// among them though that is drawn centred and does not scroll. A new
    /// tile its client has not drawn yet holds its workspace still, zen
    /// window or not: the window zen leaves stays in front until the one
    /// taking zen has something to show. Holds go by this, not `scrolls`.
    pub fn tiled(&self) -> bool {
        self.column >= 0
    }
}

/// A tiled window lifted out of the tape by a drag.
#[derive(Clone, Debug, PartialEq)]
pub struct Lifted {
    pub id: WinId,
    pub workspace: WsId,
    pub column: usize,
    pub row: usize,
    pub width: f64,
    /// It had the column to itself.
    pub alone: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    pub options: Options,
    pub outputs: Vec<Output>,
    /// In stack order: an output's stack is its workspaces in this order.
    pub workspaces: Vec<Workspace>,
    /// In first-seen order.
    pub windows: Vec<WindowRec>,
    pub overlays: Vec<Overlay>,
    pub focused_output: String,
    /// The output of the window that has the keyboard, while the pointer
    /// has taken the output's focus elsewhere: Hyprland's `follow_mouse = 2`
    /// moves the focused monitor with the pointer and leaves the keyboard
    /// with the window a click gave it to.
    typing: Option<String>,
    /// Where `workspace previous` goes.
    pub previous_workspace: Option<WsId>,
    /// Windows whose fullscreen the model ended, for their clients to be
    /// told: a fullscreen window changes size only with its client's say.
    unfullscreen: Vec<WinId>,
    /// What an output that went was showing, for when it returns.
    shown: BTreeMap<String, WsId>,
    next_dynamic: u32,
}

impl Model {
    pub fn new(options: Options, specs: &[WorkspaceSpec]) -> Self {
        let mut model = Self {
            options,
            ..Self::default()
        };
        model.set_workspaces(specs);
        model
    }

    // Settings and outputs.

    /// Applies the settings' workspaces by position. Windows stay where they
    /// are: a workspace the settings no longer name lives on unnamed until
    /// it empties.
    pub fn set_workspaces(&mut self, specs: &[WorkspaceSpec]) {
        for (index, spec) in specs.iter().enumerate() {
            let id = (index + 1).to_string();
            match self.workspaces.iter_mut().find(|ws| ws.id == id) {
                Some(ws) => {
                    ws.name = spec.name.clone();
                    ws.pin = spec.pin.clone();
                    ws.named = true;
                }
                None => {
                    let at = self
                        .workspaces
                        .iter()
                        .rposition(|ws| ws.named)
                        .map_or(0, |last| last + 1);
                    self.workspaces.insert(
                        at,
                        Workspace::new(id, spec.name.clone(), spec.pin.clone(), true),
                    );
                }
            }
        }
        for ws in &mut self.workspaces {
            if ws.named && ws.id.parse::<usize>().is_ok_and(|n| n > specs.len()) {
                ws.named = false;
                ws.pin = None;
            }
        }
        let outputs = self.outputs.iter().map(|o| o.geo.clone()).collect();
        self.set_outputs(outputs);
    }

    /// The connected, enabled outputs. Each workspace goes to the output it
    /// is pinned to, back to the one it left, stays where it is, or falls
    /// to the first output.
    pub fn set_outputs(&mut self, outputs: Vec<OutputGeo>) {
        let has = |name: &str| outputs.iter().any(|o| o.name == name);
        let first = outputs.first().map(|o| o.name.clone()).unwrap_or_default();
        for ws in &mut self.workspaces {
            let back = ws.from.clone().filter(|name| has(name));
            ws.output = match (&ws.pin, back) {
                (Some(pin), _) if has(pin) => pin.clone(),
                (_, Some(back)) => back,
                _ if has(&ws.output) => ws.output.clone(),
                _ => {
                    if ws.from.is_none() && !ws.output.is_empty() {
                        ws.from = Some(ws.output.clone());
                    }
                    first.clone()
                }
            };
            if ws.from.as_deref() == Some(ws.output.as_str()) {
                ws.from = None;
            }
        }
        let old = std::mem::take(&mut self.outputs);
        for output in old.iter().filter(|o| !has(&o.geo.name)) {
            self.shown
                .insert(output.geo.name.clone(), output.active.clone());
        }
        for overlay in &mut self.overlays {
            if overlay.shown_on.as_deref().is_some_and(|name| !has(name)) {
                overlay.shown_on = None;
            }
        }
        for geo in outputs {
            let on_output = |id: &str| {
                self.workspaces
                    .iter()
                    .any(|ws| ws.id == id && ws.output == geo.name)
            };
            let kept = old
                .iter()
                .find(|o| o.geo.name == geo.name)
                .map(|o| o.active.clone())
                .or_else(|| self.shown.remove(&geo.name))
                .filter(|id| on_output(id));
            let active = kept
                .or_else(|| geo.default_workspace.clone().filter(|id| on_output(id)))
                .or_else(|| {
                    self.workspaces
                        .iter()
                        .find(|ws| ws.output == geo.name)
                        .map(|ws| ws.id.clone())
                })
                .unwrap_or_else(|| self.add_workspace_for(&geo.name));
            self.outputs.push(Output { geo, active });
        }
        if !self
            .outputs
            .iter()
            .any(|o| o.geo.name == self.focused_output)
        {
            self.focused_output = first;
        }
        if self
            .typing
            .as_ref()
            .is_some_and(|name| self.output(name).is_none())
        {
            self.typing = None;
        }
        for index in 0..self.workspaces.len() {
            let strip_w = self.strip_of(&self.workspaces[index].output).w;
            self.workspaces[index].tape.clamp_scroll(strip_w);
            self.rewiden(index);
        }
        for id in self
            .outputs
            .iter()
            .map(|o| o.active.clone())
            .collect::<Vec<_>>()
        {
            self.adopt_pinned(&id);
        }
        self.collect();
    }

    pub fn set_options(&mut self, options: Options) {
        self.options = options;
        for index in 0..self.workspaces.len() {
            self.rewiden(index);
            let strip_w = self.strip_of(&self.workspaces[index].output).w;
            self.workspaces[index].tape.fit(strip_w);
        }
    }

    /// A big column sized for its output's strip as it is now, and in view
    /// again if it has the focus: it covers what it did before the strip
    /// changed.
    fn rewiden(&mut self, index: usize) {
        let Some(output) = self.output(&self.workspaces[index].output) else {
            return;
        };
        let strip_w = self.strip_of(&output.geo.name).w;
        let wide = output.geo.rect.w / strip_w.max(1.0);
        let tape = &mut self.workspaces[index].tape;
        if tape.rewiden(wide) {
            tape.fit(strip_w);
        }
    }

    fn add_workspace_for(&mut self, output: &str) -> WsId {
        self.next_dynamic += 1;
        let id = format!("d{}", self.next_dynamic);
        let mut ws = Workspace::new(id.clone(), String::new(), None, false);
        ws.output = output.to_owned();
        self.workspaces.push(ws);
        id
    }

    // Lookups.

    pub fn output(&self, name: &str) -> Option<&Output> {
        self.outputs.iter().find(|o| o.geo.name == name)
    }

    fn output_mut(&mut self, name: &str) -> Option<&mut Output> {
        self.outputs.iter_mut().find(|o| o.geo.name == name)
    }

    pub fn workspace(&self, id: &str) -> Option<&Workspace> {
        self.workspaces.iter().find(|ws| ws.id == id)
    }

    fn workspace_mut(&mut self, id: &str) -> Option<&mut Workspace> {
        self.workspaces.iter_mut().find(|ws| ws.id == id)
    }

    pub fn window(&self, id: &str) -> Option<&WindowRec> {
        self.windows.iter().find(|w| w.id == id)
    }

    pub fn window_mut(&mut self, id: &str) -> Option<&mut WindowRec> {
        self.windows.iter_mut().find(|w| w.id == id)
    }

    /// An output's workspaces, top to bottom.
    pub fn stack(&self, output: &str) -> Vec<&Workspace> {
        self.workspaces
            .iter()
            .filter(|ws| ws.output == output)
            .collect()
    }

    /// A workspace's place in its output's stack, from 0.
    pub fn stack_index(&self, id: &str) -> Option<usize> {
        let ws = self.workspace(id)?;
        self.stack(&ws.output).iter().position(|w| w.id == id)
    }

    pub fn active_workspace(&self, output: &str) -> Option<&Workspace> {
        self.workspace(&self.output(output)?.active)
    }

    pub fn focused_workspace(&self) -> Option<&Workspace> {
        self.active_workspace(&self.focused_output)
    }

    /// The output whose focus has the keyboard: the focused one, unless
    /// the pointer left it without the keyboard.
    fn typing_output(&self) -> &str {
        self.typing.as_deref().unwrap_or(&self.focused_output)
    }

    /// Gives an output the focus and the keyboard with it, as every focus
    /// but the pointer's does.
    fn take_output(&mut self, output: String) {
        self.focused_output = output;
        self.typing = None;
    }

    pub fn is_active(&self, id: &str) -> bool {
        self.outputs.iter().any(|o| o.active == id)
    }

    /// Whether an output shows the window: its workspace is the active one
    /// there, or its overlay is up.
    pub fn in_view(&self, id: &str) -> bool {
        match self.window(id).map(|window| &window.home) {
            Some(Home::Workspace(workspace)) => self.is_active(workspace),
            Some(Home::Overlay(name)) => self
                .overlays
                .iter()
                .any(|overlay| overlay.name == *name && overlay.shown_on.is_some()),
            None => false,
        }
    }

    pub fn shown_overlay(&self, output: &str) -> Option<&Overlay> {
        self.overlays.iter().find(|overlay| {
            overlay.shown_on.as_deref() == Some(output) && !overlay.windows.is_empty()
        })
    }

    /// The window the keyboard belongs to.
    pub fn focused_window(&self) -> Option<&WinId> {
        let output = self.typing_output();
        if let Some(overlay) = self.shown_overlay(output) {
            return overlay.windows.last();
        }
        self.active_workspace(output)?.focused()
    }

    /// The tape's strip on an output: what the layers leave free, inset so a
    /// window's own gap adds up to the outer gap at the edge.
    pub fn strip_of(&self, output: &str) -> Rect {
        self.output(output)
            .map(|o| {
                o.geo
                    .usable
                    .inset(self.options.gaps_out - self.options.gaps_in)
            })
            .unwrap_or_default()
    }

    fn strip_w(&self, ws: &str) -> f64 {
        self.workspace(ws)
            .map(|ws| self.strip_of(&ws.output).w)
            .unwrap_or_default()
    }

    /// The zen window's rect on an output, the shell's `centred`.
    pub fn zen_rect(&self, output: &str) -> Rect {
        let Some(output) = self.output(output) else {
            return Rect::default();
        };
        let Rect { x, y, w, h } = output.geo.rect;
        let width = (w * 0.6).max((w - 2.0 * ZEN_MARGIN).min(1100.0));
        let height = h - 2.0 * (h * 0.06).max(ZEN_MARGIN);
        Rect::new(
            x + ((w - width) / 2.0).round(),
            y + ((h - height) / 2.0).round(),
            width.round(),
            height.round(),
        )
    }

    // Windows.

    /// Adds a window where its placement says and gives it the focus. A
    /// window sent to a workspace takes the view there with it. On a
    /// workspace a fullscreen game holds, a window not the game's own opens
    /// behind it, urgent, and the game keeps the focus and the view.
    pub fn open(&mut self, new: NewWindow, placement: Placement) {
        if self.window(&new.id).is_some() {
            return;
        }
        let overlay = placement.overlay.clone();
        let workspace = placement
            .workspace
            .clone()
            .filter(|id| self.workspace(id).is_some())
            .or_else(|| self.focused_workspace().map(|ws| ws.id.clone()))
            .unwrap_or_default();
        let held = self
            .game_on(&workspace)
            .filter(|game| overlay.is_none() && !self.of_game(game, &new, placement.floating))
            .cloned();
        let view = self
            .workspace(&workspace)
            .map(|ws| (ws.tape.scroll, ws.zen.clone()));
        let output = self
            .workspace(&workspace)
            .map(|ws| ws.output.clone())
            .unwrap_or_default();
        let floating = placement.floating || overlay.is_some();
        let column = self.new_column(&workspace, &new.id);
        let pip = placement.pip && floating && overlay.is_none();
        let float_rect = placement
            .float_rect
            .unwrap_or_else(|| self.default_float_rect(&output, new.size));
        self.windows.push(WindowRec {
            id: new.id.clone(),
            initial_title: new.title.clone(),
            initial_app_id: new.app_id.clone(),
            title: new.title,
            app_id: new.app_id,
            pid: new.pid,
            home: match &overlay {
                Some(name) => Home::Overlay(name.clone()),
                None => Home::Workspace(workspace.clone()),
            },
            floating,
            float_rect,
            pinned: (placement.pinned && floating) || pip,
            pip,
            notification: placement.notification && floating,
            urgent: false,
            content: String::new(),
            max_size: None,
            big: None,
        });
        if let Some(name) = overlay {
            self.overlay_mut(&name).windows.push(new.id);
            return;
        }
        self.attach(&new.id, &workspace, column);
        if placement.fullscreen {
            self.set_big(&new.id, Some(Big::Fullscreen));
        }
        if let (Some(game), Some(view)) = (held, view) {
            self.hand_back(&workspace, &game, view);
            if let Some(window) = self.window_mut(&new.id) {
                window.urgent = true;
            }
            return;
        }
        self.show_workspace(&workspace);
    }

    /// The fullscreen game on top and focused on a workspace its output
    /// shows.
    pub fn game_on(&self, workspace: &str) -> Option<&WinId> {
        let ws = self.workspace(workspace)?;
        let output = self.output(&ws.output)?;
        if output.active != ws.id {
            return None;
        }
        let game = self.fullscreen_on(&output.geo.name)?;
        (ws.focused() == Some(game) && self.window(game)?.content == "game").then_some(game)
    }

    /// Whether a new window belongs to the game: transient for it, or a
    /// float of its client or app id. An X11 float shares a client with
    /// every other X11 window, so only one the client marks a dialog counts,
    /// by the game's app id or `_NET_WM_PID`.
    fn of_game(&self, game: &str, new: &NewWindow, floating: bool) -> bool {
        if new.parent.as_deref() == Some(game) {
            return true;
        }
        let Some(game) = self.window(game) else {
            return false;
        };
        let kin = (!new.app_id.is_empty() && new.app_id == game.app_id)
            || (new.pid > 0 && new.pid == game.pid);
        floating && kin && (!new.x11 || new.dialog)
    }

    /// Gives the focus and the view back to the game a new window opened
    /// behind.
    fn hand_back(&mut self, workspace: &str, game: &str, (scroll, zen): (f64, Option<WinId>)) {
        let floating = self.window(game).is_some_and(|w| w.floating);
        let strip_w = self.strip_w(workspace);
        let Some(ws) = self.workspace_mut(workspace) else {
            return;
        };
        if floating {
            // Under the game, the top of the other floats.
            ws.floats.retain(|w| w != game);
            ws.floats.push(game.to_owned());
            ws.float_focused = true;
        } else {
            ws.tape.focus_window(game);
            ws.float_focused = false;
            ws.tape.scroll = scroll;
            ws.tape.fit(strip_w);
        }
        ws.zen = zen;
    }

    fn default_float_rect(&self, output: &str, size: Option<(f64, f64)>) -> Rect {
        let area = self
            .output(output)
            .map(|o| Rect::new(0.0, 0.0, o.geo.rect.w, o.geo.rect.h))
            .unwrap_or(Rect::new(0.0, 0.0, 1280.0, 720.0));
        let (w, h) = size
            .filter(|(w, h)| *w > 0.0 && *h > 0.0)
            .unwrap_or((area.w * 0.5, area.h * 0.6));
        let (w, h) = (w.min(area.w), h.min(area.h));
        Rect::new(
            ((area.w - w) / 2.0).round(),
            ((area.h - h) / 2.0).round(),
            w.round(),
            h.round(),
        )
    }

    /// Puts a window the model already knows on a workspace, as a new column
    /// (at `column`, clamped to the end, or right of the focus) or as its
    /// top float.
    /// Hyprland's scrolling layout puts a new tile right of the focused
    /// window's column when that is a tile of this tape, and at the end else.
    fn new_column(&self, workspace: &str, id: &str) -> Option<usize> {
        self.focused_window()
            .filter(|f| *f != id)
            .and_then(|f| self.window(f))
            .is_none_or(|f| f.floating || f.home != Home::Workspace(workspace.to_owned()))
            .then_some(usize::MAX)
    }

    fn attach(&mut self, id: &str, workspace: &str, column: Option<usize>) {
        let Some((floating, quiet)) = self
            .window(id)
            .map(|w| (w.floating, w.floating && (w.pip || w.notification)))
        else {
            return;
        };
        let stack = self
            .workspace(workspace)
            .and_then(|ws| self.output(&ws.output))
            .is_some_and(|output| output.geo.stack);
        let width = if stack { 1.0 } else { self.options.default_width };
        let strip_w = self.strip_w(workspace);
        let Some(ws) = self.workspace_mut(workspace) else {
            return;
        };
        if quiet {
            // Under the other floats in the focus order: a picture or a
            // notification arrives without the keyboard, and takes it when
            // it is pressed.
            ws.floats.insert(0, id.to_owned());
        } else if floating {
            ws.floats.push(id.to_owned());
            ws.float_focused = true;
        } else {
            // A stacking output puts it under the focused tile, or at the
            // bottom of the last column when the focus is elsewhere.
            // A big column holds its window alone: the new one opens
            // beside it.
            let into = (stack && !ws.tape.is_empty())
                .then(|| match column {
                    None => (ws.tape.focus, ws.tape.columns[ws.tape.focus].row + 1),
                    Some(_) => (ws.tape.columns.len() - 1, usize::MAX),
                })
                .filter(|(column, _)| ws.tape.columns[*column].big.is_none());
            match (into, column) {
                (Some((column, row)), _) => ws.tape.insert_into(column, row, id.to_owned()),
                (None, Some(column)) => ws.tape.insert_at(column, id.to_owned(), width),
                (None, None) => ws.tape.insert(id.to_owned(), width),
            }
            ws.tape.fit(strip_w);
            ws.float_focused = false;
            ws.follow_zen();
        }
        if let Some(window) = self.window_mut(id) {
            window.home = Home::Workspace(workspace.to_owned());
        }
    }

    /// Takes a window out of its workspace or overlay, leaving its record.
    fn detach(&mut self, id: &str) {
        let Some(home) = self.window(id).map(|w| w.home.clone()) else {
            return;
        };
        match home {
            Home::Overlay(name) => {
                let overlay = self.overlay_mut(&name);
                overlay.windows.retain(|w| w != id);
                if overlay.windows.is_empty() {
                    overlay.shown_on = None;
                }
            }
            Home::Workspace(workspace) => {
                let strip_w = self.strip_w(&workspace);
                let quiet: Vec<WinId> = self
                    .windows
                    .iter()
                    .filter(|w| w.pip || w.notification)
                    .map(|w| w.id.clone())
                    .collect();
                if let Some(ws) = self.workspace_mut(&workspace) {
                    ws.tape.remove(id);
                    ws.tape.fit(strip_w);
                    let was_top = ws.floats.last().is_some_and(|w| w == id);
                    ws.floats.retain(|w| w != id);
                    // The focus a float leaves does not fall to a picture
                    // or a notification while there is a tile to take it.
                    let to_quiet = was_top
                        && !ws.tape.is_empty()
                        && ws.floats.last().is_some_and(|w| quiet.contains(w));
                    if ws.floats.is_empty() || to_quiet {
                        ws.float_focused = false;
                    }
                    ws.unmark(id);
                }
            }
        }
    }

    /// The zen window closing hands zen to the tiled window the focus goes
    /// to; with a float or nothing focused after it, zen ends.
    pub fn close(&mut self, id: &str) {
        let zen = match self.window(id).map(|w| &w.home) {
            Some(Home::Workspace(ws)) => self
                .workspace(ws)
                .filter(|ws| ws.zen.as_deref() == Some(id))
                .map(|ws| ws.id.clone()),
            _ => None,
        };
        self.detach(id);
        if let Some(ws) = zen.and_then(|ws| self.workspace_mut(&ws))
            && !ws.float_focused
        {
            ws.zen = ws.tape.focused().cloned();
        }
        self.windows.retain(|w| w.id != id);
        self.collect();
    }

    /// Drops unnamed workspaces that are empty and not on screen.
    fn collect(&mut self) {
        let active: Vec<WsId> = self.outputs.iter().map(|o| o.active.clone()).collect();
        self.workspaces
            .retain(|ws| ws.named || !ws.is_empty() || active.contains(&ws.id));
    }

    /// Makes a workspace the one its output shows and gives that output the
    /// focus.
    fn show_workspace(&mut self, id: &str) {
        let Some(output) = self.workspace(id).map(|ws| ws.output.clone()) else {
            return;
        };
        let current = self.focused_workspace().map(|ws| ws.id.clone());
        if current.as_deref() != Some(id) {
            self.previous_workspace = current;
        }
        if let Some(output) = self.output_mut(&output) {
            output.active = id.to_owned();
        }
        self.take_output(output);
        self.adopt_pinned(id);
        self.collect();
    }

    /// Pinned floats follow their output to the workspace it shows.
    fn adopt_pinned(&mut self, id: &str) {
        let Some(output) = self.workspace(id).map(|ws| ws.output.clone()) else {
            return;
        };
        let pinned: Vec<WinId> = self
            .windows
            .iter()
            .filter(|w| w.pinned && w.floating)
            .filter(|w| match &w.home {
                Home::Workspace(home) => {
                    home != id && self.workspace(home).is_some_and(|ws| ws.output == output)
                }
                Home::Overlay(_) => false,
            })
            .map(|w| w.id.clone())
            .collect();
        for window in pinned {
            let focused = self.workspace(id).map(|ws| ws.float_focused);
            self.detach(&window);
            self.attach(&window, id, None);
            if let (Some(ws), Some(focused)) = (self.workspace_mut(id), focused) {
                ws.float_focused = focused;
            }
        }
    }

    /// Gives a window the focus, going to its workspace. A window on a
    /// parked overlay stays parked.
    pub fn focus_window(&mut self, id: &str) -> bool {
        let Some(window) = self.window(id) else {
            return false;
        };
        match window.home.clone() {
            Home::Overlay(name) => {
                let overlay = self.overlay_mut(&name);
                let Some(output) = overlay.shown_on.clone() else {
                    return false;
                };
                raise(&mut overlay.windows, id);
                self.take_output(output);
            }
            Home::Workspace(workspace) => {
                let floating = window.floating;
                let strip_w = self.strip_w(&workspace);
                let Some(ws) = self.workspace_mut(&workspace) else {
                    return false;
                };
                if floating {
                    raise(&mut ws.floats, id);
                    ws.float_focused = true;
                } else {
                    ws.tape.focus_window(id);
                    ws.tape.fit(strip_w);
                    ws.float_focused = false;
                    ws.follow_zen();
                }
                let output = ws.output.clone();
                if self
                    .overlays
                    .iter()
                    .any(|o| o.shown_on.as_deref() == Some(&output))
                {
                    self.hide_overlays_on(&output);
                }
                self.show_workspace(&workspace);
            }
        }
        self.clear_urgent();
        true
    }

    /// The focused window has been seen: its urgent mark goes.
    pub fn clear_urgent(&mut self) {
        if let Some(id) = self.focused_window().cloned()
            && let Some(window) = self.window_mut(&id)
        {
            window.urgent = false;
        }
    }

    pub fn set_title(&mut self, id: &str, title: &str) {
        if let Some(window) = self.window_mut(id) {
            window.title = title.to_owned();
        }
    }

    pub fn set_app_id(&mut self, id: &str, app_id: &str) {
        if let Some(window) = self.window_mut(id) {
            window.app_id = app_id.to_owned();
        }
    }

    pub fn set_max_size(&mut self, id: &str, max: Option<(f64, f64)>) -> bool {
        let Some(window) = self.window_mut(id) else {
            return false;
        };
        let changed = window.max_size != max;
        window.max_size = max;
        changed
    }

    pub fn set_urgent(&mut self, id: &str, urgent: bool) {
        let focused = self.focused_window().is_some_and(|f| f == id);
        if let Some(window) = self.window_mut(id) {
            window.urgent = urgent && !focused;
        }
    }

    pub fn set_content(&mut self, id: &str, content: &str) -> bool {
        let Some(window) = self.window_mut(id) else {
            return false;
        };
        let changed = window.content != content;
        if changed {
            window.content = content.to_owned();
        }
        changed
    }

    /// `floating` absent toggles. A window back in the tape opens a column
    /// right of the focus; one leaving it floats at the size it last had,
    /// around the middle of where it tiled, as Hyprland floats a tile.
    pub fn set_floating(&mut self, id: &str, floating: Option<bool>) -> bool {
        let Some(window) = self.window(id) else {
            return false;
        };
        let Home::Workspace(workspace) = window.home.clone() else {
            return false;
        };
        let floating = floating.unwrap_or(!window.floating);
        if floating == window.floating {
            return false;
        }
        let tiled = self
            .layout()
            .into_iter()
            .find(|place| place.id == id)
            .map(|place| {
                let scroll = match place.scrolls {
                    true => self.workspace(&workspace).map_or(0.0, |ws| ws.tape.scroll),
                    false => 0.0,
                };
                place.rect.translate(-scroll, 0.0)
            });
        let origin = self
            .workspace(&workspace)
            .and_then(|ws| self.output(&ws.output))
            .map_or(Rect::default(), |o| o.geo.rect);
        let column = self.new_column(&workspace, id);
        let before = self.fullscreen_windows();
        self.detach(id);
        if let Some(window) = self.window_mut(id) {
            window.floating = floating;
            window.pinned &= floating;
            window.pip &= floating;
            window.big = None;
            if let (true, Some(tile)) = (floating, tiled) {
                let (mut w, mut h) = (window.float_rect.w, window.float_rect.h);
                // A float the size of its tile would not be seen to float.
                if (w - tile.w).abs() < 5.0 && (h - tile.h).abs() < 5.0 {
                    (w, h) = (w + 10.0, h + 10.0);
                }
                let (cx, cy) = tile.center();
                window.float_rect =
                    Rect::new(cx - w / 2.0 - origin.x, cy - h / 2.0 - origin.y, w, h);
            }
        }
        self.attach(id, &workspace, column);
        if floating && tiled.is_some() {
            self.fit_float(id);
        }
        self.unfullscreened(before);
        true
    }

    /// Pins or unpins a floating window. A picture in picture that is
    /// unpinned is an ordinary float again.
    pub fn set_pinned(&mut self, id: &str, pinned: bool) {
        if let Some(window) = self.window_mut(id) {
            window.pinned = pinned && window.floating;
            window.pip &= window.pinned;
        }
    }

    /// Makes a floating window on a workspace a picture in picture, or an
    /// ordinary pinned float again.
    pub fn set_pip(&mut self, id: &str, pip: bool) -> bool {
        match self.window_mut(id) {
            Some(window)
                if window.floating
                    && matches!(window.home, Home::Workspace(_))
                    && window.pip != pip =>
            {
                window.pip = pip;
                window.pinned |= pip;
                true
            }
            _ => false,
        }
    }

    /// Takes the focus from a float and gives it to what is under it: the
    /// float below, else the tape.
    pub fn yield_focus(&mut self, id: &str) {
        let Some(Home::Workspace(workspace)) = self.window(id).map(|w| w.home.clone()) else {
            return;
        };
        if let Some(ws) = self.workspace_mut(&workspace)
            && let Some(index) = ws.floats.iter().position(|w| w == id)
        {
            let window = ws.floats.remove(index);
            ws.floats.insert(0, window);
            if ws.floats.len() == 1 && !ws.tape.is_empty() {
                ws.float_focused = false;
            }
        }
    }

    pub fn set_big(&mut self, id: &str, big: Option<Big>) -> bool {
        let Some(window) = self.window(id) else {
            return false;
        };
        let (Home::Workspace(workspace), floating) = (window.home.clone(), window.floating) else {
            return false;
        };
        let was = window.big;
        let strip_w = self.strip_w(&workspace);
        let wide = self
            .workspace(&workspace)
            .and_then(|ws| self.output(&ws.output))
            .map_or(1.0, |o| o.geo.rect.w / strip_w.max(1.0));
        let Some(ws) = self.workspace_mut(&workspace) else {
            return false;
        };
        if !floating {
            if !ws.tape.set_big(id, big, wide) {
                return false;
            }
            if big.is_some() {
                ws.zen = None;
                ws.float_focused = false;
            }
            ws.tape.fit(strip_w);
            return true;
        }
        if was == big {
            return false;
        }
        if big.is_some() {
            ws.zen = None;
            raise(&mut ws.floats, id);
            ws.float_focused = true;
        }
        if let Some(window) = self.window_mut(id) {
            window.big = big;
        }
        true
    }

    /// The window fullscreen and on top on the workspace an output shows:
    /// a float with the focus, or the tape's focused column while it is on
    /// top. One under another window is still fullscreen, but not this.
    pub fn fullscreen_on(&self, output: &str) -> Option<&WinId> {
        let workspace = self.workspace(&self.output(output)?.active)?;
        if let Some(id) = workspace.focused().filter(|id| {
            self.window(id)
                .is_some_and(|w| w.floating && w.big == Some(Big::Fullscreen))
        }) {
            return Some(id);
        }
        match workspace.active_big()? {
            (column, Big::Fullscreen) => workspace.tape.columns[column].windows.first(),
            _ => None,
        }
    }

    /// The content of the window fullscreen on an output, empty when it
    /// shows nothing a rule or its client names.
    pub fn fullscreen_content(&self, output: &str) -> Option<&str> {
        let id = self.fullscreen_on(output)?;
        Some(self.window(id)?.content.as_str())
    }

    pub fn big_of(&self, id: &str) -> Option<Big> {
        let window = self.window(id)?;
        let Home::Workspace(workspace) = &window.home else {
            return None;
        };
        if window.floating {
            return window.big;
        }
        self.workspace(workspace)?.tape.big_of(id)
    }

    /// The model's own toggle, the maximize bind's: one that takes a
    /// fullscreen window out of it tells its client.
    pub fn toggle_big(&mut self, id: &str, kind: Big) -> bool {
        let before = self.fullscreen_windows();
        let next = (self.big_of(id) != Some(kind)).then_some(kind);
        let changed = self.set_big(id, next);
        self.unfullscreened(before);
        changed
    }

    /// Every window that is fullscreen, on top or not.
    fn fullscreen_windows(&self) -> Vec<WinId> {
        self.windows
            .iter()
            .filter(|w| self.big_of(&w.id) == Some(Big::Fullscreen))
            .map(|w| w.id.clone())
            .collect()
    }

    /// Queues for their clients the windows of `before` that are still
    /// here and fullscreen no more.
    fn unfullscreened(&mut self, before: Vec<WinId>) {
        for id in before {
            if self.window(&id).is_some()
                && self.big_of(&id) != Some(Big::Fullscreen)
                && !self.unfullscreen.contains(&id)
            {
                self.unfullscreen.push(id);
            }
        }
    }

    /// The windows whose fullscreen the model ended since the last call,
    /// for the engine to tell their clients.
    pub fn take_unfullscreen(&mut self) -> Vec<WinId> {
        std::mem::take(&mut self.unfullscreen)
    }

    /// Hyprland's `fitBoxInWorkArea` for a float that moved: at the same
    /// place on its output, pushed inside what the layers leave, its border
    /// with it.
    fn fit_float(&mut self, id: &str) {
        let Some(geo) = self
            .output_of(id)
            .and_then(|o| self.output(&o))
            .map(|o| o.geo.clone())
        else {
            return;
        };
        let border = self.options.border;
        let area = geo.usable.translate(-geo.rect.x, -geo.rect.y);
        let Some(window) = self.window_mut(id) else {
            return;
        };
        let mut rect = window.float_rect.inset(-border);
        rect.x = rect.x.max(area.x);
        rect.y = rect.y.max(area.y);
        if rect.right() > area.right() {
            rect.x = area.right() - rect.w;
        }
        if rect.bottom() > area.bottom() {
            rect.y = area.bottom() - rect.h;
        }
        window.float_rect = rect.inset(border);
    }

    /// A floating window's rect, global logical.
    pub fn place(&mut self, id: &str, rect: Rect) -> bool {
        let Some(origin) = self
            .output_of(id)
            .and_then(|o| self.output(&o))
            .map(|o| o.geo.rect)
        else {
            return false;
        };
        match self.window_mut(id) {
            Some(window) if window.floating => {
                window.float_rect = rect.translate(-origin.x, -origin.y);
                true
            }
            _ => false,
        }
    }

    /// The output a window is on: its workspace's, or the one showing its
    /// overlay (the focused one while parked).
    pub fn output_of(&self, id: &str) -> Option<String> {
        match &self.window(id)?.home {
            Home::Workspace(workspace) => self.workspace(workspace).map(|ws| ws.output.clone()),
            Home::Overlay(name) => Some(
                self.overlays
                    .iter()
                    .find(|o| &o.name == name)
                    .and_then(|o| o.shown_on.clone())
                    .unwrap_or_else(|| self.focused_output.clone()),
            ),
        }
    }

    /// Sends a window to a workspace. `follow` takes the view with it;
    /// without it the focus stays where it was. A maximized or fullscreen
    /// window stays so, at the size of the output it lands on.
    pub fn move_to_workspace(&mut self, id: &str, workspace: &str, follow: bool) -> bool {
        let Some(window) = self.window(id) else {
            return false;
        };
        if self.workspace(workspace).is_none()
            || window.home == Home::Workspace(workspace.to_owned())
        {
            return false;
        }
        let (from_output, to_output) = (
            self.output_of(id),
            self.workspace(workspace).map(|ws| ws.output.clone()),
        );
        let big = self.big_of(id);
        self.detach(id);
        if let Some(window) = self.window_mut(id) {
            if matches!(window.home, Home::Overlay(_)) {
                window.floating = true;
            }
            window.pinned &= window.pip || from_output == to_output;
        }
        // At the end of the tape it joins, as Hyprland's move to a workspace.
        self.attach(id, workspace, Some(usize::MAX));
        if self.window(id).is_some_and(|w| w.floating && !w.pinned) {
            self.fit_float(id);
        }
        if big.is_some() {
            self.set_big(id, big);
        }
        if follow {
            self.show_workspace(workspace);
        }
        self.collect();
        true
    }

    /// Swaps two tiled windows' slots, across workspaces too. Across them
    /// a big window takes the other's slot as it is and is big no more.
    pub fn swap(&mut self, a: &str, b: &str) -> bool {
        let before = self.fullscreen_windows();
        let swapped = self.swap_slots(a, b);
        self.unfullscreened(before);
        swapped
    }

    fn swap_slots(&mut self, a: &str, b: &str) -> bool {
        let home = |model: &Model, id: &str| match model.window(id).map(|w| (&w.home, w.floating)) {
            Some((Home::Workspace(ws), false)) => Some(ws.clone()),
            _ => None,
        };
        let (Some(ws_a), Some(ws_b)) = (home(self, a), home(self, b)) else {
            return false;
        };
        if ws_a == ws_b {
            let strip_w = self.strip_w(&ws_a);
            let wide = self
                .workspace(&ws_a)
                .and_then(|ws| self.output(&ws.output))
                .map_or(1.0, |o| o.geo.rect.w / strip_w.max(1.0));
            return self.workspace_mut(&ws_a).is_some_and(|ws| {
                let big = ws.tape.big_of(a).is_some() || ws.tape.big_of(b).is_some();
                let swapped = ws.tape.swap_windows(a, b, wide);
                if big {
                    ws.tape.fit(strip_w);
                }
                swapped
            });
        }
        let (strip_a, strip_b) = (self.strip_w(&ws_a), self.strip_w(&ws_b));
        if let Some(ws) = self.workspace_mut(&ws_a) {
            ws.tape.set_big(a, None, 1.0);
            ws.tape.replace(a, b.to_owned());
            ws.unmark(a);
            ws.tape.clamp_scroll(strip_a);
        }
        if let Some(ws) = self.workspace_mut(&ws_b) {
            ws.tape.set_big(b, None, 1.0);
            ws.tape.replace(b, a.to_owned());
            ws.unmark(b);
            ws.tape.clamp_scroll(strip_b);
        }
        for (id, ws) in [(a, ws_b), (b, ws_a)] {
            if let Some(window) = self.window_mut(id) {
                window.home = Home::Workspace(ws);
            }
        }
        true
    }

    /// Moves the column holding `id` before the column holding `before`
    /// (on whichever workspace that is), or to the end of its own tape.
    pub fn move_column(&mut self, id: &str, before: Option<&str>) -> bool {
        let tile_home =
            |model: &Model, id: &str| match model.window(id).map(|w| (&w.home, w.floating)) {
                Some((Home::Workspace(ws), false)) => Some(ws.clone()),
                _ => None,
            };
        let Some(from) = tile_home(self, id) else {
            return false;
        };
        let to = before
            .and_then(|before| tile_home(self, before))
            .unwrap_or_else(|| from.clone());
        if from == to {
            let strip_w = self.strip_w(&from);
            return self.workspace_mut(&from).is_some_and(|ws| {
                let moved = ws.tape.move_column(id, before);
                ws.tape.fit(strip_w);
                moved
            });
        }
        let Some(source) = self.workspace_mut(&from) else {
            return false;
        };
        let Some((index, _)) = source.tape.find(id) else {
            return false;
        };
        let column = source.tape.take_column(index);
        for window in &column.windows {
            source.unmark(window);
        }
        let strip_from = self.strip_w(&from);
        if let Some(source) = self.workspace_mut(&from) {
            source.tape.fit(strip_from);
        }
        let moved: Vec<WinId> = column.windows.clone();
        let strip_to = self.strip_w(&to);
        if let Some(target) = self.workspace_mut(&to) {
            let focused = target.tape.focused().cloned();
            let at = before
                .and_then(|before| target.tape.find(before))
                .map_or(target.tape.columns.len(), |(c, _)| c);
            target.tape.columns.insert(at, column);
            match focused {
                Some(focused) => {
                    target.tape.focus_window(&focused);
                }
                None => target.tape.focus = at,
            }
            target.tape.fit(strip_to);
        }
        // A big column stays big, at its new output's width.
        if let Some(index) = self.workspaces.iter().position(|ws| ws.id == to) {
            self.rewiden(index);
        }
        for window in moved {
            if let Some(window) = self.window_mut(&window) {
                window.home = Home::Workspace(to.clone());
            }
        }
        true
    }

    // Overlays.

    fn overlay_mut(&mut self, name: &str) -> &mut Overlay {
        let index = match self.overlays.iter().position(|o| o.name == name) {
            Some(index) => index,
            None => {
                self.overlays.push(Overlay {
                    name: name.to_owned(),
                    windows: Vec::new(),
                    shown_on: None,
                });
                self.overlays.len() - 1
            }
        };
        &mut self.overlays[index]
    }

    fn hide_overlays_on(&mut self, output: &str) {
        for overlay in &mut self.overlays {
            if overlay.shown_on.as_deref() == Some(output) {
                overlay.shown_on = None;
            }
        }
    }

    /// Moves a window onto an overlay and hides that overlay.
    pub fn park(&mut self, id: &str, overlay: &str) -> bool {
        if self.window(id).is_none() {
            return false;
        }
        let before = self.fullscreen_windows();
        self.detach(id);
        if let Some(window) = self.window_mut(id) {
            window.floating = true;
            window.pinned = false;
            window.pip = false;
            window.big = None;
            window.home = Home::Overlay(overlay.to_owned());
        }
        let overlay = self.overlay_mut(overlay);
        overlay.windows.push(id.to_owned());
        overlay.shown_on = None;
        self.unfullscreened(before);
        self.collect();
        true
    }

    /// Brings a window's overlay onto the focused output and focuses the
    /// window.
    pub fn show_overlay(&mut self, id: &str) -> bool {
        let Some(Home::Overlay(name)) = self.window(id).map(|w| w.home.clone()) else {
            return false;
        };
        let output = self.focused_output.clone();
        self.hide_overlays_on(&output);
        let overlay = self.overlay_mut(&name);
        overlay.shown_on = Some(output.clone());
        raise(&mut overlay.windows, id);
        self.take_output(output);
        true
    }

    // Workspaces.

    pub fn focus_workspace(&mut self, id: &str) -> bool {
        if self.workspace(id).is_none() {
            return false;
        }
        // In view already, it still takes the keyboard from another output.
        let changed =
            self.typing.is_some() || self.focused_workspace().is_none_or(|ws| ws.id != id);
        self.show_workspace(id);
        changed
    }

    /// The `idx`-th workspace (from 1) of an output's stack.
    pub fn workspace_at(&self, output: &str, idx: i64) -> Result<WsId, String> {
        let index = usize::try_from(idx)
            .ok()
            .and_then(|idx| idx.checked_sub(1))
            .ok_or_else(|| format!("workspace index {idx} is below 1"))?;
        self.stack(output)
            .get(index)
            .map(|ws| ws.id.clone())
            .ok_or_else(|| format!("no workspace {idx} on {output}"))
    }

    /// The `idx`-th workspace (from 1) of an output's stack; the focused
    /// output's without one.
    pub fn focus_workspace_at(&mut self, idx: i64, output: Option<&str>) -> bool {
        let output = output.unwrap_or(&self.focused_output);
        let Ok(id) = self.workspace_at(output, idx) else {
            return false;
        };
        self.focus_workspace(&id)
    }

    /// The neighbour in the focused output's stack; stops at its ends.
    pub fn focus_workspace_relative(&mut self, delta: isize) -> bool {
        let stack = self.stack(&self.focused_output);
        let Some(current) = self
            .focused_workspace()
            .and_then(|ws| stack.iter().position(|w| w.id == ws.id))
        else {
            return false;
        };
        let next = (current as isize + delta).clamp(0, stack.len() as isize - 1) as usize;
        let id = stack[next].id.clone();
        self.focus_workspace(&id)
    }

    /// Hyprland's `e+1`: `delta` steps through the workspaces Hyprland
    /// would have, on every output: those that hold a window and those an
    /// output shows. They go by number, as Hyprland sorts its ids, with
    /// the unnumbered ones after (Hyprland numbers those past the named),
    /// round from the last to the first. One on another output takes the
    /// focus there.
    pub fn focus_occupied_workspace(&mut self, delta: isize) -> bool {
        let Some(current) = self.focused_workspace().map(|ws| ws.id.clone()) else {
            return false;
        };
        let shown: Vec<&WsId> = self.outputs.iter().map(|o| &o.active).collect();
        let mut existing: Vec<&Workspace> = self
            .workspaces
            .iter()
            .filter(|ws| !ws.is_empty() || shown.contains(&&ws.id))
            .collect();
        existing.sort_by_key(|ws| match ws.id.parse::<usize>() {
            Ok(number) => (false, number),
            Err(_) => (true, ws.id[1..].parse().unwrap_or(usize::MAX)),
        });
        let occupied: Vec<WsId> = existing.into_iter().map(|ws| ws.id.clone()).collect();
        let Some(at) = occupied.iter().position(|id| *id == current) else {
            return false;
        };
        let next = (at as isize + delta).rem_euclid(occupied.len() as isize) as usize;
        let id = occupied[next].clone();
        self.focus_workspace(&id)
    }

    pub fn focus_previous_workspace(&mut self) -> bool {
        match self.previous_workspace.clone() {
            Some(id) => self.focus_workspace(&id),
            None => false,
        }
    }

    /// Opens an unnamed workspace at `index` of an output's stack.
    pub fn insert_workspace(&mut self, output: &str, index: usize) -> WsId {
        self.next_dynamic += 1;
        let id = format!("d{}", self.next_dynamic);
        let mut ws = Workspace::new(id.clone(), String::new(), None, false);
        ws.output = output.to_owned();
        let at = self
            .workspaces
            .iter()
            .enumerate()
            .filter(|(_, ws)| ws.output == output)
            .map(|(position, _)| position)
            .nth(index)
            .unwrap_or(self.workspaces.len());
        self.workspaces.insert(at, ws);
        id
    }

    /// Gives the focus to the output the pointer is on. The keyboard stays
    /// with the window that has it until a window is focused, a workspace
    /// shown or an overlay brought up.
    pub fn focus_output(&mut self, output: &str) -> bool {
        if self.output(output).is_none() || self.focused_output == output {
            return false;
        }
        let from = std::mem::replace(&mut self.focused_output, output.to_owned());
        let typing = self.typing.take().unwrap_or(from);
        self.typing = (typing != output).then_some(typing);
        true
    }

    // The focused tape.

    /// Runs a bind on the focused output's tape. Hyprland's layout
    /// messages act on the focused window's column, and a float has none:
    /// with a float focused they do nothing, unless `from_float` (the row
    /// binds, Hyprland's `movefocus`, which leave a float for the tape).
    /// Only a bind that moves the focus (`in_zen`) runs on a tape that zen
    /// holds, and zen goes with it.
    /// A bind that resizes a fullscreen column, or takes it into another,
    /// ends its fullscreen.
    fn tape_op(
        &mut self,
        from_float: bool,
        in_zen: bool,
        op: impl FnOnce(&mut Tape, &Options) -> bool,
    ) -> bool {
        let before = self.fullscreen_windows();
        let changed = self.on_tape(from_float, in_zen, op);
        self.unfullscreened(before);
        self.clear_urgent();
        changed
    }

    fn on_tape(
        &mut self,
        from_float: bool,
        in_zen: bool,
        op: impl FnOnce(&mut Tape, &Options) -> bool,
    ) -> bool {
        let options = self.options.clone();
        // With no window typed into, a bind on the tape is for the output
        // the pointer is on, and the keyboard goes there with it.
        let taken = self.focused_window().is_none() && self.typing.take().is_some();
        let output = self.typing_output().to_owned();
        let strip_w = self.strip_of(&output).w;
        let active = self.output(&output).map(|o| o.active.clone());
        let Some(ws) = active.and_then(|id| self.workspace_mut(&id)) else {
            return taken;
        };
        if (ws.zen.is_some() && !in_zen) || (ws.float_focused && !from_float) {
            return taken;
        }
        let was_floating = std::mem::take(&mut ws.float_focused);
        let changed = op(&mut ws.tape, &options);
        ws.tape.fit(strip_w);
        ws.follow_zen();
        changed || taken || (was_floating && !ws.tape.is_empty())
    }

    pub fn focus_column(&mut self, side: Side) -> bool {
        self.tape_op(false, true, |tape, _| tape.focus_column(side))
    }

    pub fn focus_row(&mut self, side: Side) -> bool {
        self.tape_op(true, true, |tape, _| tape.focus_row(side))
    }

    pub fn swap_column(&mut self, side: Side) -> bool {
        self.tape_op(false, false, |tape, _| tape.swap_column(side))
    }

    pub fn swap_row(&mut self, side: Side) -> bool {
        self.tape_op(false, false, |tape, _| tape.swap_row(side))
    }

    pub fn consume_or_expel(&mut self, side: Side) -> bool {
        self.tape_op(false, false, |tape, options| {
            tape.consume_or_expel(side, options.default_width)
        })
    }

    pub fn set_column_width(&mut self, width: f64) -> bool {
        self.tape_op(false, false, |tape, _| tape.set_width(width))
    }

    /// A tile dragged by an edge to a column `column_px` wide; see
    /// `Tape::resize_edge`. The focus and the view are not fitted until
    /// `release_tile_edge`.
    pub fn resize_tile_edge(&mut self, id: &str, left: bool, column_px: f64) -> bool {
        let Some(Home::Workspace(workspace)) = self.window(id).map(|w| w.home.clone()) else {
            return false;
        };
        let strip_w = self.strip_w(&workspace);
        if strip_w <= 0.0 {
            return false;
        }
        let before = self.fullscreen_windows();
        let resized = self
            .workspace_mut(&workspace)
            .is_some_and(|ws| ws.tape.resize_edge(id, left, column_px / strip_w, strip_w));
        self.unfullscreened(before);
        resized
    }

    /// The border drag of `id` let go; see `Tape::release`.
    pub fn release_tile_edge(&mut self, id: &str) {
        let Some(Home::Workspace(workspace)) = self.window(id).map(|w| w.home.clone()) else {
            return;
        };
        let strip_w = self.strip_w(&workspace).max(1.0);
        if let Some(ws) = self.workspace_mut(&workspace) {
            ws.tape.release(strip_w);
        }
    }

    pub fn resize_column(&mut self, delta: f64) -> bool {
        self.tape_op(false, false, |tape, _| tape.resize(delta))
    }

    pub fn cycle_column_width(&mut self) -> bool {
        self.tape_op(false, false, |tape, options| {
            tape.cycle_width(&options.presets)
        })
    }

    pub fn fit_into_view(&mut self) -> bool {
        self.tape_op(false, false, |_, _| true)
    }

    /// Each tape's scroll, for `keep_scrolls`.
    pub fn scrolls(&self) -> Vec<(WsId, f64)> {
        self.workspaces
            .iter()
            .map(|ws| (ws.id.clone(), ws.tape.scroll))
            .collect()
    }

    /// Hyprland lays a window out, and fits the view to it, when it maps. A
    /// tape whose focused tile `waits` to be drawn gets back the scroll it
    /// had in `before`, whatever fitted it to that tile since: its opening,
    /// an activation (GTK 4 asks for one before its first frame), or another
    /// window of the tape closing.
    pub fn keep_scrolls(&mut self, before: &[(WsId, f64)], waits: impl Fn(&str) -> bool) {
        for (workspace, scroll) in before {
            let Some(tape) = self.workspace(workspace).map(|ws| &ws.tape) else {
                continue;
            };
            if tape.focused().is_some_and(|id| waits(id)) {
                let now = tape.scroll;
                self.scroll_by(workspace, scroll - now);
            }
        }
    }

    /// Drags a tape by `dx`; nothing moves while zen holds it.
    pub fn scroll_by(&mut self, workspace: &str, dx: f64) -> bool {
        let strip_w = self.strip_w(workspace);
        let Some(ws) = self.workspace_mut(workspace) else {
            return false;
        };
        if ws.zen.is_some() {
            return false;
        }
        let before = ws.tape.scroll;
        ws.tape.scroll += dx;
        ws.tape.clamp_scroll(strip_w);
        ws.tape.scroll != before
    }

    /// Lets go of a dragged tape heading for `projected`: it snaps to a
    /// column and the focus moves to one still in view.
    pub fn scroll_release(&mut self, workspace: &str, projected: f64) {
        let strip_w = self.strip_w(workspace);
        if let Some(ws) = self.workspace_mut(workspace) {
            if ws.zen.is_some() {
                return;
            }
            ws.tape.scroll = ws.tape.snap(projected, strip_w);
            if ws.tape.focus_in_view(strip_w) {
                ws.float_focused = false;
            }
        }
    }

    // Zen.

    /// `id` absent means the focused window, `on` absent toggles. The
    /// window taking zen leaves its maximize or fullscreen; any other keeps
    /// its own.
    pub fn set_zen(&mut self, id: Option<&str>, on: Option<bool>) -> bool {
        let before = self.fullscreen_windows();
        let changed = self.zen(id, on);
        self.unfullscreened(before);
        changed
    }

    fn zen(&mut self, id: Option<&str>, on: Option<bool>) -> bool {
        let Some(id) = id
            .map(str::to_owned)
            .or_else(|| self.focused_window().cloned())
        else {
            return false;
        };
        let Some(Home::Workspace(workspace)) = self.window(&id).map(|w| w.home.clone()) else {
            return false;
        };
        let floating = self.window(&id).is_some_and(|w| w.floating);
        let Some(ws) = self.workspace_mut(&workspace) else {
            return false;
        };
        let on = on.unwrap_or(ws.zen.as_deref() != Some(&id));
        if on == (ws.zen.as_deref() == Some(&id)) {
            return false;
        }
        if on {
            ws.zen = Some(id.clone());
            ws.tape.set_big(&id, None, 1.0);
            if floating {
                raise(&mut ws.floats, &id);
                ws.float_focused = true;
            } else {
                ws.tape.focus_window(&id);
                ws.float_focused = false;
            }
            if let Some(window) = self.window_mut(&id) {
                window.big = None;
            }
        } else if ws.zen.as_deref() == Some(&id) {
            ws.zen = None;
        }
        true
    }

    // Dragging a window.

    /// Lifts a tiled window out of its tape; it floats under the pointer
    /// until it is dropped, and a fullscreen one is fullscreen no more.
    pub fn lift(&mut self, id: &str) -> Option<Lifted> {
        let before = self.fullscreen_windows();
        let lifted = self.take_tile(id);
        self.unfullscreened(before);
        lifted
    }

    fn take_tile(&mut self, id: &str) -> Option<Lifted> {
        let window = self.window(id)?;
        let Home::Workspace(workspace) = window.home.clone() else {
            return None;
        };
        if window.floating {
            return None;
        }
        let strip_w = self.strip_w(&workspace);
        let ws = self.workspace_mut(&workspace)?;
        if ws.zen.is_some() {
            return None;
        }
        let (column, row) = ws.tape.find(id)?;
        let alone = ws.tape.columns[column].windows.len() == 1;
        let width = ws.tape.remove(id)?;
        ws.tape.fit(strip_w);
        Some(Lifted {
            id: id.to_owned(),
            workspace,
            column,
            row,
            width,
            alone,
        })
    }

    /// Drops a lifted window as a column at gap `index` of a workspace's
    /// tape and focuses it there.
    pub fn drop_column(&mut self, lifted: &Lifted, workspace: &str, index: usize) {
        if self.land(lifted, workspace, index) {
            self.show_workspace(workspace);
        }
    }

    /// The drop without the view: back where it came from when the
    /// workspace is gone.
    fn land(&mut self, lifted: &Lifted, workspace: &str, index: usize) -> bool {
        let strip_w = self.strip_w(workspace);
        let Some(ws) = self.workspace_mut(workspace) else {
            self.drop_back(lifted);
            return false;
        };
        ws.tape.insert_at(index, lifted.id.clone(), lifted.width);
        ws.tape.fit(strip_w);
        ws.float_focused = false;
        if let Some(window) = self.window_mut(&lifted.id) {
            window.home = Home::Workspace(workspace.to_owned());
        }
        true
    }

    /// Makes one tiled window a column of its own on `workspace`, before
    /// the column holding `before` or at the end of the tape, and focuses
    /// it there. What it was stacked with stays where it is.
    pub fn move_window(&mut self, id: &str, workspace: &str, before: Option<&str>) -> bool {
        if before == Some(id) || self.workspace(workspace).is_none() {
            return false;
        }
        let Some(lifted) = self.lift(id) else {
            return false;
        };
        let index = self.workspace(workspace).and_then(|ws| match before {
            Some(before) => ws.tape.find(before).map(|(column, _)| column),
            None => Some(ws.tape.columns.len()),
        });
        let Some(index) = index else {
            self.drop_back(&lifted);
            return false;
        };
        let landed = self.land(&lifted, workspace, index);
        self.collect();
        landed
    }

    /// Puts a lifted window back where it came from.
    pub fn drop_back(&mut self, lifted: &Lifted) {
        let strip_w = self.strip_w(&lifted.workspace);
        let Some(ws) = self.workspace_mut(&lifted.workspace) else {
            return;
        };
        if lifted.alone {
            ws.tape
                .insert_at(lifted.column, lifted.id.clone(), lifted.width);
        } else {
            ws.tape
                .insert_into(lifted.column, lifted.row, lifted.id.clone());
        }
        ws.tape.fit(strip_w);
    }

    // Layout.

    /// Every window's place at rest.
    /// Where a placed window is in view: its rect with its tape's scroll
    /// taken off.
    pub fn shown_rect(&self, place: &Placed) -> Rect {
        let scroll = match (&place.workspace, place.scrolls) {
            (Some(ws), true) => self.workspace(ws).map_or(0.0, |ws| ws.tape.scroll),
            _ => 0.0,
        };
        place.rect.translate(-scroll, 0.0)
    }

    pub fn layout(&self) -> Vec<Placed> {
        let mut placed = Vec::new();
        for ws in &self.workspaces {
            let Some(output) = self.output(&ws.output) else {
                continue;
            };
            let shown = output.active == ws.id;
            let strip = self.strip_of(&ws.output);
            let zen_rect = self.zen_rect(&ws.output);
            let maximized = output.geo.usable.inset(self.options.border);
            let zen_cell = ws.zen.as_ref().and_then(|zen| ws.tape.find(zen));
            let view_centre = ws.tape.scroll + strip.w / 2.0;
            let base = |id: &WinId, rect: Rect, layer: Layer, order: usize| Placed {
                id: id.clone(),
                output: ws.output.clone(),
                workspace: Some(ws.id.clone()),
                rect,
                layer,
                order,
                scrolls: false,
                column: -1,
                row: -1,
                shown,
            };
            for (order, cell) in ws
                .tape
                .cells(strip, self.options.tile_inset())
                .into_iter()
                .enumerate()
            {
                let rect = cell.rect.translate(strip.x, strip.y);
                let mut place = base(&cell.id, rect, Layer::Tile, order);
                place.column = cell.column as i32;
                place.row = cell.row as i32;
                place.scrolls = true;
                let left = ws.tape.column_left(cell.column, strip.w);
                let big = ws.tape.columns[cell.column].big;
                let on_top = ws.active_big().is_some_and(|(c, _)| c == cell.column);
                // The output from the column's left edge, on top or not: only
                // its client changes a fullscreen window's size. The tape
                // moves it out of view as it moves any column.
                let full = big == Some(Big::Fullscreen);
                if full {
                    place.rect = output.geo.rect.translate(left, 0.0);
                    if on_top {
                        place.layer = Layer::Fullscreen;
                    }
                }
                if ws.zen.as_ref() == Some(&cell.id) {
                    place.rect = zen_rect;
                    place.layer = Layer::Zen;
                    place.scrolls = false;
                } else if ws.zen.is_some() {
                    // The zen window's column mates leave by the top and
                    // bottom, so a walk up or down its stack comes in from
                    // the side it is on.
                    let (w, h) = (output.geo.rect.w, output.geo.rect.h);
                    let (dx, dy) = match zen_cell {
                        Some((column, row)) if cell.column == column => {
                            (0.0, if cell.row < row { -h } else { h })
                        }
                        Some((column, _)) if cell.column < column => (-w, 0.0),
                        Some(_) => (w, 0.0),
                        None if cell.rect.center().0 < view_centre => (-w, 0.0),
                        None => (w, 0.0),
                    };
                    place.rect = place.rect.translate(dx, dy);
                } else if big == Some(Big::Maximized) {
                    // In the tape, from the column's left edge: what the
                    // layers leave while it has the focus, a column of that
                    // height between its gaps otherwise.
                    (place.rect, place.layer) = if on_top {
                        (maximized.translate(left, 0.0), Layer::Maximized)
                    } else {
                        (
                            Rect::new(rect.x, maximized.y, rect.w, maximized.h),
                            Layer::Tile,
                        )
                    };
                }
                // Hyprland leaves size limits off tiles and centres a surface
                // smaller than its box; a tile drawn bigger than the client
                // would stretch its buffer. Fullscreen covers the output
                // whatever the client says: Wine pins a borderless game's
                // limits to the size it was last given, so a game that
                // started as a column would stay that size.
                if let Some((w, h)) = self
                    .window(&cell.id)
                    .and_then(|win| win.max_size)
                    .filter(|_| !full)
                {
                    let (cx, cy) = place.rect.center();
                    let w = if w > 0.0 {
                        place.rect.w.min(w)
                    } else {
                        place.rect.w
                    };
                    let h = if h > 0.0 {
                        place.rect.h.min(h)
                    } else {
                        place.rect.h
                    };
                    place.rect = Rect::new(cx - w / 2.0, cy - h / 2.0, w, h);
                }
                placed.push(place);
            }
            for (order, id) in ws.floats.iter().enumerate() {
                let Some(window) = self.window(id) else {
                    continue;
                };
                let rect = window
                    .float_rect
                    .translate(output.geo.rect.x, output.geo.rect.y);
                let layer = if window.pip {
                    Layer::Pip
                } else if window.pinned {
                    Layer::Pinned
                } else {
                    Layer::Float
                };
                let mut place = base(id, rect, layer, order);
                if ws.zen.as_ref() == Some(id) {
                    place.rect = zen_rect;
                    place.layer = Layer::Zen;
                } else if let Some(kind) = window.big {
                    // Big as long as it is so: with the focus on top, under
                    // a focused float among the floats, under the tape while
                    // a tile has the focus.
                    let (area, top) = match kind {
                        Big::Maximized => (maximized, Layer::Maximized),
                        Big::Fullscreen => (output.geo.rect, Layer::Fullscreen),
                    };
                    place.rect = area;
                    if ws.focused() == Some(id) {
                        place.layer = top;
                    } else if !ws.float_focused {
                        place.layer = Layer::Behind;
                    }
                }
                placed.push(place);
            }
        }
        for overlay in &self.overlays {
            let name = overlay.shown_on.as_ref().unwrap_or(&self.focused_output);
            let Some(output) = self.output(name) else {
                continue;
            };
            for (order, id) in overlay.windows.iter().enumerate() {
                let Some(window) = self.window(id) else {
                    continue;
                };
                placed.push(Placed {
                    id: id.clone(),
                    output: name.clone(),
                    workspace: None,
                    rect: window
                        .float_rect
                        .translate(output.geo.rect.x, output.geo.rect.y),
                    layer: Layer::Overlay,
                    order,
                    scrolls: false,
                    column: -1,
                    row: -1,
                    shown: overlay.shown_on.is_some(),
                });
            }
        }
        placed
    }
}

fn raise(windows: &mut Vec<WinId>, id: &str) {
    if let Some(index) = windows.iter().position(|w| w == id) {
        let window = windows.remove(index);
        windows.push(window);
    }
}

/// Whether an output renders each frame only once the last is on screen,
/// rather than one ahead: under a fullscreen game, where the frame of
/// latency render-ahead adds is felt and its smoothing is not.
pub fn low_latency(fullscreen: Option<&str>) -> bool {
    fullscreen == Some("game")
}
