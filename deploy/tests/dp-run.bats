#!/usr/bin/env bats
# `deploy/dp-run` with a docker that is a script: which statuses it ends with
# (docs/5.3.2, programme docs/1.10 *What a script's exit status means*), and the
# image and state it gives the container (docs/5.3.7 *How a job learns its image*).

setup() {
    dir=$BATS_TEST_TMPDIR
    mkdir -p "$dir/bin"
    : > "$dir/dp.lock"
    : > "$dir/secret"
    cat > "$dir/bin/docker" <<'DOCKER'
#!/usr/bin/env bash
case "$1" in
    info) exit "${FAKE_INFO_STATUS:-0}" ;;
    ps) printf '%s' "${FAKE_RUNNING:-}"; exit "${FAKE_PS_STATUS:-0}" ;;
    run)
        shift
        printf '%s\n' "$@" > "$FAKE_ARGS.pending"
        args=("$@")
        for ((i = 0; i < ${#args[@]}; i++)); do
            [ "${args[i]}" = --name ] && name=${args[i + 1]}
            [ "${args[i]}" = --env-file ] && envfile=${args[i + 1]}
        done
        # A stopped container holding the name is docker's own 125, as docker
        # run reports it; `docker ps` lists only what is running.
        case " ${FAKE_STOPPED:-} " in
            *" $name "*) echo "docker: Conflict. The container name is already in use." >&2; exit 125 ;;
        esac
        echo ran >> "$FAKE_LOG"
        run=$(wc -l < "$FAKE_LOG")
        mv "$FAKE_ARGS.pending" "$FAKE_ARGS.$run"
        cp "$envfile" "$FAKE_ARGS.env.$run"
        # A deploy that finishes while the job runs: the next image, once; or,
        # in a file named for the run, the image after that run.
        for next in "$FAKE_NEXT_IMAGE" "$FAKE_NEXT_IMAGE.$run"; do
            if [ -f "$next" ]; then
                cat "$next" > "$FAKE_CURRENT_ENV"
                rm "$next"
            fi
        done
        # One status for each run, where a file lists them; else FAKE_RUN_STATUS.
        if [ -s "$FAKE_STATUSES" ]; then
            status=$(head -n 1 "$FAKE_STATUSES")
            sed -i 1d "$FAKE_STATUSES"
            exit "$status"
        fi
        exit "${FAKE_RUN_STATUS:-0}"
        ;;
esac
DOCKER
    chmod +x "$dir/bin/docker"
    export FAKE_LOG="$dir/log" FAKE_ARGS="$dir/args" FAKE_STATUSES="$dir/statuses"
    export FAKE_NEXT_IMAGE="$dir/next-image"
    export PATH="$dir/bin:$PATH"
    # The run folder Turpin keeps for the environment `test`, and its .env.
    export TURPIN_RUN_DIR="$dir/turpin-run"
    run_folder="$TURPIN_RUN_DIR/dark-portal/test"
    mkdir -p "$run_folder"
    export FAKE_CURRENT_ENV="$run_folder/current.env"
    echo "TURPIN_IMAGE_DP=registry/dark-portal@sha256:one" > "$FAKE_CURRENT_ENV"
    echo "finished" > "$run_folder/state"
    : > "$dir/test.env"
    export DP_ENV_FILE="$dir/test.env" DP_RUN_USER=1000:1000
    export DP_CONTAINER_MEMORY=5g DP_CONTAINER_SWAP=1g DP_DATA_DIR="$dir/data" DP_LOCK_FILE="$dir/dp.lock"
    # The environment's folder of the ad hoc spill filesystem, which `daily` mounts.
    export DP_ADHOC_SPILL_DIR="$dir/spill-fs"
    mkdir -p "$DP_ADHOC_SPILL_DIR/test"
    export DP_BLIZZARD_CLIENT_SECRET_FILE="$dir/secret"
}

dp_run() {
    run "$BATS_TEST_DIRNAME/../dp-run" "$@"
}

# The nth docker run's arguments, one to a line.
run_args() {
    cat "$FAKE_ARGS.${1:-1}"
}

runs() {
    wc -l < "$FAKE_LOG"
}

@test "a job that completes exits 0 and ran" {
    dp_run hourly
    [ "$status" -eq 0 ]
    [ -f "$FAKE_LOG" ]
}

@test "dp_run_by_hand_while_its_job_is_live_exits_75" {
    FAKE_RUNNING=$'dp-other-test\ndp-hourly-test\n' dp_run hourly
    [ "$status" -eq 75 ]
    [[ "$output" == *"live already"* ]]
    [ ! -f "$FAKE_LOG" ]
}

@test "another job, or a name that only contains this one, is not a conflict" {
    FAKE_RUNNING=$'dp-daily-test\nxdp-hourly-test\ndp-hourly-test-2\n' dp_run hourly
    [ "$status" -eq 0 ]
    [ -f "$FAKE_LOG" ]
}

@test "dp_run_with_docker_ps_failing_exits_75" {
    FAKE_PS_STATUS=1 dp_run hourly
    [ "$status" -eq 75 ]
    [ ! -f "$FAKE_LOG" ]
}

@test "an unreachable daemon exits 75" {
    FAKE_INFO_STATUS=1 dp_run hourly
    [ "$status" -eq 75 ]
}

@test "docker's 125 is a fundamental error, 2" {
    FAKE_RUN_STATUS=125 dp_run hourly
    [ "$status" -eq 2 ]
}

@test "dp's own statuses pass through and a kill is unexpected" {
    FAKE_RUN_STATUS=3 dp_run daily
    [ "$status" -eq 3 ]
    FAKE_RUN_STATUS=137 dp_run daily
    [ "$status" -eq 70 ]
}

@test "dp_run_with_a_stopped_container_holding_the_name_exits_2" {
    # D37.6: `docker ps` lists running containers only, so the name is not
    # found live; docker run then refuses the name, which is 2 and not 75.
    FAKE_STOPPED="dp-hourly-test" dp_run hourly
    [ "$status" -eq 2 ]
    [[ "$output" == *"docker could not run the container"* ]]
    [ ! -f "$FAKE_LOG" ]
}

@test "docker's 126 and 127 are fundamental errors, 2" {
    FAKE_RUN_STATUS=126 dp_run hourly
    [ "$status" -eq 2 ]
    FAKE_RUN_STATUS=127 dp_run hourly
    [ "$status" -eq 2 ]
}

@test "dp_run_with_the_lock_file_missing_exits_2_and_does_not_make_it" {
    # D37.7
    rm "$dir/dp.lock"
    dp_run hourly
    [ "$status" -eq 2 ]
    [[ "$output" == *"lock file"* ]]
    [ ! -e "$dir/dp.lock" ]
    [ ! -f "$FAKE_LOG" ]
}

@test "dp_run_with_an_environment_name_outside_the_pattern_exits_2" {
    # D37.9: less any .env, a letter or digit then letters, digits, _, . and -.
    for file in "$dir/.env" "$dir/-x.env" "$dir/_x.env" "$dir/a b.env" "$dir/a;b.env" \
        "$dir/x:y.env"; do
        DP_ENV_FILE="$file" dp_run hourly
        [ "$status" -eq 2 ] || { echo "$file: $status"; return 1; }
        [[ "$output" == *"not <environment>.env"* ]]
    done
    [ ! -f "$FAKE_LOG" ]
}

@test "an environment file named as an environment is accepted" {
    for file in "$dir/a.env" "$dir/1.env" "$dir/Prod-2_b.c.env" "$dir/plain"; do
        rm -f "$FAKE_LOG"
        : > "$file"
        mkdir -p "$TURPIN_RUN_DIR/dark-portal/$(basename "$file" .env)"
        echo "TURPIN_IMAGE_DP=registry/dark-portal@sha256:one" \
            > "$TURPIN_RUN_DIR/dark-portal/$(basename "$file" .env)/current.env"
        DP_ENV_FILE="$file" dp_run hourly
        [ "$status" -eq 0 ] || { echo "$file: $status"; return 1; }
        [ -f "$FAKE_LOG" ]
    done
}

@test "dp_run_help_exits_0" {
    for option in --help -h; do
        dp_run "$option"
        [ "$status" -eq 0 ]
        [[ "$output" == *"75"* ]]
        [[ "$output" == *"usage"* || "$output" == *"dp-run SUBCOMMAND"* ]]
    done
    [ ! -f "$FAKE_LOG" ]
}

@test "dp_run_with_no_subcommand_or_an_unknown_option_exits_64" {
    dp_run
    [ "$status" -eq 64 ]
    dp_run --bogus
    [ "$status" -eq 64 ]
    dp_run bogus
    [ "$status" -eq 64 ]
    dp_run hourly-extra
    [ "$status" -eq 64 ]
    [ ! -f "$FAKE_LOG" ]
}

@test "a setting dp-run needs that is missing exits 2, the bucket's secret file included" {
    for variable in DP_ENV_FILE DP_RUN_USER DP_CONTAINER_MEMORY DP_CONTAINER_SWAP DP_DATA_DIR \
        DP_LOCK_FILE DP_BLIZZARD_CLIENT_SECRET_FILE; do
        (
            unset "$variable"
            dp_run hourly
            [ "$status" -eq 2 ] || { echo "$variable: $status"; exit 1; }
            [[ "$output" == *"$variable is not set"* ]]
        )
    done
    # Where a bucket is set its access file is needed; where none is, it is not.
    DP_BUCKET=bucket dp_run hourly
    [ "$status" -eq 2 ]
    [[ "$output" == *"DP_BUCKET_ACCESS_FILE is not set"* ]]
    DP_BUCKET=bucket DP_BUCKET_ACCESS_FILE="$dir/access" dp_run hourly
    [ "$status" -eq 0 ]
    [ -f "$FAKE_LOG" ]
}

@test "the probe is a job of its own: it runs, and a live one is no conflict for the hourly run" {
    dp_run probe
    [ "$status" -eq 0 ]
    [ -f "$FAKE_LOG" ]
    rm -f "$FAKE_LOG"
    FAKE_RUNNING=$'dp-probe-test\n' dp_run hourly
    [ "$status" -eq 0 ]
    FAKE_RUNNING=$'dp-probe-test\n' dp_run probe
    [ "$status" -eq 75 ]
}

@test "the job runs the image current.env names, with the run folder mounted read-only and its three variables" {
    dp_run hourly
    [ "$status" -eq 0 ]
    run_args | grep -qx -- 'registry/dark-portal@sha256:one'
    run_args | grep -qx -- "$run_folder:/run/dp:ro"
    run_args | grep -qx -- 'DP_RUN_DIR=/run/dp'
    run_args | grep -qx -- 'DP_STATE_FILE=/run/dp/state'
    run_args | grep -qx -- 'DP_RUN_IMAGE=registry/dark-portal@sha256:one'
    # The image comes before the subcommand, which is the container's command.
    [ "$(run_args | tail -n 1)" = hourly ]
}

@test "the run folder is mounted as a folder, never one file of it" {
    dp_run hourly
    [ "$status" -eq 0 ]
    ! run_args | grep -q "current.env:\|state:/"
}

@test "a subcommand's own options go to dp after it, and an unknown option before it is 64" {
    dp_run daily --retry-now --count 3
    [ "$status" -eq 0 ]
    [ "$(run_args | tail -n 4 | tr '\n' ' ')" = "daily --retry-now --count 3 " ]
    dp_run --retry-now daily
    [ "$status" -eq 64 ]
}

@test "TURPIN_IMAGE_DP names the image, mounts no run folder, sets no state variable and makes no state check" {
    echo "changing: deploy 7" > "$run_folder/state"
    rm "$FAKE_CURRENT_ENV"
    TURPIN_IMAGE_DP=registry/dark-portal@sha256:hook dp_run migrate --check
    [ "$status" -eq 0 ]
    run_args | grep -qx -- 'registry/dark-portal@sha256:hook'
    run_args | grep -q 'turpin-run\|/run/dp\|DP_RUN_DIR\|DP_STATE_FILE\|DP_RUN_IMAGE' && return 1
    [ "$(run_args | tail -n 2 | tr '\n' ' ')" = "migrate --check " ]
}

@test "TURPIN_IMAGE_DP wins over current.env" {
    TURPIN_IMAGE_DP=registry/dark-portal@sha256:hook dp_run hourly
    [ "$status" -eq 0 ]
    run_args | grep -qx -- 'registry/dark-portal@sha256:hook'
    ! run_args | grep -q 'sha256:one'
}

@test "a DP_STATE_FILE, DP_RUN_DIR, DP_RUN_IMAGE, DP_RESTARTED or DP_IMAGE in the .env never reaches the container" {
    printf '%s\n' DP_STATE_FILE=/elsewhere DP_RUN_DIR=/elsewhere DP_RUN_IMAGE=x DP_RESTARTED=1 DP_IMAGE=dp:old DP_ENV=test \
        > "$DP_ENV_FILE"
    dp_run hourly
    [ "$status" -eq 0 ]
    [ "$(cat "$FAKE_ARGS.env.1")" = "DP_ENV=test" ]
    TURPIN_IMAGE_DP=registry/dark-portal@sha256:hook dp_run hourly
    [ "$(cat "$FAKE_ARGS.env.2")" = "DP_ENV=test" ]
}

@test "a DP_IMAGE, in the environment or the .env, is ignored with a warning and the job still runs current.env's image" {
    DP_IMAGE=dp:old dp_run hourly
    [ "$status" -eq 0 ]
    [[ "$output" == *"DP_IMAGE is ignored"* ]]
    run_args | grep -qx -- 'registry/dark-portal@sha256:one'
    run_args | grep -q 'dp:old' && return 1
    echo "DP_IMAGE=dp:old" > "$DP_ENV_FILE"
    dp_run hourly
    [ "$status" -eq 0 ]
    [[ "$output" == *"DP_IMAGE is ignored"* ]]
    echo "DP_ENV=test" > "$DP_ENV_FILE"
    dp_run hourly
    [[ "$output" != *"DP_IMAGE"* ]]
}

@test "no current.env, or none with an image line, exits 2 with no image yet and runs nothing" {
    rm "$FAKE_CURRENT_ENV"
    dp_run hourly
    [ "$status" -eq 2 ]
    [[ "$output" == *"no image yet"* ]]
    echo "OTHER=1" > "$FAKE_CURRENT_ENV"
    dp_run hourly
    [ "$status" -eq 2 ]
    [[ "$output" == *"no image yet"* ]]
    [ ! -f "$FAKE_LOG" ]
}

@test "a missing .env exits 2 and runs nothing" {
    rm "$DP_ENV_FILE"
    dp_run hourly
    [ "$status" -eq 2 ]
    [ ! -f "$FAKE_LOG" ]
}

@test "dp migrate needs and mounts no secret file, and the seven jobs do" {
    unset DP_BLIZZARD_CLIENT_SECRET_FILE
    DP_BUCKET=bucket dp_run migrate
    [ "$status" -eq 0 ]
    run_args | grep -q 'secret\|access' && return 1
    for job in hourly collect items transform export daily probe; do
        dp_run "$job"
        [ "$status" -eq 2 ] || { echo "$job: $status"; return 1; }
        [[ "$output" == *"DP_BLIZZARD_CLIENT_SECRET_FILE is not set"* ]]
    done
    DP_BLIZZARD_CLIENT_SECRET_FILE="$dir/secret" dp_run hourly
    run_args 2 | grep -qx -- "$dir/secret:$dir/secret:ro"
}

@test "dp migrate is a job of its own: its container is dp-migrate-<env>" {
    dp_run migrate
    [ "$status" -eq 0 ]
    run_args | grep -qx -- 'dp-migrate-test'
    FAKE_RUNNING=$'dp-migrate-test\n' dp_run migrate
    [ "$status" -eq 75 ]
    FAKE_RUNNING=$'dp-migrate-test\n' dp_run hourly
    [ "$status" -eq 0 ]
}

@test "a 75 where current.env now names another image runs the job once more on it" {
    printf '75\n0\n' > "$FAKE_STATUSES"
    echo "TURPIN_IMAGE_DP=registry/dark-portal@sha256:two" > "$FAKE_NEXT_IMAGE"
    dp_run collect
    [ "$status" -eq 0 ]
    [ "$(runs)" -eq 2 ]
    run_args 1 | grep -qx -- 'registry/dark-portal@sha256:one'
    run_args 2 | grep -qx -- 'registry/dark-portal@sha256:two'
    run_args 2 | grep -qx -- 'DP_RUN_IMAGE=registry/dark-portal@sha256:two'
    run_args 1 | grep -qx -- 'DP_RESTARTED=1' && return 1
    run_args 2 | grep -qx -- 'DP_RESTARTED=1'
    [ "$(run_args 2 | tail -n 1)" = collect ]
}

@test "every job is run again on the new image after a 75, daily and the hourly steps included" {
    for job in hourly collect items transform export daily probe; do
        rm -f "$FAKE_LOG"
        printf '75\n3\n' > "$FAKE_STATUSES"
        echo "TURPIN_IMAGE_DP=registry/dark-portal@sha256:two" > "$FAKE_NEXT_IMAGE"
        echo "TURPIN_IMAGE_DP=registry/dark-portal@sha256:one" > "$FAKE_CURRENT_ENV"
        dp_run "$job"
        [ "$status" -eq 3 ] || { echo "$job: $status"; return 1; }
        [ "$(runs)" -eq 2 ] || { echo "$job ran $(runs)"; return 1; }
    done
}

@test "a 75 where the image is still the same is passed on, with no second run" {
    printf '75\n' > "$FAKE_STATUSES"
    dp_run collect
    [ "$status" -eq 75 ]
    [ "$(runs)" -eq 1 ]
}

@test "a 75 with current.env gone is passed on with no second run" {
    printf '75\n' > "$FAKE_STATUSES"
    # While the job runs, current.env loses its line, as a first deploy's failed
    # restore leaves it.
    : > "$FAKE_NEXT_IMAGE"
    dp_run collect
    [ "$status" -eq 75 ]
    [ "$(runs)" -eq 1 ]
}

@test "the second run is the last: a second 75 is passed on, though the image has changed again" {
    printf '75\n75\n' > "$FAKE_STATUSES"
    echo "TURPIN_IMAGE_DP=registry/dark-portal@sha256:two" > "$FAKE_NEXT_IMAGE"
    echo "TURPIN_IMAGE_DP=registry/dark-portal@sha256:three" > "$FAKE_NEXT_IMAGE.2"
    dp_run collect
    [ "$status" -eq 75 ]
    [ "$(runs)" -eq 2 ]
}

@test "a hook's TURPIN_IMAGE_DP is never run again after a 75" {
    printf '75\n0\n' > "$FAKE_STATUSES"
    echo "TURPIN_IMAGE_DP=registry/dark-portal@sha256:two" > "$FAKE_NEXT_IMAGE"
    TURPIN_IMAGE_DP=registry/dark-portal@sha256:hook dp_run migrate
    [ "$status" -eq 75 ]
    [ "$(runs)" -eq 1 ]
}

@test "a status that is not a 75 is never run again" {
    printf '1\n0\n' > "$FAKE_STATUSES"
    echo "TURPIN_IMAGE_DP=registry/dark-portal@sha256:two" > "$FAKE_NEXT_IMAGE"
    dp_run collect
    [ "$status" -eq 1 ]
    [ "$(runs)" -eq 1 ]
}

@test "a TURPIN_IMAGE_DP in the .env is refused, since it would skip the state check" {
    echo "TURPIN_IMAGE_DP=registry/dark-portal@sha256:env" > "$DP_ENV_FILE"
    dp_run hourly
    [ "$status" -eq 2 ]
    [[ "$output" == *"TURPIN_IMAGE_DP is set in"* ]]
    [ ! -f "$FAKE_LOG" ]
}

@test "every container is in dp.slice, with --memory-swap the cap plus DP_CONTAINER_SWAP in bytes" {
    dp_run hourly
    [ "$status" -eq 0 ]
    run_args | grep -x -A1 -- '--cgroup-parent' | grep -qx 'dp.slice'
    run_args | grep -x -A1 -- '--memory' | grep -qx '5g'
    run_args | grep -x -A1 -- '--memory-swap' | grep -qx "$((6 * 1073741824))"
    DP_CONTAINER_MEMORY=4.5g DP_CONTAINER_SWAP=512M dp_run hourly
    [ "$status" -eq 0 ]
    run_args 2 | grep -x -A1 -- '--memory-swap' | grep -qx "$((4831838208 + 536870912))"
}

@test "a missing DP_CONTAINER_SWAP, or a memory setting that is not a size, exits 2 with no container run" {
    DP_CONTAINER_SWAP="" dp_run hourly
    [ "$status" -eq 2 ]
    [[ "$output" == *"DP_CONTAINER_SWAP is not set"* ]]
    DP_CONTAINER_SWAP="1 gigabyte" dp_run hourly
    [ "$status" -eq 2 ]
    [[ "$output" == *"DP_CONTAINER_SWAP is not a size"* ]]
    DP_CONTAINER_MEMORY="lots" dp_run hourly
    [ "$status" -eq 2 ]
    [[ "$output" == *"DP_CONTAINER_MEMORY is not a size"* ]]
    [ ! -f "$FAKE_LOG" ]
}

@test "dp daily is given the environment's folder of the ad hoc spill filesystem, at the path its sweep reads" {
    dp_run daily
    [ "$status" -eq 0 ]
    run_args | grep -qx -- "$DP_ADHOC_SPILL_DIR/test:/adhoc-spill"
    # No other job is given it, and none needs the setting.
    dp_run hourly
    run_args 2 | grep -q 'adhoc-spill' && return 1
    (unset DP_ADHOC_SPILL_DIR; dp_run hourly; [ "$status" -eq 0 ])
}

@test "dp daily without DP_ADHOC_SPILL_DIR exits 2, and without the environment's folder in it runs with a warning and no mount" {
    run env -u DP_ADHOC_SPILL_DIR "$BATS_TEST_DIRNAME/../dp-run" daily
    [ "$status" -eq 2 ]
    [[ "$output" == *"DP_ADHOC_SPILL_DIR is not set"* ]]
    rmdir "$DP_ADHOC_SPILL_DIR/test"
    dp_run daily
    [ "$status" -eq 0 ]
    [[ "$output" == *"warning"*"spill folder"*"does not exist"* ]]
    [ -f "$FAKE_LOG" ]
    run_args | grep -q 'adhoc-spill' && return 1
    return 0
}
