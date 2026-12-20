// Copyright © The Daybrite Project
// SPDX-License-Identifier: MPL-2.0

//! A camera tour: a list of stops and the flight between each pair, advanced by elapsed time.
//!
//! The tour computes cameras and touches no signal, so an app drives it from its own frame
//! callback ([`MapView::jump_to`](crate::MapView::jump_to) with each step) and every provider
//! follows exactly the same path. That makes it a fair way to compare providers, and a pause
//! resumes where it stopped. Each flight zooms out, travels and zooms back in along the
//! smooth zoom-and-pan path of van Wijk and Nuij (2003), the curve MapLibre's `flyTo` follows.

use crate::{LngLat, clamp_zoom};
use day_geometry::Point;

/// A place the tour stops at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stop {
    /// The place's English name, for a caption.
    pub name: &'static str,
    pub at: LngLat,
}

const fn stop(name: &'static str, lng: f64, lat: f64) -> Stop {
    Stop {
        name,
        at: LngLat::new(lng, lat),
    }
}

/// Boston, then eastward once around the world through 34 capitals, and back to Boston.
pub const WORLD_CAPITALS: &[Stop] = &[
    stop("Boston", -71.0589, 42.3601),
    stop("London", -0.1276, 51.5072),
    stop("Paris", 2.3522, 48.8566),
    stop("Madrid", -3.7038, 40.4168),
    stop("Rome", 12.4964, 41.9028),
    stop("Vienna", 16.3738, 48.2082),
    stop("Berlin", 13.4050, 52.5200),
    stop("Copenhagen", 12.5683, 55.6761),
    stop("Stockholm", 18.0686, 59.3293),
    stop("Helsinki", 24.9384, 60.1699),
    stop("Warsaw", 21.0122, 52.2297),
    stop("Kyiv", 30.5234, 50.4501),
    stop("Athens", 23.7275, 37.9838),
    stop("Cairo", 31.2357, 30.0444),
    stop("Nairobi", 36.8219, -1.2921),
    stop("Riyadh", 46.6753, 24.7136),
    stop("Tehran", 51.3890, 35.6892),
    stop("New Delhi", 77.2090, 28.6139),
    stop("Kathmandu", 85.3240, 27.7172),
    stop("Dhaka", 90.4125, 23.8103),
    stop("Bangkok", 100.5018, 13.7563),
    stop("Singapore", 103.8198, 1.3521),
    stop("Jakarta", 106.8456, -6.2088),
    stop("Hanoi", 105.8342, 21.0278),
    stop("Beijing", 116.4074, 39.9042),
    stop("Seoul", 126.9780, 37.5665),
    stop("Tokyo", 139.6917, 35.6895),
    stop("Canberra", 149.1300, -35.2809),
    stop("Wellington", 174.7762, -41.2865),
    stop("Santiago", -70.6693, -33.4489),
    stop("Buenos Aires", -58.3816, -34.6037),
    stop("Brasília", -47.8825, -15.7942),
    stop("Bogotá", -74.0721, 4.7110),
    stop("Mexico City", -99.1332, 19.4326),
    stop("Washington", -77.0369, 38.9072),
    stop("Ottawa", -75.6972, 45.4215),
    stop("Boston", -71.0589, 42.3601),
];

/// The zoom the tour shows each stop at: a city whole, with its streets drawn.
pub const STOP_ZOOM: f64 = 12.0;
/// Seconds spent at each stop before flying on.
const DWELL_SECS: f64 = 2.5;
/// How much the path zooms out to travel: MapLibre's default curve.
const RHO: f64 = 1.42;
/// Speed along the path, in MapLibre's units (screenfuls a second, roughly).
const SPEED: f64 = 1.2;
/// Flights take between these many seconds, however near or far the next stop.
const MIN_FLIGHT_SECS: f64 = 3.0;
const MAX_FLIGHT_SECS: f64 = 8.0;
/// The viewport width the path is planned for, in points. It shapes the curve only: the
/// path is the same on every screen, so providers and devices see the same tour.
const VIEW_POINTS: f64 = 600.0;
/// World size at zoom 0, as [`LngLat::to_world`] measures it.
const WORLD: f64 = 512.0;

