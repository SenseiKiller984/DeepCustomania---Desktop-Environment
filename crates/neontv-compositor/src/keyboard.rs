//! Keyboard layouts: the layouts of `input.keyboard.layout` (with their
//! variants), which one is active, switching (`$leader+space`,
//! `keyboard.next`, or any XKB `grp:` option, which xkb handles itself and
//! we notice), and telling the user: an on-screen display and a short code
//! at the top right of the grid. NeonKeys follows the active layout when
//! `keys.layout` is `auto`.

use crate::state::Neon;
use neontv_config::schema::KeysLayout;
use serde_json::{Value, json};
use smithay::input::keyboard::Layout;

/// The configured layouts' codes (`us`, `de`, …), as many as there are.
pub fn codes(layout: &str) -> Vec<String> {
    let v: Vec<String> = layout.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
    if v.is_empty() { vec!["us".into()] } else { v }
}

/// The letter arrangement of a layout code, for NeonKeys.
pub fn letters_of(code: &str) -> KeysLayout {
    match code {
        "de" | "at" | "ch" | "cz" | "sk" | "hu" | "si" | "hr" | "rs" | "ba" | "li" | "lu" => KeysLayout::Qwertz,
        "fr" | "be" => KeysLayout::Azerty,
        _ => KeysLayout::Qwerty,
    }
}

impl Neon {
    /// The keymap's layouts (their names) and the active one.
    pub fn keyboard_layouts(&mut self) -> (Vec<String>, u32) {
        let keyboard = self.seat.get_keyboard().expect("keyboard");
        keyboard.with_xkb_state(self, |ctx| {
            let xkb = ctx.xkb().lock().unwrap();
            let names = xkb.layouts().map(|l| xkb.layout_name(l).to_owned()).collect();
            (names, xkb.active_layout().0)
        })
    }

    /// Switch to layout `index`.
    pub fn set_keyboard_layout(&mut self, index: u32) -> Result<(), String> {
        let (names, _) = self.keyboard_layouts();
        if index as usize >= names.len() {
            return Err(format!("there are {} layouts", names.len()));
        }
        let keyboard = self.seat.get_keyboard().expect("keyboard");
        keyboard.with_xkb_state(self, |mut ctx| ctx.set_layout(Layout(index)));
        self.layout_changed(index);
        Ok(())
    }

    /// Cycle through the layouts.
    pub fn next_keyboard_layout(&mut self, delta: i32) -> Result<(), String> {
        let (names, active) = self.keyboard_layouts();
        let n = names.len() as i32;
        if n < 2 {
            return Err("only one keyboard layout is configured".into());
        }
        self.set_keyboard_layout(((active as i32 + delta).rem_euclid(n)) as u32)
    }

    /// After a key: did xkb switch layouts (a `grp:` option)?
    pub fn check_layout(&mut self, active: u32) {
        if active != self.kbd_layout {
            self.layout_changed(active);
        }
    }

    fn layout_changed(&mut self, index: u32) {
        let changed = index != self.kbd_layout;
        self.kbd_layout = index;
        let (names, _) = self.keyboard_layouts();
        let name = names.get(index as usize).cloned().unwrap_or_default();
        let code = codes(&self.cfg.input.keyboard.layout).get(index as usize).cloned().unwrap_or_default();
        if changed {
            self.ipc.emit("keyboard.layout", json!({"index": index, "name": name, "code": code}));
            if self.cfg.input.keyboard.layout_osd {
                self.osd = Some((crate::osd::Osd::Text(format!("⌨  {name}")), self.now()));
            }
        }
        self.dirty = true;
    }

    /// The letters NeonKeys shows.
    pub fn keys_letters(&self) -> KeysLayout {
        match self.cfg.keys.layout {
            KeysLayout::Auto => {
                let code = codes(&self.cfg.input.keyboard.layout).get(self.kbd_layout as usize).cloned();
                letters_of(code.as_deref().unwrap_or("us"))
            }
            other => other,
        }
    }

    /// The short code shown on the grid, when there are several layouts.
    pub fn layout_badge(&self) -> Option<String> {
        let k = &self.cfg.input.keyboard;
        let list = codes(&k.layout);
        (k.show_layout && list.len() > 1)
            .then(|| list.get(self.kbd_layout as usize).map(|c| c.to_uppercase()))
            .flatten()
    }

    pub fn keyboard_json(&mut self) -> Value {
        let (names, active) = self.keyboard_layouts();
        let k = self.cfg.input.keyboard.clone();
        let codes = codes(&k.layout);
        let variants: Vec<String> = k.variant.split(',').map(|s| s.trim().to_owned()).collect();
        json!({
            "active": active,
            "layouts": names.iter().enumerate().map(|(i, n)| json!({
                "name": n,
                "code": codes.get(i),
                "variant": variants.get(i).filter(|v| !v.is_empty()),
            })).collect::<Vec<_>>(),
            "options": k.options,
            "repeat_rate": k.repeat_rate,
            "repeat_delay": k.repeat_delay,
            "keys_letters": match self.keys_letters() {
                KeysLayout::Qwertz => "qwertz",
                KeysLayout::Azerty => "azerty",
                _ => "qwerty",
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_codes() {
        assert_eq!(codes("us, de ,"), ["us", "de"]);
        assert_eq!(codes(""), ["us"]);
        assert_eq!(letters_of("de"), KeysLayout::Qwertz);
        assert_eq!(letters_of("fr"), KeysLayout::Azerty);
        assert_eq!(letters_of("ru"), KeysLayout::Qwerty);
    }
}
