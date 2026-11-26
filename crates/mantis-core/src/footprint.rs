//! Footprints, imported from KiCad `.kicad_mod` files.
//!
//! KiCad draws footprints Y-down; Mantis stores them Y-up, so the importer
//! negates Y once here and nothing downstream has to care.

use crate::geom::{Nm, Pt, Rect, Shape, mm};
use crate::sexpr::Sx;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PadKind {
    Smd,
    /// Plated through hole: copper on every layer.
    Tht,
    /// Non-plated hole: no copper, drilled only.
    Npth,
    /// Solder-paste aperture with no copper of its own.
    Paste,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PadShape {
    Rect,
    RoundRect,
    Circle,
    Oval,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pad {
    pub name: String,
    pub kind: PadKind,
    pub shape: PadShape,
    pub pos: Pt,
    pub size: [Nm; 2],
    pub rot: i32,
    /// Corner radius as a fraction of the shorter side (round-rect only).
    pub rratio: f64,
    /// Drill width and height; equal for a round hole, different for a slot.
    pub drill: Option<[Nm; 2]>,
    pub mask: bool,
    pub paste: bool,
}

impl Pad {
    pub fn has_copper(&self) -> bool {
        matches!(self.kind, PadKind::Smd | PadKind::Tht)
    }

    /// Copper (or aperture) shape in the frame given by `xf`.
    pub fn shape(&self, xf: &Xf) -> Shape {
        let c = xf.apply(self.pos);
        let rot = xf.rot + if xf.flip { -self.rot } else { self.rot };
        let [w, h] = self.size;
        let cr = match self.shape {
            PadShape::Rect => 0,
            PadShape::RoundRect => (w.min(h) as f64 * self.rratio).round() as Nm,
            PadShape::Circle | PadShape::Oval => w.min(h) / 2,
        };
        Shape::rect(c, w, h, rot, cr)
    }

    pub fn drill_shape(&self, xf: &Xf) -> Option<Shape> {
        let [w, h] = self.drill?;
        let c = xf.apply(self.pos);
        let rot = xf.rot + if xf.flip { -self.rot } else { self.rot };
        Some(Shape::rect(c, w, h, rot, w.min(h) / 2))
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub a: Pt,
    pub b: Pt,
    pub w: Nm,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Footprint {
    pub name: String,
    pub pads: Vec<Pad>,
    pub silk: Vec<Line>,
    pub courtyard: Rect,
    /// Component body outline from the fabrication layer.
    pub body: Rect,
    /// Areas where no copper may be placed on any layer (antenna keep-outs).
    pub keepouts: Vec<Rect>,
    /// Where this geometry came from. Unsourced footprints block export.
    pub source: String,
}

/// Placement transform: mirror (for the bottom side), rotate, then translate.
#[derive(Copy, Clone, Debug)]
pub struct Xf {
    pub pos: Pt,
    pub rot: i32,
    pub flip: bool,
}

impl Xf {
    pub const IDENTITY: Xf = Xf { pos: Pt::new(0, 0), rot: 0, flip: false };

    pub fn apply(&self, p: Pt) -> Pt {
        let p = if self.flip { Pt::new(-p.x, p.y) } else { p };
        p.rot(self.rot).add(self.pos)
    }

    pub fn rect(&self, r: &Rect) -> Rect {
        let c = r.corners().map(|p| self.apply(p));
        let xs = c.iter().map(|p| p.x);
        let ys = c.iter().map(|p| p.y);
        Rect {
            min: Pt::new(xs.clone().min().unwrap(), ys.clone().min().unwrap()),
            max: Pt::new(xs.max().unwrap(), ys.max().unwrap()),
        }
    }
}

fn pt_of(s: &Sx) -> Pt {
    let n = s.nums();
    Pt::new(mm(n.first().copied().unwrap_or(0.0)), -mm(n.get(1).copied().unwrap_or(0.0)))
}

fn layer_of(s: &Sx) -> &str {
    s.find("layer").and_then(|l| l.arg(0)).unwrap_or("")
}

fn stroke_w(s: &Sx) -> Nm {
    s.find("stroke")
        .and_then(|st| st.find("width"))
        .and_then(|w| w.nums().first().copied())
        .map(mm)
        .filter(|w| *w > 0)
        .unwrap_or(mm(0.12))
}

impl Footprint {
    pub fn from_kicad(src: &str, source: &str) -> Result<Footprint> {
        let root = Sx::parse(src)?;
        if !matches!(root.head(), Some("footprint") | Some("module")) {
            bail!("not a KiCad footprint");
        }
        let name = root.arg(0).context("footprint has no name")?.to_string();
        let mut pads = Vec::new();
        let mut silk = Vec::new();
        let mut crt: Vec<Pt> = Vec::new();
        let mut fab: Vec<Pt> = Vec::new();
        let mut keepouts = Vec::new();

        for item in root.items() {
            match item.head() {
                Some("pad") => pads.push(parse_pad(item)?),
                Some("fp_line") | Some("fp_rect") => {
                    let (Some(s), Some(e)) = (item.find("start"), item.find("end")) else { continue };
                    let (a, b) = (pt_of(s), pt_of(e));
                    let segs: Vec<(Pt, Pt)> = if item.head() == Some("fp_rect") {
                        let r = Rect::new(a, b).corners();
                        (0..4).map(|i| (r[i], r[(i + 1) % 4])).collect()
                    } else {
                        vec![(a, b)]
                    };
                    match layer_of(item) {
                        "F.SilkS" => {
                            let w = stroke_w(item);
                            silk.extend(segs.iter().map(|&(a, b)| Line { a, b, w }));
                        }
                        "F.CrtYd" => crt.extend([a, b]),
                        "F.Fab" => fab.extend([a, b]),
                        _ => {}
                    }
                }
                Some("fp_circle") => {
                    let (Some(c), Some(e)) = (item.find("center"), item.find("end")) else { continue };
                    let (c, e) = (pt_of(c), pt_of(e));
                    let r = c.dist(e);
                    let ring: Vec<Pt> = (0..24)
                        .map(|i| {
                            let a = i as f64 / 24.0 * std::f64::consts::TAU;
                            Pt::new(c.x + (r * a.cos()) as Nm, c.y + (r * a.sin()) as Nm)
                        })
                        .collect();
                    match layer_of(item) {
                        "F.SilkS" => {
                            let w = stroke_w(item);
                            silk.extend((0..24).map(|i| Line { a: ring[i], b: ring[(i + 1) % 24], w }));
                        }
                        "F.CrtYd" => crt.extend(ring),
                        "F.Fab" => fab.extend(ring),
                        _ => {}
                    }
                }
                Some("fp_poly") => {
                    let Some(pts) = item.find("pts") else { continue };
                    let p: Vec<Pt> = pts.all("xy").map(pt_of).collect();
                    match layer_of(item) {
                        "F.SilkS" if p.len() >= 2 => {
                            let w = stroke_w(item);
                            silk.extend((0..p.len()).map(|i| Line { a: p[i], b: p[(i + 1) % p.len()], w }));
                        }
                        "F.CrtYd" => crt.extend(p),
                        "F.Fab" => fab.extend(p),
                        _ => {}
                    }
                }
                Some("zone") if item.find("keepout").is_some() => {
                    if let Some(poly) = item.find("polygon").and_then(|p| p.find("pts")) {
                        let p: Vec<Pt> = poly.all("xy").map(pt_of).collect();
                        if let Some(r) = bounds(&p) {
                            keepouts.push(r);
                        }
                    }
                }
                _ => {}
            }
        }

        let pad_pts: Vec<Pt> = pads
            .iter()
            .flat_map(|p: &Pad| {
                let (hw, hh) = (p.size[0] / 2, p.size[1] / 2);
                [Pt::new(p.pos.x - hw, p.pos.y - hh), Pt::new(p.pos.x + hw, p.pos.y + hh)]
            })
            .collect();
        let pad_box = bounds(&pad_pts).context("footprint has no pads")?;
        let body = bounds(&fab).unwrap_or(pad_box);
        // The antenna keep-out is carried separately, so the placement
        // courtyard only needs to cover the part and its lands.
        let courtyard = match bounds(&crt) {
            Some(c) if keepouts.is_empty() => c,
            _ => grow(&union(&body, &pad_box), mm(0.25)),
        };
        Ok(Footprint { name, pads, silk, courtyard, body, keepouts, source: source.to_string() })
    }

    /// Bounding box of everything physical: pads, body and silkscreen.
    pub fn extent(&self) -> Rect {
        let mut r = union(&self.courtyard, &self.body);
        for k in &self.keepouts {
            let _ = k;
        }
        for p in &self.pads {
            let (hw, hh) = (p.size[0].max(p.size[1]) / 2, p.size[0].max(p.size[1]) / 2);
            r = union(&r, &Rect::new(Pt::new(p.pos.x - hw, p.pos.y - hh), Pt::new(p.pos.x + hw, p.pos.y + hh)));
        }
        r
    }
}

fn bounds(p: &[Pt]) -> Option<Rect> {
    let first = *p.first()?;
    Some(p.iter().fold(Rect { min: first, max: first }, |r, q| Rect {
        min: Pt::new(r.min.x.min(q.x), r.min.y.min(q.y)),
        max: Pt::new(r.max.x.max(q.x), r.max.y.max(q.y)),
    }))
}

pub fn union(a: &Rect, b: &Rect) -> Rect {
    Rect {
        min: Pt::new(a.min.x.min(b.min.x), a.min.y.min(b.min.y)),
        max: Pt::new(a.max.x.max(b.max.x), a.max.y.max(b.max.y)),
    }
}

pub fn grow(r: &Rect, d: Nm) -> Rect {
    Rect { min: Pt::new(r.min.x - d, r.min.y - d), max: Pt::new(r.max.x + d, r.max.y + d) }
}

fn parse_pad(item: &Sx) -> Result<Pad> {
    let name = item.arg(0).unwrap_or("").to_string();
    let ty = item.arg(1).context("pad has no type")?;
    let shape = match item.arg(2).context("pad has no shape")? {
        "rect" | "trapezoid" | "custom" => PadShape::Rect,
        "roundrect" => PadShape::RoundRect,
        "circle" => PadShape::Circle,
        "oval" => PadShape::Oval,
        other => bail!("pad {name}: unsupported shape {other}"),
    };
    let at = item.find("at").context("pad has no position")?;
    let rot = at.nums().get(2).copied().unwrap_or(0.0).round() as i32;
    let size = item.find("size").context("pad has no size")?.nums();
    if size.len() < 2 {
        bail!("pad {name}: bad size");
    }
    let layers: Vec<&str> = item.find("layers").map(|l| l.strs()).unwrap_or_default();
    let on = |suffix: &str| layers.iter().any(|l| l.ends_with(suffix));
    let drill = item.find("drill").and_then(|d| {
        let n = d.nums();
        match (d.arg(0), n.len()) {
            (Some("oval"), 2..) => Some([mm(n[0]), mm(n[1])]),
            (_, 1..) => Some([mm(n[0]), mm(n[0])]),
            _ => None,
        }
    });
    let kind = match ty {
        "thru_hole" => PadKind::Tht,
        "np_thru_hole" => PadKind::Npth,
        "smd" | "connect" if on(".Cu") => PadKind::Smd,
        "smd" if on(".Paste") => PadKind::Paste,
        other => bail!("pad {name}: unsupported type {other}"),
    };
    Ok(Pad {
        name,
        kind,
        shape,
        pos: pt_of(at),
        size: [mm(size[0]), mm(size[1])],
        rot,
        rratio: item.find("roundrect_rratio").and_then(|r| r.nums().first().copied()).unwrap_or(0.25),
        drill,
        mask: on(".Mask"),
        paste: on(".Paste"),
    })
}

macro_rules! kicad {
    ($file:literal) => {
        (
            include_str!(concat!("../../../assets/kicad/", $file)),
            concat!("KiCad footprint library (master, fetched 2026-11-26): ", $file),
        )
    };
}

/// Footprints that ship with Mantis, keyed by their KiCad name.
pub fn builtin() -> Vec<Footprint> {
    [
        kicad!("USB_C_Receptacle_HRO_TYPE-C-31-M-12.kicad_mod"),
        kicad!("ESP32-C3-WROOM-02.kicad_mod"),
        kicad!("SOT-23-5.kicad_mod"),
        kicad!("SW_Push_1P1T_XKB_TS-1187A.kicad_mod"),
        kicad!("R_0402_1005Metric.kicad_mod"),
        kicad!("C_0402_1005Metric.kicad_mod"),
        kicad!("C_0603_1608Metric.kicad_mod"),
        kicad!("C_0805_2012Metric.kicad_mod"),
        kicad!("LED_0603_1608Metric.kicad_mod"),
        kicad!("PinHeader_1x06_P2.54mm_Vertical.kicad_mod"),
    ]
    .iter()
    .map(|(src, source)| Footprint::from_kicad(src, source).expect("vendored footprint parses"))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(name: &str) -> Footprint {
        builtin().into_iter().find(|f| f.name == name).unwrap()
    }

    #[test]
    fn usb_c_matches_the_hro_land_pattern() {
        let f = fp("USB_C_Receptacle_HRO_TYPE-C-31-M-12");
        assert_eq!(f.pads.len(), 22);
        let a5 = f.pads.iter().find(|p| p.name == "A5").unwrap();
        // KiCad: (at -1.25 -4.045), so Y-up puts the signal row at +4.045.
        assert_eq!(a5.pos, Pt::mm(-1.25, 4.045));
        assert_eq!(a5.size, [mm(0.3), mm(1.45)]);
        let slots: Vec<_> = f.pads.iter().filter(|p| p.name == "SH").collect();
        assert_eq!(slots.len(), 4);
        assert!(slots.iter().all(|p| p.kind == PadKind::Tht && p.drill.unwrap()[0] == mm(0.6)));
        assert_eq!(f.pads.iter().filter(|p| p.kind == PadKind::Npth).count(), 2);
    }

    #[test]
    fn module_has_keepout_and_thermal_vias() {
        let f = fp("ESP32-C3-WROOM-02");
        assert_eq!(f.keepouts.len(), 1);
        assert_eq!(f.keepouts[0], Rect::new(Pt::mm(-14.0, 7.1), Pt::mm(14.0, 18.1)));
        assert_eq!(f.pads.iter().filter(|p| p.kind == PadKind::Paste).count(), 9);
        assert_eq!(f.pads.iter().filter(|p| p.name == "19" && p.kind == PadKind::Tht).count(), 12);
        assert_eq!(f.body, Rect::new(Pt::mm(-9.0, -6.9), Pt::mm(9.0, 13.1)));
    }

    #[test]
    fn every_builtin_has_a_source() {
        for f in builtin() {
            assert!(!f.source.is_empty(), "{}", f.name);
            assert!(f.courtyard.w() > 0 && f.courtyard.h() > 0, "{}", f.name);
        }
    }
}
