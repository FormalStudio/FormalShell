//! What the settings say about the machine: outputs, input devices, the
//! environment, the cursor, and the session's start, reload and exit.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use formalwm_core::{
    geom::Rect as Box2,
    model::OutputGeo,
    settings::{Accel, ModeChoice, OutputFacts, OutputSettings, Pointer, Settings, Touchpad},
};
use fs_wm_proto::{self as proto, event};
use serde_json::json;
use shojiwm_rs::{
    compositor::{
        FramePacing, OutputHdr, OutputHdrMode, OutputMode, OutputPosition, OutputResolution,
    },
    prelude::*,
    runtime_input::{
        RuntimeInputAccelProfile, RuntimeInputClickMethod, RuntimeInputDeviceConfig,
        RuntimeKeyboardInputConfig, RuntimePointerInputConfig, RuntimeTouchpadInputConfig,
    },
    runtime_workspace::{
        RuntimeWorkspaceConfigUpdate, RuntimeWorkspaceEntry, RuntimeWorkspaceGroupConfig,
    },
    ssd::WaylandOutputSnapshot,
};

use crate::{
    engine::{self, Engine, enter, look_of},
    layers,
};

/// How long the cursor waits for the shell before it shows anyway.
const SHELL_WAIT_MS: f64 = 10_000.0;

/// How long the shell's layers stay at one spot of an output's `drift`.
pub(crate) const DRIFT_STEP_MS: u64 = 120_000;

/// What `outputs.set` asked for, on top of the settings.
#[derive(Clone, Debug, Default)]
pub struct OutputOverride {
    pub enabled: Option<bool>,
    pub scale: Option<f64>,
    pub mirror: Option<String>,
    pub color: Option<proto::Color>,
}

thread_local! {
    static OVERRIDES: RefCell<BTreeMap<String, OutputOverride>> = const { RefCell::new(BTreeMap::new()) };
    /// The outputs `outputs.create` made and their size in pixels: the only
    /// ones `outputs.remove` takes and `outputs.set` resizes.
    static CREATED: RefCell<BTreeMap<String, (i32, i32)>> = const { RefCell::new(BTreeMap::new()) };
    /// By output, the content of the window fullscreen on it as of the
    /// last turn, empty when nothing names it.
    static FULLSCREEN: RefCell<BTreeMap<String, String>> = const { RefCell::new(BTreeMap::new()) };
    /// By output, the settings entry it matched when its VRR was last
    /// asked for, which a change of fullscreen is read against.
    static VRR: RefCell<BTreeMap<String, OutputSettings>> = const { RefCell::new(BTreeMap::new()) };
    /// The ext-workspace model as of the last turn; its factory runs inside
    /// turns and cannot read the engine.
    static WORKSPACES: RefCell<RuntimeWorkspaceConfigUpdate> = RefCell::new(RuntimeWorkspaceConfigUpdate::default());
}

/// The settings in `dir`, refused when the files or a shortcut in them
/// cannot be read.
pub fn load_settings(dir: &Path) -> Result<Settings, String> {
    let settings = Settings::load(dir)?;
    crate::binds::check_shortcuts(&settings)?;
    Ok(settings)
}

pub fn settings_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_default()
        .join("formalwm")
}

/// The settings' `renderDevice`, read before the GPUs are opened; a
/// `SHOJI_RENDER_DEVICE` in the environment is left to win.
pub fn render_device() -> Option<String> {
    if std::env::var_os("SHOJI_RENDER_DEVICE").is_some() {
        return None;
    }
    load_settings(&settings_dir()).ok()?.render_device
}

/// `FORMALWM_START_LOCKED=1`, set by a login that asked for no password:
/// nothing is drawn until the shell has locked and been unlocked. An
/// environment variable, since the command line is the core's.
pub fn starts_locked() -> bool {
    std::env::var("FORMALWM_START_LOCKED").is_ok_and(|value| value == "1")
}

pub fn override_of(output: &str) -> OutputOverride {
    OVERRIDES.with(|overrides| overrides.borrow().get(output).cloned().unwrap_or_default())
}

