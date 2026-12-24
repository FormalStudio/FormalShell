//! `formalshell install|update|uninstall`: the system side of a tarball
//! install (install.sh).

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::services::proc::on_path;

const REPO: &str = "FormalStudio/FormalShell";
/// First line of every Hyprland file the installer owns.
const MARKER: &str = "-- Written by `formalshell install`; `formalshell update` rewrites it.";
/// The PAM service the lock screen authenticates against.
pub const LOCK_SERVICE: &str = "formalshell-lock";
fn pam_path() -> String {
    format!("/etc/pam.d/{LOCK_SERVICE}")
}
const GREETD_CONFIG: &str = "/etc/greetd/config.toml";
const GREETD_BACKUP: &str = "/etc/greetd/config.toml.pre-formalshell";
const GREETD_SESSION: &str = "/etc/greetd/formalshell-session.sh";
const GREETD_TMPFILES: &str = "/etc/tmpfiles.d/formalshell-greeter.conf";
const GREETD_LOGIN: &str = "/etc/greetd/formalshell-login.sh";
const LOGIN_PAM: &str = "/etc/pam.d/formalshell-login";
const LOGIN_ENV: &str = "/etc/formalshell/login-env.conf";
const LOGIN_SERVICE: &str = "formalshell-login";
const UNITS: [&str; 3] = ["formalshell.service", "formalshell-watchdog.service", "formalshell-watchdog.timer"];

const USAGE: &str = "usage: formalshell install [--yes] [--no-system] [--login autologin|greeter]
       formalshell update [--yes] [--no-system] [--login autologin|greeter] [--from <tarball>]
       formalshell uninstall [--yes]

  --yes        answer yes to every sudo prompt (the PAM file, greetd)
  --no-system  write only files under your home, never anything in /etc
  --login      autologin: boot straight into Hyprland behind the lock, the
               greeter only after a logout; greeter: the greeter at every boot
  --from       update from a local tarball instead of the latest release
";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Login {
    Autologin,
    Greeter,
}

impl Login {
    fn name(self) -> &'static str {
        match self {
            Self::Autologin => "autologin",
            Self::Greeter => "greeter",
        }
    }
}

struct Opts {
    yes: bool,
    no_system: bool,
    login: Option<Login>,
    from: Option<PathBuf>,
}

struct Layout {
    prefix: PathBuf,
    config: PathBuf,
}

impl Layout {
    fn share(&self) -> PathBuf {
        self.prefix.join("share/formalshell")
    }
    fn bin(&self, name: &str) -> PathBuf {
        self.prefix.join("bin").join(name)
    }
    fn unit_dir(&self) -> PathBuf {
        self.config.join("systemd/user")
    }
    fn hypr(&self, name: &str) -> PathBuf {
        self.config.join("hypr").join(name)
    }
    /// What a ShojiWM session running FormalShell's engine runs at start.
    fn shoji_start(&self) -> PathBuf {
        self.config.join("formalwm/formalshell-start.sh")
    }
}

pub fn main(cmd: &str, args: &[String]) -> i32 {
    let mut opts = Opts { yes: false, no_system: false, login: None, from: None };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--yes" | "-y" => opts.yes = true,
            "--no-system" => opts.no_system = true,
            "--login" => match it.next().map(String::as_str) {
                Some("autologin") => opts.login = Some(Login::Autologin),
                Some("greeter") => opts.login = Some(Login::Greeter),
                _ => return usage(),
            },
            "--from" if cmd == "update" => match it.next() {
                Some(p) => opts.from = Some(PathBuf::from(p)),
                None => return usage(),
            },
            "-h" | "--help" => {
                print!("{USAGE}");
                return 0;
            }
            _ => return usage(),
        }
    }
    let layout = match layout() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("formalshell {cmd}: {e}");
            return 1;
        }
    };
    let result = match cmd {
        "install" => install(&layout, &opts),
        "update" => update(&layout, &opts),
        _ => uninstall(&layout, &opts),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("formalshell {cmd}: {e}");
            1
        }
    }
}

fn usage() -> i32 {
    eprint!("{USAGE}");
    2
}

/// The prefix is where install.sh unpacked the tarball: this binary sits at
/// `<prefix>/lib/formalshell/formalshell-rs` next to the tarball's manifest.
fn layout() -> Result<Layout, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this binary: {e}"))?;
    let prefix = exe
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or("cannot work out the install prefix")?
        .to_path_buf();
    if !prefix.join("share/formalshell/MANIFEST").is_file() {
        return Err(format!(
            "{} is not a tarball install (no share/formalshell/MANIFEST under {}); install with install.sh",
            exe.display(),
            prefix.display()
        ));
    }
    std::env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(Layout { prefix, config: crate::paths::config() })
}

