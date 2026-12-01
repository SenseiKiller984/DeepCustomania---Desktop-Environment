//! Turning the grid's [`Frame`](neontv_grid::Frame) into smithay render
//! elements, generic over the renderer (pixman for headless, GLES on
//! hardware).
//!
//! Phase 2 draws the shell with solid shapes in theme colours; textured
//! frames, icons and text arrive with the Phase 3 asset engine.

use crate::state::{Neon, Placed};
use neontv_config::Config;
use neontv_config::schema::{ChannelKind, EmptySlot, HomeSurface, PreviewKind};
use neontv_config::types::Color;
use neontv_grid::{Rect, Target};
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::utils::{CropRenderElement, RescaleRenderElement};
use smithay::backend::renderer::element::{AsRenderElements, Id, Kind};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::{Color32F, ImportAll, ImportMem, Renderer};
use smithay::desktop::layer_map_for_output;
use smithay::input::pointer::CursorImageStatus;
use smithay::output::Output;
use smithay::utils::{Physical, Point, Rectangle, Scale};
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

smithay::backend::renderer::element::render_elements! {
    #[allow(missing_debug_implementations)]
    pub NeonElement<R> where R: ImportAll + ImportMem;
    Surface=WaylandSurfaceRenderElement<R>,
    Scaled=CropRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<R>>>,
    Solid=SolidColorRenderElement,
}

/// Straight-alpha RGBA.
pub type Rgba = [f32; 4];

fn rgba(hex: &str) -> Rgba {
    hex.parse::<Color>().map(|c| c.to_f32()).unwrap_or([1.0, 0.0, 1.0, 1.0])
}

fn mix(a: Rgba, b: Rgba, t: f64) -> Rgba {
    let t = t.clamp(0.0, 1.0) as f32;
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, a[3] + (b[3] - a[3]) * t]
}

fn with_alpha(c: Rgba, a: f64) -> Rgba {
    [c[0], c[1], c[2], c[3] * a.clamp(0.0, 1.0) as f32]
}

/// Premultiply for smithay.
pub fn premul(c: Rgba) -> Color32F {
    Color32F::new(c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3])
}

/// The theme palette: built-in `neon-default` values with
/// `theme.overrides` applied. (Theme packs replace the defaults in Phase 3.)
#[derive(Clone, Debug)]
pub struct Palette {
    pub background: Rgba,
    pub surface: Rgba,
    pub surface_alt: Rgba,
    pub text: Rgba,
    pub text_dim: Rgba,
    pub accent: Rgba,
    pub accent_alt: Rgba,
    pub tile_frame: Rgba,
    pub tile_glow: Rgba,
    pub button: Rgba,
    pub success: Rgba,
    pub warning: Rgba,
    pub selection: Rgba,
}

impl Palette {
    pub fn from_config(cfg: &Config) -> Self {
        let mut p = Self {
            background: rgba("#07060d"),
            surface: rgba("#12101c"),
            surface_alt: rgba("#1b1830"),
            text: rgba("#f2ecff"),
            text_dim: rgba("#9c94b8"),
            accent: rgba("#ff2bd6"),
            accent_alt: rgba("#00e5ff"),
            tile_frame: rgba("#3a3360"),
            tile_glow: rgba("#ff2bd6"),
            button: rgba("#1b1830"),
            success: rgba("#39ff14"),
            warning: rgba("#ffb020"),
            selection: rgba("#ff2bd655"),
        };
        for (token, color) in &cfg.theme.overrides {
            let c = color.to_f32();
            let slot = match token.as_str() {
                "background" => &mut p.background,
                "surface" => &mut p.surface,
                "surface_alt" => &mut p.surface_alt,
                "text" => &mut p.text,
                "text_dim" => &mut p.text_dim,
                "accent" => &mut p.accent,
                "accent_alt" => &mut p.accent_alt,
                "tile_frame" => &mut p.tile_frame,
                "tile_glow" => &mut p.tile_glow,
                "button" => &mut p.button,
                "success" => &mut p.success,
                "warning" => &mut p.warning,
                "selection" => &mut p.selection,
                _ => continue,
            };
            *slot = c;
        }
        if cfg.theme.background.kind == neontv_config::schema::BackgroundKind::Color {
            p.background = cfg.theme.background.color.to_f32();
        }
        p
    }

