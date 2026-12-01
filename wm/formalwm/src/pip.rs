//! Picture in picture under a hand: the pointer drags one and lets it fly to
//! a corner or behind an edge, two fingers on the touchpad or the screen
//! resize it about the point they hold, and a finger on the screen moves it
//! once it has left the slop of a tap. A press or a tap on the tab of one
//! behind an edge brings it back. Where one rests, and the maths of all of
//! it, is `formalwm_core::pip`.

use std::collections::BTreeMap;

use formalwm_core::{
    geom::Rect as Box2,
    model::Layer,
    pip::{self, Corner, Edges, Limits, Release, Rest, Screen, Side, Tab, Tracker},
    rules,
};
use shojiwm_rs::{
    prelude::*,
    ssd::{
        GesturePinchEventSnapshot, GestureSwipePhaseSnapshot, TouchEventSnapshot,
        TouchPhaseSnapshot, WindowMovePhaseSnapshot, WindowResizeEventSnapshot,
        WindowResizePhaseSnapshot,
    },
};

use crate::{
    drag::drawn_size,
    engine::{Engine, Look, enter},
    windows,
};

/// The two glyphs of Lucide's font (1.34.0, as `dev/tarball.sh` pins it) the
/// tab is drawn with: `pyftsubset lucide.ttf --unicodes=E06E,E06F`.
const LUCIDE: &[u8] = include_bytes!("../assets/fonts/lucide-chevrons.ttf");
const CHEVRON_LEFT: &str = "\u{E06E}";
const CHEVRON_RIGHT: &str = "\u{E06F}";
const CHEVRON: f64 = 20.0;

#[derive(Default)]
pub struct Pip {
    /// Where each picture the engine placed rests. One a rule placed has no
    /// entry until a hand moves it.
    rests: BTreeMap<String, Rest>,
    /// Each picture's width over its height, as its client drew it. Kept
    /// apart from its rect, whose whole pixels are only close to it.
    aspects: BTreeMap<String, f64>,
    /// The corner the last picture was left in and the width it was pinched
    /// to: the next one opens like it.
    corner: Option<Corner>,
    width: Option<f64>,
    tracker: Tracker,
    pinch: Option<Pinch>,
    touch: Touch,
    /// The left button went down on this picture, here: its client has the
    /// press until the pointer leaves the slop of a click.
    press: Option<(String, (f64, f64))>,
    /// The fingers on the screen, by their id.
    points: BTreeMap<i32, (f64, f64)>,
}

struct Pinch {
    id: String,
    start: Box2,
    /// The point the fingers took hold of, and how far they carried it.
    focus: (f64, f64),
    pan: (f64, f64),
    limits: Limits,
}

#[derive(Default)]
enum Touch {
    #[default]
    Idle,
    /// Not a picture's, or over with: nothing until every finger is up.
    Spent,
    /// One finger on a picture, inside the slop: its client has the touch.
    Pending {
        id: String,
        finger: i32,
        start: (f64, f64),
    },
    Drag {
        id: String,
        finger: i32,
        /// From the picture's corner to the finger.
        grip: (f64, f64),
    },
    /// Two fingers on a picture; `self.pinch` has the rest.
    Pinch {
        fingers: (i32, i32),
        /// How far apart they came down, and the point between them.
        span: f64,
        middle: (f64, f64),
    },
}

impl Pip {
    /// No finger of a touch is the engine's.
    #[cfg(test)]
    pub fn untouched(&self) -> bool {
        matches!(self.touch, Touch::Idle)
    }

    /// No pinch has a picture.
    #[cfg(test)]
    pub fn unpinched(&self) -> bool {
        self.pinch.is_none()
    }
}

/// Before the compositor runs, which is when it reads its fonts.
pub fn add_fonts() {
    shojiwm_rs::fonts::add(LUCIDE);
}

pub fn setup() {
    COMPOSITOR.event.on_gesture_pinch_async(|event| {
        let event = event.clone();
        enter(move |engine| engine.pinch(&event));
    });
    COMPOSITOR.event.on_touch_async(|event| {
        let event = event.clone();
        enter(move |engine| engine.touch(&event));
    });
}

fn between(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0)
}

