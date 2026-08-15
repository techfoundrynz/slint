// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-4.0

//! Computes what to repaint when only the ends of a [`Path`]'s arc have moved.

use super::Path;
use crate::items::LineCap;
use crate::lengths::{LogicalRect, LogicalSize};
use crate::{Brush, Color, Coord};
use core::pin::Pin;
#[cfg(not(feature = "std"))]
use num_traits::Float;

/// Everything that affects the pixels of a stroked arc.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct ArcSnapshot {
    center: (f32, f32),
    radius: f32,
    stroke_width: f32,
    start: f32,
    sweep: f32,
    stroke: Color,
    cap: LineCap,
    size: LogicalSize,
}

/// How far outside its exact bounds a renderer may paint the end of an arc, in logical pixels.
///
/// Renderers anti-alias half a pixel past the edge and may round the item's origin,
/// and a round cap reaches past the end by half the stroke width.
/// `band_covers_what_a_renderer_paints` measures the value that is needed.
const ARC_BAND_SLACK: Coord = 12 as Coord;

impl Path {
    /// Returns the region to repaint, relative to the item, when the arc differs from the
    /// previous call only by its angles.
    /// Returns `None` when the whole item may have changed.
    ///
    /// Call this on every frame, as each call sets the arc that the next one compares with.
    pub(crate) fn changed_arc_region(self: Pin<&Self>, size: LogicalSize) -> Option<LogicalRect> {
        // Without a radius, there is no snapshot to compare with, unless there was an arc before.
        let now = self.arc_snapshot(size);
        if now.is_none() && self.arc_snapshot.get().is_none() {
            return None;
        }
        let before = self.arc_snapshot.get_or_init(Default::default).replace(now)?;
        let now = now?;
        if (ArcSnapshot { start: now.start, sweep: now.sweep, ..before }) != now {
            return None;
        }
        now.changed_region(&before)
    }

    fn arc_snapshot(self: Pin<&Self>, size: LogicalSize) -> Option<ArcSnapshot> {
        let radius = self.arc_radius().get() as f32;
        if radius <= 0. || !self.fill().is_transparent() || !self.stroke_dash_array().is_empty() {
            return None;
        }
        let Brush::SolidColor(stroke) = self.stroke() else { return None };
        Some(ArcSnapshot {
            center: (self.arc_center_x().get() as f32, self.arc_center_y().get() as f32),
            radius,
            stroke_width: self.stroke_width().get() as f32,
            start: self.arc_start_angle(),
            sweep: self.arc_sweep_angle(),
            stroke,
            cap: self.stroke_line_cap(),
            size,
        })
    }
}

impl ArcSnapshot {
    /// The region that both ends pass through between `before` and `self`.
    fn changed_region(&self, before: &Self) -> Option<LogicalRect> {
        let half_stroke = self.stroke_width / 2.;
        let cap_angle = (half_stroke / self.radius).atan().to_degrees() + 1.;
        let ends =
            [(before.start, self.start), (before.start + before.sweep, self.start + self.sweep)];
        let mut region: Option<LogicalRect> = None;
        for (from, to) in ends {
            if from == to {
                continue;
            }
            // This also rejects NaN.
            if !((to - from).abs() <= 180.) {
                return None;
            }
            let band = annular_sector_bounds(
                self.center,
                (self.radius - half_stroke).max(0.),
                self.radius + half_stroke,
                from.min(to) - cap_angle,
                from.max(to) + cap_angle,
            )
            .inflate(ARC_BAND_SLACK, ARC_BAND_SLACK);
            region = Some(region.map_or(band, |region| region.union(&band)));
        }
        region
    }
}

