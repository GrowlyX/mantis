//! Gerber RS-274X writer with X2 file attributes.
//!
//! Coordinates use format 4.6 in millimetres, so a Gerber integer is exactly
//! one nanometre and board coordinates are written without conversion.

use mantis_core::board::{Board, Layer};
use mantis_core::check::FabProfile;
use mantis_core::footprint::PadKind;
use mantis_core::geom::Shape;
use std::collections::BTreeMap;
use std::fmt::Write;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GerberLayer {
    Copper(Layer),
    Mask(Layer),
    Paste(Layer),
    Silk(Layer),
    Outline,
}

impl GerberLayer {
    pub const ALL: [GerberLayer; 9] = [
        GerberLayer::Copper(Layer::Top),
        GerberLayer::Copper(Layer::Bottom),
        GerberLayer::Mask(Layer::Top),
        GerberLayer::Mask(Layer::Bottom),
        GerberLayer::Paste(Layer::Top),
        GerberLayer::Paste(Layer::Bottom),
        GerberLayer::Silk(Layer::Top),
        GerberLayer::Silk(Layer::Bottom),
        GerberLayer::Outline,
    ];

    /// KiCad-style suffix, one of the naming schemes PCBWay documents.
    pub fn suffix(self) -> &'static str {
        let side = |l: Layer, top: &'static str, bottom: &'static str| if l == Layer::Top { top } else { bottom };
        match self {
            GerberLayer::Copper(l) => side(l, "F_Cu.gbr", "B_Cu.gbr"),
            GerberLayer::Mask(l) => side(l, "F_Mask.gbr", "B_Mask.gbr"),
            GerberLayer::Paste(l) => side(l, "F_Paste.gbr", "B_Paste.gbr"),
            GerberLayer::Silk(l) => side(l, "F_Silkscreen.gbr", "B_Silkscreen.gbr"),
            GerberLayer::Outline => "Edge_Cuts.gbr",
        }
    }

    fn file_function(self) -> &'static str {
        let side = |l: Layer, top: &'static str, bottom: &'static str| if l == Layer::Top { top } else { bottom };
        match self {
            GerberLayer::Copper(l) => side(l, "Copper,L1,Top", "Copper,L2,Bot"),
            GerberLayer::Mask(l) => side(l, "Soldermask,Top", "Soldermask,Bot"),
            GerberLayer::Paste(l) => side(l, "Paste,Top", "Paste,Bot"),
            GerberLayer::Silk(l) => side(l, "Legend,Top", "Legend,Bot"),
            GerberLayer::Outline => "Profile,NP",
        }
    }

    fn polarity(self) -> &'static str {
        match self {
            GerberLayer::Mask(_) => "Negative",
            _ => "Positive",
        }
    }
}

const ROUND_RECT_MACRO: &str = "%AMRoundRect*\n0 Rounded rectangle: $1 radius, $2-$9 the four corner centres*\n4,1,4,$2,$3,$4,$5,$6,$7,$8,$9,$2,$3,0*\n1,1,$1+$1,$2,$3*\n1,1,$1+$1,$4,$5*\n1,1,$1+$1,$6,$7*\n1,1,$1+$1,$8,$9*\n20,1,$1+$1,$2,$3,$4,$5,0*\n20,1,$1+$1,$4,$5,$6,$7,0*\n20,1,$1+$1,$6,$7,$8,$9,0*\n20,1,$1+$1,$8,$9,$2,$3,0*%\n";

fn mmf(v: f64) -> String {
    format!("{:.6}", v / 1e6)
}

struct Writer {
    apertures: BTreeMap<String, u32>,
    body: String,
    current: u32,
    uses_macro: bool,
}

impl Writer {
    fn new() -> Self {
        Writer { apertures: BTreeMap::new(), body: String::new(), current: 0, uses_macro: false }
    }

    fn select(&mut self, def: String) {
        let next = 10 + self.apertures.len() as u32;
        let code = *self.apertures.entry(def).or_insert(next);
        if code != self.current {
            let _ = writeln!(self.body, "D{code}*");
            self.current = code;
        }
    }

    fn xy(p: [f64; 2]) -> String {
        format!("X{}Y{}", p[0].round() as i64, p[1].round() as i64)
    }

    fn flash(&mut self, def: String, at: [f64; 2]) {
        self.select(def);
        let _ = writeln!(self.body, "{}D03*", Self::xy(at));
    }

    fn stroke(&mut self, a: [f64; 2], b: [f64; 2], width: f64) {
        self.select(format!("C,{}", mmf(width)));
        let _ = writeln!(self.body, "{}D02*", Self::xy(a));
        let _ = writeln!(self.body, "{}D01*", Self::xy(b));
    }

    fn region(&mut self, pts: &[[f64; 2]]) {
        let _ = writeln!(self.body, "G36*");
        let _ = writeln!(self.body, "{}D02*", Self::xy(pts[0]));
        for p in pts[1..].iter().chain(std::iter::once(&pts[0])) {
            let _ = writeln!(self.body, "{}D01*", Self::xy(*p));
        }
        let _ = writeln!(self.body, "G37*");
    }

