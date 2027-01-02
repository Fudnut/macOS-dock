//! macOS-style raised-cosine bell magnification and critically-damped spring physics.

use serde::{Deserialize, Serialize};
use std::f32::consts::PI;

/// How strongly icons magnify under the cursor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MagnifyStrength {
    Off,
    Subtle,
    #[default]
    Full,
}

impl MagnifyStrength {
    pub const fn peak(self) -> f32 {
        match self {
            MagnifyStrength::Off => 1.0,
            MagnifyStrength::Subtle => 1.38,
            MagnifyStrength::Full => 1.80,
        }
    }

    /// Extra outward pop-out bulge (logical px) away from the screen edge at peak hover.
    pub const fn pop_lift(self) -> f32 {
        match self {
            MagnifyStrength::Off => 0.0,
            MagnifyStrength::Subtle => 5.0,
            MagnifyStrength::Full => 10.0,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            MagnifyStrength::Off => "Off",
            MagnifyStrength::Subtle => "Subtle (1.38x)",
            MagnifyStrength::Full => "Full (1.80x)",
        }
    }
}

/// Slot kind in the middle app/places strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotKind {
    Icon,
    Separator,
}

/// Reach of the magnification bell to each side, measured in icon slots.
pub const REACH_SLOTS: f32 = 3.0;
/// Base gap between adjacent slots (logical px).
pub const ICON_GAP: f32 = 8.0;
/// Separator thickness along the dock's long axis (logical px).
pub const SEPARATOR_THICKNESS: f32 = 10.0;
/// Inner padding at each end of the app strip (logical px).
pub const STRIP_PADDING: f32 = 12.0;

/// Raised-cosine bell: 1.0 at distance 0, smoothly 0.0 at `>= reach` with zero slope at both ends.
pub fn bell(distance: f32, reach: f32) -> f32 {
    if reach <= 0.0 {
        return 0.0;
    }
    let u = (distance.abs() / reach).min(1.0);
    0.5 * (1.0 + (PI * u).cos())
}

/// Magnification scale factor for an icon whose rest center is `distance` px from the pointer.
pub fn scale_factor(
    distance: f32,
    icon_size: f32,
    strength: MagnifyStrength,
    presence: f32,
) -> f32 {
    let reach = REACH_SLOTS * (icon_size + ICON_GAP);
    1.0 + (strength.peak() - 1.0) * presence.clamp(0.0, 1.0) * bell(distance, reach)
}

/// Outward pop-out bulge offset (logical px) for an icon whose rest center is `distance` px from pointer.
pub fn lift_offset(distance: f32, icon_size: f32, strength: MagnifyStrength, presence: f32) -> f32 {
    let reach = REACH_SLOTS * (icon_size + ICON_GAP);
    strength.pop_lift() * presence.clamp(0.0, 1.0) * bell(distance, reach)
}

/// Computes the rest positions (offset from strip start, extent) for each slot.
pub fn rest_spans(
    slots: &[SlotKind],
    icon_size: f32,
    max_total_len: Option<f32>,
) -> (Vec<(f32, f32)>, f32) {
    let sizes = slots
        .iter()
        .map(|kind| match kind {
            SlotKind::Icon => icon_size,
            SlotKind::Separator => SEPARATOR_THICKNESS,
        })
        .collect();
    fit_spans(sizes, max_total_len)
}

/// Computes magnified spans `(offset, size)` and total strip length given a pointer coordinate
/// relative to the rest strip start, a `presence` in `[0.0, 1.0]`, and optional maximum total width.
pub fn magnified_spans(
    slots: &[SlotKind],
    icon_size: f32,
    strength: MagnifyStrength,
    pointer_along: Option<f32>,
    presence: f32,
    max_total_len: Option<f32>,
) -> (Vec<(f32, f32)>, f32) {
    let (rest, rest_total) = rest_spans(slots, icon_size, max_total_len);
    if slots.is_empty() || presence <= 0.0001 || strength == MagnifyStrength::Off {
        return (rest, rest_total);
    }
    let Some(ptr) = pointer_along else {
        return (rest, rest_total);
    };

    let sizes = slots
        .iter()
        .zip(&rest)
        .map(|(kind, &(r_pos, r_w))| match kind {
            SlotKind::Icon => {
                let center = r_pos + r_w * 0.5;
                r_w * scale_factor(ptr - center, r_w, strength, presence)
            }
            SlotKind::Separator => r_w,
        })
        .collect();
    fit_spans(sizes, max_total_len)
}

