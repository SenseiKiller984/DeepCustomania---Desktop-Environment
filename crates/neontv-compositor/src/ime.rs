//! Input methods (zwp_input_method_v2): Fcitx5, IBus, or any other input
//! method client, for CJK input, multi-language typing and on-screen
//! keyboards.
//!
//! NeonTV's own text-input-v3 server (`keys.rs`) is the application side;
//! this is the input-method side, bridged to it:
//!
//! * the focused text field enabling, its surrounding text, the cause of
//!   changes and its content type become `activate`/`deactivate`,
//!   `surrounding_text`, `text_change_cause`, `content_type` and `done`;
//! * the input method's `commit_string`, `set_preedit_string` and
//!   `delete_surrounding_text`, applied on its `commit`, reach the field;
//! * `grab_keyboard`: while a field is active, key presses go to the input
//!   method (shell hotkeys first) with the keymap, modifiers and repeat
//!   rate; it sends unhandled keys back through zwp_virtual_keyboard_v1;
//! * popup surfaces (candidate lists) are drawn just under the text cursor.
//!
//! One input method at a time: a second one is told it is unavailable.
//! NeonKeys keeps working alongside. `input.ime` starts one with the
//! session.

use crate::state::{Neon, Placed};
use serde_json::{Value, json};
use smithay::reexports::wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3;
use smithay::reexports::wayland_protocols_misc::zwp_input_method_v2::server::{
    zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2,
    zwp_input_method_manager_v2::{self, ZwpInputMethodManagerV2},
    zwp_input_method_v2::{self, ZwpInputMethodV2},
    zwp_input_popup_surface_v2::{self, ZwpInputPopupSurfaceV2},
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::sync::Mutex;

/// What an input method asked for since its last commit.
#[derive(Debug, Default)]
pub struct ImPending {
    commit: Option<String>,
    preedit: Option<(String, i32, i32)>,
    delete: Option<(u32, u32)>,
}

#[derive(Debug, Default)]
pub struct ImData {
    pending: Mutex<ImPending>,
    /// Told it is unavailable (another input method is in use).
    unavailable: bool,
}

/// A text field's state, forwarded to the input method.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FieldState {
    pub surrounding: Option<(String, i32, i32)>,
    pub cause: u32,
    pub hint: u32,
    pub purpose: u32,
    /// The text cursor in surface coordinates (x, y, width, height).
    pub cursor: Option<(i32, i32, i32, i32)>,
}

#[derive(Debug)]
pub struct Ime {
    _global: GlobalId,
    /// The input method in use.
    pub im: Option<ZwpInputMethodV2>,
    /// `done` events sent to it.
    serial: u32,
    /// Whether it has been told a field is active.
    pub activated: bool,
    pub grab: Option<ZwpInputMethodKeyboardGrabV2>,
    /// The modifiers last sent to the grab.
    grab_mods: Option<(u32, u32, u32, u32)>,
    /// Keys that went to the grab (their releases follow).
    pub grabbed_keys: Vec<u32>,
    /// Candidate popups: their surfaces.
    pub popups: Vec<(ZwpInputPopupSurfaceV2, WlSurface)>,
    pub field: FieldState,
    /// Preedit text shown in the field (for `ime.state`).
    pub preedit: String,
    pub committed: u64,
}

impl Ime {
    pub fn new(dh: &DisplayHandle) -> Self {
        Self {
            _global: dh.create_global::<Neon, ZwpInputMethodManagerV2, _>(1, ()),
            im: None,
            serial: 0,
            activated: false,
            grab: None,
            grab_mods: None,
            grabbed_keys: Vec::new(),
            popups: Vec::new(),
            field: FieldState::default(),
            preedit: String::new(),
            committed: 0,
        }
    }

    pub fn connected(&self) -> bool {
        self.im.as_ref().is_some_and(Resource::is_alive)
    }

    /// Key presses go to the input method (it grabbed the keyboard and a
    /// field is active).
    pub fn grabbing(&self) -> bool {
        self.activated && self.grab.as_ref().is_some_and(Resource::is_alive)
    }
}

/// The current keymap as text (xkb), for the keyboard grab.
fn keymap_text(cfg: &neontv_config::Config) -> Option<String> {
    use smithay::input::keyboard::xkb;
    let k = &cfg.input.keyboard;
    let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap = xkb::Keymap::new_from_names(
        &ctx,
        &k.rules,
        &k.model,
        &k.layout,
        &k.variant,
        Some(k.options.clone()),
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )?;
    Some(keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1))
}

