//! The hub: owns all daemon state and processes every message in order on a
//! single task, so no locks are needed.

use crate::jobs::{JobState, Jobs};
use crate::logging::{self, LogHandle};
use crate::server::{self, Limits};
use crate::watch;
use neontv_assets::pack::Kind;
use neontv_config::docs;
use neontv_config::engine::{Op, Outcome};
use neontv_config::{ConfigEngine, ConfigError, ConfigPath, Layer, Scope, xdg};
use neontv_pkg::job::{self, JobEvent};
use neontv_pkg::{Backend, Operation, PkgError, Registry, split_id};
use neontv_proto::glob::{path_match, topic_match};
use neontv_proto::names::{self, method as m, topic};
use neontv_proto::{Event, Id, Incoming, Message, Request, Response, RpcError, code, encode, parse_incoming};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

pub type ConnId = u64;

/// Outbound queue of one connection.
#[derive(Debug)]
pub struct Outbox {
    tx: mpsc::UnboundedSender<Arc<[u8]>>,
    queued: Arc<AtomicUsize>,
    _kill: oneshot::Sender<()>,
}

impl Outbox {
    pub fn new(tx: mpsc::UnboundedSender<Arc<[u8]>>, queued: Arc<AtomicUsize>, kill: oneshot::Sender<()>) -> Self {
        Self { tx, queued, _kill: kill }
    }

    fn send(&self, bytes: Arc<[u8]>) -> bool {
        self.queued.fetch_add(1, Ordering::Relaxed);
        if self.tx.send(bytes).is_ok() {
            true
        } else {
            self.queued.fetch_sub(1, Ordering::Relaxed);
            false
        }
    }

    fn queued(&self) -> usize {
        self.queued.load(Ordering::Relaxed)
    }
}

/// Messages processed by the hub.
#[derive(Debug)]
pub enum HubMsg {
    Connected { conn: ConnId, outbox: Outbox, uid: u32, pid: Option<i32> },
    Line { conn: ConnId, line: Vec<u8> },
    TooLong { conn: ConnId },
    Disconnected { conn: ConnId },
    FilesChanged,
    Rewatch,
    ReloadDue { token: u64 },
    Reply { conn: ConnId, id: Id, method: String, result: Result<Value, RpcError> },
    Job { job: u64, event: JobEvent },
    RouteTimeout { route: String },
    ProcessExited { pid: u32, code: Option<i32> },
    Shutdown,
}

#[derive(Debug)]
struct Subscription {
    id: u64,
    topics: Vec<String>,
    paths: Vec<String>,
}

#[derive(Debug)]
struct Client {
    outbox: Outbox,
    uid: u32,
    pid: Option<i32>,
    name: String,
    subs: Vec<Subscription>,
    dropped: u64,
    connected_ms: u64,
}

#[derive(Debug)]
struct Route {
    caller: ConnId,
    caller_id: Id,
    provider: ConnId,
    method: String,
    timeout: JoinHandle<()>,
}

#[derive(Debug, Default)]
struct Stats {
    messages_in: u64,
    messages_out: u64,
    events: u64,
    events_dropped: u64,
}

/// Fixed start-up choices that override configuration.
#[derive(Clone, Debug, Default)]
pub struct Overrides {
    pub socket: Option<PathBuf>,
    pub watch: Option<bool>,
    /// Where packs are installed (and searched first); default `$XDG_DATA_HOME/neontv`.
    pub pack_root: Option<PathBuf>,
}

pub struct Hub {
    tx: mpsc::UnboundedSender<HubMsg>,
    engine: ConfigEngine,
    overrides: Overrides,
    clients: HashMap<ConnId, Client>,
    providers: BTreeMap<String, ConnId>,
    routes: HashMap<String, Route>,
    next_sub: u64,
    next_route: u64,
    seq: u64,
    stats: Stats,
    started: Instant,
    reload_token: u64,
    watcher: Option<JoinHandle<()>>,
    socket_path: PathBuf,
    accept: Option<JoinHandle<()>>,
    conn_ids: Arc<AtomicU64>,
    limits: Arc<Limits>,
    registry: Arc<Registry>,
    jobs: Jobs,
    log: Option<LogHandle>,
    /// NeonBoard's memos, notices and activity.
    board: crate::board::Board,
    /// NeonAvatar profiles.
    profiles: crate::profiles::Profiles,
    pub(crate) stopping: bool,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub")
            .field("socket", &self.socket_path)
            .field("clients", &self.clients.len())
            .finish_non_exhaustive()
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn params<T: DeserializeOwned>(req: &Request) -> Result<T, RpcError> {
    let v = match req.params() {
        Value::Null => json!({}),
        v => v.clone(),
    };
    serde_json::from_value(v).map_err(RpcError::invalid_params)
}

fn config_err(e: ConfigError) -> RpcError {
    match &e {
        ConfigError::BadPath(_) => RpcError::invalid_params(&e),
        ConfigError::UnknownPath(_) => RpcError::new(code::UNKNOWN_PATH, e.to_string()),
        ConfigError::UnknownMode(_) => RpcError::new(code::UNKNOWN_MODE, e.to_string()),
        ConfigError::Invalid(d) => {
            RpcError::new(code::CONFIG_INVALID, e.to_string()).with_data(json!({ "diagnostics": d }))
        }
        ConfigError::Persist(_) => RpcError::new(code::IO_ERROR, e.to_string()),
    }
}

fn pkg_err(e: PkgError) -> RpcError {
    let c = match &e {
        PkgError::Unavailable(_) => code::PKG_BACKEND_UNAVAILABLE,
        PkgError::NotFound(_) => code::NOT_FOUND,
        _ => code::PKG_ERROR,
    };
    RpcError::new(c, e.to_string())
}

fn parse_path(s: &str) -> Result<ConfigPath, RpcError> {
    s.parse().map_err(|e: neontv_config::path::PathError| RpcError::invalid_params(e))
}

/// Socket path from the CLI override, the config, `$NEONTV_SOCKET` or the runtime dir.
pub fn resolve_socket(cli: Option<&PathBuf>, configured: &str) -> PathBuf {
    if let Some(p) = cli {
        return p.clone();
    }
    if !configured.trim().is_empty() {
        return xdg::expand(configured.trim());
    }
    neontv_ipc::default_socket_path()
}

/// Methods implemented by the daemon itself.
pub const DAEMON_METHODS: &[&str] = &[
    m::HELLO,
    m::PING,
    m::VERSION,
    m::METHODS,
    m::STATS,
    m::SHUTDOWN,
    m::CONFIG_GET,
    m::CONFIG_SET,
    m::CONFIG_APPLY,
    m::CONFIG_RESET,
    m::CONFIG_RELOAD,
    m::CONFIG_SAVE,
    m::CONFIG_DUMP,
    m::CONFIG_SCHEMA,
    m::CONFIG_KEYS,
    m::CONFIG_FILES,
    m::CONFIG_DIAGNOSTICS,
    m::MODE_GET,
    m::MODE_SET,
    m::MODE_CYCLE,
    m::MODE_LIST,
    m::THEME_GET,
    m::THEME_SET,
    m::ICONS_GET,
    m::ICONS_SET,
    m::THEME_LIST,
    m::THEME_INSTALL,
    m::ICONS_LIST,
    m::ICONS_INSTALL,
    m::EVENTS_SUBSCRIBE,
    m::EVENTS_UNSUBSCRIBE,
    m::EVENTS_EMIT,
    m::EVENTS_TOPICS,
    m::PROVIDER_REGISTER,
    m::PROVIDER_UNREGISTER,
    m::PROVIDER_LIST,
    m::PROCESS_SPAWN,
    m::PKG_BACKENDS,
    m::PKG_CATEGORIES,
    m::PKG_SEARCH,
    m::PKG_INFO,
    m::PKG_REVIEW,
    m::PKG_INSTALLED,
    m::PKG_UPDATES,
    m::PKG_INSTALL,
    m::PKG_REMOVE,
    m::PKG_UPGRADE,
    m::PKG_JOBS,
    m::PKG_CANCEL,
    "board.state",
    "board.day",
    "board.month",
    "board.post",
    "board.notify",
    "board.read",
    "board.delete",
    "board.track",
    "profile.list",
    "profile.create",
    "profile.update",
    "profile.delete",
    "profile.select",
    "profile.random",
];

/// Topics the daemon emits.
pub const DAEMON_TOPICS: &[&str] = &[
    topic::CONFIG_CHANGED,
    topic::CONFIG_RELOADED,
    topic::CONFIG_ERROR,
    topic::MODE_CHANGED,
    topic::THEME_CHANGED,
    topic::ICONS_CHANGED,
    topic::CLIENT_CONNECTED,
    topic::CLIENT_DISCONNECTED,
    topic::PROVIDER_REGISTERED,
    topic::PROVIDER_UNREGISTERED,
    topic::IPC_TRAFFIC,
    topic::IPC_OVERFLOW,
    topic::PROCESS_EXITED,
    topic::PKG_JOB_QUEUED,
    topic::PKG_JOB_STARTED,
    topic::PKG_JOB_PROGRESS,
    topic::PKG_JOB_LOG,
    topic::PKG_JOB_FINISHED,
    "board.changed",
    "profile.changed",
];

enum Dispatch {
    Done(Result<Value, RpcError>),
    /// The response will be sent later (provider route or blocking work).
    Deferred,
}

impl From<Result<Value, RpcError>> for Dispatch {
    fn from(r: Result<Value, RpcError>) -> Self {
        Dispatch::Done(r)
    }
}

impl Hub {
    pub fn new(
        tx: mpsc::UnboundedSender<HubMsg>,
        engine: ConfigEngine,
        overrides: Overrides,
        log: Option<LogHandle>,
    ) -> std::io::Result<Self> {
        let cfg = engine.config().clone();
        let socket_path = resolve_socket(overrides.socket.as_ref(), &cfg.ipc.socket_path);
        let listener = server::bind(&socket_path)?;
        let limits = Arc::new(Limits { max_line: AtomicUsize::new(cfg.ipc.max_message_bytes as usize) });
        let conn_ids = Arc::new(AtomicU64::new(1));
        let accept = server::spawn_accept(listener, tx.clone(), conn_ids.clone(), limits.clone());
        let registry = Arc::new(Self::build_registry(&cfg.store));
        let data_dir = overrides.pack_root.clone().unwrap_or_else(|| xdg::data_home().join("neontv"));
        let mut board = crate::board::Board::load(data_dir.join("board.json"));
        board.prune(&neontv_assets::clock::today(), cfg.board.keep_days);
        let profiles = crate::profiles::Profiles::load(data_dir.join("profiles.json"));
        let mut hub = Self {
            tx,
            engine,
            overrides,
            clients: HashMap::new(),
            providers: BTreeMap::new(),
            routes: HashMap::new(),
            next_sub: 1,
            next_route: 1,
            seq: 0,
            stats: Stats::default(),
            started: Instant::now(),
            reload_token: 0,
            watcher: None,
            socket_path,
            accept: Some(accept),
            conn_ids,
            limits,
            registry,
            jobs: Jobs::default(),
            log,
            board,
            profiles,
            stopping: false,
        };
        hub.update_watcher();
        for d in hub.engine.diagnostics() {
            tracing::warn!(
                "config: {}{}: {}",
                d.source,
                d.path.as_ref().map(|p| format!(" [{p}]")).unwrap_or_default(),
                d.message
            );
        }
        tracing::info!("listening on {} (mode {})", hub.socket_path.display(), hub.engine.mode());
        Ok(hub)
    }

