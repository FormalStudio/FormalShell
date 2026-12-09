//! The engine's one state and the turn every change takes through it: the
//! model moves, the scene follows, the windows' signals are written, the
//! socket hears about it.

use std::{
    any::Any,
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    rc::Rc,
    time::Instant,
};

use formalwm_core::{
    color::Rgba,
    model::{Big, Layer, Model, WorkspaceSpec},
    motion::Clocks,
    pip::{Side, Tab},
    rules,
    scene::{Scene, Visual},
    settings::Settings,
};
use fs_wm_proto as proto;
use shojiwm_rs::{ipc::IpcServer, prelude::*};

use crate::{drag, gestures, handover, overview, pip, pip::TabAnchor, stage, windows};

/// One window the compositor has: its handle and what the rules gave it.
pub struct Win {
    pub handle: Window,
    pub effect: rules::Effect,
    /// The model has it.
    pub placed: bool,
    /// A float without a size rule has taken the size its client chose.
    pub sized: bool,
    /// Out of sight until it draws itself at its float's size; the timer
    /// shows it anyway.
    pub held: Option<TimerHandle>,
    /// Fullscreen as the client asked before it was placed.
    pub asked_fullscreen: bool,
    /// The output that request named: an X11 game's is the monitor its
    /// window sits on, which Wine keeps it fullscreen on only at that
    /// monitor's size.
    pub asked_output: Option<String>,
    /// A game that left fullscreen as the focus went from it, Wine's
    /// answer to losing the focus: still fullscreen in the model, and told
    /// so again once it has the focus back.
    pub left_fullscreen: bool,
    /// When it last lost the focus.
    pub unfocused_at: Option<Instant>,
    /// The client has drawn it: Hyprland's mapped.
    pub drawn: bool,
    /// The size its client draws and those it was told since: a buffer at
    /// one of these is the client catching up, not a size of its own.
    pub told: Vec<(f64, f64)>,
    /// An edge of it is in the pointer's hand.
    pub resizing: bool,
    /// Its global rect when the pointer took it to move or resize it.
    pub grabbed: Option<formalwm_core::geom::Rect>,
    pub scope: Scope,
}

/// How many told sizes a client that never draws them is kept to.
pub const TOLD: usize = 32;

/// Within a pixel: the compositor rounds the rect's edges, not its size.
fn same((w, h): (f64, f64), (tw, th): (f64, f64)) -> bool {
    (w - tw).abs() <= 1.0 && (h - th).abs() <= 1.0
}

impl Win {
    pub fn tell(&mut self, size: (f64, f64)) {
        if self.told.last() == Some(&size) {
            return;
        }
        // The first is what it draws now, however many come after it.
        if self.told.len() == TOLD {
            self.told.remove(1);
        }
        self.told.push(size);
    }

    /// Whether a buffer of `size` is one the client was told. Once it draws
    /// one of them, those before it can no longer come.
    pub fn drew_told(&mut self, size: (f64, f64)) -> bool {
        let drew = |&told: &(f64, f64)| same(size, told);
        let at = if self.told.last().is_some_and(drew) {
            Some(self.told.len() - 1)
        } else {
            self.told.iter().position(drew)
        };
        if let Some(at) = at {
            self.told.drain(..at);
        }
        at.is_some()
    }
}

/// What a window's frame is drawn with. A change rebuilds every frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// The stroke's colour, focused and not.
    pub active: Color,
    pub inactive: Color,
    pub stroke: f64,
    /// The lit line inside the stroke: its width, colour, and its alpha at
    /// the bottom as a share of the top's.
    pub lit: Option<(f64, Color, f64)>,
    /// How far the frame reaches out from the window: the model's border.
    pub border: f64,
    pub rounding: f64,
    pub shadow: Option<(BoxShadow, BoxShadow)>,
    pub tab: TabLook,
    /// How long the colours take between focused and not, and on what
    /// curve; no time at all with motion off.
    pub tint: (f64, [f64; 4]),
}

/// A stashed picture's tab: a card of the shell's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TabLook {
    pub fill: Color,
    /// The fill under the pointer.
    pub hover: Color,
    pub line: Color,
    pub ink: Color,
    /// How long the hover takes, and on what curve.
    pub fade: (f64, [f64; 4]),
}

/// How much of the ink is in a tab's fill under the pointer.
const TAB_WASH: f64 = 0.08;

