//! End-to-end: the test plays polkitd on a private D-Bus bus and calls the
//! agent; the password prompt shows in the headless compositor as a system
//! prompt and is answered over the bus (`polkit.*`); a fake
//! `polkit-agent-helper-1` checks the password.
//!
//! Needs `dbus-daemon` and the compositor binary next to this one (built
//! by `cargo test --workspace`); skipped otherwise.

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use zbus::zvariant::{OwnedValue, Value as ZValue};

struct Kill(Child);

impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn which(p: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|d| d.join(p)).find(|f| f.is_file()))
}

fn pixel(path: &Path, x: u32, y: u32) -> [u8; 3] {
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    let o = (y * info.width + x) as usize * 4;
    [buf[o], buf[o + 1], buf[o + 2]]
}

type Identities = Vec<(String, HashMap<String, OwnedValue>)>;

/// Call BeginAuthentication on a thread; the reply comes back on the channel.
fn begin(conn: &zbus::blocking::Connection, cookie: &str, uid: u32) -> std::sync::mpsc::Receiver<Result<(), String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let conn = conn.clone();
    let cookie = cookie.to_owned();
    std::thread::spawn(move || {
        let ids: Identities = vec![(
            "unix-user".into(),
            HashMap::from([("uid".to_owned(), OwnedValue::try_from(ZValue::from(uid)).unwrap())]),
        )];
        let r = conn
            .call_method(
                Some("org.neontv.TestAgent"),
                neontv_polkit::agent::AGENT_PATH,
                Some("org.freedesktop.PolicyKit1.AuthenticationAgent"),
                "BeginAuthentication",
                &(
                    "org.neontv.test.install",
                    "Install a package",
                    "package-x-generic",
                    HashMap::<String, String>::new(),
                    cookie.as_str(),
                    ids,
                ),
            )
            .map(|_| ())
            .map_err(|e| e.to_string());
        let _ = tx.send(r);
    });
    rx
}

