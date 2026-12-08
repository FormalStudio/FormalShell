//! The evdev interface through libc: event codes, `struct input_event`,
//! EVIOCGABS and force feedback upload, play and erase.

use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsRawFd;

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_ABS: u16 = 0x03;
pub const EV_MSC: u16 = 0x04;
pub const EV_FF: u16 = 0x15;

pub const SYN_REPORT: u16 = 0;
pub const SYN_DROPPED: u16 = 3;
pub const MSC_TIMESTAMP: u16 = 0x05;

pub const KEY_RECORD: u16 = 0xa7;
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_SOUTH: u16 = 0x130;
pub const BTN_EAST: u16 = 0x131;
pub const BTN_NORTH: u16 = 0x133;
pub const BTN_WEST: u16 = 0x134;
pub const BTN_TL: u16 = 0x136;
pub const BTN_TR: u16 = 0x137;
pub const BTN_TL2: u16 = 0x138;
pub const BTN_TR2: u16 = 0x139;
pub const BTN_SELECT: u16 = 0x13a;
pub const BTN_START: u16 = 0x13b;
pub const BTN_MODE: u16 = 0x13c;
pub const BTN_THUMBL: u16 = 0x13d;
pub const BTN_THUMBR: u16 = 0x13e;
pub const BTN_DPAD_UP: u16 = 0x220;
pub const BTN_DPAD_DOWN: u16 = 0x221;
pub const BTN_DPAD_LEFT: u16 = 0x222;
pub const BTN_DPAD_RIGHT: u16 = 0x223;
/// Elite paddles since Linux 6.12; BTN_TRIGGER_HAPPY5 to 8 before.
pub const BTN_GRIPL: u16 = 0x224;
pub const BTN_GRIPR: u16 = 0x225;
pub const BTN_GRIPL2: u16 = 0x226;
pub const BTN_GRIPR2: u16 = 0x227;
pub const BTN_TRIGGER_HAPPY5: u16 = 0x2c4;
pub const BTN_TRIGGER_HAPPY6: u16 = 0x2c5;
pub const BTN_TRIGGER_HAPPY7: u16 = 0x2c6;
pub const BTN_TRIGGER_HAPPY8: u16 = 0x2c7;

pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_Z: u16 = 0x02;
pub const ABS_RX: u16 = 0x03;
pub const ABS_RY: u16 = 0x04;
pub const ABS_RZ: u16 = 0x05;
pub const ABS_GAS: u16 = 0x09;
pub const ABS_BRAKE: u16 = 0x0a;
pub const ABS_HAT0X: u16 = 0x10;
pub const ABS_HAT0Y: u16 = 0x11;
pub const ABS_MT_SLOT: u16 = 0x2f;
pub const ABS_MT_POSITION_X: u16 = 0x35;
pub const ABS_MT_POSITION_Y: u16 = 0x36;
pub const ABS_MT_TRACKING_ID: u16 = 0x39;

pub const FF_RUMBLE: u16 = 0x50;

pub const INPUT_PROP_ACCELEROMETER: usize = 6;

/// `struct input_event` on a 64-bit kernel: two longs of time, then type,
/// code and value.
pub const EVENT_SIZE: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl Event {
    pub fn parse(b: &[u8]) -> Option<Event> {
        let b: &[u8; EVENT_SIZE] = b.get(..EVENT_SIZE)?.try_into().ok()?;
        Some(Event {
            kind: u16::from_ne_bytes([b[16], b[17]]),
            code: u16::from_ne_bytes([b[18], b[19]]),
            value: i32::from_ne_bytes([b[20], b[21], b[22], b[23]]),
        })
    }

    pub fn bytes(self) -> [u8; EVENT_SIZE] {
        let mut b = [0u8; EVENT_SIZE];
        b[16..18].copy_from_slice(&self.kind.to_ne_bytes());
        b[18..20].copy_from_slice(&self.code.to_ne_bytes());
        b[20..24].copy_from_slice(&self.value.to_ne_bytes());
        b
    }

    /// Every whole event in `buf`.
    pub fn all(buf: &[u8]) -> impl Iterator<Item = Event> + '_ {
        buf.as_chunks::<EVENT_SIZE>().0.iter().filter_map(|c| Event::parse(c))
    }
}

/// `struct input_absinfo`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AbsInfo {
    pub value: i32,
    pub minimum: i32,
    pub maximum: i32,
    pub fuzz: i32,
    pub flat: i32,
    pub resolution: i32,
}

const IOC_WRITE: u64 = 1;
const IOC_READ: u64 = 2;

const fn ioc(dir: u64, nr: u64, size: u64) -> u64 {
    (dir << 30) | (size << 16) | ((b'E' as u64) << 8) | nr
}

/// `struct ff_effect` on a 64-bit kernel: the union holds a pointer, so it
/// starts at 16 and the whole is 48 bytes.
const FF_EFFECT_SIZE: usize = 48;

pub fn absinfo(file: &File, axis: u16) -> Option<AbsInfo> {
    let mut raw = [0i32; 6];
    let request = ioc(IOC_READ, 0x40 + axis as u64, 24);
    let r = unsafe { libc::ioctl(file.as_raw_fd(), request as _, raw.as_mut_ptr()) };
    (r >= 0).then(|| AbsInfo { value: raw[0], minimum: raw[1], maximum: raw[2], fuzz: raw[3], flat: raw[4], resolution: raw[5] })
}

/// Uploads (`id` none) or updates a rumble effect; the kernel's id for it.
pub fn upload_rumble(file: &File, id: Option<i16>, strong: u16, weak: u16) -> io::Result<i16> {
    let mut effect = [0u8; FF_EFFECT_SIZE];
    effect[0..2].copy_from_slice(&FF_RUMBLE.to_ne_bytes());
    effect[2..4].copy_from_slice(&id.unwrap_or(-1).to_ne_bytes());
    effect[16..18].copy_from_slice(&strong.to_ne_bytes());
    effect[18..20].copy_from_slice(&weak.to_ne_bytes());
    let request = ioc(IOC_WRITE, 0x80, FF_EFFECT_SIZE as u64);
    let r = unsafe { libc::ioctl(file.as_raw_fd(), request as _, effect.as_mut_ptr()) };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(i16::from_ne_bytes([effect[2], effect[3]]))
}

pub fn erase(file: &File, id: i16) -> io::Result<()> {
    let request = ioc(IOC_WRITE, 0x81, std::mem::size_of::<libc::c_int>() as u64);
    let r = unsafe { libc::ioctl(file.as_raw_fd(), request as _, id as libc::c_int) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

pub fn play(mut file: &File, id: i16, on: bool) -> io::Result<()> {
    file.write_all(&Event { kind: EV_FF, code: id as u16, value: on as i32 }.bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_numbers_match_the_kernel_headers() {
        // EVIOCGABS(ABS_X), EVIOCSFF and EVIOCRMFF as linux/input.h builds them.
        assert_eq!(ioc(IOC_READ, 0x40, 24), 0x8018_4540);
        assert_eq!(ioc(IOC_WRITE, 0x80, 48), 0x4030_4580);
        assert_eq!(ioc(IOC_WRITE, 0x81, 4), 0x4004_4581);
    }

    #[test]
    fn an_event_round_trips() {
        let e = Event { kind: EV_ABS, code: ABS_RX, value: -1234 };
        assert_eq!(Event::parse(&e.bytes()), Some(e));
        let two = [e.bytes(), Event { kind: EV_SYN, code: SYN_REPORT, value: 0 }.bytes()].concat();
        assert_eq!(Event::all(&two).count(), 2);
    }
}
