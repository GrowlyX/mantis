//! The board view: renders frames on demand and maps the pointer to objects.

use gpui::{Bounds, Corners, Pixels, RenderImage, Window, point, px, size};
use mantis_agent::Session;
use mantis_core::geom::to_mm;
use mantis_render::gpu::GpuRenderer;
use mantis_render::{Camera, CaseView, Frame, Pick, RenderOptions, Scene, SceneOptions, ViewMode, build_object, build_scene, build_wires, build_wires_except, render, wire_tube};
use smallvec::SmallVec;
use std::sync::{Arc, Mutex};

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
    models: usize,
    case: CaseView,
    exploded: bool,
    dragging: Pick,
    tick: u64,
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
    others: Scene,
    pub moved: bool,
}

/// Everything the view remembers between frames.
pub struct Viewport {
    pub mode: ViewMode,
    /// How the enclosure is drawn, and whether its pieces are pulled apart.
    pub case: CaseView,
    pub exploded: bool,
    pub camera: Option<Camera>,
    pub selected: Pick,
    pub hovered: Pick,
    /// The object being dragged. It is drawn in the overlay so the scene stays put.
    pub dragging: Pick,
    pub live: Option<LiveWire>,
    /// Counts simulated frames, so each one is drawn.
    tick: u64,
    /// Where the view sits in the window, in logical pixels.
    pub bounds: Bounds<Pixels>,
    pub scale: f32,
    key: Option<Key>,
    /// Real part models, loaded from the on-disk cache as boards need them.
    models: mantis_fab::models::ModelStore,
    /// Set by a background download so the next frame picks up new models.
    pub fetched: Arc<std::sync::atomic::AtomicBool>,
    fetching: Arc<std::sync::atomic::AtomicBool>,
    scene: Option<(u64, SceneOptions, usize, Scene)>,
    /// Loose wires, kept apart from the scene so dragging one redoes only this.
    wires: Option<(u64, u64, Pick, Scene)>,
    /// The Metal renderer. `None` falls back to the CPU rasteriser.
    gpu: Option<GpuRenderer>,
    frame: Option<Frame>,
    image: Option<Arc<RenderImage>>,
    /// Images replaced since the last paint; their atlas tiles are freed then.
    stale: Vec<Arc<RenderImage>>,
}

impl Viewport {
    pub fn new() -> Viewport {
        Viewport {
            mode: ViewMode::Realistic,
            case: CaseView::Closed,
            exploded: false,
            camera: None,
            selected: Pick::None,
            hovered: Pick::None,
            dragging: Pick::None,
            live: None,
            tick: 0,
            bounds: Bounds::default(),
            scale: 2.0,
            key: None,
            models: Default::default(),
            fetched: Default::default(),
            fetching: Default::default(),
            scene: None,
            wires: None,
            gpu: GpuRenderer::new(),
            frame: None,
            image: None,
            stale: Vec::new(),
        }
    }

    pub fn set_mode(&mut self, mode: ViewMode) {
        if self.mode != mode {
            self.mode = mode;
            self.camera = None;
        }
    }

