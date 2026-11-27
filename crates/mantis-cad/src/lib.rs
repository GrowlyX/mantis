//! Programmatic CAD.
//!
//! The mechanical parts of a product are drawn by a program: JavaScript,
//! written against the modelling API in `prelude.js`, run on the OpenCascade
//! kernel. The program reads the board (its outline, holes, parts and
//! off-board items), so what it draws follows the board when the board changes.
//!
//! Running a program gives a [`Built`]: every part as triangles, with its
//! volume and STEP file, plus what the kernel could measure about how the
//! parts go together: which share space, and what each screw holds.

pub mod design;
mod kernel;
mod worker;

use kernel::Kernel;
use mantis_core::board::{Board, Layer, ScrewHead, screw_spec};
use mantis_core::check::Severity;
use mantis_core::geom::to_mm;
use mantis_core::mech::{self, Assembly, Fabrication, Fastener, Hardware, Member, Piece, Problem, Process, SolidData, Source};
use rquickjs::{CatchResultExt, Context, Function, Runtime};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use worker::{run_worker_if_asked, use_worker};

/// The modelling API, as source. It is also the reference the agent reads.
pub const PRELUDE: &str = include_str!("prelude.js");
/// A complete, working program: a screwed case with a button cap. Tests run it.
pub const EXAMPLE: &str = include_str!("example.js");
/// React, its static renderer and a JSX compiler, which stickers are drawn with. Built by
/// `scripts/make-sticker-runtime.sh`; loaded only for programs that make stickers.
const STICKERS: &str = include_str!("stickers.js");
/// The Tabler icon set, as the nodes each icon is drawn with.
const ICONS_OUTLINE: &str = include_str!("../assets/icons-outline.json");
const ICONS_FILLED: &str = include_str!("../assets/icons-filled.json");

