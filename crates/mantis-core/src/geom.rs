//! Integer-nanometre geometry.
//!
//! Stored coordinates are `i64` nanometres so geometry never drifts through
//! float round-trips. Distance maths runs in `f64` on top of those integers.
//! The board frame is Y-up with the origin at the outline's bottom-left.

use serde::{Deserialize, Serialize};

pub type Nm = i64;
pub const MM: Nm = 1_000_000;

pub fn mm(v: f64) -> Nm {
    (v * 1e6).round() as Nm
}

pub fn to_mm(v: Nm) -> f64 {
    v as f64 / 1e6
}

#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug, Default, Serialize, Deserialize, PartialOrd, Ord)]
pub struct Pt {
    pub x: Nm,
    pub y: Nm,
}

impl Pt {
    pub const fn new(x: Nm, y: Nm) -> Self {
        Pt { x, y }
    }
    pub fn mm(x: f64, y: f64) -> Self {
        Pt { x: mm(x), y: mm(y) }
    }
    pub fn f(self) -> [f64; 2] {
        [self.x as f64, self.y as f64]
    }
    pub fn add(self, o: Pt) -> Pt {
        Pt::new(self.x + o.x, self.y + o.y)
    }
    pub fn sub(self, o: Pt) -> Pt {
        Pt::new(self.x - o.x, self.y - o.y)
    }
    /// Rotate counter-clockwise by whole degrees. Multiples of 90 are exact.
    pub fn rot(self, deg: i32) -> Pt {
        match deg.rem_euclid(360) {
            0 => self,
            90 => Pt::new(-self.y, self.x),
            180 => Pt::new(-self.x, -self.y),
            270 => Pt::new(self.y, -self.x),
            d => {
                let (s, c) = (d as f64).to_radians().sin_cos();
                let (x, y) = (self.x as f64, self.y as f64);
                Pt::new((x * c - y * s).round() as Nm, (x * s + y * c).round() as Nm)
            }
        }
    }
    pub fn dist(self, o: Pt) -> f64 {
        let (dx, dy) = ((self.x - o.x) as f64, (self.y - o.y) as f64);
        (dx * dx + dy * dy).sqrt()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub min: Pt,
    pub max: Pt,
}

impl Rect {
    pub fn new(a: Pt, b: Pt) -> Self {
        Rect {
            min: Pt::new(a.x.min(b.x), a.y.min(b.y)),
            max: Pt::new(a.x.max(b.x), a.y.max(b.y)),
        }
    }
    pub fn w(&self) -> Nm {
        self.max.x - self.min.x
    }
    pub fn h(&self) -> Nm {
        self.max.y - self.min.y
    }
    pub fn center(&self) -> Pt {
        Pt::new((self.min.x + self.max.x) / 2, (self.min.y + self.max.y) / 2)
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        self.min.x < o.max.x && o.min.x < self.max.x && self.min.y < o.max.y && o.min.y < self.max.y
    }
    pub fn corners(&self) -> [Pt; 4] {
        [
            self.min,
            Pt::new(self.max.x, self.min.y),
            self.max,
            Pt::new(self.min.x, self.max.y),
        ]
    }
}

/// A convex polygon (1 point, a segment, or 3+ vertices) grown by radius `r`.
///
/// Every copper primitive is one of these: a round pad is a point plus `r`, a
/// track is a segment plus `r`, a rounded-rectangle pad is a shrunken
/// rectangle plus `r`. One exact distance routine then serves the router, DRC
/// and connectivity alike, so they cannot disagree about geometry.
#[derive(Clone, Debug)]
pub struct Shape {
    pub pts: Vec<[f64; 2]>,
    pub r: f64,
}

impl Shape {
    pub fn circle(c: Pt, r: Nm) -> Shape {
        Shape { pts: vec![c.f()], r: r as f64 }
    }

    pub fn capsule(a: Pt, b: Pt, r: Nm) -> Shape {
        if a == b {
            return Shape::circle(a, r);
        }
        Shape { pts: vec![a.f(), b.f()], r: r as f64 }
    }

