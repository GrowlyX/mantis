//! The design tool: parametric parts, assemblies and their versions.
//!
//! The product's parts are feature trees and its assemblies are occurrences, joints and
//! links, all in the Mantis design format (`mantis_design`). This tool edits that design,
//! builds it on the geometry kernel, poses it, shows it, exports it for robot simulators,
//! and keeps its versions in the store.

use crate::session::Session;
use anyhow::{Context, Result, anyhow, bail};
use mantis_cad::design::{self as build, DesignBuilt};
use mantis_design::feature::{self, Feature, dot, unit};
use mantis_design::files::{self, Bundle};
use mantis_design::kin::{self, Mat};
use mantis_design::{AssemblyDoc, Design, JointDoc, JointKind, LinkDoc, LinkKind, Occurrence, Parameter, PartDoc, gear};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const DESCRIPTION: &str = r###"Design parts and assemblies parametrically, in the Mantis design format: the product's custom parts as feature trees (sketch, extrude, revolve, hole, fillet, chamfer, shell, pattern, mirror, primitive, gear, rack), placed in an assembly with joints (revolute, slider, cylindrical, ball, planar, rigid) and links between joints (gears, rack and pinion, lead screws). Use it for anything with moving parts or several custom parts: gearboxes, robot arms, grippers, legged robots, mechanisms, brackets and mounts. It works alongside the board and alongside a `cad` program. Every number may be an expression over parameters, so the user can change one value and the whole design follows. Read `reference` before your first edit.

Actions
- reference: the format, every feature and joint, worked examples. Read it first.
- get: the design as written, parameter values, and each part's build status (volume, size, errors) and each occurrence's position.
- set_parameter {name, value, note} / remove_parameter {name}. value is a number or "=expression".
- put_part {part: {id, name, material, color, process, features, why}}: add or replace a whole part.
- add_feature {part, feature, before?}, update_feature {part, id, feature (whole) or changes (fields to change)}, remove_feature {part, id}, remove_part {id}.
- put_occurrence {occurrence}, put_joint {joint}, put_link {link}, remove_occurrence|remove_joint|remove_link {id}: edit the top-level assembly.
- mesh_gears {a, b, place}: put two gear occurrences in mesh. Each must already turn on a revolute joint (its axle), or a rack slide on a slider joint. Sets the exact centre distance (moves b's axle when place is true, the default), the ratio and the tooth phase, as a link from a's joint to b's.
- drive {values: {joint: value or [values]}}: set joint positions, keep them, and report where everything is.
- check: build every part and solve the assembly; errors, warnings, and clashes: placed parts that run into each other where the joints now put them (drive the joints through their range and check again).
- view {views, look_at, case, explode}: pictures of the product, as `cad` view.
- export {format: urdf | mjcf | step | files}: robot description with meshes and masses for simulators (urdf, mjcf), STEP files of each part, or the whole design as files (for git). Written into the project's export folder.
- commit {message}: record the design, the board and any CAD program as a new version. log: the versions. diff {from, to}: what changed (from defaults to the latest version, to to the design now). checkout {version}: bring back a version.

Each edit is one undoable step, refused when it would make the design invalid (a bad expression, a reference to nothing). A part that fails in the kernel is kept: the result names the feature that failed and why, and the part shows as built up to that feature."###;

pub fn definition() -> Value {
    json!({
        "name": "design",
        "description": DESCRIPTION,
        "input_schema": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["reference", "get", "set_parameter", "remove_parameter", "put_part", "remove_part", "add_feature", "update_feature", "remove_feature", "put_occurrence", "remove_occurrence", "put_joint", "remove_joint", "put_link", "remove_link", "mesh_gears", "drive", "check", "view", "export", "commit", "log", "diff", "checkout"]},
                "name": {"type": "string"},
                "value": {"description": "A number, or a string starting with = for an expression"},
                "note": {"type": "string"},
                "part": {"description": "put_part: the whole part. Feature actions: the part's id."},
                "feature": {"type": "object", "description": "A feature, with type and id"},
                "changes": {"type": "object", "description": "update_feature: fields to change"},
                "before": {"type": "string", "description": "add_feature: put it before this feature id; at the end when left out"},
                "id": {"type": "string"},
                "occurrence": {"type": "object"},
                "joint": {"type": "object"},
                "link": {"type": "object"},
                "a": {"type": "string", "description": "mesh_gears: the driving gear's occurrence"},
                "b": {"type": "string", "description": "mesh_gears: the driven gear's (or rack's) occurrence"},
                "place": {"type": "boolean"},
                "values": {"type": "object", "description": "drive: joint id to value (or list of values)"},
                "views": {"type": "array", "items": {"type": "string"}},
                "look_at": {"type": "string"},
                "case": {"type": "string", "enum": ["closed", "ghost", "hidden"]},
                "explode": {"type": "boolean"},
                "format": {"type": "string", "enum": ["urdf", "mjcf", "step", "files"]},
                "message": {"type": "string"},
                "version": {"type": "integer"},
                "from": {"type": "integer"},
                "to": {"type": "integer"},
                "why": {"type": "string"}
            },
            "required": ["action"],
            "additionalProperties": false
        }
    })
}

pub const REFERENCE: &str = include_str!("design_reference.md");

fn need<'a>(input: &'a Value, k: &str) -> Result<&'a Value> {
    input.get(k).filter(|v| !v.is_null()).with_context(|| format!("`{k}` is needed"))
}

fn need_str<'a>(input: &'a Value, k: &str) -> Result<&'a str> {
    need(input, k)?.as_str().map(str::trim).filter(|s| !s.is_empty()).with_context(|| format!("`{k}` must be a non-empty string"))
}

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// Change the design as one undoable step, kept only if the design is still valid.
fn edit(s: &mut Session, what: &str, detail: Value, f: impl FnOnce(&mut Design) -> Result<()>) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    s.edit(|b, _| {
        let mut d = b.design.clone().unwrap_or_default();
        f(&mut d)?;
        warnings = d.validate().map_err(|e| anyhow!("{e}. Nothing was changed."))?;
        b.design = Some(d);
        b.record("claude", "design", json!({"action": what, "detail": detail}));
        Ok(())
    })?;
    Ok(warnings)
}

fn built(s: &Session) -> Option<(Design, DesignBuilt)> {
    let d = s.board.design.clone()?;
    let b = build::build_design(&d, &BTreeMap::new());
    Some((d, b))
}

