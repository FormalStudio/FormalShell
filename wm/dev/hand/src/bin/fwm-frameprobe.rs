//! A Wayland client that counts frame callbacks and presentation feedback.
//! fwm-frameprobe [--seconds N] [--output NAME] [--app-id ID] [--hide-cursor]
//!            [--floating WxH] [--title TITLE] [--pq MAXCLL] [--pq-bare] [--scrgb]
use std::{fs::File, io::Write, os::fd::AsFd, time::Instant};

use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_output, wl_pointer, wl_registry, wl_seat,
        wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_surface_feedback_v1, wp_color_management_surface_v1, wp_color_manager_v1,
    wp_image_description_creator_params_v1, wp_image_description_info_v1, wp_image_description_v1,
};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation, wp_presentation_feedback,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

#[derive(Default)]
struct Args {
    seconds: f64,
    output: Option<String>,
    app_id: String,
    title: Option<String>,
    hide_cursor: bool,
    floating: Option<(i32, i32)>,
    pq: Option<u32>,
    pq_bare: bool,
    scrgb: bool,
    info: bool,
}

#[derive(Default)]
struct Stats {
    callbacks: u64,
    presented: u64,
    discarded: u64,
    zero_copy: u64,
    vsync: u64,
    gaps: u64,
    refresh_ns: u32,
    last_seq: Option<u64>,
    last_ns: Option<u128>,
    worst_interval_ns: u128,
}

#[derive(Default)]
struct State {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    presentation: Option<wp_presentation::WpPresentation>,
    color: Option<wp_color_manager_v1::WpColorManagerV1>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    outputs: Vec<(wl_output::WlOutput, String)>,
    surface: Option<wl_surface::WlSurface>,
    toplevel: Option<xdg_toplevel::XdgToplevel>,
    size: (i32, i32),
    configured: bool,
    buffers: Vec<wl_buffer::WlBuffer>,
    next: usize,
    stats: Stats,
    total: Stats,
    hide_cursor: bool,
    closed: bool,
    ready: bool,
    info: Vec<String>,
}

fn main() {
    let mut args = Args { seconds: 10.0, app_id: "frameprobe".into(), ..Default::default() };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--seconds" => args.seconds = it.next().unwrap().parse().unwrap(),
            "--output" => args.output = it.next(),
            "--app-id" => args.app_id = it.next().unwrap(),
            "--title" => args.title = it.next(),
            "--hide-cursor" => args.hide_cursor = true,
            "--floating" => {
                let v = it.next().unwrap();
                let (w, h) = v.split_once('x').unwrap();
                args.floating = Some((w.parse().unwrap(), h.parse().unwrap()));
            }
            "--pq" => args.pq = Some(it.next().unwrap().parse().unwrap()),
            "--pq-bare" => args.pq_bare = true,
            "--scrgb" => args.scrgb = true,
            "--info" => args.info = true,
            other => panic!("unknown argument {other}"),
        }
    }
    let conn = Connection::connect_to_env().expect("wayland");
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    let mut state = State { hide_cursor: args.hide_cursor, ..Default::default() };
    queue.roundtrip(&mut state).unwrap();
    queue.roundtrip(&mut state).unwrap();
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let xdg = state.wm.as_ref().unwrap().get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    toplevel.set_app_id(args.app_id.clone());
    toplevel.set_title(args.title.clone().unwrap_or_else(|| format!("frameprobe {}", args.app_id)));
    match args.floating {
        Some((w, h)) => {
            toplevel.set_min_size(w, h);
            toplevel.set_max_size(w, h);
            state.size = (w, h);
        }
        None => {
            let output = args.output.as_ref().and_then(|name| {
                state.outputs.iter().find(|(_, n)| n == name).map(|(o, _)| o.clone())
            });
            toplevel.set_fullscreen(output.as_ref());
        }
    }
    if args.pq.is_some() || args.pq_bare || args.scrgb {
        let manager = state.color.clone().expect("no wp_color_manager_v1");
        let description = if args.scrgb {
            manager.create_windows_scrgb(&qh, ())
        } else {
            let creator = manager.create_parametric_creator(&qh, ());
            creator.set_primaries_named(wp_color_manager_v1::Primaries::Bt2020);
            creator.set_tf_named(wp_color_manager_v1::TransferFunction::St2084Pq);
            if let Some(cll) = args.pq {
                creator.set_max_cll(cll);
            }
            creator.create(&qh, ())
        };
        queue.roundtrip(&mut state).unwrap();
        let control = manager.get_surface(&surface, &qh, ());
        control.set_image_description(&description, wp_color_manager_v1::RenderIntent::Perceptual);
    }
    surface.commit();
    if args.info {
        // The preferred description once the surface is on an output.
        while !state.configured {
            queue.blocking_dispatch(&mut state).unwrap();
        }
        state.surface = Some(surface.clone());
        draw(&mut state, &qh);
        queue.roundtrip(&mut state).unwrap();
        queue.roundtrip(&mut state).unwrap();
        let manager = state.color.clone().expect("no wp_color_manager_v1");
        let feedback = manager.get_surface_feedback(&surface, &qh, ());
        let preferred = feedback.get_preferred(&qh, ());
        queue.roundtrip(&mut state).unwrap();
        preferred.get_information(&qh, ());
        queue.roundtrip(&mut state).unwrap();
        queue.roundtrip(&mut state).unwrap();
        println!("{{\"preferred\": {{{}}}}}", state.info.join(", "));
    }
    state.surface = Some(surface);
    state.toplevel = Some(toplevel);
    while !state.configured {
        queue.blocking_dispatch(&mut state).unwrap();
    }
    let start = Instant::now();
    let mut last = start;
    if !args.info {
        draw(&mut state, &qh);
    }
    while start.elapsed().as_secs_f64() < args.seconds && !state.closed {
        queue.blocking_dispatch(&mut state).unwrap();
        if last.elapsed().as_secs_f64() >= 1.0 {
            let s = std::mem::take(&mut state.stats);
            println!(
                "{{\"t\": {:.1}, \"callbacks\": {}, \"presented\": {}, \"discarded\": {}, \"zeroCopy\": {}, \"vsync\": {}, \"mscGaps\": {}, \"refreshNs\": {}, \"worstIntervalMs\": {:.2}, \"size\": [{}, {}]}}",
                start.elapsed().as_secs_f64(),
                s.callbacks,
                s.presented,
                s.discarded,
                s.zero_copy,
                s.vsync,
                s.gaps,
                s.refresh_ns,
                s.worst_interval_ns as f64 / 1e6,
                state.size.0,
                state.size.1
            );
            state.stats.last_seq = s.last_seq;
            state.stats.last_ns = s.last_ns;
            last = Instant::now();
        }
    }
    let t = &state.total;
    println!(
        "{{\"done\": true, \"seconds\": {:.1}, \"callbacks\": {}, \"presented\": {}, \"discarded\": {}, \"zeroCopy\": {}, \"mscGaps\": {}}}",
        start.elapsed().as_secs_f64(),
        t.callbacks,
        t.presented,
        t.discarded,
        t.zero_copy,
        t.gaps
    );
}

