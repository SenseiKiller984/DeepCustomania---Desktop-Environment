//! Capturing the screen and windows:
//!
//! * `wlr-screencopy-unstable-v1` (grim, wf-recorder, OBS's wlrobs): whole
//!   screens or regions, into shm or dmabuf buffers;
//! * `ext-image-copy-capture-v1` with `ext-image-capture-source-v1`
//!   (xdg-desktop-portal backends, newer recorders): screens, and single
//!   windows picked from the foreign toplevel list;
//! * `compositor.screenshot` over IPC.
//!
//! All are served the same way on every backend: after a frame is drawn,
//! pending captures render the scene (or the window) once more, straight
//! into a client's dmabuf, or offscreen and read back into its shm
//! buffer. Requests that must not wait mark the scene dirty so the next
//! frame comes right away; the others wait for something to change.

use crate::render::ShellRenderer;
use crate::state::Neon;
use neontv_grid::WindowId;
use neontv_ipc::proto::{Id, RpcError, code};
use serde_json::json;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Buffer, Fourcc};
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::utils::{Relocate, RelocateRenderElement};
use smithay::backend::renderer::element::{AsRenderElements, RenderElement};
use smithay::backend::renderer::{Bind, Color32F, ExportMem, ImportAll, Offscreen, Renderer};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::ext::image_capture_source::v1::server::{
    ext_foreign_toplevel_image_capture_source_manager_v1::{self, ExtForeignToplevelImageCaptureSourceManagerV1},
    ext_image_capture_source_v1::{self, ExtImageCaptureSourceV1},
    ext_output_image_capture_source_manager_v1::{self, ExtOutputImageCaptureSourceManagerV1},
};
use smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::{
    ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_output, wl_shm};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::GlobalId,
};
use smithay::utils::{Physical, Point, Rectangle, Scale, Size, Transform};
use smithay::wayland::shm::{with_buffer_contents, with_buffer_contents_mut};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// A pending `compositor.screenshot`.
#[derive(Debug)]
pub struct ScreenshotRequest {
    pub path: PathBuf,
    pub cursor: bool,
    /// The screen to capture (default: the primary).
    pub output: Option<String>,
    pub reply: Option<Id>,
}

/// What is captured.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Output(Output),
    Window(WindowId),
}

impl Source {
    fn key(&self) -> String {
        match self {
            Source::Output(o) => format!("output:{}", o.name()),
            Source::Window(id) => format!("window:{}", id.0),
        }
    }
}

/// dmabuf capture support, set by backends that render with a GPU device.
#[derive(Clone, Debug)]
pub struct DmabufCaps {
    /// `dev_t` of the render device.
    pub device: u64,
    /// Formats with their modifiers.
    pub formats: Vec<(Fourcc, Vec<u64>)>,
}

/// Who receives a capture.
#[derive(Debug)]
enum Target {
    Wlr(ZwlrScreencopyFrameV1),
    Ext(ExtImageCopyCaptureFrameV1),
}

impl Target {
    fn alive(&self) -> bool {
        match self {
            Target::Wlr(f) => f.is_alive(),
            Target::Ext(f) => f.is_alive(),
        }
    }

    fn fail(&self, stopped: bool) {
        match self {
            Target::Wlr(f) => f.failed(),
            Target::Ext(f) => f.failed(if stopped {
                ext_image_copy_capture_frame_v1::FailureReason::Stopped
            } else {
                ext_image_copy_capture_frame_v1::FailureReason::Unknown
            }),
        }
    }
}

/// A capture waiting for the next frame.
#[derive(Debug)]
struct Copy {
    target: Target,
    source: Source,
    buffer: WlBuffer,
    /// Area of the source in its buffer orientation (screens: after the
    /// output transform is undone).
    region: Rectangle<i32, Physical>,
    cursor: bool,
    /// Waits for new content instead of forcing a frame.
    wait: bool,
    transform: Transform,
}

#[derive(Debug)]
pub struct Screencopy {
    _globals: Vec<GlobalId>,
    copies: Vec<Copy>,
    sessions: Vec<ExtImageCopyCaptureSessionV1>,
    pub screenshots: Vec<ScreenshotRequest>,
    pub dmabuf: Option<DmabufCaps>,
}

