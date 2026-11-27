//! Verification tiers.
//!
//! Each diagnostic says how it was established. Nothing here is a formal
//! proof yet: tiers 1-2 are exact checks against stored data, the rest are
//! rules and arithmetic. The UI repeats that wording instead of "verified".

use crate::board::{Board, Component, Copper, NetKind, Owner, ScrewHead};
use crate::geom::{Nm, Pt, Shape, mm, to_mm};
use crate::parts::{PinKind, Pull};
use crate::route::edge_depth;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

#[derive(Clone, Debug, Serialize)]
pub struct Diagnostic {
    pub tier: u8,
    /// Stable identifier, used by waivers.
    pub check: &'static str,
    pub severity: Severity,
    pub message: String,
    /// What it is about: a reference designator, net or `board`.
    pub subject: String,
    pub at: Option<Pt>,
    pub waived: Option<String>,
}

pub const TIERS: [(u8, &str, &str); 8] = [
    (1, "Integrity", "exact check of the board data"),
    (2, "Part data", "compared against the stored vendor data"),
    (3, "Hardware contract", "rule-based"),
    (4, "Electrical rules", "rule-based"),
    (5, "Power", "calculated, not simulated"),
    (6, "Manufacturing", "geometry checked against the fab's published limits"),
    (7, "Enclosure and wiring", "fit and process rules, not a tolerance analysis"),
    (8, "Fastening", "simulated under gravity six ways up, not shock or vibration"),
];

/// Hard manufacturing limits for one fab service.
#[derive(Clone, Debug, Serialize)]
pub struct FabProfile {
    pub name: &'static str,
    pub source: &'static str,
    pub min_track: Nm,
    pub min_space: Nm,
    pub min_drill: Nm,
    /// Below this drill size the fab charges extra.
    pub surcharge_drill: Nm,
    pub min_annular: Nm,
    pub min_hole_gap: Nm,
    pub copper_to_edge: Nm,
    pub min_plated_slot: Nm,
    pub min_silk_line: Nm,
    pub min_silk_height: Nm,
    pub mask_expansion: Nm,
    pub min_board: Nm,
    pub max_board: [Nm; 2],
}

impl FabProfile {
    /// PCBWay standard FR-4 service, from pcbway.com/capabilities.html (read 2026-11-26).
    /// Their tolerances page quotes a higher surcharge threshold for small drills
    /// (0.3 mm); this uses the capabilities page.
    pub fn pcbway_standard() -> FabProfile {
        FabProfile {
            name: "PCBWay standard",
            source: "https://www.pcbway.com/capabilities.html",
            min_track: mm(0.1),
            min_space: mm(0.1),
            min_drill: mm(0.15),
            surcharge_drill: mm(0.2),
            min_annular: mm(0.15),
            min_hole_gap: mm(0.28),
            copper_to_edge: mm(0.25),
            min_plated_slot: mm(0.5),
            min_silk_line: mm(0.15),
            min_silk_height: mm(0.8),
            mask_expansion: mm(0.05),
            min_board: mm(3.0),
            max_board: [mm(600.0), mm(1200.0)],
        }
    }

    pub fn for_board(board: &Board) -> FabProfile {
        let _ = &board.fab_profile;
        FabProfile::pcbway_standard()
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub diagnostics: Vec<Diagnostic>,
}

impl Report {
    pub fn count(&self, s: Severity) -> usize {
        self.diagnostics.iter().filter(|d| d.severity == s && d.waived.is_none()).count()
    }
    pub fn errors(&self) -> usize {
        self.count(Severity::Error)
    }
    pub fn warnings(&self) -> usize {
        self.count(Severity::Warning)
    }
    /// Export stays blocked while any unwaived error remains.
    pub fn export_blocked(&self) -> bool {
        self.errors() > 0
    }
    pub fn tier(&self, t: u8) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics.iter().filter(move |d| d.tier == t)
    }
    /// Add a finding from a check that runs outside this module, honouring the board's waivers.
    pub fn add(&mut self, board: &Board, tier: u8, check: &'static str, severity: Severity, subject: &str, message: String) {
        let waived = board.waivers.iter().find(|w| w.check == check && (w.subject == subject || w.subject == "*")).map(|w| w.reason.clone());
        self.diagnostics.push(Diagnostic { tier, check, severity, message, subject: subject.to_string(), at: None, waived });
        self.diagnostics.sort_by(|a, b| (a.tier, a.severity, &a.subject).cmp(&(b.tier, b.severity, &b.subject)));
    }

    pub fn tier_worst(&self, t: u8) -> Option<Severity> {
        self.tier(t).filter(|d| d.waived.is_none()).map(|d| d.severity).min()
    }
}

struct Out<'a> {
    board: &'a Board,
    diags: Vec<Diagnostic>,
}

