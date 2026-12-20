// Copyright © The Daybrite Project
// SPDX-License-Identifier: MPL-2.0

//! The piece: a canvas showing the map, the state an app shares with it, and the gestures
//! that move it.
//!
//! Loading is a tree of tasks on the UI thread (docs/async.md): the style first, then its
//! sources in parallel and its sprite, then every tile a frame asks for. Each arrival writes
//! the shared state and notifies the repaint trigger, which the canvas's draw closure tracks,
//! so a frame re-records when the next tile lands and never earlier. The draw closure itself
//! only reads: it notes which tiles the camera needs and spawns their fetches, and the fetches
//! write when they complete.

use crate::camera::{Camera, LngLat};
use crate::render::{self, FeatureHit, Pass, RenderTile, Scene, Sprite, Stats, TileData};
use crate::source::{SourceSpec, TileId, TileSource};
use crate::style::Style;
use crate::{Error, mvt, pinch, source};
use day_geometry::{Affine, Angle, Color, Point, Rect, Size};
use day_pieces::prelude::*;
use day_pieces::{Draw, IntoReactive, TextStyle};
use day_reactive::{Signal, Trigger};
use day_spec::{DragPhase, Shape, TextAnchor};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

pub use day_piece_map::{CameraTarget, MapStatus, Marker, MarkerId};

/// Canvas renderer diagnostics and label configuration alongside a shared camera/annotation view.
#[derive(Clone, Copy)]
pub struct CanvasMapView {
    pub common: day_piece_map::MapView,
    pub pending: Signal<usize>,
    pub frame: Signal<Stats>,
    pub language: Signal<Option<String>>,
    /// Basemap features at the last shared tap; empty for marker taps.
    /// The tap itself is reported only through `common.tap`.
    pub feature_hits: Signal<Vec<FeatureHit>>,
}
impl CanvasMapView {
    pub fn new(center: LngLat, zoom: f64) -> Self {
        Self::with_view(day_piece_map::MapView::new(center, zoom))
    }
    /// Add renderer-specific state to a shared map. Keep this value alongside the shared
    /// view and pass the same value to `map`; constructing another wrapper creates fresh state.
    pub fn with_view(common: day_piece_map::MapView) -> Self {
        Self {
            common,
            pending: Signal::new(0),
            frame: Signal::new(Stats::default()),
            language: Signal::new(None),
            feature_hits: Signal::new(Vec::new()),
        }
    }
    pub fn set_language(&self, language: Option<&str>) {
        self.language.set(language.map(str::to_string));
    }
}
const TAP_ZOOM_SECS: f64 = 0.3;
const TURN_SECS: f64 = 0.5;
/// The marker that lets a string literal be a style (`map("<https://…",> view)`), next to the
/// `String`, `Signal<String>` and closure forms `IntoReactive` already covers.
pub struct StyleText;

impl IntoReactive<String, StyleText> for &str {
    fn into_reactive(self) -> day_pieces::Reactive<String> {
        day_pieces::Reactive::Const(self.to_string())
    }
}

/// A map of `style` showing `view`. `style` is the URL of a MapLibre style document, or the
/// document itself when the string starts with `{`; a reactive style (a `Signal<String>` or a
/// closure) reloads the map when it changes, which is how an app switches between a light and
/// a dark style.
pub fn map<M>(
    style: impl IntoReactive<String, M>,
    view: CanvasMapView,
) -> day_pieces::Decorated<impl Piece> {
    map_with_client(style, view, day_part_http::Client::new())
}

static FRAMES_RECORDED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many map frames the canvas has recorded in this process, for a frame-rate readout.
pub fn frames_recorded() -> u64 {
    FRAMES_RECORDED.load(std::sync::atomic::Ordering::Relaxed)
}

/// How many decoded tiles a map keeps before it drops the ones farthest from the view. A dense
/// city tile decodes to several megabytes, so phones and tablets, which a 2 GB device shares
/// with everything else, keep a quarter as many.
const TILE_CACHE: usize = if MOBILE { 64 } else { 256 };
/// How many rasterized screen tiles a map keeps; a 2x raster of a 512-point tile is 4 MB.
const RASTER_CACHE: usize = if MOBILE { 16 } else { 32 };
const MOBILE: bool = cfg!(any(
    target_os = "ios",
    target_os = "android",
    target_env = "ohos"
));
/// How many rasters render in one display frame's turn: each is a synchronous paint on the UI
/// thread, so a queue of them is spread across frames rather than stalling one.
const RASTER_PARALLEL: usize = 1;
/// Pixels per point of a raster. Day does not report the window's scale to a piece, and 2x is
/// crisp on every dense screen and only oversampled on a plain one.
const RASTER_SCALE: f64 = 2.0;
/// A raster paint slower than this, averaged over `SLOW_PAINT_SAMPLES` paints, moves a device
/// to 1x rasters.
const SLOW_PAINT_MS: f64 = 150.0;
const SLOW_PAINT_SAMPLES: usize = 6;
/// The deepest display zoom rasters are made for; the camera stops there too.
const RASTER_MAX_ZOOM: u8 = 22;
/// The glide after a swipe: the velocity at release decays by this factor every millisecond,
/// `UIScrollView`'s normal deceleration rate and the feel of Apple Maps.
const FLING_DECAY_PER_MS: f64 = 0.998;
/// A release slower than this, in points per second, is a stop, not a swipe.
const FLING_MIN_SPEED: f64 = 60.0;
/// A finger still for this long, in seconds, when it lifts was at rest, and nothing glides.
const FLING_REST: f64 = 0.1;
/// The glide ends below this speed, in points per second.
const FLING_STOP_SPEED: f64 = 2.0;
/// The fastest glide, in points per second; a flick past this is clamped.
const FLING_MAX_SPEED: f64 = 5000.0;
/// The time step, in seconds, over which a release velocity is turned into world units.
const FLING_STEP: f64 = 1e-3;
/// How far the view may move, as a fraction of its shorter side, before labels are placed
/// again.
const LABEL_SHIFT: f64 = 0.25;
/// The fewest frames between two label placements while the view keeps changing.
const LABEL_FRAMES: u64 = 6;
/// How many zoom levels below the display zoom rasters are cut. Zero: one raster per screen
/// tile. Painting runs off the UI thread on the toolkits that can, and a raster's cost is in
/// its paths rather than its pixels, so smaller rasters would repaint every road that crosses
/// a tile once per piece.
const RASTER_SUBDIVIDE: u8 = 0;

enum Slot {
    Loading,
    Loaded(Arc<TileData>),
    /// The source has no such tile, or it failed: nothing to draw and nothing to retry this
    /// session.
    Missing,
}

struct State {
    client: day_part_http::Client,
    style: Option<Arc<Style>>,
    sources: HashMap<String, Rc<dyn TileSource>>,
    tiles: HashMap<(String, TileId), Slot>,
    sprite: Option<Rc<Sprite>>,
    size: Size,
    /// A drag's translation at its last event, so each event applies only its own movement.
    drag_last: Point,
    /// When a drag or a two-finger pan last moved the map, in seconds on the gesture clock. A
    /// finger that then stays put before it lifts has stopped the map, whatever velocity the
    /// platform's recognizer still reports for it.
    moved_at: f64,
    /// The pinch in progress; `None` between pinches, which is also how a lone wheel event (no
    /// `Began`) is told from a gesture.
    pinch: Option<pinch::Track>,
    /// A bracketed two-finger pan is in progress. Its events move the map with the fingers, so
    /// a pinch delivered alongside it leaves the fingers' midpoint to the pan.
    panning: bool,
    /// The view a gesture moved to since the last frame, applied once per display frame: a
    /// trackpad reports faster than a frame can be recorded and replayed, and recording every
    /// event is what makes a pan lag behind the finger.
    pending: Option<Camera>,
    /// The frame request that will apply `pending`; dropping it cancels.
    frame: Option<day_core::frame::FrameHandle>,
    /// The base pass of each screen tile, rasterized once and blitted every frame.
    rasters: HashMap<TileId, Raster>,
    /// Screen tiles whose raster is wanted and not yet rendering, nearest the center first.
    raster_queue: Vec<(TileId, DataTiles)>,
    /// Rasters being rendered right now.
    rendering: usize,
    /// The frame request that will start the next queued rasters, and the frame it was made
    /// on: a toolkit that delivers no frames (the mock) gets the pump from a later draw instead.
    pump: Option<(day_core::frame::FrameHandle, u64)>,
    /// Frames drawn, the clock rasters are evicted by.
    frame_no: u64,
    /// Bumped when a tile or the sprite arrives: the labels are placed again.
    tiles_version: u64,
    /// The placed labels of the last placement, as one bitmap the frames blit.
    labels: Option<LabelLayer>,
    /// A label placement is being painted.
    labels_rendering: bool,
    /// The frame the last placement started on, so a zoom in progress re-places at a bounded
    /// rate rather than every frame.
    labels_placed_at: u64,
    /// The frame request that re-checks the labels after a placement came too soon.
    retry: Option<day_core::frame::FrameHandle>,
    /// How many tiles the last placement drew from: more tiles now means place again at once.
    labels_tiles: usize,
    /// The fling in progress; dropping it stops the glide.
    fling: Option<day_core::frame::FrameHandle>,
    /// Pixels per point of the rasters: `RASTER_SCALE` until this device proves too slow for it.
    raster_scale: f64,
    /// The last few raster paint times, for that decision.
    paint_samples: Vec<f64>,
    /// The zoom glide after a pinch; dropping it stops it.
    zoom_fling: Option<day_core::frame::FrameHandle>,
    /// The bearing when a twist began; `None` between twists, which is also how a lone
    /// trackpad tick is told from a gesture.
    rotate_base: Option<f64>,
    /// The twist has passed its dead zone and is turning the map.
    rotating: bool,
    /// A flight or turn in progress; dropping it stops it where it is.
    animation: Option<day_core::frame::FrameHandle>,
    /// The last single tap, waiting to learn whether a second one makes it a double.
    last_tap: Option<Point>,
    /// When that tap landed (`frame::now_secs`), for the drag that may follow it.
    last_tap_at: f64,
    /// A one-finger zoom in progress (a tap, then a drag from the same spot): the zoom it
    /// started from and the point it zooms about.
    tap_zoom: Option<(f64, Point)>,
    /// The frames counting down to reporting that tap as a single one.
    tap_timer: Option<day_core::frame::FrameHandle>,
    /// The data tiles the last frame drew from, for the tap's feature query.
    frame_tiles: Vec<RenderTile>,
    /// The last move request carried out.
    request_serial: u64,
}

