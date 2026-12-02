//! Parsers for the `/proc` files the sampler reads. Pure functions over
//! text so they can be tested without a live system.

/// Cumulative CPU time in clock ticks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuTimes {
    pub busy: u64,
    pub total: u64,
}

impl CpuTimes {
    /// Fraction of time busy since `prev` (0–1).
    pub fn usage_since(&self, prev: &CpuTimes) -> f32 {
        let total = self.total.saturating_sub(prev.total);
        if total == 0 {
            return 0.0;
        }
        (self.busy.saturating_sub(prev.busy) as f64 / total as f64).clamp(0.0, 1.0) as f32
    }
}

/// `/proc/stat`: the aggregate `cpu` line and one entry per `cpuN` line.
pub fn proc_stat(text: &str) -> (Option<CpuTimes>, Vec<CpuTimes>) {
    let mut all = None;
    let mut cores = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next().filter(|n| n.starts_with("cpu")) else { continue };
        // user nice system idle iowait irq softirq steal (guest time is
        // already counted in user).
        let v: Vec<u64> = parts.take(8).filter_map(|p| p.parse().ok()).collect();
        if v.len() < 4 {
            continue;
        }
        let total: u64 = v.iter().sum();
        let idle = v[3] + v.get(4).copied().unwrap_or(0);
        let t = CpuTimes { busy: total.saturating_sub(idle), total };
        if name == "cpu" {
            all = Some(t);
        } else {
            cores.push(t);
        }
    }
    (all, cores)
}

/// Memory figures in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemInfo {
    pub total: u64,
    pub available: u64,
    pub swap_total: u64,
    pub swap_free: u64,
}

/// `/proc/meminfo`.
pub fn meminfo(text: &str) -> MemInfo {
    let mut m = MemInfo::default();
    let (mut free, mut buffers, mut cached, mut have_available) = (0, 0, 0, false);
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(key), Some(value)) = (parts.next(), parts.next().and_then(|v| v.parse::<u64>().ok())) else {
            continue;
        };
        let bytes = value * 1024;
        match key {
            "MemTotal:" => m.total = bytes,
            "MemAvailable:" => {
                m.available = bytes;
                have_available = true;
            }
            "MemFree:" => free = bytes,
            "Buffers:" => buffers = bytes,
            "Cached:" => cached = bytes,
            "SwapTotal:" => m.swap_total = bytes,
            "SwapFree:" => m.swap_free = bytes,
            _ => {}
        }
    }
    if !have_available {
        m.available = free + buffers + cached;
    }
    m
}

/// `/proc/net/dev`: total received and sent bytes, loopback excluded.
pub fn net_dev(text: &str) -> (u64, u64) {
    let mut rx = 0;
    let mut tx = 0;
    for line in text.lines().skip(2) {
        let Some((name, rest)) = line.split_once(':') else { continue };
        if name.trim() == "lo" {
            continue;
        }
        let v: Vec<u64> = rest.split_whitespace().filter_map(|p| p.parse().ok()).collect();
        if v.len() >= 9 {
            rx += v[0];
            tx += v[8];
        }
    }
    (rx, tx)
}

/// `/proc/diskstats`: bytes read and written by the devices `is_disk`
/// accepts (whole disks, so partitions are not counted twice).
pub fn diskstats(text: &str, is_disk: impl Fn(&str) -> bool) -> (u64, u64) {
    let mut read = 0;
    let mut written = 0;
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 10 || !is_disk(f[2]) {
            continue;
        }
        let sectors = |i: usize| f[i].parse::<u64>().unwrap_or(0);
        read += sectors(5) * 512;
        written += sectors(9) * 512;
    }
    (read, written)
}

/// The fields of `/proc/<pid>/stat` the sampler needs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcStat {
    pub ppid: u32,
    /// utime + stime in clock ticks.
    pub ticks: u64,
    /// Resident set size in pages.
    pub rss_pages: u64,
}

/// `/proc/<pid>/stat`. The command name may contain spaces and parentheses,
/// so fields are counted from the last `)`.
pub fn proc_pid_stat(text: &str) -> Option<ProcStat> {
    let rest = &text[text.rfind(')')? + 1..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    // f[0] is field 3 (state).
    let field = |n: usize| f.get(n - 3).and_then(|v| v.parse::<u64>().ok());
    Some(ProcStat { ppid: field(4)? as u32, ticks: field(14)? + field(15)?, rss_pages: field(24).unwrap_or(0) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat() {
        let text = "cpu  100 0 50 800 50 0 0 0 0 0\ncpu0 60 0 20 400 20 0 0 0\ncpu1 40 0 30 400 30 0 0 0\nintr 1 2 3\n";
        let (all, cores) = proc_stat(text);
        let all = all.unwrap();
        assert_eq!(all, CpuTimes { busy: 150, total: 1000 });
        assert_eq!(cores.len(), 2);
        let later = CpuTimes { busy: 250, total: 1200 };
        assert!((later.usage_since(&all) - 0.5).abs() < 1e-6);
        assert_eq!(all.usage_since(&all), 0.0);
    }

    #[test]
    fn memory() {
        let m =
            meminfo("MemTotal: 1000 kB\nMemFree: 100 kB\nMemAvailable: 600 kB\nSwapTotal: 50 kB\nSwapFree: 20 kB\n");
        assert_eq!(m, MemInfo { total: 1_024_000, available: 614_400, swap_total: 51_200, swap_free: 20_480 });
        let old = meminfo("MemTotal: 1000 kB\nMemFree: 100 kB\nBuffers: 10 kB\nCached: 90 kB\n");
        assert_eq!(old.available, 200 * 1024);
    }

    #[test]
    fn network_and_disks() {
        let net = "Inter-| head\n face | head\n    lo: 500 1 0 0 0 0 0 0 500 1 0 0 0 0 0 0\n  eth0: 1000 5 0 0 0 0 0 0 200 3 0 0 0 0 0 0\n wlan0: 10 1 0 0 0 0 0 0 20 1 0 0 0 0 0 0\n";
        assert_eq!(net_dev(net), (1010, 220));
        let disks = "   8       0 sda 10 0 100 0 5 0 40 0 0 0 0\n   8       1 sda1 10 0 100 0 5 0 40 0 0 0 0\n   7       0 loop0 1 0 8 0 0 0 0 0 0 0 0\n";
        assert_eq!(diskstats(disks, |n| n == "sda"), (100 * 512, 40 * 512));
    }

    #[test]
    fn process() {
        let text = "1234 (my (odd) prog) S 1 1234 1234 0 -1 4194304 100 0 0 0 70 30 0 0 20 0 3 0 100 1000000 250 18446744073709551615";
        assert_eq!(proc_pid_stat(text), Some(ProcStat { ppid: 1, ticks: 100, rss_pages: 250 }));
        assert_eq!(proc_pid_stat("garbage"), None);
    }
}
