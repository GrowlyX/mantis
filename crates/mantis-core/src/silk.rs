//! Silkscreen: footprint graphics plus reference designators in a stroke font.
//!
//! Both the Gerber writer and the renderer draw from `Board::silk`, so what
//! you see is what gets printed.

use crate::board::{Board, Layer};
use crate::footprint::{Line, PadKind};
use crate::geom::{Nm, Pt, Shape, mm};
use crate::route::edge_depth;

/// Glyphs on a 4 x 6 grid. Strokes are separated by `;`, points by spaces.
fn glyph(c: char) -> &'static str {
    match c.to_ascii_uppercase() {
        'A' => "00 04 26 44 40;02 42",
        'B' => "00 06 36 45 44 33 03;33 42 41 30 00",
        'C' => "45 36 16 05 01 10 30 41",
        'D' => "00 06 26 44 42 20 00",
        'E' => "46 06 00 40;03 33",
        'F' => "46 06 00;03 33",
        'G' => "45 36 16 05 01 10 30 41 43 23",
        'H' => "00 06;40 46;03 43",
        'I' => "10 30;20 26;16 36",
        'J' => "01 10 30 41 46",
        'K' => "00 06;46 03 40",
        'L' => "06 00 40",
        'M' => "00 06 23 46 40",
        'N' => "00 06 40 46",
        'O' | '0' => "10 01 05 16 36 45 41 30 10",
        'P' => "00 06 36 45 44 33 03",
        'Q' => "10 01 05 16 36 45 41 30 10;22 40",
        'R' => "00 06 36 45 44 33 03;23 40",
        'S' | '5' => "45 36 16 05 04 13 33 42 41 30 10 01",
        'T' => "06 46;26 20",
        'U' => "06 01 10 30 41 46",
        'V' => "06 20 46",
        'W' => "06 10 23 30 46",
        'X' => "00 46;06 40",
        'Y' => "06 23 46;23 20",
        'Z' => "06 46 00 40",
        '1' => "15 26 20;10 30",
        '2' => "05 16 36 45 44 00 40",
        '3' => "05 16 36 45 44 33 13;33 42 41 30 10 01",
        '4' => "30 36 02 42",
        '6' => "36 16 05 01 10 30 41 42 33 03",
        '7' => "06 46 10",
        '8' => "13 04 05 16 36 45 44 33 13 02 01 10 30 41 42 33",
        '9' => "10 30 41 45 36 16 05 04 13 43",
        '+' => "03 43;21 25",
        '-' => "03 43",
        '.' => "20 21",
        '_' => "00 40",
        '/' => "00 46",
        ':' => "21 22;24 25",
        _ => "",
    }
}

pub const ADVANCE: f64 = 6.0;
pub const CAP: f64 = 6.0;

pub fn text_width(text: &str, height: Nm) -> Nm {
    let n = text.chars().count() as f64;
    ((n * ADVANCE - 2.0).max(0.0) * height as f64 / CAP) as Nm
}

/// Stroke `text` with its baseline centre at `at`.
pub fn text_lines(text: &str, at: Pt, height: Nm, stroke: Nm, rot: i32) -> Vec<Line> {
    let k = height as f64 / CAP;
    let x0 = -(text_width(text, height) as f64) / 2.0;
    let mut out = Vec::new();
    for (i, ch) in text.chars().enumerate() {
        let ox = x0 + i as f64 * ADVANCE * k;
        for stroke_def in glyph(ch).split(';').filter(|s| !s.is_empty()) {
            let pts: Vec<Pt> = stroke_def
                .split(' ')
                .map(|p| {
                    let b = p.as_bytes();
                    let (gx, gy) = ((b[0] - b'0') as f64, (b[1] - b'0') as f64);
                    Pt::new((ox + gx * k) as Nm, (gy * k) as Nm).rot(rot).add(at)
                })
                .collect();
            out.extend(pts.windows(2).map(|w| Line { a: w[0], b: w[1], w: stroke }));
        }
    }
    out
}

pub const TEXT_HEIGHT: Nm = 1_000_000;
pub const TEXT_STROKE: Nm = 150_000;

