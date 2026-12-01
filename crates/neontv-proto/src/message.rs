use crate::error::RpcError;
use crate::names::EVENT_METHOD;
use serde::de::{self, Deserializer};
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

/// A JSON-RPC request id: a number or a string.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Id {
    Num(i64),
    Str(String),
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Id::Num(n) => write!(f, "{n}"),
            Id::Str(s) => write!(f, "{s:?}"),
        }
    }
}

impl From<i64> for Id {
    fn from(n: i64) -> Self {
        Id::Num(n)
    }
}

impl From<String> for Id {
    fn from(s: String) -> Self {
        Id::Str(s)
    }
}

/// The literal `"2.0"` version marker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct V2;

impl Serialize for V2 {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str("2.0")
    }
}

impl<'de> Deserialize<'de> for V2 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        if s == "2.0" { Ok(V2) } else { Err(de::Error::custom(format!("unsupported jsonrpc version {s:?}"))) }
    }
}

/// A request (with `id`) or notification (without `id`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub jsonrpc: V2,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Id>,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Request {
    pub fn new(id: impl Into<Id>, method: impl Into<String>, params: Value) -> Self {
        Self { jsonrpc: V2, id: Some(id.into()), method: method.into(), params: non_null(params) }
    }

    pub fn notification(method: impl Into<String>, params: Value) -> Self {
        Self { jsonrpc: V2, id: None, method: method.into(), params: non_null(params) }
    }

    pub fn is_notification(&self) -> bool {
        self.id.is_none()
    }

    /// Params as a JSON value (`null` when absent).
    pub fn params(&self) -> &Value {
        self.params.as_ref().unwrap_or(&Value::Null)
    }
}

fn non_null(v: Value) -> Option<Value> {
    if v.is_null() { None } else { Some(v) }
}

/// A response to a request. Exactly one of `result`/`error` is serialized.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Response {
    pub jsonrpc: V2,
    #[serde(default)]
    pub id: Option<Id>,
    #[serde(default)]
    pub result: Value,
    #[serde(default)]
    pub error: Option<RpcError>,
}

impl Response {
    pub fn ok(id: Option<Id>, result: Value) -> Self {
        Self { jsonrpc: V2, id, result, error: None }
    }

    pub fn err(id: Option<Id>, error: RpcError) -> Self {
        Self { jsonrpc: V2, id, result: Value::Null, error: Some(error) }
    }

    pub fn into_result(self) -> Result<Value, RpcError> {
        match self.error {
            Some(e) => Err(e),
            None => Ok(self.result),
        }
    }
}

impl Serialize for Response {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(3))?;
        m.serialize_entry("jsonrpc", &V2)?;
        m.serialize_entry("id", &self.id)?;
        match &self.error {
            Some(e) => m.serialize_entry("error", e)?,
            None => m.serialize_entry("result", &self.result)?,
        }
        m.end()
    }
}

/// Any single JSON-RPC message.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Request(Request),
    Response(Response),
}

impl Serialize for Message {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Message::Request(r) => r.serialize(s),
            Message::Response(r) => r.serialize(s),
        }
    }
}

impl Message {
    /// Classify and decode a JSON value. On failure returns an `INVALID_REQUEST`
    /// error carrying the id when one could be recovered.
    #[allow(clippy::result_large_err)]
    pub fn from_value(v: Value) -> Result<Message, (Option<Id>, RpcError)> {
        let Value::Object(obj) = &v else {
            return Err((None, RpcError::invalid_request("message must be a JSON object")));
        };
        let id = obj.get("id").and_then(|id| serde_json::from_value::<Id>(id.clone()).ok());
        if obj.contains_key("method") {
            serde_json::from_value::<Request>(v).map(Message::Request).map_err(|e| (id, RpcError::invalid_request(e)))
        } else if obj.contains_key("result") || obj.contains_key("error") {
            serde_json::from_value::<Response>(v).map(Message::Response).map_err(|e| (id, RpcError::invalid_request(e)))
        } else {
            Err((id, RpcError::invalid_request("expected \"method\", \"result\" or \"error\"")))
        }
    }
}

/// One decoded line: a single message or a batch.
#[derive(Debug)]
pub enum Incoming {
    Single(Result<Message, (Option<Id>, RpcError)>),
    Batch(Vec<Result<Message, (Option<Id>, RpcError)>>),
}

