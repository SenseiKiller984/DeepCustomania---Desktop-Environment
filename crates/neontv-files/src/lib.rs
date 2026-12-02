//! `neontv-files`: the Storage channel, NeonTV's file manager.
//!
//! Places (bookmarks, drives, the trash), grid and list views with sorting
//! and a filter, multi-selection, cut/copy/paste, rename, new folders,
//! deletion through the freedesktop.org trash (or permanently), archive
//! extraction, opening files with `files.open_with` or the desktop default,
//! and mounting removable drives through udisks. Long operations run in the
//! background with progress. The `files` namespace drives it from scripts
//! and tests.

pub mod drives;
pub mod fsops;

mod ui {
    slint::slint! {
        #[edition = "1.19"]
        export { StorageWindow, FileItem, Place, Palette } from "../ui/storage.slint";
    }
}

use fsops::{Entry, SortBy, Trashed};
use neontv_assets::icons::IconResolver;
use neontv_assets::raster::{self, Fit};
use neontv_config::Config;
use neontv_config::schema::{ExtractTarget, FileView, SortBy as CfgSort};
use neontv_ipc::BridgeEvent;
use neontv_ipc::proto::{RpcError, code};
use neontv_ui::{App, Calls, UiTheme, with_app};
use serde::Deserialize;
use serde_json::{Value, json};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};
use ui::StorageWindow;

/// Wayland app id the Storage channel matches.
pub const APP_ID: &str = "org.neontv.Files";
/// The pseudo path of the trash view.
pub const TRASH: &str = "trash:";

#[derive(clap::Parser, Debug, Default)]
#[command(name = "neontv-files", version, about = "NeonTV Storage")]
pub struct Args {
    /// neontvd socket (default: $NEONTV_SOCKET or the runtime directory).
    #[arg(long, value_name = "PATH")]
    pub socket: Option<PathBuf>,
    /// Folder to open (default: `files.start_dir`).
    pub path: Option<PathBuf>,
}

#[derive(Debug)]
enum Pending {
    Config,
    Ignore(String),
}

#[derive(Debug)]
struct Dialog {
    kind: String,
    text: String,
    input: String,
}

/// Icon rasters as Slint images, per name and size.
struct Icons {
    resolver: IconResolver,
    cache: HashMap<(String, u32), Image>,
}

impl Icons {
    fn new(cfg: &Config) -> Self {
        Self { resolver: IconResolver::new(&cfg.icons), cache: HashMap::new() }
    }

    fn get(&mut self, names: &[&str], px: u32) -> Image {
        let key = (names.join("|"), px);
        if let Some(i) = self.cache.get(&key) {
            return i.clone();
        }
        let img = names
            .iter()
            .find_map(|n| self.resolver.lookup(n, px))
            .and_then(|f| raster::load(&f.path, px, px, Fit::Contain).ok())
            .map(|pm| {
                let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(pm.data(), pm.width(), pm.height());
                Image::from_rgba8_premultiplied(buf)
            })
            .unwrap_or_default();
        self.cache.insert(key, img.clone());
        img
    }
}

struct Job {
    label: String,
    progress: f32,
}

pub struct Storage {
    ui: slint::Weak<StorageWindow>,
    calls: Calls<Pending>,
    connected: bool,
    cfg: Config,
    cwd: PathBuf,
    in_trash: bool,
    history: Vec<(PathBuf, bool)>,
    entries: Vec<Entry>,
    trashed: Vec<Trashed>,
    selected: BTreeSet<String>,
    anchor: Option<String>,
    clipboard: Option<(Vec<PathBuf>, bool)>,
    filter: String,
    dialog: Option<Dialog>,
    icons: Icons,
    job: Option<Job>,
    drives: Vec<drives::Drive>,
    mount_tried: HashSet<String>,
    status: String,
    trash_dir: PathBuf,
    dir_stamp: Option<SystemTime>,
    poll: slint::Timer,
    last_drive_scan: Option<Instant>,
    /// No folder was given: open `files.start_dir` once the configuration
    /// from neontvd is in.
    use_start_dir: bool,
}

impl std::fmt::Debug for Storage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Storage").field("cwd", &self.cwd).field("in_trash", &self.in_trash).finish_non_exhaustive()
    }
}

fn go(f: impl FnOnce(&mut Storage)) {
    let _ = with_app::<Storage, _>(f);
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(v)))
}

/// `*`-wildcard match (for `files.open_with` MIME globs).
pub fn wildcard(pattern: &str, text: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == text,
        Some((head, rest)) => {
            text.starts_with(head) && (0..=text.len() - head.len()).any(|i| wildcard(rest, &text[head.len() + i..]))
        }
    }
}

