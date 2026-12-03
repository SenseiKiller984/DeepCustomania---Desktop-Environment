//! What the Options channel shows: the items of `settings_menu.pages`, and
//! the editable rows of each item built from `config.keys` and the current
//! configuration. Independent of the UI toolkit.

use serde_json::Value;

/// A special panel shown above an item's rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extra {
    None,
    ThemePacks,
    IconPacks,
    Sounds,
    Modes,
    Hotkeys,
    System,
    Displays,
    Remotes,
    Avatars,
    Mixer,
    Power,
    Keyboard,
}

/// An Options item.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: &'static str,
    pub title: &'static str,
    pub glyph: &'static str,
    pub hint: &'static str,
    /// Configuration subtrees edited by the item.
    pub prefixes: &'static [&'static str],
    /// Subtrees left out (edited elsewhere or by the extra panel).
    pub exclude: &'static [&'static str],
    pub extra: Extra,
}

const ITEMS: &[Item] = &[
    Item {
        id: "display",
        title: "Display",
        glyph: "▣",
        hint: "Screens, arrangement, night light",
        prefixes: &["display"],
        exclude: &["display.outputs"],
        extra: Extra::Displays,
    },
    Item {
        id: "avatar",
        title: "NeonAvatar",
        glyph: "☺",
        hint: "Profiles and their avatars",
        prefixes: &["profiles"],
        exclude: &[],
        extra: Extra::Avatars,
    },
    Item {
        id: "power",
        title: "Power",
        glyph: "⚡",
        hint: "Battery, power profile, lid",
        prefixes: &["power"],
        exclude: &[],
        extra: Extra::Power,
    },
    Item {
        id: "remote",
        title: "NeonRemote",
        glyph: "◎",
        hint: "Pair remotes, calibrate, buttons",
        prefixes: &["remote"],
        exclude: &["remote.calibration"],
        extra: Extra::Remotes,
    },
    Item {
        id: "keys",
        title: "NeonKeys",
        glyph: "⌨",
        hint: "On-screen keyboard",
        prefixes: &["keys"],
        exclude: &[],
        extra: Extra::None,
    },
    Item {
        id: "audio",
        title: "Audio",
        glyph: "♪",
        hint: "Speakers, microphone, apps, music",
        prefixes: &["audio"],
        exclude: &["audio.sfx"],
        extra: Extra::Mixer,
    },
    Item {
        id: "theme",
        title: "Theme",
        glyph: "◐",
        hint: "Theme packs and colours",
        prefixes: &["theme"],
        exclude: &["theme.pack", "theme.overrides"],
        extra: Extra::ThemePacks,
    },
    Item {
        id: "icons",
        title: "Icons",
        glyph: "◆",
        hint: "Icon packs",
        prefixes: &["icons"],
        exclude: &["icons.pack"],
        extra: Extra::IconPacks,
    },
    Item {
        id: "sounds",
        title: "Sounds",
        glyph: "♫",
        hint: "Interface sound effects",
        prefixes: &["audio.sfx"],
        exclude: &[],
        extra: Extra::Sounds,
    },
    Item {
        id: "keyboard",
        title: "Keyboard",
        glyph: "⌨",
        hint: "Layouts, switching, Caps Lock, repeat, input method",
        prefixes: &["input.keyboard", "input.ime"],
        exclude: &["input.keyboard.layout", "input.keyboard.variant", "input.keyboard.options"],
        extra: Extra::Keyboard,
    },
    Item {
        id: "input",
        title: "Pointer & touchpad",
        glyph: "☝",
        hint: "Mouse, touchpad, gestures, touch screen",
        prefixes: &["input"],
        exclude: &["input.keyboard", "input.ime"],
        extra: Extra::None,
    },
    Item {
        id: "gamepad",
        title: "Gamepad",
        glyph: "◎",
        hint: "Pointer and buttons",
        prefixes: &["cursor.gamepad"],
        exclude: &[],
        extra: Extra::None,
    },
    Item {
        id: "hotkeys",
        title: "Hotkeys",
        glyph: "⌘",
        hint: "Key bindings",
        prefixes: &["hotkeys"],
        exclude: &["hotkeys.bindings"],
        extra: Extra::Hotkeys,
    },
    Item {
        id: "cursor",
        title: "Pointer",
        glyph: "➤",
        hint: "Cursor look and feel",
        prefixes: &["cursor"],
        exclude: &["cursor.gamepad"],
        extra: Extra::None,
    },
    Item {
        id: "store",
        title: "Homebrew Store",
        glyph: "⬇",
        hint: "Backends, AUR, categories",
        prefixes: &["store"],
        exclude: &[],
        extra: Extra::None,
    },
    Item {
        id: "files",
        title: "Storage",
        glyph: "▤",
        hint: "File manager",
        prefixes: &["files"],
        exclude: &[],
        extra: Extra::None,
    },
    Item {
        id: "telemetry",
        title: "Telemetry",
        glyph: "≋",
        hint: "Graphs and monitors",
        prefixes: &["telemetry"],
        exclude: &[],
        extra: Extra::None,
    },
    Item {
        id: "modes",
        title: "Modes",
        glyph: "◈",
        hint: "Classic, Store, Bare Bones…",
        prefixes: &["general.mode_cycle"],
        exclude: &[],
        extra: Extra::Modes,
    },
    Item {
        id: "system",
        title: "System",
        glyph: "ⓘ",
        hint: "Session and about",
        prefixes: &["general", "session"],
        exclude: &["general.mode", "general.mode_cycle"],
        extra: Extra::System,
    },
];

