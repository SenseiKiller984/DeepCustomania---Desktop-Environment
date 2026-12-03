//! Semantic validation beyond what deserialization checks.

use crate::path::ConfigPath;
use crate::schema::Config;
use crate::types::{Curve, FontSpec};
use serde::Serialize;
use std::collections::HashSet;

/// A validation failure at a config path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Issue {
    pub path: String,
    pub message: String,
}

/// Package backends the store knows about.
pub const KNOWN_BACKENDS: &[&str] = &["pacman", "aur", "flatpak", "apt", "fake"];

/// Modifier names accepted in hotkey bindings (case-insensitive).
pub const MODIFIERS: &[&str] =
    &["super", "logo", "mod4", "ctrl", "control", "alt", "mod1", "shift", "hyper", "meta", "altgr", "mod5"];

struct Checker {
    issues: Vec<Issue>,
    /// Numeric limits seen while checking (for `config.keys`).
    limits: Vec<(String, Option<f64>, Option<f64>)>,
}

impl Checker {
    fn fail(&mut self, path: impl Into<String>, message: impl Into<String>) {
        self.issues.push(Issue { path: path.into(), message: message.into() });
    }

    fn range(&mut self, path: &str, v: f64, lo: f64, hi: f64) {
        self.limits.push((path.to_owned(), Some(lo), Some(hi)));
        if !(lo..=hi).contains(&v) || v.is_nan() {
            self.fail(path, format!("must be between {lo} and {hi} (got {v})"));
        }
    }

    fn at_least(&mut self, path: &str, v: f64, lo: f64) {
        self.limits.push((path.to_owned(), Some(lo), None));
        if v < lo || v.is_nan() {
            self.fail(path, format!("must be at least {lo} (got {v})"));
        }
    }

    fn font(&mut self, path: &str, f: &FontSpec) {
        if f.family.trim().is_empty() {
            self.fail(format!("{path}.family"), "must not be empty");
        }
        self.limits.push((format!("{path}.size"), Some(0.0), Some(512.0)));
        self.limits.push((format!("{path}.weight"), Some(1.0), Some(1000.0)));
        if f.size <= 0.0 || f.size > 512.0 {
            self.fail(format!("{path}.size"), format!("must be in (0, 512] (got {})", f.size));
        }
        if !(1..=1000).contains(&f.weight) {
            self.fail(format!("{path}.weight"), format!("must be 1–1000 (got {})", f.weight));
        }
        self.at_least(&format!("{path}.line_height"), f.line_height, 0.5);
    }
}

/// Parse a `W:H` aspect string.
pub fn parse_aspect(s: &str) -> Option<(u32, u32)> {
    let (w, h) = s.split_once(':')?;
    let (w, h) = (w.trim().parse().ok()?, h.trim().parse().ok()?);
    (w > 0 && h > 0).then_some((w, h))
}

/// Check the syntax of a binding key such as `Ctrl+Alt+T` or `$leader+K $leader+M`.
pub fn check_hotkey(key: &str) -> Result<(), String> {
    let steps: Vec<&str> = key.split_whitespace().collect();
    if steps.is_empty() {
        return Err("empty key combination".into());
    }
    for step in steps {
        let parts: Vec<&str> = step.split('+').collect();
        // A trailing "+" means the plus key itself, e.g. "Ctrl++".
        let (mods, keysym) = if step.ends_with("++") {
            (&parts[..parts.len() - 2], "+")
        } else {
            (&parts[..parts.len() - 1], parts[parts.len() - 1])
        };
        if keysym.is_empty() {
            return Err(format!("{step:?} has no key after the modifiers"));
        }
        for m in mods {
            let lower = m.to_ascii_lowercase();
            if *m != "$leader" && !MODIFIERS.contains(&lower.as_str()) {
                return Err(format!("unknown modifier {m:?} in {step:?}"));
            }
        }
    }
    Ok(())
}

/// Validate a deserialized configuration.
pub fn validate(c: &Config) -> Vec<Issue> {
    check(c).issues
}

