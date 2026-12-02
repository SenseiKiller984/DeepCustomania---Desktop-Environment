//! The layered configuration engine.
//!
//! ```text
//!   defaults ⊕ system files ⊕ user file ⊕ conf.d/*.toml        = base
//!   base ⊕ runtime.global                                      → selects mode + mode table
//!   base ⊕ overlay(mode) ⊕ runtime.mode[mode] ⊕ runtime.global  = effective
//! ```
//!
//! Runtime overrides (from IPC) sit on top of the mode overlay so that a live
//! `config.set` always takes effect, whichever mode is active.

use crate::modes::{self, ModeProfile};
use crate::path::{self, ConfigPath};
use crate::persist;
use crate::schema::Config;
use crate::tree::{self, Change};
use crate::validate;
use crate::xdg;
use crate::{APP_NAME, CONFIG_FILE};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Warning,
    Error,
}

/// A problem found while loading or validating configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub severity: Severity,
    /// File path, `runtime`, or `mode:<name>`.
    pub source: String,
    /// Config path the problem is about, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub message: String,
}

impl Diagnostic {
    fn new(severity: Severity, source: impl Into<String>, path: Option<String>, message: impl Into<String>) -> Self {
        Self { severity, source: source.into(), path, message: message.into() }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{0}")]
    BadPath(#[from] path::PathError),
    #[error("unknown configuration key {0}")]
    UnknownPath(String),
    #[error("unknown mode {0:?}")]
    UnknownMode(String),
    #[error("invalid configuration: {}", summarize(.0))]
    Invalid(Vec<Diagnostic>),
    #[error("{0}")]
    Persist(#[from] persist::PersistError),
}

fn summarize(d: &[Diagnostic]) -> String {
    d.iter()
        .map(|d| match &d.path {
            Some(p) => format!("{p}: {}", d.message),
            None => format!("{}: {}", d.source, d.message),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

impl ConfigError {
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        match self {
            ConfigError::Invalid(d) => d.clone(),
            other => vec![Diagnostic::new(Severity::Error, "runtime", None, other.to_string())],
        }
    }
}

/// Where a runtime override is stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Applies in every mode (and beats mode profiles).
    #[default]
    Global,
    /// Applies only while the current mode is active.
    Mode,
}

/// Which view of the configuration to read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Layer {
    /// The validated, fully resolved configuration.
    #[default]
    Effective,
    /// Built-in defaults.
    Defaults,
    /// Defaults merged with all files (no mode, no runtime).
    Files,
    /// The active mode's overlay.
    Mode,
    /// Global runtime overrides.
    Runtime,
}

/// What caused a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeSource {
    File,
    Ipc,
    Mode,
    Reset,
    Save,
}

/// Result of a successful mutation.
#[derive(Clone, Debug, Serialize)]
pub struct Outcome {
    pub source: ChangeSource,
    pub generation: u64,
    pub changes: Vec<Change>,
    /// `(from, to)` when the active mode changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode_changed: Option<(String, String)>,
    /// Warnings produced by the new configuration.
    pub warnings: Vec<Diagnostic>,
}

/// Files the engine reads.
#[derive(Clone, Debug, Serialize)]
pub struct Sources {
    /// System-wide files, lowest priority first.
    pub system_files: Vec<PathBuf>,
    /// The user's main file (also the target of `save`).
    pub user_file: PathBuf,
    /// Directory of `*.toml` drop-ins loaded after the user file.
    pub dropin_dir: Option<PathBuf>,
}

impl Sources {
    /// Standard XDG locations, honouring `$NEONTV_CONFIG` for the user file.
    pub fn discover() -> Self {
        let system_files = xdg::config_dirs().into_iter().rev().map(|d| d.join(APP_NAME).join(CONFIG_FILE)).collect();
        match std::env::var_os("NEONTV_CONFIG").filter(|v| !v.is_empty()) {
            Some(file) => Self::for_user_file(PathBuf::from(file), system_files),
            None => {
                let dir = xdg::config_home().join(APP_NAME);
                Self { system_files, user_file: dir.join(CONFIG_FILE), dropin_dir: Some(dir.join("conf.d")) }
            }
        }
    }

    /// Use `user_file` (and its sibling `conf.d`) plus the given system files.
    pub fn for_user_file(user_file: PathBuf, system_files: Vec<PathBuf>) -> Self {
        let dropin_dir = user_file.parent().map(|d| d.join("conf.d"));
        Self { system_files, user_file, dropin_dir }
    }

    /// Only `user_file` and its `conf.d`, no system files (useful for tests).
    pub fn isolated(user_file: PathBuf) -> Self {
        Self::for_user_file(user_file, Vec::new())
    }

    /// Directories to watch for changes.
    pub fn watch_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut push = |p: Option<&Path>| {
            if let Some(p) = p
                && !dirs.iter().any(|d| d == p)
            {
                dirs.push(p.to_path_buf());
            }
        };
        for f in &self.system_files {
            push(f.parent());
        }
        push(self.user_file.parent());
        push(self.dropin_dir.as_deref());
        dirs
    }

    /// True if a changed file is one the engine reads.
    pub fn is_relevant(&self, changed: &Path) -> bool {
        changed == self.user_file
            || self.system_files.iter().any(|f| f == changed)
            || self
                .dropin_dir
                .as_ref()
                .is_some_and(|d| changed.parent() == Some(d) && changed.extension().is_some_and(|e| e == "toml"))
    }
}

/// One loaded file.
#[derive(Clone, Debug, Serialize)]
pub struct FileLayer {
    pub path: PathBuf,
    #[serde(skip)]
    pub value: Value,
}

/// Effective state computed from layers.
struct Computed {
    config: Config,
    value: Value,
    overlay: Value,
    diagnostics: Vec<Diagnostic>,
}

pub struct ConfigEngine {
    sources: Sources,
    files: Vec<FileLayer>,
    runtime: Value,
    runtime_mode: BTreeMap<String, Value>,
    current: Computed,
    load_diagnostics: Vec<Diagnostic>,
    generation: u64,
}

impl std::fmt::Debug for ConfigEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigEngine")
            .field("sources", &self.sources)
            .field("generation", &self.generation)
            .field("mode", &self.current.config.general.mode)
            .finish_non_exhaustive()
    }
}

