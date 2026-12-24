//! The session lock: ext-session-lock-v1 with
//! one lock surface per output, the password typed into it checked by PAM
//! off the UI thread, and the only unlock being PAM's own success.
//!
//! Fail closed: nothing here unlocks on an error. A shell that dies while
//! locked leaves the compositor holding the session locked, which is the
//! protocol's contract, and a lock this process drops without unlocking is
//! a protocol error that does the same.
//!
//! A shell started while its predecessor's lock is still held (a restart, an
//! update, a crash) takes the lock back at once, so the compositor's
//! dead-locker screen is never what the user is left at. Hyprland only lets
//! a second client lock a session whose locker died under
//! `misc.allow_session_lock_restore`.
//!
//! The boot's lock (docs/superpowers/specs/2026-10-30-locked-login.md):
//! the login script leaves `$XDG_RUNTIME_DIR/formalshell/login-lock`, its
//! content the splash's last picture or empty, and the shell raises the lock
//! off it before anything else, that picture alone on its first frame. Once
//! the lock's backdrop is made the picture dissolves into it, and only then
//! does the card enter. The first unlock deletes the marker; until then the
//! card offers "Other user", and the greeter's session chip with the
//! running session picked. Another session picked there is started by the
//! login script once the password has been checked and the compositor has
//! gone ([`crate::paths::LOGIN_SESSION_MARKER`]).
//!
//! The screensaver can show inside the lock: its scene is presented on the
//! lock surfaces in place of the card, input dismisses it back to the card,
//! and a lock raised over it brings it back on idle rather than blanking.

use fs_theme::palette::ColorRole;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::channel::{self, Sender};
use calloop::timer::{TimeoutAction, Timer};
use chrono::{Local, Timelike};
use fs_auth::{keyring, prompter};
use fs_auth::pam::{self, Outcome};
use serde_json::{Map, Value, json};
use smithay_client_toolkit::reexports::client::globals::GlobalList;
use smithay_client_toolkit::reexports::client::protocol::wl_output::WlOutput;
use smithay_client_toolkit::reexports::client::protocol::wl_surface::WlSurface;
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::reexports::client::{Connection, Proxy, QueueHandle};
use smithay_client_toolkit::reexports::protocols::ext::idle_notify::v1::client::ext_idle_notification_v1::{self, ExtIdleNotificationV1};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind};
use smithay_client_toolkit::session_lock::{
    SessionLock, SessionLockHandler, SessionLockState, SessionLockSurface, SessionLockSurfaceConfigure,
};
use crate::ui::confirm::Armed;
use crate::ui::field::{self, Field};
use zeroize::Zeroizing;

use super::App;
use super::screensaver::SaverInput;
use crate::motion::{Animated, Kind as Clock};
use crate::scene::Bitmap;
use crate::services::wallpaper::DepthCut;
use crate::runtime::Msg;
use crate::services::session::Event as Logind;
use crate::services::proc::on_path;
use crate::services::{clipboard, compositor, cover, power};
use crate::surface::{Backend, Surface};
use crate::store::Topic;
use crate::surfaces::dissolve::{self, Dissolve};
use crate::surfaces::lock::{self as view, Button, Buttons, Control, Cursor, NowPlaying, Shared, TKey};
use crate::surfaces::login::{self, Menu, View};
use crate::greeter::sessions::{self, Session};
use crate::ui::Ui;

/// What finishes off the UI thread and comes back to the lock.
pub enum LockMsg {
    Pam(u64, Outcome),
    /// The attempt's login keyring unlock has its answer.
    Keyring(u64),
    Avatar(Option<Bitmap>),
    /// The polkit dialog's identity picture.
    PolkitAvatar(Option<Bitmap>),
    /// The scrimmed wallpaper and its foreground, for a cut.
    Backdrop(Option<DepthCut>, Bitmap, Option<Bitmap>),
    /// The track's cover, for the art URL it was decoded from.
    Art(String, Option<Bitmap>),
    /// An action's covering surface unmapped at `at`, with the cursor
    /// where the compositor put it then.
    ActionEnded { action: String, at: i64, cursor: Option<(f64, f64)> },
}

struct Out {
    output: WlOutput,
    name: String,
    surface: Surface<SessionLockSurface>,
    view: View,
    /// The surface's last frame was the screensaver's.
    saver: bool,
    /// Where the pointer last was on it.
    pointer: Option<(f64, f64)>,
    /// The boot lock's first frame, the splash alone, has been committed.
    splashed: bool,
    /// The scale that frame was drawn at.
    splash_scale: f64,
    /// The splash going into the backdrop, and that having ended.
    dissolve: Option<Dissolve>,
    dissolved: bool,
    /// The departure's black was committed as this commit, and has been shown.
    dark: Option<u64>,
    dark_landed: bool,
    /// A handover's "Starting" frame was committed, and has been shown.
    starting: bool,
    starting_landed: bool,
}

#[derive(Default)]
pub struct Sleep {
    pub monitoring: bool,
    pub inhibiting: bool,
    preparing: bool,
    started: Option<Instant>,
    last: Option<SleepRecord>,
}

/// One PrepareForSleep, as `lock status` reports it.
struct SleepRecord {
    result: SleepLock,
    prepared_at: i64,
    released: Option<(Release, i64)>,
}

impl SleepRecord {
    fn json(&self) -> Value {
        json!({
            "result": self.result.wire(),
            "release": self.released.map(|(why, _)| why.as_str()),
            "preparedAt": self.prepared_at,
            "releasedAt": self.released.map(|(_, at)| at),
        })
    }
}

/// What locking for a sleep came to.
enum SleepLock {
    Locked,
    Already,
    Failed(String),
}

impl SleepLock {
    fn wire(&self) -> String {
        match self {
            SleepLock::Locked => "ok".into(),
            SleepLock::Already => "already".into(),
            SleepLock::Failed(why) => format!("error: {why}"),
        }
    }
}

/// Why the delay inhibitor was let go.
#[derive(Clone, Copy)]
enum Release {
    Already,
    External,
    Failed,
    Secure,
    Timeout,
}

impl Release {
    fn as_str(self) -> &'static str {
        match self {
            Release::Already => "already",
            Release::External => "external",
            Release::Failed => "failed",
            Release::Secure => "secure",
            Release::Timeout => "timeout",
        }
    }
}

pub struct Lock {
    /// The keyring's prompter while the boot's lock is up, taken by the
    /// attempt that unlocks it.
    prompter: Arc<Mutex<Option<prompter::Prompter>>>,
    manager: SessionLockState,
    session: Option<SessionLock>,
    /// Asked for, as `isLocked` reports it.
    pub locked: bool,
    /// The compositor's word that every output is covered.
    pub secure: bool,
    outs: Vec<Out>,
    password: Field<Zeroizing<String>>,
    pub error: String,
    checking: bool,
    /// PAM said yes and the last picture is being handed to the desktop:
    /// nothing is drawn or typed until the session unlocks.
    unlocking: bool,
    attempt: u64,
    pub(super) tx: Option<Sender<LockMsg>>,
    /// The avatar at each output's scale.
    avatar: Vec<Bitmap>,
    /// The scrimmed wallpaper at each output's size, with what of it
    /// stands in front of the clock.
    backdrop: Vec<(Bitmap, Option<Bitmap>)>,
    /// The depth cut the backdrops were last asked for.
    depth_cut: Option<DepthCut>,
    /// The desktop's sculpture held still under the scrim, at half each
    /// output's pixels.
    shards: Vec<Bitmap>,
    clock: Option<RegistrationToken>,
    /// Ends a password check PAM has not answered in `CHECK_DEADLINE`.
    check_deadline: Option<RegistrationToken>,
    pub(super) dirty: bool,
    /// The keyboard's place past the field.
    cursor: Cursor,
    /// The track's cover at each output's scale, for the art URL it was
    /// decoded from.
    art: Option<(String, Vec<Bitmap>)>,
    fade: Animated,
    rise: Animated,
    wake: Animated,
    entered: bool,
    idle_watch: Option<ExtIdleNotificationV1>,
    idle: bool,
    /// Set by a resume from suspend, cleared by any input on the lock.
    resume_guard: bool,
    /// The screensaver has shown inside this lock: idle brings it back.
    with_saver: bool,
    slept_at: Option<(f64, Instant)>,
    pub sleep: Sleep,
    /// The logind session [`crate::services::session`] watches.
    logind: Option<String>,
    /// Each output's last report, kept past the unlock until the next lock.
    reports: Map<String, Value>,
    /// Raised off the login marker, until the first unlock.
    login: bool,
    /// The splash's picture off its decode thread, once per output scale.
    splash: Vec<Bitmap>,
    splash_taken: bool,
    /// When the boot lock's first frame went out.
    splashed_at: Option<Instant>,
    /// A button asked once, which the next Return on it carries out.
    armed: Armed<Button>,
    /// PrepareForShutdown while locked: the lock itself fades to black, 1 at rest.
    depart: Animated,
    departing: bool,
    /// The boot lock's sessions, read with the settings; none when the
    /// running one is not among them, so nothing else can be picked.
    sessions: Option<Sessions>,
    /// The session the login script was asked to start, while this
    /// compositor ends.
    leaving: Option<Leaving>,
}

