#!/usr/bin/env bats
# `turpin/hooks/migrate` and `turpin/hooks/smoke`: `dp migrate` and `dp migrate
# --check` through the `dp-run` of the deploy's payload, on the new image
# (docs/5.3.7 *What each hook does*). `dp migrate` is another change's; here a
# docker that is a script stands for it.

load hooks

setup() {
    hooks_setup
    make_catalog "the catalog"
    saved_copy "the catalog"
    export FAKE_RECORD='{"applied":[],"checksum":"abc"}'
}

teardown() {
    hooks_teardown
}

@test "migrate runs dp migrate --expect the copy's checksum --record a file named for the deploy, on the new image" {
    hook migrate
    [ "$status" -eq 0 ]
    [ "$(sed -n 1p "$FAKE_DP_LOG")" = "registry/dark-portal@sha256:new" ]
    [ "$(sed -n 2,6p "$FAKE_DP_LOG" | tr '\n' ' ')" = "migrate --expect $(sum_of "the catalog") --record $dir/data/state/migrate-7.json " ]
}

@test "the record's file is named for the deploy under the data folder, so another deploy's is never read" {
    mkdir -p "$dir/state/deploys/8"
    cp -r "$TURPIN_DEPLOY_DIR"/catalog.* "$TURPIN_DEPLOY_DIR/payload" "$dir/state/deploys/8/"
    TURPIN_DEPLOY=8 TURPIN_DEPLOY_DIR="$dir/state/deploys/8" hook migrate
    [ "$status" -eq 0 ]
    grep -qx -- "$dir/data/state/migrate-8.json" "$FAKE_DP_LOG"
}

@test "for a lake with no catalog it expects no catalog" {
    echo "no catalog" > "$TURPIN_DEPLOY_DIR/catalog.sha256"
    hook migrate
    [ "$status" -eq 0 ]
    [ "$(sed -n 3p "$FAKE_DP_LOG")" = "--expect" ]
    [ "$(sed -n 4p "$FAKE_DP_LOG")" = "no catalog" ]
}

@test "it copies dp migrate's record into the deploy's folder as migrate.json" {
    hook migrate
    [ "$status" -eq 0 ]
    [ "$(cat "$TURPIN_DEPLOY_DIR/migrate.json")" = "$FAKE_RECORD" ]
    [ "$(stat -c '%u:%g' "$TURPIN_DEPLOY_DIR/migrate.json")" = "$(id -u):$(id -g)" ]
}

@test "it holds the VM-wide lock while dp migrate runs, and not after" {
    hook migrate
    [ "$status" -eq 0 ]
    [ "$(cat "$FAKE_LOCK_SEEN")" = held ]
    lock_is_free
    [ ! -e "$FAKE_FD_SEEN" ]
}

@test "it waits for the lock, and where the lock wait runs out fails, running nothing" {
    hold_lock
    DP_LOCK_WAIT=1 hook migrate
    [ "$status" -eq 2 ]
    [[ "$output" == *"lock"* ]]
    [ ! -f "$FAKE_DP_LOG" ]
    [ ! -e "$TURPIN_DEPLOY_DIR/migrate.json" ]
}

@test "dp migrate's own status fails the deploy, 75 included, and no record is kept" {
    for code in 1 2 75 70; do
        FAKE_DP_STATUS=$code hook migrate
        [ "$status" -eq "$code" ] || { echo "$code: $status"; return 1; }
        [ ! -e "$TURPIN_DEPLOY_DIR/migrate.json" ]
    done
}

@test "a record that cannot be copied fails the hook, exit 1" {
    unset FAKE_RECORD
    hook migrate
    [ "$status" -eq 1 ]
    [[ "$output" == *"could not be copied"* ]]
}

@test "without save-state's complete copy there is no checksum to expect: exit 2, nothing run" {
    rm "$TURPIN_DEPLOY_DIR/catalog.complete"
    hook migrate
    [ "$status" -eq 2 ]
    [ ! -f "$FAKE_DP_LOG" ]
}

@test "it needs the secret of no job: the .env carries none and dp-run asks for none" {
    hook migrate
    [ "$status" -eq 0 ]
    ! grep -q 'secret\|BLIZZARD' "$FAKE_DOCKER_LOG"
}

@test "a missing dp-run in the payload exits 2" {
    rm "$TURPIN_DEPLOY_DIR/payload/host_files/deploy/dp-run"
    hook migrate
    [ "$status" -eq 2 ]
    [[ "$output" == *"dp-run"* ]]
}

@test "smoke runs dp-run migrate --check on the new image, which makes no state check, and passes where it exits 0" {
    hook smoke
    [ "$status" -eq 0 ]
    [ "$(sed -n 1p "$FAKE_DP_LOG")" = "registry/dark-portal@sha256:new" ]
    [ "$(sed -n 2,3p "$FAKE_DP_LOG" | tr '\n' ' ')" = "migrate --check " ]
    ! grep -q 'DP_STATE_FILE\|/run/dp' "$FAKE_DOCKER_LOG"
}

@test "smoke refuses with dp's own status where dp-run migrate --check does not exit 0" {
    for code in 1 2 70 75; do
        FAKE_DP_STATUS=$code hook smoke
        [ "$status" -eq "$code" ] || { echo "$code: $status"; return 1; }
    done
}

@test "smoke takes no lock and runs while another job holds it" {
    hold_lock
    hook smoke
    [ "$status" -eq 0 ]
}

@test "smoke with no .env or no dp-run exits 2" {
    rm "$dir/etc/test.env"
    hook smoke
    [ "$status" -eq 2 ]
    echo "DP_DATA_DIR=$dir/data" > "$dir/etc/test.env"
    rm "$TURPIN_DEPLOY_DIR/payload/host_files/deploy/dp-run"
    hook smoke
    [ "$status" -eq 2 ]
}
