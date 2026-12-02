//! The screenshot editor's owner side, in both its places. Over a held
//! selection it rides the capture overlay's surfaces (`region`), taking a
//! press inside the selection unless it lands on one of the region's grips
//! or on bare picture under the select tool, which moves the region. On a
//! file it is a surface of its own. Done, Save and Copy draw the picture
//! with its annotations on the pool (`services::capture::export`) and hand
//! the file to the shot's output step, or write the file back.

use std::time::Instant;

use serde_json::{Value, json};
use smithay_client_toolkit::reexports::client::protocol::wl_surface::WlSurface;
use smithay_client_toolkit::reexports::protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape as Cursor;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use super::App;
use super::capture_host::{self as cap, runtime_dir};
use crate::services::capture::{self as svc, Export};
use crate::surface::{Backend, Surface};
use crate::surfaces::capture::editor::{Act, Editor, Reading};
use crate::surfaces::capture::file::{FileSheet, View};
use crate::surfaces::capture::marks::{self, Cache};
use crate::surfaces::capture::picker::{Place, rect_json};
use crate::surfaces::tooltip;
use crate::ui::field::Outcome;
use crate::ui::{Button, Ui};
use fs_types::{IRect, Rect};

const NAMESPACE: &str = "formalshell:capture-edit";
const TIP_OWNER: &str = "capture-edit";

/// What a press on the file's surface went down on.
#[derive(Clone)]
enum Press {
    Toolbar(String),
    Edit,
    Pan { x: f64, y: f64, from: (f64, f64) },
}

pub struct FileEdit {
    pub path: String,
    pub editor: Option<Editor>,
    pub view: View,
    pub generation: u64,
    surface: Option<Surface>,
    sheet: FileSheet,
    output: String,
    dirty: bool,
    press: Option<Press>,
    /// Space held: a left drag pans.
    space: bool,
    wheel: f64,
    /// A shot's picture rather than a file: Done, Save and Copy go
    /// through the shot's output step and Cancel cancels the shot.
    shot: bool,
    /// A window's picture, written on the window shadow's margin.
    window: bool,
}

impl FileEdit {
    fn new(path: String, generation: u64, output: String, shot: bool, window: bool) -> Self {
        Self { path, editor: None, view: View::default(), generation, surface: None, sheet: FileSheet::new(1, 1), output, dirty: true, press: None, space: false, wheel: 0.0, shot, window }
    }
}

/// What an export in flight that is not a shot's is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Out {
    Ocr,
    /// The file written back, copied when asked.
    Write { copy: bool },
    /// Only copied, the file left as it was.
    Copy,
    /// The file written back and pinned.
    Pin,
}

#[derive(Default)]
pub struct Edits {
    pub file: Option<FileEdit>,
    pending: Option<(u64, Out)>,
}

fn place_reach(place: &Place) -> f64 {
    6.0 / place.k
}

/// The editor opened over a held selection: its picture the frozen frame
/// of the output the selection sits on, at that output's pixels.
pub fn place_open(app: &mut App) {
    let c = cap::cands(app);
    let p = &mut app.capture.picker;
    let Some(r) = p.held.as_ref().map(|h| h.rect()) else { return };
    let name = c.output_name_for(r);
    let Some(out) = c.outputs.iter().find(|o| o.label == name).and_then(|o| o.rect) else { return };
    let Some(frame) = p.frames.get(&name).cloned().flatten() else { return };
    let k = out.width / f64::from(frame.pixmap.width());
    p.place = Some(Place { output: name, origin: (out.x, out.y), k });
    p.editor = Some(Editor::new(frame, 1.0 / k, &p.prefs));
    // An editor open is no forgotten overlay.
    app.capture.shot.watch += 1;
    layer_sync(app, false);
}

/// The text layer read again when the box of the picture it covers is not
/// the one it read: a fresh editor, or a held region resized.
pub fn layer_sync(app: &mut App, file: bool) {
    let crop = if file { None } else { place_crop(app) };
    let lang = crate::settings::OCR_LANGUAGE.get(&app.store.config).to_owned();
    let g = app.capture.generation();
    let ed = if file { app.capture_edit.file.as_mut().and_then(|f| f.editor.as_mut()) } else { app.capture.picker.editor.as_mut() };
    let Some(ed) = ed else { return };
    let (w, h) = (i32::from(ed.base.pixmap.width()), i32::from(ed.base.pixmap.height()));
    let crop = crop.map_or((0, 0, w, h), |(x0, y0, x1, y1)| (x0.clamp(0, w), y0.clamp(0, h), x1.clamp(0, w), y1.clamp(0, h)));
    if ed.text.state != Reading::Idle && ed.text.crop == crop {
        return;
    }
    ed.text.begin(g, crop);
    let bitmap = ed.base.clone();
    app.runtime.service(move |ctx| svc::read(ctx, g, svc::Source::Bitmap { bitmap, crop }, lang));
    redraw(app, file);
}

