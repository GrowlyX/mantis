//! Fabrication files for enclosure pieces: STL for printing and milling
//! quotes, DXF for anything cut from flat sheet.

use anyhow::Result;
use mantis_core::Board;
use mantis_core::mech::{self, Assembly, Piece};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Binary STL, millimetres.
pub fn stl(piece: &Piece) -> Vec<u8> {
    let tris = piece.mesh();
    let mut out = Vec::with_capacity(84 + tris.len() * 50);
    let mut header = [0u8; 80];
    let title = format!("Mantis {} (mm)", piece.name);
    header[..title.len().min(80)].copy_from_slice(&title.as_bytes()[..title.len().min(80)]);
    out.extend_from_slice(&header);
    out.extend_from_slice(&(tris.len() as u32).to_le_bytes());
    for t in &tris {
        let (u, v) = ([t[1][0] - t[0][0], t[1][1] - t[0][1], t[1][2] - t[0][2]], [t[2][0] - t[0][0], t[2][1] - t[0][1], t[2][2] - t[0][2]]);
        let n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-12);
        for c in n {
            out.extend_from_slice(&(c / len).to_le_bytes());
        }
        for p in t {
            for c in p {
                out.extend_from_slice(&c.to_le_bytes());
            }
        }
        out.extend_from_slice(&[0, 0]);
    }
    out
}

/// R12 DXF of a flat piece's outline and holes, millimetres, lower-left at the origin.
pub fn dxf(piece: &Piece) -> Option<String> {
    if !piece.is_flat() {
        return None;
    }
    let b = piece.bounds();
    let mut out = String::from("0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n");
    for poly in piece.slabs[0].region.iter() {
        for ring in std::iter::once(poly.exterior()).chain(poly.interiors()) {
            out.push_str("0\nPOLYLINE\n8\nCUT\n66\n1\n70\n1\n");
            let pts: Vec<_> = ring.coords().collect();
            // The ring repeats its first point; a closed polyline must not.
            for c in &pts[..pts.len().saturating_sub(1)] {
                let _ = write!(out, "0\nVERTEX\n8\nCUT\n10\n{:.4}\n20\n{:.4}\n", c.x - b[0], c.y - b[1]);
            }
            out.push_str("0\nSEQEND\n");
        }
    }
    out.push_str("0\nENDSEC\n0\nEOF\n");
    Some(out)
}

fn file_name(board: &str, piece: &str, ext: &str) -> String {
    let clean = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect::<String>();
    format!("{}-{}.{ext}", clean(board), clean(piece))
}

/// Write every piece's files into `dir`. Returns the paths and the text for the order sheet.
pub fn export(board: &Board, dir: &Path) -> Result<Option<(Vec<PathBuf>, String)>> {
    let Some(asm) = mech::build(board) else { return Ok(None) };
    std::fs::create_dir_all(dir)?;
    let mut files = Vec::new();
    let mut sheet = String::new();
    sheet += "Enclosure (order through PCBWay's rapid prototyping services, or any print, laser or machining shop):\n";
    sheet += &format!("  Closed size        {:.1} x {:.1} x {:.1} mm\n", asm.size[0], asm.size[1], asm.size[2]);
    for piece in &asm.pieces {
        let stl_path = dir.join(file_name(&board.name, &piece.name, "stl"));
        std::fs::write(&stl_path, stl(piece))?;
        let mut names = vec![stl_path.file_name().unwrap().to_string_lossy().into_owned()];
        files.push(stl_path);
        // A kernel solid also goes out as STEP: exact geometry, which machine shops quote from.
        if let Some(step) = piece.solid.as_ref().and_then(|x| x.step.as_ref()) {
            let p = dir.join(file_name(&board.name, &piece.name, "step"));
            std::fs::write(&p, step)?;
            names.push(p.file_name().unwrap().to_string_lossy().into_owned());
            files.push(p);
        }
        if let Some(text) = dxf(piece) {
            let p = dir.join(file_name(&board.name, &piece.name, "dxf"));
            std::fs::write(&p, text)?;
            names.push(p.file_name().unwrap().to_string_lossy().into_owned());
            files.push(p);
        }
        let b = piece.bounds();
        sheet += &format!(
            "  {:<14} {}, {} {}, {:.1} x {:.1} x {:.1} mm, {:.1} cm3\n                 files: {}\n",
            piece.name,
            piece.fab.process.label(),
            piece.fab.material,
            piece.fab.color,
            b[3] - b[0],
            b[4] - b[1],
            b[5] - b[2],
            piece.volume_mm3() / 1000.0,
            names.join(", ")
        );
        if piece.fab.process == mech::Process::Cnc && piece.solid.is_none() {
            sheet += "                 Machine shops usually quote from STEP, which Mantis does not write yet; the STL carries the exact geometry.\n";
        }
        // Each sticker's artwork, at its printed size, for a sticker printer.
        for sticker in &piece.stickers {
            let p = dir.join(file_name(&board.name, &format!("{} sticker {}", piece.name, sticker.name), "svg"));
            std::fs::write(&p, &sticker.svg)?;
            sheet += &format!("                 sticker \"{}\", {:.0} x {:.0} mm: {}\n", sticker.name, sticker.size[0], sticker.size[1], p.file_name().unwrap().to_string_lossy());
            files.push(p);
        }
    }
    sheet += &hardware_text(&asm);
    Ok(Some((files, sheet)))
}

