//! Easing curves and animated values driven by `animation.*`.

use neontv_config::schema::Animation;
use neontv_config::types::{Curve, Transition};

/// Longest a spring may run before snapping to its target, in milliseconds.
const SPRING_CAP_MS: f64 = 3000.0;

/// Evaluate a non-spring curve at normalised time `t` in 0–1.
pub fn ease(curve: &Curve, t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    match curve {
        Curve::Linear | Curve::Spring { .. } => t,
        Curve::Steps { count } => {
            let n = f64::from((*count).max(1));
            if t >= 1.0 { 1.0 } else { (t * n).floor() / n }
        }
        Curve::CubicBezier { x1, y1, x2, y2 } => cubic_bezier(*x1, *y1, *x2, *y2, t),
    }
}

fn bezier_coord(a: f64, b: f64, s: f64) -> f64 {
    // Bézier with P0 = 0, P1 = a, P2 = b, P3 = 1.
    let inv = 1.0 - s;
    3.0 * inv * inv * s * a + 3.0 * inv * s * s * b + s * s * s
}

fn bezier_slope(a: f64, b: f64, s: f64) -> f64 {
    let inv = 1.0 - s;
    3.0 * inv * inv * a + 6.0 * inv * s * (b - a) + 3.0 * s * s * (1.0 - b)
}

/// CSS `cubic-bezier(x1, y1, x2, y2)` at time `t`.
pub fn cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, t: f64) -> f64 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    // Solve x(s) = t: Newton first, bisection as a fallback.
    let mut s = t;
    for _ in 0..8 {
        let x = bezier_coord(x1, x2, s) - t;
        if x.abs() < 1e-7 {
            return bezier_coord(y1, y2, s);
        }
        let d = bezier_slope(x1, x2, s);
        if d.abs() < 1e-6 {
            break;
        }
        s -= x / d;
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    s = t;
    for _ in 0..60 {
        let x = bezier_coord(x1, x2, s);
        if (x - t).abs() < 1e-7 {
            break;
        }
        if x < t {
            lo = s;
        } else {
            hi = s;
        }
        s = (lo + hi) / 2.0;
    }
    bezier_coord(y1, y2, s)
}

/// Step response (0 → 1) of a damped spring after `t` seconds.
pub fn spring(stiffness: f64, damping: f64, mass: f64, t: f64) -> f64 {
    if t <= 0.0 {
        return 0.0;
    }
    let (k, c, m) = (stiffness.max(1e-6), damping.max(0.0), mass.max(1e-6));
    let w0 = (k / m).sqrt();
    let zeta = c / (2.0 * (k * m).sqrt());
    if (zeta - 1.0).abs() < 1e-6 {
        1.0 - (-w0 * t).exp() * (1.0 + w0 * t)
    } else if zeta < 1.0 {
        let wd = w0 * (1.0 - zeta * zeta).sqrt();
        1.0 - (-zeta * w0 * t).exp() * ((wd * t).cos() + (zeta * w0 / wd) * (wd * t).sin())
    } else {
        let s = (zeta * zeta - 1.0).sqrt();
        let r1 = -w0 * (zeta - s);
        let r2 = -w0 * (zeta + s);
        1.0 + (r2 * (r1 * t).exp() - r1 * (r2 * t).exp()) / (r1 - r2)
    }
}

/// A resolved transition: curve plus timing, already scaled by
/// `animation.speed` and disabled when `animation.enabled` is false.
#[derive(Clone, Debug, PartialEq)]
pub struct Timing {
    pub curve: Curve,
    pub duration_ms: f64,
    pub delay_ms: f64,
    /// `animation.speed`; springs use it to scale their real-time clock.
    pub speed: f64,
}

impl Timing {
    /// No animation: values jump to their target.
    pub fn instant() -> Self {
        Self { curve: Curve::Linear, duration_ms: 0.0, delay_ms: 0.0, speed: 1.0 }
    }

    pub fn resolve(t: &Transition, anim: &Animation) -> Self {
        if !anim.enabled || !t.enabled {
            return Self::instant();
        }
        let speed = anim.speed.max(0.01);
        let curve = anim.curves.get(&t.curve).cloned().unwrap_or(Curve::Linear);
        Self { curve, duration_ms: f64::from(t.duration_ms) / speed, delay_ms: f64::from(t.delay_ms) / speed, speed }
    }

    fn is_spring(&self) -> bool {
        matches!(self.curve, Curve::Spring { .. })
    }

