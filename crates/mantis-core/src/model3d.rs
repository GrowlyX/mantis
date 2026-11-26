//! Real 3D part models.
//!
//! The EasyEDA library has a CAD model for most LCSC parts. Models are stored
//! outside the board file (they are large) and referenced by id; the board
//! keeps the transform that seats each model on its footprint.

use crate::footprint::Footprint;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

/// Loaded meshes by model id.
pub type ModelStore = HashMap<String, Arc<Mesh>>;

/// Triangle soup in millimetres, one colour per triangle.
#[derive(Clone, Debug, Default)]
pub struct Mesh {
    pub tris: Vec<[[f32; 3]; 3]>,
    pub colors: Vec<[u8; 3]>,
    pub min: [f32; 3],
    pub max: [f32; 3],
}

/// Where a model sits on its footprint: rotate about X, Y then Z (degrees), then shift (mm).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelRef {
    pub id: String,
    pub rot: [f32; 3],
    pub offset: [f32; 3],
}

impl ModelRef {
    pub fn apply(&self, v: [f32; 3]) -> [f32; 3] {
        let r = rotate(v, self.rot);
        [r[0] + self.offset[0], r[1] + self.offset[1], r[2] + self.offset[2]]
    }
}

pub fn rotate(v: [f32; 3], deg: [f32; 3]) -> [f32; 3] {
    let (sx, cx) = deg[0].to_radians().sin_cos();
    let (sy, cy) = deg[1].to_radians().sin_cos();
    let (sz, cz) = deg[2].to_radians().sin_cos();
    let [x, y, z] = v;
    let (y, z) = (y * cx - z * sx, y * sx + z * cx);
    let (x, z) = (x * cy + z * sy, -x * sy + z * cy);
    [x * cz - y * sz, x * sz + y * cz, z]
}

