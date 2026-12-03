//! Turning the grid's [`Frame`](neontv_grid::Frame) into smithay render
//! elements, generic over the renderer (pixman for headless, GLES on
//! hardware).
//!
//! Shell art comes from the [`AssetEngine`]: every raster (frames, glows,
//! icons, text, backgrounds) is uploaded once per renderer and cached by its
//! content key, so a theme or icon-pack swap simply produces new keys and the
//! next frame picks them up.

use crate::state::{Neon, Placed};
use neontv_assets::engine::FrameState;
use neontv_assets::{AssetEngine, NineSlice, Raster, clock};
mod overlay;

use crate::console::LineKind;
use neontv_config::schema::{
    BackgroundKind, ChannelKind, EmptySlot, HomeSurface, LabelMode, LabelPosition, PreviewKind, TtyPosition,
};
use neontv_config::types::Color;
use neontv_grid::{Rect, Target};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::texture::TextureRenderElement;
use smithay::backend::renderer::element::utils::{
    CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement,
};
use smithay::backend::renderer::element::{AsRenderElements, Id, Kind};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::{Color32F, ContextId, ImportAll, ImportMem, Renderer, RendererSuper};
use smithay::desktop::layer_map_for_output;
use smithay::input::pointer::CursorImageStatus;
use smithay::output::Output;
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size, Transform};
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;
use std::any::Any;
use std::collections::HashMap;
use std::time::{Duration, SystemTime};

smithay::backend::renderer::element::render_elements! {
    #[allow(missing_debug_implementations)]
    pub NeonElement<R> where R: ImportAll + ImportMem;
    Surface=WaylandSurfaceRenderElement<R>,
    Scaled=CropRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<R>>>,
    Solid=SolidColorRenderElement,
    Texture=TextureRenderElement<<R as RendererSuper>::TextureId>,
}

/// Straight-alpha RGBA.
pub type Rgba = [f32; 4];

fn with_alpha(c: Rgba, a: f64) -> Rgba {
    [c[0], c[1], c[2], c[3] * a.clamp(0.0, 1.0) as f32]
}

/// Premultiply for smithay.
pub fn premul(c: Rgba) -> Color32F {
    Color32F::new(c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3])
}

/// The colours the shell uses, resolved from the active theme pack and
/// `theme.overrides`.
#[derive(Clone, Debug)]
pub struct Palette {
    pub background: Color,
    pub surface: Color,
    pub surface_alt: Color,
    pub text: Color,
    pub text_dim: Color,
    pub accent: Color,
    pub accent_alt: Color,
    pub tile_frame: Color,
    pub tile_label: Color,
    pub button: Color,
    pub button_text: Color,
    pub success: Color,
    pub warning: Color,
    pub urgent: Color,
    pub progress: Color,
    pub progress_track: Color,
}

impl Palette {
    pub fn new(assets: &AssetEngine) -> Self {
        let p = assets.palette();
        Self {
            background: p.get("background"),
            surface: p.get("surface"),
            surface_alt: p.get("surface_alt"),
            text: p.get("text"),
            text_dim: p.get("text_dim"),
            accent: p.get("accent"),
            accent_alt: p.get("accent_alt"),
            tile_frame: p.get("tile_frame"),
            tile_label: p.get("tile_label"),
            button: p.get("button"),
            button_text: p.get("button_text"),
            success: p.get("success"),
            warning: p.get("warning"),
            urgent: p.get("urgent"),
            progress: p.get("progress"),
            progress_track: p.get("progress_track"),
        }
    }
}

fn faded(c: Color, a: f64) -> Color {
    Color::rgba(c.r, c.g, c.b, (f64::from(c.a) * a.clamp(0.0, 1.0)).round() as u8)
}

/// Fallback icon per channel kind.
fn kind_icon(kind: ChannelKind) -> &'static str {
    match kind {
        ChannelKind::App => "neontv-app",
        ChannelKind::Store => "neontv-store",
        ChannelKind::Settings => "neontv-settings",
        ChannelKind::Files => "neontv-files",
        ChannelKind::Monitor => "neontv-monitor",
        ChannelKind::Visualizer => "neontv-visualizer",
    }
}

/// A cached shape: element id, commit counter, last geometry and colour bits.
type PaintItem = (Id, CommitCounter, Rectangle<i32, Physical>, [u32; 4]);

/// Solid-colour elements with stable ids, so unchanged shapes cause no damage.
/// Several screens draw different scenes in one frame, so shapes and slot
/// ids live for this many scenes after their last use.
const KEEP_SCENES: u64 = 8;

#[derive(Debug, Default)]
pub struct Painter {
    items: HashMap<String, PaintItem>,
    /// Key → the scene it was last drawn in.
    used: HashMap<String, u64>,
    generation: u64,
}

impl Painter {
    fn begin(&mut self) {
        self.generation += 1;
    }

    fn end(&mut self) {
        let g = self.generation;
        self.used.retain(|_, at| g - *at < KEEP_SCENES);
        let used = &self.used;
        self.items.retain(|k, _| used.contains_key(k));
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
        self.used.insert(key, self.generation);
        Some(SolidColorRenderElement::new(entry.0.clone(), geo, entry.1, premul(color), Kind::Unspecified))
    }
}

/// GPU copies of asset rasters for one renderer context.
struct Store<T: smithay::backend::renderer::Texture> {
    ctx: ContextId<T>,
    generation: u64,
    /// Raster key → (texture, last frame used, bytes).
    map: HashMap<u64, (T, u64, usize)>,
    bytes: usize,
}

/// Uploaded textures plus stable element ids per draw slot. A slot keeps its
/// id while it shows the same raster, so unchanged art causes no damage.
#[derive(Default)]
pub struct Textures {
    store: Option<Box<dyn Any>>,
    ids: HashMap<String, (Id, u64)>,
    /// Slot key → the scene it was last drawn in.
    used: HashMap<String, u64>,
    frame: u64,
}

impl std::fmt::Debug for Textures {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Textures").field("slots", &self.ids.len()).field("frame", &self.frame).finish_non_exhaustive()
    }
}

/// Frames a texture may go unused before it is released.
const TEXTURE_IDLE_FRAMES: u64 = 600;

/// What the last frame showed, for deciding when time alone needs a redraw.
#[derive(Debug, Default)]
pub struct Visual {
    /// Clock text last drawn (empty when no clock is visible).
    pub clock: String,
    /// The background is animating (particles or sprite sheet).
    pub animated: bool,
    /// When the last animated frame was drawn (ms since start).
    pub last_anim_ms: f64,
    /// A shader draws the background (set by the GLES backends before
    /// each scene), so the image is left out.
    pub shader_bg: bool,
    /// Where the last scene wanted its background (none when covered).
    pub bg_rect: Option<Rect>,
    /// When an extended screen last drew an animated background (ms).
    pub screens_animated_ms: f64,
    /// The grid was zooming at the last frame (focus is settled after).
    pub was_zooming: bool,
}

/// Renderers the shell is drawn with, and what their scenes are made of
/// (GLES adds shader backgrounds).
pub trait ShellRenderer: Renderer + Sized {
    type Element: smithay::backend::renderer::element::RenderElement<Self>;
    fn shell(neon: &mut Neon, renderer: &mut Self, output: &Output, cursor: bool) -> (Vec<Self::Element>, Color32F);
}

impl ShellRenderer for smithay::backend::renderer::pixman::PixmanRenderer {
    type Element = OnScreen<Self>;
    fn shell(neon: &mut Neon, renderer: &mut Self, output: &Output, cursor: bool) -> (Vec<Self::Element>, Color32F) {
        scene_for(neon, renderer, output, cursor)
    }
}

impl ShellRenderer for smithay::backend::renderer::gles::GlesRenderer {
    type Element = crate::shader::GlesShell;
    fn shell(neon: &mut Neon, renderer: &mut Self, output: &Output, cursor: bool) -> (Vec<Self::Element>, Color32F) {
        crate::shader::shell(neon, renderer, output, cursor)
    }
}

/// Animated backgrounds redraw at this rate at most.
const BACKGROUND_FRAME_MS: f64 = 1000.0 / 30.0;

/// Frame statistics: per-second figures for `compositor.frame` events and
/// per-interval figures for telemetry.
#[derive(Debug, Default)]
pub struct FrameStats {
    second: Window,
    interval: Window,
}

#[derive(Debug, Default)]
struct Window {
    frames: u32,
    total_ms: f64,
    max_ms: f64,
    start: f64,
}

impl Window {
    fn add(&mut self, now: f64, render_ms: f64) {
        if self.frames == 0 && self.start == 0.0 {
            self.start = now;
        }
        self.frames += 1;
        self.total_ms += render_ms;
        self.max_ms = self.max_ms.max(render_ms);
    }

    /// `(fps, avg_ms, max_ms)` since the window started, then restart it.
    fn take(&mut self, now: f64) -> Option<(f64, f64, f64)> {
        let span = now - self.start;
        let out = (self.frames > 0 && span > 0.0).then(|| {
            let n = f64::from(self.frames);
            (n * 1000.0 / span, self.total_ms / n, self.max_ms)
        });
        *self = Self { start: now, ..Self::default() };
        out
    }
}

impl FrameStats {
    /// Record one frame; returns `(fps, avg_ms, max_ms)` once per second.
    pub fn record(&mut self, now: f64, render_ms: f64) -> Option<(f64, f64, f64)> {
        self.second.add(now, render_ms);
        self.interval.add(now, render_ms);
        if now - self.second.start >= 1000.0 { self.second.take(now) } else { None }
    }

    /// Figures since the previous call (for telemetry samples).
    pub fn take_interval(&mut self, now: f64) -> Option<(f64, f64, f64)> {
        self.interval.take(now)
    }
}

fn phys(r: Rect, scale: f64) -> Rectangle<i32, Physical> {
    let (x, y, w, h) = Rect::new(r.x * scale, r.y * scale, r.w * scale, r.h * scale).round();
    Rectangle::new((x, y).into(), (w, h).into())
}

/// The clock for now: `(time, separator hidden by the blink, date)`.
fn clock_text(neon: &Neon) -> Option<(String, bool, String)> {
    let c = &neon.cfg.grid.clock;
    if !c.enabled || neon.cfg.shell.home == HomeSurface::Tty {
        return None;
    }
    let tm = clock::local(SystemTime::now());
    let hidden = c.blink_separator && tm.second % 2 == 1;
    Some((clock::format(&c.format, &tm, false), hidden, clock::format(&c.date_format, &tm, false)))
}

/// What identifies a drawn clock, for change detection.
fn clock_key(time: &str, hidden: bool, date: &str) -> String {
    format!("{time}{}\n{date}", if hidden { " " } else { "" })
}

/// Whether the backend should render now: something changed, the grid is
/// animating, the clock text changed or the background animates.
pub fn needs_render(neon: &Neon) -> bool {
    let now = neon.now();
    if neon.dirty
        || neon.grid.animating(now)
        || neon.screencopy.urgent()
        || neon.boot.active
        || neon.profiles.picker.is_some()
        || neon.clipboard.overlay.is_some()
        // The on-screen display, until just after it fades.
        || neon.osd.as_ref().is_some_and(|(_, at)| now - at < crate::osd::SHOW_MS + 100.0)
    {
        return true;
    }
    if neon.visual.animated && now - neon.visual.last_anim_ms >= BACKGROUND_FRAME_MS {
        return true;
    }
    // A NeonKeys key flashes briefly when pressed.
    if neon.keys.pressed.is_some_and(|(_, at)| now - at < 300.0) {
        return true;
    }
    // `display.identify` labels, until just after they expire.
    if now < neon.displays.identify_until_ms + 100.0 && neon.displays.identify_until_ms > 0.0 {
        return true;
    }
    // Extended screens keep animating while the primary shows a channel.
    if now - neon.visual.screens_animated_ms < 2.0 * BACKGROUND_FRAME_MS + 1000.0
        && now - neon.visual.last_anim_ms >= BACKGROUND_FRAME_MS
    {
        return true;
    }
    let grid_visible = neon.grid.frame(now).grid_opacity > 0.001;
    match clock_text(neon) {
        Some((time, hidden, date)) if grid_visible => neon.visual.clock != clock_key(&time, hidden, &date),
        _ => !neon.visual.clock.is_empty(),
    }
}

