#!/usr/bin/env bats
# `deploy/dp-host-install`: which files it puts where for each kind of host, with
# the bounds of docs/5.4.1 *Host memory and alarms*, and the systemd units it
# installs, against the release's own files. systemd itself is T1's, on a host.

bats_require_minimum_version 1.5.0

setup() {
    dir=$BATS_TEST_TMPDIR
    deploy="$BATS_TEST_DIRNAME/.."
    # The release's files as the host files stage them: the `deploy/` tree.
    mkdir -p "$dir/host"
    cp -r "$deploy/dp-host-install" "$deploy/dp-memory-sample" "$deploy/systemd" "$dir/host/"
    export DP_HOST_ROOT="$dir/root" DP_HOST_NO_SYSTEMCTL=1
    units="$dir/root/etc/systemd/system"
}

install_host() {
    run "$dir/host/dp-host-install" "$@"
}

# bound FILE NAME: the value of a setting in a unit file.
bound() {
    sed -n "s/^$2=//p" "$1"
}

@test "production gets its bounds from 5.4.1: 4.5 GiB high, 5 GiB max, 1.5 GiB of swap, and no build slice" {
    install_host production
    [ "$status" -eq 0 ]
    [ "$(bound "$units/dp.slice.d/bounds.conf" MemoryHigh)" = 4.5G ]
    [ "$(bound "$units/dp.slice.d/bounds.conf" MemoryMax)" = 5G ]
    [ "$(bound "$units/dp.slice.d/bounds.conf" MemorySwapMax)" = 1.5G ]
    [ ! -e "$units/dp-build.slice" ]
}

@test "non-production gets its bounds from 5.4.1: 7 GiB high, 7.5 GiB max, 1.5 GiB of swap, and a build slice of 3 GiB with no swap" {
    install_host non-production
    [ "$status" -eq 0 ]
    [ "$(bound "$units/dp.slice.d/bounds.conf" MemoryHigh)" = 7G ]
    [ "$(bound "$units/dp.slice.d/bounds.conf" MemoryMax)" = 7.5G ]
    [ "$(bound "$units/dp.slice.d/bounds.conf" MemorySwapMax)" = 1.5G ]
    [ "$(bound "$units/dp-build.slice" MemoryMax)" = 3G ]
    [ "$(bound "$units/dp-build.slice" MemorySwapMax)" = 0 ]
}

@test "the base unit has no bound of its own, so the drop-in is the host's one value" {
    for name in MemoryHigh MemoryMax MemorySwapMax; do
        [ -z "$(bound "$deploy/systemd/dp.slice" $name)" ]
    done
}

@test "the test slice is 0.75 GB high, 1 GB max and 0.5 GB of swap, and is never installed" {
    [ "$(bound "$deploy/systemd/dp-test.slice" MemoryHigh)" = 0.75G ]
    [ "$(bound "$deploy/systemd/dp-test.slice" MemoryMax)" = 1G ]
    [ "$(bound "$deploy/systemd/dp-test.slice" MemorySwapMax)" = 0.5G ]
    install_host non-production
    [ ! -e "$units/dp-test.slice" ]
}

@test "the sampler, its service and its timer are installed, the sampler executable" {
    install_host production
    [ "$status" -eq 0 ]
    [ -x "$dir/root/usr/local/libexec/dp/dp-memory-sample" ]
    cmp "$deploy/systemd/dp-memory-sample.service" "$units/dp-memory-sample.service"
    cmp "$deploy/systemd/dp-memory-sample.timer" "$units/dp-memory-sample.timer"
    cmp "$deploy/systemd/dp.slice" "$units/dp.slice"
}

@test "the sampler's unit is every minute, in system.slice, with OOMScoreAdjust -900 and ExecStart where it is installed" {
    [ "$(bound "$deploy/systemd/dp-memory-sample.service" OOMScoreAdjust)" = -900 ]
    [ "$(bound "$deploy/systemd/dp-memory-sample.service" Slice)" = system.slice ]
    [ "$(bound "$deploy/systemd/dp-memory-sample.service" ExecStart)" = /usr/local/libexec/dp/dp-memory-sample ]
    [ "$(bound "$deploy/systemd/dp-memory-sample.timer" OnCalendar)" = minutely ]
}

@test "a build slice production once had is removed, and a rerun changes nothing" {
    install_host non-production
    install_host production
    [ ! -e "$units/dp-build.slice" ]
    before=$(find "$dir/root" -type f -exec sha256sum {} + | sort)
    install_host production
    [ "$status" -eq 0 ]
    [ "$(find "$dir/root" -type f -exec sha256sum {} + | sort)" = "$before" ]
}

@test "a kind it does not know, none, or a file the release lacks is refused" {
    install_host staging
    [ "$status" -eq 64 ]
    install_host
    [ "$status" -eq 64 ]
    rm "$dir/host/dp-memory-sample"
    install_host production
    [ "$status" -eq 2 ]
    [[ "$output" == *"the release has no"* ]]
}

@test "--help exits 0 and lists the statuses" {
    install_host --help
    [ "$status" -eq 0 ]
    [[ "$output" == *"Exits"* ]]
}
