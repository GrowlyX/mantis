//! The Mantis design format: a whole product, as parameters, parts, PCBs and assemblies.
//!
//! A design is a set of plain documents, one per part and one per assembly, so that a
//! change to one gear is a change to one file and a version history reads like a list of
//! engineering changes ([`files`]). Everything is millimetres and degrees, and any number
//! may instead be an expression over the design's parameters ([`expr`]).
//!
//! - A **part** is a feature tree: sketches, extrudes, revolves, holes, fillets, gears and
//!   so on, applied in order to one solid ([`feature`]).
//! - An **assembly** places occurrences of parts and PCBs and connects them with joints
//!   (revolute, slider, cylindrical, ball, planar, rigid). Links tie one joint's motion to
//!   another's: gear pairs, rack and pinion, lead screws ([`kin`]).
//! - A **PCB** is the board the rest of Mantis designs; an assembly places it as `pcb:main`.
//!
//! In memory the design travels with the board it belongs to; on disk and in the version
//! history it is the folder layout in [`files`].

// Matrix and vector code indexes several arrays by axis in one loop.
#![allow(clippy::needless_range_loop)]

pub mod drive;
pub mod expr;
pub mod feature;
pub mod files;
pub mod gear;
pub mod kin;
pub mod robot;
pub mod sheet;
pub mod solve;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Written into every saved design, so a later Mantis knows what it is reading.
pub const FORMAT: &str = "mantis-design/1";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Design {
    #[serde(default)]
    pub parameters: Vec<Parameter>,
    #[serde(default)]
    pub parts: Vec<PartDoc>,
    /// The first is the product's top-level assembly.
    #[serde(default)]
    pub assemblies: Vec<AssemblyDoc>,
}

/// A named value the rest of the design can refer to.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Parameter {
    pub name: String,
    /// A number, or an expression string starting with `=`.
    pub value: Value,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// One custom part: its feature tree and how it is made.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PartDoc {
    pub id: String,
    pub name: String,
    #[serde(default = "pla")]
    pub material: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub color: String,
    /// print_3d, cnc, laser_cut or bought; when empty it follows from the material.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub process: String,
    /// Each a feature as written: numbers or `=` expressions, see [`feature::Feature`].
    #[serde(default)]
    pub features: Vec<Value>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
}

fn pla() -> String {
    "PLA".into()
}

/// Occurrences of parts and PCBs, placed and connected.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct AssemblyDoc {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub occurrences: Vec<Occurrence>,
    #[serde(default)]
    pub joints: Vec<JointDoc>,
    #[serde(default)]
    pub links: Vec<LinkDoc>,
}

/// One placed copy of a part or a PCB.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Occurrence {
    pub id: String,
    /// `part:<id>` or `pcb:main`.
    pub component: String,
    /// Where its origin sits, when no joint places it.
    #[serde(default = "zeros")]
    pub at: Vec<Value>,
    /// Turns about x, then y, then z (fixed axes), in degrees.
    #[serde(default = "zeros")]
    pub rotate: Vec<Value>,
    /// Fixed where it is placed; everything jointed to it moves relative to it.
    #[serde(default)]
    pub grounded: bool,
}

fn zeros() -> Vec<Value> {
    vec![Value::from(0), Value::from(0), Value::from(0)]
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JointKind {
    /// Fixed together.
    Rigid,
    /// Turns about the axis: a hinge, a shaft in a bearing, a servo horn.
    Revolute,
    /// Slides along the axis.
    Slider,
    /// Turns about and slides along the axis: values are [angle, distance].
    Cylindrical,
    /// Turns any way about the origin: values are [x, y, z] turns.
    Ball,
    /// Slides in the plane square to the axis and turns about it: values are [x, y, angle].
    Planar,
}

impl JointKind {
    /// How many values its position takes.
    pub fn values(self) -> usize {
        match self {
            JointKind::Rigid => 0,
            JointKind::Revolute | JointKind::Slider => 1,
            JointKind::Cylindrical => 2,
            JointKind::Ball | JointKind::Planar => 3,
        }
    }
}

/// A frame on one occurrence: a point and an axis in that occurrence's own coordinates.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Anchor {
    pub occurrence: String,
    #[serde(default = "zeros")]
    pub origin: Vec<Value>,
    #[serde(default = "up")]
    pub axis: Vec<Value>,
    /// A direction square to the axis that a joint's zero angle lines up; any square
    /// direction when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<Vec<Value>>,
}

