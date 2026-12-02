//! The default theme and icon pack, compiled into the binary so NeonTV
//! always has a complete look even when nothing is installed. They are
//! written out to `$XDG_CACHE_HOME/neontv/builtin-<hash>/` on first use and
//! searched after every installed pack (so an installed `neon-default`
//! overrides them).

use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::OnceLock;

/// `(path relative to the builtin root, contents)`.
pub const FILES: &[(&str, &[u8])] = &[
    ("icons/neon-default/index.toml", include_bytes!("../builtin/icons/neon-default/index.toml")),
    (
        "icons/neon-default/scalable/neontv/neontv-app.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-app.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-avatar.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-avatar.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-back.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-back.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-board.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-board.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-drive.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-drive.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-file-archive.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-file-archive.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-file-audio.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-file-audio.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-file-code.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-file-code.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-file-doc.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-file-doc.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-file-exec.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-file-exec.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-file-image.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-file-image.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-file-text.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-file-text.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-file-video.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-file-video.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-file.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-file.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-files.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-files.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-folder.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-folder.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-home.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-home.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-mode-advanced.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-mode-advanced.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-mode-barebones.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-mode-barebones.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-mode-classic.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-mode-classic.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-mode-custom.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-mode-custom.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-mode-expert.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-mode-expert.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-mode-store.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-mode-store.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-monitor.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-monitor.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-options.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-options.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-page-next.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-page-next.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-page-prev.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-page-prev.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-settings.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-settings.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-storage.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-storage.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-store.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-store.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-terminal.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-terminal.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-trash.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-trash.svg"),
    ),
    (
        "icons/neon-default/scalable/neontv/neontv-visualizer.svg",
        include_bytes!("../builtin/icons/neon-default/scalable/neontv/neontv-visualizer.svg"),
    ),
    (
        "icons/neon-default/symbolic/neontv/neontv-check-symbolic.svg",
        include_bytes!("../builtin/icons/neon-default/symbolic/neontv/neontv-check-symbolic.svg"),
    ),
    (
        "themes/neon-default/backgrounds/aurora.frag",
        include_bytes!("../builtin/themes/neon-default/backgrounds/aurora.frag"),
    ),
    ("themes/neon-default/backgrounds/grid.svg", include_bytes!("../builtin/themes/neon-default/backgrounds/grid.svg")),
    ("themes/neon-default/cursor/pointer.svg", include_bytes!("../builtin/themes/neon-default/cursor/pointer.svg")),
    ("themes/neon-default/sounds/back.wav", include_bytes!("../builtin/themes/neon-default/sounds/back.wav")),
    (
        "themes/neon-default/sounds/boot_continue.wav",
        include_bytes!("../builtin/themes/neon-default/sounds/boot_continue.wav"),
    ),
    ("themes/neon-default/sounds/boot_ok.wav", include_bytes!("../builtin/themes/neon-default/sounds/boot_ok.wav")),
    (
        "themes/neon-default/sounds/boot_problem.wav",
        include_bytes!("../builtin/themes/neon-default/sounds/boot_problem.wav"),
    ),
    ("themes/neon-default/sounds/error.wav", include_bytes!("../builtin/themes/neon-default/sounds/error.wav")),
    (
        "themes/neon-default/sounds/install_done.wav",
        include_bytes!("../builtin/themes/neon-default/sounds/install_done.wav"),
    ),
    (
        "themes/neon-default/sounds/mode_switch.wav",
        include_bytes!("../builtin/themes/neon-default/sounds/mode_switch.wav"),
    ),
    ("themes/neon-default/sounds/page_flip.wav", include_bytes!("../builtin/themes/neon-default/sounds/page_flip.wav")),
    ("themes/neon-default/sounds/startup.wav", include_bytes!("../builtin/themes/neon-default/sounds/startup.wav")),
    ("themes/neon-default/sounds/tile_drop.wav", include_bytes!("../builtin/themes/neon-default/sounds/tile_drop.wav")),
    ("themes/neon-default/sounds/tile_grab.wav", include_bytes!("../builtin/themes/neon-default/sounds/tile_grab.wav")),
    (
        "themes/neon-default/sounds/tile_hover.wav",
        include_bytes!("../builtin/themes/neon-default/sounds/tile_hover.wav"),
    ),
    (
        "themes/neon-default/sounds/tile_select.wav",
        include_bytes!("../builtin/themes/neon-default/sounds/tile_select.wav"),
    ),
    ("themes/neon-default/theme.toml", include_bytes!("../builtin/themes/neon-default/theme.toml")),
];

fn content_hash() -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for (path, bytes) in FILES {
        path.hash(&mut h);
        bytes.hash(&mut h);
    }
    h.finish()
}

fn write_out() -> std::io::Result<PathBuf> {
    let root = neontv_config::xdg::cache_home().join("neontv").join(format!("builtin-{:016x}", content_hash()));
    let marker = root.join(".complete");
    if marker.exists() {
        return Ok(root);
    }
    for (rel, bytes) in FILES {
        let path = root.join(rel);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, bytes)?;
    }
    std::fs::write(&marker, b"")?;
    Ok(root)
}

/// Directory holding `themes/` and `icons/` with the built-in packs.
pub fn root() -> Option<PathBuf> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| match write_out() {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::warn!("cannot unpack the built-in theme: {e}");
            None
        }
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_list_matches_directory() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("builtin");
        let mut on_disk = Vec::new();
        let mut stack = vec![base.clone()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    on_disk.push(p.strip_prefix(&base).unwrap().to_string_lossy().into_owned());
                }
            }
        }
        on_disk.sort();
        let listed: Vec<String> = FILES.iter().map(|(p, _)| (*p).to_owned()).collect();
        assert_eq!(listed, on_disk, "regenerate src/builtin.rs after adding or removing builtin files");
    }
}