struct Scene<'a, R>
where
    R: Renderer + ImportAll + ImportMem,
{
    renderer: &'a mut R,
    painter: &'a mut Painter,
    store: &'a mut Store<R::TextureId>,
    ids: &'a mut HashMap<String, (Id, u64)>,
    used: &'a mut HashMap<String, u64>,
    frame_no: u64,
    scale: f64,
    /// Back-to-front draw list.
    items: Vec<NeonElement<R>>,
}

impl<R> Scene<'_, R>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    fn rect(&mut self, key: impl Into<String>, r: Rect, color: Rgba) {
        if let Some(e) = self.painter.rect(key.into(), phys(r, self.scale), color) {
            self.items.push(NeonElement::Solid(e));
        }
    }

    /// A rectangular outline.
    fn outline(&mut self, key: &str, r: Rect, width: f64, color: Rgba) {
        if width <= 0.0 || r.w < 2.0 * width || r.h < 2.0 * width {
            return;
        }
        self.rect(format!("{key}/t"), Rect::new(r.x, r.y, r.w, width), color);
        self.rect(format!("{key}/b"), Rect::new(r.x, r.bottom() - width, r.w, width), color);
        self.rect(format!("{key}/l"), Rect::new(r.x, r.y + width, width, r.h - 2.0 * width), color);
        self.rect(format!("{key}/r"), Rect::new(r.right() - width, r.y + width, width, r.h - 2.0 * width), color);
    }

    fn texture(&mut self, r: &Raster) -> Option<R::TextureId> {
        let frame = self.frame_no;
        if let Some((t, used, _)) = self.store.map.get_mut(&r.key) {
            *used = frame;
            return Some(t.clone());
        }
        let size = (r.width() as i32, r.height() as i32);
        let t = self
            .renderer
            .import_memory(r.pixmap.data(), Fourcc::Abgr8888, size.into(), false)
            .map_err(|e| tracing::warn!("texture upload failed: {e:?}"))
            .ok()?;
        let bytes = r.pixmap.data().len();
        self.store.map.insert(r.key, (t.clone(), frame, bytes));
        self.store.bytes += bytes;
        Some(t)
    }

    /// Draw `src` (raster pixels; `None` = all) of a raster into `dst`
    /// (logical). Edges snap to whole logical pixels so neighbouring pieces
    /// meet exactly.
    fn image_kind(&mut self, key: &str, r: &Raster, src: Option<Rect>, dst: Rect, alpha: f64, kind: Kind) {
        if alpha <= 0.004 {
            return;
        }
        let (x0, y0, x1, y1) = (dst.x.round(), dst.y.round(), dst.right().round(), dst.bottom().round());
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let Some(tex) = self.texture(r) else { return };
        let id = match self.ids.get(key) {
            Some((id, raster)) if *raster == r.key => id.clone(),
            _ => {
                let id = Id::new();
                self.ids.insert(key.to_owned(), (id.clone(), r.key));
                id
            }
        };
        self.used.insert(key.to_owned(), self.frame_no);
        let src = src.unwrap_or_else(|| Rect::new(0.0, 0.0, f64::from(r.width()), f64::from(r.height())));
        let e = TextureRenderElement::from_static_texture(
            id,
            self.store.ctx.clone(),
            Point::<f64, Physical>::from((x0 * self.scale, y0 * self.scale)),
            tex,
            1,
            Transform::Normal,
            Some(alpha.min(1.0) as f32),
            Some(Rectangle::<f64, Logical>::new((src.x, src.y).into(), (src.w, src.h).into())),
            Some(Size::<i32, Logical>::from(((x1 - x0) as i32, (y1 - y0) as i32))),
            None,
            kind,
        );
        self.items.push(NeonElement::Texture(e));
    }

    fn image(&mut self, key: &str, r: &Raster, dst: Rect, alpha: f64) {
        self.image_kind(key, r, None, dst, alpha, Kind::Unspecified);
    }

    /// Logical size of a raster drawn at its natural pixel size.
    fn natural(&self, r: &Raster) -> (f64, f64) {
        (f64::from(r.width()) / self.scale, f64::from(r.height()) / self.scale)
    }

    /// Draw a raster at its natural size with its top-left at `(x, y)`.
    fn image_at(&mut self, key: &str, r: &Raster, x: f64, y: f64, alpha: f64) {
        let (w, h) = self.natural(r);
        self.image(key, r, Rect::new(x, y, w, h), alpha);
    }

    /// Draw a nine-slice around `rect`. `center` also draws the middle.
    fn nine(&mut self, key: &str, ns: &NineSlice, rect: Rect, alpha: f64, center: bool) {
        if alpha <= 0.004 || rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        let s = self.scale;
        let o = f64::from(ns.outset) / s;
        let r = Rect::new(rect.x - o, rect.y - o, rect.w + 2.0 * o, rect.h + 2.0 * o);
        let (tw, th) = (f64::from(ns.raster.width()), f64::from(ns.raster.height()));
        let [it, ir, ib, il] = ns.insets.map(f64::from);
        let fx = (r.w / ((il + ir) / s)).min(1.0);
        let fy = (r.h / ((it + ib) / s)).min(1.0);
        let (dl, dr, dt, db) = (il / s * fx, ir / s * fx, it / s * fy, ib / s * fy);
        let xs = [0.0, il, tw - ir, tw];
        let ys = [0.0, it, th - ib, th];
        let xd = [r.x, r.x + dl, r.right() - dr, r.right()];
        let yd = [r.y, r.y + dt, r.bottom() - db, r.bottom()];
        for row in 0..3 {
            for col in 0..3 {
                if row == 1 && col == 1 && !center {
                    continue;
                }
                let src = Rect::new(xs[col], ys[row], xs[col + 1] - xs[col], ys[row + 1] - ys[row]);
                let dst = Rect::new(xd[col], yd[row], xd[col + 1] - xd[col], yd[row + 1] - yd[row]);
                if src.w <= 0.0 || src.h <= 0.0 {
                    continue;
                }
                self.image_kind(&format!("{key}/{row}{col}"), &ns.raster, Some(src), dst, alpha, Kind::Unspecified);
            }
        }
    }

    fn window(&mut self, window: &smithay::desktop::Window, p: &Placed) {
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
            window.render_elements(self.renderer, origin, Scale::from(self.scale), p.alpha);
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

    fn layers(&mut self, output: &Output, layers: &[WlrLayer]) {
        let map = layer_map_for_output(output);
        for layer in layers {
            // Lower in the list = further back.
            let surfaces: Vec<_> = map.layers_on(*layer).rev().cloned().collect();
            for l in surfaces {
                let geo = map.layer_geometry(&l).unwrap_or_default();
                let loc = geo.loc.to_physical_precise_round(self.scale);
                let mut elems: Vec<NeonElement<R>> = l
                    .render_elements::<WaylandSurfaceRenderElement<R>>(self.renderer, loc, Scale::from(self.scale), 1.0)
                    .into_iter()
                    .map(NeonElement::Surface)
                    .collect();
                elems.reverse();
                self.items.extend(elems);
            }
        }
    }
}

/// A rounded panel as a nine-slice (so it stretches to any size without
/// re-rasterising).
fn panel_nine(assets: &mut AssetEngine, radius: f64, scale: f64, fill: Color) -> Option<NineSlice> {
    let r = (radius * scale).ceil().max(1.0);
    let side = (2.0 * r + 4.0) as u32;
    let raster = assets.panel(side, side, r as f32, fill, None)?;
    let inset = (r + 1.0) as f32;
    Some(NineSlice { raster, insets: [inset; 4], outset: 0.0 })
}

/// Raster size in pixels for a logical length, rounded to a multiple of 4 so
/// nearby sizes share one raster.
fn px(logical: f64, scale: f64) -> u32 {
    ((logical * scale / 4.0).round() * 4.0).max(4.0) as u32
}

/// Centre a `w`×`h` box in `r`.
fn centered(r: Rect, w: f64, h: f64) -> Rect {
    Rect::new(r.x + (r.w - w) / 2.0, r.y + (r.h - h) / 2.0, w, h)
}

/// Build the elements for one frame (front to back, as smithay expects) and
/// the clear colour.
/// A scene element placed on a particular screen.
pub type OnScreen<R> = RelocateRenderElement<NeonElement<R>>;

/// Where the primary's scene lands on `output`: at the origin on the
/// primary, centred (with bars) on screens that mirror it. Mirrors render
/// at their own scale, which `display` sets to fit the primary's picture.
pub fn view_offset(neon: &Neon, output: &Output) -> Point<i32, Physical> {
    if neon.output.as_ref().is_none_or(|p| p == output) || extended_screen(neon, output).is_some() {
        return (0, 0).into();
    }
    let size = output.current_mode().map_or((0, 0).into(), |m| output.current_transform().transform_size(m.size));
    let l = neon.output_size();
    crate::outputs::fit((f64::from(l.w), f64::from(l.h)).into(), size).1
}

/// The scene for `output`, shifted to its view.
pub fn scene_for<R>(
    neon: &mut Neon,
    renderer: &mut R,
    output: &Output,
    draw_cursor: bool,
) -> (Vec<OnScreen<R>>, Color32F)
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    let scale = output.current_scale().fractional_scale();
    let offset = view_offset(neon, output);
    let (elements, clear) = match extended_screen(neon, output) {
        Some(screen) => screen_scene(neon, renderer, &screen, scale, draw_cursor),
        None => scene(neon, renderer, scale, draw_cursor),
    };
    let placed =
        elements.into_iter().map(|e| RelocateRenderElement::from_element(e, offset, Relocate::Relative)).collect();
    (placed, clear)
}

/// Night light's tint (where there are no gamma ramps) and, while
/// `display.identify` runs, the screen's number and name.
#[allow(clippy::too_many_arguments)]
fn screen_overlays<R>(
    sc: &mut Scene<'_, R>,
    assets: &mut AssetEngine,
    cfg: &neontv_config::Config,
    pal: &Palette,
    prefix: &str,
    area: Rect,
    tint: Option<[f32; 4]>,
    label: Option<String>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    if let Some(t) = tint {
        sc.rect(format!("{prefix}/night"), area, t);
    }
    if let Some(text) = label {
        let mut big = cfg.fonts.title.clone();
        big.size *= 2.0;
        if let Some(r) = assets.text(&text, &big, "title", sc.scale, pal.accent, None) {
            let (w, h) = sc.natural(&r);
            let pad = 18.0;
            let back = Rect::new(area.x + 24.0, area.y + 24.0, w + 2.0 * pad, h + 2.0 * pad);
            sc.rect(format!("{prefix}/identify/bg"), back, with_alpha([0.0, 0.0, 0.0, 1.0], 0.75));
            sc.image_at(&format!("{prefix}/identify"), &r, back.x + pad, back.y + pad, 1.0);
        }
    }
}

/// The unread count on a corner button.
#[allow(clippy::too_many_arguments)]
fn corner_badge<R>(
    sc: &mut Scene<'_, R>,
    assets: &mut AssetEngine,
    cfg: &neontv_config::Config,
    pal: &Palette,
    key: &str,
    rect: Rect,
    n: usize,
    alpha: f64,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    let d = (rect.w * 0.34).max(22.0);
    let r = Rect::new(rect.right() - d * 0.8, rect.y - d * 0.2, d, d);
    if let Some(disc) = assets.disc(px(d, sc.scale), pal.urgent, pal.background, (2.0 * sc.scale) as f32) {
        sc.image(&format!("{key}/badge"), &disc, r, alpha);
    }
    let text = if n > 99 { "99+".to_owned() } else { n.to_string() };
    let mut font = cfg.fonts.ui.clone();
    font.weight = 800;
    if let Some(t) = assets.text(&text, &font, "ui", sc.scale, pal.text, None) {
        let (w, h) = sc.natural(&t);
        sc.image_at(&format!("{key}/badge-text"), &t, r.center().x - w / 2.0, r.center().y - h / 2.0, alpha);
    }
}

