// Copyright © The Daybrite Project
// SPDX-License-Identifier: MPL-2.0

//! Map Demo: the demo and on-device test app for `day-piece-map`.
//!
//! One page: a map that pans and zooms, a picker for where its style comes from, zoom buttons,
//! and a readout of what the piece reports (status, position, what the last frame drew). Every
//! control carries an id so `dayscript/demo.yaml` can drive it and read it back.
//!
//! The picker offers OpenFreeMap's five styles and VersaTiles' two, all OpenStreetMap data for
//! the whole planet served without a key, and the built-in sample: a small island drawn by hand
//! in the piece's `sample` module and served through the HTTP part's interception, so the walkthrough draws the
//! same map on every target without a network, which is what the CI screenshots need.

use day::prelude::*;
use day_piece_map::tour::{Tour, WORLD_CAPITALS};
use day_piece_map::{LngLat, MapStatus, MapView, Marker};
use std::{cell::RefCell, ops::ControlFlow, rc::Rc};
// Keep provider dependencies available for Day's automatic backend feature discovery.
use day_piece_map_apple as _;
use day_piece_map_canvas::{CanvasMapView, map, sample};
use day_piece_map_google as _;

pub mod bench;
pub mod offline;

// Typed constants for everything under resource/: https://daybrite.dev/docs/how-to/resources
day::resources!();
// The mobile and web entry point; desktop enters through src/main.rs.
day::day_start!(options: res::window_options(), root);

/// Where the map's style comes from: OpenFreeMap's five styles and VersaTiles' two, all
/// OpenStreetMap data served without a key, and the built-in sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Liberty,
    Bright,
    Positron,
    Fiord,
    Dark,
    /// VersaTiles Colorful: the Shortbread schema, so a different set of layers and sources.
    Colorful,
    ColorfulDark,
    /// The hand-drawn island served in-process.
    Sample,
    /// Liberty from the recording in the piece's test data, served in-process: the real style
    /// around the London home with no network, for the walkthrough.
    LibertyOffline,
}

impl Source {
    const ALL: [Source; 9] = [
        Source::Liberty,
        Source::Bright,
        Source::Positron,
        Source::Fiord,
        Source::Dark,
        Source::Colorful,
        Source::ColorfulDark,
        Source::Sample,
        Source::LibertyOffline,
    ];

    fn style_url(self) -> String {
        match self {
            Source::Liberty => "https://tiles.openfreemap.org/styles/liberty".to_string(),
            Source::Bright => "https://tiles.openfreemap.org/styles/bright".to_string(),
            Source::Positron => "https://tiles.openfreemap.org/styles/positron".to_string(),
            Source::Fiord => "https://tiles.openfreemap.org/styles/fiord".to_string(),
            Source::Dark => "https://tiles.openfreemap.org/styles/dark".to_string(),
            Source::Colorful => {
                "https://tiles.versatiles.org/assets/styles/colorful/style.json".to_string()
            }
            Source::ColorfulDark => {
                "https://tiles.versatiles.org/assets/styles/colorful-dark/style.json".to_string()
            }
            Source::Sample => sample::STYLE_URL.to_string(),
            Source::LibertyOffline => offline::STYLE_URL.to_string(),
        }
    }

    fn title(self) -> String {
        match self {
            Source::Liberty => res::str::source_liberty(),
            Source::Bright => res::str::source_bright(),
            Source::Positron => res::str::source_positron(),
            Source::Fiord => res::str::source_fiord(),
            Source::Dark => res::str::source_dark(),
            Source::Colorful => res::str::source_colorful(),
            Source::ColorfulDark => res::str::source_colorful_dark(),
            Source::Sample => res::str::source_sample(),
            Source::LibertyOffline => res::str::source_liberty_offline(),
        }
        .format()
    }

    /// Where to look first: Trafalgar Square, close enough to read street names, or the
    /// middle of the sample island. The recording holds the tiles around the square at zoom
    /// 15.
    fn home(self) -> (LngLat, f64) {
        match self {
            Source::Sample => (sample::HOME, 9.0),
            Source::LibertyOffline => (TRAFALGAR, 15.0),
            _ => (TRAFALGAR, 14.0),
        }
    }

