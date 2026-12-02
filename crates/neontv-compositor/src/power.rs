//! NeonPower: the battery (sysfs, every 10 s), power profiles
//! (power-profiles-daemon on the system bus), the lid, and what happens when
//! the battery runs low.
//!
//! * Battery: percentage, charging or not, time left, mains power; shown at
//!   the top right of the grid (`power.show_battery`). Falling below
//!   `power.low_percent` posts a notice to NeonBoard and shows it on
//!   screen; below `power.critical_percent` runs `power.critical_action`.
//! * Profiles: performance, balanced, power saver; `power.profile_on_ac` /
//!   `power.profile_on_battery` switch when the plug changes.
//! * Lid: closing it runs `power.lid_close` (`_on_ac`, `_docked` when
//!   another screen is connected). On a real session NeonTV holds logind's
//!   `handle-lid-switch` inhibitor so it decides; `system` leaves it to
//!   logind.
//!
//! Suspend, hibernate and power-off go through `systemctl`
//! (`NEONTV_SYSTEMCTL` replaces it, as `NEONTV_SYSTEMD_INHIBIT` replaces
//! `systemd-inhibit` and `NEONTV_POWER_SUPPLY` the sysfs directory).

use crate::state::Neon;
use neontv_config::schema::PowerAction;
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::mpsc;
use std::time::Duration;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Battery {
    pub percent: u32,
    /// `Charging`, `Discharging`, `Full`, `Not charging`.
    pub status: String,
    /// Minutes until empty (discharging) or full (charging), when known.
    pub minutes: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Supply {
    pub battery: Option<Battery>,
    /// Plugged in (`None`: no mains supply reported).
    pub ac: Option<bool>,
}

fn read(dir: &Path, f: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(f)).ok().map(|s| s.trim().to_owned())
}

fn num(dir: &Path, f: &str) -> Option<f64> {
    read(dir, f)?.parse().ok()
}

/// The computer's battery and mains supply under `root`.
pub fn read_supply(root: &Path) -> Supply {
    let mut dirs: Vec<PathBuf> =
        std::fs::read_dir(root).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    dirs.sort();
    let mut s = Supply::default();
    for d in dirs {
        match read(&d, "type").as_deref() {
            Some("Mains") => {
                let online = read(&d, "online").is_some_and(|v| v == "1");
                s.ac = Some(s.ac.unwrap_or(false) || online);
            }
            Some("Battery") if s.battery.is_none() => {
                if read(&d, "scope").is_some_and(|v| v == "Device") || read(&d, "present").is_some_and(|p| p == "0") {
                    continue;
                }
                let Some(percent) = num(&d, "capacity") else { continue };
                let status = read(&d, "status").unwrap_or_default();
                // energy (µWh) and power (µW), or charge (µAh) and current (µA).
                let pair = |now: &str, full: &str, rate: &str| Some((num(&d, now)?, num(&d, full)?, num(&d, rate)?));
                let minutes = pair("energy_now", "energy_full", "power_now")
                    .or_else(|| pair("charge_now", "charge_full", "current_now"))
                    .filter(|(_, _, rate)| *rate > 0.0)
                    .and_then(|(now, full, rate)| {
                        let hours = match status.as_str() {
                            "Discharging" => now / rate,
                            "Charging" => (full - now).max(0.0) / rate,
                            _ => return None,
                        };
                        Some((hours * 60.0).round() as u32)
                    });
                s.battery = Some(Battery { percent: percent as u32, status, minutes });
            }
            _ => {}
        }
    }
    s
}

/// The power-profile daemon's answer.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Profiles {
    pub active: String,
    pub available: Vec<String>,
}

#[derive(Debug)]
enum Cmd {
    Read,
    Set(String),
}

/// Reports from the profile worker.
#[derive(Debug)]
pub enum Report {
    Profiles(Result<Profiles, String>),
}

const BUSES: &[(&str, &str)] = &[
    ("org.freedesktop.UPower.PowerProfiles", "/org/freedesktop/UPower/PowerProfiles"),
    ("net.hadess.PowerProfiles", "/net/hadess/PowerProfiles"),
];

