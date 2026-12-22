#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The first program of run.sh's virtual machine: mounts its disks and runs the tests as a plain
# user. Never run anywhere else.
export PATH=/bin
if (($$ != 1)); then
    echo "only run.sh's virtual machine runs this" >&2
    exit 2
fi
mount -t proc proc /proc
mount -t sysfs sys /sys
[[ -e /dev/vda ]] || mount -t devtmpfs dev /dev
mkdir -p /dev/shm
mount -t tmpfs -o mode=1777 shm /dev/shm
chmod 755 / /mnt
while read -r module; do
    insmod "/modules/$module" || echo "no $module"
done </modules/order

job= system=
for word in $(</proc/cmdline); do
    case $word in
        job=*) job=${word#*=} ;;
        system=*) system=${word#*=} ;;
    esac
done

declare -A device=([ext4]=vda [xfs]=vdb [btrfs]=vdc [f2fs]=vdd)
as_user() {
    setpriv --reuid=1000 --regid=1000 --clear-groups env RUST_BACKTRACE=1 HOME=/ "$@"
}
failed=0
run() {
    echo "== $*"
    as_user "$@" || { echo "FAILED: $*"; failed=1; }
}
finish() {
    sync
    poweroff -f
}
attach() {
    mkdir -p "/mnt/$1"
    mount "/dev/${device[$1]}" "/mnt/$1" -t "$1" || { echo "FAILED: mount $1"; failed=1; }
}

case $job in
    write | check)
        attach "$system"
        mkdir -p "/mnt/$system/power"
        chown 1000:1000 "/mnt/$system/power"
        test=power_cut_1_write
        [[ $job == write ]] || test=power_cut_2_check
        run env "MY_DRIVE_LOCAL_POWER=/mnt/$system/power" \
            /tests/disks --ignored --exact "$test" --nocapture
        finish
        ;;
esac

for system in ext4 xfs btrfs f2fs; do
    attach "$system"
done
mkdir -p /mnt/tmpfs /mnt/small /mnt/fat /mnt/exfat
mount -t tmpfs -o mode=755 tmpfs /mnt/tmpfs
mount -t ext4 /dev/vde /mnt/small
mount -t vfat -o uid=1000,gid=1000 /dev/vdf /mnt/fat
mount -t exfat -o uid=1000,gid=1000 /dev/vdg /mnt/exfat
# Some mkfs give the top folder to whoever ran it; then a trash could be made there.
chown 0:0 /mnt/{ext4,xfs,btrfs,f2fs,tmpfs}
chmod 755 /mnt/{ext4,xfs,btrfs,f2fs,tmpfs}
chown 1000:1000 /mnt/small

for system in ext4 xfs btrfs f2fs tmpfs; do
    mkdir "/mnt/$system/tests"
    chown 1000:1000 "/mnt/$system/tests"
    for test in moving roots scanning writing mapped killed; do
        run env "MY_DRIVE_LOCAL_TEST_DIR=/mnt/$system/tests" "/tests/$test" --test-threads=4
    done
done

export MY_DRIVE_LOCAL_TEST_DIR=/mnt/ext4/tests
one() {
    local test=$1
    shift
    run env "$@" /tests/disks --ignored --exact "$test" --nocapture
}
one a_full_disk_loses_nothing MY_DRIVE_LOCAL_SMALL=/mnt/small
one disks_that_cannot_tell_files_apart_are_refused \
    MY_DRIVE_LOCAL_FAT=/mnt/fat MY_DRIVE_LOCAL_EXFAT=/mnt/exfat

# A tmpfs as another disk, without and with a trash the administrator made.
for shared in none sticky plain foreign; do
    mkdir "/mnt/other-$shared"
    mount -t tmpfs -o uid=1000,gid=1000,mode=755 tmpfs "/mnt/other-$shared"
    [[ $shared == none ]] || mkdir "/mnt/other-$shared/.Trash"
    [[ $shared != sticky ]] || chmod 1777 "/mnt/other-$shared/.Trash"
    # Another user's: its owner could take what is put there.
    if [[ $shared == foreign ]]; then
        chmod 1777 "/mnt/other-$shared/.Trash"
        chown 1001:1001 "/mnt/other-$shared/.Trash"
    fi
    [[ $shared != plain ]] || chmod 777 "/mnt/other-$shared/.Trash"
    one another_disk_has_its_own_trash "MY_DRIVE_LOCAL_OTHER=/mnt/other-$shared"
done

for system in ext4 btrfs; do
    folder=/mnt/$system/mounts
    mkdir -p "$folder"/{disk,bind} "/mnt/$system/elsewhere"
    [[ $system != btrfs ]] || btrfs subvolume create "$folder/subvolume" >/dev/null
    mount -t tmpfs tmpfs "$folder/disk"
    mount --bind "/mnt/$system/elsewhere" "$folder/bind"
    for place in "$folder"/*; do
        echo inside >"$place/inside"
    done
    chown -R 1000:1000 "$folder"
    one a_disk_mounted_inside_a_root_is_not_entered "MY_DRIVE_LOCAL_MOUNTS=$folder" \
        "MY_DRIVE_LOCAL_TEST_DIR=/mnt/$system/tests"
done

mkdir /mnt/btrfs/snapshots
chown 1000:1000 /mnt/btrfs/snapshots
one a_snapshot_of_the_root_is_a_copy MY_DRIVE_LOCAL_SNAPSHOTS=/mnt/btrfs/snapshots

# XFS numbers itself by its device: bound on one, found again on another.
chown 1000:1000 /mnt/xfs
export MY_DRIVE_LOCAL_REMOUNTED=/mnt/xfs
one remounted_1_bound
umount /mnt/xfs
one remounted_2_away
mkdir /mnt/xfs/root
chown 1000:1000 /mnt/xfs/root
one remounted_2_away
cat /dev/vdb >/dev/vdh
mount -t xfs /dev/vdh /mnt/xfs || failed=1
one remounted_3_back_from_another_device

umount /mnt/xfs
cat /dev/vdb >/dev/vdi
xfs_db -x -p xfs_admin -c "uuid generate" /dev/vdi || failed=1
mount -t xfs /dev/vdi /mnt/xfs || failed=1
one remounted_4_a_copy_of_the_disk

mkdir /mnt/damaged
mount -t ext4 /dev/vdj /mnt/damaged || failed=1
chown -R 1000:1000 /mnt/damaged/root
one names_a_damaged_folder_hides_are_not_absent MY_DRIVE_LOCAL_DAMAGED=/mnt/damaged/root

((failed)) || echo "ALL PASSED"
finish
