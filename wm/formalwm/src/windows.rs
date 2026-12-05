//! A window's frame and its way into and out of the model.

use std::{cell::Cell, rc::Rc, time::Duration};

use formalwm_core::{
    geom::Rect as Box2,
    model::{Big, NewWindow, Placement},
    rules,
};
use shojiwm_rs::{
    prelude::*,
    ssd::{
        WindowActivateRequestEventSnapshot, WindowDecorationModeSnapshot,
        WindowFullscreenRequestEventSnapshot, WindowMaximizeRequestEventSnapshot,
        WindowStateRequestSourceSnapshot,
    },
};

use crate::{
    engine::{Engine, Signals, Win, enter},
    pip::TabAnchor,
};

pub static RECT: WindowStateKey<Rect> =
    WindowStateKey::new("rect", |_| Rect::new(0.0, 0.0, 960.0, 600.0));
pub static XFORM: WindowStateKey<ManagedTransform> = WindowStateKey::new("xform", |_| REST);
/// The streak a moving window is blurred along, in logical pixels.
pub static SMEAR: WindowStateKey<[f64; 2]> = WindowStateKey::new("smear", |_| [0.0; 2]);
pub static OPACITY: WindowStateKey<f64> = WindowStateKey::new("opacity", |_| 0.0);
pub static Z: WindowStateKey<i32> = WindowStateKey::new("z", |_| 0);
pub static OUTPUTS: WindowStateKey<Option<Vec<String>>> = WindowStateKey::new("outputs", |_| None);
/// Not drawn: off its output, or not placed yet.
pub static IDLE: WindowStateKey<bool> = WindowStateKey::new("idle", |_| true);
/// Takes input: on screen and not under the overview.
pub static LIVE: WindowStateKey<bool> = WindowStateKey::new("live", |_| false);
pub static FULL: WindowStateKey<bool> = WindowStateKey::new("full", |_| false);
/// The client is held to the rect's size. Off for a float, whose client
/// may pick its own: it is still told the rect's size when that changes,
/// and the compositor reports a size of its own only while it is not held.
pub static FORCE: WindowStateKey<bool> = WindowStateKey::new("force", |_| true);
/// The size a float is told, its rect's without the frame: the frame's
/// edges are whole pixels, so at a fractional scale the compositor's share
/// of the framed rect is not the size the rect was grown from.
pub static CLIENT: WindowStateKey<Option<(i32, i32)>> = WindowStateKey::new("client", |_| None);
/// Told it is tiled on all four edges, which a float must not be: a client
/// takes that as its size being someone else's to pick.
pub static TILED: WindowStateKey<bool> = WindowStateKey::new("tiled", |_| false);

/// A picture in picture: over a fullscreen window without ending what
/// fullscreen does to the layers.
pub static PIP: WindowStateKey<bool> = WindowStateKey::new("pip", |_| false);

/// The side of its output a picture in picture has its tab on, the tab's
/// place from the frame, and how far it has come in.
pub static TAB: WindowStateKey<Option<TabAnchor>> = WindowStateKey::new("tab", |_| None);
pub static TAB_OFFSET: WindowStateKey<f64> = WindowStateKey::new("tab-offset", |_| 0.0);
pub static TAB_SHOWN: WindowStateKey<f64> = WindowStateKey::new("tab-shown", |_| 0.0);

/// The desk behind this window is blurred.
pub static BLUR: WindowStateKey<bool> = WindowStateKey::new("blur", |_| false);
/// Drawn inside the stroke, cast and rounding; a rule's `frame: false`
/// leaves the client bare.
pub static FRAMED: WindowStateKey<bool> = WindowStateKey::new("framed", |_| true);
/// Its rule keeps the pointer inside it while it has the keyboard.
pub static CONFINE: WindowStateKey<bool> = WindowStateKey::new("confine", |_| false);

const REST: ManagedTransform = ManagedTransform {
    origin_x: 0.0,
    origin_y: 0.0,
    translate_x: 0.0,
    translate_y: 0.0,
    scale_x: 1.0,
    scale_y: 1.0,
};

/// Hyprland's `popin`: a closing window shrinks to this.
const POP_OUT: f64 = 0.9;

/// How long a held window has to draw itself at its float's size before it
/// is shown at whatever size it has.
const HOLD_MS: f64 = 300.0;

/// How long a new tile's workspace stays still for a client that has not
/// drawn it yet.
const WAIT_MS: f64 = 2000.0;

