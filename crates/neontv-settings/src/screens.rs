//! The Display item's screen arrangement: `display.list` from the
//! compositor drawn as boxes on a canvas, dragged into place (with edges
//! snapping together), and each screen's resolution, rotation, scale,
//! role and channel.

use serde_json::Value;

/// The canvas the screens are drawn on, in logical UI pixels.
pub const CANVAS_W: f64 = 640.0;
pub const CANVAS_H: f64 = 220.0;
/// Screens snap together when their edges come this close (screen pixels).
pub const SNAP: f64 = 48.0;

/// A screen from `display.list`.
#[derive(Clone, Debug, PartialEq)]
pub struct ScreenInfo {
    pub name: String,
    pub active: bool,
    pub enabled: bool,
    pub primary: bool,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub scale: f64,
    pub transform: String,
    /// `(label, config value, current)`.
    pub modes: Vec<(String, String, bool)>,
    pub channel: String,
    pub info: String,
}

fn refresh_text(r: f64) -> String {
    if (r - r.round()).abs() < 0.01 { format!("{}", r.round() as i64) } else { format!("{r:.2}") }
}

/// Parse `display.list`.
pub fn parse(list: &Value) -> Vec<ScreenInfo> {
    list["outputs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|o| {
            let f = |k: &str| o[k].as_f64().unwrap_or(0.0);
            let cur = &o["mode"];
            let (cw, ch, cr) = (cur["width"].as_i64(), cur["height"].as_i64(), cur["refresh"].as_f64());
            let mut modes = vec![("Preferred".to_owned(), "preferred".to_owned(), false)];
            for m in o["modes"].as_array().into_iter().flatten() {
                let (w, h, r) = (
                    m["width"].as_i64().unwrap_or(0),
                    m["height"].as_i64().unwrap_or(0),
                    m["refresh"].as_f64().unwrap_or(0.0),
                );
                let label = format!("{w}×{h} @ {}", refresh_text(r));
                let value = format!("{w}x{h}@{}", refresh_text(r));
                let current = Some(w) == cw && Some(h) == ch && cr.is_some_and(|c| (c - r).abs() < 0.01);
                if !modes.iter().any(|(l, _, _)| *l == label) {
                    modes.push((label, value, current));
                }
            }
            let name = o["name"].as_str().unwrap_or_default().to_owned();
            let info = match (cw, ch, cr) {
                (Some(w), Some(h), Some(r)) => {
                    format!("{w}×{h} @ {} Hz · scale {}", refresh_text(r), o["scale"].as_f64().unwrap_or(1.0))
                }
                _ => "off".to_owned(),
            };
            ScreenInfo {
                name,
                active: o["active"] == true,
                enabled: o["enabled"] != false,
                primary: o["primary"] == true,
                x: f("x"),
                y: f("y"),
                w: o["width"].as_f64().unwrap_or(1920.0),
                h: o["height"].as_f64().unwrap_or(1080.0),
                scale: o["scale"].as_f64().unwrap_or(1.0),
                transform: o["transform"].as_str().unwrap_or("normal").to_owned(),
                modes,
                channel: o["channel"].as_str().unwrap_or_default().to_owned(),
                info,
            }
        })
        .collect()
}

/// How screen coordinates map onto the canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Canvas {
    pub scale: f64,
    /// Screen coordinates of the canvas origin.
    pub min_x: f64,
    pub min_y: f64,
    /// Canvas offset that centres the drawing.
    pub off_x: f64,
    pub off_y: f64,
}

impl Canvas {
    /// Fit the active screens; in mirror mode they are drawn side by side.
    pub fn fit(screens: &[ScreenInfo], extend: bool) -> (Self, Vec<(f64, f64)>) {
        // Where each screen is drawn, in screen coordinates.
        let mut pos: Vec<(f64, f64)> = Vec::new();
        let mut next_x = 0.0;
        for s in screens {
            if extend && s.active {
                pos.push((s.x, s.y));
            } else {
                pos.push((f64::NAN, f64::NAN));
            }
        }
        let placed_right = screens
            .iter()
            .zip(&pos)
            .filter(|(_, p)| !p.0.is_nan())
            .map(|(s, p)| p.0 + s.w)
            .fold(f64::NEG_INFINITY, f64::max);
        if placed_right.is_finite() {
            next_x = placed_right + 200.0;
        }
        for (s, p) in screens.iter().zip(pos.iter_mut()) {
            if p.0.is_nan() {
                *p = (next_x, 0.0);
                next_x += s.w + 200.0;
            }
        }
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (s, p) in screens.iter().zip(&pos) {
            x0 = x0.min(p.0);
            y0 = y0.min(p.1);
            x1 = x1.max(p.0 + s.w);
            y1 = y1.max(p.1 + s.h);
        }
        if screens.is_empty() {
            (x0, y0, x1, y1) = (0.0, 0.0, 1920.0, 1080.0);
        }
        let margin = 0.9;
        let scale = (CANVAS_W * margin / (x1 - x0).max(1.0)).min(CANVAS_H * margin / (y1 - y0).max(1.0));
        let off_x = (CANVAS_W - (x1 - x0) * scale) / 2.0;
        let off_y = (CANVAS_H - (y1 - y0) * scale) / 2.0;
        (Self { scale, min_x: x0, min_y: y0, off_x, off_y }, pos)
    }

