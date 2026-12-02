//! A long shot (docs/superpowers/specs/2026-12-02-capture.md §6): a wheel
//! inside the editor's held selection hands the selection to the app under
//! it. The overlay cuts its input there and stops drawing the freeze over
//! it, so the app scrolls live in the hole; the hole is photographed over
//! and over (grim on a region, `wayland/capture.rs` frames for a window),
//! and every frame that holds still after one that moved goes to
//! `fs_system::capture::stitch` on the pool. Finish hands the stitched
//! picture to the editor on a file; Cancel gives the selection back with
//! its annotations.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use calloop::channel::{self, Event as ChannelEvent, Sender};
use fs_system::capture::stitch::{self, Frame, Limit, Step, Stitcher};
use fs_types::{Rect, WindowId};
use serde_json::{Value, json};

use super::App;
use super::capture_host::{self as cap, runtime_dir};
use crate::scene::Bitmap;
use crate::services::capture::{Exit, Job, Run, or_code};
use crate::surfaces::capture::picker::EntryKind;
use crate::wayland::capture::Owner;

/// From one frame landing to asking for the next.
const POLL_MS: u64 = 90;
/// The overlay's hole on screen before the first frame is asked for.
const SETTLE_MS: u64 = 120;

#[derive(Clone, Debug)]
pub enum Source {
    /// grim on this global logical box.
    Region(Rect),
    Window(WindowId),
}

/// The stitcher and the last frame seen, which the next is compared to
/// for stillness. Lives on the pool's side of a lock; the UI reads only
/// the [`View`] each frame reports back.
struct Work {
    stitcher: Stitcher,
    last: Option<Vec<u8>>,
    /// `last` already went to the stitcher.
    joined: bool,
}

/// What the strip card draws and `screenshot status` reads.
#[derive(Clone, Default)]
pub struct View {
    /// The strip around its newest rows, made for the output's scale, and
    /// its logical size.
    pub preview: Option<(Bitmap, (f64, f64))>,
    pub frames: usize,
    pub rows: usize,
    pub width: usize,
    pub offset: i64,
    pub dropped: usize,
    pub fixed: (usize, usize),
    /// Why the last frame was dropped, or why no more are taken.
    pub reason: String,
    pub finishing: bool,
}

pub struct Long {
    token: u64,
    pub source: Source,
    /// The output the selection is on, whose overlay carries the hole.
    pub output: String,
    scale: f64,
    started: Instant,
    work: Arc<Mutex<Work>>,
    /// grim in flight, by its generation.
    grab: Option<u64>,
    /// A frame asked for or being matched.
    busy: bool,
    /// A window's session is up.
    asked: bool,
    /// A limit was reached: no more frames, Finish still takes the strip.
    pub stopped: bool,
    pub finishing: bool,
    pub view: View,
}

enum Landed {
    Frame { token: u64, step: Option<Step>, view: View },
    Finished { token: u64, picture: Option<(Bitmap, usize)> },
}

#[derive(Default)]
pub struct Scroll {
    pub long: Option<Long>,
    tx: Option<Sender<Landed>>,
    /// How the last long shot ended, for `status`.
    last: Option<Value>,
}

/// What a frame comes in as.
enum Input {
    Ppm(String),
    Rgba(usize, usize, Vec<u8>),
}

pub fn active(app: &App) -> bool {
    app.capture.scroll.long.is_some()
}

/// The hole the overlay on `output` leaves open: the selection, in global
/// logical pixels.
pub fn hole(app: &App, output: &str) -> Option<Rect> {
    app.capture.scroll.long.as_ref().filter(|l| l.output == output && !l.finishing)?;
    app.capture.picker.held.as_ref().map(|h| h.rect())
}

