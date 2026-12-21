#!/usr/bin/env bats
# `deploy/dp-memory-sample` over fixture /proc and cgroup files, a docker that
# lists containers, an OCI CLI that logs its post and a metadata service that is a
# folder (docs/5.3.4 *The sampler*, docs/5.4.1 *Host memory and alarms*). What
# only a host shows (the readings against the real files, Oracle Monitoring
# receiving them) is T6's.

bats_require_minimum_version 1.5.0

ID1=aaaa1111
ID2=bbbb2222

setup() {
    dir=$BATS_TEST_TMPDIR
    mkdir -p "$dir/bin" "$dir/proc/pressure" "$dir/cg/dp.slice" "$dir/etc" "$dir/state" \
        "$dir/imds/instance" "$dir/data-a/state"
    cat > "$dir/proc/meminfo" <<'MEMINFO'
MemTotal:        6000000 kB
MemFree:          100000 kB
MemAvailable:    1500000 kB
SwapTotal:       2000000 kB
SwapFree:         500000 kB
MEMINFO
    cat > "$dir/proc/pressure/memory" <<'PSI'
some avg10=1.00 avg60=2.50 avg300=0.50 total=12345
full avg10=0.50 avg60=3.25 avg300=0.10 total=6789
PSI
    slice "$dir/cg/dp.slice" 2147483648 5368709120 104857600 3 0
    echo ocid1.instance.oc1.eu-test.abc > "$dir/imds/instance/id"
    echo ocid1.compartment.oc1..cmp > "$dir/imds/instance/compartmentId"
    echo eu-frankfurt-1 > "$dir/imds/instance/canonicalRegionName"
    echo "DP_DATA_DIR=$dir/data-a" > "$dir/etc/a.env"
    cat > "$dir/bin/oci" <<'OCI'
#!/usr/bin/env bash
printf '%s\n' "$@" > "$FAKE_OCI.$(($(ls "$FAKE_OCI".* 2> /dev/null | wc -l) + 1))"
[ -z "${FAKE_OCI_STATUS:-}" ] || exit "$FAKE_OCI_STATUS"
echo '{"data": {"failed-metrics-count": 0}}'
OCI
    cat > "$dir/bin/docker" <<'DOCKER'
#!/usr/bin/env bash
[ -z "${FAKE_DOCKER_FAIL:-}" ] || exit 1
printf '%s' "${FAKE_CONTAINERS:-}"
DOCKER
    chmod +x "$dir/bin/oci" "$dir/bin/docker"
    export FAKE_OCI="$dir/oci-call"
    export DP_SAMPLE_PROC="$dir/proc" DP_SAMPLE_CGROUP="$dir/cg" DP_SAMPLE_ENV_DIR="$dir/etc"
    export DP_SAMPLE_STATE_DIR="$dir/state" DP_SAMPLE_IMDS="file://$dir/imds"
    export DP_SAMPLE_OCI="$dir/bin/oci" DP_SAMPLE_DOCKER="$dir/bin/docker"
}

# slice FOLDER CURRENT MAX SWAP HIGH OOM_KILL: a cgroup's files.
slice() {
    mkdir -p "$1"
    echo "$2" > "$1/memory.current"
    echo "$3" > "$1/memory.max"
    echo "$4" > "$1/memory.swap.current"
    printf 'low 0\nhigh %s\nmax 0\noom 0\noom_kill %s\n' "$5" "$6" > "$1/memory.events"
}

sample() {
    run --separate-stderr "$BATS_TEST_DIRNAME/../dp-memory-sample"
}

# posted: the metric-data JSON of the nth post, one line.
posted() {
    sed -n '/^--metric-data$/{n;p}' "$FAKE_OCI.${1:-1}"
}

# value NAME [KEY=VALUE]: the value posted for a metric with those dimensions.
value() {
    python3 -I -c '
import json, sys
data = json.loads(sys.argv[1])
want = dict(pair.split("=", 1) for pair in sys.argv[3:])
for d in data:
    dims = dict(d["dimensions"])
    dims.pop("resourceId")
    if d["name"] == sys.argv[2] and dims == want:
        print(d["datapoints"][0]["value"]); break
else:
    print("none")' "$(posted "${CALL:-1}")" "$@"
}