impl Out<'_> {
    fn push(&mut self, tier: u8, check: &'static str, severity: Severity, subject: &str, at: Option<Pt>, message: String) {
        let waived = self.board.waivers.iter().find(|w| w.check == check && (w.subject == subject || w.subject == "*")).map(|w| w.reason.clone());
        self.diags.push(Diagnostic { tier, check, severity, message, subject: subject.to_string(), at, waived });
    }
}

pub fn run(board: &Board) -> Report {
    let mut o = Out { board, diags: Vec::new() };
    integrity(&mut o);
    part_data(&mut o);
    contract(&mut o);
    erc(&mut o);
    power(&mut o);
    manufacturing(&mut o, &FabProfile::for_board(board));
    let asm = crate::mech::build(board);
    for p in crate::wires::solve(board, asm.as_ref()).1 {
        o.push(7, p.check, p.severity, &p.subject, None, p.message);
    }
    if let Some(asm) = asm {
        for p in asm.problems {
            o.push(7, p.check, p.severity, &p.subject, None, p.message);
        }
        for note in asm.notes {
            o.push(7, "case-note", Severity::Info, "enclosure", None, note);
        }
    }
    o.diags.sort_by(|a, b| (a.tier, a.severity, &a.subject).cmp(&(b.tier, b.severity, &b.subject)));
    Report { diagnostics: o.diags }
}

fn comp_at(c: &Component) -> Option<Pt> {
    Some(c.pos)
}

// Tier 1 ---------------------------------------------------------------------

fn integrity(o: &mut Out) {
    let b = o.board;
    let mut seen = BTreeSet::new();
    for c in &b.components {
        if !seen.insert(&c.refdes) {
            o.push(1, "duplicate-refdes", Severity::Error, &c.refdes, comp_at(c), format!("{} is used by more than one component", c.refdes));
        }
        let Some(part) = b.part_of(c) else {
            o.push(1, "missing-part", Severity::Error, &c.refdes, comp_at(c), format!("{}: part {} is not in the board's part table", c.refdes, c.mpn));
            continue;
        };
        let Some(fp) = b.footprints.get(&part.footprint) else {
            o.push(1, "missing-footprint", Severity::Error, &c.refdes, comp_at(c), format!("{}: footprint {} is missing", c.refdes, part.footprint));
            continue;
        };
        for (pad, net) in &c.pins {
            if !fp.pads.iter().any(|p| &p.name == pad) {
                o.push(1, "dangling-pad", Severity::Error, &c.refdes, comp_at(c), format!("{}: connects pad {pad}, which the footprint does not have", c.refdes));
            }
            if !b.nets.contains_key(net) {
                o.push(1, "dangling-net", Severity::Error, &c.refdes, comp_at(c), format!("{}: pad {pad} names net {net}, which does not exist", c.refdes));
            }
        }
    }
    for t in &b.tracks {
        if !b.nets.contains_key(&t.net) {
            o.push(1, "dangling-net", Severity::Error, &t.net, Some(t.a), format!("A track belongs to net {}, which does not exist", t.net));
        }
    }
    if b.components.is_empty() {
        o.push(1, "empty-board", Severity::Error, "board", None, "The board has no components".into());
    }
}

// Tier 2 ---------------------------------------------------------------------

fn part_data(o: &mut Out) {
    let b = o.board;
    let mut qty: BTreeMap<&str, i64> = BTreeMap::new();
    for c in b.components.iter().filter(|c| !c.dnp) {
        *qty.entry(&c.mpn).or_default() += 1;
    }
    for (mpn, n) in qty {
        let Some(part) = b.parts.get(mpn) else { continue };
        let Some(fp) = b.footprints.get(&part.footprint) else { continue };
        if fp.source.is_empty() {
            o.push(2, "unsourced-footprint", Severity::Error, mpn, None, format!("{mpn}: footprint {} has no recorded source", fp.name));
        }
        if part.sources.is_empty() {
            o.push(2, "unsourced-part", Severity::Error, mpn, None, format!("{mpn}: pin table has no recorded source"));
        }
        for pad in fp.pads.iter().filter(|p| p.has_copper()) {
            if !part.pins.iter().any(|p| p.pad == pad.name) {
                o.push(2, "unmapped-pad", Severity::Error, mpn, None, format!("{mpn}: footprint pad {} has no pin in the part's pin table", pad.name));
            }
        }
        for pin in &part.pins {
            if !fp.pads.iter().any(|p| p.name == pin.pad) {
                o.push(2, "unmapped-pin", Severity::Error, mpn, None, format!("{mpn}: pin {} needs pad {}, which the footprint lacks", pin.name, pin.pad));
            }
        }
        match part.best_offer() {
            None => o.push(2, "no-stock", Severity::Error, mpn, None, format!("{mpn}: no distributor has it in stock, so it cannot be assembled")),
            Some(offer) if offer.stock < n => o.push(
                2, "low-stock", Severity::Warning, mpn, None,
                format!("{mpn}: {} has {} in stock but the board needs {n}", offer.distributor, offer.stock),
            ),
            Some(_) => {}
        }
    }
}