/// NeonClip: the clipboard history.
#[allow(clippy::too_many_arguments)]
fn draw_clipboard<R>(
    sc: &mut Scene<'_, R>,
    assets: &mut AssetEngine,
    cfg: &neontv_config::Config,
    pal: &Palette,
    area: Rect,
    sel: usize,
    rows: &[Rect],
    items: &[(String, String, bool)],
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    sc.rect("clip/dim", area, faded(pal.background, 0.88).to_f32());
    let tf = sized(&cfg.fonts.title, 1.8, Some(800));
    if let Some(t) = assets.text("NeonClip", &tf, "title", sc.scale, pal.accent, None) {
        let (w, _) = sc.natural(&t);
        sc.image_at("clip/title", &t, area.x + (area.w - w) / 2.0, area.y + area.h * 0.18 - 10.0, 1.0);
    }
    let f = sized(&cfg.fonts.ui, 1.25, None);
    let kf = sized(&cfg.fonts.ui, 1.0, Some(700));
    for (i, (r, (kind, preview, pinned))) in rows.iter().zip(items).enumerate() {
        let on = i == sel;
        let key = format!("clip/row{i}");
        sc.rect(format!("{key}/bg"), *r, if on { faded(pal.accent, 0.18) } else { pal.surface }.to_f32());
        if on {
            sc.outline(&key, *r, 2.0, pal.accent.to_f32());
        }
        let tag = match kind.as_str() {
            "image" => "IMG",
            "files" => "FILES",
            "text" => "TEXT",
            _ => "DATA",
        };
        if let Some(t) = assets.text(tag, &kf, "ui", sc.scale, pal.accent_alt, None) {
            let (_, h) = sc.natural(&t);
            sc.image_at(&format!("{key}/kind"), &t, r.x + 16.0, r.center().y - h / 2.0, 1.0);
        }
        let label = if *pinned { format!("📌 {preview}") } else { preview.clone() };
        if let Some(t) = assets.text(&label, &f, "ui", sc.scale, pal.text, Some(r.w - 120.0)) {
            let (_, h) = sc.natural(&t);
            sc.image_at(&format!("{key}/text"), &t, r.x + 96.0, r.center().y - h / 2.0, 1.0);
        }
    }
    let hint = sized(&cfg.fonts.ui, 1.1, None);
    if let Some(t) = assets.text(
        "↑ ↓ choose · Enter or A copies it again · Delete removes · P pins · Esc closes",
        &hint,
        "ui",
        sc.scale,
        pal.text_dim,
        None,
    ) {
        let (w, h) = sc.natural(&t);
        sc.image_at("clip/hint", &t, area.x + (area.w - w) / 2.0, area.bottom() - h - area.h * 0.15, 1.0);
    }
}

/// The volume, microphone or media card at the top of the screen.
fn draw_osd<R>(
    sc: &mut Scene<'_, R>,
    assets: &mut AssetEngine,
    cfg: &neontv_config::Config,
    pal: &Palette,
    area: Rect,
    o: &crate::osd::Osd,
    alpha: f64,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    let w = (area.w * 0.3).clamp(320.0, 520.0);
    let level = matches!(o, crate::osd::Osd::Level { .. });
    let h = if level { 84.0 } else { 56.0 };
    let card = Rect::new(area.x + (area.w - w) / 2.0, area.y + area.h * 0.06, w, h);
    sc.rect("osd/bg", card, faded(pal.surface, 0.94 * alpha).to_f32());
    sc.outline("osd/frame", card, 1.5, faded(pal.accent, 0.8 * alpha).to_f32());
    let f = sized(&cfg.fonts.ui, 1.3, Some(700));
    if let Some(t) = assets.text(&o.caption(), &f, "ui", sc.scale, pal.text, Some(w - 40.0)) {
        let (tw, th) = sc.natural(&t);
        let y = if level { card.y + 14.0 } else { card.y + (h - th) / 2.0 };
        sc.image_at("osd/text", &t, card.x + (w - tw) / 2.0, y, alpha);
    }
    if let crate::osd::Osd::Level { value, muted, .. } = o {
        let track = Rect::new(card.x + 24.0, card.bottom() - 26.0, w - 48.0, 8.0);
        sc.rect("osd/track", track, faded(pal.progress_track, alpha).to_f32());
        // 100 % fills the bar; beyond that the rest shows in the warning colour.
        let fill = value.clamp(0.0, 1.0);
        let col = if *muted { pal.text_dim } else { pal.progress };
        sc.rect("osd/fill", Rect::new(track.x, track.y, track.w * fill, track.h), faded(col, alpha).to_f32());
        if *value > 1.0 && !*muted {
            let over = ((value - 1.0) / 0.5).clamp(0.0, 1.0);
            let x = track.x + track.w * (1.0 - over * 0.33);
            sc.rect("osd/over", Rect::new(x, track.y, track.right() - x, track.h), faded(pal.warning, alpha).to_f32());
        }
    }
}

/// "Who's here?": a card per profile, the highlighted one raised.
#[allow(clippy::too_many_arguments)]
fn draw_picker<R>(
    sc: &mut Scene<'_, R>,
    assets: &mut AssetEngine,
    cfg: &neontv_config::Config,
    pal: &Palette,
    area: Rect,
    sel: usize,
    cards: &[(String, String)],
    now: f64,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    sc.rect("picker/dim", area, faded(pal.background, 0.92).to_f32());
    let title = sized(&cfg.fonts.title, 2.2, Some(800));
    if let Some(t) = assets.text("Who's here?", &title, "title", sc.scale, pal.text, None) {
        let (w, _) = sc.natural(&t);
        sc.image_at("picker/title", &t, area.x + (area.w - w) / 2.0, area.y + area.h * 0.14, 1.0);
    }
    let n = cards.len();
    let nf = sized(&cfg.fonts.title, 1.2, Some(700));
    for (i, (svg, name)) in cards.iter().enumerate() {
        let mut r = crate::profiles::card_rect(area, i, n);
        let on = i == sel;
        if on {
            r = r.inset(-8.0, -8.0, -8.0, -8.0);
        }
        let key = format!("picker/card{i}");
        sc.rect(format!("{key}/bg"), r, if on { faded(pal.accent, 0.16) } else { pal.surface }.to_f32());
        let glow = if on { 0.6 + 0.4 * (now / 380.0).sin().abs() } else { 1.0 };
        sc.outline(
            &key,
            r,
            if on { 3.0 } else { 1.0 },
            faded(if on { pal.accent } else { pal.tile_frame }, glow).to_f32(),
        );
        let d = r.w * 0.78;
        let face = Rect::new(r.center().x - d / 2.0, r.y + r.w * 0.1, d, d);
        if let Some(img) = assets.svg_data(svg, px(d, sc.scale), px(d, sc.scale)) {
            sc.image(&format!("{key}/avatar"), &img, face, 1.0);
        }
        if let Some(t) =
            assets.text(name, &nf, "title", sc.scale, if on { pal.text } else { pal.text_dim }, Some(r.w - 16.0))
        {
            let (w, h) = sc.natural(&t);
            sc.image_at(&format!("{key}/name"), &t, r.center().x - w / 2.0, r.bottom() - h - r.h * 0.08, 1.0);
        }
    }
    let hint = sized(&cfg.fonts.ui, 1.3, None);
    if let Some(t) =
        assets.text("◀ ▶ choose · A to start · B to keep who's here", &hint, "ui", sc.scale, pal.text_dim, None)
    {
        let (w, h) = sc.natural(&t);
        sc.image_at("picker/hint", &t, area.x + (area.w - w) / 2.0, area.bottom() - h - area.h * 0.1, 1.0);
    }
}

/// What NeonBoot's screen shows this frame.
#[derive(Clone, Debug)]
struct BootView {
    stage: crate::boot::Stage,
    /// Milliseconds into the stage.
    t: f64,
    checks: Vec<crate::boot::Check>,
    ok: bool,
    verdict: String,
    resolved: bool,
    press: bool,
    title: String,
    text: String,
}

impl BootView {
    fn of(neon: &Neon) -> Option<Self> {
        let b = &neon.boot;
        if !b.active {
            return None;
        }
        let (ok, verdict) = crate::boot::verdict(&b.checks);
        Some(Self {
            stage: b.stage,
            t: neon.now() - b.stage_since,
            checks: b.checks.clone(),
            ok,
            verdict,
            resolved: b.resolved_at.is_some(),
            press: neon.cfg.shell.press_to_start || !ok,
            title: neon.cfg.boot.notice_title.clone(),
            text: neon.cfg.boot.notice_text.clone(),
        })
    }

    /// Opacity of the whole screen (it fades away when leaving).
    fn alpha(&self) -> f64 {
        match self.stage {
            crate::boot::Stage::Leaving => (1.0 - self.t / crate::boot::LEAVE_MS).clamp(0.0, 1.0),
            _ => 1.0,
        }
    }
}

fn sized(spec: &neontv_config::types::FontSpec, factor: f64, weight: Option<u16>) -> neontv_config::types::FontSpec {
    let mut f = spec.clone();
    f.size *= factor;
    if let Some(w) = weight {
        f.weight = w;
    }
    f
}