/// A recognition landed: true when it was an editor's text layer.
pub fn layer_landed(app: &mut App, generation: u64, result: &Result<fs_system::capture::ocr::Page, String>) -> bool {
    for file in [true, false] {
        let ed = if file { app.capture_edit.file.as_mut().and_then(|f| f.editor.as_mut()) } else { app.capture.picker.editor.as_mut() };
        if let Some(ed) = ed.filter(|ed| ed.text.generation == generation && ed.text.state == Reading::Running) {
            if let Err(why) = result {
                eprintln!("CaptureEdit: text layer: {why}");
            }
            ed.text.landed(result);
            redraw(app, file);
            return true;
        }
    }
    false
}

/// The pointer's shape over an editor: an I-beam over recognised text
/// while the Text tool is up.
fn reader_cursor(app: &mut App, over_text: bool) {
    let shape = if over_text { Cursor::Text } else { Cursor::Crosshair };
    let Some((serial, now)) = app.cursor else { return };
    if now == shape {
        return;
    }
    if let Some(device) = &app.cursor_device {
        device.set_shape(serial, shape);
    }
    app.cursor = Some((serial, shape));
}

/// Over the held selection's editor at global (gx, gy).
pub fn place_hover(app: &mut App, gx: f64, gy: f64) {
    let p = &app.capture.picker;
    let over = match (p.editor.as_ref(), p.place.as_ref(), p.held.as_ref()) {
        (Some(ed), Some(place), Some(held)) if ed.reader && held.rect().contains(gx, gy) => {
            let (px, py) = place.picture(gx, gy);
            ed.text.page.over_text(px, py)
        }
        _ => false,
    };
    reader_cursor(app, over);
}

/// A press over a held selection with the editor open, at global (gx, gy):
/// true when it is the editor's, false when it is the region's (a grip, or
/// bare picture under the select tool).
pub fn place_press(app: &mut App, gx: f64, gy: f64) -> bool {
    let theme = &app.store.theme.theme;
    let p = &mut app.capture.picker;
    let (Some(ed), Some(place), Some(held)) = (p.editor.as_mut(), p.place.as_ref(), p.held.as_ref()) else { return false };
    let r = crate::surfaces::capture::picker::region(held.rect());
    let grip = held.handles() && fs_system::capture::handle_at(&r, gx, gy, crate::surfaces::capture::picker::GRIP_REACH).is_some_and(|h| h != fs_system::capture::Handle::Inside);
    if grip && ed.doc.grip_at(place.picture(gx, gy).0, place.picture(gx, gy).1, place_reach(place)).is_none() {
        ed.commit_text();
        return false;
    }
    let (px, py) = place.picture(gx, gy);
    let inside = r.contains(gx, gy);
    if !inside {
        if ed.pop != crate::surfaces::capture::editor::Pop::None || ed.editing().is_some() {
            ed.pop = crate::surfaces::capture::editor::Pop::None;
            ed.commit_text();
        }
        return true;
    }
    ed.press(px, py, place_reach(place), theme)
}

pub fn place_motion(app: &mut App, gx: f64, gy: f64) {
    let shift = app.mods.shift;
    let p = &mut app.capture.picker;
    let (Some(ed), Some(place)) = (p.editor.as_mut(), p.place.as_ref()) else { return };
    let (px, py) = place.picture(gx, gy);
    ed.motion(px, py, shift);
}

pub fn place_release(app: &mut App) {
    if let Some(ed) = app.capture.picker.editor.as_mut() {
        ed.release();
    }
}

