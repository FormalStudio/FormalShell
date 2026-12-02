//! `org.freedesktop.ScreenSaver` on the session bus, the inhibit API Steam
//! and SDL use under XWayland. Every live cookie holds caffeinate's idle
//! inhibitor: this service keeps the cookie table and publishes its holders,
//! the UI thread holds the inhibitor while the toggle is on or any holder is
//! left. A client leaving the bus takes its cookies with it.
//! `SimulateUserActivity`, which Steam sends on controller input that never
//! reaches the compositor's seat, holds it for [`ACTIVITY_HOLD`] from the
//! latest call.
//!
//! The name is requested without replacing an owner: on a desktop whose own
//! daemon already serves it, the shell runs without it.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fs_dbus::{Owner, OwnerWatch};
use futures_lite::StreamExt;
use zbus::connection::Builder;
use zbus::message::Header;
use zbus::interface;

use super::caffeinate::{Diff, Holder};
use crate::runtime::{Ctx, Publisher};
use crate::store;

const BUS_NAME: &str = "org.freedesktop.ScreenSaver";
const PATHS: [&str; 2] = ["/org/freedesktop/ScreenSaver", "/ScreenSaver"];
pub const ACTIVITY_HOLD: Duration = Duration::from_secs(60);
const ACTIVITY_REASON: &str = "user activity";

/// The screensaver's own state for `GetActive`, written by the UI thread.
static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn set_active(active: bool) {
    ACTIVE.store(active, Ordering::Relaxed);
}

#[derive(Default)]
pub struct Cookies {
    last: u32,
    live: BTreeMap<u32, Holder>,
    /// The sender of the latest `SimulateUserActivity` while its hold lasts.
    activity: Option<String>,
}

impl Cookies {
    pub fn inhibit(&mut self, app: &str, reason: &str, sender: &str) -> u32 {
        loop {
            self.last = self.last.wrapping_add(1);
            if self.last != 0 && !self.live.contains_key(&self.last) {
                break;
            }
        }
        let holder = Holder { cookie: self.last, app: app.into(), reason: reason.into(), sender: sender.into() };
        self.live.insert(self.last, holder);
        self.last
    }

    pub fn uninhibit(&mut self, cookie: u32) -> bool {
        self.live.remove(&cookie).is_some()
    }

    pub fn release_sender(&mut self, sender: &str) -> bool {
        let before = self.live.len();
        self.live.retain(|_, h| h.sender != sender);
        self.live.len() != before
    }

    pub fn activity(&mut self, sender: Option<String>) -> bool {
        let changed = self.activity != sender;
        self.activity = sender;
        changed
    }

    pub fn holders(&self) -> Vec<Holder> {
        let activity = self.activity.iter().map(|sender| Holder { cookie: 0, app: String::new(), reason: ACTIVITY_REASON.into(), sender: sender.clone() });
        self.live.values().cloned().chain(activity).collect()
    }
}

struct Shared {
    cookies: Mutex<Cookies>,
    publisher: Publisher,
}

impl Shared {
    fn change(&self, f: impl FnOnce(&mut Cookies) -> bool) {
        let mut cookies = self.cookies.lock().unwrap();
        if f(&mut cookies) {
            self.publisher.publish(store::Diff::Caffeinate(Diff::Holders(cookies.holders())));
        }
    }
}

struct ScreenSaver {
    shared: Arc<Shared>,
    activity: async_channel::Sender<String>,
}

#[interface(name = "org.freedesktop.ScreenSaver")]
impl ScreenSaver {
    fn inhibit(&self, application_name: &str, reason_for_inhibit: &str, #[zbus(header)] header: Header<'_>) -> u32 {
        let sender = header.sender().map(|s| s.to_string()).unwrap_or_default();
        let mut cookie = 0;
        self.shared.change(|c| {
            cookie = c.inhibit(application_name, reason_for_inhibit, &sender);
            true
        });
        eprintln!("inhibit: {sender} {application_name:?} ({reason_for_inhibit:?}) took cookie {cookie}");
        cookie
    }

    fn un_inhibit(&self, cookie: u32) {
        self.shared.change(|c| c.uninhibit(cookie));
    }

    fn get_active(&self) -> bool {
        ACTIVE.load(Ordering::Relaxed)
    }

    fn simulate_user_activity(&self, #[zbus(header)] header: Header<'_>) {
        let _ = self.activity.try_send(header.sender().map(|s| s.to_string()).unwrap_or_default());
    }
}

