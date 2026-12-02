//! End-to-end: NeonBoard (memos, notices, activity, the calendar, system
//! notices from events) and NeonAvatar profiles, through neontvd, kept
//! across a restart.

use neontv_config::Sources;
use neontv_daemon::{DaemonHandle, Options};
use neontv_ipc::Client;
use neontv_ipc::proto::code;
use serde_json::{Value, json};
use std::time::Duration;

fn start(dir: &std::path::Path) -> DaemonHandle {
    let file = dir.join("neontv.toml");
    if !file.exists() {
        std::fs::write(&file, "").unwrap();
    }
    DaemonHandle::spawn(Options {
        sources: Sources::isolated(file),
        socket: Some(dir.join("run/neontv.sock")),
        watch: Some(false),
        init_logging: false,
        pack_root: Some(dir.join("data")),
    })
    .unwrap()
}

fn client(d: &DaemonHandle) -> Client {
    let c = Client::connect(d.socket()).unwrap();
    c.set_timeout(Some(Duration::from_secs(10))).unwrap();
    c
}

fn err_code(r: Result<Value, neontv_ipc::Error>) -> i64 {
    match r {
        Err(neontv_ipc::Error::Rpc(e)) => e.code,
        other => panic!("expected an error, got {other:?}"),
    }
}

fn next(c: &mut Client, topic: &str) -> Value {
    loop {
        let e = c.next_event().unwrap();
        if e.topic == topic {
            return e.data;
        }
    }
}

#[test]
fn board_and_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let today = neontv_assets::clock::today();
    {
        let d = start(dir.path());
        let mut c = client(&d);
        let mut ev = client(&d);
        ev.subscribe(&["board", "profile"], &[]).unwrap();

        // Profiles: the first is active; names are unique.
        let ada = c.call("profile.create", json!({"name": "Ada", "color": "#ff2bd6"})).unwrap();
        assert_eq!(ada["id"], "p1");
        assert_eq!(next(&mut ev, "profile.changed")["active"], "p1");
        let bo = c.call("profile.create", json!({"name": "Bo", "avatar": {"hair": 5}})).unwrap();
        assert_eq!(bo["avatar"]["hair"], 5);
        assert_eq!(err_code(c.call("profile.create", json!({"name": "ADA"}))), code::INVALID_PARAMS);
        assert_eq!(err_code(c.call("profile.select", json!({"id": "p9"}))), code::NOT_FOUND);
        c.call("profile.select", json!({"id": "p2"})).unwrap();
        let up = c.call("profile.update", json!({"id": "p2", "avatar": {"hair": 3, "glasses": 1}})).unwrap();
        assert_eq!((up["avatar"]["hair"].as_u64(), up["avatar"]["glasses"].as_u64()), (Some(3), Some(1)));
        let r = c.call("profile.random", json!({"seed": 4})).unwrap();
        assert_eq!(r, c.call("profile.random", json!({"seed": 4})).unwrap());

        // Memos and notices.
        let m = c.call("board.post", json!({"text": "Pizza night!", "color": "#ffd43b", "author": "p1"})).unwrap();
        assert_eq!(
            (m["kind"].as_str(), m["day"].as_str(), m["read"].as_bool()),
            (Some("memo"), Some(today.as_str()), Some(true))
        );
        let changed = next(&mut ev, "board.changed");
        assert_eq!((changed["action"].as_str(), changed["unread"].as_u64()), (Some("posted"), Some(0)));
        let n = c.call("board.notify", json!({"title": "Backup", "text": "Done", "app": "backup"})).unwrap();
        assert_eq!(n["read"], false);
        assert_eq!(next(&mut ev, "board.changed")["unread"], 1);
        c.call("board.post", json!({"text": "Dentist", "day": "2026-12-24"})).unwrap();
        assert_eq!(next(&mut ev, "board.changed")["day"], "2026-12-24");
        assert_eq!(err_code(c.call("board.post", json!({"text": " "}))), code::INVALID_PARAMS);
        assert_eq!(err_code(c.call("board.post", json!({"text": "x", "day": "2026-13-01"}))), code::INVALID_PARAMS);

        // A system notice from an event: how start-up went.
        c.call(
            "events.emit",
            json!({"topic": "boot.done", "data": {"ok": false, "summary": "Started with 1 warning.", "problems": ["Sound: off"], "duration_ms": 2500}}),
        )
        .unwrap();
        let posted = next(&mut ev, "board.changed");
        assert_eq!(posted["unread"], 2);
        // Clients cannot fake the board's own events.
        assert_eq!(err_code(c.call("events.emit", json!({"topic": "board.changed", "data": {}}))), code::FORBIDDEN);

        // Activity.
        c.call("board.track", json!({"app": "terminal", "label": "Terminal", "seconds": 90})).unwrap();
        c.call("board.track", json!({"app": "terminal", "seconds": 30})).unwrap();
        assert_eq!(err_code(c.call("board.track", json!({"seconds": 30}))), code::INVALID_PARAMS);

        let day = c.call("board.day", Value::Null).unwrap();
        assert_eq!(day["day"], today.as_str());
        let entries = day["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 3);
        let boot = entries.iter().find(|e| e["title"] == "NeonTV started").unwrap();
        assert_eq!(boot["text"], "Started with 1 warning. (2.5 s)\n• Sound: off");
        assert_eq!(day["activity"], json!([{"app": "terminal", "label": "Terminal", "seconds": 120}]));
        let month = c.call("board.month", json!({"month": "2026-12"})).unwrap();
        assert_eq!(month["days_in_month"], 31);
        assert!(month["days"].as_array().unwrap().iter().any(|d| d["day"] == "2026-12-24" && d["memos"] == 1));

        // Reading and deleting.
        assert_eq!(c.call("board.read", json!({"id": n["id"]})).unwrap()["unread"], 1);
        assert_eq!(c.call("board.read", json!({"all": true})).unwrap()["unread"], 0);
        c.call("board.delete", json!({"id": m["id"]})).unwrap();
        assert_eq!(err_code(c.call("board.delete", json!({"id": m["id"]}))), code::NOT_FOUND);
        drop(c);
        drop(ev);
        d.stop().unwrap();
    }

    // Everything is still there after a restart.
    let d = start(dir.path());
    let mut c = client(&d);
    let state = c.call("board.state", Value::Null).unwrap();
    assert_eq!(state["unread"], 0);
    assert_eq!(state["today"]["entries"].as_array().unwrap().len(), 2);
    assert_eq!(state["today"]["active_s"], 120);
    let p = c.call("profile.list", Value::Null).unwrap();
    assert_eq!(p["active"], "p2");
    assert_eq!(p["profiles"][1]["avatar"]["glasses"], 1);
    c.call("profile.delete", json!({"id": "p2"})).unwrap();
    assert_eq!(c.call("profile.list", Value::Null).unwrap()["active"], "p1");
    drop(c);
    d.stop().unwrap();
}
