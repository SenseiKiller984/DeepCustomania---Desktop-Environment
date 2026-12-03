//! `neontv-settings`: the Options channel.
//!
//! Pages of items (`settings_menu.pages`, four by default); each item edits
//! part of the configuration. Rows are generated from `config.keys` (type,
//! description, allowed values and ranges) so every key is editable, with
//! dedicated panels for theme and icon packs, accent colours, modes, sound
//! cues, hotkeys and system information. Every change applies live and is
//! saved to the user's `neontv.toml`. The `settings` namespace drives it from
//! scripts and tests.

pub mod bluez;
pub mod catalog;
pub mod keyboard;
pub mod screens;

mod ui {
    slint::slint! {
        #[edition = "1.19"]
        export { OptionsWindow, ItemTile, Row, PackCard, ModeCard, Pair, Palette, ScreenBox, Choice, RemoteCard, ProfileCard, PartChoice, MixDevice, MixStream, KbLayout, KbFamily } from "../ui/options.slint";
    }
}

use catalog::{Extra, Item, Row, RowKind, number_value};
use neontv_assets::theme::{Palette, Theme};
use neontv_config::Config;
use neontv_ipc::BridgeEvent;
use neontv_ipc::proto::{RpcError, code};
use neontv_ui::{App, Calls, UiTheme, color, with_app};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use ui::OptionsWindow;

/// Wayland app id the Options channel matches.
pub const APP_ID: &str = "org.neontv.Settings";

/// Accent colours offered on the Theme item.
pub const ACCENTS: &[&str] = &["#ff2bd6", "#00e5ff", "#39ff14", "#ffb020", "#ff3860", "#9b5cff", "#ff6a3d", "#f2ecff"];

#[derive(clap::Parser, Debug, Default)]
#[command(name = "neontv-settings", version, about = "NeonTV Options")]
pub struct Args {
    /// neontvd socket (default: $NEONTV_SOCKET or the runtime directory).
    #[arg(long, value_name = "PATH")]
    pub socket: Option<PathBuf>,
    /// Open this item first (`display`, `theme`, …).
    #[arg(long, value_name = "ITEM")]
    pub item: Option<String>,
}

#[derive(Debug)]
enum Pending {
    Config,
    Keys,
    Packs,
    Modes,
    Displays,
    Remotes,
    Profiles,
    /// `mixer.state` (or a change's answer).
    Mixer,
    /// The compositor's `power.state`.
    Power,
    /// A profile was made: edit it.
    ProfileMade,
    Info(&'static str),
    Set(String),
    Ignore(String),
}

/// Number edits are coalesced for this long (sliders fire continuously).
const NUMBER_DEBOUNCE: Duration = Duration::from_millis(180);

pub struct Options {
    ui: slint::Weak<OptionsWindow>,
    calls: Calls<Pending>,
    connected: bool,
    cfg_value: Value,
    cfg: Config,
    keys: Vec<Value>,
    page: usize,
    item: Option<&'static Item>,
    packs: Vec<Value>,
    modes: Vec<Value>,
    info: BTreeMap<&'static str, Value>,
    status: String,
    numbers: BTreeMap<String, Value>,
    number_timer: slint::Timer,
    initial_item: Option<String>,
    /// `display.list` from the compositor, and the selected screen.
    displays: Value,
    screen_sel: Option<String>,
    /// NeonRemote: BlueZ (on its own thread) and the compositor's view.
    bt: Option<bluez::Worker>,
    bt_snap: bluez::Snapshot,
    bt_error: Option<String>,
    bt_busy: Option<String>,
    remotes: Value,
    /// NeonAvatar: `profile.list`, the profile in the studio and its part.
    profiles: Value,
    studio_id: Option<String>,
    studio_part: String,
    /// NeonMixer: the sound service's `mixer.state`.
    mixer: Value,
    /// NeonPower: the compositor's `power.state`.
    power: Value,
    /// Keyboard: the XKB registry (read once), the layout picked for its
    /// variants, and the search for a layout to add.
    kb_registry: Option<keyboard::Registry>,
    kb_sel: usize,
    kb_query: String,
    /// The keyboard strings last sent, until neontvd's copy has them.
    kb_pending: Option<(String, String, String)>,
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Options")
            .field("item", &self.item.map(|i| i.id))
            .field("page", &self.page)
            .finish_non_exhaustive()
    }
}

pub fn main_with_args(args: Args) -> anyhow::Result<()> {
    neontv_ui::init_logging();
    let ui = OptionsWindow::new()?;
    if let Err(e) = slint::set_xdg_app_id(APP_ID) {
        tracing::warn!("cannot set the app id: {e}");
    }
    let bridge = neontv_ui::connect::<Options>(args.socket.clone());
    neontv_ui::install(Options {
        ui: ui.as_weak(),
        calls: Calls::new(bridge),
        connected: false,
        cfg_value: serde_json::to_value(Config::default())?,
        cfg: Config::default(),
        keys: Vec::new(),
        page: 0,
        item: None,
        packs: Vec::new(),
        modes: Vec::new(),
        info: BTreeMap::new(),
        status: "Connecting to neontvd…".into(),
        numbers: BTreeMap::new(),
        number_timer: slint::Timer::default(),
        initial_item: args.item,
        displays: Value::Null,
        screen_sel: None,
        bt: None,
        bt_snap: bluez::Snapshot::default(),
        bt_error: None,
        bt_busy: None,
        remotes: Value::Null,
        profiles: Value::Null,
        studio_id: None,
        studio_part: "face".into(),
        mixer: Value::Null,
        power: Value::Null,
        kb_registry: None,
        kb_sel: 0,
        kb_query: String::new(),
        kb_pending: None,
    });
    wire(&ui);
    with_app::<Options, _>(Options::refresh);
    ui.run()?;
    if let Some(o) = neontv_ui::take_app::<Options>() {
        o.calls.bridge().shutdown();
    }
    Ok(())
}

/// Run on the installed app (UI callbacks).
fn go(f: impl FnOnce(&mut Options)) {
    let _ = with_app::<Options, _>(f);
}