/// NeonBoot: the logo, then the checks, the verdict, the notice and the
/// prompt.
fn draw_boot<R>(
    sc: &mut Scene<'_, R>,
    assets: &mut AssetEngine,
    cfg: &neontv_config::Config,
    pal: &Palette,
    area: Rect,
    b: &BootView,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    use crate::boot::{LOGO_MS, Stage, Status};
    let alpha = b.alpha();
    sc.rect("boot/bg", area, faded(pal.background, alpha).to_f32());
    let cx = area.x + area.w / 2.0;
    if b.stage == Stage::Logo {
        // The name fades in, a line draws under it, then it all fades out.
        let fade_in = (b.t / 700.0).clamp(0.0, 1.0);
        let fade_out = ((LOGO_MS - b.t) / 400.0).clamp(0.0, 1.0);
        let a = fade_in * fade_out;
        let big = sized(&cfg.fonts.title, 4.5, Some(800));
        if let Some(r) = assets.text("NeonTV", &big, "title", sc.scale, pal.accent, None) {
            let (w, h) = sc.natural(&r);
            let y = area.y + area.h / 2.0 - h / 2.0 - 20.0;
            sc.image_at("boot/logo", &r, cx - w / 2.0, y, a);
            let grow = ((b.t - 500.0) / 900.0).clamp(0.0, 1.0);
            let ease = 1.0 - (1.0 - grow).powi(3);
            let lw = (w + 80.0) * ease;
            sc.rect("boot/line", Rect::new(cx - lw / 2.0, y + h + 14.0, lw, 3.0), faded(pal.accent_alt, a).to_f32());
            let sub_a = ((b.t - 1100.0) / 500.0).clamp(0.0, 1.0) * fade_out;
            let small = sized(&cfg.fonts.title, 1.1, None);
            if let Some(r) = assets.text("starting up", &small, "title", sc.scale, pal.text_dim, None) {
                let (sw, _) = sc.natural(&r);
                sc.image_at("boot/sub", &r, cx - sw / 2.0, y + h + 34.0, sub_a);
            }
        }
        return;
    }
    let fade = if b.stage == Stage::Checks { (b.t / 300.0).clamp(0.0, 1.0) } else { alpha };
    let col_w = (area.w * 0.72).min(1000.0);
    let left = cx - col_w / 2.0;
    let mut y = area.y + (area.h * 0.08).max(30.0);
    // Heading.
    let head = sized(&cfg.fonts.title, 1.6, Some(800));
    if let Some(r) = assets.text("NeonTV", &head, "title", sc.scale, pal.accent, None) {
        let (w, h) = sc.natural(&r);
        sc.image_at("boot/head", &r, left, y, fade);
        let tag = sized(&cfg.fonts.title, 1.0, None);
        if let Some(t) = assets.text("NeonBoot", &tag, "title", sc.scale, pal.text_dim, None) {
            let (_, th) = sc.natural(&t);
            sc.image_at("boot/tag", &t, left + w + 16.0, y + h - th - 4.0, fade);
        }
        y += h + 18.0;
    }
    // The notice.
    if !b.text.trim().is_empty() {
        let pad = 22.0;
        let tf = sized(&cfg.fonts.title, 1.15, Some(700));
        let bf = sized(&cfg.fonts.ui, 1.35, None);
        let title = assets.text(&b.title, &tf, "title", sc.scale, pal.text, Some(col_w - 2.0 * pad));
        let body = assets.paragraph(&b.text, &bf, "ui", sc.scale, pal.text_dim, col_w - 2.0 * pad);
        let th = title.as_ref().map_or(0.0, |r| sc.natural(r).1);
        let bh = body.as_ref().map_or(0.0, |r| sc.natural(r).1);
        let card = Rect::new(left, y, col_w, th + bh + 2.0 * pad + 10.0);
        sc.rect("boot/notice/bg", card, faded(pal.surface, fade).to_f32());
        sc.rect("boot/notice/bar", Rect::new(left, y, 4.0, card.h), faded(pal.accent, fade).to_f32());
        if let Some(r) = &title {
            sc.image_at("boot/notice/title", r, left + pad, y + pad, fade);
        }
        if let Some(r) = &body {
            sc.image_at("boot/notice/text", r, left + pad, y + pad + th + 10.0, fade);
        }
        y += card.h + 22.0;
    }
    // The checks, appearing one after another.
    let row_h = 38.0;
    let lf = sized(&cfg.fonts.ui, 1.3, Some(600));
    let df = sized(&cfg.fonts.ui, 1.2, None);
    for (i, c) in b.checks.iter().enumerate() {
        let appear =
            if b.stage == Stage::Checks { ((b.t - 150.0 - i as f64 * 110.0) / 200.0).clamp(0.0, 1.0) } else { alpha };
        if appear <= 0.0 {
            continue;
        }
        let ry = y + i as f64 * row_h;
        let color = match c.status {
            Status::Ok => pal.success,
            Status::Warn => pal.warning,
            Status::Fail => pal.urgent,
            Status::Pending => pal.text_dim,
        };
        let dot_a = if c.status == Status::Pending { 0.35 + 0.35 * (b.t / 180.0).sin().abs() } else { 1.0 };
        sc.rect(
            format!("boot/check/{}/dot", c.id),
            Rect::new(left + 4.0, ry + row_h / 2.0 - 6.0, 12.0, 12.0),
            faded(color, appear * dot_a).to_f32(),
        );
        if let Some(r) = assets.text(c.label, &lf, "ui", sc.scale, pal.text, None) {
            let (_, h) = sc.natural(&r);
            sc.image_at(&format!("boot/check/{}/label", c.id), &r, left + 30.0, ry + (row_h - h) / 2.0, appear);
        }
        let detail_x = left + col_w * 0.32;
        let dcol = if matches!(c.status, Status::Warn | Status::Fail) { color } else { pal.text_dim };
        if let Some(r) = assets.text(&c.detail, &df, "ui", sc.scale, dcol, Some(col_w * 0.68)) {
            let (_, h) = sc.natural(&r);
            sc.image_at(
                &format!("boot/check/{}/detail", c.id),
                &r,
                detail_x,
                ry + (row_h - h.min(row_h)) / 2.0,
                appear,
            );
        }
    }
    y += b.checks.len() as f64 * row_h + 18.0;
    // The verdict and the prompt.
    let vf = sized(&cfg.fonts.title, 1.4, Some(700));
    let vcol = if !b.resolved {
        pal.text_dim
    } else if b.ok {
        pal.success
    } else {
        pal.warning
    };
    if let Some(r) = assets.text(&b.verdict, &vf, "title", sc.scale, vcol, Some(col_w)) {
        let (_, h) = sc.natural(&r);
        sc.image_at("boot/verdict", &r, left, y, fade);
        y += h + 8.0;
    }
    let _ = y;
    if b.resolved {
        let prompt = if b.press { "Press A to continue" } else { "Starting…" };
        let pf = sized(&cfg.fonts.title, 1.5, Some(700));
        if let Some(r) = assets.text(prompt, &pf, "title", sc.scale, pal.accent, None) {
            let (w, h) = sc.natural(&r);
            let pulse = if b.press { 0.55 + 0.45 * (b.t / 420.0).sin().abs() } else { 1.0 };
            sc.image_at("boot/prompt", &r, cx - w / 2.0, area.bottom() - h - area.h * 0.07, fade * pulse);
        }
    }
}

/// NeonRemote calibration: a target to aim at and what to do.
fn calibration_target<R>(
    sc: &mut Scene<'_, R>,
    assets: &mut AssetEngine,
    cfg: &neontv_config::Config,
    pal: &Palette,
    area: Rect,
    tx: f64,
    ty: f64,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    sc.rect("calibrate/dim", area, [0.0, 0.0, 0.0, 0.55]);
    let (cx, cy) = (area.x + tx * area.w, area.y + ty * area.h);
    let accent = pal.accent.to_f32();
    for (i, size) in [56.0, 34.0].into_iter().enumerate() {
        sc.outline(&format!("calibrate/ring{i}"), Rect::new(cx - size / 2.0, cy - size / 2.0, size, size), 3.0, accent);
    }
    sc.rect("calibrate/h", Rect::new(cx - 40.0, cy - 1.5, 80.0, 3.0), accent);
    sc.rect("calibrate/v", Rect::new(cx - 1.5, cy - 40.0, 3.0, 80.0), accent);
    let text = "NeonRemote calibration: aim at the target and press A. B cancels.";
    if let Some(r) = assets.text(text, &cfg.fonts.title, "title", sc.scale, pal.text, Some(area.w * 0.8)) {
        let (w, h) = sc.natural(&r);
        let (x, y) = (area.x + (area.w - w) / 2.0, area.y + (area.h - h) / 2.0);
        sc.rect("calibrate/plate", Rect::new(x - 24.0, y - 14.0, w + 48.0, h + 28.0), [0.0, 0.0, 0.0, 0.8]);
        sc.image_at("calibrate/hint", &r, x, y, 1.0);
    }
}

/// The label `display.identify` shows on a screen.
fn identify_label(neon: &Neon, output_name: &str) -> Option<String> {
    if neon.now() >= neon.displays.identify_until_ms {
        return None;
    }
    let i = neon.screens.iter().position(|s| s.name == output_name)?;
    Some(format!("{}  {output_name}", i + 1))
}

/// The extended screen (not the primary, not a mirror) shown on `output`.
pub fn extended_screen(neon: &Neon, output: &Output) -> Option<crate::outputs::Screen> {
    neon.screens.iter().find(|s| &s.output == output && !s.primary && !s.mirror).cloned()
}

/// What an extended screen shows: the background, its layer surfaces, its
/// channel's windows filling it (or the clock when it has none), and the
/// pointer when it is there. Coordinates are local to the screen.
fn screen_scene<R>(
    neon: &mut Neon,
    renderer: &mut R,
    screen: &crate::outputs::Screen,
    scale: f64,
    draw_cursor: bool,
) -> (Vec<NeonElement<R>>, Color32F)
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    let black = Color32F::new(0.0, 0.0, 0.0, 1.0);
    if neon.protocols.idle.blanked {
        return (Vec::new(), black);
    }
    if neon.locked() {
        let surface = neon.lock_surface_for(&screen.output);
        let items = surface
            .map(|s| {
                smithay::backend::renderer::element::surface::render_elements_from_surface_tree(
                    renderer,
                    &s,
                    (0, 0),
                    Scale::from(scale),
                    1.0,
                    Kind::Unspecified,
                )
            })
            .unwrap_or_default();
        return (items, black);
    }
    let now = neon.now();
    let pal = Palette::new(&neon.assets);
    let cfg = neon.cfg.clone();
    let clear = if cfg.theme.background.kind == BackgroundKind::Color {
        cfg.theme.background.color.to_f32()
    } else {
        pal.background.to_f32()
    };
    let local = Rect::new(0.0, 0.0, screen.rect.w, screen.rect.h);
    let prefix = format!("screen/{}", screen.name);
    let shader_bg = neon.visual.shader_bg;
    let clock = clock_text(neon);
    let windows: Vec<(neontv_grid::WindowId, smithay::desktop::Window, bool)> = screen
        .channel
        .as_deref()
        .and_then(|c| neon.grid.channels.get(c))
        .map(|ch| {
            ch.windows
                .iter()
                .map(|id| (*id, false))
                .chain(ch.overlays.iter().map(|id| (*id, true)))
                .filter_map(|(id, overlay)| Some((id, neon.windows.get(&id)?.window.clone(), overlay)))
                .collect()
        })
        .unwrap_or_default();
    let pointer = neon.pointer_location;
    let cursor_status = neon.cursor_status.clone();
    let dimmed = neon.protocols.idle.dimmed;
    let tint = neon.displays.tint;
    let label = identify_label(neon, &screen.name);
    let boot_cover = BootView::of(neon).map(|b| b.alpha());

    let assets = &mut neon.assets;
    let tex = &mut neon.textures;
    let ctx = renderer.context_id();
    let generation = assets.generation();
    let stale = tex
        .store
        .as_ref()
        .and_then(|s| s.downcast_ref::<Store<R::TextureId>>())
        .is_none_or(|s| s.ctx != ctx || s.generation != generation);
    if stale {
        tex.store = Some(Box::new(Store::<R::TextureId> { ctx, generation, map: HashMap::new(), bytes: 0 }));
    }
    let store = tex.store.as_mut().and_then(|s| s.downcast_mut::<Store<R::TextureId>>()).expect("texture store");
    let mut sc: Scene<'_, R> = Scene {
        renderer,
        painter: &mut neon.painter,
        store,
        ids: &mut tex.ids,
        used: &mut tex.used,
        frame_no: tex.frame,
        scale,
        items: Vec::new(),
    };
    let mut animated = false;

    // Background (a shader is added by the GLES shell underneath).
    let (pw, ph) = ((local.w * scale).round() as u32, (local.h * scale).round() as u32);
    if shader_bg {
        animated |= assets.background_motion().0;
    } else {
        let sprite = assets.sprite(pw, ph, now / 1000.0);
        animated |= sprite.is_some();
        if let Some(r) = sprite.or_else(|| assets.background(pw, ph)) {
            sc.image(&format!("{prefix}/bg"), &r, local, 1.0);
        }
    }
    sc.layers(&screen.output, &[WlrLayer::Background, WlrLayer::Bottom]);

    if windows.is_empty() {
        // Nothing assigned (or not started yet): the clock, centred.
        if let Some((time, _, date)) = &clock {
            let mut big = cfg.fonts.title.clone();
            big.size *= 2.4;
            let t = assets.text(time, &big, "title", scale, pal.text, None);
            let d = assets.text(date, &cfg.fonts.ui, "ui", scale, pal.text_dim, None);
            let (tw, th) = t.as_ref().map(|r| sc.natural(r)).unwrap_or_default();
            let (dw, dh) = d.as_ref().map(|r| sc.natural(r)).unwrap_or_default();
            let y = (local.h - th - dh) / 2.0;
            if let Some(r) = &t {
                sc.image_at(&format!("{prefix}/clock"), r, (local.w - tw) / 2.0, y, 1.0);
            }
            if let Some(r) = &d {
                sc.image_at(&format!("{prefix}/date"), r, (local.w - dw) / 2.0, y + th, 1.0);
            }
        }
    } else {
        for (id, w, overlay) in &windows {
            let size = w.geometry().size;
            let rect = if *overlay {
                let (ow, oh) = (f64::from(size.w).min(local.w), f64::from(size.h).min(local.h));
                Rect::new((local.w - ow) / 2.0, (local.h - oh) / 2.0, ow, oh)
            } else {
                Rect::new(0.0, 0.0, f64::from(size.w).min(local.w), f64::from(size.h).min(local.h))
            };
            let p = Placed { id: *id, rect, scale: 1.0, alpha: 1.0, live: true, clip: None };
            sc.window(w, &p);
        }
    }

    sc.layers(&screen.output, &[WlrLayer::Top, WlrLayer::Overlay]);
    if dimmed {
        sc.rect(format!("{prefix}/dim"), local, [0.0, 0.0, 0.0, 0.6]);
    }
    if let Some(a) = boot_cover {
        sc.rect(format!("{prefix}/boot"), local, faded(pal.background, a).to_f32());
    }
    screen_overlays(&mut sc, assets, &cfg, &pal, &prefix, local, tint, label);

    // The pointer, when it is on this screen.
    if draw_cursor && screen.rect.contains(neontv_grid::Point::new(pointer.x, pointer.y)) {
        let pos: Point<f64, Logical> = (pointer.x - screen.rect.x, pointer.y - screen.rect.y).into();
        match cursor_status {
            CursorImageStatus::Hidden => {}
            CursorImageStatus::Surface(surface) => {
                let loc: Point<i32, Physical> = ((pos.x * scale).round() as i32, (pos.y * scale).round() as i32).into();
                let mut elems: Vec<NeonElement<R>> =
                    smithay::backend::renderer::element::surface::render_elements_from_surface_tree(
                        sc.renderer,
                        &surface,
                        loc,
                        Scale::from(scale),
                        1.0,
                        Kind::Cursor,
                    );
                elems.reverse();
                sc.items.extend(elems);
            }
            CursorImageStatus::Named(_) => {
                let size = f64::from(cfg.cursor.size.max(8));
                if let Some((r, (hx, hy))) = assets.cursor(px(size, scale)) {
                    let (w, h) = sc.natural(&r);
                    let dst = Rect::new(pos.x - hx / scale, pos.y - hy / scale, w, h);
                    sc.image_kind(&format!("{prefix}/cursor"), &r, None, dst, 1.0, Kind::Cursor);
                }
            }
        }
    }
    let mut items = sc.items;
    if animated {
        neon.visual.screens_animated_ms = now;
    }
    items.reverse();
    (items, premul(clear))
}

