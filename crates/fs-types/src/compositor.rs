//! The compositor snapshot the backend publishes and every surface reads.
//! Window and workspace ids are opaque: minted by the backend that reported
//! them and taken apart only by that backend, never parsed, ordered or read
//! as numbers anywhere else.

use std::fmt;

use serde::Serialize;

use crate::IRect;

macro_rules! opaque_id {
    ($name:ident) => {
        /// Empty where there is none (nothing focused, no workspace).
        #[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new(id: impl Into<String>) -> Self {
                Self(id.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn is_empty(&self) -> bool {
                self.0.is_empty()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<String> for $name {
            fn from(id: String) -> Self {
                Self(id)
            }
        }

        impl From<&str> for $name {
            fn from(id: &str) -> Self {
                Self(id.to_owned())
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.0 == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.0 == *other
            }
        }
    };
}

opaque_id!(WindowId);
opaque_id!(WorkspaceId);

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub id: WorkspaceId,
    pub idx: i64,
    pub name: String,
    pub output: String,
    pub is_active: bool,
    pub is_focused: bool,
    pub is_urgent: bool,
    /// Its windows sit in a scrolling layout's columns, which reorder by
    /// moving a column rather than swapping two windows.
    pub columns: bool,
    /// The window the compositor holds in zen here, for a compositor that
    /// owns zen; the shell's own zen never sets it.
    #[serde(skip)]
    pub zen: Option<WindowId>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub id: WindowId,
    pub title: String,
    pub app_id: String,
    pub initial_class: String,
    pub initial_title: String,
    pub pid: i64,
    pub workspace_id: WorkspaceId,
    /// On an overlay workspace (a Hyprland special workspace, a Shoji
    /// overlay) rather than a place: never listed among the workspaces, never offered to switch to.
    #[serde(skip)]
    pub special: bool,
    /// The window's xdg-toplevel-tag, empty for none.
    #[serde(skip)]
    pub xdg_tag: String,
    /// It carries the compositor's own tag [`MAC_TAG`], which the shell puts
    /// on a Mac app's window that has no xdg tag to say so.
    #[serde(skip)]
    pub mac_tagged: bool,
    pub is_focused: bool,
    pub is_floating: bool,
    pub is_urgent: bool,
    /// Fullscreen in the compositor's own sense; maximized is not.
    #[serde(skip)]
    pub fullscreen: bool,
    #[serde(skip)]
    pub content: Content,
    pub rect: Option<IRect>,
}

/// What a window shows: the client's content type or a compositor rule's,
/// else what its app id names ([`Content::of`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Content {
    #[default]
    None,
    Photo,
    Video,
    Game,
}

impl Content {
    /// The wp-content-type name a compositor reports (`none`, `photo`,
    /// `video`, `game`); anything else is none.
    pub fn parse(name: &str) -> Content {
        match name {
            "photo" => Content::Photo,
            "video" => Content::Video,
            "game" => Content::Game,
            _ => Content::None,
        }
    }

    /// The compositor's word for a window where it has one, else what its
    /// app id or first class names: Wine's `steam_app_<id>`, `steam_proton`
    /// and `<program>.exe` are games, as is anything gamescope runs.
    pub fn of(reported: &str, app_id: &str, initial_class: &str) -> Content {
        match Content::parse(reported) {
            Content::None if is_game_class(app_id) || is_game_class(initial_class) => Content::Game,
            content => content,
        }
    }
}

fn is_game_class(class: &str) -> bool {
    let steam_app = class.strip_prefix("steam_app_").is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
    let exe = class.len() > 4 && class.is_char_boundary(class.len() - 4) && class[class.len() - 4..].eq_ignore_ascii_case(".exe");
    steam_app || exe || class == "steam_proton" || class == "gamescope"
}

/// The xdg-toplevel-tag atoll puts on every window of a Mac app.
pub const MAC_TAG: &str = "atoll";

impl Window {
    /// A Mac app's window, the only kind the menu bar and the `mac` submap
    /// are for.
    pub fn is_mac(&self) -> bool {
        self.xdg_tag == MAC_TAG
    }
}

/// One of the compositor's key binds, its sourced files and submaps already
/// expanded. `chord` is `mods` and `key` joined with `+`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bind {
    pub chord: String,
    pub mods: Vec<&'static str>,
    pub key: String,
    pub action: String,
    pub args: Vec<String>,
    pub title: String,
    pub submap: String,
    pub catchall: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compositor_word_wins_over_the_app_id() {
        assert_eq!(Content::of("video", "steam_app_1091500", ""), Content::Video);
        assert_eq!(Content::of("game", "foot", ""), Content::Game);
        assert_eq!(Content::of("photo", "", ""), Content::Photo);
    }

    #[test]
    fn steam_proton_and_gamescope_are_games() {
        assert_eq!(Content::of("none", "steam_app_1091500", ""), Content::Game);
        assert_eq!(Content::of("", "steam_proton", ""), Content::Game);
        assert_eq!(Content::of("", "fortniteclient-win64-shipping.exe", ""), Content::Game, "wine outside steam and epic");
        assert_eq!(Content::of("", "gamescope", ""), Content::Game);
        assert_eq!(Content::of("", "", "steam_app_42"), Content::Game, "the first class, for a game that renamed its window");
    }

    #[test]
    fn other_classes_are_not() {
        for class in ["steam", "steam_app_", "steam_app_default", "steam_app_12a", "Steam_App_1", ".exe", "foot", "mpv", ""] {
            assert_eq!(Content::of("none", class, ""), Content::None, "{class}");
        }
        assert_eq!(Content::of("bogus", "firefox", ""), Content::None);
    }
}