fn apart(a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// Where the compositor keeps a picture's tab in its frame's composition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TabAnchor {
    pub side: Side,
    /// How far the tab's box goes on past the output's edge, to keep its
    /// outer corners out of sight.
    pub overhang: f64,
}

/// The tab of a stashed picture: a popup of its frame, so it goes where the
/// picture goes, is above every window and takes input in its own box alone.
pub fn tab(window: Window, look: Look) -> Option<Element> {
    let TabAnchor { side, overhang } = window.state(&windows::TAB).get()?;
    let hover = signal(false);
    let wash = Animation::new(0.0);
    let (ms, [x1, y1, x2, y2]) = look.tab.fade;
    effect(move || {
        let to = if hover.get() { 1.0 } else { 0.0 };
        if ms < 1.0 {
            wash.set(to);
        } else if wash.get_untracked() != to {
            wash.start(AnimationOptions::to(to, ms).easing(cubic_bezier(x1, y1, x2, y2)));
        }
    });
    let shown = window.state(&windows::TAB_SHOWN);
    let (placement, glyph) = match side {
        Side::Left => (PopupPlacement::Right, CHEVRON_RIGHT),
        Side::Right => (PopupPlacement::Left, CHEVRON_LEFT),
    };
    // The card's two lines, as a window's frame has them.
    let (lit, line, fade) = look.lit.unwrap_or((0.0, look.tab.line, 1.0));
    let inner = Style::new()
        .border(lit, line)
        .border_fade(fade)
        .border_radius((look.rounding - 1.0).max(0.0))
        .flex_grow(1.0)
        .align_items(AlignItems::Center);
    let inner = match side {
        Side::Left => inner.padding_left(overhang),
        Side::Right => inner.padding_right(overhang),
    };
    let chevron = Label::new(glyph).style(
        Style::new()
            .font_family(vec!["lucide".to_owned()])
            .font_size(CHEVRON)
            .line_height(CHEVRON)
            .flex_grow(1.0)
            .text_align("center")
            .color(look.tab.ink),
    );
    let card = Style::new()
        .size(pip::TAB.0 + overhang, pip::TAB.1)
        .background(derive(move || {
            windows::blend(look.tab.fill, look.tab.hover, wash.get())
        }))
        .border(1.0, look.tab.line)
        .border_radius(look.rounding)
        .opacity(derive(move || shown.get() as f32));
    Some(
        Popup::new()
            .placement(placement)
            .align(PopupAlign::Center)
            .collision(PopupCollision::None)
            .layer(PopupLayer::Top)
            .mode(PopupMode::Manual)
            .offset(window.state(&windows::TAB_OFFSET))
            .child(
                Flex::column()
                    .style(card)
                    .on_hover_change(move |on| hover.set(on))
                    .child(Flex::row().style(inner).child(chevron)),
            ),
    )
}

/// What a rule says against a window being a picture: it unpins it, puts
/// it in an overlay or says so outright. One that tiles it is seen where
/// the rules are resolved.
pub fn allowed(effect: &rules::Effect) -> bool {
    effect.pip != Some(false) && effect.pin != Some(false) && effect.overlay.is_none()
}

/// What a window says about being a picture.
pub fn hints<'a>(window: Window, title: &'a str, xwayland: bool) -> pip::Hints<'a> {
    let x11 = window.x11().get_untracked();
    pip::Hints {
        title,
        xwayland,
        above: x11.is_some_and(|state| state.above),
        sticky: x11.is_some_and(|state| state.sticky),
        fixed_aspect: x11.is_some_and(|state| state.aspect.is_some()),
    }
}

impl Engine {
    fn pip_screens(&self) -> Vec<Screen> {
        let outputs: Vec<(Box2, Box2)> = self
            .model
            .outputs
            .iter()
            .map(|output| (output.geo.rect, output.geo.usable))
            .collect();
        let options = &self.model.options;
        pip::screens(&outputs, options.gaps_out + options.border)
    }

    /// The screen of the output a picture is on.
    fn pip_screen(&self, id: &str) -> Option<Screen> {
        let rect = self
            .model
            .output(&self.model.output_of(id)?)
            .map(|output| output.geo.rect)?;
        self.pip_screens()
            .into_iter()
            .find(|screen| screen.rect == rect)
    }

