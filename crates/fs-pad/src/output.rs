//! Everything the shell sends a controller besides its LEDs. Effects live
//! on this handle's own file descriptors, and dropping it turns off what it
//! started: the kernel also erases a file's effects when it closes.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};

use crate::dualsense::{self, Output, TriggerEffect};
use crate::{Bus, Device, Kind, evdev};

pub struct Outputs {
    kind: Kind,
    bus: Bus,
    ff: Option<File>,
    effect: Option<i16>,
    hidraw: Option<File>,
    sequence: u8,
    triggers_set: bool,
    motors_set: bool,
}

/// The Xbox Bluetooth rumble report: enable all four motors, left
/// trigger, right trigger, strong, weak (each 0..100), a 2.55 s pulse, no
/// delay, 235 repeats; zeros stop it.
pub fn xbox_rumble_report(motors: [f32; 4]) -> [u8; 9] {
    let pct = |v: f32| (v.clamp(0.0, 1.0) * 100.0).round() as u8;
    [0x03, 0x0F, pct(motors[2]), pct(motors[3]), pct(motors[0]), pct(motors[1]), 0xFF, 0x00, 0xEB]
}

/// Sets a DualSense's mute LED through a handle of its own, for lights
/// held while no panel is open.
pub fn mic(device: &Device, led: dualsense::MicLed) -> io::Result<()> {
    if !device.kind.is_dualsense() {
        return Ok(());
    }
    let Some(path) = &device.hidraw else { return Ok(()) };
    let mut file = OpenOptions::new().write(true).open(path)?;
    file.write_all(&dualsense::output_report(&Output::Mic(led), device.bus == Bus::Bluetooth, 0))
}

impl Outputs {
    pub fn open(device: &Device) -> Outputs {
        let ff = device.rumble.then(|| OpenOptions::new().read(true).write(true).open(&device.main).ok()).flatten();
        let hidraw = device.hidraw.as_ref().and_then(|p| OpenOptions::new().write(true).open(p).ok());
        Outputs { kind: device.kind, bus: device.bus, ff, effect: None, hidraw, sequence: 0, triggers_set: false, motors_set: false }
    }

    pub fn can_rumble(&self) -> bool {
        self.ff.is_some() || self.xbox_hid()
    }

    /// An Xbox pad over Bluetooth takes the four-motor report on hidraw,
    /// the only way to reach its trigger motors on Linux.
    pub fn xbox_hid(&self) -> bool {
        self.kind == Kind::Xbox && self.bus == Bus::Bluetooth && self.hidraw.is_some()
    }

    pub fn dualsense_hid(&self) -> bool {
        self.kind.is_dualsense() && self.hidraw.is_some()
    }

    /// Strong (left grip) and weak (right grip) motors, plus the left and
    /// right trigger motors where the pad has them; each 0..1.
    pub fn rumble(&mut self, motors: [f32; 4]) -> io::Result<()> {
        if self.xbox_hid() {
            self.motors_set = motors.iter().any(|m| *m > 0.0);
            let report = xbox_rumble_report(motors);
            return self.hidraw.as_mut().map_or(Ok(()), |f| f.write_all(&report));
        }
        let Some(dev) = &self.ff else { return Ok(()) };
        let mag = |v: f32| (v.clamp(0.0, 1.0) * u16::MAX as f32) as u16;
        let id = evdev::upload_rumble(dev, self.effect, mag(motors[0]), mag(motors[1]))?;
        self.effect = Some(id);
        let on = motors[0] > 0.0 || motors[1] > 0.0;
        self.motors_set = on;
        evdev::play(dev, id, on)
    }

    pub fn dualsense(&mut self, output: Output) -> io::Result<()> {
        let Some(file) = self.hidraw.as_mut() else { return Ok(()) };
        if let Output::Triggers { left, right } = &output {
            self.triggers_set = *left != TriggerEffect::Off || *right != TriggerEffect::Off;
        }
        self.sequence = self.sequence.wrapping_add(1);
        file.write_all(&dualsense::output_report(&output, self.bus == Bus::Bluetooth, self.sequence))
    }
}

impl Drop for Outputs {
    fn drop(&mut self) {
        if self.triggers_set {
            let _ = self.dualsense(Output::Triggers { left: TriggerEffect::Off, right: TriggerEffect::Off });
        }
        if self.motors_set {
            let _ = self.rumble([0.0; 4]);
        }
        if let (Some(dev), Some(id)) = (&self.ff, self.effect) {
            let _ = evdev::erase(dev, id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_xbox_report_orders_triggers_before_grips() {
        assert_eq!(xbox_rumble_report([1.0, 0.5, 0.25, 0.0]), [0x03, 0x0F, 25, 0, 100, 50, 0xFF, 0x00, 0xEB]);
    }
}
