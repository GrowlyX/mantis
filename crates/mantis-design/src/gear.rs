//! Parametric involute gears, ring gears and racks that genuinely mesh.
//!
//! Everything here works in the transverse plane: the cross-section the CAD
//! kernel extrudes (straight for spur gears, twisted for helical ones).
//! Lengths are millimetres. The public API takes and returns degrees; inside
//! the module everything is radians.
//!
//! # How a tooth is drawn
//!
//! Each flank is a true involute of the base circle, sampled densely and handed
//! to the kernel as an interpolating spline. The tip is an arc on the tip
//! circle. When the root circle lies inside the base circle the flank carries on
//! below the involute as a radial line. The flank meets the root circle through
//! a circular fillet that is tangent to both, and the root itself is an arc.
//! The two flanks of a tooth are exact mirror images about its centre line.
//!
//! A ring (internal) gear is the negative of an external gear: its tooth
//! spaces are drawn with the same construction as external teeth (fillets moved
//! to the outer corners, which are the ring's roots), so a pinion tooth fits a
//! ring space just as it would fit the space between two rack teeth.
//!
//! # Conventions
//!
//! * The gear is centred on the origin with one tooth centred on +X. For a
//!   ring gear that means one ring tooth (pointing inwards) is centred on +X.
//! * `helix_angle` > 0 is a right-hand helix. `module` is the normal module;
//!   the transverse module is `module / cos(helix)`.
//! * Profile shift `x` is in normal modules. For an external gear positive `x`
//!   moves the tooth profile away from the centre: bigger tip and root circles
//!   and thicker teeth. For a ring gear positive `x` also moves the profile away
//!   from the axis (the KHK convention): bigger tip and root circles and
//!   thinner ring teeth. An internal pair then meshes at
//!   `inv(a_w) = inv(a) + 2 tan(a) (x_ring - x_pinion) / (z_ring - z_pinion)`.
//! * Transverse tooth thickness at the reference pitch circle is
//!   `m_t * pi/2 + 2 x m_n tan(a_t) - backlash`, which is the same thing as
//!   `m_t (pi/2 + 2 x tan(a_n)) - backlash` (ISO 21771).
//! * Outer loops run counter-clockwise, holes clockwise.

use std::f64::consts::PI;

use serde::{Deserialize, Serialize};

type Pt = [f64; 2];

/// Points sampled along each involute flank (the spline passes through all of them).
const FLANK_POINTS: usize = 16;
/// Positions per driver tooth pitch tried by the interference simulation in [`mesh`].
const SIM_STEPS: usize = 64;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// One piece of a closed 2D outline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "lowercase")]
pub enum Seg {
    /// Straight line from `a` to `b`.
    Line { a: [f64; 2], b: [f64; 2] },
    /// Circular arc from `a` through the mid point `m` to `b`.
    Arc { a: [f64; 2], m: [f64; 2], b: [f64; 2] },
    /// Interpolating (open) B-spline through `pts`, from the first point to the last.
    Spline { pts: Vec<[f64; 2]> },
}

impl Seg {
    /// Where the segment starts.
    pub fn start(&self) -> [f64; 2] {
        match self {
            Seg::Line { a, .. } | Seg::Arc { a, .. } => *a,
            Seg::Spline { pts } => pts.first().copied().unwrap_or_default(),
        }
    }

    /// Where the segment ends.
    pub fn end(&self) -> [f64; 2] {
        match self {
            Seg::Line { b, .. } | Seg::Arc { b, .. } => *b,
            Seg::Spline { pts } => pts.last().copied().unwrap_or_default(),
        }
    }

    /// The same curve traversed the other way.
    pub fn reversed(&self) -> Seg {
        match self {
            Seg::Line { a, b } => Seg::Line { a: *b, b: *a },
            Seg::Arc { a, m, b } => Seg::Arc { a: *b, m: *m, b: *a },
            Seg::Spline { pts } => Seg::Spline { pts: pts.iter().rev().copied().collect() },
        }
    }

    /// Applies a point transform (rotation, mirror, shift) to every defining point.
    fn map(&self, f: impl Fn(Pt) -> Pt) -> Seg {
        match self {
            Seg::Line { a, b } => Seg::Line { a: f(*a), b: f(*b) },
            Seg::Arc { a, m, b } => Seg::Arc { a: f(*a), m: f(*m), b: f(*b) },
            Seg::Spline { pts } => Seg::Spline { pts: pts.iter().map(|p| f(*p)).collect() },
        }
    }
}

/// A spur, helical or ring gear.
///
/// Every field has a default (see [`GearSpec::default`]), so a JSON object only
/// needs the fields that differ.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GearSpec {
    /// Module in mm (normal module for helical gears). Must be > 0. Default 1.
    pub module: f64,
    /// Number of teeth; at least 4. Default 20.
    pub teeth: u32,
    /// Normal pressure angle in degrees. Default 20.
    pub pressure_angle: f64,
    /// Helix angle in degrees, 0 = spur, positive = right hand. Default 0.
    pub helix_angle: f64,
    /// Profile shift coefficient x (in normal modules). Default 0.
    pub profile_shift: f64,
    /// This gear's share of circumferential play at the pitch circle, in mm.
    /// Each tooth is thinned by this much. Default 0.05.
    pub backlash: f64,
    /// Addendum coefficient (tip height above the pitch circle in modules). Default 1.0.
    pub addendum: f64,
    /// Dedendum coefficient (root depth below the pitch circle in modules). Default 1.25.
    pub dedendum: f64,
    /// Root fillet radius as a coefficient of the module. Default 0.38.
    /// It is reduced automatically (with a warning) when it does not fit.
    pub root_fillet: f64,
    /// Diameter of a centre hole in mm, 0 = none. Ignored for ring gears.
    pub bore: f64,
    /// Ring gear: teeth point inwards.
    pub internal: bool,
    /// Ring gear wall outside the root circle in mm. 0 (the default) means 3 * module.
    pub rim: f64,
}

impl Default for GearSpec {
    fn default() -> Self {
        GearSpec {
            module: 1.0,
            teeth: 20,
            pressure_angle: 20.0,
            helix_angle: 0.0,
            profile_shift: 0.0,
            backlash: 0.05,
            addendum: 1.0,
            dedendum: 1.25,
            root_fillet: 0.38,
            bore: 0.0,
            internal: false,
            rim: 0.0,
        }
    }
}

/// A straight (or helical) gear rack.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RackSpec {
    /// Module in mm (normal module when helical). Default 1.
    pub module: f64,
    /// Number of teeth. Default 10.
    pub teeth: u32,
    /// Normal pressure angle in degrees. Default 20.
    pub pressure_angle: f64,
    /// Helix angle in degrees; a rack meshes with a pinion of the opposite hand.
    pub helix_angle: f64,
    /// Circumferential play taken off each tooth at the pitch line, in mm. Default 0.05.
    pub backlash: f64,
    /// Addendum coefficient. Default 1.0.
    pub addendum: f64,
    /// Dedendum coefficient. Default 1.25.
    pub dedendum: f64,
    /// Distance in mm from the pitch line down to the back of the rack.
    /// 0 (the default) means 3 * module + dedendum * module.
    pub height: f64,
}

impl Default for RackSpec {
    fn default() -> Self {
        RackSpec {
            module: 1.0,
            teeth: 10,
            pressure_angle: 20.0,
            helix_angle: 0.0,
            backlash: 0.05,
            addendum: 1.0,
            dedendum: 1.25,
            height: 0.0,
        }
    }
}

/// How two gears (or a pinion and a rack) run together.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Meshing {
    /// Operating centre distance in mm. For a rack: pinion centre to the rack's pitch line.
    pub center_distance: f64,
    /// Driven turns per driver turn, signed: negative for an external pair (they turn
    /// opposite ways), positive for a pinion and ring. For a rack: mm of rack travel
    /// along +X per counter-clockwise pinion turn (= pi * pitch diameter).
    pub ratio: f64,
    /// Transverse operating pressure angle in degrees.
    pub operating_pressure_angle: f64,
    /// Transverse contact ratio (average number of tooth pairs in contact).
    pub contact_ratio: f64,
    /// Total circumferential backlash at the operating pitch circle, in mm.
    pub backlash: f64,
    /// Degrees to rotate the driven gear about its own centre, after drawing it with
    /// [`gear_outline`] and moving it to (center_distance, 0) with the driver at the
    /// origin, so that its teeth sit in the driver's gaps. When the driver turns by
    /// an angle t, turn the driven gear by `ratio * t` more.
    ///
    /// For [`mesh_rack`]: the rack is drawn by [`rack_outline`] where it is, the pinion's
    /// centre is put at (0, center_distance), and this is the pinion's rotation. When the
    /// pinion then turns by t radians counter-clockwise, the rack moves `ratio * t / (2 pi)`
    /// mm along +X. (The pinion may sit above any rack tooth, i.e. at x = k * pitch.)
    pub phase: f64,
    /// Things worth knowing: undercut, low contact ratio, interference, and so on.
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Public functions
// ---------------------------------------------------------------------------

/// Transverse reference pitch diameter: `teeth * module / cos(helix)`.
pub fn pitch_diameter(g: &GearSpec) -> f64 {
    2.0 * sizes(g).r
}

/// Tip circle diameter. For a ring gear this is the inner tip circle (never smaller
/// than the base circle: a ring's tips are kept outside it, see [`validate`]).
pub fn outside_diameter(g: &GearSpec) -> f64 {
    2.0 * sizes(g).r_tip
}

/// Root circle diameter. For a ring gear this is the outer root circle.
pub fn root_diameter(g: &GearSpec) -> f64 {
    2.0 * sizes(g).r_root
}

/// Base circle diameter (where the involute starts), using the transverse pressure angle.
pub fn base_diameter(g: &GearSpec) -> f64 {
    2.0 * sizes(g).rb
}

/// Checks a gear. `Err` means it cannot be built; `Ok` carries warnings such as
/// undercut, pointed tips, thin walls, a root fillet that had to be shrunk, or a ring
/// gear with too few teeth.
pub fn validate(g: &GearSpec) -> Result<Vec<String>, String> {
    Ok(build(g)?.warnings)
}

