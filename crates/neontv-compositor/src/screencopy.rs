//! Capturing the screen: `wlr-screencopy-unstable-v1` for shm buffers (grim,
//! OBS's wlrobs, screen recorders) and `compositor.screenshot` over IPC.
//!
//! Both are served the same way on every backend: after a frame is drawn,
//! pending captures render the scene once more into an offscreen buffer
//! and read it back. `copy` requests mark the scene dirty so the next frame
//! comes right away; `copy_with_damage` waits for something to change.

use crate::render::ShellRenderer;
use crate::state::Neon;
use neontv_ipc::proto::{Id, RpcError, code};
use serde_json::json;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::{ExportMem, Offscreen};
use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
};
use smithay::reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_shm};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::GlobalId,
};
use smithay::utils::{Physical, Rectangle, Size, Transform};
use smithay::wayland::shm::with_buffer_contents_mut;
use std::path::PathBuf;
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

/// A frame object's fixed parameters.
#[derive(Debug)]
pub struct FrameData {
    output: Option<Output>,
    /// What the client sees, in output pixels after the output's
    /// transform, clamped to the output.
    region: Rectangle<i32, Physical>,
    /// The buffer size announced to the client (the region in the output's
    /// buffer orientation: rotated outputs swap width and height).
    size: Size<i32, Physical>,
    cursor: bool,
    used: AtomicBool,
}

/// A `copy` waiting for the next frame.
#[derive(Debug)]
struct Copy {
    frame: ZwlrScreencopyFrameV1,
    buffer: WlBuffer,
    damage: bool,
}

#[derive(Debug)]
pub struct Screencopy {
    _global: GlobalId,
    copies: Vec<Copy>,
    pub screenshots: Vec<ScreenshotRequest>,
}

impl Screencopy {
    pub fn new(dh: &DisplayHandle) -> Self {
        Self {
            _global: dh.create_global::<Neon, ZwlrScreencopyManagerV1, _>(3, ()),
            copies: Vec::new(),
            screenshots: Vec::new(),
        }
    }

    /// Something to capture after the next frame.
    pub fn pending(&self) -> bool {
        !self.copies.is_empty() || !self.screenshots.is_empty()
    }

    /// Captures that should force a frame now (everything but
    /// `copy_with_damage`).
    pub fn urgent(&self) -> bool {
        !self.screenshots.is_empty() || self.copies.iter().any(|c| !c.damage)
    }
}

/// The physical pixel size of an output's current mode, after its transform.
fn output_size(output: &Output) -> Size<i32, Physical> {
    let mode = output.current_mode().map_or((0, 0).into(), |m| m.size);
    output.current_transform().transform_size(mode)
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
        _: &mut Self,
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
        let (w, h) = (size.w, size.h);
        frame.buffer(wl_shm::Format::Xrgb8888, w as u32, h as u32, (w * 4) as u32);
        if frame.version() >= 3 {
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
        let (buffer, damage) = match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => (buffer, false),
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => (buffer, true),
            _ => return,
        };
        if data.used.swap(true, Ordering::SeqCst) {
            frame.post_error(zwlr_screencopy_frame_v1::Error::AlreadyUsed, "frame already used");
            return;
        }
        let size = data.size;
        let fits = with_buffer_contents_mut(&buffer, |_, len, b| {
            matches!(b.format, wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888)
                && b.width == size.w
                && b.height == size.h
                && b.stride >= size.w * 4
                && b.offset >= 0
                && (b.offset as usize) + (b.stride as usize) * (b.height as usize) <= len
        });
        match fits {
            Ok(true) => {}
            Ok(false) => {
                frame.post_error(zwlr_screencopy_frame_v1::Error::InvalidBuffer, "buffer does not match");
                return;
            }
            // dmabufs are not offered, so clients should not send them.
            Err(_) => {
                frame.failed();
                return;
            }
        }
        neon.screencopy.copies.push(Copy { frame: frame.clone(), buffer, damage });
        if !damage {
            neon.dirty = true;
        }
    }

    fn destroyed(
        neon: &mut Self,
        _: smithay::reexports::wayland_server::backend::ClientId,
        frame: &ZwlrScreencopyFrameV1,
        _: &FrameData,
    ) {
        neon.screencopy.copies.retain(|c| c.frame != *frame);
    }
}

/// An offscreen rendering of the scene: RGBA bytes, unpremultiplied
/// (the scene is opaque), `width * 4` per row.
struct Shot {
    width: i32,
    height: i32,
    rgba: Vec<u8>,
}

