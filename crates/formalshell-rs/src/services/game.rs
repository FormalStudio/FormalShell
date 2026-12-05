//! The game that has the screen: the focused window, fullscreen or covering
//! its output, whose content is a game. A function over the compositor's
//! snapshot rather than a slice of its own, read where it is needed (the
//! shell keeping quiet, caffeinate's holder, `game status`).

use fs_types::{Content, Window};
use serde_json::{Value, json};

use super::compositor::Snapshot;
use crate::store::Store;

pub struct Playing<'a> {
    pub window: &'a Window,
    pub output: &'a str,
}

pub fn playing(s: &Snapshot) -> Option<Playing<'_>> {
    let window = s.windows.iter().find(|w| w.id == s.focused_window_id && !s.focused_window_id.is_empty())?;
    let covers = s.covers.iter().find(|(_, id)| *id == window.id).map(|(output, _)| output.as_str());
    if window.content != Content::Game || !(window.fullscreen || covers.is_some()) {
        return None;
    }
    Some(Playing { window, output: covers.unwrap_or(&s.focused_output_name) })
}

impl Playing<'_> {
    /// What the owner knows the game by: its title, else its app id.
    pub fn name(&self) -> &str {
        if self.window.title.is_empty() { &self.window.app_id } else { &self.window.title }
    }
}

/// A game has the screen and `notifications.quietInGames` is on: an
/// arrival that is not critical files into pending with no toast, and no
/// Activity group gets a card. A layer surface committing over a
/// fullscreen game keeps the compositor off direct scanout, and the game's
/// frames stutter for as long as it does.
pub fn quiet(store: &Store) -> bool {
    crate::settings::QUIET_IN_GAMES.get(&store.config) && playing(&store.compositor.snapshot).is_some()
}

/// The IPC `status` reply.
pub fn status(s: &Snapshot) -> Value {
    match playing(s) {
        Some(p) => json!({"playing": true, "appId": p.window.app_id, "title": p.window.title, "output": p.output}),
        None => json!({"playing": false, "appId": "", "title": "", "output": ""}),
    }
}

#[cfg(test)]
mod tests {
    use fs_types::{IRect, WindowId};

    use super::*;

    fn snapshot(fullscreen: bool, content: Content, focused: &str) -> Snapshot {
        let game = Window {
            id: WindowId::new("g"),
            app_id: "steam_app_1".into(),
            title: "Hades".into(),
            fullscreen,
            content,
            rect: Some(IRect::new(0, 0, 1920, 1080)),
            ..Window::default()
        };
        let other = Window { id: WindowId::new("f"), app_id: "foot".into(), ..Window::default() };
        Snapshot {
            windows: vec![game, other],
            covers: if fullscreen { vec![("DP-1".into(), WindowId::new("g"))] } else { Vec::new() },
            focused_window_id: WindowId::new(focused),
            focused_output_name: "eDP-1".into(),
            ..Snapshot::default()
        }
    }

    #[test]
    fn a_focused_fullscreen_game_has_the_screen() {
        let s = snapshot(true, Content::Game, "g");
        let p = playing(&s).expect("playing");
        assert_eq!((p.name(), p.output), ("Hades", "DP-1"));
        assert_eq!(status(&s).to_string(), r#"{"playing":true,"appId":"steam_app_1","title":"Hades","output":"DP-1"}"#);
    }

    #[test]
    fn a_borderless_cover_counts_as_fullscreen() {
        let mut s = snapshot(false, Content::Game, "g");
        s.covers = vec![("DP-1".into(), WindowId::new("g"))];
        assert_eq!(playing(&s).map(|p| p.output), Some("DP-1"));
    }

    #[test]
    fn windowed_unfocused_or_not_a_game_has_not() {
        assert!(playing(&snapshot(false, Content::Game, "g")).is_none(), "windowed");
        assert!(playing(&snapshot(true, Content::Game, "f")).is_none(), "another window focused");
        assert!(playing(&snapshot(true, Content::Video, "g")).is_none(), "a fullscreen video");
        assert!(playing(&snapshot(true, Content::Game, "")).is_none(), "nothing focused");
        assert_eq!(status(&Snapshot::default()).to_string(), r#"{"playing":false,"appId":"","title":"","output":""}"#);
    }

    #[test]
    fn quiet_needs_a_game_and_the_setting() {
        let mut store = Store::default();
        assert!(!quiet(&store), "no game");
        store.compositor.snapshot = snapshot(true, Content::Game, "g");
        assert!(quiet(&store));
        let off = crate::services::config::Change { path: vec!["notifications".into(), "quietInGames".into()], value: Some(Value::Bool(false)) };
        store.config.apply(crate::services::config::Diff { changes: vec![off], ..Default::default() });
        assert!(!quiet(&store), "quietInGames off");
    }
}
