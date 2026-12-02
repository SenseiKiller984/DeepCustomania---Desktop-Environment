//! NeonTV asset engine.
//!
//! * [`theme`]: theme packs (`theme.toml` or `theme.xml`) and the resolved palette.
//! * [`icons`]: icon packs with inheritance, aliases, overrides and
//!   freedesktop fallback.
//! * [`raster`]: SVG and PNG rasterisation, symbolic recolouring.
//! * [`text`]: text rendering (cosmic-text: shaping, fallback, ellipsis).
//! * [`draw`]: shapes for the shell (rounded frames, discs, arrows, graphs).
//! * [`engine::AssetEngine`]: the facade the compositor uses, with a
//!   size-bounded raster cache that is invalidated when the theme, the icon
//!   pack or the palette changes.
//! * [`pack`]: discovering and installing packs; [`builtin`]: the default
//!   theme and icon pack compiled into the binary.

pub mod avatar;
pub mod builtin;
pub mod clock;
#[cfg(feature = "render")]
pub mod draw;
#[cfg(feature = "render")]
pub mod engine;
pub mod icons;
pub mod pack;
#[cfg(feature = "render")]
pub mod raster;
pub mod sounds;
#[cfg(feature = "render")]
pub mod text;
pub mod theme;
mod xml;

#[cfg(feature = "render")]
pub use engine::{AssetEngine, NineSlice, Raster};
#[cfg(feature = "render")]
pub use resvg::tiny_skia;
pub use theme::{Palette, Theme};

#[derive(Debug, thiserror::Error)]
pub enum AssetError {
    #[error("{path}: {message}")]
    Load { path: String, message: String },
    #[error("pack {0:?} not found")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

impl AssetError {
    pub(crate) fn load(path: &std::path::Path, message: impl std::fmt::Display) -> Self {
        AssetError::Load { path: path.display().to_string(), message: message.to_string() }
    }
}

/// Fallback theme/icon pack name, always available (compiled in).
pub const DEFAULT_PACK: &str = "neon-default";
