//! Text rendering with cosmic-text (shaping, font fallback, ellipsis).

use cosmic_text::{
    Attrs, Buffer, Ellipsize, EllipsizeHeightLimit, Family, FontSystem, Metrics, Shaping, Style, SwashCache, Weight,
    Wrap,
};
use neontv_config::types::Color;
use resvg::tiny_skia::{Pixmap, PremultipliedColorU8};
use std::collections::HashMap;
use std::path::Path;

pub struct TextRenderer {
    fonts: FontSystem,
    swash: SwashCache,
    families: HashMap<String, Option<String>>,
}

impl std::fmt::Debug for TextRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextRenderer").field("faces", &self.fonts.db().len()).finish_non_exhaustive()
    }
}

impl Default for TextRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl TextRenderer {
    /// Loads the system fonts (once; this takes a moment).
    pub fn new() -> Self {
        Self { fonts: FontSystem::new(), swash: SwashCache::new(), families: HashMap::new() }
    }

    /// Make a font file available (theme fonts). Returns its family name.
    pub fn load_file(&mut self, path: &Path) -> Option<String> {
        let before: std::collections::HashSet<_> = self.fonts.db().faces().map(|f| f.id).collect();
        self.fonts.db_mut().load_font_file(path).ok()?;
        self.families.clear();
        self.fonts
            .db()
            .faces()
            .find(|f| !before.contains(&f.id))
            .and_then(|f| f.families.first().map(|(n, _)| n.clone()))
    }

    /// First installed family from a comma-separated list (`None` = generic sans).
    fn resolve(&mut self, list: &str) -> Option<String> {
        if let Some(hit) = self.families.get(list) {
            return hit.clone();
        }
        let mut found = None;
        for name in list.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            let lower = name.to_lowercase();
            if matches!(lower.as_str(), "sans-serif" | "sans" | "serif" | "monospace" | "mono") {
                found = Some(lower);
                break;
            }
            if self.fonts.db().faces().any(|f| f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(name))) {
                found = Some(name.to_owned());
                break;
            }
        }
        self.families.insert(list.to_owned(), found.clone());
        found
    }

    /// Render one line of text. `max_width` ellipsises long text. Returns
    /// `None` for empty text.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        text: &str,
        families: &str,
        px: f32,
        weight: u16,
        italic: bool,
        color: Color,
        max_width: Option<f32>,
    ) -> Option<Pixmap> {
        self.render_with(text, families, px, weight, italic, color, max_width, false)
    }

    /// Text wrapped at word boundaries to `width` (as many lines as it takes).
    #[allow(clippy::too_many_arguments)]
    pub fn render_wrapped(
        &mut self,
        text: &str,
        families: &str,
        px: f32,
        weight: u16,
        italic: bool,
        color: Color,
        width: f32,
    ) -> Option<Pixmap> {
        self.render_with(text, families, px, weight, italic, color, Some(width), true)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_with(
        &mut self,
        text: &str,
        families: &str,
        px: f32,
        weight: u16,
        italic: bool,
        color: Color,
        max_width: Option<f32>,
        wrap: bool,
    ) -> Option<Pixmap> {
        if text.trim().is_empty() || px <= 0.0 {
            return None;
        }
        let family = self.resolve(families);
        let fam = match family.as_deref() {
            Some("serif") => Family::Serif,
            Some("monospace" | "mono") => Family::Monospace,
            Some("sans-serif" | "sans") | None => Family::SansSerif,
            Some(name) => Family::Name(name),
        };
        let attrs =
            Attrs::new().family(fam).weight(Weight(weight)).style(if italic { Style::Italic } else { Style::Normal });
        let line_h = (px * 1.25).ceil();
        let mut buf = Buffer::new(&mut self.fonts, Metrics::new(px, line_h));
        buf.set_wrap(if wrap { Wrap::WordOrGlyph } else { Wrap::None });
        if let Some(w) = max_width {
            buf.set_size(Some(w.max(1.0)), None);
            if !wrap {
                buf.set_ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(1)));
            }
        }
        buf.set_text(text, &attrs, Shaping::Advanced, None);
        buf.shape_until_scroll(&mut self.fonts, false);
        let mut width = 0f32;
        let mut height = 0f32;
        for run in buf.layout_runs() {
            width = width.max(run.line_w);
            height = height.max(run.line_top + run.line_height);
        }
        if let Some(w) = max_width {
            width = width.min(w);
        }
        let (w, h) = ((width.ceil() as u32 + 2).max(1), (height.ceil() as u32).max(1));
        let mut pm = Pixmap::new(w, h)?;
        let c = cosmic_text::Color::rgba(color.r, color.g, color.b, color.a);
        let (pw, ph) = (w as i32, h as i32);
        let data = pm.pixels_mut();
        buf.draw(&mut self.fonts, &mut self.swash, c, |x, y, gw, gh, col| {
            let a = u32::from(col.a());
            if a == 0 {
                return;
            }
            for yy in y..y + gh as i32 {
                for xx in x..x + gw as i32 {
                    if xx < 0 || yy < 0 || xx >= pw || yy >= ph {
                        continue;
                    }
                    let idx = (yy * pw + xx) as usize;
                    let dst = data[idx];
                    let inv = 255 - a;
                    let blend = |s: u8, d: u8| ((u32::from(s) * a + u32::from(d) * inv) / 255) as u8;
                    let out_a = (a + u32::from(dst.alpha()) * inv / 255) as u8;
                    let r = blend(col.r(), dst.red()).min(out_a);
                    let g = blend(col.g(), dst.green()).min(out_a);
                    let b = blend(col.b(), dst.blue()).min(out_a);
                    if let Some(p) = PremultipliedColorU8::from_rgba(r, g, b, out_a) {
                        data[idx] = p;
                    }
                }
            }
        });
        Some(pm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_and_ellipsises() {
        let mut t = TextRenderer::new();
        let short = t
            .render("Store", "Inter, DejaVu Sans, sans-serif", 20.0, 600, false, Color::rgb(255, 255, 255), None)
            .unwrap();
        assert!(short.width() > 20 && short.height() >= 20);
        assert!(short.pixels().iter().any(|p| p.alpha() > 200), "glyphs were drawn");
        let long = "A very long channel title that will not fit in a tile";
        let clipped = t.render(long, "sans-serif", 20.0, 400, false, Color::rgb(255, 255, 255), Some(120.0)).unwrap();
        assert!(clipped.width() <= 122, "width {}", clipped.width());
        assert!(t.render("   ", "sans-serif", 20.0, 400, false, Color::rgb(0, 0, 0), None).is_none());
        assert!(t.resolve("NoSuchFamily, monospace").as_deref() == Some("monospace"));
    }
}
