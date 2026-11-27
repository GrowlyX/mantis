//! The modelling operations, carried out on OpenCascade.
//!
//! A CAD program never holds geometry. It holds numbered handles, and every
//! call it makes arrives here as an operation name and a JSON argument. That
//! keeps the boundary with the script engine to one function, and means every
//! failure can be reported in words the program's author can act on.

use cadrum::{BSplineEnd, Boolean, DVec3, Edge, ProfileOrient, Solid, Tessellation};
use serde_json::{Value, json};

/// One value a program can hold: usually a single solid, but a cut can leave several.
pub type Shape = Vec<Solid>;

#[derive(Default)]
pub struct Kernel {
    pub shapes: Vec<Shape>,
    pub log: Vec<String>,
}

type Res<T> = Result<T, String>;

fn num(a: &Value, k: &str) -> Res<f64> {
    a.get(k).and_then(Value::as_f64).filter(|v| v.is_finite()).ok_or_else(|| format!("`{k}` must be a number"))
}

fn point(v: &Value) -> Res<DVec3> {
    let p: Vec<f64> = v.as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
    match p.as_slice() {
        [x, y, z] if x.is_finite() && y.is_finite() && z.is_finite() => Ok(DVec3::new(*x, *y, *z)),
        [x, y] if x.is_finite() && y.is_finite() => Ok(DVec3::new(*x, *y, 0.0)),
        _ => Err(format!("expected a point [x, y, z], got {v}")),
    }
}

fn vec3(a: &Value, k: &str) -> Res<DVec3> {
    point(a.get(k).unwrap_or(&Value::Null)).map_err(|e| format!("`{k}`: {e}"))
}

fn arr(v: DVec3) -> Value {
    json!([round(v.x), round(v.y), round(v.z)])
}

/// Keep numbers readable: geometry noise below a nanometre is not information.
fn round(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}

const FINE: Tessellation = Tessellation { deflection_linear: 0.05, deflection_angular: 0.35, relative_linear: false };
const COARSE: Tessellation = Tessellation { deflection_linear: 0.25, deflection_angular: 0.7, relative_linear: false };

/// The edges of one loop of a profile, in order.
fn loop_edges(segments: &Value) -> Res<Vec<Edge>> {
    let mut out = Vec::new();
    for s in segments.as_array().ok_or("a profile loop must be a list of segments")? {
        let fail = |e: cadrum::Error| format!("could not draw the profile: {e}");
        match s.get("k").and_then(Value::as_str).unwrap_or("") {
            "line" => out.push(Edge::line(vec3(s, "a")?, vec3(s, "b")?).map_err(fail)?),
            "arc" => out.push(Edge::arc_3pts(vec3(s, "a")?, vec3(s, "m")?, vec3(s, "b")?).map_err(fail)?),
            "circle" => {
                let axis = s.get("n").map(point).transpose()?.unwrap_or(DVec3::Z);
                out.push(Edge::circle(num(s, "r")?, axis).map_err(fail)?.translate(vec3(s, "c")?));
            }
            "spline" => {
                let pts: Vec<DVec3> = s.get("pts").and_then(Value::as_array).ok_or("a spline needs points")?.iter().map(point).collect::<Res<_>>()?;
                let end = if s.get("closed").and_then(Value::as_bool).unwrap_or(false) { BSplineEnd::Periodic } else { BSplineEnd::NotAKnot };
                out.push(Edge::bspline(&pts, end).map_err(fail)?);
            }
            other => return Err(format!("unknown profile segment `{other}`")),
        }
    }
    if out.is_empty() {
        return Err("the profile is empty".into());
    }
    Ok(out)
}

fn all_loops(a: &Value) -> Res<Vec<Edge>> {
    let mut out = Vec::new();
    for l in a.get("loops").and_then(Value::as_array).ok_or("a profile is needed")? {
        out.extend(loop_edges(l)?);
    }
    Ok(out)
}

fn length_of(e: &Edge) -> (f64, DVec3) {
    let pts = e.approximation_segments(Tessellation { deflection_linear: 0.01, deflection_angular: 0.1, relative_linear: false });
    let total: f64 = pts.windows(2).map(|w| (w[1] - w[0]).length()).sum();
    // The point half way along, by length.
    let (mut run, mut mid) = (0.0, pts.first().copied().unwrap_or(DVec3::ZERO));
    for w in pts.windows(2) {
        let step = (w[1] - w[0]).length();
        if run + step >= total / 2.0 && step > 0.0 {
            mid = w[0] + (w[1] - w[0]) * ((total / 2.0 - run) / step);
            break;
        }
        run += step;
    }
    (total, mid)
}