fn fit_spans(sizes: Vec<f32>, max_total_len: Option<f32>) -> (Vec<(f32, f32)>, f32) {
    let gap_count = sizes.len().saturating_sub(1);
    let content_sum: f32 = sizes.iter().sum();
    let natural = STRIP_PADDING * 2.0 + content_sum + gap_count as f32 * ICON_GAP;

    // If bounded by available screen width, compress gaps first, then shrink proportionally.
    let target_len = match max_total_len {
        Some(limit) if natural > limit => limit.max(STRIP_PADDING * 2.0),
        _ => natural,
    };

    let inner = (target_len - STRIP_PADDING * 2.0).max(0.0);

    let (gap, shrink) = if gap_count == 0 {
        let k = if content_sum > inner && content_sum > 0.0 {
            inner / content_sum
        } else {
            1.0
        };
        (0.0, k)
    } else {
        let needed_gap = ((inner - content_sum) / gap_count as f32).min(ICON_GAP);
        if needed_gap >= 2.0 {
            (needed_gap, 1.0)
        } else {
            let room = (inner - gap_count as f32 * 2.0).max(0.0);
            let k = if content_sum > 0.0 {
                (room / content_sum).clamp(0.0, 1.0)
            } else {
                1.0
            };
            (2.0, k)
        }
    };

    let mut pos = STRIP_PADDING;
    let mut out = Vec::with_capacity(sizes.len());
    for (i, w) in sizes.into_iter().enumerate() {
        if i > 0 {
            pos += gap;
        }
        let sw = w * shrink;
        out.push((pos, sw));
        pos += sw;
    }
    let total = pos + STRIP_PADDING;
    (out, total)
}

/// Critically-damped spring for silky smooth presence, auto-hide slide, and drag reorder transitions.
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    /// Angular frequency (rad/s); higher = snappier (~18-24 feels macOS-native).
    pub stiffness: f32,
    /// Damping ratio (1.0 = critically damped, <1.0 = slight bounce).
    pub damping: f32,
}

impl Spring {
    pub const fn new(initial: f32, stiffness: f32, damping: f32) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            stiffness,
            damping,
        }
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    /// Advances the spring by `dt` seconds. Returns `true` if still in motion.
    pub fn step(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.0, 0.05);
        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }
        // Semi-implicit Euler in substeps for guaranteed numerical stability even at 30fps.
        let steps = 4;
        let h = dt / steps as f32;
        let omega = self.stiffness;
        for _ in 0..steps {
            let x = self.value - self.target;
            let accel = -2.0 * self.damping * omega * self.velocity - omega * omega * x;
            self.velocity += accel * h;
            self.value += self.velocity * h;
        }
        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }

    pub fn is_settled(&self) -> bool {
        (self.value - self.target).abs() < 0.0015 && self.velocity.abs() < 0.005
    }
}

/// Damped launch bounce height in logical pixels at elapsed time `t_sec` (0.0..=1.1s).
pub fn launch_bounce_offset(t_sec: f32) -> f32 {
    if !(0.0..1.05).contains(&t_sec) {
        return 0.0;
    }
    let hop_period = 0.35;
    let hop_index = (t_sec / hop_period).floor();
    let phase = (t_sec % hop_period) / hop_period;
    let amp = match hop_index as i32 {
        0 => 18.0,
        1 => 11.0,
        _ => 5.0,
    };
    amp * (PI * phase).sin()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bell_is_smooth_and_bounded() {
        assert!((bell(0.0, 100.0) - 1.0).abs() < 1e-6);
        assert!((bell(100.0, 100.0)).abs() < 1e-6);
        assert!((bell(150.0, 100.0)).abs() < 1e-6);
        assert!((bell(50.0, 100.0) - 0.5).abs() < 1e-6);
        assert!((bell(-50.0, 100.0) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn magnified_spans_grow_under_cursor_without_overlap() {
        let slots = [
            SlotKind::Icon,
            SlotKind::Icon,
            SlotKind::Icon,
            SlotKind::Separator,
            SlotKind::Icon,
        ];
        let (rest, rest_len) = rest_spans(&slots, 46.0, None);
        let center_1 = rest[1].0 + rest[1].1 * 0.5;
        let (mag, mag_len) = magnified_spans(
            &slots,
            46.0,
            MagnifyStrength::Full,
            Some(center_1),
            1.0,
            None,
        );
        assert!(mag_len > rest_len);
        assert!((mag[1].1 - 46.0 * 1.80).abs() < 0.01);
        for pair in mag.windows(2) {
            assert!(
                pair[0].0 + pair[0].1 <= pair[1].0 + 0.01,
                "slots must not overlap"
            );
        }
    }

    #[test]
    fn crowded_strip_fits_the_limit_at_rest_and_under_the_pointer() {
        let slots = [SlotKind::Icon; 40];
        for pointer in [None, Some(300.0)] {
            let (spans, total) = magnified_spans(
                &slots,
                58.0,
                MagnifyStrength::Full,
                pointer,
                1.0,
                Some(1000.0),
            );
            assert!(total <= 1000.1, "{pointer:?}: strip is {total} long");
            let (last_pos, last_size) = spans[slots.len() - 1];
            assert!(last_pos + last_size <= 1000.1 - STRIP_PADDING);
        }
    }

    #[test]
    fn spring_converges_cleanly_to_target() {
        let mut sp = Spring::new(0.0, 22.0, 1.0);
        sp.set_target(1.0);
        for _ in 0..120 {
            sp.step(1.0 / 60.0);
        }
        assert!(sp.is_settled());
        assert_eq!(sp.value, 1.0);
    }
}
