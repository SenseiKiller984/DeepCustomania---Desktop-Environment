//! NeonRemote: IR-pointer remotes as pointers and controllers.
//!
//! Remotes pair over Bluetooth (BlueZ; the Options channel's NeonRemote
//! item pairs them) and the kernel's `hid-wiimote` driver turns each into
//! input devices: buttons, the IR camera (up to four dots), the
//! accelerometer and the gyro extension. The compositor reads those
//! devices directly (the udev rule in `data/` lets the session open them;
//! key presses libinput also sees from them are dropped, or used as the
//! buttons when NeonRemote can't open the device):
//!
//! * the sensor bar's two IR clusters give an absolute pointer: their
//!   midpoint, corrected for the remote's roll (from the dots, or the
//!   accelerometer when only one dot is seen), scaled by `remote.speed`
//!   and the calibration, smoothed;
//! * without the bar in view, the gyro moves the pointer like an air
//!   mouse (`remote.pointer`);
//! * buttons run gamepad actions (`remote.buttons`); A held then B picks
//!   up the tile under the pointer;
//! * gestures (`remote.gestures`): shake, tilt left/right (roll held past
//!   50°), flick up/down.
//!
//! `remote.inject` feeds the same tracker for automation and tests.

use crate::state::Neon;
use neontv_config::schema::{Remote as RemoteCfg, RemotePointer, SensorBar};
use std::collections::{BTreeMap, HashSet};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};

// ───────────────────────────── tracking (pure) ─────────────────────────────

/// A remote's button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Button {
    A,
    B,
    One,
    Two,
    Plus,
    Minus,
    Home,
    Up,
    Down,
    Left,
    Right,
}

