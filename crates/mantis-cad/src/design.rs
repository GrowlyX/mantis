//! Building a design's parts: each feature tree carried out on the geometry kernel.
//!
//! A part is built feature by feature into one solid. A feature that fails stops the
//! build there: the part keeps what it was before that feature, and the error names the
//! feature, as a CAD timeline does. Each feature's tool solids are kept, so a pattern or a
//! mirror can repeat earlier features rather than only whole bodies.

use crate::kernel::{self, Kernel};
use mantis_design::feature::{self, Entity, Extent, Feature, Frame, Op, Plane, Primitive, Region, Seg, cross, dot, unit};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// One part to build: its features with every expression already worked out.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PartJob {
    pub id: String,
    pub features: Vec<Feature>,
}

/// Where a build stopped, and why.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FeatureError {
    pub feature: String,
    pub message: String,
}

type Res<T> = Result<T, String>;

struct Build<'k> {
    k: &'k mut Kernel,
    body: Option<u64>,
    sketches: BTreeMap<String, (Frame, Vec<Entity>)>,
    /// How each constrained sketch solved.
    states: BTreeMap<String, feature::SketchState>,
    /// What each feature added or removed, so later features can repeat it.
    tools: BTreeMap<String, Vec<(u64, Op)>>,
}

fn id(v: Value) -> Res<u64> {
    v.as_u64().ok_or_else(|| "the kernel gave no solid".to_string())
}

