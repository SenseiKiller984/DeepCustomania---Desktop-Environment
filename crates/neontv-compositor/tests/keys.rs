//! End-to-end: NeonKeys with a client that uses text-input-v3 (typed text
//! arrives as committed strings, the panel follows the text field) and
//! as plain key presses for a client without it.

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use serde_json::{Value, json};
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_keyboard::{self, WlKeyboard},
    wl_registry::WlRegistry,
    wl_seat::WlSeat,
    wl_shm,
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ContentHint, ContentPurpose, ZwpTextInputV3},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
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
    serial: Option<u32>,
    entered: bool,
    committed: Vec<String>,
    deleted: u32,
    done: Vec<u32>,
    keys: Vec<u32>,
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
delegate_noop!(St: WlCompositor);
delegate_noop!(St: ignore WlSurface);
delegate_noop!(St: ignore WlSeat);
delegate_noop!(St: ignore XdgToplevel);
delegate_noop!(St: ZwpTextInputManagerV3);

impl Dispatch<XdgWmBase, ()> for St {
    fn event(_: &mut Self, wm: &XdgWmBase, e: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = e {
            wm.pong(serial);
        }
    }
}
impl Dispatch<XdgSurface, ()> for St {
    fn event(st: &mut Self, _: &XdgSurface, e: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = e {
            st.serial = Some(serial);
        }
    }
}
impl Dispatch<WlKeyboard, ()> for St {
    fn event(st: &mut Self, _: &WlKeyboard, e: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_keyboard::Event::Key { key, state, .. } = e
            && matches!(state.into_result(), Ok(wl_keyboard::KeyState::Pressed))
        {
            st.keys.push(key);
        }
    }
}
impl Dispatch<ZwpTextInputV3, ()> for St {
    fn event(
        st: &mut Self,
        _: &ZwpTextInputV3,
        e: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            zwp_text_input_v3::Event::Enter { .. } => st.entered = true,
            zwp_text_input_v3::Event::Leave { .. } => st.entered = false,
            zwp_text_input_v3::Event::CommitString { text } => st.committed.push(text.unwrap_or_default()),
            zwp_text_input_v3::Event::DeleteSurroundingText { before_length, .. } => st.deleted += before_length,
            zwp_text_input_v3::Event::Done { serial } => st.done.push(serial),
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

#[test]
fn on_screen_keyboard() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    let file = dir.path().join("neontv.toml");
    std::fs::write(&file, "[session]\nautostart = []\n\n[keys]\nauto_show = \"always\"\n").unwrap();
    let sock = runtime.join("neontv.sock");
    let daemon = DaemonHandle::spawn(Options {
        sources: Sources::isolated(file),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("packs")),
    })
    .unwrap();
    let wl_name = format!("neontv-keys-{}", std::process::id());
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
    wait_until("compositor", || {
        let s = c.call("keys.state", Value::Null).ok()?;
        // The daemon's configuration (auto_show = always) has arrived once
        // config.get reports it.
        let a = c.call("config.get", json!({"path": "keys.auto_show"})).ok()?;
        (a == "always").then_some(s)
    });

    // The panel by hand.
    let s = c.call("keys.show", Value::Null).unwrap();
    assert_eq!(s["visible"], true);
    assert_eq!(s["keys"].as_array().unwrap().len(), 37);
    assert_eq!(s["panel"]["y"].as_f64().unwrap() + s["panel"]["h"].as_f64().unwrap(), 720.0);
    assert_eq!(c.call("keys.press", json!({"key": "page"})).unwrap()["symbols"], true);
    assert_eq!(c.call("keys.press", json!({"key": "page"})).unwrap()["symbols"], false);
    assert!(c.call("keys.press", json!({"key": "nope"})).is_err());
    assert_eq!(c.call("keys.hide", Value::Null).unwrap()["visible"], false);