fn empty() -> Value {
    Value::Object(Map::new())
}

/// Read and parse every source file. Files that fail to parse produce error
/// diagnostics and are skipped.
fn read_files(sources: &Sources, include_dropins: bool) -> (Vec<FileLayer>, Vec<Diagnostic>) {
    let mut files = Vec::new();
    let mut diags = Vec::new();
    let mut load = |path: &Path| match fs::read_to_string(path) {
        Ok(text) => match toml::from_str::<toml::Table>(&text) {
            Ok(table) => match serde_json::to_value(table) {
                Ok(value) => files.push(FileLayer { path: path.to_path_buf(), value }),
                Err(e) => diags.push(Diagnostic::new(Severity::Error, path.display().to_string(), None, e.to_string())),
            },
            Err(e) => diags.push(Diagnostic::new(
                Severity::Error,
                path.display().to_string(),
                None,
                e.to_string().trim_end().to_owned(),
            )),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => diags.push(Diagnostic::new(Severity::Error, path.display().to_string(), None, e.to_string())),
    };
    for f in &sources.system_files {
        load(f);
    }
    load(&sources.user_file);
    if include_dropins && let Some(dir) = &sources.dropin_dir {
        let mut entries: Vec<PathBuf> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "toml") && p.is_file())
            .collect();
        entries.sort();
        for p in entries {
            load(&p);
        }
    }
    (files, diags)
}

fn deserialize(value: &Value) -> Result<Config, Diagnostic> {
    serde_path_to_error::deserialize::<_, Config>(value).map_err(|e| {
        let p = e.path().to_string();
        Diagnostic::new(Severity::Error, "config", (p != ".").then_some(p), e.inner().to_string())
    })
}

