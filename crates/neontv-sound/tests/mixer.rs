//! End-to-end: NeonMixer and media keys in `neontv-sound`, against a fake
//! `pactl` (tests/fake-pactl.py) and a fake MPRIS player on a private
//! session bus. Needs python3 and dbus-daemon; skipped otherwise.

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use neontv_ipc::proto::code;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zbus::zvariant::{OwnedValue, Value as ZValue};

struct Kill(Child);

impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn which(p: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|d| d.join(p)).find(|f| f.is_file()))
}

fn wait_until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn next(c: &mut Client, topic: &str) -> Value {
    loop {
        let e = c.next_event().expect("event");
        if e.topic == topic {
            return e.data;
        }
    }
}

fn err_code(r: Result<Value, neontv_ipc::Error>) -> i64 {
    match r {
        Err(neontv_ipc::Error::Rpc(e)) => e.code,
        other => panic!("expected an error, got {other:?}"),
    }
}

fn vol(f: f64) -> Value {
    let v = (f * 65536.0).round();
    json!({"front-left": {"value": v}, "front-right": {"value": v}})
}

fn write_state(path: &Path) {
    let state = json!({
        "default_sink": "hdmi",
        "default_source": "mic",
        "sinks": [
            {"index": 55, "name": "speakers", "description": "Built-in Speakers", "mute": false, "volume": vol(0.5)},
            {"index": 60, "name": "hdmi", "description": "Living Room TV", "mute": false, "volume": vol(0.8)},
        ],
        "sources": [
            {"index": 56, "name": "speakers.monitor", "description": "Monitor of Speakers", "monitor_of_sink": "speakers", "mute": false, "volume": vol(1.0)},
            {"index": 70, "name": "mic", "description": "Headset Microphone", "monitor_of_sink": "n/a", "mute": false, "volume": vol(0.9)},
        ],
        "sink_inputs": [
            {"index": 120, "sink": 60, "mute": false, "corked": false, "volume": vol(1.0), "properties": {"application.name": "Video Player", "media.name": "Film"}},
        ],
        "source_outputs": [],
    });
    std::fs::write(path, state.to_string()).unwrap();
}

/// A media player that records what it was told.
struct Player {
    calls: Arc<Mutex<Vec<String>>>,
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    fn play_pause(&self) {
        self.calls.lock().unwrap().push("PlayPause".into());
    }
    fn next(&self) {
        self.calls.lock().unwrap().push("Next".into());
    }
    fn previous(&self) {
        self.calls.lock().unwrap().push("Previous".into());
    }
    fn stop(&self) {
        self.calls.lock().unwrap().push("Stop".into());
    }
    #[zbus(property)]
    fn playback_status(&self) -> String {
        "Playing".into()
    }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        HashMap::from([
            ("xesam:title".to_owned(), OwnedValue::try_from(ZValue::from("Neon Nights")).unwrap()),
            ("xesam:artist".to_owned(), OwnedValue::try_from(ZValue::from(vec!["The Tiles"])).unwrap()),
        ])
    }
}

struct Root;

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    #[zbus(property)]
    fn identity(&self) -> String {
        "Test Player".into()
    }
}

