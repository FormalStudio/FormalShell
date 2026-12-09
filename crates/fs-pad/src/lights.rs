//! The LED class nodes the kernel gives a controller (hid-playstation's
//! lightbar and five player LEDs, xpad's guide button ring) and the lights
//! the shell holds while set to manual.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::Device;
use crate::dualsense::MicLed;

pub struct Leds {
    lightbar: Option<PathBuf>,
    players: Vec<PathBuf>,
    guide: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LedState {
    pub color: Option<[u8; 3]>,
    pub brightness: u8,
    pub players: [Option<bool>; 5],
    pub guide: Option<u8>,
}

/// What manual lights hold, kept in the shell's state.json. Auto writes
/// nothing, and whatever a game or the kernel set stays.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Manual {
    pub manual: bool,
    pub color: [u8; 3],
    pub brightness: u8,
    pub players: [bool; 5],
    pub mic: MicLed,
    pub guide: u8,
}

impl Default for Manual {
    fn default() -> Self {
        Self { manual: false, color: [0, 90, 255], brightness: 255, players: [false, false, true, false, false], mic: MicLed::Off, guide: 255 }
    }
}

/// One change to [`Manual`], so a writer names what it changes and two
/// landing together both hold.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edit {
    Manual(bool),
    Color([u8; 3]),
    Brightness(u8),
    Players([bool; 5]),
    Mic(MicLed),
    Guide(u8),
}

impl Manual {
    pub fn edit(&mut self, edit: Edit) {
        match edit {
            Edit::Manual(on) => self.manual = on,
            Edit::Color(c) => self.color = c,
            Edit::Brightness(b) => self.brightness = b,
            Edit::Players(lit) => self.players = lit,
            Edit::Mic(mic) => self.mic = mic,
            Edit::Guide(g) => self.guide = g,
        }
    }
}

impl Leds {
    pub fn of(device: &Device) -> Leds {
        let named = |suffix: &str| device.leds.iter().find(|p| file_name(p).ends_with(suffix)).cloned();
        let mut players: Vec<PathBuf> = device.leds.iter().filter(|p| file_name(p).contains(":white:player-")).cloned().collect();
        players.sort();
        Leds { lightbar: named(":rgb:indicator"), players, guide: device.leds.iter().find(|p| file_name(p).starts_with("xpad")).cloned() }
    }

    pub fn has_lightbar(&self) -> bool {
        self.lightbar.is_some()
    }

    pub fn player_count(&self) -> usize {
        self.players.len()
    }

    pub fn has_guide(&self) -> bool {
        self.guide.is_some()
    }

    pub fn read(&self) -> LedState {
        let mut state = LedState::default();
        if let Some(bar) = &self.lightbar {
            let rgb: Vec<u8> = read(&bar.join("multi_intensity")).split_whitespace().filter_map(|v| v.parse().ok()).collect();
            if let [r, g, b] = rgb[..] {
                state.color = Some([r, g, b]);
            }
            state.brightness = read(&bar.join("brightness")).trim().parse().unwrap_or(0);
        }
        for (slot, led) in state.players.iter_mut().zip(&self.players) {
            *slot = read(&led.join("brightness")).trim().parse::<u32>().ok().map(|b| b > 0);
        }
        state.guide = self.guide.as_ref().and_then(|g| read(&g.join("brightness")).trim().parse().ok());
        state
    }

    /// Writes every light `m` names that this pad has; the first failure
    /// is the answer, the rest still tried.
    pub fn apply(&self, m: &Manual) -> io::Result<()> {
        let mut result = Ok(());
        let mut keep = |r: io::Result<()>| {
            if result.is_ok() {
                result = r;
            }
        };
        if let Some(bar) = &self.lightbar {
            keep(fs::write(bar.join("multi_intensity"), format!("{} {} {}", m.color[0], m.color[1], m.color[2])));
            keep(fs::write(bar.join("brightness"), m.brightness.to_string()));
        }
        for (led, on) in self.players.iter().zip(m.players) {
            keep(fs::write(led.join("brightness"), if on { "1" } else { "0" }));
        }
        if let Some(guide) = &self.guide {
            let max: u32 = read(&guide.join("max_brightness")).trim().parse().unwrap_or(255);
            let value = (m.guide as u32 * max + 127) / 255;
            keep(fs::write(guide.join("brightness"), value.to_string()));
        }
        result
    }
}

fn file_name(path: &Path) -> &str {
    path.file_name().and_then(|n| n.to_str()).unwrap_or_default()
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partial_record_keeps_the_defaults() {
        let m: Manual = serde_json::from_str(r#"{"manual":true,"mic":"pulse"}"#).unwrap();
        assert!(m.manual);
        assert_eq!(m.mic, MicLed::Pulse);
        assert_eq!(m.color, Manual::default().color);
    }
}