/// Render the scene for `output` into an offscreen buffer and read it back.
/// `transform` is applied like the output's own (the buffer then has the
/// output's buffer orientation); `Transform::Normal` gives an upright
/// picture.
fn shoot<R, T>(
    neon: &mut Neon,
    renderer: &mut R,
    output: &Output,
    cursor: bool,
    transform: Transform,
) -> Result<Shot, String>
where
    R: ShellRenderer + Offscreen<T> + ExportMem,
{
    let size = transform.invert().transform_size(output_size(output));
    if size.w <= 0 || size.h <= 0 {
        return Err("the output has no size".into());
    }
    let scale = output.current_scale().fractional_scale();
    let mut target: T = renderer
        .create_buffer(Fourcc::Abgr8888, (size.w, size.h).into())
        .map_err(|e| format!("cannot allocate an offscreen buffer: {e:?}"))?;
    let (elements, clear) = R::shell(neon, renderer, output, cursor);
    let mut damage = OutputDamageTracker::new(size, scale, transform);
    let mapping = {
        let mut fb = renderer.bind(&mut target).map_err(|e| format!("cannot bind the offscreen buffer: {e:?}"))?;
        damage.render_output(renderer, &mut fb, 0, &elements, clear).map_err(|e| format!("render failed: {e:?}"))?;
        renderer
            .copy_framebuffer(&fb, Rectangle::from_size((size.w, size.h).into()), Fourcc::Abgr8888)
            .map_err(|e| format!("cannot read the frame back: {e:?}"))?
    };
    drop(elements);
    // Both renderers read offscreen buffers back top row first, whatever
    // `TextureMapping::flipped` says (pixman reports false, GLES true).
    let bytes = renderer.map_texture(&mapping).map_err(|e| format!("cannot map the frame: {e:?}"))?;
    let len = size.w as usize * 4 * size.h as usize;
    if bytes.len() < len {
        return Err("short read-back".into());
    }
    let rgba = bytes[..len].to_vec();
    Ok(Shot { width: size.w, height: size.h, rgba })
}

/// The monotonic clock, for `ready` timestamps.
fn monotonic() -> (u64, u32) {
    let t = smithay::reexports::rustix::time::clock_gettime(smithay::reexports::rustix::time::ClockId::Monotonic);
    (t.tv_sec as u64, t.tv_nsec as u32)
}

/// Renderings shared by the captures of one frame, by (cursor, upright).
type Shots = [Option<Result<Shot, String>>; 4];

fn get<'s, R, T>(
    shots: &'s mut Shots,
    neon: &mut Neon,
    renderer: &mut R,
    output: &Output,
    cursor: bool,
    transform: Transform,
) -> Result<&'s Shot, String>
where
    R: ShellRenderer + Offscreen<T> + ExportMem,
{
    let slot = &mut shots[usize::from(cursor) + 2 * usize::from(transform == Transform::Normal)];
    slot.get_or_insert_with(|| shoot::<R, T>(neon, renderer, output, cursor, transform)).as_ref().map_err(Clone::clone)
}

/// Serve pending captures of `output` after a frame was drawn on it.
/// `transform` is the one the backend renders the output with (the
/// output's own; the nested backend's window flip is left out).
pub fn service<R, T>(neon: &mut Neon, renderer: &mut R, output: &Output, transform: Transform)
where
    R: ShellRenderer + Offscreen<T> + ExportMem,
{
    if !neon.screencopy.pending() {
        return;
    }
    let copies: Vec<Copy> = {
        let (mine, rest) = std::mem::take(&mut neon.screencopy.copies)
            .into_iter()
            .partition(|c| c.frame.data::<FrameData>().and_then(|d| d.output.as_ref()).is_none_or(|o| o == output));
        neon.screencopy.copies = rest;
        mine
    };
    // Screenshots show the primary screen.
    let primary = neon.output.as_ref().is_none_or(|p| p == output);
    let name = output.name();
    let (screenshots, rest): (Vec<ScreenshotRequest>, Vec<ScreenshotRequest>) =
        std::mem::take(&mut neon.screencopy.screenshots).into_iter().partition(|s| match &s.output {
            Some(o) => *o == name,
            None => primary,
        });
    neon.screencopy.screenshots = rest;
    let mut shots: Shots = Default::default();

    for c in copies {
        if !c.frame.is_alive() {
            continue;
        }
        let Some(data) = c.frame.data::<FrameData>() else { continue };
        let shot = match get::<R, T>(&mut shots, neon, renderer, output, data.cursor, transform) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("screencopy: {e}");
                c.frame.failed();
                continue;
            }
        };
        // The region in the buffer's orientation.
        let r = transform.invert().transform_rect_in(data.region, &output_size(output));
        let written = with_buffer_contents_mut(&c.buffer, |ptr, len, b| {
            let (stride, offset) = (b.stride as usize, b.offset as usize);
            let need = offset + stride * r.size.h as usize;
            let inside =
                r.loc.x >= 0 && r.loc.y >= 0 && r.loc.x + r.size.w <= shot.width && r.loc.y + r.size.h <= shot.height;
            if b.width != r.size.w || b.height != r.size.h || need > len || !inside {
                return false;
            }
            let mut line = vec![0u8; r.size.w as usize * 4];
            for y in 0..r.size.h as usize {
                let sy = r.loc.y as usize + y;
                let src = &shot.rgba[(sy * shot.width as usize + r.loc.x as usize) * 4..][..line.len()];
                // RGBA bytes to ARGB8888/XRGB8888 (little endian: B, G, R, A).
                for (d, s) in line.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                    d.copy_from_slice(&[s[2], s[1], s[0], 0xff]);
                }
                // SAFETY: `need <= len` keeps every row inside the pool, which
                // stays mapped for the duration of this callback.
                unsafe { std::ptr::copy_nonoverlapping(line.as_ptr(), ptr.add(offset + y * stride), line.len()) };
            }
            true
        });
        if !matches!(written, Ok(true)) {
            c.frame.failed();
            continue;
        }
        c.frame.flags(zwlr_screencopy_frame_v1::Flags::empty());
        if c.damage && c.frame.version() >= 2 {
            c.frame.damage(0, 0, r.size.w as u32, r.size.h as u32);
        }
        let (sec, nsec) = monotonic();
        c.frame.ready((sec >> 32) as u32, sec as u32, nsec);
    }

    for s in screenshots {
        let result = get::<R, T>(&mut shots, neon, renderer, output, s.cursor, Transform::Normal).and_then(|shot| {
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
