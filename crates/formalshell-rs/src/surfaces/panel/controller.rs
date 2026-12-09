//! The controller panel, padscope's inspector in the shell: the pad drawn
//! in 3D as it moves, every stick, trigger, button and finger as it
//! reads, its lights, its rumble motors and a DualSense's adaptive
//! triggers. With more than one pad connected a choice of them heads it.
//!
//! The live readings come off the service's reader as the body is built
//! (`controller::live`), and the panel asks for frames only while they
//! move (`wake`). Lights on Auto write nothing and show what the kernel
//! last set; Manual holds the panel's lights on every pad, kept in
//! state.json. Rumble and trigger effects last while the panel shows.

mod model;
mod plots;
mod raster;
mod render;
mod view;

use std::f64::consts::{PI, TAU};
use std::time::{Duration, Instant};

use fs_pad::dualsense::{MicLed, TriggerEffect};
use fs_pad::lights::{Edit, Manual};
use fs_pad::{Control, Kind, PadState};
use fs_theme::color::Rgba;
use fs_theme::palette::ColorRole;

use super::{Effect, Nav, Panel, View};
use crate::motion::{Animated, Kind as Clock};
use crate::services::devices::controller::{self, Cmd, Pad};
use crate::services::state::{self, Field};
use crate::services::wants::Source;
use crate::store::{self, Topic};
use crate::surfaces::bar::cells::controller::level;
use crate::ui::el::Opt;
use crate::ui::{El, Event, On, Variant, What, w};
use plots::{Stick, Touchpad};
use render::Camera;
use view::View3d;

pub use view::last_draw;

/// A press, by what it changes.
#[derive(Clone, Copy, PartialEq)]
enum Press {
    Pick,
    View,
    Level,
    Mode,
    Swatch(usize),
    Brightness,
    Players,
    Mic,
    Guide,
    Rumble(usize),
    Stop,
    Menu(usize),
    Effect(usize, usize),
    Param(usize, usize),
}

impl crate::ui::on::HitId for Press {}

impl std::fmt::Display for Press {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Press::Pick => f.write_str("pick"),
            Press::View => f.write_str("view"),
            Press::Level => f.write_str("level"),
            Press::Mode => f.write_str("lights"),
            Press::Swatch(i) => write!(f, "swatch:{i}"),
            Press::Brightness => f.write_str("brightness"),
            Press::Players => f.write_str("players"),
            Press::Mic => f.write_str("mic"),
            Press::Guide => f.write_str("guide"),
            Press::Rumble(i) => write!(f, "rumble:{i}"),
            Press::Stop => f.write_str("stop"),
            Press::Menu(i) => write!(f, "menu:{i}"),
            Press::Effect(i, k) => write!(f, "effect:{i}:{k}"),
            Press::Param(i, k) => write!(f, "param:{i}:{k}"),
        }
    }
}

/// Two clicks on the model this close reset the camera.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// The camera's way back in spatial clocks: it can cross half a turn, where
/// a card's own travel is a few hundred pixels.
const RESET_CLOCKS: f64 = 2.0;

/// The lightbar's fixed choices after the wallpaper's own colour.
const SWATCHES: [[u8; 3]; 7] = [[0, 90, 255], [255, 30, 40], [0, 200, 80], [150, 60, 255], [255, 120, 0], [255, 60, 160], [255, 255, 255]];

const MOTORS: [&str; 4] = ["Left grip", "Right grip", "Left trigger", "Right trigger"];

/// What each adaptive trigger reports running, by the status nibble.
const REPORTED: [&str; 4] = ["none", "feedback", "weapon", "vibration"];

/// The camera, on its way back to its default after a double click.
struct Orbit {
    yaw: Animated,
    pitch: Animated,
}

impl Default for Orbit {
    fn default() -> Self {
        let rest = Camera::default();
        Self { yaw: Animated::new(rest.yaw.into(), Clock::Spatial.curve()), pitch: Animated::new(rest.pitch.into(), Clock::Spatial.curve()) }
    }
}

impl Orbit {
    fn at(&self, now: Instant) -> Camera {
        Camera { yaw: self.yaw.value(now) as f32, pitch: self.pitch.value(now) as f32 }
    }