fn profiles_call(conn: &zbus::blocking::Connection, set: Option<&str>) -> Result<Profiles, String> {
    use zbus::zvariant::{OwnedValue, Value as ZValue};
    let mut last = String::from("power-profiles-daemon is not running");
    for (name, path) in BUSES {
        let get = |prop: &str| {
            conn.call_method(Some(*name), *path, Some("org.freedesktop.DBus.Properties"), "Get", &(*name, prop))
                .and_then(|r| r.body().deserialize::<OwnedValue>())
        };
        if let Some(p) = set
            && let Err(e) = conn.call_method(
                Some(*name),
                *path,
                Some("org.freedesktop.DBus.Properties"),
                "Set",
                &(*name, "ActiveProfile", ZValue::from(p)),
            )
        {
            last = e.to_string();
            continue;
        }
        let active = match get("ActiveProfile") {
            Ok(v) => <&str>::try_from(&*v).map(str::to_owned).unwrap_or_default(),
            Err(e) => {
                last = e.to_string();
                continue;
            }
        };
        let available = get("Profiles")
            .ok()
            .and_then(|v| Vec::<std::collections::HashMap<String, OwnedValue>>::try_from(v).ok())
            .unwrap_or_default()
            .iter()
            .filter_map(|p| p.get("Profile").and_then(|v| <&str>::try_from(&**v).ok()).map(str::to_owned))
            .collect();
        return Ok(Profiles { active, available });
    }
    Err(last)
}

/// Talks to power-profiles-daemon on a thread of its own.
#[derive(Debug)]
pub struct Worker {
    tx: mpsc::Sender<Cmd>,
}

impl Worker {
    pub fn spawn(report: smithay::reexports::calloop::channel::Sender<Report>) -> Self {
        let (tx, rx) = mpsc::channel::<Cmd>();
        let _ = std::thread::Builder::new().name("power-profiles".into()).spawn(move || {
            let mut conn: Option<zbus::blocking::Connection> = None;
            while let Ok(cmd) = rx.recv() {
                if conn.is_none() {
                    match zbus::blocking::Connection::system() {
                        Ok(c) => conn = Some(c),
                        Err(e) => {
                            let _ = report.send(Report::Profiles(Err(format!("no system bus: {e}"))));
                            continue;
                        }
                    }
                }
                let c = conn.as_ref().expect("connected");
                let r = match cmd {
                    Cmd::Read => profiles_call(c, None),
                    Cmd::Set(p) => profiles_call(c, Some(&p)),
                };
                if r.is_err() {
                    conn = None;
                }
                let _ = report.send(Report::Profiles(r));
            }
        });
        Self { tx }
    }
}

#[derive(Debug)]
pub struct Power {
    pub supply: Supply,
    pub profiles: Result<Profiles, String>,
    pub lid_closed: bool,
    worker: Option<Worker>,
    /// `systemd-inhibit` holding logind's lid switch for NeonTV.
    inhibitor: Option<Child>,
    /// Low and critical warnings already given (reset when charging).
    warned_low: bool,
    acted_critical: bool,
}

impl Default for Power {
    fn default() -> Self {
        Self {
            supply: Supply::default(),
            profiles: Err("not asked yet".into()),
            lid_closed: false,
            worker: None,
            inhibitor: None,
            warned_low: false,
            acted_critical: false,
        }
    }
}

impl Drop for Power {
    fn drop(&mut self) {
        if let Some(mut c) = self.inhibitor.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn root() -> PathBuf {
    std::env::var_os("NEONTV_POWER_SUPPLY").map_or_else(|| "/sys/class/power_supply".into(), Into::into)
}

/// The configuration name of an action.
pub fn action_name(a: PowerAction) -> &'static str {
    match a {
        PowerAction::System => "system",
        PowerAction::Nothing => "nothing",
        PowerAction::Blank => "blank",
        PowerAction::Lock => "lock",
        PowerAction::Suspend => "suspend",
        PowerAction::Hibernate => "hibernate",
        PowerAction::Poweroff => "poweroff",
    }
}

impl Neon {
    /// Re-read the battery; act on low, critical and plug changes.
    pub fn tick_power(&mut self) {
        let new = read_supply(&root());
        let old = std::mem::replace(&mut self.power.supply, new.clone());
        if new == old {
            return;
        }
        let cfg = self.cfg.power.clone();
        // Plugged in or out: the matching profile.
        if new.ac.is_some() && new.ac != old.ac && old.ac.is_some() {
            let want = if new.ac == Some(true) { &cfg.profile_on_ac } else { &cfg.profile_on_battery };
            if !want.is_empty() {
                let _ = self.set_power_profile(want);
            }
        }
        if let Some(b) = &new.battery {
            let discharging = b.status == "Discharging";
            if !discharging {
                self.power.warned_low = false;
                self.power.acted_critical = false;
            }
            if discharging && b.percent <= cfg.critical_percent && !self.power.acted_critical {
                self.power.acted_critical = true;
                let text = format!("Battery at {}%: {}", b.percent, action_name(cfg.critical_action));
                self.power_notice("Battery critical", &text);
                self.power_action(cfg.critical_action);
            } else if discharging && b.percent <= cfg.low_percent && !self.power.warned_low {
                self.power.warned_low = true;
                self.power_notice("Battery low", &format!("Battery at {}%: plug in soon", b.percent));
            }
        }
        self.ipc.emit("power.changed", self.power_json());
        self.dirty = true;
    }