    fn build_registry(store: &neontv_config::schema::Store) -> Registry {
        Registry::system(store.clone())
    }

    fn watch_enabled(&self) -> bool {
        self.overrides.watch.unwrap_or(self.engine.config().engine.watch)
    }

    fn update_watcher(&mut self) {
        let want = self.watch_enabled();
        match (&self.watcher, want) {
            (None, true) => self.watcher = Some(watch::spawn(self.engine.sources().clone(), self.tx.clone())),
            (Some(_), false) => {
                if let Some(w) = self.watcher.take() {
                    w.abort();
                }
            }
            _ => {}
        }
    }

    pub fn shutdown(&mut self) {
        if let Some(a) = self.accept.take() {
            a.abort();
        }
        if let Some(w) = self.watcher.take() {
            w.abort();
        }
        for rec in self.jobs.running_flags() {
            rec.store(true, Ordering::Relaxed);
        }
        let _ = std::fs::remove_file(&self.socket_path);
        tracing::info!("stopped");
    }

    // ───────────────────────────── message loop ─────────────────────────────

    pub fn handle(&mut self, msg: HubMsg) {
        match msg {
            HubMsg::Connected { conn, outbox, uid, pid } => self.on_connect(conn, outbox, uid, pid),
            HubMsg::Line { conn, line } => self.on_line(conn, &line),
            HubMsg::TooLong { conn } => {
                self.send_to(
                    conn,
                    &Response::err(
                        None,
                        RpcError::new(
                            code::LIMIT_EXCEEDED,
                            "message exceeds ipc.max_message_bytes; closing connection",
                        ),
                    ),
                );
                self.drop_client(conn);
            }
            HubMsg::Disconnected { conn } => self.drop_client(conn),
            HubMsg::FilesChanged => self.schedule_reload(),
            HubMsg::Rewatch => {
                if let Some(w) = self.watcher.take() {
                    w.abort();
                }
                self.update_watcher();
            }
            HubMsg::ReloadDue { token } => {
                if token == self.reload_token {
                    self.reload_from_files();
                }
            }
            HubMsg::Reply { conn, id, method, result } => {
                self.traffic_out(conn, &method, &Some(id.clone()), &result);
                let resp = match result {
                    Ok(v) => Response::ok(Some(id), v),
                    Err(e) => Response::err(Some(id), e),
                };
                self.send_to(conn, &resp);
            }
            HubMsg::Job { job, event } => self.on_job_event(job, event),
            HubMsg::RouteTimeout { route } => {
                if let Some(r) = self.routes.remove(&route) {
                    let e = RpcError::new(code::PROVIDER_TIMEOUT, format!("{} did not answer in time", r.method));
                    self.send_to(r.caller, &Response::err(Some(r.caller_id), e));
                }
            }
            HubMsg::ProcessExited { pid, code } => self.emit(topic::PROCESS_EXITED, json!({"pid": pid, "code": code})),
            HubMsg::Shutdown => self.stopping = true,
        }
    }

    fn on_connect(&mut self, conn: ConnId, outbox: Outbox, uid: u32, pid: Option<i32>) {
        let cfg = &self.engine.config().ipc;
        // SAFETY: getuid(2) has no preconditions.
        let me = unsafe { libc::getuid() };
        let refuse = if uid != me && !cfg.allowed_uids.contains(&uid) {
            Some(RpcError::new(code::FORBIDDEN, format!("uid {uid} may not connect")))
        } else if self.clients.len() >= cfg.max_clients as usize {
            Some(RpcError::new(code::LIMIT_EXCEEDED, "too many clients (ipc.max_clients)"))
        } else {
            None
        };
        if let Some(e) = refuse {
            tracing::warn!("refusing connection from uid {uid}: {}", e.message);
            outbox.send(encode(&Response::err(None, e)).into());
            return; // dropping the outbox closes the connection
        }
        self.clients.insert(
            conn,
            Client { outbox, uid, pid, name: String::new(), subs: Vec::new(), dropped: 0, connected_ms: now_ms() },
        );
        self.emit(topic::CLIENT_CONNECTED, json!({"client": conn, "uid": uid, "pid": pid}));
    }