    /// The ratio a picture is held to: its X11 hint, else what it drew.
    fn pip_aspect(&self, id: &str) -> f64 {
        let hint = self
            .windows
            .get(id)
            .and_then(|win| win.handle.x11().get_untracked()?.aspect);
        hint.or_else(|| self.pip.aspects.get(id).copied())
            .unwrap_or(16.0 / 9.0)
    }

    /// The sizes a picture takes on `screen`: the screen's, and never less
    /// than its client can draw.
    fn pip_limits(&self, id: &str, screen: &Screen) -> Limits {
        let limits = screen.limits(self.pip_aspect(id));
        Limits {
            min: limits.min.max(self.pip_least(id)).min(limits.max),
            ..limits
        }
    }

    /// The least width a picture's client can draw at its ratio.
    fn pip_least(&self, id: &str) -> f64 {
        self.windows
            .get(id)
            .and_then(|win| win.handle.size_constraints().get_untracked().min)
            .map_or(0.0, |min| {
                f64::from(min.width).max(f64::from(min.height) * self.pip_aspect(id))
            })
    }

    /// The tab of a picture drawn at `rect`.
    pub fn pip_tab(&self, id: &str, rect: Box2) -> Option<Tab> {
        self.pip_screen(id)?.tab(rect)
    }

    /// A picture's rect in the model, global.
    fn pip_box(&self, id: &str) -> Option<Box2> {
        let window = self.model.window(id).filter(|window| window.pip)?;
        let origin = self.model.output(&self.model.output_of(id)?)?.geo.rect;
        Some(window.float_rect.translate(origin.x, origin.y))
    }

    /// Where a picture is drawn this frame: on its way somewhere, not where
    /// the model has it.
    fn pip_drawn(&self, id: &str) -> Option<Box2> {
        let rect = self.pip_box(id)?;
        Some(self.scene.visual(id).map_or(rect, |visual| visual.rect))
    }

    /// The picture a press at a point would land on: `hit` is the window
    /// the compositor finds there, none where a layer surface of the shell
    /// covers it.
    fn pip_at(&self, at: (f64, f64), hit: Option<&str>) -> Option<String> {
        let hit = hit?;
        self.scene
            .frame()
            .iter()
            .find(|visual| {
                let on = |rect: Box2| rect.contains(at.0, at.1);
                visual.id == hit
                    && visual.layer == Layer::Pip
                    && (on(visual.rect)
                        || self
                            .pip_tab(hit, visual.rect)
                            .is_some_and(|tab| on(tab.rect)))
            })
            .map(|visual| visual.id.clone())
    }

    fn pip_stashed(&self, id: &str) -> bool {
        matches!(self.pip.rests.get(id), Some(Rest::Stash { .. }))
    }

    /// A picture belongs to the output it is over.
    fn pip_home(&mut self, id: &str, at: (f64, f64)) {
        let here = self.output_at(at);
        if here.is_none() || here == self.model.output_of(id) {
            return;
        }
        let workspace = here
            .and_then(|output| self.model.active_workspace(&output))
            .map(|ws| ws.id.clone());
        if let Some(workspace) = workspace {
            self.model.move_to_workspace(id, &workspace, false);
        }
    }

    /// The picture is at `rect`, under a hand at `at`.
    fn pip_follow(&mut self, id: &str, rect: Box2, at: (f64, f64), now: f64) {
        self.pip_home(id, at);
        self.model.place(id, rect);
        self.scene.sync(&self.model);
        self.scene.land(id);
        self.pip.tracker.push(at, now);
        self.present();
    }

    /// Sends a picture from where it is drawn to `rest` on `screen`, at the
    /// speed the hand had.
    fn pip_rest(&mut self, id: &str, screen: &Screen, rest: Rest, velocity: (f64, f64)) {
        let (Some(rect), Some(from)) = (self.pip_box(id), self.pip_drawn(id)) else {
            return;
        };
        self.pip_home(id, screen.rect.center());
        let size = self.pip_limits(id, screen).whole(rect.w);
        self.model.place(id, screen.rest(rest, size));
        match rest {
            // Out of the way: the keyboard goes back to what is in view.
            Rest::Stash { .. } => self.model.yield_focus(id),
            Rest::Corner(corner) => self.pip.corner = Some(corner),
        }
        self.pip.rests.insert(id.to_owned(), rest);
        self.scene.sync(&self.model);
        self.scene.carry(id, from);
        self.scene.fling(id, velocity);
        self.commit();
    }

