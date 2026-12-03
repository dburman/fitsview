#!/bin/sh
# Puts what a Linux desktop needs beside a release binary: a menu entry, its
# icon, and the script that installs the three for the current user.
#
# Usage: scripts/package-linux.sh OUT_DIR
# OUT_DIR is the folder the release archive is made from, which already holds
# the fitsview binary.

set -eu

if [ $# -ne 1 ]; then
    echo "usage: $0 OUT_DIR" >&2
    exit 2
fi
out=$1

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cp "$root/packaging/linux/fitsview.desktop" "$out/"
cp "$root/packaging/linux/install.sh" "$out/"
chmod +x "$out/install.sh"
(cd "$root" && cargo run --quiet --release -p fitsview --example make-icon -- \
    png 256 "$out/fitsview.png")
