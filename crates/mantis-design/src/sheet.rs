//! Sheet-metal parts, modelled the way SolidWorks, Fusion and Onshape model them, for parts
//! that are cut by laser and bent on a press brake: brackets, chassis plates, motor mounts.
//!
//! A part is a **base flange** (a flat outline with holes) plus **edge flanges** folded up or
//! down along chosen straight edges of that outline. Each flange may carry further flanges on
//! its own far edge (a Z, a hat section or a channel with lips). From that description this
//! module produces:
//!
//! - [`fold`]: the folded part as simple solid recipes ([`Solid::Prism`] and
//!   [`Solid::Revolve`]) for the geometry kernel, which unions `solids` and then subtracts
//!   `cuts`. It never produces B-rep itself.
//! - [`flat`]: the flat blank, with holes and bend lines, and [`dxf`] to write it for the
//!   laser cutter.
//! - [`validate`]: the errors and manufacturing warnings, without building anything.
//!
//! Units are millimetres and degrees throughout. Outlines are made of straight sides only;
//! arcs in the outline are out of scope (approximate them with short segments). Round holes
//! are exact circles.
//!
//! # Conventions
//!
//! **The base.** The outline lies on the XY plane, listed counter-clockwise seen from +z.
//! The base plate fills z = 0 (the *bottom* face) to z = thickness (the *top* face). In the
//! flat pattern the whole blank lies in that same place, top face up, so the base keeps its
//! own coordinates in the flat pattern.
//!
//! **Edges.** Edge `i` runs from `outline[i]` to `outline[(i + 1) % n]`. Its direction `e`
//! is that unit vector, and its outward normal is `n = (e.y, -e.x)` (to the right of `e`,
//! away from the material because the outline is counter-clockwise).
//!
//! **Up and down.** `up = true` folds the flange toward the side of the top face (+z for a
//! flange on the base); `up = false` folds it toward the bottom face. A flange on a flange
//! uses its parent's faces the same way: "up" is toward the face that was on top in the
//! flat pattern, so the UP/DOWN notes on the bend lines of the flat pattern are all read
//! looking at the top face of the blank.
//!
//! **Bend angle.** The angle the flange turns through: 90 makes it square to its parent, 180
//! folds it flat back onto its parent (a hem, see the length convention below), 45 leaves it
//! leaning outward. 0 < angle <= 180.
//!
//! **Inside radius `R`, thickness `t`, K-factor `k`.** The neutral fibre sits `k t` from the
//! inside face. The bend allowance (the length of the bend region in the flat) is
//! `BA = angle_rad (R + k t)`.
//!
//! **Flange length: outer mold line.** `length` is measured on the outside of the bend, from
//! the outer face of the parent:
//!
//! - for angles up to 90 it is the distance from the *outer virtual sharp* (where the outer
//!   face of the parent meets the outer face of the flange, both extended) to the flange's
//!   far edge, measured along the flange's outer face. At 90 that is simply the flange's
//!   height above the parent's outer face: an up flange of length 20 on the base reaches
//!   z = 20, a down flange of length 20 reaches z = t - 20.
//! - above 90 the virtual sharp runs away to infinity (it does at 180), so the length is
//!   measured along the flange from the plane square to the flange that touches the outside
//!   of the bend. At 90 both rules agree, so the convention is continuous; for a hem the
//!   length is the overall length of the hem from its folded nose to its tip.
//!
//! The outside setback is therefore `S = (R + t) tan(angle/2)` up to 90 and `S = R + t` above
//! it, the straight (flat) part of the flange is `length - S` long, and the bend deduction is
//! `BD = 2 S - BA` (see [`bend_deduction`]). A dimension of the flat blank is the sum of the
//! outer dimensions to the virtual sharps, minus one `BD` per bend crossed.
//!
//! **Where the bend sits** ([`FlangePosition`]), as in SolidWorks:
//!
//! - `bend_outside` (the default): the bend starts at the edge of the outline, so the flange is
//!   added outside it and the base keeps its full size.
//! - `material_inside`: the outer virtual sharp sits on the edge (at 90: the flange's outer face
//!   is flush with the original edge). The base is trimmed back by `S`.
//! - `material_outside`: the inner virtual sharp sits on the edge (at 90: the flange's inner
//!   face is flush with the edge). The base is trimmed back by `R tan(angle/2)` (`R` above 90).
//!
//! `inset` moves the bend a further distance into the material. The trims and the bend
//! reliefs are notched into the outline itself, so the base prism already has them.
//!
//! **Flange coordinates (holes in a flange).** `u` runs along the flange from its start (the
//! end nearest `outline[i]`, after `start_offset`), `v` runs away from the bend and is
//! measured exactly like `length`: from the outer virtual sharp along the outer face. So
//! `v = length` is the far edge, and a hole at `v = 12` in a 90 degree up flange on the base
//! is 12 mm above the base's bottom face. Holes must sit on the straight part (`v` from `S` to
//! `length`).
//!
//! **Flanges on flanges.** A flange's edges are: 0 = the far edge (parallel to the bend, at
//! `v = length`), 1 = the side at its end, 2 = the bend, 3 = the side at its start. Nested
//! flanges may only hang off edge 0; their `u` (and offsets) run the same way as the parent's.
//! Any depth of nesting works.
//!
//! **Corners.** Flanges on adjacent edges of the base are shortened automatically, equally,
//! at their shared corner when they would otherwise touch, collide or sit in each other's
//! reliefs, so that they stay at least `t` apart (in the folded part and in the flat
//! pattern); a warning says by how much. The result is an open corner with reliefs.
//!
//! **Reliefs.** Where a bend stops short of the end of its edge, a rectangular slot `width`
//! wide (along the edge, just beyond the bend) and `depth` deep (into the material, from the
//! line where the bend starts) is cut, by default `t` wide and `R + t` deep. When the strip of
//! material left between a relief and the end of the edge would be narrower than two relief
//! widths, the relief runs out to the end of the edge instead of leaving a weak sliver; at a
//! corner between two flanges this makes one square corner relief. Any scrap that reliefs cut
//! free of the part is dropped (with a warning).

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

type P2 = [f64; 2];
type P3 = [f64; 3];

/// How far hole cutters reach past each face of the sheet, mm.
pub const CUT_OVERSHOOT: f64 = 0.01;

/// The shortest flange a press brake can hold, as a rule of thumb: `2.5 t + R` (outer mold
/// line length). Shorter flanges get a warning, not an error.
pub fn min_flange_length(thickness: f64, inside_radius: f64) -> f64 {
    2.5 * thickness + inside_radius
}

const EPS: f64 = 1e-9;

// ============================================================================================
// The description of a part
// ============================================================================================

/// A sheet-metal part: one thickness, one bend radius and K-factor for every bend, a base
/// flange and the flanges folded from its edges.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SheetSpec {
    /// Sheet thickness, mm, > 0.
    pub thickness: f64,
    /// Inside bend radius, mm, >= 0. Left out, it is the thickness (a common, safe choice).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bend_radius: Option<f64>,
    /// K-factor: where the neutral fibre sits, as a fraction of the thickness from the inside
    /// face. 0 to 0.5; 0.44 suits air bending of aluminium and mild steel.
    pub k_factor: f64,
    /// The base flange's outline on the XY plane, counter-clockwise seen from +z, as the
    /// vertices of a simple polygon with straight sides (no arcs). The base lies from z = 0 to
    /// z = thickness.
    pub outline: Vec<[f64; 2]>,
    /// Holes through the base, in the outline's XY coordinates.
    pub holes: Vec<Hole>,
    /// Flanges folded from edges of the base.
    pub flanges: Vec<Flange>,
    /// The relief cut at each end of a bend that does not run the whole edge.
    pub relief: Relief,
}

impl Default for SheetSpec {
    fn default() -> Self {
        SheetSpec {
            thickness: 0.0,
            bend_radius: None,
            k_factor: 0.44,
            outline: Vec::new(),
            holes: Vec::new(),
            flanges: Vec::new(),
            relief: Relief::Auto,
        }
    }
}

impl SheetSpec {
    /// The inside bend radius in use: `bend_radius`, or the thickness when it is left out.
    pub fn inside_radius(&self) -> f64 {
        self.bend_radius.unwrap_or(self.thickness)
    }
}

/// A hole through the sheet. In the base its coordinates are the outline's XY; in a flange
/// they are the flange's own flat `[u, v]` (see the module notes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Hole {
    /// A closed polygon (at least three points, not crossing itself, either winding).
    Polygon { points: Vec<[f64; 2]> },
    /// A round hole: centre `c` and diameter `d`.
    Circle { c: [f64; 2], d: f64 },
}

/// Bend reliefs.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Relief {
    /// Rectangular, `thickness` wide and `bend radius + thickness` deep.
    #[default]
    Auto,
    /// Rectangular, `width` along the edge and `depth` into the material from where the bend
    /// starts.
    Rectangular { width: f64, depth: f64 },
    /// No reliefs (the material tears or bulges at the bend ends).
    None,
}

/// Where a flange's bend sits relative to the edge it is folded from (see the module notes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FlangePosition {
    /// The bend starts at the edge; the flange is added outside the outline.
    #[default]
    BendOutside,
    /// The flange's outer face (outer virtual sharp) is on the edge; the parent is trimmed.
    MaterialInside,
    /// The flange's inner face (inner virtual sharp) is on the edge; the parent is trimmed.
    MaterialOutside,
}

/// A flange folded from one straight edge of its parent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Flange {
    /// Which edge of the parent: for the base, edge `i` goes from `outline[i]` to
    /// `outline[(i + 1) % n]`; for a flange on a flange it must be 0 (the far edge).
    pub edge: usize,
    /// Outer-mold-line length, mm (see the module notes), > 0.
    pub length: f64,
    /// Bend angle in degrees, 0 < angle <= 180 (180 = hem). Default 90.
    pub angle: f64,
    /// Fold toward the parent's top face (true, the default) or its bottom face.
    pub up: bool,
    /// Where the bend sits relative to the edge. Default `bend_outside`.
    pub position: FlangePosition,
    /// A further distance to move the bend into the parent's material, mm, >= 0.
    pub inset: f64,
    /// Shorten the flange from the start of the edge, mm, >= 0.
    pub start_offset: f64,
    /// Shorten the flange from the end of the edge, mm, >= 0.
    pub end_offset: f64,
    /// Flanges on this flange's far edge (edge 0).
    pub flanges: Vec<Flange>,
    /// Holes in this flange, in its own flat `[u, v]` coordinates.
    pub holes: Vec<Hole>,
}

impl Default for Flange {
    fn default() -> Self {
        Flange {
            edge: 0,
            length: 0.0,
            angle: 90.0,
            up: true,
            position: FlangePosition::BendOutside,
            inset: 0.0,
            start_offset: 0.0,
            end_offset: 0.0,
            flanges: Vec::new(),
            holes: Vec::new(),
        }
    }
}

impl Flange {
    /// A 90 degree up flange of `length` on `edge`, bend outside, full width.
    pub fn new(edge: usize, length: f64) -> Self {
        Flange { edge, length, ..Flange::default() }
    }
}

// ============================================================================================
// What comes out
// ============================================================================================

/// One solid for the kernel to make, in the part's 3D coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Solid {
    /// A planar closed polygon (3D points in order, either winding; the last point joins the
    /// first) swept along `dir`, whose length is the sweep distance: the solid is every
    /// `p + λ dir` with `p` in the polygon and 0 <= λ <= 1. `dir` need not be square to the
    /// polygon, but here it always is.
    Prism { outline: Vec<[f64; 3]>, dir: [f64; 3] },
    /// A planar closed polygon turned about the line through `origin` along `axis` by `angle`
    /// degrees, right-hand rule about `axis` (thumb along `axis`, positive angle the way the
    /// fingers curl). The polygon lies in a plane containing the axis, on one side of it (it
    /// may touch it). `angle` is always positive; 360 makes a full turn (round hole cutters).
    Revolve { outline: Vec<[f64; 3]>, origin: [f64; 3], axis: [f64; 3], angle: f64 },
}

impl Solid {
    /// The solid's volume, mm³ (Pappus for a revolve).
    pub fn volume(&self) -> f64 {
        match self {
            Solid::Prism { outline, dir } => {
                let nrm = newell(outline);
                let a = norm3(nrm);
                if a < 1e-300 {
                    return 0.0;
                }
                0.5 * dot3(nrm, *dir).abs()
            }
            Solid::Revolve { outline, origin, axis, angle } => {
                let ax = unit3(*axis);
                let far = outline
                    .iter()
                    .map(|p| {
                        let d = sub3(*p, *origin);
                        sub3(d, mul3(ax, dot3(d, ax)))
                    })
                    .max_by(|a, b| norm3(*a).total_cmp(&norm3(*b)))
                    .unwrap_or([0.0; 3]);
                if norm3(far) < 1e-300 {
                    return 0.0;
                }
                let rd = unit3(far);
                let pts: Vec<P2> = outline
                    .iter()
                    .map(|p| {
                        let d = sub3(*p, *origin);
                        [dot3(d, rd), dot3(d, ax)]
                    })
                    .collect();
                let (area, cx) = area_centroid_x(&pts);
                area.abs() * cx.abs() * angle.to_radians()
            }
        }
    }
}

/// The folded part.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Folded {
    /// The part is the union of these: the base prism first, then for each flange its bend
    /// (a revolve) and, when the flange has a straight part, its prism. Neighbouring solids
    /// meet face to face; none overlap.
    pub solids: Vec<Solid>,
    /// Cutters to subtract after the union: one per hole, reaching `CUT_OVERSHOOT` past both
    /// faces (polygon holes as prisms, round holes as 360 degree revolves, i.e. cylinders).
    /// Reliefs and trims are already notched into the solids' outlines.
    pub cuts: Vec<Solid>,
    /// Every bend, in the order of `solids`.
    pub bends: Vec<BendInfo>,
    pub warnings: Vec<String>,
}

/// One bend and the numbers a press-brake operator or a flat-pattern check needs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BendInfo {
    /// Which flange: `"edge 2"`, `"edge 2 / edge 0"` for a flange on its far edge, with
    /// `" [k]"` (the index in its parent's list) when several flanges share an edge.
    pub id: String,
    pub angle: f64,
    pub inside_radius: f64,
    /// Bend allowance: the length of the bend region in the flat, mm.
    pub allowance: f64,
    /// Bend deduction (see [`bend_deduction`]), mm.
    pub deduction: f64,
}

