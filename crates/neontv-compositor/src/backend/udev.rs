//! Real session backend: DRM/KMS outputs, libinput devices, libseat session.
//!
//! Every connected, enabled connector of the primary GPU gets a CRTC. The
//! primary screen (`display.primary`, else the first one found) carries the
//! shell; the others mirror it, scaled to fit with bars on the short sides.
//! Mode, scale and transform come from `display.outputs.<connector>`.

use crate::backend::Backend;
use crate::outputs;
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
use smithay::backend::renderer::gles::{GlesRenderbuffer, GlesRenderer};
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
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::utils::{DeviceFd, Transform};
use std::time::{Duration, Instant};

type GbmDrmCompositor = DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

struct OutputSurface {
    connector: connector::Handle,
    crtc: crtc::Handle,
    name: String,
    /// The mode index, transform and configured scale it was set up with.
    applied: (usize, Transform, f64),
    output: Output,
    global: GlobalId,
    compositor: GbmDrmCompositor,
    /// A frame is queued and waiting for vblank.
    pending: bool,
    /// The scene changed while a frame was queued: draw again on vblank.
    stale: bool,
}

pub struct UdevData {
    pub session: LibSeatSession,
    libinput: Libinput,
    /// Input devices, so setting changes reach them live.
    input_devices: Vec<libinput::Device>,
    node: DrmNode,
    drm: DrmDevice,
    gbm: GbmDevice<DrmDeviceFd>,
    pub renderer: GlesRenderer,
    surfaces: Vec<OutputSurface>,
    active: bool,
}

impl std::fmt::Debug for UdevData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UdevData").field("node", &self.node).field("active", &self.active).finish_non_exhaustive()
    }
}

/// Connected connectors with modes, by connector name.
fn connected(drm: &DrmDevice) -> Vec<(String, connector::Info)> {
    let Ok(res) = drm.resource_handles() else { return Vec::new() };
    res.connectors()
        .iter()
        .filter_map(|c| drm.get_connector(*c, true).ok())
        .filter(|i| i.state() == connector::State::Connected && !i.modes().is_empty())
        .map(|i| (format!("{}-{}", i.interface().as_str(), i.interface_id()), i))
        .collect()
}

/// A CRTC that can drive `info` and is not in `used`.
fn free_crtc(drm: &DrmDevice, info: &connector::Info, used: &[crtc::Handle]) -> Option<crtc::Handle> {
    let res = drm.resource_handles().ok()?;
    info.encoders()
        .iter()
        .filter_map(|e| drm.get_encoder(*e).ok())
        .flat_map(|enc| res.filter_crtcs(enc.possible_crtcs()))
        .find(|c| !used.contains(c))
}

/// The mode index, transform and scale `display.outputs.<name>` asks for.
fn wanted(info: &connector::Info, cfg: &neontv_config::schema::Display, name: &str) -> (usize, Transform, f64) {
    let oc = cfg.outputs.get(name);
    let modes: Vec<outputs::ModeInfo> = info
        .modes()
        .iter()
        .map(|m| {
            let wl = WlMode::from(*m);
            outputs::ModeInfo {
                w: wl.size.w as u32,
                h: wl.size.h as u32,
                refresh_mhz: wl.refresh.max(0) as u32,
                preferred: m.mode_type().contains(ModeTypeFlags::PREFERRED),
            }
        })
        .collect();
    let mode = outputs::pick_mode(&modes, oc.map_or("preferred", |c| c.mode.as_str())).unwrap_or(0);
    let transform = oc.map_or(Transform::Normal, |c| outputs::transform(c.transform));
    (mode, transform, outputs::scale(oc, cfg.default_scale))
}

