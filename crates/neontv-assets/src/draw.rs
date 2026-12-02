//! Shapes for the shell, drawn with tiny-skia.

use neontv_config::types::Color;
use resvg::tiny_skia::{
    self, BlendMode, FillRule, GradientStop, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Point,
    RadialGradient, Rect, SpreadMode, Stroke, Transform,
};

pub fn ts(c: Color) -> tiny_skia::Color {
    tiny_skia::Color::from_rgba8(c.r, c.g, c.b, c.a)
}

pub fn alpha(c: Color, a: f32) -> Color {
    Color::rgba(c.r, c.g, c.b, (f32::from(c.a) * a.clamp(0.0, 1.0)).round() as u8)
}

fn paint(c: Color) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(ts(c));
    p.anti_alias = true;
    p
}

/// Rounded rectangle path.
pub fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    if r <= 0.01 {
        return Some(PathBuilder::from_rect(Rect::from_xywh(x, y, w, h)?));
    }
    let k = 0.552_284_8 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

/// Nine-slice frame source: a rounded border with the corners outside the
/// rounding filled in `mask` (so a frame drawn over a live preview rounds it
/// off) and a transparent middle. Returns `(pixmap, inset)`.
pub fn frame(radius: f32, border_w: f32, border: Color, mask: Color, fill: Option<Color>) -> Option<(Pixmap, f32)> {
    let inset = (radius.max(border_w) + 2.0).ceil();
    let side = (2.0 * inset + 2.0) as u32;
    let mut pm = Pixmap::new(side, side)?;
    let s = side as f32;
    pm.fill(ts(mask));
    let shape = rounded_rect(0.0, 0.0, s, s, radius)?;
    let mut clear = paint(Color::rgba(0, 0, 0, 0));
    clear.blend_mode = BlendMode::Clear;
    pm.fill_path(&shape, &clear, FillRule::Winding, Transform::identity(), None);
    if let Some(f) = fill {
        pm.fill_path(&shape, &paint(f), FillRule::Winding, Transform::identity(), None);
    }
    if border_w > 0.0 && border.a > 0 {
        let half = border_w / 2.0;
        let edge = rounded_rect(half, half, s - border_w, s - border_w, (radius - half).max(0.0))?;
        let stroke = Stroke { width: border_w, line_join: LineJoin::Round, ..Stroke::default() };
        pm.stroke_path(&edge, &paint(border), &stroke, Transform::identity(), None);
    }
    Some((pm, inset))
}

/// Nine-slice glow around a rounded rectangle. The target rectangle starts
/// `pad` pixels inside the texture. Returns `(pixmap, inset, pad)`.
pub fn glow(radius: f32, pad: f32, color: Color, intensity: f32) -> Option<(Pixmap, f32, f32)> {
    let pad = pad.max(1.0).ceil();
    let inset = (pad + radius + 2.0).ceil();
    let side = (2.0 * inset + 2.0) as u32;
    let mut pm = Pixmap::new(side, side)?;
    let s = side as f32;
    let steps = (pad as u32).clamp(4, 24);
    for i in (0..steps).rev() {
        let t = i as f32 / steps as f32;
        let d = t * pad;
        let a = intensity * (1.0 - t).powi(2) * 0.55;
        let r = rounded_rect(pad - d, pad - d, s - 2.0 * (pad - d), s - 2.0 * (pad - d), radius + d)?;
        let stroke = Stroke { width: pad / steps as f32 + 1.0, ..Stroke::default() };
        pm.stroke_path(&r, &paint(alpha(color, a)), &stroke, Transform::identity(), None);
    }
    Some((pm, inset, pad))
}

/// A filled disc with an optional ring.
pub fn disc(d: f32, fill: Color, ring: Color, ring_w: f32) -> Option<Pixmap> {
    let side = d.ceil().max(1.0) as u32 + 2;
    let mut pm = Pixmap::new(side, side)?;
    let c = side as f32 / 2.0;
    let r = d / 2.0;
    let circle = PathBuilder::from_circle(c, c, r - ring_w / 2.0)?;
    pm.fill_path(&circle, &paint(fill), FillRule::Winding, Transform::identity(), None);
    if ring_w > 0.0 {
        pm.stroke_path(
            &circle,
            &paint(ring),
            &Stroke { width: ring_w, ..Stroke::default() },
            Transform::identity(),
            None,
        );
    }
    Some(pm)
}

