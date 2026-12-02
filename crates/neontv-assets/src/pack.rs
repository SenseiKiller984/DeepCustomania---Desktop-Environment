//! Finding and installing theme and icon packs.

use crate::{AssetError, builtin, theme};
use neontv_config::xdg;
use serde::Serialize;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Theme,
    Icons,
}

impl Kind {
    fn subdir(self) -> &'static str {
        match self {
            Kind::Theme => "themes",
            Kind::Icons => "icons",
        }
    }
}

/// Theme search directories, most important first (built-in last).
pub fn theme_dirs() -> Vec<PathBuf> {
    let mut d = vec![
        xdg::config_home().join("neontv/themes"),
        xdg::data_home().join("neontv/themes"),
        PathBuf::from("/usr/local/share/neontv/themes"),
        PathBuf::from("/usr/share/neontv/themes"),
    ];
    if let Some(b) = builtin::root() {
        d.push(b.join("themes"));
    }
    d
}

/// Icon search directories from `icons.search_paths` (built-in last).
pub fn icon_dirs(search_paths: &[String]) -> Vec<PathBuf> {
    let mut d: Vec<PathBuf> = search_paths.iter().map(|p| xdg::expand(p)).collect();
    if let Some(b) = builtin::root() {
        d.push(b.join("icons"));
    }
    d
}

/// Where `install` puts packs.
pub fn install_root(kind: Kind) -> PathBuf {
    xdg::data_home().join("neontv").join(kind.subdir())
}

fn is_pack(kind: Kind, dir: &Path) -> bool {
    match kind {
        Kind::Theme => theme::manifest_path(dir).is_some(),
        Kind::Icons => dir.join("index.toml").is_file() || dir.join("index.theme").is_file(),
    }
}

/// Directory of the pack named `name`, searching `dirs` in order.
pub fn find(kind: Kind, name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        return None;
    }
    dirs.iter().map(|d| d.join(name)).find(|p| is_pack(kind, p))
}

/// What `theme.list` / `icons.list` report.
#[derive(Clone, Debug, Serialize)]
pub struct PackInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub license: String,
    pub path: PathBuf,
    pub builtin: bool,
    pub warnings: Vec<String>,
}

fn icon_meta(dir: &Path) -> (String, String, String, String) {
    if let Ok(text) = std::fs::read_to_string(dir.join("index.toml"))
        && let Ok(v) = toml::from_str::<toml::Table>(&text)
    {
        let get =
            |k: &str| v.get("pack").and_then(|p| p.get(k)).and_then(|x| x.as_str()).unwrap_or_default().to_owned();
        return (get("name"), get("version"), get("author"), get("license"));
    }
    if let Ok(text) = std::fs::read_to_string(dir.join("index.theme")) {
        let name = text.lines().find_map(|l| l.strip_prefix("Name=")).unwrap_or_default().to_owned();
        return (name, String::new(), String::new(), String::new());
    }
    Default::default()
}

fn info(kind: Kind, dir: &Path, builtin_root: Option<&Path>) -> PackInfo {
    let id = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let builtin = builtin_root.is_some_and(|b| dir.starts_with(b));
    match kind {
        Kind::Theme => match theme::Theme::load(dir) {
            Ok(t) => {
                let m = &t.manifest.theme;
                PackInfo {
                    name: t.display_name().to_owned(),
                    version: m.version.clone(),
                    author: m.author.clone(),
                    license: m.license.clone(),
                    warnings: t.warnings.clone(),
                    id,
                    path: dir.to_path_buf(),
                    builtin,
                }
            }
            Err(e) => PackInfo {
                name: id.clone(),
                version: String::new(),
                author: String::new(),
                license: String::new(),
                warnings: vec![e.to_string()],
                id,
                path: dir.to_path_buf(),
                builtin,
            },
        },
        Kind::Icons => {
            let (name, version, author, license) = icon_meta(dir);
            PackInfo {
                name: if name.is_empty() { id.clone() } else { name },
                version,
                author,
                license,
                id,
                path: dir.to_path_buf(),
                builtin,
                warnings: Vec::new(),
            }
        }
    }
}

/// All packs found in `dirs`; a name found earlier shadows later ones.
pub fn list(kind: Kind, dirs: &[PathBuf]) -> Vec<PackInfo> {
    let builtin_root = builtin::root();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for d in dirs {
        let Ok(entries) = std::fs::read_dir(d) else { continue };
        let mut subdirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        subdirs.sort();
        for p in subdirs {
            let id = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if id.starts_with('.') || !is_pack(kind, &p) || !seen.insert(id) {
                continue;
            }
            out.push(info(kind, &p, builtin_root.as_deref()));
        }
    }
    out
}

/// Largest total size accepted when unpacking an archive.
const MAX_UNPACKED: u64 = 512 * 1024 * 1024;

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)?.flatten() {
        let ft = e.file_type()?;
        let to = dst.join(e.file_name());
        if ft.is_dir() {
            copy_dir(&e.path(), &to)?;
        } else if ft.is_file() {
            std::fs::copy(e.path(), &to)?;
        }
        // Symlinks are skipped on purpose.
    }
    Ok(())
}