/// What the design is now: each part's build, each occurrence's place, what is wrong.
fn status(s: &Session) -> Value {
    let Some((d, b)) = built(s) else { return json!({"design": "none yet"}) };
    let parts: Vec<Value> = d
        .parts
        .iter()
        .map(|p| {
            let built = b.parts.get(&p.id);
            let size = built.map(|x| [r3(x.bounds[3] - x.bounds[0]), r3(x.bounds[4] - x.bounds[1]), r3(x.bounds[5] - x.bounds[2])]);
            json!({
                "id": p.id, "name": p.name, "material": p.material,
                "volume_cm3": built.map(|x| r3(x.volume / 1000.0)),
                "mass_g": built.map(|x| r3(x.volume * 1e-9 * build::density(&p.material) * 1000.0)),
                "size_mm": size, "from": built.map(|x| [r3(x.bounds[0]), r3(x.bounds[1]), r3(x.bounds[2])]),
                "bodies": built.map(|x| x.bodies),
                "error": built.and_then(|x| x.error.as_ref().map(|e| json!({"feature": e.feature, "message": e.message}))),
            })
        })
        .collect();
    let placed: Vec<Value> = match (&b.assembly, &b.solved) {
        (Some(a), Some(sv)) => a
            .occurrences
            .iter()
            .map(|o| {
                let m = sv.poses.get(&o.id).copied().unwrap_or(kin::IDENTITY);
                json!({"occurrence": o.id, "of": o.component, "at": [r3(m[0][3]), r3(m[1][3]), r3(m[2][3])], "rotation_rpy": kin::to_rpy(&m).map(r3), "placed_by": sv.placed_by.get(&o.id)})
            })
            .collect(),
        _ => Vec::new(),
    };
    let clashes: Vec<Value> = build::clashes(&d, &b).iter().map(|c| json!({"a": c.a, "b": c.b, "shared_mm3": r3(c.volume), "jointed": c.jointed})).collect();
    let joints: Vec<Value> = b.solved.as_ref().map(|sv| sv.values.iter().map(|(k, v)| json!({"joint": k, "values": v.iter().map(|x| r3(*x)).collect::<Vec<_>>()})).collect()).unwrap_or_default();
    json!({
        "parameters": d.env().ok(),
        "parts": parts,
        "occurrences": placed,
        "joints": joints,
        "clashes": clashes,
        "errors": b.errors,
        "warnings": b.warnings,
    })
}

fn summary(v: &Value) -> String {
    let parts = v["parts"].as_array().map_or(0, Vec::len);
    let errors = v["errors"].as_array().map_or(0, Vec::len);
    let clashes = v["clashes"].as_array().map_or(0, |c| c.iter().filter(|x| x["jointed"] == false).count());
    let fit = if clashes == 0 { String::new() } else { format!(" · {clashes} clash{}", if clashes == 1 { "" } else { "es" }) };
    format!("{parts} part{} · {}{fit}", if parts == 1 { "" } else { "s" }, if errors == 0 { "builds".to_string() } else { format!("{errors} error{}", if errors == 1 { "" } else { "s" }) })
}

fn done(s: &Session, what: &str, warnings: Vec<String>) -> Value {
    let mut v = status(s);
    v["done"] = json!(what);
    if !warnings.is_empty() {
        v["edit_warnings"] = json!(warnings);
    }
    v["summary"] = json!(format!("{what} · {}", summary(&v)));
    v
}

fn root_mut(d: &mut Design) -> &mut AssemblyDoc {
    d.root_mut()
}

/// Replace the item with this id, or add it.
fn upsert<T: Clone>(list: &mut Vec<T>, item: T, id: impl Fn(&T) -> &str) -> bool {
    let key = id(&item).to_string();
    match list.iter().position(|x| id(x) == key) {
        Some(i) => {
            list[i] = item;
            false
        }
        None => {
            list.push(item);
            true
        }
    }
}

fn remove_by<T>(list: &mut Vec<T>, key: &str, id: impl Fn(&T) -> &str, what: &str) -> Result<()> {
    let before = list.len();
    list.retain(|x| id(x) != key);
    if list.len() == before {
        bail!("there is no {what} `{key}`");
    }
    Ok(())
}

