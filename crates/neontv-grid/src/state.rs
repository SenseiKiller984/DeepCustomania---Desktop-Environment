//! The grid's interactive state: current page, hover/selection, focus-mode
//! zoom, and the per-frame draw list.

use crate::anim::{Animated, Timing};
use crate::channels::ChannelMap;
use crate::geom::{Point, Rect};
use crate::layout::Layout;
use crate::nav::{self, Dir, Target};
use neontv_config::schema::{Config, EmptySlot};
use serde::Serialize;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "view", content = "channel", rename_all = "snake_case")]
pub enum View {
    Grid,
    /// A channel shown full screen.
    Focus(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Left,
    Right,
}

/// What activating something asks the compositor to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Action {
    None,
    /// Open this channel (launch its `exec` first if it has no window).
    Open(String),
    /// Invoke the corner button's configured IPC call.
    Corner(Side),
    /// Leave focus mode.
    Back,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TileDraw {
    pub page: u32,
    pub slot: u32,
    pub rect: Rect,
    pub channel: Option<String>,
    /// Hover/selection emphasis, 0–1 (springs may overshoot).
    pub highlight: f64,
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ButtonDraw {
    pub target: Target,
    pub rect: Rect,
    pub highlight: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FocusDraw {
    pub channel: String,
    /// Where the channel is drawn: its tile while zooming, `focus_rect` when open.
    pub rect: Rect,
    /// 0 = at the tile, 1 = fully open.
    pub progress: f64,
}

/// Everything to draw for one frame, back to front.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Frame {
    pub tiles: Vec<TileDraw>,
    pub buttons: Vec<ButtonDraw>,
    /// Page dots and whether each is the current page.
    pub dots: Vec<(Rect, bool)>,
    /// Opacity of the grid layer (fades while a channel opens).
    pub grid_opacity: f64,
    pub focus: Option<FocusDraw>,
    pub back_button: Option<ButtonDraw>,
}

#[derive(Clone, Debug)]
struct Look {
    hover_scale: f64,
    hover_lift: f64,
    wobble: bool,
    empty_slot: EmptySlot,
    page_wrap: bool,
    zoom_from_tile: bool,
    t_hover: Timing,
    t_page: Timing,
    t_open: Timing,
    t_close: Timing,
}

impl Look {
    fn from(cfg: &Config) -> Self {
        let a = &cfg.animation;
        let tr = &a.transitions;
        let mut t_hover = Timing::resolve(&tr.tile_hover, a);
        if !cfg.grid.wobble {
            t_hover = Timing::resolve(&tr.tile_select, a);
        }
        Self {
            hover_scale: cfg.grid.hover_scale,
            hover_lift: cfg.grid.hover_lift,
            wobble: cfg.grid.wobble,
            empty_slot: cfg.grid.empty_slot,
            page_wrap: cfg.grid.page_wrap,
            zoom_from_tile: cfg.focus.zoom_from_tile,
            t_hover,
            t_page: Timing::resolve(&tr.page_flip, a),
            t_open: Timing::resolve(&tr.channel_open, a),
            t_close: Timing::resolve(&tr.channel_close, a),
        }
    }
}

#[derive(Clone, Debug)]
pub struct GridState {
    pub layout: Layout,
    pub channels: ChannelMap,
    page: u32,
    scroll: Animated,
    view: View,
    zoom: Animated,
    zoom_channel: Option<String>,
    hover: Option<Target>,
    selection: Option<Target>,
    emphasis: HashMap<Target, Animated>,
    look: Look,
}

impl GridState {
    pub fn new(cfg: &Config, width: f64, height: f64) -> Self {
        Self {
            layout: Layout::compute(width, height, cfg),
            channels: ChannelMap::new(cfg),
            page: 0,
            scroll: Animated::new(0.0),
            view: View::Grid,
            zoom: Animated::new(0.0),
            zoom_channel: None,
            hover: None,
            selection: None,
            emphasis: HashMap::new(),
            look: Look::from(cfg),
        }
    }

    /// Apply new configuration live.
    pub fn reconfigure(&mut self, cfg: &Config, now: f64) {
        self.layout = Layout::compute(self.layout.output.w, self.layout.output.h, cfg);
        self.channels.reconfigure(cfg);
        self.look = Look::from(cfg);
        if let View::Focus(id) = &self.view
            && self.channels.get(id).is_none()
        {
            self.close(now);
        }
        let max = self.pages() - 1;
        if self.page > max {
            self.set_page(max, now);
        }
        self.emphasis.retain(|t, _| match t {
            Target::Tile { slot, .. } => *slot < self.layout.slots(),
            _ => true,
        });
    }

    pub fn resize(&mut self, cfg: &Config, width: f64, height: f64) {
        self.layout = Layout::compute(width, height, cfg);
    }

    pub fn view(&self) -> &View {
        &self.view
    }

    pub fn page(&self) -> u32 {
        self.page
    }

    pub fn pages(&self) -> u32 {
        self.channels.pages()
    }

    pub fn selection(&self) -> Option<Target> {
        self.selection
    }

    pub fn hover(&self) -> Option<Target> {
        self.hover
    }

    /// The channel in focus mode, once the zoom has started.
    pub fn focused_channel(&self) -> Option<&str> {
        match &self.view {
            View::Focus(id) => Some(id),
            View::Grid => None,
        }
    }

    /// True while the zoom into or out of focus mode is still running.
    pub fn zooming(&self, now: f64) -> bool {
        !self.zoom.is_done(now)
    }

    pub fn set_page(&mut self, page: u32, now: f64) -> bool {
        let page = page.min(self.pages() - 1);
        if page == self.page {
            return false;
        }
        self.page = page;
        self.scroll.set(f64::from(page), now, self.look.t_page.clone());
        true
    }

    /// Flip by `delta` pages, wrapping if `grid.page_wrap`.
    pub fn flip(&mut self, delta: i32, now: f64) -> bool {
        let pages = i64::from(self.pages());
        let mut target = i64::from(self.page) + i64::from(delta);
        if self.look.page_wrap {
            target = target.rem_euclid(pages);
        } else {
            target = target.clamp(0, pages - 1);
        }
        self.set_page(target as u32, now)
    }

    /// Enter focus mode for a channel. Returns false if it does not exist.
    pub fn open(&mut self, channel: &str, now: f64) -> bool {
        let Some(ch) = self.channels.get(channel) else { return false };
        let page = ch.page;
        if page != self.page {
            self.page = page;
            self.scroll.snap(f64::from(page));
        }
        self.view = View::Focus(channel.to_owned());
        self.zoom_channel = Some(channel.to_owned());
        if self.look.zoom_from_tile {
            self.zoom.set(1.0, now, self.look.t_open.clone());
        } else {
            self.zoom.snap(1.0);
        }
        true
    }

    /// Back to the grid.
    pub fn close(&mut self, now: f64) {
        if self.view == View::Grid {
            return;
        }
        self.view = View::Grid;
        if self.look.zoom_from_tile && self.zoom_channel.as_ref().is_some_and(|c| self.channels.get(c).is_some()) {
            self.zoom.set(0.0, now, self.look.t_close.clone());
        } else {
            self.zoom.snap(0.0);
        }
    }

    fn emphasize(&mut self, target: Option<Target>, now: f64) {
        let timing = self.look.t_hover.clone();
        for (t, a) in self.emphasis.iter_mut() {
            if Some(*t) != target {
                a.set(0.0, now, timing.clone());
            }
        }
        if let Some(t) = target {
            self.emphasis.entry(t).or_insert_with(|| Animated::new(0.0)).set(1.0, now, timing);
        }
    }

    /// Pointer moved to `p` (output-local logical coordinates).
    pub fn pointer(&mut self, p: Point, now: f64) -> Option<Target> {
        let target = match self.view {
            View::Grid => nav::hit_grid(&self.layout, p, self.page, self.pages()),
            View::Focus(_) => nav::hit_focus(&self.layout, p),
        };
        if target != self.hover {
            self.hover = target;
            self.selection = None;
            self.emphasize(target, now);
        }
        target
    }

    pub fn target_at(&self, p: Point) -> Option<Target> {
        match self.view {
            View::Grid => nav::hit_grid(&self.layout, p, self.page, self.pages()),
            View::Focus(_) => nav::hit_focus(&self.layout, p),
        }
    }

    /// Move the selection (keyboard / gamepad).
    pub fn navigate(&mut self, dir: Dir, now: f64) -> Target {
        let from = self.selection.or(self.hover);
        let t = nav::step(&self.layout, from, dir, self.page, self.pages(), self.look.page_wrap);
        if let Target::Tile { page, .. } = t {
            self.set_page(page, now);
        }
        self.selection = Some(t);
        self.emphasize(Some(t), now);
        t
    }

    /// Activate a target: decide what should happen.
    pub fn activate(&mut self, target: Target, now: f64) -> Action {
        match target {
            Target::Tile { page, slot } => match self.channels.at(page, slot) {
                Some(ch) => Action::Open(ch.id.clone()),
                None => Action::None,
            },
            Target::CornerLeft => Action::Corner(Side::Left),
            Target::CornerRight => Action::Corner(Side::Right),
            Target::PagePrev => {
                self.flip(-1, now);
                Action::None
            }
            Target::PageNext => {
                self.flip(1, now);
                Action::None
            }
            Target::Back => Action::Back,
        }
    }

    pub fn activate_selection(&mut self, now: f64) -> Action {
        match self.selection.or(self.hover) {
            Some(t) => self.activate(t, now),
            None => Action::None,
        }
    }

    fn emphasis_of(&self, t: Target, now: f64) -> f64 {
        self.emphasis.get(&t).map_or(0.0, |a| a.value(now))
    }

    /// True while anything is moving (the compositor keeps redrawing).
    pub fn animating(&self, now: f64) -> bool {
        !self.scroll.is_done(now) || !self.zoom.is_done(now) || self.emphasis.values().any(|a| !a.is_done(now))
    }

    /// Build the draw list for time `now`.
    pub fn frame(&self, now: f64) -> Frame {
        let l = &self.layout;
        let scroll = self.scroll.value(now);
        let zoom = self.zoom.value(now);
        let zoom_done = self.zoom.is_done(now);
        let mut frame = Frame { grid_opacity: (1.0 - zoom).clamp(0.0, 1.0), ..Frame::default() };

        // Tiles of every page that is at least partly on screen.
        let first = scroll.floor().max(0.0) as u32;
        let last = (scroll.ceil() as u32).min(self.pages().saturating_sub(1).max(first));
        for page in first..=last {
            for slot in 0..l.slots() {
                let base = l.tile_rect(page, slot, scroll);
                if !base.intersects(&l.output) {
                    continue;
                }
                let channel = self.channels.at(page, slot).map(|c| c.id.clone());
                if channel.is_none() && self.look.empty_slot == EmptySlot::Hidden {
                    continue;
                }
                let target = Target::Tile { page, slot };
                let h = if channel.is_some() { self.emphasis_of(target, now) } else { 0.0 };
                let scale = 1.0 + (self.look.hover_scale - 1.0) * h;
                let rect = base.scale_center(scale).offset(0.0, -self.look.hover_lift * h);
                frame.tiles.push(TileDraw {
                    page,
                    slot,
                    rect,
                    channel,
                    highlight: h,
                    selected: self.selection == Some(target),
                });
            }
        }

        for (t, r) in [(Target::CornerLeft, l.corner_left), (Target::CornerRight, l.corner_right)] {
            if let Some(r) = r {
                let h = self.emphasis_of(t, now);
                frame.buttons.push(ButtonDraw { target: t, rect: r.scale_center(1.0 + 0.08 * h), highlight: h });
            }
        }
        let pages = self.pages();
        if pages > 1 {
            for (t, r) in [(Target::PagePrev, l.arrow_prev), (Target::PageNext, l.arrow_next)] {
                if let Some(r) = r {
                    frame.buttons.push(ButtonDraw { target: t, rect: r, highlight: self.emphasis_of(t, now) });
                }
            }
            frame.dots = l.dots(pages).into_iter().enumerate().map(|(i, r)| (r, i as u32 == self.page)).collect();
        }

        // Focus mode (and the zoom into and out of it).
        if let Some(id) = &self.zoom_channel {
            let showing = zoom > 0.0001 || !zoom_done || matches!(&self.view, View::Focus(c) if c == id);
            if showing && let Some(ch) = self.channels.get(id) {
                let from = l.tile_rect(ch.page, ch.slot, scroll);
                let rect = from.lerp(&l.focus_rect, zoom);
                frame.focus = Some(FocusDraw { channel: id.clone(), rect, progress: zoom });
            }
        }
        if matches!(self.view, View::Focus(_))
            && let Some(r) = l.back_button
        {
            let h = self.emphasis_of(Target::Back, now);
            frame.back_button =
                Some(ButtonDraw { target: Target::Back, rect: r.scale_center(1.0 + 0.08 * h), highlight: h });
        }
        let _ = self.look.wobble;
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::{WindowId, WindowInfo};

    fn state() -> GridState {
        GridState::new(&Config::default(), 1920.0, 1080.0)
    }

    #[test]
    fn frame_lists_the_visible_page() {
        let s = state();
        let f = s.frame(0.0);
        assert_eq!(f.tiles.len(), 12);
        assert_eq!(f.tiles[0].channel.as_deref(), Some("store"));
        assert!(f.tiles[6].channel.is_none());
        assert_eq!(f.buttons.len(), 2, "corner buttons; no arrows on a single page");
        assert!(f.dots.is_empty());
        assert!(f.focus.is_none());
        assert_eq!(f.grid_opacity, 1.0);
    }

    #[test]
    fn hover_grows_tiles() {
        let mut s = state();
        let centre = s.layout.slot_rect(0).center();
        assert_eq!(s.pointer(centre, 0.0), Some(Target::Tile { page: 0, slot: 0 }));
        assert!(s.animating(10.0));
        let f = s.frame(5000.0);
        let r = f.tiles[0].rect;
        assert!((r.w / s.layout.tile_w - 1.06).abs() < 1e-6, "{r:?}");
        assert!(!s.animating(5000.0));
        // Empty slots do not react.
        s.pointer(s.layout.slot_rect(8).center(), 6000.0);
        assert_eq!(s.frame(9000.0).tiles[8].highlight, 0.0);
    }

    #[test]
    fn open_and_close_zoom() {
        let mut s = state();
        assert_eq!(s.activate(Target::Tile { page: 0, slot: 3 }, 0.0), Action::Open("terminal".into()));
        assert!(s.open("terminal", 0.0));
        let mid = s.frame(150.0).focus.unwrap();
        assert!(mid.progress > 0.0 && mid.progress < 1.0);
        let tile = s.layout.slot_rect(3);
        assert!(mid.rect.w > tile.w && mid.rect.w < 1920.0);
        let done = s.frame(10_000.0);
        assert_eq!(done.focus.as_ref().unwrap().rect, s.layout.focus_rect);
        assert_eq!(done.grid_opacity, 0.0);
        assert!(done.back_button.is_some());
        assert_eq!(s.focused_channel(), Some("terminal"));
        s.close(10_000.0);
        assert!(s.frame(10_100.0).focus.is_some(), "still zooming back");
        assert!(s.frame(20_000.0).focus.is_none());
        assert_eq!(s.view(), &View::Grid);
        assert!(!s.open("nope", 0.0));
    }

    #[test]
    fn paging() {
        let mut cfg = Config::default();
        cfg.channels.max_pages = 3;
        let mut s = GridState::new(&cfg, 1920.0, 1080.0);
        for i in 0..10 {
            s.channels.assign(WindowId(i), &WindowInfo { app_id: format!("app{i}"), ..Default::default() }, None);
        }
        assert_eq!(s.pages(), 2);
        assert!(s.flip(1, 0.0));
        assert_eq!(s.page(), 1);
        let mid = s.frame(190.0);
        assert!(
            mid.tiles.iter().any(|t| t.page == 0) && mid.tiles.iter().any(|t| t.page == 1),
            "both pages visible mid-flip"
        );
        let done = s.frame(10_000.0);
        assert!(done.tiles.iter().all(|t| t.page == 1));
        assert_eq!(done.dots.iter().filter(|(_, active)| *active).count(), 1);
        assert!(s.flip(1, 10_000.0), "wraps");
        assert_eq!(s.page(), 0);
        // Keyboard navigation crosses pages. The first press selects slot 0.
        assert_eq!(s.navigate(Dir::Right, 20_000.0), Target::Tile { page: 0, slot: 0 });
        for _ in 0..4 {
            s.navigate(Dir::Right, 20_000.0);
        }
        assert_eq!(s.selection(), Some(Target::Tile { page: 1, slot: 0 }));
        assert_eq!(s.page(), 1);
        assert_eq!(s.activate_selection(20_000.0), Action::Open(s.channels.at(1, 0).unwrap().id.clone()));
    }

    #[test]
    fn instant_when_animations_off() {
        let mut cfg = Config::default();
        cfg.animation.enabled = false;
        let mut s = GridState::new(&cfg, 1920.0, 1080.0);
        s.open("store", 0.0);
        assert_eq!(s.frame(0.0).focus.unwrap().progress, 1.0);
        assert!(!s.animating(0.0));
    }

    #[test]
    fn reconfigure_clamps() {
        let mut s = state();
        let mut cfg = Config::default();
        cfg.grid.columns = 2;
        cfg.grid.rows = 2;
        s.reconfigure(&cfg, 0.0);
        assert_eq!(s.layout.slots(), 4);
        assert_eq!(s.frame(0.0).tiles.len(), 4);
    }
}
