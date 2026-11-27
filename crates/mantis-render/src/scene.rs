//! Turns a board into triangles.

use crate::{Pick, V3};
use mantis_core::board::{Board, Component, Layer, MechKind, Owner, ScrewHead};
use mantis_core::model3d::ModelStore;
use mantis_core::footprint::{Footprint, PadKind};
use mantis_core::geom::{Pt, Shape};
use mantis_core::mech::Member;
use mantis_core::parts::{BodyStyle, Part};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ViewMode {
    /// The finished board: solder mask, plated pads, silkscreen and parts.
    Realistic,
    /// Flat copper view: top layer red, bottom layer blue, no part bodies.
    Layout,
}

#[derive(Clone, Copy)]
pub struct Tri {
    pub p: [V3; 3],
    pub color: [u8; 3],
    pub id: u32,
    pub lit: bool,
    /// 255 is solid; lower values are see-through and cannot be picked.
    pub alpha: u8,
    pub finish: Finish,
}

/// The kind of surface a triangle has, beyond its colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Finish {
    /// 0 is matte; 255 polished.
    pub shine: u8,
    pub metal: bool,
}

/// A printed label laid on a surface.
#[derive(Clone)]
pub struct Decal {
    /// What it is stuck to, so it moves with it in a replay.
    pub member: Member,
    /// Each corner as `[x, y, z, u, v]`, `u` across and `v` down the picture.
    pub tris: Vec<[[f32; 5]; 3]>,
    pub image: std::sync::Arc<crate::raster::Raster>,
    /// 255 is solid.
    pub alpha: u8,
}

/// How the enclosure is drawn.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CaseView {
    /// As built, in its materials.
    Closed,
    /// Faint, so the board inside can be seen and clicked.
    Ghost,
    Hidden,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct SceneOptions {
    pub mode: ViewMode,
    pub case: CaseView,
    /// Millimetres each piece moves apart; 0 is assembled.
    pub explode: f32,
    /// Draw loose wires as part of the scene. Turn off to draw them
    /// separately with [`build_wires`], which is much cheaper to redo.
    pub wires: bool,
    /// Leave this object out, because it is being drawn separately while it is dragged.
    pub hide: Pick,
}

impl Default for SceneOptions {
    fn default() -> Self {
        SceneOptions { mode: ViewMode::Realistic, case: CaseView::Closed, explode: 0.0, wires: true, hide: Pick::None }
    }
}

#[derive(Default)]
pub struct Scene {
    pub tris: Vec<Tri>,
    /// Inside of the enclosure, kept so wires can be re-solved without rebuilding it.
    pub cavity: Option<[f64; 6]>,
    /// Which triangles belong to each separately moving thing. Whatever is in no range belongs to the board.
    pub members: Vec<(Member, std::ops::Range<usize>)>,
    /// Stickers, drawn over the surfaces they are stuck to.
    pub decals: Vec<Decal>,
}

type Rgb = [u8; 3];

struct Palette {
    mask: Rgb,
    mask_over_copper: Rgb,
    edge: Rgb,
    pad: Rgb,
    silk: Rgb,
    hole: Rgb,
    top_copper: Rgb,
    bottom_copper: Rgb,
}

fn palette(board: &Board, mode: ViewMode) -> Palette {
    if mode == ViewMode::Layout {
        return Palette {
            mask: [17, 20, 24],
            mask_over_copper: [0, 0, 0],
            edge: [17, 20, 24],
            pad: [214, 178, 76],
            silk: [198, 200, 190],
            hole: [6, 7, 9],
            top_copper: [196, 58, 54],
            bottom_copper: [56, 112, 204],
        };
    }
    let (mask, over) = match board.stackup.mask_color.as_str() {
        "black" => ([22, 24, 26], [44, 47, 50]),
        "blue" => ([18, 52, 116], [30, 80, 156]),
        "red" => ([132, 26, 24], [176, 44, 38]),
        "white" => ([226, 228, 226], [240, 242, 240]),
        _ => ([14, 92, 54], [26, 128, 76]),
    };
    let pad = if board.stackup.finish.to_lowercase().contains("enig") { [212, 176, 84] } else { [200, 203, 206] };
    let silk = if board.stackup.silk_color == "black" { [20, 20, 20] } else { [238, 238, 232] };
    Palette { mask, mask_over_copper: over, edge: [174, 152, 92], pad, silk, hole: [16, 18, 16], top_copper: over, bottom_copper: over }
}

const NM: f64 = 1e-6;

