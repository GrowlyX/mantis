//! Two-layer grid autorouter.
//!
//! A maze router on a 0.1 mm grid. It is deliberately simple: the checks in
//! `check.rs` are the judge of whether its output is manufacturable, so the
//! router only has to be conservative, not clever.

use crate::board::{Board, Layer, NetKind, Track, Via};
use crate::footprint::PadKind;
use crate::geom::{Nm, Pt, Shape, mm};
use serde::Serialize;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

const GRID: Nm = 100_000;
/// Diagonal steps pass between grid nodes, so keep a little extra air.
const MARGIN: Nm = 30_000;
const HOLE_CLEARANCE: Nm = 250_000;
const STEP: u32 = 10;
const DIAG: u32 = 14;
const VIA_COST: u32 = 250;
const CONFLICT: u16 = u16::MAX;

#[derive(Clone, Debug, Default, Serialize)]
pub struct RouteReport {
    pub nets_routed: usize,
    pub nets_failed: Vec<String>,
    pub tracks: usize,
    pub vias: usize,
    pub length_mm: f64,
    pub passes: usize,
}

struct Grid {
    nx: usize,
    ny: usize,
    /// `own[class][layer][node]`: 0 free, net id + 1, or `CONFLICT`.
    own: Vec<[Vec<u16>; 2]>,
    /// Half-width a centre line needs in each class.
    half: Vec<Nm>,
    no_via: Vec<bool>,
    clearance: Nm,
}

impl Grid {
    fn node(&self, x: usize, y: usize) -> usize {
        y * self.nx + x
    }

    fn pt(&self, n: usize) -> Pt {
        Pt::new((n % self.nx) as Nm * GRID, (n / self.nx) as Nm * GRID)
    }

    fn nodes_near(&self, s: &Shape, grow: f64) -> impl Iterator<Item = (usize, f64)> + '_ {
        let b = s.bbox();
        let g = GRID as f64;
        let x0 = (((b[0] - grow) / g).ceil().max(0.0)) as usize;
        let y0 = (((b[1] - grow) / g).ceil().max(0.0)) as usize;
        let x1 = (((b[2] + grow) / g).floor().min((self.nx - 1) as f64)).max(-1.0) as isize;
        let y1 = (((b[3] + grow) / g).floor().min((self.ny - 1) as f64)).max(-1.0) as isize;
        let s = s.clone();
        (y0 as isize..=y1).flat_map(move |y| (x0 as isize..=x1).map(move |x| (x as usize, y as usize))).filter_map(move |(x, y)| {
            let d = s.dist_pt([x as f64 * g, y as f64 * g]);
            (d <= grow).then_some((y * self.nx + x, d))
        })
    }

    /// Reserve the space around a copper shape for `net` (or for nobody, when `net` is 0).
    fn mark(&mut self, s: &Shape, layer: Layer, net: u16, extra: Nm) {
        for k in 0..self.half.len() {
            let grow = (self.half[k] + self.clearance + MARGIN + extra) as f64;
            let hits: Vec<usize> = self.nodes_near(s, grow).map(|(n, _)| n).collect();
            let grid = &mut self.own[k][layer.index()];
            for n in hits {
                grid[n] = if net == 0 || (grid[n] != 0 && grid[n] != net) { CONFLICT } else { net };
            }
        }
    }

    fn free(&self, k: usize, layer: usize, n: usize, net: u16) -> bool {
        let o = self.own[k][layer][n];
        o == 0 || o == net
    }
}

struct Terminal {
    /// Grid nodes inside the pad, as `layer * nodes + node`.
    nodes: Vec<usize>,
    center: Pt,
}

