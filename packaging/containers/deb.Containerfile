# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the .deb packages: Debian or Ubuntu with debian/control's own Build-Depends and lintian.
# Debian 13's Rust (1.85) is older than the workspace's minimum, so there rustc and cargo come from
# trixie-backports, Debian's own newer build; everything else, Qt above all, from the release.
# packaging/run.sh builds it; the packages are then built in it without a network.
ARG BASE
FROM ${BASE}
ENV DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8
ARG SYSTEM
COPY debian-${SYSTEM} /tmp/source/debian
RUN . /etc/os-release \
    && backports= \
    && if [ "$ID" = debian ]; then \
        backports="$VERSION_CODENAME-backports"; \
        printf 'Types: deb\nURIs: http://deb.debian.org/debian\nSuites: %s\nComponents: main\nSigned-By: /usr/share/keyrings/debian-archive-keyring.gpg\n' \
            "$backports" > /etc/apt/sources.list.d/backports.sources; \
    fi \
    && apt-get update \
    && if [ -n "$backports" ]; then \
        apt-get install --yes --no-install-recommends --target-release "$backports" rustc cargo; \
    fi \
    && apt-get install --yes --no-install-recommends dpkg-dev lintian util-linux \
    && apt-get build-dep --yes --no-install-recommends /tmp/source \
    && rm -rf /var/lib/apt/lists/*
RUN useradd --create-home builder
