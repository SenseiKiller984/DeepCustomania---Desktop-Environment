//! End-to-end: an input method (zwp_input_method_v2) composing text for a
//! client's text field (text-input-v3): the field's state reaches the input
//! method, preedit and commits reach the field, the input method grabs the
//! keyboard while the field is active and sends keys back through a virtual
//! keyboard, and its candidate popup sits under the text cursor.

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use serde_json::{Value, json};
use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};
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
    zwp_text_input_v3::{self, ChangeCause, ContentHint, ContentPurpose, ZwpTextInputV3},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::{self, XdgWmBase},
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_keyboard_grab_v2::{self, ZwpInputMethodKeyboardGrabV2},
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
    zwp_input_popup_surface_v2::{self, ZwpInputPopupSurfaceV2},
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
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

/// Both sides' state: the application (text field, keyboard) and the input
/// method (its events, grab and popup).
#[derive(Default)]
struct St {
    // Application.
    serial: Option<u32>,
    entered: bool,
    preedit: Vec<Option<String>>,
    committed: Vec<String>,
    deleted: u32,
    ti_done: u32,
    keys: Vec<u32>,
    // Input method.
    active: bool,
    surrounding: Option<(String, u32, u32)>,
    cause: Option<u32>,
    content: Option<(u32, u32)>,
    im_done: u32,
    unavailable: bool,
    keymap: Option<(OwnedFd, u32)>,
    repeat: Option<(i32, i32)>,
    grabbed: Vec<u32>,
    rect: Option<(i32, i32, i32, i32)>,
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
delegate_noop!(St: ZwpInputMethodManagerV2);
delegate_noop!(St: ZwpVirtualKeyboardManagerV1);
delegate_noop!(St: ZwpVirtualKeyboardV1);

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
            zwp_text_input_v3::Event::PreeditString { text, .. } => st.preedit.push(text),
            zwp_text_input_v3::Event::CommitString { text } => st.committed.push(text.unwrap_or_default()),
            zwp_text_input_v3::Event::DeleteSurroundingText { before_length, .. } => st.deleted += before_length,
            zwp_text_input_v3::Event::Done { .. } => st.ti_done += 1,
            _ => {}
        }
    }
}
impl Dispatch<ZwpInputMethodV2, ()> for St {
    fn event(
        st: &mut Self,
        _: &ZwpInputMethodV2,
        e: zwp_input_method_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_input_method_v2::Event;
        match e {
            Event::Activate => st.active = true,
            Event::Deactivate => st.active = false,
            Event::SurroundingText { text, cursor, anchor } => st.surrounding = Some((text, cursor, anchor)),
            Event::TextChangeCause { cause } => st.cause = cause.into_result().ok().map(u32::from),
            Event::ContentType { hint, purpose } => {
                st.content =
                    Some((hint.into_result().map_or(0, |h| h.bits()), purpose.into_result().map_or(99, u32::from)));
            }
            Event::Done => st.im_done += 1,
            Event::Unavailable => st.unavailable = true,
            _ => {}
        }
    }
}
impl Dispatch<ZwpInputMethodKeyboardGrabV2, ()> for St {
    fn event(
        st: &mut Self,
        _: &ZwpInputMethodKeyboardGrabV2,
        e: zwp_input_method_keyboard_grab_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_input_method_keyboard_grab_v2::Event;
        match e {
            Event::Keymap { fd, size, .. } => st.keymap = Some((fd, size)),
            Event::RepeatInfo { rate, delay } => st.repeat = Some((rate, delay)),
            Event::Key { key, state, .. } if matches!(state.into_result(), Ok(wl_keyboard::KeyState::Pressed)) => {
                st.grabbed.push(key);
            }
            _ => {}
        }
    }
}
impl Dispatch<ZwpInputPopupSurfaceV2, ()> for St {
    fn event(
        st: &mut Self,
        _: &ZwpInputPopupSurfaceV2,
        e: zwp_input_popup_surface_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_input_popup_surface_v2::Event::TextInputRectangle { x, y, width, height } = e {
            st.rect = Some((x, y, width, height));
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

/// An shm buffer of `w`×`h` filled with `byte`.
fn buffer(dir: &std::path::Path, name: &str, shm: &WlShm, qh: &QueueHandle<St>, w: i32, h: i32, byte: u8) -> WlBuffer {
    let mut f =
        std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(dir.join(name)).unwrap();
    f.write_all(&vec![byte; (w * h * 4) as usize]).unwrap();
    let pool = shm.create_pool(f.as_fd(), w * h * 4, qh, ());
    pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, qh, ())
}

#[test]
fn input_method() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    let file = dir.path().join("neontv.toml");
    std::fs::write(
        &file,
        "[session]\nautostart = []\n\n[keys]\nauto_show = \"never\"\n\n[input.keyboard]\nrepeat_rate = 33\nrepeat_delay = 444\n",
    )
    .unwrap();
    let sock = runtime.join("neontv.sock");
    let daemon = DaemonHandle::spawn(Options {
        sources: Sources::isolated(file),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("packs")),
    })
    .unwrap();
    let wl_name = format!("neontv-ime-{}", std::process::id());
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
    wait_until("compositor with the configuration", || {
        let s = c.call("ime.state", Value::Null).ok()?;
        (c.call("config.get", json!({"path": "input.keyboard.repeat_rate"})).ok()? == 33).then_some(s)
    });

