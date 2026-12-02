//! Gamepads drive the pointer: a stick moves it (deadzone, response curve,
//! speed from `cursor.gamepad`), another stick scrolls, and buttons run
//! actions (`click`, `back`, `home`, `page_next`, `call:<method>`…).

use crate::input::KeyAction;
use crate::state::Neon;
use gilrs::{Axis, Button, EventType, GamepadId, Gilrs};
use neontv_config::schema::Stick;
use neontv_grid::{Dir, View};
use smithay::backend::input::{AxisSource, ButtonState};
use smithay::input::pointer::AxisFrame;
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use std::time::{Duration, Instant};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// Poll rate while a pad is connected, and the hotplug check otherwise.
const ACTIVE_POLL: Duration = Duration::from_millis(8);
const IDLE_POLL: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct Gamepad {
    gilrs: Option<Gilrs>,
    tried: bool,
    active: Option<GamepadId>,
    last: Option<Instant>,
    /// Sub-pixel scroll and page-flip accumulators.
    scroll: f64,
    /// Which pointer button each held gamepad button pressed.
    held: Vec<(Button, u32)>,
    /// The same for other controllers' buttons, by name.
    held_named: Vec<(String, u32)>,
}

impl std::fmt::Debug for Gamepad {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gamepad").field("available", &self.gilrs.is_some()).field("active", &self.active).finish()
    }
}

/// Configuration name of a button.
pub fn button_name(b: Button) -> Option<&'static str> {
    Some(match b {
        Button::South => "south",
        Button::East => "east",
        Button::North => "north",
        Button::West => "west",
        Button::Start => "start",
        Button::Select => "select",
        Button::Mode => "mode",
        Button::LeftTrigger => "left_bumper",
        Button::RightTrigger => "right_bumper",
        Button::LeftTrigger2 => "left_trigger",
        Button::RightTrigger2 => "right_trigger",
        Button::LeftThumb => "left_thumb",
        Button::RightThumb => "right_thumb",
        Button::DPadUp => "dpad_up",
        Button::DPadDown => "dpad_down",
        Button::DPadLeft => "dpad_left",
        Button::DPadRight => "dpad_right",
        _ => return None,
    })
}

/// Pointer velocity (logical px/s) for a stick position: radial deadzone,
/// then `|v|^acceleration` scaled to `speed`.
pub fn stick_velocity(x: f64, y: f64, deadzone: f64, acceleration: f64, speed: f64) -> (f64, f64) {
    let mag = (x * x + y * y).sqrt();
    let dz = deadzone.clamp(0.0, 0.9);
    if mag <= dz || mag == 0.0 {
        return (0.0, 0.0);
    }
    let t = ((mag.min(1.0) - dz) / (1.0 - dz)).clamp(0.0, 1.0).powf(acceleration.clamp(0.2, 5.0));
    (x / mag * t * speed, y / mag * t * speed)
}

/// What a button does.
#[derive(Clone, Debug, PartialEq)]
pub enum PadAction {
    Pointer(u32),
    Key(KeyAction),
    Call(String),
}

pub fn parse_action(action: &str) -> Option<PadAction> {
    Some(match action {
        "click" => PadAction::Pointer(BTN_LEFT),
        "secondary_click" => PadAction::Pointer(BTN_RIGHT),
        "middle_click" => PadAction::Pointer(BTN_MIDDLE),
        "back" => PadAction::Key(KeyAction::Back),
        "home" => PadAction::Key(KeyAction::Home),
        "page_prev" => PadAction::Key(KeyAction::Page(-1)),
        "page_next" => PadAction::Key(KeyAction::Page(1)),
        "up" => PadAction::Key(KeyAction::Nav(Dir::Up)),
        "down" => PadAction::Key(KeyAction::Nav(Dir::Down)),
        "left" => PadAction::Key(KeyAction::Nav(Dir::Left)),
        "right" => PadAction::Key(KeyAction::Nav(Dir::Right)),
        "activate" => PadAction::Key(KeyAction::Activate),
        "mode_cycle" => PadAction::Call("mode.cycle".into()),
        "keyboard" => PadAction::Call("keys.toggle".into()),
        other => PadAction::Call(other.strip_prefix("call:")?.trim().to_owned()),
    })
}

