//! The engine on a compositor with no backend, its outputs and a real
//! client connected to it, for what the rig has no hardware for: a host's
//! workspaces on their outputs, the g815's three displays matched by what
//! their EDIDs say, the touchpad's swipes and the lid.
//!
//! The session is ShojiWM's own test harness
//! (`src/shojiwm_rs/tests/common/mod.rs`), MIT, Copyright (c) 2026 bea4dev.

use std::{
    collections::HashMap,
    fs::File,
    io::{BufRead, BufReader, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    rc::Rc,
    sync::Mutex,
    time::{Duration, Instant},
};

use formalwm_core::{model::Big, rules, settings::Settings};
use fs_wm_proto as proto;
use serde_json::{Value, json};
use shojiwm_lib::{
    config::{RuntimeHdrConfig, RuntimeHdrMode, RuntimeOutputMode},
    state::ShojiWM,
    virtual_input::{
        AxisAmount, AxisFrame, VirtualAxis, VirtualButton, VirtualDevice, VirtualInput, VirtualKey,
        VirtualMotion, VirtualPinch, VirtualTouch,
    },
};
use shojiwm_rs::{
    COMPOSITOR, ConfigBuilder, RuntimeBoot,
    cli::CommonArgs,
    ssd::{GestureSwipeEventSnapshot, GestureSwipePhaseSnapshot as Phase},
};
use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, InputEvent, KeyState},
    input::keyboard::Keycode,
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{calloop::EventLoop, wayland_server::Display},
    utils::SERIAL_COUNTER,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::ObjectId,
    protocol::{
        wl_buffer, wl_compositor, wl_keyboard, wl_output, wl_region, wl_registry, wl_seat, wl_shm,
        wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
};
use wayland_protocols::xdg::{
    dialog::v1::client::{xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1},
    shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    toplevel_tag::v1::client::xdg_toplevel_tag_manager_v1::XdgToplevelTagManagerV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

use crate::engine::ask;

const HOST: &str = r#"{
  "terminal": "foot",
  "outputs": [
    { "name": "TEST-1", "defaultWorkspace": 1 },
    { "name": "TEST-2", "workspaces": [4, 8], "defaultWorkspace": 4, "vrr": 2 }
  ],
  "lidOutput": "TEST-2",
  "directScanout": false
}"#;
const WIDTH: f64 = 1024.0;
const HEIGHT: f64 = 768.0;

struct Session {
    event_loop: EventLoop<'static, ShojiWM>,
    state: ShojiWM,
    connection: Connection,
    queue: EventQueue<Client>,
    client: Client,
    registry: wl_registry::WlRegistry,
    now_ms: u64,
    files: Vec<File>,
}

/// Another client's connection, swapped into a `Session` to act.
struct Peer {
    connection: Connection,
    queue: EventQueue<Client>,
    client: Client,
    registry: wl_registry::WlRegistry,
}

/// The tests share the process's environment, so they take turns.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// A connected display: its connector, what its EDID says (make, model,
/// serial), its size and refresh in mHz.
struct Screen {
    name: &'static str,
    identity: [&'static str; 3],
    size: (i32, i32),
    refresh: i32,
}

fn test_display(name: &'static str) -> Screen {
    Screen {
        name,
        identity: ["test", "test", ""],
        size: (WIDTH as i32, HEIGHT as i32),
        refresh: 60_000,
    }
}

fn output(display: &Screen) -> Output {
    let [make, model, serial] = display.identity;
    let output = Output::new(
        display.name.into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: make.into(),
            model: model.into(),
            serial_number: serial.into(),
        },
    );
    let mode = Mode {
        size: display.size.into(),
        refresh: display.refresh,
    };
    output.change_current_state(Some(mode), None, None, None);
    output.set_preferred(mode);
    output
}

impl Session {
    /// `displays` connect in order, each right of the one before until the
    /// settings place it.
    fn new(test: &str, host: &str, displays: &[Screen]) -> Self {
        let settings = include_str!("../../example/settings.json");
        Self::with_settings(test, host, displays, settings)
    }

    fn with_settings(test: &str, host: &str, displays: &[Screen], settings: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("formalwm-headless-{}-{test}", std::process::id()));
        let (runtime, config) = (root.join("run"), root.join("config/formalwm"));
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("settings.json"), settings).unwrap();
        std::fs::write(config.join("host.json"), host).unwrap();
        // SAFETY: each test sets these under `ONE_AT_A_TIME`, before its
        // compositor's thread reads them.
        unsafe {
            std::env::set_var("XDG_RUNTIME_DIR", &runtime);
            std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        }

        let mut event_loop: EventLoop<ShojiWM> = EventLoop::try_new().unwrap();
        let display: Display<ShojiWM> = Display::new().unwrap();
        let config = ConfigBuilder::new(crate::setup)
            .name("formalwm")
            .asset_root(crate::layers::install_assets());
        let boot = RuntimeBoot::new(Box::new(config), &CommonArgs::parse(&[], &[]));
        let mut state = ShojiWM::new(&mut event_loop, display, &boot);
        let mut x = 0;
        for display in displays {
            let output = output(display);
            output.change_current_state(None, None, None, Some((x, 0).into()));
            state.create_output_global(&output);
            state.space.map_output(&output, (x, 0));
            x += display.size.0;
        }
        state.enable_initial_decoration_runtime();
        state.sync_runtime_display_state();

        let socket = UnixStream::connect(runtime.join(&state.socket_name)).unwrap();
        let connection = Connection::from_socket(socket).unwrap();
        let queue = connection.new_event_queue();
        let registry = connection.display().get_registry(&queue.handle(), ());
        let mut session = Self {
            event_loop,
            state,
            connection,
            queue,
            client: Client::default(),
            registry,
            now_ms: 1000,
            files: Vec::new(),
        };
        session.roundtrip();
        session
    }

    /// A second client on the compositor's socket.
    fn connect(&mut self) -> Peer {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").unwrap();
        let socket =
            UnixStream::connect(std::path::Path::new(&runtime).join(&self.state.socket_name))
                .unwrap();
        let connection = Connection::from_socket(socket).unwrap();
        let queue = connection.new_event_queue();
        let registry = connection.display().get_registry(&queue.handle(), ());
        let mut peer = Peer {
            connection,
            queue,
            client: Client::default(),
            registry,
        };
        self.swap(&mut peer);
        self.roundtrip();
        self.swap(&mut peer);
        peer
    }

    /// The session's calls speak for `peer` from here, and `peer` holds
    /// the client they spoke for.
    fn swap(&mut self, peer: &mut Peer) {
        std::mem::swap(&mut self.connection, &mut peer.connection);
        std::mem::swap(&mut self.queue, &mut peer.queue);
        std::mem::swap(&mut self.client, &mut peer.client);
        std::mem::swap(&mut self.registry, &mut peer.registry);
    }

    fn roundtrip(&mut self) {
        for _ in 0..5 {
            self.connection.flush().unwrap();
            self.event_loop
                .dispatch(Some(Duration::from_millis(5)), &mut self.state)
                .unwrap();
            self.state.display_handle.flush_clients().unwrap();
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            self.queue.dispatch_pending(&mut self.client).unwrap();
        }
    }

    fn bind<I>(&self, interface: &str) -> I
    where
        I: Proxy + 'static,
        Client: Dispatch<I, ()>,
    {
        self.bind_at(interface, 1)
    }

    fn bind_at<I>(&self, interface: &str, version: u32) -> I
    where
        I: Proxy + 'static,
        Client: Dispatch<I, ()>,
    {
        let name = self
            .client
            .globals
            .iter()
            .find(|(name, _)| name == interface)
            .unwrap_or_else(|| panic!("{interface} not advertised"))
            .1;
        self.registry
            .bind::<I, _, _>(name, version, &self.queue.handle(), ())
    }

    fn open(&mut self, app_id: &str) -> wl_surface::WlSurface {
        self.open_tagged(app_id, None).0
    }

    /// A window that says what it is with xdg-toplevel-tag, as Atoll's do.
    fn open_tagged(
        &mut self,
        app_id: &str,
        tag: Option<&str>,
    ) -> (wl_surface::WlSurface, xdg_toplevel::XdgToplevel) {
        let (surface, toplevel) = self.bare(app_id);
        if let Some(tag) = tag {
            self.tag(&toplevel, tag);
        }
        surface.commit();
        self.roundtrip();
        (surface, toplevel)
    }

    /// A toplevel before its first commit, for what a client says then.
    fn bare(&mut self, app_id: &str) -> (wl_surface::WlSurface, xdg_toplevel::XdgToplevel) {
        let (surface, _, toplevel) = self.shell_surface(app_id);
        (surface, toplevel)
    }

    /// `bare` with its xdg_surface, for a client that sets its window
    /// geometry.
    fn shell_surface(
        &mut self,
        app_id: &str,
    ) -> (
        wl_surface::WlSurface,
        xdg_surface::XdgSurface,
        xdg_toplevel::XdgToplevel,
    ) {
        let qh = self.queue.handle();
        let compositor: wl_compositor::WlCompositor = self.bind("wl_compositor");
        // Version 2 has the tiled states.
        let shell: xdg_wm_base::XdgWmBase = self.bind_at("xdg_wm_base", 2);
        let surface = compositor.create_surface(&qh, ());
        let xdg = shell.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.into());
        toplevel.set_title(app_id.into());
        (surface, xdg, toplevel)
    }

    /// `f` run on the engine as one of the compositor's turns: what it asks
    /// of the compositor is done before anything else happens. A bare `ask`
    /// leaves that to whatever turn comes next, which a window opening
    /// right after would then come before.
    fn turn<R>(&mut self, f: impl FnOnce(&mut crate::engine::Engine) -> Result<R, String>) -> R {
        let result = ask(f).unwrap();
        // A real turn ends with the runtime polled for what it changed; a
        // bare `ask` leaves the scheduler off unless an animation had it on.
        self.state.runtime_scheduler_enabled = true;
        self.state.refresh_window_decorations().unwrap();
        self.roundtrip();
        result
    }

    /// The commit that brings the configure, with nothing drawn.
    fn commit(&mut self, surface: &wl_surface::WlSurface) {
        surface.commit();
        self.roundtrip();
    }

    /// The size the toplevel was last configured to.
    fn configured(&mut self, toplevel: &xdg_toplevel::XdgToplevel) -> (i32, i32) {
        self.state.refresh_window_decorations().unwrap();
        self.roundtrip();
        self.client.configured[&toplevel.id()]
    }

    /// Turns the loop until the toplevel is configured to `size`: a change
    /// the engine made outside the compositor's own turns reaches it on the
    /// runtime's next poll, which runs on a timer.
    fn told(&mut self, toplevel: &xdg_toplevel::XdgToplevel, size: (i32, i32)) -> bool {
        for _ in 0..200 {
            if self.configured(toplevel) == size {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    /// Whether the toplevel's last configure told it it is tiled, on every
    /// edge or on none.
    fn tiled(&mut self, toplevel: &xdg_toplevel::XdgToplevel) -> bool {
        use xdg_toplevel::State;
        self.state.refresh_window_decorations().unwrap();
        self.roundtrip();
        let states = &self.client.states[&toplevel.id()];
        let edges = [
            State::TiledLeft,
            State::TiledRight,
            State::TiledTop,
            State::TiledBottom,
        ]
        .map(|edge| states.contains(&(edge as u32)));
        assert!(
            edges.iter().all(|&on| on == edges[0]),
            "tiled on some edges: {edges:?}"
        );
        edges[0]
    }

    /// Every animation run to its end, and the compositor told where that
    /// leaves the windows, as it is each frame of a session.
    fn caught_up(&mut self) {
        ask(|engine| {
            engine.scene.finish();
            engine.present();
            Ok(())
        })
        .unwrap();
        self.state.refresh_window_decorations().unwrap();
        self.roundtrip();
    }

    /// A window that has no title yet when it opens.
    fn untitled(&mut self, app_id: &str) -> (wl_surface::WlSurface, xdg_toplevel::XdgToplevel) {
        let qh = self.queue.handle();
        let compositor: wl_compositor::WlCompositor = self.bind("wl_compositor");
        let shell: xdg_wm_base::XdgWmBase = self.bind("xdg_wm_base");
        let surface = compositor.create_surface(&qh, ());
        let toplevel = shell
            .get_xdg_surface(&surface, &qh, ())
            .get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.into());
        surface.commit();
        self.roundtrip();
        (surface, toplevel)
    }

    /// A layer of the shell's over the whole of the first output, above
    /// every window, that leaves the keyboard alone.
    fn cover(
        &mut self,
    ) -> (
        zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        wl_surface::WlSurface,
    ) {
        let qh = self.queue.handle();
        let compositor: wl_compositor::WlCompositor = self.bind("wl_compositor");
        let shell: zwlr_layer_shell_v1::ZwlrLayerShellV1 = self.bind("zwlr_layer_shell_v1");
        let surface = compositor.create_surface(&qh, ());
        let layer = shell.get_layer_surface(
            &surface,
            None,
            zwlr_layer_shell_v1::Layer::Overlay,
            "cover".into(),
            &qh,
            (),
        );
        layer.set_anchor(zwlr_layer_surface_v1::Anchor::all());
        surface.commit();
        self.roundtrip();
        (layer, surface)
    }

    /// A window whose title is not its app id, as a browser's player has.
    fn open_titled(&mut self, app_id: &str, title: &str) -> wl_surface::WlSurface {
        let qh = self.queue.handle();
        let compositor: wl_compositor::WlCompositor = self.bind("wl_compositor");
        let shell: xdg_wm_base::XdgWmBase = self.bind("xdg_wm_base");
        let surface = compositor.create_surface(&qh, ());
        let toplevel = shell
            .get_xdg_surface(&surface, &qh, ())
            .get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.into());
        toplevel.set_title(title.into());
        surface.commit();
        self.roundtrip();
        surface
    }

    fn tag(&mut self, toplevel: &xdg_toplevel::XdgToplevel, tag: &str) {
        let tags: XdgToplevelTagManagerV1 = self.bind("xdg_toplevel_tag_manager_v1");
        tags.set_toplevel_tag(toplevel, tag.into());
    }

    /// The keys of a chord by their evdev codes, pressed in order and let
    /// go in reverse. The windows are read again after it, as a frame does.
    fn chord(&mut self, keys: &[u32]) {
        let pressed = keys.iter().map(|key| (*key, KeyState::Pressed));
        let released = keys.iter().rev().map(|key| (*key, KeyState::Released));
        for (key, state) in pressed.chain(released) {
            self.key(key, state);
        }
        self.state.refresh_window_decorations().unwrap();
        self.roundtrip();
    }

    /// One key by its evdev code, held down until it is let go.
    fn key(&mut self, key: u32, state: KeyState) {
        self.now_ms += 10;
        let event = VirtualKey {
            device: VirtualDevice {
                id: "test-keyboard".into(),
                name: "test keyboard".into(),
                keyboard: true,
            },
            time: self.now_ms,
            keycode: Keycode::new(key + 8),
            state,
            count: 1,
        };
        self.state
            .process_input_event(InputEvent::<VirtualInput>::Keyboard { event });
        self.roundtrip();
    }

    /// One scroll down by this much: wheel notches, toward the user, or a
    /// touchpad's travel in pixels.
    fn scroll_by(&mut self, source: AxisSource, amount: f64) {
        let mut frame = AxisFrame {
            source: Some(source),
            ..AxisFrame::default()
        };
        match source {
            AxisSource::Wheel => frame.add_discrete(Axis::Vertical, amount * 15.0, amount as i32),
            _ => frame.add(Axis::Vertical, amount),
        }
        self.axis(frame);
    }

    /// A wheel that reports only its steps, in 120ths of a notch, the way a
    /// high-resolution one sends its parts of a notch.
    fn wheel_steps(&mut self, v120: f64) {
        self.axis(AxisFrame {
            source: Some(AxisSource::Wheel),
            vertical: AxisAmount {
                value: None,
                v120: Some(v120),
            },
            ..AxisFrame::default()
        });
    }

    fn axis(&mut self, mut frame: AxisFrame) {
        self.now_ms += 10;
        frame.time_msec = self.now_ms as u32;
        let event = VirtualAxis {
            device: VirtualDevice {
                id: "test-pointer".into(),
                name: "test pointer".into(),
                keyboard: false,
            },
            time: self.now_ms,
            frame,
        };
        self.state
            .process_input_event(InputEvent::<VirtualInput>::PointerAxis { event });
        self.state.refresh_window_decorations().unwrap();
        self.roundtrip();
    }

    /// The keys the client was sent since the last time it was asked.
    fn typed(&mut self) -> Vec<u32> {
        self.roundtrip();
        std::mem::take(&mut self.client.keys)
    }

    /// A connection to the engine's JSON socket.
    fn socket(&self) -> BufReader<UnixStream> {
        let path = proto::socket_path(
            std::env::var("XDG_RUNTIME_DIR").ok().as_deref(),
            self.state.socket_name.to_str(),
        );
        let socket = BufReader::new(UnixStream::connect(path).unwrap());
        socket
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(5)))
            .unwrap();
        socket
    }

    /// The first message on `socket` that `wanted` accepts.
    fn message(
        &mut self,
        socket: &mut BufReader<UnixStream>,
        wanted: impl Fn(&Value) -> bool,
    ) -> Option<Value> {
        let mut line = String::new();
        for _ in 0..200 {
            self.roundtrip();
            // A read that timed out leaves what it had of the line.
            while socket.read_line(&mut line).is_ok() && line.ends_with('\n') {
                let message: Value = serde_json::from_str(&line).unwrap();
                if wanted(&message) {
                    return Some(message);
                }
                line.clear();
            }
        }
        None
    }

    /// One request on `socket` and its result.
    fn call(&mut self, socket: &mut BufReader<UnixStream>, method: &str, params: Value) -> Value {
        let request = json!({ "id": 1, "method": method, "params": params });
        writeln!(socket.get_mut(), "{request}").unwrap();
        let answer = self
            .message(socket, |message| message.get("id").is_some())
            .unwrap_or_else(|| panic!("{method}: no answer"));
        assert!(answer.get("error").is_none(), "{method}: {answer}");
        answer["result"].clone()
    }

    /// Gives a window something under the pointer: without a buffer the
    /// compositor has no surface of it to find there.
    fn draw(&mut self, surface: &wl_surface::WlSurface, width: i32, height: i32) {
        let qh = self.queue.handle();
        let shm: wl_shm::WlShm = self.bind("wl_shm");
        let stride = width * 4;
        let path = std::env::temp_dir().join(format!(
            "formalwm-headless-{}-shm-{}",
            std::process::id(),
            self.files.len()
        ));
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        file.set_len((stride * height) as u64).unwrap();
        let pool = shm.create_pool(file.as_fd(), stride * height, &qh, ());
        let buffer =
            pool.create_buffer(0, width, height, stride, wl_shm::Format::Argb8888, &qh, ());
        self.files.push(file);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage(0, 0, width, height);
        surface.commit();
        self.roundtrip();
        self.state.refresh_window_decorations().unwrap();
        // A backend hands a new window the keyboard it asked for once it
        // has painted it, and there is none here.
        self.state.pending_initial_focus_window_ids.clear();
        self.state
            .update_keyboard_focus(SERIAL_COUNTER.next_serial());
        self.roundtrip();
    }

    /// A layer across the top of the first output that takes the keyboard.
    fn layer(
        &mut self,
    ) -> (
        zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        wl_surface::WlSurface,
    ) {
        let qh = self.queue.handle();
        let compositor: wl_compositor::WlCompositor = self.bind("wl_compositor");
        let shell: zwlr_layer_shell_v1::ZwlrLayerShellV1 = self.bind("zwlr_layer_shell_v1");
        let surface = compositor.create_surface(&qh, ());
        let layer = shell.get_layer_surface(
            &surface,
            None,
            zwlr_layer_shell_v1::Layer::Top,
            "launcher".into(),
            &qh,
            (),
        );
        layer.set_anchor(
            zwlr_layer_surface_v1::Anchor::Top
                | zwlr_layer_surface_v1::Anchor::Left
                | zwlr_layer_surface_v1::Anchor::Right,
        );
        layer.set_size(0, 40);
        layer.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive);
        surface.commit();
        self.roundtrip();
        (layer, surface)
    }

    /// A mouse moved by this much.
    fn pointer_by(&mut self, dx: f64, dy: f64) {
        self.now_ms += 10;
        let event = VirtualMotion {
            device: VirtualDevice {
                id: "test-pointer".into(),
                name: "test pointer".into(),
                keyboard: false,
            },
            time: self.now_ms,
            dx,
            dy,
        };
        self.state
            .process_input_event(InputEvent::<VirtualInput>::PointerMotion { event });
        self.roundtrip();
    }

    fn pointer(&self) -> (f64, f64) {
        let at = self.state.seat.get_pointer().unwrap().current_location();
        (at.x, at.y)
    }

    fn pointer_to(&mut self, x: f64, y: f64) {
        let (from_x, from_y) = self.pointer();
        self.pointer_by(x - from_x, y - from_y);
    }

    /// The left button pressed and let go where the pointer is.
    fn click(&mut self) {
        for state in [ButtonState::Pressed, ButtonState::Released] {
            self.press(state);
        }
        self.state.refresh_window_decorations().unwrap();
        self.roundtrip();
    }

    fn button(&mut self, state: ButtonState) {
        self.press(state);
        self.state.refresh_window_decorations().unwrap();
        self.roundtrip();
    }

    fn press(&mut self, state: ButtonState) {
        self.now_ms += 10;
        let event = VirtualButton {
            device: VirtualDevice {
                id: "test-pointer".into(),
                name: "test pointer".into(),
                keyboard: false,
            },
            time: self.now_ms,
            button: 0x110,
            state,
        };
        self.state
            .process_input_event(InputEvent::<VirtualInput>::PointerButton { event });
        self.roundtrip();
    }

    /// Turns the loop until `done`: what a timer of the engine's does is
    /// not there on the turn that set it.
    fn until(&mut self, done: impl Fn() -> bool) -> bool {
        for _ in 0..200 {
            if done() {
                return true;
            }
            self.roundtrip();
        }
        done()
    }

    /// One touchpad event on the first output, through the compositor's
    /// door to its config.
    fn swipe(&mut self, phase: Phase, fingers: u32, total: (f64, f64), velocity: (f64, f64)) {
        thread_local! {
            static LAST: std::cell::Cell<(f64, f64)> = const { std::cell::Cell::new((0.0, 0.0)) };
        }
        let last = if phase == Phase::Begin {
            (0.0, 0.0)
        } else {
            LAST.get()
        };
        LAST.set(total);
        self.now_ms += 16;
        let event = GestureSwipeEventSnapshot {
            phase,
            fingers,
            position: None,
            delta_x: total.0 - last.0,
            delta_y: total.1 - last.1,
            total_x: total.0,
            total_y: total.1,
            velocity_x: velocity.0,
            velocity_y: velocity.1,
            output_name: Some("TEST-1".into()),
            device: None,
            timestamp: self.now_ms,
        };
        // Done as the compositor's input does: what the turn asked of it
        // happens before anything else.
        let invocation = self
            .state
            .config_runtime
            .gesture_swipe(&event, self.now_ms)
            .unwrap();
        self.state
            .handle_runtime_pointer_move_invocation(invocation);
    }

    /// A whole swipe: down, across `total` in two moves, up at `velocity`.
    fn swiped(&mut self, fingers: u32, total: (f64, f64), velocity: (f64, f64)) {
        self.swipe(Phase::Begin, fingers, (0.0, 0.0), (0.0, 0.0));
        self.swipe(
            Phase::Update,
            fingers,
            (total.0 * 0.1, total.1 * 0.1),
            (0.0, 0.0),
        );
        self.swipe(Phase::Update, fingers, total, (0.0, 0.0));
        self.swipe(Phase::End, fingers, total, velocity);
    }
}

/// One configure a toplevel was sent: its size and states.
type Configure = ((i32, i32), Vec<u32>);

#[derive(Default)]
struct Client {
    globals: Vec<(String, u32)>,
    /// The evdev codes of the keys pressed on its keyboard.
    keys: Vec<u32>,
    /// The size each toplevel was last configured to; 0x0 leaves it to
    /// the client.
    configured: HashMap<ObjectId, (i32, i32)>,
    /// The states of each toplevel's last configure.
    states: HashMap<ObjectId, Vec<u32>>,
    /// Every configure each toplevel was sent, in order.
    log: HashMap<ObjectId, Vec<Configure>>,
    /// The last word on its shortcuts inhibitor: true for `active`.
    inhibitor: Option<bool>,
    /// Each bound output's name.
    outputs: HashMap<ObjectId, String>,
    /// Each surface's enters (true) and leaves of bound outputs, by name.
    entered: HashMap<ObjectId, Vec<(bool, String)>>,
}

impl Dispatch<wl_surface::WlSurface, ()> for Client {
    fn event(
        client: &mut Self,
        surface: &wl_surface::WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let (entered, output) = match event {
            wl_surface::Event::Enter { output } => (true, output),
            wl_surface::Event::Leave { output } => (false, output),
            _ => return,
        };
        let name = client
            .outputs
            .get(&output.id())
            .cloned()
            .unwrap_or_default();
        client
            .entered
            .entry(surface.id())
            .or_default()
            .push((entered, name));
    }
}

