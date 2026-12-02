//! Pointer hit testing and directional (keyboard/gamepad) navigation.

use crate::geom::{Point, Rect};
use crate::layout::Layout;
use serde::Serialize;

/// Something on screen that can be hovered, selected or activated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    Tile {
        page: u32,
        slot: u32,
    },
    CornerLeft,
    CornerRight,
    PagePrev,
    PageNext,
    /// The focus-mode back button.
    Back,
    /// The preview card's buttons.
    PreviewStart,
    PreviewMenu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

fn in_circle(r: &Rect, p: Point) -> bool {
    let c = r.center();
    let (dx, dy) = (p.x - c.x, p.y - c.y);
    dx * dx + dy * dy <= (r.w / 2.0) * (r.w / 2.0)
}

/// What is under the pointer on the grid view showing `page`.
pub fn hit_grid(l: &Layout, p: Point, page: u32, pages: u32) -> Option<Target> {
    if l.corner_left.is_some_and(|r| in_circle(&r, p)) {
        return Some(Target::CornerLeft);
    }
    if l.corner_right.is_some_and(|r| in_circle(&r, p)) {
        return Some(Target::CornerRight);
    }
    if pages > 1 {
        if l.arrow_prev.is_some_and(|r| r.contains(p)) {
            return Some(Target::PagePrev);
        }
        if l.arrow_next.is_some_and(|r| r.contains(p)) {
            return Some(Target::PageNext);
        }
    }
    l.slot_at(p).map(|slot| Target::Tile { page, slot })
}

/// What is under the pointer on a preview card.
pub fn hit_preview(l: &Layout, p: Point) -> Option<Target> {
    if l.preview_start.contains(p) {
        Some(Target::PreviewStart)
    } else if l.preview_menu.contains(p) {
        Some(Target::PreviewMenu)
    } else {
        None
    }
}

/// What is under the pointer in focus mode (only the back button is ours).
pub fn hit_focus(l: &Layout, p: Point) -> Option<Target> {
    l.back_button.filter(|r| in_circle(r, p)).map(|_| Target::Back)
}

/// Move a selection one step. Moving past the left/right edge flips pages
/// (wrapping when `wrap`), moving down from the bottom row reaches the
/// corner buttons.
pub fn step(l: &Layout, from: Option<Target>, dir: Dir, page: u32, pages: u32, wrap: bool) -> Target {
    let cols = l.cols;
    let rows = l.rows;
    let pages = pages.max(1);
    let corners = l.corner_left.is_some();
    let Some(from) = from else { return Target::Tile { page, slot: 0 } };
    match from {
        Target::Tile { page: p, slot } => {
            let (col, row) = (slot % cols, slot / cols);
            match dir {
                Dir::Left if col > 0 => Target::Tile { page: p, slot: slot - 1 },
                Dir::Left if p > 0 => Target::Tile { page: p - 1, slot: row * cols + cols - 1 },
                Dir::Left if wrap && pages > 1 => Target::Tile { page: pages - 1, slot: row * cols + cols - 1 },
                Dir::Right if col + 1 < cols => Target::Tile { page: p, slot: slot + 1 },
                Dir::Right if p + 1 < pages => Target::Tile { page: p + 1, slot: row * cols },
                Dir::Right if wrap && pages > 1 => Target::Tile { page: 0, slot: row * cols },
                Dir::Up if row > 0 => Target::Tile { page: p, slot: slot - cols },
                Dir::Down if row + 1 < rows => Target::Tile { page: p, slot: slot + cols },
                Dir::Down if corners => {
                    if col < cols.div_ceil(2) && cols > 1 || cols == 1 {
                        Target::CornerLeft
                    } else {
                        Target::CornerRight
                    }
                }
                _ => from,
            }
        }
        Target::CornerLeft => match dir {
            Dir::Right => Target::CornerRight,
            Dir::Up => Target::Tile { page, slot: (rows - 1) * cols },
            _ => from,
        },
        Target::CornerRight => match dir {
            Dir::Left => Target::CornerLeft,
            Dir::Up => Target::Tile { page, slot: rows * cols - 1 },
            _ => from,
        },
        Target::PagePrev | Target::PageNext | Target::Back => Target::Tile { page, slot: 0 },
        Target::PreviewStart | Target::PreviewMenu => match dir {
            Dir::Left => Target::PreviewMenu,
            Dir::Right => Target::PreviewStart,
            _ => from,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neontv_config::Config;

    fn layout() -> Layout {
        Layout::compute(1920.0, 1080.0, &Config::default())
    }

    #[test]
    fn hits() {
        let l = layout();
        assert_eq!(hit_grid(&l, l.slot_rect(7).center(), 2, 3), Some(Target::Tile { page: 2, slot: 7 }));
        assert_eq!(hit_grid(&l, l.corner_left.unwrap().center(), 0, 1), Some(Target::CornerLeft));
        assert_eq!(hit_grid(&l, l.corner_right.unwrap().center(), 0, 1), Some(Target::CornerRight));
        // The corner of a corner button's bounding box is outside the circle.
        let c = l.corner_left.unwrap();
        assert_eq!(hit_grid(&l, Point::new(c.x + 1.0, c.y + 1.0), 0, 1), None);
        // Arrows only exist with more than one page.
        let arrow = l.arrow_next.unwrap().center();
        assert_eq!(hit_grid(&l, arrow, 0, 1), None);
        assert_eq!(hit_grid(&l, arrow, 0, 2), Some(Target::PageNext));
        assert_eq!(hit_focus(&l, l.back_button.unwrap().center()), Some(Target::Back));
    }

    #[test]
    fn stepping() {
        let l = layout();
        let t = |page, slot| Target::Tile { page, slot };
        assert_eq!(step(&l, None, Dir::Right, 0, 1, true), t(0, 0));
        assert_eq!(step(&l, Some(t(0, 0)), Dir::Right, 0, 1, true), t(0, 1));
        assert_eq!(step(&l, Some(t(0, 0)), Dir::Up, 0, 1, true), t(0, 0));
        assert_eq!(step(&l, Some(t(0, 3)), Dir::Right, 0, 2, false), t(1, 0));
        assert_eq!(step(&l, Some(t(1, 4)), Dir::Left, 1, 2, false), t(0, 7));
        assert_eq!(step(&l, Some(t(0, 4)), Dir::Left, 0, 2, true), t(1, 7));
        assert_eq!(step(&l, Some(t(0, 4)), Dir::Left, 0, 2, false), t(0, 4));
        assert_eq!(step(&l, Some(t(0, 3)), Dir::Right, 0, 1, true), t(0, 3), "one page: no wrap target");
        assert_eq!(step(&l, Some(t(0, 9)), Dir::Down, 0, 1, true), Target::CornerLeft);
        assert_eq!(step(&l, Some(t(0, 10)), Dir::Down, 0, 1, true), Target::CornerRight);
        assert_eq!(step(&l, Some(Target::CornerLeft), Dir::Right, 0, 1, true), Target::CornerRight);
        assert_eq!(step(&l, Some(Target::CornerRight), Dir::Up, 0, 1, true), t(0, 11));
    }
}
