//! NeonKeys: the on-screen keyboard, for sofas without a keyboard. It is
//! drawn by the compositor along the bottom of the primary screen and
//! used with the pointer (mouse, pad, remote, tablet), and it is the
//! compositor's input method:
//!
//! * applications that use text-input-v3 (GTK, Qt, browsers) tell it when
//!   a text field is focused, which can show the keyboard
//!   (`keys.auto_show`), and receive typed text as committed strings in
//!   any language;
//! * everything else receives key presses (US layout codes).
//!
//! The panel is laid out in rows of keys with widths in units; letters
//! follow `keys.layout`, `?123` switches to symbols.

use crate::ime::FieldState;
use crate::state::Neon;
use neontv_config::schema::{KeysAutoShow, KeysLayout};
use neontv_grid::{Point, Rect};
use smithay::backend::input::KeyState;
use smithay::input::keyboard::FilterResult;
use smithay::reexports::wayland_protocols::wp::text_input::zv3::server::{
    zwp_text_input_manager_v3::{self, ZwpTextInputManagerV3},
    zwp_text_input_v3::{self, ContentPurpose, ZwpTextInputV3},
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use smithay::utils::SERIAL_COUNTER;
use std::sync::Mutex;

// ───────────────────────────── layout ─────────────────────────────

/// What a key does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Backspace,
    Enter,
    Shift,
    Space,
    Left,
    Right,
    /// Switch between letters and symbols.
    Page,
    Hide,
}

impl Key {
    /// The label drawn on the key.
    pub fn label(&self, shift: bool) -> String {
        match self {
            Key::Char(c) if shift => c.to_uppercase().collect(),
            Key::Char(c) => c.to_string(),
            Key::Backspace => "⌫".into(),
            Key::Enter => "⏎".into(),
            Key::Shift => "⇧".into(),
            Key::Space => String::new(),
            Key::Left => "◀".into(),
            Key::Right => "▶".into(),
            Key::Page => "?123".into(),
            Key::Hide => "⌄".into(),
        }
    }

    /// The name used by `keys.press`.
    pub fn name(&self) -> String {
        match self {
            Key::Char(c) => c.to_string(),
            Key::Backspace => "backspace".into(),
            Key::Enter => "enter".into(),
            Key::Shift => "shift".into(),
            Key::Space => "space".into(),
            Key::Left => "left".into(),
            Key::Right => "right".into(),
            Key::Page => "page".into(),
            Key::Hide => "hide".into(),
        }
    }

    pub fn from_name(n: &str) -> Option<Key> {
        Some(match n {
            "backspace" => Key::Backspace,
            "enter" => Key::Enter,
            "shift" => Key::Shift,
            "space" => Key::Space,
            "left" => Key::Left,
            "right" => Key::Right,
            "page" => Key::Page,
            "hide" => Key::Hide,
            _ => {
                let mut cs = n.chars();
                let c = cs.next()?;
                if cs.next().is_some() {
                    return None;
                }
                Key::Char(c)
            }
        })
    }
}

/// A key on the panel: what it does and where it is.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyRect {
    pub key: Key,
    pub rect: Rect,
}

fn chars(s: &str) -> Vec<(Key, f64)> {
    s.chars().map(|c| (Key::Char(c), 1.0)).collect()
}

/// The rows of a page: keys with widths in units.
pub fn rows(layout: KeysLayout, symbols: bool) -> Vec<Vec<(Key, f64)>> {
    let (r1, r2, r3) = match (symbols, layout) {
        (true, _) => ("1234567890", "-/:;()$&@\"", "=+#%*_!?'"),
        (false, KeysLayout::Qwerty | KeysLayout::Auto) => ("qwertyuiop", "asdfghjkl", "zxcvbnm,."),
        (false, KeysLayout::Qwertz) => ("qwertzuiop", "asdfghjklö", "yxcvbnm,."),
        (false, KeysLayout::Azerty) => ("azertyuiop", "qsdfghjklm", "wxcvbn,.'"),
    };
    let mut a = chars(r1);
    a.push((Key::Backspace, 1.5));
    let mut b = chars(r2);
    b.push((Key::Enter, 1.5));
    let mut c = vec![(Key::Shift, 1.25)];
    c.extend(chars(r3));
    c.push((Key::Shift, 1.25));
    let d = vec![(Key::Page, 1.5), (Key::Left, 1.0), (Key::Space, 5.5), (Key::Right, 1.0), (Key::Hide, 1.5)];
    vec![a, b, c, d]
}

