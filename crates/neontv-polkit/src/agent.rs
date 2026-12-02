//! The polkit authentication agent: registers with polkitd for this login
//! session and serves `org.freedesktop.PolicyKit1.AuthenticationAgent`.
//!
//! Each `BeginAuthentication` runs one session at a time: a prompt process
//! (`neontv-polkit prompt`, a small Slint window the compositor shows as a
//! system prompt) and polkit's helper, with the agent relaying between
//! them until the helper reports success or the request is cancelled.

use crate::helper::{Helper, HelperEvent, helper_path};
use crate::users::{Accounts, my_uid};
use crate::wire::{FromPrompt, ToPrompt};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zbus::zvariant::{OwnedValue, Value};

pub const AGENT_PATH: &str = "/org/neontv/PolicyKit1/AuthenticationAgent";
const POLKIT_NAME: &str = "org.freedesktop.PolicyKit1";
const AUTHORITY_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
const AUTHORITY_IFACE: &str = "org.freedesktop.PolicyKit1.Authority";

/// Errors polkitd understands.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error")]
pub enum PolkitError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Failed(String),
    Cancelled(String),
}

/// One `BeginAuthentication`.
#[derive(Clone, Debug)]
pub struct Request {
    pub action_id: String,
    pub message: String,
    pub icon_name: String,
    pub cookie: String,
    pub identities: Vec<(String, HashMap<String, OwnedValue>)>,
}

/// What a session waits on.
#[derive(Debug)]
enum Event {
    Ui(FromPrompt),
    UiClosed,
    Helper(u64, HelperEvent),
    Cancel,
}

/// How the agent runs prompts and the helper.
#[derive(Clone, Debug)]
pub struct Settings {
    /// The prompt command (default: this executable with `prompt`).
    pub prompt: Vec<OsString>,
    pub helper: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        let exe = std::env::current_exe().map_or_else(|_| OsString::from("neontv-polkit"), PathBuf::into_os_string);
        Self { prompt: vec![exe, "prompt".into()], helper: helper_path() }
    }
}

#[derive(Debug)]
struct Shared {
    settings: Settings,
    /// Cancel senders of running sessions, by cookie.
    cancels: Mutex<HashMap<String, Sender<Event>>>,
    /// One prompt at a time.
    turn: Mutex<()>,
}

/// The D-Bus object.
#[derive(Clone, Debug)]
pub struct Agent {
    shared: Arc<Shared>,
}

impl Agent {
    pub fn new(settings: Settings) -> Self {
        Self { shared: Arc::new(Shared { settings, cancels: Mutex::default(), turn: Mutex::default() }) }
    }
}

#[zbus::interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl Agent {
    async fn begin_authentication(
        &self,
        action_id: String,
        message: String,
        icon_name: String,
        _details: HashMap<String, String>,
        cookie: String,
        identities: Vec<(String, HashMap<String, OwnedValue>)>,
    ) -> Result<(), PolkitError> {
        let shared = self.shared.clone();
        let req = Request { action_id, message, icon_name, cookie, identities };
        blocking::unblock(move || shared.authenticate(req)).await
    }

    async fn cancel_authentication(&self, cookie: String) {
        if let Some(tx) = self.shared.cancels.lock().expect("not poisoned").get(&cookie) {
            let _ = tx.send(Event::Cancel);
        }
    }
}

impl Shared {
    fn authenticate(&self, req: Request) -> Result<(), PolkitError> {
        let _turn = self.turn.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let accounts = Accounts::load();
        let me = my_uid().and_then(|u| accounts.user_name(u));
        let users = accounts.names(&req.identities, me.as_deref());
        if users.is_empty() {
            return Err(PolkitError::Failed("no account can authenticate this action".into()));
        }
        let Some(helper) = self.settings.helper.clone() else {
            return Err(PolkitError::Failed("polkit-agent-helper-1 not found".into()));
        };
        tracing::info!(action = %req.action_id, "authentication requested");
        let (tx, rx) = channel();
        self.cancels.lock().expect("not poisoned").insert(req.cookie.clone(), tx.clone());
        let result = Session::run(&self.settings, &helper, &req, users, tx, rx);
        self.cancels.lock().expect("not poisoned").remove(&req.cookie);
        match &result {
            Ok(()) => tracing::info!(action = %req.action_id, "authenticated"),
            Err(e) => tracing::info!(action = %req.action_id, "not authenticated: {e}"),
        }
        result
    }
}

