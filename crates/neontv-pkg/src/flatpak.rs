//! Flatpak applications through the `flatpak` CLI.

use crate::progress::FlatpakParser;
use crate::{Backend, BackendStatus, Ctx, Details, Operation, Package, PkgError, Plan, ProgressParser, Result, Update};
use neontv_config::schema::FlatpakScope;
use std::collections::{BTreeMap, HashMap};

#[derive(Debug)]
pub struct Flatpak {
    ctx: Ctx,
}

/// Split tab-separated `--columns` output, skipping a header row if present.
pub fn parse_columns(text: &str) -> Vec<Vec<String>> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.split('\t').map(|f| f.trim().to_owned()).collect::<Vec<_>>())
        .filter(|f| !matches!(f.first().map(String::as_str), Some("Application ID" | "Application" | "Ref")))
        .collect()
}

/// Parse `flatpak info` / `flatpak remote-info` output.
pub fn parse_info(text: &str) -> (Option<(String, String)>, BTreeMap<String, String>) {
    let mut header = None;
    let mut fields = BTreeMap::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match line.split_once(": ") {
            Some((k, v)) if !k.contains(" - ") => {
                fields.insert(k.trim().to_owned(), v.trim().to_owned());
            }
            _ => {
                if header.is_none() {
                    header = Some(match line.split_once(" - ") {
                        Some((n, s)) => (n.to_owned(), s.to_owned()),
                        None => (line.to_owned(), String::new()),
                    });
                }
            }
        }
    }
    (header, fields)
}

impl Flatpak {
    pub fn new(ctx: Ctx) -> Self {
        Self { ctx }
    }

