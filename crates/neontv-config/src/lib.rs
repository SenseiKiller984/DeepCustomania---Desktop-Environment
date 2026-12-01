//! NeonTV configuration engine.
//!
//! * [`schema`] defines every tunable as a typed, documented struct.
//! * [`engine::ConfigEngine`] layers built-in defaults, system files, the user
//!   file, `conf.d` drop-ins, the active mode profile and runtime overrides
//!   into one validated effective configuration, and reports leaf-level diffs
//!   so consumers can apply changes live.
//! * [`path`] implements the dotted path syntax used by IPC (`grid.columns`,
//!   `hotkeys.bindings."$leader+Return".call`, `channels.pinned[0].title`).

pub mod docs;
pub mod engine;
pub mod modes;
pub mod path;
pub mod persist;
pub mod schema;
pub mod tree;
pub mod types;
pub mod validate;
pub mod xdg;

pub use engine::{ChangeSource, ConfigEngine, ConfigError, Diagnostic, Layer, Outcome, Scope, Severity, Sources};
pub use path::ConfigPath;
pub use schema::Config;
pub use tree::Change;

/// Name used for config directories, sockets and file names.
pub const APP_NAME: &str = "neontv";
/// File name of the main configuration file.
pub const CONFIG_FILE: &str = "neontv.toml";
