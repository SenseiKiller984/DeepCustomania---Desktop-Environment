//! NeonBoot: the start-up sequence.
//!
//! When the session starts the compositor shows the logo (with the sound
//! service's start-up sound; `shell.startup_animation`), then a screen that
//! checks, live, that every part of the desktop came up: neontvd and the
//! configuration, the screens, the controls, the sound service, the
//! start-up programs, free storage and the battery. It ends with a verdict
//! ("Everything started perfectly", or what went wrong), the notice
//! (`boot.notice_*`) and "Press A to continue" (`shell.press_to_start`;
//! off, it goes on by itself when everything passed). A press during the
//! logo skips it. The report stays available (`boot.state`) and is posted
//! as `boot.checked` / `boot.done` events.

use crate::state::Neon;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Ok,
    Warn,
    Fail,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Check {
    pub id: &'static str,
    pub label: &'static str,
    pub status: Status,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    #[default]
    Logo,
    Checks,
    Leaving,
}

/// How long the logo shows.
pub const LOGO_MS: f64 = 2600.0;
/// The fade from the boot screen to the grid.
pub const LEAVE_MS: f64 = 450.0;
/// How long the verdict shows before going on by itself.
pub const AUTO_MS: f64 = 1600.0;
/// Input devices appear shortly after start.
const DEVICES_MS: f64 = 1500.0;

/// The verdict over a set of checks: whether all passed, and a sentence.
pub fn verdict(checks: &[Check]) -> (bool, String) {
    if checks.iter().any(|c| c.status == Status::Pending) {
        return (false, "Checking…".into());
    }
    let fails = checks.iter().filter(|c| c.status == Status::Fail).count();
    let warns = checks.iter().filter(|c| c.status == Status::Warn).count();
    let s = |n: usize| if n == 1 { "" } else { "s" };
    match (fails, warns) {
        (0, 0) => (true, "Everything started perfectly.".into()),
        (0, w) => (false, format!("Started with {w} warning{}.", s(w))),
        (f, 0) => (false, format!("{f} problem{} found.", s(f))),
        (f, w) => (false, format!("{f} problem{} and {w} warning{} found.", s(f), s(w))),
    }
}

/// Free space on the file system holding `path` (bytes).
pub fn free_bytes(path: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a valid C string and a zeroed statvfs to fill.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

/// A battery: charge (percent) and whether it is discharging.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Battery {
    pub percent: u32,
    pub status: String,
}

/// The first battery under `root` (normally `/sys/class/power_supply`).
pub fn battery(root: &Path) -> Option<Battery> {
    let mut dirs: Vec<_> = std::fs::read_dir(root).ok()?.flatten().map(|e| e.path()).collect();
    dirs.sort();
    dirs.into_iter().find_map(|d| {
        let read = |f: &str| std::fs::read_to_string(d.join(f)).ok().map(|s| s.trim().to_owned());
        if read("type")? != "Battery" || read("present").is_some_and(|p| p == "0") {
            return None;
        }
        // Remotes' and mice's batteries are not the computer's.
        if read("scope").is_some_and(|s| s == "Device") {
            return None;
        }
        Some(Battery { percent: read("capacity")?.parse().ok()?, status: read("status").unwrap_or_default() })
    })
}

/// Input device kinds seen (by device id).
#[derive(Clone, Copy, Debug, Default)]
pub struct Caps {
    pub keyboard: bool,
    pub pointer: bool,
    pub touch: bool,
    pub tablet: bool,
}

#[derive(Debug, Default)]
pub struct Boot {
    pub active: bool,
    pub stage: Stage,
    /// When the sequence (and the current stage) started.
    pub since: f64,
    pub stage_since: f64,
    pub checks: Vec<Check>,
    /// When every check had an answer (first time).
    pub resolved_at: Option<f64>,
    /// The configuration came from neontvd.
    pub config_loaded: bool,
    /// The sound service's answer to `sound.state`, and when it was asked.
    pub sound: Option<String>,
    sound_asked: Option<f64>,
    pub devices: HashMap<String, Caps>,
    /// The report of the last finished sequence.
    pub last: Option<Value>,
}

