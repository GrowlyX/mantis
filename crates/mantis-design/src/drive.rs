//! Power-transmission parts for robots: straight bevel gears, worms with their
//! wheels, and timing pulleys with the belts that run on them.
//!
//! Lengths are millimetres and angles in the public API are degrees (inside the
//! module everything is radians). Spur, helical and ring gears live in
//! [`crate::gear`]; this module reuses its [`Seg`] outline pieces and its
//! [`GearSpec`] (a worm wheel is returned as a helical gear).
//!
//! # Bevel gears in one paragraph
//!
//! A straight bevel gear is a cone with teeth whose every edge points at the cone's
//! apex. Its tooth shape at the big (heel) end is worked out with Tredgold's
//! approximation: the profile on the back cone is the involute profile of a
//! "virtual" spur gear with `z / cos(pitch angle)` teeth and radius
//! `pitch radius / cos(pitch angle)`. That profile is projected from the apex onto
//! flat planes square to the axis, and those planar sections, scaled towards the
//! apex, are what [`bevel`] returns for a ruled loft. Because every section is an
//! exact central projection of the same profile, a ruled loft through them gives
//! flanks that are true cones through the apex, tips that lie exactly on the face
//! cone and roots exactly on the root cone.
//!
//! # Worms in one paragraph
//!
//! A worm is a core cylinder plus a thread. [`worm`] gives the thread's axial
//! section (a trapezoid in the plane containing the axis) and a helix to sweep it
//! along; [`worm_rings`] gives the same solid as a stack of cross-sections for a
//! kernel without helical sweeps. The worm wheel is approximated by a helical gear
//! ([`worm_wheel`]) whose helix angle equals the worm's lead angle; it is not
//! throated (hobbed to wrap around the worm), so it touches the worm along a short
//! line near its mid-plane rather than over a band. That is fine for light robot
//! drives and 3D-printed parts.
//!
//! # Timing belts in one paragraph
//!
//! A pulley's pitch circle (where the belt's tension cords run) is bigger than its
//! outside diameter by twice the profile's pitch-line offset. Belt length is
//! measured on the pitch line, so [`belt_for_distance`] and [`belt_for_teeth`] use
//! pitch diameters and the exact open-belt formula.

use std::f64::consts::PI;

use serde::{Deserialize, Serialize};

use crate::gear::{self, GearSpec, Seg};

type P2 = [f64; 2];
type P3 = [f64; 3];

/// Points sampled along each involute flank of a bevel tooth.
const BEVEL_FLANK_POINTS: usize = 14;
/// Steps across each half of a bevel tooth's root land.
const BEVEL_ROOT_STEPS: usize = 3;
/// Steps across a bevel tooth's tip land.
const BEVEL_TIP_STEPS: usize = 4;
/// Helix points per turn handed out for a worm thread sweep.
const HELIX_POINTS_PER_TURN: usize = 24;
/// Points around each ring of [`worm_rings`].
const RING_POINTS: usize = 144;
/// Rings of [`worm_rings`] per axial pitch.
const RINGS_PER_PITCH: usize = 12;
/// Static friction coefficient used for the self-locking test (steel on bronze or
/// plastic, lightly lubricated).
const MU_STATIC: f64 = 0.1;
/// Running friction coefficient used for the efficiency estimate (lubricated).
const MU_RUNNING: f64 = 0.05;
/// Largest angular step used when the belt path goes round a pulley (degrees).
const BELT_ARC_STEP_DEG: f64 = 2.0;

// ===========================================================================
// Bevel gears
// ===========================================================================

/// A straight bevel gear, described together with the gear it meshes with (the
/// pitch cone depends on both tooth counts and the shaft angle).
///
/// Every field has a default (see [`BevelSpec::default`]), so a JSON object only
/// needs the fields that differ.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct BevelSpec {
    /// Module at the outer (heel) end, in mm. Default 1.
    pub module: f64,
    /// Teeth on this gear; at least 5. Default 20.
    pub teeth: u32,
    /// Teeth on the gear it meshes with; at least 5. Default 20.
    pub mate_teeth: u32,
    /// Angle between the two shafts in degrees, more than 0 and less than 180.
    /// Default 90.
    pub shaft_angle: f64,
    /// Pressure angle in degrees. Default 20.
    pub pressure_angle: f64,
    /// Face width (tooth length along the cone) in mm. 0 (the default) means
    /// `min(outer cone distance / 3, 10 * module)`.
    pub face_width: f64,
    /// This gear's share of circumferential play at the heel pitch circle, in mm:
    /// each tooth is thinned by this much at the heel (and proportionally less
    /// towards the toe). Default 0.05.
    pub backlash: f64,
    /// Diameter of a centre hole in mm, 0 = none. The hole is not part of the loft
    /// sections; cut it through the lofted body.
    pub bore: f64,
}

impl Default for BevelSpec {
    fn default() -> Self {
        BevelSpec {
            module: 1.0,
            teeth: 20,
            mate_teeth: 20,
            shaft_angle: 90.0,
            pressure_angle: 20.0,
            face_width: 0.0,
            backlash: 0.05,
            bore: 0.0,
        }
    }
}

/// The shape of a straight bevel gear, ready to loft.
///
/// # Frame
///
/// The gear axis is +Z and the cone apex is on +Z at `(0, 0, apex_height)`. The
/// heel face is the plane z = 0, which is the plane of the crown (the
/// outside-diameter circle); the toe face is the last section's plane. The toothed
/// body occupies `0 <= z <= toe height`; nothing is modelled behind the crown
/// plane (a real gear's back cone and hub), so add a hub or back plate below z = 0
/// if you want one. One tooth is centred on +X.
///
/// The tooth depth tapers towards the apex (face and root cones share the pitch
/// apex), with an addendum of 1 module and a dedendum of 1.25 modules at the heel.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct BevelGeometry {
    /// Pitch cone half-angle in degrees (angle between the axis and the pitch cone).
    pub pitch_angle: f64,
    /// Face cone half-angle in degrees (the cone the tooth tips lie on).
    pub face_angle: f64,
    /// Root cone half-angle in degrees (the cone the tooth roots lie on).
    pub root_angle: f64,
    /// Distance along the pitch cone from the apex to the heel pitch circle, in mm.
    pub outer_cone_distance: f64,
    /// Heel pitch diameter `module * teeth`, in mm. (It lies on the pitch cone a
    /// little behind the crown plane, at z = -addendum * sin(pitch angle).)
    pub pitch_diameter: f64,
    /// Outside (crown) diameter at the heel, `d + 2 * module * cos(pitch angle)`;
    /// this is the outer edge of the z = 0 section.
    pub outside_diameter: f64,
    /// Face width used, in mm (measured along the cone).
    pub face_width: f64,
    /// Height of the cone apex above the heel face (the "pitch apex to crown"
    /// distance), in mm.
    pub apex_height: f64,
    /// Teeth on the virtual spur gear used for the tooth profile
    /// (`teeth / cos(pitch angle)`, generally not a whole number).
    pub virtual_teeth: f64,
    /// Sections for a loft, from the heel (outer, at z = 0) to the toe (inner):
    /// each a closed loop of 3D points, the tooth outline in a plane square to the
    /// gear axis (z), scaled and placed so a ruled loft through them gives the
    /// gear's toothed body; the gear axis is +z and the apex is on +z.
    ///
    /// Every section has the same number of points, in the same order
    /// (counter-clockwise seen from +Z, i.e. from the apex), and point `i` of every
    /// section lies on one straight line through the apex. The last point joins
    /// back to the first (it is not repeated). There are three sections: heel,
    /// middle and toe. The heel section is the back-cone (Tredgold) profile
    /// projected from the apex onto the crown plane; this projection is the
    /// documented approximation (a real heel is the back cone itself, not a plane).
    pub sections: Vec<Vec<[f64; 3]>>,
    /// Centre hole diameter in mm (0 = none), to cut along the Z axis.
    pub bore: f64,
    /// Things worth knowing: undercut, wide face, thin wall, and so on.
    pub warnings: Vec<String>,
}

/// How two bevel gears run together, and where to put the driven one.
///
/// # Placing the pair
///
/// Draw the driver with [`bevel`] where it is (its frame is the world frame).
/// The common apex is at `(0, 0, apex_distance_driver)`. Put the driven gear's
/// own frame (as drawn by [`bevel`]) with its origin at `driven_origin`, its own
/// +X along `driven_x` and its own +Z along `driven_z` (own +Y = +Z × +X); then
/// turn it by `phase` degrees about its own +Z so a tooth gap meets the driver's
/// tooth on +X. Both gears' +Z then point at the common apex.
///
/// # Turning
///
/// When the driver turns by t degrees about its own +Z (counter-clockwise seen
/// from the apex), the driven gear turns by `ratio * t` degrees the opposite way
/// about its own +Z (clockwise seen from the apex), i.e. by `-ratio * t` about
/// `driven_z`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct BevelMesh {
    /// Driven degrees per driver degree, a positive magnitude: `driver teeth /
    /// driven teeth`. The driven gear turns the opposite way about its own +Z
    /// axis (both axes pointing at the common apex); see the type's docs.
    pub ratio: f64,
    /// Distance from the driver's heel-face centre to the common apex along its axis.
    pub apex_distance_driver: f64,
    /// Distance from the driven gear's heel-face centre to the common apex along its axis.
    pub apex_distance_driven: f64,
    /// Shaft angle in degrees.
    pub shaft_angle: f64,
    /// Where the driven gear's heel-face centre goes, in the driver's frame.
    pub driven_origin: [f64; 3],
    /// Direction of the driven gear's own +X axis, in the driver's frame (it points
    /// from the driven axis towards the line where the pitch cones touch).
    pub driven_x: [f64; 3],
    /// Direction of the driven gear's own +Z axis (towards the apex), in the driver's frame.
    pub driven_z: [f64; 3],
    /// Degrees to turn the driven gear about its own +Z after placing it (half a tooth pitch).
    pub phase: f64,
    /// Contact ratio of the two virtual spur gears at the heel (Tredgold).
    pub contact_ratio: f64,
    /// Things worth knowing, including each gear's own warnings.
    pub warnings: Vec<String>,
}

/// Builds a straight bevel gear: its main sizes and loft sections.
///
/// `Err` when it cannot be built: bad numbers, a pitch cone of 90° or more (crown
/// and internal bevel gears are not supported), pointed teeth, a face width that
/// reaches too close to the apex, or a bore too big for the toe.
pub fn bevel(spec: &BevelSpec) -> Result<BevelGeometry, String> {
    let (c, warnings) = bevel_cone(spec)?;
    let tooth = c.virtual_tooth();
    let z = spec.teeth as usize;
    let step = 2.0 * PI / spec.teeth as f64;
    let mut heel = Vec::with_capacity(z * tooth.len());
    for k in 0..z {
        for &(rho, th) in &tooth {
            heel.push(rotate2(c.heel_xy(rho, th), k as f64 * step));
        }
    }
    let toe = (c.cone - c.face) / c.cone;
    let sections = [1.0, 0.5 * (1.0 + toe), toe]
        .iter()
        .map(|&s| heel.iter().map(|p| [s * p[0], s * p[1], c.apex_h * (1.0 - s)]).collect())
        .collect();
    Ok(BevelGeometry {
        pitch_angle: c.delta.to_degrees(),
        face_angle: (c.delta + (c.ha / c.cone).atan()).to_degrees(),
        root_angle: (c.delta - (c.hf / c.cone).atan()).to_degrees(),
        outer_cone_distance: c.cone,
        pitch_diameter: 2.0 * c.r,
        outside_diameter: 2.0 * (c.r + c.ha * c.delta.cos()),
        face_width: c.face,
        apex_height: c.apex_h,
        virtual_teeth: c.zv,
        sections,
        bore: spec.bore,
        warnings,
    })
}

