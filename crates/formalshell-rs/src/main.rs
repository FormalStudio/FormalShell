mod chrome;
mod cmdline;
mod fontconfig;
mod gpu;
mod greeter;
mod input;
mod install;
mod instance;
mod keyboard;
mod ipc;
mod motion;
mod paths;
mod paint;
mod render;
mod runtime;
mod scene;
mod scroll;
mod services;
mod settings;
mod shards;
mod store;
mod surface;
mod surfaces;
mod text;
mod trace;
mod ui;
mod wayland;

use std::time::{Duration, Instant, SystemTime};

use calloop::EventLoop;
use calloop::channel::{self, Event};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::Connection;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;

use runtime::{Msg, Publisher, Runtime};
use wayland::App;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match cmdline::parse(&args) {
        cmdline::Command::Shell => {}
        cmdline::Command::Greeter(rest) => {
            greeter::main(rest);
            return;
        }
        cmdline::Command::Install(cmd, rest) => std::process::exit(install::main(cmd, rest)),
        cmdline::Command::Ipc(rest) => std::process::exit(ipc::client::run(rest)),
        cmdline::Command::Theme(rest) => std::process::exit(ipc::client::run(&cmdline::theme_call(rest))),
        cmdline::Command::Usage => {
            eprint!("{}", cmdline::USAGE);
            std::process::exit(2);
        }
    }
    tune_malloc();
    // Every `t=` in the log counts from here; this line puts that zero on the
    // wall clock, so a cold start reads against the launcher's own stamp.
    let started = trace::start();
    let epoch = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    eprintln!("start epoch_us={}", epoch.as_micros());
    instance::acquire();
    own_process_group();
    trace::phase("instance");
    text::preload();
    let prompter = wayland::lock::preload_login();

    let conn = Connection::connect_to_env().expect("no Wayland compositor to connect to");
    trace::phase("wayland connect");
    let (globals, mut queue) = registry_queue_init::<App>(&conn).expect("wl_registry");
    let qh = queue.handle();
    trace::phase("wayland");
    let config = services::config::read_file();
    gpu::resolve(settings::render_backend(&config), settings::render_device(&config), &conn, &globals);
    trace::phase("render");

    let mut event_loop: EventLoop<'static, App> = EventLoop::try_new().expect("event loop");
    let handle = event_loop.handle();
    let mut app = App::new(conn.display(), &globals, &qh, handle.clone(), Runtime::default(), started, motion_scale(), prompter);
    app.warm_bar_faces();
    trace::phase("app");
    // The bar's configure, and the layout it asks for, are handled before
    // the services start: their opening burst of diffs would otherwise
    // reach the loop ahead of the configure and hold the first frame back.
    queue.roundtrip(&mut app).expect("the compositor's first configures");
    WaylandSource::new(conn.clone(), queue).insert(handle.clone()).expect("wayland source");

    let (sender, inbox) = channel::channel::<Msg>();
    handle
        .insert_source(inbox, |event, _, app| {
            if let Event::Msg(msg) = event {
                app.receive(msg);
            }
        })
        .expect("runtime channel");
    app.runtime.start(Publisher::new(sender), services::start);
    trace::phase("runtime");
    gpu::watch(&handle, App::gpu_up);
    ipc::listen(&handle);

    ahead_of_batch_work();
    let signal = event_loop.get_signal();
    let mut cpu_mark = thread_cpu_us();
    let ended = event_loop.run(None, &mut app, |app| {
        // A dispatch that ran the thread past half a frame is one line, read
        // off the thread's own CPU clock so the wait for events is not counted.
        let cpu = thread_cpu_us();
        let ran = Duration::from_micros((cpu - cpu_mark).max(0) as u64);
        trace::slow("dispatch", ran, format_args!("cpu_us={}", ran.as_micros()));
        // A present that holds the thread past half a frame is one line.
        let t0 = Instant::now();
        app.present();
        trace::slow_present(t0.elapsed());
        // calloop polls with no timeout even with idles queued, so the
        // next turn has to be woken.
        if std::mem::take(&mut app.again) {
            signal.wakeup();
        }
        if app.exit {
            signal.stop();
        }
        hold_rttime();
        cpu_mark = thread_cpu_us();
    });
    app.report_exit();
    reap_children();
    if let Err(err) = ended {
        eprintln!("event loop: {err}");
    }
}

/// `FORMALSHELL_SMOKE_MOTION_SCALE`, a percentage of every motion clock, for
/// a leg that has to photograph the first frames of something the shell
/// does at start, before `debug motionScale` can reach it.
fn motion_scale() -> f64 {
    std::env::var("FORMALSHELL_SMOKE_MOTION_SCALE").ok().and_then(|v| v.parse::<f64>().ok()).map_or(1.0, |p| p / 100.0)
}

