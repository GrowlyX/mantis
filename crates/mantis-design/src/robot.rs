//! Robot export.
//!
//! This module takes a robot that has already been worked out from an assembly
//! (links, the joints between them and any joints that follow other joints)
//! and writes it out for robot simulators: URDF for ROS, Gazebo, PyBullet and
//! Isaac, and MJCF for MuJoCo. It also works out the mass, centre of mass and
//! inertia of a part from its triangle mesh, and writes meshes as binary STL.
//!
//! The app works in millimetres and degrees. URDF and MJCF want metres,
//! kilograms and radians, so every number is converted on the way out.
//! Damping and friction are the exception: they are taken to be in simulator
//! units already (N*m*s/rad and N*m for turning joints, N*s/m and N for
//! sliding joints) and are written unchanged.

use std::collections::{HashMap, HashSet};
use std::f64::consts::PI;

// ---------------------------------------------------------------------------
// Mass properties
// ---------------------------------------------------------------------------

/// Mass properties of a closed, outward-facing triangle mesh (mm), at a density in kg/m^3.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MassProps {
    /// Enclosed volume in cubic millimetres.
    pub volume_mm3: f64,
    /// Mass in kilograms.
    pub mass_kg: f64,
    /// Centre of mass in millimetres.
    pub com_mm: [f64; 3],
    /// inertia about the centre of mass, kg*m^2: [ixx, iyy, izz, ixy, ixz, iyz]
    ///
    /// These are the entries of the inertia matrix, so the products are
    /// minus the integrals (ixy = -integral of x*y dm), which is what URDF
    /// and MJCF expect.
    pub inertia: [f64; 6],
}

impl MassProps {
    /// Nothing at all: no volume, no mass, centre at the origin.
    pub const ZERO: MassProps = MassProps {
        volume_mm3: 0.0,
        mass_kg: 0.0,
        com_mm: [0.0; 3],
        inertia: [0.0; 6],
    };

    /// The inertia as a symmetric 3x3 matrix, kg*m^2, about the centre of mass.
    pub fn inertia_matrix(&self) -> [[f64; 3]; 3] {
        let [xx, yy, zz, xy, xz, yz] = self.inertia;
        [[xx, xy, xz], [xy, yy, yz], [xz, yz, zz]]
    }

    /// The same body after it has been moved by `frame`: the centre of mass is
    /// moved and the inertia is turned with it (R * I * R^T).
    ///
    /// Use this to bring a part measured in world coordinates into a link
    /// frame: `props.transformed(&link_world_frame.inverse())`.
    pub fn transformed(&self, frame: &Frame) -> MassProps {
        let r = frame.matrix();
        let i = mat_mul(&mat_mul(&r, &self.inertia_matrix()), &transpose(&r));
        MassProps {
            volume_mm3: self.volume_mm3,
            mass_kg: self.mass_kg,
            com_mm: frame.apply(self.com_mm),
            inertia: from_matrix(&i),
        }
    }

    /// Several bodies joined into one, for a link made of several parts. All
    /// parts must be expressed in the same frame. Uses the parallel axis
    /// theorem to move each part's inertia to the shared centre of mass.
    pub fn combine(parts: &[MassProps]) -> MassProps {
        let volume: f64 = parts.iter().map(|p| p.volume_mm3).sum();
        let mass: f64 = parts.iter().map(|p| p.mass_kg).sum();
        if mass <= 0.0 {
            return MassProps {
                volume_mm3: volume,
                ..MassProps::ZERO
            };
        }
        let mut com = [0.0; 3];
        for p in parts {
            for (c, pc) in com.iter_mut().zip(p.com_mm) {
                *c += p.mass_kg * pc / mass;
            }
        }
        let mut total = [[0.0; 3]; 3];
        for p in parts {
            // Offset from the shared centre to this part's centre, in metres.
            let d: [f64; 3] = std::array::from_fn(|k| (p.com_mm[k] - com[k]) / 1000.0);
            let d2 = dot(d, d);
            let i = p.inertia_matrix();
            for (a, row) in total.iter_mut().enumerate() {
                for (b, cell) in row.iter_mut().enumerate() {
                    let delta = if a == b { 1.0 } else { 0.0 };
                    *cell += i[a][b] + p.mass_kg * (d2 * delta - d[a] * d[b]);
                }
            }
        }
        MassProps {
            volume_mm3: volume,
            mass_kg: mass,
            com_mm: com,
            inertia: from_matrix(&total),
        }
    }
}

fn from_matrix(i: &[[f64; 3]; 3]) -> [f64; 6] {
    [i[0][0], i[1][1], i[2][2], i[0][1], i[0][2], i[1][2]]
}

/// Works out volume, mass, centre of mass and inertia of a closed triangle
/// mesh given in millimetres, at a density in kg/m^3.
///
/// It sums signed tetrahedra with the divergence theorem (Eberly's
/// "Polyhedral Mass Properties"). The sums are taken about the middle of the
/// mesh's bounding box rather than the origin, so a small part far from the
/// origin loses no precision. Triangles should wind anticlockwise seen from
/// outside; a mesh that is inside out throughout is measured as if it were
/// the right way round. A mesh with no enclosed volume has zero mass, and its
/// centre is the middle of its bounding box.
pub fn mass_properties(tris: &[[[f32; 3]; 3]], density_kg_m3: f64) -> MassProps {
    if tris.is_empty() {
        return MassProps::ZERO;
    }
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for v in tris.iter().flatten() {
        for k in 0..3 {
            lo[k] = lo[k].min(f64::from(v[k]));
            hi[k] = hi[k].max(f64::from(v[k]));
        }
    }
    let centre: [f64; 3] = std::array::from_fn(|k| 0.5 * (lo[k] + hi[k]));

    // s[0] = volume, s[1..4] = first moments, s[4..7] = x^2, y^2, z^2,
    // s[7..10] = xy, yz, zx, all integrated over the volume.
    let mut s = [0.0f64; 10];
    for t in tris {
        let p: [[f64; 3]; 3] =
            std::array::from_fn(|i| std::array::from_fn(|k| f64::from(t[i][k]) - centre[k]));
        let d = cross(sub(p[1], p[0]), sub(p[2], p[0]));
        let ex = subexpressions(p[0][0], p[1][0], p[2][0]);
        let ey = subexpressions(p[0][1], p[1][1], p[2][1]);
        let ez = subexpressions(p[0][2], p[1][2], p[2][2]);
        s[0] += d[0] * ex.f1;
        s[1] += d[0] * ex.f2;
        s[2] += d[1] * ey.f2;
        s[3] += d[2] * ez.f2;
        s[4] += d[0] * ex.f3;
        s[5] += d[1] * ey.f3;
        s[6] += d[2] * ez.f3;
        s[7] += d[0] * (p[0][1] * ex.g[0] + p[1][1] * ex.g[1] + p[2][1] * ex.g[2]);
        s[8] += d[1] * (p[0][2] * ey.g[0] + p[1][2] * ey.g[1] + p[2][2] * ey.g[2]);
        s[9] += d[2] * (p[0][0] * ez.g[0] + p[1][0] * ez.g[1] + p[2][0] * ez.g[2]);
    }
    s[0] /= 6.0;
    for v in &mut s[1..4] {
        *v /= 24.0;
    }
    for v in &mut s[4..7] {
        *v /= 60.0;
    }
    for v in &mut s[7..10] {
        *v /= 120.0;
    }
    if s[0] < 0.0 {
        for v in &mut s {
            *v = -*v;
        }
    }
    let volume = s[0];
    let size = (0..3).map(|k| hi[k] - lo[k]).fold(0.0, f64::max);
    if !volume.is_finite() || volume <= 1e-12 * size * size * size {
        return MassProps {
            com_mm: centre,
            ..MassProps::ZERO
        };
    }
    let c = [s[1] / volume, s[2] / volume, s[3] / volume];
    // Second moments about the centre of mass, mm^5.
    let xx = s[4] - volume * c[0] * c[0];
    let yy = s[5] - volume * c[1] * c[1];
    let zz = s[6] - volume * c[2] * c[2];
    let xy = s[7] - volume * c[0] * c[1];
    let yz = s[8] - volume * c[1] * c[2];
    let zx = s[9] - volume * c[2] * c[0];
    // Density in kg/mm^3, and mm^2 to m^2.
    let k = density_kg_m3 / 1e9 / 1e6;
    MassProps {
        volume_mm3: volume,
        mass_kg: volume * density_kg_m3 / 1e9,
        com_mm: [c[0] + centre[0], c[1] + centre[1], c[2] + centre[2]],
        inertia: [
            (yy + zz) * k,
            (xx + zz) * k,
            (xx + yy) * k,
            -xy * k,
            -zx * k,
            -yz * k,
        ],
    }
}

struct Sub {
    f1: f64,
    f2: f64,
    f3: f64,
    g: [f64; 3],
}

fn subexpressions(w0: f64, w1: f64, w2: f64) -> Sub {
    let temp0 = w0 + w1;
    let f1 = temp0 + w2;
    let temp1 = w0 * w0;
    let temp2 = temp1 + w1 * temp0;
    let f2 = temp2 + w2 * f1;
    let f3 = w0 * temp1 + w1 * temp2 + w2 * f2;
    Sub {
        f1,
        f2,
        f3,
        g: [f2 + w0 * (f1 + w0), f2 + w1 * (f1 + w1), f2 + w2 * (f1 + w2)],
    }
}

// ---------------------------------------------------------------------------
// STL
// ---------------------------------------------------------------------------

