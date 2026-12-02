//! Theme packs.

use crate::{AssetError, xml};
use neontv_config::types::Color;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Meta {
    pub name: String,
    pub version: String,
    pub author: String,
    pub license: String,
    pub variant: String,
    pub requires: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fonts {
    pub ui: String,
    pub title: String,
    pub label: String,
    pub mono: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FrameDef {
    /// Nine-slice frame image; empty = drawn from `theme.frame.*` settings.
    pub image: String,
    pub hover_image: String,
    /// Nine-slice insets (top, right, bottom, left) in source pixels.
    pub slice: Vec<f64>,
    /// Glow colour: a palette token or a colour.
    pub glow: String,
}

impl Default for FrameDef {
    fn default() -> Self {
        Self { image: String::new(), hover_image: String::new(), slice: vec![16.0; 4], glow: "tile_glow".into() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sprite {
    pub sheet: String,
    pub frames: u32,
    pub fps: f64,
}

impl Default for Sprite {
    fn default() -> Self {
        Self { sheet: String::new(), frames: 1, fps: 12.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Particles {
    pub count: u32,
    /// Palette token or colour.
    pub color: String,
    pub size: f64,
    pub speed: f64,
}

impl Default for Particles {
    fn default() -> Self {
        Self { count: 0, color: "accent".into(), size: 120.0, speed: 0.3 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackgroundDef {
    /// `color`, `image`, `sprite` or `shader`.
    pub kind: String,
    pub image: String,
    pub shader: String,
    pub sprite: Option<Sprite>,
    pub particles: Option<Particles>,
}

impl Default for BackgroundDef {
    fn default() -> Self {
        Self { kind: "color".into(), image: String::new(), shader: String::new(), sprite: None, particles: None }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CursorDef {
    pub pointer: String,
    pub hotspot: Vec<f64>,
}

/// `theme.toml` / `theme.xml`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Manifest {
    pub theme: Meta,
    pub palette: BTreeMap<String, Color>,
    pub fonts: Fonts,
    pub frame: FrameDef,
    pub buttons: BTreeMap<String, String>,
    pub background: BackgroundDef,
    pub cursor: CursorDef,
    pub sounds: BTreeMap<String, String>,
    pub music: BTreeMap<String, String>,
}

/// Palette tokens every theme provides (missing ones fall back to these).
pub const DEFAULT_PALETTE: &[(&str, &str)] = &[
    ("background", "#07060d"),
    ("surface", "#12101c"),
    ("surface_alt", "#1b1830"),
    ("text", "#f2ecff"),
    ("text_dim", "#9c94b8"),
    ("accent", "#ff2bd6"),
    ("accent_alt", "#00e5ff"),
    ("tile_frame", "#3a3360"),
    ("tile_glow", "#ff2bd6"),
    ("tile_label", "#f2ecff"),
    ("button", "#16132a"),
    ("button_text", "#f2ecff"),
    ("urgent", "#ff3860"),
    ("warning", "#ffb020"),
    ("success", "#39ff14"),
    ("progress", "#00e5ff"),
    ("progress_track", "#2a2545"),
    ("selection", "#ff2bd655"),
    ("cursor", "#00e5ff"),
];

/// Resolved colours: built-in defaults ⊕ theme palette ⊕ `theme.overrides`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Palette {
    pub tokens: BTreeMap<String, Color>,
}

impl Palette {
    pub fn resolve(theme: &Manifest, overrides: &BTreeMap<String, Color>) -> Self {
        let mut tokens: BTreeMap<String, Color> =
            DEFAULT_PALETTE.iter().map(|(k, v)| ((*k).to_owned(), v.parse().expect("valid default"))).collect();
        tokens.extend(theme.palette.iter().map(|(k, v)| (k.clone(), *v)));
        tokens.extend(overrides.iter().map(|(k, v)| (k.clone(), *v)));
        Self { tokens }
    }

    /// A token's colour (magenta for unknown tokens, to make mistakes visible).
    pub fn get(&self, token: &str) -> Color {
        self.tokens.get(token).copied().unwrap_or(Color::rgb(255, 0, 255))
    }

    /// A palette token or a literal colour.
    pub fn color(&self, token_or_color: &str) -> Color {
        self.tokens
            .get(token_or_color)
            .copied()
            .or_else(|| token_or_color.parse().ok())
            .unwrap_or(Color::rgb(255, 0, 255))
    }
}

/// A loaded theme pack.
#[derive(Clone, Debug)]
pub struct Theme {
    /// Directory name (what `theme.pack` refers to).
    pub id: String,
    pub dir: PathBuf,
    pub manifest: Manifest,
    /// Non-fatal problems (missing files, bad values).
    pub warnings: Vec<String>,
}

/// Manifest file of a pack directory, if any.
pub fn manifest_path(dir: &Path) -> Option<PathBuf> {
    ["theme.toml", "theme.xml"].iter().map(|f| dir.join(f)).find(|p| p.is_file())
}

impl Theme {
    pub fn load(dir: &Path) -> Result<Self, AssetError> {
        let path = manifest_path(dir).ok_or_else(|| AssetError::load(dir, "no theme.toml or theme.xml"))?;
        let text = std::fs::read_to_string(&path).map_err(|e| AssetError::load(&path, e))?;
        let value: serde_json::Value = if path.extension().is_some_and(|e| e == "xml") {
            xml::to_value(&text).map_err(|e| AssetError::load(&path, e))?
        } else {
            let table: toml::Table =
                toml::from_str(&text).map_err(|e| AssetError::load(&path, e.to_string().trim_end()))?;
            serde_json::to_value(table).map_err(|e| AssetError::load(&path, e))?
        };
        let manifest: Manifest = serde_json::from_value(value).map_err(|e| AssetError::load(&path, e))?;
        let id = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut theme = Self { id, dir: dir.to_path_buf(), manifest, warnings: Vec::new() };
        theme.warnings = theme.check();
        Ok(theme)
    }

    fn check(&self) -> Vec<String> {
        let m = &self.manifest;
        let mut w = Vec::new();
        let mut files: Vec<(&str, &str)> = vec![
            ("frame.image", &m.frame.image),
            ("frame.hover_image", &m.frame.hover_image),
            ("background.image", &m.background.image),
            ("background.shader", &m.background.shader),
            ("cursor.pointer", &m.cursor.pointer),
        ];
        if let Some(s) = &m.background.sprite {
            files.push(("background.sprite.sheet", &s.sheet));
            if s.frames == 0 {
                w.push("background.sprite.frames must be at least 1".into());
            }
        }
        for (k, v) in &m.buttons {
            files.push((k, v));
        }
        for (k, v) in m.sounds.iter().chain(&m.music) {
            files.push((k, v));
        }
        for (key, rel) in files {
            if !rel.is_empty() && !self.dir.join(rel).is_file() {
                w.push(format!("{key}: {rel} does not exist"));
            }
        }
        if m.frame.slice.len() != 4 || m.frame.slice.iter().any(|v| *v < 0.0) {
            w.push("frame.slice must be four non-negative numbers".into());
        }
        if !["color", "image", "sprite", "shader"].contains(&m.background.kind.as_str()) {
            w.push(format!("background.kind {:?} is not color, image, sprite or shader", m.background.kind));
        }
        if !["", "dark", "light"].contains(&m.theme.variant.as_str()) {
            w.push(format!("theme.variant {:?} is not dark or light", m.theme.variant));
        }
        w
    }

    /// Absolute path of a file referenced by the manifest, if set and present.
    pub fn file(&self, rel: &str) -> Option<PathBuf> {
        if rel.is_empty() {
            return None;
        }
        let p = self.dir.join(rel);
        p.is_file().then_some(p)
    }

    pub fn display_name(&self) -> &str {
        if self.manifest.theme.name.is_empty() { &self.id } else { &self.manifest.theme.name }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtin_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("builtin/themes/neon-default")
    }

    #[test]
    fn default_theme_is_complete() {
        let t = Theme::load(&builtin_dir()).unwrap();
        assert_eq!(t.display_name(), "Neon Default");
        assert!(t.warnings.is_empty(), "{:?}", t.warnings);
        assert!(t.file(&t.manifest.background.image).is_some());
        // A sound for every cue.
        assert_eq!(t.manifest.sounds.len(), crate::sounds::CUES.len());
        assert!(crate::sounds::CUES.iter().all(|(c, _)| t.manifest.sounds.contains_key(*c)));
        let p = Palette::resolve(&t.manifest, &BTreeMap::new());
        assert_eq!(p.get("accent").to_hex(), "#ff2bd6");
        assert_eq!(p.color("#123456").to_hex(), "#123456");
    }

    #[test]
    fn overrides_and_xml_themes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("theme.xml"),
            r##"<theme name="Mono" variant="light"><palette accent="#00ff00" background="#ffffff"/><frame slice="8 8 8 8" image="missing.svg"/></theme>"##,
        )
        .unwrap();
        let t = Theme::load(dir.path()).unwrap();
        assert_eq!(t.display_name(), "Mono");
        assert_eq!(t.manifest.frame.slice, vec![8.0; 4]);
        assert!(t.warnings.iter().any(|w| w.contains("missing.svg")));
        let mut ov = BTreeMap::new();
        ov.insert("accent".to_owned(), Color::rgb(1, 2, 3));
        let p = Palette::resolve(&t.manifest, &ov);
        assert_eq!(p.get("accent"), Color::rgb(1, 2, 3));
        assert_eq!(p.get("background").to_hex(), "#ffffff");
        assert_eq!(p.get("text").to_hex(), "#f2ecff", "defaults fill gaps");
    }

    #[test]
    fn broken_manifests() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Theme::load(dir.path()).is_err());
        std::fs::write(dir.path().join("theme.toml"), "[palette]\naccent = \"nope\"\n").unwrap();
        assert!(Theme::load(dir.path()).unwrap_err().to_string().contains("nope"));
    }
}