/// A handover from the password's check to this compositor's end, named by
/// the check's attempt: an unlock in between moves the attempt on, so a
/// keyring answer or a timer meant for it finds nothing to do.
struct Leaving {
    session: Session,
    attempt: u64,
    /// The login keyring has answered, or stopped being waited for.
    keyring: bool,
    /// The compositor has been asked to end.
    exiting: bool,
}

impl Leaving {
    /// The keyring's answer for this handover: true the first time.
    fn answered(&mut self, attempt: u64) -> bool {
        let first = attempt == self.attempt && !self.keyring;
        self.keyring |= first;
        first
    }

    /// The deadline, for this handover while it still waits: the keyring
    /// stops being waited for. Some(true) when it had not answered.
    fn deadline(&mut self, attempt: u64) -> Option<bool> {
        if attempt != self.attempt || self.exiting {
            return None;
        }
        Some(!std::mem::replace(&mut self.keyring, true))
    }

    /// Whether to ask the compositor to end now, `shown` being the card's
    /// "Starting" on every output: once, and only after both.
    fn end(&mut self, shown: bool) -> bool {
        let go = self.keyring && shown && !self.exiting;
        self.exiting |= go;
        go
    }

    /// Still here `LEAVE_WAIT` after the compositor was asked to end.
    fn stayed(&self, attempt: u64) -> bool {
        attempt == self.attempt && self.exiting
    }
}

/// Drops a pending handover and the marker the login script would start it
/// from. True when there was one.
fn cancel_leave(leaving: &mut Option<Leaving>, marker: Option<PathBuf>) -> bool {
    if leaving.take().is_none() {
        return false;
    }
    if let Some(marker) = marker {
        let _ = std::fs::remove_file(marker);
    }
    true
}

struct Sessions {
    list: Vec<Session>,
    names: Vec<String>,
    running: usize,
    picked: usize,
    menu: bool,
}

impl Lock {
    pub fn bind(globals: &GlobalList, qh: &QueueHandle<App>, prompter: Option<prompter::Prompter>) -> Self {
        Self {
            prompter: Arc::new(Mutex::new(prompter)),
            manager: SessionLockState::new(globals, qh),
            session: None,
            locked: false,
            secure: false,
            outs: Vec::new(),
            password: field(),
            error: String::new(),
            checking: false,
            unlocking: false,
            attempt: 0,
            tx: None,
            avatar: Vec::new(),
            backdrop: Vec::new(),
            depth_cut: None,
            shards: Vec::new(),
            clock: None,
            check_deadline: None,
            dirty: false,
            cursor: Cursor::default(),
            art: None,
            fade: Animated::new(1.0, Clock::Effects.curve()),
            rise: Animated::new(0.0, Clock::Spatial.curve()),
            wake: Animated::new(1.0, Clock::EffectsSlow.curve()),
            entered: false,
            idle_watch: None,
            idle: false,
            resume_guard: false,
            with_saver: false,
            slept_at: None,
            sleep: Sleep::default(),
            logind: None,
            reports: Map::new(),
            login: false,
            splash: Vec::new(),
            splash_taken: false,
            splashed_at: None,
            armed: Armed::default(),
            depart: Animated::new(1.0, Clock::Effects.curve()),
            departing: false,
            sessions: None,
            leaving: None,
        }
    }
}

/// The lock's own idle watch: input anywhere, inhibitors ignored, so an
/// app holding the screen awake never keeps a locked screen lit.
pub struct LockIdle;

impl Dispatch2<ExtIdleNotificationV1, App> for LockIdle {
    fn event(&self, app: &mut App, _: &ExtIdleNotificationV1, event: ext_idle_notification_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        match event {
            ext_idle_notification_v1::Event::Idled => {
                app.lock.idle = true;
                // Not over a password being checked or a lock lifting: the
                // unlock hands over each output's lock picture, and an
                // output showing the screensaver has none to hand over.
                if app.lock.with_saver && app.lock.session.is_some() && !app.lock.checking && !app.lock.unlocking {
                    app.saver_start();
                }
            }
            ext_idle_notification_v1::Event::Resumed => (app.lock.idle, app.lock.resume_guard) = (false, false),
            _ => {}
        }
        app.lock.dirty = true;
    }
}

/// Present while this session's built-in lock is held, whichever shell
/// holds it.
fn held_marker() -> std::path::PathBuf {
    crate::services::compositor::file("locked")
}

fn mark_held(held: bool) {
    let path = held_marker();
    let result = if held {
        path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, b""))
    } else {
        std::fs::remove_file(&path).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
    };
    if let Err(err) = result {
        eprintln!("lock: {}: {err}", path.display());
    }
}

fn login_marker() -> PathBuf {
    crate::paths::shell_runtime().join(crate::paths::LOGIN_LOCK_MARKER)
}

/// pam_unix's own failure delay is 2s; a stack still busy past this is
/// waiting on something that is not coming.
const CHECK_DEADLINE: Duration = Duration::from_secs(15);
/// The keyring is unlocked after the lock has lifted, so this only bounds a
/// thread nobody waits on. A handover waits this long at most for its answer
/// and for the card's "Starting" to be on screen before ending the
/// compositor (the shell goes with it, the thread too): a socket connect
/// can block past the thread's own bound, and a blanked output draws nothing.
const KEYRING_DEADLINE: Duration = Duration::from_secs(5);
/// How long the lock holds after asking the compositor to end before it
/// takes the session pick back.
const LEAVE_WAIT: Duration = Duration::from_secs(10);
/// How long the boot's splash waits for the lock's backdrop before it
/// dissolves into the dark fallback.
const BOOT_WAIT: Duration = Duration::from_secs(2);
/// Hyprland draws a new output's first five frames zoomed 2x, whatever the
/// `monitorAdded` animation says (`CMonitor`'s `m_zoomAnimProgress`, held at
/// 0 until its fifth presentation): the boot's splash waits them out on black,
/// one frame callback each, so it lands at the size plymouth drew it.
const ZOOMED_FRAMES: u64 = 5;

static SPLASH: Mutex<Option<JoinHandle<Option<Bitmap>>>> = Mutex::new(None);
/// The boot lock's picture decoded on a thread of its own, started before
/// the Wayland connection so the lock's first frame never waits on it. Hands
/// back the keyring's prompter (fs_auth::prompter) while the boot's lock
/// waits for its password: it is claimed here, before the connection, since
/// apps started beside the lock ask for secrets within its first second, and
/// goes to [`Lock::bind`].
pub fn preload_login() -> Option<prompter::Prompter> {
    let text = std::fs::read_to_string(login_marker()).ok()?;
    let claimed = prompter::Prompter::claim();
    let path = text.trim().to_owned();
    if path.is_empty() {
        return Some(claimed);
    }
    let decode = move || {
        let img = image::ImageReader::open(&path).ok().and_then(|r| r.with_guessed_format().ok()).and_then(|r| r.decode().ok()).map(|i| i.to_rgba8());
        let bitmap = img.and_then(|i| Some(Bitmap::from_rgba(u16::try_from(i.width()).ok()?, u16::try_from(i.height()).ok()?, i.into_raw())));
        if bitmap.is_none() {
            eprintln!("lock: the login picture {path} is unreadable, starting on black");
        }
        bitmap
    };
    match std::thread::Builder::new().name("fs-splash".into()).spawn(decode) {
        Ok(handle) => *SPLASH.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle),
        Err(err) => eprintln!("lock: login picture: {err}"),
    }
    Some(claimed)
}

