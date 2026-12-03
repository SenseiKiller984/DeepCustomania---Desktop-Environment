//! Further Wayland protocols: session lock (screen lockers such as
//! swaylock), idle notification and inhibition (swayidle, video players),
//! activation requests, cursor shapes, pointer constraints and relative
//! motion (games, emulators, remote desktops), keyboard-shortcut inhibition,
//! fractional scale, data control (clipboard managers) and the foreign
//! toplevel list (task switchers). Plus NeonTV's own idle handling:
//! `session.idle` dims, blanks and suspends.

use crate::state::Neon;
use neontv_grid::WindowId;
use smithay::input::Seat;
use smithay::input::pointer::{PointerHandle, RelativeMotionEvent};
use smithay::output::Output;
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::utils::{Logical, Point};
use smithay::wayland::compositor::with_states;
use smithay::wayland::foreign_toplevel_list::{
    ForeignToplevelHandle, ForeignToplevelListHandler, ForeignToplevelListState,
};
use smithay::wayland::fractional_scale::{FractionalScaleHandler, FractionalScaleManagerState, with_fractional_scale};
use smithay::wayland::idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState};
use smithay::wayland::idle_notify::{IdleNotifierHandler, IdleNotifierState};
use smithay::wayland::keyboard_shortcuts_inhibit::{
    KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
};
use smithay::wayland::pointer_constraints::{
    PointerConstraint, PointerConstraintsHandler, PointerConstraintsState, with_pointer_constraint,
};
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::selection::wlr_data_control::{DataControlHandler, DataControlState};
use smithay::wayland::session_lock::{LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker};
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};
use smithay::{
    delegate_cursor_shape, delegate_data_control, delegate_foreign_toplevel_list, delegate_fractional_scale,
    delegate_idle_inhibit, delegate_idle_notify, delegate_keyboard_shortcuts_inhibit, delegate_pointer_constraints,
    delegate_relative_pointer, delegate_session_lock, delegate_xdg_activation,
};
use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

/// The session lock.
#[derive(Debug, Default)]
pub struct Lock {
    pub locked: bool,
    /// The locker's surfaces, one per output.
    pub surfaces: Vec<(LockSurface, Option<Output>)>,
    /// Confirmed after the next frame, which no longer shows the session.
    pending: Option<SessionLocker>,
    /// The client lock object holding the session.
    owner: Option<ExtSessionLockV1>,
}

/// NeonTV's own idle state (`session.idle`).
#[derive(Debug)]
pub struct Idle {
    pub last_activity: Instant,
    pub dimmed: bool,
    pub blanked: bool,
    suspended: bool,
}

pub struct Protocols {
    pub session_lock: SessionLockManagerState,
    pub lock: Lock,
    pub idle_notifier: IdleNotifierState<Neon>,
    pub idle_inhibit: IdleInhibitManagerState,
    /// Touchpad gestures for clients (zwp_pointer_gestures_v1).
    pub pointer_gestures: smithay::wayland::pointer_gestures::PointerGesturesState,
    /// Surfaces asking the screen to stay on.
    pub inhibitors: HashSet<WlSurface>,
    pub idle: Idle,
    pub activation: XdgActivationState,
    pub constraints: PointerConstraintsState,
    pub relative: RelativePointerManagerState,
    pub cursor_shape: smithay::wayland::cursor_shape::CursorShapeManagerState,
    pub shortcuts: KeyboardShortcutsInhibitState,
    pub fractional: FractionalScaleManagerState,
    pub data_control: DataControlState,
    /// ext-data-control (the standard successor of wlr-data-control).
    pub ext_data_control: smithay::wayland::selection::ext_data_control::DataControlState,
    pub toplevels: ForeignToplevelListState,
    pub toplevel_handles: BTreeMap<WindowId, ForeignToplevelHandle>,
    /// zwp_virtual_keyboard_v1: input methods send the keys they do not
    /// handle back through it.
    pub virtual_keyboard: smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState,
}

impl std::fmt::Debug for Protocols {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Protocols").field("locked", &self.lock.locked).field("idle", &self.idle).finish_non_exhaustive()
    }
}

