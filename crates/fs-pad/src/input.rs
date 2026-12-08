//! Each node's events into a [`PadState`]: the main gamepad node, the
//! touchpad and the motion sensors, plus the DualSense's own hidraw
//! reports for what the kernel keeps to itself. A decoder returns whether
//! anything a reader would see moved, so a quiet pad wakes nothing.

use std::fs::File;

use crate::dualsense;
use crate::evdev::{self as ev, AbsInfo, Event};
use crate::math::Quat;
use crate::motion::Fusion;
use crate::{Control, Device, Kind, PadState, discover};

#[derive(Clone, Copy, Debug)]
struct Range {
    min: f32,
    span: f32,
}

impl Range {
    fn of(info: Option<AbsInfo>) -> Option<Range> {
        let info = info?;
        let span = (info.maximum - info.minimum) as f32;
        (span > 0.0).then_some(Range { min: info.minimum as f32, span })
    }

    fn unit(&self, value: i32) -> f32 {
        ((value as f32 - self.min) / self.span).clamp(0.0, 1.0)
    }

    fn signed(&self, value: i32) -> f32 {
        self.unit(value) * 2.0 - 1.0
    }
}

/// The main node: buttons, sticks, triggers and the hat.
pub struct Main {
    kind: Kind,
    /// Left x, left y, right x, right y, left trigger, right trigger.
    axes: [u16; 6],
    ranges: [Option<Range>; 6],
    digital_triggers: bool,
}

impl Main {
    /// `abs` reads an axis's range off the node (EVIOCGABS).
    pub fn new(device: &Device, abs: impl Fn(u16) -> Option<AbsInfo>) -> Main {
        // hid-generic maps an Xbox pad on Bluetooth with its triggers on
        // brake/gas and its right stick on Z/RZ; xpad, xpadneo and
        // hid-playstation use RX/RY and Z/RZ.
        let gas = abs(ev::ABS_GAS).is_some_and(|i| i.maximum > i.minimum);
        let axes = if gas {
            [ev::ABS_X, ev::ABS_Y, ev::ABS_Z, ev::ABS_RZ, ev::ABS_BRAKE, ev::ABS_GAS]
        } else {
            [ev::ABS_X, ev::ABS_Y, ev::ABS_RX, ev::ABS_RY, ev::ABS_Z, ev::ABS_RZ]
        };
        Main {
            kind: device.kind,
            axes,
            ranges: axes.map(|a| Range::of(abs(a))),
            digital_triggers: discover::has_bit(&device.keys, ev::BTN_TL2 as usize),
        }
    }

    /// The sticks where they rest now, off each axis's current value.
    pub fn initial(&self, s: &mut PadState, abs: impl Fn(u16) -> Option<AbsInfo>) {
        for i in 0..4 {
            if let (Some(r), Some(info)) = (&self.ranges[i], abs(self.axes[i])) {
                s.sticks[i / 2][i % 2] = r.signed(info.value);
            }
        }
    }

    pub fn event(&self, s: &mut PadState, e: Event) -> bool {
        match e.kind {
            ev::EV_KEY => match key_control(e.code, self.kind) {
                Some(control) => set(&mut s.pressed[control as usize], e.value != 0),
                None => false,
            },
            ev::EV_ABS => {
                if let Some(i) = self.axes.iter().position(|a| *a == e.code) {
                    let Some(r) = &self.ranges[i] else { return false };
                    if i < 4 {
                        return set(&mut s.sticks[i / 2][i % 2], r.signed(e.value));
                    }
                    let t = r.unit(e.value);
                    let mut moved = set(&mut s.triggers[i - 4], t);
                    if !self.digital_triggers {
                        let control = if i == 4 { Control::L2 } else { Control::R2 };
                        moved |= set(&mut s.pressed[control as usize], t > 0.05);
                    }
                    return moved;
                }
                match e.code {
                    ev::ABS_HAT0X => set(&mut s.pressed[Control::Left as usize], e.value < 0) | set(&mut s.pressed[Control::Right as usize], e.value > 0),
                    ev::ABS_HAT0Y => set(&mut s.pressed[Control::Up as usize], e.value < 0) | set(&mut s.pressed[Control::Down as usize], e.value > 0),
                    _ => false,
                }
            }
            _ => false,
        }
    }
}