impl Dispatch<wl_output::WlOutput, ()> for Client {
    fn event(
        client: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            client.outputs.insert(output.id(), name);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Client {
    fn event(
        client: &mut Self,
        toplevel: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } = event
        {
            client.configured.insert(toplevel.id(), (width, height));
            let states = states
                .as_chunks::<4>()
                .0
                .iter()
                .map(|state| u32::from_ne_bytes(*state))
                .collect::<Vec<u32>>();
            client
                .log
                .entry(toplevel.id())
                .or_default()
                .push(((width, height), states.clone()));
            client.states.insert(toplevel.id(), states);
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Client {
    fn event(
        client: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key {
            key,
            state: wayland_client::WEnum::Value(wl_keyboard::KeyState::Pressed),
            ..
        } = event
        {
            client.keys.push(key);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        client: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            client.globals.push((interface, name));
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Client {
    fn event(
        _: &mut Self,
        shell: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            shell.pong(serial);
        }
    }
}

macro_rules! ignore_events {
    ($($proxy:ty),*) => {$(
        impl Dispatch<$proxy, ()> for Client {
            fn event(_: &mut Self, _: &$proxy, _: <$proxy as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
    )*};
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(
        _: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
        }
    }
}

ignore_events!(
    wl_compositor::WlCompositor,
    wl_region::WlRegion,
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
    XdgToplevelTagManagerV1,
    XdgWmDialogV1,
    XdgDialogV1,
    ZwpKeyboardShortcutsInhibitManagerV1,
    wl_seat::WlSeat,
    zwlr_layer_shell_v1::ZwlrLayerShellV1
);

impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for Client {
    fn event(
        client: &mut Self,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        event: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        client.inhibitor = Some(matches!(
            event,
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active
        ));
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for Client {
    fn event(
        _: &mut Self,
        layer: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_layer_surface_v1::Event::Configure { serial, .. } = event {
            layer.ack_configure(serial);
        }
    }
}

fn state() -> proto::State {
    ask(|engine| Ok(engine.state())).unwrap()
}

fn stack(state: &proto::State, output: &str) -> Vec<String> {
    let mut stack: Vec<&proto::Workspace> = state
        .workspaces
        .iter()
        .filter(|ws| ws.output == output)
        .collect();
    stack.sort_by_key(|ws| ws.idx);
    stack.iter().map(|ws| ws.id.clone()).collect()
}

/// Lands what is still moving: nothing draws frames here.
fn settle() {
    ask(|engine| {
        engine.scene.finish();
        Ok(())
    })
    .unwrap();
}

/// Turns the loop until the engine has looked at where the compositor put
/// the keyboard for the focus it asked for, which it does on a timer.
fn keyboard_settled(session: &mut Session) {
    let looked = || ask(|engine| Ok(!engine.focus_pending)).unwrap();
    assert!(session.until(looked), "the engine looked at the keyboard");
}

/// A lone tile on one output with its right border pressed and dragged
/// 100 px out, the button still down.
fn border_dragged(test: &str) -> Session {
    let mut session = Session::new(test, HOST, &[test_display("TEST-1")]);
    let surface = session.open("a");
    session.draw(&surface, 400, 300);
    session.state.refresh_window_decorations().unwrap();
    session.roundtrip();
    settle();
    let a = tile_rect("a");
    session.pointer_to(f64::from(a.x + a.width + 2), f64::from(a.y + a.height / 2));
    session.button(ButtonState::Pressed);
    session.pointer_by(100.0, 0.0);
    assert!(held("1"), "the border press started a resize");
    session
}

fn tile_rect(app_id: &str) -> proto::Rect {
    let seen = state();
    let window = seen.windows.iter().find(|w| w.app_id == app_id).unwrap();
    window.rect.unwrap()
}

fn held(workspace: &'static str) -> bool {
    ask(move |engine| {
        Ok(engine
            .model
            .workspace(workspace)
            .unwrap()
            .tape
            .held
            .is_some())
    })
    .unwrap()
}

fn scroll(workspace: &'static str) -> (f64, f64) {
    ask(move |engine| {
        let model = engine.model.workspace(workspace).unwrap().tape.scroll;
        Ok((model, engine.scene.scroll_of(workspace)))
    })
    .unwrap()
}

#[test]
fn a_float_placed_across_a_seam_enters_both_outputs() {
    use crate::windows::OUTPUTS;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new(
        "seam",
        HOST,
        &[test_display("TEST-1"), test_display("TEST-2")],
    );
    session.pointer_to(100.0, 100.0);
    let surface = session.open("seam");
    session.draw(&surface, 480, 320);
    session.caught_up();
    let id = id_of_app("seam");
    let float = id.clone();
    session.turn(move |engine| {
        engine.model.set_floating(&float, Some(true));
        engine.commit();
        Ok(())
    });
    session.caught_up();
    let outputs = |id: &str| {
        let id = id.to_string();
        ask(move |engine| {
            let win = engine.windows.get(&id).ok_or("not a window")?;
            Ok(win.handle.state(&OUTPUTS).get_untracked())
        })
        .unwrap()
    };
    let mut socket = session.socket();
    let public = ask(|engine| Ok(engine.public(&id))).unwrap();
    // Its middle past the seam: it goes to TEST-2 and still enters TEST-1.
    let request = json!({ "id": public, "x": WIDTH - 200.0, "y": 100, "width": 480, "height": 320 });
    session.call(&mut socket, proto::method::WINDOW_PLACE, request);
    session.caught_up();
    assert_eq!(look(&id).output, "TEST-2");
    assert_eq!(
        outputs(&id),
        Some(vec!["TEST-2".to_string(), "TEST-1".to_string()])
    );
    // Wholly on TEST-1 again: that one alone.
    let request = json!({ "id": public, "x": 100, "y": 100, "width": 480, "height": 320 });
    session.call(&mut socket, proto::method::WINDOW_PLACE, request);
    session.caught_up();
    assert_eq!(look(&id).output, "TEST-1");
    assert_eq!(outputs(&id), Some(vec!["TEST-1".to_string()]));
}

#[test]
fn a_workspace_bind_onto_another_output_takes_the_pointer_there() {
    const SUPER: u32 = 125;
    const FOUR: u32 = 5;
    const EIGHT: u32 = 9;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new(
        "warp",
        HOST,
        &[test_display("TEST-1"), test_display("TEST-2")],
    );
    session.pointer_to(100.0, 100.0);
    session.chord(&[SUPER, FOUR]);
    let seen = state();
    assert_eq!(
        (
            seen.focused_workspace_id.as_str(),
            seen.focused_output.as_str()
        ),
        ("4", "TEST-2")
    );
    assert_eq!(session.pointer(), (WIDTH * 1.5, HEIGHT / 2.0));
    // On the output that has the focus, the pointer stays where it is.
    session.pointer_to(1100.0, 100.0);
    session.chord(&[SUPER, EIGHT]);
    assert_eq!(state().focused_workspace_id, "8");
    assert_eq!(session.pointer(), (1100.0, 100.0));

    // A workspace with windows: the pointer goes to the middle of the one
    // last focused there, as under Hyprland's binds:workspace_center_on 1.
    session.open("left");
    session.open("right");
    ask(|engine| {
        let left = engine.model.windows.iter().find(|w| w.app_id == "left");
        let left = left.map(|w| w.id.clone()).ok_or("no left")?;
        engine.model.focus_window(&left);
        engine.commit();
        Ok(())
    })
    .unwrap();
    // Crossing to the first output takes the output.
    session.pointer_to(100.0, 100.0);
    assert_eq!(state().focused_output, "TEST-1");
    session.chord(&[SUPER, EIGHT]);
    let seen = state();
    assert_eq!(seen.focused_output, "TEST-2");
    let middle = |app: &str| {
        let rect = seen.windows.iter().find(|w| w.app_id == app).unwrap();
        let rect = rect.rect.as_ref().unwrap();
        (
            f64::from(rect.x) + f64::from(rect.width) / 2.0,
            f64::from(rect.y) + f64::from(rect.height) / 2.0,
        )
    };
    let (left, right) = (middle("left"), middle("right"));
    assert!(left.0 < right.0, "two columns side by side");
    let at = session.pointer();
    assert!(
        (at.0 - left.0).abs() <= 1.0 && (at.1 - left.1).abs() <= 1.0,
        "the pointer at {at:?}, the left window's middle at {left:?}"
    );

    // A focus bind on the same output leaves the pointer where it is.
    const H: u32 = 35;
    const L: u32 = 38;
    session.chord(&[SUPER, L]);
    let seen = state();
    let focused = seen
        .windows
        .iter()
        .find(|w| w.focused)
        .map(|w| w.app_id.clone());
    assert_eq!(focused.as_deref(), Some("right"));
    assert_eq!(session.pointer(), at);

    // Already over the window the focus goes to, the pointer stays put.
    let rect = seen.windows.iter().find(|w| w.app_id == "left").unwrap();
    let rect = rect.rect.as_ref().unwrap();
    let inside = (f64::from(rect.x) + 10.0, f64::from(rect.y) + 10.0);
    session.pointer_to(inside.0, inside.1);
    session.chord(&[SUPER, H]);
    let focused = state()
        .windows
        .into_iter()
        .find(|w| w.focused)
        .map(|w| w.app_id);
    assert_eq!(focused.as_deref(), Some("left"));
    assert_eq!(session.pointer(), inside);
}

#[test]
fn a_window_closing_mid_move_leaves_the_overview_its_input() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("move-closed", HOST, &[test_display("TEST-1")]);
    session.open("stays");
    let (tab, toplevel) = session.open_tagged("tab", None);
    session.draw(&tab, 400, 300);
    // The compositor reports no end for a move whose window is gone: a
    // tab dropped into another window's strip.
    ask(|engine| {
        let id = engine.model.windows.last().map(|w| w.id.clone());
        engine.hold.window_drag = id;
        Ok(())
    })
    .unwrap();
    toplevel.destroy();
    tab.destroy();
    session.roundtrip();
    let grabbed = ask(|engine| {
        let held = engine.hold.window_drag.clone();
        engine.set_overview(Some(true));
        Ok((held, engine.overview.grab.is_some()))
    })
    .unwrap();
    assert_eq!(grabbed, (None, true));
}

#[test]
fn a_turn_that_panics_leaves_the_next_one_a_whole_engine() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("panicked", HOST, &[test_display("TEST-1")]);
    let stays = session.open("stays");
    session.draw(&stays, 400, 300);
    session.open("lost");
    let lost = id_of_app("lost");
    let put_off = Rc::new(std::cell::Cell::new(false));
    let ran = put_off.clone();
    let answer = ask(move |engine| -> Result<(), String> {
        crate::engine::enter(move |_| ran.set(true));
        engine.windows.remove(&lost);
        panic!("a turn that fails part way");
    });
    assert_eq!(
        answer,
        Err("panicked: a turn that fails part way".to_owned())
    );
    assert!(!put_off.get(), "what the failed turn put off is dropped");
    let left = ask(|engine| {
        let ids: Vec<String> = engine
            .model
            .windows
            .iter()
            .map(|w| w.app_id.clone())
            .collect();
        let drawn = engine.scene.frame().len();
        Ok((ids, drawn))
    })
    .unwrap();
    assert_eq!(
        left,
        (vec!["stays".to_owned()], 1),
        "the model and the scene agree"
    );
    let next = Rc::new(std::cell::Cell::new(false));
    let ran = next.clone();
    crate::engine::enter(move |_| crate::engine::enter(move |_| ran.set(true)));
    assert!(next.get(), "the next turn runs what it puts off");
    session.open("next");
    assert_eq!(state().windows.len(), 2);
}

#[test]
fn a_window_names_its_client() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("pid", HOST, &[test_display("TEST-1")]);
    let surface = session.open("a");
    session.draw(&surface, 400, 300);
    session.state.refresh_window_decorations().unwrap();
    session.roundtrip();
    let window = state()
        .windows
        .into_iter()
        .find(|w| w.app_id == "a")
        .unwrap();
    assert_eq!(window.pid, i64::from(std::process::id()));
    let report = crate::gpu::get().unwrap();
    assert_ne!(report["windows"][0]["reason"], "no client recorded");
}

#[test]
fn a_wheel_notch_in_the_overview_walks_one_workspace() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("overview-wheel", HOST, &[test_display("TEST-1")]);
    for app in ["one", "two", "three", "four"] {
        session.open(app);
    }
    ask(|engine| {
        let ids: Vec<String> = engine.model.windows.iter().map(|w| w.id.clone()).collect();
        for (id, workspace) in ids[1..].iter().zip(["2", "3", "4"]) {
            engine.model.move_to_workspace(id, workspace, false);
        }
        engine.model.focus_workspace("1");
        engine.commit();
        engine.set_overview(Some(true));
        Ok(())
    })
    .unwrap();
    session.pointer_to(100.0, 100.0);
    let mut seen = Vec::new();
    session.scroll_by(AxisSource::Wheel, 1.0);
    seen.push(state().focused_workspace_id);
    session.scroll_by(AxisSource::Wheel, 1.0);
    seen.push(state().focused_workspace_id);
    session.scroll_by(AxisSource::Wheel, -1.0);
    seen.push(state().focused_workspace_id);
    // A high-resolution wheel's notch in eight parts.
    for _ in 0..8 {
        session.wheel_steps(15.0);
    }
    seen.push(state().focused_workspace_id);
    // Two fingers: 30 px walks nothing, 10 more walks one.
    session.scroll_by(AxisSource::Finger, 30.0);
    seen.push(state().focused_workspace_id);
    session.scroll_by(AxisSource::Finger, 10.0);
    seen.push(state().focused_workspace_id);
    assert_eq!(seen, ["2", "3", "2", "3", "3", "4"]);
    assert!(state().overview);
}

#[test]
fn super_and_the_wheel_take_one_workspace_a_turn() {
    const SUPER: u32 = 125;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new(
        "wheel",
        HOST,
        &[test_display("TEST-1"), test_display("TEST-2")],
    );
    for app in ["one", "two", "three"] {
        session.open(app);
    }
    ask(|engine| {
        let ids: Vec<String> = engine.model.windows.iter().map(|w| w.id.clone()).collect();
        engine.model.move_to_workspace(&ids[1], "2", false);
        engine.model.move_to_workspace(&ids[2], "3", false);
        engine.commit();
        Ok(())
    })
    .unwrap();
    session.pointer_to(100.0, 100.0);
    // Hyprland's binds:scroll_event_delay: the scrolls of the 300 ms after
    // one the binds took go to the window.
    let delay = || std::thread::sleep(Duration::from_millis(320));
    let mut seen = Vec::new();
    enum Turn {
        Wheel(f64),
        Steps(f64),
        Fingers(f64),
    }
    let mut turn = |session: &mut Session, kind: Turn| {
        match kind {
            Turn::Wheel(notches) => session.scroll_by(AxisSource::Wheel, notches),
            Turn::Steps(v120) => session.wheel_steps(v120),
            Turn::Fingers(pixels) => session.scroll_by(AxisSource::Finger, pixels),
        }
        seen.push(state().focused_workspace_id);
    };
    session.key(SUPER, KeyState::Pressed);
    turn(&mut session, Turn::Wheel(1.0));
    turn(&mut session, Turn::Wheel(1.0));
    delay();
    turn(&mut session, Turn::Wheel(1.0));
    delay();
    // Eighths of a notch as smooth amounts with no steps: one workspace,
    // the portable's.
    for _ in 0..8 {
        turn(&mut session, Turn::Wheel(0.125));
    }
    delay();
    // A high-resolution wheel's notch, eight events of 15/120 and no
    // amount: one workspace, round to the first.
    for _ in 0..8 {
        turn(&mut session, Turn::Steps(15.0));
    }
    delay();
    // Two fingers bind nothing, and start the delay as a wheel does.
    turn(&mut session, Turn::Fingers(40.0));
    turn(&mut session, Turn::Wheel(1.0));
    delay();
    turn(&mut session, Turn::Wheel(-1.0));
    session.key(SUPER, KeyState::Released);
    let mut expected = vec!["2", "2", "3"];
    expected.extend(["4"; 8]);
    expected.extend(["1"; 8]);
    expected.extend(["1", "1", "4"]);
    assert_eq!(seen, expected);
    assert_eq!(state().focused_output, "TEST-2");
}

/// Every way the focus moves on a workspace in zen moves zen with it: the
/// owner's binds, the socket's `window.focus` (the shell's switcher, as an
/// activation is), a click, a window opening and the zen window closing.
#[test]
fn zen_goes_with_the_focus() {
    const SUPER: u32 = 125;
    const Z: u32 = 44;
    const H: u32 = 35;
    const J: u32 = 36;
    const K: u32 = 37;
    const L: u32 = 38;
    const COMMA: u32 = 51;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new(
        "zen",
        HOST,
        &[test_display("TEST-1"), test_display("TEST-2")],
    );
    let row = |app: &str| {
        state()
            .windows
            .into_iter()
            .find(|window| window.app_id == app)
            .unwrap_or_else(|| panic!("no {app}"))
    };
    let zen = |workspace: &str| {
        let seen = state();
        let id = seen
            .workspaces
            .iter()
            .find(|ws| ws.id == workspace)?
            .zen
            .clone()?;
        seen.windows
            .into_iter()
            .find(|window| window.id == id)
            .map(|window| window.app_id)
    };
    let focused = || {
        state()
            .windows
            .into_iter()
            .find(|window| window.focused)
            .map(|window| window.app_id)
    };
    let both = || (focused(), zen("1"));
    let on = |app: &str| (Some(app.to_owned()), Some(app.to_owned()));

    let mut surfaces = HashMap::new();
    for app in ["one", "two", "three"] {
        surfaces.insert(app, session.open(app));
    }
    for app in ["one", "two", "three"] {
        settle();
        let rect = row(app).rect.unwrap();
        session.draw(&surfaces[app], rect.width, rect.height);
    }
    session.chord(&[SUPER, H]);
    session.chord(&[SUPER, Z]);
    assert_eq!(both(), on("two"), "zen on two");

    // H and L walk the columns, zen going along.
    session.chord(&[SUPER, L]);
    assert_eq!(both(), on("three"));
    session.chord(&[SUPER, H]);
    assert_eq!(both(), on("two"));
    session.chord(&[SUPER, H]);
    assert_eq!(both(), on("one"));
    settle();
    let zen_rect = row("one").rect.unwrap();
    let two = row("two").rect.unwrap();
    assert!(
        two.x >= WIDTH as i32,
        "two went back to its column, off the right: {two:?}"
    );

    // K and J walk a stack.
    session.chord(&[SUPER, Z]);
    assert_eq!(zen("1"), None);
    session.chord(&[SUPER, L]);
    session.chord(&[SUPER, L]);
    session.chord(&[SUPER, COMMA]);
    assert_eq!(
        row("three").column,
        row("two").column,
        "three in two's column"
    );
    session.chord(&[SUPER, Z]);
    assert_eq!(both(), on("three"));
    session.chord(&[SUPER, K]);
    assert_eq!(both(), on("two"));
    session.chord(&[SUPER, J]);
    assert_eq!(both(), on("three"));

    // The shell's switcher and an activation go through window.focus.
    let mut shell = session.socket();
    session.call(
        &mut shell,
        proto::method::WINDOW_FOCUS,
        json!({ "id": row("one").id }),
    );
    assert_eq!(both(), on("one"));

    // A float opened in zen has the keyboard over the zen window; a click
    // goes from one to the other and zen stays.
    let preview = session.open("org.gnome.NautilusPreviewer");
    session.draw(&preview, 300, 200);
    settle();
    assert!(row("org.gnome.NautilusPreviewer").floating);
    assert_eq!(
        both(),
        (
            Some("org.gnome.NautilusPreviewer".into()),
            Some("one".into())
        )
    );
    session.pointer_to(f64::from(zen_rect.x) + 20.0, f64::from(zen_rect.y) + 20.0);
    session.click();
    assert_eq!(both(), on("one"), "a click on the zen window");
    let float = row("org.gnome.NautilusPreviewer").rect.unwrap();
    session.pointer_to(
        f64::from(float.x + float.width / 2),
        f64::from(float.y + float.height / 2),
    );
    session.click();
    assert_eq!(
        both(),
        (
            Some("org.gnome.NautilusPreviewer".into()),
            Some("one".into())
        ),
        "a click on the float"
    );

    // A tile opening takes zen.
    let (four, toplevel) = session.open_tagged("four", None);
    session.draw(&four, 400, 300);
    assert_eq!(both(), on("four"));

    // The zen window closing hands zen to the tile the focus goes to.
    toplevel.destroy();
    four.destroy();
    session.roundtrip();
    let next = focused().unwrap();
    assert_ne!(next, "four");
    assert_eq!(zen("1"), Some(next.clone()), "zen went to {next}");

    // The other output's workspace is not in zen, and the focus there
    // leaves this one's zen as it is.
    ask(|engine| {
        engine.model.focus_workspace("4");
        engine.commit();
        Ok(())
    })
    .unwrap();
    session.open("away");
    assert_eq!(focused().as_deref(), Some("away"));
    assert_eq!(zen("4"), None);
    assert!(zen("1").is_some());
}

#[test]
fn a_border_drag_whose_grab_is_taken_away_lets_the_view_go() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = border_dragged("border-taken");
    // What a session lock does to the grab (`take_pointer_from_clients`): it
    // is unset with the button still down, and no release follows.
    let pointer = session.state.seat.get_pointer().unwrap();
    pointer.unset_grab(&mut session.state, SERIAL_COUNTER.next_serial(), 0);
    assert!(session.until(|| !held("1")), "the hold went with the grab");
    settle();
    let a = tile_rect("a");
    assert!(
        (2 * a.x + a.width - WIDTH as i32).abs() <= 1,
        "centred again: {a:?}"
    );
    session.button(ButtonState::Released);
}

#[test]
fn a_border_drag_let_go_eases_into_place() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = border_dragged("border-eased");
    session.button(ButtonState::Released);
    assert!(session.until(|| !held("1")));
    let animating = ask(|engine| Ok(engine.scene.animating())).unwrap();
    assert!(animating, "the recentring is animated, not jumped to");
}

#[test]
fn two_outputs_and_the_touchpad() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new(
        "two",
        HOST,
        &[test_display("TEST-1"), test_display("TEST-2")],
    );

    // The host's workspaces on their outputs, each showing its default.
    let seen = state();
    assert_eq!(stack(&seen, "TEST-1"), ["1", "2", "3", "5", "6", "7", "9"]);
    assert_eq!(stack(&seen, "TEST-2"), ["4", "8"]);
    let active = |seen: &proto::State, output: &str| {
        seen.workspaces
            .iter()
            .find(|ws| ws.output == output && ws.active)
            .map(|ws| ws.id.clone())
    };
    assert_eq!(active(&seen, "TEST-1").as_deref(), Some("1"));
    assert_eq!(active(&seen, "TEST-2").as_deref(), Some("4"));
    assert_eq!(seen.focused_output, "TEST-1");

    // Four half columns on a tape two wide: the last one in view.
    for app in ["one", "two", "three", "four"] {
        let surface = session.open(app);
        session.draw(&surface, 400, 300);
    }
    let seen = state();
    assert!(seen.windows.iter().all(|window| window.workspace_id == "1"));
    let column = WIDTH / 2.0 - 4.0;
    settle();
    assert_eq!(scroll("1"), (2.0 * column, 2.0 * column));

    // Three fingers sideways: the tape is under them, pixel for pixel.
    session.swipe(Phase::Begin, 3, (0.0, 0.0), (0.0, 0.0));
    session.swipe(Phase::Update, 3, (10.0, 0.0), (0.0, 0.0));
    session.swipe(Phase::Update, 3, (300.0, 2.0), (0.0, 0.0));
    assert_eq!(scroll("1"), (2.0 * column - 300.0, 2.0 * column - 300.0));
    // Let go at rest: it settles on a column and the focus is in view.
    session.swipe(Phase::End, 3, (300.0, 2.0), (0.0, 0.0));
    let (rest, _) = scroll("1");
    assert_eq!(rest % column, 0.0, "the tape rests on a column's edge");
    let seen = state();
    let focused = seen.windows.iter().find(|window| window.focused).unwrap();
    let rect = focused.rect.as_ref().unwrap();
    assert!(rect.x >= 0 && rect.x + rect.width <= WIDTH as i32);
    settle();

    // A fling carries: three fingers flicked right take the tape to its start.
    session.swiped(3, (40.0, 0.0), (2500.0, 0.0));
    assert_eq!(scroll("1").0, 0.0);
    assert!(state().windows.iter().find(|w| w.focused).unwrap().column <= 1);
    settle();

    // Three fingers up: the stack follows the fingers, and a flick walks
    // past the neighbour.
    session.swipe(Phase::Begin, 3, (0.0, 0.0), (0.0, 0.0));
    session.swipe(Phase::Update, 3, (0.0, -10.0), (0.0, 0.0));
    session.swipe(Phase::Update, 3, (3.0, -384.0), (0.0, 0.0));
    let held = ask(|engine| Ok(engine.scene.stack_of("TEST-1"))).unwrap();
    assert_eq!(held, 0.5);
    session.swipe(Phase::End, 3, (3.0, -384.0), (0.0, -3000.0));
    let seen = state();
    assert_eq!(seen.focused_workspace_id, "3");
    assert_eq!(active(&seen, "TEST-2").as_deref(), Some("4"));
    settle();
    // Down again, slowly: one workspace back.
    session.swiped(3, (0.0, 500.0), (0.0, 0.0));
    assert_eq!(state().focused_workspace_id, "2");
    settle();

    // Four fingers up open the overview under the fingers, down closes it.
    session.swipe(Phase::Begin, 4, (0.0, 0.0), (0.0, 0.0));
    session.swipe(Phase::Update, 4, (0.0, -10.0), (0.0, 0.0));
    session.swipe(Phase::Update, 4, (0.0, -192.0), (0.0, 0.0));
    let (progress, held, open) = ask(|engine| {
        let overview = &engine.overview;
        Ok((overview.progress.value(), overview.held, overview.open))
    })
    .unwrap();
    assert_eq!((progress, held, open), (0.5, true, false));
    session.swipe(Phase::Update, 4, (0.0, -250.0), (0.0, 0.0));
    session.swipe(Phase::End, 4, (0.0, -250.0), (0.0, 0.0));
    assert!(state().overview);
    // With the overview open three fingers sideways leave the tape alone.
    let before = scroll("2");
    session.swiped(3, (200.0, 0.0), (0.0, 0.0));
    assert_eq!(scroll("2"), before);
    session.swiped(4, (0.0, 300.0), (0.0, 0.0));
    assert!(!state().overview);

    // A rule's workspace lives on the second output: the window opens
    // there and the view follows it.
    let slack = session.open("Slack");
    session.draw(&slack, 400, 300);
    let seen = state();
    let slack = seen.windows.iter().find(|w| w.app_id == "Slack").unwrap();
    assert_eq!(slack.workspace_id, "4");
    assert_eq!(seen.focused_output, "TEST-2");
    assert_eq!(seen.focused_workspace_id, "4");
    let rect = slack.rect.as_ref().unwrap();
    assert!(rect.x >= WIDTH as i32, "the window is on the second output");

    // An empty workspace in view: the keyboard leaves the window it was on.
    let keyboard = |session: &Session| session.state.window_keyboard_focus.is_some();
    let go = |workspace: &'static str| {
        ask(|engine| {
            engine.model.focus_workspace(workspace);
            engine.commit();
            Ok(())
        })
        .unwrap();
    };
    assert!(keyboard(&session), "Slack has the keyboard");
    go("8");
    session.roundtrip();
    assert!(!keyboard(&session), "nothing in view, nobody has it");
    go("4");
    session.roundtrip();
    assert!(
        keyboard(&session),
        "back on Slack's workspace, Slack has it"
    );

    // A window sent away without the view following gives the keyboard up,
    // and a layer that had it in between hands it to nobody: the workspace
    // the window went to stays out of view.
    let slack = ask(|engine| Ok(engine.model.focused_window().cloned())).unwrap();
    let slack = slack.expect("Slack is focused");
    let send = |workspace: &'static str, follow: bool| {
        let id = slack.clone();
        ask(move |engine| {
            let moved = engine.model.move_to_workspace(&id, workspace, follow);
            engine.commit();
            moved.then_some(()).ok_or("not moved".into())
        })
        .unwrap();
    };
    let typing = |session: &Session| {
        let keyboard = session.state.seat.get_keyboard();
        keyboard
            .and_then(|keyboard| keyboard.current_focus())
            .is_some()
    };
    let shown = || active(&state(), "TEST-2");
    send("8", false);
    session.roundtrip();
    assert_eq!(shown().as_deref(), Some("4"));
    assert!(!keyboard(&session), "sent away, it gives the keyboard up");
    let (layer, surface) = session.layer();
    assert!(typing(&session), "the layer takes the keyboard");
    layer.destroy();
    surface.destroy();
    session.roundtrip();
    assert!(!typing(&session), "the layer gone, nobody has it");
    assert_eq!(
        shown().as_deref(),
        Some("4"),
        "and no workspace is shown for it"
    );
    // The compositor giving it the keyboard all the same shows nothing:
    // the engine hears of it and takes the keyboard back.
    let id = slack.clone();
    ask(move |engine| {
        engine.windows[&id].handle.focus();
        Ok(())
    })
    .unwrap();
    session.roundtrip();
    assert!(keyboard(&session));
    let id = slack.clone();
    ask(move |engine| {
        let window = engine.windows[&id].handle;
        engine.focused(window);
        Ok(())
    })
    .unwrap();
    session.roundtrip();
    assert_eq!(shown().as_deref(), Some("4"));
    assert!(!keyboard(&session), "out of view, it keeps no keyboard");
    send("4", true);
    session.roundtrip();
    assert!(keyboard(&session), "back in view, it has the keyboard");

