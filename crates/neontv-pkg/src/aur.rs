//! The Arch User Repository: RPC v5 for queries, paru or yay for builds.

use crate::pacman::{parse_name_version, parse_updates};
use crate::progress::PacmanParser;
use crate::{
    Backend, BackendStatus, Ctx, Details, Operation, Package, PkgError, Plan, ProgressParser, Result, Review, Update,
};
use neontv_config::schema::AurHelper;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

#[derive(Debug)]
pub struct Aur {
    ctx: Ctx,
}

/// One package record from the RPC.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct RpcPackage {
    pub name: String,
    pub package_base: String,
    pub version: String,
    pub description: Option<String>,
    #[serde(rename = "URL")]
    pub url: Option<String>,
    pub num_votes: u64,
    pub popularity: f64,
    pub out_of_date: Option<u64>,
    pub maintainer: Option<String>,
    pub first_submitted: u64,
    pub last_modified: u64,
    pub depends: Vec<String>,
    pub make_depends: Vec<String>,
    pub opt_depends: Vec<String>,
    pub license: Vec<String>,
    pub keywords: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RpcReply {
    #[serde(default)]
    results: Vec<RpcPackage>,
    #[serde(default)]
    error: Option<String>,
}

/// Percent-encode a URL path segment / query value.
pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn parse_reply(body: &str) -> Result<Vec<RpcPackage>> {
    let reply: RpcReply =
        serde_json::from_str(body).map_err(|e| PkgError::Parse { tool: "AUR RPC".into(), message: e.to_string() })?;
    match reply.error {
        Some(e) => Err(PkgError::Tool { tool: "AUR RPC".into(), message: e }),
        None => Ok(reply.results),
    }
}

impl Aur {
    pub fn new(ctx: Ctx) -> Self {
        Self { ctx }
    }

    /// The helper used for builds, if any is available.
    pub fn helper(&self) -> Option<&'static str> {
        match self.ctx.settings.aur.helper {
            AurHelper::Paru => self.ctx.has("paru").then_some("paru"),
            AurHelper::Yay => self.ctx.has("yay").then_some("yay"),
            AurHelper::Auto => ["paru", "yay"].into_iter().find(|h| self.ctx.has(h)),
            AurHelper::None => None,
        }
    }

    fn rpc(&self, path: &str) -> Result<Vec<RpcPackage>> {
        let url = format!("{}/{}", self.ctx.settings.aur.rpc_url.trim_end_matches('/'), path);
        parse_reply(&self.ctx.http.get(&url)?)
    }

    fn foreign_installed(&self) -> HashMap<String, String> {
        if !self.ctx.has("pacman") {
            return HashMap::new();
        }
        self.ctx
            .exec
            .run(&["pacman", "-Qm"])
            .map(|o| parse_name_version(&o.stdout).into_iter().collect())
            .unwrap_or_default()
    }

    fn to_package(&self, r: &RpcPackage, installed: &HashMap<String, String>) -> Package {
        let mut p = Package::new(self.id(), &r.name);
        p.version = r.version.clone();
        p.description = r.description.clone().unwrap_or_default();
        p.repo = Some("aur".into());
        p.url = r.url.clone();
        p.votes = Some(r.num_votes);
        p.popularity = Some(r.popularity);
        p.maintainer = r.maintainer.clone();
        p.out_of_date = r.out_of_date.is_some();
        p.keywords = r.keywords.clone();
        if let Some(v) = installed.get(&r.name) {
            p.installed = true;
            p.installed_version = Some(v.clone());
        }
        p.category = self.ctx.categorizer.categorize(&p.name, &p.description, &p.keywords, None);
        p
    }

    fn info_raw(&self, name: &str) -> Result<RpcPackage> {
        self.rpc(&format!("info?arg[]={}", url_encode(name)))?
            .into_iter()
            .next()
            .ok_or_else(|| PkgError::NotFound(name.into()))
    }

    fn helper_args(&self, helper: &str) -> Vec<String> {
        let elevate = &self.ctx.settings.elevate;
        let mut a: Vec<String> = Vec::new();
        if let Some((bin, flags)) = elevate.split_first() {
            a.extend(["--sudo".into(), bin.clone()]);
            if !flags.is_empty() {
                a.extend(["--sudoflags".into(), flags.join(" ")]);
            }
        }
        if helper == "paru" {
            a.extend(["--skipreview".into(), "--color".into(), "never".into()]);
        } else {
            a.extend([
                "--answerdiff".into(),
                "None".into(),
                "--answerclean".into(),
                "None".into(),
                "--answeredit".into(),
                "None".into(),
            ]);
        }
        a.extend(self.ctx.settings.aur.extra_args.iter().cloned());
        a
    }
}