impl Screencopy {
    pub fn new(dh: &DisplayHandle) -> Self {
        Self {
            _globals: vec![
                dh.create_global::<Neon, ZwlrScreencopyManagerV1, _>(3, ()),
                dh.create_global::<Neon, ExtImageCopyCaptureManagerV1, _>(1, ()),
                dh.create_global::<Neon, ExtOutputImageCaptureSourceManagerV1, _>(1, ()),
                dh.create_global::<Neon, ExtForeignToplevelImageCaptureSourceManagerV1, _>(1, ()),
            ],
            copies: Vec::new(),
            sessions: Vec::new(),
            screenshots: Vec::new(),
            dmabuf: None,
        }
    }

    /// Something to capture after the next frame.
    pub fn pending(&self) -> bool {
        !self.copies.is_empty() || !self.screenshots.is_empty()
    }

    /// Captures that should force a frame now.
    pub fn urgent(&self) -> bool {
        !self.screenshots.is_empty() || self.copies.iter().any(|c| !c.wait)
    }
}

/// The physical pixel size of an output's current mode, after its transform.
fn output_size(output: &Output) -> Size<i32, Physical> {
    let mode = output.current_mode().map_or((0, 0).into(), |m| m.size);
    output.current_transform().transform_size(mode)
}

/// A window's capture size (its geometry at its screen's scale) and scale.
fn window_size(neon: &Neon, id: WindowId) -> Option<(Size<i32, Physical>, f64)> {
    let e = neon.windows.get(&id)?;
    let scale = e
        .channel
        .as_deref()
        .and_then(|c| neon.screen_of_channel(c))
        .map(|s| &s.output)
        .or(neon.output.as_ref())
        .map_or(1.0, |o| o.current_scale().fractional_scale());
    let g = e.window.geometry().size;
    let size: Size<i32, Physical> =
        ((f64::from(g.w) * scale).ceil() as i32, (f64::from(g.h) * scale).ceil() as i32).into();
    (size.w > 0 && size.h > 0).then_some((size, scale))
}

/// Buffer size and transform for a whole source, if it exists.
fn source_constraints(neon: &Neon, source: &Source) -> Option<(Size<i32, Physical>, Transform)> {
    match source {
        Source::Output(o) => neon
            .all_outputs()
            .contains(o)
            .then(|| (o.current_mode().map_or((0, 0).into(), |m| m.size), o.current_transform())),
        Source::Window(id) => window_size(neon, *id).map(|(s, _)| (s, Transform::Normal)),
    }
}

/// A client buffer for a capture.
enum Buf<'a> {
    Shm,
    Dma(&'a Dmabuf),
}

/// Check a client buffer against the size and the formats offered.
fn check_buffer<'a>(buffer: &'a WlBuffer, size: Size<i32, Physical>, caps: Option<&DmabufCaps>) -> Result<Buf<'a>, ()> {
    if let Ok(r) = with_buffer_contents(buffer, |_, len, b| {
        let ok = matches!(b.format, wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888)
            && b.width == size.w
            && b.height == size.h
            && b.stride >= size.w * 4
            && b.offset >= 0
            && (b.offset as usize) + (b.stride as usize) * (b.height as usize) <= len;
        ok.then_some(b.format)
    }) {
        return r.map(|_| Buf::Shm).ok_or(());
    }
    let dma = smithay::wayland::dmabuf::get_dmabuf(buffer).map_err(|_| ())?;
    let fits = dma.size().w == size.w
        && dma.size().h == size.h
        && caps.is_some_and(|c| c.formats.iter().any(|(f, _)| *f == dma.format().code));
    if fits { Ok(Buf::Dma(dma)) } else { Err(()) }
}

// ───────────────────────────── wlr-screencopy ─────────────────────────────