/// The labels and icons placed for one view, rendered to a bitmap: frames blit it where its
/// world rectangle lands, and a new placement is made when the view has moved far enough,
/// zoomed, or gained tiles. Text stays crisp while panning and scales between placements
/// while zooming.
struct LabelLayer {
    bitmap: day_core::Bitmap,
    /// The view the labels were placed for; a frame maps that view's screen onto its own.
    camera: Camera,
    tiles_version: u64,
}

/// The loaded tile of each source that covers a screen tile.
type DataTiles = Vec<(String, Arc<TileData>)>;

/// One screen tile's base pass as a bitmap, and what it was rendered from.
struct Raster {
    /// The data tile of each source it was drawn from; a closer tile arriving makes it stale.
    data: Vec<(String, TileId)>,
    bitmap: Option<day_core::Bitmap>,
    /// Rendering, or queued to.
    pending: bool,
    /// The last frame that drew it.
    used: u64,
}

struct Shared {
    state: RefCell<State>,
    view: CanvasMapView,
    credits: Signal<Vec<crate::attribution::Credit>>,
    repaint: Trigger,
    /// The window's frame clock, captured while the piece is built (docs/frames.md).
    clock: day_core::frame::FrameClock,
    /// Cleared when the piece is torn down, so an answer arriving afterwards is dropped.
    alive: Cell<bool>,
    /// Bumped when the style changes, so an answer for the previous style is dropped.
    generation: Cell<u64>,
}

impl Shared {
    /// Whether an answer started under `generation` still has a map to land in.
    fn current(&self, generation: u64) -> bool {
        self.alive.get() && self.generation.get() == generation
    }

    /// Forget everything loaded for the previous style.
    fn reset(&self) {
        self.generation.set(self.generation.get() + 1);
        let mut st = self.state.borrow_mut();
        st.style = None;
        st.sources.clear();
        st.tiles.clear();
        st.sprite = None;
        st.rasters.clear();
        st.raster_queue.clear();
        st.labels = None;
        st.labels_tiles = 0;
        drop(st);
        self.view.common.status.set(MapStatus::Loading);
        self.view.common.attribution.set(String::new());
        self.view.feature_hits.set(Vec::new());
        self.credits.set(Vec::new());
        self.view.pending.set(0);
        self.repaint.notify();
    }
}

/// [`map`] fetching through `client`, which is how a test intercepts the network
/// (`day_part_http::simulation::Simulation`) and how an app shares a client's cookies,
/// cache or headers with its map.
pub fn map_with_client<M>(
    style: impl IntoReactive<String, M>,
    view: CanvasMapView,
    client: day_part_http::Client,
) -> day_pieces::Decorated<impl Piece> {
    let style = style.into_reactive();
    let shared = Rc::new(Shared {
        state: RefCell::new(State {
            client,
            style: None,
            sources: HashMap::new(),
            tiles: HashMap::new(),
            sprite: None,
            size: Size::new(1.0, 1.0),
            drag_last: Point::ZERO,
            moved_at: 0.0,
            pinch: None,
            panning: false,
            pending: None,
            frame: None,
            rasters: HashMap::new(),
            raster_queue: Vec::new(),
            rendering: 0,
            pump: None,
            frame_no: 0,
            tiles_version: 0,
            labels: None,
            labels_rendering: false,
            labels_placed_at: 0,
            retry: None,
            labels_tiles: 0,
            fling: None,
            raster_scale: RASTER_SCALE,
            paint_samples: Vec::new(),
            zoom_fling: None,
            rotate_base: None,
            rotating: false,
            animation: None,
            last_tap: None,
            last_tap_at: 0.0,
            tap_zoom: None,
            tap_timer: None,
            frame_tiles: Vec::new(),
            request_serial: view.common.request.get_untracked().map_or(0, |r| r.serial),
        }),
        view,
        credits: Signal::new(Vec::new()),
        repaint: Trigger::new(),
        clock: day_core::frame::FrameClock::current(),
        alive: Cell::new(true),
        generation: Cell::new(0),
    });
    {
        let shared = shared.clone();
        day_reactive::Scope::current().on_cleanup(move || {
            shared.alive.set(false);
            let mut state = shared.state.borrow_mut();
            stop_motion(&mut state);
            state.tap_timer = None;
            state.frame = None;
            state.pump = None;
            state.retry = None;
        });
    }
    {
        // The style is tracked here and nowhere else: a change reloads, a frame never does.
        let shared = shared.clone();
        day_reactive::Effect::new(move || {
            let url = style.get();
            let language = shared.view.language.get();
            shared.reset();
            load_style(shared.clone(), url, language);
        });
    }

    {
        // Flights and turns the app asks for (`MapView::fly_to` and friends).
        let shared = shared.clone();
        day_reactive::Effect::new(move || {
            let Some(request) = shared.view.common.request.get() else {
                return;
            };
            if shared.state.borrow().request_serial == request.serial {
                return;
            }
            shared.state.borrow_mut().request_serial = request.serial;
            let from = camera_now(&shared);
            let target = match request.target {
                CameraTarget::View {
                    center,
                    zoom,
                    bearing,
                } => Camera::with_bearing(center, zoom, bearing.unwrap_or(from.bearing), from.size),
                CameraTarget::Bounds { sw, ne, padding } => {
                    Camera::fitting(sw, ne, from.size, padding)
                }
            };
            animate_to(&shared, target, request.duration);
        });
    }

    let draw = {
        let shared = shared.clone();
        move |d: &mut Draw, size: Size| draw_frame(&shared, d, size)
    };
    let on_drag = {
        let shared = shared.clone();
        move |drag: Drag| {
            if drag.phase == DragPhase::Began {
                shared.view.common.note_gesture();
            }
            if tap_zoom_by(&shared, drag) {
                return;
            }
            if !shared.view.common.interaction.get_untracked().pan {
                return;
            }
            let delta = {
                let mut st = shared.state.borrow_mut();
                if drag.phase == DragPhase::Began {
                    st.drag_last = drag.translation;
                    Point::ZERO
                } else {
                    let d = Point::new(
                        drag.translation.x - st.drag_last.x,
                        drag.translation.y - st.drag_last.y,
                    );
                    st.drag_last = drag.translation;
                    d
                }
            };
            match drag.phase {
                DragPhase::Began => begin_touch(&shared),
                DragPhase::Changed => {}
                DragPhase::Ended => {
                    pan_by(&shared, delta, true);
                    end_touch(&shared, drag.velocity);
                    return;
                }
            }
            pan_by(&shared, delta, false);
        }
    };
    let on_pan = {
        let shared = shared.clone();
        move |pan: Pan| {
            // A wheel tick is a lone `Changed`: each one counts.
            if pan.phase == DragPhase::Began
                || (pan.phase == DragPhase::Changed && !shared.state.borrow().panning)
            {
                shared.view.common.note_gesture();
            }
            match pan.phase {
                DragPhase::Began => shared.state.borrow_mut().panning = true,
                DragPhase::Changed => {}
                DragPhase::Ended => shared.state.borrow_mut().panning = false,
            }
            if !shared.view.common.interaction.get_untracked().pan {
                return;
            }
            // A two-finger pan is bracketed and glides like a drag; a wheel tick is a lone
            // `Changed` and the platform adds its own momentum.
            match pan.phase {
                DragPhase::Began => begin_touch(&shared),
                DragPhase::Changed => {}
                DragPhase::Ended => {
                    pan_by(&shared, pan.delta, true);
                    end_touch(&shared, pan.velocity);
                    return;
                }
            }
            pan_by(&shared, pan.delta, false);
        }
    };
    let on_pinch = {
        let shared = shared.clone();
        move |pinch: Pinch| {
            let interaction = shared.view.common.interaction.get_untracked();
            if !interaction.zoom {
                shared.state.borrow_mut().pinch = None;
                return;
            }
            // A lone wheel event is a `Changed` with no pinch begun: each one counts.
            if pinch.phase == DragPhase::Began
                || (pinch.phase == DragPhase::Changed && shared.state.borrow().pinch.is_none())
            {
                shared.view.common.note_gesture();
            }
            let now = day_core::frame::now_secs();
            let (step, glide) = {
                let mut st = shared.state.borrow_mut();
                match pinch.phase {
                    // Nothing moves yet: the scale counts from here.
                    DragPhase::Began => {
                        stop_motion(&mut st);
                        st.pinch = Some(pinch::Track::began(pinch.location));
                        return;
                    }
                    DragPhase::Changed => match st.pinch.as_mut() {
                        Some(track) => (track.update(now, pinch.scale, pinch.location), None),
                        // A lone wheel event: the scale is this event's own factor.
                        None => (pinch::Step::lone(pinch.scale), None),
                    },
                    DragPhase::Ended => {
                        let Some(mut track) = st.pinch.take() else {
                            return;
                        };
                        let step = track.end(pinch.scale, pinch.location);
                        let velocity = track.release_velocity(now);
                        (step, pinch::Glide::new(track.scale(), velocity))
                    }
                }
            };
            // The map stays under the fingers: it moves with their midpoint and zooms about it.
            let follows = interaction.pan && !shared.state.borrow().panning;
            let mut camera = camera_now(&shared);
            if follows {
                camera = camera.panned(step.moved);
            }
            let zoom = gesture_zoom(camera.zoom, camera.zoom + step.factor.log2());
            move_to(&shared, camera.zoomed_about(zoom, pinch.location));
            if let Some(glide) = glide {
                glide_zoom(&shared, glide, pinch.location);
            }
        }
    };
    let on_tap = {
        let shared = shared.clone();
        move |point: Point| tap_at(&shared, point)
    };
    let on_rotate = {
        let shared = shared.clone();
        move |r: Rotate| {
            if shared.view.common.interaction.get_untracked().rotate {
                if r.phase == DragPhase::Began {
                    shared.view.common.note_gesture();
                }
                rotate_by(&shared, r.phase, r.rotation.radians(), r.location);
            }
        }
    };
    canvas(draw)
        .on_drag(on_drag)
        .on_pan(on_pan)
        .on_pinch(on_pinch)
        .on_rotate(on_rotate)
        .on_tap_at(on_tap)
        .overlay_aligned(
            Alignment::BottomLeading,
            crate::attribution::strip(shared.credits),
        )
}