/// Works out how two bevel gears run together and where the driven one goes.
///
/// `Err` when the specs are not each other's mates: `driver.teeth` must equal
/// `driven.mate_teeth` and the other way round, and module, pressure angle and
/// shaft angle must match. Also `Err` when either gear cannot be built.
pub fn bevel_mesh(driver: &BevelSpec, driven: &BevelSpec) -> Result<BevelMesh, String> {
    if driver.teeth != driven.mate_teeth || driver.mate_teeth != driven.teeth {
        return Err(format!(
            "these bevel gears are not each other's mates: the driver has {} teeth and expects \
             a {}-tooth mate, the driven gear has {} teeth and expects a {}-tooth mate",
            driver.teeth, driver.mate_teeth, driven.teeth, driven.mate_teeth
        ));
    }
    same_tooth_system(driver.module, driven.module, driver.pressure_angle, driven.pressure_angle)?;
    if (driver.shaft_angle - driven.shaft_angle).abs() > 1e-9 {
        return Err(format!(
            "the shaft angles differ ({}° and {}°); both gears of a pair must use the same shaft angle",
            driver.shaft_angle, driven.shaft_angle
        ));
    }
    let (c1, w1) = bevel_cone(driver).map_err(|e| format!("driver: {e}"))?;
    let (c2, w2) = bevel_cone(driven).map_err(|e| format!("driven: {e}"))?;
    let mut warnings: Vec<String> = w1.into_iter().map(|w| format!("driver: {w}")).collect();
    warnings.extend(w2.into_iter().map(|w| format!("driven: {w}")));
    if (c1.face - c2.face).abs() > 1e-6 * c1.face.max(c2.face) {
        warnings.push(format!(
            "the face widths differ ({:.3} mm and {:.3} mm); the narrower gear's toe will not reach \
             the other's, so give both the same face width",
            c1.face, c2.face
        ));
    }

    let sigma = driver.shaft_angle.to_radians();
    // Direction from the apex towards the driven gear, and the contact element
    // (where the pitch cones touch) seen from the apex. The driver's cone opens
    // from the apex along -Z.
    let u2 = [sigma.sin(), 0.0, -sigma.cos()];
    let e = [c1.delta.sin(), 0.0, -c1.delta.cos()];
    let apex = [0.0, 0.0, c1.apex_h];
    let origin = add3(apex, scale3(u2, c2.apex_h));
    let along = dot3(e, u2);
    let x2 = normalize3(sub3(e, scale3(u2, along)));
    let z2 = scale3(u2, -1.0);

    let contact = virtual_contact_ratio(&c1, &c2);
    if contact < 1.0 {
        warnings
            .push(format!("contact ratio {contact:.2} is below 1: there are moments with no tooth pair in contact"));
    } else if contact < 1.2 {
        warnings.push(format!("contact ratio {contact:.2} is below 1.2: the drive will be rough"));
    }

    Ok(BevelMesh {
        ratio: driver.teeth as f64 / driven.teeth as f64,
        apex_distance_driver: c1.apex_h,
        apex_distance_driven: c2.apex_h,
        shaft_angle: driver.shaft_angle,
        driven_origin: origin,
        driven_x: x2,
        driven_z: z2,
        phase: 180.0 / driven.teeth as f64,
        contact_ratio: contact,
        warnings,
    })
}

/// The cone and virtual-gear sizes of a checked bevel gear (radians, mm).
struct Cone {
    delta: f64,
    /// Heel pitch radius.
    r: f64,
    /// Outer cone distance.
    cone: f64,
    ha: f64,
    hf: f64,
    face: f64,
    /// Apex height above the crown plane.
    apex_h: f64,
    /// Virtual spur gear: teeth, pitch, base, tip and root radii.
    zv: f64,
    rv: f64,
    rbv: f64,
    rav: f64,
    rfv: f64,
    alpha: f64,
    /// Half tooth angle at the virtual pitch circle.
    psi_p: f64,
}

impl Cone {
    /// Half-angle of the virtual tooth at virtual radius `rho` (radial below the base circle).
    fn psi(&self, rho: f64) -> f64 {
        let base = self.psi_p + inv(self.alpha);
        if rho <= self.rbv { base } else { base - inv((self.rbv / rho).acos()) }
    }

    /// Radii along one flank from the root to the tip (both included).
    fn flank_radii(&self) -> Vec<f64> {
        let mut out = Vec::with_capacity(BEVEL_FLANK_POINTS + 1);
        let start = if self.rfv < self.rbv {
            out.push(self.rfv);
            self.rbv
        } else {
            self.rfv
        };
        let t0 = roll(self.rbv, start);
        let t1 = roll(self.rbv, self.rav);
        for i in 0..BEVEL_FLANK_POINTS {
            let rho = if i == BEVEL_FLANK_POINTS - 1 {
                self.rav
            } else {
                let t = t0 + (t1 - t0) * i as f64 / (BEVEL_FLANK_POINTS - 1) as f64;
                if i == 0 { start } else { self.rbv * (1.0 + t * t).sqrt() }
            };
            out.push(rho);
        }
        out
    }

    /// One tooth of the virtual gear as (radius, angle) pairs, centred on angle 0,
    /// counter-clockwise from the middle of the space before it (at -pi/zv, included)
    /// to just short of the middle of the space after it.
    fn virtual_tooth(&self) -> Vec<(f64, f64)> {
        let gap = PI / self.zv;
        let psi_f = self.psi(self.rfv);
        let psi_a = self.psi(self.rav);
        let flank = self.flank_radii();
        let mut pts = Vec::new();
        for i in 0..BEVEL_ROOT_STEPS {
            let t = i as f64 / BEVEL_ROOT_STEPS as f64;
            pts.push((self.rfv, -gap + t * (gap - psi_f)));
        }
        for &rho in &flank {
            pts.push((rho, -self.psi(rho)));
        }
        for i in 1..BEVEL_TIP_STEPS {
            let t = i as f64 / BEVEL_TIP_STEPS as f64;
            pts.push((self.rav, -psi_a + 2.0 * psi_a * t));
        }
        for &rho in flank.iter().rev() {
            pts.push((rho, self.psi(rho)));
        }
        for i in 1..BEVEL_ROOT_STEPS {
            let t = i as f64 / BEVEL_ROOT_STEPS as f64;
            pts.push((self.rfv, psi_f + t * (gap - psi_f)));
        }
        pts
    }

    /// Maps a point of the virtual gear (radius `rho`, angle `th`) to the heel plane:
    /// onto the back cone, then from the apex onto the crown plane z = 0.
    fn heel_xy(&self, rho: f64, th: f64) -> P2 {
        let (sd, cd) = self.delta.sin_cos();
        // Back-cone point, with z measured from the heel pitch circle's plane.
        let r3 = rho * cd;
        let z3 = -self.r * sd / cd + rho * sd;
        let a = self.cone * cd;
        let zc = self.ha * sd;
        let lam = (a - zc) / (a - z3);
        polar(r3 * lam, th / cd)
    }
}

/// Checks a bevel spec and works out its cones.
fn bevel_cone(s: &BevelSpec) -> Result<(Cone, Vec<String>), String> {
    for (name, v) in [
        ("module", s.module),
        ("shaft_angle", s.shaft_angle),
        ("pressure_angle", s.pressure_angle),
        ("face_width", s.face_width),
        ("backlash", s.backlash),
        ("bore", s.bore),
    ] {
        if !v.is_finite() {
            return Err(format!("{name} must be a finite number"));
        }
    }
    if s.module <= 0.0 {
        return Err("module must be greater than zero".into());
    }
    if s.teeth < 5 || s.mate_teeth < 5 {
        return Err(format!(
            "bevel gears need at least 5 teeth each (got {} and a {}-tooth mate)",
            s.teeth, s.mate_teeth
        ));
    }
    if !(s.shaft_angle > 0.0 && s.shaft_angle < 180.0) {
        return Err(format!("shaft angle must be between 0° and 180° (got {}°)", s.shaft_angle));
    }
    if !(s.pressure_angle >= 10.0 && s.pressure_angle <= 35.0) {
        return Err(format!("pressure angle must be between 10° and 35° (got {}°)", s.pressure_angle));
    }
    if s.backlash < 0.0 || s.face_width < 0.0 || s.bore < 0.0 {
        return Err("backlash, face_width and bore cannot be negative".into());
    }
    let m = s.module;
    let z = s.teeth as f64;
    let sigma = s.shaft_angle.to_radians();
    let delta = sigma.sin().atan2(s.mate_teeth as f64 / z + sigma.cos());
    if delta.to_degrees() >= 89.5 {
        return Err(format!(
            "the pitch cone angle would be {:.1}°: a crown gear (90°) or internal bevel gear, which \
             is not supported; use a smaller shaft angle or more teeth on the mate",
            delta.to_degrees()
        ));
    }
    let r = m * z / 2.0;
    let cone = r / delta.sin();
    let ha = m;
    let hf = 1.25 * m;
    let mut warnings = Vec::new();
    let face_default = (cone / 3.0).min(10.0 * m);
    let face = if s.face_width > 0.0 { s.face_width } else { face_default };
    if face >= 0.6 * cone {
        return Err(format!(
            "a face width of {face:.2} mm reaches too close to the apex (cone distance {cone:.2} mm); \
             keep it under a third of the cone distance"
        ));
    }
    if face > face_default * 1.0001 {
        warnings.push(format!(
            "face width {face:.2} mm is more than the usual limit of {face_default:.2} mm \
             (a third of the cone distance or 10 modules); the toe teeth get small and weak"
        ));
    }
    let apex_h = cone * delta.cos() - ha * delta.sin();
    if apex_h <= 0.0 {
        return Err("the cone is too flat: the apex would be behind the crown".into());
    }
    if delta - (hf / cone).atan() <= 0.0 {
        return Err("the root cone would turn inside out; use more teeth on this gear".into());
    }
    let alpha = s.pressure_angle.to_radians();
    let rv = r / delta.cos();
    let zv = z / delta.cos();
    let thick = PI * m / 2.0 - s.backlash;
    if thick <= 0.0 {
        return Err("the backlash is bigger than the tooth thickness".into());
    }
    let c = Cone {
        delta,
        r,
        cone,
        ha,
        hf,
        face,
        apex_h,
        zv,
        rv,
        rbv: rv * alpha.cos(),
        rav: rv + ha,
        rfv: rv - hf,
        alpha,
        psi_p: thick / (2.0 * rv),
    };
    let tip = 2.0 * c.rav * c.psi(c.rav);
    if tip < 0.01 * m {
        return Err("the teeth come to a point before the tip; reduce the backlash or the pressure angle".into());
    }
    if tip < 0.25 * m {
        warnings.push(format!("pointed teeth: the heel tip land is only {tip:.3} mm wide"));
    }
    if c.psi(c.rfv) >= PI / zv {
        return Err("the tooth spaces close up at the root; use more teeth".into());
    }
    let z_min = 2.0 / alpha.sin().powi(2);
    if zv < z_min {
        warnings.push(format!(
            "undercut: the virtual spur gear has {zv:.1} teeth, below the undercut limit of about \
             {z_min:.0} for a {}° pressure angle; a cut gear would be undercut and the mate's tips \
             may hit the roots of this one",
            s.pressure_angle
        ));
    }
    if s.bore > 0.0 {
        let toe = (cone - face) / cone;
        let root_toe = toe * c.heel_xy(c.rfv, 0.0)[0];
        let wall = root_toe - s.bore / 2.0;
        if wall < 0.25 * m * toe {
            return Err(format!(
                "a {} mm bore leaves no material inside the toe's {:.2} mm root circle",
                s.bore,
                2.0 * root_toe
            ));
        }
        if wall < 1.5 * m * toe {
            warnings.push(format!("thin wall: only {wall:.2} mm between the bore and the toe's tooth roots"));
        }
    }
    Ok((c, warnings))
}

fn virtual_contact_ratio(a: &Cone, b: &Cone) -> f64 {
    let la = (a.rav * a.rav - a.rbv * a.rbv).sqrt();
    let lb = (b.rav * b.rav - b.rbv * b.rbv).sqrt();
    let m = a.ha;
    (la + lb - (a.rv + b.rv) * a.alpha.sin()) / (PI * m * a.alpha.cos())
}

// ===========================================================================
// Worms and worm wheels
// ===========================================================================

/// A cylindrical worm (straight-sided thread in the axial section, ZA style).
///
/// Every field has a default (see [`WormSpec::default`]).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct WormSpec {
    /// Axial module in mm (axial pitch = pi * module). Default 1.
    pub module: f64,
    /// Number of thread starts, 1 to 8. Default 1.
    pub starts: u32,
    /// Diameter factor q: pitch diameter = q * module. At least 4. Default 10.
    pub diameter_factor: f64,
    /// Worm length in mm. 0 (the default) means 2.5 * pitch diameter.
    pub length: f64,
    /// Normal pressure angle in degrees (the wheel uses the same one). Default 20.
    /// The thread's straight axial flanks lean at the axial pressure angle
    /// `atan(tan(pressure_angle) / cos(lead angle))`.
    pub pressure_angle: f64,
    /// Right-hand thread (the usual kind). Default true.
    pub right_hand: bool,
    /// Axial play taken off the thread thickness at the pitch line, in mm. Default 0.05.
    pub backlash: f64,
    /// Diameter of a centre hole in mm, 0 = none.
    pub bore: f64,
}

impl Default for WormSpec {
    fn default() -> Self {
        WormSpec {
            module: 1.0,
            starts: 1,
            diameter_factor: 10.0,
            length: 0.0,
            pressure_angle: 20.0,
            right_hand: true,
            backlash: 0.05,
            bore: 0.0,
        }
    }
}