/// glibc's mmap threshold climbs to 32 MiB once a large block is freed, and
/// a canvas or scene after that comes out of the heap and stays in RSS
/// after it is dropped (the screensaver's, the launcher's). Pinned, every
/// such buffer is its own mapping, gone with its owner. An arena a thread:
/// with one, the drawing thread waited on its lock (6 to 13ms at a time on
/// g815 under load) whenever a worker was switched out holding it. 32 is
/// past the threads the shell runs, so the main arena stays the drawing
/// thread's own; the same live set holds about a megabyte more.
fn tune_malloc() {
    #[cfg(target_env = "gnu")]
    // SAFETY: mallopt only sets allocator parameters, before any thread.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 256 * 1024);
        libc::mallopt(libc::M_ARENA_MAX, 32);
    }
}

/// Puts the calling thread, the one that draws, in the round-robin class
/// at the lowest priority, where compositors put theirs: as a normal task
/// it waits its turn behind a compile on every core, and a frame callback
/// was answered 3 to 9ms late on g815 at a load of 17. Where the session's
/// RLIMIT_RTPRIO allows none it stays as it was. Threads and children
/// started after it are normal tasks again (SCHED_RESET_ON_FORK).
fn ahead_of_batch_work() {
    let param = libc::sched_param { sched_priority: 1 };
    // SAFETY: a valid parameter block, for the calling thread alone.
    let set = unsafe { libc::sched_setscheduler(0, libc::SCHED_RR | libc::SCHED_RESET_ON_FORK, &param) };
    if set == 0 {
        REALTIME.store(true, std::sync::atomic::Ordering::Relaxed);
        // SAFETY: a plain syscall.
        REALTIME_TIDS[0].store(unsafe { libc::syscall(libc::SYS_gettid) } as i32, std::sync::atomic::Ordering::Relaxed);
        stay_under_rttime();
        eprintln!("formalshell: the drawing thread runs SCHED_RR 1");
    }
}

/// The drawing thread's id, then NVIDIA's once [`driver_threads_ahead`] ran.
static REALTIME_TIDS: [std::sync::atomic::AtomicI32; 2] = [std::sync::atomic::AtomicI32::new(0), std::sync::atomic::AtomicI32::new(0)];

/// RLIMIT_RTTIME's soft and hard values as [`hold_rttime`] last set them.
static RTTIME: [std::sync::atomic::AtomicU64; 2] = [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

/// A round-robin thread under a finite RLIMIT_RTTIME that runs that long
/// without a blocking call is sent SIGKILL, and frames drawn back to back
/// never block (Radio Atlas's globe under a drag killed the shell within
/// seconds). The kernel sends SIGXCPU at the soft limit first, which
/// [`on_rttime`] answers; [`hold_rttime`] keeps that limit under the hard
/// one.
fn stay_under_rttime() {
    // SAFETY: a zeroed sigaction is valid, and the handler makes
    // async-signal-safe calls only.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_rttime as *const () as libc::sighandler_t;
        action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
        libc::sigaction(libc::SIGXCPU, &action, std::ptr::null_mut());
    }
    hold_rttime();
}

/// Puts the soft RLIMIT_RTTIME at a quarter of the hard one. Every turn of
/// the loop, since the limit is not the session's: PipeWire's client
/// library sets both to 200ms from a thread of its own once it connects,
/// some time after the shell starts and again whenever it reconnects.
fn hold_rttime() {
    use std::sync::atomic::Ordering::Relaxed;
    if !REALTIME.load(Relaxed) {
        return;
    }
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: a valid out pointer, then a valid limit.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_RTTIME, &mut limit) != 0 || limit.rlim_max == libc::RLIM_INFINITY || limit.rlim_cur == limit.rlim_max / 4 {
            return;
        }
        limit.rlim_cur = limit.rlim_max / 4;
        RTTIME[0].store(limit.rlim_cur, Relaxed);
        RTTIME[1].store(limit.rlim_max, Relaxed);
        libc::setrlimit(libc::RLIMIT_RTTIME, &limit);
    }
}

