//! `neontv-store`: the Homebrew Store channel.
//!
//! A Slint app on top of neontvd's package engine: search the repos, the AUR
//! and Flatpak, browse by category, read an AUR package's PKGBUILD before
//! building it, install/remove/update with live progress from `pkg.job.*`
//! events, and follow the theme pack's palette live. It also provides the
//! `store` namespace so the Store can be driven by scripts, hotkeys and
//! tests (`store.search`, `store.tab`, `store.open`, `store.install`, …).

pub mod model;

mod ui {
    slint::slint! {
        #[edition = "1.19"]
        export { StoreWindow, Card, JobRow, Palette } from "../ui/store.slint";
    }
}

use model::{Jobs, Pkg, busy_text, category_query, monogram};
use neontv_assets::pack::{self, Kind};
use neontv_assets::theme::{Palette, Theme};
use neontv_config::Config;
use neontv_ipc::proto::{Id, RpcError, code};
use neontv_ipc::{Bridge, BridgeEvent};
use serde::Deserialize;
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use ui::{Card, JobRow, StoreWindow};

/// Wayland app id the Store channel matches.
pub const APP_ID: &str = "org.neontv.Store";

#[derive(clap::Parser, Debug, Default)]
#[command(name = "neontv-store", version, about = "NeonTV Homebrew Store")]
pub struct Args {
    /// neontvd socket (default: $NEONTV_SOCKET or the runtime directory).
    #[arg(long, value_name = "PATH")]
    pub socket: Option<PathBuf>,
    /// Search for this as soon as the Store is connected.
    #[arg(long, value_name = "TEXT")]
    pub search: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Discover,
    Installed,
    Updates,
    Activity,
}

impl Tab {
    fn index(self) -> i32 {
        self as i32
    }

    fn from_index(i: i32) -> Self {
        match i {
            1 => Self::Installed,
            2 => Self::Updates,
            3 => Self::Activity,
            _ => Self::Discover,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Discover => "discover",
            Self::Installed => "installed",
            Self::Updates => "updates",
            Self::Activity => "activity",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "discover" => Self::Discover,
            "installed" => Self::Installed,
            "updates" => Self::Updates,
            "activity" => Self::Activity,
            _ => return None,
        })
    }
}

#[derive(Debug)]
enum Pending {
    Config,
    Categories,
    Backends,
    Jobs,
    /// Results for the list with this sequence number.
    List(u64),
    /// Updates (for the badge, and the list when `seq` matches).
    Updates(Option<u64>),
    Info(String),
    Review(String),
    Change(String),
    Ignore(String),
}

pub struct Store {
    ui: slint::Weak<StoreWindow>,
    bridge: Bridge,
    pending: HashMap<Id, Pending>,
    cfg: Config,
    connected: bool,
    tab: Tab,
    query: String,
    category: String,
    categories: Vec<String>,
    results: Vec<Pkg>,
    updates: Vec<Pkg>,
    jobs: Jobs,
    details: Option<Pkg>,
    review: Option<String>,
    confirm_remove: bool,
    status: String,
    loading: bool,
    seq: u64,
    backends: String,
    initial_search: Option<String>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("tab", &self.tab).field("query", &self.query).finish_non_exhaustive()
    }
}

thread_local! {
    static STORE: RefCell<Option<Store>> = const { RefCell::new(None) };
}

fn with_store(f: impl FnOnce(&mut Store)) {
    STORE.with(|s| {
        if let Some(store) = s.borrow_mut().as_mut() {
            f(store);
        }
    });
}

fn slint_color(c: neontv_config::types::Color) -> slint::Color {
    slint::Color::from_argb_u8(c.a, c.r, c.g, c.b)
}

fn first_family(list: &str, fallback: &str) -> SharedString {
    list.split(',').map(str::trim).find(|f| !f.is_empty()).unwrap_or(fallback).into()
}

