//! Game controllers through fs-pad: the pads connected, found off sysfs
//! again on every change under `/dev/input` while a cell, the panel or
//! manual lights want them; the manual lights held on each, on connect
//! too; and while the controller panel shows, the picked pad's live input
//! on a thread of its own and its rumble and trigger outputs, which reset
//! once the panel lets go.
//!
//! The live readings never pass through the store: the reader keeps the
//! newest in [`live`] for the panel to read as it paints, and publishes a
//! `Wake` only when a pad that sat still for a moment moves again, so a
//! pad at rest costs no frames.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use fs_pad::dualsense::{Output, TriggerEffect};
use fs_pad::lights::{LedState, Leds, Manual};
use fs_pad::output::{self, Outputs};
use fs_pad::{Device, PadState};
use futures_lite::FutureExt;

use crate::runtime::{Ctx, Publisher};
use crate::services::watch::Watch;
use crate::services::wants::{self, Source};
use crate::store;

/// How long after the last visible change the panel keeps drawing frames;
/// a change after a longer quiet wakes it again.
pub const MOVING: Duration = Duration::from_millis(300);
const QUIET: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, PartialEq)]
pub struct Pad {
    pub device: Device,
    /// The LEDs as the kernel last reported them.
    pub leds: LedState,
    pub lightbar: bool,
    pub players: usize,
    pub guide: bool,
}

/// What the shown pad takes from the open panel, once its nodes are open.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Caps {
    pub rumble: bool,
    /// An Xbox pad over Bluetooth: four motors through hidraw.
    pub xbox_hid: bool,
    /// A DualSense whose hidraw takes trigger effects and the mute LED.
    pub dualsense_hid: bool,
}

#[derive(Debug)]
pub struct State {
    pub pads: Vec<Pad>,
    /// The pad the panel shows, once one was picked.
    pub selected: Option<String>,
    /// Why the last write to a pad's lights failed.
    pub lights_error: Option<String>,
    /// Why the shown pad's input could not be read, while the panel shows.
    pub input_error: Option<String>,
    /// Bumped when live input moves again after a quiet spell.
    pub wake: u64,
    /// While the panel shows.
    pub caps: Option<Caps>,
    /// Left grip, right grip, left trigger, right trigger, each 0..1, as
    /// last sent; zero again once the panel lets go.
    pub rumble: [f32; 4],
    /// The left and right adaptive trigger effects, as last sent.
    pub triggers: [TriggerEffect; 2],
}

impl Default for State {
    fn default() -> Self {
        Self { pads: Vec::new(), selected: None, lights_error: None, input_error: None, wake: 0, caps: None, rumble: [0.0; 4], triggers: [TriggerEffect::Off; 2] }
    }
}

impl State {
    pub fn active(&self) -> Option<&Pad> {
        self.selected.as_ref().and_then(|id| self.pads.iter().find(|p| p.device.id == *id)).or(self.pads.first())
    }

    pub fn apply(&mut self, diff: Diff) -> bool {
        match diff {
            Diff::Pads(pads) => set(&mut self.pads, pads),
            Diff::Select(id) => set(&mut self.selected, Some(id)),
            Diff::LightsError(e) => set(&mut self.lights_error, e),
            Diff::InputError(e) => set(&mut self.input_error, e),
            Diff::Caps(c) => set(&mut self.caps, c),
            Diff::Outputs(rumble, triggers) => set(&mut self.rumble, rumble) | set(&mut self.triggers, triggers),
            Diff::Wake => {
                self.wake = self.wake.wrapping_add(1);
                true
            }
        }
    }
}

fn set<T: PartialEq>(slot: &mut T, v: T) -> bool {
    let changed = *slot != v;
    *slot = v;
    changed
}

pub enum Diff {
    Pads(Vec<Pad>),
    Select(String),
    LightsError(Option<String>),
    Caps(Option<Caps>),
    InputError(Option<String>),
    Outputs([f32; 4], [TriggerEffect; 2]),
    Wake,
}

/// The newest readings of the pad the panel shows.
pub struct Live {
    pub id: String,
    pub state: PadState,
    pub changed: Instant,
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);

/// The pad `id`'s newest readings while its reader runs, and whether they
/// moved visibly within [`MOVING`].
pub fn live(id: &str) -> Option<(PadState, bool)> {
    let live = LIVE.lock().ok()?;
    let l = live.as_ref().filter(|l| l.id == id)?;
    Some((l.state.clone(), l.changed.elapsed() < MOVING))
}

pub enum Cmd {
    Select(String),
    /// Levels the model on the next motion report.
    Recenter,
    /// Left grip, right grip, left trigger, right trigger, each 0..1.
    Rumble([f32; 4]),
    Triggers(TriggerEffect, TriggerEffect),
    /// state.json's record, sent on every state change.
    Lights(Option<Manual>),
}