    fn kind_color(&self, kind: ChannelKind) -> Rgba {
        match kind {
            ChannelKind::Store => self.accent,
            ChannelKind::Files => self.accent_alt,
            ChannelKind::Settings => self.text_dim,
            ChannelKind::Monitor => self.success,
            ChannelKind::Visualizer => self.warning,
            ChannelKind::App => self.surface_alt,
        }
    }
}

/// A cached shape: element id, commit counter, last geometry and colour bits.
type PaintItem = (Id, CommitCounter, Rectangle<i32, Physical>, [u32; 4]);

/// Solid-colour elements with stable ids, so unchanged shapes cause no damage.
#[derive(Debug, Default)]
pub struct Painter {
    items: HashMap<String, PaintItem>,
    used: HashSet<String>,
}

impl Painter {
    fn begin(&mut self) {
        self.used.clear();
    }

    fn end(&mut self) {
        let used = &self.used;
        self.items.retain(|k, _| used.contains(k));
    }

    fn rect(&mut self, key: String, geo: Rectangle<i32, Physical>, color: Rgba) -> Option<SolidColorRenderElement> {
        if geo.size.w <= 0 || geo.size.h <= 0 || color[3] <= 0.001 {
            return None;
        }
        let bits = color.map(f32::to_bits);
        let entry = self.items.entry(key.clone()).or_insert_with(|| (Id::new(), CommitCounter::default(), geo, bits));
        if entry.2 != geo || entry.3 != bits {
            entry.1.increment();
            entry.2 = geo;
            entry.3 = bits;
        }
        self.used.insert(key);
        Some(SolidColorRenderElement::new(entry.0.clone(), geo, entry.1, premul(color), Kind::Unspecified))
    }
}

/// Per-second frame statistics (for `compositor.frame` events).
#[derive(Debug, Default)]
pub struct FrameStats {
    frames: u32,
    total_ms: f64,
    max_ms: f64,
    window_start: f64,
}

impl FrameStats {
    /// Record one frame; returns `(fps, avg_ms, max_ms)` once per second.
    pub fn record(&mut self, now: f64, render_ms: f64) -> Option<(f64, f64, f64)> {
        if self.frames == 0 {
            self.window_start = now;
        }
        self.frames += 1;
        self.total_ms += render_ms;
        self.max_ms = self.max_ms.max(render_ms);
        let span = now - self.window_start;
        if span >= 1000.0 {
            let out = (f64::from(self.frames) * 1000.0 / span, self.total_ms / f64::from(self.frames), self.max_ms);
            *self = Self::default();
            return Some(out);
        }
        None
    }
}

fn phys(r: Rect, scale: f64) -> Rectangle<i32, Physical> {
    let (x, y, w, h) = Rect::new(r.x * scale, r.y * scale, r.w * scale, r.h * scale).round();
    Rectangle::new((x, y).into(), (w, h).into())
}

struct Scene<'a, R: Renderer + ImportAll + ImportMem> {
    painter: &'a mut Painter,
    scale: f64,
    /// Back-to-front draw list.
    items: Vec<NeonElement<R>>,
}

impl<R> Scene<'_, R>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    fn rect(&mut self, key: impl Into<String>, r: Rect, color: Rgba) {
        if let Some(e) = self.painter.rect(key.into(), phys(r, self.scale), color) {
            self.items.push(NeonElement::Solid(e));
        }
    }

    /// A rectangular outline.
    fn outline(&mut self, key: &str, r: Rect, width: f64, color: Rgba) {
        if width <= 0.0 {
            return;
        }
        self.rect(format!("{key}/t"), Rect::new(r.x, r.y, r.w, width), color);
        self.rect(format!("{key}/b"), Rect::new(r.x, r.bottom() - width, r.w, width), color);
        self.rect(format!("{key}/l"), Rect::new(r.x, r.y + width, width, r.h - 2.0 * width), color);
        self.rect(format!("{key}/r"), Rect::new(r.right() - width, r.y + width, width, r.h - 2.0 * width), color);
    }

    fn window(&mut self, renderer: &mut R, window: &smithay::desktop::Window, p: &Placed) {
        // Surface elements are sized by the output scale at draw time, so
        // previews are rendered at native size and then rescaled around the
        // surface origin (`origin`) by the placement's scale.
        let geo = window.geometry();
        let f = p.scale;
        let origin: Point<i32, Physical> = (
            ((p.rect.x - f64::from(geo.loc.x) * f) * self.scale).round() as i32,
            ((p.rect.y - f64::from(geo.loc.y) * f) * self.scale).round() as i32,
        )
            .into();
        let elems: Vec<WaylandSurfaceRenderElement<R>> =
            window.render_elements(renderer, origin, Scale::from(self.scale), p.alpha);
        // render_elements returns front-to-back; our list is back-to-front.
        let mut converted: Vec<NeonElement<R>> = match p.clip {
            Some(clip) => {
                let crop = phys(clip, self.scale);
                elems
                    .into_iter()
                    .filter_map(|e| {
                        let scaled = RescaleRenderElement::from_element(e, origin, Scale::from(f));
                        CropRenderElement::from_element(scaled, Scale::from(self.scale), crop).map(NeonElement::Scaled)
                    })
                    .collect()
            }
            None => elems.into_iter().map(NeonElement::Surface).collect(),
        };
        converted.reverse();
        self.items.extend(converted);
    }

    fn layers(&mut self, renderer: &mut R, output: &Output, layers: &[WlrLayer]) {
        let map = layer_map_for_output(output);
        for layer in layers {
            // Lower in the list = further back.
            let surfaces: Vec<_> = map.layers_on(*layer).rev().cloned().collect();
            for l in surfaces {
                let geo = map.layer_geometry(&l).unwrap_or_default();
                let loc = geo.loc.to_physical_precise_round(self.scale);
                let mut elems: Vec<NeonElement<R>> = l
                    .render_elements::<WaylandSurfaceRenderElement<R>>(renderer, loc, Scale::from(self.scale), 1.0)
                    .into_iter()
                    .map(NeonElement::Surface)
                    .collect();
                elems.reverse();
                self.items.extend(elems);
            }
        }
    }
}