impl Mesh {
    /// Parse the Wavefront-style text EasyEDA serves: `v`, `f`, and inline
    /// `newmtl ... endmtl` blocks selected with `usemtl`.
    pub fn from_obj(text: &str) -> Result<Mesh> {
        let mut verts: Vec<[f32; 3]> = Vec::new();
        let mut mats: HashMap<String, [u8; 3]> = HashMap::new();
        let mut defining: Option<String> = None;
        let mut current = [128u8, 128, 128];
        let mut mesh = Mesh::default();
        for line in text.lines() {
            let mut it = line.split_whitespace();
            match it.next() {
                Some("v") => {
                    let c: Vec<f32> = it.filter_map(|t| t.parse().ok()).collect();
                    if c.len() >= 3 {
                        verts.push([c[0], c[1], c[2]]);
                    }
                }
                Some("newmtl") => defining = it.next().map(String::from),
                Some("endmtl") => defining = None,
                Some("Kd") => {
                    if let Some(name) = &defining {
                        let c: Vec<f32> = it.filter_map(|t| t.parse().ok()).collect();
                        if c.len() >= 3 {
                            mats.insert(name.clone(), [(c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8]);
                        }
                    }
                }
                Some("usemtl") => current = it.next().and_then(|n| mats.get(n)).copied().unwrap_or([128, 128, 128]),
                Some("f") => {
                    let idx: Vec<usize> = it.filter_map(|t| t.split('/').next()?.parse::<usize>().ok()).filter(|i| *i >= 1 && *i <= verts.len()).collect();
                    for k in 1..idx.len().saturating_sub(1) {
                        mesh.tris.push([verts[idx[0] - 1], verts[idx[k] - 1], verts[idx[k + 1] - 1]]);
                        mesh.colors.push(current);
                    }
                }
                _ => {}
            }
        }
        if mesh.tris.is_empty() {
            bail!("model has no geometry");
        }
        mesh.min = [f32::MAX; 3];
        mesh.max = [f32::MIN; 3];
        for v in mesh.tris.iter().flatten() {
            for k in 0..3 {
                mesh.min[k] = mesh.min[k].min(v[k]);
                mesh.max[k] = mesh.max[k].max(v[k]);
            }
        }
        Ok(mesh)
    }

    fn bounds_rotated(&self, rot: [f32; 3]) -> ([f32; 3], [f32; 3]) {
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for v in self.tris.iter().flatten() {
            let r = rotate(*v, rot);
            for k in 0..3 {
                lo[k] = lo[k].min(r[k]);
                hi[k] = hi[k].max(r[k]);
            }
        }
        (lo, hi)
    }
}

/// What the library says about the model's pose, before fitting.
#[derive(Clone, Debug, PartialEq)]
pub struct RawPose {
    pub id: String,
    pub rot: [f32; 3],
    /// Centre of the model's outline on the footprint, millimetres, Y up.
    pub centre: [f32; 2],
}

/// How well a seated model lines up with the footprint.
#[derive(Clone, Debug)]
pub struct Fit {
    pub model: ModelRef,
    /// Height of the part above the board, millimetres.
    pub height: f32,
    pub size: [f32; 2],
    /// Pads that have model geometry over them, out of all copper pads.
    pub pads_matched: usize,
    pub pads_total: usize,
}

/// Seat a model on its footprint. The library records the turn about Z but
/// not reliably its sense, so both senses are tried and the one whose leads
/// land on the pads wins.
pub fn fit(mesh: &Mesh, pose: &RawPose, fp: &Footprint) -> Fit {
    let pads: Vec<([f32; 2], f32)> = fp
        .pads
        .iter()
        .filter(|p| p.has_copper())
        .map(|p| ([p.pos.x as f32 / 1e6, p.pos.y as f32 / 1e6], (p.size[0].max(p.size[1]) as f32 / 1e6) / 2.0 + 0.25))
        .collect();
    let through_hole = fp.pads.iter().any(|p| p.kind == crate::footprint::PadKind::Tht);
    let mut candidates = vec![pose.rot];
    if (pose.rot[2].rem_euclid(180.0) - 90.0).abs() < 1.0 {
        candidates.push([pose.rot[0], pose.rot[1], -pose.rot[2]]);
    }
    let mut best: Option<(usize, Fit)> = None;
    for rot in candidates {
        let (lo, hi) = mesh.bounds_rotated(rot);
        // Surface-mount parts rest on the board; through-hole parts keep their pins below it.
        let dz = if through_hole && lo[2] < 0.3 { 0.0 } else { -lo[2] };
        let offset = [pose.centre[0] - (lo[0] + hi[0]) / 2.0, pose.centre[1] - (lo[1] + hi[1]) / 2.0, dz];
        let model = ModelRef { id: pose.id.clone(), rot, offset };
        // Geometry close to the board is leads, pins and pads.
        let floor = (lo[2] + dz + 0.45).max(0.45);
        let low: Vec<[f32; 2]> = mesh.tris.iter().flatten().map(|v| model.apply(*v)).filter(|v| v[2] <= floor).map(|v| [v[0], v[1]]).collect();
        let matched = pads.iter().filter(|(c, reach)| low.iter().any(|v| (v[0] - c[0]).abs() <= *reach && (v[1] - c[1]).abs() <= *reach)).count();
        let fit = Fit { model, height: hi[2] + dz, size: [hi[0] - lo[0], hi[1] - lo[1]], pads_matched: matched, pads_total: pads.len() };
        if best.as_ref().is_none_or(|b| matched > b.0) {
            best = Some((matched, fit));
        }
    }
    best.unwrap().1
}

#[cfg(test)]
mod tests {
    use super::*;

    const OBJ: &str = "v 0 0 0\nv 2 0 0\nv 2 1 0\nnewmtl 1\nKd 1.0 0.0 0.0\nendmtl\nv 0 1 3\nusemtl 1\nf 1// 2// 3//\nf 1// 3// 4//\n";

    #[test]
    fn parses_vertices_materials_and_faces() {
        let m = Mesh::from_obj(OBJ).unwrap();
        assert_eq!(m.tris.len(), 2);
        assert_eq!(m.colors[0], [255, 0, 0]);
        assert_eq!(m.min, [0.0, 0.0, 0.0]);
        assert_eq!(m.max, [2.0, 1.0, 3.0]);
    }

    #[test]
    fn quarter_turn_about_z() {
        let r = rotate([1.0, 0.0, 0.5], [0.0, 0.0, 90.0]);
        assert!((r[0]).abs() < 1e-6 && (r[1] - 1.0).abs() < 1e-6 && (r[2] - 0.5).abs() < 1e-6);
    }
}
