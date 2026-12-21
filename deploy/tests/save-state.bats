#!/usr/bin/env bats
# `turpin/hooks/save-state`: the copy of the catalog a failed deploy or a
# rollback puts back (docs/5.3.7 *What each hook does*, design §8).

load hooks

setup() {
    hooks_setup
    make_catalog "the catalog"
}

teardown() {
    hooks_teardown
}

@test "it copies the catalog whole into the deploy's folder and marks the copy complete" {
    hook save-state
    [ "$status" -eq 0 ]
    [ "$(cat "$TURPIN_DEPLOY_DIR/catalog.sqlite")" = "the catalog" ]
    [ -f "$TURPIN_DEPLOY_DIR/catalog.complete" ]
    [ "$(catalog)" = "the catalog" ]
}

@test "catalog.sha256 is the line sha256sum writes for catalog.sqlite" {
    hook save-state
    [ "$status" -eq 0 ]
    [ "$(cat "$TURPIN_DEPLOY_DIR/catalog.sha256")" = "$(sum_of "the catalog")  catalog.sqlite" ]
    (cd "$TURPIN_DEPLOY_DIR" && sha256sum --check --status catalog.sha256)
}

@test "the copy is made over to the deploy user, readable by it alone" {
    hook save-state
    [ "$status" -eq 0 ]
    [ "$(stat -c '%u:%g %a' "$TURPIN_DEPLOY_DIR/catalog.sqlite")" = "$(id -u):$(id -g) 600" ]
}

@test "the copy is made over to the deploy user by the container, which has the capability to" {
    hook save-state
    [ "$status" -eq 0 ]
    grep -qx -- "$(id -u):$(id -g) $TURPIN_DEPLOY_DIR/catalog.sqlite.partial" "$FAKE_CHOWN_LOG"
    grep -x -A1 -- '--cap-add' "$FAKE_DOCKER_LOG" | grep -qx 'CHOWN'
}

@test "a lake with no catalog is recorded as no catalog, with no copy, and complete" {
    rm "$dir/data/lake/catalog.sqlite"
    hook save-state
    [ "$status" -eq 0 ]
    [ "$(cat "$TURPIN_DEPLOY_DIR/catalog.sha256")" = "no catalog" ]
    [ ! -e "$TURPIN_DEPLOY_DIR/catalog.sqlite" ]
    [ -f "$TURPIN_DEPLOY_DIR/catalog.complete" ]
}

@test "a lake folder that is not there at all is no catalog too" {
    rm -r "$dir/data/lake"
    hook save-state
    [ "$status" -eq 0 ]
    [ "$(cat "$TURPIN_DEPLOY_DIR/catalog.sha256")" = "no catalog" ]
}

@test "a rollback journal or a write-ahead log beside the catalog refuses: exit 1 and no complete copy" {
    for beside in catalog.sqlite-journal catalog.sqlite-wal; do
        echo "unfinished" > "$dir/data/lake/$beside"
        hook save-state
        [ "$status" -eq 1 ] || { echo "$beside: $status"; return 1; }
        [[ "$output" == *"journal or a log"* ]]
        [ ! -e "$TURPIN_DEPLOY_DIR/catalog.complete" ]
        [ ! -e "$TURPIN_DEPLOY_DIR/catalog.sqlite" ]
        rm "$dir/data/lake/$beside"
    done
}

@test "a journal beside a lake with no catalog still refuses" {
    rm "$dir/data/lake/catalog.sqlite"
    echo "unfinished" > "$dir/data/lake/catalog.sqlite-journal"
    hook save-state
    [ "$status" -eq 1 ]
    [ ! -e "$TURPIN_DEPLOY_DIR/catalog.complete" ]
}

@test "it takes the VM-wide lock, keeps it from the container's descriptors, and releases it when it ends" {
    hook save-state
    [ "$status" -eq 0 ]
    lock_is_free
    [ ! -e "$FAKE_FD_SEEN" ]
}

@test "it waits for the lock, up to the lock wait" {
    flock "$dir/dp.lock" "$REAL_SLEEP" 1 > /dev/null 2>&1 3>&- &
    holder=$!
    "$REAL_SLEEP" 0.2
    DP_LOCK_WAIT=10 hook save-state
    [ "$status" -eq 0 ]
    [ -f "$TURPIN_DEPLOY_DIR/catalog.complete" ]
}

@test "where the lock wait runs out it exits 1, copying nothing" {
    hold_lock
    DP_LOCK_WAIT=1 hook save-state
    [ "$status" -eq 1 ]
    [[ "$output" == *"lock"* ]]
    [ ! -e "$TURPIN_DEPLOY_DIR/catalog.complete" ]
    [ ! -e "$TURPIN_DEPLOY_DIR/catalog.sqlite" ]
}

