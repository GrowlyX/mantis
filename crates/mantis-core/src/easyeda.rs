//! Import any LCSC part from EasyEDA's component data.
//!
//! EasyEDA publishes a symbol (pin names and numbers) and a footprint (pads)
//! for every part LCSC sells. That is what makes the part library open-ended:
//! a part does not have to be hand-entered before Claude can place it.
//!
//! Units are 10 mil (0.254 mm), Y down, with an arbitrary origin given in the
//! footprint head. This reads what a board needs and ignores the rest.

use crate::footprint::{Footprint, Line, Pad, PadKind, PadShape, grow, union};
use crate::geom::{Nm, Pt, Rect, mm};
use crate::model3d::RawPose;
use crate::parts::{Body, BodyStyle, Mount, Part, PinDef, PinKind};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::BTreeMap;

const UNIT_MM: f64 = 0.254;

fn num(s: &str) -> f64 {
    s.trim().parse().unwrap_or(0.0)
}

/// Guess a pin's electrical role from its name. Recorded as an inference, not a fact.
pub fn role_from_name(name: &str, pin_count: usize) -> PinKind {
    let n = name.to_uppercase();
    let n = n.trim();
    let is = |list: &[&str]| list.iter().any(|x| n == *x);
    let starts = |list: &[&str]| list.iter().any(|x| n.starts_with(x));
    if pin_count <= 2 {
        return PinKind::Passive;
    }
    if is(&["NC", "N.C.", "N/C", "DNC"]) {
        PinKind::Nc
    } else if is(&["GND", "VSS", "AGND", "DGND", "PGND", "EP", "EPAD", "VSSA", "GNDA", "PAD"]) || starts(&["GND", "VSS"]) {
        PinKind::PowerIn
    } else if is(&["VOUT", "VBUS", "OUT", "VO", "VOUT1", "VOUT2"]) {
        PinKind::PowerSource
    } else if starts(&["VCC", "VDD", "VIN", "VBAT", "AVDD", "DVDD", "IOVDD", "VDDA", "VDDIO", "3V3", "+3V3", "5V", "VSYS", "VM", "VS"]) {
        PinKind::PowerIn
    } else {
        PinKind::Io
    }
}

fn prefix_of(pre: &str) -> String {
    let p: String = pre.chars().take_while(|c| c.is_ascii_alphabetic()).collect::<String>().to_uppercase();
    match p.as_str() {
        "" => "U".into(),
        "USBC" | "USB" | "CN" | "H" | "P" | "CON" | "HDR" | "DC" | "CARD" | "SD" => "J".into(),
        "LED" => "D".into(),
        "KEY" | "BTN" | "S" => "SW".into(),
        "X" | "XTAL" => "Y".into(),
        other => other.to_string(),
    }
}

/// Parse `10kΩ`, `4.7uF`, `100nF 16V` style text into the attributes checks use.
pub fn passive_attrs(prefix: &str, text: &str) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    let t = text.replace('μ', "u").replace('µ', "u").replace('Ω', "R");
    let tokens: Vec<&str> = t.split(|c: char| c.is_whitespace() || c == '(' || c == ')' || c == ';' || c == ',').filter(|s| !s.is_empty()).collect();
    let split = |tok: &str| -> Option<(f64, String)> {
        let end = tok.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
        let v: f64 = tok[..end].parse().ok()?;
        Some((v, tok[end..].to_string()))
    };
    for tok in tokens {
        let Some((v, unit)) = split(tok) else { continue };
        match (prefix, unit.as_str()) {
            ("R", "R") => drop(out.entry("ohms".into()).or_insert(v)),
            ("R", "mR") => drop(out.entry("ohms".into()).or_insert(v * 1e-3)),
            ("R", "kR") | ("R", "KR") | ("R", "k") | ("R", "K") => drop(out.entry("ohms".into()).or_insert(v * 1e3)),
            ("R", "MR") | ("R", "M") => drop(out.entry("ohms".into()).or_insert(v * 1e6)),
            ("C", "pF") => drop(out.entry("farads".into()).or_insert(v * 1e-12)),
            ("C", "nF") => drop(out.entry("farads".into()).or_insert(v * 1e-9)),
            ("C", "uF") => drop(out.entry("farads".into()).or_insert(v * 1e-6)),
            ("C", "V") => drop(out.entry("v_max".into()).or_insert(v)),
            _ => {}
        }
    }
    out
}

