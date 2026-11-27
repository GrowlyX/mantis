//! Features: the steps that build a part, applied in order to one solid.
//!
//! A part's features are kept as written, with `=` expressions; [`resolve_part`] works
//! the expressions out and reads them as [`Feature`]s, which is what the geometry kernel
//! is given. Sketches are flat drawings on a plane; [`profiles`] finds their closed regions
//! (with holes) the way a CAD sketch does, so an extrude or a revolve can use them.

use crate::PartDoc;
use crate::expr::{self, Env};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How a feature's solid combines with the part's solid so far.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    /// Add material.
    #[default]
    Join,
    /// Remove material.
    Cut,
    /// Keep only what both have.
    Intersect,
    /// Start the part again from this solid.
    New,
}

/// A plane to draw or drill on: `"xy"`, `"xz"`, `"yz"` (and `"-xy"` and so on to face the
/// other way), any of those with an `offset` along its normal, or a frame of its own.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(untagged)]
pub enum Plane {
    Named(String),
    Offset { plane: String, offset: f64 },
    Frame { origin: [f64; 3], normal: [f64; 3], #[serde(default)] x: Option<[f64; 3]> },
}

impl Default for Plane {
    fn default() -> Self {
        Plane::Named("xy".into())
    }
}

/// A plane as an origin and three unit directions: `u` and `v` in the plane, `n` out of it
/// (u × v = n).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub o: [f64; 3],
    pub u: [f64; 3],
    pub v: [f64; 3],
    pub n: [f64; 3],
}

impl Frame {
    /// A point of the plane, from its plane coordinates.
    pub fn at(&self, p: [f64; 2]) -> [f64; 3] {
        [0, 1, 2].map(|k| self.o[k] + self.u[k] * p[0] + self.v[k] * p[1])
    }

    /// A point `h` along the normal from a point of the plane.
    pub fn up(&self, p: [f64; 2], h: f64) -> [f64; 3] {
        let q = self.at(p);
        [0, 1, 2].map(|k| q[k] + self.n[k] * h)
    }
}

pub fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

pub fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn unit(a: [f64; 3]) -> Option<[f64; 3]> {
    let l = dot(a, a).sqrt();
    (l > 1e-12).then(|| a.map(|x| x / l))
}

/// Any unit direction square to `n`.
pub fn square_to(n: [f64; 3]) -> [f64; 3] {
    // Planes facing up or down keep +x as people expect; others take the level direction.
    let x = if n[2].abs() > 0.9 { [1.0, 0.0, 0.0] } else { cross([0.0, 0.0, 1.0], n) };
    let d = dot(x, n);
    unit([x[0] - d * n[0], x[1] - d * n[1], x[2] - d * n[2]]).unwrap_or([1.0, 0.0, 0.0])
}