    /// A hand let the picture go.
    fn pip_settle(&mut self, id: &str, release: Release) {
        let Some(from) = self.pip_drawn(id) else {
            return;
        };
        let screens = self.pip_screens();
        let side = match self.pip.rests.get(id) {
            Some(Rest::Stash { side, .. }) => Some(*side),
            _ => None,
        };
        match pip::land(&screens, from, release, side) {
            Some((index, rest)) => self.pip_rest(id, &screens[index], rest, release.velocity),
            None => self.commit(),
        }
        self.pip_look(id);
    }

    /// What a picture drew while a hand had it was not looked at.
    fn pip_look(&mut self, id: &str) {
        if let Some(window) = self.windows.get(id).map(|win| win.handle) {
            self.redrawn(window, drawn_size(window));
        }
    }

    fn pip_held(&self, id: &str) -> bool {
        self.pip.pinch.as_ref().is_some_and(|pinch| pinch.id == id)
            || matches!(&self.pip.touch, Touch::Drag { id: held, .. } if held == id)
    }

    /// The box a rule gave a picture, filled as far as its own ratio lets it.
    /// One smaller than its client can draw would hang off the rule's corner.
    pub fn pip_ruled(&self, id: &str, rect: Box2) -> Box2 {
        let free = Limits {
            min: self.pip_least(id).max(1.0),
            max: f64::INFINITY,
            aspect: self.pip_aspect(id),
        };
        let output = self.pip_screen(id).map_or(rect, |screen| screen.rect);
        pip::reshape(rect, free.within((rect.w, rect.h)), output)
    }

    /// A picture put somewhere over the socket has no rest until a hand
    /// next lets it go.
    pub fn pip_put(&mut self, id: &str, rect: Box2) -> Box2 {
        if self.pip_box(id).is_none() {
            return rect;
        }
        self.pip.rests.remove(id);
        self.pip_ruled(id, rect)
    }

    /// What a picture's client draws when it is free to pick, which is its
    /// video's own shape.
    pub fn pip_shaped(&mut self, id: &str, size: (f64, f64)) {
        self.pip
            .aspects
            .insert(id.to_owned(), size.0 / size.1.max(1.0));
    }

    /// A picture's client drew itself at a size of its own: a video of
    /// another shape, or the least it can. It keeps its rest.
    pub fn pip_redrawn(&mut self, id: &str, size: (f64, f64)) {
        if self.pip_held(id) {
            return;
        }
        if !pip::shaped(size, self.pip_aspect(id)) {
            self.pip_shaped(id, size);
        }
        let (Some(rect), Some(screen)) = (self.pip_box(id), self.pip_screen(id)) else {
            return;
        };
        let size = self.pip_limits(id, &screen).whole(size.0);
        let rect = match self.pip.rests.get(id) {
            Some(rest) => screen.rest(*rest, size),
            None => pip::reshape(rect, size, screen.rect),
        };
        if self.model.place(id, rect) {
            self.scene.sync(&self.model);
            self.scene.land(id);
            self.commit();
        }
    }

    /// The pointer has an edge or a corner of a picture. `start` is its rect
    /// when it was taken.
    pub fn pip_resize(&mut self, id: &str, start: Box2, event: &WindowResizeEventSnapshot) {
        let Some(screen) = self.pip_screen(id) else {
            return;
        };
        let (from, to) = (&event.start_rect, &event.current_rect);
        let pulled = Box2::new(
            start.x + to.x - from.x,
            start.y + to.y - from.y,
            (start.w + to.width - from.width).max(1.0),
            (start.h + to.height - from.height).max(1.0),
        );
        let edges = Edges {
            left: event.edges.left,
            right: event.edges.right,
            top: event.edges.top,
            bottom: event.edges.bottom,
        };
        let limits = self.pip_limits(id, &screen);
        let rect = pip::resize(start, pulled, edges, limits, screen.area);
        self.model.place(id, rect);
        self.scene.sync(&self.model);
        self.scene.land(id);
        if !matches!(
            event.phase,
            WindowResizePhaseSnapshot::End | WindowResizePhaseSnapshot::Cancel
        ) {
            return self.present();
        }
        self.pip.width = Some(rect.w);
        match self.pip.rests.get(id).copied() {
            Some(rest) => self.pip_rest(id, &screen, rest, (0.0, 0.0)),
            None => self.commit(),
        }
        self.pip_look(id);
    }

