//! NeonTV package engine.
//!
//! One [`Backend`] trait over the system's package tools:
//!
//! | backend   | queries                                 | changes                              |
//! |-----------|-----------------------------------------|--------------------------------------|
//! | `pacman`  | `pacman -Ss/-Si/-Qn`, `checkupdates`    | `<elevate> pacman -S/-Rns/-Syu`      |
//! | `aur`     | AUR RPC v5 over HTTPS, `pacman -Qm`     | `paru`/`yay` with `--sudo <elevate>` |
//! | `apt`     | `apt-cache`, `dpkg-query`, `apt list`   | `<elevate> apt-get` with Status-Fd   |
//! | `flatpak` | `flatpak search/list/remote-ls`         | `flatpak install/uninstall/update`   |
//!
//! Queries run synchronously and return parsed [`Package`] values. Changes
//! are described by a [`Plan`] (the exact command line) and executed by
//! [`job::run`], which streams log lines and parsed [`Progress`].

pub mod apt;
pub mod aur;
pub mod category;
pub mod exec;
#[cfg(feature = "fake")]
pub mod fake;
pub mod flatpak;
pub mod http;
pub mod job;
pub mod pacman;
pub mod progress;

use neontv_config::schema::Store;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

pub use category::Categorizer;
pub use exec::{Exec, SystemExec};
pub use http::{Http, UreqHttp};
pub use progress::{Progress, ProgressParser, Stage};

#[derive(Debug, thiserror::Error)]
pub enum PkgError {
    #[error("backend {0:?} is not enabled or not available on this system")]
    Unavailable(String),
    #[error("package {0:?} not found")]
    NotFound(String),
    #[error("{0}")]
    Unsupported(String),
    #[error("{tool} failed: {message}")]
    Tool { tool: String, message: String },
    #[error("network: {0}")]
    Network(String),
    #[error("unexpected output from {tool}: {message}")]
    Parse { tool: String, message: String },
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, PkgError>;

/// A package as shown on a store card.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Package {
    /// `<backend>:<name>`, the id used by install/remove/info.
    pub id: String,
    pub backend: String,
    pub name: String,
    pub version: String,
    pub description: String,
    /// Repository, remote or suite (`extra`, `flathub`, `noble/universe`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    /// Store category (see `store.categories`).
    pub category: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// AUR votes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub votes: Option<u64>,
    /// AUR popularity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub popularity: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintainer: Option<String>,
    /// AUR: flagged out of date.
    #[serde(default)]
    pub out_of_date: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
}

impl Package {
    pub fn new(backend: &str, name: &str) -> Self {
        Self { id: format!("{backend}:{name}"), backend: backend.into(), name: name.into(), ..Self::default() }
    }
}

/// Everything shown in the package description popup.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Details {
    #[serde(flatten)]
    pub package: Package,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_depends: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub make_depends: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub licenses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_size: Option<u64>,
    /// Every field the tool reported, verbatim.
    #[serde(default)]
    pub fields: BTreeMap<String, String>,
}

/// An available update.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Update {
    pub id: String,
    pub backend: String,
    pub name: String,
    pub from: String,
    pub to: String,
}

/// A change to the system.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", content = "packages", rename_all = "lowercase")]
pub enum Operation {
    Install(Vec<String>),
    Remove(Vec<String>),
    /// Upgrade the listed packages, or everything when `None`.
    Upgrade(Option<Vec<String>>),
}

impl Operation {
    pub fn verb(&self) -> &'static str {
        match self {
            Operation::Install(_) => "install",
            Operation::Remove(_) => "remove",
            Operation::Upgrade(_) => "upgrade",
        }
    }

    pub fn packages(&self) -> &[String] {
        match self {
            Operation::Install(p) | Operation::Remove(p) | Operation::Upgrade(Some(p)) => p,
            Operation::Upgrade(None) => &[],
        }
    }
}

/// The exact command a job will run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub backend: String,
    pub operation: Operation,
    pub argv: Vec<String>,
    /// Extra environment for the child.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<(String, String)>,
    /// True when part of the job runs as root through the elevate command.
    pub elevated: bool,
}

/// The text a user should review before an AUR install.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub package: String,
    pub base: String,
    pub url: String,
    pub pkgbuild: String,
}

/// Availability of a backend on this system.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendStatus {
    pub id: String,
    pub name: String,
    /// Searching works.
    pub available: bool,
    /// Installing/removing works.
    pub can_modify: bool,
    /// Tool used for changes (`paru`, `pacman`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    pub detail: String,
}

/// A package source.
pub trait Backend: Send + Sync {
    fn id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn status(&self) -> BackendStatus;
    fn search(&self, query: &str, limit: usize) -> Result<Vec<Package>>;
    fn info(&self, name: &str) -> Result<Details>;
    fn installed(&self) -> Result<Vec<Package>>;
    fn updates(&self) -> Result<Vec<Update>>;
    fn plan(&self, op: &Operation) -> Result<Plan>;
    fn progress_parser(&self) -> Box<dyn ProgressParser>;
    /// Whether installs must be confirmed after showing [`Backend::review`].
    fn requires_review(&self) -> bool {
        false
    }
    fn review(&self, name: &str) -> Result<Review> {
        Err(PkgError::Unsupported(format!("{} packages have no build recipe to review ({name})", self.display_name())))
    }
}

