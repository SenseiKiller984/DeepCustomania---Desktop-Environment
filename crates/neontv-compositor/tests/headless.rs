//! End-to-end: neontvd + the headless compositor + a real Wayland client
//! (`weston-simple-shm`, from the `weston` package). Skipped when the client
//! is not installed.

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn which(p: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|d| d.join(p)).find(|f| f.is_file()))
}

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

/// RGBA pixel at (x, y) of a PNG.
fn pixel(path: &Path, x: u32, y: u32) -> [u8; 4] {
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    let o = (y * info.width + x) as usize * 4;
    [buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]
}

fn shot(c: &mut Client, path: &Path) -> Value {
    c.call("compositor.screenshot", json!({"path": path})).unwrap()
}

#[test]
fn compositor_end_to_end() {
    let Some(client_bin) = which("weston-simple-shm") else {
        eprintln!("skipping: weston-simple-shm not installed (apt install weston)");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    let file = dir.path().join("neontv.toml");
    std::fs::write(&file, "").unwrap();
    let sock = runtime.join("neontv.sock");
    let daemon = DaemonHandle::spawn(Options {
        sources: Sources::isolated(file),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("packs")),
    })
    .unwrap();

    let wl_name = format!("neontv-test-{}", std::process::id());
    let _comp = Kill(
        Command::new(env!("CARGO_BIN_EXE_neontv-compositor"))
            .args(["--backend", "headless", "--size", "1280x720", "--socket-name", &wl_name, "--ipc-socket"])
            .arg(&sock)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("NEONTV_LOG", "warn")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut c = Client::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(10))).unwrap();
    // The compositor answers once it has registered as a provider and loaded the config.
    let state = wait_until("compositor provider", || c.call("grid.state", Value::Null).ok());
    assert_eq!(state["view"]["view"], "grid");
    assert_eq!(state["tiles"].as_array().unwrap().len(), 12);
    assert_eq!(c.call("channel.list", Value::Null).unwrap().as_array().unwrap().len(), 6);

    // A real client gets its own channel in the first free slot.
    let mut app = Kill(
        Command::new(client_bin)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("WAYLAND_DISPLAY", &wl_name)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let win = wait_until("window routed", || {
        let w = c.call("window.list", Value::Null).ok()?;
        w.as_array().and_then(|a| a.first().cloned()).filter(|w| w["assigned"] == true)
    });
    assert_eq!(win["app_id"], "org.freedesktop.weston.simple-shm");
    let channel = win["channel"].as_str().unwrap().to_owned();
    let channels = c.call("channel.list", Value::Null).unwrap();
    let ch = channels.as_array().unwrap().iter().find(|x| x["id"] == channel.as_str()).unwrap().clone();
    assert_eq!((ch["page"].as_u64(), ch["slot"].as_u64()), (Some(0), Some(6)));

    // The live preview is drawn inside that tile.
    std::thread::sleep(Duration::from_millis(500));
    let png1 = dir.path().join("grid.png");
    let r = shot(&mut c, &png1);
    assert_eq!((r["width"].as_u64(), r["height"].as_u64()), (Some(1280), Some(720)));
    let state = c.call("grid.state", Value::Null).unwrap();
    let tile = state["tiles"].as_array().unwrap().iter().find(|t| t["slot"] == 6).unwrap()["rect"].clone();
    let (cx, cy) = (
        (tile["x"].as_f64().unwrap() + tile["w"].as_f64().unwrap() / 2.0) as u32,
        (tile["y"].as_f64().unwrap() + tile["h"].as_f64().unwrap() / 2.0) as u32,
    );
    let empty = state["tiles"].as_array().unwrap().iter().find(|t| t["slot"] == 8).unwrap()["rect"].clone();
    let (ex, ey) = ((empty["x"].as_f64().unwrap() + 20.0) as u32, (empty["y"].as_f64().unwrap() + 20.0) as u32);
    assert_ne!(pixel(&png1, cx, cy), pixel(&png1, ex, ey), "preview differs from an empty tile");

    // Focus mode: the window is resized to the focus area and receives focus.
    c.call("channel.open", json!({"channel": channel})).unwrap();
    wait_until("window resized to the focus area", || {
        let w = c.call("window.list", Value::Null).ok()?;
        let g = &w[0]["geometry"];
        (g["w"] == 1280 && g["h"] == 720).then_some(())
    });
    assert_eq!(c.call("grid.state", Value::Null).unwrap()["view"]["channel"], channel.as_str());

    // Super+Escape (hotkey → grid.home) returns to the grid.
    let r = c.call("compositor.key", json!({"codes": [125, 1]})).unwrap();
    assert_eq!(r["view"]["view"], "grid");

    // Keyboard navigation on the grid: Right ×2 then Enter opens slot 1 (Storage).
    for _ in 0..2 {
        c.call("compositor.key", json!({"codes": [106]})).unwrap();
    }
    let r = c.call("compositor.key", json!({"codes": [28]})).unwrap();
    assert_eq!(r["view"]["channel"], "files");
    c.call("grid.home", Value::Null).unwrap();

    // Live configuration through neontvd.
    c.call("config.set", json!({"path": "grid.columns", "value": 3})).unwrap();
    wait_until("3-column grid", || {
        let s = c.call("grid.state", Value::Null).ok()?;
        (s["tiles"].as_array()?.len() == 9).then_some(())
    });

    // Bare Bones mode: black background.
    c.call("mode.set", json!({"mode": "barebones"})).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let png2 = dir.path().join("bare.png");
    shot(&mut c, &png2);
    assert_eq!(pixel(&png2, 2, 2), [0, 0, 0, 255]);

    // Closing the client removes its auto channel.
    let _ = app.0.kill();
    let _ = app.0.wait();
    wait_until("window gone", || {
        let w = c.call("window.list", Value::Null).ok()?;
        w.as_array()?.is_empty().then_some(())
    });
    let channels = c.call("channel.list", Value::Null).unwrap();
    assert!(channels.as_array().unwrap().iter().all(|x| x["id"] != channel.as_str()));

    // session.exit stops the compositor.
    c.call("session.exit", Value::Null).unwrap();
    drop(daemon);
}
