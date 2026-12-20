//! Physical window bounds and logical content widths must agree throughout hover.
use crate::win::{DockSlot, PxRect};

pub const BASE_H: f32 = 48.0;
pub const PAD_X: f32 = 10.0;
pub const COVER: f32 = 28.0;
pub const COVER_GAP: f32 = 8.0;
pub const BTN: f32 = 22.0;
pub const BTN_GAP: f32 = 2.0;
pub const CONTROLS_W: f32 = 6.0 + 3.0 * BTN + 2.0 * BTN_GAP;
const CHROME: f32 = PAD_X * 2.0 + COVER + COVER_GAP;
const TEXT_MIN: f32 = 110.0;
const TEXT_IDEAL: f32 = 216.0;
pub const MAX_UNITS: f32 = CHROME + TEXT_IDEAL + CONTROLS_W;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub window: PxRect,
    pub shape_width: i32,
    pub text_width: f32,
    pub cover_space: f32,
    pub pill_width: f32,
}

impl Layout {
    pub fn fit(slot: DockSlot, hover: f32) -> Option<Self> {
        let DockSlot::Ready { left, right } = slot else { return None };
        Self::in_gap(left, hover, false).or_else(|| Self::in_gap(right?, hover, true))
    }

    fn in_gap(gap: PxRect, hover: f32, align_right: bool) -> Option<Self> {
        let scale = gap.height() as f32 / BASE_H;
        let available = gap.width() as f32 / scale;
        if scale <= 0.0 || available < CHROME + TEXT_MIN {
            return None;
        }
        let units = available.min(MAX_UNITS);
        let max_width = (units * scale).round() as i32;
        let x = if align_right { gap.right - max_width } else { gap.left };
        let controls = CONTROLS_W * hover.clamp(0.0, 1.0);
        // Expand into free space first. In tight gaps reclaim space from the text,
        // then the artwork, so all three buttons stay inside the window region.
        let pill_width = (CHROME + TEXT_IDEAL + controls).min(units);
        let content = pill_width - 2.0 * PAD_X - controls;
        let cover_space = (content - 70.0).clamp(0.0, COVER + COVER_GAP);
        Some(Self {
            window: PxRect { left: x, right: x + max_width, ..gap },
            shape_width: (pill_width * scale).round() as i32,
            text_width: content - cover_space,
            cover_space,
            pill_width,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gap(width: i32, height: i32) -> PxRect {
        PxRect { left: 10, right: 10 + width, top: 0, bottom: height }
    }

    #[test]
    fn prefers_left_then_uses_right_or_hides() {
        let right = Some(gap(500, 48));
        let wide = DockSlot::Ready { left: gap(280, 48), right };
        assert_eq!(Layout::fit(wide, 0.0).unwrap().window.left, 10);
        let tight = DockSlot::Ready { left: gap(80, 50), right };
        assert_eq!(Layout::fit(tight, 0.0).unwrap().window.right, 510);
        assert!(Layout::fit(DockSlot::Ready { left: gap(80, 50), right: None }, 0.0).is_none());
        assert!(Layout::fit(DockSlot::PanelOpen, 1.0).is_none());
        assert!(Layout::fit(DockSlot::Hidden, 1.0).is_none());
    }

    #[test]
    fn hover_fits_at_fractional_dpi_without_resizing_the_window() {
        for height in [36, 48, 50, 60, 72, 96] {
            for width in 100..=700 {
                let left = gap(width, height);
                let slot = DockSlot::Ready { left, right: None };
                let Some(rest) = Layout::fit(slot, 0.0) else { continue };
                for hover in [0.0, 0.25, 0.5, 0.75, 1.0] {
                    let l = Layout::fit(slot, hover).unwrap();
                    assert_eq!(l.window, rest.window);
                    assert!(l.shape_width <= l.window.width() && l.window.right <= left.right);
                    assert!(l.text_width >= 69.99);
                    let used = 2.0 * PAD_X + l.cover_space + l.text_width + CONTROLS_W * hover;
                    assert!((used - l.pill_width).abs() < 0.01);
                }
            }
        }
    }
}
