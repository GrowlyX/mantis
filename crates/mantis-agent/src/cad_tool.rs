//! The one CAD tool.
//!
//! Every mechanical part is drawn by a program the agent writes. This tool
//! runs it, reports what the kernel measured, and returns pictures of the
//! result, so the agent works the way a person does at a CAD seat: model,
//! look, measure, fix.

use crate::session::Session;
use anyhow::{Context, Result, bail};
use base64::Engine;
use mantis_core::board::CadProgram;
use mantis_core::check::Severity;
use mantis_core::geom::to_mm;
use mantis_core::mech;
use mantis_render::CaseView;
use mantis_render::shots::{ShotOptions, VIEWS, shots};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const DESCRIPTION: &str = r###"Design every mechanical part of the product by writing a program: the enclosure, lids, button caps, knobs, brackets, light pipes, stands, feet, anything. There are no ready-made part generators. You model on a real CAD kernel (OpenCascade) with exact booleans, fillets, chamfers, shells, lofts, sweeps and revolves, and every part is exported as STL and STEP.

Actions
- run: replace the product's CAD program with `code` and build it. Send the whole program every time. It is kept only if it runs without error. Returns each part's size and volume, problems (parts sharing space with each other or with something on the board, a screw that holds nothing, a part in several pieces), the gravity test of the assembly, and rendered views. Look at the pictures and fix what is wrong before you answer the user.
- view: render pictures without changing anything. `views` chooses from iso, iso_back, below, top, bottom, front, back, left, right. `case` is closed, ghost (see-through) or hidden. `explode` pulls the parts apart. `look_at` names a part, a component or an off-board item to zoom in on.
- get: the current program, its parameters and its parts.
- set_params: change the values of parameters the program declared, without rewriting it.
- test: the gravity test in detail, body by body, six ways up.
- reference: the full source of the modelling API and a complete worked example. Read it before your first program.
- remove: delete the program and its parts.

The program is JavaScript. Lengths are millimetres, angles degrees. The origin is the board's front-left corner; x runs right, y back, z up. z = 0 is the board's top face and the board lies below it, down to z = -board.thickness. The program runs again whenever the board changes, so take positions and sizes from `board` and never type in a coordinate you read from it.

Reading the board
board.width, .length, .thickness, .radius; board.outline(grow) is its outline as a profile.
board.holes: [{name, x, y, thread, diameter}]. board.parts: [{ref, kind, part, x, y, width, length, height, side, rotation, min, max}] where kind is the reference prefix (SW, J, U ...) and min/max are opposite corners of its body. board.items: off-board items [{name, kind, x, y, width, length, height, gap, side, min, max}].
board.part(ref), board.hole(name), board.tallest("top" | "bottom", [refs to leave out]).
threads["M2.5"]: {d, clearance, pilot, tap, boardHole, socket: {d, h}, pan: {d, h}, countersunk: {d, h}}. pilot is the hole a screw cuts its own thread in (plastic), tap the drill for a cut thread (metal), clearance a hole it passes through freely.

