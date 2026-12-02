//! Telemetry visuals: the System Monitor tile and dashboard, per-channel
//! process strips (Advanced) and the metric chips row (Advanced/Expert).

use super::{Palette, Scene, faded, panel_nine, px};
use crate::telemetry::Telemetry;
use neontv_assets::AssetEngine;
use neontv_assets::draw::GraphStyle;
use neontv_config::Config;
use neontv_config::types::{Anchor, Color, FontSpec};
use neontv_grid::Rect;
use neontv_telemetry::{human_bytes, human_rate, temperature};
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer};

/// Maps rectangles laid out for a container at rest (`base`) into the
/// container as drawn (`drawn`), e.g. a tile while it grows on hover.
#[derive(Clone, Copy)]
struct Map {
    base: Rect,
    drawn: Rect,
}

impl Map {
    fn rect(&self, r: Rect) -> Rect {
        let kx = self.drawn.w / self.base.w.max(1.0);
        let ky = self.drawn.h / self.base.h.max(1.0);
        Rect::new(self.drawn.x + (r.x - self.base.x) * kx, self.drawn.y + (r.y - self.base.y) * ky, r.w * kx, r.h * ky)
    }

    /// A point (for text drawn at its natural size).
    fn at(&self, x: f64, y: f64) -> (f64, f64) {
        let r = self.rect(Rect::new(x, y, 0.0, 0.0));
        (r.x, r.y)
    }
}

/// One metric ready to show.
struct Metric {
    label: &'static str,
    value: String,
    series: Vec<f32>,
    color: Color,
}

fn pct(v: f32) -> String {
    format!("{:.0}%", v * 100.0)
}

fn metric(name: &str, tel: &Telemetry, cfg: &Config, pal: &Palette) -> Option<Metric> {
    let s = tel.latest.as_ref()?;
    let h = &tel.history;
    let fahrenheit = cfg.telemetry.temperature_unit == neontv_config::schema::TempUnit::Fahrenheit;
    let na = || "n/a".to_owned();
    Some(match name {
        "cpu" => Metric { label: "CPU", value: pct(s.cpu), series: h.get("cpu"), color: pal.accent },
        "gpu" => {
            Metric { label: "GPU", value: s.gpu.map_or_else(na, pct), series: h.get("gpu"), color: pal.accent_alt }
        }
        "memory" => {
            Metric { label: "MEM", value: human_bytes(s.mem_used), series: h.get("memory"), color: pal.success }
        }
        "temperature" => Metric {
            label: "TEMP",
            value: s.cpu_temp.map_or_else(na, |t| temperature(t, fahrenheit)),
            series: h.over("temperature", 100.0),
            color: pal.warning,
        },
        "network" => Metric {
            label: "NET",
            value: format!("↓{} ↑{}", human_rate(s.net_rx), human_rate(s.net_tx)),
            series: h.scaled("network", 4096.0),
            color: pal.accent_alt,
        },
        "disk" => Metric {
            label: "DISK",
            value: format!("R {} W {}", human_rate(s.disk_read), human_rate(s.disk_write)),
            series: h.scaled("disk", 65536.0),
            color: pal.text_dim,
        },
        "frame_time" => Metric {
            label: "FRAME",
            value: tel.frame_ms.map_or_else(|| "idle".into(), |(avg, max)| format!("{avg:.1}/{max:.1} ms")),
            series: h.scaled("frame_time", 16.7),
            color: pal.accent,
        },
        "ipc" => Metric {
            label: "IPC",
            value: tel.ipc_rate.map_or_else(|| "…".into(), |r| format!("{r:.0} msg/s")),
            series: h.scaled("ipc", 10.0),
            color: pal.accent_alt,
        },
        "fps" => {
            Metric { label: "FPS", value: format!("{:.0}", tel.fps), series: h.scaled("fps", 60.0), color: pal.success }
        }
        _ => return None,
    })
}

/// Shared drawing helpers.
struct Ctx<'a, 'b, R>
where
    R: Renderer + ImportAll + ImportMem,
{
    sc: &'a mut Scene<'b, R>,
    assets: &'a mut AssetEngine,
    cfg: &'a Config,
    style: GraphStyle,
}

