//! Turning tool output into progress-bar updates.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Queued,
    Resolving,
    Downloading,
    Building,
    Preparing,
    Installing,
    Removing,
    Finishing,
    Done,
    Failed,
}

/// One progress update.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub stage: Stage,
    /// Overall completion 0–100, when it can be estimated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
    /// Package the step is about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// Position within the stage (e.g. package 2 of 5).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u32>,
    /// Short human-readable status.
    pub message: String,
}

impl Progress {
    pub fn new(stage: Stage, message: impl Into<String>) -> Self {
        Self { stage, percent: None, package: None, current: None, total: None, message: message.into() }
    }
}

/// Stateful parser fed one output line at a time.
pub trait ProgressParser: Send {
    fn feed(&mut self, line: &str) -> Option<Progress>;
}

/// Map `current/total` inside a stage band `[lo, hi]` to an overall percentage.
fn band(lo: f64, hi: f64, current: u32, total: u32) -> f64 {
    if total == 0 {
        return lo;
    }
    let frac = (f64::from(current.min(total)) / f64::from(total)).clamp(0.0, 1.0);
    (lo + (hi - lo) * frac).clamp(0.0, 100.0)
}

/// Parser for pacman transactions and AUR helpers (which run makepkg and
/// then pacman). Works on pacman's non-interactive output.
#[derive(Debug, Default)]
pub struct PacmanParser {
    total: Option<u32>,
    downloads: u32,
    changed: u32,
    builds_total: Option<u32>,
    builds: u32,
    /// True once makepkg output was seen; shifts the bands.
    aur: bool,
}

impl PacmanParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// For AUR helpers: reserve most of the bar for building.
    pub fn for_aur() -> Self {
        Self { aur: true, ..Self::default() }
    }

    fn bands(&self) -> [(f64, f64); 4] {
        // resolving, downloading/building, preparing, installing
        if self.aur {
            [(0.0, 5.0), (5.0, 75.0), (75.0, 80.0), (80.0, 98.0)]
        } else {
            [(0.0, 5.0), (5.0, 45.0), (45.0, 50.0), (50.0, 97.0)]
        }
    }

    fn change(
        &mut self,
        stage: Stage,
        verb: &str,
        package: &str,
        current: Option<u32>,
        total: Option<u32>,
    ) -> Progress {
        self.changed = current.unwrap_or(self.changed + 1);
        if let Some(t) = total {
            self.total = Some(t);
        }
        let (lo, hi) = self.bands()[3];
        let mut p = Progress::new(stage, format!("{verb} {package}"));
        p.package = Some(package.to_owned());
        p.current = Some(self.changed);
        p.total = self.total;
        p.percent = Some(band(lo, hi, self.changed, self.total.unwrap_or(self.changed.max(1))));
        p
    }
}

/// `(3/7) installing foo` or `installing foo...` → (verb, package, current, total).
fn transaction_line(line: &str) -> Option<(&str, &str, Option<u32>, Option<u32>)> {
    let (counts, rest) = match line.strip_prefix('(') {
        Some(r) => {
            let (inner, after) = r.split_once(')')?;
            let (a, b) = inner.trim().split_once('/')?;
            (Some((a.trim().parse().ok()?, b.trim().parse().ok()?)), after.trim_start())
        }
        None => (None, line),
    };
    let mut words = rest.split_whitespace();
    let verb = words.next()?;
    if !matches!(verb, "installing" | "upgrading" | "reinstalling" | "downgrading" | "removing") {
        return None;
    }
    let pkg = words.next()?.trim_end_matches("...").trim_end_matches('.');
    if pkg.is_empty() {
        return None;
    }
    Some((verb, pkg, counts.map(|c| c.0), counts.map(|c| c.1)))
}