    fn jump(&mut self, to: Camera) {
        // Kept within a turn, so the way back is never the long way round.
        let yaw = (f64::from(to.yaw) + PI).rem_euclid(TAU) - PI;
        self.yaw.jump(yaw);
        self.pitch.jump(to.pitch.into());
    }

    fn reset(&mut self, now: Instant, ms: f64) {
        let rest = Camera::default();
        self.yaw.set(now, rest.yaw.into(), ms);
        self.pitch.set(now, rest.pitch.into(), ms);
    }

    fn running(&self, now: Instant) -> bool {
        self.yaw.running(now) || self.pitch.running(now)
    }
}

#[derive(Default)]
pub struct Controller {
    orbit: Orbit,
    last_click: Option<Instant>,
    /// The trigger whose effect dropdown is open.
    menu: Option<usize>,
}

/// A DualSense at rest under the default camera, for the dev sheet: the
/// model with no pad behind it.
pub fn sample(v: &View) -> El {
    El::custom(View3d {
        kind: Kind::DualSense,
        state: PadState::default(),
        lightbar: None,
        camera: Camera::default(),
        height: v.theme.space.control_height * 5.0,
        raster: v.raster,
        on: "noop".into(),
    })
}

impl Controller {
    /// The camera put `yaw` degrees round the pad and `pitch` above it.
    pub fn orbit(&mut self, yaw: f64, pitch: f64) {
        self.orbit.jump(Camera { yaw: (yaw as f32).to_radians(), pitch: (pitch as f32).to_radians().clamp(Camera::PITCH.0, Camera::PITCH.1) });
    }
}

fn manual(store: &store::Store) -> Manual {
    store.state.data.controller_lights.clone().unwrap_or_default()
}

fn save(edit: Edit) {
    state::set(vec![Field::ControllerLight(edit)]);
}

fn rgb(c: [u8; 3]) -> Rgba {
    Rgba { r: c[0] as f32 / 255.0, g: c[1] as f32 / 255.0, b: c[2] as f32 / 255.0, a: 1.0 }
}

