//! 4-edge geometry (Bottom, Top, Left, Right) for both Unified Single Pill and 3 Floating Islands.
//!
//! All layout math is computed in a canonical "bottom-edge" logical coordinate system
//! (along-edge = X, inward from screen edge = -Y) and transformed to/from real screen coordinates
//! via [`edge_axes`] and [`edge_axes_back`]. That guarantees symmetric, pixel-exact placement on
//! Bottom, Top, Left, and Right edges.

use serde::{Deserialize, Serialize};

use crate::config::DockStyle;

/// Screen edge where the dock is anchored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockEdge {
    #[default]
    Bottom,
    Top,
    Left,
    Right,
}

impl DockEdge {
    pub const ALL: [DockEdge; 4] = [
        DockEdge::Bottom,
        DockEdge::Top,
        DockEdge::Left,
        DockEdge::Right,
    ];

    pub const fn is_vertical(self) -> bool {
        matches!(self, DockEdge::Left | DockEdge::Right)
    }

    pub const fn is_horizontal(self) -> bool {
        !self.is_vertical()
    }

    pub const fn label(self) -> &'static str {
        match self {
            DockEdge::Bottom => "Bottom",
            DockEdge::Top => "Top",
            DockEdge::Left => "Left",
            DockEdge::Right => "Right",
        }
    }

    /// Win32 `ABE_*` AppBar edge constant.
    pub const fn appbar_edge(self) -> u32 {
        match self {
            DockEdge::Left => 0,   // ABE_LEFT
            DockEdge::Top => 1,    // ABE_TOP
            DockEdge::Right => 2,  // ABE_RIGHT
            DockEdge::Bottom => 3, // ABE_BOTTOM
        }
    }
}

/// Device-pixel rectangle (`right` and `bottom` exclusive, matching Win32 `RECT`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub const fn from_xywh(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }

    pub const fn width(&self) -> i32 {
        self.right - self.left
    }

    pub const fn height(&self) -> i32 {
        self.bottom - self.top
    }

    pub const fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    pub const fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub const fn translate(&self, dx: i32, dy: i32) -> Self {
        Self {
            left: self.left + dx,
            top: self.top + dy,
            right: self.right + dx,
            bottom: self.bottom + dy,
        }
    }

    pub const fn union(&self, other: &Self) -> Self {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return *self;
        }
        Self {
            left: if self.left < other.left { self.left } else { other.left },
            top: if self.top < other.top { self.top } else { other.top },
            right: if self.right > other.right { self.right } else { other.right },
            bottom: if self.bottom > other.bottom { self.bottom } else { other.bottom },
        }
    }
}

/// Floating-point rectangle in window-local device pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn center_x(&self) -> f32 {
        self.x + self.w * 0.5
    }

    pub fn center_y(&self) -> f32 {
        self.y + self.h * 0.5
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }

    pub fn to_screen_rect(&self, win_origin_x: i32, win_origin_y: i32) -> Rect {
        Rect::new(
            win_origin_x + self.x.round() as i32,
            win_origin_y + self.y.round() as i32,
            win_origin_x + (self.x + self.w).round() as i32,
            win_origin_y + (self.y + self.h).round() as i32,
        )
    }
}

/// Convert a screen-coordinate rectangle into canonical bottom-edge coordinates:
/// - `left..right` runs along the dock edge (increasing left-to-right on horizontal edges, top-to-bottom on vertical edges)
/// - `bottom` is the screen edge itself; moving *inward* into the desktop decreases `y`.
pub const fn edge_axes(rect: Rect, edge: DockEdge) -> Rect {
    match edge {
        DockEdge::Bottom => rect,
        DockEdge::Top => Rect::new(rect.left, -rect.bottom, rect.right, -rect.top),
        DockEdge::Right => Rect::new(rect.top, rect.left, rect.bottom, rect.right),
        DockEdge::Left => Rect::new(rect.top, -rect.right, rect.bottom, -rect.left),
    }
}

/// Exact inverse of [`edge_axes`]: maps canonical bottom-edge coordinates back to screen coordinates.
pub const fn edge_axes_back(rect: Rect, edge: DockEdge) -> Rect {
    match edge {
        DockEdge::Bottom => rect,
        DockEdge::Top => Rect::new(rect.left, -rect.bottom, rect.right, -rect.top),
        DockEdge::Right => Rect::new(rect.top, rect.left, rect.bottom, rect.right),
        DockEdge::Left => Rect::new(-rect.bottom, rect.left, -rect.top, rect.right),
    }
}

/// Round half up for consistent DPI scaling.
pub fn px(logical: f32, scale: f32) -> i32 {
    (logical * scale + 0.5).floor() as i32
}

