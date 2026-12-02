//! `game status`: whether a game has the screen (`services/game.rs`), and
//! which.

use super::registry::{Function, Reply, Target, Type, Value};
use crate::wayland::App;

fn status(app: &mut App, _: &[Value]) -> Reply {
    Ok(crate::services::game::status(&app.store.compositor.snapshot))
}

pub fn target() -> Target<App> {
    Target { name: "game", reads_screen: false, functions: vec![Function { name: "status", params: &[], ret: Type::String, call: status }] }
}