impl Build<'_> {
    fn call(&mut self, op: &str, a: Value) -> Res<Value> {
        self.k.call(op, &a)
    }

    /// The solid a feature made, combined into the part.
    fn apply(&mut self, tool: u64, op: Op) -> Res<()> {
        self.body = Some(match (self.body, op) {
            (_, Op::New) | (None, Op::Join) => tool,
            (None, Op::Cut | Op::Intersect) => return Err("there is no solid yet to cut from; begin the part with a feature that adds material".into()),
            (Some(b), Op::Join) => id(self.call("boolean", json!({"op": "union", "a": b, "b": [tool]}))?)?,
            (Some(b), Op::Cut) => id(self.call("boolean", json!({"op": "cut", "a": b, "b": [tool]}))?)?,
            (Some(b), Op::Intersect) => id(self.call("boolean", json!({"op": "intersect", "a": b, "b": [tool]}))?)?,
        });
        Ok(())
    }

    /// How far a tool must reach to pass right through the part from anywhere near it.
    fn reach(&mut self, from: [f64; 3]) -> f64 {
        let Some(b) = self.body else { return 1000.0 };
        let Ok(v) = self.call("bounds", json!({"id": b})) else { return 1000.0 };
        let (lo, hi) = (v["min"].as_array().cloned().unwrap_or_default(), v["max"].as_array().cloned().unwrap_or_default());
        let g = |a: &Vec<Value>, k: usize| a.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        let far = (0..3).map(|k| (g(&hi, k) - from[k]).abs().max((g(&lo, k) - from[k]).abs())).map(|d| d * d).sum::<f64>().sqrt();
        far * 2.0 + 10.0
    }

    fn union(&mut self, solids: Vec<u64>) -> Res<u64> {
        match solids.split_first() {
            None => Err("nothing to combine".into()),
            Some((first, [])) => Ok(*first),
            Some((first, rest)) => id(self.call("boolean", json!({"op": "union", "a": first, "b": rest}))?),
        }
    }

    /// The loops of a region in 3D, outline first.
    fn loops(f: &Frame, r: &Region) -> Value {
        Value::Array(std::iter::once(&r.outer).chain(&r.holes).map(|l| Value::Array(l.iter().map(|s| s.on(f)).collect())).collect())
    }

    fn extrude_regions(&mut self, f: &Frame, regions: &[Region], start: f64, length: f64) -> Res<u64> {
        let moved = Frame { o: f.up([0.0, 0.0], start), ..*f };
        let mut made = Vec::new();
        for r in regions {
            made.push(id(self.call("extrude", json!({"loops": Self::loops(&moved, r), "dir": f.n.map(|x| x * length)}))?)?);
        }
        self.union(made)
    }

    fn feature(&mut self, ft: &Feature) -> Res<()> {
        let mut made: Vec<(u64, Op)> = Vec::new();
        match ft {
            Feature::Sketch { id, plane, .. } => {
                let (entities, state) = feature::sketch_entities(ft)?;
                if let Some(state) = state {
                    self.states.insert(id.clone(), state);
                }
                self.sketches.insert(id.clone(), (plane.frame()?, entities));
            }
            Feature::Extrude { sketch, distance, extent, start, regions, operation, .. } => {
                let (f, all) = self.regions(sketch)?;
                let chosen = pick(&all, regions)?;
                let (s, len) = match extent {
                    Extent::Distance if distance.abs() < 1e-9 => return Err("an extrude needs a distance that is not zero".into()),
                    Extent::Distance => (*start, *distance),
                    Extent::Symmetric => (start - distance.abs() / 2.0, distance.abs()),
                    Extent::Through => {
                        let r = self.reach(f.o);
                        (-r, 2.0 * r)
                    }
                };
                let tool = self.extrude_regions(&f, &chosen, s, len)?;
                made.push((tool, *operation));
            }
            Feature::Revolve { sketch, axis, angle, regions, operation, .. } => {
                let (f, all) = self.regions(sketch)?;
                let chosen = pick(&all, regions)?;
                let (p0, p1) = (f.at(axis[0]), f.at(axis[1]));
                let dir = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
                unit(dir).ok_or("a revolve's axis needs two different points")?;
                let mut parts = Vec::new();
                for r in &chosen {
                    parts.push(id(self.call("revolve", json!({"loops": Self::loops(&f, r), "origin": p0, "axis": dir, "angle": angle.to_radians()}))?)?);
                }
                made.push((self.union(parts)?, *operation));
            }
            Feature::Hole { plane, at, d, depth, counterbore, countersink, .. } => {
                if *d <= 0.0 || at.is_empty() {
                    return Err("a hole needs a diameter above zero and at least one position".into());
                }
                let f = plane.frame()?;
                let mut holes = Vec::new();
                for p in at {
                    let deep = depth.unwrap_or_else(|| self.reach(f.at(*p)));
                    // Built standing on z = 0 going down, then laid onto the plane. A little
                    // above the plane too, so the cut never ends exactly on a face.
                    let lift = 0.02;
                    let mut bits = vec![self.cylinder(d / 2.0, None, -deep, deep + lift)?];
                    if let Some(cb) = counterbore {
                        if cb.d <= *d {
                            return Err(format!("a counterbore must be wider than its hole ({} mm), got {}", d, cb.d));
                        }
                        bits.push(self.cylinder(cb.d / 2.0, None, -cb.depth, cb.depth + lift)?);
                    }
                    if let Some(cs) = countersink {
                        if cs.d <= *d || cs.angle <= 0.0 || cs.angle >= 180.0 {
                            return Err("a countersink must be wider than its hole, with an angle between 0 and 180 degrees".into());
                        }
                        let h = (cs.d - d) / 2.0 / (cs.angle / 2.0).to_radians().tan();
                        bits.push(self.cylinder(d / 2.0, Some(cs.d / 2.0 + lift), -h, h + lift)?);
                    }
                    let one = self.union(bits)?;
                    holes.push(self.place(one, f.at(*p), f.n.map(|x| x))?);
                }
                made.push((self.union(holes)?, Op::Cut));
            }
            Feature::Fillet { edges, r, .. } | Feature::Chamfer { edges, d: r, .. } => {
                let b = self.body.ok_or("there is no solid yet to round")?;
                let list = self.call("edges", json!({"id": b}))?;
                let bounds = self.call("bounds", json!({"id": b}))?;
                let picked = select_edges(list.as_array().map(Vec::as_slice).unwrap_or(&[]), edges, &bounds)?;
                if picked.is_empty() {
                    return Err(format!("no edge matches {edges}; the part has {} edges", list.as_array().map_or(0, Vec::len)));
                }
                let (op, key) = if matches!(ft, Feature::Fillet { .. }) { ("fillet", "r") } else { ("chamfer", "d") };
                self.body = Some(id(self.call(op, json!({"id": b, key: r, "edges": picked}))?)?);
            }
            Feature::Shell { open, thickness, .. } => {
                let b = self.body.ok_or("there is no solid yet to hollow")?;
                let list = self.call("faces", json!({"id": b}))?;
                let bounds = self.call("bounds", json!({"id": b}))?;
                let picked = if open.is_null() { Vec::new() } else { select_faces(list.as_array().map(Vec::as_slice).unwrap_or(&[]), open, &bounds)? };
                self.body = Some(id(self.call("shell", json!({"id": b, "t": thickness, "faces": picked}))?)?);
            }
            Feature::Primitive { shape, operation, .. } => {
                let tool = match shape {
                    Primitive::Box { min, max } => id(self.call("box", json!({"min": min, "max": max}))?)?,
                    Primitive::Cylinder { d, h, at, axis, d2 } => {
                        let c = self.cylinder(d / 2.0, d2.map(|x| x / 2.0), 0.0, *h)?;
                        let up = unit(*axis).ok_or("a cylinder's axis cannot be zero")?;
                        self.place(c, *at, up.map(|x| -x))?
                    }
                    Primitive::Sphere { d, at } => {
                        let s = id(self.call("sphere", json!({"r": d / 2.0}))?)?;
                        id(self.call("transform", json!({"id": s, "kind": "translate", "v": at}))?)?
                    }
                };
                made.push((tool, *operation));
            }
            Feature::Gear { gear, thickness, plane, at, angle, operation, .. } => {
                let spec: mantis_design::gear::GearSpec = serde_json::from_value(gear.clone()).map_err(|e| format!("gear: {e}"))?;
                let outline = mantis_design::gear::gear_outline(&spec)?;
                let helix = if spec.internal { -spec.helix_angle } else { spec.helix_angle };
                // A helical gear's teeth twist as they rise: the pitch circle turns by
                // thickness × tan(helix) of its length over the gear's width.
                let twist = (thickness * helix.to_radians().tan() / (mantis_design::gear::pitch_diameter(&spec) / 2.0)).to_degrees();
                let tool = self.toothed(&outline, plane, *at, *angle, *thickness, twist)?;
                made.push((tool, *operation));
            }
            Feature::Rack { rack, thickness, plane, at, angle, operation, .. } => {
                let spec: mantis_design::gear::RackSpec = serde_json::from_value(rack.clone()).map_err(|e| format!("rack: {e}"))?;
                let outline = mantis_design::gear::rack_outline(&spec)?;
                let tool = self.toothed(&outline, plane, *at, *angle, *thickness, 0.0)?;
                made.push((tool, *operation));
            }
            Feature::Pattern { features: names, linear, circular, .. } => {
                let copies: Vec<Value> = match (linear, circular) {
                    (Some(l), None) => {
                        let d = unit(l.direction).ok_or("a linear pattern needs a direction")?;
                        (1..l.count.max(1)).map(|i| json!({"kind": "translate", "v": d.map(|x| x * l.spacing * i as f64)})).collect()
                    }
                    (None, Some(c)) => {
                        unit(c.axis).ok_or("a circular pattern needs an axis")?;
                        let n = c.count.max(1);
                        // A full turn spreads the copies evenly; a part turn puts the last at the end.
                        let step = if (c.angle.abs() - 360.0).abs() < 1e-9 { c.angle / n as f64 } else { c.angle / (n.saturating_sub(1).max(1)) as f64 };
                        (1..n).map(|i| json!({"kind": "rotate", "origin": c.origin, "axis": c.axis, "angle": (step * i as f64).to_radians()})).collect()
                    }
                    _ => return Err("a pattern needs either `linear` or `circular`".into()),
                };
                made = self.repeat(names, &copies)?;
            }
            Feature::Mirror { features: names, origin, normal, .. } => {
                unit(*normal).ok_or("a mirror needs a normal that is not zero")?;
                made = self.repeat(names, &[json!({"kind": "mirror", "origin": origin, "normal": normal})])?;
            }
            Feature::Sweep { sketch, path, smooth, regions, operation, .. } => {
                let (_, all) = self.regions(sketch)?;
                let chosen = pick(&all, regions)?;
                let mut segments = Value::Null;
                let (pts, smooth) = match path {
                    feature::SweepPath::Points { points } => (points.clone(), *smooth),
                    feature::SweepPath::Helix { helix } => {
                        if helix.radius <= 0.0 || helix.pitch <= 0.0 || helix.turns <= 0.0 {
                            return Err("a helix needs a radius, pitch and number of turns above zero".into());
                        }
                        (helix.points(36), true)
                    }
                    feature::SweepPath::Sketch { sketch: p } => {
                        let (f, entities) = self.sketches.get(p).cloned().ok_or_else(|| format!("there is no sketch `{p}` before this"))?;
                        let chains = feature::chains(&entities)?;
                        if chains.len() != 1 {
                            return Err(format!("sketch `{p}` has {} separate paths; a sweep follows one", chains.len()));
                        }
                        segments = Value::Array(chains[0].iter().map(|s| s.on(&f)).collect());
                        (feature::path_points(&chains[0], &f), *smooth)
                    }
                };
                if pts.len() < 2 {
                    return Err("a sweep's path needs at least two points".into());
                }
                // The profile is drawn about its sketch's origin, in the sketch's own coordinates.
                let flat = Frame { o: [0.0; 3], u: [1.0, 0.0, 0.0], v: [0.0, 1.0, 0.0], n: [0.0, 0.0, 1.0] };
                let mut made = Vec::new();
                // The kernel sweeps one closed outline at a time: sweep the region's outline,
                // then each hole, and cut the holes away (a tube from a ring).
                let sweep_loop = |b: &mut Self, l: &feature::Loop| -> Res<u64> { id(b.call("sweep", json!({"loops": [l.iter().map(|s| s.on(&flat)).collect::<Vec<_>>()], "path": pts, "smooth": smooth, "segments": segments}))?) };
                for r in &chosen {
                    let mut solid = sweep_loop(self, &r.outer)?;
                    for h in &r.holes {
                        let hole = sweep_loop(self, h)?;
                        solid = id(self.call("boolean", json!({"op": "cut", "a": solid, "b": [hole]}))?)?;
                    }
                    made.push(solid);
                }
                let tool = self.union(made)?;
                return self.finish(ft, vec![(tool, *operation)]);
            }
            Feature::Loft { sections, ruled, operation, .. } => {
                let mut loops = Vec::new();
                for name in sections {
                    let (f, all) = self.regions(name)?;
                    let [r] = all.as_slice() else { return Err(format!("loft section `{name}` must be one closed outline, and has {} regions", all.len())) };
                    if !r.holes.is_empty() {
                        return Err(format!("loft section `{name}` has a hole; loft the outline, then cut the hole"));
                    }
                    loops.push(Value::Array(r.outer.iter().map(|s| s.on(&f)).collect()));
                }
                let tool = id(self.call("loft", json!({"sections": loops, "ruled": ruled}))?)?;
                return self.finish(ft, vec![(tool, *operation)]);
            }
            Feature::BevelGear { bevel, plane, at, angle, operation, .. } => {
                let spec: mantis_design::drive::BevelSpec = serde_json::from_value(bevel.clone()).map_err(|e| format!("bevel gear: {e}"))?;
                let g = mantis_design::drive::bevel(&spec)?;
                let f = turned_frame(plane, *at, *angle)?;
                let sections: Vec<Value> = g.sections.iter().map(|ring| Value::Array(polyline(&ring.iter().map(|p| f.up([p[0], p[1]], p[2])).collect::<Vec<_>>()))).collect();
                let mut tool = id(self.call("loft", json!({"sections": sections, "ruled": true}))?)?;
                if g.bore > 0.0 {
                    let hole = self.extrude_regions(&f, &[Region { outer: vec![Seg::Circle { c: [0.0, 0.0], r: g.bore / 2.0 }], holes: vec![] }], -1.0, g.apex_height + 2.0)?;
                    tool = id(self.call("boolean", json!({"op": "cut", "a": tool, "b": [hole]}))?)?;
                }
                return self.finish(ft, vec![(tool, *operation)]);
            }
            Feature::Worm { worm, plane, at, angle, operation, .. } => {
                let spec: mantis_design::drive::WormSpec = serde_json::from_value(worm.clone()).map_err(|e| format!("worm: {e}"))?;
                let g = mantis_design::drive::worm(&spec)?;
                let rings = mantis_design::drive::worm_rings(&spec)?;
                let f = turned_frame(plane, *at, *angle)?;
                // A ruled loft through the worm's cross-sections, threads and core together.
                let sections: Vec<Value> = rings.iter().map(|ring| Value::Array(polyline(&ring.iter().map(|p| f.up([p[0], p[1]], p[2])).collect::<Vec<_>>()))).collect();
                let mut tool = id(self.call("loft", json!({"sections": sections, "ruled": true}))?)?;
                if g.bore > 0.0 {
                    let hole = self.extrude_regions(&f, &[Region { outer: vec![Seg::Circle { c: [0.0, 0.0], r: g.bore / 2.0 }], holes: vec![] }], -1.0, g.length + 2.0)?;
                    tool = id(self.call("boolean", json!({"op": "cut", "a": tool, "b": [hole]}))?)?;
                }
                return self.finish(ft, vec![(tool, *operation)]);
            }
            Feature::WormWheel { worm, teeth, thickness, bore, plane, at, angle, operation, .. } => {
                let spec: mantis_design::drive::WormSpec = serde_json::from_value(worm.clone()).map_err(|e| format!("worm: {e}"))?;
                let mut gear = mantis_design::drive::worm_wheel(&spec, *teeth, *thickness)?;
                gear.bore = *bore;
                let outline = mantis_design::gear::gear_outline(&gear)?;
                let twist = (thickness * gear.helix_angle.to_radians().tan() / (mantis_design::gear::pitch_diameter(&gear) / 2.0)).to_degrees();
                // Centred on the plane, as the worm's mesh puts the wheel's middle on the worm's axis.
                let shifted = Plane::Frame { origin: plane.frame()?.up([0.0, 0.0], -thickness / 2.0), normal: plane.frame()?.n, x: Some(plane.frame()?.u) };
                let tool = self.toothed(&outline, &shifted, *at, *angle, *thickness, twist)?;
                return self.finish(ft, vec![(tool, *operation)]);
            }
            Feature::Pulley { pulley, plane, at, angle, operation, .. } => {
                let spec: mantis_design::drive::PulleySpec = serde_json::from_value(pulley.clone()).map_err(|e| format!("pulley: {e}"))?;
                let outline = mantis_design::drive::pulley_outline(&spec)?;
                let width = spec.belt_width.max(1.0) + 1.0;
                let f = plane.frame()?;
                let mut parts = Vec::new();
                let flange = if spec.flanges { 1.0 } else { 0.0 };
                let raised = Plane::Frame { origin: f.up([0.0, 0.0], flange), normal: f.n, x: Some(f.u) };
                parts.push(self.toothed(&outline, &raised, *at, *angle, width, 0.0)?);
                if spec.flanges {
                    let d = mantis_design::drive::flange_diameter(&spec);
                    let mut disc = vec![Seg::Circle { c: *at, r: d / 2.0 }];
                    let hole = if spec.bore > 0.0 { vec![vec![Seg::Circle { c: *at, r: spec.bore / 2.0 }]] } else { vec![] };
                    let r = Region { outer: std::mem::take(&mut disc), holes: hole };
                    parts.push(self.extrude_regions(&f, std::slice::from_ref(&r), 0.0, flange)?);
                    parts.push(self.extrude_regions(&f, &[r], flange + width, flange)?);
                }
                let tool = self.union(parts)?;
                return self.finish(ft, vec![(tool, *operation)]);
            }
            Feature::Belt { a, b, center_distance, thickness, plane, at, angle, operation, .. } => {
                let (pa, pb): (mantis_design::drive::PulleySpec, mantis_design::drive::PulleySpec) = (serde_json::from_value(a.clone()).map_err(|e| format!("belt: {e}"))?, serde_json::from_value(b.clone()).map_err(|e| format!("belt: {e}"))?);
                let belt = mantis_design::drive::belt_for_distance(&pa, &pb, *center_distance)?;
                let t = thickness.unwrap_or(if pa.profile.starts_with("GT2") { 1.38 } else { 1.0 });
                // The pitch line runs inside the belt's back, 0.254 mm out from the pulleys' tooth
                // tips (GT2). The band is drawn from just clear of the tips out to the belt's back;
                // its teeth sit in the pulleys' grooves and are left out.
                let (s, c) = angle.to_radians().sin_cos();
                let place = |p: [f64; 2]| [at[0] + p[0] * c - p[1] * s, at[1] + p[0] * s + p[1] * c];
                let n = belt.path.len();
                let offset = |d: f64| -> Vec<[f64; 2]> {
                    (0..n)
                        .map(|i| {
                            let (p, q, r) = (belt.path[(i + n - 1) % n], belt.path[i], belt.path[(i + 1) % n]);
                            let (tx, ty) = (r[0] - p[0], r[1] - p[1]);
                            let l = (tx * tx + ty * ty).sqrt().max(1e-12);
                            // The path runs anticlockwise, so outward is to the right of it.
                            place([q[0] + ty / l * d, q[1] - tx / l * d])
                        })
                        .collect()
                };
                let outer = offset(t - 0.254);
                let inner: Vec<[f64; 2]> = offset(-0.2).into_iter().rev().collect();
                let ring = |pts: Vec<[f64; 2]>| -> feature::Loop { (0..pts.len()).map(|i| Seg::Line { a: pts[i], b: pts[(i + 1) % pts.len()] }).collect() };
                let f = plane.frame()?;
                let width = pa.belt_width.max(1.0);
                let flange = if pa.flanges { 1.0 } else { 0.0 };
                let tool = self.extrude_regions(&f, &[Region { outer: ring(outer), holes: vec![ring(inner)] }], flange + 0.5, width)?;
                return self.finish(ft, vec![(tool, *operation)]);
            }
            Feature::Sheet { sheet, plane, at, angle, operation, .. } => {
                let spec: mantis_design::sheet::SheetSpec = serde_json::from_value(sheet.clone()).map_err(|e| format!("sheet: {e}"))?;
                let folded = mantis_design::sheet::fold(&spec)?;
                let f = turned_frame(plane, *at, *angle)?;
                let place = |p: [f64; 3]| f.up([p[0], p[1]], p[2]);
                let dir = |d: [f64; 3]| [0, 1, 2].map(|k| f.u[k] * d[0] + f.v[k] * d[1] + f.n[k] * d[2]);
                let make = |b: &mut Self, s: &mantis_design::sheet::Solid| -> Res<u64> {
                    match s {
                        mantis_design::sheet::Solid::Prism { outline, dir: d } => {
                            let pts: Vec<[f64; 3]> = outline.iter().map(|p| place(*p)).collect();
                            id(b.call("extrude", json!({"loops": [polyline(&pts)], "dir": dir(*d)}))?)
                        }
                        mantis_design::sheet::Solid::Revolve { outline, origin, axis, angle } => {
                            let pts: Vec<[f64; 3]> = outline.iter().map(|p| place(*p)).collect();
                            id(b.call("revolve", json!({"loops": [polyline(&pts)], "origin": place(*origin), "axis": dir(*axis), "angle": angle.to_radians()}))?)
                        }
                    }
                };
                let mut pieces = Vec::new();
                for s in &folded.solids {
                    pieces.push(make(self, s)?);
                }
                let mut tool = self.union(pieces)?;
                let mut cutters = Vec::new();
                for s in &folded.cuts {
                    cutters.push(make(self, s)?);
                }
                if !cutters.is_empty() {
                    tool = id(self.call("boolean", json!({"op": "cut", "a": tool, "b": cutters}))?)?;
                }
                return self.finish(ft, vec![(tool, *operation)]);
            }
            Feature::Move { translate, rotate, .. } => {
                let mut b = self.body.ok_or("there is no solid yet to move")?;
                if let Some(t) = rotate {
                    b = id(self.call("transform", json!({"id": b, "kind": "rotate", "origin": t.origin, "axis": t.axis, "angle": t.angle.to_radians()}))?)?;
                }
                if translate.iter().any(|x| x.abs() > 0.0) {
                    b = id(self.call("transform", json!({"id": b, "kind": "translate", "v": translate}))?)?;
                }
                self.body = Some(b);
            }
        }
        self.finish(ft, made)
    }

    /// Combine what a feature made into the part, and keep it for patterns and mirrors.
    fn finish(&mut self, ft: &Feature, made: Vec<(u64, Op)>) -> Res<()> {
        for (tool, op) in &made {
            self.apply(*tool, *op)?;
        }
        self.tools.insert(ft.id().to_string(), made);
        Ok(())
    }

    /// A sketch's closed regions, and its plane.
    fn regions(&self, sketch: &str) -> Res<(Frame, Vec<Region>)> {
        let (f, entities) = self.sketches.get(sketch).ok_or_else(|| format!("there is no sketch `{sketch}` before this"))?;
        Ok((*f, feature::profiles(entities)?))
    }

    /// Copies of earlier features' tools, each moved one way, applied as those features
    /// were. With no features named, copies of the whole part are joined to it.
    fn repeat(&mut self, names: &[String], moves: &[Value]) -> Res<Vec<(u64, Op)>> {
        let sources: Vec<(u64, Op)> = if names.is_empty() {
            vec![(self.body.ok_or("there is no solid yet to repeat")?, Op::Join)]
        } else {
            let mut list = Vec::new();
            for n in names {
                let t = self.tools.get(n).ok_or_else(|| format!("`{n}` does not come before this, or made nothing to repeat"))?;
                if t.is_empty() {
                    return Err(format!("`{n}` changes the part in place (a fillet, shell or move), so it cannot be repeated; pattern the features that make shapes"));
                }
                list.extend(t.iter().copied());
            }
            list
        };
        let mut out = Vec::new();
        for m in moves {
            for (tool, op) in &sources {
                let mut args = m.clone();
                args["id"] = json!(tool);
                out.push((id(self.call("transform", args)?)?, *op));
            }
        }
        Ok(out)
    }

    /// A cylinder (or cone, when `r2` is given) on the z axis from `z0` up `h`.
    fn cylinder(&mut self, r: f64, r2: Option<f64>, z0: f64, h: f64) -> Res<u64> {
        let c = id(self.call("cylinder", json!({"r": r, "h": h, "r2": r2}))?)?;
        id(self.call("transform", json!({"id": c, "kind": "translate", "v": [0.0, 0.0, z0]}))?)
    }

    /// Lay a solid built about the z axis at `at`, its z axis along `up`.
    fn place(&mut self, solid: u64, at: [f64; 3], up: [f64; 3]) -> Res<u64> {
        let z = [0.0, 0.0, 1.0];
        let mut s = solid;
        let c = dot(z, up);
        if c < 1.0 - 1e-12 {
            let axis = if c < -1.0 + 1e-12 { [1.0, 0.0, 0.0] } else { cross(z, up) };
            s = id(self.call("transform", json!({"id": s, "kind": "rotate", "origin": [0.0, 0.0, 0.0], "axis": axis, "angle": c.clamp(-1.0, 1.0).acos()}))?)?;
        }
        id(self.call("transform", json!({"id": s, "kind": "translate", "v": at}))?)
    }

    /// Gear or rack teeth, drawn about `at` on the plane turned by `angle`, `thickness`
    /// thick. A twist turns the top section against the bottom: a helical gear.
    fn toothed(&mut self, outline: &[Vec<mantis_design::gear::Seg>], plane: &Plane, at: [f64; 2], angle: f64, thickness: f64, twist: f64) -> Res<u64> {
        if thickness <= 0.0 {
            return Err("a gear needs a thickness above zero".into());
        }
        let f = plane.frame()?;
        let turned = |deg: f64| -> Vec<Vec<Seg>> {
            let (s, c) = deg.to_radians().sin_cos();
            let p = |q: [f64; 2]| [at[0] + q[0] * c - q[1] * s, at[1] + q[0] * s + q[1] * c];
            outline
                .iter()
                .map(|l| {
                    l.iter()
                        .map(|seg| match seg {
                            mantis_design::gear::Seg::Line { a, b } => Seg::Line { a: p(*a), b: p(*b) },
                            mantis_design::gear::Seg::Arc { a, m, b } => Seg::Arc { a: p(*a), m: p(*m), b: p(*b) },
                            mantis_design::gear::Seg::Spline { pts } => Seg::Spline { pts: pts.iter().map(|q| p(*q)).collect(), closed: false },
                        })
                        .collect()
                })
                .collect()
        };
        if twist.abs() < 1e-6 {
            let loops = turned(angle);
            let region = Region { outer: loops[0].clone(), holes: loops[1..].to_vec() };
            return self.extrude_regions(&f, &[region], 0.0, thickness);
        }
        // A loft through turned sections makes the twist. The loft takes one closed outline
        // per section, so the bore or ring is cut afterwards.
        let steps = ((twist.abs() / 3.0).ceil() as usize).clamp(4, 24);
        let sections: Vec<Value> = (0..=steps)
            .map(|i| {
                let t = i as f64 / steps as f64;
                let loops = turned(angle + twist * t);
                let lifted = Frame { o: f.up([0.0, 0.0], thickness * t), ..f };
                Value::Array(loops[0].iter().map(|s| s.on(&lifted)).collect())
            })
            .collect();
        let mut body = id(self.call("loft", json!({"sections": sections, "ruled": false}))?)?;
        let rest = turned(angle);
        for hole in &rest[1..] {
            // A hole loop (a bore) goes straight through; a ring gear's outline is its outer edge.
            let r = Region { outer: hole.clone(), holes: vec![] };
            let cutter = self.extrude_regions(&f, &[r], -0.05, thickness + 0.1)?;
            body = id(self.call("boolean", json!({"op": "cut", "a": body, "b": [cutter]}))?)?;
        }
        Ok(body)
    }
}