/// Dimensions of the dock pill and outer overlay window on any edge.
#[derive(Clone, Debug, PartialEq)]
pub struct DockSurfaceLayout {
    /// Full screen rectangle of the dock window (includes headroom for magnified icons & tooltips).
    pub window_rect: Rect,
    /// Band thickness in device pixels to reserve with `SHAppBarMessage` (when `reserve_space` is true).
    pub reserved_thickness: i32,
    /// Left island pill rectangle in window-local device pixels (`None` in Unified mode or if hidden).
    pub left_pill: Option<RectF>,
    /// Middle (or unified) pill rectangle in window-local device pixels.
    pub middle_pill: RectF,
    /// Right island pill rectangle in window-local device pixels (`None` in Unified mode or if hidden).
    pub right_pill: Option<RectF>,
    /// Extra inward headroom in device pixels for magnified icons and hover captions.
    pub headroom_px: f32,
}

/// Inputs required to compute the dock window & glass pill geometry.
#[derive(Clone, Copy, Debug)]
pub struct LayoutParams {
    /// Monitor bounds in device pixels.
    pub monitor: Rect,
    /// Monitor DPI scale factor (`dpi / 96.0`).
    pub scale: f32,
    pub edge: DockEdge,
    pub style: DockStyle,
    /// Base logical icon size (e.g. 46.0).
    pub icon_size: f32,
    /// Peak magnification factor (e.g. 1.55).
    pub peak_factor: f32,
    /// Gap between glass pill and screen edge (logical px).
    pub edge_gap: f32,
    /// Desired logical length along the dock's long axis for the left section (0 if disabled).
    pub left_len: f32,
    /// Desired logical length along the dock's long axis for the middle (apps + places) section.
    pub middle_len: f32,
    /// Desired logical length along the dock's long axis for the right section (0 if disabled).
    pub right_len: f32,
    /// Maximum extra expansion along the long axis when icons magnify (logical px, each side).
    pub growth_pad: f32,
    /// Slide offset in `[0.0, 1.0]` for auto-hide (0.0 = fully visible, 1.0 = fully hidden off-edge).
    pub hide_progress: f32,
}

/// Thickness of the main glass pill perpendicular to the dock edge (logical px).
pub fn pill_thickness(icon_size: f32) -> f32 {
    icon_size + 16.0
}

/// Thickness of the side islands perpendicular to the dock edge (logical px).
pub fn side_pill_thickness(icon_size: f32, edge: DockEdge) -> f32 {
    if edge.is_vertical() {
        // Keep vertical side islands wide enough to display compact clock/tray cleanly.
        (icon_size + 22.0).max(66.0)
    } else {
        (icon_size + 10.0).clamp(48.0, 64.0)
    }
}

