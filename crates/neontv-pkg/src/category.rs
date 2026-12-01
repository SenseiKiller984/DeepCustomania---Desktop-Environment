//! Assigns store categories. The AUR and pacman have no categories, so names,
//! descriptions and keywords are matched against `store.categories`.

use neontv_config::schema::Store;
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Debug)]
pub struct Categorizer {
    rules: Vec<(String, Vec<String>)>,
    fallback: String,
    overrides: BTreeMap<String, String>,
}

fn tokens(text: &str) -> Vec<String> {
    text.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).map(str::to_owned).collect()
}

/// Strip AUR build-variant suffixes (`-git`, `-bin`, …), which say how a
/// package is built, not what it is.
pub fn base_name(name: &str) -> &str {
    const SUFFIXES: &[&str] =
        &["-git", "-svn", "-hg", "-bzr", "-darcs", "-bin", "-appimage", "-nightly", "-beta", "-latest"];
    let mut n = name;
    while let Some(stripped) = SUFFIXES.iter().find_map(|s| n.strip_suffix(s)) {
        n = stripped;
    }
    n
}

impl Categorizer {
    pub fn from_settings(s: &Store) -> Self {
        Self {
            rules: s
                .categories
                .iter()
                .map(|r| (r.name.clone(), r.keywords.iter().map(|k| k.to_lowercase()).collect()))
                .collect(),
            fallback: s.fallback_category.clone(),
            overrides: s.category_overrides.clone(),
        }
    }

    /// Category for a package. `hint` is a section/category reported by the
    /// tool itself (apt sections, AppStream categories) and is used when no
    /// keyword rule matches.
    pub fn categorize(&self, name: &str, description: &str, keywords: &[String], hint: Option<&str>) -> String {
        if let Some(c) = self.overrides.get(name) {
            return c.clone();
        }
        let mut words: Vec<String> = tokens(base_name(name));
        words.extend(tokens(description));
        for k in keywords {
            words.extend(tokens(k));
        }
        let set: HashSet<&str> = words.iter().map(String::as_str).collect();
        let joined = format!(" {} ", words.join(" "));
        for (category, kws) in &self.rules {
            let hit = kws
                .iter()
                .any(|k| if k.contains(' ') { joined.contains(&format!(" {k} ")) } else { set.contains(k.as_str()) });
            if hit {
                return category.clone();
            }
        }
        if let Some(h) = hint.and_then(|h| self.hint_category(h)) {
            return h;
        }
        self.fallback.clone()
    }

    fn hint_category(&self, hint: &str) -> Option<String> {
        let h = hint.rsplit('/').next().unwrap_or(hint).to_lowercase();
        let name = match h.as_str() {
            "games" | "game" => "Games",
            "otherosfs" | "emulator" => "Emulators",
            "sound" | "audio" | "audiovideo" => "Audio",
            "video" => "Video",
            "graphics" => "Graphics",
            "web" | "net" | "mail" | "network" | "httpd" | "comm" => "Internet",
            "devel" | "libdevel" | "python" | "rust" | "golang" | "perl" | "java" | "javascript" | "editors"
            | "vcs" | "development" => "Development",
            "office" | "text" | "tex" | "doc" => "Office",
            "admin" | "kernel" | "system" | "misc" | "libs" => "System",
            "utils" | "utility" => "Utilities",
            _ => return None,
        };
        // Only map to categories the user has configured.
        (self.rules.iter().any(|(c, _)| c == name) || self.fallback == name).then(|| name.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neontv_config::Config;

    fn cat() -> Categorizer {
        Categorizer::from_settings(&Config::default().store)
    }

    #[test]
    fn categories() {
        let c = cat();
        assert_eq!(c.categorize("dolphin-emu", "A GameCube / Wii emulator", &[], None), "Emulators");
        assert_eq!(c.categorize("retroarch", "Reference frontend for the libretro API", &[], None), "Emulators");
        assert_eq!(c.categorize("supertuxkart", "Kart racing game featuring Tux", &[], None), "Games");
        assert_eq!(c.categorize("pavucontrol", "PulseAudio Volume Control", &[], None), "Audio");
        assert_eq!(
            c.categorize("ripgrep", "Search tool that recursively searches directories", &[], None),
            "Utilities"
        );
        assert_eq!(c.categorize("x", "y", &["music player".into()], None), "Audio");
        assert_eq!(c.categorize("qux", "nothing", &[], Some("universe/games")), "Games");
        // "business" must not match the "nes"-style short keywords.
        assert_eq!(c.categorize("ledger", "business accounting", &[], None), "Utilities");
        // Build-variant suffixes do not count: paru-git is not a development tool.
        assert_eq!(c.categorize("paru-git", "Feature packed AUR helper", &[], None), "Utilities");
        assert_eq!(base_name("foo-bin-git"), "foo");
    }

    #[test]
    fn overrides_win() {
        let mut s = Config::default().store;
        s.category_overrides.insert("ripgrep".into(), "Development".into());
        assert_eq!(Categorizer::from_settings(&s).categorize("ripgrep", "", &[], None), "Development");
    }
}