// Tier 3 ---------------------------------------------------------------------

/// Resistors with one end on `net`, as (component, net at the other end, ohms).
fn resistors_on<'a>(b: &'a Board, net: &str) -> Vec<(&'a Component, &'a str, f64)> {
    let mut out = Vec::new();
    for c in &b.components {
        let Some(ohms) = b.part_of(c).and_then(|p| p.attr("ohms")) else { continue };
        let nets: Vec<&str> = c.pins.values().map(String::as_str).collect();
        if nets.len() == 2 && nets.contains(&net) {
            let other = if nets[0] == net { nets[1] } else { nets[0] };
            out.push((c, other, ohms));
        }
    }
    out
}

fn contract(o: &mut Out) {
    let b = o.board;
    for c in &b.components {
        let Some(part) = b.part_of(c) else { continue };
        for strap in &part.straps {
            let Some(pin) = part.pin(&strap.pin) else { continue };
            let Some(net) = c.pins.get(&pin.pad) else {
                o.push(3, "strap-floating", Severity::Error, &c.refdes, comp_at(c), format!("{} {} is unconnected. {}", c.refdes, strap.pin, strap.reason));
                continue;
            };
            let pulled = resistors_on(b, net).iter().any(|(_, other, _)| {
                b.nets.get(*other).is_some_and(|n| match strap.pull {
                    Pull::Up => n.kind == NetKind::Power && n.voltage.unwrap_or(0.0) > 0.0,
                    Pull::Down => n.kind == NetKind::Ground,
                })
            });
            if !pulled {
                let dir = if strap.pull == Pull::Up { "pull-up to a supply rail" } else { "pull-down to ground" };
                o.push(3, "strap-missing-pull", Severity::Error, &c.refdes, comp_at(c), format!("{} {} has no {dir}. {}", c.refdes, strap.pin, strap.reason));
            }
        }
        // Supply pins must sit on a rail whose voltage the part tolerates.
        for pin in part.pins.iter().filter(|p| p.kind == PinKind::PowerIn) {
            let Some(net) = c.pins.get(&pin.pad).and_then(|n| b.nets.get_key_value(n)) else { continue };
            if net.1.kind == NetKind::Ground {
                continue;
            }
            let Some(v) = net.1.voltage else {
                o.push(3, "rail-voltage-unknown", Severity::Warning, &c.refdes, comp_at(c), format!("{} {} is on net {}, which has no declared voltage", c.refdes, pin.name, net.0));
                continue;
            };
            if let Some(max) = part.attr("vin_max").filter(|max| v > *max) {
                o.push(3, "overvoltage", Severity::Error, &c.refdes, comp_at(c), format!("{} {} sees {v} V on {} but its maximum is {max} V", c.refdes, pin.name, net.0));
            }
            if let Some(min) = part.attr("vin_min").filter(|min| v < *min) {
                o.push(3, "undervoltage", Severity::Error, &c.refdes, comp_at(c), format!("{} {} sees {v} V on {} but needs at least {min} V", c.refdes, pin.name, net.0));
            }
        }
        // Capacitors must be rated for the rail they sit on.
        if let Some(vmax) = part.attr("v_max").filter(|_| part.prefix == "C") {
            let v = c.pins.values().filter_map(|n| b.nets.get(n)?.voltage).fold(0.0, f64::max);
            if v > vmax {
                o.push(3, "cap-voltage", Severity::Error, &c.refdes, comp_at(c), format!("{} is rated {vmax} V but sits on a {v} V rail", c.refdes));
            }
        }
        // A USB-C sink needs Rd (5.1k) from each CC pin to ground.
        if part.pin("CC1").is_some() && part.pin("CC2").is_some() {
            for cc in ["CC1", "CC2"] {
                let net = part.pin(cc).and_then(|p| c.pins.get(&p.pad));
                let ok = net.is_some_and(|net| {
                    resistors_on(b, net).iter().any(|(_, other, ohms)| {
                        b.nets.get(*other).is_some_and(|n| n.kind == NetKind::Ground) && (*ohms - 5100.0).abs() <= 5100.0 * 0.1
                    })
                });
                if !ok {
                    o.push(3, "usb-c-rd", Severity::Error, &c.refdes, comp_at(c), format!("{} {cc} has no 5.1k pull-down, so a USB-C source will not supply power", c.refdes));
                }
            }
        }
    }
}

// Tier 4 ---------------------------------------------------------------------