/// A worm, ready to build as a core cylinder plus swept thread(s).
///
/// # Frame
///
/// The worm axis is +Z. The core is a cylinder of `core_diameter` from z = 0 to
/// z = `length`, centred on the axis (cut `bore` through it if non-zero).
///
/// # Building the thread by sweeping
///
/// `thread_section` is one thread tooth's axial section, already sitting at the
/// start of the sweep: a 2D point `[a, b]` is the 3D point `(a, 0, b)` (so the 2D
/// first coordinate is the radius along world +X and the second is height along
/// world +Z; the section lies in the XZ plane, on the +X side). The first point
/// of `helix` is `(pitch radius, 0, thread_start_z)`, which is the section's
/// reference point (on its centre line at the pitch radius).
///
/// The thread solid is the section carried by the screw motion that follows the
/// helix: at a helix point that has turned θ degrees about the axis from the start,
/// the section is the start section rotated by θ about +Z (θ > 0 is
/// counter-clockwise seen from +Z for a right-hand worm, clockwise for a left-hand
/// one) and lifted by `lead * |θ| / 360`. The section always stays in a plane that
/// contains the axis. A kernel sweep with the binormal (auxiliary direction) held
/// on the worm axis does exactly this, e.g. OpenCascade
/// `BRepOffsetAPI_MakePipeShell` with `SetMode(gp_Dir(0, 0, 1))`; a plain Frenet
/// sweep also works on a constant helix. The section dips 0.25 module below the
/// core surface so the thread fuses with the core cleanly.
///
/// For `starts` > 1, make `starts` copies of the swept thread, copy k rotated by
/// `k * 360 / starts` degrees about +Z. The thread runs from `thread_start_z` to
/// `thread_end_z` (its centre line); its blunt ends stay inside `0..length`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct WormGeometry {
    /// Pitch (reference) diameter `q * module`, in mm.
    pub pitch_diameter: f64,
    /// Tip diameter `pitch + 2 * module`.
    pub outside_diameter: f64,
    /// Root diameter `pitch - 2.5 * module`.
    pub root_diameter: f64,
    /// Axial pitch `pi * module` (distance between neighbouring threads along the axis).
    pub axial_pitch: f64,
    /// Lead `starts * axial pitch`: how far one thread advances per turn.
    pub lead: f64,
    /// Lead angle in degrees, `atan(starts / q)`, measured at the pitch diameter
    /// between the thread and a plane square to the axis.
    pub lead_angle: f64,
    /// Axial pressure angle in degrees (lean of the straight flanks in the axial section).
    pub axial_pressure_angle: f64,
    /// Number of thread starts.
    pub starts: u32,
    /// The thread's axial section: a closed 2D loop in the (r, z) half-plane —
    /// r radial (x), z along the axis (y) — of ONE thread tooth, to be swept along
    /// `helix`. Counter-clockwise in that plane; the last point joins the first.
    /// See the type's docs for exactly how to place and sweep it.
    pub thread_section: Vec<[f64; 2]>,
    /// The helix followed by the section's reference point, at the pitch radius,
    /// from z = `thread_start_z` to `thread_end_z`, 24 points per turn (both ends
    /// included). For a sweep.
    pub helix: Vec<[f64; 3]>,
    /// Height of the helix's first point.
    pub thread_start_z: f64,
    /// Height of the helix's last point.
    pub thread_end_z: f64,
    /// Diameter of the core cylinder to union with the thread (the root diameter).
    pub core_diameter: f64,
    /// Length of the core cylinder along +Z from z = 0.
    pub length: f64,
    /// Centre hole diameter (0 = none).
    pub bore: f64,
    /// Things worth knowing: thin worm, short worm, thin wall around the bore.
    pub warnings: Vec<String>,
}

/// How a worm and its wheel run together, and where the wheel goes.
///
/// # Placing the wheel
///
/// Draw the worm with [`worm`] where it is. Draw the wheel from [`worm_wheel`] with
/// [`crate::gear::gear_outline`] and extrude it with its helical twist,
/// symmetrically about its own z = 0 plane (so its mid-plane contains the worm
/// axis). Put the wheel's own origin at `wheel_center`, its own +X along world -X
/// (pointing at the worm axis, so the wheel tooth drawn on +X sits in a thread gap),
/// and its own +Z along world -Y (own +Y is then world -Z).
///
/// # Turning
///
/// When the worm turns by t degrees counter-clockwise about +Z, the wheel turns by
/// `ratio * t` degrees about its own +Z (world -Y) for a right-hand worm, and the
/// other way (about world +Y) for a left-hand one.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct WormMesh {
    /// Distance between the worm axis and the wheel axis, `module * (q + wheel teeth) / 2`.
    pub center_distance: f64,
    /// Wheel degrees per worm degree, `starts / wheel teeth`.
    pub ratio: f64,
    /// Lead angle in degrees.
    pub lead_angle: f64,
    /// True when the wheel cannot drive the worm backwards: the lead angle is below
    /// the friction angle `atan(0.1 / cos(pressure angle))` (about 6° for steel on
    /// bronze or plastic). Vibration can still creep a self-locking drive; use a
    /// brake where holding a load matters for safety.
    pub self_locking: bool,
    /// Estimated efficiency (0..1) with the worm driving, for lubricated running
    /// friction of 0.05: `tan(lead) / tan(lead + friction angle)`.
    pub efficiency_estimate: f64,
    /// Wheel pitch diameter `module * wheel teeth`.
    pub wheel_pitch_diameter: f64,
    /// Where to put the wheel's centre (see the type's docs): `(center_distance, 0, z)`
    /// with z the thread gap nearest the middle of the worm.
    pub wheel_center: [f64; 3],
    /// Shortest worm length that keeps the full contact zone on the thread, in mm.
    pub min_worm_length: f64,
    /// Things worth knowing, including the wheel's own gear warnings.
    pub warnings: Vec<String>,
}

/// Builds a worm: sizes, thread section and helix.
pub fn worm(spec: &WormSpec) -> Result<WormGeometry, String> {
    let w = worm_sizes(spec)?;
    let r1 = w.d1 / 2.0;
    let ra = w.da / 2.0;
    let rf = w.df / 2.0;
    let wa = w.half_width(ra);
    let wf = w.half_width(rf);
    let r_in = rf - 0.25 * w.m;
    let z0 = wf;
    let z1 = w.length - wf;
    if z1 - z0 < 0.25 * w.lead {
        return Err(format!(
            "a {:.2} mm worm is too short for its thread; make it at least {:.2} mm long",
            w.length,
            2.0 * wf + 0.25 * w.lead
        ));
    }
    let thread_section =
        vec![[r_in, z0 - wf], [rf, z0 - wf], [ra, z0 - wa], [ra, z0 + wa], [rf, z0 + wf], [r_in, z0 + wf]];
    let turns = (z1 - z0) / w.lead;
    let n = ((turns * HELIX_POINTS_PER_TURN as f64).ceil() as usize).max(2);
    let hand = if spec.right_hand { 1.0 } else { -1.0 };
    let helix = (0..=n)
        .map(|i| {
            let f = i as f64 / n as f64;
            let th = 2.0 * PI * turns * f;
            let (s, c) = (hand * th).sin_cos();
            [r1 * c, r1 * s, z0 + (z1 - z0) * f]
        })
        .collect();
    Ok(WormGeometry {
        pitch_diameter: w.d1,
        outside_diameter: w.da,
        root_diameter: w.df,
        axial_pitch: w.px,
        lead: w.lead,
        lead_angle: w.gamma.to_degrees(),
        axial_pressure_angle: w.alpha_x.to_degrees(),
        starts: spec.starts,
        thread_section,
        helix,
        thread_start_z: z0,
        thread_end_z: z1,
        core_diameter: w.df,
        length: w.length,
        bore: spec.bore,
        warnings: w.warnings,
    })
}

/// The same worm as [`worm`] (core and all threads together) described as a stack
/// of cross-sections, for kernels without a helical sweep: loft through them in
/// order. Each ring is a closed loop of 144 points (counter-clockwise seen from +Z,
/// the first at angle 0 on +X, the last point joins the first) in the plane
/// z = const, from z = 0 to z = `length`, 12 rings per axial pitch. The thread's
/// blunt ends match the swept version. Point `i` of every ring is at the same angle,
/// so a ruled loft between neighbouring rings is a fair approximation (the finer the
/// rings, the closer to the true screw surface).
pub fn worm_rings(spec: &WormSpec) -> Result<Vec<Vec<[f64; 3]>>, String> {
    let g = worm(spec)?;
    let w = worm_sizes(spec)?;
    let hand = if spec.right_hand { 1.0 } else { -1.0 };
    let c = w.lead / (2.0 * PI);
    let rf = w.df / 2.0;
    let rings = ((w.length / w.px) * RINGS_PER_PITCH as f64).ceil().max(2.0) as usize;
    let mut out = Vec::with_capacity(rings + 1);
    for k in 0..=rings {
        let z = w.length * k as f64 / rings as f64;
        let ring = (0..RING_POINTS)
            .map(|i| {
                let phi = 2.0 * PI * i as f64 / RING_POINTS as f64;
                let u0 = z - g.thread_start_z - hand * c * phi;
                let u = u0 - w.px * (u0 / w.px).round();
                let zc = z - u;
                let rho =
                    if zc >= g.thread_start_z - 1e-9 && zc <= g.thread_end_z + 1e-9 { w.axial_radius(u) } else { rf };
                let (s, co) = phi.sin_cos();
                [rho * co, rho * s, z]
            })
            .collect();
        out.push(ring);
    }
    Ok(out)
}

/// The worm wheel as a helical gear: normal module `module * cos(lead angle)`
/// (so its transverse module equals the worm's axial module), helix angle equal
/// to the lead angle with the same hand as the worm (positive = right hand), the
/// worm's normal pressure angle, and addendum/dedendum stretched by
/// `1 / cos(lead angle)` so the radial depths match the worm (1 and 1.25 axial
/// modules). The wheel's backlash is the worm's.
///
/// This is an approximation without throating: a real worm wheel is hobbed to wrap
/// around the worm. `face_width` is checked (it must be positive and no wider than
/// the worm's outside diameter, about 0.7 of it is a good choice) but is not part of
/// a [`GearSpec`]; extrude the wheel by it.
pub fn worm_wheel(worm: &WormSpec, teeth: u32, face_width: f64) -> Result<GearSpec, String> {
    let w = worm_sizes(worm)?;
    if !face_width.is_finite() || face_width <= 0.0 {
        return Err("the wheel's face width must be greater than zero".into());
    }
    if face_width > w.da {
        return Err(format!(
            "a {face_width:.2} mm wheel face is wider than the worm ({:.2} mm outside diameter); without \
             throating only the middle can touch the thread, keep it under about {:.2} mm",
            w.da,
            0.7 * w.da
        ));
    }
    let cg = w.gamma.cos();
    let hand = if worm.right_hand { 1.0 } else { -1.0 };
    let g = GearSpec {
        module: w.m * cg,
        teeth,
        pressure_angle: worm.pressure_angle,
        helix_angle: hand * w.gamma.to_degrees(),
        backlash: worm.backlash,
        addendum: 1.0 / cg,
        dedendum: 1.25 / cg,
        ..GearSpec::default()
    };
    gear::validate(&g).map_err(|e| format!("worm wheel: {e}"))?;
    Ok(g)
}

/// Works out how a worm drives a wheel with `wheel_teeth` teeth.
pub fn worm_mesh(worm: &WormSpec, wheel_teeth: u32) -> Result<WormMesh, String> {
    let geo = self::worm(worm)?;
    let w = worm_sizes(worm)?;
    let wheel = worm_wheel(worm, wheel_teeth, 0.5 * w.da)?;
    let mut warnings = geo.warnings.clone();
    warnings.extend(gear::validate(&wheel)?.into_iter().map(|x| format!("wheel: {x}")));
    let z2 = wheel_teeth as f64;
    let d2 = w.m * z2;
    let a = 0.5 * (w.d1 + d2);
    let cos_an = w.alpha_n.cos();
    let rho_static = (MU_STATIC / cos_an).atan();
    let rho_run = (MU_RUNNING / cos_an).atan();
    let self_locking = w.gamma < rho_static;
    let efficiency = w.gamma.tan() / (w.gamma + rho_run).tan();
    let min_len = if worm.starts <= 2 { (11.0 + 0.06 * z2) * w.m } else { (12.5 + 0.09 * z2) * w.m };
    if w.length < min_len {
        warnings.push(format!(
            "the worm is {:.1} mm long but the wheel's contact zone needs about {min_len:.1} mm; \
             make the worm longer",
            w.length
        ));
    }
    if wheel_teeth < 20 {
        warnings.push(format!(
            "a worm wheel with only {wheel_teeth} teeth is unusual (20 to 100 is normal); expect undercut and \
             a short contact"
        ));
    }
    // A thread gap faces +X at z = thread_start + (i + 1/2) axial pitches.
    let mid = 0.5 * w.length;
    let i = ((mid - geo.thread_start_z) / w.px - 0.5).round();
    let zc = geo.thread_start_z + (i + 0.5) * w.px;
    Ok(WormMesh {
        center_distance: a,
        ratio: worm.starts as f64 / z2,
        lead_angle: w.gamma.to_degrees(),
        self_locking,
        efficiency_estimate: efficiency,
        wheel_pitch_diameter: d2,
        wheel_center: [a, 0.0, zc],
        min_worm_length: min_len,
        warnings,
    })
}

/// Checked worm sizes (radians, mm).
struct WormSizes {
    m: f64,
    d1: f64,
    da: f64,
    df: f64,
    px: f64,
    lead: f64,
    gamma: f64,
    alpha_n: f64,
    alpha_x: f64,
    /// Axial thread thickness at the pitch line.
    thick: f64,
    length: f64,
    warnings: Vec<String>,
}

impl WormSizes {
    /// Half the axial thread thickness at radius `rho` (straight flanks).
    fn half_width(&self, rho: f64) -> f64 {
        self.thick / 2.0 - (rho - self.d1 / 2.0) * self.alpha_x.tan()
    }

    /// Outer radius of the worm at axial offset `u` from a thread's centre line
    /// (|u| at most half an axial pitch).
    fn axial_radius(&self, u: f64) -> f64 {
        let (ra, rf) = (self.da / 2.0, self.df / 2.0);
        let u = u.abs();
        if u <= self.half_width(ra) {
            ra
        } else if u >= self.half_width(rf) {
            rf
        } else {
            self.d1 / 2.0 + (self.thick / 2.0 - u) / self.alpha_x.tan()
        }
    }
}