    /// Two places worth a marker and a flight between them, and the box that holds both.
    fn sights(self) -> [(LngLat, String); 2] {
        match self {
            Source::Sample => [
                (sample::HOME, res::str::sight_island_center().format()),
                (sample::EAST_COAST, res::str::sight_east_coast().format()),
            ],
            _ => [
                (TRAFALGAR, res::str::sight_trafalgar_square().format()),
                (BIG_BEN, res::str::sight_elizabeth_tower().format()),
            ],
        }
    }

    /// Route this source's requests: the island always answers in-process, the recording only
    /// while it is the source, so the live styles keep reaching the network otherwise. The
    /// session holds one simulation, so the two route sets go on one.
    fn install_simulation(self) {
        let sim = day_part_http::simulation::Simulation::new();
        sample::routes(&sim);
        if self == Source::LibertyOffline {
            offline::routes(&sim);
        } else {
            sim.set_strict(false);
        }
        day_part_http::Session::global().set_simulation(Some(sim));
    }
}

const TRAFALGAR: LngLat = LngLat::new(-0.1281, 51.5080);
const BIG_BEN: LngLat = LngLat::new(-0.1246, 51.5007);

/// The languages OpenMapTiles carries names in (`name:<code>` on places, roads, water and
/// points of interest), by code and English name. A feature without a name in the chosen
/// language shows the style's own choice.
const LANGUAGES: [&str; 65] = [
    "am", "ar", "az", "be", "bg", "br", "bs", "ca", "co", "cs", "cy", "da", "de", "el", "en", "eo",
    "es", "et", "eu", "fi", "fr", "fy", "ga", "gd", "he", "hi", "hr", "hu", "hy", "id", "is", "it",
    "ja", "ka", "kk", "kn", "ko", "ku", "la", "lb", "lt", "lv", "mk", "ml", "mt", "nl", "no", "oc",
    "pl", "pt", "rm", "ro", "ru", "sk", "sl", "sq", "sr", "sv", "ta", "te", "th", "tr", "uk", "vi",
    "zh",
];

/// The language the device runs in, when the data has it: `fr-FR` picks French.
fn device_language() -> Option<String> {
    let locale = day::locale().get_untracked();
    let code = locale
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    LANGUAGES
        .iter()
        .find(|c| **c == code)
        .map(|c| (*c).to_string())
}

