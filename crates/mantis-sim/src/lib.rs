//! A gravity test of the assembled product.
//!
//! Everything in the product becomes a rigid body: the board with what is
//! soldered to it, each enclosure piece, each screw and spacer, each off-board
//! item. Bodies are joined only where something really joins them: a screw to
//! the piece its thread bites into, an item to what it is plugged into or
//! stuck to. Everything else is held, or not, by its shape alone: a lid stays
//! on because screw heads are wider than its holes, a cap stays in because its
//! flange is wider than the hole above it.
//!
//! The board is held still, as if in a hand, and the product is turned each of
//! six ways up over a table. Whatever is free to move, moves.

use geo::{Area, BooleanOps, Simplify, TriangulateEarcut};
use mantis_core::board::{Board, Layer, ScrewHead, screw_spec};
use mantis_core::check::{self, Severity};
use mantis_core::geom::to_mm;
use mantis_core::mech::{self, Assembly, Member, Region, Source};
use rapier3d::prelude::*;
use std::time::Instant;

/// The six ways up: a short name, how to say it in a sentence, and which way gravity points in board coordinates.
pub const WAYS: [(&str, &str, [f32; 3]); 6] = [
    ("Upright", "the right way up", [0.0, 0.0, -1.0]),
    ("Upside down", "turned upside down", [0.0, 0.0, 1.0]),
    ("Front down", "stood on its front edge", [0.0, -1.0, 0.0]),
    ("Back down", "stood on its back edge", [0.0, 1.0, 0.0]),
    ("Left down", "stood on its left side", [-1.0, 0.0, 0.0]),
    ("Right down", "stood on its right side", [1.0, 0.0, 0.0]),
];

/// Where a body has got to: `p' = q * p + t`, with the quaternion as `[x, y, z, w]`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Placement {
    pub t: [f32; 3],
    pub q: [f32; 4],
}

impl Placement {
    pub const REST: Placement = Placement { t: [0.0; 3], q: [0.0, 0.0, 0.0, 1.0] };

    pub fn apply(&self, p: [f32; 3]) -> [f32; 3] {
        let r = rotate(self.q, p);
        [r[0] + self.t[0], r[1] + self.t[1], r[2] + self.t[2]]
    }
}

/// Rotate a vector by a unit quaternion `[x, y, z, w]`.
pub fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let (u, w) = ([q[0], q[1], q[2]], q[3]);
    let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let t = cross(u, v).map(|c| 2.0 * c);
    let c = cross(u, t);
    [v[0] + w * t[0] + c[0], v[1] + w * t[1] + c[1], v[2] + w * t[2] + c[2]]
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    /// Stays where it was put.
    Held,
    /// Captive, with a little play.
    Rattles,
    /// Stays in the product but moves out of place.
    Shifts,
    /// Leaves the product.
    FallsOut,
}

/// What a body is, which decides how it could be held.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Board,
    Case,
    Cap,
    CustomPart,
    Item,
    Screw,
    Spacer,
}

/// A group of things that move as one.
#[derive(Clone, Debug)]
pub struct Body {
    pub name: String,
    pub kind: Kind,
    pub members: Vec<Member>,
    /// What else moves with it, in words: "4 screws".
    pub with: String,
    /// True for the body that is held still: the board and all that is fixed to it.
    pub anchor: bool,
    /// Furthest any corner of it got from where it started, in millimetres, for each way up.
    pub moved: [f32; 6],
    pub verdict: Verdict,
    /// The way up in which it moved most.
    pub worst: usize,
    /// One sentence on what happens and what would hold it. Empty when it is held.
    pub finding: String,
}

/// One way up, recorded for playback.
#[derive(Clone, Debug)]
pub struct Run {
    pub gravity: [f32; 3],
    /// The table is the plane where `p . gravity == table`.
    pub table: f32,
    /// Seconds between frames.
    pub dt: f32,
    /// `frames[frame][body]`.
    pub frames: Vec<Vec<Placement>>,
    /// Bodies the physics engine gave up on in this run. Their result is not to be trusted.
    pub frozen: Vec<usize>,
}

#[derive(Clone, Debug)]
pub struct Report {
    pub bodies: Vec<Body>,
    pub runs: Vec<Run>,
    /// Things that were said to be fixed but cannot be, and other notes on how the test was set up.
    pub notes: Vec<String>,
    /// How long the test took to compute.
    pub seconds: f32,
}

/// One instant of a replay.
#[derive(Copy, Clone, Debug)]
pub struct Moment {
    /// How far the product has been turned from upright toward this way up, as a quaternion.
    pub turn: [f32; 4],
    pub frame: usize,
    /// True once nothing more will change.
    pub done: bool,
}

/// Seconds the product takes to turn over before anything is let go.
pub const TURN_SECONDS: f32 = 0.8;
/// Replay speed: real gravity is too quick to follow on something this small.
pub const SLOW_MOTION: f32 = 0.3;

/// The rotation that brings gravity for a way up to point down the screen, as an axis and an angle.
fn turn_of(gravity: [f32; 3]) -> ([f32; 3], f32) {
    use std::f32::consts::{FRAC_PI_2, PI};
    match gravity {
        [_, _, z] if z > 0.5 => ([1.0, 0.0, 0.0], PI),
        [_, y, _] if y < -0.5 => ([1.0, 0.0, 0.0], FRAC_PI_2),
        [_, y, _] if y > 0.5 => ([1.0, 0.0, 0.0], -FRAC_PI_2),
        [x, _, _] if x < -0.5 => ([0.0, 1.0, 0.0], -FRAC_PI_2),
        [x, _, _] if x > 0.5 => ([0.0, 1.0, 0.0], FRAC_PI_2),
        _ => ([1.0, 0.0, 0.0], 0.0),
    }
}