/// The name a key goes by in `screenshot key`: letters lowercased with
/// `ctrl+` and `shift+` ahead, and the named keys.
fn key_name(event: &KeyEvent, mods: crate::ui::field::Modifiers) -> Option<String> {
    let base = match event.keysym {
        Keysym::Escape => "escape".to_owned(),
        Keysym::Return | Keysym::KP_Enter => "return".to_owned(),
        Keysym::Delete | Keysym::KP_Delete => "delete".to_owned(),
        Keysym::BackSpace => "backspace".to_owned(),
        Keysym::space => "space".to_owned(),
        sym => {
            let c = sym.key_char().filter(|c| c.is_ascii_alphanumeric())?;
            let c = if mods.shift && c.is_ascii_digit() { return None } else { c.to_ascii_lowercase() };
            c.to_string()
        }
    };
    let shift = mods.shift && !matches!(event.keysym, Keysym::Escape | Keysym::Return | Keysym::KP_Enter);
    Some(format!("{}{}{base}", if mods.ctrl { "ctrl+" } else { "" }, if shift { "shift+" } else { "" }))
}

/// A key while an editor holds the keyboard. Keys typed into an open text
/// box are the box's; everything else goes by its name.
fn editor_key(app: &mut App, event: &KeyEvent, file: bool) -> bool {
    let mods = app.mods;
    let ed = if file { app.capture_edit.file.as_mut().and_then(|f| f.editor.as_mut()) } else { app.capture.picker.editor.as_mut() };
    let Some(ed) = ed else { return false };
    if ed.editing().is_some() && !matches!(event.keysym, Keysym::Escape | Keysym::Return | Keysym::KP_Enter) {
        match ed.text_key(crate::input::field_key(event.keysym), mods, event.utf8.as_deref()) {
            Outcome::Copy(t) | Outcome::Cut(t) => crate::services::clipboard::command(crate::services::clipboard::Cmd::SetText(t)),
            Outcome::Paste => crate::services::clipboard::command(crate::services::clipboard::Cmd::Paste),
            Outcome::Pass if mods.ctrl => {
                if let Some(name) = key_name(event, mods) {
                    let _ = key(app, &name);
                }
                return true;
            }
            _ => {}
        }
        redraw(app, file);
        return true;
    }
    if file && event.keysym == Keysym::space {
        if let Some(f) = app.capture_edit.file.as_mut() {
            f.space = true;
        }
        return true;
    }
    if let Some(name) = key_name(event, mods) {
        let _ = key(app, &name);
    }
    true
}

fn redraw(app: &mut App, file: bool) {
    if file {
        if let Some(f) = app.capture_edit.file.as_mut() {
            f.dirty = true;
        }
    } else {
        app.picker_sync();
    }
}

/// The overlay's keys while the editor is up over the selection.
pub fn place_key_event(app: &mut App, event: &KeyEvent) -> bool {
    editor_key(app, event, false)
}

pub fn place_paste(app: &mut App, text: &str) -> bool {
    let taken = app.capture.picker.editor.as_mut().is_some_and(|ed| ed.paste(text));
    if taken {
        app.picker_sync();
    }
    taken
}

/// A key by name for whichever editor is up, the file's first.
pub fn key(app: &mut App, name: &str) -> Result<(), String> {
    let theme = app.store.theme.theme.clone();
    let file = app.capture_edit.file.is_some();
    let act = match editor_mut(app) {
        Some(ed) => ed.key(name, &theme)?,
        None => return Err("editor not open".into()),
    };
    apply(app, act, file)
}

/// A toolbar word for whichever editor is up.
pub fn tool(app: &mut App, name: &str) -> Result<(), String> {
    let theme = app.store.theme.theme.clone();
    let file = app.capture_edit.file.is_some();
    let act = match editor_mut(app) {
        Some(ed) => ed.word(name, &theme)?,
        None => return Err("editor not open".into()),
    };
    apply(app, act, file)
}

fn editor_mut(app: &mut App) -> Option<&mut Editor> {
    match app.capture_edit.file.as_mut() {
        Some(f) => f.editor.as_mut(),
        None => app.capture.picker.editor.as_mut(),
    }
}

pub fn open(app: &App) -> bool {
    app.capture_edit.file.as_ref().is_some_and(|f| f.editor.is_some()) || app.capture.picker.editor.is_some()
}