/// Build the elements for one frame (front to back, as smithay expects) and
/// the clear colour.
pub fn scene<R>(neon: &mut Neon, renderer: &mut R, scale: f64, draw_cursor: bool) -> (Vec<NeonElement<R>>, Color32F)
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    let now = neon.now();
    let frame = neon.grid.frame(now);
    let placed = neon.placements(&frame);
    let pal = Palette::from_config(&neon.cfg);
    let cfg = &neon.cfg;
    let bare = cfg.shell.home == HomeSurface::Tty;
    let clear = if bare { cfg.barebones.background.to_f32() } else { pal.background };
    let layout = neon.grid.layout.clone();
    let output = neon.output.clone();

    neon.painter.begin();
    let mut sc: Scene<'_, R> = Scene { painter: &mut neon.painter, scale, items: Vec::new() };

    if let Some(o) = &output {
        sc.layers(renderer, o, &[WlrLayer::Background, WlrLayer::Bottom]);
    }

    // ── grid layer ──
    let ga = frame.grid_opacity;
    if ga > 0.001 {
        let fw = cfg.theme.frame.width.max(0.0);
        for t in &frame.tiles {
            let key = format!("tile/{}/{}", t.page, t.slot);
            let channel = t.channel.as_ref().and_then(|c| neon.grid.channels.get(c));
            if bare {
                let c = cfg.barebones.outline_color.to_f32();
                let a = if channel.is_some() { 1.0 } else { 0.35 };
                sc.outline(&key, t.rect, cfg.barebones.outline_width.max(1.0), with_alpha(c, a * ga));
                continue;
            }
            let h = t.highlight.max(0.0);
            if h > 0.01 {
                let g = cfg.theme.frame.glow_radius * h.min(1.2);
                let glow = Rect::new(t.rect.x - g, t.rect.y - g, t.rect.w + 2.0 * g, t.rect.h + 2.0 * g);
                sc.rect(
                    format!("{key}/glow"),
                    glow,
                    with_alpha(pal.tile_glow, cfg.theme.frame.glow_intensity * 0.45 * h.min(1.0) * ga),
                );
            }
            match channel {
                None => {
                    let a = match cfg.grid.empty_slot {
                        EmptySlot::Frame => 0.55,
                        EmptySlot::Dim => 0.25,
                        EmptySlot::Hidden => 0.0,
                    };
                    sc.rect(format!("{key}/bg"), t.rect, with_alpha(pal.surface_alt, a * ga));
                    if cfg.grid.empty_slot == EmptySlot::Frame {
                        sc.outline(&key, t.rect, fw, with_alpha(pal.tile_frame, 0.6 * ga));
                    }
                }
                Some(ch) => {
                    sc.rect(format!("{key}/bg"), t.rect, with_alpha(pal.surface, ga));
                    let thumb = placed.iter().find(|p| {
                        !p.live
                            && p.clip.is_some()
                            && Some(p.id) == ch.main_window()
                            && frame.focus.as_ref().is_none_or(|f| f.channel != ch.id)
                    });
                    let preview_live = cfg.grid.live_previews && ch.preview == PreviewKind::Live;
                    match (thumb, preview_live) {
                        (Some(p), true) => {
                            if let Some(e) = neon.windows.get(&p.id) {
                                let w = e.window.clone();
                                sc.window(renderer, &w, p);
                            }
                        }
                        _ => {
                            // Placeholder art until the asset engine: a block in the channel's colour.
                            let inner =
                                t.rect.inset(t.rect.h * 0.28, t.rect.w * 0.34, t.rect.h * 0.28, t.rect.w * 0.34);
                            sc.rect(format!("{key}/art"), inner, with_alpha(pal.kind_color(ch.kind), 0.85 * ga));
                        }
                    }
                    let frame_color = mix(pal.tile_frame, pal.accent, h);
                    sc.outline(&key, t.rect, fw * (1.0 + 0.5 * h.min(1.0)), with_alpha(frame_color, ga));
                }
            }
        }
        for b in &frame.buttons {
            let key = format!("button/{:?}", b.target);
            let edge = mix(pal.tile_frame, pal.accent, b.highlight);
            if bare {
                sc.outline(&key, b.rect, 1.0, with_alpha(cfg.barebones.outline_color.to_f32(), ga));
                continue;
            }
            match b.target {
                Target::CornerLeft | Target::CornerRight => {
                    sc.rect(format!("{key}/bg"), b.rect, with_alpha(pal.button, ga));
                    let icon = b.rect.scale_center(0.36);
                    let c = if b.target == Target::CornerLeft { pal.text_dim } else { pal.accent_alt };
                    sc.rect(format!("{key}/icon"), icon, with_alpha(c, ga));
                    sc.outline(&key, b.rect, 2.0 + b.highlight, with_alpha(edge, ga));
                }
                _ => {
                    sc.rect(
                        format!("{key}/bg"),
                        b.rect,
                        with_alpha(mix(pal.text_dim, pal.accent, b.highlight), 0.5 * ga),
                    );
                }
            }
        }
        for (i, (r, active)) in frame.dots.iter().enumerate() {
            let c = if *active { pal.accent } else { with_alpha(pal.text_dim, 0.5) };
            sc.rect(format!("dot/{i}"), *r, with_alpha(c, ga));
        }
    }

    // ── focus layer ──
    if let Some(f) = &frame.focus {
        let out_rect = layout.output;
        sc.rect("focus/backdrop", out_rect, with_alpha([0.0, 0.0, 0.0, 1.0], f.progress.clamp(0.0, 1.0)));
        let ch = neon.grid.channels.get(&f.channel).cloned();
        let main = ch.as_ref().and_then(|c| c.main_window());
        let main_placed = placed.iter().find(|p| Some(p.id) == main && (p.live || p.clip == Some(f.rect)));
        match (main_placed, ch.as_ref()) {
            (Some(p), _) => {
                if let Some(e) = neon.windows.get(&p.id) {
                    let w = e.window.clone();
                    sc.window(renderer, &w, p);
                }
                if bare && p.live {
                    sc.outline(
                        "focus/outline",
                        p.rect,
                        cfg.barebones.outline_width.max(1.0),
                        cfg.barebones.outline_color.to_f32(),
                    );
                }
            }
            (None, Some(c)) => {
                // Waiting for the channel's program (or a non-window channel).
                sc.rect("focus/bg", f.rect, pal.surface);
                let inner = f.rect.inset(f.rect.h * 0.3, f.rect.w * 0.36, f.rect.h * 0.3, f.rect.w * 0.36);
                sc.rect("focus/art", inner, with_alpha(pal.kind_color(c.kind), 0.85));
            }
            _ => {}
        }
        let overlays: Vec<&Placed> = placed.iter().filter(|p| p.live && Some(p.id) != main).collect();
        if !overlays.is_empty() {
            sc.rect("focus/dim", layout.focus_rect, with_alpha([0.0, 0.0, 0.0, 1.0], cfg.windows.overlay.dim));
        }
        for (i, p) in overlays.into_iter().enumerate() {
            if let Some(e) = neon.windows.get(&p.id) {
                let w = e.window.clone();
                sc.window(renderer, &w, p);
                if bare {
                    sc.outline(
                        &format!("overlay/{i}"),
                        p.rect,
                        cfg.barebones.outline_width.max(1.0),
                        cfg.barebones.outline_color.to_f32(),
                    );
                } else {
                    sc.outline(&format!("overlay/{i}"), p.rect, 1.0, pal.tile_frame);
                }
            }
        }
    }
    if let Some(b) = &frame.back_button {
        // Faint until hovered, so it does not cover the channel.
        let a = 0.3 + 0.65 * b.highlight.clamp(0.0, 1.0);
        sc.rect("back/bg", b.rect, with_alpha(pal.button, a));
        sc.outline("back", b.rect, 2.0 + b.highlight, with_alpha(mix(pal.tile_frame, pal.accent, b.highlight), a));
        let arrow = Rect::new(b.rect.x + b.rect.w * 0.3, b.rect.center().y - 3.0, b.rect.w * 0.4, 6.0);
        sc.rect("back/icon", arrow, with_alpha(pal.text, a));
    }

    if let Some(o) = &output {
        sc.layers(renderer, o, &[WlrLayer::Top, WlrLayer::Overlay]);
    }

    if draw_cursor {
        let pos = neon.pointer_location;
        match &neon.cursor_status {
            CursorImageStatus::Hidden => {}
            CursorImageStatus::Surface(surface) => {
                let hotspot = smithay::wayland::compositor::with_states(surface, |s| {
                    s.data_map
                        .get::<std::sync::Mutex<smithay::input::pointer::CursorImageAttributes>>()
                        .map(|a| a.lock().expect("not poisoned").hotspot)
                        .unwrap_or_default()
                });
                let loc: Point<i32, Physical> = (
                    ((pos.x - f64::from(hotspot.x)) * scale).round() as i32,
                    ((pos.y - f64::from(hotspot.y)) * scale).round() as i32,
                )
                    .into();
                let mut elems: Vec<NeonElement<R>> =
                    smithay::backend::renderer::element::surface::render_elements_from_surface_tree(
                        renderer,
                        surface,
                        loc,
                        Scale::from(scale),
                        1.0,
                        Kind::Cursor,
                    );
                elems.reverse();
                sc.items.extend(elems);
            }
            CursorImageStatus::Named(_) => {
                // Built-in pointer until the theme engine provides one.
                let size = f64::from(neon.cfg.cursor.size.max(8)) * 0.5;
                sc.rect("cursor/edge", Rect::new(pos.x - 1.0, pos.y - 1.0, size + 2.0, size + 2.0), pal.text);
                sc.rect("cursor/fill", Rect::new(pos.x, pos.y, size, size), pal.accent);
            }
        }
    }

    let mut items = sc.items;
    neon.painter.end();
    items.reverse();
    (items, premul(clear))
}