/// A memfd holding `text` and a NUL.
fn memfd(text: &str) -> Option<(OwnedFd, u32)> {
    use std::io::{Seek, Write};
    let name = c"neontv-keymap";
    // SAFETY: a valid C string; the result is a new descriptor or -1.
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    // SAFETY: fd is new and ours.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut f = std::fs::File::from(fd);
    f.write_all(text.as_bytes()).ok()?;
    f.write_all(&[0]).ok()?;
    // Clients may read it rather than map it.
    f.rewind().ok()?;
    Some((OwnedFd::from(f), text.len() as u32 + 1))
}

impl Neon {
    /// The input method's view of the field changed: send it, then `done`.
    fn ime_send_field(&mut self) {
        let Some(im) = self.ime.im.clone().filter(Resource::is_alive) else { return };
        let f = self.ime.field.clone();
        if let Some((text, cursor, anchor)) = &f.surrounding {
            im.surrounding_text(text.clone(), *cursor as u32, *anchor as u32);
        }
        if let Ok(cause) = zwp_text_input_v3::ChangeCause::try_from(f.cause) {
            im.text_change_cause(cause);
        }
        let hint = zwp_text_input_v3::ContentHint::from_bits_truncate(f.hint);
        if let Ok(purpose) = zwp_text_input_v3::ContentPurpose::try_from(f.purpose) {
            im.content_type(hint, purpose);
        }
        self.ime_done(&im);
    }

    fn ime_done(&mut self, im: &ZwpInputMethodV2) {
        im.done();
        self.ime.serial += 1;
    }

    /// A text field became active or inactive, or changed (from the
    /// text-input commit).
    pub fn ime_field(&mut self, active: bool, field: FieldState) {
        let changed = field != self.ime.field;
        self.ime.field = field;
        let Some(im) = self.ime.im.clone().filter(Resource::is_alive) else { return };
        match (active, self.ime.activated) {
            (true, false) => {
                self.ime.activated = true;
                im.activate();
                self.ime_send_field();
                self.ime_place_popups();
            }
            (false, true) => {
                self.ime.activated = false;
                self.ime.preedit.clear();
                im.deactivate();
                self.ime_done(&im);
            }
            (true, true) if changed => {
                self.ime_send_field();
                self.ime_place_popups();
            }
            _ => {}
        }
        self.dirty = true;
    }

    /// Tell popups where the text cursor is (relative to them: they sit just
    /// under it).
    fn ime_place_popups(&mut self) {
        let (_, _, w, h) = self.ime.field.cursor.unwrap_or((0, 0, 1, 16));
        for (p, _) in self.ime.popups.iter().filter(|(p, _)| p.is_alive()) {
            p.text_input_rectangle(0, -h, w.max(1), h);
        }
    }

    /// A key while the input method has the keyboard: forward it. True when
    /// it was taken.
    pub fn ime_key(&mut self, code: u32, pressed: bool, time: u32, mods: (u32, u32, u32, u32)) -> bool {
        let evdev = code.saturating_sub(8);
        if !pressed {
            // The release of a key the grab got goes to the grab too.
            let Some(i) = self.ime.grabbed_keys.iter().position(|k| *k == evdev) else { return false };
            self.ime.grabbed_keys.remove(i);
        } else if !self.ime.grabbing() {
            return false;
        }
        let Some(grab) = self.ime.grab.clone().filter(Resource::is_alive) else { return false };
        let serial = smithay::utils::SERIAL_COUNTER.next_serial().into();
        if self.ime.grab_mods != Some(mods) {
            self.ime.grab_mods = Some(mods);
            grab.modifiers(serial, mods.0, mods.1, mods.2, mods.3);
        }
        let state = if pressed {
            smithay::reexports::wayland_server::protocol::wl_keyboard::KeyState::Pressed
        } else {
            smithay::reexports::wayland_server::protocol::wl_keyboard::KeyState::Released
        };
        grab.key(serial, time, evdev, state);
        if pressed {
            self.ime.grabbed_keys.push(evdev);
        }
        true
    }

