//! `neontvd`: the NeonTV core daemon.
//!
//! * hosts the live configuration engine and hot-reloads files via inotify,
//! * serves JSON-RPC 2.0 over a UNIX socket, fans out events and routes calls
//!   to component providers (compositor, shell, …),
//! * runs package jobs for the Homebrew Store.

pub mod board;
mod hub;
mod jobs;
pub mod logging;
pub mod profiles;
mod server;
mod watch;

pub use hub::{DAEMON_METHODS, DAEMON_TOPICS, resolve_socket};

use hub::{Hub, HubMsg, Overrides};
use neontv_config::{ConfigEngine, Sources};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

/// Start-up options.
#[derive(Clone, Debug)]
pub struct Options {
    pub sources: Sources,
    /// Socket path; beats `ipc.socket_path` and `$NEONTV_SOCKET`.
    pub socket: Option<PathBuf>,
    /// Force file watching on or off regardless of `engine.watch`.
    pub watch: Option<bool>,
    /// Install the global tracing subscriber.
    pub init_logging: bool,
    /// Install packs here instead of `$XDG_DATA_HOME/neontv` (tests).
    pub pack_root: Option<PathBuf>,
}

impl Options {
    pub fn discover() -> Self {
        Self { sources: Sources::discover(), socket: None, watch: None, init_logging: true, pack_root: None }
    }
}

/// Run until `shutdown` completes, `neontv.shutdown` is called, or (when
/// `signals` is true) SIGINT/SIGTERM arrives.
pub async fn run(opts: Options, shutdown: impl Future<Output = ()>, signals: bool) -> anyhow::Result<()> {
    let engine = ConfigEngine::load(opts.sources.clone());
    let log = if opts.init_logging { logging::init(&engine.config().general.log_level) } else { None };
    let (tx, mut rx) = mpsc::unbounded_channel();
    let overrides = Overrides { socket: opts.socket.clone(), watch: opts.watch, pack_root: opts.pack_root.clone() };
    let mut hub = Hub::new(tx.clone(), engine, overrides, log)
        .map_err(|e| anyhow::anyhow!("cannot listen on {}: {e}", resolve_socket(opts.socket.as_ref(), "").display()))?;

    if signals {
        let tx = tx.clone();
        tokio::spawn(async move {
            use tokio::signal::unix::{SignalKind, signal};
            let (Ok(mut term), Ok(mut int)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) else {
                return;
            };
            tokio::select! {
                _ = term.recv() => {}
                _ = int.recv() => {}
            }
            let _ = tx.send(HubMsg::Shutdown);
        });
    }

    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            msg = rx.recv() => match msg {
                Some(msg) => {
                    hub.handle(msg);
                    if hub.stopping {
                        break;
                    }
                }
                None => break,
            },
            () = &mut shutdown => break,
        }
    }
    hub.shutdown();
    // Let connection writers flush pending replies (e.g. to neontv.shutdown).
    drop(hub);
    tokio::time::sleep(Duration::from_millis(100)).await;
    Ok(())
}

/// A daemon running on its own thread (for tests and embedding).
#[derive(Debug)]
pub struct DaemonHandle {
    pub socket: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<anyhow::Result<()>>>,
}

impl DaemonHandle {
    /// Start a daemon and wait until its socket accepts connections.
    pub fn spawn(mut opts: Options) -> anyhow::Result<Self> {
        let configured = ConfigEngine::load(opts.sources.clone()).config().ipc.socket_path.clone();
        if opts.socket.is_none() && configured.trim().is_empty() {
            anyhow::bail!("DaemonHandle::spawn needs a socket path (Options::socket or ipc.socket_path)");
        }
        let socket = resolve_socket(opts.socket.as_ref(), &configured);
        opts.init_logging = false;
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let thread = std::thread::Builder::new().name("neontvd".into()).spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            rt.block_on(run(
                opts,
                async move {
                    let _ = stop_rx.await;
                },
                false,
            ))
        })?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::os::unix::net::UnixStream::connect(&socket).is_err() {
            if thread.is_finished() {
                return Err(thread
                    .join()
                    .map_err(|_| anyhow::anyhow!("daemon thread panicked"))?
                    .err()
                    .unwrap_or_else(|| anyhow::anyhow!("daemon exited")));
            }
            if Instant::now() > deadline {
                anyhow::bail!("daemon did not start listening on {}", socket.display());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(Self { socket, stop: Some(stop_tx), thread: Some(thread) })
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Stop the daemon and wait for it to exit.
    pub fn stop(mut self) -> anyhow::Result<()> {
        self.stop_inner()
    }

    fn stop_inner(&mut self) -> anyhow::Result<()> {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        match self.thread.take() {
            Some(t) => t.join().map_err(|_| anyhow::anyhow!("daemon thread panicked"))?,
            None => Ok(()),
        }
    }
}

impl Drop for DaemonHandle {
    fn drop(&mut self) {
        let _ = self.stop_inner();
    }
}
