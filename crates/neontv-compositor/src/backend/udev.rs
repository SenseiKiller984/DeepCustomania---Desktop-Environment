//! Real session backend: DRM/KMS output, libinput devices, libseat session.
//!
//! Phase 2 drives the first connected connector of the primary GPU (other
//! connectors stay dark); multi-output layouts come later.

use crate::backend::Backend;
use crate::render;
use crate::state::Neon;
use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::drm::compositor::{DrmCompositor, FrameFlags};
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::{DrmDevice, DrmDeviceFd, DrmEvent, DrmNode};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::input::InputEvent;
use smithay::backend::libinput::{LibinputInputBackend, LibinputSessionInterface};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::{ImportDma, ImportMemWl};
use smithay::backend::session::libseat::LibSeatSession;
use smithay::backend::session::{Event as SessionEvent, Session};
use smithay::backend::udev::{UdevBackend, UdevEvent, all_gpus, primary_gpu};
use smithay::output::{Mode as WlMode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::drm::control::{Device as ControlDevice, ModeTypeFlags, connector, crtc};
use smithay::reexports::input::{self as libinput, Libinput};
use smithay::reexports::rustix::fs::OFlags;
use smithay::utils::{DeviceFd, Transform};
use std::time::{Duration, Instant};

type GbmDrmCompositor = DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

struct OutputSurface {
    connector: connector::Handle,
    output: Output,
    compositor: GbmDrmCompositor,
    /// A frame is queued and waiting for vblank.
    pending: bool,
}

pub struct UdevData {
    pub session: LibSeatSession,
    libinput: Libinput,
    node: DrmNode,
    drm: DrmDevice,
    gbm: GbmDevice<DrmDeviceFd>,
    pub renderer: GlesRenderer,
    surface: Option<OutputSurface>,
    active: bool,
}

impl std::fmt::Debug for UdevData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UdevData").field("node", &self.node).field("active", &self.active).finish_non_exhaustive()
    }
}

/// Pick a connected connector and a free CRTC for it.
fn find_output(drm: &DrmDevice) -> Option<(connector::Info, crtc::Handle)> {
    let res = drm.resource_handles().ok()?;
    for conn in res.connectors() {
        let Ok(info) = drm.get_connector(*conn, true) else { continue };
        if info.state() != connector::State::Connected || info.modes().is_empty() {
            continue;
        }
        let crtc = info
            .encoders()
            .iter()
            .filter_map(|e| drm.get_encoder(*e).ok())
            .flat_map(|enc| res.filter_crtcs(enc.possible_crtcs()))
            .next();
        if let Some(crtc) = crtc {
            return Some((info, crtc));
        }
    }
    None
}

/// Apply `input.*` to a libinput device.
fn configure_device(dev: &mut libinput::Device, cfg: &neontv_config::Config) {
    use neontv_config::schema::{AccelProfile, ScrollMethod};
    let is_touchpad = dev.config_tap_finger_count() > 0;
    if is_touchpad {
        let t = &cfg.input.touchpad;
        let _ = dev.config_tap_set_enabled(t.tap_to_click);
        let _ = dev.config_scroll_set_natural_scroll_enabled(t.natural_scroll);
        let _ = dev.config_dwt_set_enabled(t.disable_while_typing);
        let _ = dev.config_accel_set_speed(t.speed);
        let method = match t.scroll_method {
            ScrollMethod::TwoFinger => libinput::ScrollMethod::TwoFinger,
            ScrollMethod::Edge => libinput::ScrollMethod::Edge,
            ScrollMethod::None => libinput::ScrollMethod::NoScroll,
        };
        let _ = dev.config_scroll_set_method(method);
    } else {
        let p = &cfg.input.pointer;
        let _ = dev.config_scroll_set_natural_scroll_enabled(p.natural_scroll);
        let _ = dev.config_accel_set_speed(p.speed);
        let profile = match p.accel_profile {
            AccelProfile::Flat => libinput::AccelProfile::Flat,
            AccelProfile::Adaptive => libinput::AccelProfile::Adaptive,
        };
        let _ = dev.config_accel_set_profile(profile);
    }
    let _ = dev.config_left_handed_set(cfg.input.pointer.left_handed);
}

