//! Channels: pinned entries from `channels.pinned` plus channels created on
//! demand for windows, and the rules that route windows into them.

use neontv_config::schema::{ChannelKind, Config, Presentation, PreviewKind, SlotPolicy, WindowRule};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct WindowId(pub u64);

/// What the compositor knows about a window when routing it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct WindowInfo {
    pub app_id: String,
    pub title: String,
    /// Parent toplevel for dialogs/transients.
    pub parent: Option<WindowId>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Channel {
    pub id: String,
    pub kind: ChannelKind,
    pub title: String,
    pub app_id: String,
    pub exec: Vec<String>,
    pub icon: String,
    pub banner: String,
    pub preview: PreviewKind,
    /// From `channels.pinned` (kept when empty) or created for a window.
    pub pinned: bool,
    pub page: u32,
    pub slot: u32,
    /// Windows shown in focus mode, bottom to top.
    pub windows: Vec<WindowId>,
    /// Windows floating over this channel, bottom to top.
    pub overlays: Vec<WindowId>,
}

impl Channel {
    /// The window shown in the tile preview and in focus mode.
    pub fn main_window(&self) -> Option<WindowId> {
        self.windows.last().copied()
    }

    pub fn all_windows(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.windows.iter().chain(self.overlays.iter()).copied()
    }
}

/// Where a window was routed.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Assignment {
    pub channel: String,
    pub presentation: Presentation,
    /// A new channel was created for this window.
    pub created: bool,
}

/// Result of removing a window.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Removal {
    pub channel: String,
    /// The channel had no windows left and was not pinned, so it was removed.
    pub channel_removed: bool,
    /// The channel has no windows left.
    pub channel_empty: bool,
}

