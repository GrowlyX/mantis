//! Pictures of the product from named viewpoints, as PNG. This is how the
//! design agent sees what it has made.

use crate::scene::{CaseView, Scene, SceneOptions, ViewMode, build_scene};
use crate::{Camera, HALF_FOV_TAN, RenderOptions, V3, render};
use mantis_core::Board;
use mantis_core::model3d::ModelStore;
use std::f32::consts::{FRAC_PI_2, PI};

/// The viewpoints by name: which way the camera turns, how far it looks down, and whether it is flat-on.
pub const VIEWS: [(&str, f32, f32, bool); 9] = [
    ("iso", -0.55, 0.62, false),
    ("iso_back", PI - 0.55, 0.62, false),
    ("below", -0.55, -0.62, false),
    ("top", 0.0, FRAC_PI_2, true),
    ("bottom", 0.0, -FRAC_PI_2, true),
    ("front", 0.0, 0.0, true),
    ("back", PI, 0.0, true),
    ("left", -FRAC_PI_2, 0.0, true),
    ("right", FRAC_PI_2, 0.0, true),
];

pub struct Shot {
    pub view: String,
    pub png: Vec<u8>,
}

pub struct ShotOptions {
    pub case: CaseView,
    pub explode: bool,
    /// Frame this sphere (centre and radius) instead of the whole product.
    pub focus: Option<(V3, f32)>,
    pub size: (usize, usize),
}

impl Default for ShotOptions {
    fn default() -> Self {
        ShotOptions { case: CaseView::Closed, explode: false, focus: None, size: (880, 660) }
    }
}

fn sphere_of(scene: &Scene) -> (V3, f32) {
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in scene.tris.iter().flat_map(|t| t.p) {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    if lo[0] > hi[0] {
        return ([0.0; 3], 10.0);
    }
    ([(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0, (lo[2] + hi[2]) / 2.0], ((hi[0] - lo[0]).powi(2) + (hi[1] - lo[1]).powi(2) + (hi[2] - lo[2]).powi(2)).sqrt() / 2.0)
}

/// Draw the board and everything built around it from each named view. Unknown names are skipped.
pub fn shots(board: &Board, models: &ModelStore, views: &[String], opts: &ShotOptions) -> Vec<Shot> {
    let scene = build_scene(board, &SceneOptions { mode: ViewMode::Realistic, case: opts.case, explode: if opts.explode { 15.0 } else { 0.0 }, wires: true, ..Default::default() }, models);
    let (centre, radius) = opts.focus.unwrap_or_else(|| sphere_of(&scene));
    let (w, h) = opts.size;
    let aspect = w as f32 / h as f32;
    let mut gpu = crate::gpu::GpuRenderer::new();
    if let Some(g) = gpu.as_mut() {
        g.set_scene(&scene);
        g.set_overlay(&Scene::default());
    }
    // A mid-grey backdrop, so black parts and white parts both stand out from it.
    let ropts = RenderOptions { background: [98, 102, 110], ..Default::default() };
    let mut out = Vec::new();
    for name in views {
        let Some(&(_, yaw, pitch, ortho)) = VIEWS.iter().find(|v| v.0 == name) else { continue };
        let fit = (radius.max(1.0) / HALF_FOV_TAN).max(radius.max(1.0) / (HALF_FOV_TAN * aspect));
        let cam = Camera { target: centre, yaw, pitch, dist: fit * if ortho { 1.02 } else { 0.98 }, ortho };
        let frame = match gpu.as_mut() {
            Some(g) => g.render(&cam, w, h, &ropts),
            None => render(&scene, &cam, w, h, &ropts),
        };
        out.push(Shot { view: name.clone(), png: frame.png() });
    }
    out
}
