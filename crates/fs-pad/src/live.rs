//! One controller's nodes read together on the calling thread until told
//! to stop: every event folded into one [`PadState`], handed on whenever a
//! reader would see it move.

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::evdev::{EVENT_SIZE, Event};
use crate::input::{self, Main, Motion, Touchpad};
use crate::{Device, PadState};

/// How long a poll waits before looking at `stop` again.
const STOP_POLL_MS: i32 = 100;

/// The smallest stick or trigger travel worth a frame.
const VISIBLE_TRAVEL: f32 = 0.01;

enum Node {
    Main(Main),
    Motion(Motion),
    Touchpad(Touchpad),
    Hid,
}

fn open(path: &Path) -> Option<File> {
    OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path).ok()
}

/// Whether `now` reads differently from `shown` at a glance: a button, a
/// finger, a trigger effect, or a stick or trigger past a hundredth. The
/// motion decoder already holds the orientation to a visible turn.
pub fn visibly_moved(shown: &PadState, now: &PadState) -> bool {
    let far = |a: f32, b: f32| (a - b).abs() >= VISIBLE_TRAVEL;
    shown.pressed != now.pressed
        || shown.trigger_effects != now.trigger_effects
        || shown.has_motion != now.has_motion
        || shown.orientation != now.orientation
        || shown.touches.iter().zip(&now.touches).any(|(a, b)| match (a, b) {
            (Some(a), Some(b)) => far(a[0], b[0]) || far(a[1], b[1]),
            (None, None) => false,
            _ => true,
        })
        || shown.triggers.iter().zip(&now.triggers).any(|(a, b)| far(*a, *b))
        || shown.sticks.iter().flatten().zip(now.sticks.iter().flatten()).any(|(a, b)| far(*a, *b))
}

/// Reads `device` until `stop` is set or its main node goes away.
/// `changed` gets the state after every batch of events, and whether a
/// reader would see it move since the last batch that did. Taking
/// `recenter` levels the model on the next motion report.
pub fn run(device: &Device, stop: &AtomicBool, recenter: &AtomicBool, mut changed: impl FnMut(&PadState, bool)) -> io::Result<()> {
    let main_file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&device.main)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", device.main.display())))?;
    let mut state = PadState::default();
    let main = Main::new(device, input::abs_of(&main_file));
    main.initial(&mut state, input::abs_of(&main_file));
    let mut nodes: Vec<(File, Node)> = vec![(main_file, Node::Main(main))];
    if let Some(f) = device.motion.as_deref().and_then(open) {
        let m = Motion::new(input::abs_of(&f));
        nodes.push((f, Node::Motion(m)));
    }
    if let Some(f) = device.touchpad.as_deref().and_then(open)
        && let Some(t) = Touchpad::new(input::abs_of(&f))
    {
        nodes.push((f, Node::Touchpad(t)));
    }
    if device.kind.is_dualsense()
        && let Some(f) = device.hidraw.as_deref().and_then(open)
    {
        nodes.push((f, Node::Hid));
    }
    let mut shown = state.clone();
    changed(&state, true);
    let mut buf = [0u8; EVENT_SIZE * 64];
    while !stop.load(Ordering::Relaxed) {
        let mut fds: Vec<libc::pollfd> = nodes.iter().map(|(f, _)| libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
        let r = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, STOP_POLL_MS) };
        if r < 0 {
            if std::io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                continue;
            }
            return Ok(());
        }
        let mut moved = false;
        for (i, (file, node)) in nodes.iter_mut().enumerate() {
            let revents = fds[i].revents;
            if revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                if matches!(node, Node::Main(_)) {
                    return Ok(());
                }
                continue;
            }
            if revents & libc::POLLIN == 0 {
                continue;
            }
            loop {
                let n = match file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) if matches!(node, Node::Main(_)) => return Ok(()),
                    Err(_) => break,
                };
                match node {
                    Node::Main(m) => Event::all(&buf[..n]).for_each(|e| moved |= m.event(&mut state, e)),
                    Node::Touchpad(t) => Event::all(&buf[..n]).for_each(|e| moved |= t.event(&mut state, e)),
                    Node::Motion(m) => {
                        let asked = recenter.load(Ordering::Relaxed);
                        let mut level = asked;
                        Event::all(&buf[..n]).for_each(|e| moved |= m.event(&mut state, e, &mut level));
                        if asked && !level {
                            let _ = recenter.compare_exchange(true, false, Ordering::Relaxed, Ordering::Relaxed);
                        }
                    }
                    Node::Hid => moved |= input::dualsense_report(&mut state, &buf[..n]),
                }
            }
        }
        if !moved {
            continue;
        }
        let visible = visibly_moved(&shown, &state);
        if visible {
            shown = state.clone();
        }
        changed(&state, visible);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Control;

    #[test]
    fn stick_jitter_moves_nothing_a_reader_sees() {
        let a = PadState::default();
        let mut b = a.clone();
        b.sticks[0][0] = 0.004;
        assert!(!visibly_moved(&a, &b));
        b.sticks[0][0] = 0.02;
        assert!(visibly_moved(&a, &b));
        let mut c = a.clone();
        c.pressed[Control::South as usize] = true;
        assert!(visibly_moved(&a, &c));
    }
}
