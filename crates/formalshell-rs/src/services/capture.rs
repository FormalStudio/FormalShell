//! The children the capture family runs (slurp, grim, tesseract, wf-recorder,
//! ffmpeg, the player), spawned and read on the service thread. Each one
//! reports its pid as it starts and its whole answer as it exits; the UI
//! thread owns every decision about both, in `wayland::capture_host`. The
//! pool jobs that read and write files (a shot's crop, a notification's
//! picture) run here too.

use std::cell::Cell;
use std::time::Duration;

use crate::runtime::Ctx;
use crate::services::proc;
use crate::store::Diff;

/// Which step a child is. The UI matches an answer to the step that is
/// still waiting for it by this and the run's generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    ShotGrab,
    Freeze,
    GrabSlurp,
    /// grim photographing a geometry for a recognition.
    OcrGrab,
    /// Recognised text onto the clipboard.
    TextCopy,
    Pick,
    Copy,
    RecSlurp,
    Mkdir,
    Audio,
    WebcamList,
    Recorder,
    Unload,
    ProbeVideo,
    ProbeAudio,
    Finalize,
    FinalizeCleanup,
    Preview,
    Player,
    Palette,
    Gif,
    /// A long shot's frame of a region.
    ScrollGrab,
    /// A shot or a recording handed to `xdg-open`.
    Open,
    Quiet,
}

#[derive(Clone, Debug)]
pub struct Exit {
    pub job: Job,
    pub generation: u64,
    /// False when the binary never started (QProcess's FailedToStart).
    pub started: bool,
    /// The exit code, or -1 for a child a signal ended.
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    /// Whatever the caller tagged the run with (a freeze's output name).
    pub tag: String,
}

#[derive(Clone, Debug)]
pub enum Event {
    Spawned { generation: u64, pid: u32 },
    Exited(Exit),
    /// A freeze decoded off the UI thread.
    Frame { generation: u64, output: String, frame: Option<crate::scene::Bitmap> },
    /// A shot cut out of its freeze, or an editor's picture written with
    /// its annotations, off the UI thread: the file, or why not.
    Cropped { generation: u64, result: Result<String, String> },
    /// A file the editor opens, decoded off the UI thread.
    Picture { generation: u64, frame: Option<crate::scene::Bitmap> },
    /// A notification's picture, loaded off the UI thread.
    Image { id: fs_types::NotificationId, raw: Option<crate::services::icons::Raw> },
    /// A capture's thumbnail picture, fitted off the UI thread: the picture
    /// and its logical size, none when the file could not be read.
    Thumb { generation: u64, picture: Option<(crate::scene::Bitmap, (i32, i32))> },
    /// A recognition's words in the picture's pixels, or why there are none.
    Read { generation: u64, result: Result<fs_system::capture::ocr::Page, String> },
}

/// What one of the family's notification actions does once picked.
#[derive(Clone, Debug)]
pub enum Act {
    Play(String),
    Gif(String),
}

/// state.json's `capture`: the overlay's toggles as they were last left.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Prefs {
    pub annotate: bool,
    /// Seconds, 0 for none.
    pub timer: u32,
    pub pointer: bool,
    /// `none`, `desktop` or `desktopmic`, as `record` takes it.
    pub audio: String,
    /// The editor's last tool, its ink by swatch name and its width, 0 to 2.
    pub tool: String,
    pub color: String,
    pub width: usize,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { annotate: false, timer: 0, pointer: false, audio: "none".into(), tool: "select".into(), color: "strawberry".into(), width: 1 }
    }
}

/// Events waiting for the UI thread to act on them, in arrival order.
#[derive(Default)]
pub struct Inbox {
    pub events: Vec<Event>,
}

impl Inbox {
    pub fn apply(&mut self, event: Event) -> bool {
        self.events.push(event);
        true
    }
}

/// One child to run: argv, extra environment, and what to call it.
pub struct Run {
    pub job: Job,
    pub generation: u64,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub tag: String,
}

impl Run {
    pub fn new(job: Job, generation: u64, argv: Vec<String>) -> Self {
        Self { job, generation, argv, env: Vec::new(), tag: String::new() }
    }

