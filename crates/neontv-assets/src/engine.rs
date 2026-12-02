//! The facade used by the compositor and the channel apps.

use crate::draw::{self, GraphStyle};
use crate::icons::IconResolver;
use crate::pack::{self, Kind};
use crate::raster::{self, Fit};
use crate::text::TextRenderer;
use crate::theme::{Palette, Particles, Theme};
use neontv_config::Config;
use neontv_config::schema::{BackgroundKind, Fit as CfgFit};
use neontv_config::types::{Color, FontSpec};
use resvg::tiny_skia::Pixmap;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;

/// A rasterised image. `key` identifies its content (stable while the
/// theme, icon pack and palette stay the same), so renderers can cache
/// their textures by it.
#[derive(Clone, Debug)]
pub struct Raster {
    pub key: u64,
    pub pixmap: Arc<Pixmap>,
}

impl Raster {
    pub fn width(&self) -> u32 {
        self.pixmap.width()
    }

    pub fn height(&self) -> u32 {
        self.pixmap.height()
    }
}

/// A nine-slice image: corners keep their size, edges and centre stretch.
#[derive(Clone, Debug)]
pub struct NineSlice {
    pub raster: Raster,
    /// Corner sizes (top, right, bottom, left) in raster pixels.
    pub insets: [f32; 4],
    /// How far the image extends outside the rectangle it decorates.
    pub outset: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameState {
    Normal,
    Hover,
    Empty,
}

/// Font families for roles a theme does not set.
fn default_family(role: &str) -> &'static str {
    match role {
        "mono" => "DejaVu Sans Mono, monospace",
        "title" => "Inter Display, Inter, DejaVu Sans, sans-serif",
        _ => "Inter, DejaVu Sans, sans-serif",
    }
}

/// Background particles resolved for drawing.
#[derive(Clone, Debug, PartialEq)]
pub struct ParticleSpec {
    pub count: u32,
    pub color: Color,
    pub size: f64,
    pub speed: f64,
}

#[derive(Clone, Debug, PartialEq)]
struct Look {
    theme_pack: String,
    icons: neontv_config::schema::Icons,
    overrides: std::collections::BTreeMap<String, Color>,
    frame: neontv_config::schema::Frame,
    background: neontv_config::schema::Background,
    fonts: neontv_config::schema::Fonts,
    cursor_theme: String,
}

impl Look {
    fn from(cfg: &Config) -> Self {
        Self {
            theme_pack: cfg.theme.pack.clone(),
            icons: cfg.icons.clone(),
            overrides: cfg.theme.overrides.clone(),
            frame: cfg.theme.frame.clone(),
            background: cfg.theme.background.clone(),
            fonts: cfg.fonts.clone(),
            cursor_theme: cfg.cursor.theme.clone(),
        }
    }
}

pub struct AssetEngine {
    theme: Theme,
    palette: Palette,
    icons: IconResolver,
    text: TextRenderer,
    look: Look,
    theme_fonts: HashMap<String, String>,
    cache: HashMap<u64, (Raster, u64)>,
    bytes: usize,
    budget: usize,
    tick: u64,
    generation: u64,
}

impl std::fmt::Debug for AssetEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssetEngine")
            .field("theme", &self.theme.id)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

fn load_theme(name: &str) -> Theme {
    let dirs = pack::theme_dirs();
    for candidate in [name, crate::DEFAULT_PACK] {
        if let Some(dir) = pack::find(Kind::Theme, candidate, &dirs) {
            match Theme::load(&dir) {
                Ok(t) => {
                    for w in &t.warnings {
                        tracing::warn!("theme {}: {w}", t.id);
                    }
                    return t;
                }
                Err(e) => tracing::warn!("theme {candidate}: {e}"),
            }
        } else if candidate == name {
            tracing::warn!("theme pack {name:?} not found; using {}", crate::DEFAULT_PACK);
        }
    }
    // Nothing usable at all (no cache dir): an empty theme with default colours.
    Theme {
        id: crate::DEFAULT_PACK.into(),
        dir: PathBuf::new(),
        manifest: Default::default(),
        warnings: vec!["no theme available".into()],
    }
}