/// Bounding box of a shape.
pub fn bounds(shape: &[Solid]) -> [DVec3; 2] {
    let (mut lo, mut hi) = (DVec3::splat(f64::MAX), DVec3::splat(f64::MIN));
    for s in shape {
        let [a, b] = s.bounding_box();
        lo = lo.min(a);
        hi = hi.max(b);
    }
    [lo, hi]
}

pub fn volume(shape: &[Solid]) -> f64 {
    shape.iter().map(|s| s.volume()).sum()
}

/// Volume two shapes share. Their bounding boxes are compared first, which settles most pairs.
pub fn shared(a: &[Solid], b: &[Solid]) -> f64 {
    let ([alo, ahi], [blo, bhi]) = (bounds(a), bounds(b));
    if alo.cmpge(bhi).any() || blo.cmpge(ahi).any() {
        return 0.0;
    }
    let mut v = 0.0;
    for x in a {
        for y in b {
            if let Ok(common) = (Boolean::from(x) * y).build_vec() {
                v += volume(&common);
            }
        }
    }
    v
}

/// Triangles of a shape, outward facing.
pub fn triangles(shape: &[Solid], coarse: bool) -> Res<Vec<[[f32; 3]; 3]>> {
    let mesh = Solid::mesh(shape, if coarse { COARSE } else { FINE }).map_err(|e| format!("could not turn the solid into triangles: {e}"))?;
    let p = |i: usize| {
        let v = mesh.vertices[i];
        [v.x as f32, v.y as f32, v.z as f32]
    };
    Ok(mesh.indices.as_chunks::<3>().0.iter().map(|t| [p(t[0]), p(t[1]), p(t[2])]).collect())
}

pub fn step(shape: &[Solid]) -> Option<String> {
    let mut out = Vec::new();
    Solid::write_step(shape, &mut out).ok()?;
    String::from_utf8(out).ok()
}

impl Kernel {
    fn shape(&self, a: &Value, k: &str) -> Res<&Shape> {
        let id = a.get(k).and_then(Value::as_u64).ok_or_else(|| format!("`{k}` must be a solid"))? as usize;
        self.shapes.get(id).ok_or_else(|| "that solid does not exist".to_string())
    }

    fn keep(&mut self, shape: Shape, what: &str) -> Res<Value> {
        if shape.is_empty() {
            return Err(format!("{what} left nothing: the result has no volume"));
        }
        self.shapes.push(shape);
        Ok(json!(self.shapes.len() - 1))
    }

