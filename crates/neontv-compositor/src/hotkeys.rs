//! The hotkey engine: `hotkeys.bindings` parsed into key combinations, with
//! chords (`"$leader+K $leader+M"`) and per-mode bindings.

use neontv_config::Config;
use neontv_config::schema::Binding;
use smithay::input::keyboard::{Keysym, ModifiersState, xkb};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub logo: bool,
    pub altgr: bool,
}

impl Mods {
    pub fn from_state(m: &ModifiersState) -> Self {
        Self { ctrl: m.ctrl, alt: m.alt, shift: m.shift, logo: m.logo, altgr: m.iso_level3_shift }
    }
}

/// One step of a binding: modifiers plus a key, by lower-case keysym name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Combo {
    pub mods: Mods,
    pub key: String,
}

/// Lower-case canonical keysym name, the form bindings are compared in.
pub fn keysym_name(sym: Keysym) -> String {
    xkb::keysym_get_name(sym).to_lowercase()
}

/// Parse one step such as `Super+Shift+Return` (`$leader` → `leader`).
pub fn parse_combo(step: &str, leader: &str) -> Result<Combo, String> {
    let step = step.replace("$leader", leader);
    let (mods_part, key) = if let Some(rest) = step.strip_suffix("++") {
        (rest, "plus".to_owned())
    } else {
        match step.rsplit_once('+') {
            Some((m, k)) => (m, k.to_owned()),
            None => ("", step.clone()),
        }
    };
    let mut mods = Mods::default();
    for m in mods_part.split('+').filter(|m| !m.is_empty()) {
        match m.to_ascii_lowercase().as_str() {
            "super" | "logo" | "mod4" | "hyper" | "meta" => mods.logo = true,
            "ctrl" | "control" => mods.ctrl = true,
            "alt" | "mod1" => mods.alt = true,
            "shift" => mods.shift = true,
            "altgr" | "mod5" => mods.altgr = true,
            other => return Err(format!("unknown modifier {other:?} in {step:?}")),
        }
    }
    if key.is_empty() {
        return Err(format!("{step:?} has no key"));
    }
    let sym = xkb::keysym_from_name(&key, xkb::KEYSYM_CASE_INSENSITIVE);
    if sym.raw() == 0 {
        return Err(format!("unknown key {key:?} in {step:?}"));
    }
    Ok(Combo { mods, key: keysym_name(sym) })
}

#[derive(Clone, Debug)]
struct Entry {
    key: String,
    steps: Vec<Combo>,
    binding: Binding,
}

/// Result of feeding a key press.
#[derive(Clone, Debug, PartialEq)]
pub enum Match {
    /// Not a hotkey: deliver to the client.
    None,
    /// The first part of a chord: swallow and wait for the rest.
    Partial,
    /// A complete binding.
    Fire { key: String, binding: Box<Binding> },
}

#[derive(Clone, Debug, Default)]
pub struct Hotkeys {
    enabled: bool,
    entries: Vec<Entry>,
    chord_timeout_ms: f64,
    progress: Vec<Combo>,
    last_ms: f64,
}

