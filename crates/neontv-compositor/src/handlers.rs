//! Wayland protocol handlers.

use crate::state::{ClientState, Neon};
use neontv_config::schema::Decorations;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::renderer::utils::on_commit_buffer_handler;
use smithay::desktop::{
    LayerSurface, PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy, WindowSurfaceType,
    find_popup_root_surface, get_popup_toplevel_coords, layer_map_for_output,
};
use smithay::input::pointer::Focus;
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecoMode;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::{wl_buffer, wl_seat, wl_surface::WlSurface};
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{Rectangle, Serial};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, get_parent, is_sync_subsurface, with_states,
};
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::selection::SelectionHandler;
use smithay::wayland::selection::data_device::{
    ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler, set_data_device_focus,
};
use smithay::wayland::selection::primary_selection::{
    PrimarySelectionHandler, PrimarySelectionState, set_primary_focus,
};
use smithay::wayland::shell::wlr_layer::{
    Layer, LayerSurface as WlrLayerSurface, LayerSurfaceData, WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState, XdgToplevelSurfaceData,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::{
    delegate_compositor, delegate_data_device, delegate_dmabuf, delegate_layer_shell, delegate_output,
    delegate_primary_selection, delegate_seat, delegate_shm, delegate_viewporter, delegate_xdg_decoration,
    delegate_xdg_shell,
};

// ───────────────────────────── compositor / buffers ─────────────────────────────

impl CompositorHandler for Neon {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().expect("client data").compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        self.dirty = true;
        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some(id) = self.window_id_for_surface(&root) {
                let entry = self.windows.get(&id).expect("found");
                entry.window.on_commit();
                if root == *surface && !entry.assigned {
                    let initial_sent = with_states(surface, |s| {
                        s.data_map
                            .get::<XdgToplevelSurfaceData>()
                            .is_some_and(|d| d.lock().expect("not poisoned").initial_configure_sent)
                    });
                    if !initial_sent {
                        self.assign_window(id);
                    }
                }
            }
        }

        // Popups.
        self.popups.commit(surface);
        if let Some(PopupKind::Xdg(xdg)) = self.popups.find_popup(surface)
            && !xdg.is_initial_configure_sent()
        {
            let _ = xdg.send_configure();
        }

        // Layer surfaces (on whichever screen they are).
        for output in self.all_outputs() {
            let mut map = layer_map_for_output(&output);
            if map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL).is_some() {
                let initial_sent = with_states(surface, |s| {
                    s.data_map
                        .get::<LayerSurfaceData>()
                        .is_some_and(|d| d.lock().expect("not poisoned").initial_configure_sent)
                });
                map.arrange();
                if !initial_sent && let Some(layer) = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL) {
                    layer.layer_surface().send_configure();
                }
                drop(map);
                self.update_focus();
                break;
            }
        }
    }
}

impl BufferHandler for Neon {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for Neon {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

delegate_compositor!(Neon);
delegate_shm!(Neon);
delegate_viewporter!(Neon);

// ───────────────────────────── xdg-shell ─────────────────────────────

impl XdgShellHandler for Neon {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        Neon::new_toplevel(self, surface);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.remove_toplevel(&surface);
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        let Some(id) = self.window_id_for_surface(surface.wl_surface()) else { return };
        let title = with_states(surface.wl_surface(), |s| {
            s.data_map.get::<XdgToplevelSurfaceData>().and_then(|d| d.lock().expect("not poisoned").title.clone())
        })
        .unwrap_or_default();
        if let Some(e) = self.windows.get_mut(&id) {
            e.info.title = title.clone();
        }
        self.grid.channels.retitle(id, &title);
        self.publish_toplevel(id);
        self.dirty = true;
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
        });
        self.unconstrain_popup(&surface);
        if let Err(e) = self.popups.track_popup(PopupKind::Xdg(surface)) {
            tracing::warn!("cannot track popup: {e}");
        }
    }

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        // Menus get the keyboard and pointer until they close; clicking
        // outside dismisses them.
        let Some(seat) = Seat::<Self>::from_resource(&seat) else { return };
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else { return };
        let Ok(mut grab) = self.popups.grab_popup(root, kind, &seat, serial) else { return };
        if let Some(keyboard) = seat.get_keyboard() {
            if keyboard.is_grabbed()
                && !(keyboard.has_grab(serial) || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = seat.get_pointer() {
            if pointer.is_grabbed()
                && !(pointer.has_grab(serial)
                    || pointer.has_grab(grab.previous_serial().unwrap_or_else(|| grab.serial())))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        // Focus-mode windows are already maximised; acknowledge.
        if surface.is_initial_configure_sent() {
            surface.send_pending_configure();
        }
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _output: Option<WlOutput>) {
        if surface.is_initial_configure_sent() {
            surface.send_pending_configure();
        }
    }
}

impl Neon {
    fn unconstrain_popup(&self, popup: &PopupSurface) {
        let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(popup.clone())) else { return };
        let Some(id) = self.window_id_for_surface(&root) else { return };
        let Some(entry) = self.windows.get(&id) else { return };
        // Live windows are drawn at the focus rect (or centred as overlays);
        // constrain popups to the output around that origin.
        let fr = self.grid.layout.focus_rect;
        let geo = entry.window.geometry();
        let out = self.output_size();
        let mut target = Rectangle::new((0, 0).into(), out);
        target.loc -= (fr.x as i32, fr.y as i32).into();
        target.loc += geo.loc;
        target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}

delegate_xdg_shell!(Neon);

impl XdgDecorationHandler for Neon {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        let mode = self.decoration_mode();
        toplevel.with_pending_state(|s| s.decoration_mode = Some(mode));
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: DecoMode) {
        // NeonTV decides: channels are framed by the grid, so server-side
        // unless `windows.decorations = "client"`.
        let mode = self.decoration_mode();
        toplevel.with_pending_state(|s| s.decoration_mode = Some(mode));
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.request_mode(toplevel, DecoMode::ServerSide);
    }
}

