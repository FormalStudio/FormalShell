//! The games route: what Steam, the Epic Games Launcher and Heroic have
//! installed, read off their own files under the native and the Flatpak
//! homes, as app rows that launch through the store's URL. A game a desktop entry already launches is left
//! to that entry's row ([`launched_game`]), which keeps the user's picks of
//! it and its icon; the apps scan gives such an entry the game's window
//! class so its launch and its windows are still told.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;

use crate::node::{DesktopEntry, Entries, Entry, Kind, Node, Provider};

pub const GAMES_ROUTE: &str = "games";

const STEAM_FLATPAK: &str = "com.valvesoftware.Steam";
const HEROIC_FLATPAK: &str = "com.heroicgameslauncher.hgl";
/// The Epic Games Launcher for Linux's data directory under
/// `$XDG_DATA_HOME`.
const EPIC_DIR: &str = "com.epicgames.eglv2";

/// Steam's `StateFlags` bit for an app whose files are all on disk.
const FULLY_INSTALLED: u64 = 4;

/// Manifests Steam keeps for its own runtimes, which no one plays.
const TOOLS: [&str; 3] = ["Proton ", "Steam Linux Runtime", "Steamworks Common Redistributables"];

/// One installed game.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Game {
    /// Its row's desktop id: `steam_app_<appid>` (the class its window maps
    /// with), `epic_<artifact id>`, `heroic_<runner>_<app name>`.
    pub id: String,
    pub name: String,
    /// The store, as a row's title.
    pub store: &'static str,
    /// Unix seconds, 0 for never or unknown.
    pub last_played: i64,
    /// A themed icon to look up first, empty for none.
    pub icon_name: String,
    /// A picture file to fall back on, empty for none.
    pub image: String,
    pub argv: Vec<String>,
    /// The window class it maps with, empty where nothing says.
    pub class: String,
}

/// Where each store keeps its files.
#[derive(Clone, Debug)]
pub struct Homes {
    pub home: PathBuf,
    /// `$XDG_DATA_HOME`.
    pub data: PathBuf,
    /// `$XDG_CONFIG_HOME`.
    pub config: PathBuf,
}

/// What [`read_games`] found: whether any of the stores is installed at all,
/// and their games, most recently played first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameLibrary {
    pub installed: bool,
    pub games: Vec<Game>,
}

// Valve KeyValues

/// A KeyValues value: a string, or a block of pairs in file order.
#[derive(Clone, Debug, PartialEq)]
pub enum Kv {
    Str(String),
    Block(Vec<(String, Kv)>),
}

impl Kv {
    /// The first value under `key`, matched without case as Steam itself
    /// does.
    pub fn get(&self, key: &str) -> Option<&Kv> {
        match self {
            Kv::Block(pairs) => pairs.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v),
            Kv::Str(_) => None,
        }
    }

    pub fn str(&self) -> Option<&str> {
        match self {
            Kv::Str(s) => Some(s),
            Kv::Block(_) => None,
        }
    }

    pub fn pairs(&self) -> &[(String, Kv)] {
        match self {
            Kv::Block(pairs) => pairs,
            Kv::Str(_) => &[],
        }
    }
}

enum Token {
    Text(String),
    Open,
    Close,
}

fn tokens(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => out.push(Token::Open),
            '}' => out.push(Token::Close),
            '"' => {
                let mut s = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some('n') => s.push('\n'),
                            Some('t') => s.push('\t'),
                            Some(other) => s.push(other),
                            None => break,
                        },
                        c => s.push(c),
                    }
                }
                out.push(Token::Text(s));
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            // A platform conditional (`[$WIN32]`) says nothing a reader here uses.
            '[' => {
                for c in chars.by_ref() {
                    if c == ']' {
                        break;
                    }
                }
            }
            c if c.is_whitespace() => {}
            c => {
                let mut s = String::from(c);
                while let Some(&c) = chars.peek() {
                    if c.is_whitespace() || matches!(c, '"' | '{' | '}') {
                        break;
                    }
                    s.push(c);
                    chars.next();
                }
                out.push(Token::Text(s));
            }
        }
    }
    out
}