/// Writes triangles as binary STL with a facet normal per triangle.
///
/// Every coordinate is multiplied by `scale`; pass 0.001 to turn millimetres
/// into the metres that URDF and MJCF expect. Degenerate triangles get a zero
/// normal. The file is 84 + 50 * n bytes long.
pub fn stl_binary(tris: &[[[f32; 3]; 3]], scale: f32) -> Vec<u8> {
    let mut out = Vec::with_capacity(84 + 50 * tris.len());
    // The header must not start with "solid", or some readers take the file for ASCII STL.
    let mut header = [0u8; 80];
    let text = b"Mantis binary STL";
    header[..text.len()].copy_from_slice(text);
    out.extend_from_slice(&header);
    out.extend_from_slice(&u32::try_from(tris.len()).unwrap_or(u32::MAX).to_le_bytes());
    for t in tris {
        let v: [[f32; 3]; 3] = std::array::from_fn(|i| std::array::from_fn(|k| t[i][k] * scale));
        let p: [[f64; 3]; 3] = std::array::from_fn(|i| v[i].map(f64::from));
        let n = cross(sub(p[1], p[0]), sub(p[2], p[0]));
        let len = dot(n, n).sqrt();
        let n = if len > 0.0 && len.is_finite() {
            n.map(|c| (c / len) as f32)
        } else {
            [0.0; 3]
        };
        for c in n.iter().chain(v.iter().flatten()) {
            out.extend_from_slice(&c.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out
}

// ---------------------------------------------------------------------------
// Frames and rotations
// ---------------------------------------------------------------------------

/// A position and orientation: where one frame sits inside another.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Frame {
    /// Position in millimetres.
    pub xyz: [f64; 3],
    /// degrees, URDF convention: fixed-axis roll about X, then pitch about Y, then yaw about Z
    pub rpy: [f64; 3],
}

impl Frame {
    /// No offset and no rotation.
    pub const IDENTITY: Frame = Frame {
        xyz: [0.0; 3],
        rpy: [0.0; 3],
    };

    /// The rotation part as a matrix.
    pub fn matrix(&self) -> [[f64; 3]; 3] {
        rpy_to_matrix(self.rpy)
    }

    /// Takes a point given in this frame and returns it in the outer frame.
    pub fn apply(&self, p: [f64; 3]) -> [f64; 3] {
        add(mat_vec(&self.matrix(), p), self.xyz)
    }

    /// `self` followed by `inner`, where `inner` is given relative to `self`.
    /// The result is `inner` expressed in the frame `self` is given in.
    pub fn compose(&self, inner: &Frame) -> Frame {
        let r = mat_mul(&self.matrix(), &inner.matrix());
        Frame {
            xyz: self.apply(inner.xyz),
            rpy: matrix_to_rpy(&r),
        }
    }

    /// The frame that undoes this one.
    pub fn inverse(&self) -> Frame {
        let rt = transpose(&self.matrix());
        let t = mat_vec(&rt, self.xyz);
        Frame {
            xyz: [-t[0], -t[1], -t[2]],
            rpy: matrix_to_rpy(&rt),
        }
    }

    /// This frame seen from `parent`, when both are given in the same outer
    /// frame (for example two solved part poses in world coordinates). This is
    /// how a joint origin is found from the world poses of its two links.
    pub fn relative_to(&self, parent: &Frame) -> Frame {
        parent.inverse().compose(self)
    }
}

/// Moves every vertex of a mesh by `frame` (points in the frame come out in
/// the outer frame). Use `frame.inverse()` to bring world geometry into a
/// link frame before writing the link's STL.
pub fn transform_mesh(tris: &[[[f32; 3]; 3]], frame: &Frame) -> Vec<[[f32; 3]; 3]> {
    let r = frame.matrix();
    tris.iter()
        .map(|t| {
            t.map(|v| {
                let p = add(mat_vec(&r, v.map(f64::from)), frame.xyz);
                p.map(|c| c as f32)
            })
        })
        .collect()
}

/// Rotation matrix for roll, pitch and yaw in degrees, URDF convention:
/// R = Rz(yaw) * Ry(pitch) * Rx(roll).
pub fn rpy_to_matrix(rpy_deg: [f64; 3]) -> [[f64; 3]; 3] {
    let (sr, cr) = rpy_deg[0].to_radians().sin_cos();
    let (sp, cp) = rpy_deg[1].to_radians().sin_cos();
    let (sy, cy) = rpy_deg[2].to_radians().sin_cos();
    [
        [cy * cp, cy * sp * sr - sy * cr, cy * sp * cr + sy * sr],
        [sy * cp, sy * sp * sr + cy * cr, sy * sp * cr - cy * sr],
        [-sp, cp * sr, cp * cr],
    ]
}

/// Roll, pitch and yaw in degrees for a rotation matrix, URDF convention
/// (R = Rz(yaw) * Ry(pitch) * Rx(roll)). Pitch is in [-90, 90].
///
/// At pitch = +-90 degrees roll and yaw turn about the same axis, so only
/// their sum or difference is known; yaw is then set to 0 and roll carries
/// the turn. Roll is always found from what is left after taking yaw and
/// pitch out, so angles just short of +-90 still rebuild the same matrix.
pub fn matrix_to_rpy(m: &[[f64; 3]; 3]) -> [f64; 3] {
    let c = m[0][0].hypot(m[1][0]);
    let pitch = (-m[2][0]).atan2(c);
    let yaw = if c > 1e-12 { m[1][0].atan2(m[0][0]) } else { 0.0 };
    // N = Ry(pitch)^T * Rz(yaw)^T * M should be a pure turn about X.
    let rest = mat_mul(
        &transpose(&rpy_to_matrix([0.0, pitch.to_degrees(), yaw.to_degrees()])),
        m,
    );
    let roll = rest[2][1].atan2(rest[1][1]);
    [roll.to_degrees(), pitch.to_degrees(), yaw.to_degrees()]
}

/// Roll, pitch and yaw in degrees as a unit quaternion [w, x, y, z], the order
/// MuJoCo uses.
pub fn rpy_to_quat(rpy_deg: [f64; 3]) -> [f64; 4] {
    let (sr, cr) = (rpy_deg[0].to_radians() / 2.0).sin_cos();
    let (sp, cp) = (rpy_deg[1].to_radians() / 2.0).sin_cos();
    let (sy, cy) = (rpy_deg[2].to_radians() / 2.0).sin_cos();
    [
        cr * cp * cy + sr * sp * sy,
        sr * cp * cy - cr * sp * sy,
        cr * sp * cy + sr * cp * sy,
        cr * cp * sy - sr * sp * cy,
    ]
}

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn mat_vec(m: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [dot(m[0], v), dot(m[1], v), dot(m[2], v)]
}

fn mat_mul(a: &[[f64; 3]; 3], b: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}

fn transpose(m: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    std::array::from_fn(|i| std::array::from_fn(|j| m[j][i]))
}

// ---------------------------------------------------------------------------
// The robot
// ---------------------------------------------------------------------------

/// One rigid body of the robot.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Link {
    /// Unique name.
    pub name: String,
    /// relative file name of its STL, already in the link frame
    ///
    /// The STL should be in metres (written with `stl_binary(tris, 0.001)`),
    /// because neither URDF nor MJCF output scales meshes.
    pub mesh: Option<String>,
    /// Red, green, blue and alpha, each 0 to 1.
    pub color: [f32; 4],
    /// com expressed in the link frame
    pub mass: MassProps,
}

/// How a joint lets its child move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JointKind {
    /// No movement.
    Fixed,
    /// Turns about the axis between two limits.
    Revolute,
    /// Turns about the axis without end.
    Continuous,
    /// Slides along the axis.
    Prismatic,
    /// Turns freely about a point.
    Ball,
}

impl JointKind {
    /// The kind as written in files: "fixed", "revolute" and so on.
    pub fn name(self) -> &'static str {
        match self {
            JointKind::Fixed => "fixed",
            JointKind::Revolute => "revolute",
            JointKind::Continuous => "continuous",
            JointKind::Prismatic => "prismatic",
            JointKind::Ball => "ball",
        }
    }

    /// True for every kind except fixed.
    pub fn moves(self) -> bool {
        self != JointKind::Fixed
    }

    /// Simulator units per app unit for this joint's position: radians per
    /// degree for turning joints, metres per millimetre for sliding joints.
    /// None for fixed and ball joints, which have no single position.
    pub fn si_per_app_unit(self) -> Option<f64> {
        match self {
            JointKind::Revolute | JointKind::Continuous => Some(PI / 180.0),
            JointKind::Prismatic => Some(0.001),
            JointKind::Fixed | JointKind::Ball => None,
        }
    }
}

/// A connection between a parent link and a child link.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Joint {
    /// Unique name.
    pub name: String,
    /// How the child moves.
    pub kind: JointKind,
    /// Name of the parent link.
    pub parent: String,
    /// Name of the child link.
    pub child: String,
    /// child link frame relative to parent link frame at joint value 0
    pub origin: Frame,
    /// in the joint frame, unit
    ///
    /// The joint frame is the child link frame. A non-unit axis is scaled to
    /// unit length on output. Ignored for fixed and ball joints.
    pub axis: [f64; 3],
    /// degrees for revolute, mm for prismatic
    pub limits: Option<[f64; 2]>,
    /// N*m or N
    pub effort: Option<f64>,
    /// deg/s or mm/s
    pub velocity: Option<f64>,
    /// Viscous damping in simulator units (N*m*s/rad or N*s/m), written unchanged.
    pub damping: f64,
    /// Dry friction in simulator units (N*m or N), written unchanged.
    pub friction: f64,
}

/// One joint follows another: follower = ratio * leader + offset (gear pairs, rack and pinion, lead screws). Units of ratio: follower units per leader unit, in app units (deg, mm).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Coupling {
    /// Name of the joint that is driven.
    pub follower: String,
    /// Name of the joint that drives it.
    pub leader: String,
    /// Follower units per leader unit (deg/deg, mm/deg, deg/mm or mm/mm).
    pub ratio: f64,
    /// Follower position when the leader is at 0, in follower units.
    pub offset: f64,
}

impl Coupling {
    /// The ratio and offset in simulator units (radians and metres), given
    /// the kinds of the two joints. For a rack driven by a pinion the ratio is
    /// mm per degree and the result is metres per radian. None when either
    /// joint is fixed or ball.
    pub fn in_si(&self, follower: JointKind, leader: JointKind) -> Option<(f64, f64)> {
        let kf = follower.si_per_app_unit()?;
        let kl = leader.si_per_app_unit()?;
        Some((self.ratio * kf / kl, self.offset * kf))
    }
}

/// A whole robot: a tree of links joined by joints, hanging from `root`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Robot {
    /// Name of the model.
    pub name: String,
    /// Name of the link at the top of the tree. It is fixed to the world in MJCF.
    pub root: String,
    /// Every link.
    pub links: Vec<Link>,
    /// Every joint.
    pub joints: Vec<Joint>,
    /// Joints that follow other joints.
    pub couplings: Vec<Coupling>,
}

/// URDF has no ball joint, so a ball joint is written as three continuous
/// joints about X, Y and Z joined by two tiny links. These are their names.
fn ball_dummy_links(joint: &str) -> [String; 2] {
    [format!("{joint}_1"), format!("{joint}_2")]
}

fn ball_sub_joints(joint: &str) -> [String; 3] {
    [format!("{joint}_x"), format!("{joint}_y"), format!("{joint}_z")]
}

/// Mass of each dummy link used for a ball joint in URDF, kg.
const DUMMY_MASS: f64 = 1e-6;
/// Inertia of each dummy link used for a ball joint in URDF, kg*m^2.
const DUMMY_INERTIA: f64 = 1e-9;
/// Default effort when a joint gives none, N*m or N.
const DEFAULT_EFFORT: f64 = 10.0;
/// Default speed when a joint gives none, rad/s or m/s.
const DEFAULT_VELOCITY: f64 = 1.0;
/// URDF needs limits on a sliding joint; one without them gets +-this many mm.
const UNLIMITED_PRISMATIC_MM: f64 = 1000.0;

