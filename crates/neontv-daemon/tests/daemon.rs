//! End-to-end tests: a real daemon on a temporary socket, driven through the
//! client library.

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::proto::{Id, code};
use neontv_ipc::{Client, Error, Inbound};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct Env {
    dir: tempfile::TempDir,
    daemon: Option<DaemonHandle>,
}

impl Env {
    fn start(config: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("neontv.toml");
        std::fs::write(&file, config).unwrap();
        let opts = Options {
            sources: Sources::isolated(file),
            socket: Some(dir.path().join("run/neontv.sock")),
            watch: Some(true),
            init_logging: false,
            pack_root: Some(dir.path().join("packs")),
        };
        let daemon = DaemonHandle::spawn(opts).unwrap();
        Self { dir, daemon: Some(daemon) }
    }

    fn file(&self) -> PathBuf {
        self.dir.path().join("neontv.toml")
    }

    fn client(&self) -> Client {
        let c = Client::connect(self.daemon.as_ref().unwrap().socket()).unwrap();
        c.set_timeout(Some(Duration::from_secs(10))).unwrap();
        c
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        if let Some(d) = self.daemon.take() {
            d.stop().unwrap();
        }
    }
}

fn rpc_code(r: Result<Value, Error>) -> i64 {
    match r {
        Err(Error::Rpc(e)) => e.code,
        other => panic!("expected an RPC error, got {other:?}"),
    }
}

/// Wait for an event on `topic`, skipping others.
fn wait_for(c: &mut Client, topic: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < deadline, "timed out waiting for {topic}");
        let ev = c.next_event().unwrap();
        if ev.topic == topic {
            return ev.data;
        }
    }
}

#[test]
fn basics() {
    let env = Env::start("");
    let mut c = env.client();
    assert_eq!(c.call("neontv.ping", Value::Null).unwrap(), json!("pong"));
    let hello = c.hello("test-suite").unwrap();
    assert_eq!(hello["server"], "neontvd");
    assert_eq!(hello["mode"], "classic");
    let methods = c.call("neontv.methods", Value::Null).unwrap();
    assert!(methods["daemon"].as_array().unwrap().iter().any(|m| m == "pkg.install"));
    let stats = c.call("neontv.stats", Value::Null).unwrap();
    assert_eq!(stats["clients"][0]["name"], "test-suite");
    assert_eq!(rpc_code(c.call("nope.method", Value::Null)), code::PROVIDER_UNAVAILABLE);
    assert_eq!(rpc_code(c.call("config.nope", Value::Null)), code::METHOD_NOT_FOUND);
    assert_eq!(rpc_code(c.call("config.get", json!({"path": "grid..x"}))), code::INVALID_PARAMS);
}

