"use strict";
// The modelling API a CAD program is written against. Everything here is
// ordinary JavaScript over one native entry point, `__k(op, json)`, which
// carries out a kernel operation and answers with JSON.
//
// Lengths are millimetres and angles are degrees. Points are [x, y, z].

const __call = (op, args) => {
  const r = JSON.parse(__k(op, JSON.stringify(args === undefined ? {} : args)));
  if (r.error !== undefined) throw new Error(r.error);
  return r.ok;
};
const __num = (v, what) => {
  if (typeof v !== "number" || !Number.isFinite(v)) throw new Error(`${what} must be a number, got ${v === undefined ? "nothing" : JSON.stringify(v)}`);
  return v;
};
const __v3 = (a, b, c, what = "point") => {
  const v = Array.isArray(a) ? [a[0], a[1], a[2] === undefined ? 0 : a[2]] : [a === undefined ? 0 : a, b === undefined ? 0 : b, c === undefined ? 0 : c];
  v.forEach((n, i) => __num(n, `${what}[${i}]`));
  return v;
};
const __AXES = { x: [1, 0, 0], y: [0, 1, 0], z: [0, 0, 1], "+x": [1, 0, 0], "+y": [0, 1, 0], "+z": [0, 0, 1], "-x": [-1, 0, 0], "-y": [0, -1, 0], "-z": [0, 0, -1] };
const __axis = (a, what = "axis") => {
  if (typeof a === "string") {
    const v = __AXES[a.toLowerCase()];
    if (!v) throw new Error(`${what} must be "x", "y", "z" or a vector, got "${a}"`);
    return v;
  }
  return __v3(a, undefined, undefined, what);
};
const __dot = (a, b) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
const __len = (a) => Math.sqrt(__dot(a, a));
const __rad = (deg) => (deg * Math.PI) / 180;

// Selecting edges and faces ---------------------------------------------------