fn wire(ui: &OptionsWindow) {
    ui.on_back(|| go(Options::back));
    ui.on_open_item(|id| go(|o| o.open(&id)));
    ui.on_flip(|d| go(|o| o.flip(d)));
    ui.on_toggle(|p, v| go(|o| o.set(&p, Value::Bool(v))));
    ui.on_choose(|p, v| go(|o| o.set(&p, Value::String(v.into()))));
    ui.on_number(|p, v| go(|o| o.number(&p, f64::from(v))));
    ui.on_text(|p, t| go(|o| o.text(&p, &t)));
    ui.on_reset(|p| go(|o| o.reset(&p)));
    ui.on_pick_pack(|id| go(|o| o.pick_pack(&id)));
    ui.on_pick_accent(|i| go(|o| o.pick_accent(i)));
    ui.on_pick_mode(|m| go(|o| o.pick_mode(&m)));
    ui.on_play_cue(|c| go(|o| o.play_cue(&c)));
    ui.on_action(|a| go(|o| o.action(&a)));
    ui.on_pick_screen(|n| go(|o| o.pick_screen(&n)));
    ui.on_move_screen(|n, x, y| go(|o| o.move_screen_canvas(&n, f64::from(x), f64::from(y))));
    ui.on_screen_set(|n, k, v| {
        go(|o| {
            if let Err(e) = o.screen_set(&n, &k, &v) {
                o.status = e;
            }
            o.refresh();
        })
    });
    ui.on_identify(|| go(Options::identify));
    ui.on_remote_search(|on| go(|o| o.remote_action(if on { "search" } else { "stop" }, "")));
    ui.on_remote_pair(|a| go(|o| o.remote_action("pair", &a)));
    ui.on_remote_forget(|a| go(|o| o.remote_action("forget", &a)));
    ui.on_remote_calibrate(|| go(|o| o.remote_action("calibrate", "")));
    let av = |action: &'static str, params: Value| {
        go(move |o| {
            if let Err(e) = o.avatar_action(action, &params) {
                o.status = e;
            }
            o.refresh();
        })
    };
    let mix = |action: &'static str, params: Value| {
        go(move |o| {
            if let Err(e) = o.mixer_action(action, &params) {
                o.status = e;
            }
            o.refresh();
        })
    };
    let kb = |action: &'static str, params: Value| {
        go(move |o| {
            if let Err(e) = o.keyboard_action(action, &params) {
                o.status = e;
            }
            o.refresh();
        })
    };
    ui.on_kb_select(move |i| kb("select", json!({"index": i})));
    ui.on_kb_move(move |i, d| kb("move", json!({"index": i, "delta": d})));
    ui.on_kb_remove(move |i| kb("remove", json!({"index": i})));
    ui.on_kb_variant(move |v| kb("variant", json!({"variant": v.as_str()})));
    ui.on_kb_search(move |q| kb("search", json!({"query": q.as_str()})));
    ui.on_kb_add(move |c| kb("add", json!({"code": c.as_str()})));
    ui.on_kb_option(move |f, v| kb("option", json!({"family": f.as_str(), "value": v.as_str()})));
    ui.on_power_profile(|p| {
        go(|o| {
            let _ = o.calls.call("power.profile", json!({"profile": p.as_str()}), Pending::Power);
        })
    });
    ui.on_mix_default(move |kind, id| mix("default", json!({"kind": kind.as_str(), "id": id.as_str()})));
    ui.on_mix_volume(move |target, v| mix("volume", json!({"target": target.as_str(), "value": f64::from(v) / 100.0})));
    ui.on_mix_mute(move |target, m| mix("mute", json!({"target": target.as_str(), "muted": m})));
    ui.on_mix_move(move |stream, output| mix("move", json!({"stream": stream, "output": output.as_str()})));
    ui.on_avatar_edit(move |id| av("edit", json!({"id": id.as_str()})));
    ui.on_avatar_new(move || av("new", Value::Null));
    ui.on_avatar_part(move |p| av("part", json!({"part": p.as_str()})));
    ui.on_avatar_set(move |v| av("set", json!({"value": v})));
    ui.on_avatar_random(move || av("random", Value::Null));
    ui.on_avatar_name(move |n| av("name", json!({"name": n.as_str()})));
    ui.on_avatar_color(move |i| av("color", json!({"value": i})));
    ui.on_avatar_activate(move || av("activate", Value::Null));
    ui.on_avatar_delete(move || av("delete", Value::Null));
}

fn pairs(list: &[(String, String)]) -> ModelRc<ui::Pair> {
    let v: Vec<ui::Pair> =
        list.iter().map(|(k, v)| ui::Pair { key: k.as_str().into(), value: v.as_str().into() }).collect();
    ModelRc::from(Rc::new(VecModel::from(v)))
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(v)))
}

impl App for Options {
    fn on_bridge(&mut self, ev: BridgeEvent) {
        match ev {
            BridgeEvent::Connected => {
                self.connected = true;
                self.status = "Connected · changes apply immediately and are saved".into();
                self.calls.introduce(
                    "neontv-settings",
                    Some("settings"),
                    &[
                        "config.changed",
                        "theme.changed",
                        "icons.changed",
                        "mode.changed",
                        "display.changed",
                        "remote.connected",
                        "remote.disconnected",
                        "profile.changed",
                        "mixer.changed",
                        "power.changed",
                    ],
                    Pending::Ignore,
                );
                let _ = self.calls.call("config.get", json!({}), Pending::Config);
                let _ = self.calls.call("config.keys", json!({}), Pending::Keys);
                if let Some(item) = self.initial_item.take() {
                    self.open(&item);
                }
            }
            BridgeEvent::Disconnected(_) => {
                self.connected = false;
                self.calls.clear();
            }
            BridgeEvent::Response(r) => {
                let tag = self.calls.take(r.id.as_ref());
                if let Some(tag) = tag {
                    self.on_response(tag, r.into_result());
                }
            }
            BridgeEvent::Event(ev) => match ev.topic.as_str() {
                "config.changed" | "mode.changed" => {
                    if !self.calls.any(|p| matches!(p, Pending::Config)) {
                        let _ = self.calls.call("config.get", json!({}), Pending::Config);
                    }
                    if self.item.is_some_and(|i| i.extra == Extra::Modes) {
                        let _ = self.calls.call("mode.list", Value::Null, Pending::Modes);
                    }
                }
                "theme.changed" | "icons.changed" => self.load_extra(),
                "display.changed" if self.item.is_some_and(|i| i.extra == Extra::Displays) => self.load_extra(),
                "power.changed" if self.item.is_some_and(|i| i.extra == Extra::Power) => self.power = ev.data.clone(),
                "mixer.changed" if self.item.is_some_and(|i| i.extra == Extra::Mixer) => {
                    if !self.calls.any(|p| matches!(p, Pending::Mixer)) {
                        let _ = self.calls.call("mixer.state", Value::Null, Pending::Mixer);
                    }
                }
                "profile.changed" if self.item.is_some_and(|i| i.extra == Extra::Avatars) => {
                    let _ = self.calls.call("profile.list", Value::Null, Pending::Profiles);
                }
                "remote.connected" | "remote.disconnected" if self.item.is_some_and(|i| i.extra == Extra::Remotes) => {
                    let _ = self.calls.call("remote.state", Value::Null, Pending::Remotes);
                }
                _ => {}
            },
            BridgeEvent::Call(req) => {
                let result = self.provide(&req.method, req.params());
                if let Some(id) = req.id {
                    self.calls.respond(id, result);
                }
            }
        }
        self.refresh();
    }
}

impl Options {
    fn on_response(&mut self, tag: Pending, result: Result<Value, RpcError>) {
        let v = match result {
            Ok(v) => v,
            Err(e) => {
                match tag {
                    Pending::Set(path) => self.status = format!("{path}: {}", e.message),
                    Pending::Info(what) => {
                        self.info.insert(what, json!({"error": e.message}));
                    }
                    Pending::Ignore(what) => tracing::warn!("{what}: {}", e.message),
                    _ => self.status = e.message,
                }
                return;
            }
        };
        match tag {
            Pending::Config => {
                if let Ok(mut cfg) = serde_json::from_value::<Config>(v.clone()) {
                    // Keyboard edits still on their way to neontvd win over
                    // an older copy (several quick edits build on each other).
                    if let Some((layout, variant, options)) = &self.kb_pending {
                        let k = &mut cfg.input.keyboard;
                        if (&k.layout, &k.variant, &k.options) == (layout, variant, options) {
                            self.kb_pending = None;
                        } else {
                            k.layout.clone_from(layout);
                            k.variant.clone_from(variant);
                            k.options.clone_from(options);
                        }
                    }
                    self.cfg = cfg;
                    self.cfg_value = v;
                    self.apply_palette();
                    let pages = catalog::pages(&self.cfg_value).len().max(1);
                    self.page = self.page.min(pages - 1);
                }
            }
            Pending::Keys => self.keys = v.as_array().cloned().unwrap_or_default(),
            Pending::Packs => self.packs = v.as_array().cloned().unwrap_or_default(),
            Pending::Modes => self.modes = v.as_array().cloned().unwrap_or_default(),
            Pending::Displays => self.displays = v,
            Pending::Remotes => self.remotes = v,
            Pending::Profiles => self.profiles = v,
            Pending::Mixer => self.mixer = v,
            Pending::Power => self.power = v,
            Pending::ProfileMade => {
                self.studio_id = v["id"].as_str().map(str::to_owned);
                self.status = format!("Made {}: dress them up below", v["name"].as_str().unwrap_or("a profile"));
                let _ = self.calls.call("profile.list", Value::Null, Pending::Profiles);
            }
            Pending::Info(what) => {
                self.info.insert(what, v);
            }
            Pending::Set(path) => {
                let saved = v.get("persisted").and_then(Value::as_str).map(|f| format!(" · saved to {f}"));
                self.status = format!("{path} updated{}", saved.unwrap_or_default());
            }
            Pending::Ignore(_) => {}
        }
    }