/// The command that opens `path` (`%f` replaced, or the path appended).
pub fn open_command(cfg: &Config, path: &Path, is_dir: bool) -> Vec<String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mime = fsops::mime_of(&name, is_dir);
    let p = path.display().to_string();
    match cfg.files.open_with.iter().find(|(glob, cmd)| !cmd.is_empty() && wildcard(glob, &mime)) {
        Some((_, cmd)) => {
            let mut argv: Vec<String> = cmd.iter().map(|a| a.replace("%f", &p)).collect();
            if !cmd.iter().any(|a| a.contains("%f")) {
                argv.push(p);
            }
            argv
        }
        None => vec!["xdg-open".into(), p],
    }
}

fn date(t: Option<SystemTime>) -> String {
    t.map(|t| {
        let tm = neontv_assets::clock::local(t);
        format!("{:04}-{:02}-{:02} {:02}:{:02}", tm.year, tm.month, tm.day, tm.hour, tm.minute)
    })
    .unwrap_or_default()
}

fn sort_of(s: CfgSort) -> SortBy {
    match s {
        CfgSort::Name => SortBy::Name,
        CfgSort::Size => SortBy::Size,
        CfgSort::Modified => SortBy::Modified,
        CfgSort::Type => SortBy::Type,
    }
}

pub fn main_with_args(args: Args) -> anyhow::Result<()> {
    neontv_ui::init_logging();
    let ui = StorageWindow::new()?;
    if let Err(e) = slint::set_xdg_app_id(APP_ID) {
        tracing::warn!("cannot set the app id: {e}");
    }
    let cfg = Config::default();
    let start = args.path.clone().unwrap_or_else(|| neontv_config::xdg::expand(&cfg.files.start_dir));
    let bridge = neontv_ui::connect::<Storage>(args.socket.clone());
    neontv_ui::install(Storage {
        ui: ui.as_weak(),
        calls: Calls::new(bridge),
        connected: false,
        icons: Icons::new(&cfg),
        cfg,
        cwd: start,
        in_trash: false,
        history: Vec::new(),
        entries: Vec::new(),
        trashed: Vec::new(),
        selected: BTreeSet::new(),
        anchor: None,
        clipboard: None,
        filter: String::new(),
        dialog: None,
        job: None,
        drives: Vec::new(),
        mount_tried: HashSet::new(),
        status: String::new(),
        trash_dir: fsops::trash_dir(),
        dir_stamp: None,
        poll: slint::Timer::default(),
        last_drive_scan: None,
        use_start_dir: args.path.is_none(),
    });
    wire(&ui);
    go(|s| {
        s.reload();
        s.scan_drives();
        s.refresh();
        // Follow changes made elsewhere, and drives coming and going.
        s.poll.start(slint::TimerMode::Repeated, Duration::from_millis(1500), || go(Storage::tick));
    });
    ui.run()?;
    if let Some(s) = neontv_ui::take_app::<Storage>() {
        s.calls.bridge().shutdown();
    }
    Ok(())
}

fn wire(ui: &StorageWindow) {
    ui.on_go_place(|p| go(|s| s.go_place(&p)));
    ui.on_place_action(|p| go(|s| s.place_action(&p)));
    ui.on_select(|n, c, sh| go(|s| s.select(&n, c, sh)));
    ui.on_activate(|n| go(|s| s.activate(&n)));
    ui.on_action(|a| go(|s| s.action(&a, None)));
    ui.on_set_view(|g| go(|s| s.persist("files.view", json!(if g { "grid" } else { "list" }))));
    ui.on_set_hidden(|h| go(|s| s.persist("files.show_hidden", json!(h))));
    ui.on_set_sort(|k| go(|s| s.set_sort(&k)));
    ui.on_dialog_ok(|t| go(|s| s.dialog_ok(t.to_string())));
    ui.on_dialog_cancel(|| go(|s| s.set_dialog(None)));
    ui.on_filter_changed(|t| go(|s| s.set_filter(t.to_string())));
    ui.on_key(|t, c, sh| go(|s| s.key(&t, c, sh)));
}

