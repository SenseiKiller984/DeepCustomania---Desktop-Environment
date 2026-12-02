//! End-to-end: `neontv-session` starts neontvd and the (headless)
//! compositor, restarts neontvd when it dies, and shuts everything down on
//! SIGTERM. Needs neontvd and the compositor next to this binary (built by
//! `cargo test --workspace`); skipped otherwise.

use neontv_ipc::Client;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn wait_until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn connect(sock: &Path) -> Option<Client> {
    let c = Client::connect(sock).ok()?;
    c.set_timeout(Some(Duration::from_secs(5))).ok()?;
    Some(c)
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[test]
fn session_end_to_end() {
    let session_bin = PathBuf::from(env!("CARGO_BIN_EXE_neontv-session"));
    let bin_dir = session_bin.parent().unwrap().to_path_buf();
    for b in ["neontvd", "neontv-compositor"] {
        if !bin_dir.join(b).is_file() {
            eprintln!("skipping: {b} not built (run cargo test --workspace)");
            return;
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::create_dir_all(dir.path().join("config/neontv")).unwrap();
    std::fs::write(dir.path().join("config/neontv/neontv.toml"), "[session]\nautostart = []\n").unwrap();
    let log = dir.path().join("session.log");

    let mut session = Command::new(&session_bin)
        .args(["--no-dbus", "--log"])
        .arg(&log)
        .args(["--", "--backend", "headless", "--size", "640x360"])
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("XDG_CONFIG_HOME", dir.path().join("config"))
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .env("XDG_CACHE_HOME", dir.path().join("cache"))
        .env("XDG_DATA_HOME", dir.path().join("data"))
        .env_remove("NEONTV_SOCKET")
        .env_remove("WAYLAND_DISPLAY")
        .env("NEONTV_LOG", "warn")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let sock = runtime.join("neontv/neontv.sock");

    // neontvd and the compositor come up; the compositor serves the grid.
    let mut c = wait_until("compositor via neontvd", || {
        let mut c = connect(&sock)?;
        c.call("grid.state", Value::Null).ok()?;
        Some(c)
    });
    let state = c.call("compositor.state", Value::Null).unwrap();
    assert_eq!(state["backend"], "headless");
    let hello = c.call("neontv.hello", json!({"client": "session-test"})).unwrap();
    let daemon_pid = hello["pid"].as_i64().unwrap() as i32;

    // neontvd dies: the session starts a new one and the compositor reconnects.
    drop(c);
    // SAFETY: plain kill of a process we know.
    unsafe { libc::kill(daemon_pid, libc::SIGKILL) };
    let mut c = wait_until("a new neontvd with the compositor back", || {
        let mut c = connect(&sock)?;
        let hello = c.call("neontv.hello", json!({"client": "session-test"})).ok()?;
        if hello["pid"].as_i64()? as i32 == daemon_pid {
            return None;
        }
        c.call("grid.state", Value::Null).ok()?;
        Some(c)
    });
    let new_pid = c.call("neontv.hello", json!({"client": "session-test"})).unwrap()["pid"].as_i64().unwrap() as i32;
    drop(c);

    // SIGTERM ends the session cleanly.
    // SAFETY: as above.
    unsafe { libc::kill(session.id() as i32, libc::SIGTERM) };
    let status = wait_until("session exit", || session.try_wait().ok().flatten());
    assert!(status.success(), "session exit status {status:?}");
    wait_until("neontvd stopped", || (!alive(new_pid)).then_some(()));
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.contains("started neontvd"), "{text}");
    assert!(text.contains("started compositor"), "{text}");
}