impl Neon {
    /// Start (or restart) NeonBoot.
    pub fn boot_start(&mut self) {
        let now = self.now();
        let logo = self.cfg.shell.startup_animation;
        self.boot.active = true;
        self.boot.stage = if logo { Stage::Logo } else { Stage::Checks };
        self.boot.since = now;
        self.boot.stage_since = now;
        self.boot.resolved_at = None;
        self.boot.sound = None;
        self.boot.sound_asked = None;
        self.boot_evaluate();
        self.ipc.emit("boot.started", json!({"logo": logo}));
        self.dirty = true;
    }

    /// A device was plugged in or out (for the controls check).
    pub fn boot_device<D: smithay::backend::input::Device>(&mut self, dev: &D, added: bool) {
        use smithay::backend::input::DeviceCapability as C;
        if added {
            let caps = Caps {
                keyboard: dev.has_capability(C::Keyboard),
                pointer: dev.has_capability(C::Pointer),
                touch: dev.has_capability(C::Touch),
                tablet: dev.has_capability(C::TabletTool),
            };
            self.boot.devices.insert(dev.id(), caps);
        } else {
            self.boot.devices.remove(&dev.id());
        }
    }

    pub fn boot_sound_answer(&mut self, r: Result<Value, String>) {
        if let Ok(v) = r {
            let out = v["output"].as_str().filter(|s| !s.is_empty()).unwrap_or("running").to_owned();
            self.boot.sound = Some(out);
        }
    }

    /// Work out every check now.
    pub fn boot_evaluate(&mut self) {
        let now = self.now();
        let t = now - self.boot.since;
        let late = t > f64::from(self.cfg.boot.check_timeout_s) * 1000.0;
        let wait = |late: bool, problem: Status, msg: &str| {
            if late { (problem, msg.to_owned()) } else { (Status::Pending, "checking…".to_owned()) }
        };
        let has_ipc = self.ipc.socket_path().is_some();
        let connected = self.ipc.connected();
        let mut checks = Vec::new();
        let mut add = |id, label, (status, detail): (Status, String)| checks.push(Check { id, label, status, detail });

        // neontvd.
        add(
            "service",
            "NeonTV service",
            if !has_ipc {
                (Status::Warn, "started without it: changes are not saved".into())
            } else if connected {
                (Status::Ok, "connected".into())
            } else {
                wait(late, Status::Fail, "not running: Options, the Store and saving changes won't work")
            },
        );
        // Configuration.
        add(
            "config",
            "Configuration",
            if !has_ipc {
                (Status::Ok, "read from the files".into())
            } else if self.boot.config_loaded {
                (Status::Ok, format!("{} mode · {} theme", self.cfg.general.mode, self.cfg.theme.pack))
            } else {
                wait(late, Status::Warn, "using the files: neontvd did not send it")
            },
        );
        // Screens.
        let backend = match self.backend.name() {
            "udev" => "direct",
            "winit" => "in a window",
            other => other,
        };
        add(
            "screens",
            "Screens",
            match self.screens.iter().find(|s| s.primary).or(self.screens.first()) {
                Some(p) => {
                    let n = self.screens.len();
                    let more = if n > 1 { format!(" + {} more", n - 1) } else { String::new() };
                    (Status::Ok, format!("{}×{}{more} · {backend}", p.rect.w.round(), p.rect.h.round()))
                }
                None => (Status::Fail, "no screen found".into()),
            },
        );
        // Controls.
        let headless = self.backend.name() == "headless";
        let caps = self.boot.devices.values().fold(Caps::default(), |a, c| Caps {
            keyboard: a.keyboard || c.keyboard,
            pointer: a.pointer || c.pointer,
            touch: a.touch || c.touch,
            tablet: a.tablet || c.tablet,
        });
        let pads = usize::from(self.gamepad_connected());
        let remotes = self.remotes.remotes.iter().filter(|r| !r.devices_empty()).count();
        let mut found = Vec::new();
        for (on, name) in
            [(caps.keyboard, "keyboard"), (caps.pointer, "pointer"), (caps.touch, "touch"), (caps.tablet, "tablet")]
        {
            if on {
                found.push(name.to_owned());
            }
        }
        if pads > 0 {
            found.push("gamepad".into());
        }
        if remotes > 0 {
            found.push(format!("{remotes} NeonRemote{}", if remotes == 1 { "" } else { "s" }));
        }
        add(
            "controls",
            "Controls",
            if headless {
                (Status::Ok, "virtual (headless)".into())
            } else if !found.is_empty() {
                (Status::Ok, found.join(" · "))
            } else if t < DEVICES_MS {
                (Status::Pending, "checking…".into())
            } else {
                (Status::Warn, "no keyboard, pointer or controller found".into())
            },
        );
        // Sound.
        let sound_on = self.cfg.audio.bgm.enabled || self.cfg.audio.sfx.enabled;
        if sound_on
            && self.boot.sound.is_none()
            && connected
            && self.boot.sound_asked.is_none_or(|at| now - at >= 1000.0)
        {
            self.boot.sound_asked = Some(now);
            self.ipc.call("sound.state", Value::Null, crate::ipc::Pending::BootSound);
        }
        add(
            "sound",
            "Sound",
            if !sound_on {
                (Status::Ok, "music and sounds are off".into())
            } else if let Some(out) = &self.boot.sound {
                (Status::Ok, out.clone())
            } else {
                wait(late, Status::Warn, "the sound service is not running: no music or sounds")
            },
        );
        // Start-up programs.
        add(
            "autostart",
            "Start-up programs",
            match self.autostart.health(Duration::from_millis(1500)) {
                Some((problems, _)) if !problems.is_empty() => (Status::Warn, problems.join("; ")),
                Some((_, running)) if running.is_empty() => (Status::Ok, "nothing to start".into()),
                Some((_, running)) => (Status::Ok, format!("{} running", running.join(", "))),
                None => wait(late, Status::Warn, "still starting"),
            },
        );
        // Storage.
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_else(|| "/".into());
        add(
            "storage",
            "Storage",
            match free_bytes(&home) {
                Some(b) => {
                    let gib = b as f64 / f64::from(1u32 << 30);
                    let text = format!("{gib:.1} GiB free");
                    if gib < self.cfg.boot.min_free_gib {
                        (Status::Warn, format!("only {text}: installs and saving may fail"))
                    } else {
                        (Status::Ok, text)
                    }
                }
                None => (Status::Warn, "cannot read the free space".into()),
            },
        );
        // Power.
        let root: std::path::PathBuf =
            std::env::var_os("NEONTV_POWER_SUPPLY").map_or_else(|| "/sys/class/power_supply".into(), Into::into);
        add(
            "power",
            "Power",
            match battery(&root) {
                None => (Status::Ok, "mains power".into()),
                Some(b) if b.status == "Discharging" && b.percent < self.cfg.boot.min_battery => {
                    (Status::Warn, format!("battery at {}%: plug in soon", b.percent))
                }
                Some(b) => (Status::Ok, format!("battery {}% · {}", b.percent, b.status.to_lowercase())),
            },
        );
        self.boot.checks = checks;
    }