@test "a copy that is not the catalog is no copy: exit 1, the copy removed" {
    FAKE_CORRUPT=1 hook save-state
    [ "$status" -eq 1 ]
    [[ "$output" == *"checksum"* ]]
    [ ! -e "$TURPIN_DEPLOY_DIR/catalog.complete" ]
    [ ! -e "$TURPIN_DEPLOY_DIR/catalog.sqlite" ]
}

@test "a container that fails is a copy that failed: exit 1, nothing marked complete" {
    FAKE_CONTAINER_STATUS=125 hook save-state
    [ "$status" -eq 1 ]
    [ ! -e "$TURPIN_DEPLOY_DIR/catalog.complete" ]
}

@test "it removes the copies of every deploy but its own and the current one" {
    for n in 3 5 6; do
        mkdir -p "$dir/state/deploys/$n"
        echo old > "$dir/state/deploys/$n/catalog.sqlite"
        echo old > "$dir/state/deploys/$n/catalog.sha256"
        : > "$dir/state/deploys/$n/catalog.complete"
        echo '{"applied":[]}' > "$dir/state/deploys/$n/migrate.json"
    done
    TURPIN_CURRENT=6 hook save-state
    [ "$status" -eq 0 ]
    for n in 3 5; do
        [ ! -e "$dir/state/deploys/$n/catalog.sqlite" ]
        [ ! -e "$dir/state/deploys/$n/catalog.sha256" ]
        [ ! -e "$dir/state/deploys/$n/catalog.complete" ]
        [ -f "$dir/state/deploys/$n/migrate.json" ]
    done
    [ -f "$dir/state/deploys/6/catalog.sqlite" ]
    [ -f "$dir/state/deploys/6/catalog.complete" ]
    [ -f "$dir/state/deploys/7/catalog.complete" ]
}

@test "with no current deploy it keeps no other copy" {
    mkdir -p "$dir/state/deploys/5"
    echo old > "$dir/state/deploys/5/catalog.sqlite"
    hook save-state
    [ "$status" -eq 0 ]
    [ ! -e "$dir/state/deploys/5/catalog.sqlite" ]
}

@test "a rerun starts clean: an earlier copy of this deploy goes before the new one is made" {
    saved_copy "an earlier catalog"
    hook save-state
    [ "$status" -eq 0 ]
    [ "$(cat "$TURPIN_DEPLOY_DIR/catalog.sqlite")" = "the catalog" ]
    rm "$dir/data/lake/catalog.sqlite"
    hook save-state
    [ "$status" -eq 0 ]
    [ ! -e "$TURPIN_DEPLOY_DIR/catalog.sqlite" ]
    [ "$(cat "$TURPIN_DEPLOY_DIR/catalog.sha256")" = "no catalog" ]
}

@test "a copy that fails leaves no complete mark of an earlier run" {
    saved_copy "an earlier catalog"
    echo "unfinished" > "$dir/data/lake/catalog.sqlite-wal"
    hook save-state
    [ "$status" -eq 1 ]
    [ ! -e "$TURPIN_DEPLOY_DIR/catalog.complete" ]
}

@test "the container runs the new image with no network, no capability but what it needs, and the data folder read-only" {
    hook save-state
    [ "$status" -eq 0 ]
    grep -qx -- 'registry/dark-portal@sha256:new' "$FAKE_DOCKER_LOG"
    grep -x -A1 -- '--network' "$FAKE_DOCKER_LOG" | grep -qx 'none'
    grep -x -A1 -- '--cap-drop' "$FAKE_DOCKER_LOG" | grep -qx 'ALL'
    grep -qx -- "type=bind,source=$dir/data,target=$dir/data,readonly" "$FAKE_DOCKER_LOG"
    grep -qx -- "type=bind,source=$TURPIN_DEPLOY_DIR,target=$TURPIN_DEPLOY_DIR" "$FAKE_DOCKER_LOG"
}

@test "the container is in dp.slice with the jobs, as every Dark Portal container is" {
    hook save-state
    [ "$status" -eq 0 ]
    grep -x -A1 -- '--cgroup-parent' "$FAKE_DOCKER_LOG" | grep -qx 'dp.slice'
}

@test "it leaves the ad hoc copy and the catalog as they are" {
    mkdir -p "$dir/data/lake/adhoc"
    echo "adhoc" > "$dir/data/lake/adhoc/catalog.sqlite"
    hook save-state
    [ "$status" -eq 0 ]
    [ "$(cat "$dir/data/lake/adhoc/catalog.sqlite")" = "adhoc" ]
    [ "$(catalog)" = "the catalog" ]
}

@test "a variable or a setting it needs that is missing exits 2" {
    for variable in TURPIN_DEPLOY TURPIN_DEPLOY_DIR TURPIN_IMAGE_DP TURPIN_ENV TURPIN_STATE; do
        run env -u "$variable" "$hooks/save-state" < /dev/null
        [ "$status" -eq 2 ] || { echo "$variable: $status"; return 1; }
    done
    rm "$dir/etc/test.env"
    hook save-state
    [ "$status" -eq 2 ]
}
