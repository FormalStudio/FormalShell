//! The GPU path behind `render.backend`: one wgpu Vulkan device on the
//! compositor's own render node, vello_hybrid drawing a surface's damage
//! into a canvas texture of its own, and linux-dmabuf buffers exported out
//! of Vulkan that the canvas is copied into for the compositor to read.
//!
//! Resolved once at start ([`resolve`]). Anything it cannot find (no
//! linux-dmabuf v4, a main device with no render node, no Vulkan device on
//! that node but llvmpipe, a driver that cannot export a linear dmabuf)
//! leaves the shell on vello_cpu with the reason logged and in `debug
//! dump`. A device lost later sends every surface back to the CPU on its
//! next present.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::CStr;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use ash::vk;
use crate::settings::{Backend, RenderDevice};
use smithay_client_toolkit::dmabuf::{DmabufFeedback, DmabufHandler, DmabufState};
use smithay_client_toolkit::reexports::client::globals::GlobalList;
use smithay_client_toolkit::reexports::client::protocol::wl_buffer::WlBuffer;
use smithay_client_toolkit::reexports::client::{Connection, EventQueue, Proxy, QueueHandle, backend::ObjectId};
use smithay_client_toolkit::reexports::protocols::wp::linux_dmabuf::zv1::client::{zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1};
use vello_common_hybrid::filter_effects::{Filter, FilterFunction};
use vello_common_hybrid::paint::{Image, ImageId, ImageSource, Tint, TintMode};
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::kurbo::{Affine, BezPath, Rect, Shape, Stroke};
use vello_cpu::peniko::{BlendMode, Fill, Gradient, ImageSampler};
use vello_cpu::Pixmap;

use crate::render::Raster;
use fs_types::IRect;

/// The square every frame's damage is drawn in, a piece at a time: the
/// renderer's depth target is made once at this size and every render
/// pass has to match it. Each piece is a render and a submit of its own
/// (about 0.5ms of the frame on g815's Intel), so the square holds a
/// 1600 tall sidebar's damage whole, for 16 MB of tile and as much depth.
pub const TILE: i32 = 2048;
/// The atlas small pictures (glyph coverage, icons) are packed into.
const ATLAS: u32 = 2048;
/// Past this side a picture gets a texture of its own instead of atlas room:
/// with only pictures this small in it, the budget below leaves the atlases
/// far from full however they fragment (vello_hybrid panics on a full one).
const BIG: u16 = 256;
/// Atlas bytes kept before the pictures unused longest are dropped: half
/// of two atlases, so the allocator never runs out of room for one more
/// (vello_hybrid panics when it does).
const ATLAS_BUDGET: usize = (ATLAS * ATLAS * 4) as usize;
/// Atlas bytes past which a draw that uploads nothing drops a few of the
/// pictures unused longest, so the budget is rarely met: dropping down
/// from it all at once is a render pass a picture, thousands of them in
/// one frame (134ms on the rig's Intel).
const ATLAS_TRIM: usize = ATLAS_BUDGET / 2;
/// Atlas bytes past which a frame that uploads drops some too. Each drop
/// is a render pass (about 0.1ms on g815's NVIDIA, where a card's morph
/// uploading 5 to 19 pictures a frame painted in 1.8ms with them against
/// 0.5ms without), so an animation has the room between the two marks
/// before it pays for any.
const ATLAS_CROWDED: usize = ATLAS_BUDGET / 4 * 3;
/// Pictures a draw without uploads drops at most.
const IDLE_STEP: usize = 4;
/// Pictures an uploading frame's trim drops at most.
const TRIM_STEP: usize = 16;
/// Pictures of one size looked through, newest first, for one nothing
/// holds any more.
const REUSE_SCAN: usize = 16;
/// The widest texture the device is asked for. vello_hybrid makes its
/// alpha, paint and gradient rows this wide, and NVIDIA offers 32768; a
/// picture past it is uploaded in pieces of this side.
const MAX_SIDE: u32 = 8192;
/// Frames a picture with a texture of its own is kept unused while
/// something still holds it (a closed picker's cached thumbnails).
const OWN_UNUSED: u64 = 600;

const DRM_FORMAT_ABGR8888: u32 = u32::from_le_bytes(*b"AB24");
const DRM_FORMAT_MOD_LINEAR: u64 = 0;

thread_local! {
    static GPU: RefCell<Option<Gpu>> = const { RefCell::new(None) };
}

/// Where a frame's time on the GPU path went, summed over the renders and
/// submits since the last [`take_stats`]: a commit's trace line names them.
#[derive(Clone, Copy, Default)]
pub struct Stats {
    /// Scenes rendered, each with its own staging and command buffers.
    pub renders: u32,
    /// Queue submits.
    pub submits: u32,
    /// Pictures uploaded, and whether the atlas dropped old ones to fit them.
    pub uploads: u32,
    pub evicted: bool,
    /// Walking the nodes into vello_hybrid's scene, its strips made there.
    pub paint_us: u128,
    /// vello_hybrid's render: staging written and passes recorded.
    pub encode_us: u128,
    /// The recorded passes and copies encoded into Vulkan command buffers.
    pub finish_us: u128,
    /// The queue's submit.
    pub submit_us: u128,
}

thread_local! {
    static STATS: Cell<Stats> = const { Cell::new(Stats { renders: 0, submits: 0, uploads: 0, evicted: false, paint_us: 0, encode_us: 0, finish_us: 0, submit_us: 0 }) };
}

fn stat(f: impl FnOnce(&mut Stats)) {
    STATS.with(|s| {
        let mut v = s.get();
        f(&mut v);
        s.set(v);
    });
}

/// The stats since the last call, for the commit that ends a frame.
pub fn take_stats() -> Stats {
    STATS.with(Cell::take)
}

/// Set once the GPU path fails (the device lost, from whatever thread wgpu
/// calls that on, or a buffer it cannot make or finish): every surface goes
/// back to the CPU on its next present.
static LOST: AtomicBool = AtomicBool::new(false);
static FAILED: Mutex<Option<String>> = Mutex::new(None);

/// Armed by `debug gpuLose`: the device is lost at the next picture upload.
static LOSE: AtomicBool = AtomicBool::new(false);

/// The rig's opt-in to `debug gpuLose`, set on the shell's launch line by
/// `dev/smoke.sh --gpu-lost`: without it any process of the user could
/// keep the shell off the GPU until it restarts.
const LOSE_OPT_IN: &str = "FORMALSHELL_SMOKE_GPU_LOSE";

pub fn lose_at_next_upload() -> Result<(), String> {
    if std::env::var_os(LOSE_OPT_IN).is_none_or(|v| v != "1") {
        return Err(format!("debug gpuLose needs {LOSE_OPT_IN}=1 in the shell's environment"));
    }
    if !active() {
        return Err("the shell is not drawing on the GPU".into());
    }
    LOSE.store(true, Ordering::Relaxed);
    Ok(())
}

fn fail(reason: String) {
    crate::trace::render_fallback(&reason);
    FAILED.lock().unwrap().get_or_insert(reason);
    LOST.store(true, Ordering::Relaxed);
}

/// What `debug dump` reports: the backend asked for, the one drawing, why
/// the GPU is not drawing when it is not, and the device when it is.
#[derive(Clone)]
pub struct Status {
    pub asked: Backend,
    pub device_asked: RenderDevice,
    pub backend: &'static str,
    pub reason: Option<String>,
    pub device: Option<String>,
}

static STATUS: Mutex<Option<Status>> = Mutex::new(None);

pub fn status() -> Status {
    take_started();
    let lost = LOST.load(Ordering::Relaxed);
    let mut s = STATUS.lock().unwrap().clone().unwrap_or(Status { asked: Backend::Auto, device_asked: RenderDevice::Compositor, backend: "cpu", reason: None, device: None });
    if lost && s.backend == "gpu" {
        s.backend = "cpu";
        s.reason = FAILED.lock().unwrap().clone();
    }
    s
}

/// True while surfaces should draw on the GPU. Takes the device over once
/// the thread opening it is done, so surfaces drawn on the CPU before then
/// move across on their next present.
pub fn active() -> bool {
    take_started();
    !LOST.load(Ordering::Relaxed) && GPU.with(|g| g.borrow().is_some())
}

thread_local! {
    static STARTING: RefCell<Option<Starting>> = const { RefCell::new(None) };
    static WOKEN: RefCell<Option<calloop::ping::PingSource>> = const { RefCell::new(None) };
}

/// Calls `up` on the loop's own thread once the device is up, so surfaces
/// with nothing to draw move across too.
pub fn watch<D: 'static>(handle: &calloop::LoopHandle<'static, D>, up: fn(&mut D)) {
    let Some(source) = WOKEN.with(|w| w.borrow_mut().take()) else { return };
    let inserted = handle.insert_source(source, move |_, _, data| {
        if active() {
            up(data);
        }
    });
    if let Err(e) = inserted {
        eprintln!("formalshell: render: watching the GPU start: {e}");
    }
}

/// The Wayland half, kept on the main thread while `gpu-start` opens the
/// device.
struct Starting {
    asked: Backend,
    device_asked: RenderDevice,
    /// Why the device opening is not the one `render.device` asked for.
    note: Option<String>,
    wl: Wl,
    wl_queue: EventQueue<Wl>,
    opened: std::sync::mpsc::Receiver<Result<Device, String>>,
}

fn take_started() {
    let done = STARTING.with(|s| {
        let mut s = s.borrow_mut();
        let opened = s.as_ref()?.opened.try_recv();
        match opened {
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Ok(device) => s.take().map(|st| (st, device)),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => s.take().map(|st| (st, Err("the thread opening the GPU died".to_string()))),
        }
    });
    let Some((st, device)) = done else { return };
    let tried = device.and_then(|d| Gpu::assemble(d, st.wl, st.wl_queue));
    settle((st.asked, st.device_asked), st.note, tried);
}

fn settle((asked, device_asked): (Backend, RenderDevice), note: Option<String>, tried: Result<Gpu, String>) {
    let joined = |why: Option<String>| match (note.clone(), why) {
        (Some(n), Some(w)) => Some(format!("{n}; {w}")),
        (n, w) => n.or(w),
    };
    let status = match tried {
        Ok(gpu) => {
            let (device, why) = (gpu.name.clone(), joined(gpu.why.clone()));
            eprintln!("formalshell: render: drawing on the GPU ({device}){}", why.as_ref().map_or(String::new(), |w| format!(": {w}")));
            GPU.with(|g| *g.borrow_mut() = Some(gpu));
            Status { asked, device_asked, backend: "gpu", reason: why, device: Some(device) }
        }
        Err(reason) => {
            if asked != Backend::Cpu {
                eprintln!("formalshell: render: drawing on the CPU: {reason}");
            }
            Status { asked, device_asked, backend: "cpu", reason: joined(Some(reason)), device: None }
        }
    };
    *STATUS.lock().unwrap() = Some(status);
}

/// The device, while it is not lost. A lost one is dropped here, unused:
/// vello_hybrid panics on any render on it (`write_buffer_with` on a lost
/// device gives None, which it `expect`s).
fn with<T>(f: impl FnOnce(&mut Gpu) -> T) -> Option<T> {
    GPU.with(|g| {
        if LOST.load(Ordering::Relaxed) {
            // Out of the cell first: what it owns may call back in here as it goes.
            let gone = g.borrow_mut().take();
            drop(gone);
            return None;
        }
        g.borrow_mut().as_mut().map(f)
    })
}

/// What a lost device or a wgpu error is reported through.
fn report_failures(device: &wgpu::Device) {
    device.on_uncaptured_error(Arc::new(|e| eprintln!("formalshell: render: wgpu: {e}")));
    device.set_device_lost_callback(|reason, message| fail(format!("the GPU device was lost ({reason:?}): {message}")));
}

/// `f`, a call into vello_hybrid, unless the device is lost. vello_hybrid
/// allocates through wgpu calls that panic on a lost device
/// (`create_buffer_init`, `write_buffer_with(..).expect`), and a loss is
/// learnt in whichever call meets it first, so one inside `f` is caught
/// here and gives the GPU path up. None when it did not run or the device
/// was lost while it did.
fn guarded<T>(what: &str, f: impl FnOnce() -> T) -> Option<T> {
    if LOST.load(Ordering::Relaxed) {
        return None;
    }
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(_) if LOST.load(Ordering::Relaxed) => None,
        Ok(done) => Some(done),
        Err(panic) => {
            let message = panic.downcast_ref::<&str>().copied().or(panic.downcast_ref::<String>().map(String::as_str)).unwrap_or("no message");
            fail(format!("vello_hybrid panicked in {what}: {message}"));
            None
        }
    }
}

