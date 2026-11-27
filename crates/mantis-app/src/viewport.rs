//! The board view: renders frames on demand and maps the pointer to objects.

use gpui::{Bounds, Corners, Pixels, RenderImage, Window, point, px, size};
use mantis_agent::Session;
use mantis_core::geom::to_mm;
use mantis_render::{Camera, CaseView, Frame, Pick, RenderOptions, Scene, SceneOptions, ViewMode, build_scene, render};
use smallvec::SmallVec;
use std::sync::{Arc, Mutex};

#[derive(Copy, Clone, PartialEq)]
struct Key {
    version: u64,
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
            bounds: Bounds::default(),
            scale: 2.0,
            key: None,
            models: Default::default(),
            fetched: Default::default(),
            fetching: Default::default(),
            scene: None,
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
        let key = Key { version: s.version, mode: self.mode, camera, w, h, selected: self.selected, hovered: self.hovered, stage, models: self.models.len(), case: self.case, exploded: self.exploded };
        if self.key == Some(key) {
            return;
        }
        let opts = SceneOptions { mode: self.mode, case: self.case, explode: if self.exploded { 16.0 } else { 0.0 } };
        if self.scene.as_ref().is_none_or(|(v, o, n, _)| *v != s.version || *o != opts || *n != self.models.len()) {
            self.scene = Some((s.version, opts, self.models.len(), build_scene(&s.board, &opts, &self.models)));
        }
        drop(s);
        let scene = &self.scene.as_ref().unwrap().3;
        // Retina frames are already dense; supersample only on 1x displays.
        let opts = RenderOptions { background: stage, ssaa: if scale >= 1.5 { 1 } else { 2 }, selected: self.selected, hovered: self.hovered, accent };
        let frame = render(scene, &camera, w, h, &opts);

        // GPUI wants BGRA.
        let mut bgra = frame.rgba.clone();
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, bgra) {
            let img = Arc::new(RenderImage::new(SmallVec::from_elem(image::Frame::new(buf), 1)));
            if let Some(old) = self.image.replace(img) {
                self.stale.push(old);
            }
        }
        self.frame = Some(frame);
        self.key = Some(key);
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
