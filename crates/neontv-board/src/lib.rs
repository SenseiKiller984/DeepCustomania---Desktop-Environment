//! `neontv-board`: NeonBoard, the message board channel.
//!
//! A month calendar (days with memos, notices or activity are marked) and,
//! for the chosen day, its memos (write one, pick its paper colour, remove
//! it), the notices the system and applications posted, and how long each
//! channel was used. neontvd keeps the board (`board.*`); this app shows
//! it, and marks a day's notices read once they have been on screen. The
//! `boardview` namespace drives it from scripts and tests.

mod ui {
    slint::slint! {
        #[edition = "1.19"]
        export { BoardWindow, DayCell, Note, Usage, Palette } from "../ui/board.slint";
    }
}

use neontv_assets::clock;
use neontv_config::Config;
use neontv_ipc::BridgeEvent;
use neontv_ipc::proto::{RpcError, code};
use neontv_ui::{App, Calls, UiTheme, color, with_app};
use serde::Deserialize;
use serde_json::{Value, json};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, UNIX_EPOCH};
use ui::BoardWindow;

/// Wayland app id the NeonBoard channel matches.
pub const APP_ID: &str = "org.neontv.Board";

/// Memo paper colours.
pub const PAPERS: &[&str] = &["#ffd43b", "#ff8fab", "#8ce99a", "#74c0fc", "#d0bfff", "#f8f9fa"];

/// How long a day's notices are on screen before they count as read.
const READ_AFTER: Duration = Duration::from_millis(1500);

#[derive(clap::Parser, Debug, Default)]
#[command(name = "neontv-board", version, about = "NeonTV NeonBoard")]
pub struct Args {
    /// neontvd socket (default: $NEONTV_SOCKET or the runtime directory).
    #[arg(long, value_name = "PATH")]
    pub socket: Option<PathBuf>,
    /// Open this day first (YYYY-MM-DD).
    #[arg(long, value_name = "DAY")]
    pub day: Option<String>,
}

#[derive(Debug)]
enum Pending {
    Config,
    Month,
    Day(String),
    Profiles,
    Done(&'static str),
    Ignore(String),
}

/// "1 h 05 min", "12 min", "45 s".
pub fn duration(seconds: u64) -> String {
    match seconds {
        s if s >= 3600 => format!("{} h {:02} min", s / 3600, s / 60 % 60),
        s if s >= 60 => format!("{} min", s / 60),
        s => format!("{s} s"),
    }
}

/// The calendar's 42 cells (six weeks starting on Sunday) for a month.
pub fn cells(year: i32, month: u32, selected: &str, today: &str, days: &[Value]) -> Vec<(String, u32, bool)> {
    let first = clock::day_number(year, month, 1);
    let start = first - i64::from(clock::weekday(year, month, 1));
    let _ = (selected, today, days);
    (0..42)
        .map(|i| {
            let (y, m, d) = clock::from_day_number(start + i);
            (clock::day_key(y, m, d), d, y == year && m == month)
        })
        .collect()
}

pub struct Board {
    ui: slint::Weak<BoardWindow>,
    calls: Calls<Pending>,
    connected: bool,
    cfg: Config,
    /// The month shown and the chosen day.
    month: (i32, u32),
    day: String,
    month_data: Value,
    day_data: Value,
    /// Notices that were unread when this day came up (shown as new).
    fresh: HashSet<u64>,
    read_timer: slint::Timer,
    profiles: Value,
    status: String,
}

impl std::fmt::Debug for Board {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Board").field("day", &self.day).finish_non_exhaustive()
    }
}

pub fn main_with_args(args: Args) -> anyhow::Result<()> {
    neontv_ui::init_logging();
    let ui = BoardWindow::new()?;
    if let Err(e) = slint::set_xdg_app_id(APP_ID) {
        tracing::warn!("cannot set the app id: {e}");
    }
    let today = clock::today();
    let day = args.day.filter(|d| clock::parse_day(d).is_some()).unwrap_or(today);
    let (y, m, _) = clock::parse_day(&day).unwrap_or((1970, 1, 1));
    let bridge = neontv_ui::connect::<Board>(args.socket.clone());
    neontv_ui::install(Board {
        ui: ui.as_weak(),
        calls: Calls::new(bridge),
        connected: false,
        cfg: Config::default(),
        month: (y, m),
        day,
        month_data: Value::Null,
        day_data: Value::Null,
        fresh: HashSet::new(),
        read_timer: slint::Timer::default(),
        profiles: Value::Null,
        status: "Connecting to neontvd…".into(),
    });
    wire(&ui);
    with_app::<Board, _>(Board::refresh);
    ui.run()?;
    if let Some(b) = neontv_ui::take_app::<Board>() {
        b.calls.bridge().shutdown();
    }
    Ok(())
}