    fn drop_client(&mut self, conn: ConnId) {
        let Some(client) = self.clients.remove(&conn) else { return };
        let gone: Vec<String> = self.providers.iter().filter(|(_, c)| **c == conn).map(|(ns, _)| ns.clone()).collect();
        for ns in &gone {
            self.providers.remove(ns);
            self.emit(topic::PROVIDER_UNREGISTERED, json!({"namespace": ns, "client": conn}));
        }
        let dead: Vec<String> = self
            .routes
            .iter()
            .filter(|(_, r)| r.provider == conn || r.caller == conn)
            .map(|(k, _)| k.clone())
            .collect();
        for k in dead {
            if let Some(r) = self.routes.remove(&k) {
                r.timeout.abort();
                if r.provider == conn {
                    let e = RpcError::new(code::PROVIDER_UNAVAILABLE, format!("provider of {} disconnected", r.method));
                    self.send_to(r.caller, &Response::err(Some(r.caller_id), e));
                }
            }
        }
        self.emit(topic::CLIENT_DISCONNECTED, json!({"client": conn, "name": client.name}));
    }

    fn send_to<T: serde::Serialize>(&mut self, conn: ConnId, msg: &T) {
        if let Some(c) = self.clients.get(&conn)
            && c.outbox.send(encode(msg).into())
        {
            self.stats.messages_out += 1;
        }
    }

    fn on_line(&mut self, conn: ConnId, line: &[u8]) {
        self.stats.messages_in += 1;
        let parsed = match parse_incoming(line) {
            Ok(p) => p,
            Err(e) => return self.send_to(conn, &Response::err(None, e)),
        };
        match parsed {
            Incoming::Single(msg) => {
                if let Some(resp) = self.on_message(conn, msg) {
                    self.send_to(conn, &resp);
                }
            }
            Incoming::Batch(msgs) => {
                let replies: Vec<Response> = msgs.into_iter().filter_map(|m| self.on_message(conn, m)).collect();
                if !replies.is_empty() {
                    self.send_to(conn, &replies);
                }
            }
        }
    }

    fn on_message(&mut self, conn: ConnId, msg: Result<Message, (Option<Id>, RpcError)>) -> Option<Response> {
        match msg {
            Err((id, e)) => Some(Response::err(id, e)),
            Ok(Message::Response(resp)) => {
                self.on_provider_response(conn, resp);
                None
            }
            Ok(Message::Request(req)) => {
                self.traffic_in(conn, &req);
                let id = req.id.clone();
                let method = req.method.clone();
                match self.dispatch(conn, &req) {
                    Dispatch::Deferred => None,
                    Dispatch::Done(result) => {
                        self.traffic_out(conn, &method, &id, &result);
                        let id = id?;
                        Some(match result {
                            Ok(v) => Response::ok(Some(id), v),
                            Err(e) => Response::err(Some(id), e),
                        })
                    }
                }
            }
        }
    }

    // ───────────────────────────── events ─────────────────────────────

    fn emit(&mut self, topic: &str, data: Value) {
        if self.engine.config().board.system_notices
            && !topic.starts_with("board.")
            && let Some((title, text, read)) =
                crate::board::notice_for(topic, &data, data["job"].as_u64().and_then(|j| self.jobs.detail(j)).as_ref())
        {
            let new = crate::board::New {
                kind: Some(crate::board::Kind::Notice),
                title,
                text,
                app: "neontv".into(),
                icon: "neontv-board".into(),
                read,
                ..Default::default()
            };
            if let Ok(e) = self.board.post(new, now_ms()) {
                let unread = self.board.unread();
                self.emit_now(topic, data);
                self.emit(
                    "board.changed",
                    json!({"action": "posted", "id": e.id, "kind": e.kind, "day": e.day, "unread": unread}),
                );
                return;
            }
        }
        self.emit_now(topic, data);
    }

    // ───────────────────────────── board ─────────────────────────────

    fn board_call(&mut self, method: &str, req: &Request) -> Result<Value, RpcError> {
        use crate::board::{Kind, New};
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            day: Option<String>,
            month: Option<String>,
            id: Option<u64>,
            ids: Vec<u64>,
            all: bool,
            title: String,
            text: String,
            color: String,
            app: String,
            label: String,
            icon: String,
            author: String,
            seconds: u64,
        }
        let p: P = params(req)?;
        let today = neontv_assets::clock::today();
        let day = match &p.day {
            Some(d) => {
                let (y, m, dd) = neontv_assets::clock::parse_day(d)
                    .ok_or_else(|| RpcError::invalid_params(format!("{d:?} is not a day (YYYY-MM-DD)")))?;
                neontv_assets::clock::day_key(y, m, dd)
            }
            None => today.clone(),
        };
        let changed = |hub: &mut Self, action: &str, id: Option<u64>, kind: Option<Kind>, day: &str| {
            let unread = hub.board.unread();
            hub.emit("board.changed", json!({"action": action, "id": id, "kind": kind, "day": day, "unread": unread}));
        };
        match method {
            "board.state" => Ok(json!({"unread": self.board.unread(), "today": self.board.day(&today)})),
            "board.day" => Ok(self.board.day(&day)),
            "board.month" => {
                let (y, m) = match &p.month {
                    Some(s) => neontv_assets::clock::parse_month(s)
                        .ok_or_else(|| RpcError::invalid_params(format!("{s:?} is not a month (YYYY-MM)")))?,
                    None => {
                        let (y, m, _) = neontv_assets::clock::parse_day(&day).unwrap_or((1970, 1, 1));
                        (y, m)
                    }
                };
                Ok(self.board.month(y, m))
            }
            "board.post" | "board.notify" => {
                let kind = if method == "board.post" { Kind::Memo } else { Kind::Notice };
                let new = New {
                    kind: Some(kind),
                    day: p.day.clone(),
                    title: p.title,
                    text: p.text,
                    color: p.color,
                    app: p.app,
                    icon: p.icon,
                    author: p.author,
                    read: false,
                };
                let e = self.board.post(new, now_ms()).map_err(RpcError::invalid_params)?;
                changed(self, "posted", Some(e.id), Some(e.kind), &e.day.clone());
                Ok(json!(e))
            }
            "board.read" => {
                let n = if p.all {
                    self.board.mark_read(&[], None)
                } else if !p.ids.is_empty() || p.id.is_some() {
                    let ids: Vec<u64> = p.ids.iter().copied().chain(p.id).collect();
                    self.board.mark_read(&ids, None)
                } else {
                    self.board.mark_read(&[], Some(&day))
                };
                if n > 0 {
                    changed(self, "read", None, None, &day);
                }
                Ok(json!({"marked": n, "unread": self.board.unread()}))
            }
            "board.delete" => {
                let id = p.id.ok_or_else(|| RpcError::invalid_params("`id` is required"))?;
                let e =
                    self.board.delete(id).ok_or_else(|| RpcError::new(code::NOT_FOUND, format!("no entry {id}")))?;
                changed(self, "deleted", Some(id), Some(e.kind), &e.day);
                Ok(json!(e))
            }
            "board.track" => {
                if p.app.is_empty() {
                    return Err(RpcError::invalid_params("`app` is required"));
                }
                let seconds = p.seconds.min(3600);
                self.board.track(&today, &p.app, &p.label, seconds);
                Ok(json!({"day": today, "seconds": seconds}))
            }
            _ => Err(RpcError::method_not_found(method)),
        }
    }

    // ───────────────────────────── profiles ─────────────────────────────

