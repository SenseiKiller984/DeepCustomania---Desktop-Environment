//! End-to-end: NeonRemote through `remote.inject` — the IR pointer, buttons
//! running actions, A then B picking up a tile, gestures and calibration.

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use serde_json::{Value, json};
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
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn centre(r: &Value) -> Value {
    json!({"x": r["x"].as_f64().unwrap() + r["w"].as_f64().unwrap() / 2.0, "y": r["y"].as_f64().unwrap() + r["h"].as_f64().unwrap() / 2.0})
}

fn tile(state: &Value, slot: u64) -> Value {
    state["tiles"].as_array().unwrap().iter().find(|t| t["slot"] == slot && t["dragging"] == false).unwrap()["rect"]
        .clone()
}

fn slot_of(c: &mut Client, id: &str) -> u64 {
    let list = c.call("channel.list", Value::Null).unwrap();
    list.as_array().unwrap().iter().find(|x| x["id"] == id).unwrap()["slot"].as_u64().unwrap()
}

fn pointer(c: &mut Client) -> (f64, f64) {
    let p = c.call("compositor.pointer", json!({})).unwrap();
    (p["x"].as_f64().unwrap(), p["y"].as_f64().unwrap())
}

/// The sensor bar's two dots seen at camera position `(x, y)` (centre),
/// repeated so smoothing settles.
fn aim(c: &mut Client, x: f64, y: f64) -> Value {
    let frame = json!({"type": "ir", "dots": [[x - 100.0, y], [x + 100.0, y]]});
    c.call("remote.inject", json!({"events": vec![frame; 30]})).unwrap()
}

fn button(c: &mut Client, b: &str, pressed: bool) {
    c.call("remote.inject", json!({"events": [{"type": "button", "button": b, "pressed": pressed}]})).unwrap();
}