impl Hotkeys {
    /// Parse the configured bindings. Invalid ones are skipped and reported.
    pub fn from_config(cfg: &Config) -> (Self, Vec<String>) {
        let h = &cfg.hotkeys;
        let mut errors = Vec::new();
        let mut entries = Vec::new();
        for (key, binding) in &h.bindings {
            let steps: Result<Vec<Combo>, String> = key.split_whitespace().map(|s| parse_combo(s, &h.leader)).collect();
            match steps {
                Ok(steps) if !steps.is_empty() => {
                    entries.push(Entry { key: key.clone(), steps, binding: binding.clone() })
                }
                Ok(_) => errors.push(format!("{key:?}: empty binding")),
                Err(e) => errors.push(format!("{key:?}: {e}")),
            }
        }
        // Longer chords first so a chord is not shadowed by its first step.
        entries.sort_by_key(|e| std::cmp::Reverse(e.steps.len()));
        (
            Self {
                enabled: h.enabled,
                entries,
                chord_timeout_ms: f64::from(h.chord_timeout_ms),
                progress: Vec::new(),
                last_ms: 0.0,
            },
            errors,
        )
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Feed a key press. `syms` are the pressed key's keysym names (all
    /// layouts' level-0 symbols), `mode` the active mode.
    pub fn press(&mut self, mods: Mods, syms: &[String], mode: &str, now_ms: f64) -> Match {
        if !self.enabled {
            return Match::None;
        }
        if !self.progress.is_empty() && now_ms - self.last_ms > self.chord_timeout_ms {
            self.progress.clear();
        }
        for attempt in 0..2 {
            for sym in syms {
                let combo = Combo { mods, key: sym.clone() };
                let mut seq = self.progress.clone();
                seq.push(combo);
                let active = |e: &&Entry| e.binding.modes.is_empty() || e.binding.modes.iter().any(|m| m == mode);
                if let Some(e) = self.entries.iter().filter(active).find(|e| e.steps == seq) {
                    self.progress.clear();
                    return Match::Fire { key: e.key.clone(), binding: Box::new(e.binding.clone()) };
                }
                if self
                    .entries
                    .iter()
                    .filter(active)
                    .any(|e| e.steps.len() > seq.len() && e.steps[..seq.len()] == seq[..])
                {
                    self.progress = seq;
                    self.last_ms = now_ms;
                    return Match::Partial;
                }
            }
            // A chord in progress that did not continue: start over with this key.
            if attempt == 0 && !self.progress.is_empty() {
                self.progress.clear();
                continue;
            }
            break;
        }
        Match::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neontv_config::Config;

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parsing() {
        let c = parse_combo("$leader+Shift+Return", "Super").unwrap();
        assert!(c.mods.logo && c.mods.shift && !c.mods.ctrl);
        assert_eq!(c.key, "return");
        assert_eq!(parse_combo("Ctrl++", "Super").unwrap().key, "plus");
        assert_eq!(parse_combo("F12", "Super").unwrap().key, "f12");
        assert_eq!(parse_combo("Super+q", "Super").unwrap().key, "q");
        assert_eq!(parse_combo("Super+Q", "Super").unwrap().key, "q");
        assert!(parse_combo("Bogus+K", "Super").is_err());
        assert!(parse_combo("Super+NotAKey", "Super").is_err());
    }

    #[test]
    fn defaults_parse() {
        let (h, errors) = Hotkeys::from_config(&Config::default());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(h.len(), Config::default().hotkeys.bindings.len());
    }

    #[test]
    fn matching_and_chords() {
        let mut cfg = Config::default();
        cfg.hotkeys.bindings.insert(
            "$leader+K $leader+M".into(),
            neontv_config::schema::Binding { call: "mode.set".into(), ..Default::default() },
        );
        cfg.hotkeys.bindings.insert(
            "Ctrl+Alt+T".into(),
            neontv_config::schema::Binding {
                call: "process.spawn".into(),
                modes: vec!["expert".into()],
                ..Default::default()
            },
        );
        let (mut h, _) = Hotkeys::from_config(&cfg);
        let logo = Mods { logo: true, ..Mods::default() };
        assert!(
            matches!(h.press(logo, &names(&["f1"]), "classic", 0.0), Match::Fire { ref binding, .. } if binding.call == "mode.set")
        );
        assert_eq!(h.press(Mods::default(), &names(&["f1"]), "classic", 0.0), Match::None);
        assert_eq!(h.press(logo, &names(&["k"]), "classic", 0.0), Match::Partial);
        assert!(
            matches!(h.press(logo, &names(&["m"]), "classic", 100.0), Match::Fire { ref key, .. } if key == "$leader+K $leader+M")
        );
        // Chord timeout.
        assert_eq!(h.press(logo, &names(&["k"]), "classic", 0.0), Match::Partial);
        assert_eq!(h.press(logo, &names(&["m"]), "classic", 5000.0), Match::None);
        // An interrupted chord restarts with the new key.
        assert_eq!(h.press(logo, &names(&["k"]), "classic", 0.0), Match::Partial);
        assert!(matches!(h.press(logo, &names(&["f2"]), "classic", 10.0), Match::Fire { .. }));
        // Mode-restricted bindings.
        let ca = Mods { ctrl: true, alt: true, ..Mods::default() };
        assert_eq!(h.press(ca, &names(&["t"]), "classic", 0.0), Match::None);
        assert!(matches!(h.press(ca, &names(&["t"]), "expert", 0.0), Match::Fire { .. }));
    }

    #[test]
    fn disabled() {
        let mut cfg = Config::default();
        cfg.hotkeys.enabled = false;
        let (mut h, _) = Hotkeys::from_config(&cfg);
        assert_eq!(h.press(Mods { logo: true, ..Mods::default() }, &names(&["f1"]), "classic", 0.0), Match::None);
    }
}