impl Protocols {
    pub fn new(
        dh: &DisplayHandle,
        loop_handle: LoopHandle<'static, Neon>,
        primary: &smithay::wayland::selection::primary_selection::PrimarySelectionState,
    ) -> Self {
        Self {
            session_lock: SessionLockManagerState::new::<Neon, _>(dh, |_| true),
            lock: Lock::default(),
            idle_notifier: IdleNotifierState::new(dh, loop_handle),
            idle_inhibit: IdleInhibitManagerState::new::<Neon>(dh),
            pointer_gestures: smithay::wayland::pointer_gestures::PointerGesturesState::new::<Neon>(dh),
            inhibitors: HashSet::new(),
            idle: Idle { last_activity: Instant::now(), dimmed: false, blanked: false, suspended: false },
            activation: XdgActivationState::new::<Neon>(dh),
            constraints: PointerConstraintsState::new::<Neon>(dh),
            relative: RelativePointerManagerState::new::<Neon>(dh),
            cursor_shape: smithay::wayland::cursor_shape::CursorShapeManagerState::new::<Neon>(dh),
            shortcuts: KeyboardShortcutsInhibitState::new::<Neon>(dh),
            fractional: FractionalScaleManagerState::new::<Neon>(dh),
            data_control: DataControlState::new::<Neon, _>(dh, Some(primary), |_| true),
            ext_data_control: smithay::wayland::selection::ext_data_control::DataControlState::new::<Neon, _>(
                dh,
                Some(primary),
                |_| true,
            ),
            toplevels: ForeignToplevelListState::new::<Neon>(dh),
            toplevel_handles: BTreeMap::new(),
            virtual_keyboard: smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState::new::<Neon, _>(
                dh,
                |_| true,
            ),
        }
    }
}

// ───────────────────────────── session lock ─────────────────────────────

impl SessionLockHandler for Neon {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.protocols.session_lock
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        let lock = &mut self.protocols.lock;
        if lock.owner.as_ref().is_some_and(Resource::is_alive) {
            // Someone holds the lock already: dropping the request sends `finished`.
            tracing::warn!("refusing a second session lock");
            return;
        }
        if lock.locked {
            // The previous locker died without unlocking; a new one takes over.
            tracing::warn!("a new locker replaces one that went away");
            lock.surfaces.retain(|(s, _)| s.alive());
        }
        tracing::info!("session locked");
        lock.locked = true;
        lock.owner = Some(confirmation.ext_session_lock().clone());
        lock.pending = Some(confirmation);
        self.dirty = true;
        self.update_focus();
        self.ipc.emit("session.locked", serde_json::json!({"locked": true}));
    }

    fn unlock(&mut self) {
        tracing::info!("session unlocked");
        self.protocols.lock = Lock::default();
        self.dirty = true;
        self.update_focus();
        self.ipc.emit("session.locked", serde_json::json!({"locked": false}));
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        let output = Output::from_resource(&output);
        // That output's logical size; the primary's when unknown.
        let size = output
            .as_ref()
            .filter(|o| self.output.as_ref() != Some(*o))
            .and_then(|o| {
                let mode = o.current_mode()?;
                let px = o.current_transform().transform_size(mode.size);
                let s = o.current_scale().fractional_scale();
                Some((((f64::from(px.w) / s).round() as i32), ((f64::from(px.h) / s).round() as i32)).into())
            })
            .unwrap_or_else(|| self.output_size());
        surface.with_pending_state(|s| {
            s.size = Some((size.w.max(1) as u32, size.h.max(1) as u32).into());
        });
        surface.send_configure();
        self.protocols.lock.surfaces.push((surface, output));
        self.dirty = true;
        self.update_focus();
    }
}
delegate_session_lock!(Neon);

impl Neon {
    /// Call after a frame was rendered: a pending lock is confirmed once
    /// nothing of the session is on screen any more.
    pub fn frame_rendered(&mut self) {
        if let Some(locker) = self.protocols.lock.pending.take() {
            locker.lock();
        }
    }

    pub fn locked(&self) -> bool {
        self.protocols.lock.locked
    }

    /// The lock surface for one output.
    pub fn lock_surface_for(&self, output: &Output) -> Option<WlSurface> {
        self.protocols
            .lock
            .surfaces
            .iter()
            .find(|(s, o)| s.alive() && o.as_ref() == Some(output))
            .map(|(s, _)| s.wl_surface().clone())
    }