    /// Rectangle `w` x `h` centred on `c`, rotated by `deg`, with corner radius `cr`.
    pub fn rect(c: Pt, w: Nm, h: Nm, deg: i32, cr: Nm) -> Shape {
        let cr = cr.min(w / 2).min(h / 2).max(0);
        let (hw, hh) = (w / 2 - cr, h / 2 - cr);
        if hw <= 0 && hh <= 0 {
            return Shape::circle(c, cr);
        }
        if hw <= 0 || hh <= 0 {
            let d = Pt::new(hw.max(0), hh.max(0)).rot(deg);
            return Shape::capsule(c.sub(d), c.add(d), cr);
        }
        let pts = [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)]
            .iter()
            .map(|&(x, y)| c.add(Pt::new(x, y).rot(deg)).f())
            .collect();
        Shape { pts, r: cr as f64 }
    }

    pub fn inflate(&self, d: f64) -> Shape {
        Shape { pts: self.pts.clone(), r: self.r + d }
    }

    /// Grow by `d` keeping square corners square (for solder-mask openings).
    pub fn grow(&self, d: f64) -> Shape {
        let n = self.pts.len();
        if n < 3 || self.r > 0.0 {
            return self.inflate(d);
        }
        let unit = |a: [f64; 2], b: [f64; 2]| {
            let (dx, dy) = (a[0] - b[0], a[1] - b[1]);
            let l = dx.hypot(dy).max(1e-9);
            [dx / l, dy / l]
        };
        let pts = (0..n)
            .map(|i| {
                let p = self.pts[i];
                let (e1, e2) = (unit(p, self.pts[(i + n - 1) % n]), unit(p, self.pts[(i + 1) % n]));
                [p[0] + d * (e1[0] + e2[0]), p[1] + d * (e1[1] + e2[1])]
            })
            .collect();
        Shape { pts, r: 0.0 }
    }

    pub fn bbox(&self) -> [f64; 4] {
        let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for p in &self.pts {
            b[0] = b[0].min(p[0] - self.r);
            b[1] = b[1].min(p[1] - self.r);
            b[2] = b[2].max(p[0] + self.r);
            b[3] = b[3].max(p[1] + self.r);
        }
        b
    }

    fn edges(&self) -> impl Iterator<Item = ([f64; 2], [f64; 2])> + '_ {
        let n = self.pts.len();
        let count = if n <= 2 { 1 } else { n };
        (0..count).map(move |i| (self.pts[i], self.pts[(i + 1) % n]))
    }

    fn core_contains(&self, p: [f64; 2]) -> bool {
        let n = self.pts.len();
        if n < 3 {
            return false;
        }
        let mut sign = 0.0f64;
        for (a, b) in self.edges() {
            let c = (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
            if c != 0.0 {
                if sign != 0.0 && c.signum() != sign {
                    return false;
                }
                sign = c.signum();
            }
        }
        true
    }

    /// Distance from the grown boundary to a point; negative when inside.
    pub fn dist_pt(&self, p: [f64; 2]) -> f64 {
        if self.core_contains(p) {
            return -self.r;
        }
        let d = self.edges().map(|(a, b)| pt_seg(p, a, b)).fold(f64::MAX, f64::min);
        d - self.r
    }

    pub fn contains(&self, p: [f64; 2]) -> bool {
        self.dist_pt(p) <= 0.0
    }

    /// Gap between two grown shapes. Zero or negative means they touch or overlap.
    pub fn dist(&self, o: &Shape) -> f64 {
        let (a, b) = (self.bbox(), o.bbox());
        // Cheap reject keeps the pairwise loops fast without a spatial index.
        let gap_x = (a[0] - b[2]).max(b[0] - a[2]);
        let gap_y = (a[1] - b[3]).max(b[1] - a[3]);
        if gap_x > 0.0 && gap_y > 0.0 && gap_x.hypot(gap_y) > 5e6 {
            return gap_x.hypot(gap_y);
        }
        if self.core_contains(o.pts[0]) || o.core_contains(self.pts[0]) {
            return -(self.r + o.r);
        }
        let mut d = f64::MAX;
        for (a0, a1) in self.edges() {
            for (b0, b1) in o.edges() {
                d = d.min(seg_seg(a0, a1, b0, b1));
            }
        }
        d - self.r - o.r
    }

    /// Closed outline of the grown shape, with arcs split into `arc_steps` per quarter turn.
    pub fn outline(&self, arc_steps: usize) -> Vec<[f64; 2]> {
        let n = self.pts.len();
        let steps = arc_steps.max(1);
        if self.r <= 0.0 {
            return self.pts.clone();
        }
        if n == 1 {
            let total = steps * 4;
            return (0..total)
                .map(|i| {
                    let a = i as f64 / total as f64 * std::f64::consts::TAU;
                    [self.pts[0][0] + self.r * a.cos(), self.pts[0][1] + self.r * a.sin()]
                })
                .collect();
        }
        // Walk the core counter-clockwise, sweeping an arc around each vertex.
        let mut core = self.pts.clone();
        if n >= 3 && signed_area(&core) < 0.0 {
            core.reverse();
        }
        let m = core.len();
        let mut out = Vec::new();
        for i in 0..m {
            let prev = core[(i + m - 1) % m];
            let cur = core[i];
            let next = core[(i + 1) % m];
            let a0 = (cur[1] - prev[1]).atan2(cur[0] - prev[0]) - std::f64::consts::FRAC_PI_2;
            let mut a1 = (next[1] - cur[1]).atan2(next[0] - cur[0]) - std::f64::consts::FRAC_PI_2;
            while a1 < a0 {
                a1 += std::f64::consts::TAU;
            }
            let sweep = a1 - a0;
            let k = ((sweep / std::f64::consts::FRAC_PI_2) * steps as f64).ceil().max(1.0) as usize;
            for j in 0..=k {
                let a = a0 + sweep * j as f64 / k as f64;
                out.push([cur[0] + self.r * a.cos(), cur[1] + self.r * a.sin()]);
            }
        }
        out
    }
}

