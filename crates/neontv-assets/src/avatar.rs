//! NeonAvatar: a person's avatar made from parts (face shape, skin, hair
//! and its colour, eyes and their colour, brows, nose, mouth, glasses,
//! beard, blush, shirt and background colours), drawn as SVG so every
//! program shows the same picture at any size. Profiles store an
//! [`Avatar`]; the studio in the Options channel edits one part at a time.

use serde::{Deserialize, Serialize};
use std::fmt::Write;

pub const SKINS: &[&str] = &["#ffe0c4", "#f5c9a1", "#e8b48a", "#d39a6a", "#b97c4f", "#8d5a36", "#6b4127", "#4a2c1b"];
pub const HAIR_COLORS: &[&str] =
    &["#1b1b1f", "#3b2a1a", "#6b4423", "#a0642c", "#d9a441", "#f2d16b", "#c0392b", "#e8e8e8", "#ff2bd6", "#00e5ff"];
pub const EYE_COLORS: &[&str] = &["#3b2a1a", "#2f6fb5", "#3f8f4a", "#6b6b6b", "#8a5a2b", "#7b3fbf"];
pub const SHIRTS: &[&str] = &["#ff2bd6", "#00e5ff", "#39ff14", "#ffb020", "#ff3860", "#9b5cff", "#3a86ff", "#f2ecff"];
pub const BACKGROUNDS: &[&str] = &["#1b1830", "#2a1036", "#0f2a36", "#13301c", "#3a2410", "#30121d"];

/// The parts the studio offers: (part, label, choices). Colour parts list
/// their palette size.
pub const PARTS: &[(&str, &str, usize)] = &[
    ("face", "Face", 4),
    ("skin", "Skin", SKINS.len()),
    ("hair", "Hair", 8),
    ("hair_color", "Hair colour", HAIR_COLORS.len()),
    ("eyes", "Eyes", 5),
    ("eye_color", "Eye colour", EYE_COLORS.len()),
    ("brows", "Brows", 4),
    ("nose", "Nose", 3),
    ("mouth", "Mouth", 5),
    ("glasses", "Glasses", 4),
    ("beard", "Beard", 4),
    ("cheeks", "Blush", 2),
    ("shirt", "Shirt", SHIRTS.len()),
    ("background", "Background", BACKGROUNDS.len()),
];

/// Names of each part's choices, for the studio.
pub fn choice_names(part: &str) -> &'static [&'static str] {
    match part {
        "face" => &["Round", "Oval", "Square", "Heart"],
        "hair" => &["None", "Short", "Spiky", "Long", "Bob", "Curly", "Bun", "Mohawk"],
        "eyes" => &["Dots", "Round", "Happy", "Sleepy", "Wide"],
        "brows" => &["None", "Straight", "Arched", "Stern"],
        "nose" => &["Dot", "Line", "Button"],
        "mouth" => &["Smile", "Grin", "Open", "Flat", "Smirk"],
        "glasses" => &["None", "Round", "Square", "Shades"],
        "beard" => &["None", "Stubble", "Full", "Moustache"],
        "cheeks" => &["Off", "On"],
        _ => &[],
    }
}