#[test]
fn mixer_and_media_keys() {
    let (Some(_python), Some(dbus_daemon)) = (which("python3"), which("dbus-daemon")) else {
        eprintln!("skipping: python3 or dbus-daemon missing");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("pactl.json");
    write_state(&state);
    let fake = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake-pactl.py");

    let mut bus = Kill(
        Command::new(dbus_daemon)
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut address = String::new();
    BufReader::new(bus.0.stdout.take().unwrap()).read_line(&mut address).unwrap();
    let address = address.trim().to_owned();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let player = zbus::blocking::connection::Builder::address(address.as_str())
        .unwrap()
        .name("org.mpris.MediaPlayer2.testplayer")
        .unwrap()
        .serve_at("/org/mpris/MediaPlayer2", Player { calls: calls.clone() })
        .unwrap()
        .serve_at("/org/mpris/MediaPlayer2", Root)
        .unwrap()
        .build()
        .unwrap();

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
            .env("NEONTV_PACTL", &fake)
            .env("FAKE_PACTL_STATE", &state)
            .env("DBUS_SESSION_BUS_ADDRESS", &address)
            .env("XDG_CACHE_HOME", dir.path().join("cache"))
            .env("XDG_DATA_HOME", dir.path().join("data"))
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .env("NEONTV_LOG", std::env::var("NEONTV_TEST_LOG").unwrap_or_else(|_| "warn".into()))
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut c = Client::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut ev = Client::connect(&sock).unwrap();
    ev.set_timeout(Some(Duration::from_secs(10))).unwrap();
    ev.subscribe(&["mixer", "media"], &[]).unwrap();

    // The devices and streams.
    let s = wait_until("mixer", || c.call("mixer.state", Value::Null).ok());
    assert_eq!(s["available"], true);
    assert_eq!(s["outputs"].as_array().unwrap().len(), 2);
    assert_eq!(s["inputs"].as_array().unwrap().len(), 1, "monitors are not microphones");
    assert_eq!(s["summary"]["output"], "Living Room TV");
    assert_eq!(s["streams"][0]["app"], "Video Player");
    assert_eq!(s["streams"][0]["device"], "hdmi");

    // Choose the speakers; turn them up a step, with the on-screen display.
    let s = c.call("mixer.default", json!({"kind": "output", "id": "speakers"})).unwrap();
    assert_eq!(s["default_output"], "speakers");
    assert_eq!(next(&mut ev, "mixer.changed")["output"], "Built-in Speakers");
    c.call("mixer.volume", json!({"delta": "step", "osd": true})).unwrap();
    let osd = next(&mut ev, "mixer.osd");
    assert_eq!((osd["kind"].as_str(), osd["label"].as_str()), (Some("volume"), Some("Built-in Speakers")));
    assert!((osd["value"].as_f64().unwrap() - 0.55).abs() < 0.011, "{osd}");
    let s = c.call("mixer.volume", json!({"value": 3.0})).unwrap();
    assert_eq!(s["summary"]["volume"], 1.5, "at most 150 %");
    // Mute; turning it up unmutes.
    let s = c.call("mixer.mute", json!({})).unwrap();
    assert_eq!(s["summary"]["muted"], true);
    let s = c.call("mixer.volume", json!({"value": 0.6})).unwrap();
    assert_eq!(s["summary"]["muted"], true, "setting a value leaves mute alone");
    let s = c.call("mixer.volume", json!({"delta": 0.1})).unwrap();
    assert_eq!(s["summary"]["muted"], false);
    // The microphone.
    c.call("mixer.mic_mute", json!({"osd": true})).unwrap();
    let osd = loop {
        let o = next(&mut ev, "mixer.osd");
        if o["kind"] == "mic" {
            break o;
        }
    };
    assert_eq!((osd["muted"].as_bool(), osd["label"].as_str()), (Some(true), Some("Headset Microphone")));
    // An application: its own volume, mute, and another output.
    let s = c.call("mixer.volume", json!({"target": "stream:120", "value": 0.3})).unwrap();
    assert!((s["streams"][0]["volume"].as_f64().unwrap() - 0.3).abs() < 0.011);
    let s = c.call("mixer.mute", json!({"target": "stream:120", "muted": true})).unwrap();
    assert_eq!(s["streams"][0]["muted"], true);
    let s = c.call("mixer.move", json!({"stream": 120, "output": "speakers"})).unwrap();
    assert_eq!(s["streams"][0]["device"], "speakers");
    // Refused.
    assert_eq!(err_code(c.call("mixer.default", json!({"id": "nope"}))), code::NOT_FOUND);
    assert_eq!(err_code(c.call("mixer.move", json!({"stream": 9, "output": "hdmi"}))), code::NOT_FOUND);
    assert_eq!(err_code(c.call("mixer.volume", json!({"target": "speaker", "value": 1}))), code::INVALID_PARAMS);
    assert_eq!(err_code(c.call("mixer.volume", json!({}))), code::INVALID_PARAMS);

    // A change made elsewhere is noticed.
    let mut st: Value = serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
    st["sinks"][0]["volume"] = vol(0.2);
    std::fs::write(&state, st.to_string()).unwrap();
    let changed = loop {
        let e = next(&mut ev, "mixer.changed");
        if (e["volume"].as_f64().unwrap_or(0.0) - 0.2).abs() < 0.011 {
            break e;
        }
    };
    assert_eq!(changed["output"], "Built-in Speakers");

    // Media keys reach the player.
    let m = c.call("media.state", Value::Null).unwrap();
    assert_eq!(m["players"][0]["name"], "Test Player");
    assert_eq!(m["players"][0]["title"], "Neon Nights");
    assert_eq!(m["players"][0]["artist"], "The Tiles");
    c.call("media.play_pause", Value::Null).unwrap();
    c.call("media.next", Value::Null).unwrap();
    assert_eq!(next(&mut ev, "media.command")["action"], "PlayPause");
    assert_eq!(*calls.lock().unwrap(), ["PlayPause", "Next"]);
    drop(player);
    assert_eq!(err_code(c.call("media.stop", Value::Null)), code::NOT_FOUND, "no player left");
    drop(daemon);
}