impl Backend for Aur {
    fn id(&self) -> &'static str {
        "aur"
    }

    fn display_name(&self) -> &'static str {
        "AUR"
    }

    fn status(&self) -> BackendStatus {
        let helper = self.helper();
        BackendStatus {
            id: self.id().into(),
            name: self.display_name().into(),
            available: true,
            can_modify: helper.is_some() && self.ctx.has("pacman"),
            tool: helper.map(str::to_owned),
            detail: match helper {
                Some(h) => format!("building with {h}"),
                None => "search only: install paru or yay to build AUR packages".into(),
            },
        }
    }

    fn search(&self, query: &str, limit: usize) -> Result<Vec<Package>> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        // The RPC matches one substring; send the longest word and filter by the rest.
        let Some(key) = words.iter().max_by_key(|w| w.len()) else { return Ok(Vec::new()) };
        if key.len() < 2 {
            return Ok(Vec::new());
        }
        let mut found = self.rpc(&format!("search/{}?by=name-desc", url_encode(key)))?;
        found.retain(|r| {
            let hay = format!("{} {}", r.name, r.description.as_deref().unwrap_or_default()).to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        });
        let q = query.trim().to_lowercase();
        found.sort_by(|a, b| {
            let rank = |r: &RpcPackage| {
                if r.name == q {
                    0
                } else if r.name.starts_with(&q) {
                    1
                } else {
                    2
                }
            };
            rank(a).cmp(&rank(b)).then(b.popularity.total_cmp(&a.popularity))
        });
        found.truncate(limit);
        let installed = self.foreign_installed();
        Ok(found.iter().map(|r| self.to_package(r, &installed)).collect())
    }

    fn info(&self, name: &str) -> Result<Details> {
        let r = self.info_raw(name)?;
        let installed = self.foreign_installed();
        let package = self.to_package(&r, &installed);
        let mut fields = BTreeMap::new();
        fields.insert("Package Base".into(), r.package_base.clone());
        fields.insert("First Submitted".into(), r.first_submitted.to_string());
        fields.insert("Last Modified".into(), r.last_modified.to_string());
        fields.insert("Votes".into(), r.num_votes.to_string());
        fields.insert("Popularity".into(), format!("{:.4}", r.popularity));
        if let Some(m) = &r.maintainer {
            fields.insert("Maintainer".into(), m.clone());
        }
        Ok(Details {
            package,
            depends: r.depends,
            optional_depends: r.opt_depends,
            make_depends: r.make_depends,
            licenses: r.license,
            download_size: None,
            installed_size: None,
            fields,
        })
    }

    fn installed(&self) -> Result<Vec<Package>> {
        Ok(self
            .foreign_installed()
            .into_iter()
            .map(|(n, v)| {
                let mut p = Package::new(self.id(), &n);
                p.installed = true;
                p.version = v.clone();
                p.installed_version = Some(v);
                p.repo = Some("aur".into());
                p.category = self.ctx.categorizer.categorize(&n, "", &[], None);
                p
            })
            .collect())
    }

    fn updates(&self) -> Result<Vec<Update>> {
        let helper =
            self.helper().ok_or_else(|| PkgError::Unsupported("install paru or yay to check AUR updates".into()))?;
        let out = self.ctx.exec.run(&[helper, "-Qua"])?;
        // Helpers exit 1 when there is nothing to update.
        if out.code > 1 {
            return Err(PkgError::Tool { tool: helper.into(), message: out.stderr.trim().into() });
        }
        Ok(parse_updates(&crate::strip_ansi(&out.stdout), self.id()))
    }

    fn plan(&self, op: &Operation) -> Result<Plan> {
        if op.packages().iter().any(|p| p.starts_with('-')) {
            return Err(PkgError::Unsupported("package names may not start with '-'".into()));
        }
        if let Operation::Remove(pkgs) = op {
            let mut argv: Vec<String> =
                ["pacman", "-Rns", "--noconfirm", "--color", "never", "--"].map(String::from).to_vec();
            argv.extend(pkgs.iter().cloned());
            return Ok(Plan {
                backend: self.id().into(),
                operation: op.clone(),
                argv: self.ctx.elevated(&[("LC_ALL", "C")], argv),
                env: Vec::new(),
                elevated: true,
            });
        }
        let helper = self.helper().ok_or_else(|| PkgError::Unavailable("aur (no paru or yay installed)".into()))?;
        let mut argv: Vec<String> = vec![helper.into()];
        match op {
            Operation::Upgrade(None) => argv.extend(["-Sua".into(), "--noconfirm".into()]),
            _ => argv.extend(["-S".into(), "--needed".into(), "--noconfirm".into()]),
        }
        argv.extend(self.helper_args(helper));
        if !op.packages().is_empty() {
            argv.push("--".into());
            argv.extend(op.packages().iter().cloned());
        }
        Ok(Plan {
            backend: self.id().into(),
            operation: op.clone(),
            argv,
            env: vec![("LC_ALL".into(), "C".into())],
            elevated: true,
        })
    }

    fn progress_parser(&self) -> Box<dyn ProgressParser> {
        Box::new(PacmanParser::for_aur())
    }

    fn requires_review(&self) -> bool {
        self.ctx.settings.aur.require_review
    }

    fn review(&self, name: &str) -> Result<Review> {
        let r = self.info_raw(name)?;
        let base = if r.package_base.is_empty() { r.name.clone() } else { r.package_base.clone() };
        let url =
            format!("{}/plain/PKGBUILD?h={}", self.ctx.settings.aur.cgit_url.trim_end_matches('/'), url_encode(&base));
        let pkgbuild = self.ctx.http.get(&url)?;
        Ok(Review { package: r.name, base, url, pkgbuild })
    }
}