fn install(l: &Layout, opts: &Opts) -> Result<(), String> {
    let units = l.unit_dir();
    write_owned(&units.join("formalshell.service"), &unit_service(l))?;
    write_owned(&units.join("formalshell-watchdog.service"), &unit_watchdog(l))?;
    write_owned(&units.join("formalshell-watchdog.timer"), UNIT_TIMER)?;
    if systemctl(&["daemon-reload"]) && systemctl(&["enable", "formalshell.service", "formalshell-watchdog.timer"]) {
        println!("enabled formalshell.service and formalshell-watchdog.timer");
    } else {
        println!("note: no systemd user manager answered; the units are written and Hyprland starts them at login");
    }

    let example = fs::read_to_string(l.share().join("examples/hyprland/formalshell.lua")).map_err(|e| format!("reading the Hyprland example: {e}"))?;
    write_owned(&l.hypr("formalshell.lua"), &hypr_include(&example, &l.bin("formalshell-ipc"))?)?;
    hypr_entry(l)?;
    write_owned(&l.shoji_start(), &shoji_start())?;

    if opts.no_system {
        return Ok(());
    }
    match pam_file() {
        Some(pam) => system_file(&pam_path(), &pam, "the formalshell-lock PAM file the lock screen authenticates against", opts)?,
        None => println!("note: no /etc/pam.d/common-auth or system-auth to include; the lock screen will say \"PAM error\""),
    }
    greetd(l, opts)?;
    Ok(())
}

fn update(l: &Layout, opts: &Opts) -> Result<(), String> {
    let tmp = std::env::temp_dir().join(format!("formalshell-update-{}", std::process::id()));
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let result = (|| -> Result<(), String> {
        let tarball = match &opts.from {
            Some(p) => p.clone(),
            None => {
                let arch = std::env::consts::ARCH;
                let url = format!("https://github.com/{REPO}/releases/latest/download/formalshell-{arch}-linux.tar.gz");
                let dest = tmp.join("formalshell.tar.gz");
                println!("downloading {url}");
                run(Command::new("curl").args(["-fL", "--progress-bar", "-o"]).arg(&dest).arg(&url), false)?;
                dest
            }
        };
        let old = fs::read_to_string(l.share().join("MANIFEST")).unwrap_or_default();
        let unpacked = tmp.join("unpacked");
        fs::create_dir_all(&unpacked).map_err(|e| e.to_string())?;
        run(Command::new("tar").arg("-xzf").arg(&tarball).arg("-C").arg(&unpacked), false)?;
        let new = fs::read_to_string(unpacked.join("formalshell/share/formalshell/MANIFEST")).map_err(|_| "the tarball carries no share/formalshell/MANIFEST")?;
        let version = fs::read_to_string(unpacked.join("formalshell/share/formalshell/VERSION")).unwrap_or_default();
        let sudo = !writable(&l.prefix);
        // tar replaces each file by unlinking it, so the running shell keeps
        // its old binary until the restart below.
        run(Command::new("tar").arg("-xzf").arg(&tarball).arg("-C").arg(&l.prefix).arg("--strip-components=1"), sudo)?;
        let keep: std::collections::HashSet<&str> = new.lines().collect();
        let stale: Vec<PathBuf> = old.lines().filter(|f| !f.is_empty() && !keep.contains(f)).map(|f| l.prefix.join(f)).collect();
        remove_files(&stale, sudo)?;
        println!("unpacked FormalShell {} into {}", version.trim(), l.prefix.display());
        Ok(())
    })();
    let _ = fs::remove_dir_all(&tmp);
    result?;
    // The new binary rewrites the installer's files from its own templates.
    let mut cmd = Command::new(l.bin("formalshell"));
    cmd.arg("install");
    if opts.yes {
        cmd.arg("--yes");
    }
    if opts.no_system {
        cmd.arg("--no-system");
    }
    if let Some(login) = opts.login {
        cmd.args(["--login", login.name()]);
    }
    run(&mut cmd, false)?;
    systemctl(&["try-restart", "formalshell.service"]);
    Ok(())
}