/// Longest a program may run.
const LIMIT: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Request {
    pub code: String,
    pub params: BTreeMap<String, f64>,
    /// What the program can read: the board, thread sizes, and the solids it must not run into.
    pub context: Value,
    /// A part of the design to build instead of a program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<design::PartJob>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Part {
    pub name: String,
    pub material: String,
    pub process: String,
    pub color: String,
    pub explode: Option<f32>,
    /// What it is fixed to, and with what, when its shape alone does not hold it.
    pub held: Option<(String, String)>,
    pub tris: Vec<[[f32; 3]; 3]>,
    pub coarse: Vec<[[f32; 3]; 3]>,
    pub volume: f64,
    pub bounds: [f64; 6],
    /// How many separate bodies it is. More than one is usually a mistake.
    pub bodies: usize,
    pub step: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Screw {
    pub thread: String,
    pub head: String,
    pub length: f64,
    /// The point under the middle of the head.
    pub at: [f64; 3],
    pub down: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Param {
    pub name: String,
    pub value: f64,
    pub default: f64,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub step: Option<f64>,
    pub unit: String,
    pub label: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Overlap {
    pub a: String,
    pub b: String,
    pub volume: f64,
}

/// A screw and a part it acts on.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Join {
    pub screw: usize,
    pub part: usize,
    /// True when its thread holds in the part; false when its head clamps the part.
    pub threaded: bool,
}

/// A label the program sticks to a part: what it shows, and how it is laid. See `sticker` in the prelude.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct StickerOut {
    pub name: String,
    /// The part it is stuck to.
    pub on: String,
    pub origin: [f64; 3],
    pub facing: [f64; 3],
    pub right: [f64; 3],
    pub up: [f64; 3],
    pub size: [f64; 2],
    pub svg: String,
    pub material: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ScriptError {
    pub message: String,
    pub line: Option<u32>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Built {
    pub parts: Vec<Part>,
    pub screws: Vec<Screw>,
    pub hardware: Vec<(String, usize)>,
    pub notes: Vec<String>,
    pub log: Vec<String>,
    pub params: Vec<Param>,
    pub interior: Option<[f64; 6]>,
    pub overlaps: Vec<Overlap>,
    pub joins: Vec<Join>,
    pub error: Option<ScriptError>,
    pub seconds: f32,
    #[serde(default)]
    pub stickers: Vec<StickerOut>,
    /// The design part that was asked for, built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<design::PartBuilt>,
}

// What a program can read -----------------------------------------------------------

fn r4(v: f64) -> f64 {
    (v * 1e4).round() / 1e4
}

/// Everything about the board that a program may use, as JSON. Heights are measured
/// from the board's top face, which is z = 0; the board itself lies below it.
pub fn context(board: &Board) -> Value {
    let mm = |v| r4(to_mm(v));
    let t = mm(board.stackup.thickness);
    let mut obstacles = Vec::new();
    let parts: Vec<Value> = board
        .components
        .iter()
        .filter_map(|c| {
            let (part, fp) = (board.part_of(c)?, board.footprint_of(c)?);
            let b = c.xf().rect(&fp.body);
            let (h, top) = (mm(part.body.size[2]), c.side == Layer::Top);
            let (z0, z1) = if top { (0.0, h) } else { (-t - h, -t) };
            obstacles.push(json!({"name": c.refdes, "min": [mm(b.min.x), mm(b.min.y), z0], "max": [mm(b.max.x), mm(b.max.y), z1]}));
            Some(json!({
                "ref": c.refdes, "part": c.mpn, "kind": part.prefix, "x": r4((mm(b.min.x) + mm(b.max.x)) / 2.0), "y": r4((mm(b.min.y) + mm(b.max.y)) / 2.0),
                "width": r4(mm(b.max.x) - mm(b.min.x)), "length": r4(mm(b.max.y) - mm(b.min.y)), "height": h, "side": if top { "top" } else { "bottom" }, "rotation": c.rot,
                "min": [mm(b.min.x), mm(b.min.y), z0], "max": [mm(b.max.x), mm(b.max.y), z1],
            }))
        })
        .collect();
    let items: Vec<Value> = board
        .mechanicals
        .iter()
        .map(|m| {
            let r = m.rect();
            let (z0, z1) = m.span(board.stackup.thickness);
            obstacles.push(json!({"name": m.name, "min": [mm(r.min.x), mm(r.min.y), r4(z0)], "max": [mm(r.max.x), mm(r.max.y), r4(z1)]}));
            json!({
                "name": m.name, "kind": format!("{:?}", m.kind).to_lowercase(), "x": mm(m.pos.x), "y": mm(m.pos.y), "width": r4(mm(r.max.x) - mm(r.min.x)), "length": r4(mm(r.max.y) - mm(r.min.y)),
                "height": mm(m.size[2]), "gap": mm(m.gap), "side": if m.side == Layer::Top { "top" } else { "bottom" }, "min": [mm(r.min.x), mm(r.min.y), r4(z0)], "max": [mm(r.max.x), mm(r.max.y), r4(z1)],
            })
        })
        .collect();
    let holes: Vec<Value> = board.mount_holes.iter().filter_map(|h| Some(json!({"name": h.name, "x": mm(h.pos.x), "y": mm(h.pos.y), "thread": h.thread, "diameter": mm(h.spec()?.hole)}))).collect();
    let mut threads = serde_json::Map::new();
    for name in ["M1.6", "M2", "M2.5", "M3", "M4", "M5", "M6"] {
        let head = |h| screw_spec(name, h).map(|s| json!({"d": mm(s.head_dia), "h": mm(s.head_height)}));
        let Some(s) = screw_spec(name, ScrewHead::Socket) else { continue };
        let d = mm(s.thread);
        threads.insert(
            name.into(),
            json!({
                "d": d, "clearance": r4(d + 0.4), "boardHole": mm(s.hole), "pilot": r4(d * 0.85), "tap": mech::tap_drill(d),
                "socket": head(ScrewHead::Socket), "pan": head(ScrewHead::Pan), "countersunk": head(ScrewHead::Countersunk),
            }),
        );
    }
    json!({
        "board": {"name": board.name, "width": mm(board.outline.w), "length": mm(board.outline.h), "thickness": t, "radius": mm(board.outline.r), "holes": holes, "parts": parts, "items": items},
        "threads": threads,
        "obstacles": obstacles,
    })
}

// Running a program ------------------------------------------------------------------

/// The line of the user's program that an error came from, read out of a stack trace.
/// One icon's nodes, as JSON, or why there is none.
fn icon(name: &str, filled: bool) -> String {
    use std::sync::OnceLock;
    static SETS: OnceLock<(Value, Value)> = OnceLock::new();
    let (outline, solid) = SETS.get_or_init(|| (serde_json::from_str(ICONS_OUTLINE).unwrap_or_default(), serde_json::from_str(ICONS_FILLED).unwrap_or_default()));
    let set = if filled { solid } else { outline };
    let name = name.trim().trim_start_matches("icon-").trim_start_matches("Icon").to_lowercase();
    if let Some(nodes) = set.get(&name) {
        return json!({"nodes": nodes}).to_string();
    }
    let all: Vec<&String> = set.as_object().map(|m| m.keys().collect()).unwrap_or_default();
    // Close names: those that share its first word, or contain it.
    let stem = name.split('-').next().unwrap_or(&name);
    let close: Vec<&str> = all.iter().filter(|k| k.contains(name.as_str()) || k.starts_with(stem)).take(12).map(|k| k.as_str()).collect();
    let kind = if filled { "filled icon" } else { "icon" };
    let hint = if close.is_empty() { "Names are Tabler's, such as bolt, usb, battery-charging, wifi, alert-triangle".to_string() } else { format!("Close names: {}", close.join(", ")) };
    json!({"error": format!("there is no {kind} called \"{name}\". {hint}")}).to_string()
}

/// The line a sucrase error names, as "(line:column)".
fn line_of_syntax_error(text: &str) -> Option<u32> {
    let open = text.rfind('(')?;
    text[open + 1..].split(':').next()?.parse().ok()
}

fn line_in(text: &str) -> Option<u32> {
    let at = text.find("model.js:")? + "model.js:".len();
    text[at..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok()
}

/// Run a program in this process. Prefer [`build`], which keeps a kernel crash away from the app.
pub fn evaluate(req: &Request) -> Built {
    if let Some(job) = &req.part {
        return Built { part: Some(design::build_part(job)), ..Default::default() };
    }
    let started = Instant::now();
    let kernel = Rc::new(RefCell::new(Kernel::default()));
    let mut built = Built::default();
    let outcome = script(req, &kernel, started);
    let kernel = kernel.borrow();
    built.log = kernel.log.clone();
    match outcome {
        Ok(out) => finish(req, &kernel, &out, &mut built),
        Err(e) => built.error = Some(e),
    }
    built.seconds = started.elapsed().as_secs_f32();
    built
}

fn script(req: &Request, kernel: &Rc<RefCell<Kernel>>, started: Instant) -> Result<Value, ScriptError> {
    let plain = |e: rquickjs::Error| ScriptError { message: format!("the script engine failed: {e}"), line: None };
    let rt = Runtime::new().map_err(plain)?;
    rt.set_memory_limit(512 * 1024 * 1024);
    rt.set_interrupt_handler(Some(Box::new(move || started.elapsed() > LIMIT)));
    let ctx = Context::full(&rt).map_err(plain)?;
    ctx.with(|ctx| {
        let k = kernel.clone();
        let native = Function::new(ctx.clone(), move |op: String, args: String| -> String {
            let args: Value = serde_json::from_str(&args).unwrap_or(Value::Null);
            match k.borrow_mut().call(&op, &args) {
                Ok(v) => json!({"ok": v}).to_string(),
                Err(e) => json!({"error": e}).to_string(),
            }
        })
        .map_err(plain)?;
        let globals = ctx.globals();
        globals.set("__k", native).map_err(plain)?;
        globals.set("__icon", Function::new(ctx.clone(), |name: String, filled: bool| -> String { icon(&name, filled) }).map_err(plain)?).map_err(plain)?;
        for (name, value) in [("board", req.context.get("board").cloned().unwrap_or(json!({}))), ("threads", req.context.get("threads").cloned().unwrap_or(json!({}))), ("__params", json!(req.params))] {
            globals.set(name, ctx.json_parse(value.to_string()).map_err(plain)?).map_err(plain)?;
        }
        let run = |source: String, file: &str| -> Result<(), ScriptError> {
            let mut options = rquickjs::context::EvalOptions::default();
            options.global = true;
            options.strict = true;
            options.filename = Some(file.to_string());
            ctx.eval_with_options::<(), _>(source, options).catch(&ctx).map_err(|caught| {
                let text = caught.to_string();
                let message = match &caught {
                    rquickjs::CaughtError::Exception(e) => e.message().unwrap_or_else(|| text.clone()),
                    _ => text.clone(),
                };
                let message = if started.elapsed() > LIMIT { format!("the program ran for more than {} seconds and was stopped; look for a loop that never ends", LIMIT.as_secs()) } else { message };
                ScriptError { message, line: line_in(&text) }
            })
        };
        // A program that makes stickers may write JSX, and has React to draw them with.
        let stickers = req.code.contains("sticker(");
        if stickers {
            let mut options = rquickjs::context::EvalOptions::default();
            options.global = true;
            options.strict = false;
            ctx.eval_with_options::<(), _>(format!("{STICKERS}\nvar React = __stickers.React;"), options).catch(&ctx).map_err(|e| ScriptError { message: format!("the sticker runtime did not load: {e}"), line: None })?;
        }
        run(PRELUDE.to_string(), "prelude.js")?;
        let code = if stickers {
            globals.set("__source", req.code.clone()).map_err(plain)?;
            // Sucrase keeps every line where it was, so errors still name the author's lines.
            ctx.eval::<String, _>("__stickers.transform(__source, { transforms: ['jsx'], production: true }).code").catch(&ctx).map_err(|caught| {
                let text = match &caught {
                    rquickjs::CaughtError::Exception(e) => e.message().unwrap_or_else(|| caught.to_string()),
                    _ => caught.to_string(),
                };
                ScriptError { line: line_of_syntax_error(&text), message: format!("the program's JSX could not be read: {text}") }
            })?
        } else {
            req.code.clone()
        };
        // The program runs in its own scope so its names cannot collide with the API's, and
        // on the first line so its line numbers are the author's.
        run(format!("(function () {{ {}\n}})();", code), "model.js")?;
        let out: String = ctx.eval("JSON.stringify(__out)").map_err(plain)?;
        serde_json::from_str(&out).map_err(|e| ScriptError { message: format!("could not read the program's results: {e}"), line: None })
    })
}

fn p3(v: &Value) -> [f64; 3] {
    let a: Vec<f64> = v.as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
    [a.first().copied().unwrap_or(0.0), a.get(1).copied().unwrap_or(0.0), a.get(2).copied().unwrap_or(0.0)]
}

/// Turn what the program declared into measured parts.
fn finish(req: &Request, kernel: &Kernel, out: &Value, built: &mut Built) {
    use cadrum::{DVec3, Solid};
    let text = |v: &Value, k: &str, default: &str| v.get(k).and_then(Value::as_str).unwrap_or(default).to_string();
    let mut shapes: Vec<&kernel::Shape> = Vec::new();
    let mut allowed: Vec<Vec<String>> = Vec::new();
    for p in out["parts"].as_array().into_iter().flatten() {
        let (name, options) = (text(p, "name", "part"), &p["options"]);
        let Some(shape) = kernel.shapes.get(p["id"].as_u64().unwrap_or(u64::MAX) as usize) else { continue };
        let (tris, coarse) = match (kernel::triangles(shape, false), kernel::triangles(shape, true)) {
            (Ok(t), Ok(c)) => (t, c),
            (Err(e), _) | (_, Err(e)) => {
                built.error = Some(ScriptError { message: format!("part \"{name}\": {e}"), line: None });
                return;
            }
        };
        let [lo, hi] = kernel::bounds(shape);
        built.parts.push(Part {
            name,
            material: text(options, "material", "PETG"),
            process: text(options, "process", "3d_print"),
            color: text(options, "color", "black"),
            explode: options.get("explode").and_then(Value::as_f64).map(|v| v as f32),
            held: options.get("heldBy").filter(|h| h.is_object()).map(|h| (text(h, "to", "board"), text(h, "with", "adhesive"))),
            tris,
            coarse,
            volume: kernel::volume(shape),
            bounds: [lo.x, lo.y, lo.z, hi.x, hi.y, hi.z],
            bodies: shape.len(),
            step: kernel::step(shape),
        });
        shapes.push(shape);
        allowed.push(options.get("over").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default());
    }
    for s in out["screws"].as_array().into_iter().flatten() {
        built.screws.push(Screw { thread: text(s, "thread", "M3"), head: text(s, "head", "socket"), length: s["length"].as_f64().unwrap_or(6.0), at: p3(&s["at"]), down: text(s, "dir", "down") == "down" });
    }
    built.hardware = out["hardware"].as_array().into_iter().flatten().map(|h| (text(h, "item", ""), h["qty"].as_u64().unwrap_or(1) as usize)).collect();
    built.notes = out["notes"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
    built.params = out["params"].as_array().into_iter().flatten().filter_map(|p| serde_json::from_value(p.clone()).ok()).collect();
    for s in out["stickers"].as_array().into_iter().flatten() {
        let Ok(sticker) = serde_json::from_value::<StickerOut>(s.clone()) else { continue };
        if !built.parts.iter().any(|p| p.name == sticker.on) {
            let names: Vec<&str> = built.parts.iter().map(|p| p.name.as_str()).collect();
            built.error = Some(ScriptError { message: format!("sticker \"{}\" is on \"{}\", but there is no part called that. Parts: {}", sticker.name, sticker.on, names.join(", ")), line: None });
            return;
        }
        built.stickers.push(sticker);
    }
    built.interior = out.get("interior").filter(|i| i.is_object()).map(|i| {
        let (a, b) = (p3(&i["min"]), p3(&i["max"]));
        [a[0].min(b[0]), a[1].min(b[1]), a[2].min(b[2]), a[0].max(b[0]), a[1].max(b[1]), a[2].max(b[2])]
    });

    // Parts that share space with each other, or with what is on the board.
    for i in 0..shapes.len() {
        for j in i + 1..shapes.len() {
            let v = kernel::shared(shapes[i], shapes[j]);
            if v > 0.05 {
                built.overlaps.push(Overlap { a: built.parts[i].name.clone(), b: built.parts[j].name.clone(), volume: v });
            }
        }
        for o in req.context["obstacles"].as_array().into_iter().flatten() {
            let name = text(o, "name", "");
            if allowed[i].contains(&name) {
                continue;
            }
            let (lo, hi) = (p3(&o["min"]), p3(&o["max"]));
            if (0..3).any(|k| hi[k] - lo[k] < 1e-6) {
                continue;
            }
            let v = kernel::shared(shapes[i], &[Solid::cube(DVec3::from_array(lo), DVec3::from_array(hi))]);
            if v > 0.05 {
                built.overlaps.push(Overlap { a: built.parts[i].name.clone(), b: name, volume: v });
            }
        }
    }

    // What each screw holds. Its thread holds in a part when the part has a hole there that is
    // narrower than the thread; its head clamps a part when there is material right under it.
    for (si, screw) in built.screws.iter().enumerate() {
        let Some(spec) = req.context["threads"].get(&screw.thread) else { continue };
        let d = spec["d"].as_f64().unwrap_or(3.0);
        let head = &spec[screw.head.as_str()];
        let (head_r, head_h) = (head["d"].as_f64().unwrap_or(d * 1.8) / 2.0, head["h"].as_f64().unwrap_or(d));
        let sign = if screw.down { -1.0 } else { 1.0 };
        let at = DVec3::from_array(screw.at);
        let ring = |r: f64, along: f64, n: usize| (0..n).map(move |k| at + DVec3::new(r * (k as f64 / n as f64 * std::f64::consts::TAU).cos(), r * (k as f64 / n as f64 * std::f64::consts::TAU).sin(), sign * along));
        let inside = |shape: &kernel::Shape, p: DVec3| shape.iter().any(|s| s.contains(p));
        let mut threaded = Vec::new();
        for (pi, shape) in shapes.iter().enumerate() {
            const STEPS: usize = 32;
            let held = (0..STEPS).filter(|k| {
                let along = (*k as f64 + 0.5) / STEPS as f64 * screw.length;
                !inside(shape, at + DVec3::Z * sign * along) && ring(d * 0.47, along, 6).filter(|p| inside(shape, *p)).count() >= 4
            });
            if held.count() as f64 / STEPS as f64 * screw.length >= d * 0.6 {
                threaded.push(pi);
            }
        }
        if threaded.is_empty() {
            continue;
        }
        for (pi, shape) in shapes.iter().enumerate() {
            if threaded.contains(&pi) {
                built.joins.push(Join { screw: si, part: pi, threaded: true });
                continue;
            }
            // Under a flat head the part is met just below the seat; a countersunk head bears on its cone.
            let (r, along) = if screw.head == "countersunk" { ((d / 2.0 + head_r) / 2.0 + 0.25, head_h / 2.0) } else { ((d / 2.0 + 0.3 + head_r) / 2.0, 0.05) };
            if ring(r, along, 8).filter(|p| inside(shape, *p)).count() >= 5 {
                built.joins.push(Join { screw: si, part: pi, threaded: false });
            }
        }
    }
}

// From a board to its assembly ------------------------------------------------------

static CACHE: Mutex<Vec<(String, Arc<Built>)>> = Mutex::new(Vec::new());

static HOLDS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// While held, a board whose program has not been run for its present state shows the last
/// result instead of waiting for a new one. The app holds while a part is dragged and while
/// a fresh result is worked out in the background, so the view never stalls on the kernel.
pub fn hold(on: bool) {
    use std::sync::atomic::Ordering;
    if on {
        HOLDS.fetch_add(1, Ordering::SeqCst);
    } else {
        let _ = HOLDS.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
    }
}

/// Run the board's program and build its design's parts now, whatever is held, so the
/// results are ready when they are asked for.
pub fn warm(board: &Board) {
    if let Some(req) = request(board) {
        run_and_keep(&req);
    }
    if let Some(d) = &board.design
        && let Ok(env) = d.env()
    {
        let jobs: Vec<design::PartJob> = d.parts.iter().filter_map(|p| Some(design::PartJob { id: p.id.clone(), features: mantis_design::feature::resolve_part(p, &env).ok()? })).collect();
        std::thread::scope(|s| {
            for job in &jobs {
                s.spawn(move || build_part_now(job));
            }
        });
    }
}

/// Built design parts: (the job as text, the part's id, the result).
static PARTS: Mutex<Vec<(String, String, Arc<design::PartBuilt>)>> = Mutex::new(Vec::new());

/// Build a design part, reusing the result for the same features. While held, a part whose
/// features changed shows its last build instead of waiting for the new one.
pub fn build_part(job: &design::PartJob) -> Arc<design::PartBuilt> {
    let key = serde_json::to_string(job).unwrap_or_default();
    {
        let cache = PARTS.lock().unwrap();
        if let Some(hit) = cache.iter().find(|c| c.0 == key) {
            return hit.2.clone();
        }
        if HOLDS.load(std::sync::atomic::Ordering::SeqCst) > 0
            && let Some(last) = cache.iter().find(|c| c.1 == job.id)
        {
            return last.2.clone();
        }
    }
    build_part_now(job)
}

fn build_part_now(job: &design::PartJob) -> Arc<design::PartBuilt> {
    let key = serde_json::to_string(job).unwrap_or_default();
    if let Some(hit) = PARTS.lock().unwrap().iter().find(|c| c.0 == key) {
        return hit.2.clone();
    }
    let out = worker::run(&Request { part: Some(job.clone()), ..Default::default() });
    let built = Arc::new(out.part.unwrap_or_else(|| design::PartBuilt {
        id: job.id.clone(),
        error: Some(design::FeatureError { feature: String::new(), message: out.error.map(|e| e.message).unwrap_or_else(|| "the part could not be built".into()) }),
        ..Default::default()
    }));
    let mut cache = PARTS.lock().unwrap();
    cache.insert(0, (key, job.id.clone(), built.clone()));
    cache.truncate(64);
    built
}

/// Run a program, reusing the last result for the same program on the same board.
pub fn build(req: &Request) -> Arc<Built> {
    if HOLDS.load(std::sync::atomic::Ordering::SeqCst) > 0
        && let Some(last) = CACHE.lock().unwrap().first()
    {
        return last.1.clone();
    }
    run_and_keep(req)
}

fn run_and_keep(req: &Request) -> Arc<Built> {
    let key = serde_json::to_string(req).unwrap_or_default();
    if let Some(hit) = CACHE.lock().unwrap().iter().find(|c| c.0 == key) {
        return hit.1.clone();
    }
    let built = Arc::new(worker::run(req));
    let mut cache = CACHE.lock().unwrap();
    cache.insert(0, (key, built.clone()));
    cache.truncate(8);
    built
}

pub fn request(board: &Board) -> Option<Request> {
    let cad = board.cad.as_ref()?;
    Some(Request { code: cad.code.clone(), params: cad.params.clone(), context: context(board), part: None })
}

/// The result of the board's CAD program, if it has one.
pub fn built(board: &Board) -> Option<Arc<Built>> {
    Some(build(&request(board)?))
}

fn head_of(name: &str) -> ScrewHead {
    match name {
        "pan" => ScrewHead::Pan,
        "countersunk" => ScrewHead::Countersunk,
        _ => ScrewHead::Socket,
    }
}

/// The board's mechanical assembly: what its CAD program draws and what its design builds.
pub fn assembly(board: &Board) -> Option<Assembly> {
    let mut asm = match program_assembly(board) {
        Some(a) => a,
        None if board.design.is_some() => Assembly::default(),
        None => return None,
    };
    if let Some(d) = &board.design {
        add_design(d, &mut asm);
    }
    Some(asm)
}

/// The design's parts, placed, as pieces of the product, with what is wrong with them.
fn add_design(d: &mantis_design::Design, asm: &mut Assembly) {
    let built = design::build_design(d, &BTreeMap::new());
    for e in &built.errors {
        asm.problems.push(Problem { severity: Severity::Error, check: "design", subject: "Design".into(), message: e.clone() });
    }
    for w in &built.warnings {
        asm.problems.push(Problem { severity: Severity::Warning, check: "design", subject: "Design".into(), message: w.clone() });
    }
    let (mut lo, mut hi) = ([f64::MAX; 3], [f64::MIN; 3]);
    // Which piece each occurrence became, so joints can say what they hold.
    let mut piece_of: BTreeMap<String, usize> = BTreeMap::new();
    for p in design::placed(d, &built) {
        let (Some(doc), Some(part)) = (d.part(&p.part), built.parts.get(&p.part)) else { continue };
        if part.tris.is_empty() {
            continue;
        }
        let tris = design::transform_tris(&part.tris, &p.pose);
        let bounds = design::bounds_of(&tris);
        for k in 0..3 {
            lo[k] = lo[k].min(bounds[k]);
            hi[k] = hi[k].max(bounds[k + 3]);
        }
        let known = mech::material(&doc.material);
        let process = match doc.process.as_str() {
            "cnc" => Process::Cnc,
            "laser_cut" => Process::LaserCut,
            "print_3d" => Process::Print3d,
            _ => known.map(|m| m.process).unwrap_or(Process::Print3d),
        };
        let color = if doc.color.is_empty() { known.map(|m| m.color).unwrap_or("grey").to_string() } else { doc.color.clone() };
        piece_of.insert(p.name.clone(), asm.pieces.len());
        asm.pieces.push(Piece {
            name: p.name.clone(),
            source: Source::Program,
            fab: Fabrication { process, material: known.map(|m| m.name.to_string()).unwrap_or_else(|| doc.material.clone()), color },
            stickers: Vec::new(),
            slabs: Vec::new(),
            solid: Some(Arc::new(SolidData { tris, coarse: design::transform_tris(&part.coarse, &p.pose), volume: part.volume, bounds, step: part.step.clone() })),
            explode: if (bounds[2] + bounds[5]) / 2.0 > 0.0 { 1.0 } else { -1.0 },
        });
    }
    if asm.size == [0.0; 3] && lo[0] <= hi[0] {
        asm.size = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
    }
    for c in design::clashes(d, &built) {
        let message = if c.jointed {
            format!("{} and {} share {:.1} mm³ where they are now placed. They are jointed, so check this is a press fit you mean and not two parts running into each other.", c.a, c.b, c.volume)
        } else {
            format!("{} runs into {}: they share {:.1} mm³ where they are now placed. Move one, give it clearance, or limit the joint that brings them together.", c.a, c.b, c.volume)
        };
        asm.problems.push(Problem { severity: Severity::Warning, check: "design-fit", subject: c.a.clone(), message });
    }
    // For the gravity test, a joint holds what it joins (an actuator holds its position),
    // and what is grounded rests on the board.
    if let Some(a) = &built.assembly {
        let member = |occ: &str| -> Option<Member> {
            match a.occurrences.iter().find(|o| o.id == occ)?.component.as_str() {
                "pcb:main" => Some(Member::Board),
                _ => piece_of.get(occ).map(|i| Member::Piece(*i)),
            }
        };
        for j in &a.joints {
            if let (Some(x), Some(y)) = (member(&j.a.occurrence), member(&j.b.occurrence)) {
                asm.joins.push((x, y));
            }
        }
        for o in a.occurrences.iter().filter(|o| o.grounded) {
            if let Some(Member::Piece(i)) = member(&o.id) {
                asm.joins.push((Member::Piece(i), Member::Board));
            }
        }
    }
}

/// The parts the board's CAD program draws, as an assembly.
fn program_assembly(board: &Board) -> Option<Assembly> {
    let built = built(board)?;
    let mut asm = Assembly::default();
    let t = to_mm(board.stackup.thickness);
    if let Some(e) = &built.error {
        let at = e.line.map(|l| format!(" (line {l})")).unwrap_or_default();
        asm.problems.push(Problem { severity: Severity::Error, check: "cad", subject: "CAD program".into(), message: format!("The CAD program failed{at}: {}", e.message) });
    }
    let (mut lo, mut hi) = ([f64::MAX; 3], [f64::MIN; 3]);
    for p in &built.parts {
        for k in 0..3 {
            lo[k] = lo[k].min(p.bounds[k]);
            hi[k] = hi[k].max(p.bounds[k + 3]);
        }
        let process = match p.process.as_str() {
            "laser_cut" => Process::LaserCut,
            "cnc" => Process::Cnc,
            _ => Process::Print3d,
        };
        // Pulled apart, a part goes the way it sits from the board unless the program says how far.
        // The views move a piece 15 mm for each unit.
        let explode = p.explode.map(|mm| mm / 15.0).unwrap_or(if (p.bounds[2] + p.bounds[5]) / 2.0 > -t / 2.0 { 1.0 } else { -1.0 });
        asm.pieces.push(Piece {
            stickers: Vec::new(),
            name: p.name.clone(),
            source: Source::Program,
            fab: Fabrication { process, material: p.material.clone(), color: p.color.clone() },
            slabs: Vec::new(),
            solid: Some(Arc::new(SolidData { tris: p.tris.clone(), coarse: p.coarse.clone(), volume: p.volume, bounds: p.bounds, step: p.step.clone() })),
            explode,
        });
        if p.bodies > 1 {
            asm.problems.push(Problem { severity: Severity::Warning, check: "cad-bodies", subject: p.name.clone(), message: format!("{} is {} separate bodies. A part is one piece: join them, or declare them as separate parts.", p.name, p.bodies) });
        }
    }
    for (i, s) in built.screws.iter().enumerate() {
        asm.fasteners.push(Fastener { pos: [s.at[0], s.at[1]], thread: s.thread.clone(), head: head_of(&s.head), seat: s.at[2], down: s.down, length: s.length, explode: if s.down { 2.0 } else { -2.0 } });
        if !built.joins.iter().any(|j| j.screw == i && j.threaded) {
            asm.problems.push(Problem {
                severity: Severity::Warning,
                check: "cad-screw",
                subject: format!("{} screw", s.thread),
                message: format!("The {} x {:.0} mm screw at ({:.1}, {:.1}) threads into nothing. A screw holds only in a hole narrower than its thread: use threads[\"{}\"].pilot for plastic or .tap for metal, at least {:.1} mm deep.", s.thread, s.length, s.at[0], s.at[1], s.thread, 0.6 * s.thread.trim_start_matches('M').parse::<f64>().unwrap_or(3.0)),
            });
        }
    }
    for j in &built.joins {
        asm.joins.push((Member::Fastener(j.screw), Member::Piece(j.part)));
    }
    for (i, p) in built.parts.iter().enumerate() {
        let Some((to, with)) = &p.held else { continue };
        let target = if to.eq_ignore_ascii_case("board") { Some((Member::Board, [0.0, 0.0, -t, to_mm(board.outline.w), to_mm(board.outline.h), 0.0])) } else { built.parts.iter().position(|q| q.name.eq_ignore_ascii_case(to)).map(|k| (Member::Piece(k), built.parts[k].bounds)) };
        match target {
            Some((member, b)) => {
                let gap = (0..3).map(|k| (b[k] - p.bounds[k + 3]).max(p.bounds[k] - b[k + 3]).max(0.0).powi(2)).sum::<f64>().sqrt();
                if gap <= 1.0 {
                    asm.joins.push((Member::Piece(i), member));
                } else {
                    asm.problems.push(Problem { severity: Severity::Warning, check: "cad-held", subject: p.name.clone(), message: format!("{} is said to be held to {to} with {with}, but they are {gap:.1} mm apart", p.name) });
                }
            }
            None => asm.problems.push(Problem { severity: Severity::Warning, check: "cad-held", subject: p.name.clone(), message: format!("{} is said to be held to \"{to}\", which is neither the board nor a part", p.name) }),
        }
    }
    for o in &built.overlaps {
        asm.problems.push(Problem { severity: Severity::Warning, check: "case-fit", subject: o.a.clone(), message: format!("{} runs into {}: they share {:.1} mm³. Give it clearance, or list \"{}\" in the part's `over` option if the overlap is intended.", o.a, o.b, o.volume, o.b) });
    }
    // Screws to buy, grouped by size.
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for s in &built.screws {
        let head = match s.head.as_str() {
            "pan" => "pan head",
            "countersunk" => "countersunk",
            _ => "socket cap",
        };
        *counts.entry(format!("{} x {:.0} mm {head} screw", s.thread, s.length)).or_default() += 1;
    }
    // Each sticker lands on the surface of its part, and is printed to buy.
    for s in &built.stickers {
        let Some(at) = asm.pieces.iter().position(|p| p.name == s.on) else { continue };
        let piece = &mut asm.pieces[at];
        let tris = mech::project_sticker(&piece.mesh(), s.origin, s.facing, s.right, s.up, s.size);
        if tris.is_empty() {
            asm.problems.push(Problem { severity: Severity::Warning, check: "cad-sticker", subject: s.name.clone(), message: format!("Sticker \"{}\" lands nowhere on {}: nothing of it faces that way under the sticker's {:.0} x {:.0} mm. Check `at` and `facing`.", s.name, s.on, s.size[0], s.size[1]) });
            continue;
        }
        piece.stickers.push(mech::Sticker { name: s.name.clone(), svg: s.svg.clone(), size: s.size, tris });
        *counts.entry(format!("{} sticker \"{}\", {:.0} x {:.0} mm", s.material, s.name, s.size[0], s.size[1])).or_default() += 1;
    }
    asm.hardware = counts.into_iter().map(|(item, qty)| Hardware { item, qty }).chain(built.hardware.iter().map(|(item, qty)| Hardware { item: item.clone(), qty: *qty })).collect();
    asm.notes = built.notes.clone();
    if !built.parts.is_empty() {
        asm.size = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
        // Wires stay inside what the program says is the interior, or failing that inside the parts' overall box.
        asm.cavity = Some(built.interior.unwrap_or([lo[0] + 2.0, lo[1] + 2.0, lo[2] + 2.0, hi[0] - 2.0, hi[1] - 2.0, hi[2] - 2.0]));
    }
    Some(asm)
}

/// Make boards with a CAD program draw themselves through this crate. Call once at start-up.
pub fn install() {
    mech::set_generator(assembly);
}

#[cfg(test)]
mod tests {
    use super::*;
    use mantis_core::board::{CadProgram, MountHole};
    use mantis_core::geom::{Pt, mm};

    fn board(code: &str) -> Board {
        let mut b = mantis_core::blocks::demo_board(&mantis_core::Library::builtin()).unwrap();
        for (i, (x, y)) in [(3.5, 3.5), (30.5, 3.5), (3.5, 15.0), (30.5, 12.0)].iter().enumerate() {
            b.mount_holes.push(MountHole { name: format!("H{}", i + 1), pos: Pt::mm(*x, *y), thread: "M2.5".into(), head: ScrewHead::None, length: mm(6.0), side: Layer::Top });
        }
        b.cad = Some(CadProgram { code: code.into(), params: BTreeMap::new(), why: String::new() });
        b
    }

    fn run(code: &str) -> Built {
        evaluate(&request(&board(code)).unwrap())
    }

    #[test]
    fn a_sticker_drawn_with_react_and_an_icon_lands_on_its_part() {
        let code = r##"
            const lid = part("Lid", box(30, 20, 3).translate(17, 25, 12), { material: "PETG", color: "white" });
            const Label = ({ width, height }) => (
              <svg viewBox={`0 0 ${width} ${height}`}>
                <rect width={width} height={height} rx={1} fill="#111" />
                <Icon name="bolt" x={1} y={1} size={6} color="#ffcc00" />
                <text x={8} y={5} fontSize={3}>{["5", "V"].join(" ")}</text>
              </svg>
            );
            sticker("Power", { on: lid, at: [17, 25], size: [20, 8], render: Label });
            sticker("Side", { on: "Lid", facing: "front", at: [17, 13.5], size: [10, 2], svg: "<rect width='10' height='2' fill='red'/>" });
        "##;
        let built = run(code);
        assert!(built.error.is_none(), "{:?}", built.error);
        assert_eq!(built.stickers.len(), 2);
        let power = &built.stickers[0];
        assert_eq!(power.on, "Lid");
        // JSX ran, the icon's own path is in it, and the markup is a complete SVG document.
        assert!(power.svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\"") && power.svg.contains("M13 3l0 7l6 0l-8 11l0 -7l-6 0l8 -11") && power.svg.contains(">5 V</text>"), "{}", power.svg);
        assert!(built.stickers[1].svg.contains("viewBox=\"0 0 10 2\""), "{}", built.stickers[1].svg);

        let asm = assembly(&board(code)).unwrap();
        let lid = asm.pieces.iter().find(|p| p.name == "Lid").unwrap();
        assert_eq!(lid.stickers.len(), 2, "{:?}", asm.problems);
        // On top of the 3 mm lid, which stands from z 12 to 15.
        assert!(lid.stickers[0].tris.iter().flatten().all(|p| (p[2] - 15.05).abs() < 1e-3));
        assert!(asm.hardware.iter().any(|h| h.item.contains("Vinyl sticker \"Power\", 20 x 8 mm")), "{:?}", asm.hardware.iter().map(|h| &h.item).collect::<Vec<_>>());
    }

    #[test]
    fn a_sticker_that_misses_or_names_no_part_is_reported() {
        let missing = run(r#"part("Lid", box(30, 20, 3)); sticker("Logo", { on: "Lidd", size: [5, 5], svg: "<rect/>" });"#);
        assert!(missing.error.as_ref().is_some_and(|e| e.message.contains("no part called that. Parts: Lid")), "{:?}", missing.error);
        let icon = run(r#"part("Lid", box(30, 20, 3)); sticker("Logo", { on: "Lid", size: [5, 5], render: () => <Icon name="bolts" /> });"#);
        assert!(icon.error.as_ref().is_some_and(|e| e.message.contains("no icon called \"bolts\"") && e.message.contains("bolt")), "{:?}", icon.error);
        let jsx = run("part(\"Lid\", box(30, 20, 3));\nsticker(\"Logo\", { on: \"Lid\", size: [5, 5], render: () => <svg><rect></svg> });");
        assert!(jsx.error.as_ref().is_some_and(|e| e.line == Some(2)), "{:?}", jsx.error);
        let code = r#"part("Lid", box(30, 20, 3).translate(17, 25, 12)); sticker("Off", { on: "Lid", at: [90, 90], size: [5, 5], svg: "<rect/>" });"#;
        let asm = assembly(&board(code)).unwrap();
        assert!(asm.problems.iter().any(|p| p.check == "cad-sticker" && p.message.contains("lands nowhere on Lid")));
    }

    #[test]
    fn the_example_builds_a_case_that_fits() {
        let built = run(EXAMPLE);
        assert!(built.error.is_none(), "{:?}", built.error);
        let names: Vec<&str> = built.parts.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"Tray") && names.contains(&"Lid") && names.iter().any(|n| n.starts_with("Cap ")), "{names:?}");
        for p in &built.parts {
            assert_eq!(p.bodies, 1, "{} is in pieces", p.name);
            assert!(p.volume > 1.0 && !p.tris.is_empty() && p.step.as_ref().is_some_and(|s| s.starts_with("ISO-10303-21")), "{}", p.name);
        }
        assert!(built.overlaps.is_empty(), "{:?}", built.overlaps);
        // Every screw threads into the tray and clamps the lid.
        let (tray, lid) = (names.iter().position(|n| *n == "Tray").unwrap(), names.iter().position(|n| *n == "Lid").unwrap());
        assert_eq!(built.screws.len(), 4);
        for s in 0..4 {
            assert!(built.joins.iter().any(|j| j.screw == s && j.part == tray && j.threaded), "screw {s} does not hold in the tray: {:?}", built.joins);
            assert!(built.joins.iter().any(|j| j.screw == s && j.part == lid && !j.threaded), "screw {s} does not clamp the lid: {:?}", built.joins);
        }
        assert_eq!(built.params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["wall", "gap", "floor", "lid"]);
        eprintln!("built in {:.2} s: {}", built.seconds, built.parts.iter().map(|p| format!("{} {} tris {:.1} cm3", p.name, p.tris.len(), p.volume / 1000.0)).collect::<Vec<_>>().join(", "));
    }

    #[test]
    fn a_parameter_changes_the_result_without_changing_the_program() {
        let mut b = board(EXAMPLE);
        let thin = evaluate(&request(&b).unwrap());
        b.cad.as_mut().unwrap().params.insert("wall".into(), 4.0);
        let thick = evaluate(&request(&b).unwrap());
        let width = |x: &Built| x.parts.iter().find(|p| p.name == "Tray").map(|p| p.bounds[3] - p.bounds[0]).unwrap();
        assert!((width(&thick) - width(&thin) - 4.0).abs() < 1e-6, "{} vs {}", width(&thick), width(&thin));
        assert_eq!(thick.params[0].value, 4.0);
    }

    #[test]
    fn real_cad_operations_give_exact_solids() {
        let built = run(
            r#"
            const plain = box(20, 10, 5);
            print(plain.volume());
            print(plain.fillet(2, "|z").volume());
            print(plain.chamfer(1, ">z").volume());
            print(plain.shell(1, ">z").volume());
            print(revolve(polygon([[0, 0], [5, 0], [5, 2], [0, 2]])).volume());
            print(plain.cut(cylinder(4, 20).rotateX(90).translate(0, 10, 2.5)).faces("cylinder").length);
            print(loft([[rect(10, 10), 0], [circle(6), 8]]).bounds().size);
            print(sweep(circle(2), [[0, 0, 0], [0, 0, 10], [10, 0, 10]]).count());
            part("Block", plain.fillet(2, "|z"));
            "#,
        );
        assert!(built.error.is_none(), "{:?}", built.error);
        let n = |i: usize| built.log[i].parse::<f64>().unwrap();
        assert!((n(0) - 1000.0).abs() < 1e-6);
        // Four vertical corners rounded at r=2 remove (4 - pi) * r^2 * h.
        assert!((n(1) - (1000.0 - (4.0 - std::f64::consts::PI) * 4.0 * 5.0)).abs() < 1e-3, "{}", n(1));
        // A 1 mm chamfer round the top of a 20 x 10 face.
        assert!(n(2) < 1000.0 && n(2) > 960.0, "{}", n(2));
        // 1 mm walls and floor, open at the top.
        assert!((n(3) - (1000.0 - 18.0 * 8.0 * 4.0)).abs() < 1e-3, "{}", n(3));
        assert!((n(4) - std::f64::consts::PI * 25.0 * 2.0).abs() < 1e-3, "{}", n(4));
        assert_eq!(built.log[5], "1");
        assert_eq!(built.log[6], "[10,10,8]");
        assert_eq!(built.log[7], "1");
    }

    #[test]
    fn mistakes_come_back_as_sentences_with_a_line() {
        let e = run("const a = box(10, 10, 2);\nconst b = a.fillet(4, \"|z\").fillet(3, \">z\");\npart(\"X\", b);").error.expect("a fillet that cannot fit");
        assert_eq!(e.line, Some(2));
        assert!(e.message.contains("fillet of 3 mm failed") && e.message.contains("Try a size under"), "{}", e.message);
        let e = run("part(\"X\", box(1, 2));").error.unwrap();
        assert!(e.message.contains("box: height must be a number") && e.line == Some(1), "{e:?}");
        let e = run("const x = 1;\nfoo(x);").error.unwrap();
        assert!(e.message.contains("foo") && e.line == Some(2), "{e:?}");
        let e = run("box(5, 5, 5).fillet(1, \"sideways\");").error.unwrap();
        assert!(e.message.contains("unknown edge selector"), "{e:?}");
        let e = run("part(\"A\", box(5,5,5)); board.part(\"U99\");").error.unwrap();
        assert!(e.message.contains("no part or item called \"U99\""), "{e:?}");
    }

    #[test]
    fn a_program_becomes_the_boards_assembly() {
        install();
        let b = board(EXAMPLE);
        let asm = mech::build(&b).expect("an assembly");
        assert_eq!(asm.pieces.len(), built(&b).unwrap().parts.len());
        assert_eq!(asm.fasteners.len(), 4);
        assert!(asm.hardware[0].item.starts_with("M2.5 x ") && asm.hardware[0].qty == 4, "{:?}", asm.hardware);
        assert!(asm.problems.is_empty(), "{:?}", asm.problems.iter().map(|p| &p.message).collect::<Vec<_>>());
        let lid = asm.pieces.iter().find(|p| p.name == "Lid").unwrap();
        assert!(lid.solid.is_some() && lid.volume_mm3() > 100.0 && !lid.mesh().is_empty());
        // The generated case holds together under gravity: screws thread into the tray, clamp
        // the lid, and the cap is kept in by its flange.
        let r = mantis_sim::gravity_test(&b);
        for x in &r.bodies {
            eprintln!("{:<12} {:<28} {:?} {:?}", x.name, x.with, x.verdict, x.moved.map(|v| (v * 10.0).round() / 10.0));
        }
        let loose: Vec<_> = r.loose().iter().map(|x| x.finding.clone()).collect();
        assert!(loose.is_empty(), "{loose:?}");
        assert!(r.bodies.iter().any(|x| x.name == "Tray" && x.with.contains("Lid") && x.with.contains("4 screws")), "{:?}", r.bodies.iter().map(|x| (&x.name, &x.with)).collect::<Vec<_>>());
        eprintln!("gravity test in {:.2} s", r.seconds);
        // Export writes STL and STEP for each part.
        let dir = std::env::temp_dir().join(format!("mantis-cad-{}", std::process::id()));
        let (files, _) = mantis_fab::mechanical::export(&b, &dir).unwrap().unwrap();
        assert!(files.iter().any(|f| f.to_string_lossy().ends_with("Tray.step")) && files.iter().any(|f| f.to_string_lossy().ends_with("Lid.stl")), "{files:?}");
        let _ = std::fs::remove_dir_all(dir);
        // A program that fails is an error in the checks, not a silent empty product.
        let broken = mech::build(&board("nothing(1);")).unwrap();
        assert!(broken.pieces.is_empty() && broken.problems[0].message.contains("line 1"), "{:?}", broken.problems[0].message);
    }
}
