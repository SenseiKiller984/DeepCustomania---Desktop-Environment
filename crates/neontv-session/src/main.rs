//! `neontv-session`: starts a NeonTV session (what the `wayland-sessions`
//! entry runs).
//!
//! 1. Re-runs itself under `dbus-run-session` when there is no session bus.
//! 2. Sets the session environment (`XDG_CURRENT_DESKTOP=NeonTV`, Wayland
//!    hints for toolkits) unless already set.
//! 3. Starts `neontvd` and waits until it answers.
//! 4. Starts `neontv-compositor` and, once it reports its Wayland socket,
//!    exports the environment to D-Bus and systemd activation.
//! 5. Restarts `neontvd` if it dies (components reconnect by themselves).
//! 6. Ends when the compositor exits (or on SIGTERM/SIGINT/SIGHUP), then
//!    stops `neontvd`.
//!
//! Output of both goes to `$XDG_STATE_HOME/neontv/session.log` (the
//! previous session's log is kept as `session.log.old`).

use clap::Parser;
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Parser, Debug)]
#[command(name = "neontv-session", version, about = "Start a NeonTV session")]
struct Args {
    /// Do not start a D-Bus session bus when none is running.
    #[arg(long)]
    no_dbus: bool,
    /// Log file (default: $XDG_STATE_HOME/neontv/session.log).
    #[arg(long, value_name = "FILE")]
    log: Option<PathBuf>,
    /// Arguments passed to neontv-compositor (after `--`).
    #[arg(last = true)]
    compositor_args: Vec<String>,
}

/// Environment for a Wayland session, set only where the user has not.
const SESSION_ENV: &[(&str, &str)] = &[
    ("XDG_SESSION_TYPE", "wayland"),
    ("XDG_CURRENT_DESKTOP", "NeonTV"),
    ("XDG_SESSION_DESKTOP", "neontv"),
    ("DESKTOP_SESSION", "neontv"),
    ("MOZ_ENABLE_WAYLAND", "1"),
    ("QT_QPA_PLATFORM", "wayland;xcb"),
    ("GDK_BACKEND", "wayland,x11"),
    ("SDL_VIDEODRIVER", "wayland,x11"),
    ("CLUTTER_BACKEND", "wayland"),
    ("ELECTRON_OZONE_PLATFORM_HINT", "auto"),
    ("_JAVA_AWT_WM_NONREPARENTING", "1"),
];

/// Variables exported to D-Bus/systemd activation once the compositor runs.
const EXPORTED: &[&str] =
    &["WAYLAND_DISPLAY", "DISPLAY", "XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE", "XDG_SESSION_DESKTOP", "NEONTV_SOCKET"];

static SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_signal(sig: libc::c_int) {
    SIGNAL.store(sig, Ordering::SeqCst);
}

fn which(prog: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(prog)).find(|f| f.is_file()))
}

/// A NeonTV program: next to this binary first (development builds), then
/// on PATH.
fn program(name: &str) -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join(name)))
        .filter(|p| p.is_file())
        .or_else(|| which(name))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Timestamped lines into the session log.
#[derive(Clone)]
struct Log(Arc<Mutex<File>>);

impl Log {
    fn open(path: &Path) -> std::io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if path.exists() {
            let _ = std::fs::rename(path, path.with_extension("log.old"));
        }
        let f = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self(Arc::new(Mutex::new(f))))
    }

    fn line(&self, who: &str, text: &str) {
        let tm = neontv_config_time();
        let mut f = self.0.lock().expect("log lock");
        let _ = writeln!(f, "{tm} [{who}] {text}");
    }

    /// Copy a child's output into the log, line by line.
    fn pipe(
        &self,
        who: &'static str,
        r: impl std::io::Read + Send + 'static,
        mut also: impl FnMut(&str) + Send + 'static,
    ) {
        let log = self.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(r).lines().map_while(Result::ok) {
                also(&line);
                log.line(who, &line);
            }
        });
    }
}

fn neontv_config_time() -> String {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("{}.{:03}", d.as_secs(), d.subsec_millis())
}

fn spawn(
    log: &Log,
    who: &'static str,
    prog: &Path,
    args: &[String],
    on_stdout: impl FnMut(&str) + Send + 'static,
) -> std::io::Result<Child> {
    let mut child =
        Command::new(prog).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    log.line("session", &format!("started {who} ({}) pid {}", prog.display(), child.id()));
    if let Some(out) = child.stdout.take() {
        log.pipe(who, out, on_stdout);
    }
    if let Some(err) = child.stderr.take() {
        log.pipe(who, err, |_| {});
    }
    Ok(child)
}