fn apply(app: &mut App, act: Act, file: bool) -> Result<(), String> {
    remember(app, file);
    if file && app.capture_edit.file.as_ref().is_some_and(|f| f.shot) {
        let out = match act {
            Act::Done => Some(None),
            Act::Save => Some(Some((true, false))),
            Act::Copy => Some(Some((false, true))),
            Act::Pin => {
                app.capture.shot.pin = Some(None);
                Some(None)
            }
            Act::Cancel => return cap::cancel(app, "cancelled from the editor"),
            _ => None,
        };
        if let Some(out) = out {
            shot_out(app, out);
            return Ok(());
        }
    }
    match (act, file) {
        (Act::Redraw, _) => redraw(app, file),
        (Act::Fit, true) => {
            if let Some(f) = app.capture_edit.file.as_mut() {
                f.view = View::default();
                f.dirty = true;
            }
        }
        (Act::Fit, false) => {}
        (Act::Cancel, true) => close_file(app),
        (Act::Cancel, false) => return cap::overlay_close(app, "cancelled from the editor"),
        (Act::Reselect, false) => {
            let p = &mut app.capture.picker;
            p.held = None;
            p.editor = None;
            p.place = None;
            app.picker_sync();
        }
        (Act::Reselect, true) => {}
        (Act::Ocr, _) => ocr(app, file),
        (Act::CopyText, _) => {
            let text = editor_mut(app).map(|ed| ed.text.text()).unwrap_or_default();
            if !text.is_empty() {
                cap::copy_text(app, text, false);
            }
        }
        (Act::Done, true) => file_out(app, Out::Write { copy: true }),
        (Act::Save, true) => file_out(app, Out::Write { copy: false }),
        (Act::Copy, true) => file_out(app, Out::Copy),
        (Act::Pin, true) => file_out(app, Out::Pin),
        (Act::Pin, false) => {
            app.capture.shot.pin = Some(app.capture.picker.held.as_ref().map(|h| h.rect()));
            place_out(app, None);
        }
        (Act::Done, false) => place_out(app, None),
        (Act::Save, false) => place_out(app, Some((true, false))),
        (Act::Copy, false) => place_out(app, Some((false, true))),
    }
    Ok(())
}

/// The tool, the ink and the width written to state.json once they move.
fn remember(app: &mut App, file: bool) {
    let ed = if file { app.capture_edit.file.as_ref().and_then(|f| f.editor.as_ref()) } else { app.capture.picker.editor.as_ref() };
    let Some(ed) = ed else { return };
    let prefs = ed.prefs(app.capture.picker.prefs.clone());
    if prefs != app.capture.picker.prefs {
        app.capture.picker.prefs = prefs;
        cap::persist_prefs(app);
    }
}

/// The picture's box `crop` with every annotation over it, for the pool.
fn export_of(app: &mut App, file: bool, crop: Option<(i32, i32, i32, i32)>, dest: String) -> Option<Export> {
    let window = file && app.capture_edit.file.as_ref().is_some_and(|f| f.shot && f.window);
    let shadow = if window { cap::window_shadow(app) } else { Vec::new() };
    let kit = &mut app.kit;
    let ed = if file { app.capture_edit.file.as_mut().and_then(|f| f.editor.as_mut()) } else { app.capture.picker.editor.as_mut() }?;
    ed.commit_text();
    ed.settle(kit);
    let (w, h) = (i32::from(ed.base.pixmap.width()), i32::from(ed.base.pixmap.height()));
    let (x0, y0, x1, y1) = crop.unwrap_or((0, 0, w, h));
    let crop = marks::shadow_crop((x0.clamp(0, w), y0.clamp(0, h), x1.clamp(0, w), y1.clamp(0, h)), &shadow);
    let pieces = marks::pieces(&mut Cache::default(), &ed.doc.shapes, ed.bounds(), &ed.base, marks::export_to(crop), kit);
    Some(Export { base: ed.base.clone(), crop, pieces, dest, shadow })
}

fn place_crop(app: &App) -> Option<(i32, i32, i32, i32)> {
    let p = &app.capture.picker;
    Some(p.place.as_ref()?.pixels(p.held.as_ref()?.rect()))
}

/// The held selection with its annotations through the shot's output
/// step; `out` overrides `screenshot.save` and `screenshot.clipboard`.
fn place_out(app: &mut App, out: Option<(bool, bool)>) {
    let Some(crop) = place_crop(app) else { return };
    let output = app.capture.picker.place.as_ref().map(|p| p.output.clone()).unwrap_or_default();
    let dest = out_path(app, out);
    let Some(export) = export_of(app, false, Some(crop), dest) else { return };
    cap::picker_done(app);
    let g = app.capture.generation();
    cap::shot_exporting(app, g, output, out);
    app.runtime.service(move |ctx| svc::export(ctx, g, export));
}