    // `binds.list`: the shell's Escape is a row while it is bound.
    let escapes = || {
        ask(|engine| {
            let binds = engine.binds_list().into_iter();
            Ok(binds
                .filter(|bind| bind.key == "Escape" && bind.mods.is_empty())
                .collect::<Vec<_>>())
        })
        .unwrap()
    };
    let escape = |argv: Option<&'static str>| {
        ask(move |engine| {
            match argv {
                Some(argv) => engine.escapes.insert("card".into(), vec![argv.into()]),
                None => engine.escapes.remove("card"),
            };
            engine.bind_escapes();
            Ok(())
        })
        .unwrap();
    };
    assert_eq!(escapes(), []);
    escape(Some("true"));
    let listed = escapes();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (listed[0].action.as_str(), &listed[0].args[..]),
        ("spawn", &["true".to_string()][..])
    );
    escape(None);
    assert_eq!(escapes(), []);

    // Black under everything, and again after a reload, on which the
    // compositor goes back to its own colour.
    let black = [0.0, 0.0, 0.0, 1.0];
    assert_eq!(session.state.clear_color, black);
    session.state.reload_decoration_runtime();
    for _ in 0..40 {
        session.roundtrip();
        if session.state.clear_color == black {
            break;
        }
    }
    assert_eq!(session.state.clear_color, black);

    // `directScanout` false: the core is told to composite every frame.
    let configs = &session.state.runtime_output_configs;
    let scanout = |name: &str| configs.get(name).and_then(|config| config.direct_scanout);
    assert_eq!(
        (scanout("TEST-1"), scanout("TEST-2")),
        (Some(false), Some(false))
    );

    // Flipped in the host file, a reload reaches the live outputs, both ways.
    let host = std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap())
        .join("formalwm/host.json");
    for (from, to) in [(false, true), (true, false)] {
        let text = std::fs::read_to_string(&host).unwrap();
        let flipped = text.replace(
            &format!("\"directScanout\": {from}"),
            &format!("\"directScanout\": {to}"),
        );
        assert_ne!(flipped, text);
        std::fs::write(&host, flipped).unwrap();
        session.state.reload_decoration_runtime();
        let both = |session: &Session| {
            let configs = &session.state.runtime_output_configs;
            let scanout = |name: &str| configs.get(name).and_then(|config| config.direct_scanout);
            (scanout("TEST-1"), scanout("TEST-2"))
        };
        for _ in 0..40 {
            session.roundtrip();
            if both(&session) == (Some(to), Some(to)) {
                break;
            }
        }
        assert_eq!(
            both(&session),
            (Some(to), Some(to)),
            "after a reload to {to}"
        );
    }
    let configs = &session.state.runtime_output_configs;

    // `cm_auto_hdr`: every output is SDR until fullscreen HDR content.
    let auto = Some(RuntimeHdrConfig::Mode(RuntimeHdrMode::Auto));
    assert_eq!(
        configs.get("TEST-1").and_then(|config| config.hdr.clone()),
        auto
    );

    // `vrr` 2: asked of the core only while a window is fullscreen there.
    let vrr = |session: &Session| {
        let config = session.state.runtime_output_configs.get("TEST-2");
        config.and_then(|config| config.vrr)
    };
    let toggle = || {
        ask(|engine| {
            let id = engine.model.focused_window().cloned().ok_or("no focus")?;
            engine.toggle_fullscreen(&id);
            Ok(())
        })
        .unwrap();
    };
    // `outputs.get` carries both the ask and what the core made of it: an
    // output with no connector cannot do VRR.
    let mut shell = session.socket();
    let row = |session: &mut Session, shell: &mut BufReader<UnixStream>, name: &str| {
        let rows = session.call(shell, proto::method::OUTPUTS_GET, Value::Null);
        let rows: Vec<proto::Output> = serde_json::from_value(rows).unwrap();
        rows.into_iter().find(|row| row.name == name).unwrap()
    };
    // The row as it reads once `want` accepts it, or after 40 turns.
    let settled = |session: &mut Session,
                   shell: &mut BufReader<UnixStream>,
                   name: &str,
                   want: &dyn Fn(&proto::Output) -> bool| {
        let mut seen = row(session, shell, name);
        for _ in 0..40 {
            if want(&seen) {
                break;
            }
            session.roundtrip();
            seen = row(session, shell, name);
        }
        seen
    };
    let vrr_row = |session: &mut Session,
                   shell: &mut BufReader<UnixStream>,
                   want: (bool, proto::VrrState)| {
        let row = settled(session, shell, "TEST-2", &|row| {
            (row.vrr, row.vrr_state) == want
        });
        (row.vrr, row.vrr_state)
    };
    let off = (false, proto::VrrState::Off);
    let asked = (true, proto::VrrState::NotCapable);
    assert_eq!(vrr(&session), Some(false));
    assert_eq!(vrr_row(&mut session, &mut shell, off), off);
    toggle();
    session.roundtrip();
    assert_eq!(vrr(&session), Some(true), "fullscreen, vrr is asked for");
    assert_eq!(vrr_row(&mut session, &mut shell, asked), asked);
    toggle();
    session.roundtrip();
    assert_eq!(vrr(&session), Some(false));
    assert_eq!(vrr_row(&mut session, &mut shell, off), off);

    // An output made at 120 Hz runs at 120 Hz, and `outputs.set` changes
    // its rate in place.
    session.call(
        &mut shell,
        proto::method::OUTPUTS_CREATE,
        json!({ "name": "FAST", "width": 1920, "height": 1080, "refresh": 120 }),
    );
    let mode = |session: &mut Session, shell: &mut BufReader<UnixStream>, hz: f64| {
        let row = settled(session, shell, "FAST", &|row| row.refresh == hz);
        (row.width, row.height, row.refresh)
    };
    assert_eq!(mode(&mut session, &mut shell, 120.0), (1920, 1080, 120.0));
    session.call(
        &mut shell,
        proto::method::OUTPUTS_SET,
        json!({ "name": "FAST", "refresh": 75 }),
    );
    assert_eq!(mode(&mut session, &mut shell, 75.0), (1920, 1080, 75.0));
    session.call(
        &mut shell,
        proto::method::OUTPUTS_REMOVE,
        json!({ "name": "FAST" }),
    );
    session.roundtrip();
    drop(shell);

    // A window its rule confines the pointer to keeps it for as long as it
    // has the keyboard.
    let surface = session.open("Minecraft 1.21");
    settle();
    session.roundtrip();
    let game = state()
        .windows
        .iter()
        .find(|window| window.app_id == "Minecraft 1.21")
        .and_then(|window| window.rect)
        .unwrap();
    session.draw(&surface, game.width, game.height);
    settle();
    session.roundtrip();
    session.state.refresh_window_decorations().unwrap();
    let right = f64::from(game.x + game.width);
    let (x, y) = session.pointer();
    session.pointer_by(
        f64::from(game.x + game.width / 2) - x,
        f64::from(game.y + game.height / 2) - y,
    );
    session.pointer_by(4000.0, 0.0);
    let (x, _) = session.pointer();
    assert!(
        x < right && x > right - 2.0,
        "the pointer at {x} is not held at the edge at {right}"
    );
    let other = session.open("other");
    session.draw(&other, 400, 300);
    settle();
    session.roundtrip();
    session.pointer_by(4000.0, 0.0);
    let (x, _) = session.pointer();
    assert!(
        x > right,
        "the pointer at {x} is still held, without the keyboard"
    );

    // The dynamic cursor: stretched along its way at speed, as it is at
    // rest, and never shaped while it is hidden.
    let shaped = |session: &Session| session.state.config_cursor_transform;
    ask(|engine| {
        engine.cursor_hidden = false;
        Ok(())
    })
    .unwrap();
    session.pointer_by(-600.0, 0.0);
    let mut seen = None;
    for _ in 0..40 {
        session.pointer_by(-12.0, 0.0);
        seen = seen.or(shaped(&session));
    }
    let seen = seen.expect("at speed the cursor is shaped");
    assert!(seen.scale_x > 1.0 && seen.scale_y < 1.0, "{seen:?}");
    assert_eq!((seen.rotate, seen.scale_axis.abs()), (0.0, 180.0));
    for _ in 0..200 {
        if shaped(&session).is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        session.roundtrip();
    }
    assert_eq!(shaped(&session), None, "at rest it is drawn as it is");
    ask(|engine| {
        engine.cursor_hidden = true;
        Ok(())
    })
    .unwrap();
    for _ in 0..40 {
        session.pointer_by(12.0, 0.0);
        assert_eq!(shaped(&session), None, "a hidden cursor is not shaped");
    }

    // A window's xdg-toplevel-tag is in its row, and follows the client.
    let native = session.open("native");
    session.draw(&native, 400, 300);
    let (mac, toplevel) = session.open_tagged("mac", Some("atoll-mac"));
    session.draw(&mac, 400, 300);
    settle();
    session.roundtrip();
    session.state.refresh_window_decorations().unwrap();
    let row = |app: &str| {
        let seen = state();
        seen.windows
            .into_iter()
            .find(|window| window.app_id == app)
            .unwrap()
    };
    assert_eq!(row("mac").tag, "atoll-mac");
    assert_eq!(row("native").tag, "");
    let mut listener = session.socket();
    session.tag(&toplevel, "atoll-mac-sheet");
    session.roundtrip();
    session.state.refresh_window_decorations().unwrap();
    let told = session.message(&mut listener, |message| {
        message["event"] == proto::event::STATE_CHANGED
            && message["payload"]["windows"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["tag"] == "atoll-mac-sheet"))
    });
    assert!(told.is_some(), "the new tag is broadcast");
    assert_eq!(row("mac").tag, "atoll-mac-sheet");
    drop(listener);

    // `binds.handOver`: the Mac window is handed the Super chords while it
    // has the keyboard. Until then Super+Z is the zen bind and the window
    // never sees the Z.
    const SUPER: u32 = 125;
    const Z: u32 = 44;
    const H: u32 = 35;
    const L: u32 = 38;
    let seat: wl_seat::WlSeat = session.bind("wl_seat");
    seat.get_keyboard(&session.queue.handle(), ());
    session.roundtrip();
    let zen = || {
        let seen = state();
        let focused = seen.workspaces.into_iter().find(|ws| ws.focused);
        focused.and_then(|ws| ws.zen).is_some()
    };
    let handed = || state().hand_over.map(|held| (held.window, held.active));
    assert!(row("mac").focused);
    session.typed();
    session.chord(&[SUPER, Z]);
    assert!(zen(), "the bind ran");
    assert_eq!(session.typed(), [SUPER]);
    session.chord(&[SUPER, Z]);
    assert!(!zen());
    session.typed();

    let mut shell = session.socket();
    let reserved = json!(["SUPER + H", "super+l"]);
    session.call(
        &mut shell,
        proto::method::BINDS_HAND_OVER,
        json!({ "on": true, "reserved": reserved, "window": row("mac").id }),
    );
    assert_eq!(handed(), Some((row("mac").id, true)));
    let wire = session.call(&mut shell, proto::method::STATE_GET, Value::Null);
    assert_eq!(wire["handOver"]["reserved"], reserved);
    assert_eq!(wire["handOver"]["active"], json!(true));
    let tags: Vec<&Value> = wire["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|window| &window["tag"])
        .filter(|tag| *tag != "")
        .collect();
    assert_eq!(tags, ["atoll-mac-sheet"]);
    session.chord(&[SUPER, Z]);
    assert!(!zen(), "the chord is the window's, the bind is off the key");
    assert_eq!(session.typed(), [SUPER, Z]);

    // A reserved chord is still the bind's. It moves the focus, and with
    // the keyboard on another window every bind is back.
    session.chord(&[SUPER, H]);
    assert!(row("native").focused);
    assert_eq!(session.typed(), [SUPER]);
    assert_eq!(handed(), Some((row("mac").id, false)));
    session.chord(&[SUPER, Z]);
    assert!(zen(), "over the other window the bind runs");
    session.chord(&[SUPER, Z]);
    assert!(!zen());
    assert_eq!(session.typed(), [SUPER, SUPER]);

    // It holds over the window it was asked for: the keyboard back on it,
    // its chords are its own again without another word from the shell.
    session.chord(&[SUPER, L]);
    assert!(row("mac").focused);
    assert_eq!(handed(), Some((row("mac").id, true)));
    session.typed();
    session.chord(&[SUPER, Z]);
    assert!(!zen());
    assert_eq!(session.typed(), [SUPER, Z]);

    // Not while a layer has the keyboard, and not under the overview.
    let (layer, surface) = session.layer();
    session.roundtrip();
    assert_eq!(handed(), Some((row("mac").id, false)));
    layer.destroy();
    surface.destroy();
    session.roundtrip();
    assert_eq!(handed(), Some((row("mac").id, true)));
    let overview = |open: bool| {
        ask(move |engine| {
            engine.set_overview(Some(open));
            Ok(())
        })
        .unwrap();
    };
    overview(true);
    assert_eq!(handed(), Some((row("mac").id, false)));
    overview(false);
    session.roundtrip();
    assert_eq!(handed(), Some((row("mac").id, true)));

    // Another list over the same window binds the keys again.
    session.call(
        &mut shell,
        proto::method::BINDS_HAND_OVER,
        json!({ "on": true, "reserved": ["SUPER + Z"] }),
    );
    session.typed();
    session.chord(&[SUPER, Z]);
    assert!(zen(), "reserved now, it is the bind's");
    session.chord(&[SUPER, Z]);
    assert!(!zen());
    assert_eq!(session.typed(), [SUPER, SUPER]);

    // The shell asks out with the window it sees focused, not the one held.
    session.call(
        &mut shell,
        proto::method::BINDS_HAND_OVER,
        json!({ "on": false, "window": row("native").id }),
    );
    assert_eq!(handed(), None);

    // The connection that asked is gone: so is the hand-over, and the
    // binds are on the keys again.
    session.call(
        &mut shell,
        proto::method::BINDS_HAND_OVER,
        json!({ "on": true, "reserved": [] }),
    );
    assert_eq!(handed(), Some((row("mac").id, true)));
    drop(shell);
    for _ in 0..200 {
        session.roundtrip();
        if handed().is_none() {
            break;
        }
    }
    assert_eq!(handed(), None, "the shell died over the window");
    session.typed();
    session.chord(&[SUPER, Z]);
    assert!(zen(), "the bind is back");
    session.chord(&[SUPER, Z]);
    assert!(!zen());
    assert_eq!(session.typed(), [SUPER, SUPER]);

    // The window closing ends it too.
    let mut shell = session.socket();
    session.call(
        &mut shell,
        proto::method::BINDS_HAND_OVER,
        json!({ "on": true }),
    );
    assert_eq!(handed(), Some((row("mac").id, true)));
    toplevel.destroy();
    mac.destroy();
    session.roundtrip();
    assert_eq!(handed(), None);
    drop(shell);

    // A window holding a shortcuts inhibitor is handed every key but the
    // locked binds and SUPER+Escape, which turns the inhibitor off and on.
    const ESC: u32 = 1;
    const VOLUME_UP: u32 = 115;
    let inhibited = || {
        ask(|engine| Ok(engine.taking() == Some(formalwm_core::handover::Taken::Inhibit))).unwrap()
    };
    assert!(row("native").focused);
    let inhibits: ZwpKeyboardShortcutsInhibitManagerV1 =
        session.bind("zwp_keyboard_shortcuts_inhibit_manager_v1");
    let inhibitor = inhibits.inhibit_shortcuts(&native, &seat, &session.queue.handle(), ());
    session.roundtrip();
    session.state.refresh_window_decorations().unwrap();
    session.roundtrip();
    assert!(inhibited());
    assert_eq!(session.client.inhibitor, Some(true), "active at once");
    session.typed();
    session.chord(&[SUPER, Z]);
    assert!(!zen(), "the bind is off the key");
    assert_eq!(session.typed(), [SUPER, Z]);
    session.chord(&[VOLUME_UP]);
    assert!(session.typed().is_empty(), "a locked bind takes its key");
    session.chord(&[SUPER, ESC]);
    assert_eq!(session.client.inhibitor, Some(false));
    assert!(!inhibited());
    assert_eq!(session.typed(), [SUPER]);
    session.chord(&[SUPER, Z]);
    assert!(zen(), "the bind is back");
    session.chord(&[SUPER, Z]);
    assert!(!zen());
    session.chord(&[SUPER, ESC]);
    assert_eq!(session.client.inhibitor, Some(true));
    assert!(inhibited());
    // Not under the overview, and not once the inhibitor is gone.
    overview(true);
    assert!(!inhibited());
    overview(false);
    session.roundtrip();
    assert!(inhibited());
    inhibitor.destroy();
    session.roundtrip();
    session.state.refresh_window_decorations().unwrap();
    session.roundtrip();
    assert!(!inhibited());
    session.typed();
    session.chord(&[SUPER, Z]);
    assert!(zen(), "the bind is back");
    session.chord(&[SUPER, Z]);
    assert!(!zen());
    assert_eq!(session.typed(), [SUPER, SUPER]);

    // The keyboard is where the model has the focus, and the model where
    // the keyboard is. Two windows nobody has used yet, the newer one with
    // the keyboard.
    let older = session.open("older");
    let newer = session.open("newer");
    for (surface, app) in [(&older, "older"), (&newer, "newer")] {
        settle();
        let rect = row(app).rect.unwrap();
        session.draw(surface, rect.width, rect.height);
    }
    settle();
    session.roundtrip();
    session.state.refresh_window_decorations().unwrap();
    // The window the seat's keyboard is on, and the one the state says.
    let keyed = || {
        ask(|engine| {
            let focus = COMPOSITOR.input.keyboard_focus().get_untracked();
            let window = focus.and_then(|focus| focus.window_id);
            Ok(window.map(|id| engine.public(&id)))
        })
        .unwrap()
    };
    let said = || state().focused_window_id;
    let (older, newer) = (row("older").id, row("newer").id);
    assert_eq!((keyed(), said()), (Some(newer.clone()), newer.clone()));

    // A focus the compositor refuses does not stay in the model: it gives
    // an older window nothing over a newer one unless it is asked on
    // request.
    let id = older.clone();
    ask(move |engine| {
        let id = engine.resolve(&id)?;
        engine.model.focus_window(&id);
        engine.windows[&id].handle.focus();
        engine.asked_focus = Some(id);
        engine.commit();
        engine.settle_focus();
        Ok(())
    })
    .unwrap();
    assert_eq!(said(), older, "the model has it for now");
    let back = newer.clone();
    assert!(
        session.until(|| state().focused_window_id == back),
        "the model follows the keyboard back"
    );
    assert_eq!(keyed(), Some(newer.clone()));

    // `window.focus`, the shell's pick: the older window has the keyboard
    // and the state says so.
    let mut shell = session.socket();
    session.call(
        &mut shell,
        proto::method::WINDOW_FOCUS,
        json!({ "id": older }),
    );
    session.roundtrip();
    assert_eq!((keyed(), said()), (Some(older.clone()), older.clone()));
    // A press on the newer one: both say so again.
    let rect = row("newer").rect.unwrap();
    session.pointer_to(
        f64::from(rect.x + rect.width / 2),
        f64::from(rect.y + rect.height / 2),
    );
    session.click();
    assert_eq!((keyed(), said()), (Some(newer.clone()), newer.clone()));
    drop(shell);

    // `bind.escape`: the shell's command runs and the Escape is the
    // focused client's all the same.
    const ESCAPE: u32 = 1;
    let mark = std::path::PathBuf::from(std::env::var("XDG_RUNTIME_DIR").unwrap()).join("escaped");
    let argv = vec!["touch".to_owned(), mark.display().to_string()];
    ask(move |engine| {
        engine.escapes.insert("card".into(), argv);
        engine.bind_escapes();
        Ok(())
    })
    .unwrap();
    session.typed();
    session.chord(&[ESCAPE]);
    assert_eq!(session.typed(), [ESCAPE], "the key reaches the client");
    assert!(session.until(|| mark.exists()), "and the command ran");
    escape(None);

    // A modifier let go runs its bind when it was pressed and let go
    // alone. After a chord with it, only a bind that holds the modifier
    // it is on runs.
    const CTRL: u32 = 29;
    const SHIFT: u32 = 42;
    const A: u32 = 30;
    let binds = r#"{ "binds": [
        { "chord": "Control_L", "action": "zen", "release": true, "passthrough": true },
        { "chord": "SHIFT+Shift_L", "action": "float", "release": true, "passthrough": true }
    ] }"#;
    let binds = Settings::parse(binds, None).unwrap().binds;
    let last = ask(move |engine| {
        let mut settings = (*engine.settings).clone();
        settings.binds.extend(binds);
        engine.settings = Rc::new(settings);
        engine.bind_keys();
        Ok(engine.settings.bind_groups().len() - 1)
    })
    .unwrap();
    // `bind_keys` only marks the binds changed: the compositor has them a
    // turn later, and a key pressed before that meets the old ones.
    let last = format!("formalwm:{last}");
    let installed = |session: &Session| {
        session
            .state
            .runtime_key_bindings
            .iter()
            .any(|bind| bind.id == last)
    };
    assert!(
        !installed(&session),
        "not before the compositor's next turn"
    );
    for _ in 0..50 {
        if installed(&session) {
            break;
        }
        session.state.refresh_window_decorations().unwrap();
        session.roundtrip();
    }
    assert!(
        installed(&session),
        "the new binds are the compositor's before a key is pressed"
    );
    session.chord(&[CTRL]);
    assert!(zen(), "let go alone, the bind runs");
    session.chord(&[CTRL, A]);
    assert!(zen(), "after a chord it does not");
    session.chord(&[CTRL]);
    assert!(!zen());
    session.chord(&[SHIFT, A]);
    assert!(row("newer").floating, "this one runs after a chord too");
    session.chord(&[SHIFT]);
    assert!(!row("newer").floating);

    // The output follows the pointer: crossing to the first output takes
    // it, and the keyboard stays with its window, through a press there
    // too. The first output shows an empty workspace.
    assert_eq!(state().focused_output, "TEST-2");
    let mut listener = session.socket();
    session.pointer_to(WIDTH / 2.0, HEIGHT / 2.0);
    let told = session.message(&mut listener, |message| {
        message["event"] == proto::event::STATE_CHANGED
            && message["payload"]["focusedOutput"] == "TEST-1"
    });
    assert!(told.is_some(), "the output crossed to is broadcast");
    drop(listener);
    session.click();
    let seen = state();
    assert_eq!(
        (seen.focused_output.as_str(), seen.focused_window_id),
        ("TEST-1", newer.clone())
    );
    assert_eq!(keyed(), Some(newer.clone()));
    let focus_output = |output: &'static str| {
        ask(move |engine| {
            engine.model.focus_output(output);
            engine.commit();
            Ok(())
        })
        .unwrap();
    };
    // Not while a window is dragged across.
    let dragging = |on: bool| {
        ask(move |engine| {
            engine.hold.window_drag = on.then(|| "moved".to_owned());
            Ok(())
        })
        .unwrap();
    };
    focus_output("TEST-2");
    dragging(true);
    session.click();
    assert_eq!(state().focused_output, "TEST-2");
    dragging(false);

    // A workspace asked for while it is in view under the pointer shows
    // nothing new and takes the keyboard all the same: to its window, and
    // to nobody when it has none.
    let mut shell = session.socket();
    let mut ask_for = |session: &mut Session, workspace: &'static str| {
        go(workspace);
        let rect = row("newer").rect.unwrap();
        session.pointer_to(f64::from(rect.x + 20), f64::from(rect.y + 20));
        session.click();
        assert_eq!((keyed(), said()), (Some(newer.clone()), newer.clone()));
        session.pointer_to(WIDTH / 2.0, HEIGHT / 2.0);
        assert_eq!(state().focused_window_id, newer.clone());
        session.call(
            &mut shell,
            proto::method::WORKSPACE_FOCUS,
            json!({ "id": workspace }),
        );
        session.roundtrip();
    };
    ask_for(&mut session, "1");
    let on_one: Vec<String> = state()
        .windows
        .into_iter()
        .filter(|window| window.workspace_id == "1")
        .map(|window| window.id)
        .collect();
    assert!(
        on_one.contains(&said()),
        "a window of workspace 1 is focused"
    );
    assert_eq!(keyed(), Some(said()), "and it has the keyboard");
    ask_for(&mut session, "2");
    assert_eq!((keyed(), said()), (None, String::new()));

    classification(&mut session);

    // The lid: the host's lid output is off while it is shut.
    let off = |session: &Session| {
        session
            .state
            .runtime_output_configs
            .get("TEST-2")
            .is_some_and(|config| config.mode == Some(RuntimeOutputMode::Disabled))
    };
    assert!(!off(&session));
    session.state.lid_switch_toggled(true);
    session.roundtrip();
    assert!(off(&session), "shut, the lid output is disabled");
    assert_eq!(
        state()
            .workspaces
            .iter()
            .filter(|ws| ws.output == "TEST-2")
            .count(),
        0
    );
    // The way back is not seen here: without a backend the compositor
    // stops listing an output it has disabled, where the tty backend keeps
    // the connector. The settings are asked again all the same.
    session.state.lid_switch_toggled(false);
    session.roundtrip();
    let lid = COMPOSITOR.input.lid_switch().get_untracked();
    assert_eq!(lid.map(|lid| lid.closed), Some(false));
}

/// The g815 on its own host file, its three displays connected in the
/// order its tty connects them.
fn g815(test: &str) -> Session {
    let display = |name, identity, size, refresh| Screen {
        name,
        identity,
        size,
        refresh,
    };
    Session::new(
        test,
        include_str!("../../example/hosts/g815/host.json"),
        &[
            display(
                "HDMI-A-1",
                ["ASUSTek COMPUTER INC", "PA278CGV", "T1LMQS063802"],
                (2560, 1440),
                143_996,
            ),
            display("eDP-1", ["BOE", "NE180QDM-NZC", ""], (2560, 1600), 240_000),
            display(
                "DP-3",
                ["ASUSTek COMPUTER INC", "MB16QHG", "RCLMTF037964"],
                (2560, 1600),
                119_963,
            ),
        ],
    )
}