/// A two-finger twist (`Decorate::on_rotate`): the map turns about the fingers once the twist
/// has committed past a small dead zone (fingers turn a little in every pinch), and a twist
/// that ends within a few degrees of north settles on north.
fn rotate_by(shared: &Rc<Shared>, phase: DragPhase, rotation: f64, location: Point) {
    let degrees = rotation.to_degrees();
    let bearing = {
        let current = camera_now(shared).bearing;
        let mut st = shared.state.borrow_mut();
        match phase {
            DragPhase::Began => {
                st.rotate_base = Some(current);
                st.rotating = false;
                return;
            }
            DragPhase::Changed => match st.rotate_base {
                Some(base) => {
                    if !st.rotating {
                        if degrees.abs() < ROTATE_DEAD_ZONE {
                            return;
                        }
                        st.rotating = true;
                        st.fling = None;
                        st.animation = None;
                    }
                    // The dead zone is taken out, so the map starts turning from where it is.
                    // The content follows the fingers, and content turned clockwise is a heading
                    // turned counter-clockwise, hence the subtraction.
                    base - (degrees - ROTATE_DEAD_ZONE.copysign(degrees))
                }
                // A lone trackpad tick: the angle is this event's own.
                None => current - degrees,
            },
            DragPhase::Ended => {
                let b = match st.rotate_base {
                    Some(base) if st.rotating => {
                        base - (degrees - ROTATE_DEAD_ZONE.copysign(degrees))
                    }
                    _ => current,
                };
                st.rotate_base = None;
                st.rotating = false;
                b
            }
        }
    };
    let camera = camera_now(shared);
    let turned = camera.turned_about(bearing, location);
    if phase == DragPhase::Ended && crate::camera::wrap_bearing(bearing).abs() < NORTH_SNAP {
        animate_to(shared, turned.turned(0.0), TURN_SECS);
        return;
    }
    move_to(shared, turned);
}

/// A twist ending within this many degrees of north snaps to it.
const NORTH_SNAP: f64 = 5.0;
/// A twist turns the map only once it has passed this many degrees, so the slight turn in
/// every pinch leaves north where it was.
const ROTATE_DEAD_ZONE: f64 = 4.0;

/// Stop every glide and flight: a finger came down, or a new gesture began.
fn stop_motion(st: &mut State) {
    st.fling = None;
    st.zoom_fling = None;
    st.animation = None;
}

/// Carry a pinch on after the fingers lift, about the point they left: every frame zooms by
/// the factor the glide's scale changed by, until the glide ends or the zoom reaches a limit.
#[expect(
    clippy::float_cmp,
    reason = "an unchanged zoom is detected by exact equality with the value it was computed from"
)]
fn glide_zoom(shared: &Rc<Shared>, mut glide: pinch::Glide, anchor: Point) {
    let shared2 = shared.clone();
    let handle = shared.clock.subscribe(move |frame| {
        let dt = frame.delta.as_secs_f64();
        if dt <= 0.0 {
            return std::ops::ControlFlow::Continue(());
        }
        let Some(factor) = glide.step(dt) else {
            return std::ops::ControlFlow::Break(());
        };
        let camera = camera_now(&shared2);
        let zoom = gesture_zoom(camera.zoom, camera.zoom + factor.log2());
        let target = camera.zoomed_about(zoom, anchor);
        if target.zoom == camera.zoom {
            return std::ops::ControlFlow::Break(());
        }
        // This is a display frame already, so the camera moves now. An event that arrived since
        // the last frame has a camera waiting to be applied, and the glide joins it.
        let waiting = shared2.state.borrow().pending.is_some();
        if waiting {
            move_to(&shared2, target);
        } else {
            show(&shared2, target);
        }
        std::ops::ControlFlow::Continue(())
    });
    shared.state.borrow_mut().zoom_fling = Some(handle);
}

/// The zoom a gesture moves to from `from` when it asks for `to`: no further out than
/// [`GESTURE_MIN_ZOOM`]. A view the app has set below that zoom stays where it is until a
/// gesture zooms it in.
fn gesture_zoom(from: f64, to: f64) -> f64 {
    to.max(GESTURE_MIN_ZOOM.min(from))
}

/// The furthest out a pinch, a wheel or a one-finger zoom takes the map: the world 1024 points
/// wide, which is where Apple Maps stops. `MapView::zoom_by`, `fly_to` and the rest of the
/// camera API reach every zoom down to zero.
const GESTURE_MIN_ZOOM: f64 = 1.0;

/// A tap: a second one within `DOUBLE_TAP_SECS` and `DOUBLE_TAP_SLOP` points zooms in a level
/// about the spot; otherwise, once that window has passed, the tap is reported with what was
/// under it.
fn tap_at(shared: &Rc<Shared>, point: Point) {
    // The window is counted in display frames, the clock gestures already run on: a second tap
    // while the first one's timer is still running, and close to it, is a double tap.
    let double = {
        let mut st = shared.state.borrow_mut();
        let double = st.tap_timer.is_some()
            && st.last_tap.is_some_and(|p| {
                ((p.x - point.x).powi(2) + (p.y - point.y).powi(2)).sqrt() <= DOUBLE_TAP_SLOP
            });
        st.tap_timer = None;
        st.last_tap = if double { None } else { Some(point) };
        st.last_tap_at = day_core::frame::now_secs();
        double
    };
    if double && shared.view.common.interaction.get_untracked().zoom {
        shared.view.common.note_gesture();
        let camera = camera_now(shared);
        let target = camera.zoomed_about((camera.zoom + 1.0).round(), point);
        animate_to(shared, target, TAP_ZOOM_SECS);
        return;
    }
    let shared2 = shared.clone();
    let mut elapsed = 0.0;
    let handle = shared.clock.subscribe(move |frame| {
        elapsed += frame.delta.as_secs_f64();
        if elapsed < DOUBLE_TAP_SECS {
            return std::ops::ControlFlow::Continue(());
        }
        shared2.state.borrow_mut().tap_timer = None;
        report_tap(&shared2, point);
        std::ops::ControlFlow::Break(())
    });
    shared.state.borrow_mut().tap_timer = Some(handle);
}

/// Two taps this close in time and space are a double tap.
const DOUBLE_TAP_SECS: f64 = 0.3;
const DOUBLE_TAP_SLOP: f64 = 30.0;

