//! `controller`: the connected pads, the shown one's live readings while
//! the panel reads them, a pick, `recenter`, which levels the model,
//! `orbit`, which puts the open panel's camera at a yaw and a pitch in
//! degrees (0 and 52 at rest, a negative pitch under the pad), and
//! `set`, the panel's own controls: `lights auto|manual`, `color rrggbb`,
//! `brightness`/`guide` 0..255, `players 135` (the lit ones, or `none`),
//! `mic off|on|pulse`, which write state.json as the panel does, each as
//! its own edit so calls a script fires together all hold, and
//! `rumble-<left|right|lt|rt>` 0..1 and `trigger-<left|right> <effect>`,
//! which only reach a pad while the panel is open.

use fs_chrome::bar::panels::PanelId;
use fs_pad::dualsense::{MicLed, TriggerEffect};
use fs_pad::lights::Edit;
use serde_json::json;

use super::registry::{Function, Json, Reply, Target, Type, Value, ok};
use crate::services::devices::controller::{self, Cmd, Pad, State};
use crate::services::devices::power::Power;
use crate::services::state::{self, Field};
use crate::services::wants::{self, Source};
use crate::surfaces::panel::controller::Controller;
use crate::wayland::App;

pub fn target() -> Target<App> {
    Target {
        name: "controller",
        reads_screen: false,
        functions: vec![
            Function { name: "status", params: &[], ret: Type::String, call: status },
            Function { name: "select", params: &[("id", Type::String)], ret: Type::String, call: select },
            Function { name: "recenter", params: &[], ret: Type::String, call: recenter },
            Function { name: "orbit", params: &[("yaw", Type::Real), ("pitch", Type::Real)], ret: Type::String, call: orbit },
            Function {
                name: "set",
                params: &[("control", Type::String), ("value", Type::String)],
                ret: Type::String,
                call: set,
            },
        ],
    }
}

fn pad(p: &Pad, power: &Power) -> Json {
    let d = &p.device;
    let battery = d.supply.as_ref().and_then(|s| power.supplies.get(s)).map(|s| json!({ "level": s.level.as_percent(), "state": format!("{:?}", s.state) }));
    json!({
        "id": d.id,
        "name": d.name,
        "kind": d.kind.id(),
        "bus": d.bus.label(),
        "controls": d.controls().iter().map(|c| c.label(d.kind)).collect::<Vec<_>>(),
        "motion": d.motion.is_some(),
        "touchpad": d.touchpad.is_some(),
        "hidraw": d.hidraw.as_ref().map(|h| h.display().to_string()),
        "battery": battery,
        "leds": {
            "lightbar": p.lightbar,
            "players": p.players,
            "guide": p.guide,
            "color": p.leds.color,
            "brightness": p.leds.brightness,
            "playersLit": p.leds.players,
        },
    })
}

/// The service's view without the live readings, which only a running
/// reader has.
pub fn snapshot(c: &State, power: &Power) -> Json {
    json!({
        "pads": c.pads.iter().map(|p| pad(p, power)).collect::<Vec<_>>(),
        "active": c.active().map(|p| p.device.id.clone()),
        "caps": c.caps.map(|k| json!({ "rumble": k.rumble, "xboxHid": k.xbox_hid, "dualsenseHid": k.dualsense_hid })),
        "lightsError": c.lights_error,
    })
}

fn status(app: &mut App, _: &[Value]) -> Reply {
    wants::pulse(Source::Controller);
    let c = &app.store.controller;
    let mut out = snapshot(c, &app.store.power);
    if let Some(p) = c.active()
        && let Some((s, moving)) = controller::live(&p.device.id)
    {
        let kind = p.device.kind;
        let pressed: Vec<&str> = p.device.controls().into_iter().filter(|c| s.is(*c)).map(|c| c.label(kind)).collect();
        let o = s.orientation;
        out["live"] = json!({
            "moving": moving,
            "pressed": pressed,
            "sticks": s.sticks,
            "triggers": s.triggers,
            "touches": s.touches,
            "gyro": s.gyro,
            "accel": s.accel,
            "hasMotion": s.has_motion,
            "orientation": [o.w, o.x, o.y, o.z],
            "triggerEffects": s.trigger_effects,
        });
    }
    let [triangles, build_us, whole_triangles, whole_us] = crate::surfaces::panel::controller::last_draw();
    out["view"] = json!({ "triangles": triangles, "buildUs": build_us, "wholeTriangles": whole_triangles, "wholeUs": whole_us });
    Ok(out)
}