/// The page.
pub fn root() -> impl Piece {
    info!("Map Demo starting");
    let source = Signal::new(Source::Liberty);
    let (center, zoom) = Source::Liberty.home();
    let view = MapView::new(center, zoom);
    let canvas_view = CanvasMapView::with_view(view);
    let provider = Signal::new(Provider::Canvas);
    let world_tour = WorldTour::new(view);
    let osm = move || provider.get() == Provider::Canvas;
    let flights = Signal::new(0usize);
    // The style follows the source, once its routes are in place: the piece reloads on the
    // signal, which this effect writes after installing the simulation the load goes through.
    let style = Signal::new(String::new());
    // Choosing a source also goes to its home, so the island is in view when it is picked,
    // and puts the source's two markers down.
    Effect::new(move || {
        let src = source.get();
        flights.set(0);
        src.install_simulation();
        let (center, zoom) = src.home();
        view.jump_to(center, zoom);
        view.rotate_to(0.0);
        view.clear_markers();
        for (at, title) in src.sights() {
            view.add_marker(Marker::new(at).title(title));
        }
        view.tap.set(None);
        style.set(src.style_url());
    });

    // The title and the zoom buttons on one row, the source picker on its own, so a phone's
    // width holds them.
    let header = row((
        label(res::str::app_title())
            .font(Font::Headline)
            .id(id!(map_title)),
        spacer(),
        button(res::str::zoom_out())
            .action(move || view.zoom_by(-1.0))
            .id(id!(map_zoom_out)),
        button(res::str::zoom_in())
            .action(move || view.zoom_by(1.0))
            .id(id!(map_zoom_in)),
    ))
    .spacing(Space::S);
    // The language starts as the device's, where the data speaks it, and follows the picker.
    let language = Signal::new(device_language());
    canvas_view.set_language(language.get_untracked().as_deref());
    Effect::new(move || canvas_view.set_language(language.get().as_deref()));
    let mut languages: Vec<(Option<String>, String)> =
        vec![(None, res::str::language_default().format())];
    languages.extend(LANGUAGES.iter().map(|code| {
        (
            Some((*code).to_string()),
            res::str::language_name(*code).format(),
        )
    }));
    let source_row = move || {
        row((
            picker(
                source,
                Source::ALL
                    .iter()
                    .map(|s| (*s, s.title()))
                    .collect::<Vec<_>>(),
            )
            .menu()
            .id(id!(map_source)),
            picker(language, languages.clone())
                .menu()
                .id(id!(map_language)),
        ))
        .spacing(Space::S)
        .fit(RowFit::Wrap { run_spacing: 8.0 })
    };
    // The camera API: fly between the two sights, fit both, turn and come back north.
    let tour = world_tour.clone();
    let camera_row = row((
        button(res::str::fly())
            .action(move || {
                tour.pause();
                let n = flights.get_untracked() + 1;
                flights.set(n);
                let (at, _) = source.get_untracked().sights()[n % 2];
                view.fly_to(at, 16.0);
            })
            .id(id!(map_fly)),
        button(res::str::fit())
            .action({
                let tour = world_tour.clone();
                move || {
                    tour.pause();
                    let [(a, _), (b, _)] = source.get_untracked().sights();
                    let sw = LngLat::new(a.lng.min(b.lng), a.lat.min(b.lat));
                    let ne = LngLat::new(a.lng.max(b.lng), a.lat.max(b.lat));
                    view.fit_bounds(sw, ne, 60.0);
                }
            })
            .id(id!(map_fit)),
        button(res::str::rotate())
            .action(move || view.rotate_to(view.bearing.get_untracked() + 45.0))
            .id(id!(map_rotate)),
        button(res::str::north())
            .action(move || view.reset_north())
            .id(id!(map_north)),
        label(move || {
            let b = view.bearing.get();
            if b.abs() < 0.5 {
                res::str::bearing_north().format()
            } else {
                res::str::bearing(format!("{:.0}", (b + 360.0) % 360.0)).format()
            }
        })
        .id(id!(map_bearing)),
    ))
    .spacing(Space::S)
    .fit(RowFit::Wrap { run_spacing: 8.0 });
    // What the last tap found: a marker, the topmost feature with a name, or nothing.
    let tap = label(move || match view.tap.get() {
        None => res::str::tap_prompt().format(),
        Some(t) => {
            if let Some(id) = t.marker {
                let title = view.marker(id).map_or_default(|m| m.title);
                return res::str::tap_marker(title).format();
            }
            let features = if osm() {
                canvas_view.feature_hits.get()
            } else {
                Vec::new()
            };
            match features.first() {
                None => res::str::tap_nothing().format(),
                Some(f) => {
                    let name = f
                        .properties
                        .get("name")
                        .or_else(|| f.properties.get("class"))
                        .map_or_default(|v| match v {
                            day_piece_map_canvas::Value::String(s) => s.clone(),
                            other => format!("{other:?}"),
                        });
                    res::str::tap_feature(res::str::TapFeature {
                        layer: f.layer.clone(),
                        name,
                        count: i64::try_from(features.len()).unwrap_or(0),
                    })
                    .format()
                }
            }
        }
    })
    .id(id!(map_tap));

    let status = label(move || match view.status.get() {
        MapStatus::Loading => res::str::status_loading().format(),
        MapStatus::Ready => res::str::status_ready().format(),
        MapStatus::Failed(why) => res::str::status_failed(map_failure(&why)).format(),
    })
    .id(id!(map_status));
    let position = label(move || {
        let c = view.center.get();
        res::str::position(res::str::Position {
            lng: format!("{:.4}", c.lng),
            lat: format!("{:.4}", c.lat),
            zoom: format!("{:.2}", view.zoom.get()),
        })
        .format()
    })
    .id(id!(map_position));
    let frame = label(move || {
        if !osm() {
            return String::new();
        }
        let f = canvas_view.frame.get();
        res::str::frame(res::str::Frame {
            tiles: i64::try_from(f.bitmaps).unwrap_or(0),
            labels: i64::try_from(f.labels).unwrap_or(0),
            pending: i64::try_from(canvas_view.pending.get()).unwrap_or(0),
        })
        .format()
    })
    .id(id!(map_frame));
    column((
        header,
        provider_picker(provider),
        when(osm, source_row),
        camera_row,
        world_tour.clone().controls(),
        switch(
            move || provider.get(),
            move |selected| {
                view.tap.set(None);
                match selected {
                    Provider::Canvas => map(style, canvas_view).id(id!(map_canvas)).any(),
                    #[cfg(any(
                        all(feature = "appkit", target_os = "macos"),
                        all(feature = "uikit", target_os = "ios")
                    ))]
                    Provider::Apple => day_piece_map_apple::map(view).id(id!(map_canvas)).any(),
                    #[cfg(all(feature = "material", target_os = "android"))]
                    Provider::Google => day_piece_map_google::map(view).id(id!(map_canvas)).any(),
                }
            },
        )
        .grow(Dimension::Both),
        row((status, position))
            .spacing(Space::M)
            .fit(RowFit::Wrap { run_spacing: 4.0 }),
        // Each on its own line. The frame readout says what the canvas drew, so in a wrapping
        // row with the tap readout its width decided how tall the canvas was, and so what the
        // canvas drew next: a wider count wrapped the row, the shorter canvas drew fewer tiles,
        // the narrower count unwrapped it, and the two layouts alternated without end.
        column((frame, tap))
            .spacing(4.0)
            .align(HAlign::Leading)
            .grow(Dimension::Width),
        performance(view, provider, world_tour),
    ))
    .spacing(Space::S)
    .padding(Space::M)
}

