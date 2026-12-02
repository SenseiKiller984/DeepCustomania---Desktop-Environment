//! System telemetry for NeonTV's Advanced and Expert modes and the System
//! Monitor channel.
//!
//! [`Sampler`] reads `/proc` and `/sys` (CPU and per-core load, memory and
//! swap, GPU load, CPU/GPU temperatures, network and disk throughput, and the
//! CPU/memory use of chosen process trees). [`History`] keeps a bounded
//! series per metric for graphs. Nothing here blocks for long or spawns
//! programs; metrics the hardware does not expose come back as `None`.

pub mod parse;

use parse::{CpuTimes, ProcStat};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// One process tree's resource use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct ProcSample {
    /// CPU use in cores (1.0 = one core fully busy), including children.
    pub cpu: f32,
    /// Resident memory in bytes, including children.
    pub rss: u64,
    /// Processes in the tree.
    pub processes: u32,
}

/// One telemetry sample. Rates are per second since the previous sample.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Sample {
    /// Whole-machine CPU load (0–1).
    pub cpu: f32,
    /// Per-core load (0–1).
    pub cores: Vec<f32>,
    pub mem_used: u64,
    pub mem_total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    /// GPU load (0–1) where the driver reports it (amdgpu and others with
    /// `gpu_busy_percent`).
    pub gpu: Option<f32>,
    /// Hottest CPU sensor in °C.
    pub cpu_temp: Option<f32>,
    /// Hottest GPU sensor in °C.
    pub gpu_temp: Option<f32>,
    /// Network bytes per second (all interfaces except loopback).
    pub net_rx: f64,
    pub net_tx: f64,
    /// Disk bytes per second (whole disks).
    pub disk_read: f64,
    pub disk_write: f64,
    /// Requested process trees by root pid.
    pub procs: BTreeMap<u32, ProcSample>,
}

impl Sample {
    pub fn mem_fraction(&self) -> f32 {
        if self.mem_total == 0 { 0.0 } else { (self.mem_used as f64 / self.mem_total as f64) as f32 }
    }
}

#[derive(Debug)]
struct Prev {
    at: f64,
    cpu: Option<CpuTimes>,
    cores: Vec<CpuTimes>,
    net: (u64, u64),
    disk: (u64, u64),
    procs: HashMap<u32, u64>,
}

/// Hardware-monitor drivers that report CPU temperatures, best first.
const CPU_SENSORS: &[&str] = &["k10temp", "coretemp", "zenpower", "cpu_thermal", "soc_thermal", "acpitz"];
/// Drivers that report GPU temperatures.
const GPU_SENSORS: &[&str] = &["amdgpu", "nouveau", "radeon", "i915", "xe"];

/// Reads `/proc` and `/sys` below a root directory (`/` normally).
#[derive(Debug)]
pub struct Sampler {
    root: PathBuf,
    started: Instant,
    clk_tck: f64,
    page_size: u64,
    prev: Option<Prev>,
}

impl Default for Sampler {
    fn default() -> Self {
        Self::new()
    }
}

impl Sampler {
    pub fn new() -> Self {
        Self::with_root("/")
    }

