# SPDX-License-Identifier: GPL-3.0-or-later
#
# A booted Fedora or openSUSE, with what a desktop login has (systemd, a user manager, the session
# bus) and nothing of my-drive or Qt: tests/installed_checks.py installs the built packages here
# as a user would. packaging/run.sh builds and starts it.
ARG BASE
FROM ${BASE}
RUN if command -v dnf >/dev/null; then \
        dnf install --assumeyes --setopt=install_weak_deps=False \
            systemd systemd-pam dbus-broker python3 util-linux procps-ng \
        && dnf clean all; \
    else \
        zypper --non-interactive refresh \
        && zypper --non-interactive install --no-recommends \
            systemd dbus-1 dbus-broker python3 util-linux procps shadow \
        && zypper clean --all; \
    fi
RUN useradd --create-home --uid 1001 --user-group tester
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/lib/systemd/systemd"]