/// A picture asked for whose decode has not been taken yet.
fn splash_pending() -> bool {
    SPLASH.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

fn take_splash() -> Option<Bitmap> {
    let handle = SPLASH.lock().unwrap_or_else(|e| e.into_inner()).take()?;
    handle.join().ok().flatten()
}

fn via_logind(app: &App) -> bool {
    crate::settings::lock_command(&app.store.config).first().is_some_and(|b| b.rsplit('/').next() == Some("loginctl"))
}

impl App {
    /// The lock's own channel.
    pub(super) fn start_lock(&mut self) {
        let (tx, rx) = channel::channel::<LockMsg>();
        let inserted = self.handle.insert_source(rx, |event, _, app: &mut App| {
            if let channel::Event::Msg(msg) = event {
                app.lock_msg(msg);
            }
        });
        if inserted.is_err() {
            return;
        }
        self.lock.tx = Some(tx);
        if self.lock.login && self.lock.session.is_some() {
            self.dress_lock();
            self.sync_agents();
            self.sync_shards();
        } else if held_marker().exists() {
            eprintln!("lock: the session was left locked, taking the lock back");
            if let Err(err) = self.raise_lock() {
                eprintln!("lock: error: {err}");
            }
        }
    }

    /// `lock lock`. An external locker named by `lock.command` runs in
    /// place of the surface, unless it is not on PATH.
    pub fn lock(&mut self) -> Result<(), String> {
        let argv = crate::settings::lock_command(&self.store.config);
        if let Some(bin) = argv.first() {
            if on_path(bin) {
                compositor::spawn(&argv);
                return Ok(());
            }
            eprintln!("LockService: lock.command {bin} is not on PATH, the built-in lock is used instead");
        }
        self.raise_lock()
    }

    /// `lock session`: the lock asked of logind, so it comes back through
    /// the same Lock signal every other locker sends. With no logind
    /// session found, the lock itself.
    pub fn lock_session(&mut self) -> Result<(), String> {
        if self.lock.logind.is_none() {
            return self.lock();
        }
        self.runtime.service(|ctx| {
            crate::services::session::request(ctx);
        });
        Ok(())
    }

    fn locked_hint(&self, locked: bool) {
        self.runtime.service(move |ctx| crate::services::session::locked_hint(ctx, locked));
    }

    /// A `lock.command` that is loginctl comes back as logind's Lock, which
    /// raises the built-in lock: that one is not external.
    pub fn lock_external(&self) -> bool {
        !via_logind(self) && crate::settings::lock_command(&self.store.config).first().is_some_and(|b| on_path(b))
    }

    /// The boot's lock, called before any other surface is made and before
    /// the loop hands the shell its first service message: the session lock
    /// and a surface per output, the rest left to [`Self::start_lock`].
    ///
    /// The marker is spent here, not at the unlock: it lives in the user's
    /// runtime directory, which outlives the compositor that read it, and a
    /// shell in a later session finding one left by a boot lock nobody
    /// unlocked would raise a boot lock of its own. A shell restarted under
    /// this lock takes it back off the held marker instead.
    pub(super) fn raise_login_lock(&mut self) {
        match std::fs::remove_file(login_marker()) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => {
                eprintln!("lock: {}: {err}", login_marker().display());
                return;
            }
        }
        if let Err(err) = self.acquire_lock() {
            eprintln!("lock: login lock: {err}");
            return;
        }
        self.lock.login = true;
        self.lock.locked = true;
        self.lock.dirty = true;
        crate::trace::phase("login lock asked");
    }

    fn raise_lock(&mut self) -> Result<(), String> {
        self.lock.error.clear();
        if self.lock.session.is_none() {
            self.acquire_lock()?;
            self.dress_lock();
        }
        self.lock.locked = true;
        self.sync_agents();
        self.sync_shards();
        self.lock.dirty = true;
        Ok(())
    }

    fn acquire_lock(&mut self) -> Result<(), String> {
        match self.lock.manager.lock(&self.qh) {
            Ok(session) => self.lock.session = Some(session),
            Err(_) => return Err("lock failed to acquire session lock".into()),
        }
        self.lock.secure = false;
        self.lock.outs.clear();
        self.lock.reports.clear();
        self.lock.password = field();
        self.lock.checking = false;
        self.lock.cursor.clear();
        self.lock.armed.clear();
        self.lock.entered = false;
        self.lock.departing = false;
        self.lock.depart.jump(1.0);
        self.lock_outputs();
        Ok(())
    }

    /// What the lock draws besides its card, and its watches.
    fn dress_lock(&mut self) {
        self.load_lock_pictures();
        self.lock.art = None;
        self.load_lock_art();
        self.arm_lock_clock();
        (self.lock.idle, self.lock.resume_guard, self.lock.with_saver) = (false, false, false);
        self.watch_lock_idle();
        self.saver_rehost();
    }

    /// `lock.blankAfterSeconds` of no input anywhere blanks the lock.
    fn watch_lock_idle(&mut self) {
        // Version 2's input idle ignores inhibitors.
        let notifier = self.idle_notifier.clone().filter(|n| n.version() >= 2);
        let (Some(notifier), Some(seat)) = (notifier, self.seats.seats().next()) else { return };
        let seconds = self.store.config.f64("lock.blankAfterSeconds").filter(|s| *s > 0.0).unwrap_or(30.0);
        self.lock.idle_watch = Some(notifier.get_input_idle_notification((seconds * 1000.0) as u32, &seat, &self.qh, LockIdle));
    }

    /// Idle never blanks a password being checked or a lock lifting: the
    /// field is what says the check is still running.
    pub fn lock_blanked(&self) -> bool {
        self.lock.session.is_some()
            && !self.saver.active
            && ((self.lock.idle && !self.lock.with_saver && !self.lock.checking && !self.lock.unlocking) || self.lock.resume_guard)
    }

    /// This shell's lock surfaces are up, so nothing on a layer is seen.
    pub(super) fn lock_drawn(&self) -> bool {
        self.lock.session.is_some()
    }

    pub(super) fn lock_size(&self, output: &WlOutput) -> Option<(i32, i32)> {
        let o = self.lock.outs.iter().find(|o| o.output == *output && o.surface.configured)?;
        Some((o.view.scene.size.w, o.view.scene.size.h))
    }

    pub(super) fn lock_saver_mapped(&mut self) {
        if self.lock.session.is_some() {
            self.lock.with_saver = true;
        }
    }

    pub(super) fn lock_saver_drawn(&mut self) {
        self.lock.dirty = true;
    }

    /// The screensaver started or stopped under the lock. The card comes
    /// back with its entrance.
    pub(super) fn lock_saver_changed(&mut self) {
        if self.lock.session.is_none() {
            return;
        }
        if !self.saver.active {
            self.lock.entered = false;
        }
        self.lock.dirty = true;
    }

    /// Pointer input on a lock surface is activity: it lifts a resume blank,
    /// and a move or a press dismisses the screensaver. Enter and leave are
    /// the compositor mapping a surface under a still pointer, not activity,
    /// and neither is a motion to where the pointer already was.
    pub(super) fn lock_pointer(&mut self, e: &PointerEvent) {
        let Some(o) = self.lock.outs.iter_mut().find(|o| *o.surface.layer.wl_surface() == e.surface) else { return };
        let last = o.pointer.replace(e.position);
        let (x, y) = e.position;
        let ui = &mut o.view.ui;
        let at = ui.hit(x, y).map(|h| h.path.clone());
        let clicked = match e.kind {
            PointerEventKind::Press { button: crate::input::BTN_LEFT, .. } => {
                ui.pressed = at;
                None
            }
            PointerEventKind::Release { button: crate::input::BTN_LEFT, .. } => {
                let pressed = ui.pressed.take();
                ui.hit(x, y).filter(|_| pressed.is_some() && pressed == at).and_then(|h| Ui::event(h, x, crate::ui::Button::Left)).map(|e| e.on)
            }
            _ => None,
        };
        let moved = match e.kind {
            PointerEventKind::Enter { .. } => return,
            PointerEventKind::Leave { .. } => {
                o.pointer = None;
                return;
            }
            PointerEventKind::Motion { .. } => last != Some(e.position),
            PointerEventKind::Press { .. } => true,
            _ => false,
        };
        if self.lock.resume_guard {
            self.lock.resume_guard = false;
            self.lock.dirty = true;
        }
        if moved && self.saver.active {
            self.saver_input(None, SaverInput::Press);
        } else if let Some(on) = clicked.filter(|_| !self.saver.active && !self.lock_blanked()) {
            self.session_press(&on);
        }
    }

    /// The session chip or one of its menu's rows, clicked.
    fn session_press(&mut self, on: &crate::ui::On) {
        let Some(s) = self.lock.sessions.as_mut().filter(|_| self.lock.leaving.is_none()) else { return };
        if on.as_str() == "sessions" {
            s.menu = !s.menu;
        } else if let Some(&login::Press::Session(i)) = on.get::<login::Press>() {
            s.picked = i.min(s.list.len() - 1);
            s.menu = false;
        } else {
            return;
        }
        self.lock.dirty = true;
    }

    /// The sessions the greeter offers, from the same `greeter.sessionDirs`,
    /// with the one this compositor runs picked. A pick still listed after
    /// the settings moved is kept. None without a private runtime dir, which
    /// is the only place the login script takes a pick from.
    fn load_login_sessions(&mut self) {
        if crate::paths::login_session_marker().is_none() {
            self.lock.sessions = None;
            return;
        }
        let list = sessions::scan(&crate::settings::greeter_session_dirs(&self.store.config, &sessions::DIRS));
        let picked = self.lock.sessions.as_ref().map(|s| s.list[s.picked].id.clone());
        self.lock.sessions = sessions::running(&list, compositor::kind().desktop()).map(|running| {
            let picked = picked.and_then(|id| list.iter().position(|s| s.id == id)).unwrap_or(running);
            Sessions { names: list.iter().map(|s| s.name.clone()).collect(), list, running, picked, menu: false }
        });
        self.lock.cursor.clear();
    }

    /// The boot lock offers a pick: more than one session, the running one
    /// among them.
    fn sessions_shown(&self) -> bool {
        self.lock.login && self.lock.sessions.as_ref().is_some_and(|s| s.list.len() > 1)
    }

    /// Another session picked on the boot lock, the password checked: the
    /// login script starts it once this compositor has gone, and the lock
    /// stays up until then. The compositor is asked to end once the login
    /// keyring has its unlock ([`LockMsg::Keyring`]), as a plain unlock
    /// gives it, and the card's "Starting" has been on every output, or
    /// `KEYRING_DEADLINE` on without them: a keyring that never answers is
    /// left as a plain unlock would leave it.
    fn leave_for(&mut self, s: &Session) {
        let written = match crate::paths::login_session_marker() {
            Some(marker) => crate::paths::write_private(&marker, sessions::handover(s)).map_err(|err| format!("{}: {err}", marker.display())),
            None => Err("no private runtime dir".into()),
        };
        if let Err(err) = written {
            eprintln!("lock: {err}");
            self.lock.error = format!("Could not start {}", s.name);
            return;
        }
        eprintln!("lock: leaving for {}", s.id);
        let attempt = self.lock.attempt;
        self.lock.leaving = Some(Leaving { session: s.clone(), attempt, keyring: false, exiting: false });
        for o in &mut self.lock.outs {
            (o.starting, o.starting_landed) = (false, false);
        }
        self.lock.dirty = true;
        let _ = self.handle.insert_source(Timer::from_duration(KEYRING_DEADLINE), move |_, _, app: &mut App| {
            let shown = app.lock_starting_shown();
            if let Some(unanswered) = app.lock.leaving.as_mut().and_then(|l| l.deadline(attempt)) {
                if unanswered {
                    eprintln!("lock: the login keyring did not answer in {}s", KEYRING_DEADLINE.as_secs());
                }
                if !shown {
                    eprintln!("lock: \"Starting\" was not shown in {}s", KEYRING_DEADLINE.as_secs());
                }
                app.leave_go(true);
            }
            TimeoutAction::Drop
        });
    }

    /// Every output has shown the handover's "Starting".
    fn lock_starting_shown(&self) -> bool {
        self.lock.outs.iter().filter(|o| o.surface.configured).all(|o| o.starting_landed)
    }

    /// Ends the compositor once the handover has what it waits for, or,
    /// `forced`, at its deadline.
    fn leave_go(&mut self, forced: bool) {
        let shown = forced || self.lock_starting_shown();
        let Some(l) = self.lock.leaving.as_mut() else { return };
        if l.end(shown) {
            let attempt = l.attempt;
            self.end_session(attempt);
        }
    }

    /// The field's label while it is closed.
    fn lock_busy(&self) -> Option<String> {
        match &self.lock.leaving {
            Some(l) => Some(format!("Starting {}\u{2026}", l.session.name)),
            None => self.lock.checking.then(|| "Unlocking\u{2026}".into()),
        }
    }

    /// A compositor still here after `LEAVE_WAIT` leaves the pick undone and
    /// the lock as it was.
    fn end_session(&mut self, attempt: u64) {
        let _ = self.handle.insert_source(Timer::from_duration(LEAVE_WAIT), move |_, _, app: &mut App| {
            if app.lock.leaving.as_ref().is_some_and(|l| l.stayed(attempt)) {
                eprintln!("lock: the compositor did not end in {}s", LEAVE_WAIT.as_secs());
                app.cancel_leave();
                app.lock.error = "Could not end the session".into();
            }
            TimeoutAction::Drop
        });
        compositor::send(compositor::Command::Exit);
    }

    /// A pending handover undone, its marker removed, so the lock takes keys
    /// again.
    fn cancel_leave(&mut self) {
        if cancel_leave(&mut self.lock.leaving, crate::paths::login_session_marker()) {
            eprintln!("lock: the handover is off");
            self.lock.dirty = true;
        }
    }

    /// A lock surface for every output that has none yet.
    pub(super) fn lock_outputs(&mut self) {
        let Some(session) = self.lock.session.clone() else { return };
        let outputs: Vec<WlOutput> = self.outputs.outputs().collect();
        for output in outputs {
            if let Some(o) = self.lock.outs.iter_mut().find(|o| o.output == output) {
                if self.store.display.scales.of(&output).is_some_and(|k| o.surface.take_scale(k)) {
                    self.lock.dirty = true;
                }
                continue;
            }
            let name = self.outputs.info(&output).and_then(|i| i.name).unwrap_or_default();
            let wl = self.compositor.create_surface(&self.qh);
            let ls = session.create_lock_surface(wl, &output, &self.qh);
            let surface = Surface::new("lock", Backend::Gpu, ls, &self.shm, self.store.display.scales.on(&output));
            if self.lock.login && self.lock.outs.is_empty() {
                crate::trace::phase("login lock surface");
            }
            self.lock.outs.push(Out { output, name, surface, view: View::new(1, 1), saver: false, pointer: None, splashed: false, splash_scale: 0.0, dissolve: None, dissolved: false, dark: None, dark_landed: false, starting: false, starting_landed: false });
        }
    }

    /// The output gone: its lock surface destroyed with it, as
    /// ext-session-lock asks of a client.
    pub(super) fn lock_output_gone(&mut self, output: &WlOutput) {
        self.lock.outs.retain(|o| o.output != *output);
    }

    /// The avatar and the scrimmed wallpaper, decoded on the pool.
    fn load_lock_pictures(&mut self) {
        let Some(tx) = self.lock.tx.clone() else { return };
        let path = crate::settings::avatar_path(&self.store.config);
        let size = login::picture_size(&self.store.theme.theme);
        self.lock.avatar.clear();
        self.lock.shards.clear();
        for scale in self.store.display.scales.all() {
            let (path, tx) = (path.clone(), tx.clone());
            self.runtime.pool().submit(move || {
                let _ = tx.send(LockMsg::Avatar(cover::avatar(&path, crate::scene::pixels_at(size, scale)).map(|b| b.at(scale))));
            });
        }
        self.load_lock_backdrops();
    }

    /// The scrimmed wallpaper and its foreground, decoded on the pool. What
    /// is on screen stays until its replacement lands.
    fn load_lock_backdrops(&mut self) {
        let Some(tx) = self.lock.tx.clone() else { return };
        let cut = DepthCut::read(&self.store.config, "lock", Some(DepthCut::THRESHOLD));
        self.lock.depth_cut = cut;
        let path = self.store.wallpaper.latest().map(|p| p.path.clone());
        for p in self.store.wallpaper.all().filter(|p| Some(&p.path) == path.as_ref()).cloned() {
            let tx = tx.clone();
            self.runtime.pool().submit(move || {
                let (b, front) = view::backdrop(&p, cut);
                let _ = tx.send(LockMsg::Backdrop(cut, b, front));
            });
        }
    }

    /// The clock redraws on the minute, and on nothing else.
    fn arm_lock_clock(&mut self) {
        let handle = &self.handle;
        if let Some(t) = self.lock.clock.take() {
            handle.remove(t);
        }
        let now = Local::now();
        let playing = self.store.media.active().is_some_and(|a| a.playing && !a.length.is_zero());
        let left = if playing { 1 } else { 60 - now.second() as u64 };
        let at = Instant::now() + Duration::from_secs(left) - Duration::from_nanos(now.nanosecond() as u64 % 1_000_000_000);
        self.lock.clock = handle
            .insert_source(Timer::from_deadline(at), |_, _, app: &mut App| {
                app.lock.clock = None;
                if app.lock.session.is_some() {
                    app.lock.dirty = true;
                    app.arm_lock_clock();
                }
                TimeoutAction::Drop
            })
            .ok();
    }

    fn lock_msg(&mut self, msg: LockMsg) {
        match msg {
            LockMsg::Pam(attempt, outcome) if attempt == self.lock.attempt => self.lock_result(outcome),
            LockMsg::Pam(..) => {}
            LockMsg::Keyring(attempt) => {
                if self.lock.leaving.as_mut().is_some_and(|l| l.answered(attempt)) {
                    self.leave_go(false);
                }
            }
            LockMsg::Avatar(a) => {
                if let Some(a) = a {
                    crate::scene::keep(&mut self.lock.avatar, a);
                }
                self.lock.dirty = true;
            }
            LockMsg::PolkitAvatar(a) => {
                if let Some(d) = &mut self.polkit {
                    d.set_avatar(a);
                }
            }
            LockMsg::Art(url, art) => {
                if let (Some((u, made)), Some(art)) = (&mut self.lock.art, art)
                    && *u == url
                {
                    crate::scene::keep(made, art);
                }
                self.lock.dirty = true;
            }
            LockMsg::Backdrop(cut, ..) if cut != self.lock.depth_cut => {}
            LockMsg::Backdrop(_, b, front) => {
                let size = (b.pixmap.width(), b.pixmap.height());
                self.lock.backdrop.retain(|(m, _)| (m.pixmap.width(), m.pixmap.height()) != size);
                self.lock.backdrop.push((b, front));
                self.lock.dirty = true;
            }
            LockMsg::ActionEnded { action, at, cursor } => self.hot_corner_ended(&action, at, cursor),
        }
    }

    pub(super) fn logind_event(&mut self, event: Logind) {
        match event {
            Logind::Sleep(sleeping) => {
                // Waking from a real suspend with the lock up blanks it until
                // the next input: CLOCK_BOOTTIME
                // runs through a suspend and CLOCK_MONOTONIC does not. The
                // blank goes up before the machine sleeps, cut rather than
                // faded, so the frame the panel shows on wake is already black
                // and nothing on screen changes until a key or the pointer.
                if sleeping {
                    self.lock.slept_at = Some((boottime(), Instant::now()));
                    self.prepare_for_sleep(true);
                    if self.lock.session.is_some() {
                        self.lock.resume_guard = true;
                        self.lock.wake.jump(0.0);
                        self.lock.dirty = true;
                    }
                } else {
                    let slept = self.lock.slept_at.take().is_some_and(|(boot, mono)| (boottime() - boot) - mono.elapsed().as_secs_f64() > 3.0);
                    if self.lock.session.is_some() && !slept && self.lock.resume_guard {
                        self.lock.resume_guard = false;
                        self.lock.dirty = true;
                    }
                    self.prepare_for_sleep(false);
                }
            }
            Logind::Inhibiting(on) => self.lock.sleep.inhibiting = on,
            Logind::Monitoring(on) => self.lock.sleep.monitoring = on,
            Logind::Session(id) => {
                // A lock that went secure before the session was found, and a
                // hint left set by a shell that died locked.
                if id.is_some() {
                    self.locked_hint(self.lock.secure);
                }
                self.lock.logind = id;
            }
            Logind::Lock(true) => {
                crate::trace::logind_lock(true);
                if via_logind(self) {
                    let _ = self.raise_lock();
                } else if !self.lock.locked || self.lock_external() {
                    let _ = self.lock();
                }
            }
            // ext-session-lock takes an unlock only once the compositor has
            // said the session is locked.
            Logind::Lock(false) if self.lock.session.is_some() && self.lock.secure => {
                crate::trace::logind_lock(false);
                // A password check still running belongs to this lock: its
                // answer must not lift the next one.
                self.lock.attempt += 1;
                self.lock.checking = false;
                self.begin_unlock();
            }
            Logind::Lock(false) => eprintln!("lock: logind's Unlock with no secure lock of this shell's to lift"),
            Logind::Refused(why) => {
                if self.lock.session.is_some() {
                    self.lock.error = why;
                    self.lock.dirty = true;
                }
            }
        }
    }

    fn submit_password(&mut self) {
        if self.lock.checking {
            return;
        }
        let Some(tx) = self.lock.tx.clone() else { return };
        let password = self.lock.password.replace(buffer());
        self.lock.error.clear();
        self.lock.checking = true;
        self.lock.attempt += 1;
        self.lock.dirty = true;
        let attempt = self.lock.attempt;
        let prompter_slot = self.lock.prompter.clone();
        let spawned = std::thread::Builder::new().name("fs-lock-auth".into()).spawn(move || {
            let keyring_password = password.clone();
            let prompter = prompter_slot;
            let outcome = match crate::services::users::login() {
                Some(user) => pam::check(crate::install::LOCK_SERVICE, user, password),
                None => Outcome::StartFailed("no user".into()),
            };
            let unlocked = outcome == Outcome::Success;
            // Ahead of the answer, whose unlock drops a prompter not taken.
            if unlocked && let Some(p) = prompter.lock().unwrap_or_else(|e| e.into_inner()).take() {
                p.answer(keyring_password.clone());
            }
            let _ = tx.send(LockMsg::Pam(attempt, outcome));
            // After the lock has its answer, never before it (fs_auth::keyring).
            if unlocked {
                crate::trace::keyring(&keyring::unlock_login(&keyring_password, KEYRING_DEADLINE));
                let _ = tx.send(LockMsg::Keyring(attempt));
            }
        });
        if spawned.is_err() {
            self.lock.checking = false;
            self.lock.error = "PAM error".into();
            return;
        }
        self.arm_check_deadline(attempt);
    }

    /// A PAM module that never returns (one waiting on a daemon that is
    /// not answering) cannot hold the field: the check is dropped, its
    /// thread left to finish into an attempt nobody waits on, and the
    /// field asks again.
    fn arm_check_deadline(&mut self, attempt: u64) {
        let handle = &self.handle;
        if let Some(t) = self.lock.check_deadline.take() {
            handle.remove(t);
        }
        self.lock.check_deadline = handle
            .insert_source(Timer::from_duration(CHECK_DEADLINE), move |_, _, app: &mut App| {
                app.lock.check_deadline = None;
                if app.lock.checking && app.lock.attempt == attempt {
                    eprintln!("lock: pam gave no answer in {}s", CHECK_DEADLINE.as_secs());
                    app.lock.attempt += 1;
                    app.end_check();
                    app.lock.error = "The password check timed out, try again".into();
                }
                TimeoutAction::Drop
            })
            .ok();
    }

    /// The check is over. Idle time spent waiting on it does not blank the
    /// lock soon after the answer shows, so the idle watch starts again.
    fn end_check(&mut self) {
        self.lock.checking = false;
        self.lock.dirty = true;
        if let Some(t) = self.lock.check_deadline.take() {
            self.handle.remove(t);
        }
        self.lock.idle = false;
        if let Some(w) = self.lock.idle_watch.take() {
            w.destroy();
            self.watch_lock_idle();
        }
    }

    fn lock_result(&mut self, outcome: Outcome) {
        self.end_check();
        match outcome {
            Outcome::Success => match self.lock.sessions.as_ref().filter(|s| self.sessions_shown() && s.picked != s.running) {
                Some(s) => {
                    let s = s.list[s.picked].clone();
                    self.leave_for(&s);
                }
                None => self.begin_unlock(),
            },
            Outcome::Failed(_) => self.lock.error = "Wrong password".into(),
            Outcome::MaxTries(_) => self.lock.error = "Account locked".into(),
            Outcome::AccountUnavailable(why) => {
                eprintln!("lock: pam account: {why}");
                self.lock.error = "Account unavailable".into();
            }
            // The lock has no step to set a new password in.
            Outcome::NewPasswordRequired(why) => {
                eprintln!("lock: pam account: {why}");
                self.lock.error = "Password expired, change it on tty2".into();
            }
            Outcome::StartFailed(why) | Outcome::Error(why) => {
                eprintln!("lock: pam: {why}");
                self.lock.error = "PAM error".into();
            }
        }
    }

    /// PAM's success and logind's Unlock. Each output's last picture goes to
    /// a veil first (wayland/veil.rs), so the desktop comes in under it.
    fn begin_unlock(&mut self) {
        // logind's Unlock can come while a handover waits: the session stays.
        self.cancel_leave();
        if self.lock.unlocking {
            return;
        }
        let pictures: Vec<_> = self
            .lock
            .outs
            .iter_mut()
            .filter(|o| o.surface.mapped() && !o.saver)
            .map(|o| (o.output.clone(), std::mem::replace(&mut o.view.scene, crate::scene::Scene::new(1, 1))))
            .collect();
        self.lock.unlocking = true;
        if !self.hand_over(pictures) {
            self.finish_unlock();
        }
    }

    pub(super) fn lock_unlocking(&self) -> bool {
        self.lock.unlocking
    }

    /// The unlock itself, once the pictures are committed or the wait for
    /// them is over.
    pub(super) fn finish_unlock(&mut self) {
        self.lock.unlocking = false;
        self.cancel_leave();
        if let Some(session) = self.lock.session.take() {
            session.unlock();
            // The unlock reaches the compositor before the markers below go:
            // a shell killed between the two would leave a lock no restarted
            // shell takes back.
            if let Some(Err(err)) = self.lock.outs.first().and_then(|o| o.output.backend().upgrade()).map(|b| b.flush()) {
                eprintln!("lock: flushing the unlock: {err}");
            }
        }
        self.lock.outs.clear();
        if let Some(w) = self.lock.idle_watch.take() {
            w.destroy();
        }
        self.saver_unlocked();
        self.hot_corner_action_ended("lock");
        self.hot_corner_action_ended("screensaver");
        self.lock.locked = false;
        self.sync_agents();
        self.sync_shards();
        self.lock.secure = false;
        self.locked_hint(false);
        mark_held(false);
        self.lock.password = field();
        self.lock.error.clear();
        self.lock.armed.clear();
        if std::mem::take(&mut self.lock.login) {
            self.lock.splash.clear();
            self.lock.sessions = None;
            drop(self.lock.prompter.lock().unwrap_or_else(|e| e.into_inner()).take());
        }
        if let Some(t) = self.lock.clock.take() {
            self.handle.remove(t);
        }
        self.lift_handover();
    }

    /// What the now-playing block shows, if it shows.
    fn lock_media(&self) -> Option<crate::services::media::Active> {
        self.store.media.active().filter(|a| a.kind != crate::services::media::SourceKind::Stream)
    }

    /// Shutdown and Reboot, and Other user on the boot's lock.
    fn lock_buttons(&self) -> Vec<Button> {
        let mut buttons = vec![Button::SHUTDOWN, Button::REBOOT];
        if self.lock.login {
            buttons.push(Button::OtherUser);
        }
        buttons
    }

    /// The controls the keyboard walks past the field.
    fn lock_controls(&self) -> Vec<Control> {
        view::controls(self.sessions_shown(), self.lock_media().is_some(), &self.lock_buttons())
    }

    /// The transport's and the buttons' keys first (through the field's own
    /// key filter, over both), then
    /// the field's.
    fn transport_key(&mut self, event: &KeyEvent) -> bool {
        // The open session menu: Up and Down pick, Return or Escape close
        // it, and any other key closes it and goes on.
        if let Some(s) = self.lock.sessions.as_mut().filter(|s| s.menu) {
            let n = s.list.len();
            match event.keysym {
                Keysym::Up => s.picked = (s.picked + n - 1) % n,
                Keysym::Down => s.picked = (s.picked + 1) % n,
                Keysym::Return | Keysym::KP_Enter | Keysym::Escape => s.menu = false,
                _ => {
                    s.menu = false;
                    return self.transport_key(event);
                }
            }
            return true;
        }
        let controls = self.lock_controls();
        let key = match event.keysym {
            Keysym::Tab => TKey::Tab,
            Keysym::ISO_Left_Tab => TKey::Backtab,
            Keysym::Left => TKey::Left,
            Keysym::Right => TKey::Right,
            Keysym::Return | Keysym::KP_Enter => TKey::Enter,
            Keysym::Escape => TKey::Escape,
            Keysym::Shift_L | Keysym::Shift_R | Keysym::Control_L | Keysym::Control_R | Keysym::Alt_L | Keysym::Alt_R
            | Keysym::ISO_Level3_Shift | Keysym::Meta_L | Keysym::Meta_R | Keysym::Super_L | Keysym::Super_R | Keysym::Caps_Lock => TKey::Modifier,
            _ => TKey::Other,
        };
        let (taken, pressed) = self.lock.cursor.key(&controls, key);
        let button = match self.lock.cursor.on(&controls) {
            Some(Control::Button(b)) => Some(b),
            _ => None,
        };
        self.lock.armed.keep(button.as_ref());
        match pressed {
            Some(Control::Sessions) => {
                if let Some(s) = &mut self.lock.sessions {
                    s.menu = true;
                }
            }
            Some(Control::Button(b)) => {
                if !b.confirms() || self.lock.armed.press(b) {
                    self.lock_button(b);
                }
            }
            Some(Control::Previous) => self.store.media.previous(),
            Some(Control::PlayPause) => self.store.media.play_pause(),
            Some(Control::Next) => self.store.media.next(),
            None => {}
        }
        taken
    }

    /// A confirmed button. logind is asked without interactive
    /// authorization: no polkit agent can show over the lock.
    fn lock_button(&mut self, b: Button) {
        self.lock.error.clear();
        let rt = &self.runtime;
        eprintln!("lock: {} confirmed", b.id());
        match b {
            Button::Power(action) => {
                rt.service(move |ctx| {
                    let ui = ctx.publisher().clone();
                    ctx.spawn(async move {
                        let method = action.method();
                        match power::call_quiet(method).await {
                            Ok(()) => eprintln!("lock: {method} accepted"),
                            Err(err) => {
                                eprintln!("lock: {method}: {err}");
                                ui.send(Msg::Lock(Logind::Refused(format!("{} refused", b.label()))));
                            }
                        }
                    });
                });
            }
            Button::OtherUser => match self.lock.logind.clone() {
                Some(id) => rt.service(move |ctx| crate::services::session::terminate(ctx, id)),
                None => self.lock.error = "Could not end the session".into(),
            },
        }
    }

    /// A session lock is up, whatever its surfaces' state.
    pub(super) fn lock_session_up(&self) -> bool {
        self.lock.session.is_some()
    }

    /// Redraws for what the lock shows; a new wallpaper is decoded again.
    pub(super) fn lock_changed(&mut self, topic: Topic) {
        match topic {
            Topic::Wallpaper => {
                self.lock.backdrop.clear();
                self.load_lock_pictures();
            }
            Topic::Config => {
                if self.lock.login {
                    self.load_login_sessions();
                }
                if DepthCut::read(&self.store.config, "lock", Some(DepthCut::THRESHOLD)) != self.lock.depth_cut {
                    self.load_lock_backdrops();
                }
            }
            // A map written for the picture under the lock.
            Topic::Depth if self.store.wallpaper.latest().is_some_and(|p| self.store.depth.wrote(&p.path)) => self.load_lock_backdrops(),
            Topic::Media => {
                if self.lock_media().is_none() {
                    self.lock.cursor.clear();
                }
                self.load_lock_art();
            }
            _ => {}
        }
        self.lock.dirty = true;
    }

    /// The active track's cover, decoded on the pool when its URL changes.
    fn load_lock_art(&mut self) {
        let url = self.lock_media().map(|a| a.art_url).unwrap_or_default();
        if self.lock.art.as_ref().is_some_and(|(u, _)| *u == url) {
            return;
        }
        self.lock.art = Some((url.clone(), Vec::new()));
        if !url.starts_with("file://") && !url.starts_with("data:") {
            return;
        }
        let Some(tx) = self.lock.tx.clone() else { return };
        let size = login::picture_size(&self.store.theme.theme);
        for scale in self.store.display.scales.all() {
            let (url, tx) = (url.clone(), tx.clone());
            self.runtime.pool().submit(move || {
                let art = cover::read_local(&url).and_then(|bytes| cover::decode(&bytes, crate::scene::pixels_at(size, scale), 0.0)).map(|b| b.at(scale));
                let _ = tx.send(LockMsg::Art(url, art));
            });
        }
    }

    /// The clipboard's text into the password field. True while locked.
    pub(super) fn lock_paste(&mut self, text: &str) -> bool {
        if self.lock.session.is_none() {
            return false;
        }
        if !self.lock.checking && self.lock.password.paste(text) {
            self.lock.dirty = true;
        }
        true
    }

    /// Every key while locked is the lock's. True when it took the key.
    pub(super) fn lock_key(&mut self, event: &KeyEvent, repeat: bool) -> bool {
        if self.lock.session.is_none() {
            return false;
        }
        if self.lock.unlocking || self.lock.leaving.is_some() {
            return true;
        }
        // Repeats are timed on this loop, so a frame that holds back a
        // release types the key again behind the dots. Only editing keys
        // repeat on the password.
        if repeat && !matches!(event.keysym, Keysym::BackSpace | Keysym::Delete | Keysym::KP_Delete | Keysym::Left | Keysym::Right) {
            return true;
        }
        if self.lock.resume_guard {
            self.lock.resume_guard = false;
        }
        if self.saver.active {
            self.saver_input(None, SaverInput::Key);
            return true;
        }
        if self.transport_key(event) {
            self.lock.dirty = true;
            return true;
        }
        match event.keysym {
            Keysym::Return | Keysym::KP_Enter => self.submit_password(),
            Keysym::Escape => {
                self.lock.password = field();
                self.lock.error.clear();
            }
            // A secret field hands nothing out, so a paste is all that can
            // come back from it.
            sym if !self.lock.checking => {
                let out = self.lock.password.key(crate::input::field_key(sym), self.mods, event.utf8.as_deref());
                if out == field::Outcome::Paste {
                    clipboard::command(clipboard::Cmd::Paste);
                }
            }
            _ => {}
        }
        self.lock.dirty = true;
        true
    }

    pub(super) fn lock_owns(&self, surface: &WlSurface) -> bool {
        self.lock.outs.iter().any(|o| o.surface.layer.wl_surface() == surface)
    }

    pub(super) fn lock_frame(&mut self, surface: &WlSurface) {
        if let Some(o) = self.lock.outs.iter_mut().find(|o| o.surface.layer.wl_surface() == surface) {
            o.surface.landed(Instant::now());
            // No commit goes out while a callback is pending, so this one
            // is the black frame's own.
            if o.dark.is_some() {
                o.dark_landed = true;
            }
            o.starting_landed |= o.starting;
            self.lock.dirty = true;
        }
        if self.lock.leaving.is_some() {
            self.leave_go(false);
        }
    }

    /// The still each output's lock draws of the sculpture, at the clock
    /// the desktop's stopped on, made once per lock and size.
    fn lock_shards(&mut self) {
        if !crate::settings::WALLPAPER_ANIMATE.get(&self.store.config) {
            self.lock.shards.clear();
            return;
        }
        let devices: Vec<(i32, i32)> = self
            .lock
            .outs
            .iter()
            .filter(|o| o.surface.configured)
            .map(|o| (crate::render::scaled(o.view.scene.size.w, o.surface.scale()), crate::render::scaled(o.view.scene.size.h, o.surface.scale())))
            .filter(|&(w, h)| !self.lock.shards.iter().any(|b| (i32::from(b.pixmap.width()), i32::from(b.pixmap.height())) == (w, h)))
            .collect();
        if devices.is_empty() {
            return;
        }
        let word = self.shard_word();
        let theme = &self.store.theme.theme;
        let wanted = self.store.desktop();
        let base = self.store.wallpaper.latest().filter(|p| p.path == wanted).and_then(|p| crate::shards::mean(&p.bgra)).unwrap_or(theme.colors.get(ColorRole::Background));
        let look = crate::shards::Look::new(theme, base, word, (1.0 - view::SCRIM) as f32);
        let t = self.bars.heads.iter().find_map(|h| h.backdrop.as_ref()?.shards.as_ref().map(|s| s.t)).unwrap_or(0.0);
        let mut raster = crate::shards::Raster::new();
        for (w, h) in devices {
            let (Ok(bw), Ok(bh)) = (u16::try_from(w), u16::try_from(h)) else { continue };
            let pixmap = raster.still(bw, bh, t, &look);
            self.lock.shards.push(Bitmap { pixmap: std::sync::Arc::new(pixmap), density: 1.0 });
        }
    }

    /// An output of the boot's lock still owes its first frame: nothing
    /// else is drawn until it has gone out.
    pub(super) fn lock_splash_pending(&self) -> bool {
        self.lock.login && !self.lock.unlocking && self.lock.outs.iter().any(|o| !o.splashed)
    }

    fn present_splash(&mut self) {
        let qh = self.qh.clone();
        let mut first = false;
        for o in self.lock.outs.iter_mut().filter(|o| o.surface.configured && !o.splashed) {
            let k = o.surface.scale();
            // The picture decodes on a thread of its own, so the black frames
            // ahead of it never wait on it. With no picture coming the first
            // black frame is the splash.
            let coming = if self.lock.splash_taken { !self.lock.splash.is_empty() } else { splash_pending() };
            let zoomed = o.surface.callbacks() < ZOOMED_FRAMES && coming;
            if !zoomed && !std::mem::replace(&mut self.lock.splash_taken, true) {
                self.lock.splash = take_splash().into_iter().collect();
            }
            let commits = o.surface.commits();
            if zoomed {
                // One black pixel a frame: nothing to draw or copy, and its
                // damage keeps Hyprland drawing frames for the callbacks.
                o.surface.present_pixel((o.view.scene.size.w, o.view.scene.size.h), &self.pixels.black, &qh);
            } else {
                let picture = self.lock.splash.first().map(|b| b.clone().at(k));
                view::draw_splash(&mut o.view, picture.as_ref());
                o.surface.present(&mut o.view.scene, true, &qh);
            }
            // A callback still out holds the frame: the splash goes with
            // the next one.
            o.splashed = !zoomed && o.surface.commits() > commits;
            o.splash_scale = k;
            first |= commits == 0 && o.surface.commits() == 1;
        }
        if first {
            crate::trace::phase("login lock first commit");
        }
        if self.lock.splashed_at.is_none() && self.lock.outs.iter().any(|o| o.splashed) {
            crate::trace::phase("login lock splash");
            self.lock.splashed_at = Some(Instant::now());
            let _ = self.handle.insert_source(Timer::from_duration(BOOT_WAIT), |_, _, app: &mut App| {
                app.lock.dirty = true;
                TimeoutAction::Drop
            });
        }
        self.lock.dirty = true;
    }

    /// PrepareForShutdown (or its cancel) while this shell's lock is up:
    /// the lock fades itself, since the compositor draws no overlay over a
    /// session lock. False when there is no lock to fade.
    pub(super) fn lock_depart(&mut self, going: bool, ms: f64) -> bool {
        if self.lock.session.is_none() || (!going && !self.lock.departing) {
            return false;
        }
        self.lock.departing = going;
        for o in &mut self.lock.outs {
            (o.dark, o.dark_landed) = (None, false);
        }
        self.lock.depart.set(Instant::now(), if going { 0.0 } else { 1.0 }, ms);
        self.lock.dirty = true;
        true
    }

    /// Every output has shown the departure's black.
    pub(super) fn lock_departed(&self) -> bool {
        !self.lock.departing || self.lock.outs.iter().filter(|o| o.surface.configured).all(|o| o.dark_landed)
    }

    pub(super) fn present_lock(&mut self) {
        if self.lock.outs.is_empty() || !self.lock.dirty || self.lock.unlocking {
            return;
        }
        self.lock.dirty = false;
        if self.lock_splash_pending() {
            self.present_splash();
            return;
        }
        self.lock_shards();
        let now = Instant::now();
        let theme = &self.store.theme.theme;
        // The boot's lock enters once the splash has dissolved into its
        // backdrop, so the card never sits over the splash.
        let login = self.lock.login;
        let boot = login && self.lock.outs.iter().any(|o| o.surface.configured && !o.dissolved);
        let waited = self.lock.splashed_at.is_none_or(|at| now >= at + BOOT_WAIT);
        // The entrance: a fade that must
        // not overshoot and a rise that does, once the first output can draw.
        if !self.lock.entered && !boot && self.lock.outs.iter().any(|o| o.surface.configured) {
            self.lock.entered = true;
            self.lock.fade.jump(0.0);
            self.lock.fade.set(now, 1.0, Clock::Effects.ms(theme));
            self.lock.rise.jump(theme.space.section_gap);
            self.lock.rise.set(now, 0.0, Clock::Spatial.ms(theme));
        }
        let blanked = self.lock_blanked();
        let reveal = if theme.motion_enabled { theme.families().reveal } else { 0.0 };
        self.lock.wake.set(now, if blanked { 0.0 } else { 1.0 }, reveal);
        let departing = self.lock.departing || self.lock.depart.running(now);
        let entering = self.lock.fade.running(now) || self.lock.rise.running(now) || self.lock.wake.running(now) || departing;
        let dark = self.lock.departing && !self.lock.depart.running(now);
        let has_wallpaper = !self.store.desktop().is_empty();
        let leaving = self.lock.leaving.is_some();
        let busy = self.lock_busy();
        let prompt = view::prompt(self.lock.password.text(), self.lock.password.caret_chars());
        let prompt = match &busy {
            Some(busy) => prompt.checking(busy),
            None => prompt,
        };
        let shared = Shared {
            error: &self.lock.error,
            has_wallpaper,
            picture: self.store.wallpaper.latest().filter(|p| has_wallpaper && p.path == self.store.desktop()),
            enter: (self.lock.fade.value(now).clamp(0.0, 1.0) as f32, self.lock.rise.value(now)),
            blanked,
            wake: (self.lock.wake.value(now) * self.lock.depart.value(now)).clamp(0.0, 1.0) as f32,
            ..Shared::new(crate::services::users::name(), prompt)
        };
        let active = self.lock_media();
        let mpris = active.as_ref().and_then(|a| self.store.media.mpris.iter().find(|p| p.id == a.id));
        let arts = self.lock.art.as_ref().filter(|(u, _)| active.as_ref().is_some_and(|a| a.art_url == *u)).map(|(_, b)| b.as_slice());
        let shown = self.lock_buttons();
        let cursor = self.lock.cursor.on(&self.lock_controls());
        let mut shared = Shared {
            media: active.as_ref().map(|a| NowPlaying {
                title: &a.title,
                artist: &a.artist,
                playing: a.playing,
                can_previous: mpris.is_none_or(|p| p.can_previous),
                can_toggle: mpris.is_none_or(|p| p.can_toggle),
                can_next: mpris.is_none_or(|p| p.can_next),
                progress: (!a.length.is_zero()).then(|| a.position.as_secs_f64() / a.length.as_secs_f64()),
                art: None,
            }),
            buttons: Buttons { shown, armed: self.lock.armed.get().copied() },
            sessions: self.lock.sessions.as_ref().filter(|_| self.sessions_shown()).and_then(|s| {
                let menu = if s.menu { Menu::Sessions } else { Menu::Closed };
                login::Controls { sessions: &s.names, session: s.picked, users: &[], user: 0, menu }.chips(theme)
            }),
            cursor,
            ..shared
        };
        let qh = self.qh.clone();
        let saver = &mut self.saver;
        let going = self.lock.departing;
        let boot_ms = if theme.motion_enabled { dissolve::BOOT_MS * theme.motion_scale } else { 0.0 };
        for o in &mut self.lock.outs {
            if !o.surface.configured {
                continue;
            }
            let size = o.view.scene.size;
            let k = o.surface.scale();
            let device = (crate::render::scaled(size.w, k), crate::render::scaled(size.h, k));
            let backdrops = &self.lock.backdrop;
            let pair = backdrops.iter().find(|(b, _)| (i32::from(b.pixmap.width()), i32::from(b.pixmap.height())) == device).or(backdrops.last());
            shared.backdrop = pair.map(|(b, _)| b);
            shared.foreground = pair.and_then(|(_, f)| f.as_ref());
            shared.shards = self.lock.shards.iter().find(|b| (i32::from(b.pixmap.width()), i32::from(b.pixmap.height())) == device);
            shared.avatar = crate::scene::nearest(&self.lock.avatar, k);
            if login && !o.dissolved {
                // A scale the compositor sent after the splash went out (an
                // output whose rule lands after the lock is up): the splash
                // is drawn again at it, rather than held at the old one until
                // the dissolve.
                if o.dissolve.is_none() && o.splashed && o.splash_scale != k {
                    o.splashed = false;
                    self.lock.dirty = true;
                    continue;
                }
                // The splash stays as it went out until the backdrop is
                // made, or BOOT_WAIT has gone and the dark fallback is it.
                // The store is empty until state.json is read, after the
                // boot lock went up: no wallpaper before then is not none.
                if o.dissolve.is_none() && (shared.backdrop.is_some() || (self.store.state.loaded && !has_wallpaper) || waited)
                    && let Some(from) = o.surface.canvas_pixmap().or_else(|| o.splashed.then(|| dissolve::picture(&o.view.scene, k)))
                {
                    let to = dissolve::picture(&view::backdrop_scene(&shared, theme, (size.w, size.h)), k);
                    o.dissolve = Some(Dissolve::new(from, Some(to), boot_ms, now));
                }
                if let Some(d) = &mut o.dissolve {
                    let (done, commits) = (d.done(now), o.surface.commits());
                    let drawn = if o.surface.is_gpu() {
                        let device = o.surface.pixels();
                        d.scene(now, size, k, device).map(|scene| o.surface.present(scene, true, &qh)).is_some()
                    } else {
                        o.surface.present_pixels(size, |buf, px| d.draw(now, buf, px), &qh)
                    };
                    if !drawn || (done && o.surface.commits() > commits) {
                        (o.dissolve, o.dissolved) = (None, true);
                        o.view.scene.touch(size);
                        self.lock.dirty = true;
                    }
                }
                continue;
            }
            if let Some(m) = &mut shared.media {
                m.art = arts.and_then(|a| crate::scene::nearest(a, k));
            }
            // One renderer behind two scenes: a switch repaints all of it. A
            // departure fades the lock's own scene, the screensaver's too.
            if let Some(scene) = saver.lock_scene(&o.output, (size.w, size.h)).filter(|_| !going) {
                if !std::mem::replace(&mut o.saver, true) {
                    scene.touch(size);
                }
                // ttfx frames arrive faster than the output refreshes: each
                // commit waits for the last one's frame callback.
                let damaged = scene.has_damage();
                o.surface.present(scene, damaged, &qh);
                continue;
            }
            let (moving, report) = view::draw(&mut o.view, &shared, theme, &mut self.kit, now);
            let moving = moving || entering;
            if std::mem::replace(&mut o.saver, false) {
                o.view.scene.touch(size);
            }
            if let Some(report) = report.filter(|_| !o.name.is_empty() && !blanked) {
                self.lock.reports.insert(o.name.clone(), report);
            }
            let commits = o.surface.commits();
            o.surface.present(&mut o.view.scene, moving || (self.lock.departing && !o.dark_landed) || (leaving && !o.starting_landed), &qh);
            if dark && o.dark.is_none() && o.surface.commits() > commits {
                o.dark = Some(o.surface.commits());
            }
            o.starting |= leaving && o.surface.commits() > commits;
        }
    }

    /// `lock status`'s object (plus `beforeSleep`).
    pub fn lock_status(&self) -> Value {
        let external = self.lock_external();
        let mut state = if external {
            json!({"external": true, "locked": null, "secure": null, "authError": null, "blanked": null, "outputs": null})
        } else {
            let outputs = self.lock.reports.clone();
            json!({
                "external": false,
                "locked": self.lock.locked,
                "secure": self.lock.secure,
                "authError": self.lock.error,
                "blanked": self.lock_blanked(),
                "outputs": outputs,
                "boot": self.lock.login,
                "buttons": self.lock_buttons().iter().map(|b| b.id()).collect::<Vec<_>>(),
                "buttonCursor": match self.lock.cursor.on(&self.lock_controls()) {
                    Some(Control::Button(b)) => Some(b.id()),
                    Some(Control::Sessions) => Some("sessions"),
                    _ => None,
                },
                "sessions": self.lock.sessions.as_ref().filter(|_| self.sessions_shown()).map(|s| json!({
                    "ids": s.list.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(),
                    "running": s.list[s.running].id,
                    "picked": s.list[s.picked].id,
                    "menu": s.menu,
                })),
                "leavingFor": self.lock.leaving.as_ref().map(|l| l.session.id.as_str()),
                "busy": self.lock_busy(),
                "startingShown": self.lock.leaving.is_some() && self.lock_starting_shown(),
                "armed": self.lock.armed.get().copied().map(Button::id),
            })
        };
        let s = &self.lock.sleep;
        state["logindSession"] = self.lock.logind.clone().map_or(Value::Null, Value::String);
        state["beforeSleep"] = json!({
            "enabled": self.lock_before_sleep(),
            "monitoring": s.monitoring,
            "inhibiting": s.inhibiting,
            "last": s.last.as_ref().map_or(Value::Null, SleepRecord::json),
        });
        state
    }

    pub fn lock_before_sleep(&self) -> bool {
        crate::settings::LOCK_BEFORE_SLEEP.get(&self.store.config)
    }

    /// Lock, then let the delay
    /// inhibitor go once the lock is secure (or failed, or timed out).
    fn prepare_for_sleep(&mut self, sleeping: bool) {
        if !sleeping {
            self.lock.sleep.preparing = false;
            return;
        }
        if !self.lock_before_sleep() {
            self.runtime.service(|_| crate::services::sleep::release());
            return;
        }
        if self.lock.sleep.preparing {
            return;
        }
        self.lock.sleep.preparing = true;
        let result = if self.lock.locked && !self.lock_external() {
            SleepLock::Already
        } else {
            self.lock().map_or_else(SleepLock::Failed, |()| SleepLock::Locked)
        };
        self.lock.sleep.last = Some(SleepRecord { result, prepared_at: crate::runtime::now_ms(), released: None });
        self.lock.sleep.started = Some(Instant::now());
        self.check_sleep_release();
    }

    /// The sleep release, polled every 50ms until it answers.
    fn check_sleep_release(&mut self) {
        let Some(started) = self.lock.sleep.started else { return };
        let elapsed = started.elapsed().as_millis() as u64;
        let external = self.lock_external();
        let Some(record) = &self.lock.sleep.last else { return };
        // The blank set for the sleep is committed before the machine may go.
        let drawing = self.lock.dirty && !self.lock.outs.is_empty() && elapsed < 3000;
        let why = if drawing {
            None
        } else if matches!(record.result, SleepLock::Already) {
            Some(Release::Already)
        } else if external {
            (elapsed >= 1000).then_some(Release::External)
        } else if matches!(record.result, SleepLock::Failed(_)) {
            Some(Release::Failed)
        } else if self.lock.secure {
            Some(Release::Secure)
        } else if elapsed >= 3000 {
            Some(Release::Timeout)
        } else {
            None
        };
        let Some(why) = why else {
            let _ = self.handle.insert_source(Timer::from_duration(Duration::from_millis(50)), |_, _, app: &mut App| {
                app.check_sleep_release();
                TimeoutAction::Drop
            });
            return;
        };
        if matches!(why, Release::Failed | Release::Timeout) {
            eprintln!("LockService: letting suspend proceed without a lock: {} {}", why.as_str(), record.result.wire());
        }
        self.lock.sleep.started = None;
        if let Some(last) = &mut self.lock.sleep.last {
            last.released = Some((why, crate::runtime::now_ms()));
        }
        self.runtime.service(|_| crate::services::sleep::release());
    }
}