/// The size `outputs.set` asks for, of an output `outputs.create` made
/// that is `now`. One of the two alone keeps the other.
fn resized(
    name: &str,
    now: Option<(i32, i32)>,
    width: Option<i32>,
    height: Option<i32>,
) -> Result<Option<(i32, i32)>, String> {
    if width.is_none() && height.is_none() {
        return Ok(None);
    }
    let Some(now) = now else {
        return Err(format!(
            "outputs.set: `{name}` is not an output outputs.create made, its size is its mode's"
        ));
    };
    let size = (width.unwrap_or(now.0), height.unwrap_or(now.1));
    if size.0 <= 0 || size.1 <= 0 {
        return Err(format!("outputs.set: {}x{} is not a size", size.0, size.1));
    }
    Ok(Some(size).filter(|size| *size != now))
}

/// A refresh rate `outputs.create` or `outputs.set` asks for.
fn refresh_rate(method: &str, refresh: Option<f64>) -> Result<Option<f64>, String> {
    match refresh {
        Some(hz) if !hz.is_finite() || hz <= 0.0 => {
            Err(format!("{method}: {hz} is not a refresh rate"))
        }
        refresh => Ok(refresh),
    }
}

pub fn override_output(request: proto::OutputSet) -> Result<(), String> {
    let now = CREATED.with(|created| created.borrow().get(&request.name).copied());
    let refresh = refresh_rate("outputs.set", request.refresh)?;
    if refresh.is_some() && now.is_none() {
        return Err(format!(
            "outputs.set: `{}` is not an output outputs.create made, its refresh rate is its mode's",
            request.name
        ));
    }
    let size = resized(&request.name, now, request.width, request.height)?;
    if let Some(size) = size.or(now.filter(|_| refresh.is_some())) {
        CREATED.with(|created| created.borrow_mut().insert(request.name.clone(), size));
        COMPOSITOR
            .output
            .resize(&request.name, size.0, size.1, refresh);
    }
    OVERRIDES.with(|overrides| {
        let mut overrides = overrides.borrow_mut();
        let entry = overrides.entry(request.name).or_default();
        if request.enabled.is_some() {
            entry.enabled = request.enabled;
        }
        if request.scale.is_some() {
            entry.scale = request.scale;
        }
        if let Some(mirror) = request.mirror {
            entry.mirror = Some(mirror).filter(|source| !source.is_empty());
        }
        if request.color.is_some() {
            entry.color = request.color;
        }
    });
    COMPOSITOR.output.reconfigure();
    Ok(())
}

/// `outputs.create`. The core puts an output no settings place to the right
/// of the others at y 0.
pub fn create_output(request: proto::OutputCreate) -> Result<String, String> {
    if request.width <= 0 || request.height <= 0 {
        return Err(format!(
            "outputs.create: {}x{} is not a size",
            request.width, request.height
        ));
    }
    let scale = request.scale.unwrap_or(1.0);
    if scale.is_nan() || scale <= 0.0 {
        return Err(format!("outputs.create: {scale} is not a scale"));
    }
    let refresh = refresh_rate("outputs.create", request.refresh)?;
    if let Some(name) = &request.name {
        let taken = COMPOSITOR.output.get(name).is_some()
            || CREATED.with(|created| created.borrow().contains_key(name));
        if name.is_empty() || taken {
            return Err(format!(
                "outputs.create: `{name}` is no name for a new output"
            ));
        }
    }
    let name = COMPOSITOR.output.create(HeadlessOutputOptions {
        name: request.name,
        width: request.width,
        height: request.height,
        scale: Some(scale),
        refresh_rate: refresh,
    });
    CREATED.with(|created| {
        let size = (request.width, request.height);
        created.borrow_mut().insert(name.clone(), size)
    });
    // Over the scale of the settings' rule for a display they do not list.
    OVERRIDES.with(|overrides| {
        overrides
            .borrow_mut()
            .entry(name.clone())
            .or_default()
            .scale = Some(scale);
    });
    Ok(name)
}