/// The one-finger zoom of the native maps: tap, touch again at the same spot and drag up or
/// down without lifting. Returns whether `drag` belongs to such a gesture, in which case it
/// zooms and must not pan.
///
/// A drag starts the gesture when it begins within [`TAP_ZOOM_SECS_AFTER_TAP`] of a tap and
/// [`DOUBLE_TAP_SLOP`] points of it. The map zooms about the tapped spot, one level for every
/// [`TAP_ZOOM_POINTS_PER_LEVEL`] points of vertical travel, in the direction the platform's own
/// map uses.
fn tap_zoom_by(shared: &Rc<Shared>, drag: Drag) -> bool {
    let zoom = {
        let mut st = shared.state.borrow_mut();
        if drag.phase == DragPhase::Began {
            // Where the finger came down, not where the recognizer noticed it had moved.
            let start = Point::new(
                drag.location.x - drag.translation.x,
                drag.location.y - drag.translation.y,
            );
            let follows_a_tap = st.last_tap.is_some_and(|tap| {
                day_core::frame::now_secs() - st.last_tap_at <= TAP_ZOOM_SECS_AFTER_TAP
                    && ((tap.x - start.x).powi(2) + (tap.y - start.y).powi(2)).sqrt()
                        <= DOUBLE_TAP_SLOP
            });
            st.tap_zoom = None;
            if !follows_a_tap || !shared.view.common.interaction.get_untracked().zoom {
                return false;
            }
            // The first tap is part of this gesture, not a tap on the map.
            let anchor = st.last_tap.take().unwrap_or(start);
            st.tap_timer = None;
            stop_motion(&mut st);
            drop(st);
            let base = camera_now(shared).zoom;
            shared.state.borrow_mut().tap_zoom = Some((base, anchor));
            return true;
        }
        let Some((base, anchor)) = st.tap_zoom else {
            return false;
        };
        if drag.phase == DragPhase::Ended {
            st.tap_zoom = None;
        }
        (
            base + TAP_ZOOM_DIRECTION * drag.translation.y / TAP_ZOOM_POINTS_PER_LEVEL,
            anchor,
        )
    };
    let camera = camera_now(shared);
    let level = gesture_zoom(camera.zoom, zoom.0);
    move_to(shared, camera.zoomed_about(level, zoom.1));
    true
}

/// A drag that begins this soon after a tap, at the same spot, is a one-finger zoom. Longer than
/// the double-tap window: the finger comes down inside that window, and the drag is recognized
/// only once it has moved.
const TAP_ZOOM_SECS_AFTER_TAP: f64 = 0.5;
/// The vertical travel, in points, that changes the zoom by one level.
const TAP_ZOOM_POINTS_PER_LEVEL: f64 = 120.0;
/// Which way zooms in. Apple's maps zoom in as the finger moves up; Google's as it moves down.
/// Each platform keeps the direction its users already know.
const TAP_ZOOM_DIRECTION: f64 = if cfg!(target_os = "android") {
    1.0
} else {
    -1.0
};

/// Report a single tap: the marker under it, else the features the last frame drew there.
fn report_tap(shared: &Rc<Shared>, point: Point) {
    let camera = camera_now(shared);
    let location = camera.unproject(point);
    let marker = shared
        .view
        .common
        .markers
        .get_untracked()
        .iter()
        .rev()
        .find(|(_, m)| marker_hit(&camera, m, point))
        .map(|(id, _)| *id);
    let features = if marker.is_some() {
        Vec::new()
    } else {
        let st = shared.state.borrow();
        match &st.style {
            Some(style) => render::features_at(style, &camera, &st.frame_tiles, point),
            None => Vec::new(),
        }
    };
    shared.view.feature_hits.set(features);
    shared.view.common.tap.set(Some(day_piece_map::MapTap {
        point,
        location,
        marker,
    }));
}

/// Glide from the current view to `target` over `duration` seconds: an ease-in-out on the
/// center, zoom and bearing, with a long flight dipping out to a zoom that shows both ends,
/// as MapLibre's `flyTo` does. `0.0` jumps.
#[expect(
    clippy::float_cmp,
    reason = "an animation is skipped only when the target is exactly the current camera"
)]
fn animate_to(shared: &Rc<Shared>, target: Camera, duration: f64) {
    let from = camera_now(shared);
    {
        let mut st = shared.state.borrow_mut();
        stop_motion(&mut st);
    }
    if duration <= 0.0
        || (from.center == target.center
            && from.zoom == target.zoom
            && from.bearing == target.bearing)
    {
        move_to(shared, target);
        return;
    }
    let a = from.center.to_world();
    let mut b = target.center.to_world();
    // The short way around the globe.
    if (b.x - a.x).abs() > crate::camera::WORLD / 2.0 {
        b.x += if b.x > a.x {
            -crate::camera::WORLD
        } else {
            crate::camera::WORLD
        };
    }
    // The zoom that shows the whole path, and how far the flight dips toward it.
    let span = ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt();
    let dip = if span > 0.0 {
        let fit = (from.size.width.min(from.size.height) / span).log2();
        (from.zoom.min(target.zoom) - fit).clamp(0.0, 6.0)
    } else {
        0.0
    };
    let db = crate::camera::wrap_bearing(target.bearing - from.bearing);
    let mut started: Option<f64> = None;
    let shared2 = shared.clone();
    let handle = shared.clock.subscribe(move |frame| {
        let now = frame.timestamp.as_secs_f64();
        let t0 = *started.get_or_insert(now);
        let t = ((now - t0) / duration).clamp(0.0, 1.0);
        let e = ease_in_out(t);
        let center = LngLat::from_world(Point::new(a.x + (b.x - a.x) * e, a.y + (b.y - a.y) * e));
        let zoom =
            from.zoom + (target.zoom - from.zoom) * e - dip * (std::f64::consts::PI * e).sin();
        let bearing = from.bearing + db * e;
        let camera = Camera::with_bearing(center, zoom, bearing, from.size);
        if t >= 1.0 {
            move_to(&shared2, target);
            shared2.state.borrow_mut().animation = None;
            return std::ops::ControlFlow::Break(());
        }
        move_to(&shared2, camera);
        std::ops::ControlFlow::Continue(())
    });
    shared.state.borrow_mut().animation = Some(handle);
}

/// Cubic ease-in-out.
fn ease_in_out(t: f64) -> f64 {
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// Whether `point` is on the marker: its head, or its stem down to the position.
fn marker_hit(camera: &Camera, marker: &Marker, point: Point) -> bool {
    let p = camera.project(marker.position);
    let head = Point::new(p.x, p.y - MARKER_STEM);
    let on_head =
        ((head.x - point.x).powi(2) + (head.y - point.y).powi(2)).sqrt() <= MARKER_HEAD + 6.0;
    let t = ((point.y - head.y) / MARKER_STEM).clamp(0.0, 1.0);
    let on_stem = (point.x - head.x).abs() <= MARKER_HEAD
        && (point.y - (head.y + t * MARKER_STEM)).abs() <= MARKER_HEAD;
    on_head || on_stem
}

/// A marker: a round head on a stem down to its position, with a halo and the title beside.
const MARKER_HEAD: f64 = 9.0;
const MARKER_STEM: f64 = 18.0;

fn draw_overlays(d: &mut Draw, camera: &Camera, overlays: &[day_piece_map::Overlay]) {
    use day_piece_map::Overlay;
    for overlay in overlays {
        match overlay {
            Overlay::Polyline {
                points,
                color,
                width,
            } if points.len() >= 2 => {
                let mut path = day_spec::Path::default();
                path.segs
                    .push(day_spec::PathSeg::Move(camera.project(points[0])));
                path.segs.extend(
                    points[1..]
                        .iter()
                        .map(|p| day_spec::PathSeg::Line(camera.project(*p))),
                );
                d.stroke(Shape::Path(path), *color, width.max(0.0));
            }
            Overlay::Polygon {
                points,
                fill,
                stroke,
                width,
            } if points.len() >= 3 => {
                let shape = Shape::Polygon(points.iter().map(|p| camera.project(*p)).collect());
                d.fill(shape.clone(), *fill);
                d.stroke(shape, *stroke, width.max(0.0));
            }
            Overlay::Circle {
                center,
                radius,
                fill,
                stroke,
                width,
            } => {
                // Sample a geodesic circle so projection and latitude affect its outline.
                let lat = center.wrapped().lat.to_radians();
                let lng = center.wrapped().lng.to_radians();
                let distance = radius.clamp(0.0, 20_000_000.0) / 6_371_008.8;
                let points = (0..96)
                    .map(|i| {
                        let angle = f64::from(i) * std::f64::consts::TAU / 96.0;
                        let y = (lat.sin() * distance.cos()
                            + lat.cos() * distance.sin() * angle.cos())
                        .asin();
                        let x = lng
                            + (angle.sin() * distance.sin() * lat.cos())
                                .atan2(distance.cos() - lat.sin() * y.sin());
                        camera.project(LngLat::new(x.to_degrees(), y.to_degrees()))
                    })
                    .collect();
                let shape = Shape::Polygon(points);
                d.fill(shape.clone(), *fill);
                d.stroke(shape, *stroke, width.max(0.0));
            }
            _ => {}
        }
    }
}

fn draw_markers(d: &mut Draw, camera: &Camera, markers: &[(MarkerId, Marker)]) {
    for (_, m) in markers {
        let p = camera.project(m.position);
        if p.x < -40.0
            || p.y < -40.0
            || p.x > camera.size.width + 40.0
            || p.y > camera.size.height + 40.0
        {
            continue;
        }
        let head = Point::new(p.x, p.y - MARKER_STEM);
        let stem = Shape::Polygon(vec![
            Point::new(head.x - MARKER_HEAD * 0.7, head.y + MARKER_HEAD * 0.6),
            Point::new(head.x + MARKER_HEAD * 0.7, head.y + MARKER_HEAD * 0.6),
            p,
        ]);
        d.fill(stem.clone(), Color::WHITE);
        d.stroke(stem.clone(), Color::WHITE, 3.0);
        d.fill(stem, m.color);
        let disc = Shape::Ellipse(Rect::new(
            head.x - MARKER_HEAD - 1.5,
            head.y - MARKER_HEAD - 1.5,
            2.0 * MARKER_HEAD + 3.0,
            2.0 * MARKER_HEAD + 3.0,
        ));
        d.fill(disc, Color::WHITE);
        d.fill(
            Shape::Ellipse(Rect::new(
                head.x - MARKER_HEAD,
                head.y - MARKER_HEAD,
                2.0 * MARKER_HEAD,
                2.0 * MARKER_HEAD,
            )),
            m.color,
        );
        d.fill(
            Shape::Ellipse(Rect::new(head.x - 3.0, head.y - 3.0, 6.0, 6.0)),
            Color::WHITE,
        );
        let annotation_text = if m.subtitle.is_empty() {
            m.title.clone()
        } else {
            format!("{}\n{}", m.title, m.subtitle)
        };
        if !annotation_text.is_empty() {
            let at = Point::new(head.x + MARKER_HEAD + 6.0, head.y);
            let font = render::font_for(&["Noto Sans Bold".to_string()]);
            let halo = TextStyle {
                size: 13.0,
                color: Color::WHITE.into(),
                anchor: TextAnchor {
                    h: day_spec::props::TextAlign::Leading,
                    v: day_spec::TextVAlign::Middle,
                },
                font: font.clone(),
            };
            for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                d.text(
                    &annotation_text,
                    Point::new(at.x + dx, at.y + dy),
                    halo.clone(),
                );
            }
            d.text(
                &annotation_text,
                at,
                TextStyle {
                    color: Color::rgb(0.1, 0.1, 0.1).into(),
                    ..halo
                },
            );
        }
    }
}

