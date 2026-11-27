//! A design as files: the form it is versioned, diffed and exported in.
//!
//! ```text
//! mantis.json             format, name and parameters
//! parts/<id>.json         one per part: its feature tree and how it is made
//! assemblies/<id>.json    one per assembly: occurrences, joints and links
//! pcbs/main.json          the circuit board
//! programs/case.js        a CAD program, when the product has one (programs/case.json: its settings)
//! ```
//!
//! Every JSON file is pretty-printed with its keys sorted, so the same design always
//! gives the same bytes and a change shows up as the lines it touched. [`diff`] says what
//! changed in engineering terms: which feature of which part, which joint, which value.

use crate::{AssemblyDoc, Design, FORMAT, Parameter, PartDoc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub type Files = BTreeMap<String, String>;

/// Everything a product is, ready to be written out.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Bundle {
    pub name: String,
    pub design: Design,
    /// The circuit board, as the board document.
    pub pcb: Option<Value>,
    /// A CAD program: `{code, params, why}`.
    pub program: Option<Value>,
}

fn pretty(v: &impl Serialize) -> String {
    // Through Value first, so every object's keys come out sorted.
    let v = serde_json::to_value(v).unwrap_or(Value::Null);
    serde_json::to_string_pretty(&v).unwrap_or_default() + "\n"
}

pub fn to_files(b: &Bundle) -> Files {
    let mut f = Files::new();
    f.insert("mantis.json".into(), pretty(&json!({"format": FORMAT, "name": b.name, "parameters": b.design.parameters})));
    for p in &b.design.parts {
        f.insert(format!("parts/{}.json", p.id), pretty(p));
    }
    for a in &b.design.assemblies {
        f.insert(format!("assemblies/{}.json", a.id), pretty(a));
    }
    if let Some(pcb) = &b.pcb {
        f.insert("pcbs/main.json".into(), pretty(pcb));
    }
    if let Some(prog) = &b.program {
        f.insert("programs/case.js".into(), prog.get("code").and_then(Value::as_str).unwrap_or("").to_string());
        let mut rest = prog.clone();
        if let Some(o) = rest.as_object_mut() {
            o.remove("code");
        }
        f.insert("programs/case.json".into(), pretty(&rest));
    }
    f
}

pub fn from_files(f: &Files) -> Result<Bundle, String> {
    let read = |path: &str| -> Result<Value, String> { serde_json::from_str(f.get(path).ok_or_else(|| format!("{path} is missing"))?).map_err(|e| format!("{path}: {e}")) };
    let head = read("mantis.json")?;
    let format = head.get("format").and_then(Value::as_str).unwrap_or("");
    if format != FORMAT {
        return Err(format!("mantis.json is in format `{format}`, and this Mantis reads `{FORMAT}`"));
    }
    let mut design = Design { parameters: serde_json::from_value::<Vec<Parameter>>(head.get("parameters").cloned().unwrap_or(json!([]))).map_err(|e| format!("mantis.json parameters: {e}"))?, ..Default::default() };
    // Parts and assemblies come back in the order their files sort in, except that the
    // top-level assembly, named in mantis.json when there are several, stays first.
    for (path, text) in f {
        if let Some(rest) = path.strip_prefix("parts/").and_then(|p| p.strip_suffix(".json")) {
            let p: PartDoc = serde_json::from_str(text).map_err(|e| format!("{path}: {e}"))?;
            if p.id != rest {
                return Err(format!("{path} holds part `{}`; a part's file is named after its id", p.id));
            }
            design.parts.push(p);
        } else if let Some(rest) = path.strip_prefix("assemblies/").and_then(|p| p.strip_suffix(".json")) {
            let a: AssemblyDoc = serde_json::from_str(text).map_err(|e| format!("{path}: {e}"))?;
            if a.id != rest {
                return Err(format!("{path} holds assembly `{}`; an assembly's file is named after its id", a.id));
            }
            design.assemblies.push(a);
        }
    }
    if let Some(root) = head.get("root").and_then(Value::as_str)
        && let Some(i) = design.assemblies.iter().position(|a| a.id == root)
    {
        let a = design.assemblies.remove(i);
        design.assemblies.insert(0, a);
    } else if let Some(i) = design.assemblies.iter().position(|a| a.id == "main") {
        let a = design.assemblies.remove(i);
        design.assemblies.insert(0, a);
    }
    let pcb = f.contains_key("pcbs/main.json").then(|| read("pcbs/main.json")).transpose()?;
    let program = match f.get("programs/case.js") {
        Some(code) => {
            let mut rest = if f.contains_key("programs/case.json") { read("programs/case.json")? } else { json!({}) };
            rest["code"] = json!(code);
            Some(rest)
        }
        None => None,
    };
    Ok(Bundle { name: head.get("name").and_then(Value::as_str).unwrap_or("").to_string(), design, pcb, program })
}