impl<R> Ctx<'_, '_, R>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    /// A graph rasterised at `base` size (logical) and drawn into `dst`.
    fn graph(&mut self, key: &str, values: &[f32], base: (f64, f64), dst: Rect, color: Color, alpha: f64) {
        if values.is_empty() {
            return;
        }
        let s = self.sc.scale;
        if let Some(r) = self.assets.graph(values, px(base.0, s), px(base.1, s), color, self.style) {
            self.sc.image(key, &r, dst, alpha);
        }
    }

    /// Text at its natural size; returns its logical size.
    #[allow(clippy::too_many_arguments)]
    fn text(
        &mut self,
        key: &str,
        text: &str,
        spec: &FontSpec,
        role: &str,
        color: Color,
        x: f64,
        y: f64,
        alpha: f64,
    ) -> (f64, f64) {
        let Some(r) = self.assets.text(text, spec, role, self.sc.scale, color, None) else { return (0.0, 0.0) };
        let size = self.sc.natural(&r);
        self.sc.image_at(key, &r, x, y, alpha);
        size
    }

    fn measure(&mut self, text: &str, spec: &FontSpec, role: &str, color: Color) -> (f64, f64) {
        self.assets.text(text, spec, role, self.sc.scale, color, None).map(|r| self.sc.natural(&r)).unwrap_or_default()
    }

    fn panel(&mut self, key: &str, rect: Rect, radius: f64, fill: Color, alpha: f64) {
        if let Some(p) = panel_nine(self.assets, radius, self.sc.scale, fill) {
            self.sc.nine(key, &p, rect, alpha, true);
        }
    }
}

/// The System Monitor tile: live CPU and memory graphs. Returns false when
/// there is no sample yet (the caller draws the icon instead).
#[allow(clippy::too_many_arguments)]
pub(super) fn monitor_tile<R>(
    sc: &mut Scene<'_, R>,
    assets: &mut AssetEngine,
    cfg: &Config,
    pal: &Palette,
    tel: &Telemetry,
    key: &str,
    drawn: Rect,
    tile: (f64, f64),
    pad: f64,
    alpha: f64,
) -> bool
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    let (Some(cpu), Some(mem)) = (metric("cpu", tel, cfg, pal), metric("memory", tel, cfg, pal)) else { return false };
    let style = cfg.telemetry.graph_style.into();
    let mut c = Ctx { sc, assets, cfg, style };
    let base = Rect::new(0.0, 0.0, tile.0, tile.1);
    let map = Map { base, drawn };
    let inner = base.inset(pad + 10.0, pad + 12.0, pad + 10.0, pad + 12.0);
    let row_h = inner.h / 2.0;
    for (i, m) in [cpu, mem].iter().enumerate() {
        let top = inner.y + row_h * i as f64;
        let (x, y) = map.at(inner.x, top);
        let (lw, lh) = c.text(&format!("{key}/m{i}/label"), m.label, &c.cfg.fonts.ui, "ui", pal.text_dim, x, y, alpha);
        let (vx, _) = map.at(inner.x, top);
        c.text(&format!("{key}/m{i}/value"), &m.value, &c.cfg.fonts.label, "label", pal.text, vx + lw + 8.0, y, alpha);
        let g = Rect::new(inner.x, top + lh + 2.0, inner.w, (row_h - lh - 8.0).max(4.0));
        c.graph(&format!("{key}/m{i}/graph"), &m.series, (g.w, g.h), map.rect(g), m.color, alpha);
    }
    true
}