/// Where the shot in flight lands once Save or Copy overrides the settings.
fn out_path(app: &mut App, out: Option<(bool, bool)>) -> String {
    if let Some((save, _)) = out {
        let dir = if save { crate::settings::screenshot_dir(&app.store.config) } else { format!("{}/formalshell", runtime_dir()) };
        app.capture.shot.pending_path = format!("{dir}/screenshot-{}.png", fs_system::capture::timestamp(&cap::now()));
    }
    app.capture.shot.pending_path.clone()
}

/// A window shot's frame and its annotations through the shot's output step.
fn shot_out(app: &mut App, out: Option<(bool, bool)>) {
    let output = app.capture_edit.file.as_ref().map(|f| f.output.clone()).unwrap_or_default();
    let dest = out_path(app, out);
    let Some(export) = export_of(app, true, None, dest) else { return };
    close_file(app);
    let g = app.capture.generation();
    cap::shot_exporting(app, g, output, out);
    app.runtime.service(move |ctx| svc::export(ctx, g, export));
}

/// A window shot's frame with Annotate on: the editor on it as on a file,
/// on the output the window was taken on.
pub fn shot_open(app: &mut App, frame: crate::scene::Bitmap, output: String, window: bool) {
    close_file(app);
    let g = app.capture.generation();
    app.capture_edit.file = Some(FileEdit::new(app.capture.shot.pending_path.clone(), g, output, true, window));
    picture(app, g, Some(frame));
}

/// A long shot's annotations onto the editor just opened on its strip,
/// with a history of their own.
pub fn adopt(app: &mut App, shapes: Vec<fs_system::capture::annotate::Shape>) {
    let Some(f) = app.capture_edit.file.as_mut() else { return };
    if let Some(ed) = f.editor.as_mut() {
        ed.doc = fs_system::capture::annotate::Doc::with_shapes(shapes);
        f.dirty = true;
    }
}

/// Copy text: the picture as it stands through tesseract.
fn ocr(app: &mut App, file: bool) {
    if app.capture.grab.busy {
        return;
    }
    let crop = if file { None } else { place_crop(app) };
    let dest = format!("{}/formalshell/edit-ocr.png", runtime_dir());
    let Some(export) = export_of(app, file, crop, dest) else { return };
    if let Some(ed) = editor_mut(app) {
        ed.reading = true;
    }
    let g = app.capture.generation();
    app.capture_edit.pending = Some((g, Out::Ocr));
    redraw(app, file);
    app.runtime.service(move |ctx| svc::export(ctx, g, export));
}

/// Copy text's run ended, read or not.
pub fn ocr_done(app: &mut App) {
    let file = app.capture_edit.file.is_some();
    if let Some(ed) = editor_mut(app).filter(|ed| ed.reading) {
        ed.reading = false;
        redraw(app, file);
    }
}

fn file_out(app: &mut App, out: Out) {
    let Some(path) = app.capture_edit.file.as_ref().map(|f| f.path.clone()) else { return };
    let dest = if out == Out::Copy { format!("{}/formalshell/edit-copy.png", runtime_dir()) } else { path };
    let Some(export) = export_of(app, true, None, dest) else { return };
    close_file(app);
    let g = app.capture.generation();
    app.capture_edit.pending = Some((g, out));
    app.runtime.service(move |ctx| svc::export(ctx, g, export));
}

/// An export that is not a shot's landed: true when it was this module's.
pub fn exported(app: &mut App, generation: u64, result: &Result<String, String>) -> bool {
    let Some((g, out)) = app.capture_edit.pending else { return false };
    if g != generation {
        return false;
    }
    app.capture_edit.pending = None;
    let path = match result {
        Ok(p) => p.clone(),
        Err(why) => {
            eprintln!("CaptureEdit: {why}");
            ocr_done(app);
            cap::notify_failed(app, "EDIT FAILED", why);
            return true;
        }
    };
    match out {
        Out::Ocr => cap::run_ocr_file(app, &path),
        Out::Write { copy: false } => {}
        Out::Write { copy: true } | Out::Copy => cap::copy_png(app, &path),
        Out::Pin => {
            let _ = app.pin_file(&path, None);
        }
    }
    true
}

// the editor on a file