pub fn item(id: &str) -> Option<&'static Item> {
    ITEMS.iter().find(|i| i.id == id)
}

/// The items of each page (`settings_menu.pages`), unknown ids dropped and
/// empty pages removed.
pub fn pages(cfg: &Value) -> Vec<Vec<&'static Item>> {
    cfg.pointer("/settings_menu/pages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|page| {
            page.as_array().into_iter().flatten().filter_map(Value::as_str).filter_map(item).collect::<Vec<_>>()
        })
        .filter(|p| !p.is_empty())
        .collect()
}

/// How a row is edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Toggle = 0,
    Choice = 1,
    Number = 2,
    Text = 3,
    Color = 4,
    Json = 5,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub path: String,
    pub label: String,
    pub description: String,
    pub kind: RowKind,
    pub value: Value,
    pub minimum: f64,
    pub maximum: f64,
    pub step: f64,
    pub decimals: i32,
    pub choices: Vec<String>,
    /// Differs from the built-in default.
    pub modified: bool,
}

impl Row {
    /// The value as text for a field (`Text`, `Color`, `Json`).
    pub fn text(&self) -> String {
        match (&self.kind, &self.value) {
            (RowKind::Text | RowKind::Color, Value::String(s)) => s.clone(),
            (_, Value::Null) => String::new(),
            (_, v) => v.to_string(),
        }
    }

    pub fn number(&self) -> f64 {
        self.value.as_f64().unwrap_or(0.0)
    }

    pub fn chosen(&self) -> i32 {
        let v = self.value.as_str().unwrap_or_default();
        self.choices.iter().position(|c| c == v).map_or(-1, |i| i as i32)
    }

    /// Parse what was typed into a field into the value to set.
    pub fn parse(&self, input: &str) -> Result<Value, String> {
        match self.kind {
            RowKind::Text | RowKind::Color => Ok(Value::String(input.to_owned())),
            RowKind::Json => serde_json::from_str(input).map_err(|e| format!("not valid JSON: {e}")),
            RowKind::Number => input.trim().parse::<f64>().map(|f| number_value(self, f)).map_err(|e| e.to_string()),
            RowKind::Toggle => match input.trim() {
                "true" => Ok(Value::Bool(true)),
                "false" => Ok(Value::Bool(false)),
                other => Err(format!("expected true or false, got {other:?}")),
            },
            RowKind::Choice => {
                if self.choices.iter().any(|c| c == input) {
                    Ok(Value::String(input.to_owned()))
                } else {
                    Err(format!("expected one of {}", self.choices.join(", ")))
                }
            }
        }
    }
}