Solids, each centred on the origin in x and y and sitting on z = 0
box(w, l, h), boxBetween([x,y,z], [x,y,z]), cylinder(d, h, topDiameter?), sphere(d), torus(d, tubeDiameter).
2D profiles in the xy plane, centred on the origin
circle(d), rect(w, l, cornerRadius), slot(length, d), ngon(sides, d), polygon([[x,y], ...]), path([x,y]).lineTo([x,y]).arcTo(mid, end).splineTo([points]).close().
profile.translate(x, y), .rotate(deg), .cut(hole, ...), .offset(d).
From profile to solid
extrude(profile, height, z = 0); revolve(profile, deg = 360) where the profile's x is distance from the z axis and its y is height; loft([[profile, z], ...], ruled); sweep(profile, [[x,y,z], ...], smooth).
Solid methods, each returning a new solid
.union(...), .cut(...), .intersect(...); .translate(x, y, z), .rotate(deg, axis, origin), .rotateX/Y/Z(deg), .mirror(normal, origin), .scale(f);
.fillet(radius, edges), .chamfer(distance, edges), .shell(wall, openFaces), .offset(distance, faces);
.edges(sel), .faces(sel), .bounds() -> {min, max, size, center}, .volume(), .centerOfMass(), .contains(x, y, z), .count().
Choosing edges: "|z" parallel to z; "#z" lying in a plane across z; ">z" and "<z" on the highest and lowest z; several in one string must all hold ("|z >x"). Or an object {parallel, across, max, min, x, y, z, inside: {min, max}, near: {point, r}, line, closed, minLength, maxLength}. Or a function (e) => ..., given e.start, e.end, e.mid, e.length, e.dir, e.line, e.closed. No selector means every edge.
Choosing faces: ">z" "<z" the flat face at the highest or lowest z; "+z" "-z" flat faces facing that way; "|z" faces standing parallel to z; "plane", "cylinder". Or {facing, kind, x, y, z, near, minArea, maxArea}. Or a function given f.center, f.normal, f.area, f.kind, f.radius.

What the program declares
part(name, solid, {material, process: "3d_print" | "laser_cut" | "cnc", color, heldBy: {to, with}, over: [names of board parts it may overlap], explode: millimetres it moves along z in an exploded view})
screw({thread, head: "socket" | "pan" | "countersunk", length, at: [x, y, z], dir: "down" | "up"}), where `at` is the point under the middle of the head.
hardware(item, quantity), note(text), interior([x,y,z], [x,y,z]) for the space loose wires must stay in, print(...).
param(name, default, {min, max, step, label}) returns a number the user can change later without you; use one for every dimension that is a design choice.

What holds things together, as the gravity test sees it
A screw holds only in a hole narrower than its thread (pilot or tap) at least 0.6 of its diameter deep, and then clamps whatever lies under its head. A part with no screw through it stays put only if other parts trap it, or you say what fixes it with heldBy (and it must touch that). A part resting in a hole wider than itself falls out.

Habits that avoid failed builds
Fillet and chamfer early, before cutting small features, and keep the size under half the thinnest wall beside the edge. Let a cutting solid pass 0.01 mm beyond the surface it cuts, never end exactly on it. Give moving and mating parts 0.2 to 0.3 mm of clearance for printing. Each part is one body: check .count() when unsure. When a build fails, the message says which step and why; change that step."###;

pub fn definition() -> Value {
    json!({
        "name": "cad",
        "description": DESCRIPTION,
        "input_schema": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["run", "view", "get", "set_params", "test", "reference", "remove"]},
                "code": {"type": "string", "description": "run: the whole CAD program"},
                "why": {"type": "string", "description": "run: one or two sentences on the design intent"},
                "params": {"type": "object", "description": "set_params (and optionally run): parameter values by name", "additionalProperties": {"type": "number"}},
                "views": {"type": "array", "items": {"type": "string", "enum": ["iso", "iso_back", "below", "top", "bottom", "front", "back", "left", "right"]}, "description": "run, view: which pictures to render. Default iso, iso_back and below"},
                "case": {"type": "string", "enum": ["closed", "ghost", "hidden"], "description": "run, view: how the parts are drawn. Default closed"},
                "explode": {"type": "boolean", "description": "run, view: pull the parts apart"},
                "look_at": {"type": "string", "description": "view: a part, component or off-board item to zoom in on"},
            },
            "required": ["action"],
            "additionalProperties": false,
        },
    })
}

fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// The parts and findings of the current program, as the agent needs to read them.
fn report(s: &mut Session) -> Value {
    let built = mantis_cad::built(&s.board);
    let asm = mech::build(&s.board);
    let parts: Vec<Value> = asm
        .iter()
        .flat_map(|a| a.pieces.iter())
        .map(|p| {
            let b = p.bounds();
            json!({
                "part": p.name, "size_mm": [r2(b[3] - b[0]), r2(b[4] - b[1]), r2(b[5] - b[2])], "from": [r2(b[0]), r2(b[1]), r2(b[2])], "to": [r2(b[3]), r2(b[4]), r2(b[5])],
                "volume_cm3": r2(p.volume_mm3() / 1000.0), "process": p.fab.process.label(), "material": p.fab.material, "color": p.fab.color,
            })
        })
        .collect();
    let problems: Vec<Value> = asm
        .iter()
        .flat_map(|a| a.problems.iter())
        .map(|p| json!({"severity": match p.severity { Severity::Error => "error", Severity::Warning => "warning", Severity::Info => "info" }, "about": p.subject, "message": p.message}))
        .collect();
    let gravity = s.gravity().map(|r| {
        let moving: Vec<Value> = r.bodies.iter().filter(|b| !b.finding.is_empty()).map(|b| json!({"body": b.name, "moves_with_it": b.with, "finding": b.finding})).collect();
        json!({"loose": r.loose().iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), "findings": moving, "bodies_tested": r.bodies.len().saturating_sub(1)})
    });
    json!({
        "parts": parts,
        "screws": built.as_ref().map(|b| b.screws.iter().map(|x| json!({"thread": x.thread, "head": x.head, "length_mm": x.length, "at": x.at, "dir": if x.down { "down" } else { "up" }})).collect::<Vec<_>>()),
        "hardware": asm.as_ref().map(|a| a.hardware.clone()),
        "params": built.as_ref().map(|b| b.params.iter().map(|p| json!({"name": p.name, "value": p.value, "default": p.default, "min": p.min, "max": p.max, "step": p.step})).collect::<Vec<_>>()),
        "printed": built.as_ref().map(|b| b.log.clone()),
        "notes": asm.as_ref().map(|a| a.notes.clone()),
        "problems": problems,
        "gravity_test": gravity,
        "build_seconds": built.as_ref().map(|b| r2(b.seconds as f64)),
    })
}

/// Where a named thing is, as a sphere to frame: a CAD part, a component or an off-board item.
fn find(s: &Session, name: &str) -> Option<([f32; 3], f32)> {
    let around = |b: [f64; 6]| {
        let c = [((b[0] + b[3]) / 2.0) as f32, ((b[1] + b[4]) / 2.0) as f32, ((b[2] + b[5]) / 2.0) as f32];
        (c, ((((b[3] - b[0]).powi(2) + (b[4] - b[1]).powi(2) + (b[5] - b[2]).powi(2)).sqrt() / 2.0) as f32 * 1.6).max(6.0))
    };
    if let Some(p) = mech::build(&s.board).and_then(|a| a.pieces.into_iter().find(|p| p.name.eq_ignore_ascii_case(name))) {
        return Some(around(p.bounds()));
    }
    let b = &s.board;
    let t = to_mm(b.stackup.thickness);
    if let Some(c) = b.comp(name) {
        let (part, fp) = (b.part_of(c)?, b.footprint_of(c)?);
        let r = c.xf().rect(&fp.body);
        let h = to_mm(part.body.size[2]);
        let (z0, z1) = if c.side == mantis_core::board::Layer::Top { (0.0, h) } else { (-t - h, -t) };
        return Some(around([to_mm(r.min.x), to_mm(r.min.y), z0, to_mm(r.max.x), to_mm(r.max.y), z1]));
    }
    let m = b.mechanicals.iter().find(|m| m.name.eq_ignore_ascii_case(name))?;
    let (r, (z0, z1)) = (m.rect(), m.span(b.stackup.thickness));
    Some(around([to_mm(r.min.x), to_mm(r.min.y), z0, to_mm(r.max.x), to_mm(r.max.y), z1]))
}