impl Run {
    /// Where the replay of this run has got to after `seconds`.
    pub fn at(&self, seconds: f32) -> Moment {
        let (axis, angle) = turn_of(self.gravity);
        let turning = if angle == 0.0 { 0.0 } else { TURN_SECONDS };
        let k = if turning == 0.0 { 1.0 } else { (seconds / turning).clamp(0.0, 1.0) };
        let half = angle * (k * k * (3.0 - 2.0 * k)) / 2.0;
        let turn = [axis[0] * half.sin(), axis[1] * half.sin(), axis[2] * half.sin(), half.cos()];
        let last = self.frames.len() - 1;
        let frame = (((seconds - turning).max(0.0) * SLOW_MOTION / self.dt) as usize).min(last);
        Moment { turn, frame, done: seconds >= turning && frame == last }
    }

    /// Where a point of the product is on screen at a moment: moved with its body, then turned
    /// with the whole product about `centre`.
    pub fn show(&self, moment: &Moment, body: usize, centre: [f32; 3], p: [f32; 3]) -> [f32; 3] {
        let q = self.frames[moment.frame][body].apply(p);
        let r = rotate(moment.turn, [q[0] - centre[0], q[1] - centre[1], q[2] - centre[2]]);
        [r[0] + centre[0], r[1] + centre[1], r[2] + centre[2]]
    }

    /// Height of the table on screen, once the product has been turned about `centre`.
    pub fn table_height(&self, centre: [f32; 3]) -> f32 {
        let along = centre[0] * self.gravity[0] + centre[1] * self.gravity[1] + centre[2] * self.gravity[2];
        centre[2] - (self.table - along)
    }
}

impl Report {
    /// Bodies that do not stay put, worst first.
    pub fn loose(&self) -> Vec<&Body> {
        let mut v: Vec<&Body> = self.bodies.iter().filter(|b| b.verdict >= Verdict::Shifts).collect();
        v.sort_by(|a, b| b.verdict.cmp(&a.verdict).then(b.moved[b.worst].total_cmp(&a.moved[a.worst])));
        v
    }

    pub fn body_of(&self, m: Member) -> Option<usize> {
        self.bodies.iter().position(|b| b.members.contains(&m))
    }

    /// True when something moves about inside the product without leaving it, which a closed case hides.
    pub fn moves_inside(&self) -> bool {
        self.bodies.iter().any(|b| b.verdict == Verdict::Shifts)
    }

    /// The way up that shows the most, to play first.
    pub fn worst_run(&self) -> usize {
        (0..6).max_by(|a, b| self.score(*a).total_cmp(&self.score(*b))).unwrap_or(0)
    }

    fn score(&self, run: usize) -> f32 {
        self.bodies.iter().map(|b| b.moved[run].min(40.0)).sum()
    }
}

/// Every check on a board: the rule tiers from the core, then the gravity test as the
/// fastening tier when there is anything to come loose. The gravity report comes back too,
/// for playing the test.
pub fn check(board: &Board) -> (check::Report, Option<Report>) {
    let mut out = check::run(board);
    if board.enclosure.is_none() && board.cad.is_none() && board.mechanicals.is_empty() {
        return (out, None);
    }
    let r = gravity_test(board);
    for b in r.bodies.iter().filter(|b| !b.finding.is_empty()) {
        out.add(board, 8, "gravity", if b.verdict >= Verdict::Shifts { Severity::Warning } else { Severity::Info }, &b.name, b.finding.clone());
    }
    for n in &r.notes {
        out.add(board, 8, "gravity", Severity::Warning, "assembly", n.clone());
    }
    if r.loose().is_empty() {
        let n = r.bodies.len() - 1;
        out.add(board, 8, "gravity", Severity::Info, "assembly", format!("Nothing comes out of place whichever way up the product is held: {n} separate {} tested against the board", if n == 1 { "body" } else { "bodies" }));
    }
    (out, Some(r))
}

// Geometry ----------------------------------------------------------------------

type Hull = Vec<[f32; 3]>;

/// One member of the assembly as a set of convex solids, in millimetres.
struct Part {
    member: Member,
    kind: Kind,
    name: String,
    hulls: Vec<Hull>,
}

impl Part {
    fn bounds(&self) -> [f32; 6] {
        let mut b = [f32::MAX, f32::MAX, f32::MAX, f32::MIN, f32::MIN, f32::MIN];
        for p in self.hulls.iter().flatten() {
            for k in 0..3 {
                b[k] = b[k].min(p[k]);
                b[k + 3] = b[k + 3].max(p[k]);
            }
        }
        b
    }
}

fn box_hull(x0: f64, y0: f64, z0: f64, x1: f64, y1: f64, z1: f64) -> Hull {
    let mut h = Vec::with_capacity(8);
    for z in [z0, z1] {
        for (x, y) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
            h.push([x as f32, y as f32, z as f32]);
        }
    }
    h
}

/// A round solid between two heights; the radii may differ, for a countersunk head.
fn disc_hull(c: [f64; 2], r0: f64, z0: f64, r1: f64, z1: f64) -> Hull {
    const N: usize = 16;
    let mut h = Vec::with_capacity(N * 2);
    for (r, z) in [(r0, z0), (r1, z1)] {
        for i in 0..N {
            let a = i as f64 / N as f64 * std::f64::consts::TAU;
            h.push([(c[0] + r * a.cos()) as f32, (c[1] + r * a.sin()) as f32, z as f32]);
        }
    }
    h
}