/// `screenshot edit(path)`: the file decoded on the pool, its surface up
/// once it lands. `""` is the last shot.
pub fn edit_file(app: &mut App, path: &str) -> Result<String, String> {
    let path = if path.is_empty() { app.capture.shot.last_path.clone() } else { path.to_owned() };
    if path.is_empty() {
        return Err("no shot to edit".into());
    }
    if !std::path::Path::new(&path).is_file() {
        return Err(format!("{path}: no such file"));
    }
    if app.capture.picker.open || app.capture.shot.busy {
        return Err("capture already in flight".into());
    }
    close_file(app);
    let g = app.capture.generation();
    let output = app.store.compositor.snapshot.focused_output_name.clone();
    app.capture_edit.file = Some(FileEdit::new(path.clone(), g, output, false, false));
    let load = path.clone();
    app.runtime.service(move |ctx| svc::load(ctx, g, load));
    Ok(path)
}

/// The file's picture landed: the surface goes up on the focused output.
pub fn picture(app: &mut App, generation: u64, frame: Option<crate::scene::Bitmap>) {
    if app.capture_edit.file.as_ref().is_none_or(|f| f.generation != generation || f.editor.is_some()) {
        return;
    }
    let Some(frame) = frame else {
        let path = app.capture_edit.file.take().map(|f| f.path).unwrap_or_default();
        cap::notify_failed(app, "EDIT FAILED", &format!("{path}: not a picture"));
        return;
    };
    let outputs = app.screen_outputs();
    let name = app.capture_edit.file.as_ref().map(|f| f.output.clone()).unwrap_or_default();
    let Some((o, s)) = outputs.iter().find(|(_, s)| s.name == name).or(outputs.first()).cloned() else {
        app.capture_edit.file = None;
        return;
    };
    let surface = app.compositor.create_surface(&app.qh);
    let ls = app.layer_shell.create_layer_surface(&app.qh, surface, Layer::Overlay, Some(NAMESPACE), Some(&o));
    ls.set_anchor(Anchor::all());
    ls.set_size(0, 0);
    ls.set_exclusive_zone(-1);
    ls.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    ls.commit();
    let scale = app.store.display.scales.on(&o);
    let prefs = app.capture.picker.prefs.clone();
    let prefs = if app.store.state.data.capture.is_some() { prefs } else { cap::saved_prefs(app) };
    let f = app.capture_edit.file.as_mut().expect("the file editor");
    f.output = s.name.clone();
    f.surface = Some(Surface::new("capture-edit", Backend::Gpu, ls, &app.shm, scale));
    f.sheet = FileSheet::new(s.rect.width as i32, s.rect.height as i32);
    f.editor = Some(Editor::new(frame, scale, &prefs));
    f.dirty = true;
    app.capture.picker.prefs = prefs;
    crate::trace::mapped(crate::trace::Surface::CaptureEdit, crate::trace::State::Mapped);
    layer_sync(app, true);
}

/// Whether the editor up is a window shot's.
pub fn shot_editing(app: &App) -> bool {
    app.capture_edit.file.as_ref().is_some_and(|f| f.shot)
}

pub fn close_file(app: &mut App) {
    if app.capture_edit.file.take().is_some_and(|f| f.surface.is_some()) {
        crate::trace::mapped(crate::trace::Surface::CaptureEdit, crate::trace::State::Unmapped);
    }
    app.tips.hide(Some(TIP_OWNER), Instant::now());
}

impl App {
    pub(super) fn edit_owns(&self, surface: &WlSurface) -> bool {
        self.capture_edit.file.as_ref().and_then(|f| f.surface.as_ref()).is_some_and(|s| s.layer.wl_surface() == surface)
    }

    pub(super) fn edit_configure(&mut self, width: i32, height: i32) {
        let Some(f) = self.capture_edit.file.as_mut() else { return };
        let (w, h) = if width > 0 && height > 0 { (width, height) } else { (f.sheet.scene.size.w, f.sheet.scene.size.h) };
        if (f.sheet.scene.size.w, f.sheet.scene.size.h) != (w, h) {
            f.sheet = FileSheet::new(w, h);
        }
        if let Some(s) = f.surface.as_mut() {
            s.configure(w, h);
        }
        f.dirty = true;
    }

    pub(super) fn edit_frame(&mut self, now: Instant) {
        let Some(f) = self.capture_edit.file.as_mut() else { return };
        if let Some(s) = f.surface.as_mut() {
            s.landed(now);
        }
        f.dirty = true;
    }

    pub(super) fn edit_present(&mut self, now: Instant) {
        let qh = self.qh.clone();
        let theme = &self.store.theme.theme;
        let kit = &mut self.kit;
        let Some(f) = self.capture_edit.file.as_mut() else { return };
        let (Some(ed), Some(surface)) = (f.editor.as_mut(), f.surface.as_mut()) else { return };
        if !f.dirty {
            return;
        }
        let animating = f.sheet.draw(ed, &f.view, theme, kit, now);
        f.dirty = animating;
        surface.present(&mut f.sheet.scene, animating, &qh);
    }