fn erc(o: &mut Out) {
    let b = o.board;
    // net -> pins on it, as (refdes, pin name, kind)
    let mut on: BTreeMap<&str, Vec<(&str, &str, PinKind)>> = BTreeMap::new();
    for c in &b.components {
        let Some(part) = b.part_of(c) else { continue };
        let mut seen = BTreeSet::new();
        for pin in &part.pins {
            match c.pins.get(&pin.pad) {
                Some(net) => {
                    if pin.kind == PinKind::Nc {
                        o.push(4, "nc-connected", Severity::Error, &c.refdes, comp_at(c), format!("{} pin {} must stay unconnected but is on {net}", c.refdes, pin.name));
                    }
                    if seen.insert((&pin.name, net)) {
                        on.entry(net).or_default().push((&c.refdes, &pin.name, pin.kind));
                    }
                }
                None => match pin.kind {
                    PinKind::PowerIn | PinKind::PowerSource => {
                        o.push(4, "power-pin-open", Severity::Error, &c.refdes, comp_at(c), format!("{} supply pin {} is unconnected", c.refdes, pin.name))
                    }
                    PinKind::Input => o.push(4, "input-floating", Severity::Error, &c.refdes, comp_at(c), format!("{} input {} is floating", c.refdes, pin.name)),
                    PinKind::Passive if part.pins.len() == 2 => {
                        o.push(4, "passive-open", Severity::Warning, &c.refdes, comp_at(c), format!("{} has an unconnected terminal", c.refdes))
                    }
                    _ => {}
                },
            }
        }
    }
    for (net, pins) in &on {
        let info = &b.nets[*net];
        if pins.len() == 1 {
            let (r, p, _) = pins[0];
            o.push(4, "single-pin-net", Severity::Warning, net, None, format!("Net {net} only reaches {r} {p}, so it goes nowhere"));
        }
        let sources: Vec<_> = pins.iter().filter(|p| p.2 == PinKind::PowerSource).collect();
        let needs = pins.iter().any(|p| p.2 == PinKind::PowerIn);
        if needs && sources.is_empty() {
            o.push(4, "unpowered", Severity::Error, net, None, format!("Net {net} feeds supply pins but nothing drives it"));
        }
        let drivers: BTreeSet<&str> = sources.iter().map(|p| p.0).collect();
        if drivers.len() > 1 && info.kind == NetKind::Power {
            o.push(4, "driver-conflict", Severity::Error, net, None, format!("Net {net} is driven by more than one supply: {}", drivers.into_iter().collect::<Vec<_>>().join(", ")));
        }
    }
    // Every supply pin should have a decoupling capacitor on its rail.
    for c in &b.components {
        let Some(part) = b.part_of(c) else { continue };
        if part.pins.len() <= 2 {
            continue;
        }
        for pin in part.pins.iter().filter(|p| p.kind == PinKind::PowerIn) {
            let Some(net) = c.pins.get(&pin.pad) else { continue };
            if b.nets.get(net).is_none_or(|n| n.kind != NetKind::Power) {
                continue;
            }
            let has_cap = b.components.iter().any(|k| b.part_of(k).is_some_and(|p| p.prefix == "C") && k.pins.values().any(|n| n == net));
            if !has_cap {
                o.push(4, "no-decoupling", Severity::Warning, &c.refdes, comp_at(c), format!("{} {} has no capacitor on {net}", c.refdes, pin.name));
            }
        }
    }
}

// Tier 5 ---------------------------------------------------------------------

fn power(o: &mut Out) {
    let b = o.board;
    for c in &b.components {
        let Some(part) = b.part_of(c) else { continue };
        let (Some(vout), Some(imax)) = (part.attr("vout"), part.attr("iout_max")) else { continue };
        let out_net = part.pins.iter().find(|p| p.kind == PinKind::PowerSource).and_then(|p| c.pins.get(&p.pad));
        let in_net = part.pin("VIN").and_then(|p| c.pins.get(&p.pad));
        let (Some(out_net), Some(in_net)) = (out_net, in_net) else { continue };
        let mut load = 0.0;
        let mut loads = Vec::new();
        for k in &b.components {
            let Some(kp) = b.part_of(k) else { continue };
            let draws = kp.pins.iter().any(|p| p.kind == PinKind::PowerIn && k.pins.get(&p.pad) == Some(out_net));
            if let Some(i) = kp.attr("i_load").filter(|_| draws && k.refdes != c.refdes) {
                load += i;
                loads.push(format!("{} {:.0} mA", k.refdes, i * 1000.0));
            }
        }
        if load > imax {
            o.push(5, "regulator-overload", Severity::Error, &c.refdes, comp_at(c), format!("{} can supply {:.0} mA but {out_net} needs {:.0} mA ({})", c.refdes, imax * 1000.0, load * 1000.0, loads.join(", ")));
        } else {
            o.push(5, "regulator-budget", Severity::Info, &c.refdes, comp_at(c), format!("{} supplies {out_net}: {:.0} mA needed of {:.0} mA available", c.refdes, load * 1000.0, imax * 1000.0));
        }
        if let Some(vin) = b.nets.get(in_net).and_then(|n| n.voltage) {
            if let Some(drop) = part.attr("dropout").filter(|d| vin - vout < *d) {
                o.push(5, "dropout", Severity::Error, &c.refdes, comp_at(c), format!("{} has {:.2} V of headroom but needs {drop} V", c.refdes, vin - vout));
            }
            let watts = (vin - vout) * load;
            if watts > 0.0 {
                o.push(5, "regulator-heat", Severity::Info, &c.refdes, comp_at(c), format!("{} dissipates {watts:.2} W at full load ({vin} V in, {vout} V out). Compare with the package's thermal limit before running it flat out.", c.refdes));
            }
        }
    }
}