    fn apply_palette(&self) {
        if let Some(ui) = self.ui.upgrade() {
            neontv_ui::apply_palette!(ui, ui::Palette, UiTheme::from_config(&self.cfg));
        }
    }

    fn rows(&self) -> Vec<Row> {
        self.item.map(|i| catalog::rows(i, &self.keys, &self.cfg_value)).unwrap_or_default()
    }

    /// Fetch what the item's extra panel shows.
    fn load_extra(&mut self) {
        let Some(item) = self.item else { return };
        match item.extra {
            Extra::ThemePacks => {
                let _ = self.calls.call("theme.list", Value::Null, Pending::Packs);
            }
            Extra::IconPacks => {
                let _ = self.calls.call("icons.list", Value::Null, Pending::Packs);
            }
            Extra::Modes => {
                let _ = self.calls.call("mode.list", Value::Null, Pending::Modes);
            }
            Extra::System => {
                for (what, method) in [
                    ("version", "neontv.version"),
                    ("stats", "neontv.stats"),
                    ("files", "config.files"),
                    ("compositor", "compositor.state"),
                    ("sound", "sound.state"),
                ] {
                    let _ = self.calls.call(method, Value::Null, Pending::Info(what));
                }
            }
            Extra::Displays => {
                let _ = self.calls.call("display.list", Value::Null, Pending::Displays);
            }
            Extra::Avatars => {
                let _ = self.calls.call("profile.list", Value::Null, Pending::Profiles);
            }
            Extra::Mixer => {
                let _ = self.calls.call("mixer.state", Value::Null, Pending::Mixer);
            }
            Extra::Power => {
                let _ = self.calls.call("power.state", Value::Null, Pending::Power);
            }
            Extra::Keyboard => {
                self.kb_reg();
            }
            Extra::Remotes => {
                let _ = self.calls.call("remote.state", Value::Null, Pending::Remotes);
                self.bluez().send(bluez::Command::Watch(true));
            }
            Extra::None | Extra::Sounds | Extra::Hotkeys => {}
        }
    }

    // ───────────────────────────── screens ─────────────────────────────

    fn screen_list(&self) -> Vec<screens::ScreenInfo> {
        screens::parse(&self.displays)
    }

    fn extend(&self) -> bool {
        self.displays["layout"] == "extend"
    }

    fn selected_screen(&self) -> Option<screens::ScreenInfo> {
        let list = self.screen_list();
        let name = self.screen_sel.clone();
        list.iter()
            .find(|s| Some(&s.name) == name.as_ref())
            .or_else(|| list.iter().find(|s| s.primary))
            .or_else(|| list.first())
            .cloned()
    }

    /// Set several keys at once and save them.
    fn apply_keys(&mut self, sets: Vec<(String, Value)>, what: &str) {
        let ops: Vec<Value> = sets.iter().map(|(p, v)| json!({"op": "set", "path": p, "value": v})).collect();
        let paths: Vec<&String> = sets.iter().map(|(p, _)| p).collect();
        let _ = self.calls.call("config.apply", json!({"ops": ops}), Pending::Set(what.to_owned()));
        let _ = self.calls.call("config.save", json!({"paths": paths}), Pending::Ignore("config.save".into()));
    }

    fn pick_screen(&mut self, name: &str) {
        self.screen_sel = Some(name.to_owned());
        self.refresh();
    }

    /// A screen dropped at canvas `(cx, cy)`: snap it and fix every
    /// screen's position.
    pub fn move_screen_canvas(&mut self, name: &str, cx: f64, cy: f64) {
        let list = self.screen_list();
        let (canvas, _) = screens::Canvas::fit(&list, self.extend());
        let (x, y) = canvas.to_screen(cx, cy);
        self.move_screen(name, x, y);
    }

    pub fn move_screen(&mut self, name: &str, x: f64, y: f64) {
        if !self.extend() {
            self.status = "Screens mirror each other; switch to Extend to arrange them".into();
            return;
        }
        let list = self.screen_list();
        let Some(me) = list.iter().find(|s| s.name == name && s.active) else { return };
        let others: Vec<(f64, f64, f64, f64)> =
            list.iter().filter(|s| s.active && s.name != name).map(|s| (s.x, s.y, s.w, s.h)).collect();
        let (x, y) = screens::snap(x, y, me.w, me.h, &others);
        let mut sets = Vec::new();
        for s in list.iter().filter(|s| s.active) {
            let (sx, sy) = if s.name == name { (x, y) } else { (s.x, s.y) };
            let at = format!("display.outputs.{}", s.name);
            sets.push((format!("{at}.auto_position"), json!(false)));
            sets.push((format!("{at}.x"), json!(sx.round() as i64)));
            sets.push((format!("{at}.y"), json!(sy.round() as i64)));
        }
        self.screen_sel = Some(name.to_owned());
        self.apply_keys(sets, &format!("{name} position"));
    }

    /// One setting of a screen (or the layout).
    pub fn screen_set(&mut self, name: &str, key: &str, value: &str) -> Result<(), String> {
        let at = format!("display.outputs.{name}");
        let set = match key {
            "layout" => ("display.layout".to_owned(), json!(value)),
            "primary" => ("display.primary".to_owned(), json!(name)),
            "mode" => (format!("{at}.mode"), json!(value)),
            "transform" => (format!("{at}.transform"), json!(value)),
            "scale" => (format!("{at}.scale"), json!(value.parse::<f64>().map_err(|e| e.to_string())?)),
            "enabled" => (format!("{at}.enabled"), json!(value == "true")),
            "channel" => (format!("{at}.channel"), json!(value.trim())),
            other => return Err(format!("unknown screen setting {other:?}")),
        };
        self.screen_sel = Some(name.to_owned());
        self.apply_keys(vec![set], &format!("{name} {key}"));
        Ok(())
    }

    fn identify(&mut self) {
        let _ = self.calls.call("display.identify", json!({"seconds": 4}), Pending::Ignore("display.identify".into()));
    }

    fn screens_to_ui(&self, ui: &OptionsWindow) {
        let list = self.screen_list();
        let extend = self.extend();
        let sel = self.selected_screen();
        let (canvas, pos) = screens::Canvas::fit(&list, extend);
        let boxes: Vec<ui::ScreenBox> = list
            .iter()
            .zip(&pos)
            .enumerate()
            .map(|(i, (s, p))| {
                let (cx, cy) = canvas.to_canvas(p.0, p.1);
                ui::ScreenBox {
                    name: s.name.as_str().into(),
                    label: format!("{}  {}", i + 1, s.name).into(),
                    x: cx as f32,
                    y: cy as f32,
                    w: (s.w * canvas.scale) as f32,
                    h: (s.h * canvas.scale) as f32,
                    primary: s.primary,
                    active: s.active,
                    selected: sel.as_ref().is_some_and(|x| x.name == s.name),
                    draggable: extend && s.active,
                }
            })
            .collect();
        ui.set_screens(model(boxes));
        ui.set_screen_extend(extend);
        let choice =
            |label: &str, value: &str, current: bool| ui::Choice { label: label.into(), value: value.into(), current };
        match &sel {
            Some(s) => {
                ui.set_screen_name(s.name.as_str().into());
                ui.set_screen_info(s.info.as_str().into());
                ui.set_screen_enabled(s.enabled);
                ui.set_screen_primary(s.primary);
                ui.set_screen_channel(s.channel.as_str().into());
                let any_current = s.modes.iter().any(|m| m.2);
                ui.set_screen_modes(model(
                    s.modes.iter().map(|(l, v, c)| choice(l, v, *c || (!any_current && v == "preferred"))).collect(),
                ));
                ui.set_screen_rotations(model(
                    [("Normal", "normal"), ("90°", "90"), ("180°", "180"), ("270°", "270"), ("Flipped", "flipped")]
                        .iter()
                        .map(|(l, v)| choice(l, v, s.transform == *v))
                        .collect(),
                ));
                ui.set_screen_scales(model(
                    ["1", "1.25", "1.5", "1.75", "2", "2.5", "3"]
                        .iter()
                        .map(|v| choice(&format!("{v}×"), v, (v.parse::<f64>().unwrap_or(0.0) - s.scale).abs() < 0.01))
                        .collect(),
                ));
            }
            None => {
                ui.set_screen_name("".into());
                ui.set_screen_info("No screens reported (is the compositor running?)".into());
            }
        }
    }

