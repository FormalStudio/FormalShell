//! Game controllers as the kernel presents them: discovery off sysfs, the
//! evdev and hidraw decoding behind the controller panel, the DualSense's
//! own reports, sysfs LEDs, rumble and the gyro filter. Ported from
//! padscope. Reads and writes device nodes, so it is not one of the pure
//! crates; it holds no thread and no event loop of its own.

pub mod discover;
pub mod dualsense;
pub mod evdev;
pub mod input;
pub mod lights;
pub mod live;
pub mod math;
pub mod motion;
pub mod output;

use std::path::PathBuf;

use math::Quat;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    DualSense,
    DualSenseEdge,
    Xbox,
    Generic,
}

impl Kind {
    pub fn is_dualsense(self) -> bool {
        matches!(self, Kind::DualSense | Kind::DualSenseEdge)
    }

    pub fn family(self) -> &'static str {
        match self {
            Kind::DualSense => "DualSense",
            Kind::DualSenseEdge => "DualSense Edge",
            Kind::Xbox => "Xbox",
            Kind::Generic => "Gamepad",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Kind::DualSense => "dualsense",
            Kind::DualSenseEdge => "dualsense-edge",
            Kind::Xbox => "xbox",
            Kind::Generic => "generic",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bus {
    Usb,
    Bluetooth,
    Other,
}

impl Bus {
    pub fn label(self) -> &'static str {
        match self {
            Bus::Usb => "USB",
            Bus::Bluetooth => "Bluetooth",
            Bus::Other => "Other",
        }
    }
}

/// Every digital control either family has, named by position so one enum
/// serves both. Labels per family come from [`Control::label`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Control {
    South,
    East,
    West,
    North,
    L1,
    R1,
    L2,
    R2,
    Select,
    Start,
    Home,
    L3,
    R3,
    Up,
    Down,
    Left,
    Right,
    Touchpad,
    Mic,
    Share,
    FnLeft,
    FnRight,
    PaddleLeft,
    PaddleRight,
    PaddleLeft2,
    PaddleRight2,
}

pub const CONTROLS: usize = Control::PaddleRight2 as usize + 1;

impl Control {
    pub fn label(self, kind: Kind) -> &'static str {
        let ds = kind.is_dualsense();
        match self {
            Control::South => if ds { "Cross" } else { "A" },
            Control::East => if ds { "Circle" } else { "B" },
            Control::West => if ds { "Square" } else { "X" },
            Control::North => if ds { "Triangle" } else { "Y" },
            Control::L1 => if ds { "L1" } else { "LB" },
            Control::R1 => if ds { "R1" } else { "RB" },
            Control::L2 => if ds { "L2" } else { "LT" },
            Control::R2 => if ds { "R2" } else { "RT" },
            Control::Select => if ds { "Create" } else { "View" },
            Control::Start => if ds { "Options" } else { "Menu" },
            Control::Home => if ds { "PS" } else { "Guide" },
            Control::L3 => if ds { "L3" } else { "LS" },
            Control::R3 => if ds { "R3" } else { "RS" },
            Control::Up => "Up",
            Control::Down => "Down",
            Control::Left => "Left",
            Control::Right => "Right",
            Control::Touchpad => "Touchpad",
            Control::Mic => "Mute",
            Control::Share => "Share",
            Control::FnLeft => "Fn L",
            Control::FnRight => "Fn R",
            Control::PaddleLeft => if ds { "Back L" } else { "P3" },
            Control::PaddleRight => if ds { "Back R" } else { "P1" },
            Control::PaddleLeft2 => "P4",
            Control::PaddleRight2 => "P2",
        }
    }

    /// The controls a family physically has, in the order the button grid
    /// shows them.
    pub fn for_kind(kind: Kind) -> &'static [Control] {
        use Control::*;
        match kind {
            Kind::DualSense => &[South, East, West, North, L1, R1, L2, R2, L3, R3, Up, Down, Left, Right, Select, Start, Home, Touchpad, Mic],
            Kind::DualSenseEdge => &[
                South, East, West, North, L1, R1, L2, R2, L3, R3, Up, Down, Left, Right, Select, Start, Home, Touchpad, Mic, FnLeft, FnRight, PaddleLeft,
                PaddleRight,
            ],
            Kind::Xbox | Kind::Generic => &[
                South, East, West, North, L1, R1, L2, R2, L3, R3, Up, Down, Left, Right, Select, Start, Home, Share, PaddleRight, PaddleRight2, PaddleLeft,
                PaddleLeft2,
            ],
        }
    }
}