/// Pictures as content blocks: a caption, then the image.
fn pictures(s: &Session, input: &Value, default: &[&str]) -> Result<Vec<Value>> {
    let views: Vec<String> = match input.get("views").and_then(Value::as_array) {
        Some(v) if !v.is_empty() => v.iter().filter_map(Value::as_str).filter(|n| VIEWS.iter().any(|x| x.0 == *n)).map(String::from).collect(),
        _ => default.iter().map(|v| v.to_string()).collect(),
    };
    let case = match input.get("case").and_then(Value::as_str) {
        Some("ghost") => CaseView::Ghost,
        Some("hidden") => CaseView::Hidden,
        _ => CaseView::Closed,
    };
    let focus = match input.get("look_at").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()) {
        Some(name) => Some(find(s, name).with_context(|| format!("nothing is called `{name}`; look_at takes a part, a component or an off-board item"))?),
        None => None,
    };
    let explode = input.get("explode").and_then(Value::as_bool).unwrap_or(false);
    let mut models = mantis_fab::models::ModelStore::new();
    mantis_fab::models::load_for_board(&s.board, &mut models, false);
    let mut blocks = Vec::new();
    for shot in shots(&s.board, &models, &views, &ShotOptions { case, explode, focus, ..Default::default() }) {
        let how = [if case == CaseView::Ghost { " with the parts see-through" } else if case == CaseView::Hidden { " with the parts hidden" } else { "" }, if explode { ", pulled apart" } else { "" }].concat();
        blocks.push(json!({"type": "text", "text": format!("View `{}`{how}:", shot.view)}));
        blocks.push(json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": base64::engine::general_purpose::STANDARD.encode(&shot.png)}}));
    }
    Ok(blocks)
}

/// A result the model reads as text followed by pictures. `summary` is the one line the app shows.
fn with_pictures(text: Value, summary: String, pictures: Vec<Value>) -> Value {
    let mut content = vec![json!({"type": "text", "text": text.to_string()})];
    content.extend(pictures);
    json!({"summary": summary, "result": text, "$content": content})
}

fn summary_of(report: &Value) -> String {
    let parts = report["parts"].as_array().map_or(0, |a| a.len());
    let problems = report["problems"].as_array().map_or(0, |a| a.iter().filter(|p| p["severity"] != "info").count());
    let loose = report["gravity_test"]["loose"].as_array().map_or(0, |a| a.len());
    format!("{parts} part{} · {problems} problem{} · {}", if parts == 1 { "" } else { "s" }, if problems == 1 { "" } else { "s" }, if loose == 0 { "holds together".to_string() } else { format!("{loose} loose") })
}