impl Scene {
    fn tri(&mut self, a: V3, b: V3, c: V3, color: Rgb, id: u32, lit: bool) {
        self.tris.push(Tri { p: [a, b, c], color, id, lit, alpha: 255, finish: Finish::default() });
    }

    /// Flat convex polygon at height `z`. Points are nanometres.
    fn poly(&mut self, pts: &[[f64; 2]], z: f32, color: Rgb, id: u32, lit: bool) {
        if pts.len() < 3 {
            return;
        }
        let v = |p: [f64; 2]| [(p[0] * NM) as f32, (p[1] * NM) as f32, z];
        for i in 1..pts.len() - 1 {
            self.tri(v(pts[0]), v(pts[i]), v(pts[i + 1]), color, id, lit);
        }
    }

    fn walls(&mut self, pts: &[[f64; 2]], z0: f32, z1: f32, color: Rgb, id: u32) {
        let n = pts.len();
        for i in 0..n {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            let (ax, ay, bx, by) = ((a[0] * NM) as f32, (a[1] * NM) as f32, (b[0] * NM) as f32, (b[1] * NM) as f32);
            self.tri([ax, ay, z0], [bx, by, z0], [bx, by, z1], color, id, true);
            self.tri([ax, ay, z0], [bx, by, z1], [ax, ay, z1], color, id, true);
        }
    }

    /// A round solid that tapers from radius `r0` at `z0` to `r1` at `z1`, capped at both ends.
    #[allow(clippy::too_many_arguments)]
    fn frustum(&mut self, x: f32, y: f32, r0: f32, z0: f32, r1: f32, z1: f32, color: Rgb, id: u32) {
        const N: usize = 28;
        let at = |i: usize, r: f32, z: f32| {
            let a = i as f32 / N as f32 * std::f32::consts::TAU;
            [x + r * a.cos(), y + r * a.sin(), z]
        };
        for i in 0..N {
            let (a0, b0, a1, b1) = (at(i, r0, z0), at(i + 1, r0, z0), at(i, r1, z1), at(i + 1, r1, z1));
            self.tri(a0, b0, b1, color, id, true);
            self.tri(a0, b1, a1, color, id, true);
            self.tri([x, y, z0], a0, b0, color, id, true);
            self.tri([x, y, z1], a1, b1, color, id, true);
        }
    }

    fn shape(&mut self, s: &Shape, z: f32, color: Rgb, id: u32) {
        self.poly(&s.outline(4), z, color, id, false);
    }
}

/// Places geometry given in a component's own millimetre frame.
struct Local<'a> {
    scene: &'a mut Scene,
    comp: &'a Component,
    thickness: f32,
    id: u32,
}

impl Local<'_> {
    fn world(&self, x: f32, y: f32, z: f32) -> V3 {
        let flip = self.comp.side == Layer::Bottom;
        let p = Pt::new((if flip { -x } else { x } as f64 / NM) as i64, (y as f64 / NM) as i64).rot(self.comp.rot).add(self.comp.pos);
        [(p.x as f64 * NM) as f32, (p.y as f64 * NM) as f32, if flip { -self.thickness - z } else { z }]
    }

    /// Axis-aligned box centred at (cx, cy), spanning z0..z1 above the board.
    fn cuboid(&mut self, cx: f32, cy: f32, w: f32, l: f32, z0: f32, z1: f32, color: Rgb) {
        let (hx, hy) = (w / 2.0, l / 2.0);
        let c = |x: f32, y: f32, z: f32| self.world(cx + x, cy + y, z);
        let v = [
            c(-hx, -hy, z0), c(hx, -hy, z0), c(hx, hy, z0), c(-hx, hy, z0),
            c(-hx, -hy, z1), c(hx, -hy, z1), c(hx, hy, z1), c(-hx, hy, z1),
        ];
        for q in [[4, 5, 6, 7], [0, 1, 5, 4], [1, 2, 6, 5], [2, 3, 7, 6], [3, 0, 4, 7], [0, 3, 2, 1]] {
            self.scene.tri(v[q[0]], v[q[1]], v[q[2]], color, self.id, true);
            self.scene.tri(v[q[0]], v[q[2]], v[q[3]], color, self.id, true);
        }
    }

    fn cylinder(&mut self, cx: f32, cy: f32, r: f32, z0: f32, z1: f32, color: Rgb) {
        const N: usize = 20;
        let ring: Vec<(f32, f32)> = (0..N).map(|i| {
            let a = i as f32 / N as f32 * std::f32::consts::TAU;
            (cx + r * a.cos(), cy + r * a.sin())
        }).collect();
        for i in 0..N {
            let (a, b) = (ring[i], ring[(i + 1) % N]);
            let (a0, b0, a1, b1) = (self.world(a.0, a.1, z0), self.world(b.0, b.1, z0), self.world(a.0, a.1, z1), self.world(b.0, b.1, z1));
            self.scene.tri(a0, b0, b1, color, self.id, true);
            self.scene.tri(a0, b1, a1, color, self.id, true);
            let top = self.world(cx, cy, z1);
            self.scene.tri(top, a1, b1, color, self.id, true);
        }
    }
}

