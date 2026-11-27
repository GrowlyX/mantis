# The Mantis design format

A design is parameters, parts and an assembly. Lengths are millimetres and angles degrees. Any number may instead be a string starting with `=`, worked out from the parameters: `"=wall * 2"`, `"=pitch_d / 2 + 0.2"`, `"=360 / teeth"`, `"=1 in"`. Units after a number convert it (mm, cm, m, in, ft, deg, rad, turn). Functions: sin cos tan (degrees), asin acos atan atan2, sqrt abs min max floor ceil round pow hypot clamp; constants pi, tau.

Make a parameter for every size someone may want to change, and use it everywhere it matters, so one change moves the whole design consistently.

## Parts

```json
{"id": "arm-link", "name": "Upper arm", "material": "PETG", "color": "#2a6fdb", "process": "print_3d",
 "why": "carries the elbow servo 120 mm from the shoulder",
 "features": [ ... ]}
```
Materials: PLA, PETG, ABS, ASA, TPU, Resin, Nylon PA12, Aluminium 6061, Anodized aluminium, Stainless steel 304, Brass, Acrylic, Plywood. `process` (print_3d, cnc, laser_cut) follows from the material when left out.

A part is one solid built by its features in order. Each feature has a `type` and an `id` (letters, digits, - and _), and `"suppressed": true` skips it. Solid features take `operation`: `join` (add, the default), `cut`, `intersect` or `new` (start again from this).

### sketch
A drawing on a plane, for extrude and revolve. Closed shapes are regions; lines, arcs and open splines are joined end to end into closed shapes; a shape inside another is a hole in it. `"construction": true` leaves an item out.
```json
{"type": "sketch", "id": "s1", "plane": "xy", "entities": [
  {"type": "rect", "c": [0, 0], "w": 40, "h": 20, "r": 3, "angle": 0},
  {"type": "circle", "c": [10, 0], "d": 6},
  {"type": "slot", "a": [-12, 0], "b": [-4, 0], "w": 4},
  {"type": "ngon", "c": [0, 0], "d": 8, "n": 6, "angle": 0},
  {"type": "polygon", "points": [[0, 0], [10, 0], [5, 8]]},
  {"type": "line", "a": [0, 0], "b": [10, 0]},
  {"type": "arc", "c": [0, 0], "r": 5, "start": 0, "end": 90},
  {"type": "arc3", "a": [10, 0], "m": [7, 7], "b": [0, 10]},
  {"type": "spline", "points": [[0, 0], [5, 3], [10, 0]], "closed": false}
]}
```
Planes: `"xy"`, `"xz"`, `"yz"`, `"-xy"` (and so on: facing the other way), `{"plane": "xy", "offset": 12}`, or `{"origin": [x, y, z], "normal": [x, y, z], "x": [x, y, z]}`. Plane coordinates: on xy, u = x and v = y, normal +z. On xz, u = x and v = z, normal -y. On yz, u = y and v = z, normal +x.