pub fn run(s: &mut Session, input: &Value) -> Result<Value> {
    let params: Option<BTreeMap<String, f64>> = input.get("params").and_then(Value::as_object).map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_f64()?))).collect());
    match input.get("action").and_then(Value::as_str).unwrap_or("") {
        "run" => {
            let code = input.get("code").and_then(Value::as_str).filter(|c| !c.trim().is_empty()).context("`run` needs `code`: the whole CAD program")?.to_string();
            let program = CadProgram { code, params: params.unwrap_or_else(|| s.board.cad.as_ref().map(|c| c.params.clone()).unwrap_or_default()), why: input.get("why").and_then(Value::as_str).unwrap_or("").to_string() };
            // Build before saving: a program that fails leaves the product as it was.
            let trial = mantis_cad::build(&mantis_cad::Request { code: program.code.clone(), params: program.params.clone(), context: mantis_cad::context(&s.board), part: None });
            if let Some(e) = &trial.error {
                return Ok(json!({"saved": false, "summary": format!("failed{}", e.line.map(|l| format!(" at line {l}")).unwrap_or_default()), "error": e.message, "line": e.line, "printed": trial.log, "note": "The program was not saved; the product is unchanged. Fix the step named in the error and run the whole program again."}));
            }
            if trial.parts.is_empty() {
                bail!("the program ran but declared no parts; call part(name, solid, options) for each one");
            }
            let replaced = s.board.enclosure.is_some();
            s.edit(|b, _| {
                b.record("claude", "cad", json!({"action": "run", "parts": trial.parts.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), "why": program.why}));
                b.cad = Some(program.clone());
                // The program is now the whole mechanical design; a case from the old generator would be a second one.
                b.enclosure = None;
                Ok(())
            })?;
            let mut report = report(s);
            report["saved"] = json!(true);
            if replaced {
                report["replaced"] = json!("The case made by the older generator has been removed; this program is now the whole mechanical design.");
            }
            report["checks"] = json!({"errors": s.report().errors(), "warnings": s.report().warnings()});
            let summary = summary_of(&report);
            Ok(with_pictures(report, summary, pictures(s, input, &["iso", "iso_back", "below"])?))
        }
        "view" => {
            let blocks = pictures(s, input, &["iso"])?;
            if blocks.is_empty() {
                bail!("no known view was asked for; choose from {}", VIEWS.map(|v| v.0).join(", "));
            }
            let n = blocks.len() / 2;
            Ok(with_pictures(json!({"views": n}), format!("{n} view{}", if n == 1 { "" } else { "s" }), blocks))
        }
        "get" => {
            let mut out = report(s);
            match &s.board.cad {
                Some(c) => {
                    out["code"] = json!(c.code);
                    out["why"] = json!(c.why);
                }
                None if s.board.enclosure.is_some() => {
                    out["note"] = json!("There is no CAD program. The parts listed come from an older case generator and cannot be edited. To change the case, write a program that draws it; running one replaces these parts.");
                    out["older_case_settings"] = serde_json::to_value(&s.board.enclosure).unwrap_or(Value::Null);
                }
                None => out["note"] = json!("There is no CAD program yet. Read `reference`, then `run` one."),
            }
            out["summary"] = json!(summary_of(&out));
            Ok(out)
        }
        "set_params" => {
            let values = params.filter(|p| !p.is_empty()).context("`set_params` needs `params`: values by name")?;
            let Some(current) = s.board.cad.clone() else { bail!("there is no CAD program to set parameters on") };
            let known: Vec<String> = mantis_cad::built(&s.board).map(|b| b.params.iter().map(|p| p.name.clone()).collect()).unwrap_or_default();
            if let Some(bad) = values.keys().find(|k| !known.contains(k)) {
                bail!("the program has no parameter `{bad}`. It declares: {}", known.join(", "));
            }
            let mut program = current;
            program.params.extend(values.clone());
            let trial = mantis_cad::build(&mantis_cad::Request { code: program.code.clone(), params: program.params.clone(), context: mantis_cad::context(&s.board), part: None });
            if let Some(e) = &trial.error {
                return Ok(json!({"saved": false, "summary": "failed", "error": e.message, "line": e.line, "note": "With these values the program fails, so they were not kept."}));
            }
            s.edit(|b, _| {
                b.record("claude", "cad", json!({"action": "set_params", "params": values}));
                b.cad = Some(program.clone());
                Ok(())
            })?;
            let mut report = report(s);
            report["saved"] = json!(true);
            let summary = summary_of(&report);
            Ok(with_pictures(report, summary, pictures(s, input, &["iso"])?))
        }
        "test" => {
            let mut out = crate::tools::gravity_summary(s);
            out["summary"] = json!(match out["loose"].as_array() {
                Some(l) if l.is_empty() => "holds together".to_string(),
                Some(l) => format!("{} loose", l.len()),
                None => "nothing to test".to_string(),
            });
            Ok(out)
        }
        "reference" => Ok(json!({
            "summary": "API and example",
            "api_source": mantis_cad::PRELUDE,
            "example": mantis_cad::EXAMPLE,
            "how_to_read": "api_source is the whole modelling API: every function you can call, with comments. example is a complete program that builds a screwed case with captive button caps for whatever board it is run on; it is tested and can be adapted.",
        })),
        "remove" => {
            if s.board.cad.is_none() {
                bail!("there is no CAD program to remove");
            }
            s.edit(|b, _| {
                b.cad = None;
                b.record("claude", "cad", json!({"action": "remove"}));
                Ok(())
            })?;
            Ok(json!({"summary": "removed", "removed": true}))
        }
        other => bail!("unknown action `{other}`; use run, view, get, set_params, test, reference or remove"),
    }
}
