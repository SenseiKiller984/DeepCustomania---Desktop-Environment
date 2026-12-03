//! The Keyboard item's model: the XKB registry (layouts and their variants,
//! from `evdev.lst`), the configured layouts as (layout, variant) pairs, and
//! the families of XKB options the panel offers as choices (the layout
//! switch keys, Caps Lock, the Compose key, Alt and Super).

/// A layout from the registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub code: String,
    pub name: String,
    /// (variant, description)
    pub variants: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Registry {
    pub layouts: Vec<Layout>,
}

/// A few layouts for systems without the XKB registry.
const FALLBACK: &[(&str, &str)] = &[
    ("us", "English (US)"),
    ("gb", "English (UK)"),
    ("de", "German"),
    ("fr", "French"),
    ("es", "Spanish"),
    ("it", "Italian"),
    ("pt", "Portuguese"),
    ("br", "Portuguese (Brazil)"),
    ("nl", "Dutch"),
    ("se", "Swedish"),
    ("no", "Norwegian"),
    ("dk", "Danish"),
    ("fi", "Finnish"),
    ("pl", "Polish"),
    ("cz", "Czech"),
    ("ru", "Russian"),
    ("ua", "Ukrainian"),
    ("gr", "Greek"),
    ("tr", "Turkish"),
    ("jp", "Japanese"),
    ("kr", "Korean"),
    ("cn", "Chinese"),
    ("ara", "Arabic"),
    ("il", "Hebrew"),
    ("in", "Indian"),
];

impl Registry {
    /// Parse an `evdev.lst`.
    pub fn parse(text: &str) -> Self {
        let mut layouts: Vec<Layout> = Vec::new();
        let mut section = "";
        for line in text.lines() {
            if let Some(s) = line.strip_prefix("! ") {
                section = s.trim();
                continue;
            }
            let line = line.trim();
            let Some((code, rest)) = line.split_once(char::is_whitespace) else { continue };
            let rest = rest.trim();
            match section {
                "layout" => layouts.push(Layout { code: code.into(), name: rest.into(), variants: Vec::new() }),
                "variant" => {
                    if let Some((layout, desc)) = rest.split_once(": ")
                        && let Some(l) = layouts.iter_mut().find(|l| l.code == layout)
                    {
                        l.variants.push((code.into(), desc.into()));
                    }
                }
                _ => {}
            }
        }
        Self { layouts }
    }

    /// The system's registry, else a short built-in list.
    pub fn load() -> Self {
        let path = std::env::var("NEONTV_XKB_REGISTRY").unwrap_or_else(|_| "/usr/share/X11/xkb/rules/evdev.lst".into());
        let r = std::fs::read_to_string(path).map(|t| Self::parse(&t)).unwrap_or_default();
        if r.layouts.is_empty() {
            Self {
                layouts: FALLBACK
                    .iter()
                    .map(|(c, n)| Layout { code: (*c).into(), name: (*n).into(), variants: Vec::new() })
                    .collect(),
            }
        } else {
            r
        }
    }

    pub fn get(&self, code: &str) -> Option<&Layout> {
        self.layouts.iter().find(|l| l.code == code)
    }

    /// A layout's (and variant's) name.
    pub fn describe(&self, code: &str, variant: &str) -> String {
        let Some(l) = self.get(code) else { return code.to_uppercase() };
        if variant.is_empty() {
            return l.name.clone();
        }
        l.variants
            .iter()
            .find(|(v, _)| v == variant)
            .map_or_else(|| format!("{} ({variant})", l.name), |(_, d)| d.clone())
    }

    /// Layouts matching a search (name or code), best first.
    pub fn search(&self, query: &str, limit: usize) -> Vec<&Layout> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<(u8, &Layout)> = self
            .layouts
            .iter()
            .filter_map(|l| {
                let name = l.name.to_lowercase();
                let rank = if l.code == q {
                    0
                } else if name.starts_with(&q) {
                    1
                } else if name.contains(&q) {
                    2
                } else {
                    return None;
                };
                Some((rank, l))
            })
            .collect();
        hits.sort_by_key(|(r, l)| (*r, l.name.clone()));
        hits.into_iter().take(limit).map(|(_, l)| l).collect()
    }
}

/// `layout` and `variant` strings → (layout, variant) pairs.
pub fn pairs(layout: &str, variant: &str) -> Vec<(String, String)> {
    let vs: Vec<&str> = variant.split(',').collect();
    layout
        .split(',')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .enumerate()
        .map(|(i, l)| (l.to_owned(), vs.get(i).map_or("", |v| v.trim()).to_owned()))
        .collect()
}

/// Pairs → `layout` and `variant` strings (`variant` empty when no layout has one).
pub fn join(pairs: &[(String, String)]) -> (String, String) {
    let layout = pairs.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>().join(",");
    let variant = if pairs.iter().all(|(_, v)| v.is_empty()) {
        String::new()
    } else {
        pairs.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>().join(",")
    };
    (layout, variant)
}