    /// The pointer has a picture: the compositor's move, started by its
    /// client or with Super held.
    pub fn pip_move(
        &mut self,
        id: &str,
        rect: Box2,
        pointer: (f64, f64),
        phase: WindowMovePhaseSnapshot,
        now: f64,
    ) {
        self.pip.press = None;
        match phase {
            WindowMovePhaseSnapshot::Start => {
                self.pip.tracker = Tracker::default();
                self.pip_follow(id, rect, pointer, now);
            }
            WindowMovePhaseSnapshot::Update => self.pip_follow(id, rect, pointer, now),
            WindowMovePhaseSnapshot::End => {
                self.pip_follow(id, rect, pointer, now);
                self.pip_settle(id, self.pip.tracker.release(now));
            }
            WindowMovePhaseSnapshot::Cancel => self.pip_settle(id, Release::default()),
        }
    }

    /// The left button went down: on a picture or its tab it may become a
    /// drag.
    pub fn pip_pressed(&mut self, at: (f64, f64), hit: Option<&str>) {
        self.pip.press = self
            .pip_at(at, hit)
            .filter(|_| !self.overview.open)
            .map(|id| (id, at));
    }

    /// The button came up where it went down: on a tab that brings the
    /// picture back.
    pub fn pip_released(&mut self) {
        if let Some((id, _)) = self.pip.press.take() {
            self.pip_unstash(&id);
        }
    }

    /// The press turned into something else.
    pub fn pip_unpressed(&mut self) {
        self.pip.press = None;
    }

    /// The pointer moved. Past the slop with the button still down on a
    /// picture, the press is a drag: the compositor takes it from the client,
    /// which is how a player with no title bar to hold is moved by its body.
    pub fn pip_pointer(&mut self, at: (f64, f64)) {
        let Some((id, start)) = &self.pip.press else {
            return;
        };
        if apart(at, *start) <= pip::SLOP {
            return;
        }
        let id = id.clone();
        self.pip.press = None;
        if self.hold.window_drag.is_some() || self.overview.open {
            return;
        }
        if let Some(win) = self.windows.get(&id) {
            win.handle.begin_move();
        }
    }

    /// An X11 window says after it opened that it is to stay above the
    /// rest, which is when a player turns out to be a picture in picture.
    pub fn pip_noticed(&mut self, window: Window) {
        let id = window.id();
        let Some(record) = self.model.window(&id) else {
            return;
        };
        if record.pip {
            // Its hints change with its video's shape.
            return self.pip_look(&id);
        }
        let xwayland = window.is_xwayland().get_untracked();
        let hints = hints(window, &record.title, xwayland);
        if hints.above && pip::recognise(&hints) {
            self.pip_promote(window);
        }
    }

    fn pip_unstash(&mut self, id: &str) {
        let Some(Rest::Stash { side, down }) = self.pip.rests.get(id).copied() else {
            return;
        };
        if let Some(screen) = self.pip_screen(id) {
            let corner = Rest::Corner(pip::unstash(side, down));
            self.pip_rest(id, &screen, corner, (0.0, 0.0));
        }
    }

