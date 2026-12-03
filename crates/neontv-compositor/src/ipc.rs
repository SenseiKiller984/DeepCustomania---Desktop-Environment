//! The compositor's side of the IPC bus: it provides the `grid`, `channel`,
//! `window`, `compositor` and `session` namespaces, follows configuration
//! changes live, and publishes window/channel events.

use crate::state::Neon;
use neontv_config::Config;
use neontv_config::path::{self, ConfigPath};
use neontv_grid::{Dir, View, WindowId};
use neontv_ipc::proto::{Id, RpcError, code};
use neontv_ipc::{Bridge, BridgeEvent};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Namespaces the compositor answers for.
pub const NAMESPACES: &[&str] = &[
    "grid",
    "channel",
    "window",
    "compositor",
    "session",
    "telemetry",
    "display",
    "keys",
    "remote",
    "boot",
    "picker",
    "power",
    "keyboard",
    "clipboard",
    "ime",
];

#[derive(Debug)]
pub(crate) enum Pending {
    ConfigGet,
    Ignore(String),
    /// The all-topics subscription that feeds the Bare Bones console.
    ConsoleSubscribe,
    /// A command typed at the console, answered there.
    Console(String),
    /// `neontv.stats` for the IPC monitor.
    Stats,
    /// Fire-and-forget; errors are expected (an optional component).
    Quiet,
    /// NeonBoot asking the sound service whether it runs.
    BootSound,
    /// NeonBoard's unread count.
    BoardState,
    /// NeonAvatar profiles.
    Profiles,
}

/// Connection to `neontvd` (optional: the compositor also runs standalone).
#[derive(Debug, Default)]
pub struct Ipc {
    bridge: Option<Bridge>,
    pending: HashMap<Id, Pending>,
    /// Subscription id of the console feed (`Some(None)` while requested).
    console_sub: Option<Option<u64>>,
}

impl Ipc {
    pub fn disabled() -> Self {
        Self::default()
    }

    pub fn connect(path: PathBuf, tx: smithay::reexports::calloop::channel::Sender<BridgeEvent>) -> Self {
        let bridge = Bridge::spawn(path, Duration::from_secs(1), move |ev| {
            let _ = tx.send(ev);
        });
        Self { bridge: Some(bridge), pending: HashMap::new(), console_sub: None }
    }

    pub fn socket_path(&self) -> Option<&Path> {
        self.bridge.as_ref().map(|b| b.path().as_path())
    }

    pub fn connected(&self) -> bool {
        self.bridge.as_ref().is_some_and(Bridge::is_connected)
    }

    pub(crate) fn call(&mut self, method: &str, params: Value, pending: Pending) {
        if let Some(b) = &self.bridge
            && let Ok(id) = b.call(method, params)
        {
            self.pending.insert(id, pending);
        }
    }

    /// Publish an event on the bus (dropped when not connected).
    pub fn emit(&mut self, topic: &str, data: Value) {
        if self.connected() {
            self.call("events.emit", json!({"topic": topic, "data": data}), Pending::Ignore("events.emit".into()));
        }
    }

    /// Ask the daemon for its message counters (answered in `on_ipc_stats`).
    pub fn request_stats(&mut self) {
        if self.connected() && !self.pending.values().any(|p| matches!(p, Pending::Stats)) {
            self.call("neontv.stats", Value::Null, Pending::Stats);
        }
    }

    /// Call a method of an optional component; failures are ignored.
    pub fn call_quietly(&mut self, method: &str, params: Value) {
        if self.connected() {
            self.call(method, params, Pending::Quiet);
        }
    }

    /// Forward a call we do not handle to the daemon.
    pub fn forward(&mut self, method: &str, params: Value) -> Result<(), String> {
        if !self.connected() {
            return Err(format!("{method}: neontvd is not running"));
        }
        self.call(method, params, Pending::Ignore(method.to_owned()));
        Ok(())
    }

    pub fn respond(&self, id: Id, result: Result<Value, RpcError>) {
        if let Some(b) = &self.bridge {
            let _ = b.respond(id, result);
        }
    }
}

/// Outcome of a local call.
#[derive(Debug)]
pub enum Local {
    Done(Result<Value, RpcError>),
    /// Answered later (screenshots).
    Deferred,
    NotLocal,
}

fn params<T: for<'de> Deserialize<'de> + Default>(v: &Value) -> Result<T, RpcError> {
    if v.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(v.clone()).map_err(RpcError::invalid_params)
}