/// Each call holds the inhibitor for [`ACTIVITY_HOLD`] from that call.
async fn hold_activity(shared: Arc<Shared>, calls: async_channel::Receiver<String>) {
    let mut until: Option<Instant> = None;
    loop {
        let next = match until {
            None => calls.recv().await.map(Some),
            Some(at) => {
                let call = async { calls.recv().await.map(Some) };
                let lapse = async {
                    async_io::Timer::at(at).await;
                    Ok(None)
                };
                futures_lite::future::or(call, lapse).await
            }
        };
        match next {
            Ok(Some(sender)) => {
                until = Some(Instant::now() + ACTIVITY_HOLD);
                shared.change(|c| c.activity(Some(sender)));
            }
            Ok(None) => {
                until = None;
                shared.change(|c| c.activity(None));
            }
            Err(_) => return,
        }
    }
}

pub fn start(ctx: &Ctx) {
    ctx.spawn(run(ctx.clone()));
}

async fn run(ctx: Ctx) {
    let shared = Arc::new(Shared { cookies: Mutex::new(Cookies::default()), publisher: ctx.publisher().clone() });
    let (activity, calls) = async_channel::unbounded();
    ctx.spawn(hold_activity(shared.clone(), calls));
    let built = async {
        let mut builder = Builder::session()?;
        for path in PATHS {
            builder = builder.serve_at(path, ScreenSaver { shared: shared.clone(), activity: activity.clone() })?;
        }
        builder.name(BUS_NAME)?.allow_name_replacements(false).replace_existing_names(false).build().await
    };
    let conn = match built.await {
        Ok(conn) => conn,
        Err(zbus::Error::NameTaken) => {
            eprintln!("inhibit: {BUS_NAME} is owned elsewhere, running without it");
            return;
        }
        Err(err) => {
            eprintln!("inhibit: {err}");
            return;
        }
    };
    let mut owners = match OwnerWatch::any(&conn).await {
        Ok(owners) => owners,
        Err(err) => return eprintln!("inhibit: NameOwnerChanged: {err}"),
    };
    while let Some(change) = owners.next().await {
        if change.owner == Owner::Gone && change.name.starts_with(':') {
            shared.change(|c| c.release_sender(&change.name));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issues_distinct_nonzero_cookies() {
        let mut c = Cookies::default();
        let a = c.inhibit("Steam", "game", ":1.5");
        let b = c.inhibit("SDL", "video", ":1.6");
        assert_ne!(a, 0);
        assert_ne!(a, b);
        assert_eq!(c.holders().len(), 2);
        assert_eq!(c.holders()[0].app, "Steam");
    }

    #[test]
    fn releases_one_cookie() {
        let mut c = Cookies::default();
        let a = c.inhibit("Steam", "game", ":1.5");
        let b = c.inhibit("Steam", "overlay", ":1.5");
        assert!(c.uninhibit(a));
        assert!(!c.uninhibit(a));
        assert_eq!(c.holders().iter().map(|h| h.cookie).collect::<Vec<_>>(), vec![b]);
    }

    #[test]
    fn releases_every_cookie_of_a_sender() {
        let mut c = Cookies::default();
        c.inhibit("Steam", "game", ":1.5");
        c.inhibit("Steam", "overlay", ":1.5");
        let kept = c.inhibit("mpv", "video", ":1.9");
        assert!(c.release_sender(":1.5"));
        assert!(!c.release_sender(":1.5"));
        assert_eq!(c.holders().iter().map(|h| h.cookie).collect::<Vec<_>>(), vec![kept]);
    }

    #[test]
    fn activity_holds_beside_the_cookies_until_cleared() {
        let mut c = Cookies::default();
        c.inhibit("Steam", "game", ":1.5");
        assert!(c.activity(Some(":1.7".into())));
        assert!(!c.activity(Some(":1.7".into())), "a repeat call changes nothing anyone reads");
        let held: Vec<(String, String)> = c.holders().into_iter().map(|h| (h.reason, h.sender)).collect();
        assert_eq!(held, [("game".into(), ":1.5".into()), (ACTIVITY_REASON.into(), ":1.7".into())]);
        assert!(c.activity(None));
        assert_eq!(c.holders().len(), 1);
    }

    #[test]
    fn wraps_past_live_cookies_and_zero() {
        let mut c = Cookies { last: u32::MAX - 1, live: BTreeMap::new(), activity: None };
        let a = c.inhibit("a", "", ":1.1");
        assert_eq!(a, u32::MAX);
        c.last = 0;
        c.live.insert(1, Holder { cookie: 1, app: "b".into(), reason: String::new(), sender: ":1.2".into() });
        assert_eq!(c.inhibit("c", "", ":1.3"), 2);
        c.last = u32::MAX - 1;
        assert_eq!(c.inhibit("d", "", ":1.4"), 3);
    }
}
