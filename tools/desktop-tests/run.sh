#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the my-drive window and daemon on GNOME and on KDE Plasma's KWin, each in a throw-away
# rootless podman container, and drives them with real key events through the compositor; checks
# the window's X11 path under Xvfb and Openbox in a third; and checks the packaged systemd user
# unit under systemd and dbus-broker in a fourth. Never touches
# the session you run it from: each container has its own compositor or init, session bus and
# user. See README.md.
#
# Usage: tools/desktop-tests/run.sh [--build] [--desktop gnome|kde|x11|systemd|all] [--bin DIR]
#                                   [--out DIR] [--render-node DEVICE] [-- drive.py options...]
#   (options after -- go to drive.py on GNOME and KDE; the X11 and systemd checks take none and
#   refuse any, with exit status 2)
#   --build        rebuild the images from scratch, with a newer base image if there is one
#   --desktop      gnome, kde, x11 (Xvfb and Openbox: the window's X11 path), systemd (the
#                  packaged user unit under systemd and dbus-broker, window offscreen) or all
#                  (default)
#   --bin          the folder holding my-drive and my-drived (default: target/debug)
#   --out          where screenshots, logs and results.json go (default: a new folder under
#                  ${TMPDIR:-/tmp})
#   --render-node  the GPU render node KWin draws with (default: the first /dev/dri/renderD*
#                  whose driver Mesa has; the NVIDIA driver's own user space is not in the image)
#
# The binaries are built on the host against its Qt; each image records its own qt6-qtbase
# version, and an image whose Qt differs from the host's is rebuilt (or the run stops with exit
# status 2 when the rebuilt one still differs). Exit status: 0 everything passed, 1 a check
# failed, 2 the harness failed (a wrong command line included). Ctrl+C removes the containers
# and exits with 2.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../.." && pwd)
fedora_release=45
# Where each image records what it was built with (the Containerfiles write it).
image_data=/usr/share/my-drive-desktop-tests
# The longest a container may live, in seconds, before podman kills it (README: "Containers"):
# a passing run takes about a minute, one whose checks time out a few.
container_timeout=600

die() {
    echo "run.sh: $*" >&2
    exit 2
}

# --- the command line ---------------------------------------------------------------------------

# Every option that takes a value: it is there and not empty.
need_value() {
    if [ $# -lt 2 ] || [ -z "$2" ]; then
        die "$1 needs a value (see --help)"
    fi
}

# Podman's --volume and --device split on ':', so a path holding one cannot be mounted.
no_colon() {
    case "$2" in
        *:*) die "$1: podman cannot mount a path that holds ':': $2" ;;
    esac
}

build=0
desktops=(gnome kde x11 systemd)
bin=$repo/target/debug
out=
render_node=
extra=()
while [ $# -gt 0 ]; do
    case "$1" in
        --build) build=1 ;;
        --desktop)
            need_value "$@"
            case "$2" in
                all) desktops=(gnome kde x11 systemd) ;;
                gnome | kde | x11 | systemd) desktops=("$2") ;;
                *) die "--desktop takes gnome, kde, x11, systemd or all, not: $2" ;;
            esac
            shift
            ;;
        --bin)
            need_value "$@"
            [ -d "$2" ] || die "--bin: no such folder: $2"
            bin=$(cd "$2" && pwd)
            shift
            ;;
        --out)
            need_value "$@"
            out=$2
            shift
            ;;
        --render-node)
            need_value "$@"
            [ -c "$2" ] || die "--render-node: not a character device: $2"
            render_node=$2
            shift
            ;;
        --) shift; extra=("$@"); break ;;
        -h | --help) awk 'NR < 3 { next } !/^#/ { exit } { sub(/^# ?/, ""); print }' "$0"; exit 0 ;;
        *) die "unknown option: $1 (see --help)" ;;
    esac
    shift
done

for binary in my-drive my-drived; do
    if [ ! -x "$bin/$binary" ]; then
        die "$bin/$binary is missing; build it first:" \
            "cargo build -p my-drive -p my-drived --features my-drive/dev-unchecked-daemon --locked"
    fi
done
for desktop in "${desktops[@]}"; do
    if [ "$desktop" = systemd ] && [ ! -x "$bin/my-drive-cli" ]; then
        die "$bin/my-drive-cli is missing; build it first: cargo build -p my-drive-cli --locked"
    fi
    if [ "$desktop" != systemd ] && [ ! -x "$bin/examples/fake_daemon" ]; then
        die "$bin/examples/fake_daemon is missing; build it first:" \
            "cargo build -p my-drive --example fake_daemon --locked"
    fi
done
no_colon --bin "$bin"
no_colon "the repository" "$repo"
[ -z "$out" ] || no_colon --out "$out"
[ -z "$render_node" ] || no_colon --render-node "$render_node"
if [ -z "$out" ]; then
    out=$(mktemp -d "${TMPDIR:-/tmp}/my-drive-desktop-tests.XXXXXX")
elif [ -e "$out" ]; then
    [ -d "$out" ] || die "--out: not a folder: $out"