/// Numeric limits of keys: path → (minimum, maximum). Paths inside lists
/// and maps are not included.
pub fn limits() -> std::collections::HashMap<String, (Option<f64>, Option<f64>)> {
    check(&Config::default())
        .limits
        .into_iter()
        .filter(|(p, _, _)| !p.contains('['))
        .map(|(p, lo, hi)| (p, (lo, hi)))
        .collect()
}

fn check(c: &Config) -> Checker {
    let mut k = Checker { issues: Vec::new(), limits: Vec::new() };

    // general
    if !c.modes.contains_key(&c.general.mode) {
        k.fail("general.mode", format!("unknown mode {:?}; defined: {}", c.general.mode, mode_list(c)));
    }
    if c.general.mode_cycle.is_empty() {
        k.fail("general.mode_cycle", "must list at least one mode");
    }
    for (i, m) in c.general.mode_cycle.iter().enumerate() {
        if !c.modes.contains_key(m) {
            k.fail(format!("general.mode_cycle[{i}]"), format!("unknown mode {m:?}"));
        }
    }
    for (name, profile) in &c.modes {
        let at = ConfigPath::root().key("modes").key(name.clone());
        if !profile.inherits.is_empty() && !c.modes.contains_key(&profile.inherits) {
            k.fail(format!("{at}.inherits"), format!("unknown mode {:?}", profile.inherits));
        }
        for (p, src) in &profile.compose {
            if !c.modes.contains_key(src) {
                k.fail(format!("{at}.compose"), format!("{p:?} refers to unknown mode {src:?}"));
            }
            if p.parse::<ConfigPath>().is_err() {
                k.fail(format!("{at}.compose"), format!("invalid path {p:?}"));
            }
        }
    }

    // ipc / engine
    if c.ipc.max_message_bytes < 1024 {
        k.fail("ipc.max_message_bytes", "must be at least 1024");
    }
    if c.ipc.event_queue_limit < 16 {
        k.fail("ipc.event_queue_limit", "must be at least 16");
    }
    if c.ipc.max_clients == 0 {
        k.fail("ipc.max_clients", "must be at least 1");
    }
    if c.engine.debounce_ms > 10_000 {
        k.fail("engine.debounce_ms", "must be at most 10000");
    }

    // display / render
    k.range("display.safe_area_margin", c.display.safe_area_margin, 0.0, 0.2);
    k.range("display.default_scale", c.display.default_scale, 0.25, 8.0);
    for (name, out) in &c.display.outputs {
        let at = format!("display.outputs.{}", ConfigPath::root().key(name.clone()));
        if out.scale != 0.0 {
            k.range(&format!("{at}.scale"), out.scale, 0.25, 8.0);
        }
        if out.mode != "preferred" && parse_output_mode(&out.mode).is_none() {
            k.fail(format!("{at}.mode"), format!("expected \"preferred\" or WIDTHxHEIGHT[@HZ], got {:?}", out.mode));
        }
    }
    k.range("keys.height", c.keys.height, 0.2, 0.6);
    k.range("remote.speed", c.remote.speed, 0.2, 5.0);
    k.range("input.touchpad.scroll_factor", c.input.touchpad.scroll_factor, 0.05, 10.0);
    k.range("input.gestures.threshold", c.input.gestures.threshold, 5.0, 1000.0);
    let curve = &c.input.pointer.accel_curve;
    if curve.is_empty()
        || curve.iter().any(|[v, f]| !v.is_finite() || !f.is_finite() || *v < 0.0 || *f <= 0.0)
        || curve.windows(2).any(|w| w[1][0] <= w[0][0])
    {
        k.fail("input.pointer.accel_curve", "needs points of increasing speed with positive factors");
    }
    if c.input.ime.method == crate::schema::ImeMethod::Custom && c.input.ime.command.is_empty() {
        k.fail("input.ime.command", "is required for the `custom` input method");
    }
    k.range("clipboard.history", f64::from(c.clipboard.history), 1.0, 500.0);
    k.range("clipboard.max_mb", f64::from(c.clipboard.max_mb), 1.0, 1024.0);
    k.range("power.low_percent", f64::from(c.power.low_percent), 0.0, 100.0);
    k.range("power.critical_percent", f64::from(c.power.critical_percent), 0.0, 100.0);
    k.range("audio.volume_step", c.audio.volume_step, 0.01, 0.25);
    k.range("board.keep_days", f64::from(c.board.keep_days), 1.0, 36500.0);
    k.range("boot.check_timeout_s", f64::from(c.boot.check_timeout_s), 1.0, 120.0);
    k.range("boot.min_free_gib", c.boot.min_free_gib, 0.0, 1000.0);
    k.range("boot.min_battery", f64::from(c.boot.min_battery), 0.0, 100.0);
    k.range("remote.smoothing", c.remote.smoothing, 0.0, 0.95);
    k.range("remote.motion_speed", c.remote.motion_speed, 0.1, 10.0);
    k.at_least("remote.accel_g", c.remote.accel_g, 1.0);
    let nl = &c.display.night_light;
    k.range("display.night_light.temperature", f64::from(nl.temperature), 1000.0, 10000.0);
    k.range("display.night_light.transition_min", f64::from(nl.transition_min), 0.0, 240.0);
    for (key, v) in [("from", &nl.from), ("to", &nl.to)] {
        if parse_hhmm(v).is_none() {
            k.fail(format!("display.night_light.{key}"), format!("expected HH:MM, got {v:?}"));
        }
    }

    // theme
    k.range("theme.dim_unfocused", c.theme.dim_unfocused, 0.0, 1.0);
    k.range("theme.frame.glow_intensity", c.theme.frame.glow_intensity, 0.0, 1.0);
    k.at_least("theme.frame.width", c.theme.frame.width, 0.0);
    k.at_least("theme.frame.radius", c.theme.frame.radius, 0.0);
    k.at_least("theme.background.speed", c.theme.background.speed, 0.0);
    if c.theme.pack.trim().is_empty() {
        k.fail("theme.pack", "must not be empty");
    }

    // grid
    if !(1..=12).contains(&c.grid.columns) {
        k.fail("grid.columns", "must be 1–12");
    }
    if !(1..=12).contains(&c.grid.rows) {
        k.fail("grid.rows", "must be 1–12");
    }
    if parse_aspect(&c.grid.tile_aspect).is_none() {
        k.fail("grid.tile_aspect", format!("expected W:H, got {:?}", c.grid.tile_aspect));
    }
    k.range("grid.hover_scale", c.grid.hover_scale, 0.5, 2.0);
    k.range("grid.thumbnail_scale", c.grid.thumbnail_scale, 0.25, 2.0);
    k.at_least("grid.gap", c.grid.gap, 0.0);
    if c.grid.thumbnail_fps > 240 {
        k.fail("grid.thumbnail_fps", "must be at most 240");
    }

    // channels
    let slots = c.grid.columns * c.grid.rows;
    let mut ids = HashSet::new();
    let mut taken = HashSet::new();
    for (i, ch) in c.channels.pinned.iter().enumerate() {
        let at = format!("channels.pinned[{i}]");
        if ch.id.trim().is_empty() {
            k.fail(format!("{at}.id"), "must not be empty");
        } else if !ids.insert(ch.id.as_str()) {
            k.fail(format!("{at}.id"), format!("duplicate channel id {:?}", ch.id));
        }
        if ch.page >= c.channels.max_pages {
            k.fail(format!("{at}.page"), format!("must be below channels.max_pages ({})", c.channels.max_pages));
        }
        if let Some(slot) = ch.slot {
            if slot >= slots {
                k.fail(format!("{at}.slot"), format!("must be below {slots} (grid.columns × grid.rows)"));
            } else if !taken.insert((ch.page, slot)) {
                k.fail(format!("{at}.slot"), format!("page {} slot {slot} is already used", ch.page));
            }
        }
    }

    // windows
    k.range("windows.overlay.width", c.windows.overlay.width, 0.1, 1.0);
    k.range("windows.overlay.height", c.windows.overlay.height, 0.1, 1.0);
    k.range("windows.overlay.dim", c.windows.overlay.dim, 0.0, 1.0);
    for (i, r) in c.windows.rules.iter().enumerate() {
        if let Some(o) = r.opacity {
            k.range(&format!("windows.rules[{i}].opacity"), o, 0.0, 1.0);
        }
    }

    // animation
    k.range("animation.speed", c.animation.speed, 0.05, 20.0);
    for (name, curve) in &c.animation.curves {
        let at = format!("animation.curves.{}", ConfigPath::root().key(name.clone()));
        match curve {
            Curve::CubicBezier { x1, x2, .. } => {
                k.range(&format!("{at}.x1"), *x1, 0.0, 1.0);
                k.range(&format!("{at}.x2"), *x2, 0.0, 1.0);
            }
            Curve::Spring { stiffness, damping, mass } => {
                for (f, v) in [("stiffness", stiffness), ("damping", damping), ("mass", mass)] {
                    if *v <= 0.0 {
                        k.fail(format!("{at}.{f}"), "must be greater than 0");
                    }
                }
            }
            Curve::Steps { count } if *count == 0 => k.fail(format!("{at}.count"), "must be at least 1"),
            _ => {}
        }
    }
    if let Ok(serde_json::Value::Object(ts)) = serde_json::to_value(&c.animation.transitions) {
        for (name, t) in ts {
            let curve = t.get("curve").and_then(|v| v.as_str()).unwrap_or_default();
            if !c.animation.curves.contains_key(curve) {
                k.fail(format!("animation.transitions.{name}.curve"), format!("unknown curve {curve:?}"));
            }
        }
    }

    // cursor / input
    k.range("cursor.gamepad.deadzone", c.cursor.gamepad.deadzone, 0.0, 0.9);
    k.at_least("cursor.gamepad.acceleration", c.cursor.gamepad.acceleration, 0.1);
    k.range("cursor.tilt_max_deg", c.cursor.tilt_max_deg, 0.0, 90.0);
    if !(8..=256).contains(&c.cursor.size) {
        k.fail("cursor.size", "must be 8–256");
    }
    k.range("input.pointer.speed", c.input.pointer.speed, -1.0, 1.0);
    k.range("input.touchpad.speed", c.input.touchpad.speed, -1.0, 1.0);
    if c.input.keyboard.repeat_rate > 1000 {
        k.fail("input.keyboard.repeat_rate", "must be at most 1000");
    }

    // hotkeys
    for (key, b) in &c.hotkeys.bindings {
        let at = format!("hotkeys.bindings.{}", ConfigPath::root().key(key.clone()));
        if let Err(e) = check_hotkey(key) {
            k.fail(&at, e);
        }
        if b.call.trim().is_empty() {
            k.fail(format!("{at}.call"), "must name an IPC method");
        }
        for m in &b.modes {
            if !c.modes.contains_key(m) {
                k.fail(format!("{at}.modes"), format!("unknown mode {m:?}"));
            }
        }
    }

    // audio
    k.range("audio.sfx.volume", c.audio.sfx.volume, 0.0, 1.0);
    k.range("audio.sfx.pitch_variation", c.audio.sfx.pitch_variation, 0.0, 0.5);
    k.range("audio.bgm.volume", c.audio.bgm.volume, 0.0, 1.0);

    // fonts
    k.font("fonts.ui", &c.fonts.ui);
    k.font("fonts.title", &c.fonts.title);
    k.font("fonts.label", &c.fonts.label);
    k.font("fonts.mono", &c.fonts.mono);
    k.range("fonts.rendering.gamma", c.fonts.rendering.gamma, 0.1, 5.0);

    // icons
    if c.icons.pack.trim().is_empty() {
        k.fail("icons.pack", "must not be empty");
    }
    if !(8..=1024).contains(&c.icons.default_size) {
        k.fail("icons.default_size", "must be 8–1024");
    }

    // store
    for (i, b) in c.store.backends.iter().enumerate() {
        if !KNOWN_BACKENDS.contains(&b.as_str()) {
            k.fail(
                format!("store.backends[{i}]"),
                format!("unknown backend {b:?}; known: {}", KNOWN_BACKENDS.join(", ")),
            );
        }
    }
    if c.store.elevate.is_empty() {
        k.fail("store.elevate", "must name a command such as pkexec");
    }
    if c.store.search_limit == 0 {
        k.fail("store.search_limit", "must be at least 1");
    }
    for (i, rule) in c.store.categories.iter().enumerate() {
        if rule.name.trim().is_empty() {
            k.fail(format!("store.categories[{i}].name"), "must not be empty");
        }
    }
    for (field, url) in [("store.aur.rpc_url", &c.store.aur.rpc_url), ("store.aur.cgit_url", &c.store.aur.cgit_url)] {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            k.fail(field, "must be an http(s) URL");
        }
    }

    // telemetry / barebones / options
    if c.telemetry.sample_interval_ms < 50 {
        k.fail("telemetry.sample_interval_ms", "must be at least 50");
    }
    k.range("barebones.opacity", c.barebones.opacity, 0.0, 1.0);
    if c.settings_menu.pages.is_empty() {
        k.fail("settings_menu.pages", "must have at least one page");
    }

    // session
    if c.session.terminal.is_empty() {
        k.fail("session.terminal", "must be a command line");
    }
    for (i, a) in c.session.autostart.iter().enumerate() {
        if a.cmd.is_empty() {
            k.fail(format!("session.autostart[{i}].cmd"), "must not be empty");
        }
    }

    k
}

