//! `gpu.get`: the GPUs, the one drawing each output, and where each
//! window's buffers come from, with the windows on the wrong one picked out
//! for the shell to show.

use serde::Serialize;
use serde_json::Value;
use shojiwm_rs::prelude::*;

use crate::engine::ask;

pub const METHOD: &str = "gpu.get";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Integrated,
    Discrete,
    Unknown,
}

impl Kind {
    /// As ShojiWM tells them: Intel's and NVIDIA's drivers drive one kind
    /// each, and of two GPUs on another driver the firmware boots on the
    /// integrated one.
    pub fn of(driver: &str, boot_vga: Option<bool>) -> Self {
        match (driver, boot_vga) {
            ("i915" | "xe", _) => Self::Integrated,
            ("nvidia" | "nouveau", _) => Self::Discrete,
            (_, Some(true)) => Self::Integrated,
            (_, Some(false)) => Self::Discrete,
            (_, None) => Self::Unknown,
        }
    }
}

/// The vendor a driver belongs to, spelled as ShojiWM names a buffer's GPU.
fn vendor(driver: &str) -> &'static str {
    match driver {
        "i915" | "xe" => "intel",
        "amdgpu" | "radeon" => "amd",
        "nvidia" | "nvidia-drm" | "nouveau" => "nvidia",
        _ => "unknown",
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Gpu {
    pub node: String,
    pub driver: String,
    pub kind: Kind,
    /// ShojiWM's: `client-default`, `games` or `outputs only`.
    pub role: String,
    pub composites: bool,
    pub client_default: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputGpu {
    pub output: String,
    pub compositing_node: String,
}

/// What the compositor knows of a client.
#[derive(Clone, Debug, PartialEq)]
pub struct Client {
    pub pid: Option<i32>,
    pub game: bool,
    pub reason: String,
}

/// A window as the engine has it.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub id: String,
    pub app_id: String,
    pub pid: Option<i32>,
    pub x11: bool,
    /// `intel`, `amd`, `nvidia` or `unknown`; `None` for shared memory or
    /// no buffer yet.
    pub buffer_gpu: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowGpu {
    pub id: String,
    pub app_id: String,
    pub game: bool,
    pub reason: String,
    pub buffer_gpu: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub gpus: Vec<Gpu>,
    pub outputs: Vec<OutputGpu>,
    pub windows: Vec<WindowGpu>,
    /// Games whose buffers come from a GPU that is not the discrete one.
    pub games_off_discrete: Vec<String>,
    /// Other windows whose buffers come from the discrete GPU while another
    /// is the clients' default.
    pub apps_on_discrete: Vec<String>,
}

pub fn report(
    gpus: Vec<Gpu>,
    outputs: Vec<OutputGpu>,
    seen: &[Seen],
    clients: &[Client],
) -> Report {
    let windows: Vec<WindowGpu> = seen
        .iter()
        .map(|window| {
            let (game, reason) = if window.x11 {
                // Every X11 client shares the satellite's one connection,
                // which ShojiWM serves as a game.
                (true, "drawn through xwayland-satellite".to_owned())
            } else {
                match clients
                    .iter()
                    .find(|c| c.pid.is_some() && c.pid == window.pid)
                {
                    Some(client) => (client.game, client.reason.clone()),
                    None => (false, "no client of its pid".to_owned()),
                }
            };
            WindowGpu {
                id: window.id.clone(),
                app_id: window.app_id.clone(),
                game,
                reason,
                buffer_gpu: window.buffer_gpu.clone(),
            }
        })
        .collect();
    let discrete = gpus.iter().find(|gpu| gpu.kind == Kind::Discrete);
    let default = gpus.iter().find(|gpu| gpu.client_default);
    // A buffer names its GPU by vendor alone, so two GPUs of one vendor
    // cannot be told apart.
    let alone = |gpu: &Gpu| {
        gpus.iter()
            .filter(|other| vendor(&other.driver) == vendor(&gpu.driver))
            .count()
            == 1
    };
    let discrete_vendor = discrete
        .filter(|gpu| alone(gpu))
        .map(|gpu| vendor(&gpu.driver));
    let on = |window: &WindowGpu, vendor: &str| window.buffer_gpu.as_deref() == Some(vendor);
    let games_off_discrete = match discrete_vendor {
        Some(vendor) => windows
            .iter()
            .filter(|w| w.game && w.buffer_gpu.is_some() && !on(w, vendor))
            .map(|w| w.id.clone())
            .collect(),
        None => Vec::new(),
    };
    let apps_on_discrete = match (discrete_vendor, default) {
        (Some(vendor), Some(default)) if default.kind != Kind::Discrete => windows
            .iter()
            .filter(|w| !w.game && on(w, vendor))
            .map(|w| w.id.clone())
            .collect(),
        _ => Vec::new(),
    };
    Report {
        gpus,
        outputs,
        windows,
        games_off_discrete,
        apps_on_discrete,
    }
}

fn boot_vga(node: &str) -> Option<bool> {
    let name = node.rsplit('/').next()?;
    let text = std::fs::read_to_string(format!("/sys/class/drm/{name}/device/boot_vga")).ok()?;
    Some(text.trim() == "1")
}

pub fn get() -> Result<Value, String> {
    let shoji = COMPOSITOR.debug.gpu_report();
    let gpus = shoji
        .gpus
        .into_iter()
        .map(|gpu| Gpu {
            kind: Kind::of(&gpu.driver, boot_vga(&gpu.node)),
            client_default: gpu.role == "client-default",
            node: gpu.node,
            driver: gpu.driver,
            role: gpu.role,
            composites: gpu.composites,
        })
        .collect();
    let outputs = shoji
        .outputs
        .into_iter()
        .map(|output| OutputGpu {
            output: output.output,
            compositing_node: output.compositing_node,
        })
        .collect();
    let clients: Vec<Client> = shoji
        .clients
        .into_iter()
        .map(|client| Client {
            pid: client.pid,
            game: client.class.as_str() == "game",
            reason: client.reason,
        })
        .collect();
    let seen = ask(|engine| {
        Ok(engine
            .windows
            .iter()
            .map(|(id, win)| Seen {
                id: id.clone(),
                app_id: engine.model.window(id).map_or_else(
                    || win.handle.app_id().get_untracked().unwrap_or_default(),
                    |w| w.app_id.clone(),
                ),
                pid: win.handle.pid(),
                x11: win.handle.x11().get_untracked().is_some(),
                buffer_gpu: win.handle.buffer_gpu().map(str::to_owned),
            })
            .collect::<Vec<_>>())
    })?;
    serde_json::to_value(report(gpus, outputs, &seen, &clients)).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(node: &str, driver: &str, kind: Kind, role: &str) -> Gpu {
        Gpu {
            node: node.to_owned(),
            driver: driver.to_owned(),
            kind,
            role: role.to_owned(),
            composites: true,
            client_default: role == "client-default",
        }
    }

    fn hybrid() -> Vec<Gpu> {
        vec![
            gpu("card0", "i915", Kind::Integrated, "client-default"),
            gpu("card1", "nvidia", Kind::Discrete, "games"),
        ]
    }

    fn window(id: &str, pid: i32, x11: bool, buffer: Option<&str>) -> Seen {
        Seen {
            id: id.to_owned(),
            app_id: format!("app.{id}"),
            pid: Some(pid),
            x11,
            buffer_gpu: buffer.map(str::to_owned),
        }
    }

    fn client(pid: i32, game: bool) -> Client {
        Client {
            pid: Some(pid),
            game,
            reason: if game {
                "environment has SteamGameId"
            } else {
                "no game marker"
            }
            .to_owned(),
        }
    }

    #[test]
    fn a_driver_and_the_firmware_tell_the_kind() {
        assert_eq!(Kind::of("i915", None), Kind::Integrated);
        assert_eq!(Kind::of("nvidia", Some(true)), Kind::Discrete);
        assert_eq!(Kind::of("amdgpu", Some(false)), Kind::Discrete);
        assert_eq!(Kind::of("amdgpu", None), Kind::Unknown);
    }

    #[test]
    fn windows_on_the_wrong_gpu_are_picked_out() {
        let seen = [
            window("game", 10, false, Some("intel")),
            window("fine", 11, false, Some("nvidia")),
            window("browser", 12, false, Some("nvidia")),
            window("editor", 13, false, Some("intel")),
            window("x11", 99, true, Some("intel")),
            window("shm", 14, false, None),
            window("stranger", 15, false, Some("nvidia")),
        ];
        let clients = [
            client(10, true),
            client(11, true),
            client(12, false),
            client(13, false),
            client(14, true),
        ];
        let report = report(hybrid(), Vec::new(), &seen, &clients);
        assert_eq!(report.games_off_discrete, ["game", "x11"]);
        assert_eq!(report.apps_on_discrete, ["browser", "stranger"]);
        let x11 = &report.windows[4];
        assert!(x11.game && x11.reason.contains("xwayland-satellite"));
        assert_eq!(report.windows[6].reason, "no client of its pid");
    }

    #[test]
    fn with_the_discrete_gpu_the_default_no_app_is_on_the_wrong_one() {
        let gpus = vec![
            gpu("card0", "i915", Kind::Integrated, "outputs only"),
            gpu("card1", "nvidia", Kind::Discrete, "client-default"),
        ];
        let seen = [window("browser", 12, false, Some("nvidia"))];
        let report = report(gpus, Vec::new(), &seen, &[client(12, false)]);
        assert!(report.apps_on_discrete.is_empty());
    }

    #[test]
    fn two_gpus_of_one_vendor_or_one_gpu_flag_nothing() {
        let seen = [
            window("game", 10, false, Some("amd")),
            window("app", 12, false, Some("amd")),
        ];
        let clients = [client(10, true), client(12, false)];
        let amd = vec![
            gpu("card0", "amdgpu", Kind::Integrated, "client-default"),
            gpu("card1", "amdgpu", Kind::Discrete, "games"),
        ];
        let both = report(amd, Vec::new(), &seen, &clients);
        assert!(both.games_off_discrete.is_empty() && both.apps_on_discrete.is_empty());
        let one = vec![gpu("card0", "i915", Kind::Integrated, "client-default")];
        let alone = report(one, Vec::new(), &seen, &clients);
        assert!(alone.games_off_discrete.is_empty() && alone.apps_on_discrete.is_empty());
    }
}
