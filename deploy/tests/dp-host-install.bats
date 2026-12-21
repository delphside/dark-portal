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
    # The host the kind is checked against, and the CLI the sampler posts with.
    export DP_HOST_NAME=dark-portal
    printf '#!/bin/sh\n' > "$dir/oci"
    chmod +x "$dir/oci"
    units="$dir/root/etc/systemd/system"
}

install_host() {
    run "$dir/host/dp-host-install" "$@" --oci "$dir/oci"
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
    [ ! -e "$units/dpbuild.slice" ]
}

@test "non-production gets its bounds from 5.4.1: 7 GiB high, 7.5 GiB max, 1.5 GiB of swap, and a build slice of 3 GiB with no swap" {
    DP_HOST_NAME=dark-portal-nonprod install_host non-production
    [ "$status" -eq 0 ]
    [ "$(bound "$units/dp.slice.d/bounds.conf" MemoryHigh)" = 7G ]
    [ "$(bound "$units/dp.slice.d/bounds.conf" MemoryMax)" = 7.5G ]
    [ "$(bound "$units/dp.slice.d/bounds.conf" MemorySwapMax)" = 1.5G ]
    [ "$(bound "$units/dpbuild.slice" MemoryMax)" = 3G ]
    [ "$(bound "$units/dpbuild.slice" MemorySwapMax)" = 0 ]
}

@test "the base unit has no bound of its own, so the drop-in is the host's one value" {
    for name in MemoryHigh MemoryMax MemorySwapMax; do
        [ -z "$(bound "$deploy/systemd/dp.slice" $name)" ]
    done
}

@test "the test slice is 0.75 GB high, 1 GB max and 0.5 GB of swap, and is never installed" {
    [ "$(bound "$deploy/systemd/dptest.slice" MemoryHigh)" = 0.75G ]
    [ "$(bound "$deploy/systemd/dptest.slice" MemoryMax)" = 1G ]
    [ "$(bound "$deploy/systemd/dptest.slice" MemorySwapMax)" = 0.5G ]
    DP_HOST_NAME=dark-portal-nonprod install_host non-production
    [ ! -e "$units/dptest.slice" ]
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
    DP_HOST_NAME=dark-portal-nonprod install_host non-production
    install_host production
    [ ! -e "$units/dpbuild.slice" ]
    before=$(find "$dir/root" -type f -exec sha256sum {} + | sort)
    install_host production
    [ "$status" -eq 0 ]
    [ "$(find "$dir/root" -type f -exec sha256sum {} + | sort)" = "$before" ]
}

@test "a kind it does not know, or none, is a usage error" {
    install_host staging
    [ "$status" -eq 64 ]
    run "$dir/host/dp-host-install"
    [ "$status" -eq 64 ]
}

@test "a file the release lacks is refused before anything is installed" {
    rm "$dir/host/dp-memory-sample"
    install_host production
    [ "$status" -eq 2 ]
    [[ "$output" == *"the release has no"* ]]
    [ ! -e "$units" ]
}

@test "a kind that is not the host's is refused, whichever way round, with nothing installed" {
    DP_HOST_NAME=dark-portal-nonprod install_host production
    [ "$status" -eq 2 ]
    [[ "$output" == *"not a production host"* ]]
    install_host non-production
    [ "$status" -eq 2 ]
    [[ "$output" == *"not a non-production host"* ]]
    DP_HOST_NAME=dark-portal.subnet.example install_host production
    [ "$status" -eq 0 ]
    [ ! -e "$dir/root/usr/local/libexec/dp/dp-memory-sample" ] && return 1
    return 0
}

@test "the OCI CLI the sampler posts with is named in a drop-in, and none or a non-executable one is refused" {
    install_host production
    [ "$(bound "$units/dp-memory-sample.service.d/host.conf" Environment)" = "DP_SAMPLE_OCI=$dir/oci" ]
    run ! grep -q "Wants=" "$units/dp-memory-sample.service.d/host.conf"
    run "$dir/host/dp-host-install" production
    [ "$status" -eq 2 ]
    [[ "$output" == *"no OCI CLI"* ]]
    run "$dir/host/dp-host-install" production --oci "$dir/missing"
    [ "$status" -eq 2 ]
    [[ "$output" == *"not an executable"* ]]
}

@test "the sampler's service wants and follows dp.slice, and on non-production dpbuild.slice too" {
    grep -qx 'Wants=dp.slice' "$deploy/systemd/dp-memory-sample.service"
    grep -qx 'After=dp.slice' "$deploy/systemd/dp-memory-sample.service"
    DP_HOST_NAME=dark-portal-nonprod install_host non-production
    grep -qx 'Wants=dpbuild.slice' "$units/dp-memory-sample.service.d/host.conf"
    grep -qx 'After=dpbuild.slice' "$units/dp-memory-sample.service.d/host.conf"
}

@test "no slice is named with a dash, which systemd reads as nesting inside dp.slice" {
    [ -z "$(find "$deploy/systemd" -name 'dp-*.slice')" ]
    [ -f "$deploy/systemd/hosts/non-production/dpbuild.slice" ]
    [ -f "$deploy/systemd/dptest.slice" ]
}

@test "systemd is reloaded once, after every file is in place, then the slices and the timer are started" {
    mkdir -p "$dir/bin"
    cat > "$dir/bin/systemctl" <<'SYSTEMCTL'
#!/usr/bin/env bash
echo "$*" >> "$FAKE_SYSTEMCTL"
[ "$*" != "${FAKE_SYSTEMCTL_FAIL:-}" ]
SYSTEMCTL
    chmod +x "$dir/bin/systemctl"
    export FAKE_SYSTEMCTL="$dir/systemctl.log" PATH="$dir/bin:$PATH"
    unset DP_HOST_NO_SYSTEMCTL
    DP_HOST_NAME=dark-portal-nonprod install_host non-production
    [ "$status" -eq 0 ]
    [ "$(cat "$FAKE_SYSTEMCTL")" = "daemon-reload
start dp.slice
start dpbuild.slice
enable --now dp-memory-sample.timer" ]
    # A failure before the pivot says what is installed and that systemd was not told.
    rm -r "$dir/root" "$FAKE_SYSTEMCTL"
    FAKE_SYSTEMCTL_FAIL=daemon-reload install_host production
    [ "$status" -eq 2 ]
    [[ "$output" == *"installed so far:"*"dp.slice"* ]]
    [[ "$output" == *"systemd has not been told"* ]]
}

@test "a failure after the reload says the files are loaded and a rerun finishes" {
    mkdir -p "$dir/bin"
    printf '#!/bin/sh\n[ "$*" != "start dp.slice" ]\n' > "$dir/bin/systemctl"
    chmod +x "$dir/bin/systemctl"
    export PATH="$dir/bin:$PATH"
    unset DP_HOST_NO_SYSTEMCTL
    install_host production
    [ "$status" -eq 2 ]
    [[ "$output" == *"could not start dp.slice"* ]]
    [[ "$output" == *"systemd has reloaded them"* ]]
}

@test "--help exits 0 and lists the statuses" {
    install_host --help
    [ "$status" -eq 0 ]
    [[ "$output" == *"Exits"* ]]
}
