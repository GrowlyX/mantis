//! The typed tools Claude edits a board through.
//!
//! Claude never writes netlists, coordinates into files, or pin numbers as
//! free text. Each tool call is validated here and becomes one undoable edit.

use crate::session::Session;
use anyhow::{Context, Result, anyhow, bail};
use mantis_core::board::{Hold, Layer, MechKind, Mechanical, MountHole, NetKind, ScrewHead, Waiver};
use mantis_core::check::Severity;
use mantis_core::geom::{Pt, mm, to_mm};
use mantis_core::mech::{self, ButtonCap, CasePart, CaseStyle, Datum, EnclosureSpec, Fabrication, LidHole, PartOf, Process, Profile, Solid, WallOpening};
use mantis_core::parts::PinKind;
use mantis_core::wires::{Wire, WireEnd};
use mantis_core::{blocks, place, route};
use mantis_fab::{ExportOptions, bom, export_pcbway, pricing};
use serde_json::{Value, json};
use std::path::PathBuf;

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "input_schema": {"type": "object", "properties": properties, "required": required, "additionalProperties": false},
    })
}

/// Tool definitions, in a fixed order so the request prefix stays cacheable.
pub fn definitions() -> Vec<Value> {
    let num = |d: &str| json!({"type": "number", "description": d});
    let text = |d: &str| json!({"type": "string", "description": d});
    vec![
        tool("get_board", "Read the current board: size, blocks, every component with its part, position and nets, and the check summary. Call this before editing and whenever you are unsure of the current state.", json!({}), &[]),
        tool("list_blocks", "List the circuit blocks you can add, with each block's parameters and placement notes.", json!({}), &[]),
        tool(
            "search_parts",
            "Find real, orderable parts. Returns matches from the built-in library and from the LCSC catalogue (hundreds of thousands of parts), each with its LCSC code, price and stock. Search by part number when you know it (INMP441, RP2040, TP4056); otherwise by a few descriptive words. Any result can be placed with add_part.",
            json!({"query": text("Part number, or a few words: value, package, function")}),
            &["query"],
        ),
        tool(
            "get_part",
            "Read one part before using it: every pin with its pad number and role, the body size, the pad extent, price and stock. Always call this before add_part or connect for a part you have not read, so pin names come from data and not memory.",
            json!({"part": text("LCSC code such as C25744, or a library part number")}),
            &["part"],
        ),
        tool(
            "add_part",
            "Place one part on the board. Use this to build any circuit the blocks do not cover. Coordinates are a first guess; auto_place can tidy them. Routing is cleared.",
            json!({
                "part": text("LCSC code such as C25744, or a library part number"),
                "x_mm": num("X of the part origin"), "y_mm": num("Y of the part origin"),
                "rotation": {"type": "integer", "description": "Degrees counter-clockwise; multiples of 90"},
                "connections": {"type": "object", "description": "Optional pin name to net name map, e.g. {\"VDD\": \"+3V3\", \"GND\": \"GND\"}", "additionalProperties": {"type": "string"}},
                "why": text("One sentence: what this part does in the circuit and where its value comes from"),
            }),
            &["part", "x_mm", "y_mm", "why"],
        ),
        tool(
            "connect",
            "Join pins into a net. Creates the net if needed. Declare supply rails and ground with kind and volts so the checks can test voltages. Routing is cleared.",
            json!({
                "net": text("Net name, e.g. +3V3, GND, I2S_SCK"),
                "pins": {"type": "array", "items": {"type": "string"}, "description": "Pins as REF.PIN, e.g. [\"U1.VDD\", \"C3.1\"]"},
                "kind": {"type": "string", "enum": ["signal", "power", "ground"]},
                "volts": num("Nominal voltage of a power net"),
            }),
            &["net", "pins"],
        ),
        tool(
            "read_datasheet",
            "Read the manufacturer's datasheet for a part and get back the pages that match what you are looking for. Use it whenever a fact matters and the pin table alone does not settle it: pin functions and order, absolute maximum ratings, the recommended application circuit, required external parts, timing, mechanical dimensions. Quote the page you relied on in the part's `why`.",
            json!({"part": text("LCSC code or part number of a part already loaded with get_part"), "find": text("Words to look for, e.g. 'pin description', 'absolute maximum', 'typical application', 'recommended land pattern'")}),
            &["part", "find"],
        ),
        tool(
            "add_mechanical",
            "Add something that is part of the product but not soldered to this board, so it is drawn and checked for clearance: a display module that plugs into a header, a battery on a lead, a speaker, a standoff-mounted panel. Prefer a real soldered part with add_part when one exists; use this for items that connect through a header, socket or cable.",
            json!({
                "name": text("Short unique name, e.g. Display, Battery"),
                "kind": {"type": "string", "enum": ["display", "battery", "generic"]},
                "x_mm": num("Centre X on the board"), "y_mm": num("Centre Y on the board"),
                "width_mm": num("Size along X before rotation"), "length_mm": num("Size along Y before rotation"), "thickness_mm": num("Thickness"),
                "gap_mm": num("Air gap between the board surface and the item's near face, e.g. the height of the socket or standoff it sits on"),
                "side": {"type": "string", "enum": ["top", "bottom"]},
                "rotation": {"type": "integer", "description": "Degrees; multiples of 90"},
                "attached_to": text("Reference designator of the header or connector it plugs into, if any"),
                "held_by": {"type": "object", "description": "What fixes it in place when it is not plugged into a connector, e.g. a battery stuck to the tray floor. It must touch what it is held to (within 1 mm).", "properties": {"to": text("`board`, or an enclosure piece by name: Tray, Lid, or a custom part"), "with": text("The means, e.g. double-sided foam tape, VHB tape, hot glue, a cable tie, two M2 screws")}, "required": ["to", "with"], "additionalProperties": false},
                "part": text("What to buy: part number, LCSC code, or a precise description with its dimensions source"),
                "why": text("One sentence on its role and where the dimensions come from"),
            }),
            &["name", "kind", "x_mm", "y_mm", "width_mm", "length_mm", "thickness_mm", "gap_mm", "part", "why"],
        ),
        tool(
            "add_mount_hole",
            "Add a mounting hole sized for a metric screw, and optionally the screw itself. The hole is drilled in the fab files and the head area is kept clear of parts and copper. Countersunk heads sit flush and need a countersink requested from the fab.",
            json!({
                "name": text("Short unique name, e.g. H1"),
                "x_mm": num("Hole centre X"), "y_mm": num("Hole centre Y"),
                "screw": {"type": "string", "enum": ["M1.6", "M2", "M2.5", "M3", "M4", "M5", "M6"]},
                "head": {"type": "string", "enum": ["pan", "countersunk", "socket", "none"], "description": "Head style; none for a bare hole"},
                "length_mm": num("Screw length under the head; defaults to 6"),
                "side": {"type": "string", "enum": ["top", "bottom"], "description": "Side the head is on"},
            }),
            &["name", "x_mm", "y_mm", "screw", "head"],
        ),
        tool(
            "set_enclosure",
            "Declare the product's enclosure. You state the design intent here (style, wall, materials, fasteners, openings) and the pieces are generated from the board, so they always fit it: the cavity follows the board outline, the lid height follows the tallest part or the display face, bosses and posts land on the mounting holes, wall openings follow connectors at the board edge, and a window is cut over any display. Call it again to change anything; the pieces regenerate. Requires mounting holes in the board (add_mount_hole) because the case screws pass through them. Returns the generated pieces, the hardware to buy, and any fit or process problems.",
            json!({
                "style": {"type": "string", "enum": ["shell", "sandwich", "none"], "description": "shell: tray with walls plus a lid, fully enclosed. sandwich: two flat plates on threaded spacers, sides open. none: remove the enclosure."},
                "wall_mm": num("Wall thickness (shell). Default 2"),
                "floor_mm": num("Floor or bottom plate thickness. Default 2"),
                "lid_mm": num("Lid or top plate thickness. Default 3"),
                "clearance_mm": num("Gap between board edge and inner wall. Default 0.5"),
                "standoff_mm": num("Least space under the board; grows by itself to fit a battery or parts underneath. Default 4"),
                "headroom_mm": num("Space above the tallest part when no display sets the lid height. Default 1"),
                "lid_screw_head": {"type": "string", "enum": ["socket", "pan", "countersunk"]},
                "bottom": {"type": "object", "description": "How the tray or bottom plate is made", "properties": {"process": {"type": "string", "enum": ["3d_print", "laser_cut", "cnc"]}, "material": text("e.g. PETG, PLA, resin, acrylic, plywood, aluminium 6061"), "color": text("e.g. black, white, clear, smoke, natural")}, "required": ["process", "material", "color"], "additionalProperties": false},
                "top": {"type": "object", "description": "How the lid or top plate is made. A laser-cut clear acrylic lid over a printed tray is a common mix.", "properties": {"process": {"type": "string", "enum": ["3d_print", "laser_cut", "cnc"]}, "material": text("Material"), "color": text("Colour")}, "required": ["process", "material", "color"], "additionalProperties": false},
                "window_inset_mm": num("How far the lid overlaps each edge of a display. Default 1.5"),
                "auto_openings": {"type": "boolean", "description": "Open the wall for every connector at the board edge. Default true"},
                "openings": {"type": "array", "description": "Extra wall openings for parts near an edge, e.g. a slide switch", "items": {"type": "object", "properties": {"refdes": text("Component"), "margin_mm": num("Clearance around it")}, "required": ["refdes"], "additionalProperties": false}},
                "lid_holes": {"type": "array", "description": "Holes through the lid: button caps, vents, light pipes. Buttons tall enough to reach the lid get one automatically.", "items": {"type": "object", "properties": {"refdes": text("Centre on this component"), "x_mm": num("Or a position"), "y_mm": num("Or a position"), "diameter_mm": num("Round hole"), "width_mm": num("Rectangular hole"), "length_mm": num("Rectangular hole")}, "additionalProperties": false}},
                "why": text("One or two sentences on the design intent"),
            }),
            &["style", "why"],
        ),
        tool("get_enclosure", "Read the generated enclosure: each piece with its size, volume, process and material, the declared button caps and custom parts, the hardware list, generator notes and problems.", json!({}), &[]),
        tool(
            "add_button_cap",
            "Make a pressable cap for one or more push buttons under the lid. Each cap is generated from its switch and the case, so it always fits: it rests on the actuator, comes up through its own hole in the lid (cut for you, with clearance), and a flange under the lid keeps it from falling out. Moving the button or changing the lid regenerates it. Call again for the same button to change its cap. If there is not enough height between the actuator and the lid for the flange, the lid is raised and a note says so; a socket lets the cap sit lower. Returns the regenerated pieces and any fit problems (a cap that runs into a lid post, the display or a neighbouring part).",
            json!({
                "buttons": {"type": "array", "items": {"type": "string"}, "description": "Reference designators of the buttons, e.g. [\"SW4\", \"SW5\"]"},
                "shape": {"type": "string", "enum": ["round", "rectangle"], "description": "Default round"},
                "diameter_mm": num("Round cap diameter. Default is sized from the switch body. 8 to 12 suits a thumb; 4 to 5 a recessed reset"),
                "width_mm": num("Rectangular cap width (along the board's X before the button's rotation)"),
                "length_mm": num("Rectangular cap length"),
                "corner_mm": num("Corner radius of a rectangular cap. Default 1"),
                "proud_mm": num("How far the top stands above the lid. Default 1. Use 0 for flush, negative to recess a button that must not be pressed by accident"),
                "flange_mm": num("How far the retaining flange reaches past the cap all round. Default 1"),
                "clearance_mm": num("Gap between cap and hole all round. Default 0.25, right for a printed cap"),
                "chamfer_mm": num("Bevel on the top edge. Default 0.4"),
                "socket_diameter_mm": num("Diameter of the switch's actuator, from its datasheet. With socket_depth_mm, cuts a socket under the cap that fits over the actuator so the cap stays centred"),
                "socket_depth_mm": num("How far the socket slips down over the actuator"),
                "actuator_height_mm": num("Height of the actuator's top above the board, from the datasheet, when it differs from the part's overall height"),
                "process": {"type": "string", "enum": ["3d_print", "cnc"], "description": "Default: as the lid, or 3D print when the lid is flat sheet"},
                "material": text("e.g. PETG, PLA, resin, aluminium 6061"),
                "color": text("e.g. red, white, black"),
                "why": text("What the button does for the user"),
            }),
            &["buttons", "why"],
        ),
        tool("remove_button_cap", "Remove the caps from these buttons. Each is left with a bare hole or none.", json!({"buttons": {"type": "array", "items": {"type": "string"}, "description": "Reference designators"}}), &["buttons"]),
        tool(
            "add_case_part",
            "Draw any mechanical part the product needs that no other tool makes: a knob, a light pipe, a battery cradle, a stand, feet, ribs, a bezel, a vent, a logo recess, a cable clip. A part is a stack of prisms: each solid is a 2D profile carried between two heights, either added or cut away (cuts always win over adds at the same height). With part_of `new` it becomes its own piece with its own STL; with `lid` or `tray` its solids are added to or cut from that piece, which is how you make a vent, a pocket, a rib or the hole a new part passes through. Positions are measured from `measured_from` (a component, off-board item or mounting hole, so the part follows it when it moves) or from the board's bottom-left corner. Heights are measured up from `z_from`; negative is below it. Call again with the same name to replace the part. Returns the regenerated pieces and reports any part that shares space with the case, another part, a component or an off-board item.",
            json!({
                "name": text("Short unique name, e.g. Volume knob"),
                "part_of": {"type": "string", "enum": ["new", "lid", "tray"], "description": "new: a separate piece. lid / tray: change that piece (the top or bottom plate in a sandwich case)"},
                "measured_from": text("Component, off-board item or mounting hole whose centre is the origin. Omit for the board's bottom-left corner"),
                "z_from": {"type": "string", "enum": ["board_top", "board_bottom", "lid_top", "lid_underside", "floor"], "description": "The height that z_mm is measured up from. floor is the inside face of the tray floor"},
                "solids": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "op": {"type": "string", "enum": ["add", "cut"]},
                            "shape": {"type": "string", "enum": ["circle", "rectangle", "polygon"]},
                            "diameter_mm": num("Circle diameter"),
                            "width_mm": num("Rectangle size along X"),
                            "length_mm": num("Rectangle size along Y"),
                            "corner_mm": num("Rectangle corner radius"),
                            "points_mm": {"type": "array", "description": "Polygon outline as [x, y] points, relative to this solid's centre", "items": {"type": "array", "items": {"type": "number"}}},
                            "x_mm": num("Centre, from the origin. Default 0"),
                            "y_mm": num("Centre, from the origin. Default 0"),
                            "rotation": num("Degrees counter-clockwise. Default 0"),
                            "z_mm": {"type": "array", "items": {"type": "number"}, "description": "[bottom, top] measured up from z_from"},
                        },
                        "required": ["op", "shape", "z_mm"],
                        "additionalProperties": false,
                    },
                },
                "held_by": {"type": "object", "description": "For a new piece that its shape alone does not keep in place, e.g. a stick-on foot or a glued bezel: what fixes it. It must touch what it is held to.", "properties": {"to": text("`board`, or an enclosure piece by name: Tray, Lid, or another custom part"), "with": text("The means, e.g. adhesive, a press fit, double-sided tape")}, "required": ["to", "with"], "additionalProperties": false},
                "process": {"type": "string", "enum": ["3d_print", "laser_cut", "cnc"], "description": "For a new piece. Default: as the lid or tray it sits nearest"},
                "material": text("Material for a new piece"),
                "color": text("Colour for a new piece"),
                "why": text("What the part is for"),
            }),
            &["name", "part_of", "z_from", "solids", "why"],
        ),
        tool("remove_case_part", "Remove a custom case part by name, including the material it added to or cut from the lid or tray.", json!({"name": text("Name given in add_case_part")}), &["name"]),
        tool(
            "add_wire",
            "Run a loose wire between two ends: a connector pin, an off-board item, or a fixed point. Its shape is found by physics: it drapes over parts, rests on the board or the case floor and stays inside the enclosure. Use one wire per conductor (for a battery, a red and a black). The checks report a wire that is pinched, too short, or would have to pass through the board; fix those by moving an end to the same side (move_component with side), adding waypoints, or making room.",
            json!({
                "name": text("Short unique name, e.g. BAT+"),
                "from": text("REF.PIN for a component pin (U4.1), item:NAME for an off-board item (item:Battery), or point:x,y,z in mm"),
                "to": text("Same forms as `from`"),
                "awg": {"type": "integer", "description": "Wire gauge, 18 to 30. Default 26"},
                "color": text("Insulation colour, e.g. red, black"),
                "length_mm": num("Cut length; omit for just enough with a little slack"),
                "waypoints": {"type": "array", "description": "Points to hold the wire at, in order, each [x, y, z] in mm with z from the board's top face", "items": {"type": "array", "items": {"type": "number"}}},
                "why": text("What the wire carries"),
            }),
            &["name", "from", "to", "why"],
        ),
        tool("remove_wire", "Remove a wire by name.", json!({"name": text("Wire name")}), &["name"]),
        tool("remove_mount_hole", "Remove a mounting hole by name.", json!({"name": text("Hole name")}), &["name"]),
        tool("remove_mechanical", "Remove an off-board item by name.", json!({"name": text("Name given in add_mechanical")}), &["name"]),
        tool("remove_component", "Remove one component. Routing is cleared.", json!({"refdes": text("Reference designator")}), &["refdes"]),
        tool(
            "set_pin_role",
            "Correct a pin's electrical role on an imported part when the inferred role is wrong, e.g. a regulator output that should be a power source. State the datasheet basis in `basis`.",
            json!({
                "refdes": text("Any component using the part"), "pin": text("Pin name"),
                "role": {"type": "string", "enum": ["power_in", "power_source", "input", "output", "io", "passive", "nc"]},
                "basis": text("Why, e.g. 'datasheet: pin 5 is the regulated output'"),
            }),
            &["refdes", "pin", "role", "basis"],
        ),
        tool(
            "auto_place",
            "Arrange components so they do not overlap and sit close to what they connect to. Pass refs to move only those and keep the rest fixed (place connectors and anything position-critical yourself first, then auto-place the others). Routing is cleared.",
            json!({"refs": {"type": "array", "items": {"type": "string"}, "description": "Reference designators to move; omit to move everything"}}),
            &[],
        ),
        tool(
            "add_block",
            "Add a circuit block at a position. Blocks connect to each other through shared net names (GND, VBUS, +3V3, IO4 and so on). Routing is cleared; run autoroute afterwards.",
            json!({
                "kind": text("Block kind from list_blocks"),
                "params": {"type": "object", "description": "Block parameters; omit a key to use its default"},
                "x_mm": num("Block origin X, millimetres from the board's left edge"),
                "y_mm": num("Block origin Y, millimetres from the board's bottom edge"),
                "why": text("One sentence on why the board needs this block"),
            }),
            &["kind", "x_mm", "y_mm", "why"],
        ),
        tool("remove_block", "Remove a block and every component it placed. Routing is cleared.", json!({"id": text("Block id from get_board")}), &["id"]),
        tool(
            "move_component",
            "Move or rotate one component. Routing is cleared; run autoroute afterwards.",
            json!({"refdes": text("Reference designator, e.g. R3"), "x_mm": num("New X"), "y_mm": num("New Y"), "rotation": {"type": "integer", "description": "Degrees counter-clockwise; multiples of 90"}, "side": {"type": "string", "enum": ["top", "bottom"], "description": "Which face of the board it is mounted on"}}),
            &["refdes", "x_mm", "y_mm"],
        ),
        tool(
            "set_board",
            "Change the board itself: outline size, corner radius, name, solder mask colour or surface finish. Omitted fields stay as they are.",
            json!({
                "width_mm": num("Outline width"), "height_mm": num("Outline height"), "corner_radius_mm": num("Corner radius"),
                "name": text("Board name"),
                "mask_color": {"type": "string", "enum": ["green", "black", "blue", "red", "white"]},
                "finish": {"type": "string", "enum": ["HASL lead-free", "HASL with lead", "ENIG"]},
            }),
            &[],
        ),
        tool(
            "set_intent",
            "Record what the board is for and its requirements. Do this once the user has confirmed them.",
            json!({"purpose": text("One sentence"), "requirements": {"type": "array", "items": {"type": "string"}}}),
            &["purpose", "requirements"],
        ),
        tool(
            "connect_pin",
            "Connect one component pin to a net, or disconnect it by passing an empty net. Use for wiring that no block covers. Routing is cleared.",
            json!({"refdes": text("Reference designator"), "pin": text("Pin name from inspect, e.g. IO4"), "net": text("Net name, or empty to disconnect")}),
            &["refdes", "pin", "net"],
        ),
        tool("inspect", "Explain one component or net in detail: the part, its pins and nets, why it is there, where its data came from, price and stock.", json!({"target": text("A reference designator such as U2, or a net name such as +3V3")}), &["target"]),
        tool("autoroute", "Route every net on two layers. Returns what routed and what did not. Always run the checks afterwards.", json!({}), &[]),
        tool("run_checks", "Run every verification tier and return the diagnostics. Export is blocked while any error is unwaived. Tier 8, fastening, is the gravity test; call gravity_test for its detail.", json!({}), &[]),
        tool(
            "gravity_test",
            "Simulate the assembled product under gravity to find anything that is not fastened. Every piece is a rigid body with its real shape: the board with its soldered parts, each enclosure piece, each screw and spacer, each off-board item, each cap and custom part. Things are joined only where something joins them: a screw to the piece or standoff its thread holds in, whatever that screw's head clamps, an item to the connector it is plugged into (attached_to) or to what it is stuck to (held_by). Everything else is held by shape alone or not at all. The board is held still and the product is turned six ways up; what is free to move, moves. Returns, for each body, how far it moved each way up and a verdict: held, rattles (captive with a little play, normal for a button cap), shifts (moves out of place inside the product) or falls_out. Fix anything that shifts or falls out, then run it again. It is a rigid-body simulation of gravity only: it says nothing about shock, vibration, or whether a press fit or adhesive is strong enough.",
            json!({}),
            &[],
        ),
        tool(
            "waive_check",
            "Record a decision to accept a failing check. Only do this when the user has agreed and given a reason.",
            json!({"check": text("Check id from run_checks"), "subject": text("Subject from run_checks"), "reason": text("Why it is acceptable")}),
            &["check", "subject", "reason"],
        ),
        tool("quote", "Cost the parts for a number of assembled boards from the stored distributor price ladders.", json!({"boards": {"type": "integer", "description": "How many boards"}}), &["boards"]),
        tool("refresh_prices", "Re-read price and stock for every part from the distributor. Takes a few seconds.", json!({}), &[]),
        tool(
            "export_pcbway",
            "Write the PCBWay order package: Gerber zip, drill files, BOM, centroid file and an order sheet. Fails while checks are failing.",
            json!({"boards": {"type": "integer", "description": "How many boards to price parts for"}}),
            &[],
        ),
        tool("undo", "Undo the last change to the board.", json!({}), &[]),
    ]
}