#[test]
fn agent_end_to_end() {
    let agent_bin = PathBuf::from(env!("CARGO_BIN_EXE_neontv-polkit"));
    let bin_dir = agent_bin.parent().unwrap().to_path_buf();
    let comp_bin = bin_dir.join("neontv-compositor");
    let Some(dbus_daemon) = which("dbus-daemon") else {
        eprintln!("skipping: dbus-daemon not installed");
        return;
    };
    if !comp_bin.is_file() {
        eprintln!("skipping: {} not built (run cargo test --workspace)", comp_bin.display());
        return;
    }
    let me = neontv_polkit::users::my_uid().unwrap();
    let my_name = neontv_polkit::users::Accounts::load().user_name(me).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();

    // A private bus.
    let mut bus = Kill(
        Command::new(dbus_daemon)
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut address = String::new();
    BufReader::new(bus.0.stdout.take().unwrap()).read_line(&mut address).unwrap();
    let address = address.trim().to_owned();

    // A fake helper: the right password is "<user>-pw".
    let helper = dir.path().join("helper");
    std::fs::write(
        &helper,
        "#!/bin/sh\nread cookie\necho \"PAM_TEXT_INFO cookie $cookie\"\necho \"PAM_PROMPT_ECHO_OFF Password: \"\nread pw\nif [ \"$pw\" = \"$1-pw\" ]; then echo SUCCESS; else echo FAILURE; fi\n",
    )
    .unwrap();
    std::fs::set_permissions(&helper, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    let file = dir.path().join("neontv.toml");
    std::fs::write(&file, "[session]\nautostart = []\n").unwrap();
    let sock = runtime.join("neontv.sock");
    let daemon = DaemonHandle::spawn(Options {
        sources: Sources::isolated(file),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("data/neontv")),
    })
    .unwrap();
    let wl_name = format!("neontv-polkit-test-{}", std::process::id());
    let env = |c: &mut Command| {
        c.env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_CACHE_HOME", dir.path().join("cache"))
            .env("XDG_DATA_HOME", dir.path().join("data"))
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .env("NEONTV_SOCKET", &sock)
            .env("NEONTV_LOG", "warn")
            .stdout(Stdio::null());
    };
    let mut comp = Command::new(&comp_bin);
    comp.args(["--backend", "headless", "--size", "1280x720", "--socket-name", &wl_name, "--ipc-socket"]).arg(&sock);
    env(&mut comp);
    let _comp = Kill(comp.spawn().unwrap());
    let mut c = Client::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(10))).unwrap();
    wait_until("compositor provider", || c.call("grid.state", Value::Null).ok());

    let mut agent = Command::new(&agent_bin);
    agent
        .args(["--session-bus", "--no-register", "--name", "org.neontv.TestAgent"])
        .env("DBUS_SESSION_BUS_ADDRESS", &address)
        .env("NEONTV_POLKIT_HELPER", &helper)
        .env("WAYLAND_DISPLAY", &wl_name)
        .env("SLINT_BACKEND", "winit-software");
    env(&mut agent);
    let _agent = Kill(agent.spawn().unwrap());

    let conn = zbus::blocking::connection::Builder::address(address.as_str()).unwrap().build().unwrap();
    let dbus = zbus::blocking::fdo::DBusProxy::new(&conn).unwrap();
    wait_until("agent on the bus", || {
        dbus.name_has_owner("org.neontv.TestAgent".try_into().unwrap()).ok().filter(|b| *b)
    });

    // ── A request: the prompt shows as a system prompt over the grid.
    let reply = begin(&conn, "cookie-1", me);
    let win = wait_until("prompt window", || {
        let w = c.call("window.list", Value::Null).ok()?;
        w.as_array()?.iter().find(|w| w["app_id"] == neontv_polkit::prompt::APP_ID).cloned()
    });
    assert!(win["channel"].is_null(), "prompts don't take a channel: {win}");
    let state = wait_until("password question", || {
        let s = c.call("polkit.state", Value::Null).ok()?;
        (s["ready"] == true).then_some(s)
    });
    assert_eq!(state["action"], "org.neontv.test.install");
    assert_eq!(state["message"], "Install a package");
    assert_eq!(state["identity"], my_name.as_str());
    assert_eq!(state["prompt"], "Password:");
    assert_eq!(state["echo"], false);
    assert_eq!(state["info"], "cookie cookie-1", "the helper got the cookie");

    // The screen is dimmed around the prompt, which sits in the middle.
    std::thread::sleep(Duration::from_millis(400));
    let shot = dir.path().join("prompt.png");
    c.call("compositor.screenshot", json!({"path": shot})).unwrap();
    let corner = pixel(&shot, 5, 5);
    let centre = pixel(&shot, 640, 360);
    assert!(corner.iter().all(|v| *v < 40), "dimmed corner: {corner:?}");
    assert_ne!(centre, corner, "the prompt is drawn");

    // The shell takes no clicks while the prompt is up.
    let tile = c.call("grid.state", Value::Null).unwrap()["tiles"][0]["rect"].clone();
    let (tx, ty) = (tile["x"].as_f64().unwrap() + 8.0, tile["y"].as_f64().unwrap() + 8.0);
    c.call("compositor.click", json!({"x": tx, "y": ty})).unwrap();
    c.call("compositor.click", json!({"x": tx, "y": ty})).unwrap();
    assert_eq!(c.call("grid.state", Value::Null).unwrap()["view"]["view"], "grid");

    // A wrong password: try again.
    c.call("polkit.respond", json!({"text": "nope"})).unwrap();
    let state = wait_until("failure shown", || {
        let s = c.call("polkit.state", Value::Null).ok()?;
        (s["ready"] == true && s["error"] != "").then_some(s)
    });
    assert!(state["error"].as_str().unwrap().contains("Try again"));
    assert!(reply.try_recv().is_err(), "still waiting");

    // The right one: the call returns and the prompt goes away.
    c.call("polkit.respond", json!({"text": format!("{my_name}-pw")})).unwrap();
    let r = reply.recv_timeout(Duration::from_secs(10)).expect("a reply");
    assert_eq!(r, Ok(()));
    wait_until("prompt closed", || {
        let w = c.call("window.list", Value::Null).ok()?;
        (!w.as_array()?.iter().any(|w| w["app_id"] == neontv_polkit::prompt::APP_ID)).then_some(())
    });
    let shot = dir.path().join("after.png");
    c.call("compositor.screenshot", json!({"path": shot})).unwrap();
    assert!(pixel(&shot, 5, 5).iter().any(|v| *v >= 5) || pixel(&shot, 640, 700) != corner, "no longer dimmed");

    // ── polkitd cancels a request.
    let reply = begin(&conn, "cookie-2", me);
    wait_until("second prompt", || c.call("polkit.state", Value::Null).ok().filter(|s| s["ready"] == true));
    conn.call_method(
        Some("org.neontv.TestAgent"),
        neontv_polkit::agent::AGENT_PATH,
        Some("org.freedesktop.PolicyKit1.AuthenticationAgent"),
        "CancelAuthentication",
        &("cookie-2"),
    )
    .unwrap();
    let r = reply.recv_timeout(Duration::from_secs(10)).expect("a reply");
    assert!(r.unwrap_err().contains("org.freedesktop.PolicyKit1.Error.Cancelled"));

    // ── The user cancels.
    let reply = begin(&conn, "cookie-3", me);
    wait_until("third prompt", || c.call("polkit.state", Value::Null).ok().filter(|s| s["ready"] == true));
    let _ = c.call("polkit.cancel", Value::Null);
    let r = reply.recv_timeout(Duration::from_secs(10)).expect("a reply");
    assert!(r.unwrap_err().contains("Cancelled"));

    drop(daemon);
}
