//! End-to-end: NeonBoot. The logo (a press skips it), the live checks with
//! their verdict (here: no sound service and a start-up program that fails
//! are warnings), "Press A to continue" taking every key and click, the
//! report and events afterwards; then, with everything fine and
//! `shell.press_to_start` off, it goes on by itself.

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

fn check<'a>(state: &'a Value, id: &str) -> &'a Value {
    state["checks"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap()
}

/// The next event on `topic`.
fn event(c: &mut Client, topic: &str) -> Value {
    loop {
        let e = c.next_event().expect("event");
        if e.topic == topic {
            return e.data;
        }
    }
}

#[test]
fn boot_sequence() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    let file = dir.path().join("neontv.toml");
    std::fs::write(
        &file,
        r#"[boot]
check_timeout_s = 4
min_free_gib = 0.0

[[session.autostart]]
name = "sleeper"
cmd = ["sleep", "60"]

[[session.autostart]]
name = "broken"
cmd = ["false"]
restart = "never"
"#,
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
    let mut events = Client::connect(&sock).unwrap();
    events.set_timeout(Some(Duration::from_secs(15))).unwrap();
    events.subscribe(&["boot"], &[]).unwrap();
    let wl_name = format!("neontv-boot-{}", std::process::id());
    let _comp = Kill(
        Command::new(env!("CARGO_BIN_EXE_neontv-compositor"))
            .args(["--backend", "headless", "--size", "1280x720", "--boot", "--socket-name", &wl_name, "--ipc-socket"])
            .arg(&sock)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("NEONTV_POWER_SUPPLY", dir.path().join("no-power-supply"))
            .env("NEONTV_LOG", "warn")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut c = Client::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(10))).unwrap();
    let s = wait_until("compositor", || c.call("boot.state", Value::Null).ok());
    assert_eq!(s["active"], true);
    assert_eq!(s["stage"], "logo");
    assert_eq!(event(&mut events, "boot.started")["logo"], true);

    // A key during the logo skips it; while checking, keys do nothing else.
    let selection = c.call("grid.state", Value::Null).unwrap()["selection"].clone();
    c.call("compositor.key", json!({"codes": [28]})).unwrap();
    let s = c.call("boot.state", Value::Null).unwrap();
    assert_eq!(s["stage"], "checks");
    assert_eq!(check(&s, "screens")["status"], "ok");
    assert!(check(&s, "screens")["detail"].as_str().unwrap().starts_with("1280×720"));
    assert_eq!(check(&s, "controls")["detail"], "virtual (headless)");
    assert_eq!(check(&s, "power")["detail"], "mains power");
    c.call("compositor.key", json!({"codes": [106]})).unwrap();
    assert_eq!(c.call("grid.state", Value::Null).unwrap()["selection"], selection, "the grid got no key");
    assert_eq!(c.call("boot.state", Value::Null).unwrap()["active"], true, "not before the checks are done");

    // The verdict: the sound service never answered, a start-up program
    // failed; the rest is fine.
    let checked = event(&mut events, "boot.checked");
    assert_eq!(checked["ok"], false);
    assert_eq!(checked["summary"], "Started with 2 warnings.");
    let s = c.call("boot.state", Value::Null).unwrap();
    assert_eq!(check(&s, "service")["status"], "ok");
    assert_eq!(check(&s, "config")["status"], "ok");
    assert_eq!(check(&s, "sound")["status"], "warn");
    assert_eq!(check(&s, "storage")["status"], "ok");
    let auto = check(&s, "autostart");
    assert_eq!(auto["status"], "warn");
    assert!(auto["detail"].as_str().unwrap().contains("broken stopped (exit 1)"), "{auto}");
    let problems = s["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 2);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(c.call("boot.state", Value::Null).unwrap()["active"], true, "it waits for a press");

    // A click goes on; the grid takes input again.
    c.call("compositor.click", json!({})).unwrap();
    let done = event(&mut events, "boot.done");
    assert_eq!(done["summary"], "Started with 2 warnings.");
    assert!(done["duration_ms"].as_f64().unwrap() > 1000.0);
    let s = c.call("boot.state", Value::Null).unwrap();
    assert_eq!(s["active"], false);
    assert_eq!(s["last"]["problems"].as_array().unwrap().len(), 2);
    assert!(c.call("boot.continue", Value::Null).is_err());
    c.call("compositor.key", json!({"codes": [106]})).unwrap();
    assert_ne!(c.call("grid.state", Value::Null).unwrap()["selection"], selection);

    // ── Everything fine, no press asked for: it goes on by itself.
    c.call(
        "config.apply",
        json!({"ops": [
            {"op": "set", "path": "session.autostart", "value": [{"name": "sleeper", "cmd": ["sleep", "60"]}]},
            {"op": "set", "path": "audio.bgm.enabled", "value": false},
            {"op": "set", "path": "audio.sfx.enabled", "value": false},
            {"op": "set", "path": "shell.press_to_start", "value": false},
            {"op": "set", "path": "shell.startup_animation", "value": false},
        ]}),
    )
    .unwrap();
    wait_until("config applied", || {
        let v = c.call("compositor.state", Value::Null).ok()?;
        let _ = v;
        let p = c.call("config.get", json!({"path": "shell.press_to_start"})).ok()?;
        (p == false).then_some(())
    });
    std::thread::sleep(Duration::from_millis(300));
    let s = c.call("boot.run", Value::Null).unwrap();
    assert_eq!(s["stage"], "checks", "no logo");
    let checked = event(&mut events, "boot.checked");
    assert_eq!(checked["ok"], true, "{checked}");
    assert_eq!(checked["summary"], "Everything started perfectly.");
    let s = c.call("boot.state", Value::Null).unwrap();
    assert_eq!(check(&s, "sound")["detail"], "music and sounds are off");
    assert_eq!(check(&s, "autostart")["detail"], "sleeper running");
    let done = event(&mut events, "boot.done");
    assert_eq!(done["ok"], true);
    assert_eq!(c.call("boot.state", Value::Null).unwrap()["active"], false);

    // force skips the checks.
    c.call("boot.run", Value::Null).unwrap();
    c.call("boot.continue", json!({"force": true})).unwrap();
    wait_until("left", || (c.call("boot.state", Value::Null).ok()?["active"] == false).then_some(()));
    drop(daemon);
}