fn uninstall(l: &Layout, opts: &Opts) -> Result<(), String> {
    systemctl(&["disable", "--now", "formalshell-watchdog.timer", "formalshell.service"]);
    for unit in UNITS {
        remove_owned(&l.unit_dir().join(unit))?;
    }
    systemctl(&["daemon-reload"]);

    remove_owned(&l.hypr("formalshell.lua"))?;
    remove_owned(&l.shoji_start())?;
    let entry = l.hypr("hyprland.lua");
    if is_owned(&entry) {
        fs::remove_file(&entry).map_err(|e| format!("{}: {e}", entry.display()))?;
        let user = l.hypr("hypr-user.lua");
        if user.exists() {
            fs::rename(&user, &entry).map_err(|e| format!("{}: {e}", user.display()))?;
            println!("moved {} back to {}", user.display(), entry.display());
        }
    }

    let pam_path = pam_path();
    if Path::new(&pam_path).exists() && ask(&format!("Remove {pam_path}?"), opts) {
        remove_files(&[PathBuf::from(pam_path)], !am_root())?;
    }
    if Path::new(GREETD_SESSION).exists() && ask("Remove the FormalShell greetd config and restore the previous one?", opts) {
        let sudo = !am_root();
        if Path::new(GREETD_BACKUP).exists() {
            run(Command::new("mv").args(["-f", GREETD_BACKUP, GREETD_CONFIG]), sudo)?;
        }
        let files = [GREETD_SESSION, GREETD_TMPFILES, GREETD_LOGIN, LOGIN_PAM, LOGIN_ENV].map(PathBuf::from);
        remove_files(&files, sudo)?;
    }

    let manifest = fs::read_to_string(l.share().join("MANIFEST")).map_err(|e| e.to_string())?;
    let files: Vec<PathBuf> = manifest.lines().filter(|f| !f.is_empty()).map(|f| l.prefix.join(f)).collect();
    let sudo = !writable(&l.prefix);
    remove_files(&files, sudo)?;
    for dir in ["lib/formalshell/bin", "lib/formalshell", "share/formalshell"] {
        let dir = l.prefix.join(dir);
        if dir.exists() {
            run(Command::new("rm").arg("-rf").arg(&dir), sudo)?;
        }
    }
    println!("FormalShell is uninstalled; ~/.config/formalshell and its state are left in place.");
    Ok(())
}

/// No `After=graphical-session.target`: uwsm reaches it only once the
/// compositor says it is ready, and a locked login starts the shell from
/// Hyprland's `--locked-cmd` before that, to raise its lock in time.
fn unit_service(l: &Layout) -> String {
    format!(
        "{}\n[Unit]\nDescription=FormalShell\nPartOf=graphical-session.target\n\n[Service]\nExecStart={}\nRestart=on-failure\n\n[Install]\nWantedBy=graphical-session.target\n",
        unit_marker(),
        l.bin("formalshell").display()
    )
}

fn unit_watchdog(l: &Layout) -> String {
    format!(
        "{}\n[Unit]\nDescription=FormalShell liveness probe\nPartOf=graphical-session.target\nAfter=formalshell.service\n\n[Service]\nType=oneshot\nExecStart={}\n",
        unit_marker(),
        l.bin("formalshell-watchdog").display()
    )
}

const UNIT_TIMER: &str = "# Written by `formalshell install`; `formalshell update` rewrites it.
[Unit]
Description=FormalShell liveness probe
PartOf=graphical-session.target

[Timer]
OnActiveSec=30s
OnUnitActiveSec=30s
AccuracySec=5s
Unit=formalshell-watchdog.service

[Install]
WantedBy=graphical-session.target
";

fn unit_marker() -> &'static str {
    UNIT_TIMER.lines().next().unwrap_or_default()
}

/// The example's one spelling of the client, which every bind goes through.
pub(crate) const IPC_CALL: &str = "\"formalshell-ipc call \"";

/// The binds call `formalshell-ipc` by name, and Hyprland's PATH need not
/// carry `~/.local/bin`.
fn hypr_include(example: &str, ipc: &Path) -> Result<String, String> {
    if !example.contains(IPC_CALL) {
        return Err(format!("the Hyprland example no longer spells the client {IPC_CALL}, so its binds would call it by name"));
    }
    Ok(format!("{MARKER}\n{}", example.replace(IPC_CALL, &format!("\"{} call \"", ipc.display()))))
}

/// How a session starts the shell: the include's `hyprland.start` hook, a
/// locked login's `--locked-cmd`, which runs before that hook would, and a
/// ShojiWM session's start script. The user manager outlives a session, so
/// each start drops both compositors' variables before importing its own:
/// the shell picks its backend by which one it carries.
const START: &str = "systemctl --user unset-environment HYPRLAND_INSTANCE_SIGNATURE SHOJIWM_SOCKET && systemctl --user import-environment WAYLAND_DISPLAY HYPRLAND_INSTANCE_SIGNATURE SHOJIWM_SOCKET XDG_CURRENT_DESKTOP XDG_SESSION_TYPE && systemctl --user start formalshell.service formalshell-watchdog.timer";