pub fn scene<R>(neon: &mut Neon, renderer: &mut R, scale: f64, draw_cursor: bool) -> (Vec<NeonElement<R>>, Color32F)
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    // Blanked by `session.idle`, or locked: nothing of the session shows.
    if neon.protocols.idle.blanked || neon.locked() {
        let mut items: Vec<NeonElement<R>> = Vec::new();
        if !neon.protocols.idle.blanked {
            // The locker's surface for the primary screen; the others mirror it.
            if let Some(surface) = neon.lock_surface() {
                items.extend(smithay::backend::renderer::element::surface::render_elements_from_surface_tree(
                    renderer,
                    &surface,
                    (0, 0),
                    Scale::from(scale),
                    1.0,
                    Kind::Unspecified,
                ));
            }
        }
        return (items, Color32F::new(0.0, 0.0, 0.0, 1.0));
    }
    let now = neon.now();
    // A tile held at a page edge flips the page after a moment.
    neon.grid.drag_tick(now);
    // Keyboard focus waits for a zoom into a channel to end.
    let zooming = neon.grid.zooming(now);
    if neon.visual.was_zooming && !zooming {
        neon.update_focus();
    }
    neon.visual.was_zooming = zooming;
    let frame = neon.grid.frame(now);
    let placed = neon.placements(&frame);
    let keyboard = neon.keys_layout();
    let keys_state = (neon.keys.shift, neon.keys.symbols, neon.keys.hover, neon.keys.pressed);
    let prompts: Vec<(Placed, smithay::desktop::Window)> = neon
        .prompts
        .iter()
        .filter_map(|id| Some((neon.prompt_placed(*id)?, neon.windows.get(id)?.window.clone())))
        .collect();
    let ime_popups = {
        let mut all = placed.clone();
        all.extend(prompts.iter().map(|(p, _)| p.clone()));
        neon.ime_popup_places(&all)
    };
    let clock = clock_text(neon);
    let pal = Palette::new(&neon.assets);
    let cfg = &neon.cfg;
    let bare = cfg.shell.home == HomeSurface::Tty;
    let clear = if bare {
        cfg.barebones.background.to_f32()
    } else if cfg.theme.background.kind == BackgroundKind::Color {
        cfg.theme.background.color.to_f32()
    } else {
        pal.background.to_f32()
    };
    let layout = neon.grid.layout.clone();
    let output = neon.output.clone();
    let shader_bg = neon.visual.shader_bg;
    let tint = neon.displays.tint;
    let label = output.as_ref().and_then(|o| identify_label(neon, &o.name()));
    let calibrate_target = neon.remotes.calibrating.map(crate::remote::Corner::target);
    let boot_view = BootView::of(neon);
    let osd = neon.osd_now();
    let clip = neon.clipboard.overlay.map(|sel| {
        let rows = neon.clipboard_rows(neon.grid.layout.output);
        let items: Vec<(String, String, bool)> = neon
            .clipboard
            .history
            .iter()
            .take(rows.len())
            .map(|e| (e.kind().to_owned(), e.preview(), e.pinned))
            .collect();
        (sel, rows, items)
    });
    let battery = neon.cfg.power.show_battery.then(|| neon.power.supply.battery.clone()).flatten();
    let layout_badge = neon.layout_badge();
    let board_unread = if neon.cfg.board.badge { neon.board_unread } else { 0 };
    // NeonAvatar: the grid's chip and the picker's cards (avatar SVG, name).
    let card = |p: &serde_json::Value| {
        (crate::profiles::avatar_svg(p, 256), p["name"].as_str().unwrap_or_default().to_owned())
    };
    let chip = neon.cfg.profiles.show_on_grid.then(|| neon.profiles.active()).flatten().map(|p| card(&p));
    let picker = neon.profiles.picker.map(|sel| (sel, neon.profiles.all().iter().map(card).collect::<Vec<_>>()));
    // A spectrum counts while the sound service keeps it coming.
    let spectrum = neon.spectrum.as_ref().filter(|(_, at)| now - at < 1500.0).map(|(b, _)| b.clone());
    let assets = &mut neon.assets;

    // Texture store for this renderer; rebuilt when the renderer or the
    // asset generation (theme, icons, fonts…) changes.
    let tex = &mut neon.textures;
    tex.frame += 1;
    let ctx = renderer.context_id();
    let generation = assets.generation();
    let stale = tex
        .store
        .as_ref()
        .and_then(|s| s.downcast_ref::<Store<R::TextureId>>())
        .is_none_or(|s| s.ctx != ctx || s.generation != generation);
    if stale {
        tex.store = Some(Box::new(Store::<R::TextureId> { ctx, generation, map: HashMap::new(), bytes: 0 }));
    }
    let store = tex.store.as_mut().and_then(|s| s.downcast_mut::<Store<R::TextureId>>()).expect("texture store");
    neon.painter.begin();
    let mut sc: Scene<'_, R> = Scene {
        renderer,
        painter: &mut neon.painter,
        store,
        ids: &mut tex.ids,
        used: &mut tex.used,
        frame_no: tex.frame,
        scale,
        items: Vec::new(),
    };
    let out = layout.output;
    let ga = frame.grid_opacity;
    let focus_opaque = frame.focus.as_ref().is_some_and(|f| f.progress >= 0.999);
    let mut animated = false;

    // ── background ──
    let mut bg_rect = None;
    if !bare && !focus_opaque {
        bg_rect = Some(out);
        let (pw, ph) = ((out.w * scale).round() as u32, (out.h * scale).round() as u32);
        let t = now / 1000.0;
        if shader_bg {
            animated |= assets.background_motion().0;
        } else {
            let sprite = assets.sprite(pw, ph, t);
            animated |= sprite.is_some();
            if let Some(r) = sprite.or_else(|| assets.background(pw, ph)) {
                sc.image("bg", &r, out, 1.0);
            }
        }
        if let Some(p) = assets.particles()
            && ga > 0.001
            && let Some(dot) = assets.soft_dot(px(p.size, scale), p.color)
        {
            animated = true;
            let (dw, dh) = sc.natural(&dot);
            let ts = t * p.speed;
            for i in 0..p.count {
                let fi = f64::from(i);
                // Each particle drifts on its own slow Lissajous path.
                let fx = 0.05 + (fi * 0.618_034).fract() * 0.07;
                let fy = 0.04 + (fi * 0.414_214).fract() * 0.06;
                let x = 0.5 + 0.55 * (ts * fx * std::f64::consts::TAU + fi * 1.7).sin();
                let y = 0.5 + 0.5 * (ts * fy * std::f64::consts::TAU + fi * 2.3).cos();
                let a = 0.35 + 0.25 * (ts * 0.4 + fi * 0.9).sin();
                let c = Rect::new(out.x + x * out.w - dw / 2.0, out.y + y * out.h - dh / 2.0, dw, dh);
                sc.image(&format!("particle/{i}"), &dot, c, a * ga);
            }
        }
    }

    if let Some(o) = &output {
        sc.layers(o, &[WlrLayer::Background, WlrLayer::Bottom]);
    }

    // ── grid layer ──
    let mut clock_drawn = String::new();
    if ga > 0.001 {
        let fcfg = &cfg.theme.frame;
        let radius = fcfg.radius.max(0.0);
        let glow = assets.glow(scale);
        let frame_normal = assets.frame(FrameState::Normal, scale);
        let frame_hover = assets.frame(FrameState::Hover, scale);
        let frame_empty = assets.frame(FrameState::Empty, scale);
        let tile_panel = panel_nine(assets, radius, scale, pal.surface);
        let empty_panel = panel_nine(assets, radius, scale, faded(pal.surface_alt, 0.55));
        let pad = fcfg.width.max(0.0) + 0.3 * radius;
        let icon_base = px(layout.tile_h * 0.46, scale);
        let label_max = (layout.tile_w - 24.0).max(16.0);
        let mut label_pill: Option<(NineSlice, f64)> = None;
        for t in &frame.tiles {
            if !t.rect.intersects(&out) {
                continue;
            }
            let key = if t.dragging { "tile/held".to_owned() } else { format!("tile/{}/{}", t.page, t.slot) };
            let channel = t.channel.as_ref().and_then(|c| neon.grid.channels.get(c));
            if t.drop_target && !bare {
                sc.outline(&format!("{key}/drop"), t.rect.inset(-4.0, -4.0, -4.0, -4.0), 3.0, pal.accent.to_f32());
            }
            if bare {
                let c = cfg.barebones.outline_color.to_f32();
                let a = if channel.is_some() { 1.0 } else { 0.35 };
                sc.outline(&key, t.rect, cfg.barebones.outline_width.max(1.0), with_alpha(c, a * ga));
                continue;
            }
            let h = t.highlight.clamp(0.0, 1.0);
            let grow = t.rect.h / layout.tile_h.max(1.0);
            if h > 0.01
                && let Some(g) = &glow
            {
                sc.nine(&format!("{key}/glow"), g, t.rect, h * ga, false);
            }
            let Some(ch) = channel else {
                let a = match cfg.grid.empty_slot {
                    EmptySlot::Frame => 1.0,
                    EmptySlot::Dim => 0.5,
                    EmptySlot::Hidden => 0.0,
                };
                if let Some(p) = &empty_panel {
                    sc.nine(&format!("{key}/bg"), p, t.rect, a * ga, true);
                }
                if cfg.grid.empty_slot == EmptySlot::Frame
                    && let Some(f) = &frame_empty
                {
                    sc.nine(&format!("{key}/frame"), f, t.rect, ga, true);
                }
                continue;
            };
            if let Some(p) = &tile_panel {
                sc.nine(&format!("{key}/bg"), p, t.rect, ga, true);
            }
            let inner = t.rect.inset(pad, pad, pad, pad);
            let thumb = placed.iter().find(|p| {
                !p.live
                    && p.clip.is_some()
                    && Some(p.id) == ch.main_window()
                    && frame.focus.as_ref().is_none_or(|f| f.channel != ch.id)
            });
            let preview_live = cfg.grid.live_previews && ch.preview == PreviewKind::Live;
            let banner = (ch.preview == PreviewKind::Banner && !ch.banner.is_empty())
                .then(|| {
                    let base = Rect::new(0.0, 0.0, layout.tile_w - 2.0 * pad, layout.tile_h - 2.0 * pad);
                    assets.image(&ch.banner, px(base.w, scale), px(base.h, scale), neontv_assets::raster::Fit::Cover)
                })
                .flatten();
            match (thumb, preview_live, banner) {
                (Some(p), true, _) => {
                    if let Some(e) = neon.windows.get(&p.id) {
                        let w = e.window.clone();
                        sc.window(&w, p);
                    }
                }
                (_, _, Some(b)) => sc.image(&format!("{key}/banner"), &b, inner, ga),
                _ => {
                    let tile = (layout.tile_w, layout.tile_h);
                    let bands = spectrum.as_ref().filter(|_| ch.preview == PreviewKind::Visualizer);
                    if let Some(b) = bands {
                        let at_rest = Rect::new(0.0, 0.0, tile.0, tile.1);
                        let key = format!("{key}/spectrum");
                        overlay::spectrum(&mut sc, assets, &pal, b, &key, at_rest, t.rect, (0.22, 0.12), ga);
                    }
                    let graphs = bands.is_some()
                        || ch.preview == PreviewKind::Monitor
                            && overlay::monitor_tile(
                                &mut sc,
                                assets,
                                cfg,
                                &pal,
                                &neon.telemetry,
                                &key,
                                t.rect,
                                tile,
                                pad,
                                ga,
                            );
                    let icon = if ch.icon.is_empty() { kind_icon(ch.kind) } else { ch.icon.as_str() };
                    let r = (!graphs)
                        .then(|| {
                            assets
                                .icon(icon, icon_base, None)
                                .or_else(|| assets.icon(kind_icon(ch.kind), icon_base, None))
                        })
                        .flatten();
                    if let Some(r) = r {
                        let (w, hh) = sc.natural(&r);
                        sc.image(&format!("{key}/icon"), &r, centered(t.rect, w * grow, hh * grow), ga);
                    }
                }
            }
            // Advanced: the channel's process tree on the tile.
            if cfg.telemetry.enabled
                && cfg.telemetry.tile_overlay
                && ch.preview != PreviewKind::Monitor
                && let Some(pid) = neon.telemetry.channel_pids.get(&ch.id)
            {
                let tile = (layout.tile_w, layout.tile_h);
                overlay::process_strip(&mut sc, assets, cfg, &pal, &neon.telemetry, &key, *pid, t.rect, tile, pad, ga);
            }
            if let Some(f) = &frame_normal {
                sc.nine(&format!("{key}/frame"), f, t.rect, (1.0 - h) * ga, true);
            }
            if h > 0.01
                && let Some(f) = &frame_hover
            {
                sc.nine(&format!("{key}/frame-hover"), f, t.rect, h * ga, true);
            }
            let show = match cfg.grid.labels {
                LabelMode::Always => 1.0,
                LabelMode::Hover => h,
                LabelMode::Never => 0.0,
            };
            if show > 0.01
                && !ch.title.is_empty()
                && let Some(r) =
                    assets.text(&ch.title, &cfg.fonts.label, "label", scale, pal.tile_label, Some(label_max))
            {
                let (w, lh) = sc.natural(&r);
                let x = t.rect.center().x - w / 2.0;
                match cfg.grid.label_position {
                    LabelPosition::Inside => {
                        let y = t.rect.bottom() - pad - lh - 8.0;
                        let pill_r = (lh + 8.0) / 2.0;
                        if label_pill.as_ref().is_none_or(|(_, r)| (*r - pill_r).abs() > 0.5) {
                            label_pill =
                                panel_nine(assets, pill_r, scale, faded(pal.background, 0.72)).map(|p| (p, pill_r));
                        }
                        if let Some((p, _)) = &label_pill {
                            let bg = Rect::new(x - 12.0, y - 4.0, w + 24.0, lh + 8.0);
                            sc.nine(&format!("{key}/label-bg"), p, bg, show * ga, true);
                        }
                        sc.image_at(&format!("{key}/label"), &r, x, y, show * ga);
                    }
                    LabelPosition::Below => {
                        sc.image_at(&format!("{key}/label"), &r, x, t.rect.bottom() + 4.0, show * ga);
                    }
                }
            }
        }

        // Corner buttons and page arrows.
        for b in &frame.buttons {
            let key = format!("button/{:?}", b.target);
            if bare {
                sc.outline(&key, b.rect, 1.0, with_alpha(cfg.barebones.outline_color.to_f32(), ga));
                continue;
            }
            let h = b.highlight.clamp(0.0, 1.0);
            // A theme may draw its own buttons.
            let themed = match b.target {
                Target::CornerLeft => Some("options"),
                Target::CornerRight => Some("board"),
                Target::PagePrev => Some("page_prev"),
                Target::PageNext => Some("page_next"),
                _ => None,
            }
            .and_then(|name| assets.button(name, px(b.rect.w, scale), px(b.rect.h, scale)));
            // NeonBoard's corner button shows the unread notices.
            let badge = match b.target {
                Target::CornerLeft => Some(&cfg.grid.corner_buttons.left),
                Target::CornerRight => Some(&cfg.grid.corner_buttons.right),
                _ => None,
            }
            .filter(|spec| {
                spec.call == "channel.open"
                    && spec.params.as_ref().is_some_and(|p| p["channel"] == "board")
                    && board_unread > 0
            })
            .map(|_| board_unread);
            if let Some(img) = themed {
                let (w, ih) = sc.natural(&img);
                let grow = 1.0 + 0.08 * h;
                sc.image(&format!("{key}/themed"), &img, centered(b.rect, w * grow, ih * grow), (0.8 + 0.2 * h) * ga);
                if let Some(n) = badge {
                    corner_badge(&mut sc, assets, cfg, &pal, &key, b.rect, n, ga);
                }
                continue;
            }
            match b.target {
                Target::CornerLeft | Target::CornerRight => {
                    let left = b.target == Target::CornerLeft;
                    let spec = if left { &cfg.grid.corner_buttons.left } else { &cfg.grid.corner_buttons.right };
                    let d = px(b.rect.w.min(b.rect.h), scale);
                    let ring = (3.0 * scale) as f32;
                    let normal = assets.disc(d, pal.button, pal.tile_frame, ring);
                    let hover = assets.disc(d, pal.button, pal.accent, ring);
                    // Disc rasters carry a 1 px margin.
                    let m = 1.0 / scale;
                    let face = b.rect.inset(-m, -m, -m, -m);
                    if let Some(r) = normal {
                        sc.image(&format!("{key}/disc"), &r, face, (1.0 - h) * ga);
                    }
                    if let Some(r) = hover.filter(|_| h > 0.01) {
                        sc.image(&format!("{key}/disc-hover"), &r, face, h * ga);
                    }
                    let icon = if spec.icon.is_empty() { "neontv-app" } else { spec.icon.as_str() };
                    if let Some(r) = assets.icon(icon, px(b.rect.h * 0.5, scale), None) {
                        let (w, ih) = sc.natural(&r);
                        sc.image(&format!("{key}/icon"), &r, centered(b.rect, w, ih), ga);
                    }
                    if !spec.label.is_empty()
                        && let Some(r) = assets.text(&spec.label, &cfg.fonts.ui, "ui", scale, pal.button_text, None)
                    {
                        let (w, th) = sc.natural(&r);
                        let gap = 14.0;
                        let x = if left { b.rect.right() + gap } else { b.rect.x - gap - w };
                        let y = b.rect.center().y - th / 2.0;
                        sc.image_at(&format!("{key}/caption"), &r, x, y, (0.7 + 0.3 * h) * ga);
                    }
                    if let Some(n) = badge {
                        corner_badge(&mut sc, assets, cfg, &pal, &key, b.rect, n, ga);
                    }
                }
                Target::PagePrev | Target::PageNext => {
                    let left = b.target == Target::PagePrev;
                    let (w, hh) = (px(b.rect.w, scale), px(b.rect.h, scale));
                    if let Some(r) = assets.chevron(w, hh, pal.text_dim, left) {
                        sc.image(&format!("{key}/chevron"), &r, b.rect, (0.55 * (1.0 - h)) * ga);
                    }
                    if h > 0.01
                        && let Some(r) = assets.chevron(w, hh, pal.accent, left)
                    {
                        sc.image(&format!("{key}/chevron-hover"), &r, b.rect, h * ga);
                    }
                }
                _ => {}
            }
        }

        // The active profile, top left.
        if let Some((svg, name)) = &chip
            && !bare
        {
            let r = crate::profiles::chip_rect(layout.output);
            if let Some(img) = assets.svg_data(svg, px(r.w, scale), px(r.h, scale)) {
                sc.image("profile/chip", &img, r, ga);
            }
            let f = sized(&cfg.fonts.ui, 1.25, Some(700));
            if let Some(t) = assets.text(name, &f, "ui", scale, pal.text, Some(320.0)) {
                let (_, th) = sc.natural(&t);
                sc.image_at("profile/name", &t, r.right() + 12.0, r.center().y - th / 2.0, 0.9 * ga);
            }
        }

        // The battery, top right.
        if let Some(b) = &battery
            && !bare
        {
            let o = layout.output;
            let (bw, bh) = (40.0, 20.0);
            let body = Rect::new(o.right() - o.w * 0.035 - bw - 4.0, o.y + o.h * 0.022 + 14.0, bw, bh);
            let level = if b.percent <= cfg.power.critical_percent.max(10) {
                pal.urgent
            } else if b.percent <= 30 {
                pal.warning
            } else {
                pal.success
            };
            sc.outline("battery/body", body, 2.0, faded(pal.text, 0.85 * ga).to_f32());
            sc.rect(
                "battery/nub",
                Rect::new(body.right(), body.y + 6.0, 4.0, 8.0),
                faded(pal.text, 0.85 * ga).to_f32(),
            );
            let inner = body.inset(4.0, 4.0, 4.0, 4.0);
            let fill = f64::from(b.percent.min(100)) / 100.0;
            sc.rect("battery/fill", Rect::new(inner.x, inner.y, inner.w * fill, inner.h), faded(level, ga).to_f32());
            let charging = b.status == "Charging" || b.status == "Full";
            let text = format!("{}{}%", if charging { "⚡ " } else { "" }, b.percent);
            let f = sized(&cfg.fonts.ui, 1.2, Some(700));
            if let Some(t) = assets.text(&text, &f, "ui", scale, pal.text, None) {
                let (tw, th) = sc.natural(&t);
                sc.image_at("battery/text", &t, body.x - tw - 10.0, body.center().y - th / 2.0, 0.9 * ga);
            }
        }

        // The keyboard layout, left of the battery.
        if let Some(code) = &layout_badge
            && !bare
        {
            let o = layout.output;
            let f = sized(&cfg.fonts.ui, 1.15, Some(800));
            if let Some(t) = assets.text(code, &f, "ui", scale, pal.text, None) {
                let (tw, th) = sc.natural(&t);
                let right = o.right() - o.w * 0.035 - if battery.is_some() { 150.0 } else { 0.0 };
                let chip = Rect::new(right - tw - 20.0, o.y + o.h * 0.022 + 10.0, tw + 20.0, th + 8.0);
                sc.outline("kbd/chip", chip, 1.5, faded(pal.accent_alt, 0.9 * ga).to_f32());
                sc.image_at("kbd/text", &t, chip.x + 10.0, chip.y + 4.0, ga);
            }
        }

        // Page dots.
        if let Some((first, _)) = frame.dots.first() {
            let d = px(first.w, scale);
            let on = assets.disc(d, pal.accent, pal.accent, 0.0);
            let off = assets.disc(d, faded(pal.text_dim, 0.5), pal.text_dim, 0.0);
            for (i, (r, active)) in frame.dots.iter().enumerate() {
                if let Some(img) = if *active { &on } else { &off } {
                    let m = 1.0 / scale;
                    sc.image(&format!("dot/{i}"), img, r.inset(-m, -m, -m, -m), ga);
                }
            }
        }

        // Clock and date. The time is laid out in pieces split at `:` so
        // a blinking separator never moves the digits.
        if let Some((time, hidden, date)) = &clock {
            let mut big = cfg.fonts.title.clone();
            big.size *= 1.6;
            let pieces: Vec<Option<Raster>> =
                time.split(':').map(|p| assets.text(p, &big, "title", scale, pal.text, None)).collect();
            let colon = time.contains(':').then(|| assets.text(":", &big, "title", scale, pal.text, None)).flatten();
            let day = assets.text(date, &cfg.fonts.ui, "ui", scale, pal.text_dim, None);
            let sizes: Vec<(f64, f64)> =
                pieces.iter().map(|p| p.as_ref().map(|r| sc.natural(r)).unwrap_or_default()).collect();
            let (cw, ch) = colon.as_ref().map(|r| sc.natural(r)).unwrap_or_default();
            let tw = sizes.iter().map(|s| s.0).sum::<f64>() + cw * (pieces.len().saturating_sub(1)) as f64;
            let th = sizes.iter().map(|s| s.1).fold(ch, f64::max);
            let (dw, dh) = day.as_ref().map(|d| sc.natural(d)).unwrap_or_default();
            if tw > 0.0 {
                let area = neontv_grid::layout::place(layout.safe, &cfg.grid.clock.placement, tw.max(dw), th + dh);
                let mut x = area.center().x - tw / 2.0;
                for (i, (piece, (w, _))) in pieces.iter().zip(&sizes).enumerate() {
                    if i > 0 {
                        if let Some(c) = &colon {
                            sc.image_at(&format!("clock/sep{i}"), c, x, area.y, if *hidden { 0.0 } else { ga });
                        }
                        x += cw;
                    }
                    if let Some(r) = piece {
                        sc.image_at(&format!("clock/time{i}"), r, x, area.y, ga);
                    }
                    x += w;
                }
                if let Some(d) = &day {
                    sc.image_at("clock/date", d, area.center().x - dw / 2.0, area.y + th, ga);
                }
                clock_drawn = clock_key(time, *hidden, date);
            }
        }

        // Advanced/Expert metric chips.
        if cfg.telemetry.enabled {
            overlay::chips(&mut sc, assets, cfg, &pal, &neon.telemetry, layout.safe, ga);
        }
    }

    // ── preview card ──
    if let Some(pv) = &frame.preview
        && !bare
        && let Some(ch) = neon.grid.channels.get(&pv.channel).cloned()
    {
        animated = true;
        let r = pv.rect;
        let k = "preview";
        let t = now / 1000.0;
        let grow = r.h / layout.tile_h.max(1.0);
        let fcfg = &cfg.theme.frame;
        let radius = fcfg.radius.max(0.0);
        let pad = fcfg.width.max(0.0) + 0.3 * radius;
        let glow = assets.glow(scale);
        let tile_panel = panel_nine(assets, radius, scale, pal.surface);
        let frame_hover = assets.frame(FrameState::Hover, scale);
        if let Some(g) = &glow {
            sc.nine(&format!("{k}/glow"), g, r.inset(-8.0, -8.0, -8.0, -8.0), pv.progress, false);
        }
        if let Some(p) = &tile_panel {
            sc.nine(&format!("{k}/bg"), p, r, 1.0, true);
        }
        let inner = r.inset(pad * grow, pad * grow, pad * grow, pad * grow);
        // The channel's window when it runs, else its banner (slowly
        // drifting) or its icon (floating).
        let window = ch.main_window().and_then(|id| neon.windows.get(&id).map(|e| (id, e.window.clone())));
        let banner = (!ch.banner.is_empty())
            .then(|| {
                assets.image(
                    &ch.banner,
                    px(inner.w * 1.08, scale),
                    px(inner.h * 1.08, scale),
                    neontv_assets::raster::Fit::Cover,
                )
            })
            .flatten();
        match (window, banner) {
            (Some((id, w)), _) => {
                let g = w.geometry().size;
                let f = (inner.w / f64::from(g.w.max(1))).min(inner.h / f64::from(g.h.max(1)));
                let (ww, wh) = (f64::from(g.w) * f, f64::from(g.h) * f);
                let rect = Rect::new(inner.x + (inner.w - ww) / 2.0, inner.y + (inner.h - wh) / 2.0, ww, wh);
                let p = Placed { id, rect, scale: f, alpha: 1.0, live: false, clip: Some(inner) };
                sc.window(&w, &p);
            }
            (None, Some(b)) => {
                // A slow pan across a slightly larger banner.
                let (bw, bh) = (f64::from(b.width()), f64::from(b.height()));
                let (vw, vh) = (bw / 1.08, bh / 1.08);
                let u = 0.5 + 0.5 * (t * 0.35).sin();
                let src = Rect::new((bw - vw) * u, (bh - vh) * (1.0 - u), vw, vh);
                sc.image_kind(&format!("{k}/banner"), &b, Some(src), inner, 1.0, Kind::Unspecified);
            }
            (None, None) => {
                let icon = if ch.icon.is_empty() { kind_icon(ch.kind) } else { ch.icon.as_str() };
                let size = px(inner.h * 0.55, scale);
                if let Some(ic) = assets.icon(icon, size, None).or_else(|| assets.icon(kind_icon(ch.kind), size, None))
                {
                    let (w, h) = sc.natural(&ic);
                    let breathe = 1.0 + 0.035 * (t * 1.3).sin();
                    let bob = (t * 1.7).sin() * inner.h * 0.025;
                    let c = centered(inner, w * breathe, h * breathe);
                    sc.image(&format!("{k}/icon"), &ic, c.offset(0.0, bob), 1.0);
                }
            }
        }
        // A light sweeping across the card every few seconds.
        let period = 3.6;
        let u = (t % period) / period;
        // Soft edges: a brighter core between two fainter bands.
        let band = inner.w * 0.08;
        let x = inner.x - 3.0 * band + (inner.w + 6.0 * band) * u;
        for (i, (dx, a)) in [(0.0, 0.025), (band, 0.045), (2.0 * band, 0.025)].iter().enumerate() {
            let x0 = (x + dx).max(inner.x);
            let x1 = (x + dx + band).min(inner.right());
            if x1 - x0 > 0.5 {
                let sweep = Rect::new(x0, inner.y, x1 - x0, inner.h);
                sc.rect(format!("{k}/sheen{i}"), sweep, with_alpha(pal.text.to_f32(), a * pv.progress));
            }
        }
        if let Some(f) = &frame_hover {
            sc.nine(&format!("{k}/frame"), f, r, 1.0, true);
        }
        // The title, over the bottom of the card.
        if !ch.title.is_empty() {
            let mut big = cfg.fonts.title.clone();
            big.size *= 1.15;
            if let Some(tr) = assets.text(&ch.title, &big, "title", scale, pal.text, Some(inner.w * 0.9)) {
                let (w, h) = sc.natural(&tr);
                let x = r.center().x - w / 2.0;
                let y = inner.bottom() - h - 14.0;
                sc.rect(
                    format!("{k}/title-bg"),
                    Rect::new(inner.x, y - 10.0, inner.w, h + 20.0),
                    with_alpha(pal.background.to_f32(), 0.55),
                );
                sc.image_at(&format!("{k}/title"), &tr, x, y, pv.progress);
            }
        }
        // Menu and Start.
        for b in &pv.buttons {
            let (label, primary) = match b.target {
                neontv_grid::Target::PreviewStart => ("Start", true),
                _ => ("Menu", false),
            };
            let bk = format!("{k}/{label}");
            let h = b.highlight.clamp(0.0, 1.0);
            let radius = b.rect.h / 2.0;
            let fill = if primary { pal.accent } else { pal.button };
            // Menu gets a rounded border: the frame colour behind a slightly
            // smaller fill.
            let face = if primary {
                b.rect
            } else {
                if let Some(p) = panel_nine(assets, radius, scale, if h > 0.5 { pal.accent } else { pal.tile_frame }) {
                    sc.nine(&format!("{bk}/edge"), &p, b.rect, 1.0, true);
                }
                b.rect.inset(2.0, 2.0, 2.0, 2.0)
            };
            if let Some(p) = panel_nine(assets, (radius - 2.0).max(1.0), scale, fill) {
                sc.nine(&format!("{bk}/bg"), &p, face, if primary { 0.8 + 0.2 * h } else { 1.0 }, true);
            }
            if h > 0.01
                && let Some(g) = &glow
            {
                sc.nine(&format!("{bk}/glow"), g, b.rect, h, false);
            }
            let color = if primary { pal.background } else { pal.text };
            if let Some(tr) = assets.text(label, &cfg.fonts.title, "title", scale, color, None) {
                let (w, th) = sc.natural(&tr);
                sc.image_at(
                    &format!("{bk}/label"),
                    &tr,
                    b.rect.center().x - w / 2.0,
                    b.rect.center().y - th / 2.0,
                    1.0,
                );
            }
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
                    sc.window(&w, p);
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
            (None, Some(c)) if !bare => {
                // Waiting for the channel's program (or a non-window channel).
                if let Some(p) = panel_nine(assets, cfg.theme.frame.radius.max(0.0), scale, pal.surface) {
                    sc.nine("focus/bg", &p, f.rect, 1.0, true);
                }
                let bands = spectrum.as_ref().filter(|_| c.kind == ChannelKind::Visualizer);
                if let Some(b) = bands {
                    let fr = layout.focus_rect;
                    overlay::spectrum(&mut sc, assets, &pal, b, "focus/spectrum", fr, f.rect, (0.2, 0.1), 1.0);
                }
                let dash = bands.is_some()
                    || c.kind == ChannelKind::Monitor
                        && overlay::dashboard(
                            &mut sc,
                            assets,
                            cfg,
                            &pal,
                            &neon.telemetry,
                            layout.focus_rect,
                            f.rect,
                            f.progress.clamp(0.0, 1.0),
                        );
                if !dash {
                    let icon = if c.icon.is_empty() { kind_icon(c.kind) } else { c.icon.as_str() };
                    let size = px((layout.focus_rect.h * 0.22).min(256.0), scale);
                    let grow = f.rect.h / layout.focus_rect.h.max(1.0);
                    if let Some(r) =
                        assets.icon(icon, size, None).or_else(|| assets.icon(kind_icon(c.kind), size, None))
                    {
                        let (w, h) = sc.natural(&r);
                        let at = centered(f.rect, w * grow, h * grow).offset(0.0, -h * grow * 0.15);
                        sc.image("focus/icon", &r, at, 1.0);
                    }
                    if f.progress > 0.5
                        && let Some(r) = assets.text(&c.title, &cfg.fonts.title, "title", scale, pal.text, None)
                    {
                        let (w, h) = sc.natural(&r);
                        let y = f.rect.center().y + f.rect.h * 0.16;
                        sc.image_at(
                            "focus/title",
                            &r,
                            f.rect.center().x - w / 2.0,
                            y - h / 2.0,
                            (f.progress - 0.5) * 2.0,
                        );
                    }
                }
            }
            (None, Some(_)) => sc.outline("focus/outline", f.rect, 1.0, cfg.barebones.outline_color.to_f32()),
            _ => {}
        }
        let overlays: Vec<&Placed> = placed.iter().filter(|p| p.live && Some(p.id) != main).collect();
        if !overlays.is_empty() {
            sc.rect("focus/dim", layout.focus_rect, with_alpha([0.0, 0.0, 0.0, 1.0], cfg.windows.overlay.dim));
        }
        for (i, p) in overlays.into_iter().enumerate() {
            if let Some(e) = neon.windows.get(&p.id) {
                let w = e.window.clone();
                sc.window(&w, p);
                let (width, color) = if bare {
                    (cfg.barebones.outline_width.max(1.0), cfg.barebones.outline_color.to_f32())
                } else {
                    (1.0, pal.tile_frame.to_f32())
                };
                sc.outline(&format!("overlay/{i}"), p.rect, width, color);
            }
        }
    }
    if let Some(b) = &frame.back_button {
        // Faint until hovered, so it does not cover the channel.
        let h = b.highlight.clamp(0.0, 1.0);
        let a = 0.35 + 0.65 * h;
        if bare {
            sc.outline("back", b.rect, 1.0, with_alpha(cfg.barebones.outline_color.to_f32(), a));
        } else if let Some(img) = assets.button("back", px(b.rect.w, scale), px(b.rect.h, scale)) {
            let (w, ih) = sc.natural(&img);
            sc.image("back/themed", &img, centered(b.rect, w, ih), a);
        } else {
            let d = px(b.rect.w.min(b.rect.h), scale);
            let m = 1.0 / scale;
            let face = b.rect.inset(-m, -m, -m, -m);
            if let Some(r) = assets.disc(d, pal.button, pal.tile_frame, (2.0 * scale) as f32) {
                sc.image("back/disc", &r, face, a * (1.0 - h));
            }
            if h > 0.01
                && let Some(r) = assets.disc(d, pal.button, pal.accent, (2.0 * scale) as f32)
            {
                sc.image("back/disc-hover", &r, face, h);
            }
            if let Some(r) = assets.icon("neontv-back", px(b.rect.h * 0.55, scale), None) {
                let (w, ih) = sc.natural(&r);
                sc.image("back/icon", &r, centered(b.rect, w, ih), a);
            }
        }
    }

    if let Some(o) = &output {
        sc.layers(o, &[WlrLayer::Top, WlrLayer::Overlay]);
    }

    // ── system prompts: above everything, the rest dimmed ──
    if !prompts.is_empty() {
        sc.rect("prompt/dim", out, with_alpha([0.0, 0.0, 0.0, 1.0], cfg.windows.overlay.dim.max(0.35)));
        for (i, (p, w)) in prompts.iter().enumerate() {
            sc.window(w, p);
            sc.outline(&format!("prompt/{i}"), p.rect, 1.0, pal.accent.to_f32());
        }
    }

    // ── Bare Bones console ──
    if bare {
        let bb = &cfg.barebones;
        let mono = &cfg.fonts.mono;
        let width = (out.w - 32.0).max(16.0);
        let prompt = format!("{}{}_", bb.prompt, neon.console.input);
        if let Some(pr) = assets.text(&prompt, mono, "mono", scale, bb.text_color, Some(width)) {
            let (_, lh) = sc.natural(&pr);
            let rows = match bb.position {
                TtyPosition::Full => ((out.h - 16.0) / lh.max(1.0)).floor().max(1.0) as usize - 1,
                _ => bb.lines.max(1) as usize,
            };
            let height = if bb.position == TtyPosition::Full { out.h } else { (rows as f64 + 1.0) * lh + 16.0 };
            let y0 = if bb.position == TtyPosition::Bottom { out.bottom() - height } else { out.y };
            let panel = Rect::new(out.x, y0, out.w, height);
            sc.rect("console/bg", panel, with_alpha(bb.background.to_f32(), bb.opacity));
            let edge = match bb.position {
                TtyPosition::Bottom => Some(Rect::new(out.x, y0, out.w, 1.0)),
                TtyPosition::Top => Some(Rect::new(out.x, y0 + height - 1.0, out.w, 1.0)),
                TtyPosition::Full => None,
            };
            if let Some(e) = edge {
                sc.rect("console/edge", e, with_alpha(bb.outline_color.to_f32(), 0.6));
            }
            let lines: Vec<(LineKind, String)> = neon.console.tail(rows).cloned().collect();
            let mut y = y0 + 8.0 + (rows - lines.len()) as f64 * lh;
            for (i, (kind, text)) in lines.iter().enumerate() {
                let color = match kind {
                    LineKind::Event => faded(bb.text_color, 0.7),
                    LineKind::Input => bb.outline_color,
                    LineKind::Error => Color::rgb(0xff, 0x5f, 0x5f),
                    LineKind::Call | LineKind::Result => bb.text_color,
                };
                let line = format!("{} {text}", kind.marker());
                if let Some(r) = assets.text(&line, mono, "mono", scale, color, Some(width)) {
                    sc.image_at(&format!("console/{i}"), &r, out.x + 16.0, y, 1.0);
                }
                y += lh;
            }
            sc.image_at("console/prompt", &pr, out.x + 16.0, y, 1.0);
        }
    }

    // ── NeonKeys ──
    if let Some((panel, keys)) = &keyboard {
        let (shift, symbols, hover, pressed) = keys_state;
        let radius = (panel.h * 0.06).clamp(8.0, 24.0);
        if let Some(p) = panel_nine(assets, radius, scale, faded(pal.surface, 0.96)) {
            sc.nine("keys/panel", &p, panel.inset(0.0, 0.0, -radius, 0.0), 1.0, true);
        }
        sc.rect("keys/edge", Rect::new(panel.x + radius, panel.y, panel.w - 2.0 * radius, 2.0), pal.accent.to_f32());
        let key_r = (keys.first().map_or(10.0, |k| k.rect.h) * 0.18).clamp(4.0, 14.0);
        let plain = panel_nine(assets, key_r, scale, pal.surface_alt);
        let lit = panel_nine(assets, key_r, scale, pal.accent);
        let held = panel_nine(assets, key_r, scale, faded(pal.accent, 0.35));
        for (i, k) in keys.iter().enumerate() {
            let kk = format!("keys/k{i}");
            let flash = pressed.filter(|(j, at)| *j == i && now - at < 160.0).is_some();
            let on = matches!(k.key, crate::keys::Key::Shift) && shift;
            let face = if flash || hover == Some(i) {
                &lit
            } else if on {
                &held
            } else {
                &plain
            };
            if let Some(f) = face {
                sc.nine(&format!("{kk}/bg"), f, k.rect, 1.0, true);
            }
            let label = match &k.key {
                crate::keys::Key::Page if symbols => "ABC".to_owned(),
                crate::keys::Key::Space => format!("{:?}", cfg.keys.layout).to_uppercase(),
                other => other.label(shift),
            };
            let color = if flash || hover == Some(i) { pal.background } else { pal.text };
            let mut font = cfg.fonts.ui.clone();
            font.size = (k.rect.h * 0.42).clamp(10.0, 40.0);
            if !label.is_empty()
                && let Some(t) = assets.text(&label, &font, "ui", scale, color, Some(k.rect.w))
            {
                let (w, h) = sc.natural(&t);
                sc.image_at(&format!("{kk}/label"), &t, k.rect.center().x - w / 2.0, k.rect.center().y - h / 2.0, 1.0);
            }
        }
    }

    // ── input method popups (candidate lists) ──
    for (surface, (x, y)) in &ime_popups {
        let loc: Point<i32, Physical> = ((x * scale).round() as i32, (y * scale).round() as i32).into();
        let mut elems: Vec<NeonElement<R>> =
            smithay::backend::renderer::element::surface::render_elements_from_surface_tree(
                sc.renderer,
                surface,
                loc,
                Scale::from(scale),
                1.0,
                Kind::Unspecified,
            );
        elems.reverse();
        sc.items.extend(elems);
    }

    // `session.idle.dim_after_s`: darken everything but the pointer.
    if neon.protocols.idle.dimmed {
        sc.rect("idle/dim", layout.output, [0.0, 0.0, 0.0, 0.6]);
    }
    screen_overlays(&mut sc, assets, cfg, &pal, "primary", layout.output, tint, label);
    if let Some((tx, ty)) = calibrate_target {
        calibration_target(&mut sc, assets, cfg, &pal, layout.output, tx, ty);
    }
    if let Some((sel, rows, items)) = &clip {
        draw_clipboard(&mut sc, assets, cfg, &pal, layout.output, *sel, rows, items);
    }
    if let Some((o, alpha)) = &osd {
        draw_osd(&mut sc, assets, cfg, &pal, layout.output, o, *alpha);
    }
    if let Some((sel, cards)) = &picker {
        draw_picker(&mut sc, assets, cfg, &pal, layout.output, *sel, cards, now);
    }
    if let Some(b) = &boot_view {
        draw_boot(&mut sc, assets, cfg, &pal, layout.output, b);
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
                        sc.renderer,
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
                let size = f64::from(neon.cfg.cursor.size.max(8));
                match assets.cursor(px(size, scale)) {
                    Some((r, (hx, hy))) => {
                        let (w, h) = sc.natural(&r);
                        let dst = Rect::new(pos.x - hx / scale, pos.y - hy / scale, w, h);
                        sc.image_kind("cursor", &r, None, dst, 1.0, Kind::Cursor);
                    }
                    None => {
                        // No themed pointer: a plain square.
                        let s = size * 0.5;
                        sc.rect(
                            "cursor/edge",
                            Rect::new(pos.x - 1.0, pos.y - 1.0, s + 2.0, s + 2.0),
                            pal.text.to_f32(),
                        );
                        sc.rect("cursor/fill", Rect::new(pos.x, pos.y, s, s), pal.accent.to_f32());
                    }
                }
            }
        }
    }

    let mut items = sc.items;
    // Release slot ids and textures that are no longer drawn.
    let frame_no = tex.frame;
    tex.used.retain(|_, at| frame_no - *at < KEEP_SCENES);
    let used = &tex.used;
    tex.ids.retain(|k, _| used.contains_key(k));
    let budget = (neon.cfg.icons.cache_budget_mb.max(16) as usize) << 20;
    if let Some(store) = tex.store.as_mut().and_then(|s| s.downcast_mut::<Store<R::TextureId>>()) {
        store.map.retain(|_, (_, last, _)| frame_no - *last < TEXTURE_IDLE_FRAMES);
        store.bytes = store.map.values().map(|(_, _, b)| b).sum();
        while store.bytes > budget {
            let oldest = store.map.iter().filter(|(_, (_, last, _))| *last != frame_no).min_by_key(|(_, (_, l, _))| *l);
            match oldest.map(|(k, _)| *k).and_then(|k| store.map.remove(&k)) {
                Some((_, _, b)) => store.bytes -= b,
                None => break,
            }
        }
    }
    neon.painter.end();
    neon.visual.clock = clock_drawn;
    neon.visual.animated = animated;
    neon.visual.bg_rect = bg_rect;
    if animated {
        neon.visual.last_anim_ms = now;
    }
    items.reverse();
    (items, premul(clear))
}