const SILVER: Rgb = [192, 195, 199];
const GOLD: Rgb = [212, 172, 78];
const BLACK: Rgb = [34, 35, 38];

fn body(scene: &mut Scene, board: &Board, ci: usize, c: &Component, part: &Part, fp: &Footprint, models: &ModelStore) {
    let mm = |v: i64| (v as f64 * NM) as f32;
    let (sx, sy, sz) = (mm(part.body.size[0]), mm(part.body.size[1]), mm(part.body.size[2]));
    let (ox, oy) = (mm(part.body.offset[0]), mm(part.body.offset[1]));
    let mut l = Local { scene, comp: c, thickness: mm(board.stackup.thickness), id: Pick::Component(ci).encode() };
    let z = 0.04;
    // The real CAD model, when it is loaded, replaces the stand-in shapes.
    if let Some((pose, mesh)) = part.model.as_ref().and_then(|m| Some((m, models.get(&m.id)?))) {
        for (tri, color) in mesh.tris.iter().zip(&mesh.colors) {
            let p = tri.map(|v| {
                let q = pose.apply(v);
                l.world(q[0], q[1], q[2] + 0.02)
            });
            l.scene.tri(p[0], p[1], p[2], *color, l.id, true);
        }
        return;
    }
    match part.body.style {
        BodyStyle::Resistor | BodyStyle::Capacitor | BodyStyle::Led => {
            let cap = sx * 0.22;
            let mid = match part.body.style {
                BodyStyle::Resistor => [30, 31, 34],
                BodyStyle::Capacitor => [178, 150, 110],
                _ => [238, 226, 188],
            };
            l.cuboid(ox, oy, sx - cap * 2.0, sy * 0.96, z, sz * 0.96, mid);
            for side in [-1.0, 1.0] {
                l.cuboid(ox + side * (sx - cap) / 2.0, oy, cap, sy, z, sz, SILVER);
            }
            if part.body.style == BodyStyle::Led {
                l.cuboid(ox, oy, sx * 0.3, sy * 0.6, sz * 0.96, sz * 1.02, [226, 72, 60]);
            }
        }
        BodyStyle::Ic => {
            for pad in fp.pads.iter().filter(|p| p.kind == PadKind::Smd) {
                let (px, py) = (mm(pad.pos.x), mm(pad.pos.y));
                let inward = if px.abs() > 1e-3 { -px.signum() } else { 0.0 };
                let len = mm(pad.size[0]) * 0.9;
                l.cuboid(px + inward * len * 0.25, py, len, mm(pad.size[1]) * 0.7, z, 0.22, SILVER);
            }
            l.cuboid(ox, oy, sx, sy, 0.1, sz, BLACK);
            if let Some(p1) = fp.pads.iter().find(|p| p.name == "1") {
                let (dx, dy) = (mm(p1.pos.x).signum(), mm(p1.pos.y).signum());
                l.cylinder(ox + dx * (sx / 2.0 - 0.35), oy + dy * (sy / 2.0 - 0.35), 0.14, sz, sz + 0.01, [120, 122, 126]);
            }
        }
        BodyStyle::Module => {
            l.cuboid(ox, oy, sx, sy, z, 0.8, [24, 34, 30]);
            // Shield can over the electronics; the antenna end stays bare.
            let can_l = sy * 0.62;
            l.cuboid(ox, oy - sy / 2.0 + can_l / 2.0 + 0.5, sx - 2.4, can_l, 0.8, sz, [186, 189, 193]);
            // Meander antenna trace.
            let (a0, a1) = (oy - sy / 2.0 + can_l + 1.6, oy + sy / 2.0 - 0.7);
            let turns = 5;
            let pitch = (sx - 4.0) / turns as f32;
            for i in 0..turns {
                let x = ox - (sx - 4.0) / 2.0 + pitch * (i as f32 + 0.5);
                l.cuboid(x, (a0 + a1) / 2.0, 0.5, a1 - a0, 0.8, 0.84, GOLD);
                let y = if i % 2 == 0 { a1 - 0.25 } else { a0 + 0.25 };
                if i + 1 < turns {
                    l.cuboid(x + pitch / 2.0, y, pitch + 0.5, 0.5, 0.8, 0.84, GOLD);
                }
            }
        }
        BodyStyle::UsbC => {
            l.cuboid(ox, oy, sx, sy, z, sz, [198, 200, 204]);
            let front = oy - sy / 2.0;
            l.cuboid(ox, front - 0.02, sx - 1.0, 0.06, 0.45, sz - 0.45, [22, 22, 26]);
            l.cuboid(ox, front - 0.05, sx - 2.4, 0.06, sz / 2.0 - 0.35, sz / 2.0 + 0.35, [70, 72, 78]);
        }
        BodyStyle::Header => {
            for pad in fp.pads.iter().filter(|p| p.kind == PadKind::Tht) {
                let (px, py) = (mm(pad.pos.x), mm(pad.pos.y));
                l.cuboid(px, py, 2.5, 2.5, z, 2.54, [30, 31, 34]);
                l.cuboid(px, py, 0.64, 0.64, -l.thickness - 3.0, sz, GOLD);
            }
        }
        BodyStyle::Box => {
            for pad in fp.pads.iter().filter(|p| p.kind == PadKind::Tht) {
                l.cuboid(mm(pad.pos.x), mm(pad.pos.y), 0.5, 0.5, -l.thickness - 1.5, 0.3, SILVER);
            }
            l.cuboid(ox, oy, sx, sy, z, sz, [44, 46, 50]);
            l.cuboid(ox, oy, sx * 0.9, sy * 0.9, sz, sz + 0.02, [58, 60, 66]);
        }
        BodyStyle::Switch => {
            l.cuboid(ox, oy, sx, sy, z, sz * 0.7, [176, 178, 182]);
            l.cuboid(ox, oy, sx * 0.86, sy * 0.86, sz * 0.7, sz * 0.74, [54, 56, 60]);
            l.cylinder(ox, oy, sx * 0.3, sz * 0.74, sz + 0.25, [28, 28, 30]);
        }
    }
}