/// What the importer could not take at face value. Shown to the user and to Claude.
#[derive(Debug, Default, Clone)]
pub struct ImportNotes {
    pub notes: Vec<String>,
}

/// Build a part and its footprint from EasyEDA's `result` object for one LCSC code.
/// Supply offers are filled in by the caller.
pub fn parse(result: &Value, lcsc: &str, fetched: &str) -> Result<(Part, Footprint, ImportNotes, Option<RawPose>)> {
    let mut notes = ImportNotes::default();
    let sym = &result["dataStr"];
    let pkg = &result["packageDetail"]["dataStr"];
    let para = &sym["head"]["c_para"];
    let shapes = pkg["shape"].as_array().context("part has no footprint in the EasyEDA library")?;
    let (ox, oy) = (pkg["head"]["x"].as_f64().unwrap_or(0.0), pkg["head"]["y"].as_f64().unwrap_or(0.0));
    let at = |x: f64, y: f64| Pt::new(mm((x - ox) * UNIT_MM), -mm((y - oy) * UNIT_MM));
    let len = |v: f64| mm(v * UNIT_MM);

    let mut pads: Vec<Pad> = Vec::new();
    let mut silk = Vec::new();
    let mut body: Option<Rect> = None;
    let mut pose: Option<RawPose> = None;
    let mut approximated = 0;
    for shape in shapes.iter().filter_map(Value::as_str) {
        let f: Vec<&str> = shape.split('~').collect();
        match f[0] {
            "PAD" if f.len() > 15 => {
                let (cx, cy, mut w, mut h) = (num(f[2]), num(f[3]), num(f[4]), num(f[5]));
                let layer = f[6];
                let name = f[8].to_string();
                let hole_r = num(f[9]);
                let rot = num(f[11]).round() as i32;
                let hole_len = num(f[13]);
                let plated = f[15] != "N";
                let quarter = rot.rem_euclid(180) == 90;
                let mut pad_rot = 0;
                let shape = match f[1] {
                    "RECT" | "POLYGON" => {
                        // The corner list is the pad as drawn, so its bounds are exact for
                        // rectangles at right angles and a close cover for odd outlines.
                        let pts: Vec<f64> = f[10].split_whitespace().map(num).collect();
                        if pts.len() >= 8 && rot.rem_euclid(90) == 0 {
                            let xs = pts.iter().step_by(2).cloned();
                            let ys = pts.iter().skip(1).step_by(2).cloned();
                            w = xs.clone().fold(f64::MIN, f64::max) - xs.fold(f64::MAX, f64::min);
                            h = ys.clone().fold(f64::MIN, f64::max) - ys.fold(f64::MAX, f64::min);
                        } else {
                            pad_rot = -rot;
                        }
                        if f[1] == "POLYGON" {
                            approximated += 1;
                        }
                        PadShape::Rect
                    }
                    kind => {
                        if quarter {
                            std::mem::swap(&mut w, &mut h);
                        } else if rot.rem_euclid(90) != 0 {
                            pad_rot = -rot;
                        }
                        if kind == "ELLIPSE" && (w - h).abs() < 1e-6 { PadShape::Circle } else { PadShape::Oval }
                    }
                };
                let size = [len(w), len(h)];
                let drill = (hole_r > 0.0).then(|| {
                    let d = len(hole_r * 2.0);
                    if hole_len > 0.0 {
                        let l = len(hole_len).max(d);
                        // A slot runs along the pad's longer side.
                        if size[1] >= size[0] { [d, l] } else { [l, d] }
                    } else {
                        [d, d]
                    }
                });
                let kind = match (drill.is_some(), plated) {
                    (true, true) => PadKind::Tht,
                    (true, false) => PadKind::Npth,
                    (false, _) => PadKind::Smd,
                };
                if kind == PadKind::Smd && layer == "2" {
                    notes.notes.push(format!("pad {name} is on the bottom layer in the library; placed on the component side"));
                }
                pads.push(Pad { name, kind, shape, pos: at(cx, cy), size, rot: pad_rot, rratio: 0.0, drill, mask: true, paste: kind == PadKind::Smd });
            }
            "HOLE" if f.len() > 3 => {
                let d = len(num(f[3]));
                pads.push(Pad { name: String::new(), kind: PadKind::Npth, shape: PadShape::Circle, pos: at(num(f[1]), num(f[2])), size: [d, d], rot: 0, rratio: 0.0, drill: Some([d, d]), mask: true, paste: false });
            }
            // Layer 3 is the top silkscreen.
            "TRACK" if f.len() > 4 && f[2] == "3" => {
                let pts: Vec<f64> = f[4].split_whitespace().map(num).collect();
                let pts: Vec<Pt> = pts.chunks_exact(2).map(|p| at(p[0], p[1])).collect();
                let w = len(num(f[1])).max(mm(0.12));
                silk.extend(pts.windows(2).map(|p| Line { a: p[0], b: p[1], w }));
            }
            "SVGNODE" => {
                // The 3D outline carries the body's footprint on the board.
                if let Ok(v) = serde_json::from_str::<Value>(shape.split_once('~').map_or("", |x| x.1)) {
                    let a = &v["attrs"];
                    let (w, h) = (a["c_width"].as_str().map(num).unwrap_or(0.0), a["c_height"].as_str().map(num).unwrap_or(0.0));
                    let origin: Vec<f64> = a["c_origin"].as_str().unwrap_or("").split(',').map(num).collect();
                    if w > 0.0 && h > 0.0 && origin.len() == 2 {
                        let c = at(origin[0], origin[1]);
                        let turned = a["c_rotation"].as_str().and_then(|r| r.split(',').nth(2).map(num)).is_some_and(|z| (z.round() as i32).rem_euclid(180) == 90);
                        let (w, h) = if turned { (h, w) } else { (w, h) };
                        body = Some(Rect::new(Pt::new(c.x - len(w) / 2, c.y - len(h) / 2), Pt::new(c.x + len(w) / 2, c.y + len(h) / 2)));
                        if let Some(id) = a["uuid"].as_str().filter(|u| !u.is_empty()) {
                            let r: Vec<f32> = a["c_rotation"].as_str().unwrap_or("0,0,0").split(',').map(|v| num(v) as f32).collect();
                            let rot = [r.first().copied().unwrap_or(0.0), r.get(1).copied().unwrap_or(0.0), r.get(2).copied().unwrap_or(0.0)];
                            pose = Some(RawPose { id: id.to_string(), rot, centre: [c.x as f32 / 1e6, c.y as f32 / 1e6] });
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if !pads.iter().any(|p| p.has_copper()) {
        bail!("{lcsc}: the library footprint has no pads");
    }
    if approximated > 0 {
        notes.notes.push(format!("{approximated} irregular pad outline(s) were replaced by their bounding rectangles"));
    }

    let pad_box = pads
        .iter()
        .filter(|p| p.has_copper())
        .map(|p| Rect::new(Pt::new(p.pos.x - p.size[0] / 2, p.pos.y - p.size[1] / 2), Pt::new(p.pos.x + p.size[0] / 2, p.pos.y + p.size[1] / 2)))
        .reduce(|a, b| union(&a, &b))
        .unwrap();
    let body = match body {
        Some(b) => b,
        None => {
            notes.notes.push("no body outline in the library; using the pad extent".into());
            pad_box
        }
    };
    let title = result["packageDetail"]["title"].as_str().unwrap_or("package").to_string();
    let footprint = Footprint {
        name: format!("{title} ({lcsc})"),
        pads,
        silk,
        courtyard: grow(&union(&body, &pad_box), mm(0.25)),
        body,
        keepouts: vec![],
        source: format!("EasyEDA/LCSC library, package {title}, part {lcsc}, fetched {fetched}"),
    };

    // Pins: `P~show~electric~spice~x~y~rot~id~locked^^dot^^path^^name text^^number text^^...`.
    let mut pins: Vec<PinDef> = Vec::new();
    let sym_shapes = sym["shape"].as_array().cloned().unwrap_or_default();
    let raw: Vec<(String, String, String)> = sym_shapes
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| s.starts_with("P~"))
        .filter_map(|s| {
            let seg: Vec<&str> = s.split("^^").collect();
            let head: Vec<&str> = seg.first()?.split('~').collect();
            let name = seg.get(3)?.split('~').nth(4)?.to_string();
            let number = seg.get(4)?.split('~').nth(4)?.to_string();
            Some((number, name, head.get(2).unwrap_or(&"").to_string()))
        })
        .collect();
    let count = raw.len();
    let mut inferred = false;
    for (number, name, electric) in raw {
        if !footprint.pads.iter().any(|p| p.name == number) {
            notes.notes.push(format!("symbol pin {name} ({number}) has no pad in the footprint"));
            continue;
        }
        let kind = match electric.as_str() {
            "1" if count > 2 => PinKind::Input,
            "2" => PinKind::Output,
            "3" => PinKind::Io,
            "4" => PinKind::PowerIn,
            _ => {
                inferred = true;
                role_from_name(&name, count)
            }
        };
        let name = if name.trim().is_empty() { number.clone() } else { name };
        pins.push(PinDef { pad: number, name, kind, functions: vec![] });
    }
    // Pads the symbol does not mention (shields, tabs) still need a pin so they can be wired.
    let extra: Vec<String> = footprint.pads.iter().filter(|p| p.has_copper() && !pins.iter().any(|x| x.pad == p.name)).map(|p| p.name.clone()).collect();
    for pad in extra {
        if !pins.iter().any(|p| p.pad == pad) {
            notes.notes.push(format!("pad {pad} is not in the symbol; added as a passive pin"));
            pins.push(PinDef { pad: pad.clone(), name: pad, kind: PinKind::Passive, functions: vec![] });
        }
    }

    let prefix = prefix_of(para["pre"].as_str().unwrap_or("U?"));
    let mpn = para["Manufacturer Part"].as_str().or(para["name"].as_str()).or(result["title"].as_str()).unwrap_or(lcsc).to_string();
    // A part with any surface-mount pad is machine-placed, even if it also has through-hole tabs.
    let tht = !footprint.pads.iter().any(|p| p.kind == PadKind::Smd);
    let (bw, bh) = (footprint.body.w(), footprint.body.h());
    let style = match (prefix.as_str(), pins.len()) {
        ("R", 2) => BodyStyle::Resistor,
        ("C", 2) => BodyStyle::Capacitor,
        _ => BodyStyle::Box,
    };
    // The library gives no height; this is only for the picture.
    let height: Nm = match style {
        BodyStyle::Resistor => bh.min(mm(0.6)),
        BodyStyle::Capacitor => bh.min(mm(1.25)),
        _ if tht => mm(6.0),
        _ if prefix == "J" || prefix == "SW" => mm(2.5),
        _ => mm(1.0),
    };
    let c = footprint.body.center();
    let mut sources = vec![format!("EasyEDA/LCSC library symbol for {lcsc} (pin names and numbers), fetched {fetched}")];
    if inferred {
        sources.push("Pin roles inferred from pin names; not from a datasheet".into());
    }
    let part = Part {
        value: mpn.clone(),
        mpn,
        manufacturer: para["Manufacturer"].as_str().unwrap_or_default().to_string(),
        description: result["description"].as_str().filter(|d| !d.is_empty()).or(result["title"].as_str()).unwrap_or_default().to_string(),
        prefix,
        package: para["package"].as_str().unwrap_or(&title).to_string(),
        footprint: footprint.name.clone(),
        mount: if tht { Mount::Tht } else { Mount::Smd },
        pins,
        body: Body { style, size: [bw, bh, height], offset: [c.x, c.y] },
        offers: vec![],
        attrs: BTreeMap::new(),
        straps: vec![],
        sources,
        model: None,
        specs: BTreeMap::new(),
        datasheet: None,
    };
    Ok((part, footprint, notes, pose))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A cut-down record in EasyEDA's format for a SOT-23-5 regulator.
    fn regulator() -> Value {
        let pin = |n: u8, name: &str| format!("P~show~0~{n}~350~310~180~g{n}~0^^350~310^^M 350 310 h 10~#880000^^1~363.7~314~0~{name}~start~~~#0000FF^^1~359.5~309~0~{n}~end~~~#0000FF^^0~357~310^^0~M 360 313");
        let pad = |n: u8, x: f64, y: f64| {
            let (w, h) = (2.45, 4.35);
            format!("PAD~RECT~{x}~{y}~{w}~{h}~1~~{n}~0~{} {} {} {} {} {} {} {}~0~g{n}~0~~Y~0~0~0.2~{x},{y}", x - w / 2.0, y + h / 2.0, x + w / 2.0, y + h / 2.0, x + w / 2.0, y - h / 2.0, x - w / 2.0, y - h / 2.0)
        };
        json!({
            "title": "AP2112K-3.3TRG1", "description": "",
            "dataStr": {"head": {"c_para": {"pre": "U?", "name": "AP2112K-3.3TRG1", "package": "SOT-25-5", "Manufacturer": "DIODES", "Manufacturer Part": "AP2112K-3.3TRG1"}},
                "shape": [pin(1, "VIN"), pin(2, "GND"), pin(3, "EN"), pin(4, "NC"), pin(5, "VOUT")]},
            "packageDetail": {"title": "SOT-25-5", "dataStr": {"head": {"x": 3999.5011, "y": 2998.0},
                "shape": [pad(4, 4003.24, 2992.882), pad(5, 3995.762, 2992.882), pad(1, 3995.762, 3003.118), pad(2, 3999.499, 3003.118), pad(3, 4003.24, 3003.118),
                    "TRACK~1~3~~4005.0598 2999.97 3994.0398 2999.97~g9~0",
                    "SVGNODE~{\"attrs\":{\"c_width\":\"11.4173\",\"c_height\":\"11.0236\",\"c_rotation\":\"0,0,0\",\"c_origin\":\"3999.5011,2998\"}}"]}}
        })
    }

    #[test]
    fn imports_pads_pins_and_roles() {
        let (part, fp, _, pose) = parse(&regulator(), "C51118", "2026-11-26").unwrap();
        assert!(pose.is_none());
        assert_eq!(part.mpn, "AP2112K-3.3TRG1");
        assert_eq!(part.prefix, "U");
        assert_eq!(fp.pads.len(), 5);
        // Pad 1 sits 0.95 mm left of centre and 1.3 mm below it (Y flips to up).
        let p1 = fp.pads.iter().find(|p| p.name == "1").unwrap();
        assert!((p1.pos.x - mm(-0.9497)).abs() < 2_000 && (p1.pos.y - mm(-1.3)).abs() < 2_000, "{:?}", p1.pos);
        assert!((p1.size[0] - mm(0.6223)).abs() < 2_000 && (p1.size[1] - mm(1.1049)).abs() < 2_000);
        assert_eq!(part.pin("GND").unwrap().kind, PinKind::PowerIn);
        assert_eq!(part.pin("VIN").unwrap().kind, PinKind::PowerIn);
        assert_eq!(part.pin("NC").unwrap().kind, PinKind::Nc);
        assert_eq!(part.pin("EN").unwrap().kind, PinKind::Io);
        assert!(part.sources.iter().any(|s| s.contains("inferred")));
        assert!((fp.body.w() - mm(2.9)).abs() < 2_000);
        assert_eq!(fp.silk.len(), 1);
    }

    #[test]
    fn reads_passive_values() {
        assert_eq!(passive_attrs("R", "10kΩ ±1% 62.5mW 0402")["ohms"], 10_000.0);
        assert_eq!(passive_attrs("R", "5.1KΩ (5101) ±1%")["ohms"], 5_100.0);
        let c = passive_attrs("C", "100nF ±10% 16V Ceramic Capacitor X7R 0402");
        assert!((c["farads"] - 100e-9).abs() < 1e-15);
        assert_eq!(c["v_max"], 16.0);
        assert!(passive_attrs("U", "3.3V 600mA").is_empty());
    }
}
