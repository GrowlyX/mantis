//! The geometric constraint solver behind sketches.
//!
//! A sketch is a set of points, curves drawn on those points (lines, circles and arcs) and
//! constraints between them, in the style of SolidWorks, Onshape, Fusion 360 or FreeCAD.
//! [`solve`] moves the geometry as little as possible so that every constraint holds, then
//! says how many degrees of freedom are left, which points can still move, and which
//! constraints repeat or contradict each other. [`solve_dragging`] does the same while
//! pulling one point towards the mouse. Lengths are millimetres and angles degrees.
//!
//! How it works, after SolveSpace and FreeCAD's PlaneGCS:
//!
//! - The unknowns are the coordinates of every point that is not fixed and the radius of
//!   every circle. An arc's radius is the distance from its centre to its start, and the
//!   solver keeps its end at the same distance.
//! - Each constraint becomes one or two equations whose value is zero when it holds. They
//!   are written to be well scaled: distances in millimetres, directions as unit vectors,
//!   angles through `atan2` of a cross and a dot product. Their derivatives are exact,
//!   carried along with each value (forward-mode automatic differentiation).
//! - Levenberg–Marquardt drives the sum of squares of the equations to zero. Every step is
//!   the smallest move that fixes the equations to first order, so a sketch that is not
//!   fully constrained keeps its unconstrained freedoms exactly where they were drawn
//!   instead of jumping.
//! - At the answer, the rows of the Jacobian are taken one at a time in constraint order
//!   and orthogonalised. A row that adds nothing new belongs to a redundant constraint, and
//!   it is written as a combination of the earlier rows, which names the constraints it
//!   repeats. The rank gives the degrees of freedom; the orthogonal complement of the rows
//!   tells which points can still move. When the equations cannot all be met, the solver
//!   stops at the least-squares compromise, and the dependent rows that are not met name the
//!   constraints in conflict.
//!
//! Choices that depend on the drawing (which side of a line a dimensioned point sits on,
//! whether two circles touch inside or outside) are read from the geometry as drawn and kept
//! for the solve, so the sketch never flips to a mirror image to satisfy a dimension.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

// ---------------------------------------------------------------------------------------
// The sketch
// ---------------------------------------------------------------------------------------

/// Points, the curves drawn on them and the constraints between them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sketch {
    #[serde(default)]
    pub points: Vec<Point>,
    #[serde(default)]
    pub curves: Vec<Curve>,
    #[serde(default)]
    pub constraints: Vec<Constraint>,
}

/// A point of the sketch, in millimetres. A fixed point never moves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub id: String,
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub fixed: bool,
}

/// A curve drawn on points of the sketch, which it names by id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Curve {
    /// A straight line from point `a` to point `b`.
    Line { id: String, a: String, b: String },
    /// A circle about centre point `c`. Its radius `r` is the starting guess; the solver
    /// may change it.
    Circle { id: String, c: String, r: f64 },
    /// An arc about centre point `c`, running counter-clockwise from point `a` to point
    /// `b`. Both ends stay at the same distance from the centre.
    Arc { id: String, c: String, a: String, b: String },
}

impl Curve {
    /// The curve's id.
    pub fn id(&self) -> &str {
        match self {
            Curve::Line { id, .. } | Curve::Circle { id, .. } | Curve::Arc { id, .. } => id,
        }
    }

    /// "line", "circle" or "arc".
    pub fn kind(&self) -> &'static str {
        match self {
            Curve::Line { .. } => "line",
            Curve::Circle { .. } => "circle",
            Curve::Arc { .. } => "arc",
        }
    }
}