fn block(tokens: &mut std::iter::Peekable<std::vec::IntoIter<Token>>) -> Vec<(String, Kv)> {
    let mut pairs = Vec::new();
    while let Some(token) = tokens.next() {
        let key = match token {
            Token::Text(k) => k,
            Token::Close => break,
            Token::Open => {
                block(tokens);
                continue;
            }
        };
        match tokens.next() {
            Some(Token::Text(v)) => pairs.push((key, Kv::Str(v))),
            Some(Token::Open) => pairs.push((key, Kv::Block(block(tokens)))),
            Some(Token::Close) | None => break,
        }
    }
    pairs
}

/// Valve's KeyValues text (`libraryfolders.vdf`, `appmanifest_*.acf`) as
/// one block. A file cut short keeps what came before the cut.
pub fn parse_kv(text: &str) -> Kv {
    Kv::Block(block(&mut tokens(text).into_iter().peekable()))
}

// Steam

/// The library folders `libraryfolders.vdf` lists: each block's `path`, or
/// an older file's numbered keys.
pub fn library_paths(vdf: &str) -> Vec<String> {
    let kv = parse_kv(vdf);
    let Some(root) = kv.get("libraryfolders") else { return Vec::new() };
    root.pairs()
        .iter()
        .filter_map(|(k, v)| match v {
            Kv::Block(_) => v.get("path").and_then(Kv::str).map(str::to_owned),
            Kv::Str(path) if k.bytes().all(|b| b.is_ascii_digit()) => Some(path.clone()),
            Kv::Str(_) => None,
        })
        .filter(|p| !p.is_empty())
        .collect()
}

/// One `appmanifest_<id>.acf`.
#[derive(Clone, Debug, PartialEq)]
pub struct SteamApp {
    pub appid: u64,
    pub name: String,
    pub installed: bool,
    pub last_played: i64,
}

pub fn steam_app(acf: &str) -> Option<SteamApp> {
    let kv = parse_kv(acf);
    let app = kv.get("AppState")?;
    let field = |k: &str| app.get(k).and_then(Kv::str).unwrap_or_default();
    let appid = field("appid").parse().ok()?;
    let flags: u64 = field("StateFlags").parse().unwrap_or(0);
    Some(SteamApp {
        appid,
        name: field("name").to_owned(),
        installed: flags & FULLY_INSTALLED != 0,
        last_played: field("LastPlayed").parse().unwrap_or(0),
    })
}

/// Proton, the Steam Linux Runtimes and the redistributables.
pub fn is_tool(name: &str) -> bool {
    name.is_empty() || TOOLS.iter().any(|t| name.starts_with(t))
}

/// The client's small square icon in `librarycache/<id>/`, which Steam
/// names by its hash, else the header, else an older client's flat files.
fn steam_picture(root: &Path, appid: u64) -> String {
    let cache = root.join("appcache/librarycache");
    let dir = cache.join(appid.to_string());
    let hashed = std::fs::read_dir(&dir).ok().and_then(|entries| {
        let mut found: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
                p.extension().is_some_and(|e| e == "jpg") && stem.len() == 40 && stem.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .collect();
        found.sort();
        found.into_iter().next()
    });
    let fallbacks = [dir.join("header.jpg"), cache.join(format!("{appid}_icon.jpg")), cache.join(format!("{appid}_header.jpg"))];
    hashed.or_else(|| fallbacks.into_iter().find(|p| p.is_file())).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

fn steam_games(root: &Path, flatpak: bool, seen: &mut HashSet<String>, out: &mut Vec<Game>) {
    let vdf = std::fs::read_to_string(root.join("steamapps/libraryfolders.vdf")).unwrap_or_default();
    let mut libraries = vec![root.to_path_buf()];
    libraries.extend(library_paths(&vdf).into_iter().map(PathBuf::from));
    let mut walked = HashSet::new();
    for library in libraries {
        if !walked.insert(std::fs::canonicalize(&library).unwrap_or_else(|_| library.clone())) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(library.join("steamapps")) else { continue };
        let mut manifests: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("appmanifest_") && n.ends_with(".acf")))
            .collect();
        manifests.sort();
        for path in manifests {
            let Some(app) = std::fs::read_to_string(&path).ok().as_deref().and_then(steam_app) else { continue };
            if !app.installed || is_tool(&app.name) {
                continue;
            }
            let id = format!("steam_app_{}", app.appid);
            if !seen.insert(id.clone()) {
                continue;
            }
            let url = format!("steam://rungameid/{}", app.appid);
            let argv = if flatpak { vec!["flatpak".into(), "run".into(), STEAM_FLATPAK.into(), url] } else { vec!["steam".into(), url] };
            out.push(Game {
                name: app.name,
                store: "Steam",
                last_played: app.last_played,
                icon_name: format!("steam_icon_{}", app.appid),
                image: steam_picture(root, app.appid),
                argv,
                class: id.clone(),
                id,
            });
        }
    }
}