/// Bounding rectangle of the part of a ring between two angles, in degrees measured
/// clockwise from 3 o'clock.
fn annular_sector_bounds(
    (center_x, center_y): (f32, f32),
    inner: f32,
    outer: f32,
    from: f32,
    to: f32,
) -> LogicalRect {
    let mut bounds: Option<euclid::default::Box2D<f32>> = None;
    let mut include = |radius: f32, degrees: f32| {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let point = euclid::point2(center_x + radius * cos, center_y + radius * sin);
        let bounds = bounds.get_or_insert(euclid::Box2D::new(point, point));
        bounds.min = bounds.min.min(point);
        bounds.max = bounds.max.max(point);
    };
    for degrees in [from, to] {
        include(inner, degrees);
        include(outer, degrees);
    }
    // The extremes of a wide sector are where the outer edge crosses an axis.
    let first_axis = (from / 90.).ceil() as i32;
    for axis in first_axis..first_axis.saturating_add(4) {
        let degrees = axis as f32 * 90.;
        if degrees <= to {
            include(outer, degrees);
        }
    }
    let bounds = bounds.unwrap_or_default().to_rect();
    LogicalRect::new(
        euclid::point2(bounds.origin.x as Coord, bounds.origin.y as Coord),
        euclid::size2(bounds.size.width as Coord, bounds.size.height as Coord),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const STARTS: [f32; 12] = [-30., 0., 4., 45., 90., 133.7, 180., 224.3, 270., 315., 350., 356.];
    const SPANS: [f32; 9] = [0.5, 1., 7., 89., 90., 91., 150., 179., 179.9];

    /// Fractional geometry, as integers would hide errors from rounding.
    fn arcs() -> impl Iterator<Item = ArcSnapshot> {
        [
            (201.93333, 201.93333, 194.16667, 15.533334),
            (233., 233., 227., 12.),
            (240.999, 240.999, 228.915, 15.83),
            (232.999, 240.001, 220.5, 12.75),
            (116.5, 116.5, 114., 12.),
        ]
        .into_iter()
        .map(|(x, y, radius, stroke_width)| ArcSnapshot {
            center: (x, y),
            radius,
            stroke_width,
            start: 0.,
            sweep: 0.,
            stroke: Color::default(),
            cap: LineCap::Round,
            size: LogicalSize::new(466 as Coord, 466 as Coord),
        })
    }

    /// Every pixel that differs between two arcs must be in the region to repaint,
    /// because a pixel outside of it keeps its old color.
    /// This includes anti-aliasing, caps, and rounding the origin and the region.
    #[test]
    fn band_covers_what_a_renderer_paints() {
        for arc in arcs() {
            for start in STARTS {
                for span in SPANS {
                    let before = ArcSnapshot { start: 135., sweep: start - 135., ..arc };
                    let now = ArcSnapshot { start: 135., sweep: start + span - 135., ..arc };
                    let region = now.changed_region(&before).unwrap().to_box2d().cast::<f32>();
                    // The renderer may round the region to whole pixels, and one is left as margin.
                    let region = region.round().inflate(-1., -1.);
                    let half_stroke = arc.stroke_width / 2.;
                    let check = |x: f32, y: f32| {
                        // Half a pixel each for anti-aliasing and for rounding the origin.
                        let painted = euclid::Box2D::new(
                            euclid::point2(x - 1., y - 1.),
                            euclid::point2(x + 1., y + 1.),
                        );
                        assert!(
                            region.contains_box(&painted),
                            "start={start} span={span}: {painted:?} outside {region:?}"
                        );
                    };
                    for step in 0..=100 {
                        let (sin, cos) = (start + span * step as f32 / 100.).to_radians().sin_cos();
                        for radius in [arc.radius - half_stroke, arc.radius + half_stroke] {
                            check(arc.center.0 + radius * cos, arc.center.1 + radius * sin);
                        }
                    }
                    for end in [start, start + span] {
                        let (sin, cos) = end.to_radians().sin_cos();
                        for step in 0..=32 {
                            let (cap_sin, cap_cos) =
                                (step as f32 / 32. * core::f32::consts::TAU).sin_cos();
                            check(
                                arc.center.0 + arc.radius * cos + half_stroke * cap_cos,
                                arc.center.1 + arc.radius * sin + half_stroke * cap_sin,
                            );
                        }
                    }
                }
            }
        }
    }

    /// A small movement repaints a small part of the item.
    #[test]
    fn small_change_is_a_small_region() {
        for arc in arcs() {
            for start in STARTS {
                let before = ArcSnapshot { sweep: start, ..arc };
                let now = ArcSnapshot { sweep: start + 1., ..arc };
                let area = now.changed_region(&before).unwrap().area() as f32;
                assert!(area < 466. * 466. * 0.02, "start={start}: {area}");
            }
        }
    }

    #[test]
    fn large_change_repaints_everything() {
        for arc in arcs() {
            for sweep in [180.1, 270., f32::NAN, f32::INFINITY] {
                assert_eq!(ArcSnapshot { sweep, ..arc }.changed_region(&arc), None);
            }
            assert_eq!(arc.changed_region(&arc), None);
        }
    }
}