fn draw(state: &mut State, qh: &QueueHandle<State>) {
    if !state.ready {
        let (w, h) = state.size;
        let stride = w * 4;
        let size = (stride * h) as usize;
        let dir = std::env::var("XDG_RUNTIME_DIR").unwrap();
        let path = format!("{dir}/fwm-frameprobe-{}", std::process::id());
        let mut file = File::options().read(true).write(true).create_new(true).open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        // Two buffers of different greys, so every commit is a change.
        let pixels: Vec<u8> = [0xff40_4040u32, 0xff60_6060]
            .iter()
            .flat_map(|px| px.to_le_bytes().repeat(size / 4))
            .collect();
        file.write_all(&pixels).unwrap();
        let pool = state.shm.as_ref().unwrap().create_pool(file.as_fd(), (size * 2) as i32, qh, ());
        state.buffers = (0..2)
            .map(|i| pool.create_buffer((size * i) as i32, w, h, stride, wl_shm::Format::Xrgb8888, qh, ()))
            .collect();
        pool.destroy();
        std::mem::forget(file);
        state.ready = true;
    }
    let surface = state.surface.as_ref().unwrap();
    surface.attach(Some(&state.buffers[state.next]), 0, 0);
    state.next ^= 1;
    surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
    surface.frame(qh, ());
    if let Some(p) = &state.presentation {
        p.feedback(surface, qh, ());
    }
    surface.commit();
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(s: &mut Self, r: &wl_registry::WlRegistry, e: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = e {
            match interface.as_str() {
                "wl_compositor" => s.compositor = Some(r.bind(name, version.min(6), qh, ())),
                "wl_shm" => s.shm = Some(r.bind(name, 1, qh, ())),
                "xdg_wm_base" => s.wm = Some(r.bind(name, 1, qh, ())),
                "wp_presentation" => s.presentation = Some(r.bind(name, 1, qh, ())),
                "wp_color_manager_v1" => s.color = Some(r.bind(name, 1, qh, ())),
                "wl_seat" => s.seat = Some(r.bind(name, version.min(5), qh, ())),
                "wl_output" if version >= 4 => {
                    let o: wl_output::WlOutput = r.bind(name, 4, qh, ());
                    s.outputs.push((o, String::new()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(s: &mut Self, o: &wl_output::WlOutput, e: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_output::Event::Name { name } = e
            && let Some(entry) = s.outputs.iter_mut().find(|(x, _)| x == o)
        {
            entry.1 = name;
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(s: &mut Self, seat: &wl_seat::WlSeat, e: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(c) } = e
            && c.contains(wl_seat::Capability::Pointer)
            && s.pointer.is_none()
        {
            s.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(s: &mut Self, p: &wl_pointer::WlPointer, e: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_pointer::Event::Enter { serial, .. } = e
            && s.hide_cursor
        {
            p.set_cursor(serial, None, 0, 0);
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    fn event(_: &mut Self, w: &xdg_wm_base::XdgWmBase, e: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = e {
            w.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for State {
    fn event(s: &mut Self, x: &xdg_surface::XdgSurface, e: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = e {
            x.ack_configure(serial);
            s.configured = true;
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for State {
    fn event(s: &mut Self, _: &xdg_toplevel::XdgToplevel, e: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            xdg_toplevel::Event::Configure { width, height, .. } if width > 0 && height > 0 && !s.ready => {
                s.size = (width, height);
            }
            xdg_toplevel::Event::Close => s.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(s: &mut Self, _: &wl_callback::WlCallback, e: wl_callback::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_callback::Event::Done { .. } = e {
            s.stats.callbacks += 1;
            s.total.callbacks += 1;
            draw(s, qh);
        }
    }
}

impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, ()> for State {
    fn event(s: &mut Self, _: &wp_presentation_feedback::WpPresentationFeedback, e: wp_presentation_feedback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            wp_presentation_feedback::Event::Presented { tv_sec_hi, tv_sec_lo, tv_nsec, refresh, seq_hi, seq_lo, flags } => {
                let seq = ((seq_hi as u64) << 32) | seq_lo as u64;
                let ns = ((((tv_sec_hi as u128) << 32) | tv_sec_lo as u128) * 1_000_000_000) + tv_nsec as u128;
                let flags = match flags { WEnum::Value(f) => f, WEnum::Unknown(_) => wp_presentation_feedback::Kind::empty() };
                for st in [&mut s.stats, &mut s.total] {
                    st.presented += 1;
                    st.refresh_ns = refresh;
                    if flags.contains(wp_presentation_feedback::Kind::ZeroCopy) { st.zero_copy += 1; }
                    if flags.contains(wp_presentation_feedback::Kind::Vsync) { st.vsync += 1; }
                    if let Some(prev) = st.last_seq && seq > prev + 1 && refresh != 0 { st.gaps += seq - prev - 1; }
                    if let Some(prev) = st.last_ns { st.worst_interval_ns = st.worst_interval_ns.max(ns.saturating_sub(prev)); }
                    st.last_seq = Some(seq);
                    st.last_ns = Some(ns);
                }
            }
            wp_presentation_feedback::Event::Discarded => {
                s.stats.discarded += 1;
                s.total.discarded += 1;
            }
            _ => {}
        }
    }
}

macro_rules! ignore {
    ($($t:ty),*) => { $(impl Dispatch<$t, ()> for State {
        fn event(_: &mut Self, _: &$t, _: <$t as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    })* };
}
impl Dispatch<wp_image_description_info_v1::WpImageDescriptionInfoV1, ()> for State {
    fn event(s: &mut Self, _: &wp_image_description_info_v1::WpImageDescriptionInfoV1, e: wp_image_description_info_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use wp_image_description_info_v1::Event;
        let line = match e {
            Event::PrimariesNamed { primaries } => format!("\"primaries\": \"{primaries:?}\""),
            Event::TfNamed { tf } => format!("\"tf\": \"{tf:?}\""),
            Event::Luminances { min_lum, max_lum, reference_lum } => format!(
                "\"luminances\": [{}, {max_lum}, {reference_lum}]", min_lum as f64 / 10000.0
            ),
            Event::TargetLuminance { min_lum, max_lum } => format!(
                "\"targetLuminance\": [{}, {max_lum}]", min_lum as f64 / 10000.0
            ),
            Event::TargetMaxCll { max_cll } => format!("\"targetMaxCll\": {max_cll}"),
            _ => return,
        };
        s.info.push(line);
    }
}

ignore!(
    wp_color_management_surface_feedback_v1::WpColorManagementSurfaceFeedbackV1,
    wl_compositor::WlCompositor, wl_shm::WlShm, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer,
    wl_surface::WlSurface, wp_presentation::WpPresentation, wp_color_manager_v1::WpColorManagerV1,
    wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1,
    wp_image_description_v1::WpImageDescriptionV1,
    wp_color_management_surface_v1::WpColorManagementSurfaceV1
);