fn compute(
    files: &[FileLayer],
    runtime: &Value,
    runtime_mode: &BTreeMap<String, Value>,
    strict: Option<bool>,
) -> Result<Computed, Vec<Diagnostic>> {
    let mut base = Config::default_value().clone();
    for f in files {
        tree::merge(&mut base, &f.value);
    }
    let declared = tree::merged(&base, runtime);
    let mode = declared.pointer("/general/mode").and_then(Value::as_str).unwrap_or("classic").to_owned();
    let mode_table: BTreeMap<String, ModeProfile> = match declared.get("modes") {
        Some(m) => serde_path_to_error::deserialize(m).map_err(|e| {
            vec![Diagnostic::new(Severity::Error, "config", Some(format!("modes.{}", e.path())), e.inner().to_string())]
        })?,
        None => BTreeMap::new(),
    };
    let overlay = modes::resolve_overlay(&mode_table, &mode, &base).map_err(|e| {
        vec![Diagnostic::new(Severity::Error, format!("mode:{mode}"), Some("general.mode".into()), e.to_string())]
    })?;

    let mut eff = tree::merged(&base, &overlay);
    if let Some(rm) = runtime_mode.get(&mode) {
        tree::merge(&mut eff, rm);
    }
    tree::merge(&mut eff, runtime);

    let config = deserialize(&eff).map_err(|d| vec![d])?;
    let issues = validate::validate(&config);
    if !issues.is_empty() {
        return Err(issues
            .into_iter()
            .map(|i| Diagnostic::new(Severity::Error, "config", Some(i.path), i.message))
            .collect());
    }
    let value = serde_json::to_value(&config).expect("config serializes");

    // Unknown keys: anything in a layer that did not survive the round trip.
    let strict = strict.unwrap_or(config.engine.strict);
    let mut diagnostics = Vec::new();
    for f in files {
        for p in tree::unknown_paths(&f.value, &value) {
            diagnostics.push(Diagnostic::new(
                if strict { Severity::Error } else { Severity::Warning },
                f.path.display().to_string(),
                Some(p.to_string()),
                "unknown key (ignored)",
            ));
        }
    }
    for p in tree::unknown_paths(&overlay, &value) {
        diagnostics.push(Diagnostic::new(
            Severity::Warning,
            format!("mode:{mode}"),
            Some(p.to_string()),
            "unknown key in mode overrides (ignored)",
        ));
    }
    let runtime_layers = std::iter::once(runtime).chain(runtime_mode.get(&mode));
    for layer in runtime_layers {
        if let Some(p) = tree::unknown_paths(layer, &value).into_iter().next() {
            return Err(vec![Diagnostic::new(
                Severity::Error,
                "runtime",
                Some(p.to_string()),
                "unknown configuration key",
            )]);
        }
    }
    if strict && diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Err(diagnostics);
    }

    // Lint the inactive modes so broken profiles are reported before use.
    for name in mode_table.keys().filter(|m| **m != mode) {
        let other = modes::resolve_overlay(&mode_table, name, &base).map_err(|e| e.to_string()).and_then(|ov| {
            let mut v = tree::merged(&base, &ov);
            tree::strip(&mut v, &[ConfigPath::root().key("general").key("mode")]);
            path::set(&mut v, &"general.mode".parse().expect("static path"), Value::String(name.clone()))
                .map_err(|e| e.to_string())?;
            let c = deserialize(&v).map_err(|d| format!("{}: {}", d.path.unwrap_or_default(), d.message))?;
            match validate::validate(&c).first() {
                Some(i) => Err(format!("{}: {}", i.path, i.message)),
                None => Ok(()),
            }
        });
        if let Err(msg) = other {
            diagnostics.push(Diagnostic::new(
                Severity::Warning,
                format!("mode:{name}"),
                None,
                format!("profile is invalid: {msg}"),
            ));
        }
    }

    Ok(Computed { config, value, overlay, diagnostics })
}

impl ConfigEngine {
    /// Load from `sources`. Files that fail to parse or validate are skipped
    /// (with diagnostics) so the session always starts.
    pub fn load(sources: Sources) -> Self {
        let (mut files, mut load_diagnostics) = read_files(&sources, true);
        let empty_rt = empty();
        let no_modes = BTreeMap::new();
        let current = loop {
            match compute(&files, &empty_rt, &no_modes, None) {
                Ok(c) => break c,
                Err(diags) => {
                    let culprit = files.pop();
                    for mut d in diags {
                        if let Some(f) = &culprit {
                            d.source = f.path.display().to_string();
                            d.message = format!("{} (file skipped)", d.message);
                        }
                        load_diagnostics.push(d);
                    }
                    if culprit.is_none() {
                        unreachable!("built-in defaults must always validate");
                    }
                }
            }
        };
        let mut engine = Self {
            sources,
            files,
            runtime: empty(),
            runtime_mode: BTreeMap::new(),
            current,
            load_diagnostics,
            generation: 1,
        };
        engine.load_diagnostics.append(&mut engine.current.diagnostics);
        engine
    }

    /// Engine with built-in defaults only and no files.
    pub fn defaults_only() -> Self {
        Self::load(Sources {
            system_files: Vec::new(),
            user_file: PathBuf::from("/nonexistent/neontv.toml"),
            dropin_dir: None,
        })
    }

    pub fn config(&self) -> &Config {
        &self.current.config
    }

    pub fn value(&self) -> &Value {
        &self.current.value
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn sources(&self) -> &Sources {
        &self.sources
    }

    pub fn files(&self) -> &[FileLayer] {
        &self.files
    }

    pub fn mode(&self) -> &str {
        &self.current.config.general.mode
    }

    /// Diagnostics from the last load/reload and the current configuration.
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.load_diagnostics
    }

    /// Read a path from a layer. Returns `None` when the path is absent.
    pub fn get(&self, path: &ConfigPath, layer: Layer) -> Option<Value> {
        let owned;
        let root: &Value = match layer {
            Layer::Effective => &self.current.value,
            Layer::Defaults => Config::default_value(),
            Layer::Files => {
                let mut base = Config::default_value().clone();
                for f in &self.files {
                    tree::merge(&mut base, &f.value);
                }
                owned = base;
                &owned
            }
            Layer::Mode => &self.current.overlay,
            Layer::Runtime => &self.runtime,
        };
        path::get(root, path).cloned()
    }