    pub fn open(&mut self, id: &str) {
        let Some(item) = catalog::item(id) else {
            self.status = format!("unknown item {id:?}");
            return;
        };
        self.item = Some(item);
        self.packs.clear();
        self.load_extra();
        self.refresh();
    }

    pub fn back(&mut self) {
        self.flush_numbers();
        if let Some(bt) = &self.bt {
            bt.send(bluez::Command::Watch(false));
        }
        self.item = None;
        self.refresh();
    }

    pub fn flip(&mut self, delta: i32) {
        let n = catalog::pages(&self.cfg_value).len().max(1) as i32;
        let next = self.page as i32 + delta;
        self.page = if self.cfg.settings_menu.wrap_pages { next.rem_euclid(n) } else { next.clamp(0, n - 1) } as usize;
        self.refresh();
    }

    /// Set a key live and save it.
    pub fn set(&mut self, path: &str, value: Value) {
        if let Some(slot) = path.split('.').try_fold(&mut self.cfg_value, |v, seg| v.get_mut(seg)) {
            *slot = value.clone();
        }
        let _ = self.calls.call(
            "config.set",
            json!({"path": path, "value": value, "persist": true}),
            Pending::Set(path.to_owned()),
        );
        self.refresh();
    }

    fn number(&mut self, path: &str, f: f64) {
        let Some(row) = self.rows().into_iter().find(|r| r.path == path) else { return };
        let v = number_value(&row, f);
        if let Some(slot) = path.split('.').try_fold(&mut self.cfg_value, |v, seg| v.get_mut(seg)) {
            *slot = v.clone();
        }
        self.numbers.insert(path.to_owned(), v);
        self.number_timer.start(slint::TimerMode::SingleShot, NUMBER_DEBOUNCE, || {
            with_app::<Options, _>(Options::flush_numbers);
        });
        self.refresh();
    }

    fn flush_numbers(&mut self) {
        for (path, v) in std::mem::take(&mut self.numbers) {
            self.set(&path, v);
        }
    }

    fn text(&mut self, path: &str, input: &str) {
        let Some(row) = self.rows().into_iter().find(|r| r.path == path) else { return };
        match row.parse(input) {
            Ok(v) => self.set(path, v),
            Err(e) => {
                self.status = format!("{path}: {e}");
                self.refresh();
            }
        }
    }

    /// Back to the built-in default (saved as such).
    pub fn reset(&mut self, path: &str) {
        let default = self.keys.iter().find(|k| k["path"] == path).and_then(|k| k.get("default").cloned());
        match default {
            Some(d) => self.set(path, d),
            None => self.status = format!("{path} has no default"),
        }
    }

    fn pick_pack(&mut self, id: &str) {
        let method = if self.item.is_some_and(|i| i.extra == Extra::IconPacks) { "icons.set" } else { "theme.set" };
        let _ = self.calls.call(method, json!({"pack": id, "persist": true}), Pending::Set(method.to_owned()));
    }

    fn pick_accent(&mut self, index: i32) {
        let mut overrides = self.cfg_value["theme"]["overrides"].as_object().cloned().unwrap_or_else(Map::new);
        match ACCENTS.get(index as usize).filter(|_| index >= 0) {
            Some(c) => {
                overrides.insert("accent".into(), json!(c));
                overrides.insert("tile_glow".into(), json!(c));
            }
            None => {
                overrides.remove("accent");
                overrides.remove("tile_glow");
            }
        }
        self.set("theme.overrides", Value::Object(overrides));
    }

    fn pick_mode(&mut self, mode: &str) {
        let _ = self.calls.call("mode.set", json!({"mode": mode}), Pending::Set("mode".into()));
        let _ =
            self.calls.call("config.save", json!({"paths": ["general.mode"]}), Pending::Ignore("config.save".into()));
    }

    fn play_cue(&mut self, cue: &str) {
        let _ = self.calls.call("sound.play", json!({"cue": cue}), Pending::Info("sound_play"));
    }

    fn action(&mut self, action: &str) {
        let (method, params) = match action {
            "Save everything" => ("config.save", json!({})),
            "Reload files" => ("config.reload", Value::Null),
            "Leave session" => ("session.exit", Value::Null),
            other => {
                self.status = format!("unknown action {other:?}");
                return;
            }
        };
        let _ = self.calls.call(method, params, Pending::Set(action.to_owned()));
    }

    fn pack_cards(&self) -> Vec<ui::PackCard> {
        let icons = self.item.is_some_and(|i| i.extra == Extra::IconPacks);
        self.packs
            .iter()
            .map(|p| {
                let swatches: Vec<slint::Color> = if icons {
                    Vec::new()
                } else {
                    p["path"]
                        .as_str()
                        .and_then(|dir| Theme::load(std::path::Path::new(dir)).ok())
                        .map(|t| {
                            let pal = Palette::resolve(&t.manifest, &Default::default());
                            ["background", "surface", "accent", "accent_alt"]
                                .iter()
                                .map(|k| color(pal.get(k)))
                                .collect()
                        })
                        .unwrap_or_default()
                };
                let mut detail =
                    format!("{} {}", p["version"].as_str().unwrap_or(""), p["author"].as_str().unwrap_or(""));
                if p["builtin"] == true {
                    detail = format!("built in · {detail}");
                }
                ui::PackCard {
                    id: p["id"].as_str().unwrap_or_default().into(),
                    name: p["name"].as_str().or(p["id"].as_str()).unwrap_or_default().into(),
                    detail: detail.trim().into(),
                    active: p["active"] == true,
                    swatches: model(swatches),
                }
            })
            .collect()
    }

    fn info_pairs(&self) -> Vec<(String, String)> {
        let item = match self.item {
            Some(i) => i,
            None => return Vec::new(),
        };
        match item.extra {
            Extra::Hotkeys => {
                let leader = self.cfg.hotkeys.leader.clone();
                self.cfg
                    .hotkeys
                    .bindings
                    .iter()
                    .map(|(keys, b)| {
                        let what = if b.description.is_empty() {
                            match &b.params {
                                Some(p) => format!("{} {p}", b.call),
                                None => b.call.clone(),
                            }
                        } else {
                            b.description.clone()
                        };
                        (keys.replace("$leader", &leader), what)
                    })
                    .collect()
            }
            Extra::System => {
                let i = |k: &str, p: &str| self.info.get(k).and_then(|v| v.pointer(p)).cloned().unwrap_or(Value::Null);
                let show = |v: Value| match v {
                    Value::Null => "–".to_owned(),
                    Value::String(s) => s,
                    other => other.to_string(),
                };
                let uptime = i("stats", "/uptime_s").as_u64().map(|s| format!("{}h {:02}m", s / 3600, s / 60 % 60));
                let output = match (i("compositor", "/output/width"), i("compositor", "/output/height")) {
                    (Value::Null, _) | (_, Value::Null) => show(i("compositor", "/backend")),
                    (w, h) => format!(
                        "{} · {}×{}",
                        show(i("compositor", "/backend")),
                        w.as_f64().unwrap_or(0.0).round(),
                        h.as_f64().unwrap_or(0.0).round()
                    ),
                };
                vec![
                    (
                        "NeonTV".into(),
                        format!("{} (protocol {})", show(i("version", "/version")), show(i("version", "/protocol"))),
                    ),
                    ("Mode".into(), self.cfg.general.mode.clone()),
                    ("Theme · icons".into(), format!("{} · {}", self.cfg.theme.pack, self.cfg.icons.pack)),
                    ("Configuration".into(), show(i("files", "/sources/user_file"))),
                    ("neontvd uptime".into(), uptime.unwrap_or_else(|| "–".into())),
                    ("Compositor".into(), output),
                    ("Sound output".into(), show(i("sound", "/output"))),
                ]
            }
            _ => Vec::new(),
        }
    }

