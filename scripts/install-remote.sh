#!/bin/sh
# Build Mantis.app and install it into ~/Applications on another Mac over SSH.
# Usage: scripts/install-remote.sh <ssh host>
set -eu
cd "$(dirname "$0")/.."
HOST="${1:?usage: install-remote.sh <ssh host>}"
./scripts/bundle.sh target >/dev/null
tar -C target -czf target/Mantis.app.tgz Mantis.app
scp -q -o BatchMode=yes target/Mantis.app.tgz "$HOST:/tmp/Mantis.app.tgz"
ssh -o BatchMode=yes "$HOST" 'pkill -x mantis 2>/dev/null; mkdir -p ~/Applications && rm -rf ~/Applications/Mantis.app && tar -C ~/Applications -xzf /tmp/Mantis.app.tgz && rm /tmp/Mantis.app.tgz && echo installed ~/Applications/Mantis.app'
