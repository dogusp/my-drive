#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the tests of crates/local on real file systems: ext4, XFS, Btrfs, F2FS and tmpfs, with what
# a plain `cargo test` cannot have: a full disk, a second disk with its own trash, disks mounted
# inside a sync root, a disk that is away and comes back as another device, FAT and exFAT, and
# power cuts in the middle of writing. Everything happens in a small virtual machine that boots
# this computer's own kernel from an initramfs made here: nothing is mounted on this computer,
# nothing needs root, and the machine sees none of this computer's files.
#
# Usage: tools/local-tests/run.sh [--cuts N]
#   --cuts   power cuts per file system (default 5)
#
# Needs: qemu-system-x86_64 with /dev/kvm, strip, debugfs, xfs_db, cpio, xz, modprobe, setpriv, and mkfs for each file
# system. Builds with cargo as usual (CARGO_TARGET_DIR is used). Exit status: 0 everything passed,
# 1 a test failed, 2 the harness failed.
set -euo pipefail
trap 'exit 2' ERR

cuts=5
while (($#)); do
    case $1 in
        --cuts) cuts=${2:?--cuts needs a number}; shift 2 ;;
        *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
done

here=$(cd "$(dirname "$0")" && pwd)
cd "$here/../.."
# Not in /tmp by default: that is often in memory, and the disks here need gigabytes.
work=$(mktemp -d "${TMPDIR:-/var/tmp}/my-drive-local-tests.XXXXXX")
vm=
clean_up() {
    [[ -z $vm ]] || kill -9 "$vm" 2>/dev/null || true
    rm -rf "$work"
}
trap clean_up EXIT
trap 'exit 2' INT TERM

echo "Building the tests"
tree=$work/tree
mkdir -p "$tree"/{bin,dev,proc,sys,mnt,tests,modules,etc,usr,tmp,run}
ln -s bin "$tree/sbin"
cargo test --quiet -p my-drive-local --no-run --message-format=json |
    python3 -I -c '
import json, sys
for line in sys.stdin:
    message = json.loads(line)
    if message.get("executable") and message.get("profile", {}).get("test"):
        print(message["target"]["name"], message["executable"])
' >"$work/tests"
[[ -s $work/tests ]]
while read -r name path; do
    # Without debug information the machine starts in a fraction of the time.
    strip --strip-debug -o "$tree/tests/$name" "$path"
done <"$work/tests"

programs=(bash mount umount mkdir chown chmod cat sync sleep ls ln setpriv insmod poweroff btrfs
    env grep xfs_db)
for program in "${programs[@]}"; do
    cp "$(command -v "$program")" "$tree/bin/"
done
# Every library the programs and tests need, at the path they look for it.
for file in "$tree"/bin/* "$tree"/tests/*; do
    ldd "$file" 2>/dev/null | grep -o '/[^ ]*' || true
done | sort -u | while read -r library; do
    mkdir -p "$tree$(dirname "$library")"
    cp -L "$library" "$tree$library"
done

kernel=$(uname -r)
: >"$tree/modules/order"
for module in xfs f2fs vfat exfat nls_iso8859-1 nls_ascii; do
    { modprobe --show-depends "$module" 2>/dev/null || true; } | while read -r kind path _; do
        [[ $kind == insmod ]] || continue
        name=$(basename "${path%%.ko*}").ko
        [[ ! -e $tree/modules/$name ]] || continue
        case $path in
            *.xz) xz -dc "$path" ;;
            *.zst) zstd -dc "$path" ;;
            *.gz) gzip -dc "$path" ;;
            *) cat "$path" ;;
        esac >"$tree/modules/$name"
        echo "$name" >>"$tree/modules/order"
    done
done
echo 'root:x:0:0::/:/bin/bash
tester:x:1000:1000::/:/bin/bash' >"$tree/etc/passwd"
echo 'root:x:0:
tester:x:1000:' >"$tree/etc/group"
install -m 755 "$here/init.sh" "$tree/init"
(cd "$tree" && find . -print0 | cpio --null --create --quiet --format=newc --owner=0:0) \
    >"$work/initramfs"

# The disks, in the order init.sh names them: vda, vdb, ...
disk() {
    rm -f "$work/$1"
    truncate -s "$2" "$work/$1"
    shift 2
    "$@" >/dev/null
}
make_disks() {
    disk ext4 256M mkfs.ext4 -q "$work/ext4"
    disk xfs 512M mkfs.xfs -q "$work/xfs"
    disk btrfs 512M mkfs.btrfs -q "$work/btrfs"
    disk f2fs 256M mkfs.f2fs -q "$work/f2fs"
    disk small 8M mkfs.ext4 -q "$work/small"
    disk fat 64M mkfs.vfat "$work/fat"
    disk exfat 64M mkfs.exfat "$work/exfat"
    # Room for two copies of the XFS disk: one comes back as another device, one gets another UUID.
    truncate -s 512M "$work/spare"
    truncate -s 512M "$work/copy"
    damaged_disk
}
# An ext4 disk with a folder of several blocks, one of which is damaged in the middle.
damaged_disk() {
    local files=$work/files block
    rm -rf "$files"
    mkdir -p "$files/root/many"
    (cd "$files/root/many" && touch "a file with a long name to fill the blocks "{0..399})
    disk damaged 64M mkfs.ext4 -q -b 4096 -d "$files" "$work/damaged"
    block=$(debugfs -R "bmap /root/many 2" "$work/damaged" 2>/dev/null)
    [[ $block =~ ^[1-9][0-9]*$ ]]
    dd if=/dev/urandom of="$work/damaged" bs=4096 seek="$block" count=1 conv=notrunc status=none
}
make_disks

boot() {
    local drives=() name
    for name in ext4 xfs btrfs f2fs small fat exfat spare copy damaged; do
        # Writes the guest has not flushed are lost with it: the host's cache stands for the disk.
        # A comma ends a value for qemu, unless it is doubled.
        drives+=(-drive "file=${work//,/,,}/$name,format=raw,if=virtio,cache=writeback")
    done
    exec qemu-system-x86_64 -enable-kvm -cpu host -smp 4 -m 2048 -nodefaults -no-reboot \
        -display none -serial stdio -kernel "/boot/vmlinuz-$kernel" -initrd "$work/initramfs" \
        -append "console=ttyS0 quiet panic=-1 $*" "${drives[@]}" </dev/null
}

# Runs the machine to its end, or for $1 seconds, writing its console to the log.
run_machine() {
    local seconds=$1
    shift
    boot "$@" >"$work/log" 2>&1 &
    vm=$!
    for ((; seconds > 0; seconds--)); do
        kill -0 "$vm" 2>/dev/null || break
        sleep 1
    done
    kill -9 "$vm" 2>/dev/null || true
    wait "$vm" 2>/dev/null || true
    vm=
}

echo "Running on Linux $kernel"
status=0
# Long enough for a computer that is busy with other work too.
run_machine 3600 job=tests
cat "$work/log"
grep -q '^ALL PASSED' "$work/log" || status=1

make_disks
for system in ext4 xfs btrfs f2fs; do
    durable=0
    for ((cut = 1; cut <= cuts; cut++)); do
        : >"$work/log"
        boot "job=write system=$system" >"$work/log" 2>&1 &
        vm=$!
        for ((wait = 0; wait < 1800; wait++)); do
            sleep 0.1
            ! grep -q 'durable' "$work/log" || break
        done
        sleep "0.$((RANDOM % 900 + 100))"
        kill -9 "$vm"
        wait "$vm" 2>/dev/null || true
        vm=
        # The console may have been cut in the middle of a number: only whole lines count.
        last=$(sed -n 's/^.*durable \([0-9]*\)\r$/\1/p' "$work/log" | tail -1)
        if [[ -z $last ]]; then
            cat "$work/log"
            echo "FAILED: $system wrote nothing"
            exit 1
        fi
        durable=$last
        run_machine 600 job=check "system=$system"
        shown=$(sed -n 's/^.*shows \([0-9]*\)\r$/\1/p' "$work/log" | tail -1)
        if [[ -z $shown ]] || ((shown < durable)); then
            cat "$work/log"
            echo "FAILED: $system after power cut $cut: durable $durable, shows ${shown:-nothing}"
            status=1
            break
        fi
        echo "$system, power cut $cut: version $durable was durable, $shown is there, none is lost"
    done
done
((status)) || echo "Everything passed"
exit "$status"