/// Advanced mode: a strip on a channel tile with its process tree's CPU
/// graph and memory.
#[allow(clippy::too_many_arguments)]
pub(super) fn process_strip<R>(
    sc: &mut Scene<'_, R>,
    assets: &mut AssetEngine,
    cfg: &Config,
    pal: &Palette,
    tel: &Telemetry,
    key: &str,
    pid: u32,
    drawn: Rect,
    tile: (f64, f64),
    pad: f64,
    alpha: f64,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    let Some(p) = tel.latest.as_ref().and_then(|s| s.procs.get(&pid)) else { return };
    let style = cfg.telemetry.graph_style.into();
    let mut c = Ctx { sc, assets, cfg, style };
    let base = Rect::new(0.0, 0.0, tile.0, tile.1);
    let map = Map { base, drawn };
    let strip = Rect::new(pad + 6.0, pad + 6.0, tile.0 - 2.0 * pad - 12.0, (tile.1 * 0.24).max(24.0));
    c.panel(&format!("{key}/strip"), map.rect(strip), 8.0, faded(pal.background, 0.78), alpha);
    let text = format!("{} · {}", pct(p.cpu), human_bytes(p.rss));
    let (tw, th) = c.measure(&text, &c.cfg.fonts.ui, "ui", pal.text);
    let (x, y) = map.at(strip.x + 10.0, strip.y + (strip.h - th) / 2.0);
    c.text(&format!("{key}/strip/text"), &text, &c.cfg.fonts.ui, "ui", pal.text, x, y, alpha);
    let gx = strip.x + 20.0 + tw;
    let g = Rect::new(gx, strip.y + 4.0, (strip.right() - 8.0 - gx).max(8.0), strip.h - 8.0);
    let series = tel.history.scaled(&format!("proc/{pid}"), 1.0);
    c.graph(&format!("{key}/strip/graph"), &series, (g.w, g.h), map.rect(g), pal.accent, alpha);
}

/// Advanced/Expert: a row of metric chips at `telemetry.placement`.
pub(super) fn chips<R>(
    sc: &mut Scene<'_, R>,
    assets: &mut AssetEngine,
    cfg: &Config,
    pal: &Palette,
    tel: &Telemetry,
    area: Rect,
    alpha: f64,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    let mut names: Vec<&str> = cfg.telemetry.metrics.iter().map(String::as_str).collect();
    if cfg.telemetry.ipc_monitor && !names.contains(&"ipc") {
        names.push("ipc");
    }
    if cfg.render.debug.fps_overlay && !names.contains(&"fps") {
        names.push("fps");
    }
    let metrics: Vec<Metric> = names.iter().filter_map(|n| metric(n, tel, cfg, pal)).collect();
    if metrics.is_empty() {
        return;
    }
    let style = cfg.telemetry.graph_style.into();
    let mut c = Ctx { sc, assets, cfg, style };
    const H: f64 = 34.0;
    const GAP: f64 = 8.0;
    const GRAPH: (f64, f64) = (64.0, 20.0);
    // Measure, then wrap into rows that fit the area.
    let sized: Vec<(Metric, f64, f64)> = metrics
        .into_iter()
        .map(|m| {
            let lw = c.measure(m.label, &c.cfg.fonts.ui, "ui", pal.text_dim).0;
            let vw = c.measure(&m.value, &c.cfg.fonts.ui, "ui", pal.text).0.max(44.0);
            let w = 10.0 + lw + 6.0 + vw + 8.0 + GRAPH.0 + 10.0;
            (m, lw, w)
        })
        .collect();
    let max_w = (area.w - 48.0).max(120.0);
    let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
    let mut width = 0.0;
    for (i, (_, _, w)) in sized.iter().enumerate() {
        let row = rows.last_mut().expect("one row");
        if !row.is_empty() && width + GAP + w > max_w {
            rows.push(vec![i]);
            width = *w;
        } else {
            width += if row.is_empty() { *w } else { GAP + w };
            row.push(i);
        }
    }
    let row_w = |r: &Vec<usize>| r.iter().map(|i| sized[*i].2).sum::<f64>() + GAP * (r.len().saturating_sub(1)) as f64;
    let block_w = rows.iter().map(row_w).fold(0.0, f64::max);
    let block_h = rows.len() as f64 * (H + 6.0) - 6.0;
    let p = &cfg.telemetry.placement;
    let block = neontv_grid::layout::place(area, p, block_w, block_h);
    for (ri, row) in rows.iter().enumerate() {
        let w = row_w(row);
        let mut x = match p.anchor {
            Anchor::TopRight | Anchor::Right | Anchor::BottomRight => block.right() - w,
            Anchor::Top | Anchor::Bottom | Anchor::Center | Anchor::Pointer => block.center().x - w / 2.0,
            _ => block.x,
        };
        let y = block.y + ri as f64 * (H + 6.0);
        for i in row {
            let (m, lw, cw) = &sized[*i];
            let key = format!("chip/{}", m.label);
            c.panel(&key, Rect::new(x, y, *cw, H), 10.0, faded(pal.surface, 0.86), alpha);
            let th = c.measure(m.label, &c.cfg.fonts.ui, "ui", pal.text_dim).1;
            let ty = y + (H - th) / 2.0;
            c.text(&format!("{key}/label"), m.label, &c.cfg.fonts.ui, "ui", pal.text_dim, x + 10.0, ty, alpha);
            c.text(&format!("{key}/value"), &m.value, &c.cfg.fonts.ui, "ui", pal.text, x + 16.0 + lw, ty, alpha);
            let g = Rect::new(x + cw - 10.0 - GRAPH.0, y + (H - GRAPH.1) / 2.0, GRAPH.0, GRAPH.1);
            c.graph(&format!("{key}/graph"), &m.series, GRAPH, g, m.color, alpha);
            x += cw + GAP;
        }
    }
}