pub fn blend(from: Color, to: Color, t: f64) -> Color {
    let channel = |from: u8, to: u8| {
        (from as f64 + (to as f64 - from as f64) * t.clamp(0.0, 1.0)).round() as u8
    };
    Color {
        r: channel(from.r, to.r),
        g: channel(from.g, to.g),
        b: channel(from.b, to.b),
        a: channel(from.a, to.a),
    }
}

pub fn setup(signals: Signals) {
    COMPOSITOR
        .window
        .decoration(|_, _| WindowDecorationModeSnapshot::Server);
    COMPOSITOR
        .window
        .kde_default_decoration(|_| WindowDecorationModeSnapshot::Server);

    COMPOSITOR.window.composition(move |window| {
        // Read here on purpose: each one changes what the frame is made of.
        let look = signals.look.get();
        let full = window.state(&FULL).get();
        let blurred = window.state(&BLUR).get();

        let managed = ManagedWindow::new()
            .rect(window.state(&RECT))
            .visible_outputs(window.state(&OUTPUTS))
            .opacity(window.state(&OPACITY))
            .transform(window.state(&XFORM))
            .motion_blur(window.state(&SMEAR))
            .z_index(window.state(&Z))
            .force_rect_size(window.state(&FORCE))
            .client_size(window.state(&CLIENT))
            .tiled(window.state(&TILED))
            .idle(window.state(&IDLE))
            .interactive(window.state(&LIVE))
            .above_fullscreen(window.state(&PIP))
            .confine_pointer(window.state(&CONFINE));
        // No frame at all, so the client's buffer can go straight to the
        // plane.
        if full {
            return managed.allow_tearing(true).child(ClientWindow::new());
        }
        let tab = move || crate::pip::tab(window, look);
        let pip = window.state(&PIP).get();
        if !window.state(&FRAMED).get() {
            let client = ClientWindow::new();
            if !pip {
                return managed.child(client);
            }
            let fill = Style::new().flex_grow(1.0);
            return managed.child(Flex::column().style(fill).child(client).child_dyn(tab));
        }

        // Hyprland's `border` leaf: the stroke's colours cross over, they do
        // not flip.
        let focused = window.is_focused();
        let lit = |focused: bool| if focused { 1.0 } else { 0.0 };
        let mix = Animation::new(lit(focused.get_untracked()));
        let (ms, [x1, y1, x2, y2]) = look.tint;
        effect(move || {
            let to = lit(focused.get());
            if ms < 1.0 {
                mix.set(to);
            } else if mix.get_untracked() != to {
                mix.start(AnimationOptions::to(to, ms).easing(cubic_bezier(x1, y1, x2, y2)));
            }
        });
        let mut style = Style::new()
            .border(
                look.stroke,
                derive(move || blend(look.inactive, look.active, mix.get())),
            )
            .border_radius(look.rounding)
            .padding(0.0);
        if let Some((active, inactive)) = look.shadow {
            style = style.box_shadow(derive(move || {
                vec![BoxShadow {
                    color: blend(inactive.color, active.color, mix.get()),
                    ..if mix.get() > 0.5 { active } else { inactive }
                }]
            }));
        }
        // A node of the frame and not the core's `behind` slot: under a
        // window drawn below full opacity that slot shows the window again.
        let client = if blurred {
            ShaderEffect::new(crate::layers::blur()).child(ClientWindow::new())
        } else {
            ClientWindow::new()
        };
        // The card's lit line, a ring of its own inside the stroke: the frame
        // is drawn under the client, so it cannot lie over the window's edge
        // as it lies over a card's fill.
        let client = match look.lit {
            Some((width, color, fade)) => Flex::column()
                .style(
                    Style::new()
                        .border(width, color)
                        .border_fade(fade)
                        .border_radius((look.rounding - look.stroke).max(0.0))
                        .flex_grow(1.0),
                )
                .child(client),
            None => client,
        };
        let frame = WindowBorder::new()
            .style(style)
            .resize_hit_area(8, 14)
            .child(client);
        managed.child(if pip { frame.child_dyn(tab) } else { frame })
    });

    COMPOSITOR.event.on_open(|window| {
        let scope = untrack(Scope::root).child();
        enter(move |engine| engine.adopt(window, scope));
        // After the turn: the effect's first run enters the engine.
        scope.effect(move || {
            let title = window.title().get();
            let app_id = window.app_id().get().unwrap_or_default();
            let _ = window.foreign_toplevel_id().get();
            let _ = window.tag().get();
            enter(move |engine| engine.renamed(window, &title, &app_id));
        });
        scope.effect(move || {
            let _ = window.size_constraints().get();
            enter(move |engine| engine.bounded(window));
        });
        let drawn = Cell::new((0.0, 0.0));
        scope.effect(move || {
            let now = window.position().get();
            let size = (now.width, now.height);
            if drawn.replace(size) != size {
                enter(move |engine| engine.redrawn(window, size));
            }
        });
        // An X11 player asks to stay above the rest once it is mapped.
        scope.effect(move || {
            if window.x11().get().is_some_and(|state| state.above) {
                enter(move |engine| engine.pip_noticed(window));
            }
        });
        scope.effect(move || {
            let _ = window.shortcuts_inhibited().get();
            enter(|engine| engine.sync_handover());
        });
        // `vrr` 3, the pacing and the state follow what a client says it shows.
        scope.effect(move || {
            let _ = window.content_type().get();
            enter(|engine| engine.sync_content());
        });
    });
    COMPOSITOR
        .event
        .on_initial_configure(|window| enter(move |engine| engine.place(window)));
    COMPOSITOR
        .event
        .on_first_commit(|window| enter(move |engine| engine.first_commit(window)));
    COMPOSITOR
        .event
        .on_start_close(|window| enter(move |engine| engine.closing(window)));
    // The lib forgets the window once its listeners return, and a turn
    // already running puts this one off until after that.
    COMPOSITOR.event.on_close(|window| {
        let id = window.id();
        enter(move |engine| engine.closed(&id));
    });
    COMPOSITOR.event.on_focus(|window, focused| {
        if focused {
            enter(move |engine| engine.focused(window));
        }
    });
    COMPOSITOR.event.on_window_fullscreen_request(
        |window, event: &WindowFullscreenRequestEventSnapshot| {
            let on = event.fullscreen;
            let output = event.output_name.clone();
            let client = matches!(
                event.source,
                WindowStateRequestSourceSnapshot::ClientCsd
                    | WindowStateRequestSourceSnapshot::Xwayland
            );
            enter(move |engine| engine.fullscreen_asked(window, on, output, client));
        },
    );
    COMPOSITOR.event.on_window_maximize_request(
        |window, event: &WindowMaximizeRequestEventSnapshot| {
            let on = event.maximized;
            enter(move |engine| engine.set_big(window, Big::Maximized, on));
        },
    );
    COMPOSITOR.event.on_window_minimize_request(|_, _| {});
    COMPOSITOR.event.on_window_activate_request(
        |window, _: &WindowActivateRequestEventSnapshot| {
            enter(move |engine| engine.activated(window));
        },
    );
}

