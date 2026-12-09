//! `$XDG_STATE_HOME/formalshell/state.json`, the runtime-mutable counterpart
//! to settings.json and the only file the shell writes. The service thread owns the working copy, applies
//! setters in the order they arrive, publishes what moved, and writes the file
//! once per burst of setters.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use async_io::Timer;
use fs_js::lenient;
use fs_menu::abbrev::Book;
use fs_menu::frecency::Record;
use fs_system::display::hdr;
use fs_theme::theme::Mode;
use serde::de::{DeserializeOwned, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::devices::earbuds;
use super::watch::Watch;
use super::{lights, overnight};
use crate::runtime::Ctx;
use crate::store;

/// Setters landing within this of each other share one write.
const DEBOUNCE: Duration = Duration::from_millis(20);

/// Every key of the file, declared once: its field, its type, the `Field`
/// that sets it, and its default where that is not the type's own. The file
/// names are the fields in camelCase.
macro_rules! keys {
    ($($(#[$doc:meta])* $field:ident: $ty:ty => $variant:ident $(= $default:expr)?,)*) => {
        #[derive(Clone, Debug, PartialEq, Serialize)]
        #[serde(rename_all = "camelCase")]
        pub struct Data {
            $($(#[$doc])* pub $field: $ty,)*
        }

        impl Default for Data {
            fn default() -> Self {
                Self { $($field: keys!(@default $($default)?),)* }
            }
        }

        /// The file as read: a key missing or of the wrong type is `None`,
        /// and takes its default.
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Read {
            $(#[serde(default, deserialize_with = "read_key")] $field: Option<$ty>,)*
        }

        impl From<Read> for Data {
            fn from(read: Read) -> Self {
                let default = Data::default();
                Self { $($field: read.$field.unwrap_or(default.$field),)* }
            }
        }

        /// One key of the file. Setters are lists of these so a pair that has
        /// to land together (a wallpaper and its mode) is one write.
        #[derive(Clone, Debug, PartialEq)]
        pub enum Field {
            $($variant($ty),)*
            /// A picker or IPC pick: a setter only, read against the slots as
            /// they are when it lands. Diffs carry the slots and
            /// `WallpaperColor`.
            Pick(Choice),
            /// One override at a dotted path, `None` dropping it: a setter
            /// only, applied onto the object as it is when it lands, so two
            /// quick edits never undo each other. Diffs carry the whole
            /// `Settings`.
            SettingKey(String, Option<Value>),
            /// One change to the controller's manual lights: a setter only,
            /// applied onto the record as it is when it lands, for the
            /// same reason. Diffs carry the whole `ControllerLights`.
            ControllerLight(fs_pad::lights::Edit),
        }

        impl Field {
            fn apply(self, data: &mut Data) {
                match self {
                    $(Field::$variant(v) => data.$field = v,)*
                    Field::Pick(choice) => data.pick(choice),
                    Field::SettingKey(path, v) => super::config::set_path(&mut data.settings, &path, v),
                    Field::ControllerLight(edit) => data.controller_lights.get_or_insert_default().edit(edit),
                }
            }
        }

        impl Data {
            /// The fields of `self` that differ from `old`.
            fn diff(&self, old: &Data) -> Diff {
                let mut moved = Vec::new();
                $(if self.$field != old.$field {
                    moved.push(Field::$variant(self.$field.clone()));
                })*
                Diff(moved)
            }
        }
    };
    (@default) => { Default::default() };
    (@default $default:expr) => { $default };
}

keys! {
    /// The light slot, and the picture for both modes while
    /// `wallpaper_dark` is empty.
    wallpaper: String => Wallpaper,
    wallpaper_dark: String => WallpaperDark,
    /// The picker's choice between a flat colour and the picture: a
    /// `#rrggbb`, `false` for the picture, null when it never chose.
    wallpaper_color: Value => WallpaperColor,
    mode: Mode => Mode,
    /// `{ mode, untilMs }` while a manual flip snoozes `theme.mode: "auto"`.
    mode_override: Value => ModeOverride,
    dnd: bool => Dnd,
    calendar_birth_year: i64 => CalendarBirthYear,
    calendar_life_expectancy: i64 => CalendarLifeExpectancy,
    clock_format: String => ClockFormat,
    /// Every pick's frecency record, keyed by subject id (`app:<desktop id>`,
    /// a node id, ...).
    picks: Vec<Record> => Picks,
    abbreviations: Option<Book> => Abbreviations,
    /// Subject ids pinned to the launcher's `Recent`, in pin order.
    recent_pinned: Vec<String> => RecentPinned,
    emoji_uses: Vec<Record> => EmojiUses,
    reminders: Value => Reminders = Value::Array(Vec::new()),
    /// The battery cell's label, over `bar.widgets.battery.showLabel`.
    battery_show_percent: Option<bool> => BatteryShowPercent,
    overnight: Option<overnight::Record> => Overnight,
    lights: Option<lights::Record> => Lights,
    /// The controller panel's manual lights, held on every pad while
    /// `manual` is set.
    controller_lights: Option<fs_pad::lights::Manual> => ControllerLights,
    hdr: Option<hdr::Wants> => Hdr,
    sidebar_collapsed: bool => SidebarCollapsed,
    /// The capture overlay's toggles (`services::capture::Prefs`).
    capture: Option<super::capture::Prefs> => Capture,
    /// The apps kept in the dock, desktop ids in dock order.
    dock_pins: Vec<String> => DockPins,
    /// Upper-case addresses.
    earbuds_faces: BTreeMap<String, earbuds::Face> => EarbudsFaces,
    /// The settings UI's overrides, a settings.json-shaped object the config
    /// service merges under settings.json.
    settings: Value => Settings = Value::Object(Map::new()),
}

/// A key of the wrong type reads as absent.
fn read_key<'de, D: Deserializer<'de>, T: Lenient>(d: D) -> Result<Option<T>, D::Error> {
    Ok(T::read(Value::deserialize(d)?))
}

/// How a key reads: whole, or a list or map entry by entry, so one bad
/// entry costs only itself. The records read each field the same way.
trait Lenient: Sized {
    fn read(value: Value) -> Option<Self>;
}

macro_rules! whole {
    ($($ty:ty),*) => {
        $(impl Lenient for $ty {
            fn read(value: Value) -> Option<Self> {
                serde_json::from_value(value).ok()
            }
        })*
    };
}

whole!(String, bool, i64, Value, Mode, overnight::Record, lights::Record, fs_pad::lights::Manual, super::capture::Prefs);

impl<T: DeserializeOwned> Lenient for Vec<T> {
    fn read(value: Value) -> Option<Self> {
        lenient::list(value)
    }
}

impl<T: DeserializeOwned> Lenient for BTreeMap<String, T> {
    fn read(value: Value) -> Option<Self> {
        lenient::map(value)
    }
}

impl<T: Lenient> Lenient for Option<T> {
    fn read(value: Value) -> Option<Self> {
        if value.is_null() { Some(None) } else { T::read(value).map(Some) }
    }
}

impl Lenient for Book {
    fn read(value: Value) -> Option<Self> {
        let Value::Object(mut book) = value else { return None };
        let mut take = |key: &str| book.remove(key).unwrap_or(Value::Null);
        let pinned = lenient::map(take("pinned")).unwrap_or_default();
        let learned = lenient::map::<Value>(take("learned")).unwrap_or_default();
        Some(Book { pinned, learned: learned.into_iter().filter_map(|(q, records)| Some((q, lenient::list(records)?))).collect() })
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Diff(pub Vec<Field>);

impl Data {
    fn set(&mut self, fields: Vec<Field>) -> Diff {
        let old = self.clone();
        for field in fields {
            field.apply(self);
        }
        self.diff(&old)
    }

    /// A slot pick under a colour, the sky or no picture at all fills both
    /// slots, so a stale picture never comes back under the other mode.
    /// Filing the light slot over a single first hands the old picture to
    /// the dark slot, which keeps showing it.
    fn pick(&mut self, choice: Choice) {
        let covered = self.wallpaper_color.is_string() || self.wallpaper.is_empty();
        match choice {
            Choice::Both(path) => (self.wallpaper, self.wallpaper_dark) = (path, String::new()),
            Choice::Pair(light, dark) => (self.wallpaper, self.wallpaper_dark) = (light, dark),
            Choice::Slot(_, path) if covered => (self.wallpaper, self.wallpaper_dark) = (path, String::new()),
            Choice::Slot(Mode::Light, path) => {
                if self.wallpaper_dark.is_empty() {
                    self.wallpaper_dark = std::mem::take(&mut self.wallpaper);
                }
                self.wallpaper = path;
            }
            Choice::Slot(Mode::Dark, path) => self.wallpaper_dark = path,
        }
        self.wallpaper_color = Value::Bool(false);
    }

    /// The picture `mode` shows: the dark slot in dark mode when it is set,
    /// else the light one.
    pub fn picture(&self, mode: Mode) -> &str {
        if mode == Mode::Dark && !self.wallpaper_dark.is_empty() { &self.wallpaper_dark } else { &self.wallpaper }
    }

    /// A key missing or of the wrong type takes its default, and a key the
    /// shell does not know is dropped on the next write.
    fn parse(text: &str) -> Result<Data, serde_json::Error> {
        let value: Value = serde_json::from_str(text)?;
        if !value.is_object() {
            return Ok(Data::default());
        }
        let mut data = Data::from(Read::deserialize(&value)?);
        if !data.reminders.is_array() {
            data.reminders = Data::default().reminders;
        }
        if !data.settings.is_object() {
            data.settings = Data::default().settings;
        }
        data.wallpaper_color = match data.wallpaper_color {
            Value::Bool(false) => Value::Bool(false),
            v => fs_theme::theme::wallpaper_color(&v).flatten().map_or(Value::Null, Value::from),
        };
        // `appLaunches` predates `picks`: read once into it as app subjects,
        // never written again.
        if !value.get("picks").is_some_and(Value::is_array)
            && let Some(launches) = value.get("appLaunches").filter(|v| v.is_array())
        {
            data.picks = lenient::list::<Record>(launches.clone())
                .unwrap_or_default()
                .into_iter()
                .map(|r| Record { id: if r.id.is_empty() { r.id } else { format!("app:{}", r.id) }, ..r })
                .collect();
        }
        Ok(data)
    }

    /// Four-space indent and sorted keys.
    fn to_text(&self) -> String {
        let mut doc = serde_json::to_value(self).expect("state.json's records serialize");
        sort_keys(&mut doc);
        let mut out = Vec::new();
        let format = serde_json::ser::PrettyFormatter::with_indent(b"    ");
        let mut ser = serde_json::Serializer::with_formatter(&mut out, format);
        doc.serialize(&mut ser).expect("a Value serializes");
        out.push(b'\n');
        String::from_utf8(out).expect("serde_json writes UTF-8")
    }
}

/// Every object's keys in order at every depth: serde_json keeps insertion
/// order once any crate in the build asks for `preserve_order`.
fn sort_keys(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.sort_keys();
            map.values_mut().for_each(sort_keys);
        }
        Value::Array(items) => items.iter_mut().for_each(sort_keys),
        _ => {}
    }
}

/// The store's slice.
#[derive(Default)]
pub struct State {
    pub data: Data,
    /// True once state.json has been read, or found absent.
    pub loaded: bool,
}

impl State {
    pub fn apply(&mut self, diff: Diff) -> bool {
        let mut changed = !self.loaded;
        self.loaded = true;
        let mut fields = diff.0;
        changed |= !fields.is_empty();
        for field in fields.drain(..) {
            field.apply(&mut self.data);
        }
        changed
    }
}

pub fn state_path() -> PathBuf {
    crate::paths::shell_state().join("state.json")
}

static SETTERS: OnceLock<async_channel::Sender<Vec<Field>>> = OnceLock::new();

/// Queues `fields` as one write. Callable from any thread; dropped before the
/// service has started.
pub fn set(fields: Vec<Field>) {
    if let Some(tx) = SETTERS.get() {
        let _ = tx.try_send(fields);
    }
}

/// What a wallpaper pick writes, `wallpaper` and `wallpaperDark` being
/// GNOME's `picture-uri` and `picture-uri-dark`.
#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    /// One picture for both modes, or a colour or the sky over both.
    Both(String),
    /// Light, then dark.
    Pair(String, String),
    /// One mode's slot, the other left as it is.
    Slot(Mode, String),
}

/// Mode goes first so a retheme the wallpaper change triggers already reads the
/// final mode. A flat or sky source sets the colour and keeps both slots
/// under it; a picture sets itself over any colour.
pub fn set_wallpaper(choice: Choice, mode: Option<Mode>) {
    set(wallpaper_fields(choice, mode));
}

fn wallpaper_fields(choice: Choice, mode: Option<Mode>) -> Vec<Field> {
    let mut fields = Vec::new();
    if let Some(mode) = mode {
        fields.push(Field::Mode(mode));
    }
    let path = match &choice {
        Choice::Both(path) | Choice::Slot(_, path) => Some(path.as_str()),
        Choice::Pair(..) => None,
    };
    let sky = path.filter(|p| *p == fs_theme::theme::SKY || super::wallpaper::sky(p).is_some()).map(|_| fs_theme::theme::SKY);
    match path.and_then(super::wallpaper::flat_hex).or(sky) {
        Some(hex) => fields.push(Field::WallpaperColor(hex.into())),
        None => fields.push(Field::Pick(choice)),
    }
    fields
}

/// What the service task and its watcher share. Both run on the one service
/// thread, so a `RefCell` is enough.
struct Shared {
    data: Data,
    /// A setter has been applied and its write has not finished: a read of
    /// the file now would roll the setter back.
    dirty: bool,
    /// The text of the last write, so the watch event our own rename raises
    /// reads as no change.
    written: Option<String>,
}

fn read(ctx: &Ctx, path: &Path) -> impl Future<Output = Option<Option<String>>> + use<> {
    let path = path.to_path_buf();
    ctx.pool().run(move || match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            eprintln!("State: failed to read state.json: {e}");
            None
        }
    })
}

pub fn start(ctx: &Ctx) {
    ctx.spawn(run(ctx.clone()));
}

async fn run(ctx: Ctx) {
    let path = state_path();
    let (tx, rx) = async_channel::unbounded::<Vec<Field>>();
    let _ = SETTERS.set(tx);

    let shared = Rc::new(RefCell::new(Shared { data: Data::default(), dirty: false, written: None }));

    // Absent file: write the defaults.
    let initial = read(&ctx, &path).await.flatten();
    let absent = initial.is_none();
    if let Some(text) = &initial {
        match Data::parse(text) {
            Ok(data) => shared.borrow_mut().data = data,
            Err(e) => eprintln!("State: failed to parse state.json: {e}"),
        }
        shared.borrow_mut().written = Some(text.clone());
    }
    let first = shared.borrow().data.diff(&Data::default());
    super::config::state_read(shared.borrow().data.settings.clone());
    ctx.publish(store::Diff::State(first));
    if absent {
        write(&ctx, &path, &shared).await;
    }

    ctx.spawn({
        let (ctx, path, shared) = (ctx.clone(), path.clone(), shared.clone());
        async move {
            let mut watch = match Watch::new(path.clone()) {
                Ok(watch) => watch,
                Err(e) => return eprintln!("State: no watch on {}: {e}", path.display()),
            };
            loop {
                watch.changed().await;
                let text = read(&ctx, &path).await.flatten();
                let mut shared = shared.borrow_mut();
                if shared.dirty || text.is_none() || text == shared.written {
                    continue;
                }
                let text = text.unwrap();
                match Data::parse(&text) {
                    Ok(next) => {
                        let diff = next.diff(&shared.data);
                        shared.data = next;
                        shared.written = Some(text);
                        if !diff.0.is_empty() {
                            hand_over(&diff);
                            ctx.publish(store::Diff::State(diff));
                        }
                    }
                    Err(e) => eprintln!("State: failed to parse state.json: {e}"),
                }
            }
        }
    });

    while let Ok(mut fields) = rx.recv().await {
        shared.borrow_mut().dirty = true;
        // Collect the burst before touching the file.
        Timer::after(DEBOUNCE).await;
        while let Ok(more) = rx.try_recv() {
            fields.extend(more);
        }
        let diff = shared.borrow_mut().data.set(fields);
        if !diff.0.is_empty() {
            hand_over(&diff);
            ctx.publish(store::Diff::State(diff));
            write(&ctx, &path, &shared).await;
        }
        shared.borrow_mut().dirty = false;
    }
}

/// Overrides that moved go to the config service, which resolves them.
fn hand_over(diff: &Diff) {
    for field in &diff.0 {
        if let Field::Settings(v) = field {
            super::config::overrides(v.clone());
        }
    }
}

async fn write(ctx: &Ctx, path: &Path, shared: &Rc<RefCell<Shared>>) {
    let text = shared.borrow().data.to_text();
    let target = path.to_path_buf();
    let body = text.clone();
    match ctx.pool().run(move || crate::paths::write_atomic(&target, &body)).await {
        Some(Ok(())) => shared.borrow_mut().written = Some(text),
        Some(Err(e)) => eprintln!("State: failed to write state.json: {e}"),
        None => eprintln!("State: the write of state.json panicked"),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn written_file_has_every_key_sorted_with_four_space_indent() {
        let text = Data::default().to_text();
        assert!(text.starts_with("{\n    \"abbreviations\": null,\n"), "{text}");
        assert!(text.ends_with("}\n"));
        let keys: Vec<String> = serde_json::from_str::<Map<String, Value>>(&text).unwrap().keys().cloned().collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted);
    }

    #[test]
    fn round_trip_keeps_every_field() {
        let data = Data::parse(FULL).unwrap();
        let default = serde_json::to_value(Data::default()).unwrap();
        let full = serde_json::to_value(&data).unwrap();
        for (key, value) in default.as_object().unwrap() {
            assert_ne!(&full[key], value, "FULL leaves {key} at its default");
        }
        assert_eq!(Data::parse(&data.to_text()).unwrap(), data);
    }

    /// Every key holding a record, written as the shell writes it.
    const FULL: &str = r#"{
    "abbreviations": {
        "learned": {
            "fx": [
                {
                    "count": 2,
                    "id": "app:foxtrot",
                    "lastMs": 1794159485000
                }
            ]
        },
        "pinned": {
            "fo": "app:foxtrot"
        }
    },
    "batteryShowPercent": false,
    "calendarBirthYear": 1990,
    "calendarLifeExpectancy": 80,
    "capture": {
        "annotate": true,
        "audio": "desktop",
        "color": "grape",
        "pointer": false,
        "timer": 3,
        "tool": "arrow",
        "width": 2
    },
    "clockFormat": "h:mm AP",
    "controllerLights": {
        "brightness": 200,
        "color": [
            255,
            32,
            64
        ],
        "guide": 120,
        "manual": true,
        "mic": "pulse",
        "players": [
            true,
            false,
            false,
            false,
            true
        ]
    },
    "dnd": true,
    "dockPins": [
        "org.atoll.Stub"
    ],
    "earbudsFaces": {
        "2C:BE:EE:65:A0:21": {
            "art": "b175_black",
            "name": "CMF Headphone Pro",
            "seen": 3
        }
    },
    "emojiUses": [
        {
            "count": 1,
            "id": "emoji.😿",
            "lastMs": 1794159492872
        }
    ],
    "hdr": {
        "DP-1": {
            "instance": "abc_1794159485_123",
            "prior": {
                "bitdepth": 8,
                "cm": "srgb",
                "sdrbrightness": 1.0,
                "sdrsaturation": 0.98
            }
        },
        "DP-2": {
            "note": "kept",
            "prior": {
                "cm": "wide",
                "sdrbrightness": 1
            }
        }
    },
    "lights": {
        "colour": "ff8000",
        "effect": "breathe",
        "onLevel": 3,
        "source": "custom"
    },
    "mode": "light",
    "modeOverride": {
        "mode": "dark",
        "untilMs": 1794200000000
    },
    "overnight": {
        "aura": true,
        "backlight": -1,
        "ddc": {
            "DP-2": 55.5,
            "HDMI-A-1": 70
        },
        "leds": {
            "input3::capslock": 1
        },
        "profile": 2,
        "since": 1794159485000
    },
    "picks": [
        {
            "count": 1,
            "id": "clipboard",
            "lastMs": 1794159485000
        },
        {
            "count": 1.5,
            "id": "emoji:😿",
            "lastMs": 1794159492872
        }
    ],
    "recentPinned": [
        "clipboard"
    ],
    "reminders": [
        {
            "dueAt": 1794159545000,
            "id": "1",
            "message": "tea",
            "setAt": 1794159485000
        }
    ],
    "settings": {
        "bar": {
            "style": "solid"
        }
    },
    "sidebarCollapsed": true,
    "wallpaper": "/w/light.png",
    "wallpaperColor": false,
    "wallpaperDark": "/w/dark.png"
}
"#;

    /// A whole file captured from an `--emoji` run.
    const CAPTURED: &str = r#"{
    "abbreviations": null,
    "batteryShowPercent": null,
    "calendarBirthYear": 0,
    "calendarLifeExpectancy": 0,
    "capture": null,
    "clockFormat": "",
    "controllerLights": null,
    "dnd": false,
    "dockPins": [],
    "earbudsFaces": {},
    "emojiUses": [
        {
            "count": 1,
            "id": "emoji.😿",
            "lastMs": 1794159492872
        }
    ],
    "hdr": null,
    "lights": null,
    "mode": "dark",
    "modeOverride": null,
    "overnight": null,
    "picks": [
        {
            "count": 1,
            "id": "clipboard",
            "lastMs": 1794159485000
        },
        {
            "count": 1,
            "id": "toggles",
            "lastMs": 1794159485000
        },
        {
            "count": 1,
            "id": "emoji:😿",
            "lastMs": 1794159492872
        }
    ],
    "recentPinned": [],
    "reminders": [],
    "settings": {},
    "sidebarCollapsed": false,
    "wallpaper": "",
    "wallpaperColor": null,
    "wallpaperDark": ""
}
"#;

    #[test]
    fn a_written_file_reads_back_and_writes_byte_for_byte() {
        for text in [FULL, CAPTURED] {
            assert_eq!(Data::parse(text).unwrap().to_text(), text);
        }
        assert_eq!(Data::default().to_text(), Data::parse(&Data::default().to_text()).unwrap().to_text());
    }

    #[test]
    fn a_bad_field_or_entry_costs_only_itself() {
        let d = Data::parse(
            r#"{
                "overnight": {"profile": "x", "backlight": 40, "leds": {"a": 1}},
                "hdr": {"x": 1, "DP-1": {"prior": {"cm": 3, "bitdepth": 10}}},
                "picks": [{"id": "a", "count": 1, "lastMs": 1}, 5, {"id": "b", "count": "x"}],
                "earbudsFaces": {"A": {"art": "x", "name": 4}, "B": 3},
                "abbreviations": {"pinned": {"a": "app:a", "b": 1}, "learned": {"q": [{"id": "app:a", "count": 1, "lastMs": 1}, 2], "r": 5}},
                "recentPinned": ["clipboard", 1]
            }"#,
        )
        .unwrap();
        let overnight = d.overnight.unwrap();
        assert_eq!((overnight.profile, overnight.backlight), (None, Some(40.into())));
        assert_eq!(overnight.leds.unwrap().len(), 1);
        let hdr = d.hdr.unwrap();
        assert_eq!(hdr.keys().collect::<Vec<_>>(), ["DP-1"]);
        assert_eq!(hdr["DP-1"].prior.as_ref().unwrap().bitdepth, Some(10.into()));
        assert_eq!(d.picks.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["a"]);
        assert_eq!(d.earbuds_faces.keys().collect::<Vec<_>>(), ["A"]);
        assert_eq!((d.earbuds_faces["A"].art.as_deref(), d.earbuds_faces["A"].name.as_deref()), (Some("x"), None));
        let book = d.abbreviations.unwrap();
        assert_eq!(book.pinned.keys().collect::<Vec<_>>(), ["a"]);
        assert_eq!(book.learned.keys().collect::<Vec<_>>(), ["q"]);
        assert_eq!(book.learned["q"].len(), 1);
        assert_eq!(d.recent_pinned, ["clipboard"]);
    }

    #[test]
    fn app_launches_are_read_once_into_picks() {
        let record = |id: &str, count: f64, last_ms: f64| Record { id: id.into(), count, last_ms };
        let d = Data::parse(r#"{"appLaunches":[{"id":"firefox","count":3,"lastMs":9}]}"#).unwrap();
        assert_eq!(d.picks, [record("app:firefox", 3.0, 9.0)]);
        assert!(!d.to_text().contains("appLaunches"));
        let both = Data::parse(r#"{"picks":[{"id":"wifi","count":1,"lastMs":1}],"appLaunches":[{"id":"x","count":1,"lastMs":1}]}"#).unwrap();
        assert_eq!(both.picks, [record("wifi", 1.0, 1.0)]);
    }

    #[test]
    fn unknown_keys_are_dropped_and_wrong_types_take_the_default() {
        let d = Data::parse(r#"{"future":1,"dnd":"yes","mode":"light","appLaunches":{"a":1},"calendarBirthYear":"x"}"#).unwrap();
        assert_eq!(d.mode, Mode::Light);
        assert_eq!(Data::parse(r#"{"mode":"sepia"}"#).unwrap().mode, Mode::Dark);
        assert!(!d.dnd);
        assert!(d.picks.is_empty());
        assert_eq!(d.calendar_birth_year, 0);
        assert!(!d.to_text().contains("future"));
    }

    #[test]
    fn a_non_object_file_is_all_defaults_and_bad_json_is_an_error() {
        assert_eq!(Data::parse("[]").unwrap(), Data::default());
        assert!(Data::parse("{").is_err());
    }

    #[test]
    fn set_reports_only_what_moved() {
        let mut data = Data::default();
        assert_eq!(data.set(vec![Field::Dnd(false), Field::Mode(Mode::Dark)]), Diff(vec![]));
        let diff = data.set(vec![Field::Dnd(true), Field::ClockFormat("x".into())]);
        assert_eq!(diff, Diff(vec![Field::Dnd(true), Field::ClockFormat("x".into())]));
    }

    #[test]
    fn store_slice_applies_diffs_and_flags_the_first_one() {
        let mut slice = State::default();
        assert!(slice.apply(Diff(vec![])), "the first diff is the load");
        assert!(!slice.apply(Diff(vec![])));
        assert!(slice.apply(Diff(vec![Field::Dnd(true)])));
        assert!(slice.data.dnd);
    }

    #[test]
    fn wallpaper_and_mode_land_mode_first() {
        let fields = wallpaper_fields(Choice::Slot(Mode::Light, "/w.png".into()), Some(Mode::Light));
        assert_eq!(fields.first(), Some(&Field::Mode(Mode::Light)));
        assert_eq!(fields.len(), 2);
        let mut data = Data { wallpaper: "/old.png".into(), ..Data::default() };
        data.set(fields);
        assert_eq!((data.mode, data.wallpaper.as_str()), (Mode::Light, "/w.png"));

        let mut data = Data::default();
        data.set(wallpaper_fields(Choice::Both("color:#ff8000".into()), None));
        assert_eq!(data.wallpaper_color, json!("#ff8000"));
        data.set(wallpaper_fields(Choice::Slot(Mode::Dark, "sky:-4".into()), None));
        assert_eq!(data.wallpaper_color, json!("sky"));
        data.set(wallpaper_fields(Choice::Pair("/l.png".into(), "/d.png".into()), None));
        assert_eq!((data.wallpaper.as_str(), data.wallpaper_dark.as_str(), &data.wallpaper_color), ("/l.png", "/d.png", &json!(false)));
    }

    /// (wallpaper, wallpaperDark, wallpaperColor) after `choice` lands on
    /// `before`.
    fn picked(before: (&str, &str, Value), choice: Choice) -> (String, String, Value) {
        let mut data = Data { wallpaper: before.0.into(), wallpaper_dark: before.1.into(), wallpaper_color: before.2, ..Data::default() };
        data.set(vec![Field::Pick(choice)]);
        (data.wallpaper, data.wallpaper_dark, data.wallpaper_color)
    }

    fn slots(light: &str, dark: &str) -> (String, String, Value) {
        (light.into(), dark.into(), json!(false))
    }

    #[test]
    fn a_pair_writes_both_slots() {
        assert_eq!(picked(("/a.png", "", json!(false)), Choice::Pair("/l.png".into(), "/d.png".into())), slots("/l.png", "/d.png"));
        assert_eq!(picked(("/a.png", "/b.png", json!("#ff8000")), Choice::Pair("/l.png".into(), "/d.png".into())), slots("/l.png", "/d.png"));
    }

    #[test]
    fn a_single_for_both_modes_empties_the_dark_slot() {
        assert_eq!(picked(("/l.png", "/d.png", json!(false)), Choice::Both("/w.png".into())), slots("/w.png", ""));
        assert_eq!(picked(("", "", Value::Null), Choice::Both("/w.png".into())), slots("/w.png", ""));
    }

    #[test]
    fn a_filed_single_writes_its_slot_alone() {
        assert_eq!(picked(("/l.png", "/d.png", json!(false)), Choice::Slot(Mode::Dark, "/n.png".into())), slots("/l.png", "/n.png"));
        assert_eq!(picked(("/l.png", "/d.png", json!(false)), Choice::Slot(Mode::Light, "/n.png".into())), slots("/n.png", "/d.png"));
        assert_eq!(picked(("/w.png", "", json!(false)), Choice::Slot(Mode::Dark, "/n.png".into())), slots("/w.png", "/n.png"));
    }

    #[test]
    fn filing_the_light_slot_over_a_single_keeps_it_in_the_dark_one() {
        assert_eq!(picked(("/w.png", "", json!(false)), Choice::Slot(Mode::Light, "/n.png".into())), slots("/n.png", "/w.png"));
        assert_eq!(picked(("/w.png", "", Value::Null), Choice::Slot(Mode::Light, "/n.png".into())), slots("/n.png", "/w.png"));
    }

    #[test]
    fn a_slot_pick_under_a_colour_the_sky_or_nothing_sets_both() {
        for color in [json!("#ff8000"), json!("sky")] {
            for half in [Mode::Light, Mode::Dark] {
                assert_eq!(picked(("/l.png", "/d.png", color.clone()), Choice::Slot(half, "/n.png".into())), slots("/n.png", ""));
            }
        }
        assert_eq!(picked(("", "", Value::Null), Choice::Slot(Mode::Dark, "/n.png".into())), slots("/n.png", ""));
    }

    #[test]
    fn the_sky_or_a_colour_keeps_both_slots_under_it() {
        let mut data = Data { wallpaper: "/l.png".into(), wallpaper_dark: "/d.png".into(), wallpaper_color: json!(false), ..Data::default() };
        let diff = data.set(vec![Field::WallpaperColor(json!("sky"))]);
        assert_eq!(diff, Diff(vec![Field::WallpaperColor(json!("sky"))]));
        assert_eq!((data.wallpaper.as_str(), data.wallpaper_dark.as_str()), ("/l.png", "/d.png"));
    }

    #[test]
    fn a_pick_reaches_the_diff_as_its_slots() {
        let mut data = Data { wallpaper: "/w.png".into(), wallpaper_color: json!(false), ..Data::default() };
        let diff = data.set(vec![Field::Pick(Choice::Pair("/l.png".into(), "/d.png".into()))]);
        assert_eq!(diff, Diff(vec![Field::Wallpaper("/l.png".into()), Field::WallpaperDark("/d.png".into())]));
    }

    #[test]
    fn a_wallpaper_colour_is_a_hex_a_name_or_false() {
        for (text, want) in [("\"#a1c8bc\"", json!("#a1c8bc")), ("false", json!(false)), ("\"Orange\"", json!("#ff8000")), ("\"sky\"", json!("sky")), ("\"#40248\"", Value::Null), ("true", Value::Null), ("3", Value::Null)] {
            let d = Data::parse(&format!(r#"{{"wallpaperColor":{text}}}"#)).unwrap();
            assert_eq!(d.wallpaper_color, want, "{text}");
        }
    }

    #[test]
    fn setting_keys_land_on_the_object_as_it_is() {
        let mut data = Data::default();
        let diff = data.set(vec![
            Field::SettingKey("bar.style".into(), Some(json!("solid"))),
            Field::SettingKey("layout".into(), Some(json!("sidebar"))),
            Field::SettingKey("bar.style".into(), None),
        ]);
        assert_eq!(diff, Diff(vec![Field::Settings(json!({"layout": "sidebar"}))]));
        assert_eq!(Data::parse(r#"{"settings":[1]}"#).unwrap().settings, json!({}));
    }

    #[test]
    fn controller_light_edits_landing_together_all_hold() {
        use fs_pad::lights::{Edit, Manual};
        let mut data = Data::default();
        let diff = data.set(vec![Field::ControllerLight(Edit::Manual(true)), Field::ControllerLight(Edit::Color([255, 0, 0]))]);
        let want = Manual { manual: true, color: [255, 0, 0], ..Manual::default() };
        assert_eq!(diff, Diff(vec![Field::ControllerLights(Some(want))]));
    }
}
