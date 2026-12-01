//! The UNIX socket listener and per-connection reader/writer tasks.

use crate::hub::{ConnId, HubMsg, Outbox};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

/// Limits shared with connection tasks; updated live from config.
#[derive(Debug)]
pub struct Limits {
    pub max_line: AtomicUsize,
}

/// Bind the socket: create the directory (0700), refuse if another daemon
/// answers on it, otherwise replace a stale file. The socket is made 0600.
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    if let Some(dir) = path.parent()
        && !dir.exists()
    {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    if path.exists() {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("another neontvd is listening on {}", path.display()),
            ));
        }
        std::fs::remove_file(path)?;
    }
    let std_listener = std::os::unix::net::UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    std_listener.set_nonblocking(true)?;
    UnixListener::from_std(std_listener)
}

pub fn spawn_accept(
    listener: UnixListener,
    hub: mpsc::UnboundedSender<HubMsg>,
    ids: Arc<AtomicU64>,
    limits: Arc<Limits>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let conn = ids.fetch_add(1, Ordering::Relaxed);
                    spawn_connection(stream, conn, hub.clone(), limits.clone());
                }
                Err(e) => {
                    tracing::warn!("accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    })
}

fn spawn_connection(stream: UnixStream, conn: ConnId, hub: mpsc::UnboundedSender<HubMsg>, limits: Arc<Limits>) {
    let cred = stream.peer_cred().ok();
    let (mut rd, mut wr) = stream.into_split();
    let (otx, mut orx) = mpsc::unbounded_channel::<Arc<[u8]>>();
    let queued = Arc::new(AtomicUsize::new(0));
    let (kill_tx, mut kill_rx) = oneshot::channel::<()>();
    let outbox = Outbox::new(otx, queued.clone(), kill_tx);
    let uid = cred.map_or(u32::MAX, |c| c.uid());
    let pid = cred.and_then(|c| c.pid());
    if hub.send(HubMsg::Connected { conn, outbox, uid, pid }).is_err() {
        return;
    }

    tokio::spawn(async move {
        while let Some(bytes) = orx.recv().await {
            let res = wr.write_all(&bytes).await;
            queued.fetch_sub(1, Ordering::Relaxed);
            if res.is_err() {
                break;
            }
        }
        let _ = wr.shutdown().await;
    });

    tokio::spawn(async move {
        let mut buf: Vec<u8> = Vec::with_capacity(4096);
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            let n = tokio::select! {
                r = rd.read(&mut chunk) => match r {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                },
                _ = &mut kill_rx => break,
            };
            buf.extend_from_slice(&chunk[..n]);
            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                let line = &line[..line.len() - 1];
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                if hub.send(HubMsg::Line { conn, line: line.to_vec() }).is_err() {
                    return;
                }
            }
            if buf.len() > limits.max_line.load(Ordering::Relaxed) {
                let _ = hub.send(HubMsg::TooLong { conn });
                break;
            }
        }
        let _ = hub.send(HubMsg::Disconnected { conn });
    });
}
