#!/usr/bin/env bats
# `turpin/hooks/restore-state`: the seven cases, in order, and the exits
# (docs/5.3.7 *What each hook does* and *The exits of `restore-state`*).

load hooks

setup() {
    hooks_setup
    # The lake after a migration, and the copy `save-state` took before it.
    make_catalog "after the migration"
    saved_copy "before the migration"
    export STATE_FILE="$dir/run/dark-portal/test/state"
    echo "changing: deploy 7" > "$STATE_FILE"
}

teardown() {
    hooks_teardown
}

# migrated JSON: what `dp migrate` recorded.
migrated() {
    printf '%s' "$1" > "$TURPIN_DEPLOY_DIR/migrate.json"
}

restored() {
    [ "$(catalog)" = "before the migration" ]
    [ -f "$TURPIN_DEPLOY_DIR/restore-begun" ]
    [ -f "$TURPIN_DEPLOY_DIR/restore-done" ]
}

untouched() {
    [ "$(catalog)" = "after the migration" ]
}

# Case 1

@test "case 1: a deploy with no complete copy exits 0 and changes nothing, even without the lock" {
    rm "$TURPIN_DEPLOY_DIR/catalog.complete"
    hold_lock
    DP_LOCK_WAIT=1 hook restore-state
    [ "$status" -eq 0 ]
    untouched
    [ ! -e "$TURPIN_DEPLOY_DIR/restore-begun" ]
}

@test "case 1 comes before every other: a copy that never completed is not put back, whatever the state" {
    rm "$TURPIN_DEPLOY_DIR/catalog.complete"
    echo "failed: the restore did not complete" > "$STATE_FILE"
    : > "$TURPIN_DEPLOY_DIR/restore-begun"
    hook restore-state
    [ "$status" -eq 0 ]
    untouched
}

# Case 2

@test "case 2: restore-done recorded exits 0 and changes nothing, even without the lock" {
    : > "$TURPIN_DEPLOY_DIR/restore-begun"
    : > "$TURPIN_DEPLOY_DIR/restore-done"
    hold_lock
    DP_LOCK_WAIT=1 hook restore-state
    [ "$status" -eq 0 ]
    untouched
}

# Case 3

@test "case 3: restore-begun recorded copies again, records done and exits 0, whatever the state" {
    : > "$TURPIN_DEPLOY_DIR/restore-begun"
    migrated '{"applied":[],"checksum":"x"}'
    echo "changing: rollback 2" > "$STATE_FILE"
    hook restore-state
    [ "$status" -eq 0 ]
    restored
}

@test "case 3: a copy that fails exits 2" {
    : > "$TURPIN_DEPLOY_DIR/restore-begun"
    FAKE_CONTAINER_STATUS=1 hook restore-state
    [ "$status" -eq 2 ]
    untouched
    [ ! -e "$TURPIN_DEPLOY_DIR/restore-done" ]
}

# Case 4

@test "case 4: a migration that applied nothing leaves the catalog, records done and exits 0" {
    migrated '{"applied":[],"checksum":"abc"}'
    hook restore-state
    [ "$status" -eq 0 ]
    untouched
    [ -f "$TURPIN_DEPLOY_DIR/restore-done" ]
    [ ! -e "$TURPIN_DEPLOY_DIR/restore-begun" ]
}

@test "case 4 holds in a rollback too, whatever has committed since" {
    migrated '{"applied":[],"checksum":"abc"}'
    echo "changing: rollback 2" > "$STATE_FILE"
    make_catalog "a job committed"
    hook restore-state
    [ "$status" -eq 0 ]
    [ "$(catalog)" = "a job committed" ]
}

@test "case 4 is not a record that says migrating, or one that lists a migration" {
    for record in '{"status":"migrating"}' '{"applied":["0004"],"checksum":"abc"}' 'not json'; do
        rm -f "$TURPIN_DEPLOY_DIR/restore-begun" "$TURPIN_DEPLOY_DIR/restore-done"
        make_catalog "after the migration"
        migrated "$record"
        hook restore-state
        [ "$status" -eq 0 ] || { echo "$record: $status"; return 1; }
        restored
    done
}

# Case 5

@test "case 5: a failed deploy puts the copy back, records begun then done, and exits 0" {
    migrated '{"applied":["0004"],"checksum":"abc"}'
    hook restore-state
    [ "$status" -eq 0 ]
    restored
}

@test "case 5: the state failed: the restore did not complete puts it back too" {
    echo "failed: the restore did not complete" > "$STATE_FILE"
    hook restore-state
    [ "$status" -eq 0 ]
    restored
}

@test "case 5: it puts the copy back whatever migrate did, even with no record of it" {
    [ ! -e "$TURPIN_DEPLOY_DIR/migrate.json" ]
    hook restore-state
    [ "$status" -eq 0 ]
    restored
}