/// The g815's three displays matched by what their EDIDs say, each laid
/// out, scaled and holding its workspaces as host.lua has them under
/// Hyprland.
#[test]
fn the_g815s_three_displays() {
    const SUPER: u32 = 125;
    const SHIFT: u32 = 42;
    let key = |number: u32| number + 1;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = g815("g815");

    // Positions and scales, in logical pixels: the portable's bottom lines
    // up with the desk's, the panel right of it.
    let seen = state();
    let placed = |seen: &proto::State, name: &str| {
        seen.outputs
            .iter()
            .find(|output| output.name == name)
            .map(|o| (o.x, o.y, o.width, o.height, o.scale))
            .unwrap()
    };
    let desk = (2560, 0, 2560, 1440, 1.0);
    let portable = (5120, 440, 1600, 1000, 1.6);
    assert_eq!(placed(&seen, "HDMI-A-1"), desk);
    assert_eq!(placed(&seen, "DP-3"), portable);
    assert_eq!(placed(&seen, "eDP-1"), (6720, 0, 2048, 1280, 1.25));
    let config = |session: &Session, name: &str| {
        session
            .state
            .runtime_output_configs
            .get(name)
            .cloned()
            .unwrap()
    };
    for name in ["HDMI-A-1", "DP-3", "eDP-1"] {
        assert_eq!(config(&session, name).direct_scanout, Some(false), "{name}");
    }
    // The entry each matched, by its VRR policy: 3 on the desk and the
    // panel, none on the portable.
    let vrr = ask(|engine| {
        Ok(COMPOSITOR
            .output
            .state()
            .get_untracked()
            .into_values()
            .map(|output| {
                let facts = formalwm_core::settings::OutputFacts {
                    name: &output.name,
                    description: output.description.as_deref().unwrap_or_default(),
                    make: output.make.as_deref().unwrap_or_default(),
                    model: output.model.as_deref().unwrap_or_default(),
                    serial: output.serial.as_deref().unwrap_or_default(),
                };
                let vrr = engine.settings.output_for(&facts).map(|entry| entry.vrr);
                (output.name.clone(), vrr)
            })
            .collect::<std::collections::BTreeMap<_, _>>())
    })
    .unwrap();
    assert_eq!(vrr["HDMI-A-1"], Some(3));
    assert_eq!(vrr["DP-3"], Some(0));
    assert_eq!(vrr["eDP-1"], Some(3));

    // 4 and 8 on the portable, the rest on the desk, each showing its default.
    assert_eq!(
        stack(&seen, "HDMI-A-1"),
        ["1", "2", "3", "5", "6", "7", "9"]
    );
    assert_eq!(stack(&seen, "DP-3"), ["4", "8"]);
    let active = |seen: &proto::State, output: &str| {
        seen.workspaces
            .iter()
            .find(|ws| ws.output == output && ws.active)
            .map(|ws| ws.id.clone())
            .unwrap_or_default()
    };
    assert_eq!(active(&seen, "HDMI-A-1"), "1");
    assert_eq!(active(&seen, "DP-3"), "4");

    let inside = |rect: &proto::Rect, (x, y, width, height, _): (i32, i32, i32, i32, f64)| {
        rect.x >= x
            && rect.y >= y
            && rect.x + rect.width <= x + width
            && rect.y + rect.height <= y + height
    };
    let window = |app: &str| {
        let seen = state();
        let window = seen.windows.iter().find(|w| w.app_id == app).unwrap();
        (window.workspace_id.clone(), window.rect.unwrap())
    };
    let focused = || {
        let seen = state();
        (
            seen.focused_output.clone(),
            seen.focused_workspace_id.clone(),
        )
    };

    // Super+4 from the desk goes to the portable; the desk keeps 1 in view.
    session.chord(&[SUPER, key(1)]);
    assert_eq!(focused(), ("HDMI-A-1".into(), "1".into()));
    session.chord(&[SUPER, key(4)]);
    assert_eq!(focused(), ("DP-3".into(), "4".into()));
    assert_eq!(active(&state(), "HDMI-A-1"), "1");
    // A window opened there opens on the portable.
    session.open("foot");
    let (ws, rect) = window("foot");
    assert_eq!(ws, "4");
    assert!(inside(&rect, portable), "{rect:?} on the portable");

    // From the desk, a window whose rule says 4 opens on the portable too.
    session.chord(&[SUPER, key(1)]);
    assert_eq!(focused(), ("HDMI-A-1".into(), "1".into()));
    session.open("discord");
    let (ws, rect) = window("discord");
    assert_eq!(ws, "4");
    assert!(inside(&rect, portable), "{rect:?} on the portable");

    // Super+8 from the desk, and a desk window sent to 8, both reach the
    // portable.
    session.chord(&[SUPER, key(1)]);
    session.chord(&[SUPER, key(8)]);
    assert_eq!(focused(), ("DP-3".into(), "8".into()));
    session.chord(&[SUPER, key(2)]);
    assert_eq!(focused(), ("HDMI-A-1".into(), "2".into()));
    session.open("ghostty");
    let (ws, rect) = window("ghostty");
    assert_eq!(ws, "2");
    assert!(inside(&rect, desk), "{rect:?} on the desk");
    session.chord(&[SUPER, SHIFT, key(8)]);
    let (ws, rect) = window("ghostty");
    assert_eq!(ws, "8");
    session.chord(&[SUPER, key(8)]);
    let (_, rect_after) = window("ghostty");
    assert!(
        inside(&rect_after, portable),
        "{rect:?} then {rect_after:?} on the portable"
    );

    // VRR as each description-matched entry asks, in what the core is told:
    // the desk's and the panel's 3 only with a game, the portable never.
    let vrr = |session: &Session| {
        ["HDMI-A-1", "DP-3", "eDP-1"].map(|name| config(session, name).vrr.unwrap_or_default())
    };
    // Low latency under a fullscreen game alone.
    let pacing = |session: &Session| {
        ["HDMI-A-1", "DP-3", "eDP-1"].map(|name| {
            session.state.frame_pacing.pacing(name)
                == shojiwm_rs::compositor::FramePacing::LowLatency
        })
    };
    let toggle = |session: &mut Session| {
        ask(|engine| {
            let id = engine.model.focused_window().cloned().ok_or("no focus")?;
            engine.toggle_fullscreen(&id);
            Ok(())
        })
        .unwrap();
        session.roundtrip();
    };
    assert_eq!(vrr(&session), [false, false, false]);
    session.chord(&[SUPER, key(1)]);
    session.open("desk");
    toggle(&mut session);
    assert_eq!(
        vrr(&session),
        [false, false, false],
        "a plain window fullscreen on the desk"
    );
    toggle(&mut session);
    assert_eq!(vrr(&session), [false, false, false]);
    session.chord(&[SUPER, key(4)]);
    toggle(&mut session);
    assert!(
        state()
            .windows
            .iter()
            .any(|w| w.fullscreen && w.workspace_id == "4")
    );
    assert_eq!(
        vrr(&session),
        [false, false, false],
        "fullscreen on the portable"
    );
    toggle(&mut session);
    let panel = active(&state(), "eDP-1");
    ask(move |engine| {
        engine.model.focus_workspace(&panel);
        engine.commit();
        Ok(())
    })
    .unwrap();
    session.roundtrip();
    session.open("panel");
    toggle(&mut session);
    assert_eq!(
        vrr(&session),
        [false, false, false],
        "a window that is no game"
    );
    assert_eq!(
        pacing(&session),
        [false, false, false],
        "no game, render-ahead"
    );
    toggle(&mut session);
    session.open("steam_app_1");
    let content = |app_id: &str| {
        let state = state();
        let window = state.windows.iter().find(|w| w.app_id == app_id).unwrap();
        window.content.clone()
    };
    assert_eq!(
        (content("steam_app_1"), content("panel")),
        ("game".into(), "".into())
    );
    assert_eq!(
        pacing(&session),
        [false, false, false],
        "a game, not fullscreen"
    );
    toggle(&mut session);
    assert_eq!(vrr(&session), [false, false, true], "a game, by its rule");
    assert_eq!(pacing(&session), [false, false, true], "a fullscreen game");
    toggle(&mut session);
    assert_eq!(vrr(&session), [false, false, false]);
    assert_eq!(pacing(&session), [false, false, false]);

    // The lid takes the panel alone.
    session.state.lid_switch_toggled(true);
    session.roundtrip();
    assert_eq!(
        config(&session, "eDP-1").mode,
        Some(RuntimeOutputMode::Disabled)
    );
    let seen = state();
    assert_eq!(placed(&seen, "HDMI-A-1"), desk);
    assert_eq!(placed(&seen, "DP-3"), portable);
    assert_eq!(
        stack(&seen, "HDMI-A-1"),
        ["1", "2", "3", "5", "6", "7", "9"]
    );
    // The panel's workspace keeps its two windows on the next output over.
    assert_eq!(stack(&seen, "DP-3"), ["4", "8", "d1"]);
}

/// Float or tile by what the client says by its first buffer, as Hyprland
/// decides at map; the owner's rules over that. Each window is drawn at the
/// size it asks for, so a float shows at it.
fn classification(session: &mut Session) {
    ask(|engine| {
        engine.model.focus_workspace("3");
        engine.commit();
        Ok(())
    })
    .unwrap();
    let row = |app: &str| {
        state()
            .windows
            .into_iter()
            .find(|window| window.app_id == app)
            .unwrap_or_else(|| panic!("{app} is not open"))
    };
    let floats = |app: &str| {
        let window = row(app);
        if app.starts_with("cls-") {
            assert_eq!(window.workspace_id, "3", "{app} opens where the focus is");
        }
        window.floating
    };
    let held = |app: &str| {
        let app = app.to_owned();
        ask(move |engine| {
            Ok(engine.windows.values().any(|win| {
                win.held.is_some()
                    && win.handle.app_id().get_untracked().as_deref() == Some(app.as_str())
            }))
        })
        .unwrap()
    };
    let big = |app: &str| {
        let app = app.to_owned();
        ask(move |engine| {
            let id = engine
                .windows
                .iter()
                .find(|(_, win)| {
                    win.handle.app_id().get_untracked().as_deref() == Some(app.as_str())
                })
                .map(|(id, _)| id.clone());
            Ok(id.and_then(|id| engine.model.big_of(&id)))
        })
        .unwrap()
    };
    // Its size, and its centre against where it should be.
    let at = |app: &str| {
        let rect = row(app).rect.unwrap();
        (
            (rect.width, rect.height),
            (rect.x + rect.width / 2, rect.y + rect.height / 2),
        )
    };
    let middle = ((WIDTH / 2.0) as i32, (HEIGHT / 2.0) as i32);
    let mut opened = Vec::new();

    let (main, main_top) = session.bare("cls-main");
    session.commit(&main);
    session.draw(&main, 400, 300);
    assert!(!floats("cls-main"), "a plain window tiles");
    let parent = at("cls-main").1;

    // xdg_toplevel.set_parent before the first commit: a transient dialog,
    // a file chooser, a portal's window.
    let (child, top) = session.bare("cls-child");
    top.set_parent(Some(&main_top));
    session.commit(&child);
    session.draw(&child, 200, 120);
    assert!(floats("cls-child"), "a window with a parent floats");
    assert_eq!(
        at("cls-child"),
        ((200, 120), parent),
        "over its parent's middle"
    );
    opened.push((child, top));

    // min == max before the first commit.
    let (fixed, top) = session.bare("cls-fixed");
    top.set_min_size(320, 240);
    top.set_max_size(320, 240);
    session.commit(&fixed);
    session.draw(&fixed, 320, 240);
    assert!(floats("cls-fixed"), "a fixed-size window floats");
    assert_eq!(
        at("cls-fixed"),
        ((320, 240), middle),
        "at its size, centred"
    );
    opened.push((fixed, top));

    // GTK 3's message dialog, Electron's showErrorBox among them: no
    // parent, and min == max only after the first configure.
    let (late, top) = session.bare("cls-errorbox");
    session.commit(&late);
    assert!(!floats("cls-errorbox"), "placed before it said it is fixed");
    top.set_min_size(560, 249);
    top.set_max_size(560, 249);
    session.draw(&late, 560, 249);
    assert!(floats("cls-errorbox"), "fixed by its first buffer: floats");
    assert_eq!(
        at("cls-errorbox"),
        ((560, 249), middle),
        "at its size, centred"
    );
    opened.push((late, top));

    // A parent set after the first configure counts the same.
    let (adopted, top) = session.bare("cls-adopted");
    session.commit(&adopted);
    top.set_parent(Some(&main_top));
    session.draw(&adopted, 240, 160);
    assert!(floats("cls-adopted"), "a parent by the first buffer floats");
    opened.push((adopted, top));

    // A resizable child whose parent comes after the first configure has
    // drawn its first buffer at the tile's size. It is asked again with no
    // size, out of sight, and shown at the size it picks.
    let (child, top) = session.bare("cls-late-child");
    session.commit(&child);
    let tile = session.configured(&top);
    assert!(
        tile.0 > 300 && tile.1 > 300,
        "a tile is told its size: {tile:?}"
    );
    top.set_parent(Some(&main_top));
    session.draw(&child, tile.0, tile.1);
    assert!(
        floats("cls-late-child"),
        "a parent by the first buffer floats"
    );
    assert_eq!(session.configured(&top), (0, 0), "asked for its own size");
    assert!(held("cls-late-child"), "not shown at the tile's size");
    session.draw(&child, 300, 200);
    assert!(!held("cls-late-child"));
    assert_eq!(
        at("cls-late-child"),
        ((300, 200), parent),
        "at the size it picked, over its parent"
    );
    opened.push((child, top));

    // Fixed in both axes by its first buffer, but that buffer is still the
    // tile's: it is held until it draws the fixed size.
    let (stale, top) = session.bare("cls-stale-fixed");
    session.commit(&stale);
    let tile = session.configured(&top);
    top.set_min_size(tile.0, 200);
    top.set_max_size(tile.0, 200);
    session.draw(&stale, tile.0, tile.1);
    assert!(
        floats("cls-stale-fixed"),
        "fixed by its first buffer: floats"
    );
    assert!(
        held("cls-stale-fixed"),
        "a buffer of the tile's size is not its fixed size"
    );
    session.draw(&stale, tile.0, 200);
    assert!(!held("cls-stale-fixed"));
    assert_eq!(at("cls-stale-fixed").0, (tile.0, 200), "at its fixed size");
    opened.push((stale, top));

    // A fullscreen asked before the first configure and taken back before
    // the first buffer stays taken back when the window floats by it.
    let (taken_back, top) = session.bare("cls-taken-back");
    top.set_fullscreen(None);
    session.commit(&taken_back);
    assert_eq!(big("cls-taken-back"), Some(Big::Fullscreen));
    top.unset_fullscreen();
    session.roundtrip();
    assert_eq!(big("cls-taken-back"), None);
    top.set_parent(Some(&main_top));
    session.draw(&taken_back, 240, 160);
    assert!(
        floats("cls-taken-back"),
        "a parent by the first buffer floats"
    );
    assert_eq!(big("cls-taken-back"), None, "not fullscreen again");
    opened.push((taken_back, top));

    // xdg-dialog-v1's modal hint has no effect without a parent.
    let dialogs: XdgWmDialogV1 = session.bind("xdg_wm_dialog_v1");
    let (modal, top) = session.bare("cls-modal");
    let hint = dialogs.get_xdg_dialog(&top, &session.queue.handle(), ());
    hint.set_modal();
    session.commit(&modal);
    session.draw(&modal, 300, 180);
    assert!(!floats("cls-modal"), "a modal hint without a parent tiles");
    opened.push((modal, top));

    // Once drawn, the decision stands: a tile does not jump to a float.
    let (shown, top) = session.bare("cls-shown");
    session.commit(&shown);
    session.draw(&shown, 400, 300);
    top.set_min_size(400, 300);
    top.set_max_size(400, 300);
    session.draw(&shown, 400, 300);
    assert!(
        !floats("cls-shown"),
        "fixed after its first buffer: still tiled"
    );
    opened.push((shown, top));

    // The owner's rule wins: the example's Beeper rule says `float: false`.
    let (beeper, top) = session.bare("Beeper");
    session.commit(&beeper);
    top.set_min_size(500, 400);
    top.set_max_size(500, 400);
    session.draw(&beeper, 500, 400);
    assert!(!floats("Beeper"), "a rule's float: false over a fixed size");
    opened.push((beeper, top));

    // A rule that matches only once the window floats, by a parent set
    // after the first configure: its size and workspace apply then.
    ask(|engine| {
        std::rc::Rc::make_mut(&mut engine.settings)
            .rules
            .push(rules::Rule {
                matcher: rules::Matcher {
                    app_id: Some(rules::Pattern::new("ruled-dialog")?),
                    floating: Some(true),
                    ..Default::default()
                },
                effect: rules::Effect {
                    workspace: Some(2),
                    size: Some((rules::Length::Px(500.0), rules::Length::Px(300.0))),
                    ..Default::default()
                },
            });
        Ok(())
    })
    .unwrap();
    let (ruled, top) = session.bare("ruled-dialog");
    session.commit(&ruled);
    let tile = session.configured(&top);
    top.set_parent(Some(&main_top));
    session.draw(&ruled, tile.0, tile.1);
    assert!(row("ruled-dialog").floating);
    assert_eq!(
        row("ruled-dialog").workspace_id,
        "2",
        "the rule's workspace"
    );
    assert_eq!(session.configured(&top), (500, 300), "told the rule's size");
    assert_eq!(at("ruled-dialog").0, (500, 300), "at the rule's size");
    opened.push((ruled, top));
    ask(|engine| {
        std::rc::Rc::make_mut(&mut engine.settings).rules.pop();
        Ok(())
    })
    .unwrap();

    hint.destroy();
    for (_, top) in opened.iter().chain([&(main, main_top)]) {
        top.destroy();
    }
    session.roundtrip();
    assert!(
        state()
            .windows
            .iter()
            .all(|window| !window.app_id.starts_with("cls-")
                && !["Beeper", "ruled-dialog"].contains(&window.app_id.as_str()))
    );
}

/// A window as the engine has it and as it tells the compositor to show it.
struct Seen {
    pip: bool,
    pinned: bool,
    floating: bool,
    output: String,
    /// Global logical: where the model rests it and where it is drawn now.
    rect: formalwm_core::geom::Rect,
    drawn: formalwm_core::geom::Rect,
    layer: formalwm_core::model::Layer,
    z: i32,
    idle: bool,
    live: bool,
    above_fullscreen: bool,
}

fn id_of(title: &str) -> String {
    ask(|engine| {
        let found = engine.model.windows.iter().find(|w| w.title == title);
        found
            .map(|w| w.id.clone())
            .ok_or(format!("no window {title}"))
    })
    .unwrap()
}

fn look(id: &str) -> Seen {
    use crate::windows::{IDLE, LIVE, PIP, Z};
    ask(|engine| {
        let record = engine.model.window(id).ok_or("not in the model")?;
        let visual = engine.scene.visual(id).ok_or("not in the scene")?;
        let win = engine.windows.get(id).ok_or("not a window")?;
        let output = engine.model.output_of(id).ok_or("on no output")?;
        let origin = engine.model.output(&output).ok_or("no output")?.geo.rect;
        Ok(Seen {
            pip: record.pip,
            pinned: record.pinned,
            floating: record.floating,
            output,
            rect: record.float_rect.translate(origin.x, origin.y),
            drawn: visual.rect,
            layer: visual.layer,
            z: win.handle.state(&Z).get_untracked(),
            idle: win.handle.state(&IDLE).get_untracked(),
            live: win.handle.state(&LIVE).get_untracked(),
            above_fullscreen: win.handle.state(&PIP).get_untracked(),
        })
    })
    .unwrap()
}

/// What an output leaves a picture: its work area less the gap it keeps.
fn picture_area(output: &'static str) -> formalwm_core::geom::Rect {
    ask(|engine| {
        let options = &engine.model.options;
        let usable = engine.model.output(output).ok_or("no output")?.geo.usable;
        Ok(usable.inset(options.gaps_out + options.border))
    })
    .unwrap()
}

/// The pointer takes a picture at `from` and lets it go after `path`: how
/// far it has been moved, and when in milliseconds.
fn dragged(id: &str, from: formalwm_core::geom::Rect, path: &[((f64, f64), f64)]) {
    use shojiwm_rs::ssd::WindowMovePhaseSnapshot as Move;
    ask(|engine| {
        let hand = |(dx, dy): (f64, f64)| (from.x + 20.0 + dx, from.y + 20.0 + dy);
        engine.pip_move(id, from, hand((0.0, 0.0)), Move::Start, 0.0);
        let mut last = ((0.0, 0.0), 0.0);
        for (by, at) in path {
            last = (*by, *at);
            engine.pip_move(id, from.translate(by.0, by.1), hand(*by), Move::Update, *at);
        }
        let (by, at) = last;
        engine.pip_move(id, from.translate(by.0, by.1), hand(by), Move::End, at);
        Ok(())
    })
    .unwrap()
}

/// The example's settings less its rule for the player: what is left names
/// no picture in picture.
fn unruled_pictures() -> String {
    include_str!("../../example/settings.json")
        .lines()
        .filter(|line| !line.contains("[Ii]n[ -][Pp]icture"))
        .map(|line| format!("{line}\n"))
        .collect()
}

/// The tab of a stashed picture, as the compositor is told of it and where
/// the engine has it, global.
fn tab_of(id: &str) -> Option<(formalwm_core::pip::Side, formalwm_core::geom::Rect)> {
    use crate::windows::TAB;
    let (anchor, tab) = ask(|engine| {
        let win = engine.windows.get(id).ok_or("not a window")?;
        let visual = engine.scene.visual(id).ok_or("not in the scene")?;
        Ok((
            win.handle.state(&TAB).get_untracked(),
            engine.pip_tab(id, visual.rect),
        ))
    })
    .unwrap();
    assert_eq!(anchor.map(|anchor| anchor.side), tab.map(|tab| tab.side));
    tab.map(|tab| (tab.side, tab.rect))
}

