//! The board view: asks for frames as the board or the view of it changes, and
//! maps the pointer to objects.
//!
//! Building the scene and drawing it never happen on the interface's thread.
//! The view describes the frame it wants as a [`Job`] and hands it to a render
//! thread, which owns the renderer, the part models and the built scene. The
//! interface goes on showing the last frame it was given until the next arrives,
//! so a board that takes a second to rebuild costs the window nothing.

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui::{Bounds, Corners, Pixels, RenderImage, Window, point, px, size};
use mantis_agent::Snapshot;
use mantis_core::Board;
use mantis_core::geom::to_mm;
use mantis_fab::models::ModelStore;
use mantis_render::gpu::GpuRenderer;
use mantis_render::replay::Replay;
use mantis_render::{Camera, CaseView, Frame, Pick, RenderOptions, Scene, SceneOptions, ViewMode, build_object, build_scene, build_wires, build_wires_except, render, wire_tube};
use smallvec::SmallVec;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// Everything a frame depends on. Two equal keys are the same picture.
#[derive(Copy, Clone, PartialEq)]
struct Key {
    version: u64,
    wires: u64,
    mode: ViewMode,
    camera: Camera,
    w: usize,
    h: usize,
    selected: Pick,
    hovered: Pick,
    stage: [u8; 3],
    case: CaseView,
    exploded: bool,
    dragging: Pick,
    tick: u64,
}

/// What a frame shows besides the board itself.
enum Content {
    Board,
    /// A wire in hand, as its simulation now has it, over the wires left where they were.
    Wire { others: Arc<Scene>, points: Vec<[f64; 3]>, radius: f64, color: [u8; 3], wire: usize },
    /// One moment of a gravity test.
    Play { replay: Arc<Replay>, report: Arc<mantis_sim::Report>, run: usize, seconds: f32, table: [u8; 3] },
}

/// One frame to draw.
struct Job {
    key: Key,
    board: Arc<Board>,
    scene: SceneOptions,
    render: RenderOptions,
    content: Content,
}

/// A drawn frame on its way back to the interface.
pub struct Rendered {
    key: Key,
    /// What is under each pixel. Its colour bytes have been taken out into `pixels`.
    frame: Frame,
    /// B, G, R, A, as GPUI wants them.
    pixels: Vec<u8>,
    /// The space wires must stay in, as the scene has it.
    cavity: Option<[f64; 6]>,
}

/// The frame wanted next. A newer one replaces one not yet started, so the render thread
/// always draws the latest and never works through a backlog.
#[derive(Default)]
struct Wanted {
    next: Mutex<(Option<Job>, bool)>,
    ready: Condvar,
}

impl Wanted {
    fn ask(&self, job: Job) {
        self.next.lock().unwrap().0 = Some(job);
        self.ready.notify_one();
    }

    /// No more frames will be asked for.
    fn close(&self) {
        self.next.lock().unwrap().1 = true;
        self.ready.notify_one();
    }

    /// The next frame to draw, waiting for one. `None` once the view is gone.
    fn take(&self) -> Option<Job> {
        let mut next = self.next.lock().unwrap();
        loop {
            if let Some(job) = next.0.take() {
                return Some(job);
            }
            if next.1 {
                return None;
            }
            next = self.ready.wait(next).unwrap();
        }
    }
}