/// What happened to one file between two versions.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Change {
    pub path: String,
    /// added, removed or changed.
    pub kind: String,
    /// What changed inside it, a line each, most telling first.
    pub details: Vec<String>,
}

/// The most detail lines given for one file.
const MOST: usize = 24;

pub fn diff(old: &Files, new: &Files) -> Vec<Change> {
    let mut out = Vec::new();
    for (path, text) in new {
        match old.get(path) {
            None => out.push(Change { path: path.clone(), kind: "added".into(), details: summary(path, text) }),
            Some(before) if before != text => {
                let details = if path.ends_with(".json") {
                    match (serde_json::from_str::<Value>(before), serde_json::from_str::<Value>(text)) {
                        (Ok(a), Ok(b)) => {
                            let mut lines = Vec::new();
                            walk("", &a, &b, &mut lines);
                            lines
                        }
                        _ => lines_changed(before, text),
                    }
                } else {
                    lines_changed(before, text)
                };
                let mut details = details;
                if details.len() > MOST {
                    let more = details.len() - MOST;
                    details.truncate(MOST);
                    details.push(format!("… and {more} more"));
                }
                out.push(Change { path: path.clone(), kind: "changed".into(), details });
            }
            _ => {}
        }
    }
    for path in old.keys().filter(|p| !new.contains_key(*p)) {
        out.push(Change { path: path.clone(), kind: "removed".into(), details: Vec::new() });
    }
    out
}

/// What a new file holds, in a line or two.
fn summary(path: &str, text: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return vec![format!("{} lines", text.lines().count())] };
    let count = |k: &str| v.get(k).and_then(Value::as_array).map_or(0, Vec::len);
    if path.starts_with("parts/") {
        let kinds: Vec<&str> = v.get("features").and_then(Value::as_array).map(|fs| fs.iter().filter_map(|f| f.get("type").and_then(Value::as_str)).collect()).unwrap_or_default();
        vec![format!("{}: {}", v.get("name").and_then(Value::as_str).unwrap_or(""), if kinds.is_empty() { "no features".into() } else { kinds.join(", ") })]
    } else if path.starts_with("assemblies/") {
        vec![format!("{} occurrences, {} joints, {} links", count("occurrences"), count("joints"), count("links"))]
    } else if path.starts_with("pcbs/") {
        vec![format!("{} components, {} nets", count("components"), v.get("nets").and_then(Value::as_object).map_or(0, |n| n.len()))]
    } else {
        Vec::new()
    }
}

/// What a list item is called, so changes inside lists read by name.
fn key(v: &Value) -> Option<String> {
    ["id", "name", "refdes"].iter().find_map(|k| v.get(*k).and_then(Value::as_str)).map(|s| s.to_string())
}

fn short(v: &Value) -> String {
    let s = match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    if s.chars().count() > 60 { format!("{}…", s.chars().take(60).collect::<String>()) } else { s }
}

