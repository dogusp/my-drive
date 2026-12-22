#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# In the container of deb.Containerfile, as root, without a network: builds the source and binary
# packages as the user `builder` from /sources into /out, checks them with lintian, and makes the
# next revision of the same packages in /out/upgrade for the upgrade test. Run by
# packaging/run.sh; SYSTEM names the debian folder (debian13, ubuntu26.04).
set -euo pipefail

version="$(cat /sources/VERSION)"
epoch="$(cat /sources/SOURCE_DATE_EPOCH)"
native="${version/-/\~}"
work=/home/builder/work
install -d "$work"
tree="$work/my-drive-$version"
cp "/sources/my-drive-$version.tar.xz" "$work/my-drive_$native.orig.tar.xz"
cp "/sources/my-drive-$version-vendor.tar.xz" "$work/my-drive_$native.orig-vendor.tar.xz"
tar -C "$work" -xf "$work/my-drive_$native.orig.tar.xz"
mkdir "$tree/vendor"
tar -C "$tree/vendor" --strip-components=1 -xf "$work/my-drive_$native.orig-vendor.tar.xz"
cp -R "/sources/debian-$SYSTEM" "$tree/debian"
chown -R builder:builder "$work"

setpriv --reuid=builder --regid=builder --init-groups env --chdir="$tree" \
    HOME=/home/builder USER=builder SOURCE_DATE_EPOCH="$epoch" \
    DEB_BUILD_OPTIONS="parallel=${JOBS:-4}" \
    dpkg-buildpackage --unsigned-source --unsigned-changes --build=full

install -d /out/upgrade
find "$work" -maxdepth 1 -type f -exec cp {} /out/ \;

# The same files as the next revision: what an upgrade does is in the packages' scripts, the same
# ones, and in the version.
next() { sed -E "s/^(Version: .*)-1~/\1-2~/; s/(my-drive-daemon \(= [^)]*)-1~/\1-2~/" "$1"; }
for package in "$work"/my-drive_*.deb "$work"/my-drive-daemon_*.deb \
    "$work"/my-drive-cli_*.deb; do
    folder="$(mktemp -d)"
    dpkg-deb --raw-extract "$package" "$folder"
    next "$folder/DEBIAN/control" > "$folder/control"
    mv "$folder/control" "$folder/DEBIAN/control"
    dpkg-deb --root-owner-group --build "$folder" "/out/upgrade/$(basename "$package" | sed 's/-1~/-2~/')"
done

lintian --version
setpriv --reuid=builder --regid=builder --init-groups env HOME=/home/builder \
    lintian --info --display-info --fail-on error,warning --tag-display-limit 0 \
    "$work"/*.changes