fn unpack(archive: &Path, into: &Path) -> Result<(), AssetError> {
    let name = archive.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let file = std::fs::File::open(archive)?;
    let reader: Box<dyn Read> = if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        Box::new(flate2::read::GzDecoder::new(file))
    } else if name.ends_with(".tar.zst") || name.ends_with(".tzst") {
        Box::new(zstd::stream::read::Decoder::new(file)?)
    } else if name.ends_with(".tar") {
        Box::new(file)
    } else {
        return Err(AssetError::Invalid(format!(
            "{}: expected a directory, .tar, .tar.gz or .tar.zst",
            archive.display()
        )));
    };
    let mut ar = tar::Archive::new(reader);
    let mut total = 0u64;
    for entry in ar.entries().map_err(|e| AssetError::load(archive, e))? {
        let mut entry = entry.map_err(|e| AssetError::load(archive, e))?;
        let ty = entry.header().entry_type();
        if !(ty.is_file() || ty.is_dir()) {
            continue; // no links or devices
        }
        total += entry.header().size().unwrap_or(0);
        if total > MAX_UNPACKED {
            return Err(AssetError::Invalid(format!("{}: unpacks to more than 512 MiB", archive.display())));
        }
        // unpack_in refuses paths that would escape `into`.
        entry.unpack_in(into).map_err(|e| AssetError::load(archive, e))?;
    }
    Ok(())
}

/// Install a pack from a directory or archive into `dest_root`, replacing
/// an installed pack of the same name. Returns the installed pack.
pub fn install(kind: Kind, src: &Path, dest_root: &Path) -> Result<PackInfo, AssetError> {
    std::fs::create_dir_all(dest_root)?;
    let staging = dest_root.join(format!(".install-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    let result = (|| {
        let src_name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if src.is_dir() {
            copy_dir(src, &staging.join(&src_name))?;
        } else {
            unpack(src, &staging)?;
        }
        // The pack is the staging dir itself or its single sub-directory.
        let root = if is_pack(kind, &staging) {
            let stem = src_name.split('.').next().unwrap_or("pack").to_owned();
            let named = staging.join(stem);
            std::fs::create_dir_all(&named)?;
            for e in std::fs::read_dir(&staging)?.flatten() {
                if e.path() != named {
                    std::fs::rename(e.path(), named.join(e.file_name()))?;
                }
            }
            named
        } else {
            let dirs: Vec<PathBuf> =
                std::fs::read_dir(&staging)?.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
            match dirs.as_slice() {
                [one] if is_pack(kind, one) => one.clone(),
                _ => {
                    let what =
                        if kind == Kind::Theme { "theme.toml or theme.xml" } else { "index.toml or index.theme" };
                    return Err(AssetError::Invalid(format!("{}: no {what} at the top level", src.display())));
                }
            }
        };
        let id = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if kind == Kind::Theme {
            theme::Theme::load(&root)?;
        }
        let dest = dest_root.join(&id);
        let old = dest_root.join(format!(".old-{id}"));
        let _ = std::fs::remove_dir_all(&old);
        if dest.exists() {
            std::fs::rename(&dest, &old)?;
        }
        std::fs::rename(&root, &dest)?;
        let _ = std::fs::remove_dir_all(&old);
        Ok(info(kind, &dest, None))
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtin_theme() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("builtin/themes/neon-default")
    }

    #[test]
    fn find_and_list() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("builtin");
        let dirs = vec![base.join("themes")];
        assert_eq!(find(Kind::Theme, "neon-default", &dirs), Some(builtin_theme()));
        assert_eq!(find(Kind::Theme, "../etc", &dirs), None);
        assert_eq!(find(Kind::Theme, "missing", &dirs), None);
        let packs = list(Kind::Theme, &dirs);
        assert_eq!(packs.len(), 1);
        assert_eq!(packs[0].name, "Neon Default");
        let icons = list(Kind::Icons, &[base.join("icons")]);
        assert_eq!(icons[0].id, "neon-default");
        assert_eq!(icons[0].license, "CC0-1.0");
    }

    #[test]
    fn install_from_dir_and_archives() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("installed");
        // Directory.
        let info = install(Kind::Theme, &builtin_theme(), &dest).unwrap();
        assert_eq!(info.id, "neon-default");
        assert!(dest.join("neon-default/theme.toml").is_file());
        // Reinstall replaces.
        install(Kind::Theme, &builtin_theme(), &dest).unwrap();

        // tar.gz with a top-level directory.
        let src = tmp.path().join("src/retro");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("theme.toml"), "[theme]\nname = \"Retro\"\n").unwrap();
        let archive = tmp.path().join("retro.tar.gz");
        {
            let f = std::fs::File::create(&archive).unwrap();
            let gz = flate2::write::GzEncoder::new(f, flate2::Compression::default());
            let mut b = tar::Builder::new(gz);
            b.append_dir_all("retro", &src).unwrap();
            b.into_inner().unwrap().finish().unwrap();
        }
        let info = install(Kind::Theme, &archive, &dest).unwrap();
        assert_eq!((info.id.as_str(), info.name.as_str()), ("retro", "Retro"));

        // tar.zst with files at the top level: named after the archive.
        let archive = tmp.path().join("flat.tar.zst");
        {
            let f = std::fs::File::create(&archive).unwrap();
            let z = zstd::stream::write::Encoder::new(f, 3).unwrap();
            let mut b = tar::Builder::new(z);
            b.append_path_with_name(src.join("theme.toml"), "theme.toml").unwrap();
            b.into_inner().unwrap().finish().unwrap();
        }
        assert_eq!(install(Kind::Theme, &archive, &dest).unwrap().id, "flat");

        // Not a pack.
        let bad = tmp.path().join("bad");
        std::fs::create_dir_all(bad.join("x")).unwrap();
        assert!(install(Kind::Theme, &bad, &dest).is_err());
        assert!(install(Kind::Theme, &tmp.path().join("x.zip"), &dest).is_err());
        // Staging directories are cleaned up.
        let leftovers: Vec<_> = std::fs::read_dir(&dest)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
            .collect();
        assert!(leftovers.is_empty());
    }
}
