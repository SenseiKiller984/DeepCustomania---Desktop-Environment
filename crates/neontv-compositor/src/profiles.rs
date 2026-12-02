//! NeonAvatar in the shell: the active profile's avatar and name at the top
//! left of the grid (`profiles.show_on_grid`; selecting it asks who is
//! here), and "Who's here?" after start-up when there are several profiles
//! (`profiles.pick_at_start`). Profiles themselves live in neontvd
//! (`profile.*`).

use crate::state::Neon;
use neontv_grid::{Dir, Rect, View};
use serde_json::{Value, json};

#[derive(Debug, Default)]
pub struct Profiles {
    /// `profile.list` from neontvd.
    pub list: Value,
    /// The picker, while it shows: the highlighted profile.
    pub picker: Option<usize>,
    /// Ask once the list arrives (start-up finished before it did).
    pub ask_when_loaded: bool,
    /// Asked already this session.
    pub asked: bool,
}

impl Profiles {
    pub fn all(&self) -> Vec<Value> {
        self.list["profiles"].as_array().cloned().unwrap_or_default()
    }

    pub fn active(&self) -> Option<Value> {
        let id = self.list["active"].as_str()?;
        self.all().into_iter().find(|p| p["id"] == id)
    }
}

/// A profile's avatar as SVG.
pub fn avatar_svg(profile: &Value, size: u32) -> String {
    let a: neontv_assets::avatar::Avatar = serde_json::from_value(profile["avatar"].clone()).unwrap_or_default();
    neontv_assets::avatar::svg(&a.clamped(), size)
}

/// Where picker card `i` of `n` sits on a screen `area`.
pub fn card_rect(area: Rect, i: usize, n: usize) -> Rect {
    let w = (area.w * 0.14).clamp(140.0, 220.0);
    let h = w * 1.3;
    let gap = w * 0.18;
    let total = n as f64 * w + (n.saturating_sub(1)) as f64 * gap;
    let x0 = area.x + (area.w - total) / 2.0;
    Rect::new(x0 + i as f64 * (w + gap), area.y + area.h * 0.5 - h * 0.45, w, h)
}

/// The avatar chip at the top left of the grid.
pub fn chip_rect(area: Rect) -> Rect {
    let d = (area.h * 0.05).clamp(32.0, 64.0);
    Rect::new(area.x + area.w * 0.035, area.y + area.h * 0.022, d, d)
}

impl Neon {
    /// `profile.list` (or a change) arrived.
    pub fn profiles_loaded(&mut self, v: Value) {
        self.profiles.list = v;
        let n = self.profiles.all().len();
        if let Some(sel) = self.profiles.picker {
            if n == 0 {
                self.profiles.picker = None;
            } else if sel >= n {
                self.profiles.picker = Some(n - 1);
            }
        }
        if self.profiles.ask_when_loaded {
            self.profiles.ask_when_loaded = false;
            self.maybe_ask_who();
        }
        self.dirty = true;
    }

    /// After start-up: ask who is here, if that is wanted.
    pub fn maybe_ask_who(&mut self) {
        if self.profiles.asked || !self.cfg.profiles.pick_at_start {
            return;
        }
        if self.profiles.list.is_null() {
            self.profiles.ask_when_loaded = true;
            return;
        }
        if self.profiles.all().len() >= 2 {
            self.profiles.asked = true;
            self.open_picker();
        }
    }

    pub fn open_picker(&mut self) {
        let all = self.profiles.all();
        if all.is_empty() {
            return;
        }
        let active = self.profiles.list["active"].as_str().unwrap_or_default();
        let sel = all.iter().position(|p| p["id"] == active).unwrap_or(0);
        self.profiles.picker = Some(sel);
        self.ipc.emit("picker.changed", json!({"open": true}));
        self.dirty = true;
    }

    pub fn close_picker(&mut self) {
        if self.profiles.picker.take().is_some() {
            self.ipc.emit("picker.changed", json!({"open": false}));
            self.dirty = true;
        }
    }

    /// Choose profile `i` and close the picker.
    pub fn pick_profile(&mut self, i: usize) {
        let Some(p) = self.profiles.all().get(i).cloned() else { return };
        if self.ipc.connected() {
            self.ipc.call(
                "profile.select",
                json!({"id": p["id"]}),
                crate::ipc::Pending::Ignore("profile.select".into()),
            );
        }
        // Show it at once.
        self.profiles.list["active"] = p["id"].clone();
        self.close_picker();
    }

    /// A key action while the picker shows.
    pub fn picker_key(&mut self, a: &crate::input::KeyAction) {
        use crate::input::KeyAction as K;
        let n = self.profiles.all().len();
        let Some(sel) = self.profiles.picker else { return };
        match a {
            K::Nav(Dir::Left) | K::Page(-1) => self.profiles.picker = Some((sel + n - 1) % n.max(1)),
            K::Nav(Dir::Right) | K::Page(1) => self.profiles.picker = Some((sel + 1) % n.max(1)),
            K::Activate => self.pick_profile(sel),
            K::Back | K::Home => self.close_picker(),
            _ => {}
        }
        self.dirty = true;
    }

    /// A click while the picker shows: the card under the pointer.
    pub fn picker_click(&mut self) {
        let area = self.grid.layout.output;
        let n = self.profiles.all().len();
        let p = self.pointer_location;
        match (0..n).find(|i| card_rect(area, *i, n).contains(neontv_grid::Point::new(p.x, p.y))) {
            Some(i) => self.pick_profile(i),
            None => self.close_picker(),
        }
    }

    /// The pointer moved: highlight the card under it.
    pub fn picker_hover(&mut self) {
        let Some(sel) = self.profiles.picker else { return };
        let area = self.grid.layout.output;
        let n = self.profiles.all().len();
        let p = self.pointer_location;
        if let Some(i) = (0..n).find(|i| card_rect(area, *i, n).contains(neontv_grid::Point::new(p.x, p.y)))
            && i != sel
        {
            self.profiles.picker = Some(i);
            self.dirty = true;
        }
    }

    /// Whether the grid's avatar chip is under the pointer.
    pub fn on_profile_chip(&self) -> bool {
        if !self.cfg.profiles.show_on_grid || self.profiles.active().is_none() || *self.grid.view() != View::Grid {
            return false;
        }
        let p = self.pointer_location;
        chip_rect(self.grid.layout.output).contains(neontv_grid::Point::new(p.x, p.y))
    }

    pub fn profiles_json(&self) -> Value {
        json!({
            "active": self.profiles.list["active"],
            "count": self.profiles.all().len(),
            "picker": self.profiles.picker,
            "chip": self.cfg.profiles.show_on_grid && self.profiles.active().is_some(),
        })
    }
}
