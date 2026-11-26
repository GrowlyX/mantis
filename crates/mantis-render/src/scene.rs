//! Turns a board into triangles.

use crate::{Pick, V3};
use mantis_core::board::{Board, Component, Layer, Owner};
use mantis_core::footprint::{Footprint, PadKind};
use mantis_core::geom::{Pt, Shape};
use mantis_core::parts::{BodyStyle, Part};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ViewMode {
    /// The finished board: solder mask, plated pads, silkscreen and parts.
    Realistic,
    /// Flat copper view: top layer red, bottom layer blue, no part bodies.
    Layout,
}

pub struct Tri {
    pub p: [V3; 3],
    pub color: [u8; 3],
    pub id: u32,
    pub lit: bool,
}

#[derive(Default)]
pub struct Scene {
    pub tris: Vec<Tri>,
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
        self.tris.push(Tri { p: [a, b, c], color, id, lit });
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

fn body(scene: &mut Scene, board: &Board, ci: usize, c: &Component, part: &Part, fp: &Footprint) {
    let mm = |v: i64| (v as f64 * NM) as f32;
    let (sx, sy, sz) = (mm(part.body.size[0]), mm(part.body.size[1]), mm(part.body.size[2]));
    let (ox, oy) = (mm(part.body.offset[0]), mm(part.body.offset[1]));
    let mut l = Local { scene, comp: c, thickness: mm(board.stackup.thickness), id: Pick::Component(ci).encode() };
    let z = 0.04;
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

pub fn build_scene(board: &Board, mode: ViewMode) -> Scene {
    let pal = palette(board, mode);
    let real = mode == ViewMode::Realistic;
    let mut s = Scene::default();
    let t = (board.stackup.thickness as f64 * NM) as f32;
    let board_id = Pick::Board.encode();

    // Substrate.
    let outline = board.outline.shape().outline(12);
    s.poly(&outline, 0.0, pal.mask, board_id, real);
    if real {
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
        };
        s.shape(&c.shape, z_of(c.layer, lift), color, id);
    }
    for h in board.holes() {
        for layer in [Layer::Top, Layer::Bottom] {
            if layer == Layer::Bottom && !real {
                continue;
            }
            s.shape(&h.shape, z_of(layer, 0.036), pal.hole, board_id);
        }
    }

    // Silkscreen.
    for layer in [Layer::Top, Layer::Bottom] {
        if layer == Layer::Bottom && !real {
            continue;
        }
        for l in board.silk(layer) {
            s.shape(&Shape::capsule(l.a, l.b, l.w.max(150_000) / 2), z_of(layer, 0.03), pal.silk, board_id);
        }
    }

    for (ci, c) in board.components.iter().enumerate() {
        let (Some(part), Some(fp)) = (board.part_of(c), board.footprint_of(c)) else { continue };
        if real {
            if !c.dnp {
                body(&mut s, board, ci, c, part, fp);
            }
        } else {
            // Body outline, so parts can still be seen and picked in the copper view.
            let r = c.xf().rect(&fp.body).corners();
            for i in 0..4 {
                s.shape(&Shape::capsule(r[i], r[(i + 1) % 4], 40_000), 0.034, [112, 118, 128], Pick::Component(ci).encode());
            }
        }
    }
    s
}