/// `outputs.remove`: only what `outputs.create` made.
pub fn remove_output(name: &str) -> Result<(), String> {
    if CREATED
        .with(|created| created.borrow_mut().remove(name))
        .is_none()
    {
        return Err(format!(
            "outputs.remove: `{name}` is not an output outputs.create made"
        ));
    }
    OVERRIDES.with(|overrides| overrides.borrow_mut().remove(name));
    COMPOSITOR.output.remove(name);
    Ok(())
}

/// Each turn's fullscreen windows, which `vrr` 2 and 3 and the pacing
/// follow. The outputs are configured again only when one's VRR turns:
/// a configure can take a modeset.
pub fn set_fullscreen(now: BTreeMap<String, String>) {
    let last = FULLSCREEN.with(|last| std::mem::replace(&mut *last.borrow_mut(), now.clone()));
    let turns = VRR.with(|entries| {
        entries.borrow().iter().any(|(name, entry)| {
            let on = |fullscreen: &BTreeMap<String, String>| {
                entry.wants_vrr(fullscreen.get(name).map(String::as_str))
            };
            on(&last) != on(&now)
        })
    });
    if turns {
        COMPOSITOR.output.reconfigure();
    }
}

/// Whether the settings ask for variable refresh on an output now. The
/// core keeps it off on a connector that cannot do it.
pub fn wants_vrr(output: &WaylandOutputSnapshot) -> bool {
    let fullscreen = FULLSCREEN.with(|last| last.borrow().get(&output.name).cloned());
    let entry = engine::settings().output_for(&facts(output)).cloned();
    let wants = entry
        .as_ref()
        .is_some_and(|entry| entry.wants_vrr(fullscreen.as_deref()));
    VRR.with(|entries| match entry {
        Some(entry) => entries.borrow_mut().insert(output.name.clone(), entry),
        None => entries.borrow_mut().remove(&output.name),
    });
    wants
}

/// Puts each output's layers where its `drift` has them now. The step is
/// the wall clock's, so a restart or a reload goes on along the path
/// instead of starting it over at the same corner.
fn apply_drift() {
    let step = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64 / DRIFT_STEP_MS);
    let settings = engine::settings();
    for output in COMPOSITOR.output.state().get_untracked().into_values() {
        let (x, y) = settings
            .output_for(&facts(&output))
            .map_or((0, 0), |entry| entry.drift_at(step));
        COMPOSITOR.output.set_layer_drift(&output.name, x, y);
    }
}

fn facts(output: &WaylandOutputSnapshot) -> OutputFacts<'_> {
    OutputFacts {
        name: &output.name,
        description: output.description.as_deref().unwrap_or_default(),
        make: output.make.as_deref().unwrap_or_default(),
        model: output.model.as_deref().unwrap_or_default(),
        serial: output.serial.as_deref().unwrap_or_default(),
    }
}

fn accel(accel: Option<Accel>) -> Option<RuntimeInputAccelProfile> {
    accel.map(|accel| match accel {
        Accel::Adaptive => RuntimeInputAccelProfile::Adaptive,
        Accel::Flat => RuntimeInputAccelProfile::Flat,
    })
}

fn pointer(pointer: &Pointer) -> RuntimePointerInputConfig {
    RuntimePointerInputConfig {
        pointer_accel: pointer.sensitivity,
        accel_profile: accel(pointer.accel),
        natural_scroll: pointer.natural_scroll,
        ..Default::default()
    }
}

fn touchpad(touchpad: &Touchpad) -> RuntimeTouchpadInputConfig {
    RuntimeTouchpadInputConfig {
        pointer_accel: touchpad.sensitivity,
        accel_profile: accel(touchpad.accel),
        natural_scroll: touchpad.natural_scroll,
        tap_to_click: touchpad.tap_to_click,
        click_method: touchpad.clickfinger.map(|clickfinger| {
            if clickfinger {
                RuntimeInputClickMethod::Clickfinger
            } else {
                RuntimeInputClickMethod::ButtonAreas
            }
        }),
        scroll_factor: touchpad.scroll_factor,
        disable_while_typing: touchpad.disable_while_typing,
        ..Default::default()
    }
}