/// One controller's live readings.
#[derive(Clone, Debug, PartialEq)]
pub struct PadState {
    pub pressed: [bool; CONTROLS],
    /// x right, y down, each -1..1.
    pub sticks: [[f32; 2]; 2],
    pub triggers: [f32; 2],
    /// Finger positions on the touchpad, 0..1 from the top left.
    pub touches: [Option<[f32; 2]>; 2],
    /// Degrees per second around the controller's x, y and z.
    pub gyro: [f32; 3],
    /// In g.
    pub accel: [f32; 3],
    pub has_motion: bool,
    /// Body to world, with world y up and z toward the player.
    pub orientation: Quat,
    /// The effect each adaptive trigger reports running (0 none, 1
    /// feedback, 2 weapon, 3 vibration).
    pub trigger_effects: Option<[u8; 2]>,
}

impl Default for PadState {
    fn default() -> Self {
        Self {
            pressed: [false; CONTROLS],
            sticks: [[0.0; 2]; 2],
            triggers: [0.0; 2],
            touches: [None; 2],
            gyro: [0.0; 3],
            accel: [0.0; 3],
            has_motion: false,
            orientation: Quat::IDENTITY,
            trigger_effects: None,
        }
    }
}

impl PadState {
    pub fn is(&self, control: Control) -> bool {
        self.pressed[control as usize]
    }
}

/// One controller as the kernel presents it: a set of event nodes, plus the
/// hidraw, LED and battery nodes of the same HID device.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    /// The HID (or USB interface) device the nodes hang off, its sysfs
    /// name: stable while the pad stays connected.
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub bus: Bus,
    pub main: PathBuf,
    pub motion: Option<PathBuf>,
    pub touchpad: Option<PathBuf>,
    pub hidraw: Option<PathBuf>,
    pub leds: Vec<PathBuf>,
    /// The power_supply directory's name, UPower's native path for it.
    pub supply: Option<String>,
    /// The main node's key bitmap, as sysfs prints it.
    pub keys: String,
    /// Whether the main node takes FF_RUMBLE.
    pub rumble: bool,
}

impl Device {
    /// The controls to list: the family's fixed set, plus the optional ones
    /// (Share, Elite paddles) only where the driver reports them.
    pub fn controls(&self) -> Vec<Control> {
        let has = |codes: &[usize]| codes.iter().any(|c| discover::has_bit(&self.keys, *c));
        Control::for_kind(self.kind)
            .iter()
            .copied()
            .filter(|c| match c {
                Control::Share => has(&[evdev::KEY_RECORD as usize]),
                Control::PaddleRight | Control::PaddleRight2 | Control::PaddleLeft | Control::PaddleLeft2 if !self.kind.is_dualsense() => {
                    has(&[evdev::BTN_GRIPL as usize, evdev::BTN_TRIGGER_HAPPY5 as usize])
                }
                _ => true,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(kind: Kind, keys: &str) -> Device {
        Device {
            id: "x".into(),
            kind,
            name: String::new(),
            bus: Bus::Usb,
            main: PathBuf::new(),
            motion: None,
            touchpad: None,
            hidraw: None,
            leds: Vec::new(),
            supply: None,
            keys: keys.into(),
            rumble: false,
        }
    }

    #[test]
    fn optional_controls_follow_the_key_bitmap() {
        let plain = device(Kind::Xbox, "7cdb000000000000 0 0 0 0");
        let controls = plain.controls();
        assert!(!controls.contains(&Control::Share));
        assert!(!controls.contains(&Control::PaddleRight));
        // KEY_RECORD (0xa7) is bit 39 of the third word from the right.
        let share = device(Kind::Xbox, "7cdb000000000000 0 8000000000 0 0");
        assert!(share.controls().contains(&Control::Share));
        // BTN_GRIPL (0x224) is bit 36 of the ninth word.
        let elite = device(Kind::Xbox, "1000000000 0 0 0 7cdb000000000000 0 0 0 0");
        assert!(elite.controls().contains(&Control::PaddleLeft2));
        let ds = device(Kind::DualSense, "");
        assert!(ds.controls().contains(&Control::Mic));
    }
}
