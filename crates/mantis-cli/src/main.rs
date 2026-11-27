//! Headless Mantis: build, route, check and export without the app.

use anyhow::{Result, bail};
use mantis_core::check::{Severity, TIERS};
use mantis_core::{Board, Library, blocks, route};
use mantis_fab::{ExportOptions, export_pcbway, pricing};
use mantis_agent::{Agent, AgentEvent, ModelChoice, Session};
use mantis_core::geom::to_mm;
use std::sync::{Arc, Mutex};
use mantis_render::{Camera, CaseView, RenderOptions, SceneOptions, ViewMode, build_scene, render};
use std::path::{Path, PathBuf};

fn usage() -> ! {
    eprintln!(
        "usage:\n  mantis-cli demo <board.mantis>          build and route the reference board\n  mantis-cli new <board.mantis> [w] [h]   start an empty board, size in mm\n  mantis-cli part <LCSC code>             import a part and print its pins and pads\n  mantis-cli add <board.mantis> <LCSC code> <x> <y> [rot]\n                                          place a part\n  mantis-cli tool <board.mantis> <tool> <json>\n                                          run one agent tool by hand\n  mantis-cli pull <board.mantis> <wire> <x,y,z>\n                                          drag a wire toward a point, as the app does\n  mantis-cli cad <board.mantis> <program.js> [--views dir]\n                                          run a CAD program and save pictures of the result\n  mantis-cli gravity <board.mantis>       turn the product each way up and list what comes loose\n  mantis-cli route <board.mantis>         autoroute\n  mantis-cli check <board.mantis>         run every verification tier\n  mantis-cli upgrade <board.mantis>       attach 3D models and datasheets to parts that lack them\n  mantis-cli prices <board.mantis>        refresh part prices and stock from LCSC\n  mantis-cli chat <board.mantis> <message>    one turn with the design agent\n  mantis-cli render <board.mantis> <out.png> [--2d] [--yaw R] [--pitch R]\n                                          draw the board\n  mantis-cli export <board.mantis> <dir> [--boards N] [--force]\n                                          write the PCBWay order package"
    );
    std::process::exit(2)
}