/// Send frame callbacks: every frame for live windows, at
/// `grid.thumbnail_fps` for previews, once a second for hidden windows.
/// Frame callbacks for the layer surfaces of a mirroring screen.
pub fn send_layer_frames(neon: &mut Neon, output: &Output) {
    let elapsed = Duration::from_secs_f64(neon.now().max(0.0) / 1000.0);
    let map = layer_map_for_output(output);
    for l in map.layers() {
        l.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| Some(output.clone()));
    }
}

pub fn send_frames(neon: &mut Neon, output: &Output) {
    let now = neon.now();
    let frame = neon.grid.frame(now);
    let placed = neon.placements(&frame);
    let zooming = neon.grid.zooming(now);
    let prompts = neon.prompts.clone();
    let screen_channels: Vec<String> =
        neon.screens.iter().filter(|s| !s.mirror).filter_map(|s| s.channel.clone()).collect();
    let thumb_interval = 1000.0 / f64::from(neon.cfg.grid.thumbnail_fps.max(1));
    let elapsed = Duration::from_secs_f64(now / 1000.0);
    for (id, e) in neon.windows.iter_mut() {
        let on_screen = e.channel.as_ref().is_some_and(|c| screen_channels.contains(c));
        let interval = match placed.iter().find(|p| p.id == *id) {
            _ if prompts.contains(id) || on_screen => 0.0,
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
    for s in neon.ime_popup_surfaces() {
        smithay::desktop::utils::send_frames_surface_tree(&s, output, elapsed, Some(Duration::ZERO), |_, _| {
            Some(output.clone())
        });
    }
    for (ls, _) in neon.protocols.lock.surfaces.iter().filter(|(s, _)| s.alive()) {
        smithay::desktop::utils::send_frames_surface_tree(
            ls.wl_surface(),
            output,
            elapsed,
            Some(Duration::ZERO),
            |_, _| Some(output.clone()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neontv_config::Config;

    #[test]
    fn palette_follows_overrides() {
        let mut cfg = Config::default();
        cfg.theme.overrides.insert("accent".into(), "#00ff00".parse().unwrap());
        let engine = AssetEngine::new(&cfg);
        let p = Palette::new(&engine);
        assert_eq!(p.accent, Color::rgb(0, 255, 0));
        assert_eq!(premul([1.0, 1.0, 1.0, 0.5]), Color32F::new(0.5, 0.5, 0.5, 0.5));
        assert_eq!(faded(Color::rgb(1, 2, 3), 0.5).a, 128);
    }

    #[test]
    fn raster_sizes_are_shared() {
        assert_eq!(px(99.0, 1.0), 100);
        assert_eq!(px(101.0, 1.0), 100);
        assert_eq!(px(0.0, 1.0), 4);
        let c = centered(Rect::new(0.0, 0.0, 100.0, 50.0), 10.0, 10.0);
        assert_eq!((c.x, c.y), (45.0, 20.0));
    }

    #[test]
    fn frame_stats() {
        let mut s = FrameStats::default();
        assert!(s.record(1.0, 2.0).is_none());
        for i in 1..60 {
            assert!(s.record(1.0 + f64::from(i) * 16.0, 2.0).is_none());
        }
        let (fps, avg, max) = s.record(1001.0, 4.0).unwrap();
        assert!(fps > 55.0 && fps < 65.0);
        assert!(avg > 2.0 && max == 4.0);
        let (fps, _, max) = s.take_interval(1001.0).unwrap();
        assert!(fps > 55.0 && max == 4.0);
        assert!(s.take_interval(1500.0).is_none(), "no frames since");
    }
}