/// The kernel counts a round-robin thread's time from its last wakeup, so
/// a sleep of any length starts the count again. Its SIGXCPU goes to the
/// process, to whichever thread takes it: that one puts the soft limit
/// back (the kernel adds a second to it with each signal, past the hard
/// one) and passes the signal to the round-robin threads, which sleep.
/// 100us, since a 1ns sleep returns without leaving the run queue and the
/// count went on to the hard limit.
extern "C" fn on_rttime(_sig: libc::c_int, info: *mut libc::siginfo_t, _context: *mut libc::c_void) {
    use std::sync::atomic::Ordering::Relaxed;
    // SAFETY: async-signal-safe calls only, errno put back after them.
    unsafe {
        let errno = *libc::__errno_location();
        let me = libc::syscall(libc::SYS_gettid) as i32;
        if (*info).si_code != libc::SI_TKILL {
            let limit = libc::rlimit { rlim_cur: RTTIME[0].load(Relaxed), rlim_max: RTTIME[1].load(Relaxed) };
            if limit.rlim_max != 0 {
                libc::setrlimit(libc::RLIMIT_RTTIME, &limit);
            }
            for tid in REALTIME_TIDS.iter().map(|t| t.load(Relaxed)).filter(|&t| t != 0 && t != me) {
                libc::syscall(libc::SYS_tgkill, libc::getpid(), tid, libc::SIGXCPU);
            }
        }
        let moment = libc::timespec { tv_sec: 0, tv_nsec: 100_000 };
        libc::nanosleep(&moment, std::ptr::null_mut());
        *libc::__errno_location() = errno;
    }
}

/// Whether [`ahead_of_batch_work`] took.
static REALTIME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// NVIDIA's Vulkan driver runs a thread of its own (`[vkrt] Analysis`) that takes
/// glibc's main arena lock as often as the drawing thread does (12,000
/// times each in four minutes on g815). Left a normal task it is switched
/// out holding it, and the drawing thread waits 4 to 13ms for the lock, so
/// it joins the drawing thread's class once the device is up.
pub(crate) fn driver_threads_ahead() {
    if !REALTIME.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else { return };
    for task in tasks.flatten() {
        let comm = std::fs::read_to_string(task.path().join("comm")).unwrap_or_default();
        let Some(tid) = task.file_name().to_str().and_then(|t| t.parse::<libc::pid_t>().ok()) else { continue };
        if comm.starts_with("[vkrt]") {
            let param = libc::sched_param { sched_priority: 1 };
            // SAFETY: a valid parameter block, for a thread of this process.
            unsafe { libc::sched_setscheduler(tid, libc::SCHED_RR | libc::SCHED_RESET_ON_FORK, &param) };
            REALTIME_TIDS[1].store(tid, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// CPU time the calling thread has run, in microseconds.
pub(crate) fn thread_cpu_us() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid out pointer, for the calling thread's own clock.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    ts.tv_sec * 1_000_000 + ts.tv_nsec / 1000
}

/// The shell leads a process group of its own, which every child it starts
/// joins, so its way out (an exit, a SIGTERM, a SIGINT, a SIGHUP) takes
/// them along: `PR_SET_PDEATHSIG` alone misses a child's own children.
fn own_process_group() {
    // SAFETY: plain syscalls; the handler only makes async-signal-safe ones.
    unsafe {
        libc::setpgid(0, 0);
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::signal(sig, on_exit_signal as *const () as libc::sighandler_t);
        }
    }
}

extern "C" fn on_exit_signal(sig: libc::c_int) {
    // SAFETY: async-signal-safe calls only. With its handler gone, the
    // signal the group gets ends the shell as well.
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        if libc::getpgrp() == libc::getpid() {
            libc::kill(0, sig);
        } else {
            libc::raise(sig);
        }
    }
}

/// SIGTERM to every child still running, from the group the shell leads.
fn reap_children() {
    // SAFETY: plain syscalls on the shell's own group.
    unsafe {
        if libc::getpgrp() == libc::getpid() {
            libc::signal(libc::SIGTERM, libc::SIG_IGN);
            libc::kill(0, libc::SIGTERM);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second of unbroken work on the drawing thread, five times the
    /// session's RLIMIT_RTTIME, which the kernel answers with SIGKILL
    /// unless the thread sleeps in between.
    #[test]
    #[ignore = "needs RLIMIT_RTPRIO 1"]
    fn the_drawing_thread_outlives_its_realtime_limit() {
        ahead_of_batch_work();
        assert!(REALTIME.load(std::sync::atomic::Ordering::Relaxed), "RLIMIT_RTPRIO allows no SCHED_RR");
        // PipeWire's write, landing after the thread went round-robin.
        let late = libc::rlimit { rlim_cur: 200_000, rlim_max: 200_000 };
        // SAFETY: a valid limit.
        unsafe { libc::setrlimit(libc::RLIMIT_RTTIME, &late) };
        hold_rttime();
        let start = thread_cpu_us();
        while thread_cpu_us() - start < 1_000_000 {
            std::hint::spin_loop();
        }
        // SAFETY: a plain syscall for the calling thread.
        let policy = unsafe { libc::sched_getscheduler(0) };
        assert_eq!(policy & !libc::SCHED_RESET_ON_FORK, libc::SCHED_RR);
    }
}
