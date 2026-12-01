//! Blocking client for the NeonTV IPC socket.
//!
//! ```no_run
//! use neontv_ipc::Client;
//! use serde_json::json;
//!
//! let mut c = Client::connect_default()?;
//! c.call("config.set", json!({"path": "grid.columns", "value": 5}))?;
//! c.subscribe(&["mode.changed"], &[])?;
//! let ev = c.next_event()?;
//! println!("{} {}", ev.topic, ev.data);
//! # Ok::<(), neontv_ipc::Error>(())
//! ```

use neontv_proto::{Event, Id, Incoming as Wire, Message, Request, Response, RpcError, encode, parse_incoming};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use neontv_proto as proto;

pub mod bridge;
pub use bridge::{Bridge, BridgeEvent};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot reach neontvd at {path}: {source}")]
    Connect { path: PathBuf, source: io::Error },
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Rpc(#[from] RpcError),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("connection closed by neontvd")]
    Closed,
}

pub type Result<T> = std::result::Result<T, Error>;

/// Socket path used when nothing else is specified:
/// `$NEONTV_SOCKET`, else `$XDG_RUNTIME_DIR/neontv/neontv.sock`,
/// else `/tmp/neontv-$UID/neontv.sock`.
pub fn default_socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("NEONTV_SOCKET").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    runtime_socket_path()
}

/// The runtime-directory socket path, ignoring `$NEONTV_SOCKET`.
pub fn runtime_socket_path() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("neontv").join("neontv.sock"),
        None => {
            // SAFETY: getuid(2) cannot fail and has no preconditions.
            let uid = unsafe { libc::getuid() };
            PathBuf::from(format!("/tmp/neontv-{uid}")).join("neontv.sock")
        }
    }
}

/// Something the daemon sent that was not a response to our call.
#[derive(Debug, Clone, PartialEq)]
pub enum Inbound {
    /// A subscribed event.
    Event(Event),
    /// A routed call for a namespace this client provides.
    Call(Request),
}

#[derive(Debug)]
pub struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next_id: i64,
    inbox: VecDeque<Inbound>,
    path: PathBuf,
}

impl Client {
    pub fn connect(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let stream = UnixStream::connect(&path).map_err(|source| Error::Connect { path: path.clone(), source })?;
        let writer = stream.try_clone()?;
        Ok(Self { reader: BufReader::new(stream), writer, next_id: 1, inbox: VecDeque::new(), path })
    }

    pub fn connect_default() -> Result<Self> {
        Self::connect(default_socket_path())
    }

    pub fn socket_path(&self) -> &Path {
        &self.path
    }

    /// Read timeout for blocking waits (`None` blocks forever).
    pub fn set_timeout(&self, timeout: Option<Duration>) -> Result<()> {
        self.writer.set_read_timeout(timeout)?;
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.writer.write_all(bytes)?;
        Ok(())
    }

    /// Send one raw line (a newline is appended if missing).
    pub fn send_raw(&mut self, line: &str) -> Result<()> {
        let mut bytes = line.as_bytes().to_vec();
        if !bytes.ends_with(b"\n") {
            bytes.push(b'\n');
        }
        self.write(&bytes)
    }

    /// Read one raw line from the socket.
    pub fn read_raw(&mut self) -> Result<String> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Err(Error::Closed);
        }
        Ok(line.trim_end_matches('\n').to_owned())
    }

    /// Read one line; queue events and routed calls, return a response if any.
    fn pump_once(&mut self) -> Result<Option<Response>> {
        let line = self.read_raw()?;
        let parsed = parse_incoming(line.as_bytes()).map_err(|e| Error::Protocol(e.message))?;
        let messages = match parsed {
            Wire::Single(m) => vec![m],
            Wire::Batch(ms) => ms,
        };
        let mut response = None;
        for m in messages {
            match m {
                Ok(Message::Response(r)) => response = Some(r),
                Ok(Message::Request(req)) => match Event::from_request(&req) {
                    Some(ev) => self.inbox.push_back(Inbound::Event(ev)),
                    None => self.inbox.push_back(Inbound::Call(req)),
                },
                Err((_, e)) => return Err(Error::Protocol(e.message)),
            }
        }
        Ok(response)
    }

    /// Read until a response arrives, queueing events and routed calls.
    fn read_response(&mut self) -> Result<Response> {
        loop {
            if let Some(r) = self.pump_once()? {
                return Ok(r);
            }
        }
    }

    /// Call a method and wait for its result.
    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        self.write(&encode(&Request::new(id, method, params)))?;
        loop {
            let resp = self.read_response()?;
            if resp.id == Some(Id::Num(id)) {
                return Ok(resp.into_result()?);
            }
            if resp.id.is_none() {
                // An error the server could not attribute to a request.
                if let Err(e) = resp.into_result() {
                    return Err(Error::Rpc(e));
                }
            }
        }
    }

    /// Send a notification (no response).
    pub fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.write(&encode(&Request::notification(method, params)))
    }

    /// Identify this client to the daemon.
    pub fn hello(&mut self, name: &str) -> Result<Value> {
        self.call("neontv.hello", json!({"client": name, "protocol": neontv_proto::PROTOCOL_VERSION}))
    }

    /// Subscribe to topics (globs) and, for `config.changed`, config paths.
    pub fn subscribe(&mut self, topics: &[&str], paths: &[&str]) -> Result<u64> {
        let v = self.call("events.subscribe", json!({"topics": topics, "paths": paths}))?;
        v.get("subscription").and_then(Value::as_u64).ok_or_else(|| Error::Protocol("missing subscription id".into()))
    }

    /// Next event or routed call, blocking.
    pub fn next_inbound(&mut self) -> Result<Inbound> {
        loop {
            if let Some(m) = self.inbox.pop_front() {
                return Ok(m);
            }
            self.pump_once()?;
        }
    }

    /// Next event, blocking. Routed calls received meanwhile stay queued.
    pub fn next_event(&mut self) -> Result<Event> {
        loop {
            if let Some(pos) = self.inbox.iter().position(|m| matches!(m, Inbound::Event(_)))
                && let Some(Inbound::Event(e)) = self.inbox.remove(pos)
            {
                return Ok(e);
            }
            self.pump_once()?;
        }
    }

    /// Answer a routed call.
    pub fn respond(&mut self, id: Id, result: std::result::Result<Value, RpcError>) -> Result<()> {
        let resp = match result {
            Ok(v) => Response::ok(Some(id), v),
            Err(e) => Response::err(Some(id), e),
        };
        self.write(&encode(&resp))
    }
}