/// One screw. `seat` is the surface its head bears on and `sign` the way the head faces (+1 up).
#[allow(clippy::too_many_arguments)]
fn screw(s: &mut Scene, x: f32, y: f32, thread: f32, head_r: f32, head_h: f32, len: f32, seat: f32, sign: f32, head: ScrewHead, id: u32) {
    let z = |d: f32| seat + sign * d;
    let steel = if head == ScrewHead::Socket { [52, 54, 58] } else { [196, 198, 203] };
    let dark = [40, 41, 45];
    s.frustum(x, y, thread, z(0.0), thread, z(-len), [170, 172, 178], id);
    match head {
        ScrewHead::Pan => {
            s.frustum(x, y, head_r, z(0.04), head_r, z(head_h * 0.55), steel, id);
            s.frustum(x, y, head_r, z(head_h * 0.55), head_r * 0.72, z(head_h), steel, id);
            cross(s, x, y, head_r * 0.62, z(head_h + 0.015), dark, id);
        }
        ScrewHead::Socket => {
            s.frustum(x, y, head_r, z(0.04), head_r, z(head_h), steel, id);
            s.frustum(x, y, head_r * 0.5, z(head_h), head_r * 0.5, z(head_h + 0.02), [16, 16, 18], id);
        }
        ScrewHead::Countersunk => {
            // Flush with the surface: the cone is inside the material, only its face shows.
            s.frustum(x, y, head_r, z(0.05), thread, z(-head_h), steel, id);
            s.frustum(x, y, head_r, z(0.04), head_r, z(0.06), steel, id);
            cross(s, x, y, head_r * 0.62, z(0.075), dark, id);
        }
        ScrewHead::None => {}
    }
}

/// Just the loose wires, solved inside `cavity`.
pub fn build_wires(board: &Board, cavity: Option<[f64; 6]>) -> Scene {
    build_wires_except(board, cavity, None)
}

/// The loose wires, leaving one out because it is being drawn live.
pub fn build_wires_except(board: &Board, cavity: Option<[f64; 6]>, skip: Option<usize>) -> Scene {
    let mut s = Scene { cavity, ..Default::default() };
    let (paths, _) = mantis_core::wires::solve_in(board, cavity);
    for path in &paths {
        let Some(wi) = board.wires.iter().position(|w| w.name == path.name) else { continue };
        if Some(wi) != skip {
            tube(&mut s, &path.pts, path.radius as f32, path.color, Pick::Wire(wi).encode());
        }
    }
    s
}