pub fn run(s: &mut Session, input: &Value) -> Result<Value> {
    let action = need_str(input, "action")?;
    match action {
        "reference" => Ok(json!({"summary": "format reference", "reference": REFERENCE})),
        "get" => {
            let mut v = status(s);
            v["design"] = serde_json::to_value(&s.board.design).unwrap_or(Value::Null);
            v["summary"] = json!(summary(&v));
            Ok(v)
        }
        "check" => {
            let v = status(s);
            Ok(json!({"summary": summary(&v), "status": v}))
        }
        "set_parameter" => {
            let name = need_str(input, "name")?.to_string();
            let value = need(input, "value")?.clone();
            let note = input.get("note").and_then(Value::as_str).unwrap_or("").to_string();
            let w = edit(s, action, json!({"name": name, "value": value}), |d| {
                upsert(&mut d.parameters, Parameter { name: name.clone(), value, note }, |p| &p.name);
                Ok(())
            })?;
            Ok(done(s, &format!("{name} set"), w))
        }
        "remove_parameter" => {
            let name = need_str(input, "name")?.to_string();
            let w = edit(s, action, json!({"name": name}), |d| remove_by(&mut d.parameters, &name, |p| &p.name, "parameter"))?;
            Ok(done(s, &format!("{name} removed"), w))
        }
        "put_part" => {
            let part: PartDoc = serde_json::from_value(need(input, "part")?.clone()).map_err(|e| anyhow!("part: {e}"))?;
            let id = part.id.clone();
            let w = edit(s, action, json!({"part": id}), |d| {
                let added = upsert(&mut d.parts, part, |p| &p.id);
                let _ = added;
                Ok(())
            })?;
            Ok(done(s, &format!("part {id} saved"), w))
        }
        "remove_part" => {
            let id = need_str(input, "id")?.to_string();
            let w = edit(s, action, json!({"part": id}), |d| {
                if let Some(a) = d.root()
                    && let Some(o) = a.occurrences.iter().find(|o| o.component == format!("part:{id}"))
                {
                    bail!("occurrence `{}` is of this part; remove it first", o.id);
                }
                remove_by(&mut d.parts, &id, |p| &p.id, "part")
            })?;
            Ok(done(s, &format!("part {id} removed"), w))
        }
        "add_feature" | "update_feature" | "remove_feature" => {
            let part = need_str(input, "part")?.to_string();
            let what = match action {
                "add_feature" => need(input, "feature")?.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                _ => need_str(input, "id")?.to_string(),
            };
            let (feature, changes, before) = (input.get("feature").cloned(), input.get("changes").cloned(), input.get("before").and_then(Value::as_str).map(String::from));
            let w = edit(s, action, json!({"part": part, "feature": what}), |d| {
                let p = d.part_mut(&part).ok_or_else(|| anyhow!("there is no part `{part}`; put_part makes one"))?;
                let at = p.features.iter().position(|f| f.get("id").and_then(Value::as_str) == Some(what.as_str()));
                match action {
                    "add_feature" => {
                        let f = feature.context("`feature` is needed")?;
                        if at.is_some() {
                            bail!("part `{part}` already has a feature `{what}`; use update_feature");
                        }
                        match before {
                            Some(b) => {
                                let i = p.features.iter().position(|f| f.get("id").and_then(Value::as_str) == Some(b.as_str())).ok_or_else(|| anyhow!("there is no feature `{b}` to put it before"))?;
                                p.features.insert(i, f);
                            }
                            None => p.features.push(f),
                        }
                    }
                    "update_feature" => {
                        let i = at.ok_or_else(|| anyhow!("part `{part}` has no feature `{what}`"))?;
                        match (feature, changes) {
                            (Some(f), _) => p.features[i] = f,
                            (None, Some(Value::Object(c))) => {
                                for (k, v) in c {
                                    p.features[i][k] = v;
                                }
                            }
                            _ => bail!("update_feature needs `feature` (the whole feature) or `changes` (fields to change)"),
                        }
                    }
                    _ => {
                        let i = at.ok_or_else(|| anyhow!("part `{part}` has no feature `{what}`"))?;
                        p.features.remove(i);
                    }
                }
                Ok(())
            })?;
            Ok(done(s, &format!("{} {what} in {part}", action.replace('_', " ")), w))
        }
        "put_occurrence" => {
            let o: Occurrence = serde_json::from_value(need(input, "occurrence")?.clone()).map_err(|e| anyhow!("occurrence: {e}"))?;
            let id = o.id.clone();
            let w = edit(s, action, json!({"occurrence": id}), |d| {
                upsert(&mut root_mut(d).occurrences, o, |x| &x.id);
                Ok(())
            })?;
            Ok(done(s, &format!("occurrence {id} placed"), w))
        }
        "put_joint" => {
            let j: JointDoc = serde_json::from_value(need(input, "joint")?.clone()).map_err(|e| anyhow!("joint: {e}"))?;
            let id = j.id.clone();
            let w = edit(s, action, json!({"joint": id}), |d| {
                upsert(&mut root_mut(d).joints, j, |x| &x.id);
                Ok(())
            })?;
            Ok(done(s, &format!("joint {id} set"), w))
        }
        "put_link" => {
            let l: LinkDoc = serde_json::from_value(need(input, "link")?.clone()).map_err(|e| anyhow!("link: {e}"))?;
            let id = l.id.clone();
            let w = edit(s, action, json!({"link": id}), |d| {
                upsert(&mut root_mut(d).links, l, |x| &x.id);
                Ok(())
            })?;
            Ok(done(s, &format!("link {id} set"), w))
        }
        "remove_occurrence" | "remove_joint" | "remove_link" => {
            let id = need_str(input, "id")?.to_string();
            let w = edit(s, action, json!({"id": id}), |d| {
                let a = root_mut(d);
                match action {
                    "remove_occurrence" => {
                        if let Some(j) = a.joints.iter().find(|j| j.a.occurrence == id || j.b.occurrence == id) {
                            bail!("joint `{}` holds `{id}`; remove it first", j.id);
                        }
                        remove_by(&mut a.occurrences, &id, |x| &x.id, "occurrence")
                    }
                    "remove_joint" => {
                        if let Some(l) = a.links.iter().find(|l| l.leader == id || l.follower == id) {
                            bail!("link `{}` uses `{id}`; remove it first", l.id);
                        }
                        remove_by(&mut a.joints, &id, |x| &x.id, "joint")
                    }
                    _ => remove_by(&mut a.links, &id, |x| &x.id, "link"),
                }
            })?;
            Ok(done(s, &format!("{} removed", id), w))
        }
        "drive" => {
            let values = need(input, "values")?.as_object().context("`values` maps joint ids to values")?.clone();
            let w = edit(s, action, json!({"values": values}), |d| {
                let a = root_mut(d);
                for (id, v) in &values {
                    let j = a.joints.iter_mut().find(|j| &j.id == id).ok_or_else(|| anyhow!("there is no joint `{id}`"))?;
                    if a.links.iter().any(|l| &l.follower == id) {
                        bail!("joint `{id}` follows a link; drive the joint that leads it");
                    }
                    j.values = match v {
                        Value::Array(list) => list.clone(),
                        one => vec![one.clone()],
                    };
                }
                Ok(())
            })?;
            Ok(done(s, "driven", w))
        }
        "mesh_gears" => mesh_gears(s, input),
        "view" => crate::cad_tool::run(s, &{
            let mut v = input.clone();
            v["action"] = json!("view");
            v
        }),
        "export" => export(s, input),
        "commit" | "log" | "diff" | "checkout" => versions(s, action, input),
        other => bail!("unknown action `{other}`"),
    }
}

// Gears in mesh ---------------------------------------------------------------------------

enum Teeth {
    Gear(gear::GearSpec),
    Rack(gear::RackSpec),
}

/// A gear or rack in its part: the teeth, the centre, the axis, the direction its
/// reference tooth (or pitch line) points, the direction square to that in its plane, and
/// its thickness.
type Toothed = (Teeth, [f64; 3], [f64; 3], [f64; 3], [f64; 3], f64);

