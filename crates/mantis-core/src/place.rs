//! Greedy auto-placer.
//!
//! Places parts one at a time, largest first, at the legal spot that keeps
//! each pin closest to what it connects to. It is a starting layout the
//! checks and the router then judge, not an optimiser.

use crate::board::{Board, NetKind};
use crate::footprint::{PadKind, Xf, grow};
use crate::geom::{Nm, Pt, Rect, mm};
use serde::Serialize;
use std::collections::HashMap;

const STEP: Nm = 500_000;
const GAP: Nm = 200_000;

#[derive(Clone, Debug, Default, Serialize)]
pub struct PlaceReport {
    pub placed: Vec<String>,
    pub failed: Vec<String>,
}

/// Re-place `refs` (or every component when `None`), leaving the rest where they are.
pub fn auto_place(board: &mut Board, refs: Option<&[String]>) -> PlaceReport {
    let movable: Vec<usize> = board.components.iter().enumerate().filter(|(_, c)| refs.is_none_or(|r| r.contains(&c.refdes))).map(|(i, _)| i).collect();
    let mut order = movable.clone();
    // Big parts first: they are the hardest to fit and everything else gathers round them.
    order.sort_by_key(|&i| std::cmp::Reverse(board.footprint_of(&board.components[i]).map_or(0, |f| f.courtyard.w() as i128 * f.courtyard.h() as i128)));

    let (w, h) = (board.outline.w, board.outline.h);
    let centre = Pt::new(w / 2, h / 2);
    let mut report = PlaceReport::default();
    // Courtyards and pads of everything already in its final position.
    let mut settled: Vec<usize> = (0..board.components.len()).filter(|i| !movable.contains(i)).collect();

    for &ci in &order {
        let Some(fp) = board.footprint_of(&board.components[ci]).cloned() else { continue };
        let pins = board.components[ci].pins.clone();
        let side = board.components[ci].side;

        // Where each net already has copper, with supply nets counting for less.
        let mut anchors: HashMap<&str, (Vec<Pt>, f64)> = HashMap::new();
        for net in pins.values() {
            if anchors.contains_key(net.as_str()) {
                continue;
            }
            let pts: Vec<Pt> = board.net_pads(net).iter().filter(|(c, _)| settled.contains(c)).filter_map(|&(c, p)| board.pad(c, p)).map(|(comp, pad)| comp.xf().apply(pad.pos)).collect();
            let weight = match board.nets.get(net).map(|n| n.kind) {
                Some(NetKind::Ground) => 0.15,
                Some(NetKind::Power) => 0.4,
                _ => 1.0,
            };
            anchors.insert(net, (pts, weight));
        }
        let taken: Vec<Rect> = settled.iter().filter(|&&i| board.components[i].side == side).filter_map(|&i| Some(board.components[i].xf().rect(&board.footprint_of(&board.components[i])?.courtyard))).map(|r| grow(&r, GAP)).collect();
        let mut keepouts = board.keepouts();
        // Screw heads are no-go areas for parts, on either side.
        for m in &board.mount_holes {
            if let Some(spec) = m.spec() {
                let r = spec.head_dia.max(spec.hole) / 2 + mm(0.3);
                keepouts.push((usize::MAX, Rect::new(Pt::new(m.pos.x - r, m.pos.y - r), Pt::new(m.pos.x + r, m.pos.y + r))));
            }
        }
        let through_hole = fp.pads.iter().any(|p| p.kind == PadKind::Tht);

        let mut best: Option<(f64, Pt, i32)> = None;
        for rot in [0, 90, 180, 270] {
            let probe = Xf { pos: Pt::new(0, 0), rot, flip: false };
            let court = probe.rect(&fp.courtyard);
            let body = probe.rect(&fp.body);
            let (x0, x1) = (-body.min.x.min(court.min.x) + mm(0.4), w - body.max.x.max(court.max.x) - mm(0.4));
            let (y0, y1) = (-body.min.y.min(court.min.y) + mm(0.4), h - body.max.y.max(court.max.y) - mm(0.4));
            if x1 < x0 || y1 < y0 {
                continue;
            }
            let pads: Vec<(Pt, &str)> = fp.pads.iter().filter(|p| p.has_copper()).filter_map(|p| Some((probe.apply(p.pos), pins.get(&p.name)?.as_str()))).collect();
            let mut y = (y0 / STEP + 1) * STEP;
            while y <= y1 {
                let mut x = (x0 / STEP + 1) * STEP;
                while x <= x1 {
                    let at = Pt::new(x, y);
                    let here = Rect { min: court.min.add(at), max: court.max.add(at) };
                    let clash = taken.iter().any(|t| t.intersects(&here)) || keepouts.iter().any(|(k, r)| *k != ci && r.intersects(&here));
                    if !clash {
                        let mut cost = 0.0;
                        let mut linked = false;
                        for (p, net) in &pads {
                            let (pts, weight) = &anchors[net];
                            if let Some(d) = pts.iter().map(|q| q.dist(p.add(at))).min_by(f64::total_cmp) {
                                cost += d * weight;
                                linked = true;
                            }
                        }
                        if !linked {
                            cost = at.dist(centre);
                        }
                        // Break ties toward the middle, and keep through-hole parts off the very centre.
                        cost += at.dist(centre) * if through_hole { -0.02 } else { 0.02 };
                        if best.as_ref().is_none_or(|b| cost < b.0) {
                            best = Some((cost, at, rot));
                        }
                    }
                    x += STEP;
                }
                y += STEP;
            }
        }
        let refdes = board.components[ci].refdes.clone();
        match best {
            Some((_, at, rot)) => {
                board.components[ci].pos = at;
                board.components[ci].rot = rot;
                report.placed.push(refdes);
            }
            None => report.failed.push(refdes),
        }
        settled.push(ci);
    }
    board.clear_routing();
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::demo_board;
    use crate::check::{self, Severity};
    use crate::parts::Library;
    use crate::route::autoroute;

    #[test]
    fn scrambled_passives_come_back_legal_and_routable() {
        let mut b = demo_board(&Library::builtin()).unwrap();
        let refs: Vec<String> = b.components.iter().filter(|c| c.refdes.starts_with('R') || c.refdes.starts_with('C') || c.refdes.starts_with('D')).map(|c| c.refdes.clone()).collect();
        for c in b.components.iter_mut().filter(|c| refs.contains(&c.refdes)) {
            c.pos = Pt::mm(17.0, 25.0);
        }
        let report = auto_place(&mut b, Some(&refs));
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        let routed = autoroute(&mut b);
        assert!(routed.nets_failed.is_empty(), "{:?}", routed.nets_failed);
        let errors: Vec<String> = check::run(&b).diagnostics.into_iter().filter(|d| d.severity == Severity::Error).map(|d| d.message).collect();
        assert!(errors.is_empty(), "{errors:#?}");
    }
}