fn need_str<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v.get(k).and_then(Value::as_str).with_context(|| format!("missing string field `{k}`"))
}

/// What an item or part is fixed to, when the call says.
fn hold_from(v: &Value) -> Result<Option<Hold>> {
    match v.get("held_by") {
        Some(h) if h.is_object() => {
            let (to, with) = (need_str(h, "to")?.trim().to_string(), need_str(h, "with")?.trim().to_string());
            if to.is_empty() || with.is_empty() {
                bail!("held_by needs both what it is held to and what holds it");
            }
            Ok(Some(Hold { to, with }))
        }
        _ => Ok(None),
    }
}

/// The gravity test, as Claude needs to read it.
pub fn gravity_summary(s: &mut Session) -> Value {
    let Some(r) = s.gravity() else { return json!({"tested": false, "reason": "There is no enclosure and no off-board item, so nothing can come loose: everything is soldered to the board."}) };
    let ways: Vec<&str> = mantis_sim::WAYS.iter().map(|w| w.0).collect();
    let bodies: Vec<Value> = r
        .bodies
        .iter()
        .map(|b| {
            let moved: serde_json::Map<String, Value> = ways.iter().zip(b.moved).map(|(w, d)| (w.to_string(), json!((d as f64 * 10.0).round() / 10.0))).collect();
            json!({
                "body": b.name,
                "moves_with_it": b.with,
                "verdict": if b.anchor { "held still for the test" } else { match b.verdict { mantis_sim::Verdict::Held => "held", mantis_sim::Verdict::Rattles => "rattles", mantis_sim::Verdict::Shifts => "shifts", mantis_sim::Verdict::FallsOut => "falls_out" } },
                "moved_mm": moved,
                "finding": b.finding,
            })
        })
        .collect();
    let loose: Vec<&str> = r.loose().iter().map(|b| b.name.as_str()).collect();
    json!({"tested": true, "loose": loose, "bodies": bodies, "notes": r.notes, "limits": "Gravity only, rigid bodies, six orientations. Not shock, vibration, or the strength of tape, glue or a press fit."})
}

