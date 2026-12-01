//! Wire protocol shared by every NeonTV process.
//!
//! Transport: a UNIX stream socket carrying newline-delimited JSON (one
//! JSON-RPC 2.0 message or batch per line). See `DOCS.md` § IPC for the full
//! specification.

pub mod error;
pub mod glob;
pub mod message;
pub mod names;

pub use error::{RpcError, code};
pub use message::{Event, Id, Incoming, Message, Request, Response, encode, parse_incoming};

/// Version of the NeonTV IPC protocol. Bumped on incompatible changes.
pub const PROTOCOL_VERSION: u32 = 1;