/// A prompt process and the helper conversation for one request.
struct Session {
    prompt: Child,
    to_prompt: ChildStdin,
}

impl Session {
    fn run(
        settings: &Settings,
        helper_bin: &std::path::Path,
        req: &Request,
        users: Vec<String>,
        tx: Sender<Event>,
        rx: Receiver<Event>,
    ) -> Result<(), PolkitError> {
        let (cmd, args) =
            settings.prompt.split_first().ok_or_else(|| PolkitError::Failed("no prompt command".into()))?;
        let mut child = Command::new(cmd)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| PolkitError::Failed(format!("cannot show the prompt: {e}")))?;
        let to_prompt = child.stdin.take().expect("piped");
        let from_prompt = child.stdout.take().expect("piped");
        let ui_tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(from_prompt).lines() {
                let Ok(line) = line else { break };
                match serde_json::from_str::<FromPrompt>(&line) {
                    Ok(m) => {
                        let _ = ui_tx.send(Event::Ui(m));
                    }
                    Err(e) => tracing::warn!("prompt said {line:?}: {e}"),
                }
            }
            let _ = ui_tx.send(Event::UiClosed);
        });
        let mut s = Session { prompt: child, to_prompt };
        let mut user = users[0].clone();
        s.send(&ToPrompt::Show {
            action: req.action_id.clone(),
            message: req.message.clone(),
            icon: req.icon_name.clone(),
            identities: users.clone(),
            identity: user.clone(),
        });

        // Each helper run has a generation, so events of a stopped one are ignored.
        let mut generation = 0u64;
        let start = |user: &str, generation: u64| {
            let tx = tx.clone();
            Helper::start(helper_bin, user, &req.cookie, move |e| {
                let _ = tx.send(Event::Helper(generation, e));
            })
            .map_err(|e| PolkitError::Failed(format!("cannot run {}: {e}", helper_bin.display())))
        };
        let mut helper = Some(start(&user, generation)?);

        while let Ok(ev) = rx.recv() {
            match ev {
                Event::Cancel => {
                    s.close();
                    return Err(PolkitError::Cancelled("cancelled by polkit".into()));
                }
                Event::UiClosed | Event::Ui(FromPrompt::Cancel) => {
                    s.close();
                    return Err(PolkitError::Cancelled("dismissed".into()));
                }
                Event::Ui(FromPrompt::Answer { text }) => match helper.as_mut() {
                    Some(h) => {
                        s.send(&ToPrompt::Busy);
                        if let Err(e) = h.answer(&text) {
                            s.send(&ToPrompt::Error { text: e.to_string() });
                        }
                    }
                    None => s.send(&ToPrompt::Error { text: "Not ready yet, try again".into() }),
                },
                Event::Ui(FromPrompt::Identity { name }) => {
                    if users.contains(&name) && name != user {
                        user = name;
                        generation += 1;
                        drop(helper.take()); // stop the old conversation first
                        helper = Some(start(&user, generation)?);
                    }
                }
                Event::Helper(g, _) if g != generation => {}
                Event::Helper(_, e) => match e {
                    HelperEvent::Prompt { text, echo } => {
                        let text = if text.is_empty() { "Password:".into() } else { text };
                        s.send(&ToPrompt::Prompt { text, echo });
                    }
                    HelperEvent::Info(text) => s.send(&ToPrompt::Info { text }),
                    HelperEvent::Error(text) => s.send(&ToPrompt::Error { text }),
                    HelperEvent::Success => {
                        s.close();
                        return Ok(());
                    }
                    HelperEvent::Failure | HelperEvent::Exited => {
                        // Wrong password, or a helper that gave up: a fresh
                        // conversation (the old one's later events carry the
                        // old generation and are ignored).
                        s.send(&ToPrompt::Error { text: "That didn't work. Try again.".into() });
                        generation += 1;
                        drop(helper.take());
                        helper = Some(start(&user, generation)?);
                    }
                },
            }
        }
        s.close();
        Err(PolkitError::Cancelled("the agent stopped".into()))
    }

    fn send(&mut self, m: &ToPrompt) {
        let line = serde_json::to_string(m).expect("serializes");
        if writeln!(self.to_prompt, "{line}").and_then(|()| self.to_prompt.flush()).is_err() {
            tracing::warn!("the prompt went away");
        }
    }

    /// Ask the prompt to quit; make sure it does.
    fn close(&mut self) {
        self.send(&ToPrompt::Close);
        for _ in 0..30 {
            if matches!(self.prompt.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.prompt.kill();
        let _ = self.prompt.wait();
    }
}

/// The subject polkitd registers the agent for: this login session when
/// known, otherwise this process.
fn subject(conn: &zbus::blocking::Connection) -> (String, HashMap<String, OwnedValue>) {
    let owned = |v: Value<'_>| OwnedValue::try_from(v).expect("plain values convert");
    let session = std::env::var("XDG_SESSION_ID").ok().filter(|s| !s.is_empty()).or_else(|| {
        let login = zbus::blocking::Proxy::new(
            conn,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )
        .ok()?;
        let path: zbus::zvariant::OwnedObjectPath = login.call("GetSessionByPID", &(std::process::id())).ok()?;
        let s =
            zbus::blocking::Proxy::new(conn, "org.freedesktop.login1", path, "org.freedesktop.login1.Session").ok()?;
        s.get_property::<String>("Id").ok()
    });
    match session {
        Some(id) => ("unix-session".into(), HashMap::from([("session-id".into(), owned(Value::from(id)))])),
        None => {
            let start: u64 = std::fs::read_to_string("/proc/self/stat")
                .ok()
                .and_then(|s| s.rsplit_once(')').and_then(|(_, r)| r.split_whitespace().nth(19)?.parse().ok()))
                .unwrap_or(0);
            (
                "unix-process".into(),
                HashMap::from([
                    ("pid".into(), owned(Value::from(std::process::id()))),
                    ("start-time".into(), owned(Value::from(start))),
                ]),
            )
        }
    }
}

fn register(conn: &zbus::blocking::Connection) -> zbus::Result<()> {
    let authority = zbus::blocking::Proxy::new(conn, POLKIT_NAME, AUTHORITY_PATH, AUTHORITY_IFACE)?;
    let locale = std::env::var("LANG").unwrap_or_else(|_| "C".into());
    let subject = subject(conn);
    tracing::debug!(?subject, "registering");
    authority.call_method("RegisterAuthenticationAgent", &(subject, locale, AGENT_PATH))?;
    Ok(())
}

/// How [`serve`] connects.
#[derive(Clone, Debug, Default)]
pub struct ServeOptions {
    /// Use the session bus instead of the system bus (testing).
    pub session_bus: bool,
    /// Don't register with polkitd (testing).
    pub no_register: bool,
    /// Also own this bus name (testing, debugging).
    pub name: Option<String>,
}

/// Run the agent until the bus connection ends.
pub fn serve(settings: Settings, opts: &ServeOptions) -> anyhow::Result<()> {
    let conn =
        if opts.session_bus { zbus::blocking::Connection::session()? } else { zbus::blocking::Connection::system()? };
    conn.object_server().at(AGENT_PATH, Agent::new(settings))?;
    if let Some(n) = &opts.name {
        conn.request_name(n.as_str())?;
    }
    if opts.no_register {
        tracing::info!("serving {AGENT_PATH} without registering");
        loop {
            std::thread::park();
        }
    }
    let dbus = zbus::blocking::fdo::DBusProxy::new(&conn)?;
    loop {
        match register(&conn) {
            Ok(()) => tracing::info!("registered with polkit"),
            Err(e) => tracing::warn!("cannot register with polkit (is polkitd running?): {e}"),
        }
        // Register again whenever polkitd (re)starts.
        let changes = dbus.receive_name_owner_changed_with_args(&[(0, POLKIT_NAME)])?;
        for signal in changes {
            if signal.args().is_ok_and(|a| a.new_owner().is_some()) {
                break;
            }
        }
    }
}