fn walk(path: &str, a: &Value, b: &Value, out: &mut Vec<String>) {
    if a == b || out.len() > MOST * 4 {
        return;
    }
    let here = |p: &str| if p.is_empty() { "the file".to_string() } else { p.to_string() };
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for (k, vb) in y {
                let p = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                match x.get(k) {
                    Some(va) => walk(&p, va, vb, out),
                    None => out.push(format!("{p}: set to {}", short(vb))),
                }
            }
            for k in x.keys().filter(|k| !y.contains_key(*k)) {
                out.push(format!("{}: removed", if path.is_empty() { k.clone() } else { format!("{path}.{k}") }));
            }
        }
        (Value::Array(x), Value::Array(y)) if x.iter().chain(y).all(|v| key(v).is_some()) => {
            // Lists of named things are compared by name, so a reorder or an insert does
            // not read as every item changing.
            let name = |v: &Value| key(v).unwrap();
            let kind = |v: &Value| v.get("type").or(v.get("kind")).and_then(Value::as_str).map(|t| format!(" ({t})")).unwrap_or_default();
            for vb in y {
                let n = name(vb);
                let label = format!("{}{}`{n}`", if path.is_empty() { String::new() } else { format!("{path} ") }, "");
                match x.iter().find(|va| name(va) == n) {
                    Some(va) => walk(&label, va, vb, out),
                    None => out.push(format!("{label}{}: added", kind(vb))),
                }
            }
            for va in x.iter().filter(|va| !y.iter().any(|vb| name(vb) == name(va))) {
                out.push(format!("{}`{}`{}: removed", if path.is_empty() { String::new() } else { format!("{path} ") }, name(va), kind(va)));
            }
            let order = |l: &Vec<Value>| l.iter().map(name).collect::<Vec<_>>();
            let (oa, ob): (Vec<String>, Vec<String>) = (order(x).into_iter().filter(|n| y.iter().any(|v| &name(v) == n)).collect(), order(y).into_iter().filter(|n| x.iter().any(|v| &name(v) == n)).collect());
            if oa != ob {
                out.push(format!("{}: reordered", here(path)));
            }
        }
        _ => out.push(format!("{}: {} → {}", here(path), short(a), short(b))),
    }
}

fn lines_changed(a: &str, b: &str) -> Vec<String> {
    let (x, y): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    // Lines only in one side, counted as a multiset: enough to say how big a change is.
    let mut count: BTreeMap<&str, i64> = BTreeMap::new();
    for l in &x {
        *count.entry(l).or_default() -= 1;
    }
    for l in &y {
        *count.entry(l).or_default() += 1;
    }
    let added: i64 = count.values().filter(|c| **c > 0).sum();
    let removed: i64 = -count.values().filter(|c| **c < 0).sum::<i64>();
    vec![format!("{added} lines added, {removed} removed")]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle() -> Bundle {
        let design: Design = serde_json::from_value(json!({
            "parameters": [{"name": "m", "value": 1.5}],
            "parts": [{"id": "gear-a", "name": "Drive gear", "features": [{"type": "gear", "id": "g", "gear": {"module": "=m", "teeth": 20}, "thickness": 8}, {"type": "fillet", "id": "f1", "edges": ">z", "r": 0.5}]}],
            "assemblies": [{"id": "main", "name": "Box", "occurrences": [{"id": "a", "component": "part:gear-a", "grounded": true}]}],
        }))
        .unwrap();
        Bundle { name: "Gearbox".into(), design, pcb: Some(json!({"name": "Driver", "components": [], "nets": {}})), program: Some(json!({"code": "part('x', box(1,1,1));\n", "params": {}})) }
    }

    #[test]
    fn a_design_round_trips_through_files_byte_for_byte() {
        let b = bundle();
        let files = to_files(&b);
        assert_eq!(files.keys().collect::<Vec<_>>(), ["assemblies/main.json", "mantis.json", "parts/gear-a.json", "pcbs/main.json", "programs/case.js", "programs/case.json"]);
        let back = from_files(&files).unwrap();
        assert_eq!(back, b);
        assert_eq!(to_files(&back), files);
        assert!(files["parts/gear-a.json"].contains("\"module\": \"=m\""));
    }

    #[test]
    fn changes_read_as_engineering_changes() {
        let a = bundle();
        let mut b = a.clone();
        b.design.parameters[0].value = json!(2);
        let part = &mut b.design.parts[0];
        part.features[1]["r"] = json!(1);
        part.features.push(json!({"type": "hole", "id": "bore", "at": [[0, 0]], "d": 5}));
        b.design.parts.push(PartDoc { id: "rack".into(), name: "Rack".into(), material: "PLA".into(), color: String::new(), process: String::new(), why: String::new(), features: vec![] });
        b.program = None;
        let d = diff(&to_files(&a), &to_files(&b));
        let find = |p: &str| d.iter().find(|c| c.path == p).unwrap();
        assert_eq!(find("mantis.json").details, ["parameters `m`.value: 1.5 → 2"]);
        assert_eq!(find("parts/gear-a.json").details, ["features `f1`.r: 0.5 → 1", "features `bore` (hole): added"]);
        assert_eq!(find("parts/rack.json").kind, "added");
        assert_eq!(find("programs/case.js").kind, "removed");
    }
}
