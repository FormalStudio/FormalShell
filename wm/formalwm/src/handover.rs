//! `binds.handOver`: one window is handed the Super chords while it has the
//! keyboard, and the binds on them are off the keys meanwhile. A window
//! holding a shortcuts inhibitor is handed every key the same way.

use formalwm_core::handover::{Reserved, Taken};
use fs_wm_proto as proto;
use shojiwm_rs::{ipc::ClientId, prelude::*};

use crate::engine::{Engine, enter};

struct Held {
    window: String,
    /// As the shell wrote them.
    chords: Vec<String>,
    reserved: Reserved,
    /// The connection that asked. The hand-over ends with it, so a shell
    /// that died over the window leaves no bind off the keys.
    client: ClientId,
}

#[derive(Default)]
pub struct HandOver {
    held: Option<Held>,
    /// The window the seat's keyboard is on.
    keyboard: Option<String>,
    /// What the keys were last bound without: `bind_keys` says.
    pub bound: Option<Taken>,
}

pub fn setup() {
    COMPOSITOR.event.on_keyboard_focus_change(|focus| {
        let window = focus.window_id.clone();
        enter(move |engine| {
            engine.handover.keyboard = window;
            engine.sync_handover();
        })
    });
}

impl Engine {
    /// What the window with the keyboard takes off the binds. The keyboard
    /// on a layer surface or the lock screen is on no window.
    pub fn taking(&self) -> Option<Taken> {
        let keyboard = self.handover.keyboard.as_deref();
        let handed = self
            .handover
            .held
            .as_ref()
            .filter(|held| keyboard == Some(held.window.as_str()))
            .map(|held| &held.reserved);
        let inhibiting = self
            .keyboard_window()
            .is_some_and(|win| win.handle.shortcuts_inhibited().get_untracked());
        let locked = COMPOSITOR.session.is_locked();
        Taken::of(handed, inhibiting, locked, self.overview.open)
    }

    fn keyboard_window(&self) -> Option<&crate::engine::Win> {
        self.windows.get(self.handover.keyboard.as_deref()?)
    }

    /// Binds the keys again when what the window takes changes.
    pub fn sync_handover(&mut self) {
        if self.taking() != self.handover.bound {
            self.bind_keys();
        }
        self.publish();
    }

    /// `toggle-shortcuts-inhibit`: the inhibitor of the window with the
    /// keyboard off, or on again. The compositor answers through the
    /// window's `shortcuts_inhibited`, which binds the keys again.
    pub fn toggle_shortcuts_inhibit(&self) {
        if let Some(win) = self.keyboard_window() {
            let on = win.handle.shortcuts_inhibited().get_untracked();
            win.handle.set_shortcuts_inhibited(!on);
        }
    }

    pub fn hand_over(
        &mut self,
        client: ClientId,
        request: proto::BindsHandOver,
    ) -> Result<(), String> {
        let window = match request.window.filter(|id| request.on && !id.is_empty()) {
            Some(id) => Some(self.resolve(&id)?),
            None => self.model.focused_window().cloned(),
        };
        self.handover.held = window.filter(|_| request.on).map(|window| Held {
            window,
            reserved: Reserved::new(&request.reserved),
            chords: request.reserved,
            client,
        });
        self.sync_handover();
        Ok(())
    }

    /// The hand-over ends when `gone` says its window or its connection is.
    fn end_handover(&mut self, gone: impl Fn(&Held) -> bool) {
        if self.handover.held.as_ref().is_some_and(gone) {
            self.handover.held = None;
            self.sync_handover();
        }
    }

    pub fn client_gone(&mut self, client: ClientId) {
        self.end_handover(|held| held.client == client);
    }

    pub fn window_gone(&mut self, id: &str) {
        self.end_handover(|held| held.window == id);
    }

    pub fn hand_over_state(&self) -> Option<proto::HandOver> {
        let held = self.handover.held.as_ref()?;
        Some(proto::HandOver {
            window: self.public(&held.window),
            reserved: held.chords.clone(),
            active: matches!(self.handover.bound, Some(Taken::HandOver(_))),
        })
    }
}