    // The input method connects (as Fcitx5 or IBus would).
    let im_conn = Connection::from_socket(UnixStream::connect(runtime.join(&wl_name)).unwrap()).unwrap();
    let (im_globals, mut imq) = registry_queue_init::<St>(&im_conn).unwrap();
    let iqh = imq.handle();
    let mut ims = St::default();
    let im_seat: WlSeat = im_globals.bind(&iqh, 1..=7, ()).unwrap();
    let im_compositor: WlCompositor = im_globals.bind(&iqh, 4..=6, ()).unwrap();
    let im_shm: WlShm = im_globals.bind(&iqh, 1..=1, ()).unwrap();
    let imm: ZwpInputMethodManagerV2 = im_globals.bind(&iqh, 1..=1, ()).unwrap();
    let vkm: ZwpVirtualKeyboardManagerV1 = im_globals.bind(&iqh, 1..=1, ()).unwrap();
    let im = imm.get_input_method(&im_seat, &iqh, ());
    let _grab = im.grab_keyboard(&iqh, ());
    pump(&mut imq, &mut ims, "keymap", |s| s.keymap.is_some() && s.repeat.is_some());
    assert_eq!(ims.repeat, Some((33, 444)));
    let (keymap_fd, keymap_size) = ims.keymap.take().unwrap();
    let keymap = {
        use std::io::Read;
        let mut s = String::new();
        std::fs::File::from(keymap_fd.try_clone().unwrap()).read_to_string(&mut s).unwrap();
        s
    };
    assert!(keymap.starts_with("xkb_keymap"), "a text keymap: {:?}", &keymap[..40.min(keymap.len())]);
    assert_eq!(keymap.len() as u32, keymap_size, "NUL-terminated");
    assert_eq!(c.call("ime.state", Value::Null).unwrap()["connected"], true);

    // A second input method is turned away.
    let other = imm.get_input_method(&im_seat, &iqh, ());
    pump(&mut imq, &mut ims, "unavailable", |s| s.unavailable);
    other.destroy();

    // The application: a full-screen window with a text field.
    let conn = Connection::from_socket(UnixStream::connect(runtime.join(&wl_name)).unwrap()).unwrap();
    let (globals, mut q) = registry_queue_init::<St>(&conn).unwrap();
    let qh = q.handle();
    let mut app = St::default();
    let compositor: WlCompositor = globals.bind(&qh, 4..=6, ()).unwrap();
    let shm: WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let seat: WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let wm: XdgWmBase = globals.bind(&qh, 1..=5, ()).unwrap();
    let tim: ZwpTextInputManagerV3 = globals.bind(&qh, 1..=2, ()).unwrap();
    let _kb = seat.get_keyboard(&qh, ());
    let surface = compositor.create_surface(&qh, ());
    let xs = wm.get_xdg_surface(&surface, &qh, ());
    let top = xs.get_toplevel(&qh, ());
    top.set_app_id("org.neontv.test.ime".into());
    surface.commit();
    pump(&mut q, &mut app, "configure", |s| s.serial.is_some());
    xs.ack_configure(app.serial.take().unwrap());
    let buf = buffer(dir.path(), "app", &shm, &qh, 320, 180, 0x20);
    surface.attach(Some(&buf), 0, 0);
    surface.commit();
    let win = wait_until("window", || {
        let w = c.call("window.list", Value::Null).ok()?;
        w.as_array()?.iter().find(|w| w["app_id"] == "org.neontv.test.ime" && w["assigned"] == true).cloned()
    });
    c.call("channel.open", json!({"channel": win["channel"]})).unwrap();
    let ti = tim.get_text_input(&seat, &qh, ());
    pump(&mut q, &mut app, "text-input enter", |s| s.entered);

    // The field becomes active: the input method hears about it, with the
    // text around the cursor and what kind of field it is.
    ti.enable();
    ti.set_surrounding_text("hello".into(), 5, 5);
    ti.set_text_change_cause(ChangeCause::Other);
    ti.set_content_type(ContentHint::Spellcheck, ContentPurpose::Normal);
    ti.set_cursor_rectangle(40, 60, 2, 18);
    ti.commit();
    q.roundtrip(&mut app).unwrap();
    pump(&mut imq, &mut ims, "activate", |s| s.active && s.im_done >= 1);
    assert_eq!(ims.surrounding, Some(("hello".into(), 5, 5)));
    assert_eq!(ims.cause, Some(u32::from(ChangeCause::Other)));
    assert_eq!(ims.content, Some((ContentHint::Spellcheck.bits(), u32::from(ContentPurpose::Normal))));