/// A rule the geometry must keep. Every constraint may carry an `id`, used to name it in
/// messages; without one it is named by its position in the list, counting from 1.
///
/// Where a constraint takes `a` and `b`, they are ids of points or curves as its
/// description says. Lines in `parallel`, `perpendicular`, `collinear` and `angle` are
/// treated as infinite; `angle` measures counter-clockwise from line `a` to line `b`, each
/// pointing from its first point to its second.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Constraint {
    /// Two points at the same place.
    Coincident {
        a: String,
        b: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// A line that runs along the x axis.
    Horizontal {
        line: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// A line that runs along the y axis.
    Vertical {
        line: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Two points at the same height.
    HorizontalPoints {
        a: String,
        b: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Two points one above the other.
    VerticalPoints {
        a: String,
        b: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Two lines in the same (or opposite) direction.
    Parallel {
        a: String,
        b: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Two lines at right angles.
    Perpendicular {
        a: String,
        b: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Two lines on one infinite line.
    Collinear {
        a: String,
        b: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Two lines of the same length, or two circles or arcs of the same radius.
    Equal {
        a: String,
        b: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// A line touching a circle or arc, or two circles or arcs touching. Whether two
    /// circles touch outside or inside is read from the drawing. A line and an arc that
    /// share an end (the same point, or points made coincident) meet smoothly there.
    Tangent {
        a: String,
        b: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Two circles or arcs about the same centre; either may also be a point.
    Concentric {
        a: String,
        b: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// A point on a curve: on a line extended without end, on a circle, or on the circle an
    /// arc is part of.
    PointOnCurve {
        point: String,
        curve: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// A point halfway along a line.
    Midpoint {
        point: String,
        line: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Two points mirror images of each other across a line.
    Symmetric {
        a: String,
        b: String,
        about: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// A point held in place. A coordinate left out is held where it is now.
    Fix {
        point: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// A distance in millimetres, never negative: between two points; from a point to a
    /// line (square to it); between two lines (from the middle of `b` square to `a`, the
    /// gap when they are parallel); from a point, a line or a circle to the edge of a
    /// circle or arc. Which side things are on is kept as drawn.
    Distance {
        a: String,
        b: String,
        value: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// How far point `b` is to the right of point `a` (negative when it is to the left).
    HorizontalDistance {
        a: String,
        b: String,
        value: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// How far point `b` is above point `a` (negative when it is below).
    VerticalDistance {
        a: String,
        b: String,
        value: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// A line's length.
    Length {
        line: String,
        value: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// A circle's or arc's radius.
    Radius {
        curve: String,
        value: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// A circle's or arc's diameter.
    Diameter {
        curve: String,
        value: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// The angle in degrees from line `a` to line `b`, counter-clockwise.
    Angle {
        a: String,
        b: String,
        value: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// The length of an arc, measured along it.
    ArcLength {
        arc: String,
        value: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
}

impl Constraint {
    /// The constraint's own id, when it has one.
    pub fn id(&self) -> Option<&str> {
        let id = match self {
            Constraint::Coincident { id, .. }
            | Constraint::Horizontal { id, .. }
            | Constraint::Vertical { id, .. }
            | Constraint::HorizontalPoints { id, .. }
            | Constraint::VerticalPoints { id, .. }
            | Constraint::Parallel { id, .. }
            | Constraint::Perpendicular { id, .. }
            | Constraint::Collinear { id, .. }
            | Constraint::Equal { id, .. }
            | Constraint::Tangent { id, .. }
            | Constraint::Concentric { id, .. }
            | Constraint::PointOnCurve { id, .. }
            | Constraint::Midpoint { id, .. }
            | Constraint::Symmetric { id, .. }
            | Constraint::Fix { id, .. }
            | Constraint::Distance { id, .. }
            | Constraint::HorizontalDistance { id, .. }
            | Constraint::VerticalDistance { id, .. }
            | Constraint::Length { id, .. }
            | Constraint::Radius { id, .. }
            | Constraint::Diameter { id, .. }
            | Constraint::Angle { id, .. }
            | Constraint::ArcLength { id, .. } => id,
        };
        id.as_deref().filter(|s| !s.is_empty())
    }

    /// The constraint's type as written in JSON, such as "distance" or "point_on_curve".
    pub fn kind(&self) -> &'static str {
        match self {
            Constraint::Coincident { .. } => "coincident",
            Constraint::Horizontal { .. } => "horizontal",
            Constraint::Vertical { .. } => "vertical",
            Constraint::HorizontalPoints { .. } => "horizontal_points",
            Constraint::VerticalPoints { .. } => "vertical_points",
            Constraint::Parallel { .. } => "parallel",
            Constraint::Perpendicular { .. } => "perpendicular",
            Constraint::Collinear { .. } => "collinear",
            Constraint::Equal { .. } => "equal",
            Constraint::Tangent { .. } => "tangent",
            Constraint::Concentric { .. } => "concentric",
            Constraint::PointOnCurve { .. } => "point_on_curve",
            Constraint::Midpoint { .. } => "midpoint",
            Constraint::Symmetric { .. } => "symmetric",
            Constraint::Fix { .. } => "fix",
            Constraint::Distance { .. } => "distance",
            Constraint::HorizontalDistance { .. } => "horizontal_distance",
            Constraint::VerticalDistance { .. } => "vertical_distance",
            Constraint::Length { .. } => "length",
            Constraint::Radius { .. } => "radius",
            Constraint::Diameter { .. } => "diameter",
            Constraint::Angle { .. } => "angle",
            Constraint::ArcLength { .. } => "arc_length",
        }
    }

    /// The dimension's value (millimetres, or degrees for an angle), for constraints that
    /// are dimensions.
    pub fn value(&self) -> Option<f64> {
        match self {
            Constraint::Distance { value, .. }
            | Constraint::HorizontalDistance { value, .. }
            | Constraint::VerticalDistance { value, .. }
            | Constraint::Length { value, .. }
            | Constraint::Radius { value, .. }
            | Constraint::Diameter { value, .. }
            | Constraint::Angle { value, .. }
            | Constraint::ArcLength { value, .. } => Some(*value),
            _ => None,
        }
    }

    /// How the constraint at `index` (counting from 0) in a sketch's list is named in
    /// results: its id, or "constraint 3 (distance)" with its position counted from 1.
    pub fn name(&self, index: usize) -> String {
        match self.id() {
            Some(id) => id.to_string(),
            None => format!("constraint {} ({})", index + 1, self.kind()),
        }
    }

    /// The constraint with what it says, for messages: "`d3` (distance 20)", or
    /// "constraint 3 (horizontal)" when it has no id.
    pub fn label(&self, index: usize) -> String {
        let words = self.kind().replace('_', " ");
        let what = match self.value() {
            Some(v) if matches!(self, Constraint::Angle { .. }) => format!("{words} {}°", number(v)),
            Some(v) => format!("{words} {}", number(v)),
            None => words,
        };
        match self.id() {
            Some(id) => format!("`{id}` ({what})"),
            None => format!("constraint {} ({what})", index + 1),
        }
    }
}

/// A number written briefly: whole numbers without decimals, others to four places.
fn number(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 && v.abs() < 1e15 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

// ---------------------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------------------

/// How a solve came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Every constraint holds and nothing can move.
    FullyConstrained,
    /// Every constraint holds and some geometry can still move.
    UnderConstrained,
    /// The constraints contradict each other; the geometry is the closest compromise.
    Conflicting,
    /// The solver could not settle (the geometry is degenerate or the solve diverged).
    Failed,
}

/// The solved sketch and what is known about it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Solution {
    /// Every point's position, fixed points included, in millimetres.
    pub points: BTreeMap<String, [f64; 2]>,
    /// The radius of every circle and arc.
    pub radii: BTreeMap<String, f64>,
    pub status: Status,
    /// Degrees of freedom left: how many independent ways the geometry can still move.
    pub dof: usize,
    /// Points that can still move.
    pub free_points: Vec<String>,
    /// The size of what is left of the equations (root of the sum of squares; millimetres
    /// and radians).
    pub residual: f64,
    /// Solver iterations used.
    pub iterations: usize,
    /// Constraints that contradict each other, when the status is `Conflicting`.
    pub conflicts: Vec<String>,
    /// Constraints that hold but only repeat what others already say.
    pub redundant: Vec<String>,
    /// What happened, in sentences for the user.
    pub messages: Vec<String>,
}

/// Solves a sketch, moving its geometry as little as possible so that every constraint
/// holds. Fails only when the sketch itself is malformed: an id used twice, an id that
/// names nothing, or a constraint given the wrong kind of geometry.
pub fn solve(s: &Sketch) -> Result<Solution, String> {
    let sys = System::build(s)?;
    let mut x = sys.x0.clone();
    let outcome = sys.minimise(&sys.eqs, &mut x, MAX_ITERATIONS);
    Ok(sys.report(s, &x, &outcome, Vec::new()))
}

/// Solves a sketch while pulling one point towards `to`, as when the user drags it. The
/// constraints all still hold; the point gets as close to `to` as they allow, and the rest
/// of the geometry moves as little as it can.
pub fn solve_dragging(s: &Sketch, point: &str, to: [f64; 2]) -> Result<Solution, String> {
    let sys = System::build(s)?;
    let p = match sys.lookup.get(point) {
        Some(Ent::Point(p)) => *p,
        Some(Ent::Curve(k)) => {
            return Err(format!("only points can be dragged, and `{point}` is {}", sys.kind_with_article(*k)));
        }
        None => return Err(format!("there is no point `{point}` to drag")),
    };
    if !to[0].is_finite() || !to[1].is_finite() {
        return Err(format!("the drag target for `{point}` is not a finite position"));
    }
    let mut messages = Vec::new();
    let mut x = sys.x0.clone();
    let mut iterations = 0;
    if sys.var[p][0].is_none() {
        messages.push(format!("Point `{point}` is fixed, so it cannot be dragged."));
    } else {
        // First the soft pull: the constraints together with a lightly weighted wish for the
        // point to sit on the target. Then the constraints alone, from there, which puts back
        // the little the pull bent them.
        let mut eqs = sys.eqs.clone();
        for (axis, &target) in to.iter().enumerate() {
            eqs.push(Eqn { owner: Owner::Goal, kind: Eq::Goal { p, axis, target, weight: DRAG_WEIGHT } });
        }
        let pulled = sys.minimise(&eqs, &mut x, MAX_ITERATIONS / 2);
        iterations += pulled.iterations;
        if !pulled.finite || !x.iter().all(|v| v.is_finite()) {
            x = sys.x0.clone();
        }
    }
    let mut outcome = sys.minimise(&sys.eqs, &mut x, MAX_ITERATIONS);
    outcome.iterations += iterations;
    Ok(sys.report(s, &x, &outcome, messages))
}

/// Iterations allowed in one solve.
const MAX_ITERATIONS: usize = 200;
/// The equations count as solved below this size (millimetres and radians).
const CONVERGED: f64 = 1e-10;
/// Above this size the equations are taken as impossible to meet together.
const CONSISTENT: f64 = 1e-7;
/// One equation counts as unmet above this.
const ROW_MET: f64 = 1e-8;
/// A Jacobian row is dependent on earlier ones when less than this fraction of it is new.
const RANK_TOL: f64 = 1e-9;
/// A point can still move when this much of a unit move of one of its coordinates lies
/// outside everything the constraints control (as a squared length).
const FREE_TOL: f64 = 1e-8;
/// How strongly a dragged point is pulled, relative to the constraints.
const DRAG_WEIGHT: f64 = 0.1;

// ---------------------------------------------------------------------------------------
// Values that carry their derivatives
// ---------------------------------------------------------------------------------------

/// A value with its gradient with respect to the unknowns, kept sparse and sorted by
/// unknown.
#[derive(Clone, Debug)]
struct D {
    v: f64,
    g: Vec<(usize, f64)>,
}

/// `ka * a + kb * b` for two sparse gradients.
fn merge(a: &[(usize, f64)], ka: f64, b: &[(usize, f64)], kb: f64) -> Vec<(usize, f64)> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let (ia, va) = a[i];
        let (ib, vb) = b[j];
        match ia.cmp(&ib) {
            Ordering::Less => {
                out.push((ia, ka * va));
                i += 1;
            }
            Ordering::Greater => {
                out.push((ib, kb * vb));
                j += 1;
            }
            Ordering::Equal => {
                out.push((ia, ka * va + kb * vb));
                i += 1;
                j += 1;
            }
        }
    }
    out.extend(a[i..].iter().map(|&(ix, v)| (ix, ka * v)));
    out.extend(b[j..].iter().map(|&(ix, v)| (ix, kb * v)));
    out
}

impl D {
    fn constant(v: f64) -> D {
        D { v, g: Vec::new() }
    }

    fn unknown(v: f64, i: usize) -> D {
        D { v, g: vec![(i, 1.0)] }
    }

    /// `ka * self + kb * o`.
    fn lin(&self, ka: f64, o: &D, kb: f64) -> D {
        D { v: ka * self.v + kb * o.v, g: merge(&self.g, ka, &o.g, kb) }
    }

    fn plus(&self, o: &D) -> D {
        self.lin(1.0, o, 1.0)
    }

    fn minus(&self, o: &D) -> D {
        self.lin(1.0, o, -1.0)
    }

    fn times(&self, o: &D) -> D {
        D { v: self.v * o.v, g: merge(&self.g, o.v, &o.g, self.v) }
    }

    /// `self / o`, with a vanishing divisor held away from zero so nothing becomes infinite.
    fn over(&self, o: &D) -> D {
        let den = if o.v.abs() < 1e-12 { if o.v < 0.0 { -1e-12 } else { 1e-12 } } else { o.v };
        let inv = 1.0 / den;
        D { v: self.v * inv, g: merge(&self.g, inv, &o.g, -self.v * inv * inv) }
    }

    fn scale(&self, k: f64) -> D {
        D { v: self.v * k, g: self.g.iter().map(|&(i, g)| (i, g * k)).collect() }
    }

    fn shift(mut self, k: f64) -> D {
        self.v += k;
        self
    }

    fn sqrt(&self) -> D {
        let s = self.v.max(0.0).sqrt();
        let k = if s > 1e-150 { 0.5 / s } else { 0.0 };
        D { v: s, g: self.g.iter().map(|&(i, g)| (i, g * k)).collect() }
    }

    fn atan2(y: &D, x: &D) -> D {
        let v = y.v.atan2(x.v);
        let r2 = x.v * x.v + y.v * y.v;
        if r2 < 1e-300 {
            return D::constant(v);
        }
        D { v, g: merge(&y.g, x.v / r2, &x.g, -y.v / r2) }
    }
}

/// A 2D vector of values with derivatives.
#[derive(Clone, Debug)]
struct V {
    x: D,
    y: D,
}

impl V {
    fn minus(&self, o: &V) -> V {
        V { x: self.x.minus(&o.x), y: self.y.minus(&o.y) }
    }

    fn mid(&self, o: &V) -> V {
        V { x: self.x.lin(0.5, &o.x, 0.5), y: self.y.lin(0.5, &o.y, 0.5) }
    }

    fn cross(&self, o: &V) -> D {
        self.x.times(&o.y).minus(&self.y.times(&o.x))
    }

    fn dot(&self, o: &V) -> D {
        self.x.times(&o.x).plus(&self.y.times(&o.y))
    }

    fn norm(&self) -> D {
        self.dot(self).sqrt()
    }

    fn unit(&self) -> V {
        let n = self.norm();
        V { x: self.x.over(&n), y: self.y.over(&n) }
    }
}

// ---------------------------------------------------------------------------------------
// The system of equations
// ---------------------------------------------------------------------------------------

/// What an id names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ent {
    Point(usize),
    Curve(usize),
}

/// A curve with its points resolved to indices.
#[derive(Clone, Copy, Debug)]
enum Shape {
    Line { a: usize, b: usize },
    /// `r` is the index of the radius among the unknowns.
    Circle { c: usize, r: usize },
    Arc { c: usize, a: usize, b: usize },
}

/// Where an equation came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    Constraint(usize),
    /// An arc keeping its end on its circle.
    Arc(usize),
    /// The pull on a dragged point.
    Goal,
}

/// One equation, zero when satisfied. Points and curves are indices; `axis` is 0 for x
/// and 1 for y; `sign` keeps a side of the drawing.
#[derive(Clone, Debug)]
enum Eq {
    /// `q.axis - p.axis - value`
    AxisDiff { p: usize, q: usize, axis: usize, value: f64 },
    /// `p.axis - value`
    AxisFix { p: usize, axis: usize, value: f64 },
    /// `p.axis - (a.axis + b.axis) / 2`
    AxisMid { p: usize, a: usize, b: usize, axis: usize },
    /// `|q - p| - value`
    PointDist { p: usize, q: usize, value: f64 },
    /// `sign * cross(unit(b - a), p - a) - value`: how far `p` is off line `ab`.
    LineOffset { a: usize, b: usize, p: usize, sign: f64, value: f64 },
    /// As `LineOffset`, for the middle of `p` and `q`.
    LineOffsetMid { a: usize, b: usize, p: usize, q: usize, sign: f64, value: f64 },
    /// `cross(unit(b - a), unit(d - c))`
    Parallel { a: usize, b: usize, c: usize, d: usize },
    /// `dot(unit(b - a), unit(d - c))`
    Perpendicular { a: usize, b: usize, c: usize, d: usize },
    /// `dot(unit(b - a), q - p)`: how far `pq` runs along line `ab`.
    AlongLine { a: usize, b: usize, p: usize, q: usize },
    /// `|b - a| - |d - c|`
    LengthDiff { a: usize, b: usize, c: usize, d: usize },
    /// `r(k) - r(l)`
    RadiusDiff { k: usize, l: usize },
    /// `r(k) - value`
    RadiusValue { k: usize, value: f64 },
    /// `sign * cross(unit(b - a), centre(k) - a) - r(k) - value`: gap from a line to a
    /// circle's edge.
    LineCircle { a: usize, b: usize, k: usize, sign: f64, value: f64 },
    /// `dot(unit(b - a), unit(p - centre(k)))`: line `ab` square to the radius at `p`.
    EndTangent { a: usize, b: usize, k: usize, p: usize },
    /// `cross(unit(p - centre(k)), unit(p - centre(l)))`: both centres in line with `p`.
    EndTangentArcs { k: usize, l: usize, p: usize },
    /// `sd * |centre(k) - centre(l)| + sk * r(k) + sl * r(l) - value`
    CircleCircle { k: usize, l: usize, sd: f64, sk: f64, sl: f64, value: f64 },
    /// `sign * (|p - centre(k)| - r(k)) - value`
    PointCircle { p: usize, k: usize, sign: f64, value: f64 },
    /// The angle from `ab` to `cd`, less `value` radians, wrapped to a half turn.
    Angle { a: usize, b: usize, c: usize, d: usize, value: f64 },
    /// `r * sweep - value` for arc `k`.
    ArcLength { k: usize, value: f64 },
    /// `|b - c| - |a - c|` for arc `k`.
    ArcRadius { k: usize },
    /// `weight * (p.axis - target)`
    Goal { p: usize, axis: usize, target: f64, weight: f64 },
}

#[derive(Clone, Debug)]
struct Eqn {
    owner: Owner,
    kind: Eq,
}

/// Points made coincident by constraints, grouped, to recognise curves that share an end.
struct Groups {
    parent: Vec<usize>,
}

impl Groups {
    fn new(n: usize) -> Groups {
        Groups { parent: (0..n).collect() }
    }

    fn root(&self, mut i: usize) -> usize {
        while self.parent[i] != i {
            i = self.parent[i];
        }
        i
    }

    fn join(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.root(a), self.root(b));
        if ra != rb {
            self.parent[ra] = rb;
        }
    }

    fn same(&self, a: usize, b: usize) -> bool {
        self.root(a) == self.root(b)
    }

    /// The first of `xs` that shares a place with one of `ys`.
    fn shared(&self, xs: [usize; 2], ys: [usize; 2]) -> Option<usize> {
        xs.into_iter().find(|&x| ys.iter().any(|&y| self.same(x, y)))
    }
}

struct System {
    point_ids: Vec<String>,
    /// Each point's coordinates as drawn.
    base: Vec<[f64; 2]>,
    /// Each coordinate's index among the unknowns; `None` for a fixed point.
    var: Vec<[Option<usize>; 2]>,
    curve_ids: Vec<String>,
    shapes: Vec<Shape>,
    lookup: HashMap<String, Ent>,
    /// The unknowns as drawn.
    x0: Vec<f64>,
    eqs: Vec<Eqn>,
}

/// How a solve ended.
#[derive(Clone, Debug)]
struct Outcome {
    iterations: usize,
    /// The search stopped because nothing could reduce the equations further.
    stationary: bool,
    /// Every value stayed a finite number.
    finite: bool,
}

impl System {
    fn build(s: &Sketch) -> Result<System, String> {
        let mut lookup: HashMap<String, Ent> = HashMap::new();
        let mut base = Vec::new();
        let mut var = Vec::new();
        let mut x0 = Vec::new();
        for (i, p) in s.points.iter().enumerate() {
            if !p.x.is_finite() || !p.y.is_finite() {
                return Err(format!("point `{}` has a coordinate that is not a finite number", p.id));
            }
            if lookup.insert(p.id.clone(), Ent::Point(i)).is_some() {
                return Err(format!("the id `{}` is used by more than one point", p.id));
            }
            base.push([p.x, p.y]);
            if p.fixed {
                var.push([None, None]);
            } else {
                var.push([Some(x0.len()), Some(x0.len() + 1)]);
                x0.push(p.x);
                x0.push(p.y);
            }
        }
        let point_of = |lookup: &HashMap<String, Ent>, curve: &str, id: &str| match lookup.get(id) {
            Some(Ent::Point(i)) => Ok(*i),
            _ => Err(format!("curve `{curve}` uses `{id}`, but there is no point with that id")),
        };
        let mut shapes = Vec::new();
        let mut curve_ids = Vec::new();
        for c in &s.curves {
            let shape = match c {
                Curve::Line { id, a, b } => {
                    let (pa, pb) = (point_of(&lookup, id, a)?, point_of(&lookup, id, b)?);
                    if pa == pb {
                        return Err(format!("line `{id}` starts and ends at the same point `{a}`"));
                    }
                    Shape::Line { a: pa, b: pb }
                }
                Curve::Circle { id, c, r } => {
                    let pc = point_of(&lookup, id, c)?;
                    if !r.is_finite() || *r <= 0.0 {
                        return Err(format!("circle `{id}` needs a radius greater than zero, not {r}"));
                    }
                    x0.push(*r);
                    Shape::Circle { c: pc, r: x0.len() - 1 }
                }
                Curve::Arc { id, c, a, b } => {
                    let (pc, pa, pb) = (point_of(&lookup, id, c)?, point_of(&lookup, id, a)?, point_of(&lookup, id, b)?);
                    if pa == pb || pc == pa || pc == pb {
                        return Err(format!("arc `{id}` needs three different points for its centre, start and end"));
                    }
                    Shape::Arc { c: pc, a: pa, b: pb }
                }
            };
            let k = shapes.len();
            match lookup.insert(c.id().to_string(), Ent::Curve(k)) {
                Some(Ent::Point(_)) => return Err(format!("the id `{}` names both a point and a curve", c.id())),
                Some(Ent::Curve(_)) => return Err(format!("the id `{}` is used by more than one curve", c.id())),
                None => {}
            }
            shapes.push(shape);
            curve_ids.push(c.id().to_string());
        }
        let mut seen = HashSet::new();
        for c in &s.constraints {
            if let Some(id) = c.id()
                && !seen.insert(id)
            {
                return Err(format!("the id `{id}` is used by more than one constraint"));
            }
        }

        let mut sys = System {
            point_ids: s.points.iter().map(|p| p.id.clone()).collect(),
            base,
            var,
            curve_ids,
            shapes,
            lookup,
            x0,
            eqs: Vec::new(),
        };

        let mut groups = Groups::new(s.points.len());
        for c in &s.constraints {
            if let Constraint::Coincident { a, b, .. } = c
                && let (Some(Ent::Point(i)), Some(Ent::Point(j))) = (sys.lookup.get(a), sys.lookup.get(b))
            {
                groups.join(*i, *j);
            }
        }

        let mut eqs = Vec::new();
        for (k, shape) in sys.shapes.iter().enumerate() {
            if let Shape::Arc { .. } = shape {
                eqs.push(Eqn { owner: Owner::Arc(k), kind: Eq::ArcRadius { k } });
            }
        }
        for (ci, c) in s.constraints.iter().enumerate() {
            let before = eqs.len();
            sys.equations_for(&groups, ci, c, &mut eqs)?;
            for e in &mut eqs[before..] {
                e.owner = Owner::Constraint(ci);
            }
        }
        sys.eqs = eqs;
        Ok(sys)
    }

    // ----- Reading the sketch -----

    fn kind_with_article(&self, k: usize) -> &'static str {
        match self.shapes[k] {
            Shape::Line { .. } => "a line",
            Shape::Circle { .. } => "a circle",
            Shape::Arc { .. } => "an arc",
        }
    }

    fn entity(&self, ctx: &str, id: &str) -> Result<Ent, String> {
        self.lookup
            .get(id)
            .copied()
            .ok_or_else(|| format!("{ctx} refers to `{id}`, but the sketch has no point or curve with that id"))
    }

    fn describe(&self, e: Ent) -> String {
        match e {
            Ent::Point(i) => format!("`{}` is a point", self.point_ids[i]),
            Ent::Curve(k) => format!("`{}` is {}", self.curve_ids[k], self.kind_with_article(k)),
        }
    }

    fn want_point(&self, ctx: &str, id: &str) -> Result<usize, String> {
        match self.entity(ctx, id)? {
            Ent::Point(i) => Ok(i),
            e => Err(format!("{ctx} needs a point, but {}", self.describe(e))),
        }
    }

    fn want_line(&self, ctx: &str, id: &str) -> Result<(usize, usize), String> {
        match self.entity(ctx, id)? {
            Ent::Curve(k) => match self.shapes[k] {
                Shape::Line { a, b } => Ok((a, b)),
                _ => Err(format!("{ctx} needs a line, but {}", self.describe(Ent::Curve(k)))),
            },
            e => Err(format!("{ctx} needs a line, but {}", self.describe(e))),
        }
    }

    fn want_round(&self, ctx: &str, id: &str) -> Result<usize, String> {
        match self.entity(ctx, id)? {
            Ent::Curve(k) if self.is_round(k) => Ok(k),
            e => Err(format!("{ctx} needs a circle or an arc, but {}", self.describe(e))),
        }
    }

    fn is_round(&self, k: usize) -> bool {
        !matches!(self.shapes[k], Shape::Line { .. })
    }

    fn line_of(&self, k: usize) -> Option<(usize, usize)> {
        match self.shapes[k] {
            Shape::Line { a, b } => Some((a, b)),
            _ => None,
        }
    }

    fn arc_ends(&self, k: usize) -> Option<[usize; 2]> {
        match self.shapes[k] {
            Shape::Arc { a, b, .. } => Some([a, b]),
            _ => None,
        }
    }

    /// The centre point of a circle or arc, or a point itself.
    fn centre_of(&self, ctx: &str, id: &str) -> Result<usize, String> {
        match self.entity(ctx, id)? {
            Ent::Point(i) => Ok(i),
            Ent::Curve(k) if self.is_round(k) => Ok(self.centre(k)),
            e => Err(format!("{ctx} needs a point, a circle or an arc, but {}", self.describe(e))),
        }
    }

    /// An equation's value with the geometry as drawn.
    fn measure(&self, e: &Eq) -> f64 {
        self.residual(&self.x0, e).v
    }

    /// Turns one constraint into equations.
    fn equations_for(&self, groups: &Groups, ci: usize, c: &Constraint, out: &mut Vec<Eqn>) -> Result<(), String> {
        let ctx = match c.id() {
            Some(id) => format!("constraint `{id}` ({})", c.kind()),
            None => format!("constraint {} ({})", ci + 1, c.kind()),
        };
        let ctx = ctx.as_str();
        let mut push = |kind: Eq| out.push(Eqn { owner: Owner::Constraint(ci), kind });
        let side = |v: f64| if v < 0.0 { -1.0 } else { 1.0 };
        if let Some(v) = c.value()
            && !v.is_finite()
        {
            return Err(format!("{ctx} has a value that is not a finite number"));
        }
        match c {
            Constraint::Coincident { a, b, .. } => {
                let (p, q) = (self.want_point(ctx, a)?, self.want_point(ctx, b)?);
                for axis in 0..2 {
                    push(Eq::AxisDiff { p, q, axis, value: 0.0 });
                }
            }
            Constraint::Horizontal { line, .. } | Constraint::Vertical { line, .. } => {
                let (p, q) = self.want_line(ctx, line)?;
                let axis = if matches!(c, Constraint::Horizontal { .. }) { 1 } else { 0 };
                push(Eq::AxisDiff { p, q, axis, value: 0.0 });
            }
            Constraint::HorizontalPoints { a, b, .. } | Constraint::VerticalPoints { a, b, .. } => {
                let (p, q) = (self.want_point(ctx, a)?, self.want_point(ctx, b)?);
                let axis = if matches!(c, Constraint::HorizontalPoints { .. }) { 1 } else { 0 };
                push(Eq::AxisDiff { p, q, axis, value: 0.0 });
            }
            Constraint::Parallel { a, b, .. } => {
                let ((a, b), (c, d)) = (self.want_line(ctx, a)?, self.want_line(ctx, b)?);
                push(Eq::Parallel { a, b, c, d });
            }
            Constraint::Perpendicular { a, b, .. } => {
                let ((a, b), (c, d)) = (self.want_line(ctx, a)?, self.want_line(ctx, b)?);
                push(Eq::Perpendicular { a, b, c, d });
            }
            Constraint::Collinear { a, b, .. } => {
                let ((a, b), (c, d)) = (self.want_line(ctx, a)?, self.want_line(ctx, b)?);
                // An end the two lines share is on both already; asking again would only
                // be a redundant equation.
                for p in [c, d] {
                    if !groups.same(p, a) && !groups.same(p, b) {
                        push(Eq::LineOffset { a, b, p, sign: 1.0, value: 0.0 });
                    }
                }
            }
            Constraint::Equal { a, b, .. } => {
                let (ea, eb) = (self.entity(ctx, a)?, self.entity(ctx, b)?);
                match (ea, eb) {
                    (Ent::Curve(k), Ent::Curve(l)) => match (self.line_of(k), self.line_of(l)) {
                        (Some((a, b)), Some((c, d))) => push(Eq::LengthDiff { a, b, c, d }),
                        (None, None) => push(Eq::RadiusDiff { k, l }),
                        _ => {
                            return Err(format!(
                                "{ctx} needs two lines or two circles and arcs, but {} and {}",
                                self.describe(ea),
                                self.describe(eb)
                            ));
                        }
                    },
                    _ => {
                        return Err(format!(
                            "{ctx} needs two lines or two circles and arcs, but {} and {}",
                            self.describe(ea),
                            self.describe(eb)
                        ));
                    }
                }
            }
            Constraint::Tangent { a, b, .. } => {
                let (ea, eb) = (self.entity(ctx, a)?, self.entity(ctx, b)?);
                let wrong = || {
                    format!(
                        "{ctx} needs a line and a circle or arc, or two circles and arcs, but {} and {}",
                        self.describe(ea),
                        self.describe(eb)
                    )
                };
                let (Ent::Curve(k), Ent::Curve(l)) = (ea, eb) else { return Err(wrong()) };
                match (self.line_of(k), self.line_of(l)) {
                    (Some(_), Some(_)) => return Err(wrong()),
                    (Some((a, b)), None) | (None, Some((a, b))) => {
                        let round = if self.line_of(k).is_some() { l } else { k };
                        let shared = self.arc_ends(round).and_then(|ends| groups.shared([a, b], ends));
                        match shared {
                            Some(p) => push(Eq::EndTangent { a, b, k: round, p }),
                            None => {
                                let s = self.measure(&Eq::LineOffset { a, b, p: self.centre(round), sign: 1.0, value: 0.0 });
                                push(Eq::LineCircle { a, b, k: round, sign: side(s), value: 0.0 });
                            }
                        }
                    }
                    (None, None) => {
                        let shared = match (self.arc_ends(k), self.arc_ends(l)) {
                            (Some(ek), Some(el)) => groups.shared(ek, el),
                            _ => None,
                        };
                        match shared {
                            Some(p) => push(Eq::EndTangentArcs { k, l, p }),
                            None => {
                                let d = self.measure(&Eq::CircleCircle { k, l, sd: 1.0, sk: 0.0, sl: 0.0, value: 0.0 });
                                let (rk, rl) = (self.radius(&self.x0, k).v, self.radius(&self.x0, l).v);
                                let kind = if (d - (rk + rl)).abs() <= (d - (rk - rl).abs()).abs() {
                                    Eq::CircleCircle { k, l, sd: 1.0, sk: -1.0, sl: -1.0, value: 0.0 }
                                } else if rk >= rl {
                                    Eq::CircleCircle { k, l, sd: 1.0, sk: -1.0, sl: 1.0, value: 0.0 }
                                } else {
                                    Eq::CircleCircle { k, l, sd: 1.0, sk: 1.0, sl: -1.0, value: 0.0 }
                                };
                                push(kind);
                            }
                        }
                    }
                }
            }
            Constraint::Concentric { a, b, .. } => {
                let (p, q) = (self.centre_of(ctx, a)?, self.centre_of(ctx, b)?);
                for axis in 0..2 {
                    push(Eq::AxisDiff { p, q, axis, value: 0.0 });
                }
            }
            Constraint::PointOnCurve { point, curve, .. } => {
                let p = self.want_point(ctx, point)?;
                match self.entity(ctx, curve)? {
                    Ent::Curve(k) => match self.line_of(k) {
                        Some((a, b)) => push(Eq::LineOffset { a, b, p, sign: 1.0, value: 0.0 }),
                        None => push(Eq::PointCircle { p, k, sign: 1.0, value: 0.0 }),
                    },
                    e => return Err(format!("{ctx} needs a curve, but {}", self.describe(e))),
                }
            }
            Constraint::Midpoint { point, line, .. } => {
                let p = self.want_point(ctx, point)?;
                let (a, b) = self.want_line(ctx, line)?;
                for axis in 0..2 {
                    push(Eq::AxisMid { p, a, b, axis });
                }
            }
            Constraint::Symmetric { a, b, about, .. } => {
                let (p, q) = (self.want_point(ctx, a)?, self.want_point(ctx, b)?);
                let (a, b) = self.want_line(ctx, about)?;
                push(Eq::LineOffsetMid { a, b, p, q, sign: 1.0, value: 0.0 });
                push(Eq::AlongLine { a, b, p, q });
            }
            Constraint::Fix { point, x, y, .. } => {
                let p = self.want_point(ctx, point)?;
                for (axis, given) in [(0, x), (1, y)] {
                    let value = given.unwrap_or(self.base[p][axis]);
                    if !value.is_finite() {
                        return Err(format!("{ctx} has a coordinate that is not a finite number"));
                    }
                    push(Eq::AxisFix { p, axis, value });
                }
            }
            Constraint::Distance { a, b, value, .. } => {
                let value = *value;
                if value < 0.0 {
                    return Err(format!("{ctx} has a negative distance ({}); distances are never negative", number(value)));
                }
                let (ea, eb) = (self.entity(ctx, a)?, self.entity(ctx, b)?);
                // Put a point first, then a line, then a circle or arc.
                let rank = |e: Ent| match e {
                    Ent::Point(_) => 0,
                    Ent::Curve(k) if !self.is_round(k) => 1,
                    Ent::Curve(_) => 2,
                };
                let (ea, eb) = if rank(ea) <= rank(eb) { (ea, eb) } else { (eb, ea) };
                match (ea, eb) {
                    (Ent::Point(p), Ent::Point(q)) => {
                        if value < 1e-12 {
                            for axis in 0..2 {
                                push(Eq::AxisDiff { p, q, axis, value: 0.0 });
                            }
                        } else {
                            push(Eq::PointDist { p, q, value });
                        }
                    }
                    (Ent::Point(p), Ent::Curve(k)) if !self.is_round(k) => {
                        let (a, b) = self.line_of(k).unwrap_or((p, p));
                        let s = self.measure(&Eq::LineOffset { a, b, p, sign: 1.0, value: 0.0 });
                        push(Eq::LineOffset { a, b, p, sign: side(s), value });
                    }
                    (Ent::Point(p), Ent::Curve(k)) => {
                        let s = self.measure(&Eq::PointCircle { p, k, sign: 1.0, value: 0.0 });
                        push(Eq::PointCircle { p, k, sign: side(s), value });
                    }
                    (Ent::Curve(k), Ent::Curve(l)) if !self.is_round(k) && !self.is_round(l) => {
                        let ((a, b), (p, q)) = (self.line_of(k).unwrap_or((0, 0)), self.line_of(l).unwrap_or((0, 0)));
                        let s = self.measure(&Eq::LineOffsetMid { a, b, p, q, sign: 1.0, value: 0.0 });
                        push(Eq::LineOffsetMid { a, b, p, q, sign: side(s), value });
                    }
                    (Ent::Curve(k), Ent::Curve(l)) if !self.is_round(k) => {
                        let (a, b) = self.line_of(k).unwrap_or((0, 0));
                        let s = self.measure(&Eq::LineOffset { a, b, p: self.centre(l), sign: 1.0, value: 0.0 });
                        push(Eq::LineCircle { a, b, k: l, sign: side(s), value });
                    }
                    (Ent::Curve(k), Ent::Curve(l)) => {
                        let d = self.measure(&Eq::CircleCircle { k, l, sd: 1.0, sk: 0.0, sl: 0.0, value: 0.0 });
                        let (rk, rl) = (self.radius(&self.x0, k).v, self.radius(&self.x0, l).v);
                        let kind = if d + rl <= rk {
                            // `l` inside `k`: the gap from `l`'s edge out to `k`'s.
                            Eq::CircleCircle { k, l, sd: -1.0, sk: 1.0, sl: -1.0, value }
                        } else if d + rk <= rl {
                            Eq::CircleCircle { k, l, sd: -1.0, sk: -1.0, sl: 1.0, value }
                        } else {
                            Eq::CircleCircle { k, l, sd: 1.0, sk: -1.0, sl: -1.0, value }
                        };
                        push(kind);
                    }
                    _ => return Err(format!("{ctx} cannot measure between {} and {}", self.describe(ea), self.describe(eb))),
                }
            }
            Constraint::HorizontalDistance { a, b, value, .. } | Constraint::VerticalDistance { a, b, value, .. } => {
                let (p, q) = (self.want_point(ctx, a)?, self.want_point(ctx, b)?);
                let axis = if matches!(c, Constraint::HorizontalDistance { .. }) { 0 } else { 1 };
                push(Eq::AxisDiff { p, q, axis, value: *value });
            }
            Constraint::Length { line, value, .. } => {
                let (p, q) = self.want_line(ctx, line)?;
                if *value <= 0.0 {
                    return Err(format!("{ctx} needs a length greater than zero, not {}", number(*value)));
                }
                push(Eq::PointDist { p, q, value: *value });
            }
            Constraint::Radius { curve, value, .. } | Constraint::Diameter { curve, value, .. } => {
                let k = self.want_round(ctx, curve)?;
                if *value <= 0.0 {
                    return Err(format!("{ctx} needs a value greater than zero, not {}", number(*value)));
                }
                let r = if matches!(c, Constraint::Diameter { .. }) { value / 2.0 } else { *value };
                push(Eq::RadiusValue { k, value: r });
            }
            Constraint::Angle { a, b, value, .. } => {
                let ((a, b), (c, d)) = (self.want_line(ctx, a)?, self.want_line(ctx, b)?);
                push(Eq::Angle { a, b, c, d, value: value.to_radians() });
            }
            Constraint::ArcLength { arc, value, .. } => {
                let k = match self.entity(ctx, arc)? {
                    Ent::Curve(k) if matches!(self.shapes[k], Shape::Arc { .. }) => k,
                    e => return Err(format!("{ctx} needs an arc, but {}", self.describe(e))),
                };
                if *value <= 0.0 {
                    return Err(format!("{ctx} needs a length greater than zero, not {}", number(*value)));
                }
                push(Eq::ArcLength { k, value: *value });
            }
        }
        Ok(())
    }

    // ----- Evaluating -----

    fn coord(&self, x: &[f64], p: usize, axis: usize) -> D {
        match self.var[p][axis] {
            Some(i) => D::unknown(x[i], i),
            None => D::constant(self.base[p][axis]),
        }
    }

    fn pt(&self, x: &[f64], p: usize) -> V {
        V { x: self.coord(x, p, 0), y: self.coord(x, p, 1) }
    }

    /// The vector from point `a` to point `b`.
    fn dir(&self, x: &[f64], a: usize, b: usize) -> V {
        self.pt(x, b).minus(&self.pt(x, a))
    }

    fn centre(&self, k: usize) -> usize {
        match self.shapes[k] {
            Shape::Circle { c, .. } | Shape::Arc { c, .. } => c,
            Shape::Line { a, .. } => a,
        }
    }

    fn radius(&self, x: &[f64], k: usize) -> D {
        match self.shapes[k] {
            Shape::Circle { r, .. } => D::unknown(x[r], r),
            Shape::Arc { c, a, .. } => self.dir(x, c, a).norm(),
            Shape::Line { a, b } => self.dir(x, a, b).norm(),
        }
    }

    /// How far `p` is to the left of line `ab`, in millimetres.
    fn offset(&self, x: &[f64], a: usize, b: usize, p: &V) -> D {
        let pa = self.pt(x, a);
        self.dir(x, a, b).unit().cross(&p.minus(&pa))
    }

    fn residual(&self, x: &[f64], e: &Eq) -> D {
        match *e {
            Eq::AxisDiff { p, q, axis, value } => self.coord(x, q, axis).minus(&self.coord(x, p, axis)).shift(-value),
            Eq::AxisFix { p, axis, value } => self.coord(x, p, axis).shift(-value),
            Eq::AxisMid { p, a, b, axis } => {
                let m = self.coord(x, a, axis).lin(0.5, &self.coord(x, b, axis), 0.5);
                self.coord(x, p, axis).minus(&m)
            }
            Eq::PointDist { p, q, value } => self.dir(x, p, q).norm().shift(-value),
            Eq::LineOffset { a, b, p, sign, value } => self.offset(x, a, b, &self.pt(x, p)).scale(sign).shift(-value),
            Eq::LineOffsetMid { a, b, p, q, sign, value } => {
                let m = self.pt(x, p).mid(&self.pt(x, q));
                self.offset(x, a, b, &m).scale(sign).shift(-value)
            }
            Eq::Parallel { a, b, c, d } => self.dir(x, a, b).unit().cross(&self.dir(x, c, d).unit()),
            Eq::Perpendicular { a, b, c, d } => self.dir(x, a, b).unit().dot(&self.dir(x, c, d).unit()),
            Eq::AlongLine { a, b, p, q } => self.dir(x, a, b).unit().dot(&self.dir(x, p, q)),
            Eq::LengthDiff { a, b, c, d } => self.dir(x, a, b).norm().minus(&self.dir(x, c, d).norm()),
            Eq::RadiusDiff { k, l } => self.radius(x, k).minus(&self.radius(x, l)),
            Eq::RadiusValue { k, value } => self.radius(x, k).shift(-value),
            Eq::LineCircle { a, b, k, sign, value } => {
                let c = self.pt(x, self.centre(k));
                self.offset(x, a, b, &c).scale(sign).minus(&self.radius(x, k)).shift(-value)
            }
            Eq::EndTangent { a, b, k, p } => self.dir(x, a, b).unit().dot(&self.dir(x, self.centre(k), p).unit()),
            Eq::EndTangentArcs { k, l, p } => {
                self.dir(x, self.centre(k), p).unit().cross(&self.dir(x, self.centre(l), p).unit())
            }
            Eq::CircleCircle { k, l, sd, sk, sl, value } => {
                let d = self.dir(x, self.centre(k), self.centre(l)).norm();
                d.lin(sd, &self.radius(x, k), sk).lin(1.0, &self.radius(x, l), sl).shift(-value)
            }
            Eq::PointCircle { p, k, sign, value } => {
                self.dir(x, self.centre(k), p).norm().minus(&self.radius(x, k)).scale(sign).shift(-value)
            }
            Eq::Angle { a, b, c, d, value } => {
                // The angle from `ab` to `cd` less `value`, found as the angle from `ab` to
                // `cd` turned back by `value`, which is smooth everywhere and wraps itself.
                let (u, w) = (self.dir(x, a, b), self.dir(x, c, d));
                let (cr, dt) = (u.cross(&w), u.dot(&w));
                let (s, co) = value.sin_cos();
                D::atan2(&cr.lin(co, &dt, -s), &dt.lin(co, &cr, s))
            }
            Eq::ArcLength { k, value } => {
                let Shape::Arc { c, a, b } = self.shapes[k] else { return D::constant(0.0) };
                let (ca, cb) = (self.dir(x, c, a), self.dir(x, c, b));
                let mut sweep = D::atan2(&ca.cross(&cb), &ca.dot(&cb));
                if sweep.v < 0.0 {
                    sweep = sweep.shift(std::f64::consts::TAU);
                }
                ca.norm().times(&sweep).shift(-value)
            }
            Eq::ArcRadius { k } => {
                let Shape::Arc { c, a, b } = self.shapes[k] else { return D::constant(0.0) };
                self.dir(x, c, b).norm().minus(&self.dir(x, c, a).norm())
            }
            Eq::Goal { p, axis, target, weight } => self.coord(x, p, axis).shift(-target).scale(weight),
        }
    }

    /// The equations' values and, when asked, their Jacobian (rows by equation, row-major).
    fn evaluate(&self, eqs: &[Eqn], x: &[f64], jacobian: bool) -> (Vec<f64>, Vec<f64>) {
        let n = x.len();
        let mut f = Vec::with_capacity(eqs.len());
        let mut j = if jacobian { vec![0.0; eqs.len() * n] } else { Vec::new() };
        for (r, e) in eqs.iter().enumerate() {
            let d = self.residual(x, &e.kind);
            f.push(d.v);
            if jacobian {
                for &(i, g) in &d.g {
                    j[r * n + i] += g;
                }
            }
        }
        (f, j)
    }

    // ----- Solving -----

    /// Levenberg–Marquardt from `x`, which it updates. Every step lies in the span of the
    /// Jacobian's rows, so nothing the equations leave free moves.
    fn minimise(&self, eqs: &[Eqn], x: &mut [f64], max_iterations: usize) -> Outcome {
        let n = x.len();
        let m = eqs.len();
        let (mut f, mut j) = self.evaluate(eqs, x, true);
        if !finite(&f) || !finite(&j) {
            return Outcome { iterations: 0, stationary: false, finite: false };
        }
        if n == 0 || m == 0 {
            return Outcome { iterations: 0, stationary: true, finite: true };
        }
        let mut cost = 0.5 * dot(&f, &f);
        let mut lambda = 0.0;
        let mut floor = 0.0;
        let mut scale = 1.0;
        let mut nu = 2.0;
        let mut iterations = 0;
        let mut slow = 0;
        let mut stationary = false;
        while iterations < max_iterations {
            let fnorm = (2.0 * cost).sqrt();
            if fnorm < CONVERGED {
                break;
            }
            let g = jt_mul(&j, &f, m, n);
            if dot(&g, &g).sqrt() <= 1e-13 * dot(&j, &j).sqrt() * fnorm {
                stationary = true;
                break;
            }
            if lambda == 0.0 {
                let biggest = (0..n).map(|c| (0..m).map(|r| j[r * n + c].powi(2)).sum::<f64>()).fold(0.0, f64::max);
                scale = if biggest > 0.0 { biggest } else { 1.0 };
                lambda = 1e-3 * scale;
                floor = 1e-12 * scale;
            }
            iterations += 1;
            let Some(dx) = damped_step(&j, &f, m, n, lambda) else {
                lambda *= nu;
                nu *= 2.0;
                continue;
            };
            let trial: Vec<f64> = x.iter().zip(&dx).map(|(a, b)| a + b).collect();
            let (ft, _) = self.evaluate(eqs, &trial, false);
            let ct = 0.5 * dot(&ft, &ft);
            if ct.is_finite() && ct < cost {
                let predicted = 0.5 * (lambda * dot(&dx, &dx) - dot(&dx, &g));
                let rho = if predicted > 0.0 { (cost - ct) / predicted } else { 1.0 };
                let gained = cost - ct;
                let (f2, j2) = self.evaluate(eqs, &trial, true);
                if !finite(&j2) {
                    return Outcome { iterations, stationary: false, finite: false };
                }
                x.copy_from_slice(&trial);
                f = f2;
                j = j2;
                let before = cost;
                cost = ct;
                lambda = (lambda * (1.0f64 / 3.0).max(1.0 - (2.0 * rho - 1.0).powi(3))).max(floor);
                nu = 2.0;
                if gained <= 1e-15 * before {
                    slow += 1;
                    if slow >= 4 {
                        stationary = true;
                        break;
                    }
                } else {
                    slow = 0;
                }
            } else {
                lambda *= nu;
                nu *= 2.0;
                if !lambda.is_finite() || lambda > 1e12 * scale {
                    stationary = true;
                    break;
                }
            }
        }
        Outcome { iterations, stationary, finite: x.iter().all(|v| v.is_finite()) }
    }

    /// Reads the solved geometry and says what it means.
    fn report(&self, s: &Sketch, x: &[f64], outcome: &Outcome, mut messages: Vec<String>) -> Solution {
        let n = x.len();
        let m = self.eqs.len();
        let mut points = BTreeMap::new();
        for (i, id) in self.point_ids.iter().enumerate() {
            let at = |axis: usize| match self.var[i][axis] {
                Some(v) => x[v],
                None => self.base[i][axis],
            };
            points.insert(id.clone(), [at(0), at(1)]);
        }
        let mut radii = BTreeMap::new();
        for (k, id) in self.curve_ids.iter().enumerate() {
            if self.is_round(k) {
                radii.insert(id.clone(), self.radius(x, k).v);
            }
        }
        let (f, j) = self.evaluate(&self.eqs, x, true);
        let residual = dot(&f, &f).sqrt();
        let mut solution = Solution {
            points,
            radii,
            status: Status::Failed,
            dof: n,
            free_points: Vec::new(),
            residual,
            iterations: outcome.iterations,
            conflicts: Vec::new(),
            redundant: Vec::new(),
            messages: Vec::new(),
        };
        if !outcome.finite || !finite(&f) || !finite(&j) {
            messages.insert(
                0,
                "The solve broke down: some geometry collapsed (a line of no length, or a point on a circle's centre). Undo the last change, or add dimensions so the shape is better defined.".to_string(),
            );
            solution.residual = if residual.is_finite() { residual } else { f64::MAX };
            solution.messages = messages;
            return solution;
        }

        let analysis = analyse(&j, m, n);
        solution.dof = n - analysis.basis.len();
        let freedom = |v: usize| 1.0 - analysis.basis.iter().map(|q| q[v] * q[v]).sum::<f64>();
        for (i, id) in self.point_ids.iter().enumerate() {
            if self.var[i].iter().flatten().any(|&v| freedom(v) > FREE_TOL) {
                solution.free_points.push(id.clone());
            }
        }
        let free_radii: Vec<&str> = self
            .shapes
            .iter()
            .enumerate()
            .filter_map(|(k, shape)| match shape {
                Shape::Circle { r, .. } if freedom(*r) > FREE_TOL => Some(self.curve_ids[k].as_str()),
                _ => None,
            })
            .collect();

        let consistent = residual <= CONSISTENT;
        let fmax = f.iter().fold(0.0f64, |a, v| a.max(v.abs()));
        let unmet = |r: usize| !consistent && f[r].abs() > ROW_MET.max(1e-6 * fmax);
        let constraint_of = |r: usize| match self.eqs[r].owner {
            Owner::Constraint(ci) => Some(ci),
            _ => None,
        };
        let label = |ci: usize| s.constraints[ci].label(ci);
        let list = |cs: &BTreeSet<usize>| cs.iter().map(|&ci| label(ci)).collect::<Vec<_>>().join(", ");

        let mut conflicting: BTreeSet<usize> = BTreeSet::new();
        let mut redundant: BTreeSet<usize> = BTreeSet::new();
        let mut conflict_notes = Vec::new();
        let mut redundant_notes = Vec::new();
        for (r, support) in &analysis.dependent {
            let mut group: BTreeSet<usize> = support.iter().filter_map(|&row| constraint_of(row)).collect();
            let arcs: BTreeSet<usize> = support
                .iter()
                .filter_map(|&row| match self.eqs[row].owner {
                    Owner::Arc(k) => Some(k),
                    _ => None,
                })
                .collect();
            let arc_words = arcs.iter().map(|&k| format!("the shape of arc `{}`", self.curve_ids[k])).collect::<Vec<_>>();
            if unmet(*r) {
                if let Some(ci) = constraint_of(*r) {
                    group.insert(ci);
                }
                let Some(&culprit) = group.iter().next_back() else { continue };
                conflicting.extend(group.iter().copied());
                let mut others: Vec<String> = group.iter().filter(|&&ci| ci != culprit).map(|&ci| label(ci)).collect();
                others.extend(arc_words);
                let note = if others.is_empty() {
                    format!(
                        "{} cannot be met: everything it controls is already held by fixed points. Remove it or change its value.",
                        capitalise(&label(culprit))
                    )
                } else if s.constraints[culprit].value().is_some() {
                    format!(
                        "The dimension {} conflicts with {}: remove one or change its value.",
                        label(culprit),
                        others.join(", ")
                    )
                } else {
                    format!("The constraint {} conflicts with {}: remove one of them.", label(culprit), others.join(", "))
                };
                if !conflict_notes.contains(&note) {
                    conflict_notes.push(note);
                }
            } else if let Some(ci) = constraint_of(*r) {
                if !redundant.insert(ci) {
                    continue;
                }
                group.remove(&ci);
                let mut others: Vec<String> = group.iter().map(|&o| label(o)).collect();
                others.extend(arc_words);
                redundant_notes.push(if others.is_empty() {
                    format!(
                        "{} is redundant: what it controls is already held by fixed points, so it can be deleted.",
                        capitalise(&label(ci))
                    )
                } else {
                    format!(
                        "{} is redundant: {} already {} what it controls, so it can be deleted.",
                        capitalise(&label(ci)),
                        others.join(", "),
                        if others.len() == 1 { "fixes" } else { "fix" }
                    )
                });
            }
        }
        if !consistent {
            let stray: BTreeSet<usize> =
                (0..m).filter(|&r| unmet(r)).filter_map(constraint_of).filter(|ci| !conflicting.contains(ci)).collect();
            if !stray.is_empty() {
                conflict_notes.push(format!("These are not met either: {}.", list(&stray)));
                conflicting.extend(stray);
            }
        }
        redundant.retain(|ci| !conflicting.contains(ci));
        solution.conflicts = conflicting.iter().map(|&ci| s.constraints[ci].name(ci)).collect();
        solution.redundant = redundant.iter().map(|&ci| s.constraints[ci].name(ci)).collect();

        let mut head = Vec::new();
        if !consistent {
            if outcome.stationary || !conflicting.is_empty() {
                solution.status = Status::Conflicting;
                head.push(format!(
                    "The constraints contradict each other, so the sketch shows the closest compromise (off by {} in all).",
                    short(residual)
                ));
                head.extend(conflict_notes);
            } else {
                solution.status = Status::Failed;
                head.push(format!(
                    "The solver did not settle within {} iterations (still off by {}). Check for dimensions that pull the sketch far from how it is drawn.",
                    outcome.iterations,
                    short(residual)
                ));
            }
        } else {
            if residual > CONVERGED {
                head.push(format!("The constraints hold to within {}.", short(residual)));
            }
            solution.status = if solution.dof == 0 { Status::FullyConstrained } else { Status::UnderConstrained };
        }
        if solution.status != Status::Failed {
            if solution.dof == 0 {
                if consistent {
                    head.push("The sketch is fully constrained.".to_string());
                }
            } else {
                let mut sentence = format!(
                    "{} degree{} of freedom remain{}",
                    solution.dof,
                    if solution.dof == 1 { "" } else { "s" },
                    if solution.dof == 1 { "s" } else { "" }
                );
                if !solution.free_points.is_empty() {
                    let shown: Vec<String> = solution.free_points.iter().take(12).map(|p| format!("`{p}`")).collect();
                    let more = solution.free_points.len().saturating_sub(12);
                    sentence.push_str(&format!(
                        "; these points can still move: {}{}",
                        shown.join(", "),
                        if more > 0 { format!(" and {more} more") } else { String::new() }
                    ));
                }
                sentence.push('.');
                head.push(sentence);
                if !free_radii.is_empty() {
                    let names: Vec<String> = free_radii.iter().map(|k| format!("`{k}`")).collect();
                    head.push(format!("The radius of {} is not set yet.", names.join(", ")));
                }
            }
            head.extend(redundant_notes);
        }
        head.extend(messages);
        solution.messages = head;
        solution
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// A small error written briefly.
fn short(v: f64) -> String {
    if v >= 1e-3 { format!("{} mm", number(v)) } else { format!("{v:.1e}") }
}

// ---------------------------------------------------------------------------------------
// Dense linear algebra
// ---------------------------------------------------------------------------------------

fn finite(v: &[f64]) -> bool {
    v.iter().all(|x| x.is_finite())
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// `Jᵀ f` for an `m × n` row-major `J`.
fn jt_mul(j: &[f64], f: &[f64], m: usize, n: usize) -> Vec<f64> {
    let mut g = vec![0.0; n];
    for (row, fr) in j.chunks(n).zip(f).take(m) {
        for (gi, ji) in g.iter_mut().zip(row) {
            *gi += ji * fr;
        }
    }
    g
}

/// The damped Gauss–Newton step `-(JᵀJ + λI)⁻¹ Jᵀ f`, computed through whichever of `JJᵀ`
/// and `JᵀJ` is smaller. `None` when the damped matrix could not be factored.
fn damped_step(j: &[f64], f: &[f64], m: usize, n: usize, lambda: f64) -> Option<Vec<f64>> {
    if m <= n {
        // (JᵀJ + λI)⁻¹Jᵀ = Jᵀ(JJᵀ + λI)⁻¹
        let rows: Vec<&[f64]> = j.chunks(n).collect();
        let mut a = vec![0.0; m * m];
        for r in 0..m {
            for s in 0..=r {
                let v = dot(rows[r], rows[s]);
                a[r * m + s] = v;
                a[s * m + r] = v;
            }
            a[r * m + r] += lambda;
        }
        let mut y = f.to_vec();
        if !cholesky_solve(&mut a, m, &mut y) {
            return None;
        }
        let step = jt_mul(j, &y, m, n);
        Some(step.into_iter().map(|v| -v).collect())
    } else {
        let mut a = vec![0.0; n * n];
        for row in j.chunks(n) {
            for (r, &jr) in row.iter().enumerate() {
                if jr == 0.0 {
                    continue;
                }
                for (s, &js) in row.iter().enumerate().take(r + 1) {
                    a[r * n + s] += jr * js;
                }
            }
        }
        for r in 0..n {
            for s in 0..r {
                a[s * n + r] = a[r * n + s];
            }
            a[r * n + r] += lambda;
        }
        let mut y: Vec<f64> = jt_mul(j, f, m, n).into_iter().map(|v| -v).collect();
        if !cholesky_solve(&mut a, n, &mut y) {
            return None;
        }
        Some(y)
    }
}

/// Solves `A x = b` for a symmetric positive definite `k × k` matrix `A` (overwritten by
/// its Cholesky factor); `b` becomes `x`. False when `A` is not positive definite.
fn cholesky_solve(a: &mut [f64], k: usize, b: &mut [f64]) -> bool {
    for i in 0..k {
        for c in 0..=i {
            let mut s = a[i * k + c];
            for p in 0..c {
                s -= a[i * k + p] * a[c * k + p];
            }
            if i == c {
                if s.is_nan() || s <= 0.0 {
                    return false;
                }
                a[i * k + i] = s.sqrt();
            } else {
                a[i * k + c] = s / a[c * k + c];
            }
        }
    }
    for i in 0..k {
        let mut s = b[i];
        for p in 0..i {
            s -= a[i * k + p] * b[p];
        }
        b[i] = s / a[i * k + i];
    }
    for i in (0..k).rev() {
        let mut s = b[i];
        for p in i + 1..k {
            s -= a[p * k + i] * b[p];
        }
        b[i] = s / a[i * k + i];
    }
    finite(b)
}

/// What the Jacobian's rows say about the system.
struct Analysis {
    /// An orthonormal basis of the space the rows span; its size is the rank.
    basis: Vec<Vec<f64>>,
    /// Each row that adds nothing new, with the earlier independent rows it is a
    /// combination of.
    dependent: Vec<(usize, Vec<usize>)>,
}

/// Takes the rows in order and orthogonalises each against those before (modified
/// Gram–Schmidt, twice for accuracy), which is a QR factorisation of `Jᵀ`. A row with
/// almost nothing left is dependent; the coefficients carried along write it as a
/// combination of the earlier rows.
fn analyse(j: &[f64], m: usize, n: usize) -> Analysis {
    let mut basis: Vec<Vec<f64>> = Vec::new();
    // For each basis vector, its coefficients over the accepted rows so far.
    let mut coeffs: Vec<Vec<f64>> = Vec::new();
    let mut accepted: Vec<usize> = Vec::new();
    let mut dependent = Vec::new();
    let norms: Vec<f64> = j.chunks(n.max(1)).take(m).map(|row| dot(row, row).sqrt()).collect();
    for r in 0..m {
        let row = if n == 0 { &[][..] } else { &j[r * n..(r + 1) * n] };
        let n0 = norms.get(r).copied().unwrap_or(0.0);
        let mut w = row.to_vec();
        let mut c = vec![0.0; basis.len()];
        if n0 > 0.0 {
            for _ in 0..2 {
                for (k, q) in basis.iter().enumerate() {
                    let d = dot(q, &w);
                    for (wi, qi) in w.iter_mut().zip(q) {
                        *wi -= d * qi;
                    }
                    c[k] += d;
                }
            }
        }
        let left = dot(&w, &w).sqrt();
        // Coefficients of `Σ c_k q_k` over the accepted rows.
        let mut alpha = vec![0.0; accepted.len()];
        for (ck, t) in c.iter().zip(&coeffs) {
            for (a, tv) in alpha.iter_mut().zip(t) {
                *a += ck * tv;
            }
        }
        if n0 == 0.0 || left <= RANK_TOL * n0 {
            let support = accepted
                .iter()
                .zip(&alpha)
                .filter(|&(&row_j, a)| a.abs() * norms[row_j] > 1e-6 * n0)
                .map(|(&row_j, _)| row_j)
                .collect();
            dependent.push((r, support));
        } else {
            let mut t: Vec<f64> = alpha.iter().map(|a| -a / left).collect();
            t.push(1.0 / left);
            for wi in &mut w {
                *wi /= left;
            }
            basis.push(w);
            coeffs.push(t);
            accepted.push(r);
        }
    }
    Analysis { basis, dependent }
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn sketch(v: Value) -> Sketch {
        serde_json::from_value(v).expect("valid sketch JSON")
    }

    fn at(sol: &Solution, p: &str) -> [f64; 2] {
        sol.points[p]
    }

    fn near(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() <= tol
    }

    fn assert_at(sol: &Solution, p: &str, want: [f64; 2]) {
        let got = at(sol, p);
        assert!(
            near(got[0], want[0], 1e-7) && near(got[1], want[1], 1e-7),
            "{p} is at {got:?}, wanted {want:?}; {:#?}",
            sol.messages
        );
    }

    fn dist(a: [f64; 2], b: [f64; 2]) -> f64 {
        ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt()
    }

    fn rectangle(constraints: Value) -> Sketch {
        sketch(json!({
            "points": [
                {"id": "p1", "x": 0.7, "y": -0.4},
                {"id": "p2", "x": 37.0, "y": 1.5},
                {"id": "p3", "x": 42.0, "y": 23.0},
                {"id": "p4", "x": -1.2, "y": 18.0}
            ],
            "curves": [
                {"type": "line", "id": "bottom", "a": "p1", "b": "p2"},
                {"type": "line", "id": "right", "a": "p2", "b": "p3"},
                {"type": "line", "id": "top", "a": "p3", "b": "p4"},
                {"type": "line", "id": "left", "a": "p4", "b": "p1"}
            ],
            "constraints": constraints
        }))
    }

    fn sides() -> Vec<Value> {
        vec![
            json!({"type": "horizontal", "line": "bottom", "id": "h1"}),
            json!({"type": "horizontal", "line": "top", "id": "h2"}),
            json!({"type": "vertical", "line": "left", "id": "v1"}),
            json!({"type": "vertical", "line": "right", "id": "v2"}),
        ]
    }

    fn with(mut base: Vec<Value>, more: &[Value]) -> Value {
        base.extend(more.iter().cloned());
        Value::Array(base)
    }

    #[test]
    fn sloppy_rectangle_becomes_exact() {
        let s = rectangle(with(
            sides(),
            &[
                json!({"type": "distance", "a": "p1", "b": "p2", "value": 40, "id": "w"}),
                json!({"type": "length", "line": "left", "value": 20, "id": "h"}),
                json!({"type": "fix", "point": "p1", "x": 0, "y": 0}),
            ],
        ));
        let sol = solve(&s).unwrap();
        assert_eq!(sol.status, Status::FullyConstrained, "{:#?}", sol.messages);
        assert_eq!(sol.dof, 0);
        assert!(sol.free_points.is_empty());
        assert!(sol.residual < 1e-10);
        assert!(sol.conflicts.is_empty() && sol.redundant.is_empty());
        assert_at(&sol, "p1", [0.0, 0.0]);
        assert_at(&sol, "p2", [40.0, 0.0]);
        assert_at(&sol, "p3", [40.0, 20.0]);
        assert_at(&sol, "p4", [0.0, 20.0]);
    }

    #[test]
    fn unfixed_rectangle_keeps_its_freedoms() {
        let s = rectangle(with(
            sides(),
            &[
                json!({"type": "distance", "a": "p1", "b": "p2", "value": 40}),
                json!({"type": "length", "line": "left", "value": 20}),
            ],
        ));
        let sol = solve(&s).unwrap();
        assert_eq!(sol.status, Status::UnderConstrained);
        assert_eq!(sol.dof, 2);
        assert_eq!(sol.free_points, vec!["p1", "p2", "p3", "p4"]);
        assert!(near(dist(at(&sol, "p1"), at(&sol, "p2")), 40.0, 1e-9));
        assert!(near(dist(at(&sol, "p1"), at(&sol, "p4")), 20.0, 1e-9));
        // Only the shape changed: the drawing did not slide.
        let centroid = |pts: [[f64; 2]; 4]| {
            let (sx, sy) = pts.iter().fold((0.0, 0.0), |(a, b), p| (a + p[0], b + p[1]));
            [sx / 4.0, sy / 4.0]
        };
        let before = centroid(s.points.iter().map(|p| [p.x, p.y]).collect::<Vec<_>>().try_into().unwrap());
        let after = centroid(["p1", "p2", "p3", "p4"].map(|p| at(&sol, p)));
        assert!(dist(before, after) < 1e-8, "moved from {before:?} to {after:?}");

        let sol = solve(&rectangle(Value::Array(sides()))).unwrap();
        assert_eq!(sol.status, Status::UnderConstrained);
        assert_eq!(sol.dof, 4);
        assert_eq!(sol.free_points.len(), 4);
        assert!(sol.messages[0].contains("4 degrees of freedom remain"), "{:?}", sol.messages);
    }

    fn tangent_line_sketch(y1: f64, y2: f64) -> Sketch {
        sketch(json!({
            "points": [
                {"id": "o", "x": 5.0, "y": 5.0, "fixed": true},
                {"id": "c", "x": 6.0, "y": 4.0},
                {"id": "a", "x": -10.0, "y": y1},
                {"id": "b", "x": 20.0, "y": y2}
            ],
            "curves": [
                {"type": "circle", "id": "circ", "c": "c", "r": 7.0},
                {"type": "line", "id": "l", "a": "a", "b": "b"}
            ],
            "constraints": [
                {"type": "concentric", "a": "o", "b": "circ"},
                {"type": "radius", "curve": "circ", "value": 10},
                {"type": "horizontal", "line": "l"},
                {"type": "tangent", "a": "l", "b": "circ"}
            ]
        }))
    }

    #[test]
    fn line_tangent_to_circle_stays_on_its_side() {
        let sol = solve(&tangent_line_sketch(18.0, 14.0)).unwrap();
        assert_eq!(sol.status, Status::UnderConstrained, "{:#?}", sol.messages);
        assert!(near(sol.radii["circ"], 10.0, 1e-9));
        assert_at(&sol, "c", [5.0, 5.0]);
        assert!(near(at(&sol, "a")[1], 15.0, 1e-9) && near(at(&sol, "b")[1], 15.0, 1e-9));
        assert_eq!(sol.dof, 2);

        let sol = solve(&tangent_line_sketch(-3.0, -8.0)).unwrap();
        assert!(near(at(&sol, "a")[1], -5.0, 1e-9) && near(at(&sol, "b")[1], -5.0, 1e-9));
    }

    #[test]
    fn slot_of_lines_and_arcs() {
        let s = sketch(json!({
            "points": [
                {"id": "c1", "x": 0.3, "y": 0.2},
                {"id": "c2", "x": 21.0, "y": 1.0},
                {"id": "t1", "x": 0.5, "y": 4.5},
                {"id": "t2", "x": 23.0, "y": 5.0},
                {"id": "b1", "x": -0.4, "y": -3.6},
                {"id": "b2", "x": 21.5, "y": -3.0}
            ],
            "curves": [
                {"type": "line", "id": "top", "a": "t1", "b": "t2"},
                {"type": "line", "id": "bottom", "a": "b1", "b": "b2"},
                {"type": "arc", "id": "left", "c": "c1", "a": "t1", "b": "b1"},
                {"type": "arc", "id": "right", "c": "c2", "a": "b2", "b": "t2"}
            ],
            "constraints": [
                {"type": "fix", "point": "c1", "x": 0, "y": 0},
                {"type": "horizontal_points", "a": "c1", "b": "c2"},
                {"type": "tangent", "a": "top", "b": "left"},
                {"type": "tangent", "a": "top", "b": "right"},
                {"type": "tangent", "a": "left", "b": "bottom"},
                {"type": "tangent", "a": "bottom", "b": "right"},
                {"type": "diameter", "curve": "left", "value": 8, "id": "width"},
                {"type": "equal", "a": "left", "b": "right"},
                {"type": "distance", "a": "c1", "b": "c2", "value": 22, "id": "centres"}
            ]
        }));
        let sol = solve(&s).unwrap();
        assert_eq!(sol.status, Status::FullyConstrained, "{:#?}", sol.messages);
        assert_eq!(sol.dof, 0);
        assert_at(&sol, "t1", [0.0, 4.0]);
        assert_at(&sol, "t2", [22.0, 4.0]);
        assert_at(&sol, "b1", [0.0, -4.0]);
        assert_at(&sol, "b2", [22.0, -4.0]);
        let overall = (at(&sol, "c2")[0] + sol.radii["right"]) - (at(&sol, "c1")[0] - sol.radii["left"]);
        assert!(near(overall, 30.0, 1e-9));
    }

    #[test]
    fn slot_with_coincident_ends_instead_of_shared_points() {
        let s = sketch(json!({
            "points": [
                {"id": "c1", "x": 0.0, "y": 0.0, "fixed": true},
                {"id": "c2", "x": 21.0, "y": 0.5},
                {"id": "t1", "x": 0.5, "y": 4.5}, {"id": "lt1", "x": 0.6, "y": 4.4},
                {"id": "t2", "x": 23.0, "y": 5.0}, {"id": "lt2", "x": 22.9, "y": 5.1},
                {"id": "b1", "x": -0.4, "y": -3.6}, {"id": "lb1", "x": -0.3, "y": -3.5},
                {"id": "b2", "x": 21.5, "y": -3.0}, {"id": "lb2", "x": 21.6, "y": -3.1}
            ],
            "curves": [
                {"type": "line", "id": "top", "a": "lt1", "b": "lt2"},
                {"type": "line", "id": "bottom", "a": "lb1", "b": "lb2"},
                {"type": "arc", "id": "left", "c": "c1", "a": "t1", "b": "b1"},
                {"type": "arc", "id": "right", "c": "c2", "a": "b2", "b": "t2"}
            ],
            "constraints": [
                {"type": "coincident", "a": "t1", "b": "lt1"},
                {"type": "coincident", "a": "t2", "b": "lt2"},
                {"type": "coincident", "a": "b1", "b": "lb1"},
                {"type": "coincident", "a": "b2", "b": "lb2"},
                {"type": "horizontal_points", "a": "c1", "b": "c2"},
                {"type": "tangent", "a": "top", "b": "left"},
                {"type": "tangent", "a": "top", "b": "right"},
                {"type": "tangent", "a": "left", "b": "bottom"},
                {"type": "tangent", "a": "bottom", "b": "right"},
                {"type": "radius", "curve": "left", "value": 4},
                {"type": "equal", "a": "left", "b": "right"},
                {"type": "horizontal_distance", "a": "c1", "b": "c2", "value": 22}
            ]
        }));
        let sol = solve(&s).unwrap();
        assert_eq!(sol.status, Status::FullyConstrained, "{:#?}", sol.messages);
        assert_at(&sol, "lt2", [22.0, 4.0]);
        assert_at(&sol, "lb1", [0.0, -4.0]);
    }

    #[test]
    fn angle_symmetry_midpoint_and_friends() {
        // Angle of 30° and of 150°, measured counter-clockwise from the ground line.
        for (deg, want) in [(30.0f64, [8.660254037844387, 5.0]), (150.0, [-8.660254037844387, 5.0])] {
            let s = sketch(json!({
                "points": [
                    {"id": "o", "x": 0.0, "y": 0.0, "fixed": true},
                    {"id": "e", "x": 10.0, "y": 0.0, "fixed": true},
                    {"id": "q", "x": want[0] * 0.8 + 1.0, "y": 3.0}
                ],
                "curves": [
                    {"type": "line", "id": "g", "a": "o", "b": "e"},
                    {"type": "line", "id": "m", "a": "o", "b": "q"}
                ],
                "constraints": [
                    {"type": "angle", "a": "g", "b": "m", "value": deg},
                    {"type": "length", "line": "m", "value": 10}
                ]
            }));
            let sol = solve(&s).unwrap();
            assert_eq!(sol.status, Status::FullyConstrained, "{deg}: {:#?}", sol.messages);
            assert_at(&sol, "q", want);
        }

        // Symmetric about the x axis.
        let s = sketch(json!({
            "points": [
                {"id": "o", "x": 0.0, "y": 0.0, "fixed": true},
                {"id": "e", "x": 10.0, "y": 0.0, "fixed": true},
                {"id": "a", "x": 3.0, "y": 4.0, "fixed": true},
                {"id": "b", "x": 5.0, "y": -2.0}
            ],
            "curves": [{"type": "line", "id": "axis", "a": "o", "b": "e"}],
            "constraints": [{"type": "symmetric", "a": "a", "b": "b", "about": "axis"}]
        }));
        let sol = solve(&s).unwrap();
        assert_eq!(sol.status, Status::FullyConstrained);
        assert_at(&sol, "b", [3.0, -4.0]);

        // Symmetric about a slanted line through its own free points.
        let s = sketch(json!({
            "points": [
                {"id": "o", "x": 0.0, "y": 0.0, "fixed": true},
                {"id": "e", "x": 10.0, "y": 10.0, "fixed": true},
                {"id": "a", "x": 4.0, "y": 1.0, "fixed": true},
                {"id": "b", "x": 2.0, "y": 3.0}
            ],
            "curves": [{"type": "line", "id": "axis", "a": "o", "b": "e"}],
            "constraints": [{"type": "symmetric", "a": "a", "b": "b", "about": "axis"}]
        }));
        assert_at(&solve(&s).unwrap(), "b", [1.0, 4.0]);

        // Midpoint.
        let s = sketch(json!({
            "points": [
                {"id": "a", "x": 0.0, "y": 0.0, "fixed": true},
                {"id": "b", "x": 10.0, "y": 6.0, "fixed": true},
                {"id": "m", "x": 4.0, "y": 4.0}
            ],
            "curves": [{"type": "line", "id": "l", "a": "a", "b": "b"}],
            "constraints": [{"type": "midpoint", "point": "m", "line": "l"}]
        }));
        assert_at(&solve(&s).unwrap(), "m", [5.0, 3.0]);

        // Equal lengths, horizontal.
        let s = sketch(json!({
            "points": [
                {"id": "a", "x": 0.0, "y": 0.0, "fixed": true},
                {"id": "b", "x": 10.0, "y": 0.0, "fixed": true},
                {"id": "c", "x": 0.0, "y": 5.0, "fixed": true},
                {"id": "d", "x": 7.0, "y": 5.5}
            ],
            "curves": [
                {"type": "line", "id": "l1", "a": "a", "b": "b"},
                {"type": "line", "id": "l2", "a": "c", "b": "d"}
            ],
            "constraints": [
                {"type": "horizontal", "line": "l2"},
                {"type": "equal", "a": "l1", "b": "l2"}
            ]
        }));
        let sol = solve(&s).unwrap();
        assert_eq!(sol.status, Status::FullyConstrained);
        assert_at(&sol, "d", [10.0, 5.0]);

        // Perpendicular with a length.
        let s = sketch(json!({
            "points": [
                {"id": "a", "x": 0.0, "y": 0.0, "fixed": true},
                {"id": "b", "x": 10.0, "y": 10.0, "fixed": true},
                {"id": "q", "x": 5.0, "y": -4.0}
            ],
            "curves": [
                {"type": "line", "id": "l1", "a": "a", "b": "b"},
                {"type": "line", "id": "l2", "a": "a", "b": "q"}
            ],
            "constraints": [
                {"type": "perpendicular", "a": "l1", "b": "l2"},
                {"type": "length", "line": "l2", "value": 10}
            ]
        }));
        let h = 50f64.sqrt();
        assert_at(&solve(&s).unwrap(), "q", [h, -h]);

        // Parallel leaves the free end one freedom, along the direction.
        let s = sketch(json!({
            "points": [
                {"id": "a", "x": 0.0, "y": 0.0, "fixed": true},
                {"id": "b", "x": 10.0, "y": 5.0, "fixed": true},
                {"id": "c", "x": 0.0, "y": 3.0, "fixed": true},
                {"id": "d", "x": 9.0, "y": 6.0}
            ],
            "curves": [
                {"type": "line", "id": "l1", "a": "a", "b": "b"},
                {"type": "line", "id": "l2", "a": "c", "b": "d"}
            ],
            "constraints": [{"type": "parallel", "a": "l1", "b": "l2"}]
        }));
        let sol = solve(&s).unwrap();
        assert_eq!((sol.status, sol.dof), (Status::UnderConstrained, 1));
        let d = at(&sol, "d");
        assert!(near(d[0] * 5.0 - (d[1] - 3.0) * 10.0, 0.0, 1e-8));

        // A point on a circle slides around it.
        let s = sketch(json!({
            "points": [
                {"id": "c", "x": 0.0, "y": 0.0, "fixed": true},
                {"id": "p", "x": 3.0, "y": 3.5}
            ],
            "curves": [{"type": "circle", "id": "circ", "c": "c", "r": 4.0}],
            "constraints": [
                {"type": "radius", "curve": "circ", "value": 5},
                {"type": "point_on_curve", "point": "p", "curve": "circ"}
            ]
        }));
        let sol = solve(&s).unwrap();
        assert_eq!((sol.status, sol.dof), (Status::UnderConstrained, 1));
        assert_eq!(sol.free_points, vec!["p"]);
        assert!(near(dist([0.0, 0.0], at(&sol, "p")), 5.0, 1e-9));

        // Horizontal and vertical distances are signed.
        let s = sketch(json!({
            "points": [
                {"id": "a", "x": 0.0, "y": 0.0, "fixed": true},
                {"id": "b", "x": 3.0, "y": -2.0}
            ],
            "constraints": [
                {"type": "horizontal_distance", "a": "a", "b": "b", "value": -7},
                {"type": "vertical_distance", "a": "a", "b": "b", "value": 4}
            ]
        }));
        assert_at(&solve(&s).unwrap(), "b", [-7.0, 4.0]);

        // Collinear brings a second line onto the first.
        let s = sketch(json!({
            "points": [
                {"id": "a", "x": 0.0, "y": 0.0, "fixed": true},
                {"id": "b", "x": 10.0, "y": 0.0, "fixed": true},
                {"id": "c", "x": 12.0, "y": 1.0},
                {"id": "d", "x": 20.0, "y": -1.0}
            ],
            "curves": [
                {"type": "line", "id": "l1", "a": "a", "b": "b"},
                {"type": "line", "id": "l2", "a": "c", "b": "d"}
            ],
            "constraints": [{"type": "collinear", "a": "l1", "b": "l2"}]
        }));
        let sol = solve(&s).unwrap();
        assert!(near(at(&sol, "c")[1], 0.0, 1e-9) && near(at(&sol, "d")[1], 0.0, 1e-9));
        assert_eq!(sol.dof, 2);

        // Arc length: a quarter turn of radius 10.
        let s = sketch(json!({
            "points": [
                {"id": "c", "x": 0.0, "y": 0.0, "fixed": true},
                {"id": "a", "x": 10.0, "y": 0.0, "fixed": true},
                {"id": "b", "x": 1.0, "y": 9.0}
            ],
            "curves": [{"type": "arc", "id": "arc", "c": "c", "a": "a", "b": "b"}],
            "constraints": [{"type": "arc_length", "arc": "arc", "value": 5.0 * std::f64::consts::PI}]
        }));
        let sol = solve(&s).unwrap();
        assert_eq!(sol.status, Status::FullyConstrained);
        assert_at(&sol, "b", [0.0, 10.0]);

        // Distances to a line, between lines and to a circle keep their side.
        let s = sketch(json!({
            "points": [
                {"id": "a", "x": 0.0, "y": 0.0, "fixed": true},
                {"id": "b", "x": 10.0, "y": 0.0, "fixed": true},
                {"id": "p", "x": 4.0, "y": -2.0},
                {"id": "c", "x": 0.0, "y": 3.0}, {"id": "d", "x": 10.0, "y": 4.0},
                {"id": "o", "x": 30.0, "y": 0.0, "fixed": true},
                {"id": "q", "x": 36.0, "y": 1.0}
            ],
            "curves": [
                {"type": "line", "id": "l1", "a": "a", "b": "b"},
                {"type": "line", "id": "l2", "a": "c", "b": "d"},
                {"type": "circle", "id": "circ", "c": "o", "r": 5.0}
            ],
            "constraints": [
                {"type": "distance", "a": "p", "b": "l1", "value": 6},
                {"type": "parallel", "a": "l1", "b": "l2"},
                {"type": "distance", "a": "l1", "b": "l2", "value": 8},
                {"type": "radius", "curve": "circ", "value": 5},
                {"type": "distance", "a": "q", "b": "circ", "value": 2},
                {"type": "horizontal_points", "a": "o", "b": "q"}
            ]
        }));
        let sol = solve(&s).unwrap();
        assert!(sol.status != Status::Failed && sol.status != Status::Conflicting, "{:#?}", sol.messages);
        assert!(near(at(&sol, "p")[1], -6.0, 1e-9));
        assert!(near(at(&sol, "c")[1], 8.0, 1e-9) && near(at(&sol, "d")[1], 8.0, 1e-9));
        assert_at(&sol, "q", [37.0, 0.0]);
    }

    #[test]
    fn circles_tangent_outside_and_inside() {
        let make = |cx: f64| {
            sketch(json!({
                "points": [
                    {"id": "o1", "x": 0.0, "y": 0.0, "fixed": true},
                    {"id": "o2", "x": cx, "y": 0.0}
                ],
                "curves": [
                    {"type": "circle", "id": "big", "c": "o1", "r": 10.0},
                    {"type": "circle", "id": "small", "c": "o2", "r": 3.0}
                ],
                "constraints": [
                    {"type": "radius", "curve": "big", "value": 10},
                    {"type": "radius", "curve": "small", "value": 3},
                    {"type": "horizontal_points", "a": "o1", "b": "o2"},
                    {"type": "tangent", "a": "big", "b": "small"}
                ]
            }))
        };
        assert_at(&solve(&make(14.0)).unwrap(), "o2", [13.0, 0.0]);
        assert_at(&solve(&make(6.0)).unwrap(), "o2", [7.0, 0.0]);
    }

    #[test]
    fn conflicting_and_redundant_dimensions() {
        let base = [
            json!({"type": "fix", "point": "p1", "x": 0, "y": 0, "id": "f"}),
            json!({"type": "length", "line": "left", "value": 20, "id": "h"}),
            json!({"type": "distance", "a": "p1", "b": "p2", "value": 40, "id": "d1"}),
        ];
        let s = rectangle(with(with(sides(), &base).as_array().unwrap().clone(), &[json!({"type": "distance", "a": "p1", "b": "p2", "value": 50, "id": "d2"})]));
        let sol = solve(&s).unwrap();
        assert_eq!(sol.status, Status::Conflicting, "{:#?}", sol.messages);
        assert_eq!(sol.conflicts, vec!["d1", "d2"]);
        let text = sol.messages.join(" ");
        assert!(text.contains("`d2` (distance 50) conflicts with `d1` (distance 40)"), "{text}");
        assert!(near(dist(at(&sol, "p1"), at(&sol, "p2")), 45.0, 1e-6));

        // The same width given on the top edge as well: the sides that tie the edges together
        // are in the conflict too.
        let s = rectangle(with(with(sides(), &base).as_array().unwrap().clone(), &[json!({"type": "length", "line": "top", "value": 50, "id": "d2"})]));
        let sol = solve(&s).unwrap();
        assert_eq!(sol.status, Status::Conflicting, "{:#?}", sol.messages);
        assert!(sol.conflicts.contains(&"d1".to_string()) && sol.conflicts.contains(&"d2".to_string()), "{:?}", sol.conflicts);

        let s = rectangle(with(with(sides(), &base).as_array().unwrap().clone(), &[json!({"type": "distance", "a": "p1", "b": "p2", "value": 40, "id": "d2"})]));
        let sol = solve(&s).unwrap();
        assert_eq!(sol.status, Status::FullyConstrained, "{:#?}", sol.messages);
        assert_eq!(sol.dof, 0);
        assert_eq!(sol.redundant, vec!["d2"]);
        assert!(sol.conflicts.is_empty());
        assert_at(&sol, "p3", [40.0, 20.0]);
        assert!(sol.messages.iter().any(|m| m.contains("`d2` (distance 40) is redundant")), "{:#?}", sol.messages);

        // A dimension between two fixed points.
        let s = sketch(json!({
            "points": [
                {"id": "a", "x": 0.0, "y": 0.0, "fixed": true},
                {"id": "b", "x": 10.0, "y": 0.0, "fixed": true}
            ],
            "constraints": [{"type": "distance", "a": "a", "b": "b", "value": 12}]
        }));
        let sol = solve(&s).unwrap();
        assert_eq!(sol.status, Status::Conflicting);
        assert_eq!(sol.conflicts, vec!["constraint 1 (distance)"]);
    }

    #[test]
    fn dragging_a_corner() {
        let mut s = rectangle(Value::Array(sides()));
        s.points[0].fixed = true;
        let sol = solve_dragging(&s, "p3", [55.0, 30.0]).unwrap();
        assert_eq!(sol.status, Status::UnderConstrained, "{:#?}", sol.messages);
        assert_at(&sol, "p3", [55.0, 30.0]);
        assert_at(&sol, "p1", [0.7, -0.4]);
        let [p1, p2, p3, p4] = ["p1", "p2", "p3", "p4"].map(|p| at(&sol, p));
        assert!(near(p1[1], p2[1], 1e-10) && near(p3[1], p4[1], 1e-10));
        assert!(near(p1[0], p4[0], 1e-10) && near(p2[0], p3[0], 1e-10));

        // With the height dimensioned, the corner follows the mouse sideways only.
        let mut s = rectangle(with(sides(), &[json!({"type": "vertical_distance", "a": "p1", "b": "p4", "value": 20})]));
        s.points[0].fixed = true;
        let sol = solve_dragging(&s, "p3", [55.0, 30.0]).unwrap();
        let p3 = at(&sol, "p3");
        assert!(near(p3[0], 55.0, 1e-6) && near(p3[1], 19.6, 1e-9), "{p3:?}");
        assert!(sol.residual < 1e-10);

        assert!(solve_dragging(&s, "nope", [0.0, 0.0]).is_err());
        assert!(solve_dragging(&s, "top", [0.0, 0.0]).is_err());
    }

    #[test]
    fn four_bar_follows_its_crank() {
        let mut s = sketch(json!({
            "points": [
                {"id": "g1", "x": 0.0, "y": 0.0, "fixed": true},
                {"id": "g2", "x": 40.0, "y": 0.0, "fixed": true},
                {"id": "a", "x": 13.0, "y": 7.0},
                {"id": "b", "x": 35.0, "y": 28.0}
            ],
            "curves": [
                {"type": "line", "id": "ground", "a": "g1", "b": "g2"},
                {"type": "line", "id": "crank", "a": "g1", "b": "a"},
                {"type": "line", "id": "coupler", "a": "a", "b": "b"},
                {"type": "line", "id": "rocker", "a": "g2", "b": "b"}
            ],
            "constraints": [
                {"type": "length", "line": "crank", "value": 15},
                {"type": "length", "line": "coupler", "value": 45},
                {"type": "length", "line": "rocker", "value": 30},
                {"type": "angle", "a": "ground", "b": "crank", "value": 30, "id": "drive"}
            ]
        }));
        let branch = |sol: &Solution| {
            let (a, b, g2) = (at(sol, "a"), at(sol, "b"), at(sol, "g2"));
            ((g2[0] - a[0]) * (b[1] - a[1]) - (g2[1] - a[1]) * (b[0] - a[0])).signum()
        };
        let mut side = None;
        for step in 0..=24 {
            let deg = 30.0 + 15.0 * step as f64;
            if let Constraint::Angle { value, .. } = &mut s.constraints[3] {
                *value = deg;
            }
            let sol = solve(&s).unwrap();
            assert_eq!(sol.status, Status::FullyConstrained, "{deg}°: {:#?}", sol.messages);
            let t = deg.to_radians();
            assert_at(&sol, "a", [15.0 * t.cos(), 15.0 * t.sin()]);
            assert!(near(dist(at(&sol, "a"), at(&sol, "b")), 45.0, 1e-9));
            assert!(near(dist(at(&sol, "g2"), at(&sol, "b")), 30.0, 1e-9));
            let now = branch(&sol);
            assert_eq!(*side.get_or_insert(now), now, "the linkage flipped at {deg}°");
            for p in &mut s.points {
                [p.x, p.y] = sol.points[&p.id];
            }
        }
    }

    #[test]
    fn malformed_sketches_are_errors() {
        let s = sketch(json!({
            "points": [{"id": "a", "x": 0.0, "y": 0.0}],
            "constraints": [{"type": "coincident", "a": "a", "b": "ghost", "id": "c1"}]
        }));
        let e = solve(&s).unwrap_err();
        assert!(e.contains("`ghost`") && e.contains("`c1`"), "{e}");

        let s = sketch(json!({
            "points": [{"id": "a", "x": 0.0, "y": 0.0}, {"id": "b", "x": 1.0, "y": 0.0}],
            "curves": [{"type": "line", "id": "l", "a": "a", "b": "b"}],
            "constraints": [{"type": "radius", "curve": "l", "value": 3}]
        }));
        let e = solve(&s).unwrap_err();
        assert!(e.contains("circle or an arc") && e.contains("`l` is a line"), "{e}");

        let s = sketch(json!({
            "points": [{"id": "a", "x": 0.0, "y": 0.0}, {"id": "a", "x": 1.0, "y": 0.0}]
        }));
        assert!(solve(&s).unwrap_err().contains("more than one point"));

        let s = sketch(json!({
            "points": [{"id": "a", "x": 0.0, "y": 0.0}],
            "curves": [{"type": "line", "id": "l", "a": "a", "b": "zzz"}]
        }));
        assert!(solve(&s).unwrap_err().contains("`zzz`"));

        let s = sketch(json!({
            "points": [{"id": "a", "x": 0.0, "y": 0.0}, {"id": "b", "x": 1.0, "y": 0.0}],
            "constraints": [
                {"type": "horizontal_points", "a": "a", "b": "b", "id": "x"},
                {"type": "vertical_points", "a": "a", "b": "b", "id": "x"}
            ]
        }));
        assert!(solve(&s).unwrap_err().contains("more than one constraint"));

        let s = sketch(json!({
            "points": [{"id": "a", "x": 0.0, "y": 0.0}, {"id": "b", "x": 1.0, "y": 0.0}],
            "curves": [{"type": "line", "id": "l", "a": "a", "b": "b"}],
            "constraints": [{"type": "tangent", "a": "l", "b": "l"}]
        }));
        assert!(solve(&s).is_err());
    }

    #[test]
    fn sixty_points_solve_quickly() {
        let mut points = Vec::new();
        let mut curves = Vec::new();
        let mut constraints = Vec::new();
        for i in 0..15 {
            let ox = 50.0 * i as f64;
            let wob = |k: usize| ((i * 7 + k * 3) % 5) as f64 * 0.4 - 0.8;
            let corners = [(0.0, 0.0), (40.0, 0.0), (40.0, 20.0), (0.0, 20.0)];
            for (k, (x, y)) in corners.iter().enumerate() {
                points.push(json!({"id": format!("r{i}p{k}"), "x": ox + x + wob(k), "y": y + wob(k + 1)}));
            }
            for k in 0..4 {
                curves.push(json!({"type": "line", "id": format!("r{i}l{k}"), "a": format!("r{i}p{k}"), "b": format!("r{i}p{}", (k + 1) % 4)}));
            }
            constraints.push(json!({"type": "horizontal", "line": format!("r{i}l0")}));
            constraints.push(json!({"type": "horizontal", "line": format!("r{i}l2")}));
            constraints.push(json!({"type": "vertical", "line": format!("r{i}l1")}));
            constraints.push(json!({"type": "vertical", "line": format!("r{i}l3")}));
            constraints.push(json!({"type": "length", "line": format!("r{i}l0"), "value": 40}));
            constraints.push(json!({"type": "length", "line": format!("r{i}l1"), "value": 20}));
            if i == 0 {
                constraints.push(json!({"type": "fix", "point": "r0p0", "x": 0, "y": 0}));
            } else {
                let (a, b) = (format!("r{}p0", i - 1), format!("r{i}p0"));
                constraints.push(json!({"type": "horizontal_distance", "a": a, "b": b, "value": 50}));
                constraints.push(json!({"type": "vertical_distance", "a": a, "b": b, "value": 0}));
            }
        }
        let s = sketch(json!({"points": points, "curves": curves, "constraints": constraints}));
        assert_eq!(s.points.len(), 60);
        assert!(s.constraints.len() >= 80);
        let start = std::time::Instant::now();
        let sol = solve(&s).unwrap();
        let took = start.elapsed();
        assert_eq!(sol.status, Status::FullyConstrained, "{:#?}", sol.messages);
        assert_eq!(sol.dof, 0);
        for i in 0..15 {
            let ox = 50.0 * i as f64;
            assert_at(&sol, &format!("r{i}p2"), [ox + 40.0, 20.0]);
        }
        if !cfg!(debug_assertions) {
            assert!(took.as_millis() < 50, "took {took:?}");
        }
    }

    #[test]
    fn derivatives_match_finite_differences() {
        let s = sketch(json!({
            "points": [
                {"id": "a", "x": 0.3, "y": 0.1}, {"id": "b", "x": 10.2, "y": 1.3},
                {"id": "c", "x": 1.1, "y": 5.2}, {"id": "d", "x": 9.4, "y": 7.7},
                {"id": "o", "x": 20.0, "y": 3.0}, {"id": "p", "x": 26.0, "y": 4.5},
                {"id": "q", "x": 21.0, "y": 9.0}, {"id": "m", "x": 4.0, "y": 2.0},
                {"id": "o2", "x": 35.0, "y": 2.0}
            ],
            "curves": [
                {"type": "line", "id": "l1", "a": "a", "b": "b"},
                {"type": "line", "id": "l2", "a": "c", "b": "d"},
                {"type": "arc", "id": "arc", "c": "o", "a": "p", "b": "q"},
                {"type": "circle", "id": "circ", "c": "o2", "r": 4.0}
            ],
            "constraints": [
                {"type": "parallel", "a": "l1", "b": "l2"},
                {"type": "perpendicular", "a": "l1", "b": "l2"},
                {"type": "collinear", "a": "l1", "b": "l2"},
                {"type": "equal", "a": "l1", "b": "l2"},
                {"type": "equal", "a": "arc", "b": "circ"},
                {"type": "tangent", "a": "l2", "b": "circ"},
                {"type": "tangent", "a": "arc", "b": "circ"},
                {"type": "tangent", "a": "l1", "b": "arc"},
                {"type": "point_on_curve", "point": "m", "curve": "arc"},
                {"type": "point_on_curve", "point": "m", "curve": "l2"},
                {"type": "midpoint", "point": "m", "line": "l1"},
                {"type": "symmetric", "a": "c", "b": "d", "about": "l1"},
                {"type": "distance", "a": "m", "b": "l1", "value": 3},
                {"type": "distance", "a": "l1", "b": "l2", "value": 3},
                {"type": "distance", "a": "m", "b": "circ", "value": 3},
                {"type": "distance", "a": "l1", "b": "circ", "value": 3},
                {"type": "distance", "a": "arc", "b": "circ", "value": 3},
                {"type": "angle", "a": "l1", "b": "l2", "value": 40},
                {"type": "arc_length", "arc": "arc", "value": 9},
                {"type": "length", "line": "l2", "value": 9},
                {"type": "diameter", "curve": "circ", "value": 9}
            ]
        }));
        let sys = System::build(&s).unwrap();
        let mut eqs = sys.eqs.clone();
        // Two lines sharing an end, and two arcs sharing an end, for the end tangencies.
        eqs.push(Eqn { owner: Owner::Goal, kind: Eq::EndTangent { a: 0, b: 1, k: 2, p: 0 } });
        eqs.push(Eqn { owner: Owner::Goal, kind: Eq::EndTangentArcs { k: 2, l: 3, p: 5 } });
        eqs.push(Eqn { owner: Owner::Goal, kind: Eq::Goal { p: 3, axis: 1, target: 2.0, weight: 0.3 } });
        let x = sys.x0.clone();
        let n = x.len();
        let (_, j) = sys.evaluate(&eqs, &x, true);
        let h = 1e-6;
        for v in 0..n {
            let (mut up, mut down) = (x.clone(), x.clone());
            up[v] += h;
            down[v] -= h;
            let (fu, _) = sys.evaluate(&eqs, &up, false);
            let (fd, _) = sys.evaluate(&eqs, &down, false);
            for r in 0..eqs.len() {
                let numeric = (fu[r] - fd[r]) / (2.0 * h);
                let exact = j[r * n + v];
                assert!(
                    (numeric - exact).abs() <= 1e-6 * (1.0 + exact.abs()),
                    "row {r} ({:?}) unknown {v}: exact {exact}, numeric {numeric}",
                    eqs[r].kind
                );
            }
        }
    }

    #[test]
    fn json_round_trip_and_names() {
        let c: Constraint = serde_json::from_str(r#"{"type":"distance","a":"p1","b":"p2","value":20}"#).unwrap();
        assert_eq!(c.name(2), "constraint 3 (distance)");
        assert_eq!(c.label(2), "constraint 3 (distance 20)");
        let c: Constraint = serde_json::from_str(r#"{"type":"angle","a":"l1","b":"l2","value":12.5,"id":"ang"}"#).unwrap();
        assert_eq!(c.name(0), "ang");
        assert_eq!(c.label(0), "`ang` (angle 12.5°)");
        let c: Constraint = serde_json::from_str(r#"{"type":"fix","point":"p","x":3}"#).unwrap();
        assert_eq!(serde_json::to_string(&c).unwrap(), r#"{"type":"fix","point":"p","x":3.0}"#);
        let sol = solve(&rectangle(Value::Array(sides()))).unwrap();
        let text = serde_json::to_string(&sol).unwrap();
        assert!(text.contains(r#""status":"under_constrained""#));
        let back: Solution = serde_json::from_str(&text).unwrap();
        assert_eq!((back.status, back.dof, &back.free_points, &back.messages), (sol.status, sol.dof, &sol.free_points, &sol.messages));
        assert!(near(back.points["p3"][0], sol.points["p3"][0], 1e-12));
    }

    #[test]
    fn impossible_triangle_and_degenerate_geometry() {
        // Sides of 10, 10 and 50 cannot close.
        let s = sketch(json!({
            "points": [
                {"id": "a", "x": 0.0, "y": 0.0, "fixed": true},
                {"id": "b", "x": 30.0, "y": 0.0},
                {"id": "c", "x": 12.0, "y": 9.0}
            ],
            "curves": [
                {"type": "line", "id": "ab", "a": "a", "b": "b"},
                {"type": "line", "id": "bc", "a": "b", "b": "c"},
                {"type": "line", "id": "ca", "a": "c", "b": "a"}
            ],
            "constraints": [
                {"type": "horizontal", "line": "ab", "id": "h"},
                {"type": "length", "line": "ab", "value": 50, "id": "long"},
                {"type": "length", "line": "bc", "value": 10, "id": "s1"},
                {"type": "length", "line": "ca", "value": 10, "id": "s2"}
            ]
        }));
        let sol = solve(&s).unwrap();
        assert_eq!(sol.status, Status::Conflicting, "{:#?}", sol.messages);
        for id in ["long", "s1", "s2"] {
            assert!(sol.conflicts.contains(&id.to_string()), "{:?}", sol.conflicts);
        }

        // Points drawn on top of each other must not panic or produce NaN.
        let s = sketch(json!({
            "points": [
                {"id": "a", "x": 1.0, "y": 1.0}, {"id": "b", "x": 1.0, "y": 1.0},
                {"id": "c", "x": 1.0, "y": 1.0}, {"id": "d", "x": 1.0, "y": 1.0}
            ],
            "curves": [
                {"type": "line", "id": "l1", "a": "a", "b": "b"},
                {"type": "line", "id": "l2", "a": "c", "b": "d"},
                {"type": "arc", "id": "arc", "c": "a", "a": "c", "b": "d"}
            ],
            "constraints": [
                {"type": "parallel", "a": "l1", "b": "l2"},
                {"type": "angle", "a": "l1", "b": "l2", "value": 45},
                {"type": "tangent", "a": "l1", "b": "arc"},
                {"type": "arc_length", "arc": "arc", "value": 3}
            ]
        }));
        let sol = solve(&s).unwrap();
        assert!(sol.points.values().all(|p| p[0].is_finite() && p[1].is_finite()));
        assert!(solve_dragging(&s, "a", [5.0, 5.0]).is_ok());
    }

    #[test]
    fn empty_and_all_fixed_sketches() {
        let sol = solve(&Sketch::default()).unwrap();
        assert_eq!((sol.status, sol.dof), (Status::FullyConstrained, 0));
        let s = sketch(json!({
            "points": [{"id": "a", "x": 0.0, "y": 0.0, "fixed": true}, {"id": "b", "x": 5.0, "y": 0.0, "fixed": true}],
            "constraints": [{"type": "horizontal_points", "a": "a", "b": "b", "id": "hp"}]
        }));
        let sol = solve(&s).unwrap();
        assert_eq!(sol.status, Status::FullyConstrained);
        assert_eq!(sol.redundant, vec!["hp"]);
    }
}