/// The panel area on an output of `out` (bottom, `height` of it).
pub fn panel_rect(out: Rect, height: f64) -> Rect {
    let h = (out.h * height.clamp(0.2, 0.6)).round();
    let w = (out.w * 0.96).min(h * 3.4);
    Rect::new(out.x + (out.w - w) / 2.0, out.bottom() - h, w, h)
}

/// Key rectangles inside the panel; rows are centred.
pub fn layout_keys(panel: Rect, rows: &[Vec<(Key, f64)>]) -> Vec<KeyRect> {
    let pad = (panel.h * 0.05).max(6.0);
    let gap = (panel.h * 0.025).max(4.0);
    let inner = panel.inset(pad, pad, pad, pad);
    let n = rows.len().max(1) as f64;
    let key_h = (inner.h - gap * (n - 1.0)) / n;
    let widest = rows
        .iter()
        .map(|r| r.iter().map(|(_, w)| w).sum::<f64>() + (r.len().max(1) - 1) as f64 * 0.0)
        .fold(0.0, f64::max);
    let units_gaps = rows.iter().map(|r| r.len()).max().unwrap_or(1) as f64 - 1.0;
    let unit = ((inner.w - gap * units_gaps) / widest.max(1.0)).min(key_h * 1.25);
    let mut out = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let row_w = row.iter().map(|(_, w)| w * unit).sum::<f64>() + gap * (row.len().saturating_sub(1)) as f64;
        let mut x = inner.x + (inner.w - row_w) / 2.0;
        let y = inner.y + i as f64 * (key_h + gap);
        for (key, w) in row {
            let rw = w * unit;
            out.push(KeyRect { key: key.clone(), rect: Rect::new(x, y, rw, key_h) });
            x += rw + gap;
        }
    }
    out
}

/// The evdev key code (and whether Shift is needed) typing `c` on a US
/// layout, for clients without text-input.
pub fn us_key(c: char) -> Option<(u32, bool)> {
    const LETTERS: &str = "qwertyuiop";
    const HOME: &str = "asdfghjkl";
    const BOTTOM: &str = "zxcvbnm";
    let lower = c.to_ascii_lowercase();
    let shift = c.is_ascii_uppercase();
    for (row, start) in [(LETTERS, 16u32), (HOME, 30), (BOTTOM, 44)] {
        if let Some(i) = row.find(lower) {
            return Some((start + i as u32, shift));
        }
    }
    let plain = "1234567890-=[];'`\\,./ ";
    let codes = [2u32, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 26, 27, 39, 40, 41, 43, 51, 52, 53, 57];
    if let Some(i) = plain.find(c) {
        return Some((codes[i], false));
    }
    let shifted = "!@#$%^&*()_+{}:\"~|<>?";
    let scodes = [2u32, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 26, 27, 39, 40, 41, 43, 51, 52, 53];
    shifted.find(c).map(|i| (scodes[i], true))
}

// ───────────────────────────── state ─────────────────────────────

/// What the last input came from (for `keys.auto_show = "gamepad"`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InputKind {
    #[default]
    Keyboard,
    Pointer,
    /// Gamepads, remotes, tablets, touch: no keyboard at hand.
    Couch,
}

/// A text-input object's state.
#[derive(Debug, Default)]
pub struct TextInputData {
    pending_enable: Mutex<Option<bool>>,
    pending_purpose: Mutex<Option<ContentPurpose>>,
    /// Surrounding text, change cause, content type and cursor rectangle,
    /// as set since the last commit, and as applied (for input methods).
    pending_field: Mutex<PendingField>,
    field: Mutex<FieldState>,
    /// Commits so far (`done` echoes it).
    serial: Mutex<u32>,
}

