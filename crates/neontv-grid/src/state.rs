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
    /// A channel's preview card (before it opens).
    Preview(String),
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
    /// Leave focus mode (or the preview card).
    Back,
    /// Show this channel's preview card.
    Preview(String),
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
    /// The tile being dragged (drawn under the pointer, above the rest).
    pub dragging: bool,
    /// Where a dragged tile would land.
    pub drop_target: bool,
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
    pub preview: Option<PreviewDraw>,
}

/// A channel's preview card.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PreviewDraw {
    pub channel: String,
    /// The card: its tile while zooming, `preview_rect` when shown.
    pub rect: Rect,
    /// 0 = at the tile, 1 = fully shown.
    pub progress: f64,
    /// Menu and Start, once the card is up.
    pub buttons: Vec<ButtonDraw>,
}

/// A tile being dragged to another slot.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Drag {
    pub channel: String,
    /// Where it came from.
    pub from: (u32, u32),
    /// Pointer position, and where on the tile it was picked up.
    pub at: Point,
    pub grab: Point,
    /// The slot it would land on.
    pub over: Option<(u32, u32)>,
    /// Since when the pointer rests at a page edge (ms), and which way.
    #[serde(skip)]
    edge: Option<(i32, f64)>,
}

/// What the zoom animates towards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ZoomTo {
    Focus,
    Preview,
}