#[test]
fn raw_protocol_errors_and_batches() {
    let env = Env::start("");
    let mut c = env.client();
    c.send_raw("{not json").unwrap();
    let v: Value = serde_json::from_str(&c.read_raw().unwrap()).unwrap();
    assert_eq!(v["error"]["code"], code::PARSE_ERROR);
    assert_eq!(v["id"], Value::Null);

    c.send_raw(r#"[{"jsonrpc":"2.0","id":1,"method":"neontv.ping"},{"jsonrpc":"2.0","method":"neontv.ping"},{"jsonrpc":"2.0","id":"b","method":"mode.get"}]"#).unwrap();
    let v: Value = serde_json::from_str(&c.read_raw().unwrap()).unwrap();
    let arr = v.as_array().unwrap();
    assert_eq!(arr.len(), 2, "notifications get no reply");
    assert_eq!(arr[0]["result"], "pong");
    assert_eq!(arr[1]["result"]["mode"], "classic");
}

#[test]
fn live_config_and_filtered_events() {
    let env = Env::start("[grid]\ncolumns = 4\n");
    let mut sub = env.client();
    sub.subscribe(&["config.changed"], &["grid"]).unwrap();
    let mut all = env.client();
    all.subscribe(&["config.changed", "mode.changed", "theme.changed"], &[]).unwrap();
    let mut c = env.client();

    let r = c.call("config.set", json!({"path": "grid.columns", "value": 5})).unwrap();
    assert_eq!(r["changes"][0]["path"], "grid.columns");
    let ev = wait_for(&mut sub, "config.changed");
    assert_eq!(ev["changes"][0]["new"], 5);
    assert_eq!(ev["source"], "ipc");
    assert_eq!(c.call("config.get", json!({"path": "grid.columns"})).unwrap(), json!(5));

    // A theme change reaches the unfiltered subscriber but not the grid one.
    c.call("config.set", json!({"path": "theme.overrides.accent", "value": "#00ff00"})).unwrap();
    assert_eq!(wait_for(&mut all, "theme.changed")["overrides"]["accent"], "#00ff00");
    c.call("config.set", json!({"path": "grid.rows", "value": 2})).unwrap();
    let ev = wait_for(&mut sub, "config.changed");
    assert_eq!(ev["changes"][0]["path"], "grid.rows", "the theme change was filtered out");

    // Validation failures do not apply.
    assert_eq!(rpc_code(c.call("config.set", json!({"path": "grid.columns", "value": "lots"}))), code::CONFIG_INVALID);
    assert_eq!(rpc_code(c.call("config.set", json!({"path": "grid.nope", "value": 1}))), code::UNKNOWN_PATH);
    assert_eq!(c.call("config.get", json!({"path": "grid.columns"})).unwrap(), json!(5));

    // Modes.
    let r = c.call("mode.set", json!({"mode": "barebones"})).unwrap();
    assert_eq!(r["mode"], "barebones");
    let ev = wait_for(&mut all, "mode.changed");
    assert_eq!((ev["from"].as_str(), ev["to"].as_str()), (Some("classic"), Some("barebones")));
    assert_eq!(c.call("config.get", json!({"path": "animation.enabled"})).unwrap(), json!(false));
    assert_eq!(rpc_code(c.call("mode.set", json!({"mode": "nope"}))), code::UNKNOWN_MODE);
    c.call("mode.cycle", json!({"delta": 1})).unwrap();
    assert_eq!(c.call("mode.get", Value::Null).unwrap()["mode"], "advanced");

    // Atomic batches.
    let bad = json!({"ops": [
        {"op": "set", "path": "grid.gap", "value": 3.0},
        {"op": "set", "path": "grid.rows", "value": 0}
    ]});
    assert_eq!(rpc_code(c.call("config.apply", bad)), code::CONFIG_INVALID);
    assert_eq!(c.call("config.get", json!({"path": "grid.gap"})).unwrap(), json!(18.0));
    c.call("config.reset", Value::Null).unwrap();
    assert_eq!(c.call("config.get", json!({"path": "grid.columns"})).unwrap(), json!(4));
}

#[test]
fn hot_reload_from_disk() {
    let env = Env::start("[grid]\ncolumns = 4\n");
    let mut sub = env.client();
    sub.subscribe(&["config"], &[]).unwrap();
    let mut c = env.client();

    std::fs::write(env.file(), "[grid]\ncolumns = 6\n").unwrap();
    let ev = wait_for(&mut sub, "config.changed");
    assert_eq!(ev["source"], "file");
    assert_eq!(ev["changes"][0]["new"], 6);
    assert_eq!(c.call("config.get", json!({"path": "grid.columns"})).unwrap(), json!(6));

    // A broken edit is rejected and the running config is kept.
    std::fs::write(env.file(), "[grid]\ncolumns = 0\n").unwrap();
    let err = wait_for(&mut sub, "config.error");
    assert!(err["message"].as_str().unwrap().contains("grid.columns"), "{err}");
    assert_eq!(c.call("config.get", json!({"path": "grid.columns"})).unwrap(), json!(6));

    // Atomic rename (how many editors save) is picked up too.
    let tmp = env.dir.path().join("neontv.toml.tmp");
    std::fs::write(&tmp, "[grid]\ncolumns = 7\n").unwrap();
    std::fs::rename(&tmp, env.file()).unwrap();
    let ev = wait_for(&mut sub, "config.changed");
    assert_eq!(ev["changes"][0]["new"], 7);

    // conf.d drop-ins, including a directory created after start-up.
    let conf_d = env.dir.path().join("conf.d");
    std::fs::create_dir(&conf_d).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(conf_d.join("50-rows.toml"), "[grid]\nrows = 2\n").unwrap();
    loop {
        let ev = wait_for(&mut sub, "config.changed");
        if ev["changes"].as_array().unwrap().iter().any(|ch| ch["path"] == "grid.rows") {
            break;
        }
    }
}

#[test]
fn save_persists_with_comments() {
    let env = Env::start("# my settings\n[grid]\ncolumns = 4\n");
    let mut c = env.client();
    c.call("config.set", json!({"path": "grid.rows", "value": 2, "persist": true})).unwrap();
    c.call("config.set", json!({"path": "theme.overrides.accent", "value": "#ff2bd6"})).unwrap();
    let r = c.call("config.save", Value::Null).unwrap();
    assert!(r["written"].as_array().unwrap().iter().any(|p| p == "theme.overrides.accent"));
    let text = std::fs::read_to_string(env.file()).unwrap();
    assert!(text.contains("# my settings"));
    assert!(text.contains("rows = 2"));
    assert!(text.contains("accent = \"#ff2bd6\""));
    assert!(
        c.call("config.get", json!({"path": "theme.overrides.accent", "layer": "runtime"}))
            .map_err(|e| e.to_string())
            .is_err()
    );
}

#[test]
fn provider_routing() {
    let env = Env::start("[ipc]\nprovider_timeout_ms = 300\n");
    let mut provider = env.client();
    provider.call("provider.register", json!({"namespace": "grid"})).unwrap();
    assert_eq!(rpc_code(provider.call("provider.register", json!({"namespace": "config"}))), code::FORBIDDEN);
    let mut other = env.client();
    assert_eq!(rpc_code(other.call("provider.register", json!({"namespace": "grid"}))), code::FORBIDDEN);

    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let Inbound::Call(req) = provider.next_inbound().unwrap() else { panic!("expected a call") };
            assert_eq!(req.method, "grid.page");
            if req.params()["delta"] == 1 {
                provider.respond(req.id.clone().unwrap(), Ok(json!({"page": 2}))).unwrap();
            }
            // delta 99: no answer, the caller should time out.
        }
        provider
    });
    assert_eq!(other.call("grid.page", json!({"delta": 1})).unwrap(), json!({"page": 2}));
    assert_eq!(rpc_code(other.call("grid.page", json!({"delta": 99}))), code::PROVIDER_TIMEOUT);
    let provider = server.join().unwrap();
    drop(provider);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(rpc_code(other.call("grid.page", json!({"delta": 1}))), code::PROVIDER_UNAVAILABLE);
}

