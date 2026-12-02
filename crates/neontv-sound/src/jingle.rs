//! Channel jingles: when a channel's preview card opens, a short melody
//! plays. A channel without its own jingle file gets one generated from its
//! id, so every channel has a recognisable tune of its own: notes from a
//! pentatonic scale, a rhythm and tempo picked by a hash of the id, played
//! on a soft mallet voice over a quiet drone.

/// Sample rate of generated jingles.
pub const RATE: u32 = 44_100;

/// One note: start and length in beats, pitch in semitones from the root.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Note {
    pub beat: f64,
    pub beats: f64,
    pub semitone: i32,
}

/// A generated tune.
#[derive(Clone, Debug, PartialEq)]
pub struct Melody {
    /// Root frequency (Hz).
    pub root: f64,
    pub bpm: f64,
    pub notes: Vec<Note>,
}

impl Melody {
    pub fn seconds(&self) -> f64 {
        let end = self.notes.iter().map(|n| n.beat + n.beats).fold(0.0, f64::max);
        end * 60.0 / self.bpm + 0.9
    }
}

/// FNV-1a, so the same id always gives the same tune.
fn hash(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// The tune for a channel id.
pub fn melody(id: &str) -> Melody {
    let mut h = hash(id);
    let mut next = |n: u64| {
        h ^= h >> 29;
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= h >> 32;
        (h % n.max(1)) as usize
    };
    // Major pentatonic over two octaves.
    const SCALE: [i32; 10] = [0, 2, 4, 7, 9, 12, 14, 16, 19, 21];
    const ROOTS: [f64; 6] = [261.63, 293.66, 329.63, 349.23, 392.0, 440.0];
    const RHYTHMS: [&[f64]; 5] = [
        &[0.5, 0.5, 1.0, 0.5, 0.5, 1.5],
        &[0.75, 0.25, 0.5, 0.5, 1.0, 1.5],
        &[0.5, 0.5, 0.5, 0.5, 1.0, 0.5, 1.5],
        &[1.0, 0.5, 0.5, 1.0, 2.0],
        &[0.25, 0.25, 0.5, 0.5, 0.5, 0.5, 1.5],
    ];
    let root = ROOTS[next(ROOTS.len() as u64)];
    let bpm = 112.0 + next(40) as f64;
    let rhythm = RHYTHMS[next(RHYTHMS.len() as u64)];
    let mut idx = 2 + next(4) as i32;
    let mut beat = 0.0;
    let mut notes = Vec::with_capacity(rhythm.len());
    for (i, &len) in rhythm.iter().enumerate() {
        let last = i + 1 == rhythm.len();
        if last {
            // Resolve on the root or the fifth, an octave up.
            idx = if next(2) == 0 { 5 } else { 3 };
        } else if i > 0 {
            // Mostly steps, sometimes a leap.
            let step = [-2, -1, 1, 1, 2, 3][next(6)];
            idx = (idx + step).clamp(0, SCALE.len() as i32 - 1);
        }
        notes.push(Note { beat, beats: len, semitone: SCALE[idx as usize] });
        beat += len;
    }
    Melody { root, bpm, notes }
}

/// Render a melody to mono samples at [`RATE`], peak about 0.8.
pub fn render(m: &Melody) -> Vec<f32> {
    let total = (m.seconds() * f64::from(RATE)) as usize;
    let mut out = vec![0.0f32; total];
    let spb = 60.0 / m.bpm;
    let rate = f64::from(RATE);
    // A quiet drone of root and fifth under everything.
    for (i, s) in out.iter_mut().enumerate() {
        let t = i as f64 / rate;
        let env = (t / 0.25).min(1.0) * (1.0 - t / (total as f64 / rate)).max(0.0);
        let drone =
            (std::f64::consts::TAU * m.root / 2.0 * t).sin() + 0.6 * (std::f64::consts::TAU * m.root * 0.75 * t).sin();
        *s += (0.05 * env * drone) as f32;
    }
    // Mallet notes: a fundamental with a soft octave and a bright third
    // partial, fast attack, exponential decay.
    for n in &m.notes {
        let f = m.root * 2f64.powf(f64::from(n.semitone) / 12.0);
        let start = (n.beat * spb * rate) as usize;
        let len = ((n.beats * spb + 0.6) * rate) as usize;
        for j in 0..len {
            let Some(s) = out.get_mut(start + j) else { break };
            let t = j as f64 / rate;
            let attack = (t / 0.008).min(1.0);
            let decay = (-t * 3.2).exp();
            let tone = (std::f64::consts::TAU * f * t).sin()
                + 0.35 * (std::f64::consts::TAU * 2.0 * f * t).sin()
                + 0.12 * (std::f64::consts::TAU * 3.0 * f * t).sin() * (-t * 9.0).exp();
            *s += (0.32 * attack * decay * tone) as f32;
        }
    }
    let peak = out.iter().fold(0.0f32, |p, s| p.max(s.abs()));
    if peak > 0.0 {
        let g = 0.8 / peak;
        out.iter_mut().for_each(|s| *s *= g);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_channel_has_its_own_tune() {
        let a = melody("store");
        assert_eq!(a, melody("store"), "the same id gives the same tune");
        let others: Vec<Melody> =
            ["files", "settings", "terminal", "monitor", "visualizer"].iter().map(|i| melody(i)).collect();
        assert!(others.iter().all(|m| *m != a));
        for m in others.iter().chain([&a]) {
            assert!((112.0..152.0).contains(&m.bpm));
            assert!(m.notes.len() >= 5);
            let last = m.notes.last().unwrap();
            assert!(last.semitone == 12 || last.semitone == 7, "ends on the root or fifth");
            assert!((1.5..5.0).contains(&m.seconds()), "{}", m.seconds());
        }
    }

    #[test]
    fn rendering() {
        let m = melody("terminal");
        let s = render(&m);
        assert_eq!(s.len(), (m.seconds() * f64::from(RATE)) as usize);
        let peak = s.iter().fold(0.0f32, |p, x| p.max(x.abs()));
        assert!((0.79..=0.81).contains(&peak), "{peak}");
        // Sound where the first note is, near silence at the very end.
        let first = (0.05 * f64::from(RATE)) as usize;
        assert!(s[first..first + 2000].iter().any(|x| x.abs() > 0.1));
        assert!(s[s.len() - 50..].iter().all(|x| x.abs() < 0.05));
    }
}
