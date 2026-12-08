//! DualSense HID reports, after the kernel's hid-playstation.c and SDL's
//! SDL_hidapi_ps5.c (layout, Bluetooth framing, CRC seeds) and dualsensectl
//! (trigger effect modes and parameter packing).

const USB_INPUT: u8 = 0x01;
const BT_INPUT: u8 = 0x31;
const USB_OUTPUT: u8 = 0x02;
const BT_OUTPUT: u8 = 0x31;
const USB_OUTPUT_LEN: usize = 48;
const BT_OUTPUT_LEN: usize = 78;
const BT_OUTPUT_TAG: u8 = 0x10;
const OUTPUT_CRC_SEED: u8 = 0xA2;

const FLAG0_RIGHT_TRIGGER: u8 = 0x04;
const FLAG0_LEFT_TRIGGER: u8 = 0x08;
const FLAG1_MIC_LED: u8 = 0x01;

// Offsets in the part of the output report USB and Bluetooth share.
const VALID_FLAG0: usize = 0;
const VALID_FLAG1: usize = 1;
const MIC_LED: usize = 8;
const RIGHT_TRIGGER: usize = 10;
const LEFT_TRIGGER: usize = 21;

pub struct InputReport {
    pub mic: bool,
    /// Edge only: left Fn, right Fn, left back button, right back button.
    pub edge: [bool; 4],
    /// Left, right: 0 none, 1 feedback, 2 weapon, 3 vibration.
    pub trigger_effects: [u8; 2],
}