fn mode_list(c: &Config) -> String {
    c.modes.keys().cloned().collect::<Vec<_>>().join(", ")
}

/// Parse an output mode `WIDTHxHEIGHT[@REFRESH]`.
pub fn parse_output_mode(s: &str) -> Option<(u32, u32, Option<f64>)> {
    let (size, refresh) = match s.split_once('@') {
        Some((size, hz)) => (size, Some(hz.trim().parse::<f64>().ok().filter(|v| *v > 0.0)?)),
        None => (s, None),
    };
    let (w, h) = size.split_once('x')?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?, refresh))
}

/// Minutes after midnight for `HH:MM`.
pub fn parse_hhmm(s: &str) -> Option<u32> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        let issues = validate(&Config::default());
        assert!(issues.is_empty(), "{issues:#?}");
    }

    #[test]
    fn hotkeys() {
        assert!(check_hotkey("Super+Return").is_ok());
        assert!(check_hotkey("$leader+Shift+grave").is_ok());
        assert!(check_hotkey("Ctrl++").is_ok());
        assert!(check_hotkey("$leader+K $leader+M").is_ok());
        assert!(check_hotkey("F12").is_ok());
        assert!(check_hotkey("Hyperr+K").is_err());
        assert!(check_hotkey("Ctrl+").is_err());
        assert!(check_hotkey("").is_err());
    }

    #[test]
    fn output_modes() {
        assert_eq!(parse_output_mode("2560x1440@144"), Some((2560, 1440, Some(144.0))));
        assert_eq!(parse_output_mode("1920x1080"), Some((1920, 1080, None)));
        assert_eq!(parse_output_mode("1920x"), None);
        assert_eq!(parse_output_mode("1920x1080@0"), None);
    }

    #[test]
    fn catches_problems() {
        let mut c = Config::default();
        c.general.mode = "nope".into();
        c.grid.columns = 0;
        c.channels.pinned[1].id = c.channels.pinned[0].id.clone();
        c.animation.transitions.page_flip.curve = "missing".into();
        c.store.backends.push("zypper".into());
        let paths: Vec<String> = validate(&c).into_iter().map(|i| i.path).collect();
        for expected in [
            "general.mode",
            "grid.columns",
            "channels.pinned[1].id",
            "animation.transitions.page_flip.curve",
            "store.backends[4]",
        ] {
            assert!(paths.iter().any(|p| p == expected), "missing {expected} in {paths:?}");
        }
    }
}