impl Button {
    pub fn name(self) -> &'static str {
        match self {
            Button::A => "a",
            Button::B => "b",
            Button::One => "one",
            Button::Two => "two",
            Button::Plus => "plus",
            Button::Minus => "minus",
            Button::Home => "home",
            Button::Up => "up",
            Button::Down => "down",
            Button::Left => "left",
            Button::Right => "right",
        }
    }

    pub fn from_name(n: &str) -> Option<Self> {
        [
            Button::A,
            Button::B,
            Button::One,
            Button::Two,
            Button::Plus,
            Button::Minus,
            Button::Home,
            Button::Up,
            Button::Down,
            Button::Left,
            Button::Right,
        ]
        .into_iter()
        .find(|b| b.name() == n)
    }

    /// From an evdev key code of the hid-wiimote core device.
    pub fn from_code(code: u16) -> Option<Self> {
        Some(match code {
            0x130 => Button::A,
            0x131 => Button::B,
            0x101 => Button::One,
            0x102 => Button::Two,
            407 => Button::Plus,  // KEY_NEXT
            412 => Button::Minus, // KEY_PREVIOUS
            0x13c => Button::Home,
            103 => Button::Up,
            108 => Button::Down,
            105 => Button::Left,
            106 => Button::Right,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Gesture {
    Shake,
    TiltLeft,
    TiltRight,
    FlickUp,
    FlickDown,
}

impl Gesture {
    pub fn name(self) -> &'static str {
        match self {
            Gesture::Shake => "shake",
            Gesture::TiltLeft => "tilt_left",
            Gesture::TiltRight => "tilt_right",
            Gesture::FlickUp => "flick_up",
            Gesture::FlickDown => "flick_down",
        }
    }
}

/// What the tracker asks the shell to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    /// Absolute pointer, as a fraction of the primary screen.
    Pointer(f64, f64),
    /// Relative pointer motion in logical pixels (gyro).
    Motion(f64, f64),
    Button(Button, bool),
    Gesture(Gesture),
}

/// A point or vector (x, y).
pub type Pt = (f64, f64);

/// IR camera resolution.
const CAM_W: f64 = 1024.0;
const CAM_H: f64 = 768.0;

/// The sensor bar's midpoint as a fraction of the camera image (x right,
/// y down as the remote sees it), with the remote's `roll` (radians,
/// clockwise positive) undone, and the dot pair's spacing in camera pixels
/// when both dots are seen. With one dot, the other is placed using the
/// last level spacing (`last_spacing`, pixels) turned by the roll.
pub fn ir_midpoint(dots: &[(f64, f64)], roll: f64, last_spacing: Option<(f64, f64)>) -> Option<(Pt, Option<Pt>)> {
    let (mid, spacing) = match dots.len() {
        0 => return None,
        1 => {
            let (lx, ly) = last_spacing?;
            let (s, c) = roll.sin_cos();
            let (dx, dy) = (lx * c - ly * s, lx * s + ly * c);
            let p = dots[0];
            let a = (p.0 + dx / 2.0, p.1 + dy / 2.0);
            let b = (p.0 - dx / 2.0, p.1 - dy / 2.0);
            // The pair's other dot is the one that left the image.
            let inside =
                |q: (f64, f64)| (0.0..CAM_W).contains(&(q.0 + dx / 2.0)) && (0.0..CAM_W).contains(&(q.0 - dx / 2.0));
            let pick = match (inside(a), inside(b)) {
                (true, false) => a,
                (false, true) => b,
                _ if (a.0 - CAM_W / 2.0).abs() < (b.0 - CAM_W / 2.0).abs() => a,
                _ => b,
            };
            (pick, None)
        }
        _ => {
            // The two dots farthest apart are the bar's two clusters.
            let mut best = (0, 1, -1.0);
            for i in 0..dots.len() {
                for j in i + 1..dots.len() {
                    let d = (dots[i].0 - dots[j].0).hypot(dots[i].1 - dots[j].1);
                    if d > best.2 {
                        best = (i, j, d);
                    }
                }
            }
            let (p, q) = (dots[best.0], dots[best.1]);
            let (l, r) = if p.0 <= q.0 { (p, q) } else { (q, p) };
            (((l.0 + r.0) / 2.0, (l.1 + r.1) / 2.0), Some((r.0 - l.0, r.1 - l.1)))
        }
    };
    // Undo the roll around the camera's centre.
    let (cx, cy) = (mid.0 - CAM_W / 2.0, mid.1 - CAM_H / 2.0);
    let (s, c) = (-roll).sin_cos();
    let rot = ((cx * c - cy * s) / CAM_W + 0.5, (cx * s + cy * c) / CAM_H + 0.5);
    Some((rot, spacing))
}

/// Roll of the remote from the dot pair's slope (radians).
pub fn roll_from_spacing(spacing: (f64, f64)) -> f64 {
    spacing.1.atan2(spacing.0)
}

/// Camera-space midpoint → screen fraction. The camera sees the bar move
/// the other way from where the remote points, hence the mirror.
pub fn to_screen(mid: (f64, f64), cfg: &RemoteCfg) -> (f64, f64) {
    let mut x = 1.0 - mid.0;
    let mut y = mid.1;
    if cfg.invert_x {
        x = 1.0 - x;
    }
    if cfg.invert_y {
        y = 1.0 - y;
    }
    // The bar sits off the screen's centre: aim correction.
    let bar = match cfg.sensor_bar {
        SensorBar::Below => -0.12,
        SensorBar::Above => 0.12,
    };
    let gain = 1.6 * cfg.speed;
    let k = &cfg.calibration;
    let sx = (x - 0.5) * gain * k.x_scale + 0.5 + k.x_offset;
    let sy = (y - 0.5 + bar) * gain * k.y_scale + 0.5 + k.y_offset;
    (sx.clamp(0.0, 1.0), sy.clamp(0.0, 1.0))
}

/// One remote's live state.
#[derive(Debug, Default)]
pub struct Tracker {
    /// IR dots of the frame being received (slot → x, y).
    dots: [Option<(f64, f64)>; 4],
    pub accel: [f64; 3],
    pub gyro: [f64; 3],
    pub has_gyro: bool,
    spacing: Option<(f64, f64)>,
    smoothed: Option<(f64, f64)>,
    pub ir_visible: bool,
    pub held: HashSet<Button>,
    /// Raw camera midpoint (for calibration).
    pub raw_mid: Option<(f64, f64)>,
    /// Gesture detection.
    tilt_since: Option<(i8, f64)>,
    tilt_fired: bool,
    shakes: Vec<f64>,
    last_shake: f64,
    last_flick: f64,
    last_ms: f64,
}

impl Tracker {
    pub fn ir(&mut self, slot: usize, axis: usize, value: i32) {
        if slot >= 4 {
            return;
        }
        let d = self.dots[slot].get_or_insert((1023.0, 1023.0));
        if axis == 0 {
            d.0 = f64::from(value);
        } else {
            d.1 = f64::from(value);
        }
    }

    pub fn set_dots(&mut self, dots: &[(f64, f64)]) {
        self.dots = [None; 4];
        for (i, d) in dots.iter().take(4).enumerate() {
            self.dots[i] = Some(*d);
        }
    }

    /// The remote's roll from gravity (radians; 0 held flat, positive
    /// clockwise).
    pub fn accel_roll(&self, g: f64) -> f64 {
        let (x, z) = (self.accel[0] / g, self.accel[2] / g);
        x.atan2(z.max(0.05))
    }

    /// The end of an input frame: what to do.
    pub fn sync(&mut self, now: f64, cfg: &RemoteCfg) -> Vec<Out> {
        let mut out = Vec::new();
        let dt = if self.last_ms > 0.0 { ((now - self.last_ms) / 1000.0).clamp(0.0, 0.1) } else { 0.0 };
        self.last_ms = now;
        let dots: Vec<(f64, f64)> =
            self.dots.iter().flatten().copied().filter(|(x, y)| *x < 1023.0 && *y < 767.0).collect();
        let roll = match (dots.len() >= 2, self.spacing) {
            (true, _) => None,
            (false, _) => Some(self.accel_roll(cfg.accel_g)),
        };
        let use_ir = cfg.pointer != RemotePointer::Motion;
        match ir_midpoint(&dots, roll.unwrap_or(0.0), self.spacing) {
            Some((mid, spacing)) if use_ir => {
                // With the pair in view the roll comes from its slope.
                let mid = match (roll, spacing) {
                    (None, Some(sp)) => {
                        let r = roll_from_spacing(sp);
                        ir_midpoint(&dots, r, Some(sp)).map_or(mid, |(m, _)| m)
                    }
                    _ => mid,
                };
                if let Some(sp) = spacing {
                    // Keep the level spacing for one-dot tracking.
                    self.spacing = Some((sp.0.hypot(sp.1), 0.0));
                }
                self.raw_mid = Some(mid);
                self.ir_visible = true;
                let target = to_screen(mid, cfg);
                let a = cfg.smoothing.clamp(0.0, 0.95);
                let s = match self.smoothed {
                    Some(p) => (p.0 * a + target.0 * (1.0 - a), p.1 * a + target.1 * (1.0 - a)),
                    None => target,
                };
                self.smoothed = Some(s);
                out.push(Out::Pointer(s.0, s.1));
            }
            _ => {
                self.ir_visible = false;
                self.smoothed = None;
                // Gyro air mouse: yaw and pitch rates move the pointer.
                if cfg.pointer != RemotePointer::Ir && self.has_gyro && dt > 0.0 {
                    let k = 0.06 * cfg.motion_speed;
                    let (dx, dy) = (-self.gyro[2] * k * dt * 60.0, -self.gyro[0] * k * dt * 60.0);
                    if dx.abs() > 0.2 || dy.abs() > 0.2 {
                        out.push(Out::Motion(dx, dy));
                    }
                }
            }
        }
        self.dots = [None; 4];
        out.extend(self.gestures(now, cfg));
        out
    }

    fn gestures(&mut self, now: f64, cfg: &RemoteCfg) -> Vec<Out> {
        let mut out = Vec::new();
        let g = cfg.accel_g.max(1.0);
        let [x, y, z] = self.accel.map(|v| v / g);
        let mag = (x * x + y * y + z * z).sqrt();
        // Shake: three hard jolts within 600 ms.
        if mag > 2.2 && now - self.last_shake > 120.0 {
            self.shakes.retain(|t| now - t < 600.0);
            self.shakes.push(now);
            self.last_shake = now;
            if self.shakes.len() >= 3 {
                self.shakes.clear();
                out.push(Out::Gesture(Gesture::Shake));
            }
        }
        // Tilt: roll past 50° held for 300 ms, once per tilt.
        let roll = self.accel_roll(g).to_degrees();
        let side = if roll > 50.0 {
            1
        } else if roll < -50.0 {
            -1
        } else {
            0
        };
        match (side, self.tilt_since) {
            (0, _) => {
                self.tilt_since = None;
                self.tilt_fired = false;
            }
            (s, Some((was, since))) if s == was => {
                if !self.tilt_fired && now - since >= 300.0 {
                    self.tilt_fired = true;
                    out.push(Out::Gesture(if s > 0 { Gesture::TiltRight } else { Gesture::TiltLeft }));
                }
            }
            (s, _) => {
                self.tilt_since = Some((s, now));
                self.tilt_fired = false;
            }
        }
        // Flicks: a fast pitch (gyro), or a hard up/down jolt.
        if now - self.last_flick > 400.0 {
            let pitch_rate = if self.has_gyro { self.gyro[0] } else { 0.0 };
            if pitch_rate > 3000.0 || y > 2.5 {
                self.last_flick = now;
                out.push(Out::Gesture(Gesture::FlickUp));
            } else if pitch_rate < -3000.0 || y < -2.5 {
                self.last_flick = now;
                out.push(Out::Gesture(Gesture::FlickDown));
            }
        }
        out
    }
}

// ───────────────────────────── devices ─────────────────────────────

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const ABS_RX: u16 = 3;
const ABS_RZ: u16 = 5;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT3Y: u16 = 0x17;

/// Which part of a remote an input device is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Core,
    Ir,
    Accel,
    Gyro,
}

