//! ShojiWM's `State` and answers mapped onto the shapes the shell's
//! surfaces read, and every [`Command`] onto its method. Pure, so it is
//! tested without a compositor.

use fs_system::display::outputs::{self, Color, Output};
use fs_system::keyboard::{self, Layout};
use fs_types::{Bind, Content, IRect, Window, WindowId, Workspace, WorkspaceId};
use fs_wm_proto::{self as proto, OutputSet, method};
use serde::Serialize;
use serde_json::Value;

use crate::services::compositor::{Command, Gaps, Snapshot};

/// The console's overlay, the one the engine's rule for
/// `dev.formalshell.console` maps it to.
pub const CONSOLE_OVERLAY: &str = "formalshell-console";

/// A request without its id: the method's name and its params.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub method: &'static str,
    pub params: Option<Value>,
}

impl Call {
    pub fn bare(method: &'static str) -> Self {
        Call { method, params: None }
    }

    pub fn with(method: &'static str, params: impl Serialize) -> Self {
        Call { method, params: Some(serde_json::to_value(params).expect("a proto type always serializes")) }
    }

    pub fn request(&self, id: Option<u64>) -> proto::Request<Value> {
        proto::Request { id, method: self.method.to_owned(), params: self.params.clone() }
    }

    /// The request as its line, newline included.
    pub fn line(&self, id: Option<u64>) -> String {
        let mut text = serde_json::to_string(&self.request(id)).expect("a request always serializes");
        text.push('\n');
        text
    }
}

fn rect(r: &proto::Rect) -> Option<IRect> {
    (r.width > 0 && r.height > 0).then(|| IRect::new(r.x, r.y, r.width, r.height))
}

/// Within a pixel either way, since a fractional scale rounds the output's
/// logical size one way and the window's another.
fn fills(window: &IRect, output: &IRect) -> bool {
    [(window.x, output.x), (window.y, output.y), (window.w, output.w), (window.h, output.h)]
        .iter()
        .all(|(a, b)| (a - b).abs() <= 1)
}

pub fn snapshot(state: &proto::State) -> Snapshot {
    if state.version != proto::VERSION {
        return Snapshot::default();
    }
    let output_rect = |name: &str| {
        state.outputs.iter().find(|o| o.name == name).and_then(|o| rect(&proto::Rect { x: o.x, y: o.y, width: o.width, height: o.height }))
    };
    let mut workspaces: Vec<Workspace> = state
        .workspaces
        .iter()
        .map(|w| Workspace {
            id: WorkspaceId::new(w.id.as_str()),
            idx: w.idx,
            name: w.name.clone(),
            output: w.output.clone(),
            is_active: w.active,
            is_focused: w.focused,
            is_urgent: w.urgent,
            columns: w.columns,
            zen: w.zen.as_deref().filter(|z| !z.is_empty()).map(WindowId::new),
        })
        .collect();
    workspaces.sort_by_key(|w| w.idx);

    let (mut fullscreen, mut floating_on): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let mut covers = Vec::new();
    let (mut parked, mut overlaid) = (Vec::new(), Vec::new());
    let mut windows = Vec::with_capacity(state.windows.len());
    for w in &state.windows {
        let id = WindowId::new(w.id.as_str());
        let rect = w.rect.as_ref().and_then(rect);
        // The output a window is on screen on: its workspace's while that
        // is active there, the focused one for a shown overlay.
        let shown_on = match &w.overlay {
            Some(_) if w.shown => Some(state.focused_output.clone()),
            Some(_) => None,
            None => state.workspaces.iter().find(|ws| ws.id == w.workspace_id && ws.active).map(|ws| ws.output.clone()),
        };
        if w.overlay.is_some() {
            if w.shown { overlaid.push(id.clone()) } else { parked.push(id.clone()) }
        }
        // A fullscreen window covers its output, floating or tiled: formalwm
        // stacks both over the top layer (Hyprland keeps a floating one
        // under it). A float the size of the output covers it as a float,
        // and a tile filling the output (the bar gone) is no cover. X11
        // games float (fixed size hints), and a toast column left on the
        // overlay layer over one keeps it off direct scanout.
        if let Some(name) = shown_on.filter(|n| !n.is_empty()) {
            let borderless = w.floating && matches!((&rect, output_rect(&name)), (Some(r), Some(o)) if fills(r, &o));
            if w.fullscreen {
                covers.push((name.clone(), id.clone()));
                fullscreen.push(name);
            } else if borderless {
                covers.push((name.clone(), id.clone()));
                floating_on.push(name);
            }
        }
        windows.push(Window {
            title: w.title.clone(),
            app_id: w.app_id.clone(),
            initial_class: w.initial_app_id.clone(),
            initial_title: w.initial_title.clone(),
            pid: w.pid,
            workspace_id: WorkspaceId::new(w.workspace_id.as_str()),
            special: w.overlay.is_some(),
            xdg_tag: w.tag.clone(),
            mac_tagged: false,
            is_focused: w.focused,
            is_floating: w.floating,
            is_urgent: w.urgent,
            fullscreen: w.fullscreen,
            content: Content::of(&w.content, &w.app_id, &w.initial_app_id),
            rect,
            id,
        });
    }
    floating_on.retain(|o| !fullscreen.contains(o));
    fullscreen.extend(floating_on.iter().cloned());
    fullscreen.sort();
    fullscreen.dedup();
    floating_on.sort();
    floating_on.dedup();

    Snapshot {
        available: true,
        workspaces,
        windows,
        fullscreen_outputs: fullscreen,
        covers,
        floating_outputs: floating_on,
        focused_window_id: WindowId::new(state.focused_window_id.as_str()),
        focused_workspace_id: WorkspaceId::new(state.focused_workspace_id.as_str()),
        focused_output_name: state.focused_output.clone(),
        parked,
        overlaid,
        zen_done: 0,
    }
}

