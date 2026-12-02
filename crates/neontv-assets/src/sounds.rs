//! Resolving interface sounds and music: `audio.sfx.cues` / `audio.bgm.tracks`
//! overrides, then the sound pack (`audio.sfx.pack`, normally the active
//! theme), then the built-in theme.

use crate::pack::{self, Kind};
use crate::theme::Theme;
use neontv_config::Config;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Cue names the shell plays, with what triggers them.
pub const CUES: &[(&str, &str)] = &[
    ("startup", "the sound service starts with the session"),
    ("tile_hover", "the pointer or selection moves onto a tile or button"),
    ("tile_select", "a channel opens"),
    ("back", "a channel closes or the grid returns home"),
    ("page_flip", "the grid flips to another page"),
    ("mode_switch", "the mode changes"),
    ("install_done", "a package job finishes successfully"),
    ("error", "a package job fails"),
    ("tile_grab", "a tile is picked up to be moved"),
    ("tile_drop", "a moved tile is put down"),
    ("boot_ok", "NeonBoot found everything started perfectly"),
    ("boot_problem", "NeonBoot found a problem"),
    ("boot_continue", "NeonBoot is left for the grid"),
];

/// Music scenes.
pub const SCENES: &[&str] = &["grid", "store", "settings", "files"];

#[derive(Clone, Debug, Default)]
pub struct SoundLibrary {
    /// Pack providing sounds (`audio.sfx.pack`).
    sfx: Option<Theme>,
    /// Active theme (music).
    theme: Option<Theme>,
    /// Built-in fallback.
    builtin: Option<Theme>,
    cues: BTreeMap<String, String>,
    tracks: BTreeMap<String, String>,
}

fn load(name: &str, dirs: &[PathBuf]) -> Option<Theme> {
    let dir = pack::find(Kind::Theme, name, dirs)?;
    Theme::load(&dir).map_err(|e| tracing::warn!("sound pack {name}: {e}")).ok()
}

impl SoundLibrary {
    pub fn new(cfg: &Config) -> Self {
        Self::with_dirs(cfg, &pack::theme_dirs())
    }

    pub fn with_dirs(cfg: &Config, dirs: &[PathBuf]) -> Self {
        let theme = load(&cfg.theme.pack, dirs);
        let sfx = match cfg.audio.sfx.pack.as_str() {
            "theme" | "" => theme.clone(),
            other => load(other, dirs).or_else(|| theme.clone()),
        };
        Self {
            sfx,
            theme,
            builtin: load(crate::DEFAULT_PACK, dirs),
            cues: cfg.audio.sfx.cues.clone(),
            tracks: cfg.audio.bgm.tracks.clone(),
        }
    }

    /// The file for a cue, if any.
    pub fn cue(&self, cue: &str) -> Option<PathBuf> {
        if let Some(p) = self.cues.get(cue) {
            let p = neontv_config::xdg::expand(p);
            return p.is_file().then_some(p);
        }
        [&self.sfx, &self.builtin]
            .into_iter()
            .flatten()
            .find_map(|t| t.manifest.sounds.get(cue).and_then(|rel| t.file(rel)))
    }

    /// The music file for a scene, if any (no built-in fallback: the
    /// default theme ships no music).
    pub fn track(&self, scene: &str) -> Option<PathBuf> {
        if let Some(p) = self.tracks.get(scene) {
            let p = neontv_config::xdg::expand(p);
            return p.is_file().then_some(p);
        }
        let t = self.theme.as_ref()?;
        t.file(t.manifest.music.get(scene)?)
    }

    /// A file inside the sound pack (or the theme, or the built-in pack),
    /// for jingles and other theme-relative paths; absolute and `~` paths
    /// as they are.
    pub fn pack_file(&self, rel: &str) -> Option<PathBuf> {
        let p = neontv_config::xdg::expand(rel);
        if p.is_absolute() {
            return p.is_file().then_some(p);
        }
        [&self.sfx, &self.theme, &self.builtin].into_iter().flatten().find_map(|t| t.file(rel))
    }

    /// Every known cue with its resolved file.
    pub fn cues(&self) -> BTreeMap<String, Option<PathBuf>> {
        let mut names: Vec<String> = CUES.iter().map(|(c, _)| (*c).to_owned()).collect();
        names.extend(self.cues.keys().cloned());
        for t in [&self.sfx, &self.builtin].into_iter().flatten() {
            names.extend(t.manifest.sounds.keys().cloned());
        }
        names.into_iter().map(|n| (n.clone(), self.cue(&n))).collect()
    }

    /// Every scene with its resolved music file.
    pub fn tracks(&self) -> BTreeMap<String, Option<PathBuf>> {
        SCENES.iter().map(|s| ((*s).to_owned(), self.track(s))).collect()
    }

    /// Name of the pack sounds come from.
    pub fn pack_name(&self) -> Option<&str> {
        self.sfx.as_ref().map(|t| t.id.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_sounds_and_overrides() {
        let Some(builtin) = crate::builtin::root() else { return };
        let dirs = vec![builtin.join("themes")];
        let mut cfg = Config::default();
        let lib = SoundLibrary::with_dirs(&cfg, &dirs);
        assert_eq!(lib.pack_name(), Some("neon-default"));
        for (cue, _) in CUES {
            assert!(lib.cue(cue).is_some_and(|p| p.is_file()), "{cue}");
        }
        assert!(lib.cue("nope").is_none());
        assert!(lib.track("grid").is_none(), "no built-in music");

        let dir = tempfile::tempdir().unwrap();
        let custom = dir.path().join("click.wav");
        std::fs::write(&custom, b"RIFF").unwrap();
        cfg.audio.sfx.cues.insert("tile_hover".into(), custom.display().to_string());
        cfg.audio.sfx.cues.insert("back".into(), "/nonexistent.wav".into());
        cfg.audio.bgm.tracks.insert("store".into(), custom.display().to_string());
        cfg.audio.sfx.pack = "missing-pack".into();
        let lib = SoundLibrary::with_dirs(&cfg, &dirs);
        assert_eq!(lib.cue("tile_hover"), Some(custom.clone()));
        assert_eq!(lib.cue("back"), None, "a broken override silences the cue");
        assert_eq!(lib.track("store"), Some(custom));
        assert!(lib.cues().contains_key("install_done"));
        assert_eq!(lib.tracks().len(), SCENES.len());
    }
}
