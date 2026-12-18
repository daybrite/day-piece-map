// Copyright © The Daybrite Project
// SPDX-License-Identifier: MPL-2.0

//! The arithmetic of a pinch: what each event changes, how fast the scale was moving when the
//! fingers lifted, and the glide that follows.
//!
//! The rules and numbers are the ones `MKMapView` applies to its pinch on iOS 27. They were read
//! from its gesture configuration and checked by sending the same synthesized touches to this
//! piece and to an `MKMapView` on a simulator, so a pinch here moves the map as far as the same
//! pinch moves Apple Maps.
//!
//! - A pinch works on its scale: the distance between the fingers over their distance when the
//!   pinch began. Each event zooms by the change in scale since the last event applied, so at a
//!   zoom limit the map turns around as soon as the fingers do.
//! - A scale under [`MIN_SCALE`] is not applied. Two contacts that merge, and the two pointers
//!   of a simulated pinch when they cross, report a distance near zero, which would otherwise
//!   throw the map out by ten zoom levels or more.
//! - The glide after the fingers lift carries on the scale, not the zoom, and only follows a
//!   fast release. A glide out slows 4.5 times as hard as a glide in, so a pinch out stops close
//!   to where the fingers left it.

use day_geometry::Point;
use std::collections::VecDeque;

/// The smallest scale a pinch applies. An event below it changes nothing, and the next event
/// above it zooms from the last scale applied.
pub(crate) const MIN_SCALE: f64 = 0.01;
/// A release slower than this, in scale per second, does not glide.
const GLIDE_MIN_VELOCITY: f64 = 3.0;
/// The fastest glide in either direction, in scale per second; a faster release is held to it.
const GLIDE_MAX_VELOCITY: f64 = 10.0;
/// The fraction of its velocity a glide loses every millisecond while it zooms in.
const ZOOM_IN_FRICTION: f64 = 0.005;
/// The same while it zooms out.
const ZOOM_OUT_FRICTION: f64 = 0.0225;
/// The glide ends once the zoom changes by less than this many levels per second.
const GLIDE_STOP_SPEED: f64 = 0.02;
/// The release velocity is the change in scale across this many events before the lift.
/// `UIPinchGestureRecognizer` reports a quarter of the rate between its last two touch samples
/// plus three quarters of the rate between the two before. Pinch events carry no timestamps, so
/// this measures from when they arrive, which varies with what else the UI thread is doing. The
/// change across three intervals stays closest to UIKit's figure when it does.
const VELOCITY_INTERVALS: usize = 3;
/// Events older than this, in seconds before the last one, are left out of the velocity.
const VELOCITY_SPAN: f64 = 0.12;
/// Fingers that have not moved for this long when they lift were at rest, and nothing glides.
const REST: f64 = 0.1;

/// What one pinch event changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Step {
    /// The zoom factor: the event's scale over the last scale applied, and `1.0` for an event
    /// whose scale is not applied.
    pub factor: f64,
    /// How far the fingers' midpoint moved since the last event.
    pub moved: Point,
}

impl Step {
    /// The step of an event that is not part of a tracked pinch (a wheel tick): its scale is the
    /// factor, and nothing follows a midpoint.
    pub(crate) fn lone(scale: f64) -> Step {
        Step {
            factor: if scale >= MIN_SCALE { scale } else { 1.0 },
            moved: Point::ZERO,
        }
    }
}

/// A pinch in progress, from its `Began` to its `Ended`.
#[derive(Debug)]
pub(crate) struct Track {
    /// The scale of the last event applied, which is `1.0` when the pinch begins.
    scale: f64,
    /// The fingers' midpoint at the last event.
    location: Point,
    /// The `(time, scale)` of the latest events, oldest first, for the velocity at release.
    samples: VecDeque<(f64, f64)>,
}

impl Track {
    /// A pinch that began with the fingers' midpoint at `location`.
    pub(crate) fn began(location: Point) -> Track {
        Track {
            scale: 1.0,
            location,
            samples: VecDeque::new(),
        }
    }

    /// The scale of the last event applied.
    pub(crate) fn scale(&self) -> f64 {
        self.scale
    }

    /// An event while the fingers are down, at `time` seconds on a monotonic clock, with the
    /// pinch's cumulative `scale` and the fingers' midpoint.
    pub(crate) fn update(&mut self, time: f64, scale: f64, location: Point) -> Step {
        self.samples.push_back((time, scale));
        while self.samples.len() > VELOCITY_INTERVALS + 1
            || self
                .samples
                .front()
                .is_some_and(|(t, _)| time - t > VELOCITY_SPAN)
        {
            self.samples.pop_front();
        }
        self.step(scale, location)
    }

    /// The event that ends the pinch. It is applied like any other, and is not a velocity
    /// sample: a lift repeats the last position, so counting it would read as slowing down.
    pub(crate) fn end(&mut self, scale: f64, location: Point) -> Step {
        self.step(scale, location)
    }

