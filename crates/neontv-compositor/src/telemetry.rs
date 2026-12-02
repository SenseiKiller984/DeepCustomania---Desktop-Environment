//! Telemetry in the compositor: sampling on a timer while something shows
//! it, history for graphs, `telemetry.sample` events and the `telemetry`
//! IPC namespace.

use crate::state::Neon;
use neontv_config::schema::ChannelKind;
use neontv_grid::View;
use neontv_telemetry::{History, Sample, Sampler};
use serde_json::{Value, json};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::Resource;
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Debug)]
pub struct Telemetry {
    sampler: Sampler,
    pub history: History,
    pub latest: Option<Sample>,
    /// Frames per second over the last sample interval.
    pub fps: f64,
    /// Average and worst frame time (ms) over the last interval.
    pub frame_ms: Option<(f64, f64)>,
    /// Bus messages per second (from `neontv.stats`).
    pub ipc_rate: Option<f64>,
    ipc_prev: Option<(f64, u64)>,
    /// Client pid of each channel's main window at the last sample.
    pub channel_pids: BTreeMap<String, u32>,
    last_sample_ms: f64,
}

impl Telemetry {
    pub fn new(history_len: u32) -> Self {
        Self {
            sampler: Sampler::new(),
            history: History::new(history_len as usize),
            latest: None,
            fps: 0.0,
            frame_ms: None,
            ipc_rate: None,
            ipc_prev: None,
            channel_pids: BTreeMap::new(),
            last_sample_ms: f64::NEG_INFINITY,
        }
    }
}

/// Start the sampling timer.
pub fn start(handle: &LoopHandle<'static, Neon>) -> anyhow::Result<()> {
    handle
        .insert_source(Timer::immediate(), |_, _, neon: &mut Neon| {
            neon.sample_telemetry();
            neon.renew_visualizer();
            // Tick often enough to renew the visualizer lease; samples are
            // taken at `telemetry.sample_interval_ms`.
            let ms = neon.cfg.telemetry.sample_interval_ms.clamp(100, 60_000).min(1000);
            TimeoutAction::ToDuration(Duration::from_millis(u64::from(ms)))
        })
        .map_err(|e| anyhow::anyhow!("cannot start the telemetry timer: {e}"))?;
    Ok(())
}

impl Neon {
    /// Telemetry is shown somewhere: enabled in the configuration (Advanced
    /// and Expert modes), a System Monitor tile on the visible page, or the
    /// System Monitor channel open.
    pub fn telemetry_wanted(&self) -> bool {
        if self.cfg.telemetry.enabled {
            return true;
        }
        let focused = match self.grid.view() {
            View::Focus(id) => Some(id.as_str()),
            _ => None,
        };
        self.grid
            .channels
            .iter()
            .any(|c| c.kind == ChannelKind::Monitor && (c.page == self.grid.page() || focused == Some(c.id.as_str())))
    }

    /// Keep the sound service's visualizer capture running while an Audio
    /// Visualizer tile is on screen or its channel is open.
    pub fn renew_visualizer(&mut self) {
        if !self.cfg.audio.visualizer.enabled {
            return;
        }
        let now = self.now();
        let focused = match self.grid.view() {
            View::Focus(id) => Some(id.as_str()),
            _ => None,
        };
        let page = self.grid.page();
        let grid_visible = self.grid.frame(now).grid_opacity > 0.001;
        let shown = self.grid.channels.iter().any(|c| {
            c.kind == ChannelKind::Visualizer && ((grid_visible && c.page == page) || focused == Some(c.id.as_str()))
        });
        if shown && now - self.visualizer_lease_ms >= 2000.0 {
            self.visualizer_lease_ms = now;
            self.ipc.call_quietly("sound.visualizer", json!({"active": true}));
        }
    }

    /// The client pid behind a window.
    pub fn window_pid(&self, id: neontv_grid::WindowId) -> Option<u32> {
        let e = self.windows.get(&id)?;
        let client = e.window.toplevel()?.wl_surface().client()?;
        client.get_credentials(&self.display_handle).ok().and_then(|c| u32::try_from(c.pid).ok())
    }

    pub fn sample_telemetry(&mut self) {
        if !self.telemetry_wanted() {
            if self.telemetry.latest.take().is_some() {
                self.dirty = true;
            }
            return;
        }
        let now = self.now();
        let interval = f64::from(self.cfg.telemetry.sample_interval_ms.clamp(100, 60_000));
        // Timer ticks may come early (they also renew the visualizer lease).
        if now - self.telemetry.last_sample_ms < interval - 50.0 {
            return;
        }
        self.telemetry.last_sample_ms = now;
        let pids: BTreeMap<String, u32> = self
            .grid
            .channels
            .iter()
            .filter_map(|c| Some((c.id.clone(), self.window_pid(c.main_window()?)?)))
            .collect();
        let roots: Vec<u32> = pids.values().copied().collect();
        let t = &mut self.telemetry;
        let sample = t.sampler.sample(&roots);
        t.history.set_capacity(self.cfg.telemetry.history_len.max(2) as usize);
        t.history.record(&sample);
        if let Some((fps, avg, max)) = self.frame_stats.take_interval(now) {
            t.fps = fps;
            t.frame_ms = Some((avg, max));
            t.history.push("frame_time", avg as f32);
            t.history.push("fps", fps as f32);
        }
        if let Some(rate) = t.ipc_rate {
            t.history.push("ipc", rate as f32);
        }
        t.channel_pids = pids;
        t.latest = Some(sample);
        if self.cfg.telemetry.ipc_monitor {
            self.ipc.request_stats();
        }
        if self.cfg.telemetry.enabled {
            let data = self.telemetry_json(false);
            self.ipc.emit("telemetry.sample", data);
        }
        self.dirty = true;
    }

    /// A `neontv.stats` answer: turn the message counters into a rate.
    pub fn on_ipc_stats(&mut self, stats: &Value) {
        let total: u64 =
            ["messages_in", "messages_out"].iter().filter_map(|k| stats.get(k).and_then(Value::as_u64)).sum();
        let now = self.now();
        let t = &mut self.telemetry;
        if let Some((at, prev)) = t.ipc_prev
            && now > at
        {
            t.ipc_rate = Some(total.saturating_sub(prev) as f64 * 1000.0 / (now - at));
        }
        t.ipc_prev = Some((now, total));
    }

    /// The latest sample (and optionally the history) as JSON.
    pub fn telemetry_json(&self, history: bool) -> Value {
        let t = &self.telemetry;
        let mut v = json!({
            "enabled": self.cfg.telemetry.enabled,
            "sampling": self.telemetry_wanted(),
            "sample": t.latest,
            "fps": t.fps,
            "frame_ms": t.frame_ms.map(|(avg, max)| json!({"avg": avg, "max": max})),
            "ipc_rate": t.ipc_rate,
            "channels": t.channel_pids,
        });
        if history {
            v["history"] = t.history.to_json();
        }
        v
    }
}
