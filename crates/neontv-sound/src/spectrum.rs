//! The Audio Visualizer feed: capture what the system plays (through a
//! configurable command such as `parec` on the default monitor source) and
//! turn it into a few log-spaced spectrum bands.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

/// A Hann-windowed FFT whose power is summed over log-spaced bands, with
/// fast attack and slow decay so bars move smoothly.
#[derive(Debug)]
pub struct Analyzer {
    /// Bin range of each band.
    edges: Vec<(usize, usize)>,
    window: Vec<f32>,
    block: usize,
    buf: Vec<f32>,
    levels: Vec<f32>,
}

/// Lowest and highest band edge in Hz.
const LOW_HZ: f32 = 50.0;
const HIGH_HZ: f32 = 9000.0;

/// In-place iterative radix-2 FFT (`re.len()` must be a power of two).
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = -std::f32::consts::TAU / len as f32;
        let (wr, wi) = (ang.cos(), ang.sin());
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0f32, 0.0f32);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[b] * cr - im[b] * ci, re[b] * ci + im[b] * cr);
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                (cr, ci) = (cr * wr - ci * wi, cr * wi + ci * wr);
            }
        }
        len <<= 1;
    }
}

impl Analyzer {
    pub fn new(rate: u32, bands: usize, block: usize) -> Self {
        let rate = rate.max(8000) as f32;
        let bands = bands.clamp(1, 128);
        let block = block.max(64).next_power_of_two();
        let high = HIGH_HZ.min(rate * 0.45);
        let bin = |f: f32| ((f * block as f32 / rate).round() as usize).clamp(1, block / 2);
        let edges = (0..bands)
            .map(|i| {
                let f = |t: f32| LOW_HZ * (high / LOW_HZ).powf(t);
                let lo = bin(f(i as f32 / bands as f32));
                let hi = bin(f((i + 1) as f32 / bands as f32)).max(lo + 1);
                (lo, hi)
            })
            .collect();
        let window =
            (0..block).map(|n| 0.5 - 0.5 * (std::f32::consts::TAU * n as f32 / (block - 1) as f32).cos()).collect();
        Self { edges, window, block, buf: Vec::with_capacity(block), levels: vec![0.0; bands] }
    }

    pub fn bands(&self) -> usize {
        self.edges.len()
    }

    /// Feed samples; returns the spectrum (0–1 per band) each time a block
    /// completes. Blocks overlap by half.
    pub fn push(&mut self, samples: &[i16]) -> Option<Vec<f32>> {
        let mut out = None;
        for s in samples {
            self.buf.push(f32::from(*s) / 32768.0);
            if self.buf.len() == self.block {
                out = Some(self.analyze());
                self.buf.drain(..self.block / 2);
            }
        }
        out
    }

    fn analyze(&mut self) -> Vec<f32> {
        let n = self.block;
        let mut re: Vec<f32> = self.buf.iter().zip(&self.window).map(|(x, w)| x * w).collect();
        let mut im = vec![0.0; n];
        fft(&mut re, &mut im);
        for (band, (lo, hi)) in self.edges.iter().enumerate() {
            let power: f32 = (*lo..(*hi).min(n / 2)).map(|k| re[k] * re[k] + im[k] * im[k]).sum();
            // A full-scale sine peaks at N/4 through a Hann window, its
            // main lobe holding ~1.5× the peak's power.
            let amp = (power / 1.5).sqrt() * 4.0 / n as f32;
            let db = 20.0 * (amp + 1e-9).log10();
            let level = ((db + 66.0) / 60.0).clamp(0.0, 1.0);
            let prev = self.levels[band];
            self.levels[band] = if level > prev { level } else { prev * 0.8 + level * 0.2 };
        }
        self.levels.clone()
    }
}

/// A running capture command and the latest spectrum it produced.
#[derive(Debug)]
pub struct Capture {
    child: Child,
    latest: Arc<Mutex<Option<Vec<f32>>>>,
}