    /// Sample a different root (tests use a fake `/proc` and `/sys`).
    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        // SAFETY: sysconf has no preconditions.
        let (tck, page) = unsafe { (libc::sysconf(libc::_SC_CLK_TCK), libc::sysconf(libc::_SC_PAGESIZE)) };
        Self {
            root: root.into(),
            started: Instant::now(),
            clk_tck: if tck > 0 { tck as f64 } else { 100.0 },
            page_size: if page > 0 { page as u64 } else { 4096 },
            prev: None,
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path(rel)).unwrap_or_default()
    }

    /// Take a sample now. `pids` are process-tree roots to measure (for
    /// example the clients behind the visible channels).
    pub fn sample(&mut self, pids: &[u32]) -> Sample {
        let now = self.started.elapsed().as_secs_f64();
        self.sample_at(now, pids)
    }

    /// Take a sample at `now` seconds (monotonic). Rates need two samples;
    /// the first one reports zero for them.
    pub fn sample_at(&mut self, now: f64, pids: &[u32]) -> Sample {
        let (cpu, cores) = parse::proc_stat(&self.read("proc/stat"));
        let mem = parse::meminfo(&self.read("proc/meminfo"));
        let net = parse::net_dev(&self.read("proc/net/dev"));
        let block = self.path("sys/block");
        let disk = parse::diskstats(&self.read("proc/diskstats"), |name| {
            !["loop", "ram", "zram", "fd", "sr"].iter().any(|p| name.starts_with(p)) && block.join(name).exists()
        });
        let procs = self.proc_trees(pids);

        let mut s = Sample {
            mem_used: mem.total.saturating_sub(mem.available),
            mem_total: mem.total,
            swap_used: mem.swap_total.saturating_sub(mem.swap_free),
            swap_total: mem.swap_total,
            gpu: self.gpu_busy(),
            cpu_temp: self.temperature(CPU_SENSORS),
            gpu_temp: self.temperature(GPU_SENSORS),
            ..Sample::default()
        };
        if let Some(prev) = &self.prev {
            let dt = (now - prev.at).max(1e-3);
            if let (Some(c), Some(p)) = (cpu, prev.cpu) {
                s.cpu = c.usage_since(&p);
            }
            s.cores = cores.iter().zip(&prev.cores).map(|(c, p)| c.usage_since(p)).collect();
            let rate = |a: u64, b: u64| a.saturating_sub(b) as f64 / dt;
            s.net_rx = rate(net.0, prev.net.0);
            s.net_tx = rate(net.1, prev.net.1);
            s.disk_read = rate(disk.0, prev.disk.0);
            s.disk_write = rate(disk.1, prev.disk.1);
            for (pid, (ticks, rss, n)) in &procs {
                let cpu =
                    prev.procs.get(pid).map_or(0.0, |p| (ticks.saturating_sub(*p) as f64 / self.clk_tck / dt) as f32);
                s.procs.insert(*pid, ProcSample { cpu, rss: rss * self.page_size, processes: *n });
            }
        } else {
            s.cores = vec![0.0; cores.len()];
            for (pid, (_, rss, n)) in &procs {
                s.procs.insert(*pid, ProcSample { cpu: 0.0, rss: rss * self.page_size, processes: *n });
            }
        }
        self.prev = Some(Prev {
            at: now,
            cpu,
            cores,
            net,
            disk,
            procs: procs.iter().map(|(pid, (t, _, _))| (*pid, *t)).collect(),
        });
        s
    }

    /// Ticks, resident pages and process count of each requested tree.
    fn proc_trees(&self, roots: &[u32]) -> HashMap<u32, (u64, u64, u32)> {
        let mut out = HashMap::new();
        if roots.is_empty() {
            return out;
        }
        let mut stats: HashMap<u32, ProcStat> = HashMap::new();
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        if let Ok(dir) = std::fs::read_dir(self.path("proc")) {
            for entry in dir.flatten() {
                let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
                let Some(st) =
                    std::fs::read_to_string(entry.path().join("stat")).ok().and_then(|t| parse::proc_pid_stat(&t))
                else {
                    continue;
                };
                children.entry(st.ppid).or_default().push(pid);
                stats.insert(pid, st);
            }
        }
        for root in roots {
            if !stats.contains_key(root) {
                continue;
            }
            let (mut ticks, mut rss, mut n) = (0, 0, 0);
            let mut stack = vec![*root];
            while let Some(pid) = stack.pop() {
                if let Some(st) = stats.get(&pid) {
                    ticks += st.ticks;
                    rss += st.rss_pages;
                    n += 1;
                }
                if n > 4096 {
                    break;
                }
                stack.extend(children.get(&pid).into_iter().flatten().copied());
            }
            out.insert(*root, (ticks, rss, n));
        }
        out
    }

    fn gpu_busy(&self) -> Option<f32> {
        let dir = std::fs::read_dir(self.path("sys/class/drm")).ok()?;
        dir.flatten()
            .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("card") && !n.contains('-')))
            .filter_map(|e| read_number(&e.path().join("device/gpu_busy_percent")))
            .map(|v| (v / 100.0).clamp(0.0, 1.0) as f32)
            .reduce(f32::max)
    }

    /// Hottest reading of the first driver in `drivers` that is present.
    fn temperature(&self, drivers: &[&str]) -> Option<f32> {
        let dir = std::fs::read_dir(self.path("sys/class/hwmon")).ok()?;
        let mut found: Vec<(usize, f32)> = Vec::new();
        for entry in dir.flatten() {
            let name = std::fs::read_to_string(entry.path().join("name")).unwrap_or_default();
            let Some(rank) = drivers.iter().position(|d| *d == name.trim()) else { continue };
            if let Some(t) = max_temp(&entry.path()) {
                found.push((rank, t));
            }
        }
        let best = found.iter().map(|(r, _)| *r).min()?;
        found.iter().filter(|(r, _)| *r == best).map(|(_, t)| *t).reduce(f32::max)
    }
}