impl Engine {
    fn adopt(&mut self, window: Window, scope: Scope) {
        self.windows.insert(
            window.id(),
            Win {
                handle: window,
                effect: rules::Effect::default(),
                placed: false,
                sized: false,
                held: None,
                asked_fullscreen: false,
                asked_output: None,
                left_fullscreen: false,
                unfocused_at: None,
                drawn: false,
                told: Vec::new(),
                resizing: false,
                grabbed: None,
                scope,
            },
        );
    }

    fn facts(&self, window: Window) -> (String, String, bool) {
        (
            window.app_id().get_untracked().unwrap_or_default(),
            window.title().get_untracked(),
            window.is_xwayland().get_untracked(),
        )
    }

    /// Gives a new window its place by the rules.
    fn place(&mut self, window: Window) {
        let id = window.id();
        if self.windows.get(&id).is_none_or(|win| win.placed) {
            return;
        }
        let (app_id, title, x11) = self.facts(window);
        let effect = self.effect(window);
        let floating = effect.float == Some(true) || effect.overlay.is_some();
        let asked_fullscreen = self
            .windows
            .get_mut(&id)
            .is_some_and(|win| std::mem::take(&mut win.asked_fullscreen));
        let asked_output = self
            .windows
            .get_mut(&id)
            .and_then(|win| win.asked_output.take());
        let fullscreen = window.is_fullscreen().get_untracked() || asked_fullscreen;
        // Fullscreen on the output the client named, never the one that
        // merely has the focus: its first configure is that output's size.
        let named = asked_output
            .filter(|_| fullscreen)
            .and_then(|name| self.model.output(&name))
            .map(|output| output.active.clone());
        let workspace = effect.workspace.map(|number| number.to_string()).or(named);
        let output = workspace
            .as_deref()
            .and_then(|id| self.model.workspace(id))
            .map_or(self.model.focused_output.clone(), |ws| ws.output.clone());
        let area = self
            .model
            .output(&output)
            .map_or((1280.0, 720.0), |output| {
                (output.geo.rect.w, output.geo.rect.h)
            });
        let float_rect = rules::float_rect(&effect, area, None);
        let sized = effect.size.is_some();
        // A picture in picture floats and pins unless a rule says otherwise.
        let pip = !fullscreen
            && crate::pip::allowed(&effect)
            && effect
                .pip
                .unwrap_or(self.pictured(window) && effect.float == Some(true));
        let floating = floating || pip;
        // A picture is asked for its own shape first; the rule's size is the
        // box that is fitted into. A fullscreen window is the output's size
        // from its first configure.
        let sized = !floating || sized && !pip || fullscreen;
        window.state(&FORCE).set(sized);
        window.state(&BLUR).set(self.blurs(&effect));
        window.state(&FRAMED).set(effect.frame != Some(false));
        window
            .state(&CONFINE)
            .set(effect.confine_pointer == Some(true));
        let scrolls = self.model.scrolls();
        self.model.open(
            NewWindow {
                id: id.clone(),
                title,
                app_id,
                pid: window.pid().map_or(0, i64::from),
                size: None,
                parent: window.parent_id().get_untracked(),
                x11,
                dialog: window.suggests_float().get_untracked(),
            },
            Placement {
                workspace,
                overlay: effect.overlay.clone(),
                floating,
                float_rect,
                pinned: effect.pin.unwrap_or(false),
                pip,
                notification: effect.notification == Some(true),
                fullscreen,
            },
        );
        let _ = self.model.set_max_size(&id, max_size(window));
        let drawn = self.windows.get(&id).is_some_and(|win| win.drawn);
        if let Some(win) = self.windows.get_mut(&id) {
            win.effect = effect;
            win.placed = true;
            win.sized = sized;
        }
        if !floating && !drawn {
            self.scene.wait(&id);
            self.model.keep_scrolls(&scrolls, |id| self.scene.waits(id));
            set_timeout(WAIT_MS, move || enter(move |engine| engine.unwait(window)));
        }
        window.set_close_animation_duration(self.scene.close_ms() as u64);
        self.commit();
    }