    /// Push the state into the UI.
    fn refresh(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_connected(self.connected);
        ui.set_status(self.status.as_str().into());
        let pages = catalog::pages(&self.cfg_value);
        ui.set_pages(pages.len() as i32);
        ui.set_page(self.page as i32);
        ui.set_page_numbers(self.cfg.settings_menu.show_page_numbers);
        let tiles: Vec<ui::ItemTile> = pages
            .get(self.page)
            .into_iter()
            .flatten()
            .map(|i| ui::ItemTile {
                id: i.id.into(),
                label: i.title.into(),
                glyph: i.glyph.into(),
                hint: i.hint.into(),
            })
            .collect();
        ui.set_items(model(tiles));
        let Some(item) = self.item else {
            ui.set_item("".into());
            return;
        };
        ui.set_item(item.id.into());
        ui.set_item_title(item.title.into());
        ui.set_item_hint(item.hint.into());
        let extra = match item.extra {
            Extra::None => "",
            Extra::ThemePacks => "theme",
            Extra::IconPacks => "icons",
            Extra::Sounds => "sounds",
            Extra::Modes => "modes",
            Extra::Hotkeys => "hotkeys",
            Extra::System => "system",
            Extra::Displays => "displays",
            Extra::Remotes => "remotes",
            Extra::Avatars => "avatars",
            Extra::Mixer => "mixer",
            Extra::Power => "power",
            Extra::Keyboard => "keyboard",
        };
        ui.set_extra(extra.into());
        ui.set_packs(model(self.pack_cards()));
        let accents: Vec<slint::Color> =
            ACCENTS.iter().filter_map(|c| c.parse::<neontv_config::types::Color>().ok()).map(color).collect();
        ui.set_accents(model(accents));
        ui.set_accent_text(
            match self.cfg.theme.overrides.get("accent") {
                Some(c) => format!("accent {}", c.to_hex()),
                None => "the theme's accent".into(),
            }
            .into(),
        );
        let modes: Vec<ui::ModeCard> = self
            .modes
            .iter()
            .map(|m| ui::ModeCard {
                id: m["name"].as_str().unwrap_or_default().into(),
                name: m["name"].as_str().unwrap_or_default().into(),
                description: m["description"].as_str().unwrap_or_default().into(),
                active: m["active"] == true,
            })
            .collect();
        ui.set_modes(model(modes));
        ui.set_pairs(pairs(&self.info_pairs()));
        let cues: Vec<SharedString> = if item.extra == Extra::Sounds {
            neontv_assets::sounds::CUES.iter().map(|(c, _)| (*c).into()).collect()
        } else {
            Vec::new()
        };
        ui.set_cues(model(cues));
        let actions: Vec<SharedString> = if item.extra == Extra::System {
            ["Save everything", "Reload files", "Leave session"].iter().map(|a| (*a).into()).collect()
        } else {
            Vec::new()
        };
        ui.set_actions(model(actions));
        let rows: Vec<ui::Row> = self.rows().iter().map(to_ui_row).collect();
        ui.set_rows(model(rows));
        if item.extra == Extra::Displays {
            self.screens_to_ui(&ui);
        }
        if item.extra == Extra::Avatars {
            self.studio_to_ui(&ui);
        }
        if item.extra == Extra::Mixer {
            self.mixer_to_ui(&ui);
        }
        if item.extra == Extra::Keyboard {
            self.keyboard_to_ui(&ui);
        }
        if item.extra == Extra::Power {
            ui.set_power_info(self.power_info().into());
            let p = &self.power["profiles"];
            let active = p["active"].as_str().unwrap_or_default();
            let chips: Vec<ui::Choice> = p["available"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|name| ui::Choice {
                    label: match name {
                        "performance" => "Performance",
                        "balanced" => "Balanced",
                        "power-saver" => "Power Saver",
                        other => other,
                    }
                    .into(),
                    value: name.into(),
                    current: name == active,
                })
                .collect();
            ui.set_power_profiles(model(chips));
        }
        if item.extra == Extra::Remotes {
            ui.set_remote_cards(model(self.remote_cards()));
            ui.set_remote_searching(self.bt_snap.discovering);
            ui.set_remote_note(self.remote_note().into());
        }
    }

    fn state_json(&self) -> Value {
        json!({
            "connected": self.connected,
            "page": self.page,
            "pages": catalog::pages(&self.cfg_value).iter().map(|p| p.iter().map(|i| i.id).collect::<Vec<_>>()).collect::<Vec<_>>(),
            "item": self.item.map(|i| i.id),
            "status": self.status,
            "rows": self.rows().iter().map(|r| json!({"path": r.path, "kind": r.kind as i32, "value": r.value, "modified": r.modified})).collect::<Vec<_>>(),
            "packs": self.packs.iter().map(|p| json!({"id": p["id"], "active": p["active"]})).collect::<Vec<_>>(),
            "modes": self.modes.iter().map(|m| json!({"name": m["name"], "active": m["active"]})).collect::<Vec<_>>(),
            "pairs": self.info_pairs(),
            "screens": self.screen_list().iter().map(|s| json!({"name": s.name, "x": s.x, "y": s.y, "active": s.active, "primary": s.primary, "info": s.info})).collect::<Vec<_>>(),
            "screen": self.selected_screen().map(|s| s.name),
            "bluetooth": {
                "adapter": self.bt_snap.adapter,
                "discovering": self.bt_snap.discovering,
                "remotes": self.bt_snap.remotes,
                "error": self.bt_error,
                "busy": self.bt_busy,
            },
            "remote_cards": self.remote_cards().iter().map(|c| json!({"address": c.address.as_str(), "title": c.title.as_str(), "status": c.status.as_str()})).collect::<Vec<_>>(),
            "profiles": self.profile_list().iter().map(|p| json!({"id": p["id"], "name": p["name"], "active": p["id"] == self.profiles["active"]})).collect::<Vec<_>>(),
            "power": self.power,
            "keyboard": {
                "layout": self.cfg.input.keyboard.layout,
                "variant": self.cfg.input.keyboard.variant,
                "options": self.cfg.input.keyboard.options,
                "selected": self.kb_sel,
                "results": self.kb_results().iter().map(|(c, _)| c.clone()).collect::<Vec<_>>(),
            },
            "mixer": if self.mixer.is_null() { Value::Null } else { self.mixer["summary"].clone() },
            "studio": self.studio_profile().map(|p| json!({"id": p["id"], "name": p["name"], "avatar": p["avatar"], "color": p["color"], "part": self.studio_part})),
        })
    }