/// Hyprland's name for a device: lower case, everything else a dash.
fn device_name(name: &str) -> String {
    name.trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Black under everything, so the session arrives out of the greeter's
/// black, a locked start included.
pub fn black_desk() {
    COMPOSITOR.output.set_clear_color(hex("#000000"));
}

pub fn setup() {
    COMPOSITOR.output.configure(|context| {
        let settings = engine::settings();
        // The lid output is off while the lid is shut, also at the start
        // and across a reload: the core keeps the switch's last report.
        let lid_shut = settings.lid_output.is_some()
            && COMPOSITOR
                .input
                .lid_switch()
                .get_untracked()
                .is_some_and(|lid| lid.closed);
        context
            .connected
            .iter()
            .map(|output| {
                let entry = settings.output_for(&facts(output));
                let over = override_of(&output.name);
                let enabled = over
                    .enabled
                    .or(entry.and_then(|entry| entry.enabled))
                    .unwrap_or(true);
                if !enabled || (lid_shut && settings.is_lid_output(&facts(output))) {
                    return (output.name.clone(), Some(OutputConfig::disabled()));
                }
                let scale = over
                    .scale
                    .or(entry.and_then(|entry| entry.scale))
                    .unwrap_or(1.0);
                let mut config = OutputConfig::extend(scale);
                let choice = entry.map_or(ModeChoice::Preferred, |entry| entry.mode());
                config.resolution = match choice {
                    ModeChoice::Preferred => None,
                    ModeChoice::Exact(mode) => Some(OutputResolution::Exact {
                        width: mode.width,
                        height: mode.height,
                        refresh_rate: mode.refresh,
                    }),
                    ModeChoice::HighRefresh => {
                        let modes: Vec<(i32, i32, f64)> = output
                            .available_modes
                            .iter()
                            .map(|mode| (mode.width, mode.height, mode.refresh_rate))
                            .collect();
                        ModeChoice::highest_refresh(&modes).map(|(width, height, hz)| {
                            OutputResolution::Exact {
                                width: width as u16,
                                height: height as u16,
                                refresh_rate: Some(hz),
                            }
                        })
                    }
                };
                if let Some([x, y]) = entry.and_then(|entry| entry.position) {
                    config.position = Some(OutputPosition::Exact { x, y });
                }
                if let Some(source) = over.mirror {
                    config.mode = Some(OutputMode::Mirror);
                    config.source = Some(source);
                }
                // `cm_auto_hdr`: SDR until a fullscreen window shows HDR
                // content, unless the shell asked for an HDR desktop.
                let hdr = over.color.is_some_and(|color| color.cm != "srgb");
                config.hdr = Some(OutputHdr::Mode(if hdr {
                    OutputHdrMode::On
                } else {
                    OutputHdrMode::Auto
                }));
                config.vrr = Some(wants_vrr(output));
                config.direct_scanout = Some(settings.direct_scanout);
                (output.name.clone(), Some(config))
            })
            .collect()
    });

    // Read at the end of every turn, after the engine's `set_fullscreen`.
    COMPOSITOR.rendering.frame_pacing_with(|output| {
        let game = FULLSCREEN.with(|last| {
            formalwm_core::model::low_latency(last.borrow().get(&output.name).map(String::as_str))
        });
        if game {
            FramePacing::LowLatency
        } else {
            FramePacing::Throughput
        }
    });

    COMPOSITOR.input.configure(|config, devices| {
        let settings = engine::settings();
        let input = &settings.input;
        config.global = Some(RuntimeInputDeviceConfig {
            keyboard: Some(RuntimeKeyboardInputConfig {
                repeat_rate: input.keyboard.repeat_rate,
                repeat_delay: input.keyboard.repeat_delay,
                layout: input.keyboard.layout.clone(),
                variant: input.keyboard.variant.clone(),
                options: input.keyboard.options.clone(),
                ..Default::default()
            }),
            pointer: Some(pointer(&input.pointer)),
            touchpad: Some(touchpad(&input.touchpad)),
        });
        for (key, device) in devices {
            if let Some(own) = input.devices.get(&device_name(&device.name)) {
                // A touchpad listed by name takes the same three values.
                config.device.insert(
                    key.clone(),
                    Some(RuntimeInputDeviceConfig {
                        keyboard: None,
                        pointer: Some(pointer(own)),
                        touchpad: Some(RuntimeTouchpadInputConfig {
                            pointer_accel: own.sensitivity,
                            accel_profile: accel(own.accel),
                            natural_scroll: own.natural_scroll,
                            ..touchpad(&input.touchpad)
                        }),
                    }),
                );
            }
        }
    });

    COMPOSITOR
        .event
        .on_lid_switch(|_| COMPOSITOR.output.reconfigure());
    set_interval(DRIFT_STEP_MS as f64, apply_drift);
    COMPOSITOR.event.on_output_change(|change| {
        apply_drift();
        let added = !change.added.is_empty();
        enter(move |engine| {
            engine.sync_outputs();
            if added {
                engine.xwayland_primary();
            }
        });
    });
    COMPOSITOR
        .event
        .on_create_layer(|_| enter(|engine| engine.sync_outputs()));
    COMPOSITOR
        .event
        .on_update_layer(|_| enter(|engine| engine.sync_outputs()));
    COMPOSITOR
        .event
        .on_destroy_layer(|_| enter(|engine| engine.sync_outputs()));

    COMPOSITOR
        .workspace
        .configure(|| WORKSPACES.with(|model| model.borrow().clone()));
    COMPOSITOR.workspace.on_activate(|request| {
        let id = request.workspace_id.clone();
        enter(move |engine| {
            if engine.model.focus_workspace(&id) {
                engine.commit();
            }
        });
    });

    COMPOSITOR.on_reload(|| engine::ask(Engine::reload));

    COMPOSITOR.on_enable(|_| {
        apply_drift();
        enter(|engine| {
            engine.sync_outputs();
            engine.xwayland_primary();
            engine.start_shell();
        });
        // Locked with no shell, the session stays dark, pointer and all.
        if !starts_locked() {
            wait_for_shell(Instant::now());
        }
    });
}

/// Shows the pointer when the shell has not come for it in time. The wall
/// clock decides: the compositor's own has no time yet when the session
/// starts, and a timer set then comes due at its first tick.
fn wait_for_shell(started: Instant) {
    let left = SHELL_WAIT_MS - started.elapsed().as_secs_f64() * 1000.0;
    if left > 0.0 {
        set_timeout(left, move || wait_for_shell(started));
        return;
    }
    enter(|engine| {
        if !engine.shell_arrived {
            engine.cursor_hidden = false;
            engine.apply_cursor();
            engine.publish();
        }
    });
}

/// The core's own control socket takes `quit`; the engine is a client of
/// it like any other. Off the compositor's thread, which is the one that
/// answers.
pub fn exit() {
    let Some(path) = std::env::var_os("SHOJIWM_SOCKET") else {
        tracing::error!("SHOJIWM_SOCKET is not set, cannot ask the compositor to quit");
        return;
    };
    // The core does not tell the config it is quitting, so nothing else
    // would take the JSON socket's file away.
    let _ = std::fs::remove_file(shojiwm_rs::ipc::default_socket_path());
    std::thread::spawn(move || {
        if let Ok(mut socket) = UnixStream::connect(path) {
            let _ = socket.write_all(b"quit\n");
            let _ = socket.read(&mut [0; 16]);
        }
    });
}

impl Engine {
    /// The model's outputs from the compositor's: their logical boxes and
    /// what the layers leave free of them.
    pub fn sync_outputs(&mut self) {
        let outputs: Vec<WaylandOutputSnapshot> = COMPOSITOR
            .output
            .state()
            .get_untracked()
            .into_values()
            .filter(|output| output.enabled)
            .collect();
        let connected: Vec<OutputFacts<'_>> = outputs.iter().map(facts).collect();
        let specs = self.settings.workspace_specs(&connected);
        let geos: Vec<OutputGeo> = outputs
            .iter()
            .filter_map(|output| {
                let entry = self.settings.output_for(&facts(output));
                let rect = COMPOSITOR.output.logical_rect(&output.name)?;
                let usable = untrack(|| COMPOSITOR.layer.usable_area(&output.name)).unwrap_or(rect);
                let boxed = |rect: Rect| Box2::new(rect.x, rect.y, rect.width, rect.height);
                Some(OutputGeo {
                    name: output.name.clone(),
                    rect: boxed(rect),
                    usable: boxed(usable),
                    scale: output.scale,
                    default_workspace: entry
                        .and_then(|entry| entry.default_workspace)
                        .map(|number| number.to_string()),
                    stack: entry.is_some_and(|entry| entry.stack),
                })
            })
            .collect();
        let same = geos.len() == self.model.outputs.len()
            && geos
                .iter()
                .zip(&self.model.outputs)
                .all(|(geo, output)| geo == &output.geo);
        if same && specs == self.specs {
            return;
        }
        self.model.set_workspaces(&specs);
        self.model.set_outputs(geos);
        self.specs = specs;
        self.commit();
        self.pip_reanchor();
    }

    /// The ext-workspace model bars read: one group per output.
    pub fn publish_workspaces(&self) {
        let model = RuntimeWorkspaceConfigUpdate {
            groups: self
                .model
                .outputs
                .iter()
                .map(|output| RuntimeWorkspaceGroupConfig {
                    id: output.geo.name.clone(),
                    outputs: vec![output.geo.name.clone()],
                    workspaces: self
                        .model
                        .stack(&output.geo.name)
                        .iter()
                        .enumerate()
                        .map(|(index, ws)| RuntimeWorkspaceEntry {
                            id: ws.id.clone(),
                            name: ws.name.clone(),
                            coordinates: vec![index as u32],
                            active: output.active == ws.id,
                            urgent: ws
                                .windows()
                                .any(|id| self.model.window(id).is_some_and(|w| w.urgent)),
                            hidden: false,
                        })
                        .collect(),
                })
                .collect(),
            ..Default::default()
        };
        WORKSPACES.with(|cell| *cell.borrow_mut() = model);
        COMPOSITOR.workspace.reconfigure();
    }

    pub fn set_theme(&mut self, theme: proto::Theme) {
        if theme == self.theme {
            return;
        }
        self.theme = theme;
        self.apply_theme();
        self.commit();
    }

    fn apply_theme(&mut self) {
        let chrome = &self.theme.chrome;
        self.signals.look.set(look_of(&self.theme));
        self.scene.set_motion(&chrome.motion);
        self.model.set_options(self.settings.options(chrome));
        layers::install(self.settings.clone(), chrome.blur);
        for win in self.windows.values() {
            win.handle
                .set_close_animation_duration(self.scene.close_ms() as u64);
            win.handle
                .state(&crate::windows::BLUR)
                .set(self.blurs(&win.effect));
        }
    }

    /// Hyprland blurs behind what is not opaque: a window the settings or
    /// its rule make translucent, unless the rule says `no_blur`.
    pub fn blurs(&self, effect: &formalwm_core::rules::Effect) -> bool {
        self.theme.chrome.blur
            && !effect.no_blur.unwrap_or(false)
            && effect.opacity.unwrap_or(self.settings.opacity) < 1.0
    }

    /// The settings that do not come through a factory.
    pub fn apply_settings(&mut self) {
        let settings = self.settings.clone();
        engine::set_settings(settings.clone());
        COMPOSITOR.output.reconfigure();
        COMPOSITOR.input.reconfigure();
        COMPOSITOR.env.apply(settings.env.clone());
        COMPOSITOR
            .cursor
            .configure(&settings.cursor.theme, settings.cursor.size);
        self.bind_keys();
        self.apply_theme();
    }

    /// Reads the settings again. A file with a mistake changes nothing.
    fn reload(&mut self) -> Result<(), String> {
        match load_settings(&self.dir) {
            Err(error) => {
                tracing::error!(%error, "the settings were refused");
                self.broadcast(event::CONFIG_FAILED, json!({ "error": error }));
                Err(error)
            }
            Ok(settings) => {
                self.settings = Rc::new(settings);
                self.apply_settings();
                self.sync_outputs();
                self.commit();
                self.broadcast(event::CONFIG_RELOADED, json!({}));
                // The compositor goes back to its own clear colour, drops
                // the cursor override and puts the layers back when it swaps
                // a config; this runs after it has.
                set_timeout(1.0, || {
                    black_desk();
                    apply_drift();
                    enter(|engine| engine.apply_cursor());
                });
                Ok(())
            }
        }
    }

    pub fn apply_cursor(&mut self) {
        let hidden = self.cursor_hidden || self.cursor_idle;
        if let Err(error) = COMPOSITOR.cursor.override_kind(hidden.then_some("none")) {
            tracing::warn!(%error, "the cursor could not be hidden");
        }
    }

    /// The pointer moved or the focus changed: over a window whose rule
    /// hides an idle pointer, the cursor goes after that long without
    /// motion.
    pub fn arm_idle_pointer(&mut self) {
        if let Some(timer) = self.idle_timer.take() {
            timer.cancel();
        }
        if std::mem::take(&mut self.cursor_idle) {
            self.apply_cursor();
        }
        let seconds = self
            .model
            .focused_window()
            .and_then(|id| self.windows.get(id))
            .and_then(|win| win.effect.idle_pointer);
        if let Some(seconds) = seconds {
            self.idle_timer = Some(set_timeout(seconds * 1000.0, || {
                enter(|engine| {
                    engine.idle_timer = None;
                    engine.cursor_idle = true;
                    engine.apply_cursor();
                })
            }));
        }
    }

    /// XWayland has no primary output until told; Proton games open on
    /// whichever it lists first. The server may not be up yet, so this
    /// tries for a while.
    fn xwayland_primary(&mut self) {
        let Some(output) = &self.settings.xwayland_primary else {
            return;
        };
        COMPOSITOR.process.spawn(crate::binds::sh(format!(
            "for _ in 1 2 3 4 5 6 7 8 9 10; do xrandr --output '{output}' --primary 2>/dev/null && break; sleep 1; done"
        )));
    }

    /// The shell's installer writes the script that brings the shell up in
    /// this session; where there is none, nothing starts.
    fn start_shell(&mut self) {
        let script = self.dir.join("formalshell-start.sh");
        if script.is_file() {
            COMPOSITOR.process.spawn(Command::exec([
                "sh".to_owned(),
                script.to_string_lossy().into_owned(),
            ]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{refresh_rate, resized};

    #[test]
    fn a_refresh_rate_is_a_positive_number_of_hertz() {
        assert_eq!(refresh_rate("outputs.create", None), Ok(None));
        assert_eq!(refresh_rate("outputs.create", Some(120.0)), Ok(Some(120.0)));
        for hz in [0.0, -60.0, f64::NAN, f64::INFINITY] {
            assert!(
                refresh_rate("outputs.set", Some(hz))
                    .unwrap_err()
                    .starts_with("outputs.set: ")
            );
        }
    }

    #[test]
    fn outputs_set_resizes_only_an_output_outputs_create_made() {
        let made = Some((800, 600));
        assert_eq!(resized("FS-1", made, None, None), Ok(None));
        assert_eq!(resized("DP-1", None, None, None), Ok(None));
        assert_eq!(
            resized("FS-1", made, Some(1280), Some(720)),
            Ok(Some((1280, 720)))
        );
        assert_eq!(
            resized("FS-1", made, Some(1280), None),
            Ok(Some((1280, 600)))
        );
        assert_eq!(resized("FS-1", made, None, Some(720)), Ok(Some((800, 720))));
        assert_eq!(resized("FS-1", made, Some(800), Some(600)), Ok(None));
        assert!(
            resized("FS-1", made, Some(0), None)
                .unwrap_err()
                .contains("0x600")
        );
        assert!(resized("FS-1", made, None, Some(-4)).is_err());
        assert!(
            resized("DP-1", None, Some(1280), None)
                .unwrap_err()
                .contains("DP-1")
        );
    }
}
