//! End-to-end: the Options channel in the headless compositor, driven over
//! the bus (`settings.*`): pages and items, live edits that apply at once
//! and are saved to the user's file. Needs the compositor next to this
//! binary (built by `cargo test --workspace`); skipped otherwise.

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
fn options_end_to_end() {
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
    let wl_name = format!("neontv-options-test-{}", std::process::id());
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
    let items: Vec<&str> = state["pages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|p| p.as_array().unwrap())
        .filter_map(Value::as_str)
        .collect();
    for id in ["display", "theme", "audio", "store", "system"] {
        assert!(items.contains(&id), "{id} in {items:?}");
    }
    assert!(c.call("settings.page", json!({"page": 99})).is_err());
    assert!(c.call("settings.open", json!({"item": "nope"})).is_err());

    // An item lists its keys with their current values.
    let s = c.call("settings.open", json!({"item": "display"})).unwrap();
    assert_eq!(s["item"], "display");
    let rows = s["rows"].as_array().unwrap();
    let row = |p: &str| rows.iter().find(|r| r["path"] == p).cloned();
    assert_eq!(row("display.primary").expect("display.primary")["value"], "");
    assert!(row("display.default_scale").is_some());
    assert!(rows.iter().all(|r| r["path"].as_str().unwrap().starts_with("display.")));
    // Keys of other items are not editable from here.
    assert!(c.call("settings.set", json!({"path": "audio.volume", "value": 0.5})).is_err());

    // An edit applies live and is saved to the user's file.
    c.call("settings.set", json!({"path": "display.primary", "value": "HDMI-A-1"})).unwrap();
    wait_until("applied", || {
        let v = c.call("config.get", json!({"path": "display.primary"})).ok()?;
        (v == "HDMI-A-1").then_some(())
    });
    wait_until("saved", || std::fs::read_to_string(&file).ok()?.contains("primary = \"HDMI-A-1\"").then_some(()));
    let s = wait_until("marked as changed", || {
        let s = c.call("settings.state", Value::Null).ok()?;
        let r = s["rows"].as_array()?.iter().find(|r| r["path"] == "display.primary")?.clone();
        (r["modified"] == true && r["value"] == "HDMI-A-1").then_some(s)
    });
    assert_eq!(s["item"], "display");

    // A change made elsewhere shows up in the open item.
    c.call("config.set", json!({"path": "display.default_scale", "value": 1.5})).unwrap();
    wait_until("external change", || {
        let s = c.call("settings.state", Value::Null).ok()?;
        let r = s["rows"].as_array()?.iter().find(|r| r["path"] == "display.default_scale")?.clone();
        (r["value"] == 1.5).then_some(())
    });

    // The screen arrangement: the compositor's screens, and their settings
    // saved under display.outputs.
    let s = wait_until("screens listed", || {
        let s = c.call("settings.state", Value::Null).ok()?;
        (!s["screens"].as_array()?.is_empty()).then_some(s)
    });
    assert_eq!(s["screens"][0]["name"], "HEADLESS-1");
    assert_eq!(s["screens"][0]["primary"], true);
    assert!(c.call("settings.screen", json!({"output": "NOPE", "key": "scale", "value": "2"})).is_err());
    c.call("settings.screen", json!({"output": "HEADLESS-1", "key": "scale", "value": "1.25"})).unwrap();
    wait_until("scale saved", || {
        let text = std::fs::read_to_string(&file).ok()?;
        (text.contains("[display.outputs.HEADLESS-1]") && text.contains("scale = 1.25")).then_some(())
    });
    wait_until("scale applied", || {
        let l = c.call("display.list", Value::Null).ok()?;
        (l["outputs"][0]["scale"] == 1.25).then_some(())
    });

    // Back to the item pages.
    let s = c.call("settings.back", Value::Null).unwrap();
    assert!(s["item"].is_null());
    drop(daemon);
}
