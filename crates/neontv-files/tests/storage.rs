//! End-to-end: the Storage channel in the headless compositor, driven over
//! the bus (`files.*`): browsing, new folders, copy and paste, rename, the
//! trash and restoring from it. Needs the compositor next to this binary
//! (built by `cargo test --workspace`); skipped otherwise.

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use serde_json::{Value, json};
use std::path::PathBuf;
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
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn names(s: &Value) -> Vec<String> {
    s["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_owned()).collect()
}

#[test]
fn storage_end_to_end() {
    let app_bin = PathBuf::from(env!("CARGO_BIN_EXE_neontv-files"));
    let bin_dir = app_bin.parent().unwrap().to_path_buf();
    let comp_bin = bin_dir.join("neontv-compositor");
    if !comp_bin.is_file() {
        eprintln!("skipping: {} not built (run cargo test --workspace)", comp_bin.display());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("run");
    std::fs::create_dir_all(&runtime).unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join("music")).unwrap();
    std::fs::write(home.join("notes.txt"), "hello").unwrap();
    std::fs::write(home.join("music/song.ogg"), "ogg").unwrap();
    let data = dir.path().join("data");
    let file = dir.path().join("neontv.toml");
    std::fs::write(
        &file,
        format!(
            "[session]\nautostart = []\n\n[files]\nstart_dir = {:?}\nmount_removable = false\n",
            home.display().to_string()
        ),
    )
    .unwrap();
    let sock = runtime.join("neontv.sock");
    let daemon = DaemonHandle::spawn(Options {
        sources: Sources::isolated(file),
        socket: Some(sock.clone()),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(data.join("neontv")),
    })
    .unwrap();
    let path = std::env::join_paths(
        std::iter::once(bin_dir.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap();
    let wl_name = format!("neontv-storage-test-{}", std::process::id());
    let _comp = Kill(
        Command::new(&comp_bin)
            .args(["--backend", "headless", "--size", "1280x720", "--socket-name", &wl_name, "--ipc-socket"])
            .arg(&sock)
            .env("PATH", path)
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_CACHE_HOME", dir.path().join("cache"))
            .env("XDG_DATA_HOME", &data)
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .env("SLINT_BACKEND", "winit-software")
            .env("NEONTV_LOG", "warn")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut c = Client::connect(&sock).unwrap();
    c.set_timeout(Some(Duration::from_secs(10))).unwrap();
    wait_until("compositor provider", || c.call("grid.state", Value::Null).ok());

    // The Storage channel starts neontv-files in files.start_dir.
    c.call("channel.open", json!({"channel": "files"})).unwrap();
    let win = wait_until("storage window", || {
        let w = c.call("window.list", Value::Null).ok()?;
        w.as_array()?.iter().find(|w| w["app_id"] == "org.neontv.Files").cloned()
    });
    assert_eq!(win["channel"], "files");
    let s = wait_until("storage at the start folder", || {
        let s = c.call("files.state", Value::Null).ok()?;
        (s["connected"] == true && s["cwd"] == home.display().to_string()).then_some(s)
    });
    assert_eq!(names(&s), ["music", "notes.txt"], "folders first");
    assert!(c.call("files.go", json!({"path": "/no/such/folder"})).is_err());
    assert!(c.call("files.select", json!({"names": ["ghost"]})).is_err());
    assert!(c.call("files.run", json!({"action": "explode"})).is_err());

    // A new folder.
    c.call("files.run", json!({"action": "mkdir", "input": "Projects"})).unwrap();
    wait_until("folder made", || home.join("Projects").is_dir().then_some(()));
    wait_until("folder listed", || {
        names(&c.call("files.state", Value::Null).ok()?).contains(&"Projects".to_owned()).then_some(())
    });

    // Copy a file into it.
    c.call("files.select", json!({"names": ["notes.txt"]})).unwrap();
    let s = c.call("files.run", json!({"action": "copy"})).unwrap();
    assert_eq!(s["clipboard"]["cut"], false);
    c.call("files.go", json!({"path": home.join("Projects")})).unwrap();
    c.call("files.run", json!({"action": "paste"})).unwrap();
    wait_until("pasted", || (std::fs::read_to_string(home.join("Projects/notes.txt")).ok()? == "hello").then_some(()));
    assert!(home.join("notes.txt").is_file(), "a copy leaves the original");

    // Rename it.
    wait_until("listed in Projects", || {
        names(&c.call("files.state", Value::Null).ok()?).contains(&"notes.txt".to_owned()).then_some(())
    });
    c.call("files.select", json!({"names": ["notes.txt"]})).unwrap();
    c.call("files.run", json!({"action": "rename", "input": "todo.txt"})).unwrap();
    wait_until("renamed", || home.join("Projects/todo.txt").is_file().then_some(()));

    // Delete to the trash, then restore.
    c.call("files.run", json!({"action": "up"})).unwrap();
    wait_until("back home", || {
        (c.call("files.state", Value::Null).ok()?["cwd"] == home.display().to_string()).then_some(())
    });
    c.call("files.select", json!({"names": ["notes.txt"]})).unwrap();
    c.call("files.run", json!({"action": "delete"})).unwrap();
    wait_until("trashed", || {
        (!home.join("notes.txt").exists() && data.join("Trash/files/notes.txt").is_file()).then_some(())
    });
    let info = std::fs::read_to_string(data.join("Trash/info/notes.txt.trashinfo")).unwrap();
    assert!(info.contains(&format!("Path={}", home.join("notes.txt").display())), "{info}");

    let s = c.call("files.go", json!({"path": "trash:"})).unwrap();
    assert_eq!(s["in_trash"], true);
    let s = wait_until("trash listed", || {
        let s = c.call("files.state", Value::Null).ok()?;
        (!s["entries"].as_array()?.is_empty()).then_some(s)
    });
    assert_eq!(s["entries"][0]["name"], "notes.txt");
    c.call("files.select", json!({"names": ["notes.txt"]})).unwrap();
    c.call("files.run", json!({"action": "restore"})).unwrap();
    wait_until("restored", || (std::fs::read_to_string(home.join("notes.txt")).ok()? == "hello").then_some(()));
    assert!(!data.join("Trash/files/notes.txt").exists());
    drop(daemon);
}