fn hash_of(parts: impl Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut h);
    h.finish()
}

impl AssetEngine {
    pub fn new(cfg: &Config) -> Self {
        let look = Look::from(cfg);
        let theme = load_theme(&look.theme_pack);
        let palette = Palette::resolve(&theme.manifest, &look.overrides);
        let mut e = Self {
            icons: IconResolver::new(&look.icons),
            theme,
            palette,
            text: TextRenderer::new(),
            look,
            theme_fonts: HashMap::new(),
            cache: HashMap::new(),
            bytes: 0,
            budget: cfg.icons.cache_budget_mb as usize * 1024 * 1024,
            tick: 0,
            generation: 1,
        };
        e.load_theme_fonts();
        e
    }

    fn load_theme_fonts(&mut self) {
        self.theme_fonts.clear();
        let f = self.theme.manifest.fonts.clone();
        for (role, spec) in [("ui", f.ui), ("title", f.title), ("label", f.label), ("mono", f.mono)] {
            let is_file = [".ttf", ".otf", ".ttc"].iter().any(|x| spec.to_lowercase().ends_with(x));
            let family = match (is_file, self.theme.file(&spec)) {
                (true, Some(path)) => self.text.load_file(&path).unwrap_or_default(),
                _ => spec,
            };
            if !family.is_empty() {
                self.theme_fonts.insert(role.into(), family);
            }
        }
    }

    /// Apply new configuration. Returns true when anything visual changed
    /// (cached rasters are then dropped and `generation` increases).
    pub fn reconfigure(&mut self, cfg: &Config) -> bool {
        self.budget = cfg.icons.cache_budget_mb as usize * 1024 * 1024;
        let look = Look::from(cfg);
        if look == self.look {
            return false;
        }
        if look.theme_pack != self.look.theme_pack {
            self.theme = load_theme(&look.theme_pack);
            self.load_theme_fonts();
        }
        if look.icons != self.look.icons {
            self.icons = IconResolver::new(&look.icons);
        }
        self.palette = Palette::resolve(&self.theme.manifest, &look.overrides);
        self.look = look;
        self.flush();
        true
    }

