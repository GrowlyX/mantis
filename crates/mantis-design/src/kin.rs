//! Where everything in an assembly is: occurrences placed by joints, joints driven by links.
//!
//! A joint holds an anchor (a point and an axis) on occurrence `b` onto an anchor on `a`,
//! then moves `b` by the joint's values: turned about the axis, slid along it, or both.
//! Starting from the grounded occurrences, every occurrence reached through joints is
//! placed from the one before it, so moving a joint moves everything hung off it.
//! Links set one joint's value from another's first: a gear pair, a rack and pinion, a
//! lead screw. A joint whose both ends are already placed closes a loop. Passive joints
//! (the coupler and rocker of a four-bar linkage) are not driven: their values are found so
//! that every loop closes, so turning a crank moves the whole linkage. A loop of driven
//! joints only is checked, and reported when it does not meet.

use crate::expr::{self, Env};
use crate::feature::{cross, dot, square_to, unit};
use crate::{AssemblyDoc, Design, JointKind, LinkKind, vec3};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

/// A rigid transform as a 4 × 4 matrix, rows first; millimetres.
pub type Mat = [[f64; 4]; 4];

pub const IDENTITY: Mat = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

pub fn mul(a: &Mat, b: &Mat) -> Mat {
    let mut m = [[0.0; 4]; 4];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    m
}

/// The inverse of a rigid transform.
pub fn inverse(m: &Mat) -> Mat {
    let mut r = IDENTITY;
    for i in 0..3 {
        for j in 0..3 {
            r[i][j] = m[j][i];
        }
    }
    for i in 0..3 {
        r[i][3] = -(0..3).map(|k| r[i][k] * m[k][3]).sum::<f64>();
    }
    r
}

pub fn translate(v: [f64; 3]) -> Mat {
    let mut m = IDENTITY;
    for k in 0..3 {
        m[k][3] = v[k];
    }
    m
}