#[test]
fn remote_pointer_buttons_gestures() {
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
        pack_root: Some(dir.path().join("packs")),
    })
    .unwrap();
    let wl_name = format!("neontv-remote-{}", std::process::id());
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
    let state = wait_until("compositor", || c.call("grid.state", Value::Null).ok());
    assert_eq!(c.call("remote.state", Value::Null).unwrap()["remotes"], json!([]));

    // ── The bar in the middle of the camera: the pointer near the middle
    // of the screen (a little above: the bar sits below it).
    let st = aim(&mut c, 512.0, 384.0);
    assert_eq!(st["remotes"][0]["player"], 1);
    assert_eq!(st["remotes"][0]["ir_visible"], true);
    let (x, y) = pointer(&mut c);
    assert!((x - 640.0).abs() < 2.0, "{x}");
    assert!(y < 360.0 && y > 200.0, "{y}");
    // Pointing right: the bar moves left in the camera, the pointer right.
    aim(&mut c, 400.0, 384.0);
    let (x2, _) = pointer(&mut c);
    assert!(x2 > x + 100.0, "{x2}");
    // A rolled remote: the pair tilted around the same midpoint points at
    // the same place.
    let (s, co) = 25f64.to_radians().sin_cos();
    let roll = |x: f64, y: f64| {
        let (cx, cy) = (x - 512.0, y - 384.0);
        json!([cx * co - cy * s + 512.0, cx * s + cy * co + 384.0])
    };
    let frame = json!({"type": "ir", "dots": [roll(300.0, 384.0), roll(500.0, 384.0)]});
    c.call("remote.inject", json!({"events": vec![frame; 30]})).unwrap();
    let (x3, _) = pointer(&mut c);
    assert!((x3 - x2).abs() < 3.0, "{x3} vs {x2}");
    // Out of view (no gyro): the pointer stays.
    c.call("remote.inject", json!({"events": [{"type": "ir", "dots": []}]})).unwrap();
    assert_eq!(c.call("remote.state", Value::Null).unwrap()["remotes"][0]["ir_visible"], false);
    assert!((pointer(&mut c).0 - x3).abs() < 0.01);
    // The gyro moves it instead.
    c.call(
        "remote.inject",
        json!({"events": [{"type": "gyro", "z": -800.0, "at_ms": 16.0}, {"type": "gyro", "z": -800.0, "at_ms": 32.0}]}),
    )
    .unwrap();
    assert!(pointer(&mut c).0 > x3 + 1.0);
    assert_eq!(c.call("remote.state", Value::Null).unwrap()["remotes"][0]["gyro"], true);
    c.call("remote.inject", json!({"events": [{"type": "gyro"}]})).unwrap();

    // ── A clicks (the preview card opens), B goes back.
    c.call("compositor.pointer", centre(&tile(&state, 4))).unwrap();
    button(&mut c, "a", true);
    assert_eq!(c.call("remote.state", Value::Null).unwrap()["remotes"][0]["held"], json!(["a"]));
    button(&mut c, "a", false);
    assert_eq!(c.call("grid.state", Value::Null).unwrap()["view"], json!({"view": "preview", "channel": "monitor"}));
    button(&mut c, "b", true);
    button(&mut c, "b", false);
    assert_eq!(c.call("grid.state", Value::Null).unwrap()["view"]["view"], "grid");
    // One shows NeonKeys.
    button(&mut c, "one", true);
    button(&mut c, "one", false);
    assert_eq!(c.call("keys.state", Value::Null).unwrap()["visible"], true);
    c.call("keys.hide", Value::Null).unwrap();
    std::thread::sleep(Duration::from_millis(600));

    // ── Hold A, press B: the tile under the pointer is picked up; let go of
    // A over another slot to drop it there.
    assert_eq!(slot_of(&mut c, "store"), 0);
    c.call("compositor.pointer", centre(&tile(&state, 0))).unwrap();
    button(&mut c, "a", true);
    button(&mut c, "b", true);
    let s = c.call("grid.state", Value::Null).unwrap();
    assert_eq!(s["drag"]["channel"], "store", "{s}");
    button(&mut c, "b", false);
    c.call("compositor.pointer", centre(&tile(&state, 7))).unwrap();
    button(&mut c, "a", false);
    assert!(c.call("grid.state", Value::Null).unwrap()["drag"].is_null());
    assert_eq!(slot_of(&mut c, "store"), 7);
    assert_eq!(c.call("grid.state", Value::Null).unwrap()["view"]["view"], "grid", "a drop is not a click");

    // ── Gestures: tilt right (roll held past 50°) runs its action once.
    c.call("config.set", json!({"path": "remote.gestures.tilt_right", "value": "keyboard"})).unwrap();
    wait_until("config applied", || {
        let v = c.call("config.get", json!({"path": "remote.gestures.tilt_right"})).ok()?;
        (v == "keyboard").then_some(())
    });
    std::thread::sleep(Duration::from_millis(300));
    c.call(
        "remote.inject",
        json!({"events": [
            {"type": "accel", "x": 90.0, "z": 30.0, "at_ms": 100.0},
            {"type": "accel", "x": 90.0, "z": 30.0, "at_ms": 500.0},
            {"type": "accel", "x": 90.0, "z": 30.0, "at_ms": 900.0},
            {"type": "accel", "x": 0.0, "z": 100.0, "at_ms": 1000.0},
        ]}),
    )
    .unwrap();
    assert_eq!(c.call("keys.state", Value::Null).unwrap()["visible"], true, "the gesture ran once");
    c.call("keys.hide", Value::Null).unwrap();

    // ── Calibration: aim at the corners, then those spots are the corners.
    aim(&mut c, 700.0, 250.0);
    let r = c.call("remote.calibrate", json!({"corner": "top_left"})).unwrap();
    assert_eq!(r["done"], false);
    aim(&mut c, 330.0, 520.0);
    let r = c.call("remote.calibrate", json!({"corner": "bottom_right"})).unwrap();
    assert_eq!(r["done"], true, "{r}");
    // The targets are at 10 % and 90 % of the screen.
    aim(&mut c, 700.0, 250.0);
    let (x, y) = pointer(&mut c);
    assert!((x - 128.0).abs() < 3.0 && (y - 72.0).abs() < 3.0, "{x},{y}");
    aim(&mut c, 330.0, 520.0);
    let (x, y) = pointer(&mut c);
    assert!((x - 1152.0).abs() < 3.0 && (y - 648.0).abs() < 3.0, "{x},{y}");
    aim(&mut c, 515.0, 385.0);
    let (x, y) = pointer(&mut c);
    assert!((x - 640.0).abs() < 8.0 && (y - 360.0).abs() < 8.0, "{x},{y}");
    // On screen: start shows the first target; A records each; then done.
    let r = c.call("remote.calibrate", json!({"corner": "start"})).unwrap();
    assert_eq!(r["calibrating"], "top_left");
    aim(&mut c, 650.0, 260.0);
    button(&mut c, "a", true);
    button(&mut c, "a", false);
    assert_eq!(c.call("remote.state", Value::Null).unwrap()["calibrating"], "bottom_right");
    assert_eq!(c.call("grid.state", Value::Null).unwrap()["view"]["view"], "grid", "A did not click");
    aim(&mut c, 380.0, 510.0);
    button(&mut c, "a", true);
    button(&mut c, "a", false);
    assert!(c.call("remote.state", Value::Null).unwrap()["calibrating"].is_null());
    aim(&mut c, 650.0, 260.0);
    let (x, y) = pointer(&mut c);
    assert!((x - 128.0).abs() < 3.0 && (y - 72.0).abs() < 3.0, "{x},{y}");
    // B cancels.
    c.call("remote.calibrate", json!({"corner": "start"})).unwrap();
    button(&mut c, "b", true);
    button(&mut c, "b", false);
    assert!(c.call("remote.state", Value::Null).unwrap()["calibrating"].is_null());
    // Saved to the user's file.
    wait_until("calibration saved", || {
        std::fs::read_to_string(&file).ok().filter(|f| f.contains("[remote.calibration]")).map(|_| ())
    });
    assert!(c.call("remote.calibrate", json!({"corner": "middle"})).is_err());
    c.call("remote.calibrate", json!({"corner": "reset"})).unwrap();

    // Bad input is refused.
    assert!(c.call("remote.inject", json!({"events": [{"type": "button", "button": "z"}]})).is_err());
    assert!(c.call("remote.inject", json!({"events": [{"type": "warp"}]})).is_err());
    drop(daemon);
}