impl Neon {
    pub fn on_bridge_event(&mut self, ev: BridgeEvent) {
        match ev {
            BridgeEvent::Connected => {
                tracing::info!("connected to neontvd");
                self.ipc.call(
                    "neontv.hello",
                    json!({"client": "neontv-compositor"}),
                    Pending::Ignore("neontv.hello".into()),
                );
                for ns in NAMESPACES {
                    self.ipc.call(
                        "provider.register",
                        json!({"namespace": ns}),
                        Pending::Ignore(format!("provider.register {ns}")),
                    );
                }
                self.ipc.call(
                    "events.subscribe",
                    json!({"topics": ["config.changed", "sound.spectrum", "theme.changed", "icons.changed", "board.changed", "profile.changed", "mixer.osd", "media.command"]}),
                    Pending::Ignore("events.subscribe".into()),
                );
                self.ipc.call("config.get", json!({}), Pending::ConfigGet);
                self.ipc.call("board.state", Value::Null, Pending::BoardState);
                self.ipc.call("profile.list", Value::Null, Pending::Profiles);
                self.ipc.console_sub = None;
                self.sync_console_feed();
            }
            BridgeEvent::Disconnected(reason) => {
                tracing::info!("neontvd not reachable ({reason}); running with local configuration")
            }
            BridgeEvent::Response(r) => {
                let pending = r.id.as_ref().and_then(|id| self.ipc.pending.remove(id));
                match (pending, r.into_result()) {
                    (Some(Pending::ConfigGet), Ok(v)) => match serde_json::from_value::<Config>(v) {
                        Ok(cfg) => {
                            self.boot.config_loaded = true;
                            self.apply_config(cfg)
                        }
                        Err(e) => tracing::warn!("configuration from neontvd did not parse: {e}"),
                    },
                    (Some(Pending::ConfigGet), Err(e)) => tracing::warn!("config.get failed: {e}"),
                    (Some(Pending::ConsoleSubscribe), Ok(v)) => {
                        let id = v.get("subscription").and_then(Value::as_u64);
                        self.ipc.console_sub = id.map(Some);
                        // Bare Bones may have been left while we waited.
                        self.sync_console_feed();
                    }
                    (Some(Pending::Stats), Ok(v)) => self.on_ipc_stats(&v),
                    (Some(Pending::BootSound), r) => self.boot_sound_answer(r.map_err(|e| e.to_string())),
                    (Some(Pending::BoardState), Ok(v)) => self.board_unread_from(&v),
                    (Some(Pending::Profiles), Ok(v)) => self.profiles_loaded(v),
                    (Some(Pending::Console(method)), r) => {
                        self.console_result(&method, r);
                    }
                    (Some(Pending::Ignore(what)), Err(e)) => tracing::warn!("{what}: {e}"),
                    _ => {}
                }
            }
            BridgeEvent::Event(ev) => {
                if self.console_active() && self.ipc.console_sub.is_some() && ev.topic != "sound.spectrum" {
                    self.console.event(&ev.topic, &ev.data);
                    self.dirty = true;
                }
                match ev.topic.as_str() {
                    "config.changed" => self.apply_changes(&ev.data),
                    "board.changed" => self.board_unread_from(&ev.data),
                    "mixer.osd" | "media.command" => self.show_osd(&ev.topic, &ev.data),
                    "profile.changed" => self.ipc.call("profile.list", Value::Null, Pending::Profiles),
                    // The active pack was re-installed: same name, new files.
                    "theme.changed" | "icons.changed" if ev.data["reinstalled"] == true => {
                        tracing::info!("{} re-installed; reloading assets", ev.data["pack"]);
                        self.assets = neontv_assets::AssetEngine::new(&self.cfg);
                        self.dirty = true;
                    }
                    "sound.spectrum" => {
                        let bands: Vec<f32> = ev.data["bands"]
                            .as_array()
                            .map(|a| a.iter().filter_map(|v| v.as_f64().map(|f| f as f32)).collect())
                            .unwrap_or_default();
                        self.spectrum = Some((bands, self.now()));
                        self.dirty = true;
                    }
                    _ => {}
                }
            }
            BridgeEvent::Call(req) => {
                if self.console_active() && self.cfg.barebones.show_ipc_traffic {
                    self.console.call(&req.method, req.params());
                    self.dirty = true;
                }
                let Some(id) = req.id.clone() else {
                    let _ = self.call_local(&req.method, req.params(), None);
                    return;
                };
                match self.call_local(&req.method, req.params(), Some(id.clone())) {
                    Local::Done(r) => self.ipc.respond(id, r),
                    Local::Deferred => {}
                    Local::NotLocal => self.ipc.respond(id, Err(RpcError::method_not_found(&req.method))),
                }
            }
        }
    }