impl ProgressParser for PacmanParser {
    fn feed(&mut self, raw: &str) -> Option<Progress> {
        let line = raw.trim();
        if line.is_empty() {
            return None;
        }
        let [resolve, fetch, prepare, _] = self.bands();

        if let Some((verb, pkg, cur, tot)) = transaction_line(line) {
            let stage = if verb == "removing" { Stage::Removing } else { Stage::Installing };
            let label = match verb {
                "installing" => "Installing",
                "upgrading" => "Upgrading",
                "reinstalling" => "Reinstalling",
                "downgrading" => "Downgrading",
                _ => "Removing",
            };
            return Some(self.change(stage, label, pkg, cur, tot));
        }
        if line.starts_with("resolving dependencies") || line.starts_with(":: Resolving dependencies") {
            let mut p = Progress::new(Stage::Resolving, "Resolving dependencies");
            p.percent = Some(resolve.0);
            return Some(p);
        }
        if line.starts_with("looking for conflicting packages") || line.starts_with(":: Calculating conflicts") {
            let mut p = Progress::new(Stage::Resolving, "Checking for conflicts");
            p.percent = Some(resolve.1);
            return Some(p);
        }
        // "Packages (3) a-1  b-2  c-3" — pacman's transaction summary.
        if let Some(rest) = line.strip_prefix("Packages (") {
            if let Some(n) = rest.split(')').next().and_then(|n| n.trim().parse().ok()) {
                self.total = Some(n);
            }
            return None;
        }
        // "Aur (2)  Old Version  New Version  Make Only" — paru's summary.
        if let Some(rest) = line.strip_prefix("Aur (") {
            self.aur = true;
            if let Some(n) = rest.split(')').next().and_then(|n| n.trim().parse().ok()) {
                self.builds_total = Some(n);
            }
            return None;
        }
        if line.starts_with(":: Retrieving packages") {
            let mut p = Progress::new(Stage::Downloading, "Downloading packages");
            p.percent = Some(fetch.0);
            return Some(p);
        }
        if let Some(name) = line.strip_suffix(" downloading...") {
            self.downloads += 1;
            let total = self.total.unwrap_or(self.downloads);
            let mut p = Progress::new(Stage::Downloading, format!("Downloading {}", name.trim()));
            p.package = Some(name.trim().to_owned());
            p.current = Some(self.downloads);
            p.total = Some(total);
            p.percent = Some(band(fetch.0, fetch.1, self.downloads, total.max(self.downloads)));
            return Some(p);
        }
        if let Some(rest) = line.strip_prefix("==> Making package:") {
            self.aur = true;
            self.builds += 1;
            let pkg = rest.split_whitespace().next().unwrap_or_default().to_owned();
            let [_, build, _, _] = self.bands();
            let total = self.builds_total.unwrap_or(self.builds);
            let mut p = Progress::new(Stage::Building, format!("Building {pkg}"));
            p.package = Some(pkg);
            p.current = Some(self.builds);
            p.total = Some(total);
            p.percent = Some(band(build.0, build.1, self.builds - 1, total.max(self.builds)));
            return Some(p);
        }
        if line.starts_with("==> Retrieving sources") {
            return Some(Progress::new(Stage::Downloading, "Downloading sources"));
        }
        if line.starts_with("==> Starting build()") || line.starts_with("==> Starting package()") {
            return Some(Progress::new(Stage::Building, "Compiling"));
        }
        if let Some(rest) = line.strip_prefix("==> Finished making:") {
            let pkg = rest.split_whitespace().next().unwrap_or_default().to_owned();
            let [_, build, _, _] = self.bands();
            let total = self.builds_total.unwrap_or(self.builds);
            let mut p = Progress::new(Stage::Building, format!("Built {pkg}"));
            p.package = Some(pkg);
            p.current = Some(self.builds);
            p.total = Some(total);
            p.percent = Some(band(build.0, build.1, self.builds, total.max(self.builds)));
            return Some(p);
        }
        for (prefix, msg) in [
            ("checking keyring", "Checking keyring"),
            ("checking package integrity", "Verifying packages"),
            ("loading package files", "Loading packages"),
            ("checking for file conflicts", "Checking file conflicts"),
            ("checking available disk space", "Checking disk space"),
        ] {
            if line.starts_with(prefix) {
                let mut p = Progress::new(Stage::Preparing, msg);
                p.percent = Some(prepare.0);
                return Some(p);
            }
        }
        if line.starts_with(":: Running post-transaction hooks") || line.starts_with(":: Running pre-transaction hooks")
        {
            let mut p = Progress::new(Stage::Finishing, "Running hooks");
            p.percent = Some(if line.contains("post-") { 98.0 } else { prepare.1 });
            return Some(p);
        }
        if line.starts_with("there is nothing to do") || line.contains("is up to date -- skipping") {
            let mut p = Progress::new(Stage::Finishing, "Already up to date");
            p.percent = Some(99.0);
            return Some(p);
        }
        None
    }
}