@test "it reads the host's memory, swap and pressure and posts them as the instance to dark_portal" {
    sample
    [ "$status" -eq 0 ]
    [ "$(value HostMemoryAvailablePercent)" = 25.0 ]
    [ "$(value HostSwapFreePercent)" = 25.0 ]
    [ "$(value HostMemoryPressureFull)" = 3.25 ]
    grep -qx -- 'instance_principal' "$FAKE_OCI.1"
    grep -qx -- 'https://telemetry-ingestion.eu-frankfurt-1.oraclecloud.com' "$FAKE_OCI.1"
    [ "$(python3 -I -c 'import json,sys; d=json.loads(sys.argv[1]); print({(x["namespace"], x["compartmentId"], x["dimensions"]["resourceId"]) for x in d})' "$(posted)")" \
        = "{('dark_portal', 'ocid1.compartment.oc1..cmp', 'ocid1.instance.oc1.eu-test.abc')}" ]
}

@test "the slice's memory is a percent of memory.max and its swap is in MB" {
    sample
    [ "$status" -eq 0 ]
    [ "$(value SliceMemoryPercent)" = 40.0 ]
    [ "$(value SliceSwapMB)" = 100.0 ]
}

@test "a slice with memory.max at max is read against the host's memory" {
    echo max > "$dir/cg/dp.slice/memory.max"
    sample
    [ "$status" -eq 0 ]
    # 2 GiB of 6000000 kB
    [ "$(value SliceMemoryPercent | cut -c1-5)" = 34.95 ]
}

@test "it writes one journal line holding the readings" {
    sample
    [ "$status" -eq 0 ]
    [ "$(printf '%s\n' "$output" | wc -l)" -eq 1 ]
    [[ "$output" == *"HostMemoryAvailablePercent=25.0"* ]]
    [[ "$output" == *"HostMemoryPressureFull=3.2"* ]]
    [[ "$output" == *"SliceSwapMB=100.0"* ]]
    [[ "$output" == *"OomKills[none,none]=0"* ]]
    [[ "$output" == *"TransformFrozen[a]=0"* ]]
}

@test "a rise in the slice's high events is posted since the last reading, and the first reading rises by the whole" {
    sample
    [ "$(value SliceHighEvents)" = 3.0 ]
    printf 'low 0\nhigh 8\nmax 0\noom 0\noom_kill 0\n' > "$dir/cg/dp.slice/memory.events"
    sample
    [ "$(CALL=2 value SliceHighEvents)" = 5.0 ]
    sample
    [ "$(CALL=3 value SliceHighEvents)" = 0.0 ]
    # A counter that fell was reset by a reboot: it counts from 0.
    printf 'low 0\nhigh 2\nmax 0\noom 0\noom_kill 0\n' > "$dir/cg/dp.slice/memory.events"
    sample
    [ "$(CALL=4 value SliceHighEvents)" = 2.0 ]
}

@test "with no kill, OomKills is posted as 0 with job and env none" {
    sample
    [ "$(value OomKills job=none env=none)" = 0.0 ]
}

@test "a kill in a live container is named for its job and environment" {
    mkdir -p "$dir/cg/dp.slice/docker-$ID1.scope"
    slice "$dir/cg/dp.slice/docker-$ID1.scope" 1000000 5368709120 0 0 0
    export FAKE_CONTAINERS="$ID1 dp-hourly-e5
"
    sample
    slice "$dir/cg/dp.slice/docker-$ID1.scope" 1000000 5368709120 0 0 1
    printf 'low 0\nhigh 3\nmax 0\noom 1\noom_kill 1\n' > "$dir/cg/dp.slice/memory.events"
    sample
    [ "$status" -eq 0 ]
    [ "$(CALL=2 value OomKills job=hourly env=e5)" = 1.0 ]
    [ "$(CALL=2 value OomKills job=none env=none)" = none ]
}

@test "a kill that took its container's cgroup with it is named for the fullest container gone" {
    slice "$dir/cg/dp.slice/docker-$ID1.scope" 1000 5368709120 0 0 0
    slice "$dir/cg/dp.slice/docker-$ID2.scope" 9000000 5368709120 0 0 0
    export FAKE_CONTAINERS="$ID1 dp-collect-test
$ID2 dp-adhoc-e5-4242
"
    sample
    rm -r "$dir/cg/dp.slice/docker-$ID1.scope" "$dir/cg/dp.slice/docker-$ID2.scope"
    printf 'low 0\nhigh 3\nmax 0\noom 1\noom_kill 1\n' > "$dir/cg/dp.slice/memory.events"
    FAKE_CONTAINERS="" sample
    [ "$status" -eq 0 ]
    [ "$(CALL=2 value OomKills job=adhoc env=e5)" = 1.0 ]
}

