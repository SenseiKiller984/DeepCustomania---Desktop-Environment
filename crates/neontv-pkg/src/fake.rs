//! In-memory backend with scripted jobs, for tests and UI development.
//! Enabled with the `fake` cargo feature and `store.backends = ["fake"]`.

use crate::progress::PacmanParser;
use crate::{Backend, BackendStatus, Ctx, Details, Operation, Package, PkgError, Plan, ProgressParser, Result, Update};

const CATALOG: &[(&str, &str, &str)] = &[
    ("neon-hello", "1.0-1", "Prints a friendly greeting"),
    ("retro-emu", "2.3-1", "A retro console emulator"),
    ("chiptune-player", "0.9-2", "Music player for chiptune modules"),
    ("space-blaster", "4.1-1", "Arcade game with lasers"),
    ("always-fails", "1.0-1", "Installing this package always fails"),
];

#[derive(Debug)]
pub struct Fake {
    ctx: Ctx,
}

impl Fake {
    pub fn new(ctx: Ctx) -> Self {
        Self { ctx }
    }

    fn package(&self, name: &str, version: &str, desc: &str) -> Package {
        let mut p = Package::new(self.id(), name);
        p.version = version.into();
        p.description = desc.into();
        p.repo = Some("fake".into());
        p.installed = name == "neon-hello";
        p.installed_version = p.installed.then(|| version.to_owned());
        p.category = self.ctx.categorizer.categorize(name, desc, &[], None);
        p
    }

    fn script(op: &Operation) -> String {
        let step = std::env::var("NEONTV_FAKE_STEP").unwrap_or_else(|_| "0.02".into());
        let pkgs = op.packages();
        let mut s = format!(
            "echo 'resolving dependencies...'; sleep {step}\necho 'Packages ({}) {}'\n",
            pkgs.len(),
            pkgs.join("-1.0-1 ")
        );
        let verb = if matches!(op, Operation::Remove(_)) { "removing" } else { "installing" };
        if verb == "installing" {
            s.push_str("echo ':: Retrieving packages...'\n");
            for p in pkgs {
                s.push_str(&format!("echo ' {p}-1.0-1-any downloading...'; sleep {step}\n"));
            }
            s.push_str("echo 'checking package integrity...'\n");
        }
        for p in pkgs {
            if p.contains("fail") {
                s.push_str("echo 'error: failed to commit transaction (conflicting files)' >&2; exit 1\n");
            }
            s.push_str(&format!("echo '{verb} {p}...'; sleep {step}\n"));
        }
        s.push_str("echo ':: Running post-transaction hooks...'\n");
        s
    }
}

impl Backend for Fake {
    fn id(&self) -> &'static str {
        "fake"
    }

    fn display_name(&self) -> &'static str {
        "Fake (testing)"
    }

    fn status(&self) -> BackendStatus {
        BackendStatus {
            id: self.id().into(),
            name: self.display_name().into(),
            available: true,
            can_modify: true,
            tool: Some("sh".into()),
            detail: "scripted test backend".into(),
        }
    }

    fn search(&self, query: &str, limit: usize) -> Result<Vec<Package>> {
        let q = query.to_lowercase();
        Ok(CATALOG
            .iter()
            .filter(|(n, _, d)| n.contains(&q) || d.to_lowercase().contains(&q))
            .take(limit)
            .map(|(n, v, d)| self.package(n, v, d))
            .collect())
    }

    fn info(&self, name: &str) -> Result<Details> {
        let (n, v, d) = CATALOG.iter().find(|(n, _, _)| *n == name).ok_or_else(|| PkgError::NotFound(name.into()))?;
        Ok(Details { package: self.package(n, v, d), licenses: vec!["MIT".into()], ..Details::default() })
    }

    fn installed(&self) -> Result<Vec<Package>> {
        Ok(vec![self.package("neon-hello", "1.0-1", "Prints a friendly greeting")])
    }

    fn updates(&self) -> Result<Vec<Update>> {
        Ok(vec![Update {
            id: "fake:neon-hello".into(),
            backend: "fake".into(),
            name: "neon-hello".into(),
            from: "1.0-1".into(),
            to: "1.1-1".into(),
        }])
    }

    fn plan(&self, op: &Operation) -> Result<Plan> {
        Ok(Plan {
            backend: self.id().into(),
            operation: op.clone(),
            argv: vec!["sh".into(), "-c".into(), Self::script(op)],
            env: vec![],
            elevated: false,
        })
    }

    fn progress_parser(&self) -> Box<dyn ProgressParser> {
        Box::new(PacmanParser::new())
    }
}