    pub(super) fn edit_rescaled(&mut self) {
        if let Some(f) = self.capture_edit.file.as_mut() {
            f.dirty = true;
        }
    }

    pub(super) fn edit_counts(&self, out: &mut Vec<String>) {
        out.extend(self.capture_edit.file.as_ref().and_then(|f| f.surface.as_ref()).map(Surface::report));
    }

    pub(super) fn edit_key_event(&mut self, event: &KeyEvent) -> bool {
        if self.capture_edit.file.as_ref().is_none_or(|f| f.editor.is_none()) {
            return false;
        }
        editor_key(self, event, true)
    }

    pub(super) fn edit_key_release(&mut self, event: &KeyEvent) {
        if event.keysym == Keysym::space
            && let Some(f) = self.capture_edit.file.as_mut()
        {
            f.space = false;
        }
    }

    pub(super) fn edit_paste(&mut self, text: &str) -> bool {
        let Some(f) = self.capture_edit.file.as_mut() else { return false };
        let taken = f.editor.as_mut().is_some_and(|ed| ed.paste(text));
        f.dirty |= taken;
        f.editor.is_some()
    }

    pub(super) fn edit_pointer(&mut self, e: &PointerEvent) {
        let theme = &self.store.theme.theme;
        let mods = self.mods;
        let now = Instant::now();
        let Some(f) = self.capture_edit.file.as_mut() else { return };
        let Some(ed) = f.editor.as_mut() else { return };
        let (lx, ly) = e.position;
        let size = (f64::from(ed.base.pixmap.width()), f64::from(ed.base.pixmap.height()));
        let placed = f.sheet.placed;
        let k = f64::from(placed.w) / size.0;
        let pic = ((lx - f64::from(placed.x)) / k, (ly - f64::from(placed.y)) / k);
        let on_bar = f.sheet.bar.contains(&IRect::new(lx.floor() as i32, ly.floor() as i32, 1, 1)) || f.sheet.toolbar.over_float(lx, ly);
        let hit = f.sheet.toolbar.hit(lx, ly).filter(|_| on_bar).cloned();
        match e.kind {
            PointerEventKind::Enter { serial } => {
                if let Some(device) = &self.cursor_device {
                    device.set_shape(serial, Cursor::Crosshair);
                }
                self.cursor = Some((serial, Cursor::Crosshair));
            }
            PointerEventKind::Motion { .. } => {
                let path = hit.as_ref().map(|h| h.path.clone());
                if f.sheet.toolbar.hover != path {
                    f.sheet.toolbar.hover = path;
                    f.dirty = true;
                }
                match f.press.clone() {
                    Some(Press::Edit) => f.dirty |= ed.motion(pic.0, pic.1, mods.shift),
                    Some(Press::Pan { x, y, from }) => {
                        f.view.pan = (from.0 + lx - x, from.1 + ly - y);
                        f.dirty = true;
                    }
                    _ => {}
                }
                let tip = hit.as_ref().filter(|_| ed.pop == crate::surfaces::capture::editor::Pop::None).and_then(|h| h.tip.clone().map(|t| (t, h.rect)));
                let inside = f.sheet.viewport.contains(&IRect::new(lx.floor() as i32, ly.floor() as i32, 1, 1));
                let over_text = ed.reader && !on_bar && inside && ed.text.page.over_text(pic.0, pic.1);
                match tip {
                    Some((text, rect)) => self.tips.show(tooltip::Ask { owner: TIP_OWNER.into(), text, rect, bar: None }, now),
                    None => self.tips.hide(Some(TIP_OWNER), now),
                }
                reader_cursor(self, over_text);
            }
            PointerEventKind::Press { button, .. } => {
                if button == crate::input::BTN_MIDDLE || (button == crate::input::BTN_LEFT && f.space) {
                    f.press = Some(Press::Pan { x: lx, y: ly, from: f.view.pan });
                    return;
                }
                if button != crate::input::BTN_LEFT {
                    return;
                }
                if on_bar {
                    f.press = hit.map(|h| Press::Toolbar(h.path));
                    return;
                }
                let inside = f.sheet.viewport.contains(&IRect::new(lx.floor() as i32, ly.floor() as i32, 1, 1));
                let took = if inside {
                    ed.press(pic.0, pic.1, 6.0 / k, theme)
                } else {
                    let open = ed.pop != crate::surfaces::capture::editor::Pop::None || ed.editing().is_some();
                    ed.pop = crate::surfaces::capture::editor::Pop::None;
                    ed.commit_text();
                    open
                };
                if took {
                    f.press = Some(Press::Edit);
                }
                f.dirty = true;
            }
            PointerEventKind::Release { button, .. } if button == crate::input::BTN_LEFT || button == crate::input::BTN_MIDDLE => {
                match f.press.take() {
                    Some(Press::Toolbar(path)) => {
                        if let Some(h) = hit.filter(|h| h.path == path)
                            && let Some(ev) = Ui::event(&h, lx, Button::Left)
                        {
                            let word = ev.on.as_str().to_owned();
                            let _ = tool(self, &word);
                        }
                    }
                    Some(Press::Edit) => {
                        ed.release();
                        f.dirty = true;
                    }
                    _ => {}
                }
            }
            PointerEventKind::Axis { vertical, .. } => {
                if !mods.ctrl {
                    return;
                }
                f.wheel += crate::scroll::notches(&vertical);
                let notches = f.wheel.trunc();
                if notches != 0.0 {
                    f.wheel -= notches;
                    let vp = f.sheet.viewport;
                    f.view.zoom_about(vp, size, ed.unit, 1.25f64.powf(-notches), (lx, ly));
                    f.dirty = true;
                }
            }
            _ => {}
        }
    }
}