/// The part for a hid-wiimote device name; none for other devices.
pub fn part_of(name: &str, vendor: u16, product: u16) -> Option<Part> {
    if vendor != 0x057e || !matches!(product, 0x0306 | 0x0330) {
        return None;
    }
    let tail = name.rsplit_once("Remote").map_or("", |(_, t)| t.trim());
    Some(match tail {
        "" => Part::Core,
        "IR" => Part::Ir,
        "Accelerometer" => Part::Accel,
        "Motion Plus" => Part::Gyro,
        _ => return None,
    })
}

/// `EVIOCGNAME` and `EVIOCGID`.
fn device_identity(fd: &OwnedFd) -> Option<(String, u16, u16)> {
    let mut name = [0u8; 256];
    let gname = (2u64 << 30) | ((name.len() as u64) << 16) | (0x45 << 8) | 0x06;
    // SAFETY: the buffer is as long as the size encoded in the request.
    let n = unsafe { libc::ioctl(fd.as_raw_fd(), gname as _, name.as_mut_ptr()) };
    if n < 0 {
        return None;
    }
    let name = String::from_utf8_lossy(&name[..name.iter().position(|b| *b == 0).unwrap_or(0)]).into_owned();
    let mut id = [0u16; 4];
    let gid = (2u64 << 30) | (8 << 16) | (0x45 << 8) | 0x02;
    // SAFETY: struct input_id is four u16s, 8 bytes, as encoded.
    if unsafe { libc::ioctl(fd.as_raw_fd(), gid as _, id.as_mut_ptr()) } < 0 {
        return None;
    }
    Some((name, id[1], id[2]))
}

