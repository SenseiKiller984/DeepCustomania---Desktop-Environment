//! Pairing NeonRemotes through BlueZ on the system bus.
//!
//! Remotes show up while discovering once their SYNC button (or 1 and 2) is
//! pressed. Pairing is `Pair` (BlueZ supplies the PIN these remotes expect),
//! then `Trusted` so they reconnect on their own, then `Connect`; the
//! kernel's driver then creates the input devices the compositor reads.
//! Forgetting removes the device from the adapter.
//!
//! [`Worker`] runs the calls on a thread (pairing can take seconds) and
//! hands results back to the UI.

use serde::Serialize;
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use zbus::blocking::Connection;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";

/// Whether a Bluetooth device name is one of the remotes NeonRemote drives
/// (as the remotes announce themselves; never shown to the user).
pub fn is_remote(name: &str) -> bool {
    name.starts_with("Nintendo RVL-CNT-01")
}

/// A remote BlueZ knows about.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Found {
    pub path: String,
    pub address: String,
    pub paired: bool,
    pub trusted: bool,
    pub connected: bool,
    /// The newer model (with the gyro built in).
    pub plus: bool,
}

/// What BlueZ currently shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Snapshot {
    pub adapter: Option<String>,
    pub powered: bool,
    pub discovering: bool,
    pub remotes: Vec<Found>,
}

type Props = HashMap<String, OwnedValue>;
type Objects = HashMap<OwnedObjectPath, HashMap<String, Props>>;

fn prop_bool(p: &Props, k: &str) -> bool {
    p.get(k).and_then(|v| bool::try_from(&**v).ok()).unwrap_or(false)
}

fn prop_str(p: &Props, k: &str) -> String {
    p.get(k).and_then(|v| <&str>::try_from(&**v).ok()).unwrap_or_default().to_owned()
}

/// Turn `GetManagedObjects` into a [`Snapshot`].
fn snapshot(objects: &Objects) -> Snapshot {
    let mut snap = Snapshot::default();
    let mut paths: Vec<&OwnedObjectPath> = objects.keys().collect();
    paths.sort_by_key(|p| p.as_str());
    for path in paths {
        let ifaces = &objects[path];
        if let Some(a) = ifaces.get(ADAPTER)
            && snap.adapter.is_none()
        {
            snap.adapter = Some(path.as_str().to_owned());
            snap.powered = prop_bool(a, "Powered");
            snap.discovering = prop_bool(a, "Discovering");
        }
        if let Some(d) = ifaces.get(DEVICE) {
            let name = Some(prop_str(d, "Name")).filter(|n| !n.is_empty()).unwrap_or_else(|| prop_str(d, "Alias"));
            if is_remote(&name) {
                snap.remotes.push(Found {
                    path: path.as_str().to_owned(),
                    address: prop_str(d, "Address"),
                    paired: prop_bool(d, "Paired"),
                    trusted: prop_bool(d, "Trusted"),
                    connected: prop_bool(d, "Connected"),
                    plus: name.ends_with("-TR"),
                });
            }
        }
    }
    snap
}

/// A connection to BlueZ.
#[derive(Debug)]
pub struct Bluez {
    conn: Connection,
}

impl Bluez {
    /// The system bus (`DBUS_SYSTEM_BUS_ADDRESS` overrides where it is).
    pub fn system() -> zbus::Result<Self> {
        Ok(Self { conn: Connection::system()? })
    }

    pub fn snapshot(&self) -> zbus::Result<Snapshot> {
        let reply = self.conn.call_method(
            Some(BLUEZ),
            "/",
            Some("org.freedesktop.DBus.ObjectManager"),
            "GetManagedObjects",
            &(),
        )?;
        let objects: Objects = reply.body().deserialize()?;
        Ok(snapshot(&objects))
    }

    fn adapter(&self) -> zbus::Result<String> {
        self.snapshot()?.adapter.ok_or_else(|| zbus::Error::Failure("no Bluetooth adapter".into()))
    }

    /// Start or stop looking for remotes. Turns the adapter on if needed.
    pub fn discover(&self, on: bool) -> zbus::Result<()> {
        let adapter = self.adapter()?;
        if on {
            self.set(&adapter, ADAPTER, "Powered", true)?;
            // Remotes are classic Bluetooth devices.
            let filter: HashMap<&str, Value<'_>> = HashMap::from([("Transport", Value::from("bredr"))]);
            let _ =
                self.conn.call_method(Some(BLUEZ), adapter.as_str(), Some(ADAPTER), "SetDiscoveryFilter", &(filter,));
            match self.conn.call_method(Some(BLUEZ), adapter.as_str(), Some(ADAPTER), "StartDiscovery", &()) {
                Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == "org.bluez.Error.InProgress" => Ok(()),
                r => r.map(|_| ()),
            }
        } else {
            match self.conn.call_method(Some(BLUEZ), adapter.as_str(), Some(ADAPTER), "StopDiscovery", &()) {
                Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == "org.bluez.Error.Failed" => Ok(()),
                r => r.map(|_| ()),
            }
        }
    }

    fn set(&self, path: &str, iface: &str, prop: &str, value: bool) -> zbus::Result<()> {
        self.conn
            .call_method(
                Some(BLUEZ),
                path,
                Some("org.freedesktop.DBus.Properties"),
                "Set",
                &(iface, prop, Value::from(value)),
            )
            .map(|_| ())
    }

    /// Pair, trust and connect a remote.
    pub fn pair(&self, path: &str) -> zbus::Result<()> {
        match self.conn.call_method(Some(BLUEZ), path, Some(DEVICE), "Pair", &()) {
            Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == "org.bluez.Error.AlreadyExists" => {}
            r => {
                r?;
            }
        }
        self.set(path, DEVICE, "Trusted", true)?;
        self.conn.call_method(Some(BLUEZ), path, Some(DEVICE), "Connect", &()).map(|_| ())
    }