### extrude
```json
{"type": "extrude", "id": "e1", "sketch": "s1", "distance": 8, "extent": "distance", "start": 0, "regions": [0, 2], "operation": "join"}
```
`extent`: `distance` (along the plane's normal; negative goes the other way), `symmetric` (distance in all, half each side), `through` (right through the part both ways: for cuts). `regions` picks regions by number (from 0, in drawing order); all when left out.

### revolve
```json
{"type": "revolve", "id": "r1", "sketch": "s1", "axis": [[0, 0], [0, 1]], "angle": 360}
```
The axis is two points in the sketch's plane coordinates. Draw the half-section on one side of it.

### hole
Drilled into the part from a plane, against the plane's normal (so a hole on `{"plane": "xy", "offset": 10}` goes down from z = 10).
```json
{"type": "hole", "id": "h1", "plane": {"plane": "xy", "offset": "=thick"}, "at": [[10, 10], [-10, 10]], "d": 3.4,
 "depth": 8, "counterbore": {"d": 6.5, "depth": 3.4}, "countersink": {"d": 6.5, "angle": 90}, "thread": "M3"}
```
No `depth` means through. Screw clearance: M2 2.4, M2.5 2.9, M3 3.4, M4 4.5, M5 5.5. Holes for self-tapping into plastic: about 0.85 × thread. Heat-set inserts M3: 4.0 to 4.2 mm, 5 to 6 mm deep. Bearing seats: the bearing's outside diameter plus 0.05 to 0.1 mm printed.

### fillet, chamfer
```json
{"type": "fillet", "id": "f1", "edges": "|z", "r": 2}
{"type": "chamfer", "id": "c1", "edges": ">z", "d": 0.6}
```
Edge selectors: `"all"`; tokens that must all hold: `|z` (straight edges parallel to z), `#z` (edges lying across z, in a plane square to it), `>z` / `<z` (on the part's highest / lowest z), `line`, `curved`, `closed`; an object of tests: `{"parallel": "x", "across": "z", "max": "z", "min": "y", "z": 10, "inside": {"min": [..], "max": [..]}, "near": {"point": [x, y, z], "r": 1}, "line": true, "closed": true, "minLength": 2, "maxLength": 50}`; a list of edge numbers; or a list of selectors (any may match).

### shell
```json
{"type": "shell", "id": "sh", "thickness": 1.6, "open": ">z"}
```
Hollows the part; `open` chooses faces left open. Face selectors: `>z` `<z` (the flat face at the highest / lowest z), `+z` `-z` (flat faces facing that way), `|z` (faces standing parallel to z), `plane`, `cylinder`, `cone`, `sphere`, `torus`, `freeform`, or `{"facing": "+x", "kind": "plane", "z": 3, "near": {"point": [..], "r": 1}, "minArea": 10, "maxArea": 100}`, numbers, or a list.

### primitive
```json
{"type": "primitive", "id": "p1", "shape": "box", "min": [0, 0, 0], "max": [20, 10, 5]}
{"type": "primitive", "id": "p2", "shape": "cylinder", "d": 8, "h": 20, "at": [0, 0, 0], "axis": [0, 0, 1], "d2": 6}
{"type": "primitive", "id": "p3", "shape": "sphere", "d": 10, "at": [0, 0, 5]}
```

### gear
An involute gear. One tooth points along the plane's u axis (turned by `angle`), centred on `at`.
```json
{"type": "gear", "id": "g", "plane": "xy", "at": [0, 0], "angle": 0, "thickness": 8,
 "gear": {"module": 1.5, "teeth": 24, "pressure_angle": 20, "helix_angle": 0, "profile_shift": 0, "backlash": 0.05, "bore": 5, "internal": false, "rim": 4.5}}
```
Pitch diameter = module × teeth (÷ cos helix). Gears that mesh share module and pressure angle. Helical gears that mesh have opposite helix angles (an internal pair the same). Below about 17 teeth at 20° a gear undercuts: use a positive `profile_shift` (about 0.3 to 0.5) or more teeth. `internal: true` makes a ring gear: teeth inward, `rim` of material outside them. For printed gears use module 1 or more, backlash 0.1 to 0.2, and 20° pressure angle. A gear feature can be the part's first feature; add hubs, set screws and spokes with later features.

### rack
```json
{"type": "rack", "id": "rk", "plane": "xy", "at": [0, 0], "angle": 0, "thickness": 8,
 "rack": {"module": 1.5, "teeth": 20, "pressure_angle": 20, "backlash": 0.05, "height": 6}}
```
The pitch line runs along u from the first tooth at `at`, teeth towards +v.

### pattern, mirror
```json
{"type": "pattern", "id": "holes", "features": ["h1"], "circular": {"origin": [0, 0, 0], "axis": [0, 0, 1], "count": 6, "angle": 360}}
{"type": "pattern", "id": "ribs", "features": ["rib"], "linear": {"direction": [1, 0, 0], "count": 4, "spacing": 12}}
{"type": "mirror", "id": "m", "features": ["boss"], "origin": [0, 0, 0], "normal": [1, 0, 0]}
```
They repeat the named features (as each one was: a cut stays a cut), or the whole part when `features` is left out. Fillets, shells and moves cannot be repeated; repeat the features that make shapes and round afterwards.

### move
```json
{"type": "move", "id": "mv", "translate": [0, 0, 5], "rotate": {"axis": [0, 0, 1], "angle": 90, "origin": [0, 0, 0]}}
```

## Assembly

The top-level assembly places occurrences of parts (`part:<id>`) and of the circuit board (`pcb:main`). Everything is shown relative to the board, so if the board is an occurrence, the rest is placed round it; without one, the assembly's origin is the board's bottom-left corner on its top face.

```json
{"id": "base", "component": "part:base-plate", "grounded": true, "at": [0, 0, 0], "rotate": [0, 0, 0]}
```
`rotate` is turns about fixed x, then y, then z. Grounded occurrences stay where they are placed; everything else should be placed by a joint.

### Joints
A joint holds an anchor (a point, an axis and optionally an x direction, in that occurrence's own part coordinates) on occurrence `b` onto an anchor on occurrence `a`, axes together, then moves `b` by the joint's values.
```json
{"id": "shoulder", "kind": "revolute",
 "a": {"occurrence": "base", "origin": [0, 0, 40], "axis": [0, 1, 0]},
 "b": {"occurrence": "upper-arm", "origin": [0, 0, 0], "axis": [0, 1, 0]},
 "values": [30], "limits": [-90, 90], "effort": 1.2, "velocity": 300, "flip": false}
```
Kinds and their values: `rigid` (none), `revolute` (angle), `slider` (distance along the axis), `cylindrical` (angle, distance), `ball` (x, y, z turns), `planar` (x, y in the plane square to the axis, then angle). `flip` turns b's axis to face against a's (faces pressed together). `effort` (N·m or N) and `velocity` (°/s or mm/s) go to simulators: take them from the servo or motor chosen.

The parent of each joint should be `a` and the moving part `b`. Joints placing occurrences form a tree from the grounded ones; a joint between two occurrences already placed closes a loop and is only checked.

### Links
One joint's first value follows another's: `follower = ratio × leader + offset`.
```json
{"id": "drive", "kind": "gear", "leader": "motor-shaft", "follower": "output-shaft", "ratio": "=-12 / 36"}
```
Kinds: `gear` (degrees per degree; negative for an external pair), `rack_pinion` (mm per degree: π × pitch diameter ÷ 360), `screw` (mm per degree: lead ÷ 360), `ratio` (belts, pulleys, linkages). For gears and racks, let `mesh_gears` make the link: it also sets the centre distance and the tooth phase.

## A gearbox, start to finish

1. Parameters: `module` 1.5, `z1` 12, `z2` 36, `face` 8.
2. Parts: `pinion` with a gear feature `{"module": "=module", "teeth": "=z1", "bore": 3, "profile_shift": 0.4}`; `wheel` with `{"module": "=module", "teeth": "=z2", "bore": 5}`; `frame` with its plate, bosses and bearing holes.
3. Occurrences: frame (grounded), pinion, wheel.
4. Joints: `motor` revolute from frame to pinion at the pinion's centre; `out` revolute from frame to wheel near where it should be.
5. `mesh_gears {a: "pinion", b: "wheel"}` moves the wheel's axle to the exact centre distance and links `out` to `motor` with ratio -1/3 and the right phase.
6. `drive {values: {"motor": 45}}` and `view` to see it turn; `check` for problems; `export {format: "urdf"}` for a simulator; `commit {message: "First gearbox"}`.

## Working well
- Build up a part a feature at a time and look at the result; a failing feature names itself.
- Leave 0.2 to 0.3 mm of clearance where printed parts slide or turn, 0.1 to 0.2 mm of backlash on printed gears, and a chamfer where parts go together.
- Use real hardware: pick the servo, motor, bearing and screws, make the holes and seats to their datasheets, and say what to buy.
- Commit at each milestone with a message that says what changed and why.
