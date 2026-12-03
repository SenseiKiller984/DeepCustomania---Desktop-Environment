//! Input routing: the grid when no channel is open, the focused channel's
//! windows otherwise, with hotkeys intercepted first.

use crate::hotkeys::{Match, Mods, keysym_name};
use crate::state::Neon;
use neontv_config::schema::Binding;
use neontv_grid::{Action, Dir, Side, Target, View};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Device, Event, InputBackend, InputEvent, KeyState,
    KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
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
    /// A key pressed while NeonBoot shows.
    Boot,
}

impl Neon {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        match event {
            InputEvent::Keyboard { event } => {
                // A remote's buttons are NeonRemote's, not key presses.
                if self.cfg.remote.enabled {
                    let dev = event.device();
                    let (vendor, product) = dev.usb_id().unwrap_or_default();
                    if crate::remote::part_of(&dev.name(), vendor as u16, product as u16)
                        == Some(crate::remote::Part::Core)
                    {
                        let code = event.key_code().raw().saturating_sub(8) as u16;
                        self.remote_key_from_seat(dev.syspath(), &dev.name(), code, event.state() == KeyState::Pressed);
                        return;
                    }
                }
                self.keys.last_input = crate::keys::InputKind::Keyboard;
                self.key(event.key_code(), event.state(), event.time_msec())
            }
            InputEvent::PointerMotion { event } => {
                self.keys.last_input = crate::keys::InputKind::Pointer;
                // Touchpads are the devices with gestures.
                let touchpad = event.device().has_capability(smithay::backend::input::DeviceCapability::Gesture);
                let delta = self.accelerate(touchpad, event.delta(), event.delta_unaccel(), event.time());
                self.pointer_relative(delta, event.delta_unaccel(), event.time());
            }
            InputEvent::GestureSwipeBegin { event } => {
                use smithay::backend::input::GestureBeginEvent;
                self.gesture_begin(crate::gestures::Kind::Swipe, event.fingers(), event.time_msec());
            }
            InputEvent::GestureSwipeUpdate { event } => {
                use smithay::backend::input::GestureSwipeUpdateEvent;
                self.gesture_update(event.delta(), 1.0, 0.0, event.time_msec());
            }
            InputEvent::GestureSwipeEnd { event } => {
                use smithay::backend::input::GestureEndEvent;
                self.gesture_end(event.cancelled(), event.time_msec());
            }
            InputEvent::GesturePinchBegin { event } => {
                use smithay::backend::input::GestureBeginEvent;
                self.gesture_begin(crate::gestures::Kind::Pinch, event.fingers(), event.time_msec());
            }
            InputEvent::GesturePinchUpdate { event } => {
                use smithay::backend::input::GesturePinchUpdateEvent;
                self.gesture_update(event.delta(), event.scale(), event.rotation(), event.time_msec());
            }
            InputEvent::GesturePinchEnd { event } => {
                use smithay::backend::input::GestureEndEvent;
                self.gesture_end(event.cancelled(), event.time_msec());
            }
            InputEvent::GestureHoldBegin { event } => {
                use smithay::backend::input::GestureBeginEvent;
                self.gesture_begin(crate::gestures::Kind::Hold, event.fingers(), event.time_msec());
            }
            InputEvent::GestureHoldEnd { event } => {
                use smithay::backend::input::GestureEndEvent;
                self.gesture_end(event.cancelled(), event.time_msec());
            }
            InputEvent::PointerMotionAbsolute { event } => {
                self.keys.last_input = crate::keys::InputKind::Couch;
                let size = self.output_size();
                let pos = event.position_transformed(size);
                self.pointer_motion_to(pos, event.time_msec());
            }
            InputEvent::PointerButton { event } => {
                self.pointer_button(event.button_code(), event.state(), event.time_msec())
            }
            InputEvent::PointerAxis { event } => self.pointer_axis::<I>(&event),
            InputEvent::SwitchToggle { event } => {
                use smithay::backend::input::{Switch, SwitchState, SwitchToggleEvent};
                if event.switch() == Some(Switch::Lid) {
                    self.lid_changed(event.state() == SwitchState::On);
                }
            }
            InputEvent::DeviceAdded { device } => {
                self.boot_device(&device, true);
                self.tablet_device(&device, true)
            }
            InputEvent::DeviceRemoved { device } => {
                self.boot_device(&device, false);
                self.tablet_device(&device, false)
            }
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
        self.picker_hover();
        // Crossing onto or off an extended screen moves the keyboard too.
        if self.keys.visible {
            self.keys_hover(neontv_grid::Point::new(pos.x, pos.y));
        }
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
        // NeonBoot: any button goes on.
        if self.boot.active && !self.modal() {
            if state == ButtonState::Pressed {
                self.boot_press();
            }
            return;
        }
        // NeonClip: a copy, or anywhere else to close it.
        if self.clipboard.overlay.is_some() && !self.modal() {
            if state == ButtonState::Pressed {
                self.clipboard_click();
            }
            return;
        }
        // The profile picker: a card, or anywhere else to keep who is here.
        if self.profiles.picker.is_some() && !self.modal() {
            if state == ButtonState::Pressed {
                self.picker_click();
            }
            return;
        }
        // The avatar chip on the grid asks who is here.
        if button == BTN_LEFT && state == ButtonState::Pressed && self.on_profile_chip() {
            self.open_picker();
            return;
        }
        // NeonKeys takes clicks on its panel (keys act on release).
        if button == BTN_LEFT
            && let Some(panel) = self.keys_panel()
            && panel.contains(neontv_grid::Point::new(pos.x, pos.y))
        {
            if state == ButtonState::Released {
                self.keys_click(neontv_grid::Point::new(pos.x, pos.y));
            }
            self.dirty = true;
            return;
        }
        // Releasing on the shell: drop a dragged tile, or activate what was
        // pressed if the pointer is still on it.
        if state == ButtonState::Released && button == BTN_LEFT && (self.press.is_some() || self.grid.drag().is_some())
        {
            let press = self.press.take();
            if self.grid.drag().is_some() {
                self.drop_tile();
            } else if let Some(p) = press {
                let target = self.grid.target_at(neontv_grid::Point::new(pos.x, pos.y));
                if target == Some(p.target) {
                    let action = self.grid.activate(p.target, now);
                    self.perform(action);
                }
            }
            self.dirty = true;
            return;
        }
        if state == ButtonState::Pressed && !pointer.is_grabbed() && !self.modal() {
            let target = self.grid.target_at(neontv_grid::Point::new(pos.x, pos.y));
            let on_shell = matches!(self.grid.view(), View::Grid | View::Preview(_)) || self.grid.zooming(now);
            if on_shell {
                if button == BTN_LEFT
                    && let Some(t) = target
                {
                    // Activation waits for the release; holding a tile
                    // picks it up.
                    self.press_id += 1;
                    self.press = Some(Press { id: self.press_id, target: t, pos, at: now });
                    self.schedule_pickup(self.press_id);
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
        // Touchpads scroll with fingers.
        let factor = if source == AxisSource::Finger {
            self.cfg.input.touchpad.scroll_factor
        } else {
            self.cfg.input.pointer.scroll_factor
        };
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
            // A `grp:` option may have switched layouts.
            neon.pending_layout = Some(handle.xkb().lock().unwrap().active_layout().0);
            let serialized = (
                mods.serialized.depressed,
                mods.serialized.latched,
                mods.serialized.locked,
                mods.serialized.layout_effective,
            );
            if state == KeyState::Released {
                return if neon.suppressed_keys.remove(&code) || neon.ime_key(code.raw(), false, time, serialized) {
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
            // NeonBoot takes every key while it shows.
            if neon.boot.active {
                neon.suppressed_keys.insert(code);
                return FilterResult::Intercept(KeyAction::Boot);
            }
            // And NeonClip's history (Delete removes a copy, P pins it).
            if neon.clipboard.overlay.is_some() {
                neon.suppressed_keys.insert(code);
                match modified.as_str() {
                    "delete" => neon.clipboard_edit(true),
                    "p" => neon.clipboard_edit(false),
                    _ => {}
                }
                return FilterResult::Intercept(match modified.as_str() {
                    "up" => KeyAction::Nav(Dir::Up),
                    "down" => KeyAction::Nav(Dir::Down),
                    "return" | "kp_enter" | "space" => KeyAction::Activate,
                    "escape" | "backspace" => KeyAction::Back,
                    _ => KeyAction::None,
                });
            }
            // So does the profile picker.
            if neon.profiles.picker.is_some() {
                neon.suppressed_keys.insert(code);
                return FilterResult::Intercept(match modified.as_str() {
                    "left" => KeyAction::Nav(Dir::Left),
                    "right" => KeyAction::Nav(Dir::Right),
                    "return" | "kp_enter" | "space" => KeyAction::Activate,
                    "escape" | "backspace" => KeyAction::Back,
                    _ => KeyAction::None,
                });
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
            // An input method composing for the focused text field gets the
            // keys (it sends back what it does not use).
            if client_focus && neon.ime_key(code.raw(), true, time, serialized) {
                return FilterResult::Intercept(KeyAction::None);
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
        if let Some(l) = self.pending_layout.take() {
            self.check_layout(l);
        }
        if let Some(a) = action {
            self.run_key_action(a);
        }
    }

    pub(crate) fn run_key_action(&mut self, a: KeyAction) {
        let now = self.now();
        if self.boot.active && !matches!(a, KeyAction::None | KeyAction::Vt(_)) {
            self.boot_press();
            return;
        }
        if self.clipboard.overlay.is_some() && !matches!(a, KeyAction::None | KeyAction::Vt(_) | KeyAction::Binding(_))
        {
            self.clipboard_key(&a);
            return;
        }
        if self.profiles.picker.is_some() && !matches!(a, KeyAction::None | KeyAction::Vt(_) | KeyAction::Binding(_)) {
            self.picker_key(&a);
            return;
        }
        match a {
            KeyAction::None | KeyAction::Boot => {}
            KeyAction::Binding(b) => self.invoke(&b.call, b.params.clone().unwrap_or(serde_json::Value::Null)),
            KeyAction::Nav(d) => {
                self.grid.navigate(d, now);
                self.announce_hover();
            }
            KeyAction::Activate => {
                if self.grid.drag().is_some() {
                    self.drop_tile();
                } else {
                    let action = self.grid.activate_selection(now);
                    self.perform(action);
                }
            }
            KeyAction::Back => {
                if self.grid.drag().is_some() {
                    self.grid.drag_cancel();
                    self.ipc.emit("channel.dropped", serde_json::json!({"moved": false}));
                } else if matches!(self.grid.view(), View::Focus(_) | View::Preview(_)) {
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

    /// After `focus.drag_hold_ms`, a press still resting on a tile picks
    /// it up.
    fn schedule_pickup(&mut self, id: u64) {
        let hold = self.cfg.focus.drag_hold_ms;
        if hold == 0 {
            return;
        }
        let timer =
            smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_millis(hold.into()));
        let _ = self.loop_handle.insert_source(timer, move |_, _, neon| {
            if let Some(p) = neon.press.clone()
                && p.id == id
                && let Target::Tile { page, slot } = p.target
            {
                let moved = (neon.pointer_location - p.pos).to_f64();
                let still = moved.x.hypot(moved.y) < 24.0;
                let now = neon.now();
                if still
                    && neon.grid.drag_start(
                        page,
                        slot,
                        neontv_grid::Point::new(neon.pointer_location.x, neon.pointer_location.y),
                        now,
                    )
                {
                    neon.press = None;
                    let ch = neon.grid.drag().map(|d| d.channel.clone());
                    neon.ipc.emit("channel.grabbed", serde_json::json!({"channel": ch, "page": page, "slot": slot}));
                    neon.dirty = true;
                }
            }
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        });
    }

    /// Drop the dragged tile where it is, swapping with what is there.
    pub fn drop_tile(&mut self) {
        let now = self.now();
        let Some((channel, page, slot)) = self.grid.drag_drop(now) else {
            self.ipc.emit("channel.dropped", serde_json::json!({"moved": false}));
            self.dirty = true;
            return;
        };
        let other = self.grid.channels.at(page, slot).map(|c| c.id.clone());
        if let Err(e) = self.grid.channels.move_channel(&channel, page, slot) {
            tracing::warn!("{e}");
            return;
        }
        self.save_positions(&[Some(channel.clone()), other.clone()]);
        self.ipc.emit(
            "channel.moved",
            serde_json::json!({"channel": channel, "page": page, "slot": slot, "swapped_with": other}),
        );
        self.dirty = true;
    }

    /// Save the positions of moved pinned channels (`channels.pinned`).
    fn save_positions(&mut self, ids: &[Option<String>]) {
        let mut pinned = self.cfg.channels.pinned.clone();
        let mut changed = false;
        for spec in pinned.iter_mut() {
            if !ids.iter().flatten().any(|i| *i == spec.id) {
                continue;
            }
            if let Some(ch) = self.grid.channels.get(&spec.id)
                && (spec.page != ch.page || spec.slot != Some(ch.slot))
            {
                spec.page = ch.page;
                spec.slot = Some(ch.slot);
                changed = true;
            }
        }
        if changed && self.ipc.connected() {
            self.cfg.channels.pinned = pinned.clone();
            let value = serde_json::to_value(&pinned).unwrap_or_default();
            self.ipc.call(
                "config.set",
                serde_json::json!({"path": "channels.pinned", "value": value, "persist": true}),
                crate::ipc::Pending::Ignore("channels.pinned".into()),
            );
        }
    }

    /// `grid.grab`: pick up the selected (or hovered) tile, or drop the one
    /// being carried.
    pub fn grab_toggle(&mut self) -> bool {
        let now = self.now();
        if self.grid.drag().is_some() {
            self.drop_tile();
            return false;
        }
        let pos = self.pointer_location;
        let target = self.grid.selection().or(self.grid.hover());
        let Some(Target::Tile { page, slot }) = target else { return false };
        let picked = self.grid.drag_start(page, slot, neontv_grid::Point::new(pos.x, pos.y), now);
        if picked {
            let ch = self.grid.drag().map(|d| d.channel.clone());
            self.ipc.emit("channel.grabbed", serde_json::json!({"channel": ch, "page": page, "slot": slot}));
        }
        self.dirty = true;
        picked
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
            Action::Preview(id) => {
                if let Err(e) = self.preview_channel(&id) {
                    tracing::warn!("{e}");
                }
            }
        }
        self.dirty = true;
    }
}

/// A pointer press on the shell, waiting for its release (or the hold that
/// picks a tile up).
#[derive(Clone, Debug)]
pub struct Press {
    pub id: u64,
    pub target: Target,
    pub pos: Point<f64, Logical>,
    pub at: f64,
}
