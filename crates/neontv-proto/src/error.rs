use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

/// Numeric error codes. The `-327xx`/`-326xx` range is defined by JSON-RPC 2.0,
/// the `-320xx` range is NeonTV-specific.
pub mod code {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;

    /// The resulting configuration failed to deserialize or validate.
    pub const CONFIG_INVALID: i64 = -32000;
    /// A config path does not exist in the schema.
    pub const UNKNOWN_PATH: i64 = -32001;
    /// The requested mode profile does not exist.
    pub const UNKNOWN_MODE: i64 = -32002;
    /// No provider is registered for the method's namespace.
    pub const PROVIDER_UNAVAILABLE: i64 = -32003;
    /// The provider did not answer within `ipc.provider_timeout_ms`.
    pub const PROVIDER_TIMEOUT: i64 = -32004;
    /// The namespace or topic is reserved for the daemon.
    pub const FORBIDDEN: i64 = -32005;
    /// A filesystem or process error occurred.
    pub const IO_ERROR: i64 = -32006;
    /// The server refuses the request because a limit was hit.
    pub const LIMIT_EXCEEDED: i64 = -32007;
    /// A referenced object (job, subscription, package) does not exist.
    pub const NOT_FOUND: i64 = -32008;

    /// A package backend reported an error.
    pub const PKG_ERROR: i64 = -32010;
    /// The package backend is disabled or its tools are not installed.
    pub const PKG_BACKEND_UNAVAILABLE: i64 = -32011;
    /// AUR installs need `"reviewed": true` (see `store.aur.require_review`).
    pub const PKG_REVIEW_REQUIRED: i64 = -32012;
}

/// A JSON-RPC 2.0 error object.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), data: None }
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub fn parse_error(detail: impl fmt::Display) -> Self {
        Self::new(code::PARSE_ERROR, format!("parse error: {detail}"))
    }

    pub fn invalid_request(detail: impl fmt::Display) -> Self {
        Self::new(code::INVALID_REQUEST, format!("invalid request: {detail}"))
    }

    pub fn method_not_found(method: &str) -> Self {
        Self::new(code::METHOD_NOT_FOUND, format!("method not found: {method}"))
    }

    pub fn invalid_params(detail: impl fmt::Display) -> Self {
        Self::new(code::INVALID_PARAMS, format!("invalid params: {detail}"))
    }

    pub fn internal(detail: impl fmt::Display) -> Self {
        Self::new(code::INTERNAL_ERROR, format!("internal error: {detail}"))
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (code {})", self.message, self.code)
    }
}

impl std::error::Error for RpcError {}