pub fn keyboard(k: &proto::Keyboard) -> Layout {
    let Some(current) = k.layouts.get(k.active) else {
        return keyboard::unavailable();
    };
    Layout { available: true, names: k.layouts.clone(), current_idx: k.active as i64, current: current.clone() }
}

pub fn gaps(c: &proto::ChromeState) -> Gaps {
    let g = c.gaps_out;
    Gaps { top: g.top, right: g.right, bottom: g.bottom, left: g.left }
}

/// `#rrggbb` or `#rrggbbaa` as sRGB 0..1, the alpha dropped.
pub fn active_border(text: &str) -> Option<[f32; 3]> {
    let hex = text.strip_prefix('#')?;
    if !matches!(hex.len(), 6 | 8) {
        return None;
    }
    let ch = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok().map(|b| f32::from(b) / 255.0);
    Some([ch(0)?, ch(2)?, ch(4)?])
}

/// The outputs a state lists, by name and box, so a change among them
/// (a hotplug, an output switched on or off) asks for `outputs.get` again.
pub fn output_key(state: &proto::State) -> Vec<(String, bool, i32, i32, i32, i32)> {
    state.outputs.iter().map(|o| (o.name.clone(), o.enabled, o.x, o.y, o.width, o.height)).collect()
}

pub fn outputs(rows: &[proto::Output]) -> Vec<Output> {
    let positive = |v: f64, fallback: f64| if v.is_finite() && v > 0.0 { v } else { fallback };
    let mapped: Vec<Output> = rows
        .iter()
        .filter(|o| !o.name.is_empty())
        .map(|o| Output {
            name: o.name.clone(),
            make: o.make.clone(),
            model: o.model.clone(),
            x: o.x.into(),
            y: o.y.into(),
            width: o.width.into(),
            height: o.height.into(),
            refresh: positive(o.refresh, 0.0),
            scale: positive(o.scale, 1.0),
            enabled: o.enabled,
            mirror_of: o.mirror_of.clone(),
            transform: o.transform.into(),
            vrr: o.vrr,
            vrr_state: wire_word(o.vrr_state),
            scanout: wire_word(o.scanout),
            tearing: wire_word(o.tearing),
            cm: o.color.cm.clone(),
            ten_bit: o.color.bitdepth == 10,
            sdr_brightness: positive(o.color.sdr_brightness, 1.0),
            sdr_saturation: positive(o.color.sdr_saturation, 1.0),
        })
        .collect();
    outputs::sort_outputs(&mapped)
}

