//! Official Arch repositories through `pacman`.

use crate::progress::PacmanParser;
use crate::{
    Backend, BackendStatus, Ctx, Details, Operation, Package, PkgError, Plan, ProgressParser, Result, Update,
    parse_size,
};
use std::collections::BTreeMap;

#[derive(Debug)]
pub struct Pacman {
    ctx: Ctx,
}

impl Pacman {
    pub fn new(ctx: Ctx) -> Self {
        Self { ctx }
    }

    fn run(&self, argv: &[&str]) -> Result<String> {
        let out = self.ctx.exec.run(argv)?;
        // pacman exits 1 for "no results", which is not an error for us.
        if out.code != 0 && !(out.code == 1 && out.stderr.trim().is_empty()) {
            return Err(PkgError::Tool { tool: argv[0].into(), message: out.stderr.trim().to_owned() });
        }
        Ok(out.stdout)
    }
}

/// Escape a search term for pacman's POSIX extended regex search.
pub fn regex_escape(term: &str) -> String {
    let mut out = String::with_capacity(term.len());
    for c in term.chars() {
        if "\\.^$*+?()[]{}|".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Parse `pacman -Ss` output.
pub fn parse_search(text: &str, backend: &str) -> Vec<Package> {
    let mut out: Vec<Package> = Vec::new();
    for line in text.lines() {
        if line.starts_with(char::is_whitespace) {
            if let Some(last) = out.last_mut() {
                if !last.description.is_empty() {
                    last.description.push(' ');
                }
                last.description.push_str(line.trim());
            }
            continue;
        }
        let mut words = line.split_whitespace();
        let (Some(full), Some(version)) = (words.next(), words.next()) else { continue };
        let (repo, name) = full.split_once('/').map_or((None, full), |(r, n)| (Some(r.to_owned()), n));
        let mut p = Package::new(backend, name);
        p.repo = repo;
        p.version = version.to_owned();
        let rest: Vec<&str> = words.collect();
        let rest = rest.join(" ");
        if let Some(i) = rest.find("[installed") {
            p.installed = true;
            let tag = &rest[i + 1..rest[i..].find(']').map_or(rest.len(), |e| i + e)];
            p.installed_version =
                Some(tag.strip_prefix("installed: ").map_or_else(|| p.version.clone(), str::to_owned));
        }
        out.push(p);
    }
    out
}

/// Parse `Key : value` blocks (`pacman -Si/-Qi`), joining continuation lines.
pub fn parse_fields(text: &str) -> Vec<BTreeMap<String, String>> {
    let mut blocks = Vec::new();
    let mut cur: BTreeMap<String, String> = BTreeMap::new();
    let mut last_key: Option<String> = None;
    for line in text.lines() {
        if line.trim().is_empty() {
            if !cur.is_empty() {
                blocks.push(std::mem::take(&mut cur));
            }
            last_key = None;
            continue;
        }
        if line.starts_with(char::is_whitespace) {
            if let Some(k) = &last_key {
                let v = cur.entry(k.clone()).or_default();
                v.push('\n');
                v.push_str(line.trim());
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_owned();
            cur.insert(k.clone(), v.trim().to_owned());
            last_key = Some(k);
        }
    }
    if !cur.is_empty() {
        blocks.push(cur);
    }
    blocks
}

fn list(v: Option<&String>) -> Vec<String> {
    match v.map(String::as_str) {
        None | Some("None") => Vec::new(),
        Some(s) => s.split_whitespace().map(str::to_owned).collect(),
    }
}

fn lines(v: Option<&String>) -> Vec<String> {
    match v.map(String::as_str) {
        None | Some("None") => Vec::new(),
        Some(s) => s.lines().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect(),
    }
}

/// Build [`Details`] from one `pacman -Si/-Qi` block.
pub fn details_from_fields(f: BTreeMap<String, String>, backend: &str) -> Details {
    let name = f.get("Name").cloned().unwrap_or_default();
    let mut p = Package::new(backend, &name);
    p.version = f.get("Version").cloned().unwrap_or_default();
    p.description = f.get("Description").cloned().unwrap_or_default();
    p.repo = f.get("Repository").cloned();
    p.url = f.get("URL").cloned().filter(|u| u != "None");
    p.maintainer = f.get("Packager").cloned();
    if f.contains_key("Install Reason") {
        p.installed = true;
        p.installed_version = Some(p.version.clone());
    }
    Details {
        package: p,
        depends: list(f.get("Depends On")),
        optional_depends: lines(f.get("Optional Deps")),
        make_depends: list(f.get("Make Deps")),
        licenses: list(f.get("Licenses")),
        download_size: f.get("Download Size").and_then(|s| parse_size(s)),
        installed_size: f.get("Installed Size").and_then(|s| parse_size(s)),
        fields: f,
    }
}

/// Parse `name version` lines (`pacman -Q`).
pub fn parse_name_version(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            Some((w.next()?.to_owned(), w.next()?.to_owned()))
        })
        .collect()
}

/// Parse `name old -> new` lines (`checkupdates`, `pacman -Qu`, `paru -Qua`).
pub fn parse_updates(text: &str, backend: &str) -> Vec<Update> {
    text.lines()
        .filter_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            if w.len() >= 4 && w[2] == "->" {
                Some(Update {
                    id: format!("{backend}:{}", w[0]),
                    backend: backend.into(),
                    name: w[0].into(),
                    from: w[1].into(),
                    to: w[3].into(),
                })
            } else {
                None
            }
        })
        .collect()
}

