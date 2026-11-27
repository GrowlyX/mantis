//! The Design tab: the product's parametric design as a CAD browser and inspector.
//!
//! Laid out the way Fusion and Onshape lay out theirs. Down the left is the browser:
//! parameters, each part with its features in build order (the timeline), the assembly's
//! occurrences, joints and links, and the design's versions. On the right is the inspector
//! for whatever is selected: a feature's values to edit in place, a joint's sliders, a
//! part's material, a version's changes. Across the top, the selected part's timeline as a
//! strip of steps. Every change is one undoable edit, checked before it is kept, and the
//! 3D view follows.

use super::*;
use super::ui::Ink;
use gpui::{AnyElement, FontWeight, SharedString, div, px};
use mantis_design::feature::Feature;
use mantis_design::files::Change;
use mantis_design::{Design, JointKind, LinkKind};
use mantis_ui::{
    Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, DropdownMenu, Empty, FONT_MONO, Icon, MenuAlign, MenuContent, MenuItem, Slider, Switch, TextInput, Toast, alpha,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// What is selected in the browser.
#[derive(Clone, Debug, PartialEq, Default)]
pub(super) enum Sel {
    #[default]
    None,
    Parameter(String),
    Part(String),
    Feature(String, String),
    Occurrence(String),
    Joint(String),
    Link(String),
    Version(u64),
}

/// The value the in-place field is editing.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Field {
    Parameter(String),
    ParameterName(String),
    PartName(String),
    PartColor(String),
    /// A top-level value of a feature, by part, feature and key.
    Feature(String, String, String),
    /// The value of a sketch's dimension: part, sketch, constraint number.
    Dimension(String, String, usize),
    Occurrence(String, String),
    Joint(String, String),
    Link(String, String),
}

/// The browser's own state, kept in the workspace.
pub(super) struct Browser {
    pub sel: Sel,
    /// Nodes the user has folded shut.
    pub folded: BTreeSet<String>,
    /// Joint values being dragged, shown at once and kept when the dragging pauses.
    pub joint_edits: BTreeMap<String, Vec<f64>>,
    pub joint_generation: u64,
    /// The one field that edits a value in place, and what it is editing.
    pub field: Entity<TextInput>,
    pub editing: Option<Field>,
    pub commit: Entity<TextInput>,
    pub versions: Vec<mantis_store::Revision>,
    /// The changes a selected version would undo, once worked out.
    pub diff: Option<(u64, Vec<Change>)>,
}

impl Browser {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Browser {
        let field = cx.new(|cx| {
            let mut input = TextInput::new("", window, cx);
            input.bare = true;
            input
        });
        let commit = cx.new(|cx| TextInput::new("What changed", window, cx));
        Browser { sel: Sel::None, folded: BTreeSet::new(), joint_edits: BTreeMap::new(), joint_generation: 0, field, editing: None, commit, versions: Vec::new(), diff: None }
    }
}

/// What the background work found out about the design, for the browser to show.
pub(crate) struct CadInfo {
    pub built: mantis_cad::design::DesignBuilt,
    pub clashes: Vec<mantis_cad::design::Clash>,
    pub env: BTreeMap<String, f64>,
    /// The name of each piece of the product's assembly, in order, so a part of the design can
    /// be found in the 3D view.
    pub pieces: Vec<String>,
    /// How many ways the assembly can move, joints counted after links.
    pub mobility: Option<usize>,
    /// How far the product's parts reach: `[x0, y0, z0, x1, y1, z1]`.
    pub extent: Option<[f32; 6]>,
}

/// Work out what the browser shows, off the interface's thread.
pub(crate) fn cad_info(board: &Board) -> Option<CadInfo> {
    let d = board.design.as_ref()?;
    let built = mantis_cad::design::build_design(d, &BTreeMap::new());
    let clashes = mantis_cad::design::clashes(d, &built);
    let asm = mantis_core::mech::build(board);
    let pieces = asm.as_ref().map(|a| a.pieces.iter().map(|p| p.name.clone()).collect()).unwrap_or_default();
    let extent = asm.as_ref().filter(|a| !a.pieces.is_empty()).map(|a| {
        let mut e = [f32::MAX, f32::MAX, f32::MAX, f32::MIN, f32::MIN, f32::MIN];
        for p in &a.pieces {
            let b = p.bounds();
            for k in 0..3 {
                e[k] = e[k].min(b[k] as f32);
                e[k + 3] = e[k + 3].max(b[k + 3] as f32);
            }
        }
        e
    });
    let mobility = built.assembly.as_ref().map(mantis_design::kin::degrees_of_freedom);
    Some(CadInfo { built, clashes, env: d.env().unwrap_or_default(), pieces, mobility, extent })
}

fn feature_icon(kind: &str) -> &'static str {
    match kind {
        "sketch" => "vector-bezier-2",
        "extrude" => "cube-plus",
        "revolve" => "rotate-360",
        "hole" => "circle-dot",
        "fillet" => "border-radius",
        "chamfer" => "border-corners",
        "shell" => "box",
        "primitive" => "cube",
        "gear" | "bevel_gear" | "worm_wheel" => "settings",
        "rack" => "ruler-2",
        "pattern" => "grid-dots",
        "mirror" => "flip-vertical",
        "move" => "arrows-move",
        "sweep" => "route",
        "loft" => "stack-2",
        "sheet" => "fold",
        "worm" => "spiral",
        "pulley" => "circle-dashed",
        "belt" => "infinity",
        _ => "cube",
    }
}

fn joint_icon(kind: JointKind) -> &'static str {
    match kind {
        JointKind::Rigid => "lock",
        JointKind::Revolute => "rotate",
        JointKind::Slider => "arrows-horizontal",
        JointKind::Cylindrical => "cylinder",
        JointKind::Ball => "circle-dot",
        JointKind::Planar => "square-toggle",
    }
}

fn joint_word(kind: JointKind) -> &'static str {
    match kind {
        JointKind::Rigid => "Rigid",
        JointKind::Revolute => "Revolute",
        JointKind::Slider => "Slider",
        JointKind::Cylindrical => "Cylindrical",
        JointKind::Ball => "Ball",
        JointKind::Planar => "Planar",
    }
}

fn link_word(kind: LinkKind) -> &'static str {
    match kind {
        LinkKind::Gear => "Gear",
        LinkKind::RackPinion => "Rack and pinion",
        LinkKind::Screw => "Screw",
        LinkKind::Ratio => "Ratio",
    }
}

/// A number as short as it can be: 6, 2.5, 0.125.
fn num(v: f64) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

/// A value as it is written in the design.
fn written(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.as_f64().map(num).unwrap_or_else(|| n.to_string()),
        other => other.to_string(),
    }
}

/// What a person types, as a design value: an expression, a number, JSON, or a word.
fn typed(text: &str) -> Value {
    let t = text.trim();
    if t.starts_with('=') {
        return json!(t);
    }
    if let Ok(n) = t.parse::<f64>() {
        return json!(n);
    }
    if (t.starts_with(['[', '{', '"']) || t == "true" || t == "false" || t == "null")
        && let Ok(v) = serde_json::from_str(t)
    {
        return v;
    }
    json!(t)
}

/// A joint's anchor as words: "base at (0, −45, −14) along z".
fn anchor_text(v: &Value) -> String {
    let nums = |k: &str| v.get(k).and_then(Value::as_array).map(|a| a.iter().map(written).collect::<Vec<_>>().join(", "));
    let axis = match nums("axis").as_deref() {
        None | Some("0, 0, 1") => String::new(),
        Some("1, 0, 0") => " along x".into(),
        Some("0, 1, 0") => " along y".into(),
        Some(a) => format!(" along ({a})"),
    };
    format!("{} at ({}){axis}", v["occurrence"].as_str().unwrap_or("?"), nums("origin").unwrap_or_else(|| "0, 0, 0".into()))
}

/// A key as a label: `start_offset` reads "Start offset".
fn label(key: &str) -> String {
    let mut s = key.replace('_', " ");
    if let Some(first) = s.get(..1).map(str::to_uppercase) {
        s.replace_range(..1, &first);
    }
    s
}

