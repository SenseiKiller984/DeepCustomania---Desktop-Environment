//! Icon packs: NeonTV packs (`index.toml`) and freedesktop icon themes
//! (`index.theme`), with aliases, inheritance and per-icon overrides.

use crate::pack::{self, Kind};
use neontv_config::schema::{Icons as IconSettings, Prefer};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IconFile {
    pub path: PathBuf,
    pub svg: bool,
    /// Nominal size from the directory (`48x48`), `None` for scalable.
    pub size: Option<u32>,
    /// Monochrome icon meant to be tinted.
    pub symbolic: bool,
}

#[derive(Debug, Default)]
struct PackIndex {
    id: String,
    inherits: Vec<String>,
    aliases: BTreeMap<String, String>,
    files: HashMap<String, Vec<IconFile>>,
}

fn size_from_dir(name: &str) -> Option<u32> {
    let (w, h) = name.split('@').next()?.split_once('x')?;
    let (w, h): (u32, u32) = (w.parse().ok()?, h.parse().ok()?);
    (w == h).then_some(w)
}

fn index_pack(id: &str, dir: &Path) -> PackIndex {
    let mut idx = PackIndex { id: id.to_owned(), ..PackIndex::default() };
    if let Ok(text) = std::fs::read_to_string(dir.join("index.toml")) {
        if let Ok(v) = toml::from_str::<toml::Table>(&text) {
            if let Some(list) = v.get("pack").and_then(|p| p.get("inherits")).and_then(|i| i.as_array()) {
                idx.inherits = list.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect();
            }
            if let Some(a) = v.get("aliases").and_then(|a| a.as_table()) {
                idx.aliases = a.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned()))).collect();
            }
        }
    } else if let Ok(text) = std::fs::read_to_string(dir.join("index.theme"))
        && let Some(l) = text.lines().find_map(|l| l.strip_prefix("Inherits="))
    {
        idx.inherits = l.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
    }
    // Walk at most three levels: <size>/<context>/<name>.<ext> or symbolic/<context>/...
    let mut stack = vec![(dir.to_path_buf(), 0usize, None::<u32>, false)];
    while let Some((d, depth, size, symbolic_dir)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if depth < 3 {
                    let s = if depth == 0 { size_from_dir(&name) } else { size };
                    stack.push((p, depth + 1, s, symbolic_dir || name == "symbolic"));
                }
                continue;
            }
            let (stem, ext) = match name.rsplit_once('.') {
                Some((s, x)) => (s.to_owned(), x.to_ascii_lowercase()),
                None => continue,
            };
            let svg = ext == "svg";
            if !svg && ext != "png" {
                continue;
            }
            let symbolic = symbolic_dir || stem.ends_with("-symbolic");
            idx.files.entry(stem).or_default().push(IconFile { path: p, svg, size, symbolic });
        }
    }
    idx
}

/// Resolves icon names to files following `icons.*` settings.
#[derive(Debug, Default)]
pub struct IconResolver {
    packs: Vec<PackIndex>,
    overrides: BTreeMap<String, String>,
    prefer: Prefer,
    cache: HashMap<(String, u32), Option<IconFile>>,
}

impl IconResolver {
    /// Load the active pack, its inheritance chain and `icons.fallback`.
    pub fn new(settings: &IconSettings) -> Self {
        let dirs = pack::icon_dirs(&settings.search_paths);
        let mut packs: Vec<PackIndex> = Vec::new();
        let mut queue: Vec<String> = vec![settings.pack.clone(), crate::DEFAULT_PACK.to_owned()];
        let mut i = 0;
        while i < queue.len() {
            let id = queue[i].clone();
            i += 1;
            if packs.iter().any(|p| p.id == id) {
                continue;
            }
            if let Some(dir) =
                pack::find(Kind::Icons, &id, &dirs).or_else(|| dirs.iter().map(|d| d.join(&id)).find(|p| p.is_dir()))
            {
                let idx = index_pack(&id, &dir);
                // Inherited packs come right after the pack that names them.
                for (n, inh) in idx.inherits.iter().enumerate() {
                    queue.insert(i + n, inh.clone());
                }
                packs.push(idx);
            }
            if i == 1 {
                // After the active pack and its parents, the configured fallbacks.
                for (n, f) in settings.fallback.iter().enumerate() {
                    queue.insert(1 + n, f.clone());
                }
            }
        }
        Self { packs, overrides: settings.overrides.clone(), prefer: settings.prefer, cache: HashMap::new() }
    }

    /// Ids of the packs searched, in order.
    pub fn chain(&self) -> Vec<&str> {
        self.packs.iter().map(|p| p.id.as_str()).collect()
    }

