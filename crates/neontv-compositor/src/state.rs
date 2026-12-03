//! Compositor state: Wayland globals, windows, the channel grid and focus.

use crate::backend::Backend;
use crate::hotkeys::Hotkeys;
use crate::ipc::Ipc;
use crate::render::Painter;
use neontv_config::Config;
use neontv_config::schema::{Decorations, Presentation};
use neontv_grid::{GridState, Rect, View, WindowId, WindowInfo};
use smithay::desktop::{PopupManager, Window, WindowSurfaceType, layer_map_for_output};
use smithay::input::keyboard::{Keycode, XkbConfig};
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatState};
use smithay::output::Output;
use smithay::reexports::calloop::{LoopHandle, LoopSignal};
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecoMode;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size};
use smithay::wayland::compositor::{CompositorClientState, CompositorState};
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufState};
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer as WlrLayer, WlrLayerShellState};
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgShellState};
use smithay::wayland::shm::ShmState;
use smithay::wayland::viewporter::ViewporterState;
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::time::Instant;

/// Per-client data.
#[derive(Debug, Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

/// A toplevel window and where it lives.
#[derive(Debug)]
pub struct WindowEntry {
    pub window: Window,
    pub info: WindowInfo,
    pub channel: Option<String>,
    pub presentation: Presentation,
    /// Routed to a channel (happens at the first commit, once app_id is known).
    pub assigned: bool,
    /// Last frame callback, in compositor milliseconds.
    pub last_frame_ms: f64,
}

/// A window as it is drawn this frame.
#[derive(Clone, Debug)]
pub struct Placed {
    pub id: WindowId,
    /// Visible rectangle (window geometry) in logical output coordinates.
    pub rect: Rect,
    /// Content scale (1 = native size).
    pub scale: f64,
    pub alpha: f32,
    /// Receives input.
    pub live: bool,
    /// Clip rectangle for previews.
    pub clip: Option<Rect>,
}

// Several protocol states are only held to keep their globals alive.
#[allow(dead_code)]
pub struct Neon {
    pub start: Instant,
    pub display_handle: DisplayHandle,
    pub loop_handle: LoopHandle<'static, Neon>,
    pub loop_signal: LoopSignal,
    pub socket_name: OsString,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_decoration_state: XdgDecorationState,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Neon>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub viewporter_state: ViewporterState,
    pub dmabuf_state: DmabufState,
    pub dmabuf_global: Option<DmabufGlobal>,
    pub popups: PopupManager,
    pub seat: Seat<Neon>,

    /// The primary screen's output (the one carrying the shell).
    pub output: Option<Output>,
    /// Every screen, primary first (`display.*`).
    pub screens: Vec<crate::outputs::Screen>,
    /// The extended screen the pointer is on, if any.
    pub active_screen: Option<String>,
    pub backend: Backend,

    pub cfg: Config,
    pub cfg_value: serde_json::Value,
    pub grid: GridState,
    pub windows: BTreeMap<WindowId, WindowEntry>,
    next_window: u64,
    pub pointer_location: Point<f64, Logical>,
    pub cursor_status: CursorImageStatus,
    pub hotkeys: Hotkeys,
    pub suppressed_keys: HashSet<Keycode>,
    pub painter: Painter,
    /// Theme/icon/font assets, hot-swapped on config changes.
    pub assets: neontv_assets::AssetEngine,
    /// GPU copies of asset rasters.
    pub textures: crate::render::Textures,
    /// What the last frame showed (clock text, background animation).
    pub visual: crate::render::Visual,
    pub shader: crate::shader::ShaderBg,
    /// System prompts (`windows.prompt_apps`), oldest first.
    pub prompts: Vec<WindowId>,
    /// The Bare Bones console (bus traffic and command prompt).
    pub console: crate::console::Console,
    /// System telemetry for the Monitor channel and Advanced/Expert modes.
    pub telemetry: crate::telemetry::Telemetry,
    /// Last hover/selection target announced with `grid.hover`.
    pub hover_announced: Option<neontv_grid::Target>,
    /// Latest audio spectrum from `sound.spectrum` and when it arrived (ms).
    pub spectrum: Option<(Vec<f32>, f64)>,
    /// When the visualizer lease was last renewed (ms).
    pub visualizer_lease_ms: f64,
    /// Gamepad pointer state.
    pub gamepad: crate::gamepad::Gamepad,
    /// `session.autostart` programs.
    pub autostart: crate::autostart::Supervisor,
    /// Session lock, idle, activation, constraints and other protocols.
    pub protocols: crate::protocols::Protocols,
    pub screencopy: crate::screencopy::Screencopy,
    pub displays: crate::displays::Displays,
    pub tablet_manager: smithay::wayland::tablet_manager::TabletManagerState,
    pub tablets: crate::tablets::Virtual,
    /// NeonKeys, the on-screen keyboard and input method.
    pub keys: crate::keys::Keys,
    /// NeonRemote: connected remotes.
    pub remotes: crate::remote::Remotes,
    /// NeonBoot: the start-up sequence.
    pub boot: crate::boot::Boot,
    /// NeonBoard's unread notices (the corner button's badge).
    pub board_unread: usize,
    /// NeonAvatar: profiles, the grid's avatar chip and the picker.
    pub profiles: crate::profiles::Profiles,
    /// The on-screen display and when it appeared.
    pub osd: Option<(crate::osd::Osd, f64)>,
    /// NeonPower: battery, profiles, lid.
    pub power: crate::power::Power,
    /// The active keyboard layout, and one xkb switched to during the last key.
    pub kbd_layout: u32,
    pub pending_layout: Option<u32>,
    /// A touchpad gesture in progress; the last relative motion's time.
    pub gesture: Option<crate::gestures::Active>,
    pub last_motion_usec: u64,
    /// NeonClip: copies that outlive their applications, and the overlay.
    pub clipboard: crate::clipboard::Clipboard,
    /// The input method (Fcitx5, IBus...) bridged to text fields.
    pub ime: crate::ime::Ime,
    /// A pointer press on the shell, waiting for its release or a hold.
    pub press: Option<crate::input::Press>,
    pub press_id: u64,
    pub ipc: Ipc,
    pub xwayland_display: Option<u32>,
    /// Something changed; the backend should render.
    pub dirty: bool,
    /// Wall-clock frame timing for `compositor.frame` events.
    pub frame_stats: crate::render::FrameStats,
}

