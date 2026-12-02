//! End-to-end: neontvd (scripted `fake` package backend) + the headless
//! compositor + the Store, started by opening its channel. Searches,
//! installs with live progress, and checks the Store window is what the
//! compositor shows.
//!
//! The compositor binary is taken from the same target directory; the test
//! is skipped when it has not been built (`cargo test --workspace` builds
//! it).

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Kill(Child);

impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn pixel(path: &Path, x: u32, y: u32) -> [u8; 4] {
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    let o = (y * info.width + x) as usize * 4;
    [buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]
}

#[test]
fn store_end_to_end() {
    let store_bin = PathBuf::from(env!("CARGO_BIN_EXE_neontv-store"));
    let bin_dir = store_bin.parent().unwrap().to_path_buf();
    let comp_bin = bin_dir.join("neontv-compositor");
    if !comp_bin.is_file() {
        eprintln!("skipping: {} not built (run cargo test --workspace)", comp_bin.display());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    let file = dir.path().join("neontv.toml");
    std::fs::write(&file, "[store]\nbackends = [\"fake\"]\n\n[session]\nautostart = []\n").unwrap();
    let sock = runtime.join("neontv.sock");
    let daemon = DaemonHandle::spawn(Options {
        sources: Sources::isolated(file),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("data/neontv")),
    })
    .unwrap();

    let path = std::env::join_paths(
        std::iter::once(bin_dir.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap();
    let wl_name = format!("neontv-store-test-{}", std::process::id());
    let _comp = Kill(
        Command::new(&comp_bin)
            .args(["--backend", "headless", "--size", "1280x720", "--socket-name", &wl_name, "--ipc-socket"])
            .arg(&sock)
            .env("PATH", path)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_CACHE_HOME", dir.path().join("cache"))
            .env("XDG_DATA_HOME", dir.path().join("data"))
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            // The headless compositor shares memory buffers only.
            .env("SLINT_BACKEND", "winit-software")
            .env("NEONTV_LOG", "warn")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut c = Client::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(10))).unwrap();
    wait_until("compositor provider", || c.call("grid.state", Value::Null).ok());

    // Opening the Store channel starts neontv-store; its window lands there.
    c.call("channel.open", json!({"channel": "store"})).unwrap();
    let win = wait_until("store window", || {
        let w = c.call("window.list", Value::Null).ok()?;
        w.as_array()?.iter().find(|w| w["app_id"] == "org.neontv.Store").cloned()
    });
    assert_eq!(win["channel"], "store");
    let state = wait_until("store connected", || {
        let s = c.call("store.state", Value::Null).ok()?;
        (s["connected"] == true && !s["categories"].as_array()?.is_empty()).then_some(s)
    });
    assert_eq!(state["tab"], "discover");
    assert!(state["categories"].as_array().unwrap().iter().any(|c| c == "Emulators"));

    // Search.
    c.call("store.search", json!({"query": "e"})).unwrap();
    let state = wait_until("results", || {
        let s = c.call("store.state", Value::Null).ok()?;
        (s["results"].as_u64()? == 5).then_some(s)
    });
    let installed: Vec<&str> = state["packages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["installed"] == true)
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert_eq!(installed, ["fake:neon-hello"]);

    // Category filter (keyword search when nothing is typed).
    c.call("store.search", json!({"query": "", "category": "Games"})).unwrap();
    wait_until("games", || {
        let s = c.call("store.state", Value::Null).ok()?;
        let ids: Vec<&str> = s["packages"].as_array()?.iter().filter_map(|p| p["id"].as_str()).collect();
        (ids == ["fake:space-blaster"]).then_some(())
    });

    // Install: the job is followed to completion.
    let r = c.call("store.install", json!({"id": "fake:space-blaster"})).unwrap();
    assert_eq!(r["review_open"], false, "only AUR packages need a review");
    wait_until("job finished", || {
        let s = c.call("store.state", Value::Null).ok()?;
        s["jobs"]
            .as_array()?
            .iter()
            .find(|j| j["title"] == "Install space-blaster" && j["state"] == "succeeded")
            .cloned()
    });

    // Details and confirmation-before-removal.
    c.call("store.search", json!({"query": "hello", "category": ""})).unwrap();
    wait_until("hello", || (c.call("store.state", Value::Null).ok()?["results"].as_u64()? == 1).then_some(()));
    let s = c.call("store.remove", json!({"id": "fake:neon-hello"})).unwrap();
    assert_eq!((s["details"].as_str(), s["confirm_remove"].as_bool()), (Some("fake:neon-hello"), Some(true)));
    let s = c.call("store.close", Value::Null).unwrap();
    assert_eq!(s["details"], Value::Null);
    assert!(c.call("store.open", json!({"id": "fake:not-listed"})).is_err());

    // Tabs.
    c.call("store.tab", json!({"tab": "updates"})).unwrap();
    wait_until("updates", || {
        let s = c.call("store.state", Value::Null).ok()?;
        (s["tab"] == "updates" && s["results"].as_u64()? == 1 && s["packages"][0]["update_to"].is_string())
            .then_some(())
    });
    assert!(c.call("store.tab", json!({"tab": "nope"})).is_err());

    // The compositor shows the Store full screen: its themed background
    // (palette `background`, #07060d) fills the empty area under the cards.
    let png = dir.path().join("store.png");
    wait_until("store on screen", || {
        c.call("compositor.screenshot", json!({"path": png})).ok()?;
        (pixel(&png, 640, 620) == [7, 6, 13, 255]).then_some(())
    });

    c.call("session.exit", Value::Null).unwrap();
    drop(daemon);
}