/// A tube as a ring of convex wedges.
fn tube_hulls(c: [f64; 2], inner: f64, outer: f64, z0: f64, z1: f64, out: &mut Vec<Hull>) {
    const N: usize = 12;
    // The bore is drawn through the flats' corners so nothing passing through it is pinched.
    let inner = inner / (std::f64::consts::PI / N as f64).cos();
    for i in 0..N {
        let (a, b) = (i as f64 / N as f64 * std::f64::consts::TAU, (i + 1) as f64 / N as f64 * std::f64::consts::TAU);
        let mut h = Vec::with_capacity(8);
        for z in [z0, z1] {
            for (r, t) in [(inner, a), (inner, b), (outer, b), (outer, a)] {
                h.push([(c[0] + r * t.cos()) as f32, (c[1] + r * t.sin()) as f32, z as f32]);
            }
        }
        out.push(h);
    }
}

/// A flat region carried between two heights, cut into triangular prisms.
fn slab_hulls(region: &Region, z0: f64, z1: f64, out: &mut Vec<Hull>) {
    if z1 - z0 < 1e-4 {
        return;
    }
    // Circles are drawn with more sides than a collision test needs.
    let simple = region.simplify(0.015);
    for poly in simple.iter() {
        for t in poly.earcut_triangles() {
            let (a, b, c) = (t.v1(), t.v2(), t.v3());
            // Leave out slivers: they add nothing solid and make degenerate collision shapes.
            let twice_area = ((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)).abs();
            let longest = (b.x - a.x).hypot(b.y - a.y).max((c.x - b.x).hypot(c.y - b.y)).max((a.x - c.x).hypot(a.y - c.y));
            if longest < 1e-6 || twice_area / longest < 0.02 {
                continue;
            }
            let mut h = Vec::with_capacity(6);
            for z in [z0, z1] {
                for v in [a, b, c] {
                    h.push([v.x as f32, v.y as f32, z as f32]);
                }
            }
            out.push(h);
        }
    }
}

/// The surface of a solid as a skin of thin wedges, one under each triangle. Bodies meet at
/// their surfaces, so a skin collides as the solid would, whatever its shape, holes included.
fn skin_hulls(tris: &[[[f32; 3]; 3]], out: &mut Vec<Hull>) {
    const DEPTH: f32 = 0.6;
    for t in tris {
        let (a, b, c) = (t[0], t[1], t[2]);
        let (u, v) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
        let n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
        let twice_area = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        let edge = |p: [f32; 3], q: [f32; 3]| ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt();
        let longest = edge(a, b).max(edge(b, c)).max(edge(c, a));
        if longest < 1e-6 || twice_area / longest < 0.02 {
            continue;
        }
        let inward = n.map(|x| -x / twice_area * DEPTH);
        let mut h = Vec::with_capacity(6);
        for p in [a, b, c] {
            h.push(p);
            h.push([p[0] + inward[0], p[1] + inward[1], p[2] + inward[2]]);
        }
        out.push(h);
    }
}

/// Smallest gap between a box and any solid of a part, measured between bounding boxes.
fn gap_to(part: &Part, b: [f32; 6]) -> f32 {
    part.hulls
        .iter()
        .map(|h| {
            let mut hb = [f32::MAX, f32::MAX, f32::MAX, f32::MIN, f32::MIN, f32::MIN];
            for p in h {
                for k in 0..3 {
                    hb[k] = hb[k].min(p[k]);
                    hb[k + 3] = hb[k + 3].max(p[k]);
                }
            }
            (0..3).map(|k| (hb[k] - b[k + 3]).max(b[k] - hb[k + 3]).max(0.0).powi(2)).sum::<f32>().sqrt()
        })
        .fold(f32::MAX, f32::min)
}

/// True when a screw's thread would cut into the material around a hole here: the hole is
/// there, and it is narrower than the thread.
fn bites(region: &Region, at: [f64; 2], thread: f64) -> bool {
    let probe = mech::circle(at[0], at[1], thread / 2.0 * 0.95);
    let share = region.intersection(&probe).unsigned_area() / probe.unsigned_area();
    share > 0.02 && share < 0.6
}

fn overlap(a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.1.min(b.1) - a.0.max(b.0)).max(0.0)
}

struct Setup {
    parts: Vec<Part>,
    /// Which body each part belongs to.
    group: Vec<usize>,
    groups: usize,
    notes: Vec<String>,
}