    /// Advance the sequence (every 100 ms while it runs).
    pub fn tick_boot(&mut self) {
        if !self.boot.active {
            return;
        }
        let now = self.now();
        self.dirty = true;
        match self.boot.stage {
            Stage::Logo if now - self.boot.stage_since >= LOGO_MS => {
                self.boot.stage = Stage::Checks;
                self.boot.stage_since = now;
            }
            Stage::Leaving => {
                if now - self.boot.stage_since >= LEAVE_MS {
                    self.boot_finish();
                }
                return;
            }
            _ => {}
        }
        self.boot_evaluate();
        let (ok, summary) = verdict(&self.boot.checks);
        if self.boot.resolved_at.is_none() && !self.boot.checks.iter().any(|c| c.status == Status::Pending) {
            self.boot.resolved_at = Some(now);
            let report = self.boot_report();
            tracing::info!("NeonBoot: {summary}");
            for c in self.boot.checks.iter().filter(|c| matches!(c.status, Status::Warn | Status::Fail)) {
                tracing::warn!("NeonBoot {}: {}", c.label, c.detail);
            }
            self.ipc.emit("boot.checked", report);
        }
        // Everything passed and nobody needs to press anything.
        if ok
            && !self.cfg.shell.press_to_start
            && self.boot.stage == Stage::Checks
            && self.boot.resolved_at.is_some_and(|at| now - at >= AUTO_MS)
        {
            self.boot_leave();
        }
    }

    /// A press (key, click, controller button) while booting.
    pub fn boot_press(&mut self) {
        match self.boot.stage {
            Stage::Logo => {
                let now = self.now();
                self.boot.stage = Stage::Checks;
                self.boot.stage_since = now;
            }
            Stage::Checks if self.boot.resolved_at.is_some() => self.boot_leave(),
            _ => {}
        }
        self.dirty = true;
    }