    /// Apply `config.changed` leaf changes to the local copy.
    fn apply_changes(&mut self, data: &Value) {
        let mut value = self.cfg_value.clone();
        for c in data.get("changes").and_then(Value::as_array).into_iter().flatten() {
            let Some(p) = c.get("path").and_then(Value::as_str).and_then(|p| p.parse::<ConfigPath>().ok()) else {
                continue;
            };
            match c.get("new") {
                Some(Value::Null) | None => {
                    path::remove(&mut value, &p);
                }
                Some(v) => {
                    let _ = path::set(&mut value, &p, v.clone());
                }
            }
        }
        match serde_json::from_value::<Config>(value) {
            Ok(cfg) => self.apply_config(cfg),
            Err(e) => tracing::warn!("cannot apply configuration change: {e}"),
        }
    }

    /// Apply a complete configuration live.
    pub fn apply_config(&mut self, cfg: Config) {
        let keyboard_changed = cfg.input.keyboard != self.cfg.input.keyboard;
        let display_changed = cfg.display != self.cfg.display;
        let input_changed = cfg.input != self.cfg.input;
        self.cfg = cfg;
        self.cfg_value = serde_json::to_value(&self.cfg).expect("config serializes");
        let now = self.now();
        self.grid.reconfigure(&self.cfg, now);
        // Theme packs, icon packs, fonts and frame settings hot-swap here.
        if self.assets.reconfigure(&self.cfg) {
            tracing::info!("assets reloaded (theme {:?}, icons {:?})", self.cfg.theme.pack, self.cfg.icons.pack);
        }
        let (hotkeys, errors) = crate::hotkeys::Hotkeys::from_config(&self.cfg);
        for e in errors {
            tracing::warn!("hotkey {e}");
        }
        if hotkeys.is_empty() && self.cfg.hotkeys.enabled {
            tracing::warn!("no usable hotkeys configured");
        }
        self.hotkeys = hotkeys;
        self.update_lid_inhibitor();
        if input_changed && let crate::backend::Backend::Udev(u) = &mut self.backend {
            u.reconfigure_input(&self.cfg);
        }
        if keyboard_changed {
            let kb = self.cfg.input.keyboard.clone();
            let keyboard = self.seat.get_keyboard().expect("keyboard");
            let xkb = smithay::input::keyboard::XkbConfig {
                rules: &kb.rules,
                model: &kb.model,
                layout: &kb.layout,
                variant: &kb.variant,
                options: Some(kb.options.clone()),
            };
            if let Err(e) = keyboard.set_xkb_config(self, xkb) {
                tracing::warn!("keyboard layout {:?}: {e:?}", kb.layout);
            }
            keyboard.change_repeat_info(kb.repeat_rate as i32, kb.repeat_delay as i32);
            // A new keymap starts on its first layout.
            self.kbd_layout = 0;
        }
        if display_changed {
            crate::backend::reconfigure(self);
            self.update_night_light();
        }
        self.configure_all();
        self.update_focus();
        self.sync_console_feed();
        let autostart = self.autostart_specs();
        self.autostart.reconcile(&autostart);
        // neontvd's configuration is in: autostart may begin.
        self.autostart.arm();
        self.dirty = true;
    }

    /// The Bare Bones console is showing.
    pub fn console_active(&self) -> bool {
        self.cfg.shell.home == neontv_config::schema::HomeSurface::Tty
    }

    /// Subscribe to every topic while the console shows bus traffic, and
    /// drop the subscription otherwise.
    fn sync_console_feed(&mut self) {
        if !self.ipc.connected() {
            return;
        }
        let want = self.console_active() && self.cfg.barebones.show_ipc_traffic;
        match (want, self.ipc.console_sub) {
            (true, None) => {
                self.ipc.console_sub = Some(None);
                self.ipc.call("events.subscribe", json!({"topics": ["**"]}), Pending::ConsoleSubscribe);
            }
            (false, Some(Some(id))) => {
                self.ipc.console_sub = None;
                self.ipc.call(
                    "events.unsubscribe",
                    json!({"subscription": id}),
                    Pending::Ignore("events.unsubscribe".into()),
                );
            }
            _ => {}
        }
    }