    /// The rules' sum for the window as it is now. A window the client
    /// marks as a dialog floats unless a rule says otherwise, as under
    /// Hyprland.
    pub(crate) fn effect(&self, window: Window) -> rules::Effect {
        let (app_id, title, xwayland) = self.facts(window);
        rules::resolve(
            &self.settings.rules,
            &rules::Facts {
                app_id: &app_id,
                title: &title,
                xwayland,
                tag: &window.tag().get_untracked().unwrap_or_default(),
                floating: window.suggests_float().get_untracked() || self.pictured(window),
            },
        )
    }

    /// Whether the window says of itself that it is a picture in picture.
    fn pictured(&self, window: Window) -> bool {
        let (_, title, xwayland) = self.facts(window);
        formalwm_core::pip::recognise(&crate::pip::hints(window, &title, xwayland))
    }

    /// Applies the rules again to what the client said by its first
    /// buffer, as Hyprland does at map: GTK 3 sets a dialog's fixed size
    /// only after the first configure, so Electron's `showErrorBox` looks
    /// resizable when it is placed. Nothing of the window is drawn yet, so
    /// a changed outcome places it again from the start, with every effect
    /// a placement takes (float, size, position, workspace, overlay, pin).
    /// Returns whether a tile became a float.
    fn reclassify(&mut self, window: Window) -> bool {
        let id = window.id();
        let Some(was) = self.model.window(&id).map(|rec| rec.floating) else {
            return false;
        };
        let effect = self.effect(window);
        if self.windows.get(&id).is_none_or(|win| win.effect == effect) {
            return false;
        }
        // The maximize or fullscreen it has now, not what it asked before
        // its first placement, which a later request may have taken back.
        let big = self.model.big_of(&id);
        let output = self.model.output_of(&id);
        self.model.close(&id);
        if let Some(win) = self.windows.get_mut(&id) {
            win.placed = false;
            if big == Some(Big::Fullscreen) {
                win.asked_fullscreen = true;
                win.asked_output = output;
            }
        }
        self.place(window);
        if big.is_some() {
            self.model.set_big(&id, big);
        }
        self.scene.land(&id);
        !was && self.model.window(&id).is_some_and(|rec| rec.floating)
    }

