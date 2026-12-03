//! End-to-end: NeonClip with real Wayland clients (wlr-data-control, as
//! clipboard tools use). A client copies text and quits; another still
//! pastes it. Copies go into the history, which picks earlier ones again;
//! scripts set text; secrets are left alone; the primary selection persists
//! too; the overlay browses the history.

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, event_created_child};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

struct Kill(Child);

impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// A clipboard tool: offers text (as the copier) and watches the selection
/// (as the paster).
#[derive(Default)]
struct Tool {
    text: Vec<u8>,
    cancelled: Arc<AtomicBool>,
    selection: Option<ZwlrDataControlOfferV1>,
    primary: Option<ZwlrDataControlOfferV1>,
    offers: Arc<Mutex<Vec<(u32, String)>>>,
}

impl Dispatch<WlRegistry, GlobalListContents> for Tool {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlSeat, ()> for Tool {
    fn event(_: &mut Self, _: &WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<ZwlrDataControlManagerV1, ()> for Tool {
    fn event(
        _: &mut Self,
        _: &ZwlrDataControlManagerV1,
        _: <ZwlrDataControlManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ZwlrDataControlDeviceV1, ()> for Tool {
    fn event(
        state: &mut Self,
        _: &ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_device_v1::Event::Selection { id } => state.selection = id,
            zwlr_data_control_device_v1::Event::PrimarySelection { id } => state.primary = id,
            _ => {}
        }
    }

    event_created_child!(Tool, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
    ]);
}
impl Dispatch<ZwlrDataControlOfferV1, ()> for Tool {
    fn event(
        state: &mut Self,
        offer: &ZwlrDataControlOfferV1,
        event: zwlr_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event {
            state.offers.lock().unwrap().push((offer.id().protocol_id(), mime_type));
        }
    }
}
impl Dispatch<ZwlrDataControlSourceV1, ()> for Tool {
    fn event(
        state: &mut Self,
        _: &ZwlrDataControlSourceV1,
        event: zwlr_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_source_v1::Event::Send { fd, .. } => {
                let mut f = std::fs::File::from(fd);
                let _ = f.write_all(&state.text);
            }
            zwlr_data_control_source_v1::Event::Cancelled => state.cancelled.store(true, Ordering::Relaxed),
            _ => {}
        }
    }
}

struct Conn {
    conn: Connection,
    queue: EventQueue<Tool>,
    tool: Tool,
    device: ZwlrDataControlDeviceV1,
    manager: ZwlrDataControlManagerV1,
}

fn connect(runtime: &Path, wl_name: &str) -> Conn {
    let conn = Connection::from_socket(UnixStream::connect(runtime.join(wl_name)).unwrap()).unwrap();
    let (globals, mut queue) = registry_queue_init::<Tool>(&conn).unwrap();
    let qh = queue.handle();
    let seat: WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let manager: ZwlrDataControlManagerV1 = globals.bind(&qh, 2..=2, ()).unwrap();
    let device = manager.get_data_device(&seat, &qh, ());
    let mut tool = Tool::default();
    queue.roundtrip(&mut tool).unwrap();
    Conn { conn, queue, tool, device, manager }
}

/// Copy `text` offered as `mimes` (clipboard or primary).
fn copy(c: &mut Conn, text: &str, mimes: &[&str], primary: bool) {
    let qh = c.queue.handle();
    let src = c.manager.create_data_source(&qh, ());
    for m in mimes {
        src.offer((*m).to_owned());
    }
    c.tool.text = text.as_bytes().to_vec();
    if primary {
        c.device.set_primary_selection(Some(&src));
    } else {
        c.device.set_selection(Some(&src));
    }
    c.queue.roundtrip(&mut c.tool).unwrap();
}

/// Paste the current selection as text.
fn paste(c: &mut Conn, primary: bool) -> Option<String> {
    c.queue.roundtrip(&mut c.tool).unwrap();
    let offer = if primary { c.tool.primary.clone()? } else { c.tool.selection.clone()? };
    let mut fds = [0; 2];
    // SAFETY: pipe fills the array.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: fresh descriptors.
    let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    offer.receive("text/plain;charset=utf-8".into(), w.as_fd());
    drop(w);
    c.conn.flush().unwrap();
    // The compositor writes from a thread; keep dispatching meanwhile.
    let mut f = std::fs::File::from(r);
    let mut out = Vec::new();
    f.read_to_end(&mut out).unwrap();
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// Serve the copier's send requests from a thread until it quits.
fn serve(mut c: Conn) -> (Arc<AtomicBool>, std::thread::JoinHandle<()>) {
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    let h = std::thread::spawn(move || {
        while !s.load(Ordering::Relaxed) {
            let _ = c.conn.flush();
            if let Some(guard) = c.queue.prepare_read() {
                use std::os::fd::AsRawFd;
                let mut pfd = libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
                // SAFETY: one valid pollfd.
                if unsafe { libc::poll(&mut pfd, 1, 50) } > 0 {
                    let _ = guard.read();
                }
            }
            let _ = c.queue.dispatch_pending(&mut c.tool);
        }
    });
    (stop, h)
}

#[test]
fn clipboard_outlives_applications() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    let file = dir.path().join("neontv.toml");
    std::fs::write(&file, "[session]\nautostart = []\n").unwrap();
    let sock = runtime.join("neontv.sock");
    let daemon = DaemonHandle::spawn(Options {
        sources: Sources::isolated(file),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("packs")),
    })
    .unwrap();
    let wl_name = format!("neontv-clip-{}", std::process::id());
    let _comp = Kill(
        Command::new(env!("CARGO_BIN_EXE_neontv-compositor"))
            .args(["--backend", "headless", "--size", "1280x720", "--socket-name", &wl_name, "--ipc-socket"])
            .arg(&sock)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("NEONTV_LOG", "warn")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut c = Client::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(10))).unwrap();
    wait_until("compositor", || c.call("clipboard.list", Value::Null).ok());
    let history = |c: &mut Client| -> Vec<String> {
        c.call("clipboard.list", Value::Null).unwrap()["history"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["preview"].as_str().unwrap().to_owned())
            .collect()
    };

