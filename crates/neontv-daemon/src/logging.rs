//! Logging with a live-reloadable filter (`general.log_level`).

use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Registry, fmt, reload};

pub type LogHandle = reload::Handle<EnvFilter, Registry>;

/// Install the global subscriber. `NEONTV_LOG` (or `RUST_LOG`) beats the
/// configured level at start-up. Returns `None` if a subscriber already exists.
pub fn init(level: &str) -> Option<LogHandle> {
    let directive =
        std::env::var("NEONTV_LOG").or_else(|_| std::env::var("RUST_LOG")).unwrap_or_else(|_| level.to_owned());
    let filter = EnvFilter::try_new(&directive).unwrap_or_else(|_| EnvFilter::new("info"));
    let (layer, handle) = reload::Layer::new(filter);
    tracing_subscriber::registry()
        .with(layer)
        .with(
            fmt::layer()
                .with_writer(std::io::stderr)
                .with_target(true)
                .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr())),
        )
        .try_init()
        .ok()
        .map(|()| handle)
}

pub fn set_level(handle: &LogHandle, level: &str) -> Result<(), String> {
    let filter = EnvFilter::try_new(level).map_err(|e| e.to_string())?;
    handle.reload(filter).map_err(|e| e.to_string())
}
