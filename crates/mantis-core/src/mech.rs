//! Enclosures, derived from the board.
//!
//! The board stores only an [`EnclosureSpec`]: style, wall, materials,
//! fasteners. The pieces themselves are rebuilt from the board on demand, the
//! way a layout is rebuilt from a schematic, so a moved connector moves its
//! opening and a taller part deepens the case.
//!
//! Every piece is a stack of flat layers, each a 2D region with a height
//! range. That covers trays, lids, plates, bosses, posts, windows, wall
//! openings and stepped countersinks, and it maps directly onto 3D printing,
//! laser cutting and three-axis milling.

use crate::board::{Board, Layer as Side, MechKind, ScrewHead, screw_spec};
use crate::check::Severity;
use crate::geom::{Nm, Pt, to_mm};
use geo::{Area, BooleanOps, Coord, LineString, MapCoords, MultiPolygon, Polygon, TriangulateEarcut};
use serde::{Deserialize, Serialize};

pub type Region = MultiPolygon<f64>;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Process {
    /// Fused-filament or resin printing.
    Print3d,
    /// Cut from flat sheet: acrylic, plywood, thin metal.
    LaserCut,
    /// Milled from solid.
    Cnc,
}

impl ButtonCap {
    /// A round cap sized from the button's body, with the usual printed fits.
    pub fn sized_for(board: &Board, refdes: &str) -> Option<ButtonCap> {
        let c = board.comp(refdes)?;
        let body = c.xf().rect(&board.footprint_of(c)?.body);
        let side = to_mm((body.max.x - body.min.x).min(body.max.y - body.min.y));
        let d = (((side * 0.7 + 1.5) * 2.0).round() / 2.0).clamp(4.0, 14.0);
        Some(ButtonCap {
            refdes: refdes.to_string(),
            round: true,
            size: [crate::geom::mm(d); 2],
            corner: crate::geom::mm(1.0),
            proud: crate::geom::mm(1.0),
            flange: crate::geom::mm(1.0),
            clearance: crate::geom::mm(0.25),
            chamfer: crate::geom::mm(0.4),
            socket: None,
            seat: None,
            fab: None,
            why: String::new(),
        })
    }

    /// The cap's narrowest width, millimetres.
    fn narrowest(&self) -> f64 {
        if self.round { to_mm(self.size[0]) } else { to_mm(self.size[0].min(self.size[1])) }
    }
}

impl Process {
    pub fn label(self) -> &'static str {
        match self {
            Process::Print3d => "3D print",
            Process::LaserCut => "Laser cut",
            Process::Cnc => "CNC",
        }
    }
    /// Thinnest wall the process makes reliably, in millimetres.
    fn min_wall(self) -> f64 {
        match self {
            Process::Print3d => 1.2,
            Process::LaserCut => 2.0,
            Process::Cnc => 1.0,
        }
    }
    /// Extra diameter a hole needs so a screw passes freely.
    fn hole_allowance(self) -> f64 {
        match self {
            Process::Print3d => 0.3,
            Process::LaserCut => 0.0,
            Process::Cnc => 0.1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fabrication {
    pub process: Process,
    /// PLA, PETG, ABS, resin, acrylic, plywood, aluminium 6061, and so on.
    pub material: String,
    pub color: String,
}

/// A material a mechanical part can be made from, and how it is made and looks.
#[derive(Clone, Copy, Debug)]
pub struct Material {
    /// As the app offers it and the order sheet names it.
    pub name: &'static str,
    pub process: Process,
    /// The colour it comes in when none is asked for.
    pub color: &'static str,
    pub metal: bool,
    /// How glossy it is, 0 (matte) to 255 (polished).
    pub shine: u8,
    /// Whether it takes a colour: printed plastic and anodizing do, bare metal and wood do not.
    pub colored: bool,
}

/// Every material the app offers, in the order it lists them.
pub const MATERIALS: &[Material] = &[
    Material { name: "PLA", process: Process::Print3d, color: "white", metal: false, shine: 40, colored: true },
    Material { name: "PETG", process: Process::Print3d, color: "black", metal: false, shine: 80, colored: true },
    Material { name: "ABS", process: Process::Print3d, color: "black", metal: false, shine: 30, colored: true },
    Material { name: "ASA", process: Process::Print3d, color: "grey", metal: false, shine: 30, colored: true },
    Material { name: "TPU", process: Process::Print3d, color: "black", metal: false, shine: 20, colored: true },
    Material { name: "Resin", process: Process::Print3d, color: "grey", metal: false, shine: 110, colored: true },
    Material { name: "Nylon PA12", process: Process::Print3d, color: "grey", metal: false, shine: 8, colored: true },
    Material { name: "Aluminium 6061", process: Process::Cnc, color: "natural", metal: true, shine: 150, colored: false },
    Material { name: "Anodized aluminium", process: Process::Cnc, color: "black", metal: true, shine: 110, colored: true },
    Material { name: "Stainless steel 304", process: Process::Cnc, color: "natural", metal: true, shine: 180, colored: false },
    Material { name: "Brass", process: Process::Cnc, color: "natural", metal: true, shine: 200, colored: false },
    Material { name: "Acrylic", process: Process::LaserCut, color: "clear", metal: false, shine: 220, colored: true },
    Material { name: "Plywood", process: Process::LaserCut, color: "natural", metal: false, shine: 6, colored: false },
];

/// The material a free-text name means, if it is one the app knows: "PETG", "anodised 6061",
/// "aluminum", "clear acrylic".
pub fn material(name: &str) -> Option<&'static Material> {
    let n = name.to_lowercase();
    let has = |k: &str| n.contains(k);
    let pick = |want: &str| MATERIALS.iter().find(|m| m.name == want);
    if has("anodi") {
        pick("Anodized aluminium")
    } else if has("alumin") || has("6061") || has("7075") {
        pick("Aluminium 6061")
    } else if has("steel") || has("stainless") {
        pick("Stainless steel 304")
    } else if has("brass") {
        pick("Brass")
    } else if has("acryl") || has("pmma") || has("perspex") {
        pick("Acrylic")
    } else if has("ply") || has("wood") {
        pick("Plywood")
    } else if has("nylon") || has("pa12") || has("pa 12") {
        pick("Nylon PA12")
    } else {
        MATERIALS.iter().find(|m| n.split(|c: char| !c.is_alphanumeric()).any(|w| w.eq_ignore_ascii_case(m.name)))
    }
}

/// The colours the app offers for a part, as names it understands, with how each looks.
pub const COLORS: &[(&str, [u8; 3])] = &[
    ("black", [34, 35, 38]),
    ("white", [232, 232, 228]),
    ("grey", [128, 132, 138]),
    ("red", [196, 44, 40]),
    ("orange", [232, 120, 30]),
    ("yellow", [232, 196, 40]),
    ("green", [40, 140, 78]),
    ("blue", [38, 92, 190]),
    ("purple", [120, 70, 180]),
    ("pink", [226, 110, 160]),
    ("clear", [196, 222, 236]),
];

/// A colour written as `#rrggbb`, or a name such as "black", "dark blue" or "smoke".
pub fn color_rgb(color: &str) -> Option<[u8; 3]> {
    let c = color.trim().to_lowercase();
    if let Some(hex) = c.strip_prefix('#')
        && hex.len() == 6
        && let Ok(v) = u32::from_str_radix(hex, 16)
    {
        return Some([(v >> 16) as u8, (v >> 8) as u8, v as u8]);
    }
    if c.contains("smoke") {
        return Some([40, 44, 52]);
    }
    let named = COLORS.iter().find(|(name, _)| c.contains(name) || (*name == "grey" && c.contains("gray"))).map(|(_, rgb)| *rgb);
    let extra = [("silver", [190, 194, 200]), ("gold", [212, 172, 72]), ("navy", [30, 46, 96]), ("teal", [28, 136, 140]), ("transparent", [196, 222, 236]), ("tint", [40, 44, 52])];
    named.or_else(|| extra.iter().find(|(name, _)| c.contains(name)).map(|(_, rgb)| *rgb)).map(|rgb| {
        // "Dark" and "light" shades of a named colour.
        let shade = |k: f32| rgb.map(|v| (v as f32 * k).min(255.) as u8);
        if c.contains("dark") { shade(0.65) } else if c.contains("light") { rgb.map(|v| v + (255 - v) / 2) } else { rgb }
    })
}

/// How a part is drawn: its colour, how see-through it is, and the kind of surface.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub rgb: [u8; 3],
    /// 255 is solid.
    pub alpha: u8,
    pub metal: bool,
    /// 0 is matte, 255 polished.
    pub shine: u8,
}

/// A material or colour chosen for one part in the app.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Finish {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

impl Fabrication {
    /// Display colour and opacity (255 is solid).
    pub fn appearance(&self) -> ([u8; 3], u8) {
        let look = self.look();
        (look.rgb, look.alpha)
    }

    /// How the part is drawn, from its material and colour.
    pub fn look(&self) -> Look {
        let c = self.color.to_lowercase();
        let known = material(&self.material);
        let m = self.material.to_lowercase();
        let clear = c.contains("clear") || c.contains("transparent") || c.contains("smoke") || c.contains("tint");
        let metal = known.is_some_and(|k| k.metal) || m.contains("metal");
        // Bare metal and wood are their own colour, whatever is written beside them.
        let natural = |name: &str| match name {
            "Brass" => [200, 168, 84],
            "Stainless steel 304" => [168, 172, 178],
            "Plywood" => [206, 170, 116],
            _ => [176, 180, 186],
        };
        let own = known.filter(|k| !k.colored).map(|k| natural(k.name));
        let rgb = own.or_else(|| color_rgb(&c)).unwrap_or_else(|| {
            if c.contains("natural") || metal {
                natural(known.map_or("", |k| k.name))
            } else if m.contains("wood") || m.contains("ply") {
                [206, 170, 116]
            } else {
                [58, 60, 66]
            }
        });
        Look { rgb, alpha: if clear { 90 } else { 255 }, metal, shine: known.map_or(if metal { 150 } else { 30 }, |k| k.shine) }
    }

    /// The same part in a material or colour chosen in the app. A change of material that
    /// is made another way changes how it is made too: aluminium is milled, acrylic is cut.
    pub fn with(&self, finish: &Finish) -> Fabrication {
        let mut out = self.clone();
        if let Some(name) = finish.material.as_deref().filter(|m| !m.trim().is_empty()) {
            out.material = name.to_string();
            if let Some(known) = material(name) {
                out.process = known.process;
                // A colour the new material cannot take gives way to its own.
                if !known.colored || (out.color.to_lowercase().contains("clear") && known.process != Process::LaserCut && known.name != "Resin") {
                    out.color = known.color.to_string();
                }
            }
        }
        // Bare metal and wood are their own colour; a colour chosen for something else waits
        // for a material that takes one.
        let takes_color = material(&out.material).is_none_or(|k| k.colored);
        if let Some(color) = finish.color.as_deref().filter(|c| !c.trim().is_empty() && takes_color) {
            out.color = color.to_string();
        }
        out
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaseStyle {
    /// A tray with walls and a lid.
    Shell,
    /// Two flat plates held apart by threaded spacers; the sides stay open.
    Sandwich,
}

/// An opening through the lid: a button hole, a vent, a light pipe.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LidHole {
    /// Centre on this component, when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refdes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pos: Option<Pt>,
    /// Diameter when round, else width and length.
    pub size: [Nm; 2],
    pub round: bool,
}

/// An opening through a wall for a component near the board edge.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WallOpening {
    pub refdes: String,
    pub margin: Nm,
}