    /// A tile that became a float by its first buffer may have drawn it
    /// at the size it was `told` as a tile rather than its own. With no
    /// size rule that buffer would set the float's size, so the window stays
    /// out of sight until it draws itself again at a size it picks, asked
    /// by a configure with no size. A window that drew a size of its own (a
    /// fixed-size dialog) is shown at it.
    fn hold(&mut self, window: Window, told: Option<(f64, f64)>) -> bool {
        let id = window.id();
        let Some(win) = self.windows.get(&id) else {
            return false;
        };
        let drawn = window.position().get_untracked();
        let drawn = (drawn.width, drawn.height);
        let at_tile =
            told.is_some_and(|(w, h)| (drawn.0 - w).abs() < 1.0 || (drawn.1 - h).abs() < 1.0);
        // A tile is capped at its max size, so a window fixed in both axes
        // that drew its fixed size drew its own, whatever the tile's.
        let limits = window.size_constraints().get_untracked();
        let fixed = limits
            .min
            .filter(|min| min.width > 0 && min.height > 0 && limits.max == Some(*min))
            .is_some_and(|min| {
                (drawn.0 - f64::from(min.width)).abs() < 1.0
                    && (drawn.1 - f64::from(min.height)).abs() < 1.0
            });
        if win.sized || !at_tile || fixed {
            return false;
        }
        let scope = win.scope;
        let done = Rc::new(Cell::new(false));
        scope.effect(move || {
            if done.get() {
                return;
            }
            let now = window.position().get();
            if (now.width, now.height) != drawn {
                done.set(true);
                enter(move |engine| engine.release(window));
            }
        });
        let timer = set_timeout(HOLD_MS, move || enter(move |engine| engine.release(window)));
        if let Some(win) = self.windows.get_mut(&id) {
            win.held = Some(timer);
        }
        window.state(&OPACITY).set(0.0);
        window.state(&LIVE).set(false);
        true
    }

    /// A new tile's client has not drawn it in time: its workspace moves on.
    fn unwait(&mut self, window: Window) {
        if self.scene.unwait(&window.id()) {
            self.fit_waited(&window.id());
        }
        self.commit();
    }

    /// A tile that waited to be drawn is laid out now: the view fits to it
    /// if it still has the focus.
    fn fit_waited(&mut self, id: &str) {
        if self.model.focused_window().is_some_and(|focus| focus == id) {
            self.model.focus_window(id);
        }
    }

    /// A held window has drawn itself at its float's size, or ran out of
    /// time: it is shown.
    fn release(&mut self, window: Window) {
        let id = window.id();
        let Some(timer) = self.windows.get_mut(&id).and_then(|win| win.held.take()) else {
            return;
        };
        timer.cancel();
        self.settle(window);
    }

    /// Where a float of `size` goes on `output` (global): over the middle of
    /// its parent when the parent is on the same output, else the output's
    /// middle; kept on the output either way. Local to the output.
    fn centred(&self, window: Window, output: Box2, size: (f64, f64)) -> Box2 {
        let (w, h) = size;
        let parent = window.parent_id().get_untracked().and_then(|parent| {
            self.model
                .layout()
                .into_iter()
                .find(|placed| placed.id == parent)
                .filter(|placed| {
                    self.model.output_of(&window.id()).as_deref() == Some(&placed.output)
                })
                .map(|placed| placed.rect.translate(-output.x, -output.y))
        });
        let (cx, cy) = match parent {
            Some(rect) => (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0),
            None => (output.w / 2.0, output.h / 2.0),
        };
        let x = (cx - w / 2.0).clamp(0.0, (output.w - w).max(0.0));
        let y = (cy - h / 2.0).clamp(0.0, (output.h - h).max(0.0));
        Box2::new(x.round(), y.round(), w, h)
    }

    /// The client has drawn itself: a float that was not told a size keeps
    /// the one it chose, where its rule, its parent or the centre puts it.
    fn first_commit(&mut self, window: Window) {
        self.place(window);
        let id = window.id();
        if let Some(win) = self.windows.get_mut(&id) {
            win.drawn = true;
        }
        let told = self
            .model
            .layout()
            .into_iter()
            .find(|placed| placed.id == id)
            .map(|placed| (placed.rect.w, placed.rect.h));
        if self.reclassify(window) && self.hold(window, told) {
            return self.commit();
        }
        self.settle(window);
    }

    fn settle(&mut self, window: Window) {
        let id = window.id();
        if !self.windows.contains_key(&id) {
            return;
        }
        if self.scene.arrive(&id) {
            self.fit_waited(&id);
        }
        let Some(win) = self.windows.get(&id) else {
            return;
        };
        if win.sized {
            return self.commit();
        }
        let natural = window.position().get_untracked();
        let effect = win.effect.clone();
        if let Some(win) = self.windows.get_mut(&id) {
            win.sized = true;
            win.tell((natural.width, natural.height));
        }
        let output = self
            .model
            .output_of(&id)
            .and_then(|name| self.model.output(&name))
            .map(|output| output.geo.rect);
        if let Some(output) = output
            && natural.width >= 1.0
            && natural.height >= 1.0
        {
            let (w, h) = (natural.width.min(output.w), natural.height.min(output.h));
            let pip = self.model.window(&id).is_some_and(|window| window.pip);
            if pip {
                self.pip_shaped(&id, (natural.width, natural.height));
            }
            let ruled = rules::float_rect(&effect, (output.w, output.h), Some((w, h)))
                .map(|local| local.translate(output.x, output.y))
                .map(|rect| if pip { self.pip_ruled(&id, rect) } else { rect });
            let picture = || pip.then(|| self.pip_open(&id, (w, h))).flatten();
            let rect = ruled.or_else(picture).unwrap_or_else(|| {
                self.centred(window, output, (w, h))
                    .translate(output.x, output.y)
            });
            if self.model.place(&id, rect) {
                self.scene.sync(&self.model);
                self.scene.land(&id);
            }
        }
        self.commit();
    }