/// A number as the key's type wants it (integers stay integers).
pub fn number_value(row: &Row, f: f64) -> Value {
    let f = f.clamp(row.minimum, row.maximum);
    if row.decimals == 0 {
        return Value::from(f.round() as i64);
    }
    // Round to the row's precision (slider values arrive as f32).
    let scale = 10f64.powi(row.decimals);
    serde_json::json!((f * scale).round() / scale)
}

/// Look up a dotted path (plain segments only).
pub fn get<'a>(cfg: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(cfg, |v, seg| v.get(seg))
}

fn humanize(rest: &str) -> String {
    rest.split('.')
        .map(|seg| {
            let s = seg.replace('_', " ");
            let mut c = s.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" › ")
}

/// A pleasant step for a slider over `lo..hi`.
fn nice_step(lo: f64, hi: f64, integer: bool) -> f64 {
    let span = (hi - lo).abs().max(f64::EPSILON);
    let raw = span / 100.0;
    let pow = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 5.0, 10.0].iter().map(|m| m * pow).find(|s| *s >= raw).unwrap_or(pow * 10.0);
    if integer { step.max(1.0).round() } else { step }
}

fn decimals_for(step: f64) -> i32 {
    if step >= 1.0 { 0 } else { (-step.log10().floor()) as i32 }
}

/// The rows of an item: every non-table key under its prefixes, except the
/// excluded subtrees and keys inside lists or maps.
/// Whether `path` is `prefix` or inside it (by whole path segments).
pub fn under(path: &str, prefix: &str) -> bool {
    path == prefix || path.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('.'))
}