fn worm_sizes(s: &WormSpec) -> Result<WormSizes, String> {
    for (name, v) in [
        ("module", s.module),
        ("diameter_factor", s.diameter_factor),
        ("length", s.length),
        ("pressure_angle", s.pressure_angle),
        ("backlash", s.backlash),
        ("bore", s.bore),
    ] {
        if !v.is_finite() {
            return Err(format!("{name} must be a finite number"));
        }
    }
    if s.module <= 0.0 {
        return Err("module must be greater than zero".into());
    }
    if s.starts == 0 || s.starts > 8 {
        return Err(format!("a worm needs 1 to 8 thread starts (got {})", s.starts));
    }
    if s.diameter_factor < 4.0 {
        return Err(format!(
            "diameter factor q must be at least 4 (got {}); the core would be too thin",
            s.diameter_factor
        ));
    }
    if !(s.pressure_angle >= 10.0 && s.pressure_angle <= 30.0) {
        return Err(format!("pressure angle must be between 10° and 30° (got {}°)", s.pressure_angle));
    }
    if s.backlash < 0.0 || s.length < 0.0 || s.bore < 0.0 {
        return Err("backlash, length and bore cannot be negative".into());
    }
    let m = s.module;
    let n = s.starts as f64;
    let q = s.diameter_factor;
    let gamma = (n / q).atan();
    if gamma.to_degrees() > 45.0 {
        return Err(format!(
            "the lead angle would be {:.1}°; keep starts / q under 1 (lead angle under 45°)",
            gamma.to_degrees()
        ));
    }
    let alpha_n = s.pressure_angle.to_radians();
    let alpha_x = (alpha_n.tan() / gamma.cos()).atan();
    let d1 = q * m;
    let px = PI * m;
    let thick = px / 2.0 - s.backlash;
    let mut warnings = Vec::new();
    let w = WormSizes {
        m,
        d1,
        da: d1 + 2.0 * m,
        df: d1 - 2.5 * m,
        px,
        lead: n * px,
        gamma,
        alpha_n,
        alpha_x,
        thick,
        length: if s.length > 0.0 { s.length } else { 2.5 * d1 },
        warnings: Vec::new(),
    };
    if w.half_width(w.da / 2.0) < 0.05 * m {
        return Err("the thread comes to a point; reduce the backlash or the pressure angle".into());
    }
    if q < 6.0 {
        warnings.push(format!("q = {q} gives a thin worm that may bend under load; 8 to 12 is usual"));
    }
    if s.bore > 0.0 {
        let wall = w.df / 2.0 - s.bore / 2.0;
        if wall < 0.5 * m {
            return Err(format!(
                "a {} mm bore leaves no material inside the worm's {:.2} mm root diameter",
                s.bore, w.df
            ));
        }
        if wall < 1.5 * m {
            warnings.push(format!("thin wall: only {wall:.2} mm between the bore and the thread roots"));
        }
    }
    Ok(WormSizes { warnings, ..w })
}

// ===========================================================================
// Timing pulleys and belts
// ===========================================================================

/// A timing pulley (or a plain pulley for a flat or round belt).
///
/// Every field has a default (see [`PulleySpec::default`]).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct PulleySpec {
    /// Belt profile: "GT2" (2 mm pitch), "GT2-3" (3 mm), "HTD3", "HTD5", "T2.5",
    /// "T5", "MXL", or "flat". Case, spaces, dashes and a trailing "M"/"mm" are
    /// forgiven ("htd-5m", "2GT", "3GT", "GT2 3mm" all work). Default "GT2".
    pub profile: String,
    /// Number of teeth (grooves). Ignored for flat pulleys. Default 20.
    pub teeth: u32,
    /// Width of the belt in mm; the toothed part should be about 1 mm wider.
    /// Default 6.
    pub belt_width: f64,
    /// Whether the pulley has flanges either side (see [`flange_diameter`]).
    /// Default true. The flanges are not part of [`pulley_outline`].
    pub flanges: bool,
    /// Diameter of a centre hole in mm, 0 = none. Default 0.
    pub bore: f64,
    /// Diameter of a flat pulley in mm (flat pulleys only).
    pub diameter: f64,
}

impl Default for PulleySpec {
    fn default() -> Self {
        PulleySpec { profile: "GT2".into(), teeth: 20, belt_width: 6.0, flanges: true, bore: 0.0, diameter: 0.0 }
    }
}

/// A belt running on two pulleys.
///
/// The driver (first pulley) sits at the origin and the driven one at
/// `(center_distance, 0)`; both turn the same way.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Belt {
    /// Pitch length of the belt in mm at `center_distance`.
    pub length: f64,
    /// Belt tooth count: the exact count for [`belt_for_teeth`], the nearest whole
    /// count for [`belt_for_distance`] (a warning gives the centre distance it
    /// needs when the length is not a whole number of teeth). `None` for flat belts.
    pub teeth: Option<u32>,
    /// Distance between the pulley centres in mm.
    pub center_distance: f64,
    /// Degrees of wrap on the smaller pulley.
    pub wrap_small: f64,
    /// Driven degrees per driver degree, positive (both turn the same way):
    /// driver pitch diameter / driven pitch diameter.
    pub ratio: f64,
    /// Belt teeth engaged on the smaller pulley (`teeth * wrap / 360`); 0 for flat belts.
    pub teeth_in_mesh_small: f64,
    /// The belt's pitch line as a closed polyline around both pulleys, placed at
    /// (0,0) and (center_distance, 0), on the pulleys' pitch circles. It runs
    /// counter-clockwise: from where the lower straight run meets the second
    /// pulley, round the second pulley, along the upper run, round the first
    /// pulley; points are at most 2° apart on the arcs. The last point joins back
    /// to the first (it is not repeated), which closes the lower run.
    pub path: Vec<[f64; 2]>,
    /// Things worth knowing: few teeth in mesh, small wrap, small pulleys, odd length.
    pub warnings: Vec<String>,
}

/// The pulley's 2D section: one closed counter-clockwise outer loop with one tooth
/// GAP (groove) centred on +X, plus a clockwise bore loop if `bore > 0`.
///
/// Groove shapes:
/// * GT2 2 mm: the published Gates/RepRap GT2 geometry, built exactly from arcs:
///   groove depth 0.75 mm, groove bottom radius 0.555 mm (centre 0.195 mm below the
///   outside circle), flank radius 1.0 mm with its centre 0.40 mm across the groove
///   centre line on the outside circle (tangent to the bottom arc), and 0.15 mm tip
///   fillets onto the outside circle. Pitch-line offset 0.254 mm.
/// * GT2-3 (3 mm): the GT2 2 mm geometry scaled by 1.5 (depth 1.125, radii 0.8325,
///   1.5, 0.225; pitch-line offset 0.381), which matches the published 3 mm figures
///   to within a few hundredths.
/// * HTD 3M / 5M: same arc construction (bottom arc, tangent flank arcs, tip
///   fillets) fitted to the groove depth and width of the RepRap parametric pulley
///   tables (3M: 1.289 deep, 2.27 wide; 5M: 2.199 deep, 3.781 wide) with a bottom
///   radius of 0.4 × the width and tip fillets of 0.08 × the pitch; pitch-line
///   offsets 0.381 and 0.5715 mm.
/// * T2.5, T5 and MXL (trapezoidal): straight flanks at 20° to the groove centre
///   line (40° included), flat bottom, sharp corners; depth and width at the
///   outside circle from the same tables (T2.5: 0.7 × 1.678; T5: 1.19 × 3.264;
///   MXL: 0.508 × 1.321). Pitch-line offsets 0.3 (T2.5), 0.5 (T5) and 0.254 (MXL).
/// * flat: a plain circle of `diameter`.
///
/// Grooves are placed as rigid shapes around the outside circle (not bent to it).
pub fn pulley_outline(spec: &PulleySpec) -> Result<Vec<Vec<Seg>>, String> {
    let kind = pulley_kind(spec)?;
    let mut loops = Vec::new();
    let root = match &kind {
        Kind::Flat(d) => {
            loops.push(circle(d / 2.0));
            *d
        }
        Kind::Toothed(p) => {
            loops.push(toothed_outline(p, spec.teeth)?);
            outside_of(p, spec.teeth) - 2.0 * p.groove.depth()
        }
    };
    if spec.bore > 0.0 {
        if spec.bore >= root - 0.5 {
            return Err(format!(
                "a {} mm bore leaves no material inside the pulley's {root:.2} mm root diameter",
                spec.bore
            ));
        }
        loops.push(reverse_loop(&circle(spec.bore / 2.0)));
    }
    Ok(loops)
}

/// Pitch diameter in mm (where the belt's cords run): `teeth * pitch / pi`, or the
/// diameter of a flat pulley. 0 for an unknown profile.
pub fn pitch_diameter(spec: &PulleySpec) -> f64 {
    match pulley_kind(spec) {
        Ok(Kind::Flat(d)) => d,
        Ok(Kind::Toothed(p)) => p.pitch * spec.teeth as f64 / PI,
        Err(_) => 0.0,
    }
}

/// Outside diameter in mm: pitch diameter minus twice the pitch-line offset
/// (GT2: `pitch - 0.508`), or the diameter of a flat pulley. 0 for an unknown profile.
pub fn outside_diameter(spec: &PulleySpec) -> f64 {
    match pulley_kind(spec) {
        Ok(Kind::Flat(d)) => d,
        Ok(Kind::Toothed(p)) => outside_of(&p, spec.teeth),
        Err(_) => 0.0,
    }
}

/// A suggested flange diameter in mm: the outside diameter plus the belt's
/// thickness and 0.5 mm, all round. (A flat pulley uses a 1 mm belt.) Make each
/// flange about 1 mm thick and the toothed part `belt_width + 1` mm wide.
pub fn flange_diameter(spec: &PulleySpec) -> f64 {
    let t = match pulley_kind(spec) {
        Ok(Kind::Toothed(p)) => p.belt_thickness,
        _ => 1.0,
    };
    outside_diameter(spec) + 2.0 * (t + 0.5)
}

/// The belt that runs on pulleys `a` (driver, at the origin) and `b` (at
/// `(center_distance, 0)`): its pitch length at that distance, wrap, ratio and path.
///
/// The belt length comes from the exact open-belt formula
/// `L = 2 C cos(phi) + pi (D + d) / 2 + phi (D - d)` with `phi = asin((D - d) / (2 C))`.
/// For toothed belts `teeth` is the nearest whole tooth count; when the length is
/// not within 0.01 tooth of it, a warning gives that belt and the centre distance it
/// needs. (Belts are sold in many lengths; check your supplier for that count.)
pub fn belt_for_distance(a: &PulleySpec, b: &PulleySpec, center_distance: f64) -> Result<Belt, String> {
    let pair = belt_pair(a, b)?;
    check_distance(&pair, center_distance)?;
    let length = open_belt_length(pair.d1, pair.d2, center_distance);
    let mut warnings = Vec::new();
    let teeth = match pair.pitch {
        Some(p) => {
            let exact = length / p;
            let n = exact.round().max(1.0) as u32;
            if (exact - n as f64).abs() > 0.01 {
                let note = match solve_center(pair.d1, pair.d2, n as f64 * p) {
                    Some(c) if c > pair.min_center => format!("needs a centre distance of {c:.3} mm"),
                    _ => "does not fit these pulleys".to_string(),
                };
                warnings.push(format!(
                    "a {length:.2} mm belt is {exact:.2} teeth; the nearest whole belt has {n} teeth \
                     ({:.1} mm) and {note}",
                    n as f64 * p
                ));
            }
            Some(n)
        }
        None => None,
    };
    Ok(finish_belt(&pair, center_distance, length, teeth, warnings))
}

/// The centre distance at which a belt of `belt_teeth` teeth runs on pulleys `a`
/// (driver, at the origin) and `b`, solved numerically from the open-belt formula
/// (see [`belt_for_distance`]). `Err` for flat pulleys, or when the belt is too
/// short for the pulleys (they would touch).
pub fn belt_for_teeth(a: &PulleySpec, b: &PulleySpec, belt_teeth: u32) -> Result<Belt, String> {
    let pair = belt_pair(a, b)?;
    let Some(p) = pair.pitch else {
        return Err("flat belts have no teeth; use belt_for_distance".into());
    };
    let length = belt_teeth as f64 * p;
    let c = solve_center(pair.d1, pair.d2, length)
        .ok_or_else(|| format!("a {belt_teeth}-tooth belt ({length:.1} mm) is too short to go round these pulleys"))?;
    check_distance(&pair, c)
        .map_err(|_| format!("a {belt_teeth}-tooth belt ({length:.1} mm) is too short: the pulleys would touch"))?;
    Ok(finish_belt(&pair, c, length, Some(belt_teeth), Vec::new()))
}

/// What a pulley profile is made of.
struct Profile {
    name: &'static str,
    pitch: f64,
    /// Pitch-line offset: (pitch diameter - outside diameter) / 2.
    pld: f64,
    min_teeth: u32,
    belt_thickness: f64,
    groove: Groove,
}

#[derive(Clone, Copy)]
enum Groove {
    /// Bottom arc, flank arcs tangent to it (centres on the outside circle), tip fillets.
    Arcs { depth: f64, r_bottom: f64, r_flank: f64, r_tip: f64 },
    /// Straight flanks at `half_angle` (radians) to the centre line, flat bottom.
    Trapezoid { depth: f64, top_width: f64, half_angle: f64 },
}