pub fn autoroute(board: &mut Board) -> RouteReport {
    board.clear_routing();
    let mut order = net_order(board);
    let mut best: Option<(Vec<Track>, Vec<Via>, Vec<String>)> = None;
    let mut passes = 0;
    for _ in 0..6 {
        passes += 1;
        let (tracks, vias, failed) = route_all(board, &order);
        let better = best.as_ref().is_none_or(|b| failed.len() < b.2.len());
        let done = failed.is_empty();
        if better {
            best = Some((tracks, vias, failed.clone()));
        }
        if done {
            break;
        }
        // Give the nets that lost out first pick next time.
        let mut next: Vec<String> = failed.clone();
        next.extend(order.iter().filter(|n| !failed.contains(n)).cloned());
        if next == order {
            break;
        }
        order = next;
    }
    let (tracks, vias, failed) = best.unwrap_or_default();
    let length: f64 = tracks.iter().map(|t| t.a.dist(t.b)).sum();
    let routable = order.len();
    board.tracks = tracks;
    board.vias = vias;
    RouteReport {
        nets_routed: routable - failed.len(),
        nets_failed: failed,
        tracks: board.tracks.len(),
        vias: board.vias.len(),
        length_mm: length / 1e6,
        passes,
    }
}

/// Re-route only the named nets, leaving every other track where it is. Used
/// after a part is moved by hand, so the rest of the layout is not disturbed.
pub fn route_nets(board: &mut Board, nets: &[String]) -> RouteReport {
    board.tracks.retain(|t| !nets.contains(&t.net));
    board.vias.retain(|v| !nets.contains(&v.net));
    let order: Vec<String> = net_order(board).into_iter().filter(|n| nets.contains(n)).collect();
    let (tracks, vias, failed) = route_all(board, &order);
    let length: f64 = tracks.iter().map(|t| t.a.dist(t.b)).sum();
    let report = RouteReport { nets_routed: order.len() - failed.len(), nets_failed: failed, tracks: tracks.len(), vias: vias.len(), length_mm: length / 1e6, passes: 1 };
    board.tracks.extend(tracks);
    board.vias.extend(vias);
    report
}

/// The nets that need routing again after component `ci` changed: its own,
/// plus any whose copper now comes too close to its pads.
pub fn nets_disturbed_by(board: &Board, ci: usize) -> Vec<String> {
    let Some(c) = board.components.get(ci) else { return vec![] };
    let mut nets: Vec<String> = c.pins.values().cloned().collect();
    if let Some(fp) = board.footprint_of(c) {
        let xf = c.xf();
        let limit = board.rules.clearance as f64;
        for pad in fp.pads.iter().filter(|p| p.has_copper()) {
            let shape = pad.shape(&xf);
            let own = c.pins.get(&pad.name);
            for t in board.tracks.iter().filter(|t| Some(&t.net) != own) {
                if (pad.kind == PadKind::Tht || t.layer == c.side) && shape.dist(&t.shape()) < limit {
                    nets.push(t.net.clone());
                }
            }
            for v in board.vias.iter().filter(|v| Some(&v.net) != own) {
                if shape.dist(&Shape::circle(v.pos, v.dia / 2)) < limit {
                    nets.push(v.net.clone());
                }
            }
        }
    }
    nets.sort();
    nets.dedup();
    nets
}

/// Short signal nets first, then supply rails, ground last (it has the most freedom).
fn net_order(board: &Board) -> Vec<String> {
    let mut nets: Vec<(u8, i64, String)> = Vec::new();
    for (name, net) in &board.nets {
        let pads = board.net_pads(name);
        if pads.len() < 2 {
            continue;
        }
        let pts: Vec<Pt> = pads.iter().filter_map(|&(c, p)| board.pad(c, p).map(|(comp, pad)| comp.xf().apply(pad.pos))).collect();
        let (xs, ys) = (pts.iter().map(|p| p.x), pts.iter().map(|p| p.y));
        let span = xs.clone().max().unwrap() - xs.min().unwrap() + ys.clone().max().unwrap() - ys.min().unwrap();
        let rank = match net.kind {
            NetKind::Signal => 0,
            NetKind::Power => 1,
            NetKind::Ground => 2,
        };
        nets.push((rank, span, name.clone()));
    }
    nets.sort();
    nets.into_iter().map(|n| n.2).collect()
}