/// The part laid flat, top face up, in the base's XY coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Flat {
    /// The outline of the blank, counter-clockwise, closed implicitly (last point joins first).
    pub outline: Vec<[f64; 2]>,
    /// Polygon holes (including any enclosed cutout left between flanges).
    pub holes: Vec<Vec<[f64; 2]>>,
    /// Round holes, kept as true circles for the laser.
    pub circles: Vec<FlatCircle>,
    /// The centre line of each bend region.
    pub bend_lines: Vec<BendLine>,
    /// Overall size of the blank: its bounding box, `[width along x, height along y]`.
    pub size: [f64; 2],
    /// The lower-left corner of that bounding box.
    pub min: [f64; 2],
}

/// A round hole in the flat pattern.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FlatCircle {
    pub c: [f64; 2],
    pub d: f64,
}

/// A bend line in the flat pattern: the centre line of the bend region, across the flange's
/// full width.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BendLine {
    pub a: [f64; 2],
    pub b: [f64; 2],
    pub angle: f64,
    /// Bend toward the viewer looking at the blank's top face.
    pub up: bool,
    pub radius: f64,
    /// The flange's id, as in [`BendInfo::id`].
    pub id: String,
}

// ============================================================================================
// Bend arithmetic
// ============================================================================================

/// Bend allowance: the length of the neutral fibre through the bend,
/// `BA = angle_rad × (R + k t)`.
pub fn bend_allowance(angle: f64, inside_radius: f64, thickness: f64, k: f64) -> f64 {
    angle.to_radians() * (inside_radius + k * thickness)
}

/// Outside setback: from the outer virtual sharp to where the bend starts, along the outer
/// face, `(R + t) tan(angle/2)` up to 90 degrees; above 90, `R + t` (the length convention in
/// the module notes measures from the outer tangent there).
pub fn outside_setback(angle: f64, inside_radius: f64, thickness: f64) -> f64 {
    setback(angle, inside_radius + thickness)
}

/// Bend deduction `BD = 2 S - BA`, with `S` the [`outside_setback`]. Up to 90 degrees this is
/// the textbook `2 (R + t) tan(angle/2) - BA`; above 90 it is `2 (R + t) - BA`, matching this
/// module's length convention (the textbook formula is infinite at 180). The flat length of a
/// part is the sum of its outer dimensions minus one `BD` per bend.
pub fn bend_deduction(angle: f64, inside_radius: f64, thickness: f64, k: f64) -> f64 {
    2.0 * outside_setback(angle, inside_radius, thickness)
        - bend_allowance(angle, inside_radius, thickness, k)
}

fn setback(angle: f64, r: f64) -> f64 {
    if angle <= 90.0 { r * (angle.to_radians() / 2.0).tan() } else { r }
}

// ============================================================================================
// Public entry points
// ============================================================================================

/// Checks a part. `Err` holds the first problem that makes it impossible; `Ok` holds the
/// manufacturing warnings (empty when there are none). Errors: a bad thickness, radius or
/// K-factor (0 to 0.5), an outline that is not a simple counter-clockwise polygon, an edge
/// index out of range, a flange shorter than its own bend or offset to nothing, nested
/// flanges off anything but the far edge, flanges that collide (with the base, with each
/// other or in the flat pattern), and notches or reliefs that cut a flange off. Warnings: an
/// inside radius below the thickness (cracking), holes within `2 t + R` of a bend (they
/// distort), flanges shorter than the press-brake minimum [`min_flange_length`], holes that
/// cross the edge of their face, and flanges shortened automatically at a corner.
pub fn validate(spec: &SheetSpec) -> Result<Vec<String>, String> {
    build(spec).map(|m| m.warnings)
}

/// Folds the part into solid recipes for the kernel.
pub fn fold(spec: &SheetSpec) -> Result<Folded, String> {
    let m = build(spec)?;
    let t = m.t;
    let mut solids = vec![Solid::Prism {
        outline: m.base_region.iter().map(|p| [p[0], p[1], 0.0]).collect(),
        dir: [0.0, 0.0, t],
    }];
    let mut cuts = Vec::new();
    for h in &m.base_holes {
        cuts.push(cutter(&h.h, |p, z| [p[0], p[1], z], [0.0, 0.0, 1.0], t));
    }
    let mut bends = Vec::new();
    for nd in &m.nodes {
        let pf = |u: f64, s: f64, z: f64| nd.fr.p3(&nd.pxf, u, s, z);
        let e3 = [nd.fr.e[0], nd.fr.e[1], 0.0];
        solids.push(Solid::Revolve {
            outline: vec![
                pf(nd.u0, nd.b0, 0.0),
                pf(nd.u1, nd.b0, 0.0),
                pf(nd.u1, nd.b0, t),
                pf(nd.u0, nd.b0, t),
            ],
            origin: pf(nd.u0, nd.axis[0], nd.axis[1]),
            axis: if nd.up { mul3(e3, -1.0) } else { e3 },
            angle: nd.angle,
        });
        if !nd.region.is_empty() {
            let outline = nd
                .region
                .iter()
                .map(|p| {
                    let (u, s) = nd.fr.us(*p);
                    nd.fr.p3(&nd.xf, u, s, 0.0)
                })
                .collect();
            solids.push(Solid::Prism { outline, dir: nd.fr.v3(&nd.xf, [0.0, t]) });
        }
        for h in &nd.holes {
            let map = |p: P2, z: f64| {
                let (u, s) = nd.fr.us(p);
                nd.fr.p3(&nd.xf, u, s, z)
            };
            cuts.push(cutter(&h.h, map, nd.fr.v3(&nd.xf, [0.0, 1.0]), t));
        }
        bends.push(BendInfo {
            id: nd.id.clone(),
            angle: nd.angle,
            inside_radius: m.r,
            allowance: nd.ba,
            deduction: nd.bd,
        });
    }
    Ok(Folded { solids, cuts, bends, warnings: m.warnings })
}

/// Lays the part flat.
pub fn flat(spec: &SheetSpec) -> Result<Flat, String> {
    let m = build(spec)?;
    let mut holes = Vec::new();
    let mut circles = Vec::new();
    for h in m.base_holes.iter().chain(m.nodes.iter().flat_map(|n| n.holes.iter())) {
        match &h.h {
            LHole::Poly(p) => holes.push(p.clone()),
            LHole::Circle(c, d) => circles.push(FlatCircle { c: *c, d: *d }),
        }
    }
    holes.extend(m.flat_voids.iter().cloned());
    let bend_lines = m
        .nodes
        .iter()
        .map(|nd| {
            let s = nd.b0 + nd.ba / 2.0;
            BendLine {
                a: nd.fr.xy(nd.u0, s),
                b: nd.fr.xy(nd.u1, s),
                angle: nd.angle,
                up: nd.up,
                radius: m.r,
                id: nd.id.clone(),
            }
        })
        .collect();
    let (lo, hi) = bbox2(&m.flat_outline);
    Ok(Flat {
        outline: m.flat_outline,
        holes,
        circles,
        bend_lines,
        size: [hi[0] - lo[0], hi[1] - lo[1]],
        min: lo,
    })
}

/// The flat pattern as an AutoCAD R12 ASCII DXF in millimetres. The outline and holes are
/// LINE entities and round holes CIRCLE entities on layer `CUT` (the most widely accepted
/// entities for laser-cutting software); each bend line is a LINE on layer `BEND` with the
/// `DASHED` linetype, with a TEXT note beside it such as `UP 90%%d R1` (`%%d` is DXF's
/// degree sign, shown as "UP 90° R1").
pub fn dxf(flat: &Flat) -> String {
    let mut w = Dxf::default();
    let (lo, hi) = bbox2(&flat.outline);
    w.pair(0, "SECTION");
    w.pair(2, "HEADER");
    w.pair(9, "$ACADVER");
    w.pair(1, "AC1009");
    w.pair(9, "$INSUNITS");
    w.pair(70, "4");
    w.pair(9, "$MEASUREMENT");
    w.pair(70, "1");
    w.pair(9, "$EXTMIN");
    w.num(10, lo[0]);
    w.num(20, lo[1]);
    w.num(30, 0.0);
    w.pair(9, "$EXTMAX");
    w.num(10, hi[0]);
    w.num(20, hi[1]);
    w.num(30, 0.0);
    w.pair(0, "ENDSEC");

    w.pair(0, "SECTION");
    w.pair(2, "TABLES");
    w.pair(0, "TABLE");
    w.pair(2, "LTYPE");
    w.pair(70, "2");
    for (name, desc, pattern) in [
        ("CONTINUOUS", "Solid line", &[][..]),
        ("DASHED", "Dashed __ __ __", &[6.0, -3.0][..]),
    ] {
        w.pair(0, "LTYPE");
        w.pair(2, name);
        w.pair(70, "0");
        w.pair(3, desc);
        w.pair(72, "65");
        w.pair(73, &pattern.len().to_string());
        w.num(40, pattern.iter().map(|x: &f64| x.abs()).sum());
        for x in pattern {
            w.num(49, *x);
        }
    }
    w.pair(0, "ENDTAB");
    w.pair(0, "TABLE");
    w.pair(2, "LAYER");
    w.pair(70, "2");
    for (name, colour, ltype) in [("CUT", "7", "CONTINUOUS"), ("BEND", "1", "DASHED")] {
        w.pair(0, "LAYER");
        w.pair(2, name);
        w.pair(70, "0");
        w.pair(62, colour);
        w.pair(6, ltype);
    }
    w.pair(0, "ENDTAB");
    w.pair(0, "TABLE");
    w.pair(2, "STYLE");
    w.pair(70, "1");
    w.pair(0, "STYLE");
    w.pair(2, "STANDARD");
    w.pair(70, "0");
    w.num(40, 0.0);
    w.num(41, 1.0);
    w.num(50, 0.0);
    w.pair(71, "0");
    w.num(42, 2.5);
    w.pair(3, "txt");
    w.pair(4, "");
    w.pair(0, "ENDTAB");
    w.pair(0, "ENDSEC");

    w.pair(0, "SECTION");
    w.pair(2, "ENTITIES");
    for poly in std::iter::once(&flat.outline).chain(flat.holes.iter()) {
        for i in 0..poly.len() {
            w.line("CUT", None, poly[i], poly[(i + 1) % poly.len()]);
        }
    }
    for c in &flat.circles {
        w.pair(0, "CIRCLE");
        w.pair(8, "CUT");
        w.num(10, c.c[0]);
        w.num(20, c.c[1]);
        w.num(30, 0.0);
        w.num(40, c.d / 2.0);
    }
    for bl in &flat.bend_lines {
        w.line("BEND", Some("DASHED"), bl.a, bl.b);
        let d = sub(bl.b, bl.a);
        let l = len(d).max(1e-12);
        let mut rot = d[1].atan2(d[0]).to_degrees();
        if rot > 90.0 {
            rot -= 180.0;
        } else if rot <= -90.0 {
            rot += 180.0;
        }
        let mid = mul(add(bl.a, bl.b), 0.5);
        let side = [-d[1] / l, d[0] / l];
        let at = add(mid, mul(side, 1.5));
        let text = format!(
            "{} {}%%d R{}",
            if bl.up { "UP" } else { "DOWN" },
            fmt_num(bl.angle),
            fmt_num(bl.radius)
        );
        w.pair(0, "TEXT");
        w.pair(8, "BEND");
        w.num(10, at[0]);
        w.num(20, at[1]);
        w.num(30, 0.0);
        w.num(40, 2.5);
        w.pair(1, &text);
        w.num(50, rot);
    }
    w.pair(0, "ENDSEC");
    w.pair(0, "EOF");
    w.out
}

#[derive(Default)]
struct Dxf {
    out: String,
}

impl Dxf {
    fn pair(&mut self, code: i32, value: &str) {
        self.out.push_str(&format!("{code:>3}\n{value}\n"));
    }
    fn num(&mut self, code: i32, v: f64) {
        self.pair(code, &fmt_num(v));
    }
    fn line(&mut self, layer: &str, ltype: Option<&str>, a: P2, b: P2) {
        self.pair(0, "LINE");
        self.pair(8, layer);
        if let Some(lt) = ltype {
            self.pair(6, lt);
        }
        self.num(10, a[0]);
        self.num(20, a[1]);
        self.num(30, 0.0);
        self.num(11, b[0]);
        self.num(21, b[1]);
        self.num(31, 0.0);
    }
}

fn fmt_num(v: f64) -> String {
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" || s.is_empty() { "0".to_string() } else { s.to_string() }
}

// ============================================================================================
// Building the part
// ============================================================================================

/// A hole in flat coordinates.
#[derive(Debug, Clone)]
enum LHole {
    Poly(Vec<P2>),
    Circle(P2, f64),
}

impl LHole {
    fn map(&self, f: impl Fn(P2) -> P2) -> LHole {
        match self {
            LHole::Poly(p) => LHole::Poly(p.iter().map(|q| f(*q)).collect()),
            LHole::Circle(c, d) => LHole::Circle(f(*c), *d),
        }
    }
}

#[derive(Debug, Clone)]
struct HoleRec {
    what: String,
    h: LHole,
}

/// A 2D rigid motion of the (s, z) cross-section plane: p -> m p + t.
#[derive(Debug, Clone, Copy)]
struct X2 {
    m: [[f64; 2]; 2],
    t: P2,
}

impl X2 {
    const ID: X2 = X2 { m: [[1.0, 0.0], [0.0, 1.0]], t: [0.0, 0.0] };

    /// Turn by `a` radians (counter-clockwise from +s toward +z) about `c`.
    fn rot_about(c: P2, a: f64) -> X2 {
        let (s, co) = a.sin_cos();
        let r = X2 { m: [[co, -s], [s, co]], t: [0.0, 0.0] };
        let rc = r.rotv(c);
        X2 { m: r.m, t: sub(c, rc) }
    }
    fn translate(d: P2) -> X2 {
        X2 { m: X2::ID.m, t: d }
    }
    fn rotv(&self, v: P2) -> P2 {
        [
            self.m[0][0] * v[0] + self.m[0][1] * v[1],
            self.m[1][0] * v[0] + self.m[1][1] * v[1],
        ]
    }
    fn apply(&self, p: P2) -> P2 {
        add(self.rotv(p), self.t)
    }
    /// `self ∘ o`: first `o`, then `self`.
    fn compose(&self, o: &X2) -> X2 {
        let a = self.m;
        let b = o.m;
        let m = [
            [a[0][0] * b[0][0] + a[0][1] * b[1][0], a[0][0] * b[0][1] + a[0][1] * b[1][1]],
            [a[1][0] * b[0][0] + a[1][1] * b[1][0], a[1][0] * b[0][1] + a[1][1] * b[1][1]],
        ];
        X2 { m, t: self.apply(o.t) }
    }
}

