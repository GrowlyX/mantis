//! Replaying a gravity test: the scene is built once, then re-posed for each
//! instant from the positions the simulation recorded.

use crate::scene::{CaseView, Scene, SceneOptions, ViewMode, build_scene, posed, slab_under};
use crate::{Camera, HALF_FOV_TAN, V3};
use mantis_core::Board;
use mantis_core::mech::Member;
use mantis_core::model3d::ModelStore;
use mantis_sim::{Moment, Report};
use std::collections::HashMap;

pub struct Replay {
    base: Scene,
    /// The middle of the product, which it is turned about.
    centre: V3,
    radius: f32,
    body: HashMap<Member, usize>,
}

impl Replay {
    /// The assembled product as it is tested: nothing pulled apart, no wires. The case can be
    /// drawn see-through, to watch what moves inside it.
    pub fn new(board: &Board, models: &ModelStore, report: &Report, see_through: bool) -> Replay {
        let case = if see_through { CaseView::Ghost } else { CaseView::Closed };
        let base = build_scene(board, &SceneOptions { mode: ViewMode::Realistic, case, explode: 0.0, wires: false, ..Default::default() }, models);
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for p in base.tris.iter().flat_map(|t| t.p) {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        let centre = [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0, (lo[2] + hi[2]) / 2.0];
        let radius = ((hi[0] - lo[0]).powi(2) + (hi[1] - lo[1]).powi(2) + (hi[2] - lo[2]).powi(2)).sqrt() / 2.0;
        let body = report.bodies.iter().enumerate().flat_map(|(i, b)| b.members.iter().map(move |m| (*m, i))).collect();
        Replay { base, centre, radius, body }
    }

    /// The scene at one instant of one way up, with the table things land on.
    pub fn frame(&self, report: &Report, run: usize, moment: &Moment, table: [u8; 3]) -> Scene {
        let r = &report.runs[run];
        let mut scene = posed(&self.base, &|member, p| r.show(moment, self.body.get(&member).copied().unwrap_or(0), self.centre, p));
        slab_under(&mut scene, [self.centre[0], self.centre[1], r.table_height(self.centre)], self.radius * 3.0, table);
        scene
    }

    /// A camera that keeps the turned product and the table below it in view, looking from where `from` looks.
    pub fn camera(&self, report: &Report, run: usize, from: Camera, aspect: f32) -> Camera {
        let floor = report.runs[run].table_height(self.centre);
        let half = (self.centre[2] + self.radius - floor) / 2.0;
        let radius = self.radius.max(half) + 6.0;
        // A little further back than a tight fit, so the toolbar does not cover the top.
        let dist = (radius / HALF_FOV_TAN).max(radius / (HALF_FOV_TAN * aspect.max(0.1))) * 1.15;
        Camera { target: [self.centre[0], self.centre[1], floor + half], dist, ortho: false, pitch: from.pitch.clamp(0.25, 1.1), ..from }
    }
}