/// The short description beside a feature in the browser.
fn feature_detail(f: &Feature) -> String {
    use mantis_design::feature::{Extent, Primitive};
    match f {
        Feature::Sketch { entities, curves, plane, .. } => {
            let on = match plane {
                mantis_design::feature::Plane::Named(n) => n.clone(),
                mantis_design::feature::Plane::Offset { plane, offset } => format!("{plane} +{}", num(*offset)),
                mantis_design::feature::Plane::Frame { .. } => "plane".into(),
            };
            {
                let n = entities.len() + curves.len();
                format!("{on} · {n} item{}", if n == 1 { "" } else { "s" })
            }
        }
        Feature::Extrude { distance, extent, .. } => match extent {
            Extent::Through => "through".into(),
            Extent::Symmetric => format!("±{} mm", num(distance / 2.0)),
            Extent::Distance => format!("{} mm", num(*distance)),
        },
        Feature::Revolve { angle, .. } => format!("{}°", num(*angle)),
        Feature::Hole { at, d, .. } => format!("{}× ⌀{}", at.len(), num(*d)),
        Feature::Fillet { r, .. } => format!("R{}", num(*r)),
        Feature::Chamfer { d, .. } => format!("{} mm", num(*d)),
        Feature::Shell { thickness, .. } => format!("{} mm walls", num(*thickness)),
        Feature::Primitive { shape, .. } => match shape {
            Primitive::Box { .. } => "box".into(),
            Primitive::Cylinder { d, h, .. } => format!("⌀{} × {}", num(*d), num(*h)),
            Primitive::Sphere { d, .. } => format!("⌀{}", num(*d)),
        },
        Feature::Gear { gear, .. } => format!("{}T m{}", gear["teeth"].as_f64().map(num).unwrap_or_default(), gear["module"].as_f64().map(num).unwrap_or_else(|| "1".into())),
        Feature::Rack { rack, .. } => format!("{}T m{}", rack["teeth"].as_f64().map(num).unwrap_or_default(), rack["module"].as_f64().map(num).unwrap_or_else(|| "1".into())),
        Feature::Pattern { linear, circular, features, .. } => {
            let n = linear.as_ref().map(|l| l.count).or(circular.as_ref().map(|c| c.count)).unwrap_or(1);
            format!("{n}× {}", if features.is_empty() { "body".to_string() } else { features.join(", ") })
        }
        Feature::Mirror { features, .. } => if features.is_empty() { "body".into() } else { features.join(", ") },
        Feature::Move { .. } => "body".into(),
        Feature::Sweep { path, .. } => match path {
            mantis_design::feature::SweepPath::Helix { helix } => format!("helix {}×", num(helix.turns)),
            mantis_design::feature::SweepPath::Sketch { sketch } => format!("along {sketch}"),
            mantis_design::feature::SweepPath::Points { points } => format!("{} points", points.len()),
        },
        Feature::Loft { sections, .. } => format!("{} sections", sections.len()),
        Feature::Sheet { sheet, .. } => format!("{} mm · {} flanges", sheet["thickness"].as_f64().map(num).unwrap_or_default(), sheet["flanges"].as_array().map_or(0, Vec::len)),
        Feature::BevelGear { bevel, .. } => format!("{}T:{}T m{}", bevel["teeth"].as_f64().map(num).unwrap_or_default(), bevel["mate_teeth"].as_f64().map(num).unwrap_or_default(), bevel["module"].as_f64().map(num).unwrap_or_default()),
        Feature::Worm { worm, .. } => format!("m{} · {} start", worm["module"].as_f64().map(num).unwrap_or_default(), worm["starts"].as_f64().map(num).unwrap_or_else(|| "1".into())),
        Feature::WormWheel { teeth, .. } => format!("{teeth}T"),
        Feature::Pulley { pulley, .. } => format!("{} {}T", pulley["profile"].as_str().unwrap_or(""), pulley["teeth"].as_f64().map(num).unwrap_or_default()),
        Feature::Belt { center_distance, .. } => format!("{} mm centres", num(*center_distance)),
        #[allow(unreachable_patterns)]
        _ => String::new(),
    }
}