fn byte(c: f32) -> u8 {
    (c.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// The wallpaper's colour, the lightbar's first choice.
fn accent(v: &View) -> [u8; 3] {
    let c = v.theme.colors.get(ColorRole::Primary);
    [byte(c.r), byte(c.g), byte(c.b)]
}

fn swatches(v: &View) -> Vec<[u8; 3]> {
    std::iter::once(accent(v)).chain(SWATCHES).collect()
}

fn percent(f: f32) -> String {
    format!("{}%", (f * 100.0).round())
}

fn signed(v: f32) -> String {
    format!("{v:+.2}")
}

fn pad_name(p: &Pad) -> String {
    p.device.name.clone()
}

/// The pad choice: one option a pad, the shown one picked.
fn pads_group(store: &store::Store) -> El {
    let c = &store.controller;
    let active = c.active().map(|p| p.device.id.clone());
    let options = c.pads.iter().map(|p| Opt::new(pad_name(p)).icon("gamepad-2")).collect();
    let index = c.pads.iter().position(|p| Some(&p.device.id) == active.as_ref()).unwrap_or(usize::MAX);
    w::group(options, index, true).wrap().stop(Press::Pick).on(Press::Pick)
}

fn hero(v: &View, pad: &Pad) -> El {
    let s = &v.theme.space;
    let d = &pad.device;
    let battery = level(v.store).map_or(String::new(), |l| format!("{}%", l.as_percent()));
    w::hero(
        s,
        w::Hero {
            glyph: "gamepad-2".into(),
            title: d.name.clone(),
            meta: format!("{} · {}", d.kind.family(), d.bus.label()),
            readout: battery,
            trailing: None,
            rail: None,
            rail_on: None,
        },
    )
}

fn vector(name: &str, v: [f32; 3], unit: &str, digits: usize) -> El {
    let values = v.iter().map(|c| w::value(format!("{c:+.digits$}"))).collect::<Vec<_>>();
    let mut parts = vec![w::label(name).fill()];
    parts.extend(values.into_iter().map(|e| e.width(crate::ui::Size::Px(64.0))));
    parts.push(w::caption(unit.to_owned()).width(crate::ui::Size::Px(32.0)));
    w::row(8.0, parts).fill()
}

fn inputs(v: &View, pad: &Pad, s: &PadState) -> El {
    let sp = &v.theme.space;
    let kind = pad.device.kind;
    let ds = kind.is_dualsense();
    let plot = sp.control_height * 2.5;
    let stick = |i: usize, click: Control, name: &str| {
        let caption = format!("{name}  {} {}", signed(s.sticks[i][0]), signed(s.sticks[i][1]));
        w::column(sp.xxs, vec![El::custom(Stick { at: s.sticks[i], pressed: s.is(click), size: plot }).centred(), w::caption(caption).centred()])
    };
    let mut row = vec![w::spacer(), stick(0, Control::L3, "Left"), w::spacer(), stick(1, Control::R3, "Right"), w::spacer()];
    if ds && pad.device.touchpad.is_some() {
        let fingers = s.touches.iter().flatten().count();
        let caption = match fingers {
            0 => "Touchpad".to_owned(),
            1 => "Touchpad  1 finger".to_owned(),
            n => format!("Touchpad  {n} fingers"),
        };
        row.push(w::column(sp.xxs, vec![El::custom(Touchpad { touches: s.touches, pressed: s.is(Control::Touchpad), height: plot }).centred(), w::caption(caption).centred()]));
        row.push(w::spacer());
    }
    let trigger = |i: usize| {
        let name = Control::L2.label(kind);
        let name = if i == 0 { name } else { Control::R2.label(kind) };
        w::meter(sp, None, name, vec![w::panel_value(percent(s.triggers[i]))], Some(w::track(s.triggers[i] as f64)))
    };
    let chips = pad.device.controls().into_iter().map(|c| {
        let mut o = Opt::new(c.label(kind));
        o.active = s.is(c);
        o
    });
    let parts = vec![
        w::row(sp.section_gap, row).fill(),
        w::grid(2, sp.section_gap, vec![trigger(0), trigger(1)]),
        w::group(chips.collect(), usize::MAX, false).wrap(),
    ];
    w::panel_control(sp, w::panel_heading(sp, "Inputs"), w::column(sp.panel_gap, parts).fill())
}

fn motion(v: &View, s: &PadState) -> El {
    let sp = &v.theme.space;
    let level = w::icon_text_button("crosshair", "Level").variant(Variant::Outline).tip("Take the pose now as flat and facing forward").stop(Press::Level).on(Press::Level);
    let parts = vec![vector("Gyro", s.gyro, "°/s", 0), vector("Accel", s.accel, "g", 2), w::row(0.0, vec![level, w::spacer()]).fill()];
    w::panel_control(sp, w::panel_heading(sp, "Motion"), w::column(sp.panel_gap, parts).fill())
}

impl Controller {
    fn lights(&self, v: &View, pad: &Pad) -> Option<El> {
        let sp = &v.theme.space;
        let mic = pad.device.kind.is_dualsense() && pad.device.hidraw.is_some();
        if !pad.lightbar && pad.players == 0 && !pad.guide && !mic {
            return None;
        }
        let m = manual(v.store);
        let mut parts = vec![w::Part::Loose(w::panel_choice(sp, vec!["Auto".into(), "Manual".into()], m.manual as usize).stop(Press::Mode).on(Press::Mode))];
        if m.manual {
            if pad.lightbar {
                let choices = swatches(v);
                let dots = choices
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        let b = w::dot_button(Some(rgb(*c)), sp.control_height * 0.45).on(Press::Swatch(i)).stop(Press::Swatch(i));
                        let b = if i == 0 { b.tip("Wallpaper colour") } else { b };
                        if *c == m.color { b.variant(Variant::Selected) } else { b }
                    })
                    .collect();
                parts.push(w::Part::Loose(w::panel_control(sp, w::panel_heading(sp, "Lightbar"), w::row(sp.xxs, dots))));
                let track = w::slider(m.brightness as f64 / 255.0).on(Press::Brightness);
                parts.push(w::Part::Row(w::panel_meter(sp, None, "Brightness", vec![w::panel_value(percent(m.brightness as f32 / 255.0))], Some(track)).stop(Press::Brightness)));
            }
            if pad.players > 0 {
                let options = (0..pad.players)
                    .map(|i| {
                        let mut o = Opt::new((i + 1).to_string());
                        o.active = m.players[i];
                        o
                    })
                    .collect();
                parts.push(w::Part::Loose(w::panel_control(sp, w::panel_heading(sp, "Player lights"), w::group(options, usize::MAX, false).stop(Press::Players).on(Press::Players))));
            }
            if mic {
                let labels = MicLed::ALL.iter().map(|l| l.label().to_owned()).collect();
                let at = MicLed::ALL.iter().position(|l| *l == m.mic).unwrap_or(0);
                parts.push(w::Part::Loose(w::panel_control(sp, w::panel_heading(sp, "Mute light"), w::segmented(labels, at).fill().stop(Press::Mic).on(Press::Mic))));
            }
            if pad.guide {
                let track = w::slider(m.guide as f64 / 255.0).on(Press::Guide);
                parts.push(w::Part::Row(w::panel_meter(sp, None, "Guide button", vec![w::panel_value(percent(m.guide as f32 / 255.0))], Some(track)).stop(Press::Guide)));
            }
            parts.push(w::Part::Loose(w::panel_note(sp, "Held on every controller now and whenever one connects.")));
        } else {
            let l = &pad.leds;
            if let Some(c) = l.color {
                let shown = c.map(|v| (v as u32 * l.brightness as u32 / 255) as u8);
                let swatch = w::swatch(rgb(shown), sp.control_height * 0.8, sp.control_height * 0.45, v.theme.radii.sm);
                parts.push(w::Part::Row(w::panel_row_with(sp, None, w::label("Lightbar"), None, vec![w::panel_value(format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])), swatch])));
            }
            let lit: Vec<String> = l.players.iter().enumerate().filter_map(|(i, on)| on.map(|on| (i, on))).filter(|(_, on)| *on).map(|(i, _)| (i + 1).to_string()).collect();
            if l.players.iter().any(Option::is_some) {
                let value = if lit.is_empty() { "None".to_owned() } else { lit.join(" ") };
                parts.push(w::Part::Row(w::panel_row_with(sp, None, w::label("Player lights"), None, vec![w::panel_value(value)])));
            }
            if let Some(g) = l.guide {
                parts.push(w::Part::Row(w::panel_row_with(sp, None, w::label("Guide button"), None, vec![w::panel_value(g.to_string())])));
            }
            parts.push(w::Part::Loose(w::panel_note(sp, "As the kernel last set them; a game writing to the pad itself is not shown.")));
        }
        if let Some(e) = &v.store.controller.lights_error {
            parts.push(w::Part::Loose(w::panel_error(sp, format!("Could not set the lights: {e}"))));
        }
        Some(w::panel_runs(sp, Some(w::panel_heading(sp, "Lights")), parts))
    }

    fn rumble(&self, v: &View, pad: &Pad) -> Option<El> {
        let sp = &v.theme.space;
        let caps = v.store.controller.caps?;
        if !caps.rumble {
            return None;
        }
        let motors = if caps.xbox_hid { 4 } else { 2 };
        let rumble = v.store.controller.rumble;
        let mut parts: Vec<w::Part> = (0..motors)
            .map(|i| {
                let track = w::slider(rumble[i] as f64).on(Press::Rumble(i));
                w::Part::Row(w::panel_meter(sp, None, MOTORS[i], vec![w::panel_value(percent(rumble[i]))], Some(track)).stop(Press::Rumble(i)))
            })
            .collect();
        if pad.device.kind == Kind::Xbox && !caps.xbox_hid {
            parts.push(w::Part::Loose(w::panel_note(sp, "The trigger motors answer over Bluetooth only.")));
        }
        let stop = w::button("Stop").variant(Variant::Outline).stop(Press::Stop).on(Press::Stop);
        parts.push(w::Part::Loose(w::panel_text(sp, w::row(0.0, vec![stop, w::spacer()]).fill())));
        Some(w::panel_runs(sp, Some(w::panel_heading(sp, "Rumble")), parts))
    }

    fn triggers(&self, v: &View, pad: &Pad, s: &PadState) -> Option<El> {
        let sp = &v.theme.space;
        if !pad.device.kind.is_dualsense() {
            return None;
        }
        let heading = w::panel_heading(sp, "Adaptive triggers");
        let writable = v.store.controller.caps.is_some_and(|c| c.dualsense_hid);
        if !writable {
            let why = match &pad.device.hidraw {
                Some(node) => format!("No write access to {}.", node.display()),
                None => "The controller has no hidraw node.".to_owned(),
            };
            return Some(w::column(sp.panel_gap, vec![heading, w::panel_note(sp, why)]));
        }
        let mut parts = Vec::new();
        for (i, effect) in v.store.controller.triggers.iter().enumerate() {
            let name = if i == 0 { "L2" } else { "R2" };
            let reported = s.trigger_effects.map(|e| format!("Pad reports {}", REPORTED.get(e[i] as usize).copied().unwrap_or("?")));
            let open = self.menu == Some(i);
            let mut trigger = w::trigger(sp, "", effect.name(), open).stop(Press::Menu(i)).on(Press::Menu(i));
            if open {
                let list = TriggerEffect::PRESETS.iter().enumerate().map(|(k, p)| {
                    w::menu_item(sp, "", p.name(), p.name() == effect.name(), Vec::new()).stop(Press::Effect(i, k)).on(Press::Effect(i, k))
                });
                trigger = trigger.float(w::column(0.0, list.collect()));
            }
            parts.push(w::Part::Row(w::panel_row_with(sp, None, w::label(name), reported.map(w::caption), vec![trigger])));
            for (k, (label, value, lo, hi)) in effect.params().into_iter().enumerate() {
                let f = if hi > lo { (value - lo) as f64 / (hi - lo) as f64 } else { 0.0 };
                let track = w::slider(f).on(Press::Param(i, k));
                parts.push(w::Part::Row(w::panel_meter(sp, None, label, vec![w::panel_value(value.to_string())], Some(track)).stop(Press::Param(i, k))));
            }
        }
        Some(w::panel_runs(sp, Some(heading), parts))
    }

    fn set_rumble(fx: &Effect, i: usize, value: f32) {
        let mut motors = fx.store.controller.rumble;
        motors[i] = value.clamp(0.0, 1.0);
        controller::send(Cmd::Rumble(motors));
    }

    fn set_effect(fx: &Effect, i: usize, effect: TriggerEffect) {
        let mut both = fx.store.controller.triggers;
        both[i] = effect;
        controller::send(Cmd::Triggers(both[0], both[1]));
    }

    fn set_param(fx: &Effect, i: usize, k: usize, f: impl FnOnce(u8, u8, u8) -> u8) {
        let effect = fx.store.controller.triggers[i];
        let Some(&(_, value, lo, hi)) = effect.params().get(k) else { return };
        Self::set_effect(fx, i, effect.with(k, f(value, lo, hi)));
    }

    fn pick(&mut self, fx: &mut Effect, i: usize) {
        if let Some(p) = fx.store.controller.pads.get(i) {
            controller::send(Cmd::Select(p.device.id.clone()));
        }
    }

    /// Steps or sets one of the panel's values; `f` maps the current
    /// fraction (0..1) to the new one.
    fn slide(&mut self, fx: &Effect, press: Press, f: impl Fn(f64) -> f64) {
        let m = manual(fx.store);
        match press {
            Press::Brightness => save(Edit::Brightness(byte(f(m.brightness as f64 / 255.0) as f32))),
            Press::Guide => save(Edit::Guide(byte(f(m.guide as f64 / 255.0) as f32))),
            Press::Rumble(i) => Self::set_rumble(fx, i, f(fx.store.controller.rumble[i] as f64) as f32),
            Press::Param(i, k) => Self::set_param(fx, i, k, |value, lo, hi| {
                let span = (hi - lo).max(1) as f64;
                (lo as f64 + f((value - lo) as f64 / span).clamp(0.0, 1.0) * span).round() as u8
            }),
            _ => {}
        }
    }

    fn step_by(press: Press, direction: i32) -> impl Fn(f64) -> f64 {
        let step = match press {
            Press::Param(..) => 0.0,
            Press::Rumble(_) => 0.1,
            _ => 1.0 / 16.0,
        };
        move |f| (f + step * direction as f64).clamp(0.0, 1.0)
    }

    fn press(&mut self, press: Press, what: &What, fx: &mut Effect) {
        if !matches!(press, Press::Menu(_) | Press::Effect(..)) {
            self.menu = None;
        }
        let m = manual(fx.store);
        match (press, what) {
            (Press::Pick, What::Pick(i)) => self.pick(fx, *i),
            (Press::View, What::Drag(dx, dy)) => self.orbit.jump(self.orbit.at(Instant::now()).dragged(*dx, *dy)),
            (Press::View, What::Click) => {
                let now = Instant::now();
                if self.last_click.is_some_and(|at| now.duration_since(at) < DOUBLE_CLICK) {
                    self.orbit.reset(now, Clock::Spatial.ms(&fx.store.theme.theme) * RESET_CLOCKS);
                    self.last_click = None;
                } else {
                    self.last_click = Some(now);
                }
            }
            (Press::Level, _) => controller::send(Cmd::Recenter),
            (Press::Mode, What::Pick(i)) => save(Edit::Manual(*i == 1)),
            (Press::Swatch(i), _) => {
                // The wallpaper's colour is read off the theme as it stands.
                let c = fx.store.theme.theme.colors.get(ColorRole::Primary);
                let choices: Vec<[u8; 3]> = std::iter::once([byte(c.r), byte(c.g), byte(c.b)]).chain(SWATCHES).collect();
                if let Some(c) = choices.get(i) {
                    save(Edit::Color(*c));
                }
            }
            (Press::Players, What::Pick(i)) if *i < m.players.len() => {
                let mut lit = m.players;
                lit[*i] = !lit[*i];
                save(Edit::Players(lit));
            }
            (Press::Mic, What::Pick(i)) => {
                if let Some(l) = MicLed::ALL.get(*i) {
                    save(Edit::Mic(*l));
                }
            }
            (Press::Brightness | Press::Guide | Press::Rumble(_) | Press::Param(..), What::Fraction(f)) => self.slide(fx, press, |_| *f),
            (Press::Brightness | Press::Guide | Press::Rumble(_), What::Wheel(d)) => self.slide(fx, press, Self::step_by(press, *d)),
            (Press::Param(i, k), What::Wheel(d)) => Self::set_param(fx, i, k, |value, lo, hi| (value as i32 + d).clamp(lo as i32, hi as i32) as u8),
            (Press::Stop, _) => controller::send(Cmd::Rumble([0.0; 4])),
            (Press::Menu(i), _) => self.menu = if self.menu == Some(i) { None } else { Some(i) },
            (Press::Effect(i, k), _) => {
                self.menu = None;
                if let Some(p) = TriggerEffect::PRESETS.get(k)
                    && p.name() != fx.store.controller.triggers[i].name()
                {
                    Self::set_effect(fx, i, *p);
                }
            }
            _ => {}
        }
    }
}

