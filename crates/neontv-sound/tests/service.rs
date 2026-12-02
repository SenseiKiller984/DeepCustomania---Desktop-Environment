//! End-to-end: neontvd + `neontv-sound --silent`. Cues follow bus events,
//! the music scene follows channels, configuration applies live and the
//! visualizer publishes `sound.spectrum` while leased.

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
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn last_cue(c: &mut Client) -> Option<String> {
    let s = c.call("sound.state", Value::Null).ok()?;
    s["sfx"]["last"]["cue"].as_str().map(str::to_owned)
}

#[test]
fn sound_service_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("neontv.toml");
    std::fs::write(&file, "").unwrap();
    let sock = dir.path().join("neontv.sock");
    let daemon = DaemonHandle::spawn(Options {
        sources: Sources::isolated(file),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("packs")),
    })
    .unwrap();
    let _sound = Kill(
        Command::new(env!("CARGO_BIN_EXE_neontv-sound"))
            .arg("--silent")
            .env("NEONTV_SOCKET", &sock)
            .env("XDG_CACHE_HOME", dir.path().join("cache"))
            .env("XDG_DATA_HOME", dir.path().join("data"))
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .env("NEONTV_LOG", "warn")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut c = Client::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(5))).unwrap();

    // It greets the session.
    assert_eq!(wait_until("startup cue", || last_cue(&mut c).filter(|q| q == "startup")), "startup");
    let state = c.call("sound.state", Value::Null).unwrap();
    assert_eq!(state["audible"], false);
    assert_eq!(state["sfx"]["pack"], "neon-default");

    // Events play their cues.
    for (topic, data, cue) in
        [("grid.hover", json!({"channel": "files"}), "tile_hover"), ("grid.page", json!({"page": 1}), "page_flip")]
    {
        c.call("events.emit", json!({"topic": topic, "data": data})).unwrap();
        wait_until(cue, || last_cue(&mut c).filter(|q| q == cue));
    }
    // Daemon events too (package-job cues are covered by unit tests: only
    // neontvd may emit `pkg.*`).
    c.call("mode.set", json!({"mode": "advanced"})).unwrap();
    wait_until("mode_switch", || last_cue(&mut c).filter(|q| q == "mode_switch"));

    // The music scene follows channels; app channels duck it.
    c.call("events.emit", json!({"topic": "channel.opened", "data": {"channel": "store", "kind": "store"}})).unwrap();
    wait_until("store scene", || (c.call("sound.state", Value::Null).ok()?["music"]["scene"] == "store").then_some(()));
    c.call("events.emit", json!({"topic": "channel.opened", "data": {"channel": "terminal", "kind": "app"}})).unwrap();
    wait_until("ducked", || (c.call("sound.state", Value::Null).ok()?["music"]["ducked"] == true).then_some(()));
    c.call("events.emit", json!({"topic": "channel.closed", "data": {"channel": "terminal"}})).unwrap();
    wait_until("grid scene", || {
        let s = c.call("sound.state", Value::Null).ok()?;
        (s["music"]["scene"] == "grid" && s["music"]["ducked"] == false).then_some(())
    });

    // Direct playback and validation.
    let r = c.call("sound.play", json!({"cue": "back", "pitch": 1.0})).unwrap();
    assert_eq!((r["played"].as_bool(), r["cue"].as_str()), (Some(true), Some("back")));
    assert!(c.call("sound.play", json!({})).is_err());
    assert!(c.call("sound.play", json!({"file": "/nonexistent.wav"})).is_err());
    let cues = c.call("sound.cues", Value::Null).unwrap();
    assert!(cues["cues"]["install_done"].is_string());

    // Jingles: a preview card plays the channel's generated tune; its own
    // file when it has one; opening the channel stops it.
    let j = c.call("sound.jingle", json!({"channel": "store"})).unwrap();
    assert_eq!((j["played"].as_bool(), j["generated"].as_bool()), (Some(true), Some(true)));
    assert!(j["notes"].as_u64().unwrap() >= 5);
    c.call("events.emit", json!({"topic": "channel.preview", "data": {"channel": "files", "jingle": ""}})).unwrap();
    wait_until("jingle", || (c.call("sound.state", Value::Null).ok()?["jingle"] == "files").then_some(()));
    c.call("events.emit", json!({"topic": "channel.opened", "data": {"channel": "files", "kind": "files"}})).unwrap();
    wait_until("jingle stopped", || c.call("sound.state", Value::Null).ok()?["jingle"].is_null().then_some(()));
    let own = c.call("sound.jingle", json!({"file": "sounds/install_done.wav"})).unwrap();
    assert_eq!((own["played"].as_bool(), own["generated"].as_bool()), (Some(true), Some(false)));
    assert_eq!(c.call("sound.jingle", json!({"file": "no/such.ogg"})).unwrap()["played"], false);
    assert!(c.call("sound.jingle", json!({})).is_err());
    // Moving tiles has its cues.
    c.call("events.emit", json!({"topic": "channel.grabbed", "data": {"channel": "store"}})).unwrap();
    wait_until("tile_grab", || last_cue(&mut c).filter(|q| q == "tile_grab"));
    c.call("events.emit", json!({"topic": "channel.moved", "data": {"channel": "store"}})).unwrap();
    wait_until("tile_drop", || last_cue(&mut c).filter(|q| q == "tile_drop"));

    // Configuration applies live: effects off.
    c.call("config.set", json!({"path": "audio.sfx.enabled", "value": false})).unwrap();
    wait_until("sfx disabled", || {
        let r = c.call("sound.play", json!({"cue": "back"})).ok()?;
        (r["played"] == false).then_some(())
    });

    // The visualizer: a fake capture command, leased like the compositor does.
    let cmd = json!(["sh", "-c", "while :; do head -c 4096 /dev/urandom; sleep 0.05; done"]);
    c.call("config.set", json!({"path": "audio.visualizer.command", "value": cmd})).unwrap();
    let mut events = Client::connect(&sock).unwrap();
    events.set_timeout(Some(Duration::from_secs(5))).unwrap();
    events.subscribe(&["sound.spectrum"], &[]).unwrap();
    wait_until("visualizer lease", || {
        let v = c.call("sound.visualizer", json!({"active": true})).ok()?;
        (v["capturing"] == true).then_some(())
    });
    let ev = events.next_event().unwrap();
    let bands = ev.data["bands"].as_array().unwrap();
    assert_eq!(bands.len(), 24);
    assert!(bands.iter().all(|b| (0.0..=1.0).contains(&b.as_f64().unwrap())));
    let v = c.call("sound.visualizer", json!({"active": false})).unwrap();
    assert_eq!(v["capturing"], false);

    drop(daemon);
}