/// The frame of one base edge: flat point = o + u e + s n; every flange on that edge (and
/// on its flanges) is an extrusion along e of a cross-section in the (s, z) plane.
#[derive(Debug, Clone, Copy)]
struct Frame {
    o: P2,
    e: P2,
    n: P2,
    len: f64,
}

impl Frame {
    fn xy(&self, u: f64, s: f64) -> P2 {
        [
            self.o[0] + u * self.e[0] + s * self.n[0],
            self.o[1] + u * self.e[1] + s * self.n[1],
        ]
    }
    fn us(&self, p: P2) -> (f64, f64) {
        let d = sub(p, self.o);
        (dot(d, self.e), dot(d, self.n))
    }
    fn quad(&self, u0: f64, u1: f64, s0: f64, s1: f64) -> Vec<P2> {
        vec![self.xy(u0, s0), self.xy(u1, s0), self.xy(u1, s1), self.xy(u0, s1)]
    }
    /// Flat (u, s, z) through the folding motion `xf` into 3D.
    fn p3(&self, xf: &X2, u: f64, s: f64, z: f64) -> P3 {
        let q = xf.apply([s, z]);
        let p = self.xy(u, q[0]);
        [p[0], p[1], q[1]]
    }
    /// A flat (s, z) direction through `xf` into 3D.
    fn v3(&self, xf: &X2, v: P2) -> P3 {
        let q = xf.rotv(v);
        [q[0] * self.n[0], q[0] * self.n[1], q[1]]
    }
}

struct Ctx {
    t: f64,
    r: f64,
    k: f64,
}

/// One flange before it is placed along its edge: everything that does not depend on the
/// offsets. Flat s is measured along the root edge's outward normal from the root edge.
struct Plan<'a> {
    f: &'a Flange,
    id: String,
    trim: f64,
    /// Flat s where the bend starts.
    b0: f64,
    ba: f64,
    bd: f64,
    /// Straight length of the flange (flat), length - setback.
    ls: f64,
    s_start: f64,
    s_tip: f64,
    /// The bend axis in the parent's flat (s, z).
    axis: P2,
    sigma: f64,
    /// Flat (s, z) -> folded (s, h) of the parent, and of this flange.
    pxf: X2,
    xf: X2,
    /// Holes as (u from the flange's start, flat s).
    holes: Vec<HoleRec>,
    children: Vec<Plan<'a>>,
}

struct Root<'a> {
    edge: usize,
    plan: Plan<'a>,
    start: f64,
    end: f64,
    smin: f64,
    smax: f64,
    hmin: f64,
    hmax: f64,
    sfar: f64,
}

struct Node {
    id: String,
    parent: Option<usize>,
    edge: usize,
    fr: Frame,
    u0: f64,
    u1: f64,
    trim: f64,
    b0: f64,
    ba: f64,
    bd: f64,
    ls: f64,
    s_start: f64,
    s_tip: f64,
    angle: f64,
    up: bool,
    axis: P2,
    pxf: X2,
    xf: X2,
    holes: Vec<HoleRec>,
    /// The straight part's outline in flat XY (with notches); empty without a straight part.
    region: Vec<P2>,
}

struct Model {
    t: f64,
    r: f64,
    base_region: Vec<P2>,
    base_holes: Vec<HoleRec>,
    nodes: Vec<Node>,
    flat_outline: Vec<P2>,
    flat_voids: Vec<Vec<P2>>,
    warnings: Vec<String>,
}

fn finite_nonneg(v: f64) -> bool {
    v.is_finite() && v >= 0.0
}

fn to_lhole(h: &Hole, map: impl Fn(P2) -> P2, what: &str) -> Result<HoleRec, String> {
    let h = match h {
        Hole::Circle { c, d } => {
            if !(c[0].is_finite() && c[1].is_finite()) {
                return Err(format!("{what}: the centre must be finite numbers"));
            }
            if !(d.is_finite() && *d > 0.0) {
                return Err(format!("{what}: the diameter must be a positive number of mm (got {d})"));
            }
            LHole::Circle(map(*c), *d)
        }
        Hole::Polygon { points } => {
            if points.len() < 3 {
                return Err(format!("{what}: a polygon hole needs at least 3 points"));
            }
            if points.iter().any(|p| !(p[0].is_finite() && p[1].is_finite())) {
                return Err(format!("{what}: the points must be finite numbers"));
            }
            let pts: Vec<P2> = points.iter().map(|p| map(*p)).collect();
            if signed_area(&pts).abs() < 1e-9 || !is_simple(&pts) {
                return Err(format!("{what}: the polygon crosses itself or has no area"));
            }
            LHole::Poly(pts)
        }
    };
    Ok(HoleRec { what: what.to_string(), h })
}

fn make_plan<'a>(
    f: &'a Flange,
    id: String,
    edge_s: f64,
    pxf: X2,
    c: &Ctx,
    warnings: &mut Vec<String>,
) -> Result<Plan<'a>, String> {
    let (t, r) = (c.t, c.r);
    let bad = |msg: String| Err(format!("flange {id}: {msg}"));
    if !(f.length.is_finite() && f.length > 0.0) {
        return bad(format!("length must be a positive number of mm (got {})", f.length));
    }
    if !(f.angle.is_finite() && f.angle > 0.0 && f.angle <= 180.0) {
        return bad(format!("angle must be more than 0 and at most 180 degrees (got {})", f.angle));
    }
    if !finite_nonneg(f.start_offset) || !finite_nonneg(f.end_offset) {
        return bad("start_offset and end_offset must be 0 or more".into());
    }
    if !finite_nonneg(f.inset) {
        return bad(format!("inset must be 0 or more (got {})", f.inset));
    }
    let a = f.angle;
    let ba = bend_allowance(a, r, t, c.k);
    let bd = bend_deduction(a, r, t, c.k);
    let sb = outside_setback(a, r, t);
    let trim = f.inset
        + match f.position {
            FlangePosition::BendOutside => 0.0,
            FlangePosition::MaterialInside => setback(a, r + t),
            FlangePosition::MaterialOutside => setback(a, r),
        };
    let ls = f.length - sb;
    if ls < -1e-9 {
        return bad(format!(
            "length {} mm is shorter than its bend: at {a} degrees with R {r} and t {t} the \
             shortest flange is the outside setback, {sb:.3} mm",
            f.length
        ));
    }
    let ls = ls.max(0.0);
    let min = min_flange_length(t, r);
    if f.length < min - 1e-9 {
        warnings.push(format!(
            "flange {id}: {} mm is shorter than a press brake can usually hold (about 2.5 t + R \
             = {min:.2} mm); it may slip into the die",
            f.length
        ));
    }
    let b0 = edge_s - trim;
    let sigma = if f.up { 1.0 } else { -1.0 };
    let axis = [b0, if f.up { t + r } else { -r }];
    let m = X2::rot_about(axis, sigma * a.to_radians()).compose(&X2::translate([-ba, 0.0]));
    let xf = pxf.compose(&m);
    let s_start = b0 + ba;
    let s_tip = s_start + ls;

    let mut holes = Vec::new();
    for (hi, h) in f.holes.iter().enumerate() {
        let what = format!("hole {hi} in flange {id}");
        holes.push(to_lhole(h, |p| [p[0], s_start + p[1] - sb], &what)?);
    }

    let mut children = Vec::new();
    let multi = f.flanges.len() > 1;
    for (ci, cf) in f.flanges.iter().enumerate() {
        let cid = if multi {
            format!("{id} / edge {} [{ci}]", cf.edge)
        } else {
            format!("{id} / edge {}", cf.edge)
        };
        if cf.edge != 0 {
            return Err(format!(
                "flange {cid}: a flange on a flange can only hang off its far edge, edge 0 \
                 (side edges are not supported)"
            ));
        }
        if ls <= EPS {
            return bad(format!(
                "it has no straight part (its length equals its bend's setback, {sb:.3} mm), \
                 so nothing can be folded from its far edge"
            ));
        }
        let cp = make_plan(cf, cid, s_tip, xf, c, warnings)?;
        if cp.trim > ls + 1e-9 {
            return Err(format!(
                "flange {}: its position puts its bend {:.3} mm into flange {id}, whose straight \
                 part is only {ls:.3} mm long",
                cp.id, cp.trim
            ));
        }
        children.push(cp);
    }

    Ok(Plan { f, id, trim, b0, ba, bd, ls, s_start, s_tip, axis, sigma, pxf, xf, holes, children })
}

const BASE: usize = usize::MAX;
const NOBODY: usize = usize::MAX - 1;

/// A convex piece of a flange's cross-section, in the root edge's folded (s, h) plane.
struct Piece {
    node: usize,
    parent: usize,
    poly: Vec<P2>,
}

fn collect_pieces<'p>(
    p: &'p Plan,
    t: f64,
    step: f64,
    parent: usize,
    out: &mut Vec<Piece>,
    names: &mut Vec<&'p str>,
) {
    let me = names.len();
    names.push(&p.id);
    let nseg = ((p.f.angle / step).ceil() as usize).max(1);
    let (zi, zo) = if p.f.up { (t, 0.0) } else { (0.0, t) };
    let pt = |th: f64, z: f64| {
        p.pxf.apply(X2::rot_about(p.axis, p.sigma * th.to_radians()).apply([p.b0, z]))
    };
    for k in 0..nseg {
        let a0 = p.f.angle * k as f64 / nseg as f64;
        let a1 = p.f.angle * (k + 1) as f64 / nseg as f64;
        out.push(Piece { node: me, parent, poly: vec![pt(a0, zi), pt(a0, zo), pt(a1, zo), pt(a1, zi)] });
    }
    if p.ls > EPS {
        out.push(Piece {
            node: me,
            parent,
            poly: vec![
                p.xf.apply([p.s_start, 0.0]),
                p.xf.apply([p.s_tip, 0.0]),
                p.xf.apply([p.s_tip, t]),
                p.xf.apply([p.s_start, t]),
            ],
        });
    }
    for c in &p.children {
        collect_pieces(c, t, step, me, out, names);
    }
}

fn far_s(p: &Plan) -> f64 {
    p.children.iter().map(far_s).fold(p.s_tip, f64::max)
}

/// Checks that a flange and its nested flanges miss each other and the base plate.
fn check_self_collision(root: &Plan, t: f64, big: f64) -> Result<(), String> {
    let mut pcs = Vec::new();
    let mut names = Vec::new();
    collect_pieces(root, t, 5.0, BASE, &mut pcs, &mut names);
    pcs.push(Piece {
        node: BASE,
        parent: NOBODY,
        poly: vec![[-big, 0.0], [root.b0, 0.0], [root.b0, t], [-big, t]],
    });
    let name = |k: usize| {
        if k == BASE { "the base plate".to_string() } else { format!("flange {}", names[k]) }
    };
    for i in 0..pcs.len() {
        for j in (i + 1)..pcs.len() {
            let (a, b) = (&pcs[i], &pcs[j]);
            if a.node == b.node || a.parent == b.node || b.parent == a.node {
                continue;
            }
            if convex_overlap(&a.poly, &b.poly, 1e-6) {
                return Err(format!("{} runs into {} when folded", name(a.node), name(b.node)));
            }
        }
    }
    Ok(())
}

/// The intervals of reliefs at the ends of a span [a0, a1] on an edge [lo, hi].
fn relief_intervals(a0: f64, a1: f64, lo: f64, hi: f64, rw: f64) -> Vec<(f64, f64)> {
    let mut v = Vec::new();
    if a0 > lo + EPS {
        let r0 = if a0 - rw - lo < 2.0 * rw { lo } else { a0 - rw };
        v.push((r0, a0));
    }
    if a1 < hi - EPS {
        let r1 = if hi - (a1 + rw) < 2.0 * rw { hi } else { a1 + rw };
        v.push((a1, r1));
    }
    v
}