/// The editor's part of `screenshot status`.
pub fn status(app: &App) -> Value {
    if let Some(f) = app.capture_edit.file.as_ref() {
        let Some(ed) = f.editor.as_ref() else {
            return json!({"open": false, "loading": true, "where": "file", "path": f.path});
        };
        let size = (f64::from(ed.base.pixmap.width()), f64::from(ed.base.pixmap.height()));
        let origin = app.capture_screens().into_iter().find(|s| s.name == f.output).map_or((0.0, 0.0), |s| (s.rect.x, s.rect.y));
        let shift = |r: IRect| Rect::new(f64::from(r.x) + origin.0, f64::from(r.y) + origin.1, f64::from(r.w), f64::from(r.h));
        let placed = f.sheet.placed;
        let mut v = ed.status();
        v["open"] = json!(true);
        v["where"] = json!("file");
        v["path"] = json!(f.path);
        v["zoom"] = json!(f.view.zoom);
        v["pan"] = json!({"x": f.view.pan.0, "y": f.view.pan.1});
        v["view"] = json!({"scale": f64::from(placed.w) / size.0, "x": f64::from(placed.x) + origin.0, "y": f64::from(placed.y) + origin.1});
        v["viewport"] = rect_json(&shift(f.sheet.viewport));
        v["toolbar"] = rect_json(&shift(f.sheet.bar));
        v["buttons"] = buttons(&f.sheet.toolbar, origin);
        return v;
    }
    let p = &app.capture.picker;
    let (Some(ed), Some(place)) = (p.editor.as_ref(), p.place.as_ref()) else { return json!({"open": false}) };
    let mut v = ed.status();
    v["open"] = json!(true);
    v["where"] = json!("place");
    v["output"] = json!(place.output);
    v["zoom"] = json!(1.0);
    v["pan"] = json!({"x": 0.0, "y": 0.0});
    v["view"] = json!({"scale": place.k, "x": place.origin.0, "y": place.origin.1});
    let crop = place_crop(app);
    v["crop"] = crop.map_or(Value::Null, |(x0, y0, x1, y1)| json!({"x": x0, "y": y0, "width": x1 - x0, "height": y1 - y0}));
    let (card, buttons) = app.picker_toolbar().unwrap_or_default();
    v["toolbar"] = rect_json(&Rect::from(card));
    v["buttons"] = buttons.into_iter().map(|(k, r)| (k, rect_json(&Rect::from(r)))).collect::<serde_json::Map<_, _>>().into();
    v
}

fn buttons(ui: &Ui, origin: (f64, f64)) -> Value {
    ui.hits
        .iter()
        .filter_map(|h| {
            let ev = Ui::event(h, h.rect.x as f64, Button::Left)?;
            let r = Rect::new(f64::from(h.rect.x) + origin.0, f64::from(h.rect.y) + origin.1, f64::from(h.rect.w), f64::from(h.rect.h));
            Some((ev.on.as_str().to_owned(), rect_json(&r)))
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}
