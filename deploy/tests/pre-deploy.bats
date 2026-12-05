#!/usr/bin/env bats
# `turpin/hooks/pre-deploy`: whether the host is clear for a deploy (docs/5.3.7
# *What each hook does* and the table of the hooks' exits).

load hooks

setup() {
    hooks_setup
    export FAKE_MINUTE=45 TURPIN_ROLE=rehearsal
}

teardown() {
    hooks_teardown
}

@test "with the lock free, no daily running and the minute inside the window it exits 0" {
    hook pre-deploy
    [ "$status" -eq 0 ]
}

@test "the window is minutes 40 to 59 and 0 to 10, both ends included, for rehearsal and production" {
    for role in rehearsal production; do
        for minute in 40 41 59 00 05 10; do
            TURPIN_ROLE=$role FAKE_MINUTE=$minute hook pre-deploy
            [ "$status" -eq 0 ] || { echo "$role $minute: $status"; return 1; }
        done
        for minute in 11 20 39; do
            TURPIN_ROLE=$role FAKE_MINUTE=$minute hook pre-deploy
            [ "$status" -eq 75 ] || { echo "$role $minute: $status"; return 1; }
            [[ "$output" == *"outside the deploy window"* ]]
        done
    done
}

@test "a test environment deploys at any time" {
    for minute in 11 20 39; do
        TURPIN_ROLE=test FAKE_MINUTE=$minute hook pre-deploy
        [ "$status" -eq 0 ] || { echo "$minute: $status"; return 1; }
    done
}

@test "a lock held by a job is not yet, 75" {
    hold_lock
    hook pre-deploy
    [ "$status" -eq 75 ]
    [[ "$output" == *"lock is held"* ]]
}

@test "it takes the lock for no longer than its test: the lock is free again afterwards" {
    hook pre-deploy
    [ "$status" -eq 0 ]
    lock_is_free
}

@test "a daily of this environment running is not yet, 75" {
    FAKE_RUNNING=$'dp-hourly-test\ndp-daily-test\n' hook pre-deploy
    [ "$status" -eq 75 ]
    [[ "$output" == *"daily"* ]]
}

@test "no other container is a reason: another environment's daily, an hourly run, a name that contains the daily's" {
    FAKE_RUNNING=$'dp-daily-other\ndp-hourly-test\ndp-probe-test\nxdp-daily-test\ndp-daily-test-2\n' hook pre-deploy
    [ "$status" -eq 0 ]
}

@test "a lock file that is missing exits 1 and names it" {
    rm "$dir/dp.lock"
    hook pre-deploy
    [ "$status" -eq 1 ]
    [[ "$output" == *"lock file"* ]]
    [[ "$output" == *"$dir/dp.lock"* ]]
}

@test "a lock file the deploy user cannot read exits 1" {
    [ "$(id -u)" -ne 0 ] || skip "root reads any file"
    chmod 000 "$dir/dp.lock"
    hook pre-deploy
    [ "$status" -eq 1 ]
    [[ "$output" == *"lock file"* ]]
}

@test "docker ps failing exits 1" {
    FAKE_PS_STATUS=1 hook pre-deploy
    [ "$status" -eq 1 ]
    [[ "$output" == *"docker"* ]]
}

@test "an environment with no .env, or one with no lock file's name, exits 1 naming the cause" {
    rm "$dir/etc/test.env"
    hook pre-deploy
    [ "$status" -eq 1 ]
    [[ "$output" == *".env"* ]]
    echo "DP_ENV=test" > "$dir/etc/test.env"
    hook pre-deploy
    [ "$status" -eq 1 ]
    [[ "$output" == *"DP_LOCK_FILE"* ]]
}

@test "a fault is reported before a not yet: outside the window with the lock file missing is 1" {
    rm "$dir/dp.lock"
    FAKE_MINUTE=20 hook pre-deploy
    [ "$status" -eq 1 ]
}

@test "it tests no hourly container" {
    FAKE_RUNNING=$'dp-hourly-test\ndp-collect-test\n' hook pre-deploy
    [ "$status" -eq 0 ]
}