/// A typed secret's buffer, sized up front so typing never reallocates and
/// leaves an unwiped copy behind.
pub(crate) fn buffer() -> Zeroizing<String> {
    Zeroizing::new(String::with_capacity(256))
}

/// An empty masked field over a fresh [`buffer`].
pub(crate) fn field() -> Field<Zeroizing<String>> {
    Field::new(buffer()).secret()
}

/// Seconds on CLOCK_BOOTTIME.
fn boottime() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes one timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}


impl SessionLockHandler for App {
    fn locked(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        self.lock.secure = true;
        self.locked_hint(true);
        mark_held(true);
        eprintln!("lock: secure");
    }

    /// The compositor refused the lock or ended it (another locker holds
    /// the session): nothing of ours is on screen.
    fn finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        eprintln!("lock: finished by the compositor");
        self.lock.unlocking = false;
        // A compositor already asked to end may drop the lock on its way out;
        // the login script still wants the marker then.
        if !self.lock.leaving.as_ref().is_some_and(|l| l.exiting) {
            self.cancel_leave();
        }
        self.lift_handover();
        self.lock.session = None;
        self.lock.outs.clear();
        self.lock.locked = false;
        self.sync_agents();
        self.sync_shards();
        // A lock refused before it went secure (a restore the compositor
        // does not allow) leaves the predecessor's lock held, marker and all.
        if self.lock.secure {
            mark_held(false);
        }
        self.lock.secure = false;
        self.locked_hint(false);
        self.saver_rehost();
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: SessionLockSurface, configure: SessionLockSurfaceConfigure, _: u32) {
        let (w, h) = (configure.new_size.0 as i32, configure.new_size.1 as i32);
        let Some(o) = self.lock.outs.iter_mut().find(|o| o.surface.layer.wl_surface() == surface.wl_surface()) else { return };
        if self.lock.login && !o.surface.configured {
            crate::trace::phase("login lock configured");
        }
        // A boot lock's output taking its mode after the first frame (a
        // nested output does) shows the splash again at the new size, and
        // the dissolve starts over from it.
        if self.lock.login && !o.dissolved && o.splashed && (o.view.scene.size.w, o.view.scene.size.h) != (w, h) {
            (o.splashed, o.dissolve) = (false, None);
        }
        o.view.resize(w, h);
        o.surface.configure(w, h);
        let output = o.output.clone();
        self.saver_lock_configure(&output, w, h);
        self.lock.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaving(attempt: u64) -> Leaving {
        let session = Session { id: "hyprland-uwsm".into(), name: "Hyprland".into(), exec: "uwsm start hyprland.desktop".into(), desktops: "Hyprland".into() };
        Leaving { session, attempt, keyring: false, exiting: false }
    }

    #[test]
    fn a_handover_ends_the_compositor_once_its_keyring_and_label_are_in() {
        let mut l = leaving(3);
        assert!(!l.end(true), "no keyring answer yet");
        assert!(l.answered(3) && !l.answered(3), "one answer counts");
        assert!(!l.end(false), "the card's label not on screen yet");
        assert!(l.end(true) && !l.end(true), "then once");
        assert!(l.stayed(3));
        assert_eq!(l.deadline(3), None, "the deadline after the end does nothing");

        let mut l = leaving(3);
        assert_eq!(l.deadline(3), Some(true), "a keyring that never answers");
        assert!(l.end(true), "holds the handover up no longer than the deadline");
        let mut l = leaving(3);
        l.answered(3);
        assert_eq!(l.deadline(3), Some(false));
    }

    #[test]
    fn an_answer_or_timer_from_another_attempt_does_nothing() {
        let mut l = leaving(4);
        assert!(!l.answered(3) && l.deadline(3).is_none() && !l.end(true) && !l.stayed(3));
        l.answered(4);
        l.end(true);
        assert!(!l.stayed(5));
    }

    #[test]
    fn a_cancelled_handover_removes_its_marker_and_frees_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(crate::paths::LOGIN_SESSION_MARKER);
        std::fs::write(&marker, "XDG_SESSION_TYPE=wayland\nuwsm start hyprland.desktop\n").unwrap();
        let mut pending = Some(leaving(2));
        assert!(cancel_leave(&mut pending, Some(marker.clone())));
        assert!(pending.is_none() && !marker.exists());
        assert!(!cancel_leave(&mut pending, Some(marker)), "nothing left to cancel");
    }
}