/// A wheel inside the held selection, or `screenshot scroll start`.
pub fn start(app: &mut App) -> Result<(), String> {
    if active(app) {
        return Err("long shot already running".into());
    }
    let p = &mut app.capture.picker;
    let (Some(held), Some(place), Some(ed)) = (p.held.as_ref(), p.place.as_ref(), p.editor.as_mut()) else {
        return Err("no selection held in the editor".into());
    };
    if held.entry.kind == EntryKind::Output {
        return Err("a long shot takes a region or a window".into());
    }
    ed.commit_text();
    ed.pop = crate::surfaces::capture::editor::Pop::None;
    let (kind, id, rect, output) = (held.entry.kind, held.entry.window_id.clone(), held.rect(), place.output.clone());
    let screen = app.screen_outputs().into_iter().find(|(_, s)| s.name == output);
    let scale = screen.as_ref().map_or(1.0, |(o, _)| app.store.display.scales.on(o));
    let bounds = screen.map_or(rect, |(_, s)| s.rect);
    let source = if kind == EntryKind::Window && app.capture_can(&id) {
        Source::Window(id)
    } else {
        let r = rect.intersect(&bounds).unwrap_or(rect);
        Source::Region(Rect::new(r.x.round(), r.y.round(), r.width.round(), r.height.round()))
    };
    let token = app.capture.generation();
    let work = Work { stitcher: Stitcher::new(), last: None, joined: false };
    app.capture.scroll.long = Some(Long {
        token,
        source,
        output,
        scale,
        started: Instant::now(),
        work: Arc::new(Mutex::new(work)),
        grab: None,
        busy: false,
        asked: false,
        stopped: false,
        finishing: false,
        view: View::default(),
    });
    app.tips.hide(None, Instant::now());
    app.picker_sync();
    app.capture_after(SETTLE_MS, move |app| grab(app, token));
    Ok(())
}

fn current(app: &mut App, token: u64) -> Option<&mut Long> {
    app.capture.scroll.long.as_mut().filter(|l| l.token == token)
}

/// The next frame, unless one is in flight or the shot is done taking them.
fn grab(app: &mut App, token: u64) {
    let Some(long) = current(app, token) else { return };
    if long.busy || long.stopped || long.finishing {
        return;
    }
    if long.started.elapsed().as_secs() >= stitch::MAX_SECONDS {
        long.stopped = true;
        long.view.reason = "time limit reached".into();
        app.picker_sync();
        return;
    }
    long.busy = true;
    match long.source.clone() {
        Source::Region(r) => {
            let g = app.capture.generation();
            if let Some(long) = current(app, token) {
                long.grab = Some(g);
            }
            let path = format!("{}/formalshell/long-shot.ppm", runtime_dir());
            let script = r#"mkdir -p "$(dirname "$FS_LONG_PATH")" && exec grim -t ppm -g "$FS_LONG_GEOM" "$FS_LONG_PATH""#;
            let geom = format!("{},{} {}x{}", r.x, r.y, r.width, r.height);
            cap::spawn(app, Run::sh(Job::ScrollGrab, g, script).env("FS_LONG_GEOM", geom).env("FS_LONG_PATH", path.clone()).tag(path));
        }
        Source::Window(id) => {
            if long.asked {
                app.capture_refresh(Owner::Shot, &id);
            } else {
                long.asked = true;
                app.capture_set(Owner::Shot, &[(id, (0, 0))], false, 1.0);
            }
        }
    }
}

/// grim's answer for a region's frame.
pub fn grabbed(app: &mut App, e: Exit) {
    let Some(long) = app.capture.scroll.long.as_mut().filter(|l| l.grab == Some(e.generation)) else { return };
    long.grab = None;
    let token = long.token;
    if !e.started || e.code != 0 {
        long.busy = false;
        long.stopped = true;
        long.view.reason = or_code(&e.stderr, format!("grim exited {}", e.code));
        app.picker_sync();
        return;
    }
    digest(app, token, Input::Ppm(e.tag));
}

/// A window's frame landed or its session ended: true when it was the long
/// shot's.
pub fn window_landed(app: &mut App) -> bool {
    let Some(long) = app.capture.scroll.long.as_ref() else { return false };
    let Source::Window(id) = &long.source else { return false };
    if !long.busy || long.finishing {
        return true;
    }
    let token = long.token;
    let Some(frame) = app.capture_image(Owner::Shot, id) else {
        if let Some(long) = current(app, token) {
            long.busy = false;
            long.stopped = true;
            long.view.reason = "the window gave no frame".into();
        }
        app.picker_sync();
        return true;
    };
    let pm = &frame.pixmap;
    let input = Input::Rgba(usize::from(pm.width()), usize::from(pm.height()), pm.data_as_u8_slice().to_vec());
    digest(app, token, input);
    true
}

fn channel(app: &mut App) -> Option<Sender<Landed>> {
    if app.capture.scroll.tx.is_none() {
        let (tx, rx) = channel::channel::<Landed>();
        let _ = app.handle.insert_source(rx, |event, _, app: &mut App| {
            if let ChannelEvent::Msg(l) = event {
                landed(app, l);
            }
        });
        app.capture.scroll.tx = Some(tx);
    }
    app.capture.scroll.tx.clone()
}

