//! `screenshot`: the capture overlay opened, with or without Annotate,
//! the focused output at once, the overlay's keys and toolbar driven
//! headless, cancel, the status, the thumbnail's actions, the editor on a
//! file, the pinned pictures, and a long shot's start, finish and cancel.

use super::registry::{Function, Json, Reply, Target, Type, Value, ok};
use crate::surfaces::capture::picker::Scope;
use crate::wayland::capture_host as cap;
use crate::wayland::App;

const MODE: (&str, Type) = ("mode", Type::String);

fn open(app: &mut App, a: &[Value]) -> Reply {
    cap::open(app, Scope::parse(a[0].str())?, false).map(Json::String)
}

fn annotate(app: &mut App, a: &[Value]) -> Reply {
    cap::open(app, Scope::parse(a[0].str())?, true).map(Json::String)
}

fn full(app: &mut App, _: &[Value]) -> Reply {
    cap::full(app).map(Json::String)
}

fn key(app: &mut App, a: &[Value]) -> Reply {
    cap::key(app, a[0].str())?;
    ok()
}

fn tool(app: &mut App, a: &[Value]) -> Reply {
    cap::tool(app, a[0].str())?;
    ok()
}

fn cancel(app: &mut App, _: &[Value]) -> Reply {
    cap::cancel(app, "cancelled on demand")?;
    ok()
}

fn thumbnail(app: &mut App, a: &[Value]) -> Reply {
    app.thumb_act(a[0].str())?;
    ok()
}

fn edit(app: &mut App, a: &[Value]) -> Reply {
    crate::wayland::capture_edit::edit_file(app, a[0].str()).map(Json::String)
}

fn pin(app: &mut App, a: &[Value]) -> Reply {
    app.pin_file(a[0].str(), None).map(Json::String)
}

fn unpin(app: &mut App, a: &[Value]) -> Reply {
    let index = usize::try_from(a[0].int()).map_err(|_| format!("no pin {}", a[0].int()))?;
    app.pin_close(index)?;
    ok()
}

fn scroll(app: &mut App, a: &[Value]) -> Reply {
    crate::wayland::capture_scroll::act(app, a[0].str())?;
    ok()
}

fn status(app: &mut App, _: &[Value]) -> Reply {
    Ok(cap::status(app))
}

pub fn target() -> Target<App> {
    Target {
        name: "screenshot",
        reads_screen: true,
        functions: vec![
            Function { name: "open", params: &[MODE], ret: Type::String, call: open },
            Function { name: "annotate", params: &[MODE], ret: Type::String, call: annotate },
            Function { name: "full", params: &[], ret: Type::String, call: full },
            Function { name: "key", params: &[("name", Type::String)], ret: Type::String, call: key },
            Function { name: "tool", params: &[("name", Type::String)], ret: Type::String, call: tool },
            Function { name: "cancel", params: &[], ret: Type::String, call: cancel },
            Function { name: "status", params: &[], ret: Type::String, call: status },
            Function { name: "thumbnail", params: &[("action", Type::String)], ret: Type::String, call: thumbnail },
            Function { name: "edit", params: &[("path", Type::String)], ret: Type::String, call: edit },
            Function { name: "pin", params: &[("path", Type::String)], ret: Type::String, call: pin },
            Function { name: "unpin", params: &[("index", Type::Int)], ret: Type::String, call: unpin },
            Function { name: "scroll", params: &[("action", Type::String)], ret: Type::String, call: scroll },
        ],
    }
}