    /// Drop every cached raster (e.g. after an icon pack's files changed).
    pub fn flush(&mut self) {
        self.cache.clear();
        self.bytes = 0;
        self.generation += 1;
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    /// Straight-alpha RGBA floats of a palette token.
    pub fn rgba(&self, token: &str) -> [f32; 4] {
        self.palette.color(token).to_f32()
    }

    fn cached(&mut self, key: u64, make: impl FnOnce(&mut Self) -> Option<Pixmap>) -> Option<Raster> {
        self.tick += 1;
        let tick = self.tick;
        if let Some((r, used)) = self.cache.get_mut(&key) {
            *used = tick;
            return Some(r.clone());
        }
        let pm = make(self)?;
        let size = pm.data().len();
        let r = Raster { key, pixmap: Arc::new(pm) };
        self.cache.insert(key, (r.clone(), tick));
        self.bytes += size;
        while self.bytes > self.budget && self.cache.len() > 1 {
            let oldest = self.cache.iter().filter(|(k, _)| **k != key).min_by_key(|(_, (_, u))| *u).map(|(k, _)| *k);
            match oldest.and_then(|k| self.cache.remove(&k)) {
                Some((old, _)) => self.bytes = self.bytes.saturating_sub(old.pixmap.data().len()),
                None => break,
            }
        }
        Some(r)
    }

    /// An icon at `px` pixels (square). Symbolic icons are tinted with
    /// `tint` (or the theme's text colour when `icons.recolor_symbolic`).
    pub fn icon(&mut self, name: &str, px: u32, tint: Option<Color>) -> Option<Raster> {
        let file = self.icons.lookup(name, px)?;
        let tint =
            tint.or_else(|| (file.symbolic && self.look.icons.recolor_symbolic).then(|| self.palette.get("text")));
        let key = hash_of(("icon", self.generation, name, px, tint.map(|c| c.to_hex())));
        self.cached(key, |_| {
            let mut pm =
                raster::load(&file.path, px, px, Fit::Contain).map_err(|e| tracing::warn!("icon {name}: {e}")).ok()?;
            if let Some(c) = tint {
                raster::tint(&mut pm, c);
            }
            Some(pm)
        })
    }

    /// An SVG document (given as text) rasterised to `w`×`h`.
    pub fn svg_data(&mut self, data: &str, w: u32, h: u32) -> Option<Raster> {
        let key = hash_of(("svg-data", data, w, h));
        self.cached(key, |_| {
            let tree = raster::parse_svg(data.as_bytes()).map_err(|e| tracing::warn!("svg: {e}")).ok()?;
            raster::render_svg(&tree, w, h, Fit::Contain)
        })
    }

    fn family_for(&self, spec: &FontSpec, role: &str) -> String {
        if spec.family == "theme" {
            self.theme_fonts.get(role).cloned().unwrap_or_else(|| default_family(role).into())
        } else {
            spec.family.clone()
        }
    }

    /// One line of text in a font role (`ui`, `title`, `label`, `mono`),
    /// sized for an output `scale`.
    pub fn text(
        &mut self,
        text: &str,
        spec: &FontSpec,
        role: &str,
        scale: f64,
        color: Color,
        max_width: Option<f64>,
    ) -> Option<Raster> {
        let family = self.family_for(spec, role);
        // Points to pixels at 96 dpi, then output scale.
        let px = (spec.size * 96.0 / 72.0 * scale) as f32;
        let max_w = max_width.map(|w| (w * scale) as f32);
        let italic = spec.style != neontv_config::types::FontStyle::Normal;
        let key = hash_of((
            "text",
            self.generation,
            text,
            &family,
            px.to_bits(),
            spec.weight,
            italic,
            color.to_hex(),
            max_w.map(f32::to_bits),
        ));
        self.cached(key, |e| e.text.render(text, &family, px, spec.weight, italic, color, max_w))
    }

    /// A paragraph wrapped to `width` (logical pixels).
    pub fn paragraph(
        &mut self,
        text: &str,
        spec: &FontSpec,
        role: &str,
        scale: f64,
        color: Color,
        width: f64,
    ) -> Option<Raster> {
        let family = self.family_for(spec, role);
        let px = (spec.size * 96.0 / 72.0 * scale) as f32;
        let w = (width * scale) as f32;
        let italic = spec.style != neontv_config::types::FontStyle::Normal;
        let key = hash_of((
            "paragraph",
            self.generation,
            text,
            &family,
            px.to_bits(),
            spec.weight,
            italic,
            color.to_hex(),
            w.to_bits(),
        ));
        self.cached(key, |e| e.text.render_wrapped(text, &family, px, spec.weight, italic, color, w))
    }

    /// The tile frame for a state, at an output scale.
    pub fn frame(&mut self, state: FrameState, scale: f64) -> Option<NineSlice> {
        let f = self.look.frame.clone();
        let key = hash_of(("frame", self.generation, state, scale.to_bits()));
        // Theme-provided frame images take precedence.
        let theme_image = match state {
            FrameState::Hover if !self.theme.manifest.frame.hover_image.is_empty() => {
                self.theme.file(&self.theme.manifest.frame.hover_image)
            }
            _ => self.theme.file(&self.theme.manifest.frame.image),
        };
        if let (Some(path), true) = (theme_image, f.style == "theme") {
            let slice = self.theme.manifest.frame.slice.clone();
            let (w, h) = raster::natural_size(&path)?;
            let s = scale as f32;
            let raster = self.cached(key, |_| {
                raster::load(&path, (w as f32 * s) as u32, (h as f32 * s) as u32, Fit::Stretch).ok()
            })?;
            let ins = |i: usize| slice.get(i).copied().unwrap_or(16.0) as f32 * s;
            return Some(NineSlice { raster, insets: [ins(0), ins(1), ins(2), ins(3)], outset: 0.0 });
        }
        if f.style == "none" {
            return None;
        }
        // Corners outside the rounded frame stay transparent so the frame sits
        // cleanly on any background; previews are inset to stay inside it.
        let mask = Color::rgba(0, 0, 0, 0);
        let (border, width) = match state {
            FrameState::Normal => (self.palette.get("tile_frame"), f.width),
            FrameState::Hover => (self.palette.get("accent"), f.width * 1.5),
            FrameState::Empty => (draw::alpha(self.palette.get("tile_frame"), 0.6), f.width),
        };
        let radius = (f.radius * scale) as f32;
        let width = (width * scale) as f32;
        let mut inset = 0.0;
        let raster = self.cached(key, |_| {
            let (pm, i) = draw::frame(radius, width, border, mask, None)?;
            inset = i;
            Some(pm)
        })?;
        let inset = if inset > 0.0 { inset } else { (raster.width() as f32 - 2.0) / 2.0 };
        Some(NineSlice { raster, insets: [inset; 4], outset: 0.0 })
    }

    /// Hover glow around tiles.
    pub fn glow(&mut self, scale: f64) -> Option<NineSlice> {
        let f = self.look.frame.clone();
        if f.glow_radius <= 0.0 || f.glow_intensity <= 0.0 {
            return None;
        }
        let color = self.palette.color(&self.theme.manifest.frame.glow);
        let pad = (f.glow_radius * scale) as f32;
        let radius = (f.radius * scale) as f32;
        let key = hash_of(("glow", self.generation, scale.to_bits()));
        let raster =
            self.cached(key, |_| draw::glow(radius, pad, color, f.glow_intensity as f32).map(|(pm, _, _)| pm))?;
        let inset = (raster.width() as f32 - 2.0) / 2.0;
        Some(NineSlice { raster, insets: [inset; 4], outset: pad.max(1.0).ceil() })
    }

    /// A round button face.
    pub fn disc(&mut self, px: u32, fill: Color, ring: Color, ring_w: f32) -> Option<Raster> {
        let key = hash_of(("disc", self.generation, px, fill.to_hex(), ring.to_hex(), ring_w.to_bits()));
        self.cached(key, |_| draw::disc(px as f32, fill, ring, ring_w))
    }

    pub fn chevron(&mut self, w: u32, h: u32, color: Color, left: bool) -> Option<Raster> {
        let key = hash_of(("chevron", self.generation, w, h, color.to_hex(), left));
        self.cached(key, |_| draw::chevron(w as f32, h as f32, color, (w as f32 / 6.0).max(2.0), left))
    }

    pub fn panel(&mut self, w: u32, h: u32, radius: f32, fill: Color, border: Option<(Color, f32)>) -> Option<Raster> {
        let key = hash_of((
            "panel",
            self.generation,
            w,
            h,
            radius.to_bits(),
            fill.to_hex(),
            border.map(|(c, b)| (c.to_hex(), b.to_bits())),
        ));
        self.cached(key, |_| draw::panel(w as f32, h as f32, radius, fill, border))
    }

    pub fn soft_dot(&mut self, px: u32, color: Color) -> Option<Raster> {
        let key = hash_of(("dot", self.generation, px, color.to_hex()));
        self.cached(key, |_| draw::soft_dot(px as f32, color))
    }

    pub fn graph(&mut self, values: &[f32], w: u32, h: u32, color: Color, style: GraphStyle) -> Option<Raster> {
        let quantised: Vec<u16> = values.iter().map(|v| (v.clamp(0.0, 1.0) * 1000.0) as u16).collect();
        let key = hash_of(("graph", self.generation, &quantised, w, h, color.to_hex(), style));
        self.cached(key, |_| draw::graph(values, w as f32, h as f32, color, style))
    }

    pub fn bar(&mut self, w: u32, h: u32, frac: f32, fill: Color, track: Color) -> Option<Raster> {
        let key = hash_of(("bar", self.generation, w, h, (frac * 1000.0) as u32, fill.to_hex(), track.to_hex()));
        self.cached(key, |_| draw::bar(w as f32, h as f32, frac, fill, track))
    }

    /// Spectrum bars (see [`draw::spectrum`]); values are quantised so
    /// repeated frames share rasters.
    pub fn spectrum(&mut self, values: &[f32], w: u32, h: u32, low: Color, high: Color) -> Option<Raster> {
        let q: Vec<u8> = values.iter().map(|v| (v.clamp(0.0, 1.0) * 63.0).round() as u8).collect();
        let key = hash_of(("spectrum", self.generation, &q, w, h, low.to_hex(), high.to_hex()));
        let values: Vec<f32> = q.iter().map(|v| f32::from(*v) / 63.0).collect();
        self.cached(key, |_| draw::spectrum(&values, w as f32, h as f32, low, high))
    }

    /// The theme's image for a shell button (`[buttons]`: `options`,
    /// `storage`, `page_prev`, `page_next`, `back`), fitted into `w`×`h`.
    pub fn button(&mut self, name: &str, w: u32, h: u32) -> Option<Raster> {
        let rel = self.theme.manifest.buttons.get(name)?.clone();
        let path = self.theme.file(&rel)?;
        let key = hash_of(("button", self.generation, name, w, h));
        self.cached(key, |_| {
            raster::load(&path, w, h, Fit::Contain).map_err(|e| tracing::warn!("button {name}: {e}")).ok()
        })
    }

    /// An image file (SVG or raster) at `w`×`h`. Relative paths resolve in
    /// the active theme pack; `~` and `$VARS` are expanded.
    pub fn image(&mut self, path: &str, w: u32, h: u32, fit: Fit) -> Option<Raster> {
        if path.is_empty() || w == 0 || h == 0 {
            return None;
        }
        let expanded = neontv_config::xdg::expand(path);
        let file = if expanded.is_absolute() { Some(expanded) } else { self.theme.file(path) }?;
        let key = hash_of(("image", self.generation, &file, w, h, fit));
        self.cached(key, |_| raster::load(&file, w, h, fit).map_err(|e| tracing::warn!("image: {e}")).ok())
    }

    /// The background image at output size, if the background is an image.
    pub fn background(&mut self, w: u32, h: u32) -> Option<Raster> {
        let bg = self.look.background.clone();
        let (path, fit) = match bg.kind {
            // A shader pack's image is what shows where shaders can't run.
            BackgroundKind::Theme if ["image", "shader"].contains(&self.theme.manifest.background.kind.as_str()) => {
                (self.theme.file(&self.theme.manifest.background.image)?, Fit::Cover)
            }
            BackgroundKind::Image | BackgroundKind::Shader if !bg.image.trim().is_empty() => {
                let fit = match bg.fit {
                    CfgFit::Contain | CfgFit::Center => Fit::Contain,
                    CfgFit::Stretch => Fit::Stretch,
                    CfgFit::Cover | CfgFit::Tile => Fit::Cover,
                };
                (neontv_config::xdg::expand(&bg.image), fit)
            }
            _ => return None,
        };
        let key = hash_of(("background", self.generation, w, h, &path, fit));
        self.cached(key, |_| raster::load(&path, w, h, fit).map_err(|e| tracing::warn!("background: {e}")).ok())
    }

    /// The GLSL fragment shader the background asks for: the configured
    /// `theme.background.shader`, or the theme pack's.
    pub fn shader_path(&self) -> Option<PathBuf> {
        let bg = &self.look.background;
        match bg.kind {
            // Relative paths are looked up in the active theme pack first.
            BackgroundKind::Shader if !bg.shader.trim().is_empty() => {
                let p = neontv_config::xdg::expand(&bg.shader);
                if p.is_relative() { self.theme.file(bg.shader.trim()).or(Some(p)) } else { Some(p) }
            }
            BackgroundKind::Theme if self.theme.manifest.background.kind == "shader" => {
                self.theme.file(&self.theme.manifest.background.shader)
            }
            _ => None,
        }
    }

    /// `theme.background.animate` and `.speed`.
    pub fn background_motion(&self) -> (bool, f64) {
        (self.look.background.animate, self.look.background.speed)
    }

    /// Frame `index` of a sprite-sheet background at output size.
    pub fn sprite(&mut self, w: u32, h: u32, time_s: f64) -> Option<Raster> {
        if self.look.background.kind != BackgroundKind::Theme {
            return None;
        }
        let spec = self
            .theme
            .manifest
            .background
            .sprite
            .clone()
            .filter(|_| self.theme.manifest.background.kind == "sprite")?;
        let path = self.theme.file(&spec.sheet)?;
        let frames = spec.frames.max(1);
        let index = ((time_s * spec.fps * self.look.background.speed).floor() as u64 % u64::from(frames)) as u32;
        let key = hash_of(("sprite", self.generation, w, h, index));
        self.cached(key, |_| {
            let (sw, sh) = raster::natural_size(&path)?;
            let sheet = raster::load(&path, sw, sh, Fit::Stretch).ok()?;
            let fw = sw / frames;
            let frame = sheet.clone_rect(resvg::tiny_skia::IntRect::from_xywh((index * fw) as i32, 0, fw, sh)?)?;
            raster::scale(&frame, w, h, Fit::Cover)
        })
    }

    /// Particle settings for the background animation, if any.
    pub fn particles(&self) -> Option<ParticleSpec> {
        if self.look.background.kind != BackgroundKind::Theme || !self.look.background.animate {
            return None;
        }
        let p: &Particles = self.theme.manifest.background.particles.as_ref()?;
        (p.count > 0).then(|| ParticleSpec {
            count: p.count.min(64),
            color: self.palette.color(&p.color),
            size: p.size,
            speed: p.speed * self.look.background.speed,
        })
    }

    /// The theme's pointer at `px` pixels and its hotspot.
    pub fn cursor(&mut self, px: u32) -> Option<(Raster, (f64, f64))> {
        if self.look.cursor_theme != "neon" {
            return None;
        }
        let c = self.theme.manifest.cursor.clone();
        let path = self.theme.file(&c.pointer)?;
        let (nw, _) = raster::natural_size(&path)?;
        let s = f64::from(px) / f64::from(nw.max(1));
        let key = hash_of(("cursor", self.generation, px));
        let r = self.cached(key, |_| raster::load(&path, px, px, Fit::Contain).ok())?;
        let hs = (c.hotspot.first().copied().unwrap_or(0.0) * s, c.hotspot.get(1).copied().unwrap_or(0.0) * s);
        Some((r, hs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_end_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        // Keep the test hermetic: built-ins unpack under a temporary cache.
        let mut cfg = Config::default();
        cfg.icons.search_paths = vec![tmp.path().display().to_string()];
        let mut e = AssetEngine::new(&cfg);
        assert_eq!(e.theme().id, "neon-default");
        let icon = e.icon("neontv-store", 64, None).unwrap();
        assert_eq!((icon.width(), icon.height()), (64, 64));
        let again = e.icon("neontv-store", 64, None).unwrap();
        assert!(Arc::ptr_eq(&icon.pixmap, &again.pixmap), "cached");
        let label =
            e.text("Homebrew Store", &cfg.fonts.label, "label", 1.0, Color::rgb(255, 255, 255), Some(200.0)).unwrap();
        assert!(label.width() > 10);
        let f = e.frame(FrameState::Normal, 1.0).unwrap();
        assert!(f.insets[0] >= 14.0);
        assert!(e.glow(1.0).unwrap().outset > 0.0);
        let bg = e.background(320, 180).unwrap();
        assert_eq!((bg.width(), bg.height()), (320, 180));
        assert!(e.particles().is_some());
        assert!(e.cursor(32).is_some());

        // Palette overrides invalidate the cache and change rasters.
        let g = e.generation();
        assert!(!e.reconfigure(&cfg), "no change");
        cfg.theme.overrides.insert("accent".into(), Color::rgb(0, 255, 0));
        assert!(e.reconfigure(&cfg));
        assert!(e.generation() > g);
        assert_eq!(e.palette().get("accent"), Color::rgb(0, 255, 0));
        let icon2 = e.icon("neontv-store", 64, None).unwrap();
        assert_ne!(icon.key, icon2.key);

        // Unknown theme falls back to the default.
        cfg.theme.pack = "does-not-exist".into();
        e.reconfigure(&cfg);
        assert_eq!(e.theme().id, "neon-default");
    }

    #[test]
    fn cache_respects_budget() {
        let mut cfg = Config::default();
        cfg.icons.cache_budget_mb = 1;
        let mut e = AssetEngine::new(&cfg);
        for i in 0..40 {
            e.panel(200, 200 + i, 4.0, Color::rgb(1, 2, 3), None);
        }
        assert!(e.bytes <= 1024 * 1024 + 200 * 240 * 4);
    }
}