    /// A new picture no rule gave a place: the size it asked for where that
    /// fits, in the corner the last one was left in.
    pub fn pip_open(&mut self, id: &str, natural: (f64, f64)) -> Option<Box2> {
        let screen = self.pip_screen(id)?;
        let limits = self.pip_limits(id, &screen);
        let size = limits.whole(self.pip.width.unwrap_or(natural.0));
        // The corner the last one was left in, or the next one no picture
        // of this output rests in.
        let output = self.model.output_of(id);
        let taken: Vec<Rest> = self
            .pip
            .rests
            .iter()
            .filter(|(other, _)| self.model.output_of(other) == output)
            .map(|(_, rest)| *rest)
            .collect();
        let corners = [
            self.pip.corner.unwrap_or(Corner::BottomRight),
            Corner::BottomRight,
            Corner::BottomLeft,
            Corner::TopRight,
            Corner::TopLeft,
        ];
        let free = corners
            .iter()
            .find(|corner| !taken.contains(&Rest::Corner(**corner)));
        let rest = Rest::Corner(*free.unwrap_or(&corners[0]));
        self.pip.rests.insert(id.to_owned(), rest);
        Some(screen.rest(rest, size))
    }

    /// A window says after it opened that it is a picture. The rules are
    /// asked again with that said, as they are when a window is placed, so
    /// a rule that tiles it or keeps it from being one still does, and one
    /// that sizes or places it does that.
    pub fn pip_promote(&mut self, window: Window) {
        let id = window.id();
        let effect = self.effect(window);
        let wanted = effect.pip.unwrap_or(effect.float == Some(true));
        if !wanted || !allowed(&effect) || window.is_fullscreen().get_untracked() {
            return;
        }
        self.model.set_floating(&id, Some(true));
        self.model.set_pinned(&id, true);
        if !self.model.set_pip(&id, true) {
            return;
        }
        // It was laid out as a tile, so the size it has says nothing: a
        // quarter of the work area's width, at the shape its hints give.
        let aspect = window.x11().get_untracked().and_then(|state| state.aspect);
        let aspect = aspect.unwrap_or(16.0 / 9.0);
        self.pip_shaped(&id, (aspect, 1.0));
        let width = self
            .pip_screen(&id)
            .map_or(480.0, |screen| (screen.area.w / 4.0).round());
        let output = self
            .model
            .output_of(&id)
            .and_then(|output| self.model.output(&output))
            .map(|output| output.geo.rect);
        let ruled = output.and_then(|output| {
            rules::float_rect(&effect, (output.w, output.h), Some((width, width / aspect)))
                .map(|local| self.pip_ruled(&id, local.translate(output.x, output.y)))
        });
        if let Some(rect) = ruled.or_else(|| self.pip_open(&id, (width, width / aspect))) {
            self.model.place(&id, rect);
        }
        if let Some(win) = self.windows.get_mut(&id) {
            win.sized = true;
            win.effect = effect;
        }
        self.commit();
    }

    /// The outputs or what their layers leave free changed: every picture
    /// the engine placed goes back to its rest on the output it is on now.
    pub fn pip_reanchor(&mut self) {
        let rests: Vec<(String, Rest)> = self
            .pip
            .rests
            .iter()
            .map(|(id, rest)| (id.clone(), *rest))
            .collect();
        for (id, rest) in rests {
            let (Some(rect), Some(screen)) = (self.pip_box(&id), self.pip_screen(&id)) else {
                self.pip.rests.remove(&id);
                continue;
            };
            let rest = match rest {
                Rest::Stash { side, down }
                    if !match side {
                        Side::Left => screen.stash_left,
                        Side::Right => screen.stash_right,
                    } =>
                {
                    Rest::Corner(pip::unstash(side, down))
                }
                rest => rest,
            };
            let size = self.pip_limits(&id, &screen).whole(rect.w);
            if screen.rest(rest, size) != rect || self.pip.rests.get(&id) != Some(&rest) {
                self.pip_rest(&id, &screen, rest, (0.0, 0.0));
            }
        }
    }

    pub fn pip_gone(&mut self, id: &str) {
        self.pip.rests.remove(id);
        self.pip.aspects.remove(id);
        if self.pip.pinch.as_ref().is_some_and(|pinch| pinch.id == id) {
            self.pip.pinch = None;
        }
        let held = match &self.pip.touch {
            Touch::Pending { id: held, .. } | Touch::Drag { id: held, .. } => held == id,
            Touch::Pinch { .. } => self.pip.pinch.is_none(),
            Touch::Idle | Touch::Spent => false,
        };
        if held {
            self.pip.touch = Touch::Spent;
        }
    }