    /// Progress (may overshoot for springs) and whether it is finished,
    /// `elapsed_ms` after the start.
    pub fn progress(&self, elapsed_ms: f64) -> (f64, bool) {
        let t = elapsed_ms - self.delay_ms;
        if t <= 0.0 {
            return (0.0, self.duration_ms <= 0.0 && !self.is_spring() && t >= 0.0);
        }
        match &self.curve {
            Curve::Spring { stiffness, damping, mass } => {
                if self.duration_ms <= 0.0 {
                    return (1.0, true);
                }
                // Springs run in real time until settled; `animation.speed`
                // scales their clock and `duration_ms` only enables them.
                let secs = t / 1000.0 * self.speed;
                let x = spring(*stiffness, *damping, *mass, secs);
                let dx = (spring(*stiffness, *damping, *mass, secs + 0.001) - x) / 0.001;
                let settled = (x - 1.0).abs() < 0.002 && dx.abs() < 0.02;
                if settled || t * self.speed >= SPRING_CAP_MS { (1.0, true) } else { (x, false) }
            }
            other => {
                if self.duration_ms <= 0.0 {
                    return (1.0, true);
                }
                let n = (t / self.duration_ms).min(1.0);
                (ease(other, n), n >= 1.0)
            }
        }
    }
}

/// A scalar that animates towards a target.
#[derive(Clone, Debug, PartialEq)]
pub struct Animated {
    from: f64,
    to: f64,
    start_ms: f64,
    timing: Timing,
}

impl Animated {
    pub fn new(value: f64) -> Self {
        Self { from: value, to: value, start_ms: 0.0, timing: Timing::instant() }
    }

    pub fn target(&self) -> f64 {
        self.to
    }

    /// Current value.
    pub fn value(&self, now_ms: f64) -> f64 {
        let (p, done) = self.timing.progress(now_ms - self.start_ms);
        if done { self.to } else { self.from + (self.to - self.from) * p }
    }

    pub fn is_done(&self, now_ms: f64) -> bool {
        self.timing.progress(now_ms - self.start_ms).1
    }

    /// Retarget, starting from wherever the value is now.
    pub fn set(&mut self, target: f64, now_ms: f64, timing: Timing) {
        if (target - self.to).abs() < f64::EPSILON {
            return;
        }
        self.from = self.value(now_ms);
        self.to = target;
        self.start_ms = now_ms;
        self.timing = timing;
    }

    /// Jump without animating.
    pub fn snap(&mut self, value: f64) {
        *self = Self::new(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neontv_config::Config;

    #[test]
    fn bezier_matches_known_points() {
        // ease (0.25, 0.1, 0.25, 1.0) at 0.5 ≈ 0.8024
        let v = cubic_bezier(0.25, 0.1, 0.25, 1.0, 0.5);
        assert!((v - 0.8024).abs() < 1e-3, "{v}");
        assert_eq!(cubic_bezier(0.2, 0.0, 0.0, 1.0, 0.0), 0.0);
        assert_eq!(cubic_bezier(0.2, 0.0, 0.0, 1.0, 1.0), 1.0);
        // Linear bezier.
        assert!((cubic_bezier(0.0, 0.0, 1.0, 1.0, 0.3) - 0.3).abs() < 1e-6);
    }

    #[test]
    fn springs_settle() {
        for (k, c) in [(380.0, 18.0), (220.0, 9.0), (100.0, 20.0), (100.0, 40.0)] {
            assert!((spring(k, c, 1.0, 5.0) - 1.0).abs() < 1e-3, "k={k} c={c}");
            assert_eq!(spring(k, c, 1.0, 0.0), 0.0);
        }
        // An underdamped spring overshoots.
        let peak = (1..100).map(|i| spring(220.0, 9.0, 1.0, f64::from(i) / 100.0)).fold(0.0, f64::max);
        assert!(peak > 1.1, "{peak}");
    }

    #[test]
    fn steps_and_linear() {
        assert_eq!(ease(&Curve::Steps { count: 4 }, 0.3), 0.25);
        assert_eq!(ease(&Curve::Steps { count: 4 }, 1.0), 1.0);
        assert_eq!(ease(&Curve::Linear, 0.42), 0.42);
    }

    #[test]
    fn animated_values() {
        let cfg = Config::default();
        let timing = Timing::resolve(&cfg.animation.transitions.page_flip, &cfg.animation);
        assert_eq!(timing.duration_ms, 380.0);
        let mut a = Animated::new(0.0);
        a.set(1.0, 1000.0, timing.clone());
        assert_eq!(a.value(1000.0), 0.0);
        let mid = a.value(1190.0);
        assert!(mid > 0.0 && mid < 1.0);
        assert_eq!(a.value(1380.0), 1.0);
        assert!(a.is_done(1380.0));
        // Retargeting mid-flight starts from the current value.
        a.set(0.0, 1190.0, timing);
        assert!((a.value(1190.0) - mid).abs() < 1e-9);

        let mut off = cfg.animation.clone();
        off.enabled = false;
        let mut b = Animated::new(0.0);
        b.set(5.0, 0.0, Timing::resolve(&cfg.animation.transitions.page_flip, &off));
        assert_eq!(b.value(0.0), 5.0);
    }

    #[test]
    fn spring_transitions_end() {
        let cfg = Config::default();
        let t = Timing::resolve(&cfg.animation.transitions.tile_hover, &cfg.animation);
        assert!(matches!(t.curve, Curve::Spring { .. }));
        let (_, done) = t.progress(100.0);
        assert!(!done);
        let (v, done) = t.progress(SPRING_CAP_MS);
        assert!(done && v == 1.0);
    }
}