/// The render thread: draws each frame asked for and sends it back.
fn draw_frames(wanted: Arc<Wanted>, models: Arc<Mutex<ModelStore>>, fetched: Arc<AtomicBool>, metal: Arc<AtomicBool>, done: UnboundedSender<Rendered>) {
    let mut gpu = GpuRenderer::new();
    metal.store(gpu.is_some(), Ordering::SeqCst);
    // The scene is rebuilt and uploaded only when the board or the view of it changes; loose
    // wires are kept apart from it so dragging one redoes only those.
    let mut scene: Option<(u64, SceneOptions, usize, Scene)> = None;
    let mut wires: Option<(u64, u64, Pick, Scene)> = None;
    let fetching = Arc::new(AtomicBool::new(false));
    while let Some(job) = wanted.take() {
        let started = std::time::Instant::now();
        let Key { version, wires: wire_version, mode, camera, w, h, dragging, .. } = job.key;
        let mut store = models.lock().unwrap();
        // Models already on disk load here; anything else is fetched and asked for again.
        if !mantis_fab::models::missing(&job.board, &store).is_empty() {
            mantis_fab::models::load_for_board(&job.board, &mut store, false);
            let missing = mantis_fab::models::missing(&job.board, &store);
            if !missing.is_empty() && !fetching.swap(true, Ordering::SeqCst) {
                let (fetched, fetching) = (fetched.clone(), fetching.clone());
                std::thread::spawn(move || {
                    let got = missing.iter().filter(|id| mantis_fab::models::model_text(id, true).is_ok()).count();
                    fetching.store(false, Ordering::SeqCst);
                    if got > 0 {
                        fetched.store(true, Ordering::SeqCst);
                    }
                });
            }
        }
        match &job.content {
            Content::Play { replay, report, run, seconds, table } => {
                let moment = report.runs[*run].at(*seconds);
                let now = replay.frame(report, *run, &moment, *table);
                if let Some(gpu) = gpu.as_mut() {
                    gpu.set_scene(&now);
                    gpu.set_overlay(&Scene::default());
                }
                // Marked with versions no board has, so the live scene is rebuilt when the replay ends.
                scene = Some((u64::MAX, job.scene, usize::MAX, now));
                wires = Some((u64::MAX, u64::MAX, Pick::None, Scene::default()));
            }
            content => {
                if scene.as_ref().is_none_or(|(v, o, n, _)| *v != version || *o != job.scene || *n != store.len()) {
                    let built = build_scene(&job.board, &job.scene, &store);
                    if let Some(gpu) = gpu.as_mut() {
                        gpu.set_scene(&built);
                    }
                    scene = Some((version, job.scene, store.len(), built));
                    wires = None;
                }
                let cavity = scene.as_ref().and_then(|x| x.3.cavity);
                if let Content::Wire { others, points, radius, color, wire } = content {
                    let mut overlay = Scene::default();
                    overlay.tris.extend(others.tris.iter().copied());
                    wire_tube(&mut overlay, points, *radius, *color, *wire);
                    if let Some(gpu) = gpu.as_mut() {
                        gpu.set_overlay(&overlay);
                    }
                    wires = Some((u64::MAX, u64::MAX, Pick::None, overlay));
                } else if wires.as_ref().is_none_or(|(v, wv, d, _)| *v != version || *wv != wire_version || *d != dragging) {
                    let mut loose = if mode == ViewMode::Realistic { build_wires(&job.board, cavity) } else { Scene::default() };
                    // Whatever is being dragged is drawn here too, at its current position.
                    if dragging != Pick::None {
                        loose.tris.extend(build_object(&job.board, &job.scene, &store, dragging).tris);
                    }
                    if let Some(gpu) = gpu.as_mut() {
                        gpu.set_overlay(&loose);
                    }
                    wires = Some((version, wire_version, dragging, loose));
                }
            }
        }
        drop(store);
        let mut frame = match gpu.as_mut() {
            Some(gpu) => gpu.render(&camera, w, h, &job.render),
            None => {
                // No Metal device: draw on the CPU, wires included.
                let (built, loose) = (&scene.as_ref().unwrap().3, &wires.as_ref().unwrap().3);
                let mut all = Scene::default();
                all.tris.extend(built.tris.iter().chain(&loose.tris).copied());
                all.decals.extend(built.decals.iter().cloned());
                render(&all, &camera, w, h, &job.render)
            }
        };
        // GPUI wants BGRA, which is what the GPU path already produces. Only the ids are
        // needed afterwards, so the pixels are handed over, not copied.
        let mut pixels = std::mem::take(&mut frame.rgba);
        if !frame.bgra {
            for px in pixels.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }
        if std::env::var_os("MANTIS_TRACE").is_some() {
            eprintln!("frame {w}x{h} in {:.1} ms", started.elapsed().as_secs_f64() * 1000.0);
        }
        let cavity = scene.as_ref().and_then(|x| x.3.cavity);
        if done.unbounded_send(Rendered { key: job.key, frame, pixels, cavity }).is_err() {
            return;
        }
    }
}