/// `*` / `?` wildcard match (no path semantics). Empty patterns match anything.
pub fn wildcard(pattern: &str, text: &str) -> bool {
    if pattern.is_empty() {
        return true;
    }
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[derive(Clone, Debug)]
struct Settings {
    slots: u32,
    max_pages: u32,
    auto_assign: bool,
    group_by_app: bool,
    policy: SlotPolicy,
    remember: bool,
    default_presentation: Presentation,
    dialogs_as_overlay: bool,
    rules: Vec<WindowRule>,
}

impl Settings {
    fn from(cfg: &Config) -> Self {
        Self {
            slots: (cfg.grid.columns * cfg.grid.rows).max(1),
            max_pages: cfg.channels.max_pages.max(1),
            auto_assign: cfg.channels.auto_assign_windows,
            group_by_app: cfg.channels.group_by_app,
            policy: cfg.channels.new_window_slot,
            remember: cfg.channels.remember_slots,
            default_presentation: cfg.windows.default_presentation,
            dialogs_as_overlay: cfg.windows.dialogs_as_overlay,
            rules: cfg.windows.rules.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ChannelMap {
    channels: Vec<Channel>,
    settings: Settings,
    /// app_id → (page, slot) of auto channels, for `channels.remember_slots`.
    remembered: BTreeMap<String, (u32, u32)>,
    window_channel: BTreeMap<WindowId, String>,
    next_auto: u64,
}

fn pinned_channel(spec: &neontv_config::schema::ChannelSpec, page: u32, slot: u32) -> Channel {
    Channel {
        id: spec.id.clone(),
        kind: spec.kind,
        title: spec.title.clone(),
        app_id: spec.app_id.clone(),
        exec: spec.exec.clone(),
        icon: spec.icon.clone(),
        banner: spec.banner.clone(),
        preview: spec.preview,
        pinned: true,
        page,
        slot,
        windows: Vec::new(),
        overlays: Vec::new(),
    }
}

impl ChannelMap {
    pub fn new(cfg: &Config) -> Self {
        let mut m = Self {
            channels: Vec::new(),
            settings: Settings::from(cfg),
            remembered: BTreeMap::new(),
            window_channel: BTreeMap::new(),
            next_auto: 1,
        };
        m.place_pinned(cfg);
        m
    }

    /// Add a channel from a spec that is not pinned (a built-in channel the
    /// user's list leaves out), in the first free slot, for as long as it
    /// has windows. False when there is no room.
    pub fn add_transient(&mut self, spec: &neontv_config::schema::ChannelSpec) -> bool {
        if self.get(&spec.id).is_some() {
            return true;
        }
        let Some((page, slot)) = self.first_free_from(0, 0) else { return false };
        let mut ch = pinned_channel(spec, page, slot);
        ch.pinned = false;
        self.channels.push(ch);
        true
    }

    fn place_pinned(&mut self, cfg: &Config) {
        let slots = self.settings.slots;
        // Explicit slots first, then the rest in order.
        for spec in cfg.channels.pinned.iter().filter(|s| s.slot.is_some()) {
            let (page, slot) = (spec.page.min(self.settings.max_pages - 1), spec.slot.unwrap_or(0));
            if slot < slots && self.at(page, slot).is_none() {
                self.channels.push(pinned_channel(spec, page, slot));
            }
        }
        for spec in &cfg.channels.pinned {
            if self.channels.iter().any(|c| c.id == spec.id) {
                continue;
            }
            if let Some((page, slot)) = self.first_free_from(spec.page, 0) {
                self.channels.push(pinned_channel(spec, page, slot));
            }
        }
    }

    /// Apply new configuration, keeping windows where they are when possible.
    pub fn reconfigure(&mut self, cfg: &Config) {
        let old = std::mem::take(&mut self.channels);
        self.settings = Settings::from(cfg);
        self.place_pinned(cfg);
        let slots = self.settings.slots;
        for ch in old {
            if ch.pinned {
                if let Some(new) = self.channels.iter_mut().find(|c| c.id == ch.id) {
                    new.windows = ch.windows;
                    new.overlays = ch.overlays;
                    continue;
                }
                if ch.windows.is_empty() && ch.overlays.is_empty() {
                    continue;
                }
            }
            // Auto channels (and unpinned channels that still hold windows) keep
            // their slot when it is still valid and free.
            let keep = ch.slot < slots && ch.page < self.settings.max_pages && self.at(ch.page, ch.slot).is_none();
            let pos = if keep { Some((ch.page, ch.slot)) } else { self.first_free_from(0, 0) };
            if let Some((page, slot)) = pos {
                self.channels.push(Channel { pinned: false, page, slot, ..ch });
            }
        }
        self.window_channel.clear();
        for ch in &self.channels {
            for w in ch.all_windows() {
                self.window_channel.insert(w, ch.id.clone());
            }
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &Channel> {
        self.channels.iter()
    }

    pub fn get(&self, id: &str) -> Option<&Channel> {
        self.channels.iter().find(|c| c.id == id)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut Channel> {
        self.channels.iter_mut().find(|c| c.id == id)
    }

    pub fn at(&self, page: u32, slot: u32) -> Option<&Channel> {
        self.channels.iter().find(|c| c.page == page && c.slot == slot)
    }

    pub fn channel_of(&self, w: WindowId) -> Option<&Channel> {
        self.window_channel.get(&w).and_then(|id| self.get(id))
    }

    /// Number of pages in use (at least one).
    pub fn pages(&self) -> u32 {
        self.channels.iter().map(|c| c.page + 1).max().unwrap_or(1).max(1)
    }

    fn first_free_from(&self, page: u32, slot: u32) -> Option<(u32, u32)> {
        let slots = self.settings.slots;
        let total = self.settings.max_pages * slots;
        let start = page.min(self.settings.max_pages - 1) * slots + slot.min(slots - 1);
        (0..total).map(|i| (start + i) % total).map(|i| (i / slots, i % slots)).find(|(p, s)| self.at(*p, *s).is_none())
    }

    fn place_new(&self, app_id: &str, focused: Option<&str>) -> Option<(u32, u32)> {
        if self.settings.remember
            && let Some(&(p, s)) = self.remembered.get(app_id)
            && s < self.settings.slots
            && p < self.settings.max_pages
            && self.at(p, s).is_none()
        {
            return Some((p, s));
        }
        match self.settings.policy {
            SlotPolicy::FirstFree => self.first_free_from(0, 0),
            SlotPolicy::AfterFocused => match focused.and_then(|f| self.get(f)) {
                Some(c) => self.first_free_from(c.page, c.slot),
                None => self.first_free_from(0, 0),
            },
            SlotPolicy::LastPage => self.first_free_from(self.pages() - 1, 0),
        }
    }

    fn rule_for(&self, w: &WindowInfo) -> Option<&WindowRule> {
        self.settings.rules.iter().find(|r| wildcard(&r.app_id, &w.app_id) && wildcard(&r.title, &w.title))
    }

    /// Route a new window. `focused` is the channel currently in focus, if any.
    /// Returns `None` when the window has nowhere to go (all slots full, or
    /// auto-assignment disabled and nothing matches); the caller then shows it
    /// as an overlay of the focused channel.
    pub fn assign(&mut self, id: WindowId, w: &WindowInfo, focused: Option<&str>) -> Option<Assignment> {
        let rule = self.rule_for(w).cloned();
        let dialog = w.parent.is_some() && self.settings.dialogs_as_overlay;
        let mut presentation = if dialog { Presentation::Overlay } else { self.settings.default_presentation };
        if let Some(p) = rule.as_ref().and_then(|r| r.presentation) {
            presentation = p;
        }

        // 1. Explicit channel from a rule; 2. the parent's channel for dialogs;
        // 3. a channel whose app_id matches; 4. a new channel.
        let explicit = rule.as_ref().and_then(|r| r.channel.clone()).filter(|c| self.get(c).is_some());
        let parent = w.parent.and_then(|p| self.window_channel.get(&p).cloned());
        let by_app = || {
            let app = w.app_id.to_lowercase();
            if app.is_empty() {
                return None;
            }
            self.channels
                .iter()
                .find(|c| c.pinned && c.app_id.to_lowercase() == app)
                .or_else(|| {
                    self.channels
                        .iter()
                        .find(|c| !c.pinned && self.settings.group_by_app && c.app_id.to_lowercase() == app)
                })
                .map(|c| c.id.clone())
        };
        let target = explicit.or(if dialog { parent.clone() } else { None }).or_else(by_app).or(parent);

        let (channel, created) = match target {
            Some(c) => (c, false),
            None => {
                if !self.settings.auto_assign {
                    return None;
                }
                let (page, slot) = self.place_new(&w.app_id, focused)?;
                let id_str = format!("auto-{}", self.next_auto);
                self.next_auto += 1;
                let title = if w.title.trim().is_empty() { w.app_id.clone() } else { w.title.clone() };
                self.channels.push(Channel {
                    id: id_str.clone(),
                    kind: ChannelKind::App,
                    title,
                    app_id: w.app_id.clone(),
                    exec: Vec::new(),
                    icon: w.app_id.clone(),
                    banner: String::new(),
                    preview: PreviewKind::Live,
                    pinned: false,
                    page,
                    slot,
                    windows: Vec::new(),
                    overlays: Vec::new(),
                });
                if self.settings.remember && !w.app_id.is_empty() {
                    self.remembered.insert(w.app_id.clone(), (page, slot));
                }
                (id_str, true)
            }
        };
        let ch = self.get_mut(&channel).expect("target exists");
        if presentation == Presentation::Overlay {
            ch.overlays.push(id);
        } else {
            ch.windows.push(id);
        }
        self.window_channel.insert(id, channel.clone());
        Some(Assignment { channel, presentation, created })
    }

    /// Float a window over an existing channel (used when it could not be
    /// routed anywhere else). Returns false if the channel does not exist.
    pub fn attach_overlay(&mut self, id: WindowId, channel: &str) -> bool {
        let Some(ch) = self.get_mut(channel) else { return false };
        ch.overlays.push(id);
        self.window_channel.insert(id, channel.to_owned());
        true
    }

    /// Forget a window. Empty auto channels are removed.
    pub fn remove_window(&mut self, id: WindowId) -> Option<Removal> {
        let channel = self.window_channel.remove(&id)?;
        let ch = self.get_mut(&channel)?;
        ch.windows.retain(|w| *w != id);
        ch.overlays.retain(|w| *w != id);
        let empty = ch.windows.is_empty() && ch.overlays.is_empty();
        let removed = empty && !ch.pinned;
        if removed {
            self.channels.retain(|c| c.id != channel);
        }
        Some(Removal { channel, channel_removed: removed, channel_empty: empty })
    }

    /// Raise a window within its channel (it becomes the main window).
    pub fn raise(&mut self, id: WindowId) {
        let Some(channel) = self.window_channel.get(&id).cloned() else { return };
        if let Some(ch) = self.get_mut(&channel) {
            for list in [&mut ch.windows, &mut ch.overlays] {
                if let Some(pos) = list.iter().position(|w| *w == id) {
                    let w = list.remove(pos);
                    list.push(w);
                }
            }
        }
    }

    /// Update an auto channel's title from its main window.
    pub fn retitle(&mut self, id: WindowId, title: &str) {
        let Some(channel) = self.window_channel.get(&id).cloned() else { return };
        if let Some(ch) = self.get_mut(&channel)
            && !ch.pinned
            && ch.main_window() == Some(id)
            && !title.trim().is_empty()
        {
            ch.title = title.to_owned();
        }
    }

    /// Move a channel to `(page, slot)`, swapping with whatever is there.
    pub fn move_channel(&mut self, id: &str, page: u32, slot: u32) -> Result<(), String> {
        if slot >= self.settings.slots || page >= self.settings.max_pages {
            return Err(format!("page {page} slot {slot} is outside the grid"));
        }
        let (old_page, old_slot) =
            self.get(id).map(|c| (c.page, c.slot)).ok_or_else(|| format!("no channel {id:?}"))?;
        if let Some(other) = self.channels.iter_mut().find(|c| c.page == page && c.slot == slot) {
            other.page = old_page;
            other.slot = old_slot;
        }
        let remember = self.settings.remember;
        let ch = self.get_mut(id).expect("checked");
        ch.page = page;
        ch.slot = slot;
        let app = (!ch.pinned && remember && !ch.app_id.is_empty()).then(|| ch.app_id.clone());
        if let Some(app) = app {
            self.remembered.insert(app, (page, slot));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neontv_config::Config;

    fn win(app: &str) -> WindowInfo {
        WindowInfo { app_id: app.into(), title: format!("{app} window"), parent: None }
    }

    #[test]
    fn pinned_channels_are_placed() {
        let m = ChannelMap::new(&Config::default());
        assert_eq!(m.at(0, 0).unwrap().id, "store");
        assert_eq!(m.at(0, 3).unwrap().id, "terminal");
        assert_eq!(m.pages(), 1);
        assert!(m.at(0, 6).is_none());
    }

    #[test]
    fn routing() {
        let mut m = ChannelMap::new(&Config::default());
        // foot matches the pinned terminal channel.
        let a = m.assign(WindowId(1), &win("foot"), None).unwrap();
        assert_eq!((a.channel.as_str(), a.created), ("terminal", false));
        // Unknown apps get their own channel in the first free slot.
        let b = m.assign(WindowId(2), &win("firefox"), None).unwrap();
        assert!(b.created);
        assert_eq!((m.get(&b.channel).unwrap().page, m.get(&b.channel).unwrap().slot), (0, 6));
        // Same app groups into the same channel.
        let c = m.assign(WindowId(3), &win("firefox"), None).unwrap();
        assert_eq!(c.channel, b.channel);
        assert_eq!(m.get(&b.channel).unwrap().main_window(), Some(WindowId(3)));
        // Dialogs become overlays of their parent's channel.
        let d = m
            .assign(
                WindowId(4),
                &WindowInfo { app_id: "portal".into(), title: "Open".into(), parent: Some(WindowId(2)) },
                None,
            )
            .unwrap();
        assert_eq!((d.channel.as_str(), d.presentation), (b.channel.as_str(), Presentation::Overlay));
        assert_eq!(m.channel_of(WindowId(4)).unwrap().id, b.channel);

        // Removal: the auto channel survives until its last window closes.
        assert!(!m.remove_window(WindowId(3)).unwrap().channel_removed);
        assert!(!m.remove_window(WindowId(4)).unwrap().channel_removed);
        assert!(m.remove_window(WindowId(2)).unwrap().channel_removed);
        assert!(m.get(&b.channel).is_none());
        // Pinned channels stay when empty.
        let r = m.remove_window(WindowId(1)).unwrap();
        assert!(r.channel_empty && !r.channel_removed);
        // Remembered slot is reused.
        let e = m.assign(WindowId(5), &win("firefox"), None).unwrap();
        assert_eq!((m.get(&e.channel).unwrap().page, m.get(&e.channel).unwrap().slot), (0, 6));
    }

    #[test]
    fn rules_and_policies() {
        let mut cfg = Config::default();
        cfg.windows.rules.push(WindowRule {
            app_id: "org.gnome.*".into(),
            title: String::new(),
            presentation: Some(Presentation::Overlay),
            channel: Some("settings".into()),
            opacity: None,
        });
        cfg.windows.rules.push(WindowRule {
            app_id: String::new(),
            title: "*Picture-in-Picture*".into(),
            presentation: Some(Presentation::Grid),
            channel: None,
            opacity: None,
        });
        let mut m = ChannelMap::new(&cfg);
        let a = m.assign(WindowId(1), &win("org.gnome.Calculator"), None).unwrap();
        assert_eq!((a.channel.as_str(), a.presentation), ("settings", Presentation::Overlay));
        let b = m
            .assign(
                WindowId(2),
                &WindowInfo { app_id: "mpv".into(), title: "Picture-in-Picture".into(), parent: None },
                None,
            )
            .unwrap();
        assert_eq!(b.presentation, Presentation::Grid);

        cfg.channels.auto_assign_windows = false;
        let mut m = ChannelMap::new(&cfg);
        assert!(m.assign(WindowId(3), &win("gimp"), None).is_none());

        let mut cfg = Config::default();
        cfg.channels.new_window_slot = SlotPolicy::AfterFocused;
        let mut m = ChannelMap::new(&cfg);
        let a = m.assign(WindowId(1), &win("a"), Some("store")).unwrap();
        assert_eq!(m.get(&a.channel).unwrap().slot, 6, "slots 1-5 are taken");
    }

    #[test]
    fn overflow_to_next_page_and_moves() {
        let mut cfg = Config::default();
        cfg.channels.max_pages = 2;
        let mut m = ChannelMap::new(&cfg);
        for i in 0..7 {
            m.assign(WindowId(i), &win(&format!("app{i}")), None).unwrap();
        }
        assert_eq!(m.pages(), 2);
        assert_eq!(m.at(1, 0).unwrap().app_id, "app6");
        m.move_channel("store", 1, 0).unwrap();
        assert_eq!(m.at(1, 0).unwrap().id, "store");
        assert_eq!(m.at(0, 0).unwrap().app_id, "app6");
        assert!(m.move_channel("store", 5, 0).is_err());
        // Fill every slot: further windows have nowhere to go...
        for i in 7..100 {
            m.assign(WindowId(i), &win(&format!("x{i}")), None);
        }
        assert!(m.assign(WindowId(1000), &win("late"), None).is_none());
        // ...but can float over an existing channel.
        assert!(m.attach_overlay(WindowId(1000), "store"));
        assert_eq!(m.channel_of(WindowId(1000)).unwrap().id, "store");
        assert_eq!(m.get("store").unwrap().overlays, [WindowId(1000)]);
        assert!(!m.attach_overlay(WindowId(1001), "nope"));
        assert!(m.remove_window(WindowId(1000)).is_some());
    }

    #[test]
    fn reconfigure_keeps_windows() {
        let mut cfg = Config::default();
        let mut m = ChannelMap::new(&cfg);
        m.assign(WindowId(1), &win("foot"), None).unwrap();
        let auto = m.assign(WindowId(2), &win("firefox"), None).unwrap().channel;
        // Pin something into the auto channel's slot: it must move, not vanish.
        cfg.channels.pinned.push(neontv_config::schema::ChannelSpec {
            id: "music".into(),
            slot: Some(6),
            ..Default::default()
        });
        m.reconfigure(&cfg);
        assert_eq!(m.at(0, 6).unwrap().id, "music");
        let moved = m.get(&auto).unwrap();
        assert_ne!((moved.page, moved.slot), (0, 6));
        assert_eq!(moved.windows, [WindowId(2)]);
        assert_eq!(m.channel_of(WindowId(1)).unwrap().id, "terminal");
        // Unpinning a channel with a window keeps the window in a channel.
        cfg.channels.pinned.retain(|c| c.id != "terminal");
        m.reconfigure(&cfg);
        assert_eq!(m.channel_of(WindowId(1)).unwrap().id, "terminal");
        assert!(!m.get("terminal").unwrap().pinned);
    }

    #[test]
    fn wildcards() {
        assert!(wildcard("", "anything"));
        assert!(wildcard("org.*", "org.gnome.Foo"));
        assert!(wildcard("*fox", "firefox"));
        assert!(wildcard("f?ot", "foot"));
        assert!(!wildcard("foo", "foot"));
    }
}