fn route_all(board: &Board, order: &[String]) -> (Vec<Track>, Vec<Via>, Vec<String>) {
    let r = board.rules;
    let nx = (board.outline.w / GRID) as usize + 1;
    let ny = (board.outline.h / GRID) as usize + 1;
    let half = vec![r.track_signal / 2, r.track_power / 2, r.via_dia / 2];
    let mut g = Grid {
        nx,
        ny,
        own: half.iter().map(|_| [vec![0u16; nx * ny], vec![0u16; nx * ny]]).collect(),
        half,
        no_via: vec![false; nx * ny],
        clearance: r.clearance,
    };
    let ids: HashMap<&str, u16> = board.nets.keys().enumerate().map(|(i, n)| (n.as_str(), i as u16 + 1)).collect();

    // Board edge and keep-outs are off limits to everyone.
    let keepouts = board.keepouts();
    for k in 0..g.half.len() {
        let need = (r.edge_clearance + g.half[k]) as f64;
        for n in 0..nx * ny {
            let p = g.pt(n);
            let blocked = edge_depth(board, p) < need
                || keepouts.iter().any(|(_, kr)| {
                    let h = g.half[k];
                    p.x > kr.min.x - h && p.x < kr.max.x + h && p.y > kr.min.y - h && p.y < kr.max.y + h
                });
            if blocked {
                g.own[k][0][n] = CONFLICT;
                g.own[k][1][n] = CONFLICT;
            }
        }
    }
    for c in board.copper() {
        let id = c.net.as_deref().and_then(|n| ids.get(n).copied()).unwrap_or(0);
        g.mark(&c.shape, c.layer, id, 0);
    }
    for h in board.holes().iter().filter(|h| !h.plated) {
        for layer in [Layer::Top, Layer::Bottom] {
            g.mark(&h.shape, layer, 0, HOLE_CLEARANCE - r.clearance);
        }
    }
    // Keep copper out from under screw heads on both sides.
    for m in &board.mount_holes {
        if let Some(spec) = m.spec() {
            for layer in [Layer::Top, Layer::Bottom] {
                g.mark(&Shape::circle(m.pos, spec.head_dia.max(spec.hole) / 2), layer, 0, mm(0.1));
            }
        }
    }
    // No vias in surface-mount pads: solder wicks down the hole during assembly.
    for comp in &board.components {
        let Some(fp) = board.footprint_of(comp) else { continue };
        for pad in fp.pads.iter().filter(|p| p.kind == PadKind::Smd) {
            let hits: Vec<usize> = g.nodes_near(&pad.shape(&comp.xf()), (r.via_drill / 2 + mm(0.1)) as f64).map(|(n, _)| n).collect();
            for n in hits {
                g.no_via[n] = true;
            }
        }
    }

    let mut tracks = Vec::new();
    let mut vias = Vec::new();
    let mut failed = Vec::new();
    for name in order {
        let id = ids[name.as_str()];
        let wide = board.nets[name].kind != NetKind::Signal;
        let mut ok = false;
        // A rail that cannot be routed wide is better routed thin than not at all.
        for class in if wide { vec![1usize, 0] } else { vec![0usize] } {
            if let Some((t, v)) = route_net(board, &g, name, id, class) {
                for tr in &t {
                    g.mark(&tr.shape(), tr.layer, id, 0);
                }
                for via in &v {
                    for layer in [Layer::Top, Layer::Bottom] {
                        g.mark(&Shape::circle(via.pos, via.dia / 2), layer, id, 0);
                    }
                }
                tracks.extend(t);
                vias.extend(v);
                ok = true;
                break;
            }
        }
        if !ok {
            failed.push(name.clone());
        }
    }
    (tracks, vias, failed)
}