/// The camera a gesture continues from: the one a previous event in this frame moved to, else
/// the view's.
fn camera_now(shared: &Rc<Shared>) -> Camera {
    let st = shared.state.borrow();
    st.pending.unwrap_or_else(|| {
        Camera::with_bearing(
            shared.view.common.center.get_untracked(),
            shared.view.common.zoom.get_untracked(),
            shared.view.common.bearing.get_untracked(),
            st.size,
        )
    })
}

/// Move to `camera` at the next display frame. Several events in one frame leave one camera,
/// one signal write and one re-record.
fn move_to(shared: &Rc<Shared>, camera: Camera) {
    let mut st = shared.state.borrow_mut();
    st.pending = Some(camera);
    if st.frame.is_none() {
        let shared = shared.clone();
        st.frame = Some(shared.clone().clock.request(move |_| {
            let camera = {
                let mut st = shared.state.borrow_mut();
                st.frame = None;
                st.pending.take()
            };
            if let Some(camera) = camera {
                show(&shared, camera);
            }
        }));
    }
}

/// Write `camera` to the view's signals, which redraws the map.
#[expect(
    clippy::float_cmp,
    reason = "the bearing signal is written only when the value differs at all"
)]
fn show(shared: &Rc<Shared>, camera: Camera) {
    shared.view.common.center.set(camera.center);
    shared.view.common.zoom.set(camera.zoom);
    if shared.view.common.bearing.get_untracked() != camera.bearing {
        shared.view.common.bearing.set(camera.bearing);
    }
}

/// A finger came down: whatever was gliding stops.
fn begin_touch(shared: &Rc<Shared>) {
    stop_motion(&mut shared.state.borrow_mut());
}

/// The finger lifted with `release` velocity (points per second on screen, `Drag::velocity`)
/// and, if it was a swipe, glide on with it, decaying as `UIScrollView` does. Tiles and labels
/// follow the camera as they do under a finger. A finger that rested before it lifted leaves
/// the map where it is: a platform recognizer can report the velocity of its last movement
/// however long ago that was.
fn end_touch(shared: &Rc<Shared>, release: Point) {
    let screen_speed = (release.x * release.x + release.y * release.y).sqrt();
    if screen_speed < FLING_MIN_SPEED {
        return;
    }
    if day_core::frame::now_secs() - shared.state.borrow().moved_at > FLING_REST {
        return;
    }
    let camera = camera_now(shared);
    let (zoom, size) = (camera.zoom, camera.size);
    let scale = 2f64.powf(zoom);
    // The camera's own pan turns the screen velocity into a world one, bearing and all: the
    // content follows the finger, so the center moves the other way. Measured over a short
    // step, taking the short way across the antimeridian.
    let from = camera.center.to_world();
    let to = camera
        .panned(Point::new(release.x * FLING_STEP, release.y * FLING_STEP))
        .center
        .to_world();
    let mut dx = to.x - from.x;
    if dx.abs() > crate::camera::WORLD / 2.0 {
        dx -= crate::camera::WORLD.copysign(dx);
    }
    let velocity = Point::new(dx / FLING_STEP, (to.y - from.y) / FLING_STEP);
    let clamp = (FLING_MAX_SPEED / screen_speed).min(1.0);
    let mut v = Point::new(velocity.x * clamp, velocity.y * clamp);
    let shared2 = shared.clone();
    let handle = shared.clock.subscribe(move |frame| {
        let dt = frame.delta.as_secs_f64();
        if dt <= 0.0 {
            return std::ops::ControlFlow::Continue(());
        }
        let decay = FLING_DECAY_PER_MS.powf(dt * 1000.0);
        v = Point::new(v.x * decay, v.y * decay);
        let speed = (v.x * v.x + v.y * v.y).sqrt() * scale;
        if speed < FLING_STOP_SPEED {
            return std::ops::ControlFlow::Break(());
        }
        let center = shared2.view.common.center.get_untracked().to_world();
        let moved = Point::new(center.x + v.x * dt, center.y + v.y * dt);
        let camera = Camera::new(LngLat::from_world(moved), zoom, size);
        shared2.view.common.center.set(camera.center);
        std::ops::ControlFlow::Continue(())
    });
    shared.state.borrow_mut().fling = Some(handle);
}

/// Move the map by a finger's `delta`. `lifting` is the event that ends the gesture, which
/// does not count as the finger moving.
fn pan_by(shared: &Rc<Shared>, delta: Point, lifting: bool) {
    if delta == Point::ZERO {
        return;
    }
    if !lifting {
        shared.state.borrow_mut().moved_at = day_core::frame::now_secs();
    }
    let camera = camera_now(shared);
    move_to(shared, camera.panned(delta));
}