/// The signals the compositions read; they never read the engine itself,
/// which may be in the middle of a turn when they run.
#[derive(Clone, Copy)]
pub struct Signals {
    pub look: Signal<Look>,
    pub stage: Signal<stage::Stage>,
}

pub struct Engine {
    pub dir: PathBuf,
    pub settings: Rc<Settings>,
    /// The workspaces as last given to the model.
    pub specs: Vec<WorkspaceSpec>,
    pub theme: proto::Theme,
    pub model: Model,
    pub scene: Scene,
    /// By the compositor's id, which is the model's.
    pub windows: BTreeMap<String, Win>,
    pub signals: Signals,
    pub ipc: Option<IpcServer>,
    pub driver: Option<PollHandle>,
    pub clocks: Clocks,
    pub state_pending: bool,
    pub last_state: String,
    pub asked_focus: Option<String>,
    pub focus_pending: bool,
    pub bind_ids: Vec<String>,
    pub escapes: BTreeMap<String, Vec<String>>,
    /// The shell asked for no cursor, or it has not arrived yet.
    pub cursor_hidden: bool,
    pub shell_arrived: bool,
    /// The pointer went idle over a window whose rule hides it then.
    pub cursor_idle: bool,
    pub idle_timer: Option<TimerHandle>,
    pub cursor: crate::cursor::Dynamic,
    pub gesture: gestures::Gesture,
    pub overview: overview::Overview,
    pub handover: handover::HandOver,
    pub drag: Option<drag::Drag>,
    pub hold: drag::Hold,
    pub pip: pip::Pip,
}

type Turn = Box<dyn FnOnce(&mut Engine)>;

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
    static DEFERRED: RefCell<Vec<Turn>> = const { RefCell::new(Vec::new()) };
    /// The panics already logged, by turn and message: one that repeats
    /// every frame is logged the first time.
    static PANICKED: RefCell<BTreeSet<(String, String)>> = const { RefCell::new(BTreeSet::new()) };
    /// What the output and input factories read; they run inside turns.
    static SETTINGS: RefCell<Rc<Settings>> = RefCell::new(Rc::new(Settings::default()));
}

pub fn install(engine: Engine) {
    SETTINGS.with(|cell| *cell.borrow_mut() = engine.settings.clone());
    ENGINE.with(|cell| *cell.borrow_mut() = Some(engine));
}

pub fn settings() -> Rc<Settings> {
    SETTINGS.with(|cell| cell.borrow().clone())
}

pub fn set_settings(settings: Rc<Settings>) {
    SETTINGS.with(|cell| *cell.borrow_mut() = settings);
}

/// What the turn put off, in the order it was asked; each may put off more.
fn run_deferred(engine: &mut Engine) {
    while let Some(next) = DEFERRED.with(|deferred| {
        let mut deferred = deferred.borrow_mut();
        (!deferred.is_empty()).then(|| deferred.remove(0))
    }) {
        next(engine);
    }
}

/// Runs `f` and what it put off, catching a panic in either here: the
/// lib's own guard around a listener would leave the engine half changed
/// and the put-off turns queued to fail again in front of every turn after.
fn guarded<F: FnOnce(&mut Engine) -> R, R>(engine: &mut Engine, f: F) -> Result<R, String> {
    let ran = catch_unwind(AssertUnwindSafe(|| {
        let result = f(engine);
        run_deferred(engine);
        result
    }));
    ran.map_err(|payload| {
        DEFERRED.with(|deferred| deferred.borrow_mut().clear());
        let message = panic_message(payload.as_ref());
        let cause = std::any::type_name::<F>();
        let first = PANICKED.with(|seen| {
            seen.borrow_mut()
                .insert((cause.to_owned(), message.clone()))
        });
        if first {
            tracing::error!(%cause, %message, "a turn panicked");
        }
        engine.recover();
        format!("panicked: {message}")
    })
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|message| (*message).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_default()
}

/// Runs `f` on the engine. Called from inside a turn, it runs when that
/// turn ends.
pub fn enter(f: impl FnOnce(&mut Engine) + 'static) {
    ENGINE.with(|cell| match cell.try_borrow_mut() {
        Ok(mut guard) => {
            let Some(engine) = guard.as_mut() else {
                return;
            };
            let _ = guarded(engine, f);
        }
        Err(_) => DEFERRED.with(|deferred| deferred.borrow_mut().push(Box::new(f))),
    });
}