// The Epic Games Launcher

/// One installed game out of the launcher's `installations.jsonl`.
#[derive(Clone, Debug, PartialEq)]
pub struct EpicApp {
    pub namespace: String,
    pub item_id: String,
    pub artifact_id: String,
    pub title: String,
}

/// The launcher's `installations.jsonl` (a header line, then a record per
/// line appended on every change, the last per `installationId` standing)
/// and `cache/prod/catalog-cache.json` for titles: complete installs, DLC
/// and deleted ones left out, titled by the catalog else the artifact id.
pub fn epic_installed(journal: &str, catalog: &str) -> Vec<EpicApp> {
    let catalog: Value = serde_json::from_str(catalog).unwrap_or(Value::Null);
    let mut order: Vec<String> = Vec::new();
    let mut last: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for line in journal.lines() {
        let Ok(record) = serde_json::from_str::<Value>(line) else { continue };
        let Some(id) = record.get("installationId").and_then(Value::as_str).map(str::to_owned) else { continue };
        if !last.contains_key(&id) {
            order.push(id.clone());
        }
        last.insert(id, record);
    }
    let field = |r: &Value, k: &str| r.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
    order
        .iter()
        .filter_map(|id| last.get(id))
        .filter(|r| r.get("complete").and_then(Value::as_bool) == Some(true))
        .filter(|r| !r.get("deleted").and_then(Value::as_bool).unwrap_or(false))
        .filter(|r| field(r, "parentInstallationId").is_empty())
        .filter_map(|r| {
            let (namespace, item_id, artifact_id) = (field(r, "namespace"), field(r, "itemId"), field(r, "artifactId"));
            if namespace.is_empty() || item_id.is_empty() || artifact_id.is_empty() {
                return None;
            }
            let title = catalog
                .get("items")
                .and_then(|items| items.get(&item_id))
                .and_then(|i| i.get("item"))
                .and_then(|i| i.get("title"))
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .map_or_else(|| artifact_id.clone(), str::to_owned);
            Some(EpicApp { namespace, item_id, artifact_id, title })
        })
        .collect()
}

/// The launcher's deep link that launches a game, as its own launch logs
/// read it (`launch source=deep_link`).
pub fn epic_url(app: &EpicApp) -> String {
    let enc = |s: &str| utf8_percent_encode(s, NON_ALPHANUMERIC).to_string();
    format!("com.epicgames.launcher://apps/{}%3A{}%3A{}?action=launch&silent=true", enc(&app.namespace), enc(&app.item_id), enc(&app.artifact_id))
}

/// Its pictures are remote URLs only, so a row draws the route's icon.
fn epic_games(root: &Path, seen: &mut HashSet<String>, out: &mut Vec<Game>) {
    let read = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap_or_default();
    for app in epic_installed(&read("installations.jsonl"), &read("cache/prod/catalog-cache.json")) {
        let id = format!("epic_{}", app.artifact_id);
        if !seen.insert(id.clone()) {
            continue;
        }
        out.push(Game { id, store: "Epic Games", argv: vec!["xdg-open".into(), epic_url(&app)], name: app.title, ..Game::default() });
    }
}

// Heroic

/// Heroic's launch URL for a game of `runner` (`legendary`, `gog`).
pub fn heroic_url(runner: &str, app: &str) -> String {
    format!("heroic://launch?appName={}&runner={}", utf8_percent_encode(app, NON_ALPHANUMERIC), utf8_percent_encode(runner, NON_ALPHANUMERIC))
}