/// Add one wire's tube to a scene, from its points as they are right now.
pub fn wire_tube(scene: &mut Scene, pts: &[[f64; 3]], radius: f64, color: [u8; 3], wire: usize) {
    tube(scene, pts, radius as f32, color, Pick::Wire(wire).encode());
}

/// A round tube through `pts`.
fn tube(s: &mut Scene, pts: &[[f64; 3]], r: f32, color: Rgb, id: u32) {
    const SIDES: usize = 10;
    // Draw a smooth curve through the solved points rather than the straight runs between them.
    let pts: Vec<[f64; 3]> = {
        let n = pts.len();
        let at = |i: isize| pts[i.clamp(0, n as isize - 1) as usize];
        let mut out = Vec::with_capacity(n * 4);
        for i in 0..n.saturating_sub(1) as isize {
            let (p0, p1, p2, p3) = (at(i - 1), at(i), at(i + 1), at(i + 2));
            for step in 0..4 {
                let t = step as f64 / 4.0;
                out.push(std::array::from_fn(|k| {
                    0.5 * (2.0 * p1[k] + (p2[k] - p0[k]) * t + (2.0 * p0[k] - 5.0 * p1[k] + 4.0 * p2[k] - p3[k]) * t * t + (3.0 * p1[k] - p0[k] - 3.0 * p2[k] + p3[k]) * t * t * t)
                }));
            }
        }
        out.extend(pts.last().copied());
        out
    };
    let pts = &pts[..];
    let v = |p: [f64; 3]| [p[0] as f32, p[1] as f32, p[2] as f32];
    let mut rings: Vec<[V3; SIDES]> = Vec::with_capacity(pts.len());
    for i in 0..pts.len() {
        let (a, b) = (v(pts[i.saturating_sub(1)]), v(pts[(i + 1).min(pts.len() - 1)]));
        let mut d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1e-6);
        d = [d[0] / len, d[1] / len, d[2] / len];
        // Two directions square to the tube.
        let up = if d[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
        let mut n = [d[1] * up[2] - d[2] * up[1], d[2] * up[0] - d[0] * up[2], d[0] * up[1] - d[1] * up[0]];
        let nl = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-6);
        n = [n[0] / nl, n[1] / nl, n[2] / nl];
        let m = [d[1] * n[2] - d[2] * n[1], d[2] * n[0] - d[0] * n[2], d[0] * n[1] - d[1] * n[0]];
        let c = v(pts[i]);
        rings.push(std::array::from_fn(|k| {
            let a = k as f32 / SIDES as f32 * std::f32::consts::TAU;
            let (ca, sa) = (a.cos() * r, a.sin() * r);
            [c[0] + n[0] * ca + m[0] * sa, c[1] + n[1] * ca + m[1] * sa, c[2] + n[2] * ca + m[2] * sa]
        }));
    }
    for w in rings.windows(2) {
        for k in 0..SIDES {
            let j = (k + 1) % SIDES;
            s.tri(w[0][k], w[0][j], w[1][j], color, id, true);
            s.tri(w[0][k], w[1][j], w[1][k], color, id, true);
        }
    }
}

/// A cross-head drive: two thin slots.
fn cross(s: &mut Scene, x: f32, y: f32, half: f32, z: f32, color: Rgb, id: u32) {
    let w = half * 0.2;
    for (hx, hy) in [(half, w), (w, half)] {
        s.tri([x - hx, y - hy, z], [x + hx, y - hy, z], [x + hx, y + hy, z], color, id, false);
        s.tri([x - hx, y - hy, z], [x + hx, y + hy, z], [x - hx, y + hy, z], color, id, false);
    }
}

pub fn build_scene(board: &Board, opts: &SceneOptions, models: &ModelStore) -> Scene {
    build(board, opts, models, None)
}

/// Just one object: a component with its pads, an off-board item, or a
/// mounting hole. Drawn on its own while it is dragged, so each frame of the
/// drag redoes this and not the whole scene.
pub fn build_object(board: &Board, opts: &SceneOptions, models: &ModelStore, object: Pick) -> Scene {
    build(board, opts, models, Some(object))
}