/// Checks that the robot can be written out.
///
/// Returns an error, listing every problem found, when: a name is empty or
/// used twice, the root is missing, a joint names a link that does not exist,
/// a link has two parents, the root has a parent, joints form a loop, a link
/// cannot be reached from the root, a moving joint has a zero axis, a number
/// is not finite, limits are the wrong way round, damping or friction is
/// negative, or a coupling names a missing, fixed or ball joint, couples a
/// joint to itself, or drives the same joint twice.
///
/// Otherwise returns warnings: links with no mass, inertias that no real body
/// could have, axes that are not unit length, limits that will be ignored,
/// turning or sliding joints without limits (which URDF needs), and
/// couplings whose leader itself follows another joint.
pub fn validate(r: &Robot) -> Result<Vec<String>, String> {
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    if r.name.trim().is_empty() {
        errors.push("the robot has no name".into());
    }

    let mut link_ix: HashMap<&str, usize> = HashMap::new();
    for (i, l) in r.links.iter().enumerate() {
        if l.name.is_empty() {
            errors.push(format!("link number {} has no name", i + 1));
        } else if link_ix.insert(&l.name, i).is_some() {
            errors.push(format!("two links are named \"{}\"", l.name));
        }
        let m = &l.mass;
        let finite = m.mass_kg.is_finite()
            && m.com_mm.iter().all(|v| v.is_finite())
            && m.inertia.iter().all(|v| v.is_finite());
        if !finite {
            errors.push(format!("link \"{}\" has a mass, centre or inertia that is not a number", l.name));
        } else if m.mass_kg < 0.0 {
            errors.push(format!("link \"{}\" has negative mass", l.name));
        } else if m.mass_kg == 0.0 {
            let geom = if l.mesh.is_none() { " and no mesh" } else { "" };
            warnings.push(format!(
                "link \"{}\" has zero mass{geom}; it is written without inertial data, which simulators may reject for a moving link",
                l.name
            ));
        } else {
            let [xx, yy, zz, ..] = m.inertia;
            let tol = 1e-9 * (xx.abs() + yy.abs() + zz.abs());
            if xx < -tol || yy < -tol || zz < -tol || xx + yy < zz - tol || yy + zz < xx - tol || xx + zz < yy - tol {
                warnings.push(format!(
                    "link \"{}\" has an inertia no real body could have (each diagonal term must be at most the sum of the other two)",
                    l.name
                ));
            }
        }
    }

    let mut joint_ix: HashMap<&str, usize> = HashMap::new();
    for (i, j) in r.joints.iter().enumerate() {
        if j.name.is_empty() {
            errors.push(format!("joint number {} has no name", i + 1));
        } else if joint_ix.insert(&j.name, i).is_some() {
            errors.push(format!("two joints are named \"{}\"", j.name));
        }
    }

    let root = link_ix.get(r.root.as_str()).copied();
    if root.is_none() {
        errors.push(format!("the root link \"{}\" does not exist", r.root));
    }

    // Parent link of each link, found through its joint.
    let mut parent_of: Vec<Option<usize>> = vec![None; r.links.len()];
    let mut parent_joint: Vec<Option<usize>> = vec![None; r.links.len()];
    for (ji, j) in r.joints.iter().enumerate() {
        let p = link_ix.get(j.parent.as_str()).copied();
        let c = link_ix.get(j.child.as_str()).copied();
        if p.is_none() {
            errors.push(format!("joint \"{}\" names parent link \"{}\", which does not exist", j.name, j.parent));
        }
        if c.is_none() {
            errors.push(format!("joint \"{}\" names child link \"{}\", which does not exist", j.name, j.child));
        }
        if let (Some(p), Some(c)) = (p, c) {
            if p == c {
                errors.push(format!("joint \"{}\" joins link \"{}\" to itself", j.name, j.parent));
            } else if Some(c) == root {
                errors.push(format!(
                    "the root link \"{}\" cannot be the child of joint \"{}\"",
                    j.child, j.name
                ));
            } else if let Some(other) = parent_joint[c] {
                errors.push(format!(
                    "link \"{}\" has two parents, through joints \"{}\" and \"{}\"; a robot must be a tree",
                    j.child, r.joints[other].name, j.name
                ));
            } else {
                parent_of[c] = Some(p);
                parent_joint[c] = Some(ji);
            }
        }
        check_joint(j, &mut errors, &mut warnings);
    }

    // Loops: follow parents upwards from every link.
    let mut in_loop = vec![false; r.links.len()];
    for start in 0..r.links.len() {
        let mut path: Vec<usize> = Vec::new();
        let mut cur = start;
        loop {
            if in_loop[cur] {
                break;
            }
            if let Some(pos) = path.iter().position(|&x| x == cur) {
                let cycle = &path[pos..];
                for &l in cycle {
                    in_loop[l] = true;
                }
                let names: Vec<String> = cycle
                    .iter()
                    .filter_map(|&l| parent_joint[l].map(|j| format!("\"{}\"", r.joints[j].name)))
                    .collect();
                errors.push(format!("joints {} form a loop; a robot must be a tree", names.join(", ")));
                break;
            }
            path.push(cur);
            match parent_of[cur] {
                Some(p) => cur = p,
                None => break,
            }
        }
    }

    // Everything must hang from the root.
    if let Some(root) = root {
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); r.links.len()];
        for (c, p) in parent_of.iter().enumerate() {
            if let Some(p) = p {
                children[*p].push(c);
            }
        }
        let mut seen = vec![false; r.links.len()];
        let mut stack = vec![root];
        while let Some(l) = stack.pop() {
            if !seen[l] {
                seen[l] = true;
                stack.extend(&children[l]);
            }
        }
        for (i, l) in r.links.iter().enumerate() {
            if !seen[i] && !in_loop[i] && link_ix.get(l.name.as_str()) == Some(&i) {
                errors.push(format!(
                    "link \"{}\" is not connected to the root link \"{}\"",
                    l.name, r.root
                ));
            }
        }
    }

    // Names made up for ball joints in URDF must not clash.
    for j in r.joints.iter().filter(|j| j.kind == JointKind::Ball) {
        for n in ball_dummy_links(&j.name) {
            if link_ix.contains_key(n.as_str()) {
                errors.push(format!(
                    "link \"{n}\" clashes with a helper link made for ball joint \"{}\"",
                    j.name
                ));
            }
        }
        for n in ball_sub_joints(&j.name) {
            if joint_ix.contains_key(n.as_str()) {
                errors.push(format!(
                    "joint \"{n}\" clashes with a helper joint made for ball joint \"{}\"",
                    j.name
                ));
            }
        }
    }

    // Couplings.
    let mut followers: HashSet<&str> = HashSet::new();
    for c in &r.couplings {
        let mut ok = true;
        for (role, name) in [("follower", &c.follower), ("leader", &c.leader)] {
            match joint_ix.get(name.as_str()).map(|&i| r.joints[i].kind) {
                None => {
                    errors.push(format!("a coupling's {role} \"{name}\" is not a joint"));
                    ok = false;
                }
                Some(JointKind::Fixed) => {
                    errors.push(format!("a coupling's {role} \"{name}\" is a fixed joint, which cannot move"));
                    ok = false;
                }
                Some(JointKind::Ball) => {
                    errors.push(format!(
                        "a coupling's {role} \"{name}\" is a ball joint, which has no single position to couple"
                    ));
                    ok = false;
                }
                Some(_) => {}
            }
        }
        if !c.ratio.is_finite() || !c.offset.is_finite() {
            errors.push(format!("the coupling of \"{}\" to \"{}\" has a ratio or offset that is not a number", c.follower, c.leader));
        }
        if c.follower == c.leader {
            errors.push(format!("joint \"{}\" is coupled to itself", c.follower));
        } else if ok && !followers.insert(&c.follower) {
            errors.push(format!("joint \"{}\" follows more than one joint", c.follower));
        }
    }
    for c in &r.couplings {
        if followers.contains(c.leader.as_str()) {
            warnings.push(format!(
                "joint \"{}\" follows \"{}\", which itself follows another joint; some simulators do not chain couplings",
                c.follower, c.leader
            ));
        }
    }

    if errors.is_empty() {
        Ok(warnings)
    } else {
        Err(errors.join("\n"))
    }
}

fn check_joint(j: &Joint, errors: &mut Vec<String>, warnings: &mut Vec<String>) {
    let name = &j.name;
    let numbers = j.origin.xyz.iter().chain(&j.origin.rpy).chain(&j.axis);
    let mut finite = numbers.copied().all(f64::is_finite)
        && j.damping.is_finite()
        && j.friction.is_finite();
    finite &= j.limits.is_none_or(|l| l.iter().all(|v| v.is_finite()));
    finite &= j.effort.is_none_or(f64::is_finite) && j.velocity.is_none_or(f64::is_finite);
    if !finite {
        errors.push(format!("joint \"{name}\" has a number that is not finite"));
        return;
    }
    if j.damping < 0.0 || j.friction < 0.0 {
        errors.push(format!("joint \"{name}\" has negative damping or friction"));
    }
    if j.effort.is_some_and(|e| e <= 0.0) || j.velocity.is_some_and(|v| v <= 0.0) {
        errors.push(format!("joint \"{name}\" has an effort or speed limit that is not positive"));
    }
    let has_axis = matches!(j.kind, JointKind::Revolute | JointKind::Continuous | JointKind::Prismatic);
    if has_axis {
        let len = dot(j.axis, j.axis).sqrt();
        if len < 1e-12 {
            errors.push(format!("joint \"{name}\" moves but its axis is zero"));
        } else if (len - 1.0).abs() > 1e-6 {
            warnings.push(format!("joint \"{name}\" has an axis of length {len}; it is scaled to length 1"));
        }
    }
    match (j.kind, j.limits) {
        (JointKind::Revolute | JointKind::Prismatic, Some([lo, hi])) if lo > hi => {
            errors.push(format!("joint \"{name}\" has its lower limit {lo} above its upper limit {hi}"));
        }
        (JointKind::Revolute, None) => warnings.push(format!(
            "revolute joint \"{name}\" has no limits; URDF needs them, so it is written there as continuous"
        )),
        (JointKind::Prismatic, None) => warnings.push(format!(
            "prismatic joint \"{name}\" has no limits; URDF needs them, so it is written there with +-{UNLIMITED_PRISMATIC_MM} mm"
        )),
        (JointKind::Fixed | JointKind::Continuous | JointKind::Ball, Some(_)) => {
            warnings.push(format!("joint \"{name}\" is {} so its limits are ignored", j.kind.name()));
        }
        _ => {}
    }
}

/// The robot as a tree, built once it has passed `validate`.
struct Tree<'a> {
    robot: &'a Robot,
    /// Links from the root down, depth first, in the order joints are listed.
    link_order: Vec<usize>,
    /// Joints in the same order.
    joint_order: Vec<usize>,
    /// Joints under each link.
    children: Vec<Vec<usize>>,
    link_ix: HashMap<&'a str, usize>,
    joint_ix: HashMap<&'a str, usize>,
}

