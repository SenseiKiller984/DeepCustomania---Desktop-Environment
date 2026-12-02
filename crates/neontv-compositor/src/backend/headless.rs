//! Headless backend: renders with pixman into an in-memory image on a timer.

use crate::backend::Backend;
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
    neon.backend = Backend::Headless;
    neon.set_output(output.clone(), (width, height).into());

    let mut renderer = PixmanRenderer::new()?;
    let mut image = Image::new(FormatCode::A8R8G8B8, width as usize, height as usize, true)
        .map_err(|_| anyhow::anyhow!("cannot allocate a {width}x{height} image"))?;
    let mut damage = OutputDamageTracker::from_output(&output);
    let mut first = true;

    handle
        .insert_source(Timer::immediate(), move |_, _, neon| {
            let now = neon.now();
            if render::needs_render(neon) || first {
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
                neon.frame_rendered();
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                if let Some((fps, avg, max)) = neon.frame_stats.record(now, ms)
                    && neon.cfg.telemetry.enabled
                {
                    neon.ipc.emit("compositor.frame", json!({"fps": fps, "avg_ms": avg, "max_ms": max}));
                }
                crate::screencopy::service::<_, Image<'static, 'static>>(
                    neon,
                    &mut renderer,
                    &output,
                    Transform::Normal,
                );
                render::send_frames(neon, &output);
            } else {
                // Keep hidden windows' previews ticking.
                render::send_frames(neon, &output);
            }
            neon.popups.cleanup();
            let _ = neon.display_handle.flush_clients();
            TimeoutAction::ToDuration(FRAME)
        })
        .map_err(|e| anyhow::anyhow!("cannot start the render timer: {e}"))?;
    tracing::info!("headless output {width}x{height}");
    Ok(())
}