    fn pick(&self, candidates: &[IconFile], size: u32) -> Option<IconFile> {
        let svg = candidates.iter().find(|c| c.svg);
        let exact = candidates.iter().find(|c| !c.svg && c.size == Some(size));
        let larger = candidates.iter().filter(|c| !c.svg && c.size.is_some_and(|s| s > size)).min_by_key(|c| c.size);
        let smaller = candidates.iter().filter(|c| !c.svg && c.size.is_some_and(|s| s < size)).max_by_key(|c| c.size);
        let order: [Option<&IconFile>; 4] = match self.prefer {
            Prefer::Svg => [svg, exact, larger, smaller],
            Prefer::Png => [exact, larger, svg, smaller],
        };
        order.into_iter().flatten().next().cloned()
    }

    /// Find an icon by name for a target pixel size.
    pub fn lookup(&mut self, name: &str, size: u32) -> Option<IconFile> {
        let key = (name.to_owned(), size);
        if let Some(hit) = self.cache.get(&key) {
            return hit.clone();
        }
        let found = self.lookup_uncached(name, size, 0);
        self.cache.insert(key, found.clone());
        found
    }

    fn lookup_uncached(&self, name: &str, size: u32, depth: u32) -> Option<IconFile> {
        if depth > 4 {
            return None;
        }
        if let Some(o) = self.overrides.get(name) {
            if o.contains('/') {
                let p = neontv_config::xdg::expand(o);
                if p.is_file() {
                    let svg = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg"));
                    return Some(IconFile { path: p, svg, size: None, symbolic: name.ends_with("-symbolic") });
                }
            } else if o != name {
                return self.lookup_uncached(o, size, depth + 1);
            }
        }
        for pack in &self.packs {
            let n = pack.aliases.get(name).map_or(name, String::as_str);
            if let Some(c) = pack.files.get(n)
                && let Some(f) = self.pick(c, size)
            {
                return Some(f);
            }
        }
        // Reverse-DNS app ids: try the last component ("org.mozilla.firefox" → "firefox").
        if let Some((_, short)) = name.rsplit_once('.')
            && !short.is_empty()
            && depth == 0
        {
            return self.lookup_uncached(&short.to_lowercase(), size, depth + 1);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neontv_config::Config;

    fn settings_with(dir: &Path) -> IconSettings {
        let mut s = Config::default().icons;
        s.search_paths = vec![dir.display().to_string()];
        s.fallback = vec![];
        s
    }

    #[test]
    fn builtin_glyphs_resolve() {
        let s = settings_with(Path::new("/nonexistent"));
        let mut r = IconResolver::new(&s);
        assert_eq!(r.chain()[0], "neon-default");
        let f = r.lookup("neontv-store", 64).unwrap();
        assert!(f.svg && !f.symbolic);
        assert!(r.lookup("neontv-check-symbolic", 16).unwrap().symbolic);
        assert_eq!(
            r.lookup("neontv-terminal-app", 64).unwrap().path.file_name().unwrap(),
            "neontv-terminal.svg",
            "aliases"
        );
        assert!(r.lookup("does-not-exist", 64).is_none());
    }

    #[test]
    fn packs_inheritance_sizes_and_overrides() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // A freedesktop-style base pack with raster sizes.
        for size in [16, 48, 128] {
            let d = root.join(format!("base/{size}x{size}/apps"));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("firefox.png"), b"x").unwrap();
        }
        std::fs::write(root.join("base/index.theme"), "[Icon Theme]\nName=Base\n").unwrap();
        // A NeonTV pack inheriting it.
        std::fs::create_dir_all(root.join("mine/scalable/apps")).unwrap();
        std::fs::write(root.join("mine/scalable/apps/editor.svg"), b"<svg/>").unwrap();
        std::fs::write(
            root.join("mine/index.toml"),
            "[pack]\nname=\"Mine\"\ninherits=[\"base\"]\n[aliases]\n\"org.example.Edit\"=\"editor\"\n",
        )
        .unwrap();

        let mut s = settings_with(root);
        s.pack = "mine".into();
        s.prefer = Prefer::Png;
        s.overrides.insert("browser".into(), "firefox".into());
        let mut r = IconResolver::new(&s);
        assert_eq!(&r.chain()[..2], ["mine", "base"]);
        assert_eq!(r.lookup("firefox", 48).unwrap().size, Some(48), "exact size");
        assert_eq!(r.lookup("firefox", 64).unwrap().size, Some(128), "next larger");
        assert_eq!(r.lookup("firefox", 256).unwrap().size, Some(128), "largest smaller");
        assert_eq!(r.lookup("browser", 16).unwrap().size, Some(16), "override by name");
        assert!(r.lookup("org.example.Edit", 32).unwrap().svg, "alias");
        assert_eq!(r.lookup("org.mozilla.firefox", 48).unwrap().size, Some(48), "reverse-DNS fallback");
        // Path override.
        let file = root.join("custom.svg");
        std::fs::write(&file, b"<svg/>").unwrap();
        s.overrides.insert("firefox".into(), file.display().to_string());
        let mut r = IconResolver::new(&s);
        assert_eq!(r.lookup("firefox", 48).unwrap().path, file);
    }
}
