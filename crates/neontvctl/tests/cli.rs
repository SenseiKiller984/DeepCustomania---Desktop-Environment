//! Runs the real `neontvctl` binary against an in-process daemon.

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use std::process::{Command, Output};

fn daemon(config: &str) -> (tempfile::TempDir, DaemonHandle) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("neontv.toml");
    std::fs::write(&file, config).unwrap();
    let opts = Options {
        sources: Sources::isolated(file),
        socket: Some(dir.path().join("s.sock")),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.path().join("packs")),
    };
    let d = DaemonHandle::spawn(opts).unwrap();
    (dir, d)
}

fn ctl(d: &DaemonHandle, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_neontvctl")).arg("--socket").arg(d.socket()).args(args).output().unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn config_and_modes() {
    let (_dir, d) = daemon("");
    assert_eq!(stdout(&ctl(&d, &["ping"])).trim(), "pong");
    let o = ctl(&d, &["config", "set", "grid.columns", "5"]);
    assert!(o.status.success());
    assert_eq!(stdout(&o).trim(), "grid.columns: 4 → 5");
    assert_eq!(stdout(&ctl(&d, &["config", "get", "grid.columns"])).trim(), "5");
    // Plain strings need no JSON quoting.
    ctl(&d, &["config", "set", "theme.overrides.accent", "#00e5ff"]);
    assert_eq!(stdout(&ctl(&d, &["config", "get", "theme.overrides.accent"])).trim(), "#00e5ff");
    // Packs: listing, and unknown packs are refused.
    assert!(stdout(&ctl(&d, &["theme", "list"])).contains("* neon-default"));
    assert!(stdout(&ctl(&d, &["icon-pack", "list"])).contains("neon-default"));
    assert_eq!(ctl(&d, &["theme", "set", "no-such-theme"]).status.code(), Some(1));
    assert!(ctl(&d, &["icon-pack", "set", "neon-default"]).status.success());

    let bad = ctl(&d, &["config", "set", "grid.rows", "99"]);
    assert_eq!(bad.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("must be 1–12"));

    assert_eq!(stdout(&ctl(&d, &["mode", "set", "store"])).trim(), "store");
    assert!(stdout(&ctl(&d, &["mode", "list"])).contains("* store"));
    let keys = stdout(&ctl(&d, &["config", "keys", "grid.col"]));
    assert!(keys.starts_with("grid.columns"));
    let json = stdout(&ctl(&d, &["--json", "mode", "get"]));
    assert!(json.contains("\"mode\":\"store\""));
}

#[test]
fn package_flow() {
    let (_dir, d) = daemon("[store]\nbackends = [\"fake\"]\n");
    let s = stdout(&ctl(&d, &["pkg", "search", "chiptune"]));
    assert!(s.contains("fake:chiptune-player") && s.contains("Audio"), "{s}");
    let o = ctl(&d, &["pkg", "install", "fake:chiptune-player"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let progress = String::from_utf8_lossy(&o.stderr);
    assert!(progress.contains("Installing chiptune-player"), "{progress}");
    assert!(progress.contains("100%] Done"), "{progress}");
    let failed = ctl(&d, &["pkg", "install", "fake:always-fails"]);
    assert_eq!(failed.status.code(), Some(1));
    let jobs = stdout(&ctl(&d, &["pkg", "jobs"]));
    assert!(jobs.contains("succeeded") && jobs.contains("failed"), "{jobs}");
}

#[test]
fn unreachable_daemon_is_exit_code_2() {
    let o = Command::new(env!("CARGO_BIN_EXE_neontvctl"))
        .args(["--socket", "/nonexistent/neontv.sock", "ping"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
}