fn read_number(path: &Path) -> Option<f64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn max_temp(dir: &Path) -> Option<f32> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("temp") && n.ends_with("_input")))
        .filter_map(|e| read_number(&e.path()))
        .map(|m| (m / 1000.0) as f32)
        .filter(|t| (-50.0..200.0).contains(t))
        .reduce(f32::max)
}

/// Bounded per-metric series for graphs.
#[derive(Clone, Debug)]
pub struct History {
    cap: usize,
    series: BTreeMap<String, VecDeque<f32>>,
}

impl History {
    pub fn new(cap: usize) -> Self {
        Self { cap: cap.max(2), series: BTreeMap::new() }
    }

    pub fn capacity(&self) -> usize {
        self.cap
    }

    pub fn set_capacity(&mut self, cap: usize) {
        self.cap = cap.max(2);
        for s in self.series.values_mut() {
            while s.len() > self.cap {
                s.pop_front();
            }
        }
    }

    pub fn push(&mut self, key: &str, value: f32) {
        let s = self.series.entry(key.to_owned()).or_default();
        s.push_back(value);
        while s.len() > self.cap {
            s.pop_front();
        }
    }

    /// Record the standard metrics of a sample: `cpu`, `memory` and `gpu`
    /// (fractions), `temperature` and `gpu_temperature` (°C), `network` and
    /// `disk` (bytes/s), and `proc/<pid>` (cores) for each process tree.
    /// Series of processes that are gone are dropped.
    pub fn record(&mut self, s: &Sample) {
        self.push("cpu", s.cpu);
        self.push("memory", s.mem_fraction());
        if let Some(g) = s.gpu {
            self.push("gpu", g);
        }
        if let Some(t) = s.cpu_temp {
            self.push("temperature", t);
        }
        if let Some(t) = s.gpu_temp {
            self.push("gpu_temperature", t);
        }
        self.push("network", (s.net_rx + s.net_tx) as f32);
        self.push("disk", (s.disk_read + s.disk_write) as f32);
        for (pid, p) in &s.procs {
            self.push(&format!("proc/{pid}"), p.cpu);
        }
        self.series.retain(|k, _| {
            k.strip_prefix("proc/").and_then(|p| p.parse::<u32>().ok()).is_none_or(|pid| s.procs.contains_key(&pid))
        });
    }

    pub fn get(&self, key: &str) -> Vec<f32> {
        self.series.get(key).map(|s| s.iter().copied().collect()).unwrap_or_default()
    }

    pub fn last(&self, key: &str) -> Option<f32> {
        self.series.get(key).and_then(|s| s.back().copied())
    }

    /// The series divided by `max(peak, floor)`, for auto-scaled graphs.
    pub fn scaled(&self, key: &str, floor: f32) -> Vec<f32> {
        let v = self.get(key);
        let peak = v.iter().copied().fold(floor, f32::max);
        v.into_iter().map(|x| (x / peak).clamp(0.0, 1.0)).collect()
    }

    /// The series divided by a fixed full-scale value.
    pub fn over(&self, key: &str, full_scale: f32) -> Vec<f32> {
        self.get(key).into_iter().map(|x| (x / full_scale.max(f32::EPSILON)).clamp(0.0, 1.0)).collect()
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.series.keys().map(String::as_str)
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(&self.series).unwrap_or_default()
    }
}

/// `1.5 GiB`-style sizes.
pub fn human_bytes(b: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{b} B")
    } else if v < 10.0 {
        format!("{v:.1} {}", UNITS[u])
    } else {
        format!("{v:.0} {}", UNITS[u])
    }
}

/// `1.2 MB/s`-style rates (decimal units, as network tools use).
pub fn human_rate(bps: f64) -> String {
    const UNITS: [&str; 4] = ["B/s", "kB/s", "MB/s", "GB/s"];
    let mut v = bps.max(0.0);
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 { format!("{v:.0} {}", UNITS[u]) } else { format!("{v:.1} {}", UNITS[u]) }
}