/// A wlr frame object's fixed parameters.
#[derive(Debug)]
pub struct FrameData {
    output: Option<Output>,
    /// What the client sees, in output pixels after the output's
    /// transform, clamped to the output.
    region: Rectangle<i32, Physical>,
    /// The buffer size announced (the region in the output's buffer
    /// orientation: rotated outputs swap width and height).
    size: Size<i32, Physical>,
    cursor: bool,
    used: AtomicBool,
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for Neon {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for Neon {
    fn request(
        neon: &mut Self,
        _: &Client,
        _: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let (frame, cursor, output, logical) = match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput { frame, overlay_cursor, output } => {
                (frame, overlay_cursor != 0, output, None)
            }
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => (frame, overlay_cursor != 0, output, Some((x, y, width, height))),
            _ => return,
        };
        let output = Output::from_resource(&output);
        let region = output.as_ref().map_or_else(Rectangle::default, |o| {
            let full = Rectangle::from_size(output_size(o));
            match logical {
                None => full,
                Some((x, y, w, h)) => {
                    let s = o.current_scale().fractional_scale();
                    let px = |v: i32| (f64::from(v) * s).round() as i32;
                    let (x0, y0) = (px(x), px(y));
                    let r = Rectangle::new((x0, y0).into(), (px(x + w) - x0, px(y + h) - y0).into());
                    r.intersection(full).unwrap_or_default()
                }
            }
        });
        let size = output.as_ref().map_or(region.size, |o| o.current_transform().invert().transform_size(region.size));
        let frame = data_init.init(frame, FrameData { output, region, size, cursor, used: AtomicBool::new(false) });
        let data = frame.data::<FrameData>().expect("frame data");
        if data.output.is_none() || region.is_empty() {
            frame.failed();
            return;
        }
        let (w, h) = (size.w as u32, size.h as u32);
        frame.buffer(wl_shm::Format::Xrgb8888, w, h, w * 4);
        if frame.version() >= 3 {
            if let Some(caps) = &neon.screencopy.dmabuf {
                for (f, _) in &caps.formats {
                    frame.linux_dmabuf(*f as u32, w, h);
                }
            }
            frame.buffer_done();
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, FrameData> for Neon {
    fn request(
        neon: &mut Self,
        _: &Client,
        frame: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        data: &FrameData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let (buffer, wait) = match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => (buffer, false),
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => (buffer, true),
            _ => return,
        };
        if data.used.swap(true, Ordering::SeqCst) {
            frame.post_error(zwlr_screencopy_frame_v1::Error::AlreadyUsed, "frame already used");
            return;
        }
        let Some(output) = data.output.clone() else { return };
        if check_buffer(&buffer, data.size, neon.screencopy.dmabuf.as_ref()).is_err() {
            frame.post_error(zwlr_screencopy_frame_v1::Error::InvalidBuffer, "buffer does not match");
            return;
        }
        let transform = output.current_transform();
        // The region in the buffer's orientation.
        let region = transform.invert().transform_rect_in(data.region, &output_size(&output));
        neon.screencopy.copies.push(Copy {
            target: Target::Wlr(frame.clone()),
            source: Source::Output(output),
            buffer,
            region,
            cursor: data.cursor,
            wait,
            transform,
        });
        if !wait {
            neon.dirty = true;
        }
    }

    fn destroyed(neon: &mut Self, _: ClientId, frame: &ZwlrScreencopyFrameV1, _: &FrameData) {
        neon.screencopy.copies.retain(|c| !matches!(&c.target, Target::Wlr(f) if f == frame));
    }
}

// ───────────────────────────── ext capture sources ─────────────────────────────

impl GlobalDispatch<ExtOutputImageCaptureSourceManagerV1, ()> for Neon {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ExtOutputImageCaptureSourceManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for Neon {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ExtOutputImageCaptureSourceManagerV1,
        request: ext_output_image_capture_source_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_output_image_capture_source_manager_v1::Request::CreateSource { source, output } = request {
            data_init.init(source, Output::from_resource(&output).map(Source::Output));
        }
    }
}

impl GlobalDispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for Neon {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ExtForeignToplevelImageCaptureSourceManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for Neon {
    fn request(
        neon: &mut Self,
        _: &Client,
        _: &ExtForeignToplevelImageCaptureSourceManagerV1,
        request: ext_foreign_toplevel_image_capture_source_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_foreign_toplevel_image_capture_source_manager_v1::Request::CreateSource { source, toplevel_handle } =
            request
        {
            let id = smithay::wayland::foreign_toplevel_list::ForeignToplevelHandle::from_resource(&toplevel_handle)
                .and_then(|h| {
                    let ident = h.identifier();
                    neon.protocols.toplevel_handles.iter().find(|(_, x)| x.identifier() == ident).map(|(id, _)| *id)
                });
            data_init.init(source, id.map(Source::Window));
        }
    }
}

impl Dispatch<ExtImageCaptureSourceV1, Option<Source>> for Neon {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ExtImageCaptureSourceV1,
        _: ext_image_capture_source_v1::Request,
        _: &Option<Source>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

// ───────────────────────────── ext-image-copy-capture ─────────────────────────────

/// A capture session.
#[derive(Debug)]
pub struct SessionData {
    source: Option<Source>,
    cursor: bool,
    /// The buffer size last announced.
    size: Mutex<Option<Size<i32, Physical>>>,
    captured_once: AtomicBool,
    stopped: AtomicBool,
    /// A frame exists (only one at a time).
    frame: Mutex<Option<ExtImageCopyCaptureFrameV1>>,
}

/// A frame of a session.
#[derive(Debug)]
pub struct ExtFrameData {
    session: ExtImageCopyCaptureSessionV1,
    buffer: Mutex<Option<WlBuffer>>,
    captured: AtomicBool,
}

impl GlobalDispatch<ExtImageCopyCaptureManagerV1, ()> for Neon {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ExtImageCopyCaptureManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

/// Announce a session's buffer constraints (or that it stopped).
fn send_constraints(neon: &Neon, session: &ExtImageCopyCaptureSessionV1) {
    let Some(data) = session.data::<SessionData>() else { return };
    if data.stopped.load(Ordering::SeqCst) {
        return;
    }
    let Some((size, _)) = data.source.as_ref().and_then(|s| source_constraints(neon, s)) else {
        data.stopped.store(true, Ordering::SeqCst);
        session.stopped();
        return;
    };
    *data.size.lock().expect("not poisoned") = Some(size);
    session.buffer_size(size.w as u32, size.h as u32);
    session.shm_format(wl_shm::Format::Xrgb8888);
    session.shm_format(wl_shm::Format::Argb8888);
    if let Some(caps) = &neon.screencopy.dmabuf {
        session.dmabuf_device(caps.device.to_ne_bytes().to_vec());
        for (f, mods) in &caps.formats {
            session.dmabuf_format(*f as u32, mods.iter().flat_map(|m| m.to_ne_bytes()).collect());
        }
    }
    session.done();
}

impl Neon {
    /// Re-announce sessions whose source changed size; stop those whose
    /// source went away (and fail their pending captures).
    pub fn refresh_capture_sessions(&mut self) {
        self.screencopy.sessions.retain(|s| s.is_alive());
        let sessions = self.screencopy.sessions.clone();
        for s in &sessions {
            let Some(data) = s.data::<SessionData>() else { continue };
            if data.stopped.load(Ordering::SeqCst) {
                continue;
            }
            let now = data.source.as_ref().and_then(|src| source_constraints(self, src)).map(|(size, _)| size);
            let before = *data.size.lock().expect("not poisoned");
            if now != before {
                send_constraints(self, s);
            }
        }
        let live: Vec<String> = self
            .all_outputs()
            .iter()
            .map(|o| Source::Output(o.clone()).key())
            .chain(self.windows.keys().map(|id| Source::Window(*id).key()))
            .collect();
        let (keep, gone): (Vec<Copy>, Vec<Copy>) =
            std::mem::take(&mut self.screencopy.copies).into_iter().partition(|c| live.contains(&c.source.key()));
        self.screencopy.copies = keep;
        for c in gone {
            c.target.fail(true);
        }
    }
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for Neon {
    fn request(
        neon: &mut Self,
        _: &Client,
        _: &ExtImageCopyCaptureManagerV1,
        request: ext_image_copy_capture_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_manager_v1::Request::CreateSession { session, source, options } => {
                let opts = options.into_result().unwrap_or(ext_image_copy_capture_manager_v1::Options::empty());
                let src = source.data::<Option<Source>>().cloned().flatten();
                let session = data_init.init(
                    session,
                    SessionData {
                        source: src,
                        cursor: opts.contains(ext_image_copy_capture_manager_v1::Options::PaintCursors),
                        size: Mutex::new(None),
                        captured_once: AtomicBool::new(false),
                        stopped: AtomicBool::new(false),
                        frame: Mutex::new(None),
                    },
                );
                send_constraints(neon, &session);
                neon.screencopy.sessions.push(session);
            }
            ext_image_copy_capture_manager_v1::Request::CreatePointerCursorSession { session, .. } => {
                // Cursor images are not offered: their capture sessions stop.
                data_init.init(session, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, ()> for Neon {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ExtImageCopyCaptureCursorSessionV1,
        request: ext_image_copy_capture_cursor_session_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_image_copy_capture_cursor_session_v1::Request::GetCaptureSession { session } = request {
            let s = data_init.init(
                session,
                SessionData {
                    source: None,
                    cursor: false,
                    size: Mutex::new(None),
                    captured_once: AtomicBool::new(false),
                    stopped: AtomicBool::new(true),
                    frame: Mutex::new(None),
                },
            );
            s.stopped();
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, SessionData> for Neon {
    fn request(
        _: &mut Self,
        _: &Client,
        session: &ExtImageCopyCaptureSessionV1,
        request: ext_image_copy_capture_session_v1::Request,
        data: &SessionData,
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_image_copy_capture_session_v1::Request::CreateFrame { frame } = request {
            let mut current = data.frame.lock().expect("not poisoned");
            if current.as_ref().is_some_and(Resource::is_alive) {
                session.post_error(ext_image_copy_capture_session_v1::Error::DuplicateFrame, "a frame already exists");
                return;
            }
            let f = data_init.init(
                frame,
                ExtFrameData { session: session.clone(), buffer: Mutex::new(None), captured: AtomicBool::new(false) },
            );
            *current = Some(f);
        }
    }

    fn destroyed(neon: &mut Self, _: ClientId, session: &ExtImageCopyCaptureSessionV1, _: &SessionData) {
        neon.screencopy.sessions.retain(|s| s != session);
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ExtFrameData> for Neon {
    fn request(
        neon: &mut Self,
        _: &Client,
        frame: &ExtImageCopyCaptureFrameV1,
        request: ext_image_copy_capture_frame_v1::Request,
        data: &ExtFrameData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use ext_image_copy_capture_frame_v1::{Error, FailureReason, Request};
        match request {
            Request::AttachBuffer { buffer } => {
                *data.buffer.lock().expect("not poisoned") = Some(buffer);
            }
            Request::DamageBuffer { x, y, width, height } => {
                if x < 0 || y < 0 || width <= 0 || height <= 0 {
                    frame.post_error(Error::InvalidBufferDamage, "invalid damage");
                }
            }
            Request::Capture => {
                if data.captured.swap(true, Ordering::SeqCst) {
                    frame.post_error(Error::AlreadyCaptured, "already captured");
                    return;
                }
                let Some(buffer) = data.buffer.lock().expect("not poisoned").clone() else {
                    frame.post_error(Error::NoBuffer, "no buffer attached");
                    return;
                };
                let Some(sd) = data.session.data::<SessionData>() else { return };
                if sd.stopped.load(Ordering::SeqCst) {
                    frame.failed(FailureReason::Stopped);
                    return;
                }
                let Some(source) = sd.source.clone() else {
                    frame.failed(FailureReason::Stopped);
                    return;
                };
                let Some((size, transform)) = source_constraints(neon, &source) else {
                    frame.failed(FailureReason::Stopped);
                    return;
                };
                if check_buffer(&buffer, size, neon.screencopy.dmabuf.as_ref()).is_err() {
                    frame.failed(FailureReason::BufferConstraints);
                    return;
                }
                // The first capture of a session comes at once; later ones
                // wait for something new.
                let wait = sd.captured_once.swap(true, Ordering::SeqCst);
                neon.screencopy.copies.push(Copy {
                    target: Target::Ext(frame.clone()),
                    source,
                    buffer,
                    region: Rectangle::from_size(size),
                    cursor: sd.cursor,
                    wait,
                    transform,
                });
                if !wait {
                    neon.dirty = true;
                }
            }
            _ => {}
        }
    }

    fn destroyed(neon: &mut Self, _: ClientId, frame: &ExtImageCopyCaptureFrameV1, data: &ExtFrameData) {
        neon.screencopy.copies.retain(|c| !matches!(&c.target, Target::Ext(f) if f == frame));
        if let Some(sd) = data.session.data::<SessionData>() {
            let mut cur = sd.frame.lock().expect("not poisoned");
            if cur.as_ref() == Some(frame) {
                *cur = None;
            }
        }
    }
}

// ───────────────────────────── rendering ─────────────────────────────

/// An offscreen rendering: RGBA bytes (premultiplied), `width * 4` per row.
struct Shot {
    width: i32,
    height: i32,
    rgba: Vec<u8>,
}

/// Render `elements` into an offscreen buffer of `size` and read it back.
fn read_back<R, T, E>(
    renderer: &mut R,
    size: Size<i32, Physical>,
    scale: f64,
    transform: Transform,
    elements: &[E],
    clear: Color32F,
) -> Result<Shot, String>
where
    R: Renderer + Offscreen<T> + ExportMem,
    E: RenderElement<R>,
{
    if size.w <= 0 || size.h <= 0 {
        return Err("nothing to capture".into());
    }
    let mut target: T = renderer
        .create_buffer(Fourcc::Abgr8888, (size.w, size.h).into())
        .map_err(|e| format!("cannot allocate an offscreen buffer: {e:?}"))?;
    let mut damage = OutputDamageTracker::new(size, scale, transform);
    let mapping = {
        let mut fb = renderer.bind(&mut target).map_err(|e| format!("cannot bind the offscreen buffer: {e:?}"))?;
        damage.render_output(renderer, &mut fb, 0, elements, clear).map_err(|e| format!("render failed: {e:?}"))?;
        renderer
            .copy_framebuffer(&fb, Rectangle::from_size((size.w, size.h).into()), Fourcc::Abgr8888)
            .map_err(|e| format!("cannot read the frame back: {e:?}"))?
    };
    // Both renderers read offscreen buffers back top row first, whatever
    // `TextureMapping::flipped` says (pixman reports false, GLES true).
    let bytes = renderer.map_texture(&mapping).map_err(|e| format!("cannot map the frame: {e:?}"))?;
    let len = size.w as usize * 4 * size.h as usize;
    if bytes.len() < len {
        return Err("short read-back".into());
    }
    Ok(Shot { width: size.w, height: size.h, rgba: bytes[..len].to_vec() })
}

/// A window's surfaces at the origin, at `scale`.
fn window_elements<R>(neon: &Neon, renderer: &mut R, id: WindowId, scale: f64) -> Vec<WaylandSurfaceRenderElement<R>>
where
    R: Renderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let Some(e) = neon.windows.get(&id) else { return Vec::new() };
    let loc = e.window.geometry().loc;
    let origin: Point<i32, Physical> =
        ((-f64::from(loc.x) * scale).round() as i32, (-f64::from(loc.y) * scale).round() as i32).into();
    e.window.render_elements(renderer, origin, Scale::from(scale), 1.0)
}

/// Render a source (whole) into an offscreen buffer and read it back.
fn shoot<R, T>(
    neon: &mut Neon,
    renderer: &mut R,
    source: &Source,
    cursor: bool,
    transform: Transform,
) -> Result<Shot, String>
where
    R: ShellRenderer + Offscreen<T> + ExportMem + ImportAll,
    R::TextureId: Clone + 'static,
{
    match source {
        Source::Output(output) => {
            let size = transform.invert().transform_size(output_size(output));
            let scale = output.current_scale().fractional_scale();
            let (elements, clear) = R::shell(neon, renderer, output, cursor);
            read_back::<R, T, _>(renderer, size, scale, transform, &elements, clear)
        }
        Source::Window(id) => {
            let (size, scale) = window_size(neon, *id).ok_or("the window is gone")?;
            let elements = window_elements(neon, renderer, *id, scale);
            read_back::<R, T, _>(renderer, size, scale, Transform::Normal, &elements, Color32F::new(0.0, 0.0, 0.0, 0.0))
        }
    }
}

/// Render a source straight into a client's dmabuf (`region` of it).
fn render_into_dmabuf<R>(
    neon: &mut Neon,
    renderer: &mut R,
    source: &Source,
    cursor: bool,
    transform: Transform,
    region: Rectangle<i32, Physical>,
    dmabuf: &Dmabuf,
) -> Result<(), String>
where
    R: ShellRenderer + Bind<Dmabuf> + ImportAll,
    R::TextureId: Clone + 'static,
{
    let mut target = dmabuf.clone();
    match source {
        Source::Output(output) => {
            let scale = output.current_scale().fractional_scale();
            let (elements, clear) = R::shell(neon, renderer, output, cursor);
            // The region's corner, in the (transformed) scene's space.
            let full = output_size(output);
            let shown = transform.transform_rect_in(region, &transform.invert().transform_size(full));
            let shifted: Vec<RelocateRenderElement<R::Element>> = elements
                .into_iter()
                .map(|e| RelocateRenderElement::from_element(e, (-shown.loc.x, -shown.loc.y), Relocate::Relative))
                .collect();
            let mut damage = OutputDamageTracker::new(region.size, scale, transform);
            let mut fb = renderer.bind(&mut target).map_err(|e| format!("cannot bind the dmabuf: {e:?}"))?;
            let r = damage
                .render_output(renderer, &mut fb, 0, &shifted, clear)
                .map_err(|e| format!("render failed: {e:?}"))?;
            r.sync.wait().map_err(|e| format!("{e:?}"))?;
        }
        Source::Window(id) => {
            let (size, scale) = window_size(neon, *id).ok_or("the window is gone")?;
            let elements = window_elements(neon, renderer, *id, scale);
            let mut damage = OutputDamageTracker::new(size, scale, Transform::Normal);
            let mut fb = renderer.bind(&mut target).map_err(|e| format!("cannot bind the dmabuf: {e:?}"))?;
            let r = damage
                .render_output(renderer, &mut fb, 0, &elements, Color32F::new(0.0, 0.0, 0.0, 0.0))
                .map_err(|e| format!("render failed: {e:?}"))?;
            r.sync.wait().map_err(|e| format!("{e:?}"))?;
        }
    }
    Ok(())
}

/// Copy `region` of a shot into a client's shm buffer.
fn write_shm(buffer: &WlBuffer, shot: &Shot, r: Rectangle<i32, Physical>) -> bool {
    let written = with_buffer_contents_mut(buffer, |ptr, len, b| {
        let (stride, offset) = (b.stride as usize, b.offset as usize);
        let need = offset + stride * r.size.h as usize;
        let inside =
            r.loc.x >= 0 && r.loc.y >= 0 && r.loc.x + r.size.w <= shot.width && r.loc.y + r.size.h <= shot.height;
        if b.width != r.size.w || b.height != r.size.h || need > len || !inside {
            return false;
        }
        let keep_alpha = b.format == wl_shm::Format::Argb8888;
        let mut line = vec![0u8; r.size.w as usize * 4];
        for y in 0..r.size.h as usize {
            let sy = r.loc.y as usize + y;
            let src = &shot.rgba[(sy * shot.width as usize + r.loc.x as usize) * 4..][..line.len()];
            // RGBA bytes to ARGB8888/XRGB8888 (little endian: B, G, R, A).
            for (d, s) in line.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                d.copy_from_slice(&[s[2], s[1], s[0], if keep_alpha { s[3] } else { 0xff }]);
            }
            // SAFETY: `need <= len` keeps every row inside the pool, which
            // stays mapped for the duration of this callback.
            unsafe { std::ptr::copy_nonoverlapping(line.as_ptr(), ptr.add(offset + y * stride), line.len()) };
        }
        true
    });
    matches!(written, Ok(true))
}

/// The monotonic clock, for `ready` timestamps.
fn monotonic() -> (u64, u32) {
    let t = smithay::reexports::rustix::time::clock_gettime(smithay::reexports::rustix::time::ClockId::Monotonic);
    (t.tv_sec as u64, t.tv_nsec as u32)
}

fn ready(c: &Copy) {
    let (sec, nsec) = monotonic();
    let (w, h) = (c.region.size.w, c.region.size.h);
    match &c.target {
        Target::Wlr(f) => {
            f.flags(zwlr_screencopy_frame_v1::Flags::empty());
            if c.wait && f.version() >= 2 {
                f.damage(0, 0, w as u32, h as u32);
            }
            f.ready((sec >> 32) as u32, sec as u32, nsec);
        }
        Target::Ext(f) => {
            f.transform(wl_output::Transform::try_from(c.transform as u32).unwrap_or(wl_output::Transform::Normal));
            f.damage(0, 0, w, h);
            f.presentation_time((sec >> 32) as u32, sec as u32, nsec);
            f.ready();
        }
    }
}

/// Renderings shared by the captures of one frame, by (source, cursor, upright).
type Shots = HashMap<(String, bool, bool), Result<Shot, String>>;

fn get_shot<'s, R, T>(
    shots: &'s mut Shots,
    neon: &mut Neon,
    renderer: &mut R,
    source: &Source,
    cursor: bool,
    t: Transform,
) -> Result<&'s Shot, String>
where
    R: ShellRenderer + Offscreen<T> + ExportMem + ImportAll,
    R::TextureId: Clone + 'static,
{
    let key = (source.key(), cursor, t == Transform::Normal);
    shots.entry(key).or_insert_with(|| shoot::<R, T>(neon, renderer, source, cursor, t)).as_ref().map_err(Clone::clone)
}

/// Serve pending captures after a frame was drawn on `output`. Screens
/// are captured when their own frame is drawn, windows with the
/// primary's. `transform` is the one the backend renders `output` with
/// (its own; the nested backend's window flip is left out).
pub fn service<R, T>(neon: &mut Neon, renderer: &mut R, output: &Output, transform: Transform)
where
    R: ShellRenderer + Offscreen<T> + ExportMem + Bind<Dmabuf> + ImportAll,
    R::TextureId: Clone + 'static,
{
    let primary = neon.output.as_ref().is_none_or(|p| p == output);
    if primary {
        neon.refresh_capture_sessions();
    }
    if !neon.screencopy.pending() {
        return;
    }
    let mine = |c: &Copy| match &c.source {
        Source::Output(o) => o == output,
        Source::Window(_) => primary,
    };
    let (copies, rest): (Vec<Copy>, Vec<Copy>) =
        std::mem::take(&mut neon.screencopy.copies).into_iter().partition(mine);
    neon.screencopy.copies = rest;
    let name = output.name();
    let (screenshots, rest): (Vec<ScreenshotRequest>, Vec<ScreenshotRequest>) =
        std::mem::take(&mut neon.screencopy.screenshots).into_iter().partition(|s| match &s.output {
            Some(o) => *o == name,
            None => primary,
        });
    neon.screencopy.screenshots = rest;
    // Renderings shared by the captures of this frame.
    let mut shots: Shots = HashMap::new();

    for c in copies {
        if !c.target.alive() {
            continue;
        }
        // The window's transform is Normal; a screen's is what it renders with.
        let t = match &c.source {
            Source::Output(_) => transform,
            Source::Window(_) => Transform::Normal,
        };
        let ok = match check_buffer(&c.buffer, c.region.size, neon.screencopy.dmabuf.as_ref()) {
            Ok(Buf::Dma(d)) => {
                let d = d.clone();
                render_into_dmabuf(neon, renderer, &c.source, c.cursor, t, c.region, &d)
                    .map_err(|e| tracing::warn!("capture into a dmabuf: {e}"))
                    .is_ok()
            }
            Ok(Buf::Shm) => match get_shot::<R, T>(&mut shots, neon, renderer, &c.source, c.cursor, t) {
                Ok(s) => write_shm(&c.buffer, s, c.region),
                Err(e) => {
                    tracing::warn!("capture: {e}");
                    false
                }
            },
            Err(()) => false,
        };
        if ok { ready(&c) } else { c.target.fail(false) }
    }

    for s in screenshots {
        let src = Source::Output(output.clone());
        let result = get_shot::<R, T>(&mut shots, neon, renderer, &src, s.cursor, Transform::Normal).and_then(|shot| {
            write_png(&shot.rgba, shot.width as u32, shot.height as u32, &s.path)?;
            Ok(json!({"path": s.path, "width": shot.width, "height": shot.height}))
        });
        match &result {
            Ok(_) => tracing::info!("screenshot saved to {}", s.path.display()),
            Err(e) => tracing::warn!("screenshot failed: {e}"),
        }
        if let Some(id) = s.reply {
            neon.ipc.respond(id, result.map_err(|e| RpcError::new(code::IO_ERROR, e)));
        }
    }
}

/// Encode RGBA pixels as PNG.
pub fn write_png(rgba: &[u8], width: u32, height: u32, path: &std::path::Path) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgba).map_err(|e| e.to_string())
}
