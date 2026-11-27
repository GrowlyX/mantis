# Mantis CAD: rebuilding SolidCraft's capabilities natively

Mantis grows its own parametric CAD platform on the Mantis design format (`crates/mantis-design`), building SolidCraft's capabilities one area at a time instead of embedding SolidCraft. [SolidCraft](https://github.com/tangency-labs/solidcraft) (Apache-2.0) is the reference for what a complete platform does and how it behaves. Its kernel, SolidCore, is not ported: Mantis builds on OpenCascade through `cadrum`. SolidCraft's headless CLI builds on macOS (`cargo build --release -p solidcraft-cli`) and can be used as an oracle to compare volumes and mass properties of the same part.

Status: ✅ in Mantis, 🟡 partly, ⬜ not yet.

## Format and foundations
- ✅ Design format with parameters, parts, assemblies and the PCB, as diff-friendly files (`mantis.json`, `parts/`, `assemblies/`, `pcbs/`, `programs/`).
- ✅ Unit-aware expressions over parameters, with circular references found and named.
- ✅ Versions in the store: commit, log, engineering diff, checkout; contents stored once by hash.
- ⬜ Branches and merging two people's changes to one design.
- ⬜ Configurations (SolidCraft `config.*`): named sets of parameter values and suppressed features.
- ⬜ Nested assemblies (`assembly:<id>` occurrences) and more than one PCB.

## Sketch (SolidCraft: 155 commands)
- ✅ Lines, arcs (centre and three-point), circles, rectangles with rounded corners, slots, regular polygons, polygons, splines; construction geometry; regions and holes found automatically.
- ⬜ Constraint solver: coincident, horizontal/vertical, parallel, perpendicular, tangent, equal, concentric, symmetric, fix, and driving dimensions (SolidCraft: loci and rigid-cluster construction, then Levenberg–Marquardt, with remaining degrees of freedom from the Jacobian's rank). This is the next large piece: sketches become constraint systems instead of placed coordinates.
- ⬜ Trim, extend, offset, sketch fillets and chamfers, projection of edges, text, conics, ellipses.

## Solid modelling (40)
- ✅ Extrude (distance, symmetric, through), revolve, hole (counterbore, countersink, thread callout), fillet, chamfer, shell, primitives, linear and circular patterns, mirror, move; edge and face selectors.
- 🟡 Booleans between parts (each part is one solid today).
- ⬜ Sweep and loft as features (the kernel has both; the program API already uses them), draft, modelled threads, split, combine, thicken, face offset and replace.
- ⬜ Topological naming: features referring to faces and edges created by earlier features, stable across edits (SolidCraft's face attachments).

## Gears, pulleys and power transmission
- ✅ Involute spur, helical and internal gears with profile shift and backlash; racks; validation for undercut and pointed teeth.
- ✅ Meshing: exact centre distance (including shifted pairs), ratio direction and tooth phase found from the real outlines.
- ⬜ Bevel and worm gears, timing pulleys and belts (SolidCraft `pulley.*`), splined shafts (`shaft_spline.*`), cycloidal drives.

## Assembly joints and motion (22 + 13)
- ✅ Rigid, revolute, slider, cylindrical, ball and planar joints with limits, effort and speed; gear, rack-and-pinion, screw and ratio links; loops checked.
- 🟡 Driving joints (values kept in the design); no animation timeline yet.
- ⬜ Loop solving (four-bar linkages), joint limits found from contact, motion studies with plots and traces, interference over a motion, contact sets, cams.

## Robots
- ✅ URDF and MJCF with meshes, masses and inertia, couplings as mimic or equality constraints.
- ⬜ Actuator models from the chosen servos and motors (stall torque, speed, gearing) feeding effort and velocity automatically; sensors as frames; a simulation run inside Mantis (the gravity test's rapier world extended with joints and motors).

## Inspect (30)
- ✅ Volume, mass and size per part; positions of occurrences.
- ⬜ Interference between posed parts, measurement between features, sections, centre of mass of the whole product, clearance checks.

## Sheet metal (20), plastic parts (8), surfaces (22)
- ⬜ All. Plastic-part features (bosses, ribs, snap fits, lips) come first, since printed enclosures need them.

## Files (31)
- ✅ STEP per part, STL per link, URDF, MJCF, the design as files.
- ⬜ STEP assemblies, 3MF, GLB, STEP and mesh import as base features, DXF of flat parts.

## Drawings (139)
- ⬜ Dimensioned 2D drawings of parts for machining quotes.

## The app
- ✅ Design parts appear in the 3D view with the board and any CAD program's parts, and go through the same checks, gravity test and exports.
- ⬜ A feature tree and parameter panel, sketch editing by hand, joint sliders and a motion timeline.