/// The frame: what the camera needs, fetched if missing, drawn from what has arrived.
fn draw_frame(shared: &Rc<Shared>, d: &mut Draw, size: Size) {
    shared.repaint.track();
    // A collapsed layout has no viewport to rasterize. In particular, retrying a
    // zero-size label bitmap immediately can keep the canvas effect re-running.
    if size.width <= 0.0 || size.height <= 0.0 {
        shared.state.borrow_mut().size = size;
        let mut stats = shared.view.frame.get_untracked();
        if stats.bitmaps != 0 {
            stats.bitmaps = 0;
            shared.view.frame.set(stats);
        }
        return;
    }
    let center = shared.view.common.center.get();
    let zoom = shared.view.common.zoom.get();
    let bearing = shared.view.common.bearing.get();
    let markers = shared.view.common.markers.get();
    let camera = Camera::with_bearing(center, zoom, bearing, size);
    let viewport = Rect::from_size(size);
    let (style, sprite, tiles, screen) = {
        let mut st = shared.state.borrow_mut();
        st.size = size;
        st.frame_no += 1;
        let Some(style) = st.style.clone() else {
            drop(st);
            d.fill(Shape::Rect(viewport), Color::rgb(0.93, 0.93, 0.92));
            return;
        };
        let sprite = st.sprite.clone();
        let mut tiles: Vec<RenderTile> = Vec::new();
        let mut needed_keys: HashSet<(String, TileId)> = HashSet::new();
        let mut to_fetch: Vec<(String, TileId)> = Vec::new();
        let sources: Vec<(String, Rc<dyn TileSource>)> = st
            .sources
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (name, source) in &sources {
            let z = camera.tile_zoom(source.min_zoom(), source.max_zoom());
            let needed = camera.covering_tiles(z);
            for (id, _) in &needed {
                let key = (name.clone(), *id);
                needed_keys.insert(key.clone());
                if !st.tiles.contains_key(&key) {
                    st.tiles.insert(key.clone(), Slot::Loading);
                    to_fetch.push(key);
                }
            }
            let lookup = |id: TileId| match st.tiles.get(&(name.clone(), id)) {
                Some(Slot::Loaded(data)) => Some(data.clone()),
                _ => None,
            };
            tiles.extend(render::resolve(&camera, name, &needed, &lookup));
        }
        // The screen tiles at the display zoom, each with the data tile of every source that
        // covers it: what a raster is keyed and rendered by.
        // The raster tiles: the screen tiles at the display zoom, or finer by `RASTER_SUBDIVIDE`.
        let z_display = ((zoom + 0.001).floor() + f64::from(RASTER_SUBDIVIDE))
            .clamp(0.0, f64::from(RASTER_MAX_ZOOM)) as u8;
        let mut screen: Vec<(TileId, i32, DataTiles)> = Vec::new();
        for (id, wrap) in camera.covering_tiles(z_display) {
            let mut data = Vec::new();
            for (name, source) in &sources {
                let mut probe = Some(ancestor_at(id, source.max_zoom()));
                while let Some(p) = probe {
                    if let Some(Slot::Loaded(found)) = st.tiles.get(&(name.clone(), p)) {
                        data.push((name.clone(), found.clone()));
                        break;
                    }
                    probe = p.parent();
                }
            }
            screen.push((id, wrap, data));
        }
        // Keep the tile cache bounded: drop what the view does not need, farthest zoom first.
        if st.tiles.len() > TILE_CACHE {
            let mut spare: Vec<(String, TileId)> = st
                .tiles
                .iter()
                .filter(|(k, slot)| !needed_keys.contains(*k) && !matches!(slot, Slot::Loading))
                .map(|(k, _)| k.clone())
                .collect();
            spare.sort_by_key(|(_, id)| std::cmp::Reverse((i32::from(id.z) - zoom as i32).abs()));
            let excess = st.tiles.len() - TILE_CACHE;
            for key in spare.into_iter().take(excess) {
                st.tiles.remove(&key);
            }
        }
        st.frame_tiles.clone_from(&tiles);
        drop(st);
        if !to_fetch.is_empty() {
            let n = shared.view.pending.get_untracked() + to_fetch.len();
            shared.view.pending.set(n);
            for (name, id) in to_fetch {
                fetch_tile(shared.clone(), name, id);
            }
        }
        (style, sprite, tiles, screen)
    };
    let started = Stopwatch::start();
    FRAMES_RECORDED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let _ = render::take_bucket_time();
    // Nothing leaves the canvas: rasters and the label layer are blitted here, outside the
    // renderer's own clip, and not every toolkit clips a canvas to its frame on its own.
    d.save();
    d.clip(Shape::Rect(viewport));
    // The backdrop everywhere, then each screen tile's raster where it exists, a scaled
    // ancestor or its children while it renders, and the rasters still wanted go on the queue.
    render::render(
        d,
        &Scene {
            style: &style,
            camera: &camera,
            tiles: &[],
            sprite: None,
            measure: &render::approximate_measure,
            pass: Pass::Backdrop,
        },
    );
    let mut blits = 0usize;
    // The tiles are laid out north-up and the whole layer is turned by the bearing.
    d.save();
    if bearing != 0.0 {
        d.concat(turn_about(camera.middle(), camera.bearing_radians()));
    }
    {
        let mut st = shared.state.borrow_mut();
        let frame_no = st.frame_no;
        let mut queue: Vec<(f64, TileId, DataTiles)> = Vec::new();
        let center = Point::new(size.width / 2.0, size.height / 2.0);
        let mut wanted: HashSet<TileId> = HashSet::new();
        for (id, wrap, data) in &screen {
            wanted.insert(*id);
            let rect = camera.tile_rect(*id, *wrap);
            let key: Vec<(String, TileId)> = data.iter().map(|(s, t)| (s.clone(), t.id)).collect();
            let ready = match st.rasters.get_mut(id) {
                Some(r) if r.data == key => {
                    r.used = frame_no;
                    r.bitmap.clone()
                }
                _ => None,
            };
            if let Some(bitmap) = ready {
                // A turned layer shows a hairline between neighbours where their edges
                // are smoothed; a half-point overlap hides it.
                let rect = if bearing == 0.0 {
                    rect
                } else {
                    Rect::new(
                        rect.origin.x - 0.5,
                        rect.origin.y - 0.5,
                        rect.size.width + 1.0,
                        rect.size.height + 1.0,
                    )
                };
                d.image(&bitmap, rect);
                blits += 1;
            } else {
                if !data.is_empty() {
                    let fresh = st.rasters.get(id).is_none_or(|r| r.data != key);
                    let pending = st.rasters.get(id).is_some_and(|r| r.pending);
                    if fresh && !pending {
                        let dx = rect.origin.x + rect.size.width / 2.0 - center.x;
                        let dy = rect.origin.y + rect.size.height / 2.0 - center.y;
                        queue.push((dx * dx + dy * dy, *id, data.clone()));
                    }
                }
                blits += draw_stand_in(d, &mut st.rasters, *id, rect, frame_no);
            }
        }
        // Nearest the center renders first.
        queue.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        st.raster_queue = queue.into_iter().map(|(_, id, data)| (id, data)).collect();
        // Rasters the view no longer shows go first when the cache is full.
        if st.rasters.len() > RASTER_CACHE {
            let mut spare: Vec<(TileId, u64)> = st
                .rasters
                .iter()
                .filter(|(id, r)| !wanted.contains(*id) && !r.pending)
                .map(|(id, r)| (*id, r.used))
                .collect();
            spare.sort_by_key(|(_, used)| *used);
            let excess = st.rasters.len() - RASTER_CACHE;
            for (id, _) in spare.into_iter().take(excess) {
                st.rasters.remove(&id);
            }
        }
    }
    d.restore();
    schedule_pump(shared);
    // The labels: blit the last placement where its view lands on this one, and start a new
    // placement when the view has moved on from it.
    let (stale, layer) = {
        let st = shared.state.borrow();
        match &st.labels {
            None => (true, None),
            Some(l) => {
                let then_center = camera.world_to_screen(l.camera.center.to_world());
                let m = camera.middle();
                let shifted = ((then_center.x - m.x).powi(2) + (then_center.y - m.y).powi(2))
                    .sqrt()
                    > LABEL_SHIFT * size.width.min(size.height);
                let zoomed = (l.camera.zoom - zoom).abs() > 0.01;
                let turned = crate::camera::wrap_bearing(l.camera.bearing - bearing).abs() > 0.5;
                (
                    shifted
                        || zoomed
                        || turned
                        || l.camera.size != size
                        || l.tiles_version != st.tiles_version,
                    Some((l.bitmap.clone(), view_onto(&l.camera, &camera))),
                )
            }
        }
    };
    if let Some((bitmap, onto)) = layer {
        d.save();
        d.concat(onto);
        d.image(&bitmap, Rect::from_size(size));
        d.restore();
    }
    draw_overlays(d, &camera, &shared.view.common.overlays.get());
    draw_markers(d, &camera, &markers);
    d.restore();
    let elapsed = started.elapsed();
    let buckets = render::take_bucket_time();
    log::debug!(
        "day-piece-map: frame {:.1} ms ({:.1} ms in buckets), {} ops, {} blits, {} tiles",
        elapsed.as_secs_f64() * 1000.0,
        buckets.as_secs_f64() * 1000.0,
        d.ops().len(),
        blits,
        tiles.len()
    );
    let (placing, waited, empty, grew, retrying) = {
        let st = shared.state.borrow();
        (
            st.labels_rendering,
            st.frame_no.saturating_sub(st.labels_placed_at) >= LABEL_FRAMES,
            st.labels.is_none(),
            tiles.len() > st.labels_tiles,
            st.retry.is_some(),
        )
    };
    // Place again when the view moved on, at a bounded rate while it keeps changing, and at
    // once when there was no placement yet or tiles arrived since the last one.
    if stale && !placing && (waited || empty || grew) {
        place_labels(shared, &camera, &style, sprite.as_deref(), &tiles, blits);
    } else if stale && !placing && !retrying {
        // Too soon after the last placement: ask for a frame to try again. The handle is kept,
        // since dropping it cancels the request.
        let shared2 = shared.clone();
        let handle = shared.clock.request(move |_| {
            shared2.state.borrow_mut().retry = None;
            shared2.repaint.notify();
        });
        shared.state.borrow_mut().retry = Some(handle);
    }
    // The readout's tile count is this frame's; the rest of the statistics are the last
    // placement's.
    let mut stats = shared.view.frame.get_untracked();
    if stats.bitmaps != blits {
        stats.bitmaps = blits;
        shared.view.frame.set(stats);
    }
    if shared.view.common.status.get_untracked() == MapStatus::Loading {
        let message = "Loading";
        d.text(
            message,
            Point::new(size.width / 2.0, size.height / 2.0),
            TextStyle {
                size: 13.0,
                color: Color::rgb(0.4, 0.4, 0.4).into(),
                anchor: TextAnchor::CENTERED,
                font: CanvasFont::default(),
            },
        );
    }
}

/// The world rectangle (zoom-0 units) a viewport of `size` shows.
/// The transform that turns the screen by `radians` about `center`.
fn turn_about(center: Point, radians: f64) -> Affine {
    Affine::translate(-center.x, -center.y)
        .then(Affine::rotate(Angle::rad(radians)))
        .then(Affine::translate(center.x, center.y))
}

/// The transform that lays the screen of `then` (a past view) onto the screen of `now`: the
/// same world shows at a different scale, turn and offset, so a bitmap placed for `then` is
/// drawn through this until a new placement lands.
fn view_onto(then: &Camera, now: &Camera) -> Affine {
    let k = now.scale() / then.scale();
    // The content's turn on screen, which runs against the bearing (`Camera::bearing_radians`).
    let turn = now.bearing_radians() - then.bearing_radians();
    let m = then.middle();
    let shows = now.world_to_screen(then.center.to_world());
    Affine::translate(-m.x, -m.y)
        .then(Affine::scale(k, k))
        .then(Affine::rotate(Angle::rad(turn)))
        .then(Affine::translate(shows.x, shows.y))
}

