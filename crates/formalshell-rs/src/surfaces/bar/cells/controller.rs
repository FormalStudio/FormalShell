//! A gamepad icon and the connected controller's battery, gone from the
//! strip while no controller is connected. The level comes off UPower, so
//! the cell holds only the controller list, never the live readers.

use fs_chrome::bar::panels::PanelId;
use fs_types::Percent;

use crate::paint::Look;
use crate::services::wants::{Source, Want};
use crate::store::{Store, Topic};
use crate::surfaces::bar::cell::{Action, Button, Cell, Env, Part, Summary, View};

#[derive(Default, PartialEq)]
struct Read {
    connected: bool,
    level: Option<Percent>,
    tooltip: String,
    show_label: bool,
}

/// The shown controller's battery, none while UPower has no reading of it.
pub fn level(store: &Store) -> Option<Percent> {
    let supply = store.controller.active()?.device.supply.as_ref()?;
    store.power.supplies.get(supply).map(|s| s.level)
}

pub struct Controller {
    r: Read,
    _want: Want,
}

impl Controller {
    pub fn new() -> Self {
        Self { r: Read::default(), _want: Want::new(Source::Controller) }
    }
}

impl Cell for Controller {
    fn reads(&self) -> &'static [Topic] {
        &[Topic::Controller, Topic::Power, Topic::Config]
    }

    fn read(&mut self, env: &Env) -> bool {
        let pad = env.store.controller.active();
        let level = level(env.store);
        let r = Read {
            connected: pad.is_some(),
            level,
            tooltip: pad.map_or(String::new(), |p| {
                let battery = level.map_or(String::new(), |l| format!(" / {}%", l.as_percent()));
                format!("{}{battery}", p.device.name.to_uppercase())
            }),
            show_label: env.store.config.bool("bar.widgets.controller.showLabel").unwrap_or(true),
        };
        let changed = r != self.r;
        self.r = r;
        changed
    }

    fn view(&self, look: &Look) -> View {
        let r = &self.r;
        if !r.connected {
            return View::hidden();
        }
        let mut parts = vec![Part::icon("gamepad-2")];
        if r.show_label
            && let Some(level) = r.level
        {
            parts.push(Part::Label { text: format!("{}%", level.as_percent()), weight: None });
        }
        View::new(parts, look.xs).panel(PanelId::Controller).tooltip(r.tooltip.clone())
    }

    fn summary(&self) -> Option<Summary> {
        let r = &self.r;
        r.connected.then(|| Summary::new("gamepad-2", "Controller", r.level.map_or_else(|| "Connected".to_owned(), |l| format!("{}%", l.as_percent()))))
    }

    fn click(&mut self, _: Button, _: (f64, f64), _: &Env) -> Action {
        Action::Panel(PanelId::Controller)
    }
}