pub fn parse_input(data: &[u8]) -> Option<InputReport> {
    let common = match *data.first()? {
        BT_INPUT if data.len() >= 78 => 2,
        USB_INPUT if data.len() >= 64 => 1,
        _ => return None,
    };
    let buttons = data[common + 9];
    let status = data[common + 47];
    Some(InputReport {
        mic: buttons & 0x04 != 0,
        edge: [buttons & 0x10 != 0, buttons & 0x20 != 0, buttons & 0x40 != 0, buttons & 0x80 != 0],
        trigger_effects: [status >> 4, status & 0x0F],
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TriggerEffect {
    Off,
    /// Uniform resistance from `start` (0..9) to the end of travel,
    /// `strength` 1..8.
    Resistance { start: u8, strength: u8 },
    /// Resistance that ramps from `from` to `to` (each 1..8) over the
    /// travel after `start`.
    Slope { start: u8, from: u8, to: u8 },
    /// A wall between `start` (2..7) and `end` (start+1..8) that gives way,
    /// `strength` 1..8.
    Weapon { start: u8, end: u8, strength: u8 },
    /// Buzz from `start` to the end, `amplitude` 1..8, `frequency` in Hz.
    Vibration { start: u8, amplitude: u8, frequency: u8 },
}

impl TriggerEffect {
    /// The panel's presets, in its dropdown's order.
    pub const PRESETS: [TriggerEffect; 5] = [
        TriggerEffect::Off,
        TriggerEffect::Resistance { start: 2, strength: 6 },
        TriggerEffect::Slope { start: 1, from: 1, to: 8 },
        TriggerEffect::Weapon { start: 3, end: 6, strength: 8 },
        TriggerEffect::Vibration { start: 2, amplitude: 6, frequency: 30 },
    ];

    pub fn name(&self) -> &'static str {
        match self {
            TriggerEffect::Off => "Off",
            TriggerEffect::Resistance { .. } => "Resistance",
            TriggerEffect::Slope { .. } => "Slope",
            TriggerEffect::Weapon { .. } => "Weapon",
            TriggerEffect::Vibration { .. } => "Vibration",
        }
    }

    /// Each parameter as (name, value, min, max), in the panel's order.
    pub fn params(&self) -> Vec<(&'static str, u8, u8, u8)> {
        match *self {
            TriggerEffect::Off => Vec::new(),
            TriggerEffect::Resistance { start, strength } => vec![("Start", start, 0, 9), ("Strength", strength, 1, 8)],
            TriggerEffect::Slope { start, from, to } => vec![("Start", start, 0, 8), ("From", from, 1, 8), ("To", to, 1, 8)],
            TriggerEffect::Weapon { start, end, strength } => vec![("Start", start, 2, 7), ("End", end, start + 1, 8), ("Strength", strength, 1, 8)],
            TriggerEffect::Vibration { start, amplitude, frequency } => vec![("Start", start, 0, 9), ("Amplitude", amplitude, 1, 8), ("Frequency", frequency, 1, 255)],
        }
    }

    /// The effect with parameter `index` set to `value`, clamped to its
    /// range; a Weapon's end follows its start.
    pub fn with(self, index: usize, value: u8) -> TriggerEffect {
        let Some(&(_, _, lo, hi)) = self.params().get(index) else { return self };
        let v = value.clamp(lo, hi);
        let mut out = match (self, index) {
            (TriggerEffect::Resistance { strength, .. }, 0) => TriggerEffect::Resistance { start: v, strength },
            (TriggerEffect::Resistance { start, .. }, _) => TriggerEffect::Resistance { start, strength: v },
            (TriggerEffect::Slope { from, to, .. }, 0) => TriggerEffect::Slope { start: v, from, to },
            (TriggerEffect::Slope { start, to, .. }, 1) => TriggerEffect::Slope { start, from: v, to },
            (TriggerEffect::Slope { start, from, .. }, _) => TriggerEffect::Slope { start, from, to: v },
            (TriggerEffect::Weapon { end, strength, .. }, 0) => TriggerEffect::Weapon { start: v, end, strength },
            (TriggerEffect::Weapon { start, strength, .. }, 1) => TriggerEffect::Weapon { start, end: v, strength },
            (TriggerEffect::Weapon { start, end, .. }, _) => TriggerEffect::Weapon { start, end, strength: v },
            (TriggerEffect::Vibration { amplitude, frequency, .. }, 0) => TriggerEffect::Vibration { start: v, amplitude, frequency },
            (TriggerEffect::Vibration { start, frequency, .. }, 1) => TriggerEffect::Vibration { start, amplitude: v, frequency },
            (TriggerEffect::Vibration { start, amplitude, .. }, _) => TriggerEffect::Vibration { start, amplitude, frequency: v },
            (TriggerEffect::Off, _) => TriggerEffect::Off,
        };
        if let TriggerEffect::Weapon { start, end, strength } = out {
            out = TriggerEffect::Weapon { start, end: end.max(start + 1), strength };
        }
        out
    }

    /// Mode byte and the ten parameter bytes after it.
    fn encode(&self) -> [u8; 11] {
        let mut out = [0u8; 11];
        match *self {
            TriggerEffect::Off => out[0] = 0x05,
            TriggerEffect::Resistance { start, strength } => {
                feedback(&mut out, start, |_| strength);
            }
            TriggerEffect::Slope { start, from, to } => {
                let span = 9u8.saturating_sub(start).max(1) as f32;
                feedback(&mut out, start, |zone| {
                    let t = (zone - start) as f32 / span;
                    (from as f32 + (to as f32 - from as f32) * t).round() as u8
                });
            }
            TriggerEffect::Weapon { start, end, strength } => {
                let start = start.clamp(2, 7);
                let end = end.clamp(start + 1, 8);
                let zones = (1u16 << start) | (1u16 << end);
                out[0] = 0x25;
                out[1..3].copy_from_slice(&zones.to_le_bytes());
                out[3] = strength.clamp(1, 8) - 1;
            }
            TriggerEffect::Vibration { start, amplitude, frequency } => {
                let (zones, levels) = zones_from(start, |_| amplitude);
                out[0] = 0x26;
                out[1..3].copy_from_slice(&zones.to_le_bytes());
                out[3..7].copy_from_slice(&levels.to_le_bytes());
                out[9] = frequency.max(1);
            }
        }
        out
    }
}

fn feedback(out: &mut [u8; 11], start: u8, level: impl Fn(u8) -> u8) {
    let (zones, levels) = zones_from(start, level);
    if zones == 0 {
        out[0] = 0x05;
        return;
    }
    out[0] = 0x21;
    out[1..3].copy_from_slice(&zones.to_le_bytes());
    out[3..7].copy_from_slice(&levels.to_le_bytes());
}

/// Ten zones along the travel, each with a 3-bit level (stored as level - 1).
fn zones_from(start: u8, level: impl Fn(u8) -> u8) -> (u16, u32) {
    let (mut zones, mut levels) = (0u16, 0u32);
    for zone in start.min(9)..10 {
        let l = level(zone).min(8);
        if l > 0 {
            zones |= 1 << zone;
            levels |= ((l - 1) as u32) << (3 * zone);
        }
    }
    (zones, levels)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MicLed {
    #[default]
    Off,
    On,
    Pulse,
}

impl MicLed {
    pub const ALL: [MicLed; 3] = [MicLed::Off, MicLed::On, MicLed::Pulse];

    pub fn label(self) -> &'static str {
        match self {
            MicLed::Off => "Off",
            MicLed::On => "On",
            MicLed::Pulse => "Pulse",
        }
    }
}

pub enum Output {
    Triggers { left: TriggerEffect, right: TriggerEffect },
    Mic(MicLed),
}

/// A full output report in which only the fields `output` names are
/// flagged valid, so the lightbar, rumble and anything a game set stay as
/// they are.
pub fn output_report(output: &Output, bluetooth: bool, sequence: u8) -> Vec<u8> {
    let (len, common) = if bluetooth { (BT_OUTPUT_LEN, 3) } else { (USB_OUTPUT_LEN, 1) };
    let mut r = vec![0u8; len];
    if bluetooth {
        r[0] = BT_OUTPUT;
        r[1] = (sequence & 0x0F) << 4;
        r[2] = BT_OUTPUT_TAG;
    } else {
        r[0] = USB_OUTPUT;
    }
    let c = &mut r[common..];
    match output {
        Output::Triggers { left, right } => {
            c[VALID_FLAG0] = FLAG0_LEFT_TRIGGER | FLAG0_RIGHT_TRIGGER;
            c[RIGHT_TRIGGER..RIGHT_TRIGGER + 11].copy_from_slice(&right.encode());
            c[LEFT_TRIGGER..LEFT_TRIGGER + 11].copy_from_slice(&left.encode());
        }
        Output::Mic(led) => {
            c[VALID_FLAG1] = FLAG1_MIC_LED;
            c[MIC_LED] = *led as u8;
        }
    }
    if bluetooth {
        let crc = crc32(OUTPUT_CRC_SEED, &r[..len - 4]);
        r[len - 4..].copy_from_slice(&crc.to_le_bytes());
    }
    r
}

fn crc32(seed: u8, data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in std::iter::once(&seed).chain(data) {
        crc ^= *byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { 0xEDB8_8320 ^ (crc >> 1) } else { crc >> 1 };
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_standard_crc32() {
        // CRC-32 of "123456789" is 0xCBF43926; with the seed byte folded in
        // first it is the CRC of the seed followed by the data.
        assert_eq!(crc32(b'1', b"23456789"), 0xCBF4_3926);
    }

    #[test]
    fn weapon_packs_start_and_end_zones() {
        let e = TriggerEffect::Weapon { start: 3, end: 6, strength: 8 }.encode();
        assert_eq!(&e[..4], &[0x25, 0b0100_1000, 0, 7]);
    }

    #[test]
    fn resistance_from_zone_eight_sets_two_zones() {
        let e = TriggerEffect::Resistance { start: 8, strength: 8 }.encode();
        assert_eq!(e[0], 0x21);
        assert_eq!(u16::from_le_bytes([e[1], e[2]]), 0b11_0000_0000);
        assert_eq!(u32::from_le_bytes([e[3], e[4], e[5], e[6]]), (7 << 24) | (7 << 27));
    }

    #[test]
    fn bluetooth_report_is_framed_and_signed() {
        let r = output_report(&Output::Mic(MicLed::On), true, 3);
        assert_eq!((r.len(), r[0], r[1], r[2]), (78, 0x31, 0x30, 0x10));
        assert_eq!(r[3 + VALID_FLAG1], FLAG1_MIC_LED);
        assert_eq!(r[3 + MIC_LED], 1);
        let crc = crc32(OUTPUT_CRC_SEED, &r[..74]);
        assert_eq!(&r[74..], &crc.to_le_bytes());
    }

    #[test]
    fn a_weapons_end_follows_its_start() {
        let w = TriggerEffect::Weapon { start: 3, end: 4, strength: 8 }.with(0, 6);
        assert_eq!(w, TriggerEffect::Weapon { start: 6, end: 7, strength: 8 });
        assert_eq!(TriggerEffect::Resistance { start: 2, strength: 6 }.with(1, 20), TriggerEffect::Resistance { start: 2, strength: 8 });
    }

    #[test]
    fn the_usb_input_report_carries_mute_and_trigger_status() {
        let mut r = [0u8; 64];
        r[0] = USB_INPUT;
        r[1 + 9] = 0x04;
        r[1 + 47] = 0x21;
        let p = parse_input(&r).unwrap();
        assert!(p.mic);
        assert_eq!(p.trigger_effects, [2, 1]);
    }
}

/// Needs a DualSense connected and its hidraw node writable:
/// `cargo test -p fs-pad -- --ignored on_device`.
#[cfg(test)]
mod on_device {
    use std::io::{Read, Write};

    use super::*;
    use crate::{Bus, discover};

    /// hidraw queues reports, so read past the backlog and keep the newest.
    fn reported_effects(file: &mut std::fs::File) -> [u8; 2] {
        let mut buf = [0u8; 128];
        let mut last = None;
        for _ in 0..100 {
            let n = file.read(&mut buf).unwrap();
            if let Some(report) = parse_input(&buf[..n]) {
                last = Some(report.trigger_effects);
            }
        }
        last.expect("no input report")
    }

    #[test]
    #[ignore]
    fn on_device_trigger_effect_round_trip() {
        let device = discover::scan().into_iter().find(|d| d.kind.is_dualsense()).expect("a DualSense");
        let path = device.hidraw.expect("hidraw node");
        let mut file = std::fs::OpenOptions::new().read(true).write(true).open(path).unwrap();
        let bt = device.bus == Bus::Bluetooth;
        let weapon = TriggerEffect::Weapon { start: 3, end: 6, strength: 8 };
        file.write_all(&output_report(&Output::Triggers { left: TriggerEffect::Off, right: weapon }, bt, 1)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert_eq!(reported_effects(&mut file), [0, 2]);
        let off = Output::Triggers { left: TriggerEffect::Off, right: TriggerEffect::Off };
        file.write_all(&output_report(&off, bt, 2)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert_eq!(reported_effects(&mut file), [0, 0]);
    }
}