@test "the copy goes back as the environment's user's file, mode 0600, with no temporary file left" {
    hook restore-state
    [ "$status" -eq 0 ]
    [ "$(stat -c '%u:%g %a' "$dir/data/lake/catalog.sqlite")" = "$(id -u):$(id -g) 600" ]
    [ -z "$(ls "$dir/data/lake" | grep -v '^catalog.sqlite$')" ]
}

@test "the copy goes back made over to DP_RUN_USER, the environment's user, by the container" {
    sed -i 's/^DP_RUN_USER=.*/DP_RUN_USER=4242:4343/' "$dir/etc/test.env"
    printf '#!/bin/sh\necho "$*" >> "$FAKE_CHOWN_LOG"\n' > "$dir/bin/chown"
    hook restore-state
    [ "$status" -eq 0 ]
    grep -qx -- "4242:4343 $dir/data/lake/catalog.sqlite.restoring" "$FAKE_CHOWN_LOG"
}

@test "a journal, a log or a shared-memory file a killed migration left beside the catalog goes with the old catalog" {
    for beside in catalog.sqlite-journal catalog.sqlite-wal catalog.sqlite-shm; do
        echo "hot" > "$dir/data/lake/$beside"
    done
    hook restore-state
    [ "$status" -eq 0 ]
    restored
    [ -z "$(ls "$dir/data/lake" | grep -v '^catalog.sqlite$')" ]
}

@test "the same where the lake had no catalog" {
    echo "no catalog" > "$TURPIN_DEPLOY_DIR/catalog.sha256"
    rm "$TURPIN_DEPLOY_DIR/catalog.sqlite"
    echo "hot" > "$dir/data/lake/catalog.sqlite-journal"
    hook restore-state
    [ "$status" -eq 0 ]
    [ -z "$(ls "$dir/data/lake")" ]
}

@test "a rerun after a kill between the rename and the removal (case 3) removes them too" {
    : > "$TURPIN_DEPLOY_DIR/restore-begun"
    make_catalog "before the migration"
    echo "hot" > "$dir/data/lake/catalog.sqlite-journal"
    hook restore-state
    [ "$status" -eq 0 ]
    [ ! -e "$dir/data/lake/catalog.sqlite-journal" ]
}

@test "a copy a kill leaves half-made beside the catalog is never the catalog, and a rerun clears it" {
    echo partial > "$dir/data/lake/catalog.sqlite.restoring"
    hook restore-state
    [ "$status" -eq 0 ]
    restored
    [ ! -e "$dir/data/lake/catalog.sqlite.restoring" ]
}

@test "the copy goes back by a rename: where the rename fails the catalog is still the whole of the old one" {
    printf '#!/bin/sh\nexit 1\n' > "$dir/bin/mv"
    chmod +x "$dir/bin/mv"
    hook restore-state
    [ "$status" -eq 2 ]
    untouched
    [ ! -e "$TURPIN_DEPLOY_DIR/restore-done" ]
    [ -f "$TURPIN_DEPLOY_DIR/restore-begun" ]
}

@test "a copy of a lake that had no catalog goes back by removing the catalog" {
    echo "no catalog" > "$TURPIN_DEPLOY_DIR/catalog.sha256"
    rm "$TURPIN_DEPLOY_DIR/catalog.sqlite"
    hook restore-state
    [ "$status" -eq 0 ]
    [ ! -e "$dir/data/lake/catalog.sqlite" ]
    [ -f "$TURPIN_DEPLOY_DIR/restore-done" ]
}

@test "a lake folder never made, before a first deploy, restores as no catalog and exits 0" {
    echo "no catalog" > "$TURPIN_DEPLOY_DIR/catalog.sha256"
    rm "$TURPIN_DEPLOY_DIR/catalog.sqlite"
    rm -rf "$dir/data/lake"
    hook restore-state
    [ "$status" -eq 0 ]
    [ ! -e "$dir/data/lake" ]
    [ -f "$TURPIN_DEPLOY_DIR/restore-done" ]
}

@test "records restore-begun before it changes anything: a restore that fails midway has it" {
    FAKE_CONTAINER_STATUS=1 hook restore-state
    [ "$status" -eq 2 ]
    [ -f "$TURPIN_DEPLOY_DIR/restore-begun" ]
    [ ! -e "$TURPIN_DEPLOY_DIR/restore-done" ]
    # A rerun is case 3 and puts the copy back.
    hook restore-state
    [ "$status" -eq 0 ]
    restored
}

@test "it checks the copy against save-state's checksum before it puts it back: a copy that fails exits 2, the catalog untouched" {
    echo "tampered" > "$TURPIN_DEPLOY_DIR/catalog.sqlite"
    hook restore-state
    [ "$status" -eq 2 ]
    [[ "$output" == *"checksum"* ]]
    untouched
    [ -f "$TURPIN_DEPLOY_DIR/restore-begun" ]
    [ ! -e "$TURPIN_DEPLOY_DIR/restore-done" ]
}

