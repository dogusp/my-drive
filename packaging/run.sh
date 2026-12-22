#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds, checks and tests my-drive's packages, each in containers of its own distribution. CI
# (.github/workflows/packages.yml) runs this same script. It installs nothing on this machine,
# needs no root, and signs, uploads and publishes nothing.
#
# Usage: packaging/run.sh --out DIR [--commit REV] [--jobs N] [--no-test] TARGET...
#
#   TARGET      fedora, opensuse, debian13, ubuntu26.04 or flatpak
#   --out       where sources and packages go; DIR/TARGET must not exist yet
#   --commit    the commit to package (default HEAD): uncommitted changes are never packaged
#   --jobs      how many compilers run at once (default 4)
#   --no-test   build and check the packages, without installing them in a container
#
# DIR/sources holds what `package.py sources` made and is used again when it is there; DIR/TARGET
# holds the packages and SHA256SUMS. Needs podman, git, python3, cargo and xz. Exit status: 0
# everything passed.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
out="" commit=HEAD jobs=4 test=yes
targets=()
while [ $# -gt 0 ]; do
    case "$1" in
        --out | --commit | --jobs)
            [ $# -ge 2 ] || { echo "run.sh: $1 needs a value" >&2; exit 2; }
            case "$1" in
                --out) out="$2" ;;
                --commit) commit="$2" ;;
                --jobs) jobs="$2" ;;
            esac
            shift 2
            ;;
        --no-test) test=no; shift ;;
        fedora | opensuse | debian13 | ubuntu26.04 | flatpak) targets+=("$1"); shift ;;
        *) echo "run.sh: unknown argument: $1" >&2; exit 2 ;;
    esac
done
[ ${#targets[@]} -gt 0 ] || { echo "run.sh: name at least one target" >&2; exit 2; }
[ -n "$out" ] || { echo "run.sh: --out is needed" >&2; exit 2; }
mkdir -p "$out"
out="$(cd "$out" && pwd)"

base_image() {
    case "$1" in
        # The numbered release, bumped with CI's fedora job.
        fedora | flatpak) echo registry.fedoraproject.org/fedora:45 ;;
        opensuse) echo registry.opensuse.org/opensuse/tumbleweed:latest ;;
        debian13) echo docker.io/library/debian:trixie ;;
        ubuntu26.04) echo docker.io/library/ubuntu:26.04 ;;
    esac
}

container=""
cleanup() {
    if [ -n "$container" ]; then
        podman rm --force --time 5 "$container" >/dev/null 2>&1 || true
        container=""
    fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM

# The mounted folders are read as they are, not relabelled for SELinux.
options=(--security-opt label=disable --env "JOBS=$jobs")

sources="$out/sources"
[ -d "$sources" ] || python3 -I "$here/package.py" sources --out "$sources" --commit "$commit"

installed_test() {
    local target="$1" kind="$2" image="localhost/my-drive-package-test-$1"
    podman build --pull=newer --quiet --tag "$image" --build-arg "BASE=$(base_image "$target")" \
        --file "$here/containers/test-$kind.Containerfile" "$here/containers"
    container="my-drive-package-test-$target-$$"
    # SYS_PTRACE: the daemon hides itself (it is not dumpable), and the checks, as the container's
    # root, look at which file it runs.
    podman run --detach --name "$container" --systemd=always --timeout 1800 "${options[@]}" \
        --cap-add=SYS_PTRACE \
        --volume "$out/$target:/packages:ro" --volume "$here/tests:/tests:ro" "$image" >/dev/null
    # Asked again until systemd has made its socket; "degraded" is a container's normal state.
    # shellcheck disable=SC2016 # expanded by the container's shell
    podman exec "$container" timeout 120 sh -c \
        'until [ -S /run/systemd/private ]; do sleep 0.2; done; systemctl is-system-running --wait' \
        || true
    podman exec --env MY_DRIVE_PACKAGE_TESTS=1 --env "MY_DRIVE_VERSION=$(cat "$sources/VERSION")" \
        "$container" python3 -I /tests/installed_checks.py
    cleanup
}

for target in "${targets[@]}"; do
    echo "== $target"
    mkdir "$out/$target"
    case "$target" in
        fedora | opensuse) kind=rpm context="$sources" ;;
        debian13 | ubuntu26.04) kind=deb context="$sources" ;;
        flatpak) kind=flatpak context="$here/containers" ;;
    esac
    image="localhost/my-drive-package-build-$target"
    podman build --pull=newer --tag "$image" --build-arg "BASE=$(base_image "$target")" \
        --build-arg "SYSTEM=$target" --ignorefile "$here/containers/build.containerignore" \
        --file "$here/containers/$kind.Containerfile" "$context"
    run=(podman run --rm "${options[@]}" --env "SYSTEM=$target"
        --volume "$sources:/sources:ro" --volume "$here:/packaging:ro"
        --volume "$out/$target:/out")
    if [ "$kind" = flatpak ]; then
        # flatpak-builder makes a sandbox of its own inside the container (bubblewrap), which
        # needs the container's own confinement lifted; it still runs as this user, not as root.
        # The runtime comes from Flathub, so this one has a network; the build in the sandbox
        # has none. The home folder is a volume of its own, removed with the container: the runtime
        # is tens of thousands of small files, which a container's layered file system writes
        # many times slower.
        "${run[@]}" --privileged --volume /home/builder "$image" bash /packaging/containers/build-flatpak.sh
    else
        "${run[@]}" --network=none "$image" bash "/packaging/containers/build-$kind.sh"
        [ "$test" = no ] || installed_test "$target" "$kind"
    fi
    sums="$(cd "$out/$target" && find . -maxdepth 1 -type f -printf '%P\0' \
        | LC_ALL=C sort -z | xargs -0 sha256sum)"
    printf '%s\n' "$sums" > "$out/$target/SHA256SUMS"
done
echo "packages in $out"