/// A temperature in the configured unit.
pub fn temperature(celsius: f32, fahrenheit: bool) -> String {
    if fahrenheit { format!("{:.0}°F", celsius * 9.0 / 5.0 + 32.0) } else { format!("{celsius:.0}°C") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn proc_line(pid: u32, ppid: u32, ticks: u64, rss: u64) -> String {
        format!("{pid} (p) S {ppid} 0 0 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 1 0 1 1000 {rss}")
    }

    fn system(root: &Path, busy: u64, total: u64, rx: u64, sectors: u64, child_ticks: u64) {
        let idle = total - busy;
        write(root, "proc/stat", &format!("cpu {busy} 0 0 {idle} 0 0 0 0\ncpu0 {busy} 0 0 {idle} 0 0 0 0\n"));
        write(root, "proc/meminfo", "MemTotal: 1000 kB\nMemAvailable: 250 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n");
        write(root, "proc/net/dev", &format!("h\nh\n eth0: {rx} 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n"));
        write(
            root,
            "proc/diskstats",
            &format!(" 8 0 sda 0 0 {sectors} 0 0 0 0 0 0 0 0\n 7 0 loop0 0 0 999 0 0 0 0 0 0 0 0\n"),
        );
        write(root, "proc/100/stat", &proc_line(100, 1, 50, 10));
        write(root, "proc/101/stat", &proc_line(101, 100, child_ticks, 5));
        write(root, "proc/200/stat", &proc_line(200, 1, 7, 1));
    }

    #[test]
    fn samples_from_a_fake_system() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("sys/block/sda")).unwrap();
        fs::create_dir_all(root.join("sys/block/loop0")).unwrap();
        write(root, "sys/class/hwmon/hwmon0/name", "acpitz\n");
        write(root, "sys/class/hwmon/hwmon0/temp1_input", "40000\n");
        write(root, "sys/class/hwmon/hwmon1/name", "k10temp\n");
        write(root, "sys/class/hwmon/hwmon1/temp1_input", "55500\n");
        write(root, "sys/class/hwmon/hwmon1/temp3_input", "61000\n");
        write(root, "sys/class/hwmon/hwmon2/name", "amdgpu\n");
        write(root, "sys/class/hwmon/hwmon2/temp1_input", "48000\n");
        write(root, "sys/class/drm/card0/device/gpu_busy_percent", "37\n");
        write(root, "sys/class/drm/card0-DP-1/status", "connected\n");

        let mut s = Sampler::with_root(root);
        s.clk_tck = 100.0;
        s.page_size = 4096;
        system(root, 100, 1000, 0, 0, 0);
        let first = s.sample_at(10.0, &[100, 999]);
        assert_eq!(first.cpu, 0.0);
        assert_eq!(first.mem_total, 1_024_000);
        assert_eq!(first.mem_used, 768_000);
        assert!((first.mem_fraction() - 0.75).abs() < 1e-6);
        assert_eq!(first.cpu_temp, Some(61.0), "k10temp beats acpitz");
        assert_eq!(first.gpu_temp, Some(48.0));
        assert_eq!(first.gpu, Some(0.37));
        assert_eq!(first.procs[&100], ProcSample { cpu: 0.0, rss: 15 * 4096, processes: 2 });
        assert!(!first.procs.contains_key(&999));

        system(root, 600, 2000, 2000, 8, 150);
        let second = s.sample_at(12.0, &[100]);
        assert!((second.cpu - 0.5).abs() < 1e-6);
        assert_eq!(second.cores, vec![0.5]);
        assert_eq!(second.net_rx, 1000.0);
        assert_eq!(second.disk_read, 8.0 * 512.0 / 2.0);
        // 150 more ticks at 100 Hz over 2 s = 0.75 cores.
        assert!((second.procs[&100].cpu - 0.75).abs() < 1e-6);

        let mut h = History::new(3);
        h.record(&first);
        h.record(&second);
        h.record(&second);
        h.record(&second);
        assert_eq!(h.get("cpu").len(), 3);
        assert_eq!(h.last("gpu"), Some(0.37));
        assert_eq!(h.scaled("network", 1.0), vec![1.0, 1.0, 1.0]);
        assert_eq!(h.over("temperature", 100.0), vec![0.61; 3]);
        assert!(h.keys().any(|k| k == "proc/100"));
        let mut gone = second.clone();
        gone.procs.clear();
        h.record(&gone);
        assert!(!h.keys().any(|k| k.starts_with("proc/")));
        h.set_capacity(1);
        assert_eq!(h.get("cpu").len(), 2, "at least two points so a graph has a line");
    }

    #[test]
    fn live_system_does_not_panic() {
        let mut s = Sampler::new();
        let me = std::process::id();
        let _ = s.sample(&[me]);
        let b = s.sample(&[me]);
        assert!(b.mem_total > 0);
        assert!(b.procs.contains_key(&me));
    }

    #[test]
    fn formatting() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1536), "1.5 KiB");
        assert_eq!(human_bytes(20 * 1024 * 1024 * 1024), "20 GiB");
        assert_eq!(human_rate(999.0), "999 B/s");
        assert_eq!(human_rate(1_250_000.0), "1.2 MB/s");
        assert_eq!(temperature(50.0, false), "50°C");
        assert_eq!(temperature(100.0, true), "212°F");
    }
}