    // An application copies text, NeonTV takes the clipboard over (the
    // application's source is cancelled), and the application quits.
    let mut paster = connect(&runtime, &wl_name);
    let mut copier = connect(&runtime, &wl_name);
    copy(&mut copier, "hello neon", &["text/plain;charset=utf-8", "text/plain"], false);
    let cancelled = copier.tool.cancelled.clone();
    let (stop, h) = serve(copier);
    wait_until("copied", || (history(&mut c) == ["hello neon"]).then_some(()));
    wait_until("taken over", || cancelled.load(Ordering::Relaxed).then_some(()));
    stop.store(true, Ordering::Relaxed);
    h.join().unwrap();
    // Gone; still pasteable.
    assert_eq!(paste(&mut paster, false).as_deref(), Some("hello neon"));
    let l = c.call("clipboard.list", Value::Null).unwrap();
    assert_eq!(l["history"][0]["kind"], "text");
    assert_eq!(l["history"][0]["mimes"], json!(["text/plain;charset=utf-8", "text/plain"]));

    // A script sets text; picking the earlier copy brings it back.
    c.call("clipboard.set", json!({"text": "second"})).unwrap();
    assert_eq!(paste(&mut paster, false).as_deref(), Some("second"));
    assert_eq!(history(&mut c), ["second", "hello neon"]);
    let first = c.call("clipboard.list", Value::Null).unwrap()["history"][1]["id"].clone();
    c.call("clipboard.use", json!({"id": first})).unwrap();
    assert_eq!(paste(&mut paster, false).as_deref(), Some("hello neon"));
    assert_eq!(history(&mut c), ["hello neon", "second"]);
    assert_eq!(c.call("clipboard.text", Value::Null).unwrap()["text"], "hello neon");

    // A password manager's secret is neither kept nor taken over.
    let mut vault = connect(&runtime, &wl_name);
    copy(&mut vault, "hunter2", &["text/plain;charset=utf-8", "x-kde-passwordManagerHint"], false);
    let vault_cancelled = vault.tool.cancelled.clone();
    let (stop, h) = serve(vault);
    std::thread::sleep(Duration::from_millis(400));
    assert!(!vault_cancelled.load(Ordering::Relaxed), "the vault keeps its secret");
    assert_eq!(paste(&mut paster, false).as_deref(), Some("hunter2"));
    stop.store(true, Ordering::Relaxed);
    h.join().unwrap();
    assert_eq!(history(&mut c), ["hello neon", "second"]);

    // The primary selection persists too (not in the history).
    let mut selector = connect(&runtime, &wl_name);
    copy(&mut selector, "selected words", &["text/plain;charset=utf-8"], true);
    let (stop, h) = serve(selector);
    wait_until("primary kept", || {
        (c.call("clipboard.list", Value::Null).ok()?["primary"] == "selected words").then_some(())
    });
    stop.store(true, Ordering::Relaxed);
    h.join().unwrap();
    assert_eq!(paste(&mut paster, true).as_deref(), Some("selected words"));
    assert_eq!(history(&mut c).len(), 2);

    // The overlay: Down then Enter picks the second copy.
    c.call("clipboard.show", Value::Null).unwrap();
    assert_eq!(c.call("clipboard.list", Value::Null).unwrap()["overlay"], 0);
    c.call("compositor.key", json!({"codes": [108]})).unwrap(); // Down
    c.call("compositor.key", json!({"codes": [28]})).unwrap(); // Enter
    assert!(c.call("clipboard.list", Value::Null).unwrap()["overlay"].is_null());
    assert_eq!(paste(&mut paster, false).as_deref(), Some("second"));
    // Pin, delete, clear (pinned copies stay).
    let l = c.call("clipboard.list", Value::Null).unwrap();
    let (a, b) = (l["history"][0]["id"].clone(), l["history"][1]["id"].clone());
    c.call("clipboard.pin", json!({"id": a})).unwrap();
    c.call("clipboard.delete", json!({"id": b})).unwrap();
    c.call("clipboard.set", json!({"text": "third"})).unwrap();
    let l = c.call("clipboard.clear", Value::Null).unwrap();
    assert_eq!(l["history"].as_array().unwrap().len(), 1);
    assert_eq!(l["history"][0]["pinned"], true);
    assert!(c.call("clipboard.use", json!({"id": 999})).is_err());
    drop(daemon);
}