    /// Runtime overrides: `(global, per-mode)`.
    pub fn runtime_overrides(&self) -> (&Value, &BTreeMap<String, Value>) {
        (&self.runtime, &self.runtime_mode)
    }

    fn commit(&mut self, next: Computed, source: ChangeSource) -> Outcome {
        let old_mode = self.current.config.general.mode.clone();
        let changes = tree::diff(&self.current.value, &next.value);
        let warnings = next.diagnostics.clone();
        self.current = next;
        if !changes.is_empty() {
            self.generation += 1;
        }
        let new_mode = self.current.config.general.mode.clone();
        Outcome {
            source,
            generation: self.generation,
            changes,
            mode_changed: (old_mode != new_mode).then_some((old_mode, new_mode)),
            warnings,
        }
    }

    fn try_runtime(
        &mut self,
        runtime: Value,
        runtime_mode: BTreeMap<String, Value>,
        source: ChangeSource,
    ) -> Result<Outcome, ConfigError> {
        let next = compute(&self.files, &runtime, &runtime_mode, None).map_err(ConfigError::Invalid)?;
        self.runtime = runtime;
        self.runtime_mode = runtime_mode;
        Ok(self.commit(next, source))
    }

    fn check_known(&self, p: &ConfigPath) -> Result<(), ConfigError> {
        // A path is settable when it, or its parent map/table, exists in the
        // effective tree (new map keys such as a fresh hotkey are allowed).
        if p.is_root() {
            return Err(ConfigError::UnknownPath("(root)".into()));
        }
        if path::get(&self.current.value, p).is_some() {
            return Ok(());
        }
        let parent = p.parent().unwrap_or_default();
        match path::get(&self.current.value, &parent) {
            Some(Value::Object(_)) if is_open_map(&parent) => Ok(()),
            Some(Value::Array(a)) if matches!(p.0.last(), Some(path::Segment::Index(i)) if *i <= a.len()) => Ok(()),
            _ => {
                // Allow setting keys inside a value that does not exist yet
                // under an open map, e.g. `hotkeys.bindings."Ctrl+K".call`.
                let mut anc = parent.parent();
                while let Some(a) = anc {
                    if path::get(&self.current.value, &a).is_some() {
                        return if is_open_map(&a) { Ok(()) } else { Err(ConfigError::UnknownPath(p.to_string())) };
                    }
                    anc = a.parent();
                }
                Err(ConfigError::UnknownPath(p.to_string()))
            }
        }
    }

    /// Set a value at a path. The change is validated before it takes effect.
    pub fn set(&mut self, p: &ConfigPath, value: Value, scope: Scope) -> Result<Outcome, ConfigError> {
        self.apply(&[Op::Set { path: p.clone(), value, scope }])
    }

    /// Apply several operations atomically: either all take effect or none.
    pub fn apply(&mut self, ops: &[Op]) -> Result<Outcome, ConfigError> {
        let mut runtime = self.runtime.clone();
        let mut runtime_mode = self.runtime_mode.clone();
        let mode = self.mode().to_owned();
        let mut source = ChangeSource::Ipc;
        for op in ops {
            match op {
                Op::Set { path: p, value, scope } => {
                    if p.first_key() == Some("modes") && *scope == Scope::Mode {
                        return Err(ConfigError::UnknownPath(format!(
                            "{p} (mode profiles cannot be set with mode scope)"
                        )));
                    }
                    self.check_known(p)?;
                    let target = match scope {
                        Scope::Global => &mut runtime,
                        Scope::Mode => runtime_mode.entry(mode.clone()).or_insert_with(empty),
                    };
                    path::set(target, p, value.clone())?;
                }
                Op::Reset { path: p, scope } => {
                    source = ChangeSource::Reset;
                    let targets: Vec<&mut Value> = match scope {
                        Some(Scope::Global) => vec![&mut runtime],
                        Some(Scope::Mode) => runtime_mode.get_mut(&mode).into_iter().collect(),
                        None => std::iter::once(&mut runtime).chain(runtime_mode.values_mut()).collect(),
                    };
                    for t in targets {
                        match p {
                            Some(p) => {
                                path::remove(t, p);
                            }
                            None => *t = empty(),
                        }
                    }
                }
            }
        }
        runtime_mode.retain(|_, v| v.as_object().is_some_and(|m| !m.is_empty()));
        self.try_runtime(runtime, runtime_mode, source)
    }