    fn step(&mut self, scale: f64, location: Point) -> Step {
        let moved = Point::new(location.x - self.location.x, location.y - self.location.y);
        self.location = location;
        let factor = if scale >= MIN_SCALE {
            let factor = scale / self.scale;
            self.scale = scale;
            factor
        } else {
            1.0
        };
        Step { factor, moved }
    }

    /// How fast the scale was changing, per second, for fingers that lifted at `time`: the
    /// change across the last [`VELOCITY_INTERVALS`] events. Zero when the fingers had rested,
    /// and when the events span less than a millisecond (a scripted pinch delivers its events
    /// at once, which measures nothing).
    pub(crate) fn release_velocity(&self, time: f64) -> f64 {
        let (Some(&(first, oldest)), Some(&(last, newest))) =
            (self.samples.front(), self.samples.back())
        else {
            return 0.0;
        };
        let span = last - first;
        if time - last > REST || span < 0.001 {
            return 0.0;
        }
        (newest - oldest) / span
    }
}

/// The glide after a pinch: the scale carries on from where the fingers left it at the speed
/// they left it, and loses a fixed fraction of that speed every millisecond.
#[derive(Debug)]
pub(crate) struct Glide {
    /// The scale now.
    scale: f64,
    /// Scale per millisecond.
    velocity: f64,
    /// The fraction of the velocity lost every millisecond.
    friction: f64,
}

impl Glide {
    /// The glide of a pinch released at `scale` while it changed by `velocity` per second, or
    /// `None` when that is too slow to glide.
    pub(crate) fn new(scale: f64, velocity: f64) -> Option<Glide> {
        if velocity.abs() <= GLIDE_MIN_VELOCITY || scale < MIN_SCALE {
            return None;
        }
        Some(Glide {
            scale,
            velocity: velocity.clamp(-GLIDE_MAX_VELOCITY, GLIDE_MAX_VELOCITY) / 1000.0,
            friction: if velocity > 0.0 {
                ZOOM_IN_FRICTION
            } else {
                ZOOM_OUT_FRICTION
            },
        })
    }