    fn power_notice(&mut self, title: &str, text: &str) {
        if self.ipc.connected() {
            self.ipc.call(
                "board.notify",
                json!({"title": title, "text": text, "app": "power", "icon": "battery-low"}),
                crate::ipc::Pending::Quiet,
            );
        }
        self.osd = Some((crate::osd::Osd::Text(format!("⚠  {text}")), self.now()));
    }

    /// Start the profile worker (once) and ask for the profiles.
    pub fn power_refresh_profiles(&mut self, handle: &smithay::reexports::calloop::LoopHandle<'static, Neon>) {
        if self.power.worker.is_none() {
            let (tx, rx) = smithay::reexports::calloop::channel::channel();
            if handle
                .insert_source(rx, |e, _, neon: &mut Neon| {
                    if let smithay::reexports::calloop::channel::Event::Msg(Report::Profiles(r)) = e {
                        if let Err(err) = &r {
                            tracing::debug!("power profiles: {err}");
                        }
                        let changed = r.as_ref().ok() != neon.power.profiles.as_ref().ok();
                        neon.power.profiles = r;
                        if changed {
                            neon.ipc.emit("power.changed", neon.power_json());
                        }
                    }
                })
                .is_ok()
            {
                self.power.worker = Some(Worker::spawn(tx));
            }
        }
        if let Some(w) = &self.power.worker {
            let _ = w.tx.send(Cmd::Read);
        }
    }

    pub fn set_power_profile(&mut self, profile: &str) -> Result<(), String> {
        if let Ok(p) = &self.power.profiles
            && !p.available.is_empty()
            && !p.available.iter().any(|a| a == profile)
        {
            return Err(format!("no profile {profile:?} (there are {})", p.available.join(", ")));
        }
        let w = self.power.worker.as_ref().ok_or("power profiles are not available")?;
        w.tx.send(Cmd::Set(profile.to_owned())).map_err(|e| e.to_string())
    }