/// The features a part can be given from the Design tab, in groups: kind, name, icon.
type MenuGroup = (&'static str, &'static [(&'static str, &'static str, &'static str)]);
const FEATURE_MENU: [MenuGroup; 4] = [
    ("Sketch", &[("sketch", "Sketch", "vector-bezier-2"), ("constrained_sketch", "Constrained sketch", "vector-bezier-2")]),
    ("Create", &[("extrude", "Extrude", "cube-plus"), ("cut", "Cut through", "cube-plus"), ("revolve", "Revolve", "rotate-360"), ("hole", "Hole", "circle-dot")]),
    ("Modify", &[("fillet", "Fillet", "border-radius"), ("chamfer", "Chamfer", "border-corners"), ("shell", "Shell", "box"), ("pattern", "Pattern", "grid-dots"), ("mirror", "Mirror", "flip-vertical")]),
    ("Drive and sheet", &[("gear", "Gear", "settings"), ("pulley", "Pulley", "circle-dashed"), ("sheet", "Sheet metal", "fold")]),
];

impl Workspace {
    /// Change the design as one undoable edit, kept only if the design is still valid.
    fn edit_design(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Design) -> anyhow::Result<()>) {
        self.change(cx, move |b| {
            let mut d = b.design.clone().unwrap_or_default();
            f(&mut d)?;
            d.validate().map_err(|e| anyhow::anyhow!(e))?;
            b.design = Some(d);
            b.record("user", "design", json!({}));
            Ok(())
        });
    }

    fn pick(&mut self, sel: Sel, cx: &mut Context<Self>) {
        self.browser.editing = None;
        // A part or an occurrence is selected in the 3D view too.
        let name = match &sel {
            Sel::Occurrence(o) => Some(o.clone()),
            Sel::Part(p) | Sel::Feature(p, _) => self.design.board.design.as_ref().and_then(|d| d.root().and_then(|r| r.occurrences.iter().find(|o| o.component == format!("part:{p}")).map(|o| o.id.clone())).or(Some(p.clone()))),
            _ => None,
        };
        if let (Some(name), Some(info)) = (name, self.derived.as_ref().and_then(|d| d.cad.as_ref()))
            && let Some(i) = info.pieces.iter().position(|p| *p == name)
        {
            self.view.borrow_mut().selected = Pick::Piece(i);
        }
        if let Sel::Version(n) = sel {
            self.load_diff(n, cx);
        }
        self.browser.sel = sel;
        cx.notify();
    }

    /// Start editing a value in place.
    fn edit_value(&mut self, field: Field, now: String, window: &mut Window, cx: &mut Context<Self>) {
        self.browser.editing = Some(field);
        self.browser.field.update(cx, |i, cx| i.set_text(&now, cx));
        window.focus(&self.browser.field.focus_handle(cx));
        cx.notify();
    }

    /// Keep what was typed into the in-place field.
    pub(super) fn submit_field(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(field) = self.browser.editing.take() else { return };
        let v = typed(&text);
        let t = text.trim().to_string();
        self.edit_design(cx, move |d| {
            match field {
                Field::Parameter(name) => d.parameters.iter_mut().find(|p| p.name == name).ok_or_else(|| anyhow::anyhow!("there is no parameter {name}"))?.value = v,
                Field::ParameterName(name) => {
                    if t.is_empty() {
                        anyhow::bail!("a parameter needs a name");
                    }
                    d.parameters.iter_mut().find(|p| p.name == name).ok_or_else(|| anyhow::anyhow!("there is no parameter {name}"))?.name = t;
                }
                Field::PartName(id) => d.part_mut(&id).ok_or_else(|| anyhow::anyhow!("there is no part {id}"))?.name = t,
                Field::PartColor(id) => d.part_mut(&id).ok_or_else(|| anyhow::anyhow!("there is no part {id}"))?.color = t,
                Field::Feature(part, feature, key) => {
                    let p = d.part_mut(&part).ok_or_else(|| anyhow::anyhow!("there is no part {part}"))?;
                    let f = p.features.iter_mut().find(|f| f["id"] == feature.as_str()).ok_or_else(|| anyhow::anyhow!("there is no feature {feature}"))?;
                    f[key.as_str()] = v;
                }
                Field::Dimension(part, feature, i) => {
                    let p = d.part_mut(&part).ok_or_else(|| anyhow::anyhow!("there is no part {part}"))?;
                    let f = p.features.iter_mut().find(|f| f["id"] == feature.as_str()).ok_or_else(|| anyhow::anyhow!("there is no sketch {feature}"))?;
                    f["constraints"][i]["value"] = v;
                }
                Field::Occurrence(id, key) => {
                    let o = d.root_mut().occurrences.iter_mut().find(|o| o.id == id).ok_or_else(|| anyhow::anyhow!("there is no occurrence {id}"))?;
                    let mut j = serde_json::to_value(&*o)?;
                    j[key.as_str()] = v;
                    *o = serde_json::from_value(j)?;
                }
                Field::Joint(id, key) => {
                    let o = d.root_mut().joints.iter_mut().find(|o| o.id == id).ok_or_else(|| anyhow::anyhow!("there is no joint {id}"))?;
                    let mut j = serde_json::to_value(&*o)?;
                    j[key.as_str()] = v;
                    *o = serde_json::from_value(j)?;
                }
                Field::Link(id, key) => {
                    let o = d.root_mut().links.iter_mut().find(|o| o.id == id).ok_or_else(|| anyhow::anyhow!("there is no link {id}"))?;
                    let mut j = serde_json::to_value(&*o)?;
                    j[key.as_str()] = v;
                    *o = serde_json::from_value(j)?;
                }
            }
            Ok(())
        });
    }

    /// Take a joint position while its slider is dragged; keep it once the dragging pauses.
    fn drag_joint(&mut self, id: String, index: usize, value: f64, count: usize, cx: &mut Context<Self>) {
        let now = self.browser.joint_edits.entry(id).or_insert_with(|| vec![0.0; count]);
        if now.len() < count {
            now.resize(count, 0.0);
        }
        now[index] = value;
        self.browser.joint_generation += 1;
        let generation = self.browser.joint_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(90)).await;
            let _ = this.update(cx, |this, cx| {
                if this.browser.joint_generation == generation {
                    let edits = std::mem::take(&mut this.browser.joint_edits);
                    this.edit_design(cx, move |d| {
                        for (id, values) in &edits {
                            if let Some(j) = d.root_mut().joints.iter_mut().find(|j| &j.id == id) {
                                j.values = values.iter().map(|v| json!((v * 1000.0).round() / 1000.0)).collect();
                            }
                        }
                        Ok(())
                    });
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn new_part(&mut self, cx: &mut Context<Self>) {
        let taken: Vec<String> = self.design.board.design.as_ref().map(|d| d.parts.iter().map(|p| p.id.clone()).collect()).unwrap_or_default();
        let id = (1..).map(|n| format!("part-{n}")).find(|i| !taken.contains(i)).unwrap();
        let (part_id, made) = (id.clone(), id.clone());
        self.edit_design(cx, move |d| {
            d.parts.push(serde_json::from_value(json!({
                "id": part_id, "name": format!("Part {}", part_id.trim_start_matches("part-")), "material": "PETG",
                "features": [
                    {"type": "sketch", "id": "sketch-1", "plane": "xy", "entities": [{"type": "rect", "w": 40, "h": 30, "r": 3}]},
                    {"type": "extrude", "id": "extrude-1", "sketch": "sketch-1", "distance": 6},
                ],
            }))?);
            Ok(())
        });
        self.pick(Sel::Part(made), cx);
    }

    /// Add a feature of this kind to a part, with values that build at once and refer to the
    /// part's latest sketch, then select it so its values can be set.
    fn add_feature(&mut self, part: String, kind: &'static str, cx: &mut Context<Self>) {
        let Some(p) = self.design.board.design.as_ref().and_then(|d| d.part(&part)).cloned() else { return };
        let taken: Vec<String> = p.features.iter().filter_map(|f| f["id"].as_str().map(String::from)).collect();
        let id = (1..).map(|n| format!("{}-{n}", kind.replace('_', "-"))).find(|i| !taken.contains(i)).unwrap();
        let last_sketch = p.features.iter().rev().find(|f| f["type"] == "sketch").and_then(|f| f["id"].as_str()).map(String::from);
        let last_shape = p.features.iter().rev().find(|f| matches!(f["type"].as_str(), Some("extrude" | "revolve" | "hole" | "primitive" | "gear" | "sweep" | "loft"))).and_then(|f| f["id"].as_str()).map(String::from);
        let feature = match kind {
            "sketch" => json!({"type": "sketch", "id": id, "plane": "xy", "entities": [{"type": "rect", "w": 20, "h": 20}]}),
            "constrained_sketch" => json!({"type": "sketch", "id": id, "plane": "xy",
                "points": [{"id": "p1", "x": 0, "y": 0}, {"id": "p2", "x": 30, "y": 0}, {"id": "p3", "x": 30, "y": 20}, {"id": "p4", "x": 0, "y": 20}],
                "curves": [{"type": "line", "id": "l1", "a": "p1", "b": "p2"}, {"type": "line", "id": "l2", "a": "p2", "b": "p3"}, {"type": "line", "id": "l3", "a": "p3", "b": "p4"}, {"type": "line", "id": "l4", "a": "p4", "b": "p1"}],
                "constraints": [{"type": "fix", "point": "p1", "x": 0, "y": 0}, {"type": "horizontal", "line": "l1"}, {"type": "horizontal", "line": "l3"}, {"type": "vertical", "line": "l2"}, {"type": "vertical", "line": "l4"},
                    {"type": "length", "line": "l1", "value": 30, "id": "width"}, {"type": "length", "line": "l2", "value": 20, "id": "height"}]}),
            "extrude" => json!({"type": "extrude", "id": id, "sketch": last_sketch.clone().unwrap_or_default(), "distance": 5}),
            "cut" => json!({"type": "extrude", "id": id, "sketch": last_sketch.clone().unwrap_or_default(), "extent": "through", "operation": "cut"}),
            "revolve" => json!({"type": "revolve", "id": id, "sketch": last_sketch.clone().unwrap_or_default(), "axis": [[0, 0], [0, 1]], "angle": 360}),
            "hole" => json!({"type": "hole", "id": id, "plane": {"plane": "xy", "offset": 100}, "at": [[0, 0]], "d": 3.4}),
            "fillet" => json!({"type": "fillet", "id": id, "edges": "|z", "r": 1}),
            "chamfer" => json!({"type": "chamfer", "id": id, "edges": ">z", "d": 0.5}),
            "shell" => json!({"type": "shell", "id": id, "thickness": 1.6, "open": ">z"}),
            "gear" => json!({"type": "gear", "id": id, "gear": {"module": 1, "teeth": 20, "bore": 4}, "thickness": 6}),
            "pulley" => json!({"type": "pulley", "id": id, "pulley": {"profile": "GT2", "teeth": 20, "belt_width": 6, "bore": 5}}),
            "sheet" => json!({"type": "sheet", "id": id, "sheet": {"thickness": 1.5, "outline": [[0, 0], [60, 0], [60, 40], [0, 40]], "flanges": [{"edge": 0, "length": 20}, {"edge": 2, "length": 20}]}}),
            "pattern" => json!({"type": "pattern", "id": id, "features": last_shape.clone().map(|s| vec![s]).unwrap_or_default(), "circular": {"count": 6}}),
            "mirror" => json!({"type": "mirror", "id": id, "features": last_shape.clone().map(|s| vec![s]).unwrap_or_default(), "normal": [1, 0, 0]}),
            _ => return,
        };
        if matches!(kind, "extrude" | "cut" | "revolve") && last_sketch.is_none() {
            Toast::error("Draw a sketch first").description("An extrude or a revolve takes the regions of a sketch before it.").show(cx);
            return;
        }
        let (pid, fid) = (part.clone(), id.clone());
        self.edit_design(cx, move |d| {
            d.part_mut(&pid).ok_or_else(|| anyhow::anyhow!("there is no part {pid}"))?.features.push(feature);
            Ok(())
        });
        self.pick(Sel::Feature(part, fid), cx);
    }

    /// The menu of features a part can be given.
    fn feature_menu(&self, part: &str, cx: &mut Context<Self>) -> AnyElement {
        let mut menu = MenuContent::new();
        for (gi, (group, items)) in FEATURE_MENU.iter().enumerate() {
            if gi > 0 {
                menu = menu.separator();
            }
            menu = menu.label(*group);
            for (kind, name, icon) in items.iter() {
                let (part, kind) = (part.to_string(), *kind);
                let act = on(cx, move |this, _: (), _, cx| this.add_feature(part.clone(), kind, cx));
                menu = menu.item(MenuItem::new(*name).icon(icon).on_select(move |w, cx| act((), w, cx)));
            }
        }
        DropdownMenu::new("add-feature", menu).align(MenuAlign::End).trigger(Button::new("add-feature-trigger", "Feature").variant(ButtonVariant::Ghost).size(ButtonSize::Sm).icon_start("plus")).into_any_element()
    }

    fn new_parameter(&mut self, cx: &mut Context<Self>) {
        let taken: Vec<String> = self.design.board.design.as_ref().map(|d| d.parameters.iter().map(|p| p.name.clone()).collect()).unwrap_or_default();
        let name = (1..).map(|n| format!("size{n}")).find(|i| !taken.contains(i)).unwrap();
        let made = name.clone();
        self.edit_design(cx, move |d| {
            d.parameters.push(mantis_design::Parameter { name, value: json!(10), note: String::new() });
            Ok(())
        });
        self.pick(Sel::Parameter(made), cx);
    }

    /// The versions of the design, read again from the store.
    pub(super) fn refresh_versions(&mut self, cx: &mut Context<Self>) {
        let (store, project) = (self.store.clone(), self.project.clone());
        let work = cx.background_executor().spawn(async move { store.api.revisions(&project) });
        cx.spawn(async move |this, cx| {
            if let Ok(list) = work.await {
                let _ = this.update(cx, |this, cx| {
                    this.browser.versions = list;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn commit_version(&mut self, cx: &mut Context<Self>) {
        let message = self.browser.commit.read(cx).text().trim().to_string();
        if message.is_empty() {
            Toast::error("Say what changed").description("A version needs a message.").show(cx);
            return;
        }
        let files = mantis_design::files::to_files(&mantis_agent::design_tool::bundle_of(&self.design.board));
        let (store, project) = (self.store.clone(), self.project.clone());
        let work = cx.background_executor().spawn(async move { store.api.commit(&project, &message, &files) });
        cx.spawn(async move |this, cx| {
            let done = work.await;
            let _ = this.update(cx, |this, cx| {
                match done {
                    Ok(r) => {
                        Toast::success(format!("Version {}", r.number)).description(r.message.clone()).show(cx);
                        this.browser.commit.update(cx, |i, cx| i.clear(cx));
                    }
                    Err(e) => drop(Toast::error("Could not save a version").description(format!("{e:#}")).show(cx)),
                }
                this.refresh_versions(cx);
            });
        })
        .detach();
    }

    fn load_diff(&mut self, n: u64, cx: &mut Context<Self>) {
        let now = mantis_design::files::to_files(&mantis_agent::design_tool::bundle_of(&self.design.board));
        let (store, project) = (self.store.clone(), self.project.clone());
        let work = cx.background_executor().spawn(async move { store.api.revision_files(&project, n).map(|then| mantis_design::files::diff(&then, &now)) });
        cx.spawn(async move |this, cx| {
            if let Ok(changes) = work.await {
                let _ = this.update(cx, |this, cx| {
                    this.browser.diff = Some((n, changes));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn restore_version(&mut self, n: u64, cx: &mut Context<Self>) {
        let (store, project) = (self.store.clone(), self.project.clone());
        let work = cx.background_executor().spawn(async move { store.api.revision_files(&project, n) });
        cx.spawn(async move |this, cx| {
            let files = work.await;
            let _ = this.update(cx, |this, cx| match files.map_err(|e| e.to_string()).and_then(|f| mantis_design::files::from_files(&f)) {
                Ok(bundle) => {
                    this.change(cx, move |b| mantis_agent::design_tool::restore(b, &bundle));
                    Toast::success(format!("Version {n} brought back")).description("Undo takes it back again.").show(cx);
                }
                Err(e) => drop(Toast::error("Could not bring that version back").description(e).show(cx)),
            });
        })
        .detach();
    }

    fn export_design(&mut self, format: &'static str, cx: &mut Context<Self>) {
        let session = self.session.clone();
        let toast = Toast::loading("Exporting").show(cx);
        let work = cx.background_executor().spawn(async move {
            let mut s = session.lock().map_err(|_| anyhow::anyhow!("the design is busy"))?;
            mantis_agent::design_tool::run(&mut s, &json!({"action": "export", "format": format}))
        });
        cx.spawn(async move |_, cx| {
            let out = work.await;
            let _ = cx.update(|cx| match out {
                Ok(v) => {
                    let folder = v["folder"].as_str().unwrap_or_default().to_string();
                    Toast::success(v["summary"].as_str().unwrap_or("Exported").to_string())
                        .description(folder.clone())
                        .action("Show", move |_, cx| cx.reveal_path(std::path::Path::new(&folder)))
                        .replace(toast, cx);
                }
                Err(e) => Toast::error("Could not export").description(format!("{e:#}")).replace(toast, cx),
            });
        })
        .detach();
    }

    // Drawing ---------------------------------------------------------------------------

    /// One row of the browser.
    #[allow(clippy::too_many_arguments)]
    fn tree_row(&self, id: SharedString, depth: usize, icon: &'static str, title: String, detail: String, selected: bool, faded: bool, failed: bool, fold: Option<(String, bool)>, sel: Sel, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let chevron = fold.as_ref().map(|(key, open)| {
            let key = key.clone();
            div()
                .id(SharedString::from(format!("fold-{id}")))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(16.))
                .rounded(px(4.))
                .hover(|s| s.bg(ink.hover))
                .child(Icon::new(if *open { "chevron-down" } else { "chevron-right" }).size(px(12.)).color(ink.ink3))
                .on_click(click(cx, move |this, _, cx| {
                    if !this.browser.folded.remove(&key) {
                        this.browser.folded.insert(key.clone());
                    }
                    cx.notify();
                }))
        });
        div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .h(px(28.))
            .pl(px(6. + depth as f32 * 14.))
            .pr(px(8.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(selected, |d| d.bg(alpha(ink.primary, 0.14)))
            .when(!selected, |d| d.hover(|s| s.bg(ink.hover)))
            .child(match chevron {
                Some(c) => c.into_any_element(),
                None => div().flex_none().w(px(16.)).into_any_element(),
            })
            .child(Icon::new(icon).size(px(14.)).color(if failed { ink.destructive } else if selected { ink.ink } else { ink.ink2 }))
            .child(div().flex_1().min_w_0().truncate().when(faded, |d| d.text_color(ink.ink3).line_through()).when(failed, |d| d.text_color(ink.destructive)).child(SharedString::from(title)))
            .when(!detail.is_empty(), |d| d.child(div().flex_none().max_w(px(140.)).truncate().font_family(FONT_MONO).text_xs().text_color(ink.ink3).child(SharedString::from(detail))))
            .when(failed, |d| d.child(Icon::new("alert-octagon").size(px(13.)).color(ink.destructive)))
            .on_click(click(cx, move |this, _, cx| this.pick(sel.clone(), cx)))
            .into_any_element()
    }

    fn section(&self, key: &str, icon: &'static str, title: &str, count: usize, action: Option<AnyElement>, cx: &mut Context<Self>) -> (AnyElement, bool) {
        let ink = Ink::of(cx);
        let open = !self.browser.folded.contains(key);
        let fold = key.to_string();
        let head = div()
            .id(SharedString::from(format!("section-{key}")))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .h(px(30.))
            .px(px(6.))
            .mt(px(6.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|s| s.bg(ink.hover2))
            .child(Icon::new(if open { "chevron-down" } else { "chevron-right" }).size(px(12.)).color(ink.ink3))
            .child(Icon::new(icon).size(px(14.)).color(ink.ink2))
            .child(div().flex_1().min_w_0().font_weight(FontWeight::MEDIUM).child(SharedString::from(title.to_string())))
            .child(div().flex_none().font_family(FONT_MONO).text_xs().text_color(ink.ink3).child(SharedString::from(count.to_string())))
            .children(action)
            .on_click(click(cx, move |this, _, cx| {
                if !this.browser.folded.remove(&fold) {
                    this.browser.folded.insert(fold.clone());
                }
                cx.notify();
            }));
        (head.into_any_element(), open)
    }

    /// The browser: parameters, parts and their features, the assembly, versions.
    fn tree(&self, d: &Design, cx: &mut Context<Self>) -> AnyElement {
        let info = self.derived.as_ref().and_then(|x| x.cad.as_ref());
        let sel = &self.browser.sel;
        let mut col = div().flex().flex_col().gap(px(1.)).px(px(6.)).pb(px(12.));
        // Parameters.
        let add_param = Button::icon("add-param", "plus").variant(ButtonVariant::Ghost).size(ButtonSize::IconXs).tooltip("New parameter").on_click(click(cx, |this, _, cx| this.new_parameter(cx)));
        let (head, open) = self.section("params", "variable", "Parameters", d.parameters.len(), Some(add_param.into_any_element()), cx);
        col = col.child(head);
        if open {
            for p in &d.parameters {
                let value = info.and_then(|i| i.env.get(&p.name)).map(|v| num(*v)).unwrap_or_default();
                let detail = if p.value.is_string() { format!("{} = {value}", written(&p.value)) } else { value };
                col = col.child(self.tree_row(format!("param-{}", p.name).into(), 1, "math-function", p.name.clone(), detail, *sel == Sel::Parameter(p.name.clone()), false, false, None, Sel::Parameter(p.name.clone()), cx));
            }
        }
        // Parts, each with its features in build order.
        let add_part = Button::icon("add-part", "plus").variant(ButtonVariant::Ghost).size(ButtonSize::IconXs).tooltip("New part").on_click(click(cx, |this, _, cx| this.new_part(cx)));
        let (head, open) = self.section("parts", "box-multiple", "Parts", d.parts.len(), Some(add_part.into_any_element()), cx);
        col = col.child(head);
        if open {
            for p in &d.parts {
                let built = info.and_then(|i| i.built.parts.get(&p.id));
                let failed_at = built.and_then(|b| b.error.as_ref().map(|e| e.feature.clone()));
                let key = format!("part:{}", p.id);
                let shut = self.browser.folded.contains(&key);
                col = col.child(self.tree_row(format!("part-{}", p.id).into(), 1, "box", p.name.clone(), p.material.clone(), *sel == Sel::Part(p.id.clone()), false, failed_at.is_some(), Some((key, !shut)), Sel::Part(p.id.clone()), cx));
                if !shut {
                    let typed: Vec<Option<Feature>> = p.features.iter().map(|f| mantis_design::expr::resolve(f, info.map(|i| &i.env).unwrap_or(&BTreeMap::new()), "").ok().and_then(|v| serde_json::from_value(v).ok())).collect();
                    let mut past_failure = false;
                    for (raw, f) in p.features.iter().zip(&typed) {
                        let fid = raw["id"].as_str().unwrap_or("").to_string();
                        let kind = raw["type"].as_str().unwrap_or("");
                        let failed = failed_at.as_deref() == Some(fid.as_str());
                        let suppressed = raw["suppressed"].as_bool().unwrap_or(false);
                        let mut detail = f.as_ref().map(feature_detail).unwrap_or_default();
                        // A constrained sketch says whether it is fully defined, as CAD sketches turn black.
                        if let Some(state) = built.and_then(|b| b.sketches.get(&fid)) {
                            detail = if state.dof == 0 { "fully constrained".into() } else { format!("{} dof free", state.dof) };
                        }
                        col = col.child(self.tree_row(format!("feat-{}-{fid}", p.id).into(), 2, feature_icon(kind), fid.clone(), detail, *sel == Sel::Feature(p.id.clone(), fid.clone()), suppressed || past_failure, failed, None, Sel::Feature(p.id.clone(), fid.clone()), cx));
                        past_failure |= failed;
                    }
                }
            }
        }
        // The assembly.
        if let Some(a) = d.root() {
            let (head, open) = self.section("assembly", "components", &a.name, a.occurrences.len() + a.joints.len() + a.links.len(), None, cx);
            col = col.child(head);
            if open {
                let values = info.and_then(|i| i.built.solved.as_ref()).map(|s| s.values.clone()).unwrap_or_default();
                for o in &a.occurrences {
                    let of = o.component.strip_prefix("part:").and_then(|p| d.part(p)).map(|p| p.name.clone()).unwrap_or_else(|| o.component.clone());
                    col = col.child(self.tree_row(format!("occ-{}", o.id).into(), 1, if o.grounded { "lock" } else { "box" }, o.id.clone(), of, *sel == Sel::Occurrence(o.id.clone()), false, false, None, Sel::Occurrence(o.id.clone()), cx));
                }
                for j in &a.joints {
                    let v = self.browser.joint_edits.get(&j.id).cloned().or_else(|| values.get(&j.id).cloned()).unwrap_or_default();
                    let unit = if j.kind == JointKind::Slider { " mm" } else { "°" };
                    let detail = v.first().map(|x| format!("{}{unit}", num(*x))).unwrap_or_default();
                    let title = if j.passive { format!("{} · free", j.id) } else { j.id.clone() };
                    col = col.child(self.tree_row(format!("joint-{}", j.id).into(), 1, joint_icon(j.kind), title, detail, *sel == Sel::Joint(j.id.clone()), false, false, None, Sel::Joint(j.id.clone()), cx));
                }
                for l in &a.links {
                    col = col.child(self.tree_row(format!("link-{}", l.id).into(), 1, "link", l.id.clone(), format!("{} → {}", l.leader, l.follower), *sel == Sel::Link(l.id.clone()), false, false, None, Sel::Link(l.id.clone()), cx));
                }
            }
        }
        // Versions.
        let (head, open) = self.section("versions", "history", "Versions", self.browser.versions.len(), None, cx);
        col = col.child(head);
        if open {
            let ink = Ink::of(cx);
            col = col.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .px(px(6.))
                    .py(px(4.))
                    .child(div().flex_1().min_w_0().child(self.browser.commit.clone()))
                    .child(Button::new("commit", "Save").size(ButtonSize::Sm).icon_start("git-commit").on_click(click(cx, |this, _, cx| this.commit_version(cx)))),
            );
            if self.browser.versions.is_empty() {
                col = col.child(div().px(px(28.)).py(px(4.)).text_sm().text_color(ink.ink3).child("No versions saved yet"));
            }
            let now = std::time::SystemTime::now();
            for r in &self.browser.versions {
                col = col.child(self.tree_row(format!("ver-{}", r.number).into(), 1, "git-commit", r.message.clone(), format!("v{} · {}", r.number, crate::projects::day_label(r.at, now)), *sel == Sel::Version(r.number), false, false, None, Sel::Version(r.number), cx));
            }
        }
        col.into_any_element()
    }

    /// A labelled value; pressing the value edits it in place.
    fn prop(&self, i: usize, name: String, shown: String, resolved: Option<String>, field: Option<(Field, String)>, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let editing = field.as_ref().is_some_and(|(f, _)| self.browser.editing.as_ref() == Some(f));
        let value: AnyElement = if editing {
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .h(px(28.))
                .px(px(8.))
                .items_center()
                .rounded(px(6.))
                .border_1()
                .border_color(ink.ring)
                .bg(ink.field)
                .font_family(FONT_MONO)
                .child(self.browser.field.clone())
                .into_any_element()
        } else {
            let editable = field.is_some();
            div()
                .id(("prop", i))
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(8.))
                .h(px(28.))
                .px(px(8.))
                .rounded(px(6.))
                .when(editable, |d| d.cursor_text().hover(|s| s.bg(ink.hover)))
                .child(div().flex_1().min_w_0().truncate().font_family(FONT_MONO).child(SharedString::from(shown)))
                .when_some(resolved, |d, r| d.child(div().flex_none().font_family(FONT_MONO).text_xs().text_color(ink.ink3).child(SharedString::from(format!("= {r}")))))
                .when_some(field, |d, (f, now)| d.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.edit_value(f.clone(), now.clone(), window, cx))))
                .into_any_element()
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .min_h(px(30.))
            .child(div().flex_none().w(px(116.)).truncate().text_color(ink.ink2).child(SharedString::from(name)))
            .child(value)
            .into_any_element()
    }

    fn heading(&self, icon: &'static str, title: String, sub: String, cx: &mut Context<Self>) -> gpui::Div {
        let ink = Ink::of(cx);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .pb(px(10.))
            .child(div().flex().flex_none().items_center().justify_center().size(px(30.)).rounded(px(8.)).bg(ink.inset).child(Icon::new(icon).size(px(16.)).color(ink.ink)))
            .child(div().flex().flex_col().flex_1().min_w_0().child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(title))).child(div().truncate().text_sm().text_color(ink.ink3).child(SharedString::from(sub))))
    }

    /// The inspector for what is selected.
    fn inspector(&self, d: &Design, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let info = self.derived.as_ref().and_then(|x| x.cad.as_ref());
        let env = info.map(|i| i.env.clone()).unwrap_or_default();
        let mut col = div().flex().flex_col().gap(px(2.)).p(px(16.));
        match self.browser.sel.clone() {
            Sel::None => return self.overview(d, cx),
            Sel::Parameter(name) => {
                let Some(p) = d.parameters.iter().find(|p| p.name == name) else { return self.overview(d, cx) };
                let value = env.get(&name).map(|v| num(*v));
                let users: Vec<String> = d.parts.iter().filter(|part| part.features.iter().any(|f| f.to_string().contains(&name))).map(|part| part.name.clone()).collect();
                col = col
                    .child(self.heading("variable", name.clone(), "Parameter".into(), cx))
                    .child(self.prop(0, "Name".into(), name.clone(), None, Some((Field::ParameterName(name.clone()), name.clone())), cx))
                    .child(self.prop(1, "Value".into(), written(&p.value), if p.value.is_string() { value } else { None }, Some((Field::Parameter(name.clone()), written(&p.value))), cx))
                    .when(!p.note.is_empty(), |c| c.child(self.prop(2, "Note".into(), p.note.clone(), None, None, cx)))
                    .child(self.prop(3, "Used by".into(), if users.is_empty() { "Nothing yet".into() } else { users.join(", ") }, None, None, cx));
                let remove = name.clone();
                col = col.child(div().flex().pt(px(12.)).child(Button::new("del-param", "Delete parameter").variant(ButtonVariant::Outline).size(ButtonSize::Sm).icon_start("trash").on_click(click(cx, move |this, _, cx| {
                    let n = remove.clone();
                    this.edit_design(cx, move |d| {
                        d.parameters.retain(|p| p.name != n);
                        Ok(())
                    });
                    this.browser.sel = Sel::None;
                }))));
            }
            Sel::Part(id) => {
                let Some(p) = d.part(&id) else { return self.overview(d, cx) };
                let built = info.and_then(|i| i.built.parts.get(&id));
                let mut menu = MenuContent::new().label("Material");
                for m in mantis_core::mech::MATERIALS {
                    let (pid, name) = (id.clone(), m.name.to_string());
                    let act = on(cx, move |this, _: (), _, cx| {
                        let (pid, name) = (pid.clone(), name.clone());
                        this.edit_design(cx, move |d| {
                            if let Some(p) = d.part_mut(&pid) {
                                p.material = name;
                            }
                            Ok(())
                        });
                    });
                    menu = menu.item(MenuItem::new(m.name).on_select(move |w, cx| act((), w, cx)));
                }
                let material = DropdownMenu::new("part-material", menu).align(MenuAlign::Start).trigger(Button::new("material-trigger", p.material.clone()).variant(ButtonVariant::Outline).size(ButtonSize::Sm).icon_end("chevron-down"));
                col = col
                    .child(self.heading("box", p.name.clone(), format!("Part · {}", id), cx))
                    .child(self.prop(0, "Name".into(), p.name.clone(), None, Some((Field::PartName(id.clone()), p.name.clone())), cx))
                    .child(div().flex().items_center().gap(px(12.)).min_h(px(34.)).child(div().flex_none().w(px(116.)).text_color(ink.ink2).child("Material")).child(material))
                    .child(self.prop(2, "Colour".into(), if p.color.is_empty() { "As the material comes".into() } else { p.color.clone() }, None, Some((Field::PartColor(id.clone()), p.color.clone())), cx));
                if let Some(b) = built {
                    let mass = b.volume * 1e-9 * mantis_cad::design::density(&p.material) * 1000.0;
                    col = col
                        .child(self.prop(3, "Size".into(), format!("{} × {} × {} mm", num(b.bounds[3] - b.bounds[0]), num(b.bounds[4] - b.bounds[1]), num(b.bounds[5] - b.bounds[2])), None, None, cx))
                        .child(self.prop(4, "Volume".into(), format!("{} cm³", num(b.volume / 1000.0)), None, None, cx))
                        .child(self.prop(5, "Mass".into(), format!("{} g solid", num(mass)), None, None, cx))
                        .child(self.prop(6, "Features".into(), format!("{} built of {}", b.built.len(), p.features.len()), None, None, cx));
                    if let Some(e) = &b.error {
                        col = col.child(div().pt(px(10.)).child(mantis_ui::Alert::new(format!("Stops at {}", e.feature)).description(e.message.clone()).destructive()));
                    }
                }
                if !p.why.is_empty() {
                    col = col.child(div().pt(px(10.)).text_sm().text_color(ink.ink2).child(mantis_ui::ChatText::new(p.why.clone())));
                }
            }
            Sel::Feature(part, fid) => {
                let Some(raw) = d.part(&part).and_then(|p| p.features.iter().find(|f| f["id"] == fid.as_str())).cloned() else { return self.overview(d, cx) };
                let kind = raw["type"].as_str().unwrap_or("").to_string();
                let resolved = mantis_design::expr::resolve(&raw, &env, "").unwrap_or(Value::Null);
                let error = info.and_then(|i| i.built.parts.get(&part)).and_then(|b| b.error.clone()).filter(|e| e.feature == fid);
                col = col.child(self.heading(feature_icon(&kind), fid.clone(), format!("{} · {}", label(&kind), d.part(&part).map(|p| p.name.clone()).unwrap_or_default()), cx));
                if let Some(e) = error {
                    col = col.child(div().pb(px(10.)).child(mantis_ui::Alert::new("This feature failed").description(e.message).destructive()));
                }
                let sketch_state = info.and_then(|i| i.built.parts.get(&part)).and_then(|b| b.sketches.get(&fid)).cloned();
                if let Some(state) = &sketch_state {
                    let (text, tone) = if state.dof == 0 { ("Fully constrained".to_string(), BadgeVariant::Secondary) } else { (format!("{} degree{} of freedom left", state.dof, if state.dof == 1 { "" } else { "s" }), BadgeVariant::Outline) };
                    col = col.child(div().flex().items_center().gap(px(8.)).pb(px(8.)).child(Badge::new(text).variant(tone).icon(if state.dof == 0 { "lock" } else { "arrows-move" })).when(!state.free_points.is_empty(), |d| {
                        d.child(div().text_sm().text_color(ink.ink3).truncate().child(SharedString::from(format!("free: {}", state.free_points.join(", ")))))
                    }));
                }
                if let Value::Object(o) = &raw {
                    for (i, (k, v)) in o.iter().filter(|(k, _)| !matches!(k.as_str(), "type" | "id" | "suppressed" | "constraints")).enumerate() {
                        // Lists of things read as how many there are; they are still edited as written.
                        let shown = match v {
                            Value::Array(items) if items.iter().any(|x| x.is_object()) => format!("{} {}", items.len(), if items.len() == 1 { "item" } else { "items" }),
                            other => written(other),
                        };
                        let r = resolved.get(k).filter(|r| *r != v && !r.is_array() && !r.is_object()).map(written);
                        col = col.child(self.prop(10 + i, label(k), shown, r, Some((Field::Feature(part.clone(), fid.clone(), k.clone()), written(v))), cx));
                    }
                    // A sketch's constraints, one to a line, its dimensions editable in place.
                    if let Some(Value::Array(cons)) = o.get("constraints") {
                        col = col.child(div().pt(px(12.)).pb(px(4.)).font_weight(FontWeight::MEDIUM).child(SharedString::from(format!("Constraints · {}", cons.len()))));
                        for (i, c) in cons.iter().enumerate() {
                            let kind = c["type"].as_str().unwrap_or("");
                            let refs: Vec<String> = ["line", "curve", "point", "arc", "a", "b", "about"].iter().filter_map(|k| c.get(*k).and_then(Value::as_str).map(String::from)).collect();
                            let name = format!("{}{}", label(kind), c["id"].as_str().map(|s| format!(" · {s}")).unwrap_or_default());
                            match c.get("value") {
                                Some(v) => {
                                    let r = mantis_design::expr::resolve(v, &env, "").ok().filter(|r| r != v).map(|r| written(&r));
                                    let unit = if kind == "angle" { "°" } else { " mm" };
                                    col = col.child(self.prop(200 + i, name, format!("{}  {}{unit}", refs.join(" → "), written(v)), r, Some((Field::Dimension(part.clone(), fid.clone(), i), written(v))), cx));
                                }
                                None => {
                                    let extra = if kind == "fix" { format!(" at {}, {}", c.get("x").map(written).unwrap_or_else(|| "·".into()), c.get("y").map(written).unwrap_or_else(|| "·".into())) } else { String::new() };
                                    col = col.child(self.prop(200 + i, name, format!("{}{extra}", refs.join(", ")), None, None, cx));
                                }
                            }
                        }
                    }
                }
                let suppressed = raw["suppressed"].as_bool().unwrap_or(false);
                let (p1, f1, p2, f2, p3, f3, p4, f4) = (part.clone(), fid.clone(), part.clone(), fid.clone(), part.clone(), fid.clone(), part.clone(), fid.clone());
                let shift = move |this: &mut Workspace, by: i64, part: String, fid: String, cx: &mut Context<Workspace>| {
                    this.edit_design(cx, move |d| {
                        let p = d.part_mut(&part).ok_or_else(|| anyhow::anyhow!("no part"))?;
                        let i = p.features.iter().position(|f| f["id"] == fid.as_str()).ok_or_else(|| anyhow::anyhow!("no feature"))?;
                        let j = i as i64 + by;
                        if j < 0 || j as usize >= p.features.len() {
                            return Ok(());
                        }
                        p.features.swap(i, j as usize);
                        Ok(())
                    });
                };
                col = col.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(8.))
                        .pt(px(14.))
                        .child(Button::new("suppress", if suppressed { "Unsuppress" } else { "Suppress" }).variant(ButtonVariant::Outline).size(ButtonSize::Sm).icon_start(if suppressed { "eye" } else { "eye-off" }).on_click(click(cx, move |this, _, cx| {
                            let (part, fid) = (p1.clone(), f1.clone());
                            this.edit_design(cx, move |d| {
                                if let Some(f) = d.part_mut(&part).and_then(|p| p.features.iter_mut().find(|f| f["id"] == fid.as_str())) {
                                    if suppressed {
                                        f.as_object_mut().map(|o| o.remove("suppressed"));
                                    } else {
                                        f["suppressed"] = json!(true);
                                    }
                                }
                                Ok(())
                            });
                        })))
                        .child(Button::icon("earlier", "arrow-up").variant(ButtonVariant::Outline).size(ButtonSize::IconSm).tooltip("Earlier").on_click(click(cx, move |this, _, cx| shift(this, -1, p2.clone(), f2.clone(), cx))))
                        .child(Button::icon("later", "arrow-down").variant(ButtonVariant::Outline).size(ButtonSize::IconSm).tooltip("Later").on_click(click(cx, move |this, _, cx| shift(this, 1, p3.clone(), f3.clone(), cx))))
                        .child(Button::new("del-feature", "Delete").variant(ButtonVariant::Outline).size(ButtonSize::Sm).icon_start("trash").on_click(click(cx, move |this, _, cx| {
                            let (part, fid) = (p4.clone(), f4.clone());
                            this.edit_design(cx, move |d| {
                                if let Some(p) = d.part_mut(&part) {
                                    p.features.retain(|f| f["id"] != fid.as_str());
                                }
                                Ok(())
                            });
                            this.browser.sel = Sel::Part(p4.clone());
                        }))),
                );
            }
            Sel::Occurrence(id) => {
                let Some(o) = d.root().and_then(|a| a.occurrences.iter().find(|o| o.id == id)).cloned() else { return self.overview(d, cx) };
                let solved = info.and_then(|i| i.built.solved.as_ref());
                let pose = solved.and_then(|s| s.poses.get(&id)).copied();
                let placed_by = solved.and_then(|s| s.placed_by.get(&id)).cloned();
                col = col.child(self.heading(if o.grounded { "lock" } else { "box" }, id.clone(), format!("Occurrence of {}", o.component), cx));
                let j = serde_json::to_value(&o).unwrap_or_default();
                for (i, k) in ["component", "at", "rotate"].iter().enumerate() {
                    col = col.child(self.prop(i, label(k), written(&j[*k]), None, Some((Field::Occurrence(id.clone(), k.to_string()), written(&j[*k]))), cx));
                }
                let gid = id.clone();
                col = col.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .min_h(px(34.))
                        .child(div().flex_none().w(px(116.)).text_color(ink.ink2).child("Grounded"))
                        .child(Switch::new("grounded", o.grounded).on_change(on(cx, move |this, on: bool, _, cx| {
                            let id = gid.clone();
                            this.edit_design(cx, move |d| {
                                if let Some(o) = d.root_mut().occurrences.iter_mut().find(|o| o.id == id) {
                                    o.grounded = on;
                                }
                                Ok(())
                            });
                        }))),
                );
                if let Some(m) = pose {
                    let rpy = mantis_design::kin::to_rpy(&m);
                    col = col
                        .child(self.prop(5, "Sits at".into(), format!("{}, {}, {} mm", num(m[0][3]), num(m[1][3]), num(m[2][3])), None, None, cx))
                        .child(self.prop(6, "Turned".into(), format!("{}°, {}°, {}°", num(rpy[0]), num(rpy[1]), num(rpy[2])), None, None, cx));
                }
                col = col.child(self.prop(7, "Placed by".into(), placed_by.unwrap_or_else(|| if o.grounded { "Grounded".into() } else { "Its own placement".into() }), None, None, cx));
                for c in info.map(|i| i.clashes.iter().filter(|c| c.a == id || c.b == id).cloned().collect::<Vec<_>>()).unwrap_or_default() {
                    let other = if c.a == id { c.b.clone() } else { c.a.clone() };
                    col = col.child(div().pt(px(8.)).child(mantis_ui::Alert::new(format!("Runs into {other}")).description(format!("They share {} mm³ where they now are.", num(c.volume)))));
                }
            }
            Sel::Joint(id) => {
                let Some(j) = d.root().and_then(|a| a.joints.iter().find(|j| j.id == id)).cloned() else { return self.overview(d, cx) };
                let follows = d.root().and_then(|a| a.links.iter().find(|l| l.follower == id)).map(|l| l.id.clone());
                let solved = info.and_then(|i| i.built.solved.as_ref()).and_then(|s| s.values.get(&id)).cloned().unwrap_or_default();
                col = col.child(self.heading(joint_icon(j.kind), id.clone(), format!("{} joint · {} to {}", joint_word(j.kind), j.a.occurrence, j.b.occurrence), cx));
                // Each value on a slider, within the joint's limits or a sensible travel.
                let names: &[&str] = match j.kind {
                    JointKind::Revolute => &["Angle"],
                    JointKind::Slider => &["Distance"],
                    JointKind::Cylindrical => &["Angle", "Distance"],
                    JointKind::Ball => &["Turn x", "Turn y", "Turn z"],
                    JointKind::Planar => &["Along x", "Along y", "Angle"],
                    JointKind::Rigid => &[],
                };
                let env_limits = j.limits.as_ref().and_then(|l| Some([mantis_design::expr::value(l.first()?, &env).ok()?, mantis_design::expr::value(l.get(1)?, &env).ok()?]));
                let edits = self.browser.joint_edits.get(&id).cloned();
                for (k, name) in names.iter().enumerate() {
                    let length = matches!((j.kind, k), (JointKind::Slider, 0) | (JointKind::Cylindrical, 1) | (JointKind::Planar, 0 | 1));
                    let (lo, hi) = match (k, env_limits) {
                        (0, Some([lo, hi])) => (lo, hi),
                        _ if length => (-100.0, 100.0),
                        _ => (-180.0, 180.0),
                    };
                    let value = edits.as_ref().and_then(|e| e.get(k).copied()).or(solved.get(k).copied()).unwrap_or(0.0);
                    let (jid, count) = (id.clone(), names.len());
                    let disabled = follows.is_some() || j.passive;
                    col = col.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .min_h(px(40.))
                            .child(div().flex_none().w(px(116.)).text_color(ink.ink2).child(SharedString::from(name.to_string())))
                            .child(div().flex_1().min_w_0().child(Slider::new(("joint-value", k), value as f32).min(lo as f32).max(hi as f32).step(if length { 0.1 } else { 0.5 }).disabled(disabled).on_change(on(cx, move |this, v: f32, _, cx| this.drag_joint(jid.clone(), k, v as f64, count, cx)))))
                            .child(div().flex_none().w(px(76.)).text_right().font_family(FONT_MONO).child(SharedString::from(format!("{}{}", num(value), if length { " mm" } else { "°" })))),
                    );
                }
                if let Some(l) = follows {
                    col = col.child(div().pb(px(6.)).text_sm().text_color(ink.ink3).child(SharedString::from(format!("Follows link {l}: drive the joint that leads it."))));
                } else if j.passive {
                    col = col.child(div().pb(px(6.)).text_sm().text_color(ink.ink3).child("Free: found so that the linkage's loops close."));
                }
                let raw = serde_json::to_value(&j).unwrap_or_default();
                for (i, k) in ["kind", "a", "b", "limits", "effort", "velocity"].iter().enumerate() {
                    if raw.get(*k).is_some_and(|v| !v.is_null()) || matches!(*k, "limits" | "effort" | "velocity") {
                        let shown = match *k {
                            "a" | "b" => anchor_text(&raw[*k]),
                            _ => raw.get(*k).filter(|v| !v.is_null()).map(written).unwrap_or_else(|| "—".into()),
                        };
                        let now = raw.get(*k).filter(|v| !v.is_null()).map(written).unwrap_or_default();
                        col = col.child(self.prop(20 + i, label(k), shown, None, Some((Field::Joint(id.clone(), k.to_string()), now)), cx));
                    }
                }
                let (pid, fid) = (id.clone(), id.clone());
                col = col
                    .child(
                        div().flex().items_center().gap(px(12.)).min_h(px(34.)).child(div().flex_none().w(px(116.)).text_color(ink.ink2).child("Free")).child(Switch::new("passive", j.passive).on_change(on(cx, move |this, on: bool, _, cx| {
                            let id = pid.clone();
                            this.edit_design(cx, move |d| {
                                if let Some(j) = d.root_mut().joints.iter_mut().find(|j| j.id == id) {
                                    j.passive = on;
                                }
                                Ok(())
                            });
                        }))),
                    )
                    .child(div().flex().items_center().gap(px(12.)).min_h(px(34.)).child(div().flex_none().w(px(116.)).text_color(ink.ink2).child("Flipped")).child(Switch::new("flip", j.flip).on_change(on(cx, move |this, on: bool, _, cx| {
                        let id = fid.clone();
                        this.edit_design(cx, move |d| {
                            if let Some(j) = d.root_mut().joints.iter_mut().find(|j| j.id == id) {
                                j.flip = on;
                            }
                            Ok(())
                        });
                    }))));
            }
            Sel::Link(id) => {
                let Some(l) = d.root().and_then(|a| a.links.iter().find(|l| l.id == id)).cloned() else { return self.overview(d, cx) };
                col = col.child(self.heading("link", id.clone(), format!("{} link", link_word(l.kind)), cx));
                let raw = serde_json::to_value(&l).unwrap_or_default();
                for (i, k) in ["leader", "follower", "ratio", "offset"].iter().enumerate() {
                    let r = mantis_design::expr::resolve(&raw[*k], &env, "").ok().filter(|r| *r != raw[*k]).map(|r| written(&r));
                    col = col.child(self.prop(i, label(k), written(&raw[*k]), r, Some((Field::Link(id.clone(), k.to_string()), written(&raw[*k]))), cx));
                }
                col = col.child(div().pt(px(8.)).text_sm().text_color(ink.ink3).child(SharedString::from(format!("{} = ratio × {} + offset", l.follower, l.leader))));
            }
            Sel::Version(n) => {
                let Some(r) = self.browser.versions.iter().find(|r| r.number == n).cloned() else { return self.overview(d, cx) };
                col = col.child(self.heading("git-commit", r.message.clone(), format!("Version {n} · {} files", r.files), cx));
                match self.browser.diff.as_ref().filter(|(m, _)| *m == n) {
                    None => col = col.child(div().text_sm().text_color(ink.ink3).child("Comparing with the design now…")),
                    Some((_, changes)) if changes.is_empty() => col = col.child(div().text_sm().text_color(ink.ink3).child("The design now is the same as this version.")),
                    Some((_, changes)) => {
                        col = col.child(div().pb(px(6.)).text_sm().text_color(ink.ink2).child("Since this version"));
                        for c in changes {
                            let badge = match c.kind.as_str() {
                                "added" => Badge::new("Added").variant(BadgeVariant::Secondary),
                                "removed" => Badge::new("Removed").variant(BadgeVariant::Destructive),
                                _ => Badge::new("Changed").variant(BadgeVariant::Outline),
                            };
                            col = col.child(div().flex().items_center().gap(px(8.)).pt(px(6.)).child(badge).child(div().font_family(FONT_MONO).text_sm().child(SharedString::from(c.path.clone()))));
                            for line in &c.details {
                                col = col.child(div().pl(px(12.)).font_family(FONT_MONO).text_xs().text_color(ink.ink2).child(SharedString::from(line.clone())));
                            }
                        }
                    }
                }
                col = col.child(div().flex().pt(px(14.)).child(Button::new("restore", format!("Bring back version {n}")).size(ButtonSize::Sm).icon_start("arrow-back-up").on_click(click(cx, move |this, _, cx| this.restore_version(n, cx)))));
            }
        }
        col.into_any_element()
    }

    /// What the inspector shows with nothing selected: the design at a glance.
    fn overview(&self, d: &Design, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let info = self.derived.as_ref().and_then(|x| x.cad.as_ref());
        let mass: f64 = d.parts.iter().filter_map(|p| info.and_then(|i| i.built.parts.get(&p.id)).map(|b| b.volume * 1e-9 * mantis_cad::design::density(&p.material) * 1000.0)).sum();
        let errors = info.map(|i| i.built.errors.clone()).unwrap_or_default();
        let warnings = info.map(|i| i.built.warnings.clone()).unwrap_or_default();
        let clashes = info.map(|i| i.clashes.clone()).unwrap_or_default();
        let mut col = div().flex().flex_col().gap(px(2.)).p(px(16.)).child(self.heading("components", d.root().map(|a| a.name.clone()).unwrap_or_else(|| "Design".into()), "Select something in the browser to edit it".into(), cx));
        let stats = [
            ("Parts", d.parts.len().to_string()),
            ("Features", d.parts.iter().map(|p| p.features.len()).sum::<usize>().to_string()),
            ("Occurrences", d.root().map_or(0, |a| a.occurrences.len()).to_string()),
            ("Joints", d.root().map_or(0, |a| a.joints.len()).to_string()),
            ("Mobility", info.and_then(|i| i.mobility).map(|m| format!("{m} degree{} of freedom", if m == 1 { "" } else { "s" })).unwrap_or_else(|| "—".into())),
            ("Mass", format!("{} g solid", num(mass))),
        ];
        for (i, (k, v)) in stats.into_iter().enumerate() {
            col = col.child(self.prop(i, k.into(), v, None, None, cx));
        }
        for e in errors {
            col = col.child(div().pt(px(8.)).child(mantis_ui::Alert::new("Error").description(e).destructive()));
        }
        for c in clashes.iter().filter(|c| !c.jointed) {
            col = col.child(div().pt(px(8.)).child(mantis_ui::Alert::new(format!("{} runs into {}", c.a, c.b)).description(format!("They share {} mm³ where they now are.", num(c.volume)))));
        }
        for w in warnings {
            col = col.child(div().pt(px(6.)).text_sm().text_color(ink.ink2).child(mantis_ui::ChatText::new(w)));
        }
        col.into_any_element()
    }

    /// The selected part's features as a strip of steps, in build order.
    fn timeline(&self, d: &Design, cx: &mut Context<Self>) -> Option<AnyElement> {
        let part = match &self.browser.sel {
            Sel::Part(p) | Sel::Feature(p, _) => p.clone(),
            _ => d.parts.first()?.id.clone(),
        };
        let p = d.part(&part)?;
        let ink = Ink::of(cx);
        let failed = self.derived.as_ref().and_then(|x| x.cad.as_ref()).and_then(|i| i.built.parts.get(&part)).and_then(|b| b.error.as_ref().map(|e| e.feature.clone()));
        let mut strip = div().flex().flex_none().items_center().gap(px(2.)).px(px(12.)).py(px(6.)).child(div().flex_none().pr(px(8.)).text_sm().text_color(ink.ink3).child(SharedString::from(p.name.clone())));
        let mut past = false;
        for (i, f) in p.features.iter().enumerate() {
            let fid = f["id"].as_str().unwrap_or("").to_string();
            let kind = f["type"].as_str().unwrap_or("");
            let selected = self.browser.sel == Sel::Feature(part.clone(), fid.clone());
            let bad = failed.as_deref() == Some(fid.as_str());
            let off = f["suppressed"].as_bool().unwrap_or(false) || past;
            let sel = Sel::Feature(part.clone(), fid.clone());
            strip = strip.child(
                div()
                    .id(("step", i))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(28.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if selected { ink.primary } else if bad { ink.destructive } else { ink.line })
                    .bg(if selected { alpha(ink.primary, 0.14) } else { ink.card })
                    .when(off, |d| d.opacity(0.4))
                    .hover(|s| s.bg(ink.hover))
                    .cursor_pointer()
                    .tooltip(mantis_ui::tooltip(format!("{fid} · {kind}")))
                    .child(Icon::new(feature_icon(kind)).size(px(14.)).color(if bad { ink.destructive } else { ink.ink2 }))
                    .on_click(click(cx, move |this, _, cx| this.pick(sel.clone(), cx))),
            );
            past |= bad;
        }
        Some(strip.into_any_element())
    }

    /// The Design tab.
    pub(super) fn design_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let Some(d) = self.design.board.design.clone() else {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .child(Empty::new("No parametric design yet").icon("components").description("Parts, assemblies, gears and joints the agent designs show here, to edit by hand."))
                .child(Button::new("first-part", "New part").icon_start("plus").size(ButtonSize::Sm).on_click(click(cx, |this, _, cx| this.new_part(cx))))
                .into_any_element();
        };
        let info = self.derived.as_ref().and_then(|x| x.cad.as_ref());
        let errors = info.map_or(0, |i| i.built.errors.len());
        let clashes = info.map_or(0, |i| i.clashes.iter().filter(|c| !c.jointed).count());
        let mut export = MenuContent::new().label("Export");
        for (format, name, icon) in [("urdf", "URDF robot", "chart-dots-3"), ("mjcf", "MJCF robot (MuJoCo)", "chart-dots-3"), ("step", "STEP of each part", "cube"), ("dxf", "Flat patterns (DXF)", "fold"), ("files", "Design files (for git)", "git-commit")] {
            let act = on(cx, move |this, _: (), _, cx| this.export_design(format, cx));
            export = export.item(MenuItem::new(name).icon(icon).on_select(move |w, cx| act((), w, cx)));
        }
        let toolbar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .py(px(6.))
            .border_b_1()
            .border_color(ink.line)
            .child(Badge::new(format!("{} part{}", d.parts.len(), if d.parts.len() == 1 { "" } else { "s" })).variant(BadgeVariant::Secondary))
            .when(errors > 0, |r| r.child(Badge::new(format!("{errors} error{}", if errors == 1 { "" } else { "s" })).variant(BadgeVariant::Destructive)))
            .when(clashes > 0, |r| r.child(Badge::new(format!("{clashes} clash{}", if clashes == 1 { "" } else { "es" })).icon("alert-triangle")))
            .child(div().flex_1())
            .children(match &self.browser.sel {
                Sel::Part(p) | Sel::Feature(p, _) => Some(self.feature_menu(p, cx)),
                _ => None,
            })
            .child(Button::new("tb-param", "Parameter").variant(ButtonVariant::Ghost).size(ButtonSize::Sm).icon_start("variable").on_click(click(cx, |this, _, cx| this.new_parameter(cx))))
            .child(Button::new("tb-part", "Part").variant(ButtonVariant::Ghost).size(ButtonSize::Sm).icon_start("plus").on_click(click(cx, |this, _, cx| this.new_part(cx))))
            .child(DropdownMenu::new("export-menu", export).align(MenuAlign::End).trigger(Button::new("export-trigger", "Export").variant(ButtonVariant::Outline).size(ButtonSize::Sm).icon_start("download")));
        let timeline = self.timeline(&d, cx);
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(toolbar)
            .children(timeline.map(|t| div().flex_none().border_b_1().border_color(ink.line).child(t)))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(div().flex().flex_col().flex_none().w(px(300.)).h_full().border_r_1().border_color(ink.line).child(mantis_ui::ScrollArea::new("design-tree").size_full().child(self.tree(&d, cx))))
                    .child(div().flex().flex_col().flex_1().min_w_0().h_full().child(mantis_ui::ScrollArea::new("design-inspector").size_full().child(self.inspector(&d, cx)))),
            )
            .into_any_element()
    }
}