pub fn rows(item: &Item, keys: &[Value], cfg: &Value) -> Vec<Row> {
    let mut out = Vec::new();
    for k in keys {
        let path = k["path"].as_str().unwrap_or_default();
        if k["section"].as_bool() == Some(true)
            || path.contains(['<', '[', '"'])
            || !item.prefixes.iter().any(|p| under(path, p))
            || item.exclude.iter().any(|p| under(path, p))
        {
            continue;
        }
        let ty = k["type"].as_str().unwrap_or("any");
        let value = get(cfg, path).cloned().unwrap_or(Value::Null);
        let default = k.get("default").cloned().unwrap_or(Value::Null);
        let choices: Vec<String> = k["values"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.get(0).and_then(Value::as_str).map(str::to_owned))
            .collect();
        let kind = match ty {
            "boolean" => RowKind::Toggle,
            "enum" if !choices.is_empty() => RowKind::Choice,
            "integer" | "float" => RowKind::Number,
            "color" => RowKind::Color,
            "string" => RowKind::Text,
            _ => RowKind::Json,
        };
        let integer = ty == "integer";
        let current = value.as_f64().unwrap_or(0.0);
        let dflt = default.as_f64().unwrap_or(current);
        let lo = k["minimum"].as_f64().unwrap_or_else(|| current.min(dflt).min(0.0));
        let hi = k["maximum"].as_f64().unwrap_or_else(|| {
            let base = current.max(dflt).abs();
            if base == 0.0 { if integer { 100.0 } else { 1.0 } } else { base * 4.0 }
        });
        let step = if kind == RowKind::Number { nice_step(lo, hi, integer) } else { 1.0 };
        let prefix = item.prefixes.iter().filter(|p| under(path, p)).max_by_key(|p| p.len()).copied().unwrap_or("");
        let rest =
            path.strip_prefix(prefix).map(|r| r.trim_start_matches('.')).filter(|r| !r.is_empty()).unwrap_or(path);
        out.push(Row {
            path: path.to_owned(),
            label: humanize(rest),
            description: k["description"].as_str().unwrap_or_default().to_owned(),
            kind,
            modified: value != default,
            value,
            minimum: lo,
            maximum: hi,
            step,
            decimals: if integer { 0 } else { decimals_for(step) },
            choices,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn keys() -> Vec<Value> {
        serde_json::to_value(neontv_config::docs::reference()).unwrap().as_array().unwrap().clone()
    }

    fn cfg() -> Value {
        serde_json::to_value(neontv_config::Config::default()).unwrap()
    }

    #[test]
    fn default_pages() {
        let p = pages(&cfg());
        assert_eq!(p.len(), 3);
        assert_eq!(
            p[0].iter().map(|i| i.id).collect::<Vec<_>>(),
            ["display", "audio", "keyboard", "input", "theme", "icons"]
        );
        let custom = json!({"settings_menu": {"pages": [["modes", "nope"], []]}});
        let p = pages(&custom);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0][0].id, "modes");
    }

    #[test]
    fn every_item_has_rows_or_a_panel() {
        let keys = keys();
        let cfg = cfg();
        for it in ITEMS {
            let rows = rows(it, &keys, &cfg);
            assert!(!rows.is_empty() || it.extra != Extra::None, "{} has nothing to edit", it.id);
            for r in &rows {
                assert!(!it.exclude.iter().any(|e| under(&r.path, e)), "{} shows excluded {}", it.id, r.path);
                assert!(!r.modified, "{} differs from its default in the default config", r.path);
            }
        }
    }

    #[test]
    fn row_kinds_ranges_and_parsing() {
        let keys = keys();
        let mut cfg = cfg();
        cfg["theme"]["frame"]["glow_intensity"] = json!(0.25);
        let theme = rows(item("theme").unwrap(), &keys, &cfg);
        let glow = theme.iter().find(|r| r.path == "theme.frame.glow_intensity").unwrap();
        assert_eq!(glow.kind, RowKind::Number);
        assert_eq!((glow.minimum, glow.maximum), (0.0, 1.0), "range from the validator");
        assert_eq!(glow.step, 0.01);
        assert_eq!(glow.decimals, 2);
        assert_eq!(number_value(glow, f64::from(0.35f32)), json!(0.35));
        assert!(glow.modified);
        assert_eq!(glow.label, "Frame › Glow intensity");
        assert!(theme.iter().all(|r| !r.path.starts_with("theme.overrides") && r.path != "theme.pack"));
        let style = theme.iter().find(|r| r.path == "theme.frame.style").unwrap();
        assert_eq!((style.kind, style.text()), (RowKind::Text, "theme".to_owned()));
        let kind = theme.iter().find(|r| r.path == "theme.background.kind").unwrap();
        assert_eq!(kind.kind, RowKind::Choice);
        assert!(kind.chosen() >= 0);
        let color = theme.iter().find(|r| r.path == "theme.background.color").unwrap();
        assert_eq!(color.kind, RowKind::Color);
        assert!(color.text().starts_with('#'));

        let grid_rows = rows(
            &Item { id: "x", title: "x", glyph: "", hint: "", prefixes: &["grid"], exclude: &[], extra: Extra::None },
            &keys,
            &cfg,
        );
        let cols = grid_rows.iter().find(|r| r.path == "grid.columns").unwrap();
        assert_eq!((cols.kind, cols.decimals), (RowKind::Number, 0));
        assert_eq!(number_value(cols, 5.4), json!(5));
        assert_eq!(cols.parse("6").unwrap(), json!(6));
        assert!(cols.parse("six").is_err());
        let labels = grid_rows.iter().find(|r| r.path == "grid.labels").unwrap();
        assert!(labels.parse("always").is_ok() && labels.parse("sometimes").is_err());
        let json_row = grid_rows.iter().find(|r| r.kind == RowKind::Json).unwrap();
        assert!(json_row.parse("{").is_err());

        let sys = rows(item("system").unwrap(), &keys, &cfg);
        assert!(sys.iter().any(|r| r.path == "session.terminal" && r.kind == RowKind::Json));
        assert!(sys.iter().all(|r| r.path != "general.mode"));
    }

    #[test]
    fn steps() {
        assert_eq!(nice_step(0.0, 1.0, false), 0.01);
        assert_eq!(nice_step(0.0, 2400.0, true), 50.0);
        assert_eq!(nice_step(0.0, 10.0, true), 1.0);
        assert_eq!(decimals_for(0.05), 2);
        assert_eq!(humanize("bgm.fade_ms"), "Bgm › Fade ms");
    }
}