    /// Hold logind's lid switch while any lid setting is NeonTV's to act on
    /// (real sessions only).
    pub fn update_lid_inhibitor(&mut self) {
        let p = &self.cfg.power;
        let want = matches!(self.backend, crate::backend::Backend::Udev(_))
            && [p.lid_close, p.lid_close_on_ac, p.lid_close_docked].iter().any(|a| *a != PowerAction::System);
        let have = self.power.inhibitor.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)));
        if want && !have {
            let bin = std::env::var("NEONTV_SYSTEMD_INHIBIT").unwrap_or_else(|_| "systemd-inhibit".into());
            match std::process::Command::new(bin)
                .args([
                    "--what=handle-lid-switch",
                    "--who=NeonTV",
                    "--why=NeonTV handles the lid (power.lid_close)",
                    "--mode=block",
                    "sleep",
                    "infinity",
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .spawn()
            {
                Ok(c) => self.power.inhibitor = Some(c),
                Err(e) => tracing::info!("cannot hold the lid switch ({e}); logind handles the lid"),
            }
        } else if !want && let Some(mut c) = self.power.inhibitor.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// The lid opened or closed.
    pub fn lid_changed(&mut self, closed: bool) {
        if closed == self.power.lid_closed {
            return;
        }
        self.power.lid_closed = closed;
        if !closed {
            self.activity();
            self.ipc.emit("power.lid", json!({"closed": false}));
            return;
        }
        let p = &self.cfg.power;
        let docked = self.screens.len() > 1;
        let action = if docked {
            p.lid_close_docked
        } else if self.power.supply.ac == Some(true) {
            p.lid_close_on_ac
        } else {
            p.lid_close
        };
        tracing::info!("lid closed: {}", action_name(action));
        self.ipc.emit("power.lid", json!({"closed": true, "action": action_name(action), "docked": docked}));
        self.power_action(action);
    }

    /// Carry out a power action.
    pub fn power_action(&mut self, action: PowerAction) {
        let systemctl = |verb: &str| {
            let bin = std::env::var("NEONTV_SYSTEMCTL").unwrap_or_else(|_| "systemctl".into());
            if let Err(e) = std::process::Command::new(bin).arg(verb).spawn() {
                tracing::warn!("cannot {verb}: {e}");
            }
        };
        match action {
            PowerAction::System | PowerAction::Nothing => {}
            PowerAction::Blank => {
                self.protocols.idle.blanked = true;
                self.dirty = true;
                self.ipc.emit("session.idle", json!({"dimmed": self.protocols.idle.dimmed, "blanked": true}));
            }
            PowerAction::Lock => {
                let argv = self.cfg.power.lock_command.clone();
                if !argv.is_empty()
                    && let Err(e) = self.spawn(&argv)
                {
                    tracing::warn!("cannot lock with {argv:?}: {e}");
                }
            }
            PowerAction::Suspend => systemctl("suspend"),
            PowerAction::Hibernate => systemctl("hibernate"),
            PowerAction::Poweroff => systemctl("poweroff"),
        }
        self.ipc.emit("power.action", json!({"action": action_name(action)}));
    }

    pub fn power_json(&self) -> Value {
        json!({
            "battery": self.power.supply.battery,
            "ac": self.power.supply.ac,
            "profiles": self.power.profiles.as_ref().ok(),
            "profiles_error": self.power.profiles.as_ref().err(),
            "lid_closed": self.power.lid_closed,
            "lid_inhibited": self.power.inhibitor.is_some(),
        })
    }
}

/// Watch the battery every 10 s (`NEONTV_POWER_INTERVAL_MS` for tests).
pub fn start(handle: &smithay::reexports::calloop::LoopHandle<'static, Neon>) -> anyhow::Result<()> {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    let every = std::env::var("NEONTV_POWER_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(Duration::from_secs(10), Duration::from_millis);
    let h = handle.clone();
    let mut ticks = 0u32;
    handle
        .insert_source(Timer::immediate(), move |_, _, neon| {
            neon.tick_power();
            if ticks == 0 {
                neon.power_refresh_profiles(&h);
                neon.update_lid_inhibitor();
            }
            // Profiles change from elsewhere too (powerprofilesctl, a desktop
            // applet): ask again now and then.
            ticks = (ticks + 1) % 6;
            TimeoutAction::ToDuration(every)
        })
        .map_err(|e| anyhow::anyhow!("power timer: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supplies() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_supply(dir.path()), Supply::default());
        let w = |sub: &str, f: &str, v: &str| {
            std::fs::create_dir_all(dir.path().join(sub)).unwrap();
            std::fs::write(dir.path().join(sub).join(f), format!("{v}\n")).unwrap();
        };
        w("AC", "type", "Mains");
        w("AC", "online", "0");
        w("BAT0", "type", "Battery");
        w("BAT0", "capacity", "42");
        w("BAT0", "status", "Discharging");
        w("BAT0", "energy_now", "21000000");
        w("BAT0", "energy_full", "50000000");
        w("BAT0", "power_now", "10500000");
        w("hid-pad", "type", "Battery");
        w("hid-pad", "scope", "Device");
        w("hid-pad", "capacity", "5");
        let s = read_supply(dir.path());
        assert_eq!(s.ac, Some(false));
        assert_eq!(s.battery, Some(Battery { percent: 42, status: "Discharging".into(), minutes: Some(120) }));
        w("AC", "online", "1");
        w("BAT0", "status", "Charging");
        let s = read_supply(dir.path());
        assert_eq!(s.ac, Some(true));
        // (50 − 21) / 10.5 h ≈ 166 min.
        assert_eq!(s.battery.unwrap().minutes, Some(166));
    }
}