/// Send frame callbacks: every frame for live windows, at
/// `grid.thumbnail_fps` for previews, once a second for hidden windows.
pub fn send_frames(neon: &mut Neon, output: &Output) {
    let now = neon.now();
    let frame = neon.grid.frame(now);
    let placed = neon.placements(&frame);
    let zooming = neon.grid.zooming(now);
    let thumb_interval = 1000.0 / f64::from(neon.cfg.grid.thumbnail_fps.max(1));
    let elapsed = Duration::from_secs_f64(now / 1000.0);
    for (id, e) in neon.windows.iter_mut() {
        let interval = match placed.iter().find(|p| p.id == *id) {
            Some(p) if p.live => 0.0,
            Some(_) if zooming => 0.0,
            Some(_) => thumb_interval,
            None => 1000.0,
        };
        if now - e.last_frame_ms >= interval {
            e.last_frame_ms = now;
            e.window.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| Some(output.clone()));
        }
    }
    let map = layer_map_for_output(output);
    for l in map.layers() {
        l.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| Some(output.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_overrides() {
        let mut cfg = Config::default();
        cfg.theme.overrides.insert("accent".into(), "#00ff00".parse().unwrap());
        let p = Palette::from_config(&cfg);
        assert_eq!(p.accent, [0.0, 1.0, 0.0, 1.0]);
        assert_eq!(premul([1.0, 1.0, 1.0, 0.5]), Color32F::new(0.5, 0.5, 0.5, 0.5));
    }

    #[test]
    fn frame_stats() {
        let mut s = FrameStats::default();
        assert!(s.record(0.0, 2.0).is_none());
        for i in 1..60 {
            assert!(s.record(f64::from(i) * 16.0, 2.0).is_none());
        }
        let (fps, avg, max) = s.record(1000.0, 4.0).unwrap();
        assert!(fps > 55.0 && fps < 65.0);
        assert!(avg > 2.0 && max == 4.0);
    }
}