/// The palette of a colour part.
pub fn palette(part: &str) -> Option<&'static [&'static str]> {
    match part {
        "skin" => Some(SKINS),
        "hair_color" => Some(HAIR_COLORS),
        "eye_color" => Some(EYE_COLORS),
        "shirt" => Some(SHIRTS),
        "background" => Some(BACKGROUNDS),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Avatar {
    pub face: u8,
    pub skin: u8,
    pub hair: u8,
    pub hair_color: u8,
    pub eyes: u8,
    pub eye_color: u8,
    pub brows: u8,
    pub nose: u8,
    pub mouth: u8,
    pub glasses: u8,
    pub beard: u8,
    pub cheeks: u8,
    pub shirt: u8,
    pub background: u8,
}

impl Default for Avatar {
    fn default() -> Self {
        Self {
            face: 0,
            skin: 1,
            hair: 1,
            hair_color: 1,
            eyes: 1,
            eye_color: 0,
            brows: 2,
            nose: 0,
            mouth: 0,
            glasses: 0,
            beard: 0,
            cheeks: 1,
            shirt: 0,
            background: 0,
        }
    }
}

impl Avatar {
    fn slot(&mut self, part: &str) -> Option<&mut u8> {
        Some(match part {
            "face" => &mut self.face,
            "skin" => &mut self.skin,
            "hair" => &mut self.hair,
            "hair_color" => &mut self.hair_color,
            "eyes" => &mut self.eyes,
            "eye_color" => &mut self.eye_color,
            "brows" => &mut self.brows,
            "nose" => &mut self.nose,
            "mouth" => &mut self.mouth,
            "glasses" => &mut self.glasses,
            "beard" => &mut self.beard,
            "cheeks" => &mut self.cheeks,
            "shirt" => &mut self.shirt,
            "background" => &mut self.background,
            _ => return None,
        })
    }

    pub fn get(&self, part: &str) -> Option<u8> {
        self.clone().slot(part).map(|v| *v)
    }

    /// Set one part (checked against its number of choices).
    pub fn set(&mut self, part: &str, value: usize) -> Result<(), String> {
        let n =
            PARTS.iter().find(|(p, _, _)| *p == part).map(|(_, _, n)| *n).ok_or_else(|| format!("no part {part:?}"))?;
        if value >= n {
            return Err(format!("{part} has {n} choices (0–{})", n - 1));
        }
        *self.slot(part).expect("known part") = value as u8;
        Ok(())
    }

    /// Every part within range (out-of-range parts reset to 0).
    pub fn clamped(mut self) -> Self {
        for (part, _, n) in PARTS {
            let v = self.slot(part).expect("known part");
            if usize::from(*v) >= *n {
                *v = 0;
            }
        }
        self
    }

    /// A random avatar from a seed (the same seed, the same avatar).
    pub fn random(seed: u64) -> Self {
        let mut h = seed ^ 0x9e37_79b9_7f4a_7c15;
        let mut next = |n: usize| {
            h ^= h << 13;
            h ^= h >> 7;
            h ^= h << 17;
            (h % n.max(1) as u64) as u8
        };
        let mut a = Avatar::default();
        for (part, _, n) in PARTS {
            *a.slot(part).expect("known part") = next(*n);
        }
        // Keep most faces unadorned.
        if next(3) > 0 {
            a.glasses = 0;
        }
        if next(3) > 0 {
            a.beard = 0;
        }
        a
    }
}

fn pick(list: &[&'static str], i: u8) -> &'static str {
    list.get(usize::from(i)).copied().unwrap_or(list[0])
}

/// A colour made darker by `f` (0–1).
fn darker(hex: &str, f: f64) -> String {
    let v = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0);
    let c = |s: u32| ((f64::from((v >> s) & 0xff) * (1.0 - f)).round() as u32).min(255);
    format!("#{:02x}{:02x}{:02x}", c(16), c(8), c(0))
}

/// The avatar as an SVG document, `size` pixels square.
pub fn svg(a: &Avatar, size: u32) -> String {
    let skin = pick(SKINS, a.skin);
    let shade = darker(skin, 0.18);
    let hair = pick(HAIR_COLORS, a.hair_color);
    let iris = pick(EYE_COLORS, a.eye_color);
    let ink = "#1b1b1f";
    let lips = "#7a2e2e";
    let mut s = String::new();
    let _ =
        write!(s, r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="{size}" height="{size}">"#);
    let _ = write!(
        s,
        r#"<defs><clipPath id="c"><circle cx="50" cy="50" r="50"/></clipPath></defs><g clip-path="url(#c)">"#
    );
    let _ = write!(s, r#"<rect width="100" height="100" fill="{}"/>"#, pick(BACKGROUNDS, a.background));
    // Shoulders and neck.
    let _ =
        write!(s, r#"<path d="M8 104 C12 80 30 73 50 73 C70 73 88 80 92 104 Z" fill="{}"/>"#, pick(SHIRTS, a.shirt));
    let _ = write!(s, r#"<rect x="42" y="62" width="16" height="14" rx="4" fill="{shade}"/>"#);
    // Hair behind the head.
    match a.hair {
        3 => {
            let _ = write!(
                s,
                r#"<path d="M22 40 C22 20 36 14 50 14 C64 14 78 20 78 40 L80 78 C72 82 64 80 62 76 L62 42 L38 42 L38 76 C36 80 28 82 20 78 Z" fill="{hair}"/>"#
            );
        }
        4 => {
            let _ = write!(
                s,
                r#"<path d="M21 44 C21 22 35 15 50 15 C65 15 79 22 79 44 L79 64 C72 67 68 65 66 60 L34 60 C32 65 28 67 21 64 Z" fill="{hair}"/>"#
            );
        }
        6 => {
            let _ = write!(s, r#"<circle cx="50" cy="13" r="9" fill="{hair}"/>"#);
        }
        _ => {}
    }
    // Ears and head.
    let _ = write!(s, r#"<circle cx="24.5" cy="48" r="5" fill="{skin}" stroke="{shade}" stroke-width="1.2"/>"#);
    let _ = write!(s, r#"<circle cx="75.5" cy="48" r="5" fill="{skin}" stroke="{shade}" stroke-width="1.2"/>"#);
    let head = match a.face {
        1 => r#"<ellipse cx="50" cy="47" rx="22" ry="27""#.to_owned(),
        2 => r#"<rect x="26" y="21" width="48" height="52" rx="14""#.to_owned(),
        3 => r#"<path d="M25 40 C25 24 36 19 50 19 C64 19 75 24 75 40 C75 56 62 71 50 73 C38 71 25 56 25 40 Z""#
            .to_owned(),
        _ => r#"<circle cx="50" cy="46" r="25""#.to_owned(),
    };
    let _ = write!(s, r#"{head} fill="{skin}" stroke="{shade}" stroke-width="1.2"/>"#);
    // Blush.
    if a.cheeks == 1 {
        let _ = write!(
            s,
            r##"<ellipse cx="36" cy="56" rx="4.5" ry="2.6" fill="#ff6b8a" opacity="0.35"/><ellipse cx="64" cy="56" rx="4.5" ry="2.6" fill="#ff6b8a" opacity="0.35"/>"##
        );
    }
    // Beard (under the mouth's outline).
    match a.beard {
        1 | 2 => {
            let op = if a.beard == 1 { "0.35" } else { "1" };
            let _ = write!(
                s,
                r#"<path d="M26 50 C27 66 38 77 50 77 C62 77 73 66 74 50 C70 58 64 60 60 60 C56 69 44 69 40 60 C36 60 30 58 26 50 Z" fill="{hair}" opacity="{op}"/>"#
            );
        }
        3 => {
            let _ = write!(
                s,
                r#"<path d="M41 58 C44 55 48 56 50 58 C52 56 56 55 59 58 C56 61 52 60 50 59 C48 60 44 61 41 58 Z" fill="{hair}"/>"#
            );
        }
        _ => {}
    }
    // Eyes.
    for x in [40.0, 60.0] {
        match a.eyes {
            0 => {
                let _ = write!(s, r#"<circle cx="{x}" cy="47" r="2.6" fill="{ink}"/>"#);
            }
            2 => {
                let _ = write!(
                    s,
                    r#"<path d="M{} 48 Q{x} 43 {} 48" fill="none" stroke="{ink}" stroke-width="2.2" stroke-linecap="round"/>"#,
                    x - 4.0,
                    x + 4.0
                );
            }
            3 => {
                let _ = write!(
                    s,
                    r#"<circle cx="{x}" cy="48.5" r="2.8" fill="{iris}"/><path d="M{} 46.5 L{} 46.5" stroke="{shade}" stroke-width="2.6" stroke-linecap="round"/>"#,
                    x - 5.0,
                    x + 5.0
                );
            }
            e => {
                let (w, r, p) = if e == 4 { (6.0, 3.6, 1.8) } else { (5.0, 3.0, 1.4) };
                let _ = write!(
                    s,
                    r##"<circle cx="{x}" cy="47" r="{w}" fill="#ffffff" stroke="{shade}" stroke-width="0.8"/><circle cx="{x}" cy="47.5" r="{r}" fill="{iris}"/><circle cx="{x}" cy="47.5" r="{p}" fill="{ink}"/><circle cx="{}" cy="46" r="0.9" fill="#ffffff"/>"##,
                    x + 1.0
                );
            }
        }
    }
    // Brows.
    let brow = match a.brows {
        1 => Some(("M35 39 L45 39", "M55 39 L65 39")),
        2 => Some(("M35 40 Q40 36 45 39", "M55 39 Q60 36 65 40")),
        3 => Some(("M35 37 L45 40", "M55 40 L65 37")),
        _ => None,
    };
    if let Some((l, r)) = brow {
        let _ = write!(
            s,
            r#"<path d="{l}" fill="none" stroke="{hair}" stroke-width="2.5" stroke-linecap="round"/><path d="{r}" fill="none" stroke="{hair}" stroke-width="2.5" stroke-linecap="round"/>"#
        );
    }
    // Nose.
    match a.nose {
        1 => {
            let _ = write!(
                s,
                r#"<path d="M50 49 L48 56 L51 57" fill="none" stroke="{shade}" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#
            );
        }
        2 => {
            let _ = write!(s, r#"<circle cx="50" cy="55" r="3.2" fill="{shade}" opacity="0.6"/>"#);
        }
        _ => {
            let _ = write!(s, r#"<ellipse cx="50" cy="55" rx="2" ry="1.5" fill="{shade}"/>"#);
        }
    }
    // Mouth.
    match a.mouth {
        1 => {
            let _ = write!(
                s,
                r##"<path d="M41 60 Q50 70 59 60 Z" fill="{lips}"/><path d="M43 61 Q50 63.5 57 61 L56 62.4 Q50 64.6 44 62.4 Z" fill="#ffffff"/>"##
            );
        }
        2 => {
            let _ = write!(s, r#"<ellipse cx="50" cy="63" rx="4" ry="3.5" fill="{lips}"/>"#);
        }
        3 => {
            let _ = write!(s, r#"<path d="M44 62 L56 62" stroke="{lips}" stroke-width="2.2" stroke-linecap="round"/>"#);
        }
        4 => {
            let _ = write!(
                s,
                r#"<path d="M43 62 Q52 64 58 59" fill="none" stroke="{lips}" stroke-width="2.2" stroke-linecap="round"/>"#
            );
        }
        _ => {
            let _ = write!(
                s,
                r#"<path d="M42 61 Q50 67 58 61" fill="none" stroke="{lips}" stroke-width="2.2" stroke-linecap="round"/>"#
            );
        }
    }
    // Hair over the head.
    match a.hair {
        1 | 6 => {
            let _ = write!(
                s,
                r#"<path d="M25 42 C24 22 36 16 50 16 C64 16 76 22 75 42 C70 32 62 28 50 28 C38 28 30 32 25 42 Z" fill="{hair}"/>"#
            );
        }
        2 => {
            let _ = write!(
                s,
                r#"<path d="M24 42 L26 24 L33 28 L36 15 L43 24 L50 12 L57 24 L64 15 L67 28 L74 24 L76 42 C70 32 62 29 50 29 C38 29 30 32 24 42 Z" fill="{hair}"/>"#
            );
        }
        3 => {
            let _ = write!(
                s,
                r#"<path d="M25 40 C26 24 38 18 50 18 C62 18 74 24 75 40 C66 30 56 26 44 30 C36 32 30 36 25 40 Z" fill="{hair}"/>"#
            );
        }
        4 => {
            let _ = write!(s, r#"<path d="M25 37 C25 22 37 17 50 17 C63 17 75 22 75 37 Z" fill="{hair}"/>"#);
        }
        5 => {
            for (cx, cy, r) in
                [(30, 30, 8), (38, 22, 8), (50, 19, 9), (62, 22, 8), (70, 30, 8), (26, 40, 6), (74, 40, 6)]
            {
                let _ = write!(s, r#"<circle cx="{cx}" cy="{cy}" r="{r}" fill="{hair}"/>"#);
            }
        }
        7 => {
            let _ = write!(s, r#"<path d="M44 30 C44 16 47 8 50 6 C53 8 56 16 56 30 Z" fill="{hair}"/>"#);
        }
        _ => {}
    }
    // Glasses.
    match a.glasses {
        1 => {
            let _ = write!(
                s,
                r#"<g fill="none" stroke="{ink}" stroke-width="2"><circle cx="40" cy="47" r="7"/><circle cx="60" cy="47" r="7"/><path d="M47 47 L53 47 M33 46 L26 44 M67 46 L74 44"/></g>"#
            );
        }
        2 | 3 => {
            let fill = if a.glasses == 3 { r##"fill="#111111" fill-opacity="0.85""## } else { r#"fill="none""# };
            let _ = write!(
                s,
                r#"<g {fill} stroke="{ink}" stroke-width="2"><rect x="32" y="41" width="16" height="12" rx="3"/><rect x="52" y="41" width="16" height="12" rx="3"/></g><path d="M48 46 L52 46 M32 45 L26 43 M68 45 L74 43" stroke="{ink}" stroke-width="2"/>"#
            );
        }
        _ => {}
    }
    s.push_str("</g></svg>");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_and_random() {
        let mut a = Avatar::default();
        a.set("hair", 5).unwrap();
        assert_eq!(a.get("hair"), Some(5));
        assert!(a.set("hair", 8).is_err());
        assert!(a.set("tail", 0).is_err());
        assert_eq!(Avatar::random(7), Avatar::random(7));
        assert_ne!(Avatar::random(7), Avatar::random(8));
        for seed in 0..50 {
            let r = Avatar::random(seed);
            assert_eq!(r.clone().clamped(), r, "random avatars are valid");
        }
        let wild = Avatar { hair: 200, ..Avatar::default() };
        assert_eq!(wild.clamped().hair, 0);
        // Parts round-trip through JSON; missing parts take defaults.
        let v: Avatar = serde_json::from_str(r#"{"hair": 3}"#).unwrap();
        assert_eq!((v.hair, v.face), (3, 0));
        for (part, _, n) in PARTS {
            let names = choice_names(part).len();
            assert!(names == *n || palette(part).is_some_and(|p| p.len() == *n), "{part}");
        }
        assert_eq!(darker("#ffffff", 0.5), "#808080");
    }

    #[cfg(feature = "render")]
    #[test]
    fn every_part_draws() {
        for (part, _, n) in PARTS {
            for v in 0..*n {
                let mut a = Avatar::default();
                a.set(part, v).unwrap();
                let doc = svg(&a, 64);
                let tree = crate::raster::parse_svg(doc.as_bytes()).unwrap_or_else(|e| panic!("{part}={v}: {e}"));
                let pm = crate::raster::render_svg(&tree, 64, 64, crate::raster::Fit::Contain).unwrap();
                // Something is drawn in the middle (the face).
                assert!(pm.pixel(32, 40).unwrap().alpha() > 0, "{part}={v}");
            }
        }
    }
}