/// A cap over a push button: it rests on the actuator, comes up through its own
/// hole in the lid, and a flange under the lid stops it falling out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ButtonCap {
    pub refdes: String,
    pub round: bool,
    /// Diameter when round, else width and length.
    pub size: [Nm; 2],
    /// Corner radius of a rectangular cap.
    pub corner: Nm,
    /// How far the top stands above the lid.
    pub proud: Nm,
    /// How far the retaining flange reaches past the cap all round.
    pub flange: Nm,
    /// Gap between the cap and its hole, all round.
    pub clearance: Nm,
    /// Bevel on the top edge.
    pub chamfer: Nm,
    /// A socket underneath that fits over the actuator: its diameter and depth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket: Option<[Nm; 2]>,
    /// Height of the actuator's top above the board, when it is not the part's height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat: Option<Nm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fab: Option<Fabrication>,
    pub why: String,
}

/// The height a custom part's dimensions are measured up from.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Datum {
    BoardTop,
    BoardBottom,
    LidTop,
    LidUnderside,
    /// The inside face of the tray floor or bottom plate.
    Floor,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Profile {
    Circle { d: Nm },
    Rect { w: Nm, l: Nm, r: Nm },
    Polygon { pts: Vec<Pt> },
}

/// One prism of a custom part: a profile carried through a height range, added or cut away.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Solid {
    pub cut: bool,
    pub profile: Profile,
    /// Centre of the profile, measured from the part's anchor.
    pub at: Pt,
    pub rot: i32,
    /// Bottom and top, measured up from the part's datum.
    pub z: [Nm; 2],
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PartOf {
    /// A separate piece with its own files.
    New,
    /// Material added to or cut from the lid or top plate.
    Top,
    /// Material added to or cut from the tray or bottom plate.
    Bottom,
}

/// A part drawn by hand, as a stack of prisms: a knob, a light pipe, a battery
/// clip, a rib in the tray, a vent in the lid.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CasePart {
    pub name: String,
    pub part_of: PartOf,
    /// A component, off-board item or mounting hole to measure from; the board origin when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    pub datum: Datum,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fab: Option<Fabrication>,
    /// What fixes a separate piece in place when its shape alone does not: glue, a press fit, tape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<crate::board::Hold>,
    pub solids: Vec<Solid>,
    pub why: String,
}

/// The enclosure as declared. Everything else is derived from it and the board.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnclosureSpec {
    pub style: CaseStyle,
    pub wall: Nm,
    pub floor: Nm,
    pub lid: Nm,
    /// Gap between the board edge and the inner wall.
    pub clearance: Nm,
    /// Least space under the board. Grows on its own to fit what is mounted there.
    pub standoff: Nm,
    /// Space left above the tallest part when nothing sets the lid height.
    pub headroom: Nm,
    pub lid_head: ScrewHead,
    pub bottom: Fabrication,
    pub top: Fabrication,
    /// How far the lid overlaps each edge of a display.
    pub window_inset: Nm,
    /// Open the wall for every connector at the board edge.
    pub auto_openings: bool,
    #[serde(default)]
    pub openings: Vec<WallOpening>,
    #[serde(default)]
    pub lid_holes: Vec<LidHole>,
    #[serde(default)]
    pub caps: Vec<ButtonCap>,
    #[serde(default)]
    pub parts: Vec<CasePart>,
    pub why: String,
}

#[derive(Clone, Debug)]
pub struct Slab {
    pub z0: f64,
    pub z1: f64,
    pub region: Region,
}

/// Where a piece comes from, so it can be edited or removed at its source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// Generated with the case: tray, lid, plates, spacers.
    Case,
    /// The cap on this button.
    Cap(String),
    /// The custom part of this name.
    Part(String),
    /// Drawn by the board's CAD program.
    Program,
}

/// A printed label stuck to a piece: what it shows, and where it lies on the piece's surface.
#[derive(Clone, Debug)]
pub struct Sticker {
    pub name: String,
    /// What is printed, as SVG with a view box of its size in millimetres.
    pub svg: String,
    /// Width and height, millimetres.
    pub size: [f64; 2],
    /// The patch of the piece's surface it covers, each corner with where it falls on the
    /// label: `[x, y, z, u, v]`, with `u` across and `v` down, both from 0 to 1.
    pub tris: Vec<[[f32; 5]; 3]>,
}

/// Where a label lands on a solid. It is laid along `facing` from in front of the solid and
/// takes the shape of the first surface it meets, so it wraps a curved lid as it would in
/// the hand. `origin` is any point on the line through its centre; `right` and `up` are the
/// label's own axes, square to `facing`. What faces away from `facing`, and what is hidden
/// behind a nearer surface, is left bare.
pub fn project_sticker(mesh: &[[[f32; 3]; 3]], origin: [f64; 3], facing: [f64; 3], right: [f64; 3], up: [f64; 3], size: [f64; 2]) -> Vec<[[f32; 5]; 3]> {
    type V = [f64; 3];
    let sub = |a: V, b: V| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let dot = |a: V, b: V| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let cross = |a: V, b: V| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let unit = |a: V| {
        let l = dot(a, a).sqrt().max(1e-12);
        [a[0] / l, a[1] / l, a[2] / l]
    };
    let (d, r, u) = (unit(facing), unit(right), unit(up));
    let (hw, hh) = (size[0] / 2.0, size[1] / 2.0);
    // A point of a clipped polygon: where it is, and where it falls across and up the label
    // and how far along `facing` it is.
    #[derive(Clone, Copy)]
    struct P {
        at: [f64; 3],
        s: f64,
        t: f64,
        depth: f64,
    }
    let point = |at: V| {
        let q = sub(at, origin);
        P { at, s: dot(q, r), t: dot(q, u), depth: dot(q, d) }
    };
    let lerp = |a: P, b: P, k: f64| {
        let at = [a.at[0] + (b.at[0] - a.at[0]) * k, a.at[1] + (b.at[1] - a.at[1]) * k, a.at[2] + (b.at[2] - a.at[2]) * k];
        P { at, s: a.s + (b.s - a.s) * k, t: a.t + (b.t - a.t) * k, depth: a.depth + (b.depth - a.depth) * k }
    };
    // Keep the part of a polygon on the inner side of one edge of the label.
    let clip = |poly: Vec<P>, side: &dyn Fn(&P) -> f64| -> Vec<P> {
        let mut out = Vec::with_capacity(poly.len() + 2);
        for i in 0..poly.len() {
            let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
            let (fa, fb) = (side(&a), side(&b));
            if fa >= 0.0 {
                out.push(a);
            }
            if (fa >= 0.0) != (fb >= 0.0) {
                out.push(lerp(a, b, fa / (fa - fb)));
            }
        }
        out
    };
    // Every piece of surface that faces the way the label is laid, cut to the label's outline.
    let mut pieces: Vec<Vec<P>> = Vec::new();
    for tri in mesh {
        let v = tri.map(|p| [p[0] as f64, p[1] as f64, p[2] as f64]);
        let n = unit(cross(sub(v[1], v[0]), sub(v[2], v[0])));
        if dot(n, d) < 0.2 {
            continue;
        }
        let mut poly: Vec<P> = v.iter().map(|p| point(*p)).collect();
        if poly.iter().all(|p| p.s > hw) || poly.iter().all(|p| p.s < -hw) || poly.iter().all(|p| p.t > hh) || poly.iter().all(|p| p.t < -hh) {
            continue;
        }
        for side in [&|p: &P| hw - p.s, &|p: &P| p.s + hw, &|p: &P| hh - p.t, &|p: &P| p.t + hh] as [&dyn Fn(&P) -> f64; 4] {
            poly = clip(poly, side);
            if poly.len() < 3 {
                break;
            }
        }
        if poly.len() >= 3 {
            pieces.push(poly);
        }
    }
    // Of surfaces one behind another (the top of a tray's wall and its floor), only the
    // nearest is covered.
    let inside = |p: (f64, f64), a: &P, b: &P, c: &P| -> Option<f64> {
        let area = (b.s - a.s) * (c.t - a.t) - (b.t - a.t) * (c.s - a.s);
        if area.abs() < 1e-12 {
            return None;
        }
        let w0 = ((b.s - p.0) * (c.t - p.1) - (b.t - p.1) * (c.s - p.0)) / area;
        let w1 = ((c.s - p.0) * (a.t - p.1) - (c.t - p.1) * (a.s - p.0)) / area;
        let w2 = 1.0 - w0 - w1;
        (w0 >= -1e-9 && w1 >= -1e-9 && w2 >= -1e-9).then_some(w0 * a.depth + w1 * b.depth + w2 * c.depth)
    };
    let fans: Vec<Vec<[P; 3]>> = pieces.iter().map(|poly| (1..poly.len() - 1).map(|i| [poly[0], poly[i], poly[i + 1]]).collect()).collect();
    let mut out = Vec::new();
    for (i, fan) in fans.iter().enumerate() {
        for tri in fan {
            let centre = ((tri[0].s + tri[1].s + tri[2].s) / 3.0, (tri[0].t + tri[1].t + tri[2].t) / 3.0);
            let depth = (tri[0].depth + tri[1].depth + tri[2].depth) / 3.0;
            let hidden = fans.iter().enumerate().any(|(j, other)| j != i && other.iter().any(|o| inside(centre, &o[0], &o[1], &o[2]).is_some_and(|z| z > depth + 0.05)));
            if hidden {
                continue;
            }
            // Laid a twentieth of a millimetre proud of the surface, so it is drawn over it.
            out.push(tri.map(|p| {
                let at = [p.at[0] + d[0] * 0.05, p.at[1] + d[1] * 0.05, p.at[2] + d[2] * 0.05];
                [at[0] as f32, at[1] as f32, at[2] as f32, ((p.s + hw) / size[0]) as f32, ((hh - p.t) / size[1]) as f32]
            }));
        }
    }
    out
}

/// A piece as a true solid from the CAD kernel, already turned into what the rest of
/// the app needs: triangles to draw and print, its measured volume, and a STEP file.
#[derive(Clone, Debug, Default)]
pub struct SolidData {
    /// Outward-facing triangles, fine enough to print from.
    pub tris: Vec<[[f32; 3]; 3]>,
    /// A coarser skin of the same solid, for collision.
    pub coarse: Vec<[[f32; 3]; 3]>,
    pub volume: f64,
    /// `[x0, y0, z0, x1, y1, z1]`.
    pub bounds: [f64; 6],
    /// The exact geometry as a STEP file, for machining and for other CAD tools.
    pub step: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Piece {
    pub name: String,
    pub source: Source,
    pub fab: Fabrication,
    /// Printed labels stuck to its outside.
    pub stickers: Vec<Sticker>,
    pub slabs: Vec<Slab>,
    /// Set when the piece is a kernel solid, in which case `slabs` is empty.
    pub solid: Option<std::sync::Arc<SolidData>>,
    /// Which way it moves in an exploded view: -1 down, +1 up.
    pub explode: f32,
}

#[derive(Clone, Debug)]
pub struct Fastener {
    pub pos: [f64; 2],
    pub thread: String,
    pub head: ScrewHead,
    /// Height of the surface the head bears on, and which way the screw points.
    pub seat: f64,
    pub down: bool,
    pub length: f64,
    pub explode: f32,
}

#[derive(Clone, Debug)]
pub struct Spacer {
    pub pos: [f64; 2],
    pub z0: f64,
    pub z1: f64,
    pub radius: f64,
    /// Diameter of the hole through it.
    pub bore: f64,
    /// True when the hole is tapped, so a screw holds in it.
    pub threaded: bool,
    /// Length of the threaded stud standing up from its top; zero for none.
    pub stud: f64,
    pub explode: f32,
}

/// One separately moving thing in the assembled product.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Member {
    /// The board with everything soldered to it.
    Board,
    /// An enclosure piece, by its index in [`Assembly::pieces`].
    Piece(usize),
    Fastener(usize),
    Spacer(usize),
    /// An off-board item, by its index in the board's list.
    Item(usize),
}