/// A turn of `deg` about a unit axis through the origin.
pub fn turn(axis: [f64; 3], deg: f64) -> Mat {
    let a = unit(axis).unwrap_or([0.0, 0.0, 1.0]);
    let (s, c) = deg.to_radians().sin_cos();
    let t = 1.0 - c;
    let [x, y, z] = a;
    [[t * x * x + c, t * x * y - s * z, t * x * z + s * y, 0.0], [t * x * y + s * z, t * y * y + c, t * y * z - s * x, 0.0], [t * x * z - s * y, t * y * z + s * x, t * z * z + c, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

/// Turns about fixed x, then y, then z, in degrees (as URDF's roll, pitch, yaw).
pub fn rpy(r: [f64; 3]) -> Mat {
    mul(&turn([0.0, 0.0, 1.0], r[2]), &mul(&turn([0.0, 1.0, 0.0], r[1]), &turn([1.0, 0.0, 0.0], r[0])))
}

/// The roll, pitch and yaw of a transform's rotation, degrees.
pub fn to_rpy(m: &Mat) -> [f64; 3] {
    let pitch = (-m[2][0]).clamp(-1.0, 1.0).asin();
    let (roll, yaw) = if m[2][0].abs() < 1.0 - 1e-9 { (m[2][1].atan2(m[2][2]), m[1][0].atan2(m[0][0])) } else { (0.0, (-m[0][1]).atan2(m[1][1])) };
    [roll.to_degrees(), pitch.to_degrees(), yaw.to_degrees()]
}

pub fn apply(m: &Mat, p: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| m[i][0] * p[0] + m[i][1] * p[1] + m[i][2] * p[2] + m[i][3])
}

pub fn apply_dir(m: &Mat, d: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| m[i][0] * d[0] + m[i][1] * d[1] + m[i][2] * d[2])
}

/// The frame of an anchor: its origin, its axis as z and its x direction as x.
pub fn frame(origin: [f64; 3], axis: [f64; 3], x: Option<[f64; 3]>) -> Mat {
    let z = unit(axis).unwrap_or([0.0, 0.0, 1.0]);
    let xd = x
        .and_then(|x| {
            let d = dot(x, z);
            unit([x[0] - d * z[0], x[1] - d * z[1], x[2] - d * z[2]])
        })
        .unwrap_or_else(|| square_to(z));
    let y = cross(z, xd);
    [[xd[0], y[0], z[0], origin[0]], [xd[1], y[1], z[1], origin[1]], [xd[2], y[2], z[2], origin[2]], [0.0, 0.0, 0.0, 1.0]]
}

/// How a joint at these values moves `b` in the joint's frame.
pub fn motion(kind: JointKind, v: &[f64]) -> Mat {
    let g = |i: usize| v.get(i).copied().unwrap_or(0.0);
    match kind {
        JointKind::Rigid => IDENTITY,
        JointKind::Revolute => turn([0.0, 0.0, 1.0], g(0)),
        JointKind::Slider => translate([0.0, 0.0, g(0)]),
        JointKind::Cylindrical => mul(&translate([0.0, 0.0, g(1)]), &turn([0.0, 0.0, 1.0], g(0))),
        JointKind::Ball => rpy([g(0), g(1), g(2)]),
        JointKind::Planar => mul(&translate([g(0), g(1), 0.0]), &turn([0.0, 0.0, 1.0], g(2))),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Anchor {
    pub occurrence: String,
    pub origin: [f64; 3],
    pub axis: [f64; 3],
    pub x: Option<[f64; 3]>,
}

impl Anchor {
    pub fn frame(&self) -> Mat {
        frame(self.origin, self.axis, self.x)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Occurrence {
    pub id: String,
    pub component: String,
    pub at: [f64; 3],
    pub rotate: [f64; 3],
    pub grounded: bool,
}

impl Occurrence {
    pub fn placement(&self) -> Mat {
        mul(&translate(self.at), &rpy(self.rotate))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Joint {
    pub id: String,
    pub kind: JointKind,
    pub a: Anchor,
    pub b: Anchor,
    pub values: Vec<f64>,
    pub limits: Option<[f64; 2]>,
    pub flip: bool,
    pub effort: Option<f64>,
    pub velocity: Option<f64>,
    pub passive: bool,
}

impl Joint {
    /// Where `b` sits relative to `a`'s occurrence frame at these values.
    pub fn relative(&self, values: &[f64]) -> Mat {
        mul(&mul(&self.a.frame(), &motion(self.kind, values)), &inverse(&self.b_frame()))
    }

    /// The anchor frame on `b`, turned round when the joint is flipped.
    pub fn b_frame(&self) -> Mat {
        if self.flip { mul(&self.b.frame(), &turn([1.0, 0.0, 0.0], 180.0)) } else { self.b.frame() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub id: String,
    pub kind: LinkKind,
    pub leader: String,
    pub follower: String,
    pub ratio: f64,
    pub offset: f64,
}

/// An assembly with every expression worked out and every reference checked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Assembly {
    pub id: String,
    pub occurrences: Vec<Occurrence>,
    pub joints: Vec<Joint>,
    pub links: Vec<Link>,
}

pub fn resolve(doc: &AssemblyDoc, design: &Design, env: &Env) -> Result<Assembly, String> {
    let mut out = Assembly { id: doc.id.clone(), ..Default::default() };
    for o in &doc.occurrences {
        if !crate::ident(&o.id) {
            return Err(format!("`{}` cannot be an occurrence id: use letters, digits, _ and -", o.id));
        }
        if out.occurrences.iter().any(|x: &Occurrence| x.id == o.id) {
            return Err(format!("two occurrences are called `{}`", o.id));
        }
        match o.component.split_once(':') {
            Some(("part", id)) if design.part(id).is_some() => {}
            Some(("pcb", "main")) => {}
            _ => return Err(format!("occurrence `{}` is of `{}`, which is neither `part:<id>` of a part in the design nor `pcb:main`", o.id, o.component)),
        }
        out.occurrences.push(Occurrence { id: o.id.clone(), component: o.component.clone(), at: vec3(&o.at, env, &format!("occurrence `{}` at", o.id))?, rotate: vec3(&o.rotate, env, &format!("occurrence `{}` rotate", o.id))?, grounded: o.grounded });
    }
    let known = |id: &str| out.occurrences.iter().any(|o| o.id == id);
    for j in &doc.joints {
        let what = format!("joint `{}`", j.id);
        if out.joints.iter().any(|x: &Joint| x.id == j.id) {
            return Err(format!("two joints are called `{}`", j.id));
        }
        let anchor = |a: &crate::Anchor, side: &str| -> Result<Anchor, String> {
            if !known(&a.occurrence) {
                return Err(format!("{what}: side {side} is on `{}`, which is not an occurrence of this assembly", a.occurrence));
            }
            let axis = vec3(&a.axis, env, &format!("{what} {side}.axis"))?;
            if unit(axis).is_none() {
                return Err(format!("{what}: side {side} has an axis of zero length"));
            }
            Ok(Anchor { occurrence: a.occurrence.clone(), origin: vec3(&a.origin, env, &format!("{what} {side}.origin"))?, axis, x: a.x.as_ref().map(|x| vec3(x, env, &format!("{what} {side}.x"))).transpose()? })
        };
        let (a, b) = (anchor(&j.a, "a")?, anchor(&j.b, "b")?);
        if a.occurrence == b.occurrence {
            return Err(format!("{what} joins `{}` to itself", a.occurrence));
        }
        let mut values = j.values.iter().map(|v| expr::value(v, env).map_err(|e| format!("{what} values: {e}"))).collect::<Result<Vec<f64>, String>>()?;
        if values.len() > j.kind.values() {
            return Err(format!("{what} is {:?} and takes {} value(s), got {}", j.kind, j.kind.values(), values.len()));
        }
        values.resize(j.kind.values(), 0.0);
        let limits = match &j.limits {
            Some(l) if l.len() == 2 => {
                let (lo, hi) = (expr::value(&l[0], env)?, expr::value(&l[1], env)?);
                Some([lo.min(hi), lo.max(hi)])
            }
            Some(_) => return Err(format!("{what}: limits are [low, high]")),
            None => None,
        };
        let num = |v: &Option<serde_json::Value>| v.as_ref().map(|v| expr::value(v, env)).transpose();
        out.joints.push(Joint { id: j.id.clone(), kind: j.kind, a, b, values, limits, flip: j.flip, effort: num(&j.effort)?, velocity: num(&j.velocity)?, passive: j.passive });
    }
    for l in &doc.links {
        let what = format!("link `{}`", l.id);
        for (side, id) in [("leader", &l.leader), ("follower", &l.follower)] {
            match out.joints.iter().find(|j| &j.id == id) {
                None => return Err(format!("{what}: its {side} `{id}` is not a joint of this assembly")),
                Some(j) if j.kind.values() == 0 => return Err(format!("{what}: its {side} `{id}` is rigid and cannot move")),
                _ => {}
            }
        }
        if l.leader == l.follower {
            return Err(format!("{what} links `{}` to itself", l.leader));
        }
        out.links.push(Link { id: l.id.clone(), kind: l.kind, leader: l.leader.clone(), follower: l.follower.clone(), ratio: expr::value(&l.ratio, env).map_err(|e| format!("{what} ratio: {e}"))?, offset: expr::value(&l.offset, env).map_err(|e| format!("{what} offset: {e}"))? });
    }
    let mut followers = std::collections::BTreeSet::new();
    for l in &out.links {
        if !followers.insert(&l.follower) {
            return Err(format!("joint `{}` follows two links; a joint can follow only one", l.follower));
        }
    }
    Ok(out)
}

/// Where everything is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Solved {
    /// Each occurrence's placement in the assembly.
    pub poses: BTreeMap<String, Mat>,
    /// Each joint's values, after links, with passive joints' values as found.
    pub values: BTreeMap<String, Vec<f64>>,
    /// The joint that placed each occurrence, when one did.
    pub placed_by: BTreeMap<String, String>,
    pub warnings: Vec<String>,
    /// How many loop-closing joints have their two sides together.
    #[serde(default)]
    pub loops_closed: usize,
    /// The farthest any loop-closing joint's two sides still are from meeting, in
    /// millimetres, whether or not it was far enough to warn about. A leftover twist counts
    /// as the distance it would swing a point at the assembly's size (its longest anchor
    /// offset). Zero when every loop meets, or there are none.
    #[serde(default)]
    pub loop_error: f64,
}

/// A solved loop counts as closed when its two sides are this close, in millimetres and
/// in radians.
const CLOSED: f64 = 1e-6;
/// The search stops once every closure error is below this (mm, and radians times the
/// assembly's size).
const SETTLED: f64 = 1e-10;
/// Rounds of the search before it settles for the nearest pose it has found.
const ROUNDS: usize = 100;
/// The most one round of the search turns any joint, degrees.
const MAX_TURN: f64 = 15.0;
/// The most one round slides any joint, as a share of the assembly's size.
const MAX_SLIDE: f64 = 0.25;

/// Whether a joint's `k`th value is an angle (rather than a distance).
fn turns(kind: JointKind, k: usize) -> bool {
    match kind {
        JointKind::Rigid | JointKind::Slider => false,
        JointKind::Revolute | JointKind::Ball => true,
        JointKind::Cylindrical => k == 0,
        JointKind::Planar => k == 2,
    }
}

/// One step of placing everything.
enum Step {
    /// Put an occurrence where it is placed: it is grounded, or nothing grounded reaches it.
    Root(usize),
    /// Place one side of a joint from the other: `b` from `a` when `from_a`.
    Place { joint: usize, from_a: bool },
}

/// What does not change with the joints' values: which joint places which occurrence, in
/// what order, which joints close loops instead, and the order links are applied in.
///
/// The tree is grown out from the grounded occurrences joint by joint, as a breadth-first
/// search, except that a passive joint is only used to place something once no driven
/// (non-passive) joint can reach anything new. So the tree is made of driven joints where
/// it can be, and loops are cut at passive joints: in a four-bar linkage driven at the
/// crank, the crank places its bar, the passive joints place the coupler and rocker, and
/// the last passive joint the search reaches closes the loop. Every loop a driven joint
/// closes is then a loop made only of driven joints, which nothing can move. With no
/// passive joints this is exactly the plain breadth-first tree.
struct Chain<'a> {
    asm: &'a Assembly,
    /// Occurrence ids, then any id a joint names that is not an occurrence.
    nodes: Vec<String>,
    /// Each joint's two sides, as node indices.
    sides: Vec<(usize, usize)>,
    /// Each joint's anchor frames in its occurrences' own coordinates: `a`'s, `b`'s (turned
    /// round when flipped), and `b`'s inverted.
    frames: Vec<(Mat, Mat, Mat)>,
    steps: Vec<Step>,
    /// For each placed node, the joint that placed it and the node it was placed from.
    parent: Vec<Option<(usize, usize)>>,
    /// The root each node hangs from.
    root: Vec<usize>,
    placed: Vec<bool>,
    /// Joints whose two sides were both already placed when the tree reached them.
    closures: Vec<usize>,
    /// Links as (leader, follower, ratio, offset) joint indices, each leader before its follower.
    links: Vec<(usize, usize, f64, f64)>,
    follower: Vec<bool>,
    /// What stops every link being applied: one naming no joint, or links in a circle.
    link_problem: Option<String>,
    /// Warnings for occurrences nothing grounded reaches.
    loose: Vec<String>,
    /// The assembly's size: its longest anchor offset, at least 1 mm. A closure's twist is
    /// weighed as the distance it swings a point this far out.
    scale: f64,
}

impl<'a> Chain<'a> {
    fn new(asm: &'a Assembly) -> Chain<'a> {
        let mut nodes: Vec<String> = asm.occurrences.iter().map(|o| o.id.clone()).collect();
        let mut index: BTreeMap<String, usize> = nodes.iter().enumerate().map(|(i, id)| (id.clone(), i)).collect();
        let mut node = |id: &str| -> usize {
            if let Some(&i) = index.get(id) {
                return i;
            }
            nodes.push(id.to_string());
            index.insert(id.to_string(), nodes.len() - 1);
            nodes.len() - 1
        };
        let sides: Vec<(usize, usize)> = asm.joints.iter().map(|j| (node(&j.a.occurrence), node(&j.b.occurrence))).collect();
        let frames = asm.joints.iter().map(|j| (j.a.frame(), j.b_frame(), inverse(&j.b_frame()))).collect();
        // Links, in dependency order: a follower is set once its leader is final.
        let joint: BTreeMap<&str, usize> = asm.joints.iter().enumerate().map(|(i, j)| (j.id.as_str(), i)).collect();
        let mut link_problem = None;
        let mut pending = Vec::new();
        for l in &asm.links {
            match (joint.get(l.leader.as_str()), joint.get(l.follower.as_str())) {
                (Some(&a), Some(&b)) => pending.push((a, b, l.ratio, l.offset, l.id.as_str())),
                _ => {
                    link_problem.get_or_insert_with(|| format!("link `{}` joins `{}` to `{}`, but one of them is not a joint of this assembly", l.id, l.leader, l.follower));
                }
            }
        }
        let mut follower = vec![false; asm.joints.len()];
        for l in &pending {
            follower[l.1] = true;
        }
        let mut done: Vec<bool> = follower.iter().map(|f| !f).collect();
        let mut links = Vec::new();
        while !pending.is_empty() {
            let before = pending.len();
            pending.retain(|l| {
                if !done[l.0] {
                    return true;
                }
                links.push((l.0, l.1, l.2, l.3));
                done[l.1] = true;
                false
            });
            if pending.len() == before {
                link_problem.get_or_insert_with(|| format!("links drive each other in a circle: {}", pending.iter().map(|l| l.4).collect::<Vec<_>>().join(", ")));
                break;
            }
        }
        let scale = asm.joints.iter().flat_map(|j| [norm(j.a.origin), norm(j.b.origin)]).fold(1.0, f64::max);
        let n = nodes.len();
        let mut chain = Chain { asm, nodes, sides, frames, steps: Vec::new(), parent: vec![None; n], root: (0..n).collect(), placed: vec![false; n], closures: Vec::new(), links, follower, link_problem, loose: Vec::new(), scale };
        chain.grow();
        chain
    }

    /// Hang everything off what is grounded (see [`Chain`]). With nothing grounded, the
    /// first occurrence is.
    fn grow(&mut self) {
        let asm = self.asm;
        let mut queue = VecDeque::new();
        let mut deferred = VecDeque::new();
        let mut used = vec![false; asm.joints.len()];
        let grounded: Vec<usize> = if asm.occurrences.iter().any(|o| o.grounded) { (0..asm.occurrences.len()).filter(|&i| asm.occurrences[i].grounded).collect() } else { (0..asm.occurrences.len().min(1)).collect() };
        for r in grounded {
            self.placed[r] = true;
            self.steps.push(Step::Root(r));
            queue.push_back(r);
        }
        loop {
            while let Some(at) = queue.pop_front() {
                for (ji, j) in asm.joints.iter().enumerate() {
                    let (a, b) = self.sides[ji];
                    if used[ji] || (a != at && b != at) {
                        continue;
                    }
                    used[ji] = true;
                    if j.passive {
                        deferred.push_back(ji);
                    } else {
                        self.take(ji, &mut queue);
                    }
                }
            }
            if let Some(ji) = deferred.pop_front() {
                self.take(ji, &mut queue);
                continue;
            }
            // Anything not reached hangs where it is placed, and is a group of its own.
            match (0..asm.occurrences.len()).find(|&i| !self.placed[i]) {
                Some(i) => {
                    self.loose.push(format!("`{}` is not jointed to anything grounded, so it stays where it is placed", asm.occurrences[i].id));
                    self.placed[i] = true;
                    self.steps.push(Step::Root(i));
                    queue.push_back(i);
                }
                None => break,
            }
        }
    }

    /// Use a joint one of whose sides is placed: to place the other, or to close a loop.
    fn take(&mut self, ji: usize, queue: &mut VecDeque<usize>) {
        let (a, b) = self.sides[ji];
        let (from, to, from_a) = match (self.placed[a], self.placed[b]) {
            (true, false) => (a, b, true),
            (false, true) => (b, a, false),
            (true, true) => {
                self.closures.push(ji);
                return;
            }
            (false, false) => return,
        };
        self.placed[to] = true;
        self.parent[to] = Some((ji, from));
        self.root[to] = self.root[from];
        self.steps.push(Step::Place { joint: ji, from_a });
        queue.push_back(to);
    }

    fn apply_links(&self, v: &mut [Vec<f64>]) {
        for &(lead, follow, ratio, offset) in &self.links {
            let Some(&x) = v[lead].first() else { continue };
            if let Some(y) = v[follow].first_mut() {
                *y = ratio * x + offset;
            }
        }
    }

    /// Where joint `ji`'s `b` occurrence sits in its `a` occurrence's frame at these values.
    fn relative(&self, ji: usize, values: &[f64]) -> Mat {
        mul(&mul(&self.frames[ji].0, &motion(self.asm.joints[ji].kind, values)), &self.frames[ji].2)
    }

    /// Every node's placement at these joint values (identity for any never placed).
    fn place(&self, v: &[Vec<f64>]) -> Vec<Mat> {
        let mut poses = vec![IDENTITY; self.nodes.len()];
        for step in &self.steps {
            match *step {
                Step::Root(i) => poses[i] = self.asm.occurrences[i].placement(),
                Step::Place { joint, from_a } => {
                    let (a, b) = self.sides[joint];
                    let rel = self.relative(joint, &v[joint]);
                    if from_a {
                        poses[b] = mul(&poses[a], &rel);
                    } else {
                        poses[a] = mul(&poses[b], &inverse(&rel));
                    }
                }
            }
        }
        poses
    }

    /// How far a loop-closing joint's two sides are from meeting: where `b`'s anchor frame
    /// sits in `a`'s anchor frame moved by the joint's own values, as a slide (mm) and a
    /// turn vector (radians). Both are zero when the loop meets at those values.
    fn miss(&self, ji: usize, poses: &[Mat], v: &[Vec<f64>]) -> ([f64; 3], [f64; 3]) {
        let (a, b) = self.sides[ji];
        let fa = mul(&mul(&poses[a], &self.frames[ji].0), &motion(self.asm.joints[ji].kind, &v[ji]));
        let fb = mul(&poses[b], &self.frames[ji].1);
        let d = mul(&inverse(&fa), &fb);
        ([d[0][3], d[1][3], d[2][3]], turn_vector(&d))
    }

    /// The closure errors of these loops, six numbers each: the slide, then the twist
    /// weighed by the assembly's size.
    fn residual(&self, v: &[Vec<f64>], closures: &[usize]) -> Vec<f64> {
        let poses = self.place(v);
        closures
            .iter()
            .flat_map(|&c| {
                let (p, w) = self.miss(c, &poses, v);
                let s = self.scale;
                [p[0], p[1], p[2], w[0] * s, w[1] * s, w[2] * s]
            })
            .collect()
    }

    /// The closure errors with the values `vars` set to `x` (and links applied), worked
    /// out in `scratch`, which otherwise holds every joint's values.
    fn residual_at(&self, scratch: &mut [Vec<f64>], vars: &[(usize, usize)], x: &[f64], closures: &[usize]) -> Vec<f64> {
        for (&(j, k), xi) in vars.iter().zip(x) {
            scratch[j][k] = *xi;
        }
        self.apply_links(scratch);
        self.residual(scratch, closures)
    }

    /// How the closure errors change with each of `vars`, by central differences with a
    /// step of a millionth of the value (or of one, for small values): rows are errors.
    fn jacobian(&self, scratch: &mut [Vec<f64>], vars: &[(usize, usize)], x: &[f64], closures: &[usize]) -> Vec<Vec<f64>> {
        let mut jac = vec![vec![0.0; vars.len()]; 6 * closures.len()];
        let mut xs = x.to_vec();
        for i in 0..vars.len() {
            let h = 1e-6 * x[i].abs().max(1.0);
            xs[i] = x[i] + h;
            let up = self.residual_at(scratch, vars, &xs, closures);
            xs[i] = x[i] - h;
            let down = self.residual_at(scratch, vars, &xs, closures);
            xs[i] = x[i];
            for (row, (u, d)) in jac.iter_mut().zip(up.iter().zip(&down)) {
                row[i] = (u - d) / (2.0 * h);
            }
        }
        self.residual_at(scratch, vars, x, closures);
        jac
    }

    /// The most one round of the search, or one step of following a drive, moves joint
    /// `j`'s `k`th value.
    fn reach(&self, j: usize, k: usize) -> f64 {
        if turns(self.asm.joints[j].kind, k) { MAX_TURN } else { MAX_SLIDE * self.scale }
    }

    /// Close these loops for the joint values in `to`, finding its unknowns there.
    ///
    /// When the stored values `from` already close the loops (an app writes each solved
    /// pose back), the driven values are walked from `from` to `to` in steps no bigger than
    /// a round of the search may take, the loops closed at each: the mechanism is followed
    /// along its motion, so even a big change of drive keeps it on its branch. Otherwise
    /// (or when `to` moves an unknown's start) the loops are closed at `to` straight away.
    fn follow(&self, from: &[Vec<f64>], to: &mut [Vec<f64>], unknowns: &[(usize, usize)], loops: &[usize]) {
        let mut at = from.to_vec();
        self.apply_links(&mut at);
        let closed = self.residual(&at, loops).iter().all(|e| e.abs() < CLOSED);
        let fixed = unknowns.iter().all(|&(j, k)| at[j][k] == to[j][k]);
        let driven: Vec<(usize, usize)> = (0..to.len()).filter(|&j| !self.follower[j] && !self.asm.joints[j].passive).flat_map(|j| (0..to[j].len()).map(move |k| (j, k))).collect();
        let steps = driven.iter().map(|&(j, k)| ((to[j][k] - at[j][k]).abs() / self.reach(j, k)).ceil()).fold(1.0, f64::max).min(48.0) as usize;
        if !closed || !fixed || steps <= 1 {
            self.settle(to, unknowns, loops);
            return;
        }
        let start = at.clone();
        for step in 1..=steps {
            let f = step as f64 / steps as f64;
            for &(j, k) in &driven {
                at[j][k] = start[j][k] + f * (to[j][k] - start[j][k]);
            }
            self.apply_links(&mut at);
            self.settle(&mut at, unknowns, loops);
        }
        to.clone_from_slice(&at);
    }

    /// The values left to find: every value of every passive joint that no link sets.
    fn unknowns(&self) -> Vec<(usize, usize)> {
        let joints = self.asm.joints.iter().enumerate();
        joints.filter(|(i, j)| j.passive && !self.follower[*i]).flat_map(|(i, j)| (0..j.values.len()).map(move |k| (i, k))).collect()
    }

    /// The loop-closing joints some unknown can move: those whose loop (the joint itself,
    /// and the tree joints from its two sides back to where their paths join) holds a
    /// passive joint, or a joint linked to one.
    fn solvable(&self) -> Vec<bool> {
        let mut moving: Vec<bool> = self.asm.joints.iter().enumerate().map(|(i, j)| j.passive && !self.follower[i]).collect();
        for &(lead, follow, ..) in &self.links {
            if moving[lead] {
                moving[follow] = true;
            }
        }
        let up = |mut n: usize| {
            let mut path = Vec::new();
            while let Some((j, p)) = self.parent[n] {
                path.push(j);
                n = p;
            }
            path
        };
        self.closures
            .iter()
            .map(|&c| {
                let (a, b) = self.sides[c];
                let (mut pa, mut pb) = (up(a), up(b));
                if self.root[a] == self.root[b] {
                    while pa.last().is_some() && pa.last() == pb.last() {
                        pa.pop();
                        pb.pop();
                    }
                }
                moving[c] || pa.iter().chain(&pb).any(|&j| moving[j])
            })
            .collect()
    }

    /// Find the unknowns that close these loops, starting from their values in `v` and
    /// leaving them there: Levenberg–Marquardt (Gauss–Newton damped toward small steps)
    /// on the sum of squared closure errors.
    ///
    /// Each closing joint's error is the full six-number miss of its two anchor frames at
    /// its own values, and a closing joint's values are unknowns like any other passive
    /// joint's. So a closing revolute is free to turn about its axis (its angle is found
    /// with the rest) and only its position and axis direction really constrain, a closing
    /// slider is free to slide, a ball only holds its centre, and so on, all without a
    /// special case per kind; the closing joint's values come out as found, so they can be
    /// shown and written back like any other. Damping is scaled by each unknown's own
    /// curvature (Marquardt), so degrees and millimetres mix. Starting from the stored
    /// values keeps the mechanism on the same branch (elbow up stays up), and so does damping
    /// any step that would turn a joint more than 15° (or slide it more than a quarter of the
    /// assembly's size) until it does not. The first value of
    /// a joint with limits is held inside them: a step is clipped to the limit, and an
    /// unknown already on its limit and pushed further is held still for that round. When
    /// the loops cannot meet the search ends at the least-error pose it reaches.
    fn settle(&self, v: &mut [Vec<f64>], unknowns: &[(usize, usize)], closures: &[usize]) {
        let n = unknowns.len();
        let bounds: Vec<Option<[f64; 2]>> = unknowns.iter().map(|&(j, k)| self.asm.joints[j].limits.filter(|_| k == 0)).collect();
        let clip = |i: usize, x: f64| bounds[i].map_or(x, |[lo, hi]| x.clamp(lo, hi));
        let reach: Vec<f64> = unknowns.iter().map(|&(j, k)| self.reach(j, k)).collect();
        let mut x: Vec<f64> = unknowns.iter().enumerate().map(|(i, &(j, k))| clip(i, v[j][k])).collect();
        let mut scratch = v.to_vec();
        let mut r = self.residual_at(&mut scratch, unknowns, &x, closures);
        let squared = |r: &[f64]| r.iter().map(|e| e * e).sum::<f64>();
        let mut cost = squared(&r);
        let mut damping = 1e-3;
        for _ in 0..ROUNDS {
            if r.iter().all(|e| e.abs() < SETTLED) {
                break;
            }
            let jac = self.jacobian(&mut scratch, unknowns, &x, closures);
            let mut a = vec![vec![0.0; n]; n];
            let mut g = vec![0.0; n];
            for (row, e) in jac.iter().zip(&r) {
                for i in 0..n {
                    g[i] += row[i] * e;
                    for k in 0..n {
                        a[i][k] += row[i] * row[k];
                    }
                }
            }
            let top = (0..n).map(|i| a[i][i]).fold(0.0, f64::max);
            if top <= 0.0 {
                break;
            }
            // An unknown on its limit and pushed past it stays put this round.
            let held: Vec<bool> = (0..n).map(|i| bounds[i].is_some_and(|[lo, hi]| (x[i] <= lo && g[i] > 0.0) || (x[i] >= hi && g[i] < 0.0))).collect();
            let mut moved = false;
            while damping <= 1e12 {
                let mut m = a.clone();
                let mut rhs: Vec<f64> = g.iter().map(|e| -e).collect();
                for i in 0..n {
                    if held[i] {
                        m[i].iter_mut().for_each(|c| *c = 0.0);
                        (0..n).for_each(|k| m[k][i] = 0.0);
                        m[i][i] = 1.0;
                        rhs[i] = 0.0;
                    } else {
                        m[i][i] += damping * a[i][i].max(top * 1e-9);
                    }
                }
                let Some(step) = solve_linear(m, rhs) else {
                    damping *= 10.0;
                    continue;
                };
                // No more than a short way at once: a longer step is damped until it fits,
                // so the search does not leap onto another branch or whole turns round.
                if (0..n).any(|i| step[i].abs() > reach[i]) {
                    damping *= 4.0;
                    continue;
                }
                let next: Vec<f64> = (0..n).map(|i| clip(i, x[i] + step[i])).collect();
                let rn = self.residual_at(&mut scratch, unknowns, &next, closures);
                let cn = squared(&rn);
                if cn < cost {
                    let tiny = (0..n).all(|i| (next[i] - x[i]).abs() <= 1e-12 * x[i].abs().max(1.0));
                    moved = !tiny && cost - cn > 1e-14 * cost;
                    (x, r, cost) = (next, rn, cn);
                    damping = (damping / 10.0).max(1e-12);
                    break;
                }
                damping *= 10.0;
            }
            if !moved {
                break;
            }
        }
        for (&(j, k), xi) in unknowns.iter().zip(&x) {
            v[j][k] = *xi;
        }
        self.apply_links(v);
    }
}

/// Place everything, with some joints' values set by `drive` and links applied.
///
/// Occurrences are placed along a tree of joints grown from the grounded ones (see
/// [`Chain`] for how loops are cut at passive joints). A joint the tree reaches with both
/// sides already placed closes a loop. When a loop holds a passive joint that no link sets,
/// the passive joints' values are found so that every such loop closes (see
/// `Chain::settle`), starting from their stored values, or from `drive` when it names a
/// passive joint. When the stored values already close the loops, a big change of drive is
/// followed in steps of at most 15° (`Chain::follow`), so the mechanism stays on the branch
/// it was on. A loop that still cannot meet (a linkage driven past where it can go) is
/// reported with how far apart its closing joint's two sides are, and the poses are the
/// nearest the mechanism gets. A loop of driven joints only is checked, as before: it is
/// reported when it misses by more than 0.01 mm or 0.01°.
pub fn solve(asm: &Assembly, drive: &BTreeMap<String, Vec<f64>>) -> Result<Solved, String> {
    let mut out = Solved::default();
    let mut v: Vec<Vec<f64>> = asm
        .joints
        .iter()
        .map(|j| {
            let mut v = j.values.clone();
            if let Some(d) = drive.get(&j.id) {
                for (i, x) in d.iter().enumerate().take(v.len()) {
                    v[i] = *x;
                }
            }
            v
        })
        .collect();
    if let Some(id) = drive.keys().find(|id| !asm.joints.iter().any(|j| &j.id == *id)) {
        return Err(format!("there is no joint `{id}` to drive"));
    }
    let chain = Chain::new(asm);
    if let Some(e) = &chain.link_problem {
        return Err(e.clone());
    }
    chain.apply_links(&mut v);
    let unknowns = chain.unknowns();
    let solvable = chain.solvable();
    let loops: Vec<usize> = chain.closures.iter().zip(&solvable).filter(|(_, s)| **s).map(|(c, _)| *c).collect();
    if !unknowns.is_empty() && !loops.is_empty() {
        let stored: Vec<Vec<f64>> = asm.joints.iter().map(|j| j.values.clone()).collect();
        chain.follow(&stored, &mut v, &unknowns, &loops);
    }
    for (j, values) in asm.joints.iter().zip(&v) {
        if let (Some([lo, hi]), Some(x)) = (j.limits, values.first())
            && (*x < lo - 1e-9 || *x > hi + 1e-9)
        {
            out.warnings.push(format!("joint `{}` is at {x:.3}, outside its limits {lo} to {hi}", j.id));
        }
    }
    out.warnings.extend(chain.loose.iter().cloned());
    let poses = chain.place(&v);
    for (&c, &solved) in chain.closures.iter().zip(&solvable) {
        let id = &asm.joints[c].id;
        let (slide, twist) = chain.miss(c, &poses, &v);
        let (off, twist) = (norm(slide), norm(twist));
        out.loop_error = out.loop_error.max(off.max(twist * chain.scale));
        if solved {
            if off > CLOSED || twist > CLOSED {
                out.warnings.push(format!(
                    "joint `{id}` cannot close its loop: at best its two sides stay {off:.3} mm and {:.3}° apart, so the mechanism cannot reach this position (a joint driven past where the loop can follow, or a part the wrong length); this is the nearest pose",
                    twist.to_degrees()
                ));
            } else {
                out.loops_closed += 1;
            }
            continue;
        }
        // A loop nothing can move: say how far it is from meeting.
        let (a, b) = chain.sides[c];
        let (want, tb) = (mul(&poses[a], &chain.relative(c, &v[c])), poses[b]);
        let off = (0..3).map(|k| (want[k][3] - tb[k][3]).powi(2)).sum::<f64>().sqrt();
        let twist = (((0..3).map(|k| (0..3).map(|i| want[i][k] * tb[i][k]).sum::<f64>()).sum::<f64>() - 1.0) / 2.0).clamp(-1.0, 1.0).acos().to_degrees();
        if off <= 0.01 && twist <= 0.01 {
            out.loops_closed += 1;
        } else if unknowns.is_empty() {
            out.warnings.push(format!("joint `{id}` closes a loop but its two sides are {off:.2} mm and {twist:.2}° apart; loops are checked, not solved, so place one side to meet the other"));
        } else {
            out.warnings.push(format!("joint `{id}` closes a loop but its two sides are {off:.2} mm and {twist:.2}° apart, and no passive joint in that loop can move to close it: make one passive, or place one side to meet the other"));
        }
    }
    for (i, id) in chain.nodes.iter().enumerate() {
        if chain.placed[i] {
            out.poses.insert(id.clone(), poses[i]);
        }
        if let Some((j, _)) = chain.parent[i] {
            out.placed_by.insert(id.clone(), asm.joints[j].id.clone());
        }
    }
    out.values = asm.joints.iter().zip(v).map(|(j, v)| (j.id.clone(), v)).collect();
    Ok(out)
}

/// How many independent ways the mechanism can move at its current pose: its degrees of
/// freedom, or mobility.
///
/// It counts every value of every joint that no link sets, driven and passive alike, in
/// the tree or closing a loop, and takes away how many independent constraints the loops
/// put on them: the rank of the closure errors' Jacobian with respect to those values,
/// worked out after the loops are closed from the stored values as [`solve`] would. A
/// four-bar linkage has 1, an open arm one per joint value, a gear pair coupled by a link
/// 1, and a parallelogram with a redundant extra bar still 1 (where counting bars and
/// joints, Grübler's way, says 0). Idle freedoms count too: a coupler held by a ball joint
/// at each end can spin about the line between them, so that four-bar has 2. Occurrences not jointed to anything grounded add
/// nothing. At a singular pose (a linkage at a toggle point) the count is the
/// instantaneous one, which can be higher.
pub fn degrees_of_freedom(asm: &Assembly) -> usize {
    let chain = Chain::new(asm);
    let mut v: Vec<Vec<f64>> = asm.joints.iter().map(|j| j.values.clone()).collect();
    chain.apply_links(&mut v);
    let unknowns = chain.unknowns();
    let loops: Vec<usize> = chain.closures.iter().zip(chain.solvable()).filter(|(_, s)| *s).map(|(c, _)| *c).collect();
    if !unknowns.is_empty() && !loops.is_empty() {
        chain.settle(&mut v, &unknowns, &loops);
    }
    let free: Vec<(usize, usize)> = (0..asm.joints.len()).filter(|&i| !chain.follower[i]).flat_map(|i| (0..v[i].len()).map(move |k| (i, k))).collect();
    if chain.closures.is_empty() {
        return free.len();
    }
    let x: Vec<f64> = free.iter().map(|&(j, k)| v[j][k]).collect();
    let mut jac = chain.jacobian(&mut v.clone(), &free, &x, &chain.closures);
    // Each value's column to unit length, so degrees and millimetres weigh alike.
    for i in 0..free.len() {
        let len = jac.iter().map(|row| row[i] * row[i]).sum::<f64>().sqrt();
        for row in jac.iter_mut() {
            row[i] = if len > 1e-12 { row[i] / len } else { 0.0 };
        }
    }
    free.len() - rank(jac, 1e-6)
}

fn norm(v: [f64; 3]) -> f64 {
    dot(v, v).sqrt()
}

/// The turn a rotation makes, as a vector along its axis as long as the angle in radians.
fn turn_vector(m: &Mat) -> [f64; 3] {
    let v = [m[2][1] - m[1][2], m[0][2] - m[2][0], m[1][0] - m[0][1]];
    let s = 0.5 * norm(v);
    let c = 0.5 * (m[0][0] + m[1][1] + m[2][2] - 1.0);
    let angle = s.atan2(c);
    if angle < 1e-9 {
        return v.map(|x| 0.5 * x);
    }
    if c > 0.0 || s > 1e-6 {
        return v.map(|x| x * angle / (2.0 * s));
    }
    // Near half a turn the axis comes from the diagonal, as R + I is nearly 2 a aᵀ.
    let k = (0..3).max_by(|&i, &j| m[i][i].total_cmp(&m[j][j])).unwrap_or(0);
    let ak = ((m[k][k] + 1.0) / 2.0).max(1e-12).sqrt();
    let mut a = [0.0; 3];
    for i in 0..3 {
        a[i] = if i == k { ak } else { (m[i][k] + m[k][i]) / (4.0 * ak) };
    }
    let sign = if dot(a, v) < 0.0 { -1.0 } else { 1.0 };
    a.map(|x| x * sign * angle)
}

/// Solve `m x = b` by elimination with partial pivoting; `None` when `m` is singular.
fn solve_linear(mut m: Vec<Vec<f64>>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let n = b.len();
    for col in 0..n {
        let p = (col..n).max_by(|&i, &j| m[i][col].abs().total_cmp(&m[j][col].abs()))?;
        if m[p][col].abs() < 1e-300 {
            return None;
        }
        m.swap(col, p);
        b.swap(col, p);
        for row in col + 1..n {
            let f = m[row][col] / m[col][col];
            if f != 0.0 {
                for k in col..n {
                    m[row][k] -= f * m[col][k];
                }
                b[row] -= f * b[col];
            }
        }
    }
    let mut x = vec![0.0; n];
    for row in (0..n).rev() {
        let s: f64 = (row + 1..n).map(|k| m[row][k] * x[k]).sum();
        x[row] = (b[row] - s) / m[row][row];
    }
    x.iter().all(|v| v.is_finite()).then_some(x)
}

/// The rank of a matrix (rows of equal length), by elimination with full pivoting,
/// counting pivots larger than `tol` times the largest entry.
fn rank(mut m: Vec<Vec<f64>>, tol: f64) -> usize {
    let cols = m.first().map_or(0, |r| r.len());
    let big = m.iter().flatten().fold(0.0, |a: f64, b| a.max(b.abs()));
    if big == 0.0 {
        return 0;
    }
    let mut r = 0;
    while r < m.len() && r < cols {
        let mut best = (r, r, 0.0);
        for i in r..m.len() {
            for j in r..cols {
                if m[i][j].abs() > best.2 {
                    best = (i, j, m[i][j].abs());
                }
            }
        }
        if best.2 <= tol * big {
            break;
        }
        m.swap(r, best.0);
        for row in m.iter_mut() {
            row.swap(r, best.1);
        }
        for i in r + 1..m.len() {
            let f = m[i][r] / m[r][r];
            for j in r..cols {
                m[i][j] -= f * m[r][j];
            }
        }
        r += 1;
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn close(a: [f64; 3], b: [f64; 3]) -> bool {
        (0..3).all(|k| (a[k] - b[k]).abs() < 1e-9)
    }

    fn arm() -> Design {
        serde_json::from_value(json!({
            "parameters": [{"name": "upper", "value": 100}, {"name": "ratio", "value": "=-24 / 48"}],
            "parts": [{"id": "base", "name": "Base"}, {"id": "link", "name": "Link"}, {"id": "gear", "name": "Gear"}],
            "assemblies": [{
                "id": "main", "name": "Arm",
                "occurrences": [
                    {"id": "base", "component": "part:base", "grounded": true, "at": [0, 0, 0]},
                    {"id": "upper", "component": "part:link"},
                    {"id": "fore", "component": "part:link"},
                    {"id": "g1", "component": "part:gear"},
                    {"id": "g2", "component": "part:gear"},
                ],
                "joints": [
                    {"id": "shoulder", "kind": "revolute", "a": {"occurrence": "base", "origin": [0, 0, 20], "axis": [0, 1, 0]}, "b": {"occurrence": "upper", "axis": [0, 1, 0]}, "values": [90], "limits": [-10, 120]},
                    {"id": "elbow", "kind": "revolute", "a": {"occurrence": "upper", "origin": ["=upper", 0, 0], "axis": [0, 1, 0]}, "b": {"occurrence": "fore", "axis": [0, 1, 0]}},
                    {"id": "j1", "kind": "revolute", "a": {"occurrence": "base", "origin": [50, 0, 0]}, "b": {"occurrence": "g1"}},
                    {"id": "j2", "kind": "revolute", "a": {"occurrence": "base", "origin": [86, 0, 0]}, "b": {"occurrence": "g2"}},
                ],
                "links": [{"id": "mesh", "kind": "gear", "leader": "j1", "follower": "j2", "ratio": "=ratio"}],
            }],
        }))
        .unwrap()
    }

    #[test]
    fn joints_place_a_chain_and_links_turn_the_follower() {
        let d = arm();
        let env = d.env().unwrap();
        let asm = resolve(&d.assemblies[0], &d, &env).unwrap();
        let s = solve(&asm, &[("elbow".to_string(), vec![-90.0]), ("j1".to_string(), vec![30.0])].into()).unwrap();
        // The shoulder turns the upper arm 90° about y: its +x end points down -z.
        let elbow = apply(&s.poses["upper"], [100.0, 0.0, 0.0]);
        assert!(close(elbow, [0.0, 0.0, -80.0]), "{elbow:?}");
        // The forearm is turned back by -90°, so it points along +x again from the elbow.
        let hand = apply(&s.poses["fore"], [100.0, 0.0, 0.0]);
        assert!(close(hand, [100.0, 0.0, -80.0]), "{hand:?}");
        // The driven gear turns half as far, the other way.
        assert_eq!(s.values["j2"], vec![-15.0]);
        let tooth = apply(&s.poses["g2"], [10.0, 0.0, 0.0]);
        let want = [86.0 + 10.0 * (-15f64).to_radians().cos(), 10.0 * (-15f64).to_radians().sin(), 0.0];
        assert!(close(tooth, want), "{tooth:?}");
        assert_eq!(s.placed_by["fore"], "elbow");
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    }

    #[test]
    fn limits_loops_and_bad_references_are_reported() {
        let mut d = arm();
        let env = d.env().unwrap();
        let asm = resolve(&d.assemblies[0], &d, &env).unwrap();
        let s = solve(&asm, &[("shoulder".to_string(), vec![150.0])].into()).unwrap();
        assert!(s.warnings[0].contains("outside its limits"), "{:?}", s.warnings);
        // A second joint from the base to the forearm closes a loop that does not meet.
        d.assemblies[0].joints.push(serde_json::from_value(json!({"id": "loop", "kind": "rigid", "a": {"occurrence": "base"}, "b": {"occurrence": "fore"}})).unwrap());
        let asm = resolve(&d.assemblies[0], &d, &env).unwrap();
        let s = solve(&asm, &BTreeMap::new()).unwrap();
        assert!(s.warnings.iter().any(|w| w.contains("closes a loop")), "{:?}", s.warnings);
        d.assemblies[0].links.push(serde_json::from_value(json!({"id": "back", "kind": "ratio", "leader": "j2", "follower": "j1", "ratio": 1})).unwrap());
        let asm = resolve(&d.assemblies[0], &d, &env).unwrap();
        assert!(solve(&asm, &BTreeMap::new()).unwrap_err().contains("circle"));
        d.assemblies[0].occurrences.push(serde_json::from_value(json!({"id": "x", "component": "part:nothing"})).unwrap());
        assert!(resolve(&d.assemblies[0], &d, &env).unwrap_err().contains("part:nothing"));
    }

    #[test]
    fn transforms_invert_and_rpy_round_trips() {
        let m = mul(&translate([3.0, -4.0, 5.0]), &rpy([10.0, -35.0, 120.0]));
        let back = mul(&m, &inverse(&m));
        for (i, row) in back.iter().enumerate() {
            for (j, v) in row.iter().enumerate() {
                assert!((v - IDENTITY[i][j]).abs() < 1e-12);
            }
        }
        let r = to_rpy(&m);
        assert!(close(r.map(|x| (x * 1e6).round() / 1e6), [10.0, -35.0, 120.0]), "{r:?}");
        let f = frame([1.0, 2.0, 3.0], [0.0, 0.0, -1.0], Some([0.0, 1.0, 0.0]));
        assert!(close(apply_dir(&f, [0.0, 0.0, 1.0]), [0.0, 0.0, -1.0]) && close(apply_dir(&f, [1.0, 0.0, 0.0]), [0.0, 1.0, 0.0]));
    }

    /// An assembly from occurrences and joints written as JSON, all of one part.
    fn mechanism(occurrences: &[&str], joints: serde_json::Value) -> Assembly {
        let occ: Vec<serde_json::Value> = occurrences.iter().enumerate().map(|(i, id)| json!({"id": id, "component": "part:bar", "grounded": i == 0})).collect();
        let d: Design = serde_json::from_value(json!({"parts": [{"id": "bar", "name": "Bar"}], "assemblies": [{"id": "main", "name": "Mechanism", "occurrences": occ, "joints": joints}]})).unwrap();
        let env = d.env().unwrap();
        resolve(&d.assemblies[0], &d, &env).unwrap()
    }

    /// A planar four-bar linkage, every joint turning about z: the ground's pivots `ground`
    /// apart along x, a crank driven at the first, and a coupler and rocker hung on passive
    /// joints, the last of which closes the loop at the rocker's tip.
    fn four_bar(ground: f64, crank: f64, coupler: f64, rocker: f64, start: [f64; 3]) -> Assembly {
        mechanism(
            &["ground", "crank", "coupler", "rocker"],
            json!([
                {"id": "drive", "kind": "revolute", "a": {"occurrence": "ground"}, "b": {"occurrence": "crank"}},
                {"id": "knee", "kind": "revolute", "a": {"occurrence": "crank", "origin": [crank, 0, 0]}, "b": {"occurrence": "coupler"}, "passive": true, "values": [start[0]]},
                {"id": "wrist", "kind": "revolute", "a": {"occurrence": "coupler", "origin": [coupler, 0, 0]}, "b": {"occurrence": "rocker", "origin": [rocker, 0, 0]}, "passive": true, "values": [start[1]]},
                {"id": "pivot", "kind": "revolute", "a": {"occurrence": "ground", "origin": [ground, 0, 0]}, "b": {"occurrence": "rocker"}, "passive": true, "values": [start[2]]},
            ]),
        )
    }

    /// The rocker angle (degrees) of a four-bar at crank angle `t2` (degrees), from
    /// Freudenstein's equation in its half-angle form; `branch` picks the root (+1 or -1).
    fn freudenstein(d: f64, a: f64, b: f64, c: f64, t2: f64, branch: f64) -> f64 {
        let (k1, k2, k3) = (d / a, d / c, (a * a - b * b + c * c + d * d) / (2.0 * a * c));
        let (s, co) = t2.to_radians().sin_cos();
        let (aa, bb, cc) = (co - k1 - k2 * co + k3, -2.0 * s, k1 - (k2 + 1.0) * co + k3);
        (2.0 * (-bb + branch * (bb * bb - 4.0 * aa * cc).sqrt()).atan2(2.0 * aa)).to_degrees()
    }

    /// The joint values that put a four-bar at crank angle `t2` on `branch`.
    fn four_bar_pose(d: f64, a: f64, b: f64, c: f64, t2: f64, branch: f64) -> [f64; 3] {
        let t4 = freudenstein(d, a, b, c, t2, branch);
        let tip = [a * t2.to_radians().cos(), a * t2.to_radians().sin()];
        let far = [d + c * t4.to_radians().cos(), c * t4.to_radians().sin()];
        let t3 = (far[1] - tip[1]).atan2(far[0] - tip[0]).to_degrees();
        [t3 - t2, t4 - t3, t4]
    }

    fn wrap(deg: f64) -> f64 {
        (deg + 180.0).rem_euclid(360.0) - 180.0
    }

    /// Angle of an occurrence's x axis in the xy plane, degrees.
    fn heading(m: &Mat) -> f64 {
        m[1][0].atan2(m[0][0]).to_degrees()
    }

    /// Store every joint's solved values as its own, as an app does between frames.
    fn write_back(asm: &mut Assembly, s: &Solved) {
        for j in asm.joints.iter_mut() {
            j.values = s.values[&j.id].clone();
        }
    }

    #[test]
    fn a_driven_crank_turns_a_four_bar_round_without_changing_branch() {
        let (d, a, b, c) = (60.0, 20.0, 70.0, 50.0);
        // Start a few degrees off the open branch, as a hand-placed linkage would be.
        let exact = four_bar_pose(d, a, b, c, 0.0, 1.0);
        let mut asm = four_bar(d, a, b, c, exact.map(|x| x + 3.0));
        let branch = [1.0, -1.0].into_iter().min_by(|p, q| wrap(freudenstein(d, a, b, c, 0.0, *p) - exact[2]).abs().total_cmp(&wrap(freudenstein(d, a, b, c, 0.0, *q) - exact[2]).abs())).unwrap();
        let started = std::time::Instant::now();
        for step in 0..=24 {
            let t2 = 15.0 * step as f64;
            let s = solve(&asm, &[("drive".to_string(), vec![t2])].into()).unwrap();
            assert!(s.warnings.is_empty(), "{t2}°: {:?}", s.warnings);
            assert_eq!(s.loops_closed, 1);
            assert!(s.loop_error < 1e-6, "{t2}°: loop off by {}", s.loop_error);
            // The rocker's own heading, and its tip on the coupler's tip.
            let rocker = heading(&s.poses["rocker"]);
            let want = freudenstein(d, a, b, c, t2, branch);
            assert!(wrap(rocker - want).abs() < 1e-6, "{t2}°: rocker at {rocker}, Freudenstein says {want}");
            let (p, q) = (apply(&s.poses["coupler"], [b, 0.0, 0.0]), apply(&s.poses["rocker"], [c, 0.0, 0.0]));
            assert!((0..3).all(|k| (p[k] - q[k]).abs() < 1e-6), "{p:?} {q:?}");
            assert!(close(apply(&s.poses["rocker"], [0.0; 3]).map(|x| (x * 1e6).round() / 1e6), [d, 0.0, 0.0]));
            write_back(&mut asm, &s);
        }
        let per_solve = started.elapsed().as_secs_f64() / 25.0;
        assert!(per_solve < 0.05, "{per_solve} s a solve");
        // A half turn of the crank in one go is followed, not jumped: still the same branch.
        let s = solve(&asm, &[("drive".to_string(), vec![540.0])].into()).unwrap();
        assert!(s.warnings.is_empty() && s.loop_error < 1e-6, "{:?}", s.warnings);
        assert!(wrap(heading(&s.poses["rocker"]) - freudenstein(d, a, b, c, 540.0, branch)).abs() < 1e-6);
        // It moves one way only: the crank. The passive joints follow.
        assert_eq!(degrees_of_freedom(&asm), 1);
    }

    #[test]
    fn a_slider_crank_puts_the_piston_where_the_rod_reaches() {
        let (r, l) = (20.0, 70.0);
        let mut asm = mechanism(
            &["ground", "crank", "rod", "piston"],
            json!([
                {"id": "drive", "kind": "revolute", "a": {"occurrence": "ground"}, "b": {"occurrence": "crank"}},
                {"id": "big_end", "kind": "revolute", "a": {"occurrence": "crank", "origin": [r, 0, 0]}, "b": {"occurrence": "rod"}, "passive": true},
                {"id": "gudgeon", "kind": "revolute", "a": {"occurrence": "rod", "origin": [l, 0, 0]}, "b": {"occurrence": "piston"}, "passive": true},
                {"id": "bore", "kind": "slider", "a": {"occurrence": "ground", "axis": [1, 0, 0]}, "b": {"occurrence": "piston", "axis": [1, 0, 0]}, "passive": true, "values": [r + l]},
            ]),
        );
        for step in 0..=12 {
            let t = 30.0 * step as f64;
            let s = solve(&asm, &[("drive".to_string(), vec![t])].into()).unwrap();
            assert!(s.warnings.is_empty() && s.loop_error < 1e-6, "{t}°: {:?} {}", s.warnings, s.loop_error);
            let th = t.to_radians();
            let want = r * th.cos() + (l * l - (r * th.sin()).powi(2)).sqrt();
            assert!((s.values["bore"][0] - want).abs() < 1e-6, "{t}°: piston at {}, want {want}", s.values["bore"][0]);
            assert!((s.poses["piston"][0][3] - want).abs() < 1e-6 && s.poses["piston"][1][3].abs() < 1e-6);
            write_back(&mut asm, &s);
        }
        assert_eq!(degrees_of_freedom(&asm), 1);
    }

    #[test]
    fn a_linkage_driven_past_its_reach_says_so_and_stays_nearest() {
        // Not Grashof (40 + 100 > 50 + 40): the crank only rocks, to about 64° here.
        let (d, a, b, c) = (100.0, 40.0, 50.0, 40.0);
        let mut asm = four_bar(d, a, b, c, four_bar_pose(d, a, b, c, 30.0, 1.0));
        let s = solve(&asm, &[("drive".to_string(), vec![30.0])].into()).unwrap();
        assert!(s.warnings.is_empty() && s.loop_error < 1e-6, "{:?}", s.warnings);
        write_back(&mut asm, &s);
        let s = solve(&asm, &[("drive".to_string(), vec![90.0])].into()).unwrap();
        assert_eq!(s.loops_closed, 0);
        let w = s.warnings.iter().find(|w| w.contains("`wrist` cannot close its loop")).unwrap_or_else(|| panic!("{:?}", s.warnings));
        assert!(w.contains("17.70"), "{w}");
        // The nearest pose: coupler and rocker stretched out toward each other, the gap being
        // how much farther the crank's tip is from the rocker's pivot than they reach.
        let gap = (a * a + d * d).sqrt() - (b + c);
        assert!(s.loop_error > 0.0 && (s.loop_error - gap).abs() < 1e-3, "{} vs {gap}", s.loop_error);
        assert_eq!(s.poses.len(), 4);
    }

    #[test]
    fn a_parallelogram_with_a_redundant_bar_still_moves() {
        // Crank and rocker 30 long, 60 apart, plus a third bar in the middle: every bar stays
        // parallel, so the coupler only shifts, never turns.
        let mut asm = mechanism(
            &["ground", "crank", "coupler", "rocker", "middle"],
            json!([
                {"id": "drive", "kind": "revolute", "a": {"occurrence": "ground"}, "b": {"occurrence": "crank"}, "values": [90]},
                {"id": "knee", "kind": "revolute", "a": {"occurrence": "crank", "origin": [30, 0, 0]}, "b": {"occurrence": "coupler"}, "passive": true, "values": [-88]},
                {"id": "wrist", "kind": "revolute", "a": {"occurrence": "coupler", "origin": [60, 0, 0]}, "b": {"occurrence": "rocker", "origin": [30, 0, 0]}, "passive": true, "values": [93]},
                {"id": "pivot", "kind": "revolute", "a": {"occurrence": "ground", "origin": [60, 0, 0]}, "b": {"occurrence": "rocker"}, "passive": true, "values": [91]},
                {"id": "pivot2", "kind": "revolute", "a": {"occurrence": "ground", "origin": [30, 0, 0]}, "b": {"occurrence": "middle"}, "passive": true, "values": [89]},
                {"id": "hang", "kind": "revolute", "a": {"occurrence": "coupler", "origin": [30, 0, 0]}, "b": {"occurrence": "middle", "origin": [30, 0, 0]}, "passive": true, "values": [92]},
            ]),
        );
        for t in [90.0, 105.0, 120.0, 135.0, 120.0, 75.0, 60.0] {
            let s = solve(&asm, &[("drive".to_string(), vec![t])].into()).unwrap();
            assert!(s.warnings.is_empty() && s.loop_error < 1e-6, "{t}°: {:?} {}", s.warnings, s.loop_error);
            assert_eq!(s.loops_closed, 2);
            assert!(heading(&s.poses["coupler"]).abs() < 1e-6, "{t}°: coupler turned {}", heading(&s.poses["coupler"]));
            assert!((s.values["pivot"][0] - t).abs() < 1e-6 && (s.values["pivot2"][0] - t).abs() < 1e-6, "{:?}", s.values);
            write_back(&mut asm, &s);
        }
        // Counting bars and joints says 0 (it would be locked); the pose says 1.
        assert_eq!(degrees_of_freedom(&asm), 1);
    }

    #[test]
    fn a_coupler_on_two_balls_moves_like_the_planar_one_and_can_spin() {
        let (d, a, b, c) = (60.0, 20.0, 70.0, 50.0);
        let mut asm = mechanism(
            &["ground", "crank", "coupler", "rocker"],
            json!([
                {"id": "drive", "kind": "revolute", "a": {"occurrence": "ground"}, "b": {"occurrence": "crank"}},
                {"id": "knee", "kind": "ball", "a": {"occurrence": "crank", "origin": [a, 0, 0]}, "b": {"occurrence": "coupler"}, "passive": true, "values": [0, 0, 45]},
                {"id": "wrist", "kind": "ball", "a": {"occurrence": "coupler", "origin": [b, 0, 0]}, "b": {"occurrence": "rocker", "origin": [c, 0, 0]}, "passive": true},
                {"id": "pivot", "kind": "revolute", "a": {"occurrence": "ground", "origin": [d, 0, 0]}, "b": {"occurrence": "rocker"}, "passive": true, "values": [100]},
            ]),
        );
        let s = solve(&asm, &BTreeMap::new()).unwrap();
        let branch = if wrap(heading(&s.poses["rocker"]) - freudenstein(d, a, b, c, 0.0, 1.0)).abs() < 1e-6 { 1.0 } else { -1.0 };
        for step in 0..=12 {
            let t2 = 30.0 * step as f64;
            let s = solve(&asm, &[("drive".to_string(), vec![t2])].into()).unwrap();
            assert!(s.warnings.is_empty() && s.loop_error < 1e-6, "{t2}°: {:?} {}", s.warnings, s.loop_error);
            assert!(wrap(heading(&s.poses["rocker"]) - freudenstein(d, a, b, c, t2, branch)).abs() < 1e-6, "{t2}°");
            write_back(&mut asm, &s);
        }
        // The crank, and the coupler spinning about the line between its two balls.
        assert_eq!(degrees_of_freedom(&asm), 2);
    }

    #[test]
    fn degrees_of_freedom_counts_driven_values_and_not_links() {
        let arm2 = mechanism(
            &["base", "upper", "fore"],
            json!([
                {"id": "shoulder", "kind": "revolute", "a": {"occurrence": "base"}, "b": {"occurrence": "upper"}},
                {"id": "elbow", "kind": "revolute", "a": {"occurrence": "upper", "origin": [100, 0, 0]}, "b": {"occurrence": "fore"}},
            ]),
        );
        assert_eq!(degrees_of_freedom(&arm2), 2);
        // Shoulder, elbow and the leading gear; the meshing gear follows its link.
        let d = arm();
        let asm = resolve(&d.assemblies[0], &d, &d.env().unwrap()).unwrap();
        assert_eq!(degrees_of_freedom(&asm), 3);
    }

    #[test]
    fn loops_with_no_passive_joint_are_only_checked_as_before() {
        let mut d = arm();
        let env = d.env().unwrap();
        d.assemblies[0].joints.push(serde_json::from_value(json!({"id": "loop", "kind": "rigid", "a": {"occurrence": "base"}, "b": {"occurrence": "fore"}})).unwrap());
        let asm = resolve(&d.assemblies[0], &d, &env).unwrap();
        let s = solve(&asm, &BTreeMap::new()).unwrap();
        // The search reaches the forearm through the new joint first, so the elbow closes it.
        assert_eq!(s.warnings, vec!["joint `elbow` closes a loop but its two sides are 80.00 mm and 90.00° apart; loops are checked, not solved, so place one side to meet the other".to_string()]);
        assert_eq!((s.loops_closed, s.placed_by["fore"].as_str()), (0, "loop"));
        assert!(s.loop_error > 1.0);
        // The poses are the plain tree's, untouched by the loop.
        assert!(close(apply(&s.poses["fore"], [100.0, 0.0, 0.0]), [100.0, 0.0, 0.0]));
        // A loop of driven joints that does meet counts as closed.
        let four = four_bar(60.0, 20.0, 70.0, 50.0, four_bar_pose(60.0, 20.0, 70.0, 50.0, 0.0, 1.0));
        let mut fixed = four.clone();
        fixed.joints.iter_mut().for_each(|j| j.passive = false);
        let s = solve(&fixed, &BTreeMap::new()).unwrap();
        assert!(s.warnings.is_empty() && s.loops_closed == 1, "{:?}", s.warnings);
    }
}