/// Distance from `p` to the board edge, measured inward. Negative outside.
pub fn edge_depth(board: &Board, p: Pt) -> f64 {
    let o = board.outline;
    let (x, y) = (p.x as f64, p.y as f64);
    let (w, h, r) = (o.w as f64, o.h as f64, o.r as f64);
    let cx = if x < r { Some(r) } else if x > w - r { Some(w - r) } else { None };
    let cy = if y < r { Some(r) } else if y > h - r { Some(h - r) } else { None };
    match (cx, cy) {
        (Some(cx), Some(cy)) => r - (x - cx).hypot(y - cy),
        _ => x.min(w - x).min(y).min(h - y),
    }
}

fn route_net(board: &Board, g: &Grid, name: &str, id: u16, class: usize) -> Option<(Vec<Track>, Vec<Via>)> {
    let plane = g.nx * g.ny;
    let width = g.half[class] * 2;
    let r = board.rules;
    let via_class = g.half.len() - 1;

    let mut terms: Vec<Terminal> = Vec::new();
    for (ci, pi) in board.net_pads(name) {
        let (comp, pad) = board.pad(ci, pi)?;
        let shape = pad.shape(&comp.xf());
        let center = comp.xf().apply(pad.pos);
        let layers: &[usize] = if pad.kind == PadKind::Tht { &[0, 1] } else { &[comp.side.index()] };
        let mut nodes = Vec::new();
        for &l in layers {
            let mut inside: Vec<(usize, f64)> = g.nodes_near(&shape, 0.0).filter(|&(n, _)| g.free(class, l, n, id)).collect();
            if inside.is_empty() {
                // Tiny or off-grid pad: fall back to the closest usable node.
                inside = g.nodes_near(&shape, GRID as f64).filter(|&(n, _)| g.free(class, l, n, id)).collect();
                inside.sort_by(|a, b| a.1.total_cmp(&b.1));
                inside.truncate(1);
            }
            nodes.extend(inside.into_iter().map(|(n, _)| l * plane + n));
        }
        if nodes.is_empty() {
            return None;
        }
        terms.push(Terminal { nodes, center });
    }
    if terms.len() < 2 {
        return Some((vec![], vec![]));
    }

    // Grow one tree: start from the first pad, repeatedly reach the nearest pad not yet joined.
    let mut in_tree = vec![false; plane * 2];
    let mut pad_at: HashMap<usize, Pt> = HashMap::new();
    let mut target_of: HashMap<usize, usize> = HashMap::new();
    for (ti, t) in terms.iter().enumerate() {
        for &n in &t.nodes {
            pad_at.insert(n, t.center);
            if ti > 0 {
                target_of.entry(n).or_insert(ti);
            }
        }
    }
    for &n in &terms[0].nodes {
        in_tree[n] = true;
    }
    let mut joined = vec![false; terms.len()];
    joined[0] = true;
    let mut tracks = Vec::new();
    let mut vias: Vec<Via> = Vec::new();
    let mut dist = vec![u32::MAX; plane * 2];
    let mut prev = vec![u32::MAX; plane * 2];

    loop {
        // Pads that sit on top of the tree (stacked contacts, thermal vias in a pad) join for free.
        loop {
            let mut grew = false;
            for (tj, t) in terms.iter().enumerate() {
                if !joined[tj] && t.nodes.iter().any(|n| in_tree[*n]) {
                    joined[tj] = true;
                    grew = true;
                    for &n in &t.nodes {
                        in_tree[n] = true;
                    }
                }
            }
            if !grew {
                break;
            }
        }
        if joined.iter().all(|j| *j) {
            break;
        }
        dist.fill(u32::MAX);
        prev.fill(u32::MAX);
        let mut heap = BinaryHeap::new();
        for (n, _) in in_tree.iter().enumerate().filter(|(_, t)| **t) {
            dist[n] = 0;
            heap.push(Reverse((0u32, n)));
        }
        let mut hit = None;
        while let Some(Reverse((d, n))) = heap.pop() {
            if d > dist[n] {
                continue;
            }
            if let Some(&ti) = target_of.get(&n) {
                if !joined[ti] {
                    hit = Some((n, ti));
                    break;
                }
            }
            let (l, cell) = (n / plane, n % plane);
            let (x, y) = ((cell % g.nx) as isize, (cell / g.nx) as isize);
            for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1)] {
                let (qx, qy) = (x + dx, y + dy);
                if qx < 0 || qy < 0 || qx >= g.nx as isize || qy >= g.ny as isize {
                    continue;
                }
                let q = g.node(qx as usize, qy as usize);
                if !g.free(class, l, q, id) {
                    continue;
                }
                if dx != 0 && dy != 0 {
                    // No squeezing diagonally between two blocked cells.
                    let (a, b) = (g.node(qx as usize, y as usize), g.node(x as usize, qy as usize));
                    if !g.free(class, l, a, id) || !g.free(class, l, b, id) {
                        continue;
                    }
                }
                let nd = d + if dx != 0 && dy != 0 { DIAG } else { STEP };
                let qn = l * plane + q;
                if nd < dist[qn] {
                    dist[qn] = nd;
                    prev[qn] = n as u32;
                    heap.push(Reverse((nd, qn)));
                }
            }
            // Change layer with a via.
            if !g.no_via[cell] && g.free(via_class, 0, cell, id) && g.free(via_class, 1, cell, id) {
                let qn = (1 - l) * plane + cell;
                if g.free(class, 1 - l, cell, id) && d + VIA_COST < dist[qn] {
                    dist[qn] = d + VIA_COST;
                    prev[qn] = n as u32;
                    heap.push(Reverse((d + VIA_COST, qn)));
                }
            }
        }
        let (end, ti) = hit?;
        // Walk back to the tree.
        let mut path = vec![end];
        let mut cur = end;
        while prev[cur] != u32::MAX {
            cur = prev[cur] as usize;
            path.push(cur);
        }
        path.reverse();

        let layer_of = |n: usize| if n / plane == 0 { Layer::Top } else { Layer::Bottom };
        let mut pts: Vec<(Pt, Layer)> = Vec::new();
        if let Some(c) = pad_at.get(&path[0]) {
            pts.push((*c, layer_of(path[0])));
        }
        pts.extend(path.iter().map(|&n| (g.pt(n % plane), layer_of(n))));
        pts.push((terms[ti].center, layer_of(end)));

        let mut seg_start = pts[0];
        let mut last = pts[0];
        let mut dir: Option<(i64, i64)> = None;
        for &(p, layer) in &pts[1..] {
            if layer != last.1 {
                push_track(&mut tracks, name, seg_start, last.0, width);
                if !vias.iter().any(|v| v.pos == p) {
                    vias.push(Via { net: name.to_string(), pos: p, dia: r.via_dia, drill: r.via_drill });
                }
                seg_start = (p, layer);
                dir = None;
            } else {
                let d = ((p.x - last.0.x).signum(), (p.y - last.0.y).signum());
                let straight = dir.is_none_or(|prev| prev == d) && aligned(seg_start.0, last.0, p);
                if !straight {
                    push_track(&mut tracks, name, seg_start, last.0, width);
                    seg_start = last;
                }
                dir = Some(d);
            }
            last = (p, layer);
        }
        push_track(&mut tracks, name, seg_start, last.0, width);

        for &n in &path {
            in_tree[n] = true;
        }
        for &n in &terms[ti].nodes {
            in_tree[n] = true;
        }
        joined[ti] = true;
    }
    Some((tracks, vias))
}

fn aligned(a: Pt, b: Pt, c: Pt) -> bool {
    (b.x - a.x) as i128 * (c.y - a.y) as i128 == (b.y - a.y) as i128 * (c.x - a.x) as i128
}

fn push_track(out: &mut Vec<Track>, net: &str, start: (Pt, Layer), end: Pt, width: Nm) {
    if start.0 != end {
        out.push(Track { net: net.to_string(), layer: start.1, a: start.0, b: end, width });
    }
}