/// vello_hybrid's render of `scene` into `view`. False when the device is
/// lost, before it (`paint` may have submitted, which is where a loss is
/// learnt) or in it.
#[allow(clippy::too_many_arguments)]
fn render(
    renderer: &mut vello_hybrid::Renderer,
    scene: &vello_hybrid::Scene,
    resources: &mut vello_hybrid::Resources,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    bindings: &vello_hybrid::TextureBindings,
) -> bool {
    let size = vello_hybrid::RenderSize { width: TILE as u32, height: TILE as u32 };
    match guarded("a render", || renderer.render(scene, resources, device, queue, encoder, &size, view, bindings)) {
        None => false,
        Some(drawn) => {
            if let Err(e) = drawn {
                eprintln!("formalshell: render: vello_hybrid: {e}");
            }
            true
        }
    }
}

/// Picks the backend for this run, once, before any surface is made. The
/// compositor's render node is read here, and `render.device`'s where it
/// names another; the driver and device open on a thread of their own
/// (NVIDIA's takes 0.75s on g815), and every surface draws on the CPU until
/// they are up.
pub fn resolve(asked: Backend, device_asked: RenderDevice, conn: &Connection, globals: &GlobalList) {
    let both = (asked, device_asked);
    let started = match asked {
        Backend::Cpu => Err("render.backend is cpu".to_string()),
        Backend::Auto | Backend::Gpu => wayland(conn, globals),
    };
    let (wl, wl_queue, compositor) = match started {
        Ok(w) => w,
        Err(reason) => return settle(both, None, Err(reason)),
    };
    // A device asked for by name is drawn on whatever it is; `auto`'s
    // choice of the CPU reads the compositor's alone.
    let compositor_rdev = compositor.rdev;
    let (node, chosen, note) = match device_asked {
        RenderDevice::Compositor => (compositor, false, None),
        class => match class_node(class == RenderDevice::Discrete) {
            Some(node) => (node, true, None),
            None => (compositor, false, Some(format!("render.device is {}, and no {0} GPU has a render node here, so the compositor's draws", class.as_str()))),
        },
    };
    if asked == Backend::Auto && !chosen && on_root_bus(&node) {
        return settle(both, note, Err(format!("auto: {} is an integrated GPU on the root PCI bus, where the CPU draws for less", node.path)));
    }
    if asked == Backend::Auto && !chosen && kernel_driver(&node).as_deref() == Some("nvidia") {
        return settle(both, note, Err(format!("auto: {} is NVIDIA's driver, whose Vulkan device wakes the shell 100 times a second while idle", node.path)));
    }
    let picks = if chosen { Backend::Gpu } else { asked };
    let (tx, opened) = std::sync::mpsc::channel();
    let (ping, source) = match calloop::ping::make_ping() {
        Ok(p) => p,
        Err(e) => return settle(both, note, Err(format!("a wakeup for the GPU thread: {e}"))),
    };
    WOKEN.with(|w| *w.borrow_mut() = Some(source));
    let spawned = std::thread::Builder::new().name("gpu-start".into()).spawn(move || {
        let _ = tx.send(Device::open(&node, picks, chosen && node.rdev != compositor_rdev));
        ping.ping();
    });
    if let Err(e) = spawned {
        return settle(both, note, Err(format!("starting the GPU thread: {e}")));
    }
    *STATUS.lock().unwrap() = Some(Status { asked, device_asked, backend: "cpu", reason: Some("the GPU is starting".into()), device: None });
    STARTING.with(|s| *s.borrow_mut() = Some(Starting { asked, device_asked, note, wl, wl_queue, opened }));
}

/// The render node of the machine's discrete GPU, or its integrated one,
/// told apart as `auto` tells them, by `on_root_bus`. Not by `boot_vga`:
/// g815 in its discrete-only mode boots on NVIDIA, which then carries it.
/// A node with no PCI display controller behind it (vkms, vgem) is neither.
fn class_node(discrete: bool) -> Option<Node> {
    let mut names: Vec<_> = std::fs::read_dir("/sys/class/drm").ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("renderD")).collect();
    names.sort();
    names.into_iter().find_map(|name| {
        let class = std::fs::read_to_string(format!("/sys/class/drm/{name}/device/class")).ok()?;
        if !class.starts_with("0x03") {
            return None;
        }
        let numbers = std::fs::read_to_string(format!("/sys/class/drm/{name}/dev")).ok()?;
        let (a, b) = numbers.trim().split_once(':')?;
        let node = Node { path: format!("/dev/dri/{name}"), rdev: (a.parse().ok()?, b.parse().ok()?) };
        (on_root_bus(&node) != discrete).then_some(node)
    })
}

/// The linux-dmabuf objects, on a queue of their own so the protocol's
/// handler never has to be the App's: the main loop reads their events off
/// the socket and a present dispatches them.
struct Wl {
    dmabuf: DmabufState,
    feedback: Option<DmabufFeedback>,
    released: HashMap<ObjectId, Rc<Cell<bool>>>,
}

impl DmabufHandler for Wl {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf
    }

    fn dmabuf_feedback(&mut self, _: &Connection, _: &QueueHandle<Self>, proxy: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1, feedback: DmabufFeedback) {
        self.feedback = Some(feedback);
        proxy.destroy();
    }

    fn created(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, _: WlBuffer) {}

    fn failed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1) {}

    fn released(&mut self, _: &Connection, _: &QueueHandle<Self>, buffer: &WlBuffer) {
        if let Some(flag) = self.released.get(&buffer.id()) {
            flag.set(true);
        }
    }
}

smithay_client_toolkit::delegate_dispatch2!(Wl);

/// A picture's place: a slot in the atlas, or a texture of its own.
enum Placed {
    Atlas(ImageId),
    Own(Vec<Piece>),
}

/// One texture of a picture with its own: the picture's pixels from
/// `at`, `size` of them.
#[derive(Clone, Copy)]
struct Piece {
    id: vello_hybrid::TextureId,
    at: (u16, u16),
    size: (u16, u16),
}

struct Uploaded {
    /// Held so the address the table is keyed by is never reused under it.
    /// The only reference left, nothing can draw the picture again.
    pixmap: Arc<Pixmap>,
    placed: Placed,
    bytes: usize,
    used: u64,
    /// An atlas picture's layer and corner, for the picture that takes its
    /// room over.
    at: Option<(u32, [u32; 2])>,
}

/// One frame's atlas uploads: their rows in one buffer written through the
/// queue once (each `write_buffer` is a staging buffer of wgpu's own), and
/// the copies out of it recorded after everything the uploads' encoder
/// holds by then, an atlas grown or a picture's room cleared.
#[derive(Default)]
struct Staging {
    buffer: Option<wgpu::Buffer>,
    bytes: Vec<u8>,
    copies: Vec<StagedCopy>,
    /// Where the writer last put a picture, for [`Uploaded::at`].
    last: Option<(u32, [u32; 2])>,
}

struct StagedCopy {
    from: u64,
    stride: u32,
    layer: u32,
    offset: [u32; 2],
    size: (u32, u32),
}

impl Staging {
    fn add(&mut self, pixmap: &Pixmap, layer: u32, offset: [u32; 2]) {
        let (w, h) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
        let row = 4 * w as usize;
        let stride = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize);
        let from = self.bytes.len();
        self.bytes.resize(from + stride * h as usize, 0);
        for (src, dst) in pixmap.data_as_u8_slice().chunks_exact(row).zip(self.bytes[from..].chunks_exact_mut(stride)) {
            dst[..row].copy_from_slice(src);
        }
        self.copies.push(StagedCopy { from: from as u64, stride: stride as u32, layer, offset, size: (w, h) });
        self.last = Some((layer, offset));
    }
}

pub struct Gpu {
    name: String,
    why: Option<String>,
    apart: bool,
    instance: ash::Instance,
    physical: vk::PhysicalDevice,
    raw: ash::Device,
    family: u32,
    fd_fns: ash::khr::external_memory_fd::Device,
    /// Dropped ahead of the device.
    fence: Option<Fence>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: vello_hybrid::Renderer,
    resources: vello_hybrid::Resources,
    scene: vello_hybrid::Scene,
    tile: wgpu::Texture,
    tile_view: wgpu::TextureView,
    bindings: vello_hybrid::TextureBindings,
    images: HashMap<usize, Uploaded>,
    /// The atlas pictures' keys by size, oldest first.
    sized: HashMap<(u16, u16), Vec<usize>>,
    staging: RefCell<Staging>,
    /// The frame that last trimmed the atlas, and the pictures it found
    /// unused longest, with the frame each was last used in.
    trimmed: u64,
    /// The draw being painted uploaded a picture.
    uploaded: bool,
    oldest: std::collections::VecDeque<(u64, usize)>,
    atlas_bytes: usize,
    next_texture: u64,
    frame: u64,
    uploads: Option<wgpu::CommandEncoder>,
    /// The last draw, recorded and not yet submitted.
    drawn: Option<wgpu::CommandEncoder>,
    fade: Option<Fade>,
    blend: Option<Fade>,
    /// Where the fade and blend passes draw before their pixels are copied
    /// into a dmabuf, as wide and as tall as the live buffers need.
    scratch: Option<wgpu::Texture>,
    /// The size of every live [`Buffer`], which the scratch target follows
    /// down when an output goes or its buffers are made again at another
    /// size or scale.
    live: Vec<(u32, u32)>,
    wl_queue: EventQueue<Wl>,
    wl: Wl,
}

/// The compositor's dmabuf feedback and the render node it names.
fn wayland(conn: &Connection, globals: &GlobalList) -> Result<(Wl, EventQueue<Wl>, Node), String> {
    let wl_queue = conn.new_event_queue::<Wl>();
    let qh = wl_queue.handle();
    let mut wl = Wl { dmabuf: DmabufState::new(globals, &qh), feedback: None, released: HashMap::new() };
    let mut wl_queue = wl_queue;
    if wl.dmabuf.version().unwrap_or(0) < 4 {
        return Err("the compositor offers no linux-dmabuf v4".into());
    }
    wl.dmabuf.get_default_feedback(&qh).map_err(|e| format!("linux-dmabuf feedback: {e}"))?;
    for _ in 0..3 {
        if wl.feedback.is_some() {
            break;
        }
        wl_queue.roundtrip(&mut wl).map_err(|e| format!("linux-dmabuf roundtrip: {e}"))?;
    }
    let feedback = wl.feedback.as_ref().ok_or("the compositor sent no dmabuf feedback")?;
    let linear = feedback.tranches().iter().any(|t| {
        t.formats.iter().any(|&i| feedback.format_table().get(i as usize).is_some_and(|f| f.format == DRM_FORMAT_ABGR8888 && f.modifier == DRM_FORMAT_MOD_LINEAR))
    });
    if !linear {
        return Err("the compositor takes no linear ABGR8888 dmabuf".into());
    }
    let node = render_node(feedback.main_device()).ok_or("the compositor's main device has no render node")?;
    Ok((wl, wl_queue, node))
}

/// What `auto` draws on, off the Vulkan device behind the compositor's
/// render node (never a software one, which `on_node` passes over): the
/// GPU, and why, or the CPU, and why. The measurements behind it are in
/// docs/superpowers/specs/2026-10-31-gpu-rendering.md.
fn auto_picks(info: &wgpu::AdapterInfo) -> Result<String, String> {
    let name = &info.name;
    match info.device_type {
        wgpu::DeviceType::DiscreteGpu => Ok(format!("auto: {name} is a discrete GPU the compositor renders on")),
        // Measured on two (Arrow Lake, Alder Lake-N): an animated bar frame
        // costs three to five times the CPU's CPU time there, and 50 MB.
        wgpu::DeviceType::IntegratedGpu => Err(format!("auto: {name} is an integrated GPU, where the CPU draws for less")),
        wgpu::DeviceType::Cpu => Err(format!("auto: {name} is a software Vulkan device")),
        other => Err(format!("auto: {name} is a {other:?} device, unmeasured")),
    }
}

