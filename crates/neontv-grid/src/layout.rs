//! Grid geometry for one output.

use crate::geom::{Point, Rect};
use neontv_config::schema::{Aspect, Config};
use neontv_config::types::{Anchor, Placement};
use neontv_config::validate::parse_aspect;
use serde::Serialize;

/// Size of the focus-mode back button in logical pixels.
pub const BACK_BUTTON: f64 = 56.0;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Layout {
    /// The whole output.
    pub output: Rect,
    /// Output minus overscan margin, fitted to `display.aspect`.
    pub safe: Rect,
    /// Bounding box of the tiles on the visible page.
    pub block: Rect,
    pub tile_w: f64,
    pub tile_h: f64,
    pub cols: u32,
    pub rows: u32,
    pub gap: f64,
    /// Horizontal distance between pages (one output width).
    pub page_stride: f64,
    pub corner_left: Option<Rect>,
    pub corner_right: Option<Rect>,
    pub arrow_prev: Option<Rect>,
    pub arrow_next: Option<Rect>,
    /// Vertical centre of the page dots.
    pub dots_y: f64,
    /// Where a focused channel is shown.
    pub focus_rect: Rect,
    /// Floating overlay area (centred in `focus_rect`).
    pub overlay_rect: Rect,
    pub back_button: Option<Rect>,
    /// The preview card, and its Menu and Start buttons below it.
    pub preview_rect: Rect,
    pub preview_menu: Rect,
    pub preview_start: Rect,
}

/// Rectangle of size `w×h` placed in `area` by an anchor and offset.
pub fn place(area: Rect, p: &Placement, w: f64, h: f64) -> Rect {
    let (x, y) = match p.anchor {
        Anchor::Center | Anchor::Pointer => (area.x + (area.w - w) / 2.0, area.y + (area.h - h) / 2.0),
        Anchor::Top => (area.x + (area.w - w) / 2.0, area.y),
        Anchor::Bottom => (area.x + (area.w - w) / 2.0, area.bottom() - h),
        Anchor::Left => (area.x, area.y + (area.h - h) / 2.0),
        Anchor::Right => (area.right() - w, area.y + (area.h - h) / 2.0),
        Anchor::TopLeft => (area.x, area.y),
        Anchor::TopRight => (area.right() - w, area.y),
        Anchor::BottomLeft => (area.x, area.bottom() - h),
        Anchor::BottomRight => (area.right() - w, area.bottom() - h),
    };
    Rect::new(x + p.offset_x, y + p.offset_y, w, h)
}