    /// Remove a remote from the adapter.
    pub fn forget(&self, path: &str) -> zbus::Result<()> {
        let adapter = self.adapter()?;
        let dev = ObjectPath::try_from(path)?;
        self.conn.call_method(Some(BLUEZ), adapter.as_str(), Some(ADAPTER), "RemoveDevice", &(dev,)).map(|_| ())
    }
}

/// What the worker is asked to do.
#[derive(Debug)]
pub enum Command {
    /// Keep the snapshot fresh (every couple of seconds) while true.
    Watch(bool),
    Search(bool),
    Pair(String),
    Forget(String),
}

/// What the worker reports.
#[derive(Debug)]
pub struct Report {
    pub snapshot: Result<Snapshot, String>,
    /// The command just finished and how it went.
    pub done: Option<(String, Result<(), String>)>,
}

/// Discovery stops on its own after this long.
const SEARCH_FOR: Duration = Duration::from_secs(40);

/// BlueZ calls on a thread of their own.
#[derive(Debug)]
pub struct Worker {
    tx: mpsc::Sender<Command>,
}

impl Worker {
    pub fn spawn(report: impl Fn(Report) + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel::<Command>();
        std::thread::Builder::new()
            .name("bluez".into())
            .spawn(move || {
                let mut bz: Option<Bluez> = None;
                let mut watching = false;
                let mut searching_since: Option<Instant> = None;
                loop {
                    let cmd = match rx.recv_timeout(Duration::from_secs(2)) {
                        Ok(c) => Some(c),
                        Err(mpsc::RecvTimeoutError::Timeout) => None,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    if cmd.is_none() && !watching && searching_since.is_none() {
                        continue;
                    }
                    if bz.is_none() {
                        match Bluez::system() {
                            Ok(b) => bz = Some(b),
                            Err(e) => {
                                tracing::info!("no system bus for BlueZ: {e}");
                                let done = match cmd {
                                    Some(Command::Search(_)) => Some("search"),
                                    Some(Command::Pair(_)) => Some("pair"),
                                    Some(Command::Forget(_)) => Some("forget"),
                                    _ => None,
                                };
                                report(Report {
                                    snapshot: Err("Bluetooth is not available (is BlueZ running?)".into()),
                                    done: done.map(|w| (w.to_owned(), Err("Bluetooth is not available".into()))),
                                });
                                continue;
                            }
                        }
                    }
                    let b = bz.as_ref().expect("connected");
                    let done = match cmd {
                        None => None,
                        Some(Command::Watch(on)) => {
                            watching = on;
                            None
                        }
                        Some(Command::Search(on)) => {
                            searching_since = on.then(Instant::now);
                            Some(("search".to_owned(), b.discover(on)))
                        }
                        Some(Command::Pair(p)) => Some(("pair".to_owned(), b.pair(&p))),
                        Some(Command::Forget(p)) => Some(("forget".to_owned(), b.forget(&p))),
                    };
                    if searching_since.is_some_and(|t| t.elapsed() >= SEARCH_FOR) {
                        searching_since = None;
                        let _ = b.discover(false);
                    }
                    let snapshot = b.snapshot().map_err(|e| {
                        tracing::info!("BlueZ: {e}");
                        "Bluetooth is not available (is BlueZ running?)".to_owned()
                    });
                    if snapshot.is_err() {
                        // BlueZ may have restarted: reconnect next time.
                        bz = None;
                    }
                    report(Report { snapshot, done: done.map(|(w, r)| (w, r.map_err(|e| e.to_string()))) });
                }
            })
            .expect("bluez thread");
        Self { tx }
    }

    pub fn send(&self, c: Command) {
        let _ = self.tx.send(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v<'a>(x: impl Into<Value<'a>>) -> OwnedValue {
        OwnedValue::try_from(x.into()).unwrap()
    }

    #[test]
    fn snapshots() {
        let mut objects: Objects = HashMap::new();
        objects.insert(
            OwnedObjectPath::try_from("/org/bluez/hci0").unwrap(),
            HashMap::from([(
                ADAPTER.to_owned(),
                HashMap::from([("Powered".into(), v(true)), ("Discovering".into(), v(true))]),
            )]),
        );
        let dev = |name: &str, addr: &str, paired: bool| {
            HashMap::from([(
                DEVICE.to_owned(),
                HashMap::from([
                    ("Name".to_owned(), v(name)),
                    ("Address".to_owned(), v(addr)),
                    ("Paired".to_owned(), v(paired)),
                    ("Connected".to_owned(), v(paired)),
                ]),
            )])
        };
        objects.insert(
            OwnedObjectPath::try_from("/org/bluez/hci0/dev_A").unwrap(),
            dev("Nintendo RVL-CNT-01-TR", "00:1F:32:00:00:0A", true),
        );
        objects.insert(OwnedObjectPath::try_from("/org/bluez/hci0/dev_B").unwrap(), dev("Headphones", "11:22", false));
        objects.insert(
            OwnedObjectPath::try_from("/org/bluez/hci0/dev_C").unwrap(),
            dev("Nintendo RVL-CNT-01", "00:1F:32:00:00:0C", false),
        );
        let s = snapshot(&objects);
        assert_eq!(s.adapter.as_deref(), Some("/org/bluez/hci0"));
        assert!(s.powered && s.discovering);
        assert_eq!(s.remotes.len(), 2, "only remotes");
        assert!(s.remotes[0].paired && s.remotes[0].connected && s.remotes[0].plus);
        assert!(!s.remotes[1].paired && !s.remotes[1].plus);
        assert_eq!(s.remotes[1].address, "00:1F:32:00:00:0C");
    }
}
