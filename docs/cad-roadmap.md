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
- ✅ Constraint solver (`solve.rs`): coincident, horizontal/vertical, parallel, perpendicular, collinear, equal, tangent, concentric, point on curve, midpoint, symmetric, fix, and driving dimensions (distance, horizontal/vertical distance, length, radius, diameter, angle, arc length) with expressions. Levenberg–Marquardt with exact derivatives and least-change steps; degrees of freedom and free points from the Jacobian's rank; redundant and conflicting constraints named. Dragging solves with a soft goal.
- ⬜ Constructive placement before the numeric solve (SolidCraft: loci and rigid clusters), for very large sketches.
- ⬜ Trim, extend, offset, sketch fillets and chamfers, projection of edges, text, conics, ellipses.

## Solid modelling (40)
- ✅ Extrude (distance, symmetric, through), revolve, hole (counterbore, countersink, thread callout), fillet, chamfer, shell, primitives, linear and circular patterns, mirror, move; edge and face selectors.
- 🟡 Booleans between parts (each part is one solid today).
- ✅ Sweep (along a helix, a sketch's lines and arcs, or points; rings as tubes) and loft.
- ⬜ Draft, modelled threads, split, combine, thicken, face offset and replace.
- ⬜ Topological naming: features referring to faces and edges created by earlier features, stable across edits (SolidCraft's face attachments).

## Gears, pulleys and power transmission
- ✅ Involute spur, helical and internal gears with profile shift and backlash; racks; validation for undercut and pointed teeth.
- ✅ Meshing: exact centre distance (including shifted pairs), ratio direction and tooth phase found from the real outlines.
- ✅ Straight bevel gears, worms and worm wheels, timing pulleys (GT2, GT2-3, HTD3, HTD5, T2.5, T5, MXL, flat) and belts, all linked by `mesh_gears`.
- ⬜ Spiral bevels, throated worm wheels, splined shafts (`shaft_spline.*`), cycloidal drives.

## Assembly joints and motion (22 + 13)
- ✅ Rigid, revolute, slider, cylindrical, ball and planar joints with limits, effort and speed; gear, rack-and-pinion, screw and ratio links; loops checked.
- 🟡 Driving joints (values kept in the design); no animation timeline yet.
- ✅ Loop solving: passive joints close four-bars, slider-cranks, parallelograms, branch kept, nearest pose when out of reach; mobility counted.
- ⬜ Joint limits found from contact, motion studies with plots and traces, interference over a whole motion, contact sets, cams.

## Robots
- ✅ URDF and MJCF with meshes, masses and inertia, couplings as mimic or equality constraints.
- ⬜ Actuator models from the chosen servos and motors (stall torque, speed, gearing) feeding effort and velocity automatically; sensors as frames; a simulation run inside Mantis (the gravity test's rapier world extended with joints and motors).

## Inspect (30)
- ✅ Volume, mass and size per part; positions of occurrences.
- ✅ Interference between posed parts.
- ⬜ Measurement between features, sections, centre of mass of the whole product, clearance checks.

## Sheet metal (20), plastic parts (8), surfaces (22)
- ✅ Sheet metal (`sheet.rs`): base flange from an outline, edge flanges up or down at any angle, hems, nested flanges, corner reliefs, bend allowance and deduction by K-factor, flat pattern and DXF with bend lines.
- ⬜ Sheet-metal arcs in outlines, louvres and forms; plastic-part features (bosses, ribs, snap fits, lips); surfaces.

## Files (31)
- ✅ STEP per part, STL per link, URDF, MJCF, the design as files.
- ⬜ STEP assemblies, 3MF, GLB, STEP and mesh import as base features, DXF of flat parts.

## Drawings (139)
- ⬜ Dimensioned 2D drawings of parts for machining quotes.

## The app
- ✅ Design parts appear in the 3D view with the board and any CAD program's parts, and go through the same checks, gravity test and exports.
- ✅ The Design tab: browser of parameters, parts and features in build order, assembly and versions; inspector with in-place editing (numbers or expressions), joint sliders, sketch constraint state and editable dimensions, suppress, reorder, delete, materials, version diff and restore; timeline strip; add-feature menu; export menu.
- ⬜ Drawing sketches by hand in the 3D view, picking faces and edges for features, a motion timeline.