impl std::fmt::Debug for Neon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Neon")
            .field("socket", &self.socket_name)
            .field("windows", &self.windows.len())
            .finish_non_exhaustive()
    }
}

impl Neon {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        display_handle: DisplayHandle,
        loop_handle: LoopHandle<'static, Neon>,
        loop_signal: LoopSignal,
        socket_name: OsString,
        cfg: Config,
        backend: Backend,
        ipc: Ipc,
    ) -> Self {
        let dh = &display_handle;
        let compositor_state = CompositorState::new::<Self>(dh);
        let xdg_shell_state = XdgShellState::new::<Self>(dh);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(dh);
        let layer_shell_state = WlrLayerShellState::new::<Self>(dh);
        let shm_state = ShmState::new::<Self>(dh, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(dh);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(dh);
        let primary_selection_state = PrimarySelectionState::new::<Self>(dh);
        let protocols = crate::protocols::Protocols::new(dh, loop_handle.clone(), &primary_selection_state);
        let screencopy = crate::screencopy::Screencopy::new(dh);
        let displays = crate::displays::Displays::new(dh);
        let tablet_manager = smithay::wayland::tablet_manager::TabletManagerState::new::<Neon>(dh);
        let keys = crate::keys::Keys::new(dh);
        let ime = crate::ime::Ime::new(dh);
        let viewporter_state = ViewporterState::new::<Self>(dh);
        let mut seat: Seat<Self> = seat_state.new_wl_seat(dh, "seat0");
        let kb = &cfg.input.keyboard;
        let xkb = XkbConfig {
            rules: &kb.rules,
            model: &kb.model,
            layout: &kb.layout,
            variant: &kb.variant,
            options: Some(kb.options.clone()),
        };
        if seat.add_keyboard(xkb, kb.repeat_delay as i32, kb.repeat_rate as i32).is_err() {
            tracing::warn!("invalid keyboard layout {:?}, falling back to us", kb.layout);
            seat.add_keyboard(XkbConfig::default(), kb.repeat_delay as i32, kb.repeat_rate as i32)
                .expect("default keymap");
        }
        seat.add_pointer();
        let (hotkeys, errors) = Hotkeys::from_config(&cfg);
        for e in errors {
            tracing::warn!("hotkey {e}");
        }
        tracing::debug!("{} hotkeys", hotkeys.len());
        let cfg_value = serde_json::to_value(&cfg).expect("config serializes");
        let grid = GridState::new(&cfg, 1920.0, 1080.0);
        let assets = neontv_assets::AssetEngine::new(&cfg);
        let telemetry = crate::telemetry::Telemetry::new(cfg.telemetry.history_len);
        tracing::info!("theme {:?} ({}), icons {:?}", cfg.theme.pack, assets.theme().display_name(), cfg.icons.pack);
        Self {
            start: Instant::now(),
            display_handle,
            loop_handle,
            loop_signal,
            socket_name,
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            layer_shell_state,
            shm_state,
            output_manager_state,
            seat_state,
            data_device_state,
            primary_selection_state,
            viewporter_state,
            dmabuf_state: DmabufState::new(),
            dmabuf_global: None,
            popups: PopupManager::default(),
            seat,
            output: None,
            backend,
            cfg,
            cfg_value,
            grid,
            windows: BTreeMap::new(),
            next_window: 1,
            pointer_location: (0.0, 0.0).into(),
            screens: Vec::new(),
            active_screen: None,
            cursor_status: CursorImageStatus::default_named(),
            hotkeys,
            suppressed_keys: HashSet::new(),
            painter: Painter::default(),
            assets,
            textures: crate::render::Textures::default(),
            visual: crate::render::Visual::default(),
            shader: crate::shader::ShaderBg::default(),
            prompts: Vec::new(),
            console: crate::console::Console::default(),
            telemetry,
            hover_announced: None,
            spectrum: None,
            visualizer_lease_ms: f64::NEG_INFINITY,
            gamepad: crate::gamepad::Gamepad::default(),
            autostart: crate::autostart::Supervisor::default(),
            protocols,
            screencopy,
            displays,
            tablet_manager,
            tablets: crate::tablets::Virtual::default(),
            keys,
            remotes: crate::remote::Remotes::default(),
            boot: crate::boot::Boot::default(),
            board_unread: 0,
            profiles: crate::profiles::Profiles::default(),
            osd: None,
            power: crate::power::Power::default(),
            kbd_layout: 0,
            pending_layout: None,
            gesture: None,
            last_motion_usec: 0,
            clipboard: crate::clipboard::Clipboard::default(),
            ime,
            press: None,
            press_id: 0,
            ipc,
            xwayland_display: None,
            dirty: true,
            frame_stats: Default::default(),
        }
    }

    /// Milliseconds since start-up (the animation clock).
    pub fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }

    /// Set the output the grid is laid out on.
    pub fn set_output(&mut self, output: Output, size: Size<i32, Logical>) {
        self.grid.resize(&self.cfg, f64::from(size.w), f64::from(size.h));
        for e in self.windows.values() {
            use smithay::desktop::space::SpaceElement;
            if let Some(old) = self.output.as_ref().filter(|o| **o != output) {
                e.window.output_leave(old);
            }
            e.window.output_enter(&output, e.window.geometry());
        }
        self.output = Some(output);
        self.configure_all();
        self.dirty = true;
    }

    /// Take a new screen table (primary first) from the backend.
    pub fn set_screens(&mut self, screens: Vec<crate::outputs::Screen>) {
        let Some(p) = screens.first() else {
            self.screens.clear();
            return;
        };
        let primary = p.output.clone();
        let size: Size<i32, Logical> = (p.rect.w.round() as i32, p.rect.h.round() as i32).into();
        let changed = self.screens != screens;
        self.screens = screens;
        if self.output.as_ref() != Some(&primary) || self.output_size() != size {
            self.set_output(primary, size);
        }
        for s in &self.screens {
            layer_map_for_output(&s.output).arrange();
        }
        if changed {
            self.configure_all();
            let list: Vec<serde_json::Value> = self
                .screens
                .iter()
                .map(|s| serde_json::json!({"name": s.name, "x": s.rect.x, "y": s.rect.y, "w": s.rect.w, "h": s.rect.h, "primary": s.primary, "mirror": s.mirror, "channel": s.channel}))
                .collect();
            self.ipc.emit("display.changed", serde_json::json!({"layout": self.cfg.display.layout, "screens": list}));
        }
        let pos = self.clamp_to_screens(self.pointer_location);
        self.pointer_location = pos;
        self.dirty = true;
    }

    /// Every output in use, primary first.
    pub fn all_outputs(&self) -> Vec<Output> {
        if self.screens.is_empty() {
            return self.output.iter().cloned().collect();
        }
        self.screens.iter().map(|s| s.output.clone()).collect()
    }

    /// The extended (non-primary, non-mirror) screen at `pos`.
    pub fn screen_at(&self, pos: Point<f64, Logical>) -> Option<&crate::outputs::Screen> {
        self.screens.iter().find(|s| !s.primary && !s.mirror && s.rect.contains(neontv_grid::Point::new(pos.x, pos.y)))
    }

    /// The extended screen showing channel `ch`.
    pub fn screen_of_channel(&self, ch: &str) -> Option<&crate::outputs::Screen> {
        self.screens.iter().find(|s| !s.mirror && s.channel.as_deref() == Some(ch))
    }

    /// Keep a pointer position on some screen (the nearest one).
    pub fn clamp_to_screens(&self, pos: Point<f64, Logical>) -> Point<f64, Logical> {
        let size = self.output_size();
        let mut rects = vec![neontv_grid::Rect::new(0.0, 0.0, f64::from(size.w), f64::from(size.h))];
        rects.extend(self.screens.iter().filter(|s| !s.primary && !s.mirror).map(|s| s.rect));
        let clamp = |r: &neontv_grid::Rect| -> Point<f64, Logical> {
            (pos.x.clamp(r.x, (r.x + r.w - 1.0).max(r.x)), pos.y.clamp(r.y, (r.y + r.h - 1.0).max(r.y))).into()
        };
        rects
            .iter()
            .map(clamp)
            .min_by(|a, b| {
                let d = |p: &Point<f64, Logical>| (p.x - pos.x).powi(2) + (p.y - pos.y).powi(2);
                d(a).total_cmp(&d(b))
            })
            .unwrap_or(pos)
    }

    /// The session is locked or a system prompt is up: the shell itself
    /// takes no input.
    pub fn modal(&self) -> bool {
        self.locked() || !self.prompts.is_empty()
    }

    /// Where a system prompt shows: centred on the output at its own size.
    pub fn prompt_placed(&self, id: WindowId) -> Option<Placed> {
        let e = self.windows.get(&id)?;
        let size = e.window.geometry().size;
        if size.w <= 0 || size.h <= 0 {
            return None; // not mapped yet
        }
        let out = self.grid.layout.output;
        let (w, h) = (f64::from(size.w).min(out.w), f64::from(size.h).min(out.h));
        Some(Placed {
            id,
            rect: Rect::new(out.x + ((out.w - w) / 2.0).round(), out.y + ((out.h - h) / 2.0).round(), w, h),
            scale: 1.0,
            alpha: 1.0,
            live: true,
            clip: None,
        })
    }

    pub fn output_size(&self) -> Size<i32, Logical> {
        let l = &self.grid.layout.output;
        (l.w as i32, l.h as i32).into()
    }

    // ───────────────────────────── windows ─────────────────────────────

    /// Bring a window to the front: open its channel with it on top.
    pub fn activate_window(&mut self, id: WindowId) -> Result<(), String> {
        let ch = self.windows.get(&id).and_then(|e| e.channel.clone()).ok_or_else(|| format!("no window {}", id.0))?;
        self.grid.channels.raise(id);
        self.open_channel(&ch)
    }

    pub fn window_id_for_surface(&self, surface: &WlSurface) -> Option<WindowId> {
        self.windows
            .iter()
            .find(|(_, e)| e.window.toplevel().is_some_and(|t| t.wl_surface() == surface))
            .map(|(id, _)| *id)
    }

    pub fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let id = WindowId(self.next_window);
        self.next_window += 1;
        let window = Window::new_wayland_window(surface);
        if let Some(o) = &self.output {
            use smithay::desktop::space::SpaceElement;
            window.output_enter(o, window.geometry());
        }
        self.windows.insert(
            id,
            WindowEntry {
                window,
                info: WindowInfo::default(),
                channel: None,
                presentation: Presentation::Focus,
                assigned: false,
                last_frame_ms: 0.0,
            },
        );
    }

    /// Route a window once its app_id and title are known (first commit).
    pub fn assign_window(&mut self, id: WindowId) {
        let now = self.now();
        let Some(entry) = self.windows.get(&id) else { return };
        let Some(toplevel) = entry.window.toplevel().cloned() else { return };
        let (app_id, title) = smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
            states
                .data_map
                .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                .map(|d| {
                    let d = d.lock().expect("not poisoned");
                    (d.app_id.clone().unwrap_or_default(), d.title.clone().unwrap_or_default())
                })
                .unwrap_or_default()
        });
        let parent = toplevel.parent().and_then(|p| self.window_id_for_surface(&p));
        let info = WindowInfo { app_id, title, parent };
        if self.cfg.windows.prompt_apps.iter().any(|g| neontv_proto::glob::glob_match(g, &info.app_id)) {
            let entry = self.windows.get_mut(&id).expect("present");
            entry.info = info.clone();
            entry.assigned = true;
            entry.presentation = Presentation::Overlay;
            self.prompts.push(id);
            tracing::info!(window = id.0, app_id = %info.app_id, "system prompt");
            self.ipc.emit("window.opened", serde_json::json!({"window": id.0, "app_id": info.app_id, "title": info.title, "channel": null, "prompt": true}));
            self.publish_toplevel(id);
            self.configure_window(id);
            self.update_focus();
            self.dirty = true;
            return;
        }
        let focused = self.grid.focused_channel().map(str::to_owned);
        let assignment = self.grid.channels.assign(id, &info, focused.as_deref());
        let entry = self.windows.get_mut(&id).expect("present");
        entry.info = info.clone();
        entry.assigned = true;
        match assignment {
            Some(a) => {
                entry.channel = Some(a.channel.clone());
                entry.presentation = a.presentation;
                tracing::info!(window = id.0, app_id = %info.app_id, channel = %a.channel, presentation = ?a.presentation, "window routed");
                self.ipc.emit("window.opened", serde_json::json!({"window": id.0, "app_id": info.app_id, "title": info.title, "channel": a.channel, "created_channel": a.created}));
                self.publish_toplevel(id);
                // A new window of the focused channel (or of a channel that is
                // waiting for its app to start) takes focus.
                let opening = matches!(self.grid.view(), View::Focus(c) if *c == a.channel);
                if opening {
                    self.grid.channels.raise(id);
                }
            }
            None => {
                // Nowhere to put it: float over whatever is focused.
                entry.presentation = Presentation::Overlay;
                match focused.as_deref() {
                    Some(f) if self.grid.channels.attach_overlay(id, f) => {
                        self.windows.get_mut(&id).expect("present").channel = Some(f.to_owned());
                        tracing::info!(
                            window = id.0,
                            channel = f,
                            "no channel slot for this window; showing it over the focused channel"
                        );
                    }
                    _ => tracing::warn!(
                        window = id.0,
                        "no channel slot for this window and no channel is open; free a slot or enable channels.auto_assign_windows"
                    ),
                }
            }
        }
        self.configure_window(id);
        let _ = now;
        self.update_focus();
        self.dirty = true;
    }

    pub fn remove_toplevel(&mut self, surface: &ToplevelSurface) {
        let Some(id) = self.window_id_for_surface(surface.wl_surface()) else { return };
        self.windows.remove(&id);
        self.retire_toplevel(id);
        self.prompts.retain(|p| *p != id);
        if let Some(r) = self.grid.channels.remove_window(id) {
            self.ipc.emit(
                "window.closed",
                serde_json::json!({"window": id.0, "channel": r.channel, "channel_removed": r.channel_removed}),
            );
            let focused_here = self.grid.focused_channel() == Some(r.channel.as_str());
            if focused_here && (r.channel_removed || (r.channel_empty && self.cfg.focus.return_to_grid_on_close)) {
                let now = self.now();
                self.grid.close(now);
                self.ipc.emit("channel.closed", serde_json::json!({"channel": r.channel}));
            }
        }
        self.update_focus();
        self.dirty = true;
    }

    /// Size and state for a window according to its presentation.
    pub fn configure_window(&mut self, id: WindowId) {
        let Some(entry) = self.windows.get(&id) else { return };
        let Some(toplevel) = entry.window.toplevel() else { return };
        let l = &self.grid.layout;
        let prompt = self.prompts.contains(&id);
        // A channel on an extended screen fills that screen.
        let on_screen: Option<Size<i32, Logical>> = entry
            .channel
            .as_deref()
            .and_then(|c| self.screen_of_channel(c))
            .map(|s| (s.rect.w.round() as i32, s.rect.h.round() as i32).into());
        let size: Option<Size<i32, Logical>> = match entry.presentation {
            // Prompts pick their own size.
            _ if prompt => None,
            Presentation::Focus if on_screen.is_some() => on_screen,
            Presentation::Focus => Some((l.focus_rect.w.round() as i32, l.focus_rect.h.round() as i32).into()),
            Presentation::Overlay if entry.info.parent.is_none() => {
                Some((l.overlay_rect.w.round() as i32, l.overlay_rect.h.round() as i32).into())
            }
            _ => None,
        };
        let focus_like = entry.presentation == Presentation::Focus;
        let deco = match self.cfg.windows.decorations {
            Decorations::Client => DecoMode::ClientSide,
            _ => DecoMode::ServerSide,
        };
        // Focused windows make room for NeonKeys.
        let size = match (size, self.keys_panel()) {
            (Some(mut sz), Some(panel))
                if self.cfg.keys.resize_windows && on_screen.is_none() && focus_like_now(entry) =>
            {
                let room = (panel.y - l.focus_rect.y).max(120.0) as i32;
                sz.h = sz.h.min(room);
                Some(sz)
            }
            (s, _) => s,
        };
        let bounds: Size<i32, Logical> =
            on_screen.unwrap_or_else(|| (l.focus_rect.w.round() as i32, l.focus_rect.h.round() as i32).into());
        toplevel.with_pending_state(|s| {
            s.size = size;
            s.bounds = Some(bounds);
            s.decoration_mode = Some(deco);
            for st in [
                xdg_toplevel::State::Maximized,
                xdg_toplevel::State::TiledLeft,
                xdg_toplevel::State::TiledRight,
                xdg_toplevel::State::TiledTop,
                xdg_toplevel::State::TiledBottom,
            ] {
                if focus_like {
                    s.states.set(st);
                } else {
                    s.states.unset(st);
                }
            }
        });
        // The screen it shows on: output enter/leave and the preferred
        // fractional scale follow it.
        let screen_out = entry.channel.as_deref().and_then(|c| self.screen_of_channel(c)).map(|s| s.output.clone());
        let target = screen_out.or_else(|| self.output.clone());
        if let Some(o) = target {
            use smithay::desktop::space::SpaceElement;
            for other in self.all_outputs().iter().filter(|x| **x != o) {
                entry.window.output_leave(other);
            }
            entry.window.output_enter(&o, entry.window.geometry());
            let scale = o.current_scale().fractional_scale();
            smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
                smithay::wayland::fractional_scale::with_fractional_scale(states, |fs| fs.set_preferred_scale(scale));
            });
        }
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        } else {
            toplevel.send_configure();
        }
    }

    pub fn configure_all(&mut self) {
        let ids: Vec<WindowId> = self.windows.iter().filter(|(_, e)| e.assigned).map(|(id, _)| *id).collect();
        for id in ids {
            self.configure_window(id);
        }
    }

    // ───────────────────────────── placement and focus ─────────────────────────────

    /// Fit a window of `geo` size into `target`, centred, keeping aspect.
    fn fit(geo: Size<i32, Logical>, target: Rect) -> (Rect, f64) {
        if geo.w <= 0 || geo.h <= 0 {
            return (target, 1.0);
        }
        let s = (target.w / f64::from(geo.w)).min(target.h / f64::from(geo.h));
        let w = f64::from(geo.w) * s;
        let h = f64::from(geo.h) * s;
        (Rect::new(target.x + (target.w - w) / 2.0, target.y + (target.h - h) / 2.0, w, h), s)
    }

    /// Where every visible window is drawn this frame, back to front.
    pub fn placements(&self, frame: &neontv_grid::Frame) -> Vec<Placed> {
        let mut out = Vec::new();
        let previews = self.cfg.grid.live_previews && self.cfg.shell.home != neontv_config::schema::HomeSurface::Tty;
        // Inset previews past the frame and its rounded corners.
        let frame_w = self.cfg.theme.frame.width.max(0.0) + 0.3 * self.cfg.theme.frame.radius.max(0.0);
        if frame.grid_opacity > 0.0 && previews {
            for t in &frame.tiles {
                let Some(ch) = t.channel.as_ref().and_then(|c| self.grid.channels.get(c)) else { continue };
                if ch.preview != neontv_config::schema::PreviewKind::Live {
                    continue;
                }
                let Some(main) = ch.main_window() else { continue };
                let Some(e) = self.windows.get(&main) else { continue };
                // The channel being zoomed is drawn by the focus layer instead.
                if frame.focus.as_ref().is_some_and(|f| f.channel == ch.id) {
                    continue;
                }
                let inner = t.rect.inset(frame_w, frame_w, frame_w, frame_w);
                let (rect, scale) = Self::fit(e.window.geometry().size, inner);
                out.push(Placed {
                    id: main,
                    rect,
                    scale,
                    alpha: frame.grid_opacity as f32,
                    live: false,
                    clip: Some(inner),
                });
            }
        }
        if let Some(f) = &frame.focus
            && let Some(ch) = self.grid.channels.get(&f.channel)
        {
            let open = f.progress >= 0.999 && matches!(self.grid.view(), View::Focus(_));
            if let Some(main) = ch.main_window().and_then(|m| self.windows.get(&m).map(|e| (m, e))) {
                let (id, e) = main;
                let geo = e.window.geometry().size;
                if open {
                    let fr = self.grid.layout.focus_rect;
                    // Native size, anchored at the focus rect (clients may
                    // lag a resize by a frame).
                    let rect = Rect::new(fr.x, fr.y, f64::from(geo.w), f64::from(geo.h));
                    out.push(Placed { id, rect, scale: 1.0, alpha: 1.0, live: true, clip: Some(fr) });
                } else {
                    let (rect, scale) = Self::fit(geo, f.rect);
                    out.push(Placed { id, rect, scale, alpha: 1.0, live: false, clip: Some(f.rect) });
                }
            }
            if open {
                let area = self.grid.layout.overlay_rect;
                let focus = self.grid.layout.focus_rect;
                for id in &ch.overlays {
                    let Some(e) = self.windows.get(id) else { continue };
                    let geo = e.window.geometry().size;
                    let base = if e.info.parent.is_some() { focus } else { area };
                    let rect = Rect::new(
                        base.x + (base.w - f64::from(geo.w)) / 2.0,
                        base.y + (base.h - f64::from(geo.h)) / 2.0,
                        f64::from(geo.w),
                        f64::from(geo.h),
                    );
                    out.push(Placed { id: *id, rect, scale: 1.0, alpha: 1.0, live: true, clip: None });
                }
            }
        }
        out
    }

    /// Topmost interactive surface under a point, with the surface origin.
    pub fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        if self.locked() {
            // Lock surfaces cover their output; nothing else gets input.
            if let Some(scr) = self.screen_at(pos)
                && let Some(s) = self.lock_surface_for(&scr.output)
            {
                return Some((s, Point::from((scr.rect.x, scr.rect.y))));
            }
            return self.lock_surface().map(|s| (s, Point::from((0.0, 0.0))));
        }
        if self.keys_panel().is_some_and(|p| p.contains(neontv_grid::Point::new(pos.x, pos.y))) {
            return None;
        }
        if let Some(id) = self.prompts.last() {
            // A prompt is modal: only it gets the pointer.
            let p = self.prompt_placed(*id)?;
            let e = self.windows.get(&p.id)?;
            let origin = Point::<f64, Logical>::from((p.rect.x, p.rect.y)) - e.window.geometry().loc.to_f64();
            return e
                .window
                .surface_under(pos - origin, WindowSurfaceType::ALL)
                .map(|(s, sp)| (s, sp.to_f64() + origin));
        }
        if let Some(scr) = self.screen_at(pos) {
            return self.screen_surface_under(scr, pos);
        }
        let output = self.output.as_ref()?;
        let map = layer_map_for_output(output);
        for layer in [WlrLayer::Overlay, WlrLayer::Top] {
            if let Some(l) = map.layer_under(layer, pos) {
                let geo = map.layer_geometry(l).unwrap_or_default();
                if let Some((s, p)) = l.surface_under(pos - geo.loc.to_f64(), WindowSurfaceType::ALL) {
                    return Some((s, (p + geo.loc).to_f64()));
                }
            }
        }
        let frame = self.grid.frame(self.now());
        for p in self.placements(&frame).iter().rev().filter(|p| p.live) {
            let Some(e) = self.windows.get(&p.id) else { continue };
            let geo_loc = e.window.geometry().loc;
            let origin = Point::<f64, Logical>::from((p.rect.x, p.rect.y)) - geo_loc.to_f64();
            if let Some((s, sp)) = e.window.surface_under(pos - origin, WindowSurfaceType::ALL) {
                return Some((s, sp.to_f64() + origin));
            }
        }
        for layer in [WlrLayer::Bottom, WlrLayer::Background] {
            if let Some(l) = map.layer_under(layer, pos) {
                let geo = map.layer_geometry(l).unwrap_or_default();
                if let Some((s, p)) = l.surface_under(pos - geo.loc.to_f64(), WindowSurfaceType::ALL) {
                    return Some((s, (p + geo.loc).to_f64()));
                }
            }
        }
        None
    }

    /// What is under `pos` on an extended screen: its layer surfaces and
    /// its channel's windows, topmost first.
    fn screen_surface_under(
        &self,
        scr: &crate::outputs::Screen,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let base = Point::<f64, Logical>::from((scr.rect.x, scr.rect.y));
        let local = pos - base;
        let map = layer_map_for_output(&scr.output);
        let layer_hit = |layers: &[WlrLayer]| {
            layers.iter().find_map(|layer| {
                let l = map.layer_under(*layer, local)?;
                let geo = map.layer_geometry(l).unwrap_or_default();
                l.surface_under(local - geo.loc.to_f64(), WindowSurfaceType::ALL)
                    .map(|(s, p)| (s, (p + geo.loc).to_f64() + base))
            })
        };
        if let Some(hit) = layer_hit(&[WlrLayer::Overlay, WlrLayer::Top]) {
            return Some(hit);
        }
        if let Some(ch) = scr.channel.as_deref().and_then(|c| self.grid.channels.get(c)) {
            for id in ch.overlays.iter().rev().chain(ch.windows.iter().rev()) {
                let Some(e) = self.windows.get(id) else { continue };
                let origin = base - e.window.geometry().loc.to_f64();
                if let Some((s, sp)) = e.window.surface_under(pos - origin, WindowSurfaceType::ALL) {
                    return Some((s, sp.to_f64() + origin));
                }
            }
        }
        layer_hit(&[WlrLayer::Bottom, WlrLayer::Background])
    }

    /// The window that should have keyboard focus.
    fn wanted_focus(&self) -> Option<WlSurface> {
        if self.locked() {
            return self.lock_surface();
        }
        if let Some(id) = self.prompts.last() {
            return self.windows.get(id)?.window.toplevel().map(|t| t.wl_surface().clone());
        }
        // On an extended screen: its exclusive layers, then its channel.
        if let Some(scr) = self.active_screen.as_deref().and_then(|n| self.screens.iter().find(|s| s.name == n)) {
            let map = layer_map_for_output(&scr.output);
            for layer in [WlrLayer::Overlay, WlrLayer::Top] {
                if let Some(l) = map
                    .layers_on(layer)
                    .find(|l| l.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive)
                {
                    return Some(l.wl_surface().clone());
                }
            }
            if let Some(ch) = scr.channel.as_deref().and_then(|c| self.grid.channels.get(c))
                && let Some(id) = ch.overlays.last().or(ch.windows.last())
            {
                return self.windows.get(id)?.window.toplevel().map(|t| t.wl_surface().clone());
            }
        }
        if let Some(output) = &self.output {
            let map = layer_map_for_output(output);
            for layer in [WlrLayer::Overlay, WlrLayer::Top] {
                if let Some(l) = map
                    .layers_on(layer)
                    .find(|l| l.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive)
                {
                    return Some(l.wl_surface().clone());
                }
            }
        }
        let View::Focus(ch) = self.grid.view() else { return None };
        if self.grid.zooming(self.now()) {
            return None;
        }
        let ch = self.grid.channels.get(ch)?;
        let id = ch.overlays.last().or(ch.windows.last())?;
        self.windows.get(id)?.window.toplevel().map(|t| t.wl_surface().clone())
    }

    /// Give keyboard focus and the activated state to the right window.
    pub fn update_focus(&mut self) {
        let wanted = self.wanted_focus();
        let keyboard = self.seat.get_keyboard().expect("keyboard");
        if keyboard.current_focus() != wanted {
            keyboard.set_focus(self, wanted.clone(), SERIAL_COUNTER.next_serial());
        }
        self.text_input_focus(wanted.as_ref());
        for e in self.windows.values() {
            let active = wanted.as_ref().is_some_and(|w| e.window.toplevel().is_some_and(|t| t.wl_surface() == w));
            if e.window.set_activated(active)
                && let Some(t) = e.window.toplevel()
                && t.is_initial_configure_sent()
            {
                t.send_pending_configure();
            }
        }
        // A pointer over a surface that is no longer live must lose focus.
        let pos = self.pointer_location;
        let under = self.surface_under(pos);
        let pointer = self.seat.get_pointer().expect("pointer");
        pointer.motion(
            self,
            under,
            &smithay::input::pointer::MotionEvent {
                location: pos,
                serial: SERIAL_COUNTER.next_serial(),
                time: self.now() as u32,
            },
        );
        pointer.frame(self);
    }

    // ───────────────────────────── channel actions ─────────────────────────────

    /// Open a channel: focus it, starting its program first if needed.
    pub fn open_channel(&mut self, id: &str) -> Result<(), String> {
        // A built-in channel (NeonBoard, or a default one left out of the
        // user's list) opens with a tile of its own while it runs.
        if self.grid.channels.get(id).is_none()
            && let Some(spec) = neontv_config::schema::builtin_channels()
                .into_iter()
                .chain(neontv_config::Config::default().channels.pinned)
                .find(|s| s.id == id)
            && !self.grid.channels.add_transient(&spec)
        {
            return Err(format!("no free slot for channel {id:?}"));
        }
        let ch = self.grid.channels.get(id).ok_or_else(|| format!("no channel {id:?}"))?.clone();
        if ch.windows.is_empty()
            && !ch.exec.is_empty()
            && let Err(e) = self.spawn(&ch.exec)
        {
            tracing::warn!("cannot start {:?} for channel {id}: {e}", ch.exec);
        }
        // A channel living on an extended screen opens there: the pointer
        // and the keyboard go to that screen.
        if let Some(scr) = self.screen_of_channel(id).cloned() {
            let centre: Point<f64, Logical> = (scr.rect.x + scr.rect.w / 2.0, scr.rect.y + scr.rect.h / 2.0).into();
            self.active_screen = Some(scr.name.clone());
            self.pointer_motion_to(centre, self.now() as u32);
            self.ipc.emit("channel.opened", serde_json::json!({"channel": id, "kind": ch.kind, "screen": scr.name}));
            self.update_focus();
            self.dirty = true;
            return Ok(());
        }
        let now = self.now();
        self.grid.open(id, now);
        // Focus windows get the focus-mode size.
        for w in ch.windows {
            self.configure_window(w);
        }
        self.ipc.emit("channel.opened", serde_json::json!({"channel": id, "kind": ch.kind}));
        self.update_focus();
        self.dirty = true;
        Ok(())
    }

    /// Show a channel's preview card (or open it straight away when it
    /// lives on an extended screen).
    pub fn preview_channel(&mut self, id: &str) -> Result<(), String> {
        let ch = self.grid.channels.get(id).ok_or_else(|| format!("no channel {id:?}"))?.clone();
        if self.screen_of_channel(id).is_some() {
            return self.open_channel(id);
        }
        let now = self.now();
        self.grid.preview(id, now);
        self.ipc.emit(
            "channel.preview",
            serde_json::json!({"channel": id, "kind": ch.kind, "title": ch.title, "jingle": self.jingle_of(id)}),
        );
        self.update_focus();
        self.dirty = true;
        Ok(())
    }

    /// The jingle configured for a channel (empty: generated).
    pub fn jingle_of(&self, id: &str) -> String {
        self.cfg.channels.pinned.iter().find(|c| c.id == id).map(|c| c.jingle.clone()).unwrap_or_default()
    }

    pub fn close_channel(&mut self) {
        let now = self.now();
        if let Some(c) = self.grid.focused_channel().map(str::to_owned) {
            self.grid.close(now);
            self.ipc.emit("channel.closed", serde_json::json!({"channel": c}));
        } else if let Some(c) = self.grid.previewed_channel().map(str::to_owned) {
            self.grid.close(now);
            self.ipc.emit("channel.closed", serde_json::json!({"channel": c, "preview": true}));
        }
        self.update_focus();
        self.dirty = true;
    }

    /// The "home" action: back to the grid, or the Store in store mode.
    pub fn go_home(&mut self) {
        match self.cfg.shell.home {
            neontv_config::schema::HomeSurface::Store => {
                let store = self
                    .grid
                    .channels
                    .iter()
                    .find(|c| c.kind == neontv_config::schema::ChannelKind::Store)
                    .map(|c| c.id.clone());
                match store {
                    Some(s) => {
                        let _ = self.open_channel(&s);
                    }
                    None => self.close_channel(),
                }
            }
            _ => self.close_channel(),
        }
    }

    /// Start xwayland-satellite on a free X display, if enabled and installed.
    pub fn start_xwayland(&mut self) {
        if self.cfg.session.xwayland == neontv_config::schema::XwaylandMode::Off {
            return;
        }
        let command = self.cfg.session.xwayland_command.clone();
        let Some((prog, args)) = command.split_first() else { return };
        let found = if prog.contains('/') {
            std::path::Path::new(prog).is_file()
        } else {
            std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(prog).is_file()))
        };
        if !found {
            tracing::info!("{prog} not found; X11 applications are unavailable");
            return;
        }
        let Some(n) = (0..64).find(|n| {
            !std::path::Path::new(&format!("/tmp/.X11-unix/X{n}")).exists()
                && !std::path::Path::new(&format!("/tmp/.X{n}-lock")).exists()
        }) else {
            tracing::warn!("no free X display");
            return;
        };
        let mut argv = vec![prog.clone()];
        argv.extend(args.iter().cloned());
        argv.push(format!(":{n}"));
        match self.spawn(&argv) {
            Ok(_) => {
                self.xwayland_display = Some(n);
                tracing::info!("X11 applications use DISPLAY=:{n}");
            }
            Err(e) => tracing::warn!("cannot start {prog}: {e}"),
        }
    }

    /// Start a program in the session with the right environment.
    pub fn spawn(&mut self, argv: &[String]) -> std::io::Result<u32> {
        let mut child = self.spawn_child(argv, false)?;
        let pid = child.id();
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        tracing::info!(pid, ?argv, "spawned");
        Ok(pid)
    }

    /// Start a program in the session environment. A `service` keeps its
    /// stderr (the session log) and is terminated if the compositor dies;
    /// other programs' output is discarded. The caller reaps the child.
    pub fn spawn_child(&mut self, argv: &[String], service: bool) -> std::io::Result<std::process::Child> {
        use std::os::unix::process::CommandExt;
        let (prog, args) =
            argv.split_first().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty command"))?;
        let mut cmd = std::process::Command::new(prog);
        cmd.args(args)
            .envs(self.cfg.input.ime.env())
            .envs(&self.cfg.session.env)
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(if service { std::process::Stdio::inherit() } else { std::process::Stdio::null() })
            .process_group(0);
        if service {
            // SAFETY: prctl is async-signal-safe and touches no shared state.
            unsafe {
                cmd.pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                    Ok(())
                });
            }
        }
        if let Some(n) = self.xwayland_display {
            cmd.env("DISPLAY", format!(":{n}"));
        }
        if let Some(path) = self.ipc.socket_path() {
            cmd.env("NEONTV_SOCKET", path);
        }
        cmd.spawn()
    }
}

/// A window shown in focus presentation.
fn focus_like_now(e: &WindowEntry) -> bool {
    e.presentation == Presentation::Focus
}