else
    # A new folder only: its parent must exist, so a mistyped path is not created wholesale.
    [ -d "$(dirname "$out")" ] || die "--out: no such folder: $(dirname "$out")"
    mkdir -m 0700 "$out" || die "--out: cannot create $out"
fi
out=$(cd "$out" && pwd)
no_colon --out "$out"

# The Qt the binaries were built against: the host's.
if ! host_qt=$(rpm -q --queryformat '%{VERSION}-%{RELEASE}\n' qt6-qtbase 2>/dev/null | sort -u) ||
    [ -z "$host_qt" ]; then
    die "the host has no qt6-qtbase package: the binaries must be built on Fedora $fedora_release" \
        "against its Qt (README: \"The images\")"
fi

# --- containers and signals --------------------------------------------------------------------

# Every container this run starts; whatever is still there when the script ends, for any reason,
# is removed.
containers=()
job=
work=$(mktemp -d "${TMPDIR:-/tmp}/my-drive-desktop-tests-run.XXXXXX")

# shellcheck disable=SC2329  # invoked by the EXIT trap below
cleanup() {
    if [ ${#containers[@]} -gt 0 ]; then
        podman rm --force --ignore --time 5 "${containers[@]}" >/dev/null 2>&1 || true
    fi
    # The podman client of a removed container ends by itself.
    if [ -n "$job" ]; then
        wait "$job" 2>/dev/null || true
    fi
    rm -rf "$work"
}
trap cleanup EXIT
trap 'echo "run.sh: interrupted; removing the containers" >&2; exit 2' INT TERM

# Runs a command in the background and waits for it: bash runs a trap only after the foreground
# command ends, so a command in the foreground would hold Ctrl+C back until it finished.
supervise() {
    local status=0
    "$@" &
    job=$!
    wait "$job" || status=$?
    job=
    return "$status"
}

# The same, with the command's output on the terminal and in a log (the status is the
# command's: pipefail).
supervise_logged() {
    local log=$1 status=0
    shift
    "$@" 2>&1 | tee "$log" &
    job=$!
    wait "$job" || status=$?
    job=
    return "$status"
}

# 0 and 1 are the checks' own verdicts; anything else (podman's 125 to 127, a container killed
# at its --timeout, a signal) means the harness did not get to a verdict.
verdict() {
    case "$1" in
        0 | 1) echo "$1" ;;
        *) echo 2 ;;
    esac
}

# --- images ------------------------------------------------------------------------------------

# Builds $image; with "fresh", from scratch on the newest base image (--build, or a stale Qt).
build_image() {
    local args=(--build-arg "FEDORA_RELEASE=$fedora_release" --tag "$image"
        --file "$here/$desktop.Containerfile")
    if [ "$1" = fresh ]; then
        args+=(--pull=newer --no-cache)
    fi
    supervise podman build "${args[@]}" "$here" || die "podman build of $image failed"
}

# Sets image_qt to the qt6-qtbase version $image recorded when it was built (empty if none).
read_image_qt() {
    local name=my-drive-desktop-tests-qt-$desktop-$$
    containers+=("$name")
    image_qt=
    if supervise podman run --rm --name "$name" --network=none --timeout 120 "$image" \
        cat "$image_data/qt6-qtbase.version" >"$work/qt" 2>/dev/null; then
        image_qt=$(cat "$work/qt")
    fi
}

# Builds $image (from podman's layer cache, so only what its Containerfile or the files it
# copies changed is built again; or from scratch when asked to) and makes sure its Qt is the
# host's.
ensure_image() {
    local fresh=0
    if [ "$build" = 1 ]; then
        build_image fresh
        fresh=1
    else
        build_image cached
    fi
    read_image_qt
    if [ "$image_qt" != "$host_qt" ] && [ "$fresh" = 0 ]; then
        echo "run.sh: $image has qt6-qtbase ${image_qt:-(not recorded)}, the host $host_qt;" \
            "rebuilding it" >&2
        build_image fresh
        read_image_qt
    fi
    if [ "$image_qt" != "$host_qt" ]; then
        die "$image has qt6-qtbase ${image_qt:-(not recorded)} but the host, whose Qt the" \
            "binaries were built against, has $host_qt. Bring the host up to date" \
            "(sudo dnf upgrade --refresh), rebuild the binaries and run again; if the host is" \
            "ahead of Fedora's repositories, wait for them and run with --build."
    fi
}

# KWin composites with OpenGL only, so its container needs a render node (a render node draws
# off screen; it shows nothing on your displays). Mesa's drivers are in the image; NVIDIA's
# proprietary user space is not.
find_render_node() {
    local node driver
    for node in /dev/dri/renderD*; do
        [ -c "$node" ] || continue
        driver=$(basename "$(readlink -f "/sys/class/drm/$(basename "$node")/device/driver")")
        if [ "$driver" != nvidia ]; then
            echo "$node"
            return 0
        fi
    done
    return 1
}

# --- the targets -------------------------------------------------------------------------------