impl Capture {
    /// Start `command` (with `{rate}` substituted); it must write signed
    /// 16-bit little-endian mono PCM to stdout.
    pub fn start(command: &[String], rate: u32, bands: usize) -> std::io::Result<Self> {
        let argv: Vec<String> = command.iter().map(|a| a.replace("{rate}", &rate.to_string())).collect();
        let (prog, args) = argv
            .split_first()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty capture command"))?;
        let mut child =
            Command::new(prog).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let mut out = child.stdout.take().expect("piped stdout");
        let latest = Arc::new(Mutex::new(None));
        let sink = latest.clone();
        // ~23 ms blocks at 22 kHz.
        let mut analyzer = Analyzer::new(rate, bands, (rate as usize / 43).next_power_of_two());
        std::thread::Builder::new().name("visualizer".into()).spawn(move || {
            let mut bytes = [0u8; 4096];
            let mut carry: Option<u8> = None;
            let mut samples = Vec::with_capacity(2048);
            loop {
                let n = match out.read(&mut bytes) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                samples.clear();
                let mut data = &bytes[..n];
                if let Some(lo) = carry.take() {
                    samples.push(i16::from_le_bytes([lo, data[0]]));
                    data = &data[1..];
                }
                let mut chunks = data.chunks_exact(2);
                samples.extend(chunks.by_ref().map(|c| i16::from_le_bytes([c[0], c[1]])));
                carry = chunks.remainder().first().copied();
                if let Some(spectrum) = analyzer.push(&samples) {
                    *sink.lock().expect("not poisoned") = Some(spectrum);
                }
            }
        })?;
        Ok(Self { child, latest })
    }

    /// The newest spectrum since the last call.
    pub fn take(&self) -> Option<Vec<f32>> {
        self.latest.lock().expect("not poisoned").take()
    }

    /// The command is still running.
    pub fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, rate: u32, n: usize, amp: f32) -> Vec<i16> {
        (0..n).map(|i| ((std::f32::consts::TAU * freq * i as f32 / rate as f32).sin() * amp * 32000.0) as i16).collect()
    }

    #[test]
    fn a_tone_lights_its_band() {
        let rate = 22050;
        let mut a = Analyzer::new(rate, 16, 1024);
        assert_eq!(a.bands(), 16);
        assert!(a.push(&sine(1000.0, rate, 500, 1.0)).is_none(), "half a block");
        let s = a.push(&sine(1000.0, rate, 4096, 0.25)).unwrap();
        let peak = s.iter().enumerate().max_by(|x, y| x.1.total_cmp(y.1)).unwrap().0;
        // Bands run 50 Hz → 9 kHz log-spaced; find the one holding 1 kHz.
        let edge = |t: f32| LOW_HZ * (HIGH_HZ / LOW_HZ).powf(t);
        let expected =
            (0..16).find(|i| edge(*i as f32 / 16.0) <= 1000.0 && 1000.0 < edge((*i + 1) as f32 / 16.0)).unwrap();
        assert!(peak.abs_diff(expected) <= 1, "peak band {peak}, expected {expected}");
        assert!(s[peak] > 0.8 && s[peak] < 1.0, "-12 dB is below full scale: {}", s[peak]);
        assert!(s[0] < s[peak] * 0.6 && s[15] < s[peak] * 0.6);

        // Silence decays smoothly rather than dropping to zero.
        let quiet = a.push(&vec![0; 2048]).unwrap();
        assert!(quiet[peak] > 0.3 && quiet[peak] < s[peak], "{} vs {}", quiet[peak], s[peak]);
    }

    #[test]
    fn capture_reads_a_command() {
        // Two blocks of a loud square-ish wave from a shell one-liner.
        let cmd: Vec<String> = ["sh", "-c", "head -c 8192 /dev/urandom"].iter().map(|s| (*s).to_owned()).collect();
        let mut c = Capture::start(&cmd, 22050, 8).unwrap();
        let mut got = None;
        for _ in 0..100 {
            if let Some(s) = c.take() {
                got = Some(s);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let s = got.expect("a spectrum from noise");
        assert_eq!(s.len(), 8);
        assert!(s.iter().all(|v| (0.0..=1.0).contains(v)));
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!c.running(), "head exits after 8 KiB");
        assert!(Capture::start(&["neontv-no-such-capture-tool".to_owned()], 22050, 8).is_err());
    }
}