/// Apply `input.*` to a libinput device.
fn configure_device(dev: &mut libinput::Device, cfg: &neontv_config::Config) {
    use neontv_config::schema::{AccelProfile, ClickMethod, ScrollMethod, TapButtons};
    // The custom curve is applied by the compositor on flat, unscaled motion.
    let accel = |dev: &mut libinput::Device, profile: AccelProfile, speed: f64| {
        let (p, s) = match profile {
            AccelProfile::Flat => (libinput::AccelProfile::Flat, speed),
            AccelProfile::Adaptive => (libinput::AccelProfile::Adaptive, speed),
            AccelProfile::Custom => (libinput::AccelProfile::Flat, 0.0),
        };
        let _ = dev.config_accel_set_profile(p);
        let _ = dev.config_accel_set_speed(s);
    };
    let is_touchpad = dev.config_tap_finger_count() > 0;
    if is_touchpad {
        let t = &cfg.input.touchpad;
        let _ = dev.config_tap_set_enabled(t.tap_to_click);
        let _ = dev.config_tap_set_button_map(match t.tap_buttons {
            TapButtons::LeftRightMiddle => libinput::TapButtonMap::LeftRightMiddle,
            TapButtons::LeftMiddleRight => libinput::TapButtonMap::LeftMiddleRight,
        });
        let _ = dev.config_tap_set_drag_enabled(t.tap_and_drag);
        let _ = dev.config_tap_set_drag_lock_enabled(t.drag_lock);
        let _ = dev.config_scroll_set_natural_scroll_enabled(t.natural_scroll);
        let _ = dev.config_dwt_set_enabled(t.disable_while_typing);
        let _ = dev.config_middle_emulation_set_enabled(t.middle_emulation);
        accel(dev, t.accel_profile, t.speed);
        let method = match t.scroll_method {
            ScrollMethod::TwoFinger => libinput::ScrollMethod::TwoFinger,
            ScrollMethod::Edge => libinput::ScrollMethod::Edge,
            ScrollMethod::None => libinput::ScrollMethod::NoScroll,
        };
        let _ = dev.config_scroll_set_method(method);
        match t.click_method {
            ClickMethod::Default => {
                if let Some(m) = dev.config_click_default_method() {
                    let _ = dev.config_click_set_method(m);
                }
            }
            ClickMethod::ButtonAreas => {
                let _ = dev.config_click_set_method(libinput::ClickMethod::ButtonAreas);
            }
            ClickMethod::Clickfinger => {
                let _ = dev.config_click_set_method(libinput::ClickMethod::Clickfinger);
            }
        }
        let mode = if t.disable_with_mouse {
            libinput::SendEventsMode::DISABLED_ON_EXTERNAL_MOUSE
        } else {
            libinput::SendEventsMode::ENABLED
        };
        let _ = dev.config_send_events_set_mode(mode);
    } else {
        let p = &cfg.input.pointer;
        let _ = dev.config_scroll_set_natural_scroll_enabled(p.natural_scroll);
        let _ = dev.config_middle_emulation_set_enabled(p.middle_emulation);
        accel(dev, p.accel_profile, p.speed);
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
    // Captures can go straight into clients' dmabufs on this device.
    let render_formats = renderer.egl_context().dmabuf_render_formats().clone();
    let mut caps: Vec<(Fourcc, Vec<u64>)> = Vec::new();
    for code in [Fourcc::Xrgb8888, Fourcc::Argb8888] {
        let mods: Vec<u64> = render_formats.iter().filter(|f| f.code == code).map(|f| u64::from(f.modifier)).collect();
        if !mods.is_empty() {
            caps.push((code, mods));
        }
    }
    neon.screencopy.dmabuf =
        (!caps.is_empty()).then(|| crate::screencopy::DmabufCaps { device: node.dev_id(), formats: caps });

    // libinput.
    let mut libinput_ctx = Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
    libinput_ctx.udev_assign_seat(&seat).map_err(|()| anyhow::anyhow!("cannot assign libinput to seat {seat}"))?;
    let input_backend = LibinputInputBackend::new(libinput_ctx.clone());
    handle
        .insert_source(input_backend, |mut event, _, neon: &mut Neon| {
            match &mut event {
                InputEvent::DeviceAdded { device } => {
                    configure_device(device, &neon.cfg);
                    if let Backend::Udev(u) = &mut neon.backend {
                        u.input_devices.push(device.clone());
                    }
                }
                InputEvent::DeviceRemoved { device } => {
                    if let Backend::Udev(u) = &mut neon.backend {
                        u.input_devices.retain(|d| d != &*device);
                    }
                }
                _ => {}
            }
            neon.process_input_event(event);
        })
        .map_err(|e| anyhow::anyhow!("libinput source: {e}"))?;

    neon.backend = Backend::Udev(Box::new(UdevData {
        session,
        libinput: libinput_ctx,
        input_devices: Vec::new(),
        node,
        drm,
        gbm,
        renderer,
        surfaces: Vec::new(),
        active: true,
    }));
    setup_outputs(neon);

    handle
        .insert_source(drm_notifier, |event, _, neon: &mut Neon| match event {
            DrmEvent::VBlank(crtc) => {
                let mut stale = false;
                if let Backend::Udev(data) = &mut neon.backend
                    && let Some(s) = data.surfaces.iter_mut().find(|s| s.crtc == crtc)
                {
                    if let Err(e) = s.compositor.frame_submitted() {
                        tracing::warn!("frame_submitted: {e:?}");
                    }
                    s.pending = false;
                    stale = std::mem::take(&mut s.stale);
                }
                if stale || render::needs_render(neon) {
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
                    for s in &mut data.surfaces {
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
                    setup_outputs(neon);
                }
            }
        })
        .map_err(|e| anyhow::anyhow!("udev source: {e}"))?;

    // Ticks keep animations and frame callbacks going when no vblank is pending.
    handle
        .insert_source(Timer::immediate(), |_, _, neon: &mut Neon| {
            let idle = matches!(&neon.backend, Backend::Udev(d) if d.active && d.surfaces.iter().any(|s| !s.pending));
            if idle && render::needs_render(neon) {
                render(neon);
            } else if let Some(o) = neon.output.clone() {
                render::send_frames(neon, &o);
            }
            TimeoutAction::ToDuration(Duration::from_millis(16))
        })
        .map_err(|e| anyhow::anyhow!("timer: {e}"))?;
    Ok(())
}

/// Apply `display.*` after a configuration change (DRM backend only).
pub fn reconfigure(neon: &mut Neon) {
    if matches!(neon.backend, Backend::Udev(_)) {
        setup_outputs(neon);
    }
}

/// Match the screens to the connected connectors and `display.*`: keep
/// what is unchanged, drop what went away or changed, light up the rest.
fn setup_outputs(neon: &mut Neon) {
    let cfg = neon.cfg.display.clone();
    let dh = neon.display_handle.clone();
    let Backend::Udev(data) = &mut neon.backend else { return };
    let found: Vec<(String, connector::Info)> = outputs::order(
        connected(&data.drm).into_iter().filter(|(n, _)| cfg.outputs.get(n).is_none_or(|o| o.enabled)).collect(),
        &cfg.primary,
    );

    data.surfaces.retain(|s| {
        let keep = found
            .iter()
            .any(|(n, info)| *n == s.name && info.handle() == s.connector && wanted(info, &cfg, n) == s.applied);
        if !keep {
            tracing::info!("output {} off", s.name);
            dh.remove_global::<Neon>(s.global.clone());
        }
        keep
    });

    for (name, info) in &found {
        if data.surfaces.iter().any(|s| s.name == *name) {
            continue;
        }
        let used: Vec<crtc::Handle> = data.surfaces.iter().map(|s| s.crtc).collect();
        let Some(crtc) = free_crtc(&data.drm, info, &used) else {
            tracing::warn!("no free CRTC for {name}");
            continue;
        };
        let applied @ (mode_idx, transform, scale) = wanted(info, &cfg, name);
        let drm_mode = info.modes()[mode_idx];
        let wl_mode = WlMode::from(drm_mode);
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
        let global = output.create_global::<Neon>(&dh);
        output.change_current_state(
            Some(wl_mode),
            Some(transform),
            Some(Scale::Fractional(scale)),
            Some((0, 0).into()),
        );
        for m in info.modes() {
            output.add_mode(WlMode::from(*m));
        }
        output.set_preferred(wl_mode);

        let surface = match data.drm.create_surface(crtc, drm_mode, &[info.handle()]) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("cannot drive {name}: {e}");
                dh.remove_global::<Neon>(global);
                continue;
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
                dh.remove_global::<Neon>(global);
                continue;
            }
        };
        tracing::info!(
            "output {name} {}x{}@{:.2}Hz {transform:?} scale {scale}",
            wl_mode.size.w,
            wl_mode.size.h,
            f64::from(wl_mode.refresh) / 1000.0
        );
        data.surfaces.push(OutputSurface {
            connector: info.handle(),
            crtc,
            name: name.clone(),
            applied,
            output,
            global,
            compositor,
            pending: false,
            stale: false,
        });
    }

    // Primary first, then as found.
    data.surfaces.sort_by_key(|s| found.iter().position(|(n, _)| *n == s.name));
    if data.surfaces.is_empty() {
        tracing::warn!("no connected display");
        return;
    }
    for s in &mut data.surfaces {
        let _ = s.compositor.reset_state();
        s.pending = false;
    }
    // Mirrors get the scale that fits the primary; extended screens their
    // positions (outputs::arrange).
    let ordered: Vec<Output> = data.surfaces.iter().map(|s| s.output.clone()).collect();
    let screens = outputs::arrange(&ordered, &cfg);
    neon.set_screens(screens);
    neon.dirty = true;
}

