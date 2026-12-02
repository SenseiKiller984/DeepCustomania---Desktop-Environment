//! Nested backend: NeonTV in a window of an existing Wayland or X11 session.

use crate::backend::Backend;
use crate::render;
use crate::state::Neon;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::{GlesRenderbuffer, GlesRenderer};
use smithay::backend::renderer::{ImportDma, ImportMemWl};
use smithay::backend::winit::{self, WinitEvent, WinitGraphicsBackend};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::LoopHandle;
use smithay::utils::Transform;
use std::time::Instant;

pub struct WinitData {
    pub backend: WinitGraphicsBackend<GlesRenderer>,
    damage: OutputDamageTracker,
    output: Output,
}

impl WinitData {
    pub fn output(&self) -> &Output {
        &self.output
    }
}

impl std::fmt::Debug for WinitData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WinitData").field("output", &self.output.name()).finish_non_exhaustive()
    }
}

pub fn init(neon: &mut Neon, handle: &LoopHandle<'static, Neon>) -> anyhow::Result<()> {
    let (mut backend, winit_loop) = winit::init::<GlesRenderer>().map_err(|e| anyhow::anyhow!("winit: {e}"))?;
    let size = backend.window_size();
    let mode = Mode { size, refresh: 60_000 };
    let output = Output::new(
        "winit".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "NeonTV".into(),
            model: "Nested".into(),
        },
    );
    let _global = output.create_global::<Neon>(&neon.display_handle);
    output.change_current_state(Some(mode), Some(Transform::Flipped180), Some(Scale::Integer(1)), Some((0, 0).into()));
    output.set_preferred(mode);

    neon.shm_state.update_formats(backend.renderer().shm_formats());
    let formats = backend.renderer().dmabuf_formats();
    let global = neon.dmabuf_state.create_global::<Neon>(&neon.display_handle, formats);
    neon.dmabuf_global = Some(global);

    let damage = OutputDamageTracker::from_output(&output);
    neon.set_screens(crate::outputs::arrange(std::slice::from_ref(&output), &neon.cfg.display));
    neon.backend = Backend::Winit(Box::new(WinitData { backend, damage, output }));

    handle
        .insert_source(winit_loop, move |event, _, neon: &mut Neon| match event {
            WinitEvent::Resized { size, .. } => {
                if let Backend::Winit(data) = &mut neon.backend {
                    let mode = Mode { size, refresh: 60_000 };
                    data.output.change_current_state(Some(mode), None, None, None);
                    data.output.set_preferred(mode);
                    let output = data.output.clone();
                    neon.set_screens(crate::outputs::arrange(&[output], &neon.cfg.display));
                }
            }
            WinitEvent::Input(event) => neon.process_input_event(event),
            WinitEvent::Redraw => redraw(neon),
            WinitEvent::CloseRequested => neon.loop_signal.stop(),
            _ => {}
        })
        .map_err(|e| anyhow::anyhow!("cannot add the winit source: {e}"))?;
    tracing::info!("nested winit output {}x{}", size.w, size.h);
    Ok(())
}

fn redraw(neon: &mut Neon) {
    let Backend::Winit(mut data) = std::mem::replace(&mut neon.backend, Backend::None) else { return };
    let started = Instant::now();
    let now = neon.now();
    let age = data.backend.buffer_age().unwrap_or(0);
    let damage = match data.backend.bind() {
        Ok((renderer, mut target)) => {
            let output = data.output.clone();
            let (elements, clear) = crate::shader::shell(neon, renderer, &output, false);
            match data.damage.render_output(renderer, &mut target, age, &elements, clear) {
                Ok(r) => r.damage.cloned(),
                Err(e) => {
                    tracing::warn!("render failed: {e:?}");
                    None
                }
            }
        }
        Err(e) => {
            tracing::warn!("cannot bind the window: {e}");
            None
        }
    };
    if let Err(e) = data.backend.submit(damage.as_deref()) {
        tracing::warn!("submit failed: {e}");
    }
    neon.dirty = false;
    neon.frame_rendered();
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    if let Some((fps, avg, max)) = neon.frame_stats.record(now, ms)
        && neon.cfg.telemetry.enabled
    {
        neon.ipc.emit("compositor.frame", serde_json::json!({"fps": fps, "avg_ms": avg, "max_ms": max}));
    }
    let output = data.output.clone();
    // The window's y-flip is the backend's business: captures stay upright.
    crate::screencopy::service::<_, GlesRenderbuffer>(neon, data.backend.renderer(), &output, Transform::Normal);
    data.backend.window().request_redraw();
    neon.backend = Backend::Winit(data);
    render::send_frames(neon, &output);
    neon.popups.cleanup();
    let _ = neon.display_handle.flush_clients();
}