    /// Two fingers on the touchpad with the pointer over a picture.
    fn pinch(&mut self, event: &GesturePinchEventSnapshot) {
        let now = event.timestamp as f64;
        match event.phase {
            GestureSwipePhaseSnapshot::Begin => {
                let at = event.position.as_ref().map(|at| (at.x, at.y));
                if let Some(at) = at
                    && let Some(id) = self.pip_at(at, event.window_id.as_deref())
                {
                    self.pinch_begin(id, at);
                }
            }
            GestureSwipePhaseSnapshot::Update => {
                if let Some(pinch) = self.pip.pinch.as_mut() {
                    pinch.pan.0 += event.delta_x;
                    pinch.pan.1 += event.delta_y;
                    self.pinch_to(event.scale, now);
                }
            }
            GestureSwipePhaseSnapshot::End => self.pinch_end(now, false),
            GestureSwipePhaseSnapshot::Cancel => self.pinch_end(now, true),
        }
    }

    fn pinch_begin(&mut self, id: String, focus: (f64, f64)) {
        if self.overview.open || self.pip_stashed(&id) {
            return;
        }
        let (Some(rect), Some(drawn), Some(screen)) =
            (self.pip_box(&id), self.pip_drawn(&id), self.pip_screen(&id))
        else {
            return;
        };
        // From where it is drawn: a pinch can catch it on its way.
        let start = Box2::new(drawn.x, drawn.y, rect.w, rect.h);
        self.pip.tracker = Tracker::default();
        self.pip.pinch = Some(Pinch {
            limits: self.pip_limits(&id, &screen),
            id,
            start,
            focus,
            pan: (0.0, 0.0),
        });
    }

    fn pinch_to(&mut self, scale: f64, now: f64) {
        let Some(pinch) = &self.pip.pinch else {
            return;
        };
        let id = pinch.id.clone();
        let shape = pip::pinch(pinch.start, scale, pinch.focus, pinch.pan, pinch.limits);
        let at = (pinch.focus.0 + pinch.pan.0, pinch.focus.1 + pinch.pan.1);
        self.pip.tracker.push(at, now);
        let (w, h) = pinch.limits.whole(shape.rect.w);
        self.model
            .place(&id, Box2::new(shape.rect.x, shape.rect.y, w, h));
        self.scene.sync(&self.model);
        // Past a limit the client keeps the limit's size and the picture is
        // drawn stretched.
        self.scene.hold(&id, shape.drawn);
        self.present();
    }

    fn pinch_end(&mut self, now: f64, cancelled: bool) {
        let Some(pinch) = self.pip.pinch.take() else {
            return;
        };
        let from = self.pip_drawn(&pinch.id);
        if cancelled {
            self.model.place(&pinch.id, pinch.start);
            self.scene.sync(&self.model);
            if let Some(from) = from {
                self.scene.hold(&pinch.id, from);
            }
        } else {
            self.pip.width = self.pip_box(&pinch.id).map(|rect| rect.w);
        }
        self.scene.release(&pinch.id);
        let release = if cancelled {
            Release::default()
        } else {
            self.pip.tracker.release(now)
        };
        self.pip_settle(&pinch.id, release);
    }

    /// A finger on the touchscreen, after its client has heard of it.
    fn touch(&mut self, event: &TouchEventSnapshot) {
        let now = event.timestamp as f64;
        let at = event.position.as_ref().map(|at| (at.x, at.y));
        match (event.phase, at) {
            (TouchPhaseSnapshot::Down, Some(at)) => {
                self.touch_down(event.id, at, event.window_id.as_deref())
            }
            (TouchPhaseSnapshot::Motion, Some(at)) => self.touch_motion(event.id, at, now),
            (TouchPhaseSnapshot::Up, _) => self.touch_up(event.id, now, false),
            // The device gave the whole touch up, whichever finger says so.
            (TouchPhaseSnapshot::Cancel, _) => self.touch_dropped(now),
            _ => {}
        }
        if event.fingers == 0 {
            self.touch_dropped(now);
            self.pip.touch = Touch::Idle;
            self.pip.points.clear();
        }
    }