fn render(neon: &mut Neon) {
    let Backend::Udev(mut data) = std::mem::replace(&mut neon.backend, Backend::None) else { return };
    if !data.active || data.surfaces.is_empty() {
        neon.backend = Backend::Udev(data);
        return;
    }
    let started = Instant::now();
    let now = neon.now();
    let mut drawn = false;
    for i in 0..data.surfaces.len() {
        if data.surfaces[i].pending {
            data.surfaces[i].stale = true;
            continue;
        }
        let output = data.surfaces[i].output.clone();
        let (elements, clear) = crate::shader::shell(neon, &mut data.renderer, &output, true);
        let s = &mut data.surfaces[i];
        match s.compositor.render_frame(&mut data.renderer, &elements, clear, FrameFlags::DEFAULT) {
            Ok(result) => {
                if !result.is_empty {
                    match s.compositor.queue_frame(()) {
                        Ok(()) => s.pending = true,
                        Err(e) => tracing::warn!("queue_frame on {}: {e:?}", s.name),
                    }
                }
            }
            Err(e) => tracing::warn!("render_frame on {}: {e:?}", s.name),
        }
        drop(elements);
        let transform = output.current_transform();
        crate::screencopy::service::<_, GlesRenderbuffer>(neon, &mut data.renderer, &output, transform);
        drawn = true;
    }
    if drawn {
        neon.dirty = false;
        neon.frame_rendered();
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        if let Some((fps, avg, max)) = neon.frame_stats.record(now, ms)
            && neon.cfg.telemetry.enabled
        {
            neon.ipc.emit("compositor.frame", serde_json::json!({"fps": fps, "avg_ms": avg, "max_ms": max}));
        }
    }
    let outputs: Vec<Output> = data.surfaces.iter().map(|s| s.output.clone()).collect();
    neon.backend = Backend::Udev(data);
    // Windows live on the primary; layer surfaces on their own screen.
    if let Some(primary) = outputs.first() {
        render::send_frames(neon, primary);
    }
    for o in outputs.iter().skip(1) {
        render::send_layer_frames(neon, o);
    }
    neon.popups.cleanup();
    let _ = neon.display_handle.flush_clients();
}

