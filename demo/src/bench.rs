// Copyright © The Daybrite Project
// SPDX-License-Identifier: MPL-2.0

//! Comparing the providers on one device: what the process spends (CPU time across all its
//! threads, memory), how many frames each layer of the map draws, and a timed tour that moves
//! every provider's camera along the same path so their numbers can be set side by side.
//!
//! The tour writes the shared camera once per display frame, the way a finger dragging and
//! pinching does: a slow circle around where the map was, zooming in and out by a level. Every
//! frame callback the UI thread manages to deliver is counted, so a provider that blocks the UI
//! thread shows fewer frames on screen.

use day::prelude::*;
use day_piece_map::{LngLat, MapView};
use std::ops::ControlFlow;

/// How long a tour runs, in seconds.
pub const TOUR_SECS: f64 = 12.0;
/// The circle the tour pans around, as a radius in points.
const TOUR_RADIUS: f64 = 160.0;
/// How far the tour zooms either side of where it started, in levels.
const TOUR_ZOOM: f64 = 1.0;
/// Seconds per zoom in-and-out.
const TOUR_ZOOM_PERIOD: f64 = 6.0;

/// CPU time this process has used so far, every thread together, in seconds. `None` where the
/// platform does not report it.
pub fn cpu_seconds() -> Option<f64> {
    #[cfg(unix)]
    {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
        // SAFETY: `getrusage` fills the `rusage` it is pointed at, and the pointer is to a zeroed
        // `rusage` of the right size that lives across the call.
        let ok = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } == 0;
        if !ok {
            return None;
        }
        // SAFETY: a zeroed `rusage` is already a valid value (all integers), and `getrusage`
        // succeeded in filling it.
        let usage = unsafe { usage.assume_init() };
        Some(seconds(usage.ru_utime) + seconds(usage.ru_stime))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[cfg(unix)]
#[allow(
    clippy::cast_lossless,
    reason = "`tv_usec` is i32 on Apple platforms, where `f64::from` would do, and i64 elsewhere"
)]
fn seconds(tv: libc::timeval) -> f64 {
    tv.tv_sec as f64 + tv.tv_usec as f64 / 1e6
}

/// The process's memory footprint in megabytes, where the platform reports it.
pub fn memory_mb() -> Option<f64> {
    day_core::lifecycle::resident_memory().map(|b| b as f64 / (1024.0 * 1024.0))
}

/// The counters a rate is measured between.
#[derive(Clone, Copy, Debug, Default)]
pub struct Counters {
    wall: f64,
    cpu: f64,
    canvas: u64,
}

impl Counters {
    pub fn now() -> Counters {
        Counters {
            wall: day::frame::now_secs(),
            cpu: cpu_seconds().unwrap_or(0.0),
            canvas: day_piece_map_canvas::frames_recorded(),
        }
    }
}

/// What happened between two readings of the counters.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rates {
    /// CPU time over wall time: 100 is one core kept busy.
    pub cpu_percent: f64,
    /// Frames the canvas recorded per second.
    pub canvas_fps: f64,
}

pub fn rates(from: Counters, to: Counters) -> Rates {
    let wall = (to.wall - from.wall).max(1e-6);
    Rates {
        cpu_percent: (to.cpu - from.cpu) / wall * 100.0,
        canvas_fps: to.canvas.saturating_sub(from.canvas) as f64 / wall,
    }
}

/// What a tour measured.
#[derive(Clone, Copy, Debug, Default)]
pub struct TourResult {
    /// Frame callbacks the UI thread delivered per second: what reached the screen.
    pub screen_fps: f64,
    pub rates: Rates,
    /// The largest footprint seen during the tour, in megabytes.
    pub peak_mb: f64,
}

/// Move `view` along the tour, then put it back where it was and hand the measurements to
/// `done`. `left` counts down the whole seconds remaining. Dropping the handle stops the tour.
pub fn tour(
    view: MapView,
    left: Signal<i64>,
    done: impl FnOnce(TourResult) + 'static,
) -> day::frame::FrameHandle {
    let home = view.center.get_untracked();
    let zoom0 = view.zoom.get_untracked();
    let start = Counters::now();
    let mut frames = 0u32;
    let mut peak = memory_mb().unwrap_or(0.0);
    let mut done = Some(done);
    left.set(TOUR_SECS.ceil() as i64);
    day::frame::subscribe(move |_| {
        let t = day::frame::now_secs() - start.wall;
        if t >= TOUR_SECS {
            view.jump_to(home, zoom0);
            let end = Counters::now();
            left.set(0);
            if let Some(done) = done.take() {
                done(TourResult {
                    screen_fps: f64::from(frames) / (end.wall - start.wall).max(1e-6),
                    rates: rates(start, end),
                    peak_mb: peak,
                });
            }
            return ControlFlow::Break(());
        }
        frames += 1;
        if frames.is_multiple_of(30)
            && let Some(mb) = memory_mb()
        {
            peak = peak.max(mb);
        }
        // The circle's radius in degrees at the current zoom: 512 points span the world at zoom 0.
        let zoom = zoom0 + TOUR_ZOOM * (t / TOUR_ZOOM_PERIOD * std::f64::consts::TAU).sin();
        let degrees = TOUR_RADIUS / (512.0 * 2f64.powf(zoom)) * 360.0;
        let angle = t / TOUR_SECS * std::f64::consts::TAU;
        let lat_scale = home.lat.to_radians().cos().max(0.1);
        let center = LngLat::new(
            home.lng + degrees * (angle.cos() - 1.0),
            home.lat + degrees * lat_scale * angle.sin(),
        );
        view.jump_to(center, zoom);
        let remaining = (TOUR_SECS - t).ceil() as i64;
        if left.get_untracked() != remaining {
            left.set(remaining);
        }
        ControlFlow::Continue(())
    })
}