pub fn main_with_args(args: Args) -> anyhow::Result<()> {
    let filter = std::env::var("NEONTV_LOG").unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_new(filter).unwrap_or_else(|_| "info".into()))
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();
    let ui = StoreWindow::new()?;
    if let Err(e) = slint::set_xdg_app_id(APP_ID) {
        tracing::warn!("cannot set the app id: {e}");
    }
    let path = args.socket.clone().unwrap_or_else(neontv_ipc::default_socket_path);
    let bridge = Bridge::spawn(path, Duration::from_secs(1), |ev| {
        let _ = slint::invoke_from_event_loop(move || with_store(|s| s.on_bridge(ev)));
    });
    STORE.with(|s| *s.borrow_mut() = Some(Store::new(ui.as_weak(), bridge, args.search)));
    wire(&ui);
    with_store(Store::refresh);
    ui.run()?;
    STORE.with(|s| {
        if let Some(store) = s.borrow_mut().take() {
            store.bridge.shutdown();
        }
    });
    Ok(())
}

fn wire(ui: &StoreWindow) {
    ui.on_search(|q| with_store(|s| s.search(q.to_string())));
    ui.on_pick_category(|c| with_store(|s| s.pick_category(c.to_string())));
    ui.on_pick_tab(|t| with_store(|s| s.pick_tab(Tab::from_index(t))));
    ui.on_open(|id| with_store(|s| s.open(&id)));
    ui.on_install(|id| with_store(|s| s.install(&id)));
    ui.on_remove(|id| with_store(|s| s.remove(&id)));
    ui.on_confirm_remove_yes(|id| with_store(|s| s.confirm_remove(&id)));
    ui.on_accept_review(|id| with_store(|s| s.accept_review(&id)));
    ui.on_close_details(|| with_store(Store::close_details));
    ui.on_upgrade_all(|| with_store(Store::upgrade_all));
    ui.on_cancel_job(|id| with_store(|s| s.cancel_job(id as u64)));
}

impl Store {
    fn new(ui: slint::Weak<StoreWindow>, bridge: Bridge, initial_search: Option<String>) -> Self {
        Self {
            ui,
            bridge,
            pending: HashMap::new(),
            cfg: Config::default(),
            connected: false,
            tab: Tab::Discover,
            query: String::new(),
            category: String::new(),
            categories: Vec::new(),
            results: Vec::new(),
            updates: Vec::new(),
            jobs: Jobs::default(),
            details: None,
            review: None,
            confirm_remove: false,
            status: "Connecting to neontvd…".into(),
            loading: false,
            seq: 0,
            backends: String::new(),
            initial_search,
        }
    }

    fn call(&mut self, method: &str, params: Value, pending: Pending) {
        match self.bridge.call(method, params) {
            Ok(id) => {
                self.pending.insert(id, pending);
            }
            Err(e) => {
                self.status = format!("{method}: {e}");
                self.refresh();
            }
        }
    }

    fn on_bridge(&mut self, ev: BridgeEvent) {
        match ev {
            BridgeEvent::Connected => {
                self.connected = true;
                self.status = "Connected".into();
                self.call("neontv.hello", json!({"client": "neontv-store"}), Pending::Ignore("neontv.hello".into()));
                self.call(
                    "provider.register",
                    json!({"namespace": "store"}),
                    Pending::Ignore("provider.register".into()),
                );
                self.call(
                    "events.subscribe",
                    json!({"topics": ["config.changed", "theme.changed", "pkg.job.*"]}),
                    Pending::Ignore("events.subscribe".into()),
                );
                self.call("config.get", json!({}), Pending::Config);
                self.call("pkg.categories", Value::Null, Pending::Categories);
                self.call("pkg.backends", Value::Null, Pending::Backends);
                self.call("pkg.jobs", Value::Null, Pending::Jobs);
                self.call("pkg.updates", json!({}), Pending::Updates(None));
                if let Some(q) = self.initial_search.take() {
                    self.search(q);
                }
            }
            BridgeEvent::Disconnected(_) => {
                self.connected = false;
                self.pending.clear();
            }
            BridgeEvent::Response(r) => {
                let pending = r.id.as_ref().and_then(|id| self.pending.remove(id));
                if let Some(p) = pending {
                    self.on_response(p, r.into_result());
                }
            }
            BridgeEvent::Event(ev) => self.on_event(&ev.topic, &ev.data),
            BridgeEvent::Call(req) => {
                let result = self.provide(&req.method, req.params());
                if let Some(id) = req.id {
                    let _ = self.bridge.respond(id, result);
                }
            }
        }
        self.refresh();
    }

