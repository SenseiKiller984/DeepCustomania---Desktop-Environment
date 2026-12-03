//! Touchpad gestures and the custom acceleration curve.
//!
//! Swipes and pinches with three or more fingers belong to the shell
//! (`input.gestures`): when the fingers lift, the direction picks an action
//! from `swipe3` / `swipe4` / `pinch_in` / `pinch_out` (the gamepad action
//! vocabulary). Fewer fingers — two-finger pinches for zooming, hold
//! gestures — go to the application under the pointer through the
//! pointer-gestures protocol.
//!
//! The `custom` acceleration profile multiplies unaccelerated motion by a
//! factor read off `input.pointer.accel_curve` at the hand's speed.

use crate::state::Neon;
use serde_json::json;
use smithay::input::pointer::{
    GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
    GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent,
};
use smithay::utils::{Logical, Point, SERIAL_COUNTER};

/// Fingers from which a swipe or pinch is the shell's.
pub const SHELL_FINGERS: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Swipe,
    Pinch,
    Hold,
}

/// A gesture in progress.
#[derive(Clone, Debug)]
pub struct Active {
    pub kind: Kind,
    pub fingers: u32,
    pub dx: f64,
    pub dy: f64,
    pub scale: f64,
    /// The shell handles it (else it goes to the client).
    pub shell: bool,
}

/// The direction of a swipe that travelled far enough: `left`, `right`,
/// `up` or `down` (the dominant axis).
pub fn swipe_direction(dx: f64, dy: f64, threshold: f64) -> Option<&'static str> {
    if dx.hypot(dy) < threshold {
        return None;
    }
    Some(if dx.abs() >= dy.abs() {
        if dx < 0.0 { "left" } else { "right" }
    } else if dy < 0.0 {
        "up"
    } else {
        "down"
    })
}

/// `in` or `out` for a pinch that changed size enough.
pub fn pinch_direction(scale: f64) -> Option<&'static str> {
    if scale < 0.75 {
        Some("in")
    } else if scale > 1.33 {
        Some("out")
    } else {
        None
    }
}

/// The factor of the custom acceleration curve at hand speed `v`: straight
/// lines between the points, flat beyond the ends.
pub fn curve_factor(curve: &[[f64; 2]], v: f64) -> f64 {
    let Some(first) = curve.first() else { return 1.0 };
    if v <= first[0] {
        return first[1];
    }
    for w in curve.windows(2) {
        let ([v0, f0], [v1, f1]) = (w[0], w[1]);
        if v <= v1 {
            let t = if v1 > v0 { (v - v0) / (v1 - v0) } else { 1.0 };
            return f0 + (f1 - f0) * t;
        }
    }
    curve.last().map_or(1.0, |p| p[1])
}

impl Neon {
    /// The configured action for a finished gesture ("" for none).
    pub fn gesture_action(&self, kind: Kind, fingers: u32, direction: &str) -> String {
        let g = &self.cfg.input.gestures;
        match kind {
            Kind::Swipe => {
                let set = if fingers >= 4 { &g.swipe4 } else { &g.swipe3 };
                match direction {
                    "left" => set.left.clone(),
                    "right" => set.right.clone(),
                    "up" => set.up.clone(),
                    "down" => set.down.clone(),
                    _ => String::new(),
                }
            }
            Kind::Pinch => match direction {
                "in" => g.pinch_in.clone(),
                "out" => g.pinch_out.clone(),
                _ => String::new(),
            },
            Kind::Hold => String::new(),
        }
    }

    pub fn gesture_begin(&mut self, kind: Kind, fingers: u32, time: u32) {
        self.activity();
        let shell = self.cfg.input.gestures.enabled && kind != Kind::Hold && fingers >= SHELL_FINGERS && !self.modal();
        self.gesture = Some(Active { kind, fingers, dx: 0.0, dy: 0.0, scale: 1.0, shell });
        if shell {
            return;
        }
        let pointer = self.seat.get_pointer().expect("pointer");
        let serial = SERIAL_COUNTER.next_serial();
        match kind {
            Kind::Swipe => pointer.gesture_swipe_begin(self, &GestureSwipeBeginEvent { serial, time, fingers }),
            Kind::Pinch => pointer.gesture_pinch_begin(self, &GesturePinchBeginEvent { serial, time, fingers }),
            Kind::Hold => pointer.gesture_hold_begin(self, &GestureHoldBeginEvent { serial, time, fingers }),
        }
    }