/// The gear's transverse section, centred on the origin with a tooth on +X.
///
/// External gear: the toothed outer loop (counter-clockwise), then a clockwise bore
/// loop if `bore > 0`. Ring gear: the outer circle of diameter `root + 2 * rim`
/// (counter-clockwise), then the toothed hole (clockwise).
pub fn gear_outline(g: &GearSpec) -> Result<Vec<Vec<Seg>>, String> {
    let geo = build(g)?;
    let teeth = geo.form.outline(&geo.half);
    if geo.internal {
        Ok(vec![circle(geo.r_root + geo.rim), reverse_loop(&teeth)])
    } else {
        let mut loops = vec![teeth];
        if g.bore > 0.0 {
            loops.push(reverse_loop(&circle(g.bore / 2.0)));
        }
        Ok(loops)
    }
}

/// The rack's outline: one counter-clockwise loop. The pitch line runs along X at
/// y = 0, the teeth point +Y, the first tooth is centred on x = 0 and the rack runs
/// from x = -p/2 to x = teeth * p - p/2 (p = pi * transverse module). The back of the
/// rack is at y = -height.
pub fn rack_outline(r: &RackSpec) -> Result<Vec<Vec<Seg>>, String> {
    let (rack, _) = build_rack(r)?;
    Ok(vec![rack.outline()])
}

/// Works out how two gears run together. One of them may be a ring gear (the other
/// then runs inside it). `Err` when they cannot mesh: different module, pressure
/// angle or helix (an external pair needs opposite hands, a pinion and ring the same
/// hand), two ring gears, or a ring not bigger than its pinion.
pub fn mesh(driver: &GearSpec, driven: &GearSpec) -> Result<Meshing, String> {
    let g1 = build(driver).map_err(|e| format!("driver: {e}"))?;
    let g2 = build(driven).map_err(|e| format!("driven: {e}"))?;
    if g1.internal && g2.internal {
        return Err("two ring (internal) gears cannot mesh with each other".into());
    }
    same_tooth_system(driver.module, driven.module, driver.pressure_angle, driven.pressure_angle)?;
    let internal = g1.internal || g2.internal;
    if internal {
        if (driver.helix_angle - driven.helix_angle).abs() > 1e-9 {
            return Err(format!(
                "a pinion and a ring gear need the same helix angle and hand; got {}° and {}°",
                driver.helix_angle, driven.helix_angle
            ));
        }
    } else if (driver.helix_angle + driven.helix_angle).abs() > 1e-9 {
        return Err(format!(
            "external helical gears need equal helix angles of opposite hand: the driven gear's \
             helix_angle should be {}° (got {}°)",
            -driver.helix_angle, driven.helix_angle
        ));
    }

    let (z1, z2) = (g1.z as f64, g2.z as f64);
    let (pinion, ring) = if g1.internal { (&g2, &g1) } else { (&g1, &g2) };
    let (z_sum, x_sum) = if internal {
        if ring.z <= pinion.z {
            return Err(format!(
                "the ring gear ({} teeth) must have more teeth than its pinion ({} teeth)",
                ring.z, pinion.z
            ));
        }
        ((ring.z - pinion.z) as f64, ring.x - pinion.x)
    } else {
        (z1 + z2, g1.x + g2.x)
    };

    // Operating pressure angle and centre distance of the (possibly shifted) pair.
    let at = g1.alpha_t;
    let inv_w = inv(at) + 2.0 * g1.alpha_n.tan() * x_sum / z_sum;
    if inv_w <= 1e-9 {
        return Err("the profile shifts are too negative: there is no centre distance at which \
                    these gears mesh"
            .into());
    }
    let aw = inv_inverse(inv_w);
    let a = g1.mt * z_sum / 2.0 * at.cos() / aw.cos();
    let ratio = if internal { z1 / z2 } else { -z1 / z2 };

    // Contact ratio along the line of action. `span` is the distance between the
    // points where the line of action touches the two base circles.
    let pb = PI * g1.mt * at.cos();
    let span = a * aw.sin();
    let (l1, l2) = (g1.tip_roll_len(), g2.tip_roll_len());
    // Contact cannot carry on past the base circles' tangent points (off the involutes).
    let contact = if internal {
        (pinion.tip_roll_len() - ring.tip_roll_len().max(span) + span) / pb
    } else {
        (l1.min(span) + l2.min(span) - span) / pb
    };
    let backlash = (g1.backlash + g2.backlash) * at.cos() / aw.cos();

    // Directions (in each gear's own frame) from its centre towards the pitch point.
    let (d1, d2) = if !internal {
        (0.0, PI)
    } else if g1.internal {
        (0.0, 0.0)
    } else {
        (PI, PI)
    };
    let phase = mesh_phase(g1.z, g2.z, d1, d2, ratio);

    let name = |g: &Geom, driver: bool| match (g.internal, internal, driver) {
        (true, _, _) => "ring",
        (false, true, _) => "pinion",
        (false, false, true) => "driver",
        (false, false, false) => "driven gear",
    };
    let (n1, n2) = (name(&g1, true), name(&g2, false));
    let mut warnings: Vec<String> = Vec::new();
    warnings.extend(g1.warnings.iter().map(|w| format!("{n1}: {w}")));
    warnings.extend(g2.warnings.iter().map(|w| format!("{n2}: {w}")));

    // Involute interference: contact must stay on the involutes, i.e. between the
    // two base-circle tangent points of the line of action.
    if internal {
        if ring.tip_roll_len() < span - 1e-9 {
            let needed = (ring.rb * ring.rb + span * span).sqrt();
            let ha_max = (ring.r + ring.x * ring.mn - needed) / ring.mn;
            warnings.push(format!(
                "involute interference: the ring's tooth tips reach inside the pinion's base \
                 circle, where its flank is no longer an involute; they clear it only by the \
                 backlash and contact there is rough. Lower the ring's addendum to at most \
                 {ha_max:.3} or use a pinion with more teeth"
            ));
        }
    } else {
        if l2 > span + 1e-9 {
            warnings.push(format!(
                "involute interference: the {n2}'s tips reach below the {n1}'s base circle, \
                 where its flank is no longer an involute; they clear it only by the backlash. \
                 Give the {n1} positive profile shift or more teeth"
            ));
        }
        if l1 > span + 1e-9 {
            warnings.push(format!(
                "involute interference: the {n1}'s tips reach below the {n2}'s base circle, \
                 where its flank is no longer an involute; they clear it only by the backlash. \
                 Give the {n2} positive profile shift or more teeth"
            ));
        }
    }
    contact_warnings(contact, &mut warnings);

    // Turn the gears through one driver pitch and look for tips digging into the mate:
    // catches tip, trochoid and tip-to-root interference however it arises.
    let pitch1 = 2.0 * PI / z1;
    let (pen12, pen21) = tip_penetration(&Body::Gear(&g1), &Body::Gear(&g2), |u| {
        let t = u * pitch1;
        (Pose { c: [0.0, 0.0], rot: t }, Pose { c: [a, 0.0], rot: phase + ratio * t })
    });
    interference_warnings(pen12, pen21, n1, n2, g1.mn, &mut warnings);

    Ok(Meshing {
        center_distance: a,
        ratio,
        operating_pressure_angle: aw.to_degrees(),
        contact_ratio: contact,
        backlash,
        phase: phase.to_degrees(),
        warnings,
    })
}

/// Works out how a pinion drives a rack. See [`Meshing::phase`] for how to place them.
/// `Err` for a ring-gear pinion, a module or pressure angle mismatch, or a helix that is
/// not of the opposite hand (pinion helix = -rack helix).
pub fn mesh_rack(pinion: &GearSpec, rack: &RackSpec) -> Result<Meshing, String> {
    let g = build(pinion).map_err(|e| format!("pinion: {e}"))?;
    if g.internal {
        return Err("a ring (internal) gear cannot drive a rack".into());
    }
    let (rk, rack_warnings) = build_rack(rack).map_err(|e| format!("rack: {e}"))?;
    same_tooth_system(pinion.module, rack.module, pinion.pressure_angle, rack.pressure_angle)?;
    if (pinion.helix_angle + rack.helix_angle).abs() > 1e-9 {
        return Err(format!(
            "a helical pinion needs a rack of the opposite hand: the rack's helix_angle should \
             be {}° (got {}°)",
            -pinion.helix_angle, rack.helix_angle
        ));
    }

    let a = g.r + g.x * g.mn;
    let ratio = 2.0 * PI * g.r;
    let at = g.alpha_t;
    let pb = PI * g.mt * at.cos();
    // From the pitch point to where the line of action touches the pinion's base circle.
    let to_base = g.r * at.sin();
    let rack_side = (rk.ha - g.x * g.mn) / at.sin();
    let contact = (g.tip_roll_len() - to_base + rack_side.min(to_base)) / pb;
    let phase = (-PI / 2.0 - PI / g.z as f64).rem_euclid(2.0 * PI / g.z as f64);

    let mut warnings: Vec<String> = Vec::new();
    warnings.extend(g.warnings.iter().map(|w| format!("pinion: {w}")));
    warnings.extend(rack_warnings.iter().map(|w| format!("rack: {w}")));
    if rack_side > to_base + 1e-9 {
        warnings.push(
            "involute interference: the rack's tips reach below the pinion's base circle, \
             where its flank is no longer an involute (a cut gear would be undercut); give \
             the pinion positive profile shift or more teeth"
                .into(),
        );
    }
    contact_warnings(contact, &mut warnings);

    let pitch = 2.0 * PI / g.z as f64;
    let (pen_pr, pen_rp) = tip_penetration(&Body::Gear(&g), &Body::Rack(&rk, g.r_tip), |u| {
        let t = u * pitch;
        (
            Pose { c: [0.0, a], rot: phase + t },
            Pose { c: [ratio * t / (2.0 * PI), 0.0], rot: 0.0 },
        )
    });
    interference_warnings(pen_pr, pen_rp, "pinion", "rack", g.mn, &mut warnings);

    Ok(Meshing {
        center_distance: a,
        ratio,
        operating_pressure_angle: at.to_degrees(),
        contact_ratio: contact,
        backlash: g.backlash + rk.backlash,
        phase: phase.to_degrees(),
        warnings,
    })
}

// ---------------------------------------------------------------------------
// Small geometry helpers
// ---------------------------------------------------------------------------

fn add(a: Pt, b: Pt) -> Pt {
    [a[0] + b[0], a[1] + b[1]]
}

fn sub(a: Pt, b: Pt) -> Pt {
    [a[0] - b[0], a[1] - b[1]]
}

fn scale(a: Pt, k: f64) -> Pt {
    [a[0] * k, a[1] * k]
}

fn norm(a: Pt) -> f64 {
    a[0].hypot(a[1])
}