    /// Run a line typed at the console.
    pub fn console_command(&mut self, line: &str) {
        use crate::console::{LineKind, parse_command};
        self.dirty = true;
        let (method, params) = match parse_command(line) {
            Ok(c) => c,
            Err(e) => return self.console.push(LineKind::Error, e),
        };
        match self.call_local(&method, &params, None) {
            Local::Done(r) => self.console_result(&method, r),
            Local::Deferred => self.console.push(LineKind::Result, format!("{method}: started")),
            Local::NotLocal => {
                if self.ipc.connected() {
                    self.ipc.call(&method, params, Pending::Console(method.clone()));
                } else {
                    self.console.push(LineKind::Error, format!("{method}: neontvd is not running"));
                }
            }
        }
    }

    fn console_result(&mut self, method: &str, r: Result<Value, RpcError>) {
        use crate::console::{LineKind, compact};
        match r {
            Ok(v) => self.console.push(LineKind::Result, format!("{method} {}", compact(&v))),
            Err(e) => self.console.push(LineKind::Error, format!("{method}: {}", e.message)),
        }
        self.dirty = true;
    }

    /// Run a method from a hotkey or corner button: locally when it is ours,
    /// otherwise through neontvd.
    pub fn invoke(&mut self, method: &str, params: Value) {
        match self.call_local(method, &params, None) {
            Local::Done(Err(e)) => tracing::warn!("{method}: {}", e.message),
            Local::Done(Ok(_)) | Local::Deferred => {}
            Local::NotLocal => {
                if let Err(e) = self.ipc.forward(method, params) {
                    tracing::warn!("{e}");
                }
            }
        }
    }

    fn state_json(&self) -> Value {
        let now = self.now();
        let frame = self.grid.frame(now);
        json!({
            "view": self.grid.view(),
            "page": self.grid.page(),
            "pages": self.grid.pages(),
            "selection": self.grid.selection(),
            "hover": self.grid.hover(),
            "layout": self.grid.layout,
            "tiles": frame.tiles,
            "drag": self.grid.drag(),
            "preview": frame.preview,
        })
    }

    fn channels_json(&self) -> Value {
        json!(
            self.grid
                .channels
                .iter()
                .map(|c| json!({
                    "id": c.id, "kind": c.kind, "title": c.title, "app_id": c.app_id, "pinned": c.pinned,
                    "page": c.page, "slot": c.slot, "preview": c.preview,
                    "windows": c.windows.iter().map(|w| w.0).collect::<Vec<_>>(),
                    "overlays": c.overlays.iter().map(|w| w.0).collect::<Vec<_>>(),
                    "focused": self.grid.focused_channel() == Some(c.id.as_str()),
                }))
                .collect::<Vec<_>>()
        )
    }

    fn windows_json(&self) -> Value {
        let focus = self.seat.get_keyboard().and_then(|k| k.current_focus());
        json!(
            self.windows
                .iter()
                .map(|(id, e)| {
                    let g = e.window.geometry();
                    let focused =
                        focus.as_ref().is_some_and(|f| e.window.toplevel().is_some_and(|t| t.wl_surface() == f));
                    let screen = e.channel.as_deref().and_then(|c| self.screen_of_channel(c)).map(|s| s.name.clone());
                    json!({
                        "id": id.0, "app_id": e.info.app_id, "title": e.info.title, "channel": e.channel,
                        "presentation": e.presentation, "assigned": e.assigned, "focused": focused, "screen": screen,
                        "geometry": {"x": g.loc.x, "y": g.loc.y, "w": g.size.w, "h": g.size.h},
                    })
                })
                .collect::<Vec<_>>()
        )
    }