/// Start polling gamepads.
pub fn start(handle: &LoopHandle<'static, Neon>) -> anyhow::Result<()> {
    handle
        .insert_source(Timer::immediate(), |_, _, neon: &mut Neon| TimeoutAction::ToDuration(neon.poll_gamepad()))
        .map_err(|e| anyhow::anyhow!("cannot start gamepad polling: {e}"))?;
    Ok(())
}

impl Neon {
    /// Handle pad events and move the pointer; returns when to poll again.
    pub fn poll_gamepad(&mut self) -> Duration {
        let cfg = self.cfg.cursor.gamepad.clone();
        if !cfg.enabled {
            self.gamepad.active = None;
            return IDLE_POLL;
        }
        if !self.gamepad.tried {
            self.gamepad.tried = true;
            match Gilrs::new() {
                Ok(g) => self.gamepad.gilrs = Some(g),
                Err(e) => tracing::info!("gamepads unavailable: {e}"),
            }
        }
        let Some(gilrs) = self.gamepad.gilrs.as_mut() else { return IDLE_POLL };
        let mut events = Vec::new();
        while let Some(ev) = gilrs.next_event() {
            events.push((ev.id, ev.event));
        }
        let wanted = |name: &str| cfg.device == "auto" || name.to_lowercase().contains(&cfg.device.to_lowercase());
        // Pick (or drop) the pad that drives the pointer.
        if self.gamepad.active.is_none_or(|id| gilrs.connected_gamepad(id).is_none()) {
            self.gamepad.active = gilrs.gamepads().find(|(_, g)| wanted(g.name())).map(|(id, g)| {
                tracing::info!("gamepad: {}", g.name());
                id
            });
        }
        let active = self.gamepad.active;
        let now = Instant::now();
        let dt = self.gamepad.last.map_or(0.0, |t| now.duration_since(t).as_secs_f64()).min(0.1);
        self.gamepad.last = Some(now);
        let (motion, scroll) = match active.and_then(|id| gilrs.connected_gamepad(id)) {
            Some(pad) => {
                let stick = |s: Stick| match s {
                    Stick::Left => (pad.value(Axis::LeftStickX), pad.value(Axis::LeftStickY)),
                    Stick::Right => (pad.value(Axis::RightStickX), pad.value(Axis::RightStickY)),
                };
                let (mx, my) = stick(cfg.stick);
                let (_, sy) = stick(cfg.scroll_stick);
                // Stick Y is positive up; screen Y grows down.
                let v = stick_velocity(f64::from(mx), -f64::from(my), cfg.deadzone, cfg.acceleration, cfg.speed);
                let s = if cfg.scroll_stick != cfg.stick && f64::from(sy).abs() > cfg.deadzone {
                    -f64::from(sy)
                } else {
                    0.0
                };
                (v, s)
            }
            None => ((0.0, 0.0), 0.0),
        };
        let connected = active.is_some();

        for (id, ev) in events {
            if Some(id) != active {
                continue;
            }
            match ev {
                EventType::ButtonPressed(b, _) => self.pad_button(b, true),
                EventType::ButtonReleased(b, _) => self.pad_button(b, false),
                EventType::Disconnected => {
                    tracing::info!("gamepad disconnected");
                    self.gamepad.active = None;
                }
                _ => {}
            }
        }
        if motion != (0.0, 0.0) && dt > 0.0 {
            let p = self.pointer_location;
            let to = (p.x + motion.0 * dt, p.y + motion.1 * dt);
            self.keys.last_input = crate::keys::InputKind::Couch;
            self.pointer_motion_to(to.into(), self.now() as u32);
        }
        if scroll != 0.0 && dt > 0.0 {
            self.pad_scroll(scroll * dt);
        }
        if connected { ACTIVE_POLL } else { IDLE_POLL }
    }

    fn pad_button(&mut self, b: Button, pressed: bool) {
        self.keys.last_input = crate::keys::InputKind::Couch;
        let time = self.now() as u32;
        if !pressed {
            if let Some(i) = self.gamepad.held.iter().position(|(h, _)| *h == b) {
                let (_, code) = self.gamepad.held.remove(i);
                self.pointer_button(code, ButtonState::Released, time);
            }
            return;
        }
        let Some(name) = button_name(b) else { return };
        let Some(action) = self.cfg.cursor.gamepad.buttons.get(name).cloned() else { return };
        match parse_action(&action) {
            Some(PadAction::Pointer(code)) => {
                self.gamepad.held.push((b, code));
                self.pointer_button(code, ButtonState::Pressed, time);
            }
            Some(PadAction::Key(k)) => self.run_key_action(k),
            Some(PadAction::Call(method)) => self.invoke(&method, serde_json::Value::Null),
            None => tracing::warn!("gamepad button {name}: unknown action {action:?}"),
        }
    }