impl UdevData {
    /// Apply `input.*` to every device again (after a settings change).
    pub fn reconfigure_input(&mut self, cfg: &neontv_config::Config) {
        for d in &mut self.input_devices {
            configure_device(d, cfg);
        }
    }

    /// Open an input device through the session (non-blocking).
    pub fn open_input(&mut self, path: &std::path::Path) -> Option<std::os::fd::OwnedFd> {
        self.session.open(path, OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK).ok()
    }

    /// Connected screens (enabled or not) with their modes.
    pub fn known_outputs(&self) -> Vec<crate::displays::KnownOutput> {
        connected(&self.drm)
            .into_iter()
            .map(|(name, info)| {
                let (w, h) = info.size().unwrap_or((0, 0));
                crate::displays::KnownOutput {
                    name,
                    make: String::new(),
                    model: String::new(),
                    physical_mm: (w as i32, h as i32),
                    modes: info
                        .modes()
                        .iter()
                        .map(|m| {
                            let wl = WlMode::from(*m);
                            (wl.size.w, wl.size.h, wl.refresh, m.mode_type().contains(ModeTypeFlags::PREFERRED))
                        })
                        .collect(),
                }
            })
            .collect()
    }

    fn crtc_of(&self, output: &Output) -> Option<crtc::Handle> {
        self.surfaces.iter().find(|s| &s.output == output).map(|s| s.crtc)
    }

    pub fn gamma_size(&self, output: &Output) -> Option<u32> {
        let crtc = self.crtc_of(output)?;
        self.drm.get_crtc(crtc).ok().map(|c| c.gamma_length())
    }

    /// Load gamma ramps (red, then green, then blue) into a screen's CRTC.
    pub fn set_gamma(&self, output: &Output, ramps: &[u16]) -> Result<(), String> {
        let crtc = self.crtc_of(output).ok_or("not a screen")?;
        let n = ramps.len() / 3;
        self.drm.set_gamma(crtc, &ramps[..n], &ramps[n..2 * n], &ramps[2 * n..3 * n]).map_err(|e| e.to_string())
    }

    pub fn change_vt(&mut self, vt: i32) {
        if let Err(e) = self.session.change_vt(vt) {
            tracing::warn!("cannot switch to VT {vt}: {e}");
        }
    }

    pub fn import_dmabuf(&mut self, dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf) -> bool {
        self.renderer.import_dmabuf(dmabuf, None).is_ok()
    }
}
