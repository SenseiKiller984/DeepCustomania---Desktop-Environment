//! End-to-end: NeonPower. A fake battery in a sysfs-like directory, a fake
//! `systemctl` that records what it is asked, and a fake
//! power-profiles-daemon on a private bus standing in for the system bus:
//! battery state, switching profiles (by hand and when the plug changes),
//! what closing the lid does on battery and on mains, and the low and
//! critical battery warnings. Needs dbus-daemon; skipped otherwise.

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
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
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// power-profiles-daemon's interface.
struct Profiles {
    active: Arc<Mutex<String>>,
}

#[zbus::interface(name = "net.hadess.PowerProfiles")]
impl Profiles {
    #[zbus(property)]
    fn active_profile(&self) -> String {
        self.active.lock().unwrap().clone()
    }

    #[zbus(property)]
    fn set_active_profile(&mut self, p: String) {
        *self.active.lock().unwrap() = p;
    }

    #[zbus(property)]
    fn profiles(&self) -> Vec<HashMap<String, OwnedValue>> {
        ["performance", "balanced", "power-saver"]
            .iter()
            .map(|p| {
                HashMap::from([
                    ("Profile".to_owned(), OwnedValue::try_from(ZValue::from(*p)).unwrap()),
                    ("Driver".to_owned(), OwnedValue::try_from(ZValue::from("fake")).unwrap()),
                ])
            })
            .collect()
    }
}