/// The first gear or rack feature of an occurrence's part: its spec, centre and axis (part
/// coordinates), the direction its reference tooth points, and its thickness.
fn teeth_of(d: &Design, env: &mantis_design::expr::Env, occ: &Occurrence) -> Result<Toothed> {
    let part_id = occ.component.strip_prefix("part:").ok_or_else(|| anyhow!("`{}` is not a part", occ.id))?;
    let part = d.part(part_id).ok_or_else(|| anyhow!("there is no part `{part_id}`"))?;
    let features = feature::resolve_part(part, env).map_err(|e| anyhow!(e))?;
    for f in &features {
        let (teeth, plane, at, angle, thickness) = match f {
            Feature::Gear { gear: g, plane, at, angle, thickness, .. } => (Teeth::Gear(serde_json::from_value(g.clone()).map_err(|e| anyhow!("gear: {e}"))?), plane, at, angle, thickness),
            Feature::Rack { rack, plane, at, angle, thickness, .. } => (Teeth::Rack(serde_json::from_value(rack.clone()).map_err(|e| anyhow!("rack: {e}"))?), plane, at, angle, thickness),
            _ => continue,
        };
        let fr = plane.frame().map_err(|e| anyhow!(e))?;
        let (sn, cs) = angle.to_radians().sin_cos();
        // The direction of the reference tooth (gear) or of the pitch line (rack) in the part.
        let along = [0, 1, 2].map(|k| fr.u[k] * cs + fr.v[k] * sn);
        let across = [0, 1, 2].map(|k| -fr.u[k] * sn + fr.v[k] * cs);
        return Ok((teeth, fr.at(*at), fr.n, along, across, *thickness));
    }
    bail!("part `{part_id}` of `{}` has no gear or rack feature", occ.id)
}

fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn turning_joint<'a>(a: &'a kin::Assembly, occ: &str, kind: JointKind) -> Result<&'a kin::Joint> {
    a.joints.iter().find(|j| j.kind == kind && (j.a.occurrence == occ || j.b.occurrence == occ)).ok_or_else(|| {
        anyhow!("`{occ}` needs a {} joint first: its axle, from the part that holds it, with the anchor on `{occ}` at the gear's centre and its axis along the gear's axis. Then mesh_gears can set the spacing and the link.", if kind == JointKind::Revolute { "revolute" } else { "slider" })
    })
}