/// One flight from a camera to a stop.
#[derive(Clone, Copy, Debug)]
struct Flight {
    from: Point,
    /// The move in world units, the short way around the antimeridian.
    delta: Point,
    zoom0: f64,
    w0: f64,
    u1: f64,
    r0: f64,
    /// Path length, in the curve's own units.
    length: f64,
    /// When the path is only a zoom: `+1.0` zooms out, `-1.0` in.
    sign: f64,
    secs: f64,
}

impl Flight {
    fn new(from: LngLat, zoom0: f64, to: LngLat, zoom1: f64) -> Flight {
        let a = from.to_world();
        let b = to.to_world();
        let mut dx = b.x - a.x;
        if dx > WORLD / 2.0 {
            dx -= WORLD;
        } else if dx < -WORLD / 2.0 {
            dx += WORLD;
        }
        let delta = Point::new(dx, b.y - a.y);
        let w0 = VIEW_POINTS / zoom0.exp2();
        let w1 = VIEW_POINTS / zoom1.exp2();
        let u1 = dx.hypot(delta.y);
        let rho2 = RHO * RHO;
        let (r0, length, sign) = if u1 < 1e-9 {
            let length = (w1 / w0).ln().abs() / RHO;
            (0.0, length, if w1 > w0 { 1.0 } else { -1.0 })
        } else {
            // r(i) = ln(sqrt(b² + 1) − b) = −asinh(b), which keeps its precision for large b.
            let b0 = (w1 * w1 - w0 * w0 + rho2 * rho2 * u1 * u1) / (2.0 * w0 * rho2 * u1);
            let b1 = (w1 * w1 - w0 * w0 - rho2 * rho2 * u1 * u1) / (2.0 * w1 * rho2 * u1);
            let r0 = -b0.asinh();
            let r1 = -b1.asinh();
            (r0, (r1 - r0) / RHO, 0.0)
        };
        Flight {
            from: a,
            delta,
            zoom0,
            w0,
            u1,
            r0,
            length,
            sign,
            secs: (length / SPEED).clamp(MIN_FLIGHT_SECS, MAX_FLIGHT_SECS),
        }
    }

    /// The camera `t` of the way along (`0.0..=1.0`), eased in and out.
    fn at(&self, t: f64) -> (LngLat, f64) {
        let t = t.clamp(0.0, 1.0);
        let s = self.length * t * t * (3.0 - 2.0 * t);
        let (u, w) = if self.u1 < 1e-9 {
            (0.0, self.w0 * (self.sign * RHO * s).exp())
        } else {
            let rho2 = RHO * RHO;
            let k = RHO * s + self.r0;
            let u = self.w0 / rho2 * (self.r0.cosh() * k.tanh() - self.r0.sinh());
            (u / self.u1, self.w0 * self.r0.cosh() / k.cosh())
        };
        let p = Point::new(
            self.from.x + self.delta.x * u,
            self.from.y + self.delta.y * u,
        );
        let zoom = self.zoom0 + (self.w0 / w).log2();
        (LngLat::from_world(p).wrapped(), clamp_zoom(zoom))
    }
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Flying { flight: Flight, elapsed: f64 },
    Dwelling { elapsed: f64 },
    Finished,
}

/// A tour in progress: which stop it is heading for, and how far along.
///
/// Create one from the current camera, then call [`Tour::advance`] once a frame with the time
/// since the last call, and show the camera it returns. To pause, stop calling it; to resume,
/// call [`Tour::resume`] with the camera the map shows then, and carry on advancing.
#[derive(Clone, Debug)]
pub struct Tour {
    stops: &'static [Stop],
    next: usize,
    phase: Phase,
    camera: (LngLat, f64),
}