    pub fn to_canvas(&self, x: f64, y: f64) -> (f64, f64) {
        ((x - self.min_x) * self.scale + self.off_x, (y - self.min_y) * self.scale + self.off_y)
    }

    pub fn to_screen(&self, cx: f64, cy: f64) -> (f64, f64) {
        ((cx - self.off_x) / self.scale + self.min_x, (cy - self.off_y) / self.scale + self.min_y)
    }
}

/// Snap a screen of size `w`×`h` dropped at `(x, y)` against the others'
/// edges (side by side and aligned), within [`SNAP`].
pub fn snap(x: f64, y: f64, w: f64, h: f64, others: &[(f64, f64, f64, f64)]) -> (f64, f64) {
    let best = |v: f64, candidates: &mut dyn Iterator<Item = f64>| -> f64 {
        candidates.filter(|c| (c - v).abs() <= SNAP).min_by(|a, b| (a - v).abs().total_cmp(&(b - v).abs())).unwrap_or(v)
    };
    let sx = best(x, &mut others.iter().flat_map(|(ox, _, ow, _)| [ox + ow, ox - w, *ox, ox + ow - w]));
    let sy = best(y, &mut others.iter().flat_map(|(_, oy, _, oh)| [oy + oh, oy - h, *oy, oy + oh - h]));
    (sx.round(), sy.round())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn list() -> Value {
        json!({"layout": "extend", "outputs": [
            {"name": "A", "active": true, "enabled": true, "primary": true, "x": 0, "y": 0, "width": 1920.0, "height": 1080.0, "scale": 1.0,
             "transform": "normal", "mode": {"width": 1920, "height": 1080, "refresh": 60.0},
             "modes": [{"width": 1920, "height": 1080, "refresh": 60.0, "preferred": true}, {"width": 1280, "height": 720, "refresh": 59.94, "preferred": false}],
             "channel": null},
            {"name": "B", "active": true, "enabled": true, "primary": false, "x": 1920, "y": 0, "width": 1280.0, "height": 1024.0, "scale": 1.0,
             "transform": "90", "mode": {"width": 1280, "height": 1024, "refresh": 75.0}, "modes": [], "channel": "terminal"},
            {"name": "C", "active": false, "enabled": false, "modes": []}
        ]})
    }

    #[test]
    fn parsing_and_canvas() {
        let s = parse(&list());
        assert_eq!(s.len(), 3);
        assert_eq!(s[0].modes[1], ("1920×1080 @ 60".into(), "1920x1080@60".into(), true));
        assert_eq!(s[0].modes[2], ("1280×720 @ 59.94".into(), "1280x720@59.94".into(), false));
        assert_eq!(s[1].channel, "terminal");
        assert_eq!(s[1].info, "1280×1024 @ 75 Hz · scale 1");
        assert!(!s[2].enabled);

        let (c, pos) = Canvas::fit(&s, true);
        assert_eq!(pos[1], (1920.0, 0.0));
        assert!(pos[2].0 > 3200.0, "inactive screens are drawn to the right");
        let (cx, cy) = c.to_canvas(1920.0, 0.0);
        let (x, y) = c.to_screen(cx, cy);
        assert!((x - 1920.0).abs() < 1e-6 && y.abs() < 1e-6);
        let (cx, _) = c.to_canvas(pos[2].0 + s[2].w, 0.0);
        assert!(cx <= CANVAS_W + 1e-6);
    }

    #[test]
    fn snapping() {
        let others = [(0.0, 0.0, 1920.0, 1080.0)];
        // Dropped a little off the right edge: snaps flush, tops aligned.
        assert_eq!(snap(1950.0, 10.0, 1280.0, 1024.0, &others), (1920.0, 0.0));
        // Nearer the bottom edges: bottoms aligned.
        assert_eq!(snap(1950.0, 40.0, 1280.0, 1024.0, &others), (1920.0, 56.0));
        // Above, a bit to the left: sits on top, left edges aligned.
        assert_eq!(snap(-20.0, -1000.0, 1280.0, 1024.0, &others), (0.0, -1024.0));
        // Far away: unchanged.
        assert_eq!(snap(4000.0, 900.0, 800.0, 600.0, &others), (4000.0, 900.0));
    }
}