fn hardware_text(asm: &Assembly) -> String {
    let mut t = String::new();
    if !asm.hardware.is_empty() {
        t += "  Hardware to buy:\n";
        for h in &asm.hardware {
            t += &format!("    {} x {}\n", h.qty, h.item);
        }
    }
    for n in &asm.notes {
        t += &format!("  Note: {n}\n");
    }
    t + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use mantis_core::mech::{CaseStyle, EnclosureSpec, Fabrication, Process};

    #[test]
    fn writes_stl_for_each_piece_and_dxf_for_flat_ones() {
        use mantis_core::board::{Layer, MountHole, ScrewHead};
        use mantis_core::geom::{Pt, mm};
        let mut b = mantis_core::blocks::demo_board(&mantis_core::Library::builtin()).unwrap();
        for (i, (x, y)) in [(3.5, 3.5), (30.5, 3.5), (3.5, 15.0), (30.5, 12.0)].iter().enumerate() {
            b.mount_holes.push(MountHole { name: format!("H{}", i + 1), pos: Pt::mm(*x, *y), thread: "M2.5".into(), head: ScrewHead::None, length: mm(6.0), side: Layer::Top });
        }
        b.enclosure = Some(EnclosureSpec {
            style: CaseStyle::Shell,
            wall: mm(2.0),
            floor: mm(2.0),
            lid: mm(3.0),
            clearance: mm(0.5),
            standoff: mm(4.0),
            headroom: mm(1.0),
            lid_head: ScrewHead::Pan,
            bottom: Fabrication { process: Process::Print3d, material: "PETG".into(), color: "black".into() },
            top: Fabrication { process: Process::LaserCut, material: "acrylic".into(), color: "clear".into() },
            window_inset: mm(1.5),
            auto_openings: true,
            openings: vec![],
            lid_holes: vec![], caps: vec![], parts: vec![],
            why: String::new(),
        });
        let asm = mech::build(&b).unwrap();
        let lid = asm.pieces.iter().find(|p| p.name == "Lid").unwrap();
        let bytes = stl(lid);
        let count = u32::from_le_bytes(bytes[80..84].try_into().unwrap()) as usize;
        assert_eq!(bytes.len(), 84 + count * 50);
        assert!(count > 100);
        let text = dxf(lid).unwrap();
        // The outline plus one clearance hole per screw.
        assert_eq!(text.matches("POLYLINE").count(), 5);
        assert!(text.ends_with("EOF\n"));
        assert!(dxf(&asm.pieces[0]).is_none());

        // A button cap is a piece like any other: it gets its own file and a line on the sheet.
        let sw = b.components.iter().find(|c| c.refdes.starts_with("SW")).unwrap().refdes.clone();
        let cap = mech::ButtonCap::sized_for(&b, &sw).unwrap();
        b.enclosure.as_mut().unwrap().caps.push(cap);
        let dir = std::env::temp_dir().join(format!("mantis-caps-{}", std::process::id()));
        let (files, sheet) = export(&b, &dir).unwrap().unwrap();
        let stl_file = files.iter().find(|f| f.file_name().unwrap().to_string_lossy().contains("Cap")).expect("a file for the cap");
        assert!(std::fs::metadata(stl_file).unwrap().len() > 84);
        assert!(sheet.contains(&format!("Cap {sw}")) && sheet.contains("3D print"), "{sheet}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