impl Layout {
    pub fn compute(width: f64, height: f64, cfg: &Config) -> Self {
        let output = Rect::new(0.0, 0.0, width.max(1.0), height.max(1.0));
        let m = cfg.display.safe_area_margin.clamp(0.0, 0.2);
        let inset = output.inset(output.h * m, output.w * m, output.h * m, output.w * m);
        let safe = match cfg.display.aspect {
            Aspect::Wide => inset.fit_aspect(16.0, 9.0),
            Aspect::Standard => inset.fit_aspect(4.0, 3.0),
            Aspect::Native => inset,
        };

        let g = &cfg.grid;
        let area = safe.inset(g.margin.top, g.margin.right, g.margin.bottom, g.margin.left);
        let (aw, ah) = parse_aspect(&g.tile_aspect).unwrap_or((16, 9));
        let ratio = f64::from(aw) / f64::from(ah);
        let cols = g.columns.max(1);
        let rows = g.rows.max(1);
        let gap = g.gap.max(0.0);
        let cell_w = (area.w - gap * f64::from(cols - 1)) / f64::from(cols);
        let cell_h = (area.h - gap * f64::from(rows - 1)) / f64::from(rows);
        let tile_w = cell_w.min(cell_h * ratio).max(0.0);
        let tile_h = tile_w / ratio;
        let block_w = tile_w * f64::from(cols) + gap * f64::from(cols - 1);
        let block_h = tile_h * f64::from(rows) + gap * f64::from(rows - 1);
        let block = Rect::new(area.x + (area.w - block_w) / 2.0, area.y + (area.h - block_h) / 2.0, block_w, block_h);

        // Corner buttons sit in the band under the grid, aligned with its edges.
        let size = g.corner_buttons.size.max(0.0);
        let band_center = (block.bottom() + safe.bottom()) / 2.0;
        let button_y = (band_center - size / 2.0).min(safe.bottom() - size).max(block.bottom());
        let (corner_left, corner_right) = if g.corner_buttons.enabled && size > 0.0 {
            (
                Some(Rect::new(block.x, button_y, size, size)),
                Some(Rect::new(block.right() - size, button_y, size, size)),
            )
        } else {
            (None, None)
        };

        let side = (block.x - safe.x).max(0.0);
        let arrow_w = (side * 0.5).clamp(16.0, 48.0);
        let arrow_h = arrow_w * 2.0;
        let arrow_y = block.y + (block.h - arrow_h) / 2.0;
        let (arrow_prev, arrow_next) = if g.page_arrows {
            (
                Some(Rect::new(safe.x + ((side - arrow_w) / 2.0).max(0.0), arrow_y, arrow_w, arrow_h)),
                Some(Rect::new(safe.right() - ((side - arrow_w) / 2.0).max(0.0) - arrow_w, arrow_y, arrow_w, arrow_h)),
            )
        } else {
            (None, None)
        };

        let focus_rect = if cfg.focus.letterbox { safe } else { output };
        let o = &cfg.windows.overlay;
        let overlay_rect = Rect::new(
            focus_rect.x + focus_rect.w * (1.0 - o.width) / 2.0,
            focus_rect.y + focus_rect.h * (1.0 - o.height) / 2.0,
            focus_rect.w * o.width,
            focus_rect.h * o.height,
        );
        let back_button = cfg
            .focus
            .back_button
            .then(|| place(focus_rect, &cfg.focus.back_button_placement, BACK_BUTTON, BACK_BUTTON));

        // The preview card: a large tile-shaped card, buttons underneath.
        let card_w = (safe.w * 0.62).min((safe.h * 0.62) * ratio);
        let card_h = card_w / ratio;
        let button_h = (safe.h * 0.085).clamp(40.0, 84.0);
        let total_h = card_h + button_h * 1.6;
        let card_y = safe.y + (safe.h - total_h) / 2.0;
        let preview_rect = Rect::new(safe.x + (safe.w - card_w) / 2.0, card_y, card_w, card_h);
        let button_w = card_w * 0.34;
        let button_y = preview_rect.bottom() + button_h * 0.6;
        let preview_menu = Rect::new(preview_rect.x + card_w * 0.08, button_y, button_w, button_h);
        let preview_start = Rect::new(preview_rect.right() - card_w * 0.08 - button_w, button_y, button_w, button_h);
        Self {
            preview_rect,
            preview_menu,
            preview_start,
            output,
            safe,
            block,
            tile_w,
            tile_h,
            cols,
            rows,
            gap,
            page_stride: output.w,
            corner_left,
            corner_right,
            arrow_prev,
            arrow_next,
            dots_y: block.bottom() + ((safe.bottom() - block.bottom()) * 0.12).clamp(6.0, 24.0),
            focus_rect,
            overlay_rect,
            back_button,
        }
    }

    pub fn slots(&self) -> u32 {
        self.cols * self.rows
    }

    /// Tile rectangle of `slot` on the visible page.
    pub fn slot_rect(&self, slot: u32) -> Rect {
        let col = slot % self.cols;
        let row = slot / self.cols;
        Rect::new(
            self.block.x + f64::from(col) * (self.tile_w + self.gap),
            self.block.y + f64::from(row) * (self.tile_h + self.gap),
            self.tile_w,
            self.tile_h,
        )
    }

    /// Tile rectangle of `slot` on `page` while the grid is scrolled to
    /// page `scroll` (fractional during page flips).
    pub fn tile_rect(&self, page: u32, slot: u32, scroll: f64) -> Rect {
        self.slot_rect(slot).offset((f64::from(page) - scroll) * self.page_stride, 0.0)
    }

    /// Slot under a point on the visible page.
    pub fn slot_at(&self, p: Point) -> Option<u32> {
        (0..self.slots()).find(|s| self.slot_rect(*s).contains(p))
    }