fn set(dir: &Path, sub: &str, file: &str, v: &str) {
    std::fs::create_dir_all(dir.join(sub)).unwrap();
    std::fs::write(dir.join(sub).join(file), format!("{v}\n")).unwrap();
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

#[test]
fn power_battery_profiles_lid() {
    let Some(dbus_daemon) = which("dbus-daemon") else {
        eprintln!("skipping: dbus-daemon not installed");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();

    // A laptop on battery.
    let supply = dir.path().join("power_supply");
    set(&supply, "AC", "type", "Mains");
    set(&supply, "AC", "online", "0");
    set(&supply, "BAT0", "type", "Battery");
    set(&supply, "BAT0", "capacity", "80");
    set(&supply, "BAT0", "status", "Discharging");
    set(&supply, "BAT0", "energy_now", "40000000");
    set(&supply, "BAT0", "energy_full", "50000000");
    set(&supply, "BAT0", "power_now", "10000000");
    let log = dir.path().join("systemctl.log");
    let systemctl = dir.path().join("systemctl");
    script(&systemctl, &format!("echo \"$1\" >> {}", log.display()));
    let locked = dir.path().join("locked");
    let locker = dir.path().join("locker");
    script(&locker, &format!("touch {}", locked.display()));
    let calls = || std::fs::read_to_string(&log).unwrap_or_default().lines().map(str::to_owned).collect::<Vec<_>>();

    // power-profiles-daemon on a private bus.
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
    let active = Arc::new(Mutex::new("balanced".to_owned()));
    let _ppd = zbus::blocking::connection::Builder::address(address.as_str())
        .unwrap()
        .name("net.hadess.PowerProfiles")
        .unwrap()
        .serve_at("/net/hadess/PowerProfiles", Profiles { active: active.clone() })
        .unwrap()
        .build()
        .unwrap();

    let file = dir.path().join("neontv.toml");
    std::fs::write(
        &file,
        format!(
            "[session]\nautostart = []\n\n[power]\nlid_close_on_ac = \"blank\"\nprofile_on_ac = \"performance\"\nlock_command = [\"{}\"]\n",
            locker.display()
        ),
    )
    .unwrap();
    let sock = runtime.join("neontv.sock");
    let daemon = DaemonHandle::spawn(Options {
        sources: Sources::isolated(file),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("data")),
    })
    .unwrap();
    let mut events = Client::connect(&sock).unwrap();
    events.set_timeout(Some(Duration::from_secs(15))).unwrap();
    events.subscribe(&["power", "session.idle"], &[]).unwrap();
    let wl_name = format!("neontv-power-{}", std::process::id());
    let _comp = Kill(
        Command::new(env!("CARGO_BIN_EXE_neontv-compositor"))
            .args(["--backend", "headless", "--size", "1280x720", "--socket-name", &wl_name, "--ipc-socket"])
            .arg(&sock)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("NEONTV_POWER_SUPPLY", &supply)
            .env("NEONTV_POWER_INTERVAL_MS", "150")
            .env("NEONTV_SYSTEMCTL", &systemctl)
            .env("DBUS_SYSTEM_BUS_ADDRESS", &address)
            .env("NEONTV_LOG", "warn")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut c = Client::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(10))).unwrap();

    // ── The battery and the profiles.
    let s = wait_until("power state", || {
        let s = c.call("power.state", Value::Null).ok()?;
        (s["profiles"]["active"] == "balanced").then_some(s)
    });
    assert_eq!(s["battery"], json!({"percent": 80, "status": "Discharging", "minutes": 240}));
    assert_eq!(s["ac"], false);
    assert_eq!(s["profiles"]["available"], json!(["performance", "balanced", "power-saver"]));
    assert_eq!(s["lid_inhibited"], false, "headless sessions leave the lid to logind");
    c.call("power.profile", json!({"profile": "power-saver"})).unwrap();
    wait_until("power saver", || {
        let s = c.call("power.state", Value::Null).ok()?;
        (s["profiles"]["active"] == "power-saver").then_some(())
    });
    assert_eq!(*active.lock().unwrap(), "power-saver");
    assert!(c.call("power.profile", json!({"profile": "turbo"})).is_err());

    // ── The lid on battery: suspend (the default).
    c.call("power.lid", json!({"closed": true})).unwrap();
    let lid = loop {
        let e = events.next_event().unwrap();
        if e.topic == "power.lid" {
            break e.data;
        }
    };
    assert_eq!((lid["closed"].as_bool(), lid["action"].as_str()), (Some(true), Some("suspend")));
    wait_until("suspended", || calls().contains(&"suspend".to_owned()).then_some(()));
    c.call("power.lid", json!({"closed": false})).unwrap();

    // ── Plugged in: the mains profile; the lid now blanks the screen.
    set(&supply, "AC", "online", "1");
    set(&supply, "BAT0", "status", "Charging");
    wait_until("performance", || {
        let s = c.call("power.state", Value::Null).ok()?;
        (s["ac"] == true && s["profiles"]["active"] == "performance").then_some(())
    });
    c.call("power.lid", json!({"closed": true})).unwrap();
    loop {
        let e = events.next_event().unwrap();
        if e.topic == "session.idle" && e.data["blanked"] == true {
            break;
        }
    }
    assert!(!calls().iter().any(|c| c != "suspend"), "{:?}", calls());
    c.call("power.lid", json!({"closed": false})).unwrap();

    // ── Unplugged and running low: a notice; critical: hibernate.
    set(&supply, "AC", "online", "0");
    set(&supply, "BAT0", "status", "Discharging");
    set(&supply, "BAT0", "capacity", "12");
    let notice = wait_until("low notice", || {
        let d = c.call("board.day", Value::Null).ok()?;
        d["entries"].as_array()?.iter().find(|e| e["title"] == "Battery low").cloned()
    });
    assert_eq!(notice["text"], "Battery at 12%: plug in soon");
    set(&supply, "BAT0", "capacity", "4");
    wait_until("hibernated", || calls().contains(&"hibernate".to_owned()).then_some(()));
    wait_until("critical notice", || {
        let d = c.call("board.day", Value::Null).ok()?;
        d["entries"].as_array()?.iter().any(|e| e["title"] == "Battery critical").then_some(())
    });

    // ── An action on request: lock with the configured locker.
    c.call("power.action", json!({"action": "lock"})).unwrap();
    wait_until("locker ran", || locked.exists().then_some(()));
    assert!(c.call("power.action", json!({"action": "dance"})).is_err());
    drop(daemon);
}