/// Available providers follow the compiled toolkit; the shared view survives a switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Provider {
    Canvas,
    #[cfg(any(
        all(feature = "appkit", target_os = "macos"),
        all(feature = "uikit", target_os = "ios")
    ))]
    Apple,
    #[cfg(all(feature = "material", target_os = "android"))]
    Google,
}

impl Provider {
    fn title(self) -> String {
        match self {
            Provider::Canvas => res::str::map_provider_osm(),
            #[cfg(any(
                all(feature = "appkit", target_os = "macos"),
                all(feature = "uikit", target_os = "ios")
            ))]
            Provider::Apple => res::str::map_provider_apple(),
            #[cfg(all(feature = "material", target_os = "android"))]
            Provider::Google => res::str::map_provider_google(),
        }
        .format()
    }
}
fn provider_picker(provider: Signal<Provider>) -> impl Piece {
    let choices = [
        (Provider::Canvas, res::str::map_provider_osm()),
        #[cfg(any(
            all(feature = "appkit", target_os = "macos"),
            all(feature = "uikit", target_os = "ios")
        ))]
        (Provider::Apple, res::str::map_provider_apple()),
        #[cfg(all(feature = "material", target_os = "android"))]
        (Provider::Google, res::str::map_provider_google()),
    ];
    let multiple = choices.len() > 1;
    when(
        move || multiple,
        move || {
            picker(provider, choices.clone())
                .segmented()
                .id(day::id!(map_provider))
        },
    )
}
fn map_failure(code: &str) -> String {
    match code {
        "missing-api-key" => res::str::map_missing_api_key(),
        "play-services-unavailable" => res::str::map_play_services_unavailable(),
        _ => res::str::map_load_failed(),
    }
    .format()
}