/// Computes the outer overlay window rectangle and pill rectangles in window-local coordinates.
pub fn compute_surface_layout(p: &LayoutParams) -> DockSurfaceLayout {
    let s = p.scale.max(0.5);
    let mon = edge_axes(p.monitor, p.edge);
    let mon_len = mon.width();

    let edge_gap_px = px(p.edge_gap, s);
    let main_thick_l = pill_thickness(p.icon_size);
    let side_thick_l = side_pill_thickness(p.icon_size, p.edge);
    let main_thick_px = px(main_thick_l, s);
    let side_thick_px = px(side_thick_l, s);

    // Extra inward space so magnified + lifted icons pop boldly out of the pill + hover caption fits cleanly.
    let mag_extra_l = (p.icon_size * (p.peak_factor - 1.0)).max(0.0) + 14.0;
    let caption_extra_l = 42.0;
    let headroom_px = px(mag_extra_l + caption_extra_l + 14.0, s);

    // Reserved AppBar thickness = pill thickness + 2 * edge_gap (symmetrical gap above & below pill).
    let reserved_thickness = main_thick_px + edge_gap_px * 2;

    // Outer window spans the full edge length so 3 floating islands or expanding unified pill never clip.
    // Its thickness = edge_gap + max(main_thick, side_thick) + headroom.
    let win_thick = edge_gap_px + main_thick_px.max(side_thick_px) + headroom_px;
    let slide_px = ((main_thick_px + edge_gap_px + 12) as f32 * p.hide_progress.clamp(0.0, 1.0)).round() as i32;

    // Canonical bottom-edge window rect (bottom sits at mon.bottom + slide_px so sliding moves off-edge).
    let win_canon = Rect::new(
        mon.left,
        mon.bottom - win_thick + slide_px,
        mon.right,
        mon.bottom + slide_px,
    );
    let window_rect = edge_axes_back(win_canon, p.edge);

    // Compute pill rects in canonical space first, then transform into screen and window-local coordinates.
    let outer_margin_px = px(12.0, s);
    let min_island_gap_px = px(10.0, s);
    let max_span = (mon_len - outer_margin_px * 2).max(120);

    let to_local = |canon: Rect| -> RectF {
        let screen = edge_axes_back(canon, p.edge);
        RectF::new(
            (screen.left - window_rect.left) as f32,
            (screen.top - window_rect.top) as f32,
            screen.width() as f32,
            screen.height() as f32,
        )
    };

    let pill_bottom = win_canon.bottom - edge_gap_px;

    match p.style {
        DockStyle::Unified => {
            let sep_l = 14.0;
            let mut total_l = p.middle_len;
            if p.left_len > 0.0 {
                total_l += p.left_len + sep_l;
            }
            if p.right_len > 0.0 {
                total_l += p.right_len + sep_l;
            }
            let pill_len = px(total_l, s).min(max_span);
            let left = mon.left + (mon_len - pill_len) / 2;
            let canon = Rect::new(left, pill_bottom - main_thick_px, left + pill_len, pill_bottom);
            DockSurfaceLayout {
                window_rect,
                reserved_thickness,
                left_pill: None,
                middle_pill: to_local(canon),
                right_pill: None,
                headroom_px: headroom_px as f32,
            }
        }
        DockStyle::Islands => {
            let left_w = if p.left_len > 0.0 {
                px(p.left_len, s).min(max_span / 3)
            } else {
                0
            };
            let right_w = if p.right_len > 0.0 {
                px(p.right_len, s).min(max_span / 3)
            } else {
                0
            };

            let left_canon = if left_w > 0 {
                let x0 = mon.left + outer_margin_px;
                Some(Rect::new(x0, pill_bottom - side_thick_px, x0 + left_w, pill_bottom))
            } else {
                None
            };
            let right_canon = if right_w > 0 {
                let x1 = mon.right - outer_margin_px;
                Some(Rect::new(x1 - right_w, pill_bottom - side_thick_px, x1, pill_bottom))
            } else {
                None
            };

            let avail_left = left_canon.map_or(mon.left + outer_margin_px, |r| r.right + min_island_gap_px);
            let avail_right = right_canon.map_or(mon.right - outer_margin_px, |r| r.left - min_island_gap_px);
            let avail_mid = (avail_right - avail_left).max(80);
            let mid_w = px(p.middle_len, s).min(avail_mid);

            // Center middle island on the monitor if it fits between side islands; otherwise center in available room.
            let ideal_left = mon.left + (mon_len - mid_w) / 2;
            let mid_left = if ideal_left >= avail_left && ideal_left + mid_w <= avail_right {
                ideal_left
            } else {
                avail_left + (avail_mid - mid_w) / 2
            };
            let mid_canon = Rect::new(mid_left, pill_bottom - main_thick_px, mid_left + mid_w, pill_bottom);

            DockSurfaceLayout {
                window_rect,
                reserved_thickness,
                left_pill: left_canon.map(to_local),
                middle_pill: to_local(mid_canon),
                right_pill: right_canon.map(to_local),
                headroom_px: headroom_px as f32,
            }
        }
    }
}

/// Computes the screen-space position of an auxiliary popup (hover preview, tray overflow, caption)
/// anchored to an item rect on any of the 4 dock edges, clamped within the monitor bounds.
pub fn place_popup_inward(
    anchor_screen: Rect,
    popup_w: i32,
    popup_h: i32,
    gap: i32,
    edge: DockEdge,
    monitor: Rect,
) -> Rect {
    let (mut x, mut y) = match edge {
        DockEdge::Bottom => (
            anchor_screen.left + (anchor_screen.width() - popup_w) / 2,
            anchor_screen.top - gap - popup_h,
        ),
        DockEdge::Top => (
            anchor_screen.left + (anchor_screen.width() - popup_w) / 2,
            anchor_screen.bottom + gap,
        ),
        DockEdge::Left => (
            anchor_screen.right + gap,
            anchor_screen.top + (anchor_screen.height() - popup_h) / 2,
        ),
        DockEdge::Right => (
            anchor_screen.left - gap - popup_w,
            anchor_screen.top + (anchor_screen.height() - popup_h) / 2,
        ),
    };

    let pad = 8;
    x = x.clamp(monitor.left + pad, (monitor.right - pad - popup_w).max(monitor.left + pad));
    y = y.clamp(monitor.top + pad, (monitor.bottom - pad - popup_h).max(monitor.top + pad));
    Rect::from_xywh(x, y, popup_w, popup_h)
}

