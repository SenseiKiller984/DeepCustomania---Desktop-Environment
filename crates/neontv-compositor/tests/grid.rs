//! End-to-end: preview cards (Start / Menu, keyboard and pointer) and
//! moving tiles (hold and drag with the pointer, grab with the keyboard),
//! with the new positions saved to the configuration.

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

fn position(c: &mut Client, id: &str) -> (u64, u64) {
    let list = c.call("channel.list", Value::Null).unwrap();
    let ch = list.as_array().unwrap().iter().find(|x| x["id"] == id).unwrap().clone();
    (ch["page"].as_u64().unwrap(), ch["slot"].as_u64().unwrap())
}

#[test]
fn previews_and_moving_tiles() {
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
    let wl_name = format!("neontv-grid-{}", std::process::id());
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
    let sub = c.call("events.subscribe", json!({"topics": ["channel"]})).unwrap();
    let _ = sub;

    // ── Preview card: clicking a tile shows it; Enter starts the channel.
    c.call("compositor.pointer", centre(&tile(&state, 4))).unwrap();
    c.call("compositor.click", json!({})).unwrap();
    let s = c.call("grid.state", Value::Null).unwrap();
    assert_eq!(s["view"], json!({"view": "preview", "channel": "monitor"}));
    assert_eq!(s["selection"]["kind"], "preview_start");
    let s = wait_until("card fully up", || {
        let s = c.call("grid.state", Value::Null).ok()?;
        (s["preview"]["rect"] == s["layout"]["preview_rect"]).then_some(s)
    });
    assert_eq!(s["preview"]["buttons"].as_array().unwrap().len(), 2);
    let r = c.call("compositor.key", json!({"codes": [28]})).unwrap();
    assert_eq!(r["view"], json!({"view": "focus", "channel": "monitor"}));
    c.call("compositor.key", json!({"codes": [1]})).unwrap();
    assert_eq!(c.call("grid.state", Value::Null).unwrap()["view"]["view"], "grid");

    // Menu (clicked) goes back to the grid; so does Escape.
    c.call("channel.preview", json!({"channel": "visualizer"})).unwrap();
    let s = wait_until("card up", || {
        let s = c.call("grid.state", Value::Null).ok()?;
        (s["preview"]["buttons"].as_array()?.len() == 2).then_some(s)
    });
    c.call("compositor.pointer", centre(&s["layout"]["preview_menu"])).unwrap();
    c.call("compositor.click", json!({})).unwrap();
    assert_eq!(c.call("grid.state", Value::Null).unwrap()["view"]["view"], "grid");
    assert!(c.call("channel.preview", json!({"channel": "nope"})).is_err());
    // channel.open (scripts, corner buttons) skips the card.
    c.call("channel.open", json!({"channel": "monitor"})).unwrap();
    assert_eq!(c.call("grid.state", Value::Null).unwrap()["view"]["view"], "focus");
    c.call("grid.home", Value::Null).unwrap();
    std::thread::sleep(Duration::from_millis(600));

    // ── Hold a tile, drag it to an empty slot, let go.
    let state = c.call("grid.state", Value::Null).unwrap();
    assert_eq!(position(&mut c, "store"), (0, 0));
    c.call("compositor.pointer", centre(&tile(&state, 0))).unwrap();
    c.call("compositor.button", json!({"pressed": true})).unwrap();
    let s = wait_until("picked up", || {
        let s = c.call("grid.state", Value::Null).ok()?;
        (!s["drag"].is_null()).then_some(s)
    });
    assert_eq!(s["drag"]["channel"], "store");
    c.call("compositor.pointer", centre(&tile(&state, 7))).unwrap();
    let s = c.call("grid.state", Value::Null).unwrap();
    assert_eq!(s["drag"]["over"], json!([0, 7]));
    let held = s["tiles"].as_array().unwrap().iter().find(|t| t["dragging"] == true).unwrap();
    assert_eq!(held["channel"], "store");
    c.call("compositor.button", json!({"pressed": false})).unwrap();
    assert_eq!(position(&mut c, "store"), (0, 7));
    assert_eq!(c.call("grid.state", Value::Null).unwrap()["view"]["view"], "grid", "a drop is not a click");
    // Saved: the pinned channel's new slot is in the user's file.
    wait_until("saved", || {
        let p = c.call("config.get", json!({"path": "channels.pinned"})).ok()?;
        let store = p.as_array()?.iter().find(|x| x["id"] == "store")?.clone();
        (store["slot"] == 7 && std::fs::read_to_string(&file).ok()?.contains("slot = 7")).then_some(())
    });

    // A quick click (no hold) still just previews.
    c.call("compositor.pointer", centre(&tile(&state, 1))).unwrap();
    c.call("compositor.click", json!({})).unwrap();
    assert_eq!(c.call("grid.state", Value::Null).unwrap()["view"]["view"], "preview");
    c.call("compositor.key", json!({"codes": [1]})).unwrap();

    // ── Keyboard: grab the selected tile, move it right, drop onto another
    // channel: they swap.
    c.call("grid.select", json!({"direction": "right"})).unwrap();
    let sel = c.call("grid.state", Value::Null).unwrap()["selection"].clone();
    let slot = sel["slot"].as_u64().unwrap();
    let id = c
        .call("channel.list", Value::Null)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["slot"] == slot)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let neighbour = c
        .call("channel.list", Value::Null)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["slot"] == slot + 1)
        .map(|x| x["id"].as_str().unwrap().to_owned());
    assert_eq!(c.call("grid.grab", Value::Null).unwrap()["grabbed"], true);
    c.call("compositor.key", json!({"codes": [106]})).unwrap(); // Right
    c.call("compositor.key", json!({"codes": [28]})).unwrap(); // Enter drops
    assert_eq!(position(&mut c, &id), (0, slot + 1));
    if let Some(n) = neighbour {
        assert_eq!(position(&mut c, &n), (0, slot), "swapped");
    }
    // Escape while carrying puts it back.
    c.call("grid.grab", Value::Null).unwrap();
    c.call("compositor.key", json!({"codes": [106]})).unwrap();
    c.call("compositor.key", json!({"codes": [1]})).unwrap();
    assert!(c.call("grid.state", Value::Null).unwrap()["drag"].is_null());
    drop(daemon);
}
