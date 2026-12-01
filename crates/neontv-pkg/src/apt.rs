//! Debian/Ubuntu packages through `apt-cache`, `dpkg-query` and `apt-get`.

use crate::progress::AptParser;
use crate::{Backend, BackendStatus, Ctx, Details, Operation, Package, PkgError, Plan, ProgressParser, Result, Update};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug)]
pub struct Apt {
    ctx: Ctx,
}

/// Parse `apt-cache search` output (`name - summary`).
pub fn parse_search(text: &str) -> Vec<(String, String)> {
    text.lines().filter_map(|l| l.split_once(" - ").map(|(n, d)| (n.trim().to_owned(), d.trim().to_owned()))).collect()
}

/// Parse RFC 822 stanzas (`apt-cache show`), joining continuation lines.
pub fn parse_stanzas(text: &str) -> Vec<BTreeMap<String, String>> {
    let mut out = Vec::new();
    let mut cur: BTreeMap<String, String> = BTreeMap::new();
    let mut last: Option<String> = None;
    for line in text.lines() {
        if line.trim().is_empty() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            last = None;
        } else if line.starts_with([' ', '\t']) {
            if let Some(k) = &last {
                let v = cur.entry(k.clone()).or_default();
                let t = line.trim();
                v.push('\n');
                if t != "." {
                    v.push_str(t);
                }
            }
        } else if let Some((k, v)) = line.split_once(':') {
            cur.insert(k.to_owned(), v.trim().to_owned());
            last = Some(k.to_owned());
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Parse `dpkg-query -W -f='${Package}\t${Version}\t${db:Status-Status}...'`
/// into installed name → version.
pub fn parse_dpkg(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let (name, version, status) = (f.next()?, f.next()?, f.next()?);
            (status == "installed").then(|| (name.to_owned(), version.to_owned()))
        })
        .collect()
}

/// Parse `apt list --upgradable`.
pub fn parse_upgradable(text: &str) -> Vec<Update> {
    text.lines()
        .filter_map(|l| {
            let (name, rest) = l.split_once('/')?;
            let mut w = rest.split_whitespace();
            let _suites = w.next()?;
            let to = w.next()?.to_owned();
            let from = l.split("[upgradable from: ").nth(1)?.trim_end_matches(']').trim().to_owned();
            Some(Update { id: format!("apt:{name}"), backend: "apt".into(), name: name.to_owned(), from, to })
        })
        .collect()
}

fn deps(v: Option<&String>) -> Vec<String> {
    v.map(|s| s.split(',').map(|d| d.trim().to_owned()).filter(|d| !d.is_empty()).collect()).unwrap_or_default()
}

impl Apt {
    pub fn new(ctx: Ctx) -> Self {
        Self { ctx }
    }

    fn installed_map(&self, names: &[&str]) -> HashMap<String, String> {
        let mut argv = vec!["dpkg-query", "-W", "-f=${Package}\t${Version}\t${db:Status-Status}\n"];
        argv.extend(names);
        // dpkg-query exits 1 when some names are unknown; stdout is still valid.
        self.ctx.exec.run(&argv).map(|o| parse_dpkg(&o.stdout)).unwrap_or_default()
    }

    fn apt_get(&self, args: &[&str]) -> Vec<String> {
        let mut argv: Vec<String> =
            ["apt-get", "-y", "-o", "APT::Status-Fd=1", "-o", "Dpkg::Use-Pty=0"].map(String::from).to_vec();
        argv.extend(self.ctx.settings.apt.extra_args.iter().cloned());
        argv.extend(args.iter().map(|s| (*s).to_owned()));
        argv
    }

    fn package_from(&self, stanza: &BTreeMap<String, String>, installed: &HashMap<String, String>) -> Package {
        let name = stanza.get("Package").cloned().unwrap_or_default();
        let mut p = Package::new(self.id(), &name);
        p.version = stanza.get("Version").cloned().unwrap_or_default();
        p.description = stanza
            .get("Description")
            .or_else(|| stanza.get("Description-en"))
            .map(|d| d.lines().next().unwrap_or_default().to_owned())
            .unwrap_or_default();
        p.repo = stanza.get("Section").cloned();
        p.url = stanza.get("Homepage").cloned();
        p.maintainer = stanza.get("Maintainer").cloned();
        if let Some(v) = installed.get(&name) {
            p.installed = true;
            p.installed_version = Some(v.clone());
        }
        p.category =
            self.ctx.categorizer.categorize(&name, &p.description, &[], stanza.get("Section").map(String::as_str));
        p
    }
}