fn set<T: PartialEq>(slot: &mut T, v: T) -> bool {
    let moved = *slot != v;
    *slot = v;
    moved
}

pub fn key_control(code: u16, kind: Kind) -> Option<Control> {
    let xbox = matches!(kind, Kind::Xbox);
    Some(match code {
        ev::BTN_SOUTH => Control::South,
        ev::BTN_EAST => Control::East,
        // xpad and the Xbox HID descriptor put X on BTN_X (= BTN_NORTH) and
        // Y on BTN_Y (= BTN_WEST), the reverse of the gamepad spec that
        // hid-playstation follows.
        ev::BTN_NORTH => {
            if xbox {
                Control::West
            } else {
                Control::North
            }
        }
        ev::BTN_WEST => {
            if xbox {
                Control::North
            } else {
                Control::West
            }
        }
        ev::BTN_TL => Control::L1,
        ev::BTN_TR => Control::R1,
        ev::BTN_TL2 => Control::L2,
        ev::BTN_TR2 => Control::R2,
        ev::BTN_SELECT => Control::Select,
        ev::BTN_START => Control::Start,
        ev::BTN_MODE => Control::Home,
        ev::BTN_THUMBL => Control::L3,
        ev::BTN_THUMBR => Control::R3,
        ev::BTN_DPAD_UP => Control::Up,
        ev::BTN_DPAD_DOWN => Control::Down,
        ev::BTN_DPAD_LEFT => Control::Left,
        ev::BTN_DPAD_RIGHT => Control::Right,
        ev::KEY_RECORD => Control::Share,
        ev::BTN_GRIPR | ev::BTN_TRIGGER_HAPPY5 => Control::PaddleRight,
        ev::BTN_GRIPR2 | ev::BTN_TRIGGER_HAPPY6 => Control::PaddleRight2,
        ev::BTN_GRIPL | ev::BTN_TRIGGER_HAPPY7 => Control::PaddleLeft,
        ev::BTN_GRIPL2 | ev::BTN_TRIGGER_HAPPY8 => Control::PaddleLeft2,
        _ => return None,
    })
}

/// The touchpad node: two multitouch slots and its click.
pub struct Touchpad {
    x: Range,
    y: Range,
    slot: usize,
    fingers: [Option<[f32; 2]>; 2],
    click: Option<bool>,
}

impl Touchpad {
    pub fn new(abs: impl Fn(u16) -> Option<AbsInfo>) -> Option<Touchpad> {
        Some(Touchpad { x: Range::of(abs(ev::ABS_MT_POSITION_X))?, y: Range::of(abs(ev::ABS_MT_POSITION_Y))?, slot: 0, fingers: [None; 2], click: None })
    }

    /// Lands on each SYN_REPORT, as the kernel frames a touch.
    pub fn event(&mut self, s: &mut PadState, e: Event) -> bool {
        match (e.kind, e.code) {
            (ev::EV_ABS, ev::ABS_MT_SLOT) => self.slot = (e.value.max(0) as usize).min(1),
            (ev::EV_ABS, ev::ABS_MT_TRACKING_ID) => self.fingers[self.slot] = (e.value >= 0).then(|| self.fingers[self.slot].unwrap_or_default()),
            (ev::EV_ABS, ev::ABS_MT_POSITION_X) => {
                if let Some(f) = &mut self.fingers[self.slot] {
                    f[0] = self.x.unit(e.value);
                }
            }
            (ev::EV_ABS, ev::ABS_MT_POSITION_Y) => {
                if let Some(f) = &mut self.fingers[self.slot] {
                    f[1] = self.y.unit(e.value);
                }
            }
            (ev::EV_KEY, ev::BTN_LEFT) => self.click = Some(e.value != 0),
            (ev::EV_SYN, ev::SYN_REPORT) => {
                let mut moved = set(&mut s.touches, self.fingers);
                if let Some(c) = self.click.take() {
                    moved |= set(&mut s.pressed[Control::Touchpad as usize], c);
                }
                return moved;
            }
            _ => {}
        }
        false
    }
}

