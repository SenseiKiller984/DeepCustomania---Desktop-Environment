//! End-to-end for the Phase 3 shell: neontvd + the headless compositor.
//! Theme overrides and theme packs hot-swap (checked on screenshot pixels),
//! telemetry sampling, `grid.hover` events and the Bare Bones console.
//! Needs no Wayland client.

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use serde_json::{Value, json};
use std::path::Path;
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
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn pixel(path: &Path, x: u32, y: u32) -> [u8; 4] {
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    let o = (y * info.width + x) as usize * 4;
    [buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]
}

fn shot(c: &mut Client, dir: &Path, name: &str) -> std::path::PathBuf {
    let p = dir.join(name);
    c.call("compositor.screenshot", json!({"path": p})).unwrap();
    p
}

fn rect(state: &Value, slot: u64) -> (f64, f64, f64, f64) {
    let t = state["tiles"].as_array().unwrap().iter().find(|t| t["slot"] == slot).unwrap()["rect"].clone();
    let f = |k: &str| t[k].as_f64().unwrap();
    (f("x"), f("y"), f("w"), f("h"))
}

#[test]
fn themed_shell_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    let file = dir.path().join("neontv.toml");
    // No autostart (the sound service is tested in its own crate) and a
    // quick telemetry interval.
    std::fs::write(&file, "[session]\nautostart = []\n\n[telemetry]\nsample_interval_ms = 200\n").unwrap();
    let sock = runtime.join("neontv.sock");
    // Packs install where the compositor looks ($XDG_DATA_HOME/neontv).
    let packs = dir.path().join("data/neontv");
    let daemon = DaemonHandle::spawn(Options {
        sources: Sources::isolated(file),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(packs.clone()),
    })
    .unwrap();

    let wl_name = format!("neontv-p3-{}", std::process::id());
    let _comp = Kill(
        Command::new(env!("CARGO_BIN_EXE_neontv-compositor"))
            .args(["--backend", "headless", "--size", "1280x720", "--socket-name", &wl_name, "--ipc-socket"])
            .arg(&sock)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_CACHE_HOME", dir.path().join("cache"))
            .env("XDG_DATA_HOME", dir.path().join("data"))
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .env("NEONTV_LOG", "warn")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut c = Client::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(10))).unwrap();
    let state = wait_until("compositor provider", || c.call("grid.state", Value::Null).ok());

    // ── theme.overrides recolour the tile frames live ──
    let (x, y, w, _) = rect(&state, 0);
    let (fx, fy) = ((x + w / 2.0) as u32, (y + 1.0) as u32);
    let before = pixel(&shot(&mut c, dir.path(), "a.png"), fx, fy);
    c.call("config.set", json!({"path": "theme.overrides.tile_frame", "value": "#00ff00"})).unwrap();
    let after = wait_until("green frame", || {
        std::thread::sleep(Duration::from_millis(100));
        let p = pixel(&shot(&mut c, dir.path(), "b.png"), fx, fy);
        (p[1] > 200 && p[0] < 80 && p[2] < 80).then_some(p)
    });
    assert_ne!(before, after);
    c.call("config.reset", json!({"path": "theme.overrides.tile_frame"})).unwrap();

    // ── a theme pack installed and activated live ──
    let red = dir.path().join("red-theme");
    std::fs::create_dir_all(&red).unwrap();
    std::fs::write(
        red.join("theme.toml"),
        "[theme]\nname = \"Red\"\n\n[palette]\nbackground = \"#ff0000\"\n\n[background]\nkind = \"color\"\n",
    )
    .unwrap();
    let r = c.call("theme.install", json!({"path": red, "activate": true})).unwrap();
    assert_eq!(r["installed"]["id"], "red-theme");
    wait_until("red background", || {
        std::thread::sleep(Duration::from_millis(100));
        (pixel(&shot(&mut c, dir.path(), "c.png"), 2, 2) == [255, 0, 0, 255]).then_some(())
    });
    c.call("theme.set", json!({"pack": "neon-default"})).unwrap();

    // ── telemetry: the System Monitor tile on page 0 keeps sampling on ──
    let t = wait_until("a telemetry sample", || {
        let t = c.call("telemetry.get", json!({"history": true})).ok()?;
        (t["sample"]["mem_total"].as_u64()? > 0 && t["history"]["cpu"].as_array()?.len() >= 2).then_some(t)
    });
    assert_eq!(t["enabled"], false);
    assert_eq!(t["sampling"], true);
    c.call("mode.set", json!({"mode": "advanced"})).unwrap();
    wait_until("telemetry enabled by the advanced mode", || {
        (c.call("telemetry.get", Value::Null).ok()?["enabled"] == true).then_some(())
    });

    // ── grid.hover events (what the sound service plays cues from) ──
    let mut events = Client::connect(&sock).unwrap();
    events.set_timeout(Some(Duration::from_secs(5))).unwrap();
    events.subscribe(&["grid.hover"], &[]).unwrap();
    let (x, y, w, h) = rect(&state, 1);
    c.call("compositor.pointer", json!({"x": x + w / 2.0, "y": y + h / 2.0})).unwrap();
    let ev = events.next_event().unwrap();
    assert_eq!(ev.topic, "grid.hover");
    assert_eq!(ev.data["channel"], "files");
    assert_eq!(ev.data["target"]["kind"], "tile");

    // ── Bare Bones console ──
    c.call("mode.set", json!({"mode": "barebones"})).unwrap();
    wait_until("console active", || (c.call("compositor.console", Value::Null).ok()?["active"] == true).then_some(()));
    let r = c.call("compositor.console", json!({"run": "grid.page {\"index\": 0}"})).unwrap();
    let last = r["lines"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["kind"], "=");
    assert!(last["text"].as_str().unwrap().starts_with("grid.page"));
    let r = c.call("compositor.console", json!({"run": "not a command"})).unwrap();
    assert_eq!(r["lines"].as_array().unwrap().last().unwrap()["kind"], "!");
    // Methods of other components are forwarded through neontvd.
    c.call("compositor.console", json!({"run": "mode.get"})).unwrap();
    wait_until("forwarded result", || {
        let r = c.call("compositor.console", Value::Null).ok()?;
        r["lines"]
            .as_array()?
            .iter()
            .any(|l| l["kind"] == "=" && l["text"].as_str().is_some_and(|t| t.starts_with("mode.get")))
            .then_some(())
    });
    // Bus traffic shows up in the console.
    c.call("events.emit", json!({"topic": "test.ping", "data": {"n": 1}})).unwrap();
    wait_until("event line", || {
        let r = c.call("compositor.console", Value::Null).ok()?;
        r["lines"]
            .as_array()?
            .iter()
            .any(|l| l["kind"] == "<" && l["text"].as_str().is_some_and(|t| t.starts_with("test.ping")))
            .then_some(())
    });

    c.call("session.exit", Value::Null).unwrap();
    drop(daemon);
}