    /// Carry out one operation. The answer is JSON; an error is a sentence for the program's author.
    pub fn call(&mut self, op: &str, a: &Value) -> Res<Value> {
        match op {
            "log" => {
                self.log.push(a.get("text").and_then(Value::as_str).unwrap_or("").to_string());
                Ok(Value::Null)
            }
            "box" => {
                let (lo, hi) = (vec3(a, "min")?, vec3(a, "max")?);
                if (hi - lo).min_element() <= 1e-9 {
                    return Err(format!("a box needs a size above zero on every side, got {} x {} x {}", hi.x - lo.x, hi.y - lo.y, hi.z - lo.z));
                }
                self.keep(vec![Solid::cube(lo, hi)], "box")
            }
            "cylinder" => {
                let (r, h) = (num(a, "r")?, num(a, "h")?);
                if r <= 0.0 || h == 0.0 {
                    return Err(format!("a cylinder needs a diameter above zero and a height that is not zero, got d={} h={h}", r * 2.0));
                }
                let (base, up) = if h > 0.0 { (DVec3::ZERO, DVec3::Z * h) } else { (DVec3::Z * h, DVec3::Z * -h) };
                let solid = match a.get("r2").and_then(Value::as_f64) {
                    Some(r2) if (r2 - r).abs() > 1e-9 => Solid::cone(r, r2.max(0.0), up),
                    _ => Solid::cylinder(r, up),
                };
                self.keep(vec![solid.translate(base)], "cylinder")
            }
            "sphere" => self.keep(vec![Solid::sphere(num(a, "r")?)], "sphere"),
            "torus" => self.keep(vec![Solid::torus(num(a, "R")?, num(a, "r")?, DVec3::Z)], "torus"),
            "extrude" => {
                let dir = vec3(a, "dir")?;
                if dir.length() < 1e-9 {
                    return Err("extrude needs a height that is not zero".into());
                }
                let solid = Solid::extrude(&all_loops(a)?, dir).map_err(|e| format!("extrude failed: {e}. The outline must be one closed loop that does not cross itself, with any holes inside it"))?;
                self.keep(vec![solid], "extrude")
            }
            "revolve" => {
                let solid = Solid::revolve(&all_loops(a)?, vec3(a, "origin")?, vec3(a, "axis")?, num(a, "angle")?)
                    .map_err(|e| format!("revolve failed: {e}. The profile must be closed and lie on one side of the axis (x is the distance from the axis, so keep x at or above zero)"))?;
                self.keep(vec![solid], "revolve")
            }
            "loft" => {
                let sections: Vec<Vec<Edge>> = a.get("sections").and_then(Value::as_array).ok_or("loft needs sections")?.iter().map(loop_edges).collect::<Res<_>>()?;
                let solid = Solid::loft(sections.iter().map(|s| s.iter()), a.get("ruled").and_then(Value::as_bool).unwrap_or(false))
                    .map_err(|e| format!("loft failed: {e}. Give the sections in order of height, each a single closed outline"))?;
                self.keep(vec![solid], "loft")
            }
            "sweep" => {
                let path: Vec<DVec3> = a.get("path").and_then(Value::as_array).ok_or("sweep needs a path")?.iter().map(point).collect::<Res<_>>()?;
                let tangent = (path[1] - path[0]).try_normalize().ok_or("the first two points of the sweep path are the same")?;
                // Stand the profile square to the start of the path.
                let up = [DVec3::Z, DVec3::X, DVec3::Y].into_iter().min_by(|p, q| path.windows(2).map(|w| (w[1] - w[0]).normalize_or_zero().dot(*p).abs()).fold(0.0, f64::max).total_cmp(&path.windows(2).map(|w| (w[1] - w[0]).normalize_or_zero().dot(*q).abs()).fold(0.0, f64::max))).unwrap();
                let u = up.cross(tangent).normalize();
                let v = tangent.cross(u);
                let place = |p: DVec3| path[0] + u * p.x + v * p.y;
                let mut profile = Vec::new();
                for l in a.get("loops").and_then(Value::as_array).ok_or("sweep needs a profile")? {
                    let mut lifted = l.clone();
                    for s in lifted.as_array_mut().ok_or("bad profile")? {
                        for key in ["a", "b", "m", "c"] {
                            if let Some(p) = s.get(key).cloned() {
                                s[key] = arr(place(point(&p)?));
                            }
                        }
                        if let Some(pts) = s.get("pts").and_then(Value::as_array).cloned() {
                            s["pts"] = Value::Array(pts.iter().map(|p| point(p).map(|q| arr(place(q)))).collect::<Res<_>>()?);
                        }
                        if s.get("k").and_then(Value::as_str) == Some("circle") {
                            s["n"] = arr(tangent);
                        }
                    }
                    profile.extend(loop_edges(&lifted)?);
                }
                let fail = |e: cadrum::Error| format!("sweep failed: {e}. Keep the profile smaller than the tightest bend of the path");
                let smooth = a.get("smooth").and_then(Value::as_bool).unwrap_or(false) && path.len() > 2;
                // The real lines and arcs of a sketch, when given, so the spine has no kinks.
                let spine: Vec<Edge> = if let Some(segments) = a.get("segments").filter(|s| s.is_array()) {
                    loop_edges(segments)?
                } else if smooth {
                    vec![Edge::bspline(&path, BSplineEnd::NotAKnot).map_err(fail)?]
                } else {
                    path.windows(2).map(|w| Edge::line(w[0], w[1])).collect::<Result<_, _>>().map_err(fail)?
                };
                let orient = if path.len() == 2 { ProfileOrient::Fixed } else { ProfileOrient::Up(up) };
                self.keep(vec![Solid::sweep(&profile, &spine, orient).map_err(fail)?], "sweep")
            }
            "boolean" => {
                let first = self.shape(a, "a")?.clone();
                let mut others: Shape = Vec::new();
                for id in a.get("b").and_then(Value::as_array).ok_or("a boolean needs other solids")? {
                    others.extend(self.shapes.get(id.as_u64().unwrap_or(u64::MAX) as usize).ok_or("that solid does not exist")?.iter().cloned());
                }
                let kind = a.get("op").and_then(Value::as_str).unwrap_or("");
                let fail = |e: cadrum::Error| format!("{kind} failed in the geometry kernel: {e}. This usually means two faces lie exactly on top of each other; make the tool pass a little beyond the surface it cuts (0.01 mm is enough) rather than end on it");
                let mut out: Shape = Vec::new();
                match kind {
                    "union" => {
                        let mut acc = Boolean::from(&first[0]);
                        for s in first[1..].iter().chain(&others) {
                            acc = acc + s;
                        }
                        out = acc.build_vec().map_err(fail)?;
                    }
                    "cut" => {
                        for s in &first {
                            let mut acc = Boolean::from(s);
                            for t in &others {
                                acc = acc - t;
                            }
                            out.extend(acc.build_vec().map_err(fail)?);
                        }
                    }
                    "intersect" => {
                        for s in &first {
                            for t in &others {
                                out.extend((Boolean::from(s) * t).build_vec().map_err(fail)?);
                            }
                        }
                    }
                    other => return Err(format!("unknown boolean `{other}`")),
                }
                // Merge faces the operation split, so later edge selections see whole edges.
                let out: Shape = out.into_iter().filter(|s| s.volume() > 1e-9).map(|s| s.clean().unwrap_or(s)).collect();
                self.keep(out, kind)
            }
            "transform" => {
                let shape = self.shape(a, "id")?.clone();
                let moved: Shape = match a.get("kind").and_then(Value::as_str).unwrap_or("") {
                    "translate" => {
                        let v = vec3(a, "v")?;
                        shape.into_iter().map(|s| s.translate(v)).collect()
                    }
                    "rotate" => {
                        let (origin, axis, angle) = (vec3(a, "origin")?, vec3(a, "axis")?, num(a, "angle")?);
                        if axis.length() < 1e-9 {
                            return Err("rotate needs an axis that is not zero".into());
                        }
                        shape.into_iter().map(|s| s.rotate(origin, axis, angle)).collect()
                    }
                    "mirror" => {
                        let (origin, normal) = (vec3(a, "origin")?, vec3(a, "normal")?);
                        shape.into_iter().map(|s| s.mirror(origin, normal)).collect()
                    }
                    "scale" => {
                        let (center, factor) = (vec3(a, "center")?, num(a, "factor")?);
                        if factor <= 0.0 {
                            return Err("scale needs a factor above zero".into());
                        }
                        shape.into_iter().map(|s| s.scale(center, factor)).collect()
                    }
                    other => return Err(format!("unknown transform `{other}`")),
                };
                self.keep(moved, "transform")
            }
            "fillet" | "chamfer" => {
                let shape = self.shape(a, "id")?.clone();
                let size = num(a, if op == "fillet" { "r" } else { "d" })?;
                if size <= 0.0 {
                    return Err(format!("{op} needs a size above zero, got {size}"));
                }
                let wanted: Vec<usize> = a.get("edges").and_then(Value::as_array).map(|l| l.iter().filter_map(|v| v.as_u64().map(|x| x as usize)).collect()).unwrap_or_default();
                let (mut base, mut out, mut shortest) = (0, Vec::new(), f64::MAX);
                for s in &shape {
                    let picked: Vec<&Edge> = s.iter_edge().enumerate().filter(|(i, _)| wanted.contains(&(base + i))).map(|x| x.1).collect();
                    base += s.iter_edge().count();
                    if picked.is_empty() {
                        out.push(s.clone());
                        continue;
                    }
                    shortest = picked.iter().map(|e| length_of(e).0).fold(shortest, f64::min);
                    let made = if op == "fillet" { s.fillet_edges(size, picked.iter().copied()) } else { s.chamfer_edges(size, picked.iter().copied()) };
                    out.push(made.map_err(|e| {
                        let [lo, hi] = s.bounding_box();
                        let d = hi - lo;
                        format!(
                            "{op} of {size} mm failed on {} edge(s): {e}. The solid is {:.2} x {:.2} x {:.2} mm and the shortest edge chosen is {shortest:.2} mm. The {op} has to fit: it cannot be wider than the faces beside each edge, and where chosen edges meet at a corner all of them must have room. Try a size under {:.2} mm, choose fewer edges (for example only \"|z\" or only \">z\"), or apply it before cutting small features into the solid.",
                            picked.len(),
                            d.x,
                            d.y,
                            d.z,
                            (d.min_element() / 2.0).min(shortest / 2.0) * 0.9
                        )
                    })?);
                }
                self.keep(out, op)
            }
            "shell" => {
                let shape = self.shape(a, "id")?.clone();
                let t = num(a, "t")?;
                if t <= 0.0 {
                    return Err(format!("shell needs a wall thickness above zero, got {t}"));
                }
                let wanted: Vec<usize> = a.get("faces").and_then(Value::as_array).map(|l| l.iter().filter_map(|v| v.as_u64().map(|x| x as usize)).collect()).unwrap_or_default();
                let (mut base, mut out) = (0, Vec::new());
                for s in &shape {
                    let open: Vec<_> = s.iter_face().enumerate().filter(|(i, _)| wanted.contains(&(base + i))).map(|x| x.1).collect();
                    base += s.iter_face().count();
                    let [lo, hi] = s.bounding_box();
                    out.push(s.shell(-t, open).map_err(|e| {
                        format!("shell with {t} mm walls failed: {e}. The solid is {:.2} x {:.2} x {:.2} mm. Walls must be thinner than half its smallest dimension and thinner than any inside corner radius. A shell also fails on solids with many small features: hollow the plain shape first, then add bosses and cut holes.", hi.x - lo.x, hi.y - lo.y, hi.z - lo.z)
                    })?);
                }
                self.keep(out, "shell")
            }
            "offset" => {
                let shape = self.shape(a, "id")?.clone();
                let d = num(a, "d")?;
                let wanted: Option<Vec<usize>> = a.get("faces").and_then(Value::as_array).map(|l| l.iter().filter_map(|v| v.as_u64().map(|x| x as usize)).collect());
                let (mut base, mut out) = (0, Vec::new());
                for s in &shape {
                    let faces: Vec<_> = s.iter_face().enumerate().filter(|(i, _)| wanted.as_ref().is_none_or(|w| w.contains(&(base + i)))).map(|x| x.1).collect();
                    base += s.iter_face().count();
                    out.push(if faces.is_empty() { s.clone() } else { s.offset(d, faces).map_err(|e| format!("offset by {d} mm failed: {e}. Shrinking by more than half the thinnest wall, or growing until a slot closes, cannot work"))? });
                }
                self.keep(out, "offset")
            }
            "edges" => {
                let mut list = Vec::new();
                for e in self.shape(a, "id")?.iter().flat_map(|s| s.iter_edge()) {
                    let (start, end) = (e.start_point(), e.end_point());
                    let (len, mid) = length_of(e);
                    let chord = (end - start).length();
                    list.push(json!({"i": list.len(), "a": arr(start), "b": arr(end), "m": arr(mid), "len": round(len), "line": chord > 1e-9 && (len - chord).abs() < 1e-6, "closed": chord < 1e-7 && len > 1e-7}));
                }
                Ok(Value::Array(list))
            }
            "faces" => {
                let mut list = Vec::new();
                for f in self.shape(a, "id")?.iter().flat_map(|s| s.iter_face()) {
                    let center = f.center();
                    let (kind, radius) = match f.surface().map(|s| s.kind) {
                        Some(cadrum::common::surface::SurfaceKind::Plane) => ("plane", None),
                        Some(cadrum::common::surface::SurfaceKind::Cylinder { radius }) => ("cylinder", Some(radius)),
                        Some(cadrum::common::surface::SurfaceKind::Cone { radius, .. }) => ("cone", Some(radius)),
                        Some(cadrum::common::surface::SurfaceKind::Sphere { radius }) => ("sphere", Some(radius)),
                        Some(cadrum::common::surface::SurfaceKind::Torus { major_radius, .. }) => ("torus", Some(major_radius)),
                        None => ("freeform", None),
                    };
                    list.push(json!({"i": list.len(), "center": arr(center), "area": round(f.area()), "normal": arr(f.project(center).1), "kind": kind, "radius": radius.map(round)}));
                }
                Ok(Value::Array(list))
            }
            "bounds" => {
                let [lo, hi] = bounds(self.shape(a, "id")?);
                Ok(json!({"min": arr(lo), "max": arr(hi)}))
            }
            "volume" => Ok(json!(round(volume(self.shape(a, "id")?)))),
            "count" => Ok(json!(self.shape(a, "id")?.len())),
            "center" => {
                let shape = self.shape(a, "id")?;
                let total = volume(shape);
                Ok(arr(shape.iter().map(|s| s.center() * s.volume()).sum::<DVec3>() / total.max(1e-12)))
            }
            "contains" => {
                let p = vec3(a, "p")?;
                Ok(json!(self.shape(a, "id")?.iter().any(|s| s.contains(p))))
            }
            other => Err(format!("unknown operation `{other}`")),
        }
    }
}