    /// Advance by `dt` seconds: the factor to zoom by, or `None` when the glide is over. How
    /// the time is cut into frames changes where the glide ends only when it runs into the
    /// smallest scale, where the last frame that fits is the last one applied.
    pub(crate) fn step(&mut self, dt: f64) -> Option<f64> {
        let levels_per_second = self.velocity * 1000.0 / (self.scale * std::f64::consts::LN_2);
        if levels_per_second.abs() < GLIDE_STOP_SPEED {
            return None;
        }
        let keep = 1.0 - self.friction;
        let decay = keep.powf(dt * 1000.0);
        // The sum of the velocity over every millisecond of the step, each one `keep` times the
        // one before.
        let scale = self.scale + self.velocity * keep * (1.0 - decay) / self.friction;
        self.velocity *= decay;
        // A glide out that runs under the smallest scale stops there: the scale only falls from
        // here, and nothing below that scale is applied.
        if scale < MIN_SCALE {
            return None;
        }
        let factor = scale / self.scale;
        self.scale = scale;
        Some(factor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: Point = Point::new(100.0, 100.0);

    /// The zoom levels a glide adds in all, run at `fps` frames per second.
    fn glide_levels(scale: f64, velocity: f64, fps: f64) -> f64 {
        let Some(mut glide) = Glide::new(scale, velocity) else {
            return 0.0;
        };
        let mut levels = 0.0;
        for _ in 0..(fps as usize * 5) {
            let Some(factor) = glide.step(1.0 / fps) else {
                break;
            };
            levels += factor.log2();
        }
        levels
    }

    #[test]
    fn each_event_zooms_by_the_change_since_the_last_one_applied() {
        let mut pinch = Track::began(AT);
        assert!((pinch.update(0.00, 0.5, AT).factor - 0.5).abs() < 1e-12);
        assert!((pinch.update(0.02, 0.25, AT).factor - 0.5).abs() < 1e-12);
        // Under the smallest scale nothing is applied, and the scale applied stays where it was.
        assert!((pinch.update(0.04, 0.001, AT).factor - 1.0).abs() < 1e-12);
        assert!((pinch.scale() - 0.25).abs() < 1e-12);
        // Back above it, the zoom carries on from there.
        assert!((pinch.update(0.06, 0.125, AT).factor - 0.5).abs() < 1e-12);
        assert!((pinch.end(0.125, AT).factor - 1.0).abs() < 1e-12);
    }

    #[test]
    fn the_midpoint_s_movement_is_reported_with_the_scale() {
        let mut pinch = Track::began(AT);
        let step = pinch.update(0.0, 1.0, Point::new(130.0, 90.0));
        assert_eq!(step.moved, Point::new(30.0, -10.0));
        // Also for an event whose scale is not applied: the fingers still moved.
        let step = pinch.update(0.02, 0.0, Point::new(135.0, 90.0));
        assert_eq!(step.moved, Point::new(5.0, 0.0));
        assert_eq!(Step::lone(1.1).moved, Point::ZERO);
        assert!((Step::lone(0.0).factor - 1.0).abs() < 1e-12);
    }

    #[test]
    fn the_release_velocity_spans_the_last_three_intervals() {
        // Slow for a while, then four scale per second over the last three frames.
        let mut pinch = Track::began(AT);
        for (i, scale) in [1.0, 1.01, 1.02, 1.03].into_iter().enumerate() {
            pinch.update(i as f64 / 60.0, scale, AT);
        }
        let start = 0.1;
        for i in 0..4 {
            let t = start + f64::from(i) / 60.0;
            pinch.update(t, 1.03 + 4.0 * (t - start), AT);
        }
        let lifted = start + 3.0 / 60.0;
        assert!((pinch.release_velocity(lifted) - 4.0).abs() < 1e-9);
        // The lift arriving a frame later reads the same, since it is not a sample.
        pinch.end(1.03 + 4.0 * 0.05, AT);
        assert!((pinch.release_velocity(lifted + 1.0 / 60.0) - 4.0).abs() < 1e-9);
        // Fingers that rested before lifting have no velocity.
        assert!(pinch.release_velocity(lifted + 0.15).abs() < 1e-12);
    }

    #[test]
    fn a_pause_in_the_pinch_is_left_out_of_the_velocity() {
        // The fingers stop for a fifth of a second and then close at two scale per second: the
        // velocity is that of the movement after the pause.
        let mut pinch = Track::began(AT);
        pinch.update(0.00, 1.0, AT);
        pinch.update(0.02, 0.9, AT);
        pinch.update(0.22, 0.9, AT);
        pinch.update(0.24, 0.86, AT);
        assert!((pinch.release_velocity(0.24) + 2.0).abs() < 1e-9);
    }

    #[test]
    fn events_delivered_at_once_measure_no_velocity() {
        let mut pinch = Track::began(AT);
        pinch.update(1.0, 1.0, AT);
        pinch.update(1.0002, 2.0, AT);
        assert!(pinch.release_velocity(1.0002).abs() < 1e-12);
        assert!(Track::began(AT).release_velocity(0.0).abs() < 1e-12);
    }

    #[test]
    fn only_a_fast_release_glides() {
        assert!(Glide::new(1.0, 3.0).is_none());
        assert!(Glide::new(1.0, -3.0).is_none());
        assert!(Glide::new(1.0, 3.1).is_some());
        assert!(Glide::new(1.0, -3.1).is_some());
    }

    /// The distances an `MKMapView` glides, which this glide reproduces: at 10 scale per second
    /// a glide in adds 1.99 to the scale, and a glide out takes 0.434 from it.
    #[test]
    fn a_glide_covers_the_distance_apple_maps_does() {
        // Measured on `MKMapView`: a pinch in released at scale 2.78 and 18.3 per second (held
        // to 10) glided 0.779 levels further.
        let zoom_in = glide_levels(2.7779, 18.3, 60.0);
        assert!((zoom_in - 0.779).abs() < 0.01, "{zoom_in}");
        // A pinch out released at scale 0.685 and 3.25 per second glided a third of a level.
        let zoom_out = glide_levels(0.6849, -3.252, 60.0);
        assert!((zoom_out + 0.333).abs() < 0.02, "{zoom_out}");
        // The same release speed carries a pinch in several times as far as a pinch out.
        let far = glide_levels(1.0, 6.0, 60.0);
        let near = glide_levels(1.0, -6.0, 60.0);
        assert!(far > 1.0 && near > -0.5 && near < 0.0, "{far} {near}");
    }

    #[test]
    fn a_glide_does_not_depend_on_the_frame_rate() {
        let at_60 = glide_levels(2.0, 8.0, 60.0);
        let at_120 = glide_levels(2.0, 8.0, 120.0);
        let at_30 = glide_levels(2.0, 8.0, 30.0);
        assert!((at_60 - at_120).abs() < 0.005, "{at_60} {at_120}");
        assert!((at_60 - at_30).abs() < 0.005, "{at_60} {at_30}");
    }

    #[test]
    fn a_glide_out_stops_at_the_smallest_scale() {
        // Released with the fingers nearly together, the glide would take the scale below zero
        // within a frame, so nothing more is applied.
        let mut glide = Glide::new(0.06, -10.0).expect("fast enough to glide");
        assert!(glide.step(1.0 / 60.0).is_none());
        // From further apart every step applied stays above the smallest scale.
        let mut glide = Glide::new(0.3, -10.0).expect("fast enough to glide");
        let mut scale = 0.3;
        while let Some(factor) = glide.step(1.0 / 60.0) {
            assert!(factor < 1.0);
            scale *= factor;
            assert!(scale >= MIN_SCALE, "{scale}");
        }
    }
}