impl Panel for Controller {
    fn title(&self, _: &View) -> String {
        "Controller".into()
    }

    fn reads(&self) -> &'static [Topic] {
        &[Topic::Controller, Topic::Power, Topic::State, Topic::Theme]
    }

    fn wants(&self, _: &store::Store) -> Vec<Source> {
        vec![Source::Controller, Source::ControllerInput]
    }

    fn width(&self, v: &View) -> Option<f64> {
        Some(v.theme.space.popup_width_wide * 1.5)
    }

    fn opened(&mut self) {
        self.last_click = None;
        self.menu = None;
    }

    fn closed(&mut self) {
        view::release();
    }

    fn wake(&self, v: &View) -> Option<Instant> {
        let pad = v.store.controller.active()?;
        let moving = controller::live(&pad.device.id).is_some_and(|(_, moving)| moving);
        (moving || self.orbit.running(v.now)).then_some(v.now)
    }

    fn body(&self, v: &View) -> El {
        let sp = &v.theme.space;
        let c = &v.store.controller;
        let mut out = Vec::new();
        if c.pads.len() > 1 {
            out.push(w::panel_control(sp, w::panel_heading(sp, "Controller"), pads_group(v.store)));
        }
        let Some(pad) = c.active() else {
            out.push(w::panel_empty_with(sp, "No controller connected", "Plug one in or pair it over Bluetooth"));
            return w::column(0.0, out);
        };
        let (live, _) = controller::live(&pad.device.id).unwrap_or_default();
        out.push(hero(v, pad));
        let model = El::custom(View3d {
            kind: pad.device.kind,
            state: live.clone(),
            lightbar: pad.leds.color,
            camera: self.orbit.at(v.now),
            height: sp.control_height * 7.5,
            raster: v.raster,
            on: Press::View.into(),
        });
        out.push(w::panel_text(sp, w::column(sp.xxs, vec![model, w::caption("Drag to orbit, double-click to reset").centred()]).fill()));
        if let Some(e) = &c.input_error {
            out.push(w::panel_control(sp, w::panel_heading(sp, "Inputs"), w::panel_error(sp, format!("Could not read the controller: {e}"))));
        } else {
            out.push(inputs(v, pad, &live));
            if pad.device.motion.is_some() {
                out.push(motion(v, &live));
            }
        }
        out.extend(self.lights(v, pad));
        out.extend(self.rumble(v, pad));
        out.extend(self.triggers(v, pad, &live));
        out.push(w::panel_note(
            sp,
            "Models: \"Playstation 5 Dualsense\" by AHarmlessPotato and \"Xbox Controller\" by umkhero, CC BY 4.0, split per control by the Sightline project with manufacturer logos removed.",
        ));
        w::column(0.0, out)
    }

    fn event(&mut self, ev: &Event, fx: &mut Effect) {
        let Some(press) = ev.on.get::<Press>().copied() else { return };
        self.press(press, &ev.what, fx);
    }

    fn activate(&mut self, stop: &On, fx: &mut Effect) {
        let Some(press) = stop.get::<Press>().copied() else { return };
        match press {
            Press::Pick => {
                let c = &fx.store.controller;
                let at = c.active().and_then(|a| c.pads.iter().position(|p| p.device.id == a.device.id)).unwrap_or(0);
                self.pick(fx, (at + 1) % c.pads.len().max(1));
            }
            Press::Players | Press::Mode | Press::Mic => {}
            _ => self.press(press, &What::Click, fx),
        }
    }

    fn step(&mut self, stop: &On, direction: i32, fx: &mut Effect) {
        let Some(press) = stop.get::<Press>().copied() else { return };
        let m = manual(fx.store);
        match press {
            Press::Mode => self.press(press, &What::Pick(if direction > 0 { 1 } else { 0 }), fx),
            Press::Mic => {
                let at = MicLed::ALL.iter().position(|l| *l == m.mic).unwrap_or(0) as i32 + direction;
                self.press(press, &What::Pick(at.clamp(0, MicLed::ALL.len() as i32 - 1) as usize), fx);
            }
            Press::Brightness | Press::Guide | Press::Rumble(_) => self.slide(fx, press, Self::step_by(press, direction)),
            Press::Param(..) => self.press(press, &What::Wheel(direction), fx),
            _ => {}
        }
    }

    fn escape(&mut self) -> bool {
        self.menu.take().is_some()
    }

    fn nav(&self, _: Option<&On>) -> Nav {
        Nav::STEPS
    }

    fn status(&self) -> serde_json::Value {
        let [triangles, build_us, whole_triangles, whole_us] = last_draw();
        let camera = self.orbit.at(Instant::now());
        serde_json::json!({
            "camera": { "yaw": camera.yaw, "pitch": camera.pitch },
            "view": { "triangles": triangles, "buildUs": build_us, "wholeTriangles": whole_triangles, "wholeUs": whole_us },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reset_travels_back_the_short_way_and_lands_on_the_default() {
        let rest = Camera::default();
        let mut orbit = Orbit::default();
        // A turn and most of another round the pad: the same place as -0.5.
        orbit.jump(Camera { yaw: (TAU * 2.0 - 0.5) as f32, pitch: -0.4 });
        let now = Instant::now();
        assert!((orbit.at(now).yaw + 0.5).abs() < 1e-4, "kept within a turn: {}", orbit.at(now).yaw);
        orbit.reset(now, 400.0);
        let mid = orbit.at(now + Duration::from_millis(150));
        assert!(orbit.running(now + Duration::from_millis(150)));
        assert!(mid.yaw > -0.5 && mid.yaw < rest.yaw && mid.pitch > -0.4 && mid.pitch < rest.pitch, "part way back: {mid:?}");
        let end = now + Duration::from_millis(400);
        assert_eq!(orbit.at(end), rest);
        assert!(!orbit.running(end));
        // A drag part way takes the camera from where it has got to.
        orbit.reset(now, 400.0);
        orbit.jump(mid.dragged(10.0, 0.0));
        assert!(!orbit.running(now) && (orbit.at(now).yaw - (mid.yaw - 10.0 * Camera::DRAG)).abs() < 1e-5);
    }
}