    /// The popups to draw, with where their surfaces' origins go (logical
    /// output coordinates): just under the text cursor of the window being
    /// typed into (above it when there is no room below), kept on screen.
    pub fn ime_popup_places(&self, placed: &[Placed]) -> Vec<(WlSurface, (f64, f64))> {
        use smithay::wayland::seat::WaylandFocus;
        if !self.ime.activated {
            return Vec::new();
        }
        let target = self.keys.text_input_surface();
        let window = placed.iter().find(|p| {
            self.windows.get(&p.id).is_some_and(|e| e.window.wl_surface().is_some_and(|s| Some(&*s) == target))
        });
        let out = self.grid.layout.output;
        let (x, top, bottom) = match window {
            Some(p) => {
                let geo = self.windows.get(&p.id).map(|e| e.window.geometry()).unwrap_or_default();
                let f = p.scale;
                let ox = p.rect.x - f64::from(geo.loc.x) * f;
                let oy = p.rect.y - f64::from(geo.loc.y) * f;
                match self.ime.field.cursor {
                    Some((cx, cy, _, ch)) => {
                        (ox + f64::from(cx) * f, oy + f64::from(cy) * f, oy + f64::from(cy + ch.max(0)) * f)
                    }
                    None => (p.rect.x, p.rect.y + p.rect.h, p.rect.y + p.rect.h),
                }
            }
            None => (out.x + out.w / 3.0, out.y + out.h / 2.0, out.y + out.h / 2.0),
        };
        self.ime
            .popups
            .iter()
            .filter(|(p, s)| p.is_alive() && s.is_alive())
            .map(|(_, s)| {
                let bbox = smithay::desktop::utils::bbox_from_surface_tree(s, (0, 0));
                let (w, h) = (f64::from(bbox.size.w), f64::from(bbox.size.h));
                let y = if bottom + h > out.y + out.h && top - h >= out.y { top - h } else { bottom };
                let x = x.min(out.x + out.w - w).max(out.x);
                (s.clone(), (x, y.min(out.y + out.h - h).max(out.y)))
            })
            .collect()
    }

    /// The popup surfaces (for frame callbacks).
    pub fn ime_popup_surfaces(&self) -> Vec<WlSurface> {
        self.ime.popups.iter().filter(|(p, s)| p.is_alive() && s.is_alive()).map(|(_, s)| s.clone()).collect()
    }

    pub fn ime_json(&self) -> Value {
        let mut placed = self.placements(&self.grid.frame(self.now()));
        placed.extend(self.prompts.iter().filter_map(|id| self.prompt_placed(*id)));
        let popups: Vec<Value> = self
            .ime_popup_places(&placed)
            .into_iter()
            .map(|(s, (x, y))| {
                let size = smithay::desktop::utils::bbox_from_surface_tree(&s, (0, 0)).size;
                json!({"x": x, "y": y, "w": size.w, "h": size.h})
            })
            .collect();
        json!({
            "connected": self.ime.connected(),
            "active": self.ime.activated,
            "grab": self.ime.grabbing(),
            "popups": popups,
            "preedit": self.ime.preedit,
            "committed": self.ime.committed,
            "surrounding": self.ime.field.surrounding.as_ref().map(|(t, c, a)| json!({"text": t, "cursor": c, "anchor": a})),
            "cursor": self.ime.field.cursor,
        })
    }
}

// ───────────────────────────── protocol ─────────────────────────────