#[derive(Debug, Default)]
struct PendingField {
    /// `enable` resets the state.
    reset: bool,
    surrounding: Option<(String, i32, i32)>,
    cause: Option<u32>,
    content: Option<(u32, u32)>,
    cursor: Option<(i32, i32, i32, i32)>,
}

impl PendingField {
    fn apply(self, to: &mut FieldState) {
        if self.reset {
            *to = FieldState::default();
        }
        if let Some(s) = self.surrounding {
            to.surrounding = Some(s);
        }
        // The cause is "input method" unless the client says otherwise.
        to.cause = self.cause.unwrap_or(0);
        if let Some((hint, purpose)) = self.content {
            to.hint = hint;
            to.purpose = purpose;
        }
        if let Some(c) = self.cursor {
            to.cursor = Some(c);
        }
    }
}

#[derive(Debug)]
pub struct Keys {
    _global: GlobalId,
    pub visible: bool,
    /// Shown because a text field asked (hidden again when it goes).
    pub auto_shown: bool,
    pub shift: bool,
    pub symbols: bool,
    /// The key under the pointer, and the last key pressed with when.
    pub hover: Option<usize>,
    pub pressed: Option<(usize, f64)>,
    /// Text-input objects, and the one enabled on the focused surface.
    inputs: Vec<ZwpTextInputV3>,
    active: Option<ZwpTextInputV3>,
    entered: Option<WlSurface>,
    pub purpose: Option<ContentPurpose>,
    pub last_input: InputKind,
    /// What was typed through the panel (for `keys.state`).
    pub typed: u64,
}

impl Keys {
    pub fn new(dh: &DisplayHandle) -> Self {
        Self {
            _global: dh.create_global::<Neon, ZwpTextInputManagerV3, _>(2, ()),
            visible: false,
            auto_shown: false,
            shift: false,
            symbols: false,
            hover: None,
            pressed: None,
            inputs: Vec::new(),
            active: None,
            entered: None,
            purpose: None,
            last_input: InputKind::Keyboard,
            typed: 0,
        }
    }

    pub fn text_input_active(&self) -> bool {
        self.active.as_ref().is_some_and(Resource::is_alive)
    }

    /// The surface whose text field is active.
    pub fn text_input_surface(&self) -> Option<&WlSurface> {
        self.entered.as_ref().filter(|_| self.text_input_active())
    }
}

impl Neon {
    /// The panel and its keys, when shown.
    pub fn keys_layout(&self) -> Option<(Rect, Vec<KeyRect>)> {
        if !self.keys.visible {
            return None;
        }
        let panel = panel_rect(self.grid.layout.output, self.cfg.keys.height);
        let symbols = self.keys.symbols
            || matches!(
                self.keys.purpose,
                Some(ContentPurpose::Digits | ContentPurpose::Number | ContentPurpose::Phone | ContentPurpose::Pin)
            );
        Some((panel, layout_keys(panel, &rows(self.keys_letters(), symbols))))
    }

    /// The panel area (pointer input there belongs to the keyboard).
    pub fn keys_panel(&self) -> Option<Rect> {
        self.keys_layout().map(|(p, _)| p)
    }

    pub fn keys_show(&mut self, show: bool, auto: bool) {
        if !self.cfg.keys.enabled && show {
            return;
        }
        if self.keys.visible != show {
            self.keys.visible = show;
            self.keys.auto_shown = show && auto;
            self.keys.hover = None;
            if !show {
                self.keys.shift = false;
                self.keys.symbols = false;
            }
            self.ipc.emit("keys.visible", serde_json::json!({"visible": show, "auto": auto}));
            // Windows make room for the panel.
            if self.cfg.keys.resize_windows {
                self.configure_all();
            }
            self.dirty = true;
        }
    }

    /// The pointer moved over the panel.
    pub fn keys_hover(&mut self, p: Point) {
        let hit = self.keys_layout().and_then(|(_, keys)| keys.iter().position(|k| k.rect.contains(p)));
        if hit != self.keys.hover {
            self.keys.hover = hit;
            self.dirty = true;
        }
    }

