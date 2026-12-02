//! NeonDisplays: the `display` IPC namespace (screens with their modes,
//! identify), night light, and wlr-gamma-control.
//!
//! Night light warms the screens by colour temperature on a schedule. On
//! the DRM backend it loads gamma ramps into each CRTC; elsewhere it tints
//! the picture. A gamma-control client (redshift, wlsunset, gammastep)
//! takes over its screen's ramps until it lets go.

use crate::state::Neon;
use neontv_config::schema::{NightLight, NightSchedule};
use serde_json::{Value, json};
use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::gamma_control::v1::server::{
    zwlr_gamma_control_manager_v1::{self, ZwlrGammaControlManagerV1},
    zwlr_gamma_control_v1::{self, ZwlrGammaControlV1},
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use std::collections::HashMap;
use std::io::Read;

/// A screen the backend knows, enabled or not.
#[derive(Clone, Debug, Default)]
pub struct KnownOutput {
    pub name: String,
    pub make: String,
    pub model: String,
    pub physical_mm: (i32, i32),
    /// `(width, height, refresh mHz, preferred)`.
    pub modes: Vec<(i32, i32, i32, bool)>,
}

impl KnownOutput {
    pub fn from_output(o: &Output) -> Self {
        let p = o.physical_properties();
        let preferred = o.preferred_mode();
        let mut modes: Vec<(i32, i32, i32, bool)> =
            o.modes().iter().map(|m| (m.size.w, m.size.h, m.refresh, Some(*m) == preferred)).collect();
        if modes.is_empty()
            && let Some(m) = o.current_mode()
        {
            modes.push((m.size.w, m.size.h, m.refresh, true));
        }
        modes.dedup();
        Self { name: o.name(), make: p.make, model: p.model, physical_mm: (p.size.w, p.size.h), modes }
    }
}

/// Night light, identify, and gamma clients.
#[derive(Debug)]
pub struct Displays {
    _gamma_global: GlobalId,
    /// Gamma-control objects by output name.
    gamma: HashMap<String, ZwlrGammaControlV1>,
    /// Current night light temperature (6500 = off).
    pub temperature: u32,
    /// The tint drawn where there are no gamma ramps (premultiplied-ready RGBA).
    pub tint: Option<[f32; 4]>,
    /// Show screen names until this time (ms).
    pub identify_until_ms: f64,
    /// Ramps recorded per output by backends without hardware gamma.
    pub recorded: HashMap<String, (String, Vec<u16>)>,
}

impl Displays {
    pub fn new(dh: &DisplayHandle) -> Self {
        Self {
            _gamma_global: dh.create_global::<Neon, ZwlrGammaControlManagerV1, _>(1, ()),
            gamma: HashMap::new(),
            temperature: 6500,
            tint: None,
            identify_until_ms: 0.0,
            recorded: HashMap::new(),
        }
    }
}

// ───────────────────────────── colour temperature ─────────────────────────────

/// Relative RGB gains for a colour temperature (6500 K = 1, 1, 1), after
/// Tanner Helland's fit of the blackbody curve.
pub fn temperature_rgb(kelvin: u32) -> [f64; 3] {
    fn raw(k: f64) -> [f64; 3] {
        let t = k / 100.0;
        let r = if t <= 66.0 { 255.0 } else { 329.698_727_446 * (t - 60.0).powf(-0.133_204_759_2) };
        let g = if t <= 66.0 {
            99.470_802_586_1 * t.ln() - 161.119_568_166_1
        } else {
            288.122_169_528_3 * (t - 60.0).powf(-0.075_514_849_2)
        };
        let b = if t >= 66.0 {
            255.0
        } else if t <= 19.0 {
            0.0
        } else {
            138.517_731_223_1 * (t - 10.0).ln() - 305.044_792_730_7
        };
        [r, g, b].map(|c| (c / 255.0).clamp(0.0, 1.0))
    }
    let k = f64::from(kelvin.clamp(1000, 10000));
    let (c, white) = (raw(k), raw(6500.0));
    [0, 1, 2].map(|i| (c[i] / white[i].max(1e-6)).clamp(0.0, 1.0))
}

/// Gamma ramps of `size` entries per channel for a temperature.
pub fn ramps(size: usize, kelvin: u32) -> Vec<u16> {
    let gains = temperature_rgb(kelvin);
    let mut out = Vec::with_capacity(size * 3);
    for g in gains {
        for i in 0..size {
            let v = i as f64 / (size.max(2) - 1) as f64;
            out.push((v * g * 65535.0).round().clamp(0.0, 65535.0) as u16);
        }
    }
    out
}

/// How warm it should be now (0 = neutral, 1 = fully warm), `minutes`
/// after local midnight.
pub fn night_strength(nl: &NightLight, minutes: u32) -> f64 {
    if !nl.enabled {
        return 0.0;
    }
    if nl.schedule == NightSchedule::Always {
        return 1.0;
    }
    let (Some(from), Some(to)) =
        (neontv_config::validate::parse_hhmm(&nl.from), neontv_config::validate::parse_hhmm(&nl.to))
    else {
        return 0.0;
    };
    let day = 24 * 60;
    let since = |a: u32| (minutes + day - a) % day;
    let span = (to + day - from) % day;
    let ramp = f64::from(nl.transition_min.max(1));
    if since(from) < span {
        // Warm period: ease in after `from`.
        (f64::from(since(from)) / ramp).min(1.0)
    } else {
        // Ease out after `to`.
        let after_to = f64::from(since(to));
        (1.0 - after_to / ramp).max(0.0)
    }
}

impl Neon {
    /// Recompute night light and apply it where no gamma client rules.
    pub fn update_night_light(&mut self) {
        let tm = neontv_assets::clock::local(std::time::SystemTime::now());
        let minutes = tm.hour * 60 + tm.minute;
        let nl = self.cfg.display.night_light.clone();
        let s = night_strength(&nl, minutes);
        let kelvin = (6500.0 + (f64::from(nl.temperature) - 6500.0) * s).round() as u32;
        let changed = kelvin != self.displays.temperature;
        self.displays.temperature = kelvin;
        let mut software = false;
        for o in self.all_outputs() {
            let name = o.name();
            if self.displays.gamma.contains_key(&name) {
                continue;
            }
            match crate::backend::gamma_size(self, &o) {
                Some(size) if size > 0 => {
                    if changed || kelvin != 6500 {
                        let r = ramps(size as usize, kelvin);
                        if let Err(e) = crate::backend::set_gamma(self, &o, &r, "night_light") {
                            tracing::debug!("night light on {name}: {e}");
                            software = true;
                        }
                    }
                }
                _ => software = true,
            }
        }
        // Without ramps: a warm tint whose strength follows the temperature.
        let tint = (software && kelvin < 6500).then(|| {
            let g = temperature_rgb(kelvin);
            let a = ((1.0 - g[2]) * 0.35).clamp(0.0, 0.35) as f32;
            [1.0, 0.55, 0.18, a]
        });
        if tint != self.displays.tint {
            self.displays.tint = tint;
            self.dirty = true;
        }
        if changed {
            self.ipc.emit("display.night_light", json!({"temperature": kelvin, "strength": s}));
        }
    }

    /// `display.list`.
    pub fn display_list(&self) -> Value {
        let cfg = &self.cfg.display;
        let known = crate::backend::known_outputs(self);
        let outputs: Vec<Value> = known
            .iter()
            .map(|k| {
                let screen = self.screens.iter().find(|s| s.name == k.name);
                let oc = cfg.outputs.get(&k.name);
                let out = screen.map(|s| &s.output);
                let mode = out.and_then(Output::current_mode);
                json!({
                    "name": k.name,
                    "make": k.make,
                    "model": k.model,
                    "physical_mm": [k.physical_mm.0, k.physical_mm.1],
                    "enabled": oc.is_none_or(|c| c.enabled),
                    "active": screen.is_some(),
                    "primary": screen.is_some_and(|s| s.primary),
                    "mirror": screen.is_some_and(|s| s.mirror),
                    "x": out.map(|o| o.current_location().x),
                    "y": out.map(|o| o.current_location().y),
                    "width": screen.map(|s| s.rect.w),
                    "height": screen.map(|s| s.rect.h),
                    "scale": out.map(|o| o.current_scale().fractional_scale()),
                    "transform": oc.map(|c| c.transform).unwrap_or_default(),
                    "mode": mode.map(|m| json!({"width": m.size.w, "height": m.size.h, "refresh": f64::from(m.refresh) / 1000.0})),
                    "modes": k.modes.iter().map(|(w, h, r, p)| json!({"width": w, "height": h, "refresh": f64::from(*r) / 1000.0, "preferred": p})).collect::<Vec<_>>(),
                    "channel": screen.and_then(|s| s.channel.clone()),
                    "gamma": self.displays.gamma.contains_key(&k.name).then_some("client")
                        .or_else(|| self.displays.recorded.get(&k.name).map(|(src, _)| src.as_str())),
                })
            })
            .collect();
        json!({
            "layout": cfg.layout,
            "outputs": outputs,
            "night_light": {"enabled": cfg.night_light.enabled, "temperature": self.displays.temperature, "tint": self.displays.tint.is_some()},
        })
    }
}

/// Re-evaluate night light every 30 s.
pub fn start(handle: &smithay::reexports::calloop::LoopHandle<'static, Neon>) -> anyhow::Result<()> {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    handle
        .insert_source(Timer::immediate(), |_, _, neon| {
            neon.update_night_light();
            TimeoutAction::ToDuration(std::time::Duration::from_secs(30))
        })
        .map_err(|e| anyhow::anyhow!("night light timer: {e}"))?;
    Ok(())
}

// ───────────────────────────── wlr-gamma-control ─────────────────────────────

/// A gamma-control object's output and ramp size.
#[derive(Debug)]
pub struct GammaData {
    output: Option<Output>,
    size: u32,
}

impl GlobalDispatch<ZwlrGammaControlManagerV1, ()> for Neon {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZwlrGammaControlManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrGammaControlManagerV1, ()> for Neon {
    fn request(
        neon: &mut Self,
        _: &Client,
        _: &ZwlrGammaControlManagerV1,
        request: zwlr_gamma_control_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let zwlr_gamma_control_manager_v1::Request::GetGammaControl { id, output } = request else { return };
        let output = Output::from_resource(&output);
        let size = output.as_ref().and_then(|o| crate::backend::gamma_size(neon, o)).unwrap_or(0);
        let name = output.as_ref().map(Output::name);
        let ctl = data_init.init(id, GammaData { output, size });
        match name {
            Some(n) if size > 0 && !neon.displays.gamma.contains_key(&n) => {
                ctl.gamma_size(size);
                neon.displays.gamma.insert(n, ctl);
            }
            // No ramps here, or another client has them.
            _ => ctl.failed(),
        }
    }
}

impl Dispatch<ZwlrGammaControlV1, GammaData> for Neon {
    fn request(
        neon: &mut Self,
        _: &Client,
        ctl: &ZwlrGammaControlV1,
        request: zwlr_gamma_control_v1::Request,
        data: &GammaData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let zwlr_gamma_control_v1::Request::SetGamma { fd } = request else { return };
        let Some(output) = data.output.clone() else { return };
        let owner = neon.displays.gamma.get(&output.name()) == Some(ctl);
        if !owner {
            return;
        }
        let mut bytes = vec![0u8; data.size as usize * 3 * 2];
        let mut file = std::fs::File::from(fd);
        if file.read_exact(&mut bytes).is_err() {
            ctl.post_error(zwlr_gamma_control_v1::Error::InvalidGamma, "the gamma ramps could not be read");
            return;
        }
        let ramps: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_ne_bytes([c[0], c[1]])).collect();
        if let Err(e) = crate::backend::set_gamma(neon, &output, &ramps, "client") {
            tracing::warn!("gamma on {}: {e}", output.name());
            neon.displays.gamma.remove(&output.name());
            ctl.failed();
        }
    }

    fn destroyed(neon: &mut Self, _: ClientId, ctl: &ZwlrGammaControlV1, data: &GammaData) {
        let Some(output) = &data.output else { return };
        let name = output.name();
        if neon.displays.gamma.get(&name) == Some(ctl) {
            neon.displays.gamma.remove(&name);
            // Back to night light (or neutral).
            neon.displays.temperature = 0;
            neon.update_night_light();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temperatures() {
        let n = temperature_rgb(6500);
        assert!(n.iter().all(|c| (c - 1.0).abs() < 1e-9));
        let w = temperature_rgb(3000);
        assert!((w[0] - 1.0).abs() < 1e-9 && w[1] < 0.85 && w[2] < 0.6 && w[1] > w[2]);
        let r = ramps(4, 6500);
        assert_eq!(r, [0, 21845, 43690, 65535, 0, 21845, 43690, 65535, 0, 21845, 43690, 65535]);
        assert!(ramps(256, 3000)[256 * 2 + 255] < 40000, "blue is cut");
    }

    #[test]
    fn schedule() {
        let mut nl = NightLight { enabled: true, schedule: NightSchedule::Times, ..NightLight::default() };
        // 20:00–07:00, 30 min transitions.
        assert_eq!(night_strength(&nl, 12 * 60), 0.0);
        assert_eq!(night_strength(&nl, 20 * 60), 0.0);
        assert!((night_strength(&nl, 20 * 60 + 15) - 0.5).abs() < 1e-9);
        assert_eq!(night_strength(&nl, 23 * 60), 1.0);
        assert_eq!(night_strength(&nl, 3 * 60), 1.0);
        assert!((night_strength(&nl, 7 * 60 + 15) - 0.5).abs() < 1e-9);
        assert_eq!(night_strength(&nl, 8 * 60), 0.0);
        nl.schedule = NightSchedule::Always;
        assert_eq!(night_strength(&nl, 12 * 60), 1.0);
        nl.enabled = false;
        assert_eq!(night_strength(&nl, 23 * 60), 0.0);
    }
}