pub fn init(neon: &mut Neon, handle: &LoopHandle<'static, Neon>) -> anyhow::Result<()> {
    let (session, notifier) = LibSeatSession::new()
        .map_err(|e| anyhow::anyhow!("cannot open a seat session (run from a TTY with seatd or logind): {e}"))?;
    let seat = session.seat();
    let path = primary_gpu(&seat)?
        .or_else(|| all_gpus(&seat).ok().and_then(|g| g.into_iter().next()))
        .ok_or_else(|| anyhow::anyhow!("no GPU found"))?;
    let node = DrmNode::from_path(&path)?;
    tracing::info!("using GPU {}", path.display());

    let mut session_handle = session.clone();
    let fd = session_handle
        .open(&path, OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK)
        .map_err(|e| anyhow::anyhow!("cannot open {}: {e}", path.display()))?;
    let fd = DrmDeviceFd::new(DeviceFd::from(fd));
    let (drm, drm_notifier) = DrmDevice::new(fd.clone(), true)?;
    let gbm = GbmDevice::new(fd)?;
    // SAFETY: the GBM device outlives the EGL display (both live in UdevData).
    let display = unsafe { EGLDisplay::new(gbm.clone())? };
    let context = EGLContext::new(&display)?;
    // SAFETY: the context is current only on this thread.
    let renderer = unsafe { GlesRenderer::new(context)? };

    neon.shm_state.update_formats(renderer.shm_formats());
    let formats = renderer.dmabuf_formats();
    let global = neon.dmabuf_state.create_global::<Neon>(&neon.display_handle, formats);
    neon.dmabuf_global = Some(global);

    // libinput.
    let mut libinput_ctx = Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
    libinput_ctx.udev_assign_seat(&seat).map_err(|()| anyhow::anyhow!("cannot assign libinput to seat {seat}"))?;
    let input_backend = LibinputInputBackend::new(libinput_ctx.clone());
    handle
        .insert_source(input_backend, |mut event, _, neon: &mut Neon| {
            if let InputEvent::DeviceAdded { device } = &mut event {
                configure_device(device, &neon.cfg);
            }
            neon.process_input_event(event);
        })
        .map_err(|e| anyhow::anyhow!("libinput source: {e}"))?;

    neon.backend = Backend::Udev(Box::new(UdevData {
        session,
        libinput: libinput_ctx,
        node,
        drm,
        gbm,
        renderer,
        surface: None,
        active: true,
    }));
    setup_output(neon);

    handle
        .insert_source(drm_notifier, |event, _, neon: &mut Neon| match event {
            DrmEvent::VBlank(_) => {
                if let Backend::Udev(data) = &mut neon.backend
                    && let Some(s) = &mut data.surface
                {
                    if let Err(e) = s.compositor.frame_submitted() {
                        tracing::warn!("frame_submitted: {e:?}");
                    }
                    s.pending = false;
                }
                if neon.dirty || neon.grid.animating(neon.now()) {
                    render(neon);
                }
            }
            DrmEvent::Error(e) => tracing::error!("DRM error: {e}"),
        })
        .map_err(|e| anyhow::anyhow!("drm source: {e}"))?;

    handle
        .insert_source(notifier, |event, _, neon: &mut Neon| {
            let Backend::Udev(data) = &mut neon.backend else { return };
            match event {
                SessionEvent::PauseSession => {
                    tracing::info!("session paused");
                    data.libinput.suspend();
                    data.drm.pause();
                    data.active = false;
                }
                SessionEvent::ActivateSession => {
                    tracing::info!("session resumed");
                    if let Err(e) = data.libinput.resume() {
                        tracing::warn!("libinput resume: {e:?}");
                    }
                    if let Err(e) = data.drm.activate(false) {
                        tracing::warn!("drm activate: {e}");
                    }
                    if let Some(s) = &mut data.surface {
                        let _ = s.compositor.reset_state();
                        s.pending = false;
                    }
                    data.active = true;
                    neon.dirty = true;
                }
            }
        })
        .map_err(|e| anyhow::anyhow!("session source: {e}"))?;

    // Hotplug: re-scan connectors when the GPU reports a change.
    let udev = UdevBackend::new(&seat)?;
    handle
        .insert_source(udev, move |event, _, neon: &mut Neon| {
            if let UdevEvent::Changed { device_id } = event {
                let ours = matches!(&neon.backend, Backend::Udev(d) if d.node.dev_id() == device_id);
                if ours {
                    tracing::info!("GPU connectors changed; re-scanning");
                    setup_output(neon);
                }
            }
        })
        .map_err(|e| anyhow::anyhow!("udev source: {e}"))?;

    // Ticks keep animations and frame callbacks going when no vblank is pending.
    handle
        .insert_source(Timer::immediate(), |_, _, neon: &mut Neon| {
            let idle =
                matches!(&neon.backend, Backend::Udev(d) if d.active && d.surface.as_ref().is_some_and(|s| !s.pending));
            if idle && (neon.dirty || neon.grid.animating(neon.now())) {
                render(neon);
            } else if let Some(o) = neon.output.clone() {
                render::send_frames(neon, &o);
            }
            TimeoutAction::ToDuration(Duration::from_millis(16))
        })
        .map_err(|e| anyhow::anyhow!("timer: {e}"))?;
    Ok(())
}

