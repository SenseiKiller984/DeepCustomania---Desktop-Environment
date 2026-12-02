//! Screens (`display.*`): mode strings, mode choice, transforms, which
//! screen is primary, how the others mirror it or sit beside it, and the
//! [`Screen`] table the rest of the compositor works from.
//!
//! The shell works in the primary screen's logical coordinates (its
//! top-left corner is the origin). With `display.layout = "extend"` the
//! other screens get rectangles in that same space, so the pointer can
//! travel onto them; mirrored screens share the primary's rectangle.

use neontv_config::schema::{Display, OutputConfig, ScreenLayout, Transform as CfgTransform};
use neontv_grid::Rect;
use smithay::output::Output;
use smithay::utils::{Logical, Physical, Point, Size, Transform};

/// A screen as the shell sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Screen {
    pub output: Output,
    pub name: String,
    /// Where it is, in the primary's logical coordinates.
    pub rect: Rect,
    /// The first screen carries the shell.
    pub primary: bool,
    /// Shows the primary's picture (`display.layout = "mirror"`).
    pub mirror: bool,
    /// The channel it shows full screen (extended screens only).
    pub channel: Option<String>,
}

/// An output's size in logical pixels (mode, transform, scale).
pub fn logical_size(output: &Output) -> Size<f64, Logical> {
    let px = output.current_mode().map_or((0, 0).into(), |m| output.current_transform().transform_size(m.size));
    let s = output.current_scale().fractional_scale().max(0.01);
    (f64::from(px.w) / s, f64::from(px.h) / s).into()
}

/// Positions (global logical) for screens of the given logical sizes, in
/// order (primary first), per `display.outputs.<name>`: explicit `x`/`y`
/// where `auto_position` is off; an automatic primary anchors at (0, 0);
/// other automatic screens go to the right of everything placed so far.
pub fn place(screens: &[(String, Size<f64, Logical>)], cfg: &Display) -> Vec<Point<f64, Logical>> {
    let explicit =
        |name: &str| cfg.outputs.get(name).filter(|o| !o.auto_position).map(|o| (f64::from(o.x), f64::from(o.y)));
    let mut out: Vec<Option<Point<f64, Logical>>> = screens.iter().map(|(n, _)| explicit(n).map(Point::from)).collect();
    if let Some(first) = out.first_mut()
        && first.is_none()
    {
        *first = Some((0.0, 0.0).into());
    }
    let mut right =
        screens.iter().zip(&out).filter_map(|((_, size), p)| p.map(|p| p.x + size.w)).fold(f64::NEG_INFINITY, f64::max);
    for (i, (_, size)) in screens.iter().enumerate() {
        if out[i].is_none() {
            let x = if right.is_finite() { right } else { 0.0 };
            out[i] = Some((x, 0.0).into());
            right = x + size.w;
        }
    }
    out.into_iter().map(|p| p.expect("placed")).collect()
}

/// The screen table for outputs in order (primary first). Mirrored
/// screens get the scale that fits the primary's picture; extended ones
/// keep theirs and get global positions (also set on the outputs, so
/// xdg-output reports the layout).
pub fn arrange(outputs: &[Output], cfg: &Display) -> Vec<Screen> {
    let Some(primary) = outputs.first() else { return Vec::new() };
    let extend = cfg.layout == ScreenLayout::Extend;
    // Screens that show their own picture use their configured scale.
    for (i, o) in outputs.iter().enumerate() {
        if i == 0 || extend {
            let s = scale(cfg.outputs.get(&o.name()), cfg.default_scale);
            if (o.current_scale().fractional_scale() - s).abs() > 1e-6 {
                o.change_current_state(None, None, Some(smithay::output::Scale::Fractional(s)), None);
            }
        }
    }
    let pl = logical_size(primary);
    if !extend {
        for o in outputs.iter().skip(1) {
            let px = o.current_mode().map_or((0, 0).into(), |m| o.current_transform().transform_size(m.size));
            let (s, _) = fit(pl, px);
            o.change_current_state(None, None, Some(smithay::output::Scale::Fractional(s)), Some((0, 0).into()));
        }
        primary.change_current_state(None, None, None, Some((0, 0).into()));
        return outputs
            .iter()
            .enumerate()
            .map(|(i, o)| Screen {
                output: o.clone(),
                name: o.name(),
                rect: Rect::new(0.0, 0.0, pl.w, pl.h),
                primary: i == 0,
                mirror: i > 0,
                channel: None,
            })
            .collect();
    }
    let sizes: Vec<(String, Size<f64, Logical>)> = outputs.iter().map(|o| (o.name(), logical_size(o))).collect();
    let pos = place(&sizes, cfg);
    let origin = pos[0];
    outputs
        .iter()
        .zip(sizes.iter().zip(&pos))
        .enumerate()
        .map(|(i, (o, ((name, size), p)))| {
            o.change_current_state(None, None, None, Some((p.x.round() as i32, p.y.round() as i32).into()));
            let channel = (i > 0)
                .then(|| cfg.outputs.get(name).map(|c| c.channel.trim().to_owned()).filter(|c| !c.is_empty()))
                .flatten();
            Screen {
                output: o.clone(),
                name: name.clone(),
                rect: Rect::new(p.x - origin.x, p.y - origin.y, size.w, size.h),
                primary: i == 0,
                mirror: false,
                channel,
            }
        })
        .collect()
}

