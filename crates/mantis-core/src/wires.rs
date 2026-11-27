//! Loose wires: battery leads, speaker wires, anything that runs from one
//! connector to another instead of through the board.
//!
//! A wire is stored as its two ends, its gauge and any points the user has
//! pulled it through. Its shape is not stored: it is found by relaxing a
//! rope under gravity, so it drapes over parts, lies on the board or the
//! case floor, and stays inside the enclosure.

use crate::board::{Board, Layer};
use crate::check::Severity;
use crate::geom::to_mm;
use crate::mech::{Assembly, Problem};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum WireEnd {
    /// A pin of a component, usually a connector.
    Pin { refdes: String, pin: String },
    /// An off-board item such as a battery or speaker.
    Item { name: String },
    /// A fixed point, millimetres, Z measured from the board's top face.
    Point { pos: [f64; 3] },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Wire {
    pub name: String,
    pub from: WireEnd,
    pub to: WireEnd,
    pub awg: u8,
    pub color: String,
    /// Cut length. `None` means just long enough, with a little slack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_mm: Option<f64>,
    /// Points the wire is held at, in order from `from` to `to`.
    #[serde(default)]
    pub waypoints: Vec<[f64; 3]>,
    pub why: String,
}

/// Outside diameter of insulated hook-up wire, millimetres.
pub fn diameter(awg: u8) -> f64 {
    match awg {
        0..=18 => 2.5,
        19..=20 => 2.1,
        21..=22 => 1.7,
        23..=24 => 1.5,
        25..=26 => 1.3,
        27..=28 => 1.0,
        _ => 0.8,
    }
}

pub fn color_rgb(name: &str) -> [u8; 3] {
    let n = name.to_lowercase();
    let has = |k: &str| n.contains(k);
    if has("red") {
        [206, 44, 40]
    } else if has("black") {
        [28, 28, 30]
    } else if has("white") {
        [236, 236, 232]
    } else if has("yellow") {
        [236, 200, 40]
    } else if has("green") {
        [40, 150, 76]
    } else if has("blue") {
        [40, 100, 206]
    } else if has("orange") {
        [236, 124, 30]
    } else if has("purple") || has("violet") {
        [128, 72, 190]
    } else if has("brown") {
        [124, 78, 44]
    } else {
        [140, 144, 150]
    }
}

/// A wire's solved shape.
#[derive(Clone, Debug)]
pub struct WirePath {
    pub name: String,
    pub pts: Vec<[f64; 3]>,
    pub radius: f64,
    pub length: f64,
    pub color: [u8; 3],
}

type Box3 = [f64; 6];

fn inside(p: [f64; 3], b: &Box3, grow: f64) -> bool {
    p[0] > b[0] - grow && p[0] < b[3] + grow && p[1] > b[1] - grow && p[1] < b[4] + grow && p[2] > b[2] - grow && p[2] < b[5] + grow
}

/// Move a point out of a box through its nearest face. Returns how deep it was.
fn push_out(p: &mut [f64; 3], b: &Box3, grow: f64) -> f64 {
    if !inside(*p, b, grow) {
        return 0.0;
    }
    let d = [p[0] - (b[0] - grow), (b[3] + grow) - p[0], p[1] - (b[1] - grow), (b[4] + grow) - p[1], p[2] - (b[2] - grow), (b[5] + grow) - p[2]];
    let k = (0..6).min_by(|a, c| d[*a].total_cmp(&d[*c])).unwrap();
    match k {
        0 => p[0] = b[0] - grow,
        1 => p[0] = b[3] + grow,
        2 => p[1] = b[1] - grow,
        3 => p[1] = b[4] + grow,
        4 => p[2] = b[2] - grow,
        _ => p[2] = b[5] + grow,
    }
    d[k]
}

fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

struct End {
    pos: [f64; 3],
    /// Label of the solid this end belongs to, which the wire may touch.
    owner: String,
}

fn resolve(board: &Board, end: &WireEnd, toward: Option<[f64; 2]>) -> Result<End, String> {
    let t = to_mm(board.stackup.thickness);
    match end {
        WireEnd::Point { pos } => Ok(End { pos: *pos, owner: String::new() }),
        WireEnd::Pin { refdes, pin } => {
            let c = board.comp(refdes).ok_or_else(|| format!("no component {refdes}"))?;
            let part = board.part_of(c).ok_or_else(|| format!("{refdes} has no part data"))?;
            let fp = board.footprint_of(c).ok_or_else(|| format!("{refdes} has no footprint"))?;
            let pad_name = part.pads_of(pin).first().map(|s| s.to_string()).ok_or_else(|| format!("{refdes} has no pin {pin}"))?;
            let pad = fp.pads.iter().find(|p| p.name == pad_name).ok_or_else(|| format!("{refdes} pin {pin} has no pad"))?;
            let p = c.xf().apply(pad.pos);
            // Wires leave a connector about half way up its body.
            let rise = (to_mm(part.body.size[2]) * 0.5).clamp(0.6, 3.0);
            let z = if c.side == Layer::Top { rise } else { -t - rise };
            Ok(End { pos: [to_mm(p.x), to_mm(p.y), z], owner: format!("c:{refdes}") })
        }
        WireEnd::Item { name } => {
            let m = board.mechanicals.iter().find(|m| &m.name == name).ok_or_else(|| format!("no off-board item {name}"))?;
            let r = m.rect();
            let (x0, y0, x1, y1) = (to_mm(r.min.x), to_mm(r.min.y), to_mm(r.max.x), to_mm(r.max.y));
            let mid = to_mm(m.gap) + to_mm(m.size[2]) / 2.0;
            let z = if m.side == Layer::Top { mid } else { -t - mid };
            // Leave from the edge that faces the other end.
            let aim = toward.unwrap_or([(x0 + x1) / 2.0, y0 - 1.0]);
            let (cx, cy) = (aim[0].clamp(x0, x1), aim[1].clamp(y0, y1));
            let edges = [(cx - x0, [x0, cy]), (x1 - cx, [x1, cy]), (cy - y0, [cx, y0]), (y1 - cy, [cx, y1])];
            let inside_item = aim[0] > x0 && aim[0] < x1 && aim[1] > y0 && aim[1] < y1;
            let xy = if inside_item { edges.iter().min_by(|a, b| a.0.total_cmp(&b.0)).unwrap().1 } else { [cx, cy] };
            Ok(End { pos: [xy[0], xy[1], z], owner: format!("m:{name}") })
        }
    }
}

fn xy_of(board: &Board, end: &WireEnd) -> Option<[f64; 2]> {
    resolve(board, end, None).ok().map(|e| [e.pos[0], e.pos[1]])
}

/// The space a wire may occupy: the inside of the case when there is one,
/// otherwise a generous box around the board.
fn region(board: &Board, cavity: Option<[f64; 6]>) -> Box3 {
    let t = to_mm(board.stackup.thickness);
    let (w, h) = (to_mm(board.outline.w), to_mm(board.outline.h));
    cavity.unwrap_or([-15.0, -15.0, -t - 25.0, w + 15.0, h + 15.0, 30.0])
}

/// Everything solid a wire must go round, tagged by what it is.
fn solids(board: &Board) -> Vec<(String, Box3)> {
    let t = to_mm(board.stackup.thickness);
    let (w, h) = (to_mm(board.outline.w), to_mm(board.outline.h));
    let mut out: Vec<(String, Box3)> = vec![("board".into(), [0.0, 0.0, -t, w, h, 0.0])];
    for c in &board.components {
        let (Some(part), Some(fp)) = (board.part_of(c), board.footprint_of(c)) else { continue };
        let b = c.xf().rect(&fp.body);
        let height = to_mm(part.body.size[2]);
        let (z0, z1) = if c.side == Layer::Top { (0.0, height) } else { (-t - height, -t) };
        out.push((format!("c:{}", c.refdes), [to_mm(b.min.x), to_mm(b.min.y), z0, to_mm(b.max.x), to_mm(b.max.y), z1]));
    }
    for m in &board.mechanicals {
        let r = m.rect();
        let (a, b) = (to_mm(m.gap), to_mm(m.gap + m.size[2]));
        let (z0, z1) = if m.side == Layer::Top { (a, b) } else { (-t - b, -t - a) };
        out.push((format!("m:{}", m.name), [to_mm(r.min.x), to_mm(r.min.y), z0, to_mm(r.max.x), to_mm(r.max.y), z1]));
    }
    out
}

/// Bring a point to somewhere a wire of this `radius` can actually be: inside
/// the case (or near the board) and outside every solid. Dragging a wire uses
/// this, so the held point can never be pulled through a wall or into a part.
pub fn reachable(board: &Board, cavity: Option<[f64; 6]>, p: [f64; 3], radius: f64) -> [f64; 3] {
    let r = region(board, cavity);
    let all = solids(board);
    let mut p = p;
    for _ in 0..4 {
        for k in 0..3 {
            p[k] = p[k].clamp(r[k] + radius, (r[k + 3] - radius).max(r[k] + radius));
        }
        for (_, b) in &all {
            push_out(&mut p, b, radius);
        }
    }
    for k in 0..3 {
        p[k] = p[k].clamp(r[k] + radius, (r[k + 3] - radius).max(r[k] + radius));
    }
    p
}

/// Solve every wire's shape. `assembly` supplies the enclosure the wires must stay inside.
pub fn solve(board: &Board, assembly: Option<&Assembly>) -> (Vec<WirePath>, Vec<Problem>) {
    solve_in(board, assembly.and_then(|a| a.cavity))
}

/// Solve every wire's shape inside a known cavity (`[x0, y0, z0, x1, y1, z1]`),
/// without rebuilding the enclosure. This is what runs while a wire is dragged.
pub fn solve_in(board: &Board, cavity: Option<[f64; 6]>) -> (Vec<WirePath>, Vec<Problem>) {
    let mut paths = Vec::new();
    let mut problems = Vec::new();
    if board.wires.is_empty() {
        return (paths, problems);
    }
    let t = to_mm(board.stackup.thickness);
    let (w, h) = (to_mm(board.outline.w), to_mm(board.outline.h));

    let solids = solids(board);

    for wire in &board.wires {
        let mut fail = |message: String| problems.push(Problem { severity: Severity::Error, check: "wire", subject: wire.name.clone(), message });
        let (a, b) = match (resolve(board, &wire.from, xy_of(board, &wire.to)), resolve(board, &wire.to, xy_of(board, &wire.from))) {
            (Ok(a), Ok(b)) => (a, b),
            (Err(e), _) | (_, Err(e)) => {
                fail(format!("Wire {}: {e}", wire.name));
                continue;
            }
        };
        let radius = diameter(wire.awg) / 2.0;

        // The route the wire is held along: its ends, the user's points, and
        // a detour round the board edge when the ends are on opposite faces.
        let mut anchors = vec![a.pos];
        // Held points are kept to places a wire can be, whatever was stored.
        anchors.extend(wire.waypoints.iter().take(8).map(|p| reachable(board, cavity, *p, radius)));
        if wire.waypoints.is_empty() && (a.pos[2] > -t / 2.0) != (b.pos[2] > -t / 2.0) {
            let mid = [(a.pos[0] + b.pos[0]) / 2.0, (a.pos[1] + b.pos[1]) / 2.0];
            let d = [mid[0], w - mid[0], mid[1], h - mid[1]];
            let k = (0..4).min_by(|x, y| d[*x].total_cmp(&d[*y])).unwrap();
            let out = radius + 0.6;
            let edge = match k {
                0 => [-out, mid[1]],
                1 => [w + out, mid[1]],
                2 => [mid[0], -out],
                _ => [mid[0], h + out],
            };
            anchors.push([edge[0], edge[1], -t / 2.0]);
        }
        anchors.push(b.pos);
        let route: f64 = anchors.windows(2).map(|s| dist(s[0], s[1])).sum();
        let length = match wire.length_mm {
            Some(l) if l + 0.01 < route => {
                fail(format!("Wire {} is cut to {l:.0} mm but its route is {route:.0} mm", wire.name));
                route
            }
            Some(l) => l,
            // A little slack: enough to plug in, not enough to bunch up.
            None => route * 1.05 + 1.5,
        };

        let own = |label: &str| !label.is_empty() && (label == a.owner || label == b.owner);
        // Lay particles along the route, then let the rope settle. Returns the
        // shape, how hard it was still being pushed at the end, and which points are held.
        let settle = |length: f64| -> (Vec<[f64; 3]>, f64, Vec<bool>) {
        // Lay particles along the route, then let the rope settle.
            let n = ((length / 1.5).ceil() as usize).clamp(12.max(anchors.len() * 4), 220);
            let seg = length / (n - 1) as f64;
            // Tightest bend: a radius of three wire diameters.
            let bend = (radius * 6.0).max(seg * 0.75);
            let min_chord = 2.0 * seg * (1.0 - (seg / (2.0 * bend)).powi(2)).max(0.0).sqrt();
            let mut pts: Vec<[f64; 3]> = Vec::with_capacity(n);
            let mut pinned: Vec<Option<[f64; 3]>> = vec![None; n];
            for i in 0..n {
                let mut s = route * i as f64 / (n - 1) as f64;
                let mut p = *anchors.last().unwrap();
                for leg in anchors.windows(2) {
                    let l = dist(leg[0], leg[1]);
                    if s <= l || l == 0.0 {
                        let f = if l == 0.0 { 0.0 } else { s / l };
                        p = [leg[0][0] + (leg[1][0] - leg[0][0]) * f, leg[0][1] + (leg[1][1] - leg[0][1]) * f, leg[0][2] + (leg[1][2] - leg[0][2]) * f];
                        // The wire is longer than its route, and starting it straight would
                        // leave the particles squeezed together, to spring apart as a
                        // sawtooth. So each stretch between held points starts as a smooth
                        // arch carrying its share of the spare length, bowed away from
                        // whichever face of the board it runs along.
                        let spare = (length - route).max(0.0) * l / route.max(1e-9);
                        let arch = (2.0 / std::f64::consts::PI) * (l * spare).sqrt();
                        let away = if (leg[0][2] + leg[1][2]) / 2.0 > -t / 2.0 { 1.0 } else { -1.0 };
                        p[2] += away * arch * (std::f64::consts::PI * f).sin();
                        break;
                    }
                    s -= l;
                }
                pts.push(p);
            }
            for (i, p) in pts.iter_mut().enumerate() {
                // Keep the starting shape where a wire can be. Otherwise the first
                // correction would be read as speed and fling the wire through things.
                if i > 0 && i < n - 1 {
                    if let Some(c) = cavity {
                        for k in 0..3 {
                            p[k] = p[k].clamp(c[k] + radius, (c[k + 3] - radius).max(c[k] + radius));
                        }
                    }
                    for (label, b) in &solids {
                        if !own(label) {
                            push_out(p, b, radius);
                        }
                    }
                }
            }
            // Each held point takes its own particle, in order along the wire.
            let mut along = 0.0;
            let mut last = 0usize;
            for (k, anchor) in anchors.iter().enumerate().skip(1).take(anchors.len().saturating_sub(2)) {
                along += dist(anchors[k - 1], *anchor);
                let ideal = ((along / route.max(1e-9)) * (n - 1) as f64).round() as usize;
                let room_after = (anchors.len() - 1 - k) * 2;
                let i = ideal.max(last + 2).min(n - 1 - room_after);
                pinned[i] = Some(*anchor);
                last = i;
            }
            pinned[0] = Some(a.pos);
            pinned[n - 1] = Some(b.pos);

            let mut prev = pts.clone();
            let mut pinch = 0.0f64;
            for step in 0..260 {
                // Verlet step with damping, gravity pulling toward the floor.
                for i in 0..n {
                    if pinned[i].is_some() {
                        continue;
                    }
                    // No point moves more than a fraction of the wire's thickness in one
                    // step, so nothing can jump through a thin part or the board.
                    let limit = radius * 0.5;
                    let v: [f64; 3] = std::array::from_fn(|k| ((pts[i][k] - prev[i][k]) * 0.86).clamp(-limit, limit));
                    prev[i] = pts[i];
                    pts[i] = [pts[i][0] + v[0], pts[i][1] + v[1], pts[i][2] + v[2] - 0.035];
                }
                pinch = 0.0;
                for sweep in 0..14 {
                    // Sweep alternately from each end, so neither end is favoured.
                    let forward = sweep % 2 == 0;
                    for j in 0..n - 1 {
                        let i = if forward { j } else { n - 2 - j };
                        let d = dist(pts[i], pts[i + 1]).max(1e-9);
                        let err = (d - seg) / d;
                        let (fa, fb) = match (pinned[i].is_some(), pinned[i + 1].is_some()) {
                            (true, true) => (0.0, 0.0),
                            (true, false) => (0.0, 1.0),
                            (false, true) => (1.0, 0.0),
                            _ => (0.5, 0.5),
                        };
                        for k in 0..3 {
                            let delta = (pts[i + 1][k] - pts[i][k]) * err;
                            pts[i][k] += delta * fa;
                            pts[i + 1][k] -= delta * fb;
                        }
                    }
                    // Stiffness. A wire cannot bend tighter than a few times its own
                    // thickness, so points two apart may not come closer than the
                    // chord of that bend. This is what stops kinks.
                    for j in 1..n - 1 {
                        let i = if forward { j } else { n - 1 - j };
                        let d = dist(pts[i - 1], pts[i + 1]).max(1e-9);
                        if d < min_chord {
                            let push = (min_chord - d) / d * 0.5;
                            let (fa, fb) = match (pinned[i - 1].is_some(), pinned[i + 1].is_some()) {
                                (true, true) => (0.0, 0.0),
                                (true, false) => (0.0, 2.0),
                                (false, true) => (2.0, 0.0),
                                _ => (1.0, 1.0),
                            };
                            for k in 0..3 {
                                let delta = (pts[i + 1][k] - pts[i - 1][k]) * push;
                                pts[i - 1][k] -= delta * fa;
                                pts[i + 1][k] += delta * fb;
                            }
                        }
                        // And a gentle pull toward the line between its neighbours, to even out the curve.
                        if pinned[i].is_none() {
                            for k in 0..3 {
                                pts[i][k] += ((pts[i - 1][k] + pts[i + 1][k]) / 2.0 - pts[i][k]) * 0.2;
                            }
                        }
                    }
                    for i in 0..n {
                        if let Some(p) = pinned[i] {
                            pts[i] = p;
                            continue;
                        }
                        for (label, b) in &solids {
                            if own(label) {
                                continue;
                            }
                            let depth = push_out(&mut pts[i], b, radius);
                            if step > 200 {
                                pinch = pinch.max(depth);
                            }
                        }
                        if let Some(c) = cavity {
                            for k in 0..3 {
                                pts[i][k] = pts[i][k].clamp(c[k] + radius, (c[k + 3] - radius).max(c[k] + radius));
                            }
                        }
                    }
                }
            }
            let held = pinned.iter().map(Option::is_some).collect();
            (pts, pinch, held)
        };
        // A wire with no stated length takes whatever it needs to get over what is in its way.
        let mut length = length;
        let (mut pts, mut pinch, mut held) = settle(length);
        if wire.length_mm.is_none() {
            for _ in 0..2 {
                let stuck = pinch > 0.8 || pts.iter().zip(&held).any(|(p, h)| !h && solids.iter().any(|(label, b)| !own(label) && inside(*p, b, radius - 0.35)));
                if !stuck {
                    break;
                }
                length *= 1.2;
                (pts, pinch, held) = settle(length);
            }
        }
        // After settling, anything still buried means there is no room for the wire.
        let buried = pts.iter().zip(&held).any(|(p, h)| !h && solids.iter().any(|(label, b)| !own(label) && inside(*p, b, radius - 0.35)));
        if buried || pinch > 0.8 {
            problems.push(Problem { severity: Severity::Error, check: "wire-pinched", subject: wire.name.clone(), message: if wire.length_mm.is_some() { format!("Wire {} is too short to get past what lies between its ends. Lengthen it or leave the length out.", wire.name) } else { format!("Wire {} has no room along its route: it is squeezed against a part, the board or the case. Move an end, add a waypoint, or give it more space.", wire.name) } });
        }
        // A wire cannot pass through the board.
        let crosses = pts.windows(2).any(|s| {
            let (lo, hi) = (s[0][2].min(s[1][2]), s[0][2].max(s[1][2]));
            let m = [(s[0][0] + s[1][0]) / 2.0, (s[0][1] + s[1][1]) / 2.0];
            lo < -t + 0.05 && hi > -0.05 && m[0] > 0.3 && m[0] < w - 0.3 && m[1] > 0.3 && m[1] < h - 0.3
        });
        if crosses {
            problems.push(Problem { severity: Severity::Error, check: "wire-through-board", subject: wire.name.clone(), message: format!("Wire {} would have to pass through the board. Put both ends on the same side, or route it round the edge with a waypoint.", wire.name) });
        }
        let solved: f64 = pts.windows(2).map(|s| dist(s[0], s[1])).sum();
        paths.push(WirePath { name: wire.name.clone(), pts, radius, length: solved.max(length), color: color_rgb(&wire.color) });
    }
    (paths, problems)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::{MechKind, Mechanical};
    use crate::geom::{Pt, mm};

    fn board() -> Board {
        let mut b = crate::blocks::demo_board(&crate::parts::Library::builtin()).unwrap();
        b.mechanicals.push(Mechanical { name: "Battery".into(), kind: MechKind::Battery, pos: Pt::mm(17.0, 25.0), rot: 0, size: [mm(20.0), mm(12.0), mm(5.0)], side: Layer::Bottom, gap: mm(0.5), attached_to: None, part: String::new(), why: String::new() });
        b
    }

    fn wire(from: WireEnd, to: WireEnd) -> Wire {
        Wire { name: "W1".into(), from, to, awg: 26, color: "red".into(), length_mm: None, waypoints: vec![], why: String::new() }
    }

    #[test]
    fn a_wire_drapes_over_the_parts_between_its_ends() {
        let mut b = board();
        // From the left header across the module to the right header, on top.
        b.wires.push(wire(WireEnd::Pin { refdes: "J2".into(), pin: "3".into() }, WireEnd::Pin { refdes: "J3".into(), pin: "3".into() }));
        let (paths, problems) = solve(&b, None);
        assert!(problems.is_empty(), "{problems:?}");
        let p = &paths[0];
        // It never sinks into the board or the module (3.2 mm tall, x 8..26 at this height).
        for q in &p.pts {
            assert!(q[2] >= p.radius - 0.4, "below the board at {q:?}");
            if q[0] > 9.0 && q[0] < 25.0 {
                assert!(q[2] >= 3.2 + p.radius - 0.45, "inside the module at {q:?}");
            }
        }
        assert!(p.length > 30.0);
    }

    #[test]
    fn opposite_faces_route_round_the_edge_or_are_reported() {
        let mut b = board();
        b.wires.push(wire(WireEnd::Item { name: "Battery".into() }, WireEnd::Pin { refdes: "J2".into(), pin: "1".into() }));
        let (paths, problems) = solve(&b, None);
        assert_eq!(paths.len(), 1);
        assert!(!problems.iter().any(|p| p.check == "wire-through-board"), "{problems:?}");
        // Somewhere it passes outside the board outline to get from one face to the other.
        assert!(paths[0].pts.iter().any(|q| q[0] < 0.0 || q[1] < 0.0 || q[0] > 34.0 || q[1] > 50.0));
    }

    /// The sharpest turn along a path, in degrees.
    fn sharpest_turn(pts: &[[f64; 3]]) -> f64 {
        pts.windows(3)
            .map(|w| {
                let (a, b) = ([w[1][0] - w[0][0], w[1][1] - w[0][1], w[1][2] - w[0][2]], [w[2][0] - w[1][0], w[2][1] - w[1][1], w[2][2] - w[1][2]]);
                let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
                let (la, lb) = (dist(w[0], w[1]), dist(w[1], w[2]));
                (dot / (la * lb).max(1e-12)).clamp(-1.0, 1.0).acos().to_degrees()
            })
            .fold(0.0, f64::max)
    }

    /// Places where the wire bends sharply one way and then sharply back: a sawtooth.
    fn reversals(pts: &[[f64; 3]]) -> usize {
        let bend = |w: &[[f64; 3]]| {
            let (a, b) = ([w[1][0] - w[0][0], w[1][1] - w[0][1], w[1][2] - w[0][2]], [w[2][0] - w[1][0], w[2][1] - w[1][1], w[2][2] - w[1][2]]);
            ([a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]], sharpest_turn(w))
        };
        pts.windows(4)
            .filter(|w| {
                let ((c1, t1), (c2, t2)) = (bend(&w[0..3]), bend(&w[1..4]));
                t1 > 15.0 && t2 > 15.0 && c1[0] * c2[0] + c1[1] * c2[1] + c1[2] * c2[2] < 0.0
            })
            .count()
    }

    #[test]
    fn slack_wires_curve_smoothly_instead_of_kinking() {
        // Short leads with plenty of spare length are where a rope solver buckles.
        for (span, length) in [(15.0, None), (15.0, Some(24.0)), (40.0, Some(52.0)), (8.0, Some(13.0))] {
            let mut b = Board::new("t", 60.0, 40.0);
            let mut w = wire(WireEnd::Point { pos: [10.0, 20.0, 6.0] }, WireEnd::Point { pos: [10.0 + span, 20.0, 6.0] });
            w.length_mm = length;
            b.wires.push(w);
            let (paths, problems) = solve(&b, None);
            assert!(problems.is_empty(), "{problems:?}");
            let pts = &paths[0].pts;
            let turn = sharpest_turn(pts);
            // The tightest allowed bend is about 22 degrees a step; landing on a surface adds a little.
            assert!(turn < 40.0, "span {span} length {length:?}: a {turn:.0} degree kink");
            assert_eq!(reversals(pts), 0, "span {span} length {length:?}: the wire zigzags");
        }
    }

    #[test]
    fn a_dragged_wire_stays_smooth() {
        let mut b = Board::new("t", 60.0, 40.0);
        let mut w = wire(WireEnd::Point { pos: [10.0, 20.0, 5.0] }, WireEnd::Point { pos: [30.0, 20.0, 5.0] });
        // Pulled well off to one side, as a user would by dragging.
        w.waypoints = vec![[20.0, 32.0, 5.0]];
        b.wires.push(w);
        let (paths, _) = solve(&b, None);
        let pts = &paths[0].pts;
        // Away from the held point itself, the wire must not kink.
        let held = pts.iter().position(|p| (p[0] - 20.0).abs() < 1e-6 && (p[1] - 32.0).abs() < 1e-6).unwrap();
        let turn = sharpest_turn(&pts[..held.saturating_sub(1).max(3)]).max(sharpest_turn(&pts[(held + 2).min(pts.len() - 3)..]));
        assert!(turn < 40.0, "a {turn:.0} degree kink beside the held point");
        assert_eq!(reversals(pts), 0, "the dragged wire zigzags");
    }

    #[test]
    fn a_point_dragged_far_away_does_not_scramble_the_wire() {
        use crate::board::{MountHole, ScrewHead};
        use crate::mech::{CaseStyle, EnclosureSpec, Fabrication, Process};
        let mut b = board();
        for (i, (x, y)) in [(3.5, 3.5), (30.5, 3.5), (3.5, 15.0), (30.5, 12.0)].iter().enumerate() {
            b.mount_holes.push(MountHole { name: format!("H{}", i + 1), pos: Pt::mm(*x, *y), thread: "M2.5".into(), head: ScrewHead::None, length: mm(6.0), side: Layer::Top });
        }
        let fab = Fabrication { process: Process::Print3d, material: "PETG".into(), color: "black".into() };
        b.enclosure = Some(EnclosureSpec { style: CaseStyle::Shell, wall: mm(2.0), floor: mm(2.0), lid: mm(3.0), clearance: mm(0.5), standoff: mm(8.0), headroom: mm(1.0), lid_head: ScrewHead::Pan, bottom: fab.clone(), top: fab, window_inset: mm(1.5), auto_openings: true, openings: vec![], lid_holes: vec![], why: String::new() });
        let asm = crate::mech::build(&b).unwrap();
        let cavity = asm.cavity.unwrap();
        // Under the board, from the battery to a point near the far end, with the
        // user having flung a held point half a metre outside the case.
        let mut w = wire(WireEnd::Item { name: "Battery".into() }, WireEnd::Point { pos: [6.0, 44.0, -5.0] });
        w.waypoints = vec![[400.0, -300.0, -4.0]];
        b.wires.push(w);
        let (paths, _) = solve(&b, Some(&asm));
        let p = &paths[0];
        // The whole wire stays in the case, and is no longer than a route across it could need.
        for q in &p.pts {
            for k in 0..3 {
                assert!(q[k] >= cavity[k] - 1e-6 && q[k] <= cavity[k + 3] + 1e-6, "{q:?} is outside the case");
            }
        }
        if std::env::var_os("WIRE_DEBUG").is_some() {
            for (i, q) in p.pts.iter().enumerate() {
                let turn = if i > 0 && i + 1 < p.pts.len() { sharpest_turn(&p.pts[i - 1..=i + 1]) } else { 0.0 };
                eprintln!("{i:3} {:7.2} {:7.2} {:7.2}  turn {turn:5.1}", q[0], q[1], q[2]);
            }
            eprintln!("cavity {cavity:?} length {:.1}", p.length);
        }
        assert!(p.length < 160.0, "the wire grew to {:.0} mm", p.length);
        assert_eq!(reversals(&p.pts), 0, "the wire zigzags");
        // And the stored point maps to somewhere inside the case.
        let held = reachable(&b, Some(cavity), [400.0, -300.0, -4.0], p.radius);
        assert!(held[0] <= cavity[3] && held[1] >= cavity[1]);
    }

    #[test]
    fn several_held_points_are_visited_in_order() {
        let mut b = Board::new("t", 80.0, 40.0);
        let mut w = wire(WireEnd::Point { pos: [5.0, 20.0, 4.0] }, WireEnd::Point { pos: [75.0, 20.0, 4.0] });
        // Two of them very close together, which used to collide on one particle.
        w.waypoints = vec![[20.0, 30.0, 4.0], [21.0, 30.5, 4.0], [50.0, 10.0, 4.0]];
        b.wires.push(w);
        let (paths, _) = solve(&b, None);
        let pts = &paths[0].pts;
        let at = |p: [f64; 3]| pts.iter().position(|q| dist(*q, p) < 1e-6);
        let order: Vec<usize> = [[20.0, 30.0, 4.0], [21.0, 30.5, 4.0], [50.0, 10.0, 4.0]].iter().map(|p| at(*p).expect("held point is on the wire")).collect();
        assert!(order[0] < order[1] && order[1] < order[2], "{order:?}");
    }

    #[test]
    fn a_missing_end_is_an_error_not_a_crash() {
        let mut b = board();
        b.wires.push(wire(WireEnd::Item { name: "Speaker".into() }, WireEnd::Point { pos: [1.0, 1.0, 5.0] }));
        let (paths, problems) = solve(&b, None);
        assert!(paths.is_empty());
        assert!(problems[0].message.contains("Speaker"));
    }

    #[test]
    fn a_wire_cut_too_short_is_reported() {
        let mut b = board();
        let mut w = wire(WireEnd::Point { pos: [2.0, 2.0, 6.0] }, WireEnd::Point { pos: [30.0, 2.0, 6.0] });
        w.length_mm = Some(10.0);
        b.wires.push(w);
        assert!(solve(&b, None).1.iter().any(|p| p.message.contains("cut to 10")));
    }
}