/// A binary semaphore signalled after each present's submit, exported as
/// a sync_file and put on the dmabuf as its write fence: the compositor's
/// read waits on the GPU and the shell does not. Exporting a SYNC_FD
/// unsignals it, so the one semaphore serves every present.
struct Fence {
    raw: ash::Device,
    fns: ash::khr::external_semaphore_fd::Device,
    semaphore: vk::Semaphore,
}

impl Fence {
    /// None on a driver or kernel that cannot export or take one.
    fn new(instance: &ash::Instance, physical: vk::PhysicalDevice, raw: &ash::Device) -> Option<Self> {
        // SAFETY: the device is live and was opened with the extension
        // (`sync_fd` checked it first).
        unsafe {
            let info = vk::PhysicalDeviceExternalSemaphoreInfo::default().handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
            let mut props = vk::ExternalSemaphoreProperties::default();
            instance.get_physical_device_external_semaphore_properties(physical, &info, &mut props);
            if !props.external_semaphore_features.contains(vk::ExternalSemaphoreFeatureFlags::EXPORTABLE) {
                return None;
            }
            let mut export = vk::ExportSemaphoreCreateInfo::default().handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
            let semaphore = raw.create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut export), None).ok()?;
            Some(Self { raw: raw.clone(), fns: ash::khr::external_semaphore_fd::Device::new(instance, raw), semaphore })
        }
    }

    /// A signal after everything submitted so far, in a batch of its own:
    /// one wgpu dropped is a failure here and now, never a signal left
    /// queued for a later submit.
    fn signal(&self, queue: &wgpu::Queue) -> Result<(), String> {
        // SAFETY: the semaphore is this device's and unsignalled (every
        // earlier signal was exported, which unsignals it, or waited on),
        // and only this thread submits to the queue.
        unsafe {
            let q = queue.as_hal::<wgpu::hal::api::Vulkan>().ok_or("not a Vulkan queue")?;
            let semaphores = [self.semaphore];
            self.raw.queue_submit(q.as_raw(), &[vk::SubmitInfo::default().signal_semaphores(&semaphores)], vk::Fence::null()).map_err(|e| format!("vkQueueSubmit: {e}"))
        }
    }

    /// The signal a submit just made, put on `dmabuf` as its write fence.
    fn attach(&self, dmabuf: &OwnedFd) -> Result<(), String> {
        // SAFETY: a signal of the semaphore was submitted just before.
        let fd = unsafe { self.fns.get_semaphore_fd(&vk::SemaphoreGetFdInfoKHR::default().semaphore(self.semaphore).handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)) }
            .map_err(|e| format!("vkGetSemaphoreFdKHR: {e}"))?;
        // -1 is a signal already reached: nothing to wait on.
        if fd < 0 {
            return Ok(());
        }
        // SAFETY: the export hands the fd over.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        #[repr(C)]
        struct ImportSyncFile {
            flags: u32,
            fd: i32,
        }
        // _IOW('b', 3, struct dma_buf_import_sync_file), Linux 6.0.
        const DMA_BUF_IOCTL_IMPORT_SYNC_FILE: u64 = 0x4008_6203;
        const DMA_BUF_SYNC_WRITE: u32 = 2;
        let mut arg = ImportSyncFile { flags: DMA_BUF_SYNC_WRITE, fd: fd.as_raw_fd() };
        // SAFETY: both fds are live; the kernel reads `arg` alone.
        let r = unsafe { libc::ioctl(dmabuf.as_raw_fd(), DMA_BUF_IOCTL_IMPORT_SYNC_FILE as _, &mut arg as *mut ImportSyncFile) };
        if r < 0 {
            return Err(format!("DMA_BUF_IOCTL_IMPORT_SYNC_FILE: {}", std::io::Error::last_os_error()));
        }
        Ok(())
    }
}

impl Drop for Fence {
    fn drop(&mut self) {
        // SAFETY: nothing still on the queue can signal it once it idles.
        unsafe {
            let _ = self.raw.device_wait_idle();
            self.raw.destroy_semaphore(self.semaphore, None);
        }
    }
}

/// Everything Vulkan, opened off the main thread.
struct Device {
    name: String,
    /// Why `auto` took the GPU, when it did.
    why: Option<String>,
    /// Another GPU than the compositor's: what it exports lives in system
    /// memory, where the compositor's GPU can reach it.
    apart: bool,
    instance: ash::Instance,
    physical: vk::PhysicalDevice,
    raw: ash::Device,
    family: u32,
    fd_fns: ash::khr::external_memory_fd::Device,
    fence: Option<Fence>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: vello_hybrid::Renderer,
    resources: vello_hybrid::Resources,
    tile: wgpu::Texture,
    tile_view: wgpu::TextureView,
}

impl Device {
    fn open(node: &Node, asked: Backend, apart: bool) -> Result<Self, String> {
        let adapter = adapter(node)?;
        let info = adapter.get_info();
        let name = format!("{} on {}", info.name, node.path);
        let why = if asked == Backend::Auto { Some(auto_picks(&info)?) } else { None };
        let limits = wgpu::Limits { max_texture_dimension_2d: MAX_SIDE.min(adapter.limits().max_texture_dimension_2d), ..adapter.limits() };

        // SAFETY: the hal adapter is this wgpu adapter's own and outlives
        // the calls; the extensions added are checked as supported first.
        let (hal_device, instance_raw, physical, sync_fd) = unsafe {
            let hal = adapter.as_hal::<wgpu::hal::api::Vulkan>().ok_or("not a Vulkan adapter")?;
            let instance_raw = hal.shared_instance().raw_instance().clone();
            let physical = hal.raw_physical_device();
            let have = instance_raw.enumerate_device_extension_properties(physical).map_err(|e| format!("device extensions: {e}"))?;
            let has = |n: &CStr| have.iter().any(|p| p.extension_name_as_c_str().is_ok_and(|e| e == n));
            for need in [ash::khr::external_memory_fd::NAME, ash::ext::external_memory_dma_buf::NAME, ash::ext::image_drm_format_modifier::NAME, ash::ext::queue_family_foreign::NAME] {
                if !has(need) {
                    return Err(format!("{} lacks {}", info.name, need.to_string_lossy()));
                }
            }
            let sync_fd = has(ash::khr::external_semaphore_fd::NAME);
            let open = hal
                .open_with_callback(
                    wgpu::Features::empty(),
                    &limits,
                    &wgpu::MemoryHints::MemoryUsage,
                    Some(Box::new(move |args| {
                        // wgpu enables neither; the second is what lets a
                        // barrier name VK_QUEUE_FAMILY_FOREIGN_EXT.
                        for ext in [ash::ext::image_drm_format_modifier::NAME, ash::ext::queue_family_foreign::NAME] {
                            if !args.extensions.contains(&ext) {
                                args.extensions.push(ext);
                            }
                        }
                        if sync_fd && !args.extensions.contains(&ash::khr::external_semaphore_fd::NAME) {
                            args.extensions.push(ash::khr::external_semaphore_fd::NAME);
                        }
                    })),
                )
                .map_err(|e| format!("opening {}: {e}", info.name))?;
            (open, instance_raw, physical, sync_fd)
        };
        let raw = hal_device.device.raw_device().clone();
        let family = hal_device.device.queue_family_index();
        let fd_fns = ash::khr::external_memory_fd::Device::new(&instance_raw, &raw);
        let fence = if sync_fd { Fence::new(&instance_raw, physical, &raw) } else { None };
        // SAFETY: the device was opened on this adapter with no features.
        let (device, queue) = unsafe {
            adapter.create_device_from_hal(
                hal_device,
                &wgpu::DeviceDescriptor { label: Some("formalshell"), required_limits: limits, memory_hints: wgpu::MemoryHints::MemoryUsage, ..Default::default() },
            )
        }
        .map_err(|e| format!("wgpu device: {e}"))?;
        report_failures(&device);

        let settings = vello_hybrid::RenderSettings {
            memory_settings: vello_hybrid::MemorySettings {
                image_atlas_config: vello_hybrid::AtlasConfig { initial_atlas_count: 0, max_atlases: 2, atlas_size: (ATLAS, ATLAS), auto_grow: true, ..Default::default() },
                ..Default::default()
            },
            ..Default::default()
        };
        let target = vello_hybrid::RenderTargetConfig { format: wgpu::TextureFormat::Rgba8Unorm, width: TILE as u32, height: TILE as u32 };
        let (renderer, resources) = vello_hybrid::Renderer::new_with(&device, &target, settings);
        let tile = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("formalshell tile"),
            size: wgpu::Extent3d { width: TILE as u32, height: TILE as u32, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let tile_view = tile.create_view(&wgpu::TextureViewDescriptor::default());
        Ok(Self { name, why, apart, instance: instance_raw, physical, raw, family, fd_fns, fence, device, queue, renderer, resources, tile, tile_view })
    }
}

impl Gpu {
    fn assemble(d: Device, wl: Wl, wl_queue: EventQueue<Wl>) -> Result<Self, String> {
        let Device { name, why, apart, instance, physical, raw, family, fd_fns, fence, device, queue, renderer, resources, tile, tile_view } = d;
        let mut gpu = Self {
            name,
            why,
            apart,
            instance,
            physical,
            raw,
            family,
            fd_fns,
            fence,
            device,
            queue,
            renderer,
            resources,
            scene: vello_hybrid::Scene::new(TILE as u16, TILE as u16),
            tile,
            tile_view,
            bindings: vello_hybrid::TextureBindings::new(),
            images: HashMap::new(),
            sized: HashMap::new(),
            staging: RefCell::new(Staging::default()),
            trimmed: 0,
            uploaded: false,
            oldest: std::collections::VecDeque::new(),
            atlas_bytes: 0,
            next_texture: 1,
            frame: 0,
            uploads: None,
            drawn: None,
            fade: None,
            blend: None,
            scratch: None,
            live: Vec::new(),
            wl_queue,
            wl,
        };
        // A driver that cannot export one says so here, not on the first frame.
        gpu.export(16, 16).map_err(|e| format!("exporting a dmabuf: {e}"))?;
        Ok(gpu)
    }

    /// A linear RGBA image the compositor can read, its memory exported as
    /// a dmabuf, and the wl_buffer and wgpu texture over it.
    fn export(&mut self, w: u32, h: u32) -> Result<Buffer, String> {
        let raw = &self.raw;
        let modifiers = [DRM_FORMAT_MOD_LINEAR];
        let mut list = vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&modifiers);
        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::R8G8B8A8_UNORM)
            .extent(vk::Extent3D { width: w, height: h, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut external)
            .push_next(&mut list);
        // SAFETY: every handle is this device's; on any failure what was
        // made is destroyed before returning.
        unsafe {
            let image = raw.create_image(&info, None).map_err(|e| format!("vkCreateImage: {e}"))?;
            let req = raw.get_image_memory_requirements(image);
            let props = self.instance.get_physical_device_memory_properties(self.physical);
            let types = props.memory_types_as_slice();
            let pick = |flags: vk::MemoryPropertyFlags| (0..types.len()).find(|&i| req.memory_type_bits & (1 << i) != 0 && types[i].property_flags.contains(flags));
            // Another GPU's VRAM is out of the compositor's reach: i915 took
            // NVIDIA's linear dmabuf and then failed every execbuf with ENOMEM.
            let system = |i: usize| types[i].property_flags.contains(vk::MemoryPropertyFlags::HOST_VISIBLE) && !types[i].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL);
            let index = if self.apart {
                (0..types.len()).find(|&i| req.memory_type_bits & (1 << i) != 0 && system(i))
            } else {
                pick(vk::MemoryPropertyFlags::DEVICE_LOCAL).or_else(|| pick(vk::MemoryPropertyFlags::empty()))
            };
            let Some(index) = index else {
                raw.destroy_image(image, None);
                return Err(if self.apart { "no system memory type the image can be exported from" } else { "no memory type for the image" }.into());
            };
            let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let alloc = vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(index as u32).push_next(&mut export).push_next(&mut dedicated);
            let memory = match raw.allocate_memory(&alloc, None) {
                Ok(m) => m,
                Err(e) => {
                    raw.destroy_image(image, None);
                    return Err(format!("vkAllocateMemory: {e}"));
                }
            };
            let fail = |what: String| {
                raw.destroy_image(image, None);
                raw.free_memory(memory, None);
                what
            };
            raw.bind_image_memory(image, memory, 0).map_err(|e| fail(format!("vkBindImageMemory: {e}")))?;
            let fd = self
                .fd_fns
                .get_memory_fd(&vk::MemoryGetFdInfoKHR::default().memory(memory).handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT))
                .map_err(|e| fail(format!("vkGetMemoryFdKHR: {e}")))?;
            let fd = OwnedFd::from_raw_fd(fd);
            let plane = raw.get_image_subresource_layout(image, vk::ImageSubresource { aspect_mask: vk::ImageAspectFlags::MEMORY_PLANE_0_EXT, mip_level: 0, array_layer: 0 });