fn select(app: &mut App, args: &[Value]) -> Reply {
    let id = args[0].str();
    if !app.store.controller.pads.iter().any(|p| p.device.id == id) {
        return Err(format!("no controller '{id}'"));
    }
    controller::send(Cmd::Select(id.to_owned()));
    ok()
}

fn recenter(_: &mut App, _: &[Value]) -> Reply {
    controller::send(Cmd::Recenter);
    ok()
}

fn orbit(app: &mut App, args: &[Value]) -> Reply {
    match app.panel_mut::<Controller>(PanelId::Controller) {
        Some(panel) => panel.orbit(args[0].real(), args[1].real()),
        None => return Err("orbit needs the controller panel open".into()),
    }
    ok()
}

fn number<T: std::str::FromStr>(value: &str, what: &str) -> Result<T, String> {
    value.parse().map_err(|_| format!("bad {what} '{value}'"))
}

fn set(app: &mut App, args: &[Value]) -> Reply {
    let (control, value) = (args[0].str(), args[1].str());
    let c = &app.store.controller;
    let output = |what: &str| if c.caps.is_none() { Err(format!("{what} needs the controller panel open")) } else { Ok(()) };
    let edit = match control {
        "lights" => Edit::Manual(match value {
            "auto" => false,
            "manual" => true,
            _ => return Err(format!("bad lights '{value}', expected auto or manual")),
        }),
        "color" => {
            let hex = value.trim_start_matches('#');
            let rgb = (hex.len() == 6).then(|| u32::from_str_radix(hex, 16).ok()).flatten().ok_or_else(|| format!("bad color '{value}'"))?;
            Edit::Color([(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8])
        }
        "brightness" => Edit::Brightness(number(value, "brightness")?),
        "guide" => Edit::Guide(number(value, "guide")?),
        "players" => {
            let mut lit = [false; 5];
            if value != "none" {
                for ch in value.chars() {
                    match ch.to_digit(10) {
                        Some(n @ 1..=5) => lit[n as usize - 1] = true,
                        _ => return Err(format!("bad players '{value}', expected digits 1 to 5 or none")),
                    }
                }
            }
            Edit::Players(lit)
        }
        "mic" => Edit::Mic(MicLed::ALL.into_iter().find(|l| l.label().eq_ignore_ascii_case(value)).ok_or_else(|| format!("bad mic '{value}'"))?),
        _ => {
            if let Some(motor) = control.strip_prefix("rumble-") {
                let i = ["left", "right", "lt", "rt"].iter().position(|m| *m == motor).ok_or_else(|| format!("no control '{control}'"))?;
                let f: f32 = number(value, "rumble")?;
                output("rumble")?;
                let mut motors = c.rumble;
                motors[i] = f.clamp(0.0, 1.0);
                controller::send(Cmd::Rumble(motors));
                return ok();
            }
            if let Some(side) = control.strip_prefix("trigger-") {
                let i = ["left", "right"].iter().position(|m| *m == side).ok_or_else(|| format!("no control '{control}'"))?;
                let effect = TriggerEffect::PRESETS.into_iter().find(|p| p.name().eq_ignore_ascii_case(value)).ok_or_else(|| format!("bad effect '{value}'"))?;
                output("a trigger effect")?;
                let mut both = c.triggers;
                both[i] = effect;
                controller::send(Cmd::Triggers(both[0], both[1]));
                return ok();
            }
            return Err(format!("no control '{control}'"));
        }
    };
    state::set(vec![Field::ControllerLight(edit)]);
    ok()
}
