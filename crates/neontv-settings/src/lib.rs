//! `neontv-settings`: the Options channel.
//!
//! Pages of items (`settings_menu.pages`, 1/2/3 by default); each item edits
//! part of the configuration. Rows are generated from `config.keys` (type,
//! description, allowed values and ranges) so every key is editable, with
//! dedicated panels for theme and icon packs, accent colours, modes, sound
//! cues, hotkeys and system information. Every change applies live and is
//! saved to the user's `neontv.toml`. The `settings` namespace drives it from
//! scripts and tests.

pub mod catalog;

mod ui {
    slint::slint! {
        #[edition = "1.19"]
        export { OptionsWindow, ItemTile, Row, PackCard, ModeCard, Pair, Palette } from "../ui/options.slint";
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
                    &["config.changed", "theme.changed", "icons.changed", "mode.changed"],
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
                if let Ok(cfg) = serde_json::from_value::<Config>(v.clone()) {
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
            Extra::None | Extra::Sounds | Extra::Hotkeys => {}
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
            _ => return Err(RpcError::method_not_found(method)),
        }
        Ok(self.state_json())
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