fn angle_of(a: Pt) -> f64 {
    a[1].atan2(a[0])
}

fn polar(r: f64, ang: f64) -> Pt {
    let (s, c) = ang.sin_cos();
    [r * c, r * s]
}

/// Rotates a point about the origin, counter-clockwise by `ang` radians.
fn rotate(p: Pt, ang: f64) -> Pt {
    let (s, c) = ang.sin_cos();
    [c * p[0] - s * p[1], s * p[0] + c * p[1]]
}

/// Mirror about the X axis (a tooth's centre line in its local frame).
fn mirror_y(p: Pt) -> Pt {
    [p[0], -p[1]]
}

/// Mirror about the Y axis (a rack tooth's centre line).
fn mirror_x(p: Pt) -> Pt {
    [-p[0], p[1]]
}

/// Involute function: inv(a) = tan(a) - a.
fn inv(a: f64) -> f64 {
    a.tan() - a
}

/// Solves inv(a) = y for the angle a (Newton's method).
fn inv_inverse(y: f64) -> f64 {
    let mut a = (3.0 * y).cbrt().min(1.5);
    for _ in 0..60 {
        let f = inv(a) - y;
        let step = f / a.tan().powi(2);
        a = (a - step).clamp(1e-9, 1.55);
        if step.abs() < 1e-15 {
            break;
        }
    }
    a
}

/// The roll parameter t = tan(pressure angle) of the involute point at radius `rho`.
fn roll(rb: f64, rho: f64) -> f64 {
    ((rho / rb).powi(2) - 1.0).max(0.0).sqrt()
}

/// Point with roll parameter `t` on the upper (+angle) flank of a tooth centred on +X,
/// whose involute leaves the base circle (radius `rb`) at polar angle `phi_b`.
/// Its polar angle is `phi_b - inv(atan t)`, so the tooth narrows outwards.
fn inv_pt(phi_b: f64, rb: f64, t: f64) -> Pt {
    let (s, c) = (phi_b - t).sin_cos();
    [rb * (c - t * s), rb * (s + t * c)]
}

/// Half-angle of an involute tooth at radius `rho` (a radial line below the base circle).
fn flank_angle(phi_b: f64, rb: f64, rho: f64) -> f64 {
    let t = roll(rb, rho);
    phi_b - (t - t.atan())
}

/// The shorter arc from `from` to `to` on the circle around `centre`.
fn fillet_arc(from: Pt, centre: Pt, to: Pt) -> Seg {
    let a0 = angle_of(sub(from, centre));
    let a1 = angle_of(sub(to, centre));
    let mut d = a1 - a0;
    while d > PI {
        d -= 2.0 * PI;
    }
    while d <= -PI {
        d += 2.0 * PI;
    }
    let r = 0.5 * (norm(sub(from, centre)) + norm(sub(to, centre)));
    Seg::Arc { a: from, m: add(centre, polar(r, a0 + d / 2.0)), b: to }
}

/// A full counter-clockwise circle about the origin, as two half arcs.
fn circle(r: f64) -> Vec<Seg> {
    vec![
        Seg::Arc { a: [r, 0.0], m: [0.0, r], b: [-r, 0.0] },
        Seg::Arc { a: [-r, 0.0], m: [0.0, -r], b: [r, 0.0] },
    ]
}