impl Plane {
    pub fn frame(&self) -> Result<Frame, String> {
        let named = |name: &str, offset: f64| -> Result<Frame, String> {
            let (flip, base) = match name.trim().strip_prefix('-') {
                Some(rest) => (true, rest),
                None => (false, name.trim().trim_start_matches('+')),
            };
            let (u, v) = match base {
                "xy" => ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
                "xz" => ([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
                "yz" => ([0.0, 1.0, 0.0], [0.0, 0.0, 1.0]),
                other => return Err(format!("`{other}` is not a plane; use xy, xz, yz (or -xy and so on), with an offset, or give origin and normal")),
            };
            // Facing the other way keeps u and turns v over, so drawings are not mirrored.
            let v = if flip { v.map(|x: f64| -x) } else { v };
            let n = cross(u, v);
            Ok(Frame { o: n.map(|x| x * offset), u, v, n })
        };
        match self {
            Plane::Named(n) => named(n, 0.0),
            Plane::Offset { plane, offset } => named(plane, *offset),
            Plane::Frame { origin, normal, x } => {
                let n = unit(*normal).ok_or("a plane's normal cannot be zero")?;
                let u = match x {
                    Some(x) => {
                        let d = dot(*x, n);
                        unit([x[0] - d * n[0], x[1] - d * n[1], x[2] - d * n[2]]).ok_or("a plane's x direction must not lie along its normal")?
                    }
                    None => square_to(n),
                };
                Ok(Frame { o: *origin, u, v: cross(n, u), n })
            }
        }
    }
}

/// One drawn thing in a sketch, in the sketch's plane coordinates.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Entity {
    Line { a: [f64; 2], b: [f64; 2], #[serde(default)] construction: bool },
    /// Counter-clockwise from `start` to `end` degrees, about `c`.
    Arc { c: [f64; 2], r: f64, start: f64, end: f64, #[serde(default)] construction: bool },
    /// Through three points.
    Arc3 { a: [f64; 2], m: [f64; 2], b: [f64; 2], #[serde(default)] construction: bool },
    Circle { #[serde(default)] c: [f64; 2], d: f64, #[serde(default)] construction: bool },
    /// Centred on `c`, `w` along u and `h` along v, corners rounded by `r`, turned by `angle`.
    Rect { #[serde(default)] c: [f64; 2], w: f64, h: f64, #[serde(default)] r: f64, #[serde(default)] angle: f64, #[serde(default)] construction: bool },
    /// A stadium between two centres, `w` wide.
    Slot { a: [f64; 2], b: [f64; 2], w: f64, #[serde(default)] construction: bool },
    /// A regular polygon of `n` sides in a circle of diameter `d`.
    Ngon { #[serde(default)] c: [f64; 2], d: f64, n: u32, #[serde(default)] angle: f64, #[serde(default)] construction: bool },
    Polygon { points: Vec<[f64; 2]>, #[serde(default)] construction: bool },
    /// A smooth curve through the points; `closed` joins the last to the first.
    Spline { points: Vec<[f64; 2]>, #[serde(default)] closed: bool, #[serde(default)] construction: bool },
}

impl Entity {
    fn construction(&self) -> bool {
        match self {
            Entity::Line { construction, .. }
            | Entity::Arc { construction, .. }
            | Entity::Arc3 { construction, .. }
            | Entity::Circle { construction, .. }
            | Entity::Rect { construction, .. }
            | Entity::Slot { construction, .. }
            | Entity::Ngon { construction, .. }
            | Entity::Polygon { construction, .. }
            | Entity::Spline { construction, .. } => *construction,
        }
    }
}

/// A segment of a profile in plane coordinates.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "k", rename_all = "lowercase")]
pub enum Seg {
    Line { a: [f64; 2], b: [f64; 2] },
    /// Through three points: start, a point on the way, end.
    Arc { a: [f64; 2], m: [f64; 2], b: [f64; 2] },
    Circle { c: [f64; 2], r: f64 },
    Spline { pts: Vec<[f64; 2]>, #[serde(default)] closed: bool },
}

impl Seg {
    fn ends(&self) -> Option<([f64; 2], [f64; 2])> {
        match self {
            Seg::Line { a, b } | Seg::Arc { a, b, .. } => Some((*a, *b)),
            Seg::Spline { pts, closed: false } if pts.len() >= 2 => Some((pts[0], *pts.last().unwrap())),
            _ => None,
        }
    }

    fn reversed(&self) -> Seg {
        match self {
            Seg::Line { a, b } => Seg::Line { a: *b, b: *a },
            Seg::Arc { a, m, b } => Seg::Arc { a: *b, m: *m, b: *a },
            Seg::Spline { pts, closed } => Seg::Spline { pts: pts.iter().rev().copied().collect(), closed: *closed },
            c => c.clone(),
        }
    }

    /// Points along it, for measuring and for telling inside from outside.
    pub fn sample(&self, out: &mut Vec<[f64; 2]>) {
        match self {
            Seg::Line { a, .. } => out.push(*a),
            Seg::Arc { a, m, b } => match circle_through(*a, *m, *b) {
                Some((c, r, t0, sweep)) => {
                    for i in 0..24 {
                        let t = t0 + sweep * i as f64 / 24.0;
                        out.push([c[0] + r * t.cos(), c[1] + r * t.sin()]);
                    }
                }
                None => out.push(*a),
            },
            Seg::Circle { c, r } => {
                for i in 0..64 {
                    let t = std::f64::consts::TAU * i as f64 / 64.0;
                    out.push([c[0] + r * t.cos(), c[1] + r * t.sin()]);
                }
            }
            Seg::Spline { pts, closed } => {
                let n = if *closed { pts.len() } else { pts.len().saturating_sub(1) };
                out.extend(pts.iter().take(n.max(1)).copied());
            }
        }
    }

    /// The segment in 3D on a plane, as the geometry kernel takes it.
    pub fn on(&self, f: &Frame) -> Value {
        match self {
            Seg::Line { a, b } => serde_json::json!({"k": "line", "a": f.at(*a), "b": f.at(*b)}),
            Seg::Arc { a, m, b } => serde_json::json!({"k": "arc", "a": f.at(*a), "m": f.at(*m), "b": f.at(*b)}),
            Seg::Circle { c, r } => serde_json::json!({"k": "circle", "c": f.at(*c), "r": r, "n": f.n}),
            Seg::Spline { pts, closed } => serde_json::json!({"k": "spline", "pts": pts.iter().map(|p| f.at(*p)).collect::<Vec<_>>(), "closed": closed}),
        }
    }
}

/// The circle through three points: centre, radius, the start angle and the signed sweep
/// that passes the middle point.
pub fn circle_through(a: [f64; 2], m: [f64; 2], b: [f64; 2]) -> Option<([f64; 2], f64, f64, f64)> {
    let d = 2.0 * (a[0] * (m[1] - b[1]) + m[0] * (b[1] - a[1]) + b[0] * (a[1] - m[1]));
    if d.abs() < 1e-12 {
        return None;
    }
    let sq = |p: [f64; 2]| p[0] * p[0] + p[1] * p[1];
    let c = [(sq(a) * (m[1] - b[1]) + sq(m) * (b[1] - a[1]) + sq(b) * (a[1] - m[1])) / d, (sq(a) * (b[0] - m[0]) + sq(m) * (a[0] - b[0]) + sq(b) * (m[0] - a[0])) / d];
    let r = ((a[0] - c[0]).powi(2) + (a[1] - c[1]).powi(2)).sqrt();
    let ang = |p: [f64; 2]| (p[1] - c[1]).atan2(p[0] - c[0]);
    let (t0, tm, t1) = (ang(a), ang(m), ang(b));
    let tau = std::f64::consts::TAU;
    let ccw = |x: f64| (x - t0).rem_euclid(tau);
    let sweep = if ccw(tm) <= ccw(t1) { ccw(t1) } else { ccw(t1) - tau };
    Some((c, r, t0, sweep))
}

/// A closed loop of segments.
pub type Loop = Vec<Seg>;

/// One closed region of a sketch: an outline and the holes inside it.
#[derive(Clone, Debug, PartialEq)]
pub struct Region {
    pub outer: Loop,
    pub holes: Vec<Loop>,
}

fn rot(p: [f64; 2], deg: f64) -> [f64; 2] {
    let (s, c) = deg.to_radians().sin_cos();
    [p[0] * c - p[1] * s, p[0] * s + p[1] * c]
}

fn add(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] + b[0], a[1] + b[1]]
}

fn closed_polyline(pts: &[[f64; 2]]) -> Loop {
    (0..pts.len()).map(|i| Seg::Line { a: pts[i], b: pts[(i + 1) % pts.len()] }).collect()
}

/// An entity as segments: a closed loop of its own, or a piece of one.
fn segments(e: &Entity) -> Result<(bool, Loop), String> {
    Ok(match e {
        Entity::Line { a, b, .. } => {
            if dist(*a, *b) < 1e-9 {
                return Err(format!("a line from {a:?} to itself has no length"));
            }
            (false, vec![Seg::Line { a: *a, b: *b }])
        }
        Entity::Arc { c, r, start, end, .. } => {
            if *r <= 0.0 {
                return Err(format!("an arc needs a radius above zero, got {r}"));
            }
            let mut sweep = (end - start).rem_euclid(360.0);
            if sweep < 1e-9 {
                sweep = 360.0;
            }
            if sweep >= 360.0 - 1e-9 {
                (true, vec![Seg::Circle { c: *c, r: *r }])
            } else {
                let p = |deg: f64| add(*c, rot([*r, 0.0], deg));
                (false, vec![Seg::Arc { a: p(*start), m: p(start + sweep / 2.0), b: p(start + sweep) }])
            }
        }
        Entity::Arc3 { a, m, b, .. } => {
            circle_through(*a, *m, *b).ok_or("an arc's three points lie on one line")?;
            (false, vec![Seg::Arc { a: *a, m: *m, b: *b }])
        }
        Entity::Circle { c, d, .. } => {
            if *d <= 0.0 {
                return Err(format!("a circle needs a diameter above zero, got {d}"));
            }
            (true, vec![Seg::Circle { c: *c, r: d / 2.0 }])
        }
        Entity::Rect { c, w, h, r, angle, .. } => {
            if *w <= 0.0 || *h <= 0.0 {
                return Err(format!("a rectangle needs a width and height above zero, got {w} x {h}"));
            }
            let r = r.max(0.0).min(w.min(*h) / 2.0 - 1e-6).max(0.0);
            let (hw, hh) = (w / 2.0, h / 2.0);
            let place = |p: [f64; 2]| add(*c, rot(p, *angle));
            if r < 1e-6 {
                (true, closed_polyline(&[[-hw, -hh], [hw, -hh], [hw, hh], [-hw, hh]].map(place)))
            } else {
                let k = std::f64::consts::FRAC_1_SQRT_2 * r;
                let mut l = Vec::new();
                // Counter-clockwise from the bottom edge, each corner an arc.
                let corners = [([hw - r, -hh + r], [k, -k]), ([hw - r, hh - r], [k, k]), ([-hw + r, hh - r], [-k, k]), ([-hw + r, -hh + r], [-k, -k])];
                let starts = [[-hw + r, -hh], [hw, -hh + r], [hw - r, hh], [-hw, hh - r]];
                let ends = [[hw - r, -hh], [hw, hh - r], [-hw + r, hh], [-hw, -hh + r]];
                for i in 0..4 {
                    if dist(starts[i], ends[i]) > 1e-9 {
                        l.push(Seg::Line { a: place(starts[i]), b: place(ends[i]) });
                    }
                    let (cc, mid) = corners[i];
                    l.push(Seg::Arc { a: place(ends[i]), m: place(add(cc, mid)), b: place(starts[(i + 1) % 4]) });
                }
                (true, l)
            }
        }
        Entity::Slot { a, b, w, .. } => {
            let len = dist(*a, *b);
            if *w <= 0.0 || len < 1e-9 {
                return Err("a slot needs two different centres and a width above zero".into());
            }
            let r = w / 2.0;
            let d = [(b[0] - a[0]) / len, (b[1] - a[1]) / len];
            let n = [-d[1] * r, d[0] * r];
            let (a1, a2, b1, b2) = (add(*a, [-n[0], -n[1]]), add(*a, n), add(*b, [-n[0], -n[1]]), add(*b, n));
            (true, vec![Seg::Line { a: a1, b: b1 }, Seg::Arc { a: b1, m: add(*b, [d[0] * r, d[1] * r]), b: b2 }, Seg::Line { a: b2, b: a2 }, Seg::Arc { a: a2, m: add(*a, [-d[0] * r, -d[1] * r]), b: a1 }])
        }
        Entity::Ngon { c, d, n, angle, .. } => {
            if *n < 3 || *d <= 0.0 {
                return Err("a polygon needs at least 3 sides and a diameter above zero".into());
            }
            let pts: Vec<[f64; 2]> = (0..*n).map(|i| add(*c, rot([d / 2.0, 0.0], angle + 360.0 * i as f64 / *n as f64))).collect();
            (true, closed_polyline(&pts))
        }
        Entity::Polygon { points, .. } => {
            if points.len() < 3 {
                return Err("a polygon needs at least 3 points".into());
            }
            (true, closed_polyline(points))
        }
        Entity::Spline { points, closed, .. } => {
            if points.len() < 2 + *closed as usize {
                return Err("a spline needs at least 2 points (3 when closed)".into());
            }
            (*closed, vec![Seg::Spline { pts: points.clone(), closed: *closed }])
        }
    })
}

fn dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

/// Points around a loop, in order.
pub fn polygon(l: &Loop) -> Vec<[f64; 2]> {
    let mut out = Vec::new();
    for s in l {
        s.sample(&mut out);
    }
    out
}

/// Signed area: positive when the loop runs counter-clockwise.
pub fn area(pts: &[[f64; 2]]) -> f64 {
    (0..pts.len()).map(|i| { let (a, b) = (pts[i], pts[(i + 1) % pts.len()]); a[0] * b[1] - b[0] * a[1] }).sum::<f64>() / 2.0
}

pub fn inside(p: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let mut c = false;
    let mut j = poly.len().wrapping_sub(1);
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
            c = !c;
        }
        j = i;
    }
    c
}

/// How a constrained sketch came out of the solver.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SketchState {
    /// fully_constrained, under_constrained, conflicting or failed.
    pub status: String,
    /// How many ways the geometry can still move.
    pub dof: usize,
    pub free_points: Vec<String>,
    pub messages: Vec<String>,
}

/// A sketch's drawn entities with its constrained geometry solved and added, and how the
/// solving went (`None` for a sketch with no constrained geometry).
pub fn sketch_entities(f: &Feature) -> Result<(Vec<Entity>, Option<SketchState>), String> {
    let Feature::Sketch { entities, points, curves, constraints, construction, .. } = f else { return Err("not a sketch".into()) };
    if curves.is_empty() && points.is_empty() {
        return Ok((entities.clone(), None));
    }
    let s = crate::solve::Sketch { points: points.clone(), curves: curves.clone(), constraints: constraints.clone() };
    let sol = crate::solve::solve(&s)?;
    let status = serde_json::to_value(sol.status).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
    let state = SketchState { status: status.clone(), dof: sol.dof, free_points: sol.free_points.clone(), messages: sol.messages.clone() };
    if matches!(sol.status, crate::solve::Status::Conflicting | crate::solve::Status::Failed) {
        return Err(if sol.messages.is_empty() { format!("the sketch's constraints cannot all hold ({status})") } else { sol.messages.join(" ") });
    }
    let at = |id: &str| sol.points.get(id).copied().ok_or_else(|| format!("the solver lost point `{id}`"));
    let mut out = entities.clone();
    for c in curves {
        let built = match c {
            crate::solve::Curve::Line { id, a, b } => Entity::Line { a: at(a)?, b: at(b)?, construction: construction.contains(id) },
            crate::solve::Curve::Circle { id, c, r } => Entity::Circle { c: at(c)?, d: 2.0 * sol.radii.get(id).copied().unwrap_or(*r), construction: construction.contains(id) },
            crate::solve::Curve::Arc { id, c, a, b } => {
                let (c, a, b) = (at(c)?, at(a)?, at(b)?);
                let r = ((a[0] - c[0]).powi(2) + (a[1] - c[1]).powi(2)).sqrt();
                let (t0, t1) = ((a[1] - c[1]).atan2(a[0] - c[0]), (b[1] - c[1]).atan2(b[0] - c[0]));
                let sweep = (t1 - t0).rem_euclid(std::f64::consts::TAU);
                let tm = t0 + sweep / 2.0;
                Entity::Arc3 { a, m: [c[0] + r * tm.cos(), c[1] + r * tm.sin()], b, construction: construction.contains(id) }
            }
        };
        out.push(built);
    }
    Ok((out, Some(state)))
}

/// The closed regions of a sketch, each with its holes, in the order their outlines were
/// drawn. Construction geometry is left out. Lines, arcs and open splines are joined end
/// to end into loops; an end left dangling is an error that says where.
pub fn profiles(entities: &[Entity]) -> Result<Vec<Region>, String> {
    let tol = 1e-4;
    let mut loops: Vec<Loop> = Vec::new();
    let mut open: Vec<Seg> = Vec::new();
    for (i, e) in entities.iter().enumerate().filter(|(_, e)| !e.construction()) {
        let (closed, segs) = segments(e).map_err(|m| format!("sketch item {}: {m}", i + 1))?;
        if closed { loops.push(segs) } else { open.extend(segs) }
    }
    // Join the open pieces end to end.
    while let Some(first) = (!open.is_empty()).then(|| open.remove(0)) {
        let (start, mut end) = first.ends().unwrap();
        let mut chain = vec![first];
        while dist(start, end) > tol {
            let next = open.iter().position(|s| s.ends().is_some_and(|(a, b)| dist(a, end) < tol || dist(b, end) < tol));
            let Some(k) = next else {
                return Err(format!("the sketch has an open end at ({:.3}, {:.3}): every line and arc must join others into closed shapes, or be marked construction", end[0], end[1]));
            };
            let s = open.remove(k);
            let s = if dist(s.ends().unwrap().0, end) < tol { s } else { s.reversed() };
            end = s.ends().unwrap().1;
            chain.push(s);
        }
        loops.push(chain);
    }
    if loops.is_empty() {
        return Err("the sketch has no closed shape to use".into());
    }
    let polys: Vec<Vec<[f64; 2]>> = loops.iter().map(polygon).collect();
    let areas: Vec<f64> = polys.iter().map(|p| area(p).abs()).collect();
    // A loop's depth is how many others it lies inside; even depths are outlines.
    let contains = |outer: usize, inner: usize| outer != inner && areas[outer] > areas[inner] && polys[inner].iter().take(3).all(|p| inside(*p, &polys[outer]));
    let depth: Vec<usize> = (0..loops.len()).map(|i| (0..loops.len()).filter(|&j| contains(j, i)).count()).collect();
    let mut regions: Vec<(usize, Region)> = Vec::new();
    for i in (0..loops.len()).filter(|&i| depth[i].is_multiple_of(2)) {
        regions.push((i, Region { outer: loops[i].clone(), holes: Vec::new() }));
    }
    for i in (0..loops.len()).filter(|&i| depth[i] % 2 == 1) {
        // The hole belongs to the smallest outline round it.
        if let Some(r) = regions.iter_mut().filter(|(o, _)| contains(*o, i) && depth[*o] + 1 == depth[i]).min_by(|a, b| areas[a.0].total_cmp(&areas[b.0])) {
            r.1.holes.push(loops[i].clone());
        }
    }
    Ok(regions.into_iter().map(|r| r.1).collect())
}

/// Which way a solid feature reaches from its sketch.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Extent {
    /// `distance` along the plane's normal (negative goes the other way).
    #[default]
    Distance,
    /// `distance` in all, half each side of the plane.
    Symmetric,
    /// Right through the part, both ways.
    Through,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Counterbore {
    pub d: f64,
    pub depth: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Countersink {
    pub d: f64,
    #[serde(default = "ninety")]
    pub angle: f64,
}

fn ninety() -> f64 {
    90.0
}

fn full_turn() -> f64 {
    360.0
}

/// Repeat in a row.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Linear {
    pub direction: [f64; 3],
    pub count: u32,
    pub spacing: f64,
}

/// Repeat round an axis.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Circular {
    #[serde(default)]
    pub origin: [f64; 3],
    #[serde(default = "z_axis")]
    pub axis: [f64; 3],
    pub count: u32,
    /// The whole angle the copies spread over; 360 puts them evenly all round.
    #[serde(default = "full_turn")]
    pub angle: f64,
}

fn z_axis() -> [f64; 3] {
    [0.0, 0.0, 1.0]
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum Primitive {
    /// A box from `min` to `max`.
    Box { min: [f64; 3], max: [f64; 3] },
    /// Standing on `at`, up `axis` (z when left out).
    Cylinder { d: f64, h: f64, #[serde(default)] at: [f64; 3], #[serde(default = "z_axis")] axis: [f64; 3], #[serde(default)] d2: Option<f64> },
    Sphere { d: f64, #[serde(default)] at: [f64; 3] },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Turn {
    #[serde(default = "z_axis")]
    pub axis: [f64; 3],
    pub angle: f64,
    #[serde(default)]
    pub origin: [f64; 3],
}

/// The path a sweep follows.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(untagged)]
pub enum SweepPath {
    /// A helix about `axis` through `origin`: springs, threads, coils.
    Helix { helix: Helix },
    /// The lines and arcs of a sketch, joined end to end into one open (or closed) path.
    Sketch { sketch: String },
    /// Points in the part, joined by straight lines or a smooth curve.
    Points { points: Vec<[f64; 3]> },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Helix {
    pub radius: f64,
    pub pitch: f64,
    pub turns: f64,
    #[serde(default)]
    pub origin: [f64; 3],
    #[serde(default = "z_axis")]
    pub axis: [f64; 3],
    /// Turning anticlockwise as it rises along the axis (right-handed).
    #[serde(default = "yes")]
    pub right_hand: bool,
}

fn yes() -> bool {
    true
}

impl Helix {
    /// Points along it, `per_turn` to a turn.
    pub fn points(&self, per_turn: usize) -> Vec<[f64; 3]> {
        let z = unit(self.axis).unwrap_or([0.0, 0.0, 1.0]);
        let x = square_to(z);
        let y = cross(z, x);
        let n = ((self.turns * per_turn as f64).ceil() as usize).max(2);
        let hand = if self.right_hand { 1.0 } else { -1.0 };
        (0..=n)
            .map(|i| {
                let t = self.turns * i as f64 / n as f64;
                let a = hand * t * std::f64::consts::TAU;
                let (s, c) = a.sin_cos();
                [0, 1, 2].map(|k| self.origin[k] + self.radius * (c * x[k] + s * y[k]) + self.pitch * t * z[k])
            })
            .collect()
    }
}

/// A chain of segments as points along it, for a sweep path.
pub fn path_points(segs: &[Seg], f: &Frame) -> Vec<[f64; 3]> {
    let mut pts: Vec<[f64; 2]> = Vec::new();
    for s in segs {
        let mut part = Vec::new();
        match s {
            Seg::Line { a, b } => part.extend([*a, *b]),
            Seg::Arc { a, m, b } => {
                if let Some((c, r, t0, sweep)) = circle_through(*a, *m, *b) {
                    let n = ((sweep.abs().to_degrees() / 6.0).ceil() as usize).max(4);
                    part.extend((0..=n).map(|i| {
                        let t = t0 + sweep * i as f64 / n as f64;
                        [c[0] + r * t.cos(), c[1] + r * t.sin()]
                    }));
                } else {
                    part.extend([*a, *b]);
                }
            }
            Seg::Spline { pts, .. } => part.extend(pts.iter().copied()),
            Seg::Circle { c, r } => part.extend((0..=64).map(|i| {
                let t = std::f64::consts::TAU * i as f64 / 64.0;
                [c[0] + r * t.cos(), c[1] + r * t.sin()]
            })),
        }
        for p in part {
            if pts.last().is_none_or(|q| dist(*q, p) > 1e-9) {
                pts.push(p);
            }
        }
    }
    pts.into_iter().map(|p| f.at(p)).collect()
}

/// The open chains of a sketch (lines, arcs and splines joined end to end), for paths.
pub fn chains(entities: &[Entity]) -> Result<Vec<Loop>, String> {
    let tol = 1e-4;
    let mut open: Vec<Seg> = Vec::new();
    let mut closed: Vec<Loop> = Vec::new();
    for (i, e) in entities.iter().enumerate().filter(|(_, e)| !e.construction()) {
        let (is_closed, segs) = segments(e).map_err(|m| format!("sketch item {}: {m}", i + 1))?;
        if is_closed { closed.push(segs) } else { open.extend(segs) }
    }
    let mut out = Vec::new();
    while !open.is_empty() {
        let mut chain = vec![open.remove(0)];
        // Grow both ways.
        loop {
            let end = chain.last().unwrap().ends().unwrap().1;
            let start = chain[0].ends().unwrap().0;
            if let Some(k) = open.iter().position(|s| s.ends().is_some_and(|(a, b)| dist(a, end) < tol || dist(b, end) < tol)) {
                let s = open.remove(k);
                chain.push(if dist(s.ends().unwrap().0, end) < tol { s } else { s.reversed() });
            } else if let Some(k) = open.iter().position(|s| s.ends().is_some_and(|(a, b)| dist(a, start) < tol || dist(b, start) < tol)) {
                let s = open.remove(k);
                chain.insert(0, if dist(s.ends().unwrap().1, start) < tol { s } else { s.reversed() });
            } else {
                break;
            }
        }
        out.push(chain);
    }
    out.extend(closed);
    Ok(out)
}

/// One step of building a part.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Feature {
    /// A drawing on a plane, for extrudes and revolves to use. Shapes are given directly as
    /// `entities`, or as constrained geometry: `points`, `curves` (lines, circles and arcs
    /// between points) and `constraints` (horizontal, tangent, distance, angle and so on),
    /// which the solver places before the regions are found. Both may be used together.
    Sketch {
        id: String,
        #[serde(default)]
        plane: Plane,
        #[serde(default)]
        entities: Vec<Entity>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        points: Vec<crate::solve::Point>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        curves: Vec<crate::solve::Curve>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        constraints: Vec<crate::solve::Constraint>,
        /// Curves drawn only to constrain others, by id: left out of the regions.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        construction: Vec<String>,
        #[serde(default)]
        suppressed: bool,
    },
    /// The sketch's regions pushed out along its normal.
    Extrude {
        id: String,
        sketch: String,
        #[serde(default)]
        distance: f64,
        #[serde(default)]
        extent: Extent,
        /// Begin this far along the normal from the sketch.
        #[serde(default)]
        start: f64,
        /// Which regions, by number from 0 in the order drawn; all when left out.
        #[serde(default)]
        regions: Option<Vec<usize>>,
        #[serde(default)]
        operation: Op,
        #[serde(default)]
        suppressed: bool,
    },
    /// The sketch's regions turned about an axis drawn as two points in the sketch.
    Revolve { id: String, sketch: String, axis: [[f64; 2]; 2], #[serde(default = "full_turn")] angle: f64, #[serde(default)] regions: Option<Vec<usize>>, #[serde(default)] operation: Op, #[serde(default)] suppressed: bool },
    /// Holes drilled into the part from a plane, against its normal.
    Hole {
        id: String,
        #[serde(default)]
        plane: Plane,
        at: Vec<[f64; 2]>,
        d: f64,
        /// Through the part when left out.
        #[serde(default)]
        depth: Option<f64>,
        #[serde(default)]
        counterbore: Option<Counterbore>,
        #[serde(default)]
        countersink: Option<Countersink>,
        /// A thread to tap or form in it, such as M3: recorded for the drawing and the
        /// bill of materials, not modelled.
        #[serde(default)]
        thread: Option<String>,
        #[serde(default)]
        suppressed: bool,
    },
    /// Round the chosen edges.
    Fillet { id: String, edges: Value, r: f64, #[serde(default)] suppressed: bool },
    /// Bevel the chosen edges.
    Chamfer { id: String, edges: Value, d: f64, #[serde(default)] suppressed: bool },
    /// Hollow the part to walls `thickness` thick, leaving the chosen faces open.
    Shell { id: String, #[serde(default)] open: Value, thickness: f64, #[serde(default)] suppressed: bool },
    Primitive { id: String, #[serde(flatten)] shape: Primitive, #[serde(default)] operation: Op, #[serde(default)] suppressed: bool },
    /// An involute gear: the spec is a [`crate`] gear spec (module, teeth, pressure angle and so on).
    Gear {
        id: String,
        gear: Value,
        thickness: f64,
        #[serde(default)]
        plane: Plane,
        #[serde(default)]
        at: [f64; 2],
        /// Turn about the plane's normal, degrees.
        #[serde(default)]
        angle: f64,
        #[serde(default)]
        operation: Op,
        #[serde(default)]
        suppressed: bool,
    },
    /// A straight gear rack.
    Rack { id: String, rack: Value, thickness: f64, #[serde(default)] plane: Plane, #[serde(default)] at: [f64; 2], #[serde(default)] angle: f64, #[serde(default)] operation: Op, #[serde(default)] suppressed: bool },
    /// Repeat earlier features (`features`), or the whole part when none are named.
    Pattern { id: String, #[serde(default)] features: Vec<String>, #[serde(default)] linear: Option<Linear>, #[serde(default)] circular: Option<Circular>, #[serde(default)] suppressed: bool },
    /// Mirror earlier features, or the whole part, across a plane through `origin` square to `normal`.
    Mirror { id: String, #[serde(default)] features: Vec<String>, #[serde(default)] origin: [f64; 3], normal: [f64; 3], #[serde(default)] suppressed: bool },
    /// Move or turn the whole part so far.
    Move { id: String, #[serde(default)] translate: [f64; 3], #[serde(default)] rotate: Option<Turn>, #[serde(default)] suppressed: bool },
    /// A sketch's profile carried along a path. The profile is drawn about its sketch's
    /// origin and stood square to the start of the path.
    Sweep { id: String, sketch: String, path: SweepPath, #[serde(default)] smooth: bool, #[serde(default)] regions: Option<Vec<usize>>, #[serde(default)] operation: Op, #[serde(default)] suppressed: bool },
    /// A solid through closed outlines on several sketches, in order: a transition from one
    /// shape to another.
    Loft { id: String, sections: Vec<String>, #[serde(default)] ruled: bool, #[serde(default)] operation: Op, #[serde(default)] suppressed: bool },
    /// A straight bevel gear ([`crate::drive::BevelSpec`]): its heel face on the plane, its
    /// axis along the plane's normal, the cone's apex on that side, one tooth along u turned
    /// by `angle`.
    BevelGear { id: String, bevel: Value, #[serde(default)] plane: Plane, #[serde(default)] at: [f64; 2], #[serde(default)] angle: f64, #[serde(default)] operation: Op, #[serde(default)] suppressed: bool },
    /// A worm ([`crate::drive::WormSpec`]): its axis along the plane's normal from `at`.
    Worm { id: String, worm: Value, #[serde(default)] plane: Plane, #[serde(default)] at: [f64; 2], #[serde(default)] angle: f64, #[serde(default)] operation: Op, #[serde(default)] suppressed: bool },
    /// The wheel a worm drives: a helical gear cut to the worm's module and lead angle.
    WormWheel { id: String, worm: Value, teeth: u32, thickness: f64, #[serde(default)] bore: f64, #[serde(default)] plane: Plane, #[serde(default)] at: [f64; 2], #[serde(default)] angle: f64, #[serde(default)] operation: Op, #[serde(default)] suppressed: bool },
    /// A timing or flat pulley ([`crate::drive::PulleySpec`]), with flanges when asked.
    Pulley { id: String, pulley: Value, #[serde(default)] plane: Plane, #[serde(default)] at: [f64; 2], #[serde(default)] angle: f64, #[serde(default)] operation: Op, #[serde(default)] suppressed: bool },
    /// A sheet-metal part ([`crate::sheet::SheetSpec`]): a flat base from an outline, flanges
    /// folded along its edges, holes. Its base lies on the plane, its top face toward the normal.
    Sheet { id: String, sheet: Value, #[serde(default)] plane: Plane, #[serde(default)] at: [f64; 2], #[serde(default)] angle: f64, #[serde(default)] operation: Op, #[serde(default)] suppressed: bool },
    /// A belt round two pulleys: the first centred on `at`, the second `center_distance` along
    /// u (turned by `angle`).
    Belt { id: String, a: Value, b: Value, center_distance: f64, #[serde(default)] thickness: Option<f64>, #[serde(default)] plane: Plane, #[serde(default)] at: [f64; 2], #[serde(default)] angle: f64, #[serde(default)] operation: Op, #[serde(default)] suppressed: bool },
}

impl Feature {
    pub fn id(&self) -> &str {
        match self {
            Feature::Sketch { id, .. }
            | Feature::Extrude { id, .. }
            | Feature::Revolve { id, .. }
            | Feature::Hole { id, .. }
            | Feature::Fillet { id, .. }
            | Feature::Chamfer { id, .. }
            | Feature::Shell { id, .. }
            | Feature::Primitive { id, .. }
            | Feature::Gear { id, .. }
            | Feature::Rack { id, .. }
            | Feature::Pattern { id, .. }
            | Feature::Mirror { id, .. }
            | Feature::Move { id, .. }
            | Feature::Sweep { id, .. }
            | Feature::Loft { id, .. }
            | Feature::BevelGear { id, .. }
            | Feature::Worm { id, .. }
            | Feature::WormWheel { id, .. }
            | Feature::Pulley { id, .. }
            | Feature::Belt { id, .. }
            | Feature::Sheet { id, .. } => id,
        }
    }

    pub fn suppressed(&self) -> bool {
        match self {
            Feature::Sketch { suppressed, .. }
            | Feature::Extrude { suppressed, .. }
            | Feature::Revolve { suppressed, .. }
            | Feature::Hole { suppressed, .. }
            | Feature::Fillet { suppressed, .. }
            | Feature::Chamfer { suppressed, .. }
            | Feature::Shell { suppressed, .. }
            | Feature::Primitive { suppressed, .. }
            | Feature::Gear { suppressed, .. }
            | Feature::Rack { suppressed, .. }
            | Feature::Pattern { suppressed, .. }
            | Feature::Mirror { suppressed, .. }
            | Feature::Move { suppressed, .. }
            | Feature::Sweep { suppressed, .. }
            | Feature::Loft { suppressed, .. }
            | Feature::BevelGear { suppressed, .. }
            | Feature::Worm { suppressed, .. }
            | Feature::WormWheel { suppressed, .. }
            | Feature::Pulley { suppressed, .. }
            | Feature::Belt { suppressed, .. }
            | Feature::Sheet { suppressed, .. } => *suppressed,
        }
    }

    /// The short word for what it does, for lists and history.
    pub fn kind(&self) -> &'static str {
        match self {
            Feature::Sketch { .. } => "sketch",
            Feature::Extrude { .. } => "extrude",
            Feature::Revolve { .. } => "revolve",
            Feature::Hole { .. } => "hole",
            Feature::Fillet { .. } => "fillet",
            Feature::Chamfer { .. } => "chamfer",
            Feature::Shell { .. } => "shell",
            Feature::Primitive { .. } => "primitive",
            Feature::Gear { .. } => "gear",
            Feature::Rack { .. } => "rack",
            Feature::Pattern { .. } => "pattern",
            Feature::Mirror { .. } => "mirror",
            Feature::Move { .. } => "move",
            Feature::Sweep { .. } => "sweep",
            Feature::Loft { .. } => "loft",
            Feature::BevelGear { .. } => "bevel_gear",
            Feature::Worm { .. } => "worm",
            Feature::WormWheel { .. } => "worm_wheel",
            Feature::Pulley { .. } => "pulley",
            Feature::Belt { .. } => "belt",
            Feature::Sheet { .. } => "sheet",
        }
    }
}

/// A part's features with every expression worked out.
pub fn resolve_part(part: &PartDoc, env: &Env) -> Result<Vec<Feature>, String> {
    part.features
        .iter()
        .enumerate()
        .map(|(i, raw)| {
            let label = raw.get("id").and_then(Value::as_str).map(|s| format!("{} feature `{s}`", part.id)).unwrap_or_else(|| format!("{} feature {}", part.id, i + 1));
            let v = expr::resolve(raw, env, &label)?;
            serde_json::from_value::<Feature>(v).map_err(|e| format!("{label}: {e}"))
        })
        .collect()
}

/// Whether a sketch is used only as a sweep's path, so it may be open.
fn only_a_path(features: &[Feature], id: &str) -> bool {
    let mut as_path = false;
    for g in features {
        match g {
            Feature::Sweep { sketch, path, .. } => {
                if sketch == id {
                    return false;
                }
                if let SweepPath::Sketch { sketch: p } = path
                    && p == id
                {
                    as_path = true;
                }
            }
            Feature::Extrude { sketch, .. } | Feature::Revolve { sketch, .. } if sketch == id => return false,
            Feature::Loft { sections, .. } if sections.iter().any(|s| s == id) => return false,
            _ => {}
        }
    }
    as_path
}

/// Mistakes that do not need the geometry to find: ids used twice, references to features
/// that come later or do not exist, sketches that have no closed shape. Each is a sentence.
pub fn check(features: &[Feature]) -> Vec<String> {
    let mut out = Vec::new();
    let mut before: Vec<&Feature> = Vec::new();
    for f in features {
        if !crate::ident(f.id()) {
            out.push(format!("`{}` cannot be a feature id: use letters, digits, _ and -", f.id()));
        }
        if before.iter().any(|b| b.id() == f.id()) {
            out.push(format!("two features are called `{}`", f.id()));
        }
        let sketch = |name: &str| before.iter().find(|b| b.id() == name).map(|b| matches!(b, Feature::Sketch { .. }));
        // A sketch used only as a sweep's path may be open.
        let path_only = |id: &str| only_a_path(features, id);
        match f {
            Feature::Sketch { .. } => match sketch_entities(f) {
                Err(e) => out.push(format!("sketch `{}`: {e}", f.id())),
                Ok((entities, _)) => {
                    if !path_only(f.id())
                        && let Err(e) = profiles(&entities)
                    {
                        out.push(format!("sketch `{}`: {e}", f.id()));
                    }
                }
            },
            Feature::Sweep { sketch: s, path, .. } => {
                for name in std::iter::once(s).chain(match path {
                    SweepPath::Sketch { sketch } => Some(sketch),
                    _ => None,
                }) {
                    match sketch(name) {
                        None => out.push(format!("`{}` uses sketch `{name}`, which does not come before it", f.id())),
                        Some(false) => out.push(format!("`{}` uses `{name}`, which is not a sketch", f.id())),
                        Some(true) => {}
                    }
                }
            }
            Feature::Loft { sections, .. } => {
                if sections.len() < 2 {
                    out.push(format!("loft `{}` needs at least two sections", f.id()));
                }
                for name in sections {
                    match sketch(name) {
                        None => out.push(format!("`{}` uses sketch `{name}`, which does not come before it", f.id())),
                        Some(false) => out.push(format!("`{}` uses `{name}`, which is not a sketch", f.id())),
                        Some(true) => {}
                    }
                }
            }
            Feature::Extrude { sketch: s, .. } | Feature::Revolve { sketch: s, .. } => match sketch(s) {
                None => out.push(format!("`{}` uses sketch `{s}`, which does not come before it", f.id())),
                Some(false) => out.push(format!("`{}` uses `{s}`, which is not a sketch", f.id())),
                Some(true) => {}
            },
            Feature::Pattern { features: list, linear, circular, .. } => {
                if linear.is_none() == circular.is_none() {
                    out.push(format!("pattern `{}` needs either `linear` or `circular`", f.id()));
                }
                for n in list.iter().filter(|n| !before.iter().any(|b| b.id() == n.as_str())) {
                    out.push(format!("pattern `{}` repeats `{n}`, which does not come before it", f.id()));
                }
            }
            Feature::Mirror { features: list, .. } => {
                for n in list.iter().filter(|n| !before.iter().any(|b| b.id() == n.as_str())) {
                    out.push(format!("mirror `{}` mirrors `{n}`, which does not come before it", f.id()));
                }
            }
            _ => {}
        }
        before.push(f);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn closed_shapes_and_chains_become_regions_with_holes() {
        let e: Vec<Entity> = serde_json::from_value(json!([
            {"type": "rect", "w": 40, "h": 30, "r": 3},
            {"type": "circle", "c": [-10, 0], "d": 6},
            {"type": "line", "a": [5, -5], "b": [15, -5]},
            {"type": "line", "a": [15, 5], "b": [15, -5]},
            {"type": "arc3", "a": [15, 5], "m": [10, 10], "b": [5, 5]},
            {"type": "line", "a": [5, 5], "b": [5, -5]},
            {"type": "circle", "c": [60, 0], "d": 10},
            {"type": "line", "a": [-100, 0], "b": [100, 0], "construction": true},
        ]))
        .unwrap();
        let r = profiles(&e).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].holes.len(), 2);
        assert!(r[1].holes.is_empty());
        let outer = polygon(&r[0].outer);
        assert!((area(&outer).abs() - (40.0 * 30.0 - (4.0 - std::f64::consts::PI) * 9.0)).abs() < 1.0);
    }

    #[test]
    fn an_open_sketch_says_where() {
        let e: Vec<Entity> = serde_json::from_value(json!([{"type": "line", "a": [0, 0], "b": [10, 0]}, {"type": "line", "a": [10, 0], "b": [10, 7]}])).unwrap();
        let err = profiles(&e).unwrap_err();
        assert!(err.contains("open end at (10.000, 7.000)") || err.contains("open end at (0.000, 0.000)"), "{err}");
    }

    #[test]
    fn planes_have_right_handed_frames() {
        for name in ["xy", "xz", "yz", "-xy", "-xz", "-yz"] {
            let f = Plane::Named(name.into()).frame().unwrap();
            assert_eq!(cross(f.u, f.v), f.n, "{name}");
        }
        let f = Plane::Offset { plane: "xy".into(), offset: 5.0 }.frame().unwrap();
        assert_eq!(f.o, [0.0, 0.0, 5.0]);
        let f = Plane::Frame { origin: [1.0, 2.0, 3.0], normal: [0.0, 0.0, -2.0], x: Some([1.0, 1.0, 0.0]) }.frame().unwrap();
        assert!((dot(f.u, [1.0, 1.0, 0.0]) - std::f64::consts::SQRT_2).abs() < 1e-12);
        assert_eq!(cross(f.u, f.v).map(|x| (x * 1e9).round()), f.n.map(|x| (x * 1e9).round()));
    }

    #[test]
    fn features_read_with_expressions_and_mistakes_are_named() {
        let part = PartDoc {
            id: "plate".into(),
            name: "Plate".into(),
            material: "PLA".into(),
            color: String::new(),
            process: String::new(),
            why: String::new(),
            features: vec![
                json!({"type": "sketch", "id": "s1", "entities": [{"type": "rect", "w": "=width", "h": 20}]}),
                json!({"type": "extrude", "id": "e1", "sketch": "s1", "distance": "=thick"}),
                json!({"type": "extrude", "id": "e2", "sketch": "s9", "distance": 1}),
                json!({"type": "hole", "id": "h1", "plane": {"plane": "xy", "offset": "=thick"}, "at": [[0, 0]], "d": 3.2, "counterbore": {"d": 6, "depth": 2}}),
                json!({"type": "fillet", "id": "f1", "edges": "|z", "r": 2}),
            ],
        };
        let env: Env = [("width".to_string(), 50.0), ("thick".to_string(), 4.0)].into();
        let f = resolve_part(&part, &env).unwrap();
        assert!(matches!(&f[1], Feature::Extrude { distance, .. } if *distance == 4.0));
        assert!(matches!(&f[3], Feature::Hole { plane: Plane::Offset { offset, .. }, .. } if *offset == 4.0));
        let problems = check(&f);
        assert_eq!(problems, ["`e2` uses sketch `s9`, which does not come before it"]);
        let bad = PartDoc { features: vec![json!({"type": "extrude", "id": "x", "sketch": "s1", "distance": "=nope"})], ..part };
        assert!(resolve_part(&bad, &env).unwrap_err().contains("plate feature `x`.distance: there is no parameter `nope`"));
    }
}