impl Groove {
    fn depth(&self) -> f64 {
        match *self {
            Groove::Arcs { depth, .. } | Groove::Trapezoid { depth, .. } => depth,
        }
    }
}

enum Kind {
    Flat(f64),
    Toothed(Profile),
}

/// An arc groove fitted to a depth and an outside width: bottom radius 0.4 × width,
/// flank radius solved so the flank (centred on the outside circle, tangent to the
/// bottom arc) crosses the outside circle at ± width / 2.
fn fitted_arcs(depth: f64, width: f64, pitch: f64) -> Groove {
    let r_bottom = 0.4 * width;
    let e = r_bottom - width / 2.0;
    let k = depth - r_bottom;
    let d = -(k * k + e * e) / (2.0 * e);
    Groove::Arcs { depth, r_bottom, r_flank: r_bottom + d, r_tip: 0.08 * pitch }
}

fn profile_by_name(name: &str) -> Option<Kind> {
    let key: String = name.to_ascii_uppercase().chars().filter(|c| !matches!(c, ' ' | '-' | '_')).collect();
    let key = key.strip_suffix("MM").unwrap_or(&key).to_string();
    let trap = |depth: f64, top_width: f64| Groove::Trapezoid { depth, top_width, half_angle: 20f64.to_radians() };
    let p = match key.as_str() {
        "GT2" | "GT22" | "2GT" | "2MGT" | "GT2M" | "GT22M" => Profile {
            name: "GT2",
            pitch: 2.0,
            pld: 0.254,
            min_teeth: 12,
            belt_thickness: 1.38,
            groove: Groove::Arcs { depth: 0.75, r_bottom: 0.555, r_flank: 1.0, r_tip: 0.15 },
        },
        "GT23" | "3GT" | "3MGT" | "GT23M" => Profile {
            name: "GT2-3",
            pitch: 3.0,
            pld: 0.381,
            min_teeth: 14,
            belt_thickness: 2.41,
            groove: Groove::Arcs { depth: 1.125, r_bottom: 0.8325, r_flank: 1.5, r_tip: 0.225 },
        },
        "HTD3" | "HTD3M" | "3M" => Profile {
            name: "HTD3",
            pitch: 3.0,
            pld: 0.381,
            min_teeth: 10,
            belt_thickness: 2.4,
            groove: fitted_arcs(1.289, 2.27, 3.0),
        },
        "HTD5" | "HTD5M" | "5M" => Profile {
            name: "HTD5",
            pitch: 5.0,
            pld: 0.5715,
            min_teeth: 14,
            belt_thickness: 3.8,
            groove: fitted_arcs(2.199, 3.781, 5.0),
        },
        "T2.5" | "T25" => {
            Profile { name: "T2.5", pitch: 2.5, pld: 0.3, min_teeth: 10, belt_thickness: 1.3, groove: trap(0.7, 1.678) }
        }
        "T5" => {
            Profile { name: "T5", pitch: 5.0, pld: 0.5, min_teeth: 10, belt_thickness: 2.2, groove: trap(1.19, 3.264) }
        }
        "MXL" => Profile {
            name: "MXL",
            pitch: 2.032,
            pld: 0.254,
            min_teeth: 10,
            belt_thickness: 1.14,
            groove: trap(0.508, 1.321),
        },
        "FLAT" | "PLAIN" => return Some(Kind::Flat(0.0)),
        _ => return None,
    };
    Some(Kind::Toothed(p))
}

fn pulley_kind(spec: &PulleySpec) -> Result<Kind, String> {
    match profile_by_name(&spec.profile) {
        Some(Kind::Flat(_)) => {
            if !spec.diameter.is_finite() || spec.diameter <= 0.0 {
                return Err("a flat pulley needs a diameter greater than zero".into());
            }
            Ok(Kind::Flat(spec.diameter))
        }
        Some(k) => Ok(k),
        None => {
            Err(format!("unknown belt profile {:?}; use GT2, GT2-3, HTD3, HTD5, T2.5, T5, MXL or flat", spec.profile))
        }
    }
}

fn outside_of(p: &Profile, teeth: u32) -> f64 {
    p.pitch * teeth as f64 / PI - 2.0 * p.pld
}

/// The toothed outer loop (counter-clockwise, a groove centred on +X).
fn toothed_outline(p: &Profile, teeth: u32) -> Result<Vec<Seg>, String> {
    if teeth < 6 {
        return Err(format!("a {} pulley needs at least 6 teeth (got {teeth})", p.name));
    }
    let ro = outside_of(p, teeth) / 2.0;
    let step = 2.0 * PI / teeth as f64;
    // The upper (+Y) half of the groove, from the bottom outwards, and the point
    // where it meets the outside circle.
    let (upper, bottom, top): (Vec<Seg>, Seg, P2) = match p.groove {
        Groove::Arcs { depth, r_bottom, r_flank, r_tip } => {
            let k = depth - r_bottom;
            let d = r_flank - r_bottom;
            if d <= k {
                return Err(format!("the {} groove geometry is inconsistent", p.name));
            }
            let b = (d * d - k * k).sqrt();
            let centre_bottom = [ro - k, 0.0];
            let centre_flank = [ro, -b];
            let t_bottom = add2(centre_flank, scale2(sub2(centre_bottom, centre_flank), r_flank / d));
            let fillet = circle_meet(ro - r_tip, centre_flank, r_flank + r_tip)
                .ok_or_else(|| format!("a {}-tooth pulley is too small for the {} groove", teeth, p.name))?;
            let t_flank = add2(centre_flank, scale2(sub2(fillet, centre_flank), r_flank / (r_flank + r_tip)));
            let t_top = scale2(fillet, ro / norm2(fillet));
            let flank = short_arc(centre_flank, t_bottom, t_flank);
            let tip = short_arc(fillet, t_flank, t_top);
            let bottom = Seg::Arc { a: mirror(t_bottom), m: [ro - depth, 0.0], b: t_bottom };
            (vec![flank, tip], bottom, t_top)
        }
        Groove::Trapezoid { depth, top_width, half_angle } => {
            let hw = top_width / 2.0;
            if hw >= ro {
                return Err(format!("a {}-tooth pulley is too small for the {} groove", teeth, p.name));
            }
            let top = [(ro * ro - hw * hw).sqrt(), hw];
            let low = [ro - depth, hw - depth * half_angle.tan()];
            if low[1] <= 0.0 {
                return Err(format!("the {} groove geometry is inconsistent", p.name));
            }
            let bottom = Seg::Line { a: mirror(low), b: low };
            (vec![Seg::Line { a: low, b: top }], bottom, top)
        }
    };
    let half = angle2(top);
    if half >= step / 2.0 - 1e-3 {
        return Err(format!(
            "{} teeth is too few for the {} profile: the grooves would run into each other",
            teeth, p.name
        ));
    }
    let lower: Vec<Seg> = upper.iter().rev().map(|s| map_seg(s, mirror).reversed()).collect();
    let mut groove = lower;
    groove.push(bottom);
    groove.extend(upper);
    let mut out = Vec::with_capacity(teeth as usize * (groove.len() + 1));
    for k in 0..teeth {
        let a = k as f64 * step;
        out.extend(groove.iter().map(|s| map_seg(s, |q| rotate2(q, a))));
        out.push(Seg::Arc { a: rotate2(top, a), m: polar(ro, a + step / 2.0), b: rotate2(mirror(top), a + step) });
    }
    Ok(out)
}

/// The two pulleys of a belt drive.
struct Pair {
    d1: f64,
    d2: f64,
    /// Belt pitch for toothed belts.
    pitch: Option<f64>,
    teeth: (u32, u32),
    min_teeth: u32,
    /// Smallest centre distance before the pulleys (outside diameters) touch.
    min_center: f64,
}

fn belt_pair(a: &PulleySpec, b: &PulleySpec) -> Result<Pair, String> {
    let ka = pulley_kind(a).map_err(|e| format!("first pulley: {e}"))?;
    let kb = pulley_kind(b).map_err(|e| format!("second pulley: {e}"))?;
    pulley_outline(a).map_err(|e| format!("first pulley: {e}"))?;
    pulley_outline(b).map_err(|e| format!("second pulley: {e}"))?;
    let (pitch, min_teeth) = match (&ka, &kb) {
        (Kind::Flat(_), Kind::Flat(_)) => (None, 0),
        (Kind::Toothed(pa), Kind::Toothed(pb)) => {
            if pa.name != pb.name {
                return Err(format!(
                    "the pulleys have different belt profiles ({} and {}); one belt cannot run on both",
                    pa.name, pb.name
                ));
            }
            (Some(pa.pitch), pa.min_teeth)
        }
        _ => return Err("a flat pulley and a toothed pulley cannot share a belt".into()),
    };
    Ok(Pair {
        d1: pitch_diameter(a),
        d2: pitch_diameter(b),
        pitch,
        teeth: (a.teeth, b.teeth),
        min_teeth,
        min_center: 0.5 * (outside_diameter(a) + outside_diameter(b)),
    })
}

fn check_distance(pair: &Pair, c: f64) -> Result<(), String> {
    if !c.is_finite() || c <= pair.min_center {
        return Err(format!(
            "a centre distance of {c} mm is too small: the pulleys touch below {:.3} mm",
            pair.min_center
        ));
    }
    Ok(())
}

/// Exact open-belt pitch length for pitch diameters `d1`, `d2` at centre distance `c`.
fn open_belt_length(d1: f64, d2: f64, c: f64) -> f64 {
    let (big, small) = if d1 >= d2 { (d1, d2) } else { (d2, d1) };
    let phi = ((big - small) / (2.0 * c)).clamp(-1.0, 1.0).asin();
    2.0 * c * phi.cos() + PI * (big + small) / 2.0 + phi * (big - small)
}

/// Centre distance for a belt of pitch length `len` (bisection; the length grows
/// with the distance). `None` when the belt cannot go round the pulleys at all.
fn solve_center(d1: f64, d2: f64, len: f64) -> Option<f64> {
    let mut lo = (d1 - d2).abs() / 2.0;
    if open_belt_length(d1, d2, lo.max(1e-12)) >= len {
        return None;
    }
    let mut hi = len.max(lo * 2.0 + 1.0);
    while open_belt_length(d1, d2, hi) < len {
        hi *= 2.0;
    }
    for _ in 0..200 {
        let mid = 0.5 * (lo + hi);
        if open_belt_length(d1, d2, mid) < len {
            lo = mid;
        } else {
            hi = mid;
        }
        if hi - lo < 1e-12 * hi {
            break;
        }
    }
    Some(0.5 * (lo + hi))
}

fn finish_belt(pair: &Pair, c: f64, length: f64, teeth: Option<u32>, mut warnings: Vec<String>) -> Belt {
    let (r1, r2) = (pair.d1 / 2.0, pair.d2 / 2.0);
    // Angle of the upper tangent points' normal (the same on both pulleys).
    let th = ((r1 - r2) / c).clamp(-1.0, 1.0).acos();
    let wrap1 = 2.0 * PI - 2.0 * th;
    let wrap2 = 2.0 * th;
    let (wrap_small, z_small) = if r1 <= r2 { (wrap1, pair.teeth.0) } else { (wrap2, pair.teeth.1) };
    let wrap_deg = wrap_small.to_degrees();
    let in_mesh = if pair.pitch.is_some() { z_small as f64 * wrap_small / (2.0 * PI) } else { 0.0 };
    if pair.pitch.is_some() {
        if in_mesh < 6.0 {
            warnings.push(format!(
                "only {in_mesh:.1} teeth in mesh on the smaller pulley (6 or more is recommended); \
                 the belt may skip under load"
            ));
        }
        for (which, z) in [("first", pair.teeth.0), ("second", pair.teeth.1)] {
            if z < pair.min_teeth {
                warnings.push(format!(
                    "the {which} pulley has {z} teeth, fewer than the about {} this belt is made to bend round; \
                     it will wear quickly",
                    pair.min_teeth
                ));
            }
        }
    }
    if wrap_deg < 120.0 {
        warnings.push(format!(
            "the belt wraps only {wrap_deg:.0}° round the smaller pulley (120° or more is recommended); \
             increase the centre distance or add an idler"
        ));
    }
    let mut path = Vec::new();
    arc_points(&mut path, [c, 0.0], r2, -th, th);
    arc_points(&mut path, [0.0, 0.0], r1, th, 2.0 * PI - th);
    Belt {
        length,
        teeth,
        center_distance: c,
        wrap_small: wrap_deg,
        ratio: pair.d1 / pair.d2,
        teeth_in_mesh_small: in_mesh,
        path,
        warnings,
    }
}

/// Appends points on a circle from angle `a0` to `a1` (counter-clockwise, both included).
fn arc_points(out: &mut Vec<P2>, c: P2, r: f64, a0: f64, a1: f64) {
    let n = (((a1 - a0) / BELT_ARC_STEP_DEG.to_radians()).ceil() as usize).max(4);
    for i in 0..=n {
        let a = a0 + (a1 - a0) * i as f64 / n as f64;
        out.push(add2(c, polar(r, a)));
    }
}

// ===========================================================================
// Small helpers
// ===========================================================================

fn inv(a: f64) -> f64 {
    a.tan() - a
}

/// Roll parameter (tan of the pressure angle) of the involute point at radius `rho`.
fn roll(rb: f64, rho: f64) -> f64 {
    ((rho / rb).powi(2) - 1.0).max(0.0).sqrt()
}