    /// The lock surface shown on the primary screen, which gets input.
    pub fn lock_surface(&self) -> Option<WlSurface> {
        let alive = || self.protocols.lock.surfaces.iter().filter(|(s, _)| s.alive());
        alive()
            .find(|(_, o)| o.is_some() && *o == self.output)
            .or_else(|| alive().next())
            .map(|(s, _)| s.wl_surface().clone())
    }
}

// ───────────────────────────── idle ─────────────────────────────

impl IdleNotifierHandler for Neon {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.protocols.idle_notifier
    }
}
delegate_idle_notify!(Neon);

impl IdleInhibitHandler for Neon {
    fn inhibit(&mut self, surface: WlSurface) {
        self.protocols.inhibitors.insert(surface);
        self.protocols.idle_notifier.set_is_inhibited(true);
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.protocols.inhibitors.remove(&surface);
        let any = !self.protocols.inhibitors.is_empty();
        self.protocols.idle_notifier.set_is_inhibited(any);
    }
}
delegate_idle_inhibit!(Neon);
smithay::delegate_pointer_gestures!(Neon);

impl Neon {
    /// Any input: the user is here.
    pub fn activity(&mut self) {
        let seat: Seat<Neon> = self.seat.clone();
        self.protocols.idle_notifier.notify_activity(&seat);
        let i = &mut self.protocols.idle;
        i.last_activity = Instant::now();
        i.suspended = false;
        if i.dimmed || i.blanked {
            i.dimmed = false;
            i.blanked = false;
            self.dirty = true;
        }
    }

    /// Apply `session.idle` (called once a second).
    pub fn tick_idle(&mut self) {
        self.protocols.inhibitors.retain(|s| s.is_alive());
        let inhibited = !self.protocols.inhibitors.is_empty();
        let cfg = self.cfg.session.idle.clone();
        let idle = &mut self.protocols.idle;
        if inhibited {
            idle.last_activity = Instant::now();
        }
        let after = |s: u32| s > 0 && idle.last_activity.elapsed() >= Duration::from_secs(u64::from(s));
        let (dim, blank) = (after(cfg.dim_after_s), after(cfg.blank_after_s));
        if dim != idle.dimmed || blank != idle.blanked {
            idle.dimmed = dim;
            idle.blanked = blank;
            self.dirty = true;
            self.ipc.emit("session.idle", serde_json::json!({"dimmed": dim, "blanked": blank}));
        }
        if after(cfg.suspend_after_s) && !idle.suspended {
            idle.suspended = true;
            tracing::info!("idle for {}s: suspending", cfg.suspend_after_s);
            if let Err(e) = std::process::Command::new("systemctl").arg("suspend").spawn() {
                tracing::warn!("cannot suspend: {e}");
            }
        }
    }
}

// ───────────────────────────── activation ─────────────────────────────

impl XdgActivationHandler for Neon {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.protocols.activation
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        // Honour fresh tokens only, so background apps cannot steal focus.
        if token_data.timestamp.elapsed() < Duration::from_secs(10)
            && let Some(id) = self.window_id_for_surface(&surface)
        {
            tracing::debug!("activation request for window {}", id.0);
            if let Err(e) = self.activate_window(id) {
                tracing::debug!("activation: {e}");
            }
        }
        self.protocols.activation.remove_token(&token);
    }
}
delegate_xdg_activation!(Neon);

// ───────────────────────────── pointer ─────────────────────────────

impl smithay::wayland::tablet_manager::TabletSeatHandler for Neon {}
delegate_cursor_shape!(Neon);

impl PointerConstraintsHandler for Neon {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        if pointer.current_focus().as_ref() == Some(surface) {
            with_pointer_constraint(surface, pointer, |c| {
                if let Some(c) = c {
                    c.activate();
                }
            });
        }
    }

    fn cursor_position_hint(
        &mut self,
        _surface: &WlSurface,
        _pointer: &PointerHandle<Self>,
        _location: Point<f64, Logical>,
    ) {
    }
}
delegate_pointer_constraints!(Neon);
delegate_relative_pointer!(Neon);