#[derive(Clone, Debug, Serialize)]
pub struct Hardware {
    pub item: String,
    pub qty: usize,
}

#[derive(Clone, Debug)]
pub struct Problem {
    pub severity: Severity,
    pub check: &'static str,
    pub subject: String,
    pub message: String,
}

#[derive(Clone, Debug, Default)]
pub struct Assembly {
    pub pieces: Vec<Piece>,
    pub fasteners: Vec<Fastener>,
    pub spacers: Vec<Spacer>,
    pub hardware: Vec<Hardware>,
    /// Choices the generator made that the user should know about.
    pub notes: Vec<String>,
    pub problems: Vec<Problem>,
    /// Outer size of the closed case, millimetres.
    pub size: [f64; 3],
    /// The space inside a closed case: `[x0, y0, z0, x1, y1, z1]`.
    pub cavity: Option<[f64; 6]>,
    /// Things known to be fixed to one another: a screw to the piece its thread holds in, a
    /// piece to what it is glued to. Found by whatever generated the assembly.
    pub joins: Vec<(Member, Member)>,
}

/// Runs a board's CAD program. Set once by the CAD crate, which this crate cannot depend on.
pub type Generator = fn(&Board) -> Option<Assembly>;
static GENERATOR: std::sync::OnceLock<Generator> = std::sync::OnceLock::new();

pub fn set_generator(g: Generator) {
    let _ = GENERATOR.set(g);
}

// Shapes -----------------------------------------------------------------------

fn poly(pts: Vec<[f64; 2]>) -> Region {
    let ring: Vec<Coord<f64>> = pts.into_iter().map(|p| Coord { x: p[0], y: p[1] }).collect();
    MultiPolygon(vec![Polygon::new(LineString(ring), vec![])])
}

pub fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Region {
    poly(vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]])
}

pub fn circle(cx: f64, cy: f64, r: f64) -> Region {
    let n = 48;
    poly((0..n).map(|i| {
        let a = i as f64 / n as f64 * std::f64::consts::TAU;
        [cx + r * a.cos(), cy + r * a.sin()]
    }).collect())
}

pub fn rounded_rect(x0: f64, y0: f64, x1: f64, y1: f64, r: f64) -> Region {
    let r = r.max(0.0).min((x1 - x0) / 2.0).min((y1 - y0) / 2.0);
    if r < 0.01 {
        return rect(x0, y0, x1, y1);
    }
    let mut pts = Vec::new();
    for (cx, cy, start) in [(x1 - r, y0 + r, -90.0f64), (x1 - r, y1 - r, 0.0), (x0 + r, y1 - r, 90.0), (x0 + r, y0 + r, 180.0)] {
        for i in 0..=10 {
            let a = (start + 9.0 * i as f64).to_radians();
            pts.push([cx + r * a.cos(), cy + r * a.sin()]);
        }
    }
    poly(pts)
}

fn empty() -> Region {
    MultiPolygon(vec![])
}

fn turn(p: [f64; 2], deg: i32) -> [f64; 2] {
    let (s, c) = (deg as f64).to_radians().sin_cos();
    [p[0] * c - p[1] * s, p[0] * s + p[1] * c]
}

/// A profile as a region: turned, moved to `centre`, and grown by `grow` all round (shrunk when negative).
fn outline(profile: &Profile, centre: [f64; 2], rot: i32, grow: f64) -> Region {
    let local = match profile {
        Profile::Circle { d } => {
            let r = to_mm(*d) / 2.0 + grow;
            if r <= 0.01 {
                return empty();
            }
            return circle(centre[0], centre[1], r);
        }
        Profile::Rect { w, l, r } => {
            let (hw, hl) = (to_mm(*w) / 2.0 + grow, to_mm(*l) / 2.0 + grow);
            if hw <= 0.01 || hl <= 0.01 {
                return empty();
            }
            rounded_rect(-hw, -hl, hw, hl, to_mm(*r) + grow)
        }
        Profile::Polygon { pts } => {
            if pts.len() < 3 {
                return empty();
            }
            poly(pts.iter().map(|p| [to_mm(p.x), to_mm(p.y)]).collect())
        }
    };
    local.map_coords(|c| {
        let p = turn([c.x, c.y], rot);
        Coord { x: p[0] + centre[0], y: p[1] + centre[1] }
    })
}

/// The heights a custom part can be measured from, once the case is sized.
#[derive(Copy, Clone, Default)]
struct Levels {
    board_bottom: f64,
    lid_under: f64,
    lid_top: f64,
    floor: f64,
    /// The outside face of the floor.
    base: f64,
}

impl Levels {
    fn of(&self, d: Datum) -> f64 {
        match d {
            Datum::BoardTop => 0.0,
            Datum::BoardBottom => self.board_bottom,
            Datum::LidTop => self.lid_top,
            Datum::LidUnderside => self.lid_under,
            Datum::Floor => self.floor,
        }
    }
}

/// Free play between a cap's flange and the lid, so the cap never preloads the switch.
const CAP_PLAY: f64 = 0.15;
/// Thinnest retaining flange worth making.
const CAP_FLANGE_MIN: f64 = 0.6;

fn part_features(part: &CasePart, origin: ([f64; 2], i32), lv: &Levels) -> Vec<Feature> {
    let (base, (c, rot)) = (lv.of(part.datum), origin);
    part.solids
        .iter()
        .filter(|s| s.z[1] > s.z[0])
        .map(|s| {
            let o = turn([to_mm(s.at.x), to_mm(s.at.y)], rot);
            Feature { add: !s.cut, z0: base + to_mm(s.z[0]), z1: base + to_mm(s.z[1]), region: outline(&s.profile, [c[0] + o[0], c[1] + o[1]], rot + s.rot, 0.0) }
        })
        .collect()
}

/// Volume two slab stacks share, ignoring faces that merely touch.
fn shared_volume(a: &[Slab], b: &[Slab]) -> f64 {
    let mut v = 0.0;
    for x in a {
        for y in b {
            let dz = x.z1.min(y.z1) - x.z0.max(y.z0) - 0.02;
            if dz > 0.0 {
                v += x.region.intersection(&y.region).unsigned_area() * dz;
            }
        }
    }
    v
}

/// One solid feature of a piece: material added or removed over a height range.
struct Feature {
    add: bool,
    z0: f64,
    z1: f64,
    region: Region,
}

/// Slice a feature list into slabs: within each height band, everything added minus everything removed.
fn slabs(features: &[Feature]) -> Vec<Slab> {
    let mut cuts: Vec<f64> = features.iter().flat_map(|f| [f.z0, f.z1]).collect();
    cuts.sort_by(f64::total_cmp);
    cuts.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
    let mut out = Vec::new();
    for band in cuts.windows(2) {
        let (z0, z1) = (band[0], band[1]);
        let mid = (z0 + z1) / 2.0;
        let live = |add: bool| features.iter().filter(move |f| f.add == add && f.z0 < mid && f.z1 > mid);
        let mut region = empty();
        for f in live(true) {
            region = region.union(&f.region);
        }
        for f in live(false) {
            region = region.difference(&f.region);
        }
        if region.unsigned_area() > 1e-6 {
            out.push(Slab { z0, z1, region });
        }
    }
    out
}

impl Piece {
    pub fn volume_mm3(&self) -> f64 {
        if let Some(s) = &self.solid {
            return s.volume;
        }
        self.slabs.iter().map(|s| s.region.unsigned_area() * (s.z1 - s.z0)).sum()
    }

    /// Lowest point, highest point and plan bounds: `[x0, y0, z0, x1, y1, z1]`.
    pub fn bounds(&self) -> [f64; 6] {
        if let Some(s) = &self.solid {
            return s.bounds;
        }
        let mut b = [f64::MAX, f64::MAX, f64::MAX, f64::MIN, f64::MIN, f64::MIN];
        for s in &self.slabs {
            b[2] = b[2].min(s.z0);
            b[5] = b[5].max(s.z1);
            for c in s.region.iter().flat_map(|p| p.exterior().coords()) {
                b[0] = b[0].min(c.x);
                b[1] = b[1].min(c.y);
                b[3] = b[3].max(c.x);
                b[4] = b[4].max(c.y);
            }
        }
        b
    }

    /// True when the piece is one flat sheet, so it can be cut from stock.
    pub fn is_flat(&self) -> bool {
        self.solid.is_none() && self.slabs.len() == 1
    }

    /// The outer skin as triangles with outward normals. Faces buried between
    /// two slabs are left out, so the result is a closed shell.
    pub fn mesh(&self) -> Vec<[[f32; 3]; 3]> {
        if let Some(s) = &self.solid {
            return s.tris.clone();
        }
        let mut tris = Vec::new();
        let mut flat = |region: &Region, z: f64, up: bool| {
            for p in region.iter() {
                for t in p.earcut_triangles() {
                    let v = |c: Coord<f64>| [c.x as f32, c.y as f32, z as f32];
                    let (a, b, c) = (v(t.v1()), v(t.v2()), v(t.v3()));
                    // Wind counter-clockwise seen from outside.
                    let ccw = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]) > 0.0;
                    tris.push(if ccw == up { [a, b, c] } else { [a, c, b] });
                }
            }
        };
        for (i, s) in self.slabs.iter().enumerate() {
            let touching = |z: f64, above: bool| {
                self.slabs.iter().enumerate().filter(|(j, o)| *j != i && ((if above { o.z0 } else { o.z1 }) - z).abs() < 1e-6).fold(empty(), |acc, (_, o)| acc.union(&o.region))
            };
            flat(&s.region.difference(&touching(s.z1, true)), s.z1, true);
            flat(&s.region.difference(&touching(s.z0, false)), s.z0, false);
        }
        for s in &self.slabs {
            for p in s.region.iter() {
                for (ring, is_outer) in std::iter::once((p.exterior(), true)).chain(p.interiors().iter().map(|r| (r, false))) {
                    // Walk outlines counter-clockwise and holes clockwise, so material is
                    // always on the left and the wall faces right, away from it.
                    let forward = is_outer == (signed_area(ring) > 0.0);
                    let pts: Vec<Coord<f64>> = if forward { ring.coords().cloned().collect() } else { ring.coords().rev().cloned().collect() };
                    for w in pts.windows(2) {
                        let (a, b) = (w[0], w[1]);
                        let v = |c: Coord<f64>, z: f64| [c.x as f32, c.y as f32, z as f32];
                        tris.push([v(a, s.z0), v(b, s.z0), v(b, s.z1)]);
                        tris.push([v(a, s.z0), v(b, s.z1), v(a, s.z1)]);
                    }
                }
            }
        }
        tris
    }
}

