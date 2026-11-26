//! Bill of materials and centroid (pick-and-place) files in PCBWay's layout.

use mantis_core::board::{Board, Layer};
use mantis_core::geom::to_mm;
use mantis_core::parts::{Mount, Offer};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize)]
pub struct BomLine {
    pub refs: Vec<String>,
    pub qty: u32,
    pub mpn: String,
    pub manufacturer: String,
    pub description: String,
    pub value: String,
    pub package: String,
    pub mount: Mount,
    pub offer: Option<Offer>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Costed {
    pub line: BomLine,
    /// Parts to buy for the whole run, after the distributor's minimum order.
    pub buy_qty: u32,
    pub unit_price: Option<f64>,
    pub extended: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Quote {
    pub boards: u32,
    pub lines: Vec<Costed>,
    /// Sum of the priced lines. `unpriced` lists lines that have no offer.
    pub parts_total: f64,
    pub per_board: f64,
    pub unpriced: Vec<String>,
    pub unique_parts: usize,
    pub smd_parts: u32,
    pub tht_parts: u32,
}

fn ref_order(r: &str) -> (String, u32) {
    let split = r.find(|c: char| c.is_ascii_digit()).unwrap_or(r.len());
    (r[..split].to_string(), r[split..].parse().unwrap_or(0))
}

pub fn lines(board: &Board) -> Vec<BomLine> {
    let mut by_mpn: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for c in board.components.iter().filter(|c| !c.dnp) {
        by_mpn.entry(&c.mpn).or_default().push(c.refdes.clone());
    }
    let mut out: Vec<BomLine> = by_mpn
        .into_iter()
        .filter_map(|(mpn, mut refs)| {
            let p = board.parts.get(mpn)?;
            refs.sort_by_key(|r| ref_order(r));
            Some(BomLine {
                qty: refs.len() as u32,
                refs,
                mpn: mpn.to_string(),
                manufacturer: p.manufacturer.clone(),
                description: p.description.clone(),
                value: p.value.clone(),
                package: p.package.clone(),
                mount: p.mount,
                offer: p.best_offer().cloned(),
            })
        })
        .collect();
    out.sort_by_key(|l| ref_order(&l.refs[0]));
    out
}

/// Cost the parts for `boards` assembled boards at each offer's price ladder.
pub fn quote(board: &Board, boards: u32) -> Quote {
    let mut q = Quote { boards, lines: vec![], parts_total: 0.0, per_board: 0.0, unpriced: vec![], unique_parts: 0, smd_parts: 0, tht_parts: 0 };
    for line in lines(board) {
        let need = line.qty * boards;
        match line.mount {
            Mount::Smd => q.smd_parts += line.qty,
            Mount::Tht => q.tht_parts += line.qty,
        }
        let (buy_qty, unit_price) = match &line.offer {
            Some(o) => {
                let buy = need.max(o.moq());
                (buy, o.unit_price(buy))
            }
            None => (need, None),
        };
        let extended = unit_price.map(|u| u * buy_qty as f64);
        match extended {
            Some(e) => q.parts_total += e,
            None => q.unpriced.push(line.mpn.clone()),
        }
        q.lines.push(Costed { line, buy_qty, unit_price, extended });
    }
    q.unique_parts = q.lines.len();
    q.per_board = q.parts_total / boards.max(1) as f64;
    q
}

fn csv(fields: &[&str]) -> String {
    fields
        .iter()
        .map(|f| if f.contains([',', '"', '\n']) { format!("\"{}\"", f.replace('"', "\"\"")) } else { f.to_string() })
        .collect::<Vec<_>>()
        .join(",")
}

/// Column headers copied from PCBWay's sample BOM (Sample_BOM_PCBWay.xlsx).
pub const BOM_HEADER: [&str; 9] =
    ["Item #", "*Designator", "*Qty", "Manufacturer", "*Mfg Part #", "Description / Value", "*Package/Footprint", "Type", "Your Instructions / Notes"];

pub fn bom_csv(board: &Board) -> String {
    let mut out = csv(&BOM_HEADER) + "\n";
    for (i, l) in lines(board).iter().enumerate() {
        let ty = if l.mount == Mount::Smd { "SMD" } else { "thru-hole" };
        let note = l.offer.as_ref().map(|o| format!("{} {}", o.distributor, o.sku)).unwrap_or_default();
        let desc = format!("{} - {}", l.value, l.description);
        out += &csv(&[&(i + 1).to_string(), &l.refs.join(","), &l.qty.to_string(), &l.manufacturer, &l.mpn, &desc, &l.package, ty, &note]);
        out.push('\n');
    }
    out
}

/// Centroid file: component centres in millimetres from the board's bottom-left
/// corner, rotation counter-clockwise in degrees as seen from the top.
pub fn centroid_csv(board: &Board) -> String {
    let mut out = csv(&["Designator", "Footprint", "Mid X", "Mid Y", "Ref X", "Ref Y", "Pad X", "Pad Y", "TB", "Rotation", "Comment"]) + "\n";
    let mut comps: Vec<_> = board.components.iter().filter(|c| !c.dnp).collect();
    comps.sort_by_key(|c| ref_order(&c.refdes));
    for c in comps {
        let (Some(part), Some(fp)) = (board.part_of(c), board.footprint_of(c)) else { continue };
        // PCBWay asks for surface-mount parts only; through-hole parts are in the BOM.
        if part.mount != Mount::Smd {
            continue;
        }
        // Assembly houses place by body centre, which is not always the footprint origin.
        let mid = c.xf().rect(&fp.body).center();
        let pad1 = fp.pads.iter().find(|p| p.has_copper()).map(|p| c.xf().apply(p.pos)).unwrap_or(c.pos);
        let f = |v| format!("{:.4}", to_mm(v));
        out += &csv(&[
            &c.refdes,
            &fp.name,
            &f(mid.x),
            &f(mid.y),
            &f(c.pos.x),
            &f(c.pos.y),
            &f(pad1.x),
            &f(pad1.y),
            if c.side == Layer::Top { "T" } else { "B" },
            &c.rot.rem_euclid(360).to_string(),
            &part.value,
        ]);
        out.push('\n');
    }
    out
}
