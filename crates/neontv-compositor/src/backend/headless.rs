//! Headless backend: renders with pixman into an in-memory image on a timer.

use crate::backend::{Backend, ScreenshotRequest};
use crate::render;
use crate::state::Neon;
use serde_json::json;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::backend::renderer::{Bind, Renderer};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::pixman::{FormatCode, Image};
use smithay::utils::Transform;
use std::time::{Duration, Instant};

const FRAME: Duration = Duration::from_millis(16);

pub fn init(neon: &mut Neon, handle: &LoopHandle<'static, Neon>, width: i32, height: i32) -> anyhow::Result<()> {
    let output = Output::new(
        "HEADLESS-1".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "NeonTV".into(),
            model: "Headless".into(),
        },
    );
    let _global = output.create_global::<Neon>(&neon.display_handle);
    let mode = Mode { size: (width, height).into(), refresh: 60_000 };
    output.change_current_state(Some(mode), Some(Transform::Normal), Some(Scale::Integer(1)), Some((0, 0).into()));
    output.set_preferred(mode);
    neon.backend = Backend::Headless { screenshots: Vec::new() };
    neon.set_output(output.clone(), (width, height).into());

    let mut renderer = PixmanRenderer::new()?;
    let mut image = Image::new(FormatCode::A8R8G8B8, width as usize, height as usize, true)
        .map_err(|_| anyhow::anyhow!("cannot allocate a {width}x{height} image"))?;
    let mut damage = OutputDamageTracker::from_output(&output);
    let mut first = true;

    handle
        .insert_source(Timer::immediate(), move |_, _, neon| {
            let now = neon.now();
            let wants_shot = matches!(&neon.backend, Backend::Headless { screenshots } if !screenshots.is_empty());
            if neon.dirty || neon.grid.animating(now) || wants_shot || first {
                let started = Instant::now();
                let (elements, clear) = render::scene(neon, &mut renderer, 1.0, false);
                match renderer.bind(&mut image) {
                    Ok(mut target) => {
                        let age = if first { 0 } else { 1 };
                        if let Err(e) = damage.render_output(&mut renderer, &mut target, age, &elements, clear) {
                            tracing::warn!("render failed: {e:?}");
                        }
                    }
                    Err(e) => tracing::warn!("bind failed: {e:?}"),
                }
                drop(elements);
                let _ = renderer.wait(&smithay::backend::renderer::sync::SyncPoint::signaled());
                first = false;
                neon.dirty = false;
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                if let Some((fps, avg, max)) = neon.frame_stats.record(now, ms)
                    && neon.cfg.telemetry.enabled
                {
                    neon.ipc.emit("compositor.frame", json!({"fps": fps, "avg_ms": avg, "max_ms": max}));
                }
                render::send_frames(neon, &output);
            } else {
                // Keep hidden windows' previews ticking.
                render::send_frames(neon, &output);
            }
            if wants_shot {
                let requests = match &mut neon.backend {
                    Backend::Headless { screenshots } => std::mem::take(screenshots),
                    _ => Vec::new(),
                };
                for r in requests {
                    finish_screenshot(neon, &image, r);
                }
            }
            neon.popups.cleanup();
            let _ = neon.display_handle.flush_clients();
            TimeoutAction::ToDuration(FRAME)
        })
        .map_err(|e| anyhow::anyhow!("cannot start the render timer: {e}"))?;
    tracing::info!("headless output {width}x{height}");
    Ok(())
}

fn finish_screenshot(neon: &mut Neon, image: &Image<'static, 'static>, req: ScreenshotRequest) {
    let result = write_png(image, &req.path).map(|(w, h)| json!({"path": req.path, "width": w, "height": h}));
    match &result {
        Ok(_) => tracing::info!("screenshot saved to {}", req.path.display()),
        Err(e) => tracing::warn!("screenshot failed: {e}"),
    }
    if let Some(id) = req.reply {
        neon.ipc
            .respond(id, result.map_err(|e| neontv_ipc::proto::RpcError::new(neontv_ipc::proto::code::IO_ERROR, e)));
    }
}

/// Encode the pixman image (premultiplied ARGB32, opaque) as PNG.
pub fn write_png(image: &Image<'static, 'static>, path: &std::path::Path) -> Result<(usize, usize), String> {
    let (w, h, stride) = (image.width(), image.height(), image.stride());
    // SAFETY: the image owns `stride * height` bytes of pixel data and is
    // not written to while we read it (single-threaded event loop).
    let data = unsafe { std::slice::from_raw_parts(image.data() as *const u8, stride * h) };
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let o = y * stride + x * 4;
            let px = u32::from_ne_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
            let (a, r, g, b) = ((px >> 24) & 0xff, (px >> 16) & 0xff, (px >> 8) & 0xff, px & 0xff);
            let un = |c: u32| (c * 255 + a / 2).checked_div(a).map_or(0, |v| v.min(255) as u8);
            rgba.extend_from_slice(&[un(r), un(g), un(b), a as u8]);
        }
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&rgba).map_err(|e| e.to_string())?;
    Ok((w, h))
}