/// Epic games out of `legendaryConfig/legendary/installed.json`, an object
/// keyed by app name: `(app name, title)`, DLC left out.
pub fn legendary_installed(json: &str) -> Vec<(String, String)> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(json) else { return Vec::new() };
    map.iter()
        .filter(|(_, v)| !v.get("is_dlc").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|(k, v)| {
            let app = v.get("app_name").and_then(Value::as_str).unwrap_or(k);
            let title = v.get("title").and_then(Value::as_str)?;
            Some((app.to_owned(), title.to_owned()))
        })
        .collect()
}

/// GOG games out of `gog_store/installed.json` (`{"installed": [{appName,
/// is_dlc, ...}]}`, which carries no title) and the titles in
/// `store_cache/gog_library.json` (`{"games": [{app_name, title, ...}]}`),
/// as Heroic's GOG store writes both. A game with no title known is left
/// out.
pub fn gog_installed(installed: &str, library: &str) -> Vec<(String, String)> {
    let installed: Value = serde_json::from_str(installed).unwrap_or(Value::Null);
    let library: Value = serde_json::from_str(library).unwrap_or(Value::Null);
    let titles = library.get("games").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let title = |app: &str| {
        titles.iter().find(|g| g.get("app_name").and_then(Value::as_str) == Some(app)).and_then(|g| g.get("title")).and_then(Value::as_str)
    };
    installed
        .get("installed")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|g| !g.get("is_dlc").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|g| {
            let app = g.get("appName").and_then(Value::as_str)?;
            Some((app.to_owned(), title(app)?.to_owned()))
        })
        .collect()
}

/// A game the Epic launcher already lists (by title) is left to it.
fn heroic_games(root: &Path, epic_titles: &HashSet<String>, seen: &mut HashSet<String>, out: &mut Vec<Game>) {
    let read = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap_or_default();
    let epic = legendary_installed(&read("legendaryConfig/legendary/installed.json")).into_iter().map(|g| ("legendary", "Epic Games", g));
    let gog = gog_installed(&read("gog_store/installed.json"), &read("store_cache/gog_library.json")).into_iter().map(|g| ("gog", "GOG", g));
    for (runner, store, (app, title)) in epic.chain(gog) {
        let id = format!("heroic_{runner}_{app}");
        if epic_titles.contains(&title.to_lowercase()) || !seen.insert(id.clone()) {
            continue;
        }
        let image = ["jpg", "png", "webp"]
            .iter()
            .map(|ext| root.join("icons").join(format!("{app}.{ext}")))
            .find(|p| p.is_file())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        out.push(Game { id, name: title, store, image, argv: vec!["xdg-open".into(), heroic_url(runner, &app)], ..Game::default() });
    }
}