    /// Reframe the board on the next draw.
    pub fn refit(&mut self) {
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
            (Some((x, y)), Some(f)) => f.pick(x as usize, y as usize),
            _ => Pick::None,
        }
    }

    /// Screen position, in frame pixels, of a point in board space.
    pub fn project(&self, p: [f32; 3]) -> Option<[f32; 2]> {
        let (w, h) = self.device_size();
        self.camera.as_ref()?.project(p, w as f32, h as f32).map(|s| [s[0], s[1]])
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

    /// Bring the frame up to date for these bounds. Cheap when nothing changed.
    pub fn prepare(&mut self, bounds: Bounds<Pixels>, scale: f32, session: &Arc<Mutex<Session>>, stage: [u8; 3], accent: [u8; 3]) {
        self.bounds = bounds;
        self.scale = scale;
        let (w, h) = self.device_size();
        let Ok(s) = session.lock() else { return };
        let (bw, bh) = (to_mm(s.board.outline.w) as f32, to_mm(s.board.outline.h) as f32);
        let camera = *self.camera.get_or_insert_with(|| Camera::fit(bw, bh, w as f32 / h as f32, self.mode == ViewMode::Layout));
        // Models already on disk load here; anything else is fetched in the background.
        use std::sync::atomic::Ordering;
        if !mantis_fab::models::missing(&s.board, &self.models).is_empty() {
            mantis_fab::models::load_for_board(&s.board, &mut self.models, false);
            let missing = mantis_fab::models::missing(&s.board, &self.models);
            if !missing.is_empty() && !self.fetching.swap(true, Ordering::SeqCst) {
                let (fetched, fetching) = (self.fetched.clone(), self.fetching.clone());
                std::thread::spawn(move || {
                    let got = missing.iter().filter(|id| mantis_fab::models::model_text(id, true).is_ok()).count();
                    fetching.store(false, Ordering::SeqCst);
                    if got > 0 {
                        fetched.store(true, Ordering::SeqCst);
                    }
                });
            }
        }
        let key = Key { version: s.version, wires: s.wire_version, mode: self.mode, camera, w, h, selected: self.selected, hovered: self.hovered, stage, models: self.models.len(), case: self.case, exploded: self.exploded, dragging: self.dragging, tick: self.tick };
        if self.key == Some(key) {
            return;
        }
        // The scene is rebuilt and uploaded only when the board or the view of it changes.
        let opts = SceneOptions { mode: self.mode, case: self.case, explode: if self.exploded { 16.0 } else { 0.0 }, wires: false, hide: self.dragging };
        if self.scene.as_ref().is_none_or(|(v, o, n, _)| *v != s.version || *o != opts || *n != self.models.len()) {
            let scene = build_scene(&s.board, &opts, &self.models);
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.set_scene(&scene);
            }
            self.scene = Some((s.version, opts, self.models.len(), scene));
            self.wires = None;
        }
        let started = std::time::Instant::now();
        // A wire in hand: advance it, in small steps so it is led round things
        // rather than through them, and draw it as it now is.
        if let Some(live) = self.live.as_mut() {
            for k in 0..10 {
                live.rope.pull(live.point, live.target);
                live.rope.step();
                if k >= 1 && !live.rope.trailing(live.point, live.target) {
                    break;
                }
            }
            let mut overlay = Scene::default();
            overlay.tris.extend(live.others.tris.iter().copied());
            wire_tube(&mut overlay, &live.rope.pts, live.rope.radius, live.color, live.wire);
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.set_overlay(&overlay);
            }
            self.wires = Some((u64::MAX, u64::MAX, Pick::None, overlay));
        }
        // Wires are re-solved whenever one moves; that is all a drag has to redo.
        if self.live.is_none() && self.wires.as_ref().is_none_or(|(v, wv, d, _)| *v != s.version || *wv != s.wire_version || *d != self.dragging) {
            let cavity = self.scene.as_ref().and_then(|x| x.3.cavity);
            let mut wires = if self.mode == ViewMode::Realistic { build_wires(&s.board, cavity) } else { Scene::default() };
            // Whatever is being dragged is drawn here too, at its current position.
            if self.dragging != Pick::None {
                wires.tris.extend(build_object(&s.board, &opts, &self.models, self.dragging).tris);
            }
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.set_overlay(&wires);
            }
            self.wires = Some((s.version, s.wire_version, self.dragging, wires));
        }
        drop(s);
        let ropts = RenderOptions { background: stage, ssaa: if scale >= 1.5 { 1 } else { 2 }, selected: self.selected, hovered: self.hovered, accent };
        let frame = match self.gpu.as_mut() {
            Some(gpu) => gpu.render(&camera, w, h, &ropts),
            None => {
                // No Metal device: draw on the CPU, wires included.
                let (scene, wires) = (&self.scene.as_ref().unwrap().3, &self.wires.as_ref().unwrap().3);
                let mut all = Scene::default();
                all.tris.extend(scene.tris.iter().chain(&wires.tris).map(|t| mantis_render::Tri { p: t.p, color: t.color, id: t.id, lit: t.lit, alpha: t.alpha }));
                render(&all, &camera, w, h, &ropts)
            }
        };

        // GPUI wants BGRA, which is what the GPU path already produces. Only the
        // ids are needed afterwards, so the pixels are handed over, not copied.
        let mut frame = frame;
        let mut bgra = std::mem::take(&mut frame.rgba);
        if !frame.bgra {
            for px in bgra.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
        }
        if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, bgra) {
            let img = Arc::new(RenderImage::new(SmallVec::from_elem(image::Frame::new(buf), 1)));
            if let Some(old) = self.image.replace(img) {
                self.stale.push(old);
            }
        }
        self.frame = Some(frame);
        self.key = Some(key);
        if std::env::var_os("MANTIS_TRACE").is_some() {
            eprintln!("frame {}x{} in {:.1} ms ({})", w, h, started.elapsed().as_secs_f64() * 1000.0, self.renderer());
        }
    }

    /// Pick a wire up at the rope point nearest the pointer.
    pub fn hold_wire(&mut self, board: &mantis_core::Board, wire: usize, pos: gpui::Point<Pixels>) -> bool {
        let Some((fx, fy)) = self.to_frame(pos) else { return false };
        let cavity = self.scene.as_ref().and_then(|x| x.3.cavity);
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
        self.live = Some(LiveWire { wire, point, target, color: mantis_core::wires::color_rgb(&w.color), others: build_wires_except(board, cavity, Some(wire)), rope, moved: false });
        true
    }

    /// Pick a wire up by its middle and aim it at a point in space. Scripted tests use this.
    pub fn hold_wire_near(&mut self, board: &mantis_core::Board, wire: usize, target: [f64; 3]) {
        let cavity = self.cavity();
        let Some(w) = board.wires.get(wire) else { return };
        let Some(rope) = mantis_core::wires::rope(board, cavity, w) else { return };
        let point = rope.pts.len() / 2;
        let target = mantis_core::wires::reachable(board, cavity, target, rope.radius);
        self.live = Some(LiveWire { wire, point, target, color: mantis_core::wires::color_rgb(&w.color), others: build_wires_except(board, cavity, Some(wire)), rope, moved: true });
    }

    /// The space wires must stay in, as the scene last knew it.
    pub fn cavity(&self) -> Option<[f64; 6]> {
        self.scene.as_ref().and_then(|x| x.3.cavity)
    }

    /// Ask for another frame while something is in motion.
    pub fn animating(&mut self) -> bool {
        if self.live.is_some() {
            self.tick += 1;
            true
        } else {
            false
        }
    }

    /// Which renderer is in use.
    pub fn renderer(&self) -> &'static str {
        if self.gpu.is_some() { "Metal" } else { "CPU" }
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