// Tier 6 ---------------------------------------------------------------------

fn owner_name(b: &Board, o: Owner) -> String {
    match o {
        Owner::Pad { comp, pad } => b.pad(comp, pad).map(|(c, p)| format!("{} pad {}", c.refdes, p.name)).unwrap_or_default(),
        Owner::Track(i) => format!("track on {}", b.tracks[i].net),
        Owner::Via(i) => format!("via on {}", b.vias[i].net),
        Owner::Mount(i) => format!("mounting hole {}", b.mount_holes[i].name),
    }
}

fn shape_pt(s: &Shape) -> Pt {
    let n = s.pts.len() as f64;
    Pt::new((s.pts.iter().map(|p| p[0]).sum::<f64>() / n) as Nm, (s.pts.iter().map(|p| p[1]).sum::<f64>() / n) as Nm)
}

struct Dsu(Vec<usize>);
impl Dsu {
    fn find(&mut self, i: usize) -> usize {
        if self.0[i] != i {
            let r = self.find(self.0[i]);
            self.0[i] = r;
        }
        self.0[i]
    }
    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        self.0[a] = b;
    }
}

/// Nets whose pads are not all joined by copper, with the number of separate islands.
pub fn open_nets(b: &Board) -> Vec<(String, usize)> {
    let copper = b.copper();
    islands(&copper)
}

fn islands(copper: &[Copper]) -> Vec<(String, usize)> {
    let mut dsu = Dsu((0..copper.len()).collect());
    let mut by_owner: HashMap<Owner, usize> = HashMap::new();
    for (i, c) in copper.iter().enumerate() {
        // The two layers of a plated hole are one conductor.
        if let Some(&j) = by_owner.get(&c.owner) {
            dsu.join(i, j);
        } else {
            by_owner.insert(c.owner, i);
        }
    }
    let boxes: Vec<[f64; 4]> = copper.iter().map(|c| c.shape.bbox()).collect();
    for i in 0..copper.len() {
        for j in i + 1..copper.len() {
            if copper[i].layer != copper[j].layer || copper[i].net != copper[j].net || copper[i].net.is_none() {
                continue;
            }
            let (a, c) = (boxes[i], boxes[j]);
            if a[0] > c[2] || c[0] > a[2] || a[1] > c[3] || c[1] > a[3] {
                continue;
            }
            if copper[i].shape.dist(&copper[j].shape) <= 1.0 {
                dsu.join(i, j);
            }
        }
    }
    let mut groups: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for (i, c) in copper.iter().enumerate() {
        if let (Some(net), Owner::Pad { .. }) = (&c.net, c.owner) {
            let root = dsu.find(i);
            groups.entry(net.clone()).or_default().insert(root);
        }
    }
    groups.into_iter().filter(|(_, g)| g.len() > 1).map(|(n, g)| (n, g.len())).collect()
}