/// A wire in the user's hand. It is a running simulation, stepped on every
/// frame, so what is drawn is the wire moving and not a string of fresh answers.
pub struct LiveWire {
    pub wire: usize,
    /// The point of the rope being held.
    pub point: usize,
    pub rope: mantis_core::wires::Rope,
    /// Where the pointer wants that point to be.
    pub target: [f64; 3],
    pub color: [u8; 3],
    /// The other wires, drawn once when this one was picked up.
    others: Arc<Scene>,
    pub moved: bool,
}

/// A gravity test being replayed in place of the live board.
pub struct Play {
    pub report: Arc<mantis_sim::Report>,
    /// Which way up is showing.
    pub run: usize,
    started: std::time::Instant,
    replay: Arc<Replay>,
    /// The board the test was run on, and its version. A change to the board ends the replay.
    board: Arc<Board>,
    version: u64,
    see_through: bool,
    /// The camera and case view to go back to.
    before: (Option<Camera>, CaseView),
    /// True once the last frame has been asked for, so no more are.
    settled: bool,
}

/// Everything the view remembers between frames.
pub struct Viewport {
    pub mode: ViewMode,
    /// How the enclosure is drawn, and whether its pieces are pulled apart.
    pub case: CaseView,
    pub exploded: bool,
    pub camera: Option<Camera>,
    /// Everything there is to see, when parts reach beyond the board: `[x0, y0, z0, x1, y1, z1]`.
    pub extent: Option<[f32; 6]>,
    /// The camera the view chose for itself, so it can choose again until it is moved by hand.
    auto: Option<Camera>,
    pub selected: Pick,
    pub hovered: Pick,
    /// The object being dragged. It is drawn in the overlay so the scene stays put.
    pub dragging: Pick,
    pub live: Option<LiveWire>,
    pub play: Option<Play>,
    /// Counts simulated frames, so each one is drawn.
    tick: u64,
    /// Where the view sits in the window, in logical pixels.
    pub bounds: Bounds<Pixels>,
    pub scale: f32,
    /// The frame last asked for, the one on screen, and the render thread they are asked of.
    asked: Option<Key>,
    shown: Option<Key>,
    wanted: Arc<Wanted>,
    /// Frames coming back, until whoever owns the view takes them to listen for.
    drawn: Option<UnboundedReceiver<Rendered>>,
    /// Real part models, loaded from the on-disk cache as boards need them. The render
    /// thread fills it; a replay reads it.
    models: Arc<Mutex<ModelStore>>,
    /// Set by a background download so the next frame picks up new models.
    pub fetched: Arc<AtomicBool>,
    /// True once the render thread has a Metal device.
    metal: Arc<AtomicBool>,
    /// The frame on screen: what is under each of its pixels, and the picture itself.
    frame: Option<Frame>,
    image: Option<Arc<RenderImage>>,
    cavity: Option<[f64; 6]>,
    /// Images replaced since the last paint; their atlas tiles are freed then.
    stale: Vec<Arc<RenderImage>>,
}

impl Drop for Viewport {
    fn drop(&mut self) {
        // Lets the render thread finish.
        self.wanted.close();
    }
}

