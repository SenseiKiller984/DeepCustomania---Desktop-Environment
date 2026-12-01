//! The NeonTV channel grid, as plain data and arithmetic.
//!
//! Everything the compositor needs to decide *what* to draw lives here and is
//! unit-tested without a display: tile geometry for any output size and
//! aspect ([`layout`]), which windows belong to which channel ([`channels`]),
//! keyboard/gamepad navigation and pointer hit testing ([`nav`]), focus-mode
//! zoom, paging and hover motion ([`state`]), and easing curves ([`anim`]).

pub mod anim;
pub mod channels;
pub mod geom;
pub mod layout;
pub mod nav;
pub mod state;

pub use channels::{Channel, ChannelMap, WindowId, WindowInfo};
pub use geom::{Point, Rect};
pub use layout::Layout;
pub use nav::{Dir, Target};
pub use state::{Action, Frame, GridState, Side, View};