const __TOL = 1e-3;
const __edgeTests = (solid) => {
  let box;
  const bounds = () => box || (box = solid.bounds());
  const idx = { x: 0, y: 1, z: 2 };
  const onPlane = (e, k, value) => [e.start, e.end, e.mid].every((p) => Math.abs(p[k] - value) < __TOL);
  return {
    token(t) {
      const m = /^([|#<>])([xyz])$/.exec(t);
      if (m) {
        const [, op, ax] = m, k = idx[ax], a = __AXES[ax];
        if (op === "|") return (e) => e.line && Math.abs(__dot(e.dir, a)) > 0.9999;
        if (op === "#") return (e) => Math.abs(e.start[k] - e.end[k]) < __TOL && Math.abs(e.start[k] - e.mid[k]) < __TOL;
        if (op === ">") return (e) => onPlane(e, k, bounds().max[k]);
        return (e) => onPlane(e, k, bounds().min[k]);
      }
      if (t === "line" || t === "straight") return (e) => e.line;
      if (t === "curved") return (e) => !e.line;
      if (t === "closed") return (e) => e.closed;
      throw new Error(`unknown edge selector "${t}". Use |z (parallel to z), #z (lying in a plane across z), >z or <z (on the highest or lowest z), line, curved, closed, an object, or a function`);
    },
    object(o) {
      const tests = [];
      for (const [key, value] of Object.entries(o)) {
        if (key === "parallel") { const a = __axis(value); tests.push((e) => e.line && Math.abs(__dot(e.dir, a)) > 0.9999); }
        else if (key === "across") { const k = idx[value]; tests.push((e) => Math.abs(e.start[k] - e.end[k]) < __TOL && Math.abs(e.start[k] - e.mid[k]) < __TOL); }
        else if (key === "max") { const k = idx[value]; tests.push((e) => onPlane(e, k, bounds().max[k])); }
        else if (key === "min") { const k = idx[value]; tests.push((e) => onPlane(e, k, bounds().min[k])); }
        else if (key === "x" || key === "y" || key === "z") { const k = idx[key]; tests.push((e) => onPlane(e, k, value)); }
        else if (key === "inside") { const { min, max } = value; tests.push((e) => [e.start, e.end, e.mid].every((p) => p.every((c, i) => c >= min[i] - __TOL && c <= max[i] + __TOL))); }
        else if (key === "near") { const r = value.r === undefined ? 0.5 : value.r; tests.push((e) => __len([e.mid[0] - value.point[0], e.mid[1] - value.point[1], e.mid[2] - value.point[2]]) <= r); }
        else if (key === "line") tests.push((e) => e.line === value);
        else if (key === "closed") tests.push((e) => e.closed === value);
        else if (key === "minLength") tests.push((e) => e.length >= value);
        else if (key === "maxLength") tests.push((e) => e.length <= value);
        else throw new Error(`unknown edge selector key "${key}". Keys: parallel, across, max, min, x, y, z, inside, near, line, closed, minLength, maxLength`);
      }
      return (e) => tests.every((t) => t(e));
    },
  };
};
const __faceTests = (solid) => {
  let box;
  const bounds = () => box || (box = solid.bounds());
  const idx = { x: 0, y: 1, z: 2 };
  return {
    token(t) {
      const m = /^([|<>+-])([xyz])$/.exec(t);
      if (m) {
        const [, op, ax] = m, k = idx[ax], a = __AXES[ax];
        if (op === ">") return (f) => f.kind === "plane" && Math.abs(f.center[k] - bounds().max[k]) < __TOL;
        if (op === "<") return (f) => f.kind === "plane" && Math.abs(f.center[k] - bounds().min[k]) < __TOL;
        if (op === "+") return (f) => f.kind === "plane" && __dot(f.normal, a) > 0.9999;
        if (op === "-") return (f) => f.kind === "plane" && __dot(f.normal, a) < -0.9999;
        return (f) => Math.abs(__dot(f.normal, a)) < 1e-3;
      }
      if (["plane", "cylinder", "cone", "sphere", "torus", "freeform"].includes(t)) return (f) => f.kind === t;
      throw new Error(`unknown face selector "${t}". Use >z or <z (the flat face at the highest or lowest z), +z or -z (flat faces facing that way), |z (faces standing parallel to z), plane, cylinder, an object, or a function`);
    },
    object(o) {
      const tests = [];
      for (const [key, value] of Object.entries(o)) {
        if (key === "facing") { const a = __axis(value); tests.push((f) => __dot(f.normal, a) > 0.9999); }
        else if (key === "kind") tests.push((f) => f.kind === value);
        else if (key === "x" || key === "y" || key === "z") { const k = idx[key]; tests.push((f) => Math.abs(f.center[k] - value) < __TOL); }
        else if (key === "near") { const r = value.r === undefined ? 0.5 : value.r; tests.push((f) => __len([f.center[0] - value.point[0], f.center[1] - value.point[1], f.center[2] - value.point[2]]) <= r); }
        else if (key === "minArea") tests.push((f) => f.area >= value);
        else if (key === "maxArea") tests.push((f) => f.area <= value);
        else throw new Error(`unknown face selector key "${key}". Keys: facing, kind, x, y, z, near, minArea, maxArea`);
      }
      return (f) => tests.every((t) => t(f));
    },
  };
};
const __pick = (items, sel, tests) => {
  if (sel === undefined || sel === null || sel === "all") return items;
  if (typeof sel === "function") return items.filter(sel);
  if (Array.isArray(sel)) return sel;
  if (typeof sel === "string") {
    const all = sel.trim().split(/\s+/).map((t) => tests.token(t));
    return items.filter((e) => all.every((t) => t(e)));
  }
  if (typeof sel === "object") return items.filter(tests.object(sel));
  throw new Error(`a selector must be a string, an object, a function or a list, got ${typeof sel}`);
};

// Solids ----------------------------------------------------------------------

class Solid {
  constructor(id) { this.id = id; }

  // Booleans. Each takes one or more solids, or lists of them.
  union(...others) { return __bool("union", this, others); }
  add(...others) { return __bool("union", this, others); }
  cut(...others) { return __bool("cut", this, others); }
  subtract(...others) { return __bool("cut", this, others); }
  intersect(...others) { return __bool("intersect", this, others); }

  // Placement.
  translate(x, y, z) { return new Solid(__call("transform", { id: this.id, kind: "translate", v: __v3(x, y, z, "translate") })); }
  move(x, y, z) { return this.translate(x, y, z); }
  rotate(deg, axis = "z", origin = [0, 0, 0]) { return new Solid(__call("transform", { id: this.id, kind: "rotate", angle: __rad(__num(deg, "rotate: angle")), axis: __axis(axis), origin: __v3(origin) })); }
  rotateX(deg, origin) { return this.rotate(deg, "x", origin); }
  rotateY(deg, origin) { return this.rotate(deg, "y", origin); }
  rotateZ(deg, origin) { return this.rotate(deg, "z", origin); }
  mirror(normal = "x", origin = [0, 0, 0]) { return new Solid(__call("transform", { id: this.id, kind: "mirror", normal: __axis(normal), origin: __v3(origin) })); }
  scale(factor, center = [0, 0, 0]) { return new Solid(__call("transform", { id: this.id, kind: "scale", factor: __num(factor, "scale: factor"), center: __v3(center) })); }

  // Features.
  fillet(radius, edges) {
    const picked = __pick(this.edges(), edges, __edgeTests(this));
    if (!picked.length) throw new Error("fillet: the selector matched no edges. Call .edges() to see what the solid has");
    return new Solid(__call("fillet", { id: this.id, r: __num(radius, "fillet: radius"), edges: picked.map((e) => e.i) }));
  }
  chamfer(distance, edges) {
    const picked = __pick(this.edges(), edges, __edgeTests(this));
    if (!picked.length) throw new Error("chamfer: the selector matched no edges. Call .edges() to see what the solid has");
    return new Solid(__call("chamfer", { id: this.id, d: __num(distance, "chamfer: distance"), edges: picked.map((e) => e.i) }));
  }
  // Hollow the solid, leaving walls `thickness` thick inside its present surface. `open` picks
  // faces to remove so the hollow is open there; with none it is a sealed void.
  shell(thickness, open) {
    const faces = open === undefined ? [] : __pick(this.faces(), open, __faceTests(this));
    if (open !== undefined && !faces.length) throw new Error("shell: the selector for open faces matched none. Call .faces() to see what the solid has");
    return new Solid(__call("shell", { id: this.id, t: __num(thickness, "shell: thickness"), faces: faces.map((f) => f.i) }));
  }
  // Move faces along their normals: every face (grow or shrink the whole solid) or the ones picked.
  offset(distance, faces) {
    const picked = faces === undefined ? null : __pick(this.faces(), faces, __faceTests(this));
    if (picked && !picked.length) throw new Error("offset: the selector matched no faces");
    return new Solid(__call("offset", { id: this.id, d: __num(distance, "offset: distance"), faces: picked ? picked.map((f) => f.i) : null }));
  }

  // Measurements.
  edges(sel) {
    const all = __call("edges", { id: this.id }).map((e) => {
      const d = [e.b[0] - e.a[0], e.b[1] - e.a[1], e.b[2] - e.a[2]], n = __len(d);
      return { i: e.i, start: e.a, end: e.b, mid: e.m, length: e.len, line: e.line, closed: e.closed, dir: n > 1e-9 ? [d[0] / n, d[1] / n, d[2] / n] : [0, 0, 0] };
    });
    return __pick(all, sel, __edgeTests(this));
  }
  faces(sel) { return __pick(__call("faces", { id: this.id }), sel, __faceTests(this)); }
  bounds() {
    const b = __call("bounds", { id: this.id });
    return { min: b.min, max: b.max, size: [b.max[0] - b.min[0], b.max[1] - b.min[1], b.max[2] - b.min[2]], center: [(b.min[0] + b.max[0]) / 2, (b.min[1] + b.max[1]) / 2, (b.min[2] + b.max[2]) / 2] };
  }
  volume() { return __call("volume", { id: this.id }); }
  centerOfMass() { return __call("center", { id: this.id }); }
  contains(x, y, z) { return __call("contains", { id: this.id, p: __v3(x, y, z) }); }
  // How many separate bodies it is made of. A part should usually be one.
  count() { return __call("count", { id: this.id }); }
}

const __ids = (list, what) => list.flat(Infinity).map((s) => {
  if (!(s instanceof Solid)) throw new Error(`${what} takes solids, got ${s instanceof Profile ? "a 2D profile (extrude it first)" : typeof s}`);
  return s.id;
});
const __bool = (op, a, others) => {
  const b = __ids(others, op);
  if (!b.length) return a;
  return new Solid(__call("boolean", { op, a: a.id, b }));
};
// The union of several solids.
const union = (...solids) => { const list = solids.flat(Infinity); if (!list.length) throw new Error("union needs at least one solid"); return list[0].union(list.slice(1)); };

// Primitives. All are centred on the origin in x and y and sit on z = 0.
const box = (w, l, h) => {
  __num(w, "box: width"); __num(l, "box: length"); __num(h, "box: height");
  return new Solid(__call("box", { min: [-w / 2, -l / 2, 0], max: [w / 2, l / 2, h] }));
};
// A box between two opposite corners.
const boxBetween = (a, b) => new Solid(__call("box", { min: __v3(a), max: __v3(b) }));
// A cylinder of diameter `d`, or a cone when `d2` (the top diameter) is given.
const cylinder = (d, h, d2) => new Solid(__call("cylinder", { r: __num(d, "cylinder: diameter") / 2, h: __num(h, "cylinder: height"), r2: d2 === undefined ? null : __num(d2, "cylinder: top diameter") / 2 }));
const sphere = (d) => new Solid(__call("sphere", { r: __num(d, "sphere: diameter") / 2 }));
// A ring: `d` is the diameter of the ring's centre line, `tube` the diameter of its section.
const torus = (d, tube) => new Solid(__call("torus", { R: __num(d, "torus: diameter") / 2, r: __num(tube, "torus: tube diameter") / 2 }));

// 2D profiles ------------------------------------------------------------------

const __map2 = (seg, f) => {
  if (seg.k === "line") return { k: "line", a: f(seg.a), b: f(seg.b) };
  if (seg.k === "arc") return { k: "arc", a: f(seg.a), m: f(seg.m), b: f(seg.b) };
  if (seg.k === "circle") return { k: "circle", c: f(seg.c), r: seg.r };
  return { k: "spline", pts: seg.pts.map(f), closed: seg.closed };
};

// A flat outline in the xy plane: one outer loop and any number of holes.
class Profile {
  constructor(loops, remake) { this.loops = loops; this.remake = remake || null; this.shift = [0, 0]; this.turn = 0; }
  __with(loops, f) { const p = new Profile(loops, this.remake); p.shift = this.shift; p.turn = this.turn; if (f) f(p); return p; }
  translate(x, y) {
    const [dx, dy] = Array.isArray(x) ? x : [x, y === undefined ? 0 : y];
    __num(dx, "translate: x"); __num(dy, "translate: y");
    return this.__with(this.loops.map((l) => l.map((s) => __map2(s, (p) => [p[0] + dx, p[1] + dy]))), (p) => { p.shift = [this.shift[0] + dx, this.shift[1] + dy]; });
  }
  move(x, y) { return this.translate(x, y); }
  // Turn about the origin.
  rotate(deg) {
    const a = __rad(__num(deg, "rotate: angle")), c = Math.cos(a), s = Math.sin(a), f = (p) => [p[0] * c - p[1] * s, p[0] * s + p[1] * c];
    return this.__with(this.loops.map((l) => l.map((seg) => __map2(seg, f))), (p) => { p.shift = f(this.shift); p.turn = this.turn + deg; });
  }
  // Remove other profiles from this one: each becomes a hole. They must lie inside it.
  cut(...holes) { return this.__with([...this.loops, ...holes.flat(Infinity).map((h) => h.loops[0])]); }
  // The same shape grown by `d` all round (shrunk when negative). Works for circle, rect, slot and ngon.
  offset(d) {
    if (!this.remake) throw new Error("offset works on circle, rect, slot and ngon profiles. For a free outline, draw the larger one, or extrude and use Solid.offset");
    if (this.loops.length > 1) throw new Error("offset: offset the outline before cutting holes in it");
    return this.remake(__num(d, "offset: distance")).rotate(this.turn).translate(this.shift);
  }
  extrude(height, z) { return extrude(this, height, z); }
}

const __closed = (pts) => pts.map((p, i) => ({ k: "line", a: p, b: pts[(i + 1) % pts.length] }));
const circle = (d) => {
  __num(d, "circle: diameter");
  if (d <= 0) throw new Error(`circle: diameter must be above zero, got ${d}`);
  return new Profile([[{ k: "circle", c: [0, 0], r: d / 2 }]], (g) => circle(d + 2 * g));
};
// A rectangle centred on the origin, with corner radius `r`.
const rect = (w, l, r = 0) => {
  __num(w, "rect: width"); __num(l, "rect: length"); __num(r, "rect: corner radius");
  if (w <= 0 || l <= 0) throw new Error(`rect: width and length must be above zero, got ${w} x ${l}`);
  const remake = (g) => rect(w + 2 * g, l + 2 * g, Math.max(0, r + g));
  const [hw, hl] = [w / 2, l / 2], rr = Math.min(r, hw, hl);
  if (rr < 1e-6) return new Profile([__closed([[-hw, -hl], [hw, -hl], [hw, hl], [-hw, hl]])], remake);
  if (Math.abs(rr - hw) < 1e-9 && Math.abs(rr - hl) < 1e-9) return new Profile([[{ k: "circle", c: [0, 0], r: rr }]], remake);
  const k = rr * (1 - Math.SQRT1_2), segs = [];
  const corner = (cx, cy, sx, sy, first) => {
    // The arc of one corner, from the edge it leaves to the edge it meets.
    const a = first ? [cx + sx * rr, cy] : [cx, cy + sy * rr], b = first ? [cx, cy + sy * rr] : [cx + sx * rr, cy];
    return { k: "arc", a, m: [cx + sx * (rr - k), cy + sy * (rr - k)], b };
  };
  const pts = [
    [[-hw + rr, -hl], [hw - rr, -hl]], corner(hw - rr, -hl + rr, 1, -1, false),
    [[hw, -hl + rr], [hw, hl - rr]], corner(hw - rr, hl - rr, 1, 1, true),
    [[hw - rr, hl], [-hw + rr, hl]], corner(-hw + rr, hl - rr, -1, 1, false),
    [[-hw, hl - rr], [-hw, -hl + rr]], corner(-hw + rr, -hl + rr, -1, -1, true),
  ];
  for (const p of pts) {
    if (Array.isArray(p)) { if (__len([p[0][0] - p[1][0], p[0][1] - p[1][1], 0]) > 1e-9) segs.push({ k: "line", a: p[0], b: p[1] }); }
    else segs.push(p);
  }
  return new Profile([segs], remake);
};
// A stadium: a rectangle `length` long overall with fully rounded ends of diameter `d`, lying along x.
const slot = (length, d) => rect(Math.max(length, d), d, d / 2);
// A regular polygon with `n` sides, `d` across its corners.
const ngon = (n, d) => {
  const pts = [];
  for (let i = 0; i < n; i++) pts.push([(d / 2) * Math.cos((2 * Math.PI * i) / n), (d / 2) * Math.sin((2 * Math.PI * i) / n)]);
  return new Profile([__closed(pts)], (g) => ngon(n, d + (2 * g) / Math.cos(Math.PI / n)));
};
// A closed outline through the given [x, y] points, joined by straight lines.
const polygon = (points) => {
  if (!Array.isArray(points) || points.length < 3) throw new Error("polygon needs at least three [x, y] points");
  return new Profile([__closed(points.map((p) => [__num(p[0], "polygon: x"), __num(p[1], "polygon: y")]))]);
};
// An outline drawn segment by segment: path([x, y]).lineTo([x, y]).arcTo(mid, end).splineTo([p, p, ...]).close()
const path = (start) => {
  const segs = [];
  let at = [__num(start[0], "path: x"), __num(start[1], "path: y")];
  const first = at;
  const b = {
    lineTo(p) { segs.push({ k: "line", a: at, b: p }); at = p; return b; },
    arcTo(mid, end) { segs.push({ k: "arc", a: at, m: mid, b: end }); at = end; return b; },
    splineTo(points) { segs.push({ k: "spline", pts: [at, ...points], closed: false }); at = points[points.length - 1]; return b; },
    close() {
      if (__len([at[0] - first[0], at[1] - first[1], 0]) > 1e-9) segs.push({ k: "line", a: at, b: first });
      return new Profile([segs]);
    },
  };
  return b;
};

const __lift = (profile, z, plane) => profile.loops.map((l) => l.map((s) => {
  const f = plane === "xz" ? (p) => [p[0], 0, p[1]] : (p) => [p[0], p[1], z];
  const out = __map2(s, f);
  if (s.k === "circle") out.n = plane === "xz" ? [0, 1, 0] : [0, 0, 1];
  return out;
}));
const __profile = (p, what) => { if (!(p instanceof Profile)) throw new Error(`${what} takes a 2D profile (circle, rect, slot, ngon, polygon, path), got ${p instanceof Solid ? "a solid" : typeof p}`); return p; };

// Carry a profile straight up by `height`, starting at `z`. A negative height goes down.
const extrude = (profile, height, z = 0) => new Solid(__call("extrude", { loops: __lift(__profile(profile, "extrude"), __num(z, "extrude: z")), dir: [0, 0, __num(height, "extrude: height")] }));
// Spin a profile about the z axis. The profile is drawn with x as the distance from the axis and y as height.
const revolve = (profile, deg = 360) => new Solid(__call("revolve", { loops: __lift(__profile(profile, "revolve"), 0, "xz"), origin: [0, 0, 0], axis: [0, 0, 1], angle: __rad(__num(deg, "revolve: angle")) }));
// A solid through a stack of outlines: loft([[profile, z], [profile, z], ...]). `ruled` joins them with flat sides instead of a smooth skin.
const loft = (sections, ruled = false) => {
  if (!Array.isArray(sections) || sections.length < 2) throw new Error("loft needs at least two [profile, z] sections");
  return new Solid(__call("loft", { sections: sections.map(([p, z]) => __lift(__profile(p, "loft"), __num(z, "loft: z"))[0]), ruled }));
};
// Carry a profile along a path of [x, y, z] points. The profile is drawn about the origin and is
// stood square to the start of the path. `smooth` runs a curve through the points instead of straight lines.
const sweep = (profile, points, smooth = false) => {
  if (!Array.isArray(points) || points.length < 2) throw new Error("sweep needs a path of at least two [x, y, z] points");
  return new Solid(__call("sweep", { loops: __profile(profile, "sweep").loops, path: points.map((p) => __v3(p)), smooth }));
};

// What the program produces ----------------------------------------------------

const __out = { parts: [], screws: [], notes: [], params: [], hardware: [], interior: null };

// Declare a finished part. `options`: material, process ("3d_print" | "laser_cut" | "cnc"), color,
// heldBy {to, with}, over [names of board parts it is allowed to overlap], explode (millimetres it moves along z
// in an exploded view, negative for down; by default 15 away from the board).
const part = (name, solid, options = {}) => {
  if (typeof name !== "string" || !name.trim()) throw new Error("part needs a name");
  if (!(solid instanceof Solid)) throw new Error(`part "${name}" needs a solid, got ${solid instanceof Profile ? "a 2D profile (extrude it first)" : typeof solid}`);
  if (__out.parts.some((p) => p.name === name)) throw new Error(`there are two parts called "${name}"; give each its own name`);
  __out.parts.push({ name, id: solid.id, options });
  return solid;
};
// Declare a screw to buy and fit. `at` is the point under the middle of its head; `dir` is which way it points.
const screw = (spec) => {
  const s = { thread: spec.thread, head: spec.head || "socket", length: __num(spec.length, "screw: length"), at: __v3(spec.at, undefined, undefined, "screw: at"), dir: spec.dir || "down" };
  if (!threads[s.thread]) throw new Error(`screw: unknown thread "${s.thread}". Known: ${Object.keys(threads).join(", ")}`);
  if (!["down", "up"].includes(s.dir)) throw new Error(`screw: dir must be "down" or "up", got "${s.dir}"`);
  if (!["socket", "pan", "countersunk"].includes(s.head)) throw new Error(`screw: head must be socket, pan or countersunk, got "${s.head}"`);
  __out.screws.push(s);
  return s;
};
// Something else to buy for the assembly: heat-set inserts, nuts, magnets, feet.
const hardware = (item, quantity = 1) => { __out.hardware.push({ item: String(item), qty: quantity }); };
// A remark for the user and the order sheet.
const note = (text) => { __out.notes.push(String(text)); };
// The space inside the case that loose wires must stay within.
const interior = (min, max) => { __out.interior = { min: __v3(min), max: __v3(max) }; };
// A named number the user can change without rewriting the program. Returns the value in force.
const param = (name, value, options = {}) => {
  __num(value, `param "${name}"`);
  if (__out.params.some((p) => p.name === name)) throw new Error(`there are two params called "${name}"`);
  const chosen = Object.prototype.hasOwnProperty.call(__params, name) ? __params[name] : value;
  __out.params.push({ name, value: chosen, default: value, min: options.min === undefined ? null : options.min, max: options.max === undefined ? null : options.max, step: options.step === undefined ? null : options.step, unit: options.unit || "mm", label: options.label || name });
  return chosen;
};
const print = (...args) => { __call("log", { text: args.map((a) => (typeof a === "string" ? a : JSON.stringify(a))).join(" ") }); };
const console = { log: print, warn: print, error: print };

// Board helpers ---------------------------------------------------------------

// The board's outline as a profile, in board coordinates, grown by `grow` all round.
board.outline = (grow = 0) => rect(board.width + 2 * grow, board.length + 2 * grow, Math.max(0, board.radius + grow)).translate(board.width / 2, board.length / 2);
// A component by reference designator, or an off-board item by name. Throws when there is none.
board.part = (ref) => {
  const p = board.parts.find((x) => x.ref === ref) || board.items.find((x) => x.name === ref);
  if (!p) throw new Error(`the board has no part or item called "${ref}". Parts: ${board.parts.map((x) => x.ref).join(", ")}. Items: ${board.items.map((x) => x.name).join(", ") || "none"}`);
  return p;
};
board.hole = (name) => {
  const h = board.holes.find((x) => x.name === name);
  if (!h) throw new Error(`the board has no mounting hole called "${name}". Holes: ${board.holes.map((x) => x.name).join(", ") || "none"}`);
  return h;
};
// The height of the tallest thing on one face ("top" or "bottom"), above that face.
board.tallest = (side = "top", except = []) => Math.max(0, ...board.parts.filter((p) => p.side === side && !except.includes(p.ref)).map((p) => p.height), ...board.items.filter((p) => p.side === side && !except.includes(p.name)).map((p) => p.gap + p.height));