impl GlobalDispatch<ZwpInputMethodManagerV2, ()> for Neon {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZwpInputMethodManagerV2>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwpInputMethodManagerV2, ()> for Neon {
    fn request(
        neon: &mut Self,
        _: &Client,
        _: &ZwpInputMethodManagerV2,
        request: zwp_input_method_manager_v2::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_input_method_manager_v2::Request::GetInputMethod { input_method, .. } = request {
            let taken = neon.ime.connected();
            let im = data_init.init(input_method, ImData { unavailable: taken, ..ImData::default() });
            if taken {
                im.unavailable();
                return;
            }
            tracing::info!("an input method connected");
            neon.ime.im = Some(im.clone());
            neon.ime.serial = 0;
            neon.ime.activated = false;
            neon.ipc.emit("ime.connected", json!({"connected": true}));
            // A field may be active already.
            if neon.keys.text_input_active() {
                let field = neon.ime.field.clone();
                neon.ime_field(true, field);
            }
        }
    }
}

impl Dispatch<ZwpInputMethodV2, ImData> for Neon {
    fn request(
        neon: &mut Self,
        _: &Client,
        im: &ZwpInputMethodV2,
        request: zwp_input_method_v2::Request,
        data: &ImData,
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        use zwp_input_method_v2::Request;
        let mine = !data.unavailable && neon.ime.im.as_ref() == Some(im);
        match request {
            Request::CommitString { text } => data.pending.lock().expect("not poisoned").commit = Some(text),
            Request::SetPreeditString { text, cursor_begin, cursor_end } => {
                data.pending.lock().expect("not poisoned").preedit = Some((text, cursor_begin, cursor_end));
            }
            Request::DeleteSurroundingText { before_length, after_length } => {
                data.pending.lock().expect("not poisoned").delete = Some((before_length, after_length));
            }
            Request::Commit { .. } => {
                let p = std::mem::take(&mut *data.pending.lock().expect("not poisoned"));
                if !mine || !neon.ime.activated {
                    return;
                }
                if let Some(text) = &p.commit {
                    neon.ime.committed += 1;
                    neon.ipc.emit("ime.commit", json!({"text": text}));
                }
                neon.ime.preedit = p.preedit.as_ref().map(|(t, _, _)| t.clone()).unwrap_or_default();
                neon.text_input_apply(p.delete, p.commit, p.preedit);
            }
            Request::GetInputPopupSurface { id, surface } => {
                let popup = data_init.init(id, ());
                neon.ime.popups.retain(|(p, s)| p.is_alive() && s.is_alive());
                neon.ime.popups.push((popup, surface));
                neon.ime_place_popups();
                neon.dirty = true;
            }
            Request::GrabKeyboard { keyboard } => {
                let grab = data_init.init(keyboard, ());
                if !mine {
                    return;
                }
                if let Some((fd, size)) = keymap_text(&neon.cfg).and_then(|t| memfd(&t)) {
                    grab.keymap(
                        smithay::reexports::wayland_server::protocol::wl_keyboard::KeymapFormat::XkbV1,
                        fd.as_fd(),
                        size,
                    );
                }
                let k = &neon.cfg.input.keyboard;
                grab.repeat_info(k.repeat_rate as i32, k.repeat_delay as i32);
                neon.ime.grab = Some(grab);
                neon.ime.grab_mods = None;
            }
            Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(neon: &mut Self, _: ClientId, im: &ZwpInputMethodV2, _: &ImData) {
        if neon.ime.im.as_ref() == Some(im) {
            tracing::info!("the input method went away");
            neon.ime.im = None;
            neon.ime.activated = false;
            neon.ime.grab = None;
            neon.ime.grabbed_keys.clear();
            neon.ime.preedit.clear();
            neon.ime.popups.clear();
            neon.ipc.emit("ime.connected", json!({"connected": false}));
            // A half-typed preedit must not linger in the field.
            neon.text_input_apply(None, None, Some((String::new(), 0, 0)));
            neon.dirty = true;
        }
    }
}

impl Dispatch<ZwpInputMethodKeyboardGrabV2, ()> for Neon {
    fn request(
        neon: &mut Self,
        _: &Client,
        grab: &ZwpInputMethodKeyboardGrabV2,
        _: smithay::reexports::wayland_protocols_misc::zwp_input_method_v2::server::zwp_input_method_keyboard_grab_v2::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // Release is the only request.
        if neon.ime.grab.as_ref() == Some(grab) {
            neon.ime.grab = None;
            neon.ime.grabbed_keys.clear();
        }
    }

    fn destroyed(neon: &mut Self, _: ClientId, grab: &ZwpInputMethodKeyboardGrabV2, _: &()) {
        if neon.ime.grab.as_ref() == Some(grab) {
            neon.ime.grab = None;
            neon.ime.grabbed_keys.clear();
        }
    }
}

impl Dispatch<ZwpInputPopupSurfaceV2, ()> for Neon {
    fn request(
        neon: &mut Self,
        _: &Client,
        popup: &ZwpInputPopupSurfaceV2,
        _: zwp_input_popup_surface_v2::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // Destroy is the only request.
        neon.ime.popups.retain(|(p, _)| p != popup);
        neon.dirty = true;
    }

    fn destroyed(neon: &mut Self, _: ClientId, popup: &ZwpInputPopupSurfaceV2, _: &()) {
        neon.ime.popups.retain(|(p, _)| p != popup);
        neon.dirty = true;
    }
}