fn build(board: &Board, opts: &SceneOptions, models: &ModelStore, only: Option<Pick>) -> Scene {
    // `base` is everything that is not a movable object: board, copper, case.
    let base = only.is_none();
    let shown = |p: Pick| match only {
        Some(o) => o == p,
        None => opts.hide != p,
    };
    let mode = opts.mode;
    let pal = palette(board, mode);
    let real = mode == ViewMode::Realistic;
    let mut s = Scene::default();
    let t = (board.stackup.thickness as f64 * NM) as f32;
    let board_id = Pick::Board.encode();

    // Substrate.
    let outline = board.outline.shape().outline(12);
    if base {
        s.poly(&outline, 0.0, pal.mask, board_id, real);
    }
    if real && base {
        s.poly(&outline, -t, pal.mask, board_id, true);
        s.walls(&outline, -t, 0.0, pal.edge, board_id);
    }

    // Copper. In the layout view the bottom layer shows through from above.
    let z_of = |layer: Layer, lift: f32| match (layer, real) {
        (Layer::Top, _) => lift,
        (Layer::Bottom, true) => -t - lift,
        (Layer::Bottom, false) => lift * 0.4,
    };
    for c in board.copper() {
        let (color, lift, id) = match c.owner {
            Owner::Track(i) => (if c.layer == Layer::Top { pal.top_copper } else { pal.bottom_copper }, 0.012, Pick::Track(i).encode()),
            Owner::Via(i) => (if real { pal.mask_over_copper } else { [168, 170, 174] }, 0.02, Pick::Via(i).encode()),
            Owner::Pad { comp, pad } => (pal.pad, 0.024, Pick::Pad { comp, pad }.encode()),
            Owner::Mount(_) => continue,
        };
        let visible = match c.owner {
            Owner::Pad { comp, .. } => shown(Pick::Component(comp)),
            _ => base,
        };
        if !visible {
            continue;
        }
        s.shape(&c.shape, z_of(c.layer, lift), color, id);
    }
    for h in board.holes() {
        for layer in [Layer::Top, Layer::Bottom] {
            if layer == Layer::Bottom && !real {
                continue;
            }
            let id = match h.owner {
                Owner::Mount(i) => Pick::Mount(i).encode(),
                _ => board_id,
            };
            let visible = match h.owner {
                Owner::Mount(i) => shown(Pick::Mount(i)),
                Owner::Pad { comp, .. } => shown(Pick::Component(comp)),
                _ => base,
            };
            if !visible {
                continue;
            }
            s.shape(&h.shape, z_of(layer, 0.036), pal.hole, id);
        }
    }

    // Silkscreen.
    for layer in [Layer::Top, Layer::Bottom] {
        if (layer == Layer::Bottom && !real) || !base {
            continue;
        }
        for l in board.silk(layer) {
            s.shape(&Shape::capsule(l.a, l.b, l.w.max(150_000) / 2), z_of(layer, 0.03), pal.silk, board_id);
        }
    }

    for (ci, c) in board.components.iter().enumerate() {
        let (Some(part), Some(fp)) = (board.part_of(c), board.footprint_of(c)) else { continue };
        if !shown(Pick::Component(ci)) {
            continue;
        }
        if real {
            if !c.dnp {
                body(&mut s, board, ci, c, part, fp, models);
            }
        } else {
            // Body outline, so parts can still be seen and picked in the copper view.
            let r = c.xf().rect(&fp.body).corners();
            for i in 0..4 {
                s.shape(&Shape::capsule(r[i], r[(i + 1) % 4], 40_000), 0.034, [112, 118, 128], Pick::Component(ci).encode());
            }
        }
    }
    // Screws in mounting holes. An enclosure brings its own, drawn with it below.
    let assembly = if base { mantis_core::mech::build(board) } else { None };
    let has_case = board.enclosure.is_some() || board.cad.is_some();
    for (mi, m) in board.mount_holes.iter().enumerate() {
        let Some(spec) = m.spec() else { continue };
        if !shown(Pick::Mount(mi)) {
            continue;
        }
        let id = Pick::Mount(mi).encode();
        let f = |v: i64| (v as f64 * NM) as f32;
        let (x, y) = (f(m.pos.x), f(m.pos.y));
        if !real {
            // Show the head's footprint, which is what parts and copper must clear.
            if m.head != ScrewHead::None {
                let ring = Shape::circle(m.pos, spec.head_dia / 2).outline(8);
                for i in 0..ring.len() {
                    let p = |v: [f64; 2]| Pt::new(v[0] as i64, v[1] as i64);
                    s.shape(&Shape::capsule(p(ring[i]), p(ring[(i + 1) % ring.len()]), 50_000), 0.035, [150, 154, 162], id);
                }
            }
            continue;
        }
        if m.head == ScrewHead::None || has_case {
            continue;
        }
        let (seat, sign) = if m.side == Layer::Top { (0.0, 1.0) } else { (-t, -1.0) };
        screw(&mut s, x, y, f(spec.thread) / 2.0, f(spec.head_dia) / 2.0, f(spec.head_height), f(m.length), seat, sign, m.head, id);
    }
    // The enclosure: pieces, spacers and the screws that hold it together.
    if let (true, Some(asm)) = (real && opts.case != CaseView::Hidden, &assembly) {
        for (pi, piece) in asm.pieces.iter().enumerate() {
            let look = piece.fab.look();
            let (rgb, mut alpha) = (look.rgb, look.alpha);
            if opts.case == CaseView::Ghost {
                alpha = alpha.min(56);
            }
            let finish = Finish { shine: look.shine, metal: look.metal };
            let dz = piece.explode * opts.explode;
            let id = Pick::Piece(pi).encode();
            let start = s.tris.len();
            for tri in piece.mesh() {
                let p = tri.map(|v| [v[0], v[1], v[2] + dz]);
                s.tris.push(Tri { p, color: rgb, id, lit: true, alpha, finish });
            }
            for sticker in &piece.stickers {
                let Some(image) = crate::raster::sticker(&sticker.svg, sticker.size) else { continue };
                let tris = sticker.tris.iter().map(|t| t.map(|v| [v[0], v[1], v[2] + dz, v[3], v[4]])).collect();
                // A sticker on a see-through case is as faint as the case.
                s.decals.push(Decal { member: Member::Piece(pi), tris, image, alpha: if opts.case == CaseView::Ghost { 56 } else { 255 } });
            }
            s.members.push((Member::Piece(pi), start..s.tris.len()));
        }
        let ghost = opts.case == CaseView::Ghost;
        for (si, sp) in asm.spacers.iter().enumerate() {
            let dz = sp.explode * opts.explode;
            let before = s.tris.len();
            s.frustum(sp.pos[0] as f32, sp.pos[1] as f32, sp.radius as f32, sp.z0 as f32 + dz, sp.radius as f32, sp.z1 as f32 + dz, [206, 176, 96], board_id);
            if sp.stud > 0.0 {
                s.frustum(sp.pos[0] as f32, sp.pos[1] as f32, sp.bore as f32 / 2.0, sp.z1 as f32 + dz, sp.bore as f32 / 2.0, (sp.z1 + sp.stud) as f32 + dz, [206, 176, 96], board_id);
            }
            if ghost {
                s.tris[before..].iter_mut().for_each(|t| t.alpha = 120);
            }
            s.members.push((Member::Spacer(si), before..s.tris.len()));
        }
        for (fi, fa) in asm.fasteners.iter().enumerate() {
            let Some(spec) = mantis_core::board::screw_spec(&fa.thread, fa.head) else { continue };
            let start = s.tris.len();
            let f = |v: i64| (v as f64 * NM) as f32;
            let dz = fa.explode * opts.explode;
            screw(&mut s, fa.pos[0] as f32, fa.pos[1] as f32, f(spec.thread) / 2.0, f(spec.head_dia) / 2.0, f(spec.head_height), fa.length as f32, fa.seat as f32 + dz, if fa.down { 1.0 } else { -1.0 }, fa.head, board_id);
            s.members.push((Member::Fastener(fi), start..s.tris.len()));
        }
    }
    // Loose wires, each a tube along its settled path.
    s.cavity = assembly.as_ref().and_then(|a| a.cavity);
    if real && opts.wires && base {
        let wires = build_wires(board, s.cavity);
        s.tris.extend(wires.tris);
    }
    // Off-board items: display modules, batteries and the like.
    for (mi, m) in board.mechanicals.iter().enumerate() {
        if !shown(Pick::Mechanical(mi)) {
            continue;
        }
        // Open this item's range; it is closed where the next one opens, or at the end.
        let here = s.tris.len();
        if let Some(last) = s.members.last_mut().filter(|m| matches!(m.0, Member::Item(_))) {
            last.1.end = here;
        }
        s.members.push((Member::Item(mi), here..here));
        let id = Pick::Mechanical(mi).encode();
        let r = m.rect();
        let (x0, y0, x1, y1) = ((r.min.x as f64 * NM) as f32, (r.min.y as f64 * NM) as f32, (r.max.x as f64 * NM) as f32, (r.max.y as f64 * NM) as f32);
        if !real {
            for (a, b) in [((x0, y0), (x1, y0)), ((x1, y0), (x1, y1)), ((x1, y1), (x0, y1)), ((x0, y1), (x0, y0))] {
                let p = |v: (f32, f32)| Pt::new((v.0 as f64 / NM) as i64, (v.1 as f64 / NM) as i64);
                s.shape(&Shape::capsule(p(a), p(b), 60_000), 0.035, [214, 160, 60], id);
            }
            continue;
        }
        let (gap, thick) = ((m.gap as f64 * NM) as f32, (m.size[2] as f64 * NM) as f32);
        // Near and far faces, measured away from the board on the item's side.
        let z_of = |d: f32| if m.side == Layer::Top { d } else { -t - d };
        let mut slab = |x0: f32, y0: f32, x1: f32, y1: f32, d0: f32, d1: f32, color: [u8; 3]| {
            let (a, b) = (z_of(d0), z_of(d1));
            let v = [[x0, y0, a], [x1, y0, a], [x1, y1, a], [x0, y1, a], [x0, y0, b], [x1, y0, b], [x1, y1, b], [x0, y1, b]];
            for q in [[4, 5, 6, 7], [0, 1, 5, 4], [1, 2, 6, 5], [2, 3, 7, 6], [3, 0, 4, 7], [0, 3, 2, 1]] {
                s.tri(v[q[0]], v[q[1]], v[q[2]], color, id, true);
                s.tri(v[q[0]], v[q[2]], v[q[3]], color, id, true);
            }
        };
        match m.kind {
            MechKind::Display => {
                slab(x0, y0, x1, y1, gap, gap + thick * 0.45, [26, 60, 110]);
                slab(x0 + 0.6, y0 + 0.6, x1 - 0.6, y1 - 0.6, gap + thick * 0.45, gap + thick, [22, 22, 26]);
                let (bx, by) = (((x1 - x0) * 0.06).max(1.2), ((y1 - y0) * 0.06).max(1.2));
                slab(x0 + bx, y0 + by, x1 - bx, y1 - by, gap + thick, gap + thick + 0.03, [48, 62, 92]);
            }
            MechKind::Battery => {
                slab(x0, y0, x1, y1, gap, gap + thick, [176, 182, 190]);
                slab(x0, y1 - (y1 - y0) * 0.14, x1, y1, gap + thick, gap + thick + 0.03, [214, 168, 48]);
            }
            MechKind::Generic => slab(x0, y0, x1, y1, gap, gap + thick, [120, 124, 132]),
        }
    }
    let end = s.tris.len();
    if let Some(last) = s.members.last_mut().filter(|m| matches!(m.0, Member::Item(_))) {
        last.1.end = end;
    }
    s
}