/// A list of names, given as an array or as one string.
fn string_list(v: &Value, k: &str) -> Result<Vec<String>> {
    let list: Vec<String> = match v.get(k) {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
        Some(Value::String(x)) => x.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
        _ => vec![],
    };
    if list.is_empty() {
        bail!("`{k}` must name at least one");
    }
    Ok(list)
}

/// How a fitted piece is made, when the call says; `None` leaves it to follow the case.
fn fab_override(v: &Value, allowed: &[&str]) -> Result<Option<Fabrication>> {
    let (process, material, color) = (v.get("process").and_then(Value::as_str), v.get("material").and_then(Value::as_str), v.get("color").and_then(Value::as_str));
    if process.is_none() && material.is_none() && color.is_none() {
        return Ok(None);
    }
    let process = match process.unwrap_or("3d_print") {
        p if !allowed.contains(&p) => bail!("process `{p}` does not suit this piece; use one of {}", allowed.join(", ")),
        "laser_cut" => Process::LaserCut,
        "cnc" => Process::Cnc,
        _ => Process::Print3d,
    };
    let material = material.map(String::from).unwrap_or_else(|| if process == Process::Cnc { "aluminium 6061" } else if process == Process::LaserCut { "acrylic" } else { "PETG" }.into());
    Ok(Some(Fabrication { process, material, color: color.unwrap_or("black").to_string() }))
}

fn need_num(v: &Value, k: &str) -> Result<f64> {
    v.get(k).and_then(Value::as_f64).filter(|n| n.is_finite()).with_context(|| format!("missing number field `{k}`"))
}

fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn check_summary(s: &mut Session) -> Value {
    let r = s.report();
    json!({"errors": r.errors(), "warnings": r.warnings(), "export_blocked": r.export_blocked()})
}

pub fn board_summary(s: &mut Session) -> Value {
    let b = &s.board;
    let components: Vec<Value> = b
        .components
        .iter()
        .map(|c| {
            let part = b.part_of(c);
            json!({
                "ref": c.refdes,
                "part": c.mpn,
                "value": part.map(|p| p.value.as_str()).unwrap_or(""),
                "x_mm": r2(to_mm(c.pos.x)),
                "y_mm": r2(to_mm(c.pos.y)),
                "rotation": c.rot,
                "side": format!("{:?}", c.side),
                "height_mm": part.map(|p| r2(to_mm(p.body.size[2]))),
                "block": c.block,
            })
        })
        .collect();
    let mechanicals: Vec<Value> = b
        .mechanicals
        .iter()
        .map(|m| json!({"name": m.name, "kind": format!("{:?}", m.kind), "x_mm": to_mm(m.pos.x), "y_mm": to_mm(m.pos.y), "size_mm": m.size.map(to_mm), "gap_mm": to_mm(m.gap), "side": format!("{:?}", m.side), "attached_to": m.attached_to, "part": m.part}))
        .collect();
    let holes: Vec<Value> = b.mount_holes.iter().map(|m| json!({"name": m.name, "screw": m.thread, "head": format!("{:?}", m.head), "x_mm": to_mm(m.pos.x), "y_mm": to_mm(m.pos.y), "length_mm": to_mm(m.length), "side": format!("{:?}", m.side)})).collect();
    let nets: Vec<Value> = b
        .nets
        .iter()
        .map(|(name, n)| {
            let pins: Vec<String> = b
                .components
                .iter()
                .flat_map(|c| {
                    let part = b.part_of(c);
                    let mut names: Vec<String> = c
                        .pins
                        .iter()
                        .filter(|(_, net)| *net == name)
                        .map(|(pad, _)| part.and_then(|p| p.pin(pad)).map(|p| p.name.clone()).unwrap_or_else(|| pad.clone()))
                        .collect();
                    names.dedup();
                    names.into_iter().map(move |p| format!("{}.{p}", c.refdes))
                })
                .collect();
            json!({"net": name, "kind": format!("{:?}", n.kind), "volts": n.voltage, "pins": pins})
        })
        .collect();
    let blocks: Vec<Value> = b.blocks.iter().map(|k| json!({"id": k.id, "kind": k.kind, "x_mm": to_mm(k.origin.x), "y_mm": to_mm(k.origin.y), "why": k.why})).collect();
    let (tracks, vias) = (b.tracks.len(), b.vias.len());
    let solved = mantis_core::wires::solve(b, mech::build(b).as_ref()).0;
    let wires: Vec<Value> = b.wires.iter().map(|w| json!({"name": w.name, "from": format!("{:?}", w.from), "to": format!("{:?}", w.to), "awg": w.awg, "color": w.color, "length_mm": solved.iter().find(|p| p.name == w.name).map(|p| r2(p.length))})).collect();
    let enclosure = b.enclosure.as_ref().map(|e| json!({"style": format!("{:?}", e.style), "bottom": format!("{} {} {}", e.bottom.process.label(), e.bottom.material, e.bottom.color), "top": format!("{} {} {}", e.top.process.label(), e.top.material, e.top.color), "detail": "call get_enclosure"}));
    let head = json!({
        "name": b.name,
        "purpose": b.intent.purpose,
        "requirements": b.intent.requirements,
        "size_mm": [to_mm(b.outline.w), to_mm(b.outline.h)],
        "layers": b.stackup.copper_layers,
        "mask": b.stackup.mask_color,
        "finish": b.stackup.finish,
        "fab": b.fab_profile,
    });
    let checks = check_summary(s);
    json!({"board": head, "blocks": blocks, "components": components, "off_board_items": mechanicals, "mount_holes": holes, "wires": wires, "enclosure": enclosure, "nets": nets, "routing": {"tracks": tracks, "vias": vias}, "checks": checks})
}