fn signed_area(ring: &LineString<f64>) -> f64 {
    ring.0.windows(2).map(|w| w[0].x * w[1].y - w[1].x * w[0].y).sum::<f64>() / 2.0
}

const SCREW_LENGTHS: [f64; 17] = [4.0, 5.0, 6.0, 8.0, 10.0, 12.0, 14.0, 16.0, 18.0, 20.0, 25.0, 30.0, 35.0, 40.0, 45.0, 50.0, 60.0];
const SPACER_LENGTHS: [f64; 13] = [3.0, 4.0, 5.0, 6.0, 8.0, 10.0, 12.0, 15.0, 18.0, 20.0, 25.0, 30.0, 40.0];
const SHEET_THICKNESSES: [f64; 7] = [1.5, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0];

/// Drill size for cutting a thread, by thread diameter in millimetres.
pub fn tap_drill(thread: f64) -> f64 {
    match (thread * 10.0).round() as i32 {
        16 => 1.25,
        20 => 1.6,
        25 => 2.05,
        30 => 2.5,
        40 => 3.3,
        50 => 4.2,
        _ => thread * 0.8,
    }
}

fn head_name(h: ScrewHead) -> &'static str {
    match h {
        ScrewHead::Pan => "pan head",
        ScrewHead::Countersunk => "countersunk",
        ScrewHead::Socket => "socket cap",
        ScrewHead::None => "",
    }
}

/// Build the enclosure for a board, or `None` when it has no enclosure spec.
pub fn build(board: &Board) -> Option<Assembly> {
    // A CAD program or a design, when the board has one, is the whole of the mechanical design.
    let mut asm = if board.cad.is_some() || board.design.is_some() { GENERATOR.get().and_then(|g| g(board))? } else { generate(board)? };
    // Materials and colours chosen in the app win over what the parts were drawn with.
    for piece in &mut asm.pieces {
        if let Some(finish) = board.finishes.get(&piece.name) {
            piece.fab = piece.fab.with(finish);
        }
    }
    Some(asm)
}