    /// Remove runtime overrides at `p` (or all of them).
    pub fn reset(&mut self, p: Option<&ConfigPath>, scope: Option<Scope>) -> Result<Outcome, ConfigError> {
        self.apply(&[Op::Reset { path: p.cloned(), scope }])
    }

    /// Switch the active mode (a runtime override of `general.mode`).
    pub fn set_mode(&mut self, name: &str) -> Result<Outcome, ConfigError> {
        if !self.current.config.modes.contains_key(name) {
            return Err(ConfigError::UnknownMode(name.to_owned()));
        }
        let mut runtime = self.runtime.clone();
        path::set(&mut runtime, &"general.mode".parse().expect("static path"), Value::String(name.to_owned()))?;
        let mut out = self.try_runtime(runtime, self.runtime_mode.clone(), ChangeSource::Mode)?;
        out.source = ChangeSource::Mode;
        Ok(out)
    }

    /// Step through `general.mode_cycle`.
    pub fn cycle_mode(&mut self, delta: i64) -> Result<Outcome, ConfigError> {
        let cycle = &self.current.config.general.mode_cycle;
        let len = cycle.len() as i64;
        let pos = cycle.iter().position(|m| m == self.mode()).map_or(-1, |p| p as i64);
        let start = if pos < 0 && delta < 0 { 0 } else { pos };
        let next = cycle[(start + delta).rem_euclid(len) as usize].clone();
        self.set_mode(&next)
    }

    /// Re-read files. On failure the previous configuration stays active and
    /// the error lists what is wrong.
    pub fn reload(&mut self) -> Result<Outcome, ConfigError> {
        let (files, mut diags) = read_files(&self.sources, self.current.config.engine.conf_d);
        if diags.iter().any(|d| d.severity == Severity::Error) {
            self.load_diagnostics = diags.clone();
            return Err(ConfigError::Invalid(diags));
        }
        // Last writer wins: a key that changed on disk drops any older runtime
        // override of that key, so editing the file always takes effect.
        let (runtime, runtime_mode) = self.without_overrides_of(&files);
        match compute(&files, &runtime, &runtime_mode, None) {
            Ok(next) => {
                self.files = files;
                self.runtime = runtime;
                self.runtime_mode = runtime_mode;
                diags.extend(next.diagnostics.iter().cloned());
                self.load_diagnostics = diags;
                Ok(self.commit(next, ChangeSource::File))
            }
            Err(errors) => {
                self.load_diagnostics = errors.clone();
                Err(ConfigError::Invalid(errors))
            }
        }
    }

    /// Runtime layers minus overrides of keys whose file value changed.
    fn without_overrides_of(&self, new_files: &[FileLayer]) -> (Value, BTreeMap<String, Value>) {
        let base = |files: &[FileLayer]| {
            let mut b = Config::default_value().clone();
            for f in files {
                tree::merge(&mut b, &f.value);
            }
            b
        };
        let mut runtime = self.runtime.clone();
        let mut runtime_mode = self.runtime_mode.clone();
        for change in tree::diff(&base(&self.files), &base(new_files)) {
            path::remove(&mut runtime, &change.path);
            for layer in runtime_mode.values_mut() {
                path::remove(layer, &change.path);
            }
        }
        runtime_mode.retain(|_, v| v.as_object().is_some_and(|m| !m.is_empty()));
        (runtime, runtime_mode)
    }

    /// Persist runtime overrides into the user file (preserving its comments)
    /// and clear them. With `only`, persist just those paths.
    pub fn save(&mut self, only: Option<&[ConfigPath]>) -> Result<SaveReport, ConfigError> {
        let wanted = |p: &ConfigPath| only.is_none_or(|list| list.iter().any(|w| p.starts_with(w) || w.starts_with(p)));
        let mut edits: Vec<(ConfigPath, Option<Value>)> = Vec::new();
        for (p, v) in tree::leaves(&self.runtime) {
            if wanted(&p) {
                edits.push((p, Some(v.clone())));
            }
        }
        for (mode, layer) in &self.runtime_mode {
            for (p, v) in tree::leaves(layer) {
                if wanted(&p) {
                    let target = ConfigPath::root().key("modes").key(mode.clone()).key("overrides").join(&p);
                    edits.push((target, Some(v.clone())));
                }
            }
        }
        let written: Vec<String> = edits.iter().map(|(p, _)| p.to_string()).collect();
        if !edits.is_empty() {
            persist::edit_file(&self.sources.user_file, &edits)?;
        }
        // Drop what was saved from the runtime layers, then reload so the file
        // now provides those values. Nothing changes in the effective config.
        let mut runtime = self.runtime.clone();
        let mut runtime_mode = self.runtime_mode.clone();
        match only {
            None => {
                runtime = empty();
                runtime_mode.clear();
            }
            Some(list) => {
                for p in list {
                    path::remove(&mut runtime, p);
                    for layer in runtime_mode.values_mut() {
                        path::remove(layer, p);
                    }
                }
            }
        }
        runtime_mode.retain(|_, v| v.as_object().is_some_and(|m| !m.is_empty()));
        self.runtime = runtime;
        self.runtime_mode = runtime_mode;
        let outcome = self.reload()?;
        Ok(SaveReport { file: self.sources.user_file.clone(), written, outcome })
    }