fn same_tooth_system(m1: f64, m2: f64, pa1: f64, pa2: f64) -> Result<(), String> {
    if (m1 - m2).abs() > 1e-9 * m1.abs().max(m2.abs()) {
        return Err(format!("the modules differ ({m1} mm and {m2} mm); meshing teeth need the same module"));
    }
    if (pa1 - pa2).abs() > 1e-9 {
        return Err(format!(
            "the pressure angles differ ({pa1}° and {pa2}°); meshing teeth need the same pressure angle"
        ));
    }
    Ok(())
}

fn add2(a: P2, b: P2) -> P2 {
    [a[0] + b[0], a[1] + b[1]]
}

fn sub2(a: P2, b: P2) -> P2 {
    [a[0] - b[0], a[1] - b[1]]
}

fn scale2(a: P2, k: f64) -> P2 {
    [a[0] * k, a[1] * k]
}

fn norm2(a: P2) -> f64 {
    a[0].hypot(a[1])
}

fn angle2(a: P2) -> f64 {
    a[1].atan2(a[0])
}

fn polar(r: f64, ang: f64) -> P2 {
    let (s, c) = ang.sin_cos();
    [r * c, r * s]
}

fn rotate2(p: P2, ang: f64) -> P2 {
    let (s, c) = ang.sin_cos();
    [c * p[0] - s * p[1], s * p[0] + c * p[1]]
}

fn mirror(p: P2) -> P2 {
    [p[0], -p[1]]
}

fn add3(a: P3, b: P3) -> P3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub3(a: P3, b: P3) -> P3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scale3(a: P3, k: f64) -> P3 {
    [a[0] * k, a[1] * k, a[2] * k]
}

