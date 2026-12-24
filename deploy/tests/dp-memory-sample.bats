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
    mkdir -p "$dir/bin" "$dir/proc/pressure" "$dir/proc/sys/kernel/random" "$dir/cg/dp.slice" "$dir/etc" "$dir/state" \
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
    echo boot-one > "$dir/proc/sys/kernel/random/boot_id"
    # systemd's cgroup tree: every slice whose name has no dash is a child of the
    # root, so `dp.slice` and `dpbuild.slice` are siblings, never one in the other.
    slice "$dir/cg/dp.slice" 2147483648 5368709120 104857600 3 0
    echo ocid1.instance.oc1.eu-test.abc > "$dir/imds/instance/id"
    echo ocid1.compartment.oc1..cmp > "$dir/imds/instance/compartmentId"
    echo eu-frankfurt-1 > "$dir/imds/instance/canonicalRegionName"
    echo "DP_DATA_DIR=$dir/data-a" > "$dir/etc/a.env"
    cat > "$dir/bin/oci" <<'OCI'
#!/usr/bin/env bash
n=$(($(cat "$FAKE_OCI.count" 2> /dev/null || echo 0) + 1))
echo "$n" > "$FAKE_OCI.count"
printf '%s\n' "$@" > "$FAKE_OCI.$n"
while [ $# -gt 0 ]; do
    [ "$1" = --metric-data ] && cat "${2#file://}" > "$FAKE_OCI.$n.json"
    shift
done
[ -z "${FAKE_OCI_ERROR:-}" ] || echo "$FAKE_OCI_ERROR" >&2
[ -z "${FAKE_OCI_STATUS:-}" ] || exit "$FAKE_OCI_STATUS"
[ -z "${FAKE_OCI_REFUSED:-}" ] || { echo '{"data": {"failed-metrics-count": 1}}'; exit 0; }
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
    cat "$FAKE_OCI.${1:-1}.json"
}