/// Parser for `apt-get -o APT::Status-Fd=1` machine-readable lines.
#[derive(Debug, Default)]
pub struct AptParser;

impl ProgressParser for AptParser {
    fn feed(&mut self, line: &str) -> Option<Progress> {
        let mut parts = line.trim().splitn(4, ':');
        let kind = parts.next()?;
        let subject = parts.next()?;
        let pct: f64 = parts.next()?.parse().ok()?;
        let msg = parts.next().unwrap_or_default().trim().to_owned();
        let (stage, lo, hi) = match kind {
            "dlstatus" => (Stage::Downloading, 0.0, 40.0),
            "pmstatus" => {
                let lower = msg.to_lowercase();
                let stage = if lower.starts_with("remov") { Stage::Removing } else { Stage::Installing };
                (stage, 40.0, 100.0)
            }
            "pmerror" | "dlerror" => {
                let mut p = Progress::new(Stage::Failed, msg);
                p.package = Some(subject.to_owned());
                return Some(p);
            }
            _ => return None,
        };
        let mut p = Progress::new(stage, msg);
        p.percent = Some((lo + (hi - lo) * pct.clamp(0.0, 100.0) / 100.0).min(99.0));
        if kind == "pmstatus" {
            p.package = Some(subject.to_owned());
        }
        Some(p)
    }
}

/// Parser for flatpak's non-interactive output.
#[derive(Debug, Default)]
pub struct FlatpakParser;

