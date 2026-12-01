//! Reusable value types that appear throughout the schema.

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use smart_default::SmartDefault;
use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

/// An sRGB colour with alpha. Written as `#rgb`, `#rgba`, `#rrggbb`,
/// `#rrggbbaa`, `rgb(r, g, b)` or `rgba(r, g, b, a)` (alpha 0.0–1.0).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Canonical hex form: `#rrggbb` when opaque, `#rrggbbaa` otherwise.
    pub fn to_hex(&self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }

    /// Components as linear-ready floats in 0.0–1.0 (still sRGB encoded).
    pub fn to_f32(&self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a].map(|c| f32::from(c) / 255.0)
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorParseError(String);

impl fmt::Display for ColorParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid colour {:?} (expected #rgb, #rrggbb, #rrggbbaa, rgb() or rgba())", self.0)
    }
}

impl std::error::Error for ColorParseError {}

impl FromStr for Color {
    type Err = ColorParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ColorParseError(s.to_owned());
        let t = s.trim();
        if let Some(hex) = t.strip_prefix('#') {
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(err());
            }
            let nib = |i: usize| u8::from_str_radix(&hex[i..=i], 16).map(|v| v * 17);
            let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16);
            return match hex.len() {
                3 => Ok(Color::rgb(nib(0).unwrap(), nib(1).unwrap(), nib(2).unwrap())),
                4 => Ok(Color::rgba(nib(0).unwrap(), nib(1).unwrap(), nib(2).unwrap(), nib(3).unwrap())),
                6 => Ok(Color::rgb(byte(0).unwrap(), byte(2).unwrap(), byte(4).unwrap())),
                8 => Ok(Color::rgba(byte(0).unwrap(), byte(2).unwrap(), byte(4).unwrap(), byte(6).unwrap())),
                _ => Err(err()),
            };
        }
        let lower = t.to_ascii_lowercase();
        let (inner, has_alpha) = if let Some(rest) = lower.strip_prefix("rgba(") {
            (rest.strip_suffix(')').ok_or_else(err)?, true)
        } else if let Some(rest) = lower.strip_prefix("rgb(") {
            (rest.strip_suffix(')').ok_or_else(err)?, false)
        } else {
            return Err(err());
        };
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() != if has_alpha { 4 } else { 3 } {
            return Err(err());
        }
        let ch = |p: &str| p.parse::<u8>().map_err(|_| err());
        let a = if has_alpha {
            let a: f64 = parts[3].parse().map_err(|_| err())?;
            if !(0.0..=1.0).contains(&a) {
                return Err(err());
            }
            (a * 255.0).round() as u8
        } else {
            255
        };
        Ok(Color::rgba(ch(parts[0])?, ch(parts[1])?, ch(parts[2])?, a))
    }
}

impl Serialize for Color {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Color {
    fn schema_name() -> Cow<'static, str> {
        "Color".into()
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "format": "color",
            "examples": ["#ff2bd6", "#00e5ffcc", "rgba(255, 43, 214, 0.5)"]
        })
    }
}

/// Where an overlay element is attached on its output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Anchor {
    #[default]
    Center,
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    /// Follow the pointer.
    Pointer,
}

/// Position of an overlay element: an anchor plus a pixel offset.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, SmartDefault)]
#[serde(default)]
pub struct Placement {
    /// Anchor point on the output.
    pub anchor: Anchor,
    /// Horizontal offset from the anchor in logical pixels.
    pub offset_x: f64,
    /// Vertical offset from the anchor in logical pixels.
    pub offset_y: f64,
    /// Output to show on: `focused`, `primary`, `all` or a connector name such as `DP-1`.
    #[default = "focused"]
    pub output: String,
}

/// Four edge sizes in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Edges {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

impl Edges {
    pub const fn all(v: f64) -> Self {
        Self { top: v, right: v, bottom: v, left: v }
    }

    pub const fn symmetric(vertical: f64, horizontal: f64) -> Self {
        Self { top: vertical, right: horizontal, bottom: vertical, left: horizontal }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FontStyle {
    #[default]
    Normal,
    Italic,
    Oblique,
}

/// A font selection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, SmartDefault)]
#[serde(default)]
pub struct FontSpec {
    /// Family name, or a comma-separated fallback list (`"Inter, Noto Sans"`). `theme` uses the theme pack's font.
    #[default = "theme"]
    pub family: String,
    /// Size in points.
    #[default = 11.0]
    pub size: f64,
    /// Weight from 1 to 1000 (400 regular, 700 bold).
    #[default = 400]
    pub weight: u16,
    /// Slant.
    pub style: FontStyle,
    /// Extra letter spacing in ems.
    pub letter_spacing: f64,
    /// Line height as a multiple of the font size.
    #[default = 1.25]
    pub line_height: f64,
    /// OpenType feature toggles such as `"tnum"` or `"-liga"`.
    pub features: Vec<String>,
}

impl FontSpec {
    pub fn sized(family: &str, size: f64, weight: u16) -> Self {
        Self { family: family.to_owned(), size, weight, ..Self::default() }
    }
}

/// Easing curve used by transitions. Selected with `kind`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Curve {
    /// Constant speed.
    Linear,
    /// CSS-style cubic Bézier; `x1`/`x2` must be within 0–1.
    CubicBezier { x1: f64, y1: f64, x2: f64, y2: f64 },
    /// Damped spring that runs until it settles (at most 3 s). `animation.speed` scales its clock; a transition's `duration_ms` of 0 disables it.
    Spring { stiffness: f64, damping: f64, mass: f64 },
    /// Discrete jumps.
    Steps { count: u32 },
}

/// One animated transition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, SmartDefault)]
#[serde(default)]
pub struct Transition {
    /// Whether this transition animates at all.
    #[default = true]
    pub enabled: bool,
    /// Name of a curve in `animation.curves`.
    #[default = "smooth"]
    pub curve: String,
    /// Duration in milliseconds (scaled by `animation.speed`).
    #[default = 220]
    pub duration_ms: u32,
    /// Delay before starting, in milliseconds.
    pub delay_ms: u32,
}

impl Transition {
    pub fn new(curve: &str, duration_ms: u32) -> Self {
        Self { curve: curve.to_owned(), duration_ms, ..Self::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours() {
        assert_eq!("#fff".parse::<Color>().unwrap(), Color::rgb(255, 255, 255));
        assert_eq!("#ff2bd6".parse::<Color>().unwrap(), Color::rgb(0xff, 0x2b, 0xd6));
        assert_eq!("#00e5ff80".parse::<Color>().unwrap(), Color::rgba(0, 0xe5, 0xff, 0x80));
        assert_eq!("rgba(1, 2, 3, 0.5)".parse::<Color>().unwrap(), Color::rgba(1, 2, 3, 128));
        assert_eq!("RGB(10,20,30)".parse::<Color>().unwrap(), Color::rgb(10, 20, 30));
        assert!("#12345".parse::<Color>().is_err());
        assert!("#gggggg".parse::<Color>().is_err());
        assert!("rgba(1,2,3,2)".parse::<Color>().is_err());
        assert_eq!(Color::rgba(1, 2, 3, 4).to_hex(), "#01020304");
        assert_eq!(Color::rgb(1, 2, 3).to_hex(), "#010203");
    }
}