/// Runs `f` on the engine and answers with what it returns; an error when a
/// turn is already running, which a socket request never meets.
pub fn ask<R>(f: impl FnOnce(&mut Engine) -> Result<R, String>) -> Result<R, String> {
    ENGINE.with(|cell| {
        let mut guard = cell.try_borrow_mut().map_err(|_| "busy".to_owned())?;
        let engine = guard.as_mut().ok_or("not started")?;
        guarded(engine, f)?
    })
}

pub fn color(rgba: Rgba) -> Color {
    let [r, g, b, a] = rgba
        .0
        .map(|channel| (channel.clamp(0.0, 1.0) * 255.0).round() as u8);
    Color { r, g, b, a }
}

pub fn look_of(theme: &proto::Theme) -> Look {
    let chrome = &theme.chrome;
    let resolve = |text: &str| Rgba::resolve(text, &theme.colors).unwrap_or(Rgba::BLACK);
    let shade = |text: &str| BoxShadow {
        spread: 0.0,
        ..shadow(
            chrome.shadow_offset[0] as f64,
            chrome.shadow_offset[1] as f64,
            chrome.shadow_range as f64 * 2.0,
            color(resolve(text)),
        )
    };
    let edge = &chrome.edge;
    let stroke = edge.width.max(0.0);
    let lit = edge.highlight.max(0.0);
    let motion = &chrome.motion;
    let clock = |family: proto::Family| {
        let ms = if motion.enabled { family.ms } else { 0.0 };
        (ms, family.curve)
    };
    // Over any window's picture, where the card's translucency would not read.
    let [r, g, b, _] = resolve(&edge.fill).0;
    let fill = Rgba([r, g, b, 1.0]);
    let ink = resolve("foreground");
    Look {
        active: color(resolve(&edge.active_color)),
        inactive: color(resolve(&edge.color)),
        stroke,
        lit: (lit > 0.0).then(|| {
            (
                lit,
                color(resolve(&edge.highlight_color)),
                edge.highlight_fade,
            )
        }),
        border: stroke + lit,
        rounding: chrome.rounding.max(0) as f64,
        shadow: chrome.shadow.then(|| {
            (
                shade(&chrome.shadow_color),
                shade(&chrome.shadow_inactive_color),
            )
        }),
        tab: TabLook {
            fill: color(fill),
            hover: color(fill.mix(&ink, TAB_WASH)),
            line: color(resolve(&edge.color)),
            ink: color(ink),
            fade: clock(motion.families.effects_fast),
        },
        tint: clock(motion.families.effects_slow),
    }
}

/// What a window shows: the content its rule gives it, else the one its
/// client declares, else a game for a Wine or gamescope app id.
fn content_of(win: &Win) -> String {
    if let Some(ruled) = &win.effect.content {
        return ruled.clone();
    }
    match win.handle.content_type().get_untracked() {
        Some(WindowContentType::Photo) => "photo",
        Some(WindowContentType::Video) => "video",
        Some(WindowContentType::Game) => "game",
        None if rules::game_app_id(&win.handle.app_id().get_untracked().unwrap_or_default()) => "game",
        None => "",
    }
    .to_owned()
}

fn z_of(layer: Layer, order: usize) -> i32 {
    let rank = match layer {
        Layer::Behind => 0,
        Layer::Tile => 1,
        Layer::Maximized => 2,
        Layer::Zen => 3,
        Layer::Float => 4,
        Layer::Pinned => 5,
        Layer::Fullscreen => 6,
        Layer::Overlay => 7,
        Layer::Pip => 8,
    };
    rank * 100_000 + order.min(99_999) as i32
}

impl Engine {
    /// After the model changed: everything that follows from it.
    pub fn commit(&mut self) {
        // Whatever path moved the focus: a closed window, a workspace, the
        // keyboard handed back.
        self.model.clear_urgent();
        // Before the new size is written, so the state change can ride
        // with it.
        for id in self.model.take_unfullscreen() {
            if let Some(win) = self.windows.get(&id) {
                win.handle.unfullscreen();
            }
        }
        self.scene.sync(&self.model);
        self.overview
            .progress
            .set_outputs(self.model.outputs.iter().map(|o| o.geo.name.as_str()));
        self.sync_content();
        self.focus();
        self.present();
        self.kick();
        self.publish();
        self.publish_workspaces();
    }

