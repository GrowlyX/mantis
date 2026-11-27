//! The board IR: the single source of truth every view and export projects from.

use crate::footprint::{Footprint, Pad, PadKind, Xf};
use crate::geom::{Nm, Pt, Rect, Shape, mm};
use crate::parts::{Library, Part};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use uuid::Uuid;

pub const SCHEMA: u32 = 1;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
pub enum Layer {
    Top,
    Bottom,
}

impl Layer {
    pub fn other(self) -> Layer {
        match self {
            Layer::Top => Layer::Bottom,
            Layer::Bottom => Layer::Top,
        }
    }
    pub fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Intent {
    pub purpose: String,
    #[serde(default)]
    pub requirements: Vec<String>,
}

/// Rounded-rectangle outline with its bottom-left corner at the origin.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Outline {
    pub w: Nm,
    pub h: Nm,
    pub r: Nm,
}

impl Outline {
    pub fn rect(&self) -> Rect {
        Rect::new(Pt::new(0, 0), Pt::new(self.w, self.h))
    }
    pub fn shape(&self) -> Shape {
        Shape::rect(Pt::new(self.w / 2, self.h / 2), self.w, self.h, 0, self.r)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stackup {
    pub copper_layers: u32,
    pub thickness: Nm,
    pub copper_oz: f64,
    pub finish: String,
    pub mask_color: String,
    pub silk_color: String,
}

/// Design rules the router aims for. The fab profile holds the hard limits.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rules {
    pub clearance: Nm,
    pub track_signal: Nm,
    pub track_power: Nm,
    pub via_dia: Nm,
    pub via_drill: Nm,
    pub edge_clearance: Nm,
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            clearance: mm(0.15),
            track_signal: mm(0.2),
            track_power: mm(0.4),
            via_dia: mm(0.6),
            via_drill: mm(0.3),
            edge_clearance: mm(0.3),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NetKind {
    Signal,
    Power,
    Ground,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Net {
    pub kind: NetKind,
    /// Nominal rail voltage, when the net is a supply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voltage: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Component {
    pub id: Uuid,
    pub refdes: String,
    pub mpn: String,
    pub pos: Pt,
    pub rot: i32,
    pub side: Layer,
    /// Pad name to net name. Pads that share a name share the net.
    pub pins: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
    #[serde(default)]
    pub dnp: bool,
    /// Why this component exists, in words. Shown in the UI and the audit.
    pub why: String,
}

impl Component {
    pub fn xf(&self) -> Xf {
        Xf { pos: self.pos, rot: self.rot, flip: self.side == Layer::Bottom }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub net: String,
    pub layer: Layer,
    pub a: Pt,
    pub b: Pt,
    pub width: Nm,
}

impl Track {
    pub fn shape(&self) -> Shape {
        Shape::capsule(self.a, self.b, self.width / 2)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Via {
    pub net: String,
    pub pos: Pt,
    pub dia: Nm,
    pub drill: Nm,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Block {
    pub id: String,
    pub kind: String,
    pub params: serde_json::Value,
    pub origin: Pt,
    pub why: String,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScrewHead {
    /// A bare hole: no screw drawn.
    None,
    Pan,
    Countersunk,
    Socket,
}

/// Standard dimensions for one metric screw, in nanometres.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ScrewSpec {
    pub thread: Nm,
    /// Clearance hole, ISO 273 medium fit.
    pub hole: Nm,
    pub head_dia: Nm,
    pub head_height: Nm,
}

/// Dimensions for a thread size such as `M2.5` and a head style.
/// Pan heads follow ISO 7045, countersunk ISO 7046, socket caps ISO 4762.
pub fn screw_spec(thread: &str, head: ScrewHead) -> Option<ScrewSpec> {
    // thread, clearance hole, then (head diameter, head height) for pan, countersunk, socket
    const TABLE: [(&str, f64, f64, [(f64, f64); 3]); 7] = [
        ("M1.6", 1.6, 1.8, [(3.2, 1.3), (3.0, 0.96), (3.0, 1.6)]),
        ("M2", 2.0, 2.4, [(4.0, 1.6), (3.8, 1.2), (3.8, 2.0)]),
        ("M2.5", 2.5, 2.9, [(5.0, 2.1), (4.7, 1.5), (4.5, 2.5)]),
        ("M3", 3.0, 3.4, [(5.6, 2.4), (5.5, 1.65), (5.5, 3.0)]),
        ("M4", 4.0, 4.5, [(8.0, 3.1), (8.4, 2.7), (7.0, 4.0)]),
        ("M5", 5.0, 5.5, [(9.5, 3.7), (9.3, 2.7), (8.5, 5.0)]),
        ("M6", 6.0, 6.6, [(12.0, 4.6), (11.3, 3.3), (10.0, 6.0)]),
    ];
    let key = thread.trim().to_uppercase();
    let row = TABLE.iter().find(|r| r.0 == key)?;
    let (d, h) = match head {
        ScrewHead::Pan => row.3[0],
        ScrewHead::Countersunk => row.3[1],
        ScrewHead::Socket => row.3[2],
        ScrewHead::None => (row.2, 0.0),
    };
    Some(ScrewSpec { thread: mm(row.1), hole: mm(row.2), head_dia: mm(d), head_height: mm(h) })
}

/// A mounting hole, optionally with the screw that goes through it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MountHole {
    pub name: String,
    pub pos: Pt,
    /// Thread size, e.g. `M2`, `M2.5`, `M3`.
    pub thread: String,
    pub head: ScrewHead,
    /// Screw length under the head.
    pub length: Nm,
    /// The side the head is on.
    pub side: Layer,
}

impl MountHole {
    pub fn spec(&self) -> Option<ScrewSpec> {
        screw_spec(&self.thread, self.head)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MechKind {
    Display,
    Battery,
    Generic,
}

/// Something that belongs to the product but is not soldered to this board:
/// a display module on a header, a battery on a lead, a speaker. It is drawn
/// and checked for clearance, and listed separately when ordering.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mechanical {
    pub name: String,
    pub kind: MechKind,
    /// Centre on the board.
    pub pos: Pt,
    pub rot: i32,
    /// Width, length and thickness.
    pub size: [Nm; 3],
    pub side: Layer,
    /// Air gap between the board surface and the item's near face.
    pub gap: Nm,
    /// The component it plugs into, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attached_to: Option<String>,
    /// What fixes it in place, when it is not just plugged in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<Hold>,
    /// What to buy: a part number, an LCSC code or a description.
    #[serde(default)]
    pub part: String,
    pub why: String,
}

/// A CAD program: JavaScript that builds the mechanical parts from the board.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CadProgram {
    pub code: String,
    /// Values chosen for the parameters the program declares, where they differ from its defaults.
    #[serde(default)]
    pub params: std::collections::BTreeMap<String, f64>,
    #[serde(default)]
    pub why: String,
}

/// How an off-board item is fixed: stuck, clipped or screwed to something.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hold {
    /// `board`, or the name of an enclosure piece such as `Tray` or `Lid`.
    pub to: String,
    /// The means: double-sided foam tape, adhesive, a cable tie, two M2 screws.
    pub with: String,
}

impl Mechanical {
    /// Bottom and top of the item, millimetres from the board's top face.
    pub fn span(&self, board_thickness: Nm) -> (f64, f64) {
        let (lo, hi) = (crate::geom::to_mm(self.gap), crate::geom::to_mm(self.gap + self.size[2]));
        if self.side == Layer::Top { (lo, hi) } else { (-crate::geom::to_mm(board_thickness) - hi, -crate::geom::to_mm(board_thickness) - lo) }
    }

    pub fn rect(&self) -> Rect {
        let (w, h) = if self.rot.rem_euclid(180) == 90 { (self.size[1], self.size[0]) } else { (self.size[0], self.size[1]) };
        Rect::new(Pt::new(self.pos.x - w / 2, self.pos.y - h / 2), Pt::new(self.pos.x + w / 2, self.pos.y + h / 2))
    }
}

/// A recorded decision to accept a failing check.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Waiver {
    pub check: String,
    pub subject: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    pub actor: String,
    pub op: String,
    pub detail: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Board {
    pub schema: u32,
    pub name: String,
    pub intent: Intent,
    pub outline: Outline,
    pub stackup: Stackup,
    pub rules: Rules,
    pub fab_profile: String,
    /// Snapshot of every part and footprint in use, so a board file stands alone.
    pub parts: BTreeMap<String, Part>,
    pub footprints: BTreeMap<String, Footprint>,
    pub blocks: Vec<Block>,
    pub components: Vec<Component>,
    pub nets: BTreeMap<String, Net>,
    pub tracks: Vec<Track>,
    pub vias: Vec<Via>,
    #[serde(default)]
    pub mechanicals: Vec<Mechanical>,
    #[serde(default)]
    pub mount_holes: Vec<MountHole>,
    /// Loose wires between connectors and off-board items.
    #[serde(default)]
    pub wires: Vec<crate::wires::Wire>,
    /// The enclosure as declared; its pieces are derived by `mech::build`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enclosure: Option<crate::mech::EnclosureSpec>,
    /// The program that draws the product's mechanical parts. Its solids are derived by
    /// running it against this board, so they follow the board when it changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cad: Option<CadProgram>,
    /// The product's parametric parts and assemblies: feature trees, joints and links, in
    /// the Mantis design format. Their solids are built from it, like the program's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<mantis_design::Design>,
    /// Materials and colours chosen in the app for mechanical parts, by part name. They win
    /// over what the part was drawn with, and leave its shape alone.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub finishes: BTreeMap<String, crate::mech::Finish>,
    pub waivers: Vec<Waiver>,
    pub log: Vec<LogEntry>,
}

/// A copper primitive on one layer, tagged with its net and owner.
#[derive(Clone, Debug)]
pub struct Copper {
    pub shape: Shape,
    pub layer: Layer,
    /// `None` for copper that belongs to no net (an unconnected pad).
    pub net: Option<String>,
    pub owner: Owner,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Owner {
    Pad { comp: usize, pad: usize },
    Track(usize),
    Via(usize),
    Mount(usize),
}

#[derive(Clone, Debug)]
pub struct Hole {
    pub shape: Shape,
    pub size: [Nm; 2],
    pub plated: bool,
    pub owner: Owner,
}

impl Board {
    pub fn new(name: &str, w_mm: f64, h_mm: f64) -> Board {
        Board {
            schema: SCHEMA,
            name: name.to_string(),
            intent: Intent::default(),
            outline: Outline { w: mm(w_mm), h: mm(h_mm), r: mm(2.0) },
            stackup: Stackup {
                copper_layers: 2,
                thickness: mm(1.6),
                copper_oz: 1.0,
                finish: "HASL lead-free".into(),
                mask_color: "green".into(),
                silk_color: "white".into(),
            },
            rules: Rules::default(),
            fab_profile: "pcbway-standard".into(),
            parts: BTreeMap::new(),
            footprints: BTreeMap::new(),
            blocks: vec![],
            components: vec![],
            nets: BTreeMap::new(),
            tracks: vec![],
            vias: vec![],
            mechanicals: vec![],
            mount_holes: vec![],
            wires: vec![],
            enclosure: None,
            cad: None,
            design: None,
            finishes: BTreeMap::new(),
            waivers: vec![],
            log: vec![],
        }
    }

    pub fn comp(&self, refdes: &str) -> Option<&Component> {
        self.components.iter().find(|c| c.refdes == refdes)
    }

    pub fn comp_index(&self, refdes: &str) -> Option<usize> {
        self.components.iter().position(|c| c.refdes == refdes)
    }

    pub fn part_of(&self, c: &Component) -> Option<&Part> {
        self.parts.get(&c.mpn)
    }

    pub fn footprint_of(&self, c: &Component) -> Option<&Footprint> {
        self.footprints.get(&self.parts.get(&c.mpn)?.footprint)
    }

    pub fn next_ref(&self, prefix: &str) -> String {
        let n = self
            .components
            .iter()
            .filter_map(|c| c.refdes.strip_prefix(prefix)?.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        format!("{prefix}{}", n + 1)
    }

    pub fn ensure_net(&mut self, name: &str, kind: NetKind, voltage: Option<f64>) {
        let n = self.nets.entry(name.to_string()).or_insert(Net { kind, voltage: None });
        if kind != NetKind::Signal {
            n.kind = kind;
        }
        if voltage.is_some() {
            n.voltage = voltage;
        }
    }

    /// Place a part. `conns` maps pin names (or pad names) to net names.
    #[allow(clippy::too_many_arguments)]
    pub fn add_component(&mut self, lib: &Library, mpn: &str, pos: Pt, rot: i32, conns: &[(&str, &str)], block: Option<&str>, why: &str) -> Result<String> {
        let part = lib.part(mpn).or_else(|| self.parts.get(mpn)).with_context(|| format!("unknown part {mpn}"))?.clone();
        let fp = lib
            .footprints
            .get(&part.footprint)
            .or_else(|| self.footprints.get(&part.footprint))
            .with_context(|| format!("{mpn}: unknown footprint {}", part.footprint))?
            .clone();
        let mut pins = BTreeMap::new();
        for (pin, net) in conns {
            let pads = part.pads_of(pin);
            if pads.is_empty() {
                bail!("{mpn} has no pin named {pin}");
            }
            for pad in pads {
                pins.insert(pad.to_string(), net.to_string());
            }
            self.ensure_net(net, NetKind::Signal, None);
        }
        let refdes = self.next_ref(&part.prefix);
        self.footprints.insert(fp.name.clone(), fp);
        self.parts.insert(part.mpn.clone(), part);
        self.components.push(Component {
            id: Uuid::now_v7(),
            refdes: refdes.clone(),
            mpn: mpn.to_string(),
            pos,
            rot,
            side: Layer::Top,
            pins,
            block: block.map(String::from),
            dnp: false,
            why: why.to_string(),
        });
        Ok(refdes)
    }

    /// Every (component index, pad index) on a net.
    pub fn net_pads(&self, net: &str) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (ci, c) in self.components.iter().enumerate() {
            let Some(fp) = self.footprint_of(c) else { continue };
            for (pi, pad) in fp.pads.iter().enumerate() {
                if pad.has_copper() && c.pins.get(&pad.name).is_some_and(|n| n == net) {
                    out.push((ci, pi));
                }
            }
        }
        out
    }

    pub fn pad(&self, comp: usize, pad: usize) -> Option<(&Component, &Pad)> {
        let c = self.components.get(comp)?;
        Some((c, self.footprint_of(c)?.pads.get(pad)?))
    }

    /// All copper on the board, layer by layer. Through-hole pads and vias appear on both layers.
    pub fn copper(&self) -> Vec<Copper> {
        let mut out = Vec::new();
        for (ci, c) in self.components.iter().enumerate() {
            let Some(fp) = self.footprint_of(c) else { continue };
            let xf = c.xf();
            for (pi, pad) in fp.pads.iter().enumerate() {
                let layers: &[Layer] = match pad.kind {
                    PadKind::Smd => &[c.side],
                    PadKind::Tht => &[Layer::Top, Layer::Bottom],
                    _ => continue,
                };
                for &layer in layers {
                    out.push(Copper {
                        shape: pad.shape(&xf),
                        layer,
                        net: c.pins.get(&pad.name).cloned(),
                        owner: Owner::Pad { comp: ci, pad: pi },
                    });
                }
            }
        }
        for (i, t) in self.tracks.iter().enumerate() {
            out.push(Copper { shape: t.shape(), layer: t.layer, net: Some(t.net.clone()), owner: Owner::Track(i) });
        }
        for (i, v) in self.vias.iter().enumerate() {
            for layer in [Layer::Top, Layer::Bottom] {
                out.push(Copper { shape: Shape::circle(v.pos, v.dia / 2), layer, net: Some(v.net.clone()), owner: Owner::Via(i) });
            }
        }
        out
    }

    pub fn holes(&self) -> Vec<Hole> {
        let mut out = Vec::new();
        for (ci, c) in self.components.iter().enumerate() {
            let Some(fp) = self.footprint_of(c) else { continue };
            let xf = c.xf();
            for (pi, pad) in fp.pads.iter().enumerate() {
                if let (Some(size), Some(shape)) = (pad.drill, pad.drill_shape(&xf)) {
                    out.push(Hole { shape, size, plated: pad.kind == PadKind::Tht, owner: Owner::Pad { comp: ci, pad: pi } });
                }
            }
        }
        for (i, v) in self.vias.iter().enumerate() {
            out.push(Hole { shape: Shape::circle(v.pos, v.drill / 2), size: [v.drill, v.drill], plated: true, owner: Owner::Via(i) });
        }
        for (i, m) in self.mount_holes.iter().enumerate() {
            if let Some(spec) = m.spec() {
                out.push(Hole { shape: Shape::circle(m.pos, spec.hole / 2), size: [spec.hole, spec.hole], plated: false, owner: Owner::Mount(i) });
            }
        }
        out
    }

    /// Board-frame keep-out rectangles (no copper on any layer).
    pub fn keepouts(&self) -> Vec<(usize, Rect)> {
        let mut out = Vec::new();
        for (ci, c) in self.components.iter().enumerate() {
            let Some(fp) = self.footprint_of(c) else { continue };
            for k in &fp.keepouts {
                out.push((ci, c.xf().rect(k)));
            }
        }
        out
    }

    pub fn record(&mut self, actor: &str, op: &str, detail: serde_json::Value) {
        let seq = self.log.last().map_or(1, |e| e.seq + 1);
        self.log.push(LogEntry { seq, actor: actor.to_string(), op: op.to_string(), detail });
    }

    pub fn clear_routing(&mut self) {
        self.tracks.clear();
        self.vias.clear();
    }

    /// Canonical text form: stable key order, so diffs are meaningful.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Write a `.mantis` package: a directory holding the board and its operation log.
    pub fn save(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let mut body = self.clone();
        let log = std::mem::take(&mut body.log);
        std::fs::write(dir.join("board.json"), body.to_json()?)?;
        let lines: Vec<String> = log.iter().map(serde_json::to_string).collect::<Result<_, _>>()?;
        std::fs::write(dir.join("oplog.jsonl"), lines.join("\n") + "\n")?;
        Ok(())
    }

    /// A board from its JSON, as a store hands it over, operation log included.
    pub fn from_value(value: serde_json::Value) -> Result<Board> {
        let b: Board = serde_json::from_value(value)?;
        if b.schema > SCHEMA {
            bail!("board schema {} is newer than this build understands ({SCHEMA})", b.schema);
        }
        Ok(b)
    }

    pub fn load(dir: &Path) -> Result<Board> {
        let text = std::fs::read_to_string(dir.join("board.json")).with_context(|| format!("reading {}", dir.display()))?;
        let mut b: Board = serde_json::from_str(&text)?;
        if b.schema > SCHEMA {
            bail!("board schema {} is newer than this build understands ({SCHEMA})", b.schema);
        }
        if let Ok(log) = std::fs::read_to_string(dir.join("oplog.jsonl")) {
            b.log = log.lines().filter(|l| !l.trim().is_empty()).map(serde_json::from_str).collect::<Result<_, _>>()?;
        }
        Ok(b)
    }
}