@test "a copy that fails the checksum in case 3 exits 2 too" {
    : > "$TURPIN_DEPLOY_DIR/restore-begun"
    echo "tampered" > "$TURPIN_DEPLOY_DIR/catalog.sqlite"
    hook restore-state
    [ "$status" -eq 2 ]
    untouched
}

# Case 6

@test "case 6: in a rollback where the catalog is as migrate.json recorded it after migrating, the copy goes back and the exit is 0" {
    make_catalog "the migrated catalog"
    migrated "{\"applied\":[\"0004\"],\"checksum\":\"$(sum_of "the migrated catalog")\"}"
    echo "changing: rollback 2" > "$STATE_FILE"
    hook restore-state
    [ "$status" -eq 0 ]
    restored
}

@test "case 6: a lake with no catalog after migrating matches a record of no catalog" {
    rm "$dir/data/lake/catalog.sqlite"
    migrated '{"applied":["0004"],"checksum":"no catalog"}'
    echo "changing: rollback 2" > "$STATE_FILE"
    hook restore-state
    [ "$status" -eq 0 ]
    [ "$(catalog)" = "before the migration" ]
}

# Case 7

@test "case 7: in a rollback where a job committed since, it exits 1 and changes nothing" {
    make_catalog "a job committed"
    migrated "{\"applied\":[\"0004\"],\"checksum\":\"$(sum_of "the migrated catalog")\"}"
    echo "changing: rollback 2" > "$STATE_FILE"
    hook restore-state
    [ "$status" -eq 1 ]
    [ "$(catalog)" = "a job committed" ]
    [ ! -e "$TURPIN_DEPLOY_DIR/restore-begun" ]
    [ ! -e "$TURPIN_DEPLOY_DIR/restore-done" ]
}

@test "case 7: a rollback with no record of the migration is refused, since a job may have committed" {
    echo "changing: rollback 2" > "$STATE_FILE"
    hook restore-state
    [ "$status" -eq 1 ]
    untouched
}

@test "a rollback is told by the run folder's state: changing: rollback, at any step" {
    migrated '{"applied":["0004"],"checksum":"unlike"}'
    for step in 2 3; do
        echo "changing: rollback $step" > "$STATE_FILE"
        hook restore-state
        [ "$status" -eq 1 ] || { echo "$step: $status"; return 1; }
    done
}

@test "a state a restore does not follow exits 2 and changes nothing" {
    for state in "finished" "preparing: 5" "none" "restored"; do
        echo "$state" > "$STATE_FILE"
        hook restore-state
        [ "$status" -eq 2 ] || { echo "$state: $status"; return 1; }
        untouched
    done
    rm "$STATE_FILE"
    hook restore-state
    [ "$status" -eq 2 ]
}

# The lock

@test "it takes the VM-wide lock for the restore, and does not keep it" {
    hook restore-state
    [ "$status" -eq 0 ]
    lock_is_free
}

@test "where the lock wait runs out before restore-begun it exits 1, changing nothing" {
    hold_lock
    DP_LOCK_WAIT=1 hook restore-state
    [ "$status" -eq 1 ]
    untouched
    [ ! -e "$TURPIN_DEPLOY_DIR/restore-begun" ]
}

@test "where it runs out with restore-begun recorded it exits 2" {
    : > "$TURPIN_DEPLOY_DIR/restore-begun"
    hold_lock
    DP_LOCK_WAIT=1 hook restore-state
    [ "$status" -eq 2 ]
    untouched
}

@test "it waits for the lock up to the lock wait" {
    flock "$dir/dp.lock" "$REAL_SLEEP" 1 > /dev/null 2>&1 3>&- &
    holder=$!
    "$REAL_SLEEP" 0.2
    DP_LOCK_WAIT=10 hook restore-state
    [ "$status" -eq 0 ]
    restored
}

@test "it leaves the ad hoc copy, which the next hourly or daily run remakes" {
    mkdir -p "$dir/data/lake/adhoc"
    echo "adhoc" > "$dir/data/lake/adhoc/catalog.sqlite"
    hook restore-state
    [ "$status" -eq 0 ]
    [ "$(cat "$dir/data/lake/adhoc/catalog.sqlite")" = "adhoc" ]
}

@test "a rerun of a finished restore is safe and changes nothing" {
    hook restore-state
    [ "$status" -eq 0 ]
    make_catalog "later work"
    hook restore-state
    [ "$status" -eq 0 ]
    [ "$(catalog)" = "later work" ]
}

@test "a variable or a setting it needs that is missing exits 2" {
    for variable in TURPIN_DEPLOY TURPIN_DEPLOY_DIR TURPIN_IMAGE_DP TURPIN_ENV TURPIN_APP; do
        run env -u "$variable" "$hooks/restore-state" < /dev/null
        [ "$status" -eq 2 ] || { echo "$variable: $status"; return 1; }
    done
    untouched
}