impl ProgressParser for FlatpakParser {
    fn feed(&mut self, raw: &str) -> Option<Progress> {
        let line = raw.trim();
        let lower = line.to_lowercase();
        let stage = if lower.starts_with("installing") || lower.starts_with("updating") {
            Stage::Installing
        } else if lower.starts_with("uninstalling") {
            Stage::Removing
        } else if lower.starts_with("looking for") {
            Stage::Resolving
        } else {
            return None;
        };
        let mut p =
            Progress::new(stage, line.chars().take_while(|c| *c != '…' && *c != '%').collect::<String>().trim());
        // "Installing 2/3… 45%"
        if let Some((a, b)) = line.split_whitespace().nth(1).and_then(|w| w.trim_end_matches('…').split_once('/')) {
            p.current = a.parse().ok();
            p.total = b.trim_end_matches(|c: char| !c.is_ascii_digit()).parse().ok();
        }
        let item_pct = line.split_whitespace().find_map(|w| w.strip_suffix('%')).and_then(|n| n.parse::<f64>().ok());
        if let (Some(cur), Some(tot)) = (p.current, p.total) {
            let within = item_pct.unwrap_or(0.0) / 100.0;
            p.percent = Some(((f64::from(cur) - 1.0 + within) / f64::from(tot.max(1)) * 100.0).clamp(0.0, 99.0));
        } else {
            p.percent = item_pct.map(|v| v.min(99.0));
        }
        Some(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(parser: &mut dyn ProgressParser, text: &str) -> Vec<Progress> {
        text.lines().filter_map(|l| parser.feed(l)).collect()
    }

    #[test]
    fn pacman_install() {
        let out = "resolving dependencies...\nlooking for conflicting packages...\n\nPackages (2) libfoo-1.0-1  foo-2.0-1\n\nTotal Download Size:   1.00 MiB\n:: Proceed with installation? [Y/n] \n:: Retrieving packages...\n libfoo-1.0-1-x86_64 downloading...\n foo-2.0-1-x86_64 downloading...\nchecking keyring...\nchecking package integrity...\nloading package files...\nchecking for file conflicts...\n:: Processing package changes...\ninstalling libfoo...\ninstalling foo...\n:: Running post-transaction hooks...\n(1/1) Arming ConditionNeedsUpdate...\n";
        let ps = run(&mut PacmanParser::new(), out);
        let stages: Vec<Stage> = ps.iter().map(|p| p.stage).collect();
        assert_eq!(stages.first(), Some(&Stage::Resolving));
        assert!(stages.contains(&Stage::Downloading));
        assert!(stages.contains(&Stage::Preparing));
        let installs: Vec<&Progress> = ps.iter().filter(|p| p.stage == Stage::Installing).collect();
        assert_eq!(installs.len(), 2);
        assert_eq!(installs[1].current, Some(2));
        assert_eq!(installs[1].total, Some(2));
        assert_eq!(installs[1].package.as_deref(), Some("foo"));
        let pct: Vec<f64> = ps.iter().filter_map(|p| p.percent).collect();
        assert!(pct.windows(2).all(|w| w[0] <= w[1]), "monotonic: {pct:?}");
        assert_eq!(ps.last().unwrap().stage, Stage::Finishing);
    }

    #[test]
    fn counted_lines() {
        let mut p = PacmanParser::new();
        let r = p.feed("(3/7) upgrading linux                    [####----] 50%").unwrap();
        assert_eq!((r.current, r.total, r.package.as_deref()), (Some(3), Some(7), Some("linux")));
        let r = p.feed("(1/1) removing foo").unwrap();
        assert_eq!(r.stage, Stage::Removing);
    }

    #[test]
    fn aur_build() {
        let out = ":: Resolving dependencies...\nAur (1)   Old Version  New Version  Make Only\n==> Making package: paru-bin 2.0.4-1 (Tue 01 Dec 2026)\n==> Retrieving sources...\n==> Starting package()...\n==> Finished making: paru-bin 2.0.4-1 (Tue 01 Dec 2026)\nloading packages...\ninstalling paru-bin...\n";
        let ps = run(&mut PacmanParser::for_aur(), out);
        let built = ps.iter().find(|p| p.message == "Built paru-bin").unwrap();
        assert_eq!(built.percent, Some(75.0));
        assert!(ps.last().unwrap().percent.unwrap() > 80.0);
    }

    #[test]
    fn apt_status_fd() {
        let mut a = AptParser;
        let d = a.feed("dlstatus:1:50.0:Retrieving file 1 of 2").unwrap();
        assert_eq!((d.stage, d.percent), (Stage::Downloading, Some(20.0)));
        let i = a.feed("pmstatus:cowsay:50:Installing cowsay (amd64)").unwrap();
        assert_eq!((i.stage, i.percent, i.package.as_deref()), (Stage::Installing, Some(70.0), Some("cowsay")));
        assert_eq!(a.feed("pmerror:x:10:boom").unwrap().stage, Stage::Failed);
        assert!(a.feed("Reading package lists...").is_none());
    }

    #[test]
    fn flatpak_lines() {
        let mut f = FlatpakParser;
        let p = f.feed("Installing 2/2… ████████████ 50%  1.2 MB/s").unwrap();
        assert_eq!((p.current, p.total), (Some(2), Some(2)));
        assert_eq!(p.percent, Some(75.0));
        assert_eq!(f.feed("Uninstalling 1/1…").unwrap().stage, Stage::Removing);
        assert!(f.feed("Note: something").is_none());
    }
}