    /// A settled float's client drew itself at a size it was not told, as a
    /// mirror of a phone turned on its side does: Wayland leaves a float's
    /// size to it, so the float takes it about the same middle, or the same
    /// corner when a rule puts it in one (a notification growing a toast),
    /// kept on its output. A size rule or a shell's overlay keeps its own
    /// size, a picture its rest, and a resize in hand is not fought.
    pub(crate) fn redrawn(&mut self, window: Window, size: (f64, f64)) {
        let id = window.id();
        let Some(win) = self.windows.get_mut(&id) else {
            return;
        };
        if !win.sized
            || win.held.is_some()
            || win.resizing
            || win.effect.overlay.is_some()
            || size.0 < 1.0
            || size.1 < 1.0
            || win.drew_told(size)
        {
            return;
        }
        let ruled = win.effect.size.is_some();
        let anchor = win.effect.position.map(|position| position.anchor);
        let Some(record) = self.model.window(&id) else {
            return;
        };
        if !record.floating || self.model.big_of(&id).is_some() || ruled && !record.pip {
            return;
        }
        if self.drag.as_ref().is_some_and(|drag| drag.id == id)
            || self.hold.window_drag.as_deref() == Some(id.as_str())
        {
            return;
        }
        if record.pip {
            return self.pip_redrawn(&id, size);
        }
        let Some(output) = self
            .model
            .output_of(&id)
            .and_then(|name| self.model.output(&name))
            .map(|output| output.geo.rect)
        else {
            return;
        };
        let rest = record.float_rect.translate(output.x, output.y);
        let (w, h) = (size.0.min(output.w), size.1.min(output.h));
        let (right, bottom) = (rest.x + rest.w, rest.y + rest.h);
        let (cx, cy) = (rest.x + rest.w / 2.0, rest.y + rest.h / 2.0);
        let (x, y) = match anchor {
            Some(rules::Anchor::TopLeft) => (rest.x, rest.y),
            Some(rules::Anchor::TopRight) => (right - w, rest.y),
            Some(rules::Anchor::BottomLeft) => (rest.x, bottom - h),
            Some(rules::Anchor::BottomRight) => (right - w, bottom - h),
            Some(rules::Anchor::Center) | None => (cx - w / 2.0, cy - h / 2.0),
        };
        let x = x.clamp(output.x, output.x + output.w - w);
        let y = y.clamp(output.y, output.y + output.h - h);
        if self.model.place(&id, Box2::new(x.round(), y.round(), w, h)) {
            self.scene.sync(&self.model);
            self.scene.land(&id);
            self.commit();
        }
    }

    fn renamed(&mut self, window: Window, title: &str, app_id: &str) {
        let id = window.id();
        if self.windows.get(&id).is_some_and(|win| win.placed) {
            // Its first title, when it opened with none, is its say on being
            // a picture in picture; a later one is a page's.
            let first = self
                .model
                .window(&id)
                .is_some_and(|record| !record.pip && record.title.is_empty());
            self.model.set_title(&id, title);
            self.model.set_app_id(&id, app_id);
            if first && self.pictured(window) {
                self.pip_promote(window);
            }
        }
        self.publish();
    }

    fn bounded(&mut self, window: Window) {
        let fixed = self.refit_game(window);
        if self.model.set_max_size(&window.id(), max_size(window)) || fixed {
            self.commit();
        }
    }