impl<'a> Tree<'a> {
    fn new(robot: &'a Robot) -> Tree<'a> {
        let link_ix: HashMap<&str, usize> =
            robot.links.iter().enumerate().map(|(i, l)| (l.name.as_str(), i)).collect();
        let joint_ix: HashMap<&str, usize> =
            robot.joints.iter().enumerate().map(|(i, j)| (j.name.as_str(), i)).collect();
        let mut children = vec![Vec::new(); robot.links.len()];
        for (ji, j) in robot.joints.iter().enumerate() {
            children[link_ix[j.parent.as_str()]].push(ji);
        }
        let mut link_order = Vec::new();
        let mut joint_order = Vec::new();
        let mut stack: Vec<(usize, Option<usize>)> = vec![(link_ix[robot.root.as_str()], None)];
        while let Some((l, via)) = stack.pop() {
            link_order.push(l);
            joint_order.extend(via);
            for &ji in children[l].iter().rev() {
                stack.push((link_ix[robot.joints[ji].child.as_str()], Some(ji)));
            }
        }
        Tree {
            robot,
            link_order,
            joint_order,
            children,
            link_ix,
            joint_ix,
        }
    }

    fn child_of(&self, joint: usize) -> usize {
        self.link_ix[self.robot.joints[joint].child.as_str()]
    }

    /// The coupling that drives a joint, with its ratio and offset in simulator units.
    fn coupling_of(&self, joint: &Joint) -> Option<(&'a Coupling, f64, f64)> {
        let c = self.robot.couplings.iter().find(|c| c.follower == joint.name)?;
        let leader = &self.robot.joints[*self.joint_ix.get(c.leader.as_str())?];
        let (m, o) = c.in_si(joint.kind, leader.kind)?;
        Some((c, m, o))
    }
}

// ---------------------------------------------------------------------------
// XML writing
// ---------------------------------------------------------------------------

struct Xml {
    out: String,
    depth: usize,
}

type Attrs<'a> = [(&'a str, String)];

impl Xml {
    fn new() -> Xml {
        Xml {
            out: String::new(),
            depth: 0,
        }
    }

    fn line(&mut self, s: &str) {
        for _ in 0..self.depth {
            self.out.push_str("  ");
        }
        self.out.push_str(s);
        self.out.push('\n');
    }

    fn start(name: &str, attrs: &Attrs) -> String {
        let mut s = format!("<{name}");
        for (k, v) in attrs {
            s.push(' ');
            s.push_str(k);
            s.push_str("=\"");
            s.push_str(&escape(v));
            s.push('"');
        }
        s
    }

    fn open(&mut self, name: &str, attrs: &Attrs) {
        let s = Xml::start(name, attrs) + ">";
        self.line(&s);
        self.depth += 1;
    }

    fn empty(&mut self, name: &str, attrs: &Attrs) {
        let s = Xml::start(name, attrs) + "/>";
        self.line(&s);
    }

    fn close(&mut self, name: &str) {
        self.depth -= 1;
        self.line(&format!("</{name}>"));
    }

    fn comment(&mut self, text: &str) {
        let mut t: String = text.chars().filter(|&c| xml_char(c)).collect();
        while t.contains("--") {
            t = t.replace("--", "- -");
        }
        self.line(&format!("<!-- {t} -->"));
    }
}

fn xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r') || (c >= ' ' && c != '\u{FFFE}' && c != '\u{FFFF}')
}

/// Escapes text for use inside a double-quoted XML attribute. Characters XML
/// cannot hold at all are dropped.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            c if xml_char(c) => out.push(c),
            _ => {}
        }
    }
    out
}

/// A number as short text that reads back to the same value.
fn num(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let a = v.abs();
    if (1e-4..1e12).contains(&a) {
        format!("{v}")
    } else {
        format!("{v:e}")
    }
}

/// Like `num`, but rounding-noise around zero is written as 0. For positions,
/// angles, axes and quaternions, not for masses or inertias.
fn snap(v: f64) -> String {
    num(if v.abs() < 1e-12 { 0.0 } else { v })
}

fn list(values: &[f64], f: fn(f64) -> String) -> String {
    values.iter().map(|&v| f(v)).collect::<Vec<_>>().join(" ")
}

fn mm_to_m(v: [f64; 3]) -> [f64; 3] {
    v.map(|c| c / 1000.0)
}

fn unit(v: [f64; 3]) -> [f64; 3] {
    let len = dot(v, v).sqrt();
    v.map(|c| c / len)
}

fn rgba(c: [f32; 4]) -> String {
    c.iter()
        .map(|v| format!("{}", v.clamp(0.0, 1.0)))
        .collect::<Vec<_>>()
        .join(" ")
}

fn header(x: &mut Xml, warnings: &[String]) {
    x.comment("Written by Mantis. Lengths are in metres, angles in radians, masses in kilograms.");
    for w in warnings {
        x.comment(&format!("Warning: {w}"));
    }
}

// ---------------------------------------------------------------------------
// URDF
// ---------------------------------------------------------------------------

/// Writes the robot as URDF.
///
/// Each link gets its inertial data (when it has mass), and a visual and a
/// collision mesh `{mesh_dir}/{file}` (when it has a mesh) with its colour.
/// Joints are written as fixed, revolute, continuous or prismatic. A ball
/// joint, which URDF lacks, becomes three continuous joints about X, Y and Z
/// named `{joint}_x`, `{joint}_y` and `{joint}_z`, joined by two tiny links
/// named `{joint}_1` and `{joint}_2`. Missing effort and speed limits default
/// to 10 and 1 rad/s (or 1 m/s). A coupling becomes a `<mimic>` on the
/// follower, with its ratio and offset converted to radians and metres.
///
/// Fails with the message from `validate` when the robot is not valid;
/// warnings are written into the file as comments.
pub fn urdf(r: &Robot, mesh_dir: &str) -> Result<String, String> {
    let warnings = validate(r)?;
    let t = Tree::new(r);
    let mut x = Xml::new();
    x.line("<?xml version=\"1.0\"?>");
    header(&mut x, &warnings);
    x.open("robot", &[("name", r.name.clone())]);
    for &li in &t.link_order {
        urdf_link(&mut x, &r.links[li], mesh_dir);
    }
    for &ji in &t.joint_order {
        let j = &r.joints[ji];
        let dynamics = Some((j.damping, j.friction));
        let mimic = t.coupling_of(j).map(|(c, m, o)| (c.leader.as_str(), m, o));
        let kf = j.kind.si_per_app_unit().unwrap_or(PI / 180.0);
        let effort = j.effort.unwrap_or(DEFAULT_EFFORT);
        let velocity = j.velocity.map_or(DEFAULT_VELOCITY, |v| v * kf);
        // Effort and speed only, for joints with no position limits.
        let soft_limit = (j.effort.is_some() || j.velocity.is_some()).then_some((None, effort, velocity));
        let mut uj = UrdfJoint {
            name: j.name.clone(),
            kind: "fixed",
            origin: j.origin.clone(),
            parent: &j.parent,
            child: &j.child,
            axis: None,
            limit: None,
            dynamics: None,
            mimic,
        };
        match j.kind {
            JointKind::Fixed => {
                uj.mimic = None;
                urdf_joint(&mut x, &uj);
            }
            JointKind::Revolute | JointKind::Prismatic | JointKind::Continuous => {
                uj.axis = Some(unit(j.axis));
                uj.dynamics = dynamics;
                uj.kind = match j.kind {
                    JointKind::Prismatic => "prismatic",
                    JointKind::Revolute if j.limits.is_some() => "revolute",
                    _ => "continuous",
                };
                uj.limit = match (j.kind, j.limits) {
                    (JointKind::Continuous, _) | (JointKind::Revolute, None) => soft_limit,
                    (JointKind::Prismatic, None) => {
                        x.comment(&format!(
                            "\"{}\" has no limits in Mantis; URDF needs them, so +-{UNLIMITED_PRISMATIC_MM} mm is used",
                            j.name
                        ));
                        let l = UNLIMITED_PRISMATIC_MM / 1000.0;
                        Some((Some([-l, l]), effort, velocity))
                    }
                    (_, Some([lo, hi])) => Some((Some([lo * kf, hi * kf]), effort, velocity)),
                    // Not reached: fixed and ball joints are handled in their own arms.
                    (JointKind::Fixed | JointKind::Ball, None) => None,
                };
                if j.kind == JointKind::Revolute && j.limits.is_none() {
                    x.comment(&format!(
                        "\"{}\" is revolute without limits in Mantis, so it is written as continuous",
                        j.name
                    ));
                }
                urdf_joint(&mut x, &uj);
            }
            JointKind::Ball => {
                let links = ball_dummy_links(&j.name);
                let joints = ball_sub_joints(&j.name);
                x.comment(&format!(
                    "Ball joint \"{}\": URDF has no ball joint, so it is written as three continuous joints \"{}\", \"{}\" and \"{}\" about X, Y and Z, joined by tiny links \"{}\" and \"{}\" ({DUMMY_MASS} kg each)",
                    j.name, joints[0], joints[1], joints[2], links[0], links[1]
                ));
                for l in &links {
                    x.open("link", &[("name", l.clone())]);
                    urdf_inertial(&mut x, [0.0; 3], DUMMY_MASS, [DUMMY_INERTIA, DUMMY_INERTIA, DUMMY_INERTIA, 0.0, 0.0, 0.0]);
                    x.close("link");
                }
                let parents = [j.parent.as_str(), links[0].as_str(), links[1].as_str()];
                let childs = [links[0].as_str(), links[1].as_str(), j.child.as_str()];
                let axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
                for k in 0..3 {
                    urdf_joint(
                        &mut x,
                        &UrdfJoint {
                            name: joints[k].clone(),
                            kind: "continuous",
                            origin: if k == 0 { j.origin.clone() } else { Frame::IDENTITY },
                            parent: parents[k],
                            child: childs[k],
                            axis: Some(axes[k]),
                            limit: soft_limit,
                            dynamics,
                            mimic: None,
                        },
                    );
                }
            }
        }
    }
    x.close("robot");
    Ok(x.out)
}

struct UrdfJoint<'a> {
    name: String,
    kind: &'static str,
    origin: Frame,
    parent: &'a str,
    child: &'a str,
    axis: Option<[f64; 3]>,
    /// Position range (radians or metres), effort, speed.
    limit: Option<(Option<[f64; 2]>, f64, f64)>,
    /// Damping and friction.
    dynamics: Option<(f64, f64)>,
    /// Leader, multiplier and offset in simulator units.
    mimic: Option<(&'a str, f64, f64)>,
}