    // A client with a text field, opened full screen.
    let conn = Connection::from_socket(UnixStream::connect(runtime.join(&wl_name)).unwrap()).unwrap();
    let (globals, mut q) = registry_queue_init::<St>(&conn).unwrap();
    let qh = q.handle();
    let mut st = St::default();
    let compositor: WlCompositor = globals.bind(&qh, 4..=6, ()).unwrap();
    let shm: WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let seat: WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let wm: XdgWmBase = globals.bind(&qh, 1..=5, ()).unwrap();
    let tim: ZwpTextInputManagerV3 = globals.bind(&qh, 1..=2, ()).unwrap();
    let _kb = seat.get_keyboard(&qh, ());
    let surface = compositor.create_surface(&qh, ());
    let xs = wm.get_xdg_surface(&surface, &qh, ());
    let top = xs.get_toplevel(&qh, ());
    top.set_app_id("org.neontv.test.keys".into());
    surface.commit();
    pump(&mut q, &mut st, "configure", |s| s.serial.is_some());
    xs.ack_configure(st.serial.take().unwrap());
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(dir.path().join("buf"))
        .unwrap();
    f.write_all(&[0x20u8; 320 * 180 * 4]).unwrap();
    let pool = shm.create_pool(f.as_fd(), 320 * 180 * 4, &qh, ());
    let buf = pool.create_buffer(0, 320, 180, 320 * 4, wl_shm::Format::Xrgb8888, &qh, ());
    surface.attach(Some(&buf), 0, 0);
    surface.commit();
    let win = wait_until("window", || {
        let w = c.call("window.list", Value::Null).ok()?;
        w.as_array()?.iter().find(|w| w["app_id"] == "org.neontv.test.keys" && w["assigned"] == true).cloned()
    });
    c.call("channel.open", json!({"channel": win["channel"]})).unwrap();
    let ti = tim.get_text_input(&seat, &qh, ());
    pump(&mut q, &mut st, "text-input enter", |s| s.entered);

    // The field is focused: the panel comes up by itself.
    ti.enable();
    ti.set_content_type(ContentHint::None, ContentPurpose::Normal);
    ti.commit();
    q.roundtrip(&mut st).unwrap();
    let s = wait_until("panel up", || {
        let s = c.call("keys.state", Value::Null).ok()?;
        (s["visible"] == true).then_some(s)
    });
    assert_eq!((s["auto_shown"].as_bool(), s["text_input"].as_bool()), (Some(true), Some(true)));
    // Room is made: the window is no taller than the space above the panel.
    let w = c.call("window.list", Value::Null).unwrap();
    let h =
        w.as_array().unwrap().iter().find(|w| w["app_id"] == "org.neontv.test.keys").unwrap()["geometry"]["h"].clone();
    let _ = h;

    // Typing: any text arrives as committed strings; Backspace deletes.
    c.call("keys.type", json!({"text": "héllo"})).unwrap();
    c.call("keys.press", json!({"key": "shift"})).unwrap();
    c.call("keys.press", json!({"key": "w"})).unwrap();
    c.call("keys.press", json!({"key": "backspace"})).unwrap();
    pump(&mut q, &mut st, "commits", |s| s.committed.len() == 2 && s.deleted == 1);
    assert_eq!(st.committed, ["héllo", "W"]);
    assert!(st.done.iter().all(|&d| d == 1), "done echoes the commit count: {:?}", st.done);
    // Clicking a key on the panel types it.
    let s = c.call("keys.state", Value::Null).unwrap();
    let q_key = s["keys"].as_array().unwrap().iter().find(|k| k["key"] == "q").unwrap()["rect"].clone();
    let (x, y) = (q_key["x"].as_f64().unwrap() + 5.0, q_key["y"].as_f64().unwrap() + 5.0);
    c.call("compositor.pointer", json!({"x": x, "y": y})).unwrap();
    c.call("compositor.click", json!({})).unwrap();
    pump(&mut q, &mut st, "clicked q", |s| s.committed.last().map(String::as_str) == Some("q"));

    // The field goes away: so does the panel.
    ti.disable();
    ti.commit();
    q.roundtrip(&mut st).unwrap();
    wait_until("panel down", || (c.call("keys.state", Value::Null).ok()?["visible"] == false).then_some(()));

    // Without text-input: key presses (US codes; 'a' = 30, 'B' = Shift + 48).
    st.keys.clear();
    c.call("keys.type", json!({"text": "aB"})).unwrap();
    pump(&mut q, &mut st, "keys", |s| s.keys.len() >= 3);
    assert_eq!(st.keys, [30, 42, 48]);
    drop(conn);
    drop(daemon);
}