/// The System Monitor channel opened: a full-screen dashboard.
#[allow(clippy::too_many_arguments)]
pub(super) fn dashboard<R>(
    sc: &mut Scene<'_, R>,
    assets: &mut AssetEngine,
    cfg: &Config,
    pal: &Palette,
    tel: &Telemetry,
    base: Rect,
    drawn: Rect,
    alpha: f64,
) -> bool
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    let Some(s) = tel.latest.as_ref() else { return false };
    let style = cfg.telemetry.graph_style.into();
    let mut c = Ctx { sc, assets, cfg, style };
    let map = Map { base, drawn };
    let area = base.inset(96.0, 64.0, 48.0, 64.0);
    let gap = 24.0;
    let (cols, rows) = (3.0, 2.0);
    let cw = (area.w - gap * (cols - 1.0)) / cols;
    let ch = (area.h - gap * (rows - 1.0)) / rows;
    let card = |i: usize| {
        let (col, row) = ((i % 3) as f64, (i / 3) as f64);
        Rect::new(area.x + col * (cw + gap), area.y + row * (ch + gap), cw, ch)
    };
    let fahrenheit = cfg.telemetry.temperature_unit == neontv_config::schema::TempUnit::Fahrenheit;
    let mut big = cfg.fonts.title.clone();
    big.size *= 1.3;

    // Card frame, title and headline value; returns the area left for a graph.
    let head = |c: &mut Ctx<'_, '_, R>, i: usize, title: &str, value: &str, sub: &str| -> Rect {
        let r = card(i);
        c.panel(&format!("dash/{i}"), map.rect(r), 16.0, faded(pal.surface_alt, 0.92), alpha);
        let (x, y) = map.at(r.x + 24.0, r.y + 20.0);
        let (_, th) = c.text(&format!("dash/{i}/title"), title, &c.cfg.fonts.ui, "ui", pal.text_dim, x, y, alpha);
        let (vw, vh) = c.text(&format!("dash/{i}/value"), value, &big, "title", pal.text, x, y + th + 2.0, alpha);
        if !sub.is_empty() {
            let sy = y + th + 2.0 + vh - c.measure(sub, &c.cfg.fonts.ui, "ui", pal.text_dim).1 - 4.0;
            c.text(&format!("dash/{i}/sub"), sub, &c.cfg.fonts.ui, "ui", pal.text_dim, x + vw + 12.0, sy, alpha);
        }
        let top = r.y + 20.0 + th + vh + 16.0;
        Rect::new(r.x + 24.0, top, r.w - 48.0, (r.bottom() - 20.0 - top).max(8.0))
    };

    // CPU
    let g = head(&mut c, 0, "Processor", &pct(s.cpu), &format!("{} cores", s.cores.len()));
    c.graph("dash/0/graph", &tel.history.get("cpu"), (g.w, g.h), map.rect(g), pal.accent, alpha);

    // Cores
    let busiest = s.cores.iter().copied().fold(0.0, f32::max);
    let g = head(&mut c, 1, "Cores", &format!("{} busiest", pct(busiest)), "");
    let n = s.cores.len().max(1);
    let per_col = n.min(8);
    let ncols = n.div_ceil(per_col);
    let bw = (g.w - 12.0 * (ncols as f64 - 1.0)) / ncols as f64;
    let bh = (g.h / per_col as f64 - 8.0).clamp(3.0, 28.0);
    for (i, load) in s.cores.iter().enumerate() {
        let (col, row) = ((i / per_col) as f64, (i % per_col) as f64);
        let r = Rect::new(g.x + col * (bw + 12.0), g.y + row * (bh + 8.0), bw, bh);
        if let Some(b) = c.assets.bar(px(r.w, c.sc.scale), px(r.h, c.sc.scale), *load, pal.accent, pal.progress_track) {
            c.sc.image(&format!("dash/1/core{i}"), &b, map.rect(r), alpha);
        }
    }

    // Memory
    let swap = if s.swap_total > 0 {
        format!("of {} · swap {}", human_bytes(s.mem_total), human_bytes(s.swap_used))
    } else {
        format!("of {}", human_bytes(s.mem_total))
    };
    let g = head(&mut c, 2, "Memory", &human_bytes(s.mem_used), &swap);
    c.graph("dash/2/graph", &tel.history.get("memory"), (g.w, g.h), map.rect(g), pal.success, alpha);

    // GPU
    let gpu_value = s.gpu.map_or_else(|| "n/a".to_owned(), pct);
    let gpu_sub = match (s.gpu, s.gpu_temp) {
        (None, None) => "not reported by this driver".to_owned(),
        (_, Some(t)) => temperature(t, fahrenheit),
        _ => String::new(),
    };
    let g = head(&mut c, 3, "Graphics", &gpu_value, &gpu_sub);
    c.graph("dash/3/graph", &tel.history.get("gpu"), (g.w, g.h), map.rect(g), pal.accent_alt, alpha);

    // Temperature
    let t_value = s.cpu_temp.map_or_else(|| "n/a".to_owned(), |t| temperature(t, fahrenheit));
    let t_sub = if s.cpu_temp.is_none() { "no CPU sensor found" } else { "hottest CPU sensor" };
    let g = head(&mut c, 4, "Temperature", &t_value, t_sub);
    c.graph("dash/4/graph", &tel.history.over("temperature", 100.0), (g.w, g.h), map.rect(g), pal.warning, alpha);

    // Network and disk
    let g = head(&mut c, 5, "Network", &format!("↓{} ↑{}", human_rate(s.net_rx), human_rate(s.net_tx)), "");
    let half = Rect::new(g.x, g.y, g.w, (g.h - 28.0) / 2.0);
    c.graph(
        "dash/5/net",
        &tel.history.scaled("network", 4096.0),
        (half.w, half.h),
        map.rect(half),
        pal.accent_alt,
        alpha,
    );
    let label = format!("Disk  R {}  W {}", human_rate(s.disk_read), human_rate(s.disk_write));
    let (x, y) = map.at(g.x, half.bottom() + 4.0);
    c.text("dash/5/disk", &label, &c.cfg.fonts.ui, "ui", pal.text_dim, x, y, alpha);
    let lower = Rect::new(g.x, half.bottom() + 28.0, g.w, half.h);
    c.graph(
        "dash/5/diskg",
        &tel.history.scaled("disk", 65536.0),
        (lower.w, lower.h),
        map.rect(lower),
        pal.text_dim,
        alpha,
    );

    // Title centred over the cards (clear of the back button).
    let (tw, _) = c.measure("System Monitor", &c.cfg.fonts.title, "title", pal.text);
    let (x, y) = map.at(base.center().x, base.y + 36.0);
    c.text("dash/title", "System Monitor", &c.cfg.fonts.title, "title", pal.text, x - tw / 2.0, y, alpha);
    true
}

/// Audio Visualizer: spectrum bars in a container laid out at rest as
/// `base` and drawn as `drawn`, leaving `margin` (fractions of the height and
/// width) free around them.
#[allow(clippy::too_many_arguments)]
pub(super) fn spectrum<R>(
    sc: &mut Scene<'_, R>,
    assets: &mut AssetEngine,
    pal: &Palette,
    bands: &[f32],
    key: &str,
    base: Rect,
    drawn: Rect,
    margin: (f64, f64),
    alpha: f64,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    if bands.is_empty() {
        return;
    }
    let (my, mx) = (base.h * margin.0, base.w * margin.1);
    let area = base.inset(my, mx, my, mx);
    let map = Map { base, drawn };
    let s = sc.scale;
    if let Some(r) = assets.spectrum(bands, px(area.w, s), px(area.h, s), pal.accent_alt, pal.accent) {
        sc.image(key, &r, map.rect(area), alpha);
    }
}