impl Tour {
    /// A tour of `stops`, starting with a flight from `center` at `zoom` to the first.
    pub fn new(stops: &'static [Stop], center: LngLat, zoom: f64) -> Tour {
        let mut tour = Tour {
            stops,
            next: 0,
            phase: Phase::Finished,
            camera: (center, zoom),
        };
        tour.resume_from(center, zoom);
        tour
    }

    /// The stop the tour is flying to, or showing.
    pub fn stop(&self) -> Option<Stop> {
        self.stops.get(self.next).copied()
    }

    /// Where the tour is in its list: the stop's index and how many there are.
    pub fn progress(&self) -> (usize, usize) {
        (self.next.min(self.stops.len()), self.stops.len())
    }

    /// The tour has shown its last stop.
    pub fn is_finished(&self) -> bool {
        matches!(self.phase, Phase::Finished)
    }

    /// The camera the tour last returned.
    pub fn camera(&self) -> (LngLat, f64) {
        self.camera
    }

    /// Carry on from the camera the map shows now: exactly where the tour stopped when the map
    /// is still there, otherwise with a flight from there to the current stop. A provider's
    /// echo of a camera can differ from it by a rounding, which counts as still there.
    pub fn resume(&mut self, center: LngLat, zoom: f64) {
        let (was, was_zoom) = self.camera;
        let (a, b) = (was.to_world(), center.to_world());
        let mut dx = (a.x - b.x).abs();
        dx = dx.min(WORLD - dx);
        let points = dx.hypot(a.y - b.y) * was_zoom.exp2();
        if (zoom - was_zoom).abs() > 0.05 || points > 4.0 {
            self.resume_from(center, zoom);
        }
    }

    /// Plan the way to the current stop again, from `center` at `zoom`: after the user moved
    /// the map during a pause. A tour paused at a stop flies back to it and stays for the rest
    /// of its time there.
    pub fn resume_from(&mut self, center: LngLat, zoom: f64) {
        let Some(stop) = self.stop() else {
            self.phase = Phase::Finished;
            return;
        };
        self.camera = (center, zoom);
        self.phase = Phase::Flying {
            flight: Flight::new(center, zoom, stop.at, STOP_ZOOM),
            elapsed: 0.0,
        };
    }