impl Backend for Pacman {
    fn id(&self) -> &'static str {
        "pacman"
    }

    fn display_name(&self) -> &'static str {
        "Arch repositories"
    }

    fn status(&self) -> BackendStatus {
        let has = self.ctx.has("pacman");
        BackendStatus {
            id: self.id().into(),
            name: self.display_name().into(),
            available: has,
            can_modify: has,
            tool: has.then(|| "pacman".into()),
            detail: if has { "pacman found".into() } else { "pacman is not installed".into() },
        }
    }

    fn search(&self, query: &str, limit: usize) -> Result<Vec<Package>> {
        let terms: Vec<String> = query.split_whitespace().map(regex_escape).collect();
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let mut argv = vec!["pacman", "-Ss", "--color", "never"];
        argv.extend(terms.iter().map(String::as_str));
        let mut pkgs = parse_search(&self.run(&argv)?, self.id());
        // Exact and prefix name matches first, then the tool's order.
        let q = query.trim().to_lowercase();
        pkgs.sort_by_key(|p| {
            if p.name == q {
                0
            } else if p.name.starts_with(&q) {
                1
            } else {
                2
            }
        });
        pkgs.truncate(limit);
        for p in &mut pkgs {
            p.category = self.ctx.categorizer.categorize(&p.name, &p.description, &[], None);
        }
        Ok(pkgs)
    }

    fn info(&self, name: &str) -> Result<Details> {
        let text = self.run(&["pacman", "-Si", "--color", "never", name])?;
        let block = parse_fields(&text).into_iter().next().ok_or_else(|| PkgError::NotFound(name.into()))?;
        let mut d = details_from_fields(block, self.id());
        // Merge installed state.
        if let Ok(local) = self.ctx.exec.run(&["pacman", "-Q", name])
            && local.success()
            && let Some((_, v)) = parse_name_version(&local.stdout).into_iter().next()
        {
            d.package.installed = true;
            d.package.installed_version = Some(v);
        }
        d.package.category = self.ctx.categorizer.categorize(&d.package.name, &d.package.description, &[], None);
        Ok(d)
    }

    fn installed(&self) -> Result<Vec<Package>> {
        // -Qn: packages from sync repos only (foreign ones belong to the AUR backend).
        let text = self.run(&["pacman", "-Qn", "--color", "never"])?;
        Ok(parse_name_version(&text)
            .into_iter()
            .map(|(n, v)| {
                let mut p = Package::new(self.id(), &n);
                p.installed = true;
                p.installed_version = Some(v.clone());
                p.version = v;
                p.category = self.ctx.categorizer.categorize(&n, "", &[], None);
                p
            })
            .collect())
    }

    fn updates(&self) -> Result<Vec<Update>> {
        let text = if self.ctx.settings.pacman.use_checkupdates && self.ctx.has("checkupdates") {
            let out = self.ctx.exec.run(&["checkupdates"])?;
            // checkupdates exits 2 when there are no updates.
            if out.code != 0 && out.code != 2 {
                return Err(PkgError::Tool { tool: "checkupdates".into(), message: out.stderr.trim().into() });
            }
            out.stdout
        } else {
            self.run(&["pacman", "-Qu", "--color", "never"])?
        };
        let foreign: std::collections::HashSet<String> = self
            .ctx
            .exec
            .run(&["pacman", "-Qmq"])
            .map(|o| o.stdout.lines().map(str::to_owned).collect())
            .unwrap_or_default();
        Ok(parse_updates(&text, self.id()).into_iter().filter(|u| !foreign.contains(&u.name)).collect())
    }

    fn plan(&self, op: &Operation) -> Result<Plan> {
        let s = &self.ctx.settings.pacman;
        let mut argv: Vec<String> = vec!["pacman".into()];
        match op {
            Operation::Install(pkgs) => {
                argv.push(if s.sysupgrade_on_install { "-Syu".into() } else { "-S".into() });
                argv.extend(["--needed".into(), "--noconfirm".into(), "--color".into(), "never".into()]);
                argv.extend(s.extra_args.iter().cloned());
                argv.push("--".into());
                argv.extend(pkgs.iter().cloned());
            }
            Operation::Remove(pkgs) => {
                argv.extend(["-Rns".into(), "--noconfirm".into(), "--color".into(), "never".into()]);
                argv.extend(s.extra_args.iter().cloned());
                argv.push("--".into());
                argv.extend(pkgs.iter().cloned());
            }
            Operation::Upgrade(None) => {
                argv.extend(["-Syu".into(), "--noconfirm".into(), "--color".into(), "never".into()]);
                argv.extend(s.extra_args.iter().cloned());
            }
            Operation::Upgrade(Some(pkgs)) => {
                // Upgrading a subset is a partial upgrade, which Arch does not
                // support; upgrade everything and make sure these are present.
                argv.extend(["-Syu".into(), "--needed".into(), "--noconfirm".into(), "--color".into(), "never".into()]);
                argv.extend(s.extra_args.iter().cloned());
                argv.push("--".into());
                argv.extend(pkgs.iter().cloned());
            }
        }
        if op.packages().iter().any(|p| p.starts_with('-')) {
            return Err(PkgError::Unsupported("package names may not start with '-'".into()));
        }
        Ok(Plan {
            backend: self.id().into(),
            operation: op.clone(),
            argv: self.ctx.elevated(&[("LC_ALL", "C")], argv),
            env: Vec::new(),
            elevated: true,
        })
    }

    fn progress_parser(&self) -> Box<dyn ProgressParser> {
        Box::new(PacmanParser::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::FixtureExec;
    use crate::http::FixtureHttp;
    use neontv_config::Config;
    use std::sync::Arc;

    pub(crate) const SEARCH: &str = "\
extra/dolphin-emu 2412-1 [installed]
    A Gamecube / Wii emulator
core/linux 6.12.1.arch1-1 (base) [installed: 6.11.9.arch1-1]
    The Linux kernel and modules
extra/mgba-qt 0.10.3-3
    Qt-based UI for mGBA,
    a Game Boy Advance emulator
";

    const INFO: &str = "\
Repository      : extra
Name            : dolphin-emu
Version         : 2412-1
Description     : A Gamecube / Wii emulator
Architecture    : x86_64
URL             : https://dolphin-emu.org/
Licenses        : GPL-2.0-or-later
Groups          : None
Depends On      : bluez-libs  enet  hidapi
Optional Deps   : pulseaudio: PulseAudio backend
                  bluez: Wiimote support
Download Size   : 10.00 MiB
Installed Size  : 40.00 MiB
Packager        : Someone <someone@archlinux.org>
";

    fn ctx(exec: FixtureExec) -> Ctx {
        Ctx::new(Config::default().store, Arc::new(exec), Arc::new(FixtureHttp::default()))
    }

    #[test]
    fn search_parsing() {
        let pkgs = parse_search(SEARCH, "pacman");
        assert_eq!(pkgs.len(), 3);
        assert_eq!(pkgs[0].id, "pacman:dolphin-emu");
        assert_eq!(pkgs[0].repo.as_deref(), Some("extra"));
        assert!(pkgs[0].installed);
        assert_eq!(pkgs[1].installed_version.as_deref(), Some("6.11.9.arch1-1"));
        assert!(!pkgs[2].installed);
        assert_eq!(pkgs[2].description, "Qt-based UI for mGBA, a Game Boy Advance emulator");
    }

    #[test]
    fn search_through_backend() {
        let exec = FixtureExec::with_tools(&["pacman"]).on("pacman -Ss --color never emu", SEARCH);
        let b = Pacman::new(ctx(exec));
        let pkgs = b.search("emu", 2).unwrap();
        assert_eq!(pkgs.len(), 2);
        assert_eq!(pkgs[0].category, "Emulators");
        assert_eq!(regex_escape("c++"), "c\\+\\+");
    }

    #[test]
    fn info_parsing() {
        let exec = FixtureExec::with_tools(&["pacman"])
            .on("pacman -Si --color never dolphin-emu", INFO)
            .on("pacman -Q dolphin-emu", "dolphin-emu 2411-1\n");
        let d = Pacman::new(ctx(exec)).info("dolphin-emu").unwrap();
        assert_eq!(d.depends, ["bluez-libs", "enet", "hidapi"]);
        assert_eq!(d.optional_depends, ["pulseaudio: PulseAudio backend", "bluez: Wiimote support"]);
        assert_eq!(d.download_size, Some(10 * 1024 * 1024));
        assert_eq!(d.package.installed_version.as_deref(), Some("2411-1"));
        assert_eq!(d.package.url.as_deref(), Some("https://dolphin-emu.org/"));
    }

    #[test]
    fn updates_exclude_foreign() {
        let exec = FixtureExec::with_tools(&["pacman", "checkupdates"])
            .on("checkupdates", "linux 6.12.1-1 -> 6.12.2-1\nparu-bin 2.0.3-1 -> 2.0.4-1\n")
            .on("pacman -Qmq", "paru-bin\n");
        let ups = Pacman::new(ctx(exec)).updates().unwrap();
        assert_eq!(ups.len(), 1);
        assert_eq!((ups[0].from.as_str(), ups[0].to.as_str()), ("6.12.1-1", "6.12.2-1"));
    }

    #[test]
    fn plans() {
        let b = Pacman::new(ctx(FixtureExec::with_tools(&["pacman"])));
        let p = b.plan(&Operation::Install(vec!["foo".into()])).unwrap();
        assert_eq!(
            p.argv,
            ["pkexec", "env", "LC_ALL=C", "pacman", "-S", "--needed", "--noconfirm", "--color", "never", "--", "foo"]
        );
        assert!(p.elevated);
        let r = b.plan(&Operation::Remove(vec!["foo".into()])).unwrap();
        assert!(r.argv.contains(&"-Rns".to_string()));
        assert!(b.plan(&Operation::Install(vec!["--evil".into()])).is_err());
    }
}