fn diagnostics(s: &mut Session) -> Value {
    let r = s.report();
    let list: Vec<Value> = r
        .diagnostics
        .iter()
        .map(|d| {
            json!({
                "tier": d.tier,
                "check": d.check,
                "severity": match d.severity { Severity::Error => "error", Severity::Warning => "warning", Severity::Info => "info" },
                "subject": d.subject,
                "message": d.message,
                "waived": d.waived,
            })
        })
        .collect();
    json!({
        "errors": r.errors(),
        "warnings": r.warnings(),
        "export_blocked": r.export_blocked(),
        "method": "Tiers 1-2 are exact checks of stored data. Tiers 3-6 are rules and arithmetic against vendor data and the fab's published limits. Nothing here is simulation or a formal proof.",
        "diagnostics": list,
    })
}

pub fn inspect(s: &Session, target: &str) -> Result<Value> {
    let b = &s.board;
    if let Some(c) = b.comp(target) {
        let part = b.part_of(c).context("component has no part data")?;
        let fp = b.footprint_of(c);
        let pins: Vec<Value> = part
            .pins
            .iter()
            .map(|p| json!({"pin": p.name, "pad": p.pad, "kind": format!("{:?}", p.kind), "net": c.pins.get(&p.pad), "functions": p.functions}))
            .collect();
        let offers: Vec<Value> = part.offers.iter().map(|o| json!({"distributor": o.distributor, "sku": o.sku, "stock": o.stock, "price_breaks_usd": o.breaks, "read": o.fetched, "url": o.url})).collect();
        return Ok(json!({
            "ref": c.refdes, "part": part.mpn, "manufacturer": part.manufacturer, "description": part.description,
            "package": part.package, "x_mm": to_mm(c.pos.x), "y_mm": to_mm(c.pos.y), "rotation": c.rot,
            "why": c.why, "block": c.block, "pins": pins, "limits": part.attrs, "specs": part.specs, "height_mm": to_mm(part.body.size[2]),
            "straps": part.straps.iter().map(|x| json!({"pin": x.pin, "pull": format!("{:?}", x.pull), "reason": x.reason})).collect::<Vec<_>>(),
            "sources": part.sources, "footprint": fp.map(|f| json!({"name": f.name, "source": f.source})), "offers": offers,
        }));
    }
    if let Some(net) = b.nets.get(target) {
        let pads: Vec<String> = b.net_pads(target).iter().filter_map(|&(c, p)| b.pad(c, p)).map(|(c, p)| format!("{}.{}", c.refdes, p.name)).collect();
        let length: f64 = b.tracks.iter().filter(|t| t.net == target).map(|t| t.a.dist(t.b)).sum();
        return Ok(json!({
            "net": target, "kind": format!("{:?}", net.kind), "volts": net.voltage, "pads": pads,
            "tracks": b.tracks.iter().filter(|t| t.net == target).count(),
            "vias": b.vias.iter().filter(|v| v.net == target).count(),
            "routed_length_mm": r2(length / 1e6),
        }));
    }
    bail!("nothing called `{target}` on this board")
}

fn export_dir(s: &Session) -> PathBuf {
    match &s.path {
        Some(p) => p.with_extension("").with_file_name(format!("{}-pcbway", p.file_stem().and_then(|f| f.to_str()).unwrap_or("board"))),
        None => std::env::temp_dir().join("mantis-pcbway"),
    }
}