#[derive(Clone, Debug)]
struct Look {
    hover_scale: f64,
    hover_lift: f64,
    wobble: bool,
    empty_slot: EmptySlot,
    page_wrap: bool,
    zoom_from_tile: bool,
    preview_card: bool,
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
            preview_card: cfg.focus.preview_card,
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
    zoom_to: ZoomTo,
    /// Focus mode was entered from a preview card (zoom starts there).
    from_preview: bool,
    drag: Option<Drag>,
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
            zoom_to: ZoomTo::Focus,
            from_preview: false,
            drag: None,
        }
    }

    /// Apply new configuration live.
    pub fn reconfigure(&mut self, cfg: &Config, now: f64) {
        self.layout = Layout::compute(self.layout.output.w, self.layout.output.h, cfg);
        self.channels.reconfigure(cfg);
        self.look = Look::from(cfg);
        if let View::Focus(id) | View::Preview(id) = &self.view
            && self.channels.get(id).is_none()
        {
            self.close(now);
        }
        if self.drag.as_ref().is_some_and(|d| self.channels.get(&d.channel).is_none()) {
            self.drag = None;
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
            View::Grid | View::Preview(_) => None,
        }
    }

    /// The channel whose preview card is up.
    pub fn previewed_channel(&self) -> Option<&str> {
        match &self.view {
            View::Preview(id) => Some(id),
            _ => None,
        }
    }

    /// Show a channel's preview card. Returns false if it does not exist.
    pub fn preview(&mut self, channel: &str, now: f64) -> bool {
        let Some(ch) = self.channels.get(channel) else { return false };
        let page = ch.page;
        if page != self.page {
            self.page = page;
            self.scroll.snap(f64::from(page));
        }
        self.view = View::Preview(channel.to_owned());
        self.zoom_channel = Some(channel.to_owned());
        self.zoom_to = ZoomTo::Preview;
        self.from_preview = false;
        if self.look.zoom_from_tile {
            self.zoom.snap(0.0);
            self.zoom.set(1.0, now, self.look.t_open.clone());
        } else {
            self.zoom.snap(1.0);
        }
        // Start is selected, as a remote's A would press it.
        self.selection = Some(Target::PreviewStart);
        self.emphasize(Some(Target::PreviewStart), now);
        true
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
        // From a preview card the zoom continues from the card.
        self.from_preview = matches!(&self.view, View::Preview(c) if c == channel);
        self.view = View::Focus(channel.to_owned());
        self.zoom_channel = Some(channel.to_owned());
        self.zoom_to = ZoomTo::Focus;
        if self.from_preview {
            self.zoom.snap(0.0);
        }
        if self.look.zoom_from_tile {
            self.zoom.set(1.0, now, self.look.t_open.clone());
        } else {
            self.zoom.snap(1.0);
        }
        self.selection = None;
        true
    }

    /// Back to the grid.
    pub fn close(&mut self, now: f64) {
        if self.view == View::Grid {
            return;
        }
        self.view = View::Grid;
        // Closing zooms back to the tile.
        self.from_preview = false;
        // The card's buttons are gone with it.
        let card = |t: &Option<Target>| matches!(t, Some(Target::PreviewStart | Target::PreviewMenu));
        if card(&self.selection) {
            self.selection = None;
        }
        if card(&self.hover) {
            self.hover = None;
        }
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
        if let Some(d) = &mut self.drag {
            d.at = p;
        }
        if self.drag.is_some() {
            self.drag_over(now);
        }
        let target = self.target_at(p);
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
            View::Preview(_) => nav::hit_preview(&self.layout, p),
        }
    }

    /// Move the selection (keyboard / gamepad).
    pub fn navigate(&mut self, dir: Dir, now: f64) -> Target {
        if self.drag.is_some() {
            return self.drag_step(dir, now);
        }
        if matches!(self.view, View::Preview(_)) {
            let from =
                self.selection.or(self.hover).filter(|t| matches!(t, Target::PreviewStart | Target::PreviewMenu));
            let t = nav::step(
                &self.layout,
                Some(from.unwrap_or(Target::PreviewStart)),
                dir,
                self.page,
                self.pages(),
                false,
            );
            self.selection = Some(t);
            self.emphasize(Some(t), now);
            return t;
        }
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
                Some(ch) if self.look.preview_card => Action::Preview(ch.id.clone()),
                Some(ch) => Action::Open(ch.id.clone()),
                None => Action::None,
            },
            Target::PreviewStart => match &self.view {
                View::Preview(id) => Action::Open(id.clone()),
                _ => Action::None,
            },
            Target::PreviewMenu => Action::Back,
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

    // ───────────────────────────── dragging tiles ─────────────────────────────

    pub fn drag(&self) -> Option<&Drag> {
        self.drag.as_ref()
    }

    /// Pick up the channel on a tile, with the pointer at `p`.
    pub fn drag_start(&mut self, page: u32, slot: u32, p: Point, now: f64) -> bool {
        if self.view != View::Grid {
            return false;
        }
        let Some(ch) = self.channels.at(page, slot) else { return false };
        let tile = self.layout.tile_rect(page, slot, self.scroll.value(now));
        self.drag = Some(Drag {
            channel: ch.id.clone(),
            from: (page, slot),
            at: p,
            grab: Point::new(p.x - tile.x, p.y - tile.y),
            over: Some((page, slot)),
            edge: None,
        });
        self.selection = None;
        true
    }

    /// Which slot the dragged tile is over; resting at a side edge flips
    /// the page after a moment.
    fn drag_over(&mut self, now: f64) {
        let pages = self.pages();
        let page = self.page;
        let l = self.layout.clone();
        let Some(d) = &mut self.drag else { return };
        d.over = l.slot_at(d.at).map(|slot| (page, slot));
        let edge = if d.at.x < l.block.x - l.gap {
            -1
        } else if d.at.x > l.block.right() + l.gap {
            1
        } else {
            0
        };
        let dir = if edge != 0 && pages > 1 { Some(edge) } else { None };
        match (dir, d.edge) {
            (None, _) => d.edge = None,
            (Some(e), Some((was, _))) if e == was => {}
            (Some(e), _) => d.edge = Some((e, now)),
        }
    }

    /// Call every frame while dragging: flips the page at an edge.
    pub fn drag_tick(&mut self, now: f64) {
        let Some((dir, since)) = self.drag.as_ref().and_then(|d| d.edge) else { return };
        if now - since >= 650.0 {
            self.flip(dir, now);
            if let Some(d) = &mut self.drag {
                d.edge = Some((dir, now));
            }
            self.drag_over(now);
        }
    }

    /// Move the dragged tile's target one slot (keyboard, gamepad).
    pub fn drag_step(&mut self, dir: Dir, now: f64) -> Target {
        let (page, slot) = self.drag.as_ref().and_then(|d| d.over.or(Some(d.from))).unwrap_or((self.page, 0));
        let t = nav::step(
            &self.layout,
            Some(Target::Tile { page, slot }),
            dir,
            self.page,
            self.pages(),
            self.look.page_wrap,
        );
        let t = match t {
            Target::Tile { .. } => t,
            _ => Target::Tile { page, slot },
        };
        if let Target::Tile { page, slot } = t {
            self.set_page(page, now);
            let r = self.layout.tile_rect(page, slot, f64::from(page));
            if let Some(d) = &mut self.drag {
                d.over = Some((page, slot));
                d.at = Point::new(r.x + d.grab.x, r.y + d.grab.y);
            }
        }
        t
    }

    /// Drop the dragged tile: `(channel, page, slot)` when it moved.
    pub fn drag_drop(&mut self, now: f64) -> Option<(String, u32, u32)> {
        let d = self.drag.take()?;
        let _ = now;
        let (page, slot) = d.over?;
        ((page, slot) != d.from).then_some((d.channel, page, slot))
    }

    pub fn drag_cancel(&mut self) {
        self.drag = None;
    }

    /// True while anything is moving (the compositor keeps redrawing).
    pub fn animating(&self, now: f64) -> bool {
        self.drag.is_some()
            || !self.scroll.is_done(now)
            || !self.zoom.is_done(now)
            || self.emphasis.values().any(|a| !a.is_done(now))
    }

    /// Build the draw list for time `now`.
    pub fn frame(&self, now: f64) -> Frame {
        let l = &self.layout;
        let scroll = self.scroll.value(now);
        let zoom = self.zoom.value(now);
        let zoom_done = self.zoom.is_done(now);
        // A preview card leaves the grid dimly visible behind it.
        let fade = if self.zoom_to == ZoomTo::Preview {
            0.72 * zoom
        } else if self.from_preview {
            1.0
        } else {
            zoom
        };
        let mut frame = Frame { grid_opacity: (1.0 - fade).clamp(0.0, 1.0), ..Frame::default() };
        let dragging = self.drag.as_ref();

        // Tiles of every page that is at least partly on screen.
        let first = scroll.floor().max(0.0) as u32;
        let last = (scroll.ceil() as u32).min(self.pages().saturating_sub(1).max(first));
        for page in first..=last {
            for slot in 0..l.slots() {
                let base = l.tile_rect(page, slot, scroll);
                if !base.intersects(&l.output) {
                    continue;
                }
                let mut channel = self.channels.at(page, slot).map(|c| c.id.clone());
                // A picked-up tile leaves its slot empty.
                if dragging.is_some_and(|d| Some(&d.channel) == channel.as_ref()) {
                    channel = None;
                }
                let drop_target = dragging.is_some_and(|d| d.over == Some((page, slot)));
                if channel.is_none() && !drop_target && self.look.empty_slot == EmptySlot::Hidden {
                    continue;
                }
                let target = Target::Tile { page, slot };
                let h = if channel.is_some() && dragging.is_none() { self.emphasis_of(target, now) } else { 0.0 };
                let scale = 1.0 + (self.look.hover_scale - 1.0) * h;
                let rect = base.scale_center(scale).offset(0.0, -self.look.hover_lift * h);
                frame.tiles.push(TileDraw {
                    page,
                    slot,
                    rect,
                    channel,
                    highlight: if drop_target { 1.0 } else { h },
                    selected: self.selection == Some(target),
                    dragging: false,
                    drop_target,
                });
            }
        }
        // The dragged tile, under the pointer and above everything.
        if let Some(d) = dragging {
            let (w, h) = (l.tile_w * 1.08, l.tile_h * 1.08);
            let rect = Rect::new(d.at.x - d.grab.x * 1.08, d.at.y - d.grab.y * 1.08, w, h);
            frame.tiles.push(TileDraw {
                page: d.from.0,
                slot: d.from.1,
                rect,
                channel: Some(d.channel.clone()),
                highlight: 1.0,
                selected: false,
                dragging: true,
                drop_target: false,
            });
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

        // Focus mode or the preview card (and the zoom into and out of them).
        if let Some(id) = &self.zoom_channel {
            let showing =
                zoom > 0.0001 || !zoom_done || matches!(&self.view, View::Focus(c) | View::Preview(c) if c == id);
            if showing && let Some(ch) = self.channels.get(id) {
                let tile = l.tile_rect(ch.page, ch.slot, scroll);
                match self.zoom_to {
                    ZoomTo::Preview => {
                        let rect = tile.lerp(&l.preview_rect, zoom);
                        let up = matches!(&self.view, View::Preview(c) if c == id) && zoom > 0.6;
                        let buttons = if up {
                            [(Target::PreviewMenu, l.preview_menu), (Target::PreviewStart, l.preview_start)]
                                .into_iter()
                                .map(|(t, r)| {
                                    let h = self.emphasis_of(t, now);
                                    ButtonDraw { target: t, rect: r.scale_center(1.0 + 0.06 * h), highlight: h }
                                })
                                .collect()
                        } else {
                            Vec::new()
                        };
                        frame.preview = Some(PreviewDraw { channel: id.clone(), rect, progress: zoom, buttons });
                    }
                    ZoomTo::Focus => {
                        let from = if self.from_preview { l.preview_rect } else { tile };
                        let rect = from.lerp(&l.focus_rect, zoom);
                        frame.focus = Some(FocusDraw { channel: id.clone(), rect, progress: zoom });
                    }
                }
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
    fn preview_card_then_start() {
        let mut s = state();
        let t = Target::Tile { page: 0, slot: 0 };
        assert_eq!(s.activate(t, 0.0), Action::Preview("store".into()));
        assert!(s.preview("store", 0.0));
        assert_eq!(s.previewed_channel(), Some("store"));
        assert_eq!(s.focused_channel(), None);
        let f = s.frame(10_000.0);
        let p = f.preview.expect("card");
        assert_eq!(p.rect, s.layout.preview_rect);
        assert_eq!(p.buttons.len(), 2);
        assert!(f.grid_opacity > 0.2 && f.grid_opacity < 0.5, "the grid stays dimly visible");
        // Start is selected; Left moves to Menu, Right back to Start.
        assert_eq!(s.selection(), Some(Target::PreviewStart));
        assert_eq!(s.navigate(Dir::Left, 10_000.0), Target::PreviewMenu);
        assert_eq!(s.navigate(Dir::Right, 10_000.0), Target::PreviewStart);
        assert_eq!(s.target_at(s.layout.preview_menu.center()), Some(Target::PreviewMenu));
        assert_eq!(s.activate(Target::PreviewMenu, 10_000.0), Action::Back);
        assert_eq!(s.activate_selection(10_000.0), Action::Open("store".into()));
        // Opening continues from the card into focus mode.
        assert!(s.open("store", 10_000.0));
        let f = s.frame(10_000.0);
        assert_eq!(f.focus.expect("zooming").rect, s.layout.preview_rect, "starts at the card");
        assert!(f.preview.is_none());
        let f = s.frame(20_000.0);
        assert_eq!(f.focus.unwrap().rect, s.layout.focus_rect);
        assert_eq!(f.grid_opacity, 0.0);
        // Without preview cards tiles open directly.
        let mut cfg = Config::default();
        cfg.focus.preview_card = false;
        s.reconfigure(&cfg, 20_000.0);
        assert_eq!(s.activate(t, 20_000.0), Action::Open("store".into()));
    }

    #[test]
    fn dragging_tiles() {
        let mut s = state();
        let from = s.layout.slot_rect(0).center();
        assert!(!s.drag_start(0, 6, from, 0.0), "empty slots can't be picked up");
        assert!(s.drag_start(0, 0, from, 0.0));
        let to = s.layout.slot_rect(5).center();
        s.pointer(to, 10.0);
        let f = s.frame(10.0);
        let held = f.tiles.last().unwrap();
        assert!(held.dragging && held.channel.as_deref() == Some("store"));
        assert!(f.tiles.iter().any(|t| t.drop_target && t.slot == 5));
        assert!(f.tiles.iter().any(|t| t.slot == 0 && t.channel.is_none()), "its slot looks empty");
        assert!(s.animating(10.0));
        assert_eq!(s.drag_drop(20.0), Some(("store".into(), 0, 5)));
        assert!(s.drag().is_none());
        // Keyboard: pick up, step right, drop.
        assert!(s.drag_start(0, 1, s.layout.slot_rect(1).center(), 30.0));
        assert_eq!(s.navigate(Dir::Right, 30.0), Target::Tile { page: 0, slot: 2 });
        assert_eq!(s.drag_drop(40.0), Some(("files".into(), 0, 2)));
        // Dropping where it came from does nothing.
        assert!(s.drag_start(0, 2, s.layout.slot_rect(2).center(), 50.0));
        assert_eq!(s.drag_drop(60.0), None);
        s.drag_start(0, 2, s.layout.slot_rect(2).center(), 70.0);
        s.drag_cancel();
        assert!(s.drag().is_none());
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
        assert_eq!(s.activate(Target::Tile { page: 0, slot: 3 }, 0.0), Action::Preview("terminal".into()));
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
        assert_eq!(s.activate_selection(20_000.0), Action::Preview(s.channels.at(1, 0).unwrap().id.clone()));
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