pub fn signed_area(p: &[[f64; 2]]) -> f64 {
    let n = p.len();
    (0..n).map(|i| p[i][0] * p[(i + 1) % n][1] - p[(i + 1) % n][0] * p[i][1]).sum::<f64>() / 2.0
}

pub fn pt_seg(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 { 0.0 } else { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0) };
    (p[0] - a[0] - t * dx).hypot(p[1] - a[1] - t * dy)
}

fn cross(o: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

pub fn seg_seg(a0: [f64; 2], a1: [f64; 2], b0: [f64; 2], b1: [f64; 2]) -> f64 {
    let (d1, d2) = (cross(b0, b1, a0), cross(b0, b1, a1));
    let (d3, d4) = (cross(a0, a1, b0), cross(a0, a1, b1));
    if ((d1 > 0.0 && d2 < 0.0) || (d1 < 0.0 && d2 > 0.0)) && ((d3 > 0.0 && d4 < 0.0) || (d3 < 0.0 && d4 > 0.0)) {
        return 0.0;
    }
    pt_seg(a0, b0, b1).min(pt_seg(a1, b0, b1)).min(pt_seg(b0, a0, a1)).min(pt_seg(b1, a0, a1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_is_exact_on_quarter_turns() {
        let p = Pt::mm(1.0, 2.0);
        assert_eq!(p.rot(90), Pt::mm(-2.0, 1.0));
        assert_eq!(p.rot(90).rot(90).rot(90).rot(90), p);
    }

    #[test]
    fn capsule_gap() {
        let a = Shape::capsule(Pt::mm(0.0, 0.0), Pt::mm(10.0, 0.0), mm(0.1));
        let b = Shape::capsule(Pt::mm(0.0, 1.0), Pt::mm(10.0, 1.0), mm(0.1));
        assert!((a.dist(&b) - 0.8e6).abs() < 1.0);
    }

    #[test]
    fn rect_contains_and_overlap() {
        let r = Shape::rect(Pt::mm(0.0, 0.0), mm(2.0), mm(1.0), 0, 0);
        assert!(r.contains([0.9e6, 0.4e6]));
        assert!(!r.contains([1.1e6, 0.0]));
        let c = Shape::circle(Pt::mm(0.5, 0.0), mm(0.1));
        assert!(r.dist(&c) < 0.0);
        let far = Shape::circle(Pt::mm(2.0, 0.0), mm(0.25));
        assert!((r.dist(&far) - 0.75e6).abs() < 1.0);
    }

    #[test]
    fn rotated_rect_matches_axis_swap() {
        let a = Shape::rect(Pt::mm(0.0, 0.0), mm(2.0), mm(1.0), 90, 0);
        assert!(a.contains([0.4e6, 0.9e6]));
        assert!(!a.contains([0.9e6, 0.4e6]));
    }
}