    /// A click on the panel.
    pub fn keys_click(&mut self, p: Point) {
        let Some((_, keys)) = self.keys_layout() else { return };
        if let Some(i) = keys.iter().position(|k| k.rect.contains(p)) {
            self.keys.pressed = Some((i, self.now()));
            let key = keys[i].key.clone();
            self.keys_press(&key);
        }
    }

    /// Press a key of the panel.
    pub fn keys_press(&mut self, key: &Key) {
        match key {
            Key::Shift => self.keys.shift = !self.keys.shift,
            Key::Page => self.keys.symbols = !self.keys.symbols,
            Key::Hide => self.keys_show(false, false),
            Key::Char(c) => {
                let c = if self.keys.shift { c.to_uppercase().next().unwrap_or(*c) } else { *c };
                self.keys_type(&c.to_string());
                // Shift is for one letter.
                self.keys.shift = false;
            }
            Key::Space => self.keys_type(" "),
            Key::Backspace => {
                if !self.text_input_delete() {
                    self.inject_key(14, false);
                }
            }
            Key::Enter => self.inject_key(28, false),
            Key::Left => self.inject_key(105, false),
            Key::Right => self.inject_key(106, false),
        }
        self.ipc.emit("keys.pressed", serde_json::json!({"key": key.name()}));
        self.dirty = true;
    }

    /// Type text: committed through text-input when the focused field uses
    /// it, else as key presses.
    pub fn keys_type(&mut self, text: &str) {
        self.keys.typed += text.chars().count() as u64;
        if self.text_input_commit(text) {
            return;
        }
        for c in text.chars() {
            match us_key(c) {
                Some((code, shift)) => self.inject_key(code, shift),
                None => tracing::debug!("no key for {c:?} without text-input"),
            }
        }
    }

    /// Press and release an evdev key in the focused client (with Shift),
    /// bypassing hotkeys.
    pub fn inject_key(&mut self, code: u32, shift: bool) {
        let keyboard = self.seat.get_keyboard().expect("keyboard");
        let time = self.now() as u32;
        let send = |neon: &mut Neon, code: u32, state: KeyState| {
            keyboard.input::<(), _>(neon, (code + 8).into(), state, SERIAL_COUNTER.next_serial(), time, |_, _, _| {
                FilterResult::Forward
            });
        };
        if shift {
            send(self, 42, KeyState::Pressed);
        }
        send(self, code, KeyState::Pressed);
        send(self, code, KeyState::Released);
        if shift {
            send(self, 42, KeyState::Released);
        }
    }

    /// Commit text to the active text-input; false when there is none.
    fn text_input_commit(&mut self, text: &str) -> bool {
        let Some(ti) = self.keys.active.clone().filter(Resource::is_alive) else { return false };
        let serial = ti.data::<TextInputData>().map_or(0, |d| *d.serial.lock().expect("not poisoned"));
        ti.commit_string(Some(text.to_owned()));
        ti.done(serial);
        true
    }

    /// Delete the character before the cursor through text-input.
    fn text_input_delete(&mut self) -> bool {
        let Some(ti) = self.keys.active.clone().filter(Resource::is_alive) else { return false };
        let serial = ti.data::<TextInputData>().map_or(0, |d| *d.serial.lock().expect("not poisoned"));
        ti.delete_surrounding_text(1, 0);
        ti.done(serial);
        true
    }

    /// An input method's edit, applied to the active text-input: delete
    /// around the cursor, insert, show a preedit; then `done`.
    pub fn text_input_apply(
        &mut self,
        delete: Option<(u32, u32)>,
        commit: Option<String>,
        preedit: Option<(String, i32, i32)>,
    ) {
        let Some(ti) = self.keys.active.clone().filter(Resource::is_alive) else { return };
        let serial = ti.data::<TextInputData>().map_or(0, |d| *d.serial.lock().expect("not poisoned"));
        if let Some((t, begin, end)) = preedit.filter(|(t, _, _)| !t.is_empty()) {
            ti.preedit_string(Some(t), begin, end);
        }
        if let Some((before, after)) = delete {
            ti.delete_surrounding_text(before, after);
        }
        if let Some(t) = commit {
            ti.commit_string(Some(t));
        }
        ti.done(serial);
    }