    /// A floating game whose size Wine fixed anew, as it does a moment
    /// after it leaves fullscreen or when its windowed size changes, takes
    /// that size about its middle.
    fn refit_game(&mut self, window: Window) -> bool {
        let id = window.id();
        let Some(record) = self.model.window(&id) else {
            return false;
        };
        if !record.floating || record.pip || record.content != "game" || record.big.is_some() {
            return false;
        }
        let limits = window.size_constraints().get_untracked();
        let Some(fixed) = limits
            .min
            .filter(|min| min.width > 0 && min.height > 0 && limits.max == Some(*min))
        else {
            return false;
        };
        let Some(output) = self
            .model
            .output_of(&id)
            .and_then(|name| self.model.output(&name))
            .map(|output| output.geo.rect)
        else {
            return false;
        };
        let rest = record.float_rect;
        let (w, h) = (
            f64::from(fixed.width).min(output.w),
            f64::from(fixed.height).min(output.h),
        );
        if (rest.w - w).abs() < 1.0 && (rest.h - h).abs() < 1.0 {
            return false;
        }
        let (cx, cy) = rest.center();
        let x = (cx - w / 2.0).clamp(0.0, output.w - w).round();
        let y = (cy - h / 2.0).clamp(0.0, output.h - h).round();
        self.model
            .place(&id, Box2::new(x, y, w, h).translate(output.x, output.y))
    }

    /// The compositor keeps the window's last picture for as long as it was
    /// told and plays this on it; the rest of the tape closes up meanwhile.
    fn closing(&mut self, window: Window) {
        let id = window.id();
        let ms = self.scene.close_ms() as u64;
        if ms > 0 {
            let rect = window.rect();
            let (dw, dh) = (rect.width * (1.0 - POP_OUT), rect.height * (1.0 - POP_OUT));
            // `windowsOut` and `fadeOut`: the shrink rides spatialFast for
            // as far as the fade on effectsFast lets it be seen.
            let families = self.theme.chrome.motion.families;
            let curve = |[x1, y1, x2, y2]: [f64; 4]| cubic_bezier(x1, y1, x2, y2);
            window.schedule_animation(
                ManagedAnimation::new("close")
                    .rect(
                        Some(Rect::new(0.0, 0.0, 0.0, 0.0)),
                        Rect::new(dw / 2.0, dh / 2.0, -dw, -dh),
                        families.spatial_fast.ms as u64,
                        curve(families.spatial_fast.curve),
                        AnimationMode::Add,
                    )
                    .opacity(
                        Some(1.0),
                        0.0,
                        ms,
                        curve(families.effects_fast.curve),
                        AnimationMode::Multiply,
                    ),
            );
        }
        self.forget(&id);
    }

    fn closed(&mut self, id: &str) {
        self.forget(id);
        if let Some(win) = self.windows.remove(id) {
            win.scope.dispose();
        }
    }

    fn forget(&mut self, id: &str) {
        if self.drag.as_ref().is_some_and(|drag| drag.id == id) {
            self.drag = None;
        }
        // The compositor reports no end for a move whose window closed.
        if self.hold.window_drag.as_deref() == Some(id) {
            self.hold.window_drag = None;
            self.hold_end();
            self.regrab_overview();
        }
        self.window_gone(id);
        self.pip_gone(id);
        if self.model.window(id).is_none() {
            return;
        }
        let scrolls = self.model.scrolls();
        self.model.close(id);
        self.model.keep_scrolls(&scrolls, |id| self.scene.waits(id));
        if let Some(win) = self.windows.get_mut(id) {
            win.placed = false;
        }
        self.commit();
    }

    /// A click, or a client the compositor let take the keyboard.
    pub(crate) fn focused(&mut self, window: Window) {
        let id = window.id();
        self.asked_focus = Some(id.clone());
        if self.model.focused_window() == Some(&id) {
            return;
        }
        // The compositor hands the keyboard back to the window that last had
        // it when a layer lets go of it. One out of view is not shown for
        // that: the keyboard goes back to where the model has it.
        if !self.model.in_view(&id) {
            self.focus();
            return;
        }
        if self.model.focus_window(&id) {
            self.commit();
        }
    }

    /// `focus_on_activate`: a window that asks for attention gets it. A
    /// notification does not: an X11 toolkit asks for every window it maps.
    /// Nor does any other window while a fullscreen game on top has the
    /// keyboard, as a launcher's helpers ask: it is marked urgent instead.
    pub(crate) fn activated(&mut self, window: Window) {
        let id = window.id();
        if self.model.window(&id).is_some_and(|w| w.notification) {
            return;
        }
        let game = self.model.focused_window().cloned().filter(|focused| {
            let output = self.model.output_of(focused);
            output.as_deref().and_then(|o| self.model.fullscreen_on(o)) == Some(focused)
                && output
                    .as_deref()
                    .and_then(|o| self.model.fullscreen_content(o))
                    == Some("game")
        });
        if game.is_some_and(|game| game != id) {
            self.model.set_urgent(&id, true);
            self.publish();
            return;
        }
        let scrolls = self.model.scrolls();
        if self.model.focus_window(&id) {
            self.model.keep_scrolls(&scrolls, |id| self.scene.waits(id));
            self.commit();
        }
    }