#[test]
fn picture_in_picture() {
    use formalwm_core::model::{Big, Layer};
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::with_settings(
        "pip",
        HOST,
        &[test_display("TEST-1"), test_display("TEST-2")],
        &unruled_pictures(),
    );
    let on_a_corner = |seen: &Seen, output: &'static str| {
        let area = picture_area(output);
        let rect = seen.rect;
        (rect.x == area.x.round() || (rect.right() - area.right()).abs() < 1.0)
            && (rect.y == area.y.round() || (rect.bottom() - area.bottom()).abs() < 1.0)
    };
    let focused = || {
        state()
            .windows
            .iter()
            .find(|w| w.focused)
            .map(|w| w.title.clone())
    };

    // Chromium's player says it with its title alone: no rule of the
    // example's names it.
    let term = session.open("term");
    session.draw(&term, 400, 300);
    let player = session.open_titled("chromium", "Picture in picture");
    session.draw(&player, 480, 270);
    session.caught_up();
    let (pip, term_id) = (id_of("Picture in picture"), id_of("term"));
    let seen = look(&pip);
    assert!(
        seen.pip && seen.pinned && seen.floating,
        "the player is a picture: pip {} pinned {} floating {}",
        seen.pip,
        seen.pinned,
        seen.floating
    );
    assert_eq!(seen.layer, Layer::Pip);
    assert_eq!(
        (seen.rect.w, seen.rect.h),
        (480.0, 270.0),
        "at the size it asked for"
    );
    let area = picture_area("TEST-1");
    assert_eq!(
        (seen.rect.right(), seen.rect.bottom()),
        (area.right(), area.bottom()),
        "in the bottom right corner of what the layers leave free"
    );
    assert!(seen.z > look(&term_id).z);
    assert_eq!(
        focused().as_deref(),
        Some("term"),
        "it opens without the keyboard"
    );

    // A page that only starts like one is a window like any other.
    let page = session.open_titled("helium", "Picture in picture - Wikipedia");
    session.draw(&page, 400, 300);
    let page_id = id_of("Picture in picture - Wikipedia");
    assert!(!look(&page_id).pip && !look(&page_id).floating);

    // Another workspace of its output: it is there too, over what that shows.
    ask(|engine| {
        engine.model.focus_workspace("2");
        engine.commit();
        Ok(())
    })
    .unwrap();
    session.caught_up();
    let game = session.open("game");
    session.draw(&game, 400, 300);
    session.caught_up();
    let game_id = id_of("game");
    let seen = look(&pip);
    assert!(
        !seen.idle && seen.live,
        "shown on the workspace switched to"
    );
    assert_eq!(
        (seen.rect.right(), seen.rect.bottom()),
        (area.right(), area.bottom())
    );
    assert!(look(&term_id).idle, "the workspace left is not drawn");
    let home = |id: &str| {
        let id = ask(|engine| Ok(engine.public(id))).unwrap();
        state()
            .windows
            .iter()
            .find(|w| w.id == id)
            .map(|w| w.workspace_id.clone())
    };
    assert_eq!(home(&pip).as_deref(), Some("2"));

    // Over a fullscreen window, which stays fullscreen for what that turns
    // off on its output.
    ask(|engine| {
        engine.toggle_fullscreen(&game_id);
        Ok(())
    })
    .unwrap();
    // The request comes back to the engine, its rect goes to the client,
    // and the client draws at it: fullscreen as committed.
    for _ in 0..3 {
        session.roundtrip();
        session.state.refresh_window_decorations().unwrap();
    }
    session.draw(&game, WIDTH as i32, HEIGHT as i32);
    session.caught_up();
    assert_eq!(
        ask(|engine| Ok(engine.model.big_of(&game_id))).unwrap(),
        Some(Big::Fullscreen)
    );
    let seen = look(&pip);
    assert!(seen.z > look(&game_id).z, "over the fullscreen window");
    assert!(seen.above_fullscreen && !seen.idle && seen.live);
    let first = session
        .state
        .space
        .outputs()
        .find(|output| output.name() == "TEST-1")
        .cloned()
        .unwrap();
    assert!(
        session
            .state
            .output_has_fullscreen_window_under_pictures(&first)
    );
    let under = |session: &Session, at: (f64, f64)| {
        session.state.surface_under(at.into()).map(|(surface, _)| {
            smithay::reexports::wayland_server::Resource::id(&surface).protocol_id()
        })
    };
    let centre = seen.rect.center();
    assert_eq!(under(&session, centre), Some(player.id().protocol_id()));

    // The locked session: no surface of a window is under a finger, and
    // the engine hears nothing of the touch.
    session.state.set_session_lock_active(true);
    assert!(
        session
            .state
            .session_lock_surface_under(centre.into())
            .is_none()
    );
    session.state.inject_touch(VirtualTouch::Down {
        id: 0,
        x: centre.0,
        y: centre.1,
    });
    session.roundtrip();
    assert!(ask(|engine| Ok(engine.pip.untouched())).unwrap());
    session.state.inject_touch(VirtualTouch::Up { id: 0 });
    session.state.set_session_lock_active(false);
    session.roundtrip();
    ask(|engine| {
        engine.toggle_fullscreen(&game_id);
        Ok(())
    })
    .unwrap();
    // The request comes back to the engine, the engine's rect goes to the
    // client, and the client draws at it.
    for _ in 0..3 {
        session.roundtrip();
        session.state.refresh_window_decorations().unwrap();
    }
    session.draw(&game, 400, 300);
    session.caught_up();
    assert!(
        !session
            .state
            .output_has_fullscreen_window_under_pictures(&first)
    );

    // The overview leaves it where it is, and out of reach while it is open.
    ask(|engine| {
        engine.set_overview(Some(true));
        engine.overview.progress.jump(1.0);
        engine.present();
        Ok(())
    })
    .unwrap();
    session.roundtrip();
    let seen = look(&pip);
    assert_eq!(
        (seen.rect.right(), seen.rect.bottom()),
        (area.right(), area.bottom())
    );
    assert!(!seen.live && !seen.idle);
    ask(|engine| {
        engine.set_overview(Some(false));
        engine.overview.progress.jump(0.0);
        engine.present();
        Ok(())
    })
    .unwrap();
    session.roundtrip();

    // The pointer on its body: a press is the client's, and past the slop
    // of a click the compositor takes the picture, since a player has no
    // title bar to hold.
    let before = look(&pip).rect;
    let centre = before.center();
    session.pointer_to(centre.0, centre.1);
    session.button(ButtonState::Pressed);
    session.pointer_by(-4.0, -3.0);
    session.state.refresh_window_decorations().unwrap();
    session.roundtrip();
    assert_eq!(
        look(&pip).rect,
        before,
        "inside the slop it stays the client's press"
    );
    for _ in 0..4 {
        session.pointer_by(-30.0, -20.0);
        session.state.refresh_window_decorations().unwrap();
        session.roundtrip();
    }
    let held = look(&pip).rect;
    assert!(
        held.x <= before.x - 60.0 && held.y <= before.y - 40.0,
        "under the pointer: {held:?} from {before:?}"
    );
    // The compositor stamps a move with its own clock, so the hand rests
    // for longer than the velocity is measured over before it lets go.
    std::thread::sleep(Duration::from_millis(150));
    session.button(ButtonState::Released);
    session.state.refresh_window_decorations().unwrap();
    session.roundtrip();
    session.caught_up();
    assert!(on_a_corner(&look(&pip), "TEST-1"));

    // Dragged across and let go at rest: the nearest corner, on a spring.
    let from = look(&pip).rect;
    dragged(
        &pip,
        from,
        &[((-200.0, -150.0), 400.0), ((-420.0, -380.0), 800.0)],
    );
    let seen = look(&pip);
    assert_eq!(
        (seen.rect.x, seen.rect.y),
        (area.x, area.y),
        "the top left corner"
    );
    assert_ne!(seen.drawn, seen.rect, "on its way there, not there");
    // Caught on the way: it goes on from where it is drawn.
    let caught = seen.drawn;
    ask(|engine| {
        use shojiwm_rs::ssd::WindowMovePhaseSnapshot as Move;
        engine.pip_move(
            &pip,
            caught,
            (caught.x + 20.0, caught.y + 20.0),
            Move::Start,
            0.0,
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(look(&pip).drawn, caught);
    dragged(&pip, caught, &[((-10.0, -10.0), 400.0)]);
    session.caught_up();

    // Flicked at the edge no output is behind: stashed, a tab left on screen.
    let from = look(&pip).rect;
    dragged(&pip, from, &[((-40.0, 0.0), 16.0), ((-90.0, 0.0), 32.0)]);
    session.caught_up();
    let seen = look(&pip);
    assert!(seen.rect.right() < 0.0, "all of it is off screen");
    let (side, tab) = tab_of(&pip).expect("a tab");
    assert_eq!((side, tab.x), (formalwm_core::pip::Side::Left, 0.0));
    assert_ne!(focused().as_deref(), Some("Picture in picture"));
    // A click on the tab brings it back.
    session.pointer_to(10.0, tab.center().1);
    session.click();
    session.caught_up();
    let seen = look(&pip);
    assert_eq!(seen.rect.x, area.x);
    assert!(on_a_corner(&seen, "TEST-1"));
    assert_eq!(tab_of(&pip), None);

    // Flicked at the edge another output is behind: it lands on that one.
    let from = seen.rect;
    dragged(&pip, from, &[((60.0, 0.0), 16.0), ((140.0, 0.0), 32.0)]);
    session.caught_up();
    let seen = look(&pip);
    assert_eq!(seen.output, "TEST-2");
    assert!(on_a_corner(&seen, "TEST-2"));

    // Two fingers on the touchpad, the pointer on the picture: it grows
    // about the pointer and keeps its shape.
    let before = seen.rect;
    let centre = before.center();
    session.pointer_to(centre.0, centre.1);
    session
        .state
        .inject_pinch(VirtualPinch::Begin { fingers: 2 });
    session.state.inject_pinch(VirtualPinch::Update {
        scale: 1.25,
        dx: 0.0,
        dy: 0.0,
    });
    session.roundtrip();
    let seen = look(&pip);
    assert_eq!((seen.rect.w, seen.rect.h), (600.0, 338.0));
    assert!((seen.rect.center().0 - centre.0).abs() <= 1.0);
    // Past the largest it can be, the client stays at the limit and the
    // picture is drawn stretched a little further.
    session.state.inject_pinch(VirtualPinch::Update {
        scale: 2.0,
        dx: 0.0,
        dy: 0.0,
    });
    session.roundtrip();
    let seen = look(&pip);
    let most = (picture_area("TEST-2").w * 0.6).round();
    assert_eq!(seen.rect.w, most);
    assert!(seen.drawn.w > most + 20.0 && seen.drawn.w < most * 1.35);
    // Let go: back to the limit, in a corner.
    session
        .state
        .inject_pinch(VirtualPinch::End { cancelled: false });
    session.roundtrip();
    session.caught_up();
    let seen = look(&pip);
    assert_eq!((seen.rect.w, seen.drawn), (most, seen.rect));
    assert!(on_a_corner(&seen, "TEST-2"));
    // The pointer anywhere else: a pinch is not the picture's.
    session.pointer_to(100.0, 100.0);
    session
        .state
        .inject_pinch(VirtualPinch::Begin { fingers: 2 });
    session.state.inject_pinch(VirtualPinch::Update {
        scale: 0.5,
        dx: 0.0,
        dy: 0.0,
    });
    session
        .state
        .inject_pinch(VirtualPinch::End { cancelled: false });
    session.roundtrip();
    assert_eq!(look(&pip).rect, seen.rect);

    // A finger on the screen: a tap is the client's.
    let centre = seen.rect.center();
    let finger = |session: &mut Session, touch: VirtualTouch| {
        session.state.inject_touch(touch);
        session.roundtrip();
    };
    let at = |id: u32, by: (f64, f64)| (id, centre.0 + by.0, centre.1 + by.1);
    let (id, x, y) = at(0, (0.0, 0.0));
    finger(&mut session, VirtualTouch::Down { id, x, y });
    let (id, x, y) = at(0, (4.0, 3.0));
    finger(&mut session, VirtualTouch::Motion { id, x, y });
    assert!(
        !session.state.touch.taken(),
        "inside the slop the touch is the client's"
    );
    finger(&mut session, VirtualTouch::Up { id: 0 });
    assert_eq!(look(&pip).rect, seen.rect);
    assert!(ask(|engine| Ok(engine.pip.untouched())).unwrap());

    // Past the slop it is a drag: the client is told the touch is over and
    // the picture is under the finger.
    let (id, x, y) = at(0, (0.0, 0.0));
    finger(&mut session, VirtualTouch::Down { id, x, y });
    let (id, x, y) = at(0, (-6.0, -4.0));
    finger(&mut session, VirtualTouch::Motion { id, x, y });
    let (id, x, y) = at(0, (-60.0, -30.0));
    finger(&mut session, VirtualTouch::Motion { id, x, y });
    assert!(session.state.touch.taken());
    let held = look(&pip).rect;
    assert_eq!((held.x, held.y), (seen.rect.x - 60.0, seen.rect.y - 30.0));
    finger(&mut session, VirtualTouch::Up { id: 0 });
    assert!(
        !session.state.touch.taken(),
        "the next touch is the clients' again"
    );
    session.caught_up();
    let seen = look(&pip);
    assert!(on_a_corner(&seen, "TEST-1") || on_a_corner(&seen, "TEST-2"));

    // Two fingers on it: it shrinks to how far apart they are.
    let centre = seen.rect.center();
    let at = |id: u32, by: (f64, f64)| (id, centre.0 + by.0, centre.1 + by.1);
    let (id, x, y) = at(0, (-50.0, 0.0));
    finger(&mut session, VirtualTouch::Down { id, x, y });
    let (id, x, y) = at(1, (50.0, 0.0));
    finger(&mut session, VirtualTouch::Down { id, x, y });
    assert!(session.state.touch.taken());
    let (id, x, y) = at(1, (0.0, 0.0));
    finger(&mut session, VirtualTouch::Motion { id, x, y });
    assert_eq!(look(&pip).rect.w, (most / 2.0).round());
    finger(&mut session, VirtualTouch::Up { id: 1 });
    finger(&mut session, VirtualTouch::Up { id: 0 });
    session.caught_up();
    let seen = look(&pip);
    assert_eq!(seen.rect.w, (most / 2.0).round());

    // Firefox's spelling. The next picture opens the size the last was left.
    let second = session.open_titled("firefox", "Picture-in-Picture");
    session.draw(&second, 640, 360);
    session.caught_up();
    let other = look(&id_of("Picture-in-Picture"));
    assert!(other.pip);
    assert_eq!(other.rect.w, (most / 2.0).round());
    assert!(
        other.output != seen.output || (other.rect.x, other.rect.y) != (seen.rect.x, seen.rect.y),
        "in a corner the first one is not in"
    );

    // Its output goes: it is in a corner of one that is left.
    let on = seen.output.clone();
    let lid = on == "TEST-2";
    if !lid {
        dragged(
            &pip,
            seen.rect,
            &[((60.0, 0.0), 16.0), ((140.0, 0.0), 32.0)],
        );
        session.caught_up();
    }
    assert_eq!(look(&pip).output, "TEST-2");
    session.state.lid_switch_toggled(true);
    assert!(session.until(|| look(&pip).output == "TEST-1"));
    session.caught_up();
    assert!(on_a_corner(&look(&pip), "TEST-1"));

    // What the shell draws is over it: a layer on top takes the press.
    let (_, bar) = session.layer();
    session.draw(&bar, WIDTH as i32, 40);
    let from = look(&pip).rect;
    ask(|engine| {
        use shojiwm_rs::ssd::WindowMovePhaseSnapshot as Move;
        let top = formalwm_core::geom::Rect::new(from.x, 0.0, from.w, from.h);
        engine.pip_move(&pip, top, (top.x + 20.0, 20.0), Move::Start, 0.0);
        Ok(())
    })
    .unwrap();
    session.state.refresh_window_decorations().unwrap();
    session.roundtrip();
    let seen = look(&pip);
    let point = (seen.rect.x + 30.0, 10.0);
    assert_eq!(under(&session, point), Some(bar.id().protocol_id()));
    let below = under(&session, (seen.rect.x + 30.0, 60.0));
    let pictures = [player.id().protocol_id(), second.id().protocol_id()];
    assert!(below.is_some_and(|surface| pictures.contains(&surface)));
}

/// A rule that tiles a window keeps it a tile whenever it says it is a
/// picture, and what the shell draws over a picture has the press, the
/// finger and the pinch that land on it.
#[test]
fn the_rules_and_the_shell_come_before_a_picture() {
    use formalwm_core::model::Layer;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::with_settings(
        "pip-shell",
        HOST,
        &[test_display("TEST-1")],
        &unruled_pictures(),
    );
    let renamed = |session: &mut Session, top: &xdg_toplevel::XdgToplevel, title: &str| {
        top.set_title(title.into());
        for _ in 0..3 {
            session.roundtrip();
            session.state.refresh_window_decorations().unwrap();
        }
        session.caught_up();
    };

    // The example tiles Beeper (`"float": false`). Its window is a tile
    // with the player's title from the start, and with it as a first title
    // after it opened.
    let early = session.open_titled("Beeper", "Picture in picture");
    session.draw(&early, 480, 270);
    session.caught_up();
    let seen = look(&id_of("Picture in picture"));
    assert!(
        !seen.pip && !seen.floating && !seen.pinned,
        "titled from the start"
    );
    let (late, top) = session.untitled("Beeper");
    session.draw(&late, 480, 270);
    session.caught_up();
    renamed(&mut session, &top, "Picture-in-Picture");
    let seen = look(&id_of("Picture-in-Picture"));
    assert!(
        !seen.pip && !seen.floating && !seen.pinned,
        "titled after it opened"
    );
    // With no rule against it the late title makes a picture.
    let (player, top) = session.untitled("late-player");
    session.draw(&player, 480, 270);
    session.caught_up();
    renamed(&mut session, &top, "PICTURE IN PICTURE");
    let pip = id_of("PICTURE IN PICTURE");
    let seen = look(&pip);
    assert!(seen.pip && seen.pinned && seen.layer == Layer::Pip);

    // A fullscreen window under the picture and the shell's bar on top:
    // the bar is drawn over both, so it has the press.
    let game = session.open("game");
    session.draw(&game, 400, 300);
    let game_id = id_of("game");
    ask(|engine| {
        engine.toggle_fullscreen(&game_id);
        Ok(())
    })
    .unwrap();
    // The request comes back to the engine, its rect goes to the client,
    // and the client draws at it: fullscreen as committed.
    for _ in 0..3 {
        session.roundtrip();
        session.state.refresh_window_decorations().unwrap();
    }
    session.draw(&game, WIDTH as i32, HEIGHT as i32);
    session.caught_up();
    let (_, bar) = session.layer();
    session.draw(&bar, WIDTH as i32, 40);
    let first = session.state.space.outputs().next().cloned().unwrap();
    let under = |session: &Session, at: (f64, f64)| {
        session.state.surface_under(at.into()).map(|(surface, _)| {
            smithay::reexports::wayland_server::Resource::id(&surface).protocol_id()
        })
    };
    let seen = look(&pip);
    assert!(seen.z > look(&game_id).z && seen.above_fullscreen);
    assert!(
        session
            .state
            .output_has_fullscreen_window_under_pictures(&first)
    );
    assert!(!session.state.output_has_topmost_fullscreen_window(&first));
    assert_eq!(under(&session, (30.0, 10.0)), Some(bar.id().protocol_id()));
    assert_eq!(under(&session, (30.0, 60.0)), Some(game.id().protocol_id()));
    let centre = seen.rect.center();
    assert_eq!(under(&session, centre), Some(player.id().protocol_id()));

    // A layer of the shell's over the picture: a finger dragged on it, a
    // press dragged on it and a pinch over it are the layer's.
    let (cover, lid) = session.cover();
    session.draw(&lid, WIDTH as i32, HEIGHT as i32);
    assert_eq!(under(&session, centre), Some(lid.id().protocol_id()));
    let finger = |session: &mut Session, touch: VirtualTouch| {
        session.state.inject_touch(touch);
        session.roundtrip();
    };
    let (x, y) = centre;
    finger(&mut session, VirtualTouch::Down { id: 0, x, y });
    finger(
        &mut session,
        VirtualTouch::Motion {
            id: 0,
            x: x - 6.0,
            y: y - 4.0,
        },
    );
    finger(
        &mut session,
        VirtualTouch::Motion {
            id: 0,
            x: x - 60.0,
            y: y - 30.0,
        },
    );
    assert!(!session.state.touch.taken(), "the layer keeps its touch");
    finger(&mut session, VirtualTouch::Up { id: 0 });
    session.pointer_to(x, y);
    session.button(ButtonState::Pressed);
    for _ in 0..4 {
        session.pointer_by(-30.0, -20.0);
        session.state.refresh_window_decorations().unwrap();
        session.roundtrip();
    }
    session.button(ButtonState::Released);
    session.pointer_to(x, y);
    session
        .state
        .inject_pinch(VirtualPinch::Begin { fingers: 2 });
    session.state.inject_pinch(VirtualPinch::Update {
        scale: 0.5,
        dx: 0.0,
        dy: 0.0,
    });
    session.roundtrip();
    assert!(ask(|engine| Ok(engine.pip.unpinched())).unwrap());
    session
        .state
        .inject_pinch(VirtualPinch::End { cancelled: false });
    session.roundtrip();
    session.caught_up();
    let after = look(&pip);
    assert_eq!(
        (after.rect, after.drawn),
        (seen.rect, seen.rect),
        "it never moved"
    );
    assert!(ask(|engine| Ok(engine.pip.untouched())).unwrap());
    cover.destroy();
    lid.destroy();
    session.roundtrip();
    assert_eq!(under(&session, centre), Some(player.id().protocol_id()));

    // Two fingers pinch it, a third comes down beside it, and the device
    // gives the touch up, the third finger's end told first: the pinch is
    // over and the picture is let go.
    finger(
        &mut session,
        VirtualTouch::Down {
            id: 1,
            x: x - 50.0,
            y,
        },
    );
    finger(
        &mut session,
        VirtualTouch::Down {
            id: 2,
            x: x + 50.0,
            y,
        },
    );
    assert!(session.state.touch.taken());
    finger(
        &mut session,
        VirtualTouch::Down {
            id: 0,
            x: 100.0,
            y: 400.0,
        },
    );
    finger(
        &mut session,
        VirtualTouch::Motion {
            id: 2,
            x: x + 30.0,
            y,
        },
    );
    assert!(!ask(|engine| Ok(engine.pip.unpinched())).unwrap());
    assert_ne!(look(&pip).drawn.w, seen.rect.w, "held and pinched");
    finger(&mut session, VirtualTouch::Cancel);
    assert!(ask(|engine| Ok(engine.pip.unpinched() && engine.pip.untouched())).unwrap());
    session.caught_up();
    let after = look(&pip);
    assert_eq!(after.drawn, after.rect, "at rest, not held");
}

/// The example's rule for the player still says where it opens and how big;
/// it is a picture in picture all the same, and a hand takes it from there.
#[test]
fn a_rule_places_a_picture_in_picture() {
    use formalwm_core::model::Layer;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("pip-rule", HOST, &[test_display("TEST-1")]);
    let term = session.open("term");
    session.draw(&term, 400, 300);
    let player = session.open_titled("", "Picture in picture");
    session.draw(&player, 480, 270);
    session.caught_up();
    let pip = id_of("Picture in picture");
    let seen = look(&pip);
    assert!(seen.pip && seen.pinned && seen.layer == Layer::Pip);
    // 28% of either side is a box of 287x215; a video of 16:9 fills it across.
    assert_eq!((seen.rect.w, seen.rect.h), (287.0, 161.0));
    assert_eq!(
        (seen.rect.right(), seen.rect.bottom()),
        (WIDTH - 16.0, HEIGHT - 16.0),
        "the rule's corner and inset"
    );
    dragged(
        &pip,
        seen.rect,
        &[((-300.0, -200.0), 400.0), ((-600.0, -450.0), 800.0)],
    );
    session.caught_up();
    let (seen, area) = (look(&pip), picture_area("TEST-1"));
    assert_eq!((seen.rect.x, seen.rect.y), (area.x, area.y));
}

/// A rule's box smaller than the client's least size: the picture opens at
/// that size in the rule's corner, not hanging off it.
#[test]
fn a_rule_opens_a_picture_no_smaller_than_its_client_draws() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("pip-least", HOST, &[test_display("TEST-1")]);
    let (surface, top) = session.bare("Picture in picture");
    top.set_min_size(400, 225);
    session.commit(&surface);
    session.draw(&surface, 400, 225);
    settle();
    session.caught_up();
    let rect = look(&id_of("Picture in picture")).rect;
    assert_eq!((rect.w, rect.h), (400.0, 225.0));
    assert_eq!(
        (rect.right(), rect.bottom()),
        (WIDTH - 16.0, HEIGHT - 16.0),
        "the rule's corner and inset"
    );
}

/// A player of `size` whose toplevel the test keeps, at rest as a picture.
fn player(
    session: &mut Session,
    size: (i32, i32),
) -> (wl_surface::WlSurface, xdg_toplevel::XdgToplevel, String) {
    let (surface, top) = session.bare("Picture in picture");
    session.commit(&surface);
    session.draw(&surface, size.0, size.1);
    settle();
    session.caught_up();
    (surface, top, id_of("Picture in picture"))
}

/// The pointer takes a picture where `at` says from its rect and lets it go
/// `by` further on, its client drawing every size it is told.
fn pulled(
    session: &mut Session,
    (surface, top): (&wl_surface::WlSurface, &xdg_toplevel::XdgToplevel),
    at: impl Fn(formalwm_core::geom::Rect) -> (f64, f64),
    by: (f64, f64),
) {
    let (x, y) = at(look(&id_of("Picture in picture")).rect);
    session.pointer_to(x, y);
    session.button(ButtonState::Pressed);
    session.pointer_by(by.0, by.1);
    session.caught_up();
    let (w, h) = session.configured(top);
    session.draw(surface, w, h);
    session.button(ButtonState::Released);
    settle();
    session.caught_up();
    let (w, h) = session.configured(top);
    session.draw(surface, w, h);
    settle();
    session.caught_up();
}

#[test]
fn a_picture_keeps_its_ratio_however_often_it_is_resized() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for scale in ["1", "1.25", "1.5", "1.6"] {
        let host = format!(
            r#"{{ "terminal": "foot", "outputs": [{{ "name": "TEST-1", "scale": {scale} }}] }}"#
        );
        let mut session = Session::with_settings(
            "pip-ratio",
            &host,
            &[test_display("TEST-1")],
            &unruled_pictures(),
        );
        let (surface, top, pip) = player(&mut session, (320, 180));
        let size = |id: &str| {
            let rect = look(id).rect;
            (rect.w, rect.h)
        };
        assert_eq!(size(&pip), (320.0, 180.0), "at {scale}");
        let area = picture_area("TEST-1");
        // The band outside its frame: its left edge, its top, its corner.
        let left = |rect: formalwm_core::geom::Rect| (rect.x - 6.0, rect.center().1);
        let above = |rect: formalwm_core::geom::Rect| (rect.center().0, rect.y - 6.0);
        let corner = |rect: formalwm_core::geom::Rect| (rect.x - 5.0, rect.y - 5.0);
        let mut widths = std::collections::BTreeSet::new();
        for turn in 0..24 {
            let (dx, dy) = [(-13.0, 0.0), (9.0, -4.0), (0.0, -7.0), (3.0, 11.0)][turn % 4];
            match turn % 3 {
                0 => pulled(&mut session, (&surface, &top), left, (dx, dy)),
                1 => pulled(&mut session, (&surface, &top), above, (dx, dy)),
                _ => pulled(&mut session, (&surface, &top), corner, (dx, dy)),
            }
            let (w, h) = size(&pip);
            widths.insert(w as i64);
            assert_eq!(h, (w * 9.0 / 16.0).round(), "{w} at {scale}, turn {turn}");
            assert_eq!(session.configured(&top), (w as i32, h as i32), "at {scale}");
            let rect = look(&pip).rect;
            assert!(
                (rect.right() - area.right()).abs() <= 1.0
                    && (rect.bottom() - area.bottom()).abs() <= 1.0,
                "{rect:?} is in its corner of {area:?} at {scale}"
            );
        }
        assert!(widths.len() > 10, "the hand had it: {widths:?}");
        // Back to the width it opened at, it is what it opened as.
        let (w, _) = size(&pip);
        pulled(&mut session, (&surface, &top), left, (w - 320.0, 0.0));
        assert_eq!(size(&pip), (320.0, 180.0), "at {scale}");

        // As small and as large as it goes.
        pulled(&mut session, (&surface, &top), left, (900.0, 0.0));
        assert_eq!(size(&pip), (200.0, 113.0), "at {scale}");
        pulled(&mut session, (&surface, &top), corner, (-900.0, -900.0));
        let (w, h) = size(&pip);
        assert!(w > 320.0 && w <= (area.w * 0.6).round(), "{w} at {scale}");
        assert_eq!(h, (w * 9.0 / 16.0).round(), "at {scale}");
    }
}

/// A client that resizes as Chromium does: the commit that acks a configure
/// sets its window geometry to the new size and attaches the buffer it has,
/// and the buffer of that size comes with the next commit.
struct Lagging {
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    top: xdg_toplevel::XdgToplevel,
    id: String,
    drawn: (i32, i32),
}

impl Lagging {
    fn open(session: &mut Session, app_id: &str, size: (i32, i32)) -> Self {
        let (surface, xdg, top) = session.shell_surface(app_id);
        session.commit(&surface);
        xdg.set_window_geometry(0, 0, size.0, size.1);
        session.draw(&surface, size.0, size.1);
        settle();
        session.caught_up();
        let id = id_of(app_id);
        Lagging {
            surface,
            xdg,
            top,
            id,
            drawn: size,
        }
    }

    /// The first of the two commits, for a window told another size.
    fn acks(&mut self, session: &mut Session) -> (i32, i32) {
        let told = session.configured(&self.top);
        if told != (0, 0) && told != self.drawn {
            self.xdg.set_window_geometry(0, 0, told.0, told.1);
            session.draw(&self.surface, self.drawn.0, self.drawn.1);
        }
        told
    }

    fn catches_up(&mut self, session: &mut Session) {
        for _ in 0..4 {
            let drawn = self.drawn;
            self.drawn = match self.acks(session) {
                (0, 0) => drawn,
                told => told,
            };
            session.draw(&self.surface, self.drawn.0, self.drawn.1);
            settle();
            session.caught_up();
            if drawn == self.drawn {
                return;
            }
        }
    }

    /// The pointer takes it where `at` says and lets it go `by` further on,
    /// the second commit coming before the button is up or after it.
    fn pulled(
        &mut self,
        session: &mut Session,
        at: (f64, f64),
        by: (f64, f64),
        drawn_in_hand: bool,
    ) {
        session.pointer_to(at.0, at.1);
        session.button(ButtonState::Pressed);
        // More sizes in the hand than are kept of what a client was told.
        let steps = 2 * crate::engine::TOLD;
        for _ in 0..steps {
            session.pointer_by(by.0 / steps as f64, by.1 / steps as f64);
            ask(|engine| {
                engine.scene.finish();
                engine.present();
                Ok(())
            })
            .unwrap();
        }
        session.caught_up();
        let told = self.acks(session);
        if drawn_in_hand {
            self.drawn = told;
            session.draw(&self.surface, told.0, told.1);
        }
        session.button(ButtonState::Released);
        settle();
        session.caught_up();
        self.catches_up(session);
    }

    /// Its box in the model, and what the compositor draws: the client's
    /// slot in its frame.
    fn boxes(&self, session: &Session) -> ((f64, f64), (f64, f64)) {
        let rect = look(&self.id).rect;
        let decoration = session
            .state
            .window_decorations
            .values()
            .find(|decoration| decoration.snapshot.id == self.id)
            .unwrap();
        let slot = decoration.client_rect;
        (
            (rect.w, rect.h),
            (f64::from(slot.width), f64::from(slot.height)),
        )
    }
}