static CMDS: LazyLock<(Sender<Cmd>, Receiver<Cmd>)> = LazyLock::new(async_channel::unbounded);

/// Callable from any thread.
pub fn send(cmd: Cmd) {
    let _ = CMDS.0.try_send(cmd);
}

pub fn start(ctx: &Ctx) {
    ctx.spawn(run(ctx.clone()));
}

/// The input thread of the pad the panel shows; dropping it stops it
/// within a poll.
struct Reader {
    id: String,
    stop: Arc<AtomicBool>,
    recenter: Arc<AtomicBool>,
}

impl Reader {
    fn spawn(device: Device, publisher: Publisher) -> Reader {
        let stop = Arc::new(AtomicBool::new(false));
        let recenter = Arc::new(AtomicBool::new(false));
        let (s, r, id) = (stop.clone(), recenter.clone(), device.id.clone());
        let spawned = std::thread::Builder::new().name("fs-pad".into()).spawn(move || {
            let mut last: Option<Instant> = None;
            let read = fs_pad::live::run(&device, &s, &r, |state, visible| {
                let Ok(mut live) = LIVE.lock() else { return };
                // A reader told to stop never writes past its successor.
                if s.load(Ordering::Relaxed) {
                    return;
                }
                let now = Instant::now();
                let changed = match (visible, last) {
                    (true, _) | (false, None) => now,
                    (false, Some(at)) => at,
                };
                if visible && last.is_none_or(|at| now.duration_since(at) >= QUIET) {
                    publisher.publish(store::Diff::Controller(Diff::Wake));
                }
                last = Some(changed);
                *live = Some(Live { id: device.id.clone(), state: state.clone(), changed });
            });
            if let Err(e) = read
                && !s.load(Ordering::Relaxed)
            {
                publisher.publish(store::Diff::Controller(Diff::InputError(Some(e.to_string()))));
            }
        });
        if let Err(e) = spawned {
            eprintln!("controller: input thread: {e}");
        }
        Reader { id, stop, recenter }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let Ok(mut live) = LIVE.lock() else { return };
        self.stop.store(true, Ordering::Relaxed);
        *live = None;
    }
}

fn pad(device: Device) -> Pad {
    let leds = Leds::of(&device);
    Pad { leds: leds.read(), lightbar: leds.has_lightbar(), players: leds.player_count(), guide: leds.has_guide(), device }
}

fn scan() -> Vec<Pad> {
    fs_pad::discover::scan().into_iter().map(pad).collect()
}

/// Writes `m` to each of `devices`; the first failure's reason.
fn apply_lights(devices: &[Device], m: &Manual) -> Option<String> {
    let mut error = None;
    for d in devices {
        let r = Leds::of(d).apply(m).and_then(|()| output::mic(d, m.mic));
        if let Err(e) = r {
            eprintln!("controller: lights on {}: {e}", d.name);
            error.get_or_insert_with(|| e.to_string());
        }
    }
    error
}

enum Ev {
    Cmd(Cmd),
    Wanted(bool),
    Input(bool),
    Changed,
    Closed,
}

struct Machine {
    ctx: Ctx,
    pads: Vec<Pad>,
    selected: Option<String>,
    wanted: bool,
    input: bool,
    lights: Option<Manual>,
    watch: Option<Watch>,
    reader: Option<Reader>,
    outputs: Option<(String, Outputs)>,
    rumble: [f32; 4],
    triggers: [TriggerEffect; 2],
}

impl Machine {
    fn publish(&self, diff: Diff) {
        self.ctx.publish(store::Diff::Controller(diff));
    }

    fn manual(&self) -> Option<&Manual> {
        self.lights.as_ref().filter(|m| m.manual)
    }

    fn discovering(&self) -> bool {
        self.wanted || self.input || self.manual().is_some()
    }

    fn active(&self) -> Option<&Device> {
        let picked = self.selected.as_ref().and_then(|id| self.pads.iter().find(|p| p.device.id == *id));
        picked.or(self.pads.first()).map(|p| &p.device)
    }

    async fn rescan(&mut self) {
        if !self.discovering() {
            self.watch = None;
            if !self.pads.is_empty() {
                self.pads.clear();
                self.publish(Diff::Pads(Vec::new()));
            }
            self.follow();
            return;
        }
        if self.watch.is_none() {
            self.watch = Watch::dirs(vec![PathBuf::from("/dev/input")]).map_err(|e| eprintln!("controller: watch /dev/input: {e}")).ok();
        }
        let Some(mut pads) = self.ctx.pool().run(scan).await else { return };
        // A pad that just arrived takes the manual lights.
        if let Some(m) = self.manual().cloned() {
            let fresh: Vec<Device> = pads.iter().filter(|p| !self.pads.iter().any(|q| q.device.id == p.device.id)).map(|p| p.device.clone()).collect();
            if !fresh.is_empty() {
                let ids: Vec<String> = fresh.iter().map(|d| d.id.clone()).collect();
                let error = self.ctx.pool().run(move || apply_lights(&fresh, &m)).await.flatten();
                self.publish(Diff::LightsError(error));
                for p in pads.iter_mut().filter(|p| ids.contains(&p.device.id)) {
                    p.leds = Leds::of(&p.device).read();
                }
            }
        }
        if pads != self.pads {
            self.pads = pads.clone();
            self.publish(Diff::Pads(pads));
        }
        self.follow();
    }