/// A chevron (`<` or `>`).
pub fn chevron(w: f32, h: f32, color: Color, thickness: f32, left: bool) -> Option<Pixmap> {
    let mut pm = Pixmap::new(w.ceil().max(1.0) as u32, h.ceil().max(1.0) as u32)?;
    let m = thickness;
    let mut pb = PathBuilder::new();
    if left {
        pb.move_to(w - m, m);
        pb.line_to(m, h / 2.0);
        pb.line_to(w - m, h - m);
    } else {
        pb.move_to(m, m);
        pb.line_to(w - m, h / 2.0);
        pb.line_to(m, h - m);
    }
    let path = pb.finish()?;
    let stroke = Stroke { width: thickness, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
    pm.stroke_path(&path, &paint(color), &stroke, Transform::identity(), None);
    Some(pm)
}

/// A soft radial blob (background particles).
pub fn soft_dot(size: f32, color: Color) -> Option<Pixmap> {
    let side = size.ceil().max(2.0) as u32;
    let mut pm = Pixmap::new(side, side)?;
    let c = side as f32 / 2.0;
    let shader = RadialGradient::new(
        Point::from_xy(c, c),
        0.0,
        Point::from_xy(c, c),
        c,
        vec![
            GradientStop::new(0.0, ts(color)),
            GradientStop::new(0.4, ts(alpha(color, 0.35))),
            GradientStop::new(1.0, ts(alpha(color, 0.0))),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    )?;
    let p = Paint { shader, anti_alias: true, ..Paint::default() };
    pm.fill_rect(Rect::from_xywh(0.0, 0.0, side as f32, side as f32)?, &p, Transform::identity(), None);
    Some(pm)
}

/// A rounded panel with optional border.
pub fn panel(w: f32, h: f32, radius: f32, fill: Color, border: Option<(Color, f32)>) -> Option<Pixmap> {
    let mut pm = Pixmap::new(w.ceil().max(1.0) as u32, h.ceil().max(1.0) as u32)?;
    let shape = rounded_rect(0.0, 0.0, w, h, radius)?;
    pm.fill_path(&shape, &paint(fill), FillRule::Winding, Transform::identity(), None);
    if let Some((c, bw)) = border {
        let edge = rounded_rect(bw / 2.0, bw / 2.0, w - bw, h - bw, (radius - bw / 2.0).max(0.0))?;
        pm.stroke_path(&edge, &paint(c), &Stroke { width: bw, ..Stroke::default() }, Transform::identity(), None);
    }
    Some(pm)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GraphStyle {
    Line,
    Area,
    Bars,
}

impl From<neontv_config::schema::GraphStyle> for GraphStyle {
    fn from(s: neontv_config::schema::GraphStyle) -> Self {
        match s {
            neontv_config::schema::GraphStyle::Line => GraphStyle::Line,
            neontv_config::schema::GraphStyle::Area => GraphStyle::Area,
            neontv_config::schema::GraphStyle::Bars => GraphStyle::Bars,
        }
    }
}

/// A history graph of values in 0–1 (oldest first), right-aligned.
pub fn graph(values: &[f32], w: f32, h: f32, color: Color, style: GraphStyle) -> Option<Pixmap> {
    let mut pm = Pixmap::new(w.ceil().max(1.0) as u32, h.ceil().max(1.0) as u32)?;
    if values.is_empty() {
        return Some(pm);
    }
    let n = values.len();
    let step = w / (n.max(2) - 1) as f32;
    let y = |v: f32| h - v.clamp(0.0, 1.0) * (h - 1.0) - 0.5;
    let x0 = w - step * (n - 1) as f32;
    match style {
        GraphStyle::Bars => {
            let bw = (step - 1.0).max(1.0);
            for (i, v) in values.iter().enumerate() {
                let top = y(*v);
                if let Some(r) = Rect::from_xywh(x0 + i as f32 * step - bw / 2.0, top, bw, h - top) {
                    pm.fill_rect(r, &paint(alpha(color, 0.85)), Transform::identity(), None);
                }
            }
        }
        GraphStyle::Line | GraphStyle::Area => {
            let mut pb = PathBuilder::new();
            pb.move_to(x0, y(values[0]));
            for (i, v) in values.iter().enumerate().skip(1) {
                pb.line_to(x0 + i as f32 * step, y(*v));
            }
            let line = pb.clone().finish()?;
            if style == GraphStyle::Area {
                pb.line_to(w, h);
                pb.line_to(x0, h);
                pb.close();
                let area = pb.finish()?;
                pm.fill_path(&area, &paint(alpha(color, 0.3)), FillRule::Winding, Transform::identity(), None);
            }
            let stroke = Stroke { width: 1.5, line_join: LineJoin::Round, ..Stroke::default() };
            pm.stroke_path(&line, &paint(color), &stroke, Transform::identity(), None);
        }
    }
    Some(pm)
}

/// A horizontal progress bar.
pub fn bar(w: f32, h: f32, frac: f32, fill: Color, track: Color) -> Option<Pixmap> {
    let mut pm = panel(w, h, h / 2.0, track, None)?;
    let fw = (w * frac.clamp(0.0, 1.0)).max(if frac > 0.0 { h } else { 0.0 });
    if fw > 0.0 {
        let p = rounded_rect(0.0, 0.0, fw, h, h / 2.0)?;
        pm.fill_path(&p, &paint(fill), FillRule::Winding, Transform::identity(), None);
    }
    Some(pm)
}

/// Spectrum bars: one rounded vertical bar per value (0–1), bottom
/// aligned, coloured from `low` (quiet) to `high` (loud).
pub fn spectrum(values: &[f32], w: f32, h: f32, low: Color, high: Color) -> Option<Pixmap> {
    let mut pm = Pixmap::new(w.ceil().max(1.0) as u32, h.ceil().max(1.0) as u32)?;
    let n = values.len();
    if n == 0 {
        return Some(pm);
    }
    let slot = w / n as f32;
    let bw = (slot * 0.7).max(1.0);
    for (i, v) in values.iter().enumerate() {
        let v = v.clamp(0.0, 1.0);
        let bh = (v * h).max((h * 0.03).clamp(2.0, bw));
        let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * v).round() as u8;
        let c = Color::rgba(mix(low.r, high.r), mix(low.g, high.g), mix(low.b, high.b), mix(low.a, high.a));
        let x = i as f32 * slot + (slot - bw) / 2.0;
        if let Some(r) = rounded_rect(x, h - bh, bw, bh, (bw / 2.0).min(bh / 2.0)) {
            pm.fill_path(&r, &paint(c), FillRule::Winding, Transform::identity(), None);
        }
    }
    Some(pm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_has_masked_corners_and_clear_middle() {
        let (pm, inset) = frame(12.0, 2.0, Color::rgb(255, 0, 0), Color::rgb(0, 0, 255), None).unwrap();
        let side = pm.width();
        assert_eq!(side as f32, 2.0 * inset + 2.0);
        let corner = pm.pixel(0, 0).unwrap();
        assert_eq!((corner.blue(), corner.alpha()), (255, 255), "outside the rounding is masked");
        let middle = pm.pixel(side / 2, side / 2).unwrap();
        assert_eq!(middle.alpha(), 0, "middle is transparent");
        let edge = pm.pixel(side / 2, 0).unwrap();
        assert!(edge.red() > 100, "border drawn");
    }

    #[test]
    fn shapes() {
        let (g, inset, pad) = glow(10.0, 12.0, Color::rgb(255, 0, 255), 0.8).unwrap();
        assert!(inset > pad && g.pixel(pad as u32 - 1, g.height() / 2).unwrap().alpha() > 0);
        let d = disc(40.0, Color::rgb(10, 10, 10), Color::rgb(255, 255, 255), 2.0).unwrap();
        assert_eq!(d.pixel(0, 0).unwrap().alpha(), 0);
        assert_eq!(d.pixel(21, 21).unwrap().alpha(), 255);
        assert!(chevron(20.0, 40.0, Color::rgb(255, 255, 255), 4.0, true).is_some());
        assert!(soft_dot(64.0, Color::rgb(0, 255, 255)).unwrap().pixel(32, 32).unwrap().alpha() > 200);
        let gr = graph(&[0.0, 0.5, 1.0, 0.25], 100.0, 30.0, Color::rgb(0, 255, 0), GraphStyle::Area).unwrap();
        assert!(gr.pixels().iter().any(|p| p.alpha() > 0));
        assert!(graph(&[], 10.0, 10.0, Color::rgb(0, 0, 0), GraphStyle::Bars).is_some());
        let b = bar(100.0, 8.0, 0.5, Color::rgb(0, 255, 0), Color::rgb(40, 40, 40)).unwrap();
        assert_eq!(b.pixel(25, 4).unwrap().green(), 255);
        assert_eq!(b.pixel(80, 4).unwrap().green(), 40);
    }
}