status=0
for desktop in "${desktops[@]}"; do
    image=localhost/my-drive-desktop-$desktop:$fedora_release
    ensure_image
    devices=()
    caps=()
    # No program in the GNOME and KDE containers gains privileges through setuid or file
    # capabilities. Not for systemd: there it would give every process no_new_privs, and the
    # check that the unit itself sets it on the daemon could no longer tell (README).
    privileges=(--security-opt no-new-privileges)
    if [ "$desktop" = systemd ]; then
        privileges=()
    fi
    if [ "$desktop" = kde ]; then
        if [ -z "$render_node" ]; then
            render_node=$(find_render_node) ||
                die "KWin needs a GPU render node and none with a Mesa driver was found; pass --render-node"
            no_colon --render-node "$render_node"
        fi
        devices=(--device "$render_node")
        # kwin_wayland carries CAP_SYS_NICE as a file capability (for its real-time thread),
        # and a program with a file capability outside the container's bounding set cannot be
        # started at all. GNOME Shell has none.
        caps=(--cap-add=SYS_NICE)
    fi
    echo "== $desktop: output in $out/$desktop"
    [ -d "$out/$desktop" ] || mkdir -m 0700 "$out/$desktop"
    base=$(podman image inspect --format \
        '{{index .Annotations "org.opencontainers.image.base.name"}}@{{index .Annotations "org.opencontainers.image.base.digest"}}' \
        "$image")
    image_id=$(podman image inspect --format '{{.Id}}' "$image")
    # What every container gets, and why: README "Containers".
    options=(
        --network=none
        --security-opt label=disable
        "--userns=keep-id:uid=1000,gid=1000"
        --user root
        --env MY_DRIVE_DESKTOP_TESTS=1
        --env "MY_DRIVE_IMAGE=$image sha256:$image_id"
        --env "MY_DRIVE_BASE_IMAGE=$base"
        --volume "$bin/my-drive:/opt/my-drive/bin/my-drive:ro"
        --volume "$bin/my-drived:/opt/my-drive/bin/my-drived:ro"
        --volume "$repo/packaging/dbus/io.github.dogusp.MyDrive.Daemon.service:/opt/my-drive/share/io.github.dogusp.MyDrive.Daemon.service:ro"
        --volume "$repo/packaging/systemd/my-drived.service:/opt/my-drive/share/my-drived.service:ro"
        --volume "$repo/packaging/desktop:/opt/my-drive/share/desktop:ro"
        --volume "$repo/packaging/icons:/opt/my-drive/share/icons:ro"
        --volume "$here/scripts:/opt/desktop-tests:ro"
        --volume "$out:/out"
    )
    if [ "$desktop" != systemd ]; then
        options+=(--volume "$bin/examples/fake_daemon:/opt/my-drive/bin/fake_daemon:ro")
    else
        options+=(--volume "$bin/my-drive-cli:/opt/my-drive/bin/my-drive-cli:ro")
    fi
    name=my-drive-desktop-tests-$desktop-$$
    containers+=("$name")
    result=0
    if [ "$desktop" = systemd ]; then
        # systemd as PID 1, booted in the background; the checks run in it with `podman exec`
        # and the container is removed afterwards.
        if ! supervise podman run --detach --rm --name "$name" --timeout "$container_timeout" \
            --systemd=always "${options[@]}" "$image" >/dev/null; then
            echo "run.sh: the systemd container did not start" >&2
            result=2
        else
            # `--wait` waits for the boot, but fails at once while systemd has not made its
            # socket yet, which a busy machine shows: asked again until it has, within the limit.
            # shellcheck disable=SC2016 # expanded by the container's shell
            supervise podman exec "$name" timeout 120 sh -c \
                'until [ -S /run/systemd/private ]; do sleep 0.2; done
                 exec systemctl is-system-running --wait' \
                >"$work/state" 2>&1 || true
            state=$(tail -n 1 "$work/state")
            case "$state" in
                running | degraded)
                    supervise_logged "$out/$desktop/session.log" \
                        podman exec --env MY_DRIVE_DESKTOP_TESTS=1 \
                        --env "MY_DRIVE_IMAGE=$image sha256:$image_id" \
                        --env "MY_DRIVE_BASE_IMAGE=$base" \
                        "$name" python3 -I /opt/desktop-tests/systemd_checks.py "${extra[@]}" ||
                        result=$?
                    ;;
                *)
                    echo "run.sh: systemd did not finish booting within 120 s: ${state:-no answer}" >&2
                    result=2
                    ;;
            esac
        fi
        podman rm --force --ignore --time 10 "$name" >/dev/null 2>&1 || true
    else
        supervise_logged "$out/$desktop/session.log" \
            podman run --rm --name "$name" --timeout "$container_timeout" \
            "${options[@]}" "${privileges[@]}" "${caps[@]}" "${devices[@]}" \
            "$image" bash /opt/desktop-tests/entrypoint.sh "$desktop" "${extra[@]}" ||
            result=$?
    fi
    if [ "$(verdict "$result")" != "$result" ]; then
        echo "run.sh: $desktop ended with status $result (podman, a timeout or a signal):" \
            "a harness failure" >&2
    fi
    result=$(verdict "$result")
    echo "== $desktop: exit status $result"
    if [ "$result" -gt "$status" ]; then
        status=$result
    fi
done
echo "Screenshots, logs and results: $out"
exit "$status"
