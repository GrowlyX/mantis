#!/bin/sh
# Rebuild what the CAD engine draws stickers with:
#   crates/mantis-cad/src/stickers.js    React, react-dom's static renderer and sucrase, as one script
#   crates/mantis-cad/assets/icons-*.json the Tabler icon set, as nodes a component can draw
# All three are MIT licensed; see crates/mantis-cad/assets/NOTICE.
set -eu
cd "$(dirname "$0")/sticker-runtime"
bun install --silent
bun build entry.js --target=browser --format=iife --minify --define 'process.env.NODE_ENV="production"' --outfile=../../crates/mantis-cad/src/stickers.js
# Without the spacing, which is most of their size.
for kind in outline filled; do
  node -e 'const fs = require("fs"); fs.writeFileSync(process.argv[2], JSON.stringify(JSON.parse(fs.readFileSync(process.argv[1], "utf8"))))' "node_modules/@tabler/icons/tabler-nodes-$kind.json" "../../crates/mantis-cad/assets/icons-$kind.json"
done
version() { node -p "JSON.parse(require('fs').readFileSync('node_modules/$1/package.json', 'utf8')).version"; }
echo "react $(version react), sucrase $(version sucrase), tabler icons $(version @tabler/icons)"
