//! End-to-end: the NeonAvatar studio in the Options channel — new
//! profiles, editing parts, name and colour, surprise avatars, choosing
//! who is here and deleting — saved by neontvd. Needs the compositor next
//! to this binary (built by `cargo test --workspace`); skipped otherwise.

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
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn avatar_studio() {
    let app_bin = PathBuf::from(env!("CARGO_BIN_EXE_neontv-settings"));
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
        sources: Sources::isolated(file.clone()),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("data/neontv")),
    })
    .unwrap();
    let path = std::env::join_paths(
        std::iter::once(bin_dir.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap();
    let wl_name = format!("neontv-avatar-test-{}", std::process::id());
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
            .env("NEONTV_LOG", "warn")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut c = Client::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(10))).unwrap();
    wait_until("compositor provider", || c.call("grid.state", Value::Null).ok());

    // The Options channel starts neontv-settings; its window lands there.
    c.call("channel.open", json!({"channel": "settings"})).unwrap();
    let win = wait_until("options window", || {
        let w = c.call("window.list", Value::Null).ok()?;
        w.as_array()?.iter().find(|w| w["app_id"] == "org.neontv.Settings").cloned()
    });
    assert_eq!(win["channel"], "settings");
    let state = wait_until("options connected", || {
        let s = c.call("settings.state", Value::Null).ok()?;
        (s["connected"] == true && !s["pages"].as_array()?.is_empty()).then_some(s)
    });
    let _ = state;
    let s = c.call("settings.open", json!({"item": "avatar"})).unwrap();
    assert_eq!(s["item"], "avatar");
    assert_eq!(s["profiles"], json!([]));
    assert!(s["rows"].as_array().unwrap().iter().any(|r| r["path"] == "profiles.pick_at_start"));

    // A new profile, edited in the studio.
    c.call("settings.avatar", json!({"action": "new"})).unwrap();
    let s = wait_until("made", || {
        let s = c.call("settings.state", Value::Null).ok()?;
        (s["studio"]["id"] == "p1").then_some(s)
    });
    assert_eq!(s["studio"]["name"], "Player 1");
    c.call("settings.avatar", json!({"action": "part", "part": "hair"})).unwrap();
    c.call("settings.avatar", json!({"action": "set", "value": 5})).unwrap();
    wait_until("hair saved", || {
        (c.call("profile.list", Value::Null).ok()?["profiles"][0]["avatar"]["hair"] == 5).then_some(())
    });
    c.call("settings.avatar", json!({"action": "set", "part": "glasses", "value": 2})).unwrap();
    c.call("settings.avatar", json!({"action": "name", "name": "Zed"})).unwrap();
    c.call("settings.avatar", json!({"action": "color", "value": 1})).unwrap();
    let p = wait_until("saved", || {
        let p = c.call("profile.list", Value::Null).ok()?["profiles"][0].clone();
        (p["name"] == "Zed" && p["color"] == "#00e5ff" && p["avatar"]["glasses"] == 2).then_some(p)
    });
    assert_eq!(p["avatar"]["hair"], 5, "earlier parts kept");
    assert!(c.call("settings.avatar", json!({"action": "set", "value": 99})).is_err());
    assert!(c.call("settings.avatar", json!({"action": "part", "part": "tail"})).is_err());
    assert!(c.call("settings.avatar", json!({"action": "dance"})).is_err());

    // A second one: surprise avatar, make them the one here, then delete.
    c.call("settings.avatar", json!({"action": "new"})).unwrap();
    wait_until("second", || (c.call("settings.state", Value::Null).ok()?["studio"]["id"] == "p2").then_some(()));
    let before = c.call("profile.list", Value::Null).unwrap()["profiles"][1]["avatar"].clone();
    c.call("settings.avatar", json!({"action": "random"})).unwrap();
    wait_until("surprise", || {
        (c.call("profile.list", Value::Null).ok()?["profiles"][1]["avatar"] != before).then_some(())
    });
    c.call("settings.avatar", json!({"action": "activate"})).unwrap();
    wait_until("here now", || (c.call("profile.list", Value::Null).ok()?["active"] == "p2").then_some(()));
    let s = wait_until("cards", || {
        let s = c.call("settings.state", Value::Null).ok()?;
        (s["profiles"].as_array()?.iter().any(|p| p["id"] == "p2" && p["active"] == true)).then_some(s)
    });
    assert_eq!(s["profiles"].as_array().unwrap().len(), 2);
    c.call("settings.avatar", json!({"action": "delete"})).unwrap();
    wait_until("deleted", || {
        let l = c.call("profile.list", Value::Null).ok()?;
        (l["profiles"].as_array()?.len() == 1 && l["active"] == "p1").then_some(())
    });
    drop(daemon);
}