/// The smallest turn of the drawn model worth a frame, in degrees.
const VISIBLE_TURN_DEG: f32 = 0.2;

/// The motion node: accelerometer in g and gyro in deg/s by each axis's
/// resolution, fused into an orientation on each report.
pub struct Motion {
    accel_res: [f32; 3],
    gyro_res: [f32; 3],
    fusion: Fusion,
    gyro: [f32; 3],
    accel: [f32; 3],
    timestamp: u32,
    /// The orientation last reported as moved.
    shown: Quat,
}

impl Motion {
    pub fn new(abs: impl Fn(u16) -> Option<AbsInfo>) -> Motion {
        let res = |axis: u16| abs(axis).map_or(1.0, |i| i.resolution.max(1) as f32);
        Motion {
            accel_res: [ev::ABS_X, ev::ABS_Y, ev::ABS_Z].map(res),
            gyro_res: [ev::ABS_RX, ev::ABS_RY, ev::ABS_RZ].map(res),
            fusion: Fusion::default(),
            gyro: [0.0; 3],
            accel: [0.0; 3],
            timestamp: 0,
            shown: Quat::IDENTITY,
        }
    }

    /// `recenter` levels the model on this report and is cleared.
    pub fn event(&mut self, s: &mut PadState, e: Event, recenter: &mut bool) -> bool {
        match (e.kind, e.code) {
            (ev::EV_ABS, ev::ABS_X) => self.accel[0] = e.value as f32 / self.accel_res[0],
            (ev::EV_ABS, ev::ABS_Y) => self.accel[1] = e.value as f32 / self.accel_res[1],
            (ev::EV_ABS, ev::ABS_Z) => self.accel[2] = e.value as f32 / self.accel_res[2],
            (ev::EV_ABS, ev::ABS_RX) => self.gyro[0] = e.value as f32 / self.gyro_res[0],
            (ev::EV_ABS, ev::ABS_RY) => self.gyro[1] = e.value as f32 / self.gyro_res[1],
            (ev::EV_ABS, ev::ABS_RZ) => self.gyro[2] = e.value as f32 / self.gyro_res[2],
            (ev::EV_MSC, ev::MSC_TIMESTAMP) => self.timestamp = e.value as u32,
            (ev::EV_SYN, ev::SYN_REPORT) => {
                let first = !s.has_motion;
                if std::mem::take(recenter) || first {
                    self.fusion.recenter(self.accel);
                }
                self.fusion.update(self.gyro, self.accel, self.timestamp);
                s.has_motion = true;
                s.gyro = self.gyro;
                s.accel = self.accel;
                s.orientation = self.fusion.orientation;
                // Sensor noise moves the readings on every report; only a
                // turn the view would show counts as movement.
                if first || self.shown.apart_deg(s.orientation) >= VISIBLE_TURN_DEG {
                    self.shown = s.orientation;
                    return true;
                }
            }
            _ => {}
        }
        false
    }
}

/// The DualSense hidraw report's mute button, Edge buttons and trigger
/// status.
pub fn dualsense_report(s: &mut PadState, data: &[u8]) -> bool {
    let Some(report) = dualsense::parse_input(data) else { return false };
    let mut moved = set(&mut s.trigger_effects, Some(report.trigger_effects));
    moved |= set(&mut s.pressed[Control::Mic as usize], report.mic);
    for (c, v) in [Control::FnLeft, Control::FnRight, Control::PaddleLeft, Control::PaddleRight].iter().zip(report.edge) {
        moved |= set(&mut s.pressed[*c as usize], v);
    }
    moved
}