#[test]
fn a_picture_is_drawn_whole_when_its_buffer_lags_behind_its_geometry() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for scale in ["1", "1.25", "1.6"] {
        let host = format!(
            r#"{{ "terminal": "foot", "outputs": [{{ "name": "TEST-1", "scale": {scale} }}] }}"#
        );
        let mut session = Session::new("pip-lag", &host, &[test_display("TEST-1")]);
        let mut pip = Lagging::open(&mut session, "Picture in picture", (160, 90));
        let whole = |pip: &Lagging, session: &Session, when: &str| {
            let (rect, drawn) = pip.boxes(session);
            assert_eq!(drawn, rect, "{when} at {scale}");
            assert_eq!(rect.1, (rect.0 * 9.0 / 16.0).round(), "{when} at {scale}");
            let told = (f64::from(pip.drawn.0), f64::from(pip.drawn.1));
            assert_eq!(told, rect, "{when} at {scale}");
            rect
        };
        pip.catches_up(&mut session);
        let opened = whole(&pip, &session, "opened");
        assert!(opened.0 > 160.0, "the rule's box is another size");
        let mut sizes = std::collections::BTreeSet::new();
        for turn in 0..8 {
            let rect = look(&pip.id).rect;
            let by = [-60.0, 41.0, -13.0, 22.0][turn % 4];
            let (at, by) = if turn % 3 == 2 {
                ((rect.x - 5.0, rect.y - 5.0), (by, by * 0.4))
            } else {
                ((rect.x - 6.0, rect.center().1), (by, 0.0))
            };
            pip.pulled(&mut session, at, by, turn % 2 == 0);
            let (w, _) = whole(&pip, &session, "pulled");
            sizes.insert(w as i64);
        }
        assert!(sizes.len() > 4, "the hand had it: {sizes:?}");

        // A video of another shape, drawn the same way: the new geometry
        // over the old buffer is no shape of its own.
        let (w, h) = ((pip.drawn.0 - 8), (pip.drawn.0 - 8) * 3 / 4);
        pip.xdg.set_window_geometry(0, 0, w, h);
        session.draw(&pip.surface, pip.drawn.0, pip.drawn.1);
        session.caught_up();
        let ((_, kept), _) = pip.boxes(&session);
        assert_eq!(kept, f64::from(pip.drawn.1), "at {scale}");
        pip.drawn = (w, h);
        session.draw(&pip.surface, w, h);
        pip.catches_up(&mut session);
        let (rect, drawn) = pip.boxes(&session);
        assert_eq!(drawn, rect, "another video at {scale}");
        assert!((rect.1 - rect.0 * 0.75).abs() <= 1.0, "{rect:?} at {scale}");
    }
}

#[test]
fn a_float_is_drawn_whole_when_its_buffer_lags_behind_its_geometry() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for scale in ["1", "1.25", "1.6"] {
        let host = format!(
            r#"{{ "terminal": "foot", "outputs": [{{ "name": "TEST-1", "scale": {scale} }}] }}"#
        );
        let mut session = Session::new("float-lag", &host, &[test_display("TEST-1")]);
        rule(
            "float",
            rules::Effect {
                float: Some(true),
                ..Default::default()
            },
        );
        let mut float = Lagging::open(&mut session, "float", (300, 200));
        // Wider and lower in one go, so that the new geometry over the old
        // buffer is a size it was never told.
        for (turn, by) in [(60.0, -40.0), (-31.0, 22.0), (17.0, 13.0), (-24.0, -8.0)]
            .into_iter()
            .cycle()
            .take(8)
            .enumerate()
        {
            let rect = look(&float.id).rect;
            let want = (rect.w + by.0, rect.h + by.1);
            let at = (rect.right() + 5.0, rect.bottom() + 5.0);
            float.pulled(&mut session, at, by, turn % 2 == 0);
            let (rect, drawn) = float.boxes(&session);
            assert!(
                (rect.0 - want.0).abs() <= 1.0 && (rect.1 - want.1).abs() <= 1.0,
                "{rect:?} for {want:?} at {scale}"
            );
            assert_eq!(drawn, rect, "pulled at {scale}");
        }
    }
}

/// A window of any size told another, over the socket or by a bind: nothing
/// is in a hand.
#[test]
fn a_float_put_somewhere_keeps_that_size_when_its_buffer_lags_behind_its_geometry() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("put-lag", HOST, &[test_display("TEST-1")]);
    rule(
        "float",
        rules::Effect {
            float: Some(true),
            ..Default::default()
        },
    );
    let mut float = Lagging::open(&mut session, "float", (300, 200));
    for (w, h) in [(400.0, 150.0), (250.0, 260.0), (500.0, 300.0)] {
        let id = float.id.clone();
        ask(move |engine| {
            let at = engine
                .model
                .window(&id)
                .ok_or("not in the model")?
                .float_rect;
            engine
                .model
                .place(&id, formalwm_core::geom::Rect::new(at.x, at.y, w, h));
            engine.scene.sync(&engine.model);
            engine.scene.land(&id);
            engine.commit();
            Ok(())
        })
        .unwrap();
        session.caught_up();
        float.catches_up(&mut session);
        assert_eq!(float.boxes(&session), ((w, h), (w, h)));
    }
}

/// The ratio is the client's: one that draws a video of another shape has
/// its picture follow, and one that will not be smaller is not asked to be.
#[test]
fn a_picture_follows_its_client_to_another_shape() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let host = r#"{ "terminal": "foot", "outputs": [{ "name": "TEST-1", "scale": 1.25 }] }"#;
    let mut session = Session::with_settings(
        "pip-shape",
        host,
        &[test_display("TEST-1")],
        &unruled_pictures(),
    );
    let (surface, top, pip) = player(&mut session, (320, 180));
    let left = |rect: formalwm_core::geom::Rect| (rect.x - 6.0, rect.center().1);
    let area = picture_area("TEST-1");
    let held = |id: &str| {
        let rect = look(id).rect;
        assert_eq!(rect.right(), area.right().round());
        assert_eq!(rect.bottom(), area.bottom().round());
        (rect.w, rect.h)
    };
    // A portrait video, in the corner the last one was in.
    session.draw(&surface, 210, 280);
    settle();
    session.caught_up();
    assert_eq!(held(&pip), (210.0, 280.0));
    assert_eq!(session.configured(&top), (210, 280));
    pulled(&mut session, (&surface, &top), left, (-30.0, 0.0));
    assert_eq!(held(&pip), (240.0, 320.0));
    // And back, drawn while the hand had the portrait one.
    let (x, y) = left(look(&pip).rect);
    session.pointer_to(x, y);
    session.button(ButtonState::Pressed);
    session.pointer_by(-9.0, 0.0);
    session.caught_up();
    session.draw(&surface, 384, 216);
    assert_eq!(held(&pip), (249.0, 332.0), "the hand's");
    session.button(ButtonState::Released);
    settle();
    session.caught_up();
    assert_eq!(held(&pip), (384.0, 216.0));
    // Told a size, it first draws one it was told before.
    pulled(&mut session, (&surface, &top), left, (64.0, 0.0));
    assert_eq!(held(&pip), (320.0, 180.0));
    let (x, y) = left(look(&pip).rect);
    session.pointer_to(x, y);
    session.button(ButtonState::Pressed);
    session.pointer_by(-32.0, 0.0);
    session.caught_up();
    session.button(ButtonState::Released);
    settle();
    session.draw(&surface, 320, 180);
    settle();
    session.caught_up();
    assert_eq!(held(&pip), (352.0, 198.0), "a late buffer");

    // It can be no narrower than this.
    top.set_min_size(300, 0);
    session.draw(&surface, 352, 198);
    pulled(&mut session, (&surface, &top), left, (200.0, 0.0));
    assert_eq!(held(&pip), (300.0, 169.0));

    // Put somewhere over the socket it fills the box as far as it can.
    let mut socket = session.socket();
    let public = ask(|engine| Ok(engine.public(&pip))).unwrap();
    let request = json!({ "id": public, "x": 10, "y": 10, "width": 400, "height": 400 });
    session.call(&mut socket, proto::method::WINDOW_PLACE, request);
    session.caught_up();
    let rect = look(&pip).rect;
    assert_eq!((rect.x, rect.y, rect.w, rect.h), (10.0, 10.0, 400.0, 225.0));
}

#[test]
fn a_stashed_picture_leaves_a_tab_that_brings_it_back() {
    use formalwm_core::pip::{Side, TAB};
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for (scale, framed) in [(1.0, true), (1.25, true), (1.6, true), (1.25, false)] {
        let host = format!(
            r#"{{ "terminal": "foot", "outputs": [{{ "name": "TEST-1", "scale": {scale} }}] }}"#
        );
        let mut session = Session::with_settings(
            "pip-stash",
            &host,
            &[test_display("TEST-1")],
            &unruled_pictures(),
        );
        rule(
            "Picture in picture",
            rules::Effect {
                frame: Some(framed),
                ..Default::default()
            },
        );
        let output = ask(|engine| {
            let output = engine.model.output("TEST-1").ok_or("no output")?;
            Ok(output.geo.rect)
        })
        .unwrap();
        let width = output.w;
        let term = session.open("term");
        session.draw(&term, 400, 300);
        let term_id = id_of("term");
        let (surface, top, pip) = player(&mut session, (320, 180));
        let hit = |session: &Session, at: (f64, f64)| session.state.window_id_under(at.into());

        for side in [Side::Right, Side::Left] {
            let way = if side == Side::Right { 1.0 } else { -1.0 };
            if side == Side::Left {
                let from = look(&pip).rect;
                let across = picture_area("TEST-1").x - from.x;
                dragged(&pip, from, &[((across, 0.0), 800.0)]);
                session.caught_up();
            }
            let rest = look(&pip).rect;
            let stash = |session: &mut Session| {
                let from = look(&pip).rect;
                let path = [((way * 40.0, 0.0), 16.0), ((way * 90.0, 0.0), 32.0)];
                dragged(&pip, from, &path);
                session.caught_up();
                session.caught_up();
            };
            stash(&mut session);
            let seen = look(&pip);
            assert!(
                seen.rect.x > width || seen.rect.right() < 0.0,
                "off screen: {:?}",
                seen.rect
            );
            assert!(!seen.idle && seen.live, "it goes on playing");
            let (on, tab) = tab_of(&pip).expect("a tab");
            assert_eq!((on, tab.w, tab.h), (side, TAB.0, TAB.1));
            let edge = if side == Side::Right {
                width - TAB.0
            } else {
                0.0
            };
            assert!((tab.x - edge).abs() < 0.01, "{} at {scale}", tab.x);
            // Its box is the picture's and nothing around it is.
            let centre = tab.center();
            for dx in [-TAB.0 / 2.0 + 2.0, 0.0, TAB.0 / 2.0 - 2.0] {
                let at = (centre.0 + dx, centre.1);
                assert_eq!(hit(&session, at).as_deref(), Some(pip.as_str()), "{at:?}");
                assert!(session.state.surface_under(at.into()).is_none());
            }
            for (dx, dy) in [
                (-way * (TAB.0 / 2.0 + 3.0), 0.0),
                (0.0, TAB.1 / 2.0 + 3.0),
                (0.0, -TAB.1 / 2.0 - 3.0),
            ] {
                let at = (centre.0 + dx, centre.1 + dy);
                assert_ne!(hit(&session, at).as_deref(), Some(pip.as_str()), "{at:?}");
            }

            // A click on it.
            session.pointer_to(centre.0, centre.1);
            session.click();
            session.caught_up();
            assert_eq!(look(&pip).rect, rest, "{side:?} at {scale}");
            assert_eq!(tab_of(&pip), None);

            // Pulled inward, the picture is in the hand.
            stash(&mut session);
            session.pointer_to(centre.0, centre.1);
            session.button(ButtonState::Pressed);
            session.pointer_by(-way * 12.0, 0.0);
            session.state.refresh_window_decorations().unwrap();
            session.roundtrip();
            let held = look(&pip).rect;
            for _ in 0..3 {
                session.pointer_by(-way * 30.0, 0.0);
                session.state.refresh_window_decorations().unwrap();
                session.roundtrip();
            }
            let moved = look(&pip).rect.x - held.x;
            assert!(
                (moved + way * 90.0).abs() <= 30.0,
                "under the hand: {moved}"
            );
            std::thread::sleep(Duration::from_millis(150));
            session.button(ButtonState::Released);
            session.caught_up();
            assert_eq!(look(&pip).rect, rest, "{side:?} at {scale}");

            // Let go where it was taken, it stays behind its edge.
            stash(&mut session);
            session.pointer_to(centre.0, centre.1);
            session.button(ButtonState::Pressed);
            for dx in [-way * 14.0, way * 14.0] {
                session.pointer_by(dx, 0.0);
                session.state.refresh_window_decorations().unwrap();
                session.roundtrip();
            }
            std::thread::sleep(Duration::from_millis(150));
            session.button(ButtonState::Released);
            session.caught_up();
            assert!(tab_of(&pip).is_some(), "{side:?} at {scale}");

            // A tap, and a finger that pulls it inward.
            let (x, y) = centre;
            session
                .state
                .inject_touch(VirtualTouch::Down { id: 0, x, y });
            session.roundtrip();
            session.state.inject_touch(VirtualTouch::Up { id: 0 });
            session.roundtrip();
            session.caught_up();
            assert_eq!(look(&pip).rect, rest, "{side:?} at {scale}");
            stash(&mut session);
            session
                .state
                .inject_touch(VirtualTouch::Down { id: 0, x, y });
            session.roundtrip();
            for step in 1..=5 {
                let x = x - way * 20.0 * f64::from(step);
                session
                    .state
                    .inject_touch(VirtualTouch::Motion { id: 0, x, y });
                session.roundtrip();
            }
            assert!(session.state.touch.taken());
            // Held still before the lift, as the pointer's pull is: 100 px
            // let go in the same few milliseconds is a flick, which may
            // carry it to the far corner.
            std::thread::sleep(Duration::from_millis(150));
            session.state.inject_touch(VirtualTouch::Up { id: 0 });
            session.roundtrip();
            session.caught_up();
            assert_eq!(look(&pip).rect, rest, "{side:?} at {scale}");
        }

        // Over a fullscreen window, and gone with its client.
        ask(|engine| {
            engine.toggle_fullscreen(&term_id);
            Ok(())
        })
        .unwrap();
        for _ in 0..3 {
            session.roundtrip();
            session.state.refresh_window_decorations().unwrap();
        }
        session.draw(&term, output.w.ceil() as i32, output.h.ceil() as i32);
        session.caught_up();
        let from = look(&pip).rect;
        dragged(&pip, from, &[((-40.0, 0.0), 16.0), ((-90.0, 0.0), 32.0)]);
        session.caught_up();
        session.caught_up();
        let at = tab_of(&pip).expect("a tab").1.center();
        assert_eq!(hit(&session, at).as_deref(), Some(pip.as_str()));
        let first = session.state.space.outputs().next().cloned().unwrap();
        assert!(!session.state.output_has_topmost_fullscreen_window(&first));
        top.destroy();
        surface.destroy();
        session.roundtrip();
        session.caught_up();
        assert_eq!(hit(&session, at).as_deref(), Some(term_id.as_str()));
        assert!(ask(|engine| Ok(engine.model.window(&pip).is_none())).unwrap());
    }
}

#[test]
fn a_window_that_asks_to_be_maximized_before_it_draws_opens_as_a_column() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("open-maximized", HOST, &[test_display("TEST-1")]);
    let files = session.open("files");
    session.draw(&files, 400, 300);
    settle();
    let column = tile_rect("files").width;

    // A GTK app restoring a maximized session asks before its first commit.
    let (early, early_top) = session.bare("asks-early");
    early_top.set_maximized();
    session.commit(&early);
    let told = session.configured(&early_top);
    assert!(
        f64::from(told.0) < WIDTH / 2.0,
        "told a column's size: {told:?}"
    );
    session.draw(&early, told.0, told.1);
    settle();
    assert_eq!(
        tile_rect("asks-early").width,
        column,
        "a column of the default width"
    );
    assert_eq!(
        tile_rect("files").width,
        column,
        "its neighbour left as it was"
    );

    // Asked between the first configure and the first buffer, still unmapped.
    let (late, late_top) = session.bare("asks-late");
    session.commit(&late);
    late_top.set_maximized();
    session.roundtrip();
    let told = session.configured(&late_top);
    session.draw(&late, told.0, told.1);
    settle();
    assert_eq!(tile_rect("asks-late").width, column);

    // Once drawn, the same request maximizes it.
    late_top.set_maximized();
    assert!(session.until(|| f64::from(tile_rect("asks-late").width) > WIDTH * 0.9));

    // Fullscreen asked before the first commit still opens fullscreen.
    let (full, full_top) = session.bare("asks-full");
    full_top.set_fullscreen(None);
    session.commit(&full);
    assert_eq!(
        session.configured(&full_top),
        (WIDTH as i32, HEIGHT as i32),
        "fullscreen from the start"
    );

    for top in [early_top, late_top, full_top] {
        top.destroy();
    }
    session.roundtrip();
}

/// Every configure a toplevel was sent so far.
fn configures(session: &mut Session, toplevel: &xdg_toplevel::XdgToplevel) -> Vec<Configure> {
    session.state.refresh_window_decorations().unwrap();
    session.roundtrip();
    session
        .client
        .log
        .get(&toplevel.id())
        .cloned()
        .unwrap_or_default()
}

/// The model's focus given to an app's window, as a click gives it.
fn focus_app(session: &mut Session, app_id: &str) {
    let id = id_of_app(app_id);
    session.turn(move |engine| {
        engine.model.focus_window(&id);
        engine.commit();
        Ok(())
    });
    settle();
    session.caught_up();
}

/// A native game fullscreen before its first commit, as a tile, and a
/// fixed-size one fullscreen at map, as Wine's X11 window floats, both on
/// the g815's desk beside two tiles: each is configured once at the
/// output's size before it draws, and whatever then takes the focus, the
/// view, the keyboard or the screen, only its activated state changes.
/// A tile on the portable's hidden workspace is not configured at all.
#[test]
fn a_fullscreen_window_keeps_its_size_whatever_takes_the_focus() {
    use xdg_toplevel::State;
    const SUPER: u32 = 125;
    let key = |number: u32| number + 1;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = g815("fullscreen-kept");
    let desk = (2560, 1440);
    let full = State::Fullscreen as u32;
    let activated = State::Activated as u32;
    rule(
        "native-game",
        rules::Effect {
            content: Some("game".into()),
            ..Default::default()
        },
    );

    session.chord(&[SUPER, key(8)]);
    let (far, far_top) = session.bare("far");
    session.commit(&far);
    let told = session.configured(&far_top);
    session.draw(&far, told.0, told.1);
    session.chord(&[SUPER, key(4)]);
    session.chord(&[SUPER, key(1)]);
    settle();
    session.caught_up();
    let far_seen = configures(&mut session, &far_top).len();

    for app in ["left", "right"] {
        let (tile, top) = session.bare(app);
        session.commit(&tile);
        let told = session.configured(&top);
        session.draw(&tile, told.0, told.1);
    }

    let (game, game_top) = session.bare("native-game");
    game_top.set_fullscreen(None);
    session.commit(&game);
    let first = configures(&mut session, &game_top);
    assert_eq!(first.len(), 1, "one configure before it draws: {first:?}");
    assert_eq!(first[0].0, desk);
    assert!(first[0].1.contains(&full));
    session.draw(&game, desk.0, desk.1);

    let (fixed, fixed_top) = session.bare("fixed-game");
    fixed_top.set_min_size(800, 600);
    fixed_top.set_max_size(800, 600);
    fixed_top.set_fullscreen(None);
    session.commit(&fixed);
    let first = configures(&mut session, &fixed_top);
    assert_eq!(first.len(), 1, "one configure before it draws: {first:?}");
    assert_eq!(first[0].0, desk);
    assert!(first[0].1.contains(&full));
    session.draw(&fixed, 800, 600);
    settle();
    session.caught_up();
    let fixed_id = id_of_app("fixed-game");
    assert!(look(&fixed_id).floating, "it floats");

    // Each window's configures, its activated state left out: one size and
    // one set of states from the first to the last.
    let unchanged = |session: &mut Session, what: &str| {
        for top in [&game_top, &fixed_top] {
            let seen = configures(session, top);
            for (size, states) in &seen {
                let mut states: Vec<u32> =
                    states.iter().copied().filter(|s| *s != activated).collect();
                states.sort();
                assert_eq!((*size, states), (desk, vec![full]), "{what}: {seen:?}");
            }
        }
        assert_eq!(
            configures(session, &far_top).len(),
            far_seen,
            "{what}: the portable's hidden tile"
        );
    };
    unchanged(&mut session, "opened");

    for app in ["left", "right", "native-game", "fixed-game", "native-game"] {
        focus_app(&mut session, app);
        unchanged(&mut session, app);
    }

    let (helper, helper_top) = session.bare("helper");
    helper_top.set_min_size(300, 200);
    helper_top.set_max_size(300, 200);
    session.commit(&helper);
    session.draw(&helper, 300, 200);
    settle();
    session.caught_up();
    assert_eq!(focused_app().as_deref(), Some("helper"));
    unchanged(&mut session, "a float mapped and focused");

    session.chord(&[SUPER, key(2)]);
    session.chord(&[SUPER, key(1)]);
    settle();
    session.caught_up();
    unchanged(&mut session, "the workspace away and back");

    for open in [true, false] {
        session.turn(move |engine| {
            engine.set_overview(Some(open));
            engine.commit();
            Ok(())
        });
        settle();
        session.caught_up();
    }
    unchanged(&mut session, "the overview");

    let (layer, layer_surface) = session.layer();
    settle();
    session.caught_up();
    layer.destroy();
    layer_surface.destroy();
    session.roundtrip();
    settle();
    session.caught_up();
    unchanged(&mut session, "a layer with the keyboard");

    let (toasts, toasts_top) = session.bare("toast-app");
    toasts_top.set_title("Notifications".into());
    toasts_top.set_min_size(380, 500);
    toasts_top.set_max_size(380, 500);
    session.commit(&toasts);
    session.draw(&toasts, 380, 500);
    settle();
    session.caught_up();
    unchanged(&mut session, "a notification");

    session.chord(&[SUPER, key(4)]);
    session.chord(&[SUPER, key(1)]);
    settle();
    session.caught_up();
    unchanged(&mut session, "another output focused");

    // The game on top with the keyboard: a helper asking for it is marked
    // instead.
    focus_app(&mut session, "native-game");
    let window = handle("helper");
    session.turn(move |engine| {
        engine.activated(window);
        Ok(())
    });
    assert_eq!(focused_app().as_deref(), Some("native-game"));
    assert!(
        state()
            .windows
            .iter()
            .any(|w| w.app_id == "helper" && w.urgent)
    );
    unchanged(&mut session, "an activation under the game");
}

/// A native game fullscreen and focused on the g815's desk beside a tile,
/// and another client's window mapping on its workspace, as Steam's main
/// window does over a Proton game: the game keeps the keyboard, its size,
/// its place and its fullscreen, and the new window waits beside it, urgent.
#[test]
fn a_fullscreen_game_keeps_the_focus_when_another_client_maps_a_window() {
    use xdg_toplevel::State;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = g815("game-kept");
    let desk = (2560, 1440);
    rule(
        "native-game",
        rules::Effect {
            content: Some("game".into()),
            ..Default::default()
        },
    );

    let (left, left_top) = session.bare("left");
    session.commit(&left);
    let told = session.configured(&left_top);
    session.draw(&left, told.0, told.1);
    let (game, game_top) = session.bare("native-game");
    game_top.set_fullscreen(None);
    session.commit(&game);
    session.draw(&game, desk.0, desk.1);
    settle();
    session.caught_up();
    assert_eq!(focused_app().as_deref(), Some("native-game"));
    let at = shown("native-game");
    let seen = configures(&mut session, &game_top).len();

    let mut peer = session.connect();
    session.swap(&mut peer);
    let (steam, steam_top) = session.bare("steam");
    session.commit(&steam);
    let told = session.configured(&steam_top);
    session.draw(&steam, told.0, told.1);
    session.swap(&mut peer);
    settle();
    session.caught_up();

    assert_eq!(focused_app().as_deref(), Some("native-game"));
    assert_eq!(shown("native-game"), at);
    let after = configures(&mut session, &game_top);
    for (size, states) in &after[seen..] {
        assert_eq!(*size, desk, "{after:?}");
        assert!(states.contains(&(State::Fullscreen as u32)), "{after:?}");
        assert!(states.contains(&(State::Activated as u32)), "{after:?}");
    }
    let state = state();
    let game = state.windows.iter().find(|w| w.app_id == "native-game");
    assert!(game.is_some_and(|w| w.fullscreen && w.focused), "{game:?}");
    assert!(
        state
            .windows
            .iter()
            .any(|w| w.app_id == "steam" && w.urgent)
    );
}

/// The live desk: a scale 1 monitor and a taller one at 1.25 right of it,
/// as Xwayland's satellite sees them.
const DESK_AND_TALL: &str = r#"{
  "outputs": [
    { "name": "HDMI-A-1", "position": [0, 0], "scale": 1.0, "workspaces": [1, 2], "defaultWorkspace": 1 },
    { "name": "DP-2", "position": [2560, 0], "scale": 1.25, "workspaces": [4, 5], "defaultWorkspace": 4 }
  ],
  "directScanout": false
}"#;

fn desk_and_tall(test: &str) -> Session {
    let display = |name, size| Screen {
        name,
        identity: ["test", name, ""],
        size,
        refresh: 60_000,
    };
    Session::new(
        test,
        DESK_AND_TALL,
        &[
            display("HDMI-A-1", (2560, 1440)),
            display("DP-2", (2560, 2880)),
        ],
    )
}

impl Session {
    /// The client's wl_output for the output named `name`.
    fn output_named(&mut self, name: &str) -> wl_output::WlOutput {
        let qh = self.queue.handle();
        let globals: Vec<u32> = self
            .client
            .globals
            .iter()
            .filter(|(interface, _)| interface == "wl_output")
            .map(|(_, global)| *global)
            .collect();
        let bound: Vec<wl_output::WlOutput> = globals
            .into_iter()
            .map(|global| self.registry.bind(global, 4, &qh, ()))
            .collect();
        self.roundtrip();
        bound
            .into_iter()
            .find(|output| self.client.outputs.get(&output.id()).map(String::as_str) == Some(name))
            .unwrap_or_else(|| panic!("no wl_output named {name}"))
    }
}