    /// Mode names with their profiles.
    pub fn modes(&self) -> &BTreeMap<String, ModeProfile> {
        &self.current.config.modes
    }
}

/// Map-typed sections where arbitrary new keys are allowed.
fn is_open_map(p: &ConfigPath) -> bool {
    const OPEN: &[&str] = &[
        "modes",
        "display.outputs",
        "theme.overrides",
        "animation.curves",
        "cursor.gamepad.buttons",
        "hotkeys.bindings",
        "audio.sfx.cues",
        "audio.bgm.tracks",
        "icons.overrides",
        "store.category_overrides",
        "files.open_with",
        "session.env",
        "remote.buttons",
        "remote.gestures",
    ];
    let s = p.to_string();
    OPEN.contains(&s.as_str())
        || (p.0.len() >= 3
            && p.first_key() == Some("modes")
            && matches!(&p.0[2], path::Segment::Key(k) if k == "overrides" || k == "compose"))
        || (p.0.len() == 4 && s.starts_with("hotkeys.bindings.") && s.ends_with(".params"))
}

/// One operation in an atomic batch.
#[derive(Clone, Debug)]
pub enum Op {
    Set { path: ConfigPath, value: Value, scope: Scope },
    Reset { path: Option<ConfigPath>, scope: Option<Scope> },
}

#[derive(Clone, Debug, Serialize)]
pub struct SaveReport {
    pub file: PathBuf,
    pub written: Vec<String>,
    #[serde(skip)]
    pub outcome: Outcome,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(s: &str) -> ConfigPath {
        s.parse().unwrap()
    }