/// (Re)create the output on the first connected connector.
fn setup_output(neon: &mut Neon) {
    let scale_cfg = neon.cfg.display.default_scale;
    let Backend::Udev(data) = &mut neon.backend else { return };
    let found = find_output(&data.drm);
    if let (Some(s), Some((info, _))) = (&data.surface, &found)
        && s.connector == info.handle()
    {
        return; // still connected
    }
    data.surface = None;
    let Some((info, crtc)) = found else {
        tracing::warn!("no connected display");
        return;
    };
    let mode_idx = info.modes().iter().position(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED)).unwrap_or(0);
    let drm_mode = info.modes()[mode_idx];
    let wl_mode = WlMode::from(drm_mode);
    let name = format!("{}-{}", info.interface().as_str(), info.interface_id());
    let (pw, ph) = info.size().unwrap_or((0, 0));
    let output = Output::new(
        name.clone(),
        PhysicalProperties {
            size: (pw as i32, ph as i32).into(),
            subpixel: Subpixel::Unknown,
            make: "Unknown".into(),
            model: "Unknown".into(),
        },
    );
    let _global = output.create_global::<Neon>(&neon.display_handle);
    let scale = if scale_cfg > 0.0 { scale_cfg } else { 1.0 };
    output.change_current_state(
        Some(wl_mode),
        Some(Transform::Normal),
        Some(Scale::Fractional(scale)),
        Some((0, 0).into()),
    );
    output.set_preferred(wl_mode);

    let surface = match data.drm.create_surface(crtc, drm_mode, &[info.handle()]) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("cannot drive {name}: {e}");
            return;
        }
    };
    let allocator = GbmAllocator::new(data.gbm.clone(), GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT);
    let exporter = GbmFramebufferExporter::new(data.gbm.clone(), Some(data.node));
    let render_formats = data.renderer.egl_context().dmabuf_render_formats().clone();
    let compositor = match DrmCompositor::new(
        smithay::output::OutputModeSource::Auto(output.clone()),
        surface,
        None,
        allocator,
        exporter,
        [Fourcc::Argb8888, Fourcc::Xrgb8888],
        render_formats,
        data.drm.cursor_size(),
        Some(data.gbm.clone()),
    ) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("cannot create the DRM compositor for {name}: {e:?}");
            return;
        }
    };
    data.surface = Some(OutputSurface { connector: info.handle(), output: output.clone(), compositor, pending: false });
    let logical =
        ((f64::from(wl_mode.size.w) / scale).round() as i32, (f64::from(wl_mode.size.h) / scale).round() as i32);
    tracing::info!(
        "output {name} {}x{}@{:.2}Hz scale {scale}",
        wl_mode.size.w,
        wl_mode.size.h,
        f64::from(wl_mode.refresh) / 1000.0
    );
    neon.set_output(output, logical.into());
}

fn render(neon: &mut Neon) {
    let Backend::Udev(mut data) = std::mem::replace(&mut neon.backend, Backend::None) else { return };
    if !data.active {
        neon.backend = Backend::Udev(data);
        return;
    }
    let Some(mut surface) = data.surface.take() else {
        neon.backend = Backend::Udev(data);
        return;
    };
    let started = Instant::now();
    let now = neon.now();
    let scale = surface.output.current_scale().fractional_scale();
    let (elements, clear) = render::scene(neon, &mut data.renderer, scale, true);
    let mut queued = false;
    match surface.compositor.render_frame(&mut data.renderer, &elements, clear, FrameFlags::DEFAULT) {
        Ok(result) => {
            if !result.is_empty {
                match surface.compositor.queue_frame(()) {
                    Ok(()) => queued = true,
                    Err(e) => tracing::warn!("queue_frame: {e:?}"),
                }
            }
        }
        Err(e) => tracing::warn!("render_frame: {e:?}"),
    }
    drop(elements);
    surface.pending = queued;
    neon.dirty = false;
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    if let Some((fps, avg, max)) = neon.frame_stats.record(now, ms)
        && neon.cfg.telemetry.enabled
    {
        neon.ipc.emit("compositor.frame", serde_json::json!({"fps": fps, "avg_ms": avg, "max_ms": max}));
    }
    let output = surface.output.clone();
    data.surface = Some(surface);
    neon.backend = Backend::Udev(data);
    render::send_frames(neon, &output);
    neon.popups.cleanup();
    let _ = neon.display_handle.flush_clients();
}

impl UdevData {
    pub fn change_vt(&mut self, vt: i32) {
        if let Err(e) = self.session.change_vt(vt) {
            tracing::warn!("cannot switch to VT {vt}: {e}");
        }
    }

    pub fn import_dmabuf(&mut self, dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf) -> bool {
        self.renderer.import_dmabuf(dmabuf, None).is_ok()
    }
}