    /// The `settings` namespace.
    fn provide(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            item: Option<String>,
            page: Option<usize>,
            path: Option<String>,
            value: Option<Value>,
        }
        let p: P = neontv_ui::params(params)?;
        match method {
            "settings.state" => {}
            "settings.open" => {
                let id = p.item.ok_or_else(|| RpcError::invalid_params("`item` is required"))?;
                if catalog::item(&id).is_none() {
                    return Err(RpcError::new(code::NOT_FOUND, format!("unknown item {id:?}")));
                }
                self.open(&id);
            }
            "settings.back" => self.back(),
            "settings.page" => {
                let n = catalog::pages(&self.cfg_value).len();
                let page = p.page.unwrap_or(0);
                if page >= n {
                    return Err(RpcError::invalid_params(format!("page {page} of {n}")));
                }
                self.page = page;
                self.refresh();
            }
            "settings.set" => {
                let path = p.path.ok_or_else(|| RpcError::invalid_params("`path` is required"))?;
                let value = p.value.ok_or_else(|| RpcError::invalid_params("`value` is required"))?;
                if !self.rows().iter().any(|r| r.path == path) {
                    return Err(RpcError::new(code::NOT_FOUND, format!("{path} is not on the open item")));
                }
                self.set(&path, value);
            }
            "settings.keyboard" => {
                let action = params["action"].as_str().unwrap_or_default().to_owned();
                self.keyboard_action(&action, params).map_err(RpcError::invalid_params)?;
                self.refresh();
            }
            "settings.mixer" => {
                let action = params["action"].as_str().unwrap_or_default().to_owned();
                self.mixer_action(&action, params).map_err(RpcError::invalid_params)?;
            }
            "settings.avatar" => {
                let action = params["action"].as_str().unwrap_or_default().to_owned();
                if !matches!(
                    action.as_str(),
                    "edit" | "new" | "part" | "set" | "random" | "name" | "color" | "activate" | "delete"
                ) {
                    return Err(RpcError::invalid_params(
                        "action is edit, new, part, set, random, name, color, activate or delete",
                    ));
                }
                self.avatar_action(&action, params).map_err(RpcError::invalid_params)?;
                self.refresh();
            }
            "settings.remote" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct R {
                    action: String,
                    address: String,
                }
                let r: R = neontv_ui::params(params)?;
                if !matches!(r.action.as_str(), "search" | "stop" | "pair" | "forget" | "calibrate") {
                    return Err(RpcError::invalid_params("action is search, stop, pair, forget or calibrate"));
                }
                if matches!(r.action.as_str(), "pair" | "forget")
                    && !self.bt_snap.remotes.iter().any(|f| f.address.eq_ignore_ascii_case(&r.address))
                {
                    return Err(RpcError::new(code::NOT_FOUND, format!("no remote {:?}", r.address)));
                }
                self.remote_action(&r.action, &r.address);
            }
            "settings.screen" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct S {
                    output: String,
                    key: Option<String>,
                    value: Option<Value>,
                    x: Option<f64>,
                    y: Option<f64>,
                }
                let s: S = neontv_ui::params(params)?;
                if !self.screen_list().iter().any(|x| x.name == s.output) {
                    return Err(RpcError::new(code::NOT_FOUND, format!("no screen {:?}", s.output)));
                }
                match (s.key, s.x, s.y) {
                    (Some(k), _, _) => {
                        let v = match s.value {
                            Some(Value::String(v)) => v,
                            Some(v) => v.to_string(),
                            None => String::new(),
                        };
                        self.screen_set(&s.output, &k, &v).map_err(RpcError::invalid_params)?;
                    }
                    (None, Some(x), Some(y)) => self.move_screen(&s.output, x, y),
                    _ => self.pick_screen(&s.output),
                }
            }
            _ => return Err(RpcError::method_not_found(method)),
        }
        Ok(self.state_json())
    }
}

impl Options {
    /// The BlueZ worker (started the first time it's needed).
    fn bluez(&mut self) -> &bluez::Worker {
        self.bt.get_or_insert_with(|| {
            bluez::Worker::spawn(|report| {
                let _ = slint::invoke_from_event_loop(move || go(|o| o.on_bluez(report)));
            })
        })
    }

    fn on_bluez(&mut self, r: bluez::Report) {
        match r.snapshot {
            Ok(s) => {
                self.bt_snap = s;
                self.bt_error = None;
            }
            Err(e) => self.bt_error = Some(e),
        }
        if let Some((what, result)) = r.done {
            if what == "pair" || what == "forget" {
                self.bt_busy = None;
            }
            self.status = match (what.as_str(), result) {
                (_, Err(e)) => format!("NeonRemote: {what} failed: {e}"),
                ("pair", Ok(())) => "NeonRemote paired: it reconnects by itself from now on".into(),
                ("forget", Ok(())) => "NeonRemote forgotten".into(),
                ("search", Ok(())) if self.bt_snap.discovering => {
                    "Searching: press SYNC under the battery cover (or 1 and 2) on the remote".into()
                }
                _ => self.status.clone(),
            };
            let _ = self.calls.call("remote.state", Value::Null, Pending::Remotes);
        }
        self.refresh();
    }

    /// Search, stop, pair, forget or calibrate.
    fn remote_action(&mut self, action: &str, address: &str) {
        let path =
            self.bt_snap.remotes.iter().find(|f| f.address.eq_ignore_ascii_case(address)).map(|f| f.path.clone());
        match (action, path) {
            ("search", _) => self.bluez().send(bluez::Command::Search(true)),
            ("stop", _) => self.bluez().send(bluez::Command::Search(false)),
            ("pair", Some(p)) => {
                self.bt_busy = Some(format!("Pairing {address}…"));
                self.status = "Pairing… keep the remote's lights blinking".into();
                self.bluez().send(bluez::Command::Pair(p));
            }
            ("forget", Some(p)) => {
                self.bt_busy = Some(format!("Forgetting {address}…"));
                self.bluez().send(bluez::Command::Forget(p));
            }
            ("calibrate", _) => {
                let _ = self.calls.call(
                    "remote.calibrate",
                    json!({"corner": "start"}),
                    Pending::Set("NeonRemote calibration".into()),
                );
                self.status = "Calibrating: aim at each target and press A".into();
            }
            _ => self.status = format!("no remote {address:?}"),
        }
        self.refresh();
    }

    fn kb_reg(&mut self) -> &keyboard::Registry {
        self.kb_registry.get_or_insert_with(keyboard::Registry::load)
    }

    /// Layouts matching the search: (code, name).
    fn kb_results(&self) -> Vec<(String, String)> {
        let Some(reg) = &self.kb_registry else { return Vec::new() };
        let have = keyboard::pairs(&self.cfg.input.keyboard.layout, &self.cfg.input.keyboard.variant);
        reg.search(&self.kb_query, 12)
            .into_iter()
            .filter(|l| !have.iter().any(|(c, v)| *c == l.code && v.is_empty()))
            .map(|l| (l.code.clone(), l.name.clone()))
            .collect()
    }

    /// The Keyboard panel's controls (and `settings.keyboard`).
    fn keyboard_action(&mut self, action: &str, p: &Value) -> Result<(), String> {
        let k = self.cfg.input.keyboard.clone();
        let mut pairs = keyboard::pairs(&k.layout, &k.variant);
        let index = p["index"].as_u64().map(|i| i as usize);
        let mut options = k.options.clone();
        match action {
            "select" => {
                let i = index.ok_or("`index` is required")?;
                if i >= pairs.len() {
                    return Err(format!("no layout {i}"));
                }
                self.kb_sel = i;
                return Ok(());
            }
            "search" => {
                self.kb_query = p["query"].as_str().unwrap_or_default().to_owned();
                self.kb_reg();
                return Ok(());
            }
            "add" => {
                let code = p["code"].as_str().unwrap_or_default();
                if self.kb_reg().get(code).is_none() {
                    return Err(format!("no layout {code:?}"));
                }
                if pairs.iter().any(|(c, v)| c == code && v.is_empty()) {
                    return Err(format!("{code} is already there"));
                }
                pairs.push((code.to_owned(), String::new()));
                self.kb_sel = pairs.len() - 1;
                self.kb_query.clear();
            }
            "remove" => {
                let i = index.ok_or("`index` is required")?;
                if i >= pairs.len() || pairs.len() == 1 {
                    return Err("the last layout stays".into());
                }
                pairs.remove(i);
                self.kb_sel = self.kb_sel.min(pairs.len() - 1);
            }
            "move" => {
                let i = index.ok_or("`index` is required")?;
                let j = i as i64 + p["delta"].as_i64().unwrap_or(0);
                if i >= pairs.len() || j < 0 || j as usize >= pairs.len() {
                    return Err("cannot move it there".into());
                }
                pairs.swap(i, j as usize);
                self.kb_sel = j as usize;
            }
            "variant" => {
                let v = p["variant"].as_str().unwrap_or_default().to_owned();
                let sel = self.kb_sel.min(pairs.len().saturating_sub(1));
                let code = pairs.get(sel).map(|(c, _)| c.clone()).ok_or("no layout")?;
                if !v.is_empty() && !self.kb_reg().get(&code).is_some_and(|l| l.variants.iter().any(|(x, _)| *x == v)) {
                    return Err(format!("{code} has no variant {v:?}"));
                }
                pairs[sel].1 = v;
            }
            "option" => {
                let family = p["family"].as_str().unwrap_or_default();
                let value = p["value"].as_str().unwrap_or_default();
                let fam = keyboard::FAMILIES
                    .iter()
                    .find(|(f, _, _)| *f == family)
                    .ok_or(format!("no option family {family:?}"))?;
                if !fam.2.iter().any(|(v, _)| *v == value) {
                    return Err(format!("{value:?} is not a {family} choice"));
                }
                options = keyboard::set_option(&options, family, value);
            }
            _ => return Err("action is select, search, add, remove, move, variant or option".into()),
        }
        let (layout, variant) = keyboard::join(&pairs);
        // Show it at once; neontvd confirms with config.changed.
        self.cfg.input.keyboard.layout = layout.clone();
        self.cfg.input.keyboard.variant = variant.clone();
        self.cfg.input.keyboard.options = options.clone();
        self.kb_pending = Some((layout.clone(), variant.clone(), options.clone()));
        self.apply_keys(
            vec![
                ("input.keyboard.layout".into(), json!(layout)),
                ("input.keyboard.variant".into(), json!(variant)),
                ("input.keyboard.options".into(), json!(options)),
            ],
            "Keyboard",
        );
        Ok(())
    }