    /// Draw any pad or via shape with the most specific aperture that fits.
    fn shape(&mut self, s: &Shape) {
        match s.pts.len() {
            1 => self.flash(format!("C,{}", mmf(s.r * 2.0)), s.pts[0]),
            2 => self.stroke(s.pts[0], s.pts[1], s.r * 2.0),
            4 => {
                let c = [s.pts.iter().map(|p| p[0]).sum::<f64>() / 4.0, s.pts.iter().map(|p| p[1]).sum::<f64>() / 4.0];
                let square = s.pts.iter().all(|p| ((p[0] - c[0]).abs() - (s.pts[0][0] - c[0]).abs()).abs() < 1.0 && ((p[1] - c[1]).abs() - (s.pts[0][1] - c[1]).abs()).abs() < 1.0);
                if s.r <= 0.0 && square {
                    let (w, h) = ((s.pts[0][0] - c[0]).abs() * 2.0, (s.pts[0][1] - c[1]).abs() * 2.0);
                    self.flash(format!("R,{}X{}", mmf(w), mmf(h)), c);
                } else if s.r > 0.0 {
                    self.uses_macro = true;
                    let corners: Vec<String> = s.pts.iter().flat_map(|p| [mmf(p[0] - c[0]), mmf(p[1] - c[1])]).collect();
                    self.flash(format!("RoundRect,{}X{}", mmf(s.r), corners.join("X")), c);
                } else {
                    self.region(&s.pts);
                }
            }
            _ => self.region(&s.outline(8)),
        }
    }

    fn finish(self, board: &Board, layer: GerberLayer) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "%TF.GenerationSoftware,Mantis,Mantis,{}*%", env!("CARGO_PKG_VERSION"));
        let _ = writeln!(out, "%TF.ProjectId,{},{},1*%", sanitize(&board.name), "00000000-0000-0000-0000-000000000000");
        let _ = writeln!(out, "%TF.SameCoordinates,Original*%");
        let _ = writeln!(out, "%TF.FileFunction,{}*%", layer.file_function());
        let _ = writeln!(out, "%TF.FilePolarity,{}*%", layer.polarity());
        out.push_str("%FSLAX46Y46*%\n%MOMM*%\n%LPD*%\nG01*\nG75*\n");
        if self.uses_macro {
            out.push_str(ROUND_RECT_MACRO);
        }
        let mut defs: Vec<(&String, &u32)> = self.apertures.iter().collect();
        defs.sort_by_key(|d| *d.1);
        for (def, code) in defs {
            let _ = writeln!(out, "%ADD{code}{def}*%");
        }
        out.push_str(&self.body);
        out.push_str("M02*\n");
        out
    }
}

pub fn sanitize(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let s = s.trim_matches('_').to_string();
    if s.is_empty() { "board".into() } else { s }
}

/// Points along the board outline, counter-clockwise.
pub fn outline_points(board: &Board) -> Vec<[f64; 2]> {
    board.outline.shape().outline(24)
}

pub fn write_layer(board: &Board, layer: GerberLayer, fab: &FabProfile) -> String {
    let mut w = Writer::new();
    match layer {
        GerberLayer::Copper(side) => {
            for c in board.copper().iter().filter(|c| c.layer == side) {
                w.shape(&c.shape);
            }
        }
        GerberLayer::Mask(side) => {
            let grow = fab.mask_expansion as f64;
            for comp in &board.components {
                let Some(fp) = board.footprint_of(comp) else { continue };
                let xf = comp.xf();
                for pad in &fp.pads {
                    let on_side = match pad.kind {
                        PadKind::Smd => pad.mask && comp.side == side,
                        PadKind::Tht => pad.mask,
                        // Keep mask out of unplated holes.
                        PadKind::Npth => true,
                        PadKind::Paste => false,
                    };
                    if !on_side {
                        continue;
                    }
                    match (pad.kind, pad.drill_shape(&xf)) {
                        (PadKind::Npth, Some(hole)) => w.shape(&hole.inflate(grow)),
                        _ => w.shape(&pad.shape(&xf).grow(grow)),
                    }
                }
            }
            for hole in board.holes().iter().filter(|h| matches!(h.owner, mantis_core::board::Owner::Mount(_))) {
                w.shape(&hole.shape.inflate(grow));
            }
            // Vias stay tented: no opening.
        }
        GerberLayer::Paste(side) => {
            for comp in board.components.iter().filter(|c| c.side == side && !c.dnp) {
                let Some(fp) = board.footprint_of(comp) else { continue };
                for pad in fp.pads.iter().filter(|p| p.paste && matches!(p.kind, PadKind::Smd | PadKind::Paste)) {
                    w.shape(&pad.shape(&comp.xf()));
                }
            }
        }
        GerberLayer::Silk(side) => {
            for l in board.silk(side) {
                // Lines thinner than the fab can print are widened rather than dropped.
                w.stroke(l.a.f(), l.b.f(), l.w.max(fab.min_silk_line) as f64);
            }
        }
        GerberLayer::Outline => {
            let pts = outline_points(board);
            for i in 0..pts.len() {
                w.stroke(pts[i], pts[(i + 1) % pts.len()], 100_000.0);
            }
        }
    }
    w.finish(board, layer)
}