/// Every installed game Steam, the Epic launcher and Heroic list, native
/// homes before Flatpak ones, a game listed once: one both the Epic
/// launcher and Heroic list is the launcher's.
pub fn read_games(h: &Homes) -> GameLibrary {
    let mut found = GameLibrary::default();
    let mut seen = HashSet::new();
    let mut roots = HashSet::new();
    let mut fresh = |p: &Path| p.is_dir() && roots.insert(std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
    let steam = [
        (h.data.join("Steam"), false),
        (h.home.join(".local/share/Steam"), false),
        (h.home.join(".steam/steam"), false),
        (h.home.join(".var/app").join(STEAM_FLATPAK).join(".local/share/Steam"), true),
    ];
    for (root, flatpak) in steam {
        if fresh(&root.join("steamapps")) {
            found.installed = true;
            steam_games(&root, flatpak, &mut seen, &mut found.games);
        }
    }
    let epic_first = found.games.len();
    for root in [h.data.join(EPIC_DIR), h.home.join(".local/share").join(EPIC_DIR)] {
        if fresh(&root) {
            found.installed = true;
            epic_games(&root, &mut seen, &mut found.games);
        }
    }
    let epic_titles: HashSet<String> = found.games[epic_first..].iter().map(|g| g.name.to_lowercase()).collect();
    let heroic = [h.config.join("heroic"), h.home.join(".config/heroic"), h.home.join(".var/app").join(HEROIC_FLATPAK).join("config/heroic")];
    for root in heroic {
        if fresh(&root) {
            found.installed = true;
            heroic_games(&root, &epic_titles, &mut seen, &mut found.games);
        }
    }
    found.games.sort_by(|a, b| b.last_played.cmp(&a.last_played).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    found
}

/// The game a desktop entry's Exec launches: a Steam shortcut's
/// `steam://rungameid/<id>`, an Epic one's `com.epicgames.launcher://apps/`
/// link, a Heroic one's `heroic://launch` URL, as the game's own row id.
pub fn launched_game(argv: &[String]) -> Option<String> {
    argv.iter().find_map(|arg| {
        if let Some(rest) = arg.split("steam://rungameid/").nth(1) {
            let id: String = rest.chars().take_while(char::is_ascii_digit).collect();
            return (!id.is_empty()).then(|| format!("steam_app_{id}"));
        }
        if let Some(rest) = arg.split("com.epicgames.launcher://apps/").nth(1) {
            let app = percent_encoding::percent_decode_str(rest.split('?').next().unwrap_or_default()).decode_utf8_lossy().into_owned();
            let artifact = app.rsplit(':').next().filter(|a| !a.is_empty() && app.contains(':'))?;
            return Some(format!("epic_{artifact}"));
        }
        let rest = arg.split("heroic://launch").nth(1)?;
        let (runner, app) = match rest.strip_prefix('?') {
            Some(query) => {
                let param = |name: &str| {
                    query.split('&').find_map(|kv| kv.strip_prefix(name)?.strip_prefix('=')).map(|v| percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned())
                };
                (param("runner")?, param("appName")?)
            }
            None => {
                let mut parts = rest.trim_matches('/').rsplitn(2, '/');
                let app = parts.next()?.to_owned();
                (parts.next()?.to_owned(), app)
            }
        };
        Some(format!("heroic_{runner}_{app}"))
    })
}

/// The route's entry, while a store is installed.
pub fn games_entries(installed: bool) -> Entries {
    let mut out = Entries::new();
    if installed {
        let entry = Entry {
            provider: Some(Provider::Games),
            prompt: Some("Search games".into()),
            ..Entry::labelled("Games").with_icon_name("gamepad-2").with_aliases(&["steam", "heroic", "epic", "gog", "play"])
        };
        out.insert(GAMES_ROUTE.into(), entry);
    }
    out
}

/// One app row per game, most recently played first. `resolve_icon` maps a
/// themed name to a file, "" for none; a game with neither that nor its
/// own picture draws the route's icon.
pub fn games_rows(games: &[Game], skip: &HashSet<String>, resolve_icon: &dyn Fn(&str) -> String) -> Vec<Node> {
    let mut rows: Vec<Node> = games
        .iter()
        .filter(|g| !skip.contains(&g.id))
        .map(|g| {
            let themed = if g.icon_name.is_empty() { String::new() } else { resolve_icon(&g.icon_name) };
            let icon_source = if themed.is_empty() { g.image.clone() } else { themed };
            Node {
                title: g.store.to_owned(),
                icon_name: if icon_source.is_empty() { "gamepad-2".into() } else { String::new() },
                icon_source,
                entry: Some(DesktopEntry { id: g.id.clone(), name: g.name.clone(), startup_class: g.class.clone(), ..DesktopEntry::default() }),
                ..Node::new(format!("{GAMES_ROUTE}.{}", g.id), g.name.clone(), Kind::App)
            }
        })
        .collect();
    if rows.is_empty() {
        rows.push(Node { local_only: true, ..Node::new(format!("{GAMES_ROUTE}.none"), "No games installed", Kind::Note) });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACF: &str = "\"AppState\"\n{\n\t\"appid\"\t\t\"1161040\"\n\t\"universe\"\t\t\"1\"\n\t\"name\"\t\t\"Proton BattlEye Runtime\"\n\t\"StateFlags\"\t\t\"4\"\n\t\"installdir\"\t\t\"Proton BattlEye Runtime\"\n\t\"lastupdated\"\t\t\"1796240087\"\n\t\"LastPlayed\"\t\t\"0\"\n\t\"InstalledDepots\"\n\t{\n\t\t\"1161041\"\n\t\t{\n\t\t\t\"manifest\"\t\t\"123\"\n\t\t}\n\t}\n}\n";

    #[test]
    fn reads_a_real_manifest() {
        let app = steam_app(ACF).unwrap();
        assert_eq!(app, SteamApp { appid: 1161040, name: "Proton BattlEye Runtime".into(), installed: true, last_played: 0 });
        assert!(is_tool(&app.name));
    }

    #[test]
    fn keyvalues_tolerate_comments_escapes_conditionals_and_a_cut() {
        let kv = parse_kv("// head\n\"a\" { \"b\" \"x \\\"y\\\"\" [$WIN32] \"c\" { \"d\" \"1\" } \"e\" \"2\"");
        let a = kv.get("A").unwrap();
        assert_eq!(a.get("b").and_then(Kv::str), Some("x \"y\""));
        assert_eq!(a.get("c").and_then(|c| c.get("d")).and_then(Kv::str), Some("1"));
        assert_eq!(a.get("e").and_then(Kv::str), Some("2"), "the unclosed block keeps its pairs");
    }

    #[test]
    fn state_flags_and_tools_decide_what_lists() {
        let acf = |name: &str, flags: &str| format!("\"AppState\" {{ \"appid\" \"7\" \"name\" \"{name}\" \"StateFlags\" \"{flags}\" \"LastPlayed\" \"99\" }}");
        assert!(steam_app(&acf("Hades", "4")).unwrap().installed);
        assert!(steam_app(&acf("Hades", "6")).unwrap().installed, "an update queued keeps the files");
        assert!(!steam_app(&acf("Hades", "1026")).unwrap().installed, "downloading");
        assert_eq!(steam_app(&acf("Hades", "4")).unwrap().last_played, 99);
        for tool in ["Proton Experimental", "Proton 9.0", "Steam Linux Runtime 3.0 (sniper)", "Steamworks Common Redistributables"] {
            assert!(is_tool(tool), "{tool}");
        }
        assert!(!is_tool("Protonaut") && !is_tool("Hades"));
        assert!(steam_app("\"AppState\" { \"name\" \"x\" }").is_none(), "no appid");
    }

    #[test]
    fn library_paths_new_and_old() {
        let new = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"/home/u/.local/share/Steam\"\n\t\t\"apps\" { \"228980\" \"1\" }\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\t\t\"/mnt/games\"\n\t}\n}\n";
        assert_eq!(library_paths(new), ["/home/u/.local/share/Steam", "/mnt/games"]);
        let old = "\"LibraryFolders\" { \"TimeNextStatsReport\" \"1\" \"ContentStatsID\" \"2\" \"1\" \"/mnt/old\" }";
        assert_eq!(library_paths(old), ["/mnt/old"]);
        assert!(library_paths("").is_empty());
    }

    #[test]
    fn heroic_stores() {
        let epic = r#"{"Sugar": {"title": "Rocket League®", "app_name": "Sugar", "install_path": "/g", "platform": "Windows", "is_dlc": false},
            "SugarDLC": {"title": "A car", "app_name": "SugarDLC", "is_dlc": true}}"#;
        assert_eq!(legendary_installed(epic), [("Sugar".to_owned(), "Rocket League®".to_owned())]);
        let installed = r#"{"installed": [{"appName": "1207658924", "platform": "windows", "is_dlc": false}, {"appName": "9", "is_dlc": true}, {"appName": "5"}]}"#;
        let library = r#"{"games": [{"app_name": "1207658924", "title": "Unreal Tournament 2004"}, {"app_name": "9", "title": "DLC"}], "__timestamp": {"games": "x"}}"#;
        assert_eq!(gog_installed(installed, library), [("1207658924".to_owned(), "Unreal Tournament 2004".to_owned())], "no title, no row");
        assert_eq!(heroic_url("legendary", "Sugar"), "heroic://launch?appName=Sugar&runner=legendary");
        assert!(legendary_installed("nope").is_empty() && gog_installed("", "").is_empty());
    }

    #[test]
    fn a_desktop_entry_names_its_game() {
        let argv = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(launched_game(&argv(&["steam", "steam://rungameid/1091500"])), Some("steam_app_1091500".into()));
        assert_eq!(launched_game(&argv(&["flatpak", "run", "com.valvesoftware.Steam", "steam://rungameid/7"])), Some("steam_app_7".into()));
        assert_eq!(launched_game(&argv(&["xdg-open", "heroic://launch/legendary/Sugar"])), Some("heroic_legendary_Sugar".into()));
        assert_eq!(launched_game(&argv(&["xdg-open", &heroic_url("gog", "1207658924")])), Some("heroic_gog_1207658924".into()));
        let fortnite = EpicApp { namespace: "fn".into(), item_id: "4fe7".into(), artifact_id: "Fortnite".into(), title: "Fortnite".into() };
        assert_eq!(launched_game(&argv(&["xdg-open", &epic_url(&fortnite)])), Some("epic_Fortnite".into()));
        assert_eq!(launched_game(&argv(&["steam"])), None);
        assert_eq!(launched_game(&argv(&["foot"])), None);
    }

    #[test]
    fn epic_journal_last_record_wins() {
        let journal = [
            r#"{"version":1,"writtenAt":"2026-12-02T17:33:50Z","entries":5}"#,
            r#"{"installationId":"A","complete":false,"namespace":"fn","itemId":"4fe7","artifactId":"Fortnite","tags":["x"]}"#,
            r#"{"installationId":"B","complete":true,"namespace":"9773","itemId":"5301","artifactId":"Sugar"}"#,
            r#"{"installationId":"C","complete":true,"namespace":"fn","itemId":"d1","artifactId":"FortniteDLC","parentInstallationId":"A"}"#,
            r#"{"installationId":"D","complete":true,"namespace":"x","itemId":"gone","artifactId":"Gone","deleted":true}"#,
            r#"{"installationId":"A","complete":true,"namespace":"fn","itemId":"4fe7","artifactId":"Fortnite","tags":["x"]}"#,
            r#"{"installationId":"E","complete":true,"namespace":"x","itemId":"half","artifactId":"Half"}"#,
            r#"{"installationId":"E","complete":false,"namespace":"x","itemId":"half","artifactId":"Half"}"#,
        ]
        .join("\n");
        let catalog = r#"{"items": {"4fe7": {"item": {"title": "Fortnite", "keyImages": [{"type": "DieselGameBoxTall", "url": "https://cdn1.epicgames.com/x"}]}}}}"#;
        let apps = epic_installed(&journal, catalog);
        let titles: Vec<&str> = apps.iter().map(|a| a.title.as_str()).collect();
        assert_eq!(titles, ["Fortnite", "Sugar"], "the catalog's title, else the artifact id; DLC, deleted and incomplete left out");
        assert_eq!(epic_url(&apps[0]), "com.epicgames.launcher://apps/fn%3A4fe7%3AFortnite?action=launch&silent=true");
    }

    fn tree(base: &Path) {
        let w = |rel: &str, text: &str| {
            let p = base.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        let lib2 = base.join("lib2");
        let vdf = format!("\"libraryfolders\" {{ \"0\" {{ \"path\" \"{}\" }} \"1\" {{ \"path\" \"{}\" }} }}", base.join("data/Steam").display(), lib2.display());
        w("data/Steam/steamapps/libraryfolders.vdf", &vdf);
        let acf = |id: u32, name: &str, flags: u32, played: i64| format!("\"AppState\" {{ \"appid\" \"{id}\" \"name\" \"{name}\" \"StateFlags\" \"{flags}\" \"LastPlayed\" \"{played}\" }}");
        w("data/Steam/steamapps/appmanifest_10.acf", &acf(10, "Alpha", 4, 100));
        w("data/Steam/steamapps/appmanifest_11.acf", &acf(11, "Half Down", 1026, 0));
        w("lib2/steamapps/appmanifest_12.acf", &acf(12, "Proton Experimental", 4, 0));
        w("lib2/steamapps/appmanifest_13.acf", &acf(13, "Bravo", 4, 200));
        w("data/Steam/appcache/librarycache/13/0123456789abcdef0123456789abcdef01234567.jpg", "x");
        w("data/Steam/appcache/librarycache/13/header.jpg", "x");
        w("data/Steam/appcache/librarycache/10/header.jpg", "x");
        w("config/heroic/icons/Sugar.jpg", "x");
        w("config/heroic/legendaryConfig/legendary/installed.json", r#"{"Sugar": {"title": "Rocket League", "app_name": "Sugar", "is_dlc": false}, "Fen": {"title": "Fennec", "app_name": "Fen", "is_dlc": false}}"#);
        w(
            "data/com.epicgames.eglv2/installations.jsonl",
            "{\"version\":1}\n{\"installationId\":\"B\",\"complete\":true,\"namespace\":\"9773\",\"itemId\":\"5301\",\"artifactId\":\"Sugar\"}\n",
        );
        w("data/com.epicgames.eglv2/cache/prod/catalog-cache.json", r#"{"items": {"5301": {"item": {"title": "Rocket League"}}}}"#);
    }

    #[test]
    fn reads_two_libraries_and_heroic() {
        let base = std::env::temp_dir().join(format!("fs-menu-games-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        tree(&base);
        let found = read_games(&Homes { home: base.join("home"), data: base.join("data"), config: base.join("config") });
        assert!(found.installed);
        let names: Vec<&str> = found.games.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["Bravo", "Alpha", "Fennec", "Rocket League"], "played most recently first; the half installed app and Proton left out");
        let bravo = &found.games[0];
        assert_eq!((bravo.id.as_str(), bravo.class.as_str(), bravo.icon_name.as_str()), ("steam_app_13", "steam_app_13", "steam_icon_13"));
        assert_eq!(bravo.argv, ["steam", "steam://rungameid/13"]);
        assert!(bravo.image.ends_with("0123456789abcdef0123456789abcdef01234567.jpg"), "the square icon over the header");
        assert!(found.games[1].image.ends_with("10/header.jpg"));
        let rl = &found.games[3];
        assert_eq!((rl.id.as_str(), rl.store), ("epic_Sugar", "Epic Games"), "the Epic launcher's over Heroic's");
        assert_eq!(rl.argv, ["xdg-open", "com.epicgames.launcher://apps/9773%3A5301%3ASugar?action=launch&silent=true"]);
        assert_eq!(found.games[2].argv, ["xdg-open", "heroic://launch?appName=Fen&runner=legendary"]);
        assert!(found.games.iter().all(|g| g.id != "heroic_legendary_Sugar"));
        let none = read_games(&Homes { home: base.join("nobody"), data: base.join("nobody"), config: base.join("nobody") });
        assert_eq!(none, GameLibrary::default());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rows_are_apps_and_a_desktop_entry_wins() {
        let games = vec![
            Game { id: "steam_app_1".into(), name: "One".into(), store: "Steam", icon_name: "steam_icon_1".into(), image: "/c/1.jpg".into(), class: "steam_app_1".into(), ..Game::default() },
            Game { id: "steam_app_2".into(), name: "Two".into(), store: "Steam", image: "/c/2.jpg".into(), ..Game::default() },
            Game { id: "heroic_gog_3".into(), name: "Three".into(), store: "GOG", ..Game::default() },
        ];
        let themed = |name: &str| if name == "steam_icon_1" { "/icons/steam_icon_1.png".to_owned() } else { String::new() };
        let rows = games_rows(&games, &HashSet::from(["steam_app_2".to_owned()]), &themed);
        let shown: Vec<(&str, &str, &str, &str)> = rows.iter().map(|r| (r.id.as_str(), r.icon_source.as_str(), r.icon_name.as_str(), r.title.as_str())).collect();
        assert_eq!(shown, [("games.steam_app_1", "/icons/steam_icon_1.png", "", "Steam"), ("games.heroic_gog_3", "", "gamepad-2", "GOG")]);
        assert!(rows.iter().all(|r| r.kind == Kind::App));
        assert_eq!(rows[0].entry.as_ref().map(|e| e.startup_class.as_str()), Some("steam_app_1"));
        let empty = games_rows(&[], &HashSet::new(), &themed);
        assert_eq!((empty.len(), &empty[0].kind, empty[0].local_only), (1, &Kind::Note, true));
        assert!(games_entries(false).is_empty());
        assert_eq!(games_entries(true).get(GAMES_ROUTE).and_then(|e| e.provider.clone()), Some(Provider::Games));
    }
}