    /// After a turn that panicked part way: the model keeps what the turn
    /// changed of it, less the windows the compositor no longer has, and
    /// the scene and every window are written from it again. A scene the
    /// commit cannot get through is built anew, at rest.
    fn recover(&mut self) {
        let gone: Vec<String> = self
            .model
            .windows
            .iter()
            .filter(|w| !self.windows.contains_key(&w.id))
            .map(|w| w.id.clone())
            .collect();
        for id in gone {
            self.model.close(&id);
        }
        if catch_unwind(AssertUnwindSafe(|| self.commit())).is_ok() {
            return;
        }
        self.scene = Scene::new(&self.theme.chrome.motion);
        let rebuilt = catch_unwind(AssertUnwindSafe(|| {
            self.scene.sync(&self.model);
            self.scene.finish();
            self.commit();
        }));
        if let Err(payload) = rebuilt {
            let message = panic_message(payload.as_ref());
            tracing::error!(%message, "the engine could not be written again after a panic");
        }
    }

    /// Takes each window's content into the model, which the state and
    /// the outputs' VRR and pacing read.
    pub fn sync_content(&mut self) {
        let mut changed = false;
        for (id, win) in &self.windows {
            changed |= self.model.set_content(id, &content_of(win));
        }
        crate::session::set_fullscreen(self.fullscreen());
        if changed {
            self.publish();
        }
    }

    /// By output, the content of its fullscreen window.
    fn fullscreen(&self) -> BTreeMap<String, String> {
        self.model
            .outputs
            .iter()
            .filter_map(|output| {
                let content = self.model.fullscreen_content(&output.geo.name)?;
                Some((output.geo.name.clone(), content.to_owned()))
            })
            .collect()
    }

    /// Gives the keyboard to the window the model has focused. Not while
    /// data is dragged: a client that gains the keyboard is sent the
    /// selection, and foot drops the drag's offer for it, so the keyboard
    /// follows once the drag has ended.
    pub fn focus(&mut self) {
        let want = self.model.focused_window().cloned();
        if want == self.asked_focus || self.hold.data_drag {
            return;
        }
        let had = std::mem::replace(&mut self.asked_focus, want.clone());
        if let Some(win) = had.as_ref().and_then(|id| self.windows.get_mut(id)) {
            win.unfocused_at = Some(Instant::now());
        }
        if let Some(win) = want.as_ref().and_then(|id| self.windows.get_mut(id))
            && std::mem::take(&mut win.left_fullscreen)
        {
            win.handle.fullscreen();
        }
        match want {
            // On request: the model has decided, and the compositor's
            // order of windows nobody has used yet would refuse an older
            // one over a newer.
            Some(id) => {
                if let Some(win) = self.windows.get(&id)
                    && self.meant_for().as_ref() != Some(&id)
                {
                    win.handle.focus_on_request();
                }
            }
            // Nothing in view to type into. The compositor keeps the keyboard
            // on a window as long as it is mapped, in view or not.
            None => {
                let asked = had.and_then(|id| self.windows.get(&id).map(|win| win.handle));
                for window in asked.into_iter().chain(COMPOSITOR.window.focused()) {
                    window.unfocus();
                }
            }
        }
        self.arm_idle_pointer();
        self.settle_focus();
    }

    pub fn opacity_of(&self, id: &str, full: bool) -> f64 {
        if full {
            return 1.0;
        }
        self.windows
            .get(id)
            .and_then(|win| win.effect.opacity)
            .unwrap_or(self.settings.opacity)
    }

    /// Writes this frame of the scene to the windows.
    pub fn present(&mut self) {
        let frame = self.scene.frame();
        let mut told = Vec::new();
        batch(|| {
            for visual in &frame {
                let Some(win) = self.windows.get(&visual.id) else {
                    continue;
                };
                if self.drag.as_ref().is_some_and(|drag| drag.id == visual.id) {
                    continue;
                }
                if let Some(size) = self.write(win, visual) {
                    told.push((visual.id.clone(), size));
                }
            }
        });
        for (id, size) in told {
            if let Some(win) = self.windows.get_mut(&id) {
                win.tell(size);
            }
        }
        self.present_drag();
        crate::trace::frame(self, &frame);
        self.restage(&frame);
    }

