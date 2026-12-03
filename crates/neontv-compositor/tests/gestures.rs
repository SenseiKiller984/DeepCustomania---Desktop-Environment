//! End-to-end: touchpad gestures. Three- and four-finger swipes and
//! three-finger pinches run the configured shell actions when the fingers
//! lift (flip pages, go home, show NeonKeys); short, cancelled and
//! two-finger gestures do not (two-finger ones belong to applications,
//! through zwp_pointer_gestures_v1, which is advertised).

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use serde_json::{Value, json};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, QueueHandle};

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

struct St;

impl Dispatch<WlRegistry, GlobalListContents> for St {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn gesture_event(c: &mut Client) -> Value {
    loop {
        let e = c.next_event().unwrap();
        if e.topic == "input.gesture" {
            return e.data;
        }
    }
}

#[test]
fn touchpad_gestures() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    let file = dir.path().join("neontv.toml");
    // Channels on three pages.
    std::fs::write(
        &file,
        "[session]\nautostart = []\n\n\
         [[channels.pinned]]\nid = \"monitor\"\nkind = \"monitor\"\ntitle = \"System Monitor\"\npreview = \"monitor\"\nslot = 0\n\n\
         [[channels.pinned]]\nid = \"visualizer\"\nkind = \"visualizer\"\ntitle = \"Audio Visualizer\"\npreview = \"visualizer\"\npage = 1\nslot = 0\n\n\
         [[channels.pinned]]\nid = \"files\"\nkind = \"files\"\ntitle = \"Storage\"\nexec = [\"true\"]\npage = 2\nslot = 0\n",
    )
    .unwrap();
    let sock = runtime.join("neontv.sock");
    let daemon = DaemonHandle::spawn(Options {
        sources: Sources::isolated(file.clone()),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("packs")),
    })
    .unwrap();
    let mut ev = Client::connect(&sock).unwrap();
    ev.set_timeout(Some(Duration::from_secs(10))).unwrap();
    ev.subscribe(&["input.gesture"], &[]).unwrap();
    let wl_name = format!("neontv-gestures-{}", std::process::id());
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
    wait_until("three pages", || {
        let s = c.call("grid.state", Value::Null).ok()?;
        (s["pages"].as_u64()? >= 3).then_some(())
    });

    // Applications can receive gestures.
    let conn =
        Connection::from_socket(std::os::unix::net::UnixStream::connect(runtime.join(&wl_name)).unwrap()).unwrap();
    let (globals, _q) = registry_queue_init::<St>(&conn).unwrap();
    assert!(globals.contents().clone_list().iter().any(|g| g.interface == "zwp_pointer_gestures_v1"));

    // Three fingers left: the next page.
    let r = c.call("compositor.gesture", json!({"fingers": 3, "dx": -150.0})).unwrap();
    assert_eq!(r["page"], 1);
    let e = gesture_event(&mut ev);
    assert_eq!((e["direction"].as_str(), e["action"].as_str()), (Some("left"), Some("page_next")));
    // Right: back again. Too short, cancelled, two fingers: nothing.
    assert_eq!(c.call("compositor.gesture", json!({"fingers": 3, "dx": 150.0})).unwrap()["page"], 0);
    gesture_event(&mut ev);
    assert_eq!(c.call("compositor.gesture", json!({"fingers": 3, "dx": -20.0})).unwrap()["page"], 0);
    assert_eq!(
        c.call("compositor.gesture", json!({"fingers": 3, "dx": -150.0, "cancelled": true})).unwrap()["page"],
        0
    );
    assert_eq!(c.call("compositor.gesture", json!({"fingers": 2, "dx": -150.0})).unwrap()["page"], 0);

    // In a channel, three fingers up go home.
    c.call("channel.open", json!({"channel": "monitor"})).unwrap();
    assert_eq!(c.call("grid.state", Value::Null).unwrap()["view"]["view"], "focus");
    let r = c.call("compositor.gesture", json!({"fingers": 3, "dy": -140.0})).unwrap();
    assert_eq!(r["view"]["view"], "grid");
    assert_eq!(gesture_event(&mut ev)["action"], "home");

    // Four fingers up: NeonKeys.
    c.call("compositor.gesture", json!({"fingers": 4, "dy": -140.0})).unwrap();
    assert_eq!(c.call("keys.state", Value::Null).unwrap()["visible"], true);
    c.call("keys.hide", Value::Null).unwrap();
    gesture_event(&mut ev);

    // A three-finger pinch goes home; spreading does nothing by default.
    c.call("channel.open", json!({"channel": "monitor"})).unwrap();
    c.call("compositor.gesture", json!({"kind": "pinch", "fingers": 3, "scale": 0.5})).unwrap();
    assert_eq!(c.call("grid.state", Value::Null).unwrap()["view"]["view"], "grid");
    let e = gesture_event(&mut ev);
    assert_eq!((e["kind"].as_str(), e["direction"].as_str()), (Some("pinch"), Some("in")));

    // Actions are configurable; off, swipes do nothing.
    c.call("config.set", json!({"path": "input.gestures.swipe3.down", "value": "call:keys.show"})).unwrap();
    wait_until("config", || {
        (c.call("config.get", json!({"path": "input.gestures.swipe3.down"})).ok()? == "call:keys.show").then_some(())
    });
    std::thread::sleep(Duration::from_millis(200));
    c.call("compositor.gesture", json!({"fingers": 3, "dy": 140.0})).unwrap();
    wait_until("keys", || (c.call("keys.state", Value::Null).ok()?["visible"] == true).then_some(()));
    c.call("keys.hide", Value::Null).unwrap();
    c.call("config.set", json!({"path": "input.gestures.enabled", "value": false})).unwrap();
    wait_until("off", || {
        (c.call("config.get", json!({"path": "input.gestures.enabled"})).ok()? == false).then_some(())
    });
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(c.call("compositor.gesture", json!({"fingers": 3, "dx": -150.0})).unwrap()["page"], 0);
    assert!(c.call("compositor.gesture", json!({"kind": "wiggle"})).is_err());
    drop(daemon);
}
