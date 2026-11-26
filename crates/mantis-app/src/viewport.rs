//! The board view: renders frames on demand and maps the pointer to objects.

use gpui::{Bounds, Corners, Pixels, RenderImage, Window, point, px, size};
use mantis_agent::Session;
use mantis_core::geom::to_mm;
use mantis_render::{Camera, Frame, Pick, RenderOptions, Scene, ViewMode, build_scene, render};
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
}

/// Everything the view remembers between frames.
pub struct Viewport {
    pub mode: ViewMode,
    pub camera: Option<Camera>,
    pub selected: Pick,
    pub hovered: Pick,
    /// Where the view sits in the window, in logical pixels.
    pub bounds: Bounds<Pixels>,
    pub scale: f32,
    key: Option<Key>,
    scene: Option<(u64, ViewMode, Scene)>,
    frame: Option<Frame>,
    image: Option<Arc<RenderImage>>,
    /// Images replaced since the last paint; their atlas tiles are freed then.
    stale: Vec<Arc<RenderImage>>,
}

impl Viewport {
    pub fn new() -> Viewport {
        Viewport {
            mode: ViewMode::Realistic,
            camera: None,
            selected: Pick::None,
            hovered: Pick::None,
            bounds: Bounds::default(),
            scale: 2.0,
            key: None,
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
        let key = Key { version: s.version, mode: self.mode, camera, w, h, selected: self.selected, hovered: self.hovered, stage };
        if self.key == Some(key) {
            return;
        }
        if self.scene.as_ref().is_none_or(|(v, m, _)| *v != s.version || *m != self.mode) {
            self.scene = Some((s.version, self.mode, build_scene(&s.board, self.mode)));
        }
        drop(s);
        let scene = &self.scene.as_ref().unwrap().2;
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
