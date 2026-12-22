#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the installed programs, offline, from the crates in vendor/. Every package build runs this
# one script (rpm/my-drive.spec, debian/rules, the Flatpak manifest), so they all build the same
# way. Run in the top folder of an unpacked source tree. The compilers' flags come from the
# caller's environment (CFLAGS, CXXFLAGS, RUSTFLAGS): the distribution's hardening is kept.
# CARGO_TARGET_DIR and CARGO_BUILD_JOBS work as they do for cargo.
set -eu

[ -f Cargo.lock ] || { echo "build-programs.sh: run it in the top folder of the source" >&2; exit 1; }
[ -d vendor ] || { echo "build-programs.sh: no vendor/ (packaging/package.py sources makes it)" >&2; exit 1; }

mkdir -p .cargo
cat > .cargo/config.toml <<'CONFIG'
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
CONFIG

# The window's C and C++ code includes libwayland's and libxcb's headers, which openSUSE keeps in a
# folder of their own.
headers="$(pkg-config --cflags wayland-client xcb)"
CFLAGS="${CFLAGS:-} $headers"
CXXFLAGS="${CXXFLAGS:-} $headers"
export CFLAGS CXXFLAGS

# Nothing of the builder's own cargo folder takes part.
CARGO_HOME="$PWD/.cargo-home"
CARGO_INCREMENTAL=0
export CARGO_HOME CARGO_INCREMENTAL

# A new program is added here, in install.sh, and to each package (packaging/README.md).
exec cargo build --locked --offline --release --package my-drived \
    --package my-drive --package my-drive-cli