fn up() -> Vec<Value> {
    vec![Value::from(0), Value::from(0), Value::from(1)]
}

/// Two occurrences held so that the anchor on `b` sits on the anchor on `a`, axes
/// together, then moved by the joint's values.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct JointDoc {
    pub id: String,
    pub kind: JointKind,
    pub a: Anchor,
    pub b: Anchor,
    /// The joint's position now: degrees for turns, millimetres for slides.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<Value>,
    /// [low, high] for the first value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<Vec<Value>>,
    /// Turn `b`'s axis round to face against `a`'s (faces pressed together).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub flip: bool,
    /// Torque (N·m) or force (N) available, for simulators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Value>,
    /// Top speed: degrees or millimetres per second, for simulators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub velocity: Option<Value>,
    /// Nothing drives it: its values are found so that loops close (the coupler and rocker
    /// of a four-bar linkage). Its `values` are where the search starts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub passive: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    /// Two gears in mesh: degrees of the follower per degree of the leader.
    Gear,
    /// A pinion and a rack: millimetres of the rack per degree of the pinion.
    RackPinion,
    /// A screw and its nut: millimetres of travel per degree of the screw (lead / 360).
    Screw,
    /// Any fixed ratio between two joints' first values: belts, pulleys, linkages.
    Ratio,
}

/// One joint's value follows another's: `follower = ratio * leader + offset`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LinkDoc {
    pub id: String,
    pub kind: LinkKind,
    pub leader: String,
    pub follower: String,
    pub ratio: Value,
    #[serde(default = "zero")]
    pub offset: Value,
}

fn zero() -> Value {
    Value::from(0)
}

impl Design {
    /// The value of every parameter.
    pub fn env(&self) -> Result<expr::Env, String> {
        expr::solve(&self.parameters.iter().map(|p| (p.name.clone(), p.value.clone())).collect::<Vec<_>>())
    }

    pub fn part(&self, id: &str) -> Option<&PartDoc> {
        self.parts.iter().find(|p| p.id == id)
    }

    pub fn part_mut(&mut self, id: &str) -> Option<&mut PartDoc> {
        self.parts.iter_mut().find(|p| p.id == id)
    }

    /// The top-level assembly, made when there is none.
    pub fn root_mut(&mut self) -> &mut AssemblyDoc {
        if self.assemblies.is_empty() {
            self.assemblies.push(AssemblyDoc { id: "main".into(), name: "Product".into(), ..Default::default() });
        }
        &mut self.assemblies[0]
    }

    pub fn root(&self) -> Option<&AssemblyDoc> {
        self.assemblies.first()
    }

    /// Check what can be checked without building anything: names unique and valid,
    /// every reference to something that exists, every expression worked out and every
    /// feature well formed. Returns the warnings; an error is what makes the design unusable.
    pub fn validate(&self) -> Result<Vec<String>, String> {
        let env = self.env()?;
        let mut warnings = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for p in &self.parts {
            if !ident(&p.id) {
                return Err(format!("`{}` cannot be a part id: use letters, digits, _ and -", p.id));
            }
            if !seen.insert(&p.id) {
                return Err(format!("two parts are called `{}`", p.id));
            }
            let features = feature::resolve_part(p, &env)?;
            warnings.extend(feature::check(&features).into_iter().map(|w| format!("{}: {w}", p.id)));
        }
        for a in &self.assemblies {
            kin::resolve(a, self, &env)?;
        }
        Ok(warnings)
    }
}

/// Ids are kept to what is safe in a file name and a URL.
pub fn ident(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Read three numbers from a list of design values.
pub fn vec3(v: &[Value], env: &expr::Env, what: &str) -> Result<[f64; 3], String> {
    if v.len() != 3 {
        return Err(format!("{what} needs three numbers, got {}", v.len()));
    }
    Ok([expr::value(&v[0], env).map_err(|e| format!("{what}: {e}"))?, expr::value(&v[1], env).map_err(|e| format!("{what}: {e}"))?, expr::value(&v[2], env).map_err(|e| format!("{what}: {e}"))?])
}