impl App for Storage {
    fn on_bridge(&mut self, ev: BridgeEvent) {
        match ev {
            BridgeEvent::Connected => {
                self.connected = true;
                self.calls.introduce(
                    "neontv-files",
                    Some("files"),
                    &["config.changed", "theme.changed", "icons.changed"],
                    Pending::Ignore,
                );
                let _ = self.calls.call("config.get", json!({}), Pending::Config);
            }
            BridgeEvent::Disconnected(_) => {
                self.connected = false;
                self.calls.clear();
            }
            BridgeEvent::Response(r) => match (self.calls.take(r.id.as_ref()), r.into_result()) {
                (Some(Pending::Config), Ok(v)) => {
                    if let Ok(cfg) = serde_json::from_value::<Config>(v) {
                        self.apply_config(cfg);
                    }
                }
                (Some(Pending::Ignore(what)), Err(e)) => tracing::warn!("{what}: {}", e.message),
                (Some(_), Err(e)) => self.status = e.message,
                _ => {}
            },
            BridgeEvent::Event(ev) => {
                if matches!(ev.topic.as_str(), "config.changed" | "theme.changed" | "icons.changed")
                    && !self.calls.any(|p| matches!(p, Pending::Config))
                {
                    let _ = self.calls.call("config.get", json!({}), Pending::Config);
                }
            }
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

impl Storage {
    fn apply_config(&mut self, cfg: Config) {
        let first = self.use_start_dir;
        let relist = cfg.files.show_hidden != self.cfg.files.show_hidden
            || cfg.files.sort_by != self.cfg.files.sort_by
            || cfg.files.sort_descending != self.cfg.files.sort_descending
            || cfg.files.directories_first != self.cfg.files.directories_first;
        if cfg.icons != self.cfg.icons || cfg.theme.pack != self.cfg.theme.pack {
            self.icons = Icons::new(&cfg);
        }
        if std::mem::take(&mut self.use_start_dir) {
            self.cwd = neontv_config::xdg::expand(&cfg.files.start_dir);
        }
        self.cfg = cfg;
        if let Some(ui) = self.ui.upgrade() {
            neontv_ui::apply_palette!(ui, ui::Palette, UiTheme::from_config(&self.cfg));
        }
        if relist || first {
            self.reload();
        }
    }

    fn persist(&mut self, path: &str, value: Value) {
        // Apply locally right away; the saved value comes back as config.changed.
        if let Ok(mut v) = serde_json::to_value(&self.cfg)
            && let Some(slot) = path.split('.').try_fold(&mut v, |v, seg| v.get_mut(seg))
        {
            *slot = value.clone();
            if let Ok(cfg) = serde_json::from_value::<Config>(v) {
                self.apply_config(cfg);
            }
        }
        let _ = self.calls.call(
            "config.set",
            json!({"path": path, "value": value, "persist": true}),
            Pending::Ignore(path.into()),
        );
        self.refresh();
    }

    fn set_sort(&mut self, key: &str) {
        let current = format!("{:?}", self.cfg.files.sort_by).to_lowercase();
        if current == key {
            self.persist("files.sort_descending", json!(!self.cfg.files.sort_descending));
        } else {
            self.persist("files.sort_by", json!(key));
            self.persist("files.sort_descending", json!(false));
        }
    }

    /// Read the current folder (or the trash) again.
    fn reload(&mut self) {
        if self.in_trash {
            self.trashed = fsops::trash_list(&self.trash_dir);
            let names: HashSet<&str> = self.trashed.iter().map(|t| t.name.as_str()).collect();
            self.selected.retain(|n| names.contains(n.as_str()));
        } else {
            match fsops::list(&self.cwd, self.cfg.files.show_hidden) {
                Ok(mut l) => {
                    let f = &self.cfg.files;
                    fsops::sort(&mut l, sort_of(f.sort_by), f.sort_descending, f.directories_first);
                    self.entries = l;
                    let names: HashSet<&str> = self.entries.iter().map(|e| e.name.as_str()).collect();
                    self.selected.retain(|n| names.contains(n.as_str()));
                }
                Err(e) => {
                    self.status = format!("{}: {e}", self.cwd.display());
                    self.entries.clear();
                }
            }
            self.dir_stamp = std::fs::metadata(&self.cwd).and_then(|m| m.modified()).ok();
        }
        self.refresh();
    }

    fn tick(&mut self) {
        if !self.in_trash && self.job.is_none() {
            let stamp = std::fs::metadata(&self.cwd).and_then(|m| m.modified()).ok();
            if stamp != self.dir_stamp {
                self.reload();
            }
        }
        if self.last_drive_scan.is_none_or(|t| t.elapsed() >= Duration::from_secs(3)) {
            self.scan_drives();
            self.refresh();
        }
    }

    fn scan_drives(&mut self) {
        self.last_drive_scan = Some(Instant::now());
        self.drives = drives::scan();
        if self.cfg.files.mount_removable {
            let new: Vec<String> = self
                .drives
                .iter()
                .filter(|d| d.mount.is_none())
                .filter_map(|d| d.device.clone())
                .filter(|dev| !self.mount_tried.contains(dev))
                .collect();
            for dev in new {
                self.mount_tried.insert(dev.clone());
                self.mount(&dev);
            }
        }
    }

    fn mount(&mut self, device: &str) {
        match drives::udisks("mount", device) {
            Ok(msg) => self.status = msg,
            Err(e) => self.status = format!("cannot mount {device}: {e}"),
        }
        self.drives = drives::scan();
    }

    fn navigate(&mut self, path: PathBuf, trash: bool) {
        self.history.push((self.cwd.clone(), self.in_trash));
        self.cwd = path;
        self.in_trash = trash;
        self.selected.clear();
        self.anchor = None;
        self.filter.clear();
        if let Some(ui) = self.ui.upgrade() {
            ui.set_filter("".into());
        }
        self.reload();
    }

    pub fn go_place(&mut self, path: &str) {
        if path == TRASH {
            self.navigate(self.cwd.clone(), true);
        } else {
            self.navigate(neontv_config::xdg::expand(path), false);
        }
    }

    fn place_action(&mut self, path: &str) {
        let Some(d) = self
            .drives
            .iter()
            .find(|d| {
                d.mount.as_ref().map(|m| m.display().to_string()).as_deref() == Some(path)
                    || d.device.as_deref() == Some(path)
            })
            .cloned()
        else {
            return;
        };
        match (&d.mount, &d.device) {
            (Some(m), Some(dev)) => {
                if self.cwd.starts_with(m) {
                    self.navigate(neontv_config::xdg::home(), false);
                }
                match drives::udisks("unmount", dev) {
                    Ok(_) => self.status = format!("{} can be removed", d.label),
                    Err(e) => self.status = format!("cannot unmount {}: {e}", d.label),
                }
                self.drives = drives::scan();
            }
            (None, Some(dev)) => self.mount(dev),
            _ => {}
        }
        self.refresh();
    }

    /// Visible names in order (after the filter).
    fn visible(&self) -> Vec<String> {
        let f = self.filter.to_lowercase();
        let keep = |n: &str| f.is_empty() || n.to_lowercase().contains(&f);
        if self.in_trash {
            self.trashed.iter().map(|t| t.name.clone()).filter(|n| keep(n)).collect()
        } else {
            self.entries.iter().map(|e| e.name.clone()).filter(|n| keep(n)).collect()
        }
    }

    fn select(&mut self, name: &str, ctrl: bool, shift: bool) {
        if shift && let Some(a) = self.anchor.clone() {
            let v = self.visible();
            if let (Some(i), Some(j)) = (v.iter().position(|n| *n == a), v.iter().position(|n| n == name)) {
                let (lo, hi) = (i.min(j), i.max(j));
                if !ctrl {
                    self.selected.clear();
                }
                self.selected.extend(v[lo..=hi].iter().cloned());
            }
        } else if ctrl {
            if !self.selected.remove(name) {
                self.selected.insert(name.to_owned());
            }
            self.anchor = Some(name.to_owned());
        } else {
            self.selected.clear();
            self.selected.insert(name.to_owned());
            self.anchor = Some(name.to_owned());
        }
        self.refresh();
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        self.selected.iter().map(|n| self.cwd.join(n)).collect()
    }

    fn entry(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }

    fn activate(&mut self, name: &str) {
        if self.in_trash {
            return;
        }
        let Some(e) = self.entry(name).cloned() else { return };
        if e.is_dir {
            self.navigate(e.path, false);
        } else {
            self.launch(&e.path, false);
        }
    }

    fn launch(&mut self, path: &Path, is_dir: bool) {
        let argv = open_command(&self.cfg, path, is_dir);
        use std::os::unix::process::CommandExt;
        match std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn()
        {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                self.status = format!("opened {} with {}", path.display(), argv[0]);
            }
            Err(e) => self.status = format!("cannot run {}: {e}", argv[0]),
        }
    }

    fn set_filter(&mut self, text: String) {
        self.filter = text;
        self.refresh();
    }

    fn set_dialog(&mut self, d: Option<Dialog>) {
        self.dialog = d;
        self.refresh();
    }

    fn dialog_ok(&mut self, input: String) {
        let Some(d) = self.dialog.take() else { return };
        self.action(&d.kind, Some(input));
        self.refresh();
    }

    /// Run a job in the background, one at a time.
    fn run_job(
        &mut self,
        label: String,
        f: impl FnOnce(&mut dyn FnMut(&fsops::Progress)) -> Result<String, String> + Send + 'static,
    ) {
        if let Some(j) = &self.job {
            self.status = format!("busy: {}", j.label);
            return;
        }
        self.job = Some(Job { label: label.clone(), progress: -1.0 });
        self.status = format!("{label}…");
        std::thread::spawn(move || {
            let mut last = Instant::now();
            let mut report = |p: &fsops::Progress| {
                if last.elapsed() >= Duration::from_millis(60) {
                    last = Instant::now();
                    let frac = p.fraction();
                    let _ = slint::invoke_from_event_loop(move || {
                        go(|s| {
                            if let Some(j) = &mut s.job {
                                j.progress = frac;
                            }
                            s.refresh();
                        })
                    });
                }
            };
            let result = f(&mut report);
            let _ = slint::invoke_from_event_loop(move || {
                go(|s| {
                    s.job = None;
                    s.status = match result {
                        Ok(m) => m,
                        Err(e) => format!("{label} failed: {e}"),
                    };
                    s.reload();
                })
            });
        });
        self.refresh();
    }

    /// Perform an action. `input` answers a dialog (and skips it when given
    /// up front).
    pub fn action(&mut self, action: &str, input: Option<String>) {
        let n = self.selected.len();
        let one = (n == 1).then(|| self.selected.iter().next().cloned()).flatten();
        match action {
            "back" => {
                if let Some((p, t)) = self.history.pop() {
                    self.cwd = p;
                    self.in_trash = t;
                    self.selected.clear();
                    self.reload();
                }
            }
            "up" => {
                if self.in_trash {
                    self.in_trash = false;
                    self.reload();
                } else if let Some(parent) = self.cwd.parent().map(Path::to_path_buf) {
                    let from = self.cwd.file_name().map(|f| f.to_string_lossy().into_owned());
                    self.navigate(parent, false);
                    if let Some(f) = from {
                        self.selected.insert(f);
                    }
                }
            }
            "select_all" => self.selected = self.visible().into_iter().collect(),
            "open" => {
                let paths: Vec<Entry> = self.selected.iter().filter_map(|n| self.entry(n).cloned()).collect();
                match paths.iter().find(|e| e.is_dir) {
                    Some(d) if paths.len() == 1 => self.navigate(d.path.clone(), false),
                    _ => {
                        for e in paths.iter().filter(|e| !e.is_dir) {
                            self.launch(&e.path, false);
                        }
                    }
                }
            }
            "copy" | "cut" if n > 0 && !self.in_trash => {
                self.clipboard = Some((self.selected_paths(), action == "cut"));
                self.status = format!("{n} item(s) {}", if action == "cut" { "cut" } else { "copied" });
            }
            "paste" if !self.in_trash => {
                let Some((paths, cut)) = self.clipboard.clone() else { return };
                let dest = self.cwd.clone();
                if cut {
                    self.clipboard = None;
                }
                let count = paths.len();
                self.run_job(if cut { "Moving".into() } else { "Copying".into() }, move |report| {
                    let r = if cut {
                        fsops::move_into(&paths, &dest, report)
                    } else {
                        fsops::copy_into(&paths, &dest, report)
                    };
                    r.map(|_| format!("{} {count} item(s)", if cut { "moved" } else { "copied" }))
                        .map_err(|e| e.to_string())
                });
            }
            "rename" if !self.in_trash => {
                let Some(name) = one else { return };
                match input {
                    None => {
                        self.dialog =
                            Some(Dialog {
                                kind: "rename".into(), text: format!("Rename “{name}” to"), input: name
                            });
                    }
                    Some(to) => match fsops::rename(&self.cwd.join(&name), &to) {
                        Ok(p) => {
                            self.selected = [p.file_name().unwrap_or_default().to_string_lossy().into_owned()].into();
                            self.status = format!("renamed to {}", to.trim());
                            self.reload();
                        }
                        Err(e) => self.status = e,
                    },
                }
            }
            "mkdir" if !self.in_trash => match input {
                None => {
                    let suggestion = fsops::unique_name(&self.cwd, "New folder")
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    self.dialog =
                        Some(Dialog { kind: "mkdir".into(), text: "Name of the new folder".into(), input: suggestion });
                }
                Some(name) => match fsops::mkdir(&self.cwd, &name) {
                    Ok(p) => {
                        self.selected = [p.file_name().unwrap_or_default().to_string_lossy().into_owned()].into();
                        self.reload();
                    }
                    Err(e) => self.status = e,
                },
            },
            "delete" if n > 0 => {
                if input.is_none() && (self.cfg.files.confirm_delete || self.in_trash) {
                    let what = if n == 1 {
                        format!("“{}”", self.selected.iter().next().unwrap())
                    } else {
                        format!("{n} items")
                    };
                    let text = if self.in_trash || !self.cfg.files.use_trash {
                        format!("Delete {what} for good? This cannot be undone.")
                    } else {
                        format!("Move {what} to the trash?")
                    };
                    self.dialog = Some(Dialog { kind: "delete".into(), text, input: String::new() });
                    return self.refresh();
                }
                let names: Vec<String> = self.selected.iter().cloned().collect();
                self.selected.clear();
                if self.in_trash {
                    let trash = self.trash_dir.clone();
                    self.run_job("Deleting".into(), move |_| {
                        for n in &names {
                            fsops::remove(&trash.join("files").join(n)).map_err(|e| e.to_string())?;
                            let _ = std::fs::remove_file(trash.join("info").join(format!("{n}.trashinfo")));
                        }
                        Ok(format!("deleted {} item(s) for good", names.len()))
                    });
                } else {
                    let (dir, trash, use_trash) = (self.cwd.clone(), self.trash_dir.clone(), self.cfg.files.use_trash);
                    self.run_job(
                        if use_trash { "Moving to the trash".into() } else { "Deleting".into() },
                        move |report| {
                            for n in &names {
                                let p = dir.join(n);
                                if use_trash {
                                    fsops::trash(&p, &trash, report).map_err(|e| format!("{n}: {e}"))?;
                                } else {
                                    fsops::remove(&p).map_err(|e| format!("{n}: {e}"))?;
                                }
                            }
                            Ok(if use_trash {
                                format!("moved {} item(s) to the trash", names.len())
                            } else {
                                format!("deleted {} item(s)", names.len())
                            })
                        },
                    );
                }
            }
            "extract" if !self.in_trash => {
                let Some(name) = one.filter(|n| fsops::archive_kind(n).is_some()) else {
                    self.status = "select one archive to extract".into();
                    return self.refresh();
                };
                let archive = self.cwd.join(&name);
                let default = fsops::extract_target(&archive);
                let target = match input {
                    None if self.cfg.files.extract_to == ExtractTarget::Ask => {
                        let folder = default.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        self.dialog = Some(Dialog {
                            kind: "extract".into(),
                            text: format!("Extract “{name}” into the folder"),
                            input: folder,
                        });
                        return self.refresh();
                    }
                    None => default,
                    Some(folder) => match fsops::valid_name(&folder) {
                        Ok(f) => fsops::unique_name(&self.cwd, f),
                        Err(e) => {
                            self.status = e;
                            return self.refresh();
                        }
                    },
                };
                self.run_job(format!("Extracting {name}"), move |_| {
                    let skipped = fsops::extract(&archive, &target).map_err(|e| e.to_string())?;
                    let folder = target.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    Ok(if skipped.is_empty() {
                        format!("extracted into {folder}")
                    } else {
                        format!(
                            "extracted into {folder}; skipped {} unsafe entr(ies): {}",
                            skipped.len(),
                            skipped.join(", ")
                        )
                    })
                });
            }
            "restore" if self.in_trash && n > 0 => {
                let names: Vec<String> = self.selected.iter().cloned().collect();
                let mut restored = 0;
                for name in &names {
                    match fsops::restore(&self.trash_dir, name) {
                        Ok(_) => restored += 1,
                        Err(e) => self.status = format!("{name}: {e}"),
                    }
                }
                if restored > 0 {
                    self.status = format!("restored {restored} item(s)");
                }
                self.reload();
            }
            "empty_trash" => {
                if input.is_none() {
                    self.dialog = Some(Dialog {
                        kind: "empty_trash".into(),
                        text: "Empty the trash? Everything in it is deleted for good.".into(),
                        input: String::new(),
                    });
                    return self.refresh();
                }
                let trash = self.trash_dir.clone();
                self.run_job("Emptying the trash".into(), move |_| {
                    fsops::empty_trash(&trash).map(|n| format!("deleted {n} item(s)")).map_err(|e| e.to_string())
                });
            }
            "toggle_hidden" => self.persist("files.show_hidden", json!(!self.cfg.files.show_hidden)),
            other => tracing::debug!("action {other} not available here"),
        }
        self.refresh();
    }

    fn key(&mut self, text: &str, ctrl: bool, _shift: bool) {
        use slint::platform::Key;
        let is = |k: Key| text.starts_with(char::from(k));
        if self.dialog.is_some() {
            if is(Key::Escape) {
                self.set_dialog(None);
            }
            return;
        }
        let lower = text.to_lowercase();
        let action = match () {
            _ if ctrl && lower == "a" => "select_all",
            _ if ctrl && lower == "c" => "copy",
            _ if ctrl && lower == "x" => "cut",
            _ if ctrl && lower == "v" => "paste",
            _ if ctrl && lower == "h" => "toggle_hidden",
            _ if is(Key::Delete) => "delete",
            _ if is(Key::F2) => "rename",
            _ if is(Key::Return) => "open",
            _ if is(Key::Backspace) => "up",
            _ if is(Key::Escape) => {
                self.selected.clear();
                return self.refresh();
            }
            _ => return,
        };
        self.action(action, None);
    }

    fn places(&mut self) -> Vec<ui::Place> {
        let mut out = Vec::new();
        let home = neontv_config::xdg::home();
        let mut seen = HashSet::new();
        for b in &self.cfg.files.bookmarks {
            let p = neontv_config::xdg::expand(b);
            if !seen.insert(p.clone()) || !p.is_dir() {
                continue;
            }
            let label = if p == home {
                "Home".to_owned()
            } else {
                p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
            };
            let icon =
                if p == home { self.icons.get(&["user-home", "folder"], 48) } else { self.icons.get(&["folder"], 48) };
            out.push(ui::Place {
                active: !self.in_trash && self.cwd == p,
                label: label.into(),
                path: p.display().to_string().into(),
                detail: "".into(),
                icon,
                action: "".into(),
            });
        }
        let drive_icon = self.icons.get(&["drive-removable-media", "drive-harddisk", "folder"], 48);
        for d in self.drives.clone() {
            let (path, action) = match (&d.mount, &d.device) {
                (Some(m), dev) => {
                    (m.display().to_string(), if dev.is_some() && m.starts_with("/run/media") { "Unmount" } else { "" })
                }
                (None, Some(dev)) => (dev.clone(), "Mount"),
                _ => continue,
            };
            out.push(ui::Place {
                active: !self.in_trash && d.mount.as_ref().is_some_and(|m| self.cwd.starts_with(m)),
                label: d.label.as_str().into(),
                path: path.into(),
                detail: d.size.as_str().into(),
                icon: drive_icon.clone(),
                action: action.into(),
            });
        }
        out.push(ui::Place {
            active: self.in_trash,
            label: "Trash".into(),
            path: TRASH.into(),
            detail: "".into(),
            icon: self.icons.get(&["user-trash", "folder"], 48),
            action: "".into(),
        });
        out
    }

    fn refresh(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let visible: HashSet<String> = self.visible().into_iter().collect();
        let cut: HashSet<PathBuf> = match &self.clipboard {
            Some((paths, true)) => paths.iter().cloned().collect(),
            _ => HashSet::new(),
        };
        let grid = self.cfg.files.view == FileView::Grid;
        let files: Vec<ui::FileItem> = if self.in_trash {
            self.trashed
                .clone()
                .iter()
                .filter(|t| visible.contains(&t.name))
                .map(|t| {
                    let kind = fsops::kind_of(&t.name, self.trash_dir.join("files").join(&t.name).is_dir(), false);
                    ui::FileItem {
                        name: t.name.as_str().into(),
                        detail: t.original.parent().map(|p| p.display().to_string()).unwrap_or_default().into(),
                        kind: kind.label().into(),
                        modified: t.deleted.replace('T', " ").into(),
                        icon: self.icons.get(&[kind.icon(), "unknown"], 96),
                        is_dir: kind == fsops::FileKind::Folder,
                        selected: self.selected.contains(&t.name),
                        cut: false,
                    }
                })
                .collect()
        } else {
            self.entries
                .clone()
                .iter()
                .filter(|e| visible.contains(&e.name))
                .map(|e| ui::FileItem {
                    name: e.name.as_str().into(),
                    detail: if e.is_dir { "folder".into() } else { fsops::human_size(e.size).into() },
                    kind: e.kind.label().into(),
                    modified: date(e.modified).into(),
                    icon: self.icons.get(&[e.kind.icon(), "unknown"], 96),
                    is_dir: e.is_dir,
                    selected: self.selected.contains(&e.name),
                    cut: cut.contains(&e.path),
                })
                .collect()
        };
        let places = self.places();
        ui.set_places(model(places));
        ui.set_files(model(files));
        let home = neontv_config::xdg::home();
        let loc = if self.in_trash {
            "Trash".to_owned()
        } else {
            match self.cwd.strip_prefix(&home) {
                Ok(rest) if rest.as_os_str().is_empty() => "Home".into(),
                Ok(rest) => format!("Home / {}", rest.display().to_string().replace('/', " / ")),
                Err(_) => self.cwd.display().to_string(),
            }
        };
        ui.set_location(loc.into());
        ui.set_in_trash(self.in_trash);
        ui.set_grid_view(grid);
        ui.set_show_hidden(self.cfg.files.show_hidden);
        ui.set_sort_by(format!("{:?}", self.cfg.files.sort_by).to_lowercase().into());
        ui.set_descending(self.cfg.files.sort_descending);
        ui.set_selected_count(self.selected.len() as i32);
        ui.set_selection_single(self.selected.len() == 1);
        ui.set_selection_archive(
            self.selected.len() == 1 && self.selected.iter().all(|n| fsops::archive_kind(n).is_some()),
        );
        ui.set_can_paste(self.clipboard.is_some());
        ui.set_connected(self.connected);
        let status = self.status.clone();
        let status = if status.is_empty() && !self.selected.is_empty() {
            format!("{} selected", self.selected.len())
        } else {
            status
        };
        ui.set_status(status.into());
        ui.set_progress(self.job.as_ref().map_or(-2.0, |j| j.progress));
        match &self.dialog {
            Some(d) => {
                ui.set_dialog(d.kind.as_str().into());
                ui.set_dialog_text(d.text.as_str().into());
                ui.set_dialog_input(d.input.as_str().into());
            }
            None => ui.set_dialog("".into()),
        }
    }

    fn state_json(&self) -> Value {
        json!({
            "connected": self.connected,
            "cwd": self.cwd,
            "in_trash": self.in_trash,
            "entries": if self.in_trash {
                self.trashed.iter().map(|t| json!({"name": t.name, "original": t.original})).collect::<Vec<_>>()
            } else {
                self.entries.iter().map(|e| json!({"name": e.name, "kind": e.kind.label(), "is_dir": e.is_dir, "size": e.size})).collect()
            },
            "visible": self.visible(),
            "selected": self.selected,
            "clipboard": self.clipboard.as_ref().map(|(p, cut)| json!({"paths": p, "cut": cut})),
            "busy": self.job.as_ref().map(|j| j.label.clone()),
            "dialog": self.dialog.as_ref().map(|d| d.kind.clone()),
            "status": self.status,
            "drives": self.drives.iter().map(|d| json!({"label": d.label, "device": d.device, "mount": d.mount})).collect::<Vec<_>>(),
        })
    }

    /// The `files` namespace.
    fn provide(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            path: Option<String>,
            names: Option<Vec<String>>,
            action: Option<String>,
            input: Option<String>,
        }
        let p: P = neontv_ui::params(params)?;
        match method {
            "files.state" => {}
            "files.go" => {
                let path = p.path.ok_or_else(|| RpcError::invalid_params("`path` is required"))?;
                if path != TRASH && !neontv_config::xdg::expand(&path).is_dir() {
                    return Err(RpcError::new(code::NOT_FOUND, format!("{path} is not a folder")));
                }
                self.go_place(&path);
            }
            "files.select" => {
                let names = p.names.unwrap_or_default();
                let visible: HashSet<String> = self.visible().into_iter().collect();
                if let Some(missing) = names.iter().find(|n| !visible.contains(*n)) {
                    return Err(RpcError::new(code::NOT_FOUND, format!("{missing} is not here")));
                }
                self.selected = names.into_iter().collect();
                self.refresh();
            }
            "files.run" => {
                let action = p.action.ok_or_else(|| RpcError::invalid_params("`action` is required"))?;
                const KNOWN: &[&str] = &[
                    "back",
                    "up",
                    "select_all",
                    "open",
                    "copy",
                    "cut",
                    "paste",
                    "rename",
                    "mkdir",
                    "delete",
                    "extract",
                    "restore",
                    "empty_trash",
                    "toggle_hidden",
                ];
                if !KNOWN.contains(&action.as_str()) {
                    return Err(RpcError::invalid_params(format!("unknown action {action:?}")));
                }
                // From scripts, confirmations are implied.
                let input = p.input.or_else(|| matches!(action.as_str(), "delete" | "empty_trash").then(String::new));
                self.action(&action, input);
            }
            _ => return Err(RpcError::method_not_found(method)),
        }
        Ok(self.state_json())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_and_open_commands() {
        assert!(wildcard("video/*", "video/mp4"));
        assert!(wildcard("*", "x"));
        assert!(wildcard("a*b*c", "aXbYc"));
        assert!(!wildcard("video/*", "audio/mp3"));
        let mut cfg = Config::default();
        assert_eq!(open_command(&cfg, Path::new("/m/a.mp4"), false), ["xdg-open", "/m/a.mp4"]);
        cfg.files.open_with.insert("video/*".into(), vec!["mpv".into(), "--fs".into(), "%f".into()]);
        cfg.files.open_with.insert("audio/*".into(), vec!["player".into()]);
        assert_eq!(open_command(&cfg, Path::new("/m/a.mp4"), false), ["mpv", "--fs", "/m/a.mp4"]);
        assert_eq!(open_command(&cfg, Path::new("/m/b.flac"), false), ["player", "/m/b.flac"]);
    }
}