/// The generated enclosure, as Claude and the user need to see it.
pub fn enclosure_summary(s: &Session) -> Value {
    let Some(asm) = mech::build(&s.board) else { return json!({"enclosure": "none"}) };
    let pieces: Vec<Value> = asm
        .pieces
        .iter()
        .map(|p| {
            let b = p.bounds();
            json!({
                "piece": p.name, "made_by": match &p.source { mech::Source::Case => "set_enclosure", mech::Source::Cap(_) => "add_button_cap", mech::Source::Part(_) => "add_case_part" }, "process": p.fab.process.label(), "material": p.fab.material, "color": p.fab.color,
                "size_mm": [r2(b[3] - b[0]), r2(b[4] - b[1]), r2(b[5] - b[2])], "volume_cm3": r2(p.volume_mm3() / 1000.0), "flat_sheet": p.is_flat(),
            })
        })
        .collect();
    let spec = s.board.enclosure.as_ref();
    let caps: Vec<Value> = spec
        .map(|e| {
            e.caps
                .iter()
                .map(|c| {
                    json!({
                        "button": c.refdes, "shape": if c.round { "round" } else { "rectangle" }, "size_mm": if c.round { vec![to_mm(c.size[0])] } else { vec![to_mm(c.size[0]), to_mm(c.size[1])] },
                        "proud_mm": to_mm(c.proud), "flange_mm": to_mm(c.flange), "clearance_mm": to_mm(c.clearance),
                        "socket_mm": c.socket.map(|v| [to_mm(v[0]), to_mm(v[1])]), "actuator_height_mm": c.seat.map(to_mm), "why": c.why,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let custom: Vec<Value> = spec
        .map(|e| e.parts.iter().map(|p| json!({"name": p.name, "part_of": match p.part_of { PartOf::New => "new", PartOf::Top => "lid", PartOf::Bottom => "tray" }, "measured_from": p.anchor, "solids": p.solids.len(), "why": p.why})).collect())
        .unwrap_or_default();
    json!({
        "outer_size_mm": asm.size.map(r2),
        "pieces": pieces,
        "button_caps": caps,
        "custom_parts": custom,
        "hardware": asm.hardware,
        "notes": asm.notes,
        "problems": asm.problems.iter().map(|p| json!({"severity": format!("{:?}", p.severity), "check": p.check, "subject": p.subject, "message": p.message})).collect::<Vec<_>>(),
    })
}

/// A part by library part number or LCSC code, if it is already loaded.
fn find_part<'a>(s: &'a Session, key: &str) -> Option<&'a mantis_core::parts::Part> {
    let k = key.trim();
    s.lib.parts.get(k).or_else(|| s.lib.parts.values().find(|p| p.mpn.eq_ignore_ascii_case(k) || p.offers.iter().any(|o| o.sku.eq_ignore_ascii_case(k))))
}

/// Load a part into the session's library, fetching it when it is not there
/// yet. The network call happens without the session lock held, so the view
/// stays responsive.
pub fn ensure_part(session: &std::sync::Arc<std::sync::Mutex<Session>>, key: &str) -> Result<Vec<String>> {
    if session.lock().map_err(|_| anyhow!("session unavailable"))?.lib.parts.values().any(|p| p.mpn.eq_ignore_ascii_case(key.trim()) || p.offers.iter().any(|o| o.sku.eq_ignore_ascii_case(key.trim()))) {
        return Ok(vec![]);
    }
    let got = pricing::import_part(key)?;
    let mut s = session.lock().map_err(|_| anyhow!("session unavailable"))?;
    s.lib.footprints.insert(got.footprint.name.clone(), got.footprint);
    s.lib.parts.insert(got.part.mpn.clone(), got.part);
    Ok(got.notes)
}

/// Read a part's datasheet. Downloads and text extraction run without the session lock.
pub fn read_datasheet(session: &std::sync::Arc<std::sync::Mutex<Session>>, input: &Value) -> Result<Value> {
    let key = need_str(input, "part")?;
    let find = need_str(input, "find")?;
    let (mpn, sku, url) = {
        let s = session.lock().map_err(|_| anyhow!("session unavailable"))?;
        let part = find_part(&s, key).or_else(|| s.board.parts.get(key)).with_context(|| format!("part `{key}` is not loaded; call get_part first"))?;
        let url = part.datasheet.clone().with_context(|| format!("{} has no datasheet link on its product page", part.mpn))?;
        (part.mpn.clone(), part.offers.first().map(|o| o.sku.clone()).unwrap_or_else(|| part.mpn.chars().filter(|c| c.is_ascii_alphanumeric()).collect()), url)
    };
    let pages = mantis_fab::models::datasheet_pages(&sku, &url)?;
    let hits = mantis_fab::models::search_pages(&pages, find, 4, 4500);
    if hits.is_empty() {
        return Ok(json!({"part": mpn, "pages_total": pages.len(), "matches": [], "note": "No page mentions those words. Try other terms, or fewer of them."}));
    }
    Ok(json!({
        "part": mpn, "source": url, "pages_total": pages.len(),
        "matches": hits.iter().map(|(n, text)| json!({"page": n, "text": text})).collect::<Vec<_>>(),
        "note": "Text only: tables may read out of order and drawings are not included. If a detail is still unclear, say so.",
    }))
}

/// Tools that name a part which may need fetching first.
pub fn part_argument<'a>(name: &str, input: &'a Value) -> Option<&'a str> {
    matches!(name, "get_part" | "add_part" | "read_datasheet").then(|| input.get("part").and_then(Value::as_str)).flatten()
}

/// Run one tool. `Err` becomes an error result Claude can read and react to.
pub fn call(s: &mut Session, name: &str, input: &Value) -> Result<Value> {
    if !input.is_object() {
        bail!("tool input must be a JSON object");
    }
    match name {
        "get_board" => Ok(board_summary(s)),
        "list_blocks" => Ok(Value::Array(blocks::catalog().iter().map(|b| json!({"kind": b.kind, "summary": b.summary, "default_params": b.params})).collect())),
        "search_parts" => {
            let q = need_str(input, "query")?;
            let library: Vec<Value> = s
                .lib
                .search(q)
                .iter()
                .take(8)
                .map(|p| {
                    let o = p.best_offer();
                    json!({"part": p.mpn, "lcsc": o.map(|o| o.sku.clone()), "value": p.value, "description": p.description, "package": p.package, "stock": o.map(|o| o.stock), "unit_usd": o.and_then(|o| o.unit_price(o.moq()))})
                })
                .collect();
            let (catalog, error) = match pricing::search_catalog(q, 10) {
                Ok(found) => (serde_json::to_value(found)?, None),
                Err(e) => (json!([]), Some(format!("{e:#}"))),
            };
            Ok(json!({"library": library, "catalog": catalog, "catalog_error": error, "note": "Catalogue search is fuzzy; an exact part number works best. Use the lcsc code with get_part and add_part."}))
        }
        "get_part" => {
            let key = need_str(input, "part")?;
            let part = find_part(s, key).with_context(|| format!("part `{key}` is not loaded"))?;
            let fp = s.lib.footprints.get(&part.footprint).context("part has no footprint")?;
            let pins: Vec<Value> = part
                .pins
                .iter()
                .map(|p| {
                    let pad = fp.pads.iter().find(|x| x.name == p.pad);
                    json!({"pin": p.name, "pad": p.pad, "role": format!("{:?}", p.kind), "functions": p.functions, "at_mm": pad.map(|x| [r2(to_mm(x.pos.x)), r2(to_mm(x.pos.y))])})
                })
                .collect();
            let o = part.best_offer();
            Ok(json!({
                "part": part.mpn, "prefix": part.prefix, "manufacturer": part.manufacturer, "description": part.description, "package": part.package,
                "mount": format!("{:?}", part.mount),
                "height_mm": r2(to_mm(part.body.size[2])),
                "has_3d_model": part.model.is_some(),
                "datasheet_available": part.datasheet.is_some(),
                "specs": part.specs,
                "body_mm": [r2(to_mm(fp.body.w())), r2(to_mm(fp.body.h()))],
                "courtyard_mm": {"x": [r2(to_mm(fp.courtyard.min.x)), r2(to_mm(fp.courtyard.max.x))], "y": [r2(to_mm(fp.courtyard.min.y)), r2(to_mm(fp.courtyard.max.y))]},
                "pins": pins, "limits": part.attrs, "sources": part.sources, "footprint_source": fp.source,
                "lcsc": o.map(|o| o.sku.clone()), "stock": o.map(|o| o.stock), "price_breaks_usd": o.map(|o| o.breaks.clone()),
            }))
        }
        "add_part" => {
            let key = need_str(input, "part")?.to_string();
            let why = need_str(input, "why")?.to_string();
            let at = Pt::mm(need_num(input, "x_mm")?, need_num(input, "y_mm")?);
            let rot = input.get("rotation").and_then(Value::as_i64).unwrap_or(0);
            if rot % 90 != 0 {
                bail!("rotation must be a multiple of 90 degrees");
            }
            let mpn = find_part(s, &key).with_context(|| format!("part `{key}` is not loaded"))?.mpn.clone();
            let conns: Vec<(String, String)> = input.get("connections").and_then(Value::as_object).map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()).unwrap_or_default();
            let refdes = s.edit(|b, lib| {
                let pairs: Vec<(&str, &str)> = conns.iter().map(|(p, n)| (p.as_str(), n.as_str())).collect();
                let r = b.add_component(lib, &mpn, at, (rot as i32).rem_euclid(360), &pairs, None, &why)?;
                b.clear_routing();
                b.record("claude", "add_part", json!({"refdes": r, "part": mpn, "why": why, "connections": conns}));
                Ok(r)
            })?;
            Ok(json!({"placed": refdes, "part": mpn, "routing": "cleared", "checks": check_summary(s)}))
        }
        "connect" => {
            let net = need_str(input, "net")?.trim().to_string();
            if net.is_empty() {
                bail!("net name is empty");
            }
            let pins: Vec<String> = input.get("pins").and_then(Value::as_array).context("missing array field `pins`")?.iter().filter_map(|v| v.as_str().map(String::from)).collect();
            let kind = match input.get("kind").and_then(Value::as_str) {
                Some("power") => NetKind::Power,
                Some("ground") => NetKind::Ground,
                _ => NetKind::Signal,
            };
            let volts = input.get("volts").and_then(Value::as_f64).or((kind == NetKind::Ground).then_some(0.0));
            let joined = s.edit(|b, _| {
                let mut joined = Vec::new();
                for item in &pins {
                    let (refdes, pin) = item.split_once('.').with_context(|| format!("`{item}` is not REF.PIN"))?;
                    let i = b.comp_index(refdes).with_context(|| format!("no component {refdes}"))?;
                    let part = b.part_of(&b.components[i]).context("component has no part data")?;
                    let pads: Vec<String> = part.pads_of(pin).iter().map(|p| p.to_string()).collect();
                    if pads.is_empty() {
                        bail!("{refdes} has no pin `{pin}`; its pins are: {}", part.pins.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "));
                    }
                    for pad in pads {
                        b.components[i].pins.insert(pad, net.clone());
                    }
                    joined.push(item.clone());
                }
                b.ensure_net(&net, kind, volts);
                b.clear_routing();
                b.record("claude", "connect", json!({"net": net, "pins": joined}));
                Ok(joined)
            })?;
            Ok(json!({"net": net, "joined": joined, "routing": "cleared", "checks": check_summary(s)}))
        }
        "add_mechanical" => {
            let name = need_str(input, "name")?.trim().to_string();
            let kind = match need_str(input, "kind")? {
                "display" => MechKind::Display,
                "battery" => MechKind::Battery,
                _ => MechKind::Generic,
            };
            let size = [mm(need_num(input, "width_mm")?), mm(need_num(input, "length_mm")?), mm(need_num(input, "thickness_mm")?)];
            let gap = mm(need_num(input, "gap_mm")?);
            if name.is_empty() || size.iter().any(|v| *v <= 0) || gap < 0 {
                bail!("a mechanical item needs a name, positive sizes and a gap of zero or more");
            }
            let rot = input.get("rotation").and_then(Value::as_i64).unwrap_or(0);
            if rot % 90 != 0 {
                bail!("rotation must be a multiple of 90 degrees");
            }
            let item = Mechanical {
                name: name.clone(),
                kind,
                pos: Pt::mm(need_num(input, "x_mm")?, need_num(input, "y_mm")?),
                rot: (rot as i32).rem_euclid(360),
                size,
                side: if input.get("side").and_then(Value::as_str) == Some("bottom") { Layer::Bottom } else { Layer::Top },
                gap,
                attached_to: input.get("attached_to").and_then(Value::as_str).filter(|v| !v.is_empty()).map(String::from),
                held: hold_from(input)?,
                part: need_str(input, "part")?.to_string(),
                why: need_str(input, "why")?.to_string(),
            };
            s.edit(|b, _| {
                if let Some(r) = &item.attached_to
                    && b.comp(r).is_none()
                {
                    bail!("no component {r} to attach to");
                }
                b.mechanicals.retain(|m| m.name != item.name);
                b.record("claude", "add_mechanical", json!({"name": item.name, "part": item.part, "why": item.why}));
                b.mechanicals.push(item.clone());
                Ok(())
            })?;
            Ok(json!({"added": name, "checks": check_summary(s)}))
        }
        "add_mount_hole" => {
            let name = need_str(input, "name")?.trim().to_string();
            let thread = need_str(input, "screw")?.trim().to_uppercase();
            let head = match need_str(input, "head")? {
                "pan" => ScrewHead::Pan,
                "countersunk" => ScrewHead::Countersunk,
                "socket" => ScrewHead::Socket,
                "none" => ScrewHead::None,
                other => bail!("unknown head `{other}`"),
            };
            let spec = mantis_core::board::screw_spec(&thread, head).with_context(|| format!("unknown screw size `{thread}`; use M1.6, M2, M2.5, M3, M4, M5 or M6"))?;
            let hole = MountHole {
                name: name.clone(),
                pos: Pt::mm(need_num(input, "x_mm")?, need_num(input, "y_mm")?),
                thread: thread.clone(),
                head,
                length: mm(input.get("length_mm").and_then(Value::as_f64).filter(|v| *v > 0.0).unwrap_or(6.0)),
                side: if input.get("side").and_then(Value::as_str) == Some("bottom") { Layer::Bottom } else { Layer::Top },
            };
            if name.is_empty() {
                bail!("a mounting hole needs a name");
            }
            s.edit(|b, _| {
                b.mount_holes.retain(|m| m.name != hole.name);
                b.mount_holes.push(hole.clone());
                b.clear_routing();
                b.record("claude", "add_mount_hole", json!({"name": hole.name, "screw": hole.thread, "head": format!("{:?}", hole.head)}));
                Ok(())
            })?;
            Ok(json!({"added": name, "hole_mm": to_mm(spec.hole), "head_diameter_mm": to_mm(spec.head_dia), "head_height_mm": to_mm(spec.head_height), "routing": "cleared", "checks": check_summary(s)}))
        }
        "set_enclosure" => {
            let style = need_str(input, "style")?;
            if style == "none" {
                s.edit(|b, _| {
                    b.enclosure = None;
                    b.record("claude", "set_enclosure", json!({"style": "none"}));
                    Ok(())
                })?;
                return Ok(json!({"enclosure": "removed"}));
            }
            let prev = s.board.enclosure.clone();
            let n = |k: &str, prev: Option<i64>, default: f64| input.get(k).and_then(Value::as_f64).map(mm).or(prev).unwrap_or(mm(default));
            let fab = |k: &str, prev: Option<&Fabrication>, default: (&str, &str)| -> Result<Fabrication> {
                match input.get(k) {
                    Some(v) if v.is_object() => Ok(Fabrication {
                        process: match need_str(v, "process")? {
                            "3d_print" => Process::Print3d,
                            "laser_cut" => Process::LaserCut,
                            "cnc" => Process::Cnc,
                            other => bail!("unknown process `{other}`"),
                        },
                        material: need_str(v, "material")?.to_string(),
                        color: need_str(v, "color")?.to_string(),
                    }),
                    _ => Ok(prev.cloned().unwrap_or(Fabrication { process: Process::Print3d, material: default.0.into(), color: default.1.into() })),
                }
            };
            let p = prev.as_ref();
            let spec = EnclosureSpec {
                style: match style {
                    "shell" => CaseStyle::Shell,
                    "sandwich" => CaseStyle::Sandwich,
                    other => bail!("unknown style `{other}`"),
                },
                wall: n("wall_mm", p.map(|x| x.wall), 2.0),
                floor: n("floor_mm", p.map(|x| x.floor), 2.0),
                lid: n("lid_mm", p.map(|x| x.lid), 3.0),
                clearance: n("clearance_mm", p.map(|x| x.clearance), 0.5),
                standoff: n("standoff_mm", p.map(|x| x.standoff), 4.0),
                headroom: n("headroom_mm", p.map(|x| x.headroom), 1.0),
                lid_head: match input.get("lid_screw_head").and_then(Value::as_str) {
                    Some("pan") => ScrewHead::Pan,
                    Some("countersunk") => ScrewHead::Countersunk,
                    Some("socket") => ScrewHead::Socket,
                    _ => p.map_or(ScrewHead::Socket, |x| x.lid_head),
                },
                bottom: fab("bottom", p.map(|x| &x.bottom), ("PETG", "black"))?,
                top: fab("top", p.map(|x| &x.top), ("PETG", "black"))?,
                window_inset: n("window_inset_mm", p.map(|x| x.window_inset), 1.5),
                auto_openings: input.get("auto_openings").and_then(Value::as_bool).or(p.map(|x| x.auto_openings)).unwrap_or(true),
                openings: match input.get("openings").and_then(Value::as_array) {
                    Some(a) => a.iter().filter_map(|o| Some(WallOpening { refdes: o["refdes"].as_str()?.to_string(), margin: mm(o["margin_mm"].as_f64().unwrap_or(0.6)) })).collect(),
                    None => p.map(|x| x.openings.clone()).unwrap_or_default(),
                },
                caps: p.map(|x| x.caps.clone()).unwrap_or_default(),
                parts: p.map(|x| x.parts.clone()).unwrap_or_default(),
                lid_holes: match input.get("lid_holes").and_then(Value::as_array) {
                    Some(a) => a
                        .iter()
                        .map(|h| {
                            let round = h.get("diameter_mm").is_some();
                            let size = if round { [mm(h["diameter_mm"].as_f64().unwrap_or(3.0)); 2] } else { [mm(h["width_mm"].as_f64().unwrap_or(3.0)), mm(h["length_mm"].as_f64().unwrap_or(3.0))] };
                            LidHole { refdes: h["refdes"].as_str().map(String::from), pos: h["x_mm"].as_f64().zip(h["y_mm"].as_f64()).map(|(x, y)| Pt::mm(x, y)), size, round }
                        })
                        .collect(),
                    None => p.map(|x| x.lid_holes.clone()).unwrap_or_default(),
                },
                why: need_str(input, "why")?.to_string(),
            };
            if [spec.wall, spec.floor, spec.lid].iter().any(|v| *v <= 0) || spec.clearance < 0 {
                bail!("thicknesses must be positive and clearance zero or more");
            }
            s.edit(|b, _| {
                b.record("claude", "set_enclosure", json!({"style": style, "why": spec.why}));
                b.enclosure = Some(spec.clone());
                Ok(())
            })?;
            let mut out = enclosure_summary(s);
            out["checks"] = check_summary(s);
            Ok(out)
        }
        "get_enclosure" => Ok(enclosure_summary(s)),
        "add_button_cap" => {
            let buttons = string_list(input, "buttons")?;
            if s.board.enclosure.is_none() {
                bail!("there is no enclosure yet; call set_enclosure first, then add the caps");
            }
            let size = |k: &str| input.get(k).and_then(Value::as_f64);
            let round = input.get("shape").and_then(Value::as_str) != Some("rectangle");
            let fab = fab_override(input, &["3d_print", "cnc"])?;
            let why = need_str(input, "why")?.to_string();
            let mut made = Vec::new();
            for refdes in &buttons {
                let mut cap = ButtonCap::sized_for(&s.board, refdes).with_context(|| format!("no component {refdes} on the board"))?;
                cap.round = round;
                if round {
                    if let Some(d) = size("diameter_mm") {
                        cap.size = [mm(d); 2];
                    }
                } else {
                    let d = to_mm(cap.size[0]);
                    cap.size = [mm(size("width_mm").unwrap_or(d)), mm(size("length_mm").unwrap_or(d))];
                }
                for (key, field) in [("corner_mm", &mut cap.corner), ("proud_mm", &mut cap.proud), ("flange_mm", &mut cap.flange), ("clearance_mm", &mut cap.clearance), ("chamfer_mm", &mut cap.chamfer)] {
                    if let Some(v) = size(key) {
                        *field = mm(v);
                    }
                }
                if cap.size.iter().any(|v| *v < mm(2.0)) || cap.flange < 0 || cap.clearance < 0 || cap.chamfer < 0 {
                    bail!("a cap must be at least 2 mm across, and flange, clearance and chamfer cannot be negative");
                }
                cap.socket = match (size("socket_diameter_mm"), size("socket_depth_mm")) {
                    (Some(d), Some(h)) if d > 0.0 && h > 0.0 => Some([mm(d), mm(h)]),
                    (None, None) => None,
                    _ => bail!("a socket needs both socket_diameter_mm and socket_depth_mm, each above zero"),
                };
                cap.seat = size("actuator_height_mm").filter(|v| *v > 0.0).map(mm);
                cap.fab = fab.clone();
                cap.why = why.clone();
                made.push(cap);
            }
            s.edit(|b, _| {
                let spec = b.enclosure.as_mut().context("no enclosure")?;
                for cap in &made {
                    spec.caps.retain(|c| c.refdes != cap.refdes);
                    spec.caps.push(cap.clone());
                }
                b.record("claude", "add_button_cap", json!({"buttons": buttons, "why": why}));
                Ok(())
            })?;
            let mut out = enclosure_summary(s);
            out["added"] = json!(buttons.iter().map(|r| format!("Cap {r}")).collect::<Vec<_>>());
            out["checks"] = check_summary(s);
            Ok(out)
        }
        "remove_button_cap" => {
            let buttons = string_list(input, "buttons")?;
            s.edit(|b, _| {
                let spec = b.enclosure.as_mut().context("there is no enclosure")?;
                let before = spec.caps.len();
                spec.caps.retain(|c| !buttons.contains(&c.refdes));
                if spec.caps.len() == before {
                    bail!("none of {} has a cap", buttons.join(", "));
                }
                b.record("claude", "remove_button_cap", json!({"buttons": buttons}));
                Ok(())
            })?;
            let mut out = enclosure_summary(s);
            out["removed"] = json!(buttons);
            Ok(out)
        }
        "add_case_part" => {
            let name = need_str(input, "name")?.trim().to_string();
            let reserved = ["lid", "tray", "top plate", "bottom plate", "lid spacers"];
            if name.is_empty() || reserved.contains(&name.to_lowercase().as_str()) || name.to_lowercase().starts_with("cap ") {
                bail!("`{name}` is the name of a generated piece; give the part its own name");
            }
            if s.board.enclosure.is_none() {
                bail!("there is no enclosure yet; call set_enclosure first");
            }
            let part_of = match need_str(input, "part_of")? {
                "new" => PartOf::New,
                "lid" => PartOf::Top,
                "tray" => PartOf::Bottom,
                other => bail!("unknown part_of `{other}`"),
            };
            let datum = match need_str(input, "z_from")? {
                "board_top" => Datum::BoardTop,
                "board_bottom" => Datum::BoardBottom,
                "lid_top" => Datum::LidTop,
                "lid_underside" => Datum::LidUnderside,
                "floor" => Datum::Floor,
                other => bail!("unknown z_from `{other}`"),
            };
            let anchor = input.get("measured_from").and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()).map(String::from);
            if let Some(a) = &anchor
                && s.board.comp(a).is_none()
                && !s.board.mechanicals.iter().any(|m| &m.name == a)
                && !s.board.mount_holes.iter().any(|m| &m.name == a)
            {
                bail!("nothing on the board is called {a}; measured_from takes a component, an off-board item or a mounting hole");
            }
            let mut solids = Vec::new();
            for (i, v) in input.get("solids").and_then(Value::as_array).context("solids must be a list")?.iter().enumerate() {
                let n = |k: &str| v.get(k).and_then(Value::as_f64);
                let need = |k: &str| n(k).filter(|x| *x > 0.0).with_context(|| format!("solid {}: {k} is needed and must be above zero", i + 1));
                let profile = match need_str(v, "shape")? {
                    "circle" => Profile::Circle { d: mm(need("diameter_mm")?) },
                    "rectangle" => Profile::Rect { w: mm(need("width_mm")?), l: mm(need("length_mm")?), r: mm(n("corner_mm").unwrap_or(0.0).max(0.0)) },
                    "polygon" => {
                        let pts: Vec<Pt> = v.get("points_mm").and_then(Value::as_array).map(|a| a.iter().filter_map(|p| Some(Pt::mm(p.get(0)?.as_f64()?, p.get(1)?.as_f64()?))).collect()).unwrap_or_default();
                        if pts.len() < 3 {
                            bail!("solid {}: a polygon needs at least three [x, y] points in points_mm", i + 1);
                        }
                        Profile::Polygon { pts }
                    }
                    other => bail!("solid {}: unknown shape `{other}`", i + 1),
                };
                let z: Vec<f64> = v.get("z_mm").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
                if z.len() != 2 || z[1] <= z[0] {
                    bail!("solid {}: z_mm must be [bottom, top] with top above bottom", i + 1);
                }
                solids.push(Solid { cut: need_str(v, "op")? == "cut", profile, at: Pt::mm(n("x_mm").unwrap_or(0.0), n("y_mm").unwrap_or(0.0)), rot: n("rotation").unwrap_or(0.0).round() as i32, z: [mm(z[0]), mm(z[1])] });
            }
            if solids.is_empty() {
                bail!("a part needs at least one solid");
            }
            if part_of == PartOf::New && solids.iter().all(|x| x.cut) {
                bail!("a new piece needs at least one `add` solid; to cut the lid or tray, use part_of lid or tray");
            }
            let part = CasePart { name: name.clone(), part_of, anchor, datum, fab: fab_override(input, &["3d_print", "laser_cut", "cnc"])?, held: hold_from(input)?, solids, why: need_str(input, "why")?.to_string() };
            s.edit(|b, _| {
                let spec = b.enclosure.as_mut().context("no enclosure")?;
                spec.parts.retain(|p| p.name != part.name);
                spec.parts.push(part.clone());
                b.record("claude", "add_case_part", json!({"name": part.name, "why": part.why}));
                Ok(())
            })?;
            let mut out = enclosure_summary(s);
            out["added"] = json!(name);
            out["checks"] = check_summary(s);
            Ok(out)
        }
        "remove_case_part" => {
            let name = need_str(input, "name")?.to_string();
            s.edit(|b, _| {
                let spec = b.enclosure.as_mut().context("there is no enclosure")?;
                let before = spec.parts.len();
                spec.parts.retain(|p| p.name != name);
                if spec.parts.len() == before {
                    bail!("no custom part named {name}");
                }
                b.record("claude", "remove_case_part", json!({"name": name}));
                Ok(())
            })?;
            let mut out = enclosure_summary(s);
            out["removed"] = json!(name);
            Ok(out)
        }
        "add_wire" => {
            let name = need_str(input, "name")?.trim().to_string();
            let end = |text: &str| -> Result<WireEnd> {
                let t = text.trim();
                if let Some(item) = t.strip_prefix("item:") {
                    return Ok(WireEnd::Item { name: item.trim().to_string() });
                }
                if let Some(p) = t.strip_prefix("point:") {
                    let v: Vec<f64> = p.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    if v.len() != 3 {
                        bail!("`{text}` should be point:x,y,z");
                    }
                    return Ok(WireEnd::Point { pos: [v[0], v[1], v[2]] });
                }
                let (refdes, pin) = t.split_once('.').with_context(|| format!("`{text}` is not REF.PIN, item:NAME or point:x,y,z"))?;
                Ok(WireEnd::Pin { refdes: refdes.to_string(), pin: pin.to_string() })
            };
            let wire = Wire {
                name: name.clone(),
                from: end(need_str(input, "from")?)?,
                to: end(need_str(input, "to")?)?,
                awg: input.get("awg").and_then(Value::as_u64).unwrap_or(26).clamp(16, 32) as u8,
                color: input.get("color").and_then(Value::as_str).unwrap_or("grey").to_string(),
                length_mm: input.get("length_mm").and_then(Value::as_f64).filter(|v| *v > 0.0),
                waypoints: input.get("waypoints").and_then(Value::as_array).map(|a| a.iter().filter_map(|p| { let v: Vec<f64> = p.as_array()?.iter().filter_map(Value::as_f64).collect(); (v.len() == 3).then(|| [v[0], v[1], v[2]]) }).collect()).unwrap_or_default(),
                hold_at: vec![],
                shape: vec![],
                why: need_str(input, "why")?.to_string(),
            };
            if name.is_empty() {
                bail!("a wire needs a name");
            }
            s.edit(|b, _| {
                b.wires.retain(|w| w.name != wire.name);
                b.record("claude", "add_wire", json!({"name": wire.name, "why": wire.why}));
                b.wires.push(wire.clone());
                Ok(())
            })?;
            let asm = mech::build(&s.board);
            let (paths, problems) = mantis_core::wires::solve(&s.board, asm.as_ref());
            let length = paths.iter().find(|p| p.name == name).map(|p| r2(p.length));
            let issues: Vec<String> = problems.into_iter().filter(|p| p.subject == name).map(|p| p.message).collect();
            // From here on it is a real wire of this length: it can be reshaped but not stretched.
            if let (Some(path), true) = (paths.iter().find(|p| p.name == name), issues.is_empty()) {
                let (cut, shape) = (path.length, path.pts.clone());
                s.touch(|b| {
                    if let Some(w) = b.wires.iter_mut().find(|w| w.name == name) {
                        w.length_mm.get_or_insert(cut);
                        w.shape = shape;
                    }
                });
            }
            Ok(json!({"added": name, "length_mm": length, "problems": issues, "checks": check_summary(s)}))
        }
        "remove_wire" => {
            let name = need_str(input, "name")?.to_string();
            s.edit(|b, _| {
                let before = b.wires.len();
                b.wires.retain(|w| w.name != name);
                if b.wires.len() == before {
                    bail!("no wire named {name}");
                }
                b.record("claude", "remove_wire", json!({"name": name}));
                Ok(())
            })?;
            Ok(json!({"removed": name}))
        }
        "remove_mount_hole" => {
            let name = need_str(input, "name")?.to_string();
            s.edit(|b, _| {
                let before = b.mount_holes.len();
                b.mount_holes.retain(|m| m.name != name);
                if b.mount_holes.len() == before {
                    bail!("no mounting hole named {name}");
                }
                b.clear_routing();
                b.record("claude", "remove_mount_hole", json!({"name": name}));
                Ok(())
            })?;
            Ok(json!({"removed": name, "routing": "cleared"}))
        }
        "remove_mechanical" => {
            let name = need_str(input, "name")?.to_string();
            s.edit(|b, _| {
                let before = b.mechanicals.len();
                b.mechanicals.retain(|m| m.name != name);
                if b.mechanicals.len() == before {
                    bail!("no item named {name}");
                }
                b.record("claude", "remove_mechanical", json!({"name": name}));
                Ok(())
            })?;
            Ok(json!({"removed": name}))
        }
        "remove_component" => {
            let refdes = need_str(input, "refdes")?.to_string();
            s.edit(|b, _| {
                let i = b.comp_index(&refdes).with_context(|| format!("no component {refdes}"))?;
                b.components.remove(i);
                b.clear_routing();
                b.record("claude", "remove_component", json!({"refdes": refdes}));
                Ok(())
            })?;
            Ok(json!({"removed": refdes, "routing": "cleared"}))
        }
        "set_pin_role" => {
            let (refdes, pin, basis) = (need_str(input, "refdes")?.to_string(), need_str(input, "pin")?.to_string(), need_str(input, "basis")?.to_string());
            let role = match need_str(input, "role")? {
                "power_in" => PinKind::PowerIn,
                "power_source" => PinKind::PowerSource,
                "input" => PinKind::Input,
                "output" => PinKind::Output,
                "io" => PinKind::Io,
                "passive" => PinKind::Passive,
                "nc" => PinKind::Nc,
                other => bail!("unknown role `{other}`"),
            };
            let mpn = s.edit(|b, lib| {
                let mpn = b.comp(&refdes).with_context(|| format!("no component {refdes}"))?.mpn.clone();
                let note = format!("Pin {pin} role set to {role:?} by Claude: {basis}");
                let part = b.parts.get_mut(&mpn).context("component has no part data")?;
                let mut hit = false;
                for p in part.pins.iter_mut().filter(|p| p.name == pin || p.pad == pin) {
                    p.kind = role;
                    hit = true;
                }
                if !hit {
                    bail!("{mpn} has no pin `{pin}`");
                }
                part.sources.push(note.clone());
                let _ = lib;
                b.record("claude", "set_pin_role", json!({"part": mpn, "pin": pin, "role": format!("{role:?}"), "basis": basis}));
                Ok(mpn)
            })?;
            // Keep the library copy in step so later placements agree.
            if let (Some(lp), Some(bp)) = (s.lib.parts.get_mut(&mpn), s.board.parts.get(&mpn)) {
                *lp = bp.clone();
            }
            Ok(json!({"part": mpn, "pin": pin, "checks": check_summary(s)}))
        }
        "auto_place" => {
            let refs: Option<Vec<String>> = input.get("refs").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect());
            let report = s.edit(|b, _| {
                let r = place::auto_place(b, refs.as_deref());
                b.record("claude", "auto_place", serde_json::to_value(&r)?);
                Ok(r)
            })?;
            let at: Vec<Value> = s.board.components.iter().filter(|c| report.placed.contains(&c.refdes)).map(|c| json!({"ref": c.refdes, "x_mm": r2(to_mm(c.pos.x)), "y_mm": r2(to_mm(c.pos.y)), "rotation": c.rot})).collect();
            Ok(json!({"placed": at, "could_not_fit": report.failed, "routing": "cleared", "checks": check_summary(s)}))
        }
        "add_block" => {
            let kind = need_str(input, "kind")?.to_string();
            let why = need_str(input, "why")?.to_string();
            let at = Pt::mm(need_num(input, "x_mm")?, need_num(input, "y_mm")?);
            let params = input.get("params").cloned().unwrap_or_else(|| json!({}));
            let id = s.edit(|b, lib| {
                let before = b.components.len();
                let id = blocks::add_block(b, lib, &kind, &params, at, &why)?;
                b.clear_routing();
                let placed: Vec<String> = b.components[before..].iter().map(|c| c.refdes.clone()).collect();
                b.record("claude", "add_block", json!({"id": id, "kind": kind, "why": why, "placed": placed}));
                Ok(json!({"id": id, "placed": placed}))
            })?;
            Ok(json!({"added": id, "routing": "cleared", "checks": check_summary(s)}))
        }
        "remove_block" => {
            let id = need_str(input, "id")?.to_string();
            let n = s.edit(|b, _| {
                let n = blocks::remove_block(b, &id)?;
                b.record("claude", "remove_block", json!({"id": id}));
                Ok(n)
            })?;
            Ok(json!({"removed_components": n, "routing": "cleared"}))
        }
        "move_component" => {
            let refdes = need_str(input, "refdes")?.to_string();
            let at = Pt::mm(need_num(input, "x_mm")?, need_num(input, "y_mm")?);
            let rot = input.get("rotation").and_then(Value::as_i64);
            let side = input.get("side").and_then(Value::as_str).map(String::from);
            s.edit(|b, _| {
                let i = b.comp_index(&refdes).with_context(|| format!("no component {refdes}"))?;
                b.components[i].pos = at;
                if let Some(r) = rot {
                    if r % 90 != 0 {
                        bail!("rotation must be a multiple of 90 degrees");
                    }
                    b.components[i].rot = (r as i32).rem_euclid(360);
                }
                match side.as_deref() {
                    Some("bottom") => b.components[i].side = Layer::Bottom,
                    Some("top") => b.components[i].side = Layer::Top,
                    _ => {}
                }
                b.clear_routing();
                b.record("claude", "move_component", json!({"refdes": refdes, "x_mm": to_mm(at.x), "y_mm": to_mm(at.y), "rotation": rot}));
                Ok(())
            })?;
            Ok(json!({"moved": refdes, "routing": "cleared", "checks": check_summary(s)}))
        }
        "set_board" => {
            let input = input.clone();
            s.edit(|b, _| {
                if let Some(w) = input.get("width_mm").and_then(Value::as_f64) {
                    b.outline.w = mm(w);
                }
                if let Some(h) = input.get("height_mm").and_then(Value::as_f64) {
                    b.outline.h = mm(h);
                }
                if let Some(r) = input.get("corner_radius_mm").and_then(Value::as_f64) {
                    b.outline.r = mm(r);
                }
                if b.outline.w <= 0 || b.outline.h <= 0 || b.outline.r < 0 || b.outline.r * 2 > b.outline.w.min(b.outline.h) {
                    bail!("outline must be positive and the corner radius at most half the shorter side");
                }
                if let Some(n) = input.get("name").and_then(Value::as_str) {
                    b.name = n.to_string();
                }
                if let Some(c) = input.get("mask_color").and_then(Value::as_str) {
                    b.stackup.mask_color = c.to_string();
                }
                if let Some(f) = input.get("finish").and_then(Value::as_str) {
                    b.stackup.finish = f.to_string();
                }
                if ["width_mm", "height_mm", "corner_radius_mm"].iter().any(|k| input.get(k).is_some()) {
                    b.clear_routing();
                }
                b.record("claude", "set_board", input.clone());
                Ok(())
            })?;
            Ok(json!({"size_mm": [to_mm(s.board.outline.w), to_mm(s.board.outline.h)], "checks": check_summary(s)}))
        }
        "set_intent" => {
            let purpose = need_str(input, "purpose")?.to_string();
            let reqs: Vec<String> = input.get("requirements").and_then(Value::as_array).context("missing array field `requirements`")?.iter().filter_map(|v| v.as_str().map(String::from)).collect();
            s.edit(|b, _| {
                b.intent.purpose = purpose.clone();
                b.intent.requirements = reqs.clone();
                b.record("claude", "set_intent", json!({"purpose": purpose, "requirements": reqs}));
                Ok(())
            })?;
            Ok(json!({"ok": true}))
        }
        "connect_pin" => {
            let (refdes, pin, net) = (need_str(input, "refdes")?.to_string(), need_str(input, "pin")?.to_string(), need_str(input, "net")?.to_string());
            s.edit(|b, _| {
                let i = b.comp_index(&refdes).with_context(|| format!("no component {refdes}"))?;
                let part = b.part_of(&b.components[i]).context("component has no part data")?;
                let pads: Vec<String> = part.pads_of(&pin).iter().map(|p| p.to_string()).collect();
                if pads.is_empty() {
                    bail!("{refdes} has no pin `{pin}`; pins are: {}", part.pins.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "));
                }
                for pad in pads {
                    if net.is_empty() {
                        b.components[i].pins.remove(&pad);
                    } else {
                        b.components[i].pins.insert(pad, net.clone());
                    }
                }
                if !net.is_empty() {
                    b.ensure_net(&net, NetKind::Signal, None);
                }
                b.clear_routing();
                b.record("claude", "connect_pin", json!({"refdes": refdes, "pin": pin, "net": net}));
                Ok(())
            })?;
            Ok(json!({"ok": true, "routing": "cleared", "checks": check_summary(s)}))
        }
        "inspect" => inspect(s, need_str(input, "target")?),
        "autoroute" => {
            let report = s.edit(|b, _| {
                let r = route::autoroute(b);
                b.record("claude", "autoroute", serde_json::to_value(&r)?);
                Ok(r)
            })?;
            Ok(json!({"routing": report, "checks": check_summary(s)}))
        }
        "run_checks" => Ok(diagnostics(s)),
        "gravity_test" => Ok(gravity_summary(s)),
        "waive_check" => {
            let w = Waiver { check: need_str(input, "check")?.to_string(), subject: need_str(input, "subject")?.to_string(), reason: need_str(input, "reason")?.to_string() };
            if w.reason.trim().len() < 8 {
                bail!("a waiver needs a real reason");
            }
            s.edit(|b, _| {
                b.record("claude", "waive_check", json!({"check": w.check, "subject": w.subject, "reason": w.reason}));
                b.waivers.push(w.clone());
                Ok(())
            })?;
            Ok(json!({"waived": true, "checks": check_summary(s)}))
        }
        "quote" => {
            let n = input.get("boards").and_then(Value::as_u64).filter(|n| (1..=100_000).contains(n)).context("`boards` must be between 1 and 100000")? as u32;
            let q = bom::quote(&s.board, n);
            let lines: Vec<Value> = q
                .lines
                .iter()
                .map(|c| json!({"part": c.line.mpn, "refs": c.line.refs, "per_board": c.line.qty, "buy": c.buy_qty, "unit_usd": c.unit_price, "line_usd": c.extended.map(r2), "source": c.line.offer.as_ref().map(|o| format!("{} {} read {}", o.distributor, o.sku, o.fetched))}))
                .collect();
            Ok(json!({
                "boards": n, "parts_total_usd": r2(q.parts_total), "parts_per_board_usd": r2(q.per_board), "unpriced": q.unpriced, "lines": lines,
                "not_included": "PCB fabrication and assembly labour. PCBWay quotes those when the files are uploaded, and sources parts itself, so its parts figure will differ from distributor list prices.",
            }))
        }
        "refresh_prices" => {
            let results = {
                let mut board = s.board.clone();
                let r = pricing::refresh(&mut board);
                s.edit(|b, _| {
                    b.parts = board.parts.clone();
                    Ok(())
                })?;
                r
            };
            Ok(json!({"refreshed": results.iter().filter(|r| r.ok).count(), "failed": results.iter().filter(|r| !r.ok).map(|r| format!("{}: {}", r.mpn, r.detail)).collect::<Vec<_>>()}))
        }
        "export_pcbway" => {
            let boards = input.get("boards").and_then(Value::as_u64).unwrap_or(5).clamp(1, 100_000) as u32;
            let dir = export_dir(s);
            let r = export_pcbway(&s.board, &dir, &ExportOptions { boards, force: false })?;
            Ok(json!({
                "folder": r.dir, "gerber_zip": r.gerber_zip, "bom": r.bom, "centroid": r.centroid, "order_sheet": r.order_sheet,
                "gerber_files": r.gerber_files, "tightest_track_mm": to_mm(r.measured.min_track), "tightest_gap_mm": r2(to_mm(r.measured.min_space)),
                "smallest_hole_mm": to_mm(r.measured.min_hole), "parts_total_usd": r2(r.quote.parts_total),
            }))
        }
        "undo" => {
            if s.undo() {
                Ok(json!({"undone": true, "checks": check_summary(s)}))
            } else {
                Err(anyhow!("nothing to undo"))
            }
        }
        other => bail!("unknown tool `{other}`"),
    }
}

/// True for tools that can change the board, so the view knows to redraw.
pub fn mutates(name: &str) -> bool {
    !matches!(name, "get_board" | "list_blocks" | "search_parts" | "get_part" | "read_datasheet" | "get_enclosure" | "inspect" | "run_checks" | "gravity_test" | "quote" | "export_pcbway")
}
