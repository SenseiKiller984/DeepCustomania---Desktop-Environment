//! Output configuration helpers (`display.*`): mode strings, mode choice,
//! transforms, which screen is primary, and how the other screens mirror it.

use neontv_config::schema::{OutputConfig, Transform as CfgTransform};
use smithay::utils::{Physical, Point, Size, Transform};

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