    /// Move on by `secs` seconds and return the camera to show.
    pub fn advance(&mut self, secs: f64) -> (LngLat, f64) {
        let mut secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        loop {
            match &mut self.phase {
                Phase::Finished => return self.camera,
                Phase::Flying { flight, elapsed } => {
                    *elapsed += secs;
                    if *elapsed < flight.secs {
                        self.camera = flight.at(*elapsed / flight.secs);
                        return self.camera;
                    }
                    secs = *elapsed - flight.secs;
                    self.camera = flight.at(1.0);
                    self.phase = Phase::Dwelling { elapsed: 0.0 };
                }
                Phase::Dwelling { elapsed } => {
                    *elapsed += secs;
                    if *elapsed < DWELL_SECS {
                        return self.camera;
                    }
                    secs = *elapsed - DWELL_SECS;
                    self.next += 1;
                    let (center, zoom) = self.camera;
                    self.resume_from(center, zoom);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: LngLat, b: LngLat) -> bool {
        (a.lng - b.lng).abs() < 1e-6 && (a.lat - b.lat).abs() < 1e-6
    }

    #[test]
    fn a_flight_lands_on_the_stop_and_zooms_out_to_travel() {
        let london = WORLD_CAPITALS[1].at;
        let tokyo = WORLD_CAPITALS[26].at;
        let f = Flight::new(london, STOP_ZOOM, tokyo, STOP_ZOOM);
        let (start, z0) = f.at(0.0);
        let (end, z1) = f.at(1.0);
        assert!(close(start, london) && (z0 - STOP_ZOOM).abs() < 1e-9);
        assert!(close(end, tokyo), "{end:?}");
        assert!((z1 - STOP_ZOOM).abs() < 1e-6, "{z1}");
        let (_, mid) = f.at(0.5);
        assert!(mid < 4.0, "a long flight climbs to see both ends: {mid}");
        assert!((MIN_FLIGHT_SECS..=MAX_FLIGHT_SECS).contains(&f.secs));
    }

    #[test]
    fn a_flight_crosses_the_antimeridian_the_short_way() {
        let wellington = WORLD_CAPITALS[28].at;
        let santiago = WORLD_CAPITALS[29].at;
        let f = Flight::new(wellington, STOP_ZOOM, santiago, STOP_ZOOM);
        assert!(f.delta.x > 0.0, "eastward across the Pacific");
        let (early, _) = f.at(0.3);
        assert!(
            early.lng > wellington.lng || early.lng < -150.0,
            "{early:?}"
        );
        assert!(close(f.at(1.0).0, santiago));
    }

    #[test]
    fn a_zoom_without_travel_stays_put() {
        let paris = WORLD_CAPITALS[2].at;
        let f = Flight::new(paris, 5.0, paris, STOP_ZOOM);
        let (mid, z) = f.at(0.5);
        assert!(close(mid, paris));
        assert!(z > 5.0 && z < STOP_ZOOM);
        assert!((f.at(1.0).1 - STOP_ZOOM).abs() < 1e-6);
    }

    #[test]
    fn the_tour_visits_every_stop_in_order_and_finishes() {
        assert!(WORLD_CAPITALS.len() >= 30);
        let start = WORLD_CAPITALS[0].at;
        let mut tour = Tour::new(WORLD_CAPITALS, start, STOP_ZOOM);
        let mut seen = Vec::new();
        let mut steps = 0;
        while !tour.is_finished() {
            let stop = tour.stop().unwrap();
            let (camera, zoom) = tour.advance(1.0 / 60.0);
            if seen.last() != Some(&stop.name)
                && close(camera, stop.at)
                && (zoom - STOP_ZOOM).abs() < 1e-6
            {
                seen.push(stop.name);
            }
            steps += 1;
            assert!(steps < 60 * 60 * 15, "the tour ends");
        }
        let names: Vec<_> = WORLD_CAPITALS.iter().map(|s| s.name).collect();
        assert_eq!(seen, names);
        assert_eq!(tour.progress().0, WORLD_CAPITALS.len());
    }

    #[test]
    fn a_long_frame_carries_over_into_the_next_leg() {
        let mut tour = Tour::new(WORLD_CAPITALS, WORLD_CAPITALS[0].at, STOP_ZOOM);
        tour.advance(MAX_FLIGHT_SECS + DWELL_SECS + 0.5);
        assert_eq!(tour.stop().unwrap().name, "London");
        assert!(!tour.is_finished());
    }

    #[test]
    fn resuming_where_the_tour_stopped_carries_on_mid_flight() {
        let mut tour = Tour::new(WORLD_CAPITALS, WORLD_CAPITALS[0].at, STOP_ZOOM);
        let (c, z) = tour.advance(1.0);
        let mut twin = tour.clone();
        // An echo a hair off is the same camera.
        tour.resume(LngLat::new(c.lng + 1e-7, c.lat), z + 0.001);
        assert_eq!(tour.advance(0.5), twin.advance(0.5));
        tour.resume(LngLat::new(c.lng + 20.0, c.lat), z);
        assert_ne!(tour.advance(0.5), twin.advance(0.5), "a moved map replans");
    }

    #[test]
    fn resuming_flies_from_where_the_user_left_the_map() {
        let mut tour = Tour::new(WORLD_CAPITALS, WORLD_CAPITALS[0].at, STOP_ZOOM);
        tour.advance(MAX_FLIGHT_SECS + DWELL_SECS + 1.0);
        let elsewhere = LngLat::new(10.0, 10.0);
        tour.resume_from(elsewhere, 3.0);
        let (c, z) = tour.advance(0.0);
        assert!(close(c, elsewhere) && (z - 3.0).abs() < 1e-9);
        assert_eq!(tour.stop().unwrap().name, "London");
    }
}
