//! Headless Mantis: build, route, check and export without the app.

use anyhow::{Result, bail};
use mantis_core::check::{self, Severity, TIERS};
use mantis_core::{Board, Library, blocks, route};
use mantis_fab::{ExportOptions, export_pcbway, pricing};
use mantis_agent::{Agent, AgentEvent, ModelChoice, Session};
use mantis_core::geom::to_mm;
use std::sync::{Arc, Mutex};
use mantis_render::{Camera, CaseView, RenderOptions, SceneOptions, ViewMode, build_scene, render};
use std::path::{Path, PathBuf};

fn usage() -> ! {
    eprintln!(
        "usage:\n  mantis-cli demo <board.mantis>          build and route the reference board\n  mantis-cli new <board.mantis> [w] [h]   start an empty board, size in mm\n  mantis-cli part <LCSC code>             import a part and print its pins and pads\n  mantis-cli add <board.mantis> <LCSC code> <x> <y> [rot]\n                                          place a part\n  mantis-cli tool <board.mantis> <tool> <json>\n                                          run one agent tool by hand\n  mantis-cli route <board.mantis>         autoroute\n  mantis-cli check <board.mantis>         run every verification tier\n  mantis-cli upgrade <board.mantis>       attach 3D models and datasheets to parts that lack them\n  mantis-cli prices <board.mantis>        refresh part prices and stock from LCSC\n  mantis-cli chat <board.mantis> <message>    one turn with the design agent\n  mantis-cli render <board.mantis> <out.png> [--2d] [--yaw R] [--pitch R]\n                                          draw the board\n  mantis-cli export <board.mantis> <dir> [--boards N] [--force]\n                                          write the PCBWay order package"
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
        "new" => {
            let (w, h) = (args.get(2).and_then(|v| v.parse().ok()).unwrap_or(40.0), args.get(3).and_then(|v| v.parse().ok()).unwrap_or(40.0));
            Board::new("Untitled board", w, h).save(path)?;
            println!("created {} ({w} x {h} mm)", path.display());
        }
        "part" => {
            // `path` is the LCSC code here.
            let got = pricing::import_part(&args[1])?;
            let (p, f) = (&got.part, &got.footprint);
            println!("{} {} | {} | {} | {}", p.prefix, p.mpn, p.manufacturer, p.package, p.description);
            println!("body {:.2} x {:.2} mm, {} pads, mount {:?}", to_mm(f.body.w()), to_mm(f.body.h()), f.pads.len(), p.mount);
            for pin in &p.pins {
                let pad = f.pads.iter().find(|x| x.name == pin.pad).unwrap();
                println!("  {:<6} {:<12} {:?} at {:.3},{:.3} size {:.3}x{:.3} {:?}{}", pin.pad, pin.name, pin.kind, to_mm(pad.pos.x), to_mm(pad.pos.y), to_mm(pad.size[0]), to_mm(pad.size[1]), pad.kind, pad.drill.map(|d| format!(" drill {:.2}x{:.2}", to_mm(d[0]), to_mm(d[1]))).unwrap_or_default());
            }
            for o in &p.offers {
                println!("  {} {} stock {} {:?}", o.distributor, o.sku, o.stock, o.breaks);
            }
            println!("  attrs {:?}", p.attrs);
            println!("  height {:.2} mm, model {:?}", to_mm(p.body.size[2]), p.model);
            println!("  datasheet {:?}", p.datasheet);
            println!("  specs {:?}", p.specs);
            for n in &got.notes {
                println!("  note: {n}");
            }
        }
        "add" => {
            let (Some(code), Some(x), Some(y)) = (args.get(2), args.get(3).and_then(|v| v.parse::<f64>().ok()), args.get(4).and_then(|v| v.parse::<f64>().ok())) else { usage() };
            let rot = args.get(5).and_then(|v| v.parse().ok()).unwrap_or(0);
            let got = pricing::import_part(code)?;
            let mut b = Board::load(path)?;
            let mut lib = Library::builtin();
            let mpn = got.part.mpn.clone();
            lib.footprints.insert(got.footprint.name.clone(), got.footprint);
            lib.parts.insert(mpn.clone(), got.part);
            let r = b.add_component(&lib, &mpn, mantis_core::geom::Pt::mm(x, y), rot, &[], None, "added from the command line")?;
            b.save(path)?;
            println!("{r} {mpn} {:?}", got.notes);
        }
        "tool" => {
            // Run one agent tool by hand: mantis-cli tool <board> <name> '<json input>'
            let (Some(name), Some(input)) = (args.get(2), args.get(3)) else { usage() };
            let input: serde_json::Value = serde_json::from_str(input)?;
            let session = Arc::new(Mutex::new(Session::new(Board::load(path)?, Some(path.to_path_buf()))));
            // Parts already on the board are known without a fetch.
            {
                let mut s = session.lock().unwrap();
                let (parts, fps) = (s.board.parts.clone(), s.board.footprints.clone());
                s.lib.parts.extend(parts);
                s.lib.footprints.extend(fps);
            }
            if let Some(key) = mantis_agent::tools::part_argument(name, &input) {
                mantis_agent::tools::ensure_part(&session, key)?;
            }
            let out = if name == "read_datasheet" { mantis_agent::tools::read_datasheet(&session, &input)? } else { mantis_agent::tools::call(&mut session.lock().unwrap(), name, &input)? };
            println!("{}", serde_json::to_string_pretty(&out)?);
            session.lock().unwrap().save()?;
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
        "upgrade" => {
            let mut b = Board::load(path)?;
            let parts = pricing::upgrade_parts(&b);
            for p in &parts {
                println!("{:<28} model {} height {:.2} mm datasheet {}", p.mpn, p.model.is_some(), to_mm(p.body.size[2]), p.datasheet.is_some());
            }
            for p in parts {
                b.parts.insert(p.mpn.clone(), p);
            }
            b.save(path)?;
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
            let big = args.iter().any(|a| a == "--retina");
            let (w, h) = if big { (2720usize, 1784usize) } else { (1400usize, 1000usize) };
            let mode = if flat { ViewMode::Layout } else { ViewMode::Realistic };
            let mut models = mantis_fab::models::ModelStore::new();
            mantis_fab::models::load_for_board(&b, &mut models, true);
            let case = if args.iter().any(|a| a == "--ghost") { CaseView::Ghost } else if args.iter().any(|a| a == "--no-case") { CaseView::Hidden } else { CaseView::Closed };
            let explode = if args.iter().any(|a| a == "--explode") { 14.0 } else { 0.0 };
            let scene = build_scene(&b, &SceneOptions { mode, case, explode, wires: true, ..Default::default() }, &models);
            let mut cam = Camera::fit(to_mm(b.outline.w) as f32, to_mm(b.outline.h) as f32, w as f32 / h as f32, flat);
            if let Some(i) = args.iter().position(|a| a == "--yaw") {
                cam.yaw = args[i + 1].parse()?;
            }
            if let Some(i) = args.iter().position(|a| a == "--pitch") {
                cam.pitch = args[i + 1].parse()?;
            }
            if let Some(i) = args.iter().position(|a| a == "--look") {
                // --look x,y,dist: aim at a point on the board from a set distance.
                let v: Vec<f32> = args[i + 1].split(',').filter_map(|x| x.parse().ok()).collect();
                if v.len() == 3 {
                    cam.target = [v[0], v[1], cam.target[2]];
                    cam.dist = v[2];
                }
            }
            let cpu = args.iter().any(|a| a == "--cpu");
            let frame = match (cpu, mantis_render::gpu::GpuRenderer::new()) {
                (false, Some(mut gpu)) => {
                    let upload = std::time::Instant::now();
                    gpu.set_scene(&scene);
                    let uploaded = upload.elapsed().as_secs_f64() * 1000.0;
                    let _ = gpu.render(&cam, w, h, &RenderOptions::default());
                    let start = std::time::Instant::now();
                    let frame = gpu.render(&cam, w, h, &RenderOptions::default());
                    println!("{} triangles, GPU: upload {uploaded:.1} ms, frame {:.1} ms", scene.tris.len(), start.elapsed().as_secs_f64() * 1000.0);
                    frame
                }
                _ => {
                    let start = std::time::Instant::now();
                    let frame = render(&scene, &cam, w, h, &RenderOptions::default());
                    println!("{} triangles, CPU: {:.1} ms", scene.tris.len(), start.elapsed().as_secs_f64() * 1000.0);
                    frame
                }
            };
            frame.save_png(Path::new(out))?;
        }
        "chat" => {
            let Some(prompt) = args.get(2) else { usage() };
            let Some(key) = mantis_agent::anthropic_key() else { bail!("set ANTHROPIC_API_KEY to chat") };
            let session = Arc::new(Mutex::new(Session::new(Board::load(path)?, Some(path.to_path_buf()))));
            let mut agent = Agent::new(ModelChoice::default(), key);
            let result = agent.run_turn(
                prompt,
                &session,
                Arc::new(|e| match e {
                    AgentEvent::Text(t) => println!("{t}"),
                    AgentEvent::ToolStart { name } => println!("  > {name}"),
                    AgentEvent::ToolDone { name, ok, summary } => println!("  {} {name} {summary}", if ok { "ok" } else { "FAILED" }),
                    AgentEvent::Error(e) => println!("error: {e}"),
                    AgentEvent::BoardChanged | AgentEvent::Done => {}
                }),
            );
            session.lock().unwrap().save()?;
            result?;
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