/// An X11 game asks for fullscreen on the monitor its window sits on before
/// its first commit, while the keyboard is on the other output at 1.25: it
/// opens there, configured once at that output's size, never the focused
/// output's or a tile's, and stays fullscreen on it once drawn.
#[test]
fn a_game_asking_for_fullscreen_on_an_output_opens_there_whatever_has_the_focus() {
    use xdg_toplevel::State;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = desk_and_tall("fullscreen-named-output");
    rule(
        "steam_app_1",
        rules::Effect {
            content: Some("game".into()),
            ..Default::default()
        },
    );
    session.turn(|engine| {
        engine.model.focus_output("DP-2");
        engine.commit();
        Ok(())
    });
    let (tall, tall_top) = session.bare("tall");
    session.commit(&tall);
    let told = session.configured(&tall_top);
    session.draw(&tall, told.0, told.1);
    settle();
    session.caught_up();
    assert_eq!(
        ask(|engine| Ok(engine.model.focused_output.clone())).unwrap(),
        "DP-2"
    );

    let desk = session.output_named("HDMI-A-1");
    let (game, game_top) = session.bare("steam_app_1");
    game_top.set_fullscreen(Some(&desk));
    session.commit(&game);
    let first = configures(&mut session, &game_top);
    assert_eq!(first.len(), 1, "one configure before it draws: {first:?}");
    assert_eq!(first[0].0, (2560, 1440), "{first:?}");
    assert!(
        first[0].1.contains(&(State::Fullscreen as u32)),
        "{first:?}"
    );
    // Wine fixes a borderless window's size by its first buffer, which
    // places it again as a float.
    game_top.set_min_size(2560, 1440);
    game_top.set_max_size(2560, 1440);
    session.draw(&game, 2560, 1440);
    settle();
    session.caught_up();

    let id = id_of_app("steam_app_1");
    assert!(look(&id).floating, "placed again as a float");
    assert_eq!(look(&id).output, "HDMI-A-1");
    let game = state()
        .windows
        .into_iter()
        .find(|w| w.app_id == "steam_app_1");
    assert!(game.as_ref().is_some_and(|w| w.fullscreen), "{game:?}");
    for (size, states) in configures(&mut session, &game_top) {
        assert_eq!(size, (2560, 1440));
        assert!(states.contains(&(State::Fullscreen as u32)));
    }
}

/// A borderless game fullscreen on the desk, Wine's fixed size floating it,
/// a tile of another client taking the focus on the same workspace and the
/// game picked again: every configure the game gets is the desk's rect in
/// the fullscreen state, it never leaves the desk, and a move its client
/// asks for while fullscreen leaves it where it is.
#[test]
fn a_fullscreen_game_behind_a_tile_and_back_is_only_ever_told_its_monitor() {
    use xdg_toplevel::State;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = desk_and_tall("fullscreen-game-behind");
    rule(
        "steam_app_4",
        rules::Effect {
            content: Some("game".into()),
            ..Default::default()
        },
    );
    let desk = session.output_named("HDMI-A-1");
    let (game, game_top) = session.bare("steam_app_4");
    game_top.set_min_size(2560, 1440);
    game_top.set_max_size(2560, 1440);
    game_top.set_fullscreen(Some(&desk));
    session.commit(&game);
    session.draw(&game, 2560, 1440);
    settle();
    session.caught_up();
    let id = id_of_app("steam_app_4");
    assert_eq!(look(&id).output, "HDMI-A-1");

    let mut peer = session.connect();
    session.swap(&mut peer);
    let (pacer, pacer_top) = session.bare("pacer");
    session.commit(&pacer);
    let told = session.configured(&pacer_top);
    session.draw(&pacer, told.0, told.1);
    session.swap(&mut peer);
    settle();
    session.caught_up();
    focus_app(&mut session, "pacer");
    assert_eq!(focused_app().as_deref(), Some("pacer"));
    focus_app(&mut session, "steam_app_4");
    assert_eq!(focused_app().as_deref(), Some("steam_app_4"));

    let window = handle("steam_app_4");
    session.turn(move |engine| {
        use shojiwm_rs::ssd::{
            PointerModifierStateSnapshot, WindowMoveEventSnapshot, WindowMovePhaseSnapshot as Move,
            WindowMoveSourceSnapshot, WindowPositionSnapshot, WindowResizePointSnapshot as Point,
        };
        let rect = WindowPositionSnapshot {
            x: 0.0,
            y: 0.0,
            width: 2560.0,
            height: 1440.0,
        };
        for (phase, by) in [
            (Move::Start, 0.0),
            (Move::Update, 100.0),
            (Move::End, 100.0),
        ] {
            let event = WindowMoveEventSnapshot {
                source: WindowMoveSourceSnapshot::Xwayland,
                phase,
                start_pointer: Point { x: 500.0, y: 500.0 },
                current_pointer: Point {
                    x: 500.0 + by,
                    y: 500.0 + by,
                },
                delta: Point { x: by, y: by },
                start_rect: rect,
                current_rect: WindowPositionSnapshot {
                    x: by,
                    y: by,
                    ..rect
                },
                output_name: Some("HDMI-A-1".into()),
                modifiers: PointerModifierStateSnapshot {
                    logo: false,
                    alt: false,
                    ctrl: false,
                    shift: false,
                },
                timestamp: 0,
            };
            engine.window_move(window, &event);
        }
        Ok(())
    });
    settle();
    session.caught_up();

    let seen = configures(&mut session, &game_top);
    for (size, states) in &seen {
        assert_eq!(*size, (2560, 1440), "{seen:?}");
        assert!(states.contains(&(State::Fullscreen as u32)), "{seen:?}");
    }
    let game_state = state()
        .windows
        .into_iter()
        .find(|w| w.app_id == "steam_app_4");
    assert!(
        game_state
            .as_ref()
            .is_some_and(|w| w.fullscreen && w.focused),
        "{game_state:?}"
    );
    assert_eq!(look(&id).drawn.x, 0.0);
    let entered = session
        .client
        .entered
        .get(&game.id())
        .cloned()
        .unwrap_or_default();
    assert!(
        entered.iter().all(|(_, name)| name == "HDMI-A-1") && entered.iter().all(|(on, _)| *on),
        "{entered:?}"
    );
}

/// A game fullscreen as a tile on the desk, Steam's window a tile of
/// another client behind it, and `window.focus` on Steam as the IPC does
/// it: the game, behind, is told only the desk's rect in the fullscreen
/// state. Its client leaving fullscreen while behind, as Wine does when it
/// loses the focus, leaves it fullscreen behind Steam, and focusing it
/// again brings it on top in the fullscreen state with no request of its
/// own.
#[test]
fn a_tiled_game_behind_a_focused_tile_stays_fullscreen_and_comes_back_on_top() {
    use xdg_toplevel::State;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = desk_and_tall("fullscreen-game-tile-behind");
    rule(
        "steam_app_5",
        rules::Effect {
            content: Some("game".into()),
            ..Default::default()
        },
    );
    session.turn(|engine| {
        engine.model.focus_output("HDMI-A-1");
        engine.commit();
        Ok(())
    });
    let mut peer = session.connect();
    session.swap(&mut peer);
    let (steam, steam_top) = session.bare("steam");
    session.commit(&steam);
    let told = session.configured(&steam_top);
    session.draw(&steam, told.0, told.1);
    session.swap(&mut peer);
    settle();
    session.caught_up();

    let desk = session.output_named("HDMI-A-1");
    let (game, game_top) = session.bare("steam_app_5");
    game_top.set_fullscreen(Some(&desk));
    session.commit(&game);
    session.draw(&game, 2560, 1440);
    settle();
    session.caught_up();
    let id = id_of_app("steam_app_5");
    assert!(!look(&id).floating, "a tile");
    assert_eq!(focused_app().as_deref(), Some("steam_app_5"));
    let seen = configures(&mut session, &game_top).len();

    let ipc_focus = |session: &mut Session, app: &str| {
        let id = id_of_app(app);
        session.turn(move |engine| {
            if engine.model.focus_window(&id) {
                engine.commit();
            }
            Ok(())
        });
        settle();
        session.caught_up();
    };
    ipc_focus(&mut session, "steam");
    assert_eq!(focused_app().as_deref(), Some("steam"));
    let behind = configures(&mut session, &game_top);
    for (size, states) in &behind[seen..] {
        assert_eq!(*size, (2560, 1440), "{behind:?}");
        assert!(states.contains(&(State::Fullscreen as u32)), "{behind:?}");
    }

    let seen = behind.len();
    game_top.unset_fullscreen();
    session.roundtrip();
    settle();
    session.caught_up();
    assert!(!look(&id).floating, "still its column");
    assert_eq!(
        ask({
            let id = id.clone();
            move |engine| Ok(engine.model.big_of(&id))
        })
        .unwrap(),
        Some(Big::Fullscreen),
        "kept fullscreen behind"
    );
    let after = configures(&mut session, &game_top);
    for (size, _) in &after[seen..] {
        assert_eq!(*size, (2560, 1440), "{after:?}");
    }

    let seen = after.len();
    ipc_focus(&mut session, "steam_app_5");
    assert_eq!(focused_app().as_deref(), Some("steam_app_5"));
    let back = configures(&mut session, &game_top);
    let last = back.last().cloned().unwrap();
    assert!(back.len() > seen, "told again: {back:?}");
    assert_eq!(last.0, (2560, 1440), "{back:?}");
    assert!(last.1.contains(&(State::Fullscreen as u32)), "{back:?}");
    assert!(last.1.contains(&(State::Activated as u32)), "{back:?}");
    let game_state = state()
        .windows
        .into_iter()
        .find(|w| w.app_id == "steam_app_5");
    assert!(
        game_state.is_some_and(|w| w.fullscreen && w.focused),
        "fullscreen on top"
    );
}

/// A borderless game, its size fixed as Wine fixes it, leaves fullscreen of
/// its own accord: it floats at the size it says it is in the middle of its
/// output and is never told a tile's size. A game whose size is free tiles.
#[test]
fn a_fixed_size_game_leaving_fullscreen_floats_at_its_own_size() {
    use xdg_toplevel::State;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = desk_and_tall("fullscreen-game-leaves");
    rule(
        "steam_app_2",
        rules::Effect {
            content: Some("game".into()),
            ..Default::default()
        },
    );
    rule(
        "steam_app_3",
        rules::Effect {
            content: Some("game".into()),
            ..Default::default()
        },
    );

    // Fixed only once it is up, so it fullscreens as a tile, as Proton's
    // window did.
    let (game, game_top) = session.bare("steam_app_2");
    game_top.set_fullscreen(None);
    session.commit(&game);
    let desk = session.configured(&game_top);
    session.draw(&game, desk.0, desk.1);
    settle();
    session.caught_up();
    assert!(!look(&id_of_app("steam_app_2")).floating);
    game_top.set_min_size(desk.0, desk.1);
    game_top.set_max_size(desk.0, desk.1);
    session.draw(&game, desk.0, desk.1);
    settle();
    session.caught_up();
    let seen = configures(&mut session, &game_top).len();

    // Windowed at 1600x900 in its own settings: Wine drops the state, then
    // fixes the new size and draws it.
    let id = id_of_app("steam_app_2");
    let origin = ask({
        let id = id.clone();
        move |engine| {
            let output = engine.model.output_of(&id).ok_or("on no output")?;
            Ok(engine.model.output(&output).ok_or("no output")?.geo.rect)
        }
    })
    .unwrap();
    game_top.unset_fullscreen();
    session.roundtrip();
    settle();
    session.caught_up();
    assert!(look(&id).floating, "it floats");
    game_top.set_min_size(1600, 900);
    game_top.set_max_size(1600, 900);
    session.draw(&game, 1600, 900);
    settle();
    session.caught_up();
    let seen_now = look(&id);
    assert!(seen_now.floating, "it floats");
    assert_eq!((seen_now.rect.w, seen_now.rect.h), (1600.0, 900.0));
    let middle = seen_now.rect.center();
    let output_middle = origin.center();
    assert!(
        (middle.0 - output_middle.0).abs() <= 1.0 && (middle.1 - output_middle.1).abs() <= 1.0,
        "{:?} in {origin:?}",
        seen_now.rect
    );
    let after = configures(&mut session, &game_top);
    let tiled = [
        State::TiledLeft as u32,
        State::TiledRight as u32,
        State::TiledTop as u32,
        State::TiledBottom as u32,
    ];
    for (_, states) in &after[seen..] {
        assert!(!states.contains(&(State::Fullscreen as u32)), "{after:?}");
        assert!(!states.iter().any(|s| tiled.contains(s)), "{after:?}");
    }
    assert_eq!(after.last().map(|c| c.0), Some((1600, 900)), "{after:?}");

    let (free, free_top) = session.bare("steam_app_3");
    free_top.set_fullscreen(None);
    session.commit(&free);
    session.draw(&free, 2560, 1440);
    settle();
    session.caught_up();
    free_top.unset_fullscreen();
    session.commit(&free);
    settle();
    session.caught_up();
    assert!(!look(&id_of_app("steam_app_3")).floating, "it tiles");
}

/// Where the scene draws a window, which the model's rect in the state is
/// not while a new tile waits to draw.
fn shown(app_id: &str) -> formalwm_core::geom::Rect {
    let app = app_id.to_owned();
    ask(move |engine| {
        let id = engine
            .windows
            .iter()
            .find(|(_, win)| win.handle.app_id().get_untracked().as_deref() == Some(app.as_str()))
            .map(|(id, _)| id.clone())
            .ok_or("no such window")?;
        Ok(engine.scene.visual(&id).ok_or("not in the scene")?.rect)
    })
    .unwrap()
}

/// A drawn window and a dialog of it, then a tile that has committed but
/// not drawn: the files tile stays put while that tile waits.
fn waiting_beside_files(
    test: &str,
) -> (
    Session,
    xdg_toplevel::XdgToplevel,
    xdg_toplevel::XdgToplevel,
    Instant,
) {
    let mut session = Session::new(test, HOST, &[test_display("TEST-1")]);
    let (files, files_top) = session.bare("files");
    session.commit(&files);
    let told = session.configured(&files_top);
    session.draw(&files, told.0, told.1);
    let (dialog, dialog_top) = session.bare("dialog");
    dialog_top.set_parent(Some(&files_top));
    session.commit(&dialog);
    session.draw(&dialog, 300, 200);
    settle();
    let alone = shown("files");
    let (late, _late_top) = session.bare("late");
    // Its wait starts on this commit.
    let committed = Instant::now();
    session.commit(&late);
    settle();
    assert_ne!(
        f64::from(tile_rect("files").x),
        alone.x,
        "late moved files in the model"
    );
    assert_eq!(shown("files"), alone, "held while late has not drawn");
    (session, files_top, dialog_top, committed)
}

#[test]
fn a_maximize_or_fullscreen_goes_through_while_a_new_tile_waits_to_draw() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (mut session, files_top, dialog_top, _) = waiting_beside_files("wait-maximize");

    files_top.set_maximized();
    session.roundtrip();
    settle();
    assert!(
        shown("files").w > WIDTH * 0.9,
        "maximized: {:?}",
        shown("files")
    );
    assert!(f64::from(session.configured(&files_top).0) > WIDTH * 0.9);

    dialog_top.set_fullscreen(None);
    session.roundtrip();
    settle();
    assert_eq!(
        session.configured(&dialog_top),
        (WIDTH as i32, HEIGHT as i32),
        "the dialog is fullscreen"
    );
}

#[test]
fn a_new_tile_that_never_draws_lets_its_workspace_go_on_its_own() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (mut session, _files_top, _dialog_top, committed) = waiting_beside_files("wait-timeout");
    let held = shown("files");

    let mut moved = None;
    while committed.elapsed() < Duration::from_secs(6) {
        session.roundtrip();
        settle();
        if shown("files") != held {
            moved = Some(committed.elapsed());
            break;
        }
    }
    let moved = moved.expect("the workspace moved on within 6 s of the commit");
    // The compositor stamps the commit's turn in whole milliseconds, rounded
    // down, and the wait counts from that stamp.
    assert!(
        moved >= Duration::from_millis(1999),
        "not before the wait ran out: {moved:?}"
    );
}

#[test]
fn a_swipe_while_a_tile_waits_follows_the_fingers_and_lands_with_the_focus() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("wait-swipe", HOST, &[test_display("TEST-1")]);
    for app in ["a", "b", "c", "e"] {
        let surface = session.open(app);
        session.draw(&surface, 400, 300);
    }
    session.turn(|engine| {
        let id = engine
            .windows
            .iter()
            .find(|(_, win)| win.handle.app_id().get_untracked().as_deref() == Some("b"))
            .map(|(id, _)| id.clone())
            .ok_or("no b")?;
        engine.model.focus_window(&id);
        engine.commit();
        Ok(())
    });
    let (late, _late_top) = session.bare("late");
    session.commit(&late);
    keyboard_settled(&mut session);
    settle();
    let (_, start) = scroll("1");
    // Far enough back that late, right of b, leaves the view.
    assert!(start > 360.0, "room to swipe back: {start}");

    session.swipe(Phase::Begin, 3, (0.0, 0.0), (0.0, 0.0));
    let mut last = start;
    for step in 1..=3 {
        session.swipe(Phase::Update, 3, (f64::from(step) * 120.0, 0.0), (0.0, 0.0));
        let (_, now) = scroll("1");
        assert!(
            (last - now - 120.0).abs() < 1e-6,
            "the view moves with the fingers: {last} to {now}"
        );
        last = now;
    }
    session.swipe(Phase::End, 3, (360.0, 0.0), (0.0, 0.0));
    keyboard_settled(&mut session);
    settle();
    let (focus, model_at, drawn_at) = ask(|engine| {
        let id = engine.model.focused_window().cloned().ok_or("no focus")?;
        let place = engine
            .model
            .layout()
            .into_iter()
            .find(|place| place.id == id)
            .ok_or("not placed")?;
        let drawn = engine.scene.visual(&id).ok_or("not drawn")?.rect;
        let app = engine.windows[&id].handle.app_id().get_untracked();
        Ok((app, engine.model.shown_rect(&place), drawn))
    })
    .unwrap();
    assert_ne!(
        focus.as_deref(),
        Some("late"),
        "the focus left with the view"
    );
    assert!(
        (drawn_at.center().0 - model_at.center().0).abs() < 1.0,
        "{focus:?} lands where the model has it: {drawn_at:?}, {model_at:?}"
    );
    assert!(
        drawn_at.x >= 0.0 && drawn_at.x + drawn_at.w <= WIDTH,
        "in view"
    );
}

/// The engine's handle of the window with `app_id`.
fn handle(app_id: &str) -> shojiwm_rs::prelude::Window {
    let app = app_id.to_owned();
    ask(move |engine| {
        engine
            .windows
            .values()
            .find(|win| win.handle.app_id().get_untracked().as_deref() == Some(app.as_str()))
            .map(|win| win.handle)
            .ok_or_else(|| "no such window".to_owned())
    })
    .unwrap()
}

#[test]
fn an_activation_or_a_close_before_a_new_tile_draws_leaves_the_view_where_it_was() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("wait-activate", HOST, &[test_display("TEST-1")]);
    let mut c_top = None;
    for app in ["a", "files", "c"] {
        let (surface, top) = session.open_tagged(app, None);
        session.draw(&surface, 400, 300);
        c_top = Some((surface, top));
    }
    // Files on the right half, c past it out of view.
    for app in ["a", "files"] {
        let window = handle(app);
        session.turn(move |engine| {
            engine.model.focus_window(&window.id());
            engine.commit();
            Ok(())
        });
    }
    settle();
    let view = (shown("a"), shown("files"), scroll("1"));

    let (late, late_top) = session.bare("late");
    session.commit(&late);
    keyboard_settled(&mut session);
    settle();
    assert_eq!((shown("a"), shown("files"), scroll("1")), view);

    // GTK 4 asks for activation right after map, before its first frame.
    let window = handle("late");
    ask(move |engine| {
        engine.activated(window);
        Ok(())
    })
    .unwrap();
    keyboard_settled(&mut session);
    settle();
    assert_eq!(
        (shown("a"), shown("files"), scroll("1")),
        view,
        "the activation leaves the view"
    );

    // Another window of the tape closing meanwhile does too.
    let (c, c_top) = c_top.unwrap();
    c_top.destroy();
    c.destroy();
    session.roundtrip();
    keyboard_settled(&mut session);
    settle();
    assert_eq!(
        (shown("a"), shown("files"), scroll("1")),
        view,
        "the close leaves the view"
    );

    // Drawn, it is laid out and the view fits to it.
    let told = session.configured(&late_top);
    session.draw(&late, told.0, told.1);
    settle();
    let at = shown("late");
    assert!(
        at.x >= 0.0 && at.x + at.w <= WIDTH,
        "late in view at {at:?}"
    );
}

/// The app of the window the compositor gives the keyboard to.
fn keyboard() -> Option<String> {
    ask(|engine| {
        let id = engine.meant_for().ok_or("no keyboard")?;
        let win = engine.windows.get(&id).ok_or("not a window")?;
        Ok(win.handle.app_id().get_untracked())
    })
    .ok()
    .flatten()
}

/// The app of the window the state says is focused.
fn focused_app() -> Option<String> {
    state()
        .windows
        .into_iter()
        .find(|window| window.focused)
        .map(|window| window.app_id)
}

/// As dev/focus.sh has it on the rig: a window picked, and right after it
/// one that draws late. The state stays on the new one while it waits and
/// the keyboard goes to it once it draws.
#[test]
fn a_new_tile_opened_right_after_a_pick_takes_the_keyboard_when_it_draws() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("wait-keyboard", HOST, &[test_display("TEST-1")]);
    for app in ["older", "newer"] {
        let surface = session.open(app);
        session.draw(&surface, 400, 300);
    }
    assert!(session.until(|| keyboard().as_deref() == Some("newer")));

    let older = handle("older");
    session.turn(move |engine| {
        engine.model.focus_window(&older.id());
        engine.commit();
        Ok(())
    });
    let (late, late_top) = session.bare("late");
    session.commit(&late);
    keyboard_settled(&mut session);
    assert_eq!(
        focused_app().as_deref(),
        Some("late"),
        "the state keeps late while it waits"
    );

    let told = session.configured(&late_top);
    session.draw(&late, told.0, told.1);
    assert!(
        session.until(|| keyboard().as_deref() == Some("late")),
        "the keyboard goes to late once it draws: {:?}",
        keyboard()
    );
    assert_eq!(focused_app().as_deref(), Some("late"));
}

#[test]
fn a_window_opened_in_zen_waits_to_draw_before_it_takes_the_centre() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("wait-zen", HOST, &[test_display("TEST-1")]);
    for app in ["a", "files", "d"] {
        let surface = session.open(app);
        session.draw(&surface, 400, 300);
    }
    // Super+H to files, so late opens between it and d; Super+Z.
    session.chord(&[125, 35]);
    session.chord(&[125, 44]);
    settle();
    let centre = shown("files");

    let (late, late_top) = session.bare("late");
    session.commit(&late);
    settle();
    assert_eq!(
        shown("files"),
        centre,
        "files stays in front while late waits"
    );
    assert_ne!(shown("d"), centre, "d stays off to the side");

    let told = session.configured(&late_top);
    session.draw(&late, told.0, told.1);
    settle();
    assert_eq!(shown("late"), centre, "late takes the centre once drawn");
    assert_ne!(shown("files"), centre);
}

/// One ring of a window's frame as the compositor paints it.
#[derive(Debug)]
struct Ring {
    color: shojiwm_lib::ssd::Color,
    width: i32,
    radius: i32,
    inner_radius: i32,
    fade: f32,
}

/// A window's rings, the outermost first, and the radius its client is cut
/// at; none for a window drawn with no frame.
fn rings(session: &Session, id: &str) -> (Vec<Ring>, Option<i32>) {
    use shojiwm_lib::ssd::paint::PaintProgram;
    let decoration = session
        .state
        .window_decorations
        .values()
        .find(|decoration| decoration.snapshot.id == id)
        .expect("the window is decorated");
    let mut boxes: Vec<_> = decoration
        .buffers
        .iter()
        .map(|buffer| &buffer.paint)
        .filter(|paint| matches!(paint.program, PaintProgram::Box { border: true, .. }))
        .collect();
    boxes.sort_by_key(|paint| std::cmp::Reverse(paint.geometry.node.w));
    let rings = boxes
        .iter()
        .map(|paint| Ring {
            color: paint.border_colors[0],
            width: paint.geometry.border[0],
            radius: paint.geometry.radius[0],
            inner_radius: paint.geometry.inner_radius[0],
            fade: paint.border_fade,
        })
        .collect();
    let cut = decoration
        .content_clip
        .as_ref()
        .filter(|clip| clip.clips_surface)
        .map(|clip| clip.corner_radii[0]);
    (rings, cut)
}