    fn scope_flag(&self) -> &'static str {
        match self.ctx.settings.flatpak.scope {
            FlatpakScope::User => "--user",
            FlatpakScope::System => "--system",
        }
    }

    fn run(&self, argv: &[&str]) -> Result<String> {
        let out = self.ctx.exec.run(argv)?;
        if !out.success() {
            return Err(PkgError::Tool { tool: "flatpak".into(), message: out.stderr.trim().into() });
        }
        Ok(out.stdout)
    }

    fn installed_map(&self) -> HashMap<String, (String, String)> {
        self.run(&["flatpak", "list", "--app", "--columns=application,version,origin"])
            .map(|t| {
                parse_columns(&t)
                    .into_iter()
                    .filter_map(|f| {
                        Some((
                            f.first()?.clone(),
                            (f.get(1).cloned().unwrap_or_default(), f.get(2).cloned().unwrap_or_default()),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl Backend for Flatpak {
    fn id(&self) -> &'static str {
        "flatpak"
    }

    fn display_name(&self) -> &'static str {
        "Flatpak"
    }

    fn status(&self) -> BackendStatus {
        let has = self.ctx.has("flatpak");
        BackendStatus {
            id: self.id().into(),
            name: self.display_name().into(),
            available: has,
            can_modify: has,
            tool: has.then(|| "flatpak".into()),
            detail: if has {
                format!("remote {}", self.ctx.settings.flatpak.remote)
            } else {
                "flatpak is not installed".into()
            },
        }
    }

    fn search(&self, query: &str, limit: usize) -> Result<Vec<Package>> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let text =
            self.run(&["flatpak", "search", "--columns=application,name,description,version,remotes", query.trim()])?;
        if text.trim() == "No matches found" {
            return Ok(Vec::new());
        }
        let installed = self.installed_map();
        let mut out: Vec<Package> = parse_columns(&text)
            .into_iter()
            .filter(|f| !f[0].is_empty())
            .map(|f| {
                let get = |i: usize| f.get(i).cloned().unwrap_or_default();
                let mut p = Package::new(self.id(), &get(0));
                p.description = if get(2).is_empty() { get(1) } else { format!("{} — {}", get(1), get(2)) };
                p.version = get(3);
                p.repo = Some(get(4)).filter(|r| !r.is_empty());
                if let Some((v, _)) = installed.get(&p.name) {
                    p.installed = true;
                    p.installed_version = Some(v.clone());
                }
                p.category = self.ctx.categorizer.categorize(&p.name, &p.description, &[], None);
                p
            })
            .collect();
        out.truncate(limit);
        Ok(out)
    }

    fn info(&self, name: &str) -> Result<Details> {
        let installed = self.installed_map();
        let text = if installed.contains_key(name) {
            self.run(&["flatpak", "info", name])?
        } else {
            self.run(&["flatpak", "remote-info", &self.ctx.settings.flatpak.remote, name])?
        };
        let (header, fields) = parse_info(&text);
        let mut p = Package::new(self.id(), name);
        if let Some((title, summary)) = header {
            p.description = if summary.is_empty() { title } else { format!("{title} — {summary}") };
        }
        p.version = fields.get("Version").cloned().unwrap_or_default();
        p.repo = fields.get("Origin").cloned().or_else(|| Some(self.ctx.settings.flatpak.remote.clone()));
        if let Some((v, _)) = installed.get(name) {
            p.installed = true;
            p.installed_version = Some(v.clone());
        }
        p.category = self.ctx.categorizer.categorize(&p.name, &p.description, &[], None);
        Ok(Details {
            package: p,
            licenses: fields.get("License").map(|l| vec![l.clone()]).unwrap_or_default(),
            download_size: fields.get("Download").and_then(|s| crate::parse_size(s)),
            installed_size: fields.get("Installed").and_then(|s| crate::parse_size(s)),
            fields,
            ..Details::default()
        })
    }

    fn installed(&self) -> Result<Vec<Package>> {
        let text = self.run(&["flatpak", "list", "--app", "--columns=application,name,version,origin"])?;
        Ok(parse_columns(&text)
            .into_iter()
            .map(|f| {
                let get = |i: usize| f.get(i).cloned().unwrap_or_default();
                let mut p = Package::new(self.id(), &get(0));
                p.description = get(1);
                p.version = get(2);
                p.installed = true;
                p.installed_version = Some(get(2));
                p.repo = Some(get(3));
                p.category = self.ctx.categorizer.categorize(&p.name, &p.description, &[], None);
                p
            })
            .collect())
    }

    fn updates(&self) -> Result<Vec<Update>> {
        let installed = self.installed_map();
        let text = self.run(&["flatpak", "remote-ls", "--updates", "--app", "--columns=application,version"])?;
        Ok(parse_columns(&text)
            .into_iter()
            .filter_map(|f| {
                let name = f.first()?.clone();
                Some(Update {
                    id: format!("flatpak:{name}"),
                    backend: "flatpak".into(),
                    from: installed.get(&name).map(|(v, _)| v.clone()).unwrap_or_default(),
                    to: f.get(1).cloned().unwrap_or_default(),
                    name,
                })
            })
            .collect())
    }

    fn plan(&self, op: &Operation) -> Result<Plan> {
        if op.packages().iter().any(|p| p.starts_with('-')) {
            return Err(PkgError::Unsupported("application ids may not start with '-'".into()));
        }
        let s = &self.ctx.settings.flatpak;
        let mut argv: Vec<String> = vec!["flatpak".into()];
        match op {
            Operation::Install(pkgs) => {
                argv.extend(["install".into(), "--noninteractive".into(), "-y".into(), self.scope_flag().into()]);
                argv.extend(s.extra_args.iter().cloned());
                argv.push(s.remote.clone());
                argv.extend(pkgs.iter().cloned());
            }
            Operation::Remove(pkgs) => {
                argv.extend(["uninstall".into(), "--noninteractive".into(), "-y".into(), self.scope_flag().into()]);
                argv.extend(s.extra_args.iter().cloned());
                argv.extend(pkgs.iter().cloned());
            }
            Operation::Upgrade(pkgs) => {
                argv.extend(["update".into(), "--noninteractive".into(), "-y".into(), self.scope_flag().into()]);
                argv.extend(s.extra_args.iter().cloned());
                argv.extend(pkgs.iter().flatten().cloned());
            }
        }
        // Flatpak authorises system-wide changes itself through polkit.
        Ok(Plan {
            backend: self.id().into(),
            operation: op.clone(),
            argv,
            env: vec![("LC_ALL".into(), "C".into())],
            elevated: false,
        })
    }

    fn progress_parser(&self) -> Box<dyn ProgressParser> {
        Box::new(FlatpakParser)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::FixtureExec;
    use crate::http::FixtureHttp;
    use neontv_config::Config;
    use std::sync::Arc;

    fn fp(exec: FixtureExec) -> Flatpak {
        Flatpak::new(Ctx::new(Config::default().store, Arc::new(exec), Arc::new(FixtureHttp::default())))
    }

    #[test]
    fn search() {
        let exec = FixtureExec::with_tools(&["flatpak"])
            .on(
                "flatpak search --columns=application,name,description,version,remotes retroarch",
                "org.libretro.RetroArch\tRetroArch\tFrontend for emulators, game engines\t1.19.1\tflathub\n",
            )
            .on("flatpak list --app --columns=application,version,origin", "");
        let pkgs = fp(exec).search("retroarch", 10).unwrap();
        assert_eq!(pkgs[0].id, "flatpak:org.libretro.RetroArch");
        assert_eq!(pkgs[0].category, "Emulators");
        assert_eq!(pkgs[0].repo.as_deref(), Some("flathub"));
    }

    #[test]
    fn info_text() {
        let (h, f) = parse_info(
            "\nRetroArch - Frontend for emulators\n\n          ID: org.libretro.RetroArch\n     Version: 1.19.1\n     License: GPL-3.0\n    Download: 50.1 MB\n",
        );
        assert_eq!(h, Some(("RetroArch".into(), "Frontend for emulators".into())));
        assert_eq!(f["Version"], "1.19.1");
        assert_eq!(f["Download"], "50.1 MB");
    }

    #[test]
    fn plans() {
        let p = fp(FixtureExec::with_tools(&["flatpak"])).plan(&Operation::Install(vec!["org.x.Y".into()])).unwrap();
        assert_eq!(p.argv, ["flatpak", "install", "--noninteractive", "-y", "--user", "flathub", "org.x.Y"]);
        assert!(!p.elevated);
    }
}
