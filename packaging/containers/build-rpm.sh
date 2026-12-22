#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# In the container of rpm.Containerfile, as root, without a network: builds the packages as the
# user `builder` from /sources into /out, checks them with rpmlint, and builds release 2 of the
# same programs into /out/upgrade for the upgrade test. Run by packaging/run.sh.
set -euo pipefail

epoch="$(cat /sources/SOURCE_DATE_EPOCH)"
top=/home/builder/rpmbuild
install -d -o builder -g builder "$top" "$top/SOURCES" /home/builder/target
install -o builder -g builder -m 0644 /sources/*.tar.xz "$top/SOURCES/"
install -o builder -g builder -m 0644 /sources/my-drive.spec "$top/my-drive.spec"

# The commit's time stamp everywhere and a fixed host name: the same input gives the same bytes.
# The target folder is outside the build tree, so the second build has only to link and pack.
rpm_build() {
    setpriv --reuid=builder --regid=builder --init-groups env --chdir="$top" \
        HOME=/home/builder USER=builder SOURCE_DATE_EPOCH="$epoch" \
        CARGO_TARGET_DIR=/home/builder/target \
        rpmbuild --define "_topdir $top" --define "_buildhost localhost" \
        --define "_smp_build_ncpus ${JOBS:-4}" \
        --define "use_source_date_epoch_as_buildtime 1" \
        --define "clamp_mtime_to_source_date_epoch 1" \
        --define "build_mtime_policy clamp_to_source_date_epoch" "$@" "$top/my-drive.spec"
}

rpm_build -ba
install -d /out/upgrade
cp "$top"/RPMS/*/*.rpm "$top"/SRPMS/*.rpm /out/

rm -rf "$top/RPMS"
rpm_build --define 'my_drive_release 2' --define 'debug_package %{nil}' -bb
cp "$top"/RPMS/*/*.rpm /out/upgrade/

rpmlint --version
# Warnings fail too: what is right as it is stands in rpmlint.toml with its reason.
# The debug packages are rpm's own work, separated symbols that look broken to it by design.
mapfile -t packages < <(find /out -maxdepth 1 -name '*.rpm' ! -name '*-debug*' | sort)
rpmlint --strict --config /packaging/rpm/rpmlint.toml "${packages[@]}"