fn manufacturing(o: &mut Out, fab: &FabProfile) {
    let b = o.board;
    let copper = b.copper();
    let (w, h) = (b.outline.w, b.outline.h);
    if w.min(h) < fab.min_board || w.max(h) > fab.max_board[1] || w.min(h) > fab.max_board[0] {
        o.push(6, "board-size", Severity::Error, "board", None, format!("{} x {} mm is outside what {} builds", to_mm(w), to_mm(h), fab.name));
    }

    // Opens: the netlist says these pads are one net, but the copper does not join them.
    for (net, n) in islands(&copper) {
        o.push(6, "open-net", Severity::Error, &net, None, format!("Net {net} is not fully routed: its pads form {n} separate islands"));
    }

    // Clearance between copper of different nets.
    let boxes: Vec<[f64; 4]> = copper.iter().map(|c| c.shape.bbox()).collect();
    let limit = fab.min_space as f64;
    let mut reported = BTreeSet::new();
    for i in 0..copper.len() {
        for j in i + 1..copper.len() {
            let (ci, cj) = (&copper[i], &copper[j]);
            if ci.layer != cj.layer || ci.owner == cj.owner || (ci.net.is_some() && ci.net == cj.net) {
                continue;
            }
            let (a, c) = (boxes[i], boxes[j]);
            if a[0] - c[2] > limit || c[0] - a[2] > limit || a[1] - c[3] > limit || c[1] - a[3] > limit {
                continue;
            }
            let gap = ci.shape.dist(&cj.shape);
            if gap < limit - 1.0 {
                let (na, nb) = (owner_name(b, ci.owner), owner_name(b, cj.owner));
                if !reported.insert((na.clone(), nb.clone())) {
                    continue;
                }
                let subject = ci.net.clone().or(cj.net.clone()).unwrap_or_else(|| "board".into());
                let msg = if gap <= 0.0 {
                    format!("Short: {na} touches {nb}")
                } else {
                    format!("{na} is {:.3} mm from {nb}; {} needs {} mm", gap / 1e6, fab.name, to_mm(fab.min_space))
                };
                let check = if gap <= 0.0 { "short" } else { "clearance" };
                o.push(6, check, Severity::Error, &subject, Some(shape_pt(&ci.shape)), msg);
            }
        }
    }

    for t in &b.tracks {
        if t.width < fab.min_track {
            o.push(6, "track-width", Severity::Error, &t.net, Some(t.a), format!("A {} mm track on {} is thinner than the {} mm minimum", to_mm(t.width), t.net, to_mm(fab.min_track)));
        }
    }

    // Holes: size, annular ring, spacing.
    let holes = b.holes();
    let mut small = BTreeSet::new();
    for hole in &holes {
        let name = owner_name(b, hole.owner);
        let d = hole.size[0].min(hole.size[1]);
        let slot = hole.size[0] != hole.size[1];
        let at = Some(shape_pt(&hole.shape));
        if slot && hole.plated && d < fab.min_plated_slot {
            o.push(6, "slot-width", Severity::Error, &name, at, format!("{name}: a {} mm plated slot is narrower than the {} mm minimum", to_mm(d), to_mm(fab.min_plated_slot)));
        } else if d < fab.min_drill {
            o.push(6, "drill-size", Severity::Error, &name, at, format!("{name}: a {} mm hole is below the {} mm minimum drill", to_mm(d), to_mm(fab.min_drill)));
        } else if d < fab.surcharge_drill && small.insert(d) {
            o.push(6, "drill-surcharge", Severity::Warning, &name, at, format!("Holes of {} mm cost extra at {} (below {} mm)", to_mm(d), fab.name, to_mm(fab.surcharge_drill)));
        }
        if hole.plated {
            let ring = match hole.owner {
                Owner::Via(i) => (b.vias[i].dia - b.vias[i].drill) / 2,
                Owner::Pad { comp, pad } => b.pad(comp, pad).map_or(0, |(_, p)| ((p.size[0] - hole.size[0]).min(p.size[1] - hole.size[1])) / 2),
                Owner::Track(_) | Owner::Mount(_) => 0,
            };
            if ring < fab.min_annular {
                o.push(6, "annular-ring", Severity::Error, &name, at, format!("{name}: annular ring is {} mm, minimum is {} mm", to_mm(ring), to_mm(fab.min_annular)));
            }
        }
        let depth = hole.shape.outline(4).iter().map(|p| edge_depth(b, Pt::new(p[0] as Nm, p[1] as Nm))).fold(f64::MAX, f64::min);
        if depth < fab.copper_to_edge as f64 {
            o.push(6, "hole-to-edge", Severity::Error, &name, at, format!("{name}: hole is {:.2} mm from the board edge", depth / 1e6));
        }
    }
    for i in 0..holes.len() {
        for j in i + 1..holes.len() {
            if holes[i].owner == holes[j].owner {
                continue;
            }
            let gap = holes[i].shape.dist(&holes[j].shape);
            if gap < fab.min_hole_gap as f64 - 1.0 {
                let name = owner_name(b, holes[i].owner);
                o.push(6, "hole-spacing", Severity::Error, &name, Some(shape_pt(&holes[i].shape)), format!("{name} and {} are {:.2} mm apart wall to wall; minimum is {} mm", owner_name(b, holes[j].owner), gap / 1e6, to_mm(fab.min_hole_gap)));
            }
        }
    }
    // Non-plated holes must not cut into copper.
    for hole in holes.iter().filter(|h| !h.plated) {
        for c in &copper {
            let gap = hole.shape.dist(&c.shape);
            if gap < mm(0.2) as f64 {
                let name = owner_name(b, hole.owner);
                o.push(6, "hole-to-copper", Severity::Error, &name, Some(shape_pt(&hole.shape)), format!("Unplated hole at {name} is {:.2} mm from {}", gap / 1e6, owner_name(b, c.owner)));
            }
        }
    }

    // Copper to board edge, and copper in keep-outs.
    let keepouts = b.keepouts();
    let mut edge_seen = BTreeSet::new();
    for c in &copper {
        let name = owner_name(b, c.owner);
        let pts = c.shape.outline(3);
        let depth = pts.iter().map(|p| edge_depth(b, Pt::new(p[0] as Nm, p[1] as Nm))).fold(f64::MAX, f64::min);
        if depth < fab.copper_to_edge as f64 - 1.0 && edge_seen.insert(name.clone()) {
            o.push(6, "copper-to-edge", Severity::Error, &name, Some(shape_pt(&c.shape)), format!("{name} is {:.2} mm from the board edge; minimum is {} mm", depth / 1e6, to_mm(fab.copper_to_edge)));
        }
        for (ci, k) in &keepouts {
            if matches!(c.owner, Owner::Pad { comp, .. } if comp == *ci) {
                continue;
            }
            let bb = c.shape.bbox();
            if bb[0] < k.max.x as f64 && bb[2] > k.min.x as f64 && bb[1] < k.max.y as f64 && bb[3] > k.min.y as f64 && edge_seen.insert(format!("ko {name}")) {
                o.push(6, "keepout", Severity::Error, &name, Some(shape_pt(&c.shape)), format!("{name} is inside the antenna keep-out of {}", b.components[*ci].refdes));
            }
        }
    }

    // Component bodies: on the board and not on top of each other.
    let mut bodies = Vec::new();
    for c in &b.components {
        let Some(fp) = b.footprint_of(c) else { continue };
        let body = c.xf().rect(&fp.body);
        let tol = mm(0.01);
        if body.min.x < -tol || body.min.y < -tol || body.max.x > w + tol || body.max.y > h + tol {
            o.push(6, "off-board", Severity::Error, &c.refdes, comp_at(c), format!("{} hangs off the board", c.refdes));
        }
        bodies.push((c, body, c.xf().rect(&fp.courtyard)));
    }
    for i in 0..bodies.len() {
        for j in i + 1..bodies.len() {
            let (a, c) = (&bodies[i], &bodies[j]);
            if a.0.side != c.0.side {
                continue;
            }
            if a.1.intersects(&c.1) {
                o.push(6, "body-overlap", Severity::Error, &a.0.refdes, comp_at(a.0), format!("{} and {} physically overlap", a.0.refdes, c.0.refdes));
            } else if a.2.intersects(&c.2) {
                o.push(6, "courtyard-overlap", Severity::Warning, &a.0.refdes, comp_at(a.0), format!("{} and {} are closer than their assembly courtyards allow", a.0.refdes, c.0.refdes));
            }
        }
    }
    // Screws: nothing may sit under the head, and no copper may touch it.
    for m in &b.mount_holes {
        let Some(spec) = m.spec() else {
            o.push(6, "screw-size", Severity::Error, &m.name, Some(m.pos), format!("{}: {} is not a screw size Mantis knows (M1.6 to M6)", m.name, m.thread));
            continue;
        };
        if m.head == ScrewHead::None {
            continue;
        }
        let head = Shape::circle(m.pos, spec.head_dia / 2);
        for (c, body, _) in &bodies {
            let near = Shape::rect(body.center(), body.w(), body.h(), 0, 0);
            if head.dist(&near) < 0.0 {
                o.push(6, "screw-clearance", Severity::Error, &c.refdes, comp_at(c), format!("{} sits under the head of the {} screw at {}", c.refdes, m.thread, m.name));
            }
        }
        let mut seen = BTreeSet::new();
        for c in copper.iter().filter(|c| head.dist(&c.shape) < 0.0) {
            let name = owner_name(b, c.owner);
            if seen.insert(name.clone()) {
                o.push(6, "screw-copper", Severity::Error, &m.name, Some(m.pos), format!("{name} runs under the head of the {} screw at {}, where it could short to the screw", m.thread, m.name));
            }
        }
        if m.head == ScrewHead::Countersunk {
            if spec.head_height > b.stackup.thickness {
                o.push(6, "countersink-depth", Severity::Error, &m.name, Some(m.pos), format!("{}: an {} countersunk head is {} mm deep, more than the {} mm board", m.name, m.thread, to_mm(spec.head_height), to_mm(b.stackup.thickness)));
            } else {
                o.push(6, "countersink", Severity::Warning, &m.name, Some(m.pos), format!("{} needs a countersink cut into the board. That is not in the drill file; ask the fab for it when ordering.", m.name));
            }
        }
    }
    // Off-board items (a display over the board, a battery under it) must clear what sits beneath them.
    for m in &b.mechanicals {
        let area = m.rect();
        for (c, body, _) in &bodies {
            if c.side != m.side || m.attached_to.as_deref() == Some(c.refdes.as_str()) || !body.intersects(&area) {
                continue;
            }
            let height = b.part_of(c).map_or(0, |p| p.body.size[2]);
            if height > m.gap {
                o.push(6, "mechanical-clearance", Severity::Error, &c.refdes, comp_at(c), format!("{} is {} mm tall but {} sits only {} mm above the board over it", c.refdes, to_mm(height), m.name, to_mm(m.gap)));
            }
        }
        for other in b.mechanicals.iter().filter(|x| x.name > m.name && x.side == m.side) {
            let (a0, a1, b0, b1) = (m.gap, m.gap + m.size[2], other.gap, other.gap + other.size[2]);
            if area.intersects(&other.rect()) && a0 < b1 && b0 < a1 {
                o.push(6, "mechanical-overlap", Severity::Error, &m.name, Some(m.pos), format!("{} and {} occupy the same space", m.name, other.name));
            }
        }
    }
    // Keep-outs also exclude other parts.
    for (ci, k) in &keepouts {
        for (c, body, _) in &bodies {
            if c.refdes != b.components[*ci].refdes && body.intersects(k) {
                o.push(6, "keepout", Severity::Error, &c.refdes, comp_at(c), format!("{} sits in the antenna keep-out of {}", c.refdes, b.components[*ci].refdes));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::demo_board;
    use crate::parts::Library;
    use crate::route::autoroute;

    #[test]
    fn unrouted_board_reports_opens_and_blocks_export() {
        let b = demo_board(&Library::builtin()).unwrap();
        let r = run(&b);
        assert!(r.diagnostics.iter().any(|d| d.check == "open-net"));
        assert!(r.export_blocked());
    }

    #[test]
    fn removing_a_strap_resistor_is_caught() {
        let mut b = demo_board(&Library::builtin()).unwrap();
        let i = b.components.iter().position(|c| c.why.starts_with("IO8 strapping")).unwrap();
        b.components.remove(i);
        let r = run(&b);
        assert!(r.diagnostics.iter().any(|d| d.check == "strap-missing-pull" && d.message.contains("IO8")));
    }

    #[test]
    fn wrong_rail_is_an_overvoltage() {
        let lib = Library::builtin();
        let mut b = Board::new("t", 34.0, 50.0);
        crate::blocks::add_block(&mut b, &lib, "esp32_c3_module", &serde_json::json!({"v3": "VBUS"}), Pt::mm(17.0, 36.9), "").unwrap();
        b.ensure_net("VBUS", NetKind::Power, Some(5.0));
        let r = run(&b);
        assert!(r.diagnostics.iter().any(|d| d.check == "overvoltage"), "{:#?}", r.diagnostics);
    }

    #[test]
    fn moving_a_part_reroutes_only_what_it_disturbed() {
        use crate::route::{nets_disturbed_by, route_nets};
        let mut b = demo_board(&Library::builtin()).unwrap();
        autoroute(&mut b);
        // The LED's series resistor, moved a few millimetres as a user would drag it.
        let ci = b.components.iter().position(|c| c.why.starts_with("LED current limit")).unwrap();
        let untouched: Vec<_> = b.tracks.iter().filter(|t| t.net == "USB_DP" || t.net == "EN").cloned().collect();
        b.components[ci].pos = b.components[ci].pos.add(Pt::mm(1.5, 3.0));
        let nets = nets_disturbed_by(&b, ci);
        assert!(nets.contains(&"IO10".to_string()), "{nets:?}");
        assert!(!nets.contains(&"USB_DP".to_string()), "{nets:?}");
        let report = route_nets(&mut b, &nets);
        assert!(report.nets_failed.is_empty(), "{:?}", report.nets_failed);
        // Nets the move did not touch keep exactly the tracks they had.
        let after: Vec<_> = b.tracks.iter().filter(|t| t.net == "USB_DP" || t.net == "EN").cloned().collect();
        assert_eq!(untouched, after);
        let errors: Vec<_> = run(&b).diagnostics.into_iter().filter(|d| d.severity == Severity::Error).map(|d| d.message).collect();
        assert!(errors.is_empty(), "{errors:#?}");
    }

    #[test]
    fn demo_board_routes_clean() {
        let mut b = demo_board(&Library::builtin()).unwrap();
        let rep = autoroute(&mut b);
        assert!(rep.nets_failed.is_empty(), "failed: {:?}", rep.nets_failed);
        let r = run(&b);
        let errors: Vec<_> = r.diagnostics.iter().filter(|d| d.severity == Severity::Error).map(|d| &d.message).collect();
        assert!(errors.is_empty(), "{errors:#?}");
    }
}

/// The tightest features actually on the board. PCBWay prices by these.
#[derive(Copy, Clone, Debug, Serialize)]
pub struct Measured {
    pub min_track: Nm,
    pub min_space: Nm,
    pub min_hole: Nm,
    pub holes: usize,
}

pub fn measure(b: &Board) -> Measured {
    let copper = b.copper();
    let boxes: Vec<[f64; 4]> = copper.iter().map(|c| c.shape.bbox()).collect();
    let mut space = f64::MAX;
    for i in 0..copper.len() {
        for j in i + 1..copper.len() {
            let (ci, cj) = (&copper[i], &copper[j]);
            if ci.layer != cj.layer || ci.owner == cj.owner || (ci.net.is_some() && ci.net == cj.net) {
                continue;
            }
            let (a, c) = (boxes[i], boxes[j]);
            if a[0] - c[2] > space || c[0] - a[2] > space || a[1] - c[3] > space || c[1] - a[3] > space {
                continue;
            }
            space = space.min(ci.shape.dist(&cj.shape));
        }
    }
    let holes = b.holes();
    Measured {
        min_track: b.tracks.iter().map(|t| t.width).min().unwrap_or(0),
        min_space: if space == f64::MAX { 0 } else { space.max(0.0) as Nm },
        min_hole: holes.iter().map(|h| h.size[0].min(h.size[1])).min().unwrap_or(0),
        holes: holes.len(),
    }
}