fn go(f: impl FnOnce(&mut Board)) {
    let _ = with_app::<Board, _>(f);
}

fn wire(ui: &BoardWindow) {
    ui.on_flip(|d| go(|b| b.flip(d)));
    ui.on_today(|| go(|b| b.select(&clock::today())));
    ui.on_pick(|d| go(|b| b.select(&d)));
    ui.on_post(|text, paper| go(|b| b.post(&text, PAPERS.get(paper as usize).copied().unwrap_or(PAPERS[0]))));
    ui.on_remove(|id| go(|b| b.remove(id as u64)));
    ui.on_read_all(|| {
        go(|b| {
            let _ = b.calls.call("board.read", json!({"all": true}), Pending::Done("read"));
        })
    });
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(v)))
}

fn time_of(ms: u64) -> String {
    let t = clock::local(UNIX_EPOCH + Duration::from_millis(ms));
    format!("{:02}:{:02}", t.hour, t.minute)
}

impl App for Board {
    fn on_bridge(&mut self, ev: BridgeEvent) {
        match ev {
            BridgeEvent::Connected => {
                self.connected = true;
                self.status = "Connected".into();
                self.calls.introduce(
                    "neontv-board",
                    Some("boardview"),
                    &["board.changed", "config.changed", "theme.changed", "profile.changed"],
                    Pending::Ignore,
                );
                let _ = self.calls.call("config.get", json!({}), Pending::Config);
                let _ = self.calls.call("profile.list", Value::Null, Pending::Profiles);
                self.load();
            }
            BridgeEvent::Disconnected(_) => {
                self.connected = false;
                self.calls.clear();
            }
            BridgeEvent::Response(r) => {
                if let Some(tag) = self.calls.take(r.id.as_ref()) {
                    self.on_response(tag, r.into_result());
                }
            }
            BridgeEvent::Event(ev) => match ev.topic.as_str() {
                "board.changed" => self.load(),
                "config.changed" | "theme.changed" => {
                    let _ = self.calls.call("config.get", json!({}), Pending::Config);
                }
                "profile.changed" => {
                    let _ = self.calls.call("profile.list", Value::Null, Pending::Profiles);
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

impl Board {
    fn on_response(&mut self, tag: Pending, result: Result<Value, RpcError>) {
        let v = match result {
            Ok(v) => v,
            Err(e) => {
                match tag {
                    Pending::Ignore(what) => tracing::warn!("{what}: {}", e.message),
                    Pending::Profiles => {}
                    _ => self.status = e.message,
                }
                return;
            }
        };
        match tag {
            Pending::Config => {
                if let Ok(cfg) = serde_json::from_value::<Config>(v) {
                    self.cfg = cfg;
                    if let Some(ui) = self.ui.upgrade() {
                        neontv_ui::apply_palette!(ui, ui::Palette, UiTheme::from_config(&self.cfg));
                    }
                }
            }
            Pending::Month => self.month_data = v,
            Pending::Day(day) if day == self.day => {
                // Notices unread now are new to the viewer; mark them read
                // after they have been seen for a moment.
                let unread: Vec<u64> = v["entries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|e| e["read"] == false)
                    .filter_map(|e| e["id"].as_u64())
                    .collect();
                if !unread.is_empty() {
                    self.fresh.extend(&unread);
                    self.read_timer.start(slint::TimerMode::SingleShot, READ_AFTER, move || {
                        go(|b| {
                            let _ = b.calls.call("board.read", json!({"ids": unread}), Pending::Done("read"));
                        })
                    });
                }
                self.day_data = v;
            }
            Pending::Day(_) => {}
            Pending::Profiles => self.profiles = v,
            Pending::Done(what) => {
                self.status = match what {
                    "post" => "Memo posted".into(),
                    "remove" => "Removed".into(),
                    _ => self.status.clone(),
                };
            }
            Pending::Ignore(_) => {}
        }
    }

    /// Fetch the month and the day shown.
    fn load(&mut self) {
        if !self.connected {
            return;
        }
        let (y, m) = self.month;
        let _ = self.calls.call("board.month", json!({"month": format!("{y:04}-{m:02}")}), Pending::Month);
        let _ = self.calls.call("board.day", json!({"day": self.day}), Pending::Day(self.day.clone()));
    }

    fn flip(&mut self, delta: i32) {
        let (y, m) = self.month;
        let n = y * 12 + (m as i32 - 1) + delta;
        self.month = (n.div_euclid(12), (n.rem_euclid(12) + 1) as u32);
        self.load();
        self.refresh();
    }

    fn select(&mut self, day: &str) {
        let Some((y, m, d)) = clock::parse_day(day) else { return };
        self.day = clock::day_key(y, m, d);
        self.month = (y, m);
        self.fresh.clear();
        self.day_data = Value::Null;
        self.load();
        self.refresh();
    }

    /// The active profile (its id and name), if any.
    fn author(&self) -> Option<(String, String)> {
        let active = self.profiles["active"].as_str()?;
        let p = self.profiles["profiles"].as_array()?.iter().find(|p| p["id"] == active)?;
        Some((active.to_owned(), p["name"].as_str().unwrap_or_default().to_owned()))
    }

    fn avatar_of(&self, id: &str, size: u32) -> Option<slint::Image> {
        let p = self.profiles["profiles"].as_array()?.iter().find(|p| p["id"] == id)?;
        let spec: neontv_assets::avatar::Avatar = serde_json::from_value(p["avatar"].clone()).ok()?;
        let svg = neontv_assets::avatar::svg(&spec, size);
        slint::Image::load_from_svg_data(svg.as_bytes()).ok()
    }

    fn post(&mut self, text: &str, paper: &str) {
        if text.trim().is_empty() {
            return;
        }
        let author = self.author().map(|(id, _)| id).unwrap_or_default();
        let _ = self.calls.call(
            "board.post",
            json!({"text": text, "color": paper, "day": self.day, "author": author}),
            Pending::Done("post"),
        );
        if let Some(ui) = self.ui.upgrade() {
            ui.set_draft("".into());
        }
    }

    fn remove(&mut self, id: u64) {
        let _ = self.calls.call("board.delete", json!({"id": id}), Pending::Done("remove"));
    }

    fn entries(&self, kind: &str) -> Vec<&Value> {
        self.day_data["entries"].as_array().into_iter().flatten().filter(|e| e["kind"] == kind).collect()
    }

    fn notes(&self, kind: &str) -> Vec<ui::Note> {
        self.entries(kind)
            .into_iter()
            .map(|e| {
                let id = e["id"].as_u64().unwrap_or(0);
                let paper = e["color"]
                    .as_str()
                    .and_then(|c| c.parse::<neontv_config::types::Color>().ok())
                    .map(color)
                    .unwrap_or_else(|| color(PAPERS[0].parse().expect("paper colour")));
                let author_id = e["author"].as_str().unwrap_or_default();
                let author = self.profiles["profiles"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|p| p["id"] == author_id)
                    .and_then(|p| p["name"].as_str())
                    .unwrap_or_default();
                let avatar = (!author_id.is_empty()).then(|| self.avatar_of(author_id, 44)).flatten();
                ui::Note {
                    id: id as i32,
                    title: e["title"].as_str().unwrap_or_default().into(),
                    text: e["text"].as_str().unwrap_or_default().into(),
                    time: time_of(e["time_ms"].as_u64().unwrap_or(0)).into(),
                    paper,
                    unread: e["read"] == false || self.fresh.contains(&id),
                    author: author.into(),
                    has_avatar: avatar.is_some(),
                    avatar: avatar.unwrap_or_default(),
                }
            })
            .collect()
    }

    fn day_cells(&self) -> Vec<ui::DayCell> {
        let (y, m) = self.month;
        let today = clock::today();
        let days = self.month_data["days"].as_array().cloned().unwrap_or_default();
        cells(y, m, &self.day, &today, &days)
            .into_iter()
            .map(|(key, d, in_month)| {
                let info = days.iter().find(|x| x["day"] == key.as_str());
                let n = |k: &str| info.and_then(|i| i[k].as_u64()).unwrap_or(0) as i32;
                ui::DayCell {
                    label: d.to_string().into(),
                    in_month,
                    today: key == today,
                    selected: key == self.day,
                    memos: n("memos"),
                    notices: n("notices"),
                    unread: n("unread"),
                    active: n("active_s") > 0,
                    day: key.into(),
                }
            })
            .collect()
    }

    fn usage(&self) -> Vec<ui::Usage> {
        let list = self.day_data["activity"].as_array().cloned().unwrap_or_default();
        let most = list.iter().filter_map(|u| u["seconds"].as_u64()).max().unwrap_or(1).max(1);
        list.iter()
            .map(|u| {
                let s = u["seconds"].as_u64().unwrap_or(0);
                ui::Usage {
                    label: u["label"].as_str().unwrap_or_default().into(),
                    time: duration(s).into(),
                    fraction: s as f32 / most as f32,
                }
            })
            .collect()
    }

    fn refresh(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_connected(self.connected);
        ui.set_status(self.status.as_str().into());
        let (y, m) = self.month;
        ui.set_month_title(format!("{} {y}", clock::month_name(m)).into());
        ui.set_cells(model(self.day_cells()));
        let title = clock::parse_day(&self.day).map(|(y, m, d)| clock::long_day(y, m, d)).unwrap_or_default();
        ui.set_day_title(title.into());
        ui.set_day_is_today(self.day == clock::today());
        ui.set_memos(model(self.notes("memo")));
        ui.set_notices(model(self.notes("notice")));
        ui.set_usage(model(self.usage()));
        let total = self.day_data["active_s"].as_u64().unwrap_or(0);
        ui.set_total(if total > 0 { format!("{} in all", duration(total)) } else { String::new() }.into());
        let unread: i32 =
            self.month_data["days"].as_array().into_iter().flatten().filter_map(|d| d["unread"].as_i64()).sum::<i64>()
                as i32;
        ui.set_unread(unread);
        let papers: Vec<slint::Color> = PAPERS.iter().filter_map(|c| c.parse().ok()).map(color).collect();
        ui.set_papers(model(papers));
        match self.author() {
            Some((id, name)) => {
                ui.set_author(name.into());
                let a = self.avatar_of(&id, 52);
                ui.set_has_author_avatar(a.is_some());
                ui.set_author_avatar(a.unwrap_or_default());
            }
            None => {
                ui.set_author("".into());
                ui.set_has_author_avatar(false);
            }
        }
    }

    fn state_json(&self) -> Value {
        let list = |kind: &str| {
            self.entries(kind)
                .iter()
                .map(|e| {
                    let id = e["id"].as_u64().unwrap_or(0);
                    json!({"id": id, "title": e["title"], "text": e["text"], "color": e["color"], "author": e["author"], "unread": e["read"] == false || self.fresh.contains(&id)})
                })
                .collect::<Vec<_>>()
        };
        json!({
            "connected": self.connected,
            "month": format!("{:04}-{:02}", self.month.0, self.month.1),
            "day": self.day,
            "loaded": self.day_data["day"] == self.day.as_str(),
            "memos": list("memo"),
            "notices": list("notice"),
            "usage": self.usage().iter().map(|u| json!({"label": u.label.as_str(), "time": u.time.as_str()})).collect::<Vec<_>>(),
            "marked_days": self.month_data["days"].as_array().map(|d| d.iter().map(|x| x["day"].clone()).collect::<Vec<_>>()),
            "author": self.author().map(|(id, _)| id),
            "status": self.status,
        })
    }

    /// The `boardview` namespace.
    fn provide(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct P {
            day: Option<String>,
            delta: i32,
            text: String,
            paper: usize,
            id: Option<u64>,
        }
        let p: P = neontv_ui::params(params)?;
        match method {
            "boardview.state" => {}
            "boardview.select" => {
                let day = p.day.unwrap_or_else(clock::today);
                if clock::parse_day(&day).is_none() {
                    return Err(RpcError::invalid_params(format!("{day:?} is not a day")));
                }
                self.select(&day);
            }
            "boardview.flip" => self.flip(if p.delta == 0 { 1 } else { p.delta }),
            "boardview.post" => {
                if p.text.trim().is_empty() {
                    return Err(RpcError::invalid_params("`text` is required"));
                }
                let paper = PAPERS.get(p.paper).copied().ok_or_else(|| RpcError::invalid_params("no such paper"))?;
                self.post(&p.text, paper);
            }
            "boardview.remove" => {
                let id = p.id.ok_or_else(|| RpcError::invalid_params("`id` is required"))?;
                self.remove(id);
            }
            _ => return Err(RpcError::new(code::METHOD_NOT_FOUND, format!("unknown method {method}"))),
        }
        Ok(self.state_json())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_calendar() {
        assert_eq!(duration(45), "45 s");
        assert_eq!(duration(12 * 60 + 5), "12 min");
        assert_eq!(duration(3600 + 5 * 60), "1 h 05 min");
        let c = cells(2026, 12, "", "", &[]);
        assert_eq!(c.len(), 42);
        // December 2026 starts on a Tuesday: two days of November first.
        assert_eq!(c[0], ("2026-11-29".into(), 29, false));
        assert_eq!(c[2], ("2026-12-01".into(), 1, true));
        assert_eq!(c[32], ("2026-12-31".into(), 31, true));
        assert!(!c[33].2);
    }
}