    /// The reader and the outputs on the pad the panel shows, none while it
    /// is shut.
    fn follow(&mut self) {
        let target = self.input.then(|| self.active().cloned()).flatten();
        let keep = |id: &str| target.as_ref().is_some_and(|d| d.id == id);
        if self.reader.as_ref().is_some_and(|r| !keep(&r.id)) {
            self.reader = None;
            self.publish(Diff::InputError(None));
        }
        if self.outputs.as_ref().is_some_and(|(id, _)| !keep(id)) {
            // Dropping the handle stops what it started on the pad.
            self.outputs = None;
            self.rumble = [0.0; 4];
            self.triggers = [TriggerEffect::Off; 2];
            self.publish(Diff::Caps(None));
            self.publish(Diff::Outputs(self.rumble, self.triggers));
        }
        let Some(device) = target else { return };
        if self.reader.is_none() {
            self.reader = Some(Reader::spawn(device.clone(), self.ctx.publisher().clone()));
        }
        if self.outputs.is_none() {
            let o = Outputs::open(&device);
            self.publish(Diff::Caps(Some(Caps { rumble: o.can_rumble(), xbox_hid: o.xbox_hid(), dualsense_hid: o.dualsense_hid() })));
            self.outputs = Some((device.id.clone(), o));
        }
    }

    async fn lights(&mut self, record: Option<Manual>) {
        if record == self.lights {
            return;
        }
        let was = self.discovering();
        self.lights = record;
        if self.discovering() != was {
            self.rescan().await;
        }
        let Some(m) = self.manual().cloned() else { return };
        let devices: Vec<Device> = self.pads.iter().map(|p| p.device.clone()).collect();
        let error = self.ctx.pool().run(move || apply_lights(&devices, &m)).await.flatten();
        self.publish(Diff::LightsError(error));
        let mut pads = self.pads.clone();
        for p in &mut pads {
            p.leds = Leds::of(&p.device).read();
        }
        if pads != self.pads {
            self.pads = pads.clone();
            self.publish(Diff::Pads(pads));
        }
    }

    async fn command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Select(id) => {
                self.selected = Some(id.clone());
                self.publish(Diff::Select(id));
                self.follow();
            }
            Cmd::Recenter => {
                if let Some(r) = &self.reader {
                    r.recenter.store(true, Ordering::Relaxed);
                }
            }
            Cmd::Rumble(motors) => {
                let Some((_, o)) = &mut self.outputs else { return };
                if let Err(e) = o.rumble(motors) {
                    eprintln!("controller: rumble: {e}");
                }
                self.rumble = motors;
                self.publish(Diff::Outputs(self.rumble, self.triggers));
            }
            Cmd::Triggers(left, right) => {
                let Some((_, o)) = &mut self.outputs else { return };
                if let Err(e) = o.dualsense(Output::Triggers { left, right }) {
                    eprintln!("controller: triggers: {e}");
                }
                self.triggers = [left, right];
                self.publish(Diff::Outputs(self.rumble, self.triggers));
            }
            Cmd::Lights(record) => self.lights(record).await,
        }
    }
}

async fn run(ctx: Ctx) {
    let wanted = wants::watch(Source::Controller);
    let input = wants::watch(Source::ControllerInput);
    let cmds = CMDS.1.clone();
    let mut m = Machine { ctx, pads: Vec::new(), selected: None, wanted: false, input: false, lights: None, watch: None, reader: None, outputs: None, rumble: [0.0; 4], triggers: [TriggerEffect::Off; 2] };
    loop {
        let watching = m.watch.as_mut();
        let ev = async { cmds.recv().await.map_or(Ev::Closed, Ev::Cmd) }
            .or(async { wanted.recv().await.map_or(Ev::Closed, Ev::Wanted) })
            .or(async { input.recv().await.map_or(Ev::Closed, Ev::Input) })
            .or(async {
                match watching {
                    Some(w) => {
                        w.changed().await;
                        Ev::Changed
                    }
                    None => std::future::pending().await,
                }
            })
            .await;
        match ev {
            Ev::Cmd(cmd) => m.command(cmd).await,
            Ev::Wanted(on) => {
                m.wanted = on;
                m.rescan().await;
            }
            Ev::Input(on) => {
                m.input = on;
                m.rescan().await;
            }
            Ev::Changed => m.rescan().await,
            Ev::Closed => return,
        }
    }
}