/// Shared context handed to every backend.
#[derive(Clone)]
pub struct Ctx {
    pub exec: Arc<dyn Exec>,
    pub http: Arc<dyn Http>,
    pub settings: Store,
    pub categorizer: Arc<Categorizer>,
}

impl std::fmt::Debug for Ctx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ctx").field("backends", &self.settings.backends).finish_non_exhaustive()
    }
}

impl Ctx {
    pub fn new(settings: Store, exec: Arc<dyn Exec>, http: Arc<dyn Http>) -> Self {
        let categorizer = Arc::new(Categorizer::from_settings(&settings));
        Self { exec, http, settings, categorizer }
    }

    /// Prefix `argv` with the elevate command and `env` assignments (pkexec
    /// clears the environment, so variables are passed through `env`).
    pub fn elevated(&self, env: &[(&str, &str)], argv: Vec<String>) -> Vec<String> {
        let mut out = self.settings.elevate.clone();
        if !env.is_empty() {
            out.push("env".into());
            out.extend(env.iter().map(|(k, v)| format!("{k}={v}")));
        }
        out.extend(argv);
        out
    }

    pub fn has(&self, tool: &str) -> bool {
        self.exec.which(tool).is_some()
    }
}

/// Split `<backend>:<name>`.
pub fn split_id(id: &str) -> Option<(&str, &str)> {
    id.split_once(':').filter(|(b, n)| !b.is_empty() && !n.is_empty())
}

/// The enabled backends, in priority order.
pub struct Registry {
    ctx: Ctx,
    backends: Vec<Arc<dyn Backend>>,
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.backends.iter().map(|b| b.id())).finish()
    }
}

impl Registry {
    pub fn new(ctx: Ctx) -> Self {
        let mut backends: Vec<Arc<dyn Backend>> = Vec::new();
        for id in &ctx.settings.backends {
            let b: Option<Arc<dyn Backend>> = match id.as_str() {
                "pacman" => Some(Arc::new(pacman::Pacman::new(ctx.clone()))),
                "aur" if ctx.settings.aur.enabled => Some(Arc::new(aur::Aur::new(ctx.clone()))),
                "apt" => Some(Arc::new(apt::Apt::new(ctx.clone()))),
                "flatpak" => Some(Arc::new(flatpak::Flatpak::new(ctx.clone()))),
                #[cfg(feature = "fake")]
                "fake" => Some(Arc::new(fake::Fake::new(ctx.clone()))),
                _ => None,
            };
            if let Some(b) = b {
                backends.push(b);
            }
        }
        Self { ctx, backends }
    }

    /// Registry over the real system with the given settings.
    pub fn system(settings: Store) -> Self {
        let http = Arc::new(UreqHttp::new(settings.aur.timeout_ms));
        Self::new(Ctx::new(settings, Arc::new(SystemExec), http))
    }

    pub fn ctx(&self) -> &Ctx {
        &self.ctx
    }

    /// Enabled backends whose tools are present.
    pub fn available(&self) -> Vec<Arc<dyn Backend>> {
        self.backends.iter().filter(|b| b.status().available).cloned().collect()
    }

    pub fn all(&self) -> &[Arc<dyn Backend>] {
        &self.backends
    }

    pub fn get(&self, id: &str) -> Result<Arc<dyn Backend>> {
        self.backends.iter().find(|b| b.id() == id).cloned().ok_or_else(|| PkgError::Unavailable(id.to_owned()))
    }

    /// Category names in display order.
    pub fn categories(&self) -> Vec<String> {
        let mut out: Vec<String> = self.ctx.settings.categories.iter().map(|c| c.name.clone()).collect();
        if !out.contains(&self.ctx.settings.fallback_category) {
            out.push(self.ctx.settings.fallback_category.clone());
        }
        out
    }
}

/// Parse sizes like `70.12 MiB`, `1.5 GB`, `512 B`.
pub fn parse_size(s: &str) -> Option<u64> {
    let mut parts = s.split_whitespace();
    let num: f64 = parts.next()?.replace(',', ".").parse().ok()?;
    let mult = match parts.next().unwrap_or("B") {
        "B" | "bytes" => 1.0,
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        _ => return None,
    };
    Some((num * mult).round() as u64)
}

/// Strip ANSI escape sequences.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for n in chars.by_ref() {
                    if ('@'..='~').contains(&n) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("1.00 KiB"), Some(1024));
        assert_eq!(parse_size("70.12 MiB"), Some(73_526_149));
        assert_eq!(parse_size("2 kB"), Some(2000));
        assert_eq!(parse_size("x"), None);
    }

    #[test]
    fn ansi() {
        assert_eq!(strip_ansi("\u{1b}[1;32m==>\u{1b}[0m Making"), "==> Making");
    }

    #[test]
    fn ids() {
        assert_eq!(split_id("aur:paru-bin"), Some(("aur", "paru-bin")));
        assert_eq!(split_id("flatpak:org.foo.App"), Some(("flatpak", "org.foo.App")));
        assert_eq!(split_id("nobackend"), None);
        assert_eq!(split_id(":x"), None);
    }
}
