//! Loading and rasterising images.

use neontv_config::types::Color;
use resvg::tiny_skia::{self, FilterQuality, Pixmap, PixmapPaint, Transform};
use resvg::usvg;
use std::path::Path;

/// How an image is fitted into a target size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fit {
    /// Whole image visible, centred.
    Contain,
    /// Fills the target, cropped, centred.
    Cover,
    /// Distorted to the exact size.
    Stretch,
}

fn placement(sw: f32, sh: f32, w: f32, h: f32, fit: Fit) -> Transform {
    match fit {
        Fit::Stretch => Transform::from_scale(w / sw, h / sh),
        Fit::Contain | Fit::Cover => {
            let s = if fit == Fit::Contain { (w / sw).min(h / sh) } else { (w / sw).max(h / sh) };
            Transform::from_scale(s, s).post_translate((w - sw * s) / 2.0, (h - sh * s) / 2.0)
        }
    }
}

pub fn parse_svg(data: &[u8]) -> Result<usvg::Tree, String> {
    usvg::Tree::from_data(data, &usvg::Options::default()).map_err(|e| e.to_string())
}

/// Rasterise an SVG tree into a `w×h` pixmap.
pub fn render_svg(tree: &usvg::Tree, w: u32, h: u32, fit: Fit) -> Option<Pixmap> {
    let mut pm = Pixmap::new(w.max(1), h.max(1))?;
    let size = tree.size();
    let t = placement(size.width(), size.height(), w as f32, h as f32, fit);
    resvg::render(tree, t, &mut pm.as_mut());
    Some(pm)
}

/// Scale a pixmap into a `w×h` pixmap.
pub fn scale(src: &Pixmap, w: u32, h: u32, fit: Fit) -> Option<Pixmap> {
    let mut pm = Pixmap::new(w.max(1), h.max(1))?;
    let t = placement(src.width() as f32, src.height() as f32, w as f32, h as f32, fit);
    let paint = PixmapPaint { quality: FilterQuality::Bicubic, ..PixmapPaint::default() };
    pm.draw_pixmap(0, 0, src.as_ref(), &paint, t, None);
    Some(pm)
}

/// Load an SVG or PNG file at `w×h`.
pub fn load(path: &Path, w: u32, h: u32, fit: Fit) -> Result<Pixmap, String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let is_svg = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg") || e.eq_ignore_ascii_case("svgz"));
    let pm = if is_svg {
        let tree = parse_svg(&data).map_err(|e| format!("{}: {e}", path.display()))?;
        render_svg(&tree, w, h, fit)
    } else {
        let src = Pixmap::decode_png(&data).map_err(|e| format!("{}: {e}", path.display()))?;
        if src.width() == w && src.height() == h { Some(src) } else { scale(&src, w, h, fit) }
    };
    pm.ok_or_else(|| format!("{}: cannot allocate {w}x{h}", path.display()))
}

/// Native size of an image file.
pub fn natural_size(path: &Path) -> Option<(u32, u32)> {
    let data = std::fs::read(path).ok()?;
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg")) {
        let t = parse_svg(&data).ok()?;
        Some((t.size().width().ceil() as u32, t.size().height().ceil() as u32))
    } else {
        let p = Pixmap::decode_png(&data).ok()?;
        Some((p.width(), p.height()))
    }
}

/// Recolour every pixel to `color`, keeping coverage (for symbolic icons).
pub fn tint(pm: &mut Pixmap, color: Color) {
    for px in pm.pixels_mut() {
        let a = f32::from(px.alpha()) / 255.0 * (f32::from(color.a) / 255.0);
        let c = |v: u8| (f32::from(v) * a).round() as u8;
        if let Some(p) =
            tiny_skia::PremultipliedColorU8::from_rgba(c(color.r), c(color.g), c(color.b), (a * 255.0).round() as u8)
        {
            *px = p;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 20" width="10" height="20"><rect width="10" height="20" fill="#ff0000"/></svg>"##;

    #[test]
    fn svg_fit_modes() {
        let t = parse_svg(SVG).unwrap();
        let c = render_svg(&t, 40, 40, Fit::Contain).unwrap();
        // 10x20 in 40x40 contained → 20x40 centred: columns 0-9 empty.
        assert_eq!(c.pixel(5, 20).unwrap().alpha(), 0);
        assert_eq!(c.pixel(20, 20).unwrap().red(), 255);
        let cover = render_svg(&t, 40, 40, Fit::Cover).unwrap();
        assert_eq!(cover.pixel(1, 1).unwrap().alpha(), 255);
    }

    #[test]
    fn png_roundtrip_scale_and_tint() {
        let dir = tempfile::tempdir().unwrap();
        let mut src = Pixmap::new(4, 4).unwrap();
        src.fill(tiny_skia::Color::from_rgba8(0, 0, 0, 255));
        let path = dir.path().join("x.png");
        src.save_png(&path).unwrap();
        let mut pm = load(&path, 8, 8, Fit::Stretch).unwrap();
        assert_eq!((pm.width(), pm.height()), (8, 8));
        assert_eq!(natural_size(&path), Some((4, 4)));
        tint(&mut pm, Color::rgb(0, 255, 0));
        let p = pm.pixel(4, 4).unwrap();
        assert_eq!((p.red(), p.green(), p.alpha()), (0, 255, 255));
        assert!(load(&dir.path().join("missing.png"), 8, 8, Fit::Contain).is_err());
    }
}
