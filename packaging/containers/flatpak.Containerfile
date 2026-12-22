# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the Flatpak: flatpak-builder on Fedora. The runtime, its SDK and Flathub's linter come
# from Flathub when it runs (build-flatpak.sh). packaging/run.sh builds and runs it.
ARG BASE
FROM ${BASE}
RUN dnf install --assumeyes --setopt=install_weak_deps=False \
        flatpak flatpak-builder appstream appstream-compose desktop-file-utils librsvg2 \
        dbus-daemon python3 util-linux procps-ng binutils \
    && dnf clean all
RUN useradd --create-home --uid 1000 --user-group builder