/// An IPC state enum as the wire words it.
fn wire_word(state: impl serde::Serialize) -> String {
    serde_json::to_value(state).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

pub fn color(c: &Color) -> proto::Color {
    proto::Color { cm: c.cm.clone(), bitdepth: if c.bitdepth == 10 { 10 } else { 8 }, sdr_brightness: c.sdrbrightness, sdr_saturation: c.sdrsaturation }
}

/// The modifier names a chord is written with, as the keybinds route
/// matches them; any other name is dropped.
const MODS: [&str; 8] = ["SUPER", "CTRL", "ALT", "SHIFT", "CAPS", "MOD2", "MOD3", "MOD5"];

pub fn binds(rows: Vec<proto::Bind>) -> Vec<Bind> {
    rows.into_iter()
        .map(|b| Bind {
            mods: b.mods.iter().filter_map(|m| MODS.iter().find(|n| n.eq_ignore_ascii_case(m)).copied()).collect(),
            chord: b.chord,
            key: b.key,
            action: b.action,
            args: b.args,
            title: b.title,
            submap: String::new(),
            catchall: false,
        })
        .collect()
}

/// `binds.handOver` over `window` with the chords kept bound, or ended.
pub fn hand_over(window: Option<&WindowId>, reserved: &[String]) -> Call {
    let on = window.map(|w| proto::BindsHandOver { on: true, reserved: reserved.to_vec(), window: Some(w.as_str().to_owned()) });
    Call::with(method::BINDS_HAND_OVER, on.unwrap_or_default())
}

/// The call a command is sent as, `None` for one the engine has no
/// method for: the shell's own zen (the engine owns zen) and the re-reads,
/// since every move reaches the shell through `state.changed`. The Mac
/// hand over is the backend's, which holds it across connections.
pub fn method(command: &Command) -> Option<Call> {
    let s = |id: &WindowId| id.as_str().to_owned();
    let window = |m, id: &WindowId| Call::with(m, proto::WindowRef { id: s(id) });
    let output = |set: OutputSet| Call::with(method::OUTPUTS_SET, set);
    Some(match command {
        Command::FocusWorkspace(id) => Call::with(method::WORKSPACE_FOCUS, proto::WorkspaceFocus { id: id.as_str().to_owned() }),
        Command::FocusWorkspaceAt(idx) => Call::with(method::WORKSPACE_FOCUS_AT, proto::WorkspaceFocusAt { idx: *idx, output: None }),
        Command::FocusWindow(id) => window(method::WINDOW_FOCUS, id),
        Command::CloseWindow(id) => window(method::WINDOW_CLOSE, id),
        Command::Spawn(argv) => Call::with(method::SPAWN, proto::Spawn { argv: argv.clone(), cwd: None }),
        Command::EscapeBind { name, argv } => Call::with(method::BIND_ESCAPE, proto::BindEscape { name: (*name).to_owned(), argv: argv.clone() }),
        Command::FloatWindow(id) => Call::with(method::WINDOW_FLOAT, proto::WindowFloat { id: s(id), floating: Some(true) }),
        Command::ToggleFloating(id) => Call::with(method::WINDOW_FLOAT, proto::WindowFloat { id: s(id), floating: None }),
        Command::ToggleFullscreen(id) => window(method::WINDOW_FULLSCREEN, id),
        Command::MoveWindowTo { id, idx, output } => {
            Call::with(method::WINDOW_MOVE_TO, proto::WindowMoveTo { id: s(id), idx: *idx, output: output.clone() })
        }
        Command::SwapWindows { a, b } => Call::with(method::WINDOW_SWAP, proto::WindowSwap { a: s(a), b: s(b) }),
        Command::MoveColumn { id, before } => {
            Call::with(method::WINDOW_MOVE_COLUMN, proto::WindowMoveColumn { id: s(id), before: before.as_ref().map(s) })
        }
        Command::PlaceFloatingWindow { id, x, y, width, height } => {
            Call::with(method::WINDOW_PLACE, proto::WindowPlace { id: s(id), x: *x, y: *y, width: *width, height: *height })
        }
        Command::ParkWindow(id) => Call::with(method::OVERLAY_PARK, proto::OverlayPark { id: s(id), overlay: CONSOLE_OVERLAY.to_owned() }),
        Command::UnparkWindow(id) => window(method::OVERLAY_SHOW, id),
        Command::ZenMode { on } => Call::with(method::ZEN_SET, proto::ZenSet { id: None, on: *on }),
        Command::Overview { open } => Call::with(method::OVERVIEW_SET, proto::OverviewSet { open: *open }),
        Command::RefreshOutputs => Call::bare(method::OUTPUTS_GET),
        Command::SetOutputEnabled(name, enabled) => output(OutputSet { name: name.clone(), enabled: Some(*enabled), ..OutputSet::default() }),
        Command::SetOutputScale(name, scale) => output(OutputSet { name: name.clone(), scale: Some(*scale), ..OutputSet::default() }),
        Command::SetOutputMirror(name, source) => output(OutputSet { name: name.clone(), mirror: Some(source.clone()), ..OutputSet::default() }),
        Command::SetOutputColor(name, c) => output(OutputSet { name: name.clone(), color: Some(color(c)), ..OutputSet::default() }),
        Command::Cursor { hidden } => Call::with(method::CURSOR_HIDE, proto::CursorHide { hidden: *hidden }),
        Command::Theme(theme) => Call::with(method::THEME_SET, theme),
        Command::Exit => Call::bare(method::SESSION_EXIT),
        Command::Zen { .. } | Command::Unzen { .. } | Command::ZenSwitch { .. } | Command::ZenKeys { .. } | Command::ZenRelease | Command::RefreshWindows | Command::InputSettled => return None,
        Command::MacKeys(_) | Command::MacFocus(..) | Command::MacApp(_) | Command::TagMac(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    pub(crate) fn fixture() -> proto::State {
        serde_json::from_str(include_str!("fixture.json")).unwrap()
    }

    #[test]
    fn maps_the_contract() {
        let s = snapshot(&fixture());
        assert!(s.available);
        assert_eq!(s.focused_output_name, "Virtual-1");
        assert_eq!(s.focused_workspace_id, "ws-2");
        assert_eq!(s.focused_window_id, "tl-b");
        let ids: Vec<&str> = s.workspaces.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["ws-1", "ws-2", "ws-3"]);
        assert!(s.workspaces[1].is_focused && s.workspaces[1].is_active && s.workspaces[1].columns);
        assert!(s.workspaces[0].is_urgent && !s.workspaces[0].is_active);
        assert_eq!(s.workspaces[1].zen, Some(WindowId::new("tl-b")));
        assert_eq!(s.workspaces[0].zen, None);
        let w: Vec<&str> = s.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(w, ["tl-a", "tl-b", "tl-console", "tl-game"], "first-seen order, as sent");
        assert_eq!(s.windows[0].rect, Some(IRect::new(8, 8, 952, 1064)));
        assert!(s.windows[1].is_focused && s.windows[1].is_floating);
        assert_eq!(s.windows[2].rect, None);
        assert!(s.windows[2].special && s.windows[2].workspace_id.is_empty());
        assert_eq!(s.parked, ["tl-console"]);
        assert!(s.overlaid.is_empty());
        assert_eq!(s.windows[0].initial_class, "foot");
        assert_eq!(s.fullscreen_outputs, ["HDMI-A-1"], "the game is on the other output's active workspace");
        assert!(s.floating_outputs.is_empty());
    }

    #[test]
    fn fullscreen_and_content_come_off_the_wire() {
        let mut state = fixture();
        state.windows[0].app_id = "steam_app_1091500".into();
        state.windows[1].content = "video".into();
        let s = snapshot(&state);
        assert!(s.windows[3].fullscreen && !s.windows[1].fullscreen);
        assert_eq!(s.windows[3].content, Content::Game, "the engine's word");
        assert_eq!(s.windows[1].content, Content::Video);
        assert_eq!(s.windows[0].content, Content::Game, "no word: the app id");
        assert_eq!(s.windows[2].content, Content::None);
    }

    #[test]
    fn a_shown_overlay_is_overlaid_on_the_focused_output() {
        let mut state = fixture();
        state.windows[2].shown = true;
        let s = snapshot(&state);
        assert!(s.parked.is_empty());
        assert_eq!(s.overlaid, ["tl-console"]);
        assert!(!crate::services::compositor::is_parked(&s, &WindowId::new("tl-console")));
    }

    #[test]
    fn a_floating_fullscreen_window_covers_its_output_as_a_tiled_one_does() {
        let mut state = fixture();
        state.windows[3].fullscreen = true;
        state.windows[3].floating = true;
        let s = snapshot(&state);
        assert!(s.floating_outputs.is_empty());
        assert_eq!(s.fullscreen_outputs, ["HDMI-A-1"]);
    }

    #[test]
    fn a_float_the_size_of_its_output_covers_it_as_a_float() {
        let mut state = fixture();
        state.windows[3].fullscreen = false;
        state.windows[3].floating = true;
        state.windows[3].rect = Some(proto::Rect { x: 1920, y: 0, width: 1280, height: 720 });
        let s = snapshot(&state);
        assert_eq!(s.floating_outputs, ["HDMI-A-1"]);
        assert_eq!(s.fullscreen_outputs, ["HDMI-A-1"]);
    }

    #[test]
    fn the_tag_marks_a_mac_window() {
        let mut state = fixture();
        state.windows[0].tag = "atoll".into();
        let s = snapshot(&state);
        assert_eq!(s.windows[0].xdg_tag, "atoll");
        assert!(s.windows[0].is_mac() && !s.windows[1].is_mac());
    }

    #[test]
    fn another_version_is_unavailable() {
        let mut state = fixture();
        state.version = 2;
        assert!(!snapshot(&state).available);
    }

    #[test]
    fn keyboard_gaps_and_border() {
        let state = fixture();
        let k = keyboard(&state.keyboard);
        assert_eq!((k.available, k.current.as_str(), k.current_idx), (true, "Spanish", 1));
        assert!(!keyboard(&proto::Keyboard { layouts: vec![], active: 0 }).available);
        assert!(!keyboard(&proto::Keyboard { layouts: vec!["a".into()], active: 3 }).available);
        assert_eq!(gaps(&state.chrome), Gaps { top: 8, right: 8, bottom: 8, left: 8 });
        assert_eq!(active_border("#ff8000"), Some([1.0, 128.0 / 255.0, 0.0]));
        assert_eq!(active_border("#ff8000cc"), Some([1.0, 128.0 / 255.0, 0.0]));
        assert_eq!(active_border("ff8000"), None);
        assert_eq!(active_border("#ff80"), None);
    }

    #[test]
    fn outputs_map_disabled_ones_too() {
        let rows: Vec<proto::Output> = serde_json::from_value(json!([
            {"name": "HDMI-A-1", "make": "Dell", "model": "U2720Q", "enabled": false, "x": 0, "y": 0, "width": 0, "height": 0,
             "refresh": 0, "scale": 1, "transform": 0, "mirrorOf": "", "vrr": false, "modes": [],
             "color": {"cm": "srgb", "bitdepth": 8, "sdrBrightness": 1, "sdrSaturation": 1}},
            {"name": "eDP-1", "make": "BOE", "model": "x", "enabled": true, "x": 0, "y": 0, "width": 2880, "height": 1800,
             "refresh": 120.0, "scale": 1.5, "transform": 0, "mirrorOf": "", "vrr": true,
             "vrrState": "active", "scanout": "layerSurface", "tearing": "cursorVisible",
             "modes": [{"width": 2880, "height": 1800, "refresh": 120.0}],
             "color": {"cm": "hdr", "bitdepth": 10, "sdrBrightness": 1.2, "sdrSaturation": 0.9}}
        ]))
        .unwrap();
        let out = outputs(&rows);
        assert_eq!(out.len(), 2);
        let edp = out.iter().find(|o| o.name == "eDP-1").unwrap();
        assert!(edp.enabled && edp.ten_bit && edp.vrr);
        assert_eq!((edp.width, edp.height, edp.scale, edp.cm.as_str()), (2880, 1800, 1.5, "hdr"));
        assert_eq!(
            (edp.vrr_state.as_str(), edp.scanout.as_str(), edp.tearing.as_str()),
            ("active", "layerSurface", "cursorVisible")
        );
        let hdmi = out.iter().find(|o| o.name == "HDMI-A-1").unwrap();
        assert!(!hdmi.enabled);
        assert_eq!((hdmi.vrr_state.as_str(), hdmi.scanout.as_str()), ("off", "noCandidate"));
    }

    #[test]
    fn binds_keep_the_known_modifiers() {
        let b = binds(vec![proto::Bind {
            chord: "SUPER+SHIFT+Q".into(),
            mods: vec!["SUPER".into(), "shift".into(), "HYPER".into()],
            key: "Q".into(),
            action: "close".into(),
            args: vec![],
            title: "Close".into(),
        }]);
        assert_eq!(b[0].mods, ["SUPER", "SHIFT"]);
        assert_eq!(b[0].chord, "SUPER+SHIFT+Q");
    }

    fn wire(command: Command) -> serde_json::Value {
        let line = method(&command).expect("has a method").line(None);
        serde_json::from_str(&line).unwrap()
    }

    #[test]
    fn every_command_reaches_its_method() {
        let id = || WindowId::new("tl-a");
        assert_eq!(wire(Command::FocusWorkspace(WorkspaceId::new("ws-2"))), json!({"method": "workspace.focus", "params": {"id": "ws-2"}}));
        assert_eq!(wire(Command::FocusWorkspaceAt(3)), json!({"method": "workspace.focusAt", "params": {"idx": 3}}));
        assert_eq!(wire(Command::FloatWindow(id())), json!({"method": "window.float", "params": {"id": "tl-a", "floating": true}}));
        assert_eq!(wire(Command::ToggleFloating(id())), json!({"method": "window.float", "params": {"id": "tl-a"}}));
        assert_eq!(
            wire(Command::MoveWindowTo { id: id(), idx: 2, output: "DP-1".into() }),
            json!({"method": "window.moveTo", "params": {"id": "tl-a", "idx": 2, "output": "DP-1"}})
        );
        assert_eq!(wire(Command::MoveColumn { id: id(), before: None }), json!({"method": "window.moveColumn", "params": {"id": "tl-a"}}));
        assert_eq!(
            wire(Command::PlaceFloatingWindow { id: id(), x: 10.0, y: 20.0, width: 300.0, height: 200.0 }),
            json!({"method": "window.place", "params": {"id": "tl-a", "x": 10.0, "y": 20.0, "width": 300.0, "height": 200.0}})
        );
        assert_eq!(wire(Command::ParkWindow(id())), json!({"method": "overlay.park", "params": {"id": "tl-a", "overlay": "formalshell-console"}}));
        assert_eq!(wire(Command::UnparkWindow(id())), json!({"method": "overlay.show", "params": {"id": "tl-a"}}));
        assert_eq!(wire(Command::ZenMode { on: None }), json!({"method": "zen.set", "params": {}}));
        assert_eq!(wire(Command::Overview { open: Some(true) }), json!({"method": "overview.set", "params": {"open": true}}));
        assert_eq!(
            wire(Command::EscapeBind { name: "menu", argv: None }),
            json!({"method": "bind.escape", "params": {"name": "menu", "argv": null}})
        );
        assert_eq!(
            wire(Command::SetOutputMirror("DP-1".into(), String::new())),
            json!({"method": "outputs.set", "params": {"name": "DP-1", "mirror": ""}})
        );
        let hdr = Color { cm: "hdr".into(), bitdepth: 10, sdrbrightness: 1.2, sdrsaturation: 1.0 };
        assert_eq!(
            wire(Command::SetOutputColor("DP-1".into(), hdr)),
            json!({"method": "outputs.set", "params": {"name": "DP-1", "color": {"cm": "hdr", "bitdepth": 10, "sdrBrightness": 1.2, "sdrSaturation": 1.0}}})
        );
        assert_eq!(wire(Command::Cursor { hidden: true }), json!({"method": "cursor.hide", "params": {"hidden": true}}));
        assert_eq!(wire(Command::Exit), json!({"method": "session.exit"}));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&Call::bare(method::STATE_GET).line(Some(7))).unwrap(),
            json!({"id": 7, "method": "state.get"})
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&hand_over(Some(&id()), &["SUPER + H".into()]).line(None)).unwrap(),
            json!({"method": "binds.handOver", "params": {"on": true, "reserved": ["SUPER + H"], "window": "tl-a"}})
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&hand_over(None, &["SUPER + H".into()]).line(None)).unwrap(),
            json!({"method": "binds.handOver", "params": {"on": false, "reserved": []}})
        );
        assert!(method(&Command::ZenRelease).is_none());
        assert!(method(&Command::RefreshWindows).is_none());
    }
}
