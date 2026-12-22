#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# In the container of flatpak.Containerfile, as root: builds the Flatpak from /sources/flatpak as
# the user `builder`, runs Flathub's linter on the manifest and on the result, installs it for
# that user, runs tests/flatpak_checks.py and writes the bundle into /out. Run by packaging/run.sh.
set -euo pipefail

if [ "$(id -u)" = 0 ]; then
    install -d -o builder -g builder /home/builder/work /run/user/1000
    cp -R /sources/flatpak/. /home/builder/work/
    chown -R builder:builder /home/builder/work
    # Flatpak asks the system bus about sessions; without one it only warns.
    setpriv --reuid=builder --regid=builder --init-groups env -i \
        PATH=/usr/bin:/bin HOME=/home/builder USER=builder LANG=C.UTF-8 \
        XDG_RUNTIME_DIR=/run/user/1000 JOBS="${JOBS:-4}" \
        SOURCE_DATE_EPOCH="$(cat /sources/SOURCE_DATE_EPOCH)" \
        VERSION="$(cat /sources/VERSION)" \
        dbus-run-session -- bash "$0"
    cp /home/builder/work/*.flatpak /out/
    exit 0
fi

id=io.github.dogusp.MyDrive
cd /home/builder/work
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak-builder --user --install-deps-from=flathub --install-deps-only --disable-rofiles-fuse \
    build "$id.yml"
flatpak install --user --noninteractive flathub org.flatpak.Builder
echo "runtime: $(flatpak info --user --show-commit org.kde.Platform//6.11)"

# Downloads first; then the build itself, which has no network inside its sandbox.
flatpak-builder --user --download-only build "$id.yml"
flatpak-builder --user --disable-rofiles-fuse --disable-download --jobs="$JOBS" \
    --override-source-date-epoch="$SOURCE_DATE_EPOCH" --repo=repo --force-clean build "$id.yml"

lint() {
    echo "== flatpak-builder-lint $1"
    flatpak run --user --filesystem=/home/builder/work --command=flatpak-builder-lint \
        org.flatpak.Builder --exceptions "$@"
}
python3 -I /packaging/tests/flatpak_lint.py manifest \
    <(lint manifest "$id.yml" 2>&1 || true)
python3 -I /packaging/tests/flatpak_lint.py repo \
    <(lint repo repo 2>&1 || true)

flatpak build-bundle repo "$id-$VERSION-$(uname -m).flatpak" "$id" \
    --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user --noninteractive "./$id-$VERSION-$(uname -m).flatpak"
python3 -I /packaging/tests/flatpak_checks.py "$VERSION"