/// A plane moved to `at` and turned by `angle` about its normal.
fn turned_frame(plane: &Plane, at: [f64; 2], angle: f64) -> Res<Frame> {
    let f = plane.frame()?;
    let (s, c) = angle.to_radians().sin_cos();
    let u = [0, 1, 2].map(|k| f.u[k] * c + f.v[k] * s);
    let v = [0, 1, 2].map(|k| -f.u[k] * s + f.v[k] * c);
    Ok(Frame { o: f.at(at), u, v, n: f.n })
}

/// A closed loop of 3D points as the kernel's line segments.
fn polyline(pts: &[[f64; 3]]) -> Vec<Value> {
    let mut pts = pts.to_vec();
    if pts.len() > 1 && pts.first() == pts.last() {
        pts.pop();
    }
    (0..pts.len()).map(|i| json!({"k": "line", "a": pts[i], "b": pts[(i + 1) % pts.len()]})).collect()
}

fn pick(all: &[Region], chosen: &Option<Vec<usize>>) -> Res<Vec<Region>> {
    match chosen {
        None => Ok(all.to_vec()),
        Some(list) => list.iter().map(|i| all.get(*i).cloned().ok_or_else(|| format!("the sketch has {} regions, numbered from 0; there is no region {i}", all.len()))).collect(),
    }
}