/// The HID device an input device belongs to (groups a remote's parts).
fn hid_parent(event_path: &Path) -> Option<PathBuf> {
    let name = event_path.file_name()?.to_str()?;
    std::fs::canonicalize(format!("/sys/class/input/{name}/device/device")).ok()
}

/// A remote's battery from sysfs (`wiimote_battery_*`).
fn battery_of(hid: &Path) -> Option<u8> {
    let dir = hid.join("power_supply");
    let entry = std::fs::read_dir(&dir).ok()?.flatten().next()?;
    std::fs::read_to_string(entry.path().join("capacity")).ok()?.trim().parse().ok()
}

#[derive(Debug)]
struct Device {
    path: PathBuf,
    fd: OwnedFd,
    part: Part,
}

/// A connected remote.
#[derive(Debug, Default)]
pub struct Remote {
    pub id: String,
    pub player: usize,
    devices: Vec<Device>,
    pub tracker: Tracker,
    pub battery: Option<u8>,
    /// Bluetooth address (the input device's `uniq`).
    pub address: Option<String>,
    virtual_remote: bool,
}

/// A calibration target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    BottomRight,
}

impl Corner {
    pub fn name(self) -> &'static str {
        match self {
            Corner::TopLeft => "top_left",
            Corner::BottomRight => "bottom_right",
        }
    }

    /// Where the target is, as a fraction of the screen.
    pub fn target(self) -> (f64, f64) {
        match self {
            Corner::TopLeft => (0.1, 0.1),
            Corner::BottomRight => (0.9, 0.9),
        }
    }
}

impl Remote {
    /// A virtual or libinput-only remote (no devices of its own).
    pub fn devices_empty(&self) -> bool {
        self.devices.is_empty()
    }
}

#[derive(Debug, Default)]
pub struct Remotes {
    pub remotes: Vec<Remote>,
    /// On-screen calibration: the target being shown.
    pub calibrating: Option<Corner>,
    /// Devices already looked at, by node and inode (a reused eventN is a
    /// new device).
    known: HashSet<(PathBuf, u64)>,
    /// Calibration corners being recorded.
    corners: BTreeMap<String, (f64, f64)>,
}

/// Read one `struct input_event` (24 bytes on 64-bit).
fn read_event(fd: &OwnedFd) -> Option<(u16, u16, i32)> {
    let mut buf = [0u8; 24];
    // SAFETY: reading into a local buffer of the given size.
    let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
    if n != buf.len() as isize {
        return None;
    }
    let ty = u16::from_ne_bytes([buf[16], buf[17]]);
    let code = u16::from_ne_bytes([buf[18], buf[19]]);
    let value = i32::from_ne_bytes([buf[20], buf[21], buf[22], buf[23]]);
    Some((ty, code, value))
}

