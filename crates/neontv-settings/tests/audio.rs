//! End-to-end: NeonMixer and NeonPower through the shell. The volume key
//! goes to the sound service (a fake pactl behind it) and comes back as an
//! on-screen display; the Options channel's Audio item shows and changes
//! the devices and applications; its Power item shows the battery and
//! switches profiles. Needs the compositor and neontv-sound next to this
//! binary (built by `cargo test --workspace`) and python3; skipped
//! otherwise.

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
fn audio_and_power() {
    let app_bin = PathBuf::from(env!("CARGO_BIN_EXE_neontv-settings"));
    let bin_dir = app_bin.parent().unwrap().to_path_buf();
    let comp_bin = bin_dir.join("neontv-compositor");
    let sound_bin = bin_dir.join("neontv-sound");
    let fake_pactl = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../neontv-sound/tests/fake-pactl.py");
    if !sound_bin.is_file() || std::process::Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: neontv-sound or python3 missing");
        return;
    }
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
    let supply = dir.path().join("power_supply");
    for (f, v) in [("type", "Battery"), ("capacity", "64"), ("status", "Charging")] {
        std::fs::create_dir_all(supply.join("BAT0")).unwrap();
        std::fs::write(supply.join("BAT0").join(f), v).unwrap();
    }
    let vol = |f: f64| json!({"front-left": {"value": (f * 65536.0).round()}, "front-right": {"value": (f * 65536.0).round()}});
    let pactl_state = dir.path().join("pactl.json");
    std::fs::write(
        &pactl_state,
        json!({
            "default_sink": "tv", "default_source": "mic",
            "sinks": [
                {"index": 1, "name": "tv", "description": "Living Room TV", "mute": false, "volume": vol(0.4)},
                {"index": 2, "name": "phones", "description": "Headphones", "mute": false, "volume": vol(0.7)},
            ],
            "sources": [{"index": 3, "name": "mic", "description": "Microphone", "monitor_of_sink": "n/a", "mute": false, "volume": vol(1.0)}],
            "sink_inputs": [{"index": 9, "sink": 1, "mute": false, "corked": false, "volume": vol(1.0), "properties": {"application.name": "Game"}}],
            "source_outputs": [],
        })
        .to_string(),
    )
    .unwrap();
    let path = std::env::join_paths(
        std::iter::once(bin_dir.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap();
    let wl_name = format!("neontv-audio-test-{}", std::process::id());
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
            .env("NEONTV_POWER_SUPPLY", &supply)
            .env("NEONTV_POWER_INTERVAL_MS", "200")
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
    let _sound = Kill(
        Command::new(&sound_bin)
            .arg("--silent")
            .env("NEONTV_SOCKET", &sock)
            .env("NEONTV_PACTL", &fake_pactl)
            .env("FAKE_PACTL_STATE", &pactl_state)
            .env("XDG_CACHE_HOME", dir.path().join("cache"))
            .env("NEONTV_LOG", "warn")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_until("mixer", || (c.call("mixer.state", Value::Null).ok()?["available"] == true).then_some(()));

    // The volume key: up a step, shown on screen.
    c.call("compositor.key", json!({"codes": [115]})).unwrap();
    let osd = wait_until("osd", || {
        let s = c.call("compositor.state", Value::Null).ok()?;
        s["osd"].as_str().map(str::to_owned)
    });
    assert_eq!(osd, "Volume · Living Room TV  45%");
    c.call("compositor.key", json!({"codes": [113]})).unwrap(); // mute
    wait_until("muted", || (c.call("mixer.state", Value::Null).ok()?["summary"]["muted"] == true).then_some(()));

    // The Audio item: devices and applications, changed from here.
    c.call("settings.open", json!({"item": "audio"})).unwrap();
    wait_until("mixer shown", || {
        let s = c.call("settings.state", Value::Null).ok()?;
        (s["mixer"]["output"] == "Living Room TV").then_some(())
    });
    c.call("settings.mixer", json!({"action": "default", "kind": "output", "id": "phones"})).unwrap();
    c.call("settings.mixer", json!({"action": "volume", "target": "stream:9", "value": 0.5})).unwrap();
    c.call("settings.mixer", json!({"action": "move", "stream": 9, "output": "phones"})).unwrap();
    let m = wait_until("changed", || {
        let m = c.call("mixer.state", Value::Null).ok()?;
        (m["default_output"] == "phones" && m["streams"][0]["device"] == "phones").then_some(m)
    });
    assert!((m["streams"][0]["volume"].as_f64().unwrap() - 0.5).abs() < 0.011);
    wait_until("summary follows", || {
        let s = c.call("settings.state", Value::Null).ok()?;
        (s["mixer"]["output"] == "Headphones").then_some(())
    });
    assert!(c.call("settings.mixer", json!({"action": "dance"})).is_err());

    // The Power item: the battery.
    c.call("settings.open", json!({"item": "power"})).unwrap();
    let s = wait_until("power shown", || {
        let s = c.call("settings.state", Value::Null).ok()?;
        (s["power"]["battery"]["percent"] == 64).then_some(s)
    });
    assert_eq!(s["power"]["battery"]["status"], "Charging");
    assert!(s["rows"].as_array().unwrap().iter().any(|r| r["path"] == "power.lid_close"));
    drop(daemon);
}
