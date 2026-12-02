//! End-to-end: pairing a NeonRemote from the Options channel, against a
//! fake BlueZ on a private bus standing in for the system bus. Search finds
//! the remote (and not the headphones next to it), Pair pairs, trusts and
//! connects it, Forget removes it; Calibrate starts the compositor's
//! on-screen calibration. Needs `dbus-daemon` and the compositor next to
//! this binary; skipped otherwise.

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zbus::object_server::ObjectServer;
use zbus::zvariant::OwnedObjectPath;

struct Kill(Child);

impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn which(p: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|d| d.join(p)).find(|f| f.is_file()))
}

const ADAPTER: &str = "/org/bluez/hci0";
const REMOTE: &str = "/org/bluez/hci0/dev_00_1F_32_AA_BB_CC";
const PHONES: &str = "/org/bluez/hci0/dev_11_22_33_44_55_66";

/// What the fake saw.
#[derive(Debug, Default)]
struct Log {
    calls: Vec<String>,
}

struct Adapter {
    discovering: bool,
    powered: bool,
    log: Arc<Mutex<Log>>,
}

#[zbus::interface(name = "org.bluez.Adapter1")]
impl Adapter {
    async fn set_discovery_filter(&mut self, _filter: std::collections::HashMap<String, zbus::zvariant::OwnedValue>) {
        self.log.lock().unwrap().calls.push("SetDiscoveryFilter".into());
    }

    async fn start_discovery(&mut self, #[zbus(object_server)] server: &ObjectServer) -> zbus::fdo::Result<()> {
        self.log.lock().unwrap().calls.push("StartDiscovery".into());
        self.discovering = true;
        let dev = |name: &str, addr: &str| Device {
            name: name.into(),
            address: addr.into(),
            paired: false,
            trusted: false,
            connected: false,
            log: self.log.clone(),
        };
        server.at(REMOTE, dev("Nintendo RVL-CNT-01-TR", "00:1F:32:AA:BB:CC")).await?;
        server.at(PHONES, dev("Headphones", "11:22:33:44:55:66")).await?;
        Ok(())
    }

    async fn stop_discovery(&mut self) {
        self.log.lock().unwrap().calls.push("StopDiscovery".into());
        self.discovering = false;
    }

    async fn remove_device(
        &mut self,
        device: OwnedObjectPath,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> zbus::fdo::Result<()> {
        self.log.lock().unwrap().calls.push(format!("RemoveDevice {}", device.as_str()));
        server.remove::<Device, _>(device.as_str()).await?;
        Ok(())
    }

    #[zbus(property)]
    fn discovering(&self) -> bool {
        self.discovering
    }

    #[zbus(property)]
    fn powered(&self) -> bool {
        self.powered
    }

    #[zbus(property)]
    fn set_powered(&mut self, on: bool) {
        self.log.lock().unwrap().calls.push(format!("Powered {on}"));
        self.powered = on;
    }
}

struct Device {
    name: String,
    address: String,
    paired: bool,
    trusted: bool,
    connected: bool,
    log: Arc<Mutex<Log>>,
}

#[zbus::interface(name = "org.bluez.Device1")]
impl Device {
    async fn pair(&mut self) {
        self.log.lock().unwrap().calls.push(format!("Pair {}", self.address));
        self.paired = true;
    }

    async fn connect(&mut self) {
        self.log.lock().unwrap().calls.push(format!("Connect {}", self.address));
        self.connected = true;
    }

    #[zbus(property)]
    fn name(&self) -> String {
        self.name.clone()
    }

    #[zbus(property)]
    fn alias(&self) -> String {
        self.name.clone()
    }

    #[zbus(property)]
    fn address(&self) -> String {
        self.address.clone()
    }

    #[zbus(property)]
    fn paired(&self) -> bool {
        self.paired
    }

    #[zbus(property)]
    fn connected(&self) -> bool {
        self.connected
    }

    #[zbus(property)]
    fn trusted(&self) -> bool {
        self.trusted
    }