fn urdf_origin(x: &mut Xml, f: &Frame) {
    x.empty(
        "origin",
        &[
            ("xyz", list(&mm_to_m(f.xyz), snap)),
            ("rpy", list(&f.rpy.map(f64::to_radians), snap)),
        ],
    );
}

fn urdf_inertial(x: &mut Xml, com_m: [f64; 3], mass: f64, i: [f64; 6]) {
    x.open("inertial", &[]);
    x.empty("origin", &[("xyz", list(&com_m, snap)), ("rpy", "0 0 0".into())]);
    x.empty("mass", &[("value", num(mass))]);
    x.empty(
        "inertia",
        &[
            ("ixx", num(i[0])),
            ("ixy", num(i[3])),
            ("ixz", num(i[4])),
            ("iyy", num(i[1])),
            ("iyz", num(i[5])),
            ("izz", num(i[2])),
        ],
    );
    x.close("inertial");
}

fn mesh_path(mesh_dir: &str, file: &str) -> String {
    let dir = mesh_dir.trim_end_matches('/');
    if dir.is_empty() {
        file.to_string()
    } else {
        format!("{dir}/{file}")
    }
}

fn urdf_link(x: &mut Xml, l: &Link, mesh_dir: &str) {
    x.open("link", &[("name", l.name.clone())]);
    if l.mass.mass_kg > 0.0 {
        urdf_inertial(x, mm_to_m(l.mass.com_mm), l.mass.mass_kg, l.mass.inertia);
    }
    if let Some(file) = &l.mesh {
        let filename = mesh_path(mesh_dir, file);
        for tag in ["visual", "collision"] {
            x.open(tag, &[]);
            urdf_origin(x, &Frame::IDENTITY);
            x.open("geometry", &[]);
            x.empty("mesh", &[("filename", filename.clone())]);
            x.close("geometry");
            if tag == "visual" {
                x.open("material", &[("name", format!("{}_material", l.name))]);
                x.empty("color", &[("rgba", rgba(l.color))]);
                x.close("material");
            }
            x.close(tag);
        }
    }
    x.close("link");
}

fn urdf_joint(x: &mut Xml, j: &UrdfJoint) {
    x.open("joint", &[("name", j.name.clone()), ("type", j.kind.to_string())]);
    urdf_origin(x, &j.origin);
    x.empty("parent", &[("link", j.parent.to_string())]);
    x.empty("child", &[("link", j.child.to_string())]);
    if let Some(a) = j.axis {
        x.empty("axis", &[("xyz", list(&a, snap))]);
    }
    if let Some((range, effort, velocity)) = j.limit {
        let mut attrs = Vec::new();
        if let Some([lo, hi]) = range {
            attrs.push(("lower", snap(lo)));
            attrs.push(("upper", snap(hi)));
        }
        attrs.push(("effort", num(effort)));
        attrs.push(("velocity", num(velocity)));
        x.empty("limit", &attrs);
    }
    if let Some((damping, friction)) = j.dynamics {
        x.empty("dynamics", &[("damping", num(damping)), ("friction", num(friction))]);
    }
    if let Some((leader, m, o)) = j.mimic {
        x.empty(
            "mimic",
            &[("joint", leader.to_string()), ("multiplier", num(m)), ("offset", num(o))],
        );
    }
    x.close("joint");
}

// ---------------------------------------------------------------------------
// MJCF
// ---------------------------------------------------------------------------

/// Writes the robot as MuJoCo MJCF.
///
/// Links become nested bodies under `<worldbody>`, starting with the root,
/// which is fixed to the world (it has no joint). Each body is placed by its
/// joint origin (position in metres, orientation as a w x y z quaternion),
/// carries its inertial data when it has mass, and a mesh geom with its
/// colour when it has a mesh. Revolute and continuous joints become hinges,
/// prismatic joints slides and ball joints balls; limits become a range in
/// radians or metres with limited="true". A fixed joint is a body with no
/// joint. Couplings become joint equality constraints with polycoef
/// "offset ratio 0 0 0" in radians and metres. Meshes are looked up in
/// `mesh_dir` through `<compiler meshdir>`.
///
/// Fails with the message from `validate` when the robot is not valid;
/// warnings are written into the file as comments.
pub fn mjcf(r: &Robot, mesh_dir: &str) -> Result<String, String> {
    let warnings = validate(r)?;
    let t = Tree::new(r);
    let mut x = Xml::new();
    x.open("mujoco", &[("model", r.name.clone())]);
    header(&mut x, &warnings);
    let mut compiler = vec![("angle", "radian".to_string())];
    if !mesh_dir.is_empty() {
        compiler.push(("meshdir", mesh_dir.to_string()));
    }
    x.empty("compiler", &compiler);
    let meshes: Vec<&Link> = t
        .link_order
        .iter()
        .map(|&i| &r.links[i])
        .filter(|l| l.mesh.is_some())
        .collect();
    if !meshes.is_empty() {
        x.open("asset", &[]);
        for l in meshes {
            let file = l.mesh.clone().unwrap_or_default();
            x.empty("mesh", &[("name", l.name.clone()), ("file", file)]);
        }
        x.close("asset");
    }
    x.open("worldbody", &[]);
    mjcf_body(&mut x, &t, t.link_ix[r.root.as_str()], None);
    x.close("worldbody");
    let couplings: Vec<(&Coupling, f64, f64)> = t
        .joint_order
        .iter()
        .filter_map(|&ji| t.coupling_of(&r.joints[ji]))
        .collect();
    if !couplings.is_empty() {
        x.open("equality", &[]);
        for (c, m, o) in couplings {
            x.empty(
                "joint",
                &[
                    ("joint1", c.follower.clone()),
                    ("joint2", c.leader.clone()),
                    ("polycoef", format!("{} {} 0 0 0", num(o), num(m))),
                ],
            );
        }
        x.close("equality");
    }
    x.close("mujoco");
    Ok(x.out)
}

