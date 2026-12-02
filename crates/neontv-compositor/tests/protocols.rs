//! End-to-end: a Wayland client speaking the capture, lock and idle
//! protocols to the headless compositor (wlr-screencopy, ext-session-lock,
//! ext-idle-notify).

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_output::WlOutput, wl_registry::WlRegistry, wl_seat::WlSeat,
    wl_shm, wl_shm::WlShm, wl_shm_pool::WlShmPool, wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{self, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::{self, ExtSessionLockV1},
};
use wayland_protocols_wlr::gamma_control::v1::client::{
    zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1,
    zwlr_gamma_control_v1::{self, ZwlrGammaControlV1},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

struct Kill(Child);

impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// RGB at (x, y) of a PNG.
fn png_pixel(path: &Path, x: u32, y: u32) -> [u8; 3] {
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    let o = (y * info.width + x) as usize * 4;
    [buf[o], buf[o + 1], buf[o + 2]]
}

#[derive(Default)]
struct St {
    /// format, width, height, stride
    buffer: Option<(u32, u32, u32, u32)>,
    buffer_done: bool,
    ready: bool,
    failed: bool,
    locked: bool,
    /// Lock objects (by their number) that got `finished`.
    finished: Vec<u8>,
    configure: Option<(u32, u32, u32)>,
    idled: u32,
    resumed: u32,
    /// Gamma ramp sizes and failures, by control number.
    gamma_size: HashMap<u8, u32>,
    gamma_failed: Vec<u8>,
}

impl Dispatch<WlRegistry, GlobalListContents> for St {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(St: ignore WlShm);
delegate_noop!(St: ignore WlShmPool);
delegate_noop!(St: ignore WlBuffer);
delegate_noop!(St: ignore WlOutput);
delegate_noop!(St: ignore WlSeat);
delegate_noop!(St: WlCompositor);
delegate_noop!(St: ignore WlSurface);
delegate_noop!(St: ZwlrScreencopyManagerV1);
delegate_noop!(St: ExtSessionLockManagerV1);
delegate_noop!(St: ExtIdleNotifierV1);
delegate_noop!(St: ZwlrGammaControlManagerV1);

impl Dispatch<ZwlrGammaControlV1, u8> for St {
    fn event(
        st: &mut Self,
        _: &ZwlrGammaControlV1,
        event: zwlr_gamma_control_v1::Event,
        n: &u8,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_gamma_control_v1::Event::GammaSize { size } => {
                st.gamma_size.insert(*n, size);
            }
            zwlr_gamma_control_v1::Event::Failed => st.gamma_failed.push(*n),
            _ => {}
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for St {
    fn event(
        st: &mut Self,
        _: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer { format, width, height, stride } => {
                st.buffer = Some((u32::from(format.into_result().unwrap()), width, height, stride));
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => st.buffer_done = true,
            zwlr_screencopy_frame_v1::Event::Ready { .. } => st.ready = true,
            zwlr_screencopy_frame_v1::Event::Failed => st.failed = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockV1, u8> for St {
    fn event(
        st: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        n: &u8,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_session_lock_v1::Event::Locked => st.locked = true,
            ext_session_lock_v1::Event::Finished => st.finished.push(*n),
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, ()> for St {
    fn event(
        st: &mut Self,
        _: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure { serial, width, height } = event {
            st.configure = Some((serial, width, height));
        }
    }
}

impl Dispatch<ExtIdleNotificationV1, ()> for St {
    fn event(
        st: &mut Self,
        _: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_idle_notification_v1::Event::Idled => st.idled += 1,
            ext_idle_notification_v1::Event::Resumed => st.resumed += 1,
            _ => {}
        }
    }
}

/// Dispatch until `done` holds.
fn pump(q: &mut EventQueue<St>, st: &mut St, what: &str, done: impl Fn(&St) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done(st) {
        q.roundtrip(st).unwrap();
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A shm buffer backed by a file, so its contents can be read back.
fn shm_buffer(
    dir: &Path,
    name: &str,
    shm: &WlShm,
    qh: &QueueHandle<St>,
    (w, h, stride): (u32, u32, u32),
    fill: [u8; 4],
) -> (std::fs::File, WlBuffer) {
    let mut file =
        std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(dir.join(name)).unwrap();
    let len = (stride * h) as usize;
    file.write_all(&fill.repeat(len / 4)).unwrap();
    let pool = shm.create_pool(file.as_fd(), len as i32, qh, ());
    let buffer = pool.create_buffer(0, w as i32, h as i32, stride as i32, wl_shm::Format::Xrgb8888, qh, ());
    pool.destroy();
    (file, buffer)
}

#[test]
fn capture_lock_and_idle() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    let file = dir.path().join("neontv.toml");
    std::fs::write(&file, "").unwrap();
    let sock = runtime.join("neontv.sock");
    let daemon = DaemonHandle::spawn(Options {
        sources: Sources::isolated(file),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("packs")),
    })
    .unwrap();
    let wl_name = format!("neontv-proto-{}", std::process::id());
    let _comp = Kill(
        Command::new(env!("CARGO_BIN_EXE_neontv-compositor"))
            .args(["--backend", "headless", "--size", "640x360", "--socket-name", &wl_name, "--ipc-socket"])
            .arg(&sock)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("NEONTV_LOG", "warn")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut c = Client::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(10))).unwrap();
    wait_until("compositor provider", || c.call("grid.state", Value::Null).ok());

    let conn = Connection::from_socket(UnixStream::connect(runtime.join(&wl_name)).unwrap()).unwrap();
    let (globals, mut q) = registry_queue_init::<St>(&conn).unwrap();
    let qh = q.handle();
    let mut st = St::default();
    let compositor: WlCompositor = globals.bind(&qh, 4..=6, ()).unwrap();
    let shm: WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let output: WlOutput = globals.bind(&qh, 1..=4, ()).unwrap();
    let seat: WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let copier: ZwlrScreencopyManagerV1 = globals.bind(&qh, 1..=3, ()).unwrap();
    let locker: ExtSessionLockManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();
    let notifier: ExtIdleNotifierV1 = globals.bind(&qh, 1..=1, ()).unwrap();
    let gammas: ZwlrGammaControlManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();

    // ── gamma control: one client per screen; ramps are recorded headless.
    let g1 = gammas.get_gamma_control(&output, &qh, 1);
    pump(&mut q, &mut st, "gamma size", |s| s.gamma_size.contains_key(&1) || !s.gamma_failed.is_empty());
    assert_eq!(st.gamma_size.get(&1), Some(&256));
    let g2 = gammas.get_gamma_control(&output, &qh, 2);
    pump(&mut q, &mut st, "second control refused", |s| s.gamma_failed.contains(&2));
    g2.destroy();
    let ramp_file = dir.path().join("ramps");
    let ramps: Vec<u8> = (0..3u16).flat_map(|_| (0..256u16).flat_map(|i| (i * 200).to_ne_bytes())).collect();
    std::fs::write(&ramp_file, &ramps).unwrap();
    g1.set_gamma(std::fs::File::open(&ramp_file).unwrap().as_fd());
    q.roundtrip(&mut st).unwrap();
    let list = wait_until("client ramps", || {
        let l = c.call("display.list", Value::Null).ok()?;
        (l["outputs"][0]["gamma"] == "client").then_some(l)
    });
    assert_eq!(list["outputs"][0]["name"], "HEADLESS-1");
    g1.destroy();
    q.roundtrip(&mut st).unwrap();
    wait_until("released", || {
        let l = c.call("display.list", Value::Null).ok()?;
        (l["outputs"][0]["gamma"] != "client").then_some(())
    });

    // ── screencopy: the copied frame matches `compositor.screenshot`.
    let frame = copier.capture_output(0, &output, &qh, ());
    pump(&mut q, &mut st, "buffer_done", |s| s.buffer_done || s.failed);
    let (format, w, h, stride) = st.buffer.expect("buffer event");
    assert_eq!((format, w, h, stride), (u32::from(wl_shm::Format::Xrgb8888), 640, 360, 640 * 4));
    let (mut file, buffer) = shm_buffer(dir.path(), "copy", &shm, &qh, (w, h, stride), [0x11; 4]);
    frame.copy(&buffer);
    pump(&mut q, &mut st, "ready", |s| s.ready || s.failed);
    assert!(!st.failed, "screencopy failed");
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(0)).unwrap();
    file.read_to_end(&mut bytes).unwrap();
    let png = dir.path().join("shot.png");
    c.call("compositor.screenshot", json!({"path": png})).unwrap();
    for (x, y) in [(10, 10), (320, 180), (600, 340)] {
        let o = (y * stride + x * 4) as usize;
        let copied = [bytes[o + 2], bytes[o + 1], bytes[o]];
        let shot = png_pixel(&png, x, y);
        // The background animates between the two captures.
        let close = copied.iter().zip(shot).all(|(a, b)| a.abs_diff(b) <= 8);
        assert!(close, "pixel ({x}, {y}): copied {copied:?}, screenshot {shot:?}");
    }
    assert_ne!([bytes[0], bytes[1], bytes[2]], [0x11; 3], "the buffer was written");
    frame.destroy();

    // A region in logical coordinates.
    st.buffer = None;
    st.buffer_done = false;
    let region = copier.capture_output_region(1, &output, 100, 50, 64, 32, &qh, ());
    pump(&mut q, &mut st, "region buffer", |s| s.buffer_done);
    assert_eq!(st.buffer.map(|b| (b.1, b.2)), Some((64, 32)));
    region.destroy();

    // ── session lock: the lock surface replaces the session and takes input.
    let lock = locker.lock(&qh, 1);
    let surface = compositor.create_surface(&qh, ());
    let lock_surface = lock.get_lock_surface(&surface, &output, &qh, ());
    pump(&mut q, &mut st, "lock configure", |s| s.configure.is_some());
    let (serial, lw, lh) = st.configure.unwrap();
    assert_eq!((lw, lh), (640, 360));
    lock_surface.ack_configure(serial);
    // XRGB8888 little endian: B, G, R, X.
    let (_lock_file, lock_buf) = shm_buffer(dir.path(), "lock", &shm, &qh, (lw, lh, lw * 4), [0xc0, 0x40, 0x20, 0xff]);
    surface.attach(Some(&lock_buf), 0, 0);
    surface.damage_buffer(0, 0, lw as i32, lh as i32);
    surface.commit();
    pump(&mut q, &mut st, "locked", |s| s.locked || !s.finished.is_empty());
    assert!(st.locked && st.finished.is_empty());
    // A second locker is refused while the first holds the lock.
    let second = locker.lock(&qh, 2);
    pump(&mut q, &mut st, "second lock refused", |s| !s.finished.is_empty());
    assert_eq!(st.finished, [2]);
    second.destroy();
    let png = dir.path().join("locked.png");
    c.call("compositor.screenshot", json!({"path": png})).unwrap();
    assert_eq!(png_pixel(&png, 320, 180), [0x20, 0x40, 0xc0], "the lock surface covers the output");
    // Clicks don't reach the grid behind it.
    let tile = c.call("grid.state", Value::Null).unwrap()["tiles"][0]["rect"].clone();
    let (tx, ty) = (tile["x"].as_f64().unwrap() + 10.0, tile["y"].as_f64().unwrap() + 10.0);
    c.call("compositor.click", json!({"x": tx, "y": ty})).unwrap();
    c.call("compositor.click", json!({"x": tx, "y": ty})).unwrap();
    assert_eq!(c.call("grid.state", Value::Null).unwrap()["view"]["view"], "grid");

    lock.unlock_and_destroy();
    lock_surface.destroy();
    surface.destroy();
    q.roundtrip(&mut st).unwrap();
    let png = dir.path().join("unlocked.png");
    wait_until("unlocked", || {
        c.call("compositor.screenshot", json!({"path": png})).ok()?;
        (png_pixel(&png, 320, 180) != [0x20, 0x40, 0xc0]).then_some(())
    });

    // ── idle notification: idled after the timeout, resumed on input.
    let note = notifier.get_idle_notification(300, &seat, &qh, ());
    pump(&mut q, &mut st, "idled", |s| s.idled > 0);
    c.call("compositor.pointer", json!({"x": 5, "y": 5})).unwrap();
    pump(&mut q, &mut st, "resumed", |s| s.resumed > 0);
    note.destroy();

    // ── shader backgrounds resolve against the theme pack; pixman shows
    // the image instead.
    c.call("config.set", json!({"path": "theme.background.shader", "value": "backgrounds/aurora.frag"})).unwrap();
    c.call("config.set", json!({"path": "theme.background.kind", "value": "shader"})).unwrap();
    let shader = wait_until("shader state", || {
        let s = c.call("compositor.state", Value::Null).ok()?["shader"].clone();
        s["path"].as_str().is_some_and(|p| p.ends_with("neon-default/backgrounds/aurora.frag")).then_some(s)
    });
    assert_eq!(shader["active"], false);

    q.roundtrip(&mut st).unwrap();
    drop(conn);
    drop(daemon);
}