/// The enclosure the older 2.5D generator derives from `board.enclosure`.
fn generate(board: &Board) -> Option<Assembly> {
    let spec = board.enclosure.as_ref()?;
    let mut asm = Assembly::default();
    let mm = to_mm;
    let (w, h, r, t) = (mm(board.outline.w), mm(board.outline.h), mm(board.outline.r), mm(board.stackup.thickness));
    let (wall, floor, lid, gap) = (mm(spec.wall), mm(spec.floor), mm(spec.lid), mm(spec.clearance));
    let mut problem = |severity, check: &'static str, subject: &str, message: String| asm.problems.push(Problem { severity, check, subject: subject.to_string(), message });

    // What stands on each side of the board.
    struct Body {
        refdes: String,
        prefix: String,
        rect: [f64; 4],
        height: f64,
        top: bool,
        rot: i32,
    }
    let bodies: Vec<Body> = board
        .components
        .iter()
        .filter_map(|c| {
            let (part, fp) = (board.part_of(c)?, board.footprint_of(c)?);
            let b = c.xf().rect(&fp.body);
            Some(Body { refdes: c.refdes.clone(), prefix: part.prefix.clone(), rect: [mm(b.min.x), mm(b.min.y), mm(b.max.x), mm(b.max.y)], height: mm(part.body.size[2]), top: c.side == Side::Top, rot: c.rot })
        })
        .collect();
    let display = board.mechanicals.iter().find(|m| m.kind == MechKind::Display && m.side == Side::Top);

    // Where a fitted part can be measured from: a component, an off-board item or a mounting hole.
    let anchor = |name: &str| -> Option<([f64; 2], i32)> {
        if let Some(b) = bodies.iter().find(|b| b.refdes == name) {
            return Some(([(b.rect[0] + b.rect[2]) / 2.0, (b.rect[1] + b.rect[3]) / 2.0], b.rot));
        }
        if let Some(m) = board.mechanicals.iter().find(|m| m.name == name) {
            let rc = m.rect();
            return Some(([mm(rc.min.x + rc.max.x) / 2.0, mm(rc.min.y + rc.max.y) / 2.0], m.rot));
        }
        board.mount_holes.iter().find(|m| m.name == name).map(|m| ([mm(m.pos.x), mm(m.pos.y)], 0))
    };
    let origin_of = |part: &CasePart| match &part.anchor {
        Some(a) => anchor(a),
        None => Some(([0.0, 0.0], 0)),
    };
    for part in &spec.parts {
        if origin_of(part).is_none() {
            problem(Severity::Error, "case-part", &part.name, format!("{} is measured from {}, which is not on the board", part.name, part.anchor.as_deref().unwrap_or("nothing")));
        }
    }
    // Material the custom parts add to, or cut from, the lid and the tray.
    let custom = |of: PartOf, lv: &Levels| -> Vec<Feature> { spec.parts.iter().filter(|p| p.part_of == of).filter_map(|p| Some(part_features(p, origin_of(p)?, lv))).flatten().collect() };

    // Lid holes: stated ones first, then one under each cap, then one for every button tall enough to reach the lid.
    let mut holes: Vec<(String, Region)> = Vec::new();
    for hole in &spec.lid_holes {
        if hole.refdes.as_ref().is_some_and(|r| spec.caps.iter().any(|c| &c.refdes == r)) {
            // The cap on this button cuts its own hole.
            continue;
        }
        let centre = match (&hole.refdes, hole.pos) {
            (Some(r), _) => bodies.iter().find(|b| &b.refdes == r).map(|b| [(b.rect[0] + b.rect[2]) / 2.0, (b.rect[1] + b.rect[3]) / 2.0]),
            (None, Some(p)) => Some([mm(p.x), mm(p.y)]),
            _ => None,
        };
        match centre {
            Some(c) => {
                let (sx, sy) = (mm(hole.size[0]), mm(hole.size[1]));
                holes.push((hole.refdes.clone().unwrap_or_default(), if hole.round { circle(c[0], c[1], sx / 2.0) } else { rect(c[0] - sx / 2.0, c[1] - sy / 2.0, c[0] + sx / 2.0, c[1] + sy / 2.0) }));
            }
            None => problem(Severity::Error, "lid-hole", hole.refdes.as_deref().unwrap_or("lid"), format!("A lid hole names {}, which is not on the board", hole.refdes.as_deref().unwrap_or("nothing"))),
        }
    }

    struct CapPlan<'a> {
        cap: &'a ButtonCap,
        centre: [f64; 2],
        rot: i32,
        /// Top of the actuator, and the underside of the cap (lower when it has a socket).
        seat: f64,
        bottom: f64,
        profile: Profile,
    }
    let mut caps: Vec<CapPlan> = Vec::new();
    for cap in &spec.caps {
        let Some(b) = bodies.iter().find(|b| b.refdes == cap.refdes) else {
            problem(Severity::Error, "cap", &cap.refdes, format!("A button cap names {}, which is not on the board", cap.refdes));
            continue;
        };
        if !b.top {
            problem(Severity::Error, "cap", &cap.refdes, format!("{} is on the underside of the board. A cap comes up through the lid, so its button must be on top.", cap.refdes));
            continue;
        }
        let seat = cap.seat.map(mm).unwrap_or(b.height);
        let depth = cap.socket.map_or(0.0, |s| mm(s[1])).clamp(0.0, (seat - 0.2).max(0.0));
        let profile = if cap.round { Profile::Circle { d: cap.size[0] } } else { Profile::Rect { w: cap.size[0], l: cap.size[1], r: cap.corner } };
        let centre = [(b.rect[0] + b.rect[2]) / 2.0, (b.rect[1] + b.rect[3]) / 2.0];
        holes.push((cap.refdes.clone(), outline(&profile, centre, b.rot, mm(cap.clearance))));
        caps.push(CapPlan { cap, centre, rot: b.rot, seat, bottom: seat - depth, profile });
    }

    // Height of the cavity above the board.
    let ordinary = bodies.iter().filter(|b| b.top && !(b.prefix == "SW" || holes.iter().any(|h| h.0 == b.refdes))).map(|b| b.height).fold(0.0, f64::max);
    let over_board = board.mechanicals.iter().filter(|m| m.side == Side::Top && m.kind != MechKind::Display).map(|m| mm(m.gap + m.size[2])).fold(0.0, f64::max);
    let mut ceiling = ordinary.max(over_board) + mm(spec.headroom);
    if let Some(d) = display {
        let face = mm(d.gap + d.size[2]);
        if ceiling - mm(spec.headroom) > face {
            asm.notes.push(format!("{} sits {:.1} mm below the lid because other parts are taller than it", d.name, ceiling - face));
        } else {
            ceiling = face + 0.2;
        }
    }
    // A cap needs room between the button and the lid for the flange that keeps it in.
    for c in &caps {
        let need = c.bottom + CAP_FLANGE_MIN + CAP_PLAY;
        if need > ceiling + 1e-6 {
            asm.notes.push(format!(
                "Lid raised from {ceiling:.1} to {need:.1} mm above the board so the cap on {} has room for its retaining flange{}. A cap with a socket over the actuator sits lower.",
                c.cap.refdes,
                if display.is_some() { ", which leaves the display below the lid" } else { "" }
            ));
            ceiling = need;
        }
    }
    let reaching: Vec<&Body> = bodies.iter().filter(|b| b.top && b.prefix == "SW" && b.height > ceiling - 2.5 && !holes.iter().any(|h| h.0 == b.refdes)).collect();
    for b in reaching {
        let d = ((b.rect[2] - b.rect[0]).min(b.rect[3] - b.rect[1]) * 0.6 + 1.0).max(3.0);
        holes.push((b.refdes.clone(), circle((b.rect[0] + b.rect[2]) / 2.0, (b.rect[1] + b.rect[3]) / 2.0, d / 2.0)));
        asm.notes.push(format!("{} gets a bare {:.1} mm hole in the lid, sized from its body. Give it a button cap for a proper pressable cover.", b.refdes, d));
    }
    for b in bodies.iter().filter(|b| b.top && b.height > ceiling + 0.01 && !holes.iter().any(|h| h.0 == b.refdes)) {
        problem(Severity::Error, "case-height", &b.refdes, format!("{} is {:.1} mm tall but the lid sits {:.1} mm above the board", b.refdes, b.height, ceiling));
    }

    // Space under the board.
    let under = bodies.iter().filter(|b| !b.top).map(|b| b.height).fold(0.0, f64::max).max(board.mechanicals.iter().filter(|m| m.side == Side::Bottom).map(|m| mm(m.gap + m.size[2])).fold(0.0, f64::max));
    let mut standoff = mm(spec.standoff).max(under + 0.5).max(3.0);

    let thread_name = board.mount_holes.first().map(|m| m.thread.clone()).unwrap_or_else(|| "M2.5".into());
    let Some(screw) = screw_spec(&thread_name, spec.lid_head) else {
        problem(Severity::Error, "case-screw", "enclosure", format!("{thread_name} is not a known screw size"));
        return Some(asm);
    };
    let (thread, head_d, head_h) = (mm(screw.thread), mm(screw.head_dia), mm(screw.head_height));
    if board.mount_holes.len() < 2 {
        problem(Severity::Error, "case-mounting", "enclosure", "The enclosure needs mounting holes in the board to hold it. Add at least two, ideally four near the corners.".into());
    }
    if board.mount_holes.iter().any(|m| m.thread != thread_name) {
        problem(Severity::Warning, "case-screw", "enclosure", format!("Mounting holes use mixed screw sizes; the enclosure uses {thread_name} for all of them"));
    }
    let posts: Vec<[f64; 2]> = board.mount_holes.iter().map(|m| [mm(m.pos.x), mm(m.pos.y)]).collect();

    let (ix0, iy0, ix1, iy1) = (-gap, -gap, w + gap, h + gap);
    let inner = rounded_rect(ix0, iy0, ix1, iy1, r + gap);
    let (ox0, oy0, ox1, oy1) = (ix0 - wall, iy0 - wall, ix1 + wall, iy1 + wall);
    let outer = rounded_rect(ox0, oy0, ox1, oy1, r + gap + wall);

    // Lid features shared by both styles.
    let through = thread + 0.4 + spec.top.process.hole_allowance();
    let mut lid_cuts: Vec<Region> = Vec::new();
    if let Some(d) = display {
        let rc = d.rect();
        let inset = mm(spec.window_inset);
        let (x0, y0, x1, y1) = (mm(rc.min.x) + inset, mm(rc.min.y) + inset, mm(rc.max.x) - inset, mm(rc.max.y) - inset);
        if x1 - x0 > 2.0 && y1 - y0 > 2.0 {
            lid_cuts.push(rounded_rect(x0, y0, x1, y1, 1.0));
        }
    }
    lid_cuts.extend(holes.iter().map(|h| h.1.clone()));

    let display_rect_mm = display.map(|d| { let rc = d.rect(); [mm(rc.min.x), mm(rc.min.y), mm(rc.max.x), mm(rc.max.y)] });
    let mut opened_refs: Vec<String> = Vec::new();
    let mut lid_height = ceiling;
    let levels: Levels;
    let screw_name = |len: f64, head: ScrewHead| format!("{thread_name} x {len:.0} mm {} screw", head_name(head));

    match spec.style {
        CaseStyle::Shell => {
            let lid_top = ceiling + lid;
            // Pick the screw first: the space under the board grows until a
            // standard length reaches the tray with at least 3 mm of thread.
            let pocket = spec.top.process != Process::LaserCut && lid >= head_h + 0.8 && spec.lid_head != ScrewHead::None;
            let seat = if pocket && spec.lid_head != ScrewHead::Countersunk { lid_top - head_h } else { lid_top };
            let grip = if spec.lid_head == ScrewHead::Countersunk { lid } else { seat - ceiling } + ceiling + t;
            let length = SCREW_LENGTHS.iter().find(|l| **l >= grip + 3.0).copied();
            if let Some(len) = length {
                let need = len - grip + 0.6;
                if need > standoff + 1e-6 {
                    asm.notes.push(format!("Space under the board raised from {standoff:.1} to {need:.1} mm so a standard {len:.0} mm screw fits"));
                    standoff = need;
                }
            }
            let (floor_top, floor_bot) = (-t - standoff, -t - standoff - floor);
            let lv = Levels { board_bottom: -t, lid_under: ceiling, lid_top, floor: floor_top, base: floor_bot };
            levels = lv;

            // Tray: floor, walls, a boss under each mounting hole.
            let mut tray = vec![
                Feature { add: true, z0: floor_bot, z1: floor_top, region: outer.clone() },
                Feature { add: true, z0: floor_top, z1: ceiling, region: outer.difference(&inner) },
            ];
            let boss_r = thread / 2.0 + 1.8;
            let pilot = match spec.bottom.process {
                Process::Cnc => tap_drill(thread),
                _ => thread * 0.85,
            };
            for p in &posts {
                tray.push(Feature { add: true, z0: floor_top, z1: -t, region: circle(p[0], p[1], boss_r) });
                tray.push(Feature { add: false, z0: floor_top, z1: -t, region: circle(p[0], p[1], pilot / 2.0) });
            }
            // Wall openings for connectors and anything else named.
            let mut opened: Vec<(String, f64)> = spec.openings.iter().map(|o| (o.refdes.clone(), mm(o.margin))).collect();
            if spec.auto_openings {
                let at_edge: Vec<String> = bodies
                    .iter()
                    .filter(|b| b.prefix == "J" && !opened.iter().any(|o| o.0 == b.refdes))
                    .filter(|b| b.rect[0].min(w - b.rect[2]).min(b.rect[1]).min(h - b.rect[3]) <= 1.5)
                    .map(|b| b.refdes.clone())
                    .collect();
                opened.extend(at_edge.into_iter().map(|r| (r, 0.6)));
            }
            opened_refs = opened.iter().map(|o| o.0.clone()).collect();
            for (refdes, margin) in &opened {
                let Some(b) = bodies.iter().find(|b| &b.refdes == refdes) else {
                    problem(Severity::Error, "case-opening", refdes, format!("An opening names {refdes}, which is not on the board"));
                    continue;
                };
                let d = [b.rect[0], w - b.rect[2], b.rect[1], h - b.rect[3]];
                let side = (0..4).min_by(|a, c| d[*a].total_cmp(&d[*c])).unwrap();
                if d[side] > 6.0 {
                    problem(Severity::Warning, "case-opening", refdes, format!("{refdes} is {:.1} mm from the board edge, so its wall opening would be a deep tunnel", d[side]));
                }
                let cut = match side {
                    0 => rect(ox0 - 1.0, b.rect[1] - margin, ix0 + 0.05, b.rect[3] + margin),
                    1 => rect(ix1 - 0.05, b.rect[1] - margin, ox1 + 1.0, b.rect[3] + margin),
                    2 => rect(b.rect[0] - margin, oy0 - 1.0, b.rect[2] + margin, iy0 + 0.05),
                    _ => rect(b.rect[0] - margin, iy1 - 0.05, b.rect[2] + margin, oy1 + 1.0),
                };
                let (z0, z1) = if b.top { (-0.3, (b.height + margin).min(ceiling)) } else { ((-t - b.height - margin).max(floor_top), -t + 0.3) };
                tray.push(Feature { add: false, z0, z1, region: cut });
            }
            tray.extend(custom(PartOf::Bottom, &lv));
            asm.pieces.push(Piece { stickers: Vec::new(), name: "Tray".into(), source: Source::Case, fab: spec.bottom.clone(), slabs: slabs(&tray), solid: None, explode: -1.0 });

            // Lid: a plate, with a post down to the board at each mounting hole when the process can make one.
            let integral_posts = spec.top.process != Process::LaserCut && ceiling > 0.8;
            let mut top = vec![Feature { add: true, z0: ceiling, z1: lid_top, region: outer.clone() }];
            let post_r = through / 2.0 + 1.6;
            for p in &posts {
                if integral_posts {
                    top.push(Feature { add: true, z0: 0.05, z1: ceiling, region: circle(p[0], p[1], post_r) });
                }
                top.push(Feature { add: false, z0: 0.0, z1: lid_top, region: circle(p[0], p[1], through / 2.0) });
            }
            for cut in &lid_cuts {
                top.push(Feature { add: false, z0: ceiling, z1: lid_top, region: cut.clone() });
            }
            // Recess the heads when the lid is thick enough and the process can cut a pocket.
            if pocket {
                for p in &posts {
                    if spec.lid_head == ScrewHead::Countersunk {
                        // A cone, cut as four steps.
                        for k in 0..4 {
                            let (f0, f1) = (k as f64 / 4.0, (k + 1) as f64 / 4.0);
                            let rad = through / 2.0 + (head_d / 2.0 + 0.15 - through / 2.0) * f1;
                            top.push(Feature { add: false, z0: lid_top - head_h * (1.0 - f0), z1: lid_top - head_h * (1.0 - f1), region: circle(p[0], p[1], rad) });
                        }
                    } else {
                        top.push(Feature { add: false, z0: lid_top - head_h, z1: lid_top, region: circle(p[0], p[1], head_d / 2.0 + 0.25) });
                    }
                }
            } else if spec.lid_head == ScrewHead::Countersunk {
                problem(Severity::Warning, "case-countersink", "Lid", format!("The lid is too thin or the process cannot cut a countersink for {thread_name}; the heads will stand proud. Use a thicker lid or a pan head."));
            }
            top.extend(custom(PartOf::Top, &lv));
            asm.pieces.push(Piece { stickers: Vec::new(), name: "Lid".into(), source: Source::Case, fab: spec.top.clone(), slabs: slabs(&top), solid: None, explode: 1.0 });

            // One screw per hole clamps lid, board and tray together.
            match length {
                Some(len) => {
                    for p in &posts {
                        asm.fasteners.push(Fastener { pos: *p, thread: thread_name.clone(), head: spec.lid_head, seat: if spec.lid_head == ScrewHead::Countersunk { lid_top } else { seat }, down: true, length: len, explode: 2.0 });
                    }
                    if !posts.is_empty() {
                        asm.hardware.push(Hardware { item: screw_name(len, spec.lid_head), qty: posts.len() });
                    }
                }
                None => problem(Severity::Error, "case-screw-length", "enclosure", format!("The case needs a {thread_name} screw longer than {:.0} mm, which is not a standard length", grip + 3.0)),
            }
            if !integral_posts && !posts.is_empty() && ceiling > 0.8 {
                // A flat lid cannot carry its own posts, so separate spacers hold it at the exact height.
                let ring = posts.iter().fold(empty(), |acc, p| acc.union(&circle(p[0], p[1], post_r).difference(&circle(p[0], p[1], through / 2.0))));
                if spec.bottom.process == Process::LaserCut {
                    for p in &posts {
                        asm.spacers.push(Spacer { pos: *p, z0: 0.0, z1: ceiling, radius: thread / 2.0 + 1.2, bore: through, threaded: false, stud: 0.0, explode: 0.5 });
                    }
                    asm.hardware.push(Hardware { item: format!("{thread_name} clearance spacer, {ceiling:.1} mm, unthreaded"), qty: posts.len() });
                } else {
                    asm.pieces.push(Piece { stickers: Vec::new(), name: "Lid spacers".into(), source: Source::Case, fab: spec.bottom.clone(), slabs: vec![Slab { z0: 0.0, z1: ceiling, region: ring }], solid: None, explode: 0.5 });
                    asm.notes.push(format!("The flat lid rests on {} spacers, {ceiling:.1} mm tall, made with the tray", posts.len()));
                }
            }
            if spec.bottom.process == Process::Cnc {
                asm.notes.push(format!("Tray bosses are drilled {:.2} mm for tapping {thread_name}", pilot));
            } else {
                asm.notes.push(format!("Tray bosses have {pilot:.2} mm pilot holes; {thread_name} screws cut their own thread in plastic. Use heat-set inserts if the case will be opened often."));
            }
            asm.size = [ox1 - ox0, oy1 - oy0, lid_top - floor_bot];
            asm.cavity = Some([ix0, iy0, floor_top, ix1, iy1, ceiling]);
        }
        CaseStyle::Sandwich => {
            // Standard spacer lengths decide the gaps.
            let below = SPACER_LENGTHS.iter().find(|l| **l >= standoff - 0.01).copied().unwrap_or(standoff);
            // The lower standoff has a stud that passes through the board into the upper one, which
            // is what clamps the board. The upper one must be long enough for that stud and for the
            // top screw coming the other way.
            const STUD: f64 = 6.0;
            let (top_len, bot_len) = (SCREW_LENGTHS.iter().find(|l| **l >= lid + 3.0).copied().unwrap_or(6.0), SCREW_LENGTHS.iter().find(|l| **l >= floor + 3.0).copied().unwrap_or(6.0));
            let room = (STUD - t) + (top_len - lid) + 0.3;
            let above = SPACER_LENGTHS.iter().find(|l| **l >= (ceiling - 0.01).max(room)).copied().unwrap_or(ceiling.max(room));
            if above - ceiling > 0.3 {
                asm.notes.push(format!("Top plate sits on {above:.0} mm spacers, {:.1} mm above the ideal height", above - ceiling));
            }
            standoff = below;
            let ceiling = above;
            lid_height = ceiling;
            let plate = outer.clone();
            let hole_b = thread + 0.4 + spec.bottom.process.hole_allowance();
            let mut bottom = vec![Feature { add: true, z0: -t - standoff - floor, z1: -t - standoff, region: plate.clone() }];
            let mut top = vec![Feature { add: true, z0: ceiling, z1: ceiling + lid, region: plate }];
            for p in &posts {
                bottom.push(Feature { add: false, z0: -t - standoff - floor, z1: -t - standoff, region: circle(p[0], p[1], hole_b / 2.0) });
                top.push(Feature { add: false, z0: ceiling, z1: ceiling + lid, region: circle(p[0], p[1], through / 2.0) });
            }
            for cut in &lid_cuts {
                top.push(Feature { add: false, z0: ceiling, z1: ceiling + lid, region: cut.clone() });
            }
            let lv = Levels { board_bottom: -t, lid_under: ceiling, lid_top: ceiling + lid, floor: -t - standoff, base: -t - standoff - floor };
            levels = lv;
            bottom.extend(custom(PartOf::Bottom, &lv));
            top.extend(custom(PartOf::Top, &lv));
            asm.pieces.push(Piece { stickers: Vec::new(), name: "Bottom plate".into(), source: Source::Case, fab: spec.bottom.clone(), slabs: slabs(&bottom), solid: None, explode: -1.0 });
            asm.pieces.push(Piece { stickers: Vec::new(), name: "Top plate".into(), source: Source::Case, fab: spec.top.clone(), slabs: slabs(&top), solid: None, explode: 1.0 });
            let head = if spec.lid_head == ScrewHead::Countersunk { ScrewHead::Pan } else { spec.lid_head };
            if spec.lid_head == ScrewHead::Countersunk {
                asm.notes.push("Flat sheet cannot take a countersink, so the plates use pan head screws".into());
            }
            for p in &posts {
                asm.spacers.push(Spacer { pos: *p, z0: -t - standoff, z1: -t, radius: thread / 2.0 + 1.4, bore: thread, threaded: true, stud: STUD, explode: -0.5 });
                asm.spacers.push(Spacer { pos: *p, z0: 0.0, z1: ceiling, radius: thread / 2.0 + 1.4, bore: thread, threaded: true, stud: 0.0, explode: 0.5 });
                asm.fasteners.push(Fastener { pos: *p, thread: thread_name.clone(), head, seat: ceiling + lid, down: true, length: top_len, explode: 2.0 });
                asm.fasteners.push(Fastener { pos: *p, thread: thread_name.clone(), head, seat: -t - standoff - floor, down: false, length: bot_len, explode: -2.0 });
            }
            if !posts.is_empty() {
                asm.hardware.push(Hardware { item: format!("{thread_name} threaded hex standoff, male-female, {below:.0} mm with a {STUD:.0} mm stud"), qty: posts.len() });
                asm.hardware.push(Hardware { item: format!("{thread_name} threaded hex standoff, female-female, {above:.0} mm"), qty: posts.len() });
                if (top_len - bot_len).abs() < 0.01 {
                    asm.hardware.push(Hardware { item: screw_name(top_len, head), qty: posts.len() * 2 });
                } else {
                    asm.hardware.push(Hardware { item: screw_name(top_len, head), qty: posts.len() });
                    asm.hardware.push(Hardware { item: screw_name(bot_len, head), qty: posts.len() });
                }
            }
            asm.notes.push("A sandwich case leaves the sides open: nothing shields the board edge".into());
            asm.size = [ox1 - ox0, oy1 - oy0, ceiling + lid + t + standoff + floor];
        }
    }

    let mut problem = |severity, check: &'static str, subject: &str, message: String| asm.problems.push(Problem { severity, check, subject: subject.to_string(), message });
    let lv = levels;
    let case_pieces = asm.pieces.len();

    // Button caps: a body from the actuator up through the lid, a flange under the lid, a bevelled top.
    let printed = |fab: &Fabrication| if fab.process == Process::LaserCut { Fabrication { process: Process::Print3d, material: "PETG".into(), color: "black".into() } } else { fab.clone() };
    for c in &caps {
        let cap = c.cap;
        let name = format!("Cap {}", cap.refdes);
        let fab = cap.fab.clone().unwrap_or_else(|| printed(&spec.top));
        let top_z = lv.lid_top + mm(cap.proud);
        let flange_top = lv.lid_under - CAP_PLAY;
        let flange_t = (flange_top - c.bottom).min(1.0);
        let least = cap.narrowest();
        if least < 2.0 || top_z <= flange_top + 0.2 {
            problem(Severity::Error, "cap", &cap.refdes, format!("{name} is too small to make: it needs to be at least 2 mm across and reach above the underside of the lid"));
            continue;
        }
        let bevel = mm(cap.chamfer).clamp(0.0, (least / 4.0).min((top_z - flange_top) / 2.0));
        let mut f = vec![Feature { add: true, z0: c.bottom, z1: top_z - bevel, region: outline(&c.profile, c.centre, c.rot, 0.0) }];
        if bevel > 0.05 {
            const STEPS: usize = 4;
            for k in 0..STEPS {
                let (a, b) = (k as f64 / STEPS as f64, (k + 1) as f64 / STEPS as f64);
                f.push(Feature { add: true, z0: top_z - bevel * (1.0 - a), z1: top_z - bevel * (1.0 - b), region: outline(&c.profile, c.centre, c.rot, -bevel * b) });
            }
        }
        if flange_t >= CAP_FLANGE_MIN - 1e-6 && cap.flange > 0 {
            f.push(Feature { add: true, z0: flange_top - flange_t, z1: flange_top, region: outline(&c.profile, c.centre, c.rot, mm(cap.flange)) });
        } else {
            problem(Severity::Warning, "cap", &cap.refdes, format!("{name} has no retaining flange, so it will fall out when the case is turned over"));
        }
        if let Some(s) = cap.socket.filter(|_| c.seat > c.bottom + 0.05) {
            let bore = mm(s[0]) + 0.1 + fab.process.hole_allowance();
            f.push(Feature { add: false, z0: c.bottom, z1: c.seat, region: circle(c.centre[0], c.centre[1], bore / 2.0) });
            if (least - bore) / 2.0 < 0.8 {
                problem(Severity::Warning, "cap", &cap.refdes, format!("{name}: only {:.1} mm of wall is left around its {bore:.1} mm socket. Make the cap wider or the socket narrower.", (least - bore) / 2.0));
            }
        }
        if mm(cap.clearance) < 0.1 {
            problem(Severity::Warning, "cap", &cap.refdes, format!("{name}: {:.2} mm of clearance in its hole is too tight to slide; 0.2 to 0.3 mm suits a printed cap", mm(cap.clearance)));
        }
        let proud = mm(cap.proud);
        let stands = if proud > 0.005 {
            format!("stands {proud:.1} mm above the lid")
        } else if proud < -0.005 {
            format!("sits {:.1} mm below the lid's surface", -proud)
        } else {
            "sits flush with the lid".to_string()
        };
        asm.notes.push(format!("{name} rests on the actuator {:.1} mm above the board, {stands} and is kept in by a {flange_t:.1} mm flange under the lid with {CAP_PLAY} mm of play", c.seat));
        asm.pieces.push(Piece { stickers: Vec::new(), name, source: Source::Cap(cap.refdes.clone()), fab, slabs: slabs(&f), solid: None, explode: 0.5 });
    }
    if !caps.is_empty() {
        asm.notes.push("Print caps top face down, so the face that is pressed comes off the bed smooth".into());
    }

    // Custom parts that stand on their own.
    for part in spec.parts.iter().filter(|p| p.part_of == PartOf::New) {
        let Some(origin) = origin_of(part) else { continue };
        let stack = slabs(&part_features(part, origin, &lv));
        if stack.is_empty() {
            problem(Severity::Error, "case-part", &part.name, format!("{} has no material: every solid is cut away or has no height", part.name));
            continue;
        }
        let (z0, z1) = (stack.iter().map(|s| s.z0).fold(f64::MAX, f64::min), stack.iter().map(|s| s.z1).fold(f64::MIN, f64::max));
        let explode = if z0 >= lv.lid_top - 0.01 {
            1.5
        } else if z1 <= lv.base + 0.01 {
            -1.5
        } else if (z0 + z1) / 2.0 >= -t / 2.0 {
            0.5
        } else {
            -0.5
        };
        let fab = part.fab.clone().unwrap_or_else(|| printed(if explode > 0.0 { &spec.top } else { &spec.bottom }));
        asm.pieces.push(Piece { stickers: Vec::new(), name: part.name.clone(), source: Source::Part(part.name.clone()), fab, slabs: stack, solid: None, explode });
    }

    // Fitted parts must not occupy the same space as the case, each other, or what is on the board.
    let mut solids: Vec<(String, Slab)> = bodies
        .iter()
        .map(|b| (b.refdes.clone(), Slab { z0: if b.top { 0.0 } else { -t - b.height }, z1: if b.top { b.height } else { -t }, region: rect(b.rect[0], b.rect[1], b.rect[2], b.rect[3]) }))
        .collect();
    for m in &board.mechanicals {
        let rc = m.rect();
        let (lo, hi) = (mm(m.gap), mm(m.gap + m.size[2]));
        let (z0, z1) = if m.side == Side::Top { (lo, hi) } else { (-t - hi, -t - lo) };
        solids.push((m.name.clone(), Slab { z0, z1, region: rect(mm(rc.min.x), mm(rc.min.y), mm(rc.max.x), mm(rc.max.y)) }));
    }
    for i in case_pieces..asm.pieces.len() {
        let piece = &asm.pieces[i];
        let own = match &piece.source {
            Source::Cap(r) => Some(r.clone()),
            Source::Part(n) => spec.parts.iter().find(|p| &p.name == n).and_then(|p| p.anchor.clone()),
            Source::Case | Source::Program => None,
        };
        let bb = piece.bounds();
        let apart = |o: [f64; 6]| o[0] >= bb[3] || o[3] <= bb[0] || o[1] >= bb[4] || o[4] <= bb[1] || o[2] >= bb[5] || o[5] <= bb[2];
        for (j, other) in asm.pieces.iter().enumerate() {
            if j == i || (j >= case_pieces && j < i) || apart(other.bounds()) {
                continue;
            }
            let v = shared_volume(&piece.slabs, &other.slabs);
            if v > 0.05 {
                problem(Severity::Warning, "case-fit", &piece.name, format!("{} runs into {}: they share {v:.1} mm³. Resize it, move it, or cut {} to clear it.", piece.name, other.name, other.name));
            }
        }
        for (name, solid) in solids.iter().filter(|s| own.as_deref() != Some(s.0.as_str())) {
            let v = shared_volume(&piece.slabs, std::slice::from_ref(solid));
            if v > 0.05 {
                problem(Severity::Warning, "case-fit", &piece.name, format!("{} runs into {name}: they share {v:.1} mm³. Resize or move it.", piece.name));
            }
        }
    }

    // Rules of each fabrication process.
    for (piece, thickness, is_wall) in asm.pieces.iter().filter(|p| p.source == Source::Case).flat_map(|p| {
        let plate = if p.explode < 0.0 { floor } else { lid };
        [(p, plate, false), (p, wall, true)]
    }) {
        let shell_piece = !piece.is_flat();
        if is_wall && !(shell_piece && piece.explode < 0.0) {
            continue;
        }
        let what = if is_wall { "wall" } else { "plate" };
        let least = piece.fab.process.min_wall();
        if thickness < least - 1e-6 {
            problem(Severity::Error, "case-thickness", &piece.name, format!("{}: {thickness:.1} mm {what} is thinner than {} can make reliably ({least:.1} mm)", piece.name, piece.fab.process.label().to_lowercase()));
        }
    }
    for piece in &asm.pieces {
        match piece.fab.process {
            Process::LaserCut => {
                if !piece.is_flat() && piece.source != Source::Case {
                    problem(Severity::Error, "case-process", &piece.name, format!("{} changes shape through its height, so it cannot be cut from flat sheet. Print or mill it.", piece.name));
                } else if !piece.is_flat() {
                    problem(Severity::Error, "case-process", &piece.name, format!("{} has walls or bosses, which cannot be cut from flat sheet. Print or mill it, or use the sandwich style.", piece.name));
                } else {
                    let th = piece.slabs[0].z1 - piece.slabs[0].z0;
                    if !SHEET_THICKNESSES.iter().any(|s| (s - th).abs() < 0.01) {
                        problem(Severity::Warning, "case-stock", &piece.name, format!("{}: {th:.1} mm is not a common sheet thickness (1.5, 2, 3, 4, 5, 6, 8 mm)", piece.name));
                    }
                }
            }
            Process::Cnc => {
                if piece.source == Source::Case && !piece.is_flat() && r + gap < 1.5 {
                    problem(Severity::Warning, "case-corner", &piece.name, format!("{}: inside corners of {:.1} mm radius need a cutter smaller than 3 mm; a radius of 1.5 mm or more is cheaper to mill", piece.name, r + gap));
                }
            }
            Process::Print3d => {}
        }
    }
    // A button under a closed lid cannot be pressed.
    if asm.pieces.iter().any(|p| p.explode > 0.0) {
        for b in bodies.iter().filter(|b| b.top && b.prefix == "SW" && !holes.iter().any(|h| h.0 == b.refdes)) {
            let at_wall = opened_refs.iter().any(|r| r == &b.refdes);
            let under_display = display_rect_mm.is_some_and(|d| b.rect[0] < d[2] && b.rect[2] > d[0] && b.rect[1] < d[3] && b.rect[3] > d[1]);
            if !at_wall && !under_display {
                problem(Severity::Warning, "case-access", &b.refdes, format!("{} is {:.1} mm tall and the lid is {:.1} mm above the board, with no hole over it: it cannot be pressed. Give it a button cap, or use a taller button.", b.refdes, b.height, lid_height));
            }
        }
    }
    // Posts and bosses must not land on parts.
    let display_rect = display.map(|d| d.rect());
    for (hole, p) in board.mount_holes.iter().zip(&posts) {
        let reach = thread / 2.0 + 1.9;
        let hit = |rc: [f64; 4]| p[0] + reach > rc[0] && p[0] - reach < rc[2] && p[1] + reach > rc[1] && p[1] - reach < rc[3];
        for b in bodies.iter().filter(|b| hit(b.rect)) {
            problem(Severity::Error, "case-post", &b.refdes, format!("{} is in the way of the enclosure post at {}", b.refdes, hole.name));
        }
        if let Some(d) = display_rect.filter(|d| hit([mm(d.min.x), mm(d.min.y), mm(d.max.x), mm(d.max.y)])) {
            let _ = d;
            problem(Severity::Error, "case-post", &hole.name, format!("The enclosure post at {} passes through the display; move the hole clear of it", hole.name));
        }
    }
    Some(asm)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::{MountHole, ScrewHead};
    use crate::geom::mm;

    fn spec(style: CaseStyle, top: Process) -> EnclosureSpec {
        EnclosureSpec {
            style,
            wall: mm(2.0),
            floor: mm(2.0),
            lid: mm(3.0),
            clearance: mm(0.5),
            standoff: mm(4.0),
            headroom: mm(1.0),
            lid_head: ScrewHead::Socket,
            bottom: Fabrication { process: Process::Print3d, material: "PETG".into(), color: "black".into() },
            top: Fabrication { process: top, material: if top == Process::LaserCut { "acrylic".into() } else { "PETG".into() }, color: "clear".into() },
            window_inset: mm(1.5),
            auto_openings: true,
            openings: vec![],
            lid_holes: vec![],
            caps: vec![],
            parts: vec![],
            why: String::new(),
        }
    }

    fn board() -> Board {
        let mut b = crate::blocks::demo_board(&crate::parts::Library::builtin()).unwrap();
        for (i, (x, y)) in [(3.5, 3.5), (30.5, 3.5), (3.5, 15.0), (30.5, 12.0)].iter().enumerate() {
            b.mount_holes.push(MountHole { name: format!("H{}", i + 1), pos: Pt::mm(*x, *y), thread: "M2.5".into(), head: ScrewHead::None, length: mm(6.0), side: Side::Top });
        }
        b
    }

    #[test]
    fn slab_stack_adds_and_subtracts() {
        let s = slabs(&[
            Feature { add: true, z0: 0.0, z1: 2.0, region: rect(0.0, 0.0, 10.0, 10.0) },
            Feature { add: true, z0: 2.0, z1: 5.0, region: rect(0.0, 0.0, 10.0, 10.0).difference(&rect(1.0, 1.0, 9.0, 9.0)) },
            Feature { add: false, z0: 3.0, z1: 4.0, region: rect(-1.0, 4.0, 2.0, 6.0) },
        ]);
        assert_eq!(s.len(), 4);
        assert!((s[0].region.unsigned_area() - 100.0).abs() < 1e-6);
        assert!((s[1].region.unsigned_area() - 36.0).abs() < 1e-6);
        assert!((s[2].region.unsigned_area() - 34.0).abs() < 1e-6);
    }

    #[test]
    fn shell_encloses_the_board_and_opens_for_usb() {
        let mut b = board();
        b.enclosure = Some(spec(CaseStyle::Shell, Process::Print3d));
        let a = build(&b).unwrap();
        assert_eq!(a.pieces.len(), 2);
        let tray = &a.pieces[0];
        let bb = tray.bounds();
        // 34 x 50 board, 0.5 clearance, 2 mm wall.
        assert!((bb[3] - bb[0] - 39.0).abs() < 1e-6 && (bb[4] - bb[1] - 55.0).abs() < 1e-6, "{bb:?}");
        // The USB-C connector at the bottom edge gets a notch: some wall band has less area than a full ring.
        let ring = rounded_rect(-2.5, -2.5, 36.5, 52.5, 4.5).difference(&rounded_rect(-0.5, -0.5, 34.5, 50.5, 2.5)).unsigned_area();
        assert!(tray.slabs.iter().any(|s| s.z0 >= -0.31 && s.region.unsigned_area() < ring - 10.0));
        assert_eq!(a.fasteners.len(), 4);
        assert!(a.hardware[0].item.starts_with("M2.5 x "));
        let errors: Vec<_> = a.problems.iter().filter(|p| p.severity == Severity::Error).map(|p| &p.message).collect();
        assert!(errors.is_empty(), "{errors:?}");
        assert!(tray.volume_mm3() > 1000.0);
    }

    #[test]
    fn mesh_is_a_closed_shell() {
        let mut b = board();
        b.enclosure = Some(spec(CaseStyle::Shell, Process::Print3d));
        for piece in build(&b).unwrap().pieces {
            let tris = piece.mesh();
            // Divergence theorem: a closed, outward-facing mesh encloses the piece's volume.
            let vol: f64 = tris
                .iter()
                .map(|t| {
                    let [a, b, c] = t.map(|v| [v[0] as f64, v[1] as f64, v[2] as f64]);
                    (a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0]) + a[2] * (b[0] * c[1] - b[1] * c[0])) / 6.0
                })
                .sum();
            let want = piece.volume_mm3();
            assert!((vol - want).abs() / want < 0.01, "{}: mesh {vol:.1} vs solid {want:.1}", piece.name);
        }
    }

    #[test]
    fn laser_cut_tray_is_rejected_but_laser_lid_is_fine() {
        let mut b = board();
        let mut s = spec(CaseStyle::Shell, Process::LaserCut);
        b.enclosure = Some(s.clone());
        let a = build(&b).unwrap();
        assert!(!a.problems.iter().any(|p| p.check == "case-process"), "{:?}", a.problems);
        assert!(a.pieces[1].is_flat());
        // A flat lid cannot carry posts, so made-to-length spacers come with the tray.
        assert!(a.pieces.iter().any(|p| p.name == "Lid spacers" && p.is_flat()));
        s.bottom.process = Process::LaserCut;
        b.enclosure = Some(s);
        assert!(build(&b).unwrap().problems.iter().any(|p| p.check == "case-process"));
    }

    #[test]
    fn sandwich_uses_standard_spacers() {
        let mut b = board();
        b.enclosure = Some(spec(CaseStyle::Sandwich, Process::LaserCut));
        let a = build(&b).unwrap();
        assert!(a.pieces.iter().all(Piece::is_flat));
        assert_eq!(a.spacers.len(), 8);
        assert_eq!(a.fasteners.len(), 8);
    }

    fn cap(refdes: &str) -> ButtonCap {
        ButtonCap { refdes: refdes.into(), round: true, size: [mm(5.0); 2], corner: 0, proud: mm(1.0), flange: mm(1.0), clearance: mm(0.25), chamfer: mm(0.4), socket: None, seat: None, fab: None, why: String::new() }
    }

    fn closed_volume(piece: &Piece) -> f64 {
        piece
            .mesh()
            .iter()
            .map(|t| {
                let [a, b, c] = t.map(|v| [v[0] as f64, v[1] as f64, v[2] as f64]);
                (a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0]) + a[2] * (b[0] * c[1] - b[1] * c[0])) / 6.0
            })
            .sum()
    }

    #[test]
    fn a_button_cap_fits_its_switch_and_cannot_fall_out() {
        let mut b = board();
        let sw = b.components.iter().find(|c| c.refdes.starts_with("SW")).unwrap().refdes.clone();
        let mut s = spec(CaseStyle::Shell, Process::Print3d);
        s.caps.push(cap(&sw));
        b.enclosure = Some(s);
        let a = build(&b).unwrap();
        let piece = a.pieces.iter().find(|p| p.source == Source::Cap(sw.clone())).expect("a cap piece");
        let lid = a.pieces.iter().find(|p| p.name == "Lid").unwrap();
        let (cb, lb) = (piece.bounds(), lid.bounds());
        let part = b.part_of(b.comp(&sw).unwrap()).unwrap();
        // It rests on the switch and stands 1 mm above the lid.
        assert!((cb[2] - to_mm(part.body.size[2])).abs() < 1e-6, "{cb:?}");
        assert!((cb[5] - lb[5] - 1.0).abs() < 1e-6, "{cb:?} {lb:?}");
        // The flange is wider than the hole (5 mm cap, 0.25 clearance) and sits under the lid.
        let flange = piece.slabs.iter().max_by(|x, y| x.region.unsigned_area().total_cmp(&y.region.unsigned_area())).unwrap();
        assert!((cb[3] - cb[0] - 7.0).abs() < 0.01, "{cb:?}");
        assert!(flange.z1 < lid.slabs.iter().map(|s| s.z0).fold(f64::MIN, f64::max) + 1e-6);
        // It moves freely: nothing shares its space.
        let fit: Vec<_> = a.problems.iter().filter(|p| p.check == "case-fit" || p.check == "cap").map(|p| &p.message).collect();
        assert!(fit.is_empty(), "{fit:?}");
        // The hole in the lid is the cap plus clearance, not the bare hole a tall button would get.
        let hole = circle((cb[0] + cb[3]) / 2.0, (cb[1] + cb[4]) / 2.0, 2.74);
        let top = lid.slabs.iter().max_by(|x, y| x.z1.total_cmp(&y.z1)).unwrap();
        assert!(top.region.intersection(&hole).unsigned_area() < 1e-6);
        assert!(top.region.intersection(&circle((cb[0] + cb[3]) / 2.0, (cb[1] + cb[4]) / 2.0, 2.8)).unsigned_area() > 0.1);
        let (vol, want) = (closed_volume(piece), piece.volume_mm3());
        assert!((vol - want).abs() / want < 0.01, "mesh {vol:.2} vs solid {want:.2}");
    }

    #[test]
    fn the_lid_rises_when_a_cap_has_no_room_and_a_socket_avoids_it() {
        let mut b = board();
        let sw = b.components.iter().find(|c| c.refdes.starts_with("SW")).unwrap().refdes.clone();
        let mut s = spec(CaseStyle::Shell, Process::Print3d);
        let tall = cap(&sw);
        s.caps.push(ButtonCap { seat: Some(mm(9.0)), ..tall.clone() });
        b.enclosure = Some(s.clone());
        let a = build(&b).unwrap();
        assert!(a.notes.iter().any(|n| n.starts_with("Lid raised")), "{:?}", a.notes);
        let lid_under = a.pieces.iter().find(|p| p.name == "Lid").unwrap().slabs.iter().map(|s| s.z0).fold(f64::MIN, f64::max);
        assert!(lid_under >= 9.0 + CAP_FLANGE_MIN + CAP_PLAY - 1e-6, "{lid_under}");
        s.caps[0] = ButtonCap { seat: Some(mm(9.0)), socket: Some([mm(3.0), mm(8.0)]), size: [mm(6.0); 2], ..tall };
        b.enclosure = Some(s);
        let a = build(&b).unwrap();
        assert!(!a.notes.iter().any(|n| n.starts_with("Lid raised")), "{:?}", a.notes);
    }

    #[test]
    fn custom_parts_join_the_case_or_stand_alone() {
        let mut b = board();
        let mut s = spec(CaseStyle::Shell, Process::Print3d);
        b.enclosure = Some(s.clone());
        let plain = build(&b).unwrap();
        let lid_volume = plain.pieces[1].volume_mm3();
        // A vent slot through the lid.
        let slot = Solid { cut: true, profile: Profile::Rect { w: mm(8.0), l: mm(1.5), r: mm(0.7) }, at: Pt::mm(17.0, 40.0), rot: 0, z: [mm(-3.0), mm(0.0)] };
        s.parts.push(CasePart { name: "Vent".into(), part_of: PartOf::Top, anchor: None, datum: Datum::LidTop, fab: None, held: None, solids: vec![slot], why: String::new() });
        // A foot stuck under the tray, and a block that wrongly sits inside the lid.
        let disc = |z: [f64; 2]| Solid { cut: false, profile: Profile::Circle { d: mm(6.0) }, at: Pt::mm(17.0, 25.0), rot: 0, z: [mm(z[0]), mm(z[1])] };
        s.parts.push(CasePart { name: "Foot".into(), part_of: PartOf::New, anchor: None, datum: Datum::Floor, fab: None, held: None, solids: vec![disc([-4.0, -2.0])], why: String::new() });
        s.parts.push(CasePart { name: "Plug".into(), part_of: PartOf::New, anchor: None, datum: Datum::LidTop, fab: None, held: None, solids: vec![disc([-2.0, 1.0])], why: String::new() });
        s.parts.push(CasePart { name: "Lost".into(), part_of: PartOf::New, anchor: Some("U99".into()), datum: Datum::LidTop, fab: None, held: None, solids: vec![disc([0.0, 1.0])], why: String::new() });
        b.enclosure = Some(s);
        let a = build(&b).unwrap();
        assert_eq!(a.pieces.len(), 4);
        assert!(a.pieces[1].volume_mm3() < lid_volume - 30.0);
        let foot = a.pieces.iter().find(|p| p.name == "Foot").unwrap();
        assert!((foot.bounds()[5] - a.pieces[0].bounds()[2]).abs() < 1e-6, "the foot touches the underside of the tray");
        assert!(foot.explode < -1.0);
        let fit: Vec<&str> = a.problems.iter().filter(|p| p.check == "case-fit").map(|p| p.subject.as_str()).collect();
        assert_eq!(fit, vec!["Plug"], "{:?}", a.problems);
        assert!(a.problems.iter().any(|p| p.check == "case-part" && p.subject == "Lost"));
        for p in &a.pieces {
            let (vol, want) = (closed_volume(p), p.volume_mm3());
            assert!((vol - want).abs() / want < 0.01, "{}: mesh {vol:.1} vs solid {want:.1}", p.name);
        }
    }

    #[test]
    fn no_mounting_holes_is_an_error() {
        let mut b = crate::blocks::demo_board(&crate::parts::Library::builtin()).unwrap();
        b.enclosure = Some(spec(CaseStyle::Shell, Process::Print3d));
        assert!(build(&b).unwrap().problems.iter().any(|p| p.check == "case-mounting"));
    }

    #[test]
    fn materials_and_colours_are_read_from_what_is_written() {
        assert_eq!(material("anodised aluminium 6061").map(|m| m.name), Some("Anodized aluminium"));
        assert_eq!(material("Aluminum").map(|m| m.name), Some("Aluminium 6061"));
        assert_eq!(material("clear acrylic 3 mm").map(|m| m.name), Some("Acrylic"));
        assert_eq!(material("PETG").map(|m| m.name), Some("PETG"));
        assert!(material("unobtainium").is_none());
        assert_eq!(color_rgb("#FF8000"), Some([255, 128, 0]));
        assert_eq!(color_rgb("dark blue"), Some([24, 59, 123]));
        assert!(color_rgb("plaid").is_none());

        let printed = Fabrication { process: Process::Print3d, material: "PETG".into(), color: "black".into() };
        // Milled in aluminium, it is milled, metal, and its own colour.
        let milled = printed.with(&Finish { material: Some("Aluminium 6061".into()), color: None });
        assert_eq!(milled.process, Process::Cnc);
        let look = milled.look();
        assert!(look.metal && look.rgb == [176, 180, 186] && look.shine > 100, "{look:?}");
        // Anodizing takes a colour; a colour alone keeps the material.
        let anodized = printed.with(&Finish { material: Some("Anodized aluminium".into()), color: Some("red".into()) });
        assert_eq!((anodized.look().rgb, anodized.look().metal), ([196, 44, 40], true));
        // Brass cannot be blue; the blue is kept for when it is anodized again.
        let brass = printed.with(&Finish { material: Some("Brass".into()), color: Some("#2b5fd9".into()) });
        assert_eq!((brass.color.as_str(), brass.look().rgb), ("natural", [200, 168, 84]));
        let orange = printed.with(&Finish { material: None, color: Some("#ff8000".into()) });
        assert_eq!((orange.material.as_str(), orange.look().rgb, orange.look().metal), ("PETG", [255, 128, 0], false));
    }

    /// A box as outward-facing triangles: `[x0, y0, z0]` to `[x1, y1, z1]`.
    fn cube(lo: [f32; 3], hi: [f32; 3]) -> Vec<[[f32; 3]; 3]> {
        let c = |i: usize| [if i & 1 == 0 { lo[0] } else { hi[0] }, if i & 2 == 0 { lo[1] } else { hi[1] }, if i & 4 == 0 { lo[2] } else { hi[2] }];
        // Each face as four corners, counter-clockwise seen from outside.
        let faces = [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]];
        faces.iter().flat_map(|f| [[c(f[0]), c(f[1]), c(f[2])], [c(f[0]), c(f[2]), c(f[3])]]).collect()
    }

    #[test]
    fn a_sticker_covers_the_face_it_is_laid_on_and_nothing_behind_it() {
        // A lid 40 x 30 x 4 on top of a floor plate that also faces up, under the lid.
        let mut mesh = cube([0.0, 0.0, 10.0], [40.0, 30.0, 14.0]);
        mesh.extend(cube([0.0, 0.0, 0.0], [40.0, 30.0, 2.0]));
        let tris = project_sticker(&mesh, [20.0, 15.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [20.0, 10.0]);
        assert!(!tris.is_empty());
        let area: f32 = tris
            .iter()
            .map(|t| {
                let (a, b, c) = (t[0], t[1], t[2]);
                ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs() / 2.0
            })
            .sum();
        // It covers exactly its own 20 x 10, on the lid's top and nowhere else.
        assert!((area - 200.0).abs() < 0.01, "{area}");
        assert!(tris.iter().flatten().all(|p| (p[2] - 14.05).abs() < 1e-4 && (10.0..=30.0).contains(&p[0]) && (10.0..=20.0).contains(&p[1])));
        // The label's corners fall on its own corners: left edge u = 0, top edge v = 0.
        assert!(tris.iter().flatten().all(|p| (0.0..=1.0).contains(&p[3]) && (0.0..=1.0).contains(&p[4])));
        let corner = tris.iter().flatten().find(|p| (p[0] - 10.0).abs() < 1e-4 && (p[1] - 20.0).abs() < 1e-4).expect("the top left corner");
        assert!(corner[3].abs() < 1e-5 && corner[4].abs() < 1e-5, "{corner:?}");

        // Laid on the front, it wraps nothing that faces up; off the part, it lands nowhere.
        let front = project_sticker(&mesh, [20.0, 0.0, 12.0], [0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [10.0, 3.0]);
        assert!(!front.is_empty() && front.iter().flatten().all(|p| (p[1] + 0.05).abs() < 1e-4));
        assert!(project_sticker(&mesh, [100.0, 100.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [5.0, 5.0]).is_empty());
    }
}