impl Neon {
    /// Look for newly connected remotes (every couple of seconds).
    pub fn scan_remotes(&mut self) {
        if !self.cfg.remote.enabled {
            return;
        }
        let Ok(dir) = std::fs::read_dir("/dev/input") else { return };
        for e in dir.flatten() {
            let path = e.path();
            if !path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("event")) {
                continue;
            }
            let ino = std::os::unix::fs::MetadataExt::ino(&match e.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            });
            if !self.remotes.known.insert((path.clone(), ino)) {
                continue;
            }
            let Some(fd) = crate::backend::open_input(self, &path) else { continue };
            let Some((name, vendor, product)) = device_identity(&fd) else { continue };
            let Some(part) = part_of(&name, vendor, product) else { continue };
            let hid = hid_parent(&path).unwrap_or_else(|| path.clone());
            let id = hid.to_string_lossy().into_owned();
            let n = self.remotes.remotes.len();
            let r = match self.remotes.remotes.iter_mut().position(|r| r.id == id) {
                Some(i) => &mut self.remotes.remotes[i],
                None => {
                    tracing::info!("NeonRemote {} connected", n + 1);
                    self.remotes.remotes.push(Remote { id: id.clone(), player: n + 1, ..Remote::default() });
                    self.ipc.emit("remote.connected", serde_json::json!({"player": n + 1}));
                    self.remotes.remotes.last_mut().expect("pushed")
                }
            };
            if part == Part::Gyro {
                r.tracker.has_gyro = true;
            }
            r.battery = battery_of(&hid);
            if r.address.is_none() {
                r.address = path
                    .file_name()
                    .and_then(|n| {
                        std::fs::read_to_string(Path::new("/sys/class/input").join(n).join("device/uniq")).ok()
                    })
                    .map(|u| u.trim().to_ascii_uppercase())
                    .filter(|u| !u.is_empty());
            }
            r.devices.push(Device { path, fd, part });
        }
    }

    /// Read every remote's pending input (called often).
    pub fn poll_remotes(&mut self) {
        let now = self.now();
        let mut outs: Vec<(usize, Out)> = Vec::new();
        let mut gone = Vec::new();
        let cfg = self.cfg.remote.clone();
        for (ri, r) in self.remotes.remotes.iter_mut().enumerate() {
            if r.virtual_remote {
                continue;
            }
            for d in &r.devices {
                if !d.path.exists() {
                    gone.push(ri);
                    break;
                }
                while let Some((ty, code, value)) = read_event(&d.fd) {
                    match (ty, d.part) {
                        (EV_KEY, Part::Core) => {
                            if let Some(b) = Button::from_code(code) {
                                outs.push((ri, Out::Button(b, value != 0)));
                            }
                        }
                        (EV_ABS, Part::Ir) if (ABS_HAT0X..=ABS_HAT3Y).contains(&code) => {
                            let i = usize::from(code - ABS_HAT0X);
                            r.tracker.ir(i / 2, i % 2, value);
                        }
                        (EV_ABS, Part::Accel) if (ABS_RX..=ABS_RZ).contains(&code) => {
                            r.tracker.accel[usize::from(code - ABS_RX)] = f64::from(value);
                        }
                        (EV_ABS, Part::Gyro) if (ABS_RX..=ABS_RZ).contains(&code) => {
                            r.tracker.gyro[usize::from(code - ABS_RX)] = f64::from(value);
                        }
                        (EV_SYN, Part::Ir | Part::Accel | Part::Gyro) => {
                            for o in r.tracker.sync(now, &cfg) {
                                outs.push((ri, o));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        gone.dedup();
        for ri in gone.into_iter().rev() {
            let r = self.remotes.remotes.remove(ri);
            tracing::info!("NeonRemote {} disconnected", r.player);
            self.ipc.emit("remote.disconnected", serde_json::json!({"player": r.player}));
        }
        for (ri, o) in outs {
            self.remote_out(ri, o);
        }
    }
}

impl Neon {
    /// A remote's button as libinput delivered it (the core device as a
    /// keyboard). Dropped when NeonRemote reads that device itself; used
    /// when it can't (no access), so the buttons still work.
    pub fn remote_key_from_seat(&mut self, syspath: Option<PathBuf>, name: &str, code: u16, pressed: bool) {
        let event = syspath.as_deref().and_then(Path::file_name).map(|n| Path::new("/dev/input").join(n));
        if event.as_ref().is_some_and(|p| self.remotes.remotes.iter().any(|r| r.devices.iter().any(|d| d.path == *p))) {
            return;
        }
        let Some(b) = Button::from_code(code) else { return };
        let id = format!("seat:{}", syspath.map_or_else(|| name.to_owned(), |p| p.to_string_lossy().into_owned()));
        let ri = match self.remotes.remotes.iter().position(|r| r.id == id) {
            Some(i) => i,
            None => {
                let player = self.remotes.remotes.len() + 1;
                self.remotes.remotes.push(Remote { id, player, ..Remote::default() });
                self.remotes.remotes.len() - 1
            }
        };
        self.remote_out(ri, Out::Button(b, pressed));
    }
}

impl Neon {
    /// Carry out what a remote asked for.
    pub fn remote_out(&mut self, ri: usize, o: Out) {
        self.keys.last_input = crate::keys::InputKind::Couch;
        let time = self.now() as u32;
        match o {
            Out::Pointer(x, y) => {
                let s = self.output_size();
                let p = (x * f64::from(s.w), y * f64::from(s.h));
                if (p.0 - self.pointer_location.x).hypot(p.1 - self.pointer_location.y) >= 0.5 {
                    self.pointer_motion_to(p.into(), time);
                }
            }
            Out::Motion(dx, dy) => {
                let p = self.pointer_location;
                self.pointer_motion_to((p.x + dx, p.y + dy).into(), time);
            }
            Out::Button(b, pressed) => {
                // Calibrating: A records the target, B cancels.
                if let Some(corner) = self.remotes.calibrating {
                    if pressed && b == Button::A {
                        let next = match corner {
                            Corner::TopLeft => Some(Corner::BottomRight),
                            Corner::BottomRight => None,
                        };
                        match self.remote_calibrate(corner.name()) {
                            Ok(_) => self.remotes.calibrating = next,
                            Err(e) => tracing::info!("calibration: {e}"),
                        }
                        self.dirty = true;
                    } else if pressed && b == Button::B {
                        self.remotes.calibrating = None;
                        self.remotes.corners.clear();
                        self.dirty = true;
                    }
                    return;
                }
                if let Some(r) = self.remotes.remotes.get_mut(ri) {
                    if pressed {
                        r.tracker.held.insert(b);
                    } else {
                        r.tracker.held.remove(&b);
                    }
                }
                // A held, then B: pick up the tile under the pointer.
                let a_held = self.remotes.remotes.get(ri).is_some_and(|r| r.tracker.held.contains(&Button::A));
                if b == Button::B && pressed && a_held && self.grid.drag().is_none() {
                    let pos = self.pointer_location;
                    if let Some(neontv_grid::Target::Tile { page, slot }) =
                        self.grid.target_at(neontv_grid::Point::new(pos.x, pos.y))
                    {
                        self.press = None;
                        let now = self.now();
                        if self.grid.drag_start(page, slot, neontv_grid::Point::new(pos.x, pos.y), now) {
                            let ch = self.grid.drag().map(|d| d.channel.clone());
                            self.ipc.emit(
                                "channel.grabbed",
                                serde_json::json!({"channel": ch, "page": page, "slot": slot}),
                            );
                            self.dirty = true;
                            return;
                        }
                    }
                }
                let action = self.cfg.remote.buttons.get(b.name()).cloned().unwrap_or_default();
                self.run_pad_action(&format!("remote:{}", b.name()), &action, pressed);
            }
            Out::Gesture(g) => {
                let action = self.cfg.remote.gestures.get(g.name()).cloned().unwrap_or_default();
                self.ipc.emit("remote.gesture", serde_json::json!({"gesture": g.name(), "action": action}));
                if !action.is_empty() {
                    self.run_pad_action(&format!("gesture:{}", g.name()), &action, true);
                    self.run_pad_action(&format!("gesture:{}", g.name()), &action, false);
                }
            }
        }
    }

    /// `remote.inject`: feed a (virtual) remote.
    pub fn remote_inject(&mut self, player: usize, events: &[serde_json::Value]) -> Result<serde_json::Value, String> {
        let ri = match self.remotes.remotes.iter().position(|r| r.player == player) {
            Some(i) => i,
            None => {
                self.remotes.remotes.push(Remote {
                    id: format!("virtual-{player}"),
                    player,
                    virtual_remote: true,
                    ..Remote::default()
                });
                self.ipc.emit("remote.connected", serde_json::json!({"player": player, "virtual": true}));
                self.remotes.remotes.len() - 1
            }
        };
        let now = self.now();
        let cfg = self.cfg.remote.clone();
        let mut outs = Vec::new();
        for e in events {
            let r = &mut self.remotes.remotes[ri];
            match e["type"].as_str().unwrap_or_default() {
                "button" => {
                    let name = e["button"].as_str().unwrap_or_default();
                    let b = Button::from_name(name).ok_or_else(|| format!("unknown button {name:?}"))?;
                    outs.push(Out::Button(b, e["pressed"].as_bool().unwrap_or(true)));
                }
                "ir" => {
                    let dots: Vec<(f64, f64)> = e["dots"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|d| Some((d[0].as_f64()?, d[1].as_f64()?)))
                        .collect();
                    r.tracker.set_dots(&dots);
                    outs.extend(r.tracker.sync(now + e["at_ms"].as_f64().unwrap_or(0.0), &cfg));
                }
                "accel" => {
                    r.tracker.accel = [
                        e["x"].as_f64().unwrap_or(0.0),
                        e["y"].as_f64().unwrap_or(0.0),
                        e["z"].as_f64().unwrap_or(cfg.accel_g),
                    ];
                    outs.extend(r.tracker.sync(now + e["at_ms"].as_f64().unwrap_or(0.0), &cfg));
                }
                "gyro" => {
                    r.tracker.has_gyro = true;
                    r.tracker.gyro = [
                        e["x"].as_f64().unwrap_or(0.0),
                        e["y"].as_f64().unwrap_or(0.0),
                        e["z"].as_f64().unwrap_or(0.0),
                    ];
                    outs.extend(r.tracker.sync(now + e["at_ms"].as_f64().unwrap_or(16.0), &cfg));
                }
                other => return Err(format!("unknown event type {other:?}")),
            }
        }
        for o in outs {
            self.remote_out(ri, o);
        }
        Ok(self.remotes_json())
    }

    /// `remote.calibrate {corner}`: `start` shows targets on screen (A
    /// records each, B cancels); `top_left` / `bottom_right` record where
    /// the remote points for the target at 10 % / 90 % of the screen; with
    /// both, the calibration is saved. `reset` and `cancel` too.
    pub fn remote_calibrate(&mut self, corner: &str) -> Result<serde_json::Value, String> {
        match corner {
            "reset" => {
                self.remotes.corners.clear();
                self.save_calibration(neontv_config::schema::RemoteCalibration::default());
                return Ok(serde_json::json!({"reset": true}));
            }
            "start" => {
                self.remotes.corners.clear();
                self.remotes.calibrating = Some(Corner::TopLeft);
                self.dirty = true;
                return Ok(serde_json::json!({"calibrating": "top_left"}));
            }
            "cancel" => {
                self.remotes.corners.clear();
                self.remotes.calibrating = None;
                self.dirty = true;
                return Ok(serde_json::json!({"calibrating": null}));
            }
            "top_left" | "bottom_right" => {}
            _ => return Err("corner is start, top_left, bottom_right, cancel or reset".into()),
        }
        let mid = self
            .remotes
            .remotes
            .iter()
            .find_map(|r| r.tracker.raw_mid.filter(|_| r.tracker.ir_visible))
            .ok_or("no remote sees the sensor bar")?;
        self.remotes.corners.insert(corner.to_owned(), mid);
        let (Some(tl), Some(br)) =
            (self.remotes.corners.get("top_left").copied(), self.remotes.corners.get("bottom_right").copied())
        else {
            return Ok(serde_json::json!({"recorded": corner, "done": false}));
        };
        let cal = solve_calibration(tl, br, &self.cfg.remote)?;
        self.remotes.corners.clear();
        self.save_calibration(cal.clone());
        Ok(serde_json::json!({"recorded": corner, "done": true, "calibration": cal}))
    }

    fn save_calibration(&mut self, cal: neontv_config::schema::RemoteCalibration) {
        self.cfg.remote.calibration = cal.clone();
        if self.ipc.connected() {
            self.ipc.call(
                "config.set",
                serde_json::json!({"path": "remote.calibration", "value": cal, "persist": true}),
                crate::ipc::Pending::Ignore("remote.calibration".into()),
            );
        }
    }

    pub fn remotes_json(&self) -> serde_json::Value {
        serde_json::json!({
            "enabled": self.cfg.remote.enabled,
            "calibrating": self.remotes.calibrating.map(Corner::name),
            "remotes": self.remotes.remotes.iter().map(|r| serde_json::json!({
                "player": r.player,
                "virtual": r.virtual_remote,
                "battery": r.battery,
                "address": r.address,
                "ir_visible": r.tracker.ir_visible,
                "gyro": r.tracker.has_gyro,
                "held": r.tracker.held.iter().map(|b| b.name()).collect::<Vec<_>>(),
                "accel": r.tracker.accel,
                "devices": r.devices.len(),
            })).collect::<Vec<_>>(),
        })
    }
}

/// The calibration that puts the camera midpoints `tl` and `br` on the two
/// targets.
pub fn solve_calibration(
    tl: (f64, f64),
    br: (f64, f64),
    cfg: &RemoteCfg,
) -> Result<neontv_config::schema::RemoteCalibration, String> {
    let (a, b) = (to_screen_unclamped(tl, cfg), to_screen_unclamped(br, cfg));
    let (t0, t1) = (Corner::TopLeft.target(), Corner::BottomRight.target());
    let (w, h) = (b.0 - a.0, b.1 - a.1);
    if w.abs() < 0.02 || h.abs() < 0.02 {
        return Err("the two targets were aimed at from almost the same spot".into());
    }
    // sx = (u − ½)·scale + ½ + offset, with u the uncalibrated position.
    let (xs, ys) = ((t1.0 - t0.0) / w, (t1.1 - t0.1) / h);
    Ok(neontv_config::schema::RemoteCalibration {
        x_scale: xs,
        y_scale: ys,
        x_offset: t0.0 - 0.5 - (a.0 - 0.5) * xs,
        y_offset: t0.1 - 0.5 - (a.1 - 0.5) * ys,
    })
}

/// [`to_screen`] without clamping (for calibration).
fn to_screen_unclamped(mid: (f64, f64), cfg: &RemoteCfg) -> (f64, f64) {
    let mut c = cfg.clone();
    c.calibration = neontv_config::schema::RemoteCalibration::default();
    let mut x = 1.0 - mid.0;
    let mut y = mid.1;
    if c.invert_x {
        x = 1.0 - x;
    }
    if c.invert_y {
        y = 1.0 - y;
    }
    let bar = match c.sensor_bar {
        SensorBar::Below => -0.12,
        SensorBar::Above => 0.12,
    };
    let gain = 1.6 * c.speed;
    ((x - 0.5) * gain + 0.5, (y - 0.5 + bar) * gain + 0.5)
}

/// Poll remotes often and look for new ones now and then.
pub fn start(handle: &smithay::reexports::calloop::LoopHandle<'static, Neon>) -> anyhow::Result<()> {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    // Look for remotes every 2 s; while one is connected read it at 125 Hz
    // (they report at about 100 Hz).
    let mut last_scan: Option<std::time::Instant> = None;
    handle
        .insert_source(Timer::immediate(), move |_, _, neon| {
            if last_scan.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(2)) {
                last_scan = Some(std::time::Instant::now());
                neon.scan_remotes();
            }
            let active = neon.remotes.remotes.iter().any(|r| !r.devices.is_empty());
            if active {
                neon.poll_remotes();
            }
            TimeoutAction::ToDuration(std::time::Duration::from_millis(if active { 8 } else { 2000 }))
        })
        .map_err(|e| anyhow::anyhow!("remote polling: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> RemoteCfg {
        RemoteCfg { smoothing: 0.0, ..RemoteCfg::default() }
    }

    #[test]
    fn devices() {
        assert_eq!(part_of("Nintendo Wii Remote", 0x057e, 0x0306), Some(Part::Core));
        assert_eq!(part_of("Nintendo Wii Remote IR", 0x057e, 0x0330), Some(Part::Ir));
        assert_eq!(part_of("Nintendo Wii Remote Accelerometer", 0x057e, 0x0306), Some(Part::Accel));
        assert_eq!(part_of("Nintendo Wii Remote Motion Plus", 0x057e, 0x0306), Some(Part::Gyro));
        assert_eq!(part_of("Nintendo Wii Remote Nunchuk", 0x057e, 0x0306), None);
        assert_eq!(part_of("Some Keyboard", 0x046d, 0xc31c), None);
        assert_eq!(Button::from_code(0x130), Some(Button::A));
        assert_eq!(Button::from_code(407), Some(Button::Plus));
        assert_eq!(Button::from_name("home"), Some(Button::Home));
    }

    #[test]
    fn pointing() {
        let c = cfg();
        // The bar dead centre in the camera: the pointer a little above the
        // middle of the screen (the bar is below it).
        let (mid, sp) = ir_midpoint(&[(412.0, 384.0), (612.0, 384.0)], 0.0, None).unwrap();
        assert!((mid.0 - 0.5).abs() < 1e-9 && (mid.1 - 0.5).abs() < 1e-9);
        assert_eq!(sp, Some((200.0, 0.0)));
        let (x, y) = to_screen(mid, &c);
        assert!((x - 0.5).abs() < 1e-9);
        assert!(y < 0.5);
        // Pointing right moves the bar left in the camera: the pointer goes right.
        let (mid2, _) = ir_midpoint(&[(312.0, 384.0), (512.0, 384.0)], 0.0, None).unwrap();
        assert!(to_screen(mid2, &c).0 > x);
        // A rolled remote sees the pair tilted; correcting the roll gives the
        // same point as level.
        let r: f64 = 20f64.to_radians();
        let rot = |p: (f64, f64)| {
            let (cx, cy) = (p.0 - 512.0, p.1 - 384.0);
            let (s, co) = r.sin_cos();
            (cx * co - cy * s + 512.0, cx * s + cy * co + 384.0)
        };
        let tilted = [rot((362.0, 300.0)), rot((562.0, 300.0))];
        let (level, _) = ir_midpoint(&[(362.0, 300.0), (562.0, 300.0)], 0.0, None).unwrap();
        let (fixed, sp2) = ir_midpoint(&tilted, r, None).unwrap();
        assert!((level.0 - fixed.0).abs() < 1e-6 && (level.1 - fixed.1).abs() < 1e-6);
        assert!((roll_from_spacing(sp2.unwrap()) - r).abs() < 1e-9);
        // …and with one of its dots out of view, using the level spacing.
        let (single, _) = ir_midpoint(&tilted[..1], r, Some((200.0, 0.0))).unwrap();
        assert!((level.0 - single.0).abs() < 1e-6 && (level.1 - single.1).abs() < 1e-6);
        // One dot: the other is assumed from the last spacing.
        let (one, _) = ir_midpoint(&[(412.0, 384.0)], 0.0, sp).unwrap();
        assert!((one.0 - 0.5).abs() < 1e-6);
        assert!(ir_midpoint(&[(412.0, 384.0)], 0.0, None).is_none());
    }

    #[test]
    fn tracking_and_gestures() {
        let c = cfg();
        let mut t = Tracker { accel: [0.0, 0.0, 100.0], ..Tracker::default() };
        t.set_dots(&[(412.0, 384.0), (612.0, 384.0)]);
        let o = t.sync(0.0, &c);
        assert!(matches!(o[0], Out::Pointer(_, _)));
        assert!(t.ir_visible);
        // Out of view: no pointer, no gyro yet.
        let o = t.sync(16.0, &c);
        assert!(o.is_empty() && !t.ir_visible);
        // The gyro moves it instead.
        t.has_gyro = true;
        t.gyro = [0.0, 0.0, -400.0];
        let o = t.sync(32.0, &c);
        assert!(matches!(o.as_slice(), [Out::Motion(dx, _)] if *dx > 0.0));
        t.gyro = [0.0; 3];
        // Tilt right held: one gesture.
        t.accel = [90.0, 0.0, 30.0];
        assert!(t.sync(100.0, &c).is_empty());
        assert_eq!(t.sync(450.0, &c), [Out::Gesture(Gesture::TiltRight)]);
        assert!(t.sync(800.0, &c).is_empty(), "once per tilt");
        t.accel = [0.0, 0.0, 100.0];
        t.sync(900.0, &c);
        // Three jolts: a shake.
        let mut shakes = 0;
        for (i, ms) in [1000.0, 1150.0, 1300.0].iter().enumerate() {
            t.accel = [if i % 2 == 0 { 300.0 } else { -300.0 }, 0.0, 100.0];
            shakes += t.sync(*ms, &c).iter().filter(|o| **o == Out::Gesture(Gesture::Shake)).count();
        }
        assert_eq!(shakes, 1);
    }
}