/// Wait until neontvd answers on its socket.
fn wait_for_daemon(socket: &Path, child: &mut Child, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(mut c) = neontv_ipc::Client::connect(socket)
            && c.call("neontv.ping", serde_json::Value::Null).is_ok()
        {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("neontvd exited ({status}) before it was ready"));
        }
        if Instant::now() >= deadline {
            return Err(format!("neontvd did not answer on {} within {timeout:?}", socket.display()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn stop(child: &mut Child, grace: Duration) {
    if matches!(child.try_wait(), Ok(None)) {
        // SAFETY: kill(2) on a child we have not reaped.
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
    }
    let _ = child.wait();
}

fn main() -> ExitCode {
    let args = Args::parse();

    // 1. A session bus for portals, polkit agents and notifications.
    if !args.no_dbus
        && std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none()
        && std::env::var_os("NEONTV_SESSION_DBUS").is_none()
        && let Some(drs) = which("dbus-run-session")
    {
        use std::os::unix::process::CommandExt;
        let me = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("neontv-session"));
        let err = Command::new(drs)
            .arg("--")
            .arg(me)
            .args(std::env::args_os().skip(1))
            .env("NEONTV_SESSION_DBUS", "1")
            .exec();
        eprintln!("neontv-session: cannot start dbus-run-session: {err}");
    }

    // 2. Environment.
    for (k, v) in SESSION_ENV {
        if std::env::var_os(k).is_none() {
            // SAFETY: single-threaded at this point; children inherit it.
            unsafe { std::env::set_var(k, v) };
        }
    }
    let socket = neontv_ipc::default_socket_path();
    // SAFETY: as above.
    unsafe { std::env::set_var("NEONTV_SOCKET", &socket) };

    let log_path = args.log.clone().unwrap_or_else(|| neontv_config::xdg::state_home().join("neontv/session.log"));
    let log = match Log::open(&log_path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("neontv-session: cannot open {}: {e}", log_path.display());
            return ExitCode::from(1);
        }
    };
    log.line("session", &format!("NeonTV session {} starting; socket {}", env!("CARGO_PKG_VERSION"), socket.display()));

    for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler only stores into an atomic.
        unsafe {
            libc::signal(sig, on_signal as *const () as libc::sighandler_t);
        }
    }

    // 3. neontvd.
    let daemon_bin = program("neontvd");
    let mut daemon = match spawn(&log, "neontvd", &daemon_bin, &[], |_| {}) {
        Ok(c) => c,
        Err(e) => {
            log.line("session", &format!("cannot start neontvd: {e}"));
            eprintln!("neontv-session: cannot start {}: {e}", daemon_bin.display());
            return ExitCode::from(1);
        }
    };
    if let Err(e) = wait_for_daemon(&socket, &mut daemon, Duration::from_secs(10)) {
        log.line("session", &e);
        eprintln!("neontv-session: {e}");
        stop(&mut daemon, Duration::from_secs(2));
        return ExitCode::from(1);
    }

    // 4. The compositor; export its display once it reports it.
    let comp_bin = program("neontv-compositor");
    let exported = Arc::new(Mutex::new(false));
    let flag = exported.clone();
    let export_log = log.clone();
    let mut compositor = match spawn(&log, "compositor", &comp_bin, &args.compositor_args, move |line| {
        if let Some(display) = line.strip_prefix("WAYLAND_DISPLAY=") {
            // SAFETY: only this reader thread writes the variable, and only once.
            unsafe { std::env::set_var("WAYLAND_DISPLAY", display.trim()) };
            let mut done = flag.lock().expect("flag");
            if !*done {
                *done = true;
                export_environment(&export_log);
            }
        }
    }) {
        Ok(c) => c,
        Err(e) => {
            log.line("session", &format!("cannot start the compositor: {e}"));
            eprintln!("neontv-session: cannot start {}: {e}", comp_bin.display());
            stop(&mut daemon, Duration::from_secs(3));
            return ExitCode::from(1);
        }
    };

    // 5./6. Supervise.
    let mut restarts: VecDeque<Instant> = VecDeque::new();
    let code = loop {
        let sig = SIGNAL.swap(0, Ordering::SeqCst);
        if sig != 0 {
            log.line("session", &format!("signal {sig}: ending the session"));
            stop(&mut compositor, Duration::from_secs(5));
            break 0;
        }
        if let Ok(Some(status)) = compositor.try_wait() {
            log.line("session", &format!("compositor exited ({status})"));
            break status.code().unwrap_or(1);
        }
        if let Ok(Some(status)) = daemon.try_wait() {
            log.line("session", &format!("neontvd exited ({status})"));
            while restarts.front().is_some_and(|t| t.elapsed() > Duration::from_secs(60)) {
                restarts.pop_front();
            }
            if restarts.len() >= 5 {
                log.line("session", "neontvd keeps exiting; leaving it stopped (the session goes on without it)");
                restarts.push_back(Instant::now() + Duration::from_secs(3600));
            } else {
                restarts.push_back(Instant::now());
                match spawn(&log, "neontvd", &daemon_bin, &[], |_| {}) {
                    Ok(c) => daemon = c,
                    Err(e) => log.line("session", &format!("cannot restart neontvd: {e}")),
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    };

    stop(&mut daemon, Duration::from_secs(3));
    log.line("session", "session ended");
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

/// Make D-Bus and systemd user services see the session (portals, polkit
/// agents and other activated services need WAYLAND_DISPLAY).
fn export_environment(log: &Log) {
    let present: Vec<&str> = EXPORTED.iter().copied().filter(|k| std::env::var_os(k).is_some()).collect();
    if let Some(tool) = which("dbus-update-activation-environment") {
        match Command::new(tool).arg("--systemd").args(&present).stdout(Stdio::null()).stderr(Stdio::null()).status() {
            Ok(s) if s.success() => log.line("session", &format!("exported {}", present.join(" "))),
            Ok(s) => log.line("session", &format!("dbus-update-activation-environment failed ({s})")),
            Err(e) => log.line("session", &format!("dbus-update-activation-environment: {e}")),
        }
    }
}