    fn engine_with(toml_text: &str) -> (tempfile::TempDir, ConfigEngine) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("neontv.toml");
        fs::write(&file, toml_text).unwrap();
        let e = ConfigEngine::load(Sources::isolated(file));
        (dir, e)
    }

    #[test]
    fn defaults_load_cleanly() {
        let e = ConfigEngine::defaults_only();
        assert_eq!(e.mode(), "classic");
        assert!(e.diagnostics().is_empty(), "{:#?}", e.diagnostics());
        assert_eq!(e.config().grid.columns, 4);
        assert_eq!(e.config().grid.rows, 3);
    }

    #[test]
    fn files_layer_over_defaults() {
        let (_d, e) = engine_with("[grid]\ncolumns = 5\n[theme.overrides]\naccent = \"#ff00ff\"\n[typo]\nx = 1\n");
        assert_eq!(e.config().grid.columns, 5);
        assert_eq!(e.config().theme.overrides["accent"].to_hex(), "#ff00ff");
        let unknown: Vec<_> = e.diagnostics().iter().filter_map(|d| d.path.clone()).collect();
        assert_eq!(unknown, ["typo"]);
    }

    #[test]
    fn invalid_file_is_skipped_at_startup() {
        let (_d, e) = engine_with("[grid]\ncolumns = \"lots\"\n");
        assert_eq!(e.config().grid.columns, 4);
        assert!(e.diagnostics().iter().any(|d| d.severity == Severity::Error));
        let (_d, e) = engine_with("this is not toml");
        assert_eq!(e.config().grid.columns, 4);
        assert!(!e.diagnostics().is_empty());
    }

    #[test]
    fn set_validates_and_reports_changes() {
        let mut e = ConfigEngine::defaults_only();
        let out = e.set(&p("grid.columns"), json!(6), Scope::Global).unwrap();
        assert_eq!(out.changes.len(), 1);
        assert_eq!(out.changes[0].path.to_string(), "grid.columns");
        assert_eq!(out.changes[0].old, json!(4));
        assert_eq!(e.config().grid.columns, 6);
        let g = e.generation();

        assert!(matches!(e.set(&p("grid.columns"), json!("six"), Scope::Global), Err(ConfigError::Invalid(_))));
        assert!(matches!(e.set(&p("grid.columns"), json!(99), Scope::Global), Err(ConfigError::Invalid(_))));
        assert!(matches!(e.set(&p("grid.nonsense"), json!(1), Scope::Global), Err(ConfigError::UnknownPath(_))));
        assert_eq!(e.config().grid.columns, 6, "failed sets do not apply");
        assert_eq!(e.generation(), g);

        // Unchanged value → no changes, generation stays.
        let out = e.set(&p("grid.columns"), json!(6), Scope::Global).unwrap();
        assert!(out.changes.is_empty());
    }

    #[test]
    fn open_maps_accept_new_keys() {
        let mut e = ConfigEngine::defaults_only();
        e.set(&p(r#"hotkeys.bindings."Ctrl+Alt+T".call"#), json!("process.spawn"), Scope::Global).unwrap();
        assert_eq!(e.config().hotkeys.bindings["Ctrl+Alt+T"].call, "process.spawn");
        e.set(&p("theme.overrides.accent"), json!("#00e5ff"), Scope::Global).unwrap();
        e.set(&p("display.outputs.DP-1.scale"), json!(1.5), Scope::Global).unwrap();
        assert_eq!(e.config().display.outputs["DP-1"].scale, 1.5);
        assert!(e.set(&p("theme.overrides.accent"), json!("not a colour"), Scope::Global).is_err());
        assert!(e.set(&p(r#"hotkeys.bindings."Bogus+K".call"#), json!("x.y"), Scope::Global).is_err());
    }

    #[test]
    fn modes_apply_and_runtime_wins() {
        let mut e = ConfigEngine::defaults_only();
        assert!(e.config().animation.enabled);
        let out = e.set_mode("barebones").unwrap();
        assert_eq!(out.mode_changed, Some(("classic".into(), "barebones".into())));
        assert!(!e.config().animation.enabled);
        assert!(out.changes.iter().any(|c| c.path.to_string() == "animation.enabled"));
        // A live set beats the mode profile.
        e.set(&p("animation.enabled"), json!(true), Scope::Global).unwrap();
        assert!(e.config().animation.enabled);
        // Mode-scoped overrides only apply in their mode.
        e.set(&p("grid.columns"), json!(2), Scope::Mode).unwrap();
        assert_eq!(e.config().grid.columns, 2);
        e.set_mode("classic").unwrap();
        assert_eq!(e.config().grid.columns, 4);
        e.set_mode("barebones").unwrap();
        assert_eq!(e.config().grid.columns, 2);
        assert!(matches!(e.set_mode("nope"), Err(ConfigError::UnknownMode(_))));
    }

    #[test]
    fn inherited_and_composed_modes() {
        let mut e = ConfigEngine::defaults_only();
        e.set_mode("expert").unwrap();
        assert!(e.config().telemetry.enabled, "inherited from advanced");
        assert!(e.config().telemetry.frame_graph);
        assert!(e.config().ipc.log_traffic);
        e.set_mode("custom").unwrap();
        assert!(e.config().telemetry.enabled, "composed from advanced");
        assert!(!e.config().audio.sfx.enabled, "composed from barebones");
        assert!(e.config().animation.enabled, "not composed");
    }

    #[test]
    fn cycling() {
        let mut e = ConfigEngine::defaults_only();
        e.cycle_mode(1).unwrap();
        assert_eq!(e.mode(), "store");
        e.cycle_mode(-2).unwrap();
        assert_eq!(e.mode(), "custom");
    }

    #[test]
    fn atomic_apply() {
        let mut e = ConfigEngine::defaults_only();
        let ops = [
            Op::Set { path: p("grid.columns"), value: json!(5), scope: Scope::Global },
            Op::Set { path: p("grid.rows"), value: json!("bad"), scope: Scope::Global },
        ];
        assert!(e.apply(&ops).is_err());
        assert_eq!(e.config().grid.columns, 4, "nothing applied");
    }

    #[test]
    fn reset_restores_lower_layers() {
        let (_d, mut e) = engine_with("[grid]\ncolumns = 5\n");
        e.set(&p("grid.columns"), json!(7), Scope::Global).unwrap();
        let out = e.reset(Some(&p("grid.columns")), None).unwrap();
        assert_eq!(e.config().grid.columns, 5);
        assert_eq!(out.changes[0].new, json!(5));
        e.set(&p("grid.rows"), json!(2), Scope::Global).unwrap();
        e.reset(None, None).unwrap();
        assert_eq!(e.config().grid.rows, 3);
    }

    #[test]
    fn reload_keeps_good_config_on_error() {
        let (d, mut e) = engine_with("[grid]\ncolumns = 5\n");
        let file = d.path().join("neontv.toml");
        fs::write(&file, "[grid]\ncolumns = 6\n").unwrap();
        let out = e.reload().unwrap();
        assert_eq!(out.source, ChangeSource::File);
        assert_eq!(e.config().grid.columns, 6);
        fs::write(&file, "[grid]\ncolumns = [").unwrap();
        assert!(e.reload().is_err());
        assert_eq!(e.config().grid.columns, 6);
        fs::write(&file, "[grid]\ncolumns = 0\n").unwrap();
        assert!(e.reload().is_err());
        assert_eq!(e.config().grid.columns, 6);
    }

    #[test]
    fn newest_edit_wins() {
        let (d, mut e) = engine_with("[grid]\ncolumns = 5\n");
        let file = d.path().join("neontv.toml");
        e.set(&p("grid.columns"), json!(7), Scope::Global).unwrap();
        e.set(&p("grid.rows"), json!(2), Scope::Global).unwrap();
        e.set(&p("grid.gap"), json!(1.0), Scope::Mode).unwrap();
        // The file changes columns and gap: those runtime overrides are dropped.
        fs::write(&file, "[grid]\ncolumns = 9\ngap = 30.0\n").unwrap();
        let out = e.reload().unwrap();
        assert_eq!(e.config().grid.columns, 9);
        assert_eq!(e.config().grid.gap, 30.0);
        assert!(out.changes.iter().any(|c| c.path.to_string() == "grid.columns"));
        // rows was not touched on disk, so the live value stays.
        assert_eq!(e.config().grid.rows, 2);
        // An unrelated edit keeps live overrides.
        fs::write(&file, "[grid]\ncolumns = 9\ngap = 30.0\n[theme]\npack = \"x\"\n").unwrap();
        e.reload().unwrap();
        assert_eq!(e.config().grid.rows, 2);
    }

    #[test]
    fn dropins_load_in_order() {
        let (d, mut e) = engine_with("[grid]\ncolumns = 5\n");
        let conf_d = d.path().join("conf.d");
        fs::create_dir(&conf_d).unwrap();
        fs::write(conf_d.join("10-a.toml"), "[grid]\ncolumns = 6\nrows = 2\n").unwrap();
        fs::write(conf_d.join("20-b.toml"), "[grid]\ncolumns = 7\n").unwrap();
        fs::write(conf_d.join("ignored.txt"), "[grid]\ncolumns = 1\n").unwrap();
        e.reload().unwrap();
        assert_eq!((e.config().grid.columns, e.config().grid.rows), (7, 2));
    }

    #[test]
    fn save_persists_runtime_overrides() {
        let (d, mut e) = engine_with("# keep me\n[grid]\ncolumns = 5\n");
        e.set(&p("grid.rows"), json!(2), Scope::Global).unwrap();
        e.set_mode("barebones").unwrap();
        e.set(&p("grid.gap"), json!(4.0), Scope::Mode).unwrap();
        let report = e.save(None).unwrap();
        // Only the mode table itself gains the persisted profile override;
        // no applied setting changes.
        let changed: Vec<String> = report.outcome.changes.iter().map(|c| c.path.to_string()).collect();
        assert_eq!(changed, ["modes.barebones.overrides.grid.gap"]);
        let text = fs::read_to_string(d.path().join("neontv.toml")).unwrap();
        assert!(text.contains("# keep me"));
        let v: toml::Value = toml::from_str(&text).unwrap();
        assert_eq!(v["grid"]["rows"].as_integer(), Some(2));
        assert_eq!(v["general"]["mode"].as_str(), Some("barebones"));
        assert_eq!(v["modes"]["barebones"]["overrides"]["grid"]["gap"].as_float(), Some(4.0));
        assert_eq!(e.runtime_overrides().0, &json!({}));
        assert_eq!(e.config().grid.gap, 4.0);
        assert_eq!(e.mode(), "barebones");
    }

    #[test]
    fn broken_inactive_mode_is_a_warning() {
        let (_d, e) = engine_with("[modes.store.overrides.grid]\ncolumns = 0\n");
        assert_eq!(e.mode(), "classic");
        assert!(
            e.diagnostics().iter().any(|d| d.source == "mode:store" && d.severity == Severity::Warning),
            "{:#?}",
            e.diagnostics()
        );
    }

    #[test]
    fn layers_are_readable() {
        let (_d, mut e) = engine_with("[grid]\ncolumns = 5\n");
        e.set_mode("store").unwrap();
        e.set(&p("grid.gap"), json!(3.0), Scope::Global).unwrap();
        assert_eq!(e.get(&p("grid.columns"), Layer::Defaults), Some(json!(4)));
        assert_eq!(e.get(&p("grid.columns"), Layer::Files), Some(json!(5)));
        assert_eq!(e.get(&p("grid.live_previews"), Layer::Mode), Some(json!(false)));
        assert_eq!(e.get(&p("grid.gap"), Layer::Runtime), Some(json!(3.0)));
        assert_eq!(e.get(&p("grid.gap"), Layer::Effective), Some(json!(3.0)));
    }
}