impl Board {
    /// Where each reference designator is printed: baseline centre and rotation.
    pub fn refdes_anchor(&self, ci: usize) -> Option<(Pt, i32)> {
        let c = self.components.get(ci)?;
        let fp = self.footprint_of(c)?;
        let body = c.xf().rect(&fp.body);
        let court = c.xf().rect(&fp.courtyard);
        let big = body.w() > mm(8.0) && body.h() > mm(8.0);
        let at = if big {
            Pt::new(body.center().x, body.center().y - TEXT_HEIGHT / 2)
        } else {
            let above = Pt::new(court.center().x, court.max.y + mm(0.25));
            if above.y + TEXT_HEIGHT > self.outline.h - mm(0.3) {
                Pt::new(court.center().x, court.min.y - mm(0.25) - TEXT_HEIGHT)
            } else {
                above
            }
        };
        Some((at, 0))
    }

    /// Every silkscreen stroke on `layer`, in board coordinates, cut back from
    /// exposed pads, holes and the board edge so the file is printable as is.
    pub fn silk(&self, layer: Layer) -> Vec<Line> {
        let mut raw = Vec::new();
        let mut exposed: Vec<Shape> = Vec::new();
        for (ci, c) in self.components.iter().enumerate() {
            let Some(fp) = self.footprint_of(c) else { continue };
            let xf = c.xf();
            for pad in &fp.pads {
                match pad.kind {
                    PadKind::Smd if c.side == layer => exposed.push(pad.shape(&xf)),
                    PadKind::Tht => exposed.push(pad.shape(&xf)),
                    PadKind::Npth => exposed.extend(pad.drill_shape(&xf)),
                    _ => {}
                }
            }
            if c.side != layer {
                continue;
            }
            raw.extend(fp.silk.iter().map(|l| Line { a: xf.apply(l.a), b: xf.apply(l.b), w: l.w }));
            if let Some((at, rot)) = self.refdes_anchor(ci) {
                raw.extend(text_lines(&c.refdes, at, TEXT_HEIGHT, TEXT_STROKE, rot));
            }
        }
        let boxes: Vec<[f64; 4]> = exposed.iter().map(Shape::bbox).collect();
        let clear = |p: [f64; 2], half: f64| {
            let keep = half + SILK_TO_PAD as f64;
            edge_depth(self, Pt::new(p[0] as Nm, p[1] as Nm)) >= half + SILK_TO_EDGE as f64
                && !exposed.iter().zip(&boxes).any(|(s, b)| p[0] > b[0] - keep && p[0] < b[2] + keep && p[1] > b[1] - keep && p[1] < b[3] + keep && s.dist_pt(p) < keep)
        };
        let mut out = Vec::new();
        for l in raw {
            let (a, b) = (l.a.f(), l.b.f());
            let len = (b[0] - a[0]).hypot(b[1] - a[1]);
            let n = (len / 50_000.0).ceil().max(1.0) as usize;
            let at = |i: usize| [a[0] + (b[0] - a[0]) * i as f64 / n as f64, a[1] + (b[1] - a[1]) * i as f64 / n as f64];
            let mut start: Option<usize> = None;
            for i in 0..=n {
                let ok = clear(at(i), l.w as f64 / 2.0);
                match (ok, start) {
                    (true, None) => start = Some(i),
                    (false, Some(s)) => {
                        if i - 1 > s {
                            out.push(seg(at(s), at(i - 1), l.w));
                        }
                        start = None;
                    }
                    _ => {}
                }
            }
            if let Some(s) = start.filter(|s| *s < n) {
                out.push(seg(at(s), at(n), l.w));
            }
        }
        out
    }
}

/// Gap kept between silkscreen ink and exposed copper, and the board edge.
const SILK_TO_PAD: Nm = 150_000;
const SILK_TO_EDGE: Nm = 200_000;

fn seg(a: [f64; 2], b: [f64; 2], w: Nm) -> Line {
    Line { a: Pt::new(a[0].round() as Nm, a[1].round() as Nm), b: Pt::new(b[0].round() as Nm, b[1].round() as Nm), w }
}