    pub fn gesture_update(&mut self, delta: Point<f64, Logical>, scale: f64, rotation: f64, time: u32) {
        let Some(g) = &mut self.gesture else { return };
        g.dx += delta.x;
        g.dy += delta.y;
        g.scale = scale;
        if g.shell {
            return;
        }
        let kind = g.kind;
        let pointer = self.seat.get_pointer().expect("pointer");
        match kind {
            Kind::Swipe => pointer.gesture_swipe_update(self, &GestureSwipeUpdateEvent { time, delta }),
            Kind::Pinch => {
                pointer.gesture_pinch_update(self, &GesturePinchUpdateEvent { time, delta, scale, rotation })
            }
            Kind::Hold => {}
        }
    }

    pub fn gesture_end(&mut self, cancelled: bool, time: u32) {
        let Some(g) = self.gesture.take() else { return };
        if !g.shell {
            let pointer = self.seat.get_pointer().expect("pointer");
            let serial = SERIAL_COUNTER.next_serial();
            match g.kind {
                Kind::Swipe => pointer.gesture_swipe_end(self, &GestureSwipeEndEvent { serial, time, cancelled }),
                Kind::Pinch => pointer.gesture_pinch_end(self, &GesturePinchEndEvent { serial, time, cancelled }),
                Kind::Hold => pointer.gesture_hold_end(self, &GestureHoldEndEvent { serial, time, cancelled }),
            }
            return;
        }
        if cancelled {
            return;
        }
        let dir = match g.kind {
            Kind::Swipe => swipe_direction(g.dx, g.dy, self.cfg.input.gestures.threshold),
            Kind::Pinch => pinch_direction(g.scale),
            Kind::Hold => None,
        };
        let Some(dir) = dir else { return };
        let action = self.gesture_action(g.kind, g.fingers, dir);
        let kind = match g.kind {
            Kind::Swipe => "swipe",
            Kind::Pinch => "pinch",
            Kind::Hold => "hold",
        };
        self.ipc.emit("input.gesture", json!({"kind": kind, "fingers": g.fingers, "direction": dir, "action": action}));
        if !action.is_empty() {
            let source = format!("gesture:{kind}{}", g.fingers);
            self.run_pad_action(&source, &action, true);
            self.run_pad_action(&source, &action, false);
        }
    }

    /// Relative motion through the custom curve, when its profile is on.
    pub fn accelerate(
        &mut self,
        touchpad: bool,
        delta: Point<f64, Logical>,
        unaccel: Point<f64, Logical>,
        time_usec: u64,
    ) -> Point<f64, Logical> {
        use neontv_config::schema::AccelProfile;
        let (profile, speed) = if touchpad {
            (self.cfg.input.touchpad.accel_profile, self.cfg.input.touchpad.speed)
        } else {
            (self.cfg.input.pointer.accel_profile, self.cfg.input.pointer.speed)
        };
        let last = std::mem::replace(&mut self.last_motion_usec, time_usec);
        if profile != AccelProfile::Custom {
            return delta;
        }
        let dt_ms = (time_usec.saturating_sub(last) as f64 / 1000.0).clamp(1.0, 50.0);
        let v = unaccel.x.hypot(unaccel.y) / dt_ms;
        // The speed setting scales the whole curve (−1 halves, +1 doubles).
        let k = curve_factor(&self.cfg.input.pointer.accel_curve, v) * 2f64.powf(speed.clamp(-1.0, 1.0));
        (unaccel.x * k, unaccel.y * k).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directions() {
        assert_eq!(swipe_direction(-80.0, 10.0, 60.0), Some("left"));
        assert_eq!(swipe_direction(70.0, -20.0, 60.0), Some("right"));
        assert_eq!(swipe_direction(5.0, -90.0, 60.0), Some("up"));
        assert_eq!(swipe_direction(0.0, 61.0, 60.0), Some("down"));
        assert_eq!(swipe_direction(30.0, 30.0, 60.0), None, "not far enough");
        assert_eq!(pinch_direction(0.6), Some("in"));
        assert_eq!(pinch_direction(1.5), Some("out"));
        assert_eq!(pinch_direction(1.1), None);
    }

    #[test]
    fn curves() {
        let c = [[0.0, 1.0], [1.0, 2.0], [3.0, 3.0]];
        assert_eq!(curve_factor(&c, 0.0), 1.0);
        assert_eq!(curve_factor(&c, 0.5), 1.5);
        assert_eq!(curve_factor(&c, 2.0), 2.5);
        assert_eq!(curve_factor(&c, 10.0), 3.0, "flat beyond the end");
        assert_eq!(curve_factor(&[], 2.0), 1.0);
    }
}
