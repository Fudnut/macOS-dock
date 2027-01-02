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

    const fn inflate(&self, by: i32) -> Self {
        Self::new(
            self.left - by,
            self.top - by,
            self.right + by,
            self.bottom + by,
        )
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
const fn edge_axes(rect: Rect, edge: DockEdge) -> Rect {
    match edge {
        DockEdge::Bottom => rect,
        DockEdge::Top => Rect::new(rect.left, -rect.bottom, rect.right, -rect.top),
        DockEdge::Right => Rect::new(rect.top, rect.left, rect.bottom, rect.right),
        DockEdge::Left => Rect::new(rect.top, -rect.right, rect.bottom, -rect.left),
    }
}

/// Exact inverse of [`edge_axes`]: maps canonical bottom-edge coordinates back to screen coordinates.
const fn edge_axes_back(rect: Rect, edge: DockEdge) -> Rect {
    match edge {
        DockEdge::Left => Rect::new(-rect.bottom, rect.left, -rect.top, rect.right),
        _ => edge_axes(rect, edge),
    }
}

/// Round half up for consistent DPI scaling.
fn px(logical: f32, scale: f32) -> i32 {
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
    /// Slide offset in `[0.0, 1.0]` for auto-hide (0.0 = fully visible, 1.0 = fully hidden off-edge).
    pub hide_progress: f32,
}

/// Thickness of the main glass pill perpendicular to the dock edge (logical px).
fn pill_thickness(icon_size: f32) -> f32 {
    icon_size + 16.0
}

/// Thickness of the side islands perpendicular to the dock edge (logical px).
fn side_pill_thickness(icon_size: f32, edge: DockEdge) -> f32 {
    if edge.is_vertical() {
        // Keep vertical side islands wide enough to display compact clock/tray cleanly.
        (icon_size + 22.0).max(66.0)
    } else {
        (icon_size + 10.0).clamp(48.0, 64.0)
    }
}

const OUTER_MARGIN_L: f32 = 12.0;

fn islands_canon_rects(
    p: &LayoutParams,
    s: f32,
    mon: Rect,
    max_span: i32,
    pill_bottom: i32,
    main_thick_px: i32,
    side_thick_px: i32,
) -> (Option<Rect>, Rect, Option<Rect>) {
    let outer_margin_px = px(OUTER_MARGIN_L, s);
    let min_island_gap_px = px(10.0, s);

    let x0 = mon.left + outer_margin_px;
    let x1 = mon.right - outer_margin_px;
    let side = |left: i32, right: i32| {
        (right > left).then(|| Rect::new(left, pill_bottom - side_thick_px, right, pill_bottom))
    };
    let left_canon = side(x0, x0 + px(p.left_len, s).min(max_span / 3));
    let right_canon = side(x1 - px(p.right_len, s).min(max_span / 2), x1);

    let avail_left = left_canon.map_or(x0, |r| r.right + min_island_gap_px);
    let avail_right = right_canon.map_or(x1, |r| r.left - min_island_gap_px);
    let avail_mid = (avail_right - avail_left).max(80);
    let mid_w = px(p.middle_len, s).min(avail_mid);

    // Center middle island on the monitor if it fits between side islands; otherwise center in available room.
    let ideal_left = mon.left + (mon.width() - mid_w) / 2;
    let mid_left = if ideal_left >= avail_left && ideal_left + mid_w <= avail_right {
        ideal_left
    } else {
        avail_left + (avail_mid - mid_w) / 2
    };
    let mid_canon = Rect::new(
        mid_left,
        pill_bottom - main_thick_px,
        mid_left + mid_w,
        pill_bottom,
    );

    (left_canon, mid_canon, right_canon)
}

/// Computes the outer overlay window rectangle and pill rectangles in window-local coordinates.
pub fn compute_surface_layout(p: &LayoutParams) -> DockSurfaceLayout {
    let s = p.scale.max(0.5);
    let mon = edge_axes(p.monitor, p.edge);
    let mon_len = mon.width();

    let edge_gap_px = px(p.edge_gap, s);
    let main_thick_px = px(pill_thickness(p.icon_size), s);
    let side_thick_px = px(side_pill_thickness(p.icon_size, p.edge), s);
    let pill_thick_px = match p.style {
        DockStyle::Unified => main_thick_px,
        DockStyle::Islands => main_thick_px.max(side_thick_px),
    };

    // Extra inward space so magnified + lifted icons pop boldly out of the pill + hover caption fits cleanly.
    let mag_extra_l = (p.icon_size * (p.peak_factor - 1.0)).max(0.0) + 14.0;
    let caption_extra_l = 42.0;
    let headroom_px = px(mag_extra_l + caption_extra_l + 14.0, s);

    // Reserved AppBar thickness = pill thickness + 2 * edge_gap (symmetrical gap above & below pill).
    let reserved_thickness = pill_thick_px + edge_gap_px * 2;

    // Outer window spans the full edge length so 3 floating islands or expanding unified pill never clip.
    // Its thickness = edge_gap + max(main_thick, side_thick) + headroom.
    let win_thick = edge_gap_px + main_thick_px.max(side_thick_px) + headroom_px;
    let slide_px = ((pill_thick_px + edge_gap_px + 12) as f32 * p.hide_progress.clamp(0.0, 1.0))
        .round() as i32;

    // Canonical bottom-edge window rect (bottom sits at mon.bottom + slide_px so sliding moves off-edge).
    let win_canon = Rect::new(
        mon.left,
        mon.bottom - win_thick + slide_px,
        mon.right,
        mon.bottom + slide_px,
    );
    let window_rect = edge_axes_back(win_canon, p.edge);

    // Compute pill rects in canonical space first, then transform into screen and window-local coordinates.
    let outer_margin_px = px(OUTER_MARGIN_L, s);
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

    let (left_canon, mid_canon, right_canon) = match p.style {
        DockStyle::Unified => {
            let sep_l = 14.0;
            let total_l = [p.left_len, p.right_len]
                .into_iter()
                .filter(|len| *len > 0.0)
                .fold(p.middle_len, |total, len| total + len + sep_l);
            let pill_len = px(total_l, s).min(max_span);
            let left = mon.left + (mon_len - pill_len) / 2;
            let canon = Rect::new(
                left,
                pill_bottom - main_thick_px,
                left + pill_len,
                pill_bottom,
            );
            (None, canon, None)
        }
        DockStyle::Islands => islands_canon_rects(
            p,
            s,
            mon,
            max_span,
            pill_bottom,
            main_thick_px,
            side_thick_px,
        ),
    };

    DockSurfaceLayout {
        window_rect,
        reserved_thickness,
        left_pill: left_canon.map(to_local),
        middle_pill: to_local(mid_canon),
        right_pill: right_canon.map(to_local),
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
    let (w, h) = if edge.is_vertical() {
        (popup_h, popup_w)
    } else {
        (popup_w, popup_h)
    };
    let anchor = edge_axes(anchor_screen, edge);
    let bounds = edge_axes(monitor, edge).inflate(-8);
    let x = (anchor.left + (anchor.width() - w) / 2)
        .clamp(bounds.left, (bounds.right - w).max(bounds.left));
    let y = (anchor.top - gap - h).clamp(bounds.top, (bounds.bottom - h).max(bounds.top));
    edge_axes_back(Rect::from_xywh(x, y, w, h), edge)
}

fn point_in_triangle(p: (i64, i64), a: (i64, i64), b: (i64, i64), c: (i64, i64)) -> bool {
    let cross =
        |u: (i64, i64), v: (i64, i64)| (p.0 - v.0) * (u.1 - v.1) - (u.0 - v.0) * (p.1 - v.1);
    let sides = [cross(a, b), cross(b, c), cross(c, a)];
    sides.iter().all(|d| *d >= 0) || sides.iter().all(|d| *d <= 0)
}

/// Returns `true` if screen point `(x, y)` lies inside the preview popup (with halo),
/// over the anchored dock icon, inside the direct gap bridge, or inside the diagonal
/// aiming triangle from the anchor icon to the popup's full span.
///
/// This prevents multi-window hover previews from disappearing when the user moves
/// slowly across the gap or diagonally toward the leftmost/rightmost preview card.
pub fn point_in_preview_corridor(
    anchor: Rect,
    popup: Rect,
    edge: DockEdge,
    x: i32,
    y: i32,
) -> bool {
    let anchor = edge_axes(anchor, edge);
    let popup = edge_axes(popup, edge);
    let point = edge_axes(Rect::from_xywh(x, y, 1, 1), edge);
    let (x, y) = (point.left, point.top);
    let popup_halo = popup.inflate(14);
    let bridge = Rect::new(
        anchor.left - 8,
        popup_halo.top,
        anchor.right + 8,
        anchor.bottom + 8,
    );
    let corner = |x: i32, y: i32| (i64::from(x), i64::from(y));

    popup_halo.contains(x, y)
        || bridge.contains(x, y)
        || point_in_triangle(
            corner(x, y),
            corner((anchor.left + anchor.right) / 2, anchor.bottom),
            corner(popup.left - 24, popup.bottom),
            corner(popup.right + 24, popup.bottom),
        )
}

pub const fn at_dock_edge(monitor: Rect, edge: DockEdge, x: i32, y: i32) -> bool {
    let point = edge_axes(Rect::from_xywh(x, y, 1, 1), edge);
    monitor.contains(x, y) && point.top >= edge_axes(monitor, edge).bottom - 4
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
                hide_progress: 0.0,
            });
            assert!(layout.left_pill.is_none());
            assert!(layout.right_pill.is_none());
            let pill = layout
                .middle_pill
                .to_screen_rect(layout.window_rect.left, layout.window_rect.top);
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
                hide_progress: 0.0,
            });
            let left = layout.left_pill.expect("left island");
            let mid = layout.middle_pill;
            let right = layout.right_pill.expect("right island");
            if !edge.is_vertical() {
                assert!(left.right() < mid.x, "{edge:?}: left overlaps middle");
                assert!(mid.right() < right.x, "{edge:?}: middle overlaps right");
            } else {
                assert!(
                    left.bottom() < mid.y,
                    "{edge:?}: top island overlaps middle"
                );
                assert!(
                    mid.bottom() < right.y,
                    "{edge:?}: middle overlaps bottom island"
                );
            }
        }
    }

    #[test]
    fn side_islands_are_reserved_and_hide_completely_on_vertical_edges() {
        let mon = Rect::new(0, 0, 1920, 1080);
        let layout = |hide_progress| {
            compute_surface_layout(&LayoutParams {
                monitor: mon,
                scale: 1.0,
                edge: DockEdge::Left,
                style: DockStyle::Islands,
                icon_size: 32.0,
                peak_factor: 1.55,
                edge_gap: 6.0,
                left_len: 96.0,
                middle_len: 300.0,
                right_len: 200.0,
                hide_progress,
            })
        };
        let island_right = |l: &DockSurfaceLayout| {
            let island = l.left_pill.expect("left island");
            island
                .to_screen_rect(l.window_rect.left, l.window_rect.top)
                .right
        };
        let shown = layout(0.0);
        assert!(shown.reserved_thickness >= island_right(&shown));
        assert!(island_right(&layout(1.0)) <= mon.left);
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

    #[test]
    fn preview_corridor_covers_gap_and_diagonal_path_on_all_edges() {
        let mon = Rect::new(0, 0, 1920, 1080);

        // Top edge with wide 4-card multi-window preview (e.g. File Explorer / PowerShell)
        let top_anchor = Rect::new(920, 8, 990, 90);
        let top_popup = place_popup_inward(top_anchor, 900, 180, 10, DockEdge::Top, mon);
        // Inside gap directly below icon
        assert!(point_in_preview_corridor(
            top_anchor,
            top_popup,
            DockEdge::Top,
            955,
            95
        ));
        // Moving diagonally down-left toward Card #1 (outside anchor X, above popup top)
        assert!(point_in_preview_corridor(
            top_anchor,
            top_popup,
            DockEdge::Top,
            740,
            85
        ));
        // Moving diagonally down-right toward Card #4
        assert!(point_in_preview_corridor(
            top_anchor,
            top_popup,
            DockEdge::Top,
            1180,
            85
        ));
        // Inside popup itself
        assert!(point_in_preview_corridor(
            top_anchor,
            top_popup,
            DockEdge::Top,
            600,
            180
        ));
        // Far away from both dock and popup
        assert!(!point_in_preview_corridor(
            top_anchor,
            top_popup,
            DockEdge::Top,
            100,
            600
        ));

        // Bottom edge diagonal path upward
        let bot_anchor = Rect::new(920, 990, 990, 1072);
        let bot_popup = place_popup_inward(bot_anchor, 900, 180, 10, DockEdge::Bottom, mon);
        assert!(point_in_preview_corridor(
            bot_anchor,
            bot_popup,
            DockEdge::Bottom,
            740,
            995
        ));
        assert!(!point_in_preview_corridor(
            bot_anchor,
            bot_popup,
            DockEdge::Bottom,
            100,
            400
        ));

        // Left & Right edges
        let left_anchor = Rect::new(8, 500, 90, 570);
        let left_popup = place_popup_inward(left_anchor, 240, 400, 10, DockEdge::Left, mon);
        assert!(point_in_preview_corridor(
            left_anchor,
            left_popup,
            DockEdge::Left,
            95,
            535
        ));
        assert!(!point_in_preview_corridor(
            left_anchor,
            left_popup,
            DockEdge::Left,
            900,
            535
        ));

        let right_anchor = Rect::new(1830, 500, 1912, 570);
        let right_popup = place_popup_inward(right_anchor, 240, 400, 10, DockEdge::Right, mon);
        assert!(point_in_preview_corridor(
            right_anchor,
            right_popup,
            DockEdge::Right,
            1825,
            535
        ));
        assert!(!point_in_preview_corridor(
            right_anchor,
            right_popup,
            DockEdge::Right,
            900,
            535
        ));
    }

    #[test]
    fn dock_edge_excludes_the_neighbour_monitor() {
        let mon = Rect::new(0, 0, 1920, 1080);
        assert!(at_dock_edge(mon, DockEdge::Right, 1918, 500));
        assert!(!at_dock_edge(mon, DockEdge::Right, 1900, 500));
        assert!(!at_dock_edge(mon, DockEdge::Right, 2500, 500));
        assert!(at_dock_edge(mon, DockEdge::Left, 0, 500));
        assert!(!at_dock_edge(mon, DockEdge::Left, -300, 500));
    }
}