#[test]
fn a_window_wears_the_panel_edge_and_focus_tints_its_stroke() {
    use formalwm_core::color::Rgba;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("edge", HOST, &[test_display("TEST-1")]);
    let edge = proto::Edge {
        width: 1.0,
        color: "#000000bf".into(),
        active_color: "#4385be80".into(),
        highlight: 1.0,
        highlight_color: "#ffffff1f".into(),
        highlight_fade: 0.0,
        ..Default::default()
    };
    let theme = proto::Theme {
        chrome: proto::Chrome {
            rounding: 12,
            edge: edge.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    ask(move |engine| {
        engine.set_theme(theme);
        Ok(())
    })
    .unwrap();
    let paint = |text: &str| crate::engine::color(Rgba::parse(text).unwrap());
    let (stroke, focus, lit) = (
        paint(&edge.color),
        paint(&edge.active_color),
        paint(&edge.highlight_color),
    );
    let settled = |session: &mut Session, id: &str, want: shojiwm_lib::ssd::Color| {
        for _ in 0..200 {
            session.roundtrip();
            session.state.refresh_window_decorations().unwrap();
            if rings(session, id)
                .0
                .first()
                .is_some_and(|ring| ring.color == want)
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    };

    let a = session.open("edge-a");
    session.draw(&a, 400, 300);
    let b = session.open("edge-b");
    session.draw(&b, 400, 300);
    settle();
    session.caught_up();
    let (a_id, b_id) = (id_of_app("edge-a"), id_of_app("edge-b"));
    assert!(
        settled(&mut session, &b_id, focus),
        "the focused window's stroke is the focus colour"
    );
    assert!(
        settled(&mut session, &a_id, stroke),
        "the other's is the card's"
    );

    // Two rings, the stroke and the lit line inside it, each one pixel, on
    // one set of arcs: the line's outer edge is the stroke's inner edge, and
    // the client is cut where the line ends.
    let (frame, cut) = rings(&session, &b_id);
    assert_eq!(frame.len(), 2, "{frame:?}");
    let (outer, inner) = (&frame[0], &frame[1]);
    assert_eq!((outer.width, outer.radius, outer.fade), (1, 12, 1.0));
    assert_eq!((inner.color, inner.width, inner.fade), (lit, 1, 0.0));
    assert_eq!(inner.radius, outer.inner_radius);
    assert_eq!(cut, Some(inner.inner_radius));
    assert_eq!(cut, Some(10));
    // The frame lies outside the window, and gaps are measured to it.
    assert_eq!(ask(|engine| Ok(engine.model.options.border)).unwrap(), 2.0);

    // Focus moves back: the stroke crosses over rather than flips.
    ask({
        let a_id = a_id.clone();
        move |engine| {
            engine.model.focus_window(&a_id);
            engine.commit();
            Ok(())
        }
    })
    .unwrap();
    session.roundtrip();
    session.state.refresh_window_decorations().unwrap();
    assert_ne!(
        rings(&session, &a_id).0[0].color,
        focus,
        "not there at once"
    );
    assert!(settled(&mut session, &a_id, focus));
    assert!(settled(&mut session, &b_id, stroke));

    // Zen keeps the frame: the window sits on the bare desk like a card.
    ask({
        let a_id = a_id.clone();
        move |engine| {
            engine.model.set_zen(Some(&a_id), Some(true));
            engine.commit();
            Ok(())
        }
    })
    .unwrap();
    settle();
    session.roundtrip();
    session.state.refresh_window_decorations().unwrap();
    assert_eq!(rings(&session, &a_id).0.len(), 2, "zen keeps its frame");
    ask({
        let a_id = a_id.clone();
        move |engine| {
            engine.model.set_zen(Some(&a_id), Some(false));
            engine.model.set_big(&a_id, Some(Big::Fullscreen));
            engine.commit();
            Ok(())
        }
    })
    .unwrap();
    settle();
    session.roundtrip();
    session.state.refresh_window_decorations().unwrap();
    let (frame, _) = rings(&session, &a_id);
    assert!(
        frame.is_empty(),
        "a fullscreen window has no frame: {frame:?}"
    );

    // A picture in picture wears it too, as any float does.
    let player = session.open_titled("chromium", "Picture in picture");
    session.draw(&player, 480, 270);
    session.caught_up();
    session.state.refresh_window_decorations().unwrap();
    assert_eq!(rings(&session, &id_of("Picture in picture")).0.len(), 2);
}

fn id_of_app(app_id: &str) -> String {
    let app_id = app_id.to_owned();
    ask(move |engine| {
        let found = engine.model.windows.iter().find(|w| w.app_id == app_id);
        found
            .map(|w| w.id.clone())
            .ok_or(format!("no window {app_id}"))
    })
    .unwrap()
}

/// What each window is told of its motion: the streak of its own speed,
/// the stretch about the right middle, and neither under the hand.
#[test]
fn a_moving_window_is_told_its_streak_and_its_stretch() {
    use crate::windows::{RECT, SMEAR, XFORM};
    use formalwm_core::smear::{Drive, Flow};

    struct Told {
        visual: formalwm_core::scene::Visual,
        smear: [f64; 2],
        scale: (f64, f64),
        y: f64,
    }
    fn told() -> Vec<Told> {
        ask(|engine| {
            Ok(engine
                .scene
                .frame()
                .into_iter()
                .filter_map(|visual| {
                    let handle = engine.windows.get(&visual.id)?.handle;
                    let xform = handle.state(&XFORM).get_untracked();
                    Some(Told {
                        smear: handle.state(&SMEAR).get_untracked(),
                        scale: (xform.scale_x, xform.scale_y),
                        y: handle.state(&RECT).get_untracked().y,
                        visual,
                    })
                })
                .collect())
        })
        .unwrap()
    }
    let near = |a: f64, b: f64| (a - b).abs() < 1e-6;

    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let settings = include_str!("../../example/settings.json").replace(
        r#""motion": { "blur": 1, "stretch": 0 }"#,
        r#""motion": { "blur": 1, "stretch": 1 }"#,
    );
    let mut session = Session::with_settings("smear", HOST, &[test_display("TEST-1")], &settings);
    for app in ["here", "there"] {
        let surface = session.open(app);
        session.draw(&surface, 400, 300);
    }
    session.state.refresh_window_decorations().unwrap();
    session.roundtrip();
    session.turn(|engine| {
        let there = engine.model.windows[1].id.clone();
        engine.model.move_to_workspace(&there, "2", false);
        engine.commit();
        engine.scene.finish();
        engine.present();
        Ok(())
    });
    for at in told() {
        assert_eq!(at.smear, [0.0; 2], "at rest there is no streak");
        assert_eq!(at.scale, (1.0, 1.0), "at rest there is no stretch");
    }

    // A workspace switch, stopped at speed: both workspaces ride the stack.
    let border = session.turn(|engine| {
        engine.model.focus_workspace("2");
        engine.commit();
        for _ in 0..400 {
            engine.scene.step_on("TEST-1", 1.0 / 240.0);
            let fast = engine
                .scene
                .frame()
                .iter()
                .all(|visual| visual.flow.group.velocity.1.abs() > 3000.0);
            if fast {
                break;
            }
        }
        engine.present();
        Ok(engine.signals.look.get_untracked().border)
    });
    let moving = told();
    assert_eq!(moving.len(), 2);
    let motion = ask(|engine| Ok(engine.settings.motion)).unwrap();
    for at in &moving {
        let flow = at.visual.flow;
        assert!(
            flow.group.velocity.1.abs() > 3000.0,
            "the stack is at speed"
        );
        assert_eq!(flow.own, Drive::default());
        let (x, y) = motion.streak(flow.velocity());
        assert!(y.abs() > 1.0);
        assert_eq!(at.smear, [x, y], "the streak of its speed on the screen");
        // The stack's stretch is about the output's middle: the windows
        // keep their gaps.
        let (gx, gy) = motion.stretch(flow.group);
        assert!(gy > 1.0 && gx < 1.0);
        assert!(near(at.scale.0, gx) && near(at.scale.1, gy));
        let middle = HEIGHT / 2.0;
        let top = middle + (at.visual.rect.y - middle) * gy;
        assert!(near(at.y, top - border * gy), "{} {}", at.y, top);
    }
    assert_eq!(moving[0].smear, moving[1].smear, "they move as one");

    // A window's own way stretches it about its own middle.
    ask(|engine| {
        let mut visual = engine.scene.frame().remove(0);
        let rect = visual.rect;
        visual.flow = Flow {
            group: Drive::default(),
            own: Drive {
                velocity: (6000.0, 0.0),
                accel: (0.0, 0.0),
            },
        };
        let own = engine.stretched(&visual);
        assert!(own.w > rect.w && own.h < rect.h);
        assert!((own.x + own.w / 2.0 - (rect.x + rect.w / 2.0)).abs() < 1e-6);
        assert!((own.y + own.h / 2.0 - (rect.y + rect.h / 2.0)).abs() < 1e-6);
        Ok(())
    })
    .unwrap();

    // Under the overview the streak is as small as the window is drawn.
    let zoom = ask(|engine| {
        engine.set_overview(Some(true));
        engine.overview.progress.jump(1.0);
        engine.present();
        Ok(engine.lens("TEST-1").ok_or("no lens")?.0.zoom)
    })
    .unwrap();
    assert!(zoom < 1.0);
    for (small, full) in told().iter().zip(&moving) {
        assert!(near(small.smear[1], full.smear[1] * zoom));
    }
    ask(|engine| {
        engine.set_overview(Some(false));
        engine.overview.progress.jump(0.0);
        engine.present();
        Ok(())
    })
    .unwrap();

    // In the hand a window follows the pointer, which is no spring.
    let held = moving[0].visual.id.clone();
    ask(|engine| {
        engine.drag = Some(crate::drag::Drag {
            id: held.clone(),
            size: moving[0].visual.size,
            grip: (0.5, 0.5),
            at: (WIDTH / 2.0, HEIGHT / 2.0),
        });
        engine.present();
        engine.drag = None;
        Ok(())
    })
    .unwrap();
    for at in told() {
        if at.visual.id == held {
            assert_eq!(at.smear, [0.0; 2], "no streak under the hand");
            assert_eq!(at.scale, (1.0, 1.0), "no stretch under the hand");
        } else {
            assert_ne!(at.smear, [0.0; 2]);
        }
    }

    settle();
    ask(|engine| {
        engine.present();
        Ok(())
    })
    .unwrap();
    for at in told() {
        assert_eq!(at.smear, [0.0; 2]);
        assert_eq!(at.scale, (1.0, 1.0));
    }
}

/// The example's rule floats it bare, in the middle of its output.
const MIRROR: &str = "formalshell-iphone-mirror";

/// A window's rect in the state: where it is and its size.
fn placed(app_id: &str) -> ((i32, i32), (i32, i32)) {
    let rect = tile_rect(app_id);
    ((rect.x, rect.y), (rect.width, rect.height))
}

fn middle(app_id: &str) -> (i32, i32) {
    let ((x, y), (w, h)) = placed(app_id);
    (x + w / 2, y + h / 2)
}

/// A rule the example's settings do not have, for one app.
fn rule(app_id: &'static str, effect: rules::Effect) {
    ask(move |engine| {
        std::rc::Rc::make_mut(&mut engine.settings)
            .rules
            .push(rules::Rule {
                matcher: rules::Matcher {
                    app_id: Some(rules::Pattern::new(app_id)?),
                    ..Default::default()
                },
                effect,
            });
        Ok(())
    })
    .unwrap();
}

#[test]
fn a_tile_is_told_it_is_tiled_and_a_float_is_not() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("tiled", HOST, &[test_display("TEST-1")]);
    let (tile, tile_top) = session.bare("tiled");
    session.commit(&tile);
    session.draw(&tile, 400, 300);
    assert!(session.tiled(&tile_top));

    let (phone, phone_top) = session.bare(MIRROR);
    session.commit(&phone);
    assert!(!session.tiled(&phone_top), "a float's first configure");
    session.draw(&phone, 300, 600);
    settle();
    session.caught_up();
    assert!(!session.tiled(&phone_top), "a float at its own size");

    let id = id_of_app("tiled");
    let floating = |on: bool| {
        let id = id.clone();
        move |engine: &mut crate::engine::Engine| {
            engine.model.set_floating(&id, Some(on));
            engine.commit();
            Ok(())
        }
    };
    session.turn(floating(true));
    settle();
    session.caught_up();
    assert!(!session.tiled(&tile_top), "floated by the bind");
    session.turn(floating(false));
    settle();
    session.caught_up();
    assert!(session.tiled(&tile_top), "tiled again");
    session.turn(move |engine| {
        engine.model.set_big(&id, Some(Big::Fullscreen));
        engine.commit();
        Ok(())
    });
    settle();
    session.caught_up();
    assert!(!session.tiled(&tile_top), "fullscreen");
}

#[test]
fn a_float_that_draws_itself_at_a_new_size_takes_it_about_its_middle() {
    use formalwm_core::geom::Rect;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("redrawn", HOST, &[test_display("TEST-1")]);
    let (phone, top) = session.bare(MIRROR);
    session.commit(&phone);
    session.draw(&phone, 300, 600);
    settle();
    session.caught_up();
    assert_eq!(placed(MIRROR).1, (300, 600));
    assert_eq!(session.configured(&top), (300, 600));
    let centre = middle(MIRROR);

    // The phone turned on its side: the client draws it so, unasked.
    session.draw(&phone, 600, 300);
    settle();
    session.caught_up();
    assert_eq!(placed(MIRROR).1, (600, 300), "takes the size it drew");
    assert_eq!(middle(MIRROR), centre, "about the same middle");
    assert_eq!(session.configured(&top), (600, 300), "and is told it");
    session.draw(&phone, 600, 300);
    assert_eq!(placed(MIRROR).1, (600, 300));
    assert_eq!(middle(MIRROR), centre);

    // Against the output's right edge, a wider one is kept on it.
    let id = id_of_app(MIRROR);
    let place = |rect: Rect| {
        let id = id.clone();
        move |engine: &mut crate::engine::Engine| {
            engine.model.place(&id, rect);
            engine.commit();
            Ok(())
        }
    };
    session.turn(place(Rect::new(WIDTH - 620.0, 100.0, 600.0, 300.0)));
    settle();
    session.draw(&phone, 900, 300);
    settle();
    session.caught_up();
    assert_eq!(placed(MIRROR), ((WIDTH as i32 - 900, 100), (900, 300)));

    // Told a size, the client first draws one it was told before: that is
    // a buffer behind, not a size of its own.
    session.turn(place(Rect::new(100.0, 100.0, 400.0, 500.0)));
    settle();
    session.caught_up();
    assert!(session.told(&top, (400, 500)));
    session.draw(&phone, 900, 300);
    settle();
    session.caught_up();
    assert_eq!(placed(MIRROR), ((100, 100), (400, 500)), "a late buffer");
    session.draw(&phone, 400, 500);
    settle();
    session.caught_up();
    assert_eq!(placed(MIRROR), ((100, 100), (400, 500)));
    assert_eq!(session.configured(&top), (400, 500));
}

/// Epic's launcher draws its toasts in a transparent window of a fixed size
/// titled Notifications, the card at its bottom.
#[test]
fn a_float_titled_as_notifications_rests_bare_in_the_corner_without_the_keyboard() {
    use crate::windows::BLUR;
    use formalwm_core::model::Layer;
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("toasts", HOST, &[test_display("TEST-1")]);
    let main = session.open("toast-main");
    session.draw(&main, 640, 480);
    settle();
    session.caught_up();
    assert_eq!(focused_app().as_deref(), Some("toast-main"));

    let (toasts, top) = session.bare("toast-app");
    top.set_title("Notifications".into());
    top.set_min_size(380, 500);
    top.set_max_size(380, 500);
    session.commit(&toasts);
    session.draw(&toasts, 380, 500);
    settle();
    session.caught_up();
    let (w, h) = (WIDTH as i32, HEIGHT as i32);
    assert_eq!(
        placed("toast-app"),
        ((w - 16 - 380, h - 16 - 500), (380, 500)),
        "in the bottom-right corner"
    );
    let id = id_of_app("toast-app");
    let seen = look(&id);
    assert!(seen.floating && seen.pinned);
    assert_eq!(seen.layer, Layer::Pinned, "over the windows");
    session.state.refresh_window_decorations().unwrap();
    assert!(rings(&session, &id).0.is_empty(), "no frame");
    let blurred = ask(|engine| Ok(engine.windows[&id].handle.state(&BLUR).get_untracked()));
    assert!(!blurred.unwrap(), "nothing blurred behind it");
    assert_eq!(
        focused_app().as_deref(),
        Some("toast-main"),
        "the keyboard stays where it was"
    );
    // SDL and Steam's client ask for the focus as they map a window.
    let window = handle("toast-app");
    ask(move |engine| {
        engine.activated(window);
        Ok(())
    })
    .unwrap();
    settle();
    assert_eq!(
        focused_app().as_deref(),
        Some("toast-main"),
        "and an activation does not move it"
    );

    // Down to one card: the corner holds.
    top.set_min_size(380, 120);
    top.set_max_size(380, 120);
    session.draw(&toasts, 380, 120);
    settle();
    session.caught_up();
    assert_eq!(
        placed("toast-app"),
        ((w - 16 - 380, h - 16 - 120), (380, 120))
    );
}

/// At these scales the frame's two 1 px lines are two pixels each, more
/// than the two logical pixels a side they are counted as.
#[test]
fn a_float_at_a_fractional_scale_is_told_the_size_it_drew() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for scale in ["1.5", "1.6"] {
        let host = format!(
            r#"{{ "terminal": "foot", "outputs": [{{ "name": "TEST-1", "scale": {scale} }}] }}"#
        );
        let mut session = Session::new("fractional", &host, &[test_display("TEST-1")]);
        rule(
            "float",
            rules::Effect {
                float: Some(true),
                ..Default::default()
            },
        );
        let (float, top) = session.bare("float");
        session.commit(&float);
        session.draw(&float, 300, 200);
        settle();
        session.caught_up();
        for _ in 0..5 {
            let (w, h) = session.configured(&top);
            assert_eq!((w, h), (300, 200), "at {scale}");
            session.draw(&float, w, h);
            settle();
            session.caught_up();
        }
        assert_eq!(placed("float").1, (300, 200), "at {scale}");

        // In the hand it takes what the hand does and nothing else: the
        // frame's lit line moves it, the band outside the frame resizes it.
        let ((x, y), (w, h)) = placed("float");
        session.pointer_to(f64::from(x + w + 2), f64::from(y + h / 2));
        session.button(ButtonState::Pressed);
        session.pointer_by(20.0, 0.0);
        session.caught_up();
        session.button(ButtonState::Released);
        settle();
        session.caught_up();
        assert_eq!(placed("float"), ((x + 20, y), (300, 200)), "at {scale}");
        assert_eq!(session.configured(&top), (300, 200), "at {scale}");

        let ((x, y), (w, h)) = placed("float");
        session.pointer_to(f64::from(x + w + 6), f64::from(y + h / 2));
        session.button(ButtonState::Pressed);
        session.pointer_by(50.0, 0.0);
        session.caught_up();
        assert_eq!(placed("float"), ((x, y), (350, 200)), "at {scale}");
        session.draw(&float, 350, 200);
        session.button(ButtonState::Released);
        settle();
        session.caught_up();
        assert_eq!(placed("float"), ((x, y), (350, 200)), "at {scale}");
        assert_eq!(session.configured(&top), (350, 200), "at {scale}");
    }
}

#[test]
fn a_float_in_a_resize_or_under_a_size_rule_keeps_the_size_it_is_told() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("told", HOST, &[test_display("TEST-1")]);
    rule(
        "float",
        rules::Effect {
            float: Some(true),
            ..Default::default()
        },
    );
    rule(
        "ruled",
        rules::Effect {
            float: Some(true),
            size: Some((rules::Length::Px(500.0), rules::Length::Px(300.0))),
            ..Default::default()
        },
    );

    // Its right edge in the hand, 100 px out.
    let (float, top) = session.bare("float");
    session.commit(&float);
    session.draw(&float, 400, 300);
    settle();
    session.caught_up();
    let ((x, y), (w, h)) = placed("float");
    assert_eq!((w, h), (400, 300));
    session.pointer_to(f64::from(x + w + 2), f64::from(y + h / 2));
    session.button(ButtonState::Pressed);
    session.pointer_by(100.0, 0.0);
    session.caught_up();
    assert_eq!(placed("float"), ((x, y), (500, 300)), "the hand resizes it");
    assert_eq!(session.configured(&top), (500, 300));
    // A client that keeps to steps of its own draws a size it was not told.
    session.draw(&float, 480, 300);
    session.caught_up();
    assert_eq!(placed("float"), ((x, y), (500, 300)), "the hand's size");
    session.draw(&float, 500, 300);
    session.button(ButtonState::Released);
    settle();
    session.caught_up();
    assert_eq!(
        placed("float"),
        ((x, y), (500, 300)),
        "where the hand left it"
    );

    // A size rule's size is told from the first configure, and a buffer of
    // another size changes nothing.
    let (ruled, top) = session.bare("ruled");
    session.commit(&ruled);
    assert_eq!(session.configured(&top), (500, 300));
    session.draw(&ruled, 640, 480);
    settle();
    session.caught_up();
    assert_eq!(placed("ruled").1, (500, 300));
    let at = placed("ruled");
    session.draw(&ruled, 500, 300);
    session.draw(&ruled, 700, 400);
    settle();
    session.caught_up();
    assert_eq!(placed("ruled"), at, "the rule's size");
    assert_eq!(session.configured(&top), (500, 300));
}

#[test]
fn a_bare_float_is_its_window_geometry_and_what_it_draws_outside_it_takes_the_pointer() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("overhang", HOST, &[test_display("TEST-1")]);
    let (phone, xdg, top) = session.shell_surface(MIRROR);
    session.commit(&phone);
    // The phone, under a strip of 60 px and inside a shadow of 20, all of
    // the buffer taking input.
    let compositor: wl_compositor::WlCompositor = session.bind("wl_compositor");
    let region = compositor.create_region(&session.queue.handle(), ());
    region.add(0, 0, 300, 420);
    phone.set_input_region(Some(&region));
    xdg.set_window_geometry(20, 60, 260, 340);
    session.draw(&phone, 300, 420);
    settle();
    session.caught_up();
    let ((x, y), size) = placed(MIRROR);
    assert_eq!(size, (260, 340), "the window is its geometry");
    assert_eq!(session.configured(&top), (260, 340), "and is told its size");

    let id = id_of_app(MIRROR);
    let (rings, cut) = rings(&session, &id);
    assert!(rings.is_empty(), "no frame: {rings:?}");
    assert_eq!(cut, None, "nothing of the client cut away");
    let (window, decoration) = session
        .state
        .window_decorations
        .iter()
        .find(|(_, decoration)| decoration.snapshot.id == id)
        .unwrap();
    let root = decoration.layout.root.rect;
    assert_eq!((root.x, root.y, root.width, root.height), (x, y, 260, 340));
    // The compositor keeps the surface's origin as the element's location.
    let origin = session.state.space.element_location(window).unwrap();
    let drawn = smithay::desktop::space::SpaceElement::bbox(window);
    assert_eq!(
        (
            origin.x + drawn.loc.x,
            origin.y + drawn.loc.y,
            drawn.size.w,
            drawn.size.h
        ),
        (x - 20, y - 60, 300, 420),
        "the strip and the shadow are drawn"
    );

    session.pointer_to(f64::from(x + 130), f64::from(y - 30));
    let under = session.state.seat.get_pointer().unwrap().current_focus();
    assert_eq!(
        under.map(
            |surface| smithay::reexports::wayland_server::Resource::id(&surface).protocol_id()
        ),
        Some(phone.id().protocol_id()),
        "the strip takes the pointer"
    );

    // Turned on its side: the geometry's new size is the window's.
    let centre = middle(MIRROR);
    xdg.set_window_geometry(20, 60, 340, 260);
    session.draw(&phone, 380, 340);
    settle();
    session.caught_up();
    assert_eq!(placed(MIRROR).1, (340, 260));
    assert_eq!(middle(MIRROR), centre);
    assert_eq!(session.configured(&top), (340, 260));
}

#[test]
fn what_a_bare_float_draws_outside_its_geometry_takes_the_pointer_over_a_window_below() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("overhang-over", HOST, &[test_display("TEST-1")]);
    let below = session.open("below");
    session.draw(&below, 400, 300);
    settle();
    session.caught_up();
    let (phone, xdg, _) = session.shell_surface(MIRROR);
    session.commit(&phone);
    let compositor: wl_compositor::WlCompositor = session.bind("wl_compositor");
    let region = compositor.create_region(&session.queue.handle(), ());
    region.add(0, 0, 300, 420);
    phone.set_input_region(Some(&region));
    xdg.set_window_geometry(20, 60, 260, 340);
    session.draw(&phone, 300, 420);
    settle();
    session.caught_up();
    let ((x, y), _) = placed(MIRROR);
    let tile = tile_rect("below");
    assert!(
        tile.y < y - 30 && tile.x < x + 130 && x + 130 < tile.x + tile.width,
        "the strip is over the tile: {tile:?} {x} {y}"
    );

    session.pointer_to(f64::from(x + 130), f64::from(y - 30));
    let under = session.state.seat.get_pointer().unwrap().current_focus();
    assert_eq!(
        under.map(
            |surface| smithay::reexports::wayland_server::Resource::id(&surface).protocol_id()
        ),
        Some(phone.id().protocol_id()),
        "the strip takes the pointer from the tile below"
    );
}

#[test]
fn a_float_that_keeps_its_aspect_is_resized_at_its_shape() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("aspect", HOST, &[test_display("TEST-1")]);
    rule(
        "keep",
        rules::Effect {
            float: Some(true),
            keep_aspect: Some(true),
            ..Default::default()
        },
    );
    let (keep, top) = session.bare("keep");
    session.commit(&keep);
    session.draw(&keep, 200, 400);
    settle();
    session.caught_up();
    let ((x, y), (w, h)) = placed("keep");
    assert_eq!((w, h), (200, 400));

    // The right edge 50 px out: the height follows.
    session.pointer_to(f64::from(x + w + 2), f64::from(y + h / 2));
    session.button(ButtonState::Pressed);
    session.pointer_by(50.0, 0.0);
    session.caught_up();
    assert_eq!(placed("keep"), ((x, y), (250, 500)), "a side drives it");
    assert_eq!(session.configured(&top), (250, 500));
    session.draw(&keep, 250, 500);
    session.button(ButtonState::Released);
    settle();
    session.caught_up();
    assert_eq!(placed("keep"), ((x, y), (250, 500)));
}

#[test]
fn a_float_that_keeps_its_aspect_takes_the_smaller_pull_of_a_corner() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut session = Session::new("aspect-corner", HOST, &[test_display("TEST-1")]);
    rule(
        "keep",
        rules::Effect {
            float: Some(true),
            keep_aspect: Some(true),
            ..Default::default()
        },
    );
    let (keep, top) = session.bare("keep");
    session.commit(&keep);
    session.draw(&keep, 200, 400);
    settle();
    session.caught_up();
    let ((x, y), (w, h)) = placed("keep");
    // Mostly sideways: the downward pull is the smaller and drives it.
    session.pointer_to(f64::from(x + w + 2), f64::from(y + h + 2));
    session.button(ButtonState::Pressed);
    session.pointer_by(100.0, 20.0);
    session.caught_up();
    assert_eq!(placed("keep"), ((x, y), (210, 420)));
    assert_eq!(session.configured(&top), (210, 420));
    session.button(ButtonState::Released);
}

/// `drift` moves the layers of the output that asks for it to where the
/// path is now, drawn and hit there, and leaves the other output's still;
/// a reload that takes it out puts them back.
#[test]
fn drift_moves_the_layers_of_the_output_that_asks() {
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = r#"{ "name": "TEST-1", "defaultWorkspace": 1 }"#;
    let drifting = r#"{ "name": "TEST-1", "defaultWorkspace": 1, "drift": 3 }"#;
    let host = HOST.replace(entry, drifting);
    let step = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
            / crate::session::DRIFT_STEP_MS
    };
    let before = step();
    let mut session = Session::new(
        "drift",
        &host,
        &[test_display("TEST-1"), test_display("TEST-2")],
    );
    let after = step();
    let drift_of = |session: &Session, name: &str| {
        let output = session
            .state
            .space
            .outputs()
            .find(|output| output.name() == name)
            .unwrap();
        let drift = shojiwm_lib::layer_drift::output_layer_drift(output);
        (drift.x, drift.y)
    };
    let walk = formalwm_core::settings::OutputSettings {
        drift: 3,
        ..Default::default()
    };
    let on_path = |drift: (i32, i32), before: u64, after: u64| {
        drift == walk.drift_at(before) || drift == walk.drift_at(after)
    };
    let now = drift_of(&session, "TEST-1");
    assert!(on_path(now, before, after), "{now:?}");
    assert_eq!(drift_of(&session, "TEST-2"), (0, 0));

    let (_layer, surface) = session.layer();
    session.draw(&surface, WIDTH as i32, 40);
    let at = (f64::from(now.0) + 500.0, f64::from(now.1) + 20.0);
    let (hit, origin) = session.state.surface_under(at.into()).unwrap();
    assert_eq!(
        smithay::reexports::wayland_server::Resource::id(&hit).protocol_id(),
        surface.id().protocol_id()
    );
    assert_eq!(origin, (f64::from(now.0), f64::from(now.1)).into());

    let path = std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap())
        .join("formalwm/host.json");
    std::fs::write(&path, HOST).unwrap();
    session.state.reload_decoration_runtime();
    for _ in 0..40 {
        session.roundtrip();
    }
    assert_eq!(drift_of(&session, "TEST-1"), (0, 0));

    std::fs::write(&path, &host).unwrap();
    let before = step();
    session.state.reload_decoration_runtime();
    for _ in 0..40 {
        session.roundtrip();
    }
    let now = drift_of(&session, "TEST-1");
    assert!(on_path(now, before, step()), "{now:?} after a reload");
}
