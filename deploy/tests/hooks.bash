# What the bats suites of the deploy hooks (turpin/hooks/) share: a host in a
# temporary folder, with a docker, a date, a sleep and an ssh that are scripts.
# Loaded by each suite with `load hooks`.
#
# The docker runs a container's command on this machine: the hooks mount a path
# at its own path, so what a container script does to `/srv/dp/<env>` it does
# here to the data folder of the test. A `docker run` with no `--entrypoint` is a
# `dp-run` job, which is logged to FAKE_DP_LOG and ends with FAKE_DP_STATUS.

hooks_setup() {
    dir=$BATS_TEST_TMPDIR
    hooks="$BATS_TEST_DIRNAME/../../turpin/hooks"
    mkdir -p "$dir/bin" "$dir/etc" "$dir/data/lake" "$dir/data/state" \
        "$dir/state/deploys/7/payload/host_files/deploy" "$dir/run/dark-portal/test"
    cp "$BATS_TEST_DIRNAME/../dp-run" "$dir/state/deploys/7/payload/host_files/deploy/dp-run"
    : > "$dir/dp.lock"

    cat > "$dir/bin/docker" <<'DOCKER'
#!/usr/bin/env bash
case "$1" in
    info) exit 0 ;;
    ps) printf '%s' "${FAKE_RUNNING:-}"; exit "${FAKE_PS_STATUS:-0}" ;;
    run)
        shift
        # The lock's descriptor is the hook's, not the container's.
        if [ -e /proc/self/fd/9 ]; then echo leaked > "$FAKE_FD_SEEN"; fi
        args=("$@")
        printf '%s\n--\n' "$(printf '%s\n' "${args[@]}")" >> "$FAKE_DOCKER_LOG"
        entrypoint=""
        i=0
        while [ $i -lt ${#args[@]} ]; do
            case "${args[i]}" in
                --entrypoint) entrypoint=${args[i + 1]}; i=$((i + 2)) ;;
                --name | --user | --memory | --memory-swap | --cgroup-parent | --tmpfs | --security-opt | --env-file \
                    | --volume | --mount | --cap-drop | --cap-add | --network | --env) i=$((i + 2)) ;;
                -*) i=$((i + 1)) ;;
                *) break ;;
            esac
        done
        image=${args[i]}
        rest=("${args[@]:i + 1}")
        if [ -n "$entrypoint" ]; then
            # The container's command, run here: `sh -c SCRIPT sh ARGUMENT...`.
            [ -n "${FAKE_CONTAINER_STATUS:-}" ] && exit "$FAKE_CONTAINER_STATUS"
            "$entrypoint" "${rest[@]}"
            status=$?
            if [ -n "${FAKE_CORRUPT:-}" ] && [ -f "$TURPIN_DEPLOY_DIR/catalog.sqlite" ]; then
                echo corrupt >> "$TURPIN_DEPLOY_DIR/catalog.sqlite"
            fi
            exit $status
        fi
        # A `dp-run` job: is the VM-wide lock held while it runs?
        if flock -n "$DP_LOCK_FILE" true 2> /dev/null; then echo free > "$FAKE_LOCK_SEEN"; else echo held > "$FAKE_LOCK_SEEN"; fi
        printf '%s\n' "$image" "${rest[@]}" > "$FAKE_DP_LOG"
        # `dp migrate --record FILE` writes its record.
        for ((j = 0; j < ${#rest[@]}; j++)); do
            if [ "${rest[j]}" = --record ] && [ -n "${FAKE_RECORD:-}" ]; then
                printf '%s' "$FAKE_RECORD" > "${rest[j + 1]}"
            fi
        done
        exit "${FAKE_DP_STATUS:-0}"
        ;;
esac
DOCKER

    # The clock is a file, which a sleep moves, so a wait takes no time.
    echo 1000000000 > "$dir/clock"
    cat > "$dir/bin/sleep" <<'SLEEP'
#!/usr/bin/env bash
echo $(($(cat "$FAKE_CLOCK") + ${1%.*})) > "$FAKE_CLOCK"
SLEEP
    cat > "$dir/bin/date" <<'DATE'
#!/usr/bin/env bash
if [ "$*" = "-u +%M" ] && [ -n "${FAKE_MINUTE:-}" ]; then echo "$FAKE_MINUTE"; exit 0; fi
if [ "$*" = "+%s" ]; then cat "$FAKE_CLOCK"; exit 0; fi
exec "$REAL_DATE" "$@"
DATE
    cat > "$dir/bin/ssh" <<'SSH'
#!/usr/bin/env bash
# ssh [-o OPTION] HOST COMMAND...: the host's `turpin-host status` and `systemctl show`.
while [ "$1" = -o ]; do shift 2; done
host=$1
shift
echo "$host $*" >> "$FAKE_SSH_LOG"
[ -n "${FAKE_SSH_FAIL:-}" ] && [ "$1" = "${FAKE_SSH_FAIL}" ] && exit 255
case "$1" in
    turpin-host) cat "$FAKE_STATUS_JSON" ;;
    systemctl)
        n=$(($(cat "$FAKE_UNIT_COUNT" 2> /dev/null || echo 0) + 1))
        echo "$n" > "$FAKE_UNIT_COUNT"
        [ -f "$FAKE_UNITS.$n" ] || n=$(ls "$FAKE_UNITS".* | sed 's/.*\.//' | sort -n | tail -n 1)
        cat "$FAKE_UNITS.$n"
        ;;
esac
SSH
    # The container makes files over to a user: the owner is logged, then done.
    cat > "$dir/bin/chown" <<'CHOWN'
#!/usr/bin/env bash
echo "$*" >> "$FAKE_CHOWN_LOG"
exec "$REAL_CHOWN" "$@"
CHOWN
    chmod +x "$dir/bin/docker" "$dir/bin/sleep" "$dir/bin/date" "$dir/bin/ssh" "$dir/bin/chown"

    export FAKE_DOCKER_LOG="$dir/docker.log" FAKE_DP_LOG="$dir/dp.log" FAKE_LOCK_SEEN="$dir/lock-seen"
    export FAKE_CLOCK="$dir/clock" FAKE_FD_SEEN="$dir/fd-seen" FAKE_SSH_LOG="$dir/ssh.log" FAKE_STATUS_JSON="$dir/status.json"
    export FAKE_UNITS="$dir/unit" FAKE_UNIT_COUNT="$dir/unit-count"
    REAL_DATE=$(command -v date)
    REAL_SLEEP=$(command -v sleep)
    REAL_CHOWN=$(command -v chown)
    export REAL_DATE REAL_SLEEP REAL_CHOWN FAKE_CHOWN_LOG="$dir/chown.log" PATH="$dir/bin:$PATH"

    # The environment `test`: its `.env`, which holds no secret, and what Turpin
    # tells a hook.
    export DP_ENV_DIR="$dir/etc" TURPIN_RUN_DIR="$dir/run"
    cat > "$dir/etc/test.env" <<ENV
DP_ENV=test
DP_DATA_DIR=$dir/data
DP_LOCK_FILE=$dir/dp.lock
DP_RUN_USER=$(id -u):$(id -g)
DP_CONTAINER_MEMORY=5g
DP_CONTAINER_SWAP=1g
DP_BLIZZARD_CLIENT_ID=id
ENV
    export TURPIN_APP=dark-portal TURPIN_ENV=test TURPIN_ROLE=test TURPIN_STATE="$dir/state"
    export TURPIN_DEPLOY=7 TURPIN_DEPLOY_DIR="$dir/state/deploys/7"
    export TURPIN_IMAGE_DP=registry/dark-portal@sha256:new
    export DP_LOCK_WAIT=2
    holder=""
}