/// A frame matched against the strip on the pool.
fn digest(app: &mut App, token: u64, input: Input) {
    let Some(tx) = channel(app) else { return };
    let Some(long) = current(app, token) else { return };
    let (work, scale) = (long.work.clone(), long.scale);
    let space = &app.store.theme.theme.space;
    let (pw, max_h) = (space.picker_tile, space.popup_height_menu_split);
    app.runtime.pool().submit(move || {
        let frame = match input {
            Input::Ppm(path) => {
                let data = std::fs::read(&path).ok();
                let _ = std::fs::remove_file(&path);
                data.as_deref().and_then(stitch::parse_ppm)
            }
            Input::Rgba(w, h, px) => Some((w, h, px)),
        };
        let Ok(mut work) = work.lock() else { return };
        let step = frame.and_then(|(w, h, px)| take(&mut work, w, h, px));
        let view = view(&work.stitcher, step, scale, pw, max_h);
        let _ = tx.send(Landed::Frame { token, step, view });
    });
}

/// The frame against the last one: one that moved is kept to compare the
/// next with, and the first that holds still after it is joined.
fn take(work: &mut Work, w: usize, h: usize, px: Vec<u8>) -> Option<Step> {
    let still = work.last.as_ref().is_some_and(|last| last.len() == px.len() && same(last, &px));
    if !still {
        work.last = Some(px);
        work.joined = false;
        return None;
    }
    if work.joined {
        return None;
    }
    work.joined = true;
    let px = work.last.as_ref()?;
    Some(work.stitcher.push(&Frame { width: w, height: h, pixels: px }))
}

/// Two frames the same within a channel's step on average: a caret
/// blinking does not move a page.
fn same(a: &[u8], b: &[u8]) -> bool {
    let sum: u64 = a.iter().zip(b).map(|(x, y)| u64::from(x.abs_diff(*y))).sum();
    sum <= a.len() as u64 / 4
}

fn view(st: &Stitcher, step: Option<Step>, scale: f64, pw: f64, max_h: f64) -> View {
    let mut v = View {
        preview: None,
        frames: st.frames(),
        rows: st.height(),
        width: st.width(),
        offset: st.last_offset(),
        dropped: st.dropped(),
        fixed: st.fixed_rows(),
        reason: String::new(),
        finishing: false,
    };
    match step {
        Some(Step::Dropped(d)) => v.reason = d.reason().into(),
        Some(Step::Full(l)) => v.reason = l.reason().into(),
        _ => {}
    }
    if matches!(step, Some(Step::First | Step::Joined { .. } | Step::Full(Limit::Rows))) && st.width() > 0 {
        let pw_px = (pw * scale).round().max(1.0) as usize;
        let max_px = (max_h * scale).round().max(1.0) as usize;
        let h_px = (st.height() * pw_px).div_ceil(st.width()).clamp(1, max_px);
        let rows = h_px * st.width() / pw_px;
        let (y, n) = st.view();
        let y0 = (y + n).saturating_sub(rows);
        let px = st.preview(y0, rows, pw_px, h_px);
        if let (Ok(w), Ok(h)) = (u16::try_from(pw_px), u16::try_from(h_px)) {
            v.preview = Some((Bitmap::from_rgba(w, h, px).at(scale), (pw, h_px as f64 / scale)));
        }
    }
    v
}

fn landed(app: &mut App, l: Landed) {
    match l {
        Landed::Frame { token, step, view } => {
            let Some(long) = current(app, token) else { return };
            long.busy = false;
            let preview = view.preview.clone().or_else(|| long.view.preview.take());
            let reason = match step {
                Some(Step::Dropped(_) | Step::Full(_)) => view.reason.clone(),
                Some(_) => String::new(),
                None => std::mem::take(&mut long.view.reason),
            };
            if matches!(step, Some(Step::Full(_))) {
                long.stopped = true;
            }
            long.view = View { preview, reason, finishing: long.finishing, ..view };
            let changed = step.is_some();
            if changed {
                app.picker_sync();
            }
            app.capture_after(POLL_MS, move |app| grab(app, token));
        }
        Landed::Finished { token, picture } => finished(app, token, picture),
    }
}

/// Finish: no more frames, the strip given up on the pool.
pub fn finish(app: &mut App) -> Result<(), String> {
    let Some(long) = app.capture.scroll.long.as_mut().filter(|l| !l.finishing) else { return Err("no long shot running".into()) };
    long.finishing = true;
    long.view.finishing = true;
    let (token, work, grab, window) = (long.token, long.work.clone(), long.grab.take(), matches!(long.source, Source::Window(_)));
    app.capture.stop(grab);
    if window {
        app.capture_clear(Owner::Shot);
    }
    let Some(tx) = channel(app) else { return Err("no channel".into()) };
    app.picker_sync();
    app.runtime.pool().submit(move || {
        let picture = work.lock().ok().and_then(|mut w| {
            let st = std::mem::take(&mut w.stitcher);
            w.last = None;
            let origin = st.origin();
            if st.frames() == 0 {
                return None;
            }
            let (pw, ph, px) = st.into_pixels();
            Some((Bitmap::from_rgba(u16::try_from(pw).ok()?, u16::try_from(ph).ok()?, px), origin))
        });
        let _ = tx.send(Landed::Finished { token, picture });
    });
    Ok(())
}

