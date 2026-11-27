# Mantis

Describe a circuit board in plain words, watch it take shape in 3D, and export a package you can order from PCBWay.

Mantis is a native Mac app built entirely in Rust on [GPUI](https://www.gpui.rs). Chat is on the left; the live board is on the right, and you can click any part, pad or track to ask about it.

## Layout

| Crate | What it does |
| --- | --- |
| `mantis-core` | Board IR in integer nanometres, KiCad and EasyEDA footprint importers, part library, circuit blocks, auto-placer, two-layer autorouter, enclosures derived from the board (case, button caps, custom parts drawn as stacked prisms), wire physics, verification tiers |
| `mantis-fab` | Gerber X2, Excellon, PCBWay BOM and centroid files, order sheet, live LCSC price and stock, any-part import |
| `mantis-sim` | Gravity test: every piece, screw and off-board item as a rigid body, joined only where a thread, a plug or a stated fixing joins them |
| `mantis-render` | 3D renderer with per-pixel picking: Metal on macOS, with a CPU rasteriser as fallback and reference; runs headless |
| `mantis-agent` | Claude Opus 5.5 design agent through `aisdk`, with typed board tools |
| `mantis-app` | The GPUI app |
| `mantis-cli` | The same pipeline without a window |

## Run

```sh
cargo run --release -p mantis-app            # opens the reference board
cargo run --release -p mantis-app -- my.mantis
scripts/bundle.sh                            # builds target/Mantis.app
scripts/install-remote.sh <ssh host>         # installs it on another Mac
```

The agent needs `ANTHROPIC_API_KEY`, or paste a key into the composer on first launch.

```sh
mantis-cli demo board.mantis                 # build and route the reference board
mantis-cli check board.mantis                # run every verification tier
mantis-cli export board.mantis out/          # write the PCBWay package
mantis-cli part C25744                       # import any LCSC part and print its pins
mantis-cli chat board.mantis "add a status LED on IO10"
```

## What the checks mean

Eight tiers run on every change, and export is blocked while any error is unwaived. Tiers 1 and 2 are exact checks of stored data. Tiers 3 to 7 are rules and arithmetic against part data, PCBWay's published limits and the enclosure's fit. No circuit is simulated, so a passing board is manufacturable as drawn, not proven to work.

Tier 8, fastening, is a rigid-body simulation: the assembled product is turned six ways up under gravity and anything that moves out of place is reported. It covers gravity only, not shock, vibration or the strength of tape and glue.

## Parts and prices

PCBWay has no parts catalogue: its assembly service sources each BOM line by manufacturer part number. Mantis therefore uses distributor data. Any LCSC part can be imported with its footprint and pin table from the EasyEDA library, and price ladders and stock come from LCSC's product pages. Both endpoints are public but unofficial.

## Known limits

- Two copper layers, no copper pours, no impedance control or length matching.
- The agent's replies arrive a step at a time: `aisdk` 0.6.14 cannot complete a streamed Anthropic tool call.
- Imported parts are drawn as plain blocks in 3D, and their pin roles are inferred from pin names unless corrected.
- No BSP generation or simulation yet.

Vendored KiCad footprints in `assets/kicad` are CC-BY-SA 4.0; see the note there.
