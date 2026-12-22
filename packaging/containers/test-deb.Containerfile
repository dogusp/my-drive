# SPDX-License-Identifier: GPL-3.0-or-later
#
# A booted Debian or Ubuntu, with what a desktop login has (systemd, a user manager, the session
# bus) and nothing of my-drive or Qt: tests/installed_checks.py installs the built packages here
# as a user would. The image's policy-rc.d, which forbids packages to touch services, goes: no real
# machine has it. packaging/run.sh builds and starts it.
ARG BASE
FROM ${BASE}
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update \
    && apt-get install --yes --no-install-recommends \
        systemd systemd-sysv libpam-systemd dbus-user-session python3 util-linux procps \
    && apt-get clean \
    && rm -f /usr/sbin/policy-rc.d
RUN useradd --create-home --uid 1001 --user-group --shell /bin/bash tester
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
