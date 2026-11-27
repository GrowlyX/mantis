//! Where everything in an assembly is: occurrences placed by joints, joints driven by links.
//!
//! A joint holds an anchor (a point and an axis) on occurrence `b` onto an anchor on `a`,
//! then moves `b` by the joint's values: turned about the axis, slid along it, or both.
//! Starting from the grounded occurrences, every occurrence reached through joints is
//! placed from the one before it, so moving a joint moves everything hung off it.
//! Links set one joint's value from another's first: a gear pair, a rack and pinion, a
//! lead screw. A joint whose both ends are already placed closes a loop; it is checked,
//! not solved, and a loop that does not meet is reported.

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
}

impl Joint {
    /// Where `b` sits relative to `a`'s occurrence frame at these values.
    pub fn relative(&self, values: &[f64]) -> Mat {
        let fb = if self.flip { mul(&self.b.frame(), &turn([1.0, 0.0, 0.0], 180.0)) } else { self.b.frame() };
        mul(&mul(&self.a.frame(), &motion(self.kind, values)), &inverse(&fb))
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
        out.joints.push(Joint { id: j.id.clone(), kind: j.kind, a, b, values, limits, flip: j.flip, effort: num(&j.effort)?, velocity: num(&j.velocity)? });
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
    /// Each joint's values, after links.
    pub values: BTreeMap<String, Vec<f64>>,
    /// The joint that placed each occurrence, when one did.
    pub placed_by: BTreeMap<String, String>,
    pub warnings: Vec<String>,
}

/// Place everything, with some joints' first values set by `drive` and links applied.
pub fn solve(asm: &Assembly, drive: &BTreeMap<String, Vec<f64>>) -> Result<Solved, String> {
    let mut out = Solved::default();
    for j in &asm.joints {
        let mut v = j.values.clone();
        if let Some(d) = drive.get(&j.id) {
            for (i, x) in d.iter().enumerate().take(v.len()) {
                v[i] = *x;
            }
        }
        out.values.insert(j.id.clone(), v);
    }
    if let Some(id) = drive.keys().find(|id| !out.values.contains_key(*id)) {
        return Err(format!("there is no joint `{id}` to drive"));
    }
    // Links, in dependency order: a follower is set once its leader is final.
    let mut done: std::collections::BTreeSet<&str> = asm.joints.iter().map(|j| j.id.as_str()).filter(|id| !asm.links.iter().any(|l| l.follower == *id)).collect();
    let mut pending: Vec<&Link> = asm.links.iter().collect();
    while !pending.is_empty() {
        let before = pending.len();
        pending.retain(|l| {
            if !done.contains(l.leader.as_str()) {
                return true;
            }
            let lead = out.values[&l.leader][0];
            if let Some(v) = out.values.get_mut(&l.follower) {
                v[0] = l.ratio * lead + l.offset;
            }
            done.insert(l.follower.as_str());
            false
        });
        if pending.len() == before {
            return Err(format!("links drive each other in a circle: {}", pending.iter().map(|l| l.id.as_str()).collect::<Vec<_>>().join(", ")));
        }
    }
    for j in &asm.joints {
        if let (Some([lo, hi]), Some(v)) = (j.limits, out.values[&j.id].first())
            && (*v < lo - 1e-9 || *v > hi + 1e-9)
        {
            out.warnings.push(format!("joint `{}` is at {v:.3}, outside its limits {lo} to {hi}", j.id));
        }
    }
    // Hang everything off what is grounded. With nothing grounded, the first occurrence is.
    let mut queue: VecDeque<String> = VecDeque::new();
    let grounded: Vec<&Occurrence> = if asm.occurrences.iter().any(|o| o.grounded) { asm.occurrences.iter().filter(|o| o.grounded).collect() } else { asm.occurrences.iter().take(1).collect() };
    for o in grounded {
        out.poses.insert(o.id.clone(), o.placement());
        queue.push_back(o.id.clone());
    }
    let mut used = std::collections::BTreeSet::new();
    loop {
        while let Some(at) = queue.pop_front() {
            let touching: Vec<&Joint> = asm.joints.iter().filter(|j| !used.contains(&j.id) && (j.a.occurrence == at || j.b.occurrence == at)).collect();
            for j in touching {
                used.insert(j.id.clone());
                let rel = j.relative(&out.values[&j.id]);
                let (pa, pb) = (out.poses.get(&j.a.occurrence).copied(), out.poses.get(&j.b.occurrence).copied());
                match (pa, pb) {
                    (Some(ta), None) => {
                        out.poses.insert(j.b.occurrence.clone(), mul(&ta, &rel));
                        out.placed_by.insert(j.b.occurrence.clone(), j.id.clone());
                        queue.push_back(j.b.occurrence.clone());
                    }
                    (None, Some(tb)) => {
                        out.poses.insert(j.a.occurrence.clone(), mul(&tb, &inverse(&rel)));
                        out.placed_by.insert(j.a.occurrence.clone(), j.id.clone());
                        queue.push_back(j.a.occurrence.clone());
                    }
                    (Some(ta), Some(tb)) => {
                        // A loop: say how far it is from meeting.
                        let want = mul(&ta, &rel);
                        let off = (0..3).map(|k| (want[k][3] - tb[k][3]).powi(2)).sum::<f64>().sqrt();
                        let twist = (((0..3).map(|k| (0..3).map(|i| want[i][k] * tb[i][k]).sum::<f64>()).sum::<f64>() - 1.0) / 2.0).clamp(-1.0, 1.0).acos().to_degrees();
                        if off > 0.01 || twist > 0.01 {
                            out.warnings.push(format!("joint `{}` closes a loop but its two sides are {off:.2} mm and {twist:.2}° apart; loops are checked, not solved, so place one side to meet the other", j.id));
                        }
                    }
                    (None, None) => {}
                }
            }
        }
        // Anything not reached hangs where it is placed, and is a group of its own.
        match asm.occurrences.iter().find(|o| !out.poses.contains_key(&o.id)) {
            Some(o) => {
                out.warnings.push(format!("`{}` is not jointed to anything grounded, so it stays where it is placed", o.id));
                out.poses.insert(o.id.clone(), o.placement());
                queue.push_back(o.id.clone());
            }
            None => break,
        }
    }
    Ok(out)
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
}