            let params = self.wl.dmabuf.create_params(&self.wl_queue.handle()).map_err(|e| fail(format!("linux-dmabuf params: {e}")))?;
            params.add(fd.as_fd(), 0, plane.offset as u32, plane.row_pitch as u32, DRM_FORMAT_MOD_LINEAR);
            let (wl_buffer, params) = params.create_immed(w as i32, h as i32, DRM_FORMAT_ABGR8888, zwp_linux_buffer_params_v1::Flags::empty(), &self.wl_queue.handle());
            params.destroy();

            let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
            let hal_desc = wgpu::hal::TextureDescriptor {
                label: Some("formalshell dmabuf"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUses::COPY_SRC | wgpu::TextureUses::COPY_DST,
                memory_flags: wgpu::hal::MemoryFlags::empty(),
                view_formats: Vec::new(),
            };
            let hal_device = self.device.as_hal::<wgpu::hal::api::Vulkan>().ok_or_else(|| fail("not a Vulkan device".into()))?;
            let hal_texture = hal_device.texture_from_raw(image, &hal_desc, None, wgpu::hal::vulkan::TextureMemory::Dedicated(memory));
            drop(hal_device);
            let texture = self.device.create_texture_from_hal::<wgpu::hal::api::Vulkan>(
                hal_texture,
                &wgpu::TextureDescriptor {
                    label: Some("formalshell dmabuf"),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                },
            );
            let released = Rc::new(Cell::new(true));
            self.wl.released.insert(wl_buffer.id(), released.clone());
            Ok(Buffer { texture, image, fd, wl_buffer, released, held: Cell::new(None), stale: Vec::new() })
        }
    }

    /// The picture's place on the GPU, uploaded on its first use.
    /// None once the device is lost, so a paint that learns of it (an
    /// eviction's submit) uploads nothing more.
    fn place(&mut self, pixmap: &Arc<Pixmap>) -> Option<&Placed> {
        if LOST.load(Ordering::Relaxed) {
            return None;
        }
        let key = Arc::as_ptr(pixmap) as usize;
        let frame = self.frame;
        if !self.images.contains_key(&key) {
            let (w, h) = (pixmap.width(), pixmap.height());
            if w == 0 || h == 0 {
                return None;
            }
            let bytes = usize::from(w) * usize::from(h) * 4;
            let big = w > BIG || h > BIG;
            stat(|s| s.uploads += 1);
            self.uploaded = true;
            // An armed loss waits for a real upload to meet.
            let replaced = !big && !LOSE.load(Ordering::Relaxed) && self.replace(pixmap, key);
            if !big && !replaced {
                if self.atlas_bytes + bytes > ATLAS_BUDGET || LOSE.load(Ordering::Relaxed) {
                    self.evict(bytes);
                    if LOST.load(Ordering::Relaxed) {
                        return None;
                    }
                } else if self.atlas_bytes + bytes > ATLAS_CROWDED && self.trimmed != frame {
                    self.trimmed = frame;
                    self.trim(bytes, ATLAS_CROWDED, TRIM_STEP);
                }
            }
            if !replaced {
                let (placed, at) = if big {
                    let side = u16::try_from(self.device.limits().max_texture_dimension_2d).unwrap_or(u16::MAX);
                    let mut pieces = Vec::new();
                    for y in (0..h).step_by(usize::from(side)) {
                        for x in (0..w).step_by(usize::from(side)) {
                            let (pw, ph) = (side.min(w - x), side.min(h - y));
                            let size = wgpu::Extent3d { width: u32::from(pw), height: u32::from(ph), depth_or_array_layers: 1 };
                            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                                label: Some("formalshell picture"),
                                size,
                                mip_level_count: 1,
                                sample_count: 1,
                                dimension: wgpu::TextureDimension::D2,
                                format: wgpu::TextureFormat::Rgba8Unorm,
                                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                                view_formats: &[],
                            });
                            let offset = (u64::from(y) * u64::from(w) + u64::from(x)) * 4;
                            self.queue.write_texture(
                                texture.as_image_copy(),
                                pixmap.data_as_u8_slice(),
                                wgpu::TexelCopyBufferLayout { offset, bytes_per_row: Some(u32::from(w) * 4), rows_per_image: None },
                                size,
                            );
                            let id = vello_hybrid::TextureId(self.next_texture);
                            self.next_texture += 1;
                            self.bindings.insert(id, texture.create_view(&wgpu::TextureViewDescriptor::default()));
                            pieces.push(Piece { id, at: (x, y), size: (pw, ph) });
                        }
                    }
                    (Placed::Own(pieces), None)
                } else {
                    let encoder = self.uploads.get_or_insert_with(|| self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("formalshell uploads") }));
                    let writer = Pixels { pixmap, staging: &self.staging };
                    let id = guarded("an upload", || self.renderer.upload_image(&mut self.resources, &self.device, &self.queue, encoder, &writer))?;
                    self.atlas_bytes += bytes;
                    self.sized.entry((w, h)).or_default().push(key);
                    (Placed::Atlas(id), self.staging.borrow_mut().last.take())
                };
                self.images.insert(key, Uploaded { pixmap: pixmap.clone(), placed, bytes, used: frame, at });
            }
        }
        let entry = self.images.get_mut(&key)?;
        entry.used = frame;
        Some(&entry.placed)
    }

    /// `pixmap` into the room of an atlas picture its size that nothing
    /// holds any more, under the key `key`: a picture made again every
    /// frame (a rim's sweep through a blend) keeps one place in the atlas
    /// instead of filling it. False when no such picture is there.
    fn replace(&mut self, pixmap: &Arc<Pixmap>, key: usize) -> bool {
        let size = (pixmap.width(), pixmap.height());
        let Some(keys) = self.sized.get_mut(&size) else { return false };
        // Nothing drawing it: the scene being painted holds every picture
        // it draws, and the renders before it are submitted.
        let free = |k: &usize| self.images.get(k).is_some_and(|u| u.at.is_some() && Arc::strong_count(&u.pixmap) == 1);
        let Some(i) = keys.iter().rev().take(REUSE_SCAN).position(free).map(|back| keys.len() - 1 - back) else { return false };
        let old = keys.remove(i);
        keys.push(key);
        let Some(mut entry) = self.images.remove(&old) else { return false };
        let Some((layer, offset)) = entry.at else { return false };
        self.staging.borrow_mut().add(pixmap, layer, offset);
        entry.pixmap = pixmap.clone();
        entry.used = self.frame;
        self.images.insert(key, entry);
        true
    }

    /// The frame's staged uploads written and their copies recorded.
    fn stage(&mut self) {
        let staging = self.staging.get_mut();
        if staging.copies.is_empty() || LOST.load(Ordering::Relaxed) {
            staging.copies.clear();
            staging.bytes.clear();
            return;
        }
        let need = staging.bytes.len() as u64;
        if staging.buffer.as_ref().is_none_or(|b| b.size() < need) {
            staging.buffer = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("formalshell upload"),
                size: need.next_power_of_two().max(1 << 16),
                usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let Some(buffer) = &staging.buffer else { return };
        // Filled through the queue, not mapped: wgpu panics mapping a
        // buffer made on a lost device.
        self.queue.write_buffer(buffer, 0, &staging.bytes);
        let encoder = self.uploads.get_or_insert_with(|| self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("formalshell uploads") }));
        let atlas = self.renderer.atlas_texture();
        for c in staging.copies.drain(..) {
            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo { buffer, layout: wgpu::TexelCopyBufferLayout { offset: c.from, bytes_per_row: Some(c.stride), rows_per_image: Some(c.size.1) } },
                wgpu::TexelCopyTextureInfo { texture: atlas, mip_level: 0, origin: wgpu::Origin3d { x: c.offset[0], y: c.offset[1], z: c.layer }, aspect: wgpu::TextureAspect::All },
                wgpu::Extent3d { width: c.size.0, height: c.size.1, depth_or_array_layers: 1 },
            );
        }
        staging.bytes.clear();
    }

    /// Takes an atlas picture out of the tables, its room cleared by `encoder`.
    fn drop_atlas(&mut self, key: usize, encoder: &mut wgpu::CommandEncoder) {
        let Some(u) = self.images.remove(&key) else { return };
        let Placed::Atlas(id) = u.placed else { return };
        self.renderer.destroy_image(&mut self.resources, encoder, id);
        self.atlas_bytes -= u.bytes;
        let size = (u.pixmap.width(), u.pixmap.height());
        if let Some(keys) = self.sized.get_mut(&size) {
            keys.retain(|k| *k != key);
            if keys.is_empty() {
                self.sized.remove(&size);
            }
        }
    }

    /// Drops up to `step` of the atlas pictures unused longest, until
    /// `want` more bytes fit under `mark`, the clears riding the frame's
    /// own uploads.
    fn trim(&mut self, want: usize, mark: usize, step: usize) {
        if self.oldest.is_empty() {
            let mut old: Vec<(u64, usize)> = self.images.iter().filter(|(_, u)| matches!(u.placed, Placed::Atlas(_)) && u.used < self.frame).map(|(k, u)| (u.used, *k)).collect();
            old.sort_unstable();
            self.oldest = old.into();
        }
        let mut encoder = self.uploads.take().unwrap_or_else(|| self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("formalshell uploads") }));
        let mut dropped = 0;
        while dropped < step && self.atlas_bytes + want > mark {
            let Some((used, key)) = self.oldest.pop_front() else { break };
            // Drawn since the list was made: no longer among the oldest.
            if self.images.get(&key).is_some_and(|u| u.used == used) {
                self.drop_atlas(key, &mut encoder);
                dropped += 1;
            }
        }
        self.uploads = Some(encoder);
        if dropped > 0 {
            stat(|s| s.evicted = true);
        }
    }

    /// Drops the atlas pictures unused longest until `want` more bytes fit
    /// the budget; nothing this frame drew is dropped.
    fn evict(&mut self, want: usize) {
        stat(|s| s.evicted = true);
        self.oldest.clear();
        let mut old: Vec<(u64, usize)> = self.images.iter().filter(|(_, u)| matches!(u.placed, Placed::Atlas(_)) && u.used < self.frame).map(|(k, u)| (u.used, *k)).collect();
        old.sort_unstable();
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("formalshell evict") });
        for (_, key) in old {
            if self.atlas_bytes + want <= ATLAS_BUDGET / 2 {
                break;
            }
            self.drop_atlas(key, &mut encoder);
        }
        self.queue.submit([encoder.finish()]);
        if LOSE.swap(false, Ordering::Relaxed) {
            // As a driver fault loses it: the device invalid and the lost
            // callback run before the submit returns.
            self.device.destroy();
            let _ = self.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(std::time::Duration::from_secs(5)) });
        }
    }

    /// Drops the pictures with textures of their own that nothing else
    /// holds (the clock's digits of the minute before), or that nothing
    /// drew for a while (a closed picker's cached thumbnails), texture and
    /// pixmap. Run once a render is recorded: a binding removed after it
    /// stays alive in its commands.
    fn sweep(&mut self) {
        let frame = self.frame;
        let gone: Vec<usize> = self
            .images
            .iter()
            .filter(|(_, u)| matches!(u.placed, Placed::Own(..)) && (Arc::strong_count(&u.pixmap) == 1 || u.used + OWN_UNUSED < frame))
            .map(|(k, _)| *k)
            .collect();
        for key in gone {
            if let Some(Uploaded { placed: Placed::Own(pieces), .. }) = self.images.remove(&key) {
                for p in pieces {
                    self.bindings.remove(p.id);
                }
            }
        }
    }

    /// Draws what `paint` puts in the tile, whose top-left is `at` on
    /// `canvas`, and copies `parts` of it (canvas pixels) to their places.
    /// The commands stay unsubmitted ([`Gpu::flush`]) so the present that
    /// follows can ride the same submit.
    fn draw(&mut self, canvas: &wgpu::Texture, at: (i32, i32), parts: &[IRect], paint: impl FnOnce(&mut Frame)) {
        // vello_hybrid stages each render's strips and alphas through the
        // queue into buffers every render shares: the last one's commands
        // have to be submitted before the next one writes them.
        self.flush();
        let t0 = std::time::Instant::now();
        self.scene.reset();
        let mut frame = Frame { gpu: self, paint: Brush::Plain, paint_at: Affine::IDENTITY };
        paint(&mut frame);
        if !std::mem::take(&mut self.uploaded) && self.atlas_bytes > ATLAS_TRIM && self.trimmed != self.frame && !LOST.load(Ordering::Relaxed) {
            self.trimmed = self.frame;
            self.trim(0, ATLAS_TRIM, IDLE_STEP);
        }
        self.stage();
        let t1 = std::time::Instant::now();
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("formalshell tile") });
        let drew = render(&mut self.renderer, &self.scene, &mut self.resources, &self.device, &self.queue, &mut encoder, &self.tile_view, &self.bindings);
        stat(|s| {
            s.renders += 1;
            s.paint_us += (t1 - t0).as_micros();
            s.encode_us += t1.elapsed().as_micros();
        });
        if !drew {
            return;
        }
        self.sweep();
        for r in parts {
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo { texture: &self.tile, mip_level: 0, origin: wgpu::Origin3d { x: (r.x - at.0) as u32, y: (r.y - at.1) as u32, z: 0 }, aspect: wgpu::TextureAspect::All },
                wgpu::TexelCopyTextureInfo { texture: canvas, mip_level: 0, origin: wgpu::Origin3d { x: r.x as u32, y: r.y as u32, z: 0 }, aspect: wgpu::TextureAspect::All },
                wgpu::Extent3d { width: r.w as u32, height: r.h as u32, depth_or_array_layers: 1 },
            );
        }
        self.drawn = Some(encoder);
    }

    /// The last draw's encoder with the uploads it needs ahead of it, or a
    /// new one: what a present records its copy into.
    fn encoder(&mut self, label: &'static str) -> (Option<wgpu::CommandBuffer>, wgpu::CommandEncoder) {
        let uploads = self.uploads.take().map(|e| e.finish());
        let encoder = self.drawn.take().unwrap_or_else(|| self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) }));
        (uploads, encoder)
    }

    /// Submits a draw no present took with it. Anything written through
    /// the queue runs ahead of every command of the submit it joins, so
    /// whatever has to come after a draw (a clear of its canvas, the next
    /// render's staging) flushes first.
    fn flush(&mut self) {
        if let Some(encoder) = self.drawn.take() {
            let t0 = std::time::Instant::now();
            let buffers = self.uploads.take().map(|e| e.finish()).into_iter().chain([encoder.finish()]);
            let buffers: Vec<_> = buffers.collect();
            let t1 = std::time::Instant::now();
            self.queue.submit(buffers);
            stat(|s| {
                s.submits += 1;
                s.finish_us += (t1 - t0).as_micros();
                s.submit_us += t1.elapsed().as_micros();
            });
        }
    }
}