fn dot3(a: P3, b: P3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn normalize3(a: P3) -> P3 {
    scale3(a, 1.0 / dot3(a, a).sqrt())
}

/// Where a circle about the origin (radius `ra`) meets a circle about `c` (radius
/// `rc`): the meeting point with the larger Y.
fn circle_meet(ra: f64, c: P2, rc: f64) -> Option<P2> {
    let d = norm2(c);
    let a = (ra * ra - rc * rc + d * d) / (2.0 * d);
    let h2 = ra * ra - a * a;
    if h2 <= 0.0 {
        return None;
    }
    let h = h2.sqrt();
    let u = scale2(c, 1.0 / d);
    let base = scale2(u, a);
    let p = add2(base, [-u[1] * h, u[0] * h]);
    let q = add2(base, [u[1] * h, -u[0] * h]);
    Some(if p[1] >= q[1] { p } else { q })
}

/// The shorter arc from `from` to `to` about `centre`.
fn short_arc(centre: P2, from: P2, to: P2) -> Seg {
    let a0 = angle2(sub2(from, centre));
    let a1 = angle2(sub2(to, centre));
    let mut d = a1 - a0;
    while d > PI {
        d -= 2.0 * PI;
    }
    while d <= -PI {
        d += 2.0 * PI;
    }
    let r = 0.5 * (norm2(sub2(from, centre)) + norm2(sub2(to, centre)));
    Seg::Arc { a: from, m: add2(centre, polar(r, a0 + d / 2.0)), b: to }
}

fn map_seg(s: &Seg, f: impl Fn(P2) -> P2) -> Seg {
    match s {
        Seg::Line { a, b } => Seg::Line { a: f(*a), b: f(*b) },
        Seg::Arc { a, m, b } => Seg::Arc { a: f(*a), m: f(*m), b: f(*b) },
        Seg::Spline { pts } => Seg::Spline { pts: pts.iter().map(|p| f(*p)).collect() },
    }
}

/// A full counter-clockwise circle about the origin, as two half arcs.
fn circle(r: f64) -> Vec<Seg> {
    vec![Seg::Arc { a: [r, 0.0], m: [0.0, r], b: [-r, 0.0] }, Seg::Arc { a: [-r, 0.0], m: [0.0, -r], b: [r, 0.0] }]
}

fn reverse_loop(segs: &[Seg]) -> Vec<Seg> {
    segs.iter().rev().map(Seg::reversed).collect()
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() <= tol
    }

    fn assert_close(a: f64, b: f64, tol: f64, what: &str) {
        assert!(close(a, b, tol), "{what}: got {a}, expected {b} (tol {tol})");
    }

    fn signed_area(pts: &[P2]) -> f64 {
        let n = pts.len();
        (0..n)
            .map(|i| {
                let (p, q) = (pts[i], pts[(i + 1) % n]);
                p[0] * q[1] - q[0] * p[1]
            })
            .sum::<f64>()
            / 2.0
    }

    fn cross(o: P2, a: P2, b: P2) -> f64 {
        (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
    }

    fn segments_cross(p1: P2, p2: P2, q1: P2, q2: P2) -> bool {
        let d1 = cross(q1, q2, p1);
        let d2 = cross(q1, q2, p2);
        let d3 = cross(p1, p2, q1);
        let d4 = cross(p1, p2, q2);
        ((d1 > 0.0 && d2 < 0.0) || (d1 < 0.0 && d2 > 0.0)) && ((d3 > 0.0 && d4 < 0.0) || (d3 < 0.0 && d4 > 0.0))
    }

    /// True when a closed polygon has two non-neighbouring edges that cross
    /// (only edges whose bounding boxes overlap are tested).
    fn self_intersects(pts: &[P2]) -> bool {
        let n = pts.len();
        for i in 0..n {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            for j in i + 2..n {
                if i == 0 && j == n - 1 {
                    continue;
                }
                let (c, d) = (pts[j], pts[(j + 1) % n]);
                if a[0].max(b[0]) < c[0].min(d[0])
                    || c[0].max(d[0]) < a[0].min(b[0])
                    || a[1].max(b[1]) < c[1].min(d[1])
                    || c[1].max(d[1]) < a[1].min(b[1])
                {
                    continue;
                }
                if segments_cross(a, b, c, d) {
                    return true;
                }
            }
        }
        false
    }

    /// Samples a closed loop of segments into a polygon (end points not repeated).
    fn sample(segs: &[Seg]) -> Vec<P2> {
        let mut out = Vec::new();
        for s in segs {
            match s {
                Seg::Line { a, b } => out.extend((0..4).map(|i| add2(*a, scale2(sub2(*b, *a), i as f64 / 4.0)))),
                Seg::Spline { pts } => out.extend(&pts[..pts.len() - 1]),
                Seg::Arc { a, m, b } => {
                    // Circumcentre, then walk from a through m to b.
                    let d = 2.0 * (a[0] * (m[1] - b[1]) + m[0] * (b[1] - a[1]) + b[0] * (a[1] - m[1]));
                    let sq = |p: &P2| p[0] * p[0] + p[1] * p[1];
                    let cx = (sq(a) * (m[1] - b[1]) + sq(m) * (b[1] - a[1]) + sq(b) * (a[1] - m[1])) / d;
                    let cy = (sq(a) * (b[0] - m[0]) + sq(m) * (a[0] - b[0]) + sq(b) * (m[0] - a[0])) / d;
                    let c = [cx, cy];
                    let r = norm2(sub2(*a, c));
                    let a0 = angle2(sub2(*a, c));
                    let am = (angle2(sub2(*m, c)) - a0).rem_euclid(2.0 * PI);
                    let ab = (angle2(sub2(*b, c)) - a0).rem_euclid(2.0 * PI);
                    let sweep = if am < ab { ab } else { ab - 2.0 * PI };
                    for i in 0..8 {
                        out.push(add2(c, polar(r, a0 + sweep * i as f64 / 8.0)));
                    }
                }
            }
        }
        out
    }

    fn assert_closed(segs: &[Seg]) {
        for i in 0..segs.len() {
            let e = segs[i].end();
            let s = segs[(i + 1) % segs.len()].start();
            assert!(norm2(sub2(e, s)) < 1e-9, "gap between segment {i} and the next: {e:?} vs {s:?}");
        }
    }

    // ---------------------------------------------------------------- bevel

    fn pair_20_40() -> (BevelSpec, BevelSpec) {
        let a = BevelSpec { module: 2.0, teeth: 20, mate_teeth: 40, ..BevelSpec::default() };
        let b = BevelSpec { module: 2.0, teeth: 40, mate_teeth: 20, ..BevelSpec::default() };
        (a, b)
    }

    #[test]
    fn bevel_pitch_angles_and_cone_distance() {
        let (a, b) = pair_20_40();
        let ga = bevel(&a).unwrap();
        let gb = bevel(&b).unwrap();
        assert_close(ga.pitch_angle, 26.565051, 1e-5, "pinion pitch angle");
        assert_close(gb.pitch_angle, 63.434949, 1e-5, "gear pitch angle");
        // R = m/2 * sqrt(z1^2 + z2^2) for a 90° pair.
        let r = 1.0 * (20f64.powi(2) + 40f64.powi(2)).sqrt();
        assert_close(ga.outer_cone_distance, r, 1e-9, "cone distance");
        assert_close(gb.outer_cone_distance, r, 1e-9, "cone distance (gear)");
        assert_close(ga.pitch_diameter, 40.0, 1e-12, "pitch diameter");
        assert_close(ga.outside_diameter, 40.0 + 4.0 * 26.565051f64.to_radians().cos(), 1e-5, "outside diameter");
        assert_close(ga.face_width, (r / 3.0).min(20.0), 1e-12, "default face width");
        assert_close(ga.virtual_teeth, 20.0 / 26.565051f64.to_radians().cos(), 1e-4, "virtual teeth");
        assert!(ga.warnings.is_empty(), "{:?}", ga.warnings);
    }

    #[test]
    fn bevel_sections_are_closed_ordered_and_on_the_cones() {
        let (a, b) = pair_20_40();
        for spec in [a, b] {
            let g = bevel(&spec).unwrap();
            assert!(g.sections.len() >= 3);
            let n = g.sections[0].len();
            let tan_face = g.face_angle.to_radians().tan();
            let tan_root = g.root_angle.to_radians().tan();
            // The face angle must also follow from the crown and apex height.
            assert_close(tan_face, (g.outside_diameter / 2.0) / g.apex_height, 1e-9, "face cone through crown");
            let mut last_max = f64::INFINITY;
            let mut last_z = -1.0;
            for s in &g.sections {
                assert_eq!(s.len(), n, "sections must have matching point counts");
                let z = s[0][2];
                assert!(s.iter().all(|p| close(p[2], z, 1e-12)), "a section must be planar, square to Z");
                assert!(z > last_z, "sections go from the heel up towards the apex");
                last_z = z;
                let flat: Vec<P2> = s.iter().map(|p| [p[0], p[1]]).collect();
                assert!(signed_area(&flat) > 0.0, "sections run counter-clockwise");
                assert!(!self_intersects(&flat), "section at z = {z} intersects itself");
                let radii: Vec<f64> = flat.iter().map(|p| norm2(*p)).collect();
                let rmax = radii.iter().cloned().fold(0.0, f64::max);
                let rmin = radii.iter().cloned().fold(f64::INFINITY, f64::min);
                let h = g.apex_height - z;
                assert_close(rmax, h * tan_face, 1e-9, "tips on the face cone");
                assert_close(rmin, h * tan_root, 1e-9, "roots on the root cone");
                assert!(rmax < last_max, "sections shrink from heel to toe");
                last_max = rmax;
            }
            // Heel at z = 0 with the crown on it; toe one face width in along the cone.
            assert_close(g.sections[0][0][2], 0.0, 1e-12, "heel plane");
            let heel_max = g.sections[0].iter().map(|p| p[0].hypot(p[1])).fold(0.0, f64::max);
            assert_close(heel_max, g.outside_diameter / 2.0, 1e-9, "crown on the heel");
            let toe = g.sections.last().unwrap();
            let s_toe = (g.outer_cone_distance - g.face_width) / g.outer_cone_distance;
            assert_close(toe[0][2], g.apex_height * (1.0 - s_toe), 1e-9, "toe height");
            // Matching points lie on lines through the apex.
            for i in (0..n).step_by(7) {
                let (p, q) = (g.sections[0][i], toe[i]);
                let apex = [0.0, 0.0, g.apex_height];
                let u = sub3(p, apex);
                let v = sub3(q, apex);
                let c = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
                assert!(dot3(c, c).sqrt() < 1e-9 * dot3(u, u), "point {i} not on a line through the apex");
            }
            // One tooth centred on +X: the outermost points nearest +X are symmetric.
            let tips: Vec<&P3> =
                g.sections[0].iter().filter(|p| close(p[0].hypot(p[1]), heel_max, 1e-9) && p[0] > 0.0).collect();
            let ymin = tips.iter().map(|p| p[1].abs()).fold(f64::INFINITY, f64::min);
            assert!(ymin < 1e-9, "a tooth tip is centred on +X");
        }
    }

    #[test]
    fn bevel_mesh_ratio_frames_and_mismatch() {
        let (a, b) = pair_20_40();
        let m = bevel_mesh(&a, &b).unwrap();
        assert_close(m.ratio, 0.5, 1e-12, "ratio");
        assert_close(m.phase, 4.5, 1e-12, "phase");
        assert!(m.contact_ratio > 1.4 && m.contact_ratio < 2.0, "contact ratio {}", m.contact_ratio);
        assert!(m.warnings.is_empty(), "{:?}", m.warnings);
        let ga = bevel(&a).unwrap();
        let gb = bevel(&b).unwrap();
        assert_close(m.apex_distance_driver, ga.apex_height, 1e-12, "apex distance driver");
        assert_close(m.apex_distance_driven, gb.apex_height, 1e-12, "apex distance driven");
        // The driven apex lands on the driver's apex.
        let apex2 = add3(m.driven_origin, scale3(m.driven_z, m.apex_distance_driven));
        for (x, y) in apex2.iter().zip([0.0, 0.0, m.apex_distance_driver]) {
            assert_close(*x, y, 1e-9, "common apex");
        }
        // The heel pitch points meet where the cones touch.
        let d1 = ga.pitch_angle.to_radians();
        let d2 = gb.pitch_angle.to_radians();
        let p1 = [20.0, 0.0, -2.0 * d1.sin()];
        let p2 = add3(add3(m.driven_origin, scale3(m.driven_x, 40.0)), scale3(m.driven_z, -2.0 * d2.sin()));
        for k in 0..3 {
            assert_close(p1[k], p2[k], 1e-9, "heel pitch point");
        }
        // Mismatches.
        let wrong_teeth = BevelSpec { teeth: 41, ..b.clone() };
        assert!(bevel_mesh(&a, &wrong_teeth).unwrap_err().contains("mates"));
        let wrong_module = BevelSpec { module: 2.5, ..b.clone() };
        assert!(bevel_mesh(&a, &wrong_module).unwrap_err().contains("module"));
        let wrong_pa = BevelSpec { pressure_angle: 14.5, ..b.clone() };
        assert!(bevel_mesh(&a, &wrong_pa).unwrap_err().contains("pressure"));
        let wrong_shaft = BevelSpec { shaft_angle: 80.0, ..b.clone() };
        assert!(bevel_mesh(&a, &wrong_shaft).unwrap_err().contains("shaft"));
    }

    /// Puts the driven gear where [`bevel_mesh`] says, turns the pair through a tooth
    /// pitch, and measures how deep the driven gear's surface points get into the
    /// driver's body. The worst penetration over the turn is returned (mm, 0 = none).
    fn bevel_penetration(a: &BevelSpec, b: &BevelSpec, use_phase: bool) -> (f64, f64) {
        let (ga, gb) = (bevel(a).unwrap(), bevel(b).unwrap());
        let m = bevel_mesh(a, b).unwrap();
        let y2 = [
            m.driven_z[1] * m.driven_x[2] - m.driven_z[2] * m.driven_x[1],
            m.driven_z[2] * m.driven_x[0] - m.driven_z[0] * m.driven_x[2],
            m.driven_z[0] * m.driven_x[1] - m.driven_z[1] * m.driven_x[0],
        ];
        let heel: Vec<P2> = ga.sections[0].iter().map(|p| [p[0], p[1]]).collect();
        let h1 = ga.apex_height;
        let z_toe = ga.sections.last().unwrap()[0][2];
        // Driven surface points: every section point plus points along each ruling.
        let mut pts = Vec::new();
        let (s0, s2) = (&gb.sections[0], gb.sections.last().unwrap());
        for (p, q) in s0.iter().zip(s2.iter()) {
            for f in [0.0, 0.25, 0.5, 0.75, 1.0] {
                pts.push(add3(*p, scale3(sub3(*q, *p), f)));
            }
        }
        let mut worst: f64 = 0.0;
        let mut gap = f64::INFINITY;
        let steps = 24;
        for i in 0..steps {
            let t = (360.0 / a.teeth as f64) * i as f64 / steps as f64;
            let phase = if use_phase { m.phase } else { 0.0 };
            let a2 = (phase - m.ratio * t).to_radians();
            let a1 = -t.to_radians();
            for p in &pts {
                let (s, c) = a2.sin_cos();
                let lx = c * p[0] - s * p[1];
                let ly = s * p[0] + c * p[1];
                let w =
                    add3(add3(add3(m.driven_origin, scale3(m.driven_x, lx)), scale3(y2, ly)), scale3(m.driven_z, p[2]));
                if w[2] < 0.0 || w[2] > z_toe {
                    continue;
                }
                // Into the driver's frame, then from its apex onto its heel plane.
                let q = rotate2([w[0], w[1]], a1);
                let k = h1 / (h1 - w[2]);
                let q = scale2(q, k);
                if norm2(q) > ga.outside_diameter / 2.0 {
                    continue;
                }
                let n = heel.len();
                let mut inside = false;
                let mut dist = f64::INFINITY;
                for j in 0..n {
                    let (u, v) = (heel[j], heel[(j + 1) % n]);
                    if (u[1] > q[1]) != (v[1] > q[1]) && q[0] < u[0] + (q[1] - u[1]) * (v[0] - u[0]) / (v[1] - u[1]) {
                        inside = !inside;
                    }
                    let e = sub2(v, u);
                    let f = (dot2(sub2(q, u), e) / dot2(e, e)).clamp(0.0, 1.0);
                    dist = dist.min(norm2(sub2(q, add2(u, scale2(e, f)))));
                }
                if inside {
                    worst = worst.max(dist / k);
                } else {
                    gap = gap.min(dist / k);
                }
            }
        }
        (worst, gap)
    }

    fn dot2(a: P2, b: P2) -> f64 {
        a[0] * b[0] + a[1] * b[1]
    }

    #[test]
    fn bevel_pairs_turn_without_jamming() {
        for (z1, z2, sigma, module) in
            [(20, 40, 90.0, 2.0), (16, 16, 90.0, 1.5), (15, 30, 60.0, 1.0), (24, 18, 110.0, 1.0)]
        {
            let a = BevelSpec { module, teeth: z1, mate_teeth: z2, shaft_angle: sigma, ..BevelSpec::default() };
            let b = BevelSpec { module, teeth: z2, mate_teeth: z1, shaft_angle: sigma, ..BevelSpec::default() };
            let (pen, gap) = bevel_penetration(&a, &b, true);
            assert!(pen < 0.02 * module, "{z1}:{z2} at {sigma}°: teeth cut {pen:.4} mm into each other");
            // The flanks do come close (they are in mesh, not just apart) ...
            assert!(gap < 0.1 * module, "{z1}:{z2} at {sigma}°: closest approach {gap:.4} mm");
            // ... and the check does see a clash when the phase is left out.
            let (clash, _) = bevel_penetration(&a, &b, false);
            assert!(clash > 0.3 * module, "{z1}:{z2} at {sigma}°: no clash seen without the phase ({clash:.4})");
            println!("{z1}:{z2} at {sigma}°: penetration {pen:.4}, closest {gap:.4}, unphased clash {clash:.3} mm");
        }
    }

    #[test]
    fn bevel_other_shaft_angles_and_errors() {
        let a = BevelSpec { teeth: 15, mate_teeth: 30, shaft_angle: 60.0, ..BevelSpec::default() };
        let b = BevelSpec { teeth: 30, mate_teeth: 15, shaft_angle: 60.0, ..BevelSpec::default() };
        let (ga, gb) = (bevel(&a).unwrap(), bevel(&b).unwrap());
        assert_close(ga.pitch_angle + gb.pitch_angle, 60.0, 1e-9, "pitch angles add up to the shaft angle");
        assert_close(ga.outer_cone_distance, gb.outer_cone_distance, 1e-9, "shared cone distance");
        let m = bevel_mesh(&a, &b).unwrap();
        assert_close(dot3(m.driven_z, [0.0, 0.0, 1.0]), 60f64.to_radians().cos(), 1e-12, "axis angle");
        // Crown gear and an over-wide face are refused.
        assert!(bevel(&BevelSpec { teeth: 20, mate_teeth: 20, shaft_angle: 170.0, ..BevelSpec::default() }).is_err());
        assert!(bevel(&BevelSpec { face_width: 100.0, ..BevelSpec::default() }).is_err());
        // Few virtual teeth warn about undercut.
        let small = bevel(&BevelSpec { teeth: 8, mate_teeth: 40, ..BevelSpec::default() }).unwrap();
        assert!(small.warnings.iter().any(|w| w.contains("undercut")));
        // A bevel spec round-trips through JSON with defaults filled in.
        let s: BevelSpec = serde_json::from_str(r#"{"teeth": 12}"#).unwrap();
        assert_eq!(s.shaft_angle, 90.0);
        assert_eq!(s.mate_teeth, 20);
    }

    // ---------------------------------------------------------------- worm

    fn worm_15() -> WormSpec {
        WormSpec { module: 1.5, starts: 1, diameter_factor: 10.0, ..WormSpec::default() }
    }

    #[test]
    fn worm_sizes_and_mesh() {
        let w = worm(&worm_15()).unwrap();
        assert_close(w.pitch_diameter, 15.0, 1e-12, "pitch diameter");
        assert_close(w.outside_diameter, 18.0, 1e-12, "outside diameter");
        assert_close(w.root_diameter, 15.0 - 3.75, 1e-12, "root diameter");
        assert_close(w.lead, PI * 1.5, 1e-12, "lead");
        assert_close(w.lead_angle, 0.1f64.atan().to_degrees(), 1e-12, "lead angle");
        assert_close(w.length, 37.5, 1e-12, "default length");
        let m = worm_mesh(&worm_15(), 30).unwrap();
        assert_close(m.center_distance, 1.5 * (10.0 + 30.0) / 2.0, 1e-12, "centre distance");
        assert_close(m.ratio, 1.0 / 30.0, 1e-12, "ratio");
        assert!(m.self_locking, "single start q = 10 locks");
        assert!(m.efficiency_estimate > 0.5 && m.efficiency_estimate < 0.8, "{}", m.efficiency_estimate);
        assert!(m.warnings.is_empty(), "{:?}", m.warnings);
        // The wheel sits in a thread gap: a gap centre faces +X at its height.
        let g = worm(&worm_15()).unwrap();
        let gap = (m.wheel_center[2] - g.thread_start_z) / g.axial_pitch;
        assert_close(gap - gap.floor(), 0.5, 1e-9, "wheel centre on a gap");
        let fast = WormSpec { module: 1.5, starts: 4, diameter_factor: 8.0, ..WormSpec::default() };
        let mf = worm_mesh(&fast, 40).unwrap();
        assert!(!mf.self_locking, "4-start q = 8 does not lock");
        assert!(mf.efficiency_estimate > m.efficiency_estimate);
        assert_close(mf.lead_angle, 0.5f64.atan().to_degrees(), 1e-12, "4-start lead angle");
    }

    #[test]
    fn worm_section_and_helix() {
        for right in [true, false] {
            let spec = WormSpec { right_hand: right, ..worm_15() };
            let w = worm(&spec).unwrap();
            let s = &w.thread_section;
            assert!(s.len() >= 4);
            assert!(signed_area(s) > 0.0, "section counter-clockwise");
            assert!(!self_intersects(s));
            let rmax = s.iter().map(|p| p[0]).fold(0.0, f64::max);
            let rmin = s.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
            assert_close(rmax, w.outside_diameter / 2.0, 1e-12, "thread tip");
            assert!(rmin < w.core_diameter / 2.0, "thread section overlaps the core");
            let zmin = s.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
            let zmax = s.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
            assert!(zmin >= -1e-12 && zmax < w.axial_pitch, "section spans less than one pitch");
            // The section is centred on the helix start.
            assert_close(0.5 * (zmin + zmax), w.helix[0][2], 1e-12, "section centred on the helix start");
            assert_close(w.helix[0][0], w.pitch_diameter / 2.0, 1e-12, "helix start on +X");
            assert_close(w.helix[0][1], 0.0, 1e-12, "helix start on +X");
            // Every helix point is on the pitch cylinder; 24 points per turn advance one lead.
            for p in &w.helix {
                assert_close(p[0].hypot(p[1]), w.pitch_diameter / 2.0, 1e-9, "helix radius");
            }
            let span = w.thread_end_z - w.thread_start_z;
            let turns = span / w.lead;
            let n = w.helix.len() - 1;
            assert_eq!(n, (turns * 24.0).ceil() as usize);
            let dz = w.helix[1][2] - w.helix[0][2];
            assert_close(dz * n as f64, span, 1e-9, "helix height");
            let dang = angle2([w.helix[1][0], w.helix[1][1]]);
            assert_close(dz / dang.abs() * 2.0 * PI, w.lead, 1e-9, "helix pitch = lead");
            assert_eq!(dang > 0.0, right, "right hand turns counter-clockwise going up");
            let len: f64 = w.helix.windows(2).map(|p| dot3(sub3(p[1], p[0]), sub3(p[1], p[0])).sqrt()).sum();
            let ideal = turns * (PI * w.pitch_diameter).hypot(w.lead);
            assert!(len < ideal && len > ideal * 0.995, "helix length {len} vs {ideal}");
            assert!(w.thread_start_z >= 0.0 && w.thread_end_z <= w.length);
        }
    }

    #[test]
    fn worm_wheel_matches_the_worm() {
        let spec = worm_15();
        let wheel = worm_wheel(&spec, 30, 12.0).unwrap();
        let gamma = 0.1f64.atan();
        assert_close(wheel.module, 1.5 * gamma.cos(), 1e-12, "normal module");
        assert_close(wheel.helix_angle, gamma.to_degrees(), 1e-12, "helix = lead angle, right hand");
        assert_close(gear::pitch_diameter(&wheel), 45.0, 1e-9, "wheel pitch diameter = m z");
        let m = worm_mesh(&spec, 30).unwrap();
        let w = worm(&spec).unwrap();
        assert_close(
            (gear::pitch_diameter(&wheel) + w.pitch_diameter) / 2.0,
            m.center_distance,
            1e-9,
            "centre distance",
        );
        // Radial depths match the worm: wheel addendum = 1 axial module.
        assert_close((gear::outside_diameter(&wheel) - 45.0) / 2.0, 1.5, 1e-9, "wheel addendum");
        // The wheel's transverse pressure angle is the worm's axial one.
        let alpha_t = (wheel.pressure_angle.to_radians().tan() / gamma.cos()).atan().to_degrees();
        assert_close(alpha_t, w.axial_pressure_angle, 1e-9, "pressure angles");
        let left = worm_wheel(&WormSpec { right_hand: false, ..spec.clone() }, 30, 12.0).unwrap();
        assert!(left.helix_angle < 0.0);
        assert!(gear::gear_outline(&wheel).is_ok());
        assert!(worm_wheel(&spec, 30, 30.0).is_err(), "too wide");
        assert!(worm_wheel(&spec, 30, 0.0).is_err());
    }

    #[test]
    fn worm_axial_section_is_the_rack_the_wheel_runs_on() {
        // In the wheel's mid-plane the worm's axial section is a rack; gear.rs's own
        // rack simulation must find the wheel runs on it cleanly.
        for (starts, q, z2) in [(1, 10.0, 30), (2, 10.0, 40), (4, 8.0, 40)] {
            let spec = WormSpec { starts, diameter_factor: q, ..worm_15() };
            let w = worm(&spec).unwrap();
            let wheel = worm_wheel(&spec, z2, 12.0).unwrap();
            let rack = gear::RackSpec {
                module: wheel.module,
                teeth: 10,
                pressure_angle: wheel.pressure_angle,
                helix_angle: -wheel.helix_angle,
                backlash: spec.backlash,
                addendum: wheel.addendum,
                dedendum: wheel.dedendum,
                height: 0.0,
            };
            let m = gear::mesh_rack(&wheel, &rack).unwrap();
            assert!(m.warnings.is_empty(), "{starts}-start q {q}: {:?}", m.warnings);
            assert_close(m.center_distance, 1.5 * z2 as f64 / 2.0, 1e-9, "wheel centre to worm pitch line");
            // That rack's tooth is exactly the worm's thread section.
            let s = &w.thread_section;
            let alpha_x = w.axial_pressure_angle.to_radians();
            let thick = PI * 1.5 / 2.0 - spec.backlash;
            assert_close(s[3][1] - s[2][1], thick - 2.0 * 1.5 * alpha_x.tan(), 1e-9, "tip width");
            assert_close(s[4][1] - s[1][1], thick + 2.0 * 1.875 * alpha_x.tan(), 1e-9, "root width");
        }
    }

    #[test]
    fn worm_rings_match_the_section() {
        let spec = WormSpec { starts: 2, ..worm_15() };
        let w = worm(&spec).unwrap();
        let rings = worm_rings(&spec).unwrap();
        assert!(rings.len() > 10);
        assert_close(rings[0][0][2], 0.0, 1e-12, "first ring");
        assert_close(rings.last().unwrap()[0][2], w.length, 1e-9, "last ring");
        let ra = w.outside_diameter / 2.0;
        let rf = w.root_diameter / 2.0;
        for r in &rings {
            assert_eq!(r.len(), RING_POINTS);
            for p in r {
                let rho = p[0].hypot(p[1]);
                assert!(rho <= ra + 1e-9 && rho >= rf - 1e-9);
            }
        }
        // At the helix start height the thread tip faces +X and the -X side
        // (half a lead round, a whole number of pitches for 2 starts) too.
        let mid = rings.iter().min_by(|a, b| (a[0][2] - 18.0).abs().total_cmp(&(b[0][2] - 18.0).abs())).unwrap();
        let max = mid.iter().map(|p| p[0].hypot(p[1])).fold(0.0, f64::max);
        assert_close(max, ra, 1e-9, "the thread reaches the tip in the middle");
    }

    // ---------------------------------------------------------------- pulleys

    fn gt2(teeth: u32) -> PulleySpec {
        PulleySpec { teeth, ..PulleySpec::default() }
    }

    fn count_gaps(pts: &[P2], threshold: f64) -> usize {
        let n = pts.len();
        (0..n).filter(|&i| norm2(pts[i]) >= threshold && norm2(pts[(i + 1) % n]) < threshold).count()
    }

    #[test]
    fn gt2_sizes() {
        let p = gt2(20);
        assert_close(pitch_diameter(&p), 40.0 / PI, 1e-12, "pitch diameter");
        assert_close(pitch_diameter(&p), 12.732, 1e-3, "pitch diameter");
        assert_close(outside_diameter(&p), 40.0 / PI - 0.508, 1e-12, "outside diameter");
        assert!(flange_diameter(&p) > outside_diameter(&p) + 2.0);
        let flat = PulleySpec { profile: "flat".into(), diameter: 30.0, ..PulleySpec::default() };
        assert_close(pitch_diameter(&flat), 30.0, 1e-12, "flat");
        assert_eq!(pitch_diameter(&PulleySpec { profile: "nope".into(), ..PulleySpec::default() }), 0.0);
        let alias = PulleySpec { profile: "htd-5m".into(), teeth: 20, ..PulleySpec::default() };
        assert_close(pitch_diameter(&alias), 100.0 / PI, 1e-12, "HTD 5M alias");
    }

    #[test]
    fn pulley_outlines_are_closed_ccw_with_the_right_gaps() {
        for (profile, teeth) in [
            ("GT2", 12),
            ("GT2", 20),
            ("GT2", 60),
            ("GT2-3", 16),
            ("HTD3", 14),
            ("HTD5", 20),
            ("T2.5", 16),
            ("T5", 12),
            ("MXL", 18),
        ] {
            let spec = PulleySpec { profile: profile.into(), teeth, bore: 3.0, ..PulleySpec::default() };
            let loops = pulley_outline(&spec).unwrap_or_else(|e| panic!("{profile} {teeth}: {e}"));
            assert_eq!(loops.len(), 2);
            assert_closed(&loops[0]);
            assert_closed(&loops[1]);
            let outer = sample(&loops[0]);
            assert!(signed_area(&outer) > 0.0, "{profile}: outer loop CCW");
            assert!(signed_area(&sample(&loops[1])) < 0.0, "{profile}: bore CW");
            assert!(!self_intersects(&outer), "{profile} {teeth}: outline intersects itself");
            let ro = outside_diameter(&spec) / 2.0;
            let rmax = outer.iter().map(|p| norm2(*p)).fold(0.0, f64::max);
            assert_close(rmax, ro, 1e-9, "outside radius");
            let depth = match profile_by_name(profile) {
                Some(Kind::Toothed(p)) => p.groove.depth(),
                _ => unreachable!(),
            };
            let rmin = outer.iter().map(|p| norm2(*p)).fold(f64::INFINITY, f64::min);
            assert!(close(rmin, ro - depth, 0.02 * depth), "{profile}: groove depth {} vs {depth}", ro - rmin);
            assert_eq!(count_gaps(&outer, ro - depth / 2.0), teeth as usize, "{profile}: gap count");
            // A gap is centred on +X: the deepest point is there.
            let on_x = outer.iter().any(|p| p[1].abs() < 1e-12 && close(p[0], ro - depth, 1e-6));
            assert!(on_x, "{profile}: a groove bottom on +X");
        }
        // GT2 groove width at the outside circle is close to the published 1.49 mm.
        let loops = pulley_outline(&gt2(20)).unwrap();
        let Seg::Arc { b, .. } = loops[0][4].clone() else { panic!("expected the upper tip fillet") };
        assert!(close(2.0 * b[1], 1.48, 0.03), "GT2 groove width {}", 2.0 * b[1]);
        assert!(pulley_outline(&gt2(4)).is_err());
        assert!(pulley_outline(&PulleySpec { bore: 11.0, ..gt2(20) }).is_err());
        assert!(pulley_outline(&PulleySpec { profile: "XYZ".into(), ..gt2(20) }).is_err());
        let flat = pulley_outline(&PulleySpec { profile: "flat".into(), diameter: 20.0, ..gt2(20) }).unwrap();
        assert_eq!(flat.len(), 1);
    }

    fn path_length(path: &[P2]) -> f64 {
        let n = path.len();
        (0..n).map(|i| norm2(sub2(path[(i + 1) % n], path[i]))).sum()
    }

    #[test]
    fn belts_equal_pulleys() {
        let (a, b) = (gt2(20), gt2(20));
        let belt = belt_for_distance(&a, &b, 100.0).unwrap();
        assert_close(belt.length, 200.0 + PI * 40.0 / PI, 1e-9, "belt length");
        assert_close(belt.length, 240.0, 1e-9, "belt length");
        assert_eq!(belt.teeth, Some(120));
        assert!(belt.warnings.is_empty(), "{:?}", belt.warnings);
        assert_close(belt.wrap_small, 180.0, 1e-9, "wrap");
        assert_close(belt.ratio, 1.0, 1e-12, "ratio");
        assert_close(belt.teeth_in_mesh_small, 10.0, 1e-9, "teeth in mesh");
        let back = belt_for_teeth(&a, &b, 120).unwrap();
        assert_close(back.center_distance, 100.0, 1e-6, "round trip");
        assert_close(back.length, 240.0, 1e-12, "round trip length");
        let pl = path_length(&belt.path);
        assert!((pl - belt.length).abs() < 0.005 * belt.length, "path {pl} vs {}", belt.length);
        assert!(signed_area(&belt.path) > 0.0);
        // A length that is not whole teeth gets the nearest belt and its distance.
        let odd = belt_for_distance(&a, &b, 100.4).unwrap();
        assert_eq!(odd.teeth, Some(120));
        assert!(odd.warnings.iter().any(|w| w.contains("100.000")), "{:?}", odd.warnings);
        assert!(belt_for_distance(&a, &b, 5.0).is_err());
        assert!(belt_for_teeth(&a, &b, 10).is_err());
    }

    #[test]
    fn belts_unequal_pulleys() {
        let (a, b) = (gt2(20), gt2(60));
        let c = 80.0;
        let belt = belt_for_distance(&a, &b, c).unwrap();
        let (d, dd) = (40.0 / PI, 120.0 / PI);
        let phi = ((dd - d) / (2.0 * c)).asin();
        let expected = 2.0 * c * phi.cos() + PI * (d + dd) / 2.0 + phi * (dd - d);
        assert_close(belt.length, expected, 1e-9, "open belt length");
        // Classic approximation agrees closely too.
        let approx = 2.0 * c + PI * (d + dd) / 2.0 + (dd - d).powi(2) / (4.0 * c);
        assert!((approx - expected).abs() < 0.05);
        assert_close(belt.wrap_small, 180.0 - 2.0 * phi.to_degrees(), 1e-9, "wrap small");
        assert_close(belt.ratio, 1.0 / 3.0, 1e-12, "ratio: the small driver turns the big pulley slower");
        assert_close(belt.teeth_in_mesh_small, 20.0 * belt.wrap_small / 360.0, 1e-9, "in mesh");
        let pl = path_length(&belt.path);
        assert!((pl - belt.length).abs() < 0.005 * belt.length, "path {pl} vs {}", belt.length);
        // Path starts at the second pulley and is on both pitch circles.
        for p in &belt.path {
            let on1 = close(norm2(*p), d / 2.0, 1e-9);
            let on2 = close(norm2(sub2(*p, [c, 0.0])), dd / 2.0, 1e-9);
            assert!(on1 || on2);
        }
        // Reversed roles: small pulley second.
        let rev = belt_for_distance(&b, &a, c).unwrap();
        assert_close(rev.length, belt.length, 1e-9, "same length either way");
        assert_close(rev.wrap_small, belt.wrap_small, 1e-9, "same wrap either way");
        assert_close(rev.ratio, 3.0, 1e-12, "reverse ratio");
        // Round trip at a whole tooth count.
        let t = belt_for_teeth(&a, &b, 150).unwrap();
        let again = belt_for_distance(&a, &b, t.center_distance).unwrap();
        assert_close(again.length, 300.0, 1e-6, "round trip");
        assert_eq!(again.teeth, Some(150));
        assert!(again.warnings.is_empty(), "{:?}", again.warnings);
        // Close pulleys: small wrap and few teeth in mesh warn.
        let tight = belt_for_distance(&gt2(12), &gt2(80), 35.0).unwrap();
        assert!(tight.warnings.iter().any(|w| w.contains("wraps only")), "{:?}", tight.warnings);
        assert!(tight.warnings.iter().any(|w| w.contains("in mesh")), "{:?}", tight.warnings);
        let small = belt_for_distance(&gt2(10), &gt2(20), 60.0).unwrap();
        assert!(small.warnings.iter().any(|w| w.contains("fewer than")), "{:?}", small.warnings);
        // Mixed profiles are refused.
        let htd = PulleySpec { profile: "HTD5".into(), ..gt2(20) };
        assert!(belt_for_distance(&a, &htd, 100.0).is_err());
        let flat = PulleySpec { profile: "flat".into(), diameter: 20.0, ..gt2(20) };
        let fb = belt_for_distance(&flat, &flat, 50.0).unwrap();
        assert_eq!(fb.teeth, None);
        assert_close(fb.length, 100.0 + PI * 20.0, 1e-9, "flat belt");
        assert!(belt_for_teeth(&flat, &flat, 50).is_err());
    }
}