/// The comparison panel: a readout of what the process spends once a second, and a button that
/// tours the map and keeps each provider's last result.
fn performance(view: MapView, provider: Signal<Provider>, world_tour: WorldTour) -> impl Piece {
    let live = Signal::new(String::new());
    let sampler = day::task(async move {
        let mut last = bench::Counters::now();
        loop {
            day::sleep(1000).await;
            let now = bench::Counters::now();
            let r = bench::rates(last, now);
            last = now;
            live.set(
                res::str::perf_live(res::str::PerfLive {
                    cpu: format!("{:.0}", r.cpu_percent),
                    memory: format!("{:.0}", bench::memory_mb().unwrap_or(0.0)),
                    canvas: format!("{:.0}", r.canvas_fps),
                })
                .format(),
            );
        }
    });
    Scope::current().on_cleanup(move || sampler.abort());
    let left = Signal::new(0i64);
    let results: Signal<Vec<(Provider, String)>> = Signal::new(Vec::new());
    let running: std::rc::Rc<std::cell::RefCell<Option<day::frame::FrameHandle>>> =
        std::rc::Rc::default();
    let start = move || {
        if left.get_untracked() > 0 {
            return;
        }
        // The benchmark has its own path, and two tours would fight over the camera.
        world_tour.pause();
        let which = provider.get_untracked();
        let handle = bench::tour(view, left, move |r| {
            let line = res::str::benchmark_result(res::str::BenchmarkResult {
                provider: which.title(),
                fps: format!("{:.0}", r.screen_fps),
                canvas: format!("{:.0}", r.rates.canvas_fps),
                cpu: format!("{:.0}", r.rates.cpu_percent),
                memory: format!("{:.0}", r.peak_mb),
            })
            .format();
            info!("benchmark: {line}");
            let mut all = results.get_untracked();
            all.retain(|(p, _)| *p != which);
            all.push((which, line));
            results.set(all);
        });
        *running.borrow_mut() = Some(handle);
    };

    column((
        row((
            button(move || {
                let n = left.get();
                if n > 0 {
                    res::str::benchmark_running(n).format()
                } else {
                    res::str::benchmark().format()
                }
            })
            .action(start)
            .id(id!(map_benchmark)),
            label(move || live.get())
                .font(Font::Caption)
                .tabular()
                .id(id!(map_perf_live)),
        ))
        .spacing(Space::M)
        .fit(RowFit::Wrap { run_spacing: 4.0 }),
        label(move || {
            results
                .get()
                .iter()
                .map(|(_, line)| line.clone())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .font(Font::Caption)
        .tabular()
        .id(id!(map_benchmark_results)),
    ))
    .spacing(Space::XS)
}

/// The World Tour: flies the shared camera through the world's capitals, a step each display
/// frame, so every provider follows the same path. Its button starts and pauses the tour, and
/// a gesture on the map pauses it too. It resumes where it stopped, or flies on from wherever
/// the user left the map.
#[derive(Clone)]
struct WorldTour {
    view: MapView,
    running: Signal<bool>,
    /// The stop it is heading for or showing: its name, number and the number of stops.
    stop: Signal<Option<(String, usize, usize)>>,
    tour: Rc<RefCell<Option<Tour>>>,
    frames: Rc<RefCell<Option<day::frame::FrameHandle>>>,
}

impl WorldTour {
    fn new(view: MapView) -> WorldTour {
        let tour = WorldTour {
            view,
            running: Signal::new(false),
            stop: Signal::new(None),
            tour: Rc::default(),
            frames: Rc::default(),
        };
        // A gesture on the map takes the camera over from the tour.
        let paused = tour.clone();
        day::reactive::bind_seeded(
            view.gesture.get_untracked(),
            move || view.gesture.get(),
            move |_: &u64| paused.pause(),
        );
        tour
    }

    fn pause(&self) {
        drop(self.frames.borrow_mut().take());
        self.running.set(false);
    }

    fn toggle(&self) {
        if self.running.get_untracked() {
            self.pause();
            return;
        }
        let (center, zoom) = (
            self.view.center.get_untracked(),
            self.view.zoom.get_untracked(),
        );
        {
            let mut slot = self.tour.borrow_mut();
            match slot.as_mut() {
                Some(tour) if !tour.is_finished() => tour.resume(center, zoom),
                _ => *slot = Some(Tour::new(WORLD_CAPITALS, center, zoom)),
            }
        }
        self.run();
    }

    fn run(&self) {
        let (view, tour, running, stop) = (self.view, self.tour.clone(), self.running, self.stop);
        let handle = day::frame::subscribe(move |frame| {
            let mut slot = tour.borrow_mut();
            let Some(tour) = slot.as_mut() else {
                return ControlFlow::Break(());
            };
            // A stall (the app in the background, say) resumes rather than skipping ahead.
            let (center, zoom) = tour.advance(frame.delta.as_secs_f64().min(0.25));
            view.jump_to(center, zoom);
            let (index, count) = tour.progress();
            let next = tour.stop().map(|s| (s.name.to_owned(), index + 1, count));
            if next != stop.get_untracked() {
                stop.set(next);
            }
            if tour.is_finished() {
                running.set(false);
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        });
        *self.frames.borrow_mut() = Some(handle);
        self.running.set(true);
    }

    fn controls(self) -> impl Piece {
        let (running, stop) = (self.running, self.stop);
        let tour = self;
        row((
            button(res::str::world_tour())
                .icon(move || {
                    if running.get() {
                        crate::res::vectors::pause_fill.symbol()
                    } else {
                        crate::res::vectors::play_fill.symbol()
                    }
                })
                .action(move || tour.toggle())
                .id(id!(map_world_tour)),
            label(move || {
                stop.get().map_or_else(String::new, |(name, index, count)| {
                    res::str::world_tour_stop(res::str::WorldTourStop {
                        name,
                        index: i64::try_from(index).unwrap_or(0),
                        count: i64::try_from(count).unwrap_or(0),
                    })
                    .format()
                })
            })
            .tabular()
            .id(id!(map_tour_stop)),
            spacer(),
        ))
        .spacing(Space::S)
    }
}