fn mesh_gears(s: &mut Session, input: &Value) -> Result<Value> {
    let (a_id, b_id) = (need_str(input, "a")?.to_string(), need_str(input, "b")?.to_string());
    let place = input.get("place").and_then(Value::as_bool).unwrap_or(true);
    let setup = |s: &Session| -> Result<(Design, mantis_design::expr::Env, kin::Assembly, kin::Solved)> {
        let d = s.board.design.clone().context("there is no design yet")?;
        let env = d.env().map_err(|e| anyhow!(e))?;
        let asm = kin::resolve(d.root().context("the design has no assembly")?, &d, &env).map_err(|e| anyhow!(e))?;
        let solved = kin::solve(&asm, &BTreeMap::new()).map_err(|e| anyhow!(e))?;
        Ok((d, env, asm, solved))
    };
    let (d, env, asm, solved) = setup(s)?;
    let occ = |id: &str| d.root().and_then(|r| r.occurrences.iter().find(|o| o.id == id)).cloned().ok_or_else(|| anyhow!("there is no occurrence `{id}`"));
    let (oa, ob) = (occ(&a_id)?, occ(&b_id)?);
    let ga_teeth = teeth_of(&d, &env, &oa)?;
    let gb_teeth = teeth_of(&d, &env, &ob)?;
    let Teeth::Gear(ga) = &ga_teeth.0 else { bail!("`{a_id}` must be the gear that drives; a rack goes second") };
    let pose = |sv: &kin::Solved, id: &str| -> Mat { sv.poses.get(id).copied().unwrap_or(kin::IDENTITY) };
    let (pa, pb) = (pose(&solved, &a_id), pose(&solved, &b_id));
    let wca = kin::apply(&pa, ga_teeth.1);
    let wna = unit(kin::apply_dir(&pa, ga_teeth.2)).unwrap();
    let wnb = unit(kin::apply_dir(&pb, gb_teeth.2)).unwrap();
    if dot(wna, wnb).abs() < 0.9995 {
        bail!("the two gears' axes are {:.1}° apart; spur, helical and rack gears need parallel axes (bevel and worm gears are not in Mantis yet)", dot(wna, wnb).abs().clamp(-1.0, 1.0).acos().to_degrees());
    }
    let rack = matches!(gb_teeth.0, Teeth::Rack(_));
    let ja = turning_joint(&asm, &a_id, JointKind::Revolute)?.clone();
    let jb = turning_joint(&asm, &b_id, if rack { JointKind::Slider } else { JointKind::Revolute })?.clone();
    let mut notes = Vec::new();
    // The faces must overlap along the axis to mesh at all.
    let wcb = kin::apply(&pb, gb_teeth.1);
    let along = dot(sub3(wcb, wca), wna);
    let (b0, b1) = if dot(wnb, wna) > 0.0 { (along, along + gb_teeth.5) } else { (along - gb_teeth.5, along) };
    if b1.min(ga_teeth.5) - b0.max(0.0) <= 0.0 {
        notes.push(format!("the two do not overlap along the axis: `{a_id}` spans 0 to {:.2} mm and `{b_id}` {b0:.2} to {b1:.2} mm from `{a_id}`'s face; move one along the axis", ga_teeth.5));
    }
    // The spacing, from the gear geometry, measured square to the axis.
    let (needed, distance, dir, m) = match &gb_teeth.0 {
        Teeth::Gear(gb) => {
            let m = gear::mesh(ga, gb).map_err(|e| anyhow!(e))?;
            let gap = sub3(wcb, wca);
            let flat = sub3(gap, wna.map(|x| x * dot(gap, wna)));
            let dist = dot(flat, flat).sqrt();
            (m.center_distance, dist, unit(flat).unwrap_or_else(|| feature::square_to(wna)), m)
        }
        Teeth::Rack(rk) => {
            let m = gear::mesh_rack(ga, rk).map_err(|e| anyhow!(e))?;
            // Height of the pinion's centre above the rack's pitch line, along the teeth.
            let up = unit(kin::apply_dir(&pb, gb_teeth.4)).unwrap();
            let h = dot(sub3(wca, wcb), up);
            // Moving the rack by -dir × (needed - h) brings the pitch line to the right height.
            (m.center_distance, h, up.map(|x| -x), m)
        }
    };
    let mut moved = 0.0;
    if place && (distance - needed).abs() > 1e-6 {
        moved = needed - distance;
        move_axle(s, &jb, &b_id, &solved, dir.map(|x| x * moved))?;
    } else if (distance - needed).abs() > 1e-3 {
        notes.push(format!("the centres are {distance:.3} mm apart and need {needed:.3} mm; call again with place true to set it"));
    }
    let (d, _, asm, solved) = setup(s)?;
    let qa = solved.values.get(&ja.id).and_then(|v| v.first()).copied().unwrap_or(0.0);
    // How much the follower moves per degree of the driver, before its sign is known.
    let size = match &gb_teeth.0 {
        Teeth::Gear(_) => m.ratio.abs(),
        Teeth::Rack(_) => std::f64::consts::PI * gear::pitch_diameter(ga) / 360.0,
    };
    let pitch_b = match &gb_teeth.0 {
        Teeth::Gear(gb) => 360.0 / gb.teeth as f64,
        Teeth::Rack(rk) => std::f64::consts::PI * rk.module / rk.helix_angle.to_radians().cos(),
    };
    let pitch_a = 360.0 / ga.teeth as f64;
    // The tooth outlines in each part, as points, and which side of each outline is material.
    let outline = |t: &Toothed| -> Result<(Vec<[f64; 3]>, bool)> {
        let (loops, internal) = match &t.0 {
            Teeth::Gear(g) => (gear::gear_outline(g).map_err(|e| anyhow!(e))?, g.internal),
            Teeth::Rack(r) => (gear::rack_outline(r).map_err(|e| anyhow!(e))?, false),
        };
        // A ring gear's teeth are its hole; anything else's are its outline.
        let toothed = if internal { loops.get(1).cloned().unwrap_or_default() } else { loops[0].clone() };
        let mut flat = Vec::new();
        for seg in &toothed {
            match seg {
                gear::Seg::Line { a, .. } => flat.push(*a),
                gear::Seg::Arc { a, m, .. } => flat.extend([*a, *m]),
                gear::Seg::Spline { pts } => flat.extend(pts[..pts.len().saturating_sub(1)].iter().copied()),
            }
        }
        // Back into the part's 3D coordinates: the plane's u along `along`, v along `across`.
        let pts = flat.iter().map(|q| [0, 1, 2].map(|k| t.1[k] + t.3[k] * q[0] + t.4[k] * q[1])).collect();
        Ok((pts, internal))
    };
    let (la, _) = outline(&ga_teeth)?;
    let (lb, b_internal) = outline(&gb_teeth)?;
    let pitch_point = kin::apply(&pa, ga_teeth.1);
    let window = 3.5 * ga.module + gear::outside_diameter(ga) / 2.0;
    let plane_x = dir;
    let plane_y = feature::cross(wna, plane_x);
    let flat2 = |p: [f64; 3]| [dot(sub3(p, pitch_point), plane_x), dot(sub3(p, pitch_point), plane_y)];
    // How far the teeth cut into each other with the follower at `ratio` × driver + `offset`,
    // summed over a tooth's worth of the driver's turning.
    let clash = |ratio: f64, offset: f64| -> f64 {
        let mut total = 0.0;
        for k in 0..5 {
            let q = qa + pitch_a * k as f64 / 5.0;
            let drive: BTreeMap<String, Vec<f64>> = [(ja.id.clone(), vec![q]), (jb.id.clone(), vec![ratio * q + offset])].into();
            let Ok(sv) = kin::solve(&asm, &drive) else { return f64::MAX };
            let (pa, pb) = (pose(&sv, &a_id), pose(&sv, &b_id));
            let pa2: Vec<[f64; 2]> = la.iter().map(|p| flat2(kin::apply(&pa, *p))).collect();
            let pb2: Vec<[f64; 2]> = lb.iter().map(|p| flat2(kin::apply(&pb, *p))).collect();
            let near = |p: &[f64; 2]| p[0].hypot(p[1]) < window;
            // Driver points in the follower's material, and follower points in the driver's.
            for p in pa2.iter().filter(|p| near(p)) {
                let inside = feature::inside(*p, &pb2);
                if inside != b_internal {
                    total += depth(*p, &pb2);
                }
            }
            for p in pb2.iter().filter(|p| near(p)) {
                if feature::inside(*p, &pa2) {
                    total += depth(*p, &pa2);
                }
            }
        }
        total
    };
    // Try both directions and offsets across one tooth of the follower; keep the middle of
    // the widest run of offsets where nothing clashes.
    let steps = 90;
    let mut best: Option<(f64, f64, f64)> = None;
    for sign in [-1.0, 1.0] {
        let ratio = sign * size;
        let base = solved.values.get(&jb.id).and_then(|v| v.first()).copied().unwrap_or(0.0) - ratio * qa;
        let scores: Vec<f64> = (0..steps).map(|i| clash(ratio, base + pitch_b * i as f64 / steps as f64)).collect();
        let low = scores.iter().copied().fold(f64::MAX, f64::min);
        // The longest circular run at (nearly) the lowest score.
        let ok: Vec<bool> = scores.iter().map(|x| *x <= low + 1e-6).collect();
        let (mut run_start, mut run_len) = (0, 0);
        for start in 0..steps {
            if ok[start] && !ok[(start + steps - 1) % steps] || (start == 0 && ok.iter().all(|x| *x)) {
                let len = (0..steps).take_while(|k| ok[(start + k) % steps]).count();
                if len > run_len {
                    (run_start, run_len) = (start, len);
                }
            }
        }
        if run_len == 0 {
            continue;
        }
        let middle = base + pitch_b * (run_start as f64 + (run_len as f64 - 1.0) / 2.0) / steps as f64;
        if best.as_ref().is_none_or(|b| low < b.2 - 1e-9) {
            best = Some((ratio, middle, low));
        }
    }
    let (ratio, offset, left) = best.context("could not find a way for the teeth to mesh")?;
    if left > 0.01 {
        notes.push(format!("the teeth still touch by up to {left:.3} mm somewhere in a turn; add backlash or check the centre distance"));
    }
    let offset = offset - pitch_b * ((offset) / pitch_b).round();
    let link = LinkDoc { id: format!("{a_id}-{b_id}"), kind: if rack { LinkKind::RackPinion } else { LinkKind::Gear }, leader: ja.id.clone(), follower: jb.id.clone(), ratio: json!(r6(ratio)), offset: json!(r6(offset)) };
    let _ = d;
    edit(s, "mesh_gears", json!({"a": a_id, "b": b_id}), |d| {
        let a = root_mut(d);
        a.links.retain(|l| l.follower != jb.id);
        upsert(&mut a.links, link.clone(), |x| &x.id);
        Ok(())
    })?;
    let mut v = done(s, &format!("{a_id} meshes with {b_id}"), Vec::new());
    v["mesh"] = json!({
        "center_distance_mm": r3(needed), "was_mm": r3(distance), "moved_b_mm": r3(moved),
        "ratio": r6(ratio), "ratio_units": if rack { "mm of rack per degree" } else { "degrees per degree" },
        "contact_ratio": r3(m.contact_ratio), "backlash_mm": r3(m.backlash), "operating_pressure_angle": r3(m.operating_pressure_angle),
        "link": link.id, "warnings": m.warnings, "notes": notes,
    });
    Ok(v)
}

