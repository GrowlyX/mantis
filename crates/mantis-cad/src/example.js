// A case for the board: a tray it sits in and a lid, clamped together through the
// board's mounting holes, with an opening for each edge connector and a captive
// cap over each push button.

const wall = param("wall", 2, { min: 1.2, max: 4, step: 0.2 });
const gap = param("gap", 0.5, { min: 0.2, max: 2, step: 0.1, label: "board clearance" });
const floor = param("floor", 2, { min: 1.2, max: 4, step: 0.2 });
const lidT = param("lid", 3, { min: 2, max: 5, step: 0.5 });

const t = board.thickness;
const buttons = board.parts.filter((p) => p.kind === "SW" && p.side === "top");
// The lid's underside clears everything on top except the buttons, which come through it.
const above = board.tallest("top", buttons.map((b) => b.ref)) + 1;
const M = threads[board.holes[0].thread];
// The head sits in a recess, as deep as the lid allows.
const seat = above + lidT - Math.min(M.socket.h, lidT - 1);
// A standard screw long enough to pass the lid and board and bite 3 mm into the tray.
const length = [6, 8, 10, 12, 14, 16, 20, 25, 30, 35, 40].find((l) => l >= seat + t + 3);
const under = Math.max(4, board.tallest("bottom") + 0.5, length - seat - t + 0.6);
const bottom = -t - under - floor;

// Tray: a block the shape of the board, hollowed from above, with a bevel under it.
const outer = board.outline(gap + wall);
let tray = extrude(outer, above - bottom, bottom)
  .cut(extrude(board.outline(gap), above - bottom, bottom + floor))
  .chamfer(0.6, "<z");
for (const h of board.holes) {
  // A boss under the board at each hole, with a hole the screw cuts its own thread in.
  tray = tray
    .union(cylinder(M.d + 3.6, under + 0.5).translate(h.x, h.y, -t - under - 0.5))
    .cut(cylinder(M.pilot, under + 0.01).translate(h.x, h.y, -t - under));
}
for (const j of board.parts.filter((p) => p.kind === "J" && p.side === "top")) {
  // Open the wall in front of a connector at the board's edge.
  const edge = [j.min[0], board.width - j.max[0], j.min[1], board.length - j.max[1]];
  const side = edge.indexOf(Math.min(...edge));
  if (edge[side] > 1.5) continue;
  const reach = gap + wall + 1, m = 0.6;
  const lo = [j.min[0] - m, j.min[1] - m, -0.3], hi = [j.max[0] + m, j.max[1] + m, j.height + m];
  if (side === 0) lo[0] = -reach;
  if (side === 1) hi[0] = board.width + reach;
  if (side === 2) lo[1] = -reach;
  if (side === 3) hi[1] = board.length + reach;
  tray = tray.cut(boxBetween(lo, hi));
}

// Lid: a plate with a rounded top edge, and a post down to the board at each hole.
let lid = extrude(outer, lidT, above).fillet(0.8, ">z");
for (const h of board.holes) {
  lid = lid
    .union(cylinder(M.clearance + 3.2, above + 0.45).translate(h.x, h.y, 0.05))
    .cut(cylinder(M.clearance, above + lidT + 1).translate(h.x, h.y, -0.5))
    .cut(cylinder(M.socket.d + 0.5, lidT).translate(h.x, h.y, seat));
  screw({ thread: h.thread, head: "socket", length, at: [h.x, h.y, seat], dir: "down" });
}

for (const b of buttons) {
  // A cap that rests on the button, comes up through the lid, and has a flange under
  // the lid so it cannot fall out.
  const d = Math.max(4, Math.min(b.width, b.length) * 0.7 + 1.5);
  const flange = Math.min(1, above - 0.15 - b.height);
  lid = lid.cut(cylinder(d + 0.5, lidT + 0.02).translate(b.x, b.y, above - 0.01));
  const cap = cylinder(d, above + lidT + 1 - b.height)
    .translate(b.x, b.y, b.height)
    .union(cylinder(d + 2, flange).translate(b.x, b.y, above - 0.15 - flange))
    .fillet(0.4, ">z");
  part(`Cap ${b.ref}`, cap, { material: "PETG", color: "red" });
}

part("Tray", tray, { material: "PETG", color: "black" });
part("Lid", lid, { material: "PETG", color: "white" });
interior([-gap, -gap, bottom + floor], [board.width + gap, board.length + gap, above]);
note(`${board.holes.length} ${board.holes[0].thread} screws cut their own thread in the tray's bosses`);