@test "a kill nobody can be named for is unknown, and a container docker did not name is job other" {
    slice "$dir/cg/dp.slice/docker-$ID1.scope" 1000 5368709120 0 0 0
    sample
    printf 'low 0\nhigh 3\nmax 0\noom 2\noom_kill 2\n' > "$dir/cg/dp.slice/memory.events"
    rm -r "$dir/cg/dp.slice/docker-$ID1.scope"
    sample
    [ "$(CALL=2 value OomKills job=other env=none)" = 1.0 ]
    [ "$(CALL=2 value OomKills job=unknown env=none)" = 1.0 ]
}

@test "a docker that fails does not stop the reading" {
    FAKE_DOCKER_FAIL=1 sample
    [ "$status" -eq 0 ]
}

@test "dp-build.slice, where there is one, adds its kills as job build" {
    slice "$dir/cg/dp-build.slice" 0 3221225472 0 0 0
    sample
    slice "$dir/cg/dp-build.slice" 0 3221225472 0 0 2
    sample
    [ "$(CALL=2 value OomKills job=build env=none)" = 2.0 ]
}

@test "a counted kill is counted once, though the post fails" {
    printf 'low 0\nhigh 3\nmax 0\noom 1\noom_kill 1\n' > "$dir/cg/dp.slice/memory.events"
    FAKE_OCI_STATUS=1 sample
    [ "$status" -eq 75 ]
    sample
    [ "$(CALL=2 value OomKills job=none env=none)" = 0.0 ]
}

@test "TransformFrozen is 1 for an environment whose frozen mark exists and 0 for one whose does not" {
    echo "DP_DATA_DIR=$dir/data-b" > "$dir/etc/b.env"
    mkdir -p "$dir/data-b/state"
    : > "$dir/data-b/state/transform-frozen"
    sample
    [ "$status" -eq 0 ]
    [ "$(value TransformFrozen env=a)" = 0.0 ]
    [ "$(value TransformFrozen env=b)" = 1.0 ]
}

@test "every metric is posted in one call, TransformFrozen with env and OomKills with job and env" {
    sample
    [ "$(ls "$FAKE_OCI".* | wc -l)" -eq 1 ]
    names=$(python3 -I -c 'import json,sys; print(" ".join(sorted(d["name"] for d in json.loads(sys.argv[1]))))' "$(posted)")
    [ "$names" = "HostMemoryAvailablePercent HostMemoryPressureFull HostSwapFreePercent OomKills SliceHighEvents SliceMemoryPercent SliceSwapMB TransformFrozen" ]
}

@test "a file it cannot read exits 2 naming it, and posts nothing" {
    rm "$dir/proc/pressure/memory"
    sample
    [ "$status" -eq 2 ]
    [[ "$stderr" == *"pressure/memory"* ]]
    [ ! -e "$FAKE_OCI.1" ]
}

@test "a pressure file with no full line, or a meminfo without a field, exits 2" {
    echo "some avg60=1.00" > "$dir/proc/pressure/memory"
    sample
    [ "$status" -eq 2 ]
    printf 'full avg60=1.00\n' > "$dir/proc/pressure/memory"
    sed -i '/MemAvailable/d' "$dir/proc/meminfo"
    sample
    [ "$status" -eq 2 ]
    [[ "$stderr" == *"MemAvailable"* ]]
}

@test "a metadata service that does not answer is 75, and no OCI CLI is 2" {
    rm "$dir/imds/instance/id"
    sample
    [ "$status" -eq 75 ]
    echo ocid1.instance.oc1.eu-test.abc > "$dir/imds/instance/id"
    DP_SAMPLE_OCI=/nonexistent/oci sample
    [ "$status" -eq 2 ]
}

@test "a post the CLI refuses is 75, and the message says no more than its status" {
    FAKE_OCI_STATUS=3 sample
    [ "$status" -eq 75 ]
    [[ "$stderr" == *"status 3"* ]]
}

@test "an argument is a usage error, and --help exits 0" {
    run "$BATS_TEST_DIRNAME/../dp-memory-sample" extra
    [ "$status" -eq 64 ]
    run "$BATS_TEST_DIRNAME/../dp-memory-sample" --help
    [ "$status" -eq 0 ]
    [[ "$output" == *"Exits"* ]]
}