/// Decode one line of the wire format. Returns `Err` only when the line is not
/// valid JSON (or is an empty batch); per-message structural errors are
/// reported inside [`Incoming`].
pub fn parse_incoming(line: &[u8]) -> Result<Incoming, RpcError> {
    let v: Value = serde_json::from_slice(line).map_err(RpcError::parse_error)?;
    match v {
        Value::Array(items) => {
            if items.is_empty() {
                return Err(RpcError::invalid_request("empty batch"));
            }
            Ok(Incoming::Batch(items.into_iter().map(Message::from_value).collect()))
        }
        other => Ok(Incoming::Single(Message::from_value(other))),
    }
}

/// Encode a message as one wire line (JSON followed by `\n`).
pub fn encode<T: Serialize + ?Sized>(msg: &T) -> Vec<u8> {
    let mut out = serde_json::to_vec(msg).expect("JSON-RPC messages always serialize");
    out.push(b'\n');
    out
}

/// Payload of a server → client `event` notification.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Subscription id that matched this event.
    pub sub: u64,
    /// Daemon-wide monotonically increasing sequence number.
    pub seq: u64,
    /// Topic, e.g. `config.changed`.
    pub topic: String,
    /// Milliseconds since the UNIX epoch when the event was emitted.
    pub time_ms: u64,
    /// Topic-specific payload.
    #[serde(default)]
    pub data: Value,
}

impl Event {
    /// Wrap the event in its notification envelope.
    pub fn into_request(self) -> Request {
        Request::notification(EVENT_METHOD, serde_json::to_value(self).expect("event serializes"))
    }

    /// Extract an event from a notification, if it is one.
    pub fn from_request(req: &Request) -> Option<Event> {
        if req.method != EVENT_METHOD || req.id.is_some() {
            return None;
        }
        serde_json::from_value(req.params().clone()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_roundtrip() {
        let r = Request::new(7, "config.get", json!({"path": "grid.columns"}));
        let line = encode(&r);
        assert_eq!(*line.last().unwrap(), b'\n');
        match parse_incoming(&line).unwrap() {
            Incoming::Single(Ok(Message::Request(back))) => assert_eq!(back, r),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn null_result_is_serialized() {
        let r = Response::ok(Some(Id::Num(1)), Value::Null);
        let v: Value = serde_json::from_slice(&encode(&r)).unwrap();
        assert_eq!(v, json!({"jsonrpc": "2.0", "id": 1, "result": null}));
        match parse_incoming(&encode(&r)).unwrap() {
            Incoming::Single(Ok(Message::Response(back))) => {
                assert_eq!(back.into_result().unwrap(), Value::Null)
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn error_response() {
        let r = Response::err(Some(Id::Str("a".into())), RpcError::method_not_found("x.y"));
        let v: Value = serde_json::from_slice(&encode(&r)).unwrap();
        assert!(v.get("result").is_none());
        assert_eq!(v["error"]["code"], -32601);
    }

    #[test]
    fn notifications_and_batches() {
        let line = br#"[{"jsonrpc":"2.0","method":"a"},{"jsonrpc":"2.0","id":2,"method":"b"},{"x":1}]"#;
        let Incoming::Batch(items) = parse_incoming(line).unwrap() else { panic!() };
        assert_eq!(items.len(), 3);
        assert!(matches!(&items[0], Ok(Message::Request(r)) if r.is_notification()));
        assert!(matches!(&items[1], Ok(Message::Request(r)) if r.id == Some(Id::Num(2))));
        assert!(items[2].is_err());
    }

    #[test]
    fn parse_errors() {
        assert_eq!(parse_incoming(b"{nope").unwrap_err().code, crate::code::PARSE_ERROR);
        assert_eq!(parse_incoming(b"[]").unwrap_err().code, crate::code::INVALID_REQUEST);
        let Incoming::Single(Err((id, e))) = parse_incoming(br#"{"jsonrpc":"1.0","id":5,"method":"m"}"#).unwrap()
        else {
            panic!()
        };
        assert_eq!(id, Some(Id::Num(5)));
        assert_eq!(e.code, crate::code::INVALID_REQUEST);
    }

    #[test]
    fn event_envelope() {
        let ev = Event { sub: 1, seq: 2, topic: "mode.changed".into(), time_ms: 3, data: json!({}) };
        let req = ev.clone().into_request();
        assert!(req.is_notification());
        assert_eq!(Event::from_request(&req), Some(ev));
    }
}