calls() {
    cat "$FAKE_OCI.count" 2> /dev/null || echo 0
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
        print(d["datapoints"][-1]["value"]); break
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

@test "the first reading takes the counters as a baseline and rises by 0" {
    sample
    [ "$(value SliceHighEvents)" = 0.0 ]
    [ "$(value OomKills job=none env=none)" = 0.0 ]
}

@test "a rise in the slice's high events is posted since the last reading" {
    sample
    printf 'low 0\nhigh 8\nmax 0\noom 0\noom_kill 0\n' > "$dir/cg/dp.slice/memory.events"
    sample
    [ "$(CALL=2 value SliceHighEvents)" = 5.0 ]
    sample
    [ "$(CALL=3 value SliceHighEvents)" = 0.0 ]
    # A counter that fell, a slice made again, counts from 0.
    printf 'low 0\nhigh 2\nmax 0\noom 0\noom_kill 0\n' > "$dir/cg/dp.slice/memory.events"
    sample
    [ "$(CALL=4 value SliceHighEvents)" = 2.0 ]
}

@test "after a reboot, the boot ID changed, the old counters count as 0, so kills since boot are counted" {
    sample
    echo boot-two > "$dir/proc/sys/kernel/random/boot_id"
    printf 'low 0\nhigh 9\nmax 0\noom 4\noom_kill 4\n' > "$dir/cg/dp.slice/memory.events"
    sample
    [ "$(CALL=2 value SliceHighEvents)" = 9.0 ]
    [ "$(CALL=2 value OomKills job=unknown env=none)" = 4.0 ]
    sample
    [ "$(CALL=3 value OomKills job=none env=none)" = 0.0 ]
}

@test "dptest.slice, while it has a cgroup, adds its high events and names its kills by container" {
    mkdir -p "$dir/cg/dptest.slice/docker-$ID1.scope"
    slice "$dir/cg/dptest.slice" 0 1073741824 0 2 0
    slice "$dir/cg/dptest.slice/docker-$ID1.scope" 500000 1073741824 0 0 0
    export FAKE_CONTAINERS="$ID1 dp-test-e5
"
    sample
    slice "$dir/cg/dptest.slice" 0 1073741824 0 5 1
    slice "$dir/cg/dptest.slice/docker-$ID1.scope" 500000 1073741824 0 0 1
    sample
    [ "$status" -eq 0 ]
    [ "$(CALL=2 value SliceHighEvents)" = 3.0 ]
    [ "$(CALL=2 value OomKills job=test env=e5)" = 1.0 ]
    # With no test slice, nothing of it is read.
    rm -r "$dir/cg/dptest.slice"
    sample
    [ "$(CALL=3 value SliceHighEvents)" = 0.0 ]
}

@test "a state file that is not an object, or not JSON, is reset with a warning" {
    echo '[1, 2]' > "$dir/state/state.json"
    sample
    [ "$status" -eq 0 ]
    [[ "$stderr" == *"not an object"* ]]
    echo 'garbage' > "$dir/state/state.json"
    sample
    [ "$status" -eq 0 ]
    [[ "$stderr" == *"cannot be read"* ]]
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

@test "dpbuild.slice, where there is one, adds its kills as job build, from a non-zero first reading" {
    slice "$dir/cg/dpbuild.slice" 0 3221225472 0 0 1
    sample
    slice "$dir/cg/dpbuild.slice" 0 3221225472 0 0 3
    sample
    [ "$(CALL=2 value OomKills job=build env=none)" = 2.0 ]
}

@test "a kill whose post failed is sent with the next reading" {
    sample
    printf 'low 0\nhigh 3\nmax 0\noom 1\noom_kill 1\n' > "$dir/cg/dp.slice/memory.events"
    FAKE_OCI_STATUS=1 sample
    [ "$status" -eq 75 ]
    sample
    [ "$status" -eq 0 ]
    # The second call holds the failed reading's kill and the new reading's 0.
    [ "$(python3 -I -c 'import json,sys; d=[x for x in json.load(open(sys.argv[1])) if x["name"]=="OomKills" and x["dimensions"]["job"]=="unknown"]; print(sum(p["value"] for x in d for p in x["datapoints"]))' "$FAKE_OCI.3.json")" = 1.0 ]
    [ "$(python3 -I -c 'import json,sys; print(max(len(x["datapoints"]) for x in json.load(open(sys.argv[1]))))' "$FAKE_OCI.3.json")" -eq 2 ]
    # Delivered, it is not sent again.
    sample
    [ "$(python3 -I -c 'import json,sys; print(max(len(x["datapoints"]) for x in json.load(open(sys.argv[1]))))' "$FAKE_OCI.4.json")" -eq 1 ]
}

@test "unposted datapoints older than 2 hours are dropped" {
    FAKE_OCI_STATUS=1 sample
    python3 -I - "$dir/state/state.json" <<'PY'
import json, sys
from datetime import datetime, timedelta, timezone
state = json.load(open(sys.argv[1]))
old = (datetime.now(timezone.utc) - timedelta(hours=3)).strftime("%Y-%m-%dT%H:%M:%S.000Z")
for d in state["pending"]:
    d["datapoints"][0]["timestamp"] = old
state["pending"][0]["datapoints"][0]["timestamp"] = (datetime.now(timezone.utc) - timedelta(hours=1)).strftime("%Y-%m-%dT%H:%M:%S.000Z")
json.dump(state, open(sys.argv[1], "w"))
PY
    sample
    [ "$status" -eq 0 ]
    # One kept from before, the new reading's: the first stream has two points.
    [ "$(python3 -I -c 'import json,sys; print(sorted(len(x["datapoints"]) for x in json.load(open(sys.argv[1])))[-1], sum(len(x["datapoints"]) for x in json.load(open(sys.argv[1]))))' "$FAKE_OCI.2.json")" = "2 9" ]
}

@test "a slice with no cgroup, as after a reboot, reads as 0 with a warning and the host's readings are posted" {
    rm -r "$dir/cg/dp.slice"
    sample
    [ "$status" -eq 0 ]
    [[ "$stderr" == *"dp.slice has no cgroup"* ]]
    [ "$(value SliceMemoryPercent)" = 0.0 ]
    [ "$(value SliceSwapMB)" = 0.0 ]
    [ "$(value HostMemoryAvailablePercent)" = 25.0 ]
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
    [ "$(calls)" -eq 1 ]
    names=$(python3 -I -c 'import json,sys; print(" ".join(sorted(d["name"] for d in json.loads(sys.argv[1]))))' "$(posted)")
    [ "$names" = "HostMemoryAvailablePercent HostMemoryPressureFull HostSwapFreePercent OomKills SliceHighEvents SliceMemoryPercent SliceSwapMB TransformFrozen" ]
}

@test "a file it cannot read exits 2 naming it, and posts nothing" {
    rm "$dir/proc/pressure/memory"
    sample
    [ "$status" -eq 2 ]
    [[ "$stderr" == *"pressure/memory"* ]]
    [ "$(calls)" -eq 0 ]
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
    PATH=/usr/bin:/bin DP_SAMPLE_OCI= sample
    [ "$status" -eq 2 ]
    [[ "$stderr" == *"no OCI CLI"* ]]
}

@test "a post the CLI cannot make is 75, naming only its status" {
    FAKE_OCI_STATUS=3 sample
    [ "$status" -eq 75 ]
    [[ "$stderr" == *"status 3"* ]]
}

@test "an authorisation, policy or bad-request answer is permanent: 2, and a throttle or server error is 75" {
    FAKE_OCI_STATUS=1 FAKE_OCI_ERROR='ServiceError: {"code": "NotAuthenticated", "message": "secret-ish", "status": 401}' sample
    [ "$status" -eq 2 ]
    [[ "$stderr" == *"401 NotAuthenticated"* ]]
    [[ "$stderr" != *"secret-ish"* ]]
    FAKE_OCI_STATUS=1 FAKE_OCI_ERROR='{"code": "NotAuthorizedOrNotFound", "status": 404}' sample
    [ "$status" -eq 2 ]
    FAKE_OCI_STATUS=1 FAKE_OCI_ERROR='{"code": "TooManyRequests", "status": 429}' sample
    [ "$status" -eq 75 ]
    FAKE_OCI_STATUS=1 FAKE_OCI_ERROR='{"code": "InternalServerError", "status": 500}' sample
    [ "$status" -eq 75 ]
    FAKE_OCI_STATUS=1 FAKE_OCI_ERROR='ConnectTimeout: Max retries exceeded' sample
    [ "$status" -eq 75 ]
}

@test "a datapoint Oracle Monitoring refuses is exit 2 for that run and is not sent again" {
    FAKE_OCI_REFUSED=1 sample
    [ "$status" -eq 2 ]
    [[ "$stderr" == *"refused"* ]]
    sample
    [ "$status" -eq 0 ]
    [ "$(python3 -I -c 'import json,sys; print(max(len(x["datapoints"]) for x in json.load(open(sys.argv[1]))))' "$FAKE_OCI.2.json")" -eq 1 ]
}

@test "a post of several calls that fails part-way keeps only the calls not yet accepted" {
    for i in $(seq 1 60); do echo "DP_DATA_DIR=$dir/data-$i" > "$dir/etc/e$i.env"; done
    # The second call fails: 50 streams of the first were delivered.
    cat > "$dir/bin/oci" <<'OCI'
#!/usr/bin/env bash
n=$(($(cat "$FAKE_OCI.count" 2> /dev/null || echo 0) + 1))
echo "$n" > "$FAKE_OCI.count"
while [ $# -gt 0 ]; do
    [ "$1" = --metric-data ] && cat "${2#file://}" > "$FAKE_OCI.$n.json"
    shift
done
[ "$n" -ne 2 ] || { echo '{"code": "InternalServerError", "status": 500}' >&2; exit 1; }
echo '{"data": {"failed-metrics-count": 0}}'
OCI
    sample
    [ "$status" -eq 75 ]
    sample
    [ "$status" -eq 0 ]
    # 68 streams: the first call took 50 and the second failed with 18. The next
    # run sends those 18 with two datapoints each, the other 50 with one.
    points() {
        python3 -I -c 'import json,sys; print(sum(len(x["datapoints"]) for x in json.load(open(sys.argv[1]))))' "$1"
    }
    [ "$(points "$FAKE_OCI.1.json")" -eq 50 ]
    [ "$(( $(points "$FAKE_OCI.3.json") + $(points "$FAKE_OCI.4.json") ))" -eq 86 ]
}

@test "the sampler's own timeouts fit inside the unit's TimeoutStartSec with margin" {
    limit=$(sed -n 's/^TimeoutStartSec=//p' "$BATS_TEST_DIRNAME/../systemd/dp-memory-sample.service")
    total=$(python3 -I -c '
import re, sys
text = open(sys.argv[1]).read()
get = lambda n: int(re.search(r"^%s = (\d+)" % n, text, re.M).group(1))
print(3 * get("IMDS_TIMEOUT") + get("DOCKER_TIMEOUT") + get("OCI_TIMEOUT"))' "$BATS_TEST_DIRNAME/../dp-memory-sample")
    [ "$((total + 10))" -le "$limit" ]
}

@test "an argument is a usage error, and --help exits 0" {
    run "$BATS_TEST_DIRNAME/../dp-memory-sample" extra
    [ "$status" -eq 64 ]
    run "$BATS_TEST_DIRNAME/../dp-memory-sample" --help
    [ "$status" -eq 0 ]
    [[ "$output" == *"Exits"* ]]
}