fn find(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// Break the product into parts and work out which are joined.
fn setup(board: &Board, asm: Option<&Assembly>) -> Setup {
    let mm = to_mm;
    let t = mm(board.stackup.thickness);
    let spec = board.enclosure.as_ref();
    let mut parts: Vec<Part> = Vec::new();
    let mut joins: Vec<(usize, usize)> = Vec::new();
    let mut notes = Vec::new();

    // The board, with everything soldered to it.
    let mut outline = mech::rounded_rect(0.0, 0.0, mm(board.outline.w), mm(board.outline.h), mm(board.outline.r));
    for hole in &board.mount_holes {
        if let Some(s) = hole.spec() {
            outline = outline.difference(&mech::circle(mm(hole.pos.x), mm(hole.pos.y), mm(s.hole) / 2.0));
        }
    }
    let mut hulls = Vec::new();
    slab_hulls(&outline, -t, 0.0, &mut hulls);
    for c in &board.components {
        let (Some(part), Some(fp)) = (board.part_of(c), board.footprint_of(c)) else { continue };
        let r = c.xf().rect(&fp.body);
        let (x0, y0, x1, y1, h) = (mm(r.min.x), mm(r.min.y), mm(r.max.x), mm(r.max.y), mm(part.body.size[2]));
        if h <= 0.01 {
            continue;
        }
        if c.side != Layer::Top {
            hulls.push(box_hull(x0, y0, -t - h, x1, y1, -t));
            continue;
        }
        // A button under a cap with a socket is a body with a narrower actuator standing on it,
        // so the socket has something to slip over.
        match spec.and_then(|s| s.caps.iter().find(|k| k.refdes == c.refdes)).and_then(|k| Some((k, k.socket?))) {
            Some((cap, socket)) => {
                let seat = cap.seat.map(mm).unwrap_or(h);
                let low = seat - mm(socket[1]).clamp(0.0, (seat - 0.2).max(0.0));
                hulls.push(box_hull(x0, y0, 0.0, x1, y1, low));
                hulls.push(disc_hull([(x0 + x1) / 2.0, (y0 + y1) / 2.0], mm(socket[0]) / 2.0 - 0.05, low, mm(socket[0]) / 2.0 - 0.05, seat));
            }
            None => hulls.push(box_hull(x0, y0, 0.0, x1, y1, spec.and_then(|s| s.caps.iter().find(|k| k.refdes == c.refdes)).and_then(|k| k.seat).map(mm).unwrap_or(h))),
        }
    }
    parts.push(Part { member: Member::Board, kind: Kind::Board, name: "Board".into(), hulls });

    // Enclosure pieces.
    let piece_at = parts.len();
    if let Some(asm) = asm {
        for (i, piece) in asm.pieces.iter().enumerate() {
            let mut hulls = Vec::new();
            for s in &piece.slabs {
                slab_hulls(&s.region, s.z0, s.z1, &mut hulls);
            }
            if let Some(solid) = &piece.solid {
                skin_hulls(&solid.coarse, &mut hulls);
            }
            let kind = match piece.source {
                Source::Case => Kind::Case,
                Source::Cap(_) => Kind::Cap,
                Source::Part(_) | Source::Program => Kind::CustomPart,
            };
            parts.push(Part { member: Member::Piece(i), kind, name: piece.name.clone(), hulls });
        }
    }
    let piece_named = |parts: &[Part], name: &str| parts.iter().position(|p| matches!(p.member, Member::Piece(_)) && p.name.eq_ignore_ascii_case(name.trim()));

    // Off-board items.
    for (i, m) in board.mechanicals.iter().enumerate() {
        let r = m.rect();
        let (z0, z1) = m.span(board.stackup.thickness);
        let me = parts.len();
        parts.push(Part { member: Member::Item(i), kind: Kind::Item, name: m.name.clone(), hulls: vec![box_hull(mm(r.min.x), mm(r.min.y), z0, mm(r.max.x), mm(r.max.y), z1)] });
        if m.attached_to.as_ref().is_some_and(|r| board.comp(r).is_some()) {
            // Plugged into a connector on the board.
            joins.push((me, 0));
        }
        if let Some(hold) = &m.held {
            let target = if hold.to.eq_ignore_ascii_case("board") { Some(0) } else { piece_named(&parts, &hold.to) };
            match target {
                Some(target) => {
                    let gap = gap_to(&parts[target], parts[me].bounds());
                    if gap > 1.0 {
                        notes.push(format!("{} is meant to be held to the {} with {}, but the nearest part of it is {gap:.1} mm away, so it is tested as loose", m.name, hold.to.to_lowercase(), hold.with));
                    } else {
                        joins.push((me, target));
                    }
                }
                None => notes.push(format!("{} is meant to be held to `{}`, which is not the board or a piece of the enclosure, so it is tested as loose", m.name, hold.to)),
            }
        }
    }

    // Custom parts that are stuck or pressed onto something.
    if let (Some(asm), Some(spec)) = (asm, spec) {
        for (i, piece) in asm.pieces.iter().enumerate() {
            let Source::Part(name) = &piece.source else { continue };
            let Some(hold) = spec.parts.iter().find(|p| &p.name == name).and_then(|p| p.held.as_ref()) else { continue };
            let target = if hold.to.eq_ignore_ascii_case("board") { Some(0) } else { piece_named(&parts, &hold.to) };
            match target {
                Some(target) if gap_to(&parts[target], parts[piece_at + i].bounds()) <= 1.0 => joins.push((piece_at + i, target)),
                Some(_) => notes.push(format!("{name} is meant to be held to the {} with {}, but they do not touch, so it is tested as loose", hold.to.to_lowercase(), hold.with)),
                None => notes.push(format!("{name} is meant to be held to `{}`, which is not the board or a piece of the enclosure, so it is tested as loose", hold.to)),
            }
        }
    }

    // Spacers and screws, joined to whatever their threads hold in.
    if let Some(asm) = asm {
        let near = |p: [f64; 2]| board.mount_holes.iter().min_by(|a, b| ((mm(a.pos.x) - p[0]).hypot(mm(a.pos.y) - p[1])).total_cmp(&(mm(b.pos.x) - p[0]).hypot(mm(b.pos.y) - p[1]))).map(|h| h.name.clone()).unwrap_or_default();
        let same = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]) < 0.2;
        let spacer_at = parts.len();
        for (i, sp) in asm.spacers.iter().enumerate() {
            let mut hulls = Vec::new();
            tube_hulls(sp.pos, sp.bore / 2.0, sp.radius, sp.z0, sp.z1, &mut hulls);
            if sp.stud > 0.0 {
                hulls.push(disc_hull(sp.pos, sp.bore / 2.0, sp.z1, sp.bore / 2.0, sp.z1 + sp.stud));
            }
            let level = if sp.z0 < -0.01 { "under the board" } else { "over the board" };
            parts.push(Part { member: Member::Spacer(i), kind: Kind::Spacer, name: format!("Spacer at {} {level}", near(sp.pos)), hulls });
        }
        for (i, sp) in asm.spacers.iter().enumerate().filter(|s| s.1.stud > 0.0) {
            for (j, other) in asm.spacers.iter().enumerate() {
                if j != i && other.threaded && same(sp.pos, other.pos) && overlap((sp.z1, sp.z1 + sp.stud), (other.z0, other.z1)) >= sp.bore * 0.6 {
                    joins.push((spacer_at + i, spacer_at + j));
                }
            }
        }
        for (i, f) in asm.fasteners.iter().enumerate() {
            let Some(s) = screw_spec(&f.thread, f.head) else { continue };
            let (thread, head_r, head_h) = (mm(s.thread), mm(s.head_dia) / 2.0, mm(s.head_height));
            let sign = if f.down { 1.0 } else { -1.0 };
            let z = |d: f64| f.seat + sign * d;
            let shaft = (z(0.0).min(z(-f.length)), z(0.0).max(z(-f.length)));
            let mut hulls = vec![disc_hull(f.pos, thread / 2.0, shaft.0, thread / 2.0, shaft.1)];
            match f.head {
                ScrewHead::Countersunk => hulls.push(if f.down { disc_hull(f.pos, thread / 2.0, z(-head_h), head_r, z(0.0)) } else { disc_hull(f.pos, head_r, z(0.0), thread / 2.0, z(-head_h)) }),
                ScrewHead::None => {}
                _ => hulls.push(disc_hull(f.pos, head_r, z(0.0).min(z(head_h)), head_r, z(0.0).max(z(head_h)))),
            }
            let me = parts.len();
            parts.push(Part { member: Member::Fastener(i), kind: Kind::Screw, name: format!("Screw at {}", near(f.pos)), hulls });
            let grip = thread * 0.6;
            let mut threaded = false;
            for (pi, piece) in asm.pieces.iter().enumerate() {
                let held: f64 = piece.slabs.iter().filter(|sl| bites(&sl.region, f.pos, thread)).map(|sl| overlap(shaft, (sl.z0, sl.z1))).sum();
                if held >= grip {
                    joins.push((me, piece_at + pi));
                    threaded = true;
                }
            }
            for (si, sp) in asm.spacers.iter().enumerate() {
                if sp.threaded && same(sp.pos, f.pos) && overlap(shaft, (sp.z0, sp.z1)) >= grip {
                    joins.push((me, spacer_at + si));
                    threaded = true;
                }
            }
            // A screw that holds in something clamps whatever its head bears on: tightened, the
            // two are one. Without a thread to pull against, the head holds nothing.
            if threaded && f.head != ScrewHead::None {
                let ring = mech::circle(f.pos[0], f.pos[1], head_r).difference(&mech::circle(f.pos[0], f.pos[1], thread / 2.0 + 0.3));
                let under = if f.head == ScrewHead::Countersunk { (z(0.0).min(z(-head_h)), z(0.0).max(z(-head_h))) } else { (z(0.0) - 0.15, z(0.0) + 0.15) };
                for (pi, piece) in asm.pieces.iter().enumerate() {
                    let bears = piece.slabs.iter().any(|sl| {
                        let face = if f.head == ScrewHead::Countersunk { overlap(under, (sl.z0, sl.z1)) > 0.05 } else if f.down { (sl.z1 - z(0.0)).abs() <= 0.15 } else { (sl.z0 - z(0.0)).abs() <= 0.15 };
                        face && sl.region.intersection(&ring).unsigned_area() > ring.unsigned_area() * 0.25
                    });
                    if bears {
                        joins.push((me, piece_at + pi));
                    }
                }
            }
        }
    }

    // Joins the assembly already knows of: what a CAD program's screws hold, and what its parts are stuck to.
    if let Some(asm) = asm {
        let at = |m: Member| parts.iter().position(|p| p.member == m);
        for (a, b) in &asm.joins {
            if let (Some(a), Some(b)) = (at(*a), at(*b)) {
                joins.push((a, b));
            }
        }
    }

    let mut parent: Vec<usize> = (0..parts.len()).collect();
    for (a, b) in joins {
        let (ra, rb) = (find(&mut parent, a), find(&mut parent, b));
        // The lower index wins, so the board's group keeps the board as its root.
        if ra != rb {
            parent[ra.max(rb)] = ra.min(rb);
        }
    }
    let mut roots: Vec<usize> = Vec::new();
    let mut group = vec![0; parts.len()];
    for (i, slot) in group.iter_mut().enumerate() {
        let r = find(&mut parent, i);
        *slot = match roots.iter().position(|x| *x == r) {
            Some(g) => g,
            None => {
                roots.push(r);
                roots.len() - 1
            }
        };
    }
    Setup { parts, group, groups: roots.len(), notes }
}

