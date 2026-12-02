//! End-to-end: NeonBoard and NeonAvatar in the headless compositor. With
//! two profiles the shell asks who is here; the board's corner button
//! shows unread notices; the board channel shows the day, posts memos as
//! the active profile and marks notices read once seen; time spent in the
//! channel is counted. Needs the compositor next to this binary (built by
//! `cargo test --workspace`); skipped otherwise.

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Kill(Child);

impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(80));
    }
}

#[test]
fn board_and_profiles_in_the_shell() {
    let app_bin = PathBuf::from(env!("CARGO_BIN_EXE_neontv-board"));
    let bin_dir = app_bin.parent().unwrap().to_path_buf();
    let comp_bin = bin_dir.join("neontv-compositor");
    if !comp_bin.is_file() {
        eprintln!("skipping: {} not built (run cargo test --workspace)", comp_bin.display());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    let file = dir.path().join("neontv.toml");
    std::fs::write(&file, "[session]\nautostart = []\n").unwrap();
    let sock = runtime.join("neontv.sock");
    let daemon = DaemonHandle::spawn(Options {
        sources: Sources::isolated(file),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("data/neontv")),
    })
    .unwrap();
    let mut c = Client::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(10))).unwrap();
    c.call("profile.create", json!({"name": "Ada"})).unwrap();
    c.call("profile.create", json!({"name": "Bo"})).unwrap();

    let path = std::env::join_paths(
        std::iter::once(bin_dir.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap();
    let wl_name = format!("neontv-board-test-{}", std::process::id());
    let _comp = Kill(
        Command::new(&comp_bin)
            .args(["--backend", "headless", "--size", "1280x720", "--socket-name", &wl_name, "--ipc-socket"])
            .arg(&sock)
            .env("PATH", path)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_CACHE_HOME", dir.path().join("cache"))
            .env("XDG_DATA_HOME", dir.path().join("data"))
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .env("SLINT_BACKEND", "winit-software")
            .env("NEONTV_ACTIVITY_INTERVAL_MS", "300")
            .env("NEONTV_LOG", "warn")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );

    // ── Who's here? Two profiles: the shell asks after start-up.
    let p = wait_until("the picker", || {
        let p = c.call("picker.state", Value::Null).ok()?;
        (p["picker"] == 0).then_some(p)
    });
    assert_eq!((p["count"].as_u64(), p["active"].as_str()), (Some(2), Some("p1")));
    c.call("compositor.key", json!({"codes": [106]})).unwrap(); // Right
    assert_eq!(c.call("picker.state", Value::Null).unwrap()["picker"], 1);
    c.call("compositor.key", json!({"codes": [28]})).unwrap(); // Enter
    assert!(c.call("picker.state", Value::Null).unwrap()["picker"].is_null());
    wait_until("Bo is here", || (c.call("profile.list", Value::Null).ok()?["active"] == "p2").then_some(()));
    assert_eq!(c.call("compositor.state", Value::Null).unwrap()["profile"], "p2");
    // The grid's avatar chip asks again; Escape keeps who is here.
    let chip = json!({"x": 1280.0 * 0.035 + 18.0, "y": 720.0 * 0.022 + 18.0});
    c.call("compositor.pointer", chip).unwrap();
    c.call("compositor.click", json!({})).unwrap();
    assert_eq!(c.call("picker.state", Value::Null).unwrap()["picker"], 1);
    c.call("compositor.key", json!({"codes": [1]})).unwrap();
    assert!(c.call("picker.state", Value::Null).unwrap()["picker"].is_null());

    // ── A notice: the corner button's badge counts it.
    c.call("board.notify", json!({"title": "Backup", "text": "Finished"})).unwrap();
    wait_until("badge", || (c.call("compositor.state", Value::Null).ok()?["board_unread"] == 1).then_some(()));

    // ── The board channel: today, with the notice; seen, it is read.
    c.call("channel.open", json!({"channel": "board"})).unwrap();
    let s = wait_until("board app", || {
        let s = c.call("boardview.state", Value::Null).ok()?;
        (s["connected"] == true && s["loaded"] == true && s["author"] == "p2").then_some(s)
    });
    assert_eq!(s["day"], neontv_assets::clock::today().as_str());
    assert_eq!(s["notices"][0]["title"], "Backup");
    assert_eq!(s["notices"][0]["unread"], true);
    wait_until("read", || (c.call("board.state", Value::Null).ok()?["unread"] == 0).then_some(()));
    wait_until("badge cleared", || (c.call("compositor.state", Value::Null).ok()?["board_unread"] == 0).then_some(()));
    let win = c.call("window.list", Value::Null).unwrap();
    assert!(win.as_array().unwrap().iter().any(|w| w["app_id"] == "org.neontv.Board" && w["channel"] == "board"));

    // A memo, as Bo, on the chosen paper.
    c.call("boardview.post", json!({"text": "Movie night?", "paper": 2})).unwrap();
    let s = wait_until("memo shown", || {
        let s = c.call("boardview.state", Value::Null).ok()?;
        (s["memos"].as_array()?.len() == 1).then_some(s)
    });
    assert_eq!(s["memos"][0]["author"], "p2");
    assert_eq!(s["memos"][0]["color"], neontv_board::PAPERS[2]);
    assert!(c.call("boardview.post", json!({"text": "  "})).is_err());

    // Time in the channel is counted.
    wait_until("activity", || {
        let d = c.call("board.day", Value::Null).ok()?;
        d["activity"].as_array()?.iter().any(|a| a["app"] == "board" && a["label"] == "NeonBoard").then_some(())
    });

    // Another day; the calendar marks days with something on them.
    c.call("board.post", json!({"text": "Holidays", "day": "2026-12-24"})).unwrap();
    let s = c.call("boardview.select", json!({"day": "2026-12-24"})).unwrap();
    assert_eq!(s["day"], "2026-12-24");
    let s = wait_until("that day", || {
        let s = c.call("boardview.state", Value::Null).ok()?;
        (s["loaded"] == true && s["memos"].as_array()?.len() == 1).then_some(s)
    });
    assert!(s["marked_days"].as_array().unwrap().contains(&json!("2026-12-24")));
    let id = s["memos"][0]["id"].clone();
    c.call("boardview.remove", json!({"id": id})).unwrap();
    wait_until("removed", || {
        let s = c.call("boardview.state", Value::Null).ok()?;
        s["memos"].as_array()?.is_empty().then_some(())
    });
    assert!(c.call("boardview.select", json!({"day": "someday"})).is_err());
    drop(daemon);
}