impl Gpu {
    /// A command buffer handing `image` to the compositor (`release`) from
    /// `layout`, or taking it back into `layout`: VK_QUEUE_FAMILY_FOREIGN_EXT
    /// in GENERAL is how an exported dmabuf is shared.
    fn ownership(&self, image: vk::Image, release: bool, layout: vk::ImageLayout) -> wgpu::CommandBuffer {
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("formalshell ownership") });
        let writes = vk::AccessFlags::TRANSFER_WRITE | vk::AccessFlags::COLOR_ATTACHMENT_WRITE;
        let barrier = vk::ImageMemoryBarrier::default()
            .image(image)
            .subresource_range(vk::ImageSubresourceRange { aspect_mask: vk::ImageAspectFlags::COLOR, base_mip_level: 0, level_count: 1, base_array_layer: 0, layer_count: 1 });
        let barrier = if release {
            barrier
                .src_access_mask(writes)
                .dst_access_mask(vk::AccessFlags::empty())
                .old_layout(layout)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(self.family)
                .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
        } else {
            barrier
                .src_access_mask(vk::AccessFlags::empty())
                .dst_access_mask(writes)
                .old_layout(vk::ImageLayout::GENERAL)
                .new_layout(layout)
                .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
                .dst_queue_family_index(self.family)
        };
        // SAFETY: the encoder is fresh and only recorded through hal here;
        // the image is a live export of this device's.
        unsafe {
            encoder.as_hal_mut::<wgpu::hal::api::Vulkan, _, _>(|e| {
                if let Some(e) = e {
                    let stages = vk::PipelineStageFlags::ALL_COMMANDS;
                    self.raw.cmd_pipeline_barrier(e.raw_handle(), stages, stages, vk::DependencyFlags::empty(), &[], &[], &[barrier]);
                }
            });
        }
        encoder.finish()
    }
}

/// A Pixmap from vello_cpu written into vello_hybrid's atlas: the same
/// premultiplied RGBA8 bytes under another crate version's type.
struct Pixels<'a> {
    pixmap: &'a Arc<Pixmap>,
    staging: &'a RefCell<Staging>,
}

impl vello_hybrid::AtlasWriter for Pixels<'_> {
    fn width(&self) -> u32 {
        u32::from(self.pixmap.width())
    }

    fn height(&self) -> u32 {
        u32::from(self.pixmap.height())
    }

    /// Staged, and copied by the uploads' encoder ([`Gpu::stage`]) rather
    /// than written by `queue.write_texture`, which runs ahead of every
    /// command buffer: an atlas grown in the same encoder copies its old
    /// layers over after, and would overwrite the upload.
    fn write_to_atlas_layer(&self, _: &wgpu::Device, _: &wgpu::Queue, _: &mut wgpu::CommandEncoder, _: &wgpu::Texture, layer: u32, offset: [u32; 2], _: u32, _: u32) {
        if LOST.load(Ordering::Relaxed) {
            return;
        }
        self.staging.borrow_mut().add(self.pixmap, layer, offset);
    }
}

/// The render node behind `dev`, a primary or a render node's device number.
struct Node {
    path: String,
    rdev: (u32, u32),
}

fn render_node(dev: libc::dev_t) -> Option<Node> {
    let (major, minor) = (libc::major(dev), libc::minor(dev));
    let drm = std::fs::read_dir(format!("/sys/dev/char/{major}:{minor}/device/drm")).ok()?;
    for entry in drm.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("renderD") {
            continue;
        }
        let numbers = std::fs::read_to_string(entry.path().join("dev")).ok()?;
        let (a, b) = numbers.trim().split_once(':')?;
        return Some(Node { path: format!("/dev/dri/{name}"), rdev: (a.parse().ok()?, b.parse().ok()?) });
    }
    None
}

/// The Vulkan adapter on `node`, off an instance holding only the driver
/// for it where that can be had. Left to itself the loader opens every
/// driver installed: on g815 (2026-10-30) that is lavapipe with its libLLVM
/// and NVIDIA's beside Intel's, 133 MB of RSS and 0.8s where Intel's alone
/// is 15 MB and 10ms (`vulkaninfo --summary`).
fn adapter(node: &Node) -> Result<wgpu::Adapter, String> {
    // The Vulkan loader's own driver selection (VK_DRIVER_FILES and its older
    // name VK_ICD_FILENAMES, VK_ADD_DRIVER_FILES, and the VK_LOADER_DRIVERS_*
    // filters): any one set is the caller choosing the drivers, which pinning
    // a single driver here would override.
    let picked = ["VK_DRIVER_FILES", "VK_ICD_FILENAMES", "VK_ADD_DRIVER_FILES", "VK_LOADER_DRIVERS_SELECT", "VK_LOADER_DRIVERS_DISABLE"]
        .iter()
        .find(|v| std::env::var_os(v).is_some());
    let mut found = Vec::new();
    if let Some(var) = picked {
        eprintln!("formalshell: render: {var} is set, so the loader picks the Vulkan drivers");
    } else {
        for lib in drivers(node) {
            // SAFETY: `lib` is a Vulkan driver's own library name.
            match unsafe { one_driver(lib) } {
                Ok(instance) => match on_node(&instance, node, &mut found) {
                    Some(adapter) => return Ok(adapter),
                    None => continue,
                },
                Err(e) => eprintln!("formalshell: render: {e}"),
            }
        }
        eprintln!("formalshell: render: no single Vulkan driver drives {}, loading them all", node.path);
    }
    found.clear();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends: wgpu::Backends::VULKAN, ..wgpu::InstanceDescriptor::new_without_display_handle() });
    on_node(&instance, node, &mut found).ok_or_else(|| {
        let found = if found.is_empty() { "none".to_string() } else { found.join(", ") };
        format!("no Vulkan device drives {} (found: {found})", node.path)
    })
}

fn on_node(instance: &wgpu::Instance, node: &Node, found: &mut Vec<String>) -> Option<wgpu::Adapter> {
    let adapters = futures_lite::future::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
    found.extend(adapters.iter().map(|a| a.get_info().name));
    adapters.into_iter().find(|a| a.get_info().device_type != wgpu::DeviceType::Cpu && unsafe { drm_node(a) } == Some(node.rdev))
}

/// A PCI GPU straight on a root bus, with no port between: the CPU's own
/// graphics (Intel's at 00:02.0). Telling it so needs no driver loaded,
/// and a driver once loaded keeps ~7 MB of the shell's RSS for good. A
/// GPU behind a port (any discrete one, AMD's APUs too) is left to the
/// Vulkan device's own type.
fn on_root_bus(node: &Node) -> bool {
    let (major, minor) = node.rdev;
    let Ok(device) = std::fs::canonicalize(format!("/sys/dev/char/{major}:{minor}/device")) else { return false };
    device.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("pci"))
}

/// The kernel driver bound to `node`'s device, read off sysfs with no
/// Vulkan driver loaded.
fn kernel_driver(node: &Node) -> Option<String> {
    let (major, minor) = node.rdev;
    let link = std::fs::read_link(format!("/sys/dev/char/{major}:{minor}/device/driver")).ok()?;
    link.file_name()?.to_str().map(str::to_owned)
}

/// The driver libraries that can drive `node`, by its kernel driver, in the
/// order to try them (hasvk covers the Intel generations anv dropped).
fn drivers(node: &Node) -> &'static [&'static str] {
    match kernel_driver(node).as_deref().unwrap_or("") {
        "i915" | "xe" => &["libvulkan_intel.so", "libvulkan_intel_hasvk.so"],
        "amdgpu" | "radeon" => &["libvulkan_radeon.so"],
        "nouveau" => &["libvulkan_nouveau.so"],
        "nvidia" => &["libGLX_nvidia.so.0"],
        "virtio_gpu" => &["libvulkan_virtio.so"],
        "msm" => &["libvulkan_freedreno.so"],
        "panfrost" | "panthor" => &["libvulkan_panfrost.so"],
        "v3d" => &["libvulkan_broadcom.so"],
        "asahi" => &["libvulkan_asahi.so"],
        _ => &[],
    }
}

