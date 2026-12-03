//! End-to-end: keyboard layouts. Two layouts from the configuration; the
//! active one switches with `$leader+space`, `keyboard.next` / `.set`, or an
//! XKB `grp:` option (xkb does it; the compositor notices); each switch is
//! announced and shown on screen; NeonKeys follows the letters; and the
//! repeat settings reach the keyboard.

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

fn layout_event(c: &mut Client) -> Value {
    loop {
        let e = c.next_event().unwrap();
        if e.topic == "keyboard.layout" {
            return e.data;
        }
    }
}

#[test]
fn keyboard_layouts() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    let file = dir.path().join("neontv.toml");
    std::fs::write(
        &file,
        "[session]\nautostart = []\n\n[input.keyboard]\nlayout = \"us,de\"\nvariant = \",nodeadkeys\"\n",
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
    ev.subscribe(&["keyboard"], &[]).unwrap();
    let wl_name = format!("neontv-kbd-{}", std::process::id());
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

    // Both layouts, the first active; NeonKeys shows QWERTY letters.
    let s = wait_until("two layouts", || {
        let s = c.call("keyboard.state", Value::Null).ok()?;
        (s["layouts"].as_array()?.len() == 2).then_some(s)
    });
    assert_eq!(s["active"], 0);
    assert_eq!(s["layouts"][0]["code"], "us");
    assert_eq!(s["layouts"][1]["variant"], "nodeadkeys");
    assert!(s["layouts"][1]["name"].as_str().unwrap().starts_with("German"), "{s}");
    assert_eq!(s["keys_letters"], "qwerty");

    // Super+Space: the next layout, announced and shown.
    c.call("compositor.key", json!({"codes": [125, 57]})).unwrap();
    let e = layout_event(&mut ev);
    assert_eq!((e["index"].as_u64(), e["code"].as_str()), (Some(1), Some("de")));
    let st = c.call("compositor.state", Value::Null).unwrap();
    assert!(st["osd"].as_str().unwrap().contains("German"), "{st}");
    let s = c.call("keyboard.state", Value::Null).unwrap();
    assert_eq!((s["active"].as_u64(), s["keys_letters"].as_str()), (Some(1), Some("qwertz")));
    // And round again.
    c.call("keyboard.next", Value::Null).unwrap();
    assert_eq!(layout_event(&mut ev)["code"], "us");
    c.call("keyboard.set", json!({"index": 1})).unwrap();
    assert_eq!(layout_event(&mut ev)["index"], 1);
    assert!(c.call("keyboard.set", json!({"index": 5})).is_err());
    c.call("keyboard.set", json!({"index": 0})).unwrap();
    layout_event(&mut ev);

    // An XKB switch key: xkb switches, the compositor notices.
    c.call("config.set", json!({"path": "input.keyboard.options", "value": "grp:alt_shift_toggle"})).unwrap();
    wait_until("options applied", || {
        let s = c.call("keyboard.state", Value::Null).ok()?;
        (s["options"] == "grp:alt_shift_toggle").then_some(())
    });
    c.call("compositor.key", json!({"codes": [56, 42]})).unwrap(); // Alt+Shift
    assert_eq!(layout_event(&mut ev)["code"], "de");

    // Repeat settings apply; one layout means no switching.
    c.call("config.set", json!({"path": "input.keyboard.layout", "value": "fr"})).unwrap();
    c.call("config.set", json!({"path": "input.keyboard.repeat_rate", "value": 40})).unwrap();
    let s = wait_until("one layout", || {
        let s = c.call("keyboard.state", Value::Null).ok()?;
        (s["layouts"].as_array()?.len() == 1 && s["repeat_rate"] == 40).then_some(s)
    });
    assert_eq!((s["active"].as_u64(), s["keys_letters"].as_str()), (Some(0), Some("azerty")));
    assert!(c.call("keyboard.next", Value::Null).is_err());
    drop(daemon);
}