    fn on_response(&mut self, pending: Pending, result: Result<Value, RpcError>) {
        let v = match result {
            Ok(v) => v,
            Err(e) => {
                match &pending {
                    Pending::List(seq) if *seq == self.seq => {
                        self.loading = false;
                        self.results.clear();
                    }
                    Pending::Review(_) => self.review = Some(format!("Could not fetch the PKGBUILD: {}", e.message)),
                    _ => {}
                }
                match &pending {
                    Pending::Ignore(what) => tracing::warn!("{what}: {}", e.message),
                    _ => self.status = e.message,
                }
                return;
            }
        };
        match pending {
            Pending::Config => {
                if let Ok(cfg) = serde_json::from_value::<Config>(v) {
                    self.cfg = cfg;
                    self.apply_palette();
                }
            }
            Pending::Categories => {
                self.categories =
                    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
            }
            Pending::Backends => {
                let names: Vec<String> = v
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|b| b["available"].as_bool() == Some(true))
                    .filter_map(|b| b["id"].as_str().map(str::to_owned))
                    .collect();
                self.backends =
                    if names.is_empty() { "no package backends available".into() } else { names.join(" · ") };
            }
            Pending::Jobs => self.jobs.load(&v),
            Pending::List(seq) => {
                if seq != self.seq {
                    return;
                }
                self.loading = false;
                self.results = v["results"].as_array().into_iter().flatten().filter_map(Pkg::from_package).collect();
                let errors: Vec<String> = v["errors"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(b, e)| format!("{b}: {}", e.as_str().unwrap_or("error")))
                    .collect();
                let n = self.visible().len();
                self.status = match (self.tab, self.query.is_empty()) {
                    (Tab::Installed, _) => format!("{n} installed"),
                    (_, false) => format!("{n} results for “{}”", self.query),
                    (_, true) => format!("{n} in {}", self.category),
                };
                if !errors.is_empty() {
                    self.status.push_str(&format!(" · {}", errors.join(" · ")));
                }
            }
            Pending::Updates(seq) => {
                self.updates = v["results"].as_array().into_iter().flatten().filter_map(Pkg::from_update).collect();
                if seq == Some(self.seq) {
                    self.loading = false;
                    self.results = self.updates.clone();
                    self.status = format!("{} updates", self.updates.len());
                }
            }
            Pending::Info(id) => {
                if let Some(d) = self.details.as_mut().filter(|d| d.id == id) {
                    d.add_info(&v);
                }
            }
            Pending::Review(id) => {
                if self.details.as_ref().is_some_and(|d| d.id == id) {
                    let text = v["pkgbuild"].as_str().unwrap_or("(empty PKGBUILD)");
                    let url = v["url"].as_str().unwrap_or_default();
                    self.review = Some(format!("# {url}\n\n{text}"));
                }
            }
            Pending::Change(verb) => {
                let n = v["jobs"].as_array().map_or(0, Vec::len);
                self.status = format!("{verb}: {n} job(s) queued");
            }
            Pending::Ignore(_) => {}
        }
    }

    fn on_event(&mut self, topic: &str, data: &Value) {
        match topic {
            "config.changed" | "theme.changed" => self.call("config.get", json!({}), Pending::Config),
            t if t.starts_with("pkg.job.") => {
                if let Some(done) = self.jobs.event(t, data) {
                    self.status = format!("{}: {}", done.title(), done.message);
                    // Installed state and updates changed.
                    self.call("pkg.updates", json!({}), Pending::Updates(None));
                    if done.state == "succeeded" {
                        self.reload_tab();
                    }
                }
            }
            _ => {}
        }
    }

    fn apply_palette(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let theme = pack::find(Kind::Theme, &self.cfg.theme.pack, &pack::theme_dirs())
            .and_then(|d| Theme::load(&d).ok())
            .or_else(|| {
                pack::find(Kind::Theme, neontv_assets::DEFAULT_PACK, &pack::theme_dirs())
                    .and_then(|d| Theme::load(&d).ok())
            });
        let manifest = theme.as_ref().map(|t| t.manifest.clone()).unwrap_or_default();
        let pal = Palette::resolve(&manifest, &self.cfg.theme.overrides);
        let p = ui.global::<ui::Palette>();
        let c = |t: &str| slint_color(pal.get(t));
        p.set_background(c("background"));
        p.set_surface(c("surface"));
        p.set_surface_alt(c("surface_alt"));
        p.set_text(c("text"));
        p.set_text_dim(c("text_dim"));
        p.set_accent(c("accent"));
        p.set_accent_alt(c("accent_alt"));
        p.set_frame(c("tile_frame"));
        p.set_glow(slint_color(pal.color(&manifest.frame.glow)));
        p.set_button(c("button"));
        p.set_success(c("success"));
        p.set_warning(c("warning"));
        p.set_urgent(c("urgent"));
        p.set_progress(c("progress"));
        p.set_progress_track(c("progress_track"));
        p.set_font(first_family(&manifest.fonts.ui, "Inter"));
        p.set_title_font(first_family(&manifest.fonts.title, "Inter"));
        p.set_mono_font(first_family(&manifest.fonts.mono, "DejaVu Sans Mono"));
    }

    /// Results of the current tab after the category filter.
    fn visible(&self) -> Vec<&Pkg> {
        self.results
            .iter()
            .filter(|p| self.tab != Tab::Discover || self.category.is_empty() || p.category == self.category)
            .collect()
    }

    fn card(&self, p: &Pkg) -> Card {
        let job = self.jobs.for_package(&p.id);
        Card {
            id: p.id.as_str().into(),
            name: p.name.as_str().into(),
            monogram: monogram(&p.name).into(),
            version: p.version.as_str().into(),
            backend: p.backend.as_str().into(),
            description: p.description.as_str().into(),
            category: p.category.as_str().into(),
            installed: p.installed,
            update_to: p.update_to.clone().unwrap_or_default().into(),
            busy: job.is_some(),
            progress: job.map_or(-1.0, |j| j.progress),
            status: job.map(busy_text).unwrap_or_default().into(),
        }
    }

    /// Push the state into the UI.
    fn refresh(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let cards: Vec<Card> = self.visible().into_iter().map(|p| self.card(p)).collect();
        ui.set_cards(ModelRc::from(Rc::new(VecModel::from(cards))));
        let cats: Vec<SharedString> = self.categories.iter().map(|c| c.as_str().into()).collect();
        if ui.get_categories().row_count() != cats.len() {
            ui.set_categories(ModelRc::from(Rc::new(VecModel::from(cats))));
        }
        let jobs: Vec<JobRow> = self
            .jobs
            .rows()
            .iter()
            .map(|j| JobRow {
                id: j.id as i32,
                title: j.title().into(),
                progress: j.progress,
                message: j.message.as_str().into(),
                state: j.state.as_str().into(),
            })
            .collect();
        ui.set_jobs(ModelRc::from(Rc::new(VecModel::from(jobs))));
        ui.set_active_jobs(self.jobs.active() as i32);
        ui.set_tab(self.tab.index());
        ui.set_category(self.category.as_str().into());
        ui.set_loading(self.loading);
        ui.set_status(self.status.as_str().into());
        ui.set_connected(self.connected);
        ui.set_updates_count(self.updates.len() as i32);
        ui.set_backends_text(self.backends.as_str().into());
        ui.set_empty_text(
            match self.tab {
                Tab::Discover if self.query.is_empty() && self.category.is_empty() => {
                    "Search the repos, the AUR and Flathub — or pick a category."
                }
                Tab::Discover => "Nothing found.",
                Tab::Installed => "Nothing installed through these backends.",
                Tab::Updates => "Everything is up to date.",
                Tab::Activity => "",
            }
            .into(),
        );
        // Keep the details panel's package in sync with jobs.
        let details = self.details.as_ref().map(|d| {
            let fresh = self.results.iter().find(|p| p.id == d.id).map_or_else(
                || d.clone(),
                |p| {
                    let mut p = p.clone();
                    p.extra.clone_from(&d.extra);
                    p
                },
            );
            (self.card(&fresh), fresh.details_text())
        });
        ui.set_details_open(details.is_some());
        if let Some((card, text)) = details {
            ui.set_details(card);
            ui.set_details_text(text.into());
        }
        ui.set_review_open(self.review.is_some());
        ui.set_review_text(self.review.clone().unwrap_or_default().into());
        ui.set_confirm_remove(self.confirm_remove);
    }

    fn find(&self, id: &str) -> Option<Pkg> {
        self.results.iter().chain(&self.updates).find(|p| p.id == id).cloned()
    }

    pub fn search(&mut self, query: String) {
        self.query = query.trim().to_owned();
        if let Some(ui) = self.ui.upgrade() {
            ui.set_query(self.query.as_str().into());
        }
        self.tab = Tab::Discover;
        self.run_search();
    }

    fn run_search(&mut self) {
        let q = if self.query.is_empty() {
            category_query(&self.cfg.store.categories, &self.category)
        } else {
            Some(self.query.clone())
        };
        self.seq += 1;
        let Some(q) = q else {
            self.results.clear();
            self.loading = false;
            self.status = "Type to search, or pick a category".into();
            self.refresh();
            return;
        };
        self.loading = true;
        self.results.clear();
        self.status = format!("Searching for “{q}”…");
        let seq = self.seq;
        self.call("pkg.search", json!({"query": q, "limit": self.cfg.store.search_limit}), Pending::List(seq));
        self.refresh();
    }

    fn reload_tab(&mut self) {
        match self.tab {
            Tab::Discover => {
                if !self.results.is_empty() || !self.query.is_empty() || !self.category.is_empty() {
                    self.run_search();
                }
            }
            t => self.pick_tab(t),
        }
    }

    pub fn pick_category(&mut self, category: String) {
        self.category = category;
        self.tab = Tab::Discover;
        if self.query.is_empty() {
            self.run_search();
        } else {
            self.refresh();
        }
    }

    pub fn pick_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.seq += 1;
        let seq = self.seq;
        match tab {
            Tab::Discover => return self.run_search(),
            Tab::Installed => {
                self.loading = true;
                self.results.clear();
                self.call("pkg.installed", json!({}), Pending::List(seq));
            }
            Tab::Updates => {
                self.loading = true;
                self.results.clear();
                self.call("pkg.updates", json!({}), Pending::Updates(Some(seq)));
            }
            Tab::Activity => self.results.clear(),
        }
        self.refresh();
    }

    pub fn open(&mut self, id: &str) {
        let Some(p) = self.find(id) else { return };
        self.details = Some(p);
        self.review = None;
        self.confirm_remove = false;
        self.call("pkg.info", json!({"id": id}), Pending::Info(id.to_owned()));
        self.refresh();
    }

    pub fn install(&mut self, id: &str) {
        let Some(p) = self.find(id) else { return };
        if p.update_to.is_some() {
            self.call("pkg.upgrade", json!({"packages": [id]}), Pending::Change("update".into()));
            return;
        }
        if p.backend == "aur" && self.cfg.store.aur.require_review {
            // Show the build script first.
            self.details = Some(p);
            self.confirm_remove = false;
            self.review = Some("Fetching the PKGBUILD…".into());
            self.call("pkg.review", json!({"id": id}), Pending::Review(id.to_owned()));
            self.refresh();
            return;
        }
        self.call("pkg.install", json!({"packages": [id]}), Pending::Change("install".into()));
    }

    pub fn accept_review(&mut self, id: &str) {
        self.review = None;
        self.call("pkg.install", json!({"packages": [id], "reviewed": true}), Pending::Change("install".into()));
        self.refresh();
    }

    pub fn remove(&mut self, id: &str) {
        if self.cfg.store.confirm_remove {
            if let Some(p) = self.find(id) {
                self.details = Some(p);
                self.review = None;
                self.confirm_remove = true;
                self.refresh();
            }
            return;
        }
        self.confirm_remove(id);
    }

    pub fn confirm_remove(&mut self, id: &str) {
        self.confirm_remove = false;
        self.call("pkg.remove", json!({"packages": [id]}), Pending::Change("remove".into()));
        self.refresh();
    }

    pub fn close_details(&mut self) {
        self.details = None;
        self.review = None;
        self.confirm_remove = false;
        self.refresh();
    }

    pub fn upgrade_all(&mut self) {
        self.call("pkg.upgrade", json!({}), Pending::Change("update".into()));
    }

    pub fn cancel_job(&mut self, job: u64) {
        self.call("pkg.cancel", json!({"job": job}), Pending::Ignore("pkg.cancel".into()));
    }

    fn state_json(&self) -> Value {
        let visible = self.visible();
        json!({
            "connected": self.connected,
            "tab": self.tab.name(),
            "query": self.query,
            "category": self.category,
            "categories": self.categories,
            "loading": self.loading,
            "status": self.status,
            "results": visible.len(),
            "packages": visible.iter().map(|p| json!({
                "id": p.id, "installed": p.installed, "update_to": p.update_to,
                "busy": self.jobs.for_package(&p.id).is_some(),
            })).collect::<Vec<_>>(),
            "updates": self.updates.len(),
            "details": self.details.as_ref().map(|d| d.id.clone()),
            "review_open": self.review.is_some(),
            "confirm_remove": self.confirm_remove,
            "jobs": self.jobs.rows().iter().map(|j| json!({
                "job": j.id, "title": j.title(), "state": j.state, "progress": j.progress, "message": j.message,
            })).collect::<Vec<_>>(),
        })
    }

    /// The `store` namespace.
    fn provide(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            query: Option<String>,
            category: Option<String>,
            tab: Option<String>,
            id: Option<String>,
        }
        let p: P = if params.is_null() {
            P::default()
        } else {
            serde_json::from_value(params.clone()).map_err(RpcError::invalid_params)?
        };
        let need_id = |p: &P| p.id.clone().ok_or_else(|| RpcError::invalid_params("`id` is required"));
        match method {
            "store.state" => {}
            "store.search" => {
                if let Some(c) = p.category {
                    self.category = c;
                }
                self.search(p.query.unwrap_or_default());
            }
            "store.tab" => {
                let name = p.tab.unwrap_or_default();
                let tab = Tab::parse(&name).ok_or_else(|| {
                    RpcError::invalid_params(format!("unknown tab {name:?} (discover, installed, updates, activity)"))
                })?;
                self.pick_tab(tab);
            }
            "store.open" | "store.install" | "store.remove" | "store.accept_review" => {
                let id = need_id(&p)?;
                if self.find(&id).is_none() {
                    return Err(RpcError::new(code::NOT_FOUND, format!("{id} is not in the current list")));
                }
                match method {
                    "store.open" => self.open(&id),
                    "store.install" => self.install(&id),
                    "store.remove" => self.remove(&id),
                    _ => self.accept_review(&id),
                }
            }
            "store.close" => self.close_details(),
            _ => return Err(RpcError::method_not_found(method)),
        }
        Ok(self.state_json())
    }
}
