//! A background connection for components with their own event loop
//! (compositor, shell, channel apps).
//!
//! A reader thread connects (and reconnects) to `neontvd` and hands every
//! message to a callback, typically a channel into the component's event
//! loop. Writes go straight to the socket from the caller's thread with a
//! short timeout, so a stalled daemon can never freeze the caller.

use neontv_proto::{Event, Id, Incoming as Wire, Message, Request, Response, RpcError, encode, parse_incoming};
use serde_json::Value;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Something that happened on the connection.
#[derive(Debug, Clone, PartialEq)]
pub enum BridgeEvent {
    /// (Re)connected: re-send hello, subscriptions and provider registrations.
    Connected,
    /// Lost the connection; the bridge keeps retrying.
    Disconnected(String),
    Event(Event),
    /// A routed call for a namespace this component provides.
    Call(Request),
    /// The response to one of our calls.
    Response(Response),
}

#[derive(Debug)]
struct Shared {
    writer: Mutex<Option<UnixStream>>,
    connected: AtomicBool,
    stop: AtomicBool,
    next_id: AtomicI64,
}

/// Cloneable handle to the background connection.
#[derive(Debug, Clone)]
pub struct Bridge {
    shared: Arc<Shared>,
    path: PathBuf,
}

const WRITE_TIMEOUT: Duration = Duration::from_millis(250);

impl Bridge {
    /// Start connecting to `path`, retrying every `retry` while the daemon is
    /// unreachable. `on_event` runs on the bridge's reader thread.
    pub fn spawn(path: PathBuf, retry: Duration, on_event: impl Fn(BridgeEvent) + Send + 'static) -> Self {
        let shared = Arc::new(Shared {
            writer: Mutex::new(None),
            connected: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            next_id: AtomicI64::new(1),
        });
        let thread_shared = shared.clone();
        let thread_path = path.clone();
        std::thread::Builder::new()
            .name("neontv-ipc".into())
            .spawn(move || run(thread_path, retry, thread_shared, on_event))
            .expect("spawn IPC thread");
        Self { shared, path }
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    pub fn is_connected(&self) -> bool {
        self.shared.connected.load(Ordering::Relaxed)
    }

    /// Stop reconnecting and close the connection.
    pub fn shutdown(&self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(s) = self.shared.writer.lock().expect("not poisoned").take() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }

    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let mut guard = self.shared.writer.lock().expect("not poisoned");
        match guard.as_mut() {
            Some(s) => s.write_all(bytes),
            None => Err(io::Error::new(io::ErrorKind::NotConnected, "neontvd is not connected")),
        }
    }

    /// Send a request; its response arrives later as [`BridgeEvent::Response`].
    pub fn call(&self, method: &str, params: Value) -> io::Result<Id> {
        let id = Id::Num(self.shared.next_id.fetch_add(1, Ordering::Relaxed));
        self.write(&encode(&Request::new(id.clone(), method, params)))?;
        Ok(id)
    }

    pub fn notify(&self, method: &str, params: Value) -> io::Result<()> {
        self.write(&encode(&Request::notification(method, params)))
    }

    /// Answer a routed call.
    pub fn respond(&self, id: Id, result: Result<Value, RpcError>) -> io::Result<()> {
        let resp = match result {
            Ok(v) => Response::ok(Some(id), v),
            Err(e) => Response::err(Some(id), e),
        };
        self.write(&encode(&resp))
    }
}

fn run(path: PathBuf, retry: Duration, shared: Arc<Shared>, on_event: impl Fn(BridgeEvent)) {
    let mut warned = false;
    while !shared.stop.load(Ordering::Relaxed) {
        let stream = match UnixStream::connect(&path) {
            Ok(s) => s,
            Err(e) => {
                if !warned {
                    on_event(BridgeEvent::Disconnected(format!("{}: {e}", path.display())));
                    warned = true;
                }
                std::thread::sleep(retry);
                continue;
            }
        };
        warned = false;
        let reader = match stream.try_clone() {
            Ok(r) => r,
            Err(_) => continue,
        };
        let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
        *shared.writer.lock().expect("not poisoned") = Some(stream);
        shared.connected.store(true, Ordering::Relaxed);
        on_event(BridgeEvent::Connected);

        let mut lines = BufReader::new(reader);
        let mut line = String::new();
        let reason = loop {
            line.clear();
            match lines.read_line(&mut line) {
                Ok(0) => break "connection closed".to_owned(),
                Ok(_) => {}
                Err(e) => break e.to_string(),
            }
            let Ok(parsed) = parse_incoming(line.trim_end().as_bytes()) else { continue };
            let messages = match parsed {
                Wire::Single(m) => vec![m],
                Wire::Batch(ms) => ms,
            };
            for m in messages.into_iter().flatten() {
                on_event(match m {
                    Message::Response(r) => BridgeEvent::Response(r),
                    Message::Request(req) => match Event::from_request(&req) {
                        Some(ev) => BridgeEvent::Event(ev),
                        None => BridgeEvent::Call(req),
                    },
                });
            }
        };
        shared.connected.store(false, Ordering::Relaxed);
        *shared.writer.lock().expect("not poisoned") = None;
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        on_event(BridgeEvent::Disconnected(reason));
        std::thread::sleep(retry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    #[test]
    fn connects_late_and_reconnects() {
        let dir = std::env::temp_dir().join(format!("neontv-bridge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("b.sock");
        let _ = std::fs::remove_file(&sock);
        let (tx, rx) = mpsc::channel();
        let bridge = Bridge::spawn(sock.clone(), Duration::from_millis(20), move |e| {
            let _ = tx.send(e);
        });
        assert!(matches!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), BridgeEvent::Disconnected(_)));
        assert!(bridge.call("x.y", Value::Null).is_err(), "not connected yet");

        // The "daemon" appears later.
        let listener = UnixListener::bind(&sock).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), BridgeEvent::Connected);
        let id = bridge.call("neontv.ping", Value::Null).unwrap();
        let mut req = String::new();
        BufReader::new(server.try_clone().unwrap()).read_line(&mut req).unwrap();
        assert!(req.contains("neontv.ping"));
        server.write_all(&encode(&Response::ok(Some(id.clone()), Value::from("pong")))).unwrap();
        server.write_all(&encode(&Request::new(7, "grid.page", serde_json::json!({"delta": 1})))).unwrap();
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            BridgeEvent::Response(r) => assert_eq!((r.id, r.result), (Some(id), Value::from("pong"))),
            other => panic!("{other:?}"),
        }
        assert!(
            matches!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), BridgeEvent::Call(r) if r.method == "grid.page")
        );

        // Drop the connection: the bridge reports it and reconnects.
        drop(server);
        assert!(matches!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), BridgeEvent::Disconnected(_)));
        let (_server2, _) = listener.accept().unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), BridgeEvent::Connected);
        bridge.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