/// The finished part.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct PartBuilt {
    pub id: String,
    pub tris: Vec<[[f32; 3]; 3]>,
    pub coarse: Vec<[[f32; 3]; 3]>,
    pub volume: f64,
    pub bounds: [f64; 6],
    pub bodies: usize,
    pub step: Option<String>,
    pub error: Option<FeatureError>,
    /// Features that ran, in order.
    pub built: Vec<String>,
    /// How each constrained sketch solved, by sketch id.
    #[serde(default)]
    pub sketches: BTreeMap<String, feature::SketchState>,
}

/// Build one part on the kernel, in this process.
pub fn build_part(job: &PartJob) -> PartBuilt {
    let mut k = Kernel::default();
    let mut b = Build { k: &mut k, body: None, sketches: BTreeMap::new(), states: BTreeMap::new(), tools: BTreeMap::new() };
    let mut out = PartBuilt { id: job.id.clone(), ..Default::default() };
    for f in job.features.iter().filter(|f| !f.suppressed()) {
        let before = b.body;
        match b.feature(f) {
            Ok(()) => out.built.push(f.id().to_string()),
            Err(message) => {
                b.body = before;
                out.error = Some(FeatureError { feature: f.id().to_string(), message: format!("{} `{}`: {message}", f.kind(), f.id()) });
                break;
            }
        }
    }
    out.sketches = std::mem::take(&mut b.states);
    if let Some(body) = b.body {
        let shape = k.shapes[body as usize].clone();
        out.tris = kernel::triangles(&shape, false).unwrap_or_default();
        out.coarse = kernel::triangles(&shape, true).unwrap_or_default();
        out.volume = kernel::volume(&shape);
        let [lo, hi] = kernel::bounds(&shape);
        out.bounds = [lo.x, lo.y, lo.z, hi.x, hi.y, hi.z];
        out.bodies = shape.len();
        out.step = kernel::step(&shape);
    } else if out.error.is_none() {
        out.error = Some(FeatureError { feature: String::new(), message: "the part has no solid: give it a feature that adds material, such as an extrude, a revolve, a primitive or a gear".into() });
    }
    out
}

// Choosing edges and faces -------------------------------------------------------------

const TOL: f64 = 1e-3;

fn v3(v: &Value) -> [f64; 3] {
    [0, 1, 2].map(|k| v.get(k).and_then(Value::as_f64).unwrap_or(0.0))
}

fn axis_index(a: &str) -> Res<usize> {
    match a {
        "x" => Ok(0),
        "y" => Ok(1),
        "z" => Ok(2),
        other => Err(format!("`{other}` is not an axis; use x, y or z")),
    }
}

fn axis_dir(a: &Value) -> Res<[f64; 3]> {
    match a {
        Value::String(s) => {
            let (sign, name) = match s.strip_prefix('-') {
                Some(n) => (-1.0, n),
                None => (1.0, s.trim_start_matches('+')),
            };
            let mut d = [0.0; 3];
            d[axis_index(name)?] = sign;
            Ok(d)
        }
        Value::Array(_) => unit(v3(a)).ok_or_else(|| "a direction cannot be zero".to_string()),
        other => Err(format!("{other} is not a direction")),
    }
}