// Simulation --------------------------------------------------------------------

const HZ: f32 = 240.0;
const FRAME_EVERY: usize = 4;
const LONGEST: f32 = 1.6;
/// How far below the product the table is.
const DROP: f32 = 35.0;

fn simulate(setup: &Setup, gravity: [f32; 3]) -> Run {
    let g = Vector::new(gravity[0], gravity[1], gravity[2]);
    let mut world = PhysicsWorld::new();
    world.gravity = g * 9810.0;
    let ip = &mut world.integration_parameters;
    ip.dt = 1.0 / HZ;
    // Tolerances for parts a few centimetres across, measured in millimetres.
    ip.length_unit = 10.0;
    ip.normalized_allowed_linear_error = 0.002;
    ip.num_solver_iterations = 8;

    let mut lowest = f32::MIN;
    let mut handles = Vec::with_capacity(setup.groups);
    for gi in 0..setup.groups {
        // Mass is worked out here, as that of a box the size of the body, rather than left to
        // the engine: its exact calculation fails on some thin plates and freezes the body.
        let (mut mass, mut com) = (0.0f32, Vector::ZERO);
        let (mut lo, mut hi) = (Vector::splat(f32::MAX), Vector::splat(f32::MIN));
        let mut colliders = Vec::new();
        for part in setup.parts.iter().zip(&setup.group).filter(|p| *p.1 == gi).map(|p| p.0) {
            // Grams per cubic millimetre: plastic for most things, steel for screws.
            let density = if part.kind == Kind::Screw || part.kind == Kind::Spacer { 0.0078 } else { 0.0013 };
            let mut shapes: Vec<(Pose, SharedShape)> = Vec::new();
            for hull in &part.hulls {
                let pts: Vec<Vector> = hull.iter().map(|p| Vector::new(p[0], p[1], p[2])).collect();
                let Some(shape) = SharedShape::convex_hull(&pts) else { continue };
                let m = shape.mass_properties(density);
                if !(m.inv_mass.is_finite() && m.inv_mass > 0.0 && m.local_com.is_finite()) {
                    continue;
                }
                mass += m.mass();
                com += m.local_com * m.mass();
                for p in &pts {
                    lo = lo.min(*p);
                    hi = hi.max(*p);
                    lowest = lowest.max(p.dot(g));
                }
                shapes.push((Pose::IDENTITY, shape));
            }
            if !shapes.is_empty() {
                colliders.push(ColliderBuilder::compound(shapes).density(0.0).friction(0.45).restitution(0.0));
            }
        }
        let body = if gi == 0 || mass <= 0.0 {
            RigidBodyBuilder::fixed()
        } else {
            let size = hi - lo;
            let inertia = Vector::new(size.y * size.y + size.z * size.z, size.x * size.x + size.z * size.z, size.x * size.x + size.y * size.y) * (mass / 12.0);
            RigidBodyBuilder::dynamic().additional_mass_properties(MassProperties::new(com / mass, mass, inertia)).ccd_enabled(true).linear_damping(0.05).angular_damping(0.2)
        };
        let handle = world.insert_body(body);
        for c in colliders {
            world.insert_collider(c, Some(handle));
        }
        handles.push(handle);
    }
    // The table: a thick slab whose near face is `DROP` below the product.
    let table = lowest + DROP;
    let half = Vector::new(4000.0, 4000.0, 4000.0) * (Vector::ONE - g.abs()) + g.abs() * 40.0;
    world.insert_collider(ColliderBuilder::cuboid(half.x, half.y, half.z).translation(g * (table + 40.0)).friction(0.6), None);

    let mut frames = vec![vec![Placement::REST; setup.groups]];
    let (steps, mut quiet) = ((LONGEST * HZ) as usize, 0);
    for step in 1..=steps {
        world.step();
        let mut moving = false;
        for h in &handles[1..] {
            let b = &world.bodies[*h];
            moving |= !b.is_sleeping() && (b.linvel().length() > 2.0 || b.angvel().length() > 0.05);
        }
        quiet = if moving { 0 } else { quiet + 1 };
        if step % FRAME_EVERY == 0 || quiet == 40 {
            frames.push(
                handles
                    .iter()
                    .map(|h| {
                        let p = world.bodies[*h].position();
                        Placement { t: [p.translation.x, p.translation.y, p.translation.z], q: [p.rotation.x, p.rotation.y, p.rotation.z, p.rotation.w] }
                    })
                    .collect(),
            );
        }
        if quiet >= 40 && step as f32 / HZ > 0.25 {
            break;
        }
    }
    Run { gravity, table, dt: FRAME_EVERY as f32 / HZ, frames, frozen: handles.iter().enumerate().filter(|h| h.0 > 0 && !world.bodies[*h.1].is_enabled()).map(|h| h.0).collect() }
}