    /// The size the client is told, if any.
    fn write(&self, win: &Win, visual: &Visual) -> Option<(f64, f64)> {
        let window = win.handle;
        let big = self.model.big_of(&visual.id);
        // Fullscreen is the window's, whatever is over it: the client is
        // never told a tiled edge, a size of its own or a frame then.
        let full = big == Some(Big::Fullscreen);
        window
            .state(&windows::TILED)
            .set(!full && matches!(visual.layer, Layer::Tile | Layer::Maximized | Layer::Zen));
        // The core's first configure carries the rect's size whatever FORCE
        // says; no size at all is what lets the client pick its own.
        if !win.sized {
            let at = visual.rect;
            window
                .state(&windows::RECT)
                .set(Rect::new(at.x, at.y, 0.0, 0.0));
            window.state(&windows::CLIENT).set(None);
            return None;
        }
        // A picture's client is told its size and not held to it: one that
        // draws another has a video of another shape.
        let pip = visual.layer == Layer::Pip;
        let float = matches!(visual.layer, Layer::Float | Layer::Pinned);
        window
            .state(&windows::FORCE)
            .set(!pip && (!float || win.effect.size.is_some() || big.is_some()));
        let grow = if full { 0.0 } else { self.frame_of(&visual.id) };
        let (w, h) = visual.size;
        window
            .state(&windows::CLIENT)
            .set(Some((w.round() as i32, h.round() as i32)));
        // Under the overview the scene's box goes through its lens.
        // A picture in picture is the output's and not a workspace's: the
        // overview leaves it where it is, over the panels.
        let lens = self
            .lens(&visual.output)
            .filter(|_| !matches!(visual.layer, Layer::Overlay | Layer::Pip));
        let tab = pip.then(|| self.pip_tab(&visual.id, visual.rect)).flatten();
        // The compositor draws no popup of a transformed window.
        let rect = match tab {
            Some(_) => visual.rect,
            None => self.stretched(visual),
        };
        let drawn = match lens {
            Some((lens, area)) => lens
                .map(rect.translate(-area.x, -area.y), visual.lane)
                .translate(area.x, area.y),
            None => rect,
        };
        let (sx, sy) = (drawn.w / w.max(1.0), drawn.h / h.max(1.0));
        let (vx, vy) = self.settings.motion.streak(visual.flow.velocity());
        let zoom = drawn.w / rect.w.max(1.0);
        window.state(&windows::SMEAR).set([vx * zoom, vy * zoom]);
        let (mut x, mut y) = (drawn.x - grow * sx, drawn.y - grow * sy);
        if visual.settled && lens.is_none() {
            (x, y) = (x.round(), y.round());
        }
        window.state(&windows::RECT).set(Rect::new(
            x,
            y,
            (w + 2.0 * grow).round(),
            (h + 2.0 * grow).round(),
        ));
        self.write_tab(window, visual, tab, x, x + (w + 2.0 * grow).round());
        window.state(&windows::XFORM).set(ManagedTransform {
            origin_x: 0.0,
            origin_y: 0.0,
            translate_x: 0.0,
            translate_y: 0.0,
            scale_x: sx,
            scale_y: sy,
        });
        window.state(&windows::FULL).set(full);
        // A held window is not shown, but stays drawn so its new buffer is
        // taken in.
        let held = win.held.is_some();
        window.state(&windows::OPACITY).set(if held {
            0.0
        } else {
            visual.opacity * self.opacity_of(&visual.id, full)
        });
        window
            .state(&windows::Z)
            .set(z_of(visual.layer, visual.order));
        // A picture shows on the output it is leaving and the one it is
        // coming to at once. One with its tab out is off every output, which
        // would leave the tab no scale of its own.
        // A Wayland float across a seam enters the output past it too, so it
        // is drawn there and paced by the faster of the two. A tile parked
        // past its edge on the tape enters only its own, and so does an X11
        // float: xwayland-satellite moves an X window to each output it
        // enters.
        let outputs = (!pip || tab.is_some()).then(|| {
            let mut outputs = vec![visual.output.clone()];
            if float && lens.is_none() && window.x11().get_untracked().is_none() {
                outputs.extend(
                    self.model
                        .outputs
                        .iter()
                        .filter(|o| o.geo.name != visual.output && o.geo.rect.intersects(&drawn))
                        .map(|o| o.geo.name.clone()),
                );
            }
            outputs
        });
        window.state(&windows::OUTPUTS).set(outputs);
        window.state(&windows::PIP).set(pip);
        // The overview shows the workspaces the output is not on as well.
        let shown = match lens {
            Some((_, area)) => visual.opacity > 0.0 && drawn.intersects(&area),
            None => visual.visible,
        };
        window.state(&windows::IDLE).set(!shown);
        let overview = self.overview.progress.on(&visual.output) > 0.0;
        window
            .state(&windows::LIVE)
            .set(visual.visible && !overview && !held);
        Some((w.round(), h.round()))
    }