impl Viewport {
    pub fn new() -> Viewport {
        let (wanted, models, fetched, metal) = (Arc::new(Wanted::default()), Arc::new(Mutex::new(ModelStore::default())), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (done, drawn) = unbounded();
        {
            let (wanted, models, fetched, metal) = (wanted.clone(), models.clone(), fetched.clone(), metal.clone());
            std::thread::Builder::new().name("mantis-render".into()).spawn(move || draw_frames(wanted, models, fetched, metal, done)).expect("the render thread starts");
        }
        Viewport {
            mode: ViewMode::Realistic,
            case: CaseView::Closed,
            exploded: false,
            camera: None,
            extent: None,
            auto: None,
            selected: Pick::None,
            hovered: Pick::None,
            dragging: Pick::None,
            live: None,
            play: None,
            tick: 0,
            bounds: Bounds::default(),
            scale: 2.0,
            asked: None,
            shown: None,
            wanted,
            drawn: Some(drawn),
            models,
            fetched,
            metal,
            frame: None,
            image: None,
            cavity: None,
            stale: Vec::new(),
        }
    }

    /// The frames the render thread sends back. Taken once, by whoever will pass each to [`Self::show`].
    pub fn frames(&mut self) -> Option<UnboundedReceiver<Rendered>> {
        self.drawn.take()
    }

    /// Put a finished frame on screen.
    pub fn show(&mut self, drawn: Rendered) {
        let Rendered { key, frame, pixels, cavity } = drawn;
        if let Some(buf) = image::RgbaImage::from_raw(key.w as u32, key.h as u32, pixels) {
            let img = Arc::new(RenderImage::new(SmallVec::from_elem(image::Frame::new(buf), 1)));
            if let Some(old) = self.image.replace(img) {
                self.stale.push(old);
            }
        }
        self.frame = Some(frame);
        self.cavity = cavity;
        self.shown = Some(key);
    }

    /// True until the first frame has arrived.
    pub fn blank(&self) -> bool {
        self.image.is_none()
    }

    /// True while the frame on screen is of an earlier version of the board than the one asked for.
    pub fn behind(&self) -> bool {
        matches!((self.asked, self.shown), (Some(asked), Some(shown)) if asked.version != shown.version)
    }

    /// Draw again even if nothing the view knows of has changed: new part models have arrived.
    pub fn redraw(&mut self) {
        self.asked = None;
    }

    pub fn set_mode(&mut self, mode: ViewMode) {
        if self.mode != mode {
            self.mode = mode;
            self.camera = None;
        }
    }

    /// Replay a gravity test, starting with one way up. The case is drawn see-through when
    /// something moves inside it, since a closed case would hide exactly that.
    pub fn start_play(&mut self, board: &Arc<Board>, version: u64, report: Arc<mantis_sim::Report>, run: usize) {
        let before = self.play.take().map(|p| p.before).unwrap_or((self.camera, self.case));
        if report.moves_inside() || self.case == CaseView::Hidden {
            self.case = CaseView::Ghost;
        }
        self.mode = ViewMode::Realistic;
        self.exploded = false;
        self.live = None;
        self.selected = Pick::None;
        let see_through = self.case == CaseView::Ghost;
        let replay = Arc::new(Replay::new(board, &self.models.lock().unwrap(), &report, see_through));
        self.play = Some(Play { report, run, started: std::time::Instant::now(), replay, board: board.clone(), version, see_through, before, settled: false });
        self.show_way(run);
    }

    /// Show another way up, or the same one again from the start.
    pub fn show_way(&mut self, run: usize) {
        let (w, h) = self.device_size();
        let from = self.camera.unwrap_or_else(|| Camera::fit(100.0, 60.0, w as f32 / h as f32, false));
        if let Some(play) = self.play.as_mut() {
            play.run = run.min(5);
            play.started = std::time::Instant::now();
            play.settled = false;
            self.camera = Some(play.replay.camera(&play.report, play.run, from, w as f32 / h as f32));
            self.tick += 1;
        }
    }

    /// Go back to the live board.
    pub fn stop_play(&mut self) {
        if let Some(play) = self.play.take() {
            (self.camera, self.case) = play.before;
            self.asked = None;
        }
    }

    /// Reframe the board on the next draw.
    /// Say how far the things on show reach. A view that has not been moved by hand frames them anew.
    pub fn set_extent(&mut self, extent: Option<[f32; 6]>) {
        if extent == self.extent {
            return;
        }
        self.extent = extent;
        if self.camera.is_none() || self.camera == self.auto {
            self.camera = None;
            self.auto = None;
        }
    }

    pub fn refit(&mut self) {
        self.auto = None;
        self.camera = None;
    }

    fn device_size(&self) -> (usize, usize) {
        let w = (f32::from(self.bounds.size.width) * self.scale).round().max(1.0) as usize;
        let h = (f32::from(self.bounds.size.height) * self.scale).round().max(1.0) as usize;
        (w.min(4096), h.min(4096))
    }

    /// Window position to a pixel in the rendered frame.
    pub fn to_frame(&self, pos: gpui::Point<Pixels>) -> Option<(f32, f32)> {
        if !self.bounds.contains(&pos) {
            return None;
        }
        Some((f32::from(pos.x - self.bounds.origin.x) * self.scale, f32::from(pos.y - self.bounds.origin.y) * self.scale))
    }

    pub fn pick_at(&self, pos: gpui::Point<Pixels>) -> Pick {
        match (self.to_frame(pos), &self.frame) {
            // The frame on screen may be a size behind the view while it is being resized.
            (Some((x, y)), Some(f)) => {
                let (w, h) = self.device_size();
                f.pick((x * f.w as f32 / w as f32) as usize, (y * f.h as f32 / h as f32) as usize)
            }
            _ => Pick::None,
        }
    }

    /// Screen position, in frame pixels, of a point in board space.
    pub fn project(&self, p: [f32; 3]) -> Option<[f32; 2]> {
        let (w, h) = self.device_size();
        self.camera.as_ref()?.project(p, w as f32, h as f32).map(|s| [s[0], s[1]])
    }

    /// Where a point in board space is drawn, in window coordinates.
    pub fn screen_point(&self, p: [f32; 3]) -> Option<gpui::Point<Pixels>> {
        let at = self.project(p)?;
        Some(point(self.bounds.origin.x + px(at[0] / self.scale), self.bounds.origin.y + px(at[1] / self.scale)))
    }

    /// Where the pointer meets the horizontal plane at height `z`, in millimetres.
    pub fn plane_point(&self, pos: gpui::Point<Pixels>, z: f32) -> Option<[f32; 2]> {
        let (w, h) = self.device_size();
        let (x, y) = self.to_frame(pos)?;
        self.camera.as_ref()?.unproject_at(x, y, w as f32, h as f32, z)
    }

    pub fn frame_height(&self) -> f32 {
        self.device_size().1 as f32
    }

    /// Ask for the frame these bounds and this board call for, unless it is the one already
    /// asked for. Never waits: the frame arrives through [`Self::show`].
    pub fn prepare(&mut self, bounds: Bounds<Pixels>, scale: f32, design: &Snapshot, stage: [u8; 3], accent: [u8; 3]) {
        self.bounds = bounds;
        self.scale = scale;
        let (w, h) = self.device_size();
        // A replay shows the board as it was tested; once the board changes it is out of date.
        if self.play.as_ref().is_some_and(|p| p.version != design.version) {
            self.stop_play();
        }
        let (bw, bh) = (to_mm(design.board.outline.w) as f32, to_mm(design.board.outline.h) as f32);
        let (extent, top_down) = (self.extent, self.mode == ViewMode::Layout);
        let camera = *self.camera.get_or_insert_with(|| match extent {
            Some(e) if !top_down => Camera::fit_box([e[0].min(0.0), e[1].min(0.0), e[2]], [e[3].max(bw), e[4].max(bh), e[5]], w as f32 / h as f32),
            _ => Camera::fit(bw, bh, w as f32 / h as f32, top_down),
        });
        if self.auto.is_none() {
            self.auto = Some(camera);
        }
        let key = Key { version: design.version, wires: design.wire_version, mode: self.mode, camera, w, h, selected: self.selected, hovered: self.hovered, stage, case: self.case, exploded: self.exploded, dragging: self.dragging, tick: self.tick };
        if self.asked == Some(key) {
            return;
        }
        let content = if let Some(play) = self.play.as_mut() {
            let see_through = self.case != CaseView::Closed;
            if play.see_through != see_through {
                play.replay = Arc::new(Replay::new(&play.board, &self.models.lock().unwrap(), &play.report, see_through));
                play.see_through = see_through;
            }
            let seconds = play.started.elapsed().as_secs_f32();
            play.settled = play.report.runs[play.run].at(seconds).done;
            // The table is a shade off the background, lighter on dark and darker on light.
            let table = stage.map(|c| if stage[1] > 128 { c.saturating_sub(16) } else { c.saturating_add(12) });
            Content::Play { replay: play.replay.clone(), report: play.report.clone(), run: play.run, seconds, table }
        } else if let Some(live) = self.live.as_mut() {
            // A wire in hand: advance it, in small steps so it is led round things rather
            // than through them, and draw it as it now is.
            for k in 0..10 {
                live.rope.pull(live.point, live.target);
                live.rope.step();
                if k >= 1 && !live.rope.trailing(live.point, live.target) {
                    break;
                }
            }
            Content::Wire { others: live.others.clone(), points: live.rope.pts.clone(), radius: live.rope.radius, color: live.color, wire: live.wire }
        } else {
            Content::Board
        };
        let scene = SceneOptions { mode: self.mode, case: self.case, explode: if self.exploded { 15.0 } else { 0.0 }, wires: false, hide: self.dragging };
        let render = RenderOptions { background: stage, ssaa: if scale >= 1.5 { 1 } else { 2 }, selected: self.selected, hovered: self.hovered, accent };
        self.asked = Some(key);
        self.wanted.ask(Job { key, board: design.board.clone(), scene, render, content });
    }

    /// Pick a wire up at the rope point nearest the pointer.
    pub fn hold_wire(&mut self, board: &Board, wire: usize, pos: gpui::Point<Pixels>) -> bool {
        let Some((fx, fy)) = self.to_frame(pos) else { return false };
        let cavity = self.cavity;
        let Some(w) = board.wires.get(wire) else { return false };
        let Some(rope) = mantis_core::wires::rope(board, cavity, w) else { return false };
        let on_screen = |p: &[f64; 3]| self.project([p[0] as f32, p[1] as f32, p[2] as f32]).map(|q| (q[0] - fx).hypot(q[1] - fy));
        let n = rope.pts.len();
        let Some((mut point, _)) = (1..n - 1).filter_map(|i| Some((i, on_screen(&rope.pts[i])?))).min_by(|a, b| a.1.total_cmp(&b.1)) else { return false };
        // Taking hold next to a point that is already held moves that one.
        if let Some(held) = (1..n - 1).filter(|i| rope.pinned[*i].is_some()).min_by_key(|i| i.abs_diff(point)).filter(|i| i.abs_diff(point) <= 3) {
            point = held;
        }
        let target = rope.pts[point];
        self.live = Some(LiveWire { wire, point, target, color: mantis_core::wires::color_rgb(&w.color), others: Arc::new(build_wires_except(board, cavity, Some(wire))), rope, moved: false });
        true
    }

    /// Pick a wire up by its middle and aim it at a point in space. Scripted tests use this.
    pub fn hold_wire_near(&mut self, board: &Board, wire: usize, target: [f64; 3]) {
        let cavity = self.cavity();
        let Some(w) = board.wires.get(wire) else { return };
        let Some(rope) = mantis_core::wires::rope(board, cavity, w) else { return };
        let point = rope.pts.len() / 2;
        let target = mantis_core::wires::reachable(board, cavity, target, rope.radius);
        self.live = Some(LiveWire { wire, point, target, color: mantis_core::wires::color_rgb(&w.color), others: Arc::new(build_wires_except(board, cavity, Some(wire))), rope, moved: true });
    }

    /// The space wires must stay in, as the scene last knew it.
    pub fn cavity(&self) -> Option<[f64; 6]> {
        self.cavity
    }

    /// Ask for another frame while something is in motion.
    pub fn animating(&mut self) -> bool {
        if self.live.is_some() || self.play.as_ref().is_some_and(|p| !p.settled) {
            self.tick += 1;
            true
        } else {
            false
        }
    }

    /// Which renderer is in use.
    pub fn renderer(&self) -> &'static str {
        if self.metal.load(Ordering::SeqCst) { "Metal" } else { "CPU" }
    }

    pub fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window) {
        for old in self.stale.drain(..) {
            let _ = window.drop_image(old);
        }
        if let Some(img) = &self.image {
            let _ = window.paint_image(Bounds::new(point(bounds.origin.x, bounds.origin.y), size(bounds.size.width, bounds.size.height)), Corners::all(px(0.)), img.clone(), 0, false);
        }
    }
}
