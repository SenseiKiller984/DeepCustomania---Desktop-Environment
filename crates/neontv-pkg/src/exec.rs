//! Running query commands. Abstracted so parsers can be tested with fixtures.

use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Output of a finished command.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Output {
    /// Exit code (`-1` when killed by a signal).
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == 0
    }
}

pub trait Exec: Send + Sync {
    /// Run a command to completion with `LC_ALL=C` and no stdin.
    fn run(&self, argv: &[&str]) -> io::Result<Output>;
    /// Locate an executable on `$PATH`.
    fn which(&self, program: &str) -> Option<PathBuf>;
}

/// Runs real processes.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemExec;

impl Exec for SystemExec {
    fn run(&self, argv: &[&str]) -> io::Result<Output> {
        let (prog, args) =
            argv.split_first().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty argv"))?;
        let out = Command::new(prog).args(args).env("LC_ALL", "C").stdin(Stdio::null()).output()?;
        Ok(Output {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    fn which(&self, program: &str) -> Option<PathBuf> {
        which(program)
    }
}

/// Search `$PATH` for an executable file.
pub fn which(program: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    if program.contains('/') {
        let p = PathBuf::from(program);
        return p.is_file().then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(program))
        .find(|p| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

/// Canned outputs for tests: argv (joined by spaces) → output.
#[derive(Debug, Default)]
pub struct FixtureExec {
    pub outputs: std::collections::HashMap<String, Output>,
    pub tools: Vec<String>,
    pub calls: std::sync::Mutex<Vec<String>>,
}

impl FixtureExec {
    pub fn with_tools(tools: &[&str]) -> Self {
        Self { tools: tools.iter().map(|s| (*s).to_owned()).collect(), ..Self::default() }
    }

    pub fn on(mut self, argv: &str, stdout: &str) -> Self {
        self.outputs.insert(argv.to_owned(), Output { code: 0, stdout: stdout.to_owned(), stderr: String::new() });
        self
    }

    pub fn on_fail(mut self, argv: &str, code: i32, stderr: &str) -> Self {
        self.outputs.insert(argv.to_owned(), Output { code, stdout: String::new(), stderr: stderr.to_owned() });
        self
    }
}

impl Exec for FixtureExec {
    fn run(&self, argv: &[&str]) -> io::Result<Output> {
        let key = argv.join(" ");
        self.calls.lock().expect("not poisoned").push(key.clone());
        self.outputs
            .get(&key)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("no fixture for `{key}`")))
    }

    fn which(&self, program: &str) -> Option<PathBuf> {
        self.tools.iter().any(|t| t == program).then(|| PathBuf::from(format!("/usr/bin/{program}")))
    }
}