/// A copy of a scene with every point moved by `place`, which is told what the point belongs
/// to. This is how a simulation is replayed: the scene is built once and re-posed each frame.
pub fn posed(base: &Scene, place: &dyn Fn(Member, V3) -> V3) -> Scene {
    let mut out = Scene { tris: base.tris.clone(), cavity: base.cavity, members: base.members.clone(), decals: base.decals.clone() };
    for d in &mut out.decals {
        let m = d.member;
        for t in &mut d.tris {
            for v in t.iter_mut() {
                let [x, y, z] = place(m, [v[0], v[1], v[2]]);
                (v[0], v[1], v[2]) = (x, y, z);
            }
        }
    }
    let mut owner = vec![Member::Board; base.tris.len()];
    for (m, range) in &base.members {
        owner[range.clone()].fill(*m);
    }
    for (t, m) in out.tris.iter_mut().zip(owner) {
        t.p = t.p.map(|v| place(m, v));
    }
    out
}

/// A flat square surface, such as a table for things to land on.
pub fn slab_under(scene: &mut Scene, centre: V3, half: f32, color: [u8; 3]) {
    let [x, y, z] = centre;
    let v = [[x - half, y - half, z], [x + half, y - half, z], [x + half, y + half, z], [x - half, y + half, z]];
    let id = Pick::None.encode();
    scene.tris.push(Tri { p: [v[0], v[1], v[2]], color, id, lit: false, alpha: 255, finish: Finish::default() });
    scene.tris.push(Tri { p: [v[0], v[2], v[3]], color, id, lit: false, alpha: 255, finish: Finish::default() });
}