    pub fn env(mut self, key: &str, value: impl Into<String>) -> Self {
        self.env.push((key.to_owned(), value.into()));
        self
    }

    pub fn tag(mut self, tag: impl Into<String>) -> Self {
        self.tag = tag.into();
        self
    }

    /// The default sink's monitor as the recording device, or with
    /// `with_mic` a null sink fed by that monitor and the default microphone
    /// through two loopbacks. Prints the loaded pactl module ids on the first
    /// line and the device on the second ([`parse_audio_setup`]); exits 4 when
    /// pactl cannot say, 5 when the default source is a monitor.
    pub fn audio(generation: u64, with_mic: bool) -> Self {
        let desktop = concat!(
            "sink=$(pactl get-default-sink) || exit 4\n",
            "[ -n \"$sink\" ] || exit 4\n",
            "printf '\\n%s.monitor\\n' \"$sink\"\n",
        );
        let desktop_mic = concat!(
            "sink=$(pactl get-default-sink) || exit 4\n",
            "src=$(pactl get-default-source) || exit 4\n",
            "[ -n \"$sink\" ] && [ -n \"$src\" ] || exit 4\n",
            "case \"$src\" in *.monitor) exit 5 ;; esac\n",
            "m1=$(pactl load-module module-null-sink sink_name=\"$FS_MIX\" sink_properties=device.description=\"$FS_MIX\") || exit 4\n",
            "m2=$(pactl load-module module-loopback source=\"$sink\".monitor sink=\"$FS_MIX\" latency_msec=50) || { pactl unload-module \"$m1\"; exit 4; }\n",
            "m3=$(pactl load-module module-loopback source=\"$src\" sink=\"$FS_MIX\" latency_msec=50) || { pactl unload-module \"$m2\"; pactl unload-module \"$m1\"; exit 4; }\n",
            "printf '%s %s %s\\n%s.monitor\\n' \"$m1\" \"$m2\" \"$m3\" \"$FS_MIX\"\n",
        );
        Self::sh(Job::Audio, generation, if with_mic { desktop_mic } else { desktop }).env("FS_MIX", fs_system::capture::MIX_SINK)
    }

    /// `sh -c <script>`: values ride the
    /// environment, never the script text.
    pub fn sh(job: Job, generation: u64, script: &str) -> Self {
        Self::new(job, generation, vec!["sh".into(), "-c".into(), script.into()])
    }
}

pub fn start(ctx: &Ctx, run: Run) {
    ctx.spawn(child(ctx.clone(), run));
}

async fn child(ctx: Ctx, run: Run) {
    let Run { job, generation, argv, env, tag } = run;
    let started = Cell::new(false);
    // A recording or a player runs for as long as the user keeps it.
    let done = proc::Run::new(&argv, Duration::MAX)
        .env(env)
        .stderr()
        .until_exit()
        .on_spawn(|pid| {
            started.set(true);
            ctx.publish(Diff::Capture(Event::Spawned { generation, pid }));
        })
        .run()
        .await;
    let started = started.get();
    let code = if started { done.code } else { -1 };
    ctx.publish(Diff::Capture(Event::Exited(Exit { job, generation, started, code, stdout: done.stdout, stderr: done.stderr, tag })));
}