    /// Keyboard focus moved: text-input `leave`/`enter`.
    pub fn text_input_focus(&mut self, surface: Option<&WlSurface>) {
        if self.keys.entered.as_ref() == surface {
            return;
        }
        if let Some(old) = self.keys.entered.take() {
            for ti in self.keys.inputs.iter().filter(|t| t.is_alive() && t.id().same_client_as(&old.id())) {
                ti.leave(&old);
            }
        }
        if self.keys.active.take().is_some() {
            self.ime_field(false, FieldState::default());
            if self.keys.auto_shown {
                self.keys_show(false, true);
            }
        }
        self.keys.purpose = None;
        if let Some(new) = surface {
            for ti in self.keys.inputs.iter().filter(|t| t.is_alive() && t.id().same_client_as(&new.id())) {
                ti.enter(new);
            }
            self.keys.entered = Some(new.clone());
        }
    }

    /// Should a text field showing up open the keyboard?
    fn keys_auto(&self) -> bool {
        match self.cfg.keys.auto_show {
            KeysAutoShow::Always => true,
            KeysAutoShow::Never => false,
            KeysAutoShow::Couch => self.keys.last_input == InputKind::Couch,
        }
    }

    pub fn keys_state(&self) -> serde_json::Value {
        let keys = self.keys_layout().map(|(_, k)| k).unwrap_or_default();
        serde_json::json!({
            "visible": self.keys.visible,
            "auto_shown": self.keys.auto_shown,
            "shift": self.keys.shift,
            "symbols": self.keys.symbols,
            "text_input": self.keys.text_input_active(),
            "purpose": self.keys.purpose.map(|p| format!("{p:?}").to_lowercase()),
            "typed": self.keys.typed,
            "panel": self.keys_panel(),
            "keys": keys.iter().map(|k| serde_json::json!({"key": k.key.name(), "rect": k.rect})).collect::<Vec<_>>(),
        })
    }
}

// ───────────────────────────── text-input-v3 ─────────────────────────────

impl GlobalDispatch<ZwpTextInputManagerV3, ()> for Neon {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZwpTextInputManagerV3>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwpTextInputManagerV3, ()> for Neon {
    fn request(
        neon: &mut Self,
        _: &Client,
        _: &ZwpTextInputManagerV3,
        request: zwp_text_input_manager_v3::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_text_input_manager_v3::Request::GetTextInput { id, .. } = request {
            let ti = data_init.init(id, TextInputData::default());
            // Already focused: enter at once.
            if let Some(s) = neon.keys.entered.clone()
                && ti.id().same_client_as(&s.id())
            {
                ti.enter(&s);
            }
            neon.keys.inputs.push(ti);
        }
    }
}

impl Dispatch<ZwpTextInputV3, TextInputData> for Neon {
    fn request(
        neon: &mut Self,
        _: &Client,
        ti: &ZwpTextInputV3,
        request: zwp_text_input_v3::Request,
        data: &TextInputData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use zwp_text_input_v3::Request;
        match request {
            Request::Enable => {
                *data.pending_enable.lock().expect("not poisoned") = Some(true);
                *data.pending_field.lock().expect("not poisoned") =
                    PendingField { reset: true, ..PendingField::default() };
            }
            Request::Disable => *data.pending_enable.lock().expect("not poisoned") = Some(false),
            Request::SetContentType { hint, purpose } => {
                let purpose = purpose.into_result().ok();
                *data.pending_purpose.lock().expect("not poisoned") = purpose;
                data.pending_field.lock().expect("not poisoned").content =
                    Some((hint.into_result().map_or(0, |h| h.bits()), purpose.map_or(0, u32::from)));
            }
            Request::SetSurroundingText { text, cursor, anchor } => {
                data.pending_field.lock().expect("not poisoned").surrounding = Some((text, cursor, anchor));
            }
            Request::SetTextChangeCause { cause } => {
                data.pending_field.lock().expect("not poisoned").cause = cause.into_result().ok().map(u32::from);
            }
            Request::SetCursorRectangle { x, y, width, height } => {
                data.pending_field.lock().expect("not poisoned").cursor = Some((x, y, width, height));
            }
            Request::ShowInputPanel => neon.keys_show(true, false),
            Request::HideInputPanel => neon.keys_show(false, false),
            Request::Commit => {
                *data.serial.lock().expect("not poisoned") += 1;
                let focused = neon.keys.entered.as_ref().is_some_and(|s| s.id().same_client_as(&ti.id()));
                if let Some(p) = data.pending_purpose.lock().expect("not poisoned").take() {
                    neon.keys.purpose = Some(p);
                    neon.dirty = true;
                }
                let field = {
                    let mut f = data.field.lock().expect("not poisoned");
                    std::mem::take(&mut *data.pending_field.lock().expect("not poisoned")).apply(&mut f);
                    f.clone()
                };
                let enable = data.pending_enable.lock().expect("not poisoned").take();
                match enable {
                    Some(true) if focused => {
                        neon.keys.active = Some(ti.clone());
                        neon.ipc.emit("keys.text_input", serde_json::json!({"active": true}));
                        if neon.keys_auto() {
                            neon.keys_show(true, true);
                        }
                    }
                    Some(false) if neon.keys.active.as_ref() == Some(ti) => {
                        neon.keys.active = None;
                        neon.keys.purpose = None;
                        neon.ipc.emit("keys.text_input", serde_json::json!({"active": false}));
                        if neon.keys.auto_shown {
                            neon.keys_show(false, true);
                        }
                    }
                    _ => {}
                }
                if neon.keys.active.as_ref() == Some(ti) {
                    neon.ime_field(true, field);
                } else if enable == Some(false) {
                    neon.ime_field(false, FieldState::default());
                }
            }
            _ => {}
        }
    }

