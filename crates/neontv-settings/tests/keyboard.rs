//! End-to-end: the Options channel's Keyboard item. Adding, ordering and
//! removing layouts, picking a variant, and the XKB option families
//! (switch keys, Caps Lock, Compose) are saved and reach the compositor's
//! keymap. Needs the compositor next to this binary (built by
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
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn keyboard_item() {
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
    let wl_name = format!("neontv-kbd-test-{}", std::process::id());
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
    let kb = |c: &mut Client| c.call("settings.state", Value::Null).unwrap()["keyboard"].clone();
    let s = c.call("settings.open", json!({"item": "keyboard"})).unwrap();
    let rows = s["rows"].as_array().unwrap();
    assert!(rows.iter().any(|r| r["path"] == "input.keyboard.repeat_delay"));
    assert!(rows.iter().all(|r| r["path"] != "input.keyboard.layout"), "edited graphically");

    // Search and add German; the compositor gets both layouts.
    c.call("settings.keyboard", json!({"action": "search", "query": "german"})).unwrap();
    assert!(kb(&mut c)["results"].as_array().unwrap().contains(&json!("de")));
    c.call("settings.keyboard", json!({"action": "add", "code": "de"})).unwrap();
    wait_until("added", || {
        (c.call("config.get", json!({"path": "input.keyboard.layout"})).ok()? == "us,de").then_some(())
    });
    wait_until("compositor keymap", || {
        let s = c.call("keyboard.state", Value::Null).ok()?;
        (s["layouts"].as_array()?.len() == 2).then_some(())
    });
    assert!(c.call("settings.keyboard", json!({"action": "add", "code": "de"})).is_err(), "already there");
    assert!(c.call("settings.keyboard", json!({"action": "add", "code": "zz"})).is_err());

    // A variant for German (it is selected after adding).
    assert_eq!(kb(&mut c)["selected"], 1);
    c.call("settings.keyboard", json!({"action": "variant", "variant": "nodeadkeys"})).unwrap();
    assert!(c.call("settings.keyboard", json!({"action": "variant", "variant": "klingon"})).is_err());
    // Switch keys, Caps Lock as Ctrl, a Compose key.
    c.call("settings.keyboard", json!({"action": "option", "family": "switch", "value": "grp:alt_shift_toggle"}))
        .unwrap();
    c.call("settings.keyboard", json!({"action": "option", "family": "caps", "value": "ctrl:nocaps"})).unwrap();
    c.call("settings.keyboard", json!({"action": "option", "family": "compose", "value": "compose:ralt"})).unwrap();
    assert!(c.call("settings.keyboard", json!({"action": "option", "family": "caps", "value": "caps:dance"})).is_err());
    wait_until("options saved", || {
        let o = c.call("config.get", json!({"path": "input.keyboard"})).ok()?;
        (o["variant"] == ",nodeadkeys" && o["options"] == "grp:alt_shift_toggle,ctrl:nocaps,compose:ralt").then_some(())
    });
    // Caps Lock back to itself drops only that option.
    c.call("settings.keyboard", json!({"action": "option", "family": "caps", "value": ""})).unwrap();
    wait_until("caps restored", || {
        let o = c.call("config.get", json!({"path": "input.keyboard.options"})).ok()?;
        (o == "grp:alt_shift_toggle,compose:ralt").then_some(())
    });

    // German first, then remove English: the variant moves along.
    c.call("settings.keyboard", json!({"action": "move", "index": 1, "delta": -1})).unwrap();
    wait_until("moved", || {
        let o = c.call("config.get", json!({"path": "input.keyboard"})).ok()?;
        (o["layout"] == "de,us" && o["variant"] == "nodeadkeys,").then_some(())
    });
    c.call("settings.keyboard", json!({"action": "remove", "index": 1})).unwrap();
    wait_until("removed", || {
        let o = c.call("config.get", json!({"path": "input.keyboard"})).ok()?;
        (o["layout"] == "de" && o["variant"] == "nodeadkeys").then_some(())
    });
    assert!(c.call("settings.keyboard", json!({"action": "remove", "index": 0})).is_err(), "the last layout stays");
    wait_until("saved to the file", || {
        let f = std::fs::read_to_string(&file).ok()?;
        (f.contains("layout = \"de\"") && f.contains("compose:ralt")).then_some(())
    });
    drop(daemon);
}
