//! Every gamepad the kernel exposes, off sysfs, grouped by the HID (or USB
//! interface) device its event nodes hang off.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use super::evdev::{BTN_SOUTH, FF_RUMBLE, INPUT_PROP_ACCELEROMETER};
use super::{Bus, Device, Kind};

struct Node {
    event: PathBuf,
    input_dir: PathBuf,
    name: String,
    vendor: u16,
    product: u16,
    bus: u16,
}

pub fn scan() -> Vec<Device> {
    let mut groups: BTreeMap<PathBuf, Vec<Node>> = BTreeMap::new();
    let Ok(entries) = fs::read_dir("/sys/class/input") else { return Vec::new() };
    for entry in entries.flatten() {
        let file = entry.file_name();
        let Some(file) = file.to_str() else { continue };
        if !file.starts_with("event") {
            continue;
        }
        let Ok(input_dir) = fs::canonicalize(entry.path().join("device")) else { continue };
        // A HID or USB device holds its nodes as .../<device>/input/inputN. A
        // uinput pad (Steam Input, for one) has no device above it.
        let group = if input_dir.starts_with("/sys/devices/virtual/input") {
            input_dir.as_path()
        } else {
            let Some(group) = input_dir.parent().and_then(Path::parent) else { continue };
            group
        };
        let id = |f: &str| u16::from_str_radix(read(&input_dir.join("id").join(f)).trim(), 16).unwrap_or(0);
        groups.entry(group.to_owned()).or_default().push(Node {
            event: Path::new("/dev/input").join(file),
            name: read(&input_dir.join("name")).trim().to_owned(),
            vendor: id("vendor"),
            product: id("product"),
            bus: id("bustype"),
            input_dir,
        });
    }

    let leds = list("/sys/class/leds");
    let supplies = list("/sys/class/power_supply");
    let mut out = Vec::new();
    for (group, nodes) in groups {
        let Some(main) = nodes.iter().find(|n| has_bit(&read(&n.input_dir.join("capabilities/key")), BTN_SOUTH as usize)) else {
            continue;
        };
        let motion = nodes.iter().find(|n| !std::ptr::eq(*n, main) && has_bit(&read(&n.input_dir.join("properties")), INPUT_PROP_ACCELEROMETER));
        let touchpad = nodes.iter().find(|n| n.name.ends_with("Touchpad"));
        let kind = match (main.vendor, main.product) {
            (0x054c, 0x0ce6) => Kind::DualSense,
            (0x054c, 0x0df2) => Kind::DualSenseEdge,
            (0x045e, _) => Kind::Xbox,
            _ => Kind::Generic,
        };
        let inputs: Vec<String> = nodes.iter().filter_map(|n| n.input_dir.file_name()?.to_str().map(|s| format!("{s}:"))).collect();
        // DualSense LEDs are named after its input node; xpad's hang off the
        // USB device above the interface the event nodes belong to.
        let usb_device = group.parent().unwrap_or(&group);
        let owned_leds = leds
            .iter()
            .filter(|led| {
                let name = led.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                inputs.iter().any(|prefix| name.starts_with(prefix)) || (name.starts_with("xpad") && canonical_under(led, usb_device))
            })
            .cloned()
            .collect();
        let supply = supplies.iter().find(|s| canonical_under(s, &group)).and_then(|s| s.file_name()?.to_str().map(str::to_owned));
        let hidraw = fs::read_dir(group.join("hidraw")).ok().and_then(|mut d| d.next()).and_then(|e| e.ok()).map(|e| Path::new("/dev").join(e.file_name()));
        out.push(Device {
            id: group.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned(),
            kind,
            name: main.name.clone(),
            bus: match main.bus {
                0x03 => Bus::Usb,
                0x05 => Bus::Bluetooth,
                _ => Bus::Other,
            },
            main: main.event.clone(),
            motion: motion.map(|n| n.event.clone()),
            touchpad: touchpad.map(|n| n.event.clone()),
            hidraw,
            leds: owned_leds,
            supply,
            keys: read(&main.input_dir.join("capabilities/key")),
            rumble: has_bit(&read(&main.input_dir.join("capabilities/ff")), FF_RUMBLE as usize),
        });
    }
    out
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn list(dir: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    out.sort();
    out
}

fn canonical_under(link: &Path, dir: &Path) -> bool {
    fs::canonicalize(link).is_ok_and(|p| p.starts_with(dir))
}

/// sysfs bitmaps are space-separated hex longs, most significant first.
pub fn has_bit(bitmap: &str, bit: usize) -> bool {
    let words: Vec<&str> = bitmap.split_whitespace().collect();
    let index = bit / 64;
    if index >= words.len() {
        return false;
    }
    let word = u64::from_str_radix(words[words.len() - 1 - index], 16).unwrap_or(0);
    word >> (bit % 64) & 1 == 1
}

#[cfg(test)]
mod tests {
    use super::has_bit;

    #[test]
    fn bitmap_words_count_from_the_right() {
        // BTN_SOUTH (0x130) is bit 48 of the fifth 64-bit word.
        assert!(has_bit("1000000000000 0 0 0 0", 0x130));
        assert!(has_bit("1 0 0 0 0", 0x100));
        assert!(!has_bit("0 0 0 0 0", 0x130));
        assert!(has_bit("40", 6));
    }
}