fn print_report(board: &Board) -> usize {
    let report = mantis_sim::check(board).0;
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

/// Print a tool result without its pictures, which are saved to `views` when that is given.
fn show(out: &serde_json::Value, views: Option<&Path>) -> Result<()> {
    let mut text = out.clone();
    if let Some(blocks) = text.as_object_mut().and_then(|o| o.remove("$content")) {
        let mut label = String::new();
        for b in blocks.as_array().into_iter().flatten() {
            if b["type"] == "text" {
                label = b["text"].as_str().unwrap_or("").to_string();
                println!("{}", label.chars().take(1500).collect::<String>());
            } else if let (Some(dir), Some(data)) = (views, b["source"]["data"].as_str()) {
                use base64::Engine;
                std::fs::create_dir_all(dir)?;
                let name = label.split('`').nth(1).unwrap_or(if b["type"] == "document" { "pages" } else { "view" });
                let ext = if b["type"] == "document" { "pdf" } else { "png" };
                std::fs::write(dir.join(format!("{name}.{ext}")), base64::engine::general_purpose::STANDARD.decode(data)?)?;
            } else if b["type"] == "text" || b["type"] == "document" {
                println!("{}", b["title"].as_str().unwrap_or(""));
            }
        }
    }
    println!("{}", serde_json::to_string_pretty(&text)?);
    Ok(())
}

fn main() -> Result<()> {
    // A CAD program runs in a child copy of this executable, which is this call.
    mantis_cad::run_worker_if_asked();
    mantis_cad::install();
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
            let out = match name.as_str() {
                "read_datasheet" => mantis_agent::tools::read_datasheet(&session, &input)?,
                "read_url" => mantis_agent::web::read_url(&input)?,
                "web_search" => mantis_agent::web::search(&input, mantis_agent::anthropic_key().as_deref(), mantis_agent::ModelChoice::default().label())?,
                _ => mantis_agent::tools::call(&mut session.lock().unwrap(), name, &input)?,
            };
            show(&out, args.iter().position(|a| a == "--views").and_then(|i| args.get(i + 1)).map(Path::new))?;
            session.lock().unwrap().save()?;
        }
        "cad" => {
            // Run a CAD program from a file as the agent would: mantis-cli cad <board> <program.js> [--views dir]
            let Some(file) = args.get(2) else { usage() };
            let mut session = Session::new(Board::load(path)?, Some(path.to_path_buf()));
            let out = mantis_agent::tools::call(&mut session, "cad", &serde_json::json!({"action": "run", "code": std::fs::read_to_string(file)?, "views": ["iso", "iso_back", "below", "top"]}))?;
            show(&out, args.iter().position(|a| a == "--views").and_then(|i| args.get(i + 1)).map(Path::new))?;
            session.save()?;
        }
        "pull" => {
            // Drag a wire's middle toward a point, frame by frame, then keep the result as a drag would.
            let (Some(name), Some(target)) = (args.get(2), args.get(3)) else { usage() };
            let v: Vec<f64> = target.split(',').filter_map(|x| x.parse().ok()).collect();
            let mut b = Board::load(path)?;
            let cavity = mantis_core::mech::build(&b).and_then(|a| a.cavity);
            let wi = b.wires.iter().position(|w| &w.name == name).ok_or_else(|| anyhow::anyhow!("no wire {name}"))?;
            let mut rope = mantis_core::wires::rope(&b, cavity, &b.wires[wi]).ok_or_else(|| anyhow::anyhow!("wire has no shape"))?;
            let (mid, before) = (rope.pts.len() / 2, rope.length());
            let goal = mantis_core::wires::reachable(&b, cavity, [v[0], v[1], v[2]], rope.radius);
            let mut worst = 0.0f64;
            for _ in 0..600 {
                let was = rope.pts.clone();
                rope.pull(mid, goal);
                rope.step();
                worst = worst.max(rope.pts.iter().zip(&was).map(|(a, b)| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()).fold(0.0, f64::max));
            }
            let end = rope.pts[mid];
            println!("length {before:.1} mm before, {:.1} mm after; held point asked for {goal:.1?}, reached {end:.1?}; largest move in one step {worst:.2} mm", rope.length());
            let holds = rope.holds();
            let w = &mut b.wires[wi];
            w.length_mm = Some(rope.length());
            w.hold_at = holds.iter().map(|h| h.0).collect();
            w.waypoints = holds.iter().map(|h| h.1).collect();
            w.shape = rope.pts.clone();
            b.save(path)?;
        }
        "gravity" => {
            // Turn the product each way up and report what does not stay put.
            let b = Board::load(path)?;
            let r = mantis_sim::gravity_test(&b);
            println!("{:<30} {:<12} {}", "", "", mantis_sim::WAYS.map(|w| format!("{:>12}", w.0)).join(""));
            for body in &r.bodies {
                let name = if body.with.is_empty() { body.name.clone() } else { format!("{} (+ {})", body.name, body.with) };
                println!("{:<30.30} {:<12} {}", name, if body.anchor { "held still".to_string() } else { format!("{:?}", body.verdict) }, body.moved.map(|d| format!("{d:>9.1} mm")).join(""));
            }
            for body in r.bodies.iter().filter(|b| !b.finding.is_empty()) {
                println!("- {}", body.finding);
            }
            for n in &r.notes {
                println!("note: {n}");
            }
            println!("{} bodies, {} loose, computed in {:.2} s", r.bodies.len(), r.loose().len(), r.seconds);
            // --frame out.png [--way N] [--at seconds]: draw one instant of the replay.
            if let Some(i) = args.iter().position(|a| a == "--frame") {
                let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).and_then(|v| v.parse::<f32>().ok());
                let run = value("--way").map(|v| v as usize).unwrap_or_else(|| r.worst_run()).min(5);
                let mut models = mantis_fab::models::ModelStore::new();
                mantis_fab::models::load_for_board(&b, &mut models, true);
                let replay = mantis_render::replay::Replay::new(&b, &models, &r, r.moves_inside());
                let (w, h) = (1400usize, 1000usize);
                let moment = r.runs[run].at(value("--at").unwrap_or(60.0));
                let scene = replay.frame(&r, run, &moment, [38, 40, 46]);
                let cam = replay.camera(&r, run, Camera::fit(to_mm(b.outline.w) as f32, to_mm(b.outline.h) as f32, w as f32 / h as f32, false), w as f32 / h as f32);
                let frame = match mantis_render::gpu::GpuRenderer::new() {
                    Some(mut gpu) => {
                        gpu.set_scene(&scene);
                        gpu.render(&cam, w, h, &RenderOptions::default())
                    }
                    None => render(&scene, &cam, w, h, &RenderOptions::default()),
                };
                frame.save_png(Path::new(&args[i + 1]))?;
                println!("drew {} at frame {} of {}", mantis_sim::WAYS[run].0, moment.frame, r.runs[run].frames.len() - 1);
            }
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
                    AgentEvent::Text(t) => {
                        print!("{t}");
                        let _ = std::io::Write::flush(&mut std::io::stdout());
                    }
                    // The model's reasoning goes to the other stream, so the reply can be piped on its own.
                    AgentEvent::Thinking(t) => eprint!("{t}"),
                    AgentEvent::ToolInput { .. } => {}
                    AgentEvent::ToolStart { name, .. } => println!("\n  > {name}"),
                    AgentEvent::ToolDone { name, ok, summary, .. } => println!("  {} {name} {summary}", if ok { "ok" } else { "FAILED" }),
                    AgentEvent::Error(e) => println!("error: {e}"),
                    AgentEvent::Compacting => println!("  (summarizing the conversation)"),
                    AgentEvent::Compacted { .. } | AgentEvent::Steered(_) | AgentEvent::BoardChanged | AgentEvent::Done => {}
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