    fn keyboard_to_ui(&mut self, ui: &OptionsWindow) {
        let k = self.cfg.input.keyboard.clone();
        let pairs = keyboard::pairs(&k.layout, &k.variant);
        let sel = self.kb_sel.min(pairs.len().saturating_sub(1));
        let reg = self.kb_reg().clone();
        let layouts: Vec<ui::KbLayout> = pairs
            .iter()
            .enumerate()
            .map(|(i, (c, v))| ui::KbLayout {
                index: i as i32,
                name: reg.describe(c, v).into(),
                code: c.to_uppercase().into(),
                selected: i == sel,
            })
            .collect();
        ui.set_kb_layouts(model(layouts));
        let variants: Vec<ui::Choice> = pairs
            .get(sel)
            .and_then(|(c, v)| reg.get(c).map(|l| (l, v)))
            .map(|(l, cur)| {
                std::iter::once(("".to_owned(), "Standard".to_owned()))
                    .chain(l.variants.iter().map(|(v, d)| (v.clone(), d.clone())))
                    .map(|(v, d)| ui::Choice { current: v == *cur, value: v.into(), label: d.into() })
                    .collect()
            })
            .unwrap_or_default();
        ui.set_kb_variants(model(variants));
        let results: Vec<ui::Choice> = self
            .kb_results()
            .into_iter()
            .map(|(c, n)| ui::Choice { label: n.into(), value: c.into(), current: false })
            .collect();
        ui.set_kb_results(model(results));
        let families: Vec<ui::KbFamily> = keyboard::FAMILIES
            .iter()
            .map(|(id, title, choices)| {
                let cur = keyboard::option_value(&k.options, id);
                ui::KbFamily {
                    id: (*id).into(),
                    title: (*title).into(),
                    choices: model(
                        choices
                            .iter()
                            .map(|(v, l)| ui::Choice { label: (*l).into(), value: (*v).into(), current: *v == cur })
                            .collect(),
                    ),
                }
            })
            .collect();
        ui.set_kb_families(model(families));
    }

    fn power_info(&self) -> String {
        let p = &self.power;
        if p.is_null() {
            return "Asking the compositor…".into();
        }
        let ac = match p["ac"].as_bool() {
            Some(true) => "plugged in",
            Some(false) => "on battery",
            None => "",
        };
        match p["battery"].as_object() {
            None => {
                format!("No battery: mains power{}", if ac.is_empty() { String::new() } else { format!(" ({ac})") })
            }
            Some(b) => {
                let left = b.get("minutes").and_then(Value::as_u64).map(|m| {
                    let what =
                        if b.get("status").and_then(Value::as_str) == Some("Charging") { "until full" } else { "left" };
                    format!(" · {} h {:02} min {what}", m / 60, m % 60)
                });
                format!(
                    "{}% · {}{}{}",
                    b.get("percent").and_then(Value::as_u64).unwrap_or(0),
                    b.get("status").and_then(Value::as_str).unwrap_or("unknown").to_lowercase(),
                    left.unwrap_or_default(),
                    if ac.is_empty() { String::new() } else { format!(" · {ac}") }
                )
            }
        }
    }

    /// The mixer panel's controls (and `settings.mixer`).
    fn mixer_action(&mut self, action: &str, p: &Value) -> Result<(), String> {
        let (method, params) = match action {
            "default" => ("mixer.default", json!({"kind": p["kind"], "id": p["id"]})),
            "volume" => ("mixer.volume", json!({"target": p["target"], "value": p["value"]})),
            "mute" => ("mixer.mute", json!({"target": p["target"], "muted": p["muted"]})),
            "move" => ("mixer.move", json!({"stream": p["stream"], "output": p["output"]})),
            _ => return Err("action is default, volume, mute or move".into()),
        };
        self.calls.call(method, params, Pending::Mixer)
    }

    fn mixer_to_ui(&self, ui: &OptionsWindow) {
        let m = &self.mixer;
        let available = m["available"] == true;
        ui.set_mix_available(available);
        ui.set_mix_note(
            if m.is_null() {
                "Asking the sound service…".to_owned()
            } else {
                format!(
                    "The sound service cannot reach the sound server ({}). Install PipeWire (with pipewire-pulse) or PulseAudio and its pactl.",
                    m["error"].as_str().unwrap_or("not running")
                )
            }
            .into(),
        );
        let devices = |list: &Value| -> Vec<ui::MixDevice> {
            list.as_array()
                .into_iter()
                .flatten()
                .map(|d| ui::MixDevice {
                    id: d["id"].as_str().unwrap_or_default().into(),
                    label: d["label"].as_str().unwrap_or_default().into(),
                    volume: (d["volume"].as_f64().unwrap_or(0.0) * 100.0).round() as f32,
                    muted: d["muted"] == true,
                    current: d["default"] == true,
                })
                .collect()
        };
        ui.set_mix_outputs(model(devices(&m["outputs"])));
        ui.set_mix_inputs(model(devices(&m["inputs"])));
        let streams: Vec<ui::MixStream> = m["streams"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| ui::MixStream {
                index: s["index"].as_i64().unwrap_or(0) as i32,
                app: s["app"].as_str().unwrap_or_default().into(),
                title: s["title"].as_str().unwrap_or_default().into(),
                volume: (s["volume"].as_f64().unwrap_or(0.0) * 100.0).round() as f32,
                muted: s["muted"] == true,
                device: s["device"].as_str().unwrap_or_default().into(),
            })
            .collect();
        ui.set_mix_streams(model(streams));
    }

    fn profile_list(&self) -> Vec<Value> {
        self.profiles["profiles"].as_array().cloned().unwrap_or_default()
    }

    /// The profile in the studio: the one picked, else the active one.
    fn studio_profile(&self) -> Option<Value> {
        let list = self.profile_list();
        let want = self.studio_id.clone().or_else(|| self.profiles["active"].as_str().map(str::to_owned))?;
        list.into_iter().find(|p| p["id"] == want.as_str())
    }

    fn avatar_image(avatar: &Value, size: u32) -> slint::Image {
        let a: neontv_assets::avatar::Avatar = serde_json::from_value(avatar.clone()).unwrap_or_default();
        slint::Image::load_from_svg_data(neontv_assets::avatar::svg(&a, size).as_bytes()).unwrap_or_default()
    }