    fn profile_call(&mut self, method: &str, req: &Request) -> Result<Value, RpcError> {
        use neontv_assets::avatar::Avatar;
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            id: String,
            name: Option<String>,
            avatar: Option<Avatar>,
            color: Option<String>,
            seed: Option<u64>,
        }
        let p: P = params(req)?;
        let bad = |e: String| {
            if e.starts_with("no profile") { RpcError::new(code::NOT_FOUND, e) } else { RpcError::invalid_params(e) }
        };
        let (action, result) = match method {
            "profile.list" => return Ok(self.profiles.to_json()),
            "profile.random" => {
                return Ok(json!(Avatar::random(p.seed.unwrap_or_else(now_ms))));
            }
            "profile.create" => {
                let name = p.name.unwrap_or_default();
                let made = self
                    .profiles
                    .create(&name, p.avatar, p.color.as_deref().unwrap_or_default(), now_ms())
                    .map_err(bad)?;
                ("created", json!(made))
            }
            "profile.update" => {
                let change = crate::profiles::Change { name: p.name, avatar: p.avatar, color: p.color };
                ("updated", json!(self.profiles.update(&p.id, change).map_err(bad)?))
            }
            "profile.delete" => ("deleted", json!(self.profiles.delete(&p.id).map_err(bad)?)),
            "profile.select" => {
                self.profiles.select(&p.id).map_err(bad)?;
                ("selected", json!(self.profiles.get(&p.id)))
            }
            _ => return Err(RpcError::method_not_found(method)),
        };
        let active = self.profiles.active().map(|a| a.id.clone());
        self.emit("profile.changed", json!({"action": action, "id": result["id"], "active": active}));
        Ok(result)
    }

    fn emit_now(&mut self, topic: &str, data: Value) {
        self.seq += 1;
        let seq = self.seq;
        let time_ms = now_ms();
        let limit = self.engine.config().ipc.event_queue_limit as usize;
        let mut sent = 0u64;
        let mut dropped = 0u64;
        for (conn, client) in &mut self.clients {
            for sub in &client.subs {
                if !sub.topics.iter().any(|t| topic_match(t, topic)) {
                    continue;
                }
                let payload = if topic == names::topic::CONFIG_CHANGED && !sub.paths.is_empty() {
                    let mut d = data.clone();
                    if let Some(Value::Array(changes)) = d.get_mut("changes") {
                        changes.retain(|c| {
                            let p = c.get("path").and_then(Value::as_str).unwrap_or_default();
                            sub.paths.iter().any(|pat| path_match(pat, p))
                        });
                        if changes.is_empty() {
                            continue;
                        }
                    }
                    d
                } else {
                    data.clone()
                };
                if client.outbox.queued() >= limit {
                    client.dropped += 1;
                    dropped += 1;
                    continue;
                }
                if client.dropped > 0 {
                    let notice = Event {
                        sub: 0,
                        seq,
                        topic: topic::IPC_OVERFLOW.into(),
                        time_ms,
                        data: json!({"dropped": client.dropped}),
                    };
                    client.outbox.send(encode(&notice.into_request()).into());
                    client.dropped = 0;
                }
                let ev = Event { sub: sub.id, seq, topic: topic.to_owned(), time_ms, data: payload };
                if client.outbox.send(encode(&ev.into_request()).into()) {
                    sent += 1;
                }
                tracing::trace!(client = conn, topic, "event");
            }
        }
        self.stats.events += 1;
        self.stats.messages_out += sent;
        self.stats.events_dropped += dropped;
    }

    fn traffic_in(&mut self, conn: ConnId, req: &Request) {
        if !self.engine.config().ipc.log_traffic {
            return;
        }
        let name = self.clients.get(&conn).map(|c| c.name.clone()).unwrap_or_default();
        let mut params = req.params().to_string();
        if params.len() > 512 {
            params.truncate(509);
            params.push_str("...");
        }
        self.emit(
            topic::IPC_TRAFFIC,
            json!({"dir": "in", "client": conn, "name": name, "method": req.method, "id": req.id, "params": params}),
        );
    }

    fn traffic_out(&mut self, conn: ConnId, method: &str, id: &Option<Id>, result: &Result<Value, RpcError>) {
        if !self.engine.config().ipc.log_traffic {
            return;
        }
        let error = result.as_ref().err().map(|e| json!({"code": e.code, "message": e.message}));
        self.emit(
            topic::IPC_TRAFFIC,
            json!({"dir": "out", "client": conn, "method": method, "id": id, "ok": result.is_ok(), "error": error}),
        );
    }

    // ───────────────────────────── config side effects ─────────────────────────────

    fn after_config(&mut self, out: &Outcome) {
        for w in &out.warnings {
            tracing::warn!(
                "config: {}{}: {}",
                w.source,
                w.path.as_ref().map(|p| format!(" [{p}]")).unwrap_or_default(),
                w.message
            );
        }
        if out.changes.is_empty() && out.mode_changed.is_none() {
            return;
        }
        let changed = |prefix: &str| out.changes.iter().any(|c| c.path.first_key() == Some(prefix));
        self.emit(
            topic::CONFIG_CHANGED,
            json!({"source": out.source, "generation": out.generation, "changes": out.changes}),
        );
        if let Some((from, to)) = &out.mode_changed {
            let profile = self.engine.modes().get(to).cloned().unwrap_or_default();
            tracing::info!("mode {from} → {to}");
            self.emit(
                topic::MODE_CHANGED,
                json!({"from": from, "to": to, "description": profile.description, "icon": profile.icon}),
            );
        }
        let cfg = self.engine.config().clone();
        if changed("theme") {
            self.emit(
                topic::THEME_CHANGED,
                json!({"pack": cfg.theme.pack, "variant": cfg.theme.variant, "overrides": cfg.theme.overrides}),
            );
        }
        if changed("icons") {
            self.emit(topic::ICONS_CHANGED, json!({"pack": cfg.icons.pack, "fallback": cfg.icons.fallback}));
        }
        // Apply the daemon's own settings live.
        if changed("general")
            && let Some(h) = &self.log
            && let Err(e) = logging::set_level(h, &cfg.general.log_level)
        {
            tracing::warn!("general.log_level: {e}");
        }
        if changed("ipc") {
            self.limits.max_line.store(cfg.ipc.max_message_bytes as usize, Ordering::Relaxed);
            self.rebind_if_needed();
        }
        if changed("engine") {
            self.update_watcher();
        }
        if changed("store") {
            self.registry = Arc::new(Self::build_registry(&cfg.store));
        }
    }

    fn rebind_if_needed(&mut self) {
        let want = resolve_socket(self.overrides.socket.as_ref(), &self.engine.config().ipc.socket_path);
        if want == self.socket_path {
            return;
        }
        match server::bind(&want) {
            Ok(listener) => {
                if let Some(old) = self.accept.take() {
                    old.abort();
                }
                let _ = std::fs::remove_file(&self.socket_path);
                self.accept =
                    Some(server::spawn_accept(listener, self.tx.clone(), self.conn_ids.clone(), self.limits.clone()));
                tracing::info!("socket moved {} → {}", self.socket_path.display(), want.display());
                self.socket_path = want;
            }
            Err(e) => {
                tracing::error!("cannot bind {}: {e}; keeping {}", want.display(), self.socket_path.display());
                self.emit(topic::CONFIG_ERROR, json!({"source": "ipc.socket_path", "message": e.to_string()}));
            }
        }
    }

    fn schedule_reload(&mut self) {
        self.reload_token += 1;
        let token = self.reload_token;
        let delay = Duration::from_millis(u64::from(self.engine.config().engine.debounce_ms));
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = tx.send(HubMsg::ReloadDue { token });
        });
    }

    fn reload_from_files(&mut self) {
        match self.engine.reload() {
            Ok(out) => {
                tracing::info!("configuration reloaded ({} changes)", out.changes.len());
                self.after_config(&out);
                self.emit(topic::CONFIG_RELOADED, json!({"generation": out.generation, "changes": out.changes.len(), "diagnostics": self.engine.diagnostics()}));
            }
            Err(e) => {
                tracing::warn!("reload rejected, keeping previous configuration: {e}");
                self.emit(
                    topic::CONFIG_ERROR,
                    json!({"source": "file", "message": e.to_string(), "diagnostics": e.diagnostics()}),
                );
            }
        }
    }

    fn config_result(&mut self, r: Result<Outcome, ConfigError>) -> Result<Value, RpcError> {
        match r {
            Ok(out) => {
                self.after_config(&out);
                Ok(json!({
                    "generation": out.generation,
                    "mode": self.engine.mode(),
                    "changes": out.changes,
                    "warnings": out.warnings,
                }))
            }
            Err(e) => Err(config_err(e)),
        }
    }

    // ───────────────────────────── dispatch ─────────────────────────────

    fn dispatch(&mut self, conn: ConnId, req: &Request) -> Dispatch {
        let method = req.method.as_str();
        match method {
            m::PING => Ok(json!("pong")).into(),
            m::VERSION => {
                Ok(json!({"version": env!("CARGO_PKG_VERSION"), "protocol": neontv_proto::PROTOCOL_VERSION})).into()
            }
            m::HELLO => self.hello(conn, req).into(),
            m::METHODS => {
                Ok(json!({"daemon": DAEMON_METHODS, "providers": self.providers.keys().collect::<Vec<_>>()})).into()
            }
            m::STATS => Ok(self.stats_json()).into(),
            m::SHUTDOWN => {
                let _ = self.tx.send(HubMsg::Shutdown);
                Ok(json!(true)).into()
            }

            m::CONFIG_GET => self.config_get(req).into(),
            m::CONFIG_SET => self.config_set(req).into(),
            m::CONFIG_APPLY => self.config_apply(req).into(),
            m::CONFIG_RESET => self.config_reset(req).into(),
            m::CONFIG_RELOAD => {
                let r = self.engine.reload();
                let out = self.config_result(r);
                if out.is_ok() {
                    self.emit(
                        topic::CONFIG_RELOADED,
                        json!({"generation": self.engine.generation(), "diagnostics": self.engine.diagnostics()}),
                    );
                }
                out.into()
            }
            m::CONFIG_SAVE => self.config_save(req).into(),
            m::CONFIG_DUMP => self.config_dump(req).into(),
            m::CONFIG_SCHEMA => Ok(docs::schema()).into(),
            m::CONFIG_KEYS => self.config_keys(req).into(),
            m::CONFIG_FILES => Ok(json!({
                "sources": self.engine.sources(),
                "loaded": self.engine.files().iter().map(|f| f.path.display().to_string()).collect::<Vec<_>>(),
                "watching": self.watch_enabled(),
            }))
            .into(),
            m::CONFIG_DIAGNOSTICS => Ok(json!(self.engine.diagnostics())).into(),

            m::MODE_GET => Ok(self.mode_json()).into(),
            m::MODE_LIST => Ok(self.mode_list()).into(),
            m::MODE_SET => {
                #[derive(Deserialize)]
                struct P {
                    mode: String,
                }
                match params::<P>(req) {
                    Ok(p) => {
                        let r = self.engine.set_mode(&p.mode);
                        self.config_result(r).into()
                    }
                    Err(e) => Err(e).into(),
                }
            }
            m::MODE_CYCLE => {
                #[derive(Deserialize)]
                struct P {
                    #[serde(default = "one")]
                    delta: i64,
                }
                fn one() -> i64 {
                    1
                }
                match params::<P>(req) {
                    Ok(p) => {
                        let r = self.engine.cycle_mode(p.delta);
                        self.config_result(r).into()
                    }
                    Err(e) => Err(e).into(),
                }
            }

            m::THEME_GET => {
                Ok(json!({"pack": self.engine.config().theme.pack, "variant": self.engine.config().theme.variant}))
                    .into()
            }
            m::THEME_SET => self.set_pack(req, "theme.pack").into(),
            m::THEME_LIST => Ok(self.pack_list(Kind::Theme)).into(),
            m::THEME_INSTALL => self.pack_install(req, Kind::Theme).into(),
            m::ICONS_LIST => Ok(self.pack_list(Kind::Icons)).into(),
            m::ICONS_INSTALL => self.pack_install(req, Kind::Icons).into(),
            m::ICONS_GET => {
                Ok(json!({"pack": self.engine.config().icons.pack, "fallback": self.engine.config().icons.fallback}))
                    .into()
            }
            m::ICONS_SET => self.set_pack(req, "icons.pack").into(),

            m::EVENTS_SUBSCRIBE => self.subscribe(conn, req).into(),
            m::EVENTS_UNSUBSCRIBE => self.unsubscribe(conn, req).into(),
            m::EVENTS_EMIT => self.client_emit(req).into(),
            m::EVENTS_TOPICS => Ok(json!(DAEMON_TOPICS)).into(),

            m::PROVIDER_REGISTER => self.provider_register(conn, req).into(),
            m::PROVIDER_UNREGISTER => self.provider_unregister(conn, req).into(),
            m::PROVIDER_LIST => Ok(json!(self.providers)).into(),

            m::PROCESS_SPAWN => self.spawn_process(req).into(),

            m::PKG_BACKENDS => Ok(json!(self.registry.all().iter().map(|b| b.status()).collect::<Vec<_>>())).into(),
            m::PKG_CATEGORIES => Ok(json!(self.registry.categories())).into(),
            m::PKG_SEARCH | m::PKG_INFO | m::PKG_REVIEW | m::PKG_INSTALLED | m::PKG_UPDATES => {
                self.pkg_query(conn, req)
            }
            m::PKG_INSTALL | m::PKG_REMOVE | m::PKG_UPGRADE => self.pkg_change(req).into(),
            m::PKG_JOBS => self.pkg_jobs(req).into(),
            m::PKG_CANCEL => self.pkg_cancel(req).into(),

            "board.state" | "board.day" | "board.month" | "board.post" | "board.notify" | "board.read"
            | "board.delete" | "board.track" => self.board_call(method, req).into(),
            "profile.list" | "profile.create" | "profile.update" | "profile.delete" | "profile.select"
            | "profile.random" => self.profile_call(method, req).into(),

            other => self.route(conn, req, other),
        }
    }

    fn hello(&mut self, conn: ConnId, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            client: String,
        }
        let p: P = params(req)?;
        if let Some(c) = self.clients.get_mut(&conn) {
            c.name = p.client;
        }
        Ok(json!({
            "server": "neontvd",
            "version": env!("CARGO_PKG_VERSION"),
            "protocol": neontv_proto::PROTOCOL_VERSION,
            "client_id": conn,
            "pid": std::process::id(),
            "socket": self.socket_path,
            "mode": self.engine.mode(),
            "generation": self.engine.generation(),
        }))
    }

    fn stats_json(&self) -> Value {
        let clients: Vec<Value> = self
            .clients
            .iter()
            .map(|(id, c)| {
                json!({
                    "id": id, "name": c.name, "uid": c.uid, "pid": c.pid,
                    "subscriptions": c.subs.len(), "queued": c.outbox.queued(), "connected_ms": c.connected_ms,
                    "provides": self.providers.iter().filter(|(_, p)| *p == id).map(|(ns, _)| ns.clone()).collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({
            "uptime_s": self.started.elapsed().as_secs(),
            "socket": self.socket_path,
            "mode": self.engine.mode(),
            "config_generation": self.engine.generation(),
            "messages_in": self.stats.messages_in,
            "messages_out": self.stats.messages_out,
            "events_emitted": self.stats.events,
            "events_dropped": self.stats.events_dropped,
            "pending_routes": self.routes.len(),
            "jobs": self.jobs.summary(),
            "clients": clients,
        })
    }

    fn config_get(&self, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            path: String,
            layer: Layer,
        }
        let p: P = params(req)?;
        let path = parse_path(&p.path)?;
        self.engine.get(&path, p.layer).ok_or_else(|| {
            RpcError::new(
                code::UNKNOWN_PATH,
                format!(
                    "{} is not set in the {:?} layer",
                    if path.is_root() { "(root)".into() } else { path.to_string() },
                    p.layer
                )
                .to_lowercase(),
            )
        })
    }

    fn config_set(&mut self, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        struct P {
            path: String,
            value: Value,
            #[serde(default)]
            scope: Scope,
            #[serde(default)]
            persist: bool,
        }
        let p: P = params(req)?;
        let path = parse_path(&p.path)?;
        let r = self.engine.set(&path, p.value, p.scope);
        let mut result = self.config_result(r)?;
        if p.persist {
            match self.engine.save(Some(std::slice::from_ref(&path))) {
                Ok(report) => {
                    self.after_config(&report.outcome);
                    result["persisted"] = json!(report.file);
                }
                Err(e) => return Err(config_err(e)),
            }
        }
        Ok(result)
    }

    fn config_apply(&mut self, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        #[serde(tag = "op", rename_all = "lowercase")]
        enum POp {
            Set {
                path: String,
                value: Value,
                #[serde(default)]
                scope: Scope,
            },
            Reset {
                #[serde(default)]
                path: Option<String>,
                #[serde(default)]
                scope: Option<Scope>,
            },
        }
        #[derive(Deserialize)]
        struct P {
            ops: Vec<POp>,
        }
        let p: P = params(req)?;
        let mut ops = Vec::with_capacity(p.ops.len());
        for op in p.ops {
            ops.push(match op {
                POp::Set { path, value, scope } => Op::Set { path: parse_path(&path)?, value, scope },
                POp::Reset { path, scope } => Op::Reset { path: path.as_deref().map(parse_path).transpose()?, scope },
            });
        }
        let r = self.engine.apply(&ops);
        self.config_result(r)
    }

    fn config_reset(&mut self, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            path: Option<String>,
            scope: Option<Scope>,
        }
        let p: P = params(req)?;
        let path = p.path.as_deref().filter(|s| !s.is_empty()).map(parse_path).transpose()?;
        let r = self.engine.reset(path.as_ref(), p.scope);
        self.config_result(r)
    }

    fn config_save(&mut self, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            paths: Option<Vec<String>>,
        }
        let p: P = params(req)?;
        let paths = p.paths.map(|ps| ps.iter().map(|s| parse_path(s)).collect::<Result<Vec<_>, _>>()).transpose()?;
        let report = self.engine.save(paths.as_deref()).map_err(config_err)?;
        self.after_config(&report.outcome);
        Ok(json!({"file": report.file, "written": report.written}))
    }

    fn config_dump(&self, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            layer: Layer,
            format: Option<String>,
        }
        let p: P = params(req)?;
        let value = self.engine.get(&ConfigPath::root(), p.layer).unwrap_or(json!({}));
        match p.format.as_deref().unwrap_or("json") {
            "json" => Ok(value),
            "toml" => {
                let table: toml_value::Table = serde_json::from_value(value).map_err(RpcError::internal)?;
                Ok(json!(toml_value::to_string(&table)))
            }
            "annotated" => Ok(json!(docs::default_toml_annotated())),
            other => Err(RpcError::invalid_params(format!("unknown format {other:?} (json, toml, annotated)"))),
        }
    }

    fn config_keys(&self, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            prefix: String,
        }
        let p: P = params(req)?;
        let keys: Vec<docs::KeyDoc> = docs::reference().into_iter().filter(|k| k.path.starts_with(&p.prefix)).collect();
        Ok(json!(keys))
    }

    fn mode_json(&self) -> Value {
        let cfg = self.engine.config();
        let profile = cfg.modes.get(&cfg.general.mode).cloned().unwrap_or_default();
        json!({
            "mode": cfg.general.mode,
            "description": profile.description,
            "icon": profile.icon,
            "cycle": cfg.general.mode_cycle,
            "available": cfg.modes.keys().collect::<Vec<_>>(),
        })
    }

    fn mode_list(&self) -> Value {
        let active = self.engine.mode();
        json!(self
            .engine
            .modes()
            .iter()
            .map(|(name, p)| json!({"name": name, "description": p.description, "icon": p.icon, "inherits": p.inherits, "active": name == active}))
            .collect::<Vec<_>>())
    }

    fn install_root(&self, kind: Kind) -> PathBuf {
        match &self.overrides.pack_root {
            Some(root) => root.join(if kind == Kind::Theme { "themes" } else { "icons" }),
            None => neontv_assets::pack::install_root(kind),
        }
    }

    fn pack_dirs(&self, kind: Kind) -> Vec<PathBuf> {
        let mut dirs = match kind {
            Kind::Theme => neontv_assets::pack::theme_dirs(),
            Kind::Icons => neontv_assets::pack::icon_dirs(&self.engine.config().icons.search_paths),
        };
        if self.overrides.pack_root.is_some() {
            dirs.insert(0, self.install_root(kind));
        }
        dirs
    }

    fn pack_list(&self, kind: Kind) -> Value {
        let active = match kind {
            Kind::Theme => self.engine.config().theme.pack.clone(),
            Kind::Icons => self.engine.config().icons.pack.clone(),
        };
        json!(
            neontv_assets::pack::list(kind, &self.pack_dirs(kind))
                .into_iter()
                .map(|p| {
                    let mut v = json!(p);
                    v["active"] = json!(p.id == active);
                    v
                })
                .collect::<Vec<_>>()
        )
    }

    fn set_pack(&mut self, req: &Request, key: &str) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        struct P {
            pack: String,
            #[serde(default)]
            persist: bool,
        }
        let p: P = params(req)?;
        let kind = if key == "theme.pack" { Kind::Theme } else { Kind::Icons };
        if neontv_assets::pack::find(kind, &p.pack, &self.pack_dirs(kind)).is_none() {
            let available: Vec<String> =
                neontv_assets::pack::list(kind, &self.pack_dirs(kind)).into_iter().map(|i| i.id).collect();
            return Err(RpcError::new(
                code::NOT_FOUND,
                format!(
                    "no {} pack {:?}; installed: {}",
                    if kind == Kind::Theme { "theme" } else { "icon" },
                    p.pack,
                    available.join(", ")
                ),
            )
            .with_data(json!({"available": available})));
        }
        let set = Request::new(0, m::CONFIG_SET, json!({"path": key, "value": p.pack, "persist": p.persist}));
        self.config_set(&set)
    }

    fn pack_install(&mut self, req: &Request, kind: Kind) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        struct P {
            path: PathBuf,
            #[serde(default)]
            activate: bool,
        }
        let p: P = params(req)?;
        let src = xdg::expand(&p.path.to_string_lossy());
        let info = neontv_assets::pack::install(kind, &src, &self.install_root(kind))
            .map_err(|e| RpcError::new(code::IO_ERROR, e.to_string()))?;
        tracing::info!("installed {:?} pack {} at {}", kind, info.id, info.path.display());
        let mut out = json!({"installed": info});
        if p.activate {
            let key = if kind == Kind::Theme { "theme.pack" } else { "icons.pack" };
            let set = Request::new(0, m::CONFIG_SET, json!({"path": key, "value": info.id}));
            out["config"] = self.config_set(&set)?;
        } else {
            // A changed pack that is already active must be re-read.
            let active = match kind {
                Kind::Theme => &self.engine.config().theme.pack,
                Kind::Icons => &self.engine.config().icons.pack,
            };
            if *active == info.id {
                let topic = if kind == Kind::Theme { topic::THEME_CHANGED } else { topic::ICONS_CHANGED };
                self.emit(topic, json!({"pack": info.id, "reinstalled": true}));
            }
        }
        Ok(out)
    }

    fn subscribe(&mut self, conn: ConnId, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        struct P {
            #[serde(default = "all")]
            topics: Vec<String>,
            #[serde(default)]
            paths: Vec<String>,
        }
        fn all() -> Vec<String> {
            vec!["**".into()]
        }
        let mut p: P = params(req)?;
        if p.topics.is_empty() {
            p.topics = all();
        }
        let id = self.next_sub;
        self.next_sub += 1;
        let client = self.clients.get_mut(&conn).ok_or_else(|| RpcError::internal("unknown client"))?;
        client.subs.push(Subscription { id, topics: p.topics, paths: p.paths });
        Ok(json!({"subscription": id}))
    }

    fn unsubscribe(&mut self, conn: ConnId, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        struct P {
            subscription: u64,
        }
        let p: P = params(req)?;
        let client = self.clients.get_mut(&conn).ok_or_else(|| RpcError::internal("unknown client"))?;
        let before = client.subs.len();
        client.subs.retain(|s| s.id != p.subscription);
        if client.subs.len() == before {
            return Err(RpcError::new(code::NOT_FOUND, format!("no subscription {}", p.subscription)));
        }
        Ok(json!(true))
    }

    fn client_emit(&mut self, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        struct P {
            topic: String,
            #[serde(default)]
            data: Value,
        }
        let p: P = params(req)?;
        if p.topic.is_empty() || p.topic.contains('*') {
            return Err(RpcError::invalid_params("topic must be a concrete name"));
        }
        if names::is_reserved(&p.topic) {
            return Err(RpcError::new(
                code::FORBIDDEN,
                format!("topic namespace {:?} is reserved for neontvd", names::namespace_of(&p.topic)),
            ));
        }
        self.emit(&p.topic, p.data);
        Ok(json!({"seq": self.seq}))
    }

    fn provider_register(&mut self, conn: ConnId, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        struct P {
            namespace: String,
        }
        let p: P = params(req)?;
        let ns = p.namespace.trim();
        if ns.is_empty() || ns.contains('.') || ns.contains('*') {
            return Err(RpcError::invalid_params("namespace must be a single word such as \"grid\""));
        }
        if names::RESERVED_NAMESPACES.contains(&ns) {
            return Err(RpcError::new(code::FORBIDDEN, format!("namespace {ns:?} is reserved for neontvd")));
        }
        if let Some(owner) = self.providers.get(ns)
            && *owner != conn
        {
            return Err(RpcError::new(
                code::FORBIDDEN,
                format!("namespace {ns:?} is already provided by client {owner}"),
            ));
        }
        self.providers.insert(ns.to_owned(), conn);
        self.emit(topic::PROVIDER_REGISTERED, json!({"namespace": ns, "client": conn}));
        Ok(json!({"namespace": ns}))
    }

    fn provider_unregister(&mut self, conn: ConnId, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        struct P {
            namespace: String,
        }
        let p: P = params(req)?;
        if self.providers.get(&p.namespace) != Some(&conn) {
            return Err(RpcError::new(code::NOT_FOUND, format!("this client does not provide {:?}", p.namespace)));
        }
        self.providers.remove(&p.namespace);
        self.emit(topic::PROVIDER_UNREGISTERED, json!({"namespace": p.namespace, "client": conn}));
        Ok(json!(true))
    }

    fn route(&mut self, conn: ConnId, req: &Request, method: &str) -> Dispatch {
        let ns = names::namespace_of(method);
        if names::is_reserved(method) {
            return Err(RpcError::method_not_found(method)).into();
        }
        let Some(&provider) = self.providers.get(ns) else {
            return Err(RpcError::new(
                code::PROVIDER_UNAVAILABLE,
                format!("no component provides {ns}.* (is it running?)"),
            ))
            .into();
        };
        let Some(caller_id) = req.id.clone() else {
            // Notifications are forwarded as-is.
            self.send_to(provider, &Request::notification(method, req.params().clone()));
            return Dispatch::Deferred;
        };
        let route = format!("r{}", self.next_route);
        self.next_route += 1;
        let tx = self.tx.clone();
        let rid = route.clone();
        let wait = Duration::from_millis(u64::from(self.engine.config().ipc.provider_timeout_ms));
        let timeout = tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            let _ = tx.send(HubMsg::RouteTimeout { route: rid });
        });
        self.send_to(provider, &Request::new(Id::Str(route.clone()), method, req.params().clone()));
        self.routes.insert(route, Route { caller: conn, caller_id, provider, method: method.to_owned(), timeout });
        Dispatch::Deferred
    }

    fn on_provider_response(&mut self, conn: ConnId, resp: Response) {
        let Some(Id::Str(route)) = &resp.id else { return };
        let Some(r) = self.routes.get(route) else { return };
        if r.provider != conn {
            return;
        }
        let r = self.routes.remove(route).expect("present");
        r.timeout.abort();
        let result = resp.into_result();
        self.traffic_out(r.caller, &r.method, &Some(r.caller_id.clone()), &result);
        let out = match result {
            Ok(v) => Response::ok(Some(r.caller_id), v),
            Err(e) => Response::err(Some(r.caller_id), e),
        };
        self.send_to(r.caller, &out);
    }

    fn spawn_process(&mut self, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            cmd: Vec<String>,
            terminal: bool,
            env: BTreeMap<String, String>,
            cwd: Option<String>,
        }
        let p: P = params(req)?;
        let config = self.engine.config();
        let session = &config.session;
        let mut argv = if p.terminal { session.terminal.clone() } else { Vec::new() };
        argv.extend(p.cmd);
        let Some((prog, args)) = argv.split_first() else {
            return Err(RpcError::invalid_params("cmd must not be empty"));
        };
        let mut cmd = tokio::process::Command::new(prog);
        cmd.args(args)
            .envs(config.input.ime.env())
            .envs(&session.env)
            .envs(&p.env)
            .env("NEONTV_SOCKET", &self.socket_path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .kill_on_drop(false);
        if let Some(dir) = p.cwd {
            cmd.current_dir(xdg::expand(&dir));
        }
        let mut child = cmd.spawn().map_err(|e| RpcError::new(code::IO_ERROR, format!("cannot start {prog}: {e}")))?;
        let pid = child.id().unwrap_or_default();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let status = child.wait().await.ok();
            let _ = tx.send(HubMsg::ProcessExited { pid, code: status.and_then(|s| s.code()) });
        });
        Ok(json!({"pid": pid, "argv": argv}))
    }

    // ───────────────────────────── packages ─────────────────────────────

    fn backend_for(&self, id: &str) -> Result<(Arc<dyn Backend>, String), RpcError> {
        let (b, name) = split_id(id)
            .ok_or_else(|| RpcError::invalid_params(format!("package id {id:?} must look like <backend>:<name>")))?;
        let backend = self.registry.get(b).map_err(pkg_err)?;
        Ok((backend, name.to_owned()))
    }

    fn pkg_query(&mut self, conn: ConnId, req: &Request) -> Dispatch {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            query: String,
            id: String,
            backend: Option<String>,
            backends: Vec<String>,
            limit: Option<usize>,
        }
        let p: P = match params(req) {
            Ok(p) => p,
            Err(e) => return Err(e).into(),
        };
        let Some(id) = req.id.clone() else { return Dispatch::Done(Ok(Value::Null)) };
        let method = req.method.clone();
        let registry = self.registry.clone();
        let limit = p.limit.unwrap_or(self.engine.config().store.search_limit as usize).max(1);

        // Single-package queries.
        if matches!(method.as_str(), m::PKG_INFO | m::PKG_REVIEW) {
            let (backend, name) = match self.backend_for(&p.id) {
                Ok(v) => v,
                Err(e) => return Err(e).into(),
            };
            let tx = self.tx.clone();
            tokio::task::spawn_blocking(move || {
                let result = if method == m::PKG_INFO {
                    backend.info(&name).map(|d| json!(d))
                } else {
                    backend.review(&name).map(|r| json!(r))
                };
                let _ = tx.send(HubMsg::Reply { conn, id, method, result: result.map_err(pkg_err) });
            });
            return Dispatch::Deferred;
        }

        // Aggregating queries across backends, run in parallel.
        let mut selected: Vec<String> = p.backends;
        if let Some(b) = p.backend {
            selected.push(b);
        }
        let backends: Vec<Arc<dyn Backend>> = registry
            .available()
            .into_iter()
            .filter(|b| selected.is_empty() || selected.iter().any(|s| s == b.id()))
            .collect();
        if method == m::PKG_SEARCH && p.query.trim().is_empty() {
            return Err(RpcError::invalid_params("query must not be empty")).into();
        }
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let outcomes: Vec<(String, Result<Value, PkgError>)> = std::thread::scope(|s| {
                let handles: Vec<_> = backends
                    .iter()
                    .map(|b| {
                        let method = method.as_str();
                        let query = p.query.as_str();
                        s.spawn(move || {
                            let r = match method {
                                m::PKG_SEARCH => b.search(query, limit).map(|v| json!(v)),
                                m::PKG_INSTALLED => b.installed().map(|v| json!(v)),
                                _ => b.updates().map(|v| json!(v)),
                            };
                            (b.id().to_owned(), r)
                        })
                    })
                    .collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            let mut results: Vec<Value> = Vec::new();
            let mut errors = serde_json::Map::new();
            for (backend, r) in outcomes {
                match r {
                    Ok(Value::Array(items)) => results.extend(items),
                    Ok(_) => {}
                    Err(e) => {
                        errors.insert(backend, json!(e.to_string()));
                    }
                }
            }
            let result = Ok(json!({"results": results, "errors": errors}));
            let _ = tx.send(HubMsg::Reply { conn, id, method, result });
        });
        Dispatch::Deferred
    }

    fn pkg_change(&mut self, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            packages: Vec<String>,
            backend: Option<String>,
            reviewed: bool,
            dry_run: bool,
        }
        let p: P = params(req)?;
        let method = req.method.as_str();

        // Group by backend, keeping first-seen order.
        let mut groups: Vec<(Arc<dyn Backend>, Vec<String>)> = Vec::new();
        for id in &p.packages {
            let (backend, name) = self.backend_for(id)?;
            match groups.iter_mut().find(|(b, _)| b.id() == backend.id()) {
                Some((_, names)) => names.push(name),
                None => groups.push((backend, vec![name])),
            }
        }
        let mut ops: Vec<(Arc<dyn Backend>, Operation)> = Vec::new();
        match method {
            m::PKG_INSTALL | m::PKG_REMOVE => {
                if groups.is_empty() {
                    return Err(RpcError::invalid_params("packages must list at least one <backend>:<name> id"));
                }
                for (b, names) in groups {
                    let op =
                        if method == m::PKG_INSTALL { Operation::Install(names) } else { Operation::Remove(names) };
                    ops.push((b, op));
                }
            }
            _ => {
                if groups.is_empty() {
                    let targets: Vec<Arc<dyn Backend>> = match &p.backend {
                        Some(b) => vec![self.registry.get(b).map_err(pkg_err)?],
                        None => self.registry.available().into_iter().filter(|b| b.status().can_modify).collect(),
                    };
                    for b in targets {
                        ops.push((b, Operation::Upgrade(None)));
                    }
                } else {
                    for (b, names) in groups {
                        ops.push((b, Operation::Upgrade(Some(names))));
                    }
                }
            }
        }

        // Validate everything before queueing anything.
        let mut plans = Vec::new();
        for (b, op) in &ops {
            let status = b.status();
            if !status.can_modify {
                return Err(RpcError::new(
                    code::PKG_BACKEND_UNAVAILABLE,
                    format!("{}: {}", status.name, status.detail),
                ));
            }
            if matches!(op, Operation::Install(_) | Operation::Upgrade(Some(_))) && b.requires_review() && !p.reviewed {
                return Err(RpcError::new(
                    code::PKG_REVIEW_REQUIRED,
                    format!("{} packages are user-submitted build scripts: show them with pkg.review, then repeat with \"reviewed\": true", b.display_name()),
                )
                .with_data(json!({"backend": b.id(), "packages": op.packages()})));
            }
            plans.push((b.clone(), b.plan(op).map_err(pkg_err)?));
        }
        if p.dry_run {
            return Ok(json!({"plans": plans.iter().map(|(_, plan)| plan).collect::<Vec<_>>()}));
        }
        let mut jobs = Vec::new();
        for (b, plan) in plans {
            let id = self.jobs.enqueue(plan.clone(), b.progress_parser());
            self.emit(topic::PKG_JOB_QUEUED, json!({"job": id, "plan": plan}));
            jobs.push(json!({"job": id, "backend": plan.backend, "operation": plan.operation, "argv": plan.argv}));
        }
        self.start_next_job();
        Ok(json!({"jobs": jobs}))
    }

    fn start_next_job(&mut self) {
        let Some((id, plan, parser, cancel)) = self.jobs.start_next() else { return };
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            job::run(&plan, parser, &cancel, |event| {
                let _ = tx.send(HubMsg::Job { job: id, event });
            });
        });
    }

    fn on_job_event(&mut self, job: u64, event: JobEvent) {
        let keep = self.engine.config().store.log_lines as usize;
        match &event {
            JobEvent::Started { pid, argv } => {
                self.jobs.started(job, *pid);
                self.emit(topic::PKG_JOB_STARTED, json!({"job": job, "pid": pid, "argv": argv}));
            }
            JobEvent::Log { stream, line } => {
                self.jobs.log(job, line, keep);
                self.emit(topic::PKG_JOB_LOG, json!({"job": job, "stream": stream, "line": line}));
            }
            JobEvent::Progress(p) => {
                self.jobs.progress(job, p.clone());
                let mut data = json!(p);
                data["job"] = json!(job);
                self.emit(topic::PKG_JOB_PROGRESS, data);
            }
            JobEvent::Finished(outcome) => {
                self.jobs.finished(job, outcome.clone());
                self.emit(topic::PKG_JOB_FINISHED, json!({"job": job, "outcome": outcome}));
                self.start_next_job();
            }
        }
    }

    fn pkg_jobs(&self, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            job: Option<u64>,
        }
        let p: P = params(req)?;
        match p.job {
            Some(id) => self.jobs.detail(id).ok_or_else(|| RpcError::new(code::NOT_FOUND, format!("no job {id}"))),
            None => Ok(self.jobs.list()),
        }
    }

    fn pkg_cancel(&mut self, req: &Request) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        struct P {
            job: u64,
        }
        let p: P = params(req)?;
        match self.jobs.cancel(p.job) {
            Some(JobState::Cancelled) => {
                let outcome =
                    neontv_pkg::job::JobOutcome { success: false, exit_code: None, cancelled: true, error: None };
                self.emit(topic::PKG_JOB_FINISHED, json!({"job": p.job, "outcome": outcome}));
                Ok(json!({"job": p.job, "state": "cancelled"}))
            }
            Some(_) => Ok(json!({"job": p.job, "state": "cancelling"})),
            None => Err(RpcError::new(code::NOT_FOUND, format!("no active job {}", p.job))),
        }
    }
}

/// TOML rendering for `config.dump`.
mod toml_value {
    pub type Table = serde_json::Map<String, serde_json::Value>;

    pub fn to_string(t: &Table) -> String {
        toml::to_string_pretty(t).unwrap_or_else(|e| format!("# cannot render as TOML: {e}\n"))
    }
}