/// The same loop traversed the other way (turns an outer loop into a hole).
fn reverse_loop(segs: &[Seg]) -> Vec<Seg> {
    segs.iter().rev().map(Seg::reversed).collect()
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

fn contact_warnings(contact: f64, warnings: &mut Vec<String>) {
    if contact < 1.0 {
        warnings.push(format!(
            "contact ratio {contact:.2} is below 1: there are moments with no tooth pair in \
             contact, so the drive will knock or jam"
        ));
    } else if contact < 1.2 {
        warnings.push(format!(
            "contact ratio {contact:.2} is below 1.2: the drive will be rough and sensitive to \
             centre distance errors"
        ));
    }
}

fn interference_warnings(pen_ab: f64, pen_ba: f64, a: &str, b: &str, mn: f64, warnings: &mut Vec<String>) {
    let tol = 1e-4 * mn;
    for (depth, from, into) in [(pen_ab, a, b), (pen_ba, b, a)] {
        if depth > tol {
            warnings.push(format!(
                "interference: the {from}'s tooth tips cut up to {depth:.3} mm into the {into} \
                 while turning, so the pair would jam"
            ));
        }
    }
}

/// Rotation of the driven gear that puts its tooth spaces in front of the driver's teeth.
/// `d1`, `d2` are the directions (in each gear's frame) from its centre to the pitch point.
fn mesh_phase(z1: u32, z2: u32, d1: f64, d2: f64, ratio: f64) -> f64 {
    let p1 = 2.0 * PI / z1 as f64;
    let p2 = 2.0 * PI / z2 as f64;
    // Turning the driver by `r1` would put one of its teeth (a ring's tooth for a ring
    // driver) right on the line of centres; the driven gear would then need a space
    // centred there. Undo the driver's turn through the gear ratio.
    let r1 = d1.rem_euclid(p1);
    (d2 - PI / z2 as f64 - ratio * r1).rem_euclid(p2)
}

// ---------------------------------------------------------------------------
// Gear geometry
// ---------------------------------------------------------------------------

/// The basic circles of a gear, with no checking.
struct Sizes {
    mn: f64,
    mt: f64,
    alpha_n: f64,
    alpha_t: f64,
    r: f64,
    rb: f64,
    r_tip: f64,
    /// Tip radius before a ring's tips are kept outside the base circle.
    r_tip_raw: f64,
    r_root: f64,
}

fn sizes(g: &GearSpec) -> Sizes {
    let beta = g.helix_angle.to_radians();
    let mn = g.module;
    let mt = mn / beta.cos();
    let alpha_n = g.pressure_angle.to_radians();
    let alpha_t = (alpha_n.tan() / beta.cos()).atan();
    let r = g.teeth as f64 * mt / 2.0;
    let rb = r * alpha_t.cos();
    let x = g.profile_shift;
    if g.internal {
        let raw = r - (g.addendum - x) * mn;
        Sizes { mn, mt, alpha_n, alpha_t, r, rb, r_tip: raw.max(rb), r_tip_raw: raw, r_root: r + (g.dedendum + x) * mn }
    } else {
        let tip = r + (g.addendum + x) * mn;
        Sizes { mn, mt, alpha_n, alpha_t, r, rb, r_tip: tip, r_tip_raw: tip, r_root: r - (g.dedendum - x) * mn }
    }
}

/// A checked gear, ready to draw or to mesh.
struct Geom {
    z: u32,
    internal: bool,
    mn: f64,
    mt: f64,
    alpha_n: f64,
    alpha_t: f64,
    x: f64,
    r: f64,
    rb: f64,
    /// Tip circle radius (a ring's inner circle).
    r_tip: f64,
    /// Root circle radius (a ring's outer tooth circle).
    r_root: f64,
    /// Ring wall thickness outside the root circle.
    rim: f64,
    /// Polar angle where the drawn involute leaves the base circle: half the tooth
    /// angle there for an external gear, half the space angle for a ring gear.
    phi_b: f64,
    backlash: f64,
    form: Form,
    half: Half,
    warnings: Vec<String>,
}

impl Geom {
    /// Length along the line of action from the base circle tangent point to the tip circle.
    fn tip_roll_len(&self) -> f64 {
        (self.r_tip * self.r_tip - self.rb * self.rb).max(0.0).sqrt()
    }

    /// How deep (mm) a point in this gear's own frame sits inside its material;
    /// negative outside. Fillets and the bore are ignored (fillets only add material
    /// right at the root, where mating tips never go).
    fn depth(&self, q: Pt) -> f64 {
        let rho = norm(q);
        let z = self.z as f64;
        let pitch = 2.0 * PI / z;
        let ang = angle_of(q);
        if !self.internal {
            if rho >= self.r_tip {
                return self.r_tip - rho;
            }
            if rho <= self.r_root {
                return self.r_root - rho;
            }
            let d = (ang - pitch * (ang / pitch).round()).abs();
            let half = flank_angle(self.phi_b, self.rb, rho);
            ((half - d) * rho).min(self.r_tip - rho)
        } else {
            if rho <= self.r_tip {
                return rho - self.r_tip;
            }
            if rho >= self.r_root {
                return rho - self.r_root;
            }
            // Distance from the nearest ring space centre (at pi/z + k * pitch).
            let off = ang - PI / z;
            let d = (off - pitch * (off / pitch).round()).abs();
            let half = flank_angle(self.phi_b, self.rb, rho);
            ((d - half) * rho).min(rho - self.r_tip)
        }
    }

    /// Points along every tooth's tip land, in the gear's own frame.
    fn tips(&self) -> Vec<Pt> {
        let z = self.z as f64;
        let pitch = 2.0 * PI / z;
        let half = if self.internal {
            PI / z - flank_angle(self.phi_b, self.rb, self.r_tip)
        } else {
            flank_angle(self.phi_b, self.rb, self.r_tip)
        };
        let mut out = Vec::with_capacity(self.z as usize * 5);
        for k in 0..self.z {
            for f in [-1.0, -0.5, 0.0, 0.5, 1.0] {
                out.push(polar(self.r_tip, k as f64 * pitch + f * half));
            }
        }
        out
    }
}

/// Builds and checks a gear.
fn build(g: &GearSpec) -> Result<Geom, String> {
    let fields = [
        ("module", g.module),
        ("pressure_angle", g.pressure_angle),
        ("helix_angle", g.helix_angle),
        ("profile_shift", g.profile_shift),
        ("backlash", g.backlash),
        ("addendum", g.addendum),
        ("dedendum", g.dedendum),
        ("root_fillet", g.root_fillet),
        ("bore", g.bore),
        ("rim", g.rim),
    ];
    for (name, v) in fields {
        if !v.is_finite() {
            return Err(format!("{name} must be a finite number"));
        }
    }
    if g.module <= 0.0 {
        return Err("module must be greater than zero".into());
    }
    if g.teeth < 4 {
        return Err(format!("a gear needs at least 4 teeth (got {})", g.teeth));
    }
    if !(g.pressure_angle > 0.0 && g.pressure_angle < 45.0) {
        return Err(format!("pressure angle must be between 0° and 45° (got {}°)", g.pressure_angle));
    }
    if g.helix_angle.abs() >= 60.0 {
        return Err(format!("helix angle must be below 60° (got {}°)", g.helix_angle));
    }
    if g.addendum <= 0.0 || g.dedendum <= 0.0 {
        return Err("addendum and dedendum coefficients must be greater than zero".into());
    }
    if g.profile_shift.abs() > 2.0 {
        return Err(format!("profile shift must be between -2 and 2 (got {})", g.profile_shift));
    }
    if g.backlash < 0.0 {
        return Err("backlash cannot be negative (the teeth would jam)".into());
    }
    if g.root_fillet < 0.0 || g.bore < 0.0 || g.rim < 0.0 {
        return Err("root_fillet, bore and rim cannot be negative".into());
    }

    let s = sizes(g);
    let z = g.teeth as f64;
    let x = g.profile_shift;
    let mn = s.mn;
    let mut warnings = Vec::new();

    let (phi_b, form) = if !g.internal {
        if s.r_root <= 0.0 {
            return Err("the root circle would be at or below the gear's centre; use more teeth or \
                        a smaller dedendum"
                .into());
        }
        if s.r_tip <= s.rb {
            return Err("the tip circle is inside the base circle, so the teeth have no involute; \
                        add positive profile shift"
                .into());
        }
        let thick = s.mt * PI / 2.0 + 2.0 * x * mn * s.alpha_t.tan() - g.backlash;
        if thick <= 0.0 {
            return Err("the backlash is bigger than the tooth thickness".into());
        }
        let phi_b = thick / (2.0 * s.r) + inv(s.alpha_t);
        let tip = 2.0 * s.r_tip * flank_angle(phi_b, s.rb, s.r_tip);
        if tip < 0.01 * mn {
            return Err("the teeth come to a point before the tip circle; reduce the addendum or \
                        the profile shift"
                .into());
        }
        if tip < 0.25 * mn {
            warnings.push(format!(
                "pointed teeth: the tip land is only {tip:.3} mm wide (less than 0.25 module)"
            ));
        }
        // Undercut: a generating rack's straight flank reaches below the point where the
        // line of action touches the base circle.
        let sin2 = s.alpha_t.sin().powi(2);
        if (g.addendum - x) * mn > s.r * sin2 + 1e-12 {
            let beta = g.helix_angle.to_radians();
            let z_min = (2.0 * (g.addendum - x) * beta.cos() / sin2).ceil();
            let x_min = g.addendum - s.r * sin2 / mn;
            warnings.push(format!(
                "undercut: {} teeth is below the undercut limit of about {z_min} teeth for a {}° \
                 pressure angle and profile shift {x}; a hobbed gear would be undercut and mating \
                 tips may hit the flank roots of this outline. Use profile shift of at least \
                 {x_min:.2} or more teeth",
                g.teeth, g.pressure_angle
            ));
        }
        if g.bore > 0.0 {
            let wall = s.r_root - g.bore / 2.0;
            if wall < 0.25 * mn {
                return Err(format!(
                    "a {} mm bore leaves no material inside the {:.3} mm root circle",
                    g.bore,
                    2.0 * s.r_root
                ));
            }
            if wall < 2.0 * mn {
                warnings.push(format!("thin wall: only {wall:.2} mm between the bore and the tooth roots"));
            }
        }
        let form = Form { z: g.teeth, rb: s.rb, phi_b, r_out: s.r_tip, r_in: s.r_root, fillet_outer: false, offset: 0.0 };
        (phi_b, form)
    } else {
        // Ring gear: draw its spaces as the teeth of an external gear.
        let space = s.mt * PI / 2.0 + 2.0 * x * mn * s.alpha_t.tan() + g.backlash;
        if space >= s.mt * PI {
            return Err("the ring's teeth vanish: profile shift or backlash is too large".into());
        }
        let phi_b = space / (2.0 * s.r) + inv(s.alpha_t);
        if s.r_tip_raw < s.rb {
            warnings.push(format!(
                "the ring's tip circle was raised from {:.3} mm to the base circle ({:.3} mm \
                 diameter) because an involute cannot exist inside it; the ring has too few teeth \
                 for full-depth teeth",
                2.0 * s.r_tip_raw,
                2.0 * s.rb
            ));
        }
        let tip = 2.0 * s.r_tip * (PI / z - flank_angle(phi_b, s.rb, s.r_tip));
        if tip < 0.01 * mn {
            return Err("the ring's teeth come to a point; reduce the addendum or the backlash".into());
        }
        if tip < 0.25 * mn {
            warnings.push(format!(
                "pointed teeth: the ring's tip land is only {tip:.3} mm wide (less than 0.25 module)"
            ));
        }
        if g.teeth < 24 {
            warnings.push(format!(
                "a ring gear with only {} teeth leaves little room for a pinion (ring minus \
                 pinion teeth should be at least about 10); check mesh() for interference",
                g.teeth
            ));
        }
        if g.bore > 0.0 {
            warnings.push("bore is ignored for a ring gear".into());
        }
        let form = Form { z: g.teeth, rb: s.rb, phi_b, r_out: s.r_root, r_in: s.r_tip, fillet_outer: true, offset: PI / z };
        (phi_b, form)
    };

    let wanted = g.root_fillet * mn;
    let (half, used) = form.half(wanted)?;
    if used < wanted * 0.999 {
        warnings.push(format!(
            "root fillet reduced from {wanted:.3} mm to {used:.3} mm radius so it fits the tooth space"
        ));
    }

    Ok(Geom {
        z: g.teeth,
        internal: g.internal,
        mn,
        mt: s.mt,
        alpha_n: s.alpha_n,
        alpha_t: s.alpha_t,
        x,
        r: s.r,
        rb: s.rb,
        r_tip: s.r_tip,
        r_root: s.r_root,
        rim: if g.rim > 0.0 { g.rim } else { 3.0 * mn },
        phi_b,
        backlash: g.backlash,
        form,
        half,
        warnings,
    })
}

/// A ring of identical involute "teeth" between two circles. For an external gear the
/// teeth are the gear's teeth (fillets at the inner corners, which are the roots). For a
/// ring gear they are the ring's tooth spaces (fillets at the outer corners, which are
/// the ring's roots), and the whole thing is offset by half a pitch so a ring tooth
/// sits on +X.
struct Form {
    z: u32,
    rb: f64,
    phi_b: f64,
    r_out: f64,
    r_in: f64,
    fillet_outer: bool,
    offset: f64,
}

/// The upper half of one tooth in its local frame (tooth centred on +X): `middle` runs
/// from `top` (end of the half arc on the outer circle that starts on the centre line)
/// to `bottom` (start of the half arc on the inner circle that ends on the space's
/// centre line, at angle pi/z).
struct Half {
    top: Pt,
    bottom: Pt,
    middle: Vec<Seg>,
}

impl Form {
    fn pt(&self, t: f64) -> Pt {
        inv_pt(self.phi_b, self.rb, t)
    }

    /// The involute between roll parameters `t0` and `t1`, as a spline.
    fn flank(&self, t0: f64, t1: f64) -> Seg {
        let n = FLANK_POINTS;
        let pts = (0..n)
            .map(|i| {
                let t = match i {
                    0 => t0,
                    _ if i == n - 1 => t1,
                    _ => t0 + (t1 - t0) * i as f64 / (n - 1) as f64,
                };
                self.pt(t)
            })
            .collect();
        Seg::Spline { pts }
    }

    /// The half tooth with the biggest fillet up to `rho` that fits, and that radius.
    fn half(&self, rho: f64) -> Result<(Half, f64), String> {
        if let Some(h) = self.try_half(rho)? {
            return Ok((h, rho));
        }
        let Some(mut best) = self.try_half(0.0)? else {
            return Err("the tooth spaces are too narrow at the root; reduce the dedendum or the \
                        profile shift, or use more teeth"
                .into());
        };
        let (mut lo, mut hi) = (0.0, rho);
        for _ in 0..60 {
            let mid = 0.5 * (lo + hi);
            match self.try_half(mid)? {
                Some(h) => {
                    best = h;
                    lo = mid;
                }
                None => hi = mid,
            }
        }
        Ok((best, lo))
    }

    /// The half tooth with fillet radius `rho`; `None` when that fillet does not fit.
    fn try_half(&self, rho: f64) -> Result<Option<Half>, String> {
        let hp = PI / self.z as f64;
        // Keep a little of each land and root arc so no segment collapses.
        let margin = 0.02 * hp;
        let rho = if rho > 1e-6 * self.rb { rho } else { 0.0 };
        let rb = self.rb;

        if !self.fillet_outer {
            // External teeth: tip land at r_out, fillet down at the root circle r_in.
            let t_tip = roll(rb, self.r_out);
            let top = self.pt(t_tip);
            let mut tail = Vec::new();
            let (t_bot, bottom) = if rho == 0.0 {
                if self.r_in < rb {
                    let corner = polar(self.r_in, self.phi_b);
                    tail.push(Seg::Line { a: self.pt(0.0), b: corner });
                    (0.0, corner)
                } else {
                    let t = roll(rb, self.r_in);
                    (t, self.pt(t))
                }
            } else {
                // The fillet's centre lies on the circle of radius r_in + rho.
                let rc = self.r_in + rho;
                let foot = (rc * rc - rho * rho).sqrt();
                if foot < rb * (1.0 - 1e-6) {
                    // It touches the radial line below the base circle.
                    let p = polar(foot, self.phi_b);
                    let ca = self.phi_b + (rho / rc).asin();
                    let c = polar(rc, ca);
                    let q = polar(self.r_in, ca);
                    tail.push(Seg::Line { a: self.pt(0.0), b: p });
                    tail.push(fillet_arc(p, c, q));
                    (0.0, q)
                } else {
                    // It touches the involute: the centre is rho along the involute's
                    // normal, which is tangent to the base circle.
                    let t = (((rc * rc - rb * rb).sqrt() - rho) / rb).max(0.0);
                    let p = self.pt(t);
                    let g = self.phi_b - t;
                    let c = add(p, scale([-g.sin(), g.cos()], rho));
                    let q = scale(c, self.r_in / norm(c));
                    tail.push(fillet_arc(p, c, q));
                    (t, q)
                }
            };
            if angle_of(bottom) > hp - margin {
                return Ok(None);
            }
            if t_tip - t_bot < 1e-6 {
                return if rho == 0.0 {
                    Err("the teeth have no involute flank left between root and tip".into())
                } else {
                    Ok(None)
                };
            }
            let mut middle = vec![self.flank(t_tip, t_bot)];
            middle.extend(tail);
            return Ok(Some(Half { top, bottom, middle }));
        }

        // Ring spaces: their "root" (r_in) is the ring's tip, and the fillet sits at the
        // outer corners (the ring's roots) inside the space.
        let t_in = roll(rb, self.r_in);
        let bottom = self.pt(t_in);
        if angle_of(bottom) > hp - margin {
            return Err("the ring's teeth come to a point at their tips".into());
        }
        if rho == 0.0 {
            let t_top = roll(rb, self.r_out);
            let top = self.pt(t_top);
            if angle_of(top) < margin || t_top - t_in < 1e-6 {
                return Ok(None);
            }
            return Ok(Some(Half { top, bottom, middle: vec![self.flank(t_top, t_in)] }));
        }
        let rc = self.r_out - rho;
        if rc <= rb {
            return Ok(None);
        }
        let tp = (rho + (rc * rc - rb * rb).sqrt()) / rb;
        if tp <= t_in + 1e-6 {
            return Ok(None);
        }
        let p = self.pt(tp);
        let g = self.phi_b - tp;
        let c = sub(p, scale([-g.sin(), g.cos()], rho));
        let q = scale(c, self.r_out / norm(c));
        if angle_of(q) < margin {
            return Ok(None);
        }
        Ok(Some(Half { top: q, bottom, middle: vec![fillet_arc(q, c, p), self.flank(tp, t_in)] }))
    }

    /// The full counter-clockwise loop of all teeth.
    fn outline(&self, h: &Half) -> Vec<Seg> {
        let z = self.z as usize;
        let pitch = 2.0 * PI / z as f64;
        // Tooth j's rotation; computed one way only so shared end points match exactly.
        let ang = |j: usize| self.offset + pitch * (j % z) as f64;
        let outer_mid = [self.r_out, 0.0];
        let inner_mid = polar(self.r_in, PI / z as f64);
        // The lower flank is the upper one mirrored about the tooth centre line and
        // traversed the other way, so the two are exact mirror images.
        let lower: Vec<Seg> = h.middle.iter().rev().map(|s| s.reversed().map(mirror_y)).collect();
        let mut out = Vec::with_capacity(z * (2 * h.middle.len() + 2));
        for k in 0..z {
            let a = ang(k);
            let rot = |p: Pt| rotate(p, a);
            out.extend(lower.iter().map(|s| s.map(rot)));
            out.push(Seg::Arc { a: rot(mirror_y(h.top)), m: rot(outer_mid), b: rot(h.top) });
            out.extend(h.middle.iter().map(|s| s.map(rot)));
            out.push(Seg::Arc { a: rot(h.bottom), m: rot(inner_mid), b: rotate(mirror_y(h.bottom), ang(k + 1)) });
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Rack geometry
// ---------------------------------------------------------------------------

/// A checked rack.
struct RackGeom {
    teeth: u32,
    alpha_t: f64,
    /// Transverse pitch.
    p: f64,
    /// Tooth thickness at the pitch line (after backlash).
    s: f64,
    /// Tip height above and root depth below the pitch line, mm.
    ha: f64,
    hf: f64,
    height: f64,
    /// Half the tip land width.
    xt: f64,
    backlash: f64,
    /// Right half of the tooth at x = 0, from the tip corner (xt, ha) down to `q`.
    right: Vec<Seg>,
    /// Where the right fillet meets the root line.
    q: Pt,
}

fn build_rack(r: &RackSpec) -> Result<(RackGeom, Vec<String>), String> {
    let fields = [
        ("module", r.module),
        ("pressure_angle", r.pressure_angle),
        ("helix_angle", r.helix_angle),
        ("backlash", r.backlash),
        ("addendum", r.addendum),
        ("dedendum", r.dedendum),
        ("height", r.height),
    ];
    for (name, v) in fields {
        if !v.is_finite() {
            return Err(format!("{name} must be a finite number"));
        }
    }
    if r.module <= 0.0 {
        return Err("module must be greater than zero".into());
    }
    if r.teeth < 1 {
        return Err("a rack needs at least one tooth".into());
    }
    if !(r.pressure_angle > 0.0 && r.pressure_angle < 45.0) {
        return Err(format!("pressure angle must be between 0° and 45° (got {}°)", r.pressure_angle));
    }
    if r.helix_angle.abs() >= 60.0 {
        return Err(format!("helix angle must be below 60° (got {}°)", r.helix_angle));
    }
    if r.addendum <= 0.0 || r.dedendum <= 0.0 {
        return Err("addendum and dedendum coefficients must be greater than zero".into());
    }
    if r.backlash < 0.0 {
        return Err("backlash cannot be negative".into());
    }
    let mut warnings = Vec::new();
    let beta = r.helix_angle.to_radians();
    let mn = r.module;
    let mt = mn / beta.cos();
    let at = (r.pressure_angle.to_radians().tan() / beta.cos()).atan();
    let p = PI * mt;
    let s = p / 2.0 - r.backlash;
    if s <= 0.0 {
        return Err("the backlash is bigger than the tooth thickness".into());
    }
    let ha = r.addendum * mn;
    let hf = r.dedendum * mn;
    let height = if r.height > 0.0 { r.height } else { 3.0 * mn + hf };
    if height <= hf + 1e-6 * mn {
        return Err(format!("height ({height} mm) must reach below the tooth roots ({hf} mm)"));
    }
    let tan = at.tan();
    let xt = s / 2.0 - ha * tan;
    if 2.0 * xt < 0.01 * mn {
        return Err("the rack's teeth come to a point; reduce the addendum".into());
    }
    if 2.0 * xt < 0.25 * mn {
        warnings.push(format!("pointed teeth: the tip land is only {:.3} mm wide", 2.0 * xt));
    }
    let margin = 0.02 * p / 2.0;
    if s / 2.0 + hf * tan >= p / 2.0 - margin {
        return Err("no room for the tooth spaces at the root; reduce the dedendum".into());
    }

    // Right flank: x = s/2 - y tan(a). Fillet of radius rho tangent to it and to the
    // root line y = -hf, inside the space.
    let n = [at.cos(), at.sin()];
    let fillet = |rho: f64| -> Option<(Vec<Seg>, Pt)> {
        let tip = [xt, ha];
        if rho <= 1e-9 {
            let q = [s / 2.0 + hf * tan, -hf];
            return Some((vec![Seg::Line { a: tip, b: q }], q));
        }
        let cx = s / 2.0 + (rho + (hf - rho) * at.sin()) / at.cos();
        let c = [cx, -hf + rho];
        let pf = sub(c, scale(n, rho));
        let q = [cx, -hf];
        if cx > p / 2.0 - margin || pf[1] > ha - 1e-6 * mn {
            return None;
        }
        Some((vec![Seg::Line { a: tip, b: pf }, fillet_arc(pf, c, q)], q))
    };
    let wanted = 0.38 * mn;
    let (right, q) = match fillet(wanted) {
        Some(v) => v,
        None => {
            let (mut lo, mut hi) = (0.0, wanted);
            for _ in 0..60 {
                let mid = 0.5 * (lo + hi);
                if fillet(mid).is_some() {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            warnings.push(format!("root fillet reduced to {lo:.3} mm radius so it fits the tooth space"));
            fillet(lo).ok_or("no room for a root fillet")?
        }
    };
    Ok((
        RackGeom { teeth: r.teeth, alpha_t: at, p, s, ha, hf, height, xt, backlash: r.backlash, right, q },
        warnings,
    ))
}

impl RackGeom {
    fn outline(&self) -> Vec<Seg> {
        let n = self.teeth as usize;
        let p = self.p;
        let shift = |k: usize| move |pt: Pt| [pt[0] + k as f64 * p, pt[1]];
        let left: Vec<Seg> = self.right.iter().rev().map(|s| s.reversed().map(mirror_x)).collect();
        let root_y = -self.hf;
        let x_end = n as f64 * p - p / 2.0;
        let q_left = mirror_x(self.q);

        // The toothed top edge, left to right.
        let mut top = vec![Seg::Line { a: [-p / 2.0, root_y], b: q_left }];
        for k in 0..n {
            let sh = shift(k);
            top.extend(left.iter().map(|s| s.map(sh)));
            top.push(Seg::Line { a: sh([-self.xt, self.ha]), b: sh([self.xt, self.ha]) });
            top.extend(self.right.iter().map(|s| s.map(sh)));
            let next = if k + 1 < n { shift(k + 1)(q_left) } else { [x_end, root_y] };
            top.push(Seg::Line { a: sh(self.q), b: next });
        }

        // Counter-clockwise: along the back, up the right end, along the teeth right to
        // left, down the left end.
        let mut out = vec![
            Seg::Line { a: [-p / 2.0, -self.height], b: [x_end, -self.height] },
            Seg::Line { a: [x_end, -self.height], b: [x_end, root_y] },
        ];
        out.extend(reverse_loop(&top));
        out.push(Seg::Line { a: [-p / 2.0, root_y], b: [-p / 2.0, -self.height] });
        out
    }

    /// Depth (mm) of a point inside the rack's material, treating the rack as endless.
    fn depth(&self, q: Pt) -> f64 {
        let y = q[1];
        if y >= self.ha {
            return self.ha - y;
        }
        if y <= -self.hf {
            return -self.hf - y;
        }
        let d = (q[0] - self.p * (q[0] / self.p).round()).abs();
        let half = self.s / 2.0 - y * self.alpha_t.tan();
        ((half - d) * self.alpha_t.cos()).min(self.ha - y)
    }

    /// Tip land points of the teeth within `reach` of x = 0.
    fn tips(&self, reach: f64) -> Vec<Pt> {
        let k = (reach / self.p).ceil() as i64 + 2;
        let mut out = Vec::new();
        for i in -k..=k {
            for f in [-1.0, -0.5, 0.0, 0.5, 1.0] {
                out.push([i as f64 * self.p + f * self.xt, self.ha]);
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Interference simulation
// ---------------------------------------------------------------------------

/// A rigid placement: rotate about the local origin by `rot`, then move the origin to `c`.
#[derive(Clone, Copy, Debug)]
struct Pose {
    c: Pt,
    rot: f64,
}

impl Pose {
    fn to_world(self, p: Pt) -> Pt {
        add(self.c, rotate(p, self.rot))
    }

    fn to_local(self, p: Pt) -> Pt {
        rotate(sub(p, self.c), -self.rot)
    }
}

/// Something with teeth. A rack carries how far from x = 0 its tips matter.
enum Body<'a> {
    Gear(&'a Geom),
    Rack(&'a RackGeom, f64),
}

impl Body<'_> {
    fn depth(&self, q: Pt) -> f64 {
        match self {
            Body::Gear(g) => g.depth(q),
            Body::Rack(r, _) => r.depth(q),
        }
    }

    fn tips(&self) -> Vec<Pt> {
        match self {
            Body::Gear(g) => g.tips(),
            Body::Rack(r, reach) => r.tips(*reach),
        }
    }
}

/// Turns the pair through one driver pitch (`pose(u)` for u in [0, 1)) and returns the
/// deepest penetration of `a`'s tips into `b` and of `b`'s tips into `a`, in mm.
fn tip_penetration(a: &Body, b: &Body, pose: impl Fn(f64) -> (Pose, Pose)) -> (f64, f64) {
    let (ta, tb) = (a.tips(), b.tips());
    let (mut da, mut db) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for i in 0..SIM_STEPS {
        let (pa, pb) = pose(i as f64 / SIM_STEPS as f64);
        for &t in &ta {
            da = da.max(b.depth(pb.to_local(pa.to_world(t))));
        }
        for &t in &tb {
            db = db.max(a.depth(pa.to_local(pb.to_world(t))));
        }
    }
    (da, db)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(module: f64, teeth: u32) -> GearSpec {
        GearSpec { module, teeth, ..Default::default() }
    }

    fn dist(a: Pt, b: Pt) -> f64 {
        norm(sub(a, b))
    }

    // ---- turning outlines into fine polygons ----

    /// Centre and radius of the circle through three points.
    fn circumcircle(a: Pt, b: Pt, c: Pt) -> (Pt, f64) {
        let d = 2.0 * (a[0] * (b[1] - c[1]) + b[0] * (c[1] - a[1]) + c[0] * (a[1] - b[1]));
        let sq = |p: Pt| p[0] * p[0] + p[1] * p[1];
        let ux = (sq(a) * (b[1] - c[1]) + sq(b) * (c[1] - a[1]) + sq(c) * (a[1] - b[1])) / d;
        let uy = (sq(a) * (c[0] - b[0]) + sq(b) * (a[0] - c[0]) + sq(c) * (b[0] - a[0])) / d;
        let o = [ux, uy];
        (o, dist(o, a))
    }

    /// Points along the arc a -> m -> b, every `step` mm or so; includes a, not b.
    fn arc_points(a: Pt, m: Pt, b: Pt, step: f64) -> Vec<Pt> {
        let (o, r) = circumcircle(a, m, b);
        let ang = |p: Pt| angle_of(sub(p, o));
        let (ta, tm, tb) = (ang(a), ang(m), ang(b));
        let ccw = |from: f64, to: f64| (to - from).rem_euclid(2.0 * PI);
        let sweep = if ccw(ta, tm) <= ccw(ta, tb) { ccw(ta, tb) } else { -ccw(tb, ta) };
        let n = ((sweep.abs() * r / step).ceil() as usize).max(4);
        (0..n).map(|i| add(o, polar(r, ta + sweep * i as f64 / n as f64))).collect()
    }

    /// Second derivatives of a natural cubic spline through (t, v).
    fn natural_cubic(t: &[f64], v: &[f64]) -> Vec<f64> {
        let n = t.len();
        let mut m = vec![0.0; n];
        if n < 3 {
            return m;
        }
        // Thomas algorithm on the interior equations.
        let mut c = vec![0.0; n];
        let mut d = vec![0.0; n];
        for i in 1..n - 1 {
            let h0 = t[i] - t[i - 1];
            let h1 = t[i + 1] - t[i];
            let a = h0 / 6.0;
            let b = (h0 + h1) / 3.0;
            let cc = h1 / 6.0;
            let r = (v[i + 1] - v[i]) / h1 - (v[i] - v[i - 1]) / h0;
            let denom = b - a * c[i - 1];
            c[i] = cc / denom;
            d[i] = (r - a * d[i - 1]) / denom;
        }
        for i in (1..n - 1).rev() {
            m[i] = d[i] - c[i] * m[i + 1];
        }
        m
    }

    /// Samples an interpolating cubic spline (chord-length parameters, natural ends)
    /// through `pts`, like the CAD kernel does; includes the first point, not the last.
    fn spline_points(pts: &[Pt], step: f64) -> Vec<Pt> {
        let n = pts.len();
        let mut t = vec![0.0; n];
        for i in 1..n {
            t[i] = t[i - 1] + dist(pts[i - 1], pts[i]);
        }
        let xs: Vec<f64> = pts.iter().map(|p| p[0]).collect();
        let ys: Vec<f64> = pts.iter().map(|p| p[1]).collect();
        let (mx, my) = (natural_cubic(&t, &xs), natural_cubic(&t, &ys));
        let mut out = Vec::new();
        for i in 0..n - 1 {
            let h = t[i + 1] - t[i];
            let k = ((h / step).ceil() as usize).max(2);
            for j in 0..k {
                let s = t[i] + h * j as f64 / k as f64;
                let a = (t[i + 1] - s) / h;
                let b = (s - t[i]) / h;
                let e = |v: &[f64], m: &[f64]| {
                    a * v[i] + b * v[i + 1] + ((a * a * a - a) * m[i] + (b * b * b - b) * m[i + 1]) * h * h / 6.0
                };
                out.push([e(&xs, &mx), e(&ys, &my)]);
            }
        }
        out
    }

    fn polygon(lp: &[Seg], step: f64) -> Vec<Pt> {
        let mut out: Vec<Pt> = Vec::new();
        for s in lp {
            let pts = match s {
                Seg::Line { a, .. } => vec![*a],
                Seg::Arc { a, m, b } => arc_points(*a, *m, *b, step),
                Seg::Spline { pts } => spline_points(pts, step),
            };
            for p in pts {
                if out.last().is_none_or(|q| dist(*q, p) > 1e-12) {
                    out.push(p);
                }
            }
        }
        if out.len() > 1 && dist(out[0], *out.last().unwrap()) < 1e-12 {
            out.pop();
        }
        out
    }

    fn signed_area(pts: &[Pt]) -> f64 {
        let n = pts.len();
        (0..n)
            .map(|i| {
                let (a, b) = (pts[i], pts[(i + 1) % n]);
                a[0] * b[1] - b[0] * a[1]
            })
            .sum::<f64>()
            / 2.0
    }

    fn orient(a: Pt, b: Pt, c: Pt) -> f64 {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    }

    fn on_segment(a: Pt, b: Pt, p: Pt) -> bool {
        p[0] >= a[0].min(b[0]) - 1e-12
            && p[0] <= a[0].max(b[0]) + 1e-12
            && p[1] >= a[1].min(b[1]) - 1e-12
            && p[1] <= a[1].max(b[1]) + 1e-12
    }

    fn segments_cross(p1: Pt, p2: Pt, p3: Pt, p4: Pt) -> bool {
        let d1 = orient(p3, p4, p1);
        let d2 = orient(p3, p4, p2);
        let d3 = orient(p1, p2, p3);
        let d4 = orient(p1, p2, p4);
        if ((d1 > 0.0 && d2 < 0.0) || (d1 < 0.0 && d2 > 0.0)) && ((d3 > 0.0 && d4 < 0.0) || (d3 < 0.0 && d4 > 0.0)) {
            return true;
        }
        let eps = 1e-18;
        (d1.abs() < eps && on_segment(p3, p4, p1))
            || (d2.abs() < eps && on_segment(p3, p4, p2))
            || (d3.abs() < eps && on_segment(p1, p2, p3))
            || (d4.abs() < eps && on_segment(p1, p2, p4))
    }

    /// First pair of non-neighbouring edges that cross, found with a sweep along X.
    fn self_intersection(pts: &[Pt]) -> Option<(usize, usize)> {
        let n = pts.len();
        let edge = |i: usize| (pts[i], pts[(i + 1) % n]);
        let xmin = |i: usize| pts[i][0].min(pts[(i + 1) % n][0]);
        let xmax = |i: usize| pts[i][0].max(pts[(i + 1) % n][0]);
        let mut idx: Vec<usize> = (0..n).collect();
        idx.sort_by(|&i, &j| xmin(i).total_cmp(&xmin(j)));
        for (k, &i) in idx.iter().enumerate() {
            let (a, b) = edge(i);
            for &j in &idx[k + 1..] {
                if xmin(j) > xmax(i) {
                    break;
                }
                if (i + 1) % n == j || (j + 1) % n == i {
                    continue;
                }
                let (c, d) = edge(j);
                if a[1].max(b[1]) < c[1].min(d[1]) || c[1].max(d[1]) < a[1].min(b[1]) {
                    continue;
                }
                if segments_cross(a, b, c, d) {
                    return Some((i, j));
                }
            }
        }
        None
    }

    /// Asserts the loops are closed, have no zero-length pieces, honest arcs, the
    /// expected orientation (+1 outer, -1 hole), and do not cross themselves.
    fn check_loops(name: &str, loops: &[Vec<Seg>], signs: &[f64]) {
        assert_eq!(loops.len(), signs.len(), "{name}: loop count");
        let mut polys = Vec::new();
        for (li, lp) in loops.iter().enumerate() {
            assert!(lp.len() >= 2, "{name}: loop {li} too short");
            for (i, s) in lp.iter().enumerate() {
                let next = &lp[(i + 1) % lp.len()];
                let gap = dist(s.end(), next.start());
                assert!(gap <= 1e-9, "{name}: loop {li} open after segment {i} by {gap}");
                match s {
                    Seg::Line { a, b } => assert!(dist(*a, *b) > 1e-6, "{name}: zero-length line {i}"),
                    Seg::Arc { a, m, b } => {
                        let (am, mb) = (dist(*a, *m), dist(*m, *b));
                        assert!(am > 1e-6 && mb > 1e-6 && dist(*a, *b) > 1e-6, "{name}: degenerate arc {i}");
                        // The mid point is half way along the arc, so equally far from both ends.
                        assert!((am - mb).abs() < 1e-6 * am.max(mb), "{name}: arc {i} mid point is not central");
                    }
                    Seg::Spline { pts } => {
                        assert!(pts.len() >= 2, "{name}: short spline {i}");
                        for w in pts.windows(2) {
                            assert!(dist(w[0], w[1]) > 1e-9, "{name}: repeated spline point in {i}");
                        }
                    }
                }
            }
            let poly = polygon(lp, 0.02);
            let area = signed_area(&poly);
            assert!(area * signs[li] > 0.0, "{name}: loop {li} has the wrong orientation (area {area})");
            if let Some((i, j)) = self_intersection(&poly) {
                panic!("{name}: loop {li} crosses itself near {:?} and {:?}", poly[i], poly[j]);
            }
            polys.push(poly);
        }
        // Loops are concentric here: an inner loop must lie wholly inside the outer one.
        if polys.len() == 2 {
            let r = |p: &Pt| norm(*p);
            let outer_min = polys[0].iter().map(r).fold(f64::INFINITY, f64::min);
            let inner_max = polys[1].iter().map(r).fold(0.0, f64::max);
            assert!(inner_max < outer_min, "{name}: the hole touches the outer loop");
        }
    }

    // ---- outline validity ----

    #[test]
    fn outlines_are_valid_closed_loops() {
        let cases: Vec<(&str, GearSpec, Vec<f64>)> = vec![
            ("20T m1", spec(1.0, 20), vec![1.0]),
            ("9T m1.5", spec(1.5, 9), vec![1.0]),
            ("60T m0.8 bore", GearSpec { bore: 20.0, ..spec(0.8, 60) }, vec![1.0, -1.0]),
            ("helical 30T 15deg", GearSpec { helix_angle: 15.0, ..spec(1.0, 30) }, vec![1.0]),
            ("internal 48T", GearSpec { internal: true, ..spec(1.0, 48) }, vec![1.0, -1.0]),
            ("shifted 12T x0.4", GearSpec { profile_shift: 0.4, ..spec(1.0, 12) }, vec![1.0]),
            ("no fillet 20T", GearSpec { root_fillet: 0.0, ..spec(1.0, 20) }, vec![1.0]),
            ("big root above base 40T", GearSpec { profile_shift: 0.5, ..spec(1.0, 40) }, vec![1.0]),
        ];
        for (name, g, signs) in &cases {
            let loops = gear_outline(g).unwrap_or_else(|e| panic!("{name}: {e}"));
            check_loops(name, &loops, signs);
        }
        let rack = RackSpec { teeth: 10, ..Default::default() };
        check_loops("rack 10T", &rack_outline(&rack).unwrap(), &[1.0]);
        check_loops("helical rack", &rack_outline(&RackSpec { helix_angle: 20.0, ..rack }).unwrap(), &[1.0]);
    }

    #[test]
    fn warnings_for_problem_gears() {
        let w = validate(&spec(1.5, 9)).unwrap();
        assert!(w.iter().any(|w| w.contains("undercut")), "{w:?}");
        assert!(validate(&spec(1.0, 20)).unwrap().is_empty());
        // Enough positive shift cures the undercut.
        assert!(validate(&GearSpec { profile_shift: 0.5, ..spec(1.5, 9) }).unwrap().iter().all(|w| !w.contains("undercut")));
        // A big shift makes the tips pointed, a bigger one impossible.
        let w = validate(&GearSpec { profile_shift: 0.5, ..spec(1.0, 12) }).unwrap();
        assert!(w.iter().any(|w| w.contains("pointed")), "{w:?}");
        assert!(validate(&GearSpec { profile_shift: 0.8, ..spec(1.0, 10) }).is_err());
        let w = validate(&GearSpec { internal: true, ..spec(1.0, 20) }).unwrap();
        assert!(w.iter().any(|w| w.contains("ring")), "{w:?}");
        assert!(validate(&spec(0.0, 20)).is_err());
        assert!(validate(&spec(1.0, 3)).is_err());
        assert!(validate(&GearSpec { bore: 30.0, ..spec(1.0, 20) }).is_err());
    }

    #[test]
    fn diameters_of_a_standard_gear() {
        let g = spec(2.0, 20);
        assert!((pitch_diameter(&g) - 40.0).abs() < 1e-12);
        assert!((outside_diameter(&g) - 44.0).abs() < 1e-12);
        assert!((root_diameter(&g) - 35.0).abs() < 1e-12);
        assert!((base_diameter(&g) - 40.0 * 20f64.to_radians().cos()).abs() < 1e-12);
        let h = GearSpec { helix_angle: 15.0, ..g.clone() };
        assert!((pitch_diameter(&h) - 40.0 / 15f64.to_radians().cos()).abs() < 1e-12);
        let ring = GearSpec { internal: true, ..spec(1.0, 48) };
        assert!((outside_diameter(&ring) - 46.0).abs() < 1e-12);
        assert!((root_diameter(&ring) - 50.5).abs() < 1e-12);
    }

    #[test]
    fn flanks_are_mirror_images_and_thickness_is_right() {
        for g in [spec(1.0, 20), GearSpec { profile_shift: 0.4, ..spec(1.0, 12) }, GearSpec { helix_angle: 20.0, profile_shift: -0.2, ..spec(1.5, 25) }] {
            let lp = &gear_outline(&g).unwrap()[0];
            let per = lp.len() / g.teeth as usize;
            let half = (per - 2) / 2;
            // Tooth 0 is drawn unrotated: lower flank, tip, upper flank, root.
            for j in 0..half {
                let lower = &lp[j];
                let upper = &lp[half + 1 + (half - 1 - j)];
                assert_eq!(lower, &upper.reversed().map(mirror_y));
            }
            // Tooth thickness at the pitch circle, measured on the drawn upper flank.
            let Seg::Spline { pts } = &lp[half + 1] else { panic!("flank is not a spline") };
            let r = pitch_diameter(&g) / 2.0;
            let w = pts.windows(2).find(|w| (norm(w[0]) - r) * (norm(w[1]) - r) <= 0.0).unwrap();
            let f = (r - norm(w[0])) / (norm(w[1]) - norm(w[0]));
            let ang = angle_of(w[0]) + f * (angle_of(w[1]) - angle_of(w[0]));
            let s = sizes(&g);
            let want = s.mt * (PI / 2.0 + 2.0 * g.profile_shift * s.alpha_n.tan()) - g.backlash;
            assert!((2.0 * r * ang - want).abs() < 2e-3, "thickness {} vs {want}", 2.0 * r * ang);
        }
    }

    #[test]
    fn segment_json_shape() {
        let s = Seg::Arc { a: [1.0, 0.0], m: [0.0, 1.0], b: [-1.0, 0.0] };
        let j = serde_json::to_string(&s).unwrap();
        assert_eq!(j, r#"{"k":"arc","a":[1.0,0.0],"m":[0.0,1.0],"b":[-1.0,0.0]}"#);
        assert_eq!(serde_json::from_str::<Seg>(&j).unwrap(), s);
        let g: GearSpec = serde_json::from_str(r#"{"teeth": 31}"#).unwrap();
        assert_eq!(g, GearSpec { teeth: 31, ..Default::default() });
    }

    // ---- meshing, checked on the drawn geometry ----

    /// Polygon with edges bucketed into horizontal bands for fast queries.
    struct Poly {
        pts: Vec<Pt>,
        y0: f64,
        h: f64,
        bands: Vec<Vec<usize>>,
    }

    impl Poly {
        fn new(pts: Vec<Pt>) -> Poly {
            let y0 = pts.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min) - 1e-9;
            let y1 = pts.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max) + 1e-9;
            let h = 0.1;
            let nb = ((y1 - y0) / h).ceil() as usize + 1;
            let mut poly = Poly { pts, y0, h, bands: vec![Vec::new(); nb] };
            let n = poly.pts.len();
            for i in 0..n {
                let (a, b) = (poly.pts[i], poly.pts[(i + 1) % n]);
                let (lo, hi) = (poly.band(a[1].min(b[1])), poly.band(a[1].max(b[1])));
                for band in &mut poly.bands[lo..=hi] {
                    band.push(i);
                }
            }
            poly
        }

        fn band(&self, y: f64) -> usize {
            (((y - self.y0) / self.h).floor().max(0.0) as usize).min(self.bands.len() - 1)
        }

        fn edge(&self, i: usize) -> (Pt, Pt) {
            (self.pts[i], self.pts[(i + 1) % self.pts.len()])
        }

        /// Even-odd point-in-polygon with a ray towards +X.
        fn inside(&self, p: Pt) -> bool {
            if p[1] < self.y0 || p[1] > self.y0 + self.h * self.bands.len() as f64 {
                return false;
            }
            let mut c = false;
            for &i in &self.bands[self.band(p[1])] {
                let (a, b) = self.edge(i);
                if (a[1] > p[1]) != (b[1] > p[1]) {
                    let x = a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
                    if x > p[0] {
                        c = !c;
                    }
                }
            }
            c
        }

        /// Distance from `p` to the boundary, or `cap` if it is farther than that.
        fn dist(&self, p: Pt, cap: f64) -> f64 {
            let mut best = cap;
            for band in &self.bands[self.band(p[1] - cap)..=self.band(p[1] + cap)] {
                for &i in band {
                    let (a, b) = self.edge(i);
                    best = best.min(seg_dist(p, a, b));
                }
            }
            best
        }
    }

    /// Distance from point `p` to segment a-b.
    fn seg_dist(p: Pt, a: Pt, b: Pt) -> f64 {
        let ab = sub(b, a);
        let l2 = ab[0] * ab[0] + ab[1] * ab[1];
        let t = if l2 > 0.0 { (((p[0] - a[0]) * ab[0] + (p[1] - a[1]) * ab[1]) / l2).clamp(0.0, 1.0) } else { 0.0 };
        dist(p, add(a, scale(ab, t)))
    }

    /// Where a body's material can be, used to skip far-away vertices of the other body.
    enum Region {
        Disc(Pt, f64),
        Beyond(Pt, f64),
        Below(f64),
    }

    impl Region {
        fn has(&self, p: Pt) -> bool {
            match self {
                Region::Disc(c, r) => dist(p, *c) < *r,
                Region::Beyond(c, r) => dist(p, *c) > *r,
                Region::Below(y) => p[1] < *y,
            }
        }
    }

    /// A toothed boundary in its own frame. Material is inside it, or outside it for a
    /// ring gear's toothed hole.
    struct Shape {
        pts: Vec<Pt>,
        outside: bool,
        region: Region,
    }

    fn gear_shape(g: &GearSpec, centre: Pt) -> Shape {
        let loops = gear_outline(g).unwrap();
        let ra = outside_diameter(g) / 2.0;
        if g.internal {
            Shape { pts: polygon(&loops[1], 0.02), outside: true, region: Region::Beyond(centre, ra - 0.3) }
        } else {
            Shape { pts: polygon(&loops[0], 0.02), outside: false, region: Region::Disc(centre, ra + 0.3) }
        }
    }

    /// Moves both shapes through `steps` poses and asserts that neither cuts into the
    /// other (beyond 1e-3 mm) and that they nearly touch (gap below `gap_limit`).
    fn assert_runs_together(name: &str, a: &Shape, b: &Shape, steps: usize, pose: impl Fn(usize) -> (Pose, Pose), gap_limit: f64) {
        let mut gaps = Vec::new();
        for i in 0..steps {
            let (pa, pb) = pose(i);
            let wa = Poly::new(a.pts.iter().map(|p| pa.to_world(*p)).collect());
            let wb = Poly::new(b.pts.iter().map(|p| pb.to_world(*p)).collect());
            let mut gap = f64::INFINITY;
            for (from, into, other) in [(&wa, &wb, b), (&wb, &wa, a)] {
                for &v in from.pts.iter().filter(|v| other.region.has(**v)) {
                    let d = into.dist(v, 1.0);
                    gap = gap.min(d);
                    let in_material = into.inside(v) != other.outside;
                    assert!(!(in_material && d > 1e-3), "{name}: step {i}: point {v:?} is {d:.4} mm inside the mate");
                }
            }
            assert!(gap < gap_limit, "{name}: step {i}: gears are {gap:.4} mm apart, not touching");
            gaps.push(gap);
        }
        let lo = gaps.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = gaps.iter().copied().fold(0.0, f64::max);
        eprintln!("{name}: gap between flanks {lo:.4}..{hi:.4} mm (limit {gap_limit:.3})");
    }

    fn assert_pair_meshes(name: &str, g1: &GearSpec, g2: &GearSpec) -> Meshing {
        let m = mesh(g1, g2).unwrap();
        let a = m.center_distance;
        let phase = m.phase.to_radians();
        let s1 = gear_shape(g1, [0.0, 0.0]);
        let s2 = gear_shape(g2, [a, 0.0]);
        let pitch = 2.0 * PI / g1.teeth as f64;
        let steps = 30;
        assert_runs_together(name, &s1, &s2, steps, |i| {
            let t = pitch * i as f64 / steps as f64;
            (Pose { c: [0.0, 0.0], rot: t }, Pose { c: [a, 0.0], rot: phase + m.ratio * t })
        }, m.backlash + 0.05);
        m
    }

    #[test]
    fn spur_pair_meshes() {
        let m = assert_pair_meshes("20T/31T m1.5", &spec(1.5, 20), &spec(1.5, 31));
        assert!(m.warnings.is_empty(), "{:?}", m.warnings);
        // Swapping driver and driven works too.
        assert_pair_meshes("31T/20T m1.5", &spec(1.5, 31), &spec(1.5, 20));
    }

    #[test]
    fn shifted_pair_meshes() {
        let g1 = GearSpec { profile_shift: 0.3, ..spec(1.5, 20) };
        let g2 = GearSpec { profile_shift: -0.1, ..spec(1.5, 31) };
        let m = assert_pair_meshes("shifted 20T/31T", &g1, &g2);
        assert!(m.center_distance > 1.5 * 51.0 / 2.0, "{}", m.center_distance);
        assert!(m.operating_pressure_angle > 20.0);
        assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    }

    #[test]
    fn helical_pair_meshes() {
        let g1 = GearSpec { helix_angle: 15.0, ..spec(1.0, 18) };
        let g2 = GearSpec { helix_angle: -15.0, ..spec(1.0, 27) };
        assert_pair_meshes("helical 18T/27T", &g1, &g2);
    }

    #[test]
    fn ring_and_pinion_mesh() {
        let pinion = spec(1.0, 18);
        // A full-depth 48T ring's tips reach inside an 18T pinion's base circle: mesh()
        // warns and says how far to lower the ring's addendum. The drawn teeth still
        // clear each other (by less than the flank backlash), which the run checks.
        let full = GearSpec { internal: true, ..spec(1.0, 48) };
        let lowered = GearSpec { addendum: 0.8, ..full.clone() };
        for (ring, clean) in [(full, false), (lowered, true)] {
            let label = format!("48T ring (addendum {}) / 18T pinion", ring.addendum);
            let m = mesh(&pinion, &ring).unwrap();
            assert_eq!(m.warnings.is_empty(), clean, "{label}: {:?}", m.warnings);
            assert!((m.center_distance - 15.0).abs() < 1e-12);
            let a = m.center_distance;
            let s1 = gear_shape(&pinion, [0.0, 0.0]);
            let s2 = gear_shape(&ring, [a, 0.0]);
            let pitch = 2.0 * PI / 18.0;
            let phase = m.phase.to_radians();
            assert_runs_together(&label, &s1, &s2, 30, |i| {
                let t = pitch * i as f64 / 30.0;
                (Pose { c: [0.0, 0.0], rot: t }, Pose { c: [a, 0.0], rot: phase + m.ratio * t })
            }, m.backlash + 0.05);

            // The ring can drive too, with the pinion placed at +X inside it.
            let m = mesh(&ring, &pinion).unwrap();
            let s1 = gear_shape(&ring, [0.0, 0.0]);
            let s2 = gear_shape(&pinion, [a, 0.0]);
            let pitch = 2.0 * PI / 48.0;
            let phase = m.phase.to_radians();
            assert_runs_together(&format!("{label}, ring driving"), &s1, &s2, 30, |i| {
                let t = pitch * i as f64 / 30.0;
                (Pose { c: [0.0, 0.0], rot: t }, Pose { c: [a, 0.0], rot: phase + m.ratio * t })
            }, m.backlash + 0.05);
        }
    }

    #[test]
    fn rack_and_pinion_mesh() {
        for (pinion, label) in [(spec(1.0, 20), "rack + 20T"), (GearSpec { profile_shift: 0.3, ..spec(1.0, 14) }, "rack + shifted 14T")] {
            let rack = RackSpec { teeth: 10, ..Default::default() };
            let m = mesh_rack(&pinion, &rack).unwrap();
            assert!(m.warnings.is_empty(), "{label}: {:?}", m.warnings);
            let p = PI;
            let x0 = 4.0 * p;
            let a = m.center_distance;
            let loops = rack_outline(&rack).unwrap();
            let rack_shape = Shape { pts: polygon(&loops[0], 0.02), outside: false, region: Region::Below(1.3) };
            let pin = gear_shape(&pinion, [x0, a]);
            let pitch = 2.0 * PI / pinion.teeth as f64;
            let phase = m.phase.to_radians();
            assert_runs_together(label, &pin, &rack_shape, 30, |i| {
                let t = pitch * i as f64 / 30.0;
                (Pose { c: [x0, a], rot: phase + t }, Pose { c: [m.ratio * t / (2.0 * PI), 0.0], rot: 0.0 })
            }, m.backlash + 0.05);
        }
    }

    #[test]
    fn centre_distance_and_ratio() {
        let m = mesh(&spec(1.5, 20), &spec(1.5, 31)).unwrap();
        assert!((m.center_distance - 1.5 * 51.0 / 2.0).abs() < 1e-12);
        assert!((m.ratio + 20.0 / 31.0).abs() < 1e-12);
        assert!((m.operating_pressure_angle - 20.0).abs() < 1e-9);
        assert!((m.backlash - 0.1).abs() < 1e-12);
        assert!(m.contact_ratio > 1.5 && m.contact_ratio < 1.8, "{}", m.contact_ratio);

        let beta = 15f64.to_radians();
        let h1 = GearSpec { helix_angle: 15.0, ..spec(1.0, 30) };
        let h2 = GearSpec { helix_angle: -15.0, ..spec(1.0, 45) };
        let m = mesh(&h1, &h2).unwrap();
        assert!((m.center_distance - 75.0 / (2.0 * beta.cos())).abs() < 1e-12);
        assert!((m.ratio + 30.0 / 45.0).abs() < 1e-12);

        let ring = GearSpec { internal: true, addendum: 0.8, ..spec(1.0, 48) };
        let m = mesh(&spec(1.0, 18), &ring).unwrap();
        assert!((m.center_distance - 15.0).abs() < 1e-12);
        assert!((m.ratio - 18.0 / 48.0).abs() < 1e-12);

        let m = mesh_rack(&GearSpec { profile_shift: 0.2, ..spec(2.0, 15) }, &RackSpec { module: 2.0, ..Default::default() }).unwrap();
        assert!((m.center_distance - (15.0 + 0.4)).abs() < 1e-12);
        assert!((m.ratio - PI * 30.0).abs() < 1e-12);
    }

    #[test]
    fn mismatched_gears_are_rejected() {
        let g = spec(1.0, 20);
        assert!(mesh(&g, &spec(1.5, 30)).is_err(), "module");
        assert!(mesh(&g, &GearSpec { pressure_angle: 25.0, ..spec(1.0, 30) }).is_err(), "pressure angle");
        let h = GearSpec { helix_angle: 20.0, ..spec(1.0, 30) };
        assert!(mesh(&h, &h).is_err(), "external pair with the same hand");
        assert!(mesh(&h, &GearSpec { helix_angle: -20.0, ..h.clone() }).is_ok());
        let ring = GearSpec { internal: true, ..spec(1.0, 60) };
        assert!(mesh(&ring, &ring).is_err(), "two rings");
        assert!(mesh(&h, &GearSpec { helix_angle: -20.0, ..ring.clone() }).is_err(), "internal pair of opposite hand");
        assert!(mesh(&h, &GearSpec { helix_angle: 20.0, ..ring.clone() }).is_ok());
        assert!(mesh(&spec(1.0, 70), &ring).is_err(), "ring smaller than pinion");
        assert!(mesh_rack(&g, &RackSpec { module: 2.0, ..Default::default() }).is_err());
        assert!(mesh_rack(&h, &RackSpec { helix_angle: 20.0, ..Default::default() }).is_err());
        assert!(mesh_rack(&ring, &RackSpec::default()).is_err());
    }

    #[test]
    fn interference_is_reported() {
        // A 9T pinion without shift jams against a 40T gear (its flank roots are not undercut).
        let m = mesh(&spec(1.0, 9), &spec(1.0, 40)).unwrap();
        assert!(m.warnings.iter().any(|w| w.contains("interference")), "{:?}", m.warnings);
        // Too small a tooth difference in an internal pair.
        let m = mesh(&spec(1.0, 40), &GearSpec { internal: true, ..spec(1.0, 44) }).unwrap();
        assert!(m.warnings.iter().any(|w| w.contains("interference")), "{:?}", m.warnings);
    }
}
