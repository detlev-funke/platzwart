#!/usr/bin/env bash
# Builds Platzwart for Linux (x86_64) and packs it twice into dist/, each
# with its SHA-256 checksum:
#
#   Platzwart-<version>-linux-x64.tar.gz   unpack anywhere; ./platzwart starts
#                                          it, ./install.sh adds it to the menu
#   Platzwart-<version>-linux-x64.deb      for Debian and Ubuntu (apt install ./…)
#
# Runs on Linux x86_64 with the build dependencies listed in README.md and
# dpkg-dev (dpkg-deb, dpkg-shlibdeps) – locally and in the release workflow.
#
#   packaging/linux/package.sh
#
# The program needs the glibc of the system it was built on, or a newer one:
# the release is built in an Ubuntu 22.04 container (glibc 2.35).
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"

# The version is set once for all crates in [workspace.package].
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
[ -n "$version" ] || { echo "No version found in Cargo.toml" >&2; exit 1; }

cargo build --release --locked -p platzwart
# The crates built in and their licenses, fresh from Cargo.lock.
cargo run --quiet --locked --manifest-path tools/notices/Cargo.toml

name="Platzwart-$version-linux-x64"
dist="$root/dist"
work="$dist/work"
rm -rf "$work" "$dist/$name.tar.gz" "$dist/$name.tar.gz.sha256" "$dist/$name.deb" "$dist/$name.deb.sha256"
mkdir -p "$work"

# The archive: the program (without its symbol table), menu entry, icons,
# install script and the texts.
stage="$work/$name"
mkdir -p "$stage"
install -m 0755 -s target/release/platzwart "$stage/platzwart"
install -m 0755 packaging/linux/install.sh "$stage/install.sh"
install -m 0644 packaging/linux/platzwart.desktop assets/platzwart.svg assets/platzwart-256.png \
    README.md CHANGELOG.md LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES.txt "$stage/"
tar -C "$work" --owner=0 --group=0 --numeric-owner -czf "$dist/$name.tar.gz" "$name"

# The Debian package: the same files where the system looks for them.
deb="$work/deb"
docs="$deb/usr/share/doc/platzwart"
mkdir -p "$deb/DEBIAN" "$deb/usr/bin" "$deb/usr/share/applications" \
    "$deb/usr/share/icons/hicolor/scalable/apps" "$deb/usr/share/icons/hicolor/256x256/apps" "$docs"
install -m 0755 "$stage/platzwart" "$deb/usr/bin/platzwart"
install -m 0644 packaging/linux/platzwart.desktop "$deb/usr/share/applications/platzwart.desktop"
install -m 0644 assets/platzwart.svg "$deb/usr/share/icons/hicolor/scalable/apps/platzwart.svg"
install -m 0644 assets/platzwart-256.png "$deb/usr/share/icons/hicolor/256x256/apps/platzwart.png"
install -m 0644 README.md CHANGELOG.md LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES.txt "$docs/"

# The libraries the program is linked with, as packages (dpkg-shlibdeps
# wants a debian/control beside it). Loaded only at run time, so not found
# there: libwayland-client (Wayland) and Vulkan or, failing that, EGL to draw
# with.
mkdir -p "$work/debian"
printf 'Source: platzwart\n\nPackage: platzwart\nArchitecture: amd64\n' > "$work/debian/control"
linked="$(cd "$work" && dpkg-shlibdeps -O deb/usr/bin/platzwart | sed -n 's/^shlibs:Depends=//p')"
[ -n "$linked" ] || { echo "dpkg-shlibdeps found no libraries" >&2; exit 1; }
size="$(du -sk --exclude=DEBIAN "$deb" | cut -f1)"
cat > "$deb/DEBIAN/control" <<EOF
Package: platzwart
Version: $version
Section: utils
Priority: optional
Architecture: amd64
Maintainer: Detlev Funke
Installed-Size: $size
Depends: $linked, libwayland-client0, libvulkan1 | libegl1
Recommends: xdg-utils, mesa-vulkan-drivers
Description: File manager that knows where your disk space went
 Platzwart scans the drives and shows how big every folder is: folder tree,
 lists and a treemap, with search, previews, archives, SSH hosts and a
 console.
EOF
dpkg-deb --root-owner-group -Zxz --build "$deb" "$dist/$name.deb" > /dev/null
rm -rf "$work"

cd "$dist"
sha256sum "$name.tar.gz" > "$name.tar.gz.sha256"
sha256sum "$name.deb" > "$name.deb.sha256"
echo "$dist/$name.tar.gz"
echo "$dist/$name.deb"
cat "$name.tar.gz.sha256" "$name.deb.sha256"