/// A shot's selection, in the freeze's own pixels, and where it goes.
pub struct Crop {
    pub src: String,
    pub dest: String,
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

/// Cuts the selection out of its freeze on the pool, landing as
/// [`Event::Cropped`]: the file, or why not.
pub fn crop(ctx: &Ctx, generation: u64, crop: Crop) {
    let Crop { src, dest, x0, y0, x1, y1 } = crop;
    let job = ctx.pool().run(move || -> Result<String, String> {
        if x1 <= x0 || y1 <= y0 {
            return Err("the selection is empty".into());
        }
        let img = image::open(&src).map_err(|e| format!("{src}: {e}"))?;
        if let Some(dir) = std::path::Path::new(&dest).parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        img.crop_imm(x0, y0, x1 - x0, y1 - y0).save(&dest).map_err(|e| format!("{dest}: {e}"))?;
        Ok(dest)
    });
    let publisher = ctx.publisher().clone();
    ctx.spawn(async move {
        let result = job.await.unwrap_or_else(|| Err("the crop did not run".into()));
        publisher.publish(Diff::Capture(Event::Cropped { generation, result }));
    });
}

/// An editor's picture: the base's box with its annotations drawn over at
/// the base's own pixels, written as a PNG.
pub struct Export {
    pub base: crate::scene::Bitmap,
    pub crop: (i32, i32, i32, i32),
    pub pieces: Vec<crate::surfaces::capture::marks::Piece>,
    pub dest: String,
    /// A window shot's cast, in the picture's pixels; `crop` already
    /// carries its margin.
    pub shadow: Vec<crate::scene::Cast>,
}

/// Draws and writes an [`Export`] on the pool, landing as
/// [`Event::Cropped`].
pub fn export(ctx: &Ctx, generation: u64, export: Export) {
    let Export { base, crop, pieces, dest, shadow } = export;
    let job = ctx.pool().run(move || -> Result<String, String> {
        if crop.2 <= crop.0 || crop.3 <= crop.1 {
            return Err("the selection is empty".into());
        }
        let (w, h, px) = crate::surfaces::capture::marks::render(&base, crop, &pieces, &shadow);
        let img = image::RgbaImage::from_raw(w, h, px).ok_or("the picture did not draw")?;
        if let Some(dir) = std::path::Path::new(&dest).parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        img.save(&dest).map_err(|e| format!("{dest}: {e}"))?;
        Ok(dest)
    });
    let publisher = ctx.publisher().clone();
    ctx.spawn(async move {
        let result = job.await.unwrap_or_else(|| Err("the export did not run".into()));
        publisher.publish(Diff::Capture(Event::Cropped { generation, result }));
    });
}

/// A file decoded for the editor on the pool, landing as
/// [`Event::Picture`].
pub fn load(ctx: &Ctx, generation: u64, path: String) {
    let job = ctx.pool().run(move || {
        let img = image::open(&path).ok()?.to_rgba8();
        let (w, h) = img.dimensions();
        Some(crate::scene::Bitmap::from_rgba(u16::try_from(w).ok()?, u16::try_from(h).ok()?, img.into_raw()))
    });
    let publisher = ctx.publisher().clone();
    ctx.spawn(async move {
        let frame = job.await.flatten();
        publisher.publish(Diff::Capture(Event::Picture { generation, frame }));
    });
}

/// A capture's picture fitted into `fit` logical pixels on the pool, never
/// enlarged, at `scale` device pixels to the logical one, landing as
/// [`Event::Thumb`]. `remove` deletes the file once read (a recording's
/// preview frame).
pub fn thumb(ctx: &Ctx, generation: u64, path: String, scale: f64, fit: (f64, f64), remove: bool) {
    let job = ctx.pool().run(move || {
        let img = image::open(&path).ok();
        if remove {
            let _ = std::fs::remove_file(&path);
        }
        let img = img?;
        let (lw, lh) = (f64::from(img.width()) / scale, f64::from(img.height()) / scale);
        let k = (fit.0 / lw).min(fit.1 / lh).min(1.0);
        let size = ((lw * k).round().max(1.0) as i32, (lh * k).round().max(1.0) as i32);
        let (pw, ph) = ((f64::from(size.0) * scale).round().max(1.0) as u32, (f64::from(size.1) * scale).round().max(1.0) as u32);
        let fitted = if (pw, ph) == (img.width(), img.height()) { img.into_rgba8() } else { img.resize_exact(pw, ph, image::imageops::FilterType::Lanczos3).into_rgba8() };
        let bitmap = crate::scene::Bitmap::from_rgba(u16::try_from(pw).ok()?, u16::try_from(ph).ok()?, fitted.into_raw());
        Some((bitmap, size))
    });
    let publisher = ctx.publisher().clone();
    ctx.spawn(async move {
        let picture = job.await.flatten();
        publisher.publish(Diff::Capture(Event::Thumb { generation, picture }));
    });
}

/// What a recognition reads, every box in the picture's own pixels.
pub enum Source {
    /// A box of a picture already in memory (an editor's base).
    Bitmap { bitmap: crate::scene::Bitmap, crop: (i32, i32, i32, i32) },
    /// A box of a PNG on disk (an output's freeze).
    Crop(Crop),
    /// A whole file, removed once read with `remove`.
    File { path: String, remove: bool },
}

/// Pictures up to this many pixels are read at twice their size: screen
/// text is small for tesseract, which wants an x-height past 20 pixels.
/// The upscale is Lanczos: Catmull-Rom's edges lost a whole dark window's
/// lines to tesseract's page segmentation on a light desktop.
const UPSCALE_UNDER: u64 = 2_500_000;

/// The source as grey PNG bytes ready for tesseract, as it is and
/// inverted, with the upscale and the crop's origin that map its boxes
/// back. A screen mixes light and dark grounds, and tesseract segments a
/// dark window on a light page as one picture with no lines in it, so
/// each polarity gets a read of its own.
fn prepare(source: Source) -> Result<([Vec<u8>; 2], f64, f64, f64), String> {
    let (grey, dx, dy) = match source {
        Source::Bitmap { bitmap, crop } => {
            let pm = &bitmap.pixmap;
            let (w, h) = (i32::from(pm.width()), i32::from(pm.height()));
            let (x0, y0, x1, y1) = (crop.0.clamp(0, w), crop.1.clamp(0, h), crop.2.clamp(0, w), crop.3.clamp(0, h));
            if x1 <= x0 || y1 <= y0 {
                return Err("the selection is empty".into());
            }
            let data = pm.data_as_u8_slice();
            let grey = image::GrayImage::from_fn((x1 - x0) as u32, (y1 - y0) as u32, |x, y| {
                let i = (((y as i32 + y0) * w + x as i32 + x0) * 4) as usize;
                image::Luma([luma(data[i], data[i + 1], data[i + 2])])
            });
            (grey, f64::from(x0), f64::from(y0))
        }
        Source::Crop(Crop { src, x0, y0, x1, y1, .. }) => {
            if x1 <= x0 || y1 <= y0 {
                return Err("the selection is empty".into());
            }
            let img = image::open(&src).map_err(|e| format!("{src}: {e}"))?;
            (img.crop_imm(x0, y0, x1 - x0, y1 - y0).to_luma8(), 0.0, 0.0)
        }
        Source::File { path, remove } => {
            let img = image::open(&path).map_err(|e| format!("{path}: {e}"));
            if remove {
                let _ = std::fs::remove_file(&path);
            }
            (img?.to_luma8(), 0.0, 0.0)
        }
    };
    let mut grey = grey;
    let n = u64::from(grey.width()) * u64::from(grey.height());
    if n == 0 {
        return Err("the selection is empty".into());
    }
    let k = if n <= UPSCALE_UNDER { 2u32 } else { 1 };
    if k > 1 {
        grey = image::imageops::resize(&grey, grey.width() * k, grey.height() * k, image::imageops::FilterType::Lanczos3);
    }
    let encode = |g: &image::GrayImage| {
        let mut png = Vec::new();
        g.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).map(|()| png).map_err(|e| e.to_string())
    };
    let plain = encode(&grey)?;
    image::imageops::invert(&mut grey);
    Ok(([plain, encode(&grey)?], f64::from(k), dx, dy))
}