hooks_teardown() {
    if [ -n "${holder:-}" ]; then
        kill "$holder" 2> /dev/null || true
    fi
}

# hook NAME: runs the hook, as Turpin does, with a clean standard input.
hook() {
    run "$hooks/$1" < /dev/null
}

# hold_lock: another job holds the VM-wide lock, until the test ends.
hold_lock() {
    flock "$dir/dp.lock" "$REAL_SLEEP" 600 > /dev/null 2>&1 3>&- &
    holder=$!
    local tries=0
    while flock -n "$dir/dp.lock" true 2> /dev/null; do
        "$REAL_SLEEP" 0.05
        tries=$((tries + 1))
        [ "$tries" -lt 200 ] || return 1
    done
}

# lock_is_free: the VM-wide lock is not held.
lock_is_free() {
    flock -n "$dir/dp.lock" true
}

# make_catalog TEXT: the environment's catalog.
make_catalog() {
    mkdir -p "$dir/data/lake"
    printf '%s' "$1" > "$dir/data/lake/catalog.sqlite"
}

catalog() {
    cat "$dir/data/lake/catalog.sqlite"
}

# saved_copy TEXT: what `save-state` leaves for deploy 7 where the catalog was TEXT.
saved_copy() {
    local d=$TURPIN_DEPLOY_DIR
    printf '%s' "$1" > "$d/catalog.sqlite"
    (cd "$d" && sha256sum catalog.sqlite > catalog.sha256)
    : > "$d/catalog.complete"
}

# sum_of TEXT: the sha256 of TEXT, as a catalog's.
sum_of() {
    printf '%s' "$1" | sha256sum | cut -d' ' -f1
}