    /// Whether a gamepad is driving the pointer.
    pub fn gamepad_connected(&self) -> bool {
        self.gamepad.active.is_some()
    }

    /// Run a gamepad-style action for any controller (`source` names the
    /// button, so pointer buttons are released by the same one).
    pub fn run_pad_action(&mut self, source: &str, action: &str, pressed: bool) {
        let time = self.now() as u32;
        if !pressed {
            if let Some(i) = self.gamepad.held_named.iter().position(|(h, _)| h == source) {
                let (_, code) = self.gamepad.held_named.remove(i);
                self.pointer_button(code, ButtonState::Released, time);
            }
            return;
        }
        if action.is_empty() {
            return;
        }
        match parse_action(action) {
            Some(PadAction::Pointer(code)) => {
                self.gamepad.held_named.push((source.to_owned(), code));
                self.pointer_button(code, ButtonState::Pressed, time);
            }
            Some(PadAction::Key(k)) => self.run_key_action(k),
            Some(PadAction::Call(method)) => self.invoke(&method, serde_json::Value::Null),
            None => tracing::warn!("{source}: unknown action {action:?}"),
        }
    }

    /// Scroll by `amount` stick-seconds: flips pages on the grid, scrolls
    /// the focused client otherwise.
    fn pad_scroll(&mut self, amount: f64) {
        let now = self.now();
        if matches!(self.grid.view(), View::Grid) {
            self.gamepad.scroll += amount;
            if self.gamepad.scroll.abs() >= 0.5 {
                self.grid.flip(if self.gamepad.scroll > 0.0 { 1 } else { -1 }, now);
                self.gamepad.scroll = 0.0;
                self.dirty = true;
            }
            return;
        }
        let px = amount * 1200.0 * self.cfg.input.pointer.scroll_factor;
        let pointer = self.seat.get_pointer().expect("pointer");
        let frame = AxisFrame::new(now as u32)
            .source(AxisSource::Continuous)
            .value(smithay::backend::input::Axis::Vertical, px);
        pointer.axis(self, frame);
        pointer.frame(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stick_curve() {
        assert_eq!(stick_velocity(0.1, 0.0, 0.15, 2.0, 1000.0), (0.0, 0.0));
        let (x, y) = stick_velocity(1.0, 0.0, 0.15, 2.0, 1000.0);
        assert!((x - 1000.0).abs() < 1e-9 && y == 0.0);
        // Half-way past the deadzone with a square curve: a quarter speed.
        let half = 0.15 + 0.85 / 2.0;
        let (x, _) = stick_velocity(half, 0.0, 0.15, 2.0, 1000.0);
        assert!((x - 250.0).abs() < 1e-6);
        // Direction is kept on diagonals and over-range input is clamped.
        let (x, y) = stick_velocity(1.0, 1.0, 0.0, 1.0, 100.0);
        assert!((x - y).abs() < 1e-9 && (x * x + y * y).sqrt() <= 100.0 + 1e-9);
    }

    #[test]
    fn actions() {
        assert_eq!(parse_action("click"), Some(PadAction::Pointer(BTN_LEFT)));
        assert_eq!(parse_action("page_next"), Some(PadAction::Key(KeyAction::Page(1))));
        assert_eq!(parse_action("mode_cycle"), Some(PadAction::Call("mode.cycle".into())));
        assert_eq!(parse_action("call: grid.home"), Some(PadAction::Call("grid.home".into())));
        assert_eq!(parse_action("dance"), None);
        assert_eq!(button_name(Button::LeftTrigger), Some("left_bumper"));
        assert_eq!(button_name(Button::LeftTrigger2), Some("left_trigger"));
        // Every default binding parses.
        for (b, a) in neontv_config::Config::default().cursor.gamepad.buttons {
            assert!(parse_action(&a).is_some(), "{b} = {a}");
        }
    }
}