    /// Methods the compositor implements.
    pub fn call_local(&mut self, method: &str, p: &Value, reply: Option<Id>) -> Local {
        let now = self.now();
        let r: Result<Value, RpcError> = match method {
            "grid.home" => {
                self.go_home();
                Ok(self.state_json())
            }
            "grid.page" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    delta: Option<i32>,
                    index: Option<u32>,
                }
                match params::<P>(p) {
                    Ok(P { index: Some(i), .. }) => {
                        self.grid.set_page(i, now);
                        Ok(json!({"page": self.grid.page()}))
                    }
                    Ok(P { delta, .. }) => {
                        self.grid.flip(delta.unwrap_or(1), now);
                        self.ipc.emit("grid.page", json!({"page": self.grid.page()}));
                        Ok(json!({"page": self.grid.page()}))
                    }
                    Err(e) => Err(e),
                }
            }
            "grid.select" => {
                #[derive(Deserialize)]
                struct P {
                    direction: Dir,
                }
                serde_json::from_value::<P>(p.clone())
                    .map_err(RpcError::invalid_params)
                    .map(|p| json!({"selection": self.grid.navigate(p.direction, now)}))
            }
            "grid.activate" => {
                let a = self.grid.activate_selection(now);
                let out = json!({"action": a});
                self.perform(a);
                Ok(out)
            }
            "grid.state" => Ok(self.state_json()),
            "telemetry.get" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    history: bool,
                }
                params::<P>(p).map(|P { history }| self.telemetry_json(history))
            }
            "channel.list" => Ok(self.channels_json()),
            "channel.preview" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    channel: String,
                }
                params::<P>(p).and_then(|P { channel }| {
                    self.preview_channel(&channel).map_err(|e| RpcError::new(code::NOT_FOUND, e))?;
                    Ok(self.state_json())
                })
            }
            "grid.grab" => {
                let picked = self.grab_toggle();
                Ok(json!({"grabbed": picked, "state": self.state_json()}))
            }
            "compositor.button" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    button: Option<u32>,
                    pressed: bool,
                }
                params::<P>(p).map(|P { button, pressed }| {
                    let state = if pressed {
                        smithay::backend::input::ButtonState::Pressed
                    } else {
                        smithay::backend::input::ButtonState::Released
                    };
                    self.pointer_button(button.unwrap_or(0x110), state, now as u32);
                    json!({"view": self.grid.view(), "drag": self.grid.drag()})
                })
            }
            "channel.open" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    channel: Option<String>,
                    page: Option<u32>,
                    slot: Option<u32>,
                }
                match params::<P>(p) {
                    Ok(P { channel: Some(c), .. }) => self
                        .open_channel(&c)
                        .map(|()| json!({"channel": c}))
                        .map_err(|e| RpcError::new(code::NOT_FOUND, e)),
                    Ok(P { page, slot: Some(s), .. }) => {
                        let page = page.unwrap_or(self.grid.page());
                        match self.grid.channels.at(page, s).map(|c| c.id.clone()) {
                            Some(c) => self
                                .open_channel(&c)
                                .map(|()| json!({"channel": c}))
                                .map_err(|e| RpcError::new(code::NOT_FOUND, e)),
                            None => Err(RpcError::new(code::NOT_FOUND, format!("page {page} slot {s} is empty"))),
                        }
                    }
                    Ok(_) => Err(RpcError::invalid_params("give \"channel\" or \"slot\"")),
                    Err(e) => Err(e),
                }
            }
            "channel.close" => {
                self.close_channel();
                Ok(json!(true))
            }
            "channel.move" => {
                #[derive(Deserialize)]
                struct P {
                    channel: String,
                    page: u32,
                    slot: u32,
                }
                match serde_json::from_value::<P>(p.clone()) {
                    Ok(P { channel, page, slot }) => {
                        self.dirty = true;
                        self.grid
                            .channels
                            .move_channel(&channel, page, slot)
                            .map(|()| json!(true))
                            .map_err(|e| RpcError::new(code::NOT_FOUND, e))
                    }
                    Err(e) => Err(RpcError::invalid_params(e)),
                }
            }
            "window.list" => Ok(self.windows_json()),
            "window.close" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    id: Option<u64>,
                }
                match params::<P>(p) {
                    Ok(P { id }) => {
                        let target = id.map(WindowId).or_else(|| {
                            let View::Focus(c) = self.grid.view() else { return None };
                            let ch = self.grid.channels.get(c)?;
                            ch.overlays.last().or(ch.windows.last()).copied()
                        });
                        match target.and_then(|t| self.windows.get(&t)) {
                            Some(e) => {
                                if let Some(t) = e.window.toplevel() {
                                    t.send_close();
                                }
                                Ok(json!(true))
                            }
                            None => Err(RpcError::new(code::NOT_FOUND, "no such window (and no focused window)")),
                        }
                    }
                    Err(e) => Err(e),
                }
            }
            "window.focus" => {
                #[derive(Deserialize)]
                struct P {
                    id: u64,
                }
                match serde_json::from_value::<P>(p.clone()) {
                    Ok(P { id }) => self
                        .activate_window(WindowId(id))
                        .map(|()| json!(true))
                        .map_err(|e| RpcError::new(code::NOT_FOUND, e)),
                    Err(e) => Err(RpcError::invalid_params(e)),
                }
            }
            "compositor.state" => Ok(json!({
                "backend": self.backend.name(),
                "wayland_display": self.socket_name.to_string_lossy(),
                "xwayland_display": self.xwayland_display.map(|n| format!(":{n}")),
                "output": {"width": self.grid.layout.output.w, "height": self.grid.layout.output.h},
                "windows": self.windows.len(),
                "channels": self.grid.channels.iter().count(),
                "ipc": self.ipc.connected(),
                "locked": self.locked(),
                "shader": self.shader.to_json(self.assets.shader_path()),
                "board_unread": self.board_unread,
                "osd": self.osd_now().map(|(o, _)| o.caption()),
                "profile": self.profiles.list["active"],
            })),
            "compositor.pointer" | "compositor.click" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    x: Option<f64>,
                    y: Option<f64>,
                    button: Option<u32>,
                }
                match params::<P>(p) {
                    Ok(P { x, y, button }) => {
                        let t = self.now() as u32;
                        if let (Some(x), Some(y)) = (x, y) {
                            self.pointer_motion_to((x, y).into(), t);
                        }
                        if method == "compositor.click" {
                            let b = button.unwrap_or(crate::input::BTN_LEFT);
                            self.pointer_button(b, smithay::backend::input::ButtonState::Pressed, t);
                            self.pointer_button(b, smithay::backend::input::ButtonState::Released, t);
                        }
                        Ok(
                            json!({"x": self.pointer_location.x, "y": self.pointer_location.y, "hover": self.grid.hover()}),
                        )
                    }
                    Err(e) => Err(e),
                }
            }
            "compositor.key" => {
                // Synthetic key presses (evdev codes) for testing and automation:
                // all codes are pressed in order, then released in reverse.
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    codes: Vec<u32>,
                }
                match params::<P>(p) {
                    Ok(P { codes }) if !codes.is_empty() => {
                        let t = self.now() as u32;
                        for c in &codes {
                            self.key((c + 8).into(), smithay::backend::input::KeyState::Pressed, t);
                        }
                        for c in codes.iter().rev() {
                            self.key((c + 8).into(), smithay::backend::input::KeyState::Released, t);
                        }
                        Ok(
                            json!({"view": self.grid.view(), "selection": self.grid.selection(), "mode": self.cfg.general.mode}),
                        )
                    }
                    Ok(_) => Err(RpcError::invalid_params("codes must list evdev key codes")),
                    Err(e) => Err(e),
                }
            }
            "compositor.gesture" => {
                // A touchpad gesture, as if from libinput (in `steps` updates).
                #[derive(Deserialize)]
                #[serde(default)]
                struct P {
                    kind: String,
                    fingers: u32,
                    dx: f64,
                    dy: f64,
                    scale: f64,
                    cancelled: bool,
                    steps: u32,
                }
                impl Default for P {
                    fn default() -> Self {
                        Self {
                            kind: "swipe".into(),
                            fingers: 3,
                            dx: 0.0,
                            dy: 0.0,
                            scale: 1.0,
                            cancelled: false,
                            steps: 5,
                        }
                    }
                }
                match params::<P>(p) {
                    Ok(g) => {
                        let kind = match g.kind.as_str() {
                            "swipe" => Some(crate::gestures::Kind::Swipe),
                            "pinch" => Some(crate::gestures::Kind::Pinch),
                            "hold" => Some(crate::gestures::Kind::Hold),
                            _ => None,
                        };
                        match kind {
                            None => Err(RpcError::invalid_params("kind is swipe, pinch or hold")),
                            Some(kind) => {
                                let t = self.now() as u32;
                                self.gesture_begin(kind, g.fingers.max(1), t);
                                let n = g.steps.max(1);
                                for i in 1..=n {
                                    let f = f64::from(i) / f64::from(n);
                                    let delta = (g.dx / f64::from(n), g.dy / f64::from(n)).into();
                                    self.gesture_update(delta, 1.0 + (g.scale - 1.0) * f, 0.0, t + i);
                                }
                                self.gesture_end(g.cancelled, t + n + 1);
                                Ok(json!({"view": self.grid.view(), "page": self.grid.page()}))
                            }
                        }
                    }
                    Err(e) => Err(e),
                }
            }
            "compositor.screenshot" => {
                #[derive(Deserialize)]
                struct P {
                    path: PathBuf,
                    #[serde(default)]
                    cursor: bool,
                    #[serde(default)]
                    output: Option<String>,
                }
                match serde_json::from_value::<P>(p.clone()) {
                    Ok(P { output: Some(o), .. }) if !self.all_outputs().iter().any(|x| x.name() == o) => {
                        Err(RpcError::new(code::NOT_FOUND, format!("no screen {o:?}")))
                    }
                    Ok(P { path, cursor, output }) => {
                        self.screencopy.screenshots.push(crate::screencopy::ScreenshotRequest {
                            path,
                            cursor,
                            output,
                            reply,
                        });
                        self.dirty = true;
                        return Local::Deferred;
                    }
                    Err(e) => Err(RpcError::invalid_params(e)),
                }
            }
            "session.autostart" => Ok(self.autostart.to_json()),
            "display.list" => Ok(self.display_list()),
            "keys.state" => Ok(self.keys_state()),
            "remote.state" => Ok(self.remotes_json()),
            "boot.state" => Ok(self.boot_state()),
            "picker.state" => Ok(self.profiles_json()),
            "power.state" => Ok(self.power_json()),
            "keyboard.state" => Ok(self.keyboard_json()),
            "ime.state" => Ok(self.ime_json()),
            "clipboard.list" => Ok(self.clipboard_json()),
            "clipboard.text" => {
                let entry = match p.get("id").and_then(Value::as_u64) {
                    Some(id) => self.clipboard.find(id),
                    None => self.clipboard.history.front(),
                };
                match entry {
                    Some(e) => Ok(json!({"id": e.id, "text": e.text(), "kind": e.kind()})),
                    None => Err(RpcError::new(code::NOT_FOUND, "nothing copied")),
                }
            }
            "clipboard.set" => match p.get("text").and_then(Value::as_str) {
                Some(t) => Ok(json!({"id": self.clipboard_set_text(t)})),
                None => Err(RpcError::invalid_params("`text` is required")),
            },
            "clipboard.use" => match p.get("id").and_then(Value::as_u64) {
                Some(id) => self
                    .clipboard_use(id)
                    .map(|()| self.clipboard_json())
                    .map_err(|e| RpcError::new(code::NOT_FOUND, e)),
                None => Err(RpcError::invalid_params("`id` is required")),
            },
            "clipboard.delete" | "clipboard.pin" => match p.get("id").and_then(Value::as_u64) {
                None => Err(RpcError::invalid_params("`id` is required")),
                Some(id) => match self.clipboard.history.iter().position(|e| e.id == id) {
                    None => Err(RpcError::new(code::NOT_FOUND, format!("no copy {id}"))),
                    Some(i) => {
                        if method == "clipboard.delete" {
                            self.clipboard.history.remove(i);
                        } else {
                            self.clipboard.history[i].pinned = p.get("pinned").and_then(Value::as_bool).unwrap_or(true);
                        }
                        self.dirty = true;
                        Ok(self.clipboard_json())
                    }
                },
            },
            "clipboard.clear" => {
                self.clipboard.history.retain(|e| e.pinned);
                self.dirty = true;
                Ok(self.clipboard_json())
            }
            "clipboard.show" | "clipboard.hide" => {
                self.clipboard_overlay(method == "clipboard.show");
                Ok(self.clipboard_json())
            }
            "keyboard.next" => {
                let delta = p.get("delta").and_then(Value::as_i64).unwrap_or(1) as i32;
                match self.next_keyboard_layout(delta) {
                    Ok(()) => Ok(self.keyboard_json()),
                    Err(e) => Err(RpcError::new(code::INVALID_PARAMS, e)),
                }
            }
            "keyboard.set" => match p.get("index").and_then(Value::as_u64) {
                None => Err(RpcError::invalid_params("`index` is required")),
                Some(i) => match self.set_keyboard_layout(i as u32) {
                    Ok(()) => Ok(self.keyboard_json()),
                    Err(e) => Err(RpcError::new(code::INVALID_PARAMS, e)),
                },
            },
            "power.profile" => match p.get("profile").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                None => Err(RpcError::invalid_params("`profile` is required")),
                Some(profile) => self
                    .set_power_profile(profile)
                    .map(|()| self.power_json())
                    .map_err(|e| RpcError::new(code::INVALID_PARAMS, e)),
            },
            "power.lid" => match p.get("closed").and_then(Value::as_bool) {
                None => Err(RpcError::invalid_params("`closed` is required")),
                Some(closed) => {
                    self.lid_changed(closed);
                    Ok(self.power_json())
                }
            },
            "power.action" => {
                let name = p.get("action").and_then(Value::as_str).unwrap_or_default();
                match serde_json::from_value::<neontv_config::schema::PowerAction>(json!(name)) {
                    Ok(action) => {
                        self.power_action(action);
                        Ok(self.power_json())
                    }
                    Err(_) => {
                        Err(RpcError::invalid_params("action is nothing, blank, lock, suspend, hibernate or poweroff"))
                    }
                }
            }
            "picker.open" => {
                if self.profiles.all().is_empty() {
                    Err(RpcError::new(code::NOT_FOUND, "no profiles"))
                } else {
                    self.open_picker();
                    Ok(self.profiles_json())
                }
            }
            "picker.close" => {
                self.close_picker();
                Ok(self.profiles_json())
            }
            "boot.run" => {
                self.boot_start();
                Ok(self.boot_state())
            }
            "boot.continue" => {
                let force = p.get("force").and_then(Value::as_bool).unwrap_or(false);
                self.boot_continue(force).map_err(|e| RpcError::new(code::INVALID_PARAMS, e))
            }
            "remote.inject" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    player: Option<usize>,
                    events: Vec<Value>,
                }
                params::<P>(p).and_then(|P { player, events }| {
                    self.remote_inject(player.unwrap_or(1), &events).map_err(RpcError::invalid_params)
                })
            }
            "remote.calibrate" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    corner: String,
                }
                params::<P>(p).and_then(|P { corner }| {
                    self.remote_calibrate(&corner).map_err(|e| RpcError::new(code::INVALID_PARAMS, e))
                })
            }
            "keys.show" | "keys.hide" | "keys.toggle" => {
                let show = match method {
                    "keys.show" => true,
                    "keys.hide" => false,
                    _ => !self.keys.visible,
                };
                if show && !self.cfg.keys.enabled {
                    Err(RpcError::new(code::INVALID_PARAMS, "keys.enabled is off"))
                } else {
                    self.keys_show(show, false);
                    Ok(self.keys_state())
                }
            }
            "keys.press" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    key: String,
                }
                params::<P>(p).and_then(|P { key }| {
                    let k = crate::keys::Key::from_name(&key)
                        .ok_or_else(|| RpcError::invalid_params(format!("unknown key {key:?}")))?;
                    self.keys_press(&k);
                    Ok(self.keys_state())
                })
            }
            "keys.type" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    text: String,
                }
                params::<P>(p).map(|P { text }| {
                    self.keys_type(&text);
                    self.keys_state()
                })
            }
            "compositor.tablet" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    x: f64,
                    y: f64,
                    pressure: Option<f64>,
                    down: bool,
                    out: bool,
                }
                params::<P>(p).map(|P { x, y, pressure, down, out }| {
                    let pressure = pressure.unwrap_or(if down { 0.5 } else { 0.0 });
                    self.virtual_pen((x, y).into(), pressure, down, out)
                })
            }
            "display.identify" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    seconds: Option<f64>,
                }
                params::<P>(p).map(|P { seconds }| {
                    self.displays.identify_until_ms = self.now() + seconds.unwrap_or(3.0).clamp(0.5, 30.0) * 1000.0;
                    self.dirty = true;
                    json!({"screens": self.all_outputs().iter().map(|o| o.name()).collect::<Vec<_>>()})
                })
            }
            "compositor.console" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    lines: Option<usize>,
                    run: Option<String>,
                }
                params::<P>(p).map(|P { lines, run }| {
                    if let Some(cmd) = run {
                        self.console.push(crate::console::LineKind::Input, &cmd);
                        self.console_command(&cmd);
                    }
                    let lines: Vec<Value> = self
                        .console
                        .tail(lines.unwrap_or(50))
                        .map(|(k, t)| json!({"kind": k.marker(), "text": t}))
                        .collect();
                    json!({"active": self.console_active(), "input": self.console.input, "lines": lines})
                })
            }
            "session.exit" => {
                tracing::info!("session.exit requested");
                self.loop_signal.stop();
                Ok(json!(true))
            }
            "process.spawn" => {
                // Handled here when it comes from a hotkey so children get
                // WAYLAND_DISPLAY/DISPLAY of this session.
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    cmd: Vec<String>,
                    terminal: bool,
                }
                match params::<P>(p) {
                    Ok(P { cmd, terminal }) => {
                        let mut argv = if terminal { self.cfg.session.terminal.clone() } else { Vec::new() };
                        argv.extend(cmd);
                        self.spawn(&argv)
                            .map(|pid| json!({"pid": pid}))
                            .map_err(|e| RpcError::new(code::IO_ERROR, e.to_string()))
                    }
                    Err(e) => Err(e),
                }
            }
            _ => return Local::NotLocal,
        };
        self.dirty = true;
        Local::Done(r)
    }
}