    /// Page-dot rectangles for `pages` pages, centred under the grid.
    pub fn dots(&self, pages: u32) -> Vec<Rect> {
        let d = 10.0;
        let spacing = 18.0;
        let total = f64::from(pages) * d + f64::from(pages.saturating_sub(1)) * (spacing - d);
        let x0 = self.block.center().x - total / 2.0;
        (0..pages).map(|i| Rect::new(x0 + f64::from(i) * spacing, self.dots_y - d / 2.0, d, d)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_grid_on_1080p() {
        let cfg = Config::default();
        let l = Layout::compute(1920.0, 1080.0, &cfg);
        assert_eq!(l.safe, Rect::new(0.0, 0.0, 1920.0, 1080.0));
        assert_eq!(l.slots(), 12);
        // 16:9 tiles with exact gaps.
        assert!((l.tile_w / l.tile_h - 16.0 / 9.0).abs() < 1e-9);
        let a = l.slot_rect(0);
        let b = l.slot_rect(1);
        let c = l.slot_rect(4);
        assert!((b.x - a.right() - 18.0).abs() < 1e-9);
        assert!((c.y - a.bottom() - 18.0).abs() < 1e-9);
        // The block fits inside the margins.
        assert!(l.block.x >= 64.0 - 1e-9 && l.block.right() <= 1920.0 - 64.0 + 1e-9);
        assert!(l.block.y >= 48.0 - 1e-9 && l.block.bottom() <= 1080.0 - 150.0 + 1e-9);
        // Corner buttons sit below the grid, inside the safe area.
        let left = l.corner_left.unwrap();
        let right = l.corner_right.unwrap();
        assert!(left.y >= l.block.bottom() && left.bottom() <= l.safe.bottom());
        assert_eq!(left.x, l.block.x);
        assert!((right.right() - l.block.right()).abs() < 1e-9);
        assert!(l.arrow_prev.unwrap().right() <= l.block.x);
        assert!(l.arrow_next.unwrap().x >= l.block.right());
    }

    #[test]
    fn aspect_and_overscan() {
        let mut cfg = Config::default();
        cfg.display.aspect = Aspect::Standard;
        let l = Layout::compute(1920.0, 1080.0, &cfg);
        assert_eq!((l.safe.w, l.safe.h, l.safe.x), (1440.0, 1080.0, 240.0));
        cfg.display.aspect = Aspect::Native;
        cfg.display.safe_area_margin = 0.05;
        let l = Layout::compute(1000.0, 800.0, &cfg);
        assert_eq!(l.safe, Rect::new(50.0, 40.0, 900.0, 720.0));
    }

    #[test]
    fn pages_and_hits() {
        let cfg = Config::default();
        let l = Layout::compute(1920.0, 1080.0, &cfg);
        let r = l.tile_rect(1, 0, 0.0);
        assert_eq!(r.x, l.slot_rect(0).x + 1920.0);
        assert_eq!(l.tile_rect(1, 0, 1.0), l.slot_rect(0));
        assert_eq!(l.slot_at(l.slot_rect(5).center()), Some(5));
        assert_eq!(l.slot_at(Point::new(1.0, 1.0)), None);
        let dots = l.dots(3);
        assert_eq!(dots.len(), 3);
        assert!((dots[1].center().x - l.block.center().x).abs() < 1e-9);
    }

    #[test]
    fn custom_grid_shapes() {
        let mut cfg = Config::default();
        cfg.grid.columns = 5;
        cfg.grid.rows = 2;
        cfg.grid.tile_aspect = "4:3".into();
        let l = Layout::compute(1280.0, 800.0, &cfg);
        assert_eq!(l.slots(), 10);
        assert!((l.tile_w / l.tile_h - 4.0 / 3.0).abs() < 1e-9);
        assert!(l.slot_rect(9).right() <= l.safe.right());
    }

    #[test]
    fn placement() {
        let area = Rect::new(0.0, 0.0, 100.0, 100.0);
        let p = Placement { anchor: Anchor::BottomRight, offset_x: -5.0, offset_y: -5.0, output: "focused".into() };
        assert_eq!(place(area, &p, 10.0, 10.0), Rect::new(85.0, 85.0, 10.0, 10.0));
    }
}