/// Run the gravity test on a board and whatever enclosure it has.
pub fn gravity_test(board: &Board) -> Report {
    let started = Instant::now();
    let asm = mech::build(board);
    let setup = setup(board, asm.as_ref());
    let runs: Vec<Run> = std::thread::scope(|s| {
        let jobs: Vec<_> = WAYS.iter().map(|w| s.spawn(|| simulate(&setup, w.2))).collect();
        jobs.into_iter().map(|j| j.join().expect("simulation thread")).collect()
    });

    let mut bodies = Vec::with_capacity(setup.groups);
    for gi in 0..setup.groups {
        let mine: Vec<&Part> = setup.parts.iter().zip(&setup.group).filter(|p| *p.1 == gi).map(|p| p.0).collect();
        // The body is named for its most substantial member.
        let rank = |k: Kind| match k {
            Kind::Board => 0,
            Kind::Case => 1,
            Kind::CustomPart => 2,
            Kind::Cap => 3,
            Kind::Item => 4,
            Kind::Spacer => 5,
            Kind::Screw => 6,
        };
        let lead = mine.iter().min_by_key(|p| rank(p.kind)).unwrap();
        let count = |k: Kind, one: &str, many: &str| {
            let n = mine.iter().filter(|p| p.kind == k && !std::ptr::eq(**p, *lead)).count();
            (n > 0).then(|| format!("{n} {}", if n == 1 { one } else { many }))
        };
        let mut with: Vec<String> = mine.iter().filter(|p| !std::ptr::eq(**p, *lead) && !matches!(p.kind, Kind::Screw | Kind::Spacer)).map(|p| p.name.clone()).collect();
        with.extend(count(Kind::Spacer, "spacer", "spacers"));
        with.extend(count(Kind::Screw, "screw", "screws"));

        let mut b = [f32::MAX, f32::MAX, f32::MAX, f32::MIN, f32::MIN, f32::MIN];
        for p in &mine {
            let pb = p.bounds();
            for k in 0..3 {
                b[k] = b[k].min(pb[k]);
                b[k + 3] = b[k + 3].max(pb[k + 3]);
            }
        }
        let corners: Vec<[f32; 3]> = (0..8).map(|i| [b[if i & 1 == 0 { 0 } else { 3 }], b[if i & 2 == 0 { 1 } else { 4 }], b[if i & 4 == 0 { 2 } else { 5 }]]).collect();
        let mut moved = [0.0f32; 6];
        // A body has fallen out when it ends up on the table.
        let mut landed = [false; 6];
        for (ri, run) in runs.iter().enumerate() {
            for frame in &run.frames {
                for c in &corners {
                    let p = frame[gi].apply(*c);
                    moved[ri] = moved[ri].max(((p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2) + (p[2] - c[2]).powi(2)).sqrt());
                    landed[ri] |= gi > 0 && p[0] * run.gravity[0] + p[1] * run.gravity[1] + p[2] * run.gravity[2] >= run.table - 1.5;
                }
            }
        }
        let worst = (0..6).max_by(|x, y| moved[*x].total_cmp(&moved[*y])).unwrap_or(0);
        let verdict = match moved[worst] {
            _ if landed.contains(&true) => Verdict::FallsOut,
            d if d <= 0.5 => Verdict::Held,
            d if d <= 2.0 => Verdict::Rattles,
            _ => Verdict::Shifts,
        };
        let name = lead.name.clone();
        let ways: Vec<&str> = (0..6).filter(|i| landed[*i]).map(|i| WAYS[i].1).collect();
        let what = match verdict {
            Verdict::Held => String::new(),
            Verdict::Rattles => format!("{name} has {:.1} mm of play.", moved[worst]),
            Verdict::Shifts => format!("{name} moves {:.1} mm out of place when the product is {}.", moved[worst], WAYS[worst].1),
            Verdict::FallsOut if ways.len() == 6 => format!("{name} falls out whichever way up the product is."),
            Verdict::FallsOut => format!("{name} falls out when the product is {}.", ways.join(" or ")),
        };
        let fix = match lead.kind {
            Kind::Item => "Nothing holds it. Plug it into a connector, fix it to the board, the lid or the tray, or build a cradle around it.",
            Kind::Cap => "Give it a flange wider than its hole so the lid keeps it in.",
            Kind::CustomPart => "Nothing holds it. Clamp it under a screw's head, thread a screw into it, trap it between other parts, or say what fixes it (heldBy).",
            Kind::Case => "No screw clamps it. A screw has to pass through it and thread into another piece, or into a standoff.",
            Kind::Screw => "Its thread holds in nothing. It needs a tapped or pilot hole in the piece below it, a threaded standoff, or a nut.",
            Kind::Spacer => "It is loose. A screw has to pass through it or thread into it.",
            Kind::Board => "",
        };
        let finding = if verdict >= Verdict::Shifts { format!("{what} {fix}") } else { what };
        bodies.push(Body { name, kind: lead.kind, members: mine.iter().map(|p| p.member).collect(), with: with.join(", "), anchor: gi == 0, moved, verdict, worst, finding });
    }
    let mut notes = setup.notes;
    for (gi, b) in bodies.iter().enumerate() {
        if runs.iter().any(|r| r.frozen.contains(&gi)) {
            notes.push(format!("The simulation could not follow {}, so nothing is known about whether it is held", b.name));
        }
    }
    Report { bodies, runs, notes, seconds: started.elapsed().as_secs_f32() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mantis_core::board::{Hold, MechKind, Mechanical, MountHole};
    use mantis_core::geom::{Pt, mm};
    use mantis_core::mech::{ButtonCap, CaseStyle, EnclosureSpec, Fabrication, Process};

    fn board() -> Board {
        let mut b = mantis_core::blocks::demo_board(&mantis_core::Library::builtin()).unwrap();
        for (i, (x, y)) in [(3.5, 3.5), (30.5, 3.5), (3.5, 15.0), (30.5, 12.0)].iter().enumerate() {
            b.mount_holes.push(MountHole { name: format!("H{}", i + 1), pos: Pt::mm(*x, *y), thread: "M2.5".into(), head: ScrewHead::None, length: mm(6.0), side: Layer::Top });
        }
        b
    }

    fn spec(style: CaseStyle, top: Process) -> EnclosureSpec {
        let fab = |process, material: &str| Fabrication { process, material: material.into(), color: "black".into() };
        EnclosureSpec {
            style,
            wall: mm(2.0),
            floor: mm(2.0),
            lid: mm(3.0),
            clearance: mm(0.5),
            standoff: mm(8.0),
            headroom: mm(1.0),
            lid_head: ScrewHead::Socket,
            bottom: fab(if style == CaseStyle::Sandwich { top } else { Process::Print3d }, "PETG"),
            top: fab(top, "PETG"),
            window_inset: mm(1.5),
            auto_openings: true,
            openings: vec![],
            lid_holes: vec![],
            caps: vec![],
            parts: vec![],
            why: String::new(),
        }
    }

    fn battery(held: Option<Hold>) -> Mechanical {
        Mechanical { name: "Battery".into(), kind: MechKind::Battery, pos: Pt::mm(17.0, 32.0), rot: 0, size: [mm(20.0), mm(25.0), mm(5.0)], side: Layer::Bottom, gap: mm(0.3), attached_to: None, held, part: String::new(), why: String::new() }
    }

    fn body<'a>(r: &'a Report, name: &str) -> &'a Body {
        r.bodies.iter().find(|b| b.name == name || b.with.split(", ").any(|w| w == name)).unwrap_or_else(|| panic!("no body {name} in {:?}", r.bodies.iter().map(|b| &b.name).collect::<Vec<_>>()))
    }

    #[test]
    fn a_screwed_shell_holds_together_every_way_up() {
        let mut b = board();
        b.enclosure = Some(spec(CaseStyle::Shell, Process::Print3d));
        let r = gravity_test(&b);
        let loose: Vec<_> = r.loose().iter().map(|x| x.finding.clone()).collect();
        assert!(loose.is_empty(), "{loose:?}");
        // The screws thread into the tray and clamp the lid to it, so all of it moves as one.
        let tray = body(&r, "Tray");
        assert_eq!(tray.with, "Lid, 4 screws");
        assert_eq!(tray.verdict, Verdict::Held, "{:?}", tray.moved);
    }

    #[test]
    fn a_loose_battery_is_found_and_tape_holds_it() {
        let mut b = board();
        b.enclosure = Some(spec(CaseStyle::Shell, Process::Print3d));
        b.mechanicals.push(battery(None));
        let r = gravity_test(&b);
        let bat = body(&r, "Battery");
        // It drops from under the board to the tray floor, and stays inside the case.
        assert_eq!(bat.verdict, Verdict::Shifts, "{:?}", bat.moved);
        assert!(bat.finding.contains("Nothing holds it"), "{}", bat.finding);
        b.mechanicals[0] = battery(Some(Hold { to: "board".into(), with: "double-sided foam tape".into() }));
        let r = gravity_test(&b);
        assert!(r.loose().is_empty() && r.notes.is_empty(), "{:?} {:?}", r.loose().iter().map(|x| &x.finding).collect::<Vec<_>>(), r.notes);
        // Tape cannot bridge a gap.
        b.mechanicals[0] = battery(Some(Hold { to: "Tray".into(), with: "tape".into() }));
        let r = gravity_test(&b);
        assert!(r.notes.iter().any(|n| n.contains("mm away")), "{:?}", r.notes);
        assert_eq!(body(&r, "Battery").verdict, Verdict::Shifts);
    }

    #[test]
    fn without_a_case_an_unattached_item_falls_and_a_plugged_one_stays() {
        let mut b = board();
        let mut display = Mechanical { name: "Display".into(), kind: MechKind::Display, pos: Pt::mm(17.0, 30.0), rot: 0, size: [mm(25.0), mm(25.0), mm(3.0)], side: Layer::Top, gap: mm(8.0), attached_to: None, held: None, part: String::new(), why: String::new() };
        b.mechanicals.push(display.clone());
        let r = gravity_test(&b);
        assert_eq!(body(&r, "Display").verdict, Verdict::FallsOut);
        display.attached_to = Some(b.components[0].refdes.clone());
        b.mechanicals[0] = display;
        assert!(gravity_test(&b).loose().is_empty());
    }

    #[test]
    fn a_cap_needs_its_flange() {
        let mut b = board();
        let sw = b.components.iter().find(|c| c.refdes.starts_with("SW")).unwrap().refdes.clone();
        let mut s = spec(CaseStyle::Shell, Process::Print3d);
        s.caps.push(ButtonCap::sized_for(&b, &sw).unwrap());
        b.enclosure = Some(s.clone());
        let r = gravity_test(&b);
        let name = format!("Cap {sw}");
        assert!(body(&r, &name).verdict <= Verdict::Rattles, "{:?}", body(&r, &name).moved);
        s.caps[0].flange = 0;
        b.enclosure = Some(s);
        let r = gravity_test(&b);
        let cap = body(&r, &name);
        assert_eq!(cap.verdict, Verdict::FallsOut, "{:?}", cap.moved);
        // It only comes out through the lid.
        assert!(cap.moved[1] > 20.0 && cap.moved[0] < 2.0, "{:?}", cap.moved);
    }

    #[test]
    fn a_sandwich_case_is_clamped_through_the_board() {
        let mut b = board();
        b.enclosure = Some(spec(CaseStyle::Sandwich, Process::LaserCut));
        let r = gravity_test(&b);
        let loose: Vec<_> = r.loose().iter().map(|x| x.finding.clone()).collect();
        assert!(loose.is_empty(), "{loose:?}");
    }
}