/// The notches cut into a face along one of its edges for the flanges on that edge: each
/// flange's trim over its span, and its reliefs beyond the span (a span always takes its own
/// trim, so a relief never eats into a neighbouring flange on the same edge). The edge lies
/// at flat `s_edge` of frame `fr` and runs over u in [lo, hi]; material is toward smaller s.
fn edge_notches(
    fr: &Frame,
    s_edge: f64,
    lo: f64,
    hi: f64,
    spans: &[(f64, f64, f64)],
    relief: Option<(f64, f64)>,
) -> Vec<Vec<P2>> {
    let mut rel: Vec<(f64, f64, f64)> = Vec::new();
    if let Some((rw, rd)) = relief {
        for &(a0, a1, trim) in spans {
            for (x0, x1) in relief_intervals(a0, a1, lo, hi, rw) {
                rel.push((x0, x1, trim + rd));
            }
        }
    }
    let mut xs: Vec<f64> = vec![lo, hi];
    for &(a, b, _) in spans.iter().chain(rel.iter()) {
        xs.push(a.clamp(lo, hi));
        xs.push(b.clamp(lo, hi));
    }
    xs.sort_by(f64::total_cmp);
    xs.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    let mut pieces: Vec<(f64, f64, f64)> = Vec::new();
    for w in xs.windows(2) {
        let (x0, x1) = (w[0], w[1]);
        let m = 0.5 * (x0 + x1);
        let d = match spans.iter().find(|s| s.0 < m && m < s.1) {
            Some(s) => s.2,
            None => rel.iter().filter(|r| r.0 < m && m < r.1).map(|r| r.2).fold(0.0, f64::max),
        };
        match pieces.last_mut() {
            Some(last) if (last.2 - d).abs() < 1e-12 => last.1 = x1,
            _ => pieces.push((x0, x1, d)),
        }
    }
    let mut out = Vec::new();
    let mut run: Vec<(f64, f64, f64)> = Vec::new();
    let flush = |run: &mut Vec<(f64, f64, f64)>, out: &mut Vec<Vec<P2>>| {
        if run.is_empty() {
            return;
        }
        let mut poly = vec![fr.xy(run[0].0, s_edge)];
        for &(x0, x1, d) in run.iter() {
            poly.push(fr.xy(x0, s_edge - d));
            poly.push(fr.xy(x1, s_edge - d));
        }
        poly.push(fr.xy(run[run.len() - 1].1, s_edge));
        out.push(poly);
        run.clear();
    };
    for p in pieces {
        if p.2 > EPS {
            run.push(p);
        } else {
            flush(&mut run, &mut out);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// The material a root flange removes from the base near its edge: its trim and reliefs.
fn removal_rects(fr: &Frame, u0: f64, u1: f64, trim: f64, relief: Option<(f64, f64)>) -> Vec<Vec<P2>> {
    let mut v = Vec::new();
    if trim > EPS {
        v.push(fr.quad(u0, u1, -trim, 0.0));
    }
    if let Some((rw, rd)) = relief {
        for (x0, x1) in relief_intervals(u0, u1, 0.0, fr.len, rw) {
            v.push(fr.quad(x0, x1, -(trim + rd), 0.0));
        }
    }
    v
}

/// A root flange placed along its edge, for the corner checks.
struct Span<'a, 'b> {
    r: &'b Root<'a>,
    fr: &'b Frame,
    u0: f64,
    u1: f64,
}

/// Whether two flanges on adjacent edges clear each other by `g`, folded and flat, and stay
/// out of each other's trims and reliefs.
fn corner_ok(a: &Span, b: &Span, g: f64, relief: Option<(f64, f64)>) -> bool {
    if a.u1 - a.u0 <= EPS || b.u1 - b.u0 <= EPS {
        return false;
    }
    let foot = |s: &Span| s.fr.quad(s.u0, s.u1, s.r.smin, s.r.smax);
    let flat = |s: &Span| s.fr.quad(s.u0, s.u1, s.r.plan.b0, s.r.sfar);
    if poly_dist(&foot(a), &foot(b)) < g - 1e-9 || poly_dist(&flat(a), &flat(b)) < g - 1e-9 {
        return false;
    }
    let attach = |s: &Span| {
        let e = 1e-6;
        (s.fr.xy(s.u0 + e, s.r.plan.b0 - e), s.fr.xy(s.u1 - e, s.r.plan.b0 - e))
    };
    let removal = |s: &Span| removal_rects(s.fr, s.u0, s.u1, s.r.plan.trim, relief);
    let (p, q) = attach(a);
    if removal(b).iter().any(|r| seg_hits_convex(p, q, r)) {
        return false;
    }
    let (p, q) = attach(b);
    !removal(a).iter().any(|r| seg_hits_convex(p, q, r))
}

#[allow(clippy::too_many_arguments)]
fn place(
    plan: &Plan,
    edge: usize,
    fr: Frame,
    u0: f64,
    u1: f64,
    parent: Option<usize>,
    nodes: &mut Vec<Node>,
) -> Result<(), String> {
    let idx = nodes.len();
    nodes.push(Node {
        id: plan.id.clone(),
        parent,
        edge,
        fr,
        u0,
        u1,
        trim: plan.trim,
        b0: plan.b0,
        ba: plan.ba,
        bd: plan.bd,
        ls: plan.ls,
        s_start: plan.s_start,
        s_tip: plan.s_tip,
        angle: plan.f.angle,
        up: plan.f.up,
        axis: plan.axis,
        pxf: plan.pxf,
        xf: plan.xf,
        holes: plan
            .holes
            .iter()
            .map(|h| HoleRec { what: h.what.clone(), h: h.h.map(|p| fr.xy(u0 + p[0], p[1])) })
            .collect(),
        region: Vec::new(),
    });
    let mut spans: Vec<(f64, f64, &str)> = Vec::new();
    for c in &plan.children {
        let (c0, c1) = (u0 + c.f.start_offset, u1 - c.f.end_offset);
        if c1 - c0 <= EPS {
            return Err(format!(
                "flange {}: start_offset + end_offset ({} mm) leave nothing of the {:.3} mm wide \
                 edge of flange {}",
                c.id,
                c.f.start_offset + c.f.end_offset,
                u1 - u0,
                plan.id
            ));
        }
        if let Some(o) = spans.iter().find(|s| c0 < s.1 - EPS && s.0 < c1 - EPS) {
            return Err(format!("flanges {} and {} overlap along the same edge", o.2, c.id));
        }
        spans.push((c0, c1, &c.id));
        place(c, edge, fr, c0, c1, Some(idx), nodes)?;
    }
    Ok(())
}

/// The region left of `pos` once `neg` is cut away. When notches cut small pieces free, the
/// largest piece is kept and the scrap dropped with a warning (a flange left on the scrap is
/// caught later by the attachment check).
fn single_region(
    pos: Vec<P2>,
    neg: Vec<Vec<P2>>,
    what: &str,
    warnings: &mut Vec<String>,
) -> Result<Vec<P2>, String> {
    if neg.is_empty() {
        let mut p = pos;
        if signed_area(&p) < 0.0 {
            p.reverse();
        }
        return Ok(p);
    }
    let loops: Vec<Vec<P2>> = region_loops(&[Group { pos: vec![pos], neg }])
        .into_iter()
        .filter(|l| signed_area(l).abs() > 1e-9)
        .collect();
    if loops.iter().any(|l| signed_area(l) < 0.0) {
        return Err(format!("{what} gets a closed cut inside it from bend notches and reliefs"));
    }
    let Some(big) = loops.iter().max_by(|a, b| signed_area(a).total_cmp(&signed_area(b))) else {
        return Err(format!("{what} is cut away completely by bend notches and reliefs"));
    };
    if loops.len() > 1 {
        let scrap: f64 = loops.iter().map(|l| signed_area(l)).sum::<f64>() - signed_area(big);
        warnings.push(format!(
            "bend reliefs cut {} small piece(s) ({scrap:.2} mm² in all) free of {what}; they \
             are left out of the part",
            loops.len() - 1
        ));
    }
    Ok(big.clone())
}

fn hole_inside(h: &LHole, region: &[P2]) -> bool {
    match h {
        LHole::Circle(c, d) => {
            point_in_poly(region, *c) && boundary_dist(*c, region) >= d / 2.0 - 1e-9
        }
        LHole::Poly(p) => {
            p.iter().all(|q| point_in_poly(region, *q))
                && (0..p.len()).all(|i| {
                    let (a, b) = (p[i], p[(i + 1) % p.len()]);
                    (0..region.len()).all(|j| {
                        !segs_touch(a, b, region[j], region[(j + 1) % region.len()])
                    })
                })
        }
    }
}

fn hole_dist(h: &LHole, poly: &[P2]) -> f64 {
    match h {
        LHole::Circle(c, d) => (point_poly_dist(*c, poly) - d / 2.0).max(0.0),
        LHole::Poly(p) => poly_dist(p, poly),
    }
}

fn build(spec: &SheetSpec) -> Result<Model, String> {
    let mut warnings = Vec::new();
    let t = spec.thickness;
    if !(t.is_finite() && t > 0.0) {
        return Err(format!("thickness must be a positive number of mm (got {t})"));
    }
    let r = spec.inside_radius();
    if !finite_nonneg(r) {
        return Err(format!("bend_radius must be 0 or more (got {r})"));
    }
    let k = spec.k_factor;
    if !(k.is_finite() && (0.0..=0.5).contains(&k)) {
        return Err(format!("k_factor must be between 0 and 0.5 (got {k})"));
    }
    if r < t - 1e-12 {
        warnings.push(format!(
            "the inside bend radius {r} mm is less than the thickness {t} mm: tight bends can \
             crack on the outside, especially in aluminium; R >= t is safer"
        ));
    }
    let relief = match spec.relief {
        Relief::Auto => Some((t, r + t)),
        Relief::Rectangular { width, depth } => {
            if !finite_nonneg(width) || !finite_nonneg(depth) {
                return Err(format!(
                    "relief width and depth must be 0 or more (got {width} and {depth})"
                ));
            }
            if width > EPS && depth > EPS { Some((width, depth)) } else { None }
        }
        Relief::None => None,
    };
    let ctx = Ctx { t, r, k };

    // The outline.
    let outline = spec.outline.clone();
    let n = outline.len();
    if n < 3 {
        return Err(format!("the outline needs at least 3 points (got {n})"));
    }
    if outline.iter().any(|p| !(p[0].is_finite() && p[1].is_finite())) {
        return Err("the outline's points must be finite numbers".into());
    }
    for i in 0..n {
        if dist(outline[i], outline[(i + 1) % n]) < 1e-6 {
            return Err(format!("outline points {i} and {} are the same point", (i + 1) % n));
        }
    }
    if !is_simple(&outline) {
        return Err("the outline crosses or touches itself; it must be a simple polygon".into());
    }
    let area = signed_area(&outline);
    if area <= 1e-9 {
        return Err(
            "the outline runs clockwise (seen from +z); list its points counter-clockwise".into()
        );
    }
    let frames: Vec<Frame> = (0..n)
        .map(|i| {
            let (a, b) = (outline[i], outline[(i + 1) % n]);
            let d = sub(b, a);
            let l = len(d);
            let e = [d[0] / l, d[1] / l];
            Frame { o: a, e, n: [e[1], -e[0]], len: l }
        })
        .collect();
    let (lo, hi) = bbox2(&outline);
    let big = 10.0 * (dist(lo, hi) + 1.0);

    let mut base_holes = Vec::new();
    for (i, h) in spec.holes.iter().enumerate() {
        base_holes.push(to_lhole(h, |p| p, &format!("hole {i} in the base"))?);
    }

    // Plan every flange.
    let mut roots: Vec<Root> = Vec::new();
    for (fi, f) in spec.flanges.iter().enumerate() {
        if f.edge >= n {
            return Err(format!(
                "flange {fi}: edge {} does not exist; the outline has {n} edges, 0 to {}",
                f.edge,
                n - 1
            ));
        }
        let same = spec.flanges.iter().filter(|g| g.edge == f.edge).count();
        let id = if same > 1 { format!("edge {} [{fi}]", f.edge) } else { format!("edge {}", f.edge) };
        let plan = make_plan(f, id, 0.0, X2::ID, &ctx, &mut warnings)?;
        check_self_collision(&plan, t, big)?;
        let mut pcs = Vec::new();
        let mut names = Vec::new();
        collect_pieces(&plan, t, 0.5, BASE, &mut pcs, &mut names);
        let mut ext = [f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY];
        for p in pcs.iter().flat_map(|pc| pc.poly.iter()) {
            ext = [ext[0].min(p[0]), ext[1].max(p[0]), ext[2].min(p[1]), ext[3].max(p[1])];
        }
        let sfar = far_s(&plan);
        let w = frames[f.edge].len - f.start_offset - f.end_offset;
        if w <= EPS {
            return Err(format!(
                "flange {}: start_offset + end_offset ({} mm) leave nothing of edge {}, which is \
                 {:.3} mm long",
                plan.id,
                f.start_offset + f.end_offset,
                f.edge,
                frames[f.edge].len
            ));
        }
        roots.push(Root {
            edge: f.edge,
            plan,
            start: f.start_offset,
            end: f.end_offset,
            smin: ext[0],
            smax: ext[1],
            hmin: ext[2],
            hmax: ext[3],
            sfar,
        });
    }
    for (i, a) in roots.iter().enumerate() {
        for b in &roots[i + 1..] {
            if a.edge == b.edge {
                let len = frames[a.edge].len;
                if a.start < len - b.end - EPS && b.start < len - a.end - EPS {
                    return Err(format!(
                        "flanges {} and {} overlap along edge {}",
                        a.plan.id, b.plan.id, a.edge
                    ));
                }
            }
        }
    }

    // Open the corners between flanges on adjacent edges.
    let g = t;
    for i in 0..n {
        let j = (i + 1) % n;
        for ia in 0..roots.len() {
            for ib in 0..roots.len() {
                if roots[ia].edge != i || roots[ib].edge != j {
                    continue;
                }
                let delta = {
                    let (ra, rb) = (&roots[ia], &roots[ib]);
                    let (fa, fb) = (&frames[i], &frames[j]);
                    let ok = |d: f64| {
                        corner_ok(
                            &Span { r: ra, fr: fa, u0: ra.start, u1: fa.len - ra.end - d },
                            &Span { r: rb, fr: fb, u0: rb.start + d, u1: fb.len - rb.end },
                            g,
                            relief,
                        )
                    };
                    if ok(0.0) {
                        continue;
                    }
                    let dmax = (fa.len - ra.start - ra.end).min(fb.len - rb.start - rb.end);
                    let steps = 4000;
                    let mut found = None;
                    let mut prev = 0.0;
                    for s in 1..=steps {
                        let d = dmax * s as f64 / steps as f64;
                        if ok(d) {
                            found = Some((prev, d));
                            break;
                        }
                        prev = d;
                    }
                    let Some((mut lo, mut hi)) = found else {
                        return Err(format!(
                            "flanges {} and {} meet at vertex {j} and would collide; they cannot be \
                             shortened enough to clear each other (they need a gap of at least {g} \
                             mm and must stay out of each other's reliefs)",
                            ra.plan.id, rb.plan.id
                        ));
                    };
                    for _ in 0..60 {
                        let mid = 0.5 * (lo + hi);
                        if ok(mid) {
                            hi = mid;
                        } else {
                            lo = mid;
                        }
                    }
                    let rounded = (hi * 1000.0 - 1e-6).ceil() / 1000.0;
                    if rounded >= hi - 1e-12 && ok(rounded) { rounded } else { hi }
                };
                roots[ia].end += delta;
                roots[ib].start += delta;
                warnings.push(format!(
                    "flanges {} and {} were each shortened by {} mm at their shared corner (vertex \
                     {j}) so they stay at least {g} mm apart and clear of each other's bend reliefs",
                    roots[ia].plan.id,
                    roots[ib].plan.id,
                    fmt_num(delta)
                ));
            }
        }
    }

    // Flanges on different edges must not run into each other.
    for (ia, a) in roots.iter().enumerate() {
        for b in &roots[ia + 1..] {
            if a.edge == b.edge {
                continue;
            }
            let (fa, fb) = (&frames[a.edge], &frames[b.edge]);
            let qa = fa.quad(a.start, fa.len - a.end, a.smin, a.smax);
            let qb = fb.quad(b.start, fb.len - b.end, b.smin, b.smax);
            let h_overlap = a.hmax.min(b.hmax) - a.hmin.max(b.hmin);
            if h_overlap > 1e-6 && convex_overlap(&qa, &qb, 1e-6) {
                return Err(format!(
                    "flanges {} and {} would run into each other when folded",
                    a.plan.id, b.plan.id
                ));
            }
        }
    }

    // Place them.
    let mut nodes: Vec<Node> = Vec::new();
    for root in &roots {
        let fr = frames[root.edge];
        place(&root.plan, root.edge, fr, root.start, fr.len - root.end, None, &mut nodes)?;
    }

    // The base with its notches, and each flange's straight part with its notches.
    let mut base_neg = Vec::new();
    for (i, fr) in frames.iter().enumerate() {
        let spans: Vec<(f64, f64, f64)> = nodes
            .iter()
            .filter(|nd| nd.parent.is_none() && nd.edge == i)
            .map(|nd| (nd.u0, nd.u1, nd.trim))
            .collect();
        base_neg.extend(edge_notches(fr, 0.0, 0.0, fr.len, &spans, relief));
    }
    let base_region = single_region(outline.clone(), base_neg, "the base", &mut warnings)?;
    for idx in 0..nodes.len() {
        if nodes[idx].ls <= EPS {
            continue;
        }
        let nd = &nodes[idx];
        let (fr, u0, u1) = (nd.fr, nd.u0, nd.u1);
        let rect = vec![
            fr.xy(u0, nd.s_tip),
            fr.xy(u1, nd.s_tip),
            fr.xy(u1, nd.s_start),
            fr.xy(u0, nd.s_start),
        ];
        let spans: Vec<(f64, f64, f64)> = nodes
            .iter()
            .filter(|c| c.parent == Some(idx))
            .map(|c| (c.u0, c.u1, c.trim))
            .collect();
        let neg = edge_notches(&fr, nd.s_tip, u0, u1, &spans, relief);
        let what = format!("flange {}", nd.id);
        nodes[idx].region = single_region(rect, neg, &what, &mut warnings)?;
    }

    // Every bend must start on material along its whole width.
    for nd in &nodes {
        let parent_region = match nd.parent {
            None => &base_region,
            Some(p) => &nodes[p].region,
        };
        let steps = 32;
        for k in 0..=steps {
            let u = nd.u0 + 1e-4 + (nd.u1 - nd.u0 - 2e-4) * k as f64 / steps as f64;
            if !point_in_poly(parent_region, nd.fr.xy(u, nd.b0 - 1e-5)) {
                return Err(format!(
                    "flange {} is not attached along its whole bend: the material it is folded \
                     from is cut away (by a relief or a neighbouring flange's notch) near u = \
                     {:.2} mm",
                    nd.id,
                    u - nd.u0
                ));
            }
        }
    }

    // Holes: inside their face, and clear of the bends.
    for h in &base_holes {
        if !hole_inside(&h.h, &base_region) {
            warnings.push(format!("{} is not wholly inside the base", h.what));
        }
    }
    for nd in &nodes {
        for h in &nd.holes {
            if nd.region.is_empty() || !hole_inside(&h.h, &nd.region) {
                warnings.push(format!(
                    "{} is not wholly on the flange's straight part (v from the bend's setback \
                     to the flange's length, u across its width)",
                    h.what
                ));
            }
        }
    }
    let strips: Vec<(Vec<P2>, &str)> = nodes
        .iter()
        .filter(|nd| nd.ba > EPS)
        .map(|nd| (nd.fr.quad(nd.u0, nd.u1, nd.b0, nd.b0 + nd.ba), nd.id.as_str()))
        .collect();
    let keep = 2.0 * t + r;
    for h in base_holes.iter().chain(nodes.iter().flat_map(|nd| nd.holes.iter())) {
        for (q, id) in &strips {
            let d = hole_dist(&h.h, q);
            if d < keep - 1e-9 {
                warnings.push(format!(
                    "{} is {d:.2} mm from the bend of flange {id}; holes closer than 2 t + R = \
                     {keep:.2} mm to a bend are pulled out of shape when it is bent",
                    h.what
                ));
            }
        }
    }

    // The flat pattern: base, bend regions and flanges, which must not overlap.
    let mut groups = vec![Group { pos: vec![base_region.clone()], neg: vec![] }];
    let mut sum = signed_area(&base_region);
    for nd in &nodes {
        if !nd.region.is_empty() {
            sum += signed_area(&nd.region);
            groups.push(Group { pos: vec![nd.region.clone()], neg: vec![] });
        }
    }
    for (q, _) in &strips {
        sum += signed_area(q).abs();
        groups.push(Group { pos: vec![q.clone()], neg: vec![] });
    }
    let (flat_outline, flat_voids) = if groups.len() == 1 {
        (base_region.clone(), Vec::new())
    } else {
        let loops: Vec<Vec<P2>> = region_loops(&groups)
            .into_iter()
            .filter(|l| signed_area(l).abs() > 1e-9)
            .collect();
        let union: f64 = loops.iter().map(|l| signed_area(l)).sum();
        if union < sum - 1e-6 * sum.max(1.0) {
            return Err(format!(
                "the flat pattern overlaps itself by {:.3} mm²: some flanges would need the same \
                 sheet when laid flat; shorten them or add offsets",
                sum - union
            ));
        }
        let (outer, voids): (Vec<_>, Vec<_>) = loops.into_iter().partition(|l| signed_area(l) > 0.0);
        if outer.len() != 1 {
            return Err(format!("the flat pattern comes out in {} pieces", outer.len()));
        }
        (outer.into_iter().next().unwrap_or_default(), voids)
    };

    Ok(Model { t, r, base_region, base_holes, nodes, flat_outline, flat_voids, warnings })
}

fn cutter(h: &LHole, map: impl Fn(P2, f64) -> P3, normal: P3, t: f64) -> Solid {
    let o = CUT_OVERSHOOT;
    match h {
        LHole::Poly(pts) => Solid::Prism {
            outline: pts.iter().map(|p| map(*p, -o)).collect(),
            dir: mul3(normal, t + 2.0 * o),
        },
        LHole::Circle(c, d) => {
            let rim = [c[0] + d / 2.0, c[1]];
            Solid::Revolve {
                outline: vec![map(*c, -o), map(rim, -o), map(rim, t + o), map(*c, t + o)],
                origin: map(*c, 0.0),
                axis: normal,
                angle: 360.0,
            }
        }
    }
}

// ============================================================================================
// 2D geometry
// ============================================================================================

fn sub(a: P2, b: P2) -> P2 {
    [a[0] - b[0], a[1] - b[1]]
}
fn add(a: P2, b: P2) -> P2 {
    [a[0] + b[0], a[1] + b[1]]
}
fn mul(a: P2, k: f64) -> P2 {
    [a[0] * k, a[1] * k]
}
fn dot(a: P2, b: P2) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}
fn cross(a: P2, b: P2) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}
fn len(a: P2) -> f64 {
    a[0].hypot(a[1])
}
fn dist(a: P2, b: P2) -> f64 {
    len(sub(a, b))
}

fn bbox2(pts: &[P2]) -> (P2, P2) {
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    for p in pts {
        lo = [lo[0].min(p[0]), lo[1].min(p[1])];
        hi = [hi[0].max(p[0]), hi[1].max(p[1])];
    }
    if pts.is_empty() { ([0.0; 2], [0.0; 2]) } else { (lo, hi) }
}

fn signed_area(poly: &[P2]) -> f64 {
    let n = poly.len();
    (0..n).map(|i| cross(poly[i], poly[(i + 1) % n])).sum::<f64>() / 2.0
}

/// Signed area and the centroid's x of a polygon.
fn area_centroid_x(poly: &[P2]) -> (f64, f64) {
    let n = poly.len();
    let mut a = 0.0;
    let mut cx = 0.0;
    for i in 0..n {
        let (p, q) = (poly[i], poly[(i + 1) % n]);
        let c = cross(p, q);
        a += c;
        cx += (p[0] + q[0]) * c;
    }
    a /= 2.0;
    if a.abs() < 1e-300 { (0.0, 0.0) } else { (a, cx / (6.0 * a)) }
}

fn point_in_poly(poly: &[P2], q: P2) -> bool {
    let n = poly.len();
    let mut inside = false;
    let mut j = n.wrapping_sub(1);
    for i in 0..n {
        let (a, b) = (poly[i], poly[j]);
        if (a[1] > q[1]) != (b[1] > q[1]) {
            let x = a[0] + (q[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if q[0] < x {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

fn point_seg_dist(p: P2, a: P2, b: P2) -> f64 {
    let d = sub(b, a);
    let l2 = dot(d, d);
    let t = if l2 > 0.0 { (dot(sub(p, a), d) / l2).clamp(0.0, 1.0) } else { 0.0 };
    dist(p, add(a, mul(d, t)))
}

fn boundary_dist(p: P2, poly: &[P2]) -> f64 {
    (0..poly.len())
        .map(|i| point_seg_dist(p, poly[i], poly[(i + 1) % poly.len()]))
        .fold(f64::INFINITY, f64::min)
}

/// Whether two closed segments cross or touch.
fn segs_touch(a: P2, b: P2, c: P2, d: P2) -> bool {
    let tol = 1e-12;
    let o1 = cross(sub(b, a), sub(c, a));
    let o2 = cross(sub(b, a), sub(d, a));
    let o3 = cross(sub(d, c), sub(a, c));
    let o4 = cross(sub(d, c), sub(b, c));
    let opposite = |x: f64, y: f64| (x > tol && y < -tol) || (x < -tol && y > tol);
    if opposite(o1, o2) && opposite(o3, o4) {
        return true;
    }
    point_seg_dist(c, a, b) < 1e-9
        || point_seg_dist(d, a, b) < 1e-9
        || point_seg_dist(a, c, d) < 1e-9
        || point_seg_dist(b, c, d) < 1e-9
}

fn seg_seg_dist(a: P2, b: P2, c: P2, d: P2) -> f64 {
    if segs_touch(a, b, c, d) {
        return 0.0;
    }
    point_seg_dist(a, c, d)
        .min(point_seg_dist(b, c, d))
        .min(point_seg_dist(c, a, b))
        .min(point_seg_dist(d, a, b))
}

/// Distance between two polygons (0 when they touch, cross or one holds the other).
fn poly_dist(a: &[P2], b: &[P2]) -> f64 {
    if point_in_poly(b, a[0]) || point_in_poly(a, b[0]) {
        return 0.0;
    }
    let mut best = f64::INFINITY;
    for i in 0..a.len() {
        for j in 0..b.len() {
            let d = seg_seg_dist(a[i], a[(i + 1) % a.len()], b[j], b[(j + 1) % b.len()]);
            best = best.min(d);
        }
    }
    best
}

fn point_poly_dist(p: P2, poly: &[P2]) -> f64 {
    if point_in_poly(poly, p) { 0.0 } else { boundary_dist(p, poly) }
}

fn is_simple(poly: &[P2]) -> bool {
    let n = poly.len();
    for i in 0..n {
        let (a, b) = (poly[i], poly[(i + 1) % n]);
        for j in (i + 1)..n {
            let (c, d) = (poly[j], poly[(j + 1) % n]);
            if j == i + 1 {
                // a-b then b-d: d must not fold back onto a-b, nor a onto b-d.
                if point_seg_dist(d, a, b) < 1e-9 || point_seg_dist(a, b, d) < 1e-9 {
                    return false;
                }
            } else if i == 0 && j == n - 1 {
                // c-a then a-b.
                if point_seg_dist(c, a, b) < 1e-9 || point_seg_dist(b, c, a) < 1e-9 {
                    return false;
                }
            } else if segs_touch(a, b, c, d) {
                return false;
            }
        }
    }
    true
}

/// Separating-axis test for two convex polygons: true when they overlap by more than `tol`.
fn convex_overlap(a: &[P2], b: &[P2], tol: f64) -> bool {
    for poly in [a, b] {
        for i in 0..poly.len() {
            let e = sub(poly[(i + 1) % poly.len()], poly[i]);
            let l = len(e);
            if l < 1e-12 {
                continue;
            }
            let ax = [-e[1] / l, e[0] / l];
            let proj = |p: &[P2]| {
                p.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), q| {
                    let d = dot(*q, ax);
                    (lo.min(d), hi.max(d))
                })
            };
            let (a0, a1) = proj(a);
            let (b0, b1) = proj(b);
            if a1.min(b1) - a0.max(b0) <= tol {
                return false;
            }
        }
    }
    true
}

/// Whether segment p-q passes through the interior of a convex polygon (Cyrus-Beck).
fn seg_hits_convex(p: P2, q: P2, poly: &[P2]) -> bool {
    let s = signed_area(poly);
    if s.abs() < 1e-12 {
        return false;
    }
    let d = sub(q, p);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
        let e = sub(b, a);
        let out = if s > 0.0 { [e[1], -e[0]] } else { [-e[1], e[0]] };
        let num = dot(out, sub(p, a));
        let den = dot(out, d);
        if den.abs() < 1e-15 {
            if num >= -1e-12 {
                return false;
            }
            continue;
        }
        let t = -num / den;
        if den < 0.0 {
            t0 = t0.max(t);
        } else {
            t1 = t1.min(t);
        }
        if t0 >= t1 - 1e-12 {
            return false;
        }
    }
    true
}

/// A region: inside any `pos` polygon and inside none of the `neg` ones.
struct Group {
    pos: Vec<Vec<P2>>,
    neg: Vec<Vec<P2>>,
}

impl Group {
    fn contains(&self, q: P2) -> bool {
        self.pos.iter().any(|p| point_in_poly(p, q)) && !self.neg.iter().any(|p| point_in_poly(p, q))
    }
}

fn vid(verts: &mut Vec<P2>, p: P2) -> usize {
    if let Some(k) = verts.iter().position(|v| dist(*v, p) < 1e-7) {
        return k;
    }
    verts.push(p);
    verts.len() - 1
}

/// The boundary of the union of the groups, as closed loops with the region on their left
/// (outer boundaries counter-clockwise, holes clockwise). Every edge of every polygon is split
/// where it meets another, and each piece is kept when the region is on one side of it only.
fn region_loops(groups: &[Group]) -> Vec<Vec<P2>> {
    let mut segs: Vec<(P2, P2)> = Vec::new();
    for g in groups {
        for poly in g.pos.iter().chain(g.neg.iter()) {
            for i in 0..poly.len() {
                let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
                if dist(a, b) > 1e-12 {
                    segs.push((a, b));
                }
            }
        }
    }
    let n = segs.len();
    let mut cuts: Vec<Vec<(f64, P2)>> = vec![Vec::new(); n];
    for i in 0..n {
        for j in (i + 1)..n {
            let (p, p2) = segs[i];
            let (q, q2) = segs[j];
            let r = sub(p2, p);
            let s = sub(q2, q);
            let (lr, ls) = (len(r), len(s));
            let rxs = cross(r, s);
            let qp = sub(q, p);
            if rxs.abs() > 1e-12 * lr * ls {
                let tt = cross(qp, s) / rxs;
                let uu = cross(qp, r) / rxs;
                let e = 1e-9;
                if tt > -e && tt < 1.0 + e && uu > -e && uu < 1.0 + e {
                    let x = add(p, mul(r, tt));
                    cuts[i].push((tt, x));
                    cuts[j].push((uu, x));
                }
            } else if (cross(qp, r) / lr).abs() < 1e-9 {
                for x in [q, q2] {
                    cuts[i].push((dot(sub(x, p), r) / (lr * lr), x));
                }
                for x in [p, p2] {
                    cuts[j].push((dot(sub(x, q), s) / (ls * ls), x));
                }
            }
        }
    }
    let mut verts: Vec<P2> = Vec::new();
    let mut seen: HashSet<(usize, usize)> = HashSet::new();
    let mut edges: Vec<(usize, usize)> = Vec::new();
    for (i, &(a, b)) in segs.iter().enumerate() {
        let mut pts: Vec<(f64, P2)> = vec![(0.0, a), (1.0, b)];
        pts.extend(cuts[i].iter().copied().filter(|(t, _)| *t > 1e-9 && *t < 1.0 - 1e-9));
        pts.sort_by(|x, y| x.0.total_cmp(&y.0));
        for w in pts.windows(2) {
            let va = vid(&mut verts, w[0].1);
            let vb = vid(&mut verts, w[1].1);
            if va != vb && seen.insert((va.min(vb), va.max(vb))) {
                edges.push((va, vb));
            }
        }
    }
    let inside = |q: P2| groups.iter().any(|g| g.contains(q));
    let mut directed: Vec<(usize, usize)> = Vec::new();
    for &(a, b) in &edges {
        let (pa, pb) = (verts[a], verts[b]);
        let d = sub(pb, pa);
        let l = len(d);
        if l < 1e-9 {
            continue;
        }
        let m = mul(add(pa, pb), 0.5);
        let left = [-d[1] / l, d[0] / l];
        let h = 1e-6;
        let li = inside(add(m, mul(left, h)));
        let ri = inside(sub(m, mul(left, h)));
        if li && !ri {
            directed.push((a, b));
        } else if ri && !li {
            directed.push((b, a));
        }
    }
    let mut out_of: Vec<Vec<usize>> = vec![Vec::new(); verts.len()];
    for (k, &(a, _)) in directed.iter().enumerate() {
        out_of[a].push(k);
    }
    let mut used = vec![false; directed.len()];
    let mut loops = Vec::new();
    for k0 in 0..directed.len() {
        if used[k0] {
            continue;
        }
        let start = directed[k0].0;
        let mut lp = Vec::new();
        let mut k = k0;
        loop {
            used[k] = true;
            let (a, b) = directed[k];
            lp.push(verts[a]);
            if b == start {
                break;
            }
            let din = sub(verts[b], verts[a]);
            let turn = |c: usize| {
                let dout = sub(verts[directed[c].1], verts[b]);
                cross(din, dout).atan2(dot(din, dout))
            };
            let next = out_of[b]
                .iter()
                .copied()
                .filter(|&c| !used[c])
                .max_by(|&x, &y| turn(x).total_cmp(&turn(y)));
            match next {
                Some(c) => k = c,
                None => {
                    lp.clear();
                    break;
                }
            }
        }
        if lp.len() >= 3 {
            loops.push(simplify(lp));
        }
    }
    loops.into_iter().filter(|l| l.len() >= 3).collect()
}

/// Drops repeated points and points in the middle of straight runs.
fn simplify(mut lp: Vec<P2>) -> Vec<P2> {
    loop {
        let n = lp.len();
        if n < 3 {
            return lp;
        }
        let mut removed = false;
        for i in 0..n {
            let (p, c, q) = (lp[(i + n - 1) % n], lp[i], lp[(i + 1) % n]);
            let (a, b) = (sub(c, p), sub(q, c));
            let (la, lb) = (len(a), len(b));
            if la < 1e-9 || lb < 1e-9 || (cross(a, b).abs() < 1e-9 * la * lb && dot(a, b) > 0.0) {
                lp.remove(i);
                removed = true;
                break;
            }
        }
        if !removed {
            return lp;
        }
    }
}

// ============================================================================================
// 3D helpers
// ============================================================================================

fn sub3(a: P3, b: P3) -> P3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn mul3(a: P3, k: f64) -> P3 {
    [a[0] * k, a[1] * k, a[2] * k]
}
fn dot3(a: P3, b: P3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn norm3(a: P3) -> f64 {
    dot3(a, a).sqrt()
}
fn unit3(a: P3) -> P3 {
    let l = norm3(a);
    if l > 0.0 { mul3(a, 1.0 / l) } else { a }
}
/// Twice the vector area of a planar polygon (Newell's method).
fn newell(p: &[P3]) -> P3 {
    let mut n = [0.0; 3];
    for i in 0..p.len() {
        let (a, b) = (p[i], p[(i + 1) % p.len()]);
        n[0] += (a[1] - b[1]) * (a[2] + b[2]);
        n[1] += (a[2] - b[2]) * (a[0] + b[0]);
        n[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    n
}

// ============================================================================================
// Tests
// ============================================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() <= tol
    }

    fn rect(w: f64, h: f64) -> Vec<[f64; 2]> {
        vec![[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]]
    }

    fn spec(outline: Vec<[f64; 2]>, flanges: Vec<Flange>) -> SheetSpec {
        SheetSpec { thickness: 1.0, outline, flanges, ..SheetSpec::default() }
    }

    fn add3(a: P3, b: P3) -> P3 {
        [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
    }
    fn cross3(a: P3, b: P3) -> P3 {
        [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
    }
    fn rotate(p: P3, o: P3, axis: P3, deg: f64) -> P3 {
        let k = unit3(axis);
        let v = sub3(p, o);
        let (s, c) = deg.to_radians().sin_cos();
        let r = add3(
            add3(mul3(v, c), mul3(cross3(k, v), s)),
            mul3(k, dot3(k, v) * (1.0 - c)),
        );
        add3(o, r)
    }

    /// 2D coordinates of a planar polygon and a projection for points.
    fn plane(outline: &[P3]) -> (P3, P3, P3, P3) {
        let n = unit3(newell(outline));
        let o = outline[0];
        let u = unit3(sub3(outline[1], outline[0]));
        let v = cross3(n, u);
        (o, u, v, n)
    }

    fn inside2(poly: &[P2], q: P2, m: f64) -> bool {
        point_in_poly(poly, q) && boundary_dist(q, poly) > m
    }

    /// Whether `p` is inside the solid by more than `m`.
    fn contains(s: &Solid, p: P3, m: f64) -> bool {
        match s {
            Solid::Prism { outline, dir } => {
                let (o, u, v, n) = plane(outline);
                let h = dot3(*dir, n);
                let lam = dot3(sub3(p, o), n) / h;
                if lam * h.abs() <= m || (1.0 - lam) * h.abs() <= m {
                    return false;
                }
                let q = sub3(p, mul3(*dir, lam));
                let poly: Vec<P2> =
                    outline.iter().map(|x| [dot3(sub3(*x, o), u), dot3(sub3(*x, o), v)]).collect();
                inside2(&poly, [dot3(sub3(q, o), u), dot3(sub3(q, o), v)], m)
            }
            Solid::Revolve { outline, origin, axis, angle } => {
                let a = unit3(*axis);
                let c = outline.iter().fold([0.0; 3], |acc, x| add3(acc, mul3(*x, 0.25)));
                let cr = sub3(c, *origin);
                let rf = unit3(sub3(cr, mul3(a, dot3(cr, a))));
                let rel = sub3(p, *origin);
                let h = dot3(rel, a);
                let rad = sub3(rel, mul3(a, h));
                let r = norm3(rad);
                let mut phi = dot3(cross3(rf, rad), a).atan2(dot3(rf, rad));
                if phi < 0.0 {
                    phi += 2.0 * std::f64::consts::PI;
                }
                let amax = angle.to_radians();
                if *angle < 360.0 {
                    let mang = m / r.max(1e-9);
                    if phi <= mang || phi >= amax - mang {
                        return false;
                    }
                }
                let poly: Vec<P2> = outline
                    .iter()
                    .map(|x| {
                        let d = sub3(*x, *origin);
                        [dot3(d, rf), dot3(d, a)]
                    })
                    .collect();
                inside2(&poly, [r, h], m)
            }
        }
    }

    fn bbox(s: &Solid) -> (P3, P3) {
        let pts: Vec<P3> = match s {
            Solid::Prism { outline, dir } => {
                outline.iter().flat_map(|p| [*p, add3(*p, *dir)]).collect()
            }
            Solid::Revolve { outline, origin, axis, angle } => (0..=72)
                .flat_map(|k| {
                    let th = angle * k as f64 / 72.0;
                    outline.iter().map(move |p| rotate(*p, *origin, *axis, th))
                })
                .collect(),
        };
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for p in pts {
            for i in 0..3 {
                lo[i] = lo[i].min(p[i] - 0.05);
                hi[i] = hi[i].max(p[i] + 0.05);
            }
        }
        (lo, hi)
    }

    fn grid(lo: P3, hi: P3, n: usize) -> Vec<P3> {
        let mut v = Vec::new();
        for i in 0..n {
            for j in 0..n {
                for k in 0..n {
                    let f = |a: f64, b: f64, x: usize| a + (b - a) * (x as f64 + 0.5) / n as f64;
                    v.push([f(lo[0], hi[0], i), f(lo[1], hi[1], j), f(lo[2], hi[2], k)]);
                }
            }
        }
        v
    }

    /// No two solids share volume (sampled on a grid over each pair's common bounding box).
    fn assert_no_overlaps(solids: &[Solid]) {
        for i in 0..solids.len() {
            for j in (i + 1)..solids.len() {
                let (a0, a1) = bbox(&solids[i]);
                let (b0, b1) = bbox(&solids[j]);
                let lo = [a0[0].max(b0[0]), a0[1].max(b0[1]), a0[2].max(b0[2])];
                let hi = [a1[0].min(b1[0]), a1[1].min(b1[1]), a1[2].min(b1[2])];
                if (0..3).any(|k| lo[k] >= hi[k]) {
                    continue;
                }
                let hits = grid(lo, hi, 24)
                    .into_iter()
                    .filter(|p| contains(&solids[i], *p, 1e-6) && contains(&solids[j], *p, 1e-6))
                    .count();
                assert_eq!(hits, 0, "solids {i} and {j} overlap");
            }
        }
    }

    /// Every bend starts against another solid and its flange continues it.
    fn assert_attached(f: &Folded) {
        for (k, s) in f.solids.iter().enumerate() {
            let Solid::Revolve { outline, origin, axis, angle } = s else { continue };
            let c0 = outline.iter().fold([0.0; 3], |acc, x| add3(acc, mul3(*x, 0.25)));
            let a = unit3(*axis);
            let t0 = unit3(cross3(a, sub3(c0, *origin)));
            let back = sub3(c0, mul3(t0, 1e-3));
            let other = |p: P3| f.solids.iter().enumerate().any(|(i, o)| i != k && contains(o, p, 1e-6));
            assert!(other(back), "bend {k} does not start on another solid");
            let c1 = rotate(c0, *origin, *axis, *angle);
            let t1 = unit3(cross3(a, sub3(c1, *origin)));
            let fwd = add3(c1, mul3(t1, 1e-3));
            assert!(other(fwd), "bend {k} has no flange after it");
        }
    }

    fn prism_pts(s: &Solid) -> Vec<P3> {
        match s {
            Solid::Prism { outline, dir } => {
                outline.iter().flat_map(|p| [*p, add3(*p, *dir)]).collect()
            }
            _ => panic!("not a prism"),
        }
    }

    fn range(pts: &[P3], i: usize) -> (f64, f64) {
        pts.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| (lo.min(p[i]), hi.max(p[i])))
    }

    // ---- 1 ----
    #[test]
    fn allowance_and_deduction() {
        let ba = bend_allowance(90.0, 1.0, 1.0, 0.44);
        assert!(close(ba, std::f64::consts::FRAC_PI_2 * 1.44, 1e-12));
        assert!(close(ba, 2.2619, 1e-4));
        let bd = bend_deduction(90.0, 1.0, 1.0, 0.44);
        assert!(close(bd, 4.0 - ba, 1e-12));
        assert!(close(bd, 1.7381, 1e-4));
        // 45 degrees: textbook 2 (R + t) tan(22.5°) - BA.
        let bd45 = bend_deduction(45.0, 2.0, 1.5, 0.4);
        let ba45 = 45f64.to_radians() * (2.0 + 0.6);
        assert!(close(bd45, 2.0 * 3.5 * 22.5f64.to_radians().tan() - ba45, 1e-12));
        // Above 90 the setback is R + t (tangent convention), so a hem stays finite.
        assert!(close(bend_deduction(180.0, 1.0, 1.0, 0.5), 4.0 - std::f64::consts::PI * 1.5, 1e-12));
        assert!(close(outside_setback(90.0, 1.0, 1.0), 2.0, 1e-12));
    }

    // ---- 2 ----
    #[test]
    fn l_bracket() {
        let (t, r) = (1.0, 1.0);
        let s = spec(rect(40.0, 30.0), vec![Flange::new(0, 20.0)]);
        let ba = bend_allowance(90.0, r, t, 0.44);
        let bd = bend_deduction(90.0, r, t, 0.44);

        // Flat: the flange folds from edge 0 (y = 0) toward -y. With the bend outside, the base's
        // outer dimension to the virtual sharp is 30 + (R + t), so the blank is
        // (30 + R + t) + 20 - BD along y; its width is 40.
        let fl = flat(&s).unwrap();
        assert!(close(fl.size[1], (30.0 + r + t) + 20.0 - bd, 1e-9), "{:?}", fl.size);
        assert!(close(fl.size[0], 40.0, 1e-9));
        assert!(close(fl.min[1], -(ba + 20.0 - (r + t)), 1e-9));
        // With the flange's outer face flush with the edge (material inside) the outer
        // dimensions are 30 and 20 exactly: blank = 30 + 20 - BD.
        let mut s_in = s.clone();
        s_in.flanges[0].position = FlangePosition::MaterialInside;
        let fl_in = flat(&s_in).unwrap();
        assert!(close(fl_in.size[1], 30.0 + 20.0 - bd, 1e-9), "{:?}", fl_in.size);
        let f_in = fold(&s_in).unwrap();
        let (y0, _) = range(&prism_pts(&f_in.solids[2]), 1);
        assert!(close(y0, 0.0, 1e-9), "outer face flush with the edge: {y0}");

        let f = fold(&s).unwrap();
        assert_eq!(f.solids.len(), 3);
        assert!(f.warnings.is_empty(), "{:?}", f.warnings);
        let pts = prism_pts(&f.solids[2]);
        let (z0, z1) = range(&pts, 2);
        assert!(close(z1, 20.0, 1e-9), "far edge at z = {z1}");
        assert!(close(z0, t + r, 1e-9));
        let (y0, y1) = range(&pts, 1);
        assert!(close(y0, -(r + t), 1e-9) && close(y1, -r, 1e-9));

        // Volume: base + bend sector × width + straight flange, exactly.
        let w = 40.0;
        let sector = std::f64::consts::FRAC_PI_2 / 2.0 * ((r + t).powi(2) - r * r);
        let expect = 40.0 * 30.0 * t + sector * w + (20.0 - (r + t)) * w * t;
        let vol: f64 = f.solids.iter().map(Solid::volume).sum();
        assert!(close(vol, expect, 1e-9), "{vol} vs {expect}");
        // The flat blank differs only by the bend: its region is BA long, the folded sector
        // holds w t angle (R + t/2), so the difference is w t angle (t/2 - k t).
        let flat_vol = signed_area(&fl.outline) * t;
        let diff = w * t * std::f64::consts::FRAC_PI_2 * (t / 2.0 - 0.44 * t);
        assert!(close(vol - flat_vol, diff, 1e-9), "{} vs {diff}", vol - flat_vol);

        // The point-in-solid test agrees with the analytic bend volume.
        let (lo, hi) = bbox(&f.solids[1]);
        let n = 60;
        let cell = (0..3).map(|i| (hi[i] - lo[i]) / n as f64).product::<f64>();
        let est = grid(lo, hi, n).into_iter().filter(|p| contains(&f.solids[1], *p, 0.0)).count()
            as f64
            * cell;
        assert!(close(est, sector * w, 0.03 * sector * w), "{est} vs {}", sector * w);
        assert_no_overlaps(&f.solids);
        assert_attached(&f);
        assert_eq!(f.bends.len(), 1);
        assert_eq!(f.bends[0].id, "edge 0");
        assert!(close(f.bends[0].allowance, ba, 1e-12));
    }

    // ---- 3 ----
    #[test]
    fn u_channel_and_box_tray() {
        let u = spec(rect(60.0, 30.0), vec![Flange::new(0, 15.0), Flange::new(2, 15.0)]);
        let f = fold(&u).unwrap();
        assert!(f.warnings.is_empty(), "{:?}", f.warnings);
        assert_eq!(f.solids.len(), 5);
        assert_no_overlaps(&f.solids);
        assert_attached(&f);
        // The flange on edge 2 (y = 30, folding toward +y) also reaches z = 15.
        let (_, z1) = range(&prism_pts(&f.solids[4]), 2);
        assert!(close(z1, 15.0, 1e-9));
        let (y0, y1) = range(&prism_pts(&f.solids[4]), 1);
        assert!(close(y0, 31.0, 1e-9) && close(y1, 32.0, 1e-9));

        let tray = spec(rect(100.0, 60.0), (0..4).map(|e| Flange::new(e, 20.0)).collect());
        let f = fold(&tray).unwrap();
        assert_eq!(f.solids.len(), 9);
        let corner_warnings = f.warnings.iter().filter(|w| w.contains("shortened")).count();
        assert_eq!(corner_warnings, 4, "{:?}", f.warnings);
        assert_no_overlaps(&f.solids);
        assert_attached(&f);
        let fl = flat(&tray).unwrap();
        assert!(is_simple(&fl.outline));
        assert!(fl.holes.is_empty());
        assert_eq!(fl.bend_lines.len(), 4);
        // Each flange was shortened by R + t = 2 at each corner (it must clear the
        // neighbouring flange's relief).
        let bl = &fl.bend_lines[0];
        assert!(close(dist(bl.a, bl.b), 100.0 - 4.0, 1e-6), "{}", dist(bl.a, bl.b));

        // Material-inside tray: the trims meet at the corners too.
        let mut tray_in = tray.clone();
        for fl in &mut tray_in.flanges {
            fl.position = FlangePosition::MaterialInside;
        }
        let f = fold(&tray_in).unwrap();
        assert_no_overlaps(&f.solids);
        assert_attached(&f);
        // Outer faces flush with the original outline.
        let (x0, x1) = range(&prism_pts(&f.solids[0]), 0);
        assert!(x0 > 0.0 && x1 < 100.0);
        let (_, y1) = range(&prism_pts(&f.solids[6]), 1);
        assert!(close(y1, 60.0, 1e-9), "{y1}");
    }

    // ---- 4 ----
    #[test]
    fn hem_down_and_45() {
        let (t, r) = (1.0, 1.0);
        let base = rect(40.0, 30.0);
        // Hem: folded back over the base; 10 long from its nose (outermost point) to its tip.
        let hem = Flange { angle: 180.0, ..Flange::new(0, 10.0) };
        let f = fold(&spec(base.clone(), vec![hem])).unwrap();
        let pts = prism_pts(&f.solids[2]);
        let (y0, y1) = range(&pts, 1);
        let (z0, z1) = range(&pts, 2);
        assert!(close(y1, 10.0 - (r + t), 1e-9), "tip at y = {y1}");
        assert!(close(y0, 0.0, 1e-9));
        assert!(close(z0, 2.0 * r + t, 1e-9) && close(z1, 2.0 * r + 2.0 * t, 1e-9));
        // The nose sticks out R + t beyond the edge.
        let (lo, _) = bbox(&f.solids[1]);
        assert!(close(lo[1] + 0.05, -(r + t), 2e-3));
        assert_no_overlaps(&f.solids);
        assert_attached(&f);

        // Down 90: the outside of the bend is the top face, so the far edge is at t - 20.
        let down = Flange { up: false, ..Flange::new(0, 20.0) };
        let f = fold(&spec(base.clone(), vec![down])).unwrap();
        let pts = prism_pts(&f.solids[2]);
        let (z0, z1) = range(&pts, 2);
        let (y0, y1) = range(&pts, 1);
        assert!(close(z0, t - 20.0, 1e-9), "far edge at z = {z0}");
        assert!(close(z1, -r, 1e-9));
        assert!(close(y0, -(r + t), 1e-9) && close(y1, -r, 1e-9));
        assert_no_overlaps(&f.solids);
        assert_attached(&f);
        let fl = flat(&spec(base.clone(), vec![Flange { up: false, ..Flange::new(0, 20.0) }])).unwrap();
        assert!(!fl.bend_lines[0].up);

        // 45 up: the far edge's outer corner is L along the flange from the virtual sharp,
        // which is (R + t) tan(22.5°) beyond the edge.
        let l = 20.0;
        let f45 = Flange { angle: 45.0, ..Flange::new(0, l) };
        let f = fold(&spec(base, vec![f45])).unwrap();
        let sb = (r + t) * 22.5f64.to_radians().tan();
        let c = 45f64.to_radians().cos();
        let outer_tip = [-(sb + l * c), l * c]; // (y, z)
        let inner_tip = [outer_tip[0] + t * c, outer_tip[1] + t * c];
        let pts = prism_pts(&f.solids[2]);
        let has = |yz: [f64; 2]| pts.iter().any(|p| close(p[1], yz[0], 1e-9) && close(p[2], yz[1], 1e-9));
        assert!(has(outer_tip), "outer tip {outer_tip:?} not in {pts:?}");
        assert!(has(inner_tip));
        assert_no_overlaps(&f.solids);
        assert_attached(&f);
    }

    // ---- 5 ----
    #[test]
    fn nested_z_and_hat() {
        let (t, r) = (1.0, 1.0);
        let (l1, l2) = (20.0, 15.0);
        // Z: up 20 on edge 0, then down (outward, away from the base) 15 off its far edge.
        let child = Flange { up: false, ..Flange::new(0, l2) };
        let z = spec(rect(40.0, 30.0), vec![Flange { flanges: vec![child.clone()], ..Flange::new(0, l1) }]);
        let f = fold(&z).unwrap();
        assert_eq!(f.solids.len(), 5);
        assert_eq!(f.bends[1].id, "edge 0 / edge 0");
        // With the nested bend outside, the parent keeps its 20 and the nested flange sits on
        // top of it: its outer (top) face at z = 20 + R + t; its length runs from the parent's
        // inner face (y = -R) outward, so its tip is at y = -(R + 15).
        let pts = prism_pts(&f.solids[4]);
        let (z0, z1) = range(&pts, 2);
        let (y0, y1) = range(&pts, 1);
        assert!(close(z1, l1 + r + t, 1e-9), "{z1}");
        assert!(close(z0, l1 + r, 1e-9));
        assert!(close(y0, -(r + l2), 1e-9), "tip at y = {y0}");
        assert!(close(y1, -(2.0 * r + t), 1e-9));
        assert_no_overlaps(&f.solids);
        assert_attached(&f);

        // Material inside: the overall height is exactly 20.
        let mut z_in = z.clone();
        z_in.flanges[0].flanges[0].position = FlangePosition::MaterialInside;
        let f = fold(&z_in).unwrap();
        let pts = prism_pts(&f.solids[4]);
        assert!(close(range(&pts, 2).1, l1, 1e-9));
        assert!(close(range(&pts, 1).0, -(r + l2), 1e-9));
        assert_no_overlaps(&f.solids);
        assert_attached(&f);
        // Flat: base 30 + parent + nested, each to its virtual sharps, minus one BD per bend.
        let bd = bend_deduction(90.0, r, t, 0.44);
        let fl = flat(&z_in).unwrap();
        // (The nested flange's outer dimension is its length: it is measured on the outside of
        // its own bend, the parent's top face.)
        assert!(close(fl.size[1], (30.0 + r + t) + l1 + l2 - 2.0 * bd, 1e-9), "{:?}", fl.size);

        // Hat: a channel with outward brims on both sides; C channel: lips pointing inward.
        let hat = spec(
            rect(50.0, 30.0),
            vec![
                Flange { flanges: vec![child.clone()], ..Flange::new(0, l1) },
                Flange { flanges: vec![child], ..Flange::new(2, l1) },
            ],
        );
        let f = fold(&hat).unwrap();
        assert_no_overlaps(&f.solids);
        assert_attached(&f);
        let pts = prism_pts(&f.solids[8]);
        assert!(close(range(&pts, 1).1, 30.0 + r + l2, 1e-9));
        let lip = Flange::new(0, 8.0);
        let c = spec(
            rect(50.0, 30.0),
            vec![
                Flange { flanges: vec![lip.clone()], ..Flange::new(0, l1) },
                Flange { flanges: vec![lip], ..Flange::new(2, l1) },
            ],
        );
        let f = fold(&c).unwrap();
        assert_no_overlaps(&f.solids);
        assert_attached(&f);
        let pts = prism_pts(&f.solids[4]);
        // The lip reaches 8 from the parent's outer face (y = -(R + t)) back over the base.
        assert!(close(range(&pts, 1).1, -(r + t) + 8.0, 1e-9));
        // Lips long enough to meet in the middle collide.
        let long = Flange::new(0, 20.0);
        let bad = spec(
            rect(50.0, 30.0),
            vec![
                Flange { flanges: vec![long.clone()], ..Flange::new(0, l1) },
                Flange { flanges: vec![long], ..Flange::new(2, l1) },
            ],
        );
        assert!(fold(&bad).unwrap_err().contains("run into each other"));
    }

    fn parse_dxf(s: &str) -> Vec<(i32, String)> {
        let lines: Vec<&str> = s.lines().collect();
        lines.chunks(2).map(|c| (c[0].trim().parse().unwrap(), c[1].to_string())).collect()
    }

    // ---- 6 ----
    #[test]
    fn flat_pattern_holes_and_dxf() {
        let (t, r) = (1.0, 1.0);
        let ba = bend_allowance(90.0, r, t, 0.44);
        let mut s = spec(
            rect(40.0, 30.0),
            vec![Flange {
                holes: vec![
                    Hole::Circle { c: [20.0, 12.0], d: 4.0 },
                    Hole::Polygon { points: vec![[5.0, 8.0], [9.0, 8.0], [9.0, 16.0], [5.0, 16.0]] },
                ],
                start_offset: 5.0,
                ..Flange::new(0, 20.0)
            }],
        );
        s.holes = vec![
            Hole::Circle { c: [20.0, 20.0], d: 6.0 },
            Hole::Polygon { points: vec![[30.0, 20.0], [35.0, 20.0], [35.0, 25.0]] },
        ];
        let fl = flat(&s).unwrap();
        assert!(is_simple(&fl.outline) && signed_area(&fl.outline) > 0.0);
        // Base holes keep their coordinates.
        assert!(fl.circles.iter().any(|c| close(c.c[0], 20.0, 1e-12) && close(c.c[1], 20.0, 1e-12)));
        // A flange hole at (u, v) lands at x = start_offset + u and, with the flange folding
        // toward -y, y = -(BA + v - S): the bend region is BA long, and v counts from the
        // virtual sharp, S = R + t before the straight part starts.
        let fc = fl.circles.iter().find(|c| close(c.d, 4.0, 1e-12)).unwrap();
        assert!(close(fc.c[0], 5.0 + 20.0, 1e-9));
        assert!(close(fc.c[1], -(ba + 12.0 - (r + t)), 1e-9), "{:?}", fc.c);
        let sq = fl.holes.iter().find(|h| h.len() == 4).unwrap();
        assert!(sq.iter().any(|p| close(p[0], 10.0, 1e-9) && close(p[1], -(ba + 6.0), 1e-9)));
        // Folded, the round hole's axis passes through z = v = 12 on the outer face.
        let f = fold(&s).unwrap();
        assert_eq!(f.cuts.len(), 4);
        let round: Vec<&Solid> = f
            .cuts
            .iter()
            .filter(|c| matches!(c, Solid::Revolve { angle, .. } if *angle == 360.0))
            .collect();
        assert_eq!(round.len(), 2);
        assert!(round.iter().any(|c| matches!(c, Solid::Revolve { origin, axis, .. }
            if close(origin[0], 25.0, 1e-9) && close(origin[1], -2.0, 1e-9)
                && close(origin[2], 12.0, 1e-9) && close(axis[1].abs(), 1.0, 1e-12))));
        // Cutters pass 0.01 beyond both faces.
        let Solid::Revolve { outline, .. } = round.iter().find(|c| matches!(c, Solid::Revolve { origin, .. } if origin[2] == 0.0)).unwrap() else { panic!() };
        let (z0, z1) = range(outline, 2);
        assert!(close(z0, -0.01, 1e-12) && close(z1, 1.01, 1e-12));
        assert_no_overlaps(&f.solids);
        assert_attached(&f);

        // Bend line: across the flange's width, inside the blank, BA/2 from the edge.
        let bl = &fl.bend_lines[0];
        assert!(close(dist(bl.a, bl.b), 35.0, 1e-9));
        assert!(close(bl.a[1], -ba / 2.0, 1e-9) && close(bl.a[0], 5.0, 1e-9));
        assert!(close(boundary_dist(bl.a, &fl.outline), 0.0, 1e-9));
        assert!(close(boundary_dist(bl.b, &fl.outline), 0.0, 1e-9));
        assert!(point_in_poly(&fl.outline, mul(add(bl.a, bl.b), 0.5)));
        assert!(bl.up && bl.angle == 90.0 && bl.radius == 1.0);
        // The start relief is notched into the blank: t wide, R + t deep from the edge.
        assert!(!point_in_poly(&fl.outline, [4.5, 1.5]));
        assert!(point_in_poly(&fl.outline, [3.5, 1.5]));
        assert!(point_in_poly(&fl.outline, [4.5, 2.5]));

        let d = dxf(&fl);
        let pairs = parse_dxf(&d);
        let count = |v: &str| pairs.iter().filter(|p| p.0 == 0 && p.1 == v).count();
        assert_eq!(count("SECTION"), count("ENDSEC"));
        assert_eq!(count("SECTION"), 3);
        assert_eq!(count("TABLE"), count("ENDTAB"));
        assert_eq!(pairs.last().unwrap().1, "EOF");
        let cut_lines = fl.outline.len() + fl.holes.iter().map(Vec::len).sum::<usize>();
        // Entities with their layer.
        let mut ents = Vec::new();
        let mut in_ents = false;
        for (i, p) in pairs.iter().enumerate() {
            if p.0 == 2 && p.1 == "ENTITIES" {
                in_ents = true;
            }
            if in_ents && p.0 == 0 && ["LINE", "CIRCLE", "TEXT"].contains(&p.1.as_str()) {
                let layer = pairs[i + 1..].iter().find(|q| q.0 == 8).unwrap().1.clone();
                ents.push((p.1.clone(), layer));
            }
        }
        let n = |k: &str, l: &str| ents.iter().filter(|e| e.0 == k && e.1 == l).count();
        assert_eq!(n("LINE", "CUT"), cut_lines);
        assert_eq!(n("CIRCLE", "CUT"), 2);
        assert_eq!(n("LINE", "BEND"), 1);
        assert_eq!(n("TEXT", "BEND"), 1);
        assert_eq!(ents.len(), cut_lines + 4);
        assert!(d.contains("UP 90%%d R1"));
        assert!(pairs.iter().any(|p| p.0 == 2 && p.1 == "CUT"));
        assert!(pairs.iter().any(|p| p.0 == 2 && p.1 == "BEND"));
        assert!(pairs.iter().any(|p| p.0 == 1 && p.1 == "AC1009"));
    }

    // ---- 7 ----
    #[test]
    fn validation() {
        let ok = spec(rect(40.0, 30.0), vec![Flange::new(0, 20.0)]);
        assert_eq!(validate(&ok), Ok(vec![]));
        let err = |s: SheetSpec| validate(&s).unwrap_err();

        let mut cw = ok.clone();
        cw.outline.reverse();
        assert!(err(cw).contains("clockwise"));
        let bow = spec(vec![[0.0, 0.0], [10.0, 10.0], [10.0, 0.0], [0.0, 10.0]], vec![]);
        assert!(err(bow).contains("crosses"));
        assert!(err(spec(rect(40.0, 30.0), vec![Flange::new(4, 10.0)])).contains("does not exist"));
        let short = Flange { start_offset: 25.0, end_offset: 15.0, ..Flange::new(0, 10.0) };
        assert!(err(spec(rect(40.0, 30.0), vec![short])).contains("leave nothing"));
        assert!(err(spec(rect(40.0, 30.0), vec![Flange::new(0, -5.0)])).contains("length"));
        assert!(err(spec(rect(40.0, 30.0), vec![Flange::new(0, 1.5)])).contains("shorter than its bend"));
        let neg = Flange { start_offset: -1.0, ..Flange::new(0, 10.0) };
        assert!(err(spec(rect(40.0, 30.0), vec![neg])).contains("offset"));
        assert!(err(spec(rect(40.0, 30.0), vec![Flange { angle: 200.0, ..Flange::new(0, 10.0) }])).contains("angle"));
        let mut k = ok.clone();
        k.k_factor = 0.6;
        assert!(err(k).contains("k_factor"));
        let mut th = ok.clone();
        th.thickness = 0.0;
        assert!(err(th).contains("thickness"));
        let mut rr = ok.clone();
        rr.bend_radius = Some(-1.0);
        assert!(err(rr).contains("bend_radius"));
        let side = Flange { flanges: vec![Flange::new(1, 5.0)], ..Flange::new(0, 10.0) };
        assert!(err(spec(rect(40.0, 30.0), vec![side])).contains("far edge"));
        let both = vec![Flange { end_offset: 10.0, ..Flange::new(0, 10.0) }, Flange { start_offset: 20.0, ..Flange::new(0, 10.0) }];
        assert!(err(spec(rect(40.0, 30.0), both)).contains("overlap"));
        // Leaning flanges on opposite edges of a narrow plate cross each other.
        let lean = |e| Flange { angle: 135.0, ..Flange::new(e, 30.0) };
        assert!(err(spec(rect(40.0, 10.0), vec![lean(0), lean(2)])).contains("run into each other"));
        // A flange folded back down through the base.
        let back = Flange { flanges: vec![Flange { angle: 90.0, ..Flange::new(0, 15.0) }], angle: 135.0, ..Flange::new(0, 10.0) };
        assert!(err(spec(rect(40.0, 30.0), vec![Flange { flanges: vec![back], ..Flange::new(0, 10.0) }])).contains("runs into"));
        // Adjacent flanges at a reflex (inside) corner of an L-shaped plate overlap in the flat.
        let l_plate = vec![[0.0, 0.0], [40.0, 0.0], [40.0, 10.0], [10.0, 10.0], [10.0, 40.0], [0.0, 40.0]];
        let reflex = spec(l_plate, vec![Flange::new(2, 30.0), Flange::new(3, 30.0)]);
        assert!(validate(&reflex).is_err() || validate(&reflex).unwrap().iter().any(|w| w.contains("shortened")));

        // Warnings.
        let mut tight = ok.clone();
        tight.bend_radius = Some(0.5);
        let w = validate(&tight).unwrap();
        assert!(w.iter().any(|w| w.contains("crack")), "{w:?}");
        let mut near = ok.clone();
        near.holes = vec![Hole::Circle { c: [20.0, 3.0], d: 2.0 }];
        let w = validate(&near).unwrap();
        assert!(w.iter().any(|w| w.contains("hole 0 in the base") && w.contains("pulled out of shape")), "{w:?}");
        let mut far = ok.clone();
        far.holes = vec![Hole::Circle { c: [20.0, 10.0], d: 2.0 }];
        assert_eq!(validate(&far), Ok(vec![]));
        let w = validate(&spec(rect(40.0, 30.0), vec![Flange::new(0, 3.0)])).unwrap();
        assert!(w.iter().any(|w| w.contains("press brake")), "{w:?}");
        let mut outside = ok.clone();
        outside.holes = vec![Hole::Circle { c: [39.0, 15.0], d: 4.0 }];
        assert!(validate(&outside).unwrap().iter().any(|w| w.contains("not wholly inside")));
        let corner = spec(rect(40.0, 30.0), vec![Flange::new(0, 10.0), Flange::new(1, 10.0)]);
        assert!(validate(&corner).unwrap().iter().any(|w| w.contains("shortened")));
    }

    #[test]
    fn assorted_corners() {
        // Print-free sweep over shapes the named tests do not cover; each must fold without
        // overlaps, with every bend attached, and lay flat as one simple blank.
        let hexagon: Vec<[f64; 2]> = (0..6)
            .map(|i| {
                let a = (i as f64 * 60.0).to_radians();
                [40.0 * a.cos(), 40.0 * a.sin()]
            })
            .collect();
        let trapezoid = vec![[0.0, 0.0], [60.0, 0.0], [50.0, 30.0], [10.0, 30.0]];
        let cases: Vec<SheetSpec> = vec![
            spec(hexagon.clone(), (0..6).map(|e| Flange::new(e, 12.0)).collect()),
            spec(hexagon, (0..6).map(|e| Flange { up: e % 2 == 0, ..Flange::new(e, 12.0) }).collect()),
            spec(trapezoid.clone(), (0..4).map(|e| Flange::new(e, 10.0)).collect()),
            spec(trapezoid, (0..4).map(|e| Flange { angle: 120.0, ..Flange::new(e, 6.0) }).collect()),
            spec(rect(80.0, 50.0), (0..4).map(|e| Flange { angle: 45.0, ..Flange::new(e, 15.0) }).collect()),
            spec(rect(80.0, 50.0), (0..4).map(|e| Flange { up: e != 1, ..Flange::new(e, 15.0) }).collect()),
            spec(
                rect(80.0, 50.0),
                (0..4)
                    .map(|e| Flange { position: FlangePosition::MaterialOutside, flanges: vec![Flange::new(0, 6.0)], ..Flange::new(e, 15.0) })
                    .collect(),
            ),
            spec(
                rect(80.0, 50.0),
                vec![
                    Flange { start_offset: 10.0, end_offset: 40.0, ..Flange::new(0, 10.0) },
                    Flange { start_offset: 50.0, ..Flange { up: false, ..Flange::new(0, 10.0) } },
                    Flange { angle: 180.0, ..Flange::new(2, 8.0) },
                ],
            ),
        ];
        for (i, s) in cases.iter().enumerate() {
            let f = fold(s).unwrap_or_else(|e| panic!("case {i}: {e}"));
            assert_no_overlaps(&f.solids);
            assert_attached(&f);
            let fl = flat(s).unwrap();
            assert!(is_simple(&fl.outline) && signed_area(&fl.outline) > 0.0, "case {i}");
            for bl in &fl.bend_lines {
                assert!(point_in_poly(&fl.outline, mul(add(bl.a, bl.b), 0.5)), "case {i}");
            }
            let d = dxf(&fl);
            assert_eq!(d.matches("\nSECTION\n").count(), d.matches("\nENDSEC\n").count());
        }
    }

    #[test]
    fn region_boolean() {
        // A square with two notches meeting at a corner (union removed), and one touching
        // the edge from outside (collinear sides).
        let sq = rect(10.0, 10.0);
        let a = vec![[8.0, -1.0], [11.0, -1.0], [11.0, 2.0], [8.0, 2.0]];
        let b = vec![[9.0, 0.0], [10.0, 0.0], [10.0, 4.0], [9.0, 4.0]];
        let loops = region_loops(&[Group { pos: vec![sq.clone()], neg: vec![a, b] }]);
        assert_eq!(loops.len(), 1);
        let area = signed_area(&loops[0]);
        assert!(close(area, 100.0 - 2.0 * 2.0 - 1.0 * 2.0, 1e-9), "{area}");
        // Union of two squares sharing an edge part.
        let c = vec![[10.0, 2.0], [15.0, 2.0], [15.0, 6.0], [10.0, 6.0]];
        let loops = region_loops(&[Group { pos: vec![sq], neg: vec![] }, Group { pos: vec![c], neg: vec![] }]);
        assert_eq!(loops.len(), 1);
        assert!(close(signed_area(&loops[0]), 120.0, 1e-9));
        assert_eq!(loops[0].len(), 8);
    }

    #[test]
    fn json_defaults() {
        let s: SheetSpec = serde_json::from_str(
            r#"{"thickness": 1.5, "outline": [[0,0],[50,0],[50,40],[0,40]],
                "holes": [{"kind": "circle", "c": [25, 20], "d": 5}],
                "flanges": [{"edge": 0, "length": 15, "position": "material_inside",
                             "holes": [{"kind": "polygon", "points": [[10,8],[14,8],[14,11]]}]}],
                "relief": {"kind": "rectangular", "width": 2, "depth": 3}}"#,
        )
        .unwrap();
        assert_eq!(s.inside_radius(), 1.5);
        assert_eq!(s.k_factor, 0.44);
        assert_eq!(s.flanges[0].angle, 90.0);
        assert!(s.flanges[0].up);
        let back: SheetSpec = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        let f = fold(&s).unwrap();
        let j = serde_json::to_value(&f.solids[1]).unwrap();
        assert_eq!(j["kind"], "revolve");
        assert!(validate(&s).is_ok());
    }
}