    // Its candidate popup: told where the cursor is, drawn under it.
    let popup_surface = im_compositor.create_surface(&iqh, ());
    let _popup = im.get_input_popup_surface(&popup_surface, &iqh, ());
    let pbuf = buffer(dir.path(), "popup", &im_shm, &iqh, 120, 40, 0xff);
    popup_surface.attach(Some(&pbuf), 0, 0);
    popup_surface.commit();
    pump(&mut imq, &mut ims, "text input rectangle", |s| s.rect.is_some());
    assert_eq!(ims.rect.map(|r| (r.2, r.3)), Some((2, 18)));
    let s = wait_until("popup placed", || {
        let s = c.call("ime.state", Value::Null).ok()?;
        (s["popups"].as_array()?.first()?["w"] == 120).then_some(s)
    });
    let win = c.call("window.list", Value::Null).unwrap();
    let geo =
        win.as_array().unwrap().iter().find(|w| w["app_id"] == "org.neontv.test.ime").unwrap()["geometry"].clone();
    let p = &s["popups"][0];
    let wx = geo["x"].as_f64().unwrap();
    let wy = geo["y"].as_f64().unwrap();
    assert_eq!(p["x"].as_f64().unwrap(), wx + 40.0, "{s} {geo}");
    assert_eq!(p["y"].as_f64().unwrap(), wy + 60.0 + 18.0, "{s} {geo}");
    assert_eq!(s["active"], true);
    assert_eq!(s["grab"], true);

    // Composing: the preedit shows in the field...
    im.set_preedit_string("ni".into(), 2, 2);
    im.commit(ims.im_done);
    imq.roundtrip(&mut ims).unwrap();
    pump(&mut q, &mut app, "preedit", |s| s.preedit.iter().any(|p| p.as_deref() == Some("ni")));
    assert_eq!(c.call("ime.state", Value::Null).unwrap()["preedit"], "ni");
    // ...then the chosen characters replace it (and a letter before it).
    im.delete_surrounding_text(1, 0);
    im.commit_string("你".into());
    im.commit(ims.im_done);
    imq.roundtrip(&mut ims).unwrap();
    pump(&mut q, &mut app, "commit", |s| s.committed.len() == 1 && s.deleted == 1);
    assert_eq!(app.committed, ["你"]);
    let s = c.call("ime.state", Value::Null).unwrap();
    assert_eq!((s["committed"].as_u64(), s["preedit"].as_str()), (Some(1), Some("")));

    // The field reports its new text: the input method follows.
    ti.set_surrounding_text("hell你".into(), 7, 7);
    ti.set_text_change_cause(ChangeCause::InputMethod);
    ti.commit();
    q.roundtrip(&mut app).unwrap();
    pump(&mut imq, &mut ims, "new surrounding", |s| s.surrounding.as_ref().is_some_and(|t| t.0 == "hell你"));
    assert_eq!(ims.cause, Some(u32::from(ChangeCause::InputMethod)));

    // Key presses go to the input method, not the application...
    app.keys.clear();
    c.call("compositor.key", json!({"codes": [30]})).unwrap();
    pump(&mut imq, &mut ims, "grabbed key", |s| s.grabbed == [30]);
    q.roundtrip(&mut app).unwrap();
    assert!(app.keys.is_empty(), "the application got {:?}", app.keys);
    // ...which passes the ones it does not want on through a virtual
    // keyboard with the same keymap.
    let vk = vkm.create_virtual_keyboard(&im_seat, &iqh, ());
    vk.keymap(1, keymap_fd.as_fd(), keymap_size);
    vk.key(0, 48, 1);
    vk.key(1, 48, 0);
    imq.roundtrip(&mut ims).unwrap();
    pump(&mut q, &mut app, "forwarded key", |s| s.keys == [48]);
    // Shell hotkeys still work: they come before the input method.

    // The field goes away: the input method is told, keys go straight to
    // the application again.
    ti.disable();
    ti.commit();
    q.roundtrip(&mut app).unwrap();
    pump(&mut imq, &mut ims, "deactivate", |s| !s.active);
    assert_eq!(c.call("ime.state", Value::Null).unwrap()["grab"], false);
    app.keys.clear();
    ims.grabbed.clear();
    c.call("compositor.key", json!({"codes": [31]})).unwrap();
    pump(&mut q, &mut app, "plain key", |s| s.keys.contains(&31));
    imq.roundtrip(&mut ims).unwrap();
    assert!(ims.grabbed.is_empty());

    // The input method quits; another can take its place.
    im.destroy();
    imq.roundtrip(&mut ims).unwrap();
    wait_until("disconnected", || (c.call("ime.state", Value::Null).ok()?["connected"] == false).then_some(()));
    ims.unavailable = false;
    let next = imm.get_input_method(&im_seat, &iqh, ());
    imq.roundtrip(&mut ims).unwrap();
    assert!(!ims.unavailable);
    assert_eq!(c.call("ime.state", Value::Null).unwrap()["connected"], true);
    next.destroy();
    drop(imq);
    drop(im_conn);
    drop(conn);
    drop(daemon);
}