/// How far a point lies from the nearest edge of a polygon.
fn depth(p: [f64; 2], poly: &[[f64; 2]]) -> f64 {
    let mut best = f64::MAX;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / (dx * dx + dy * dy).max(1e-12)).clamp(0.0, 1.0);
        best = best.min((a[0] + t * dx - p[0]).hypot(a[1] + t * dy - p[1]));
    }
    best
}

fn r6(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}

/// Move the axle `j` of occurrence `on` by `by` (assembly mm), by moving its anchor on the
/// part that holds it.
fn move_axle(s: &mut Session, j: &kin::Joint, on: &str, solved: &kin::Solved, by: [f64; 3]) -> Result<()> {
    let (holder, holder_is_a) = if j.b.occurrence == on { (&j.a.occurrence, true) } else { (&j.b.occurrence, false) };
    let hp = solved.poses.get(holder).copied().unwrap_or(kin::IDENTITY);
    let local = kin::apply_dir(&kin::inverse(&hp), by);
    let id = j.id.clone();
    edit(s, "move_axle", json!({"joint": id, "by": by}), |d| {
        let jd = root_mut(d).joints.iter_mut().find(|x| x.id == id).ok_or_else(|| anyhow!("there is no joint `{id}`"))?;
        let anchor = if holder_is_a { &mut jd.a } else { &mut jd.b };
        let env = Default::default();
        let now = mantis_design::vec3(&anchor.origin, &env, "anchor").unwrap_or([0.0; 3]);
        let had_expr = anchor.origin.iter().any(|v| v.is_string());
        if had_expr {
            // Keep the expressions and add the shift to them.
            anchor.origin = anchor.origin.iter().zip(local).map(|(v, dl)| match v {
                Value::String(e) => json!(format!("={} + {}", e.trim_start_matches('='), r6(dl))),
                n => json!(r6(n.as_f64().unwrap_or(0.0) + dl)),
            }).collect();
        } else {
            anchor.origin = (0..3).map(|k| json!(r6(now[k] + local[k]))).collect();
        }
        Ok(())
    })?;
    Ok(())
}

// Export ------------------------------------------------------------------------------------

fn export_dir(s: &Session) -> std::path::PathBuf {
    let name: String = s.board.name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    let base = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir).join("Mantis").join("Exports");
    base.join(if name.trim_matches('-').is_empty() { "design".to_string() } else { name })
}

/// The board as a mass for a robot description: FR-4 at its size, centred on its outline.
fn board_mass(s: &Session) -> mantis_design::robot::MassProps {
    use mantis_core::geom::to_mm;
    let (w, h, t) = (to_mm(s.board.outline.w), to_mm(s.board.outline.h), to_mm(s.board.stackup.thickness));
    let mass = w * h * t * 1e-9 * 1850.0;
    let k = mass / 12.0 * 1e-6;
    mantis_design::robot::MassProps { volume_mm3: w * h * t, mass_kg: mass, com_mm: [w / 2.0, h / 2.0, -t / 2.0], inertia: [k * (h * h + t * t), k * (w * w + t * t), k * (w * w + h * h), 0.0, 0.0, 0.0] }
}

fn bundle(s: &Session) -> Bundle {
    let mut pcb = serde_json::to_value(&s.board).unwrap_or(Value::Null);
    if let Some(o) = pcb.as_object_mut() {
        o.remove("design");
        o.remove("cad");
        o.remove("log");
    }
    Bundle {
        name: s.board.name.clone(),
        design: s.board.design.clone().unwrap_or_default(),
        pcb: Some(pcb),
        program: s.board.cad.as_ref().map(|c| json!({"code": c.code, "params": c.params, "why": c.why})),
    }
}

fn export(s: &mut Session, input: &Value) -> Result<Value> {
    let format = need_str(input, "format")?;
    let dir = export_dir(s);
    std::fs::create_dir_all(&dir).with_context(|| format!("making {}", dir.display()))?;
    let mut written = Vec::new();
    let mut warnings = Vec::new();
    match format {
        "urdf" | "mjcf" => {
            let (d, b) = built(s).context("there is no design yet")?;
            let name: String = s.board.name.chars().filter(|c| c.is_alphanumeric() || *c == '_').collect();
            let (r, files, w) = build::robot(if name.is_empty() { "robot" } else { &name }, &d, &b, Some(board_mass(s))).map_err(|e| anyhow!(e))?;
            warnings = w;
            let mesh_dir = dir.join("meshes");
            std::fs::create_dir_all(&mesh_dir)?;
            for f in &files {
                std::fs::write(mesh_dir.join(&f.name), &f.bytes)?;
                written.push(format!("meshes/{}", f.name));
            }
            let (text, file) = if format == "urdf" { (mantis_design::robot::urdf(&r, "meshes"), "robot.urdf") } else { (mantis_design::robot::mjcf(&r, "meshes"), "robot.xml") };
            std::fs::write(dir.join(file), text.map_err(|e| anyhow!(e))?)?;
            written.push(file.to_string());
            let joints: Vec<Value> = r.joints.iter().map(|j| json!({"name": j.name, "kind": j.kind, "parent": j.parent, "child": j.child})).collect();
            let mass: f64 = r.links.iter().map(|l| l.mass.mass_kg).sum();
            return Ok(json!({"summary": format!("{file} · {} links · {:.0} g", r.links.len(), mass * 1000.0), "folder": dir.display().to_string(), "files": written, "joints": joints, "couplings": r.couplings.len(), "total_mass_g": r3(mass * 1000.0), "warnings": warnings, "note": "Masses take each part as solid at its material's density; a printed part with infill is lighter."}));
        }
        "step" => {
            let (_, b) = built(s).context("there is no design yet")?;
            for (id, p) in &b.parts {
                if let Some(step) = &p.step {
                    std::fs::write(dir.join(format!("{id}.step")), step)?;
                    written.push(format!("{id}.step"));
                } else {
                    warnings.push(format!("`{id}` has no solid to export"));
                }
            }
        }
        "files" => {
            let out = dir.join("design");
            let files = files::to_files(&bundle(s));
            for (path, text) in &files {
                let p = out.join(path);
                std::fs::create_dir_all(p.parent().unwrap())?;
                std::fs::write(&p, text)?;
                written.push(format!("design/{path}"));
            }
        }
        other => bail!("unknown export format `{other}`; use urdf, mjcf, step or files"),
    }
    Ok(json!({"summary": format!("{} files", written.len()), "folder": dir.display().to_string(), "files": written, "warnings": warnings}))
}