/// The option families the panel offers: (id, title, choices (value, label)).
/// An option family: its id, its title, and its choices (value, label).
pub type Family = (&'static str, &'static str, &'static [(&'static str, &'static str)]);

pub const FAMILIES: &[Family] = &[
    (
        "switch",
        "Switch layouts with",
        &[
            ("", "Super+Space"),
            ("grp:alt_shift_toggle", "Alt+Shift"),
            ("grp:ctrl_shift_toggle", "Ctrl+Shift"),
            ("grp:shifts_toggle", "Both Shift keys"),
            ("grp:caps_toggle", "Caps Lock"),
            ("grp:toggle", "Right Alt"),
        ],
    ),
    (
        "caps",
        "Caps Lock",
        &[
            ("", "Caps Lock"),
            ("ctrl:nocaps", "Ctrl"),
            ("caps:escape", "Escape"),
            ("ctrl:swapcaps", "Swap with Ctrl"),
            ("caps:backspace", "Backspace"),
            ("caps:none", "Off"),
        ],
    ),
    (
        "compose",
        "Compose key",
        &[
            ("", "None"),
            ("compose:ralt", "Right Alt"),
            ("compose:rctrl", "Right Ctrl"),
            ("compose:menu", "Menu"),
            ("compose:rwin", "Right Super"),
        ],
    ),
    ("altwin", "Alt and Super", &[("", "As printed"), ("altwin:swap_alt_win", "Swapped")]),
];

/// Whether an XKB option belongs to a family.
fn in_family(family: &str, opt: &str) -> bool {
    match family {
        "switch" => opt.starts_with("grp:"),
        "caps" => opt.starts_with("caps:") || opt == "ctrl:nocaps" || opt == "ctrl:swapcaps",
        "compose" => opt.starts_with("compose:"),
        "altwin" => opt.starts_with("altwin:"),
        _ => false,
    }
}

/// The family's value in an options string ("" when none).
pub fn option_value(options: &str, family: &str) -> String {
    options.split(',').map(str::trim).find(|o| in_family(family, o)).unwrap_or_default().to_owned()
}

/// The options string with the family set to `value` (others kept).
pub fn set_option(options: &str, family: &str, value: &str) -> String {
    let mut out: Vec<&str> =
        options.split(',').map(str::trim).filter(|o| !o.is_empty() && !in_family(family, o)).collect();
    if !value.is_empty() {
        out.push(value);
    }
    out.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LST: &str = "! model\n  pc105  Generic 105-key PC\n\n! layout\n  us              English (US)\n  de              German\n\n! variant\n  intl            us: English (US, intl., with dead keys)\n  nodeadkeys      de: German (no dead keys)\n\n! option\n  grp                  Switching to another layout\n";

    #[test]
    fn registry() {
        let r = Registry::parse(LST);
        assert_eq!(r.layouts.len(), 2);
        assert_eq!(r.get("de").unwrap().variants, [("nodeadkeys".to_owned(), "German (no dead keys)".to_owned())]);
        assert_eq!(r.describe("us", ""), "English (US)");
        assert_eq!(r.describe("us", "intl"), "English (US, intl., with dead keys)");
        assert_eq!(r.describe("xx", ""), "XX");
        assert_eq!(r.search("ger", 5)[0].code, "de");
        assert_eq!(r.search("us", 5)[0].code, "us");
        assert!(r.search("", 5).is_empty());
        assert!(!Registry::load().layouts.is_empty());
    }

    #[test]
    fn layouts_and_options() {
        assert_eq!(pairs("us,de", ",nodeadkeys"), [("us".into(), String::new()), ("de".into(), "nodeadkeys".into())]);
        assert_eq!(pairs("us", ""), [("us".to_owned(), String::new())]);
        assert_eq!(join(&pairs("us,de", "")), ("us,de".into(), String::new()));
        assert_eq!(join(&pairs("us,de", ",nodeadkeys")), ("us,de".into(), ",nodeadkeys".into()));
        let o = "caps:escape,grp:alt_shift_toggle,lv3:ralt_switch";
        assert_eq!(option_value(o, "caps"), "caps:escape");
        assert_eq!(option_value(o, "switch"), "grp:alt_shift_toggle");
        assert_eq!(option_value(o, "compose"), "");
        assert_eq!(set_option(o, "caps", "ctrl:nocaps"), "grp:alt_shift_toggle,lv3:ralt_switch,ctrl:nocaps");
        assert_eq!(set_option(o, "switch", ""), "caps:escape,lv3:ralt_switch");
        assert_eq!(set_option("", "compose", "compose:ralt"), "compose:ralt");
    }
}