/// Place the labels for this view and paint them into a bitmap, off the frame: the symbol
/// pass recorded now, rendered through the toolkit's offscreen painter, kept as the label
/// layer when it lands.
#[allow(clippy::too_many_arguments)]
fn place_labels(
    shared: &Rc<Shared>,
    camera: &Camera,
    style: &Arc<Style>,
    sprite: Option<&Sprite>,
    tiles: &[RenderTile],
    blits: usize,
) {
    let started = Stopwatch::start();
    let mut d = Draw::new();
    let mut stats = render::render(
        &mut d,
        &Scene {
            style,
            camera,
            tiles,
            sprite,
            measure: &|text, size, font| day_core::measure_text(text, size, font),
            pass: Pass::Symbols,
        },
    );
    stats.bitmaps = blits;
    let ops = d.ops().to_vec();
    let placed = started.elapsed();
    let size = camera.size;
    let placed_for = *camera;
    let (frame_no, tiles_version) = {
        let mut st = shared.state.borrow_mut();
        st.labels_rendering = true;
        st.labels_placed_at = st.frame_no;
        st.labels_tiles = tiles.len();
        (st.frame_no, st.tiles_version)
    };
    if shared.view.frame.get_untracked() != stats {
        shared.view.frame.set(stats);
    }
    let generation = shared.generation.get();
    let shared = shared.clone();
    day_core::task(async move {
        let result = day_core::render_bitmap(ops, size, RASTER_SCALE).await;
        let mut st = shared.state.borrow_mut();
        st.labels_rendering = false;
        if !shared.current(generation) {
            return;
        }
        match result {
            Ok(bitmap) => {
                log::debug!(
                    "day-piece-map: labels at frame {frame_no}: placed in {:.1} ms, painted in {:.1} ms, {stats:?}",
                    placed.as_secs_f64() * 1000.0,
                    started.elapsed().checked_sub(placed).unwrap().as_secs_f64() * 1000.0
                );
                st.labels = Some(LabelLayer {
                    bitmap,
                    camera: placed_for,
                    tiles_version,
                });
            }
            Err(e) => log::warn!("day-piece-map: labels: {e}"),
        }
        drop(st);
        shared.repaint.notify();
    });
}

/// The tile at or above `id` that a source with `max_zoom` can have: `id` itself within the
/// source's range, else its ancestor at the source's deepest zoom.
fn ancestor_at(id: TileId, max_zoom: u8) -> TileId {
    if id.z <= max_zoom {
        return id;
    }
    let shift = u32::from(id.z - max_zoom);
    TileId::new(max_zoom, id.x >> shift, id.y >> shift)
}

/// Draw what stands in for a screen tile whose raster is not ready: the matching region of the
/// nearest rasterized ancestor, else whichever of its children are rasterized. Answers how many
/// bitmaps it drew.
fn draw_stand_in(
    d: &mut Draw,
    rasters: &mut HashMap<TileId, Raster>,
    id: TileId,
    rect: Rect,
    frame_no: u64,
) -> usize {
    let mut probe = id.parent();
    let mut levels = 1u32;
    while let Some(p) = probe {
        if levels > 4 {
            break;
        }
        if let Some(r) = rasters.get_mut(&p)
            && let Some(bitmap) = r.bitmap.clone()
        {
            r.used = frame_no;
            // The part of the ancestor's bitmap that is this tile, in its own pixels.
            let n = f64::from(1u32 << levels);
            let pixels = bitmap.info().pixels;
            let (cw, ch) = (pixels.width / n, pixels.height / n);
            let sx = f64::from(id.x - (p.x << levels)) * cw;
            let sy = f64::from(id.y - (p.y << levels)) * ch;
            d.image_region(&bitmap, Rect::new(sx, sy, cw, ch), rect);
            return 1;
        }
        probe = p.parent();
        levels += 1;
    }
    let mut drawn = 0;
    if id.z < RASTER_MAX_ZOOM {
        let half = Size::new(rect.size.width / 2.0, rect.size.height / 2.0);
        for (i, child) in id.children().iter().enumerate() {
            if let Some(r) = rasters.get_mut(child)
                && let Some(bitmap) = r.bitmap.clone()
            {
                r.used = frame_no;
                let at = Point::new(
                    rect.origin.x + half.width * f64::from((i % 2) as u32),
                    rect.origin.y + half.height * f64::from((i / 2) as u32),
                );
                d.image(&bitmap, Rect::new(at.x, at.y, half.width, half.height));
                drawn += 1;
            }
        }
    }
    drawn
}

/// Paint queued rasters on the next display frame rather than inside this one: a paint is a
/// synchronous replay on the UI thread, and a frame that also carried one would stutter.
fn schedule_pump(shared: &Rc<Shared>) {
    let mut st = shared.state.borrow_mut();
    if st.raster_queue.is_empty() || st.rendering >= RASTER_PARALLEL {
        return;
    }
    if let Some((_, asked)) = &st.pump {
        if st.frame_no.saturating_sub(*asked) < 3 {
            return;
        }
        // Three draws and no frame callback: paint from here.
        st.pump = None;
        drop(st);
        pump_rasters(shared);
        return;
    }
    let shared2 = shared.clone();
    let asked = st.frame_no;
    st.pump = Some((
        shared.clock.request(move |_| {
            shared2.state.borrow_mut().pump = None;
            pump_rasters(&shared2);
        }),
        asked,
    ));
}

/// Start rendering queued rasters, up to the parallel limit.
fn pump_rasters(shared: &Rc<Shared>) {
    loop {
        let next = {
            let mut st = shared.state.borrow_mut();
            if st.rendering >= RASTER_PARALLEL || st.raster_queue.is_empty() {
                None
            } else {
                let (id, data) = st.raster_queue.remove(0);
                st.rendering += 1;
                let key = data.iter().map(|(s, t)| (s.clone(), t.id)).collect();
                let used = st.frame_no;
                st.rasters.insert(
                    id,
                    Raster {
                        data: key,
                        bitmap: None,
                        pending: true,
                        used,
                    },
                );
                Some((id, data))
            }
        };
        let Some((id, data)) = next else { return };
        start_raster(shared.clone(), id, data);
    }
}

/// Render one screen tile's base pass into a bitmap, through the toolkit's offscreen painter,
/// and put it in the cache when it lands.
fn start_raster(shared: Rc<Shared>, id: TileId, data: DataTiles) {
    let generation = shared.generation.get();
    let (style, sprite) = {
        let st = shared.state.borrow();
        (st.style.clone(), st.sprite.clone())
    };
    let Some(style) = style else {
        shared.state.borrow_mut().rendering -= 1;
        return;
    };
    let display_zoom = f64::from(id.z.saturating_sub(RASTER_SUBDIVIDE));
    let scale = shared.state.borrow().raster_scale;
    day_core::task(async move {
        let started = Stopwatch::start();
        let (ops, size) = render::tile_drawing(&style, id, display_zoom, &data, sprite.as_deref());
        let recorded = started.elapsed();
        let counts = if log::log_enabled!(log::Level::Debug) {
            geometry_counts(&ops)
        } else {
            (0, 0, 0, 0, 0)
        };
        let result = day_core::render_bitmap(ops, size, scale).await;
        let mut st = shared.state.borrow_mut();
        st.rendering = st.rendering.saturating_sub(1);
        if !shared.current(generation) {
            return;
        }
        match result {
            Ok(bitmap) => {
                let painted = started
                    .elapsed()
                    .checked_sub(recorded)
                    .unwrap()
                    .as_secs_f64()
                    * 1000.0;
                log::debug!(
                    "day-piece-map: raster {id:?}: recorded in {:.1} ms, painted in {:.1} ms at {scale}x ({} ops, {} fills, {} strokes, {} segments, {} images)",
                    recorded.as_secs_f64() * 1000.0,
                    painted,
                    counts.0,
                    counts.1,
                    counts.2,
                    counts.3,
                    counts.4,
                );
                if let Some(r) = st.rasters.get_mut(&id) {
                    r.bitmap = Some(bitmap);
                    r.pending = false;
                }
                // A device whose painter is this slow gets its rasters at 1x from here on:
                // a quarter of the pixels, and a map that keeps up beats one that is sharp.
                if st.raster_scale > 1.0 {
                    st.paint_samples.push(painted);
                    if st.paint_samples.len() >= SLOW_PAINT_SAMPLES {
                        let mean =
                            st.paint_samples.iter().sum::<f64>() / st.paint_samples.len() as f64;
                        if mean > SLOW_PAINT_MS {
                            log::info!(
                                "day-piece-map: rasters average {mean:.0} ms to paint at 2x; switching to 1x"
                            );
                            st.raster_scale = 1.0;
                            st.rasters.clear();
                        }
                        st.paint_samples.clear();
                    }
                }
            }
            Err(e) => {
                log::warn!("day-piece-map: raster {id:?}: {e}");
                st.rasters.remove(&id);
            }
        }
        drop(st);
        pump_rasters(&shared);
        shared.repaint.notify();
    });
}

fn fail(shared: &Rc<Shared>, what: &str, error: &Error) {
    log::warn!("day-piece-map: {what}: {error}");
    shared
        .view
        .common
        .status
        .set(MapStatus::Failed(format!("{what}: {error}")));
    shared.repaint.notify();
}

