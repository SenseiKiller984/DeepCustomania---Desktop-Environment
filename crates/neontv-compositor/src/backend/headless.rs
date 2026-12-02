//! Headless backend: renders with pixman into in-memory images on a timer,
//! one per virtual screen (`--size 1920x1080,1280x1024` makes two:
//! `HEADLESS-1`, `HEADLESS-2`). `display.*` applies to them as to real
//! screens (primary, layout, positions, scale, transform, enabled).

use crate::backend::Backend;
use crate::render::{self, ShellRenderer};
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

struct Head {
    output: Output,
    image: Image<'static, 'static>,
    damage: OutputDamageTracker,
    first: bool,
}

/// Order, enable and lay out the virtual screens per `display.*`.
pub fn arrange(neon: &mut Neon) {
    let Backend::Headless(all) = &neon.backend else { return };
    let cfg = neon.cfg.display.clone();
    let named: Vec<(String, Output)> = all
        .iter()
        .filter(|o| cfg.outputs.get(&o.name()).is_none_or(|c| c.enabled))
        .map(|o| (o.name(), o.clone()))
        .collect();
    let ordered: Vec<Output> = crate::outputs::order(named, &cfg.primary).into_iter().map(|(_, o)| o).collect();
    for o in &ordered {
        let t = cfg.outputs.get(&o.name()).map_or(Transform::Normal, |c| crate::outputs::transform(c.transform));
        if o.current_transform() != t {
            o.change_current_state(None, Some(t), None, None);
        }
    }
    let screens = crate::outputs::arrange(&ordered, &cfg);
    neon.set_screens(screens);
}

pub fn init(neon: &mut Neon, handle: &LoopHandle<'static, Neon>, sizes: &[(i32, i32)]) -> anyhow::Result<()> {
    let mut heads = Vec::new();
    for (i, &(width, height)) in sizes.iter().enumerate() {
        let output = Output::new(
            format!("HEADLESS-{}", i + 1),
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
        let image = Image::new(FormatCode::A8R8G8B8, width as usize, height as usize, true)
            .map_err(|_| anyhow::anyhow!("cannot allocate a {width}x{height} image"))?;
        let damage = OutputDamageTracker::from_output(&output);
        heads.push(Head { output, image, damage, first: true });
        tracing::info!("headless output HEADLESS-{} {width}x{height}", i + 1);
    }
    neon.backend = Backend::Headless(heads.iter().map(|h| h.output.clone()).collect());
    arrange(neon);

    let mut renderer = PixmanRenderer::new()?;
    handle
        .insert_source(Timer::immediate(), move |_, _, neon| {
            let now = neon.now();
            let any_first = heads.iter().any(|h| h.first);
            let live: Vec<Output> = neon.all_outputs();
            if render::needs_render(neon) || any_first {
                let started = Instant::now();
                for h in heads.iter_mut().filter(|h| live.contains(&h.output)) {
                    let (elements, clear) = PixmanRenderer::shell(neon, &mut renderer, &h.output, false);
                    match renderer.bind(&mut h.image) {
                        Ok(mut target) => {
                            let age = if h.first { 0 } else { 1 };
                            if let Err(e) = h.damage.render_output(&mut renderer, &mut target, age, &elements, clear) {
                                tracing::warn!("render failed: {e:?}");
                            }
                        }
                        Err(e) => tracing::warn!("bind failed: {e:?}"),
                    }
                    drop(elements);
                    let _ = renderer.wait(&smithay::backend::renderer::sync::SyncPoint::signaled());
                    h.first = false;
                    let transform = h.output.current_transform();
                    crate::screencopy::service::<_, Image<'static, 'static>>(neon, &mut renderer, &h.output, transform);
                }
                neon.dirty = false;
                neon.frame_rendered();
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                if let Some((fps, avg, max)) = neon.frame_stats.record(now, ms)
                    && neon.cfg.telemetry.enabled
                {
                    neon.ipc.emit("compositor.frame", json!({"fps": fps, "avg_ms": avg, "max_ms": max}));
                }
            }
            // Frame callbacks (also keeps hidden windows' previews ticking).
            if let Some(primary) = live.first() {
                render::send_frames(neon, primary);
            }
            for o in live.iter().skip(1) {
                render::send_layer_frames(neon, o);
            }
            neon.popups.cleanup();
            let _ = neon.display_handle.flush_clients();
            TimeoutAction::ToDuration(FRAME)
        })
        .map_err(|e| anyhow::anyhow!("cannot start the render timer: {e}"))?;
    Ok(())
}