impl Neon {
    pub fn decoration_mode(&self) -> DecoMode {
        match self.cfg.windows.decorations {
            Decorations::Client => DecoMode::ClientSide,
            Decorations::Server | Decorations::None => DecoMode::ServerSide,
        }
    }
}

delegate_xdg_decoration!(Neon);

// ───────────────────────────── layer shell ─────────────────────────────

impl WlrLayerShellHandler for Neon {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        wl_output: Option<WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        let output = wl_output.as_ref().and_then(Output::from_resource).or_else(|| self.output.clone());
        let Some(output) = output else {
            surface.send_close();
            return;
        };
        let mut map = layer_map_for_output(&output);
        if let Err(e) = map.map_layer(&LayerSurface::new(surface, namespace)) {
            tracing::warn!("cannot map layer surface: {e}");
        }
        self.dirty = true;
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        for output in self.all_outputs() {
            let mut map = layer_map_for_output(&output);
            let found = map.layers().find(|l| l.layer_surface() == &surface).cloned();
            if let Some(layer) = found {
                map.unmap_layer(&layer);
            }
        }
        self.update_focus();
        self.dirty = true;
    }
}

delegate_layer_shell!(Neon);

// ───────────────────────────── seat, selection, output ─────────────────────────────

impl SeatHandler for Neon {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Neon> {
        &mut self.seat_state
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: smithay::input::pointer::CursorImageStatus) {
        self.cursor_status = image;
        self.dirty = true;
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let dh = &self.display_handle;
        let client = focused.and_then(|s| dh.get_client(s.id()).ok());
        set_data_device_focus(dh, seat, client.clone());
        set_primary_focus(dh, seat, client);
    }
}

delegate_seat!(Neon);

impl SelectionHandler for Neon {
    /// The NeonClip copy a selection NeonTV owns serves.
    type SelectionUserData = u64;

    fn new_selection(
        &mut self,
        ty: smithay::wayland::selection::SelectionTarget,
        source: Option<smithay::wayland::selection::SelectionSource>,
        _seat: Seat<Self>,
    ) {
        // smithay stores the new source after this returns: read it then.
        let mimes = source.map(|s| s.mime_types());
        self.loop_handle.insert_idle(move |neon| neon.selection_set(ty, mimes));
    }

    fn send_selection(
        &mut self,
        _ty: smithay::wayland::selection::SelectionTarget,
        mime_type: String,
        fd: std::os::fd::OwnedFd,
        _seat: Seat<Self>,
        user_data: &u64,
    ) {
        self.selection_send(&mime_type, fd, *user_data);
    }
}

impl DataDeviceHandler for Neon {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for Neon {}
impl ServerDndGrabHandler for Neon {}

delegate_data_device!(Neon);

impl PrimarySelectionHandler for Neon {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}

delegate_primary_selection!(Neon);

impl OutputHandler for Neon {}
delegate_output!(Neon);

impl DmabufHandler for Neon {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(&mut self, _global: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        if self.backend.import_dmabuf(&dmabuf) {
            let _ = notifier.successful::<Neon>();
        } else {
            notifier.failed();
        }
    }
}

delegate_dmabuf!(Neon);