#[test]
fn client_events_and_reserved_topics() {
    let env = Env::start("");
    let mut sub = env.client();
    sub.subscribe(&["compositor.*"], &[]).unwrap();
    let mut c = env.client();
    c.call("events.emit", json!({"topic": "compositor.frame", "data": {"ms": 6.9}})).unwrap();
    assert_eq!(wait_for(&mut sub, "compositor.frame")["ms"], 6.9);
    assert_eq!(rpc_code(c.call("events.emit", json!({"topic": "config.changed"}))), code::FORBIDDEN);
}

#[test]
fn traffic_logging_follows_mode() {
    let env = Env::start("");
    let mut sub = env.client();
    sub.subscribe(&["ipc.traffic"], &[]).unwrap();
    let mut c = env.client();
    c.call("mode.set", json!({"mode": "expert"})).unwrap(); // expert turns on ipc.log_traffic
    c.call("neontv.ping", Value::Null).unwrap();
    loop {
        let ev = wait_for(&mut sub, "ipc.traffic");
        if ev["method"] == "neontv.ping" && ev["dir"] == "in" {
            break;
        }
    }
}

#[test]
fn package_jobs_with_fake_backend() {
    let env = Env::start("[store]\nbackends = [\"fake\"]\n");
    let mut sub = env.client();
    sub.subscribe(&["pkg.job"], &[]).unwrap();
    let mut c = env.client();

    let backends = c.call("pkg.backends", Value::Null).unwrap();
    assert_eq!(backends[0]["id"], "fake");
    let found = c.call("pkg.search", json!({"query": "emulator"})).unwrap();
    assert_eq!(found["results"][0]["id"], "fake:retro-emu");
    assert_eq!(found["results"][0]["category"], "Emulators");
    let info = c.call("pkg.info", json!({"id": "fake:retro-emu"})).unwrap();
    assert_eq!(info["licenses"][0], "MIT");

    let dry = c.call("pkg.install", json!({"packages": ["fake:retro-emu"], "dry_run": true})).unwrap();
    assert_eq!(dry["plans"][0]["argv"][0], "sh");

    let r = c.call("pkg.install", json!({"packages": ["fake:retro-emu", "fake:space-blaster"]})).unwrap();
    let job = r["jobs"][0]["job"].as_u64().unwrap();
    let mut saw_progress = false;
    let outcome = loop {
        let ev = sub.next_event().unwrap();
        assert_eq!(ev.data["job"].as_u64(), Some(job));
        match ev.topic.as_str() {
            "pkg.job.progress" if ev.data["stage"] == "installing" => saw_progress = true,
            "pkg.job.finished" => break ev.data["outcome"].clone(),
            _ => {}
        }
    };
    assert!(saw_progress);
    assert_eq!(outcome["success"], true);
    let detail = c.call("pkg.jobs", json!({"job": job})).unwrap();
    assert_eq!(detail["state"], "succeeded");
    assert!(detail["log"].as_array().unwrap().iter().any(|l| l == "installing space-blaster..."));

    let r = c.call("pkg.install", json!({"packages": ["fake:always-fails"]})).unwrap();
    let job = r["jobs"][0]["job"].as_u64().unwrap();
    let outcome = loop {
        let ev = wait_for(&mut sub, "pkg.job.finished");
        if ev["job"].as_u64() == Some(job) {
            break ev["outcome"].clone();
        }
    };
    assert_eq!(outcome["success"], false);

    assert_eq!(rpc_code(c.call("pkg.install", json!({"packages": ["nobackend"]}))), code::INVALID_PARAMS);
    assert_eq!(rpc_code(c.call("pkg.install", json!({"packages": ["aur:paru"]}))), code::PKG_BACKEND_UNAVAILABLE);
}