/// Fetch and compile the style, open its sources and load its sprite.
fn load_style(shared: Rc<Shared>, style: String, language: Option<String>) {
    let generation = shared.generation.get();
    day_core::task(async move {
        let client = shared.state.borrow().client.clone();
        let text = if style.trim_start().starts_with('{') {
            style
        } else {
            match client
                .fetch_future(day_part_http::Request::get(&style))
                .await
            {
                Ok(r) if (200..300).contains(&r.status) => r.text().into_owned(),
                Ok(r) => {
                    fail(
                        &shared,
                        "style",
                        &Error::Status {
                            url: style.clone(),
                            status: r.status,
                        },
                    );
                    return;
                }
                Err(e) => {
                    fail(&shared, "style", &Error::Http(e.to_string()));
                    return;
                }
            }
        };
        if !shared.current(generation) {
            return;
        }
        let parsed = match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(mut json) => {
                if let Some(language) = language.as_deref() {
                    crate::style::localize(&mut json, language);
                }
                match Style::parse(&json) {
                    Ok(s) => Arc::new(s),
                    Err(e) => {
                        fail(&shared, "style", &e);
                        return;
                    }
                }
            }
            Err(e) => {
                fail(
                    &shared,
                    "style",
                    &Error::Invalid(format!("style JSON: {e}")),
                );
                return;
            }
        };
        shared.state.borrow_mut().style = Some(parsed.clone());
        shared.repaint.notify();
        // Sources, each as its own task so a slow TileJSON does not hold the others.
        let specs: Vec<(String, SourceSpec)> = parsed
            .sources
            .iter()
            .filter(|(_, s)| matches!(s, SourceSpec::Vector { .. }))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if specs.is_empty() {
            shared.view.common.status.set(MapStatus::Ready);
        }
        let remaining = Rc::new(Cell::new(specs.len()));
        for (name, spec) in specs {
            let shared = shared.clone();
            let client = client.clone();
            let remaining = remaining.clone();
            day_core::task(async move {
                match source::open(client, &spec).await {
                    Ok(source) => {
                        if !shared.current(generation) {
                            return;
                        }
                        if let Some(html) = source.attribution() {
                            let mut credits = shared.credits.get_untracked();
                            for credit in crate::attribution::parse(&html) {
                                if !credits.contains(&credit) {
                                    credits.push(credit);
                                }
                            }
                            shared.view.common.attribution.set(
                                credits
                                    .iter()
                                    .map(|credit| credit.text.as_str())
                                    .collect::<Vec<_>>()
                                    .join(" · "),
                            );
                            shared.credits.set(credits);
                        }
                        shared.state.borrow_mut().sources.insert(name, source);
                        remaining.set(remaining.get().saturating_sub(1));
                        if remaining.get() == 0
                            && shared.view.common.status.get_untracked() == MapStatus::Loading
                        {
                            shared.view.common.status.set(MapStatus::Ready);
                        }
                        shared.repaint.notify();
                    }
                    Err(e) => {
                        if shared.current(generation) {
                            fail(&shared, &format!("source {name}"), &e);
                        }
                    }
                }
            });
        }
        if let Some(base) = parsed.sprite.clone() {
            load_sprite(shared.clone(), client, base, generation);
        }
    });
}

/// The sprite: its index, then its sheet decoded by the toolkit. The `@2x` sheet is taken
/// everywhere; it is crisp on a dense screen and scaled on a plain one.
fn load_sprite(shared: Rc<Shared>, client: day_part_http::Client, base: String, generation: u64) {
    day_core::task(async move {
        let index_url = format!("{base}@2x.json");
        let index = match client
            .fetch_future(day_part_http::Request::get(&index_url))
            .await
        {
            Ok(r) if (200..300).contains(&r.status) => {
                match serde_json::from_slice::<serde_json::Value>(&r.body) {
                    Ok(json) => Sprite::parse_index(&json),
                    Err(e) => Err(Error::Invalid(format!("sprite index: {e}"))),
                }
            }
            Ok(r) => Err(Error::Status {
                url: index_url.clone(),
                status: r.status,
            }),
            Err(e) => Err(Error::Http(e.to_string())),
        };
        let images = match index {
            Ok(images) => images,
            Err(e) => {
                log::warn!("day-piece-map: sprite: {e}");
                return;
            }
        };
        if !shared.current(generation) {
            return;
        }
        // The index alone lets icons reserve their space; the sheet lets them draw.
        shared.state.borrow_mut().sprite = Some(Rc::new(Sprite {
            images: images.clone(),
            sheet: None,
        }));
        shared.repaint.notify();
        let sheet_url = format!("{base}@2x.png");
        let bytes = match client
            .fetch_future(day_part_http::Request::get(&sheet_url))
            .await
        {
            Ok(r) if (200..300).contains(&r.status) => r.body,
            Ok(r) => {
                log::warn!(
                    "day-piece-map: sprite sheet: {sheet_url} answered {}",
                    r.status
                );
                return;
            }
            Err(e) => {
                log::warn!("day-piece-map: sprite sheet: {e}");
                return;
            }
        };
        match day_core::image::decode(Arc::new(bytes)).await {
            Ok(sheet) => {
                if !shared.current(generation) {
                    return;
                }
                let mut st = shared.state.borrow_mut();
                st.sprite = Some(Rc::new(Sprite {
                    images,
                    sheet: Some(sheet),
                }));
                st.tiles_version += 1;
                drop(st);
                shared.repaint.notify();
            }
            Err(e) => log::warn!("day-piece-map: sprite sheet: {e}"),
        }
    });
}

fn fetch_tile(shared: Rc<Shared>, name: String, id: TileId) {
    let generation = shared.generation.get();
    day_core::task(async move {
        let source = shared.state.borrow().sources.get(&name).cloned();
        let Some(source) = source else { return };
        let started = Stopwatch::start();
        let answer = source.fetch(id).await;
        if !shared.current(generation) {
            return;
        }
        let fetched = started.elapsed();
        let slot = match answer {
            Ok(Some(bytes)) => {
                // Decode and filter off the UI thread: a city tile is a hundred milliseconds of
                // both on a phone, and the frame must not wait for it.
                let style = shared.state.borrow().style.clone();
                let source_name = name.clone();
                let size = bytes.len();
                let decoded = day_async::spawn_blocking(move || {
                    mvt::decode(&bytes).map(|tile| {
                        let data = TileData::new(id, tile);
                        if let Some(style) = style {
                            data.prepare(&style, &source_name);
                        }
                        data
                    })
                })
                .await;
                if !shared.current(generation) {
                    return;
                }
                match decoded {
                    Ok(Ok(data)) => {
                        log::debug!(
                            "day-piece-map: tile {name} {id:?}: {size} bytes, fetched in {:.0} ms, decoded and bucketed in {:.1} ms {}",
                            fetched.as_secs_f64() * 1000.0,
                            started
                                .elapsed()
                                .checked_sub(fetched)
                                .unwrap()
                                .as_secs_f64()
                                * 1000.0,
                            if cfg!(target_arch = "wasm32") {
                                "inline (the web has no worker threads)"
                            } else {
                                "off the UI thread"
                            }
                        );
                        Slot::Loaded(Arc::new(data))
                    }
                    Ok(Err(e)) => {
                        log::warn!("day-piece-map: tile {name} {id:?}: {e}");
                        Slot::Missing
                    }
                    Err(e) => {
                        log::warn!("day-piece-map: tile {name} {id:?}: {e}");
                        Slot::Missing
                    }
                }
            }
            Ok(None) => Slot::Missing,
            Err(e) => {
                log::warn!("day-piece-map: tile {name} {id:?}: {e}");
                Slot::Missing
            }
        };
        let mut st = shared.state.borrow_mut();
        if let Some(entry) = st.tiles.get_mut(&(name, id)) {
            *entry = slot;
        }
        st.tiles_version += 1;
        drop(st);
        let pending = shared.view.pending.get_untracked().saturating_sub(1);
        shared.view.pending.set(pending);
        shared.repaint.notify();
    });
}

/// How much geometry a recording carries: ops, fills, strokes, path segments and image draws,
/// for the raster log (the painters' cost follows segments and images, not pixels).
fn geometry_counts(ops: &[DrawOp]) -> (usize, usize, usize, usize, usize) {
    let segs = |shape: &Shape| match shape {
        Shape::Path(p) => p.segs.len(),
        Shape::Polygon(pts) => pts.len(),
        _ => 1,
    };
    let (mut fills, mut strokes, mut segments, mut images) = (0, 0, 0, 0);
    for op in ops {
        match op {
            DrawOp::Fill(shape, _) => {
                fills += 1;
                segments += segs(shape);
            }
            DrawOp::Stroke(shape, _, _) => {
                strokes += 1;
                segments += segs(shape);
            }
            DrawOp::Image { .. } => images += 1,
            _ => {}
        }
    }
    (ops.len(), fills, strokes, segments, images)
}

/// A monotonic stopwatch on every target, the web included (`day_core::frame::now_secs`).
struct Stopwatch(f64);

impl Stopwatch {
    fn start() -> Stopwatch {
        Stopwatch(day_core::frame::now_secs())
    }

    fn elapsed(&self) -> std::time::Duration {
        std::time::Duration::from_secs_f64((day_core::frame::now_secs() - self.0).max(0.0))
    }
}
