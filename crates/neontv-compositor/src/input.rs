//! Input routing: the grid when no channel is open, the focused channel's
//! windows otherwise, with hotkeys intercepted first.

use crate::hotkeys::{Match, Mods, keysym_name};
use crate::state::Neon;
use neontv_config::schema::Binding;
use neontv_grid::{Action, Dir, Side, Target, View};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent, KeyState, KeyboardKeyEvent,
    PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
};
use smithay::input::keyboard::{FilterResult, Keycode};
use smithay::input::pointer::{AxisFrame, ButtonEvent, MotionEvent};
use smithay::utils::{Logical, Point, SERIAL_COUNTER};

pub const BTN_LEFT: u32 = 0x110;

/// What a key press turned into.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyAction {
    None,
    Binding(Box<Binding>),
    Nav(Dir),
    Activate,
    Back,
    Page(i32),
    Home,
    /// Ctrl+Alt+F<n>: switch virtual terminal (udev backend).
    Vt(i32),
    /// Typing at the Bare Bones console prompt.
    Console(crate::console::ConsoleKey),
}

impl Neon {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        match event {
            InputEvent::Keyboard { event } => self.key(event.key_code(), event.state(), event.time_msec()),
            InputEvent::PointerMotion { event } => {
                self.pointer_relative(event.delta(), event.delta_unaccel(), event.time());
            }
            InputEvent::PointerMotionAbsolute { event } => {
                let size = self.output_size();
                let pos = event.position_transformed(size);
                self.pointer_motion_to(pos, event.time_msec());
            }
            InputEvent::PointerButton { event } => {
                self.pointer_button(event.button_code(), event.state(), event.time_msec())
            }
            InputEvent::PointerAxis { event } => self.pointer_axis::<I>(&event),
            InputEvent::DeviceAdded { device } => self.tablet_device(&device, true),
            InputEvent::DeviceRemoved { device } => self.tablet_device(&device, false),
            InputEvent::TabletToolProximity { event } => self.tablet_proximity::<I>(&event),
            InputEvent::TabletToolAxis { event } => self.tablet_axis::<I>(&event),
            InputEvent::TabletToolTip { event } => self.tablet_tip::<I>(&event),
            InputEvent::TabletToolButton { event } => self.tablet_button::<I>(&event),
            _ => {}
        }
    }

    pub fn pointer_motion_to(&mut self, pos: Point<f64, Logical>, time: u32) {
        self.activity();
        let pos = self.clamp_to_screens(pos);
        self.pointer_location = pos;
        // Crossing onto or off an extended screen moves the keyboard too.
        let screen = self.screen_at(pos).map(|s| s.name.clone());
        if screen != self.active_screen {
            self.active_screen = screen;
            self.update_focus();
        }
        let now = self.now();
        self.grid.pointer(neontv_grid::Point::new(pos.x, pos.y), now);
        let under = self.surface_under(pos);
        let pointer = self.seat.get_pointer().expect("pointer");
        pointer.motion(self, under, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(self);
        self.announce_hover();
        self.dirty = true;
    }

    /// Emit `grid.hover` when the pointer or selection moves onto a new
    /// target (the sound service plays its cue).
    pub fn announce_hover(&mut self) {
        let target = self.grid.hover().or(self.grid.selection());
        if target == self.hover_announced {
            return;
        }
        self.hover_announced = target;
        if let Some(t) = target {
            let channel = match t {
                neontv_grid::Target::Tile { page, slot } => self.grid.channels.at(page, slot).map(|c| c.id.clone()),
                _ => None,
            };
            self.ipc.emit("grid.hover", serde_json::json!({"target": t, "channel": channel}));
        }
    }

    pub fn pointer_button(&mut self, button: u32, state: ButtonState, time: u32) {
        self.activity();
        let pointer = self.seat.get_pointer().expect("pointer");
        let serial = SERIAL_COUNTER.next_serial();
        let now = self.now();
        let pos = self.pointer_location;
        if state == ButtonState::Pressed && !pointer.is_grabbed() && !self.modal() {
            let target = self.grid.target_at(neontv_grid::Point::new(pos.x, pos.y));
            let in_grid = matches!(self.grid.view(), View::Grid) || self.grid.zooming(now);
            if in_grid {
                if button == BTN_LEFT
                    && let Some(t) = target
                {
                    let action = self.grid.activate(t, now);
                    self.perform(action);
                }
                self.dirty = true;
                return;
            }
            if target == Some(Target::Back) {
                self.perform(Action::Back);
                return;
            }
            // Clicking an overlay raises it.
            if let Some((surface, _)) = self.surface_under(pos)
                && let Some(id) = self.window_id_for_surface(&surface)
            {
                self.grid.channels.raise(id);
                self.update_focus();
            }
        }
        pointer.button(self, &ButtonEvent { button, state, serial, time });
        pointer.frame(self);
        self.dirty = true;
    }

    fn pointer_axis<I: InputBackend>(&mut self, event: &I::PointerAxisEvent) {
        self.activity();
        let source = event.source();
        let v = event
            .amount(Axis::Vertical)
            .unwrap_or_else(|| event.amount_v120(Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.0);
        let h = event
            .amount(Axis::Horizontal)
            .unwrap_or_else(|| event.amount_v120(Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.0);
        let now = self.now();
        if matches!(self.grid.view(), View::Grid) && !self.modal() {
            // Scrolling flips pages on the grid.
            let delta = if v.abs() >= h.abs() { v } else { h };
            if delta.abs() > 0.5 {
                self.grid.flip(if delta > 0.0 { 1 } else { -1 }, now);
                self.dirty = true;
            }
            return;
        }
        let factor = self.cfg.input.pointer.scroll_factor;
        let mut frame = AxisFrame::new(event.time_msec()).source(source);
        if h != 0.0 {
            frame = frame.value(Axis::Horizontal, h * factor);
            if let Some(d) = event.amount_v120(Axis::Horizontal) {
                frame = frame.v120(Axis::Horizontal, d as i32);
            }
        }
        if v != 0.0 {
            frame = frame.value(Axis::Vertical, v * factor);
            if let Some(d) = event.amount_v120(Axis::Vertical) {
                frame = frame.v120(Axis::Vertical, d as i32);
            }
        }
        if source == AxisSource::Finger {
            if event.amount(Axis::Horizontal) == Some(0.0) {
                frame = frame.stop(Axis::Horizontal);
            }
            if event.amount(Axis::Vertical) == Some(0.0) {
                frame = frame.stop(Axis::Vertical);
            }
        }
        let pointer = self.seat.get_pointer().expect("pointer");
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    pub fn key(&mut self, keycode: Keycode, state: KeyState, time: u32) {
        self.activity();
        let keyboard = self.seat.get_keyboard().expect("keyboard");
        let client_focus = keyboard.current_focus().is_some();
        let serial = SERIAL_COUNTER.next_serial();
        let action = keyboard.input::<KeyAction, _>(self, keycode, state, serial, time, |neon, mods, handle| {
            let code = handle.raw_code();
            if state == KeyState::Released {
                return if neon.suppressed_keys.remove(&code) {
                    FilterResult::Intercept(KeyAction::None)
                } else {
                    FilterResult::Forward
                };
            }
            let modified = keysym_name(handle.modified_sym());
            if let Some(n) = modified.strip_prefix("xf86switch_vt_").and_then(|n| n.parse::<i32>().ok()) {
                neon.suppressed_keys.insert(code);
                return FilterResult::Intercept(KeyAction::Vt(n));
            }
            // Locked or prompting: only the locker or the prompt gets keys.
            // Clients that inhibit shortcuts (games, VMs) get every key
            // while focused.
            {
                use smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitorSeat;
                if neon.modal() || neon.seat.keyboard_shortcuts_inhibited() {
                    return FilterResult::Forward;
                }
            }
            let syms: Vec<String> = handle.raw_syms().iter().map(|s| keysym_name(*s)).collect();
            let now = neon.now();
            let mode = neon.cfg.general.mode.clone();
            match neon.hotkeys.press(Mods::from_state(mods), &syms, &mode, now) {
                Match::Fire { binding, .. } => {
                    neon.suppressed_keys.insert(code);
                    return FilterResult::Intercept(KeyAction::Binding(binding));
                }
                Match::Partial => {
                    neon.suppressed_keys.insert(code);
                    return FilterResult::Intercept(KeyAction::None);
                }
                Match::None => {}
            }
            // Without a focused client the keyboard drives the grid.
            if client_focus || mods.ctrl || mods.alt || mods.logo {
                return FilterResult::Forward;
            }
            // In Bare Bones mode typing goes to the console prompt; the
            // navigation keys keep working while the prompt is empty.
            if neon.console_active() {
                use crate::console::ConsoleKey as C;
                let typing = !neon.console.input.is_empty();
                let key = match modified.as_str() {
                    "return" | "kp_enter" if typing => Some(C::Submit),
                    "backspace" if typing => Some(C::Backspace),
                    "escape" if typing => Some(C::Clear),
                    "space" if typing => Some(C::Char(' ')),
                    "space" | "return" | "kp_enter" | "backspace" | "escape" | "tab" => None,
                    _ => handle.modified_sym().key_char().filter(|c| !c.is_control()).map(C::Char),
                };
                if let Some(k) = key {
                    neon.suppressed_keys.insert(code);
                    return FilterResult::Intercept(KeyAction::Console(k));
                }
            }
            let nav = syms.iter().find_map(|s| match s.as_str() {
                "left" => Some(KeyAction::Nav(Dir::Left)),
                "right" => Some(KeyAction::Nav(Dir::Right)),
                "up" => Some(KeyAction::Nav(Dir::Up)),
                "down" => Some(KeyAction::Nav(Dir::Down)),
                "return" | "kp_enter" | "space" => Some(KeyAction::Activate),
                "escape" | "backspace" => Some(KeyAction::Back),
                "prior" => Some(KeyAction::Page(-1)),
                "next" => Some(KeyAction::Page(1)),
                "home" => Some(KeyAction::Home),
                _ => None,
            });
            match nav {
                Some(a) => {
                    neon.suppressed_keys.insert(code);
                    FilterResult::Intercept(a)
                }
                None => FilterResult::Forward,
            }
        });
        if let Some(a) = action {
            self.run_key_action(a);
        }
    }

    pub(crate) fn run_key_action(&mut self, a: KeyAction) {
        let now = self.now();
        match a {
            KeyAction::None => {}
            KeyAction::Binding(b) => self.invoke(&b.call, b.params.clone().unwrap_or(serde_json::Value::Null)),
            KeyAction::Nav(d) => {
                self.grid.navigate(d, now);
                self.announce_hover();
            }
            KeyAction::Activate => {
                let action = self.grid.activate_selection(now);
                self.perform(action);
            }
            KeyAction::Back => {
                if matches!(self.grid.view(), View::Focus(_)) {
                    self.close_channel();
                }
            }
            KeyAction::Page(d) => {
                self.grid.flip(d, now);
            }
            KeyAction::Home => self.go_home(),
            KeyAction::Vt(n) => self.backend.change_vt(n),
            KeyAction::Console(k) => {
                if let Some(line) = self.console.key(k) {
                    self.console_command(&line);
                }
            }
        }
        self.dirty = true;
    }

    /// Carry out a grid action.
    pub fn perform(&mut self, action: Action) {
        match action {
            Action::None => {}
            Action::Open(id) => {
                if let Err(e) = self.open_channel(&id) {
                    tracing::warn!("{e}");
                }
            }
            Action::Corner(side) => {
                let b = match side {
                    Side::Left => self.cfg.grid.corner_buttons.left.clone(),
                    Side::Right => self.cfg.grid.corner_buttons.right.clone(),
                };
                self.invoke(&b.call, b.params.unwrap_or(serde_json::Value::Null));
            }
            Action::Back => self.close_channel(),
        }
        self.dirty = true;
    }
}
