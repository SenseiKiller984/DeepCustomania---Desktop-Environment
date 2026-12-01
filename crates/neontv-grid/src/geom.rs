//! Minimal 2D geometry in logical pixels.

use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> f64 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }

    pub fn center(&self) -> Point {
        Point::new(self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.y >= self.y && p.x < self.right() && p.y < self.bottom()
    }

    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }

    /// Shrink by edge insets (top, right, bottom, left), never below zero size.
    pub fn inset(&self, top: f64, right: f64, bottom: f64, left: f64) -> Rect {
        Rect::new(self.x + left, self.y + top, (self.w - left - right).max(0.0), (self.h - top - bottom).max(0.0))
    }

    pub fn offset(&self, dx: f64, dy: f64) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }

    /// Scale about the centre.
    pub fn scale_center(&self, s: f64) -> Rect {
        let c = self.center();
        Rect::new(c.x - self.w * s / 2.0, c.y - self.h * s / 2.0, self.w * s, self.h * s)
    }

    /// Largest rectangle with aspect `w:h` centred inside `self`.
    pub fn fit_aspect(&self, aw: f64, ah: f64) -> Rect {
        if aw <= 0.0 || ah <= 0.0 || self.w <= 0.0 || self.h <= 0.0 {
            return *self;
        }
        let target = aw / ah;
        let (w, h) = if self.w / self.h > target { (self.h * target, self.h) } else { (self.w, self.w / target) };
        Rect::new(self.x + (self.w - w) / 2.0, self.y + (self.h - h) / 2.0, w, h)
    }

    /// Linear interpolation between two rectangles.
    pub fn lerp(&self, to: &Rect, t: f64) -> Rect {
        let l = |a: f64, b: f64| a + (b - a) * t;
        Rect::new(l(self.x, to.x), l(self.y, to.y), l(self.w, to.w), l(self.h, to.h))
    }

    /// Round outward to whole pixels.
    pub fn round_out(&self) -> (i32, i32, i32, i32) {
        let x0 = self.x.floor();
        let y0 = self.y.floor();
        let x1 = self.right().ceil();
        let y1 = self.bottom().ceil();
        (x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32)
    }

    /// Round to the nearest whole pixel.
    pub fn round(&self) -> (i32, i32, i32, i32) {
        let x0 = self.x.round();
        let y0 = self.y.round();
        (x0 as i32, y0 as i32, (self.right().round() - x0) as i32, (self.bottom().round() - y0) as i32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_ops() {
        let r = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let f = r.fit_aspect(4.0, 3.0);
        assert_eq!((f.w, f.h), (1440.0, 1080.0));
        assert_eq!(f.x, 240.0);
        let g = Rect::new(0.0, 0.0, 1000.0, 1000.0).fit_aspect(16.0, 9.0);
        assert_eq!((g.w, g.h, g.y), (1000.0, 562.5, 218.75));
        assert!(r.contains(Point::new(0.0, 0.0)));
        assert!(!r.contains(Point::new(1920.0, 5.0)));
        assert_eq!(r.inset(10.0, 20.0, 30.0, 40.0), Rect::new(40.0, 10.0, 1860.0, 1040.0));
        assert_eq!(Rect::new(10.0, 10.0, 10.0, 10.0).scale_center(2.0), Rect::new(5.0, 5.0, 20.0, 20.0));
        assert_eq!(
            Rect::new(0.0, 0.0, 10.0, 10.0).lerp(&Rect::new(10.0, 10.0, 20.0, 20.0), 0.5),
            Rect::new(5.0, 5.0, 15.0, 15.0)
        );
        assert_eq!(Rect::new(0.4, 0.6, 9.2, 9.0).round_out(), (0, 0, 10, 10));
    }
}