    fn destroyed(neon: &mut Self, _: ClientId, ti: &ZwpTextInputV3, _: &TextInputData) {
        neon.keys.inputs.retain(|t| t != ti);
        if neon.keys.active.as_ref() == Some(ti) {
            neon.keys.active = None;
            neon.ime_field(false, FieldState::default());
            if neon.keys.auto_shown {
                neon.keys_show(false, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts() {
        let out = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let panel = panel_rect(out, 0.38);
        assert_eq!(panel.bottom(), 1080.0);
        let keys = layout_keys(panel, &rows(KeysLayout::Qwerty, false));
        assert_eq!(keys.len(), 11 + 10 + 11 + 5);
        assert!(keys.iter().all(|k| panel.contains(Point::new(k.rect.x + 1.0, k.rect.y + 1.0))));
        // No overlaps within a row, and the space bar is the widest key.
        for w in keys.windows(2) {
            if (w[0].rect.y - w[1].rect.y).abs() < 0.5 {
                assert!(w[0].rect.right() <= w[1].rect.x + 1e-6);
            }
        }
        let space = keys.iter().find(|k| k.key == Key::Space).unwrap();
        assert!(keys.iter().all(|k| k.rect.w <= space.rect.w));
        assert_eq!(rows(KeysLayout::Azerty, false)[0][0].0, Key::Char('a'));
        assert_eq!(rows(KeysLayout::Qwertz, false)[2][1].0, Key::Char('y'));
        assert_eq!(rows(KeysLayout::Qwerty, true)[0][0].0, Key::Char('1'));
    }

    #[test]
    fn keys_for_clients_without_text_input() {
        assert_eq!(us_key('a'), Some((30, false)));
        assert_eq!(us_key('Q'), Some((16, true)));
        assert_eq!(us_key('1'), Some((2, false)));
        assert_eq!(us_key('!'), Some((2, true)));
        assert_eq!(us_key(' '), Some((57, false)));
        assert_eq!(us_key('?'), Some((53, true)));
        assert_eq!(us_key('é'), None);
        assert_eq!(Key::from_name("backspace"), Some(Key::Backspace));
        assert_eq!(Key::from_name("x"), Some(Key::Char('x')));
        assert_eq!(Key::from_name("xy"), None);
        assert_eq!(Key::Char('a').label(true), "A");
    }
}