/// The strip landed: the editor on it as on a file, the selection's
/// annotations carried over to where the first frame sits in it.
fn finished(app: &mut App, token: u64, picture: Option<(Bitmap, usize)>) {
    if app.capture.scroll.long.as_ref().is_none_or(|l| l.token != token) {
        return;
    }
    let Some((bitmap, origin)) = picture else {
        let _ = cancel_as(app, "no frame was taken");
        return;
    };
    let long = app.capture.scroll.long.take();
    let p = &app.capture.picker;
    let crop = p.place.as_ref().zip(p.held.as_ref()).map(|(place, h)| place.pixels(h.rect()));
    let shapes = p.editor.as_ref().zip(crop).map(|(ed, (x0, y0, ..))| {
        let mut shapes = ed.doc.shapes.clone();
        for s in &mut shapes {
            s.translate(-f64::from(x0), origin as f64 - f64::from(y0));
        }
        shapes
    });
    let output = long.as_ref().map(|l| l.output.clone()).unwrap_or_default();
    let window = long.as_ref().is_some_and(|l| matches!(l.source, Source::Window(_)));
    app.capture.scroll.last = long.map(|l| summary(&l, "finished", (u32::from(bitmap.pixmap.width()), u32::from(bitmap.pixmap.height()))));
    cap::picker_done(app);
    crate::wayland::capture_edit::shot_open(app, bitmap, output, window);
    if let Some(shapes) = shapes {
        crate::wayland::capture_edit::adopt(app, shapes);
    }
}

/// Cancel: the selection and its annotations back as they were.
pub fn cancel(app: &mut App) -> Result<(), String> {
    cancel_as(app, "cancelled")
}

fn cancel_as(app: &mut App, why: &str) -> Result<(), String> {
    let Some(long) = drop_long(app) else { return Err("no long shot running".into()) };
    let mut last = summary(&long, "cancelled", (0, 0));
    last["reason"] = json!(why);
    app.capture.scroll.last = Some(last);
    app.picker_sync();
    Ok(())
}

/// The long shot gone with whatever it held: the overlay coming down for
/// any other reason.
pub fn abandon(app: &mut App) {
    if let Some(long) = drop_long(app) {
        app.capture.scroll.last = Some(summary(&long, "abandoned", (0, 0)));
    }
}

fn drop_long(app: &mut App) -> Option<Long> {
    let mut long = app.capture.scroll.long.take()?;
    app.capture.stop(long.grab.take());
    if matches!(long.source, Source::Window(_)) {
        app.capture_clear(Owner::Shot);
    }
    Some(long)
}

fn summary(l: &Long, state: &str, size: (u32, u32)) -> Value {
    let mut v = report(l, state);
    v["active"] = json!(false);
    v["picture"] = json!({"width": size.0, "height": size.1});
    v
}

fn report(l: &Long, state: &str) -> Value {
    let v = &l.view;
    json!({
        "active": true,
        "state": state,
        "source": match l.source { Source::Region(_) => "region", Source::Window(_) => "window" },
        "output": l.output,
        "frames": v.frames,
        "rows": v.rows,
        "width": v.width,
        "offset": v.offset,
        "dropped": v.dropped,
        "header": v.fixed.0,
        "footer": v.fixed.1,
        "reason": v.reason,
        "seconds": l.started.elapsed().as_secs_f64(),
        "preview": v.preview.as_ref().map(|(_, (w, h))| json!({"width": w, "height": h})),
    })
}

/// `screenshot status`'s `scroll`.
pub fn status(app: &App) -> Value {
    match &app.capture.scroll.long {
        Some(l) => report(l, if l.finishing { "finishing" } else if l.stopped { "stopped" } else { "capturing" }),
        None => app.capture.scroll.last.clone().unwrap_or_else(|| json!({"active": false, "state": "idle"})),
    }
}

/// `screenshot scroll(action)`.
pub fn act(app: &mut App, action: &str) -> Result<(), String> {
    match action {
        "start" => start(app),
        "finish" => finish(app),
        "cancel" => cancel(app),
        _ => Err(format!("unknown action \"{action}\" (start|finish|cancel)")),
    }
}