/// Returns the monitor work area remaining after reserving `thickness` pixels along `edge`.
pub fn monitor_less_band(monitor: Rect, thickness: i32, edge: DockEdge) -> Rect {
    let t = thickness.max(1);
    match edge {
        DockEdge::Bottom => Rect::new(monitor.left, monitor.top, monitor.right, (monitor.bottom - t).max(monitor.top + 1)),
        DockEdge::Top => Rect::new(monitor.left, (monitor.top + t).min(monitor.bottom - 1), monitor.right, monitor.bottom),
        DockEdge::Left => Rect::new((monitor.left + t).min(monitor.right - 1), monitor.top, monitor.right, monitor.bottom),
        DockEdge::Right => Rect::new(monitor.left, monitor.top, (monitor.right - t).max(monitor.left + 1), monitor.bottom),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_axes_roundtrips_all_four_edges() {
        let r = Rect::new(100, 200, 450, 320);
        for edge in DockEdge::ALL {
            let back = edge_axes_back(edge_axes(r, edge), edge);
            assert_eq!(back, r, "roundtrip failed for {edge:?}");
        }
    }

    #[test]
    fn unified_layout_places_pill_against_each_of_the_four_edges() {
        let mon = Rect::new(0, 0, 1920, 1080);
        for edge in DockEdge::ALL {
            let layout = compute_surface_layout(&LayoutParams {
                monitor: mon,
                scale: 1.0,
                edge,
                style: DockStyle::Unified,
                icon_size: 46.0,
                peak_factor: 1.55,
                edge_gap: 6.0,
                left_len: 80.0,
                middle_len: 400.0,
                right_len: 160.0,
                growth_pad: 40.0,
                hide_progress: 0.0,
            });
            assert!(layout.left_pill.is_none());
            assert!(layout.right_pill.is_none());
            let pill = layout.middle_pill.to_screen_rect(layout.window_rect.left, layout.window_rect.top);
            match edge {
                DockEdge::Bottom => {
                    assert_eq!(layout.window_rect.bottom, mon.bottom);
                    assert_eq!(pill.bottom, mon.bottom - 6);
                }
                DockEdge::Top => {
                    assert_eq!(layout.window_rect.top, mon.top);
                    assert_eq!(pill.top, mon.top + 6);
                }
                DockEdge::Left => {
                    assert_eq!(layout.window_rect.left, mon.left);
                    assert_eq!(pill.left, mon.left + 6);
                }
                DockEdge::Right => {
                    assert_eq!(layout.window_rect.right, mon.right);
                    assert_eq!(pill.right, mon.right - 6);
                }
            }
        }
    }

    #[test]
    fn islands_layout_produces_three_non_overlapping_pills_on_all_edges() {
        let mon = Rect::new(0, 0, 2560, 1440);
        for edge in DockEdge::ALL {
            let layout = compute_surface_layout(&LayoutParams {
                monitor: mon,
                scale: 1.25,
                edge,
                style: DockStyle::Islands,
                icon_size: 46.0,
                peak_factor: 1.55,
                edge_gap: 6.0,
                left_len: 96.0,
                middle_len: 480.0,
                right_len: 210.0,
                growth_pad: 40.0,
                hide_progress: 0.0,
            });
            let left = layout.left_pill.expect("left island");
            let mid = layout.middle_pill;
            let right = layout.right_pill.expect("right island");
            if edge.is_horizontal() {
                assert!(left.right() < mid.x, "{edge:?}: left overlaps middle");
                assert!(mid.right() < right.x, "{edge:?}: middle overlaps right");
            } else {
                assert!(left.bottom() < mid.y, "{edge:?}: top island overlaps middle");
                assert!(mid.bottom() < right.y, "{edge:?}: middle overlaps bottom island");
            }
        }
    }

    #[test]
    fn popups_open_inward_on_all_four_edges() {
        let mon = Rect::new(0, 0, 1920, 1080);
        let top_anchor = Rect::new(900, 6, 960, 70);
        let p_top = place_popup_inward(top_anchor, 220, 140, 10, DockEdge::Top, mon);
        assert_eq!(p_top.top, top_anchor.bottom + 10);

        let bot_anchor = Rect::new(900, 1010, 960, 1074);
        let p_bot = place_popup_inward(bot_anchor, 220, 140, 10, DockEdge::Bottom, mon);
        assert_eq!(p_bot.bottom, bot_anchor.top - 10);

        let left_anchor = Rect::new(6, 500, 70, 560);
        let p_left = place_popup_inward(left_anchor, 220, 140, 10, DockEdge::Left, mon);
        assert_eq!(p_left.left, left_anchor.right + 10);

        let right_anchor = Rect::new(1850, 500, 1914, 560);
        let p_right = place_popup_inward(right_anchor, 220, 140, 10, DockEdge::Right, mon);
        assert_eq!(p_right.right, right_anchor.left - 10);
    }
}