    /// A client's own fullscreen request, on the output it names if any.
    fn fullscreen_asked(&mut self, window: Window, on: bool, output: Option<String>, client: bool) {
        let id = window.id();
        if let Some(win) = self.windows.get_mut(&id).filter(|win| !win.placed) {
            win.asked_fullscreen = on;
            win.asked_output = output.filter(|_| on);
            return;
        }
        if let Some(win) = self.windows.get_mut(&id) {
            win.left_fullscreen = false;
        }
        if !on && client && self.keeps_fullscreen(window) {
            return;
        }
        if !on && self.unfullscreen_game(window) {
            return self.commit();
        }
        let elsewhere = output
            .filter(|_| on)
            .filter(|name| self.model.output_of(&id).as_deref() != Some(name.as_str()))
            .and_then(|name| self.model.output(&name))
            .map(|output| output.active.clone());
        if let Some(workspace) = elsewhere
            && self.model.move_to_workspace(&id, &workspace, true)
        {
            self.commit();
        }
        self.set_big(window, Big::Fullscreen, on);
    }

    /// Wine drops a game's fullscreen when it loses the focus, and a tile
    /// would give it the layout's size, which it then keeps. A game that
    /// leaves fullscreen while another window has the focus, or within a
    /// second of losing it, keeps its monitor's rect behind them
    /// and is made fullscreen again when it is focused; the configure
    /// without the state is what answers Wine's request.
    fn keeps_fullscreen(&mut self, window: Window) -> bool {
        let id = window.id();
        if self.model.big_of(&id) != Some(Big::Fullscreen)
            || self.model.window(&id).is_none_or(|w| w.content != "game")
        {
            return false;
        }
        let focused = self.model.focused_window() == Some(&id);
        let Some(win) = self.windows.get_mut(&id) else {
            return false;
        };
        let lately = win
            .unfocused_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1));
        if focused && !lately {
            return false;
        }
        if focused {
            window.fullscreen();
        } else {
            win.left_fullscreen = true;
        }
        true
    }

    /// Wine drops a game's fullscreen whenever its window stops covering
    /// its monitor exactly, and pins a borderless game's size limits to
    /// the size it was last given: a tile would hand it the layout's size,
    /// which it would keep. A game that says it is one size floats at that
    /// size instead, in the middle of its output; one that leaves its size
    /// free tiles as any window does.
    fn unfullscreen_game(&mut self, window: Window) -> bool {
        let id = window.id();
        if self.model.big_of(&id) != Some(Big::Fullscreen)
            || self.model.window(&id).is_none_or(|w| w.content != "game")
        {
            return false;
        }
        let limits = window.size_constraints().get_untracked();
        let Some(fixed) = limits
            .min
            .filter(|min| min.width > 0 && min.height > 0 && limits.max == Some(*min))
        else {
            return false;
        };
        let Some(output) = self
            .model
            .output_of(&id)
            .and_then(|name| self.model.output(&name))
            .map(|output| output.geo.rect)
        else {
            return false;
        };
        self.model.set_big(&id, None);
        self.model.set_floating(&id, Some(true));
        let size = (
            f64::from(fixed.width).min(output.w),
            f64::from(fixed.height).min(output.h),
        );
        let rect = self
            .centred(window, output, size)
            .translate(output.x, output.y);
        self.model.place(&id, rect);
        true
    }

    fn set_big(&mut self, window: Window, kind: Big, on: bool) {
        let id = window.id();
        if let Some(win) = self.windows.get_mut(&id) {
            // Hyprland acts on a maximize only once the window has drawn and
            // replays only fullscreen at map (Window.cpp onUpdateState), so
            // a window that asks before then, as GTK apps restoring a
            // maximized session and Electron apps do, opens as a column.
            if kind == Big::Maximized && !win.drawn {
                return;
            }
            if !win.placed {
                win.asked_fullscreen = on;
                return;
            }
        }
        let now = self.model.big_of(&id);
        let changed = match (on, now) {
            (true, now) if now != Some(kind) => self.model.set_big(&id, Some(kind)),
            (false, Some(now)) if now == kind => self.model.set_big(&id, None),
            _ => false,
        };
        if changed {
            self.commit();
        }
    }
}

/// The most the client says it will draw, 0 on an axis it leaves free.
fn max_size(window: Window) -> Option<(f64, f64)> {
    let max = window.size_constraints().get_untracked().max?;
    Some((f64::from(max.width), f64::from(max.height)))
}