/// The edges that match a selector, as the kernel numbers them. A selector is "all", a
/// string of tests that must all hold (`|z` parallel to z, `#z` lying across z, `>z` and
/// `<z` on the part's highest or lowest z, `line`, `curved`, `closed`), an object of tests
/// (parallel, across, max, min, x, y, z, inside, near, line, closed, minLength, maxLength),
/// a list of edge numbers, or a list of selectors any of which may match.
pub fn select_edges(edges: &[Value], sel: &Value, bounds: &Value) -> Res<Vec<usize>> {
    let lo = v3(&bounds["min"]);
    let hi = v3(&bounds["max"]);
    let ends = |e: &Value| [v3(&e["a"]), v3(&e["b"]), v3(&e["m"])];
    let on = |e: &Value, k: usize, v: f64| ends(e).iter().all(|p| (p[k] - v).abs() < TOL);
    let dir = |e: &Value| {
        let [a, b, _] = ends(e);
        unit([b[0] - a[0], b[1] - a[1], b[2] - a[2]]).unwrap_or([0.0; 3])
    };
    let line = |e: &Value| e["line"].as_bool().unwrap_or(false);
    let token = |t: &str, e: &Value| -> Res<bool> {
        if let Some(rest) = t.strip_prefix(['|', '#', '>', '<']) {
            let k = axis_index(rest)?;
            let mut a = [0.0; 3];
            a[k] = 1.0;
            return Ok(match t.chars().next().unwrap() {
                '|' => line(e) && dot(dir(e), a).abs() > 0.9999,
                '#' => ends(e).iter().all(|p| (p[k] - ends(e)[0][k]).abs() < TOL),
                '>' => on(e, k, hi[k]),
                _ => on(e, k, lo[k]),
            });
        }
        match t {
            "line" | "straight" => Ok(line(e)),
            "curved" => Ok(!line(e)),
            "closed" => Ok(e["closed"].as_bool().unwrap_or(false)),
            other => Err(format!("unknown edge selector `{other}`. Use |z (parallel to z), #z (lying across z), >z or <z (on the highest or lowest z), line, curved, closed, an object, or a list")),
        }
    };
    let object = |o: &serde_json::Map<String, Value>, e: &Value| -> Res<bool> {
        for (key, v) in o {
            let ok = match key.as_str() {
                "parallel" => line(e) && dot(dir(e), axis_dir(v)?).abs() > 0.9999,
                "across" => {
                    let k = axis_index(v.as_str().unwrap_or(""))?;
                    ends(e).iter().all(|p| (p[k] - ends(e)[0][k]).abs() < TOL)
                }
                "max" => on(e, axis_index(v.as_str().unwrap_or(""))?, hi[axis_index(v.as_str().unwrap_or(""))?]),
                "min" => on(e, axis_index(v.as_str().unwrap_or(""))?, lo[axis_index(v.as_str().unwrap_or(""))?]),
                "x" | "y" | "z" => on(e, axis_index(key)?, v.as_f64().ok_or("x, y and z take a number")?),
                "inside" => {
                    let (mn, mx) = (v3(&v["min"]), v3(&v["max"]));
                    ends(e).iter().all(|p| (0..3).all(|k| p[k] >= mn[k] - TOL && p[k] <= mx[k] + TOL))
                }
                "near" => {
                    let (p, r) = (v3(&v["point"]), v["r"].as_f64().unwrap_or(0.5));
                    let m = ends(e)[2];
                    ((m[0] - p[0]).powi(2) + (m[1] - p[1]).powi(2) + (m[2] - p[2]).powi(2)).sqrt() <= r
                }
                "line" => line(e) == v.as_bool().unwrap_or(true),
                "closed" => e["closed"].as_bool().unwrap_or(false) == v.as_bool().unwrap_or(true),
                "minLength" => e["len"].as_f64().unwrap_or(0.0) >= v.as_f64().unwrap_or(0.0),
                "maxLength" => e["len"].as_f64().unwrap_or(0.0) <= v.as_f64().unwrap_or(f64::MAX),
                other => return Err(format!("unknown edge selector key `{other}`. Keys: parallel, across, max, min, x, y, z, inside, near, line, closed, minLength, maxLength")),
            };
            if !ok {
                return Ok(false);
            }
        }
        Ok(true)
    };
    select(edges, sel, &|s, e| match s {
        Value::String(t) if t.trim() == "all" => Ok(true),
        Value::String(t) => {
            for part in t.split_whitespace() {
                if !token(part, e)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Value::Object(o) => object(o, e),
        other => Err(format!("{other} is not an edge selector")),
    })
}

/// The faces that match a selector: `>z` and `<z` the flat face at the part's highest or
/// lowest z, `+z` and `-z` flat faces facing that way, `|z` faces standing parallel to z,
/// a kind (plane, cylinder, cone, sphere, torus, freeform), an object (facing, kind, x, y,
/// z, near, minArea, maxArea), a list of face numbers, or a list of selectors.
pub fn select_faces(faces: &[Value], sel: &Value, bounds: &Value) -> Res<Vec<usize>> {
    let lo = v3(&bounds["min"]);
    let hi = v3(&bounds["max"]);
    let plane = |f: &Value| f["kind"] == "plane";
    let token = |t: &str, f: &Value| -> Res<bool> {
        let (c, n) = (v3(&f["center"]), v3(&f["normal"]));
        if let Some(rest) = t.strip_prefix(['|', '>', '<', '+', '-']) {
            let k = axis_index(rest)?;
            return Ok(match t.chars().next().unwrap() {
                '>' => plane(f) && (c[k] - hi[k]).abs() < TOL,
                '<' => plane(f) && (c[k] - lo[k]).abs() < TOL,
                '+' => plane(f) && n[k] > 0.9999,
                '-' => plane(f) && n[k] < -0.9999,
                _ => n[k].abs() < 1e-3,
            });
        }
        match t {
            "plane" | "cylinder" | "cone" | "sphere" | "torus" | "freeform" => Ok(f["kind"] == t),
            other => Err(format!("unknown face selector `{other}`. Use >z or <z, +z or -z, |z, plane, cylinder and so on, an object, or a list")),
        }
    };
    let object = |o: &serde_json::Map<String, Value>, f: &Value| -> Res<bool> {
        let (c, n) = (v3(&f["center"]), v3(&f["normal"]));
        for (key, v) in o {
            let ok = match key.as_str() {
                "facing" => dot(n, axis_dir(v)?) > 0.9999,
                "kind" => f["kind"] == *v,
                "x" | "y" | "z" => (c[axis_index(key)?] - v.as_f64().ok_or("x, y and z take a number")?).abs() < TOL,
                "near" => {
                    let (p, r) = (v3(&v["point"]), v["r"].as_f64().unwrap_or(0.5));
                    ((c[0] - p[0]).powi(2) + (c[1] - p[1]).powi(2) + (c[2] - p[2]).powi(2)).sqrt() <= r
                }
                "minArea" => f["area"].as_f64().unwrap_or(0.0) >= v.as_f64().unwrap_or(0.0),
                "maxArea" => f["area"].as_f64().unwrap_or(0.0) <= v.as_f64().unwrap_or(f64::MAX),
                other => return Err(format!("unknown face selector key `{other}`. Keys: facing, kind, x, y, z, near, minArea, maxArea")),
            };
            if !ok {
                return Ok(false);
            }
        }
        Ok(true)
    };
    select(faces, sel, &|s, f| match s {
        Value::String(t) if t.trim() == "all" => Ok(true),
        Value::String(t) => {
            for part in t.split_whitespace() {
                if !token(part, f)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Value::Object(o) => object(o, f),
        other => Err(format!("{other} is not a face selector")),
    })
}

type Test<'a> = dyn Fn(&Value, &Value) -> Res<bool> + 'a;

fn select(items: &[Value], sel: &Value, test: &Test) -> Res<Vec<usize>> {
    match sel {
        Value::Array(list) if list.iter().all(Value::is_u64) => {
            let n: Vec<usize> = list.iter().filter_map(Value::as_u64).map(|x| x as usize).collect();
            if let Some(bad) = n.iter().find(|i| **i >= items.len()) {
                return Err(format!("there is no number {bad}; they run from 0 to {}", items.len().saturating_sub(1)));
            }
            Ok(n)
        }
        Value::Array(list) => {
            let mut out = Vec::new();
            for (i, item) in items.iter().enumerate() {
                for s in list {
                    if test(s, item)? {
                        out.push(i);
                        break;
                    }
                }
            }
            Ok(out)
        }
        s => {
            let mut out = Vec::new();
            for (i, item) in items.iter().enumerate() {
                if test(s, item)? {
                    out.push(i);
                }
            }
            Ok(out)
        }
    }
}

/// Sketch entities a feature can also be given directly, for tests.
#[allow(dead_code)]
pub(crate) fn rect(w: f64, h: f64) -> Entity {
    Entity::Rect { c: [0.0, 0.0], w, h, r: 0.0, angle: 0.0, construction: false }
}

// From a design to the product ---------------------------------------------------------

use mantis_design::kin::{self, Mat};
use mantis_design::{Design, JointKind as DesignJoint, robot};
use std::sync::Arc;

/// A design with its parts built and its assembly solved.
#[derive(Clone, Debug, Default)]
pub struct DesignBuilt {
    pub parts: BTreeMap<String, Arc<PartBuilt>>,
    pub assembly: Option<kin::Assembly>,
    pub solved: Option<kin::Solved>,
    /// What makes some of the design unusable, a sentence each.
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// One part where it sits: in the root assembly, or at its own origin when nothing places it.
#[derive(Clone, Debug)]
pub struct Placed {
    /// The occurrence's id, or the part's when it is not placed.
    pub name: String,
    pub part: String,
    pub pose: Mat,
}

/// Build every part (several at once) and solve the root assembly with the joints as the
/// design sets them, then moved by `drive`.
pub fn build_design(d: &Design, drive: &BTreeMap<String, Vec<f64>>) -> DesignBuilt {
    let mut out = DesignBuilt::default();
    let env = match d.env() {
        Ok(e) => e,
        Err(e) => {
            out.errors.push(e);
            return out;
        }
    };
    let mut jobs = Vec::new();
    for p in &d.parts {
        match feature::resolve_part(p, &env) {
            Ok(features) => {
                out.warnings.extend(feature::check(&features).into_iter().map(|w| format!("{}: {w}", p.id)));
                jobs.push(PartJob { id: p.id.clone(), features });
            }
            Err(e) => out.errors.push(e),
        }
    }
    let built: Vec<Arc<PartBuilt>> = std::thread::scope(|s| {
        let handles: Vec<_> = jobs.iter().map(|j| s.spawn(move || crate::build_part(j))).collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    for b in built {
        if let Some(e) = &b.error {
            out.errors.push(format!("part `{}`: {}", b.id, e.message));
        }
        out.parts.insert(b.id.clone(), b);
    }
    if let Some(root) = d.root() {
        match kin::resolve(root, d, &env).and_then(|a| kin::solve(&a, drive).map(|s| (a, s))) {
            Ok((a, s)) => {
                out.warnings.extend(s.warnings.iter().cloned());
                out.assembly = Some(a);
                out.solved = Some(s);
            }
            Err(e) => out.errors.push(format!("assembly `{}`: {e}", root.id)),
        }
    }
    out
}

/// Every part where it sits, relative to the circuit board: the board stays where the rest
/// of Mantis draws it, and the assembly is placed round it.
pub fn placed(d: &Design, b: &DesignBuilt) -> Vec<Placed> {
    let mut out = Vec::new();
    let (Some(asm), Some(s)) = (&b.assembly, &b.solved) else {
        return d.parts.iter().map(|p| Placed { name: p.id.clone(), part: p.id.clone(), pose: kin::IDENTITY }).collect();
    };
    let base = asm.occurrences.iter().find(|o| o.component == "pcb:main").and_then(|o| s.poses.get(&o.id)).map(kin::inverse).unwrap_or(kin::IDENTITY);
    for o in &asm.occurrences {
        if let (Some(part), Some(pose)) = (o.component.strip_prefix("part:"), s.poses.get(&o.id)) {
            out.push(Placed { name: o.id.clone(), part: part.to_string(), pose: kin::mul(&base, pose) });
        }
    }
    for p in d.parts.iter().filter(|p| !asm.occurrences.iter().any(|o| o.component == format!("part:{}", p.id))) {
        out.push(Placed { name: p.id.clone(), part: p.id.clone(), pose: kin::IDENTITY });
    }
    out
}

pub fn transform_tris(tris: &[[[f32; 3]; 3]], m: &Mat) -> Vec<[[f32; 3]; 3]> {
    if *m == kin::IDENTITY {
        return tris.to_vec();
    }
    tris.iter().map(|t| t.map(|p| kin::apply(m, [p[0] as f64, p[1] as f64, p[2] as f64]).map(|x| x as f32))).collect()
}

pub fn bounds_of(tris: &[[[f32; 3]; 3]]) -> [f64; 6] {
    let mut b = [f64::MAX, f64::MAX, f64::MAX, f64::MIN, f64::MIN, f64::MIN];
    for p in tris.iter().flatten() {
        for k in 0..3 {
            b[k] = b[k].min(p[k] as f64);
            b[k + 3] = b[k + 3].max(p[k] as f64);
        }
    }
    if b[0] > b[3] { [0.0; 6] } else { b }
}

/// Kilograms per cubic metre of a material, solid. A printed part is lighter by its infill.
pub fn density(material: &str) -> f64 {
    let m = mantis_core::mech::material(material).map(|m| m.name).unwrap_or("PLA");
    match m {
        "PETG" => 1270.0,
        "ABS" => 1040.0,
        "ASA" => 1070.0,
        "TPU" => 1210.0,
        "Resin" => 1180.0,
        "Nylon PA12" => 1010.0,
        "Aluminium 6061" | "Anodized aluminium" => 2700.0,
        "Stainless steel 304" => 8000.0,
        "Brass" => 8500.0,
        "Acrylic" => 1190.0,
        "Plywood" => 680.0,
        _ => 1240.0,
    }
}

fn frame_of(m: &Mat) -> robot::Frame {
    robot::Frame { xyz: [m[0][3], m[1][3], m[2][3]], rpy: kin::to_rpy(m) }
}

/// A file to write next to a robot description.
pub struct OutFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// The root assembly as a robot for simulators: a link for each occurrence, a joint for
/// each joint that places one, and links between joints as couplings (gear pairs, rack and
/// pinion, lead screws). Each link's frame sits on the joint that moves it, so its axis is
/// z; its mesh is the part in that frame, and its mass comes from the part's volume and
/// its material, as solid. Joints that close a loop cannot be said in a tree and are left
/// out, with a warning.
pub fn robot(name: &str, d: &Design, b: &DesignBuilt, board_mass: Option<robot::MassProps>) -> Result<(robot::Robot, Vec<OutFile>, Vec<String>), String> {
    let asm = b.assembly.as_ref().ok_or("the design has no assembly to describe")?;
    if let Some(e) = b.errors.first() {
        return Err(format!("the design has errors to fix first: {e}"));
    }
    let mut warnings = Vec::new();
    // Every joint at zero, links left out: the pose a description's zero is. The links go
    // into it as couplings, which the simulator applies on top, offsets included.
    let unlinked = kin::Assembly { links: Vec::new(), ..asm.clone() };
    let zero: BTreeMap<String, Vec<f64>> = asm.joints.iter().map(|j| (j.id.clone(), vec![0.0; j.kind.values()])).collect();
    let s = kin::solve(&unlinked, &zero)?;
    let root = asm.occurrences.iter().find(|o| o.grounded).or(asm.occurrences.first()).ok_or("the assembly has no occurrences")?;
    // Each occurrence's link frame in the assembly, and how its part's own coordinates
    // map into that frame.
    let mut link_frame: BTreeMap<String, Mat> = BTreeMap::new();
    let mut mesh_xf: BTreeMap<String, Mat> = BTreeMap::new();
    link_frame.insert(root.id.clone(), s.poses[&root.id]);
    mesh_xf.insert(root.id.clone(), kin::IDENTITY);
    let mut joints = Vec::new();
    // Each joint's sign in the description: -1 where it was entered from its `b` side.
    let mut sign: BTreeMap<String, f64> = BTreeMap::new();
    let mut queue = std::collections::VecDeque::from([root.id.clone()]);
    let mut used = std::collections::BTreeSet::new();
    while let Some(at) = queue.pop_front() {
        let touching: Vec<&kin::Joint> = asm.joints.iter().filter(|j| !used.contains(&j.id) && (j.a.occurrence == at || j.b.occurrence == at)).collect();
        for j in touching {
            used.insert(j.id.clone());
            let forward = j.a.occurrence == at;
            let child = if forward { &j.b.occurrence } else { &j.a.occurrence };
            if link_frame.contains_key(child) {
                warnings.push(format!("joint `{}` closes a loop, which a robot description (a tree) cannot hold; it is left out", j.id));
                continue;
            }
            let fb = if j.flip { kin::mul(&j.b.frame(), &kin::turn([1.0, 0.0, 0.0], 180.0)) } else { j.b.frame() };
            let (parent_side, child_side) = if forward { (j.a.frame(), fb) } else { (fb, j.a.frame()) };
            let joint_world = kin::mul(&s.poses[&at], &parent_side);
            let origin = kin::mul(&kin::inverse(&link_frame[&at]), &joint_world);
            link_frame.insert(child.clone(), joint_world);
            mesh_xf.insert(child.clone(), kin::inverse(&child_side));
            let kind = match (j.kind, j.limits) {
                (DesignJoint::Rigid, _) => robot::JointKind::Fixed,
                (DesignJoint::Revolute, Some(_)) => robot::JointKind::Revolute,
                (DesignJoint::Revolute, None) => robot::JointKind::Continuous,
                (DesignJoint::Slider, _) => robot::JointKind::Prismatic,
                (DesignJoint::Ball, _) => robot::JointKind::Ball,
                (k, _) => return Err(format!("joint `{}` is {k:?}, which robot descriptions do not have yet; split it into a revolute and a slider joint", j.id)),
            };
            let dir = if forward { 1.0 } else { -1.0 };
            sign.insert(j.id.clone(), dir);
            let limits = j.limits.map(|[lo, hi]| if forward { [lo, hi] } else { [-hi, -lo] });
            joints.push(robot::Joint { name: j.id.clone(), kind, parent: at.clone(), child: child.clone(), origin: frame_of(&origin), axis: [0.0, 0.0, dir], limits, effort: j.effort, velocity: j.velocity, damping: 0.0, friction: 0.0 });
            queue.push_back(child.clone());
        }
    }
    let mut links = Vec::new();
    let mut files = Vec::new();
    for o in &asm.occurrences {
        let Some(xf) = mesh_xf.get(&o.id) else {
            warnings.push(format!("`{}` is not jointed to `{}`, so it is not part of the robot", o.id, root.id));
            continue;
        };
        if let Some(part) = o.component.strip_prefix("part:") {
            let doc = d.part(part).ok_or_else(|| format!("there is no part `{part}`"))?;
            let built = b.parts.get(part).ok_or_else(|| format!("part `{part}` was not built"))?;
            let tris = transform_tris(&built.tris, xf);
            let file = format!("{}.stl", o.id);
            files.push(OutFile { name: file.clone(), bytes: robot::stl_binary(&tris, 0.001) });
            let rgb = mantis_core::mech::color_rgb(if doc.color.is_empty() { mantis_core::mech::material(&doc.material).map(|m| m.color).unwrap_or("grey") } else { &doc.color }).unwrap_or([160, 160, 160]);
            links.push(robot::Link { name: o.id.clone(), mesh: Some(file), color: [rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0, 1.0], mass: robot::mass_properties(&tris, density(&doc.material)) });
        } else {
            // The board: its mass as a slab of FR-4, at its centre in its own frame.
            let mass = board_mass.clone().map(|m| m.transformed(&frame_of(xf))).unwrap_or(robot::MassProps::ZERO);
            links.push(robot::Link { name: o.id.clone(), mesh: None, color: [0.1, 0.4, 0.2, 1.0], mass });
        }
    }
    let mut couplings = Vec::new();
    for l in &asm.links {
        let (Some(sf), Some(sl)) = (sign.get(&l.follower), sign.get(&l.leader)) else {
            warnings.push(format!("link `{}` ties joints that are not in the robot, so it is left out", l.id));
            continue;
        };
        couplings.push(robot::Coupling { follower: l.follower.clone(), leader: l.leader.clone(), ratio: l.ratio * sl / sf, offset: l.offset / sf });
    }
    let r = robot::Robot { name: name.to_string(), root: root.id.clone(), links, joints, couplings };
    warnings.extend(robot::validate(&r)?);
    Ok((r, files, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(features: serde_json::Value) -> PartJob {
        PartJob { id: "p".into(), features: serde_json::from_value(features).unwrap() }
    }

    #[test]
    fn a_plate_with_counterbored_holes_and_rounded_corners() {
        let b = build_part(&job(json!([
            {"type": "sketch", "id": "s", "entities": [{"type": "rect", "w": 60, "h": 40}, {"type": "circle", "c": [0, 0], "d": 10}]},
            {"type": "extrude", "id": "e", "sketch": "s", "distance": 6},
            {"type": "fillet", "id": "f", "edges": "|z", "r": 4},
            {"type": "hole", "id": "h", "plane": {"plane": "xy", "offset": 6}, "at": [[-22, -12], [22, 12]], "d": 3.4, "counterbore": {"d": 6.5, "depth": 3}},
            {"type": "pattern", "id": "p", "features": ["h"], "linear": {"direction": [0, 1, 0], "count": 1, "spacing": 0}},
        ])));
        assert!(b.error.is_none(), "{:?}", b.error);
        let corners = (4.0 * 4.0 - std::f64::consts::PI * 4.0 * 4.0 / 4.0) * 4.0;
        let bore = std::f64::consts::PI * 25.0;
        let holes = 2.0 * (std::f64::consts::PI * 1.7 * 1.7 * 3.0 + std::f64::consts::PI * 3.25 * 3.25 * 3.0);
        let want = (60.0 * 40.0 - corners - bore) * 6.0 - holes;
        assert!((b.volume - want).abs() < 0.5, "{} vs {want}", b.volume);
        assert_eq!(b.bodies, 1);
        assert!(!b.tris.is_empty() && b.step.is_some());
    }

    #[test]
    fn a_revolve_and_a_circular_pattern() {
        // A flanged bush turned from its half-section, then six holes round the flange.
        let b = build_part(&job(json!([
            {"type": "sketch", "id": "s", "plane": "xz", "entities": [{"type": "polygon", "points": [[5, 0], [20, 0], [20, 4], [9, 4], [9, 20], [5, 20]]}]},
            {"type": "revolve", "id": "r", "sketch": "s", "axis": [[0, 0], [0, 1]]},
            {"type": "hole", "id": "h", "plane": {"plane": "xy", "offset": 4}, "at": [[15, 0]], "d": 3},
            {"type": "pattern", "id": "ring", "features": ["h"], "circular": {"count": 6}},
        ])));
        assert!(b.error.is_none(), "{:?}", b.error);
        let pi = std::f64::consts::PI;
        let want = pi * (20.0f64.powi(2) - 25.0) * 4.0 + pi * (81.0 - 25.0) * 16.0 - 6.0 * pi * 2.25 * 4.0;
        assert!((b.volume - want).abs() < 1.0, "{} vs {want}", b.volume);
        assert!((b.bounds[5] - 20.0).abs() < 1e-6 && (b.bounds[3] - 20.0).abs() < 1e-3);
    }

    #[test]
    fn a_failing_feature_keeps_the_part_before_it_and_says_which() {
        let b = build_part(&job(json!([
            {"type": "primitive", "id": "cube", "shape": "box", "min": [0, 0, 0], "max": [10, 10, 10]},
            {"type": "fillet", "id": "round", "edges": "|z", "r": 30},
            {"type": "chamfer", "id": "later", "edges": ">z", "d": 1},
        ])));
        let e = b.error.unwrap();
        assert_eq!(e.feature, "round");
        assert!(e.message.starts_with("fillet `round`:"), "{}", e.message);
        assert!((b.volume - 1000.0).abs() < 1e-6);
        assert_eq!(b.built, ["cube"]);
        let none = build_part(&job(json!([{"type": "fillet", "id": "f", "edges": "nonsense", "r": 1}])));
        assert!(none.error.unwrap().message.contains("no solid yet"));
    }

    #[test]
    fn selectors_pick_edges_and_faces_like_the_program_api() {
        let mut k = Kernel::default();
        let cube = k.call("box", &json!({"min": [0, 0, 0], "max": [10, 20, 30]})).unwrap();
        let edges = k.call("edges", &json!({"id": cube})).unwrap();
        let faces = k.call("faces", &json!({"id": cube})).unwrap();
        let bounds = k.call("bounds", &json!({"id": cube})).unwrap();
        let e = edges.as_array().unwrap();
        let f = faces.as_array().unwrap();
        assert_eq!(select_edges(e, &json!("|z"), &bounds).unwrap().len(), 4);
        assert_eq!(select_edges(e, &json!(">z"), &bounds).unwrap().len(), 4);
        assert_eq!(select_edges(e, &json!("#z"), &bounds).unwrap().len(), 8);
        assert_eq!(select_edges(e, &json!({"parallel": "x", "max": "z"}), &bounds).unwrap().len(), 2);
        assert_eq!(select_edges(e, &json!(["|z", ">z"]), &bounds).unwrap().len(), 8);
        assert_eq!(select_edges(e, &json!("all"), &bounds).unwrap().len(), 12);
        assert!(select_edges(e, &json!("~z"), &bounds).is_err());
        assert_eq!(select_faces(f, &json!(">z"), &bounds).unwrap().len(), 1);
        assert_eq!(select_faces(f, &json!("|z"), &bounds).unwrap().len(), 4);
        assert_eq!(select_faces(f, &json!({"facing": "-y"}), &bounds).unwrap().len(), 1);
        assert!(select_faces(f, &json!([99]), &bounds).is_err());
    }
}

#[cfg(test)]
mod robot_tests {
    use super::*;
    use serde_json::json;

    /// A geared turntable with a link on it: the exported zero pose must not carry the gear
    /// link's offset, and a simulator turning the joints as the description says must put
    /// every link where Mantis does.
    #[test]
    fn a_robot_description_poses_links_as_mantis_does() {
        let d: Design = serde_json::from_value(json!({
            "parts": [
                {"id": "base", "name": "Base", "features": [{"type": "primitive", "id": "p", "shape": "box", "min": [-30, -30, 0], "max": [30, 30, 5]}]},
                {"id": "disc", "name": "Disc", "features": [{"type": "primitive", "id": "p", "shape": "cylinder", "d": 40, "h": 5}]},
                {"id": "arm", "name": "Arm", "features": [{"type": "primitive", "id": "p", "shape": "box", "min": [0, -3, -3], "max": [60, 3, 3]}]},
            ],
            "assemblies": [{"id": "main", "name": "Arm", "occurrences": [
                {"id": "base", "component": "part:base", "grounded": true},
                {"id": "disc", "component": "part:disc"},
                {"id": "motor-disc", "component": "part:disc"},
                {"id": "arm", "component": "part:arm"},
            ], "joints": [
                {"id": "motor", "kind": "revolute", "a": {"occurrence": "base", "origin": [25, 0, 5]}, "b": {"occurrence": "motor-disc"}},
                {"id": "yaw", "kind": "revolute", "a": {"occurrence": "base", "origin": [0, 0, 5]}, "b": {"occurrence": "disc"}, "limits": [-90, 90]},
                {"id": "lift", "kind": "revolute", "a": {"occurrence": "disc", "origin": [0, 0, 15], "axis": [0, -1, 0]}, "b": {"occurrence": "arm", "axis": [0, -1, 0]}, "limits": [0, 90]},
            ], "links": [{"id": "g", "kind": "gear", "leader": "motor", "follower": "yaw", "ratio": -0.5, "offset": 7}]}],
        }))
        .unwrap();
        let drive: BTreeMap<String, Vec<f64>> = [("motor".to_string(), vec![40.0]), ("lift".to_string(), vec![30.0])].into();
        let b = build_design(&d, &drive);
        assert!(b.errors.is_empty(), "{:?}", b.errors);
        let (r, files, warnings) = robot("arm", &d, &b, None).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(files.len(), 4);
        // Pose the description: the root where Mantis has it, then each joint's origin and
        // its motion about its axis by the value Mantis has for it, couplings applied.
        let values = &b.solved.as_ref().unwrap().values;
        let mut world: BTreeMap<String, Mat> = [("base".to_string(), kin::IDENTITY)].into();
        let mut left: Vec<&robot::Joint> = r.joints.iter().collect();
        while !left.is_empty() {
            left.retain(|j| {
                let Some(parent) = world.get(&j.parent).copied() else { return true };
                let origin = kin::mul(&kin::translate(j.origin.xyz), &kin::rpy(j.origin.rpy));
                let q = match r.couplings.iter().find(|c| c.follower == j.name) {
                    Some(c) => c.ratio * values[&c.leader][0] + c.offset,
                    None => values[&j.name][0],
                };
                world.insert(j.child.clone(), kin::mul(&kin::mul(&parent, &origin), &kin::turn(j.axis, q)));
                false
            });
        }
        // Mantis's pose of the arm, taken into its link frame, is the description's link pose.
        let part_pose = b.solved.as_ref().unwrap().poses["arm"];
        let lift = b.assembly.as_ref().unwrap().joints.iter().find(|j| j.id == "lift").unwrap();
        let by_mantis = kin::mul(&part_pose, &lift.b.frame());
        for i in 0..3 {
            for k in 0..4 {
                assert!((by_mantis[i][k] - world["arm"][i][k]).abs() < 1e-6, "row {i} col {k}: {by_mantis:?} vs {:?}", world["arm"]);
            }
        }
        assert!(r.links.iter().find(|l| l.name == "arm").unwrap().mesh.is_some());
        // The yaw joint follows the motor through the coupling, offset and all.
        let c = r.couplings.iter().find(|c| c.follower == "yaw").unwrap();
        assert_eq!((c.leader.as_str(), c.ratio, c.offset), ("motor", -0.5, 7.0));
    }
}

// Parts running into each other ----------------------------------------------------------

/// Two placed parts that share space.
#[derive(Clone, Debug, PartialEq)]
pub struct Clash {
    pub a: String,
    pub b: String,
    /// How much they share, mm³.
    pub volume: f64,
    /// A joint connects them directly, so they may be meant to touch (a shaft in its bore).
    pub jointed: bool,
}

/// The heights at which a vertical line through (x, y) crosses a closed mesh, in order.
fn crossings(tris: &[[[f32; 3]; 3]], x: f64, y: f64) -> Vec<f64> {
    let mut out = Vec::new();
    for t in tris {
        let p = t.map(|v| [v[0] as f64, v[1] as f64, v[2] as f64]);
        let d = (p[1][1] - p[2][1]) * (p[0][0] - p[2][0]) + (p[2][0] - p[1][0]) * (p[0][1] - p[2][1]);
        if d.abs() < 1e-12 {
            continue;
        }
        let l0 = ((p[1][1] - p[2][1]) * (x - p[2][0]) + (p[2][0] - p[1][0]) * (y - p[2][1])) / d;
        let l1 = ((p[2][1] - p[0][1]) * (x - p[2][0]) + (p[0][0] - p[2][0]) * (y - p[2][1])) / d;
        let l2 = 1.0 - l0 - l1;
        if l0 >= 0.0 && l1 >= 0.0 && l2 >= 0.0 {
            out.push(l0 * p[0][2] + l1 * p[1][2] + l2 * p[2][2]);
        }
    }
    out.sort_by(f64::total_cmp);
    out
}

/// How much of a vertical line two sets of crossings have inside both.
fn shared_length(a: &[f64], b: &[f64]) -> f64 {
    let spans = |c: &[f64]| c.as_chunks::<2>().0.iter().map(|w| (w[0], w[1])).collect::<Vec<_>>();
    let (sa, sb) = (spans(a), spans(b));
    let mut total = 0.0;
    for (a0, a1) in &sa {
        for (b0, b1) in &sb {
            total += (a1.min(*b1) - a0.max(*b0)).max(0.0);
        }
    }
    total
}

/// Pairs of placed parts that run into each other, measured on their surfaces by casting
/// vertical lines through both on a grid over where their boxes overlap.
/// A placed part's name, its triangles where it sits, and their bounds.
type PlacedMesh = (String, Vec<[[f32; 3]; 3]>, [f64; 6]);

pub fn clashes(d: &Design, b: &DesignBuilt) -> Vec<Clash> {
    let placed: Vec<PlacedMesh> = placed(d, b)
        .into_iter()
        .filter_map(|p| {
            let part = b.parts.get(&p.part)?;
            (!part.tris.is_empty()).then(|| {
                let tris = transform_tris(&part.tris, &p.pose);
                let bounds = bounds_of(&tris);
                (p.name, tris, bounds)
            })
        })
        .collect();
    let jointed = |x: &str, y: &str| b.assembly.as_ref().is_some_and(|a| a.joints.iter().any(|j| (j.a.occurrence == x && j.b.occurrence == y) || (j.a.occurrence == y && j.b.occurrence == x)));
    let mut out = Vec::new();
    for i in 0..placed.len() {
        for k in i + 1..placed.len() {
            let (na, ta, ba) = &placed[i];
            let (nb, tb, bb) = &placed[k];
            let lo: Vec<f64> = (0..3).map(|j| ba[j].max(bb[j])).collect();
            let hi: Vec<f64> = (0..3).map(|j| ba[j + 3].min(bb[j + 3])).collect();
            if (0..3).any(|j| hi[j] - lo[j] < 1e-3) {
                continue;
            }
            // Only triangles over the shared box matter.
            let near = |t: &Vec<[[f32; 3]; 3]>| -> Vec<[[f32; 3]; 3]> { t.iter().filter(|tr| tr.iter().any(|v| v[0] as f64 >= lo[0] - 1.0 && v[0] as f64 <= hi[0] + 1.0 && v[1] as f64 >= lo[1] - 1.0 && v[1] as f64 <= hi[1] + 1.0) || { let (x0, x1) = (tr.iter().map(|v| v[0]).fold(f32::MAX, f32::min), tr.iter().map(|v| v[0]).fold(f32::MIN, f32::max)); let (y0, y1) = (tr.iter().map(|v| v[1]).fold(f32::MAX, f32::min), tr.iter().map(|v| v[1]).fold(f32::MIN, f32::max)); (x0 as f64) <= hi[0] && (x1 as f64) >= lo[0] && (y0 as f64) <= hi[1] && (y1 as f64) >= lo[1] }).copied().collect() };
            let (fa, fb) = (near(ta), near(tb));
            let n = 40;
            let (cw, ch) = ((hi[0] - lo[0]) / n as f64, (hi[1] - lo[1]) / n as f64);
            let mut volume = 0.0;
            for ix in 0..n {
                for iy in 0..n {
                    // Off the cell centre by a little, so a line never runs exactly along an edge.
                    let (x, y) = (lo[0] + (ix as f64 + 0.5) * cw + 1.23e-5, lo[1] + (iy as f64 + 0.5) * ch + 2.71e-5);
                    let (ca, cb) = (crossings(&fa, x, y), crossings(&fb, x, y));
                    if ca.len() >= 2 && cb.len() >= 2 {
                        volume += shared_length(&ca, &cb) * cw * ch;
                    }
                }
            }
            if volume > 0.5 {
                out.push(Clash { a: na.clone(), b: nb.clone(), volume, jointed: jointed(na, nb) });
            }
        }
    }
    out.sort_by(|x, y| y.volume.total_cmp(&x.volume));
    out
}

#[cfg(test)]
mod clash_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn overlapping_blocks_are_found_and_measured_and_clear_ones_are_not() {
        let d: Design = serde_json::from_value(json!({
            "parts": [{"id": "block", "name": "Block", "features": [{"type": "primitive", "id": "p", "shape": "box", "min": [0, 0, 0], "max": [10, 10, 10]}]}],
            "assemblies": [{"id": "main", "name": "A", "occurrences": [
                {"id": "one", "component": "part:block", "grounded": true},
                {"id": "two", "component": "part:block", "grounded": true, "at": [6, 5, 0]},
                {"id": "far", "component": "part:block", "grounded": true, "at": [30, 0, 0]},
            ]}],
        }))
        .unwrap();
        let b = build_design(&d, &BTreeMap::new());
        let c = clashes(&d, &b);
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!((c[0].a.as_str(), c[0].b.as_str(), c[0].jointed), ("one", "two", false));
        assert!((c[0].volume - 4.0 * 5.0 * 10.0).abs() < 2.0, "{}", c[0].volume);
    }
}

#[cfg(test)]
mod sweep_loft_tests {
    use super::*;
    use serde_json::json;

    fn job(features: serde_json::Value) -> PartJob {
        PartJob { id: "p".into(), features: serde_json::from_value(features).unwrap() }
    }

    #[test]
    fn a_spring_is_a_circle_swept_along_a_helix() {
        let b = build_part(&job(json!([
            {"type": "sketch", "id": "wire", "entities": [{"type": "circle", "d": 1.5}]},
            {"type": "sweep", "id": "coil", "sketch": "wire", "path": {"helix": {"radius": 8, "pitch": 4, "turns": 5}}},
        ])));
        assert!(b.error.is_none(), "{:?}", b.error);
        let length = 5.0 * ((std::f64::consts::TAU * 8.0).powi(2) + 16.0).sqrt();
        let want = std::f64::consts::PI * 0.75 * 0.75 * length;
        assert!((b.volume - want).abs() / want < 0.02, "{} vs {want}", b.volume);
        // Five turns of 4 mm, plus the wire, tilted where it starts and ends.
        let height = b.bounds[5] - b.bounds[2];
        assert!(height > 21.0 && height < 24.0, "{:?}", b.bounds);
    }

    #[test]
    fn a_loft_runs_from_a_square_to_a_circle_and_a_pipe_follows_a_sketch() {
        let b = build_part(&job(json!([
            {"type": "sketch", "id": "bottom", "entities": [{"type": "rect", "w": 20, "h": 20}]},
            {"type": "sketch", "id": "top", "plane": {"plane": "xy", "offset": 30}, "entities": [{"type": "circle", "d": 10}]},
            {"type": "loft", "id": "l", "sections": ["bottom", "top"], "ruled": true},
        ])));
        assert!(b.error.is_none(), "{:?}", b.error);
        assert!((b.bounds[5] - 30.0).abs() < 1e-6 && (b.bounds[3] - 10.0).abs() < 1e-6);
        // Between a 20 mm square prism and a 10 mm cylinder of the same height.
        assert!(b.volume < 400.0 * 30.0 && b.volume > std::f64::consts::PI * 25.0 * 30.0, "{}", b.volume);
        let pipe = build_part(&job(json!([
            {"type": "sketch", "id": "section", "entities": [{"type": "circle", "d": 6}, {"type": "circle", "d": 4}]},
            {"type": "sketch", "id": "route", "plane": "xz", "entities": [{"type": "line", "a": [0, 0], "b": [0, 30]}, {"type": "arc", "c": [10, 30], "r": 10, "start": 90, "end": 180}, {"type": "line", "a": [10, 40], "b": [30, 40]}]},
            {"type": "sweep", "id": "s", "sketch": "section", "path": {"sketch": "route"}},
        ])));
        assert!(pipe.error.is_none(), "{:?}", pipe.error);
        let ring = std::f64::consts::PI * (9.0 - 4.0);
        let length = 30.0 + std::f64::consts::FRAC_PI_2 * 10.0 + 20.0;
        assert!((pipe.volume - ring * length).abs() / (ring * length) < 0.03, "{} vs {}", pipe.volume, ring * length);
        let open = build_part(&job(json!([
            {"type": "sketch", "id": "bad", "entities": [{"type": "line", "a": [0, 0], "b": [10, 0]}]},
            {"type": "extrude", "id": "e", "sketch": "bad", "distance": 5},
        ])));
        assert!(open.error.unwrap().message.contains("open end"));
    }
}

#[cfg(test)]
mod constrained_sketch_tests {
    use super::*;
    use serde_json::json;

    fn plate(width: serde_json::Value, extra: serde_json::Value) -> PartJob {
        let mut constraints = json!([
            {"type": "horizontal", "line": "bottom"}, {"type": "horizontal", "line": "top"},
            {"type": "vertical", "line": "left"}, {"type": "vertical", "line": "right"},
            {"type": "fix", "point": "p1", "x": 0, "y": 0},
            {"type": "length", "line": "bottom", "value": width, "id": "width"},
            {"type": "length", "line": "left", "value": 20, "id": "height"},
            {"type": "concentric", "a": "hole", "b": "mid"},
            {"type": "diameter", "curve": "hole", "value": 6},
            {"type": "midpoint", "point": "mid", "line": "diag"},
        ]);
        constraints.as_array_mut().unwrap().extend(extra.as_array().unwrap().iter().cloned());
        PartJob {
            id: "p".into(),
            features: serde_json::from_value(json!([
                {"type": "sketch", "id": "s",
                 "points": [{"id": "p1", "x": 0.3, "y": -0.2}, {"id": "p2", "x": 38, "y": 1}, {"id": "p3", "x": 41, "y": 19}, {"id": "p4", "x": -1, "y": 22}, {"id": "mid", "x": 15, "y": 12}],
                 "curves": [{"type": "line", "id": "bottom", "a": "p1", "b": "p2"}, {"type": "line", "id": "right", "a": "p2", "b": "p3"}, {"type": "line", "id": "top", "a": "p3", "b": "p4"}, {"type": "line", "id": "left", "a": "p4", "b": "p1"},
                            {"type": "line", "id": "diag", "a": "p1", "b": "p3"}, {"type": "circle", "id": "hole", "c": "mid", "r": 2}],
                 "construction": ["diag"],
                 "constraints": constraints},
                {"type": "extrude", "id": "e", "sketch": "s", "distance": 5},
            ]))
            .unwrap(),
        }
    }

    #[test]
    fn a_sloppy_sketch_is_solved_by_its_constraints_before_it_is_extruded() {
        let b = build_part(&plate(json!(40), json!([])));
        assert!(b.error.is_none(), "{:?}", b.error);
        let want = (40.0 * 20.0 - std::f64::consts::PI * 9.0) * 5.0;
        assert!((b.volume - want).abs() < 0.05, "{} vs {want}", b.volume);
        assert!((b.bounds[3] - 40.0).abs() < 1e-6 && (b.bounds[4] - 20.0).abs() < 1e-6, "{:?}", b.bounds);
        let state = &b.sketches["s"];
        assert_eq!((state.status.as_str(), state.dof), ("fully_constrained", 0), "{state:?}");
    }

    #[test]
    fn conflicting_dimensions_stop_the_sketch_and_name_both() {
        let b = build_part(&plate(json!(40), json!([{"type": "length", "line": "top", "value": 50, "id": "top-width"}])));
        let e = b.error.unwrap();
        assert_eq!(e.feature, "s");
        assert!(e.message.contains("top-width") && e.message.contains("width"), "{}", e.message);
    }
}

#[cfg(test)]
mod drive_tests {
    use super::*;
    use serde_json::json;

    fn one(feature: serde_json::Value) -> PartBuilt {
        let started = std::time::Instant::now();
        let b = build_part(&PartJob { id: "p".into(), features: serde_json::from_value(json!([feature])).unwrap() });
        eprintln!("{}: {:.2} s, {:.1} cm³", b.built.first().map(String::as_str).unwrap_or("failed"), started.elapsed().as_secs_f64(), b.volume / 1000.0);
        b
    }

    #[test]
    fn bevel_gears_worms_wheels_pulleys_and_belts_build() {
        let bevel = one(json!({"type": "bevel_gear", "id": "b", "bevel": {"module": 2, "teeth": 20, "mate_teeth": 40, "bore": 6}}));
        assert!(bevel.error.is_none(), "{:?}", bevel.error);
        // A cone frustum's worth of material, smaller than the pitch cylinder round it.
        assert!(bevel.volume > 1000.0 && bevel.bounds[3] < 22.5, "{} {:?}", bevel.volume, bevel.bounds);
        let worm = one(json!({"type": "worm", "id": "w", "worm": {"module": 1.5, "length": 30, "bore": 4}}));
        assert!(worm.error.is_none(), "{:?}", worm.error);
        assert!((worm.bounds[5] - worm.bounds[2] - 30.0).abs() < 0.5, "{:?}", worm.bounds);
        let wheel = one(json!({"type": "worm_wheel", "id": "ww", "worm": {"module": 1.5}, "teeth": 30, "thickness": 8, "bore": 5}));
        assert!(wheel.error.is_none(), "{:?}", wheel.error);
        assert!((wheel.bounds[5] - wheel.bounds[2] - 8.0).abs() < 1e-3);
        let pulley = one(json!({"type": "pulley", "id": "p", "pulley": {"profile": "GT2", "teeth": 20, "belt_width": 6, "flanges": true, "bore": 5}}));
        assert!(pulley.error.is_none(), "{:?}", pulley.error);
        assert!((pulley.bounds[5] - 9.0).abs() < 1e-6, "{:?}", pulley.bounds);
        let belt = one(json!({"type": "belt", "id": "belt", "a": {"profile": "GT2", "teeth": 20, "belt_width": 6}, "b": {"profile": "GT2", "teeth": 40, "belt_width": 6}, "center_distance": 80}));
        assert!(belt.error.is_none(), "{:?}", belt.error);
        assert!(belt.bounds[3] > 80.0 && belt.bounds[3] < 100.0, "{:?}", belt.bounds);
    }
}

#[cfg(test)]
mod sheet_tests {
    use super::*;
    use serde_json::json;

    fn one(feature: serde_json::Value) -> PartBuilt {
        build_part(&PartJob { id: "p".into(), features: serde_json::from_value(json!([feature])).unwrap() })
    }

    #[test]
    fn a_bracket_and_a_tray_fold_on_the_kernel() {
        let spec = json!({"thickness": 1.5, "outline": [[0, 0], [40, 0], [40, 30], [0, 30]], "flanges": [{"edge": 0, "length": 20}], "holes": [{"kind": "circle", "c": [20, 15], "d": 4}]});
        let b = one(json!({"type": "sheet", "id": "s", "sheet": spec}));
        assert!(b.error.is_none(), "{:?}", b.error);
        let folded = mantis_design::sheet::fold(&serde_json::from_value(spec).unwrap()).unwrap();
        let want: f64 = folded.solids.iter().map(|s| s.volume()).sum::<f64>() - std::f64::consts::PI * 4.0 * 1.5;
        assert!((b.volume - want).abs() / want < 0.01, "{} vs {want}", b.volume);
        assert!((b.bounds[5] - 20.0).abs() < 1e-6, "the flange reaches 20 mm up: {:?}", b.bounds);
        assert_eq!(b.bodies, 1);
        let tray = one(json!({"type": "sheet", "id": "t", "sheet": {"thickness": 1.2, "outline": [[0, 0], [80, 0], [80, 50], [0, 50]],
            "flanges": [{"edge": 0, "length": 15}, {"edge": 1, "length": 15}, {"edge": 2, "length": 15}, {"edge": 3, "length": 15, "holes": [{"kind": "circle", "c": [25, 8], "d": 3}]}]}}));
        assert!(tray.error.is_none(), "{:?}", tray.error);
        assert_eq!(tray.bodies, 1);
        assert!((tray.bounds[5] - 15.0).abs() < 1e-6);
    }
}