fn mjcf_body(x: &mut Xml, t: &Tree, li: usize, via: Option<&Joint>) {
    let l = &t.robot.links[li];
    let origin = via.map_or(Frame::IDENTITY, |j| j.origin.clone());
    x.open(
        "body",
        &[
            ("name", l.name.clone()),
            ("pos", list(&mm_to_m(origin.xyz), snap)),
            ("quat", list(&rpy_to_quat(origin.rpy), snap)),
        ],
    );
    if let Some(j) = via {
        let kind = match j.kind {
            JointKind::Fixed => None,
            JointKind::Revolute | JointKind::Continuous => Some("hinge"),
            JointKind::Prismatic => Some("slide"),
            JointKind::Ball => Some("ball"),
        };
        if let Some(kind) = kind {
            let mut attrs = vec![("name", j.name.clone()), ("type", kind.to_string())];
            if kind != "ball" {
                attrs.push(("axis", list(&unit(j.axis), snap)));
            }
            if let (JointKind::Revolute | JointKind::Prismatic, Some([lo, hi]), Some(k)) =
                (j.kind, j.limits, j.kind.si_per_app_unit())
            {
                attrs.push(("limited", "true".into()));
                attrs.push(("range", format!("{} {}", snap(lo * k), snap(hi * k))));
            }
            attrs.push(("damping", num(j.damping)));
            attrs.push(("frictionloss", num(j.friction)));
            x.empty("joint", &attrs);
        }
    }
    let m = &l.mass;
    if m.mass_kg > 0.0 {
        let i = m.inertia;
        x.empty(
            "inertial",
            &[
                ("pos", list(&mm_to_m(m.com_mm), snap)),
                ("mass", num(m.mass_kg)),
                ("fullinertia", list(&i, num)),
            ],
        );
    }
    if l.mesh.is_some() {
        x.empty(
            "geom",
            &[
                ("type", "mesh".into()),
                ("mesh", l.name.clone()),
                ("rgba", rgba(l.color)),
            ],
        );
    }
    for &ji in &t.children[li] {
        mjcf_body(x, t, t.child_of(ji), Some(&t.robot.joints[ji]));
    }
    x.close("body");
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
// Index loops read more plainly than iterator chains when comparing matrices.
#[allow(clippy::needless_range_loop)]
mod tests {
    use super::*;

    type Tri = [[f32; 3]; 3];

    fn rel(a: f64, b: f64) -> f64 {
        (a - b).abs() / b.abs().max(1e-300)
    }

    /// Two triangles for a quad, turned to face `out`.
    fn quad(v: [[f64; 3]; 4], out: [f64; 3]) -> [Tri; 2] {
        let f = |p: [f64; 3]| p.map(|c| c as f32);
        let n = cross(sub(v[1], v[0]), sub(v[2], v[0]));
        if dot(n, out) >= 0.0 {
            [[f(v[0]), f(v[1]), f(v[2])], [f(v[0]), f(v[2]), f(v[3])]]
        } else {
            [[f(v[0]), f(v[2]), f(v[1])], [f(v[0]), f(v[3]), f(v[2])]]
        }
    }

    fn box_mesh(lo: [f64; 3], size: [f64; 3]) -> Vec<Tri> {
        let mut tris = Vec::new();
        for axis in 0..3 {
            let (u, w) = ((axis + 1) % 3, (axis + 2) % 3);
            for side in [0.0, 1.0] {
                let corner = |a: f64, b: f64| {
                    let mut p = lo;
                    p[axis] += side * size[axis];
                    p[u] += a * size[u];
                    p[w] += b * size[w];
                    p
                };
                let mut out = [0.0; 3];
                out[axis] = if side > 0.5 { 1.0 } else { -1.0 };
                let v = [corner(0.0, 0.0), corner(1.0, 0.0), corner(1.0, 1.0), corner(0.0, 1.0)];
                tris.extend(quad(v, out));
            }
        }
        tris
    }

    fn cylinder_mesh(centre: [f64; 3], r: f64, h: f64, n: usize) -> Vec<Tri> {
        let f = |p: [f64; 3]| p.map(|c| c as f32);
        let pt = |i: usize, z: f64| {
            let a = 2.0 * PI * (i % n) as f64 / n as f64;
            [centre[0] + r * a.cos(), centre[1] + r * a.sin(), centre[2] + z]
        };
        let top = [centre[0], centre[1], centre[2] + h];
        let mut tris = Vec::new();
        for i in 0..n {
            let (a0, a1, b0, b1) = (pt(i, 0.0), pt(i + 1, 0.0), pt(i, h), pt(i + 1, h));
            tris.push([f(a0), f(a1), f(b1)]);
            tris.push([f(a0), f(b1), f(b0)]);
            tris.push([f(centre), f(a1), f(a0)]);
            tris.push([f(top), f(b0), f(b1)]);
        }
        tris
    }

    #[test]
    fn box_mass_properties() {
        let (a, b, c) = (10.0, 20.0, 30.0);
        let tris = box_mesh([100.0, 200.0, 300.0], [a, b, c]);
        assert_eq!(tris.len(), 12);
        let m = mass_properties(&tris, 1000.0);
        assert!(rel(m.volume_mm3, 6000.0) < 1e-9);
        assert!(rel(m.mass_kg, 0.006) < 1e-9);
        for (got, want) in m.com_mm.iter().zip([105.0, 210.0, 315.0]) {
            assert!(rel(*got, want) < 1e-9, "{got} {want}");
        }
        let k = 0.006 / 12.0 * 1e-6;
        let want = [k * (b * b + c * c), k * (a * a + c * c), k * (a * a + b * b)];
        for i in 0..3 {
            assert!(rel(m.inertia[i], want[i]) < 1e-9, "{} {}", m.inertia[i], want[i]);
        }
        for p in &m.inertia[3..] {
            assert!(p.abs() < 1e-9 * want[0], "{p}");
        }

        // Inside out gives the same answer.
        let flipped: Vec<Tri> = tris.iter().map(|t| [t[0], t[2], t[1]]).collect();
        let f = mass_properties(&flipped, 1000.0);
        assert!(rel(f.mass_kg, m.mass_kg) < 1e-12);
    }

    #[test]
    fn cylinder_mass_properties() {
        let (r, h) = (10.0, 40.0);
        let tris = cylinder_mesh([-50.0, 30.0, 1000.0], r, h, 256);
        let m = mass_properties(&tris, 2700.0);
        let mass = 2700.0 * PI * r * r * h / 1e9;
        let izz = mass * r * r / 2.0 * 1e-6;
        let ixx = mass * (3.0 * r * r + h * h) / 12.0 * 1e-6;
        assert!(rel(m.volume_mm3, PI * r * r * h) < 0.005);
        assert!(rel(m.mass_kg, mass) < 0.005);
        assert!(rel(m.inertia[0], ixx) < 0.005);
        assert!(rel(m.inertia[1], ixx) < 0.005);
        assert!(rel(m.inertia[2], izz) < 0.005);
        assert!((m.com_mm[0] + 50.0).abs() < 1e-3);
        assert!((m.com_mm[1] - 30.0).abs() < 1e-3);
        assert!((m.com_mm[2] - 1020.0).abs() < 1e-3);
    }

    #[test]
    fn rotated_box_inertia_turns_with_it() {
        let tris = box_mesh([0.0, 0.0, 0.0], [10.0, 20.0, 30.0]);
        let base = mass_properties(&tris, 1000.0);
        let frame = Frame {
            xyz: [50.0, -30.0, 80.0],
            rpy: [30.0, 45.0, -60.0],
        };
        let moved = mass_properties(&transform_mesh(&tris, &frame), 1000.0);
        let r = frame.matrix();
        let want = mat_mul(&mat_mul(&r, &base.inertia_matrix()), &transpose(&r));
        let got = moved.inertia_matrix();
        let scale = base.inertia[2];
        for i in 0..3 {
            for j in 0..3 {
                assert!((got[i][j] - want[i][j]).abs() < 1e-5 * scale, "{i}{j}: {} {}", got[i][j], want[i][j]);
            }
        }
        assert!(got[0][1].abs() > 1e-3 * scale, "the rotated box must have products of inertia");
        let com = frame.apply(base.com_mm);
        for k in 0..3 {
            assert!((moved.com_mm[k] - com[k]).abs() < 1e-4);
        }
        // transformed() gives the same thing without remeshing.
        let t = base.transformed(&frame);
        for k in 0..6 {
            assert!((t.inertia[k] - moved.inertia[k]).abs() < 1e-5 * scale);
        }
    }

    #[test]
    fn combine_two_boxes() {
        let a = mass_properties(&box_mesh([0.0, 0.0, 0.0], [10.0, 20.0, 30.0]), 1000.0);
        let b = mass_properties(&box_mesh([10.0, 0.0, 0.0], [10.0, 20.0, 30.0]), 1000.0);
        let whole = mass_properties(&box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 30.0]), 1000.0);
        let c = MassProps::combine(&[a, b]);
        assert!(rel(c.mass_kg, whole.mass_kg) < 1e-12);
        for k in 0..3 {
            assert!((c.com_mm[k] - whole.com_mm[k]).abs() < 1e-9);
            assert!(rel(c.inertia[k], whole.inertia[k]) < 1e-9);
        }
    }

    #[test]
    fn stl_layout_and_round_trip() {
        let tris = box_mesh([1.5, -2.0, 3.25], [10.0, 20.0, 30.0]);
        let bytes = stl_binary(&tris, 0.001);
        assert_eq!(bytes.len(), 84 + 50 * tris.len());
        assert!(!bytes.starts_with(b"solid"));
        assert_eq!(u32::from_le_bytes(bytes[80..84].try_into().unwrap()), 12);
        let f = |o: usize| f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        for (i, t) in tris.iter().enumerate() {
            let o = 84 + 50 * i;
            let n = [f(o), f(o + 4), f(o + 8)];
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            assert!((len - 1.0).abs() < 1e-6);
            // The normal points out of the box.
            let centroid: [f32; 3] = std::array::from_fn(|k| (t[0][k] + t[1][k] + t[2][k]) / 3.0);
            let centre = [6.5f32, 8.0, 18.25];
            let out: f32 = (0..3).map(|k| n[k] * (centroid[k] - centre[k])).sum();
            assert!(out > 0.0);
            for v in 0..3 {
                for k in 0..3 {
                    assert_eq!(f(o + 12 + 12 * v + 4 * k), t[v][k] * 0.001);
                }
            }
            assert_eq!(&bytes[o + 48..o + 50], &[0, 0]);
        }
        assert_eq!(stl_binary(&[], 1.0).len(), 84);
    }

    // --- A tiny XML reader, enough to check what we write. ---

    #[derive(Debug)]
    struct El {
        tag: String,
        attrs: Vec<(String, String)>,
        depth: usize,
        parent: Option<usize>,
    }

    impl El {
        fn get(&self, key: &str) -> Option<&str> {
            self.attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
        }
        fn at(&self, key: &str) -> &str {
            self.get(key).unwrap_or_else(|| panic!("<{}> has no {key}", self.tag))
        }
        fn nums(&self, key: &str) -> Vec<f64> {
            self.at(key).split_whitespace().map(|s| s.parse().unwrap()).collect()
        }
        fn num(&self, key: &str) -> f64 {
            let v = self.nums(key);
            assert_eq!(v.len(), 1);
            v[0]
        }
    }

    fn unescape(s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(p) = rest.find('&') {
            out.push_str(&rest[..p]);
            let end = rest[p..].find(';').expect("unterminated entity") + p;
            out.push_str(match &rest[p + 1..end] {
                "amp" => "&",
                "lt" => "<",
                "gt" => ">",
                "quot" => "\"",
                "apos" => "'",
                "#9" => "\t",
                "#10" => "\n",
                "#13" => "\r",
                e => panic!("unknown entity {e}"),
            });
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        out
    }

    /// Reads every element, checking that tags balance, there is one root,
    /// attributes are quoted and escaped, and there is no stray text.
    fn parse(xml: &str) -> Vec<El> {
        let mut els: Vec<El> = Vec::new();
        let mut stack: Vec<usize> = Vec::new();
        let mut roots = 0;
        let mut rest = xml;
        loop {
            let Some(lt) = rest.find('<') else {
                assert!(rest.trim().is_empty(), "stray text {rest:?}");
                break;
            };
            assert!(rest[..lt].trim().is_empty(), "stray text {:?}", &rest[..lt]);
            rest = &rest[lt..];
            if let Some(r) = rest.strip_prefix("<?") {
                assert!(els.is_empty() && stack.is_empty(), "declaration must come first");
                rest = &r[r.find("?>").unwrap() + 2..];
            } else if let Some(r) = rest.strip_prefix("<!--") {
                let end = r.find("-->").expect("unterminated comment");
                assert!(!r[..end].contains("--"), "-- inside a comment");
                rest = &r[end + 3..];
            } else if let Some(r) = rest.strip_prefix("</") {
                let end = r.find('>').unwrap();
                let name = r[..end].trim();
                let open = stack.pop().unwrap_or_else(|| panic!("</{name}> closes nothing"));
                assert_eq!(els[open].tag, name, "mismatched close tag");
                rest = &r[end + 1..];
            } else {
                let r = &rest[1..];
                let name_end = r.find(|c: char| c.is_whitespace() || c == '/' || c == '>').unwrap();
                let tag = r[..name_end].to_string();
                assert!(!tag.is_empty());
                let mut r = &r[name_end..];
                let mut attrs = Vec::new();
                let self_closing;
                loop {
                    r = r.trim_start();
                    if let Some(x) = r.strip_prefix("/>") {
                        self_closing = true;
                        r = x;
                        break;
                    }
                    if let Some(x) = r.strip_prefix('>') {
                        self_closing = false;
                        r = x;
                        break;
                    }
                    let eq = r.find('=').unwrap();
                    let key = r[..eq].trim().to_string();
                    assert!(!key.is_empty() && !key.contains(|c: char| c.is_whitespace() || c == '<'));
                    let after = r[eq + 1..].strip_prefix('"').expect("attribute not quoted");
                    let close = after.find('"').unwrap();
                    let raw = &after[..close];
                    assert!(!raw.contains('<'), "raw < in attribute");
                    assert!(!attrs.iter().any(|(k, _): &(String, String)| *k == key), "repeated attribute");
                    attrs.push((key, unescape(raw)));
                    r = &after[close + 1..];
                }
                if stack.is_empty() {
                    roots += 1;
                }
                els.push(El {
                    tag,
                    attrs,
                    depth: stack.len(),
                    parent: stack.last().copied(),
                });
                if !self_closing {
                    stack.push(els.len() - 1);
                }
                rest = r;
            }
        }
        assert!(stack.is_empty(), "unclosed tags");
        assert_eq!(roots, 1, "one root element");
        els
    }

    fn find<'a>(els: &'a [El], tag: &str, name: &str) -> (usize, &'a El) {
        els.iter()
            .enumerate()
            .find(|(_, e)| e.tag == tag && e.get("name") == Some(name))
            .unwrap_or_else(|| panic!("no <{tag} name={name:?}>"))
    }

    fn kids<'a>(els: &'a [El], parent: usize, tag: &str) -> Vec<&'a El> {
        els.iter().filter(|e| e.parent == Some(parent) && e.tag == tag).collect()
    }

    fn kid<'a>(els: &'a [El], parent: usize, tag: &str) -> &'a El {
        let k = kids(els, parent, tag);
        assert_eq!(k.len(), 1, "expected one <{tag}>");
        k[0]
    }

    fn close(a: &[f64], b: &[f64], tol: f64) {
        assert_eq!(a.len(), b.len(), "{a:?} {b:?}");
        for (x, y) in a.iter().zip(b) {
            assert!((x - y).abs() <= tol, "{a:?} vs {b:?}");
        }
    }

    // --- The test robot ---

    const RACK: &str = "rack & <finger>";
    const FINGER: &str = "finger <A&B>";

    fn link(name: &str, size: [f64; 3]) -> Link {
        Link {
            name: name.into(),
            mesh: Some(format!("{}.stl", name.replace(|c: char| !c.is_alphanumeric(), "_"))),
            color: [0.1, 0.5, 0.9, 1.0],
            mass: mass_properties(&box_mesh([0.0, 0.0, 0.0], size), 1200.0),
        }
    }

    fn joint(name: &str, kind: JointKind, parent: &str, child: &str, xyz: [f64; 3], rpy: [f64; 3]) -> Joint {
        Joint {
            name: name.into(),
            kind,
            parent: parent.into(),
            child: child.into(),
            origin: Frame { xyz, rpy },
            axis: [0.0, 0.0, 1.0],
            limits: None,
            effort: None,
            velocity: None,
            damping: 0.1,
            friction: 0.02,
        }
    }

    /// Base, pedestal (fixed), upper arm (revolute shoulder with limits),
    /// forearm (continuous elbow), a pinion and a rack finger driven by it.
    fn arm() -> Robot {
        let mut shoulder = joint("shoulder", JointKind::Revolute, "pedestal", "upper_arm", [0.0, 0.0, 100.0], [90.0, 0.0, 0.0]);
        shoulder.limits = Some([-90.0, 120.0]);
        shoulder.effort = Some(5.0);
        shoulder.velocity = Some(180.0);
        let mut elbow = joint("elbow", JointKind::Continuous, "upper_arm", "forearm", [300.0, 0.0, 0.0], [0.0; 3]);
        elbow.axis = [0.0, 0.0, 2.0];
        let mut pinion = joint("pinion", JointKind::Revolute, "forearm", "pinion_gear", [250.0, 0.0, 0.0], [0.0; 3]);
        pinion.limits = Some([-180.0, 180.0]);
        let mut rack = joint(RACK, JointKind::Prismatic, "forearm", FINGER, [250.0, 6.0, 0.0], [0.0; 3]);
        rack.axis = [1.0, 0.0, 0.0];
        rack.limits = Some([0.0, 20.0]);
        rack.velocity = Some(50.0);
        Robot {
            name: "arm & <gripper>".into(),
            root: "base".into(),
            links: vec![
                link("base", [80.0, 80.0, 20.0]),
                link("pedestal", [40.0, 40.0, 100.0]),
                link("upper_arm", [300.0, 30.0, 30.0]),
                link("forearm", [250.0, 25.0, 25.0]),
                link("pinion_gear", [12.0, 12.0, 5.0]),
                link(FINGER, [40.0, 5.0, 10.0]),
            ],
            joints: vec![
                joint("mount", JointKind::Fixed, "base", "pedestal", [0.0, 0.0, 50.0], [0.0; 3]),
                shoulder,
                elbow,
                pinion,
                rack,
            ],
            couplings: vec![Coupling {
                follower: RACK.into(),
                leader: "pinion".into(),
                // A pinion of 6 mm pitch radius moves the rack 6 mm per radian.
                ratio: 6.0 * PI / 180.0,
                offset: 2.0,
            }],
        }
    }

    #[test]
    fn urdf_arm() {
        let robot = arm();
        let xml = urdf(&robot, "meshes").unwrap();
        let els = parse(&xml);
        assert_eq!(els[0].tag, "robot");
        assert_eq!(els[0].at("name"), "arm & <gripper>");
        assert!(xml.contains("name=\"arm &amp; &lt;gripper&gt;\""));
        assert!(xml.contains("name=\"rack &amp; &lt;finger&gt;\""));
        assert_eq!(els.iter().filter(|e| e.tag == "link").count(), 6);
        assert_eq!(els.iter().filter(|e| e.tag == "joint").count(), 5);

        // Base link: inertial in metres and kilograms, mesh path and colour.
        let (bi, _) = find(&els, "link", "base");
        let base = &robot.links[0];
        let inertial = kids(&els, bi, "inertial");
        let ii = els.iter().position(|e| std::ptr::eq(e, inertial[0])).unwrap();
        close(&kid(&els, ii, "origin").nums("xyz"), &[0.04, 0.04, 0.01], 1e-12);
        assert!(rel(kid(&els, ii, "mass").num("value"), base.mass.mass_kg) < 1e-12);
        let inertia = kid(&els, ii, "inertia");
        assert!(rel(inertia.num("ixx"), base.mass.inertia[0]) < 1e-12);
        assert!(rel(inertia.num("izz"), base.mass.inertia[2]) < 1e-12);
        let meshes: Vec<&El> = els.iter().filter(|e| e.tag == "mesh").collect();
        assert_eq!(meshes.len(), 12);
        assert!(meshes.iter().any(|m| m.at("filename") == "meshes/base.stl"));
        assert!(meshes.iter().any(|m| m.at("filename") == "meshes/finger__A_B_.stl"));
        let color = els.iter().find(|e| e.tag == "color").unwrap();
        close(&color.nums("rgba"), &[0.1, 0.5, 0.9, 1.0], 1e-9);

        let (mi, mount) = find(&els, "joint", "mount");
        assert_eq!(mount.at("type"), "fixed");
        close(&kid(&els, mi, "origin").nums("xyz"), &[0.0, 0.0, 0.05], 1e-15);
        assert!(kids(&els, mi, "axis").is_empty() && kids(&els, mi, "limit").is_empty());

        let (si, shoulder) = find(&els, "joint", "shoulder");
        assert_eq!(shoulder.at("type"), "revolute");
        assert_eq!(kid(&els, si, "parent").at("link"), "pedestal");
        assert_eq!(kid(&els, si, "child").at("link"), "upper_arm");
        let o = kid(&els, si, "origin");
        close(&o.nums("xyz"), &[0.0, 0.0, 0.1], 1e-15);
        close(&o.nums("rpy"), &[PI / 2.0, 0.0, 0.0], 1e-15);
        let lim = kid(&els, si, "limit");
        assert!((lim.num("lower") + PI / 2.0).abs() < 1e-12);
        assert!((lim.num("upper") - 120f64.to_radians()).abs() < 1e-12);
        assert_eq!(lim.num("effort"), 5.0);
        assert!((lim.num("velocity") - PI).abs() < 1e-12);
        let dynamics = kid(&els, si, "dynamics");
        assert_eq!(dynamics.num("damping"), 0.1);
        assert_eq!(dynamics.num("friction"), 0.02);

        let (ei, elbow) = find(&els, "joint", "elbow");
        assert_eq!(elbow.at("type"), "continuous");
        assert!(kids(&els, ei, "limit").is_empty(), "continuous joints have no limit");
        close(&kid(&els, ei, "axis").nums("xyz"), &[0.0, 0.0, 1.0], 0.0);
        close(&kid(&els, ei, "origin").nums("xyz"), &[0.3, 0.0, 0.0], 1e-15);

        let (pi, _) = find(&els, "joint", "pinion");
        let lim = kid(&els, pi, "limit");
        assert_eq!(lim.num("effort"), DEFAULT_EFFORT);
        assert_eq!(lim.num("velocity"), DEFAULT_VELOCITY);
        assert!((lim.num("upper") - PI).abs() < 1e-12);

        let (ri, rack) = find(&els, "joint", RACK);
        assert_eq!(rack.at("type"), "prismatic");
        assert_eq!(kid(&els, ri, "child").at("link"), FINGER);
        let lim = kid(&els, ri, "limit");
        assert_eq!(lim.num("lower"), 0.0);
        assert!((lim.num("upper") - 0.02).abs() < 1e-15);
        assert!((lim.num("velocity") - 0.05).abs() < 1e-15);
        let mimic = kid(&els, ri, "mimic");
        assert_eq!(mimic.at("joint"), "pinion");
        // 6 mm of rack per radian of pinion = 0.006 m/rad.
        assert!((mimic.num("multiplier") - 0.006).abs() < 1e-15);
        assert!((mimic.num("offset") - 0.002).abs() < 1e-15);
    }

    #[test]
    fn urdf_ball_joint_and_empty_mesh_dir() {
        let mut robot = arm();
        robot.joints[2].kind = JointKind::Ball;
        let xml = urdf(&robot, "").unwrap();
        let els = parse(&xml);
        assert!(xml.contains("Ball joint \"elbow\""));
        for (k, axis) in [("elbow_x", [1.0, 0.0, 0.0]), ("elbow_y", [0.0, 1.0, 0.0]), ("elbow_z", [0.0, 0.0, 1.0])] {
            let (i, j) = find(&els, "joint", k);
            assert_eq!(j.at("type"), "continuous");
            close(&kid(&els, i, "axis").nums("xyz"), &axis, 0.0);
        }
        let (xi, _) = find(&els, "joint", "elbow_x");
        assert_eq!(kid(&els, xi, "parent").at("link"), "upper_arm");
        close(&kid(&els, xi, "origin").nums("xyz"), &[0.3, 0.0, 0.0], 1e-15);
        let (zi, _) = find(&els, "joint", "elbow_z");
        assert_eq!(kid(&els, zi, "parent").at("link"), "elbow_2");
        assert_eq!(kid(&els, zi, "child").at("link"), "forearm");
        let (di, _) = find(&els, "link", "elbow_1");
        let inertial = els.iter().position(|e| e.parent == Some(di) && e.tag == "inertial").unwrap();
        assert_eq!(kid(&els, inertial, "mass").num("value"), 1e-6);
        assert_eq!(kid(&els, inertial, "inertia").num("ixx"), 1e-9);
        assert!(els.iter().any(|e| e.tag == "mesh" && e.at("filename") == "base.stl"));

        let mj = mjcf(&robot, "").unwrap();
        let els = parse(&mj);
        let (_, j) = find(&els, "joint", "elbow");
        assert_eq!(j.at("type"), "ball");
        assert!(j.get("axis").is_none());
        assert!(els.iter().find(|e| e.tag == "compiler").unwrap().get("meshdir").is_none());
    }

    #[test]
    fn mjcf_arm() {
        let robot = arm();
        let xml = mjcf(&robot, "meshes").unwrap();
        let els = parse(&xml);
        assert_eq!(els[0].tag, "mujoco");
        assert_eq!(els[0].at("model"), "arm & <gripper>");
        let compiler = els.iter().find(|e| e.tag == "compiler").unwrap();
        assert_eq!(compiler.at("angle"), "radian");
        assert_eq!(compiler.at("meshdir"), "meshes");
        let (_, m) = find(&els, "mesh", "base");
        assert_eq!(m.at("file"), "base.stl");
        assert_eq!(els.iter().filter(|e| e.tag == "mesh").count(), 6);

        // Nesting: worldbody > base > pedestal > upper_arm > forearm > finger.
        let (wi, world) = els.iter().enumerate().find(|(_, e)| e.tag == "worldbody").unwrap();
        let (bi, base) = find(&els, "body", "base");
        assert_eq!(base.parent, Some(wi));
        assert!(kids(&els, bi, "joint").is_empty(), "the root is fixed to the world");
        let depth = |name: &str| find(&els, "body", name).1.depth - world.depth;
        assert_eq!(depth("base"), 1);
        assert_eq!(depth("pedestal"), 2);
        assert_eq!(depth("upper_arm"), 3);
        assert_eq!(depth("forearm"), 4);
        assert_eq!(depth("pinion_gear"), 5);
        assert_eq!(depth(FINGER), 5);
        let (pi, pedestal) = find(&els, "body", "pedestal");
        assert!(kids(&els, pi, "joint").is_empty(), "a fixed joint is a body with no joint");
        close(&pedestal.nums("pos"), &[0.0, 0.0, 0.05], 1e-15);
        close(&pedestal.nums("quat"), &[1.0, 0.0, 0.0, 0.0], 0.0);

        let (ui, upper) = find(&els, "body", "upper_arm");
        let h = std::f64::consts::FRAC_1_SQRT_2;
        close(&upper.nums("quat"), &[h, h, 0.0, 0.0], 1e-15);
        close(&upper.nums("pos"), &[0.0, 0.0, 0.1], 1e-15);
        let shoulder = kid(&els, ui, "joint");
        assert_eq!(shoulder.at("name"), "shoulder");
        assert_eq!(shoulder.at("type"), "hinge");
        assert_eq!(shoulder.at("limited"), "true");
        close(&shoulder.nums("range"), &[-PI / 2.0, 120f64.to_radians()], 1e-12);
        close(&shoulder.nums("axis"), &[0.0, 0.0, 1.0], 0.0);
        assert_eq!(shoulder.num("damping"), 0.1);
        assert_eq!(shoulder.num("frictionloss"), 0.02);
        let inertial = kid(&els, ui, "inertial");
        let link = &robot.links[2];
        assert!(rel(inertial.num("mass"), link.mass.mass_kg) < 1e-12);
        close(&inertial.nums("pos"), &[0.15, 0.015, 0.015], 1e-12);
        let fi = inertial.nums("fullinertia");
        for k in 0..6 {
            assert!((fi[k] - link.mass.inertia[k]).abs() <= 1e-12 * link.mass.inertia[0]);
        }
        let geom = kid(&els, ui, "geom");
        assert_eq!(geom.at("type"), "mesh");
        assert_eq!(geom.at("mesh"), "upper_arm");
        close(&geom.nums("rgba"), &[0.1, 0.5, 0.9, 1.0], 1e-9);

        let (_, elbow) = find(&els, "joint", "elbow");
        assert_eq!(elbow.at("type"), "hinge");
        assert!(elbow.get("range").is_none() && elbow.get("limited").is_none());
        let (_, rack) = find(&els, "joint", RACK);
        assert_eq!(rack.at("type"), "slide");
        close(&rack.nums("range"), &[0.0, 0.02], 1e-15);
        close(&rack.nums("axis"), &[1.0, 0.0, 0.0], 0.0);

        let eq = els.iter().position(|e| e.tag == "equality").unwrap();
        let c = kid(&els, eq, "joint");
        assert_eq!(c.at("joint1"), RACK);
        assert_eq!(c.at("joint2"), "pinion");
        close(&c.nums("polycoef"), &[0.002, 0.006, 0.0, 0.0, 0.0], 1e-15);
    }

    #[test]
    fn coupling_units() {
        let c = Coupling {
            follower: "a".into(),
            leader: "b".into(),
            ratio: 2.0,
            offset: 10.0,
        };
        // Gear pair: deg/deg = rad/rad.
        let (m, o) = c.in_si(JointKind::Revolute, JointKind::Continuous).unwrap();
        assert!((m - 2.0).abs() < 1e-15 && (o - 10f64.to_radians()).abs() < 1e-15);
        // Lead screw: 2 mm of nut per degree of screw = 0.002 * 180/pi m/rad.
        let (m, o) = c.in_si(JointKind::Prismatic, JointKind::Revolute).unwrap();
        assert!((m - 0.36 / PI).abs() < 1e-15 && (o - 0.01).abs() < 1e-15);
        // Pinion driven by a rack: 2 deg per mm = 2 * pi/180 * 1000 rad/m.
        let (m, _) = c.in_si(JointKind::Revolute, JointKind::Prismatic).unwrap();
        assert!((m - 2000.0 * PI / 180.0).abs() < 1e-12);
        assert!(c.in_si(JointKind::Fixed, JointKind::Revolute).is_none());
    }

    #[test]
    fn validate_catches_problems() {
        let good = arm();
        let warnings = validate(&good).unwrap();
        assert!(warnings.iter().any(|w| w.contains("\"elbow\"") && w.contains("length")), "{warnings:?}");

        // A loop that does not include the root: b -> c -> b.
        let mut r = good.clone();
        r.links.push(link("b", [1.0; 3]));
        r.links.push(link("c", [1.0; 3]));
        r.joints.push(joint("bc", JointKind::Fixed, "b", "c", [0.0; 3], [0.0; 3]));
        r.joints.push(joint("cb", JointKind::Fixed, "c", "b", [0.0; 3], [0.0; 3]));
        let e = validate(&r).unwrap_err();
        assert!(e.contains("loop"), "{e}");

        // A loop through the root shows up as the root having a parent.
        let mut r = good.clone();
        r.joints.push(joint("back", JointKind::Fixed, "forearm", "base", [0.0; 3], [0.0; 3]));
        assert!(validate(&r).unwrap_err().contains("root link"));

        // Two parents.
        let mut r = good.clone();
        r.joints.push(joint("again", JointKind::Fixed, "base", "forearm", [0.0; 3], [0.0; 3]));
        let e = validate(&r).unwrap_err();
        assert!(e.contains("two parents"), "{e}");

        // Unknown links.
        let mut r = good.clone();
        r.joints.push(joint("ghost", JointKind::Fixed, "nowhere", "base", [0.0; 3], [0.0; 3]));
        r.joints[1].child = "missing".into();
        let e = validate(&r).unwrap_err();
        assert!(e.contains("\"nowhere\", which does not exist"), "{e}");
        assert!(e.contains("\"missing\", which does not exist"), "{e}");
        // ...and the upper arm, now without a parent, is cut off.
        assert!(e.contains("\"upper_arm\" is not connected"), "{e}");

        // A coupling on a fixed joint, and one naming no joint.
        let mut r = good.clone();
        r.couplings.push(Coupling {
            follower: "mount".into(),
            leader: "shoulder".into(),
            ratio: 1.0,
            offset: 0.0,
        });
        r.couplings.push(Coupling {
            follower: "elbow".into(),
            leader: "nothing".into(),
            ratio: 1.0,
            offset: 0.0,
        });
        let e = validate(&r).unwrap_err();
        assert!(e.contains("\"mount\" is a fixed joint"), "{e}");
        assert!(e.contains("\"nothing\" is not a joint"), "{e}");

        // Zero axis, duplicate names, a missing root.
        let mut r = good.clone();
        r.joints[1].axis = [0.0; 3];
        r.links[3].name = "pedestal".into();
        r.root = "nope".into();
        let e = validate(&r).unwrap_err();
        assert!(e.contains("axis is zero"), "{e}");
        assert!(e.contains("two links are named \"pedestal\""), "{e}");
        assert!(e.contains("root link \"nope\" does not exist"), "{e}");

        // Zero mass is only a warning, and the inertial is left out.
        let mut r = good.clone();
        r.links[4].mass = MassProps::ZERO;
        let w = validate(&r).unwrap();
        assert!(w.iter().any(|w| w.contains("\"pinion_gear\" has zero mass")));
        let els = parse(&urdf(&r, "m").unwrap());
        let (li, _) = find(&els, "link", "pinion_gear");
        assert!(kids(&els, li, "inertial").is_empty());

        // Errors stop the writers.
        assert!(urdf(&r_with_cycle(), "m").is_err());
        assert!(mjcf(&r_with_cycle(), "m").is_err());
    }

    fn r_with_cycle() -> Robot {
        let mut r = arm();
        r.joints.push(joint("x", JointKind::Fixed, "forearm", "forearm", [0.0; 3], [0.0; 3]));
        r
    }

    #[test]
    fn rpy_round_trip() {
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut rand = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let special = [90.0, -90.0, 89.999_999, -89.999_999, 89.9, -89.9, 0.0, 45.0];
        for i in 0..50 {
            let pitch = if i < special.len() { special[i] } else { rand() * 180.0 - 90.0 };
            let rpy = [rand() * 360.0 - 180.0, pitch, rand() * 360.0 - 180.0];
            let m = rpy_to_matrix(rpy);
            let back = matrix_to_rpy(&m);
            let m2 = rpy_to_matrix(back);
            for a in 0..3 {
                for b in 0..3 {
                    assert!((m[a][b] - m2[a][b]).abs() < 1e-12, "{rpy:?} -> {back:?}");
                }
            }
            assert!(back[1] >= -90.0 && back[1] <= 90.0);
            if pitch.abs() < 89.0 {
                for k in 0..3 {
                    let d = (back[k] - rpy[k] + 540.0).rem_euclid(360.0) - 180.0;
                    assert!(d.abs() < 1e-9, "{rpy:?} -> {back:?}");
                }
            }
            // The quaternion describes the same turn.
            let [w, x, y, z] = rpy_to_quat(rpy);
            let q = [
                [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - w * z), 2.0 * (x * z + w * y)],
                [2.0 * (x * y + w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - w * x)],
                [2.0 * (x * z - w * y), 2.0 * (y * z + w * x), 1.0 - 2.0 * (x * x + y * y)],
            ];
            for a in 0..3 {
                for b in 0..3 {
                    assert!((m[a][b] - q[a][b]).abs() < 1e-12);
                }
            }
        }
        let q = rpy_to_quat([90.0, 0.0, 0.0]);
        let h = 45f64.to_radians();
        close(&q, &[h.cos(), h.sin(), 0.0, 0.0], 1e-15);
    }

    #[test]
    fn frames_compose_and_invert() {
        let a = Frame { xyz: [10.0, 20.0, 30.0], rpy: [10.0, 20.0, 30.0] };
        let b = Frame { xyz: [-5.0, 1.0, 7.0], rpy: [-40.0, 80.0, 170.0] };
        let ab = a.compose(&b);
        let p = [1.0, 2.0, 3.0];
        close(&ab.apply(p), &a.apply(b.apply(p)), 1e-9);
        close(&a.inverse().apply(a.apply(p)), &p, 1e-9);
        let rel_b = ab.relative_to(&a);
        close(&rel_b.apply(p), &b.apply(p), 1e-9);
    }
}