/// An instance whose only driver is `lib`, handed to the loader through
/// VK_LUNARG_direct_driver_loading so it opens no other. Its extensions are
/// named rather than enumerated, since enumerating them opens every driver:
/// of the ones wgpu-hal asks for, the rest are for surfaces and displays,
/// which a headless device never makes. The library stays loaded.
///
/// # Safety
/// `lib` must name a Vulkan driver library exporting
/// `vk_icdGetInstanceProcAddr`.
unsafe fn one_driver(lib: &str) -> Result<wgpu::Instance, String> {
    let name = std::ffi::CString::new(lib).map_err(|e| e.to_string())?;
    // SAFETY: dlopen and dlsym on a NUL-terminated name; the symbol has the
    // ICD interface's vkGetInstanceProcAddr signature.
    let gipa: vk::PFN_vkGetInstanceProcAddrLUNARG = unsafe {
        let handle = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if handle.is_null() {
            return Err(format!("{lib} is not installed"));
        }
        let sym = libc::dlsym(handle, c"vk_icdGetInstanceProcAddr".as_ptr());
        if sym.is_null() {
            return Err(format!("{lib} exports no vk_icdGetInstanceProcAddr"));
        }
        std::mem::transmute::<*mut libc::c_void, vk::PFN_vkGetInstanceProcAddrLUNARG>(sym)
    };
    // SAFETY: the loader's own entry points, and an instance made with the
    // version, extensions and flags handed on to wgpu-hal with it.
    unsafe {
        let entry = ash::Entry::load().map_err(|e| format!("the Vulkan loader: {e}"))?;
        let version = entry.try_enumerate_instance_version().ok().flatten().unwrap_or(vk::API_VERSION_1_0);
        let ask = if version < vk::API_VERSION_1_1 { vk::API_VERSION_1_0 } else { vk::API_VERSION_1_3 };
        let app = vk::ApplicationInfo::default().application_name(c"formalshell").engine_name(c"wgpu-hal").engine_version(2).api_version(ask);
        let driver = [vk::DirectDriverLoadingInfoLUNARG::default().pfn_get_instance_proc_addr(gipa)];
        let mut list = vk::DirectDriverLoadingListLUNARG::default().mode(vk::DirectDriverLoadingModeLUNARG::EXCLUSIVE).drivers(&driver);
        let names = vec![ash::lunarg::direct_driver_loading::NAME, ash::khr::get_physical_device_properties2::NAME];
        let extensions: Vec<_> = names.iter().map(|n| n.as_ptr()).collect();
        let info = vk::InstanceCreateInfo::default().application_info(&app).enabled_extension_names(&extensions).push_next(&mut list);
        let raw = entry.create_instance(&info, None).map_err(|e| format!("a Vulkan instance on {lib} alone: {e}"))?;
        let hal = wgpu::hal::vulkan::Instance::from_raw(
            entry,
            raw,
            version,
            0,
            None,
            names,
            wgpu::InstanceFlags::empty(),
            wgpu::MemoryBudgetThresholds::default(),
            false,
            None,
        )
        .map_err(|e| format!("wgpu on {lib}: {e}"))?;
        Ok(wgpu::Instance::from_hal::<wgpu::hal::api::Vulkan>(hal))
    }
}

/// The render node a Vulkan adapter drives, off VK_EXT_physical_device_drm.
///
/// # Safety
/// `adapter` must be a live Vulkan adapter.
unsafe fn drm_node(adapter: &wgpu::Adapter) -> Option<(u32, u32)> {
    // SAFETY: the hal adapter is the caller's live adapter.
    unsafe {
        let hal = adapter.as_hal::<wgpu::hal::api::Vulkan>()?;
        let instance = hal.shared_instance().raw_instance();
        let physical = hal.raw_physical_device();
        let have = instance.enumerate_device_extension_properties(physical).ok()?;
        if !have.iter().any(|p| p.extension_name_as_c_str().is_ok_and(|e| e == ash::ext::physical_device_drm::NAME)) {
            return None;
        }
        let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
        let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
        instance.get_physical_device_properties2(physical, &mut props);
        (drm.has_render == vk::TRUE).then_some((drm.render_major as u32, drm.render_minor as u32))
    }
}

/// What the next fill draws with.
enum Brush {
    Plain,
    /// A picture with a texture of its own: drawn as texture rects under a
    /// clip of the filled shape, faded by an opacity layer.
    Own { key: usize, alpha: f32, quality: vello_cpu::peniko::ImageQuality },
}

/// One tile's scene, with pictures resolved to their GPU places.
pub struct Frame<'a> {
    gpu: &'a mut Gpu,
    paint: Brush,
    paint_at: Affine,
}

impl Frame<'_> {
    fn own(&mut self, shape: Option<&BezPath>, rect: Rect) {
        let Brush::Own { key, alpha, quality } = self.paint else { return };
        let Some(Uploaded { placed: Placed::Own(pieces), .. }) = self.gpu.images.get(&key) else { return };
        let pieces = pieces.clone();
        let paint_at = self.paint_at;
        let scene = &mut self.gpu.scene;
        if let Some(path) = shape {
            scene.push_clip_layer(path);
        } else {
            scene.push_clip_layer(&rect.to_path(0.1));
        }
        if alpha < 1.0 {
            scene.push_opacity_layer(alpha);
        }
        for p in pieces {
            let source = vello_common_hybrid::geometry::RectU16 { x0: 0, y0: 0, x1: p.size.0, y1: p.size.1 };
            let transform = paint_at * Affine::translate((f64::from(p.at.0), f64::from(p.at.1)));
            scene.draw_texture_rects(p.id, quality, [vello_hybrid::SampleRect { source_region: source, transform }]);
        }
        if alpha < 1.0 {
            scene.pop_layer();
        }
        scene.pop_layer();
    }
}

impl Raster for Frame<'_> {
    fn set_transform(&mut self, t: Affine) {
        self.gpu.scene.set_transform(t);
    }

    fn set_color(&mut self, c: AlphaColor<Srgb>) {
        self.paint = Brush::Plain;
        self.gpu.scene.set_paint(c);
    }

    fn set_gradient(&mut self, g: Gradient) {
        self.paint = Brush::Plain;
        self.gpu.scene.set_paint(g);
    }

    fn set_image(&mut self, pixmap: Arc<Pixmap>, sampler: ImageSampler) {
        let key = Arc::as_ptr(&pixmap) as usize;
        match self.gpu.place(&pixmap) {
            Some(Placed::Atlas(id)) => {
                // vello_hybrid takes no sampler alpha on a picture; a
                // multiply tint by premultiplied white at that alpha is the
                // same fade.
                let tint = (sampler.alpha < 1.0).then(|| Tint { color: AlphaColor::new([1.0, 1.0, 1.0, sampler.alpha]), mode: TintMode::Multiply });
                let image = Image { image: ImageSource::opaque_id(*id), sampler: sampler.with_alpha(1.0) };
                self.paint = Brush::Plain;
                self.gpu.scene.set_tint(tint);
                self.gpu.scene.set_paint(image);
            }
            Some(Placed::Own(_)) => {
                self.paint = Brush::Own { key, alpha: sampler.alpha, quality: sampler.quality };
                self.gpu.scene.set_tint(None);
            }
            None => {
                self.paint = Brush::Plain;
                self.gpu.scene.set_paint(AlphaColor::<Srgb>::TRANSPARENT);
            }
        }
    }

    fn set_paint_transform(&mut self, t: Affine) {
        self.paint_at = t;
        self.gpu.scene.set_paint_transform(t);
    }

    fn reset_paint_transform(&mut self) {
        self.paint_at = Affine::IDENTITY;
        self.gpu.scene.reset_paint_transform();
    }

    fn set_stroke(&mut self, s: Stroke) {
        self.gpu.scene.set_stroke(s);
    }

    fn set_fill_rule(&mut self, f: Fill) {
        self.gpu.scene.set_fill_rule(f);
    }

    fn fill_path(&mut self, p: &BezPath) {
        match self.paint {
            Brush::Plain => self.gpu.scene.fill_path(p),
            Brush::Own { .. } => self.own(Some(p), p.bounding_box()),
        }
    }

    fn fill_rect(&mut self, r: &Rect) {
        match self.paint {
            Brush::Plain => self.gpu.scene.fill_rect(r),
            Brush::Own { .. } => self.own(None, *r),
        }
    }

    fn stroke_path(&mut self, p: &BezPath) {
        self.gpu.scene.stroke_path(p);
    }

    fn fill_blurred_rounded_rect(&mut self, r: &Rect, radius: f32, std_dev: f32) {
        self.gpu.scene.fill_blurred_rounded_rect(r, radius, std_dev, false);
    }

    fn push_clip_layer(&mut self, p: &BezPath) {
        self.gpu.scene.push_clip_layer(p);
    }

    fn push_clip_path(&mut self, p: &BezPath) {
        self.gpu.scene.push_clip_path(p);
    }

    fn pop_clip(&mut self) {
        self.gpu.scene.pop_clip_path();
    }

    fn push_group(&mut self) {
        self.gpu.scene.push_layer(None, None, None, None, None);
    }

    fn push_blend_layer(&mut self, b: BlendMode) {
        self.gpu.scene.push_blend_layer(b);
    }

    fn push_blur_layer(&mut self, radius: f32) {
        self.gpu.scene.push_filter_layer(Filter::from_function(FilterFunction::Blur { radius }));
    }

    fn pop_layer(&mut self) {
        self.gpu.scene.pop_layer();
    }
}

/// A surface's canvas: everything drawn since it was made, which the
/// buffers are copied out of.
pub struct Canvas {
    texture: wgpu::Texture,
    size: (u32, u32),
    /// The opacity copy's bind group over this canvas, made on first use.
    fade: Option<wgpu::BindGroup>,
}

impl Canvas {
    /// None once the device is gone.
    pub fn new(w: u32, h: u32) -> Option<Self> {
        let (w, h) = (w.max(1), h.max(1));
        with(|g| {
            let texture = g.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("formalshell canvas"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            Self { texture, size: (w, h), fade: None }
        })
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// `parts`, canvas pixels inside `tile`, drawn by `paint` with the
    /// tile's top-left as its origin.
    pub fn draw(&mut self, tile: IRect, parts: &[IRect], paint: impl FnOnce(&mut Frame)) {
        let texture = &self.texture;
        with(|g| g.draw(texture, (tile.x, tile.y), parts, paint));
    }

    /// Every pixel back on the CPU, premultiplied RGBA rows.
    pub fn read(&self) -> Option<Vec<u8>> {
        with(|g| {
            let (uploads, mut encoder) = g.encoder("formalshell read");
            let out = copy_out(g, &mut encoder, &self.texture);
            g.queue.submit(uploads.into_iter().chain([encoder.finish()]));
            mapped(g, &out, self.size)
        })
        .flatten()
    }

    /// `device` back to transparent.
    pub fn clear(&mut self, device: IRect) {
        if device.is_empty() {
            return;
        }
        let texture = &self.texture;
        with(|g| {
            g.flush();
            let zero = vec![0u8; device.w as usize * device.h as usize * 4];
            g.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d { x: device.x as u32, y: device.y as u32, z: 0 }, aspect: wgpu::TextureAspect::All },
                &zero,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(device.w as u32 * 4), rows_per_image: None },
                wgpu::Extent3d { width: device.w as u32, height: device.h as u32, depth_or_array_layers: 1 },
            );
        });
    }
}

pub fn tiles(r: IRect) -> impl Iterator<Item = IRect> {
    (r.y..r.bottom()).step_by(TILE as usize).flat_map(move |y| {
        (r.x..r.right()).step_by(TILE as usize).map(move |x| IRect::new(x, y, TILE.min(r.right() - x), TILE.min(r.bottom() - y)))
    })
}

/// A dmabuf the compositor reads, and what it still lacks of the canvas.
pub struct Buffer {
    texture: wgpu::Texture,
    image: vk::Image,
    /// The dmabuf, for the write fence a present puts on it.
    fd: OwnedFd,
    wl_buffer: WlBuffer,
    /// Handed to the compositor (queue family FOREIGN, layout GENERAL),
    /// and the layout wgpu still believes it is in, to take it back into.
    held: Cell<Option<vk::ImageLayout>>,
    released: Rc<Cell<bool>>,
    pub stale: Vec<IRect>,
}

impl Buffer {
    pub fn bytes(&self) -> u64 {
        u64::from(self.texture.width()) * u64::from(self.texture.height()) * 4
    }

    /// The compositor has given it back since it was last attached.
    pub fn is_released(&self) -> bool {
        self.released.get()
    }

    /// None, and the GPU path given up, when the driver cannot make one.
    pub fn new(w: u32, h: u32) -> Option<Self> {
        let made = with(|g| {
            let made = g.export(w, h);
            if made.is_ok() {
                g.live.push((w, h));
            }
            made
        });
        made.and_then(|r| r.map_err(|e| fail(format!("exporting a {w}x{h} dmabuf: {e}"))).ok())
    }