impl Neon {
    /// Relative pointer motion (libinput): honours pointer locks and
    /// confinement and feeds relative-pointer clients.
    pub fn pointer_relative(&mut self, delta: Point<f64, Logical>, delta_unaccel: Point<f64, Logical>, time_usec: u64) {
        let pointer = self.seat.get_pointer().expect("pointer");
        let under = self.surface_under(self.pointer_location);
        let mut target = self.pointer_location + delta;
        if let Some((surface, origin)) = &under {
            let mut locked = false;
            let mut confined_ok = true;
            with_pointer_constraint(surface, &pointer, |c| match c.as_deref() {
                Some(PointerConstraint::Locked(_)) if c.as_deref().is_some_and(PointerConstraint::is_active) => {
                    locked = true
                }
                Some(PointerConstraint::Confined(cf)) if c.as_deref().is_some_and(PointerConstraint::is_active) => {
                    let local = target - *origin;
                    confined_ok = cf.region().is_none_or(|r| r.contains(local.to_i32_round()));
                }
                _ => {}
            });
            if locked || !confined_ok {
                target = self.pointer_location;
            }
        }
        pointer.relative_motion(self, under, &RelativeMotionEvent { delta, delta_unaccel, utime: time_usec });
        self.pointer_motion_to(target, (time_usec / 1000) as u32);
        // Activate a constraint of the surface now under the pointer.
        if let Some((surface, _)) = self.surface_under(self.pointer_location) {
            with_pointer_constraint(&surface, &pointer, |c| {
                if let Some(c) = c
                    && !c.is_active()
                {
                    c.activate();
                }
            });
        }
    }
}

// ───────────────────────────── keyboard ─────────────────────────────

impl KeyboardShortcutsInhibitHandler for Neon {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.protocols.shortcuts
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        // Games, VMs and remote desktops get every key while focused.
        inhibitor.activate();
    }
}
delegate_keyboard_shortcuts_inhibit!(Neon);

// ───────────────────────────── scale, clipboard, toplevels ─────────────────────────────

impl FractionalScaleHandler for Neon {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let scale = self.output.as_ref().map_or(1.0, |o| o.current_scale().fractional_scale());
        with_states(&surface, |states| with_fractional_scale(states, |fs| fs.set_preferred_scale(scale)));
    }
}
delegate_fractional_scale!(Neon);

impl DataControlHandler for Neon {
    fn data_control_state(&self) -> &DataControlState {
        &self.protocols.data_control
    }
}
delegate_data_control!(Neon);

impl smithay::wayland::selection::ext_data_control::DataControlHandler for Neon {
    fn data_control_state(&self) -> &smithay::wayland::selection::ext_data_control::DataControlState {
        &self.protocols.ext_data_control
    }
}
smithay::delegate_ext_data_control!(Neon);
smithay::delegate_virtual_keyboard_manager!(Neon);

impl ForeignToplevelListHandler for Neon {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.protocols.toplevels
    }
}
delegate_foreign_toplevel_list!(Neon);

impl Neon {
    /// Keep the foreign toplevel list in step with a window's title/app id.
    pub fn publish_toplevel(&mut self, id: WindowId) {
        let Some(e) = self.windows.get(&id) else { return };
        let (title, app_id) = (e.info.title.clone(), e.info.app_id.clone());
        match self.protocols.toplevel_handles.get(&id) {
            Some(h) => {
                h.send_title(&title);
                h.send_app_id(&app_id);
                h.send_done();
            }
            None => {
                let h = self.protocols.toplevels.new_toplevel::<Neon>(title, app_id);
                self.protocols.toplevel_handles.insert(id, h);
            }
        }
    }

    pub fn retire_toplevel(&mut self, id: WindowId) {
        if let Some(h) = self.protocols.toplevel_handles.remove(&id) {
            self.protocols.toplevels.remove_toplevel(&h);
        }
    }
}

/// Run the idle clock.
pub fn start(handle: &LoopHandle<'static, Neon>) -> anyhow::Result<()> {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    handle
        .insert_source(Timer::immediate(), |_, _, neon: &mut Neon| {
            neon.tick_idle();
            TimeoutAction::ToDuration(Duration::from_secs(1))
        })
        .map_err(|e| anyhow::anyhow!("cannot start the idle timer: {e}"))?;
    Ok(())
}