fn luma(r: u8, g: u8, b: u8) -> u8 {
    ((u32::from(r) * 2126 + u32::from(g) * 7152 + u32::from(b) * 722) / 10000) as u8
}

/// Recognises `source` in `lang`: the picture prepared on the pool, then
/// tesseract fed each polarity on stdin, the second read filling in the
/// lines the first missed, landing as [`Event::Read`].
pub fn read(ctx: &Ctx, generation: u64, source: Source, lang: String) {
    use fs_system::capture::ocr;
    let job = ctx.pool().run(move || prepare(source));
    let publisher = ctx.publisher().clone();
    ctx.spawn(async move {
        let result = async {
            let ([plain, inverted], k, dx, dy) = job.await.unwrap_or_else(|| Err("the picture did not load".into()))?;
            let argv = ocr::argv(&lang);
            let mut page = ocr::Page::default();
            let mut missing = None;
            for png in [plain, inverted] {
                let done = proc::Run::new(&argv, Duration::from_secs(60)).stdin(png).stderr().run().await;
                missing = ocr::missing_language(&done.stderr).map(|l| format!("needs {l} language data"));
                if done.code == proc::MISSING {
                    return Err("tesseract is not installed".into());
                }
                if done.code != 0 {
                    return Err(missing.unwrap_or_else(|| or_code(&done.stderr, format!("tesseract exited {}", done.code))));
                }
                page = page.merge(ocr::parse_tsv(&done.stdout, ocr::MIN_CONFIDENCE));
            }
            let page = page.place(k, dx, dy);
            match missing {
                Some(why) if page.is_empty() => Err(why),
                _ => Ok(page),
            }
        }
        .await;
        publisher.publish(Diff::Capture(Event::Read { generation, result }));
    });
}