    /// A picture's tab, from the sides of its frame.
    fn write_tab(&self, window: Window, visual: &Visual, tab: Option<Tab>, left: f64, right: f64) {
        let overview = self.overview.progress.on(&visual.output).clamp(0.0, 1.0);
        let anchor = tab.map(|tab| TabAnchor {
            side: tab.side,
            overhang: if tab.attached {
                self.signals.look.get_untracked().rounding + 2.0
            } else {
                0.0
            },
        });
        window.state(&windows::TAB).set(anchor);
        let (Some(tab), Some(anchor)) = (tab, anchor) else {
            return;
        };
        window.state(&windows::TAB_OFFSET).set(match tab.side {
            Side::Left => tab.rect.x - anchor.overhang - right,
            Side::Right => left - tab.rect.right() - anchor.overhang,
        });
        window
            .state(&windows::TAB_SHOWN)
            .set(tab.shown * (1.0 - overview));
    }

    /// How far a window's frame reaches out of its client: nothing for one
    /// drawn bare.
    pub(crate) fn frame_of(&self, id: &str) -> f64 {
        let framed = self
            .windows
            .get(id)
            .is_none_or(|win| win.handle.state(&windows::FRAMED).get_untracked());
        if framed {
            self.signals.look.get_untracked().border
        } else {
            0.0
        }
    }

    /// The scene's box with the stretch of its motion on it. What moves a
    /// whole tape or stack stretches it about the middle of the output, so
    /// its windows keep their gaps; a window's own way stretches it about
    /// its own middle.
    pub(crate) fn stretched(&self, visual: &Visual) -> formalwm_core::geom::Rect {
        let motion = self.settings.motion;
        let (ox, oy) = motion.stretch(visual.flow.own);
        let (gx, gy) = motion.stretch(visual.flow.group);
        let rect = visual.rect;
        let own = rect.scaled_about((rect.x + rect.w / 2.0, rect.y + rect.h / 2.0), ox, oy);
        match self.model.output(&visual.output) {
            Some(output) => {
                let area = output.geo.rect;
                own.scaled_about((area.x + area.w / 2.0, area.y + area.h / 2.0), gx, gy)
            }
            None => own,
        }
    }

    fn restage(&mut self, frame: &[Visual]) {
        let stage = stage::build(self, frame);
        self.signals.stage.set(stage);
    }

    pub fn animating(&self) -> bool {
        self.scene.animating() || !self.overview.resting()
    }

    /// Starts the frame clock when something has a way to go.
    pub fn kick(&mut self) {
        if self.driver.is_some() || !self.animating() {
            return;
        }
        self.clocks.reset();
        self.driver = Some(create_poll_for_each_output(1.0, |handle, output| {
            let now = handle.now_ms();
            let output = output.to_owned();
            enter(move |engine| engine.tick(&output, now));
        }));
    }

    /// `output`'s frame at `now`: what it draws steps on its own clock.
    fn tick(&mut self, output: &str, now: f64) {
        let Some(dt) = self.clocks.advance(output, now) else {
            return;
        };
        self.scene.step_on(output, dt);
        self.overview.step(output, dt, &self.theme.chrome.motion);
        self.present();
        if !self.animating()
            && let Some(driver) = self.driver.take()
        {
            driver.cancel();
        }
    }

    /// The model's id for an id the socket was given.
    pub fn resolve(&self, public: &str) -> Result<String, String> {
        self.windows
            .iter()
            .find(|(id, win)| {
                win.handle.foreign_toplevel_id().get_untracked().as_deref() == Some(public)
                    || id.as_str() == public
            })
            .map(|(id, _)| id.clone())
            .ok_or_else(|| format!("no such window: {public}"))
    }

    /// The id the socket shows for a window: its foreign-toplevel one.
    pub fn public(&self, id: &str) -> String {
        self.windows
            .get(id)
            .and_then(|win| win.handle.foreign_toplevel_id().get_untracked())
            .unwrap_or_else(|| id.to_owned())
    }
}
