#!/bin/sh
# Installs Platzwart from this folder: the program, its entry in the
# application menu and its icon. For the current user into ~/.local, or for
# everyone into a prefix:
#
#   ./install.sh                         # ~/.local
#   sudo ./install.sh /usr/local         # everyone
#   ./install.sh --uninstall [prefix]    # remove it again
set -eu

here=$(cd "$(dirname "$0")" && pwd)
uninstall=
if [ "${1:-}" = "--uninstall" ]; then
    uninstall=1
    shift
fi
prefix=${1:-"$HOME/.local"}
bin="$prefix/bin/platzwart"
desktop="$prefix/share/applications/platzwart.desktop"
svg="$prefix/share/icons/hicolor/scalable/apps/platzwart.svg"
png="$prefix/share/icons/hicolor/256x256/apps/platzwart.png"

if [ -n "$uninstall" ]; then
    rm -f "$bin" "$desktop" "$svg" "$png"
    echo "Platzwart removed from $prefix"
else
    mkdir -p "$(dirname "$bin")" "$(dirname "$desktop")" "$(dirname "$svg")" "$(dirname "$png")"
    cp "$here/platzwart" "$bin"
    chmod 755 "$bin"
    # The full path: ~/.local/bin is not on every PATH.
    sed "s|^Exec=platzwart|Exec=$bin|" "$here/platzwart.desktop" > "$desktop"
    cp "$here/platzwart.svg" "$svg"
    cp "$here/platzwart-256.png" "$png"
    echo "Platzwart installed: $bin"
fi

# The menu and the icons show the change without logging out.
if command -v update-desktop-database > /dev/null 2>&1; then
    update-desktop-database -q "$prefix/share/applications" || true
fi
if command -v gtk-update-icon-cache > /dev/null 2>&1; then
    gtk-update-icon-cache -q -t "$prefix/share/icons/hicolor" || true
fi