/// A notification's picture loaded on the pool, landing as [`Event::Image`].
pub fn picture(ctx: &Ctx, id: fs_types::NotificationId, path: String) {
    let job = ctx.pool().run(move || crate::services::icons::load(std::path::Path::new(&path)));
    let publisher = ctx.publisher().clone();
    ctx.spawn(async move {
        let raw = job.await.flatten();
        publisher.publish(Diff::Capture(Event::Image { id, raw }));
    });
}

/// A child's stderr as the reason it failed, else `fallback`.
pub fn or_code(text: &str, fallback: String) -> String {
    match text.trim() {
        "" => fallback,
        t => t.to_owned(),
    }
}

/// SIGTERM, which wf-recorder and slurp both treat as a graceful end.
pub fn terminate(pid: u32) {
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
}

pub fn kill(pid: u32) {
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioSetup {
    pub modules: Vec<f64>,
    pub device: String,
}

/// [`Run::audio`]'s two-line answer: the pactl module ids it loaded (blank
/// when it loaded none) on the first line, the device wf-recorder should
/// record on the second. Anything else is a failed setup, reported as an empty
/// device so the caller never starts a recording that silently captures
/// nothing.
pub fn parse_audio_setup(text: &str) -> AudioSetup {
    let mut lines = text.split('\n');
    let mut modules = Vec::new();
    for part in lines.next().unwrap_or("").split_whitespace() {
        match part.parse::<u64>() {
            Ok(id) if part.bytes().all(|b| b.is_ascii_digit()) => modules.push(id as f64),
            _ => return AudioSetup { modules: Vec::new(), device: String::new() },
        }
    }
    AudioSetup { modules, device: lines.next().unwrap_or("").trim().to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_audio_setup_reads_modules_then_device() {
        let mic = parse_audio_setup("41 42 43\nformalshell-mix.monitor\n");
        assert_eq!(mic.modules.len(), 3);
        assert_eq!(mic.modules[0], 41.0);
        assert_eq!(mic.modules[2], 43.0);
        assert_eq!(mic.device, "formalshell-mix.monitor");

        let desktop = parse_audio_setup("\nalsa_output.pci-0000_00_1f.3.analog-stereo.monitor\n");
        assert_eq!(desktop.modules.len(), 0);
        assert_eq!(desktop.device, "alsa_output.pci-0000_00_1f.3.analog-stereo.monitor");
    }

    #[test]
    fn parse_audio_setup_reports_no_device_on_a_failed_setup() {
        assert_eq!(parse_audio_setup("").device, "");
        assert_eq!(parse_audio_setup("\n").device, "");
        assert_eq!(parse_audio_setup("41 42 43\n").device, "");
        let broken = parse_audio_setup("41 oops\nformalshell-mix.monitor\n");
        assert_eq!(broken.modules.len(), 0);
        assert_eq!(broken.device, "");
    }
}