/// A wanted mode from `display.outputs.<name>.mode`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WantMode {
    Preferred,
    /// Width, height and refresh in Hz (`None`: any refresh, highest wins).
    Exact(u32, u32, Option<f64>),
}

/// Parse `preferred`, `WIDTHxHEIGHT` or `WIDTHxHEIGHT@REFRESH`.
pub fn parse_mode(s: &str) -> Option<WantMode> {
    let s = s.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("preferred") {
        return Some(WantMode::Preferred);
    }
    let (size, refresh) = match s.split_once('@') {
        Some((a, r)) => (a, Some(r.trim().trim_end_matches("Hz").trim_end_matches("hz").parse::<f64>().ok()?)),
        None => (s, None),
    };
    let (w, h) = size.split_once(['x', 'X'])?;
    let (w, h) = (w.trim().parse().ok()?, h.trim().parse().ok()?);
    (w > 0 && h > 0 && refresh.is_none_or(|r| r > 0.0)).then_some(WantMode::Exact(w, h, refresh))
}

/// An available mode, as the backend reports it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModeInfo {
    pub w: u32,
    pub h: u32,
    /// Refresh in mHz.
    pub refresh_mhz: u32,
    pub preferred: bool,
}

/// The index of the mode to use: the wanted one when available (closest
/// refresh), otherwise the preferred mode, otherwise the first.
pub fn pick_mode(modes: &[ModeInfo], want: &str) -> Option<usize> {
    if modes.is_empty() {
        return None;
    }
    let fallback = modes.iter().position(|m| m.preferred).unwrap_or(0);
    let Some(WantMode::Exact(w, h, refresh)) = parse_mode(want) else { return Some(fallback) };
    let same: Vec<usize> = (0..modes.len()).filter(|&i| modes[i].w == w && modes[i].h == h).collect();
    let best = match refresh {
        Some(r) => same.into_iter().min_by(|&a, &b| {
            let d = |i: usize| (f64::from(modes[i].refresh_mhz) / 1000.0 - r).abs();
            d(a).total_cmp(&d(b))
        }),
        None => same.into_iter().max_by_key(|&i| modes[i].refresh_mhz),
    };
    Some(best.unwrap_or(fallback))
}

pub fn transform(t: CfgTransform) -> Transform {
    match t {
        CfgTransform::Normal => Transform::Normal,
        CfgTransform::Rotate90 => Transform::_90,
        CfgTransform::Rotate180 => Transform::_180,
        CfgTransform::Rotate270 => Transform::_270,
        CfgTransform::Flipped => Transform::Flipped,
        CfgTransform::Flipped90 => Transform::Flipped90,
        CfgTransform::Flipped180 => Transform::Flipped180,
        CfgTransform::Flipped270 => Transform::Flipped270,
    }
}

/// An output's scale: its own, else `display.default_scale`, else 1.
pub fn scale(cfg: Option<&OutputConfig>, default_scale: f64) -> f64 {
    let s = cfg.map_or(0.0, |c| c.scale);
    let s = if s > 0.0 { s } else { default_scale };
    if s > 0.0 { s.clamp(0.25, 8.0) } else { 1.0 }
}

/// Order connected screens: `display.primary` first, then as found.
pub fn order<T>(mut screens: Vec<(String, T)>, primary: &str) -> Vec<(String, T)> {
    if let Some(i) = screens.iter().position(|(n, _)| !primary.is_empty() && n == primary) {
        let p = screens.remove(i);
        screens.insert(0, p);
    }
    screens
}