    /// The touch is over without its fingers lifting: what they held goes
    /// back to rest.
    fn touch_dropped(&mut self, now: f64) {
        match std::mem::replace(&mut self.pip.touch, Touch::Spent) {
            Touch::Drag { id, .. } => self.pip_settle(&id, Release::default()),
            Touch::Pinch { .. } => self.pinch_end(now, true),
            Touch::Idle => self.pip.touch = Touch::Idle,
            Touch::Pending { .. } | Touch::Spent => {}
        }
    }

    fn touch_down(&mut self, finger: i32, at: (f64, f64), hit: Option<&str>) {
        self.pip.points.insert(finger, at);
        let on = self.pip_at(at, hit);
        self.pip.touch = match std::mem::take(&mut self.pip.touch) {
            Touch::Idle => match on {
                Some(id) if self.overview.open => {
                    let _ = id;
                    Touch::Spent
                }
                // A tap or a drag, as any picture's; its tab is not a client
                // that could have it first.
                Some(id) => Touch::Pending {
                    id,
                    finger,
                    start: at,
                },
                None => Touch::Spent,
            },
            // A second finger on the picture the first one has.
            Touch::Pending {
                id, finger: first, ..
            }
            | Touch::Drag {
                id, finger: first, ..
            } if on.as_deref() == Some(id.as_str()) => {
                let other = self.pip.points.get(&first).copied().unwrap_or(at);
                COMPOSITOR.input.take_touch();
                self.pinch_begin(id, between(other, at));
                if self.pip.pinch.is_some() {
                    Touch::Pinch {
                        fingers: (first, finger),
                        span: apart(other, at).max(1.0),
                        middle: between(other, at),
                    }
                } else {
                    Touch::Spent
                }
            }
            other => other,
        };
    }

    fn touch_motion(&mut self, finger: i32, at: (f64, f64), now: f64) {
        self.pip.points.insert(finger, at);
        match &self.pip.touch {
            Touch::Pending {
                id,
                finger: first,
                start,
            } if *first == finger && apart(at, *start) > pip::SLOP => {
                let (id, start) = (id.clone(), *start);
                let Some(drawn) = self.pip_drawn(&id) else {
                    return;
                };
                // A drag from here on: the client hears no more of the touch.
                COMPOSITOR.input.take_touch();
                self.pip.tracker = Tracker::default();
                self.pip.touch = Touch::Drag {
                    id,
                    finger,
                    grip: (start.0 - drawn.x, start.1 - drawn.y),
                };
                self.touch_motion(finger, at, now);
            }
            Touch::Drag {
                id,
                finger: first,
                grip,
            } if *first == finger => {
                let (id, grip) = (id.clone(), *grip);
                if let Some(rect) = self.pip_box(&id) {
                    let rect = Box2::new(at.0 - grip.0, at.1 - grip.1, rect.w, rect.h);
                    self.pip_follow(&id, rect, at, now);
                }
            }
            Touch::Pinch {
                fingers,
                span,
                middle,
            } => {
                let (Some(a), Some(b)) = (
                    self.pip.points.get(&fingers.0),
                    self.pip.points.get(&fingers.1),
                ) else {
                    return;
                };
                let (scale, here) = (apart(*a, *b) / span, between(*a, *b));
                let pan = (here.0 - middle.0, here.1 - middle.1);
                if let Some(pinch) = self.pip.pinch.as_mut() {
                    pinch.pan = pan;
                }
                self.pinch_to(scale, now);
            }
            _ => {}
        }
    }

    fn touch_up(&mut self, finger: i32, now: f64, cancelled: bool) {
        self.pip.points.remove(&finger);
        self.pip.touch = match std::mem::take(&mut self.pip.touch) {
            Touch::Drag {
                id, finger: first, ..
            } if first == finger => {
                let release = if cancelled {
                    Release::default()
                } else {
                    self.pip.tracker.release(now)
                };
                self.pip_settle(&id, release);
                Touch::Spent
            }
            Touch::Pinch { fingers, .. } if fingers.0 == finger || fingers.1 == finger => {
                self.pinch_end(now, cancelled);
                Touch::Spent
            }
            Touch::Pending {
                id, finger: first, ..
            } if first == finger => {
                self.pip_unstash(&id);
                Touch::Spent
            }
            other => other,
        };
    }
}
