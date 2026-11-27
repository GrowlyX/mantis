#!/bin/sh
# Make assets/Mantis.icns from the brand kit's app icon tile.
# Usage: scripts/make-icon.sh <mantis-icon-gradient-1024.png>
#
# macOS draws an app's icon as given, so the tile is set at 824 points in a 1024
# canvas, which is the size the system's own icons keep, with clear space round it.
set -eu
cd "$(dirname "$0")/.."
SRC="${1:?usage: make-icon.sh <1024 px icon tile>}"
WORK="$(mktemp -d)"
SET="$WORK/Mantis.iconset"
mkdir -p "$SET" assets
sips -Z 824 "$SRC" --out "$WORK/tile.png" >/dev/null
sips -p 1024 1024 "$WORK/tile.png" --out "$WORK/icon.png" >/dev/null
for size in 16 32 128 256 512; do
  sips -Z "$size" "$WORK/icon.png" --out "$SET/icon_${size}x${size}.png" >/dev/null
  sips -Z "$((size * 2))" "$WORK/icon.png" --out "$SET/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$SET" -o assets/Mantis.icns
rm -rf "$WORK"
echo assets/Mantis.icns