/// How a screen shows the primary's scene: the scale to render it at and
/// where its top-left lands, fitting `logical` (the primary's logical size)
/// inside `physical` (this screen's size in pixels, after its transform)
/// with bars on the short sides.
pub fn fit(logical: Size<f64, smithay::utils::Logical>, physical: Size<i32, Physical>) -> (f64, Point<i32, Physical>) {
    if logical.w <= 0.0 || logical.h <= 0.0 {
        return (1.0, (0, 0).into());
    }
    let s = (f64::from(physical.w) / logical.w).min(f64::from(physical.h) / logical.h);
    let (w, h) = ((logical.w * s).round() as i32, (logical.h * s).round() as i32);
    (s, ((physical.w - w) / 2, (physical.h - h) / 2).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes() {
        assert_eq!(parse_mode("preferred"), Some(WantMode::Preferred));
        assert_eq!(parse_mode(""), Some(WantMode::Preferred));
        assert_eq!(parse_mode("2560x1440@144"), Some(WantMode::Exact(2560, 1440, Some(144.0))));
        assert_eq!(parse_mode("1920X1080@59.94Hz"), Some(WantMode::Exact(1920, 1080, Some(59.94))));
        assert_eq!(parse_mode("1280x720"), Some(WantMode::Exact(1280, 720, None)));
        assert_eq!(parse_mode("1280x"), None);
        assert_eq!(parse_mode("0x720"), None);
        assert_eq!(parse_mode("big"), None);

        let m = |w, h, r, p| ModeInfo { w, h, refresh_mhz: r, preferred: p };
        let modes = [
            m(1920, 1080, 60_000, true),
            m(1920, 1080, 144_000, false),
            m(1920, 1080, 59_940, false),
            m(1280, 720, 60_000, false),
        ];
        assert_eq!(pick_mode(&modes, "preferred"), Some(0));
        assert_eq!(pick_mode(&modes, "1920x1080@144"), Some(1));
        assert_eq!(pick_mode(&modes, "1920x1080@59.94"), Some(2));
        assert_eq!(pick_mode(&modes, "1920x1080"), Some(1), "highest refresh");
        assert_eq!(pick_mode(&modes, "1280x720@75"), Some(3), "closest refresh");
        assert_eq!(pick_mode(&modes, "800x600"), Some(0), "unavailable: preferred");
        assert_eq!(pick_mode(&modes, "nonsense"), Some(0));
        assert_eq!(pick_mode(&[], "preferred"), None);
    }

    #[test]
    fn scales_and_order() {
        let mut c = OutputConfig::default();
        assert_eq!(scale(Some(&c), 1.5), 1.5);
        c.scale = 2.0;
        assert_eq!(scale(Some(&c), 1.5), 2.0);
        assert_eq!(scale(None, 0.0), 1.0);
        let o = order(vec![("eDP-1".to_owned(), 1), ("HDMI-A-1".to_owned(), 2)], "HDMI-A-1");
        assert_eq!(o[0].0, "HDMI-A-1");
        let o = order(vec![("eDP-1".to_owned(), 1), ("HDMI-A-1".to_owned(), 2)], "");
        assert_eq!(o[0].0, "eDP-1");
        assert_eq!(transform(CfgTransform::Rotate90), Transform::_90);
    }

    #[test]
    fn placement() {
        let mut cfg = Display::default();
        let s = |n: &str, w: f64, h: f64| (n.to_owned(), Size::<f64, Logical>::from((w, h)));
        let screens = [s("A", 1920.0, 1080.0), s("B", 1280.0, 1024.0), s("C", 800.0, 600.0)];
        let p = place(&screens, &cfg);
        assert_eq!(p, [(0.0, 0.0).into(), (1920.0, 0.0).into(), (3200.0, 0.0).into()]);
        // B is above A; C still goes to the right of everything placed.
        cfg.outputs
            .insert("B".into(), OutputConfig { auto_position: false, x: 320, y: -1024, ..OutputConfig::default() });
        let p = place(&screens, &cfg);
        assert_eq!(p[1], (320.0, -1024.0).into());
        assert_eq!(p[0], (0.0, 0.0).into(), "an automatic primary anchors the layout");
        assert_eq!(p[2], (1920.0, 0.0).into(), "other automatic screens go right of everything");
    }

    #[test]
    fn mirror_fit() {
        // 1080p scene on a 4K screen: doubled, no bars.
        assert_eq!(fit((1920.0, 1080.0).into(), (3840, 2160).into()), (2.0, (0, 0).into()));
        // 16:9 scene on a 4:3 screen: bars top and bottom.
        let (s, off) = fit((1920.0, 1080.0).into(), (1024, 768).into());
        assert!((s - 1024.0 / 1920.0).abs() < 1e-9);
        assert_eq!(off, (0, 96).into());
        // Portrait screen.
        let (_, off) = fit((1280.0, 720.0).into(), (1080, 1920).into());
        assert_eq!(off.x, 0);
        assert!(off.y > 0);
    }
}