    #[zbus(property)]
    fn set_trusted(&mut self, on: bool) {
        self.log.lock().unwrap().calls.push(format!("Trusted {on} {}", self.address));
        self.trusted = on;
    }
}

#[test]
fn pairing_remotes() {
    let app_bin = PathBuf::from(env!("CARGO_BIN_EXE_neontv-settings"));
    let bin_dir = app_bin.parent().unwrap().to_path_buf();
    let comp_bin = bin_dir.join("neontv-compositor");
    let Some(dbus_daemon) = which("dbus-daemon") else {
        eprintln!("skipping: dbus-daemon not installed");
        return;
    };
    if !comp_bin.is_file() {
        eprintln!("skipping: {} not built (run cargo test --workspace)", comp_bin.display());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();

    // A private bus standing in for the system bus, with the fake BlueZ.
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
    let log = Arc::new(Mutex::new(Log::default()));
    let bluez = zbus::blocking::connection::Builder::address(address.as_str())
        .unwrap()
        .name("org.bluez")
        .unwrap()
        .serve_at("/", zbus::fdo::ObjectManager)
        .unwrap()
        .serve_at(ADAPTER, Adapter { discovering: false, powered: false, log: log.clone() })
        .unwrap()
        .build()
        .unwrap();

    let file = dir.path().join("neontv.toml");
    std::fs::write(&file, "[session]\nautostart = []\n").unwrap();
    let sock = runtime.join("neontv.sock");
    let daemon = DaemonHandle::spawn(Options {
        sources: Sources::isolated(file),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("data/neontv")),
    })
    .unwrap();
    let path = std::env::join_paths(
        std::iter::once(bin_dir.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap();
    let wl_name = format!("neontv-remote-pair-{}", std::process::id());
    let _comp = Kill(
        Command::new(&comp_bin)
            .args(["--backend", "headless", "--size", "1280x720", "--socket-name", &wl_name, "--ipc-socket"])
            .arg(&sock)
            .env("PATH", path)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_CACHE_HOME", dir.path().join("cache"))
            .env("XDG_DATA_HOME", dir.path().join("data"))
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .env("DBUS_SYSTEM_BUS_ADDRESS", &address)
            .env("SLINT_BACKEND", "winit-software")
            .env("NEONTV_LOG", "warn")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut c = Client::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(10))).unwrap();
    wait_until("compositor provider", || c.call("grid.state", Value::Null).ok());
    c.call("channel.open", json!({"channel": "settings"})).unwrap();
    wait_until("options connected", || {
        let s = c.call("settings.state", Value::Null).ok()?;
        (s["connected"] == true).then_some(())
    });

    // The NeonRemote item: its rows (no calibration numbers) and the panel.
    let s = c.call("settings.open", json!({"item": "remote"})).unwrap();
    let rows = s["rows"].as_array().unwrap();
    assert!(rows.iter().any(|r| r["path"] == "remote.pointer"));
    assert!(rows.iter().all(|r| !r["path"].as_str().unwrap().starts_with("remote.calibration")));
    wait_until("adapter seen", || {
        let s = c.call("settings.state", Value::Null).ok()?;
        (s["bluetooth"]["adapter"] == ADAPTER).then_some(())
    });
    assert!(
        c.call("settings.remote", json!({"action": "pair", "address": "00:1F:32:AA:BB:CC"})).is_err(),
        "not found yet"
    );

    // Search: the adapter is powered and discovers; only the remote is listed.
    c.call("settings.remote", json!({"action": "search"})).unwrap();
    let s = wait_until("remote found", || {
        let s = c.call("settings.state", Value::Null).ok()?;
        (s["bluetooth"]["remotes"].as_array()?.len() == 1 && s["bluetooth"]["discovering"] == true).then_some(s)
    });
    let card = &s["remote_cards"][0];
    assert_eq!(card["title"], "NeonRemote Plus");
    assert_eq!(card["address"], "00:1F:32:AA:BB:CC");
    assert!(card["status"].as_str().unwrap().starts_with("Found"), "{card}");
    {
        let l = log.lock().unwrap();
        assert!(l.calls.contains(&"Powered true".to_owned()), "{:?}", l.calls);
        assert!(l.calls.contains(&"StartDiscovery".to_owned()));
    }

    // Pair: paired, trusted (so it reconnects), connected.
    c.call("settings.remote", json!({"action": "pair", "address": "00:1f:32:aa:bb:cc"})).unwrap();
    let s = wait_until("paired", || {
        let s = c.call("settings.state", Value::Null).ok()?;
        let r = s["bluetooth"]["remotes"][0].clone();
        (r["paired"] == true && r["trusted"] == true && r["connected"] == true && s["bluetooth"]["busy"].is_null())
            .then_some(s)
    });
    assert!(s["status"].as_str().unwrap().contains("paired"), "{}", s["status"]);
    {
        let l = log.lock().unwrap();
        let order: Vec<&String> = l.calls.iter().filter(|c| c.ends_with("00:1F:32:AA:BB:CC")).collect();
        assert_eq!(order, ["Pair 00:1F:32:AA:BB:CC", "Trusted true 00:1F:32:AA:BB:CC", "Connect 00:1F:32:AA:BB:CC"]);
    }
    assert_eq!(s["remote_cards"][0]["status"], "Connected");

    // Stop searching.
    c.call("settings.remote", json!({"action": "stop"})).unwrap();
    wait_until("stopped", || {
        let s = c.call("settings.state", Value::Null).ok()?;
        (s["bluetooth"]["discovering"] == false).then_some(())
    });

    // Calibrate: the compositor shows its first target.
    c.call("settings.remote", json!({"action": "calibrate"})).unwrap();
    wait_until("calibrating", || {
        let r = c.call("remote.state", Value::Null).ok()?;
        (r["calibrating"] == "top_left").then_some(())
    });
    c.call("remote.calibrate", json!({"corner": "cancel"})).unwrap();

    // Forget: gone from the adapter and the list.
    c.call("settings.remote", json!({"action": "forget", "address": "00:1F:32:AA:BB:CC"})).unwrap();
    wait_until("forgotten", || {
        let s = c.call("settings.state", Value::Null).ok()?;
        s["bluetooth"]["remotes"].as_array()?.is_empty().then_some(())
    });
    assert!(log.lock().unwrap().calls.iter().any(|c| c == &format!("RemoveDevice {REMOTE}")));
    assert!(c.call("settings.remote", json!({"action": "dance"})).is_err());
    drop(bluez);
    drop(daemon);
}
