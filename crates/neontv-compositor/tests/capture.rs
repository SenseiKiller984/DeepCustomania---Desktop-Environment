//! End-to-end: ext-image-copy-capture against the headless compositor —
//! a whole screen, and a single window picked from the foreign toplevel
//! list (the test client draws that window itself, in one colour).

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_output::WlOutput, wl_registry::WlRegistry, wl_shm,
    wl_shm::WlShm, wl_shm_pool::WlShmPool, wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop, event_created_child};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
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

#[derive(Default)]
struct St {
    /// Session constraints, by session number.
    size: Vec<(u8, u32, u32)>,
    shm_formats: Vec<u32>,
    done: Vec<u8>,
    stopped: Vec<u8>,
    ready: Vec<u8>,
    failed: Vec<(u8, u32)>,
    transform: Vec<(u8, u32)>,
    xdg_serial: Option<u32>,
    toplevel_size: Option<(i32, i32)>,
    handles: Vec<(ExtForeignToplevelHandleV1, String)>,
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
delegate_noop!(St: WlCompositor);
delegate_noop!(St: ignore WlSurface);
delegate_noop!(St: ExtImageCopyCaptureManagerV1);
delegate_noop!(St: ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(St: ExtForeignToplevelImageCaptureSourceManagerV1);
delegate_noop!(St: ExtImageCaptureSourceV1);

impl Dispatch<XdgWmBase, ()> for St {
    fn event(_: &mut Self, wm: &XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for St {
    fn event(st: &mut Self, _: &XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            st.xdg_serial = Some(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for St {
    fn event(
        st: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            st.toplevel_size = Some((width, height));
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for St {
    fn event(
        st: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            st.handles.push((toplevel, String::new()));
        }
    }

    event_created_child!(St, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for St {
    fn event(
        st: &mut Self,
        h: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_handle_v1::Event::AppId { app_id } = event
            && let Some(e) = st.handles.iter_mut().find(|(x, _)| x == h)
        {
            e.1 = app_id;
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, u8> for St {
    fn event(
        st: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        n: &u8,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => st.size.push((*n, width, height)),
            ext_image_copy_capture_session_v1::Event::ShmFormat { format } => {
                st.shm_formats.push(format.into_result().map(u32::from).unwrap_or(0));
            }
            ext_image_copy_capture_session_v1::Event::Done => st.done.push(*n),
            ext_image_copy_capture_session_v1::Event::Stopped => st.stopped.push(*n),
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, u8> for St {
    fn event(
        st: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        n: &u8,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_image_copy_capture_frame_v1::Event::Ready => st.ready.push(*n),
            ext_image_copy_capture_frame_v1::Event::Failed { reason } => {
                st.failed.push((*n, reason.into_result().map(u32::from).unwrap_or(99)));
            }
            ext_image_copy_capture_frame_v1::Event::Transform { transform } => {
                st.transform.push((*n, transform.into_result().map(u32::from).unwrap_or(99)));
            }
            _ => {}
        }
    }
}

fn pump(q: &mut EventQueue<St>, st: &mut St, what: &str, done: impl Fn(&St) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done(st) {
        q.roundtrip(st).unwrap();
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A file-backed shm buffer (its contents can be read back).
fn shm_buffer(
    dir: &Path,
    name: &str,
    shm: &WlShm,
    qh: &QueueHandle<St>,
    w: i32,
    h: i32,
    fill: [u8; 4],
) -> (std::fs::File, WlBuffer) {
    let mut file =
        std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(dir.join(name)).unwrap();
    let len = (w * h * 4) as usize;
    file.write_all(&fill.repeat(len / 4)).unwrap();
    let pool = shm.create_pool(file.as_fd(), len as i32, qh, ());
    let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, qh, ());
    pool.destroy();
    (file, buffer)
}

fn read(file: &mut std::fs::File) -> Vec<u8> {
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(0)).unwrap();
    file.read_to_end(&mut bytes).unwrap();
    bytes
}

#[test]
fn ext_image_copy_capture() {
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
    let wl_name = format!("neontv-capture-{}", std::process::id());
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
    let wm: XdgWmBase = globals.bind(&qh, 1..=5, ()).unwrap();
    let list: ExtForeignToplevelListV1 = globals.bind(&qh, 1..=1, ()).unwrap();
    let copier: ExtImageCopyCaptureManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();
    let outputs: ExtOutputImageCaptureSourceManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();
    let toplevels: ExtForeignToplevelImageCaptureSourceManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();

    // ── A whole screen.
    let source = outputs.create_source(&output, &qh, ());
    let session = copier.create_session(&source, ext_image_copy_capture_manager_v1::Options::empty(), &qh, 1);
    pump(&mut q, &mut st, "screen constraints", |s| s.done.contains(&1));
    assert_eq!(st.size, [(1, 640, 360)]);
    assert!(st.shm_formats.contains(&u32::from(wl_shm::Format::Xrgb8888)));
    let (mut f1, b1) = shm_buffer(dir.path(), "screen", &shm, &qh, 640, 360, [0x11; 4]);
    let frame = session.create_frame(&qh, 1);
    frame.attach_buffer(&b1);
    frame.damage_buffer(0, 0, 640, 360);
    frame.capture();
    pump(&mut q, &mut st, "screen frame", |s| s.ready.contains(&1) || !s.failed.is_empty());
    assert!(st.failed.is_empty(), "{:?}", st.failed);
    assert_eq!(st.transform, [(1, 0)]);
    let bytes = read(&mut f1);
    assert_ne!(&bytes[..4], &[0x11; 4], "the buffer was written");
    frame.destroy();
    // A second frame of the same session waits for something new; asking for
    // a redraw (a screenshot) delivers it.
    let frame = session.create_frame(&qh, 2);
    frame.attach_buffer(&b1);
    frame.capture();
    c.call("compositor.screenshot", serde_json::json!({"path": dir.path().join("x.png")})).unwrap();
    pump(&mut q, &mut st, "second screen frame", |s| s.ready.contains(&2) || !s.failed.is_empty());
    frame.destroy();
    // A buffer of the wrong size breaks the constraints.
    let (_f, small) = shm_buffer(dir.path(), "small", &shm, &qh, 64, 64, [0; 4]);
    let frame = session.create_frame(&qh, 3);
    frame.attach_buffer(&small);
    frame.capture();
    pump(&mut q, &mut st, "constraint failure", |s| !s.failed.is_empty());
    assert_eq!(st.failed, [(3, u32::from(ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints))]);
    frame.destroy();
    session.destroy();

    // ── One window: the client's own, in one colour.
    let surface = compositor.create_surface(&qh, ());
    let xs = wm.get_xdg_surface(&surface, &qh, ());
    let top = xs.get_toplevel(&qh, ());
    top.set_app_id("org.neontv.test.capture".into());
    surface.commit();
    pump(&mut q, &mut st, "configure", |s| s.xdg_serial.is_some());
    xs.ack_configure(st.xdg_serial.unwrap());
    let (w, h) = match st.toplevel_size {
        Some((w, h)) if w > 0 && h > 0 => (w, h),
        _ => (320, 180),
    };
    // XRGB8888 little endian: B, G, R, X → RGB (0x10, 0xc0, 0x30).
    let (_wf, wb) = shm_buffer(dir.path(), "window", &shm, &qh, w, h, [0x30, 0xc0, 0x10, 0xff]);
    surface.attach(Some(&wb), 0, 0);
    surface.damage_buffer(0, 0, w, h);
    surface.commit();
    pump(&mut q, &mut st, "toplevel listed", |s| s.handles.iter().any(|(_, a)| a == "org.neontv.test.capture"));
    let handle = st.handles.iter().find(|(_, a)| a == "org.neontv.test.capture").unwrap().0.clone();
    let source = toplevels.create_source(&handle, &qh, ());
    let session = copier.create_session(&source, ext_image_copy_capture_manager_v1::Options::empty(), &qh, 2);
    pump(&mut q, &mut st, "window constraints", |s| s.done.contains(&2));
    let &(_, cw, ch) = st.size.iter().find(|(n, _, _)| *n == 2).unwrap();
    assert_eq!((cw as i32, ch as i32), (w, h), "the window's own size");
    let (mut cf, cb) = shm_buffer(dir.path(), "wincap", &shm, &qh, w, h, [0; 4]);
    let frame = session.create_frame(&qh, 4);
    frame.attach_buffer(&cb);
    frame.capture();
    pump(&mut q, &mut st, "window frame", |s| s.ready.contains(&4) || s.failed.iter().any(|(n, _)| *n == 4));
    let bytes = read(&mut cf);
    let mid = ((h / 2 * w + w / 2) * 4) as usize;
    assert_eq!(&bytes[mid..mid + 3], &[0x30, 0xc0, 0x10], "the window's colour, and nothing else");
    assert_eq!(&bytes[..3], &[0x30, 0xc0, 0x10]);
    frame.destroy();

    // The window closes: the session stops.
    top.destroy();
    xs.destroy();
    surface.destroy();
    c.call("compositor.screenshot", serde_json::json!({"path": dir.path().join("y.png")})).unwrap();
    pump(&mut q, &mut st, "session stopped", |s| s.stopped.contains(&2));
    session.destroy();
    drop(list);
    drop(conn);
    drop(daemon);
}

// ───────────────────────────── tablets ─────────────────────────────

mod tablet {
    use super::*;
    use wayland_client::protocol::wl_seat::WlSeat;
    use wayland_protocols::wp::tablet::zv2::client::{
        zwp_tablet_manager_v2::ZwpTabletManagerV2,
        zwp_tablet_pad_v2::ZwpTabletPadV2,
        zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
        zwp_tablet_tool_v2::{self, ZwpTabletToolV2},
        zwp_tablet_v2::{self, ZwpTabletV2},
    };

    #[derive(Default)]
    pub struct Pen {
        pub base: St,
        pub tablets: u32,
        pub tools: u32,
        pub events: Vec<String>,
        pub pressure: Option<u32>,
    }

    impl Dispatch<WlRegistry, GlobalListContents> for Pen {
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
    delegate_noop!(Pen: ignore WlShm);
    delegate_noop!(Pen: ignore WlShmPool);
    delegate_noop!(Pen: ignore WlBuffer);
    delegate_noop!(Pen: WlCompositor);
    delegate_noop!(Pen: ignore WlSurface);
    delegate_noop!(Pen: ignore WlSeat);
    delegate_noop!(Pen: ZwpTabletManagerV2);
    delegate_noop!(Pen: ignore ZwpTabletPadV2);

    impl Dispatch<XdgWmBase, ()> for Pen {
        fn event(
            _: &mut Self,
            wm: &XdgWmBase,
            event: xdg_wm_base::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm.pong(serial);
            }
        }
    }
    impl Dispatch<XdgSurface, ()> for Pen {
        fn event(
            st: &mut Self,
            _: &XdgSurface,
            event: xdg_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                st.base.xdg_serial = Some(serial);
            }
        }
    }
    impl Dispatch<XdgToplevel, ()> for Pen {
        fn event(
            st: &mut Self,
            _: &XdgToplevel,
            event: xdg_toplevel::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_toplevel::Event::Configure { width, height, .. } = event {
                st.base.toplevel_size = Some((width, height));
            }
        }
    }

    impl Dispatch<ZwpTabletSeatV2, ()> for Pen {
        fn event(
            st: &mut Self,
            _: &ZwpTabletSeatV2,
            event: zwp_tablet_seat_v2::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                zwp_tablet_seat_v2::Event::TabletAdded { .. } => st.tablets += 1,
                zwp_tablet_seat_v2::Event::ToolAdded { .. } => st.tools += 1,
                _ => {}
            }
        }
        event_created_child!(Pen, ZwpTabletSeatV2, [
            zwp_tablet_seat_v2::EVT_TABLET_ADDED_OPCODE => (ZwpTabletV2, ()),
            zwp_tablet_seat_v2::EVT_TOOL_ADDED_OPCODE => (ZwpTabletToolV2, ()),
            zwp_tablet_seat_v2::EVT_PAD_ADDED_OPCODE => (ZwpTabletPadV2, ()),
        ]);
    }

    impl Dispatch<ZwpTabletV2, ()> for Pen {
        fn event(
            st: &mut Self,
            _: &ZwpTabletV2,
            event: zwp_tablet_v2::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let zwp_tablet_v2::Event::Name { name } = event {
                st.events.push(format!("tablet {name}"));
            }
        }
    }

    impl Dispatch<ZwpTabletToolV2, ()> for Pen {
        fn event(
            st: &mut Self,
            _: &ZwpTabletToolV2,
            event: zwp_tablet_tool_v2::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let e = match event {
                zwp_tablet_tool_v2::Event::ProximityIn { .. } => "in".to_owned(),
                zwp_tablet_tool_v2::Event::ProximityOut => "out".to_owned(),
                zwp_tablet_tool_v2::Event::Down { .. } => "down".to_owned(),
                zwp_tablet_tool_v2::Event::Up => "up".to_owned(),
                zwp_tablet_tool_v2::Event::Motion { x, y } => format!("motion {} {}", x.round(), y.round()),
                zwp_tablet_tool_v2::Event::Pressure { pressure } => {
                    st.pressure = Some(pressure);
                    return;
                }
                _ => return,
            };
            st.events.push(e);
        }
    }

    #[test]
    fn tablet_input() {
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
        let wl_name = format!("neontv-tablet-{}", std::process::id());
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
        let (globals, mut q) = registry_queue_init::<Pen>(&conn).unwrap();
        let qh = q.handle();
        let mut st = Pen::default();
        let compositor: WlCompositor = globals.bind(&qh, 4..=6, ()).unwrap();
        let shm: WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let seat: WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
        let wm: XdgWmBase = globals.bind(&qh, 1..=5, ()).unwrap();
        let tm: ZwpTabletManagerV2 = globals.bind(&qh, 1..=1, ()).unwrap();
        let _tseat = tm.get_tablet_seat(&seat, &qh, ());

        let pump = |q: &mut EventQueue<Pen>, st: &mut Pen, what: &str, done: &dyn Fn(&Pen) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done(st) {
                q.roundtrip(st).unwrap();
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let buffer = |w: i32, h: i32, name: &str| {
            let mut f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(dir.path().join(name))
                .unwrap();
            f.write_all(&[0x40u8, 0x40, 0x40, 0xff].repeat((w * h) as usize)).unwrap();
            let pool = shm.create_pool(f.as_fd(), w * h * 4, &qh, ());
            let b = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, &qh, ());
            pool.destroy();
            (f, b)
        };

        // A window of our own, opened full screen.
        let surface = compositor.create_surface(&qh, ());
        let xs = wm.get_xdg_surface(&surface, &qh, ());
        let top = xs.get_toplevel(&qh, ());
        top.set_app_id("org.neontv.test.pen".into());
        surface.commit();
        pump(&mut q, &mut st, "configure", &|s| s.base.xdg_serial.is_some());
        xs.ack_configure(st.base.xdg_serial.take().unwrap());
        let (_f1, b1) = buffer(320, 180, "a");
        surface.attach(Some(&b1), 0, 0);
        surface.commit();
        let win = wait_until("window routed", || {
            let w = c.call("window.list", Value::Null).ok()?;
            w.as_array()?.iter().find(|w| w["app_id"] == "org.neontv.test.pen" && w["assigned"] == true).cloned()
        });
        c.call("channel.open", serde_json::json!({"channel": win["channel"]})).unwrap();
        // Routed windows are configured at the focus size from the start;
        // ack whatever came since.
        q.roundtrip(&mut st).unwrap();
        if let Some(serial) = st.base.xdg_serial.take() {
            xs.ack_configure(serial);
        }
        let (w, h) = st.base.toplevel_size.filter(|(w, h)| *w > 0 && *h > 0).unwrap_or((320, 180));
        let (_f2, b2) = buffer(w, h, "b");
        surface.attach(Some(&b2), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        q.roundtrip(&mut st).unwrap();
        // Wait for the zoom to finish (the window is live then).
        wait_until("focus settled", || {
            let s = c.call("grid.state", Value::Null).ok()?;
            (s["view"]["view"] == "focus").then_some(())
        });
        std::thread::sleep(Duration::from_millis(700));

        // The virtual pen comes near the middle of the screen, presses, lifts, leaves.
        c.call("compositor.tablet", serde_json::json!({"x": 320, "y": 180, "pressure": 0.25})).unwrap();
        pump(&mut q, &mut st, "tablet and tool", &|s| s.tablets == 1 && s.tools == 1);
        pump(&mut q, &mut st, "proximity", &|s| s.events.iter().any(|e| e == "in"));
        assert!(st.events.iter().any(|e| e.starts_with("motion")), "{:?}", st.events);
        assert_eq!(st.pressure, Some((0.25f64 * 65535.0).round() as u32));
        assert!(st.events.contains(&"tablet NeonTV virtual tablet".to_owned()));
        c.call("compositor.tablet", serde_json::json!({"x": 330, "y": 190, "down": true, "pressure": 0.8})).unwrap();
        pump(&mut q, &mut st, "down", &|s| s.events.iter().any(|e| e == "down"));
        c.call("compositor.tablet", serde_json::json!({"x": 330, "y": 190, "down": false})).unwrap();
        pump(&mut q, &mut st, "up", &|s| s.events.iter().any(|e| e == "up"));
        c.call("compositor.tablet", serde_json::json!({"out": true})).unwrap();
        pump(&mut q, &mut st, "out", &|s| s.events.iter().any(|e| e == "out"));
        drop(conn);
        drop(daemon);
    }
}
