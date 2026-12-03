#!/bin/sh
# Installs fitsview for whoever runs it: the program in ~/.local/bin, and an
# entry with its icon in the desktop's list of applications, so it can be
# started from there and offered for opening FITS files.
#
# Nothing outside your home folder is touched, and nothing needs sudo. To take
# it away again, delete the three files this prints.
#
# Usage: ./install.sh

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
bin="$HOME/.local/bin"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
apps="$data/applications"
icons="$data/icons/hicolor/256x256/apps"

mkdir -p "$bin" "$apps" "$icons"
install -m 755 "$here/fitsview" "$bin/fitsview"
install -m 644 "$here/fitsview.png" "$icons/fitsview.png"

# The entry names the program by its full path, because a desktop session's
# PATH does not always include ~/.local/bin. A path the entry's quoting rules
# would need escapes for is left to PATH instead.
case "$bin" in
    *[\"\`\$\\\|\&]*) program=fitsview ;;
    *) program="\"$bin/fitsview\"" ;;
esac
sed "s|^Exec=fitsview |Exec=$program |" "$here/fitsview.desktop" > "$apps/fitsview.desktop"
chmod 644 "$apps/fitsview.desktop"

# Both refresh caches some desktops read; neither is needed by all of them,
# and a desktop without them notices the new files on its own.
update-desktop-database "$apps" >/dev/null 2>&1 || true
gtk-update-icon-cache -q "$data/icons/hicolor" >/dev/null 2>&1 || true

echo "Installed:"
echo "  $bin/fitsview"
echo "  $apps/fitsview.desktop"
echo "  $icons/fitsview.png"
case ":$PATH:" in
    *":$bin:"*) ;;
    *) echo "To start it from a terminal too, add $bin to your PATH." ;;
esac