    pub fn wl_buffer(&self) -> &WlBuffer {
        &self.wl_buffer
    }

    /// Attached: the compositor holds it until it says otherwise.
    pub fn attached(&self) {
        self.released.set(false);
    }

    /// `rects` (canvas pixels) copied from `canvas`, at `opacity` out of
    /// 256, handed over to the compositor (Vulkan's external ownership
    /// release), fenced so it never reads a half-drawn buffer. False, and the
    /// GPU path given up, when the GPU did not finish.
    pub fn fill(&self, canvas: &mut Canvas, rects: &[IRect], opacity: u16) -> bool {
        with(|g| {
            let (uploads, mut encoder) = g.encoder("formalshell present");
            let layout = if opacity >= 256 {
                for r in rects {
                    copy_rect(&mut encoder, &canvas.texture, &self.texture, *r);
                }
                vk::ImageLayout::TRANSFER_DST_OPTIMAL
            } else {
                let fade = g.fade.get_or_insert_with(|| Fade::new(&g.device));
                g.queue.write_buffer(&fade.uniform, 0, &(f32::from(opacity) / 256.0).to_le_bytes());
                let group = canvas.fade.get_or_insert_with(|| fade.group(&g.device, &[&canvas.texture]));
                let scratch = scratch(&mut g.scratch, &g.device, &g.live, self.texture.size());
                let view = scratch.create_view(&wgpu::TextureViewDescriptor::default());
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("formalshell fade"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&fade.pipeline);
                pass.set_bind_group(0, &*group, &[]);
                for r in rects {
                    pass.set_scissor_rect(r.x as u32, r.y as u32, r.w as u32, r.h as u32);
                    pass.draw(0..3, 0..1);
                }
                drop(pass);
                for r in rects {
                    copy_rect(&mut encoder, scratch, &self.texture, *r);
                }
                vk::ImageLayout::TRANSFER_DST_OPTIMAL
            };
            self.hand_over(g, uploads, encoder, layout)
        })
        .unwrap_or(false)
    }

    /// What the compositor will read, back on the CPU as RGBA rows, the
    /// buffer handed over again and fenced as [`Buffer::fill`] leaves it.
    /// None when the GPU did not give it back in time.
    pub fn read(&self) -> Option<Vec<u8>> {
        with(|g| {
            let (uploads, mut encoder) = g.encoder("formalshell read");
            let out = copy_out(g, &mut encoder, &self.texture);
            if !self.hand_over(g, uploads, encoder, vk::ImageLayout::TRANSFER_SRC_OPTIMAL) {
                return None;
            }
            mapped(g, &out, (self.texture.width(), self.texture.height()))
        })
        .flatten()
    }

    /// `to` over `from` at `a` (0 is `from` alone) into the whole buffer,
    /// handed over as [`Buffer::fill`] hands its copy over.
    pub fn blend(&self, from: &Picture, to: &Picture, a: f32) -> bool {
        with(|g| {
            let (uploads, mut encoder) = g.encoder("formalshell blend");
            let blend = g.blend.get_or_insert_with(|| Fade::with(&g.device, "formalshell blend", BLEND_WGSL, 2));
            g.queue.write_buffer(&blend.uniform, 0, &a.clamp(0.0, 1.0).to_le_bytes());
            let group = blend.group(&g.device, &[&from.texture, &to.texture]);
            let size = self.texture.size();
            let scratch = scratch(&mut g.scratch, &g.device, &g.live, size);
            let view = scratch.create_view(&wgpu::TextureViewDescriptor::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("formalshell blend"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&blend.pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.set_scissor_rect(0, 0, size.width, size.height);
            pass.draw(0..3, 0..1);
            drop(pass);
            copy_rect(&mut encoder, scratch, &self.texture, IRect::new(0, 0, size.width as i32, size.height as i32));
            self.hand_over(g, uploads, encoder, vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        })
        .unwrap_or(false)
    }

    /// Submits `encoder` with the image handed to the compositor after it,
    /// fenced: the submit signals the fence the dmabuf then carries, so the
    /// compositor waits on the GPU and the shell goes on. With no fence the
    /// shell waits on the GPU itself. wgpu cannot hand an image to another
    /// queue family, so the ownership transfers go in command buffers of
    /// their own, around the work: the acquire puts the image back in the
    /// layout wgpu last left it in, which is where its own tracking starts
    /// from. False once the device is lost, wherever that is learnt, so the
    /// buffer is never attached after it.
    fn hand_over(&self, g: &mut Gpu, uploads: Option<wgpu::CommandBuffer>, encoder: wgpu::CommandEncoder, layout: vk::ImageLayout) -> bool {
        let t0 = std::time::Instant::now();
        let acquire = self.held.take().map(|was| g.ownership(self.image, false, was));
        let release = g.ownership(self.image, true, layout);
        self.held.set(Some(layout));
        let buffers: Vec<_> = acquire.into_iter().chain(uploads).chain([encoder.finish(), release]).collect();
        let t1 = std::time::Instant::now();
        let index = g.queue.submit(buffers);
        stat(|s| {
            s.submits += 1;
            s.finish_us += (t1 - t0).as_micros();
            s.submit_us += t1.elapsed().as_micros();
        });
        if LOST.load(Ordering::Relaxed) {
            return false;
        }
        if let Some(fence) = &g.fence {
            match fence.signal(&g.queue).and_then(|()| fence.attach(&self.fd)) {
                Ok(()) => {
                    // Frees what finished; never blocks.
                    let _ = g.device.poll(wgpu::PollType::Poll);
                    return !LOST.load(Ordering::Relaxed);
                }
                Err(e) => {
                    eprintln!("formalshell: render: {e}; waiting on the GPU instead");
                    g.fence = None;
                    return self.wait(g, index);
                }
            }
        }
        self.wait(g, index)
    }

    fn wait(&self, g: &Gpu, index: wgpu::SubmissionIndex) -> bool {
        match g.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: Some(std::time::Duration::from_secs(1)) }) {
            Ok(_) => !LOST.load(Ordering::Relaxed),
            Err(e) => {
                fail(format!("waiting on the GPU: {e}"));
                false
            }
        }
    }
}

/// The widest and the tallest of `live`, the buffers' sizes.
fn needed(live: &[(u32, u32)]) -> (u32, u32) {
    live.iter().fold((0, 0), |(w, h), &(bw, bh)| (w.max(bw), h.max(bh)))
}

/// The render target the fade and blend passes draw into, at least `size`
/// and as wide and as tall as the `live` buffers need, so outputs of other
/// shapes share one rather than each making it again; a buffer's drop
/// gives back what no live one needs.
/// The dmabufs are pitch-linear, which NVIDIA's 3D engine faults on as a
/// colour target (Xid 69 on the draw, the device lost), so they are only
/// ever copied into.
fn scratch<'a>(slot: &'a mut Option<wgpu::Texture>, device: &wgpu::Device, live: &[(u32, u32)], size: wgpu::Extent3d) -> &'a wgpu::Texture {
    if slot.as_ref().is_some_and(|t| t.width() < size.width || t.height() < size.height) {
        *slot = None;
    }
    let (w, h) = needed(live);
    slot.get_or_insert_with(|| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("formalshell scratch"),
            size: wgpu::Extent3d { width: w.max(size.width), height: h.max(size.height), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    })
}

/// `r` of `from` copied to the same place on `to`.
fn copy_rect(encoder: &mut wgpu::CommandEncoder, from: &wgpu::Texture, to: &wgpu::Texture, r: IRect) {
    let origin = wgpu::Origin3d { x: r.x as u32, y: r.y as u32, z: 0 };
    encoder.copy_texture_to_texture(
        wgpu::TexelCopyTextureInfo { texture: from, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyTextureInfo { texture: to, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
        wgpu::Extent3d { width: r.w as u32, height: r.h as u32, depth_or_array_layers: 1 },
    );
}

/// `texture` copied into a buffer the CPU can map, its rows padded to
/// wgpu's copy alignment.
fn copy_out(g: &Gpu, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture) -> wgpu::Buffer {
    let (w, h) = (texture.width(), texture.height());
    let stride = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let out = g.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("formalshell read"),
        size: u64::from(stride) * u64::from(h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo { buffer: &out, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: None } },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    out
}

/// `out` once the last submission is done, the padding cut off its rows.
fn mapped(g: &Gpu, out: &wgpu::Buffer, (w, h): (u32, u32)) -> Option<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    out.slice(..).map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    g.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(std::time::Duration::from_secs(1)) }).ok()?;
    rx.try_recv().ok()?.ok()?;
    let stride = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) as usize;
    let rows = out.slice(..).get_mapped_range();
    let bytes = rows.chunks(stride).take(h as usize).flat_map(|row| &row[..w as usize * 4]).copied().collect();
    drop(rows);
    out.unmap();
    Some(bytes)
}

/// A whole-output picture in device memory, uploaded from the BGRA bytes
/// the wallpaper keeps: sampled through a BGRA texture, it reads as RGBA.
pub struct Picture {
    texture: wgpu::Texture,
}

impl Picture {
    pub fn bytes(&self) -> u64 {
        u64::from(self.texture.width()) * u64::from(self.texture.height()) * 4
    }

    /// None once the device is gone.
    pub fn bgra(w: u32, h: u32, bytes: &[u8]) -> Option<Self> {
        with(|g| {
            let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
            let texture = g.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("formalshell wallpaper"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            g.queue.write_texture(texture.as_image_copy(), bytes, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None }, size);
            Self { texture }
        })
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        let id = self.wl_buffer.id();
        let size = (self.texture.width(), self.texture.height());
        with(|g| {
            g.wl.released.remove(&id);
            if let Some(i) = g.live.iter().position(|&s| s == size) {
                g.live.swap_remove(i);
            }
            let (w, h) = needed(&g.live);
            if g.scratch.as_ref().is_some_and(|t| t.width() > w || t.height() > h) {
                g.scratch = None;
            }
        });
        self.wl_buffer.destroy();
    }
}

/// Every surface at rest: the fade and blend target goes, and every
/// picture nothing holds any more.
pub fn rest() {
    with(|g| {
        g.scratch = None;
        g.sweep();
    });
}

/// What the device holds for `debug dump`'s `render.memory`, null while
/// nothing draws on the GPU. Bytes are the pixels' own, four a pixel.
pub fn memory() -> serde_json::Value {
    let px = |w: u32, h: u32| u64::from(w) * u64::from(h) * 4;
    with(|g| {
        let atlas = g.renderer.atlas_texture();
        let layers = atlas.depth_or_array_layers();
        let atlas_bytes = px(atlas.width(), atlas.height()) * u64::from(layers);
        let (own, own_bytes) = g.images.values().filter(|u| matches!(u.placed, Placed::Own(..))).fold((0, 0), |(n, b), u| (n + 1, b + u.bytes as u64));
        let exports: u64 = g.live.iter().map(|&(w, h)| px(w, h)).sum();
        let tile = px(g.tile.width(), g.tile.height());
        let scratch = g.scratch.as_ref().map(|t| (t.width(), t.height()));
        serde_json::json!({
            "device": {"maxTexture2d": g.device.limits().max_texture_dimension_2d, "atlasLayers": layers, "atlasBytes": atlas_bytes},
            "tileBytes": tile,
            "scratch": scratch.map(|(w, h)| serde_json::json!([w, h])),
            "scratchBytes": scratch.map_or(0, |(w, h)| px(w, h)),
            "ownPictures": {"count": own, "bytes": own_bytes},
            "exports": {"count": g.live.len(), "bytes": exports},
        })
    })
    .unwrap_or(serde_json::Value::Null)
}

/// The first of `buffers` the compositor has given back, learnt afresh:
/// the one a present draws into.
pub fn released(buffers: &[Buffer]) -> Option<usize> {
    dispatch();
    buffers.iter().position(|b| b.released.get())
}

/// Learns which buffers the compositor gave back since the last present.
fn dispatch() {
    with(|g| {
        if let Err(e) = g.wl_queue.dispatch_pending(&mut g.wl) {
            eprintln!("formalshell: render: linux-dmabuf: {e}");
        }
        g.frame += 1;
    });
}