// Versions ----------------------------------------------------------------------------------

fn versions(s: &mut Session, action: &str, input: &Value) -> Result<Value> {
    let place = s.place.clone().context("this design is not in a project in the store, so it has no versions")?;
    let store = &place.store;
    let project = &place.project;
    match action {
        "commit" => {
            let message = need_str(input, "message")?;
            let r = store.commit(project, message, &files::to_files(&bundle(s)))?;
            Ok(json!({"summary": format!("version {}", r.number), "version": r.number, "files": r.files, "message": r.message}))
        }
        "log" => {
            let list = store.revisions(project)?;
            Ok(json!({"summary": format!("{} versions", list.len()), "versions": list.iter().map(|r| json!({"version": r.number, "message": r.message, "at": r.at, "files": r.files})).collect::<Vec<_>>()}))
        }
        "diff" => {
            let list = store.revisions(project)?;
            let from_n = input.get("from").and_then(Value::as_u64).or(list.first().map(|r| r.number));
            let from = match from_n {
                Some(n) => store.revision_files(project, n)?,
                None => BTreeMap::new(),
            };
            let to = match input.get("to").and_then(Value::as_u64) {
                Some(n) => store.revision_files(project, n)?,
                None => files::to_files(&bundle(s)),
            };
            let changes = files::diff(&from, &to);
            Ok(json!({"summary": format!("{} files changed", changes.len()), "from": from_n, "to": input.get("to").cloned().unwrap_or(json!("now")), "changes": changes}))
        }
        _ => {
            let n = input.get("version").and_then(Value::as_u64).context("`version` is needed")?;
            let b = files::from_files(&store.revision_files(project, n)?).map_err(|e| anyhow!(e))?;
            s.edit(|board, _| {
                if let Some(pcb) = &b.pcb {
                    // The edit log is history, not design, so versions leave it out.
                    let mut pcb = pcb.clone();
                    if let Some(o) = pcb.as_object_mut() {
                        o.entry("log").or_insert(json!([]));
                    }
                    let mut restored: mantis_core::Board = serde_json::from_value(pcb).context("that version's board cannot be read")?;
                    restored.log = std::mem::take(&mut board.log);
                    *board = restored;
                }
                board.design = Some(b.design.clone());
                board.cad = match &b.program {
                    Some(p) => Some(serde_json::from_value(p.clone()).context("that version's CAD program cannot be read")?),
                    None => None,
                };
                board.record("claude", "checkout", json!({"version": n}));
                Ok(())
            })?;
            let mut v = done(s, &format!("version {n} brought back"), Vec::new());
            v["note"] = json!("This is one undoable step; the design as it was before is not lost until you commit over it.");
            Ok(v)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mantis_core::Board;

    fn session() -> Session {
        Session::new(Board::new("Gearbox", 80.0, 60.0), None)
    }

    fn call(s: &mut Session, v: Value) -> Value {
        run(s, &v).unwrap_or_else(|e| panic!("{v}: {e:#}"))
    }

    #[test]
    fn a_part_is_edited_feature_by_feature_and_follows_its_parameters() {
        let mut s = session();
        call(&mut s, json!({"action": "set_parameter", "name": "thick", "value": 5}));
        call(&mut s, json!({"action": "put_part", "part": {"id": "plate", "name": "Plate", "material": "PETG", "features": [
            {"type": "sketch", "id": "s", "entities": [{"type": "rect", "w": 40, "h": 30}]},
            {"type": "extrude", "id": "e", "sketch": "s", "distance": "=thick"},
        ]}}));
        let v = call(&mut s, json!({"action": "get"}));
        assert!((v["parts"][0]["volume_cm3"].as_f64().unwrap() - 6.0).abs() < 1e-6, "{v}");
        call(&mut s, json!({"action": "set_parameter", "name": "thick", "value": "=2 * 5 mm"}));
        let v = call(&mut s, json!({"action": "add_feature", "part": "plate", "feature": {"type": "hole", "id": "h", "plane": {"plane": "xy", "offset": "=thick"}, "at": [[0, 0]], "d": 10}}));
        let want = (1200.0 - std::f64::consts::PI * 25.0) * 10.0 / 1000.0;
        assert!((v["parts"][0]["volume_cm3"].as_f64().unwrap() - want).abs() < 1e-3, "{v}");
        // A bad expression is refused and changes nothing.
        let e = run(&mut s, &json!({"action": "update_feature", "part": "plate", "id": "e", "changes": {"distance": "=nope"}})).unwrap_err().to_string();
        assert!(e.contains("no parameter `nope`") && e.contains("Nothing was changed"), "{e}");
        // A kernel failure is kept and named.
        let v = call(&mut s, json!({"action": "add_feature", "part": "plate", "feature": {"type": "fillet", "id": "big", "edges": "|z", "r": 40}}));
        assert_eq!(v["parts"][0]["error"]["feature"], "big");
        assert!(s.undo());
        let v = call(&mut s, json!({"action": "get"}));
        assert!(v["parts"][0]["error"].is_null());
    }

    #[test]
    fn two_gears_on_axles_are_put_in_mesh_and_turn_together() {
        let mut s = session();
        let gear = |id: &str, teeth: u32| json!({"action": "put_part", "part": {"id": id, "name": id, "features": [{"type": "gear", "id": "g", "gear": {"module": 1.5, "teeth": teeth, "bore": 5}, "thickness": 6}]}});
        call(&mut s, gear("small", 12));
        call(&mut s, gear("big", 30));
        call(&mut s, json!({"action": "put_part", "part": {"id": "frame", "name": "Frame", "features": [{"type": "primitive", "id": "b", "shape": "box", "min": [-10, -20, -4], "max": [60, 20, -1]}]}}));
        call(&mut s, json!({"action": "put_occurrence", "occurrence": {"id": "frame", "component": "part:frame", "grounded": true}}));
        call(&mut s, json!({"action": "put_occurrence", "occurrence": {"id": "pinion", "component": "part:small"}}));
        call(&mut s, json!({"action": "put_occurrence", "occurrence": {"id": "wheel", "component": "part:big"}}));
        call(&mut s, json!({"action": "put_joint", "joint": {"id": "axle1", "kind": "revolute", "a": {"occurrence": "frame", "origin": [0, 0, 0]}, "b": {"occurrence": "pinion"}}}));
        call(&mut s, json!({"action": "put_joint", "joint": {"id": "axle2", "kind": "revolute", "a": {"occurrence": "frame", "origin": [20, 0, 0]}, "b": {"occurrence": "wheel"}}}));
        let v = call(&mut s, json!({"action": "mesh_gears", "a": "pinion", "b": "wheel"}));
        assert!((v["mesh"]["center_distance_mm"].as_f64().unwrap() - 31.5).abs() < 1e-9, "{v}");
        assert!((v["mesh"]["ratio"].as_f64().unwrap() + 0.4).abs() < 1e-9, "{v}");
        let v = call(&mut s, json!({"action": "drive", "values": {"axle1": 90}}));
        let j: Vec<f64> = v["joints"].as_array().unwrap().iter().find(|j| j["joint"] == "axle2").unwrap()["values"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        let link = s.board.design.as_ref().unwrap().root().unwrap().links[0].clone();
        assert!((j[0] - (-0.4 * 90.0 + link.offset.as_f64().unwrap())).abs() < 1e-3, "{j:?}");
        let wheel = v["occurrences"].as_array().unwrap().iter().find(|o| o["occurrence"] == "wheel").unwrap();
        assert!((wheel["at"][0].as_f64().unwrap() - 31.5).abs() < 1e-6, "{wheel}");
        // The teeth do not run into each other at several angles.
        for deg in [0.0, 7.0, 13.0, 29.0] {
            call(&mut s, json!({"action": "drive", "values": {"axle1": deg}}));
            let asm = mantis_cad::assembly(&s.board).unwrap();
            let (p, w) = (asm.pieces.iter().find(|p| p.name == "pinion").unwrap(), asm.pieces.iter().find(|p| p.name == "wheel").unwrap());
            assert!(overlap(p, w) < 1e-3, "teeth clash at {deg}°");
        }
    }

    /// How deep the two pieces' outlines run into each other in the xy plane, by sampling.
    fn overlap(a: &mantis_core::mech::Piece, b: &mantis_core::mech::Piece) -> f64 {
        let ta = &a.solid.as_ref().unwrap().tris;
        let tb = &b.solid.as_ref().unwrap().tris;
        // Points on a's skin at mid-height, tested inside b's cross-section by ray casting.
        let mid = |t: &[[[f32; 3]; 3]]| t.iter().flatten().map(|p| p[2]).fold(f32::MIN, f32::max) / 2.0;
        let z = mid(ta);
        let section = |t: &[[[f32; 3]; 3]]| -> Vec<([f64; 2], [f64; 2])> {
            let mut segs = Vec::new();
            for tri in t {
                let pts: Vec<[f64; 2]> = (0..3)
                    .filter_map(|i| {
                        let (p, q) = (tri[i], tri[(i + 1) % 3]);
                        if (p[2] - z) * (q[2] - z) < 0.0 {
                            let f = ((z - p[2]) / (q[2] - p[2])) as f64;
                            Some([p[0] as f64 + f * (q[0] - p[0]) as f64, p[1] as f64 + f * (q[1] - p[1]) as f64])
                        } else {
                            None
                        }
                    })
                    .collect();
                if pts.len() == 2 {
                    segs.push((pts[0], pts[1]));
                }
            }
            segs
        };
        let (sa, sb) = (section(ta), section(tb));
        let inside = |p: [f64; 2], segs: &[([f64; 2], [f64; 2])]| segs.iter().filter(|(a, b)| (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0]).count() % 2 == 1;
        let dist = |p: [f64; 2], segs: &[([f64; 2], [f64; 2])]| segs.iter().map(|(a, b)| {
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / (dx * dx + dy * dy).max(1e-12)).clamp(0.0, 1.0);
            ((a[0] + t * dx - p[0]).powi(2) + (a[1] + t * dy - p[1]).powi(2)).sqrt()
        }).fold(f64::MAX, f64::min);
        sa.iter().map(|s| s.0).filter(|p| inside(*p, &sb)).map(|p| dist(p, &sb)).fold(0.0, f64::max)
    }

    #[test]
    fn versions_record_diff_and_bring_back_the_design() {
        use mantis_store::{Api, Db, NewProject, Writer};
        let store: std::sync::Arc<dyn Api> = std::sync::Arc::new(Db::in_memory().unwrap());
        let project = store.create_project(&NewProject { name: "Box".into(), ..Default::default() }).unwrap().id;
        let place = crate::Place { store: store.clone(), writer: Writer::new(store.clone()), project };
        let mut s = Session::at(Board::new("Box", 50.0, 50.0), place);
        call(&mut s, json!({"action": "set_parameter", "name": "w", "value": 30}));
        call(&mut s, json!({"action": "put_part", "part": {"id": "lid", "name": "Lid", "features": [{"type": "primitive", "id": "p", "shape": "box", "min": [0, 0, 0], "max": ["=w", 20, 2]}]}}));
        assert_eq!(call(&mut s, json!({"action": "commit", "message": "First lid"}))["version"], 1);
        call(&mut s, json!({"action": "set_parameter", "name": "w", "value": 45}));
        let d = call(&mut s, json!({"action": "diff"}));
        assert_eq!(d["changes"][0]["details"][0], "parameters `w`.value: 30 → 45", "{d}");
        assert_eq!(call(&mut s, json!({"action": "commit", "message": "Wider"}))["version"], 2);
        assert_eq!(call(&mut s, json!({"action": "log"}))["versions"][1]["message"], "First lid");
        call(&mut s, json!({"action": "checkout", "version": 1}));
        assert_eq!(s.board.design.as_ref().unwrap().parameters[0].value, json!(30));
        assert_eq!(s.board.name, "Box");
    }
}
