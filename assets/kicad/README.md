# Vendored KiCad footprints

These `.kicad_mod` files come unmodified from the official KiCad footprint
library (https://gitlab.com/kicad/libraries/kicad-footprints, `master`,
fetched 2026-11-26). They are licensed CC-BY-SA 4.0 with the KiCad library
exception, which allows unrestricted use in designs and their outputs.

Mantis parses them at build time (`mantis-core::footprint`) so pad geometry
has a second, independent source instead of being hand-entered.