/// Convenience for tests and tools: decode a raw RPC result object.
pub fn package_from_value(v: Value) -> Option<RpcPackage> {
    serde_json::from_value(v).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::FixtureExec;
    use crate::http::FixtureHttp;
    use neontv_config::Config;
    use std::sync::Arc;

    const SEARCH: &str = r#"{"resultcount":3,"results":[
        {"ID":1,"Name":"paru","PackageBase":"paru","Version":"2.0.4-1","Description":"Feature packed AUR helper","URL":"https://github.com/morganamilo/paru","NumVotes":2000,"Popularity":40.1,"OutOfDate":null,"Maintainer":"Morganamilo","FirstSubmitted":1,"LastModified":2},
        {"ID":2,"Name":"paru-bin","PackageBase":"paru-bin","Version":"2.0.4-1","Description":"Feature packed AUR helper","URL":null,"NumVotes":900,"Popularity":20.5,"OutOfDate":1700000000,"Maintainer":null,"FirstSubmitted":1,"LastModified":2},
        {"ID":3,"Name":"paru-git","PackageBase":"paru-git","Version":"r1-1","Description":"AUR helper (git)","NumVotes":50,"Popularity":60.0,"OutOfDate":null,"FirstSubmitted":1,"LastModified":2}
    ],"type":"search","version":5}"#;

    const INFO: &str = r#"{"resultcount":1,"results":[{"Name":"paru-bin","PackageBase":"paru-bin","Version":"2.0.4-1","Description":"Feature packed AUR helper","NumVotes":900,"Popularity":20.5,"Depends":["git","pacman"],"OptDepends":["bat: colored pkgbuild printing"],"License":["GPL-3.0-or-later"],"Keywords":["aur","helper"],"FirstSubmitted":1,"LastModified":2}],"type":"multiinfo","version":5}"#;

    fn aur(exec: FixtureExec, http: FixtureHttp) -> Aur {
        Aur::new(Ctx::new(Config::default().store, Arc::new(exec), Arc::new(http)))
    }

    #[test]
    fn search_ranks_and_marks_installed() {
        let http = FixtureHttp::default().on("https://aur.archlinux.org/rpc/v5/search/paru?by=name-desc", SEARCH);
        let exec = FixtureExec::with_tools(&["pacman", "paru"]).on("pacman -Qm", "paru-bin 2.0.3-1\n");
        let pkgs = aur(exec, http).search("paru", 10).unwrap();
        let names: Vec<&str> = pkgs.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["paru", "paru-git", "paru-bin"], "exact match first, then popularity");
        let bin = &pkgs[2];
        assert!(bin.installed && bin.out_of_date);
        assert_eq!(bin.installed_version.as_deref(), Some("2.0.3-1"));
        assert_eq!(bin.id, "aur:paru-bin");
    }

    #[test]
    fn multi_word_search_filters() {
        let http = FixtureHttp::default().on("https://aur.archlinux.org/rpc/v5/search/helper?by=name-desc", SEARCH);
        let pkgs = aur(FixtureExec::default(), http).search("git helper", 10).unwrap();
        assert_eq!(pkgs.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["paru-git"]);
    }

    #[test]
    fn rpc_errors_surface() {
        let http = FixtureHttp::default().on(
            "https://aur.archlinux.org/rpc/v5/search/aa?by=name-desc",
            r#"{"error":"Too many package results.","resultcount":0,"results":[],"type":"error","version":5}"#,
        );
        let err = aur(FixtureExec::default(), http).search("aa", 10).unwrap_err();
        assert!(err.to_string().contains("Too many package results"));
    }

    #[test]
    fn info_and_review() {
        let http = FixtureHttp::default()
            .on("https://aur.archlinux.org/rpc/v5/info?arg[]=paru-bin", INFO)
            .on("https://aur.archlinux.org/cgit/aur.git/plain/PKGBUILD?h=paru-bin", "pkgname=paru-bin\n");
        let a = aur(FixtureExec::default(), http);
        let d = a.info("paru-bin").unwrap();
        assert_eq!(d.depends, ["git", "pacman"]);
        assert_eq!(d.package.keywords, ["aur", "helper"]);
        let r = a.review("paru-bin").unwrap();
        assert_eq!(r.pkgbuild, "pkgname=paru-bin\n");
        assert!(a.requires_review());
    }

    #[test]
    fn plans_use_helper_and_elevation() {
        let a = aur(FixtureExec::with_tools(&["pacman", "yay"]), FixtureHttp::default());
        assert_eq!(a.helper(), Some("yay"));
        let p = a.plan(&Operation::Install(vec!["foo".into()])).unwrap();
        assert_eq!(&p.argv[..4], ["yay", "-S", "--needed", "--noconfirm"]);
        assert!(p.argv.windows(2).any(|w| w == ["--sudo", "pkexec"]));
        assert_eq!(p.argv.last().unwrap(), "foo");
        let r = a.plan(&Operation::Remove(vec!["foo".into()])).unwrap();
        assert_eq!(r.argv[0], "pkexec");

        let none = aur(FixtureExec::with_tools(&["pacman"]), FixtureHttp::default());
        assert!(!none.status().can_modify);
        assert!(none.plan(&Operation::Install(vec!["foo".into()])).is_err());
    }

    #[test]
    fn encoding() {
        assert_eq!(url_encode("c++ lib"), "c%2B%2B%20lib");
        assert!(package_from_value(serde_json::json!({"Name": "x"})).is_some());
    }
}