impl Backend for Apt {
    fn id(&self) -> &'static str {
        "apt"
    }

    fn display_name(&self) -> &'static str {
        "APT"
    }

    fn status(&self) -> BackendStatus {
        let has = self.ctx.has("apt-cache") && self.ctx.has("dpkg-query");
        let can = has && self.ctx.has("apt-get");
        BackendStatus {
            id: self.id().into(),
            name: self.display_name().into(),
            available: has,
            can_modify: can,
            tool: can.then(|| "apt-get".into()),
            detail: if has { "apt found".into() } else { "apt is not installed".into() },
        }
    }

    fn search(&self, query: &str, limit: usize) -> Result<Vec<Package>> {
        let terms: Vec<&str> = query.split_whitespace().collect();
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let mut argv = vec!["apt-cache", "search", "--"];
        argv.extend(&terms);
        let out = self.ctx.exec.run(&argv)?;
        if !out.success() {
            return Err(PkgError::Tool { tool: "apt-cache".into(), message: out.stderr.trim().into() });
        }
        let mut hits = parse_search(&out.stdout);
        let q = query.trim().to_lowercase();
        hits.sort_by_key(|(n, _)| {
            if *n == q {
                0
            } else if n.starts_with(&q) {
                1
            } else {
                2
            }
        });
        hits.truncate(limit);
        if hits.is_empty() {
            return Ok(Vec::new());
        }
        let names: Vec<&str> = hits.iter().map(|(n, _)| n.as_str()).collect();
        let mut show = vec!["apt-cache", "show", "--no-all-versions", "--"];
        show.extend(&names);
        let stanzas = self.ctx.exec.run(&show).map(|o| parse_stanzas(&o.stdout)).unwrap_or_default();
        let by_name: HashMap<&str, &BTreeMap<String, String>> =
            stanzas.iter().filter_map(|s| Some((s.get("Package")?.as_str(), s))).collect();
        let installed = self.installed_map(&names);
        Ok(hits
            .iter()
            .map(|(name, summary)| match by_name.get(name.as_str()) {
                Some(stanza) => self.package_from(stanza, &installed),
                None => {
                    let mut p = Package::new(self.id(), name);
                    p.description = summary.clone();
                    p.installed_version = installed.get(name).cloned();
                    p.installed = p.installed_version.is_some();
                    p.category = self.ctx.categorizer.categorize(name, summary, &[], None);
                    p
                }
            })
            .collect())
    }

    fn info(&self, name: &str) -> Result<Details> {
        let out = self.ctx.exec.run(&["apt-cache", "show", "--no-all-versions", "--", name])?;
        let stanza = parse_stanzas(&out.stdout).into_iter().next().ok_or_else(|| PkgError::NotFound(name.into()))?;
        let installed = self.installed_map(&[name]);
        let package = self.package_from(&stanza, &installed);
        Ok(Details {
            package,
            depends: deps(stanza.get("Depends")),
            optional_depends: deps(stanza.get("Recommends")).into_iter().chain(deps(stanza.get("Suggests"))).collect(),
            make_depends: Vec::new(),
            licenses: Vec::new(),
            download_size: stanza.get("Size").and_then(|s| s.parse().ok()),
            installed_size: stanza.get("Installed-Size").and_then(|s| s.parse::<u64>().ok()).map(|k| k * 1024),
            fields: stanza,
        })
    }

    fn installed(&self) -> Result<Vec<Package>> {
        let out = self.ctx.exec.run(&[
            "dpkg-query",
            "-W",
            "-f=${Package}\t${Version}\t${db:Status-Status}\t${Section}\t${binary:Summary}\n",
        ])?;
        Ok(out
            .stdout
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                if f.len() < 5 || f[2] != "installed" {
                    return None;
                }
                let mut p = Package::new(self.id(), f[0]);
                p.version = f[1].into();
                p.installed = true;
                p.installed_version = Some(f[1].into());
                p.repo = Some(f[3].into());
                p.description = f[4].into();
                p.category = self.ctx.categorizer.categorize(f[0], f[4], &[], Some(f[3]));
                Some(p)
            })
            .collect())
    }

    fn updates(&self) -> Result<Vec<Update>> {
        let out = self.ctx.exec.run(&["apt", "list", "--upgradable"])?;
        Ok(parse_upgradable(&out.stdout))
    }

    fn plan(&self, op: &Operation) -> Result<Plan> {
        if op.packages().iter().any(|p| p.starts_with('-')) {
            return Err(PkgError::Unsupported("package names may not start with '-'".into()));
        }
        let pkgs: Vec<&str> = op.packages().iter().map(String::as_str).collect();
        let argv = match op {
            Operation::Install(_) => {
                let mut a = self.apt_get(&["install", "--"]);
                a.extend(pkgs.iter().map(|s| (*s).to_owned()));
                a
            }
            Operation::Remove(_) => {
                let mut a = self.apt_get(&["remove", "--"]);
                a.extend(pkgs.iter().map(|s| (*s).to_owned()));
                a
            }
            Operation::Upgrade(Some(_)) => {
                let mut a = self.apt_get(&["install", "--only-upgrade", "--"]);
                a.extend(pkgs.iter().map(|s| (*s).to_owned()));
                a
            }
            Operation::Upgrade(None) => {
                let upgrade = self.apt_get(&["upgrade"]).join(" ");
                vec!["sh".into(), "-c".into(), format!("apt-get update && {upgrade}")]
            }
        };
        Ok(Plan {
            backend: self.id().into(),
            operation: op.clone(),
            argv: self.ctx.elevated(&[("LC_ALL", "C"), ("DEBIAN_FRONTEND", "noninteractive")], argv),
            env: Vec::new(),
            elevated: true,
        })
    }

    fn progress_parser(&self) -> Box<dyn ProgressParser> {
        Box::new(AptParser)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::FixtureExec;
    use crate::http::FixtureHttp;
    use neontv_config::Config;
    use std::sync::Arc;

    const SHOW: &str = "Package: cowsay\nVersion: 3.03+dfsg2-8\nSection: universe/games\nInstalled-Size: 91\nDepends: libtext-charwidth-perl, perl:any\nSuggests: filters, cowsay-off\nSize: 18572\nHomepage: https://example.org/cowsay\nDescription: configurable talking cow\n\nPackage: xcowsay\nVersion: 1.6-1\nSection: universe/games\nDescription: Graphical configurable talking cow\n Long text\n .\n more\n";

    fn apt(exec: FixtureExec) -> Apt {
        Apt::new(Ctx::new(Config::default().store, Arc::new(exec), Arc::new(FixtureHttp::default())))
    }

    #[test]
    fn search_with_versions_and_install_state() {
        let exec = FixtureExec::with_tools(&["apt-cache", "dpkg-query", "apt-get"])
            .on(
                "apt-cache search -- cowsay",
                "cowsay - configurable talking cow\nxcowsay - Graphical configurable talking cow\n",
            )
            .on("apt-cache show --no-all-versions -- cowsay xcowsay", SHOW)
            .on(
                "dpkg-query -W -f=${Package}\t${Version}\t${db:Status-Status}\n cowsay xcowsay",
                "cowsay\t3.03+dfsg2-8\tinstalled\n",
            );
        let pkgs = apt(exec).search("cowsay", 10).unwrap();
        assert_eq!(pkgs.len(), 2);
        assert_eq!(pkgs[0].name, "cowsay");
        assert!(pkgs[0].installed);
        assert_eq!(pkgs[0].category, "Games", "from the apt section");
        assert_eq!(pkgs[1].version, "1.6-1");
        assert_eq!(pkgs[1].description, "Graphical configurable talking cow");
    }

    #[test]
    fn stanzas_and_info() {
        let s = parse_stanzas(SHOW);
        assert_eq!(s.len(), 2);
        assert_eq!(s[1]["Description"], "Graphical configurable talking cow\nLong text\n\nmore");
        let exec = FixtureExec::with_tools(&["apt-cache", "dpkg-query"])
            .on("apt-cache show --no-all-versions -- cowsay", SHOW)
            .on("dpkg-query -W -f=${Package}\t${Version}\t${db:Status-Status}\n cowsay", "");
        let d = apt(exec).info("cowsay").unwrap();
        assert_eq!(d.depends, ["libtext-charwidth-perl", "perl:any"]);
        assert_eq!(d.installed_size, Some(91 * 1024));
        assert!(!d.package.installed);
    }

    #[test]
    fn upgradable() {
        let u = parse_upgradable(
            "Listing...\nbinutils/noble-updates,noble-security 2.42-4ubuntu2.11 amd64 [upgradable from: 2.42-4ubuntu2.10]\n",
        );
        assert_eq!(u.len(), 1);
        assert_eq!((u[0].from.as_str(), u[0].to.as_str()), ("2.42-4ubuntu2.10", "2.42-4ubuntu2.11"));
    }

    #[test]
    fn plans() {
        let a = apt(FixtureExec::with_tools(&["apt-cache", "dpkg-query", "apt-get"]));
        let p = a.plan(&Operation::Install(vec!["cowsay".into()])).unwrap();
        assert_eq!(&p.argv[..5], ["pkexec", "env", "LC_ALL=C", "DEBIAN_FRONTEND=noninteractive", "apt-get"]);
        assert!(p.argv.contains(&"APT::Status-Fd=1".to_string()));
        let u = a.plan(&Operation::Upgrade(None)).unwrap();
        assert!(u.argv.last().unwrap().starts_with("apt-get update && apt-get -y"));
    }
}