/// EVIOCGABS on an open node, for the decoders' `abs`.
pub fn abs_of(file: &File) -> impl Fn(u16) -> Option<AbsInfo> + '_ {
    move |axis| ev::absinfo(file, axis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn device(kind: Kind) -> Device {
        Device {
            id: "x".into(),
            kind,
            name: String::new(),
            bus: crate::Bus::Usb,
            main: PathBuf::new(),
            motion: None,
            touchpad: None,
            hidraw: None,
            leds: Vec::new(),
            supply: None,
            keys: String::new(),
            rumble: false,
        }
    }

    fn info(min: i32, max: i32) -> Option<AbsInfo> {
        Some(AbsInfo { minimum: min, maximum: max, ..AbsInfo::default() })
    }

    fn e(kind: u16, code: u16, value: i32) -> Event {
        Event { kind, code, value }
    }

    #[test]
    fn xbox_swaps_north_and_west() {
        assert_eq!(key_control(ev::BTN_NORTH, Kind::Xbox), Some(Control::West));
        assert_eq!(key_control(ev::BTN_WEST, Kind::Xbox), Some(Control::North));
        assert_eq!(key_control(ev::BTN_NORTH, Kind::DualSense), Some(Control::North));
        assert_eq!(key_control(ev::BTN_TRIGGER_HAPPY7, Kind::Xbox), Some(Control::PaddleLeft));
        assert_eq!(key_control(ev::KEY_RECORD, Kind::Xbox), Some(Control::Share));
    }

    #[test]
    fn hid_generic_triggers_ride_brake_and_gas() {
        let abs = |a: u16| match a {
            ev::ABS_GAS | ev::ABS_BRAKE => info(0, 1023),
            _ => info(0, 65535),
        };
        let main = Main::new(&device(Kind::Xbox), abs);
        let mut s = PadState::default();
        assert!(main.event(&mut s, e(ev::EV_ABS, ev::ABS_GAS, 1023)));
        assert_eq!(s.triggers[1], 1.0);
        assert!(s.is(Control::R2), "an analog-only trigger presses past 5%");
        main.event(&mut s, e(ev::EV_ABS, ev::ABS_RZ, 65535));
        assert_eq!(s.sticks[1][1], 1.0, "the right stick's y is RZ there");
        assert!(!main.event(&mut s, e(ev::EV_ABS, ev::ABS_GAS, 1023)), "the same value moves nothing");
    }

    #[test]
    fn the_hat_presses_the_dpad() {
        let main = Main::new(&device(Kind::DualSense), |_| info(0, 255));
        let mut s = PadState::default();
        main.event(&mut s, e(ev::EV_ABS, ev::ABS_HAT0X, -1));
        assert!(s.is(Control::Left) && !s.is(Control::Right));
        main.event(&mut s, e(ev::EV_ABS, ev::ABS_HAT0X, 0));
        assert!(!s.is(Control::Left));
    }

    #[test]
    fn touches_land_on_the_report() {
        let mut t = Touchpad::new(|_| info(0, 1919)).unwrap();
        let mut s = PadState::default();
        for ev in [e(ev::EV_ABS, ev::ABS_MT_SLOT, 1), e(ev::EV_ABS, ev::ABS_MT_TRACKING_ID, 7), e(ev::EV_ABS, ev::ABS_MT_POSITION_X, 1919)] {
            assert!(!t.event(&mut s, ev));
        }
        assert!(t.event(&mut s, e(ev::EV_SYN, ev::SYN_REPORT, 0)));
        assert_eq!(s.touches[1].map(|p| p[0]), Some(1.0));
        t.event(&mut s, e(ev::EV_ABS, ev::ABS_MT_TRACKING_ID, -1));
        t.event(&mut s, e(ev::EV_SYN, ev::SYN_REPORT, 0));
        assert_eq!(s.touches, [None, None]);
    }

    #[test]
    fn a_resting_pad_stops_reporting_movement() {
        let mut m = Motion::new(|a| Some(AbsInfo { resolution: if a < 3 { 8192 } else { 1024 }, ..AbsInfo::default() }));
        let mut s = PadState::default();
        let mut recenter = false;
        let mut report = |m: &mut Motion, s: &mut PadState, t: i32| {
            m.event(s, e(ev::EV_ABS, ev::ABS_Y, 8192), &mut recenter);
            m.event(s, e(ev::EV_MSC, ev::MSC_TIMESTAMP, t), &mut recenter);
            m.event(s, e(ev::EV_SYN, ev::SYN_REPORT, 0), &mut recenter)
        };
        assert!(report(&mut m, &mut s, 0), "the first report shows the pad");
        assert!(!report(&mut m, &mut s, 4000));
        assert!((s.accel[1] - 1.0).abs() < 1e-6);
    }
}