    fn boot_leave(&mut self) {
        self.boot.stage = Stage::Leaving;
        self.boot.stage_since = self.now();
        self.dirty = true;
    }

    fn boot_finish(&mut self) {
        self.boot.active = false;
        let mut report = self.boot_report();
        report["duration_ms"] = json!((self.now() - self.boot.since).round());
        self.boot.last = Some(report.clone());
        self.ipc.emit("boot.done", report);
        self.dirty = true;
        self.maybe_ask_who();
    }

    /// `boot.continue {force}`: go on (force: even while checking).
    pub fn boot_continue(&mut self, force: bool) -> Result<Value, String> {
        if !self.boot.active {
            return Err("NeonBoot is not running".into());
        }
        if force && self.boot.stage != Stage::Leaving {
            self.boot_leave();
        } else {
            self.boot_press();
        }
        Ok(self.boot_state())
    }

    fn boot_report(&self) -> Value {
        let (ok, summary) = verdict(&self.boot.checks);
        json!({
            "ok": ok,
            "summary": summary,
            "checks": self.boot.checks,
            "problems": self.boot.checks.iter()
                .filter(|c| matches!(c.status, Status::Warn | Status::Fail))
                .map(|c| format!("{}: {}", c.label, c.detail))
                .collect::<Vec<_>>(),
        })
    }

    pub fn boot_state(&self) -> Value {
        let mut v = self.boot_report();
        v["active"] = json!(self.boot.active);
        v["stage"] = json!(self.boot.active.then_some(self.boot.stage));
        v["elapsed_ms"] = json!(if self.boot.active { (self.now() - self.boot.since).round() } else { 0.0 });
        v["last"] = self.boot.last.clone().unwrap_or(Value::Null);
        v
    }
}

/// Run the sequence's clock.
pub fn start(handle: &smithay::reexports::calloop::LoopHandle<'static, Neon>) -> anyhow::Result<()> {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    handle
        .insert_source(Timer::immediate(), |_, _, neon| {
            neon.tick_boot();
            TimeoutAction::ToDuration(Duration::from_millis(if neon.boot.active { 100 } else { 500 }))
        })
        .map_err(|e| anyhow::anyhow!("boot timer: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(status: Status) -> Check {
        Check { id: "x", label: "X", status, detail: String::new() }
    }

    #[test]
    fn verdicts() {
        assert_eq!(verdict(&[c(Status::Ok), c(Status::Ok)]), (true, "Everything started perfectly.".into()));
        assert_eq!(verdict(&[c(Status::Ok), c(Status::Pending)]).1, "Checking…");
        assert_eq!(verdict(&[c(Status::Warn), c(Status::Ok)]), (false, "Started with 1 warning.".into()));
        assert_eq!(verdict(&[c(Status::Fail), c(Status::Fail)]).1, "2 problems found.");
        assert_eq!(verdict(&[c(Status::Fail), c(Status::Warn), c(Status::Warn)]).1, "1 problem and 2 warnings found.");
    }

    #[test]
    fn batteries_and_space() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(battery(dir.path()), None);
        let ac = dir.path().join("AC");
        std::fs::create_dir(&ac).unwrap();
        std::fs::write(ac.join("type"), "Mains\n").unwrap();
        let pad = dir.path().join("hid-remote-battery");
        std::fs::create_dir(&pad).unwrap();
        std::fs::write(pad.join("type"), "Battery\n").unwrap();
        std::fs::write(pad.join("scope"), "Device\n").unwrap();
        std::fs::write(pad.join("capacity"), "5\n").unwrap();
        assert_eq!(battery(dir.path()), None, "a controller's battery is not the computer's");
        let bat = dir.path().join("BAT0");
        std::fs::create_dir(&bat).unwrap();
        std::fs::write(bat.join("type"), "Battery\n").unwrap();
        std::fs::write(bat.join("capacity"), "12\n").unwrap();
        std::fs::write(bat.join("status"), "Discharging\n").unwrap();
        assert_eq!(battery(dir.path()), Some(Battery { percent: 12, status: "Discharging".into() }));
        assert!(free_bytes(dir.path()).is_some_and(|b| b > 0));
    }
}