    /// The studio's buttons (and `settings.avatar`).
    fn avatar_action(&mut self, action: &str, p: &Value) -> Result<(), String> {
        use neontv_assets::avatar::{Avatar, PARTS};
        let current = self.studio_profile();
        let id = || current.as_ref().and_then(|c| c["id"].as_str()).map(str::to_owned).ok_or("no profile picked");
        match action {
            "edit" => {
                let want = p["id"].as_str().unwrap_or_default();
                if !self.profile_list().iter().any(|x| x["id"] == want) {
                    return Err(format!("no profile {want:?}"));
                }
                self.studio_id = Some(want.to_owned());
            }
            "new" => {
                let taken: Vec<String> =
                    self.profile_list().iter().filter_map(|x| x["name"].as_str().map(str::to_lowercase)).collect();
                let name = p["name"].as_str().map(str::to_owned).unwrap_or_else(|| {
                    (1..)
                        .map(|n| format!("Player {n}"))
                        .find(|n| !taken.contains(&n.to_lowercase()))
                        .expect("a free name")
                });
                let _ = self.calls.call("profile.create", json!({"name": name}), Pending::ProfileMade);
            }
            "part" => {
                let part = p["part"].as_str().unwrap_or_default();
                if !PARTS.iter().any(|(x, _, _)| *x == part) {
                    return Err(format!("no part {part:?}"));
                }
                self.studio_part = part.to_owned();
            }
            "set" | "random" => {
                let id = id()?;
                let mut avatar: Avatar =
                    current.as_ref().and_then(|c| serde_json::from_value(c["avatar"].clone()).ok()).unwrap_or_default();
                if action == "set" {
                    let part = p["part"].as_str().unwrap_or(&self.studio_part).to_owned();
                    let value = p["value"].as_u64().ok_or("`value` is required")? as usize;
                    avatar.set(&part, value)?;
                } else {
                    let seed = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(1, |d| d.as_nanos() as u64);
                    avatar = Avatar::random(seed);
                }
                // Show it at once; neontvd confirms with profile.changed.
                if let Some(list) = self.profiles["profiles"].as_array_mut()
                    && let Some(x) = list.iter_mut().find(|x| x["id"] == id.as_str())
                {
                    x["avatar"] = json!(avatar);
                }
                let _ = self.calls.call(
                    "profile.update",
                    json!({"id": id, "avatar": avatar}),
                    Pending::Set("NeonAvatar".into()),
                );
            }
            "name" => {
                let name = p["name"].as_str().unwrap_or_default().trim().to_owned();
                if name.is_empty() {
                    return Err("a profile needs a name".into());
                }
                let _ =
                    self.calls.call("profile.update", json!({"id": id()?, "name": name}), Pending::Set("Name".into()));
            }
            "color" => {
                let i = p["value"].as_u64().unwrap_or(0) as usize;
                let c = ACCENTS.get(i).ok_or("no such colour")?;
                let _ =
                    self.calls.call("profile.update", json!({"id": id()?, "color": c}), Pending::Set("Colour".into()));
            }
            "activate" => {
                let _ = self.calls.call("profile.select", json!({"id": id()?}), Pending::Set("Active profile".into()));
            }
            "delete" => {
                let _ = self.calls.call("profile.delete", json!({"id": id()?}), Pending::Set("Profile deleted".into()));
                self.studio_id = None;
            }
            _ => return Err(format!("unknown action {action:?}")),
        }
        Ok(())
    }

    fn studio_to_ui(&self, ui: &OptionsWindow) {
        use neontv_assets::avatar::{PARTS, choice_names, palette};
        let studio = self.studio_profile();
        let editing = studio.as_ref().and_then(|s| s["id"].as_str()).unwrap_or_default().to_owned();
        let active = self.profiles["active"].as_str().unwrap_or_default();
        let cards: Vec<ui::ProfileCard> = self
            .profile_list()
            .iter()
            .map(|p| ui::ProfileCard {
                id: p["id"].as_str().unwrap_or_default().into(),
                name: p["name"].as_str().unwrap_or_default().into(),
                avatar: Self::avatar_image(&p["avatar"], 144),
                active: p["id"] == active,
                editing: p["id"] == editing.as_str(),
            })
            .collect();
        ui.set_profile_cards(model(cards));
        ui.set_studio_id(editing.as_str().into());
        let Some(s) = studio else { return };
        ui.set_studio_name(s["name"].as_str().unwrap_or_default().into());
        ui.set_studio_avatar(Self::avatar_image(&s["avatar"], 440));
        ui.set_studio_active(s["id"] == active);
        let parts: Vec<ui::Choice> = PARTS
            .iter()
            .map(|(p, label, _)| ui::Choice {
                label: (*label).into(),
                value: (*p).into(),
                current: *p == self.studio_part,
            })
            .collect();
        ui.set_studio_parts(model(parts));
        let current = s["avatar"][self.studio_part.as_str()].as_u64().unwrap_or(0) as i32;
        let n = PARTS.iter().find(|(p, _, _)| *p == self.studio_part).map_or(0, |(_, _, n)| *n);
        let choices: Vec<ui::PartChoice> = (0..n)
            .map(|i| {
                let swatch = palette(&self.studio_part)
                    .and_then(|pal| pal.get(i))
                    .and_then(|c| c.parse::<neontv_config::types::Color>().ok());
                ui::PartChoice {
                    label: choice_names(&self.studio_part).get(i).copied().unwrap_or_default().into(),
                    value: i as i32,
                    current: i as i32 == current,
                    is_color: swatch.is_some(),
                    swatch: swatch.map(color).unwrap_or_default(),
                }
            })
            .collect();
        ui.set_studio_choices(model(choices));
        let colors: Vec<slint::Color> =
            ACCENTS.iter().filter_map(|c| c.parse::<neontv_config::types::Color>().ok()).map(color).collect();
        ui.set_studio_colors(model(colors));
        let fav = s["color"].as_str().unwrap_or_default();
        ui.set_studio_color(ACCENTS.iter().position(|c| c.eq_ignore_ascii_case(fav)).map_or(-1, |i| i as i32));
    }

    /// BlueZ's remotes, with what the compositor knows (player, battery).
    fn remote_cards(&self) -> Vec<ui::RemoteCard> {
        let live = self.remotes["remotes"].as_array().cloned().unwrap_or_default();
        self.bt_snap
            .remotes
            .iter()
            .map(|f| {
                let seen =
                    live.iter().find(|r| r["address"].as_str().is_some_and(|a| a.eq_ignore_ascii_case(&f.address)));
                let status = match (f.paired, f.connected, seen) {
                    (_, true, Some(r)) => {
                        let battery = r["battery"].as_u64().map(|b| format!(" · battery {b}%")).unwrap_or_default();
                        let ir = if r["ir_visible"] == true { " · sees the sensor bar" } else { "" };
                        format!("Player {}{battery}{ir}", r["player"])
                    }
                    (_, true, None) => "Connected".to_owned(),
                    (true, false, _) => "Paired · press any button to connect".to_owned(),
                    (false, _, _) => "Found · pair to use it".to_owned(),
                };
                ui::RemoteCard {
                    address: f.address.as_str().into(),
                    title: if f.plus { "NeonRemote Plus" } else { "NeonRemote" }.into(),
                    status: status.into(),
                    paired: f.paired,
                    connected: f.connected,
                }
            })
            .collect()
    }

    fn remote_note(&self) -> String {
        if let Some(b) = &self.bt_busy {
            return b.clone();
        }
        if let Some(e) = &self.bt_error {
            return e.clone();
        }
        if self.bt_snap.adapter.is_none() {
            return "Looking for a Bluetooth adapter…".into();
        }
        if self.bt_snap.discovering {
            return "Searching… press SYNC under the battery cover (or hold 1 and 2).".into();
        }
        if self.bt_snap.remotes.is_empty() {
            return "No remotes yet: Search, then press SYNC on the remote.".into();
        }
        String::new()
    }
}

fn to_ui_row(r: &Row) -> ui::Row {
    let swatch = if r.kind == RowKind::Color {
        r.value.as_str().and_then(|s| s.parse::<neontv_config::types::Color>().ok()).map(color).unwrap_or_default()
    } else {
        slint::Color::default()
    };
    ui::Row {
        path: r.path.as_str().into(),
        label: r.label.as_str().into(),
        description: r.description.as_str().into(),
        kind: r.kind as i32,
        on: r.value.as_bool().unwrap_or(false),
        number: r.number() as f32,
        minimum: r.minimum as f32,
        maximum: r.maximum as f32,
        step: r.step as f32,
        decimals: r.decimals,
        text: r.text().into(),
        choices: model(r.choices.iter().map(|c| SharedString::from(c.as_str())).collect()),
        chosen: r.chosen(),
        swatch,
        modified: r.modified,
    }
}
