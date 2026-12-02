//! The capture family: the screenshot and capture IPC, the recorder and the
//! capture overlay. Every child runs on the service thread
//! (`services::capture`); its pid and its answer come back here as events,
//! and this is where every decision about them is made, on the UI thread
//! next to the overlay surfaces it drives (`wayland::region`).
//!
//! A screenshot runs open, select, finish: [`open`] freezes every output
//! and maps the overlay, [`select`] takes what a click, a drag or Return
//! landed on (or holds it for the editor while Annotate is on), and
//! [`finish`] turns a rectangle into a file through the timer, the
//! recorder, a live grim or a crop of the freeze. Every path ends in
//! [`shot_saved`] or [`shot_failed`].

pub mod record;

use std::collections::HashMap;

use fs_system::capture as model;
use fs_theme::palette::ColorRole;
use fs_types::{Rect, WindowId};
use serde_json::{Value, json};

use crate::services::capture::{self as svc, Act, Event, Exit, Job, Prefs, Run, or_code};
use crate::services::notifications::{Local, LocalAction, Op};
use crate::services::state::{self, Field};
use crate::settings;
use crate::surfaces::capture::picker::{Cands, Entry, EntryKind, Menu, Picker, Scope, TIMERS, AUDIO, rect_json};
use crate::surfaces::thumb::Kind;
use crate::wayland::App;
use crate::wayland::thumb::Request;

/// What a grab reads off its selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrabMode {
    Text,
    Color,
}

impl GrabMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Color => "color",
        }
    }
}

#[derive(Default)]
pub struct Shot {
    pub busy: bool,
    pub pending_path: String,
    pub last_path: String,
    pub last_error: String,
    pub last_cancelled: bool,
    pub grab: Option<u64>,
    pub watch: u64,
    /// The output the shot in flight was taken on, which its thumbnail
    /// floats over.
    output: String,
    /// `annotate()` turned Annotate on for this run alone.
    forced_annotate: bool,
    /// The editor's Save or Copy over `screenshot.save` and
    /// `screenshot.clipboard`, for the shot in flight.
    out: Option<(bool, bool)>,
    /// The window a window shot asks a frame of, when it can.
    target: Option<WindowId>,
    /// The frame asked for and what comes instead if it does not.
    window: Option<WindowShot>,
    /// Which path the last window shot took: `frame` or `crop`.
    pub last_window: &'static str,
    /// The shot in flight goes up as a pin once saved: over the
    /// selection's global box, or centred.
    pub pin: Option<Option<Rect>>,
}

/// A window shot waiting on its frame.
struct WindowShot {
    id: WindowId,
    token: u64,
    fallback: Fallback,
}

/// What a window shot takes when no frame of the window comes.
enum Fallback {
    /// The cut out of the freeze.
    Crop(svc::Crop),
    /// grim on the live screen (the timer, a Pointer flipped).
    Live(Rect),
    /// Annotate on: the editor over the held selection on the freeze.
    Hold(Entry),
}

/// How long a window shot waits for its frame before falling back.
const FRAME_WAIT_MS: u64 = 400;

#[derive(Default)]
pub struct Grab {
    pub busy: bool,
    /// The grab in flight's, none between grabs.
    pub mode: Option<GrabMode>,
    pub last_hex: String,
    pub last_text: String,
    pub last_error: String,
    pub last_cancelled: bool,
    pub slurp: Option<u64>,
    /// grim photographing a `textAt` geometry.
    pub grim: Option<u64>,
    /// The recognition in flight, then the copy of what it read.
    pub ocr: Option<u64>,
    pub copy: Option<u64>,
    pub pick: Option<u64>,
    pub watch: u64,
}

#[derive(Default)]
pub struct Capture {
    next: u64,
    /// Every running child's pid, by the generation it was started under.
    pids: HashMap<u64, u32>,
    /// Generations whose answer nobody waits for any more.
    dropped: Vec<u64>,
    pub shot: Shot,
    pub grab: Grab,
    pub rec: record::Rec,
    pub picker: Picker,
    pub scroll: crate::wayland::capture_scroll::Scroll,
}