/// The copy a faded subsurface takes on its way into a buffer: every
/// channel of the premultiplied canvas times one factor.
struct Fade {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
}

const FADE_WGSL: &str = r"
@group(0) @binding(0) var canvas: texture_2d<f32>;
@group(0) @binding(1) var<uniform> k: vec4<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(canvas, vec2<i32>(at.xy), 0) * k.x;
}
";

/// The wallpaper's crossfade: `to` over `from` by one factor, in the same
/// 8-bit pixels the CPU blends.
const BLEND_WGSL: &str = r"
@group(0) @binding(0) var under: texture_2d<f32>;
@group(0) @binding(1) var over: texture_2d<f32>;
@group(0) @binding(2) var<uniform> k: vec4<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(at.xy);
    return mix(textureLoad(under, p, 0), textureLoad(over, p, 0), k.x);
}
";

impl Fade {
    fn new(device: &wgpu::Device) -> Self {
        Self::with(device, "formalshell fade", FADE_WGSL, 1)
    }

    /// A full-screen pass over `textures` textures and one uniform after them.
    fn with(device: &wgpu::Device, label: &str, wgsl: &str, textures: u32) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(wgsl.into()) });
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            count: None,
        };
        let uniform = wgpu::BindGroupLayoutEntry {
            binding: textures,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        };
        let entries: Vec<_> = (0..textures).map(texture).chain([uniform]).collect();
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(label), entries: &entries });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some(label), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::Rgba8Unorm, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: 16, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        Self { pipeline, layout, uniform }
    }

    fn group(&self, device: &wgpu::Device, textures: &[&wgpu::Texture]) -> wgpu::BindGroup {
        let views: Vec<_> = textures.iter().map(|t| t.create_view(&wgpu::TextureViewDescriptor::default())).collect();
        let entries: Vec<_> = views
            .iter()
            .enumerate()
            .map(|(i, v)| wgpu::BindGroupEntry { binding: i as u32, resource: wgpu::BindingResource::TextureView(v) })
            .chain([wgpu::BindGroupEntry { binding: views.len() as u32, resource: self.uniform.as_entire_binding() }])
            .collect();
        device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &self.layout, entries: &entries })
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, Backend, IRect, Ordering, Pixmap};
    use crate::render::Raster;
    use smithay_client_toolkit::reexports::client::globals::{GlobalListContents, registry_queue_init};
    use smithay_client_toolkit::reexports::client::protocol::wl_registry;
    use smithay_client_toolkit::reexports::client::{Connection, Dispatch, QueueHandle};
    use std::time::{Duration, Instant};
    use vello_cpu::kurbo::Rect;
    use vello_cpu::peniko::ImageSampler;

    /// Run where lavapipe is installed: `just check gpu` on the rig.
    #[test]
    #[ignore = "needs the Vulkan loader and lavapipe"]
    fn one_driver_holds_that_driver_alone() {
        // SAFETY: lavapipe's own library.
        let instance = unsafe { super::one_driver("libvulkan_lvp.so") }.unwrap();
        let adapters = futures_lite::future::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        let names: Vec<_> = adapters.iter().map(|a| a.get_info().name).collect();
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(names[0].starts_with("llvmpipe"), "{names:?}");
        // The same adapter the loader's own instance gives: wgpu-hal reads
        // features and properties through VK_KHR_get_physical_device_properties2
        // only when the instance names it.
        let all = wgpu::Instance::new(wgpu::InstanceDescriptor { backends: wgpu::Backends::VULKAN, ..wgpu::InstanceDescriptor::new_without_display_handle() });
        let full = futures_lite::future::block_on(all.enumerate_adapters(wgpu::Backends::VULKAN)).into_iter().find(|a| a.get_info().name.starts_with("llvmpipe")).unwrap();
        assert_eq!(adapters[0].features(), full.features());
        assert_eq!(format!("{:?}", adapters[0].limits()), format!("{:?}", full.limits()));
        assert_eq!(format!("{:?}", adapters[0].get_info()), format!("{:?}", full.get_info()));
        // SAFETY: a name no library carries.
        assert!(unsafe { super::one_driver("libvulkan_nothing.so") }.is_err());
    }

    /// The shell's loss state back to a device that never failed, for a
    /// test after one that lost its own.
    fn reset() {
        super::LOST.store(false, Ordering::Relaxed);
        *super::FAILED.lock().unwrap() = None;
    }

    /// A device lost under a running shell (NVIDIA's, opening the launcher
    /// on g815): vello_hybrid panics on a render on it, the shell's render
    /// skips it once the loss is known and gives the GPU up when the render
    /// is where it is learnt, and an atlas upload on it does not panic.
    #[test]
    #[ignore = "needs the Vulkan loader and lavapipe"]
    fn a_lost_device_is_never_rendered_on() {
        use futures_lite::future::block_on;
        use vello_hybrid::AtlasWriter;
        reset();
        // SAFETY: lavapipe's own library.
        let instance = unsafe { super::one_driver("libvulkan_lvp.so") }.unwrap();
        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).unwrap();
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
        super::report_failures(&device);
        let side = super::TILE as u32;
        let target = vello_hybrid::RenderTargetConfig { format: wgpu::TextureFormat::Rgba8Unorm, width: side, height: side };
        let (mut renderer, mut resources) = vello_hybrid::Renderer::new_with(&device, &target, vello_hybrid::RenderSettings::default());
        let texture = |usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d { width: side, height: side, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage,
                view_formats: &[],
            })
        };
        let tile = texture(wgpu::TextureUsages::RENDER_ATTACHMENT);
        let atlas = texture(wgpu::TextureUsages::COPY_DST);
        let view = tile.create_view(&wgpu::TextureViewDescriptor::default());
        let bindings = vello_hybrid::TextureBindings::new();
        let mut scene = vello_hybrid::Scene::new(side as u16, side as u16);
        scene.fill_rect(&Rect::new(0.0, 0.0, 64.0, 64.0));
        let draw = |renderer: &mut vello_hybrid::Renderer, resources: &mut vello_hybrid::Resources| {
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            let drew = super::render(renderer, &scene, resources, &device, &queue, &mut encoder, &view, &bindings);
            queue.submit([encoder.finish()]);
            drew
        };
        assert!(draw(&mut renderer, &mut resources));
        assert!(!super::LOST.load(Ordering::Relaxed));

        // Destroyed and not yet polled: lost, and nothing has learnt it.
        device.destroy();
        let pixmap = Arc::new(Pixmap::new(16, 16));
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let staging = std::cell::RefCell::new(super::Staging::default());
        super::Pixels { pixmap: &pixmap, staging: &staging }.write_to_atlas_layer(&device, &queue, &mut encoder, &atlas, 0, [0, 0], 16, 16);
        assert!(!super::LOST.load(Ordering::Relaxed));
        assert!(!draw(&mut renderer, &mut resources), "a render on a lost device went on");
        assert!(super::LOST.load(Ordering::Relaxed));
        assert!(super::FAILED.lock().unwrap().as_deref().is_some_and(|r| r.starts_with("vello_hybrid panicked in a render")));

        reset();
        let _ = device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(Duration::from_secs(5)) });
        assert!(super::LOST.load(Ordering::Relaxed), "the lost callback never ran");
        assert!(super::FAILED.lock().unwrap().as_deref().is_some_and(|r| r.starts_with("the GPU device was lost")));
        assert!(!draw(&mut renderer, &mut resources));

        // What the guard keeps the shell from.
        let size = vello_hybrid::RenderSize { width: side, height: side };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let unguarded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| renderer.render(&scene, &mut resources, &device, &queue, &mut encoder, &size, &view, &bindings)));
        assert!(unguarded.is_err(), "vello_hybrid rendered on a lost device without panicking");
    }

    #[test]
    fn gpu_lose_needs_the_rigs_opt_in() {
        assert!(std::env::var_os(super::LOSE_OPT_IN).is_none(), "run without {}", super::LOSE_OPT_IN);
        let refused = super::lose_at_next_upload().unwrap_err();
        assert!(refused.contains("FORMALSHELL_SMOKE_GPU_LOSE=1"), "{refused}");
        assert!(!super::LOSE.load(Ordering::Relaxed));
    }

    struct Globals;

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Globals {
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }

    /// The shell's own device, in the slot every surface draws through,
    /// lost in the middle of a paint with its pictures still to upload and
    /// the atlas over budget: nothing panics, the frame is never handed to
    /// the compositor, and every later call finds no GPU. Run inside a
    /// compositor offering linux-dmabuf v4 on a Vulkan device (the rig's
    /// headless labwc parent).
    #[test]
    #[ignore = "needs a Wayland compositor with linux-dmabuf v4 on a Vulkan device"]
    fn a_loss_mid_paint_hands_nothing_over() {
        reset();
        let conn = Connection::connect_to_env().expect("a compositor on WAYLAND_DISPLAY");
        let (globals, _queue) = registry_queue_init::<Globals>(&conn).expect("wl_registry");
        super::resolve(Backend::Gpu, crate::settings::RenderDevice::Compositor, &conn, &globals);
        let start = Instant::now();
        while !super::active() {
            assert!(start.elapsed() < Duration::from_secs(30), "no GPU: {:?}", super::status().reason);
            std::thread::sleep(Duration::from_millis(20));
        }
        let side = 2 * super::TILE as u32;
        let whole = IRect::new(0, 0, side as i32, side as i32);
        let mut canvas = super::Canvas::new(side, side).expect("a canvas");
        let buffer = super::Buffer::new(side, side).expect("a dmabuf");
        let picture = |n: u16, v: u8| {
            let mut p = Pixmap::new(n, n);
            p.data_as_u8_slice_mut().fill(v);
            Arc::new(p)
        };
        let paint = |f: &mut super::Frame, p: &Arc<Pixmap>| {
            f.set_image(p.clone(), ImageSampler::default());
            f.fill_rect(&Rect::new(0.0, 0.0, 96.0, 96.0));
        };
        let kept = picture(64, 0x80);
        for tile in super::tiles(whole) {
            canvas.draw(tile, &[tile], |f| paint(f, &kept));
        }
        assert!(buffer.fill(&mut canvas, &[whole], 256), "{:?}", super::status().reason);
        assert!(buffer.fill(&mut canvas, &[whole], 128), "{:?}", super::status().reason);

        // The scratch target follows the live buffers: as wide as one and
        // as tall as another, and back down when the tall one goes.
        let scratch = || super::GPU.with(|g| g.borrow().as_ref().and_then(|g| g.scratch.as_ref().map(|t| (t.width(), t.height()))));
        assert_eq!(scratch(), Some((side, side)));
        let tall = super::Buffer::new(side / 2, 2 * side).expect("a tall dmabuf");
        assert!(tall.fill(&mut canvas, &[IRect::new(0, 0, side as i32 / 2, side as i32)], 128));
        assert_eq!(scratch(), Some((side, 2 * side)));
        drop(tall);
        assert_eq!(scratch(), None);
        assert!(buffer.fill(&mut canvas, &[whole], 128));
        assert_eq!(scratch(), Some((side, side)));

        let (small, big) = (picture(64, 0x40), picture(super::BIG + 1, 0x20));
        for tile in super::tiles(whole) {
            canvas.draw(tile, &[tile], |f| {
                // The next small picture evicts first.
                f.gpu.atlas_bytes = f.gpu.atlas_bytes.max(super::ATLAS_BUDGET);
                f.gpu.device.destroy();
                let _ = f.gpu.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(Duration::from_secs(5)) });
                paint(f, &small);
                paint(f, &big);
            });
        }
        assert!(super::LOST.load(Ordering::Relaxed), "the lost callback never ran");
        assert!(!buffer.fill(&mut canvas, &[whole], 256), "a frame drawn on a lost device was handed over");
        assert!(!buffer.fill(&mut canvas, &[whole], 128), "a fade on a lost device was handed over");
        assert!(buffer.read().is_none());
        assert!(!super::active());
        assert!(super::GPU.with(|g| g.borrow().is_none()), "the lost device is still held");
        assert!(super::Canvas::new(side, side).is_none());
        assert!(super::Buffer::new(side, side).is_none());
        let status = super::status();
        assert_eq!(status.backend, "cpu");
        assert!(status.reason.is_some_and(|r| r.starts_with("the GPU device was lost")));
    }
}
