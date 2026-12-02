//! End-to-end: two headless screens side by side (`display.layout =
//! "extend"`): a channel on the second screen fills it, the pointer and
//! the keyboard follow onto it, positions and the layout change live, and
//! `display.*` reports it all.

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
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn which(p: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|d| d.join(p)).find(|f| f.is_file()))
}

fn output<'a>(list: &'a Value, name: &str) -> &'a Value {
    list["outputs"].as_array().unwrap().iter().find(|o| o["name"] == name).unwrap()
}

#[test]
fn extended_screens() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    let file = dir.path().join("neontv.toml");
    std::fs::write(
        &file,
        "[session]\nautostart = []\n\n[display]\nlayout = \"extend\"\n\n[display.outputs.HEADLESS-2]\nchannel = \"terminal\"\n",
    )
    .unwrap();
    let sock = runtime.join("neontv.sock");
    let daemon = DaemonHandle::spawn(Options {
        sources: Sources::isolated(file),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("packs")),
    })
    .unwrap();
    let wl_name = format!("neontv-screens-{}", std::process::id());
    let _comp = Kill(
        Command::new(env!("CARGO_BIN_EXE_neontv-compositor"))
            .args(["--backend", "headless", "--size", "1280x720,1024x768", "--socket-name", &wl_name, "--ipc-socket"])
            .arg(&sock)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("NEONTV_LOG", "warn")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut c = Client::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(10))).unwrap();
    // The daemon's configuration (extend) has arrived once screen 2 sits to the right.
    let list = wait_until("extended layout", || {
        let l = c.call("display.list", Value::Null).ok()?;
        (output(&l, "HEADLESS-2")["x"] == 1280).then_some(l)
    });
    assert_eq!(list["layout"], "extend");
    assert_eq!(output(&list, "HEADLESS-1")["primary"], true);
    assert_eq!(output(&list, "HEADLESS-2")["channel"], "terminal");
    assert_eq!(output(&list, "HEADLESS-2")["modes"][0]["width"], 1024);

    // The pointer travels onto screen 2 and is kept on the screens.
    let p = c.call("compositor.pointer", json!({"x": 1800, "y": 300})).unwrap();
    assert_eq!((p["x"].as_f64(), p["hover"].is_null()), (Some(1800.0), true));
    let p = c.call("compositor.pointer", json!({"x": 9000, "y": 9000})).unwrap();
    assert_eq!((p["x"].as_f64(), p["y"].as_f64()), (Some(2303.0), Some(767.0)));
    let p = c.call("compositor.pointer", json!({"x": 1500, "y": 740})).unwrap();
    assert_eq!(p["y"].as_f64(), Some(740.0), "screen 2 is taller");

    // Screen 2 has its own screenshot.
    let shot = dir.path().join("s2.png");
    let r = c.call("compositor.screenshot", json!({"path": shot, "output": "HEADLESS-2"})).unwrap();
    assert_eq!((r["width"].as_u64(), r["height"].as_u64()), (Some(1024), Some(768)));
    assert!(c.call("compositor.screenshot", json!({"path": shot, "output": "NOPE"})).is_err());
    assert_eq!(c.call("display.identify", json!({"seconds": 1})).unwrap()["screens"].as_array().unwrap().len(), 2);

    // A terminal's window lands in its channel on screen 2 and fills it; the
    // keyboard follows the pointer onto that screen and back.
    if let Some(foot) = which("foot") {
        let _app = Kill(
            Command::new(foot)
                .env("XDG_RUNTIME_DIR", &runtime)
                .env("WAYLAND_DISPLAY", &wl_name)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let win = wait_until("terminal sized to screen 2", || {
            let w = c.call("window.list", Value::Null).ok()?;
            w.as_array()?.iter().find(|w| w["app_id"] == "foot" && w["geometry"]["w"] == 1024).cloned()
        });
        assert_eq!((win["channel"].as_str(), win["screen"].as_str()), (Some("terminal"), Some("HEADLESS-2")));
        c.call("compositor.pointer", json!({"x": 1800, "y": 300})).unwrap();
        wait_until("focused on screen 2", || {
            let w = c.call("window.list", Value::Null).ok()?;
            (w.as_array()?.iter().find(|w| w["app_id"] == "foot")?["focused"] == true).then_some(())
        });
        c.call("compositor.pointer", json!({"x": 100, "y": 100})).unwrap();
        let w = c.call("window.list", Value::Null).unwrap();
        assert_eq!(w.as_array().unwrap().iter().find(|w| w["app_id"] == "foot").unwrap()["focused"], false);
        // Opening its channel from the grid goes to that screen.
        c.call("channel.open", json!({"channel": "terminal"})).unwrap();
        let p = c.call("compositor.pointer", json!({})).ok();
        let _ = p;
        let state = c.call("grid.state", Value::Null).unwrap();
        assert_eq!(state["view"]["view"], "grid", "the primary stays on the grid");
    } else {
        eprintln!("foot not installed: skipping the window part");
    }

    // Moving screen 2 above the primary, live.
    for (k, v) in [("auto_position", json!(false)), ("x", json!(128)), ("y", json!(-768))] {
        c.call("config.set", json!({"path": format!("display.outputs.HEADLESS-2.{k}"), "value": v})).unwrap();
    }
    let list = wait_until("moved", || {
        let l = c.call("display.list", Value::Null).ok()?;
        (output(&l, "HEADLESS-2")["y"] == -768 && output(&l, "HEADLESS-2")["x"] == 128).then_some(l)
    });
    assert_eq!(output(&list, "HEADLESS-1")["x"], 0);
    let p = c.call("compositor.pointer", json!({"x": 600, "y": -400})).unwrap();
    assert_eq!(p["y"].as_f64(), Some(-400.0));

    // Back to mirroring: the second screen scales to fit the primary.
    c.call("config.set", json!({"path": "display.layout", "value": "mirror"})).unwrap();
    let list = wait_until("mirrored", || {
        let l = c.call("display.list", Value::Null).ok()?;
        (output(&l, "HEADLESS-2")["mirror"] == true).then_some(l)
    });
    assert!((output(&list, "HEADLESS-2")["scale"].as_f64().unwrap() - 0.8).abs() < 1e-6);
    let p = c.call("compositor.pointer", json!({"x": 1800, "y": 300})).unwrap();
    assert_eq!(p["x"].as_f64(), Some(1279.0), "only the primary's area remains");

    // Night light: the headless backend records the ramps it would load.
    c.call("config.set", json!({"path": "display.night_light.enabled", "value": true})).unwrap();
    let list = wait_until("night light", || {
        let l = c.call("display.list", Value::Null).ok()?;
        (l["night_light"]["temperature"] == 3500).then_some(l)
    });
    assert_eq!(output(&list, "HEADLESS-1")["gamma"], "night_light");
    drop(daemon);
}
