//! Headless Mantis: build, route, check and export without the app.

use anyhow::{Result, bail};
use mantis_core::check::{self, Severity, TIERS};
use mantis_core::{Board, Library, blocks, route};
use mantis_fab::{ExportOptions, export_pcbway, pricing};
use mantis_core::geom::to_mm;
use mantis_render::{Camera, RenderOptions, ViewMode, build_scene, render};
use std::path::{Path, PathBuf};

fn usage() -> ! {
    eprintln!(
        "usage:\n  mantis-cli demo <board.mantis>          build and route the reference board\n  mantis-cli route <board.mantis>         autoroute\n  mantis-cli check <board.mantis>         run every verification tier\n  mantis-cli prices <board.mantis>        refresh part prices and stock from LCSC\n  mantis-cli render <board.mantis> <out.png> [--2d] [--yaw R] [--pitch R]\n                                          draw the board\n  mantis-cli export <board.mantis> <dir> [--boards N] [--force]\n                                          write the PCBWay order package"
    );
    std::process::exit(2)
}

fn print_report(board: &Board) -> usize {
    let report = check::run(board);
    for (tier, name, method) in TIERS {
        let worst = report.tier_worst(tier);
        let mark = match worst {
            Some(Severity::Error) => "FAIL",
            Some(Severity::Warning) => "warn",
            _ => "pass",
        };
        println!("[{mark}] {tier}. {name} ({method})");
        for d in report.tier(tier) {
            let tag = match (&d.waived, d.severity) {
                (Some(_), _) => "waived",
                (None, Severity::Error) => "error",
                (None, Severity::Warning) => "warning",
                (None, Severity::Info) => "info",
            };
            println!("       {tag}: {}", d.message);
        }
    }
    println!("{} errors, {} warnings", report.errors(), report.warnings());
    report.errors()
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(cmd), Some(path)) = (args.first(), args.get(1)) else { usage() };
    let path = Path::new(path);
    match cmd.as_str() {
        "demo" => {
            let lib = Library::builtin();
            let mut b = blocks::demo_board(&lib)?;
            let r = route::autoroute(&mut b);
            println!("{}", serde_json::to_string(&r)?);
            b.record("mantis", "autoroute", serde_json::to_value(&r)?);
            b.save(path)?;
            print_report(&b);
        }
        "route" => {
            let mut b = Board::load(path)?;
            let r = route::autoroute(&mut b);
            println!("{}", serde_json::to_string(&r)?);
            b.record("cli", "autoroute", serde_json::to_value(&r)?);
            b.save(path)?;
        }
        "check" => {
            if print_report(&Board::load(path)?) > 0 {
                std::process::exit(1);
            }
        }
        "prices" => {
            let mut b = Board::load(path)?;
            for r in pricing::refresh(&mut b) {
                println!("{} {:<24} {}", if r.ok { "ok  " } else { "FAIL" }, r.mpn, r.detail);
            }
            b.save(path)?;
        }
        "render" => {
            let Some(out) = args.get(2) else { usage() };
            let flat = args.iter().any(|a| a == "--2d");
            let b = Board::load(path)?;
            let (w, h) = (1400usize, 1000usize);
            let mode = if flat { ViewMode::Layout } else { ViewMode::Realistic };
            let scene = build_scene(&b, mode);
            let mut cam = Camera::fit(to_mm(b.outline.w) as f32, to_mm(b.outline.h) as f32, w as f32 / h as f32, flat);
            if let Some(i) = args.iter().position(|a| a == "--yaw") {
                cam.yaw = args[i + 1].parse()?;
            }
            if let Some(i) = args.iter().position(|a| a == "--pitch") {
                cam.pitch = args[i + 1].parse()?;
            }
            let start = std::time::Instant::now();
            let frame = render(&scene, &cam, w, h, &RenderOptions::default());
            println!("{} triangles, {:.1} ms", scene.tris.len(), start.elapsed().as_secs_f64() * 1000.0);
            frame.save_png(Path::new(out))?;
        }
        "export" => {
            let Some(dir) = args.get(2) else { usage() };
            let mut opts = ExportOptions::default();
            let mut i = 3;
            while i < args.len() {
                match args[i].as_str() {
                    "--force" => opts.force = true,
                    "--boards" => {
                        i += 1;
                        opts.boards = args.get(i).and_then(|v| v.parse().ok()).unwrap_or_else(|| usage());
                    }
                    other => bail!("unknown option {other}"),
                }
                i += 1;
            }
            let b = Board::load(path)?;
            let r = export_pcbway(&b, &PathBuf::from(dir), &opts)?;
            println!("{}", std::fs::read_to_string(&r.order_sheet)?);
            println!("wrote {}", r.gerber_zip.display());
            for f in &r.gerber_files {
                println!("  {f}");
            }
            println!("wrote {}\nwrote {}", r.bom.display(), r.centroid.display());
        }
        _ => usage(),
    }
    Ok(())
}