#[test]
fn spawn_and_exit_events() {
    let env = Env::start("");
    let mut sub = env.client();
    sub.subscribe(&["process.exited"], &[]).unwrap();
    let mut c = env.client();
    let r = c.call("process.spawn", json!({"cmd": ["sh", "-c", "exit 3"]})).unwrap();
    let pid = r["pid"].as_u64().unwrap();
    let ev = wait_for(&mut sub, "process.exited");
    assert_eq!(ev["pid"].as_u64(), Some(pid));
    assert_eq!(ev["code"], 3);
    assert_eq!(rpc_code(c.call("process.spawn", json!({"cmd": []}))), code::INVALID_PARAMS);
}

#[test]
fn socket_moves_live() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("a/neontv.sock");
    let second = dir.path().join("b/neontv.sock");
    let file = dir.path().join("neontv.toml");
    std::fs::write(&file, format!("[ipc]\nsocket_path = {:?}\n", first.display().to_string())).unwrap();
    let opts = Options {
        sources: Sources::isolated(file),
        socket: None,
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("packs")),
    };
    let daemon = DaemonHandle::spawn(opts).unwrap();
    assert_eq!(daemon.socket(), first.as_path());

    let mut c = Client::connect(&first).unwrap();
    c.call("config.set", json!({"path": "ipc.socket_path", "value": second})).unwrap();
    assert!(!first.exists(), "old socket removed");
    let mut moved = Client::connect(&second).unwrap();
    assert_eq!(moved.call("neontv.ping", Value::Null).unwrap(), json!("pong"));
    // Existing connections survive the move.
    assert_eq!(c.call("neontv.ping", Value::Null).unwrap(), json!("pong"));

    assert_eq!(neontv_daemon::resolve_socket(Some(&PathBuf::from("/x.sock")), "/y.sock"), PathBuf::from("/x.sock"));
    drop(daemon);
    assert!(!second.exists(), "socket removed on shutdown");
    let _ = Id::Num(0);
}

#[test]
fn theme_and_icon_packs() {
    let env = Env::start("");
    let mut c = env.client();
    let themes = c.call("theme.list", Value::Null).unwrap();
    let default = themes.as_array().unwrap().iter().find(|t| t["id"] == "neon-default").unwrap().clone();
    assert_eq!(default["active"], true);
    assert_eq!(default["builtin"], true);
    assert_eq!(rpc_code(c.call("theme.set", json!({"pack": "no-such-theme"}))), code::NOT_FOUND);
    let icons = c.call("icons.list", Value::Null).unwrap();
    assert!(icons.as_array().unwrap().iter().any(|i| i["id"] == "neon-default"));

    // Install a theme from a directory and activate it.
    let src = env.dir.path().join("retro");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("theme.toml"), "[theme]\nname = \"Retro\"\n[palette]\naccent = \"#00ff00\"\n").unwrap();
    let mut sub = env.client();
    sub.subscribe(&["theme.changed"], &[]).unwrap();
    let r = c.call("theme.install", json!({"path": src, "activate": true})).unwrap();
    assert_eq!(r["installed"]["id"], "retro");
    assert_eq!(wait_for(&mut sub, "theme.changed")["pack"], "retro");
    assert_eq!(c.call("theme.get", Value::Null).unwrap()["pack"], "retro");
    assert_eq!(rpc_code(c.call("theme.install", json!({"path": "/nonexistent.tar.gz"}))), code::IO_ERROR);
}