/// Run with `sh` by the engine's startup once its socket is up.
fn shoji_start() -> String {
    format!("{}
{START}
", unit_marker())
}

/// hyprland.lua loads the shell's include, then the user's own file. A
/// hyprland.lua the installer did not write becomes that user file, once.
fn hypr_entry(l: &Layout) -> Result<(), String> {
    let entry = l.hypr("hyprland.lua");
    let user = l.hypr("hypr-user.lua");
    if entry.exists() && !is_owned(&entry) {
        if user.exists() {
            println!(
                "note: {} is your own and {} already exists, so neither is touched; add\n  dofile(\"{}\")\nto your hyprland.lua",
                entry.display(),
                user.display(),
                l.hypr("formalshell.lua").display()
            );
            return Ok(());
        }
        fs::rename(&entry, &user).map_err(|e| format!("{}: {e}", entry.display()))?;
        println!("moved your {} to {}, which updates never touch", entry.display(), user.display());
    }
    if !user.exists() {
        write_new(&user, "-- Your own Hyprland settings (monitors, input, binds). FormalShell never rewrites this file.\n")?;
    }
    let body = format!(
        "{MARKER}\n-- Put your own settings in hypr-user.lua.\nlocal dir = (os.getenv(\"XDG_CONFIG_HOME\") or (os.getenv(\"HOME\") .. \"/.config\")) .. \"/hypr/\"\ndofile(dir .. \"formalshell.lua\")\ndofile(dir .. \"hypr-user.lua\")\n-- hypr-user.lua may set XCURSOR_THEME; the arrival's blank pointer goes back on over it.\nif formalshell_blank_cursor then formalshell_blank_cursor() end\n\n-- A plain Hyprland login never reaches graphical-session.target.\nhl.on(\"hyprland.start\", function() hl.exec_cmd([==[{START}]==]) end)\n"
    );
    write_owned(&entry, &body)
}

fn is_owned(path: &Path) -> bool {
    fs::File::open(path)
        .ok()
        .and_then(|f| BufReader::new(f).lines().next())
        .and_then(Result::ok)
        .is_some_and(|line| line == MARKER || line == unit_marker())
}

fn write_owned(path: &Path, body: &str) -> Result<(), String> {
    if fs::read_to_string(path).is_ok_and(|old| old == body) {
        return Ok(());
    }
    if path.exists() && !is_owned(path) {
        return Err(format!("{} exists and was not written by the installer; move it aside and rerun", path.display()));
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    fs::write(path, body).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("wrote {}", path.display());
    Ok(())
}

fn write_new(path: &Path, body: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    fs::write(path, body).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("wrote {}", path.display());
    Ok(())
}

fn remove_owned(path: &Path) -> Result<(), String> {
    if is_owned(path) {
        fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
        println!("removed {}", path.display());
    }
    Ok(())
}

/// `common-auth` on Debian, Ubuntu and openSUSE, `system-auth` on Arch and
/// Fedora: the same stack the distro's own login uses. `include` rather than
/// `@include`, which is a Debian patch that openSUSE's PAM rejects.
///
/// No pam_gnome_keyring: its `auth` step waits on the daemon, which accepts
/// nothing while its unlock prompt is up under the lock. The lock unlocks
/// the keyring itself once PAM has said yes (`fs_auth::keyring`).
fn pam_file() -> Option<String> {
    pam_for(Path::new("/etc/pam.d/common-auth").exists(), Path::new("/etc/pam.d/system-auth").exists())
}

fn pam_for(common: bool, system: bool) -> Option<String> {
    let (auth, account) = if common {
        ("common-auth", "common-account")
    } else if system {
        ("system-auth", "system-auth")
    } else {
        return None;
    };
    Some(format!("#%PAM-1.0\nauth       include      {auth}\naccount    include      {account}\n"))
}

/// The greeter runs under sway, and only where greetd and sway are both installed. With autologin,
/// greetd's `initial_session` logs the installing user straight into a
/// locked Hyprland once per boot (docs/superpowers/specs/2026-10-30-locked-login.md),
/// and the greeter only shows after a logout.
fn greetd(l: &Layout, opts: &Opts) -> Result<(), String> {
    if !Path::new("/etc/greetd").is_dir() {
        return Ok(());
    }
    if !on_path("sway") {
        println!("note: greetd is installed but sway is not; the FormalShell greeter runs under sway, so greetd is left as it is");
        return Ok(());
    }
    let current = fs::read_to_string(GREETD_CONFIG).unwrap_or_default();
    let greeter = greetd_user(&current);
    let mut login = opts.login.or_else(|| current_login(&current));
    let autologin_user = std::env::var("SUDO_USER").or_else(|_| std::env::var("USER")).ok().filter(|u| !u.is_empty() && u != "root");
    let greetd_pam = fs::read_to_string("/etc/pam.d/greetd").ok();
    let login_pam = greetd_pam.as_deref().and_then(login_pam);
    if login == Some(Login::Autologin) && (autologin_user.is_none() || login_pam.is_none() || !on_path("uwsm")) {
        println!("note: autologin needs a user to log in, uwsm and greetd's own /etc/pam.d/greetd; the greeter shows at every boot instead");
        login = Some(Login::Greeter);
    }
    let session = greeter_session(l);
    let tmpfiles = format!("d /run/formalshell-greeter 0700 {greeter} {greeter} -\nd /var/lib/formalshell-greeter 0700 {greeter} {greeter} -\n");
    let autologin = match (login, &autologin_user, &login_pam) {
        (Some(Login::Autologin), Some(user), Some(pam)) => Some((user.as_str(), pam.as_str())),
        _ => None,
    };
    let config = greetd_config(&greeter, autologin.map(|(user, _)| user));
    let current_session = fs::read_to_string(GREETD_SESSION).unwrap_or_default();
    let same = |path: &str, body: &str| fs::read_to_string(path).is_ok_and(|t| t == body);
    let login_same = autologin.is_none_or(|(_, pam)| same(GREETD_LOGIN, &login_script()) && same(LOGIN_PAM, pam) && same(LOGIN_ENV, LOGIN_ENV_BODY));
    if current == config && current_session == session && same(GREETD_TMPFILES, &tmpfiles) && login_same {
        return Ok(());
    }
    if login.is_none() {
        let auto = ask("Boot straight into Hyprland behind the lock screen, the greeter only after a logout (no: the greeter at every boot)?", opts);
        return greetd(l, &Opts { login: Some(if auto { Login::Autologin } else { Login::Greeter }), from: None, ..*opts });
    }
    if !ask("Make the FormalShell greeter greetd's login screen (rewrites /etc/greetd/config.toml, keeping a backup)?", opts) {
        return Ok(());
    }
    let sudo = !am_root();
    if !current.is_empty() && !current.contains(GREETD_SESSION) && !Path::new(GREETD_BACKUP).exists() {
        run(Command::new("cp").args(["-a", GREETD_CONFIG, GREETD_BACKUP]), sudo)?;
    }
    put(GREETD_SESSION, &session, "755", sudo)?;
    put(GREETD_TMPFILES, &tmpfiles, "644", sudo)?;
    run(Command::new("systemd-tmpfiles").args(["--create", GREETD_TMPFILES]), sudo)?;
    match autologin {
        Some((user, pam)) => {
            put(GREETD_LOGIN, &login_script(), "755", sudo)?;
            put(LOGIN_PAM, pam, "644", sudo)?;
            put(LOGIN_ENV, LOGIN_ENV_BODY, "644", sudo)?;
            put(GREETD_CONFIG, &config, "644", sudo)?;
            println!("greetd now logs {user} into Hyprland behind the lock at boot, the FormalShell greeter after a logout; `systemctl enable greetd` makes it the login screen");
        }
        None => {
            remove_files(&[GREETD_LOGIN, LOGIN_PAM, LOGIN_ENV].map(PathBuf::from), sudo)?;
            put(GREETD_CONFIG, &config, "644", sudo)?;
            println!("greetd now starts the FormalShell greeter; `systemctl enable greetd` makes it the login screen");
        }
    }
    Ok(())
}

/// The choice an earlier install made, read back so an update keeps it.
fn current_login(config: &str) -> Option<Login> {
    if config.contains(GREETD_LOGIN) {
        Some(Login::Autologin)
    } else if config.contains(GREETD_SESSION) {
        Some(Login::Greeter)
    } else {
        None
    }
}

/// greetd 0.10 opens `initial_session` under `[general] service`, and the
/// greeter's logins too, so that service is greetd's own stack.
fn greetd_config(greeter: &str, autologin: Option<&str>) -> String {
    let mut config = String::from("[terminal]\nvt = 1\n");
    if autologin.is_some() {
        config.push_str(&format!("\n[general]\nservice = \"{LOGIN_SERVICE}\"\n"));
    }
    config.push_str(&format!("\n[default_session]\ncommand = \"{GREETD_SESSION}\"\nuser = \"{greeter}\"\n"));
    if let Some(user) = autologin {
        config.push_str(&format!("\n[initial_session]\ncommand = \"{GREETD_LOGIN}\"\nuser = \"{user}\"\n"));
    }
    config
}

fn greetd_user(config: &str) -> String {
    let default = config.split("[initial_session]").next().unwrap_or_default();
    default
        .lines()
        .filter_map(|line| line.trim().strip_prefix("user"))
        .filter_map(|rest| rest.trim_start().strip_prefix('='))
        .map(|v| v.trim().trim_matches('"').to_string())
        .find(|v| !v.is_empty())
        .unwrap_or_else(|| "greeter".into())
}

/// greetd's own stack with pam_env ahead of its session stack: `initial_session`
/// passes no environment, so pam_systemd would register the session as `tty`.
/// A greeter's own values still win.
fn login_pam(greetd: &str) -> Option<String> {
    let line = format!("session    required     pam_env.so readenv=0 conffile={LOGIN_ENV}\n");
    let at = greetd.lines().position(|l| l.split_whitespace().next() == Some("session"))?;
    let mut out = String::new();
    for (i, l) in greetd.lines().enumerate() {
        if i == at {
            out.push_str(&line);
        }
        out.push_str(l);
        out.push('\n');
    }
    Some(out)
}

const LOGIN_ENV_BODY: &str = "XDG_SESSION_TYPE DEFAULT=wayland OVERRIDE=${XDG_SESSION_TYPE}\nXDG_SESSION_DESKTOP DEFAULT=Hyprland OVERRIDE=${XDG_SESSION_DESKTOP}\n";

/// greetd's `initial_session`: Hyprland locked before its first output
/// (`--locked-cmd`), its locked command starting the shell, which finds the
/// marker and takes the lock over. The unit is the shell's only launcher,
/// so the include's own start of it later does nothing. Another session
/// picked on that lock comes after Hyprland, in the same login. A file of
/// its own so `--login-switch` (dev/smoke.d) runs the same script.
fn login_script() -> String {
    include_str!("formalshell-login.sh").replace("@START@", START)
}

/// greetd execs this with PAM's environment alone, and the greeter account's
/// home is not writable on every distro.
fn greeter_session(l: &Layout) -> String {
    format!(
        "#!/bin/sh
# Written by `formalshell install`; `formalshell update` rewrites it.
export XDG_RUNTIME_DIR=/run/formalshell-greeter
export HOME=/var/lib/formalshell-greeter
export XDG_SESSION_TYPE=wayland
printf 'output * bg #000000 solid_color\\n' > \"$HOME/sway.conf\"
# A compositor killed with greetd leaves its socket; the wait below would take it.
rm -f \"$XDG_RUNTIME_DIR\"/wayland-*
sway --config \"$HOME/sway.conf\" &
compositor=$!
for _ in $(seq 100); do
  socket=$(find \"$XDG_RUNTIME_DIR\" -maxdepth 1 -name 'wayland-*' ! -name '*.lock' -print -quit 2>/dev/null)
  [ -n \"$socket\" ] && break
  sleep 0.1
done
export WAYLAND_DISPLAY=$(basename \"$socket\")
{}
kill \"$compositor\" 2>/dev/null
wait \"$compositor\" 2>/dev/null
",
        l.bin("formalshell-greeter").display()
    )
}

/// One system file, written with sudo after a prompt, and left alone when it
/// already says the same thing.
fn system_file(path: &str, body: &str, what: &str, opts: &Opts) -> Result<(), String> {
    if fs::read_to_string(path).is_ok_and(|old| old == body) {
        return Ok(());
    }
    if !ask(&format!("Install {what} at {path}?"), opts) {
        println!("skipped {path}");
        return Ok(());
    }
    put(path, body, "644", !am_root())
}

fn put(path: &str, body: &str, mode: &str, sudo: bool) -> Result<(), String> {
    let mut cmd = Command::new("install");
    cmd.args(["-D", "-m", mode, "/dev/stdin", path]);
    let mut cmd = if sudo { with_sudo(&cmd) } else { cmd };
    let mut child = cmd.stdin(Stdio::piped()).spawn().map_err(|e| format!("install {path}: {e}"))?;
    child.stdin.take().map(|mut s| s.write_all(body.as_bytes())).transpose().map_err(|e| e.to_string())?;
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("writing {path} failed"));
    }
    println!("wrote {path}");
    Ok(())
}

fn ask(question: &str, opts: &Opts) -> bool {
    if opts.yes {
        return true;
    }
    let Ok(mut tty) = fs::OpenOptions::new().read(true).write(true).open("/dev/tty") else {
        println!("note: no terminal to ask \"{question}\"; skipped (rerun with --yes to accept)");
        return false;
    };
    let _ = write!(tty, "{question} [y/N] ");
    let mut line = String::new();
    let _ = BufReader::new(&tty).read_line(&mut line);
    matches!(line.trim(), "y" | "Y" | "yes")
}

fn remove_files(files: &[PathBuf], sudo: bool) -> Result<(), String> {
    let present: Vec<&PathBuf> = files.iter().filter(|f| f.symlink_metadata().is_ok()).collect();
    if present.is_empty() {
        return Ok(());
    }
    run(Command::new("rm").arg("-f").args(present), sudo)
}

fn run(cmd: &mut Command, sudo: bool) -> Result<(), String> {
    let mut wrapped = sudo.then(|| with_sudo(cmd));
    let cmd = wrapped.as_mut().unwrap_or(cmd);
    let shown = format!("{cmd:?}");
    let status = cmd.status().map_err(|e| format!("{shown}: {e}"))?;
    if status.success() { Ok(()) } else { Err(format!("{shown} failed ({status})")) }
}

fn with_sudo(cmd: &Command) -> Command {
    let mut sudo = Command::new("sudo");
    sudo.arg(cmd.get_program()).args(cmd.get_args());
    sudo
}

fn systemctl(args: &[&str]) -> bool {
    Command::new("systemctl").arg("--user").args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

fn am_root() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

fn writable(dir: &Path) -> bool {
    let c = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).unwrap_or_default();
    // SAFETY: c is a valid NUL-terminated path.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::{LOGIN_LOCK_MARKER, LOGIN_SESSION_MARKER, SHELL_DIR};

    fn layout(root: &Path) -> Layout {
        Layout { prefix: root.join("prefix"), config: root.join("config") }
    }

    #[test]
    fn pam_follows_the_distro_stack() {
        assert!(pam_for(true, true).unwrap().contains("auth       include      common-auth"));
        assert!(pam_for(false, true).unwrap().contains("include      system-auth"));
        assert_eq!(pam_for(false, false), None);
        assert!(!pam_for(true, false).unwrap().contains("gnome_keyring"));
    }

    #[test]
    fn greetd_user_comes_from_the_existing_config() {
        assert_eq!(greetd_user("[default_session]\ncommand = \"agreety\"\nuser = \"_greetd\"\n"), "_greetd");
        assert_eq!(greetd_user(""), "greeter");
        assert_eq!(greetd_user(&greetd_config("greeter", Some("kyan"))), "greeter");
    }

    #[test]
    fn autologin_adds_the_login_service_and_initial_session() {
        let greeter = greetd_config("greeter", None);
        assert!(!greeter.contains("[general]") && !greeter.contains("[initial_session]"));
        assert_eq!(current_login(&greeter), Some(Login::Greeter));
        let auto = greetd_config("greeter", Some("kyan"));
        assert!(auto.contains("[general]\nservice = \"formalshell-login\""));
        assert!(auto.contains(&format!("[initial_session]\ncommand = \"{GREETD_LOGIN}\"\nuser = \"kyan\"")));
        assert_eq!(current_login(&auto), Some(Login::Autologin));
        assert_eq!(current_login("[default_session]\ncommand = \"agreety\"\n"), None);
    }

    #[test]
    fn the_login_pam_sets_the_session_type_before_the_session_stack() {
        let greetd = "#%PAM-1.0\nauth     include        common-auth\naccount  include        common-account\nsession  required       pam_loginuid.so\nsession  include        common-session\n";
        let out = login_pam(greetd).unwrap();
        let env = out.find("pam_env.so").unwrap();
        assert!(env < out.find("pam_loginuid.so").unwrap() && env > out.find("common-account").unwrap());
        assert_eq!(out.matches("pam_env.so").count(), 1);
        assert_eq!(login_pam("auth include common-auth\n"), None);
        assert!(login_script().contains("--locked-cmd '") && login_script().contains("formalshell.service"));
        for name in [LOGIN_LOCK_MARKER, LOGIN_SESSION_MARKER] {
            assert!(login_script().contains(&format!("$runtime/{SHELL_DIR}/{name}")));
        }
    }

    /// What the login script finds around the session marker.
    #[derive(Clone, Copy, PartialEq)]
    enum Around {
        /// `$XDG_RUNTIME_DIR` 0700 and this user's.
        Private,
        /// No `$XDG_RUNTIME_DIR`: the `/tmp` fallback, private as well.
        Unset,
        /// `formalshell` a link to a private dir elsewhere.
        LinkedDir,
        /// `$XDG_RUNTIME_DIR` open to its group.
        GroupWritable,
        /// An `rm` that leaves the stale marker in place.
        Stuck,
        /// The marker a link to the command.
        LinkedMarker,
    }

    /// The script run with a `uwsm` that stands in for Hyprland and its
    /// boot lock: it leaves `leave` as the session marker, if given, and
    /// exits 3. What the session it started wrote, and the script's status.
    fn login_run(around: Around, leave: Option<&dyn Fn(&Path) -> String>) -> (String, Option<i32>) {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let private = |p: &Path| fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (bin, out) = (dir.path().join("bin"), dir.path().join("out"));
        let fallback = tempfile::Builder::new().prefix("formalshell-").tempdir_in("/tmp").unwrap();
        let runtime = if around == Around::Unset { fallback.path().to_owned() } else { dir.path().join("run") };
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&runtime).unwrap();
        private(&runtime);
        if around == Around::LinkedDir {
            fs::create_dir(dir.path().join("elsewhere")).unwrap();
            private(&dir.path().join("elsewhere"));
            symlink(dir.path().join("elsewhere"), runtime.join(SHELL_DIR)).unwrap();
        } else {
            fs::create_dir(runtime.join(SHELL_DIR)).unwrap();
            private(&runtime.join(SHELL_DIR));
        }
        if around == Around::GroupWritable {
            fs::set_permissions(&runtime, fs::Permissions::from_mode(0o770)).unwrap();
        }
        let marker = runtime.join(SHELL_DIR).join(LOGIN_SESSION_MARKER);
        fs::write(&marker, format!("echo stale > {}\n", out.display())).unwrap();
        let tool = |name: &str, body: String| {
            fs::write(bin.join(name), format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(bin.join(name), fs::Permissions::from_mode(0o755)).unwrap();
        };
        let leave = leave.map(|body| {
            fs::write(dir.path().join("leave"), body(&out)).unwrap();
            match around {
                Around::LinkedMarker => format!("ln -s {} {}", dir.path().join("leave").display(), marker.display()),
                _ => format!("cp {} {}", dir.path().join("leave").display(), marker.display()),
            }
        });
        let stale = if around != Around::Private { String::new() } else { format!("[ -e {} ] && echo stale-marker > {}", marker.display(), out.display()) };
        tool(
            "uwsm",
            format!(
                "{stale}\n[ -e {lock} ] || echo no-lock > {out}\n{leave}\nexit 3",
                lock = runtime.join(SHELL_DIR).join(LOGIN_LOCK_MARKER).display(),
                out = out.display(),
                leave = leave.unwrap_or_default(),
            ),
        );
        let name = fallback.path().file_name().unwrap().to_string_lossy();
        tool("id", format!("echo {}", name.trim_start_matches("formalshell-")));
        if around == Around::Stuck {
            tool("rm", String::new());
        }
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
        let mut script = Command::new("sh");
        script.arg("-c").arg(login_script()).env("PATH", path).env_remove("XDG_SESSION_DESKTOP").env_remove("XDG_CURRENT_DESKTOP");
        match around {
            Around::Unset => script.env_remove("XDG_RUNTIME_DIR"),
            _ => script.env("XDG_RUNTIME_DIR", &runtime),
        };
        let status = script.status().unwrap();
        if around == Around::Private {
            assert!(!marker.exists(), "the session marker outlived the login script");
        }
        (fs::read_to_string(&out).unwrap_or_default(), status.code())
    }

    /// A session as the boot lock would leave it, writing its environment.
    fn formalwm(out: &Path) -> String {
        let s = crate::greeter::sessions::Session {
            id: "formalwm-uwsm".into(),
            name: "formalwm".into(),
            exec: format!("echo \"$XDG_SESSION_TYPE $XDG_SESSION_DESKTOP $XDG_CURRENT_DESKTOP\" > {}", out.display()),
            desktops: "ShojiWM".into(),
        };
        crate::greeter::sessions::handover(&s)
    }

    #[test]
    fn the_login_script_starts_the_session_the_boot_lock_left() {
        assert_eq!(login_run(Around::Private, None), (String::new(), Some(3)));
        assert_eq!(login_run(Around::Private, Some(&formalwm)), ("wayland formalwm-uwsm ShojiWM\n".into(), Some(0)));
        let other = |out: &Path| format!("FS_LOGIN_OTHER=set\necho \"[$FS_LOGIN_OTHER]\" > {}\n", out.display());
        assert_eq!(login_run(Around::Private, Some(&other)), ("[]\n".into(), Some(0)));
    }

    #[test]
    fn the_login_script_takes_a_session_only_from_a_private_runtime_dir() {
        for around in [Around::Unset, Around::LinkedDir, Around::GroupWritable, Around::Stuck, Around::LinkedMarker] {
            assert_eq!(login_run(around, Some(&formalwm)), (String::new(), Some(3)));
        }
    }

    #[test]
    fn include_calls_ipc_by_path() {
        let out = hypr_include("local fs_call = \"formalshell-ipc call \"\n", Path::new("/opt/x/bin/formalshell-ipc")).unwrap();
        assert!(out.starts_with(MARKER));
        assert!(out.contains("\"/opt/x/bin/formalshell-ipc call \""));
    }

    #[test]
    fn include_refuses_an_example_without_the_client_literal() {
        assert!(hypr_include("local fs_call = 'formalshell-ipc call '\n", Path::new("/x")).is_err());
    }

    #[test]
    fn own_hyprland_lua_moves_to_the_user_file_once_and_back() {
        let dir = tempfile::tempdir().unwrap();
        let l = layout(dir.path());
        fs::create_dir_all(l.hypr("")).unwrap();
        fs::write(l.hypr("hyprland.lua"), "mine\n").unwrap();
        hypr_entry(&l).unwrap();
        assert_eq!(fs::read_to_string(l.hypr("hypr-user.lua")).unwrap(), "mine\n");
        assert!(is_owned(&l.hypr("hyprland.lua")));
        fs::write(l.hypr("hypr-user.lua"), "edited\n").unwrap();
        hypr_entry(&l).unwrap();
        assert_eq!(fs::read_to_string(l.hypr("hypr-user.lua")).unwrap(), "edited\n");
    }

    #[test]
    fn the_shoji_start_script_imports_its_socket_and_stays_owned() {
        let dir = tempfile::tempdir().unwrap();
        let l = layout(dir.path());
        write_owned(&l.shoji_start(), &shoji_start()).unwrap();
        assert!(is_owned(&l.shoji_start()));
        let body = fs::read_to_string(l.shoji_start()).unwrap();
        assert!(body.contains("unset-environment HYPRLAND_INSTANCE_SIGNATURE SHOJIWM_SOCKET &&"));
        assert!(body.contains("import-environment WAYLAND_DISPLAY HYPRLAND_INSTANCE_SIGNATURE SHOJIWM_SOCKET "));
        remove_owned(&l.shoji_start()).unwrap();
        assert!(!l.shoji_start().exists());
    }

    #[test]
    fn a_foreign_file_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("formalshell.service");
        fs::write(&path, "someone else's\n").unwrap();
        assert!(write_owned(&path, "ours\n").is_err());
        let owned = dir.path().join("x.lua");
        write_owned(&owned, &format!("{MARKER}\none\n")).unwrap();
        write_owned(&owned, &format!("{MARKER}\ntwo\n")).unwrap();
        assert!(fs::read_to_string(&owned).unwrap().ends_with("two\n"));
    }
}