impl Capture {
    pub fn generation(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Ends the child started under `generation`, if it still runs, and
    /// forgets its answer.
    pub fn stop(&mut self, generation: Option<u64>) {
        let Some(g) = generation else { return };
        match self.pids.remove(&g) {
            Some(pid) => svc::terminate(pid),
            None => self.dropped.push(g),
        }
    }

    pub fn pid(&self, generation: Option<u64>) -> Option<u32> {
        generation.and_then(|g| self.pids.get(&g).copied())
    }
}

fn notify(app: &mut App, summary: &str, body: &str) {
    notify_with(app, summary, body, Vec::new(), "");
}

/// The same with `(key, label, act)` actions and a picture on disk.
fn notify_with(app: &mut App, summary: &str, body: &str, actions: Vec<(&'static str, &'static str, Act)>, image: &str) {
    let actions = actions.into_iter().map(|(key, label, act)| LocalAction { key: key.into(), label: label.into(), run: Local::Capture(act) }).collect();
    let url = if image.is_empty() { String::new() } else { format!("file://{image}") };
    let urgency = fs_info::notifications::Urgency::Normal;
    app.apply(Op::NotifyRunning { summary: summary.into(), body: body.into(), urgency, actions, image: url });
    let id = app.store.notifications.newest_local();
    if !image.is_empty() {
        let path = image.to_owned();
        app.runtime.service(move |ctx| svc::picture(ctx, id, path));
    }
}

/// Runs the actions picked on this family's notifications since the last
/// pass, in the order they were picked.
pub fn flush(app: &mut App) {
    for act in std::mem::take(&mut app.store.notifications.capture_picked) {
        match act {
            Act::Play(path) => {
                let _ = record::play(app, &path);
            }
            Act::Gif(path) => {
                let _ = record::gif(app, &path);
            }
        }
    }
}

pub fn spawn(app: &App, run: Run) {
    app.runtime.service(move |ctx| svc::start(ctx, run));
}

pub fn runtime_dir() -> String {
    crate::paths::runtime().to_string_lossy().into_owned()
}

pub fn now() -> chrono::NaiveDateTime {
    chrono::Local::now().naive_local()
}

fn hex(app: &App, role: ColorRole, alpha: &str) -> String {
    format!("{}{alpha}", app.store.theme.theme.colors.get(role).to_hex())
}

fn border_weight(app: &App) -> String {
    fs_js::num_str(app.store.theme.theme.border_width)
}

/// slurp's chrome, resolved at call time so it follows matugen.
fn slurp_run(app: &App, job: Job, generation: u64, border_role: ColorRole, script: &str) -> Run {
    Run::sh(job, generation, script)
        .env("FS_SLURP_BG", hex(app, ColorRole::Background, "99"))
        .env("FS_SLURP_BORDER", hex(app, border_role, "FF"))
        .env("FS_SLURP_SEL", "#00000000")
        .env("FS_SLURP_WEIGHT", border_weight(app))
}

const SLURP_REGION: &str =
    r#"exec slurp -d -w "$FS_SLURP_WEIGHT" -b "$FS_SLURP_BG" -c "$FS_SLURP_BORDER" -s "$FS_SLURP_SEL" 0</dev/null"#;

pub fn cands(app: &App) -> Cands {
    Cands::new(&app.capture_screens(), &app.store.compositor.snapshot)
}

fn geometry(r: Rect) -> String {
    format!("{},{} {}x{}", r.x.round(), r.y.round(), r.width.round(), r.height.round())
}

// screenshot

/// Where a shot lands: the screenshot directory, or with
/// `screenshot.save` off the runtime directory.
fn shot_path(app: &App) -> String {
    let dir = if settings::SCREENSHOT_SAVE.get(&app.store.config) { settings::screenshot_dir(&app.store.config) } else { format!("{}/formalshell", runtime_dir()) };
    format!("{dir}/screenshot-{}.png", model::timestamp(&now()))
}

/// The toggles the overlay remembers, or the defaults with the recorder's
/// own audio setting.
fn prefs(app: &App) -> Prefs {
    app.store.state.data.capture.clone().unwrap_or_else(|| Prefs { audio: settings::RECORDING_AUDIO.get(&app.store.config).to_owned(), ..Prefs::default() })
}

/// [`prefs`], for the editor on a file opened before any overlay ran.
pub fn saved_prefs(app: &App) -> Prefs {
    prefs(app)
}

pub fn persist_prefs(app: &App) {
    persist(app);
}

fn persist(app: &App) {
    let mut p = app.capture.picker.prefs.clone();
    if app.capture.shot.forced_annotate {
        p.annotate = prefs(app).annotate;
    }
    state::set(vec![Field::Capture(Some(p))]);
}

fn shot_watchdog(app: &mut App) {
    let secs = settings::SCREENSHOT_TIMEOUT_SECONDS.get(&app.store.config);
    app.capture.shot.watch += 1;
    let token = app.capture.shot.watch;
    app.capture_after((secs * 1000.0) as u64, move |app| {
        if app.capture.shot.watch == token {
            let _ = cancel(app, &format!("no selection after {}s", secs.round()));
        }
    });
}

fn begin(app: &mut App) -> Result<String, String> {
    if app.capture.shot.busy || app.capture.picker.countdown.is_some() {
        return Err("capture already in flight".into());
    }
    // A thumbnail still up would be in the new picture.
    app.thumb_drop();
    let path = shot_path(app);
    let s = &mut app.capture.shot;
    s.busy = true;
    s.pending_path = path.clone();
    s.last_cancelled = false;
    s.last_error.clear();
    Ok(path)
}

/// The overlay over a freeze of every output, `annotate` turning Annotate
/// on for this run alone.
pub fn open(app: &mut App, scope: Scope, annotate: bool) -> Result<String, String> {
    let path = begin(app)?;
    app.capture.shot.forced_annotate = annotate;
    let mut prefs = prefs(app);
    prefs.annotate |= annotate;
    let recording = app.capture.rec.active();
    let c = cands(app);
    let p = &mut app.capture.picker;
    p.prefs = prefs;
    p.record = recording;
    p.frames.clear();
    p.set_scope(&c, scope);
    crate::services::compositor::send(crate::services::compositor::Command::RefreshWindows);
    freeze(app);
    if app.capture.shot.busy {
        shot_watchdog(app);
    }
    Ok(path)
}

/// The focused output at once, no overlay.
pub fn full(app: &mut App) -> Result<String, String> {
    let path = begin(app)?;
    let c = cands(app);
    let Some(r) = c.focused_output_rect().and_then(|o| o.rect) else {
        app.capture.shot.busy = false;
        return Err("no focused output".into());
    };
    app.capture.shot.output = c.focused_output_rect().map(|o| o.label.clone()).unwrap_or_default();
    let pointer = prefs(app).pointer;
    live(app, r, pointer);
    Ok(path)
}

/// grim on the live screen: what the timer, a full shot and a Pointer
/// flipped since the freeze take.
fn live(app: &mut App, r: Rect, pointer: bool) {
    app.capture.shot.watch += 1;
    let mut script = format!(r#"mkdir -p "$(dirname "$FS_SHOT_PATH")" && grim {}-g "$FS_SHOT_GEOM" "$FS_SHOT_PATH""#, if pointer { "-c " } else { "" });
    if settings::SCREENSHOT_CLIPBOARD.get(&app.store.config) {
        script.push_str(&format!(" && {{ {SNAPSHOT}; }} && wl-copy --type image/png < \"$FS_SHOT_PATH\""));
    }
    let g = app.capture.generation();
    app.capture.shot.grab = Some(g);
    let run = Run::sh(Job::ShotGrab, g, &script)
        .env("FS_SHOT_PATH", app.capture.shot.pending_path.clone())
        .env("FS_SHOT_GEOM", geometry(r))
        .env("FS_CLIP_SAVE", clip_save());
    spawn(app, run);
}

/// A click, a drag or Return landed on `entry`: held for the editor while
/// Annotate is on, taken otherwise.
pub fn select(app: &mut App, entry: Entry) {
    let p = &mut app.capture.picker;
    let Some(r) = entry.rect.filter(|_| p.open) else {
        app.picker_sync();
        return;
    };
    if entry.kind == EntryKind::Drag && !p.drags() {
        app.picker_sync();
        return;
    }
    if app.capture.shot.window.is_some() {
        return;
    }
    if p.scope == Scope::Text {
        return read_selection(app, r);
    }
    if p.prefs.annotate && p.held.is_none() {
        if let Some(id) = frame_target(app, &entry) {
            app.capture.shot.output = cands(app).output_name_for(r);
            app.capture.shot.watch += 1;
            return window_frame(app, id, Fallback::Hold(entry));
        }
        let p = &mut app.capture.picker;
        p.hold(entry);
        shot_watchdog(app);
        crate::wayland::capture_edit::place_open(app);
        app.picker_sync();
        return;
    }
    let target = frame_target(app, &entry);
    finish(app, r, entry.kind, target);
}

/// The window a window shot can ask a frame of: a window entry, Pointer
/// off (a frame carries no cursor).
fn frame_target(app: &App, entry: &Entry) -> Option<WindowId> {
    let ok = entry.kind == EntryKind::Window && !entry.window_id.as_str().is_empty() && !app.capture.picker.prefs.pointer;
    ok.then(|| entry.window_id.clone())
}

/// Return and the done button: the held selection, or what the pointer
/// or the cursor is on.
pub fn take(app: &mut App) -> Result<(), String> {
    if app.capture.picker.editor.is_some() {
        return crate::wayland::capture_edit::tool(app, "done");
    }
    let c = cands(app);
    let p = &app.capture.picker;
    if let Some(h) = &p.held {
        let (r, kind, target) = (h.rect(), h.entry.kind, frame_target(app, &h.entry));
        finish(app, r, kind, target);
        return Ok(());
    }
    let entry = p.current(&c).or_else(|| (p.scope == Scope::Screen).then(|| c.focused_output_rect().cloned()).flatten());
    let Some(entry) = entry else { return Err("nothing selected".into()) };
    if entry.rect.is_none() {
        return Err(format!("no geometry for \"{}\"", entry.label));
    }
    select(app, entry);
    Ok(())
}

/// A rectangle taken: through the countdown first with a timer, to the
/// recorder with Record on, live when the freeze no longer matches the
/// Pointer toggle, and otherwise cut out of the freeze.
fn finish(app: &mut App, r: Rect, kind: EntryKind, target: Option<WindowId>) {
    app.capture.shot.watch += 1;
    let c = cands(app);
    let output = c.output_name_for(r);
    app.capture.shot.output = output.clone();
    app.capture.shot.target = target;
    let p = &app.capture.picker;
    let (timer, record, live_now) = (p.prefs.timer, p.record, p.prefs.pointer != p.frozen_pointer);
    if timer > 0 {
        picker_done(app);
        app.capture.picker.countdown = Some((timer, r, output));
        app.picker_sync();
        let g = app.capture.picker.generation;
        app.capture_after(1000, move |app| tick(app, g, kind));
        return;
    }
    if record || live_now {
        picker_done(app);
        let g = app.capture.picker.generation;
        app.capture_after(120, move |app| {
            if app.capture.picker.generation == g {
                then(app, r, output, kind);
            }
        });
        return;
    }
    let crop = crop_of(app, r, &c);
    picker_done(app);
    if let Some(id) = app.capture.shot.target.take() {
        return window_frame(app, id, crop.map_or(Fallback::Live(r), Fallback::Crop));
    }
    match crop {
        Some(crop) => run_crop(app, crop),
        None => {
            // No freeze to cut from: photograph the live screen once the
            // compositor has dropped the overlay.
            let g = app.capture.picker.generation;
            let pointer = app.capture.picker.prefs.pointer;
            app.capture_after(120, move |app| {
                if app.capture.shot.busy && app.capture.shot.grab.is_none() && app.capture.picker.generation == g {
                    live(app, r, pointer);
                }
            });
        }
    }
}

fn tick(app: &mut App, generation: u64, kind: EntryKind) {
    if app.capture.picker.generation != generation {
        return;
    }
    let Some((secs, r, output)) = app.capture.picker.countdown.clone() else { return };
    if secs > 1 {
        app.capture.picker.countdown = Some((secs - 1, r, output));
        app.picker_sync();
        app.capture_after(1000, move |app| tick(app, generation, kind));
        return;
    }
    app.capture.picker.countdown = None;
    app.picker_sync();
    // The chip's surface has to be gone from the screen before grim reads it.
    app.capture_after(150, move |app| {
        if app.capture.picker.generation == generation {
            then(app, r, output, kind);
        }
    });
}

/// A live capture once the overlay is off the screen: the recorder, or grim.
fn then(app: &mut App, r: Rect, output: String, kind: EntryKind) {
    if app.capture.picker.record {
        on_picked_record(app, r, output, kind);
        return;
    }
    if app.capture.shot.busy && app.capture.shot.grab.is_none() {
        if let Some(id) = app.capture.shot.target.take() {
            return window_frame(app, id, Fallback::Live(r));
        }
        let pointer = app.capture.picker.prefs.pointer;
        live(app, r, pointer);
    }
}

/// The selection cut out of its output's freeze at the freeze's native
/// pixels, so the file holds exactly what the overlay showed. A selection
/// over two outputs keeps the part on the one it mostly covers. None with
/// no freeze to cut from.
fn crop_of(app: &App, r: Rect, c: &Cands) -> Option<svc::Crop> {
    let picked = c
        .outputs
        .iter()
        .filter_map(|o| Some((o.label.clone(), o.rect?, o.rect?.intersect(&r)?)))
        .max_by(|a, b| (a.2.width * a.2.height).total_cmp(&(b.2.width * b.2.height)));
    let (name, out, sel) = picked?;
    let frame = app.capture.picker.frames.get(&name).cloned().flatten()?;
    let (fw, fh) = (frame.pixmap.width() as f64, frame.pixmap.height() as f64);
    let (sx, sy) = (fw / out.width, fh / out.height);
    let x0 = ((sel.x - out.x) * sx).round().clamp(0.0, fw) as u32;
    let y0 = ((sel.y - out.y) * sy).round().clamp(0.0, fh) as u32;
    let x1 = ((sel.x + sel.width - out.x) * sx).round().clamp(0.0, fw) as u32;
    let y1 = ((sel.y + sel.height - out.y) * sy).round().clamp(0.0, fh) as u32;
    let src = format!("{}/formalshell-capture-{name}.png", runtime_dir());
    let dest = app.capture.shot.pending_path.clone();
    Some(svc::Crop { src, dest, x0, y0, x1, y1 })
}

fn run_crop(app: &mut App, crop: svc::Crop) {
    let g = app.capture.generation();
    app.capture.shot.grab = Some(g);
    app.runtime.service(move |ctx| svc::crop(ctx, g, crop));
}

// window frames

/// A window shot asks for one frame of the window itself, so a covered or
/// partly off-screen window comes out whole; `fallback` runs when the
/// compositor cannot give one or none comes within [`FRAME_WAIT_MS`].
fn window_frame(app: &mut App, id: WindowId, fallback: Fallback) {
    if !app.capture_can(&id) {
        return window_fell_back(app, fallback);
    }
    app.capture.shot.watch += 1;
    let token = app.capture.shot.watch;
    app.capture.shot.window = Some(WindowShot { id: id.clone(), token, fallback });
    app.capture_set(crate::wayland::capture::Owner::Shot, &[(id, (0, 0))], false, 1.0);
    app.capture_after(FRAME_WAIT_MS, move |app| {
        if app.capture.shot.window.as_ref().is_some_and(|w| w.token == token) {
            window_frame_changed(app);
        }
    });
}

/// The window shot's frame landed, failed or ran out of time.
pub fn window_frame_changed(app: &mut App) {
    use crate::wayland::capture::Owner;
    let Some(w) = app.capture.shot.window.take() else { return };
    let frame = app.capture_image(Owner::Shot, &w.id).cloned();
    app.capture_clear(Owner::Shot);
    let Some(frame) = frame else { return window_fell_back(app, w.fallback) };
    app.capture.shot.last_window = "frame";
    if matches!(w.fallback, Fallback::Hold(_)) {
        picker_done(app);
        let output = app.capture.shot.output.clone();
        return crate::wayland::capture_edit::shot_open(app, frame, output, true);
    }
    let shadow = window_shadow(app);
    let (w, h) = frame.size();
    let crop = crate::surfaces::capture::marks::shadow_crop((0, 0, w, h), &shadow);
    let export = svc::Export { base: frame, crop, pieces: Vec::new(), dest: app.capture.shot.pending_path.clone(), shadow };
    let g = app.capture.generation();
    app.capture.shot.grab = Some(g);
    app.runtime.service(move |ctx| svc::export(ctx, g, export));
}

fn window_fell_back(app: &mut App, fallback: Fallback) {
    app.capture.shot.last_window = "crop";
    if !app.capture.shot.busy {
        return;
    }
    match fallback {
        Fallback::Crop(crop) => run_crop(app, crop),
        Fallback::Live(r) => {
            let pointer = app.capture.picker.prefs.pointer;
            live(app, r, pointer);
        }
        Fallback::Hold(entry) => {
            if !app.capture.picker.open {
                return;
            }
            app.capture.picker.hold(entry);
            shot_watchdog(app);
            crate::wayland::capture_edit::place_open(app);
            app.picker_sync();
        }
    }
}

/// The table's raised card cast at the shot's output scale, under a window
/// shot with `screenshot.windowShadow` on; empty with it off.
pub fn window_shadow(app: &App) -> Vec<crate::scene::Cast> {
    if !settings::SCREENSHOT_WINDOW_SHADOW.get(&app.store.config) {
        return Vec::new();
    }
    let scale = app.screen_outputs().into_iter().find(|(_, s)| s.name == app.capture.shot.output).map_or(1.0, |(o, _)| app.store.display.scales.on(&o));
    let style = app.store.theme.theme.box_style(fs_theme::style::Role::Card, Some("raised"));
    style
        .casts
        .iter()
        .map(|c| crate::scene::Cast { x: c.x * scale, y: c.y * scale, blur: c.blur * scale, spread: c.spread * scale, color: c.color })
        .collect()
}

/// The crop landed: copied when `screenshot.clipboard` asks, the copy
/// running as the grab so its exit finishes the shot.
fn cropped(app: &mut App, generation: u64, result: Result<String, String>) {
    if app.capture.shot.grab != Some(generation) {
        return;
    }
    app.capture.shot.grab = None;
    let path = match result {
        Ok(path) => path,
        Err(why) => return shot_failed(app, why),
    };
    if !output_step(app).1 {
        return shot_saved(app);
    }
    let g = app.capture.generation();
    app.capture.shot.grab = Some(g);
    let script = format!("{SNAPSHOT}; wl-copy --type image/png < \"$FS_SHOT_PATH\"");
    spawn(app, Run::sh(Job::ShotGrab, g, &script).env("FS_SHOT_PATH", path).env("FS_CLIP_SAVE", clip_save()));
}

/// Whether the shot in flight is saved and copied: the editor's Save or
/// Copy, or the settings.
fn output_step(app: &App) -> (bool, bool) {
    app.capture.shot.out.unwrap_or_else(|| (settings::SCREENSHOT_SAVE.get(&app.store.config), settings::SCREENSHOT_CLIPBOARD.get(&app.store.config)))
}

/// The editor's export of the held selection is in flight as `generation`,
/// landing through [`cropped`].
pub fn shot_exporting(app: &mut App, generation: u64, output: String, out: Option<(bool, bool)>) {
    let s = &mut app.capture.shot;
    s.grab = Some(generation);
    s.output = output;
    s.out = out;
}

/// The output step every shot ends in.
fn shot_saved(app: &mut App) {
    let (save, copy) = output_step(app);
    let s = &mut app.capture.shot;
    s.busy = false;
    s.out = None;
    s.last_error.clear();
    s.last_path = std::mem::take(&mut s.pending_path);
    let path = s.last_path.clone();
    if let Some(place) = s.pin.take() {
        let _ = app.pin_file(&path, place);
    }
    if settings::SCREENSHOT_THUMBNAIL.get(&app.store.config) {
        let output = std::mem::take(&mut app.capture.shot.output);
        app.thumb_request(Request { picture: path.clone(), path, kind: Kind::Shot, output, remove_picture: false, transient: !save, restore: copy });
        return;
    }
    let (summary, body) = match (save, copy) {
        (true, _) => ("SCREENSHOT SAVED", path.as_str()),
        (false, true) => ("SCREENSHOT COPIED", "on the clipboard"),
        (false, false) => ("SCREENSHOT TAKEN", path.as_str()),
    };
    let body = body.to_owned();
    notify_with(app, summary, &body, Vec::new(), &path);
}

fn shot_failed(app: &mut App, why: String) {
    let s = &mut app.capture.shot;
    s.busy = false;
    s.out = None;
    s.pin = None;
    s.pending_path.clear();
    s.last_error = why.clone();
    eprintln!("ScreenshotIpc: {why}");
    notify(app, "SCREENSHOT FAILED", &why);
}

fn shot_exit(app: &mut App, e: Exit) {
    if e.job != Job::ShotGrab || app.capture.shot.grab != Some(e.generation) {
        return;
    }
    app.capture.shot.grab = None;
    if e.started && e.code == 0 {
        return shot_saved(app);
    }
    shot_failed(app, or_code(&e.stderr, format!("capture exited {}", e.code)));
}

fn on_picked_record(app: &mut App, r: Rect, output: String, kind: EntryKind) {
    let s = &mut app.capture.shot;
    s.busy = false;
    s.pending_path.clear();
    s.last_error.clear();
    let audio = app.capture.picker.prefs.audio.clone();
    let scope = match kind {
        EntryKind::Output => "screen",
        EntryKind::Window => "window",
        EntryKind::Drag => "region",
    };
    let Err(why) = record::start_at(app, &geometry(r), &output, scope, &audio, None) else { return };
    eprintln!("ScreenshotIpc: error: {why}");
    notify(app, "RECORDING FAILED", &format!("error: {why}"));
    app.capture.shot.last_error = why;
}

fn on_cancelled(app: &mut App) {
    app.capture.shot.watch += 1;
    let s = &mut app.capture.shot;
    if !s.busy {
        return;
    }
    s.busy = false;
    s.out = None;
    s.pin = None;
    s.pending_path.clear();
    s.last_cancelled = true;
    s.last_error.clear();
}

/// `cancel()`: the overlay, a countdown or a grim in flight.
pub fn cancel(app: &mut App, reason: &str) -> Result<(), String> {
    if app.capture_edit.file.is_some() && !crate::wayland::capture_edit::shot_editing(app) {
        crate::wayland::capture_edit::close_file(app);
        return Ok(());
    }
    crate::wayland::capture_edit::close_file(app);
    if app.capture.shot.window.take().is_some() {
        app.capture_clear(crate::wayland::capture::Owner::Shot);
    }
    if !app.capture.shot.busy && app.capture.picker.countdown.is_none() {
        return Err("no capture in flight".into());
    }
    let grab = app.capture.shot.grab.take();
    app.capture.stop(grab);
    app.capture.picker.countdown = None;
    picker_done(app);
    on_cancelled(app);
    notify(app, "SCREENSHOT CANCELLED", reason);
    Ok(())
}

// overlay lifecycle

fn freeze(app: &mut App) {
    let screens = app.capture_screens();
    let g = app.capture.generation();
    let pointer = app.capture.picker.prefs.pointer;
    let p = &mut app.capture.picker;
    p.generation = g;
    p.pending_freezes = screens.len();
    p.frozen_pointer = pointer;
    if screens.is_empty() {
        on_cancelled(app);
        return;
    }
    let dir = runtime_dir();
    for s in screens {
        let path = format!("{dir}/formalshell-capture-{}.png", s.name);
        let script = if pointer { r#"mkdir -p "$(dirname "$2")" && exec grim -c -o "$1" "$2""# } else { r#"mkdir -p "$(dirname "$2")" && exec grim -o "$1" "$2""# };
        let run = Run::new(Job::Freeze, g, ["sh", "-c", script, "sh", &s.name, &path].map(String::from).to_vec()).tag(s.name.clone());
        spawn(app, run);
    }
}

fn freeze_exit(app: &mut App, e: Exit) {
    if e.generation != app.capture.picker.generation || app.capture.picker.pending_freezes == 0 {
        return;
    }
    let path = format!("{}/formalshell-capture-{}.png", runtime_dir(), e.tag);
    if e.started && e.code == 0 {
        app.capture_decode(e.generation, e.tag, path);
        return;
    }
    let why = if !e.started { "grim failed to start".to_owned() } else { e.stderr.trim().to_owned() };
    freeze_done(app, &e.tag, None, &why);
}

/// One output's freeze settled, decoded or not.
pub fn freeze_done(app: &mut App, output: &str, frame: Option<crate::scene::Bitmap>, why: &str) {
    let p = &mut app.capture.picker;
    if frame.is_none() {
        p.last_freeze_error = format!("{output}: {}", if why.is_empty() { "grim produced nothing" } else { why });
    } else {
        p.frames.insert(output.to_owned(), frame);
    }
    p.pending_freezes = p.pending_freezes.saturating_sub(1);
    if p.pending_freezes > 0 {
        return;
    }
    if p.frames.is_empty() {
        eprintln!("RegionPicker: no output could be frozen: {why}");
        on_cancelled(app);
        return;
    }
    app.capture.picker.open = true;
    app.picker_sync();
}

/// Escape, a right click and the close button: the overlay down, nothing
/// taken, no toast.
pub fn overlay_close(app: &mut App, _reason: &str) -> Result<(), String> {
    let p = &app.capture.picker;
    if !p.open && p.pending_freezes == 0 {
        return Err("overlay not open".into());
    }
    picker_done(app);
    on_cancelled(app);
    Ok(())
}

/// Tears the overlay down, whatever comes next.
pub fn picker_done(app: &mut App) {
    crate::wayland::capture_scroll::abandon(app);
    let p = &mut app.capture.picker;
    p.open = false;
    p.pending_freezes = 0;
    p.frames.clear();
    p.reset();
    app.capture.picker.generation = app.capture.generation();
    app.picker_sync();
}

/// A key for the open overlay or editor, as the keyboard sends it or
/// headless.
pub fn key(app: &mut App, name: &str) -> Result<(), String> {
    if crate::wayland::capture_scroll::active(app) {
        return match name {
            "return" => crate::wayland::capture_scroll::finish(app),
            "escape" => crate::wayland::capture_scroll::cancel(app),
            _ => Err(format!("key {name} does nothing in a long shot")),
        };
    }
    if crate::wayland::capture_edit::open(app) {
        return crate::wayland::capture_edit::key(app, name);
    }
    if !app.capture.picker.open {
        return Err("overlay not open".into());
    }
    let c = cands(app);
    let p = &mut app.capture.picker;
    match name {
        "return" => return take(app),
        "escape" if p.menu != Menu::None => p.menu = Menu::None,
        "escape" => return overlay_close(app, "cancelled from the overlay"),
        "tab" | "shift-tab" | "left" | "right" | "up" | "down" if p.held.is_some() => {}
        "tab" => p.move_cursor(&c, 1),
        "shift-tab" => p.move_cursor(&c, -1),
        "left" | "right" | "up" | "down" => p.move_spatial(&c, name),
        "1" | "2" | "3" => return tool(app, Scope::ALL[name.parse::<usize>().unwrap_or(2) - 1].as_str()),
        "t" => return tool(app, Scope::Text.as_str()),
        "e" => return tool(app, "annotate"),
        "r" => return tool(app, "record"),
        _ => return Err(format!("unknown key {name}")),
    }
    app.picker_sync();
    Ok(())
}

/// A toolbar control by its name: the scopes, the toggles, a menu's rows
/// (`timer-<seconds>`, `audio-<mode>`), `done` and `close`, or the
/// editor's words while it is up.
pub fn tool(app: &mut App, name: &str) -> Result<(), String> {
    if crate::wayland::capture_scroll::active(app) {
        return match name {
            "finish" | "done" => crate::wayland::capture_scroll::finish(app),
            "cancel" | "close" => crate::wayland::capture_scroll::cancel(app),
            _ => Err(format!("unknown tool \"{name}\" in a long shot (finish|cancel)")),
        };
    }
    if crate::wayland::capture_edit::open(app) {
        return crate::wayland::capture_edit::tool(app, name);
    }
    if !app.capture.picker.open {
        return Err("overlay not open".into());
    }
    let c = cands(app);
    let p = &mut app.capture.picker;
    match name {
        "screen" | "selection" | "window" | "text" => {
            let scope = Scope::parse(name)?;
            p.set_scope(&c, scope);
            if scope == Scope::Text {
                p.record = false;
            }
        }
        "annotate" => {
            p.prefs.annotate = !p.prefs.annotate;
            p.menu = Menu::None;
            app.capture.shot.forced_annotate = false;
            persist(app);
        }
        "timer" => p.menu = if p.menu == Menu::Timer { Menu::None } else { Menu::Timer },
        "audio" => p.menu = if p.menu == Menu::Audio { Menu::None } else { Menu::Audio },
        "pointer" => {
            p.prefs.pointer = !p.prefs.pointer;
            p.menu = Menu::None;
            persist(app);
        }
        "record" if app.capture.rec.active() => {
            picker_done(app);
            on_cancelled(app);
            app.capture.shot.last_cancelled = false;
            return record::stop(app);
        }
        "record" => {
            p.record = !p.record;
            p.menu = Menu::None;
            if p.scope == Scope::Text {
                p.set_scope(&c, Scope::Selection);
            }
        }
        "done" => return take(app),
        "close" => return overlay_close(app, "cancelled from the toolbar"),
        _ => {
            if let Some(n) = name.strip_prefix("timer-").and_then(|n| n.parse::<u32>().ok()).filter(|n| TIMERS.contains(n)) {
                p.prefs.timer = n;
            } else if let Some(a) = name.strip_prefix("audio-").filter(|a| AUDIO.iter().any(|x| x.0 == *a)) {
                p.prefs.audio = a.to_owned();
            } else {
                return Err(format!("unknown tool \"{name}\""));
            }
            p.menu = Menu::None;
            persist(app);
        }
    }
    app.picker_sync();
    Ok(())
}

/// `status()`: the overlay with its toolbar's buttons in global
/// coordinates, the last result, and the output settings.
pub fn status(app: &App) -> Value {
    let c = cands(app);
    let mut overlay = app.capture.picker.status(&c, app.capture_screens().len());
    let (card, buttons) = app.picker_toolbar().unwrap_or_default();
    overlay["toolbar"] = if app.capture.picker.open { rect_json(&Rect::from(card)) } else { Value::Null };
    overlay["buttons"] = buttons.into_iter().map(|(k, r)| (k, rect_json(&Rect::from(r)))).collect::<serde_json::Map<_, _>>().into();
    let s = &app.capture.shot;
    let cfg = &app.store.config;
    json!({
        "capturing": s.busy,
        "recording": app.capture.rec.active(),
        "pendingPath": s.pending_path,
        "lastPath": s.last_path,
        "lastError": s.last_error,
        "lastCancelled": s.last_cancelled,
        "lastWindow": s.last_window,
        "output": {
            "save": settings::SCREENSHOT_SAVE.get(cfg),
            "clipboard": settings::SCREENSHOT_CLIPBOARD.get(cfg),
            "thumbnail": settings::SCREENSHOT_THUMBNAIL.get(cfg),
            "thumbnailSeconds": settings::SCREENSHOT_THUMBNAIL_SECONDS.get(cfg),
            "windowShadow": settings::SCREENSHOT_WINDOW_SHADOW.get(cfg),
            "directory": settings::screenshot_dir(cfg),
        },
        "overlay": overlay,
        "editor": crate::wayland::capture_edit::status(app),
        "scroll": crate::wayland::capture_scroll::status(app),
        "thumbnail": app.thumb_status(),
        "pins": app.pin_status(),
    })
}

// thumbnail

/// What the clipboard held before a shot's copy: its first offered type's
/// bytes, beside that type's name, skipped when empty or past 16 MiB.
const SNAPSHOT: &str = r#"mkdir -p "$(dirname "$FS_CLIP_SAVE")"; rm -f "$FS_CLIP_SAVE" "$FS_CLIP_SAVE.type"; t=$(timeout 2 wl-paste --list-types 2>/dev/null | head -n 1); if [ -n "$t" ] && timeout 2 wl-paste --no-newline --type "$t" > "$FS_CLIP_SAVE" 2>/dev/null && [ -s "$FS_CLIP_SAVE" ] && [ "$(wc -c < "$FS_CLIP_SAVE")" -le 16777216 ]; then printf '%s' "$t" > "$FS_CLIP_SAVE.type"; else rm -f "$FS_CLIP_SAVE"; fi"#;

fn clip_save() -> String {
    format!("{}/formalshell/clip-before", runtime_dir())
}

/// A path as a `file://` URI, every byte outside RFC 3986's unreserved
/// set and `/` percent-encoded.
pub fn file_uri(path: &str) -> String {
    let mut uri = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

/// A thumbnail's click: the shot in the editor, a recording in
/// `recording.player`.
pub fn thumb_open(app: &mut App, path: &str, kind: Kind) {
    if kind == Kind::Recording {
        let _ = record::play(app, path);
        return;
    }
    if let Err(why) = crate::wayland::capture_edit::edit_file(app, path) {
        notify(app, "EDIT FAILED", &why);
    }
}

/// A picture file onto the clipboard.
pub fn copy_png(app: &mut App, path: &str) {
    let g = app.capture.generation();
    spawn(app, Run::sh(Job::Quiet, g, r#"wl-copy --type image/png < "$FS_EDIT_PATH""#).env("FS_EDIT_PATH", path));
}

pub fn notify_failed(app: &mut App, summary: &str, why: &str) {
    notify(app, summary, why);
}

/// The file's directory in the file manager `xdg-open` picks.
pub fn thumb_folder(app: &mut App, path: &str) {
    let dir = std::path::Path::new(path).parent().map_or_else(|| "/".to_owned(), |d| d.to_string_lossy().into_owned());
    let g = app.capture.generation();
    spawn(app, Run::new(Job::Open, g, vec!["xdg-open".into(), dir]));
}

/// A shot's picture onto the clipboard again, a recording as its file.
pub fn thumb_copy(app: &mut App, path: &str, kind: Kind) {
    let g = app.capture.generation();
    let run = match kind {
        Kind::Shot => Run::sh(Job::Quiet, g, r#"wl-copy --type image/png < "$FS_THUMB_PATH""#).env("FS_THUMB_PATH", path),
        Kind::Recording => Run::sh(Job::Quiet, g, r#"printf '%s\r\n' "$FS_THUMB_URI" | wl-copy --type text/uri-list"#).env("FS_THUMB_URI", file_uri(path)),
    };
    spawn(app, run);
}

/// The file gone, and with `restore` what the clipboard held before the
/// shot put back.
pub fn thumb_delete(app: &mut App, path: &str, restore: bool) {
    let g = app.capture.generation();
    let mut script = String::from(r#"rm -f "$FS_THUMB_PATH""#);
    if restore {
        script.push_str(r#"; if [ -f "$FS_CLIP_SAVE.type" ]; then wl-copy --type "$(cat "$FS_CLIP_SAVE.type")" < "$FS_CLIP_SAVE"; else wl-copy --clear; fi; rm -f "$FS_CLIP_SAVE" "$FS_CLIP_SAVE.type""#);
    }
    spawn(app, Run::sh(Job::Quiet, g, &script).env("FS_THUMB_PATH", path).env("FS_CLIP_SAVE", clip_save()));
}

/// A file a thumbnail held only while it was up.
pub fn thumb_forget(app: &mut App, path: &str) {
    let g = app.capture.generation();
    spawn(app, Run::new(Job::Quiet, g, vec!["rm".into(), "-f".into(), path.into()]));
}

fn open_exit(app: &mut App, e: Exit) {
    if e.started && e.code == 0 {
        return;
    }
    let why = or_code(&e.stderr, format!("xdg-open exited {}", e.code));
    eprintln!("ScreenshotIpc: open failed: {why}");
    notify(app, "OPEN FAILED", &why);
}

// capture (text and colour)

fn grab_watchdog(app: &mut App) {
    let secs = settings::CAPTURE_TIMEOUT_SECONDS.get(&app.store.config);
    app.capture.grab.watch += 1;
    let token = app.capture.grab.watch;
    app.capture_after((secs * 1000.0) as u64, move |app| {
        if app.capture.grab.watch == token {
            let _ = grab_cancel(app, &format!("no selection after {}s", secs.round()));
        }
    });
}

/// `capture text` and `capture color`, or their `At` forms with a geometry.
/// Text with no geometry is the overlay in its text mode.
pub fn grab_start(app: &mut App, mode: GrabMode, geometry: &str) -> Result<(), String> {
    if mode == GrabMode::Text && geometry.is_empty() {
        return open(app, Scope::Text, false).map(|_| ());
    }
    grab_begin(app, mode)?;
    if !geometry.is_empty() {
        if mode == GrabMode::Color { run_pick(app, geometry) } else { run_ocr_grab(app, geometry) }
        return Ok(());
    }
    let script = r#"exec slurp -p -w "$FS_SLURP_WEIGHT" -b "$FS_SLURP_BG" -c "$FS_SLURP_BORDER""#;
    let g_ = app.capture.generation();
    app.capture.grab.slurp = Some(g_);
    spawn(app, slurp_run(app, Job::GrabSlurp, g_, ColorRole::Primary, script));
    grab_watchdog(app);
    Ok(())
}

fn grab_begin(app: &mut App, mode: GrabMode) -> Result<(), String> {
    let g = &mut app.capture.grab;
    if g.busy {
        return Err("capture already in flight".into());
    }
    g.busy = true;
    g.mode = Some(mode);
    g.last_cancelled = false;
    g.last_error.clear();
    Ok(())
}

/// The live screen under `geometry` photographed, then read.
fn run_ocr_grab(app: &mut App, geometry: &str) {
    let path = format!("{}/formalshell/ocr.png", runtime_dir());
    let g_ = app.capture.generation();
    app.capture.grab.grim = Some(g_);
    let script = r#"mkdir -p "$(dirname "$FS_OCR_PNG")" && exec grim -g "$FS_OCR_GEOM" "$FS_OCR_PNG""#;
    spawn(app, Run::sh(Job::OcrGrab, g_, script).env("FS_OCR_GEOM", geometry).env("FS_OCR_PNG", path.clone()).tag(path));
}

/// A recognition for the grab in flight, landing in [`grab_read`].
fn read_start(app: &mut App, source: svc::Source) {
    let g = app.capture.generation();
    app.capture.grab.ocr = Some(g);
    let lang = settings::OCR_LANGUAGE.get(&app.store.config).to_owned();
    app.runtime.service(move |ctx| svc::read(ctx, g, source, lang));
}

/// The overlay's text mode took `r`: its pixels cut from the freeze and
/// read, nothing saved.
fn read_selection(app: &mut App, r: Rect) {
    let c = cands(app);
    let crop = crop_of(app, r, &c);
    picker_done(app);
    let s = &mut app.capture.shot;
    s.watch += 1;
    s.busy = false;
    s.pending_path.clear();
    if let Err(why) = grab_begin(app, GrabMode::Text) {
        return notify(app, "CAPTURE FAILED", &why);
    }
    match crop {
        Some(crop) => read_start(app, svc::Source::Crop(crop)),
        None => grab_fail(app, "no freeze to read the selection from".into()),
    }
}

/// Copy text from the editor: its exported picture read, the same run as
/// a selection's.
pub fn run_ocr_file(app: &mut App, png: &str) {
    if grab_begin(app, GrabMode::Text).is_err() {
        crate::wayland::capture_edit::ocr_done(app);
        return;
    }
    read_start(app, svc::Source::File { path: png.to_owned(), remove: true });
}

/// The thumbnail's Copy text: its file read.
pub fn thumb_text(app: &mut App, path: &str) -> Result<(), String> {
    grab_begin(app, GrabMode::Text)?;
    read_start(app, svc::Source::File { path: path.to_owned(), remove: false });
    Ok(())
}

/// `text` onto the clipboard, the toast naming its first line once
/// wl-copy is done. `grab` ends the grab in flight with it.
pub fn copy_text(app: &mut App, text: String, grab: bool) {
    let g = app.capture.generation();
    if grab {
        app.capture.grab.copy = Some(g);
    }
    let run = Run::sh(Job::TextCopy, g, r#"printf '%s' "$FS_TEXT" | wl-copy --type text/plain"#).env("FS_TEXT", text.clone()).tag(text);
    spawn(app, run);
}

/// The toast's body: the first line and how many there are.
fn text_summary(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let first: String = lines.first().map_or("", |l| l).chars().take(80).collect();
    match lines.len() {
        0 | 1 => first,
        n => format!("{first} ({n} lines)"),
    }
}

/// A recognition the grab waited on landed.
fn grab_read(app: &mut App, generation: u64, result: Result<fs_system::capture::ocr::Page, String>) {
    if app.capture.grab.ocr != Some(generation) {
        return;
    }
    app.capture.grab.ocr = None;
    match result {
        Err(why) => {
            crate::wayland::capture_edit::ocr_done(app);
            grab_fail(app, why);
        }
        Ok(page) if page.is_empty() => {
            crate::wayland::capture_edit::ocr_done(app);
            let g = &mut app.capture.grab;
            g.busy = false;
            g.mode = None;
            g.last_text.clear();
            g.last_error.clear();
            notify(app, "NO TEXT FOUND", "the selection held no readable text");
        }
        Ok(page) => {
            let text = page.text();
            app.capture.grab.last_text = text.clone();
            copy_text(app, text, true);
        }
    }
}

fn run_pick(app: &mut App, geometry: &str) {
    let dir = format!("{}/formalshell", runtime_dir());
    let script = concat!(
        "mkdir -p \"$FS_TMP_DIR\" || exit 2\n",
        "grim -g \"$FS_PICK_GEOM\" -t ppm \"$FS_PICK_PPM\" || exit 2\n",
        "out=$(tail -c 3 \"$FS_PICK_PPM\" | od -An -tu1) || exit 2\n",
        "rm -f \"$FS_PICK_PPM\"\n",
        "printf '%s' \"$out\"\n",
    );
    let g_ = app.capture.generation();
    app.capture.grab.pick = Some(g_);
    let run = Run::sh(Job::Pick, g_, script)
        .env("FS_TMP_DIR", dir.clone())
        .env("FS_PICK_GEOM", geometry)
        .env("FS_PICK_PPM", format!("{dir}/pick.ppm"));
    spawn(app, run);
}

/// Whether the overlay is up in its text mode, which `capture` reports
/// and cancels as its own.
fn text_overlay(app: &App) -> bool {
    let p = &app.capture.picker;
    (p.open || p.pending_freezes > 0) && p.scope == Scope::Text
}

pub fn grab_cancel(app: &mut App, reason: &str) -> Result<(), String> {
    if !app.capture.grab.busy {
        if !text_overlay(app) {
            return Err("no capture in flight".into());
        }
        overlay_close(app, reason)?;
        let g = &mut app.capture.grab;
        g.last_error.clear();
        g.last_cancelled = true;
        return Ok(());
    }
    app.capture.grab.watch += 1;
    let g = &mut app.capture.grab;
    let (a, b, c) = (g.slurp.take(), g.grim.take(), g.pick.take());
    g.ocr = None;
    g.copy = None;
    for g_ in [a, b, c] {
        app.capture.stop(g_);
    }
    crate::wayland::capture_edit::ocr_done(app);
    let g = &mut app.capture.grab;
    g.busy = false;
    g.mode = None;
    g.last_error.clear();
    g.last_cancelled = true;
    notify(app, "CAPTURE CANCELLED", reason);
    Ok(())
}

fn grab_fail(app: &mut App, why: String) {
    let g = &mut app.capture.grab;
    g.busy = false;
    g.mode = None;
    eprintln!("CaptureIpc: {why}");
    g.last_error = why.clone();
    notify(app, "CAPTURE FAILED", &why);
}

pub fn grab_status(app: &App) -> Value {
    let g = &app.capture.grab;
    let overlay = text_overlay(app);
    json!({
        "capturing": g.busy || overlay,
        "mode": g.mode.map_or(if overlay { "text" } else { "" }, GrabMode::as_str),
        "lastHex": g.last_hex,
        "lastText": g.last_text,
        "lastError": g.last_error,
        "lastCancelled": g.last_cancelled,
    })
}

fn grab_exit(app: &mut App, e: Exit) {
    match e.job {
        Job::GrabSlurp => {
            if app.capture.grab.slurp != Some(e.generation) {
                return;
            }
            app.capture.grab.slurp = None;
            app.capture.grab.watch += 1;
            let geometry = model::parse_geometry(&e.stdout);
            if e.started && e.code == 0 && !geometry.is_empty() {
                run_pick(app, &geometry);
                return;
            }
            if e.started && e.code == 1 {
                let g = &mut app.capture.grab;
                g.busy = false;
                g.mode = None;
                g.last_cancelled = true;
                return;
            }
            let fallback = if e.code == 0 { "slurp reported no geometry".into() } else { format!("slurp exited {}", e.code) };
            grab_fail(app, or_code(&e.stderr, fallback));
        }
        Job::OcrGrab => {
            if app.capture.grab.grim != Some(e.generation) {
                return;
            }
            app.capture.grab.grim = None;
            if !e.started || e.code != 0 {
                return grab_fail(app, or_code(&e.stderr, format!("grim exited {}", e.code)));
            }
            read_start(app, svc::Source::File { path: e.tag, remove: true });
        }
        Job::TextCopy => {
            let grab = app.capture.grab.copy == Some(e.generation);
            if grab {
                app.capture.grab.copy = None;
                crate::wayland::capture_edit::ocr_done(app);
            }
            if !e.started || e.code != 0 {
                let why = or_code(&e.stderr, format!("wl-copy exited {}", e.code));
                return if grab { grab_fail(app, why) } else { notify(app, "COPY FAILED", &why) };
            }
            if grab {
                let g = &mut app.capture.grab;
                g.busy = false;
                g.mode = None;
                g.last_error.clear();
            }
            notify(app, "TEXT COPIED", &text_summary(&e.tag));
        }
        Job::Pick => {
            if app.capture.grab.pick != Some(e.generation) {
                return;
            }
            app.capture.grab.pick = None;
            let hex = if e.started && e.code == 0 { model::hex_from_ppm_bytes(&e.stdout) } else { String::new() };
            if hex.is_empty() {
                grab_fail(app, or_code(&e.stderr, format!("could not read the pixel (grim exited {})", e.code)));
                return;
            }
            let g = &mut app.capture.grab;
            g.busy = false;
            g.mode = None;
            g.last_hex = hex.clone();
            g.last_error.clear();
            let g_ = app.capture.generation();
            spawn(app, Run::sh(Job::Copy, g_, r#"printf '%s' "$FS_PICK_HEX" | wl-copy --type text/plain"#).env("FS_PICK_HEX", hex));
        }
        Job::Copy => {
            if !e.started || e.code != 0 {
                grab_fail(app, or_code(&e.stderr, format!("wl-copy exited {}", e.code)));
                return;
            }
            let hex = app.capture.grab.last_hex.clone();
            notify(app, "COLOR COPIED", &hex);
        }
        _ => {}
    }
}

// events

/// Everything the service thread reported since the last call.
pub fn events(app: &mut App) {
    let events = std::mem::take(&mut app.store.capture.events);
    for event in events {
        match event {
            Event::Spawned { generation, pid } => {
                if let Some(at) = app.capture.dropped.iter().position(|g| *g == generation) {
                    app.capture.dropped.swap_remove(at);
                    svc::terminate(pid);
                } else {
                    app.capture.pids.insert(generation, pid);
                    record::spawned(app, generation, pid);
                }
            }
            Event::Image { id, raw } => {
                if let Some(raw) = raw {
                    app.apply(Op::Picture(id, raw));
                }
            }
            Event::Cropped { generation, result } => {
                if !crate::wayland::capture_edit::exported(app, generation, &result) {
                    cropped(app, generation, result);
                }
            }
            Event::Picture { generation, frame } if app.pin_wants(generation) => app.pin_landed(generation, frame),
            Event::Picture { generation, frame } => crate::wayland::capture_edit::picture(app, generation, frame),
            Event::Thumb { generation, picture } => app.thumb_landed(generation, picture),
            Event::Read { generation, result } => {
                if !crate::wayland::capture_edit::layer_landed(app, generation, &result) {
                    grab_read(app, generation, result);
                }
            }
            Event::Frame { generation, output, frame } => {
                if generation == app.capture.picker.generation && app.capture.picker.pending_freezes > 0 {
                    let why = if frame.is_none() { "the frame could not be decoded" } else { "" };
                    freeze_done(app, &output, frame, why);
                }
            }
            Event::Exited(e) => {
                app.capture.pids.remove(&e.generation);
                if let Some(at) = app.capture.dropped.iter().position(|g| *g == e.generation) {
                    app.capture.dropped.swap_remove(at);
                }
                match e.job {
                    Job::ShotGrab => shot_exit(app, e),
                    Job::Freeze => freeze_exit(app, e),
                    Job::GrabSlurp | Job::OcrGrab | Job::TextCopy | Job::Pick | Job::Copy => grab_exit(app, e),
                    Job::Open => open_exit(app, e),
                    Job::ScrollGrab => crate::wayland::capture_scroll::grabbed(app, e),
                    Job::Quiet => {}
                    _ => record::exit(app, e),
                }
            }
        }
    }
}
